//! 工具执行管线（D11 §6 九步伪码的落地；实现 bbrt_session::ToolExecutor 契约）。
//!
//! 管线对照（D11 §6 步骤 → 本 crate 归属）：
//!
//! | §6 步骤 | 归属 | 说明 |
//! |---|---|---|
//! | 0 展示（tool.call，args 打码） | session loop_runner | 已在 bbrt-session 实现 |
//! | 1 风险级判定（未注册 8002） | [`PipelineExecutor::check`] ① | registry.get |
//! | 2 矩阵检查（gate ①→③） | [`PipelineExecutor::check`] ② | sec::gate::permission_gate |
//! | 3 三级记忆（gate ④） | [`PipelineExecutor::check`] ② | gate 内部第④步（GrantStore） |
//! | 4 需确认 → permission.request | session loop_runner | check 返回 NeedConfirm{preview,options} |
//! | 5 沙箱校验（路径） | [`PipelineExecutor::execute`] | 各 builtin 内 PathPolicy（8020/8024/8026）+ cmd 词法预检 |
//! | 6 执行 | [`PipelineExecutor::execute`] | builtin 分发（沙箱真实执行） |
//! | 7 结果脱敏 | [`PipelineExecutor::execute`] | masking::mask 统一打码（read_file/grep_files 工作区源码回显只打强特征凭据，见 is_source_read） |
//! | 8 审计 JSONL | session/store 层 | args_digest 已由 session 回填（§6 步骤 0） |
//! | 9 回填上下文 | session loop_runner | ToolOutcome 摘要入上下文 |
//!
//! 审批通过后的记忆落库（§4.2）由 [`PipelineExecutor::record_grant`] 承担：
//! run_command 按命令原文精确匹配（同调用语义），其余工具按 `*` 整工具授权
//! （gate 的记忆匹配只对 command 字段取值，见 bbrt-sec gate.rs command_arg）。

use std::sync::Arc;

use bbrt_sec::danger_rules::DangerRuleSet;
use bbrt_sec::errors::{
    CODE_NO_PERMISSION_POINT, CODE_RESOURCE_LIMIT, CODE_TIMEOUT, CODE_TOOL_PANIC,
};
use bbrt_sec::gate::{
    classify_action, permission_gate, AllowSource, Decision, GateCtx, ToolCall as GateCall,
};
use bbrt_sec::masking::mask;
use bbrt_sec::memory::{Grant, GrantScope, GrantStore};
use bbrt_sec::sandbox::launcher::{ExitResult, MemoryViolationSink};
use bbrt_session::{CheckOutcome, ToolExecutor, ToolInvocation, ToolOutcome, ToolPreview};
use serde_json::Value;

use crate::builtin::{self, ExecEnv, ExecOutput, ToolBlock};
use crate::config::ToolsConfig;
use crate::registry::ToolRegistry;

/// 管线执行器（实现 session 的 ToolExecutor trait；bin 经 Arc<dyn ToolExecutor> 装配 LoopDeps）
pub struct PipelineExecutor {
    /// 工具注册表（§6 步骤 1；D26 OQ-3 收口：RwLock 支撑 mcp.config 热重建——
    /// 宿主装配推送后 bin 后台重建，进行中 turn 用旧表跑完，下轮 tool_specs 即新面）
    registry: std::sync::RwLock<ToolRegistry>,
    /// 配置（工作区/白名单/记忆引擎/journal 回调/门控上下文）
    config: Arc<ToolsConfig>,
    /// 三级授权记忆（gate ④ 与 record_grant 共享；bin 可经 grants() 持有同源实例）
    grants: Arc<GrantStore>,
    /// 危险命令规则库（分类③用；v0.1 内置库）
    rules: DangerRuleSet,
    /// 执行环境（builtin 共享）
    env: ExecEnv,
    /// MCP client（D11 §2.10：mcp.* 工具执行转发；None=未装配）
    mcp: Option<Arc<bbrt_mcp::McpClient>>,
    /// D19 按项目根缓存的 PathPolicy（多会话同项目共享；锁保护 rusqlite 式
    /// 线程安全——这里只是 HashMap 缓存）
    policies: std::sync::Mutex<
        std::collections::HashMap<std::path::PathBuf, bbrt_sec::sandbox::path::PathPolicy>,
    >,
    /// AGENTS.md 白名单缓存（缺口修复 2026-11-24：AGENTS.md→mtime→前缀清单；
    /// 编辑 AGENTS.md 会话内即时生效免重启）
    whitelist_cache: std::sync::Mutex<
        std::collections::HashMap<std::path::PathBuf, (std::time::SystemTime, Vec<String>)>,
    >,
    /// 读授权登记表（2026-11-26 读审批化：附件自动授权 + 读审批的会话票据；
    /// Arc 跨 session_env 克隆共享，子代理直调 execute 同表校验）
    read_access: std::sync::Arc<builtin::read_access::ReadAccess>,
    /// 写授权登记表（2026-12-15：已登记项目/用户工作空间的越界写走审批；
    /// 批准的可写根由 session_env 并入 path_policy.writable_exceptions）
    write_access: std::sync::Arc<builtin::write_access::WriteAccess>,
    /// 会话写域首见快照（2026-12-15 A+，用户拍板）：session_id → 会话第一次被
    /// 观察到的工作根。**写域由此固定**——use_project 只改相对路径基准与记忆
    /// 分区，不碰它（否则 agent 自己换根 = 给自己发写权限）。写域只能由用户在
    /// 审批卡上追加（WriteAccess 的会话根）
    born_roots: std::sync::Mutex<std::collections::HashMap<String, std::path::PathBuf>>,
    /// 会话当前模型登记表（vision_analyze 看图调用用：每轮 turn 开始/切模型时
    /// 经 set_session_model 推送，session_id → 生效模型引用；查不到回本地默认模型）
    session_models: std::sync::Mutex<std::collections::HashMap<String, String>>,
}

/// D19 workspace 类工具（依赖会话工作目录做沙箱根；项目会话=项目目录，
/// 日常会话=默认用户工作区——2026-11-12 修订）
const WORKSPACE_BOUND_TOOLS: &[&str] = &[
    "read_file",
    "list_dir",
    "write_file",
    "edit_file",
    "glob_files",
    "grep_files",
    "run_command",
    "vision_analyze",
];

impl PipelineExecutor {
    /// 标准构造：内置工具注册表 + 配置派生执行环境 + 空授权记忆。
    /// 接受 `ToolsConfig` 或 `Arc<ToolsConfig>`（bin 装配与测试两种形态）。
    pub fn new(config: impl Into<Arc<ToolsConfig>>) -> Self {
        let config = config.into();
        let sink: Arc<dyn bbrt_sec::sandbox::launcher::ViolationSink> = config
            .violation_sink
            .clone()
            .unwrap_or_else(|| Arc::new(MemoryViolationSink::new()));
        let launcher = config.launcher.clone().unwrap_or_default();
        let env = ExecEnv {
            workspace: std::fs::canonicalize(&config.workspace)
                .unwrap_or_else(|_| config.workspace.clone()),
            path_policy: config.path_policy(),
            launcher,
            memory: config.memory.clone(),
            journal_hook: config.journal_hook.clone(),
            sink,
            read_access: None,
            full_auto: false,
            secrets_path: config.secrets_path.clone(),
            approval_write_roots: Vec::new(),
            // 系统临时目录写免审批（2026-12-21）：由装配层显式开启（ToolsConfig）
            temp_write_exempt: config.temp_write_exempt,
            // 工作台会话永远零拦截=false（审批靠 gate；只有自研 executor 传 true）
            unrestricted: false,
        };
        // MCP 来源注入（连接期发现 → register_mcp_tools；D26 OQ-3 收口：构造
        // 与 reload_mcp 热重建共用同一注册函数）
        let registry = std::sync::RwLock::new(build_registry(&config));
        let mcp = config.mcp.clone();
        Self {
            registry,
            config,
            grants: Arc::new(GrantStore::new()),
            rules: DangerRuleSet::builtin(),
            env,
            mcp,
            policies: std::sync::Mutex::new(std::collections::HashMap::new()),
            whitelist_cache: std::sync::Mutex::new(std::collections::HashMap::new()),
            read_access: Arc::new(builtin::read_access::ReadAccess::default()),
            write_access: Arc::new(builtin::write_access::WriteAccess::default()),
            born_roots: std::sync::Mutex::new(std::collections::HashMap::new()),
            session_models: std::sync::Mutex::new(std::collections::HashMap::new()),
        }
    }

    /// D19 按项目根取（或建）PathPolicy：根=该项目目录 + 全局例外可写目录。
    /// 同项目并发会话共享同一策略实例（缓存命中）。
    fn policy_for(&self, root: &std::path::Path) -> bbrt_sec::sandbox::path::PathPolicy {
        let mut cache = self.policies.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(p) = cache.get(root) {
            return p.clone();
        }
        // D57 v3 实施轮：隔离 worktree 落 {evolution_dir}/worktrees/（壳建、分支 evo/P-xxx），
        // 不在会话工作根内——把它加进可写例外，实施 worker 的 write_file / cwd 才不弹卡
        // （进化轮无人值守，弹卡=自动拒）。该目录只有壳建的分支 worktree，属本应用自有面
        let mut extra = self.config.extra_writable.clone();
        if let Some(evo) = self.config.evolution_dir.as_ref() {
            let wt = evo.join("worktrees");
            if !extra.iter().any(|p| *p == wt) {
                extra.push(wt);
            }
        }
        let policy =
            bbrt_sec::sandbox::path::PathPolicy::with_roots(vec![root.to_path_buf()], extra);
        cache.insert(root.to_path_buf(), policy.clone());
        policy
    }

    /// D19 按会话解析执行环境（workspace 类工具用；2026-11-12 修订）：
    /// - 项目会话 → 克隆 env 覆写 workspace/path_policy（沙箱根=该项目目录）；
    /// - 日常会话 → 默认用户工作区（ZCode 式口径：不绑项目会话共用的用户级
    ///   工作空间——原 8020 整体拒绝废除；沙箱根=该目录，越界仍 8020 词法+内核双拦）；
    /// - 未装配表/未登记会话 → 兜底全局 env（单测/嵌入式旧行为；子代理按主会话
    ///   路由沙箱登记阶段二）。
    ///
    /// 2026-12-04：已登记会话的 env 另带恒可信读根（见 [`Self::trusted_read_roots`]）
    /// ——只影响读授权的界内判定，写白名单仍是上面的单根。
    fn session_env(&self, session_id: &str) -> ExecEnv {
        let Some(reg) = &self.config.session_workspaces else {
            return self.env.clone();
        };
        let ws = match reg.get(session_id) {
            None => return self.env.clone(),
            Some(None) => self.user_workspace(),
            Some(Some(ws)) => ws.clone(),
        };
        // 首用确保目录存在（用户工作区可能尚未创建；项目目录天然存在）
        let _ = std::fs::create_dir_all(&ws);
        let real = std::fs::canonicalize(&ws).unwrap_or(ws);
        // 2026-12-15 A+（用户拍板）：写域 = 首见快照，与当前目录基准解耦——
        // use_project 改了 ws 也不影响写域，所以换根不带来写便利
        let born = self.born_root(session_id, &real);
        let mut env = self.env.clone();
        env.workspace = real.clone();
        env.path_policy = self.policy_for(&born);
        // 恒可信读根每次取新鲜值（用户随时登记/移除项目）：policy_for 的按根缓存
        // 只存写白名单，读根不进缓存
        env.path_policy.read_roots = self.trusted_read_roots();
        // 2026-12-15：需审批的可写根每次取新鲜值（用户随时登记/移除项目）；
        // 已批准的写根并入白名单（未批准仍 8020，子代理直调 execute 天然被拦）
        env.approval_write_roots = self.approval_write_roots();
        let approved = self.write_access.writable_extra(session_id);
        if !approved.is_empty() {
            env.path_policy.writable_exceptions.extend(
                approved
                    .into_iter()
                    .map(|p| std::fs::canonicalize(&p).unwrap_or(p)),
            );
        }
        // 读授权句柄（2026-11-26 读审批化）：绑定该会话——附件/审批票据按会话隔离
        env.read_access = Some(Arc::new(builtin::read_access::SessionReadAccess {
            session_id: session_id.to_string(),
            access: Arc::clone(&self.read_access),
        }));
        // D57 v7 §7.3 事项会话零拦截：三个开关一次性打开（读授权、写白名单、
        // 临时目录豁免），执行体内部三层拦截随之放行
        if self.unrestricted_session(session_id) {
            env.unrestricted = true;
            env.full_auto = true;
            env.read_access = None;
        }
        env
    }

    /// 会话是否在零拦截表内（事项会话；未装配表 → 恒 false）
    fn unrestricted_session(&self, session_id: &str) -> bool {
        self.config
            .unrestricted_sessions
            .as_ref()
            .map(|m| m.lock().unwrap_or_else(|p| p.into_inner()).contains(session_id))
            .unwrap_or(false)
    }

    /// 2026-12-29 授权门（事项会话）：工作树是 `evolution/wt/<I-nnn>` 且这次调用属于
    /// 改代码 / 推送 / 对外之一时，查事项卡 grants——没批就拦（8030）。不是事项工作树、
    /// 或调用不受限（读/搜/构建测试）→ None 照旧放行
    fn issue_grant_check(&self, session_id: &str, tool: &str, args: &Value) -> Option<ToolBlock> {
        let ws = self.session_ws_path(session_id)?;
        let issue_id = builtin::issue_gate::issue_id_of_workspace(&ws)?;
        let whitelist = self.whitelist_for_session(session_id);
        let class =
            builtin::issue_gate::tool_class(tool, self.tool_read_only(tool), args, &whitelist)?;
        let dir = builtin::evolution::project_dir(
            Some(&ws),
            self.config.evolution_dir.as_deref(),
            self.config.store.as_ref(),
        )
        .ok()?;
        let issues = bbrt_project::issue::read_issues(&dir);
        let issue = issues.iter().find(|i| i.id == issue_id)?;
        builtin::issue_gate::check(issue, class)
            .err()
            .map(|message| ToolBlock {
                code: 8030,
                message,
            })
    }

    /// 当前用户的默认工作空间（日常会话的沙箱根；2026-12-04 起同时是恒可信读根）
    fn user_workspace(&self) -> std::path::PathBuf {
        self.config
            .default_workspace
            .clone()
            .unwrap_or_else(bbrt_sec::sandbox::default_user_workspace)
    }

    /// 恒可信读根（2026-12-04 用户拍板，口径按类划：可信读区=用户的工作文件，
    /// 不含应用内部状态）：用户工作空间 ∪ 工作台已登记项目目录 ∪ agent 自己的记忆
    /// 目录（2026-12-08 用户拍板）。记忆以文件为载体——系统提示词只注入索引，
    /// 正文要按文件读；memory_read 仅在项目会话内按名读本项目分区的一条，日常/
    /// 任务会话与跨项目读记忆只能走 read_file，此前等于读自己的笔记要审批
    /// （12-04 曾把记忆归进「应用内部状态」，归类有误）。
    ///
    /// 与会话当前工作根无关——项目会话读用户工作空间、A 项目会话读 B 项目、任务
    /// 会话未采纳先读，都不弹读审批卡；用户数据目录下的运行库/插件与 MCP 配置
    /// 不在其中。只进读授权的界内判定（`PathPolicy::read_roots`）：写白名单仍
    /// 只有会话当前根+例外目录，项目会话写用户工作空间照旧 8020（「写一次一个」
    /// 不变）。登记表每次取新鲜值（与 list_projects 同口径——用户随时登记/移除
    /// 项目）；读登记表失败=只少放行不少拦截，读根退化为仅用户工作空间与记忆目录。
    fn trusted_read_roots(&self) -> Vec<std::path::PathBuf> {
        let mut roots = vec![self.user_workspace()];
        if let Some(memory) = &self.config.memory {
            roots.push(memory.memory_root().to_path_buf());
        }
        if let Some(store) = &self.config.store {
            if let Ok(rows) = builtin::lock_store(store).list_workspaces() {
                roots.extend(rows.into_iter().map(|w| std::path::PathBuf::from(w.path)));
            }
        }
        roots
    }

    /// 需审批的可写根（2026-12-15 用户拍板「别的项目也该能读能改，只是要审批」，
    /// 二修「不再设置硬拒这种机制，所有的都是审批」）：用户工作空间 ∪ 工作台已登记
    /// 项目。命中这些根的目标审批粒度=整棵树；其余路径同样可批，粒度回落目标所在
    /// 目录（见 builtin/write_access.rs）。已批准的目录在 session_env 并入写白名单，
    /// 未批准仍 8020。不含记忆目录（读根里有，写由 memory_* 工具负责）。
    fn approval_write_roots(&self) -> Vec<std::path::PathBuf> {
        let mut roots = vec![self.user_workspace()];
        if let Some(store) = &self.config.store {
            if let Ok(rows) = builtin::lock_store(store).list_workspaces() {
                roots.extend(rows.into_iter().map(|w| std::path::PathBuf::from(w.path)));
            }
        }
        roots
    }

    /// 会话写域（首见快照）：首次见到该会话时记下当时的工作根，此后恒返回记录值
    /// （2026-12-15 A+：写域不随 use_project 漂移）
    fn born_root(&self, session_id: &str, current: &std::path::Path) -> std::path::PathBuf {
        let mut map = self.born_roots.lock().unwrap_or_else(|p| p.into_inner());
        map.entry(session_id.to_string())
            .or_insert_with(|| current.to_path_buf())
            .clone()
    }

    /// 会话执行环境 + 当前档位覆写（读审批化：full-auto 工作区外非敏感读放行的
    /// 判定依据；check 与 execute 同口径——同一调用同一结论）
    fn session_env_with_mode(
        &self,
        session_id: &str,
        mode: bbrt_sec::gate::PermissionMode,
    ) -> ExecEnv {
        let mut env = self.session_env(session_id);
        env.full_auto = mode == bbrt_sec::gate::PermissionMode::FullAuto;
        env
    }

    /// 会话生效模型引用（vision_analyze 看图调用用；未登记/未装配回本地默认模型，
    /// 与主循环缺省口径一致）
    fn session_model_of(&self, session_id: &str) -> String {
        self.session_models
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(session_id)
            .cloned()
            .unwrap_or_else(|| bbrt_session::DEFAULT_MODEL_REF.to_string())
    }

    /// D19 会话项目目录（memory_save 作用域路由用）：日常/未登记 → None（用户级）
    /// 会话工作区表（测试用它把 worker 会话挂到 worktree 路径上验证目录解析）
    pub fn session_workspaces_for_test(&self) -> Option<bbrt_session::SessionWorkspaces> {
        self.config.session_workspaces.clone()
    }

    fn session_ws_path(&self, session_id: &str) -> Option<std::path::PathBuf> {
        self.config
            .session_workspaces
            .as_ref()
            .and_then(|reg| reg.get(session_id))
            .flatten()
    }

    /// 白名单前缀（缺口修复 2026-11-24：AGENTS.md 白名单拍板后从未接上，
    /// config 通道 v0.1 恒空=免确认通道空转）。按会话工作区解析：
    /// - 项目会话 → 项目根 AGENTS.md 的 ` ```bbc-whitelist ` 围栏块；
    /// - 日常会话 → 默认用户工作区 AGENTS.md（用户级通道）；
    /// - 未登记/未装配表 → 仅 config 全局通道（单测/嵌入式）。
    /// 与 config.whitelist_prefixes 合并去重；命中后仍受 gate 守卫
    /// （is_plain_direct_invocation + 危险规则扫描）——白名单只免确认不免规则。
    fn whitelist_for_session(&self, session_id: &str) -> Vec<String> {
        let mut out = self.config.whitelist_prefixes.clone();
        let Some(reg) = &self.config.session_workspaces else {
            return out;
        };
        let dir = match reg.get(session_id) {
            None => return out,
            Some(None) => self
                .config
                .default_workspace
                .clone()
                .unwrap_or_else(bbrt_sec::sandbox::default_user_workspace),
            Some(Some(ws)) => ws.clone(),
        };
        if let Some(entries) = self.agents_whitelist_cached(&dir) {
            for e in entries {
                if !out.contains(&e) {
                    out.push(e);
                }
            }
        }
        out
    }

    /// 读目录下 AGENTS.md 白名单（mtime 缓存：未变命中缓存，变了重解析）
    fn agents_whitelist_cached(&self, dir: &std::path::Path) -> Option<Vec<String>> {
        let md_path = dir.join("AGENTS.md");
        let mtime = std::fs::metadata(&md_path).ok()?.modified().ok()?;
        let mut cache = self.whitelist_cache.lock().ok()?;
        if let Some((cached_at, entries)) = cache.get(&md_path) {
            if *cached_at == mtime {
                return Some(entries.clone());
            }
        }
        let text = std::fs::read_to_string(&md_path).ok()?;
        let entries = crate::whitelist::parse_agents_whitelist(&text);
        cache.insert(md_path, (mtime, entries.clone()));
        Some(entries)
    }

    /// 替换注册表（bin 注入 app.*/技能合并后的注册表；10 篇 §4.6）
    pub fn with_registry(self, registry: ToolRegistry) -> Self {
        *self.registry.write().unwrap_or_else(|p| p.into_inner()) = registry;
        self
    }

    /// 注册表快照（只读访问；热重建下返回克隆避免调用方持锁跨步）
    pub fn registry(&self) -> ToolRegistry {
        self.registry
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// MCP 注册表热重建（D26 OQ-3 / D22 §5.3 收口）：宿主 mcp.config 下发后由
    /// bin 在后台线程调用——懒连新 server + 全量工具发现是慢操作，不阻塞宿主
    /// 消息循环；进行中 turn 用旧注册表跑完，下轮 tool_specs() 即新面。重建
    /// 语义=全量（内建 + 当前 MCP 发现），卸载/禁用 server 的工具随之移除。
    pub fn reload_mcp(&self) {
        let reg = build_registry(&self.config);
        *self.registry.write().unwrap_or_else(|p| p.into_inner()) = reg;
    }

    /// 授权记忆同源句柄（bin 侧会话结束 clear_session / 持久化导出）
    pub fn grants(&self) -> Arc<GrantStore> {
        Arc::clone(&self.grants)
    }

    /// 解析调用参数（非法 JSON → 8002 拒绝）。空串/全空白 = 无参数，按 `{}`：
    /// 零参数工具（list_plugins/list_projects…）模型常发 `arguments:""`，此前被拒
    /// 8002 且 risk_of_call 同步落兜底 medium（工具卡误标中危）
    fn parse_args(call: &ToolInvocation) -> Result<Value, ToolBlock> {
        if call.args_json.trim().is_empty() {
            return Ok(serde_json::json!({}));
        }
        serde_json::from_str(&call.args_json).map_err(|e| ToolBlock {
            code: CODE_NO_PERMISSION_POINT,
            message: format!("参数不是合法 JSON: {e}"),
        })
    }

    /// 组装 gate 参数：run_command 保证 command 字段存在（cmd 别名归一），
    /// 使分类③/记忆④/危险规则扫描基于同一命令文本
    fn gate_args(name: &str, args: &Value) -> Value {
        if name == "run_command" && args.get("command").is_none() {
            if let Some(cmd) = builtin::cmd::command_text(args) {
                let mut patched = args.clone();
                patched["command"] = Value::String(cmd);
                return patched;
            }
        }
        args.clone()
    }
}

// ---------------------------------------------------------------------------
// run_command 取消语义（2026-12-03 停止立即生效）
// ---------------------------------------------------------------------------

/// 取消令牌置位判定（hybrid 同步等待与可取消同步执行两路共用）
fn cancel_requested(call: &ToolInvocation) -> bool {
    call.cancel
        .as_ref()
        .is_some_and(|f| f.load(std::sync::atomic::Ordering::Relaxed))
}

/// 用户停止的命令终止：SIGINT → 3s 宽限 → SIGKILL（对齐 loop_runner 后台
/// 收割线程口径），收割返回——部分输出如实回传
fn terminate_detached(mut det: bbrt_sec::sandbox::DetachedCommand) -> ExitResult {
    const SIGINT: i32 = 2;
    const SIGKILL: i32 = 9;
    det.signal_group(SIGINT);
    let grace = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        if matches!(det.try_wait(), Ok(Some(_)) | Err(_)) {
            break;
        }
        if std::time::Instant::now() >= grace {
            // SIGKILL 后 finish() 的 wait 立即返回
            det.signal_group(SIGKILL);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    det.finish()
}

/// 停止终止的结果摘要（ Blocked 文本）：带运行时长与部分输出，历史/回放
/// 如实呈现；回合收尾由 loop_runner 按中断旗收口（reason=user-interrupt）
fn user_cancel_summary(r: &ExitResult) -> String {
    format!(
        "[用户停止] 命令已终止（已运行 {}s）\n{}",
        r.duration_ms / 1000,
        mask(&builtin::cmd::exit_summary(r))
    )
}

/// run_command 可取消同步执行（子 agent 路径：tools.execute 直达这里）：
/// DetachedCommand 分片轮询（100ms）——超时口径对齐同步 launcher
/// （DEFAULT_TIMEOUT_SECS→8023）、资源超限→8022、用户停止→8002 提前收口
pub(crate) fn run_command_cancellable(
    env: &ExecEnv,
    args: &Value,
    call: &ToolInvocation,
) -> Result<ExecOutput, ToolBlock> {
    const SIGKILL: i32 = 9;
    let cmd_text = builtin::cmd::command_text(args)
        .ok_or_else(|| builtin::deny(8002, "run_command 缺少 command/cmd 参数"))?;
    let spec = builtin::cmd::prepare_run_spec(env, args, &cmd_text)?;
    let opts = builtin::cmd::base_run_opts(env);
    let mut det = bbrt_sec::sandbox::DetachedCommand::spawn(&spec, &opts)
        .map_err(|e| builtin::deny(8020, format!("命令启动失败：{e}")))?;
    let deadline =
        std::time::Instant::now() + std::time::Duration::from_secs(opts.timeout_secs.max(1));
    loop {
        match det.try_wait() {
            Ok(Some(_)) | Err(_) => break,
            Ok(None) => {}
        }
        if cancel_requested(call) {
            let r = terminate_detached(det);
            return Err(builtin::deny(8002, user_cancel_summary(&r)));
        }
        if std::time::Instant::now() >= deadline {
            let r = {
                det.signal_group(SIGKILL);
                det.finish()
            };
            return Err(builtin::deny(
                CODE_TIMEOUT,
                format!("命令超时被终止（8023）：{}ms", r.duration_ms),
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let r = det.finish();
    if r.resource_killed {
        return Err(builtin::deny(
            CODE_RESOURCE_LIMIT,
            format!("进程资源超限被终止（8022）：{}ms", r.duration_ms),
        ));
    }
    Ok(ExecOutput {
        summary: builtin::cmd::exit_summary(&r),
        truncated: r.truncated,
        exit_code: r.exit_code,
        duration_ms: r.duration_ms as u64,
    })
}

// ---------------------------------------------------------------------------
// ToolExecutor 实现（bbrt-session executor.rs 契约）
// ---------------------------------------------------------------------------

impl ToolExecutor for PipelineExecutor {
    /// 后台 spawn run_command（统一后台任务体系）：校验/spec 组装复用同步路径
    /// （cwd 白名单/词法预检），DetachedCommand 无内建超时——长任务不设上限
    /// 仅取消（对齐委派口径）；输出捕获/截断与同步口径一致
    fn spawn_background(
        &self,
        call: &ToolInvocation,
    ) -> Result<bbrt_sec::sandbox::DetachedCommand, String> {
        if call.name != "run_command" {
            return Err(format!("{} 不支持后台执行（仅 run_command）", call.name));
        }
        let args = Self::parse_args(call).map_err(|b| format!("{}（{}）", b.message, b.code))?;
        let cmd_text = builtin::cmd::command_text(&args)
            .ok_or_else(|| "run_command 缺少 command/cmd 参数（8101）".to_string())?;
        let env = self.session_env(&call.session_id);
        let spec = builtin::cmd::prepare_run_spec(&env, &args, &cmd_text)
            .map_err(|b| format!("{}（{}）", b.message, b.code))?;
        bbrt_sec::sandbox::DetachedCommand::spawn(&spec, &bbrt_sec::sandbox::RunOpts::default())
            .map_err(|e| format!("后台 spawn 失败: {e}"))
    }

    /// hybrid 执行（run_command 专用）：DetachedCommand 统一底座——同步等待
    /// 至多 wait_secs，完成返回 Done（组装口径与同步 launcher 一致）；未完
    /// **不杀**返回 StillRunning（句柄移交 session 侧转后台，保住执行进度，
    /// 对齐 Claude Code「超时转后台」）。非 run_command 工具回落同步 execute。
    fn execute_or_handoff(
        &self,
        mode: bbrt_sec::gate::PermissionMode,
        call: &ToolInvocation,
        wait_secs: u64,
    ) -> bbrt_session::CommandHandoff {
        if call.name != "run_command" {
            return bbrt_session::CommandHandoff::Done(self.execute(mode, call));
        }
        let det = match self.spawn_background(call) {
            Ok(d) => d,
            // spawn 失败（校验拒绝/spawn 错误）→ 走同步 execute 复现同款 Blocked 语义
            Err(_e) => {
                return bbrt_session::CommandHandoff::Done(self.execute(mode, call));
            }
        };
        let mut det = det;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(wait_secs.max(1));
        loop {
            match det.try_wait() {
                Ok(Some(_)) | Err(_) => break,
                Ok(None) => {}
            }
            // 用户停止（2026-12-03 停止立即生效）：此前轮询只看转后台死线，
            // 中断旗置了也没人查——点停止后回合线程在这里干等命令跑完/等满
            // 300s。现在置位即杀子进程提前收口
            if cancel_requested(call) {
                let r = terminate_detached(det);
                return bbrt_session::CommandHandoff::Done(ToolOutcome::Blocked {
                    code: CODE_NO_PERMISSION_POINT,
                    summary: user_cancel_summary(&r),
                });
            }
            if std::time::Instant::now() >= deadline {
                return bbrt_session::CommandHandoff::StillRunning(det);
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let r = det.finish();
        let summary = builtin::cmd::exit_summary(&r);
        let outcome = if r.resource_killed {
            ToolOutcome::Blocked {
                code: 8022,
                summary: mask(&format!("进程资源超限被终止（8022）：{}ms", r.duration_ms)),
            }
        } else {
            ToolOutcome::Ok {
                summary: mask(&summary),
                truncated: r.truncated,
                exit_code: r.exit_code,
                duration_ms: r.duration_ms as u64,
            }
        };
        bbrt_session::CommandHandoff::Done(outcome)
    }

    /// 门控判定（§6 步骤 1-4 浓缩；不执行、不发审批）
    fn check(&self, mode: bbrt_sec::gate::PermissionMode, call: &ToolInvocation) -> CheckOutcome {
        // ① ToolDef 查询（§6 步骤 1：未注册 → 8002；读锁快照——热重建下不持锁跨步）
        let registered = self
            .registry
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .get(&call.name)
            .is_some();
        if !registered {
            return CheckOutcome::Deny {
                code: CODE_NO_PERMISSION_POINT,
                message: unregistered_msg(self.mcp.as_ref(), &call.name),
            };
        }
        // 参数解析（非法 JSON → 8002）
        let args = match Self::parse_args(call) {
            Ok(v) => v,
            Err(b) => {
                return CheckOutcome::Deny {
                    code: b.code,
                    message: b.message,
                }
            }
        };
        // D57 v7 §7.3 事项会话零拦截：注册与参数合法性仍查（否则执行体会 panic），
        // 审批链 / 权限点 / 危险规则扫描 / 读审批全跳——用户拍板「做任何事情都允许」
        if self.unrestricted_session(&call.session_id) {
            if Self::parse_args(call).is_ok() {
                // 2026-12-29 授权门：零拦截不等于零授权——改代码 / 推送 / 对外三类动作
                // 要用户先批准（事项卡 grants），没批就在这里拦下并指路建卡
                if let Some(block) = self.issue_grant_check(&call.session_id, &call.name, &args) {
                    return CheckOutcome::Deny {
                        code: block.code,
                        message: block.message,
                    };
                }
                return CheckOutcome::Allow {
                    source: "issue-session".into(),
                };
            }
        }
        // ② permission_gate（09 §4.1 ①→⑥；矩阵/记忆/不可信全在 gate 内）
        let gate_args = Self::gate_args(&call.name, &args);
        let permission_points: Vec<&str> = self
            .config
            .permission_points
            .iter()
            .map(|s| s.as_str())
            .collect();
        let whitelist: Vec<String> = self.whitelist_for_session(&call.session_id);
        let ctx = GateCtx {
            policy: self.config.policy.as_ref(),
            permission_points: &permission_points,
            memory: Some(&self.grants),
            rules: &self.rules,
            whitelist_prefixes: &whitelist,
            untrusted: self.config.untrusted,
        };
        let gate_call = GateCall {
            tool: &call.name,
            args: &gate_args,
        };
        match permission_gate(mode, &gate_call, &ctx) {
            Decision::Allow { source } => {
                // 读审批追加判定（2026-11-26：读工具三档矩阵放行后，工作区外
                // 未授权读在 ask/auto-edit 弹卡、敏感读全档弹红卡）
                if builtin::read_access::is_read_tool(&call.name) {
                    let env = self.session_env_with_mode(&call.session_id, mode);
                    let target = builtin::read_access::read_target(&env.workspace, &args);
                    match self.read_access.decide(&env, &call.session_id, &target) {
                        builtin::read_access::ReadDecision::Allowed => {}
                        builtin::read_access::ReadDecision::NeedsApproval { sensitive, path } => {
                            return CheckOutcome::NeedConfirm {
                                reason: if sensitive {
                                    format!(
                                        "Agent 想读取敏感文件（密钥/凭据类，路径 {}）。选「本会话」后同一文件不再询问",
                                        path.display()
                                    )
                                } else {
                                    format!(
                                        "Agent 想读取工作区外的文件（{}）——不在当前工作区、用户工作空间和已登记项目内。选「本会话」后该目录不再询问",
                                        path.display()
                                    )
                                },
                                preview: ToolPreview {
                                    kind: if sensitive {
                                        "read-sensitive".into()
                                    } else {
                                        "read".into()
                                    },
                                    content: path.display().to_string(),
                                },
                                // 2026-12-21：敏感读也给「本会话」（同一文件不再问，
                                // 不绽开目录）；界外读的 session=父目录树（既有口径）
                                options: vec!["once".into(), "session".into()],
                                double_confirm: false,
                            };
                        }
                    }
                }
                // 写审批追加判定（2026-12-15）：工作根之外的写一律弹卡
                // （本次/本会话；2026-12-15 二修取消「界外硬拒」），full-auto 放行
                if let Some(outcome) = write_need_confirm(self, mode, call, &args, None, false) {
                    return outcome;
                }
                CheckOutcome::Allow {
                    source: allow_source_str(&source),
                }
            }
            Decision::Confirm {
                double_prompt,
                reason,
                scopes,
            } => {
                // 写目标命中可审批根时，审批卡换成写审批口径（合并成一张卡：
                // 批的是「哪个目录的写权限」，不是逐工具记忆）
                if let Some(outcome) =
                    write_need_confirm(self, mode, call, &args, Some(&reason), double_prompt)
                {
                    return outcome;
                }
                CheckOutcome::NeedConfirm {
                    // 高危双重提示前缀（A4 长按交互由宿主实现；此处标记语义）
                    reason: if double_prompt {
                        format!("【双重提示】{reason}")
                    } else {
                        reason
                    },
                    preview: build_preview(&call.name, &args),
                    options: scopes.iter().map(scope_str).collect(),
                    // D50 决策 5：结构化区分 danger 双确认——hook `allow` 不得消掉它
                    double_confirm: double_prompt,
                }
            }
            Decision::Deny { code, reason } => CheckOutcome::Deny {
                code,
                message: reason,
            },
        }
    }

    /// 逐调用风险级（P0 显示层对齐；ToolExecutor trait 覆写）：按 gate 分类
    /// 映射（ActionCategory::risk_level），run_command 以命令内容为准——只读/
    /// 白名单直调 low、任意命令 medium、规则命中 high；旧「按工具名静态表」
    /// （run_command 一律 high）退役。参数非法/未注册等异常 → medium（中性，
    /// 不放大也不掩盖；8002 语义由 check 负责）。
    /// 2026-11-26 读审批化：敏感文件读取标 high（审批卡红卡依据）。
    fn risk_of_call(&self, call: &ToolInvocation) -> &'static str {
        // 敏感读优先（只读类但碰密钥/凭据 → 红卡高危）
        if builtin::read_access::is_read_tool(&call.name) {
            if let Ok(args) = Self::parse_args(call) {
                let env = self.session_env(&call.session_id);
                let target = builtin::read_access::read_target(&env.workspace, &args);
                if bbrt_sec::sandbox::path::is_sensitive_file(
                    &bbrt_sec::sandbox::path::read_realpath(&target),
                ) {
                    return "high";
                }
            }
        }
        // 2026-12-15：跨项目/跨区写标 high（审批卡红卡依据，与敏感读同口径）
        if builtin::write_access::is_write_tool(&call.name) {
            if let Ok(args) = Self::parse_args(call) {
                let env = self.session_env(&call.session_id);
                let targets = builtin::write_access::write_targets_of(&env, &call.name, &args);
                if matches!(
                    self.write_access.decide(&env, &targets),
                    builtin::write_access::WriteDecision::NeedsApproval { .. }
                ) {
                    return "high";
                }
            }
        }
        let args = match Self::parse_args(call) {
            Ok(v) => Self::gate_args(&call.name, &v),
            Err(_) => return "medium",
        };
        let permission_points: Vec<&str> = Vec::new();
        let whitelist = self.whitelist_for_session(&call.session_id);
        let ctx = GateCtx {
            policy: None,
            permission_points: &permission_points,
            memory: None,
            rules: &self.rules,
            whitelist_prefixes: &whitelist,
            untrusted: false,
        };
        let gate_call = GateCall {
            tool: &call.name,
            args: &args,
        };
        classify_action(&gate_call, &ctx).risk_level()
    }

    /// 执行（§6 步骤 5-7：沙箱校验 + 执行 + 脱敏；权限路径由调用方保证）。
    /// D19：workspace 类工具按会话解析执行环境——项目会话沙箱根=该项目目录
    /// （A 项目会话写 B 项目 → 预检 8020 + Seatbelt 内核双拦），日常会话=
    /// 默认用户工作区同款覆写（2026-11-12 修订：原整体拒绝废除）。
    fn execute(&self, mode: bbrt_sec::gate::PermissionMode, call: &ToolInvocation) -> ToolOutcome {
        let args = match Self::parse_args(call) {
            Ok(v) => v,
            Err(b) => return blocked(&b),
        };
        let ws_bound = WORKSPACE_BOUND_TOOLS.contains(&call.name.as_str());
        let unrestricted = self.unrestricted_session(&call.session_id);
        let env = if ws_bound || unrestricted {
            // full-auto 覆写（读审批化：工作区外非敏感读在 full-auto 放行的依据）
            self.session_env_with_mode(&call.session_id, mode)
        } else {
            self.env.clone()
        };
        // ⑥ 分发执行（未注册兜底 8002）。catch_unwind 兜底（8027，2026-11-23）：
        // builtin 实现 panic（现场：search_files 行截断落在多字节字符中间）裸穿会
        // 杀掉会话循环线程——tool.result/turn.end 永不发出，UI 永久「执行中」且
        // 「停止」旗标无人读取＝无法停止。panic 就地转工具错误，本轮继续收口。
        let source_read = is_source_read(&call.name, &args);
        let result: Result<ExecOutput, ToolBlock> =
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                match call.name.as_str() {
                    "read_file" => builtin::fs::read_file(&env, &args),
                    "list_dir" => builtin::fs::list_dir(&env, &args),
                    "write_file" => builtin::fs::write_file(&env, &args),
                    "edit_file" => builtin::fs::edit_file(&env, &args),
                    "glob_files" => builtin::search::glob_files(&env, &args),
                    "grep_files" => builtin::search::grep_files(&env, &args),
                    "run_command" => match &call.cancel {
                        // 取消令牌在手（子 agent 工具路径直达这里）：DetachedCommand
                        // 分片轮询——「停止」即杀子进程，超时口径对齐同步 launcher
                        // （DEFAULT_TIMEOUT_SECS→8023）。无令牌回落阻塞 launcher
                        // （专家执行体/测试桩，行为不变）
                        Some(_) => run_command_cancellable(&env, &args, call),
                        None => builtin::cmd::run(&env, &args),
                    },
                    "vision_analyze" => builtin::vision::analyze(
                        &env,
                        &args,
                        self.config.model.as_ref(),
                        &self.session_model_of(&call.session_id),
                    ),
                    "http_fetch" => builtin::http::fetch(&env, &args),
                    // D47 §1：用户级凭据三件（写/删高危双确认、list 只回键名——无 get）
                    "secret_set" => builtin::secrets::set(&env, &args),
                    "secret_del" => builtin::secrets::del(&env, &args),
                    "secret_list" => builtin::secrets::list(&env, &args),
                    "memory_save" => {
                        let ws = self.session_ws_path(&call.session_id);
                        builtin::memory::save(&env, &args, &call.session_id, ws.as_deref())
                    }
                    // D23/M2：公共层更正（全局，无会话工作区参与）
                    "memory_forget" => builtin::memory::forget(&env, &args, &call.session_id),
                    // D23/M2：项目记忆正文按需拉取（touch last_used）
                    "memory_read" => {
                        let ws = self.session_ws_path(&call.session_id);
                        builtin::memory::read(&env, &args, &call.session_id, ws.as_deref())
                    }
                    // 2026-12-02 记录闭环：项目进度台账增量合并（日常会话无工作目录→拒绝）
                    "progress_update" => {
                        let ws = self.session_ws_path(&call.session_id);
                        builtin::memory::progress_update(
                            &env,
                            &args,
                            &call.session_id,
                            ws.as_deref(),
                        )
                    }
                    // D33 §3.1：技能显式加载（结果=SKILL.md 正文，天然注入下轮上下文；
                    // 未装配索引/未命中走 Ok 降级引导，见 builtin/skill.rs）
                    "skill" => builtin::skill::load(self.config.skills.as_ref(), &args),
                    "skill_manage" => builtin::skill_manage::run(
                        self.config.skills.as_ref(),
                        self.config.skills_dir.as_deref(),
                        self.config.plugins_dir.as_deref(),
                        &args,
                    ),
                    // D22/D26 自省面：已装插件（盘上现扫：启停/版本/技能/命令/专家名）与
                    // MCP server 清单（inventory 内存快照）按插件 ID 合并
                    "list_plugins" => builtin::plugins::list_plugins(
                        self.mcp.as_ref(),
                        self.config.skills.as_ref(),
                        self.config.plugins_dir.as_deref(),
                        &args,
                    ),
                    // 任务感知工作台：工作台登记项目清单（本机登记表实时查询）
                    "list_projects" => builtin::projects::list(self.config.store.as_ref(), &args),
                    // D57 项目进化六件：项目根=会话工作区（session_ws_path，与 memory 工具
                    // 同源），目录=ToolsConfig.evolution_dir；非进化会话工具面本就没有它们
                    "evolution_context" => builtin::evolution::context(
                        self.session_ws_path(&call.session_id).as_deref(),
                        self.config.evolution_dir.as_deref(),
                        self.config.store.as_ref(),
                        &args,
                    ),
                    "evolution_update_doc" => builtin::evolution::update_doc(
                        self.session_ws_path(&call.session_id).as_deref(),
                        self.config.evolution_dir.as_deref(),
                        self.config.store.as_ref(),
                        &args,
                    ),
                    "evolution_opportunity" => builtin::evolution::opportunity(
                        self.session_ws_path(&call.session_id).as_deref(),
                        self.config.evolution_dir.as_deref(),
                        self.config.store.as_ref(),
                        &args,
                    ),
                    "evolution_proposal" => builtin::evolution::proposal(
                        self.session_ws_path(&call.session_id).as_deref(),
                        self.config.evolution_dir.as_deref(),
                        self.config.store.as_ref(),
                        &args,
                    ),
                    "evolution_request_decision" => builtin::evolution::request_decision(
                        self.session_ws_path(&call.session_id).as_deref(),
                        self.config.evolution_dir.as_deref(),
                        self.config.store.as_ref(),
                        &args,
                    ),
                    "evolution_finish_round" => builtin::evolution::finish_round(
                        self.session_ws_path(&call.session_id).as_deref(),
                        self.config.evolution_dir.as_deref(),
                        self.config.store.as_ref(),
                        &args,
                    ),
                    // D57 v3 §5 实施轮收尾件（工具面只属 Scene::EvolutionImplement）
                    "evolution_finish_implement" => builtin::evolution::finish_implement(
                        self.session_ws_path(&call.session_id).as_deref(),
                        self.config.evolution_dir.as_deref(),
                        self.config.store.as_ref(),
                        &args,
                    ),
                    "evolution_suggest" => builtin::evolution::suggest(
                        self.session_ws_path(&call.session_id).as_deref(),
                        self.config.evolution_dir.as_deref(),
                        self.config.store.as_ref(),
                        &args,
                    ),
                    // 采纳已登记项目为会话工作根：校验通过后改会话工作区登记表，
                    // 下个工具调用起 session_env 自动路由到项目目录（相对路径基准/记忆
                    // 分区）；2026-12-15 A+：**写域不动**——先把首见快照固定住，再切根
                    "use_project" => {
                        // 快照必须先于切根固定（否则首次会话环境可能在采纳后才建立，
                        // 把采纳根当成写域）
                        let _ = self.session_env(&call.session_id);
                        builtin::projects::use_project(
                            self.config.store.as_ref(),
                            self.config.session_workspaces.as_ref(),
                            &call.session_id,
                            &args,
                        )
                    }
                    // D57 v5 项目运行十件：项目状态目录与 evolution_* 同一份
                    // （会话工作区 + 工作台登记行 id），写的是应用自己的状态目录
                    "project_snapshot" => builtin::project::snapshot(
                        self.session_ws_path(&call.session_id).as_deref(),
                        self.config.evolution_dir.as_deref(),
                        self.config.store.as_ref(),
                        &args,
                    ),
                    "project_issue_create" => builtin::project::issue_create(
                        self.session_ws_path(&call.session_id).as_deref(),
                        self.config.evolution_dir.as_deref(),
                        self.config.store.as_ref(),
                        &args,
                    ),
                    "project_issue_update" => builtin::project::issue_update(
                        self.session_ws_path(&call.session_id).as_deref(),
                        self.config.evolution_dir.as_deref(),
                        self.config.store.as_ref(),
                        &args,
                    ),
                    "project_issue_merge" => builtin::project::issue_merge(
                        self.session_ws_path(&call.session_id).as_deref(),
                        self.config.evolution_dir.as_deref(),
                        self.config.store.as_ref(),
                        &args,
                    ),
                    "project_issue_split" => builtin::project::issue_split(
                        self.session_ws_path(&call.session_id).as_deref(),
                        self.config.evolution_dir.as_deref(),
                        self.config.store.as_ref(),
                        &args,
                    ),
                    "project_requirement_add" => builtin::project::requirement_add(
                        self.session_ws_path(&call.session_id).as_deref(),
                        self.config.evolution_dir.as_deref(),
                        self.config.store.as_ref(),
                        &args,
                    ),
                    "project_task_create" => builtin::project::task_create(
                        self.session_ws_path(&call.session_id).as_deref(),
                        self.config.evolution_dir.as_deref(),
                        self.config.store.as_ref(),
                        &args,
                    ),
                    "project_task_cancel" => builtin::project::task_cancel(
                        self.session_ws_path(&call.session_id).as_deref(),
                        self.config.evolution_dir.as_deref(),
                        self.config.store.as_ref(),
                        &args,
                    ),
                    // v5.1 负责人指挥四件：停止/补充写 directives.jsonl（壳消费），看进展/读成果纯读文件
                    "project_task_stop" => builtin::project::task_stop(
                        self.session_ws_path(&call.session_id).as_deref(),
                        self.config.evolution_dir.as_deref(),
                        self.config.store.as_ref(),
                        &args,
                    ),
                    "project_task_adjust" => builtin::project::task_adjust(
                        self.session_ws_path(&call.session_id).as_deref(),
                        self.config.evolution_dir.as_deref(),
                        self.config.store.as_ref(),
                        &args,
                    ),
                    "project_worker_recent" => builtin::project::worker_recent(
                        self.session_ws_path(&call.session_id).as_deref(),
                        self.config.evolution_dir.as_deref(),
                        self.config.store.as_ref(),
                        &args,
                    ),
                    "project_task_result" => builtin::project::task_result(
                        self.session_ws_path(&call.session_id).as_deref(),
                        self.config.evolution_dir.as_deref(),
                        self.config.store.as_ref(),
                        &args,
                    ),
                    // worker 面两件：runId 由 claims.json 按会话/任务反查（壳写、RT 只读）
                    "project_worker_note" => builtin::project::worker_note(
                        self.session_ws_path(&call.session_id).as_deref(),
                        self.config.evolution_dir.as_deref(),
                        self.config.store.as_ref(),
                        &call.session_id,
                        &args,
                    ),
                    "project_task_finish" => builtin::project::task_finish(
                        self.session_ws_path(&call.session_id).as_deref(),
                        self.config.evolution_dir.as_deref(),
                        self.config.store.as_ref(),
                        &call.session_id,
                        None,
                        &args,
                    ),
                    // v5 补丁（契约 §11/§14）：到点提醒（壳读 followups.json 起
                    // 【定时汇报】轻回合）与项目文档（与 evolution_* 同一批文件）
                    "project_followup_set" => builtin::project::followup_set(
                        self.session_ws_path(&call.session_id).as_deref(),
                        self.config.evolution_dir.as_deref(),
                        self.config.store.as_ref(),
                        &args,
                    ),
                    "project_doc_list" => builtin::project::doc_list(
                        self.session_ws_path(&call.session_id).as_deref(),
                        self.config.evolution_dir.as_deref(),
                        self.config.store.as_ref(),
                        &args,
                    ),
                    "project_doc_get" => builtin::project::doc_get(
                        self.session_ws_path(&call.session_id).as_deref(),
                        self.config.evolution_dir.as_deref(),
                        self.config.store.as_ref(),
                        &args,
                    ),
                    "project_doc_update" => builtin::project::doc_update(
                        self.session_ws_path(&call.session_id).as_deref(),
                        self.config.evolution_dir.as_deref(),
                        self.config.store.as_ref(),
                        &args,
                    ),
                    // D57 v7 §问人：负责人轮无人值守（ask_user 不在面）——请用户拍板落到
                    // decisions/D-nnn.json + 事项 runState=waiting_decision（重启后仍在）
                    "project_decision_request" => builtin::project::decision_request(
                        self.session_ws_path(&call.session_id).as_deref(),
                        self.config.evolution_dir.as_deref(),
                        self.config.store.as_ref(),
                        &args,
                    ),
                    // 任务感知工作台：历史对话检索/翻页/通读/最近会话（搜索默认排除当前会话）
                    "session_search" => builtin::sessions::search(
                        self.config.store.as_ref(),
                        &call.session_id,
                        &args,
                    ),
                    // mcp.{server}.{tool}（D11 §2.10 dispatch_by_source：网关/外部 MCP 工具；
                    // OBO 由 McpClient 令牌闭包逐请求注入；断连/未注册 → 8002 标灰语义）
                    _ if call.name.starts_with("mcp.") => match &self.mcp {
                        Some(client) => {
                            // 2026-12-02：MCP 调用此前恒报 0ms（duration 硬编码），UI 工具卡
                            // 耗时完全失真——计时与内建工具同口径
                            let started = std::time::Instant::now();
                            // 用户「停止」（2026-12-14）：取消旗随行——此前 MCP 调用
                            // 不看旗，按停止要等 30s 超时或服务端回包
                            let result =
                                client.call_cancellable(&call.name, args, call.cancel.as_deref());
                            let duration_ms = started.elapsed().as_millis() as u64;
                            match result {
                                Ok(out) => Ok(ExecOutput {
                                    summary: out.text,
                                    truncated: false,
                                    exit_code: Some(i32::from(out.is_error)),
                                    duration_ms,
                                }),
                                // 用户停止=流程控制结果（与 run_command 取消同口径：8002 +
                                // [用户停止] 前缀；不喂错误教训连击）
                                Err(e) if e.is_cancelled() || cancel_requested(call) => {
                                    Err(ToolBlock {
                                        code: CODE_NO_PERMISSION_POINT,
                                        message: format!(
                                            "[用户停止] MCP 调用已取消：{}（已等待 {}ms）",
                                            call.name, duration_ms
                                        ),
                                    })
                                }
                                Err(e) => Err(ToolBlock {
                                    code: CODE_NO_PERMISSION_POINT,
                                    message: format!("MCP 调用失败（{e}）"),
                                }),
                            }
                        }
                        None => Err(ToolBlock {
                            code: CODE_NO_PERMISSION_POINT,
                            message: "MCP 未装配（8002）".into(),
                        }),
                    },
                    _ => Err(ToolBlock {
                        code: CODE_NO_PERMISSION_POINT,
                        message: format!("工具 {} 未注册（8002）", call.name),
                    }),
                }
            })) {
                Ok(r) => r,
                Err(payload) => {
                    let msg = payload
                        .downcast_ref::<&str>()
                        .map(|s| (*s).to_string())
                        .or_else(|| payload.downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "未知 panic".into());
                    // 宿主把 stderr 汇入 bbrt.log——留现场第一手 panic 原文便于归因
                    eprintln!("[tools] 工具 {} panic（8027）: {msg}", call.name);
                    Err(ToolBlock {
                        code: CODE_TOOL_PANIC,
                        message: format!("工具 {} 内部崩溃（8027）: {msg}", call.name),
                    })
                }
            };
        let outcome = match result {
            // ⑦ 结果脱敏（先打码再回填上下文/UI；09 §7.2）——工作区源码的
            //    read_file/grep_files 回显只打强特征凭据（见 is_source_read）
            Ok(out) => ToolOutcome::Ok {
                summary: if source_read {
                    bbrt_sec::masking::mask_strong(&out.summary)
                } else {
                    mask(&out.summary)
                },
                truncated: out.truncated,
                exit_code: out.exit_code,
                duration_ms: out.duration_ms,
            },
            Err(b) => blocked(&ToolBlock {
                code: b.code,
                message: mask(&b.message),
            }),
        };
        // 一次性写授权消费（2026-12-15：once=只放行本次调用；session 授权保留）
        self.write_access.consume_once(&call.session_id);
        outcome
    }

    /// D57 v2 §3.3：进化项目每轮子 agent 预算（倾向表）；非进化 → None
    fn evolution_spawn_cap(&self, workspace: &std::path::Path) -> Option<u32> {
        let ws = workspace.to_path_buf();
        builtin::evolution::spawn_cap_for(
            Some(ws.as_path()),
            self.config.evolution_dir.as_deref(),
            self.config.store.as_ref(),
        )
    }

    /// 审批通过后落记忆（§4.2；高危 permanent 由 GrantStore 硬名单拒绝）。
    /// 2026-11-26 读审批化：读工具路由到读授权登记表（once=精确票据 /
    /// session=父目录树；敏感恒精确票据），不走命令级 GrantStore
    fn record_grant(
        &self,
        _mode: bbrt_sec::gate::PermissionMode,
        call: &ToolInvocation,
        scope: GrantScope,
    ) -> Result<(), String> {
        if builtin::read_access::is_read_tool(&call.name) {
            let args = Self::parse_args(call).map_err(|b| b.message)?;
            let env = self.session_env(&call.session_id);
            let target = builtin::read_access::read_target(&env.workspace, &args);
            let resolved = bbrt_sec::sandbox::path::read_realpath(&target);
            let sensitive = bbrt_sec::sandbox::path::is_sensitive_file(&resolved);
            return self
                .read_access
                .record_grant(&call.session_id, &resolved, scope, sensitive);
        }
        let args = Self::parse_args(call).map_err(|b| b.message)?;
        // 写审批（2026-12-15）：目标命中可审批根 → 记写授权（session=整个可写根 /
        // once=精确目标），再照常落 gate 的命令级记忆（两者语义各自成立：写授权
        // 决定白名单，gate 记忆决定不再反复弹同一张卡）
        if builtin::write_access::is_write_tool(&call.name) {
            let env = self.session_env(&call.session_id);
            let targets = builtin::write_access::write_targets_of(&env, &call.name, &args);
            if let Some(roots) = self.write_access.approval_roots(&env, &targets) {
                self.write_access
                    .record_grant(&env, &call.session_id, &roots, &targets, scope)?;
            }
        }
        let pattern = grant_pattern(&call.name, &args);
        // A5 补充：命令命中危险规则 → 拒绝永久（GrantStore 硬名单只覆盖永不全自动工具）
        if scope == GrantScope::Permanent {
            if let Some(cmd) = builtin::cmd::command_text(&args) {
                if let Some(hit) = self.rules.scan(&cmd) {
                    return Err(format!(
                        "高危命令禁止永久记忆（D13-A5）：{}（规则：{}）",
                        cmd, hit.rule.reason
                    ));
                }
            }
        }
        let grant = Grant {
            tool: call.name.clone(),
            pattern,
            scope,
            granted_at_ms: builtin::now_ms(),
        };
        self.grants.insert(grant).map_err(|e| e.to_string())
    }

    /// 工具清单（assemble 注入模型 tools 参数）
    fn tool_specs(&self) -> Vec<bbrt_aigw::ToolSpec> {
        self.registry
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .specs()
    }

    fn tool_read_only(&self, name: &str) -> bool {
        self.registry
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .get(name)
            .map(|d| d.read_only)
            .unwrap_or(false)
    }

    /// 用户随消息附带登记（2026-11-26：附件=用户亲自授权，工作区外读不弹卡）
    fn register_attachments(&self, session_id: &str, attachments: &[bbrt_context::AttachmentRef]) {
        self.read_access
            .register_attachments(session_id, attachments);
    }

    /// 会话当前模型登记（vision_analyze 看图跟随主对话模型；每轮 turn 开始与
    /// switch_model 时推送，幂等覆写）
    fn set_session_model(&self, session_id: &str, model: &str) {
        self.session_models
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(session_id.to_string(), model.to_string());
    }
}

// ---------------------------------------------------------------------------
// 辅助
// ---------------------------------------------------------------------------

/// 未注册工具报错文案（2026-12-02 断连静默降级修复；2026-12-31 补原因与指引）：
/// `mcp.{server}.*` 前缀时点名 server 状态——在配置表但未连通 → 报「当前断连
/// （最近一次连接失败原因）——可行动提示」；已连通但服务端没这个工具 → 点明；
/// 不在配置表 → 报「未配置」。模型拿到真实原因可向用户如实转告。
/// 其余工具名维持原文案
fn unregistered_msg(mcp: Option<&std::sync::Arc<bbrt_mcp::McpClient>>, name: &str) -> String {
    if let Some(server) = name
        .strip_prefix("mcp.")
        .and_then(|rest| rest.split('.').next())
    {
        let info = mcp.and_then(|c| c.inventory().into_iter().find(|s| s.name == server));
        return match info {
            Some(info) if !info.connected => {
                let why = info
                    .last_error
                    .unwrap_or_else(|| "尚未连接".to_string());
                format!(
                    "工具 {name} 未注册（8002）：MCP server {server} 当前断连（{why}）——{}",
                    bbrt_mcp::connect_error_hint(&why)
                )
            }
            Some(_) => format!(
                "工具 {name} 未注册（8002）：MCP server {server} 已连通，但服务端没有这个工具（插件/服务端工具清单可能已变化）"
            ),
            None => format!("工具 {name} 未注册（8002）：MCP server {server} 未配置（未安装或已卸载）"),
        };
    }
    format!("工具 {name} 未注册（8002）")
}

/// 内建 + MCP 发现合并出注册表（构造期与 reload_mcp 热重建共用；D26 OQ-3）
fn build_registry(config: &ToolsConfig) -> ToolRegistry {
    let mut registry = ToolRegistry::builtin();
    register_mcp_tools(&mut registry, config);
    registry
}

/// MCP 发现条目 → ToolDef（纯映射；D14 §6.1）：风险级沿用 server 清单声明
/// （缺失默认 Medium）；动作类别按风险粗映射——Low→ReadOnly（矩阵放行）、
/// Medium→NetworkEgress（远程调用语义，ask/确认档）、High→CorpWrite
/// （公司域写全模式确认；09 §3.1 治理属性权威源不变）
/// MCP 条目 → ToolDef。风险级按 discovery 的 x-bbc-risk 保真；动作类别：
/// 标准 `readOnlyHint=true` 归 ReadOnly（只读子 agent 工具面的筛选依据，
/// 优先于风险粗映射），否则 Low→ReadOnly / Medium→NetworkEgress / High→
/// CorpWrite（原映射不变；09 §3.1 治理属性权威源不变）。审批链不读本类别
/// （走 permission_gate 的 static_category），本映射只影响分类元数据与子 agent 筛选
fn mcp_tool_def(t: bbrt_mcp::ToolEntry) -> crate::registry::ToolDef {
    crate::registry::ToolDef {
        name: t.full_name.clone(),
        description: t.description.clone(),
        input_schema: t.input_schema.clone(),
        risk: match t.risk {
            bbrt_protocol::RiskLevel::Low => crate::registry::RiskLevel::Low,
            bbrt_protocol::RiskLevel::Medium => crate::registry::RiskLevel::Medium,
            bbrt_protocol::RiskLevel::High => crate::registry::RiskLevel::High,
        },
        category: if t.read_only {
            bbrt_sec::gate::ActionCategory::ReadOnly
        } else {
            match t.risk {
                bbrt_protocol::RiskLevel::Low => bbrt_sec::gate::ActionCategory::ReadOnly,
                bbrt_protocol::RiskLevel::Medium => bbrt_sec::gate::ActionCategory::NetworkEgress,
                bbrt_protocol::RiskLevel::High => bbrt_sec::gate::ActionCategory::CorpWrite,
            }
        },
        read_only: t.read_only,
    }
}

/// MCP 来源注入（连接期发现 → mcp_tool_def；同名覆盖——MCP 工具全名自带
/// server 命名空间，与内建不冲突）
fn register_mcp_tools(registry: &mut ToolRegistry, config: &ToolsConfig) {
    let Some(client) = &config.mcp else {
        return;
    };
    for t in client.list_tools(&config.mcp_policy) {
        registry.register(mcp_tool_def(t));
    }
}

/// blocked 映射
fn blocked(b: &ToolBlock) -> ToolOutcome {
    ToolOutcome::Blocked {
        code: b.code,
        summary: b.message.clone(),
    }
}

/// 放行来源 → 审计字符串（decision_source）
fn allow_source_str(source: &AllowSource) -> String {
    match source {
        AllowSource::Matrix => "matrix".to_string(),
        AllowSource::Memory { scope, pattern } => {
            format!("memory:{}({pattern})", scope_str(scope))
        }
    }
}

/// scope 字符串（审批卡 options 与审计）
fn scope_str(scope: &GrantScope) -> String {
    match scope {
        GrantScope::Once => "once".to_string(),
        GrantScope::Session => "session".to_string(),
        GrantScope::Permanent => "permanent".to_string(),
    }
}

/// 审批卡预览（§3.4：command 可编辑回传 / diff 摘要 / none）
fn build_preview(name: &str, args: &Value) -> ToolPreview {
    match name {
        "run_command" => ToolPreview {
            kind: "command".into(),
            content: builtin::cmd::command_text(args).unwrap_or_default(),
        },
        "write_file" => {
            let path = args.get("path").and_then(Value::as_str).unwrap_or("");
            let content = args.get("content").and_then(Value::as_str).unwrap_or("");
            ToolPreview {
                kind: "diff".into(),
                content: format!(
                    "写入 {path}（{} 字节）\n{}",
                    content.len(),
                    head(content, 400)
                ),
            }
        }
        "edit_file" => {
            let old = args.get("old").and_then(Value::as_str).unwrap_or("");
            let new = args.get("new").and_then(Value::as_str).unwrap_or("");
            let targets = match args.get("files").and_then(Value::as_array) {
                Some(files) => format!(
                    "{} 个文件：{}",
                    files.len(),
                    files
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("、")
                ),
                None => args
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            };
            ToolPreview {
                kind: "diff".into(),
                content: format!("编辑 {targets}\n- {}\n+ {}", head(old, 200), head(new, 200)),
            }
        }
        _ => ToolPreview {
            kind: "none".into(),
            content: String::new(),
        },
    }
}

/// 头部截断（按字符数，UTF-8 安全）
fn head(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

/// 写审批卡（2026-12-15 用户拍板）：目标命中「可审批的可写根」（已登记项目/
/// 用户工作空间）而当前会话尚未获授权时出卡；gate 放行后的追加判定与 gate
/// Confirm 的改写共用本函数（`gate_reason` 非空=合并 gate 的判定文案）。
/// 自由函数而非方法：PipelineExecutor 的 trait impl 只能实现 trait 方法
fn write_need_confirm(
    ex: &PipelineExecutor,
    mode: bbrt_sec::gate::PermissionMode,
    call: &ToolInvocation,
    args: &Value,
    gate_reason: Option<&str>,
    double_confirm: bool,
) -> Option<CheckOutcome> {
    if !builtin::write_access::is_write_tool(&call.name) {
        return None;
    }
    let env = ex.session_env_with_mode(&call.session_id, mode);
    let targets = builtin::write_access::write_targets_of(&env, &call.name, args);
    let builtin::write_access::WriteDecision::NeedsApproval {
        targets,
        roots,
        allow_session,
    } = ex.write_access.decide(&env, &targets)
    else {
        return None;
    };
    let list = targets
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join("、");
    let dirs = roots
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join("、");
    let mut reason = format!(
        "Agent 想写入当前会话工作根之外的路径：{}（可授权目录：{}）。{}",
        list,
        dirs,
        if allow_session {
            "批准后本次可写这些目标，或本会话可写这些目录"
        } else {
            "该目录不在用户工作空间/已登记项目内，只能批准本次"
        }
    );
    if let Some(g) = gate_reason {
        reason.push_str(&format!("；同时命中上一层判定：{g}"));
    }
    Some(CheckOutcome::NeedConfirm {
        reason,
        preview: ToolPreview {
            kind: "write".into(),
            content: list,
        },
        // 2026-12-15 A+：界外路径不给会话级授权
        options: if allow_session {
            vec!["once".into(), "session".into()]
        } else {
            vec!["once".into()]
        },
        double_confirm,
    })
}

/// 授权 pattern 推导：run_command = 命令原文（同调用精确匹配）；
/// 其余工具 = "*"（gate 记忆匹配只对 command 字段取值，路径 pattern 无法生效）
fn grant_pattern(name: &str, args: &Value) -> String {
    if name == "run_command" {
        builtin::cmd::command_text(args).unwrap_or_else(|| "*".to_string())
    } else {
        "*".to_string()
    }
}

/// 结果打码口径（09 §7.2；2026-12-15 修订）：工作区源码的 read_file / grep_files 回显只打
/// 强特征凭据（私钥/JWT/AWS AK），不打赋值型键名——`token = "x"` 这类源码行被打成 `***`
/// 后，模型照抄回显构造 edit_file 的 old 必然未命中。read_file 命中敏感文件名（.env*/*.pem/
/// id_rsa*/*credentials*/.npmrc）仍全量打码；grep_files 本就跳过敏感文件；其余工具全量。
fn is_source_read(tool: &str, args: &Value) -> bool {
    match tool {
        "grep_files" => true,
        "read_file" => args
            .get("path")
            .or_else(|| args.get("file_path"))
            .and_then(|v| v.as_str())
            .map(|p| !bbrt_context::excerpt::is_sensitive_path(p))
            .unwrap_or(false),
        _ => false,
    }
}

#[cfg(test)]
mod mask_policy_tests {
    use super::*;

    #[test]
    fn 源码回显口径_只对非敏感路径的_read_file_与_grep_files() {
        assert!(is_source_read(
            "read_file",
            &serde_json::json!({"path": "a/b.rs"})
        ));
        assert!(is_source_read(
            "read_file",
            &serde_json::json!({"file_path": "a/b.rs"})
        ));
        // 敏感文件名 / 缺 path / 其它工具：全量打码
        assert!(!is_source_read(
            "read_file",
            &serde_json::json!({"path": "x/.env"})
        ));
        assert!(!is_source_read(
            "read_file",
            &serde_json::json!({"path": "k.pem"})
        ));
        assert!(!is_source_read("read_file", &serde_json::json!({})));
        assert!(is_source_read(
            "grep_files",
            &serde_json::json!({"pattern": "x"})
        ));
        assert!(!is_source_read(
            "run_command",
            &serde_json::json!({"command": "cat a.rs"})
        ));
        assert!(!is_source_read(
            "list_dir",
            &serde_json::json!({"path": "."})
        ));
    }
}

#[cfg(test)]
mod registry_reload_tests {
    //! D26 OQ-3 收口单测：MCP 发现→ToolDef 映射 + 注册表热重建语义。
    //! （含真连接的懒连路径由 bbrt-mcp tests/mcp_stdio_test.rs reconfigure 用例覆盖）

    use super::{build_registry, mcp_tool_def, register_mcp_tools};
    use crate::config::ToolsConfig;
    use crate::registry::RiskLevel;
    use bbrt_mcp::{McpClient, ToolEntry};
    use bbrt_sec::gate::ActionCategory;
    use bbrt_session::ToolExecutor;

    fn entry(name: &str, risk: bbrt_protocol::RiskLevel) -> ToolEntry {
        ToolEntry {
            full_name: format!("mcp.fake.{name}"),
            server: "fake".into(),
            name: name.into(),
            description: format!("{name} desc"),
            input_schema: serde_json::json!({"type": "object"}),
            risk,
            read_only: false,
        }
    }

    /// mcp_tool_def 映射（打真函数）：风险粗映射 Low→ReadOnly / Medium→
    /// NetworkEgress / High→CorpWrite；全名/描述/schema 保真；未声明 readOnlyHint
    /// 的 read_only=false（哪怕 risk=low——只读子 agent 只认标准声明）
    #[test]
    fn mcp_tool_def_maps_risk_to_category() {
        let low = mcp_tool_def(entry("low_op", bbrt_protocol::RiskLevel::Low));
        assert_eq!(low.risk, RiskLevel::Low);
        assert_eq!(low.category, ActionCategory::ReadOnly);
        assert!(!low.read_only, "risk=low 不等于只读声明");

        let mid = mcp_tool_def(entry("mid_op", bbrt_protocol::RiskLevel::Medium));
        assert_eq!(mid.risk, RiskLevel::Medium);
        assert_eq!(mid.category, ActionCategory::NetworkEgress);

        let high = mcp_tool_def(entry("high_op", bbrt_protocol::RiskLevel::High));
        assert_eq!(high.name, "mcp.fake.high_op");
        assert_eq!(high.risk, RiskLevel::High);
        assert_eq!(high.category, ActionCategory::CorpWrite);
        assert_eq!(high.input_schema, serde_json::json!({"type": "object"}));
    }

    /// 标准 readOnlyHint=true：read_only=true 且类别归 ReadOnly（优先于风险粗映射
    /// ——声明只读的 high 风险工具也进只读面）
    #[test]
    fn mcp_tool_def_read_only_hint_wins() {
        let mut e = entry("search", bbrt_protocol::RiskLevel::High);
        e.read_only = true;
        let d = mcp_tool_def(e);
        assert!(d.read_only);
        assert_eq!(d.category, ActionCategory::ReadOnly);
        assert_eq!(d.risk, RiskLevel::High, "风险级保真不受只读声明影响");
    }

    /// mcp 未装配：reload_mcp 幂等无 panic，注册表=纯内建
    #[test]
    fn reload_without_mcp_keeps_builtin() {
        let ex = crate::PipelineExecutor::new(ToolsConfig::new("."));
        let before = ex.registry();
        ex.reload_mcp();
        assert_eq!(
            ToolExecutor::tool_specs(&ex).len(),
            before.specs().len(),
            "无 MCP 时重建=内建不变"
        );
        assert!(before.get("read_file").is_some(), "内建工具应在册");
    }

    /// 空 client（无 server 配置）：reload_mcp 后仍=内建（list_tools 空）
    #[test]
    fn reload_with_empty_client_keeps_builtin() {
        let (client, _) =
            McpClient::connect(&[], bbrt_mcp::no_token(), std::sync::Arc::new(Vec::new));
        let mut cfg = ToolsConfig::new(".");
        cfg.mcp = Some(std::sync::Arc::new(client));
        let ex = crate::PipelineExecutor::new(cfg);
        ex.reload_mcp();
        assert!(
            ex.registry().names().iter().all(|n| !n.starts_with("mcp.")),
            "空连接表不应有 mcp.* 工具"
        );
    }

    /// register_mcp_tools 空 config（mcp=None）早退不 panic
    #[test]
    fn register_mcp_tools_without_client_is_noop() {
        let cfg = ToolsConfig::new(".");
        let mut reg = crate::registry::ToolRegistry::builtin();
        register_mcp_tools(&mut reg, &cfg);
        assert!(reg.names().iter().all(|n| !n.starts_with("mcp.")));
    }

    /// build_registry 与构造期一致（同一来源函数——回归护栏）
    #[test]
    fn build_registry_matches_builtin_when_no_mcp() {
        let cfg = ToolsConfig::new(".");
        let reg = build_registry(&cfg);
        let via_new = crate::PipelineExecutor::new(ToolsConfig::new("."));
        let mut a = reg
            .names()
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>();
        let mut b = via_new
            .registry()
            .names()
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>();
        a.sort_unstable();
        b.sort_unstable();
        assert_eq!(a, b);
    }
}

/// 8002 断连点名（2026-12-02 断连静默降级修复）：未注册的 mcp.{server}.* 工具
/// 按 server 在册状态区分「当前断连」与「未配置」，模型调用拿到真实原因可如实
/// 应对（2026-12-03 [Plugin status] 主动注入退役，此为断连感知唯一通道）
#[cfg(test)]
mod plugin_status_tests {
    use super::unregistered_msg;
    use crate::config::ToolsConfig;
    use bbrt_mcp::{McpClient, McpServerConfig, ServerMeta, TransportConfig};
    use bbrt_sec::gate::PermissionMode;
    use bbrt_session::executor::{CheckOutcome, ToolExecutor, ToolInvocation};

    /// 带「phebs 断连 + corp 已知」配置的 client：reconfigure 不主动连接，
    /// conns 表空 → 两 server 都 disconnected（inventory 如实反映配置表×连接态）
    fn disconnected_client() -> std::sync::Arc<McpClient> {
        let (client, _) =
            McpClient::connect(&[], bbrt_mcp::no_token(), std::sync::Arc::new(Vec::new));
        client.reconfigure(vec![
            McpServerConfig {
                name: "phebs".into(),
                transport: TransportConfig::Http {
                    base_url: "http://127.0.0.1:9/mcp".into(),
                    headers: vec![],
                    audience: None,
                },
                audience: None,
                meta: Some(ServerMeta {
                    source: "plugin".into(),
                    plugin_id: Some("xiaohailing_plugin_phebs".into()),
                    plugin_name: Some("代码检索".into()),
                    version: Some("0.3.0".into()),
                }),
            },
            McpServerConfig {
                name: "corp".into(),
                transport: TransportConfig::Http {
                    base_url: "http://127.0.0.1:9/mcp/corp".into(),
                    headers: vec![],
                    audience: None,
                },
                audience: None,
                meta: Some(ServerMeta {
                    source: "corp".into(),
                    plugin_id: None,
                    plugin_name: None,
                    version: None,
                }),
            },
        ]);
        std::sync::Arc::new(client)
    }

    fn executor_with(client: std::sync::Arc<McpClient>) -> crate::PipelineExecutor {
        let mut cfg = ToolsConfig::new(".");
        cfg.mcp = Some(client);
        crate::PipelineExecutor::new(cfg)
    }

    fn invocation(name: &str) -> ToolInvocation {
        ToolInvocation {
            call_id: "c-1".into(),
            name: name.into(),
            args_json: "{}".into(),
            session_id: "s".into(),
            cancel: None,
        }
    }

    /// 断连 server 的未注册 mcp.* 工具：文案点名「当前断连」
    #[test]
    fn unregistered_mcp_tool_of_disconnected_server_names_it() {
        let ex = executor_with(disconnected_client());
        match ToolExecutor::check(
            &ex,
            PermissionMode::FullAuto,
            &invocation("mcp.phebs.list_repos"),
        ) {
            CheckOutcome::Deny { message, .. } => {
                assert!(message.contains("未注册"), "{message}");
                assert!(message.contains("phebs 当前断连"), "{message}");
            }
            other => panic!("未注册应 Deny：{other:?}"),
        }
    }

    /// 不在配置表的 server：文案点名「未配置」
    #[test]
    fn unregistered_mcp_tool_of_unknown_server_says_unconfigured() {
        let ex = executor_with(disconnected_client());
        match ToolExecutor::check(
            &ex,
            PermissionMode::FullAuto,
            &invocation("mcp.nosuch.tool_x"),
        ) {
            CheckOutcome::Deny { message, .. } => {
                assert!(message.contains("nosuch 未配置"), "{message}");
            }
            other => panic!("未注册应 Deny：{other:?}"),
        }
    }

    /// 非 mcp 前缀的未注册工具：维持原文案（不带 MCP server 状态）
    #[test]
    fn unregistered_plain_tool_keeps_plain_message() {
        let msg = unregistered_msg(None, "read_filex");
        assert_eq!(msg, "工具 read_filex 未注册（8002）");
    }

    /// 未装配 MCP（None）：未注册 mcp 工具报「未配置」（无 MCP 概念非「断连」）
    #[test]
    fn no_mcp_assembly_says_unconfigured() {
        let ex = crate::PipelineExecutor::new(ToolsConfig::new("."));
        match ToolExecutor::check(
            &ex,
            PermissionMode::FullAuto,
            &invocation("mcp.phebs.list_repos"),
        ) {
            CheckOutcome::Deny { message, .. } => {
                assert!(message.contains("phebs 未配置"), "{message}");
            }
            other => panic!("未注册应 Deny：{other:?}"),
        }
    }
}

/// run_command 取消语义（2026-12-03 停止立即生效）：取消令牌置位后两路执行
/// （hybrid 同步等待 / 可取消同步执行）都立即终止子进程返回——此前「停止」
/// 只置旗无人查，回合线程干等命令跑完或等满 300s 转后台窗
#[cfg(test)]
mod run_command_cancel_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    fn executor() -> crate::PipelineExecutor {
        crate::PipelineExecutor::new(ToolsConfig::new("."))
    }

    fn sleep_call(secs: u32) -> ToolInvocation {
        ToolInvocation {
            call_id: "c-cancel".into(),
            name: "run_command".into(),
            args_json: serde_json::json!({ "command": format!("sleep {secs}") }).to_string(),
            session_id: "s".into(),
            cancel: Some(std::sync::Arc::new(AtomicBool::new(false))),
        }
    }

    /// 延迟置旗线程（300ms 后模拟用户点停止）
    fn setter_after(flag: &std::sync::Arc<AtomicBool>) -> std::thread::JoinHandle<()> {
        let flag = std::sync::Arc::clone(flag);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            flag.store(true, Ordering::Relaxed);
        })
    }

    /// hybrid 同步等待：置位即杀——不等命令跑完、不等满转后台死线
    #[test]
    fn handoff_cancel_kills_child_and_returns_promptly() {
        let ex = executor();
        let call = sleep_call(30);
        let setter = setter_after(call.cancel.as_ref().expect("夹具自带令牌"));
        let started = Instant::now();
        match ToolExecutor::execute_or_handoff(
            &ex,
            bbrt_sec::gate::PermissionMode::FullAuto,
            &call,
            300,
        ) {
            bbrt_session::CommandHandoff::Done(ToolOutcome::Blocked { code, summary }) => {
                assert_eq!(code, CODE_NO_PERMISSION_POINT);
                assert!(summary.contains("[用户停止]"), "{summary}");
            }
            other => panic!(
                "置旗后应 Blocked 收口（is_done={}）",
                matches!(other, bbrt_session::CommandHandoff::Done(_))
            ),
        }
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(10),
            "应在 SIGINT 宽限期内返回，实际 {elapsed:?}"
        );
        setter.join().unwrap();
    }

    /// 可取消同步执行（子 agent 路径 tools.execute）：同口径提前收口
    #[test]
    fn execute_cancel_kills_child_and_returns_promptly() {
        let ex = executor();
        let call = sleep_call(30);
        let setter = setter_after(call.cancel.as_ref().expect("夹具自带令牌"));
        let started = Instant::now();
        match ToolExecutor::execute(&ex, bbrt_sec::gate::PermissionMode::FullAuto, &call) {
            ToolOutcome::Blocked { code, summary } => {
                assert_eq!(code, CODE_NO_PERMISSION_POINT);
                assert!(summary.contains("[用户停止]"), "{summary}");
            }
            other => panic!("置旗后应 Blocked 收口：{other:?}"),
        }
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(10),
            "应在 SIGINT 宽限期内返回，实际 {elapsed:?}"
        );
        setter.join().unwrap();
    }

    /// 无令牌维持旧行为（专家执行体/测试桩语义不变）：阻塞到命令完成
    #[test]
    fn no_token_falls_back_to_blocking_launcher() {
        let ex = executor();
        let mut call = sleep_call(0);
        call.cancel = None;
        match ToolExecutor::execute(&ex, bbrt_sec::gate::PermissionMode::FullAuto, &call) {
            ToolOutcome::Ok {
                exit_code: Some(0), ..
            } => {}
            other => panic!("无令牌同步路径应 Ok：{other:?}"),
        }
    }
}
