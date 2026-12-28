//! 子 agent 派发集成（08 §4.5 / D11 §7；2026-11-26 起入口=spawn_subagents 通用
//! 工具，类型登记表里目前只有探查）：
//! 主模型首轮以工具调用发起派发 → 并行 mini-loop（真模型剧本+真工具执行）→
//! join 摘要作为工具结果回填主上下文；不派发路径零行为。
//!
//! 2026-11-26 之前探查由「主请求前的一次隐藏模型调用」判定触发（假 planner
//! 注入）；现改由主 Agent 自己判断、显式调用——判定与派发对用户全程可见。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bbrt_aigw::{
    AigwError, ChatClient, ChatMessage, ChatRequest, FinishReason, StreamEvent, ToolSpec, Usage,
};
use bbrt_context::BudgetConfig;
use bbrt_sec::gate::PermissionMode;
use bbrt_session::events::{SessionEvent, SessionSink};
use bbrt_session::executor::{CheckOutcome, ToolExecutor, ToolInvocation, ToolOutcome};
use bbrt_session::loop_runner::{EventLog, LoopDeps, SessionRunner};
use bbrt_session::SkillIndex;

type Round = Vec<Result<StreamEvent, AigwError>>;

struct CollectSink(Mutex<Vec<SessionEvent>>);
impl SessionSink for CollectSink {
    fn emit(&self, evt: SessionEvent) {
        self.0.lock().unwrap().push(evt);
    }
}

#[derive(Clone, Default)]
struct SharedLog(Arc<Mutex<Vec<(String, String, String)>>>);
impl EventLog for SharedLog {
    fn append(&self, session_id: &str, type_: &str, payload: &str) {
        self.0
            .lock()
            .unwrap()
            .push((session_id.into(), type_.into(), payload.into()));
    }
}

// ---------------------------------------------------------------------------
// 假件
// ---------------------------------------------------------------------------

struct AllowTools(Mutex<Vec<String>>);
impl ToolExecutor for AllowTools {
    fn check(&self, _m: PermissionMode, _c: &ToolInvocation) -> CheckOutcome {
        CheckOutcome::Allow {
            source: "matrix".into(),
        }
    }
    /// 只读声明（与真实注册表口径一致）：grep_files 只读，write_file/
    /// memory_save/ask_user/spawn_subagents 不是
    fn tool_read_only(&self, name: &str) -> bool {
        name == "grep_files"
    }
    fn execute(&self, _m: PermissionMode, c: &ToolInvocation) -> ToolOutcome {
        self.0.lock().unwrap().push(c.name.clone());
        ToolOutcome::Ok {
            summary: "命中 3 处".into(),
            truncated: false,
            exit_code: Some(0),
            duration_ms: 1,
        }
    }
    fn record_grant(
        &self,
        _m: PermissionMode,
        _c: &ToolInvocation,
        _s: bbrt_sec::memory::GrantScope,
    ) -> Result<(), String> {
        Ok(())
    }
    fn tool_specs(&self) -> Vec<ToolSpec> {
        // 与真实注册表同形：派发入口在主 Agent 工具面里；另放一个写工具、
        // 一个记忆写入与 ask_user——供子 agent 工具面按类型筛选的断言用
        vec![
            ToolSpec {
                name: "grep_files".into(),
                description: "检索".into(),
                input_schema: serde_json::json!({"type":"object"}),
            },
            ToolSpec {
                name: "write_file".into(),
                description: "写文件".into(),
                input_schema: serde_json::json!({"type":"object"}),
            },
            ToolSpec {
                name: "memory_save".into(),
                description: "记忆写入".into(),
                input_schema: serde_json::json!({"type":"object"}),
            },
            ToolSpec {
                name: "ask_user".into(),
                description: "问用户".into(),
                input_schema: serde_json::json!({"type":"object"}),
            },
            ToolSpec {
                name: "spawn_subagents".into(),
                description: "派发子 agent".into(),
                input_schema: serde_json::json!({"type":"object"}),
            },
        ]
    }
}

fn fresh_tools() -> Arc<AllowTools> {
    Arc::new(AllowTools(Mutex::new(vec![])))
}

fn deps_for(
    model: Arc<dyn ChatClient>,
    tools: Arc<AllowTools>,
    sink: Arc<CollectSink>,
    log: SharedLog,
) -> LoopDeps {
    LoopDeps {
        model,
        tools,
        memory: None,
        wal: Arc::new(log),
        sink,
        skills: Arc::new(Mutex::new(SkillIndex::default())),
        budget: BudgetConfig::default(),
        hooks: bbrt_session::hooks::HookSys::offline(),
    }
}

fn new_runner(session_id: &str) -> SessionRunner {
    SessionRunner::new(session_id.into(), "/ws".into(), PermissionMode::Ask, None)
}

fn states_of(evs: &[SessionEvent]) -> Vec<(String, String)> {
    evs.iter()
        .filter_map(|e| match e {
            SessionEvent::StateChanged { state, reason, .. } => {
                Some((state.clone(), reason.clone()))
            }
            _ => None,
        })
        .collect()
}

fn tool_result_of(evs: &[SessionEvent]) -> (bool, Option<u32>, String) {
    match evs
        .iter()
        .find(|e| matches!(e, SessionEvent::ToolResult { .. }))
    {
        Some(SessionEvent::ToolResult {
            ok,
            summary,
            blocked_code,
            ..
        }) => (*ok, *blocked_code, summary.clone()),
        _ => panic!("应有工具结果事件: {evs:?}"),
    }
}

// ---------------------------------------------------------------------------
// 剧本
// ---------------------------------------------------------------------------

fn small_usage() -> Usage {
    Usage {
        prompt_tokens: 6,
        completion_tokens: 2,
        cached_tokens: None,
    }
}

/// 主模型一轮：发起探查派发（args=spawn_subagents 的参数）
fn spawn_call_with(args: &str) -> Round {
    vec![
        Ok(StreamEvent::ToolCallBegin {
            index: 0,
            id: "sp-1".into(),
            name: "spawn_subagents".into(),
        }),
        Ok(StreamEvent::ToolCallDelta {
            index: 0,
            args_delta: args.into(),
        }),
        Ok(StreamEvent::Done {
            finish: FinishReason::ToolCalls,
            usage: small_usage(),
            model: None,
        }),
    ]
}

const TWO_TASKS_ARGS: &str = r#"{"tasks":[{"kind":"explorer","task":"查认证模块结构"},{"kind":"explorer","task":"查配置加载链路"}]}"#;

/// 主模型一轮：纯文本收尾
fn text_round(text: &str) -> Round {
    vec![
        Ok(StreamEvent::TextDelta { text: text.into() }),
        Ok(StreamEvent::Done {
            finish: FinishReason::Stop,
            usage: small_usage(),
            model: None,
        }),
    ]
}

/// 主请求剧本（各假件共用）：尚未见到工具结果→发起派发；见到→文本收尾
fn main_round(req: &ChatRequest, text: &str) -> Round {
    let has_tool_result = req.messages.iter().any(|m| m.role == "tool");
    if has_tool_result {
        text_round(text)
    } else {
        spawn_call_with(TWO_TASKS_ARGS)
    }
}

/// 请求角色判定：子 agent 的 user=任务指令（含任务关键词）；主请求的
/// user=用户原话
fn is_probe_req(req: &ChatRequest) -> bool {
    let m1 = req
        .messages
        .get(1)
        .map(|m| m.content.text().to_string())
        .unwrap_or_default();
    m1.contains("查认证模块") || m1.contains("查配置加载") || m1.contains("实现登录页")
}

fn texts_of(messages: &[ChatMessage]) -> Vec<String> {
    messages
        .iter()
        .map(|m| m.content.text().to_string())
        .collect()
}

// ---------------------------------------------------------------------------
// 全链路
// ---------------------------------------------------------------------------

/// 主+探查合一的模型：探查按请求上下文出剧本（首轮 system+user → 工具轮；见
/// 工具结果后 → 文本收尾）——与线程交错无关，每子任务独立收敛；记录收到的
/// system/user（验证独立上下文：无主历史、含任务指令）
struct ProbeModel {
    calls: AtomicUsize,
    /// 探查请求的 (system, user)
    seen: Mutex<Vec<(String, String)>>,
    /// 每个请求的 (是否探查, 工具清单)——验证子 agent 工具面剔除 spawn_subagents
    tools_seen: Mutex<Vec<(bool, Vec<String>)>>,
    /// 主请求各轮的消息文本——验证探查结论进了主上下文
    main_seen: Mutex<Vec<Vec<String>>>,
}
impl ChatClient for ProbeModel {
    fn chat(
        &self,
        req: &ChatRequest,
    ) -> Result<Box<dyn Iterator<Item = Result<StreamEvent, AigwError>> + Send>, AigwError> {
        let is_probe = is_probe_req(req);
        self.tools_seen
            .lock()
            .unwrap()
            .push((is_probe, req.tools.iter().map(|t| t.name.clone()).collect()));
        if !is_probe {
            self.main_seen.lock().unwrap().push(texts_of(&req.messages));
            return Ok(Box::new(self.pick_main_round(req).into_iter()));
        }
        let m0 = req
            .messages
            .first()
            .map(|m| m.content.text().to_string())
            .unwrap_or_default();
        let m1 = req
            .messages
            .get(1)
            .map(|m| m.content.text().to_string())
            .unwrap_or_default();
        self.seen.lock().unwrap().push((m0, m1));
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        let round: Round = if req.messages.len() <= 2 {
            vec![
                Ok(StreamEvent::ToolCallBegin {
                    index: 0,
                    id: format!("pc-{n}"),
                    name: "grep_files".into(),
                }),
                Ok(StreamEvent::ToolCallDelta {
                    index: 0,
                    args_delta: "{\"pattern\":\"auth\"}".into(),
                }),
                Ok(StreamEvent::Done {
                    finish: FinishReason::ToolCalls,
                    usage: small_usage(),
                    model: None,
                }),
            ]
        } else {
            text_round(&format!("探查结论#{n}：认证逻辑在 auth.rs。"))
        };
        Ok(Box::new(round.into_iter()))
    }
}

/// 全链路：主模型调 spawn_subagents → fanout 状态迁移 → 2×spawn（独立上下文）→
/// 工具真实执行 → join 事件 + 摘要作为工具结果回填主 history。
#[test]
fn spawn_subagents_runs_two_probes_and_returns_digest() {
    let sink = Arc::new(CollectSink(Mutex::new(vec![])));
    let log = SharedLog::default();
    let tools = fresh_tools();
    let probe_model = Arc::new(ProbeModel {
        calls: AtomicUsize::new(0),
        seen: Mutex::new(vec![]),
        tools_seen: Mutex::new(vec![]),
        main_seen: Mutex::new(vec![]),
    });
    let deps = deps_for(
        probe_model.clone(),
        tools.clone(),
        sink.clone(),
        log.clone(),
    );

    let mut runner = new_runner("s-fan");
    runner.run_turn("梳理这个项目的认证与配置", &deps, None);

    // 工具经完整管线执行（每子任务 1 次 grep_files）
    let executed = tools.0.lock().unwrap().clone();
    assert_eq!(
        executed.len(),
        2,
        "两个子任务各执行一次只读工具: {executed:?}"
    );

    // 独立上下文：system=与主同构（含主 prompt + [技能]/[项目]/[记忆] 段）、
    // user=任务指令、无主历史（D16 决策①：通用子 agent＝主的分身）
    let seen = probe_model.seen.lock().unwrap().clone();
    assert!(seen.len() >= 4, "2 子任务 × ≥2 轮");
    assert!(seen
        .iter()
        .all(|(s, _)| s.contains("local agent of BaobaoChat")));
    assert!(seen
        .iter()
        .all(|(s, _)| s.contains("[Project]") && s.contains("/ws")));
    assert!(seen.iter().any(|(_, u)| u.contains("认证模块")));
    assert!(seen.iter().any(|(_, u)| u.contains("配置加载")));

    // 事件序列：fanout 状态 → spawn×2 → done×2 → join → 回 running
    let evs = sink.0.lock().unwrap().clone();
    let states = states_of(&evs);
    assert!(
        states
            .iter()
            .any(|(s, r)| s == "subagent_fanout" && r == "subagent.fanout"),
        "应进入 fanout 态: {states:?}"
    );
    assert!(states
        .iter()
        .any(|(s, r)| s == "running" && r == "subagent.join"));
    let spawns = evs
        .iter()
        .filter(|e| matches!(e, SessionEvent::SubagentSpawned { .. }))
        .count();
    assert_eq!(spawns, 2);
    let joined: Vec<&SessionEvent> = evs
        .iter()
        .filter(|e| matches!(e, SessionEvent::SubagentJoined { .. }))
        .collect();
    assert_eq!(joined.len(), 1);
    if let Some(SessionEvent::SubagentJoined { results, .. }) = joined.first() {
        assert_eq!(results.len(), 2);
        assert!(results.iter().all(|r| r.ok));
        assert!(results.iter().any(|r| r.summary.contains("auth.rs")));
    }

    // 派发以一次工具调用发起、结论作为工具结果回给模型（用户在工具卡上可见）
    let tool_calls: Vec<String> = evs
        .iter()
        .filter_map(|e| match e {
            SessionEvent::ToolCall { tool, .. } => Some(tool.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(tool_calls, vec!["spawn_subagents".to_string()]);
    let (ok, blocked_code, summary) = tool_result_of(&evs);
    assert!(ok);
    assert!(blocked_code.is_none());
    assert!(
        summary.contains("并行子任务结果") && summary.contains("auth.rs"),
        "{summary}"
    );

    // WAL：fanout（带发起调用的 call_id）/spawn/join 均落账（崩溃恢复时间线）
    let wal = log.0.lock().unwrap();
    for ty in [
        "subagent.fanout",
        "subagent.spawn",
        "subagent.event",
        "subagent.join",
    ] {
        assert!(wal.iter().any(|(_, t, _)| t == ty), "WAL 缺 {ty}");
    }
    assert!(wal.iter().any(|(_, t, p)| t == "subagent.fanout"
        && p.contains("sp-1")
        && p.contains("\"explorer\"")));
    // spawn 行=完整任务原文且合法 JSON（run.history 回放的 User 种子；右栏过程流
    // 顶部用户条目据此显示主 agent 发的整段提示词，不再是 60 字摘要）
    for (_, _, p) in wal.iter().filter(|(_, t, _)| t == "subagent.spawn") {
        let v: serde_json::Value =
            serde_json::from_str(p).unwrap_or_else(|e| panic!("spawn 行坏 JSON: {e}: {p}"));
        let task = v["task"].as_str().unwrap_or_default();
        assert!(
            task == "查认证模块结构" || task == "查配置加载链路",
            "spawn 行应带完整任务原文: {task}"
        );
    }
    drop(wal);

    // 主模型第二轮看得到探查结论（工具结果进了主上下文）：两轮=发起派发+见结果收尾
    let main_seen = probe_model.main_seen.lock().unwrap().clone();
    assert_eq!(main_seen.len(), 2, "主请求两轮: {main_seen:?}");
    assert!(
        main_seen[1].iter().any(|m| m.contains("auth.rs")),
        "探查结论应进主上下文: {:?}",
        main_seen[1]
    );

    // 工具面：主请求含 spawn_subagents；探查子 agent 不含（防嵌套派发）
    let tools_seen = probe_model.tools_seen.lock().unwrap().clone();
    assert!(tools_seen
        .iter()
        .filter(|(p, _)| !p)
        .all(|(_, names)| names.iter().any(|n| n == "spawn_subagents")));
    assert!(tools_seen
        .iter()
        .filter(|(p, _)| *p)
        .all(|(_, names)| !names.iter().any(|n| n == "spawn_subagents")));
    // explorer 工具面=只读：grep_files 在；write_file（写）/memory_save（记忆
    // 写入）/ask_user（无用户对话面）不在；主控制面不在
    for (_, names) in tools_seen.iter().filter(|(p, _)| *p) {
        assert!(
            names.iter().any(|n| n == "grep_files"),
            "explorer 应有只读工具"
        );
        for banned in ["write_file", "memory_save", "ask_user", "todo"] {
            assert!(
                !names.iter().any(|n| n == banned),
                "explorer 工具面不该有 {banned}: {names:?}"
            );
        }
    }
    // explorer system 带只读约束段、不带通用执行段
    assert!(seen.iter().all(|(s, _)| s.contains("[Read-only subagent]")
        && !s.contains("[Subagent] You are the main agent's counterpart")));

    // 主 system 带派发策略段（[Delegation] 只在派发入口在工具面时追加）；
    // 子 agent system 是 base，不含
    let main_seen = probe_model.main_seen.lock().unwrap();
    assert!(main_seen.iter().all(|rounds| rounds
        .first()
        .map(|s| s.contains("[Delegation]"))
        .unwrap_or(false)));
    assert!(seen.iter().all(|(s, _)| !s.contains("[Delegation]")));
}

/// 工具面按类型分（2026-12-22）：general_purpose 是主的分身——写工具在面、
/// 主控制面与记忆写入仍剔除；system 带通用执行段
#[test]
fn general_purpose_keeps_write_tools_but_not_memory_or_control_plane() {
    let sink = Arc::new(CollectSink(Mutex::new(vec![])));
    let log = SharedLog::default();
    let tools = fresh_tools();
    let model = Arc::new(ProbeModel {
        calls: AtomicUsize::new(0),
        seen: Mutex::new(vec![]),
        tools_seen: Mutex::new(vec![]),
        main_seen: Mutex::new(vec![]),
    });
    let deps = deps_for(model.clone(), tools.clone(), sink, log);

    let mut runner = new_runner("s-general");
    runner.run_turn("把登录页实现一下", &deps, None);

    let tools_seen = model.tools_seen.lock().unwrap().clone();
    let sub_rounds: Vec<_> = tools_seen.iter().filter(|(p, _)| *p).collect();
    assert!(!sub_rounds.is_empty(), "应派出了子 agent: {tools_seen:?}");
    for (_, names) in sub_rounds {
        assert!(
            names.iter().any(|n| n == "write_file"),
            "general 应有写工具: {names:?}"
        );
        assert!(names.iter().any(|n| n == "grep_files"));
        for banned in ["memory_save", "ask_user", "spawn_subagents", "todo"] {
            assert!(
                !names.iter().any(|n| n == banned),
                "general 工具面不该有 {banned}: {names:?}"
            );
        }
    }
    let seen = model.seen.lock().unwrap().clone();
    assert!(seen.iter().all(|(s, _)| s
        .contains("[Subagent] You are the main agent's counterpart")
        && !s.contains("[Read-only subagent]")));
}

/// 主模型一轮：派一个 general_purpose 任务
fn spawn_general_round() -> Round {
    spawn_call_with(
        r#"{"tasks":[{"kind":"general_purpose","task":"实现登录页：src/login.tsx，表单+提交，跑 npm test 验证"}]}"#,
    )
}

/// 主模型行为按用户原话分：登录页任务派 general，其它走默认两任务 explorer
impl ProbeModel {
    fn pick_main_round(&self, req: &ChatRequest) -> Round {
        let user_text = req
            .messages
            .iter()
            .find(|m| m.role == "user")
            .map(|m| m.content.text().to_string())
            .unwrap_or_default();
        if user_text.contains("登录页") {
            let has_tool_result = req.messages.iter().any(|m| m.role == "tool");
            if has_tool_result {
                text_round("登录页已完成。")
            } else {
                spawn_general_round()
            }
        } else {
            main_round(req, "探查汇总收到，开始处理。")
        }
    }
}

/// 主模型不调派发工具：一条消息只有一次模型请求（主请求之前没有任何隐藏的
/// 前置模型调用——2026-11-26 之前每条消息先跑一次判定，首字平白多等一次
/// 完整往返），零子 Agent 事件。
#[test]
fn no_spawn_call_means_single_model_request() {
    struct CountingModel(AtomicUsize);
    impl ChatClient for CountingModel {
        fn chat(
            &self,
            _req: &ChatRequest,
        ) -> Result<Box<dyn Iterator<Item = Result<StreamEvent, AigwError>> + Send>, AigwError>
        {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(text_round("普通单任务，直接处理。").into_iter()))
        }
    }
    let model = Arc::new(CountingModel(AtomicUsize::new(0)));
    let sink = Arc::new(CollectSink(Mutex::new(vec![])));
    let log = SharedLog::default();
    let deps = deps_for(model.clone(), fresh_tools(), sink.clone(), log.clone());
    let mut runner = new_runner("s-plain");
    runner.run_turn("普通单任务", &deps, None);

    assert_eq!(
        model.0.load(Ordering::SeqCst),
        1,
        "一条消息只应有一次模型请求"
    );
    let evs = sink.0.lock().unwrap().clone();
    assert!(
        !evs.iter()
            .any(|e| matches!(e, SessionEvent::SubagentSpawned { .. })),
        "不应有子 Agent 事件"
    );
    assert!(
        states_of(&evs).iter().all(|(s, _)| s != "subagent_fanout"),
        "不应进入 fanout 态"
    );
    assert!(!log
        .0
        .lock()
        .unwrap()
        .iter()
        .any(|(_, t, _)| t == "subagent.fanout"));
}

// ---------------------------------------------------------------------------
// 超窗转后台（D16 决策④/P1-6）
// ---------------------------------------------------------------------------

/// 慢子任务模型：探查任务每轮 sleep 500ms（两子任务 ≈1s > 窗 150ms）；
/// 主请求按通用剧本
struct SlowProbeModel;
impl ChatClient for SlowProbeModel {
    fn chat(
        &self,
        req: &ChatRequest,
    ) -> Result<Box<dyn Iterator<Item = Result<StreamEvent, AigwError>> + Send>, AigwError> {
        let round: Round = if is_probe_req(req) {
            std::thread::sleep(Duration::from_millis(500));
            text_round("慢探查结论")
        } else {
            main_round(req, "收到，继续处理。")
        };
        Ok(Box::new(round.into_iter()))
    }
}

/// 等待窗 150ms：探查需 ~500ms → 超窗转后台。turn 不被阻塞（<窗+松弛返回）、
/// 工具结果告知仍在跑的 run id、后台收口 SubagentJoined 事件 + hub park
/// （下一轮注入回填）。
#[test]
fn spawn_subagents_window_timeout_goes_background() {
    let sink = Arc::new(CollectSink(Mutex::new(vec![])));
    let log = SharedLog::default();
    let deps = deps_for(
        Arc::new(SlowProbeModel),
        fresh_tools(),
        sink.clone(),
        log.clone(),
    );
    let hub = Arc::new(bbrt_session::bg_hub::BgHub::new());
    let mut runner = new_runner("s-bg-fan");
    runner.subagent_wait_window = Duration::from_millis(150);
    runner.bg_hub = Some(hub.clone());

    let t0 = Instant::now();
    let report = runner.run_turn("梳理这个项目的认证与配置", &deps, None);
    let turn_elapsed = t0.elapsed();
    assert_eq!(report.steps, 2, "发起派发 + 见结果收尾");
    assert!(
        turn_elapsed < Duration::from_millis(450),
        "turn 应超窗即返回不阻塞：{turn_elapsed:?}"
    );

    // 工具结果=转后台说明 + 仍在跑的 run id（主 Agent 可经 task.wait 主动等）
    let evs = sink.0.lock().unwrap().clone();
    let spawned_ids: Vec<String> = evs
        .iter()
        .filter_map(|e| match e {
            SessionEvent::SubagentSpawned { sub_id, .. } => Some(sub_id.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(spawned_ids.len(), 2);
    let (ok, blocked_code, summary) = tool_result_of(&evs);
    assert!(ok);
    assert!(blocked_code.is_none());
    assert!(summary.contains("子任务转后台"), "{summary}");
    assert!(
        spawned_ids.iter().all(|id| summary.contains(id)),
        "转后台结果应列出仍在跑的 run id：{summary}"
    );
    assert!(states_of(&evs)
        .iter()
        .any(|(s, r)| s == "running" && r == "subagent.backgrounded"));

    // 后台收口：SubagentJoined 事件 + hub park（≤5s）
    let mut joined = false;
    for _ in 0..500 {
        if sink
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, SessionEvent::SubagentJoined { .. }))
        {
            joined = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(joined, "后台收口应发出 subagent.join 事件");
    let joins = hub.drain_joins("s-bg-fan");
    assert_eq!(joins.len(), 1, "超窗产物应 park 一条");
    assert_eq!(joins[0].name, "subagent.join");
    assert!(joins[0].summary.contains("慢探查结论"));

    // 注入回填（manager 级 drain→inject 同款调用面）
    runner.inject_bg_join("fanout-2", &joins[0].name, &joins[0].summary);
}

const BG_TWO_TASKS_ARGS: &str = r#"{"background":true,"tasks":[{"kind":"explorer","task":"查认证模块结构"},{"kind":"explorer","task":"查配置加载链路"}]}"#;

/// background 派发主模型：首轮 background 派发；拿到派发结果后先做一件自己的
/// 工具调用（grep_files）；见到自己的结果再文本收尾
struct BackgroundMainModel;
impl ChatClient for BackgroundMainModel {
    fn chat(
        &self,
        req: &ChatRequest,
    ) -> Result<Box<dyn Iterator<Item = Result<StreamEvent, AigwError>> + Send>, AigwError> {
        if is_probe_req(req) {
            std::thread::sleep(Duration::from_millis(500));
            return Ok(Box::new(text_round("慢探查结论").into_iter()));
        }
        let has_tool_result = req.messages.iter().any(|m| m.role == "tool");
        let own_done = req
            .messages
            .iter()
            .any(|m| m.role == "tool" && m.content.text().contains("命中 3 处"));
        let round: Round = if own_done {
            text_round("收到，继续处理。")
        } else if has_tool_result {
            vec![
                Ok(StreamEvent::ToolCallBegin {
                    index: 0,
                    id: "own-1".into(),
                    name: "grep_files".into(),
                }),
                Ok(StreamEvent::ToolCallDelta {
                    index: 0,
                    args_delta: "{}".into(),
                }),
                Ok(StreamEvent::Done {
                    finish: FinishReason::ToolCalls,
                    usage: small_usage(),
                    model: None,
                }),
            ]
        } else {
            spawn_call_with(BG_TWO_TASKS_ARGS)
        };
        Ok(Box::new(round.into_iter()))
    }
}

/// background:true：不等子任务、立即返回 run id 列表——主 Agent 同一回合继续做
/// 自己的工具调用（不阻塞），收口后照旧 park join（下一轮注入兑底）。
#[test]
fn spawn_subagents_background_returns_immediately() {
    let sink = Arc::new(CollectSink(Mutex::new(vec![])));
    let log = SharedLog::default();
    let deps = deps_for(
        Arc::new(BackgroundMainModel),
        fresh_tools(),
        sink.clone(),
        log.clone(),
    );
    let hub = Arc::new(bbrt_session::bg_hub::BgHub::new());
    let mut runner = new_runner("s-bg-spawn");
    // 等待窗 10s：若未走后台立即返回路径，turn 会被探查的 500ms 拖住
    runner.subagent_wait_window = Duration::from_secs(10);
    runner.bg_hub = Some(hub.clone());

    let t0 = Instant::now();
    let report = runner.run_turn("梳理这个项目的认证与配置", &deps, None);
    let turn_elapsed = t0.elapsed();
    assert_eq!(report.steps, 3, "后台派发 + 自己的工具调用 + 文本收尾");
    assert!(
        turn_elapsed < Duration::from_millis(450),
        "background 派发不得等子任务：{turn_elapsed:?}"
    );

    let evs = sink.0.lock().unwrap().clone();
    let spawned_ids: Vec<String> = evs
        .iter()
        .filter_map(|e| match e {
            SessionEvent::SubagentSpawned { sub_id, .. } => Some(sub_id.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(spawned_ids.len(), 2);
    let (ok, blocked_code, summary) = tool_result_of(&evs);
    assert!(ok);
    assert!(blocked_code.is_none());
    assert!(summary.contains("子任务后台运行中"), "{summary}");
    assert!(
        spawned_ids.iter().all(|id| summary.contains(id)),
        "后台派发结果应列出 run id：{summary}"
    );
    assert!(states_of(&evs)
        .iter()
        .any(|(s, r)| s == "running" && r == "subagent.backgrounded"));
    let wal = log.0.lock().unwrap().clone();
    assert!(wal
        .iter()
        .any(|(_, t, p)| t == "subagent.backgrounded" && p.contains("\"background\":true")));

    // 后台收口：SubagentJoined 事件 + hub park（≤5s）
    let mut joined = false;
    for _ in 0..500 {
        if sink
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, SessionEvent::SubagentJoined { .. }))
        {
            joined = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(joined, "后台收口应发出 subagent.join 事件");
    let joins = hub.drain_joins("s-bg-spawn");
    assert_eq!(joins.len(), 1, "background 派发产物应 park 一条");
    assert_eq!(joins[0].name, "subagent.join");
    assert!(joins[0].summary.contains("慢探查结论"));
}

// ---------------------------------------------------------------------------
// 运行中补充机制（D16 决策⑧）
// ---------------------------------------------------------------------------

/// 可调子任务模型：未见补充指令→每轮 sleep 50ms+工具调用（保活）；
/// 见 "[主 Agent 补充指令]" → 按新方向收尾
struct AdjustableModel;
impl ChatClient for AdjustableModel {
    fn chat(
        &self,
        req: &ChatRequest,
    ) -> Result<Box<dyn Iterator<Item = Result<StreamEvent, AigwError>> + Send>, AigwError> {
        if !is_probe_req(req) {
            return Ok(Box::new(main_round(req, "收到，继续处理。").into_iter()));
        }
        let adjusted = req
            .messages
            .iter()
            .any(|m| m.content.text().contains("[主 Agent 补充指令]"));
        let round: Round = if adjusted {
            text_round("已按补充调整：聚焦配置链路。")
        } else {
            std::thread::sleep(Duration::from_millis(50));
            vec![
                Ok(StreamEvent::ToolCallBegin {
                    index: 0,
                    id: "adj-1".into(),
                    name: "grep_files".into(),
                }),
                Ok(StreamEvent::ToolCallDelta {
                    index: 0,
                    args_delta: "{}".into(),
                }),
                Ok(StreamEvent::Done {
                    finish: FinishReason::ToolCalls,
                    usage: small_usage(),
                    model: None,
                }),
            ]
        };
        Ok(Box::new(round.into_iter()))
    }
}

/// 运行中补充：探查转后台后经 hub 下发 Input → 注入 user 轮 → 下一模型轮
/// 按新方向收尾；WAL 留痕 subagent.input。
#[test]
fn spawned_probes_midrun_adjust_injected() {
    let sink = Arc::new(CollectSink(Mutex::new(vec![])));
    let log = SharedLog::default();
    let deps = deps_for(
        Arc::new(AdjustableModel),
        fresh_tools(),
        sink.clone(),
        log.clone(),
    );
    let hub = Arc::new(bbrt_session::bg_hub::BgHub::new());
    let mut runner = new_runner("s-adj");
    runner.subagent_wait_window = Duration::from_millis(250);
    runner.bg_hub = Some(hub.clone());
    runner.run_turn("梳理认证与配置", &deps, None);

    // 从 spawn 事件拿 run_id（探查注册于 spawn 前——路由即达）
    let mut run_id = String::new();
    for _ in 0..200 {
        let evs = sink.0.lock().unwrap().clone();
        if let Some(SessionEvent::SubagentSpawned { sub_id, .. }) = evs
            .iter()
            .find(|e| matches!(e, SessionEvent::SubagentSpawned { .. }))
        {
            run_id = sub_id.clone();
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!run_id.is_empty(), "应捕获 spawn 事件");

    // 运行中补充：经 hub 定向下发（主 Agent subagent.adjust 同通道）
    assert!(hub.route(
        &run_id,
        &bbrt_session::loop_runner::BgHostMsg::Input {
            text: "只聚焦配置加载链路，忽略认证".into(),
        }
    ));

    // 下一模型轮按新方向收尾
    let mut done = false;
    for _ in 0..600 {
        let evs = sink.0.lock().unwrap().clone();
        if evs.iter().any(|e| {
            matches!(e, SessionEvent::SubagentProbeEvt { phase, summary, .. }
                if phase == "done" && summary.as_deref().is_some_and(|s| s.contains("已按补充调整")))
        }) {
            done = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(done, "补充指令应注入并被执行");
    // WAL 留痕（subagent.input）
    let wal = log.0.lock().unwrap().clone();
    assert!(wal
        .iter()
        .any(|(_, t, p)| t == "subagent.input" && p.contains("配置加载链路")));
}

// ---------------------------------------------------------------------------
// 停止与参数校验
// ---------------------------------------------------------------------------

/// 卡住的子任务：探查每轮 sleep 5s；主请求按通用剧本
struct StuckProbeModel;
impl ChatClient for StuckProbeModel {
    fn chat(
        &self,
        req: &ChatRequest,
    ) -> Result<Box<dyn Iterator<Item = Result<StreamEvent, AigwError>> + Send>, AigwError> {
        let round: Round = if is_probe_req(req) {
            std::thread::sleep(Duration::from_secs(5));
            text_round("迟到结论")
        } else {
            main_round(req, "收到。")
        };
        Ok(Box::new(round.into_iter()))
    }
}

/// 等待中用户「停止」：子任务很慢（每轮 5s）、等待窗 10s——置中断旗后 turn
/// 应在一个等待片内返回，不干等子任务自己收尾；工具结果=被阻止。
#[test]
fn spawn_subagents_wait_returns_promptly_on_interrupt() {
    let sink = Arc::new(CollectSink(Mutex::new(vec![])));
    let log = SharedLog::default();
    let deps = deps_for(
        Arc::new(StuckProbeModel),
        fresh_tools(),
        sink.clone(),
        log.clone(),
    );
    let mut runner = new_runner("s-stop");
    runner.subagent_wait_window = Duration::from_secs(10);
    // 未装配中枢：子任务收不到取消、仍会睡满——turn 不得等它
    runner.bg_hub = None;
    let flag = Arc::clone(&runner.interrupted);
    std::thread::spawn(move || {
        // 探查首轮睡 5s：此刻必在等待窗内
        std::thread::sleep(Duration::from_millis(300));
        flag.store(true, Ordering::SeqCst);
    });

    let t0 = Instant::now();
    let report = runner.run_turn("梳理这个项目的认证与配置", &deps, None);
    let elapsed = t0.elapsed();
    assert!(report.interrupted, "应按中断收口");
    assert!(
        elapsed < Duration::from_millis(1500),
        "停止后应及时返回，不等子任务：{elapsed:?}"
    );
    let evs = sink.0.lock().unwrap().clone();
    let (ok, blocked_code, summary) = tool_result_of(&evs);
    assert!(!ok);
    assert_eq!(blocked_code, Some(8002));
    assert!(summary.contains("子任务被中断"), "{summary}");
    // 状态收口 idle（可继续追问）；探查期间进过的 fanout 态已迁回
    let states = states_of(&evs);
    assert_eq!(
        states.last(),
        Some(&("idle".to_string(), "user-interrupt".to_string())),
        "{states:?}"
    );
    // 未采纳任何结论：没有 join 事件
    assert!(!evs
        .iter()
        .any(|e| matches!(e, SessionEvent::SubagentJoined { .. })));
}

/// 并发护栏：一次调用任务数超过 PROBE_MAX_CONCURRENCY（2026-12-14 用户定 10）
/// 时只派前 N 条，其余不派（工具描述按同一常量写明上限）。
#[test]
fn spawn_subagents_caps_dispatch_at_max_concurrency() {
    use bbrt_session::subagent::PROBE_MAX_CONCURRENCY;
    let n = PROBE_MAX_CONCURRENCY + 2;
    let tasks: Vec<String> = (0..n)
        .map(|i| format!(r#"{{"kind":"explorer","task":"查认证模块结构-{i}"}}"#))
        .collect();
    struct OverCapModel(String);
    impl ChatClient for OverCapModel {
        fn chat(
            &self,
            req: &ChatRequest,
        ) -> Result<Box<dyn Iterator<Item = Result<StreamEvent, AigwError>> + Send>, AigwError>
        {
            let round: Round = if is_probe_req(req) {
                // 子 agent：一轮文本即收口
                text_round("探查结论：认证逻辑在 auth.rs。")
            } else if req.messages.iter().any(|m| m.role == "tool") {
                text_round("好的，我自己处理。")
            } else {
                spawn_call_with(&self.0)
            };
            Ok(Box::new(round.into_iter()))
        }
    }
    let args = format!(r#"{{"tasks":[{}]}}"#, tasks.join(","));
    let sink = Arc::new(CollectSink(Mutex::new(vec![])));
    let log = SharedLog::default();
    let deps = deps_for(
        Arc::new(OverCapModel(args)),
        fresh_tools(),
        sink.clone(),
        log.clone(),
    );
    let mut runner = new_runner("s-over-cap");
    runner.run_turn("看看这个项目", &deps, None);

    let evs = sink.0.lock().unwrap().clone();
    let spawns = evs
        .iter()
        .filter(|e| matches!(e, SessionEvent::SubagentSpawned { .. }))
        .count();
    assert_eq!(spawns, PROBE_MAX_CONCURRENCY, "超出上限的任务不应派发");
    let (ok, _, summary) = tool_result_of(&evs);
    assert!(ok, "{summary}");
    let joined = summary.lines().filter(|l| l.starts_with("- [")).count();
    assert_eq!(joined, PROBE_MAX_CONCURRENCY, "{summary}");
    let fanout = log
        .0
        .lock()
        .unwrap()
        .iter()
        .find(|(_, t, _)| t == "subagent.fanout")
        .map(|(_, _, p)| p.clone())
        .expect("应有 subagent.fanout 行");
    assert!(
        fanout.contains(&format!("\"count\":{PROBE_MAX_CONCURRENCY}")),
        "{fanout}"
    );
}

/// D57 v2 §3.3：进化场景每轮子 agent 预算——按项目倾向（manager.start 挂到 runner），
/// 与单次上限取小；跨多次 spawn 调用累计；预算耗尽后再派 → 8002 阻止（明说预算用完，
/// 不是「需要 1-N 条任务」误报）；非进化场景不设预算照旧。
#[test]
fn evolution_spawn_budget_accumulates_across_calls_and_blocks_when_spent() {
    use bbrt_session::loop_runner::Scene;
    // 模型：第一次派 3 条（预算 2 → 只派 2），拿到 tool 结果后第二次再派 2 条（预算已耗 → 阻止）
    struct BudgetModel;
    impl ChatClient for BudgetModel {
        fn chat(
            &self,
            req: &ChatRequest,
        ) -> Result<Box<dyn Iterator<Item = Result<StreamEvent, AigwError>> + Send>, AigwError>
        {
            let round: Round = if is_probe_req(req) {
                text_round("结论。")
            } else if req.messages.iter().any(|m| m.role == "tool") {
                let tool_results = req.messages.iter().filter(|m| m.role == "tool").count();
                if tool_results == 1 {
                    spawn_call_with(
                        r#"{"tasks":[{"kind":"explorer","task":"第三次派-1"},{"kind":"explorer","task":"第三次派-2"}]}"#,
                    )
                } else {
                    text_round("预算用完，整理落状态。")
                }
            } else {
                spawn_call_with(
                    r#"{"tasks":[{"kind":"explorer","task":"第一轮研究-1"},{"kind":"explorer","task":"第一轮研究-2"},{"kind":"explorer","task":"第一轮研究-3"}]}"#,
                )
            };
            Ok(Box::new(round.into_iter()))
        }
    }
    let sink = Arc::new(CollectSink(Mutex::new(vec![])));
    let log = SharedLog::default();
    let deps = deps_for(
        Arc::new(BudgetModel),
        fresh_tools(),
        sink.clone(),
        log.clone(),
    );
    let mut runner = new_runner("s-evo-budget");
    runner.scene = Scene::Evolution;
    runner.evolution_spawn_cap = Some(2);
    runner.run_turn("【项目进化·第 3 轮】", &deps, None);

    let evs = sink.0.lock().unwrap().clone();
    let spawns = evs
        .iter()
        .filter(|e| matches!(e, SessionEvent::SubagentSpawned { .. }))
        .count();
    assert_eq!(spawns, 2, "预算 2：第一次派 3 只派 2，第二次派被阻止");
    let blocked = evs
        .iter()
        .filter(|e| matches!(e, SessionEvent::ToolResult { .. }))
        .filter_map(|e| match e {
            SessionEvent::ToolResult {
                summary,
                blocked_code,
                ..
            } => Some((summary.clone(), *blocked_code)),
            _ => None,
        })
        .collect::<Vec<_>>();
    let spent = blocked
        .iter()
        .find(|(s, c)| *c == Some(8002) && s.contains("预算已用完"));
    assert!(
        spent.is_some(),
        "第二次 spawn 应被 8002 阻止并明说预算用完：{blocked:?}"
    );
    // 非进化场景：同一 runner 改回 Task 场景，预算不再生效（单次上限 10 内照派）
    let mut runner2 = new_runner("s-evo-budget-2");
    runner2.scene = Scene::Task;
    runner2.evolution_spawn_cap = Some(0);
    let sink2 = Arc::new(CollectSink(Mutex::new(vec![])));
    let deps2 = deps_for(
        Arc::new(BudgetModel),
        fresh_tools(),
        sink2.clone(),
        SharedLog::default(),
    );
    runner2.run_turn("普通任务", &deps2, None);
    let evs2 = sink2.0.lock().unwrap().clone();
    let spawns2 = evs2
        .iter()
        .filter(|e| matches!(e, SessionEvent::SubagentSpawned { .. }))
        .count();
    assert_eq!(spawns2, 3 + 2, "非进化场景预算不生效");
}

/// 参数校验（不静默丢弃，逐条明说，模型能纠正）：空任务表、未知类型、缺 kind、
/// task 空串、JSON 写坏（截断 / 尾部长出乱键——2026-12-14 glm-5.4 连坏两轮的实况）
/// → 工具被阻止（8002），不派发、不进 fanout 态。
#[test]
fn spawn_subagents_rejects_bad_tasks() {
    struct BadArgsModel(&'static str);
    impl ChatClient for BadArgsModel {
        fn chat(
            &self,
            req: &ChatRequest,
        ) -> Result<Box<dyn Iterator<Item = Result<StreamEvent, AigwError>> + Send>, AigwError>
        {
            let round = if req.messages.iter().any(|m| m.role == "tool") {
                text_round("好的，我自己处理。")
            } else {
                spawn_call_with(self.0)
            };
            Ok(Box::new(round.into_iter()))
        }
    }
    for (args, expect) in [
        (r#"{"tasks":[]}"#, "tasks"),
        (
            r#"{"tasks":[{"kind":"reviewer","task":"把整个项目再审一遍"}]}"#,
            "未知子 agent 类型",
        ),
        (r#"{"tasks":[{"task":"查认证模块结构"}]}"#, "kind"),
        (
            r#"{"tasks":[{"kind":"explorer","task":""}]}"#,
            "task（缺失或为空串）",
        ),
        // 截断：字符串没收口就结束
        (
            r#"{"tasks":[{"kind":"explorer","task":"查认证模块结构"}"#,
            "不是合法 JSON",
        ),
        // 尾部写坏：任务文本没收口，长出乱键（实况 `,"kind2_message\": null}, {"`）
        (
            r#"{"tasks":[{"kind":"explorer","task":"目标：实现 X"},"kind2_message\": null}, {"}"#,
            "不是合法 JSON",
        ),
    ] {
        let sink = Arc::new(CollectSink(Mutex::new(vec![])));
        let log = SharedLog::default();
        let deps = deps_for(
            Arc::new(BadArgsModel(args)),
            fresh_tools(),
            sink.clone(),
            log.clone(),
        );
        let mut runner = new_runner("s-bad-args");
        let report = runner.run_turn("看看这个项目", &deps, None);
        assert_eq!(report.steps, 2, "被阻止后模型见结果收尾：{args}");

        let evs = sink.0.lock().unwrap().clone();
        assert!(
            !evs.iter()
                .any(|e| matches!(e, SessionEvent::SubagentSpawned { .. })),
            "非法参数不应派发：{args}"
        );
        assert!(
            states_of(&evs).iter().all(|(s, _)| s != "subagent_fanout"),
            "非法参数不应进 fanout 态：{args}"
        );
        let (ok, blocked_code, summary) = tool_result_of(&evs);
        assert!(!ok, "{args}");
        assert_eq!(blocked_code, Some(8002), "{args}");
        assert!(summary.contains(expect), "{args} → {summary}");
        // 未知类型：把可用类型列出来，模型据此纠正
        if expect == "未知子 agent 类型" {
            assert!(
                summary.contains("explorer") && summary.contains("general_purpose"),
                "应列出可用类型：{summary}"
            );
        }
        assert!(
            !log.0
                .lock()
                .unwrap()
                .iter()
                .any(|(_, t, _)| t == "subagent.fanout"),
            "{args}"
        );
    }
}

// ---------------------------------------------------------------------------
// 回填不截 400 字（2026-12-25 用户报修「两个子报告都返回了但被截断」）
// ---------------------------------------------------------------------------

/// 子报告：600+ 字，超旧 join 侧 400 字硬切线、未超回填上限（1 万字符）
fn long_report() -> String {
    format!("探查结论：{}", "细节".repeat(300))
}

/// 子 agent 首轮直接交长报告（不走工具轮）；主请求按 main_round 剧本
struct LongReportModel;
impl ChatClient for LongReportModel {
    fn chat(
        &self,
        req: &ChatRequest,
    ) -> Result<Box<dyn Iterator<Item = Result<StreamEvent, AigwError>> + Send>, AigwError> {
        if is_probe_req(req) {
            return Ok(Box::new(text_round(&long_report()).into_iter()));
        }
        Ok(Box::new(main_round(req, "两份报告已收到").into_iter()))
    }
}

/// 留存 run 终态摘要的 WAL 假件（EventLog 默认 run_end 丢；agent_run.summary
/// 口径要断言）
#[derive(Clone, Default)]
struct RunEndLog {
    inner: SharedLog,
    ends: Arc<Mutex<Vec<String>>>,
}
impl EventLog for RunEndLog {
    fn append(&self, session_id: &str, type_: &str, payload: &str) {
        self.inner.append(session_id, type_, payload);
    }
    fn run_end(&self, _run_id: &str, end: &bbrt_session::loop_runner::RunEnd<'_>) {
        self.ends.lock().unwrap().push(end.summary.to_string());
    }
}

/// 子报告超 400 字但未超上限：join 摘要（工具结果）与 agent_run 终态摘要都给
/// 全文——此前 join 侧 truncate_chars(…, 400) 硬切且无标注，主 agent 只见开头、
/// 以为子 agent 没查完，task.wait 取回的同样是 400 字，无路可补
#[test]
fn join_digest_and_run_summary_carry_long_reports_in_full() {
    let sink = Arc::new(CollectSink(Mutex::new(vec![])));
    let tools = fresh_tools();
    let log = RunEndLog::default();
    let deps = LoopDeps {
        model: Arc::new(LongReportModel),
        tools,
        memory: None,
        wal: Arc::new(log.clone()),
        sink: sink.clone(),
        skills: Arc::new(Mutex::new(SkillIndex::default())),
        budget: BudgetConfig::default(),
        hooks: bbrt_session::hooks::HookSys::offline(),
    };
    let mut runner = new_runner("s-fan-long");
    runner.run_turn("梳理这个项目的认证与配置", &deps, None);

    let report = long_report();
    assert!(report.chars().count() > 400, "夹具须超旧 400 字截断线");
    let evs = sink.0.lock().unwrap().clone();
    let (ok, blocked_code, summary) = tool_result_of(&evs);
    assert!(ok && blocked_code.is_none());
    assert_eq!(
        summary.matches(&report).count(),
        2,
        "两份子报告全文回填（摘要共 {} 字）",
        summary.chars().count()
    );
    let ends = log.ends.lock().unwrap().clone();
    assert_eq!(ends.len(), 2, "两条 run 终态");
    assert!(
        ends.iter().all(|s| s == &report),
        "agent_run.summary 须是全文: {:?}",
        ends.iter().map(|s| s.chars().count()).collect::<Vec<_>>()
    );
}

/// run 行 kind 落派发的真实类型（2026-12-18）：general_purpose 派发不再写旧值
/// probe——此前登记处硬编码 kind:"probe"，审计行与前端标签都显示成「探查」
#[test]
fn run_start_kind_carries_dispatched_kind() {
    #[derive(Clone)]
    struct RunStartLog {
        inner: SharedLog,
        kinds: Arc<Mutex<Vec<&'static str>>>,
    }
    impl EventLog for RunStartLog {
        fn append(&self, session_id: &str, type_: &str, payload: &str) {
            self.inner.append(session_id, type_, payload);
        }
        fn run_start(&self, run: &bbrt_session::loop_runner::RunStart) {
            self.kinds.lock().unwrap().push(run.kind);
        }
    }

    let sink = Arc::new(CollectSink(Mutex::new(vec![])));
    let log = RunStartLog {
        inner: SharedLog::default(),
        kinds: Arc::new(Mutex::new(vec![])),
    };
    let tools = fresh_tools();
    let model = Arc::new(ProbeModel {
        calls: AtomicUsize::new(0),
        seen: Mutex::new(vec![]),
        tools_seen: Mutex::new(vec![]),
        main_seen: Mutex::new(vec![]),
    });
    let deps = LoopDeps {
        model,
        tools,
        memory: None,
        wal: Arc::new(log.clone()),
        sink,
        skills: Arc::new(Mutex::new(SkillIndex::default())),
        budget: BudgetConfig::default(),
        hooks: bbrt_session::hooks::HookSys::offline(),
    };
    let mut runner = new_runner("s-general-kind");
    // 「登录页」按 ProbeModel 剧本派 general_purpose（spawn_general_round）
    runner.run_turn("把登录页实现一下", &deps, None);

    let kinds = log.kinds.lock().unwrap().clone();
    assert!(!kinds.is_empty(), "应有 run 起始行");
    assert!(
        kinds.iter().all(|k| *k == "general_purpose"),
        "run 行 kind 应=派发类型: {kinds:?}"
    );
}

/// D57 v4 §2 执行模型池：任务带 model（模型引用 `p:<供应商>:<模型>`）时，该子 agent 的
/// 请求用指定模型；不填的跟随会话模型；形态非法直接 8002（静默忽略会让助手以为换了模型）
#[test]
fn spawn_task_model_overrides_subagent_request_model() {
    struct ModelSpy {
        /// 每个请求用的模型（子 agent 与主会话都记）
        seen: Mutex<Vec<String>>,
        /// 非法 model 形态时的派发参数（第二轮用）
        bad: bool,
    }
    impl ChatClient for ModelSpy {
        fn chat(
            &self,
            req: &ChatRequest,
        ) -> Result<Box<dyn Iterator<Item = Result<StreamEvent, AigwError>> + Send>, AigwError>
        {
            self.seen.lock().unwrap().push(req.model.clone());
            let round: Round = if is_probe_req(req) {
                text_round("结论。")
            } else if req.messages.iter().any(|m| m.role == "tool") {
                text_round("好。")
            } else if self.bad {
                spawn_call_with(
                    r#"{"tasks":[{"kind":"explorer","task":"查 auth","model":"glm-4-flash"}]}"#,
                )
            } else {
                spawn_call_with(
                    r#"{"tasks":[{"kind":"explorer","task":"查 auth","model":"p:zhipu:glm-4-flash"},{"kind":"explorer","task":"查配置加载"}]}"#,
                )
            };
            Ok(Box::new(round.into_iter()))
        }
    }

    // ① 指定模型的子任务用该模型、未指定的跟随会话模型
    let spy = Arc::new(ModelSpy {
        seen: Mutex::new(vec![]),
        bad: false,
    });
    let sink = Arc::new(CollectSink(Mutex::new(vec![])));
    let log = SharedLog::default();
    let deps = deps_for(
        Arc::clone(&spy) as Arc<dyn ChatClient>,
        fresh_tools(),
        sink.clone(),
        log.clone(),
    );
    let mut runner = new_runner("s-task-model");
    runner.run_turn("查两件事", &deps, None);
    let seen = spy.seen.lock().unwrap().clone();
    assert!(
        seen.iter().any(|m| m == "p:zhipu:glm-4-flash"),
        "指定模型的子任务应使用该模型: {seen:?}"
    );
    // 会话模型是默认（空串）——未指定 model 的子任务与主会话都用它
    assert!(
        seen.iter().filter(|m| m.is_empty()).count() >= 2,
        "未指定 model 的请求应跟随会话模型: {seen:?}"
    );

    // ② 非法形态 → 8002 明说（不静默回落）
    let bad_spy = Arc::new(ModelSpy {
        seen: Mutex::new(vec![]),
        bad: true,
    });
    let sink2 = Arc::new(CollectSink(Mutex::new(vec![])));
    let deps2 = deps_for(
        Arc::clone(&bad_spy) as Arc<dyn ChatClient>,
        fresh_tools(),
        sink2.clone(),
        SharedLog::default(),
    );
    let mut runner2 = new_runner("s-task-model-bad");
    runner2.run_turn("查一下", &deps2, None);
    let evs = sink2.0.lock().unwrap().clone();
    let blocked = evs.iter().find_map(|e| match e {
        SessionEvent::ToolResult {
            ok: false,
            summary,
            blocked_code,
            ..
        } => Some((*blocked_code, summary.clone())),
        _ => None,
    });
    let (code, summary) = blocked.expect("非法 model 应被阻止");
    assert_eq!(code, Some(8002), "{summary}");
    assert!(summary.contains("model"), "{summary}");
    assert!(summary.contains("p:<供应商ID>:<模型名>"), "{summary}");
}
