//! D56 外部事件注入与回合级值守：外部来源的补充用独立前缀、不进用户意图锚点；
//! 用户发起的回合不注入外部事件（等回合结束以无人值守新回合处理）；值守按
//! 回合入口赋值而非会话创建。
//!
//! 时序与 steer_test 同款确定性：假模型在 `chat()` 内部（回合进行中）受理补充。
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bbrt_aigw::{ChatClient, ChatMessage, ChatRequest, FinishReason, StreamEvent, Usage};
use bbrt_context::{BudgetConfig, Round, EXTERNAL_EVENT_PREFIX};
use bbrt_protocol::SteerState;
use bbrt_sec::gate::PermissionMode;
use bbrt_sec::memory::GrantScope;
use bbrt_session::events::{SessionEvent, SessionSink};
use bbrt_session::executor::{CheckOutcome, ToolExecutor, ToolInvocation, ToolOutcome};
use bbrt_session::loop_runner::{external_event_round_head, EventLog, LoopDeps, SteerSource};
use bbrt_session::manager::{SessionManager, StartParams, SteerOutcome};

#[derive(Default)]
struct CollectSink(Mutex<Vec<SessionEvent>>);
impl SessionSink for CollectSink {
    fn emit(&self, evt: SessionEvent) {
        self.0.lock().unwrap().push(evt);
    }
}
fn steer_events(sink: &CollectSink) -> Vec<(SteerState, Vec<u64>)> {
    sink.0
        .lock()
        .unwrap()
        .iter()
        .filter_map(|e| match e {
            SessionEvent::SteerEvent { state, seqs, .. } => Some((*state, seqs.clone())),
            _ => None,
        })
        .collect()
}
fn states(sink: &CollectSink) -> Vec<String> {
    sink.0
        .lock()
        .unwrap()
        .iter()
        .filter_map(|e| match e {
            SessionEvent::StateChanged { state, .. } => Some(state.clone()),
            _ => None,
        })
        .collect()
}

#[derive(Default)]
struct CaptureLog(Mutex<Vec<(String, String)>>);
impl EventLog for CaptureLog {
    fn append(&self, _session_id: &str, t: &str, p: &str) {
        self.0.lock().unwrap().push((t.to_string(), p.to_string()));
    }
}

struct FakeTools {
    executed: Mutex<Vec<String>>,
}
impl ToolExecutor for FakeTools {
    fn check(&self, _mode: PermissionMode, _call: &ToolInvocation) -> CheckOutcome {
        CheckOutcome::Allow {
            source: "matrix".into(),
        }
    }
    fn execute(&self, _mode: PermissionMode, call: &ToolInvocation) -> ToolOutcome {
        std::thread::sleep(Duration::from_millis(60));
        self.executed.lock().unwrap().push(call.name.clone());
        ToolOutcome::Ok {
            summary: "ok".into(),
            truncated: false,
            exit_code: Some(0),
            duration_ms: 0,
        }
    }
    fn record_grant(
        &self,
        _m: PermissionMode,
        _c: &ToolInvocation,
        _s: GrantScope,
    ) -> Result<(), String> {
        Ok(())
    }
    fn tool_specs(&self) -> Vec<bbrt_aigw::ToolSpec> {
        vec![bbrt_aigw::ToolSpec {
            name: "read_file".into(),
            description: "读文件".into(),
            input_schema: serde_json::json!({"type": "object"}),
        }]
    }
}

type Stream = Box<dyn Iterator<Item = Result<StreamEvent, bbrt_aigw::AigwError>> + Send>;

struct HookModel {
    script: Vec<Vec<Result<StreamEvent, bbrt_aigw::AigwError>>>,
    calls: AtomicUsize,
    reqs: Mutex<Vec<Vec<ChatMessage>>>,
    on_call: Mutex<Vec<Box<dyn Fn() + Send>>>,
}
impl HookModel {
    fn new(script: Vec<Vec<Result<StreamEvent, bbrt_aigw::AigwError>>>) -> Arc<Self> {
        Arc::new(Self {
            script,
            calls: AtomicUsize::new(0),
            reqs: Mutex::new(vec![]),
            on_call: Mutex::new(vec![]),
        })
    }
    fn at_call(&self, n: usize, f: impl Fn() + Send + 'static) {
        let mut hooks = self.on_call.lock().unwrap();
        while hooks.len() <= n {
            hooks.push(Box::new(|| {}));
        }
        hooks[n] = Box::new(f);
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}
impl ChatClient for HookModel {
    fn chat(&self, req: &ChatRequest) -> Result<Stream, bbrt_aigw::AigwError> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(f) = self.on_call.lock().unwrap().get(n) {
            f();
        }
        self.reqs.lock().unwrap().push(req.messages.clone());
        let events = self.script[n.min(self.script.len() - 1)].clone();
        Ok(Box::new(events.into_iter()))
    }
}

fn text(s: &str) -> Vec<Result<StreamEvent, bbrt_aigw::AigwError>> {
    vec![
        Ok(StreamEvent::TextDelta { text: s.into() }),
        Ok(StreamEvent::Done {
            finish: FinishReason::Stop,
            usage: Usage::default(),
            model: None,
        }),
    ]
}
fn tool_call_msg() -> Vec<Result<StreamEvent, bbrt_aigw::AigwError>> {
    vec![
        Ok(StreamEvent::ToolCallBegin {
            index: 0,
            id: "call-1".into(),
            name: "read_file".into(),
        }),
        Ok(StreamEvent::ToolCallDelta {
            index: 0,
            args_delta: r#"{"path":"foo.txt"}"#.into(),
        }),
        Ok(StreamEvent::Done {
            finish: FinishReason::ToolCalls,
            usage: Usage::default(),
            model: None,
        }),
    ]
}
fn deps(
    model: Arc<HookModel>,
    tools: Arc<FakeTools>,
    log: Arc<CaptureLog>,
    sink: Arc<CollectSink>,
) -> LoopDeps {
    LoopDeps {
        model,
        tools,
        memory: None,
        wal: log,
        sink,
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig::default(),
        hooks: bbrt_session::hooks::HookSys::offline(),
    }
}
fn params() -> StartParams {
    StartParams {
        workspace: "/w".into(),
        mode: PermissionMode::AutoEdit,
        model_override: None,
        title: "ext".into(),
        restored: None,
        unattended: false,
        scene: Default::default(),
        display_name: None,
    }
}
fn setup(
    script: Vec<Vec<Result<StreamEvent, bbrt_aigw::AigwError>>>,
) -> (
    Arc<SessionManager>,
    Arc<HookModel>,
    Arc<FakeTools>,
    Arc<CaptureLog>,
    Arc<CollectSink>,
) {
    let model = HookModel::new(script);
    let tools = Arc::new(FakeTools {
        executed: Mutex::new(vec![]),
    });
    let log = Arc::new(CaptureLog::default());
    let sink = Arc::new(CollectSink::default());
    let mgr = Arc::new(SessionManager::new(
        deps(model.clone(), tools.clone(), log.clone(), sink.clone()),
        None,
    ));
    mgr.start("s".into(), params()).unwrap();
    (mgr, model, tools, log, sink)
}

/// ① 无人值守回合（外部事件发起）进行中来了另一条外部事件 → 步界以外部前缀注入，
///    不带 STEER_PREFIX；WAL user.steer 带 source=external；锚点不取它
#[test]
fn external_event_in_unattended_turn_injects_with_external_prefix() {
    let (mgr, model, _tools, log, sink) = setup(vec![tool_call_msg(), text("分析完毕")]);
    let m = mgr.clone();
    model.at_call(0, move || {
        assert_eq!(
            m.steer_as("s", "张三又评论了", &[], SteerSource::External)
                .unwrap(),
            SteerOutcome::Accepted(1)
        );
    });
    let report = mgr.run_turn_unattended("s", "分析这条评论", None).unwrap();
    assert_eq!(report.steps, 2);
    assert_eq!(model.calls(), 2);

    let (role, content) = {
        let reqs = model.reqs.lock().unwrap();
        let m = reqs[1].last().unwrap();
        (m.role.clone(), m.content.text().to_string())
    };
    assert_eq!(role, "user");
    assert!(
        content.starts_with(external_event_round_head().as_str()),
        "外部事件轮应以外部前缀开头: {content}"
    );
    assert!(content.contains("张三又评论了"));
    assert!(
        !content.contains("[用户补充指令"),
        "外部事件轮不得带用户补充前缀"
    );
    assert!(
        content.starts_with(EXTERNAL_EVENT_PREFIX),
        "锚点判据依赖 bbrt_context 前缀在开头"
    );
    assert_eq!(
        steer_events(sink.as_ref()),
        vec![(SteerState::Injected, vec![1])]
    );
    let accepted = log
        .0
        .lock()
        .unwrap()
        .iter()
        .filter(|(t, _)| t == "user.steer")
        .map(|(_, p)| p.clone())
        .collect::<Vec<_>>();
    assert!(
        accepted[0].contains(r#""source":"external""#),
        "WAL 应记来源: {}",
        accepted[0]
    );
}

/// ② 用户发起的回合里到达外部事件 → 本回合**不注入**（在跑工具照常、第二步模型输入
///    末尾没有外部轮）；回合结束后以无人值守续跑处理它——续跑的首条模型输入带外部前缀
#[test]
fn external_event_in_user_turn_waits_then_runs_unattended_continuation() {
    let (mgr, model, tools, _log, sink) = setup(vec![
        tool_call_msg(),
        text("用户回合结束"),
        text("外部事件处理完"),
    ]);
    let m = mgr.clone();
    model.at_call(0, move || {
        assert_eq!(
            m.steer_as("s", "李四评论了", &[], SteerSource::External)
                .unwrap(),
            SteerOutcome::Accepted(1)
        );
    });
    mgr.run_turn("s", "帮我看下这个 MR", None).unwrap();
    // report 是续跑后的（外部续跑 1 步覆盖了用户回合的 2 步）；用户回合走满 2 步的证据
    // =模型调用 3 次（用户回合 2 + 外部续跑 1）且工具在用户回合里执行过
    assert_eq!(model.calls(), 3, "用户回合 2 次调用 + 外部续跑 1 次");
    assert_eq!(
        *tools.executed.lock().unwrap(),
        vec!["read_file".to_string()]
    );
    // 第二次调用（用户回合末步）末尾不是外部轮
    let (_, c1) = {
        let reqs = model.reqs.lock().unwrap();
        let m = reqs[1].last().unwrap();
        (m.role.clone(), m.content.text().to_string())
    };
    assert!(
        !c1.contains("李四评论了"),
        "用户回合里不该注入外部事件: {c1}"
    );
    // 第三次调用（外部续跑）末尾是外部前缀轮
    let c2 = {
        let reqs = model.reqs.lock().unwrap();
        reqs[2].last().unwrap().content.text().to_string()
    };
    assert!(
        c2.starts_with(external_event_round_head().as_str()),
        "续跑应以外部前缀注入: {c2}"
    );
    assert!(c2.contains("李四评论了"));
    assert_eq!(
        steer_events(sink.as_ref()),
        vec![(SteerState::Injected, vec![1])]
    );
}

/// ③ 混合批次（无人值守回合里用户补充 + 外部事件同批）：用户段在前带 STEER_PREFIX，
///    外部段在后带外部前缀；锚点仍取用户段（用户意图确实更新了）
#[test]
fn mixed_batch_keeps_user_first_then_external_section() {
    let (mgr, model, _tools, _log, sink) = setup(vec![tool_call_msg(), text("好")]);
    let m = mgr.clone();
    model.at_call(0, move || {
        m.steer_as("s", "顺便看下测试", &[], SteerSource::User)
            .unwrap();
        m.steer_as("s", "流水线失败了", &[], SteerSource::External)
            .unwrap();
    });
    mgr.run_turn_unattended("s", "分析", None).unwrap();
    let c = {
        let reqs = model.reqs.lock().unwrap();
        reqs[1].last().unwrap().content.text().to_string()
    };
    assert!(c.starts_with("[用户补充指令"), "混合批次以用户段开头: {c}");
    assert!(c.contains("顺便看下测试") && c.contains("流水线失败了"));
    let u = c.find("顺便看下测试").unwrap();
    let e = c.find(external_event_round_head().as_str()).unwrap();
    assert!(u < e, "用户段在外部段之前");
    assert_eq!(
        steer_events(sink.as_ref()),
        vec![(SteerState::Injected, vec![1, 2])]
    );
}

/// ④ 值守按回合：创建参数 unattended 被忽略；用户回合有人值守，外部回合无人值守，
///    外部续跑沿用无人值守，之后用户再来一轮又回到有人值守
#[test]
fn unattended_is_per_turn_not_per_session() {
    // raw runner：同一 runner 连跑多回合，观测入口赋值
    let log = Arc::new(CaptureLog::default());
    let sink = Arc::new(CollectSink::default());
    let tools = Arc::new(FakeTools {
        executed: Mutex::new(vec![]),
    });
    let model = HookModel::new(vec![text("一"), text("二"), text("三"), text("四")]);
    let d = deps(model, tools, log, sink);
    let mut r = bbrt_session::loop_runner::SessionRunner::new(
        "s2".into(),
        "/w".into(),
        PermissionMode::AutoEdit,
        None,
    );
    r.run_turn_src("用户问", &[], &d, None, true);
    assert!(!r.unattended && r.turn_user_initiated, "用户回合有人值守");
    r.run_turn_src("外部事件", &[], &d, None, false);
    assert!(r.unattended && !r.turn_user_initiated, "外部回合无人值守");
    r.run_turn_steer_continuation_src(&d, false);
    assert!(r.unattended && !r.turn_user_initiated, "外部续跑仍无人值守");
    r.run_turn_src("用户又问", &[], &d, None, true);
    assert!(
        !r.unattended && r.turn_user_initiated,
        "回到用户回合有人值守"
    );
}

/// ⑤ 外部事件轮不是用户意图：latest_user_anchor 跳过它
#[test]
fn external_round_is_not_user_anchor() {
    let h = vec![
        Round::User {
            content: "真实问题".into(),
            attachments: vec![],
        },
        Round::Assistant {
            content: "答".into(),
            tool_calls: vec![],
            thinking: String::new(),
        },
        Round::User {
            content: format!("{}\n张三评论了 MR", external_event_round_head()),
            attachments: vec![],
        },
    ];
    assert_eq!(bbrt_context::latest_user_anchor(&h), "真实问题");
}

/// ⑥ 用户回合结束后队列里只剩外部事件 → 在同一次 run_turn 调用里以**无人值守续跑**
///    处理（值守在回合边界切换、轮次以外部前缀开头；不借用用户回合的审批权限），
///    宿主不必再发一次消息。续跑后用户再来一轮 → 回到有人值守
#[test]
fn external_only_queue_after_user_turn_runs_as_unattended_continuation() {
    let (mgr, model, _tools, _log, sink) = setup(vec![
        tool_call_msg(),
        text("用户回合完"),
        text("外部处理完"),
    ]);
    let m = mgr.clone();
    model.at_call(0, move || {
        m.steer_as("s", "王五评论了", &[], SteerSource::External)
            .unwrap();
    });
    let report = mgr.run_turn("s", "看下", None).unwrap();
    assert_eq!(model.calls(), 3, "用户回合 2 次调用 + 外部续跑 1 次");
    assert_eq!(report.steps, 1, "返回的是外部续跑的 report");
    let c = {
        let reqs = model.reqs.lock().unwrap();
        reqs[1].last().unwrap().content.text().to_string()
    };
    assert!(!c.contains("王五评论了"), "用户回合末步不该有外部事件: {c}");
    let c2 = {
        let reqs = model.reqs.lock().unwrap();
        reqs[2].last().unwrap().content.text().to_string()
    };
    assert!(
        c2.starts_with(external_event_round_head().as_str()),
        "续跑以外部前缀: {c2}"
    );
    assert!(c2.contains("王五评论了"));
    assert_eq!(
        steer_events(sink.as_ref()),
        vec![(SteerState::Injected, vec![1])]
    );
    // 状态：用户回合 running→idle，续跑入口再 running→idle（与 D49 ② 续跑同款，不闪额外 idle）
    assert_eq!(
        states(sink.as_ref()),
        vec![
            "running".to_string(),
            "idle".to_string(),
            "running".to_string(),
            "idle".to_string()
        ]
    );
}
