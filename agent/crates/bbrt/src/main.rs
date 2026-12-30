//! bbrt：Runtime 进程入口（D11 §1.2 装配）。
//!
//! 组装：hostapi stdio 传输 × SessionManager × bbrt-tools 管线 ×
//! bbrt-aigw 客户端 × bbrt-store(SQLite WAL) × bbrt-memory 双轨。
//!
//! 线程模型：主线程阻塞读 stdin 信封（REQ 分发）；user.message 的 turn
//! 在独立线程跑（流式事件经共享写锁即时外发）；审批回执经 BrtSink 的
//! request→session 路由表投递。
//!
//! 环境变量（宿主拉起时注入）：
//! - BBC_RT_DATA_DIR   数据目录（默认 {TMPDIR}/bbrt）
//! - BBC_RT_MACHINE_DIR 机器级目录（规范目录 {appData}/agent-runtime：bbrt.log 与根
//!   工作空间地址索引所在；只进 [Environment] 宿主目录行，无默认）
//!
//! 模型供应商（2026-12-06 模型直连）：地址与密钥**不走环境变量**（`ps` 可见、会落进
//! 崩溃转储），由宿主经 stdin 通知帧 `model.providers` 整代下发，运行时只在内存
//! 持有。原 `BBC_RT_GATEWAY` / `BBC_RT_TOKEN` 两个变量的模型用途随公司 AI 网关退役。

mod bridge;

use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use bbrt_aigw::{AigwClient, ModelRegistryHandle, ProbeResult};
use bbrt_hostapi::handshake;
use bbrt_hostapi::{IdGen, RuntimeHandler, StdioTransport};
use bbrt_memory::MemoryEngine;
use bbrt_protocol::{Envelope, HostToRuntime, RuntimeToHost, AUD_CORP};
use bbrt_session::manager::SteerOutcome;
use bbrt_session::{LoopDeps, SessionManager, StartParams};
use bbrt_store::Store;

use bridge::BrtSink;

fn main() {
    if let Err(e) = run() {
        // fatal：退出前尽力吐 error 信封（D11 §4 error.fatal 语义）
        let _ = writeln!(std::io::stderr(), "bbrt fatal: {e}");
        if let Ok(env) = Envelope::wrap(
            1,
            "r-fatal",
            &RuntimeToHost::Error {
                code: 9000,
                message: e.to_string(),
                fatal: true,
                session_id: None,
                turn: None,
                detail: None,
            },
        ) {
            let mut out = std::io::stdout().lock();
            let _ = bbrt_protocol::codec::write_message(&mut out, &env);
            let _ = out.flush();
        }
        std::process::exit(1);
    }
}

/// stdin/stdout 双工：读独占 stdin 锁；写走全局 stdout()（内部自锁，turn 线程与主线程共用）
struct StdioDuplex {
    input: std::io::StdinLock<'static>,
}
impl Read for StdioDuplex {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.input.read(buf)
    }
}
impl Write for StdioDuplex {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        std::io::stdout().write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        std::io::stdout().flush()
    }
}

fn run() -> Result<(), String> {
    let data_dir = PathBuf::from(std::env::var("BBC_RT_DATA_DIR").unwrap_or_else(|_| {
        std::env::temp_dir()
            .join("bbrt")
            .to_string_lossy()
            .into_owned()
    }));
    // 2026-12-06 模型直连：模型通道不再经公司 AI 网关——BBC_RT_GATEWAY/BBC_RT_TOKEN
    // 的模型用途随网关退役，供应商地址与密钥由宿主经 model.providers 帧下发（运行时
    // 只在内存持有，不落盘）

    std::fs::create_dir_all(&data_dir).map_err(|e| format!("数据目录不可建: {e}"))?;

    // ── 装配 ──
    let store = Arc::new(Mutex::new(
        Store::open(&data_dir.join("runtime.db")).map_err(|e| format!("SQLite 打开失败: {e}"))?,
    ));
    // 启动清扫：上个进程遗留的进行中会话全部收口为 error（否则占名额且无法操作）
    {
        let swept = store
            .lock()
            .unwrap()
            .sweep_interrupted_on_boot()
            .unwrap_or(0);
        if swept > 0 {
            eprintln!("[boot] 清扫上个进程遗留会话 {swept} 个（进行中态→error）");
        }
    }
    let memory = Arc::new(
        // D23/M3：BBC_MEMORY_ROOT 覆盖记忆根（联调隔离——测试期 agent 脏记忆
        // 不污染日常 USER.md；与 BBC_RT_DEFAULT_WORKSPACE 同族 env 模式）
        MemoryEngine::open_root(
            &data_dir,
            std::env::var_os("BBC_MEMORY_ROOT").map(PathBuf::from),
            Arc::new(bbrt_memory::SystemClock),
        )
        .map_err(|e| format!("记忆引擎打开失败: {e}"))?,
    );

    // OBO 动态令牌：宿主 obo.token 写缓存（公司域 MCP/生态出口用；模型通道不用票）
    let obo = Arc::new(std::sync::Mutex::new(bbrt_hostapi::OboCache::default()));
    // MCP client（D11 §2.10 / D14 §6）：BBC_RT_MCP_SERVERS="name=cmd;name2=cmd --flag"
    // （stdio 本地 server v0.1；远程 HTTP 网关接入后扩展）。主体令牌逐请求现取
    // OboCache（D14 §6.2 三层身份）；单 server 连接失败降级不阻塞
    let mcp_configs = parse_mcp_servers(&std::env::var("BBC_RT_MCP_SERVERS").unwrap_or_default());
    let obo_for_mcp = Arc::clone(&obo);
    let mcp_tokens: bbrt_mcp::TokenProvider = Arc::new(move |aud: &str| {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        obo_for_mcp
            .lock()
            .ok()
            .and_then(|c| c.get(aud, now).map(str::to_string))
    });
    // D47 §1.3：用户级凭据 provider——HTTP headers ${SECRET:key} 逐请求现读
    // （壳侧 spawn 时以 BBC_RT_SECRETS_PATH 注入路径；未设置=无凭据可替换）
    let mcp_secrets = bbrt_mcp::secret_provider_from_path(
        std::env::var_os("BBC_RT_SECRETS_PATH").map(PathBuf::from),
    );
    let (mcp_client, mcp_results) = bbrt_mcp::McpClient::connect_with_catalog(
        &mcp_configs,
        mcp_tokens,
        mcp_secrets,
        // 2026-12-31：工具目录缓存落盘——断连/未登录期间仍按目录把工具装配进
        // 模型工具面（RT 重启后也在）
        Some(data_dir.join("eco/mcp/catalog.json")),
    );
    let mcp_client = Arc::new(mcp_client); // dispatch（mcp.config 重配）与工具管线共享
    for (name, r) in &mcp_results {
        if let Err(e) = r {
            eprintln!("[bbrt] MCP server '{name}' 连接降级: {e}");
        }
    }
    // 专家库同步（D14 §5 分发阶段一）：BBC_RT_EXPERTS_URL 指向服务端
    // /api/v1/eco/experts（公开只读）→ 清单 → 逐个下载落 {dataDir}/eco/experts/
    // （ExpertIndex 扫描格式；本地手放文件共存——远端不覆盖本地同名，登记）。
    // 失败降级不阻塞启动（内网断连=沿用上次同步产物）
    if let Ok(base) = std::env::var("BBC_RT_EXPERTS_URL") {
        sync_experts(&data_dir, &base);
    }

    // 技能索引（10 篇 §4.5 + D22/L3）：多根扫描=生态根 {dataDir}/eco/skills
    // + 各启用插件版本目录 skills；tools.reload 热重载同口径
    let skills_index = Arc::new(Mutex::new(bbrt_session::SkillIndex::scan_roots(
        &bbrt_session::skills::skill_roots(
            &data_dir.join("eco/skills"),
            &data_dir.join("eco/plugins"),
        ),
    )));
    // D19 会话工作区表（manager 与 tools 管线共享：start/end 维护，
    // 工具执行按会话解析沙箱根）
    let session_workspaces = bbrt_session::SessionWorkspaces::new();
    // D57 v7 §7.3：零拦截会话表（事项会话；工具管线与 session.start/end 共享）
    let unrestricted_sessions: Arc<std::sync::Mutex<std::collections::HashSet<String>>> =
        Arc::new(std::sync::Mutex::new(std::collections::HashSet::new()));
    // 模型客户端先于工具管线装配（vision_analyze 看图调用与主对话/辅助调用
    // 共用同一 AigwClient 单例）。2026-12-06 模型直连：供应商注册表由宿主经
    // model.providers 帧整代下发（与 SessionManager 共享同一句柄——错误卡定位行与
    // 失效引用自愈要用）；运行时按模型引用解析地址与密钥，直连用户自配的 OpenAI
    // 兼容端点。公司默认档随服务端 AI 网关退役，「默认」=本地默认模型（空引用）
    let models: ModelRegistryHandle = bbrt_aigw::new_registry();
    let model = Arc::new(AigwClient::new(std::sync::Arc::clone(&models)));
    let tools = Arc::new(bbrt_tools::PipelineExecutor::new(bbrt_tools::ToolsConfig {
        // 策略必须显式 Some：None 会被 gate ①按"策略缺失=最严档 Ask"压回
        // （09 §7.4），会话模式全失效（full-auto 仍全量审批的根因）。桌面单机
        // 无租户策略面，空策略=无禁用表+无档位顶，矩阵按会话模式原生生效
        policy: Some(bbrt_sec::gate::ToolPolicy::default()),
        // D19：兜底根置空=未登记会话一切读写被拒（安全失败方向）；真实会话
        // 恒经 session_workspaces 表路由到各自项目目录（修旧全局 "." 占位缺口）
        workspace: PathBuf::new(),
        launcher: None, // D32 起 launcher 无探测/等级概念（None=default 进程执行器）
        memory: Some(memory.clone()),
        // 恒 Some（D22/L3）：空配置零成本（连接表空）。D26 OQ-3 收口：构造期
        // 注册表此刻只有 env 注入的 corp，插件/个人/local 面经 mcp.config 下发
        // 后台 reload_mcp 热重建注入（McpConfig 分支）——无需重启
        mcp: Some(mcp_client.clone()),
        session_workspaces: Some(session_workspaces.clone()),
        // D33 §3.1：skill 工具与组装/tools.reload 热重扫共用同一索引实例
        skills: Some(skills_index.clone()),
        // skill_manage 的写入根（用户级技能生态根；None=工具降级拒绝）
        skills_dir: Some(data_dir.join("eco/skills")),
        // list_plugins 自省面：本机插件根（执行时现扫启停/版本/技能/命令/专家名）
        plugins_dir: Some(data_dir.join("eco/plugins")),
        // D47 §1：用户级凭据文件（secret_set/del/list 的存储 + 沙箱命令 env 透传源）
        secrets_path: Some(data_dir.join("eco/secrets.env")),
        // 任务感知工作台：list_projects / use_project / session_search 的数据源
        // （项目登记表 + 会话事件索引，本机 runtime.db）
        store: Some(store.clone()),
        // D57 项目进化：业务状态根 `{dataDir}/evolution/projects/<ws-id>/`（evolution_*
        // 工具的读写目录；None=工具降级拒绝）
        evolution_dir: Some(data_dir.join("evolution")),
        // vision_analyze：与主对话同一客户端单例（模型按会话登记表路由）
        model: Some(model.clone()),
        // 2026-12-21 用户拍板：系统临时目录的写免审批（测试副产品如
        // `cargo test > /tmp/x.log` 不再逐次弹卡；执行动作本身仍过 gate）
        temp_write_exempt: true,
        // D57 v7 §7.3：事项会话零拦截表（下方 session.start 按 origin 填入、
        // session.end 移除）
        unrestricted_sessions: Some(Arc::clone(&unrestricted_sessions)),
        ..Default::default()
    }));
    // D23/M2：公共层压实器接线（USER.md 超 3000 字时仅软条目进本地默认模型凝缩，
    // 禁止/授权硬条目引擎侧结构性隔离不进 LLM；失败保留旧视图）
    memory.set_compactor(Some(Arc::new(bbrt_session::FastCompactor::new(
        model.clone(),
    ))));

    // 专家库索引（D14/D16 §6 三层配置：本地专家库扫描，含 .override.yaml 覆写
    // 合并）。Arc<Mutex> 共享：tools.reload 热重扫（插件 agents/*.md 翻译落盘后
    // 即时生效）。2026-11-26：快模型选角器已退役（每条消息在主请求前的一次
    // 隐藏模型调用，用户只见「正在处理」）——专家执行体保留、暂无调用方。
    let expert_shared = Arc::new(Mutex::new(bbrt_session::expert::ExpertIndex::scan(
        &data_dir.join("eco/experts"),
    )));

    // 子 agent 的派发入口=spawn_subagents 通用工具（要不要派、每个任务用哪种
    // 类型，由主 Agent 自己判断、以一次工具调用发起；2026-11-26 起不再在主请求
    // 前跑隐藏判定 planner）
    let sink = Arc::new(BrtSink {
        pending: Mutex::new(std::collections::HashMap::new()),
        seq: Mutex::new(0),
    });
    // D50 hooks 总入口：eco/hooks.json + 插件 hooks/hooks.json 两源装载，
    // mtime 指纹每回合入口重扫；后台池落 hook.run 共用 store
    let hooks_sys = std::sync::Arc::new(bbrt_session::hooks::HookSys::new(
        Some(data_dir.clone()),
        store.clone(),
    ));
    let deps = LoopDeps {
        model: model.clone(), // 本体留一份给 dispatch（model.probe 测试连接）
        tools: tools.clone(), // 本体留一份给 dispatch（mcp.config 后台热重建）
        memory: Some(memory.clone()),
        wal: store.clone(),
        sink: sink.clone(),
        hooks: hooks_sys,
        skills: skills_index.clone(),
        budget: Default::default(),
    };
    let mut mgr_build = SessionManager::new(deps, Some(store.clone()));
    mgr_build.workspaces = session_workspaces;
    mgr_build.models = Some(std::sync::Arc::clone(&models));
    let mgr = Arc::new(mgr_build);

    // ── stdio：StdioTransport 双工（写共用全局 stdout）──
    let mut transport = StdioTransport::new(StdioDuplex {
        input: std::io::stdin().lock(),
    });
    let mut ids = IdGen::new();

    // 握手（10s 首条 initialize；版本协商按 D11 §10.2）——handler 提供 capabilities
    let handler = RtHandler {
        mgr: mgr.clone(),
        memory: memory.clone(),
    };
    let _outcome = handshake::handshake(&mut transport, &handler, &mut ids)
        .map_err(|e| format!("握手失败: {e}"))?;

    // runtime.ready（D11 §4：可接收 session.start 信号）
    send(
        &mut ids,
        &RuntimeToHost::RuntimeReady {
            runtime_version: env!("CARGO_PKG_VERSION").into(),
            active_sessions: mgr.active_count() as u32,
            wal_healthy: true,
        },
    );

    // OBO 续签看护（D11 §10.1：到期前 2min 触发 obo.renew；宿主回 obo.token NTF
    // → dispatch 更新缓存 → 模型令牌闭包自动取新值）。REQ 走全局 stdout 直写，
    // 与主循环写路径互不持锁（stdout 内部自锁）
    {
        let obo_watch = Arc::clone(&obo);
        let renew_seq = Arc::new(std::sync::Mutex::new(0u64));
        std::thread::spawn(move || loop {
            std::thread::sleep(std::time::Duration::from_secs(30));
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            // 仅"已有票且任一受众进入到期窗口"才续签：无缓存不请求——宿主在首个需要
            // 票的调用前主动发放（D11 §10.1），空缓存轮询会刷屏。票据代：整代重签
            let needs = obo_watch
                .lock()
                .map(|c| c.needs_renew(now))
                .unwrap_or(false);
            if !needs {
                continue;
            }
            let mut n = renew_seq.lock().unwrap();
            *n += 1;
            if let Ok(env) = Envelope::wrap(
                1,
                format!("r-obo-{n}"),
                &RuntimeToHost::OboRenew {
                    reason: bbrt_protocol::RenewReason::Expiring,
                },
            ) {
                write_env(&env);
            }
        });
    }

    // MCP 补连巡查（2026-12-15）：令牌到位/网络恢复/退避到期后自愈，不必等
    // 下一次装配推送（装插件、登录、mcp.config 都是稀疏事件）。30s 一轮，
    // 退避与在飞去重都在 client 内部——失败不会刷屏、不会重复拉起子进程；
    // 本线程只负责「尝一次」，连接全程不持表锁，不拖累主循环。
    // 2026-12-31：补连成功即重建工具注册表——此前连上后工具面不回来
    // （要等下一次 mcp.config / obo 续签才顺带刷新）
    {
        let mcp_watch = Arc::clone(&mcp_client);
        let tools_watch = Arc::clone(&tools);
        std::thread::Builder::new()
            .name("mcp-connect-watch".into())
            .spawn(move || loop {
                std::thread::sleep(std::time::Duration::from_secs(30));
                let results = mcp_watch.connect_missing();
                if results.iter().any(|(_, r)| r.is_ok()) {
                    eprintln!("[bbrt] MCP server 恢复连通 → 重建工具注册表");
                    tools_watch.reload_mcp();
                }
            })
            .ok();
    }

    // 主循环：阻塞读信封 → 分发（REQ 成对回执带 reply_to）
    let execs: Arc<Mutex<std::collections::HashMap<String, Arc<std::sync::atomic::AtomicBool>>>> =
        Arc::new(Mutex::new(std::collections::HashMap::new()));
    loop {
        let env = match transport.recv() {
            Ok(Some(e)) => e,
            Ok(None) => return Ok(()), // EOF 优雅退出
            Err(_) => continue,        // 坏行：codec 已丢弃（忽略+计数对齐 D11 §4）
        };
        let reply = dispatch(
            &mgr,
            &memory,
            &sink,
            &store,
            &obo,
            &skills_index,
            &expert_shared,
            &tools,
            &mcp_client,
            &model,
            &models,
            &data_dir,
            &execs,
            &unrestricted_sessions,
            &mut ids,
            &env,
        );
        if let Some(msg) = reply {
            if let Ok(mut ack) = Envelope::wrap(1, format!("r-{}", ids.next_id()), &msg) {
                ack.reply_to = Some(env.id.clone());
                write_env(&ack);
            }
        }
    }
}

/// host→runtime 分发；REQ 返回成对回执
/// （宿主协议分发天然多依赖——装配态参数群，阶段二若继续膨胀引入 Ctx 结构体收敛）
#[allow(clippy::too_many_arguments)]
fn dispatch(
    mgr: &Arc<SessionManager>,
    memory: &Arc<MemoryEngine>,
    sink: &Arc<BrtSink>,
    store: &Arc<Mutex<Store>>,
    obo: &Arc<std::sync::Mutex<bbrt_hostapi::OboCache>>,
    skills: &Arc<Mutex<bbrt_session::SkillIndex>>,
    experts: &Arc<Mutex<bbrt_session::expert::ExpertIndex>>,
    tools: &Arc<bbrt_tools::PipelineExecutor>,
    mcp: &Arc<bbrt_mcp::McpClient>,
    model: &Arc<AigwClient>,
    models: &ModelRegistryHandle,
    data_dir: &std::path::Path,
    execs: &Arc<Mutex<std::collections::HashMap<String, Arc<std::sync::atomic::AtomicBool>>>>,
    unrestricted_sessions: &Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
    ids: &mut IdGen,
    env: &Envelope,
) -> Option<RuntimeToHost> {
    let msg: HostToRuntime = match serde_json::from_value(envelope_payload(env)) {
        Ok(m) => m,
        Err(_) => {
            return Some(RuntimeToHost::Error {
                code: 9001,
                message: "payload 解析失败".into(),
                fatal: false,
                session_id: None,
                turn: None,
                detail: None,
            });
        }
    };
    match msg {
        HostToRuntime::Ping => Some(RuntimeToHost::Pong),
        // D57 v6 §5：执行侧自研 executor（与工作台会话完全无关的另一条通道）。
        // 不建会话行、不写 WAL、不跑 hooks、不过 gate——一个 runId 一个线程
        HostToRuntime::ExecStart {
            run_id,
            task_id,
            workspace,
            text,
            model: model_ref,
            max_steps,
            max_minutes,
        } => {
            if workspace.trim().is_empty() {
                return Some(RuntimeToHost::Error {
                    code: 8002,
                    message: "exec.start 缺 workspace（任务目录）".into(),
                    fatal: false,
                    session_id: None,
                    turn: None,
                    detail: None,
                });
            }
            let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
            {
                let mut map = execs.lock().unwrap();
                if map.contains_key(&run_id) {
                    return Some(RuntimeToHost::Error {
                        code: 8002,
                        message: format!("执行体 {run_id} 已在运行"),
                        fatal: false,
                        session_id: None,
                        turn: None,
                        detail: None,
                    });
                }
                map.insert(run_id.clone(), cancel.clone());
            }
            let spec = bbrt_worker::ExecSpec {
                run_id: run_id.clone(),
                task_id,
                workspace: PathBuf::from(workspace),
                evolution_dir: Some(data_dir.join("evolution")),
                text,
                model: model_ref.unwrap_or_default(),
                max_steps: max_steps.unwrap_or(30),
                max_minutes: max_minutes.unwrap_or(30),
                // mode 由 runId 约定（不带新字段，v5 契约不变）：
                // `j-` 前缀=事项判定（一次 chat、零工具）、`p-` 前缀=巡检预筛（只读）
                mode: if run_id.starts_with("j-") {
                    bbrt_worker::ExecMode::Judge
                } else if run_id.starts_with("p-") {
                    bbrt_worker::ExecMode::Probe
                } else {
                    bbrt_worker::ExecMode::Work
                },
            };
            let client = Arc::clone(model);
            let store_for_exec = Arc::clone(store);
            let secrets = Some(data_dir.join("eco/secrets.env"));
            let running = Arc::clone(execs);
            let rid_thread = run_id.clone();
            let rid_emit = run_id.clone();
            let spawn = std::thread::Builder::new()
                .name(format!("bbrt-exec-{run_id}"))
                .spawn(move || {
                    let emit: Arc<dyn Fn(&str, serde_json::Value) + Send + Sync> =
                        Arc::new(move |kind: &str, payload: serde_json::Value| {
                            let msg = RuntimeToHost::ExecEvent {
                                run_id: rid_emit.clone(),
                                kind: kind.to_string(),
                                payload,
                            };
                            send_unseq(&msg);
                        });
                    let out = bbrt_worker::run(
                        spec,
                        client,
                        Some(store_for_exec),
                        secrets,
                        cancel,
                        emit,
                    );
                    eprintln!(
                        "[exec] {} 结束：finished={} steps={} reason={}",
                        rid_thread, out.finished, out.steps, out.reason
                    );
                    running.lock().unwrap().remove(&rid_thread);
                });
            if let Err(e) = spawn {
                execs.lock().unwrap().remove(&run_id);
                return Some(RuntimeToHost::Error {
                    code: 8014,
                    message: format!("执行体线程起不来：{e}"),
                    fatal: false,
                    session_id: None,
                    turn: None,
                    detail: None,
                });
            }
            Some(RuntimeToHost::ExecStarted { run_id })
        }
        HostToRuntime::ExecCancel { run_id } => {
            let ok = match execs.lock().unwrap().get(&run_id) {
                Some(flag) => {
                    flag.store(true, std::sync::atomic::Ordering::Relaxed);
                    true
                }
                None => false,
            };
            Some(RuntimeToHost::ExecCancelled { run_id, ok })
        }
        HostToRuntime::ExecList => Some(RuntimeToHost::ExecListResult {
            runs: execs.lock().unwrap().keys().cloned().collect(),
        }),
        // 宿主发放/续签 agent 票（NTF；D38 票据代——整代覆盖落地，公司域 MCP 通道
        // 自动切换；模型通道不走票，2026-12-06）。
        // 票到齐后同口径热重建注册表（后台线程，模式同 McpConfig 分支）——RT 启动期
        // 连 corp 必无票（OboCache 随进程而生，票据只能由宿主在 ready 后下发），
        // 网关全帧验票拒 → corp 降级；若仅在 McpConfig 时重发现，壳侧 mcp.config
        // 又恒先于 obo.token 发出，重发现仍无票白跑。票据落地是 corp 工具面可见
        // 的唯一可靠时点（续签期重发现顺带自愈启动期网络抖动的降级源）
        HostToRuntime::OboToken { tokens } => {
            if let Ok(mut c) = obo.lock() {
                c.set_generation(
                    tokens
                        .into_iter()
                        .map(|t| bbrt_hostapi::Ticket {
                            audience: t.audience,
                            token: t.token,
                            exp_unix: t.exp,
                            scopes: t.scopes,
                        })
                        .collect(),
                );
            }
            // 票换新后立即重试（先前失败可能只是没票→401，退避不该拦住止血）
            mcp.reset_backoff();
            let tools_bg = Arc::clone(tools);
            std::thread::Builder::new()
                .name("mcp-registry-reload-obo".into())
                .spawn(move || tools_bg.reload_mcp())
                .ok();
            None
        }
        HostToRuntime::Initialize { .. } => Some(RuntimeToHost::InitializeResult {
            runtime_version: env!("CARGO_PKG_VERSION").into(),
            tools: vec![],
            capabilities: vec!["session".into(), "tools".into(), "memory".into()],
        }),
        HostToRuntime::SessionStart {
            session_id,
            workspace,
            mode,
            model,
            history_ref,
            title,
            unattended,
            origin,
            conv_id,
            conv_type,
            display_name,
            ..
        } => {
            // 2026-11-26 单档化：session.start 不再带档位（档位字段退役）——
            // model=直达引用或 None（本地默认模型），旧宿主多带的档位字段被忽略
            let sec_mode = match mode {
                bbrt_protocol::PermissionMode::Ask => bbrt_sec::gate::PermissionMode::Ask,
                bbrt_protocol::PermissionMode::AutoEdit => bbrt_sec::gate::PermissionMode::AutoEdit,
                bbrt_protocol::PermissionMode::FullAuto => bbrt_sec::gate::PermissionMode::FullAuto,
            };
            // 场景判定（2026-11-23 三区块场景提示词）：workspace 非空=项目；
            // origin=embedded=日常对话（带 conv_id/conv_type）；其余（含缺省+
            // 空 workspace 的历史数据）=任务
            let scene = if origin.as_deref() == Some("evolution") && !workspace.is_empty() {
                // D57 项目进化：壳侧进化调度器唤醒的项目负责人轮次（研究/规划场景，
                // 工具面与场景段按 Evolution 收紧）
                bbrt_session::Scene::Evolution
            } else if origin.as_deref() == Some("evolution-implement") && !workspace.is_empty() {
                // D57 v3 §5：壳侧对定稿提案点「采纳并实施」唤醒的实施 worker——
                // 会话根=项目目录，在隔离 worktree 里实施（Scene::EvolutionImplement）
                bbrt_session::Scene::EvolutionImplement
            } else if origin.as_deref() == Some("project-lead") && !workspace.is_empty() {
                // D57 v5：项目助手（常驻协调者）——只指挥项目管理，不亲自执行
                bbrt_session::Scene::ProjectLead
            } else if origin.as_deref() == Some("project-worker") && !workspace.is_empty() {
                // D57 v5：队列领到的一项任务的执行者
                bbrt_session::Scene::ProjectWorker
            } else if origin.as_deref() == Some("project-issue") && !workspace.is_empty() {
                // D57 v7：事项会话（一事项一会话）——description 留给会话首轮
                // 场景段以外的注入（壳侧 nextStep 每轮开跑前注入），这里空串
                bbrt_session::Scene::Issue {
                    description: String::new(),
                }
            } else if !workspace.is_empty() {
                bbrt_session::Scene::Project
            } else if origin.as_deref() == Some("embedded") {
                bbrt_session::Scene::Embedded {
                    conv_id: conv_id.unwrap_or_default(),
                    conv_type: conv_type.unwrap_or_else(|| "single".into()),
                }
            } else {
                bbrt_session::Scene::Task
            };
            // 崩溃恢复（D11 §9.2）：historyRef 指向本地事件镜像 → 先重放再启动
            let restored = history_ref.as_ref().and_then(|_| {
                let guard = store.lock().ok()?;
                let rep = bbrt_session::recover(&guard, &session_id);
                if rep.broken > 0 {
                    send(
                        ids,
                        &RuntimeToHost::Error {
                            code: 8012,
                            message: format!(
                                "重放检测到 {} 处事件断裂，历史为尽力恢复",
                                rep.broken
                            ),
                            fatal: false,
                            session_id: Some(session_id.clone()),
                            turn: None,
                            detail: None,
                        },
                    );
                }
                Some(rep)
            });
            // D57 v7 §7.3：事项会话零拦截（scene 随后被 move 进 StartParams，先取值）
            let is_issue = matches!(scene, bbrt_session::Scene::Issue { .. });
            match mgr.start(
                session_id.clone(),
                StartParams {
                    workspace,
                    mode: sec_mode,
                    model_override: model,
                    // 2026-11-11：宿主可带初始标题（embedded 会话来源名）；缺省=库默认口径
                    title: title.unwrap_or_else(|| "新会话".into()),
                    restored,
                    unattended,
                    scene,
                    display_name: display_name.clone(),
                },
            ) {
                Ok(rep) => {
                    // D57 v7 §7.3：事项会话登记进零拦截表（revive 路径同样命中：
                    // revive 后 workspace/场景不变，仍然零拦截）
                    if is_issue {
                        unrestricted_sessions
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .insert(session_id.clone());
                    }
                    Some(RuntimeToHost::SessionReady {
                        session_id,
                        restored: rep.restored,
                        replayed_events: Some(rep.replayed_events),
                        warnings: vec![],
                    })
                }
                Err(e) => Some(RuntimeToHost::Error {
                    code: 8001,
                    message: e.to_string(),
                    fatal: false,
                    session_id: Some(session_id),
                    turn: None,
                    detail: None,
                }),
            }
        }
        HostToRuntime::UserMessage {
            session_id,
            text,
            attachments,
            thinking,
            slash,
            source,
            bg,
        } => {
            // 来源（D56）：external=外部系统事件——宿主按调用入口定（定时任务/通知自动
            // 分析）；本条消息发起的回合无人值守
            let external = source == Some(bbrt_protocol::MessageSource::External);
            // D57 v6 §2.2：后台回合（巡检/到期/后台回报/定时汇报/重启补跑）标记，
            // 只影响紧随的一次回合（`user.text` 带 bg、上行 session.turn.scope）
            let bg_turn = bg.unwrap_or(false);
            // 协议 Attachment → 上下文 AttachmentRef（字段同构，纯搬运）
            let atts: Vec<bbrt_context::AttachmentRef> = attachments
                .iter()
                .map(|a| bbrt_context::AttachmentRef {
                    path: a.path.clone(),
                    kind: match a.kind {
                        bbrt_protocol::AttachmentKind::Image => bbrt_context::AttachmentKind::Image,
                        bbrt_protocol::AttachmentKind::File => bbrt_context::AttachmentKind::File,
                    },
                    name: a.name.clone(),
                    size: a.size,
                    mime: a.mime.clone(),
                })
                .collect();
            // D49 steer 分流（决策②/⑩）：回合进行中到达的非斜杠消息受理为补充
            // 指令（入队、不打断在跑工具，步界注入）——判定与入队在同一把 runner
            // 锁下；斜杠命令是控制动作不是任务补充，照旧走新回合（运行中 Busy 8001）
            if slash.as_deref().unwrap_or("").is_empty() {
                let src = if external {
                    bbrt_session::loop_runner::SteerSource::External
                } else {
                    bbrt_session::loop_runner::SteerSource::User
                };
                match mgr.steer_as(&session_id, &text, &atts, src) {
                    Ok(SteerOutcome::Accepted(seq)) => {
                        return Some(RuntimeToHost::SteerAccepted { session_id, seq });
                    }
                    Err(bbrt_session::ManagerError::SteerQueueFull) => {
                        return Some(RuntimeToHost::Error {
                            code: 8014,
                            message: bbrt_session::ManagerError::SteerQueueFull.to_string(),
                            fatal: false,
                            session_id: Some(session_id),
                            turn: None,
                            detail: None,
                        });
                    }
                    Ok(SteerOutcome::NotRunning | SteerOutcome::NotFound) => {
                        // 空闲/未装载 → 新回合（NotFound 走下方复活路径）
                    }
                    // Err 只剩队列满（上方已处理）；防御性兜底同走新回合
                    Err(_) => {}
                }
            }
            let mgr2 = mgr.clone();
            let store2 = store.clone();
            let sid = session_id.clone();
            let unrestricted2 = Arc::clone(unrestricted_sessions);
            // turn 独立线程：流式事件经共享 stdout 即时外发
            std::thread::spawn(move || {
                let run = if external {
                    mgr2.run_turn_mode(&sid, &text, &atts, thinking, false, bg_turn)
                } else {
                    mgr2.run_turn_with(&sid, &text, &atts, thinking)
                };
                let report = match run {
                    Ok(r) => r,
                    // 会话复活（2026-11-11 用户裁决：会话=上下文，无不可逆终态）：
                    // ended/error/重启清扫后的会话 input 即复活——从库行还原参数、
                    // 重放事件镜像续上下文后再投本轮
                    Err(bbrt_session::ManagerError::NotFound(_)) => {
                        match revive_session(&store2, &mgr2, &sid, &unrestricted2) {
                            // 复活后仍按来源定值守（D56）：外部事件命中已结束会话 → 无人值守
                            Ok(true) => match if external {
                                mgr2.run_turn_mode(&sid, &text, &atts, thinking, false, bg_turn)
                            } else {
                                mgr2.run_turn_with(&sid, &text, &atts, thinking)
                            } {
                                Ok(r) => r,
                                Err(e) => {
                                    emit_turn_error(&sid, &e.to_string());
                                    return;
                                }
                            },
                            Ok(false) => {
                                emit_turn_error(&sid, "会话不存在（库中无行）");
                                return;
                            }
                            Err(e) => {
                                emit_turn_error(&sid, &e);
                                return;
                            }
                        }
                    }
                    Err(e) => {
                        emit_turn_error(&sid, &e.to_string());
                        return;
                    }
                };
                let _ = report;
            });
            // 回执=状态镜像（D11 §4 user.message"接受入队"）。D49 起不再恒 queued：
            // 回合进行中受理为补充指令时已在上方返回 steer.accepted（不 spawn 线程）
            Some(RuntimeToHost::SessionStateReport {
                session_id,
                state: bbrt_protocol::SessionState::Running,
                reason: "queued".into(),
            })
        }
        HostToRuntime::PermissionResponse {
            request_id,
            decision,
            scope,
            edited_args,
            ..
        } => {
            let resp = bbrt_session::loop_runner::PermissionResponse {
                request_id,
                decision: match decision {
                    bbrt_protocol::Decision::Allow => {
                        bbrt_session::loop_runner::PermissionDecision::Allow
                    }
                    bbrt_protocol::Decision::Deny => {
                        bbrt_session::loop_runner::PermissionDecision::Deny
                    }
                },
                scope: match scope {
                    bbrt_protocol::GrantScope::Once => bbrt_sec::memory::GrantScope::Once,
                    bbrt_protocol::GrantScope::Session => bbrt_sec::memory::GrantScope::Session,
                    bbrt_protocol::GrantScope::Permanent => bbrt_sec::memory::GrantScope::Permanent,
                },
                edited: edited_args.map(|v| v.to_string()),
            };
            // permission.response 无会话字段：按 BrtSink 登记的 request→session 路由表投递
            if let Some(sid) = sink.route_of(&resp.request_id) {
                // 2026-12-24：恢复出的未决审批（重启前就挂着的那张卡）——原回合已死，
                // 补工具结果并续跑；未匹配则走活 runner 通道
                let allow = resp.decision == bbrt_session::loop_runner::PermissionDecision::Allow;
                let summary = if allow {
                    "用户已允许，但应用重启让这次调用没能原地恢复执行——请按原参数重新发起这个调用。".to_string()
                } else {
                    "用户拒绝或会话中断".to_string()
                };
                let handled = mgr
                    .answer_restored_gate(
                        &sid,
                        "permission",
                        &resp.request_id,
                        summary,
                        if allow { "allow" } else { "deny" },
                    )
                    .unwrap_or(false);
                if !handled {
                    let _ = mgr.respond_permission(&sid, resp);
                }
            }
            None // 循环层的 PermissionResolved 镜像事件即回显
        }
        // D20 澄清回答：按 question→session 路由表投递，循环层镜像事件即回显
        HostToRuntime::ClarifyResponse {
            question_id,
            answers,
            free_text,
        } => {
            // 2026-12-24：恢复出的未决提问（重启前就挂着的那张卡）——原回合已死，
            // 把回答补成 ask_user 的工具结果并续跑；未匹配则走活 runner 通道
            let labels = answers.join("、");
            let summary = match free_text.as_deref().map(str::trim) {
                // 与 loop_runner 同口径：选项为空时不出前导「；」
                Some(t) if !t.is_empty() => {
                    if labels.is_empty() { format!("补充：{t}") } else { format!("{labels}；补充：{t}") }
                }
                _ => labels.clone(),
            };
            if let Some(sid) = sink.route_of(&question_id) {
                let handled = mgr
                    .answer_restored_gate(&sid, "clarify", &question_id, format!("用户回答：{summary}"), "answered")
                    .unwrap_or(false);
                if !handled {
                    let ans = bbrt_session::loop_runner::ClarifyAnswer {
                        question_id: question_id.clone(),
                        answers,
                        free_text,
                    };
                    let _ = mgr.respond_clarify(&sid, ans);
                }
            }
            None
        }
        // 2026-11-11：中断当前轮（取代旧 session.pause 用户通道）——置旗即回执，
        // 实际中断在流内/工具间检查点生效，收口以 session.state(idle) 上行为准
        HostToRuntime::SessionInterrupt { session_id } => {
            let _ = mgr.interrupt(&session_id);
            Some(RuntimeToHost::SessionInterrupted { session_id })
        }
        // 中途切权限模式（补协议缺口：此前宿主仅本地记录，门控恒按
        // session.start 时的模式）——NTF 无成对回执，UI 状态宿主本地已改
        // 回合续跑（2026-12-02）：上一回合因 8011 中断后原样重发。可续跑性同步判定
        // （不成立直接回 8002，不让界面先闪「运行中」）；成立则 turn 线程执行，回执
        // 口径同 user.message（状态镜像）。会话复活口径同 user.message（NotFound →
        // 从库行还原后再续：can_resume 是结构性判定，WAL 恢复的历史同样成立）
        HostToRuntime::SessionResume { session_id } => {
            let resume_err = |code: u32, message: String| {
                Some(RuntimeToHost::Error {
                    code,
                    message,
                    fatal: false,
                    session_id: Some(session_id.clone()),
                    turn: None,
                    detail: None,
                })
            };
            match mgr.can_resume(&session_id) {
                Ok(true) => {}
                Ok(false) => {
                    return resume_err(
                        8002,
                        format!("会话 {session_id} 上一回合已正常结束，无需续跑"),
                    )
                }
                Err(bbrt_session::manager::ManagerError::NotFound(_)) => {
                    match revive_session(store, mgr, &session_id, unrestricted_sessions) {
                        Ok(true) => {}
                        Ok(false) => return resume_err(8001, "会话不存在（库中无行）".to_string()),
                        Err(e) => return resume_err(8001, e),
                    }
                    if !matches!(mgr.can_resume(&session_id), Ok(true)) {
                        return resume_err(
                            8002,
                            format!("会话 {session_id} 上一回合已正常结束，无需续跑"),
                        );
                    }
                }
                Err(e) => return resume_err(8002, e.to_string()),
            }
            let mgr2 = mgr.clone();
            let sid = session_id.clone();
            std::thread::spawn(move || {
                if let Err(e) = mgr2.resume_turn(&sid) {
                    // 前置判定后状态已变（竞态窗口极小）——如实上报
                    emit_turn_error(&sid, &e.to_string());
                }
            });
            Some(RuntimeToHost::SessionStateReport {
                session_id,
                state: bbrt_protocol::SessionState::Running,
                reason: "queued".into(),
            })
        }
        HostToRuntime::SessionSetMode { session_id, mode } => {
            let (sec_mode, mode_str) = match mode {
                bbrt_protocol::PermissionMode::Ask => (bbrt_sec::gate::PermissionMode::Ask, "ask"),
                bbrt_protocol::PermissionMode::AutoEdit => {
                    (bbrt_sec::gate::PermissionMode::AutoEdit, "auto-edit")
                }
                bbrt_protocol::PermissionMode::FullAuto => {
                    (bbrt_sec::gate::PermissionMode::FullAuto, "full-auto")
                }
            };
            let _ = mgr.set_mode(&session_id, sec_mode);
            // 持久化（复活/重启按新档恢复）；落库失败不阻断——内存态已生效
            if let Ok(guard) = store.lock() {
                let _ = guard.update_session_mode(&session_id, mode_str);
            }
            None
        }
        // 2026-11-11：会话重命名——直接落库（会话不须在运行态；历史会话也可改名）
        HostToRuntime::SessionRename { session_id, title } => match store.lock() {
            Ok(guard) => match guard.rename_session(&session_id, &title) {
                Ok(0) => Some(RuntimeToHost::Error {
                    code: 8001,
                    message: format!("会话不存在: {session_id}"),
                    fatal: false,
                    session_id: Some(session_id.clone()),
                    turn: None,
                    detail: None,
                }),
                Ok(_) => Some(RuntimeToHost::SessionRenamed {
                    session_id,
                    title: title.trim().chars().take(60).collect::<String>()
                        + if title.trim().chars().count() > 60 {
                            "…"
                        } else {
                            ""
                        },
                }),
                Err(e) => Some(RuntimeToHost::Error {
                    code: 9001,
                    message: e.to_string(),
                    fatal: false,
                    session_id: Some(session_id),
                    turn: None,
                    detail: None,
                }),
            },
            Err(_) => Some(RuntimeToHost::Error {
                code: 9001,
                message: "store 锁中毒".into(),
                fatal: false,
                session_id: Some(session_id),
                turn: None,
                detail: None,
            }),
        },
        HostToRuntime::SessionEnd { session_id, .. } => {
            let _ = mgr.end(&session_id, "");
            unrestricted_sessions
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&session_id);
            Some(RuntimeToHost::SessionEnded {
                session_id,
                summary: String::new(),
            })
        }
        // 会话删除（2026-11-24 工作台需求）：回合进行中拒绝；运行态收口 + 持久层
        // 整体清除（manager.delete：子表/主表/审计文件）
        HostToRuntime::SessionDelete { session_id } => match mgr.delete(&session_id) {
            Ok(()) => Some(RuntimeToHost::SessionDeleted { session_id }),
            Err(bbrt_session::manager::ManagerError::Busy(sid)) => Some(RuntimeToHost::Error {
                code: 8002,
                message: format!("会话回合进行中，请先停止后再删除: {sid}"),
                fatal: false,
                session_id: Some(sid),
                turn: None,
                detail: None,
            }),
            Err(bbrt_session::manager::ManagerError::NotFound(sid)) => Some(RuntimeToHost::Error {
                code: 8001,
                message: format!("会话不存在: {sid}"),
                fatal: false,
                session_id: Some(sid),
                turn: None,
                detail: None,
            }),
            Err(e) => Some(RuntimeToHost::Error {
                code: 9001,
                message: e.to_string(),
                fatal: false,
                session_id: Some(session_id),
                turn: None,
                detail: None,
            }),
        },
        // 消息回退（2026-12-03 工作台消息编辑重发）：回合进行中拒绝 8002（同
        // session.delete 口径——硬删会丢未收口的轮）；目标不存在/原文校验不符
        // 8003（防前端流/WAL 漂移误删）；会话不存在 8001。成功回执即前端刷新
        // 信号（命令同步回路，前端凭回执截断本地流）
        HostToRuntime::SessionRollback {
            session_id,
            user_index,
            expect_text,
        } => match mgr.rollback_to_user(&session_id, user_index, &expect_text) {
            Ok(outcome) => Some(RuntimeToHost::SessionRollbackResult {
                last_usage: outcome.last_usage,
                session_usage: Some(outcome.session_usage),
                session_id,
            }),
            Err(bbrt_session::manager::ManagerError::Busy(sid)) => Some(RuntimeToHost::Error {
                code: 8002,
                message: format!("会话回合进行中，请先停止后再回退: {sid}"),
                fatal: false,
                session_id: Some(sid),
                turn: None,
                detail: None,
            }),
            Err(bbrt_session::manager::ManagerError::NotFound(sid)) => Some(RuntimeToHost::Error {
                code: 8001,
                message: format!("会话不存在: {sid}"),
                fatal: false,
                session_id: Some(sid),
                turn: None,
                detail: None,
            }),
            Err(bbrt_session::manager::ManagerError::Mismatch(sid)) => Some(RuntimeToHost::Error {
                code: 8003,
                message: format!("回退目标不存在或消息已变化，请刷新后重试: {sid}"),
                fatal: false,
                session_id: Some(sid),
                turn: None,
                detail: None,
            }),
            Err(e) => Some(RuntimeToHost::Error {
                code: 9001,
                message: e.to_string(),
                fatal: false,
                session_id: Some(session_id),
                turn: None,
                detail: None,
            }),
        },
        // 会话历史（工作台打开会话加载聊天记录）：直读 WAL——会话不须在运行态，
        // 历史/结束会话同样可查（与 rename 直落库同口径）
        HostToRuntime::SessionHistory { session_id } => {
            // 2026-12-24：重启后打开会话就能看到未决的提问/审批卡——未装载的会话先看一眼
            // WAL：有未决门控就复活它（复活时恢复路径会把卡片重发给宿主）；其余照旧只读。
            // 不无差别复活：看历史是高频只读动作，不能变成“开一个会话就装一个 runner”。
            if matches!(
                mgr.can_resume(&session_id),
                Err(bbrt_session::manager::ManagerError::NotFound(_))
            ) {
                let has_gate = match store.lock() {
                    Ok(g) => bbrt_session::recover(&g, &session_id)
                        .pending_gate
                        .is_some(),
                    Err(_) => false,
                };
                if has_gate {
                    let _ = revive_session(store, mgr, &session_id, unrestricted_sessions);
                }
            }
            // 尾部窗口（D57 v7 §7.1）：长命会话只回放最近一段，不再固定回开头
            let (events, _truncated) = match store.lock() {
                Ok(g) => g
                    .events_tail(&session_id, bbrt_session::RECOVER_WINDOW)
                    .unwrap_or_default(),
                Err(_) => (vec![], 0),
            };
            Some(RuntimeToHost::SessionHistoryResult {
                items: bbrt_session::recovery::wal_history(&events),
                last_usage: bbrt_session::recovery::wal_last_usage(&events),
                session_usage: Some(bbrt_session::recovery::wal_usage_totals(&events)),
                session_id,
            })
        }
        // run 历史（D33 §3.3 子 agent 侧栏回放）：agent_event 按 run_id 过滤
        // 投影——spawn→User / trace→Assistant·Tool；与 session.history 同口径
        // 直读 WAL（run 不须在运行态）
        HostToRuntime::RunHistory { run_id } => {
            let events = match store.lock() {
                Ok(g) => g.events_by_run(&run_id, 10_000).unwrap_or_default(),
                Err(_) => vec![],
            };
            Some(RuntimeToHost::RunHistoryResult {
                items: bbrt_session::recovery::wal_run_history(&events),
                run_id,
            })
        }
        HostToRuntime::MemoryList {
            scope,
            workspace_path,
            ..
        } => {
            // D19 作用域列表：缺省/User=用户级（旧口径兼容）；Project+路径=该项目
            // 分区；Project 无路径=全部分区合并（workspace_name=分区名）
            let mem_items = |entries: Vec<bbrt_memory::MemorySummary>,
                             scope_tag: Option<bbrt_protocol::MemoryScope>,
                             ws_name: Option<String>| {
                entries
                    .into_iter()
                    .map(|e| bbrt_protocol::MemoryListItem {
                        name: e.name,
                        title: e.title,
                        memory_type: match e.mtype {
                            bbrt_memory::MemoryType::User => "user".into(),
                            bbrt_memory::MemoryType::Project => "project".into(),
                            bbrt_memory::MemoryType::Feedback => "feedback".into(),
                            bbrt_memory::MemoryType::Reference => "reference".into(),
                            bbrt_memory::MemoryType::Status => "status".into(),
                        },
                        // MemorySummary.updated_at 为 RFC3339 字符串；协议要毫秒——解析失败回 0（展示层兜底）
                        updated_at: chrono_free_ms(&e.updated_at),
                        hook: e.hook,
                        scope: scope_tag,
                        workspace_name: ws_name.clone(),
                        global_type: None,
                    })
                    .collect::<Vec<_>>()
            };
            let items = match scope {
                Some(bbrt_protocol::MemoryScope::Project) => match workspace_path.as_deref() {
                    Some(p) if !p.is_empty() => {
                        let path = std::path::PathBuf::from(p);
                        let key =
                            bbrt_memory::scope_key(&std::fs::canonicalize(&path).unwrap_or(path));
                        mem_items(
                            memory.list_scoped(Some(std::path::Path::new(p))),
                            Some(bbrt_protocol::MemoryScope::Project),
                            Some(key),
                        )
                    }
                    _ => memory
                        .list_project_partitions()
                        .into_iter()
                        .flat_map(|(key, entries)| {
                            mem_items(
                                entries,
                                Some(bbrt_protocol::MemoryScope::Project),
                                Some(key),
                            )
                        })
                        .collect(),
                },
                _ => {
                    // D23：缺省/User 作用域=公共层 USER.md 压实视图条目——
                    // 直读 replay（带十类标签），删除走 memory.forget
                    memory
                        .global()
                        .replay()
                        .into_iter()
                        .map(|e| bbrt_protocol::MemoryListItem {
                            // name=title=条目全文（forget 的 contains 精确键）
                            name: e.text.clone(),
                            title: e.text.clone(),
                            memory_type: "user".into(),
                            updated_at: 0, // 视图无元数据（D23 拍板 #6）
                            hook: String::new(),
                            scope: None,
                            workspace_name: None,
                            global_type: Some(e.gtype.label().to_string()),
                        })
                        .collect()
                }
            };
            Some(RuntimeToHost::MemoryListResult { items })
        }
        HostToRuntime::MemoryDelete {
            name,
            scope,
            workspace_path,
        } => Some(RuntimeToHost::MemoryDeleteResult {
            ok: memory
                .delete_scoped(
                    match scope {
                        Some(bbrt_protocol::MemoryScope::Project) => {
                            workspace_path.as_deref().map(std::path::Path::new)
                        }
                        _ => None,
                    },
                    &name,
                )
                .unwrap_or(false),
        }),
        // D23 §3.5/M3：公共层条目移除（记忆页撤销按钮；条目粒度 tombstone）
        HostToRuntime::MemoryForget {
            memory_type,
            contains,
        } => {
            let removed = match bbrt_memory::GlobalType::parse(&memory_type) {
                Some(gtype) => memory
                    .forget_global(gtype, &contains, "host-ui")
                    .unwrap_or_default(),
                None => vec![],
            };
            Some(RuntimeToHost::MemoryForgetResult { removed })
        }
        // ── D19 项目/日常双区 ──
        HostToRuntime::WorkspaceRegister { path, name } => {
            // realpath 归一 upsert（同目录重复打开不换身份）；登记后取全行回执
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            let real = std::fs::canonicalize(&path).unwrap_or_else(|_| PathBuf::from(&path));
            let registered = store.lock().ok().and_then(|s| {
                bbrt_session::register_workspace(&s, &real.to_string_lossy(), name.as_deref(), now);
                s.get_workspace_by_path(&real.to_string_lossy())
                    .ok()
                    .flatten()
            });
            match registered {
                Some(w) => Some(RuntimeToHost::WorkspaceRegistered { item: ws_item(&w) }),
                None => Some(RuntimeToHost::Error {
                    code: 8002,
                    message: format!("项目登记失败（存储不可用）: {path}"),
                    fatal: false,
                    session_id: None,
                    turn: None,
                    detail: None,
                }),
            }
        }
        HostToRuntime::WorkspaceList => {
            let items = store
                .lock()
                .ok()
                .and_then(|s| s.list_workspaces().ok())
                .unwrap_or_default()
                .iter()
                .map(ws_item)
                .collect();
            Some(RuntimeToHost::WorkspaceListed { items })
        }
        HostToRuntime::WorkspaceForget { id } => {
            let ok = store
                .lock()
                .ok()
                .and_then(|s| s.remove_workspace(&id).ok())
                .unwrap_or(false);
            Some(RuntimeToHost::WorkspaceForgot { ok })
        }
        HostToRuntime::SessionList { limit, offset } => {
            // D19 持久会话列表（宿主重启恢复数据源；活跃状态由宿主缓存叠加）
            let items = store
                .lock()
                .ok()
                .and_then(|s| {
                    s.list_sessions_with_workspace(limit.unwrap_or(50), offset.unwrap_or(0))
                        .ok()
                })
                .unwrap_or_default()
                .into_iter()
                .map(|r| bbrt_protocol::SessionListItem {
                    id: r.id,
                    title: r.title,
                    workspace: r.workspace,
                    mode: r.mode,
                    form: r.form,
                    conv_id: r.conv_id,
                    origin: r.origin,
                    model_override: r.model_override,
                    status: r.status,
                    created_at: r.created_at,
                    updated_at: r.updated_at,
                    ended_at: r.ended_at,
                    summary: r.summary,
                })
                .collect();
            Some(RuntimeToHost::SessionListed { items })
        }
        // 会话存储占用统计（2026-12-28「会话清理」推荐）：逐会话事件条数 + payload 字节
        HostToRuntime::SessionStorage => {
            let items = store
                .lock()
                .ok()
                .and_then(|s| s.session_storage_stats().ok())
                .unwrap_or_default()
                .into_iter()
                .map(|r| bbrt_protocol::SessionStorageItem {
                    id: r.id,
                    events: r.events,
                    bytes: r.bytes,
                })
                .collect();
            Some(RuntimeToHost::SessionStorageResult { items })
        }
        // 回收库空闲页（2026-12-28「会话清理」）：删完会话后 VACUUM + 截断 WAL。
        // 同步阻塞（数百 MB 库约数秒）——用户显式触发的清理命令才会到这儿
        HostToRuntime::StoreVacuum => match store.lock().map(|s| s.vacuum()) {
            Ok(Ok((before_bytes, after_bytes))) => Some(RuntimeToHost::StoreVacuumResult {
                before_bytes,
                after_bytes,
            }),
            Ok(Err(e)) => Some(RuntimeToHost::Error {
                code: 9001,
                message: format!("整理数据库失败: {e}"),
                fatal: false,
                session_id: None,
                turn: None,
                detail: None,
            }),
            Err(_) => Some(RuntimeToHost::Error {
                code: 9001,
                message: "store 锁中毒".into(),
                fatal: false,
                session_id: None,
                turn: None,
                detail: None,
            }),
        },
        // 供应商清单整代下发（NTF 无回执；2026-12-06 模型直连）。⚠本 match 末尾有
        // 通配臂——漏接的 NTF 会被静默忽略，表现为「尚未配置模型供应商」8013。
        // 帧内容含密钥，不打日志；只记条数
        HostToRuntime::ModelProviders {
            providers,
            default_model,
        } => {
            let registry = bbrt_aigw::ModelRegistry {
                providers: providers
                    .into_iter()
                    .map(|p| bbrt_aigw::ProviderEntry {
                        id: p.id,
                        name: p.name,
                        base_url: p.base_url,
                        api_key: p.api_key,
                        models: p
                            .models
                            .into_iter()
                            .map(|m| bbrt_aigw::ProviderModel {
                                id: m.id,
                                label: m.label,
                            })
                            .collect(),
                        profile: p.profile,
                    })
                    .collect(),
                default_model,
            };
            let valid = match registry.validate() {
                Ok(()) => true,
                Err(problem) => {
                    eprintln!("[model] 宿主下发的供应商清单有问题：{problem}");
                    false
                }
            };
            let count = registry.providers.len();
            bbrt_aigw::replace_registry(models, registry);
            eprintln!(
                "[model] 供应商清单已更新：{count} 个供应商{}",
                if valid {
                    ""
                } else {
                    "（存在上述问题）"
                }
            );
            None
        }
        // 供应商测试连接（REQ→model.probe.result）。探测可能很慢（连不上要等满
        // 30s 连接超时，地址不对还要试 /v1 候选），放后台线程——主循环被占住的话
        // ping 回不上，宿主 5s 就判不健康。回执由该线程直写 stdout（内部自锁），
        // id 与 reply_to 在这里先定好
        HostToRuntime::ModelProbe {
            base_url,
            api_key,
            profile,
        } => {
            let id = format!("r-{}", ids.next_id());
            let reply_to = env.id.clone();
            let model = Arc::clone(model);
            std::thread::Builder::new()
                .name("model-probe".into())
                .spawn(move || {
                    let result = model.probe(&base_url, &api_key, &profile);
                    let msg = probe_result_message(&result);
                    if let Ok(mut env) = Envelope::wrap(1, id, &msg) {
                        env.reply_to = Some(reply_to);
                        write_env(&env);
                    }
                })
                .ok();
            None
        }
        // 模型上下文窗口通报（2026-12-05；NTF 无回执）：宿主按桌面端上下文注册表
        // 解析出的会话当前模型窗口，runtime 据此定预算 W（压缩时机跟模型真实窗口
        // 走）。⚠本 match 末尾有通配臂——漏接的 NTF 会被静默忽略，压缩阈值悄悄
        // 回落默认 128k 且无任何报错
        HostToRuntime::ModelContextWindow {
            session_id,
            model,
            context_window,
            source,
        } => {
            mgr.set_context_window(
                &session_id,
                &model,
                context_window,
                source == bbrt_protocol::ContextWindowSource::Ref,
            );
            None
        }
        HostToRuntime::ModelSwitch {
            session_id,
            model,
            reason,
        } => {
            // model.switched 产生方（D11 §4）：空闲会话切换；turn 中跳过。
            // model=直达引用（0023）透传；缺省=清 override 回本地默认模型
            // （2026-11-26 单档化：档位参数退役，旧宿主多带的档位字段被忽略）
            let reason = reason.as_deref().unwrap_or("user");
            // 会话复活口径同 user.message / session.resume（2026-12-03 真机报修
            // 「切换模型不起作用」）：应用重启后前端打开旧会话只读历史投影
            // （session.history），不发 session.start——RT 会话表里并无该会话。此前
            // 裸 `let _ =` 把 NotFound 吞掉：不发事件、不落库（写库在 sessions.get
            // 之后，走不到），chip 永不更新；而同一会话发消息走 revive 自愈，把缺口
            // 盖成了「只有切模型不灵」。单会话 NotFound → 从库行还原后重试；广播
            // （session_id None）只遍历已装载会话，无此问题
            let first = mgr.switch_model(session_id.as_deref(), model.as_deref(), reason);
            if let (Some(sid), Err(bbrt_session::manager::ManagerError::NotFound(_))) =
                (session_id.as_deref(), &first)
            {
                let revive_err = |code: u32, message: String| {
                    Some(RuntimeToHost::Error {
                        code,
                        message,
                        fatal: false,
                        session_id: Some(sid.to_string()),
                        turn: None,
                        detail: None,
                    })
                };
                match revive_session(store, mgr, sid, unrestricted_sessions) {
                    Ok(true) => {
                        let _ = mgr.switch_model(Some(sid), model.as_deref(), reason);
                    }
                    // 库中无行=真未知会话：此前静默，现如实上报（口径同 session.resume）
                    Ok(false) => {
                        return revive_err(8001, "切换模型失败：会话不存在（库中无行）".into())
                    }
                    Err(e) => return revive_err(8001, format!("切换模型失败：{e}")),
                }
            }
            None
        }
        // 取消后台 run（run.cancel：terminal 后台命令/探查/专家在跑任务统一入口）
        HostToRuntime::RunCancel {
            run_id, graceful, ..
        } => {
            mgr.respond_run_cancel(
                &run_id,
                bbrt_session::loop_runner::BgHostMsg::Cancel { graceful },
            )
            .ok();
            None
        }
        // run 清单（D16 §3.1：agent_run 投影；run 面板/审计检索）
        HostToRuntime::RunsList { session_id } => Some(RuntimeToHost::RunsListResult {
            items: mgr.list_runs(session_id.as_deref()),
        }),
        // 工具/技能热重载（10 篇 §4.5：宿主安装/更新/卸载技能包后 tools.reload
        // {reason:skill}；App/Policy/Plugin 亦触发——生态内容变更的统一失效信号。
        // D22/L3：扫描多根=生态根+各启用插件版本目录。专家索引同口径热重扫
        // （D26 OQ-3 收口：插件 agents/*.md 翻译落盘后即时生效，不再需要重启）
        //
        // 2026-12-15：全盘扫描下沉后台线程（扫描在锁外、换共享索引时只做
        // 代际对比）——原先在本分支内持锁扫全树，装插件时每轮装配都发一条
        // tools.reload，主循环被扫描时间拖住，后续 REQ 排队到宿主 15s 超时
        // （「Runtime 响应超时: workspace.register」）
        HostToRuntime::ToolsReload { .. } => {
            let skills_bg = Arc::clone(skills);
            let experts_bg = Arc::clone(experts);
            let data_bg = data_dir.to_path_buf();
            std::thread::Builder::new()
                .name("tools-reload-index".into())
                .spawn(move || {
                    let scanned =
                        bbrt_session::SkillIndex::scan_roots(&bbrt_session::skills::skill_roots(
                            &data_bg.join("eco/skills"),
                            &data_bg.join("eco/plugins"),
                        ));
                    if let Ok(mut idx) = skills_bg.lock() {
                        // 代际口径（replaced_by）：目录文本真变才 +1
                        *idx = idx.replaced_by(scanned);
                    }
                    let experts_next =
                        bbrt_session::expert::ExpertIndex::scan(&data_bg.join("eco/experts"));
                    if let Ok(mut idx) = experts_bg.lock() {
                        *idx = experts_next;
                    }
                })
                .ok();
            None // 效果经后续轮次注入体现（协议无独立回执变体）
        }
        // MCP 装配动态下发（NTF；D22 §5.3/L3：宿主推全量——系统级+插件级合并、
        // PLUGIN_ROOT 已替换；按名重配=未变保留/变了断开/新增懒连/移除断开）。
        // D26 OQ-3 收口：注册表随后台线程热重建（懒连新 server + 全量工具发现
        // 是慢操作，不阻塞宿主消息循环）——进行中 turn 用旧注册表跑完，下一轮
        // tool_specs() 即新面；卸载/禁用 server 的工具随之移除
        HostToRuntime::McpConfig { servers } => {
            let configs = servers.iter().map(wire_to_mcp_config).collect();
            mcp.reconfigure(configs);
            let tools_bg = Arc::clone(tools);
            std::thread::Builder::new()
                .name("mcp-registry-reload".into())
                .spawn(move || tools_bg.reload_mcp())
                .ok();
            None
        }
        // 个人 MCP server 连接测试（REQ；D26 §6）：一次性 McpConnection 即弃
        // ——TLS/TOKEN 动态注入全走生产代码路径，测的就是真实链路。stdio 冷启动
        // （node ~1s）由宿主 request 侧超时兜底；不套租户策略（测连通与工具发现）
        HostToRuntime::McpTest { server } => {
            let tokens: bbrt_mcp::TokenProvider = {
                let obo = Arc::clone(obo);
                Arc::new(move |aud: &str| {
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    obo.lock()
                        .ok()
                        .and_then(|c| c.get(aud, now).map(str::to_string))
                })
            };
            let cfg = wire_to_mcp_config(&server);
            let name = server.name.clone();
            let mk = |ok: bool, tools: Vec<String>, error: Option<String>| {
                Some(RuntimeToHost::McpTestResult {
                    name: name.clone(),
                    ok,
                    tools,
                    error,
                })
            };
            let mut ok_connected = false;
            let result = match bbrt_mcp::McpConnection::connect(
                &cfg,
                tokens,
                bbrt_mcp::secret_provider_from_path(
                    std::env::var_os("BBC_RT_SECRETS_PATH").map(PathBuf::from),
                ),
            ) {
                Ok(mut conn) => match conn.list_tools() {
                    Ok(tools) => {
                        ok_connected = true;
                        mk(
                            true,
                            // server 侧原工具名（短名；全名= mcp.{name}.{tool} 可推导）
                            tools.into_iter().map(|t| t.name).collect(),
                            None,
                        )
                    }
                    Err(e) => mk(false, vec![], Some(format!("工具发现失败: {e}"))),
                },
                Err(e) => mk(false, vec![], Some(format!("连接失败: {e}"))),
            };
            // 2026-12-31：探测成功（用户刚登录完 / 服务恢复）→ 清退避并热重建
            // 注册表——让「重新检测」真的能拉回工具面，不等 30s 巡查 + 退避阶梯
            if ok_connected {
                mcp.reset_backoff();
                let tools_bg = Arc::clone(tools);
                std::thread::Builder::new()
                    .name("mcp-registry-reload-probe".into())
                    .spawn(move || tools_bg.reload_mcp())
                    .ok();
            }
            result
        }
        _ => None, // 其余 REQ 阶段二；NTF 误投忽略
    }
}

/// 专家库同步：清单（scope=all published）→ 下载 → 落 eco/experts/*.yaml。
/// 文件名 = expert_id 的 '.' 换 '_'（corp.x → corp_x.yaml）；本地同名不
/// 覆盖（用户手改保护）；单条失败跳过继续。
fn sync_experts(data_dir: &std::path::Path, base: &str) {
    let dir = data_dir.join("eco/experts");
    if std::fs::create_dir_all(&dir).is_err() {
        eprintln!("[bbrt] 专家目录不可建，跳过同步");
        return;
    }
    let base = base.trim_end_matches('/');
    let list_url = format!("{base}?scope=all");
    let Ok(list_json) = bbrt_mcp::http::get_text(&list_url) else {
        eprintln!("[bbrt] 专家库清单拉取失败（沿用本地）: {list_url}");
        return;
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&list_json) else {
        eprintln!("[bbrt] 专家库清单解析失败");
        return;
    };
    let empty = vec![];
    let items = v.get("data").and_then(|d| d.as_array()).unwrap_or(&empty);
    let mut synced = 0usize;
    for item in items {
        let (Some(id), Some(expert_id)) = (
            item.get("id").and_then(|x| x.as_str()),
            item.get("expert_id").and_then(|x| x.as_str()),
        ) else {
            continue;
        };
        let dl_url = format!("{base}/{id}/download");
        let Ok(yaml) = bbrt_mcp::http::get_text(&dl_url) else {
            eprintln!("[bbrt] 专家 {expert_id} 下载失败，跳过");
            continue;
        };
        let fname = format!("{}.yaml", expert_id.replace('.', "_"));
        let path = dir.join(&fname);
        if path.exists() {
            continue; // 本地同名不覆盖（手改保护）
        }
        if std::fs::write(&path, &yaml).is_ok() {
            synced += 1;
        }
    }
    if synced > 0 {
        eprintln!("[bbrt] 专家库同步 +{synced}（{dir:?}）");
    }
}

/// mcp.config wire → McpServerConfig（env map → Vec 对，保序无要求）
fn wire_to_mcp_config(w: &bbrt_protocol::McpServerWire) -> bbrt_mcp::McpServerConfig {
    use bbrt_protocol::McpTransportWire;
    let transport = match &w.transport {
        McpTransportWire::Stdio { command, args, env } => bbrt_mcp::TransportConfig::Stdio {
            command: command.clone(),
            args: args.clone(),
            env: env.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        },
        // D38：wire.auth.audience 由宿主装配期显式填（RT 不推导）
        McpTransportWire::Http {
            base_url,
            headers,
            auth,
        } => bbrt_mcp::TransportConfig::Http {
            base_url: base_url.clone(),
            headers: headers
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            audience: auth.as_ref().map(|a| a.audience.clone()),
        },
    };
    let audience = transport_audience(&transport);
    bbrt_mcp::McpServerConfig {
        name: w.name.clone(),
        transport,
        audience,
        // 来源元数据透传（list_plugins 自省面；宿主装配期已填）
        meta: w.meta.as_ref().map(|m| bbrt_mcp::ServerMeta {
            source: m.source.clone(),
            plugin_id: m.plugin_id.clone(),
            plugin_name: m.plugin_name.clone(),
            version: m.version.clone(),
        }),
    }
}

/// 传输配置中的统一身份受众提取（Http 才有；std 恒 None——令牌不进子进程）
fn transport_audience(t: &bbrt_mcp::TransportConfig) -> Option<String> {
    match t {
        bbrt_mcp::TransportConfig::Http { audience, .. } => audience.clone(),
        bbrt_mcp::TransportConfig::Stdio { .. } => None,
    }
}

/// BBC_RT_MCP_SERVERS="corp=http://127.0.0.1:8090/mcp/corp;fake=fake-server --flag"
/// （值 http(s):// 前缀=远程 MCP 端点（公司域 mcpgw 或外部 https server——
/// D26 §5 TLS）；否则=stdio 本地子进程命令行）
fn parse_mcp_servers(raw: &str) -> Vec<bbrt_mcp::McpServerConfig> {
    raw.split(';')
        .filter_map(|seg| {
            let seg = seg.trim();
            if seg.is_empty() {
                return None;
            }
            let (name, target) = seg.split_once('=')?;
            let name = name.trim().to_string();
            if name.is_empty() {
                return None;
            }
            let t = target.trim_start();
            let transport = if t.starts_with("http://") || t.starts_with("https://") {
                bbrt_mcp::TransportConfig::Http {
                    base_url: target.trim().to_string(),
                    headers: vec![], // env 通道无自定义头（插件级经 mcp.config wire 携带）
                    // env 兜底的 corp 走单票制保留受众（宿主 mcp.config 覆盖同值）
                    audience: (name == "corp").then(|| AUD_CORP.to_string()),
                }
            } else {
                let mut parts = target.split_whitespace();
                let command = parts.next()?.to_string();
                bbrt_mcp::TransportConfig::Stdio {
                    command,
                    args: parts.map(str::to_string).collect(),
                    env: vec![],
                }
            };
            let audience = transport_audience(&transport);
            Some(bbrt_mcp::McpServerConfig {
                name,
                transport,
                audience,
                meta: None, // env 兜底通道无来源元数据（corp 由 mcp.config 覆盖补齐）
            })
        })
        .collect()
}

/// D19 agent_workspace 行 → 协议 WorkspaceItem 投影（extra_dirs 不透出）
fn ws_item(w: &bbrt_store::Workspace) -> bbrt_protocol::WorkspaceItem {
    bbrt_protocol::WorkspaceItem {
        id: w.id.clone(),
        path: w.path.clone(),
        name: w.name.clone(),
        is_repo: w.is_repo,
        trusted: w.trusted,
        last_opened_at: w.last_opened_at,
        created_at: w.created_at,
    }
}

/// RFC3339 → 毫秒（无 chrono：手解 YYYY-MM-DDTHH:MM:SS[.fff](Z|+08:00) 简化形）
fn chrono_free_ms(rfc3339: &str) -> u64 {
    let num = |a: usize, b: usize| -> Option<u64> {
        rfc3339.get(a..b).and_then(|s| s.parse::<u64>().ok())
    };
    let parts = (|| -> Option<u64> {
        if rfc3339.len() < 19 {
            return None;
        }
        let (y, mo, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
        let (h, mi, sec) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
        let days = days_from_civil(y as i64, mo as i64, d as i64);
        Some(((days * 86400 + h as i64 * 3600 + mi as i64 * 60 + sec as i64) * 1000) as u64)
    })();
    parts.unwrap_or(0)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn envelope_payload(env: &Envelope) -> serde_json::Value {
    // codec 层已把 type 提升走；消息枚举反序列化需要 type 回填
    let mut v = env.payload.clone();
    if let serde_json::Value::Object(map) = &mut v {
        map.insert(
            "type".into(),
            serde_json::Value::String(env.msg_type.clone()),
        );
    }
    v
}

/// 探测结果（客户端 crate）→ 协议回执：两套类型同构，纯搬运
fn probe_result_message(result: &ProbeResult) -> RuntimeToHost {
    RuntimeToHost::ModelProbeResult {
        status: match result.status {
            bbrt_aigw::ProbeStatus::Ok => bbrt_protocol::ProbeStatus::Ok,
            bbrt_aigw::ProbeStatus::Rejected => bbrt_protocol::ProbeStatus::Rejected,
            bbrt_aigw::ProbeStatus::Unverifiable => bbrt_protocol::ProbeStatus::Unverifiable,
            bbrt_aigw::ProbeStatus::BadEndpoint => bbrt_protocol::ProbeStatus::BadEndpoint,
        },
        elapsed_ms: result.elapsed_ms,
        model_count: result.model_count,
        models: result.models.clone(),
        error: result.error.as_ref().map(|e| bbrt_protocol::ProbeError {
            reason: e.reason.clone(),
            message: e.message.clone(),
        }),
        suggested_base_url: result.suggested_base_url.clone(),
        profile: result.profile.clone(),
    }
}

// ---- stdout 写（全局 stdout()，内部自锁跨线程安全）----

fn write_env(env: &Envelope) {
    let mut out = std::io::stdout();
    let _ = bbrt_protocol::codec::write_message(&mut out, env);
    let _ = out.flush();
}

fn send(ids: &mut IdGen, msg: &RuntimeToHost) {
    if let Ok(env) = Envelope::wrap(1, format!("r-{}", ids.next_id()), msg) {
        write_env(&env);
    }
}

/// 无序号上行（后台线程用：主循环的 IdGen 不共享，自带单调 id）
fn send_unseq(msg: &RuntimeToHost) {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if let Ok(env) = Envelope::wrap(1, format!("r-bg-{n}"), msg) {
        write_env(&env);
    }
}

/// turn 线程内错误上报（无 IdGen 借用权——id 用纳秒时钟保证唯一；stdout 全局锁线程安全）
fn emit_turn_error(session_id: &str, message: &str) {
    let env = Envelope::wrap(
        1,
        format!(
            "r-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ),
        &RuntimeToHost::Error {
            code: 8001,
            message: message.to_string(),
            fatal: false,
            session_id: Some(session_id.to_string()),
            turn: None,
            detail: None,
        },
    );
    if let Ok(env) = env {
        write_env(&env);
    }
}

/// 会话复活（2026-11-11「会话不死」裁决）：库里有行=有历史上下文——行还原
/// workspace/mode/模型/标题，重放事件镜像后经 manager.start 重建运行对象。
/// Ok(false)=库中无行（真·未知会话）；Err=锁/IO 失败细节。
fn revive_session(
    store: &Arc<Mutex<Store>>,
    mgr: &SessionManager,
    session_id: &str,
    unrestricted_sessions: &Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
) -> Result<bool, String> {
    let guard = store.lock().map_err(|e| format!("store 锁中毒: {e}"))?;
    let row = match guard.get_session(session_id).map_err(|e| e.to_string())? {
        Some(r) => r,
        None => return Ok(false), // 库中无行=真未知会话，不复活
    };
    let ws_path = match &row.workspace_id {
        Some(wid) => guard
            .get_workspace(wid)
            .ok()
            .flatten()
            .map(|w| w.path)
            .unwrap_or_default(),
        None => String::new(),
    };
    let replay = bbrt_session::recover(&guard, session_id);
    drop(guard);
    let mode = match row.mode.as_str() {
        "auto-edit" => bbrt_sec::gate::PermissionMode::AutoEdit,
        "full-auto" => bbrt_sec::gate::PermissionMode::FullAuto,
        _ => bbrt_sec::gate::PermissionMode::Ask,
    };
    // 场景还原（2026-11-23）：form+conv_id 还原场景段——runtime 不依赖前端
    // IDB 映射；老数据（form=workbench+空 workspace）落 Task=与改动前行为同
    // 2026-12-24：先看 origin（D57 进化会话：project-lead / project-issue /
    // project-evolution / project-worker）——此前没看它，重启后负责人被还原成
    // 普通 Project 场景（project_* 全被剔），事项会话丢零拦截。
    // 2026-12-25：origin 还可能为 NULL（011/013 的 LIKE 写法是 T-SQL 语法、SQLite 不支持
    // `[..]` 字符类 → 回填 0 行；014 修正回填）——再按壳侧的固定标题前缀兜一层
    // （`[进化] …` 负责人 / `[事项] …` 事项会话），不靠 DB 一定填对。
    let origin = row.origin.as_deref().unwrap_or("");
    let scene = bbrt_session::Scene::from_origin(origin, &ws_path)
        .or_else(|| {
            if ws_path.is_empty() {
                return None;
            }
            if row.title.starts_with("[进化]") {
                Some(bbrt_session::Scene::ProjectLead)
            } else if row.title.starts_with("[事项]") {
                Some(bbrt_session::Scene::Issue {
                    description: String::new(),
                })
            } else {
                None
            }
        })
        .unwrap_or_else(|| {
            if !ws_path.is_empty() {
                bbrt_session::Scene::Project
            } else if row.form == "embedded" {
                bbrt_session::Scene::Embedded {
                    conv_id: row.conv_id.clone().unwrap_or_default(),
                    // conv_type 不落库（场景文案差异小）：缺省 single，创建路径带真值
                    conv_type: "single".into(),
                }
            } else {
                bbrt_session::Scene::Task
            }
        });
    // D57 v7 §7.3：事项会话零拦截——session.start 路径在登记，复活路径同样要登记
    //（此前 revive 后场景变 Project 碰不上这分支，修好场景后把登记补上）
    if matches!(scene, bbrt_session::Scene::Issue { .. }) {
        unrestricted_sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(session_id.to_string());
    }
    mgr.start(
        session_id.to_string(),
        StartParams {
            workspace: ws_path,
            mode,
            model_override: row.model_override,
            title: row.title,
            restored: Some(replay),
            // 恢复路径不带 unattended（WAL 未记录该标记；按普通会话恢复）
            unattended: false,
            scene,
            // 恢复路径（revive）无宿主上下文：身份归属由 hook 侧回落 git config
            display_name: None,
        },
    )
    .map(|_| true)
    .map_err(|e| e.to_string())
}

/// 握手期 capabilities 提供者（后续消息走 dispatch 主循环，不经 serve）
struct RtHandler {
    #[allow(dead_code)]
    mgr: Arc<SessionManager>,
    #[allow(dead_code)]
    memory: Arc<MemoryEngine>,
}
impl RuntimeHandler for RtHandler {
    fn handle(&mut self, _msg: HostToRuntime, _env: &Envelope) -> Option<RuntimeToHost> {
        None // 握手只消费 initialize；回执由 handshake 内部生成
    }
    fn capabilities(&self) -> Vec<String> {
        vec!["session".into(), "tools".into(), "memory".into()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// MCP server 配置双形态：http:// 前缀=远程网关（mcpgw）；否则 stdio 命令行
    #[test]
    fn parse_mcp_servers_http_and_stdio() {
        let cfgs = parse_mcp_servers(
            "corp=http://127.0.0.1:8090/mcp/corp; fake=fake-server --flag --v; bad; =x",
        );
        assert_eq!(cfgs.len(), 2, "坏段（无名/无=）应跳过: {cfgs:?}");
        assert!(matches!(
            &cfgs[0].transport,
            bbrt_mcp::TransportConfig::Http { base_url, .. }
                if base_url == "http://127.0.0.1:8090/mcp/corp",
        ));
        assert_eq!(cfgs[0].name, "corp");
        assert!(matches!(
            &cfgs[1].transport,
            bbrt_mcp::TransportConfig::Stdio { command, args, .. }
                if command == "fake-server" && args == &vec!["--flag".to_string(), "--v".to_string()],
        ));
        assert!(parse_mcp_servers("").is_empty());
        // https 前缀（D26 §5）同样归 Http 形态
        let cfgs = parse_mcp_servers("ext=https://mcp.example.com/mcp");
        assert!(matches!(
            &cfgs[0].transport,
            bbrt_mcp::TransportConfig::Http { base_url, .. }
                if base_url == "https://mcp.example.com/mcp",
        ));
    }

    fn put(path: &std::path::Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    fn scratch(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!(
            "bbrt-skillroots-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    /// 技能根集合：启用插件按清单声明的目录入根，扫得到技能；禁用插件不入
    #[test]
    fn skill_roots_follow_manifest_skills_dir() {
        let data = scratch("roots");
        let base = data.join("eco/plugins/demo");
        put(
            &base.join("1.0.0/.bbc-plugin/plugin.json"),
            r#"{"name":"demo","skills":"./my-skills"}"#,
        );
        put(
            &base.join("1.0.0/my-skills/helper/SKILL.md"),
            "---\nname: 自定义路径技能\ndescription: d\n---\n正文。",
        );
        put(
            &base.join("plugin-state.json"),
            r#"{"activeVersion":"1.0.0","enabled":true}"#,
        );
        let off = data.join("eco/plugins/off");
        put(
            &off.join("1.0.0/skills/x/SKILL.md"),
            "---\nname: 被禁用\n---\n-",
        );
        put(
            &off.join("plugin-state.json"),
            r#"{"activeVersion":"1.0.0","enabled":false}"#,
        );
        let roots =
            bbrt_session::skills::skill_roots(&data.join("eco/skills"), &data.join("eco/plugins"));
        assert!(
            roots.contains(&base.join("1.0.0/my-skills")),
            "声明目录入根: {roots:?}"
        );
        assert!(!roots.iter().any(|r| r.starts_with(&off)), "禁用插件不入根");
        let idx = bbrt_session::SkillIndex::scan_roots(&roots);
        assert!(idx.render_entry("自定义路径技能").is_some());
        let _ = std::fs::remove_dir_all(&data);
    }
}
