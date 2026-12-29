//! 未决门控跨重启（2026-12-24）：WAL 里挂着 clarify.request / permission.request
//! 的会话在应用重启后——
//! ① 卡片重新推给宿主、会话状态停在 waiting_*（不再是「重启后卡片消失、会话变空闲」）
//! ② 用户作答 → 回答补成那个工具调用的结果 → 同一回合续跑（模型看得到自己的提问与回答）
//! ③ 用户不回答直接发新消息 → 旧门控按 cancelled 收口，历史补上工具结果（不留悬空调用）

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bbrt_aigw::{ChatClient, ChatMessage, ChatRequest, FinishReason, StreamEvent, ToolCallMsg, ToolSpec, Usage};
use bbrt_context::BudgetConfig;
use bbrt_sec::gate::PermissionMode;
use bbrt_sec::memory::GrantScope;

use bbrt_session::events::{SessionEvent, SessionSink};
use bbrt_session::executor::{CheckOutcome, ToolExecutor, ToolInvocation, ToolOutcome};
use bbrt_session::loop_runner::{EventLog, LoopDeps};
use bbrt_session::manager::SessionManager;
use bbrt_session::manager::StartParams;
use bbrt_session::recovery::recover;
use bbrt_store::Store;

#[derive(Default)]
struct CollectSink(Mutex<Vec<SessionEvent>>);
impl SessionSink for CollectSink {
    fn emit(&self, evt: SessionEvent) {
        self.0.lock().unwrap().push(evt);
    }
}
fn events_of(sink: &CollectSink) -> Vec<SessionEvent> {
    sink.0.lock().unwrap().clone()
}

/// 记录 WAL 行（不落库：恢复用真实 Store 预写，续跑只断言写了什么）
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

/// 假模型：每次调用记下请求消息，回一段收尾文本
struct RecordModel {
    calls: AtomicUsize,
    seen: Mutex<Vec<Vec<ChatMessage>>>,
}
impl ChatClient for RecordModel {
    fn chat(
        &self,
        req: &ChatRequest,
    ) -> Result<
        Box<dyn Iterator<Item = Result<StreamEvent, bbrt_aigw::AigwError>> + Send>,
        bbrt_aigw::AigwError,
    > {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.seen.lock().unwrap().push(req.messages.clone());
        let events: Vec<Result<StreamEvent, bbrt_aigw::AigwError>> = vec![
            Ok(StreamEvent::TextDelta {
                text: "按你选的办。".into(),
            }),
            Ok(StreamEvent::Done {
                finish: FinishReason::Stop,
                usage: Usage {
                    prompt_tokens: 10,
                    completion_tokens: 5,
                    cached_tokens: None,
                },
                model: None,
            }),
        ];
        Ok(Box::new(events.into_iter()))
    }
}

struct FakeTools;
impl ToolExecutor for FakeTools {
    fn check(&self, _mode: PermissionMode, _call: &ToolInvocation) -> CheckOutcome {
        CheckOutcome::Allow {
            source: "matrix".into(),
        }
    }
    fn execute(&self, _mode: PermissionMode, _call: &ToolInvocation) -> ToolOutcome {
        ToolOutcome::Ok {
            summary: "ok".into(),
            truncated: false,
            exit_code: Some(0),
            duration_ms: 1,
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
    fn tool_specs(&self) -> Vec<ToolSpec> {
        vec![
            ToolSpec {
                name: "ask_user".into(),
                description: "提问".into(),
                input_schema: serde_json::json!({"type":"object"}),
            },
            ToolSpec {
                name: "run_command".into(),
                description: "跑命令".into(),
                input_schema: serde_json::json!({"type":"object"}),
            },
        ]
    }
}

fn wal(store: &Store, sid: &str, seq: i64, t: &str, payload: &str) {
    store.append_event(sid, seq, t, payload).unwrap();
}

fn row(id: &str) -> bbrt_store::SessionRow {
    bbrt_store::SessionRow {
        id: id.into(),
        workspace_id: None,
        title: "t".into(),
        form: "workbench".into(),
        mode: "ask".into(),
        model_override: None,
        status: "idle".into(),
        share_enabled: false,
        created_at: 0,
        updated_at: 0,
        ended_at: None,
        summary: None,
        conv_id: None,
        origin: None,
    }
}

fn deps(
    model: Arc<RecordModel>,
    sink: Arc<CollectSink>,
    log: Arc<CaptureLog>,
) -> LoopDeps {
    LoopDeps {
        model,
        tools: Arc::new(FakeTools),
        memory: None,
        wal: log,
        sink,
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig::default(),
        hooks: bbrt_session::hooks::HookSys::offline(),
    }
}

/// 预写 WAL：一个回合里调 ask_user 后崩溃（clarify.request 无 resolved、无 turn.end）
fn seed_pending_clarify(store: &Store, sid: &str) {
    store.insert_session(&row(sid)).unwrap();
    wal(store, sid, 1, "session.start", r#"{"workspace":""}"#);
    wal(store, sid, 2, "turn.start", r#"{"text_len":6}"#);
    wal(store, sid, 3, "user.text", "你帮我选一个方案");
    wal(
        store,
        sid,
        4,
        "assistant.done",
        r#"{"text_len":0,"finish":"tool_calls"}"#,
    );
    wal(
        store,
        sid,
        5,
        "tool.call",
        r#"{"call_id":"c1","tool":"ask_user","args":"{\"question\":\"选哪个\"}"}"#,
    );
    wal(
        store,
        sid,
        6,
        "clarify.request",
        r#"{"question_id":"q-c1","call_id":"c1","question":"选哪个？","header":"选择","options_json":"[{\"label\":\"A\"},{\"label\":\"B\"}]","multi_select":false}"#,
    );
}

#[test]
fn restored_clarify_card_resent_and_answer_continues_same_turn() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(&tmp.path().join("t.db")).unwrap();
    let sid = "sess-g1";
    seed_pending_clarify(&store, sid);
    let rep = recover(&store, sid);
    let gate = rep.pending_gate.as_ref().expect("恢复出未决提问");
    assert_eq!(gate.kind, "clarify");
    assert_eq!(gate.id, "q-c1");
    assert_eq!(gate.call_id, "c1");

    let sink = Arc::new(CollectSink::default());
    let log = Arc::new(CaptureLog::default());
    let model = Arc::new(RecordModel {
        calls: AtomicUsize::new(0),
        seen: Mutex::new(vec![]),
    });
    let mgr = Arc::new(SessionManager::new(
        deps(model.clone(), sink.clone(), log.clone()),
        None,
    ));
    mgr.start(
        sid.into(),
        StartParams {
            workspace: String::new(),
            mode: PermissionMode::Ask,
            model_override: None,
            title: "t".into(),
            restored: Some(rep),
            unattended: false,
            scene: Default::default(),
            display_name: None,
        },
    )
    .unwrap();

    // ① 恢复即把提问卡重发给前端 + 状态 waiting_clarify
    let evs = events_of(&sink);
    assert!(
        evs.iter().any(|e| matches!(e, SessionEvent::ClarifyRequest { question_id, question, .. }
            if question_id == "q-c1" && question == "选哪个？")),
        "恢复应重发 ClarifyRequest（带原问题），实际：{evs:?}"
    );
    assert!(evs.iter().any(|e| matches!(e, SessionEvent::StateChanged { state, .. } if state == "waiting_clarify")));

    // ② 用户回答 → 补工具结果并续跑同一回合
    let handled = mgr
        .answer_restored_gate(sid, "clarify", "q-c1", "用户回答：A".into(), "answered")
        .unwrap();
    assert!(handled, "应命中恢复出的门控");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while model.calls.load(Ordering::SeqCst) == 0 {
        assert!(std::time::Instant::now() < deadline, "5s 内续跑应调到模型");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    // 等本回合收口（状态回 idle）
    while !events_of(&sink)
        .iter()
        .any(|e| matches!(e, SessionEvent::StateChanged { state, .. } if state == "idle"))
    {
        assert!(std::time::Instant::now() < deadline, "5s 内续跑应正常收口");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    // 模型看到的是「assistant 的 ask_user 调用 + 用户回答作为它的工具结果」
    let seen = model.seen.lock().unwrap();
    let msgs = seen.last().unwrap();
    let tool_msg = msgs
        .iter()
        .find(|m| m.role == "tool")
        .expect("续跑的请求里应有工具结果消息");
    assert_eq!(tool_msg.tool_call_id.as_deref(), Some("c1"));
    assert!(
        format!("{:?}", tool_msg.content).contains("用户回答：A"),
        "工具结果应是用户回答：{:?}",
        tool_msg.content
    );
    let assistant = msgs
        .iter()
        .find(|m| m.role == "assistant" && !m.tool_calls.is_empty())
        .expect("历史里应有带 ask_user 调用的 assistant 轮");
    assert!(assistant.tool_calls.iter().any(|t: &ToolCallMsg| t.id == "c1" && t.name == "ask_user"));
    drop(seen);

    // WAL：落定行 + 工具结果行（回放层面闭环）
    assert!(!rows_of(&log, "clarify.resolved").is_empty(), "应写 clarify.resolved");
    let trs = rows_of(&log, "tool.result");
    assert!(
        trs.iter().any(|p| p.contains("c1") && p.contains("用户回答：A")),
        "应把回答写成 tool.result：{trs:?}"
    );
}

#[test]
fn restored_clarify_answer_persists_status_back_to_idle() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Mutex::new(Store::open(&tmp.path().join("t.db")).unwrap()));
    let sid = "sess-g4";
    seed_pending_clarify(&store.lock().unwrap(), sid);
    let rep = recover(&store.lock().unwrap(), sid);

    let sink = Arc::new(CollectSink::default());
    let log = Arc::new(CaptureLog::default());
    let model = Arc::new(RecordModel {
        calls: AtomicUsize::new(0),
        seen: Mutex::new(vec![]),
    });
    let mgr = Arc::new(SessionManager::new(
        deps(model.clone(), sink.clone(), log.clone()),
        Some(store.clone()),
    ));
    mgr.start(
        sid.into(),
        StartParams {
            workspace: String::new(),
            mode: PermissionMode::Ask,
            model_override: None,
            title: "t".into(),
            restored: Some(rep),
            unattended: false,
            scene: Default::default(),
            display_name: None,
        },
    )
    .unwrap();

    // ① 恢复即把行状态写成 waiting_clarify（未决提问跨重启展示「等你回答」）
    assert_eq!(
        store.lock().unwrap().get_session(sid).unwrap().unwrap().status,
        "waiting_clarify",
        "恢复路径应把行状态写成 waiting_clarify"
    );

    // ② 作答 → 续跑收口 → 行状态落库回 idle（不再停在 waiting_*）
    let handled = mgr
        .answer_restored_gate(sid, "clarify", "q-c1", "用户回答：A".into(), "answered")
        .unwrap();
    assert!(handled);

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let st = store.lock().unwrap().get_session(sid).unwrap().unwrap().status;
        if st == "idle" {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "续跑收口后行状态应落库回 idle，实际：{st}"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[test]
fn new_message_instead_of_answer_cancels_restored_gate() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(&tmp.path().join("t.db")).unwrap();
    let sid = "sess-g2";
    seed_pending_clarify(&store, sid);
    let rep = recover(&store, sid);

    let sink = Arc::new(CollectSink::default());
    let log = Arc::new(CaptureLog::default());
    let model = Arc::new(RecordModel {
        calls: AtomicUsize::new(0),
        seen: Mutex::new(vec![]),
    });
    let mgr = Arc::new(SessionManager::new(
        deps(model.clone(), sink.clone(), log.clone()),
        None,
    ));
    mgr.start(
        sid.into(),
        StartParams {
            workspace: String::new(),
            mode: PermissionMode::Ask,
            model_override: None,
            title: "t".into(),
            restored: Some(rep),
            unattended: false,
            scene: Default::default(),
            display_name: None,
        },
    )
    .unwrap();

    // 用户不回答那张卡，直接发新消息
    mgr.run_turn(sid, "算了不用选了", None).unwrap();

    // 旧卡按 cancelled 收口（前端撕掉），历史补一条工具结果（不留悬空调用）
    let evs = events_of(&sink);
    assert!(evs.iter().any(|e| matches!(e, SessionEvent::ClarifyResolved { question_id, decision, .. }
        if question_id == "q-c1" && decision == "cancelled")), "旧卡应 cancelled");
    let seen = model.seen.lock().unwrap();
    let msgs = seen.last().unwrap();
    let tool_msg = msgs.iter().find(|m| m.role == "tool").expect("应补上未回答的工具结果");
    assert_eq!(tool_msg.tool_call_id.as_deref(), Some("c1"));
    assert!(format!("{:?}", tool_msg.content).contains("未回答"));
}

#[test]
fn restored_permission_deny_is_recorded_as_tool_result() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(&tmp.path().join("t.db")).unwrap();
    let sid = "sess-g3";
    store.insert_session(&row(sid)).unwrap();
    wal(&store, sid, 1, "session.start", r#"{"workspace":""}"#);
    wal(&store, sid, 2, "turn.start", r#"{"text_len":4}"#);
    wal(&store, sid, 3, "user.text", "跑个命令");
    wal(
        &store,
        sid,
        4,
        "assistant.done",
        r#"{"text_len":0,"finish":"tool_calls"}"#,
    );
    wal(
        &store,
        sid,
        5,
        "tool.call",
        r#"{"call_id":"c1","tool":"run_command","args":"{\"command\":\"rm x\"}"}"#,
    );
    wal(
        &store,
        sid,
        6,
        "permission.request",
        r#"{"request_id":"pr-c1","call_id":"c1","tool":"run_command","risk":"high","args_masked":"rm x","reason":"删文件","preview_kind":"command","preview":"rm x","options":["once","session"]}"#,
    );
    let rep = recover(&store, sid);
    assert_eq!(rep.final_state, bbrt_session::state::SessionState::WaitingPermission);

    let sink = Arc::new(CollectSink::default());
    let log = Arc::new(CaptureLog::default());
    let model = Arc::new(RecordModel {
        calls: AtomicUsize::new(0),
        seen: Mutex::new(vec![]),
    });
    let mgr = Arc::new(SessionManager::new(
        deps(model.clone(), sink.clone(), log.clone()),
        None,
    ));
    mgr.start(
        sid.into(),
        StartParams {
            workspace: String::new(),
            mode: PermissionMode::Ask,
            model_override: None,
            title: "t".into(),
            restored: Some(rep),
            unattended: false,
            scene: Default::default(),
            display_name: None,
        },
    )
    .unwrap();

    // ① 审批卡重发给前端（带原工具与预览）
    let evs = events_of(&sink);
    assert!(
        evs.iter().any(|e| matches!(e, SessionEvent::PermissionRequest { request_id, tool, .. }
            if request_id == "pr-c1" && tool == "run_command")),
        "恢复应重发 PermissionRequest，实际：{evs:?}"
    );

    // ② 拒绝 → 工具结果是「用户拒绝」，同一回合续跑
    assert!(mgr
        .answer_restored_gate(sid, "permission", "pr-c1", "用户拒绝或会话中断".into(), "deny")
        .unwrap());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while model.calls.load(Ordering::SeqCst) == 0 {
        assert!(std::time::Instant::now() < deadline, "5s 内续跑应调到模型");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let seen = model.seen.lock().unwrap();
    let msgs = seen.last().unwrap();
    let tool_msg = msgs.iter().find(|m| m.role == "tool").expect("应有工具结果");
    assert_eq!(tool_msg.tool_call_id.as_deref(), Some("c1"));
    assert!(format!("{:?}", tool_msg.content).contains("用户拒绝"));
}
