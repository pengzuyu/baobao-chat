//! bbrt-session：会话生命周期、状态机与核心循环（D11 §2.2）。
//!
//! 模块地图：
//! - attachments.rs 用户消息附件（2026-11-26：路径引用的上下文渲染 + 视觉通道）
//! - state.rs      纯函数状态机（D11 §3 全 20 条迁移）
//! - events.rs     会话对外事件（SessionSink；D11 §4 会话子集 + D15 记忆/日报）
//! - executor.rs   工具执行契约（依赖倒置：session 定义、bbrt-tools 实现）
//! - expert.rs     专家装配器（D14：manifest 解析+装配过滤+受限子会话）
//! - env_info.rs   运行环境注入（[Environment] 段：OS/工具链探测，进提示词稳定前缀）
//! - loop_runner.rs 核心循环（08 §4.1 可执行化：组装→流式→工具轮→审批）
//! - manager.rs    多会话管理（≤3 活跃、存储生命周期、审批路由）
//!
//! 对 D11 §1.2 依赖方向的刻意偏差：session 不直接依赖 bbrt-tools/hostapi
//! （工具经 executor trait 倒置、宿主经 sink trait 倒置），使本 crate 可
//! 独立单测；bin 装配时对接。wal 复用 bbrt-store 的 agent_event 表
//! （EventLog trait 适配）。

#![forbid(unsafe_code)]

pub mod attachments;
pub mod bg_hub;
pub mod brand;
pub mod compactor;
pub mod env_info;
pub mod events;
pub mod executor;
pub mod expert;
pub mod hook_runner;
pub mod hooks;
pub mod loop_runner;
pub mod manager;
pub mod plan;
pub mod plugins;
pub mod recovery;
pub mod skills;
pub mod state;
pub mod subagent;

/// 本地默认模型引用（2026-12-06 模型直连：公司默认档随服务端 AI 网关退役）：
/// **空串 = 用户在设置页选的默认模型**（经 `model.providers` 下发）。会话未指定
/// 模型时、以及压缩摘要/记忆提炼/看图/子代理等内部辅助调用一律走它。旧会话里
/// 指向服务端时代供应商的引用解析不到，按失效处理（回落默认并同步前端）。
pub const DEFAULT_MODEL_REF: &str = "";

pub use compactor::FastCompactor;
pub use events::{NullSink, SessionEvent, SessionSink, StreamChannel};
pub use executor::{
    CheckOutcome, CommandHandoff, ToolExecutor, ToolInvocation, ToolOutcome, ToolPreview,
};
pub use expert::{
    apply_override, assemble, parse_manifest, AssemblePolicy, AssembledExpert, Dropped,
    ExpertConstraints, ExpertCtx, ExpertError, ExpertIndex, ExpertManifest, ExpertResult,
    ManifestTools,
};
pub use loop_runner::{
    EventLog, LoopDeps, NoopEventLog, PermissionDecision, PermissionResponse, ResumeError, Scene,
    SessionRunner, SteerQueue, TurnReport, TurnStop, MAX_STEPS, STEER_PREFIX, STEER_QUEUE_CAP,
};
pub use manager::{
    register_workspace, ManagerError, RestoredSummary, SessionManager, SessionWorkspaces,
    StartParams, SteerOutcome,
};
pub use plugins::PluginInfo;
pub use recovery::{recover, InFlightTool, ReplayReport, RECOVER_WINDOW};
pub use skills::{SkillEntry, SkillIndex};
pub use state::{
    accept_user_message, begin, begin_fanout, complete_round, end, fail_initialization,
    fail_unrecoverable, initialized, join_subagents, pause, permission_exhausted,
    permission_resolved, request_permission, resume, retry_from_error, SessionState,
    TransitionError,
};
pub use subagent::{
    ProbeResult, ProbeSpec, SubagentKindDef, KIND_EXPLORER, KIND_GENERAL, SPAWN_SUBAGENTS_TOOL,
    SUBAGENT_KINDS,
};
