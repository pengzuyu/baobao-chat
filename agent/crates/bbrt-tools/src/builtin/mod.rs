//! 内置工具实现（D11 §2.4 builtin/）。
//!
//! 模块划分与工具清单：
//! - [`fs`]：read_file / list_dir / write_file / edit_file
//! - [`search`]：glob_files（文件名/路径 glob）+ grep_files（内容正则，行号+计数）
//! - [`cmd`]：run_command（经 bbrt-sec SandboxLauncher 真实沙箱执行）
//! - [`http`]：http_fetch（跟档门控 + 沙箱 curl）
//! - [`memory`]：memory_save（bbrt-memory W1 模型写入路径）
//! - [`subagent`]：spawn_subagents（子 agent 通用派发薄门面——执行在 session 循环专用路径）
//!
//! git 不设专用工具（2026-11-27 整域退役：模型经 run_command 跑 git，读子命令由
//! shell_readonly 只读分类器自动放行、push 跟档、force 类进危险规则库——
//! 门禁语义在命令层表达，与 zcode/Claude Code 同构）。
//!
//! 各实现返回 [`ExecOutput`]（成功）或 [`ToolBlock`]（带 8020-8026/8002 错误码的阻断），
//! 脱敏统一由 pipeline 第 7 步完成（D11 §6），本层不重复打码——例外是 violation
//! detail（落库/展示前即打码，见 [`ExecEnv::record_violation`]）。

pub mod ask_user;
pub mod cmd;
/// D57 项目进化：负责人回合与进化状态的读写面（只在 Scene::Evolution 会话进工具面）
pub mod evolution;
pub mod fs;
pub mod http;
/// 事项会话授权门（2026-12-29）：改代码 / 推送 / 对外三类动作要先有用户批准
pub mod issue_gate;
pub mod memory;
pub mod plugins;
/// D57 v5 项目运行：项目助手（lead）与任务执行者（worker）的项目状态读写面
/// （只在 Scene::ProjectLead / Scene::ProjectWorker 会话进工具面）
pub mod project;
pub mod projects;
pub(crate) mod read_access;
pub mod search;
pub(crate) mod secrets;
pub mod sessions;
pub mod skill;
pub(crate) mod skill_manage;
pub mod subagent;
pub mod todo;
pub mod vision;
pub(crate) mod write_access;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use bbrt_memory::MemoryEngine;
use bbrt_sec::sandbox::launcher::{MemoryViolationSink, SandboxLauncher, Violation, ViolationKind, ViolationSink};
use bbrt_sec::sandbox::path::PathPolicy;

use crate::registry::ToolRegistry;

/// journal 字符串事件回调类型（file.changed 等；bin 侧转 ActivityEvent 喂被动轨）
pub(crate) type JournalHook = Arc<dyn Fn(&str) + Send + Sync>;

/// 执行环境（PipelineExecutor 构造期从 ToolsConfig 派成，全部工具共享；
/// D19 按会话克隆覆写 workspace/path_policy——多项目会话各自沙箱根互不串门）
#[derive(Clone)]
pub(crate) struct ExecEnv {
    /// 工作区根（规范路径；命令 cwd 默认值）。D19：会话路由后=该项目目录；
    /// 日常会话的 workspace 类工具在 pipeline 层先拦（8020 专用文案）
    pub workspace: PathBuf,
    /// 路径策略（工作区根 + 例外可写；敏感拒读 8026/越界 8020/软链逃逸 8024；
    /// read_roots=恒可信读根，2026-12-04——只供读授权判界内，不进写白名单）
    pub path_policy: PathPolicy,
    /// 沙箱执行器（探测/注入；含降级信息 B11）
    pub launcher: SandboxLauncher,
    /// 记忆引擎（memory_save；None=不可用）
    pub memory: Option<Arc<MemoryEngine>>,
    /// journal 字符串事件回调（修改类先记 file.changed）
    pub journal_hook: Option<JournalHook>,
    /// violation 出口
    pub sink: Arc<dyn ViolationSink>,
    /// 读授权句柄（2026-11-26 读审批化：工作区外读需审批/附件自动授权/敏感红卡；
    /// 界内=工作区根 ∪ 例外目录 ∪ path_policy.read_roots）。
    /// None=未装配（全局兜底 env——读工作区外一律按未授权拦截，与单测/嵌入式旧行为）
    pub read_access: Option<Arc<read_access::SessionReadAccess>>,
    /// 会话当前是否 full-auto（execute 时由 pipeline 按 mode 覆写；工作区外
    /// 非敏感读在 full-auto 放行——2026-11-26 拍板）
    pub full_auto: bool,
    /// 用户级凭据文件（D47 §1：`eco/secrets.env`）。None=未装配（凭据工具降级
    /// 拒绝、沙箱命令不透传）——壳侧按 BBC_RT_DATA_DIR/eco/secrets.env 装配
    pub secrets_path: Option<PathBuf>,
    /// 需审批的可写根（2026-12-15 用户拍板「别的项目也该能读能改，只是要审批」+ 二修
    /// 「不再设置硬拒这种机制，所有的都是审批」）：用户工作空间 ∪ 工作台已登记项目，
    /// 由 pipeline 按会话装配。**命中的目标**审批粒度=这些根（本会话可写整棵树）；
    /// 其余任何路径同样可批，粒度回落目标所在目录（见 [`write_access`]）。批准的可写
    /// 目录由 pipeline 并入 `path_policy.writable_exceptions` 放行；未批准仍 8020
    pub approval_write_roots: Vec<PathBuf>,
    /// 系统临时目录的写是否免审批（2026-12-21 用户拍板）。生产由 pipeline 置 true：
    /// `cargo test > /tmp/x.log` 这类「跑测试的副产品」不再弹卡（临时目录是可丢弃面，
    /// 执行动作本身仍过 gate）。**测试夹具置 false**：tempfile 造的目录本身就在临时区，
    /// 豁免开着会让「界外写应弹卡」的断言全部失真
    pub temp_write_exempt: bool,
    /// 零拦截开关（D57 v6 §5.3，2026-12-23 用户拍板「不要拒绝，做任何事情都允许」）：
    /// **只有自研 executor 传 true**——读授权（工作区外/敏感文件）、写路径
    /// `PathPolicy::validate(Write)`、`run_command` 的 cwd 与写目标预检全部不查。
    /// 工作台会话永远 false（那里靠 gate/审批，不靠它）
    pub unrestricted: bool,
}

impl ExecEnv {
    /// 自研 executor 的执行环境（D57 v6 §5）：零拦截、无读授权句柄、无记忆/无 MCP。
    /// 工作区只用作**默认相对路径基准与命令 cwd**——`unrestricted=true` 下它不再是白名单
    pub(crate) fn for_executor(
        workspace: &std::path::Path,
        secrets_path: Option<std::path::PathBuf>,
        journal_hook: Option<JournalHook>,
    ) -> Self {
        let real = std::fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
        let mut policy = PathPolicy::default();
        policy.workspace_roots = vec![real.clone()];
        Self {
            workspace: real,
            path_policy: policy,
            launcher: SandboxLauncher::new(),
            memory: None,
            journal_hook,
            sink: Arc::new(MemoryViolationSink::new()),
            read_access: None,
            full_auto: true,
            secrets_path,
            approval_write_roots: Vec::new(),
            temp_write_exempt: true,
            unrestricted: true,
        }
    }

    /// D47 §1.3：沙箱命令 env 透传——每次 spawn 现读凭据文件（无缓存），键值
    /// 并入 RunSpec.env（launcher 只设这些键，不继承 RT 进程 env）。读失败=空表
    /// （少透传不少拦截；文件坏行解析侧跳过）
    pub(crate) fn secret_env(&self) -> Vec<(String, String)> {
        match &self.secrets_path {
            Some(p) => bbrt_sec::secrets::load(p)
                .into_iter()
                .map(|e| (e.key, e.value))
                .collect(),
            None => Vec::new(),
        }
    }

    /// 记录一条沙箱违规（detail 先打码再落 sink；09 §5.1 agent_sandbox_violation）
    pub(crate) fn record_violation(
        &self,
        kind: ViolationKind,
        code: u32,
        detail: impl Into<String>,
    ) {
        let masked = bbrt_sec::masking::mask(&detail.into());
        self.sink.append(Violation::now(kind, code, masked));
    }

    /// journal 字符串事件回调（无 hook 静默跳过；事件由 bin 侧转 ActivityEvent 喂被动轨）
    pub(crate) fn emit_journal(&self, event: &str) {
        if let Some(hook) = &self.journal_hook {
            hook(event);
        }
    }
}

/// 工具执行成功产物（D11 §6 步骤 6-8 浓缩；summary 由 pipeline 打码后回填上下文）
#[derive(Debug, Clone)]
pub(crate) struct ExecOutput {
    /// 结果摘要（将被 masking::mask 打码）
    pub summary: String,
    /// 是否发生截断（输出 1MB / 摘录 400 行 / 命中 200 条）
    pub truncated: bool,
    /// 进程退出码（非进程类工具为 None）
    pub exit_code: Option<i32>,
    /// 执行时长（毫秒）
    pub duration_ms: u64,
}

/// 工具执行阻断（携带 09 §6.4 错误码：8002 参数/未注册、8020-8026 沙箱域、8028 钥匙串）
#[derive(Debug, Clone, thiserror::Error)]
#[error("{code}: {message}")]
pub(crate) struct ToolBlock {
    /// 错误码
    pub code: u32,
    /// 人读原因
    pub message: String,
}

/// 阻断快捷构造
pub(crate) fn deny(code: u32, message: impl Into<String>) -> ToolBlock {
    ToolBlock {
        code,
        message: message.into(),
    }
}

/// 计时辅助：闭包执行 → (结果, 毫秒)
pub(crate) fn timed<T>(f: impl FnOnce() -> T) -> (T, u64) {
    let started = Instant::now();
    let out = f();
    (out, started.elapsed().as_millis() as u64)
}

/// epoch 毫秒（授权记忆 granted_at_ms 等审计字段）
pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// 相对路径以工作区根为基准解析（模型产出的相对路径语义 = 工作区内相对路径；
/// 不随 Runtime 进程 cwd 漂移）。2026-11-26：`~`/`~/` 展开 HOME——原实现会把
/// `~/Desktop/a.txt` 拼成 `<workspace>/~/Desktop/a.txt`（读审批化后模型常给
/// home 绝对/波浪线路径，不展开则读授权判定全错）
pub(crate) fn resolve_against(workspace: &std::path::Path, p: &str) -> std::path::PathBuf {
    let trimmed = p.trim();
    let home = |rest: &str| -> std::path::PathBuf {
        let h = std::path::PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/".into()));
        if rest.is_empty() {
            h
        } else {
            h.join(rest.trim_start_matches('/'))
        }
    };
    if trimmed == "~" {
        return home("");
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        return home(rest);
    }
    let path = std::path::Path::new(trimmed);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        workspace.join(path)
    }
}

/// 取字符串参数（trim 非空）
pub(crate) fn str_arg(args: &serde_json::Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// 取非负整数参数
pub(crate) fn usize_arg(args: &serde_json::Value, key: &str) -> Option<usize> {
    args.get(key).and_then(|v| v.as_u64()).map(|v| v as usize)
}

/// Runtime 本地库取锁（中毒锁也取：store 侧失败不该连带拖垮后续所有工具调用）
pub(crate) fn lock_store(
    store: &std::sync::Arc<std::sync::Mutex<bbrt_store::Store>>,
) -> std::sync::MutexGuard<'_, bbrt_store::Store> {
    store.lock().unwrap_or_else(|p| p.into_inner())
}

/// 本地库类工具（list_projects / use_project / session_search）的正常返回
pub(crate) fn ok_output(summary: impl Into<String>) -> ExecOutput {
    ExecOutput {
        summary: summary.into(),
        truncated: false,
        exit_code: None,
        duration_ms: 0,
    }
}

/// 本地库类工具的降级返回：未装配（单测/嵌入式）或查询失败——Ok + exit_code=1
/// （非阻断，list_plugins 降级同款），文案让模型知道下一步
pub(crate) fn degraded_output(summary: impl Into<String>) -> ExecOutput {
    ExecOutput {
        summary: summary.into(),
        truncated: false,
        exit_code: Some(1),
        duration_ms: 0,
    }
}

/// 注册全部内置工具（registry.builtin() 调用）
pub(crate) fn register_all(registry: &mut ToolRegistry) {
    registry.register(fs::read_file_def());
    registry.register(fs::list_dir_def());
    registry.register(fs::write_file_def());
    registry.register(fs::edit_file_def());
    registry.register(search::glob_files_def());
    registry.register(search::grep_files_def());
    registry.register(cmd::run_command_def());
    registry.register(http::http_fetch_def());
    registry.register(memory::memory_save_def());
    registry.register(memory::memory_forget_def());
    registry.register(memory::memory_read_def());
    // 项目进度台账增量维护（2026-12-02 记录闭环：执行体在 pipeline dispatch——
    // 合并走 MemoryEngine::merge_status，护栏原样复用）
    registry.register(memory::progress_update_def());
    registry.register(memory::subagent_adjust_def());
    registry.register(memory::subagent_cancel_def());
    // 统一后台任务体系：等待任意后台任务结果（loop_runner 拦截，仅注册可发现性）
    registry.register(memory::task_wait_def());
    // D20：提问卡（loop_runner 拦截，仅注册可发现性）
    registry.register(ask_user::ask_user_def());
    // D42 §4.8：会话级计划清单（loop_runner 拦截，仅注册可发现性；子 agent 工具面剔除）
    registry.register(todo::todo_def());
    // D33：技能显式加载（执行体在 pipeline dispatch——SkillIndex 经 ToolsConfig 注入）
    registry.register(skill::skill_def());
    // 2026-12-27：用户级技能沉淀入口（create/update/delete——写生态根 + 原地换
    // 索引即写即生效；档位 Medium/FileEdit 与 write_file 同族；子 agent 剔除）
    registry.register(skill_manage::skill_manage_def());
    // D22/D26 自省面收口：已装插件与 MCP server 清单（执行体在 pipeline dispatch）
    registry.register(plugins::list_plugins_def());
    // 任务感知工作台：工作台项目清单 + 采纳已登记项目为会话工作根
    // （执行体在 pipeline dispatch——数据源为 ToolsConfig.store）
    registry.register(projects::list_projects_def());
    registry.register(projects::use_project_def());
    // D57 项目进化六件：上下文 / 认知文档 / 机会 / 提案 / 决策 / 本轮收尾——
    // 工具面只在 Scene::Evolution 会话放开（loop_runner 按场景过滤），子 agent 整体剔除
    registry.register(evolution::context_def());
    registry.register(evolution::update_doc_def());
    registry.register(evolution::opportunity_def());
    registry.register(evolution::proposal_def());
    registry.register(evolution::request_decision_def());
    registry.register(evolution::finish_round_def());
    // D57 v3 §5：实施轮收尾件（仅 Scene::EvolutionImplement 工具面）
    registry.register(evolution::finish_implement_def());
    registry.register(evolution::suggest_def());
    // D57 v5 项目运行十件：快照 / 事项增改合拆 / 要求追加 / 任务建撤 / worker 进展与收尾——
    // 工具面按场景收紧（loop_runner：lead 只留 project_* + ask_user，worker 剔除
    // project_issue_* 与 task_create/cancel）
    registry.register(project::snapshot_def());
    registry.register(project::issue_create_def());
    registry.register(project::issue_update_def());
    registry.register(project::issue_merge_def());
    registry.register(project::issue_split_def());
    registry.register(project::requirement_add_def());
    registry.register(project::task_create_def());
    registry.register(project::task_cancel_def());
    // v5.1 负责人指挥四件（停止/补充/看进展/读成果）
    registry.register(project::task_stop_def());
    registry.register(project::task_adjust_def());
    registry.register(project::worker_recent_def());
    registry.register(project::task_result_def());
    registry.register(project::worker_note_def());
    registry.register(project::task_finish_def());
    // v5 补丁（契约 §11/§14）：到点提醒与项目文档——文档与 evolution_update_doc
    // 同一批文件（GOALS/PRINCIPLES/KNOWLEDGE/OVERVIEW.md），不另建一份
    registry.register(project::followup_set_def());
    // D57 v7 §问人：负责人轮是无人值守（ask_user 不在面），请用户拍板只能走这张
    // 落盘的决策卡（decisions/D-nnn.json——重启后仍在，定夺会叫醒负责人）
    registry.register(project::decision_request_def());
    registry.register(project::doc_list_def());
    registry.register(project::doc_get_def());
    registry.register(project::doc_update_def());
    // 任务感知工作台：历史对话检索/翻页/通读/最近会话（四形态由参数组合推断）
    registry.register(sessions::session_search_def());
    // 子 agent 通用派发入口（loop_runner 拦截，仅注册可发现性；2026-11-26 起由
    // 主 Agent 以工具调用显式发起——前置隐藏判定 planner 退役）
    registry.register(subagent::spawn_subagents_def());
    // 用户级凭据三件（D47 §1：写/删高危双确认、list 只回键名——无 get，值不经模型）
    registry.register(secrets::secret_set_def());
    registry.register(secrets::secret_del_def());
    registry.register(secrets::secret_list_def());
    // 图片识别（2026-12-02）：转述路径——图片经会话附件管线转 data URL 后发给
    // 会话当前模型看图转文字（执行体在 pipeline dispatch——模型客户端经
    // ToolsConfig.model 注入，模型按会话登记表路由）
    registry.register(vision::vision_analyze_def());
}
