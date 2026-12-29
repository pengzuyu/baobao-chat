//! 多会话管理（D11 §2.2 manager.rs）：
//! session.start/end 的存储生命周期（2026-11-24 用户裁决：≤3 活跃名额护栏解除——
//! 「会话不死」后名额只进不出（end 无 UI 入口、idle 复活再占位），把「用过」当
//! 「活跃中」误伤正常使用；资源护栏如需恢复，按「回合进行中」口径重设而非进程内
//! 会话数）；宿主消息分发入口（bin 装配调用；turn 在独立线程跑，
//! 审批回执经 permission_tx 路由表注入——sender 在 start 时克隆入表，
//! receiver 随 runner 被 turn 线程取走，二者互不阻塞）。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, RwLock};

use bbrt_store::Store;

use bbrt_sec::gate::PermissionMode;
use bbrt_store::SessionRow;

use crate::events::SessionEvent;
use crate::loop_runner::{LoopDeps, PermissionResponse, SessionRunner, SteerQueue};
use crate::state::SessionState;

/// D19 会话工作区表（bin 装配共享给 tools 管线做按会话沙箱路由）：
/// session_id → Some(项目目录) / None(日常对话)。克隆共享同一底层表。
#[derive(Clone, Default)]
pub struct SessionWorkspaces(std::sync::Arc<Mutex<HashMap<String, Option<std::path::PathBuf>>>>);

impl SessionWorkspaces {
    pub fn new() -> Self {
        Self::default()
    }

    /// 登记/更新会话工作目录（None=日常）
    pub fn set(&self, session_id: &str, ws: Option<std::path::PathBuf>) {
        self.0.lock().unwrap().insert(session_id.to_string(), ws);
    }

    /// 会话移除（session.end）
    pub fn remove(&self, session_id: &str) {
        self.0.lock().unwrap().remove(session_id);
    }

    /// 查询：None=未登记（工具层回落兜底工作区，兼容无装配测试）；
    /// Some(None)=日常；Some(Some(path))=项目会话
    pub fn get(&self, session_id: &str) -> Option<Option<std::path::PathBuf>> {
        self.0.lock().unwrap().get(session_id).cloned()
    }
}

/// 管理错误（bin 映射为 error 协议消息）
#[derive(Debug, thiserror::Error)]
pub enum ManagerError {
    #[error("会话不存在: {0}")]
    NotFound(String),
    #[error("会话 {0} 正在处理上一条输入")]
    Busy(String),
    #[error("会话 {0} 上一回合已正常结束，无需续跑")]
    NotResumable(String),
    #[error("回退目标不存在或消息已变化，请刷新后重试: {0}")]
    Mismatch(String),
    #[error("存储错误: {0}")]
    Store(String),
    /// 补充指令队列满（D49 决策⑨：16 条/会话，超出同步拒 8014）
    #[error("补充指令排队过多，等当前步骤完成后再发")]
    SteerQueueFull,
}

/// `user.message` 分流结果（D49 决策②）：回合进行中受理为补充指令；否则走原
/// 新回合路径
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SteerOutcome {
    /// 已受理入队（seq=会话内单调序号，`steer.accepted` 回执同值）
    Accepted(u64),
    /// 会话空闲（回合未进行）——调用方走原 run_turn 路径
    NotRunning,
    /// 会话未装载——调用方走复活路径
    NotFound,
}

/// 启动结果摘要（session.ready 回执口径）
#[derive(Debug, Clone, Copy)]
pub struct RestoredSummary {
    pub restored: bool,
    pub replayed_events: u32,
}

/// 消息回退产物（2026-12-03 增）：回退后剩余 WAL 投影的用量，随
/// session.rollback.result 回执上行——前端用回执覆盖本地最近一次用量与
/// 会话累计表，被删回合的量不再残留失真
#[derive(Debug)]
pub struct RollbackOutcome {
    pub last_usage: Option<bbrt_protocol::Usage>,
    pub session_usage: bbrt_protocol::UsageTotals,
}

/// 会话启动参数（宿主 session.start 载荷子集）
pub struct StartParams {
    pub workspace: String,
    pub mode: PermissionMode,
    /// 会话级模型直达引用（0023：p:<provider_id>:<model>；None=本地默认模型）
    pub model_override: Option<String>,
    pub title: String,
    /// 崩溃恢复产物（session.start 带 historyRef 时由装配层先行 recover；
    /// None=全新会话）
    pub restored: Option<crate::recovery::ReplayReport>,
    /// 已退役（D56）：值守改按回合——定时任务/外部事件发起的回合经
    /// [`Manager::run_turn_unattended`] 进入即无人值守，创建时不再设置。字段保留供旧调用方
    /// 编译通过，值被忽略
    pub unattended: bool,
    /// 会话场景（2026-11-23 三区块场景提示词）：创建方判定（workspace 非空=
    /// Project / origin=embedded=Embedded{conv_id} / 其余=Task）。落库 form+
    /// conv_id 供复活还原；注入 runner 拼 SYSTEM_PROMPT 场景段
    pub scene: crate::loop_runner::Scene,
    /// 用户显示名（D50 hooks：stdin bbc_user.name 供记录器做身份归属；
    /// None=hook 侧自回落 git config user.name）
    pub display_name: Option<String>,
}

struct ManagedSession {
    /// turn 线程取走执行、结束归还（None=进行中）
    runner: Mutex<Option<SessionRunner>>,
    /// 中断旗（与 runner.interrupted 同一 Arc 单独存）：回合进行中 runner 被
    /// turn 线程取走（runner=None），interrupt() 若只对 runner 置旗则永远置
    /// 不上——停止按钮全链路回执"成功"却无效果。持 Arc 才能穿透取走窗口
    interrupt_flag: Arc<AtomicBool>,
    /// 权限模式（与 runner.mode 同一 RwLock 单独存，同中断旗理由）：
    /// session.set_mode 中途切档即时生效，不依赖 runner 归还
    mode: Arc<RwLock<PermissionMode>>,
    /// 工作窗口句柄（与 runner.context_window 同一 RwLock，同模式句柄理由）：
    /// model.context_window 通报在回合进行中也要即时生效
    context_window: Arc<RwLock<Option<usize>>>,
    /// 「最近一次响应出自当前模型」标记（与 runner.model_responded 同一 Arc）：
    /// switch_model 经它清除，不依赖 runner 归还
    model_responded: Arc<AtomicBool>,
    /// 运行中补充指令队列（与 runner.steer_q 同一 Arc，同中断旗理由：runner 被
    /// turn 线程取走期间 steer() 仍要能判定「回合进行中」并入队——判定与入队在
    /// 同一把 runner 锁下，与归还前检查互斥）
    steer_q: Arc<SteerQueue>,
    state: Mutex<SessionState>,
    /// 恢复出的未决门控（2026-12-24）：重启时 WAL 里最后一个未收尾的
    /// clarify.request / permission.request。Some=这张卡已经重发给前端、会话停在
    /// waiting_*，但**没有** runner 线程在等（原回合已死）——用户回答后走
    /// [`SessionManager::answer_restored_gate`] 补工具结果并续跑
    restored_gate: Mutex<Option<crate::recovery::PendingGate>>,
    /// 工作区路径（手动检查点/恢复时 bin 解析 workspace 用；runner 可能被 turn 线程取走故单独存）
    workspace: String,
}

/// 宿主通报的模型窗口（待套用表条目）
#[derive(Clone)]
struct HostWindow {
    window: Option<usize>,
    /// 按会话直达引用解析（恒采信）；false=按上游回报名解析（有条件采信）
    from_ref: bool,
    model: String,
}

/// SessionManager：装配件（模型/工具/记忆/WAL/sink）+ 会话表 + 审批路由
pub struct SessionManager {
    pub deps: LoopDeps,
    /// rusqlite !Sync → Mutex 包裹跨线程共享（bin 装配构造一次）
    store: Option<Arc<Mutex<Store>>>,
    sessions: Mutex<HashMap<String, Arc<ManagedSession>>>,
    /// 宿主通报的模型窗口待套用表：model.context_window 可能早于会话装载到达
    /// （应用重启后前端读历史即下发，早于首条消息触发的复活）——先记在这，start
    /// 时套用；已装载的会话直接经句柄生效
    context_windows: Mutex<HashMap<String, HostWindow>>,
    /// 审批回执路由（session_id → runner channel sender）
    permission_tx: Mutex<HashMap<String, Sender<PermissionResponse>>>,
    /// 澄清回执路由表（D20 ask_user）
    clarify_tx: Mutex<HashMap<String, Sender<crate::loop_runner::ClarifyAnswer>>>,
    /// 后台任务中枢（D16 §5：探查/专家超窗与终端后台命令的取消
    /// 路由 + join parking；start 时注入 runner 共享）
    hub: Arc<crate::bg_hub::BgHub>,
    /// D19 会话工作区表（bin 装配时与 tools 管线共享同一实例；start/end 维护）
    pub workspaces: SessionWorkspaces,
    /// 供应商注册表句柄（2026-12-06 模型直连）：bin 装配时与模型客户端共享同一
    /// 实例；start 时注入 runner（错误卡定位行、失效引用自愈）
    pub models: Option<bbrt_aigw::ModelRegistryHandle>,
}

impl SessionManager {
    pub fn new(deps: LoopDeps, store: Option<Arc<Mutex<Store>>>) -> Self {
        Self {
            deps,
            store,
            sessions: Mutex::new(HashMap::new()),
            context_windows: Mutex::new(HashMap::new()),
            permission_tx: Mutex::new(HashMap::new()),
            clarify_tx: Mutex::new(HashMap::new()),
            hub: Arc::new(crate::bg_hub::BgHub::new()),
            workspaces: SessionWorkspaces::new(),
            models: None,
        }
    }

    /// session.start（D11 §3 #1/#2）：建档 + WAL 起点 + 审批路由 + session.ready
    /// 启动；Ok 携带恢复摘要（restored/replayed_events，未恢复为 false/0）。
    /// D19：workspace 非空 → realpath 归一 + upsert agent_workspace + 回填
    /// workspace_id（修 D11 既留缺口）；空串=日常对话（不挂工作区）。
    pub fn start(
        &self,
        session_id: String,
        p: StartParams,
    ) -> Result<RestoredSummary, ManagerError> {
        let mut guard = self.sessions.lock().unwrap();
        let now = now_ms();
        // D19 workspace realpath 归一（runner/沙箱/记忆分区/WAL 全链同一规范路径；
        // 空串=日常对话原样保留）
        let workspace_real = if p.workspace.is_empty() {
            String::new()
        } else {
            std::fs::canonicalize(&p.workspace)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| p.workspace.clone())
        };
        // D19 项目登记（workspace 非空）：realpath 归一后 upsert——
        // 同目录重复打开不换身份；is_repo=.git 探测；trusted=注册即信任
        // （目录选择对话框是显式动作，D08 §4.4 精细信任确认登记阶段二）
        let workspace_id = if workspace_real.is_empty() {
            None
        } else {
            self.store.as_ref().map(|store| {
                let store = store.lock().unwrap();
                register_workspace(&store, &workspace_real, None, now as i64)
            })
        };
        // D19 会话工作区表登记（tools 管线按会话路由沙箱；None=日常）
        self.workspaces.set(
            &session_id,
            if workspace_real.is_empty() {
                None
            } else {
                Some(std::path::PathBuf::from(&workspace_real))
            },
        );
        // 2026-12-24：重启后保留未决门控（不再作废）——重放出的 pending_gate 决定
        // 会话状态、会话行状态与 start 末尾重发的卡片；用户回答后走 answer_restored_gate
        let restored_gate: Option<crate::recovery::PendingGate> = p
            .restored
            .as_ref()
            .and_then(|r| r.pending_gate.clone());
        if let Some(store) = &self.store {
            let store = store.lock().unwrap();
            // 恢复路径：会话行已存在（首启动时落库），改插为更防唯一键冲突
            let is_restore = p.restored.as_ref().is_some_and(|r| r.found);
            if is_restore {
                // 2026-12-24：重启后保留未决门控——行状态写 waiting_*（而不是 idle），
                // 前端会话列表打开就能看到「等你回答 / 待审批」
                let st = match &restored_gate {
                    Some(g) if g.kind == "clarify" => "waiting_clarify",
                    Some(_) => "waiting_permission",
                    None => "idle",
                };
                let _ = store.update_session(&session_id, st, None);
            }
            let row = SessionRow {
                id: session_id.clone(),
                workspace_id: workspace_id.clone(),
                title: p.title.clone(),
                // form 场景取值（2026-11-23）：embedded=日常对话（conv_id 列带
                // IM 来源）；其余落 workbench（表 CHECK 约束 IN('embedded','workbench')，
                // 不重建表）——复活判定：workspace 非空=项目 / form=embedded=日常 /
                // workbench+空 workspace=任务
                form: match &p.scene {
                    crate::loop_runner::Scene::Embedded { .. } => "embedded".into(),
                    _ => "workbench".into(),
                },
                mode: match p.mode {
                    bbrt_sec::gate::PermissionMode::Ask => "ask",
                    bbrt_sec::gate::PermissionMode::AutoEdit => "auto-edit",
                    bbrt_sec::gate::PermissionMode::FullAuto => "full-auto",
                }
                .to_string(),
                model_override: p.model_override.clone(),
                status: "idle".into(),
                share_enabled: false,
                created_at: now as i64,
                updated_at: now as i64,
                ended_at: None,
                summary: None,
                conv_id: match &p.scene {
                    crate::loop_runner::Scene::Embedded { conv_id, .. } => Some(conv_id.clone()),
                    _ => None,
                },
                // 隐形会话标记（011）：事项会话/后台轮靠它不进列表与索引
                origin: p.scene.origin_mark().map(str::to_string),
            };
            if is_restore {
                // 状态已更新，跳过插入（行已存在）；恢复路径顺带回填最新归属
                if let Some(ws_id) = &workspace_id {
                    let _ = store.set_session_workspace(&session_id, Some(ws_id));
                }
            } else {
                store
                    .insert_session(&row)
                    .map_err(|e| ManagerError::Store(e.to_string()))?;
            }
        }
        let mut runner = SessionRunner::new(
            session_id.clone(),
            workspace_real.clone(),
            p.mode,
            p.model_override.clone(),
        );
        // 后台任务中枢注入（D16 §5：经 manager 的会话恒可后台；
        // raw runner（测试/嵌入式）保持 None=退化）
        runner.bg_hub = Some(self.hub.clone());
        runner.models = self.models.clone();
        // D56：值守按回合赋值（run_turn_src 入口），创建时不再设置；runner 初值 false
        // 场景注入（2026-11-23）：SYSTEM_PROMPT 末尾场景段由 runner 消费
        runner.scene = p.scene.clone();
        // D57 v2 §3.3：进化场景每轮子 agent 预算（按项目倾向；执行器读不到 → None 不限）
        if matches!(p.scene, crate::loop_runner::Scene::Evolution) {
            runner.evolution_spawn_cap = self
                .deps
                .tools
                .evolution_spawn_cap(std::path::Path::new(&workspace_real));
        }
        self.permission_tx
            .lock()
            .unwrap()
            .insert(session_id.clone(), runner.permission_sender());
        self.clarify_tx
            .lock()
            .unwrap()
            .insert(session_id.clone(), runner.clarify_sender());
        self.deps.wal.append(
            &session_id,
            "session.start",
            &format!(
                "{{\"workspace\":\"{workspace_real}\",\"scene\":\"{}\"}}",
                match &p.scene {
                    crate::loop_runner::Scene::Project => "project".to_string(),
                    crate::loop_runner::Scene::Embedded { conv_id, .. } => {
                        // conv_id 转义（数字 ID 常态，防御性处理）
                        format!("embedded:{conv_id}")
                    }
                    crate::loop_runner::Scene::Task => "task".to_string(),
                    crate::loop_runner::Scene::Evolution => "evolution".to_string(),
                    crate::loop_runner::Scene::EvolutionImplement =>
                        "evolution-implement".to_string(),
                    crate::loop_runner::Scene::ProjectLead => "project-lead".to_string(),
                    crate::loop_runner::Scene::ProjectWorker => "project-worker".to_string(),
                    crate::loop_runner::Scene::Issue { .. } => "project-issue".to_string(),
                }
            ),
        );
        // D50：装载错误（8061）单源隔离明细——会话启动时提示一次（明细留 WAL
        // hook.config_error；mid-session 文件变更的重扫错误下个会话启动可见）
        for hook_err in self.deps.hooks.take_config_errors() {
            self.deps.wal.append(
                &session_id,
                "hook.config_error",
                &serde_json::json!({ "message": hook_err }).to_string(),
            );
            self.deps.sink.emit(SessionEvent::HookEvent {
                session_id: session_id.clone(),
                event: crate::hooks::HookEvent::SessionStart,
                hook_id: String::new(),
                source: String::new(),
                phase: crate::events::HookPhase::Skipped,
                decision: None,
                exit: None,
                duration_ms: None,
                timed_out: false,
                message: Some(hook_err),
            });
        }
        let (restored, replayed) = match &p.restored {
            Some(rep) if rep.found => (true, rep.replayed_events),
            _ => (false, 0),
        };
        // D50 SessionStart hooks：startup（新会话）/ resume（崩溃恢复重放）——
        // 同步等齐，additionalContext 进系统提示「hooks 上下文」区块（会话常量、
        // 压缩不丢，合计 ≤8KB）；记录型（async）投池不等
        {
            let hook_subject = if restored { "resume" } else { "startup" };
            let hook_cwd = if workspace_real.is_empty() {
                None
            } else {
                Some(std::path::Path::new(workspace_real.as_str()))
            };
            let hook_interrupted = p
                .restored
                .as_ref()
                .map(|rep| rep.interrupted_runs)
                .unwrap_or(0);
            let hook_outcomes =
                crate::hook_runner::run_event_hooks(crate::hook_runner::HookEventRun {
                    session_id: &session_id,
                    deps: &self.deps,
                    event: crate::hooks::HookEvent::SessionStart,
                    subject: Some(hook_subject),
                    cwd: hook_cwd,
                    permission_mode: crate::loop_runner::permission_mode_str(&p.mode),
                    extra: serde_json::json!({
                        "source": hook_subject,
                        "bbc_recovery": { "interruptedSessions": hook_interrupted },
                        "bbc_user": {
                            "uid": self
                                .deps
                                .hooks
                                .data_dir
                                .as_ref()
                                .and_then(|d| {
                                    d.file_name().map(|n| {
                                        n.to_string_lossy()
                                            .trim_start_matches("u-")
                                            .to_string()
                                    })
                                })
                                .unwrap_or_default(),
                            "name": p.display_name,
                        },
                    }),
                    interrupt: None,
                    async_only: false,
                });
            // additionalContext 合计 ≤8KB（系统提示区块预算；超出截断）
            let hook_context = crate::hook_runner::merge_context(&hook_outcomes)
                .map(|c| c.chars().take(8192).collect::<String>())
                .unwrap_or_default();
            runner.set_hook_session_context(hook_context);
        }
        // 恢复注入：重放出的历史时间线交还 runner（续会话不丢上下文，D11 §9.2-2）
        if let Some(rep) = &p.restored {
            runner.restore_history(rep.history.clone());
        }
        // 2026-12-24：未决门控把 runner 摆到 waiting_*（不是 idle）——没人在等这个
        // 通道，用户答案走 SessionManager::answer_restored_gate
        if let Some(g) = &restored_gate {
            runner.set_state(if g.kind == "clarify" {
                SessionState::WaitingClarify
            } else {
                SessionState::WaitingPermission
            });
        }
        self.deps.sink.emit(SessionEvent::SessionReady {
            session_id: session_id.clone(),
            restored,
            replayed_events: replayed,
        });
        // 2026-12-24：未决门控重发——卡片回到前端、会话行仍是「等你回答 / 待审批」
        if let Some(g) = &restored_gate {
            emit_restored_gate(&self.deps, &session_id, g);
        }
        let summary = RestoredSummary {
            restored,
            replayed_events: replayed,
        };
        // 中断旗句柄：runner move 进会话表前克隆（interrupt() 经此置旗，
        // 不依赖可能被 turn 线程取走的 runner）
        let interrupt_handle = runner.interrupted.clone();
        // 模式句柄：同上（set_mode 经此改写，与 runner.mode 同一 RwLock）
        let mode_handle = runner.mode_handle();
        // 工作窗口/已响应标记句柄：同上（model.context_window 与 switch_model 经此
        // 改写）。宿主在本会话装载前通报的窗口在此套用，规则同 set_context_window
        // ——按直达引用解析的恒采信；按上游回报名解析的只在「最近一次响应出自
        // 当前模型」时采信（复活会话的事实来自 WAL 事件先后，见 recovery::recover；
        // 新建会话没有历史响应，不会有这一来源的通报）
        let responded = p
            .restored
            .as_ref()
            .map(|rep| rep.response_under_current_model)
            .unwrap_or(false);
        runner.model_responded.store(responded, Ordering::Relaxed);
        if let Some(host) = self
            .context_windows
            .lock()
            .unwrap()
            .get(&session_id)
            .cloned()
        {
            let applied = host.from_ref || responded;
            if applied {
                *runner.context_window.write().unwrap() = host.window;
            }
            self.log_window(
                &session_id,
                &host,
                if applied { "start" } else { "rejected" },
            );
        }
        let window_handle = runner.context_window_handle();
        let responded_handle = runner.model_responded_handle();
        // 补充指令序号续接（D49 §3.1）：复活会话从 WAL 既有 user.steer 最大 seq 续
        // （同一 seq 不二次分配——回放按 seq 回写处置状态），全新会话从 1 起
        let steer_handle = Arc::clone(&runner.steer_q);
        steer_handle.set_next_seq(self.wal_max_steer_seq(&session_id) + 1);
        guard.insert(
            session_id,
            Arc::new(ManagedSession {
                runner: Mutex::new(Some(runner)),
                // 中断旗与 runner.interrupted 同一 Arc（run_turn 开头清旗同一实例，
                // 新一轮不受上一轮中断影响）
                interrupt_flag: interrupt_handle.clone(),
                mode: mode_handle.clone(),
                context_window: window_handle,
                model_responded: responded_handle,
                steer_q: steer_handle,
                state: Mutex::new(match &restored_gate {
                    Some(g) if g.kind == "clarify" => SessionState::WaitingClarify,
                    Some(_) => SessionState::WaitingPermission,
                    None => SessionState::Idle,
                }),
                restored_gate: Mutex::new(restored_gate),
                workspace: workspace_real.clone(),
            }),
        );
        Ok(summary)
    }

    /// model.context_window（2026-12-05；NTF）：宿主按桌面端上下文注册表（内置
    /// 预设 + 本机覆盖）解析出的会话当前模型窗口，runtime 以它为预算公式的 W。
    /// 已装载会话经共享句柄即时生效（回合进行中同样生效，下一步压缩判定即按新
    /// 窗口）；未装载会话记入待套用表，装载时套用。
    ///
    /// 采信规则：`from_ref`=按会话直达引用里的模型名解析，对之后的请求恒成立；
    /// 否则（按上游回报的实际模型名解析）只在「最近一次响应出自当前模型」时采信
    /// ——切过模型还没收到响应时，宿主手里的是上一个模型的回报名，解析出的窗口
    /// 对新模型不成立（大窗口模型切到小窗口模型时照用会让请求超限）
    pub fn set_context_window(
        &self,
        session_id: &str,
        model: &str,
        context_window: u64,
        from_ref: bool,
    ) {
        let host = HostWindow {
            window: usize::try_from(context_window).ok().filter(|w| *w > 0),
            from_ref,
            model: model.to_string(),
        };
        self.context_windows
            .lock()
            .unwrap()
            .insert(session_id.to_string(), host.clone());
        let loaded = self.sessions.lock().unwrap().get(session_id).cloned();
        let Some(entry) = loaded else {
            return; // 未装载：留在待套用表，start 时套用
        };
        let applied = from_ref || entry.model_responded.load(Ordering::Relaxed);
        if applied {
            *entry.context_window.write().unwrap() = host.window;
        }
        self.log_window(session_id, &host, if applied { "live" } else { "rejected" });
    }

    /// 窗口通报的采信结果留痕：WAL 行 model.window（recover 不认——窗口每次由
    /// 宿主重新通报，不从 WAL 还原）+ stderr（压缩时机为何没按预期变，看这里）
    fn log_window(&self, session_id: &str, host: &HostWindow, applied: &str) {
        let from_ref = host.from_ref;
        self.deps.wal.append(
            session_id,
            "model.window",
            &serde_json::json!({
                "model": host.model,
                "context_window": host.window,
                "source": if from_ref { "ref" } else { "upstream" },
                "applied": applied,
            })
            .to_string(),
        );
        let shown = host
            .window
            .map(|w| format!("{}k", w / 1024))
            .unwrap_or_else(|| "无效值，回落默认 128k".into());
        match applied {
            "rejected" => eprintln!(
                "[budget] session={session_id} 未采信按上游回报名解析的窗口（model={} {shown}）：切过模型后还没有收到响应，该回报名属于上一个模型",
                host.model
            ),
            _ => eprintln!(
                "[budget] session={session_id} 模型 {} → 工作窗口 {shown}（来源 {}，{}生效）",
                host.model,
                if from_ref { "直达引用" } else { "上游回报名" },
                if applied == "live" { "即时" } else { "会话装载时" }
            ),
        }
    }

    /// 会话工作区（bin 手动检查点/恢复解析 workspace 用）
    pub fn workspace_of(&self, session_id: &str) -> Option<String> {
        self.sessions
            .lock()
            .unwrap()
            .get(session_id)
            .map(|s| s.workspace.clone())
    }

    /// user.message：取走 runner 在调用线程跑一轮（bin 侧自行 spawn 线程）
    pub fn run_turn(
        &self,
        session_id: &str,
        text: &str,
        thinking: Option<bbrt_protocol::ThinkingLevel>,
    ) -> Result<crate::loop_runner::TurnReport, ManagerError> {
        self.run_turn_with(session_id, text, &[], thinking)
    }

    /// 无人值守回合入口（D56）：外部事件 / 定时任务发起——需审批的操作自动拒绝、
    /// ask_user 不可用；本回合内 steer 队列的外部事件也可注入
    pub fn run_turn_unattended(
        &self,
        session_id: &str,
        text: &str,
        thinking: Option<bbrt_protocol::ThinkingLevel>,
    ) -> Result<crate::loop_runner::TurnReport, ManagerError> {
        self.run_turn_mode(session_id, text, &[], thinking, false, false)
    }

    /// 运行中补充指令受理（D49 §3.1；bin 在 `user.message` 分支、`slash` 为空时先调）。
    /// 判定与入队在同一把 runner 锁下：runner==None（回合进行中，含等待审批/提问、
    /// 子任务 fanout、归还前续跑）→ 入队；runner==Some → NotRunning（走新回合）；
    /// 会话未装载 → NotFound（走复活）。受理即落 WAL `user.steer{seq,text,attachments?}`
    /// ——受理=对用户的承诺，崩溃/丢弃后回放仍看得到「我说过什么」。会话状态机
    /// 不动（steer 不触发 state 迁移、不发 session.state）
    pub fn steer(
        &self,
        session_id: &str,
        text: &str,
        attachments: &[bbrt_context::AttachmentRef],
    ) -> Result<SteerOutcome, ManagerError> {
        self.steer_as(
            session_id,
            text,
            attachments,
            crate::loop_runner::SteerSource::User,
        )
    }

    /// 带来源的补充受理（D56）：`external`=外部系统事件——注入时用外部事件前缀、不进
    /// 用户意图锚点、用户发起的回合里不注入（留队等回合结束由 settle 起无人值守回合）
    pub fn steer_as(
        &self,
        session_id: &str,
        text: &str,
        attachments: &[bbrt_context::AttachmentRef],
        source: crate::loop_runner::SteerSource,
    ) -> Result<SteerOutcome, ManagerError> {
        let entry = self.sessions.lock().unwrap().get(session_id).cloned();
        let Some(entry) = entry else {
            return Ok(SteerOutcome::NotFound);
        };
        let slot = entry.runner.lock().unwrap();
        if slot.is_some() {
            return Ok(SteerOutcome::NotRunning);
        }
        let seq = entry
            .steer_q
            .push_src(text.to_string(), attachments.to_vec(), source)
            .ok_or(ManagerError::SteerQueueFull)?;
        let mut payload = serde_json::json!({ "seq": seq, "text": text });
        if !attachments.is_empty() {
            payload["attachments"] =
                serde_json::to_value(attachments).unwrap_or(serde_json::Value::Null);
        }
        if source == crate::loop_runner::SteerSource::External {
            payload["source"] = serde_json::json!("external");
        }
        self.deps
            .wal
            .append(session_id, "user.steer", &payload.to_string());
        Ok(SteerOutcome::Accepted(seq))
    }

    /// WAL 既有 `user.steer` 行的最大 seq（D49 复活会话序号续接；无行=0 → 从 1 起）
    fn wal_max_steer_seq(&self, session_id: &str) -> u64 {
        let Some(store) = &self.store else {
            return 0;
        };
        let Ok(store) = store.lock() else {
            return 0;
        };
        store
            .events_tail(session_id, crate::RECOVER_WINDOW)
            .map(|(events, _)| events)
            .unwrap_or_default()
            .iter()
            .filter(|e| e.type_ == "user.steer")
            .filter_map(|e| {
                serde_json::from_str::<serde_json::Value>(&e.payload)
                    .ok()?
                    .get("seq")?
                    .as_u64()
            })
            .max()
            .unwrap_or(0)
    }

    /// user.message 带附件形态（2026-11-26）：附件随轮登记授权+预载图像+落 WAL。
    /// 归还前检查（D49 决策④）：持 runner 锁判定队列——非中断/错误收口且队列非空
    /// → 不归还，同线程以合并补充再跑一回合（循环到队空，每轮由用户输入驱动）；
    /// 中断/错误出口 → 清队（steer.event{dropped}）。步数耗尽不算中断（用户补充
    /// 相当于「继续 + 补充」）
    pub fn run_turn_with(
        &self,
        session_id: &str,
        text: &str,
        attachments: &[bbrt_context::AttachmentRef],
        thinking: Option<bbrt_protocol::ThinkingLevel>,
    ) -> Result<crate::loop_runner::TurnReport, ManagerError> {
        self.run_turn_mode(session_id, text, attachments, thinking, true, false)
    }

    /// 回合入口统一实现（D56）：`user_initiated` 决定值守与外部事件可注入性；
    /// `bg` 是本回合自己的后台标记（D57 v6 §2.2）。
    ///
    /// 2026-12-25：bg 从 manager 级共享槽改成逐回合参数——原来 `next_bg` 是**整个
    /// manager 一个 bool**，两个会话的回合同时在起时（实例：事项会话派发 + 负责人
    /// 接续轮同一毫秒起动）会互相顶掉对方的标记：bg 的接了 false（后台消息漏进
    /// 对话流）、非 bg 的接了 true（看过程缺那一轮）。
    pub fn run_turn_mode(
        &self,
        session_id: &str,
        text: &str,
        attachments: &[bbrt_context::AttachmentRef],
        thinking: Option<bbrt_protocol::ThinkingLevel>,
        user_initiated: bool,
        bg: bool,
    ) -> Result<crate::loop_runner::TurnReport, ManagerError> {
        let entry = self
            .sessions
            .lock()
            .unwrap()
            .get(session_id)
            .cloned()
            .ok_or_else(|| ManagerError::NotFound(session_id.into()))?;
        let mut runner = entry
            .runner
            .lock()
            .unwrap()
            .take()
            .ok_or_else(|| ManagerError::Busy(session_id.into()))?;
        // D57 v6 §2.2：后台回合标记落在本回合（调用方按本条消息的 bg 传进来）
        runner.bg_turn = bg;
        // 2026-12-24：恢复出的未决门控还没被回答、用户就直接发了新消息——把门控
        // 按 cancelled 收口（卡片撕掉、历史补上那个工具调用的结果），回合照常开跑
        let stale_gate = entry.restored_gate.lock().unwrap().take();
        if let Some(g) = stale_gate {
            runner.cancel_restored_gate(&self.deps, &g);
        }
        // 后台产物注入（D16 §5：超窗探查/专家的摘要在此回填主上下文，
        // 以 subagent.join/expert.join 轮次参与本轮组装）
        for join in self.hub.drain_joins(session_id) {
            runner.inject_bg_join(&join.run_id, &join.name, &join.summary);
        }
        // 会话行活动打点（2026-12-02 排序口径）：回合开始/收口各刷一次
        // updated_at——列表查询按 updated_at 倒序，此前只在 create/restore/end/
        // rename/mode 刷库，回合收口不落，重启后活跃会话排回旧位置
        if let Some(store) = &self.store {
            let _ = store.lock().unwrap().touch_session_updated(session_id);
        }
        let mut report =
            runner.run_turn_src(text, attachments, &self.deps, thinking, user_initiated);
        report = self.settle_with_steer_continuation(&entry, runner, report, user_initiated);
        if let Some(store) = &self.store {
            let _ = store.lock().unwrap().touch_session_updated(session_id);
        }
        Ok(report)
    }

    /// 归还前检查 + 归还（D49 决策④；run_turn_with 与 resume_turn 收口共用）：
    /// 持 runner 锁判定队列——非中断/错误收口且队列非空 → 不归还，同线程以合并
    /// 补充再跑一回合（循环到队空，每轮由用户输入驱动、无自生循环）。中断/错误
    /// 出口的清队已在 finish_turn（steer.dropped 先于 turn.end 落盘），此处队列
    /// 必空。步数耗尽不算中断（用户补充相当于「继续 + 补充」）。runner 恒在此
    /// 归还（调用方不再持有）
    fn settle_with_steer_continuation(
        &self,
        entry: &Arc<ManagedSession>,
        mut runner: SessionRunner,
        mut report: crate::loop_runner::TurnReport,
        mut user_initiated: bool,
    ) -> crate::loop_runner::TurnReport {
        loop {
            // 归还前检查与受理同一把 runner 锁：steer() 判「进行中」与本判定互斥，
            // 没有「队列检查完、归还前又入队」的窗口
            let mut slot = entry.runner.lock().unwrap();
            // 用户回合结束：队列里只剩外部事件（用户条目已被步界 drain 注入过）→
            // 以无人值守续跑处理它们（D56：外部数据不进有人值守的回合——否则评论
            // 会借用用户回合的审批权限）。值守切换发生在回合边界：续跑入口按 false
            // 重设 unattended，模型看到的轮次以外部前缀开头。切换只降不升：无人值守
            // 回合里来的用户补充不把回合升成有人值守（用户输入本身走新回合）
            if user_initiated
                && !runner.steer_q.is_empty()
                && runner.steer_q.len() == runner.steer_q.external_count()
            {
                user_initiated = false;
            }
            if runner.steer_q.is_empty() || SessionRunner::turn_abandoned(&report) {
                // 先归还 runner 再打点（调用方的 touch）：run_turn_with 的最后一个
                // 动作是对外发 idle 状态事件，宿主据此可立刻发 session.resume——收口
                // 打点若夹在「发事件」与「归还 runner」之间（SQLite 写入毫秒级），
                // 续跑前置判定看到 runner 仍被取走 → 误报 8002「无需续跑」
                // （e2e_resume_after_gateway_rejection 曾 4 跑 3 败）
                *entry.state.lock().unwrap() = runner.state();
                // 会话行状态落库（2026-12-29 修复）：行状态写点原本只有 create/restore/end
                // 三处，恢复门控被回答后续跑收口从不回写——库里停在 waiting_*（重启后
                // 列表恒显「等你回答/待审批」，直到点开触发 revive 重放才自愈）。终态
                // 统一取 runner 当前态：正常收口=idle/paused，门控在回合内未答=waiting_*
                if let Some(store) = &self.store {
                    let _ = store
                        .lock()
                        .unwrap()
                        .update_session_status(&runner.session_id, runner.state().as_str());
                }
                *slot = Some(runner);
                return report;
            }
            drop(slot);
            report = runner.run_turn_steer_continuation_src(&self.deps, user_initiated);
        }
    }

    /// session.resume（2026-12-02 回合可续跑）：上一回合因 8011 中断后原样重发——
    /// 不追加用户消息，历史完整进入同一循环（步数从零计）。上一回合已正常结束
    /// （历史末轮是模型回复）→ NotResumable；回合进行中 → Busy
    pub fn resume_turn(
        &self,
        session_id: &str,
    ) -> Result<crate::loop_runner::TurnReport, ManagerError> {
        let entry = self
            .sessions
            .lock()
            .unwrap()
            .get(session_id)
            .cloned()
            .ok_or_else(|| ManagerError::NotFound(session_id.into()))?;
        let mut runner = entry
            .runner
            .lock()
            .unwrap()
            .take()
            .ok_or_else(|| ManagerError::Busy(session_id.into()))?;
        if !runner.can_resume() {
            *entry.runner.lock().unwrap() = Some(runner);
            return Err(ManagerError::NotResumable(session_id.into()));
        }
        // 后台产物注入（与 run_turn_with 同口径：超窗探查/专家的摘要回填主上下文）
        for join in self.hub.drain_joins(session_id) {
            runner.inject_bg_join(&join.run_id, &join.name, &join.summary);
        }
        // 活动打点同 run_turn_with（2026-12-02 排序口径）：续跑也刷 updated_at
        if let Some(store) = &self.store {
            let _ = store.lock().unwrap().touch_session_updated(session_id);
        }
        // 同 run_turn_with：归还前检查（续跑回合同样可受理补充）+ 先归还 runner 再打点
        // 值守沿用被打断那一回合的属性（runner 已记 turn_user_initiated；resume 不改）
        let resumed_user_initiated = runner.turn_user_initiated;
        let report = match runner.resume_turn(&self.deps) {
            Ok(report) => {
                self.settle_with_steer_continuation(&entry, runner, report, resumed_user_initiated)
            }
            // 不可续（历史末轮不是 user/tool）：runner 原样归还
            Err(_) => {
                *entry.state.lock().unwrap() = runner.state();
                *entry.runner.lock().unwrap() = Some(runner);
                return Err(ManagerError::NotResumable(session_id.into()));
            }
        };
        if let Some(store) = &self.store {
            let _ = store.lock().unwrap().touch_session_updated(session_id);
        }
        Ok(report)
    }

    /// 会话能否续跑（session.resume 的同步前置判定，宿主据此直接回错而不是让
    /// 界面先闪「运行中」）；回合进行中（runner 被取走）视为不可续跑
    pub fn can_resume(&self, session_id: &str) -> Result<bool, ManagerError> {
        let resumable = {
            let sessions = self.sessions.lock().unwrap();
            let entry = sessions
                .get(session_id)
                .ok_or_else(|| ManagerError::NotFound(session_id.into()))?;
            let runner = entry.runner.lock().unwrap();
            runner.as_ref().is_some_and(SessionRunner::can_resume)
        };
        Ok(resumable)
    }

    /// permission.response 路由（router 持有的 sender 克隆即时投递）
    pub fn respond_permission(
        &self,
        session_id: &str,
        resp: PermissionResponse,
    ) -> Result<(), ManagerError> {
        let tx = self
            .permission_tx
            .lock()
            .unwrap()
            .get(session_id)
            .cloned()
            .ok_or_else(|| ManagerError::NotFound(session_id.into()))?;
        tx.send(resp)
            .map_err(|_| ManagerError::NotFound(session_id.into()))
    }

    /// clarify.response 路由（D20；ask_user 阻塞等待的回执注入）
    pub fn respond_clarify(
        &self,
        session_id: &str,
        answer: crate::loop_runner::ClarifyAnswer,
    ) -> Result<(), ManagerError> {
        let tx = self
            .clarify_tx
            .lock()
            .unwrap()
            .get(session_id)
            .cloned()
            .ok_or_else(|| ManagerError::NotFound(session_id.into()))?;
        tx.send(answer)
            .map_err(|_| ManagerError::NotFound(session_id.into()))
    }

    /// 恢复出的未决门控有答案了（2026-12-24）：重启后会话停在 waiting_* 上、
    /// 没有 runner 线程在等回执——在这里把答案补成那个工具调用的结果，然后
    /// resume_turn 接着把同一回合跑完（后台线程，同 session.resume 口径）。
    /// 返回 Ok(true)=已按恢复门控处理；Ok(false)=无匹配的恢复门控（调用方走活 runner 通道）
    pub fn answer_restored_gate(
        self: &Arc<Self>,
        session_id: &str,
        kind: &str,
        gate_id: &str,
        summary: String,
        decision: &'static str,
    ) -> Result<bool, ManagerError> {
        let entry = match self.sessions.lock().unwrap().get(session_id).cloned() {
            Some(e) => e,
            None => return Ok(false),
        };
        // 只对「恢复出的」门控生效（活 runner 阻塞等待的路径不走这里）
        let gate = {
            let mut g = entry.restored_gate.lock().unwrap();
            match g.as_ref() {
                Some(x) if x.kind == kind && x.id == gate_id => g.take(),
                _ => None,
            }
        };
        let Some(gate) = gate else { return Ok(false) };
        let mut runner = match entry.runner.lock().unwrap().take() {
            Some(r) => r,
            None => {
                *entry.restored_gate.lock().unwrap() = Some(gate);
                return Err(ManagerError::Busy(session_id.into()));
            }
        };
        let mgr = Arc::clone(self);
        let sid = session_id.to_string();
        let entry2 = Arc::clone(&entry);
        // 工具名：clarify 恒是 ask_user；审批取 WAL 载荷里的 tool
        let tool_name = if gate.kind == "clarify" {
            "ask_user".to_string()
        } else {
            gate.payload["tool"].as_str().unwrap_or("").to_string()
        };
        std::thread::spawn(move || {
            runner.apply_gate_answer(
                &mgr.deps,
                &gate.kind,
                &gate.id,
                &gate.call_id,
                &tool_name,
                &summary,
                decision,
            );
            match runner.resume_turn(&mgr.deps) {
                Ok(rep) => {
                    let _ = mgr.settle_with_steer_continuation(&entry2, runner, rep, false);
                    if let Some(store) = &mgr.store {
                        let _ = store.lock().unwrap().touch_session_updated(&sid);
                    }
                }
                Err(_) => {
                    *entry2.state.lock().unwrap() = runner.state();
                    *entry2.runner.lock().unwrap() = Some(runner);
                }
            }
        });
        Ok(true)
    }

    /// 后台 run 指令定向路由（P0-2②：run_id 精确命中注册表；未命中报
    /// NotFound——run 已结束/未知 id，不静默）。宿主 run.cancel 与模型侧
    /// subagent.adjust（经 loop_runner 内 hub 直连）互补。
    pub fn respond_run_cancel(
        &self,
        run_id: &str,
        msg: crate::loop_runner::BgHostMsg,
    ) -> Result<(), ManagerError> {
        if self.hub.route(run_id, &msg) {
            return Ok(());
        }
        Err(ManagerError::NotFound(format!("后台 run {run_id}")))
    }

    /// 后台任务中枢句柄（测试装配/宿主诊断用；模型侧与宿主取消一律走
    /// respond_run_cancel 定向路由，不直接操作中枢）
    pub fn bg_hub(&self) -> Arc<crate::bg_hub::BgHub> {
        Arc::clone(&self.hub)
    }

    /// model.switch（D11 §4 ModelSwitched 产生方）：空闲会话模型切换 →
    /// 事件 + WAL。turn 进行中（runner 被取走）返回 Busy——排队切换随
    /// 阶段二登记（切换通常发生在空闲的设置面板场景，v0.1 空闲即切）。
    /// session_id None=全部活跃会话；同引用幂等不产生事件。
    /// model_override：Some(p:<供应商ID>:<模型>)=直达引用，None=回本地默认模型
    /// （2026-11-26 单档化：档位参数退役）。
    pub fn switch_model(
        &self,
        session_id: Option<&str>,
        model_override: Option<&str>,
        reason: &str,
    ) -> Result<usize, ManagerError> {
        let entries: Vec<(String, Arc<ManagedSession>)> = {
            let sessions = self.sessions.lock().unwrap();
            match session_id {
                Some(id) => {
                    let e = sessions
                        .get(id)
                        .cloned()
                        .ok_or_else(|| ManagerError::NotFound(id.into()))?;
                    vec![(id.to_string(), e)]
                }
                None => sessions
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            }
        };
        let mut switched = 0usize;
        for (sid, entry) in entries {
            let mut guard = entry.runner.lock().unwrap();
            let Some(runner) = guard.as_mut() else {
                continue; // turn 中：跳过该会话（广播语义尽力而为）
            };
            if runner.model_override.as_deref() == model_override {
                continue; // 同引用：幂等
            }
            runner.model_override = model_override.map(str::to_string);
            // 换模型后视觉降级标记失效（新模型可能支持图片输入，重新尝试）
            runner.reset_vision();
            // 新模型的窗口未知：清空回落默认值、清「已响应」标记，待套用表同步
            // 作废——等宿主按新模型重新通报（直达引用的通报随切换即到；默认模型
            // 要等下一次响应里上游回报名）
            *runner.context_window.write().unwrap() = None;
            runner.model_responded.store(false, Ordering::Relaxed);
            self.context_windows.lock().unwrap().insert(
                sid.clone(),
                HostWindow {
                    window: None,
                    from_ref: false,
                    model: String::new(),
                },
            );
            // 会话模型登记同步推给工具层（vision_analyze 看图跟随新模型）
            let effective = runner
                .model_override
                .clone()
                .unwrap_or_else(|| crate::DEFAULT_MODEL_REF.to_string());
            self.deps.tools.set_session_model(&sid, &effective);
            drop(guard);
            // 持久化（修既有缺陷：此前切换不回写 agent_session，重启即丢）
            if let Some(store) = &self.store {
                let _ = store
                    .lock()
                    .unwrap()
                    .update_session_model(&sid, model_override);
            }
            self.deps
                .sink
                .emit(crate::events::SessionEvent::ModelSwitched {
                    session_id: sid.clone(),
                    model_override: model_override.map(str::to_string),
                    reason: reason.to_string(),
                });
            self.deps.wal.append(
                &sid,
                "model.switched",
                &format!(
                    "{{\"model\":{},\"reason\":\"{}\"}}",
                    match model_override {
                        Some(m) => format!("\"{m}\""),
                        None => "null".to_string(),
                    },
                    reason
                ),
            );
            switched += 1;
        }
        Ok(switched)
    }

    /// session.end：runner 收口 + 存档 + WAL 闭合 + 路由清理。
    /// 竞态容忍：turn 线程尚未归还 runner 时短轮询等待（turn 已至收尾，≤2s）
    pub fn end(&self, session_id: &str, summary: &str) -> Result<(), ManagerError> {
        let entry = self.sessions.lock().unwrap().get(session_id).cloned();
        let Some(entry) = entry else { return Ok(()) };
        let runner = {
            let mut waited = 0u64;
            loop {
                if let Some(r) = entry.runner.lock().unwrap().take() {
                    break Some(r);
                }
                if waited >= 2000 {
                    break None;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
                waited += 20;
            }
        };
        if let Some(mut r) = runner {
            r.end(&self.deps, summary);
        }
        if let Some(store) = &self.store {
            let _ = store.lock().unwrap().update_session(
                session_id,
                "ended",
                if summary.is_empty() {
                    None
                } else {
                    Some(summary)
                },
            );
        }
        self.sessions.lock().unwrap().remove(session_id);
        self.context_windows.lock().unwrap().remove(session_id);
        self.permission_tx.lock().unwrap().remove(session_id);
        // D19：会话工作区表同步移除（工具管线不再路由到该会话）
        self.workspaces.remove(session_id);
        // 后台任务收口（会话结束=本会话全部后台 run 优雅取消；
        // 线程自注销不阻塞收口）
        self.hub.cancel_session(session_id);
        Ok(())
    }

    /// session.delete（2026-11-24 工作台需求）：删除会话。回合进行中（runner 被
    /// 回合线程借走=None）拒绝 Busy——硬删会丢未收口的轮；活跃空闲会话先按
    /// end() 口径收口（runner 存档+路由清理），再整体清除持久层：子表行 +
    /// agent_session 行 + 审计 JSONL 文件（路径出自 agent_audit_meta，文件删除
    /// 失败忽略——行已删，残留文件无害）。会话不存在回 NotFound
    pub fn delete(&self, session_id: &str) -> Result<(), ManagerError> {
        // 先快照再收口：`if let Some(entry) = self.sessions.lock()…` 会把守卫保活到
        // 整个 if-let 块尾（edition 2021 的 if-let 临时量生命周期），块内 end() 要再锁
        // 同一把 std::sync::Mutex——同线程重锁 = 自锁，回合主线程永久挂死且永久占表，
        // 之后所有 session.* 请求都不再回执（2026-12-21 报修：删会话整 app 卡死）
        let loaded = self.sessions.lock().unwrap().get(session_id).cloned();
        if let Some(entry) = loaded {
            if entry.runner.lock().unwrap().is_none() {
                return Err(ManagerError::Busy(session_id.into()));
            }
            self.end(session_id, "")?;
        }
        let Some(store) = &self.store else {
            return Ok(()); // 无持久层（测试装配）：运行态已清即毕
        };
        // 外层 Some=确实删掉了（None=会话行不存在）；内层=审计文件路径
        match store
            .lock()
            .unwrap()
            .delete_session(session_id)
            .map_err(|e| ManagerError::Store(e.to_string()))?
        {
            Some(audit_file) => {
                if let Some(path) = audit_file {
                    let _ = std::fs::remove_file(path);
                }
                Ok(())
            }
            None => Err(ManagerError::NotFound(session_id.into())),
        }
    }

    /// 消息回退（2026-12-03 工作台消息编辑重发）：删除第 user_index 条（0 起，
    /// 按 WAL user.text 行计）用户消息**及其后全部事件**，内存历史按 WAL 重建
    /// ——只回退对话历史，agent 已修改的文件不动。约束与 session.delete 同构：
    /// 回合进行中（runner 被回合线程借走）拒绝 Busy；目标序数越界或原文校验
    /// 不符（expect_text≠WAL 行 text，防前端流/WAL 漂移误删）回 Mismatch；
    /// 会话不存在回 NotFound。删除前对本会话后台 run 收口（被取消任务的
    /// 毫秒级晚写窗口与 session.delete 同口径取舍）。解析/删除/重放在同一
    /// store 锁内完成：resolve 用的 events 快照即删除依据，无中间漂移
    pub fn rollback_to_user(
        &self,
        session_id: &str,
        user_index: usize,
        expect_text: &str,
    ) -> Result<RollbackOutcome, ManagerError> {
        let entry = self
            .sessions
            .lock()
            .unwrap()
            .get(session_id)
            .cloned()
            .ok_or_else(|| ManagerError::NotFound(session_id.into()))?;
        if entry.runner.lock().unwrap().is_none() {
            return Err(ManagerError::Busy(session_id.into()));
        }
        let Some(store) = &self.store else {
            return Err(ManagerError::Store("无持久层，无法回退".into()));
        };
        self.hub.cancel_session(session_id);
        let (rebuilt, outcome) = {
            let store = store.lock().unwrap();
            // 尾部窗口（D57 v7 §7.1）："最早一条 user.text" 指可见楼层的首楼，
            // 与宿主窗口一致（窗口外的不计）。删点就在这一段里算
            let (window, _truncated) = store
                .events_tail(session_id, crate::RECOVER_WINDOW)
                .unwrap_or_default();
            let events = &window;
            let target = events
                .iter()
                .filter(|e| e.type_ == "user.text")
                .nth(user_index)
                .ok_or_else(|| ManagerError::Mismatch(session_id.into()))?;
            let text = serde_json::from_str::<serde_json::Value>(&target.payload)
                .ok()
                .and_then(|v| v.get("text").and_then(|t| t.as_str()).map(str::to_string))
                .unwrap_or_default();
            if text != expect_text {
                return Err(ManagerError::Mismatch(session_id.into()));
            }
            // 回退点前移到所属回合的 turn.start 行（WAL 写序 turn.start 先于
            // user.text）——只删 user.text 起会残留孤儿 turn.start 行
            let before_seq = events
                .iter()
                .filter(|e| e.seq <= target.seq && e.type_ == "turn.start")
                .map(|e| e.seq)
                .max()
                .unwrap_or(target.seq);
            store
                .rollback_events_from(session_id, before_seq)
                .map_err(|e| ManagerError::Store(e.to_string()))?;
            // 回退后剩余用量（同一内存切片按 seq 过滤=删后投影，零额外查询）：
            // 随回执上行给前端覆盖本地用量表
            let remaining: Vec<bbrt_store::EventRow> = events
                .iter()
                .filter(|e| e.seq < before_seq)
                .cloned()
                .collect();
            let outcome = RollbackOutcome {
                last_usage: crate::recovery::wal_last_usage(&remaining),
                session_usage: crate::recovery::wal_usage_totals(&remaining),
            };
            let rebuilt = crate::recovery::recover(&store, session_id);
            (rebuilt, outcome)
        };
        // 回退前先取套用表里的窗口通报名（与 start 同一规则用）
        let host = self
            .context_windows
            .lock()
            .unwrap()
            .get(session_id)
            .cloned();
        let responded = rebuilt.response_under_current_model;
        // 采信结果先算一次（runner 与 WAL 留痕同一口径）：窗口不直接清空——回退掉的
        // 若是当前模型的第一次响应（典型：切模型后那轮 401/503 失败、用户回退重发），
        // 清空后本会话就回落到 128k 默认窗口，而宿主按「同一会话同一值只报一次」不会
        // 重报——整个会话的压缩/超限判据都缩成 128k（真机 2026-12-24：1M 模型压后
        // 估 158913 对 115200 报 8010）。有通报名时按 start 的规则重新采信；没有通报名
        // 且未响应则仍清空
        let reapply = host.as_ref().map(|h| (h.from_ref || responded, h.window));
        // 内存历史重建（runner 在位=空闲态；下一回合按重建后历史组装请求）。
        // 重建丢内存压缩态（与重启复活同口径：模型上下文从 WAL 全量重建）
        if let Some(runner) = entry.runner.lock().unwrap().as_mut() {
            runner.restore_history(rebuilt.history);
            // 回退后「最近一次响应」可能变回上一个模型的（被回退的那轮是切模型后
            // 唯一一次响应）：窗口采信状态按重放事实重置，免得宿主按旧回报名解析
            // 的窗口被当成当前模型的
            runner.model_responded.store(responded, Ordering::Relaxed);
            match reapply {
                Some((applied, window)) => {
                    *runner.context_window.write().unwrap() = if applied { window } else { None }
                }
                None if !responded => *runner.context_window.write().unwrap() = None,
                None => {}
            }
        }
        if let (Some(h), Some((applied, _))) = (&host, reapply) {
            self.log_window(session_id, h, if applied { "live" } else { "rejected" });
        }
        Ok(outcome)
    }

    /// run 清单（D16 §3.1：runs.list REQ 数据源；None=全部会话）。
    /// agent_run 行 camelCase 序列化直出（协议 payload 口径）
    pub fn list_runs(&self, session_id: Option<&str>) -> Vec<serde_json::Value> {
        let Some(store) = &self.store else {
            return vec![];
        };
        let store = store.lock().unwrap();
        let rows = match session_id {
            Some(sid) => store.runs_of(sid).unwrap_or_default(),
            None => store.runs_all().unwrap_or_default(),
        };
        rows.into_iter()
            .filter_map(|r| serde_json::to_value(&r).ok())
            .collect()
    }

    /// 活跃会话数（runtime.ready 上报）
    pub fn active_count(&self) -> usize {
        self.sessions.lock().unwrap().len()
    }

    /// 暂停/紧急停止旗标（循环在事件/步间检查；未决审批作废由等待循环轮询旗收口）。
    /// 对 entry.interrupt_flag 置旗而非 runner——回合进行中 runner 被 turn 线程
    /// 取走（旧实现静默跳过=点停止全链路回执成功却无效果）。
    /// 同时对本会话全部后台 run 优雅取消（2026-11-24 修复：旧实现只置主旗，
    /// probe/expert/terminal 后台 run 继续跑完=「主停子不停」；与 session.end
    /// 同口径，线程自注销不阻塞）
    pub fn interrupt(&self, session_id: &str) -> Result<(), ManagerError> {
        let guard = self.sessions.lock().unwrap();
        let entry = guard
            .get(session_id)
            .ok_or_else(|| ManagerError::NotFound(session_id.into()))?;
        entry.interrupt_flag.store(true, Ordering::Relaxed);
        drop(guard);
        self.hub.cancel_session(session_id);
        Ok(())
    }

    /// 会话中途切权限模式（session.set_mode；补协议缺口——此前模式只随
    /// session.start 进 runtime，中途切档 UI 已变、门控仍按旧模式审批）。
    /// 经 entry.mode（与 runner.mode 同一 RwLock）改写：回合进行中 runner
    /// 被取走也即时生效，下一个工具调用按新模式门控
    pub fn set_mode(&self, session_id: &str, mode: PermissionMode) -> Result<(), ManagerError> {
        let guard = self.sessions.lock().unwrap();
        let entry = guard
            .get(session_id)
            .ok_or_else(|| ManagerError::NotFound(session_id.into()))?;
        *entry.mode.write().unwrap() = mode;
        Ok(())
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 工作区 id 序列（ws-<ms>-<n>；进程内单调）
static WS_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// D19 工作区登记（协议 workspace.register 与 session.start 自动挂靠共用）：
/// realpath 归一（别名同身份）→ 查既有行保 id/created_at → upsert。
/// 返回登记后的 workspace id。name 缺省=目录名；is_repo=.git 探测；
/// trusted=true（目录选择即显式信任，D08 §4.4 精细确认阶段二）。
pub fn register_workspace(
    store: &bbrt_store::Store,
    path: &str,
    name: Option<&str>,
    now: i64,
) -> String {
    let raw = std::path::PathBuf::from(path);
    let real = std::fs::canonicalize(&raw).unwrap_or(raw);
    let path_str = real.to_string_lossy().into_owned();
    let default_name = real
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("项目")
        .to_string();
    let name = name.map(str::to_string).unwrap_or(default_name);
    let is_repo = real.join(".git").exists();
    let existing = store.get_workspace_by_path(&path_str).ok().flatten();
    let (id, created_at) = existing.map(|w| (w.id, w.created_at)).unwrap_or_else(|| {
        let seq = WS_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        (format!("ws-{now}-{seq}"), now)
    });
    let _ = store.upsert_workspace(&bbrt_store::Workspace {
        id: id.clone(),
        path: path_str,
        name,
        is_repo,
        trusted: true,
        extra_dirs: None,
        last_opened_at: now,
        created_at,
    });
    id
}

/// 把恢复出的未决门控重新推给宿主（2026-12-24）：前端收到 ClarifyRequest /
/// PermissionRequest 就重新插卡，会话行保持「等你回答 / 待审批」。载荷取 WAL 行
/// （2026-12-24 起带全文；更早的行只有 id → 卡片按缺省文案显形）
fn emit_restored_gate(deps: &LoopDeps, session_id: &str, gate: &crate::recovery::PendingGate) {
    let v = &gate.payload;
    if gate.kind == "clarify" {
        deps.sink.emit(SessionEvent::StateChanged {
            session_id: session_id.to_string(),
            state: "waiting_clarify".into(),
            reason: "clarify.restored".into(),
        });
        deps.sink.emit(SessionEvent::ClarifyRequest {
            session_id: session_id.to_string(),
            question_id: gate.id.clone(),
            question: v["question"].as_str().unwrap_or("").to_string(),
            header: v["header"].as_str().map(str::to_string),
            options_json: v["options_json"].as_str().unwrap_or("[]").to_string(),
            multi_select: v["multi_select"].as_bool().unwrap_or(false),
        });
    } else {
        deps.sink.emit(SessionEvent::StateChanged {
            session_id: session_id.to_string(),
            state: "waiting_permission".into(),
            reason: "permission.restored".into(),
        });
        deps.sink.emit(SessionEvent::PermissionRequest {
            session_id: session_id.to_string(),
            request_id: gate.id.clone(),
            tool: v["tool"].as_str().unwrap_or("").to_string(),
            risk: v["risk"].as_str().unwrap_or("high").to_string(),
            args_masked: v["args_masked"].as_str().unwrap_or("").to_string(),
            reason: v["reason"].as_str().unwrap_or("").to_string(),
            preview_kind: v["preview_kind"].as_str().unwrap_or("none").to_string(),
            preview: v["preview"].as_str().unwrap_or("").to_string(),
            options: v["options"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
        });
    }
}
