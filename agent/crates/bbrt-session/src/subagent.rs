//! 通用子 Agent（08 §4.5 / D16 决策①）：主 Agent 的"分身"——
//! **system prompt、技能、记忆侧写、工具、MCP、模型全部与主会话一致**，
//! 唯一区别是上下文历史清零 + 收到主 Agent 派发的任务提示词。
//!
//! 用途：上下文污染防治（独立窗口）、并行调查/执行。两种类型（2026-12-22
//! 用户拍板）：`explorer` 只读调查（工具面只含只读工具；写操作靠工具面硬
//! 边界 + run_command 提示词约束）、`general_purpose` 通用执行（读写/命令
//! 全量，经与主同一九步门控管线，该弹审批弹审批）。
//!
//! 护栏（与时长无关，D16 §2）：独立上下文窗口、步数上限（与主同源
//! loop_runner::MAX_STEPS，超步软化不标 fail）、回填主 agent 的报告
//! ≤SUBAGENT_REPORT_CHARS 字（超限不丢弃：全文落盘用户工作空间 subagents/，
//! 回填「头部预览 + 落盘路径 + read_file 分页指引」存根，2026-12-25）、
//! 并发 ≤PROBE_MAX_CONCURRENCY。执行体落 agent_run（kind=派发的真实类型
//! explorer/general_purpose，def_ref 恒 builtin.probe 作 ETA 桶，D16 §3.1）。
//!
//! 派发入口（2026-11-26）：`spawn_subagents` 通用工具——要不要派子 Agent、
//! 每个任务用哪种类型，全由主 Agent 自己判断；「想不想派」的策略层在主
//! system prompt 的 [Delegation] 段（loop_runner::DELEGATION_NOTE），「怎么
//! 派对」的手册层在 [`spawn_subagents_description`]；类型登记见
//! [`SUBAGENT_KINDS`]）。以一次工具调用发起，loop_runner 专用路径承接 →
//! 本模块 [`fanout_probes`]。原「每条消息先跑一次隐藏模型调用判定要不要
//! 拆」的前置 planner 已退役：判定藏在主请求之前，用户只见「正在处理」，
//! 首字平白多等一次完整往返。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use bbrt_aigw::{ChatClient, ChatMessage, ChatRequest, FinishReason, StreamEvent, ToolCallMsg};
use bbrt_context::{estimate_tokens, Round};
use bbrt_memory::MemoryEngine;

use crate::bg_hub::BgHub;
use crate::events::{SessionEvent, SessionSink};
use crate::executor::{ToolExecutor, ToolInvocation, ToolOutcome};
use crate::loop_runner::{BgHostMsg, EventLog};
use crate::state::{self, SessionState};
use bbrt_sec::gate::PermissionMode;

/// 单子任务步数上限：与主 agent 同源（loop_runner::MAX_STEPS）——子 agent 是主的
/// 分身，一份调查/执行该走多远不该比主短；超步口径同主（软化：不标 fail，
/// 摘要头说明已达上限，主 agent 可针对未完成部分补派）
pub use crate::loop_runner::MAX_STEPS as SUBAGENT_MAX_STEPS;

/// 回填主 agent 的报告字符上限（2026-12-25 用户拍板：原 4000 token 太少——
/// 现 agent 普遍 1M 窗口，改按字符计一万字）。超限不丢弃：全文落盘用户工作
/// 空间 subagents/，回填存根见 [`spill_summary`]（change-my-life
/// ToolResultShrinkMiddleware 同款口径）
pub const SUBAGENT_REPORT_CHARS: usize = 10_000;

/// 子 agent 过程文本 / 内部工具结果进入自身上下文与 UI trace 的 token 上限
/// （estimate_tokens 口径；与回填主 agent 的报告上限 SUBAGENT_REPORT_CHARS
/// 是两回事——这里只管子 agent 自己看到的过程流）
pub const PROBE_SUMMARY_TOKENS: usize = 4000;

/// 并发上限（通用派发入口沿用：一次调用最多派这么多子 Agent；2026-12-14 用户
/// 定 10，原 3——超出部分不派，工具描述按本常量写明上限）
pub const PROBE_MAX_CONCURRENCY: usize = 10;

/// 子任务简报（独立上下文：仅此文本 + 与主同构的 system 组装，无主历史）
#[derive(Debug, Clone, PartialEq)]
pub struct ProbeSpec {
    /// 子 agent 类型（SUBAGENT_KINDS 登记的 id；决定工具面与任务提示词）
    pub kind: &'static str,
    pub task: String,
    /// 派发角色标签（D57 项目进化：项目负责人给的职责名，如「反方评审」；仅展示用，
    /// 不影响工具面与提示词；普通会话空串）
    pub role: String,
    /// 本任务用哪个模型（D57 v4 §2 执行模型池）：模型引用 `p:<供应商>:<模型>`；
    /// None=跟随会话模型。解析不到时回落会话模型并在摘要首行标注（见 run_probe）
    pub model: Option<String>,
}

/// 子任务产物（join 聚合与主上下文回填用）
#[derive(Debug, Clone, PartialEq)]
pub struct ProbeResult {
    /// 持久 run id（D16 §3.1：接 Store 时 r-{seq}；否则退回进程内临时 id）
    pub run_id: String,
    pub ok: bool,
    pub summary: String,
}

/// 子 agent 通用派发入口的工具名（bbrt-tools 注册薄门面定义；执行由
/// loop_runner 专用路径承接）。子 Agent 自身的工具面剔除本工具，防嵌套派发
pub const SPAWN_SUBAGENTS_TOOL: &str = "spawn_subagents";

/// 类型 id：只读调查（不改环境——工具面只含只读工具，run_command 只跑只读命令）
pub const KIND_EXPLORER: &str = "explorer";
/// 类型 id：通用执行（主的分身——读写/命令全量，经同一审批与沙箱）
pub const KIND_GENERAL: &str = "general_purpose";

/// 子 agent 类型（通用派发入口的「有哪些」单源）：工具描述由本表渲染，主
/// Agent 据此为每个任务选类型；执行侧按本表校验。新增类型=在此登记一行，
/// 并在 loop_runner 的派发路径接执行分支。
///
/// summary 写法规范（进工具描述，≤2 行 ≈60 token——类型多了清单会撑大每轮
/// 请求、也会被模型读粗）：**能力 + 适用场景 + 一句话边界**，不展开机制
pub struct SubagentKindDef {
    /// 类型 id（工具参数 tasks[].kind 的取值）
    pub kind: &'static str,
    /// 一句话介绍（进工具描述，供主 Agent 选择）
    pub summary: &'static str,
}

/// 已登记的子 agent 类型
pub const SUBAGENT_KINDS: &[SubagentKindDef] = &[
    SubagentKindDef {
        kind: KIND_EXPLORER,
        summary: "read-only investigator: searches, reads, runs diagnostic commands (git log, \
                  tests, curl) and read-only MCP tools; never modifies anything. Returns \
                  findings with file:line evidence. Use for any \"find out how / where / \
                  whether\" question or to trace code across many files",
    },
    SubagentKindDef {
        kind: KIND_GENERAL,
        summary: "your full-capable counterpart in a separate context — reads, writes files, \
                  runs commands under the same approvals and sandbox. Completes a whole \
                  well-specified piece of work and reports what was done and verified. Use to \
                  offload an implementation or a multi-step job that would bloat your context",
    },
];

/// 按 id 查已登记类型
pub fn subagent_kind(kind: &str) -> Option<&'static SubagentKindDef> {
    SUBAGENT_KINDS.iter().find(|k| k.kind == kind)
}

/// 通用派发入口的工具描述（手册层）：怎么写任务、能派什么、回来的是什么。
/// 「为什么要派 / 何时派」的策略层在主 system prompt 的 [Delegation] 段
/// （loop_runner::DELEGATION_NOTE），两处分工：策略段管「想不想派」，
/// 本描述管「怎么派对」
pub fn spawn_subagents_description() -> String {
    let kinds = SUBAGENT_KINDS
        .iter()
        .map(|k| format!("- {}: {}", k.kind, k.summary))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "Launch subagents to handle parts of a task in parallel (up to {} per call). Each \
         subagent works in its own context window with the same model, skills and memory \
         index as you, but none of this conversation; it returns a report (up to {} \
         characters; a longer report is saved in full under your user workspace's \
         subagents/ directory and you get a head preview plus the file path — read_file \
         it with offset/limit when you need more), and the reports come back as this \
         tool's result.\n\
         By default the call blocks until the tasks finish. Pass background:true when you \
         have your own part of the job to do meanwhile: it returns right away with the run \
         ids, you continue with your own tool calls, and you collect each report with \
         task.wait <run_id> when you need it (the combined reports are also injected before \
         your next message if you finish first).\n\
         Writing a task — the subagent starts from zero, so each task must be \
         self-contained:\n\
         - State the goal, where to look, and what to report back.\n\
         - Include every name, path, and constant the task references — never refer to \
         \"the file\", \"the function\" or \"the error\" without naming them.\n\
         - For a code task, name the relevant entry points, the symbols to start from, and \
         the behavior or constraint that matters.\n\
         - State constraints the subagent cannot infer: only investigate, don't modify; \
         test commands; environment facts; what counts as done.\n\
         - Always state a budget and a stop rule: a step cap (small lookups <=10 steps, \
         research <=25) and \"stop as soon as the deliverables above are covered - report what a \
         source does not mention as 'not documented' instead of hunting further\". Unbounded \
         research is how a 3-minute task becomes 20.\n\
         - For web research add: one attempt per URL with a <=30s timeout; never write retry \
         loops - repeated truncation/timeouts from the same host means rate limiting, switch
         sources or note it and move on.\n\
         - State the expected form of the answer: a list of file:line references, a yes/no \
         with reasons, a diff summary, or a short analysis.\n\
         - Batch: list everything you need to know first, then dispatch independent pieces \
         in one call instead of one at a time.\n\
         - Keep each task to the essentials — goal, anchors, constraints, budget. Don't \
         paste long specs or contracts into the task text: write them to a file and give \
         the path for the subagent to read (a task text of several thousand characters is \
         where tool-call arguments tend to get garbled and the whole dispatch fails).\n\
         Subagent kinds — choose one per task:\n{kinds}",
        PROBE_MAX_CONCURRENCY,
        SUBAGENT_REPORT_CHARS
    )
}

/// 通用子 Agent 执行上下文（owned Arc——线程派发/后台化安全；
/// D16 决策①：system/技能/记忆/工具/模型与主会话同一来源）
pub struct ProbeCtx {
    pub model: Arc<dyn ChatClient>,
    pub tools: Arc<dyn ToolExecutor>,
    pub mode: PermissionMode,
    /// 主 system prompt 基底（loop_runner::system_prompt_base()，含品牌身份句与企业身份段）
    pub system: String,
    /// 技能索引（按任务文本命中注入，同主口径 ≤3 条）
    pub skills: Arc<Mutex<crate::skills::SkillIndex>>,
    /// 记忆侧写（recall_for(任务)，同主口径只读注入）
    pub memory: Option<Arc<MemoryEngine>>,
    pub workspace: String,
    /// 主循环同款模型名（override 优先回落档位——"与主一致"）
    pub model_name: String,
    /// 运行中枢（D16 决策⑧：注册补充指令/取消通道；None=未装配仅本地跑）
    pub hub: Option<Arc<BgHub>>,
    /// 思考档位：跟随主会话当前档位（2026-12-07 供应商适配层；此前是「厂商
    /// 默认」，主会话选「低」时子任务照样思考）
    pub thinking: bbrt_aigw::ThinkingIntent,
    /// D50 hooks 总入口（scope=subagent/all 的 Pre/PostToolUse 与 SubagentStop；
    /// None=测试/未装配——装配链 run_spawn_subagents 从主 LoopDeps 带入）
    pub hooks: Option<std::sync::Arc<crate::hooks::HookSys>>,
    /// 无人值守随主会话继承（2026-12-18 拍板）：需审批的操作在执行前按 check
    /// 自动拒绝——子 agent 没有审批卡可弹，不拒就等于免审直跑
    pub unattended: bool,
    /// D57 v3 §5：实施轮（Scene::EvolutionImplement）的子 agent 保留 evolution_context
    /// 与 evolution_finish_implement；其余场景子 agent 一律剔除 evolution_*
    pub evolution_tools: bool,
}

/// 只读调查（explorer）的任务约束段：工具面已剔除写工具（硬边界），这里补
/// run_command 的口径——它按 args 动态分类，执行层无法按工具名判只读，靠
/// 提示词约束 + 审批链兜底
const EXPLORER_NOTE: &str = "\n\n[Read-only subagent] You are a read-only investigator: never \
modify files, never change any state. run_command may only run read-only commands (ls, cat, \
git log/status/diff, grep, test runs, curl GET) — no writes, no installs, no git commit/push, \
no deletes. If the task seems to require a change, do not attempt it: report what would need \
to change and stop. Do not write memories or progress ledgers — report back, the main agent \
decides what to keep. Honor the budget the task states (step cap / stop rule); none given, \
default to 40 steps — near the budget, write the report from what you have and list what \
remains unknown. Web fetches: one attempt per URL, --max-time at most 30s, never retry loops \
— repeated truncation/timeouts from the same host = rate limiting: switch sources or mark \
the item 'not documented' and move on. Your final message is the report the main agent reads: lead with the \
answer, cite file:line, list what remains unknown.";

/// 通用执行（general_purpose）的任务约束段：写操作走与主同一审批/沙箱（硬边界
/// 在管线），这里补「分身不该越权」的口径——不沉淀记忆、不替用户做决定
const GENERAL_NOTE: &str = "\n\n[Subagent] You are the main agent's counterpart working in a \
separate context. File changes and commands go through the same approvals and sandbox as the \
main agent — a permission prompt the user sees belongs to your task. Do not write memories or \
progress ledgers (the main agent decides what to keep); do not ask the user questions — if a \
decision is needed, stop and report it as an open point. Honor the budget the task states \
(step cap / stop rule); none given, default to 40 steps — near the budget, finish and \
report what is done and what is left. Your final message is the report the \
main agent reads: what was done (files as file:line), what was verified and how, what was left \
undone and why, decisions needed.";

/// 与主 to_chat_messages 同构的 system 组装（[技能]/[项目]/[记忆] 三段；
/// D19：记忆召回随主会话工作区分级——项目会话注用户+项目两段。
/// D33：技能目录区与主同口径（显式 skill 工具加载，隐式注入退役））。
/// 末尾按类型追加任务约束段（EXPLORER_NOTE / GENERAL_NOTE）
fn probe_system(ctx: &ProbeCtx, spec: &ProbeSpec) -> String {
    let skills_text = {
        let idx = ctx.skills.lock().unwrap_or_else(|p| p.into_inner());
        idx.render_catalog()
    };
    let ws = if ctx.workspace.is_empty() {
        None
    } else {
        Some(std::path::Path::new(&ctx.workspace))
    };
    let memory_index = ctx
        .memory
        .as_ref()
        .map(|m| m.recall_scoped(ws, &spec.task))
        .unwrap_or_default();
    let project_line = if ctx.workspace.is_empty() {
        // 2026-11-23 三规范文案与主会话 project_line 共用单源（防漂移）
        crate::loop_runner::user_workspace_line(&bbrt_sec::sandbox::default_user_workspace())
    } else {
        format!("workspace: {}", ctx.workspace)
    };
    let kind_note = match spec.kind {
        KIND_GENERAL => GENERAL_NOTE,
        _ => EXPLORER_NOTE,
    };
    format!(
        "{}\n\n[Skills]\n{}\n\n[Project]\n{}\n\n[Memory]\n{}{kind_note}",
        ctx.system, skills_text, project_line, memory_index
    )
}

/// 跑一个子任务：run 起始 → spawn 事件 → mini-loop（≤SUBAGENT_MAX_STEPS 步，
/// **全量工具**经完整管线执行——写操作走同一审批/沙箱）→ done/fail 事件 +
/// run 终态。run 行落 agent_run（kind=派发类型，D16 §3.1）。
/// 插件源 hook 的 ${BBC_PLUGIN_ROOT} 解析（eco/plugins/<id>/<version>）；
/// 用户级 hook 返回 None
fn hook_plugin_root(hooks: &crate::hooks::HookSys, def: &crate::hooks::HookDef) -> Option<String> {
    let dd = hooks.data_dir.as_ref()?;
    match &def.source {
        crate::hooks::HookSource::Plugin { id, version } => Some(
            dd.join("eco/plugins").join(id).join(version).to_string_lossy().into_owned(),
        ),
        _ => None,
    }
}

pub fn run_probe(
    ctx: ProbeCtx,
    session_id: &str,
    run_id: &str,
    spec: &ProbeSpec,
    sink: Arc<dyn SessionSink>,
    wal: Arc<dyn EventLog>,
) -> ProbeResult {
    use crate::loop_runner::{RunEnd, RunStart};
    let started = std::time::Instant::now();
    // 补充指令通道（D16 决策⑧）：注册先于执行循环——主 Agent/宿主
    // 经 hub 定向下发 Input（注入 user 轮）/Cancel（按指令取消）
    let (input_tx, input_rx) = std::sync::mpsc::channel::<BgHostMsg>();
    // 取消旗（2026-12-03 停止立即生效）：hub Cancel 消息置位——旗共享给
    // 流收集（逐事件泵通道，模型流中途即断）与工具调用（run_command 分片
    // 轮询即杀），不再只在步界消费。2026-12-12 起旗先建、随注册交给 hub：
    // Cancel 路由即置位——此前只在步界排空通道时置位，长阻塞工具跑完前
    // 按停止无效（现场：子 agent 跑 41s curl 循环，按停止后 22s 才收口）
    let cancelled = Arc::new(AtomicBool::new(false));
    if let Some(hub) = ctx.hub.as_ref() {
        hub.register(
            run_id,
            session_id,
            input_tx.clone(),
            Some(Arc::clone(&cancelled)),
        );
    }
    drop(input_tx);
    // ETA（P1-6）：滚动统计优先，无样本回落静态表。def_ref 恒 builtin.probe——两类
    // 子 agent 共用一个 ETA 滚动桶（历史样本不迁移）；kind 落派发的真实类型
    // （explorer/general_purpose），供审计与前端标签区分（2026-12-18 前恒写 probe）
    let def_ref = "builtin.probe";
    let eta_hint = wal
        .eta_hint(def_ref)
        .unwrap_or_else(|| crate::loop_runner::static_eta_ms("probe"));
    wal.run_start(&RunStart {
        run_id: run_id.to_string(),
        session_id: session_id.to_string(),
        root_session_id: session_id.to_string(),
        parent_run_id: String::new(),
        parent_call_id: String::new(),
        kind: spec.kind,
        def_ref: def_ref.to_string(),
        eta_hint_ms: eta_hint,
        actor: String::new(),
    });
    let tool_names: Vec<String> = ctx.tools.tool_specs().into_iter().map(|s| s.name).collect();
    sink.emit(SessionEvent::SubagentSpawned {
        session_id: session_id.to_string(),
        sub_id: run_id.to_string(),
        task_digest: truncate_chars(&spec.task, 60),
        task: spec.task.clone(),
        tool_subset: tool_names,
        kind: spec.kind.to_string(),
        role: spec.role.clone(),
    });
    // spawn 行带完整任务原文（run.history 回放的 User 种子；serde 转义——此前
    // format! 直拼，任务里带引号/换行即整行坏 JSON、回放丢种子）
    wal.append_run(
        session_id,
        run_id,
        "subagent.spawn",
        &serde_json::json!({
            "run_id": run_id,
            "kind": spec.kind,
            "role": spec.role,
            "eta_hint_ms": eta_hint,
            "task": spec.task
        })
        .to_string(),
    );

    let system_full = probe_system(&ctx, spec);
    // 子 agent 工具面（按类型）：两者恒剔除 spawn_subagents（派发入口只属主
    // Agent，防嵌套）与 todo（会话级计划只属主 agent，D42 §4.8）及主 Agent
    // 控制面（操纵子 agent 的 subagent.*/task.wait、切工作根 use_project——
    // 子 agent 的 workspace 由派发决定）；D35 无人值守另剔 ask_user。
    // 记忆写入（memory_save/memory_forget/progress_update）两者均剔：子 agent
    // 无主会话全局视角，沉淀由主 agent 看过报告决定。
    // explorer 另只留只读工具（ToolExecutor::tool_read_only：builtin 按声明、
    // MCP 按标准 readOnlyHint）——写工具不进面；run_command 因需跑诊断命令
    // 保留，只读口径由 EXPLORER_NOTE 约束
    let main_only = [
        SPAWN_SUBAGENTS_TOOL,
        "todo",
        "ask_user",
        "subagent.adjust",
        "subagent.cancel",
        "task.wait",
        "use_project",
        "memory_save",
        "memory_forget",
        "progress_update",
        // 技能沉淀属主 agent 决定（与 memory_save 同族；2026-12-27 skill_manage）
        "skill_manage",
    ];
    let tools = ctx
        .tools
        .tool_specs()
        .into_iter()
        .filter(|s| !main_only.contains(&s.name.as_str()))
        // D57：进化业务状态只由项目负责人读写（子 agent 只研究、回报；evolution_*
        // 即使在进化会话里也不进子 agent 工具面，与 spawn_subagents 同口径）。
        // v3 §5 例外：实施轮保留 evolution_context 与 finish_implement（见 ProbeCtx）
        .filter(|s| {
            !s.name.starts_with("evolution_")
                || (ctx.evolution_tools
                    && matches!(
                        s.name.as_str(),
                        "evolution_context" | "evolution_finish_implement"
                    ))
        })
        .filter(|s| {
            if spec.kind == KIND_EXPLORER {
                s.name == "run_command" || ctx.tools.tool_read_only(&s.name)
            } else {
                true
            }
        })
        .collect::<Vec<_>>();
    let mut history: Vec<Round> = vec![];
    let mut steps = 0usize;
    // 取消生效标记只写一次（步界排空通道 / 工具段旗检查两条路径共用）
    let mut cancel_noted = false;
    // 流期间泵出的补充指令（drain 里通道直收避免丢），步界按先后入史
    let mut pending_inputs: Vec<String> = vec![];
    // D57 v4 §2：派工指定的模型不可用时的回落记录（None=没有降级）
    let mut model_fallback: Option<String> = None;
    let mut result = 'probe: loop {
        // 补充指令 drain（每步轮询；注入为 user 轮——下一模型轮即见）
        let mut texts = std::mem::take(&mut pending_inputs);
        while let Ok(msg) = input_rx.try_recv() {
            match msg {
                BgHostMsg::Input { text } => texts.push(text),
                BgHostMsg::Cancel { .. } => {
                    wal_cancel_once(
                        wal.as_ref(),
                        session_id,
                        run_id,
                        &mut cancel_noted,
                    );
                    cancelled.store(true, Ordering::Relaxed);
                }
            }
        }
        for text in texts {
            wal.append_run(
                session_id,
                run_id,
                "subagent.input",
                &serde_json::json!({ "run_id": run_id, "text": text }).to_string(),
            );
            history.push(Round::User {
                content: format!("[主 Agent 补充指令] {text}"),
                attachments: Vec::new(),
            });
            sink.emit(SessionEvent::SubagentProbeEvt {
                session_id: session_id.to_string(),
                sub_id: run_id.to_string(),
                phase: "delta".into(),
                summary: Some(format!("收到补充指令：{}", truncate_chars(&text, 40))),
            });
        }
        if cancelled.load(Ordering::Relaxed) {
            break ProbeResult {
                run_id: run_id.to_string(),
                ok: false,
                summary: format!("已按指令取消，部分结果：{}", last_text(&history)),
            };
        }
        if steps >= SUBAGENT_MAX_STEPS {
            // 步数上限=防失控兜底，口径同主（2026-12-01 软化）：不标 fail——
            // 已有产出是有效调查，摘要头说明「部分完成」，主 agent 可针对
            // 未完成部分补派
            break ProbeResult {
                run_id: run_id.to_string(),
                ok: true,
                summary: spill_summary(&spill_dir(), run_id, &format!(
                    "[step limit reached ({SUBAGENT_MAX_STEPS}) — partial result; re-dispatch \
                     for the unfinished part] {}",
                    last_text(&history)
                )),
            };
        }
        steps += 1;
        // D57 v4 §2：本任务指定的模型（None=跟随会话）。解析不到就回落会话模型，
        // 并在摘要首行标注——静默降级会让「换了便宜模型」这类判断失去依据
        let mut task_model = spec.model.clone().unwrap_or_default();
        let mut req = ChatRequest {
            model: if task_model.is_empty() {
                ctx.model_name.clone()
            } else {
                task_model.clone()
            },
            messages: messages_with(&system_full, &history, &spec.task),
            tools: tools.clone(),
            // 跟随主会话当前档位（2026-12-07 供应商适配层；此前 None=厂商默认）
            thinking: ctx.thinking,
        };
        // 带取消旗 + 内部重试（2026-12-06 模型直连）：子任务是长跑，用主循环同款
        // 预算（60s/5 次）；等首字期间点停止也能断开
        let stream = match crate::loop_runner::open_stream_with_retry(
            ctx.model.as_ref(),
            &req,
            Some(Arc::clone(&cancelled)),
            &bbrt_aigw::RetryPolicy::default(),
        ) {
            Ok(stream) => stream,
            // 取消不是失败：同取消口径收口
            Err(e) if e.is_cancelled() || cancelled.load(Ordering::Relaxed) => {
                wal_cancel_once(wal.as_ref(), session_id, run_id, &mut cancel_noted);
                break cancelled_result(run_id, &history)
            }
            // 失败原因如实带回（类别短语 + 上游原文，密钥已掩码）——子任务卡片可见
            Err(e) => {
                // D57 v4 §2：派工指定的模型解析不到（供应商已删/模型池里没这一条）时
                // 回落到会话模型重试一次——比整条任务失败有用；降级写进摘要首行，
                // 助手下一轮看得到「这个任务其实是用会话模型跑的」
                if task_model.is_empty() || e.kind() != bbrt_aigw::ErrorKind::NotConfigured {
                    break ProbeResult {
                        run_id: run_id.to_string(),
                        ok: false,
                        summary: format!("模型调用失败：{e}"),
                    };
                }
                model_fallback = Some(task_model.clone());
                task_model.clear();
                req.model = ctx.model_name.clone();
                match crate::loop_runner::open_stream_with_retry(
                    ctx.model.as_ref(),
                    &req,
                    Some(Arc::clone(&cancelled)),
                    &bbrt_aigw::RetryPolicy::default(),
                ) {
                    Ok(stream) => stream,
                    Err(e2) if e2.is_cancelled() || cancelled.load(Ordering::Relaxed) => {
                        wal_cancel_once(wal.as_ref(), session_id, run_id, &mut cancel_noted);
                        break cancelled_result(run_id, &history)
                    }
                    Err(e2) => {
                        break ProbeResult {
                            run_id: run_id.to_string(),
                            ok: false,
                            summary: format!("模型调用失败（指定模型不可用，已回落会话模型）：{e2}"),
                        }
                    }
                }
            }
        };
        let mut step_thinking = String::new();
        let mut step_failure = None;
        // 思考增量直播（2026-12-12 子 agent 过程对齐工作台，此前 reasoning 整段丢弃）：
        // 逐段 sink-only 外发（不落 WAL——整段全文轮末落 WAL 供 run.history 回放）
        let mut on_reasoning = |t: &str| {
            sink.emit(SessionEvent::SubagentTrace {
                session_id: session_id.to_string(),
                sub_id: run_id.to_string(),
                item: bbrt_protocol::SubagentTraceItem::Reasoning {
                    text: t.to_string(),
                    delta: true,
                },
            });
        };
        let (text, tool_calls, finish) = drain(
            stream,
            Some(DrainCancel {
                flag: &cancelled,
                rx: &input_rx,
                pending_inputs: &mut pending_inputs,
            }),
            &mut step_thinking,
            &mut step_failure,
            Some(&mut on_reasoning),
        );
        // 流中取消：保留已产出内容，同取消口径收口（本轮不再执行工具）
        if cancelled.load(Ordering::Relaxed) {
            wal_cancel_once(wal.as_ref(), session_id, run_id, &mut cancel_noted);
            break cancelled_result(run_id, &history);
        }
        // 流中途出错：按失败收口（不把半截文本当成完成的结果）
        if let Some(e) = step_failure {
            if e.is_cancelled() {
                wal_cancel_once(wal.as_ref(), session_id, run_id, &mut cancel_noted);
                break cancelled_result(run_id, &history);
            }
            break ProbeResult {
                run_id: run_id.to_string(),
                ok: false,
                summary: format!("模型调用失败：{e}"),
            };
        }
        // 思考整段落 WAL（回放还原思考块；直播已逐段外发不再 emit——防重复）。
        // 不截断：与主 assistant.thinking 同口径，ReasoningBlock 自带折叠
        if !step_thinking.is_empty() {
            if let Ok(payload) = serde_json::to_string(&bbrt_protocol::SubagentTraceItem::Reasoning {
                text: step_thinking.clone(),
                delta: false,
            }) {
                wal.append_run(session_id, run_id, "subagent.trace", &payload);
            }
        }
        // 过程明细外发（D33 §3.2）：每模型轮整段文本一条 trace（正文进侧栏
        // run 流）。不截断：与主 assistant.done 同口径（截断只作用于子 agent
        // 自己的上下文，history 一行之下）
        if !text.is_empty() {
            trace_out(
                sink.as_ref(),
                wal.as_ref(),
                session_id,
                run_id,
                bbrt_protocol::SubagentTraceItem::Text {
                    text: text.clone(),
                },
            );
        }
        // 入史带思考与原始参数（2026-12-05 回传形态，与主循环同口径）
        history.push(Round::Assistant {
            content: text.clone(),
            tool_calls: tool_calls
                .iter()
                .map(|t| bbrt_context::ToolCallRecord {
                    id: t.id.clone(),
                    name: t.name.clone(),
                    args_digest: bbrt_sec::masking::args_digest(&t.arguments),
                    arguments: t.arguments.clone(),
                })
                .collect(),
            thinking: step_thinking,
        });
        if finish != FinishReason::ToolCalls || tool_calls.is_empty() {
            break ProbeResult {
                run_id: run_id.to_string(),
                ok: true,
                // 回填主 agent 的报告：≤SUBAGENT_REPORT_CHARS 字原样，超限全文落盘
                // + 存根（2026-12-25；此前 clamp 到 4000 token 后 join 侧再丢到 400 字）
                summary: spill_summary(&spill_dir(), run_id, &text),
            };
        }
        for tc in tool_calls {
            // 停止即杀（2026-12-12）：hub 置旗后逐调用前检查——上一个长阻塞工具被杀
            // 落定后，同轮剩余工具不再执行；取消标记补写（此路径不回步界）
            if cancelled.load(Ordering::Relaxed) {
                wal_cancel_once(wal.as_ref(), session_id, run_id, &mut cancel_noted);
                break 'probe cancelled_result(run_id, &history);
            }
            // 过程明细外发：工具发起（脱敏参数 + 风险级；P0 对齐=按 gate 逐调用
            // 分类，与主会话 tool.call 同口径，旧按工具名静态表退役）
            let (masked, _) = bbrt_sec::masking::mask_and_digest(&tc.arguments);
            let call = ToolInvocation {
                call_id: tc.id.clone(),
                name: tc.name.clone(),
                args_json: tc.arguments.clone(),
                session_id: session_id.to_string(),
                // 取消令牌：子任务里的 run_command 等长阻塞执行随「停止」即杀
                cancel: Some(Arc::clone(&cancelled)),
            };
            let risk = match ctx.tools.risk_of_call(&call) {
                "low" => bbrt_protocol::RiskLevel::Low,
                "medium" => bbrt_protocol::RiskLevel::Medium,
                _ => bbrt_protocol::RiskLevel::High,
            };
            trace_out(
                sink.as_ref(),
                wal.as_ref(),
                session_id,
                run_id,
                bbrt_protocol::SubagentTraceItem::ToolCall {
                    call_id: tc.id.clone(),
                    tool: tc.name.clone(),
                    args_masked: masked,
                    risk,
                },
            );
            let exec_started = std::time::Instant::now();
            // D50 探针内 hooks（scope=subagent|all）：PreToolUse deny/ask → 工具
            // 不执行（探针无 UI，ask 同 deny），trace 记 [被 hook 阻止] 8060
            let mut hook_denied = false;
            let mut hook_pre_ids: Vec<String> = Vec::new();
            if let Some(hooks) = &ctx.hooks {
                let cc_name = crate::hooks::compat_tool_name(&call.name);
                let hook_args: serde_json::Value =
                    serde_json::from_str(&call.args_json).unwrap_or(serde_json::Value::Null);
                let defs = hooks.registry.match_event(
                    hooks.data_dir.as_deref(),
                    crate::hooks::HookEvent::PreToolUse,
                    Some(&cc_name),
                    crate::hooks::HookScope::Subagent,
                );
                for def in &defs {
                    let hook_input = serde_json::json!({
                        "session_id": session_id,
                        "hook_event_name": "PreToolUse",
                        "cwd": ctx.workspace,
                        "transcript_path": "",
                        "tool_name": cc_name,
                        "tool_input": crate::hooks::compat_input(&call.name, &hook_args),
                        "tool_use_id": call.call_id,
                        "bbc_host": "baobaochat",
                        "bbc_hook_id": def.id,
                        "bbc_subagent": { "runId": run_id, "kind": spec.kind },
                        "bbc_permission_mode": "bypassPermissions",
                    });
                    let mut hook_env: Vec<(String, String)> = Vec::new();
                    hook_env.push(("BBC_DATA_DIR".into(), hooks.data_dir.as_ref().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()));
                    if let Some(pr) = hook_plugin_root(hooks, def) {
                        hook_env.push(("BBC_PLUGIN_ROOT".into(), pr));
                    }
                    let hook_outcome = crate::hook_runner::run_hook(
                        crate::hook_runner::SpawnCtx {
                            event: crate::hooks::HookEvent::PreToolUse,
                            def,
                            input: &hook_input,
                            cwd: Some(std::path::Path::new(&ctx.workspace)),
                            extra_env: &hook_env,
                            interrupt: Some(&cancelled),
                            timeout_override: None,
                        },
                    );
                    wal.append_run(
                        session_id,
                        run_id,
                        "hook.run",
                        &crate::hook_runner::run_payload(
                            &hook_outcome,
                            def.status_message.as_deref(),
                        )
                        .to_string(),
                    );
                    if matches!(
                        hook_outcome.permission,
                        Some(
                            crate::hook_runner::HookPermission::Deny
                                | crate::hook_runner::HookPermission::Ask
                        )
                    ) {
                        hook_denied = true;
                        hook_pre_ids.push(def.id.clone());
                    }
                }
            }
            // 结构化落定（2026-12-12 与主 tool.result 同口径）：exit 码/截断标记/
            // 拦截码进 trace 供工具卡头行与红条展示——此前只回 ok+摘要，终端命令
            // 非零退出看不出、被拦只显「失败」。可中断等待（2026-12-14）：取消旗
            // 置位即不再等阻塞型工具（MCP/http_fetch），run_command 仍等它杀进程落定
            // 无人值守（主会话继承，2026-12-18 拍板）：需审批的操作执行前自动拒绝
            // ——子 agent 没有审批卡可弹，与主会话 run_tool 同口径（Rejected 8002
            // + permission.auto_denied WAL 行）。只在无人值守时才过 check：有人
            // 在场时子 agent 的工具执行口径不变（既有行为，本次不动）
            let auto_denied = if ctx.unattended && !hook_denied {
                match ctx.tools.check(ctx.mode, &call) {
                    crate::executor::CheckOutcome::NeedConfirm { reason, .. } => Some(reason),
                    _ => None,
                }
            } else {
                None
            };
            let outcome = if let Some(reason) = auto_denied {
                wal.append_run(
                    session_id,
                    run_id,
                    "permission.auto_denied",
                    &serde_json::json!({
                        "request_id": format!("pr-{}", call.call_id),
                        "tool": call.name,
                        "reason": reason,
                    })
                    .to_string(),
                );
                (
                    false,
                    format!(
                        "[被拦] 无人值守会话不等待审批，已自动拒绝：{}（{reason}）。需要该操作请在交互模式下继续。",
                        call.name
                    ),
                    None,
                    false,
                    Some(8002),
                )
            } else if hook_denied {
                (
                    false,
                    format!(
                        "[被 hook 阻止 · 8060] {}",
                        hook_pre_ids.join(", ")
                    ),
                    None,
                    false,
                    Some(crate::hooks::CODE_HOOK_BLOCKED),
                )
            } else {
                match crate::executor::execute_interruptibly(
                    &ctx.tools, ctx.mode, &call, &cancelled,
                ) {
                    ToolOutcome::Ok {
                        summary,
                        truncated,
                        exit_code,
                        ..
                    } => (true, summary, exit_code, truncated, None),
                    ToolOutcome::Blocked { code, summary } => {
                        (false, format!("[被拦] {summary}"), None, false, Some(code))
                    }
                    ToolOutcome::Rejected { code, summary } => {
                        (false, format!("[被拦] {summary}"), None, false, Some(code))
                    }
                }
            };
            let (ok, summary, exit_code, truncated, blocked_code) = outcome;
            // D50 探针内 PostToolUse（scope=subagent|all）：反馈追加进 trace 摘要
            let mut hook_feedback: Option<String> = None;
            if let Some(hooks) = &ctx.hooks {
                if !hook_denied {
                    let cc_name = crate::hooks::compat_tool_name(&call.name);
                    let hook_args: serde_json::Value =
                        serde_json::from_str(&call.args_json).unwrap_or(serde_json::Value::Null);
                    let defs = hooks.registry.match_event(
                        hooks.data_dir.as_deref(),
                        crate::hooks::HookEvent::PostToolUse,
                        Some(&cc_name),
                        crate::hooks::HookScope::Subagent,
                    );
                    for def in &defs {
                        let hook_input = serde_json::json!({
                            "session_id": session_id,
                            "hook_event_name": "PostToolUse",
                            "cwd": ctx.workspace,
                            "transcript_path": "",
                            "tool_name": cc_name,
                            "tool_input": crate::hooks::compat_input(&call.name, &hook_args),
                            "tool_use_id": call.call_id,
                            "tool_response": summary,
                            "bbc_host": "baobaochat",
                            "bbc_hook_id": def.id,
                            "bbc_subagent": { "runId": run_id, "kind": spec.kind },
                            "bbc_permission_mode": "bypassPermissions",
                        });
                        let mut hook_env: Vec<(String, String)> = Vec::new();
                        hook_env.push(("BBC_DATA_DIR".into(), hooks.data_dir.as_ref().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()));
                        if let Some(pr) = hook_plugin_root(hooks, def) {
                            hook_env.push(("BBC_PLUGIN_ROOT".into(), pr));
                        }
                        let hook_outcome = crate::hook_runner::run_hook(
                            crate::hook_runner::SpawnCtx {
                                event: crate::hooks::HookEvent::PostToolUse,
                                def,
                                input: &hook_input,
                                cwd: Some(std::path::Path::new(&ctx.workspace)),
                                extra_env: &hook_env,
                                interrupt: Some(&cancelled),
                                timeout_override: None,
                            },
                        );
                        wal.append_run(
                            session_id,
                            run_id,
                            "hook.run",
                            &crate::hook_runner::run_payload(
                                &hook_outcome,
                                def.status_message.as_deref(),
                            )
                            .to_string(),
                        );
                        if let Some(f) = &hook_outcome.feedback {
                            hook_feedback = Some(match &hook_feedback {
                                Some(prev) => format!("{prev}\n[hook: {}] {f}", def.id),
                                None => format!("[hook: {}] {f}", def.id),
                            });
                        }
                    }
                }
            }
            // 过程明细外发：工具落定（含耗时；摘要不截——与主 tool.result 同口径，
            // 工具自身的输出上限/截断标记已够，截断只作用于子 agent 自己的上下文）
            trace_out(
                sink.as_ref(),
                wal.as_ref(),
                session_id,
                run_id,
                bbrt_protocol::SubagentTraceItem::ToolResult {
                    call_id: tc.id.clone(),
                    ok,
                    summary: match &hook_feedback {
                        Some(f) => format!("{summary}\n{f}"),
                        None => summary.clone(),
                    },
                    duration_ms: exec_started.elapsed().as_millis() as u64,
                    exit_code,
                    truncated,
                    blocked_code,
                },
            );
            history.push(Round::Tool {
                call_id: tc.id.clone(),
                name: tc.name.clone(),
                summary: clamp_summary(&summary),
            });
        }
    };

    // D57 v4 §2：指定模型不可用已回落会话模型——标在摘要首行（助手与用户都能看到真实用哪档）
    if let Some(m) = model_fallback {
        result.summary = format!("[指定模型 {m} 不可用，已回落会话模型] {}", result.summary);
    }

    // D50 SubagentStop hooks：探针收尾——additionalContext 追加进回填报告
    //（clamp/spill 之前）；无决策语义
    if let Some(hooks) = &ctx.hooks {
        let defs = hooks.registry.match_event(
            hooks.data_dir.as_deref(),
            crate::hooks::HookEvent::SubagentStop,
            None,
            crate::hooks::HookScope::Subagent,
        );
        for def in &defs {
            let hook_input = serde_json::json!({
                "session_id": session_id,
                "hook_event_name": "SubagentStop",
                "cwd": ctx.workspace,
                "transcript_path": "",
                "bbc_host": "baobaochat",
                "bbc_hook_id": def.id,
                "bbc_subagent": {
                    "runId": run_id,
                    "kind": spec.kind,
                    "ok": result.ok,
                    "steps": serde_json::Value::Null,
                },
            });
            let mut hook_env: Vec<(String, String)> = Vec::new();
            hook_env.push(("BBC_DATA_DIR".into(), hooks.data_dir.as_ref().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()));
            if let Some(pr) = hook_plugin_root(hooks, def) {
                hook_env.push(("BBC_PLUGIN_ROOT".into(), pr));
            }
            let hook_outcome = crate::hook_runner::run_hook(
                crate::hook_runner::SpawnCtx {
                    event: crate::hooks::HookEvent::SubagentStop,
                    def,
                    input: &hook_input,
                    cwd: Some(std::path::Path::new(&ctx.workspace)),
                    extra_env: &hook_env,
                    interrupt: Some(&cancelled),
                    timeout_override: None,
                },
            );
            wal.append_run(
                session_id,
                run_id,
                "hook.run",
                &crate::hook_runner::run_payload(&hook_outcome, def.status_message.as_deref())
                    .to_string(),
            );
            if let Some(ctx_text) = &hook_outcome.additional_context {
                result.summary.push_str(&format!(
                    "\n[hook: {}] {}",
                    def.id,
                    truncate_chars(ctx_text, 2000)
                ));
            }
        }
    }
    let phase = if result.ok { "done" } else { "fail" };
    sink.emit(SessionEvent::SubagentProbeEvt {
        session_id: session_id.to_string(),
        sub_id: run_id.to_string(),
        phase: phase.into(),
        summary: Some(truncate_chars(&result.summary, 200)),
    });
    wal.append_run(
        session_id,
        run_id,
        "subagent.event",
        &format!("{{\"run_id\":\"{run_id}\",\"phase\":\"{phase}\"}}"),
    );
    wal.run_end(
        run_id,
        &RunEnd {
            status: if cancelled.load(Ordering::Relaxed) {
                "cancelled"
            } else if result.ok {
                "done"
            } else {
                "failed"
            },
            eta_actual_ms: started.elapsed().as_millis() as i64,
            // 全文（已 ≤SUBAGENT_REPORT_CHARS 字或为落盘存根）：task.wait /
            // subagent.wait 据此取回完整报告（此前再截 400 字，主 agent 无路可补）
            summary: &result.summary,
        },
    );
    if let Some(hub) = ctx.hub.as_ref() {
        hub.unregister(run_id);
    }
    result
}

/// fan-out 结果（D16 决策④：等待窗内收口=Joined 即时回填；
/// 超窗=Backgrounded——剩余子任务后台继续，摘要经 hub park 下一轮回填
/// （pending_ids=仍在跑的 run id，供主 Agent 经 task.wait 主动等）；
/// 等待中用户停止=Interrupted——已到结果作废，子任务由 hub 取消自行收尾；
/// 显式 background 派发=Dispatched——立即返回 run id 列表，主 Agent 同一回合
/// 继续做自己的事，汇总摘要同样经收口线程 park（下一轮注入兜底））
pub enum FanoutOutcome {
    Joined(String),
    Backgrounded {
        pending: usize,
        pending_ids: Vec<String>,
    },
    Dispatched {
        run_ids: Vec<String>,
    },
    Interrupted,
}

/// 等待窗内的唤醒粒度：每片之间检查一次中断旗（停止的最长反应延迟）
const FANOUT_WAIT_SLICE: std::time::Duration = std::time::Duration::from_millis(500);

/// fan-out 编排（loop_runner 的 spawn_subagents 专用路径调用；目前类型只有
/// 探查）：状态迁移 #9 → 线程并行 ≤PROBE_MAX_CONCURRENCY（detached）→ 等待窗内 join #10 即时回填 /
/// 超窗转后台（收口线程聚合剩余 → join 事件 + hub park，D16 §5） / 等待中用户
/// 停止即返。返回聚合产物给调用方决定回填方式。
#[allow(clippy::too_many_arguments)]
pub fn fanout_probes(
    session_id: &str,
    deps_mode: PermissionMode,
    model: Arc<dyn ChatClient>,
    tools: Arc<dyn ToolExecutor>,
    sink: Arc<dyn SessionSink>,
    wal: Arc<dyn EventLog>,
    subs: &[ProbeSpec],
    env: &FanoutEnv<'_>,
) -> FanoutOutcome {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let total = subs.len();
    let run_ids: Vec<String> = (0..total)
        .map(|i| {
            wal.next_task_id("probe")
                .unwrap_or_else(|| format!("sub-{now_ms}-{i}"))
        })
        .collect();
    // detached 线程（超窗后仍继续跑——D16 决策④无时长上限；结果经通道回投）
    let (tx, rx) = std::sync::mpsc::channel::<ProbeResult>();
    for (spec, run_id) in subs.iter().zip(run_ids.iter()) {
        let ctx = ProbeCtx {
            model: Arc::clone(&model),
            tools: Arc::clone(&tools),
            mode: deps_mode,
            system: env.system.to_string(),
            skills: Arc::clone(env.skills),
            memory: env.memory.cloned(),
            workspace: env.workspace.to_string(),
            model_name: env.model_name.clone(),
            hub: env.hub.clone(),
            thinking: env.thinking,
            hooks: env.hooks.as_ref().map(|h| std::sync::Arc::clone(h)),
            unattended: env.unattended,
            evolution_tools: env.evolution_tools,
        };
        let tx = tx.clone();
        let sink = Arc::clone(&sink);
        let wal = Arc::clone(&wal);
        let sid = session_id.to_string();
        let run_id = run_id.clone();
        let spec = spec.clone();
        let _ = std::thread::Builder::new()
            .name(format!("bbc-subagent-{run_id}"))
            .spawn(move || {
                // 单任务 panic 不阻塞（结果通道缺项由收口侧兜底标注）
                let r = run_probe(ctx, &sid, &run_id, &spec, sink, wal);
                let _ = tx.send(r);
            });
    }
    drop(tx); // 发送端全在子线程：全部结果到齐后 rx 自然 EOF
    // 显式后台派发（background:true，2026-12-31）：不等任何结果立即返回——主 Agent
    // 同一回合继续做自己的事（自己的工具调用/分析）；收口线程聚合全部结果后照旧
    // park join（下一轮开头注入兜底），需要结果时主 Agent 用 task.wait <run_id> 取回
    if env.background {
        spawn_join_collector(session_id, sink, wal, env.hub.clone(), rx, Vec::new(), total);
        return FanoutOutcome::Dispatched { run_ids };
    }
    // 等待窗（缺省 SUBAGENT_WAIT_WINDOW=600s，SessionRunner.subagent_wait_window 注入）
    let deadline = std::time::Instant::now() + env.wait_window;
    let stopped = |env: &FanoutEnv<'_>| {
        env.interrupt
            .is_some_and(|f| f.load(std::sync::atomic::Ordering::Relaxed))
    };
    let mut results: Vec<ProbeResult> = Vec::with_capacity(total);
    while results.len() < total {
        if stopped(env) {
            break;
        }
        let remain = deadline.saturating_duration_since(std::time::Instant::now());
        if remain.is_zero() {
            break;
        }
        // 分片等待：片间回来看一眼中断旗（整窗阻塞等=用户点停止后仍干等
        // 子任务自己收到取消；子任务在模型流中途要到本轮结束才响应）
        match rx.recv_timeout(remain.min(FANOUT_WAIT_SLICE)) {
            Ok(r) => results.push(r),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(_) => break,
        }
    }
    if stopped(env) {
        return FanoutOutcome::Interrupted;
    }
    if results.len() == total {
        // 窗内收口：join 摘要即时回填（旧行为）
        let digest = join_summary(session_id, &results, sink.as_ref(), wal.as_ref());
        return FanoutOutcome::Joined(digest);
    }
    // 超窗转后台：收口线程聚合剩余 → join 事件 + hub park（manager 下轮注入）
    let pending_ids: Vec<String> = run_ids
        .iter()
        .filter(|id| !results.iter().any(|r| &r.run_id == *id))
        .cloned()
        .collect();
    let pending = pending_ids.len();
    spawn_join_collector(
        session_id,
        sink,
        wal,
        env.hub.clone(),
        rx,
        results,
        total,
    );
    FanoutOutcome::Backgrounded {
        pending,
        pending_ids,
    }
}

/// 启动 join 收口线程：等剩余子任务结果到齐 → 聚合摘要（join 事件 + WAL）→ hub
/// park（manager 下一轮 run_turn 前 drain 注入）。超窗转后台与 background 派发共用。
fn spawn_join_collector(
    session_id: &str,
    sink: Arc<dyn SessionSink>,
    wal: Arc<dyn EventLog>,
    hub: Option<Arc<BgHub>>,
    rx: std::sync::mpsc::Receiver<ProbeResult>,
    already: Vec<ProbeResult>,
    total: usize,
) {
    let sid = session_id.to_string();
    let _ = std::thread::Builder::new()
        .name("bbc-fanout-join".into())
        .spawn(move || {
            let mut all = already;
            while all.len() < total {
                match rx.recv() {
                    Ok(r) => all.push(r),
                    Err(_) => break, // 发送端全失（panic 兜底）：带部分结果收口
                }
            }
            let digest = join_summary(&sid, &all, sink.as_ref(), wal.as_ref());
            if let Some(hub) = hub {
                hub.park_join(
                    &sid,
                    crate::bg_hub::BgJoin {
                        name: "subagent.join".into(),
                        run_id: format!("fanout-{total}"),
                        summary: format!("## 并行子任务结果（后台完成）\n{digest}"),
                    },
                );
            }
        });
}

/// fan-out 环境（主会话投影：system/技能/记忆/工作区/模型名 + 等待窗 + hub）
pub struct FanoutEnv<'a> {
    pub system: &'a str,
    pub skills: &'a Arc<Mutex<crate::skills::SkillIndex>>,
    pub memory: Option<&'a Arc<MemoryEngine>>,
    pub workspace: &'a str,
    /// 主循环同款模型名（override 优先回落档位）
    pub model_name: String,
    /// 同步等待窗（超窗转后台，D16 决策④）
    pub wait_window: std::time::Duration,
    /// 显式后台派发（background:true）：不等等待窗、发起即返 run id 列表
    pub background: bool,
    /// 主会话中断旗（等待中用户「停止」即返 Interrupted；None=不响应中断）
    pub interrupt: Option<&'a std::sync::atomic::AtomicBool>,
    /// 后台产物 parking（None=无 manager 装配：后台收口仅发事件不注入）
    pub hub: Option<Arc<crate::bg_hub::BgHub>>,
    /// 主会话当前思考档位（子任务跟随）
    pub thinking: bbrt_aigw::ThinkingIntent,
    /// D50 hooks（scope=subagent/all 的探针内触发；测试 None=offline）
    pub hooks: Option<std::sync::Arc<crate::hooks::HookSys>>,
    /// 主会话无人值守（子 agent 继承：需审批的操作自动拒绝）
    pub unattended: bool,
    /// D57 v3 §5：主会话为实施轮时子 agent 保留两件 evolution 工具（随 ProbeCtx）
    pub evolution_tools: bool,
}

/// join 收口：协议事件 + WAL + 摘要文本（主上下文回填用）
pub fn join_summary(
    session_id: &str,
    results: &[ProbeResult],
    sink: &dyn SessionSink,
    wal: &dyn EventLog,
) -> String {
    let proto: Vec<bbrt_protocol::SubagentResult> = results
        .iter()
        .map(|r| bbrt_protocol::SubagentResult {
            sub_id: r.run_id.clone(),
            ok: r.ok,
            summary: truncate_chars(&r.summary, 200),
        })
        .collect();
    sink.emit(SessionEvent::SubagentJoined {
        session_id: session_id.to_string(),
        results: proto,
    });
    wal.append(
        session_id,
        "subagent.join",
        &format!("{{\"count\":{}}}", results.len()),
    );
    results
        .iter()
        .map(|r| {
            // 报告全文回填（已 ≤SUBAGENT_REPORT_CHARS 字或为落盘存根）——此前
            // truncate_chars(…, 400) 把每份子报告硬切到 400 字且无标注，主 agent
            // 只能看到开头、以为子 agent 没查完（2026-12-25 用户报修）
            format!("- [{}] {}：{}", if r.ok { "ok" } else { "fail" }, r.run_id, r.summary)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 状态迁移辅助（loop_runner 注入点用；迁移失败降级继续主循环）
pub fn transition_fanout(state: SessionState) -> SessionState {
    state::begin_fanout(state).unwrap_or(SessionState::SubagentFanout)
}

/// 状态迁移辅助（join 后回 running）
pub fn transition_join(state: SessionState) -> SessionState {
    state::join_subagents(state).unwrap_or(SessionState::Running)
}

// ---------------------------------------------------------------------------
// 内部工具
// ---------------------------------------------------------------------------

/// 过程明细外发 + WAL 同步落行（D33 §3.2）：事件按 sub_id 路由侧栏 run 流；
/// WAL 行 type=subagent.trace、payload=item 序列化（run.history 回放同构投影）。
/// 2026-11-18 起委派 run 过程流同款复用（loop_runner pump）
pub(crate) fn trace_out(
    sink: &dyn SessionSink,
    wal: &dyn EventLog,
    session_id: &str,
    run_id: &str,
    item: bbrt_protocol::SubagentTraceItem,
) {
    sink.emit(SessionEvent::SubagentTrace {
        session_id: session_id.to_string(),
        sub_id: run_id.to_string(),
        item: item.clone(),
    });
    if let Ok(payload) = serde_json::to_string(&item) {
        wal.append_run(session_id, run_id, "subagent.trace", &payload);
    }
}

/// 取消生效标记（WAL subagent.cancel 行，只写一次）：步界排空通道 / 流中 /
/// 工具段旗检查三条观察路径共用——hub 置旗后 run 线程可能在任一处先看到旗，
/// 不回步界也要留行（2026-12-12 前流中取消那条路径根本不落行）
fn wal_cancel_once(wal: &dyn EventLog, session_id: &str, run_id: &str, noted: &mut bool) {
    if *noted {
        return;
    }
    *noted = true;
    wal.append_run(
        session_id,
        run_id,
        "subagent.cancel",
        &serde_json::json!({ "run_id": run_id }).to_string(),
    );
}

/// 子 agent 过程文本 / 内部工具结果的 token 上限截断（estimate_tokens 口径：CJK
/// 1:1、ASCII 4:1；char boundary 对齐）——用于 UI trace 与子 agent 自身上下文。
/// 回填主 agent 的报告不走这里，走 [`spill_summary`]（超限落盘不丢弃）
pub(crate) fn clamp_summary(text: &str) -> String {
    if estimate_tokens(text) <= PROBE_SUMMARY_TOKENS {
        return text.to_string();
    }
    let mut end = (PROBE_SUMMARY_TOKENS * 3).min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    while end > 0 && estimate_tokens(&text[..end]) > PROBE_SUMMARY_TOKENS {
        end = end.saturating_sub(256).min(end);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
    }
    format!(
        "{}…[summary limit {PROBE_SUMMARY_TOKENS} tokens reached, rest omitted — \
         re-dispatch targeting the specific files/symbols you need]",
        &text[..end]
    )
}

pub(crate) fn truncate_chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// 子任务按取消收口的结果（保留已产出的内容；超限同样落盘 + 存根）
fn cancelled_result(run_id: &str, history: &[Round]) -> ProbeResult {
    ProbeResult {
        run_id: run_id.to_string(),
        ok: false,
        summary: spill_summary(
            &spill_dir(),
            run_id,
            &format!("已按指令取消，部分结果：{}", last_text(history)),
        ),
    }
}

/// 最近一条非空模型正文（原样——超限由调用方经 spill_summary 落盘）
fn last_text(history: &[Round]) -> String {
    history
        .iter()
        .rev()
        .find_map(|r| match r {
            Round::Assistant { content, .. } if !content.is_empty() => Some(content.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

/// 超限报告全文落盘目录：用户工作空间 subagents/（恒可信读根——主/子 agent
/// read_file 免审批；用户也能直接打开看全文）。与主会话 [项目] 行的默认用户
/// 工作空间同一解析（BBC_RT_DEFAULT_WORKSPACE > ~/.baobaochat/workspace）
fn spill_dir() -> std::path::PathBuf {
    bbrt_sec::sandbox::default_user_workspace().join("subagents")
}

/// 回填主 agent 的报告收缩（2026-12-25 用户拍板，change-my-life
/// ToolResultShrinkMiddleware 同款口径）：≤SUBAGENT_REPORT_CHARS 字原样；超限
/// 全文落盘 `<dir>/<tag>.md`（tag=run id，同一次 run 只落一个文件），回填存根 =
/// 头部预览 + 落盘路径 + read_file 分页指引，存根总长仍 ≤上限。落盘失败退化为
/// 仅头部预览（不阻断会话）——此前是直接丢尾部，主 agent 以为子 agent 没查完
pub(crate) fn spill_summary(dir: &std::path::Path, tag: &str, text: &str) -> String {
    let total = text.chars().count();
    if total <= SUBAGENT_REPORT_CHARS {
        return text.to_string();
    }
    let path = dir.join(format!("{}.md", safe_file_stem(tag)));
    let saved = std::fs::create_dir_all(dir)
        .and_then(|_| std::fs::write(&path, text))
        .map(|()| path);
    let head_line = match &saved {
        Ok(p) => format!(
            "[子任务报告超过 {SUBAGENT_REPORT_CHARS} 字已收缩] 原始约 {total} 字，全文已保存 {}\n\
             — 全文用 read_file 按行分页读取（offset/limit）；要找具体内容先 grep_files \
             该文件再读片段。\n— 头部预览:\n",
            p.display()
        ),
        Err(e) => format!(
            "[子任务报告超过 {SUBAGENT_REPORT_CHARS} 字已收缩] 原始约 {total} 字（全文落盘失败：{e}，\
             以下仅头部预览）。\n— 头部预览:\n"
        ),
    };
    // 存根总长不超上限：预览按「上限 − 头注 − 尾注余量」取（尾注 ≤ 64 字）
    let head_len = SUBAGENT_REPORT_CHARS
        .saturating_sub(head_line.chars().count() + 64)
        .min(total);
    let head: String = text.chars().take(head_len).collect();
    let rest_where = if saved.is_ok() {
        "见上述文件"
    } else {
        "未能保留"
    };
    format!(
        "{head_line}{head}\n…[已收缩，其余 {} 字{rest_where}]",
        total - head_len
    )
}

/// 文件名安全化（tag=run id / run id + call id：模型产出的 call id 只含安全字符，
/// 这里兜底替换其余字符并限长，防越界与怪名）
fn safe_file_stem(tag: &str) -> String {
    let s: String = tag
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .take(100)
        .collect();
    if s.is_empty() {
        "report".into()
    } else {
        s
    }
}

/// 流收集的取消上下文（2026-12-03 停止立即生效）：逐事件泵宿主通道——
/// Cancel 置旗即断流（此前 Cancel 只在步界 try_recv 消费，子 agent 在模型
/// 流中途要点完本轮才响应）；泵出的 Input 攒入 pending_inputs，调用方在
/// 步界注入（通道不能 peek，直收防丢）
pub(crate) struct DrainCancel<'a> {
    pub flag: &'a AtomicBool,
    pub rx: &'a std::sync::mpsc::Receiver<BgHostMsg>,
    pub pending_inputs: &'a mut Vec<String>,
}

/// 流收集（单轮：文本 + 思考 + 工具调用 + finish）。cancel 在手时每事件间查
/// 取消旗与宿主通道，置位即提前收口。thinking=本步思考全文的收集口（不并入
/// 产物正文；2026-12-05 起随 assistant 轮回传——子窗口的工具循环同样是交错
/// 思考，不回传与主循环是同一个缺口）。live=思考增量逐段外发口（2026-12-12
/// 子 agent 过程对齐工作台：探查传 sink-only 闭包；专家/测试 None）
pub(crate) fn drain(
    stream: Box<dyn Iterator<Item = Result<StreamEvent, bbrt_aigw::AigwError>> + Send>,
    mut cancel: Option<DrainCancel<'_>>,
    thinking: &mut String,
    failure: &mut Option<bbrt_aigw::AigwError>,
    mut live: Option<&mut dyn FnMut(&str)>,
) -> (String, Vec<ToolCallMsg>, FinishReason) {
    let mut text = String::new();
    let mut slots: Vec<ToolCallMsg> = vec![];
    let mut finish = FinishReason::Stop;
    for ev in stream {
        if let Some(c) = cancel.as_mut() {
            while let Ok(msg) = c.rx.try_recv() {
                match msg {
                    BgHostMsg::Input { text: t } => c.pending_inputs.push(t),
                    BgHostMsg::Cancel { .. } => c.flag.store(true, Ordering::Relaxed),
                }
            }
            if c.flag.load(Ordering::Relaxed) {
                break;
            }
        }
        match ev {
            Ok(StreamEvent::TextDelta { text: t }) => text.push_str(&t),
            // 思考增量不并入产物正文（2026-11-11），收集后随 assistant 轮回传；
            // 逐段外发直播（2026-12-12）
            Ok(StreamEvent::ReasoningDelta { text: t }) => {
                thinking.push_str(&t);
                if let Some(f) = live.as_mut() {
                    f(&t);
                }
            }
            // 流内心跳：无内容
            Ok(StreamEvent::KeepAlive) => {}
            // 槽位收集（2026-12-07 与主循环同款）：Begin / Delta 都按序号落槽。
            // 此前是「Begin 按到达顺序 push + Delta 按序号取」——不同调用的 Begin
            // 不按序号先后到达时（流解析器对「工具名晚到」的调用会推迟 Begin）
            // 参数写错条目
            Ok(StreamEvent::ToolCallBegin { index, id, name }) => {
                crate::loop_runner::ensure_tc_slot(&mut slots, index);
                // 只补 id 与工具名：参数片段先于 Begin 到达时槽里已经有东西，留着
                let slot = &mut slots[index];
                slot.id = id;
                slot.name = name;
            }
            Ok(StreamEvent::ToolCallDelta { index, args_delta }) => {
                crate::loop_runner::ensure_tc_slot(&mut slots, index);
                slots[index].arguments.push_str(&args_delta);
            }
            Ok(StreamEvent::Done { finish: f, .. }) => finish = f,
            // 流中途出错（断流/流中错误帧/本地取消）：把原因带出去——此前静默
            // break，半截文本被当成「正常完成」的结果
            Err(e) => {
                *failure = Some(e);
                break;
            }
        }
    }
    // 三项全空的纯占位槽丢弃（提前收口时解析器可能没补发 Begin）
    let calls: Vec<ToolCallMsg> = slots
        .into_iter()
        .filter(|tc| !tc.id.is_empty() || !tc.name.is_empty() || !tc.arguments.is_empty())
        .collect();
    (text, calls, finish)
}

/// 独立窗口组装（探查/专家子会话共用：任意 system + 任务指令，无主历史）。
/// 子代理无视觉通道（2026-11-26）：历史用户轮的附件只以清单行进文本
/// （图像数据不进子窗口——成本与窗口预算归主会话管）
pub(crate) fn messages_with(system: &str, history: &[Round], task: &str) -> Vec<ChatMessage> {
    let mut msgs = vec![
        ChatMessage {
            role: "system".into(),
            content: system.into(),
            tool_calls: vec![],
            tool_call_id: None,
            reasoning_content: None,
        },
        ChatMessage {
            role: "user".into(),
            content: task.into(),
            tool_calls: vec![],
            tool_call_id: None,
            reasoning_content: None,
        },
    ];
    for r in history {
        match r {
            Round::User {
                content,
                attachments,
            } => {
                let mut text = content.clone();
                for a in attachments {
                    text.push('\n');
                    text.push_str(&a.context_line());
                }
                msgs.push(ChatMessage {
                    role: "user".into(),
                    content: text.into(),
                    tool_calls: vec![],
                    tool_call_id: None,
                    reasoning_content: None,
                })
            }
            Round::Assistant {
                content,
                tool_calls,
                thinking,
            } => msgs.push(ChatMessage {
                role: "assistant".into(),
                content: content.as_str().into(),
                tool_calls: tool_calls
                    .iter()
                    .map(|t| ToolCallMsg {
                        id: t.id.clone(),
                        name: t.name.clone(),
                        arguments: crate::loop_runner::replay_arguments(&t.arguments),
                    })
                    .collect(),
                tool_call_id: None,
                reasoning_content: (!thinking.is_empty()).then(|| thinking.clone()),
            }),
            // 压缩摘要轮与主循环同形态（loop_runner::to_chat_messages）：子 agent
            // 自己的历史不走压缩，此臂只为穷尽匹配
            Round::Compaction { body, anchor } => msgs.push(ChatMessage {
                role: "user".into(),
                content: bbrt_context::compaction_message(body, anchor).into(),
                tool_calls: vec![],
                tool_call_id: None,
                reasoning_content: None,
            }),
            // 归属 id = 裸调用 id（与主循环同口径，见 loop_runner::to_chat_messages）
            Round::Tool {
                call_id,
                summary,
                ..
            } => msgs.push(ChatMessage {
                role: "tool".into(),
                content: clamp_summary(summary).into(),
                tool_calls: vec![],
                tool_call_id: Some(call_id.clone()),
                reasoning_content: None,
            }),
        }
    }
    msgs
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 类型登记表是工具描述的唯一来源：每个已登记类型都出现在描述里，
    /// id 不重复——新登记类型忘了进描述的情况在此被拦
    #[test]
    fn tool_description_lists_every_registered_kind() {
        let desc = spawn_subagents_description();
        for k in SUBAGENT_KINDS {
            assert!(
                desc.contains(&format!("- {}: ", k.kind)),
                "描述缺类型 {}",
                k.kind
            );
            assert!(desc.contains(k.summary), "描述缺类型 {} 的介绍", k.kind);
        }
        let mut ids: Vec<&str> = SUBAGENT_KINDS.iter().map(|k| k.kind).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), SUBAGENT_KINDS.len(), "类型 id 重复");
        assert_eq!(
            subagent_kind(KIND_EXPLORER).map(|k| k.kind),
            Some(KIND_EXPLORER)
        );
        assert_eq!(
            subagent_kind(KIND_GENERAL).map(|k| k.kind),
            Some(KIND_GENERAL)
        );
        assert!(subagent_kind("probe").is_none(), "旧名 probe 不再登记");
        assert!(subagent_kind("no-such-kind").is_none());
    }

    /// 上限口径：步数与主同源（loop_runner::MAX_STEPS）、回填主 agent 的报告
    /// 上限 1 万字符（2026-12-25）——改数字时此处跟着改，防止无声漂移
    #[test]
    fn limits_align_with_main_loop() {
        assert_eq!(SUBAGENT_MAX_STEPS, crate::loop_runner::MAX_STEPS);
        assert_eq!(SUBAGENT_REPORT_CHARS, 10_000);
    }

    /// 回填报告收缩（2026-12-25）：≤上限原样且不落盘；超限全文落盘
    /// <dir>/<tag>.md（文件名安全化）、存根带落盘路径与 read_file 分页指引、
    /// 预览是原文前缀、尾部只在文件里、存根总长仍 ≤上限
    #[test]
    fn spill_summary_keeps_full_text_in_file_and_stub_within_cap() {
        let dir = tempfile::tempdir().unwrap();
        let short = "结论：认证逻辑在 auth.rs。";
        assert_eq!(spill_summary(dir.path(), "r-1", short), short);
        assert!(!dir.path().join("r-1.md").exists(), "未超限不落盘");

        let tail = "结尾标记";
        let text = format!("{}{tail}", "字".repeat(SUBAGENT_REPORT_CHARS + 500));
        let total = text.chars().count();
        let stub = spill_summary(dir.path(), "r-1/..:x", &text);
        let file = dir.path().join("r-1_.._x.md");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text, "落盘须是全文");
        assert!(stub.contains(&file.display().to_string()), "存根带落盘路径: {stub}");
        assert!(stub.contains("read_file") && stub.contains("offset/limit"), "{stub}");
        assert!(stub.chars().count() <= SUBAGENT_REPORT_CHARS, "存根 {} 字", stub.chars().count());
        let marker = "— 头部预览:\n";
        let head_start = stub.find(marker).unwrap() + marker.len();
        let head_end = stub.rfind("\n…[已收缩").unwrap();
        let head = &stub[head_start..head_end];
        assert!(text.starts_with(head), "预览须是原文前缀");
        assert!(
            stub.contains(&format!("其余 {} 字见上述文件", total - head.chars().count())),
            "{stub}"
        );
        assert!(!stub.contains(tail), "尾部只在文件里");
    }

    /// 落盘失败（目录不可建）退化为仅头部预览：不 panic、存根仍 ≤上限、明说未能保留
    #[test]
    fn spill_summary_degrades_when_dir_unwritable() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, "x").unwrap();
        let text = "字".repeat(SUBAGENT_REPORT_CHARS + 100);
        let stub = spill_summary(&blocker, "r-2", &text);
        assert!(stub.contains("落盘失败") && stub.contains("未能保留"), "{stub}");
        assert!(stub.chars().count() <= SUBAGENT_REPORT_CHARS);
        let head: String = text.chars().take(1000).collect();
        assert!(stub.contains(&head), "头部预览仍在");
    }

    /// clamp_summary：超限截断且落在 char 边界（中文字符不被劈开）；尾注
    /// 带上限值与补派指引（主 agent 看到知道该针对具体文件补派）
    #[test]
    fn clamp_summary_respects_boundary() {
        let long = "中".repeat(9000); // ≈9000 tokens（CJK 1:1 估算）
        let out = clamp_summary(&long);
        assert!(out.contains(&format!("summary limit {PROBE_SUMMARY_TOKENS} tokens")));
        assert!(out.contains("re-dispatch"));
        assert!(estimate_tokens(&out) <= PROBE_SUMMARY_TOKENS + 64);
        let mixed = format!("{}{}", "abc".repeat(3000), long);
        let out2 = clamp_summary(&mixed);
        assert!(out2.contains("summary limit") || estimate_tokens(&mixed) <= PROBE_SUMMARY_TOKENS);
    }

    /// 流收集中断（2026-12-03 停止立即生效）：宿主 Cancel 经 drain 逐事件泵
    /// 通道置旗即断流——此前 Cancel 只在步界消费，模型流中途要点完本轮才响应；
    /// 泵出的 Input 攒 pending_inputs 不丢
    #[test]
    fn drain_breaks_promptly_on_cancel_and_pumps_inputs() {
        use std::sync::mpsc::{channel, Receiver};
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        // 假流：每 20ms 一个 KeepAlive，永不 Done
        struct SlowStream(std::time::Instant);
        impl Iterator for SlowStream {
            type Item = Result<StreamEvent, bbrt_aigw::AigwError>;
            fn next(&mut self) -> Option<Self::Item> {
                if self.0.elapsed() > Duration::from_secs(30) {
                    return Some(Ok(StreamEvent::Done {
                        finish: FinishReason::Stop,
                        usage: Default::default(),
                        model: None,
                    }));
                }
                std::thread::sleep(Duration::from_millis(20));
                Some(Ok(StreamEvent::KeepAlive))
            }
        }

        let cancelled = Arc::new(AtomicBool::new(false));
        let (tx, rx): (_, Receiver<BgHostMsg>) = channel();
        let mut pending: Vec<String> = vec![];
        let setter = {
            let cancelled = Arc::clone(&cancelled);
            let tx = tx.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(200));
                let _ = tx.send(BgHostMsg::Input {
                    text: "补充指令".into(),
                });
                let _ = tx.send(BgHostMsg::Cancel { graceful: true });
                std::thread::sleep(Duration::from_millis(50));
                cancelled.store(true, Ordering::Relaxed);
            })
        };
        let started = Instant::now();
        let mut failure = None;
        let (text, calls, _finish) = drain(
            Box::new(SlowStream(Instant::now())),
            Some(DrainCancel {
                flag: &cancelled,
                rx: &rx,
                pending_inputs: &mut pending,
            }),
            &mut String::new(),
            &mut failure,
            None,
        );
        // 取消导致的提前收口不算失败
        assert!(failure.is_none(), "取消不应记为失败：{failure:?}");
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(10),
            "取消后应立即断流，实际 {elapsed:?}"
        );
        assert_eq!(
            pending,
            vec!["补充指令".to_string()],
            "泵出的补充指令应攒下"
        );
        assert!(text.is_empty() && calls.is_empty());
        setter.join().unwrap();
    }

    /// 槽位按序号：第二个调用的 Begin 先到、第一个调用的参数片段先于它的 Begin
    /// 到达——参数不写错条目、不丢
    #[test]
    fn drain_slots_by_index() {
        let events = vec![
            Ok(StreamEvent::ToolCallBegin {
                index: 1,
                id: "c2".into(),
                name: "grep".into(),
            }),
            Ok(StreamEvent::ToolCallDelta {
                index: 0,
                args_delta: "{\"q\"".into(),
            }),
            Ok(StreamEvent::ToolCallDelta {
                index: 1,
                args_delta: "{}".into(),
            }),
            Ok(StreamEvent::ToolCallBegin {
                index: 0,
                id: "c1".into(),
                name: "read".into(),
            }),
            Ok(StreamEvent::ToolCallDelta {
                index: 0,
                args_delta: ":1}".into(),
            }),
            Ok(StreamEvent::Done {
                finish: FinishReason::ToolCalls,
                usage: Default::default(),
                model: None,
            }),
        ];
        let mut failure = None;
        let (text, calls, finish) = drain(
            Box::new(events.into_iter()),
            None,
            &mut String::new(),
            &mut failure,
            None,
        );
        assert!(failure.is_none(), "{failure:?}");
        assert!(text.is_empty());
        assert_eq!(finish, FinishReason::ToolCalls);
        assert_eq!(
            calls,
            vec![
                ToolCallMsg {
                    id: "c1".into(),
                    name: "read".into(),
                    arguments: "{\"q\":1}".into(),
                },
                ToolCallMsg {
                    id: "c2".into(),
                    name: "grep".into(),
                    arguments: "{}".into(),
                },
            ]
        );
    }
}
