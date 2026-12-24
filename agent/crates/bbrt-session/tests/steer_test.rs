//! 运行中补充指令（D49 steer）运行时侧测试：受理分流、步界注入（不打断在跑
//! 工具）、多条合并编号、④ 段续跑、归还前窗口续跑、中断收口丢弃、队列上限、
//! 崩溃恢复/历史投影。
//!
//! 时序全部确定性：假模型在 `chat()` 内部（= 回合进行中、runner 被借走）调用
//! manager.steer，不靠 sleep 猜窗口。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bbrt_aigw::{ChatClient, ChatMessage, ChatRequest, FinishReason, StreamEvent, Usage};
use bbrt_context::{BudgetConfig, Round, HARNESS_NOTE_PREFIX};
use bbrt_protocol::{HistoryItem, SteerState};
use bbrt_sec::gate::PermissionMode;
use bbrt_sec::memory::GrantScope;
use bbrt_store::Store;

use bbrt_session::events::{SessionEvent, SessionSink};
use bbrt_session::executor::{CheckOutcome, ToolExecutor, ToolInvocation, ToolOutcome};
use bbrt_session::loop_runner::{EventLog, LoopDeps, SessionRunner, TurnStop, STEER_PREFIX};
use bbrt_session::manager::{ManagerError, SessionManager, StartParams, SteerOutcome};
use bbrt_session::recovery::{recover, wal_history};

/// 收集 sink；可挂「首个 idle 事件时回调」（归还前窗口场景：finish_turn 发 idle
/// 时 runner 仍被回合线程持有）
#[derive(Default)]
struct CollectSink {
    events: Mutex<Vec<SessionEvent>>,
    on_idle: Mutex<Option<Box<dyn Fn() + Send>>>,
}
impl SessionSink for CollectSink {
    fn emit(&self, evt: SessionEvent) {
        if let SessionEvent::StateChanged { state, .. } = &evt {
            if state == "idle" {
                let cb = self.on_idle.lock().unwrap().take();
                if let Some(f) = cb {
                    f();
                }
            }
        }
        self.events.lock().unwrap().push(evt);
    }
}
fn events_of(sink: &CollectSink) -> Vec<SessionEvent> {
    sink.events.lock().unwrap().clone()
}
fn steer_events(evs: &[SessionEvent]) -> Vec<(SteerState, Vec<u64>)> {
    evs.iter()
        .filter_map(|e| match e {
            SessionEvent::SteerEvent { state, seqs, .. } => Some((*state, seqs.clone())),
            _ => None,
        })
        .collect()
}

/// WAL 收集器（type, payload）
#[derive(Default)]
struct CaptureLog(Mutex<Vec<(String, String)>>);
impl EventLog for CaptureLog {
    fn append(&self, _session_id: &str, t: &str, p: &str) {
        self.0.lock().unwrap().push((t.to_string(), p.to_string()));
    }
}
fn rows_of(log: &CaptureLog, t: &str) -> Vec<String> {
    log.0
        .lock()
        .unwrap()
        .iter()
        .filter(|(ty, _)| ty == t)
        .map(|(_, p)| p.clone())
        .collect()
}

/// 假工具：执行可脚本化阻塞（在跑工具不被打断的场景）；记录执行序
struct FakeTools {
    execute_delay: Duration,
    executed: Mutex<Vec<String>>,
}
impl ToolExecutor for FakeTools {
    fn check(&self, _mode: PermissionMode, _call: &ToolInvocation) -> CheckOutcome {
        CheckOutcome::Allow {
            source: "matrix".into(),
        }
    }
    fn execute(&self, _mode: PermissionMode, call: &ToolInvocation) -> ToolOutcome {
        std::thread::sleep(self.execute_delay);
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

/// 按调用序出剧本的假模型（末幕无限重复）；每次请求前先跑 `on_call[n]` 钩子
/// （在回合线程上、模型调用期间 = 补充指令的典型到达窗口）；记录每次请求的
/// 消息序列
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
    /// 第 n 次模型调用开始时（请求发出前，= 回合进行中、runner 被借走）执行 f；
    /// 缺省挂到第 0 次
    fn before_call(&self, f: impl Fn() + Send + 'static) {
        self.at_call(0, f);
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
    /// 第 n 次请求的最后一条消息 (role, content)
    fn last_msg(&self, n: usize) -> (String, String) {
        let reqs = self.reqs.lock().unwrap();
        let m = reqs[n].last().expect("请求应有消息");
        (m.role.clone(), m.content.text().to_string())
    }
    fn req(&self, n: usize) -> Vec<ChatMessage> {
        self.reqs.lock().unwrap()[n].clone()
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
fn tool_call(id: &str, name: &str, args: &str) -> Vec<Result<StreamEvent, bbrt_aigw::AigwError>> {
    vec![
        Ok(StreamEvent::ToolCallBegin {
            index: 0,
            id: id.into(),
            name: name.into(),
        }),
        Ok(StreamEvent::ToolCallDelta {
            index: 0,
            args_delta: args.into(),
        }),
        Ok(StreamEvent::Done {
            finish: FinishReason::ToolCalls,
            usage: Usage::default(),
            model: None,
        }),
    ]
}

fn deps(model: Arc<HookModel>, tools: Arc<FakeTools>, log: Arc<CaptureLog>, sink: Arc<CollectSink>) -> LoopDeps {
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
        title: "steer".into(),
        restored: None,
        unattended: false,
        scene: Default::default(),
        display_name: None,
    }
}

fn tool_call_msg() -> Vec<Result<StreamEvent, bbrt_aigw::AigwError>> {
    tool_call("call-1", "read_file", r#"{"path":"foo.txt"}"#)
}

/// 空闲会话 steer → NotRunning；未装载 → NotFound（分流不走队列）
#[test]
fn steer_not_running_or_not_found_routes_to_normal_turn() {
    let model = HookModel::new(vec![text("好")]);
    let mgr = SessionManager::new(
        deps(
            model,
            Arc::new(FakeTools {
                execute_delay: Duration::ZERO,
                executed: Mutex::new(vec![]),
            }),
            Arc::new(CaptureLog::default()),
            Arc::new(CollectSink::default()),
        ),
        None,
    );
    mgr.start("s-idle".into(), params()).unwrap();
    assert_eq!(mgr.steer("s-idle", "补充", &[]).unwrap(), SteerOutcome::NotRunning);
    assert_eq!(mgr.steer("s-none", "补充", &[]).unwrap(), SteerOutcome::NotFound);
}

/// ① running 时 steer：在跑工具不被打断（执行完成）、下一步模型输入末尾是带
/// STEER_PREFIX 的 user 轮；steer.event{injected} + WAL user.steer/steer.injected
#[test]
fn steer_during_tool_injects_at_next_step_boundary() {
    let model = HookModel::new(vec![tool_call_msg(), text("收到，改用 Python")]);
    let tools = Arc::new(FakeTools {
        execute_delay: Duration::from_millis(100),
        executed: Mutex::new(vec![]),
    });
    let log = Arc::new(CaptureLog::default());
    let sink = Arc::new(CollectSink::default());
    let mgr = Arc::new(SessionManager::new(
        deps(model.clone(), tools.clone(), log.clone(), sink.clone()),
        None,
    ));
    mgr.start("s-a".into(), params()).unwrap();

    // 第 0 次模型调用期间（工具轮的流式响应中、回合进行中）用户发补充——此时
    // 步界 drain 已过，补充要等工具跑完、下一个步界才注入
    let m = mgr.clone();
    model.before_call(move || {
        assert_eq!(m.steer("s-a", "别用 sed 了", &[]).unwrap(), SteerOutcome::Accepted(1));
    });
    let report = mgr.run_turn("s-a", "重构一下", None).unwrap();

    assert_eq!(*tools.executed.lock().unwrap(), vec!["read_file".to_string()], "在跑工具不被打断");
    assert_eq!(report.steps, 2);
    assert_eq!(model.calls(), 2);
    let (role, content) = model.last_msg(1);
    assert_eq!(role, "user");
    assert!(
        content.starts_with(STEER_PREFIX) && content.contains("别用 sed 了") && !content.contains("#1 "),
        "第二步模型输入末尾应是补充轮: {content}"
    );
    assert!(!content.contains(HARNESS_NOTE_PREFIX), "补充轮不带 harness 前缀");
    let evs = events_of(sink.as_ref());
    assert_eq!(steer_events(&evs), vec![(SteerState::Injected, vec![1])]);
    let accepted = rows_of(log.as_ref(), "user.steer");
    assert_eq!(accepted.len(), 1);
    assert!(accepted[0].contains(r#""seq":1"#) && accepted[0].contains("别用 sed 了"));
    assert_eq!(rows_of(log.as_ref(), "steer.injected"), vec![r#"{"seqs":[1]}"#.to_string()]);
    // 受理不触发状态迁移：running → idle，无中间 idle（续跑才闪一次）
    let states: Vec<String> = evs
        .iter()
        .filter_map(|e| match e {
            SessionEvent::StateChanged { state, .. } => Some(state.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(states, vec!["running".to_string(), "idle".to_string()]);
}

/// ② 同一步界两条合并成一轮，正文带 #1/#2 编号；injected 事件 seqs 同批
#[test]
fn two_steers_merge_with_numbering() {
    let model = HookModel::new(vec![tool_call_msg(), text("两条都办")]);
    let tools = Arc::new(FakeTools {
        execute_delay: Duration::ZERO,
        executed: Mutex::new(vec![]),
    });
    let log = Arc::new(CaptureLog::default());
    let sink = Arc::new(CollectSink::default());
    let mgr = Arc::new(SessionManager::new(
        deps(model.clone(), tools, log.clone(), sink.clone()),
        None,
    ));
    mgr.start("s-b".into(), params()).unwrap();
    // 第 0 次模型调用期间（请求发出前、回合进行中）连发两条
    let m1 = mgr.clone();
    let m2 = mgr.clone();
    model.before_call(move || {
        assert_eq!(m1.steer("s-b", "改用 Python", &[]).unwrap(), SteerOutcome::Accepted(1));
        assert_eq!(m2.steer("s-b", "补测试", &[]).unwrap(), SteerOutcome::Accepted(2));
    });
    let report = mgr.run_turn("s-b", "开始", None).unwrap();
    assert_eq!(report.steps, 2);
    let (role, content) = model.last_msg(1);
    assert_eq!(role, "user");
    assert!(content.starts_with(STEER_PREFIX), "{content}");
    assert!(content.contains("#1 改用 Python"), "{content}");
    assert!(content.contains("#2 补测试"), "{content}");
    assert_eq!(
        steer_events(&events_of(sink.as_ref())),
        vec![(SteerState::Injected, vec![1, 2])]
    );
    assert_eq!(rows_of(log.as_ref(), "steer.injected"), vec![r#"{"seqs":[1,2]}"#.to_string()]);
}

/// ③ ④ 段晚到补充：模型最后一次调用（finish=stop）期间到达 → 收口前 drain 续跑，
/// 仍在同一回合（turn.start/turn.end 各一条、user.text 一条）
#[test]
fn late_steer_at_final_answer_continues_in_same_turn() {
    let model = HookModel::new(vec![text("先这样"), text("收到补充")]);
    let tools = Arc::new(FakeTools {
        execute_delay: Duration::ZERO,
        executed: Mutex::new(vec![]),
    });
    let log = Arc::new(CaptureLog::default());
    let sink = Arc::new(CollectSink::default());
    let mgr = Arc::new(SessionManager::new(
        deps(model.clone(), tools, log.clone(), sink.clone()),
        None,
    ));
    mgr.start("s-c".into(), params()).unwrap();
    let m = mgr.clone();
    model.before_call(move || {
        assert_eq!(m.steer("s-c", "顺便把测试补上", &[]).unwrap(), SteerOutcome::Accepted(1));
    });
    let report = mgr.run_turn("s-c", "做一下", None).unwrap();
    assert_eq!(model.calls(), 2, "收口前续跑一步");
    assert_eq!(report.steps, 2);
    let (role, content) = model.last_msg(1);
    assert_eq!(role, "user");
    assert!(content.starts_with(STEER_PREFIX) && content.contains("顺便把测试补上"));
    assert_eq!(rows_of(log.as_ref(), "turn.start").len(), 1, "同一回合");
    assert_eq!(rows_of(log.as_ref(), "turn.end").len(), 1, "同一回合");
    assert_eq!(rows_of(log.as_ref(), "user.text").len(), 1);
    let states: Vec<String> = events_of(sink.as_ref())
        .iter()
        .filter_map(|e| match e {
            SessionEvent::StateChanged { state, .. } => Some(state.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(states, vec!["running".to_string(), "idle".to_string()]);
}

/// ④ 归还前窗口：回合收口（idle 事件）与归还 runner 之间到达的补充 → 不归还，
/// 同线程续跑一回合：turn.start{steer:true} 无 user.text；状态 idle→running→idle
#[test]
fn steer_in_return_window_starts_continuation_turn() {
    let model = HookModel::new(vec![text("完成"), text("按补充再做")]);
    let tools = Arc::new(FakeTools {
        execute_delay: Duration::ZERO,
        executed: Mutex::new(vec![]),
    });
    let log = Arc::new(CaptureLog::default());
    let sink = Arc::new(CollectSink::default());
    let mgr = Arc::new(SessionManager::new(
        deps(model.clone(), tools, log.clone(), sink.clone()),
        None,
    ));
    mgr.start("s-d".into(), params()).unwrap();
    // idle 事件发出时 runner 仍被回合线程持有 → 此时 steer 受理入队
    let m = mgr.clone();
    *sink.on_idle.lock().unwrap() = Some(Box::new(move || {
        assert_eq!(m.steer("s-d", "再跑一下测试", &[]).unwrap(), SteerOutcome::Accepted(1));
    }));
    let report = mgr.run_turn("s-d", "开始", None).unwrap();
    assert_eq!(model.calls(), 2);
    assert_eq!(report.steps, 1, "返回的是续跑回合的报告");
    let starts = rows_of(log.as_ref(), "turn.start");
    assert_eq!(starts.len(), 2);
    assert!(starts[1].contains(r#""steer":true"#), "续跑回合 turn.start 带 steer 标记: {}", starts[1]);
    assert_eq!(rows_of(log.as_ref(), "user.text").len(), 1, "续跑不写 user.text");
    assert_eq!(rows_of(log.as_ref(), "turn.end").len(), 2);
    let (role, content) = model.last_msg(1);
    assert_eq!(role, "user");
    assert!(content.starts_with(STEER_PREFIX) && content.contains("再跑一下测试"));
    let states: Vec<String> = events_of(sink.as_ref())
        .iter()
        .filter_map(|e| match e {
            SessionEvent::StateChanged { state, reason, .. } => Some(format!("{state}/{reason}")),
            _ => None,
        })
        .collect();
    assert_eq!(
        states,
        vec![
            "running/user.message".to_string(),
            "idle/completed".to_string(),
            "running/user.steer".to_string(),
            "idle/completed".to_string()
        ]
    );
}

/// ⑤ 中断收口：已受理未注入的补充 → steer.event{dropped} + WAL steer.dropped（先于
/// turn.end），模型历史不含；停止后 steer 入口恢复 NotRunning
#[test]
fn interrupt_drops_pending_steers() {
    let model = HookModel::new(vec![text("半截"), text("不应到达")]);
    let tools = Arc::new(FakeTools {
        execute_delay: Duration::ZERO,
        executed: Mutex::new(vec![]),
    });
    let log = Arc::new(CaptureLog::default());
    let sink = Arc::new(CollectSink::default());
    let mgr = Arc::new(SessionManager::new(
        deps(model.clone(), tools, log.clone(), sink.clone()),
        None,
    ));
    mgr.start("s-e".into(), params()).unwrap();
    let m = mgr.clone();
    model.before_call(move || {
        assert_eq!(m.steer("s-e", "补充", &[]).unwrap(), SteerOutcome::Accepted(1));
        let _ = m.interrupt("s-e");
    });
    let report = mgr.run_turn("s-e", "开始", None).unwrap();
    assert!(report.interrupted);
    assert_eq!(model.calls(), 1, "中断后不再调模型");
    assert_eq!(
        steer_events(&events_of(sink.as_ref())),
        vec![(SteerState::Dropped, vec![1])]
    );
    let rows = log.0.lock().unwrap().clone();
    let pos = |t: &str| rows.iter().position(|(ty, _)| ty == t).unwrap();
    assert!(pos("steer.dropped") < pos("turn.end"), "dropped 先于 turn.end 落盘");
    // 同一 manager 上开新回合：模型输入不含被丢弃的补充
    mgr.run_turn("s-e", "新回合", None).unwrap();
    let reqs = model.req(1);
    assert!(
        !reqs.iter().any(|m| m.content.text().contains("补充")),
        "被丢弃的补充不进模型输入: {:?}",
        reqs.iter().map(|m| m.content.text().to_string()).collect::<Vec<_>>()
    );
    assert_eq!(mgr.steer("s-e", "再补", &[]).unwrap(), SteerOutcome::NotRunning, "停止后空闲");
}

/// ⑥ 队列上限 16：第 17 条 SteerQueueFull；WAL 只落 16 条 user.steer
#[test]
fn steer_queue_cap_is_16() {
    let model = HookModel::new(vec![text("好")]);
    let tools = Arc::new(FakeTools {
        execute_delay: Duration::ZERO,
        executed: Mutex::new(vec![]),
    });
    let log = Arc::new(CaptureLog::default());
    let sink = Arc::new(CollectSink::default());
    let mgr = Arc::new(SessionManager::new(
        deps(model.clone(), tools, log.clone(), sink.clone()),
        None,
    ));
    mgr.start("s-f".into(), params()).unwrap();
    let m = mgr.clone();
    model.before_call(move || {
        for i in 1..=16 {
            assert_eq!(
                m.steer("s-f", &format!("第 {i} 条"), &[]).unwrap(),
                SteerOutcome::Accepted(i as u64)
            );
        }
        assert!(matches!(
            m.steer("s-f", "第 17 条", &[]),
            Err(ManagerError::SteerQueueFull)
        ));
    });
    let report = mgr.run_turn("s-f", "开始", None).unwrap();
    assert_eq!(report.steps, 2, "首步收口时 16 条合并注入续跑一步");
    let (role, content) = model.last_msg(1);
    assert_eq!(role, "user");
    assert!(content.contains("#16 第 16 条") && !content.contains("#17"), "{content}");
    assert_eq!(rows_of(log.as_ref(), "user.steer").len(), 16);
    assert_eq!(steer_events(&events_of(sink.as_ref())), vec![(SteerState::Injected, (1..=16).collect())]);
}

/// 错误收口同样清队（模型确定性拒绝 8013 → 残留补充 dropped，不补发）
#[test]
fn model_error_exit_drops_pending_steers() {
    let model = HookModel::new(vec![vec![Err(bbrt_aigw::AigwError::http(
        bbrt_aigw::ErrorKind::Auth,
        401,
    ))]]);
    let tools = Arc::new(FakeTools {
        execute_delay: Duration::ZERO,
        executed: Mutex::new(vec![]),
    });
    let log = Arc::new(CaptureLog::default());
    let sink = Arc::new(CollectSink::default());
    let mgr = Arc::new(SessionManager::new(
        deps(model.clone(), tools, log.clone(), sink.clone()),
        None,
    ));
    mgr.start("s-g".into(), params()).unwrap();
    let m = mgr.clone();
    model.before_call(move || {
        assert_eq!(m.steer("s-g", "补充", &[]).unwrap(), SteerOutcome::Accepted(1));
    });
    let report = mgr.run_turn("s-g", "开始", None).unwrap();
    assert_eq!(report.stop, TurnStop::ModelRejected);
    assert_eq!(
        steer_events(&events_of(sink.as_ref())),
        vec![(SteerState::Dropped, vec![1])]
    );
    assert_eq!(rows_of(log.as_ref(), "steer.dropped").len(), 1);
}

/// 步数耗尽不算中断：残留补充按续跑处理（归还前检查）——直接以 runner 验证
/// turn_abandoned 口径
#[test]
fn steps_exhausted_is_not_abandoned() {
    let mut rep = bbrt_session::TurnReport {
        steps_exhausted: true,
        ..Default::default()
    };
    assert!(!SessionRunner::turn_abandoned(&rep), "步数耗尽按正常收口（残留补充续跑）");
    rep.interrupted = true;
    assert!(SessionRunner::turn_abandoned(&rep));
    let rep = bbrt_session::TurnReport {
        stop: TurnStop::Truncated,
        ..Default::default()
    };
    assert!(!SessionRunner::turn_abandoned(&rep), "截断按正常收口");
}

/// 带附件的补充走与首条消息相同的预载（附件随 Round::User 入史、WAL 行带 attachments）
#[test]
fn steer_with_attachments_preloads_like_first_message() {
    let model = HookModel::new(vec![text("一"), text("二")]);
    let tools = Arc::new(FakeTools {
        execute_delay: Duration::ZERO,
        executed: Mutex::new(vec![]),
    });
    let log = Arc::new(CaptureLog::default());
    let sink = Arc::new(CollectSink::default());
    let mgr = Arc::new(SessionManager::new(
        deps(model.clone(), tools, log.clone(), sink.clone()),
        None,
    ));
    mgr.start("s-h".into(), params()).unwrap();
    let m = mgr.clone();
    model.before_call(move || {
        let att = bbrt_context::AttachmentRef {
            path: "/tmp/shot.png".into(),
            kind: bbrt_context::AttachmentKind::Image,
            name: "shot.png".into(),
            size: 10,
            mime: Some("image/png".into()),
        };
        assert_eq!(m.steer("s-h", "看这张图", &[att]).unwrap(), SteerOutcome::Accepted(1));
    });
    mgr.run_turn("s-h", "开始", None).unwrap();
    let rows = rows_of(log.as_ref(), "user.steer");
    assert!(rows[0].contains(r#""attachments""#), "{}", rows[0]);
}

/// ⑧ recovery：wal_history 映射 steer 标记/状态/系统行；recover() 不把补充夹进
/// tool_calls 与结果之间；dropped 的不进历史
#[test]
fn recovery_projects_steer_rows() {
    let ev = |seq: i64, t: &str, p: &str| bbrt_store::EventRow {
        id: seq,
        session_id: "s".into(),
        seq,
        type_: t.into(),
        payload: p.into(),
        created_at: seq * 1_000,
        run_id: String::new(),
    };
    // WAL 序：受理 → 注入 → 丢弃（两条）
    let events = vec![
        ev(1, "turn.start", r#"{"text_len":2}"#),
        ev(2, "user.text", r#"{"text":"开始"}"#),
        ev(3, "user.steer", r#"{"seq":1,"text":"改用 Python"}"#),
        ev(4, "steer.injected", r#"{"seqs":[1]}"#),
        ev(5, "user.steer", r#"{"seq":2,"text":"再快一点"}"#),
        ev(6, "user.steer", r#"{"seq":3,"text":"加日志"}"#),
        ev(7, "steer.dropped", r#"{"seqs":[2,3]}"#),
        ev(8, "turn.end", r#"{"steps":1}"#),
    ];
    let items = wal_history(&events);
    let steer_marks: Vec<(String, Option<SteerState>, bool, Option<i64>)> = items
        .iter()
        .filter_map(|it| match it {
            HistoryItem::User {
                text,
                steer: Some(bbrt_protocol::SteerMark { seq, state }),
                llm_calls,
                turn_done_at,
                ..
            } => Some((
                format!("{seq}:{text}"),
                state.clone(),
                llm_calls.is_some(),
                *turn_done_at,
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        steer_marks,
        vec![
            ("1:改用 Python".to_string(), Some(SteerState::Injected), false, None),
            ("2:再快一点".to_string(), Some(SteerState::Dropped), false, None),
            ("3:加日志".to_string(), Some(SteerState::Dropped), false, None),
        ]
    );
    // 丢弃系统行紧跟在 dropped 行之后（n=本行 seqs 数）
    let idx_dropped = items
        .iter()
        .position(|it| matches!(it, HistoryItem::SteerDropped { count: 2 }))
        .expect("应有 steerDropped 系统行");
    assert!(matches!(items[idx_dropped - 1], HistoryItem::User { .. }));
    // 普通提问不带 steer 标记
    assert!(matches!(
        items[0],
        HistoryItem::User { steer: None, .. }
    ));

    // recover()：受理后崩溃（无注入行）的补充入史，且不夹在 tool_calls 与结果之间
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(&tmp.path().join("s.db")).unwrap();
    let sid = "s-crash";
    store
        .insert_session(&bbrt_store::SessionRow {
            id: sid.into(),
            workspace_id: None,
            title: "t".into(),
            form: "workbench".into(),
            mode: "auto-edit".into(),
            model_override: None,
            status: "idle".into(),
            share_enabled: false,
            created_at: 0,
            updated_at: 0,
            ended_at: None,
            summary: None,
            conv_id: None,
            origin: None,
        })
        .unwrap();
    let rows = [
        (1, "session.start", r#"{"workspace":""}"#),
        (2, "turn.start", r#"{"text_len":2}"#),
        (3, "user.text", r#"{"text":"开始"}"#),
        (4, "assistant.done", r#"{"finish":"tool_calls","text":""}"#),
        (5, "tool.call", r#"{"call_id":"c1","tool":"read_file"}"#),
        // 补充在工具执行期间受理（tool.call 与 tool.result 之间）→ 注入行在 tool.result 后
        (6, "user.steer", r#"{"seq":1,"text":"只看 bbrt-session"}"#),
        (7, "tool.result", r#"{"call_id":"c1","summary":"ok"}"#),
        (8, "steer.injected", r#"{"seqs":[1]}"#),
        (9, "assistant.done", r#"{"finish":"stop","text":"好"}"#),
        (10, "turn.end", r#"{"steps":2}"#),
    ];
    for (seq, t, p) in rows {
        store.append_event(sid, seq, t, p).unwrap();
    }
    let rep = recover(&store, sid);
    let kinds: Vec<&str> = rep
        .history
        .iter()
        .map(|r| match r {
            Round::User { content, .. } if content.starts_with(STEER_PREFIX) => "steer",
            Round::User { .. } => "user",
            Round::Assistant { tool_calls, .. } if !tool_calls.is_empty() => "assistant+tc",
            Round::Assistant { .. } => "assistant",
            Round::Tool { .. } => "tool",
            Round::Compaction { .. } => "compaction",
        })
        .collect();
    assert_eq!(
        kinds,
        vec!["user", "assistant+tc", "tool", "steer", "assistant"],
        "补充轮须在 tool 结果之后，不夹在 assistant(tool_calls) 与结果之间"
    );

    // 受理后崩溃（无 tool.result、无注入行）：补充入史且在未决工具回填之后；dropped 的不进
    let sid2 = "s-crash2";
    store
        .insert_session(&bbrt_store::SessionRow {
            id: sid2.into(),
            workspace_id: None,
            title: "t".into(),
            form: "workbench".into(),
            mode: "auto-edit".into(),
            model_override: None,
            status: "idle".into(),
            share_enabled: false,
            created_at: 0,
            updated_at: 0,
            ended_at: None,
            summary: None,
            conv_id: None,
            origin: None,
        })
        .unwrap();
    let rows2 = [
        (1, "session.start", r#"{"workspace":""}"#),
        (2, "turn.start", r#"{"text_len":2}"#),
        (3, "user.text", r#"{"text":"开始"}"#),
        (4, "assistant.done", r#"{"finish":"tool_calls","text":""}"#),
        (5, "tool.call", r#"{"call_id":"c1","tool":"run_command"}"#),
        (6, "user.steer", r#"{"seq":1,"text":"挂着的补充"}"#),
        (7, "user.steer", r#"{"seq":2,"text":"将被丢弃"}"#),
        (8, "steer.dropped", r#"{"seqs":[2]}"#),
    ];
    for (seq, t, p) in rows2 {
        store.append_event(sid2, seq, t, p).unwrap();
    }
    let rep2 = recover(&store, sid2);
    let kinds2: Vec<String> = rep2
        .history
        .iter()
        .map(|r| match r {
            Round::User { content, .. } if content.starts_with(STEER_PREFIX) => format!("steer:{content}"),
            Round::User { content, .. } => format!("user:{content}"),
            Round::Assistant { .. } => "assistant".into(),
            Round::Tool { summary, .. } => format!("tool:{summary}"),
            Round::Compaction { .. } => "compaction".into(),
        })
        .collect();
    assert_eq!(rep2.history.len(), 4, "{kinds2:?}");
    assert!(matches!(rep2.history[2], Round::Tool { .. }), "未决工具先回填");
    let last = &rep2.history[3];
    assert!(
        matches!(last, Round::User { content, .. } if content.starts_with(STEER_PREFIX) && content.contains("挂着的补充") && !content.contains("将被丢弃")),
        "残留补充入史在未决工具之后，dropped 的不进: {last:?}"
    );
}

/// ⑨ compaction 的 latest_user_anchor 取到补充轮（不带 HARNESS_NOTE_PREFIX）
#[test]
fn latest_user_anchor_picks_steer_round() {
    let h = vec![
        Round::User {
            content: "原始请求".into(),
            attachments: vec![],
        },
        Round::Assistant {
            content: "好".into(),
            tool_calls: vec![],
            thinking: String::new(),
        },
        Round::User {
            content: format!("{STEER_PREFIX}\n只跑 bbrt-session 的测试"),
            attachments: vec![],
        },
    ];
    assert_eq!(
        bbrt_context::latest_user_anchor(&h),
        format!("{STEER_PREFIX}\n只跑 bbrt-session 的测试")
    );
}

/// 复活会话序号续接：WAL 已有 user.steer 最大 seq=5 → 新补充从 6 起
#[test]
fn revived_session_continues_steer_seq_from_wal() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Mutex::new(
        Store::open(&tmp.path().join("s.db")).unwrap(),
    ));
    let sid = "s-seq";
    {
        let s = store.lock().unwrap();
        s.insert_session(&bbrt_store::SessionRow {
            id: sid.into(),
            workspace_id: None,
            title: "t".into(),
            form: "workbench".into(),
            mode: "auto-edit".into(),
            model_override: None,
            status: "idle".into(),
            share_enabled: false,
            created_at: 0,
            updated_at: 0,
            ended_at: None,
            summary: None,
            conv_id: None,
            origin: None,
        })
        .unwrap();
        s.append_event(sid, 1, "session.start", "{}").unwrap();
        s.append_event(sid, 2, "user.steer", r#"{"seq":5,"text":"上次的"}"#).unwrap();
    }
    let model = HookModel::new(vec![text("一"), text("二")]);
    let log = Arc::new(CaptureLog::default());
    let sink = Arc::new(CollectSink::default());
    let mut d = deps(
        model.clone(),
        Arc::new(FakeTools {
            execute_delay: Duration::ZERO,
            executed: Mutex::new(vec![]),
        }),
        log.clone(),
        sink.clone(),
    );
    d.wal = store.clone();
    let mgr = Arc::new(SessionManager::new(d, Some(store.clone())));
    let mut p = params();
    p.restored = Some(bbrt_session::recovery::recover(&store.lock().unwrap(), sid));
    mgr.start(sid.into(), p).unwrap();
    let m = mgr.clone();
    model.before_call(move || {
        assert_eq!(m.steer(sid, "新的", &[]).unwrap(), SteerOutcome::Accepted(6));
    });
    mgr.run_turn(sid, "开始", None).unwrap();
    let seqs: Vec<u64> = store
        .lock()
        .unwrap()
        .events_after(sid, 0, 100)
        .unwrap()
        .iter()
        .filter(|e| e.type_ == "user.steer")
        .filter_map(|e| serde_json::from_str::<serde_json::Value>(&e.payload).ok()?.get("seq")?.as_u64())
        .collect();
    assert_eq!(seqs, vec![5, 6], "新补充 seq 从 WAL 最大值续接");
    let _ = (log, sink);
}

/// raw runner（无 manager）同样在步界 drain 自己的队列：直接 push SteerQueue
#[test]
fn raw_runner_drains_its_own_queue() {
    let model = HookModel::new(vec![tool_call_msg(), text("二")]);
    let tools = Arc::new(FakeTools {
        execute_delay: Duration::ZERO,
        executed: Mutex::new(vec![]),
    });
    let log = Arc::new(CaptureLog::default());
    let sink = Arc::new(CollectSink::default());
    let d = deps(model.clone(), tools, log, sink);
    let mut runner = SessionRunner::new("s-raw".into(), "/w".into(), PermissionMode::AutoEdit, None);
    // 回合开始前先入队（模拟运行中受理）：第一步即注入
    assert_eq!(runner.steer_q.push("先看 README".into(), vec![]), Some(0));
    runner.run_turn("开始", &d, None);
    let (role, content) = model.last_msg(0);
    assert_eq!(role, "user");
    assert!(content.starts_with(STEER_PREFIX) && content.contains("先看 README"), "{content}");
}
