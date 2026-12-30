//! 核心循环测试：假模型 + 假工具 + 收集 sink 全链路验证（08 §4.1 / D11 §6）。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bbrt_aigw::{
    ChatClient, ChatMessage, ChatRequest, FinishReason, StreamEvent, ToolCallMsg, ToolSpec, Usage,
};
use bbrt_context::{BudgetConfig, Round, Summarizer, SummaryInput};
use bbrt_memory::MemoryEngine;
use bbrt_sec::gate::PermissionMode;
use bbrt_sec::memory::GrantScope;

use bbrt_session::events::{SessionEvent, SessionSink};
use bbrt_session::executor::{
    CheckOutcome, ToolExecutor, ToolInvocation, ToolOutcome, ToolPreview,
};
use bbrt_session::loop_runner::{
    ClarifyAnswer, EventLog, LoopDeps, NoopEventLog, PermissionDecision, PermissionResponse, Scene,
    SessionRunner, TurnStop, MAX_STEPS,
};
use bbrt_session::manager::{SessionManager, StartParams};

/// 收集 sink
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

/// 假模型：按调用次数出剧本（0=工具调用轮，其余=纯文本收尾）
struct FakeModel {
    calls: AtomicUsize,
    tool_name: Option<String>,
}
impl ChatClient for FakeModel {
    fn chat(
        &self,
        _req: &ChatRequest,
    ) -> Result<
        Box<dyn Iterator<Item = Result<StreamEvent, bbrt_aigw::AigwError>> + Send>,
        bbrt_aigw::AigwError,
    > {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        let events: Vec<Result<StreamEvent, bbrt_aigw::AigwError>> =
            if n == 0 && self.tool_name.is_some() {
                vec![
                    Ok(StreamEvent::TextDelta {
                        text: "我先看一下文件。".into(),
                    }),
                    Ok(StreamEvent::ToolCallBegin {
                        index: 0,
                        id: "call-1".into(),
                        name: self.tool_name.clone().unwrap(),
                    }),
                    Ok(StreamEvent::ToolCallDelta {
                        index: 0,
                        args_delta: "{\"path\":\"foo.txt\"}".into(),
                    }),
                    Ok(StreamEvent::Done {
                        finish: FinishReason::ToolCalls,
                        usage: Usage {
                            prompt_tokens: 100,
                            completion_tokens: 20,
                            cached_tokens: None,
                        },
                        model: None,
                    }),
                ]
            } else {
                vec![
                    Ok(StreamEvent::TextDelta {
                        text: "完成了。".into(),
                    }),
                    Ok(StreamEvent::Done {
                        finish: FinishReason::Stop,
                        usage: Usage {
                            prompt_tokens: 120,
                            completion_tokens: 8,
                            cached_tokens: None,
                        },
                        model: None,
                    }),
                ]
            };
        Ok(Box::new(events.into_iter()))
    }
}

/// 假工具执行器：check 行为可脚本化
struct FakeTools {
    confirm: bool,
    executed: Mutex<Vec<String>>,
    fail: bool,
}
impl ToolExecutor for FakeTools {
    fn check(&self, _mode: PermissionMode, call: &ToolInvocation) -> CheckOutcome {
        if self.confirm {
            CheckOutcome::NeedConfirm {
                reason: "任意命令需确认".into(),
                preview: ToolPreview {
                    kind: "command".into(),
                    content: format!("cat {}", call.args_json),
                },
                options: vec!["once".into(), "session".into(), "permanent".into()],
                // 本组测试不覆盖 danger 双确认路径（普通 Confirm 语义）
                double_confirm: false,
            }
        } else {
            CheckOutcome::Allow {
                source: "matrix".into(),
            }
        }
    }
    fn execute(&self, _mode: PermissionMode, call: &ToolInvocation) -> ToolOutcome {
        self.executed.lock().unwrap().push(call.name.clone());
        if self.fail {
            ToolOutcome::Blocked {
                code: 8021,
                summary: "危险命令".into(),
            }
        } else {
            ToolOutcome::Ok {
                summary: "文件内容：hello".into(),
                truncated: false,
                exit_code: Some(0),
                duration_ms: 12,
            }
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
                name: "read_file".into(),
                description: "读文件".into(),
                input_schema: serde_json::json!({"type":"object"}),
            },
            // D35：无人值守工具面过滤断言用（ask_user 无执行体，主循环按名拦截）
            ToolSpec {
                name: "ask_user".into(),
                description: "提问".into(),
                input_schema: serde_json::json!({"type":"object"}),
            },
        ]
    }
}

fn deps<M: bbrt_aigw::ChatClient + 'static>(
    model: Arc<M>,
    tools: Arc<FakeTools>,
    sink: Arc<CollectSink>,
    memory: Option<Arc<MemoryEngine>>,
) -> LoopDeps {
    LoopDeps {
        model,
        tools,
        memory,
        wal: Arc::new(NoopEventLog),
        sink,
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig::default(),
        hooks: bbrt_session::hooks::HookSys::offline(),
    }
}

fn test_memory(dir: &std::path::Path) -> Arc<MemoryEngine> {
    Arc::new(MemoryEngine::open(dir, Arc::new(bbrt_memory::SystemClock)).unwrap())
}

#[test]
fn happy_path_tool_call_then_answer() {
    let sink = Arc::new(CollectSink::default());
    let model = Arc::new(FakeModel {
        calls: AtomicUsize::new(0),
        tool_name: Some("read_file".into()),
    });
    let tools = Arc::new(FakeTools {
        confirm: false,
        executed: Mutex::new(vec![]),
        fail: false,
    });
    let d = deps(model.clone(), tools.clone(), sink.clone(), None);

    let mut runner = SessionRunner::new("s-1".into(), "/tmp/ws".into(), PermissionMode::Ask, None);
    let report = runner.run_turn("读一下 foo.txt", &d, None);

    assert_eq!(report.steps, 2); // 工具轮 + 收尾轮
    assert_eq!(report.tool_calls, 1);
    assert!(!report.paused);
    assert_eq!(
        *tools.executed.lock().unwrap(),
        vec!["read_file".to_string()]
    );
    let evs = events_of(sink.as_ref());
    // 事件顺序关键断言：StateChanged(running) → StreamDelta → ToolCall → ToolResult → StreamDone → StateChanged(idle)
    let kinds: Vec<String> = evs.iter().map(kind_of).collect();
    assert!(kinds.contains(&"tool_call".into()));
    assert!(kinds.contains(&"tool_result".into()));
    let idx = |k: &str| kinds.iter().position(|x| x == k).unwrap();
    // stream.done 每轮模型各一次（工具轮的 done 先于 tool.call）——只保证工具序与轮数
    assert!(idx("tool_call") < idx("tool_result"));
    assert_eq!(kinds.iter().filter(|k| *k == "stream_done").count(), 2);
    // 结尾 idle
    assert!(
        matches!(evs.last(), Some(SessionEvent::StateChanged { state, .. }) if state == "idle")
    );
    // 两次模型调用
    assert_eq!(model.calls.load(Ordering::SeqCst), 2);
}

fn kind_of(e: &SessionEvent) -> String {
    serde_json::to_value(e)
        .ok()
        .and_then(|v| v.get("type").cloned())
        .and_then(|t| t.as_str().map(String::from))
        .unwrap_or_default()
}

/// 事件流里的 session.state 序列（状态迁移回归用；只取 StateChanged 的 state 值）
fn states_of(evs: &[SessionEvent]) -> Vec<String> {
    evs.iter()
        .filter_map(|e| match e {
            SessionEvent::StateChanged { state, .. } => Some(state.clone()),
            _ => None,
        })
        .collect()
}

/// 断言 session.state 序列按序完全一致（防「只改内部态不发事件」回归）
fn assert_states_in_order(evs: &[SessionEvent], expected: &[&str]) {
    let got = states_of(evs);
    let want: Vec<String> = expected.iter().map(|s| s.to_string()).collect();
    assert_eq!(got, want, "session.state 迁移序列不符");
}

#[test]
fn permission_allow_executes_and_denies_blocks() {
    let sink = Arc::new(CollectSink::default());
    let model = Arc::new(FakeModel {
        calls: AtomicUsize::new(0),
        tool_name: Some("run_command".into()),
    });
    let tools = Arc::new(FakeTools {
        confirm: true,
        executed: Mutex::new(vec![]),
        fail: false,
    });
    let d = deps(model, tools.clone(), sink.clone(), None);

    let mut runner = SessionRunner::new("s-2".into(), "/tmp/ws".into(), PermissionMode::Ask, None);
    let tx = runner.permission_sender();
    // 后台线程扮演宿主：收到请求即允许
    let tx2 = tx.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        let _ = tx2.send(PermissionResponse {
            request_id: "pr-call-1".into(),
            decision: PermissionDecision::Allow,
            scope: GrantScope::Session,
            edited: Some("{\"cmd\":\"echo hi\"}".into()),
        });
    });
    let report = runner.run_turn("跑个命令", &d, None);
    assert_eq!(report.tool_calls, 1);
    assert_eq!(
        *tools.executed.lock().unwrap(),
        vec!["run_command".to_string()]
    );
    let evs = events_of(sink.as_ref());
    assert!(evs.iter().any(
        |e| matches!(e, SessionEvent::PermissionRequest { tool, .. } if tool == "run_command")
    ));
    assert!(evs.iter().any(
        |e| matches!(e, SessionEvent::PermissionResolved { decision, .. } if decision == "allow")
    ));
    // 状态迁移事件（2026-12-10 用户报修「会话列表不显示需要审批」）：进入
    // waiting_permission 与批准后回 running 都须上行——列表/壳缓存只认 session.state
    assert_states_in_order(
        &evs,
        &["running", "waiting_permission", "running", "idle"],
    );

    // 拒绝路径：重跑一单，宿主回 deny
    let sink2 = Arc::new(CollectSink::default());
    let model2 = Arc::new(FakeModel {
        calls: AtomicUsize::new(0),
        tool_name: Some("run_command".into()),
    });
    let tools2 = Arc::new(FakeTools {
        confirm: true,
        executed: Mutex::new(vec![]),
        fail: false,
    });
    let d2 = deps(model2, tools2.clone(), sink2.clone(), None);
    let mut r2 = SessionRunner::new("s-2b".into(), "/tmp/ws".into(), PermissionMode::Ask, None);
    let tx = r2.permission_sender();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        let _ = tx.send(PermissionResponse {
            request_id: "pr-call-1".into(),
            decision: PermissionDecision::Deny,
            scope: GrantScope::Once,
            edited: None,
        });
    });
    let rep2 = r2.run_turn("再跑一个", &d2, None);
    assert_eq!(tools2.executed.lock().unwrap().len(), 0, "拒绝后不执行");
    assert_eq!(rep2.tool_calls, 1);
    assert_states_in_order(
        &events_of(sink2.as_ref()),
        &["running", "waiting_permission", "running", "idle"],
    );
}

/// D20 假模型：0=ask_user 工具调用轮（args 可脚本化，缺省合法提问），其余=纯文本收尾
struct FakeClarifyModel {
    calls: AtomicUsize,
    ask_args: String,
}
impl ChatClient for FakeClarifyModel {
    fn chat(
        &self,
        _req: &ChatRequest,
    ) -> Result<
        Box<dyn Iterator<Item = Result<StreamEvent, bbrt_aigw::AigwError>> + Send>,
        bbrt_aigw::AigwError,
    > {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        let events: Vec<Result<StreamEvent, bbrt_aigw::AigwError>> = if n == 0 {
            vec![
                Ok(StreamEvent::TextDelta {
                    text: "我先问一下用户。".into(),
                }),
                Ok(StreamEvent::ToolCallBegin {
                    index: 0,
                    id: "call-1".into(),
                    name: "ask_user".into(),
                }),
                Ok(StreamEvent::ToolCallDelta {
                    index: 0,
                    args_delta: self.ask_args.clone(),
                }),
                Ok(StreamEvent::Done {
                    finish: FinishReason::ToolCalls,
                    usage: Usage {
                        prompt_tokens: 100,
                        completion_tokens: 20,
                        cached_tokens: None,
                    },
                    model: None,
                }),
            ]
        } else {
            vec![
                Ok(StreamEvent::TextDelta {
                    text: "按你的选择继续。".into(),
                }),
                Ok(StreamEvent::Done {
                    finish: FinishReason::Stop,
                    usage: Usage {
                        prompt_tokens: 120,
                        completion_tokens: 8,
                        cached_tokens: None,
                    },
                    model: None,
                }),
            ]
        };
        Ok(Box::new(events.into_iter()))
    }
}

const GOOD_ASK_ARGS: &str = r#"{"question":"用哪种方式修复？","header":"修复方式","options":[{"label":"方案A","description":"保守"},{"label":"方案B","description":"激进"}],"multi_select":false}"#;

#[test]
fn clarify_answered_continues_turn() {
    let sink = Arc::new(CollectSink::default());
    let model = Arc::new(FakeClarifyModel {
        calls: AtomicUsize::new(0),
        ask_args: GOOD_ASK_ARGS.into(),
    });
    let tools = Arc::new(FakeTools {
        confirm: false,
        executed: Mutex::new(vec![]),
        fail: false,
    });
    let d = deps(model, tools.clone(), sink.clone(), None);
    let mut runner =
        SessionRunner::new("s-cl1".into(), "/tmp/ws".into(), PermissionMode::Ask, None);
    let tx = runner.clarify_sender();
    // 后台扮演宿主：300ms 后回答「方案A」+自由补充
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        let _ = tx.send(ClarifyAnswer {
            question_id: "q-call-1".into(),
            answers: vec!["方案A".into()],
            free_text: Some("注意兼容旧配置".into()),
        });
    });
    let report = runner.run_turn("修一下", &d, None);
    assert_eq!(report.tool_calls, 1);
    assert_eq!(
        tools.executed.lock().unwrap().len(),
        0,
        "ask_user 不走 pipeline"
    );
    let evs = events_of(sink.as_ref());
    assert!(evs.iter().any(|e| matches!(
        e,
        SessionEvent::ClarifyRequest { question, multi_select, .. }
            if question == "用哪种方式修复？" && !*multi_select
    )));
    // 状态迁移事件（2026-12-10）：进入 waiting_clarify 与回答后回 running 须上行
    assert_states_in_order(&evs, &["running", "waiting_clarify", "running", "idle"]);
    assert!(evs.iter().any(|e| matches!(
        e,
        SessionEvent::ClarifyResolved { decision, answers, .. }
            if decision == "answered" && answers.contains("方案A") && answers.contains("兼容旧配置")
    )));
    // 回答作为工具结果回给模型（下一轮模型可见）
    assert!(evs.iter().any(|e| matches!(
        e,
        SessionEvent::ToolResult { summary, .. } if summary.contains("方案A")
    )));
}

#[test]
fn clarify_free_text_only_without_options() {
    // 2026-12-30 用户报修「选项都不想选」：一个选项不选、只写补充说明也走得通，
    // summary 不出前导「；」
    let sink = Arc::new(CollectSink::default());
    let model = Arc::new(FakeClarifyModel {
        calls: AtomicUsize::new(0),
        ask_args: GOOD_ASK_ARGS.into(),
    });
    let tools = Arc::new(FakeTools {
        confirm: false,
        executed: Mutex::new(vec![]),
        fail: false,
    });
    let d = deps(model, tools, sink.clone(), None);
    let mut runner =
        SessionRunner::new("s-cl2".into(), "/tmp/ws".into(), PermissionMode::Ask, None);
    let tx = runner.clarify_sender();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        let _ = tx.send(ClarifyAnswer {
            question_id: "q-call-1".into(),
            answers: vec![],
            free_text: Some("两个方案都不要，直接换成配置开关".into()),
        });
    });
    let report = runner.run_turn("修一下", &d, None);
    assert_eq!(report.tool_calls, 1);
    let evs = events_of(sink.as_ref());
    assert!(evs.iter().any(|e| matches!(
        e,
        SessionEvent::ClarifyResolved { decision, answers, .. }
            if decision == "answered"
                && answers == "补充：两个方案都不要，直接换成配置开关"
    )));
    // 工具结果回给模型同样干净（无前导「；」）
    assert!(evs.iter().any(|e| matches!(
        e,
        SessionEvent::ToolResult { summary, .. }
            if summary == "用户回答：补充：两个方案都不要，直接换成配置开关"
    )));
}

#[test]
fn clarify_interrupt_cancels() {
    let sink = Arc::new(CollectSink::default());
    let model = Arc::new(FakeClarifyModel {
        calls: AtomicUsize::new(0),
        ask_args: GOOD_ASK_ARGS.into(),
    });
    let tools = Arc::new(FakeTools {
        confirm: false,
        executed: Mutex::new(vec![]),
        fail: false,
    });
    let d = deps(model, tools.clone(), sink.clone(), None);
    let mut runner =
        SessionRunner::new("s-cl2".into(), "/tmp/ws".into(), PermissionMode::Ask, None);
    // 后台 300ms 后置中断旗标（提问等待 1s 轮询感知 → cancelled 收口）
    let flag = runner.interrupted.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        flag.store(true, Ordering::SeqCst);
    });
    let report = runner.run_turn("问了又停", &d, None);
    assert!(report.interrupted, "用户中断收口");
    assert!(events_of(sink.as_ref()).iter().any(|e| matches!(
        e,
        SessionEvent::ClarifyResolved { decision, .. } if decision == "cancelled"
    )));
    // 中断也是离开 waiting_clarify 的出口：须上行回 running（随后回合按中断收口）
    assert_states_in_order(
        &events_of(sink.as_ref()),
        &["running", "waiting_clarify", "running", "idle"],
    );
}

#[test]
fn clarify_bad_args_blocked_no_request() {
    let sink = Arc::new(CollectSink::default());
    let model = Arc::new(FakeClarifyModel {
        calls: AtomicUsize::new(0),
        ask_args: r#"{"question":"缺选项"}"#.into(), // options<2 → 9001
    });
    let tools = Arc::new(FakeTools {
        confirm: false,
        executed: Mutex::new(vec![]),
        fail: false,
    });
    let d = deps(model, tools.clone(), sink.clone(), None);
    let mut runner =
        SessionRunner::new("s-cl3".into(), "/tmp/ws".into(), PermissionMode::Ask, None);
    let report = runner.run_turn("坏参数", &d, None);
    assert_eq!(report.tool_calls, 1);
    let evs = events_of(sink.as_ref());
    assert!(
        !evs.iter()
            .any(|e| matches!(e, SessionEvent::ClarifyRequest { .. })),
        "参数非法不发提问卡"
    );
    assert!(evs.iter().any(|e| matches!(
        e,
        SessionEvent::ToolResult {
            blocked_code: Some(9001),
            ..
        }
    )));
}

/// 审批不超时（2026-11-25 拍板：审批不会发生过期，超时=拒绝机制整链退役）：
/// 无人应答期间不产生任何 resolved 事件（含 timeout）、不执行工具；应答
/// 迟到也照常放行——等待由用户 allow/deny/中断收口
#[test]
fn permission_waits_indefinitely_until_response() {
    let sink = Arc::new(CollectSink::default());
    let model = Arc::new(FakeModel {
        calls: AtomicUsize::new(0),
        tool_name: Some("run_command".into()),
    });
    let tools = Arc::new(FakeTools {
        confirm: true,
        executed: Mutex::new(vec![]),
        fail: false,
    });
    let d = deps(model, tools.clone(), sink.clone(), None);
    let mut runner = SessionRunner::new("s-3".into(), "/tmp/ws".into(), PermissionMode::Ask, None);
    let tx = runner.permission_sender();
    let turn = std::thread::spawn(move || runner.run_turn("无人应答", &d, None));
    // 等审批卡出现（=已进入等待）
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while !events_of(sink.as_ref())
        .iter()
        .any(|e| matches!(e, SessionEvent::PermissionRequest { .. }))
    {
        assert!(
            std::time::Instant::now() < deadline,
            "3s 内未出现审批卡，turn 未进入等待"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    // 冷置 300ms（远超旧 100ms 超时窗）：不自动拒绝、不执行
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        !events_of(sink.as_ref())
            .iter()
            .any(|e| matches!(e, SessionEvent::PermissionResolved { .. })),
        "无人应答期间不得产生任何审批收口事件（超时机制已退役）"
    );
    assert_eq!(tools.executed.lock().unwrap().len(), 0);
    // 迟到的应答照常放行
    let _ = tx.send(PermissionResponse {
        request_id: "pr-call-1".into(),
        decision: PermissionDecision::Allow,
        scope: GrantScope::Once,
        edited: None,
    });
    let report = turn.join().unwrap();
    assert_eq!(report.tool_calls, 1);
    assert_eq!(
        *tools.executed.lock().unwrap(),
        vec!["run_command".to_string()]
    );
    assert!(events_of(sink.as_ref()).iter().any(
        |e| matches!(e, SessionEvent::PermissionResolved { decision, .. } if decision == "allow")
    ));
    assert_states_in_order(
        &events_of(sink.as_ref()),
        &["running", "waiting_permission", "running", "idle"],
    );
}

/// 回合进行中（runner 被 turn 线程取走、阻塞在等审批）interrupt() 仍能置旗：
/// 旧实现对 entry.runner（None）置旗被静默跳过=点停止全链路回执成功却无效果；
/// 修复后经 ManagedSession.interrupt_flag 穿透取走窗口，等审批 1s 轮询感知
/// → PermissionResolved(cancelled) 收口 interrupted
#[test]
fn interrupt_flags_through_taken_runner_while_waiting_permission() {
    let sink = Arc::new(CollectSink::default());
    let model = Arc::new(FakeModel {
        calls: AtomicUsize::new(0),
        tool_name: Some("run_command".into()),
    });
    let tools = Arc::new(FakeTools {
        confirm: true, // 首工具 NeedConfirm → 阻塞在等审批
        executed: Mutex::new(vec![]),
        fail: false,
    });
    let mgr = Arc::new(SessionManager::new(
        deps(model, tools.clone(), sink.clone(), None),
        None,
    ));
    mgr.start(
        "s-ir".into(),
        StartParams {
            workspace: "/w".into(),
            mode: PermissionMode::Ask,
            model_override: None,
            title: "t".into(),
            restored: None,
            unattended: false,
            scene: Default::default(),
            display_name: None,
        },
    )
    .unwrap();
    // turn 独立线程：runner 被取走、阻塞在 permission 等待
    let turn_mgr = Arc::clone(&mgr);
    let turn = std::thread::spawn(move || turn_mgr.run_turn("s-ir", "跑个命令", None).unwrap());
    // 等审批卡出现（=runner 已被取走且阻塞在 recv）再中断
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while !events_of(sink.as_ref())
        .iter()
        .any(|e| matches!(e, SessionEvent::PermissionRequest { .. }))
    {
        assert!(
            std::time::Instant::now() < deadline,
            "3s 内未出现审批卡，turn 未进入等待"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    mgr.interrupt("s-ir").unwrap(); // 旧实现：runner=None 静默跳过
    let report = turn.join().unwrap();
    assert!(report.interrupted, "回合进行中中断应生效收口");
    assert_eq!(
        tools.executed.lock().unwrap().len(),
        0,
        "中断后不应执行工具"
    );
    assert!(events_of(sink.as_ref()).iter().any(|e| matches!(
        e,
        SessionEvent::PermissionResolved { decision, .. } if decision == "cancelled"
    )));
}

/// 感知模式的假工具：check 记录每次收到的 mode（验证 session.set_mode
/// 中途切档对下一个工具门控即时生效——共享句柄与 runner 读点同一实例）
struct ModeProbeTools {
    seen: Mutex<Vec<PermissionMode>>,
}
impl ToolExecutor for ModeProbeTools {
    fn check(&self, mode: PermissionMode, _call: &ToolInvocation) -> CheckOutcome {
        self.seen.lock().unwrap().push(mode);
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
        vec![ToolSpec {
            name: "run_command".into(),
            description: "跑命令".into(),
            input_schema: serde_json::json!({"type":"object"}),
        }]
    }
}

/// 用户报修（2026-12-14）「有工具在执行时会话停不下来」：不看取消旗的阻塞型
/// 工具（MCP 调用/http_fetch 等）在途时按「停止」——回合线程不再同步等它
/// 返回：置旗后按中断收口，工具结果按「用户停止」口径（8002 + `[用户停止]`
/// 前缀）入事件流；工具线程自己跑完、结果丢弃
#[test]
fn stop_during_slow_tool_interrupts_turn_without_waiting() {
    /// 慢工具桩：5s 才返回且**不看取消旗**（改动前回合线程就在这一行干等）
    struct SlowTools {
        started: Mutex<bool>,
        finished: Mutex<Option<std::time::Instant>>,
    }
    impl ToolExecutor for SlowTools {
        fn check(&self, _mode: PermissionMode, _call: &ToolInvocation) -> CheckOutcome {
            CheckOutcome::Allow {
                source: "matrix".into(),
            }
        }
        fn execute(&self, _mode: PermissionMode, _call: &ToolInvocation) -> ToolOutcome {
            *self.started.lock().unwrap() = true;
            std::thread::sleep(Duration::from_secs(5));
            *self.finished.lock().unwrap() = Some(std::time::Instant::now());
            ToolOutcome::Ok {
                summary: "late".into(),
                truncated: false,
                exit_code: Some(0),
                duration_ms: 5000,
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
            vec![ToolSpec {
                name: "mcp.corp.kb_query".into(),
                description: "查".into(),
                input_schema: serde_json::json!({"type":"object"}),
            }]
        }
    }
    let sink = Arc::new(CollectSink::default());
    let model = Arc::new(FakeModel {
        calls: AtomicUsize::new(0),
        tool_name: Some("mcp.corp.kb_query".into()),
    });
    let tools = Arc::new(SlowTools {
        started: Mutex::new(false),
        finished: Mutex::new(None),
    });
    let d = LoopDeps {
        model,
        tools: tools.clone(),
        memory: None,
        wal: Arc::new(NoopEventLog),
        sink: sink.clone(),
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig::default(),
        hooks: bbrt_session::hooks::HookSys::offline(),
    };
    let mgr = Arc::new(SessionManager::new(d, None));
    mgr.start(
        "s-slow".into(),
        StartParams {
            workspace: "/w".into(),
            mode: PermissionMode::Ask,
            model_override: None,
            title: "t".into(),
            restored: None,
            unattended: false,
            scene: Default::default(),
            display_name: None,
        },
    )
    .unwrap();
    let turn_mgr = Arc::clone(&mgr);
    let turn = std::thread::spawn(move || turn_mgr.run_turn("s-slow", "查一下", None).unwrap());
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while !*tools.started.lock().unwrap() {
        assert!(std::time::Instant::now() < deadline, "3s 内工具未开跑");
        std::thread::sleep(Duration::from_millis(10));
    }
    let stopped_at = std::time::Instant::now();
    mgr.interrupt("s-slow").unwrap();
    let report = turn.join().unwrap();
    assert!(report.interrupted, "按停止后回合应中断收口");
    assert!(
        stopped_at.elapsed() < Duration::from_secs(3),
        "停止后不该等慢工具跑完（5s），实际 {:?}",
        stopped_at.elapsed()
    );
    let results: Vec<(bool, String, Option<u32>)> = events_of(&sink)
        .into_iter()
        .filter_map(|e| match e {
            SessionEvent::ToolResult {
                ok,
                summary,
                blocked_code,
                ..
            } => Some((ok, summary, blocked_code)),
            _ => None,
        })
        .collect();
    assert_eq!(results.len(), 1, "被中止的调用仍落一条工具结果");
    assert!(!results[0].0);
    assert_eq!(results[0].2, Some(8002));
    assert!(
        results[0].1.contains("[用户停止] mcp.corp.kb_query"),
        "{}",
        results[0].1
    );
    assert!(
        tools.finished.lock().unwrap().is_none(),
        "回合收口时工具线程仍在跑（结果丢弃，不等它）"
    );
}

/// 回合线程 panic 兜底（2026-12-14 现场：结果脱敏截断落在多字节字符中间 panic，
/// 回合线程死亡——turn.end 永不发出、界面永远「运行中」、按「停止」立的是没人读的
/// 旗）：门控路径 panic → 回合以 protocol_error 收口 + 8027 错误卡 + idle；悬空的
/// 工具调用补「未完成」结果（工具卡不卡执行中、下一轮请求合法）；下一回合照常
#[test]
fn turn_thread_panic_becomes_turn_error_and_session_continues() {
    struct PanicOnCheckTools;
    impl ToolExecutor for PanicOnCheckTools {
        fn check(&self, _mode: PermissionMode, _call: &ToolInvocation) -> CheckOutcome {
            panic!("byte index 80 is not a char boundary");
        }
        fn execute(&self, _mode: PermissionMode, _call: &ToolInvocation) -> ToolOutcome {
            unreachable!("check 已 panic，不会执行")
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
            vec![ToolSpec {
                name: "read_file".into(),
                description: "读".into(),
                input_schema: serde_json::json!({"type":"object"}),
            }]
        }
    }
    let sink = Arc::new(CollectSink::default());
    let model = Arc::new(FakeModel {
        calls: AtomicUsize::new(0),
        tool_name: Some("read_file".into()),
    });
    let d = LoopDeps {
        model,
        tools: Arc::new(PanicOnCheckTools),
        memory: None,
        wal: Arc::new(NoopEventLog),
        sink: sink.clone(),
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig::default(),
        hooks: bbrt_session::hooks::HookSys::offline(),
    };
    let mut runner = SessionRunner::new("s-panic".into(), "/ws".into(), PermissionMode::Ask, None);
    let report = runner.run_turn("读一下", &d, None);
    assert_eq!(report.stop, TurnStop::ProtocolError, "panic 应转回合级错误");
    assert_eq!(runner.state(), bbrt_session::SessionState::Idle);
    let evs = events_of(&sink);
    let (code, message, fatal) = evs
        .iter()
        .find_map(|e| match e {
            SessionEvent::Error {
                code, message, fatal, ..
            } => Some((*code, message.clone(), *fatal)),
            _ => None,
        })
        .expect("应有错误事件（错误卡）");
    assert_eq!(code, 8027);
    assert!(!fatal, "非致命：会话可继续");
    assert!(message.contains("panic") && message.contains("char boundary"), "{message}");
    let results: Vec<(String, bool, Option<u32>)> = evs
        .iter()
        .filter_map(|e| match e {
            SessionEvent::ToolResult {
                call_id,
                ok,
                blocked_code,
                ..
            } => Some((call_id.clone(), *ok, *blocked_code)),
            _ => None,
        })
        .collect();
    assert_eq!(
        results,
        vec![("call-1".to_string(), false, Some(8027))],
        "悬空工具调用应补「未完成」结果"
    );
    // 历史末轮是补齐的工具结果而非裸 assistant（裸 tool_calls 会让下一轮请求被上游拒绝；
    // can_resume 以末轮是 User/Tool 判定，裸 assistant 时为 false）
    assert!(runner.can_resume(), "悬空调用补齐后历史应闭合");
    // 下一回合照常收口（模型第二次调用出纯文本）
    let report2 = runner.run_turn("继续", &d, None);
    assert_eq!(report2.stop, TurnStop::Completed);
    assert_eq!(report2.steps, 1);
}

#[test]
fn set_mode_takes_effect_on_next_tool_gate() {
    let sink = Arc::new(CollectSink::default());
    let model = Arc::new(FakeModel {
        calls: AtomicUsize::new(0),
        tool_name: Some("run_command".into()),
    });
    // 探针句柄共享：一份进 LoopDeps，测试侧留一份读 seen
    let probe = Arc::new(ModeProbeTools {
        seen: Mutex::new(vec![]),
    });
    let d = LoopDeps {
        model,
        tools: probe.clone(),
        memory: None,
        wal: Arc::new(NoopEventLog),
        sink: sink.clone(),
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig::default(),
        hooks: bbrt_session::hooks::HookSys::offline(),
    };
    let mgr = SessionManager::new(d, None);
    mgr.start(
        "s-sm".into(),
        StartParams {
            workspace: "/w".into(),
            mode: PermissionMode::Ask, // 以 Ask 启动
            model_override: None,
            title: "t".into(),
            restored: None,
            unattended: false,
            scene: Default::default(),
            display_name: None,
        },
    )
    .unwrap();
    // 中途切 full-auto（此前协议缺口：runtime 恒按 start 时的模式）
    mgr.set_mode("s-sm", PermissionMode::FullAuto).unwrap();
    let report = mgr.run_turn("s-sm", "跑个命令", None).unwrap();
    assert_eq!(report.tool_calls, 1);
    // 门控收到的模式=切换后的 full-auto（start 时的 Ask 已被覆盖）
    assert_eq!(*probe.seen.lock().unwrap(), vec![PermissionMode::FullAuto]);
}

#[test]
fn memory_heuristic_and_daily_report() {
    let tmp = tempfile::tempdir().unwrap();
    let mem = test_memory(tmp.path());
    let sink = Arc::new(CollectSink::default());
    let model = Arc::new(FakeModel {
        calls: AtomicUsize::new(0),
        tool_name: None,
    });
    let tools = Arc::new(FakeTools {
        confirm: false,
        executed: Mutex::new(vec![]),
        fail: false,
    });
    let d = deps(model, tools, sink.clone(), Some(mem.clone()));

    let mut runner = SessionRunner::new("s-4".into(), "/tmp/ws".into(), PermissionMode::Ask, None);
    runner.run_turn("记住：本机服务端口用 8090", &d, None);
    let evs = events_of(sink.as_ref());
    assert!(evs
        .iter()
        .any(|e| matches!(e, SessionEvent::MemorySaved { title, .. } if title.contains("8090"))));

    runner.end(&d, "测试会话");
    let evs = events_of(sink.as_ref());
    assert!(evs
        .iter()
        .any(|e| matches!(e, SessionEvent::SessionEnded { .. })));
}

#[test]
fn consecutive_failures_no_circuit_break() {
    // 2026-11-25 熔断退役（用户拍板：不自动杀会话）：模型每轮都要工具、全部
    // Blocked 也不得提前终止——继续跑满步数上限由 MAX_STEPS 收口；
    // 防失控=步数上限+用户中断，不再有连续失败熔断路径
    let sink = Arc::new(CollectSink::default());
    let model = Arc::new(AlwaysToolModel);
    let tools = Arc::new(FakeTools {
        confirm: false,
        executed: Mutex::new(vec![]),
        fail: true,
    });
    let d = deps(model, tools, sink.clone(), None);
    let mut runner = SessionRunner::new(
        "s-5".into(),
        "/tmp/ws".into(),
        PermissionMode::AutoEdit,
        None,
    );
    let report = runner.run_turn("反复失败", &d, None);
    // 旧熔断在第 4 次失败即终止；现在必须远超熔断阈值、由步数上限收口
    assert!(
        report.tool_calls >= 10,
        "tool_calls={} 应跑满步数上限而非熔断提前终止",
        report.tool_calls
    );
    // 2026-12-01 软化：步数收口不再 paused 卡死——收口 idle+提示卡（回「继续」接续）
    assert!(report.steps_exhausted);
    assert!(!report.paused);
    assert!(events_of(sink.as_ref()).iter().any(
        |e| matches!(e, SessionEvent::StateChanged { state, reason, .. }
            if state == "idle" && reason == "steps_exhausted")
    ));
    // 熔断错误不再产生
    assert!(!events_of(sink.as_ref())
        .iter()
        .any(|e| matches!(e, SessionEvent::Error { code, .. } if *code == 8021)));
}

/// 每次调用都返回工具调用（驱动长循环）
struct AlwaysToolModel;
impl ChatClient for AlwaysToolModel {
    fn chat(
        &self,
        _req: &ChatRequest,
    ) -> Result<
        Box<dyn Iterator<Item = Result<StreamEvent, bbrt_aigw::AigwError>> + Send>,
        bbrt_aigw::AigwError,
    > {
        let events: Vec<Result<StreamEvent, bbrt_aigw::AigwError>> = vec![
            Ok(StreamEvent::ToolCallBegin {
                index: 0,
                id: "c".into(),
                name: "run_command".into(),
            }),
            Ok(StreamEvent::ToolCallDelta {
                index: 0,
                args_delta: "{}".into(),
            }),
            Ok(StreamEvent::Done {
                finish: FinishReason::ToolCalls,
                usage: Usage {
                    prompt_tokens: 1,
                    completion_tokens: 1,
                    cached_tokens: None,
                },
                model: None,
            }),
        ];
        Ok(Box::new(events.into_iter()))
    }
}

#[test]
fn wal_records_monotonic_events() {
    struct CountingLog(Mutex<Vec<(String, String)>>);
    impl EventLog for CountingLog {
        fn append(&self, session_id: &str, t: &str, _p: &str) {
            self.0
                .lock()
                .unwrap()
                .push((session_id.to_string(), t.to_string()));
        }
    }
    let log = Arc::new(CountingLog(Mutex::new(vec![])));
    let sink = Arc::new(CollectSink::default());
    let model = Arc::new(FakeModel {
        calls: AtomicUsize::new(0),
        tool_name: Some("read_file".into()),
    });
    let tools = Arc::new(FakeTools {
        confirm: false,
        executed: Mutex::new(vec![]),
        fail: false,
    });
    let d = LoopDeps {
        model,
        tools,
        memory: None,
        wal: log.clone(),
        sink,
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig::default(),
        hooks: bbrt_session::hooks::HookSys::offline(),
    };
    let mut runner = SessionRunner::new("s-6".into(), "/tmp/ws".into(), PermissionMode::Ask, None);
    runner.run_turn("记录一下", &d, None);
    let wal = log.0.lock().unwrap();
    assert!(wal.iter().any(|(_, t)| t == "turn.start"));
    assert!(wal.iter().any(|(_, t)| t == "tool.call"));
    assert!(wal.iter().any(|(_, t)| t == "tool.result"));
}

#[test]
fn manager_unlimited_sessions_guard_removed() {
    // 2026-11-24 用户裁决：≤3 活跃名额护栏解除——「会话不死」后名额只进不出
    // （end 无 UI 入口、idle 复活再占位），把「用过」当「活跃中」误伤正常使用；
    // 资源护栏如需恢复按「回合进行中」口径重设。回归：超出旧上限照常可建
    let sink = Arc::new(CollectSink::default());
    let model = Arc::new(FakeModel {
        calls: AtomicUsize::new(0),
        tool_name: None,
    });
    let tools = Arc::new(FakeTools {
        confirm: false,
        executed: Mutex::new(vec![]),
        fail: false,
    });
    let mgr = SessionManager::new(deps(model, tools, sink, None), None);
    for i in 0..4 {
        mgr.start(
            format!("s-{i}"),
            StartParams {
                workspace: "/w".into(),
                mode: PermissionMode::Ask,
                model_override: None,
                title: "t".into(),
                restored: None,
                unattended: false,
                scene: Default::default(),
                display_name: None,
            },
        )
        .unwrap();
    }
    assert_eq!(mgr.active_count(), 4, "旧上限 3 已解除");
    mgr.end("s-1", "done").unwrap();
    assert_eq!(mgr.active_count(), 3);
    mgr.start(
        "s-4".into(),
        StartParams {
            workspace: "/w".into(),
            mode: PermissionMode::Ask,
            model_override: None,
            title: "t".into(),
            restored: None,
            unattended: false,
            scene: Default::default(),
            display_name: None,
        },
    )
    .unwrap();
    assert_eq!(mgr.active_count(), 4);
}

#[test]
fn compaction_triggers_on_long_history() {
    // 长历史逼近预算 → 压缩路径可达。2026-12-06 重做后的口径：极小窗口（400）下
    // 单条长消息即越线，但尾部保底 8 轮 = 全部历史，没有可压的内容——不调摘要
    // 模型、不发压缩事件、不落 WAL 行，连续两次后停手，由组装层按预算兜底装填；
    // 回合照常收口。压缩各路径的正向断言见 compaction_test.rs
    struct MiniBudget;
    let sink = Arc::new(CollectSink::default());
    let model = Arc::new(FakeModel {
        calls: AtomicUsize::new(0),
        tool_name: None,
    });
    let tools = Arc::new(FakeTools {
        confirm: false,
        executed: Mutex::new(vec![]),
        fail: false,
    });
    let cfg = BudgetConfig { window_tokens: 400 }; // 极小窗口逼出压缩
    let d = LoopDeps {
        model,
        tools,
        memory: None,
        wal: Arc::new(NoopEventLog),
        sink: sink.clone(),
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        hooks: bbrt_session::hooks::HookSys::offline(),
        budget: cfg,
    };
    let mut runner = SessionRunner::new("s-7".into(), "/tmp/ws".into(), PermissionMode::Ask, None);
    // 预填长历史
    let _ = MiniBudget;
    let long_text = "上下文压力测试内容。".repeat(120);
    let report = runner.run_turn(&long_text, &d, None);
    let evs = events_of(sink.as_ref());
    assert!(
        !evs.iter()
            .any(|e| matches!(e, SessionEvent::Compaction { .. })),
        "尾部即全部历史：没有可压的内容，不发压缩事件"
    );
    assert!(
        !evs.iter()
            .any(|e| matches!(e, SessionEvent::Error { code: 8010, .. })),
        "没有压缩就不会走到 8010；组装层兜底装填保证请求不超 T_ctx"
    );
    assert!(!report.paused, "错误不再收口 paused（resume 通道已移除）");
}

/// Summarizer trait 引用确认（编译期契约锚点）
#[test]
fn summarizer_trait_object_compatible() {
    struct S;
    impl Summarizer for S {
        fn summarize(&self, input: SummaryInput<'_>) -> Result<String, String> {
            Ok(input.text.to_string())
        }
    }
    let s: &dyn Summarizer = &S;
    assert_eq!(
        s.summarize(SummaryInput {
            text: "x",
            previous: None,
            budget_tokens: 0,
            cancel: None,
        })
        .unwrap(),
        "x"
    );
    // Round/ChatMessage 形态锚点
    let _ = Round::User {
        content: String::new(),
        attachments: Vec::new(),
    };
    let _ = ChatMessage {
        role: "user".into(),
        content: bbrt_aigw::MessageContent::default(),
        tool_calls: vec![ToolCallMsg {
            id: "1".into(),
            name: "n".into(),
            arguments: "{}".into(),
        }],
        tool_call_id: None,
        reasoning_content: None,
    };
}

#[test]
fn max_steps_guard() {
    // AlwaysTool + 全部成功执行 → 步数达 MAX_STEPS 停（2026-12-01 软化：
    // 不再 paused 卡死——收口 idle 可续，回复「继续」接续）
    let sink = Arc::new(CollectSink::default());
    let model = Arc::new(AlwaysToolOk);
    let tools = Arc::new(FakeTools {
        confirm: false,
        executed: Mutex::new(vec![]),
        fail: false,
    });
    let d = deps(model, tools, sink, None);
    let mut runner = SessionRunner::new(
        "s-8".into(),
        "/tmp/ws".into(),
        PermissionMode::FullAuto,
        None,
    );
    let report = runner.run_turn("无限工具循环", &d, None);
    assert!(report.steps <= MAX_STEPS);
    assert!(report.steps_exhausted);
    assert!(!report.paused);
}

struct AlwaysToolOk;
impl ChatClient for AlwaysToolOk {
    fn chat(
        &self,
        _req: &ChatRequest,
    ) -> Result<
        Box<dyn Iterator<Item = Result<StreamEvent, bbrt_aigw::AigwError>> + Send>,
        bbrt_aigw::AigwError,
    > {
        let events: Vec<Result<StreamEvent, bbrt_aigw::AigwError>> = vec![
            Ok(StreamEvent::ToolCallBegin {
                index: 0,
                id: "c".into(),
                name: "read_file".into(),
            }),
            Ok(StreamEvent::ToolCallDelta {
                index: 0,
                args_delta: "{\"path\":\"a\"}".into(),
            }),
            Ok(StreamEvent::Done {
                finish: FinishReason::ToolCalls,
                usage: Usage {
                    prompt_tokens: 1,
                    completion_tokens: 1,
                    cached_tokens: None,
                },
                model: None,
            }),
        ];
        Ok(Box::new(events.into_iter()))
    }
}

// ---------------------------------------------------------------------------
// 记忆双轨接线（D15 §2.2）：W2② 连击教训 / W3 会话结束提炼 / 召回注入
// ---------------------------------------------------------------------------

/// 剧本模型：按调用次数回放预置回复；顺带捕获 system 消息文本（prompt 断言用）
struct ScriptedModel {
    calls: AtomicUsize,
    replies: Vec<String>,
    seen_system: Mutex<Vec<String>>,
}
impl ScriptedModel {
    fn new(replies: Vec<String>) -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            replies,
            seen_system: Mutex::new(vec![]),
        })
    }
}
impl ChatClient for ScriptedModel {
    fn chat(
        &self,
        req: &ChatRequest,
    ) -> Result<
        Box<dyn Iterator<Item = Result<StreamEvent, bbrt_aigw::AigwError>> + Send>,
        bbrt_aigw::AigwError,
    > {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(first) = req.messages.first() {
            self.seen_system
                .lock()
                .unwrap()
                .push(first.content.text().to_string());
        }
        let text = self
            .replies
            .get(n)
            .cloned()
            .unwrap_or_else(|| "（剧本耗尽）".into());
        let events: Vec<Result<StreamEvent, bbrt_aigw::AigwError>> = vec![
            Ok(StreamEvent::TextDelta { text }),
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

#[test]
fn w2_lesson_after_repeated_tool_failures() {
    let sink = Arc::new(CollectSink::default());
    let model = Arc::new(AlwaysToolModel); // 每轮都发起工具调用
    let tools = Arc::new(FakeTools {
        confirm: false,
        executed: Mutex::new(vec![]),
        fail: true, // execute 恒 Blocked(8021 "危险命令")
    });
    let tmp = tempfile::tempdir().unwrap();
    let mem = test_memory(tmp.path());
    let d = deps(model, tools, sink.clone(), Some(mem.clone()));
    let mut runner =
        SessionRunner::new("s-w2".into(), "/ws".into(), PermissionMode::FullAuto, None);
    let _ = runner.run_turn("跑一下构建", &d, None);

    // 同工具同错连续 ≥2 次 → feedback 教训自动落盘（带 Why/How to apply）。
    // D19：项目会话（/ws）的 feedback 教训落该项目分区，用户级不再出现
    let ws = std::path::Path::new("/ws");
    let list = mem.list_scoped(Some(ws));
    assert!(
        list.iter().any(
            |e| e.mtype == bbrt_memory::MemoryType::Feedback && e.title.contains("run_command")
        ),
        "应产出 run_command 教训条目，实际: {list:?}"
    );
    assert!(
        mem.knowledge().list().is_empty(),
        "用户级不应混入项目教训（D19 分级）"
    );
    let body = list
        .iter()
        .find(|e| e.title.contains("run_command"))
        .and_then(|e| mem.get_scoped_entry(Some(ws), &e.name))
        .unwrap();
    assert!(body.contains("**Why:**") && body.contains("**How to apply:**"));
    // 协议事件外发
    assert!(events_of(sink.as_ref()).iter().any(
        |e| matches!(e, SessionEvent::MemorySaved { memory_type, .. } if memory_type == "feedback")
    ));
}

#[test]
fn w3_distills_memories_on_session_end() {
    let sink = Arc::new(CollectSink::default());
    let model = ScriptedModel::new(vec![
        "好的，我记住了你的偏好。".into(), // run_turn 对话
        "[{\"title\":\"用户偏好先方案\",\"type\":\"user\",\"body\":\"用户做事前要先出方案再动手。\"}]".into(), // W3 提炼
    ]);
    let tools = Arc::new(FakeTools {
        confirm: false,
        executed: Mutex::new(vec![]),
        fail: false,
    });
    let tmp = tempfile::tempdir().unwrap();
    let mem = test_memory(tmp.path());
    let d = deps(model.clone(), tools, sink.clone(), Some(mem.clone()));
    let mut runner = SessionRunner::new("s-w3".into(), "/ws".into(), PermissionMode::Ask, None);
    let _ = runner.run_turn("以后做事先给我方案再动手", &d, None);
    runner.end(&d, "");

    // D23：user 类提炼条目恒落公共层（画像档，文本=标题：正文首行）
    let list = mem.list_scoped(None);
    assert!(
        list.iter().any(|e| e.title.contains("用户偏好先方案")),
        "W3 应落公共层提炼条目，实际: {list:?}"
    );
    assert!(mem.global().view().contains("[画像] 用户偏好先方案"));
    assert!(events_of(sink.as_ref()).iter().any(
        |e| matches!(e, SessionEvent::MemorySaved { title, .. } if title.contains("用户偏好先方案"))
    ));
    // SessionEnded 正常外发（提炼不阻塞收口）
    assert!(events_of(sink.as_ref())
        .iter()
        .any(|e| matches!(e, SessionEvent::SessionEnded { .. })));
}

/// D37：项目会话 W3 输出对象 payload——记忆与进度一次调用双产出
///（progress 并入台账 status 条目 + memory.saved 回执；memories 照旧落项目分区）
#[test]
fn w3_object_payload_merges_project_progress() {
    let sink = Arc::new(CollectSink::default());
    let model = ScriptedModel::new(vec![
        "批0-4 已推 697707c。".into(), // run_turn 对话
        // W3 提炼：对象 payload（memories + progress 两类）
        "{\"memories\":[{\"title\":\"端口 8090 约定\",\"type\":\"project\",\"body\":\"开发服务走 8090。\"}],\
         \"progress\":{\"done\":[\"11-19 D35：批0-4 已推 697707c\"],\
         \"todo\":[\"D35：真机八项验收\"],\"blockers\":[],\
         \"decisions\":[\"D37：台账仅会话结束自动写\"],\
         \"pitfalls\":[\"改日历要重算 workday next_run\"]}}"
            .into(),
    ]);
    let tools = Arc::new(FakeTools {
        confirm: false,
        executed: Mutex::new(vec![]),
        fail: false,
    });
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let mem = test_memory(tmp.path());
    let d = deps(model, tools, sink.clone(), Some(mem.clone()));
    let mut runner = SessionRunner::new(
        "s-w3p".into(),
        ws.to_string_lossy().into_owned(),
        PermissionMode::Ask,
        None,
    );
    let _ = runner.run_turn("D35 定时任务做到哪了", &d, None);
    runner.end(&d, "");

    // 进度台账落盘（status 条目，五段合并）
    let body = mem.status_body(&ws).expect("W3 应产出项目进度台账");
    assert!(body.contains("批0-4 已推 697707c"), "{body}");
    assert!(body.contains("- [ ] D35：真机八项验收"), "{body}");
    assert!(body.contains("台账仅会话结束自动写"), "{body}");
    assert!(body.contains("改日历要重算 workday next_run"), "{body}");
    // memories 照旧落项目分区（project 类随会话目录）
    let list = mem.list_scoped(Some(&ws));
    assert!(
        list.iter().any(|e| e.title.contains("端口 8090 约定")),
        "对象 payload 的 memories 应照常落盘：{list:?}"
    );
    assert!(
        list.iter()
            .any(|e| e.mtype == bbrt_memory::MemoryType::Status),
        "台账条目应在分区列表：{list:?}"
    );
    // 台账回执（memory.saved，type=status）
    assert!(events_of(sink.as_ref()).iter().any(
        |e| matches!(e, SessionEvent::MemorySaved { title, .. } if title.contains("项目进度台账"))
    ));
}

/// D37：日常会话（无 workspace）不产生进度——对象 payload 的 progress 跳过，
/// 且全程不触碰项目分区目录
#[test]
fn w3_progress_skipped_for_daily_sessions() {
    let sink = Arc::new(CollectSink::default());
    let model = ScriptedModel::new(vec![
        "好了。".into(),
        "{\"memories\":[],\"progress\":{\"done\":[\"某进展\"]}}".into(),
    ]);
    let tools = Arc::new(FakeTools {
        confirm: false,
        executed: Mutex::new(vec![]),
        fail: false,
    });
    let tmp = tempfile::tempdir().unwrap();
    let mem = test_memory(tmp.path());
    let d = deps(model, tools, sink.clone(), Some(mem));
    let mut runner = SessionRunner::new(
        "s-w3d".into(),
        String::new(), // 日常会话
        PermissionMode::Ask,
        None,
    );
    let _ = runner.run_turn("聊聊", &d, None);
    runner.end(&d, "");
    assert!(
        !tmp.path().join("agent/memory/projects").exists(),
        "日常会话不应创建任何项目分区"
    );
    assert!(events_of(sink.as_ref())
        .iter()
        .any(|e| matches!(e, SessionEvent::SessionEnded { .. })));
}

#[test]
fn w3_distill_swallows_unparseable_output() {
    let sink = Arc::new(CollectSink::default());
    let model = ScriptedModel::new(vec![
        "完成了。".into(),
        "我无法输出结构化内容。".into(), // 非法提炼输出
    ]);
    let tools = Arc::new(FakeTools {
        confirm: false,
        executed: Mutex::new(vec![]),
        fail: false,
    });
    let tmp = tempfile::tempdir().unwrap();
    let mem = test_memory(tmp.path());
    let d = deps(model, tools, sink.clone(), Some(mem.clone()));
    let mut runner = SessionRunner::new("s-w3b".into(), "/ws".into(), PermissionMode::Ask, None);
    let _ = runner.run_turn("帮我看下配置", &d, None);
    runner.end(&d, "");
    // 非法输出 → 静默跳过：无记忆条目、无 MemorySaved，但会话正常收口
    assert!(mem.knowledge().list().is_empty());
    assert!(events_of(sink.as_ref())
        .iter()
        .any(|e| matches!(e, SessionEvent::SessionEnded { .. })));
}

#[test]
fn w3_skipped_when_no_assistant_reply() {
    let sink = Arc::new(CollectSink::default());
    // 剧本只有 W3 位（run_turn 第 0 次就失败场景难构造，直接不跑 turn）
    let model = ScriptedModel::new(vec!["[]".into()]);
    let tools = Arc::new(FakeTools {
        confirm: false,
        executed: Mutex::new(vec![]),
        fail: false,
    });
    let tmp = tempfile::tempdir().unwrap();
    let mem = test_memory(tmp.path());
    let d = deps(model.clone(), tools, sink, Some(mem));
    let mut runner = SessionRunner::new("s-w3c".into(), "/ws".into(), PermissionMode::Ask, None);
    runner.end(&d, ""); // 未发生任何对话
    assert_eq!(
        model.calls.load(Ordering::SeqCst),
        0,
        "空会话不应调模型提炼"
    );
}

#[test]
fn system_prompt_carries_memory_guidance_and_recall() {
    let sink = Arc::new(CollectSink::default());
    let model = ScriptedModel::new(vec!["好的。".into()]);
    let tools = Arc::new(FakeTools {
        confirm: false,
        executed: Mutex::new(vec![]),
        fail: false,
    });
    let tmp = tempfile::tempdir().unwrap();
    let mem = test_memory(tmp.path());
    // 预置一条既有记忆：召回注入 + "同题不重复"引导可见
    mem.save_memory(&bbrt_memory::SaveInput {
        title: "端口 8090 约定".into(),
        body: "服务端开发口令走 8090。".into(),
        mtype: bbrt_memory::MemoryType::Project,
        session: "seed".into(),
        links: vec![],
        name: None,
    })
    .unwrap();
    let d = deps(model.clone(), tools, sink, Some(mem));
    let mut runner = SessionRunner::new("s-sys".into(), "/ws".into(), PermissionMode::Ask, None);
    let _ = runner.run_turn("8090 端口起服务", &d, None);
    let systems = model.seen_system.lock().unwrap().clone();
    let sys = systems.first().expect("应捕获 system 消息");
    assert!(sys.contains("memory_save"), "W1 工具引导应在 system 提示中");
    assert!(sys.contains("Long-term memory"));
    assert!(sys.contains("[Memory]"));
    assert!(sys.contains("端口 8090 约定"), "记忆索引应注入 system");
}

/// 场景段（2026-11-23 三区块）：runner.scene 决定 SYSTEM_PROMPT 末尾追加哪段；
/// 写法口径=场景定位/上下文来源/工作流指引，无回答风格/格式/用途约定
#[test]
fn scene_notes_appended_by_scene() {
    let mk = || {
        (
            Arc::new(CollectSink::default()),
            ScriptedModel::new(vec!["好的。".into(); 3]),
            Arc::new(FakeTools {
                confirm: false,
                executed: Mutex::new(vec![]),
                fail: false,
            }),
        )
    };
    // ① 项目：以仓库为工作对象 + 台账指引
    {
        let (sink, model, tools) = mk();
        let d = deps(model.clone(), tools, sink, None);
        let mut runner =
            SessionRunner::new("s-proj".into(), "/ws".into(), PermissionMode::Ask, None);
        runner.scene = Scene::Project;
        let _ = runner.run_turn("看下这个仓库", &d, None);
        let sys = model.seen_system.lock().unwrap()[0].clone();
        assert!(sys.contains("[Scene: Project]"), "项目场景段应追加: {sys}");
        assert!(sys.contains("[Project Progress]"));
        assert!(!sys.contains("[Scene: Chat]"));
    }
    // ② 日常对话：conv_id + 单聊/群聊事实 + im_history 指向（抗压缩常驻）
    {
        let (sink, model, tools) = mk();
        let d = deps(model.clone(), tools, sink, None);
        let mut runner =
            SessionRunner::new("s-emb".into(), String::new(), PermissionMode::Ask, None);
        runner.scene = Scene::Embedded {
            conv_id: "886".into(),
            conv_type: "group".into(),
        };
        let _ = runner.run_turn("总结下讨论", &d, None);
        let sys = model.seen_system.lock().unwrap()[0].clone();
        assert!(sys.contains("[Scene: Chat]"), "聊天场景段应追加: {sys}");
        assert!(sys.contains("conv_id: 886"));
        assert!(sys.contains("group chat"));
        assert!(sys.contains("im_history"));
        // 无回答形态约束（口径：不写风格/格式/用途约定）
        assert!(!sys.contains("简洁"));
    }
    // ③ 任务：不绑定单一项目定位
    {
        let (sink, model, tools) = mk();
        let d = deps(model.clone(), tools, sink, None);
        let mut runner =
            SessionRunner::new("s-task".into(), String::new(), PermissionMode::Ask, None);
        runner.scene = Scene::Task;
        let _ = runner.run_turn("整理两边进展", &d, None);
        let sys = model.seen_system.lock().unwrap()[0].clone();
        assert!(sys.contains("[Scene: Task]"), "任务场景段应追加: {sys}");
        assert!(sys.contains("not bound to a single project"));
    }
}

/// 快照化（2026-11-23 前缀稳定）：memory_index/skills 目录首次 run_turn 定格，
/// 会话中途新增的记忆不进本会话索引——system 消息跨轮字节一致，模型侧
/// prompt cache 的 history 前缀不被打断
#[test]
fn memory_snapshot_frozen_across_turns() {
    let sink = Arc::new(CollectSink::default());
    let model = ScriptedModel::new(vec!["好的。".into(), "明白。".into()]);
    let tools = Arc::new(FakeTools {
        confirm: false,
        executed: Mutex::new(vec![]),
        fail: false,
    });
    let tmp = tempfile::tempdir().unwrap();
    let mem = test_memory(tmp.path());
    let d = deps(model.clone(), tools, sink, Some(mem.clone()));
    let mut runner = SessionRunner::new("s-snap".into(), "/ws".into(), PermissionMode::Ask, None);
    runner.scene = Scene::Project;
    let _ = runner.run_turn("第一轮", &d, None);
    // 会话中途落一条新记忆（模拟 memory_save / 被动轨启发式）
    mem.save_memory(&bbrt_memory::SaveInput {
        title: "中途新增记忆".into(),
        body: "这条不该出现在本会话的索引里。".into(),
        mtype: bbrt_memory::MemoryType::Project,
        session: "s-snap".into(),
        links: vec![],
        name: None,
    })
    .unwrap();
    let _ = runner.run_turn("第二轮", &d, None);
    let systems = model.seen_system.lock().unwrap().clone();
    assert_eq!(systems.len(), 2);
    assert!(
        !systems[1].contains("中途新增记忆"),
        "第二轮 system 不应含中途新增记忆（快照应定格）: {}",
        systems[1]
    );
    assert_eq!(
        systems[0], systems[1],
        "两轮 system 应字节一致（缓存前缀稳定）"
    );
}

// ---------------------------------------------------------------------------
// model.switch 审计
// ---------------------------------------------------------------------------

/// 记录型 WAL（WAL 断言用）
struct LogSink(std::sync::Mutex<Vec<String>>);
impl bbrt_session::loop_runner::EventLog for LogSink {
    fn append(&self, _sid: &str, type_: &str, _payload: &str) {
        self.0.lock().unwrap().push(type_.into());
    }
}

/// model.switch（D11 §4 ModelSwitched 产生方）：空闲切换 → 事件 + WAL；
/// 同档幂等；turn 中（runner 被取走）跳过
#[test]
fn manager_switch_model_emits() {
    use bbrt_session::events::SessionEvent;
    use bbrt_session::loop_runner::NoopEventLog;
    use bbrt_session::manager::SessionManager;
    use bbrt_session::StartParams;

    let sink = Arc::new(CollectSink::default());
    let model = Arc::new(FakeModel {
        calls: AtomicUsize::new(0),
        tool_name: None,
    });
    let log = Arc::new(LogSink(std::sync::Mutex::new(vec![])));
    let d = LoopDeps {
        model,
        tools: Arc::new(FakeTools {
            confirm: false,
            executed: Mutex::new(vec![]),
            fail: false,
        }),
        memory: None,
        wal: log.clone(),
        sink: sink.clone(),
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig::default(),
        hooks: bbrt_session::hooks::HookSys::offline(),
    };
    let mgr = SessionManager::new(d, None);
    mgr.start(
        "s-sw".into(),
        StartParams {
            workspace: "/ws-sw".into(),
            mode: PermissionMode::AutoEdit,
            model_override: None,
            title: "切换测试".into(),
            restored: None,
            unattended: false,
            scene: Default::default(),
            display_name: None,
        },
    )
    .unwrap();

    // 同引用幂等：不产生事件（会话起步=公司默认档 None）
    assert_eq!(mgr.switch_model(Some("s-sw"), None, "user").unwrap(), 0);
    // 切到直达引用：事件 + WAL（2026-11-26 单档化：切换只在「引用/默认档」两态间）
    assert_eq!(
        mgr.switch_model(Some("s-sw"), Some("p:1:glm-5.3"), "user")
            .unwrap(),
        1
    );
    assert!(events_of(sink.as_ref()).iter().any(|e| matches!(
        e,
        SessionEvent::ModelSwitched { model_override: Some(m), .. } if m == "p:1:glm-5.3"
    )));
    assert!(log
        .0
        .lock()
        .unwrap()
        .contains(&"model.switched".to_string()));
    // 不存在的会话 → NotFound
    assert!(mgr.switch_model(Some("nope"), None, "user").is_err());
    let _ = NoopEventLog; // 引用保持（避免 unused import 波动）
}

// ── 0023 模型直达引用：override 优先 / 档位回落 / 切换持久化 ──

/// 捕获型假模型：记录每次请求的 model（剧本=纯文本收尾）
struct CapturingModel {
    models: Mutex<Vec<String>>,
}
impl ChatClient for CapturingModel {
    fn chat(
        &self,
        req: &ChatRequest,
    ) -> Result<
        Box<dyn Iterator<Item = Result<StreamEvent, bbrt_aigw::AigwError>> + Send>,
        bbrt_aigw::AigwError,
    > {
        self.models.lock().unwrap().push(req.model.clone());
        Ok(Box::new(
            vec![
                Ok(StreamEvent::TextDelta { text: "答".into() }),
                Ok(StreamEvent::Done {
                    finish: FinishReason::Stop,
                    usage: Usage {
                        prompt_tokens: 5,
                        completion_tokens: 1,
                        cached_tokens: None,
                    },
                    model: None,
                }),
            ]
            .into_iter(),
        ))
    }
}

fn capture_deps(model: Arc<CapturingModel>) -> LoopDeps {
    LoopDeps {
        model,
        tools: Arc::new(FakeTools {
            confirm: false,
            executed: Mutex::new(vec![]),
            fail: false,
        }),
        memory: None,
        wal: Arc::new(NoopEventLog),
        sink: Arc::new(CollectSink::default()),
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig::default(),
        hooks: bbrt_session::hooks::HookSys::offline(),
    }
}

/// override 存在 → 主循环 model 直达引用透传；None → 回落档位别名
#[test]
fn model_override_routes_reference_and_falls_back() {
    let cap = Arc::new(CapturingModel {
        models: Mutex::new(vec![]),
    });
    let d = capture_deps(cap.clone());
    let mut runner = SessionRunner::new(
        "s-ref".into(),
        "/tmp/ws".into(),
        PermissionMode::Ask,
        Some("p:1:glm-5.3".into()),
    );
    let _ = runner.run_turn("你好", &d, None);
    assert_eq!(*cap.models.lock().unwrap(), vec!["p:1:glm-5.3".to_string()]);

    let cap2 = Arc::new(CapturingModel {
        models: Mutex::new(vec![]),
    });
    let d2 = capture_deps(cap2.clone());
    let mut runner2 =
        SessionRunner::new("s-ref2".into(), "/tmp/ws".into(), PermissionMode::Ask, None);
    let _ = runner2.run_turn("你好", &d2, None);
    // 未指定直达引用 → 公司默认档别名（2026-11-26 单档化：原按档位回 bbc-strong）
    assert_eq!(
        *cap2.models.lock().unwrap(),
        vec![bbrt_session::DEFAULT_MODEL_REF.to_string()]
    );
}

/// switch_model 带 override：事件携带引用 + agent_session 持久化（含清除）
#[test]
fn switch_model_override_persists() {
    use bbrt_session::events::SessionEvent;
    use bbrt_session::manager::SessionManager;
    use bbrt_store::Store;

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Mutex::new(Store::open(&tmp.path().join("t.db")).unwrap()));
    let sink = Arc::new(CollectSink::default());
    let d = LoopDeps {
        model: Arc::new(FakeModel {
            calls: AtomicUsize::new(0),
            tool_name: None,
        }),
        tools: Arc::new(FakeTools {
            confirm: false,
            executed: Mutex::new(vec![]),
            fail: false,
        }),
        memory: None,
        wal: Arc::new(NoopEventLog),
        sink: sink.clone(),
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig::default(),
        hooks: bbrt_session::hooks::HookSys::offline(),
    };
    let mgr = SessionManager::new(d, Some(store.clone()));
    mgr.start(
        "s-ov".into(),
        bbrt_session::StartParams {
            workspace: "/ws".into(),
            mode: PermissionMode::Ask,
            model_override: Some("p:2:deepseek-chat".into()),
            title: "引用持久化".into(),
            restored: None,
            unattended: false,
            scene: Default::default(),
            display_name: None,
        },
    )
    .unwrap();
    // start 即带 override → 落库
    {
        let s = store.lock().unwrap();
        let row = s.get_session("s-ov").unwrap().unwrap();
        assert_eq!(row.model_override.as_deref(), Some("p:2:deepseek-chat"));
    }

    // 切回公司默认档（清 override）→ 事件 + 库回写
    assert_eq!(mgr.switch_model(Some("s-ov"), None, "user").unwrap(), 1);
    let evts = events_of(sink.as_ref());
    assert!(evts.iter().any(|e| matches!(
        e,
        SessionEvent::ModelSwitched {
            model_override: None,
            ..
        }
    )));
    {
        let s = store.lock().unwrap();
        let row = s.get_session("s-ov").unwrap().unwrap();
        assert!(row.model_override.is_none());
    }

    // 再切回引用 → 库存 override
    assert_eq!(
        mgr.switch_model(Some("s-ov"), Some("p:1:glm-5.3"), "user")
            .unwrap(),
        1
    );
    {
        let s = store.lock().unwrap();
        let row = s.get_session("s-ov").unwrap().unwrap();
        assert_eq!(row.model_override.as_deref(), Some("p:1:glm-5.3"));
    }
}

// ---------------------------------------------------------------------------
// B 批：subagent.wait（等待子任务/委派 run 终态并取回结果）
// ---------------------------------------------------------------------------

/// 出一轮 subagent.wait 工具调用、其余纯文本收尾的假模型（args 可脚本化）
struct FakeWaitModel {
    calls: AtomicUsize,
    args: String,
}
impl ChatClient for FakeWaitModel {
    fn chat(
        &self,
        _req: &ChatRequest,
    ) -> Result<
        Box<dyn Iterator<Item = Result<StreamEvent, bbrt_aigw::AigwError>> + Send>,
        bbrt_aigw::AigwError,
    > {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        let events: Vec<Result<StreamEvent, bbrt_aigw::AigwError>> = if n == 0 {
            vec![
                Ok(StreamEvent::ToolCallBegin {
                    index: 0,
                    id: "call-w1".into(),
                    name: "subagent.wait".into(),
                }),
                Ok(StreamEvent::ToolCallDelta {
                    index: 0,
                    args_delta: self.args.clone(),
                }),
                Ok(StreamEvent::Done {
                    finish: FinishReason::ToolCalls,
                    usage: Usage {
                        prompt_tokens: 10,
                        completion_tokens: 4,
                        cached_tokens: None,
                    },
                    model: None,
                }),
            ]
        } else {
            vec![
                Ok(StreamEvent::TextDelta {
                    text: "拿到结果了".into(),
                }),
                Ok(StreamEvent::Done {
                    finish: FinishReason::Stop,
                    usage: Usage {
                        prompt_tokens: 10,
                        completion_tokens: 4,
                        cached_tokens: None,
                    },
                    model: None,
                }),
            ]
        };
        Ok(Box::new(events.into_iter()))
    }
}

/// 带 run 快照表的假 WAL（run_snapshot 查表；append 丢弃）
struct SnapLog {
    rows: Mutex<std::collections::HashMap<String, bbrt_session::loop_runner::EventRunSnapshot>>,
}
impl EventLog for SnapLog {
    fn append(&self, _session_id: &str, _t: &str, _p: &str) {}
    fn run_snapshot(&self, run_id: &str) -> Option<bbrt_session::loop_runner::EventRunSnapshot> {
        self.rows.lock().unwrap().get(run_id).cloned()
    }
}

fn wait_deps(model: Arc<FakeWaitModel>, wal: Arc<SnapLog>, sink: Arc<CollectSink>) -> LoopDeps {
    LoopDeps {
        model,
        tools: Arc::new(FakeTools {
            confirm: false,
            executed: Mutex::new(vec![]),
            fail: false,
        }),
        memory: None,
        wal,
        sink,
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig::default(),
        hooks: bbrt_session::hooks::HookSys::offline(),
    }
}

/// 已完成 run：立即返回结果摘要（terminal 命令带 exit 摘要）
#[test]
fn subagent_wait_finished_run_returns_result() {
    let sink = Arc::new(CollectSink::default());
    let model = Arc::new(FakeWaitModel {
        calls: AtomicUsize::new(0),
        args: r#"{"run_id":"r-ab12cd34"}"#.into(),
    });
    let wal = Arc::new(SnapLog {
        rows: Mutex::new(
            [(
                "r-ab12cd34".to_string(),
                bbrt_session::loop_runner::EventRunSnapshot {
                    status: "done".into(),
                    kind: "terminal".into(),
                    summary: "构建完成：cargo test 51 passed（exit 0）".into(),
                },
            )]
            .into_iter()
            .collect(),
        ),
    });
    let d = wait_deps(model, wal, sink.clone());
    let mut runner = SessionRunner::new("s-w1".into(), "/tmp/ws".into(), PermissionMode::Ask, None);
    let report = runner.run_turn("等那个后台命令的结果", &d, None);
    assert_eq!(report.tool_calls, 1);
    let evs = events_of(sink.as_ref());
    assert!(
        evs.iter().any(|e| matches!(
            e,
            SessionEvent::ToolResult { summary, .. }
                if summary.contains("[命令完成·done]") && summary.contains("cargo test 51 passed")
        )),
        "应返回后台命令结果摘要: {evs:?}"
    );
}

/// 未知 run：8002 拒绝（不挂起不误等）
#[test]
fn subagent_wait_unknown_run_rejected() {
    let sink = Arc::new(CollectSink::default());
    let model = Arc::new(FakeWaitModel {
        calls: AtomicUsize::new(0),
        args: r#"{"run_id":"r-nope"}"#.into(),
    });
    let wal = Arc::new(SnapLog {
        rows: Mutex::new(std::collections::HashMap::new()),
    });
    let d = wait_deps(model, wal, sink.clone());
    let mut runner = SessionRunner::new("s-w2".into(), "/tmp/ws".into(), PermissionMode::Ask, None);
    let report = runner.run_turn("等结果", &d, None);
    assert_eq!(report.tool_calls, 1);
    let evs = events_of(sink.as_ref());
    assert!(
        evs.iter().any(|e| matches!(
            e,
            SessionEvent::ToolResult { summary, .. } if summary.contains("未知 run r-nope")
        )),
        "未知 run 应 8002 拒绝: {evs:?}"
    );
}

// ---------------------------------------------------------------------------
// 统一后台任务体系：run_command background + task.wait 对 terminal
// ---------------------------------------------------------------------------

/// 真存 run 状态的假 WAL（run_start/run_end/run_snapshot 落 HashMap——
/// 后台线程与断言侧共享所见）
struct BgStoreLog {
    rows: Mutex<std::collections::HashMap<String, bbrt_session::loop_runner::EventRunSnapshot>>,
    seq: AtomicUsize,
}
impl EventLog for BgStoreLog {
    fn append(&self, _session_id: &str, _t: &str, _p: &str) {}
    fn next_task_id(&self, kind: &str) -> Option<String> {
        let n = self.seq.fetch_add(1, Ordering::Relaxed);
        Some(format!("{kind}-test{:04}", n))
    }
    fn run_start(&self, run: &bbrt_session::loop_runner::RunStart) {
        self.rows.lock().unwrap().insert(
            run.run_id.clone(),
            bbrt_session::loop_runner::EventRunSnapshot {
                status: "running".into(),
                kind: run.kind.to_string(),
                summary: String::new(),
            },
        );
    }
    fn run_end(&self, run_id: &str, end: &bbrt_session::loop_runner::RunEnd<'_>) {
        let mut rows = self.rows.lock().unwrap();
        if let Some(snap) = rows.get_mut(run_id) {
            snap.status = end.status.to_string();
            snap.summary = end.summary.to_string();
        }
    }
    fn run_snapshot(&self, run_id: &str) -> Option<bbrt_session::loop_runner::EventRunSnapshot> {
        self.rows.lock().unwrap().get(run_id).cloned()
    }
}

/// spawn_background 真起 /bin/sh 的假执行器（其余同 FakeTools 语义）
struct BgShellTools;
impl ToolExecutor for BgShellTools {
    fn check(&self, _mode: PermissionMode, _call: &ToolInvocation) -> CheckOutcome {
        CheckOutcome::Allow {
            source: "matrix".into(),
        }
    }
    fn execute(&self, _mode: PermissionMode, _call: &ToolInvocation) -> ToolOutcome {
        ToolOutcome::Ok {
            summary: "不应走到同步执行".into(),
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
    fn tool_specs(&self) -> Vec<ToolSpec> {
        vec![]
    }
    fn spawn_background(
        &self,
        _call: &ToolInvocation,
    ) -> Result<bbrt_sec::sandbox::DetachedCommand, String> {
        let spec = bbrt_sec::sandbox::RunSpec {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "echo bg-hello-world".into()],
            cwd: None,
            env: vec![],
            raw_arg: None,
        };
        bbrt_sec::sandbox::DetachedCommand::spawn(&spec, &bbrt_sec::sandbox::RunOpts::default())
    }
    /// hybrid：直接 StillRunning（模拟同步等待到阈值未完——转后台路径）
    fn execute_or_handoff(
        &self,
        mode: PermissionMode,
        call: &ToolInvocation,
        _wait_secs: u64,
    ) -> bbrt_session::CommandHandoff {
        match self.spawn_background(call) {
            Ok(det) => bbrt_session::CommandHandoff::StillRunning(det),
            Err(_) => bbrt_session::CommandHandoff::Done(self.execute(mode, call)),
        }
    }
}

/// background=true：立即返回任务 id（turn 不等命令）+ 后台线程落终态（含输出）
#[test]
fn run_command_background_returns_task_id_and_finishes() {
    let sink = Arc::new(CollectSink::default());
    // FakeModel 的 args 是 {"path":"foo.txt"}——需要 background:true，换脚本化模型
    struct BgModel {
        calls: AtomicUsize,
    }
    impl ChatClient for BgModel {
        fn chat(
            &self,
            _req: &ChatRequest,
        ) -> Result<
            Box<dyn Iterator<Item = Result<StreamEvent, bbrt_aigw::AigwError>> + Send>,
            bbrt_aigw::AigwError,
        > {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            let events: Vec<Result<StreamEvent, bbrt_aigw::AigwError>> = if n == 0 {
                vec![
                    Ok(StreamEvent::ToolCallBegin {
                        index: 0,
                        id: "call-bg1".into(),
                        name: "run_command".into(),
                    }),
                    Ok(StreamEvent::ToolCallDelta {
                        index: 0,
                        args_delta: r#"{"command":"echo bg-hello-world","background":true}"#.into(),
                    }),
                    Ok(StreamEvent::Done {
                        finish: FinishReason::ToolCalls,
                        usage: Usage {
                            prompt_tokens: 10,
                            completion_tokens: 4,
                            cached_tokens: None,
                        },
                        model: None,
                    }),
                ]
            } else {
                vec![
                    Ok(StreamEvent::TextDelta {
                        text: "已转后台".into(),
                    }),
                    Ok(StreamEvent::Done {
                        finish: FinishReason::Stop,
                        usage: Usage {
                            prompt_tokens: 10,
                            completion_tokens: 4,
                            cached_tokens: None,
                        },
                        model: None,
                    }),
                ]
            };
            Ok(Box::new(events.into_iter()))
        }
    }
    let model = Arc::new(BgModel {
        calls: AtomicUsize::new(0),
    });
    let wal = Arc::new(BgStoreLog {
        rows: Mutex::new(std::collections::HashMap::new()),
        seq: AtomicUsize::new(0),
    });
    let d = LoopDeps {
        model,
        tools: Arc::new(BgShellTools),
        memory: None,
        wal: wal.clone(),
        sink: sink.clone(),
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig::default(),
        hooks: bbrt_session::hooks::HookSys::offline(),
    };
    let started = std::time::Instant::now();
    let mut runner = SessionRunner::new(
        "s-bg1".into(),
        "/tmp/ws".into(),
        PermissionMode::FullAuto,
        None,
    );
    let report = runner.run_turn("后台跑个构建", &d, None);
    // turn 立即收口（不等命令：echo 秒完，此处断言主要防回归成同步长等）
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(report.tool_calls, 1);
    let evs = events_of(sink.as_ref());
    assert!(
        evs.iter().any(|e| matches!(
            e,
            SessionEvent::ToolResult { summary, .. }
                if summary.contains("[后台执行中]") && summary.contains("terminal-") && summary.contains("task.wait")
        )),
        "应立即返回 terminal- 任务 id: 见事件流"
    );
    // 后台线程落终态：轮询至多 3s
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let mut final_snap = None;
    while std::time::Instant::now() < deadline {
        let task_id = wal
            .rows
            .lock()
            .unwrap()
            .keys()
            .find(|k| k.starts_with("terminal-"))
            .cloned()
            .unwrap_or_default();
        let snap = wal.run_snapshot(&task_id);
        if let Some(s) = snap {
            if s.status != "running" {
                final_snap = Some(s);
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let snap = final_snap.expect("后台线程应在 3s 内落终态");
    assert_eq!(snap.status, "done");
    assert!(
        snap.summary.contains("bg-hello-world"),
        "摘要应含输出: {}",
        snap.summary
    );
}

/// hybrid：同步 run_command（无 background）到阈值自动转后台——返回任务 id
/// 「自动转后台」文案 + 后台线程落终态
#[test]
fn run_command_sync_times_out_into_background() {
    let sink = Arc::new(CollectSink::default());
    struct SyncBgModel {
        calls: AtomicUsize,
    }
    impl ChatClient for SyncBgModel {
        fn chat(
            &self,
            _req: &ChatRequest,
        ) -> Result<
            Box<dyn Iterator<Item = Result<StreamEvent, bbrt_aigw::AigwError>> + Send>,
            bbrt_aigw::AigwError,
        > {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            let events: Vec<Result<StreamEvent, bbrt_aigw::AigwError>> = if n == 0 {
                vec![
                    Ok(StreamEvent::ToolCallBegin {
                        index: 0,
                        id: "call-sbg1".into(),
                        name: "run_command".into(),
                    }),
                    Ok(StreamEvent::ToolCallDelta {
                        index: 0,
                        args_delta: r#"{"command":"cargo build --release"}"#.into(),
                    }),
                    Ok(StreamEvent::Done {
                        finish: FinishReason::ToolCalls,
                        usage: Usage {
                            prompt_tokens: 10,
                            completion_tokens: 4,
                            cached_tokens: None,
                        },
                        model: None,
                    }),
                ]
            } else {
                vec![
                    Ok(StreamEvent::TextDelta {
                        text: "转后台了".into(),
                    }),
                    Ok(StreamEvent::Done {
                        finish: FinishReason::Stop,
                        usage: Usage {
                            prompt_tokens: 10,
                            completion_tokens: 4,
                            cached_tokens: None,
                        },
                        model: None,
                    }),
                ]
            };
            Ok(Box::new(events.into_iter()))
        }
    }
    let model = Arc::new(SyncBgModel {
        calls: AtomicUsize::new(0),
    });
    let wal = Arc::new(BgStoreLog {
        rows: Mutex::new(std::collections::HashMap::new()),
        seq: AtomicUsize::new(0),
    });
    let d = LoopDeps {
        model,
        tools: Arc::new(BgShellTools),
        memory: None,
        wal: wal.clone(),
        sink: sink.clone(),
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig::default(),
        hooks: bbrt_session::hooks::HookSys::offline(),
    };
    let mut runner = SessionRunner::new(
        "s-sbg1".into(),
        "/tmp/ws".into(),
        PermissionMode::FullAuto,
        None,
    );
    let report = runner.run_turn("跑个构建", &d, None);
    assert_eq!(report.tool_calls, 1);
    let evs = events_of(sink.as_ref());
    assert!(
        evs.iter().any(|e| matches!(
            e,
            SessionEvent::ToolResult { summary, .. }
                if summary.contains("自动转后台") && summary.contains("terminal-") && summary.contains("task.wait")
        )),
        "同步超时应转后台返回任务 id"
    );
    // 后台线程落终态（echo 秒完）
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let mut done = false;
    while std::time::Instant::now() < deadline {
        let rows = wal.rows.lock().unwrap();
        if rows
            .values()
            .any(|s| s.status == "done" && s.summary.contains("bg-hello-world"))
        {
            done = true;
            break;
        }
        drop(rows);
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(done, "后台线程应落 done 终态含输出");
}

/// 缺口修复回归（2026-11-24）：run_command background:true 必须先过 gate——
/// 原实现后台拦截在 check 之前=后台命令免审直跑（ask 档 rm 也能 spawn）。
/// Deny 执行器下：命令被拒、无 terminal- 任务落库、spawn 不发生
#[test]
fn run_command_background_must_pass_gate() {
    use std::sync::atomic::AtomicUsize;
    let sink = Arc::new(CollectSink::default());
    struct DenyTools {
        checks: AtomicUsize,
    }
    impl ToolExecutor for DenyTools {
        fn check(&self, _mode: PermissionMode, _call: &ToolInvocation) -> CheckOutcome {
            self.checks.fetch_add(1, Ordering::SeqCst);
            CheckOutcome::Deny {
                code: 8002,
                message: "缺少权限点 agent:tool:run_command".into(),
            }
        }
        fn execute(&self, _mode: PermissionMode, _call: &ToolInvocation) -> ToolOutcome {
            ToolOutcome::Ok {
                summary: "不应走到同步执行".into(),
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
        fn tool_specs(&self) -> Vec<ToolSpec> {
            vec![]
        }
        fn spawn_background(
            &self,
            _call: &ToolInvocation,
        ) -> Result<bbrt_sec::sandbox::DetachedCommand, String> {
            panic!("gate 拒绝后不得 spawn 后台命令");
        }
    }
    struct BgDenyModel {
        calls: AtomicUsize,
    }
    impl ChatClient for BgDenyModel {
        fn chat(
            &self,
            _req: &ChatRequest,
        ) -> Result<
            Box<dyn Iterator<Item = Result<StreamEvent, bbrt_aigw::AigwError>> + Send>,
            bbrt_aigw::AigwError,
        > {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            let events: Vec<Result<StreamEvent, bbrt_aigw::AigwError>> = if n == 0 {
                vec![
                    Ok(StreamEvent::ToolCallBegin {
                        index: 0,
                        id: "call-bgd1".into(),
                        name: "run_command".into(),
                    }),
                    Ok(StreamEvent::ToolCallDelta {
                        index: 0,
                        args_delta: r#"{"command":"rm -rf /tmp/x","background":true}"#.into(),
                    }),
                    Ok(StreamEvent::Done {
                        finish: FinishReason::ToolCalls,
                        usage: Usage {
                            prompt_tokens: 10,
                            completion_tokens: 4,
                            cached_tokens: None,
                        },
                        model: None,
                    }),
                ]
            } else {
                vec![Ok(StreamEvent::Done {
                    finish: FinishReason::Stop,
                    usage: Usage {
                        prompt_tokens: 10,
                        completion_tokens: 4,
                        cached_tokens: None,
                    },
                    model: None,
                })]
            };
            Ok(Box::new(events.into_iter()))
        }
    }
    let tools = Arc::new(DenyTools {
        checks: AtomicUsize::new(0),
    });
    let wal = Arc::new(BgStoreLog {
        rows: Mutex::new(std::collections::HashMap::new()),
        seq: AtomicUsize::new(0),
    });
    let d = LoopDeps {
        model: Arc::new(BgDenyModel {
            calls: AtomicUsize::new(0),
        }),
        tools: Arc::clone(&tools) as Arc<dyn ToolExecutor>,
        memory: None,
        wal: wal.clone(),
        sink: sink.clone(),
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig::default(),
        hooks: bbrt_session::hooks::HookSys::offline(),
    };
    let mut runner =
        SessionRunner::new("s-bgd1".into(), "/tmp/ws".into(), PermissionMode::Ask, None);
    let report = runner.run_turn("后台跑个删除", &d, None);
    // gate 必须被咨询（原实现后台路径零 check）
    assert!(
        tools.checks.load(Ordering::SeqCst) >= 1,
        "后台命令必须先过 gate"
    );
    // 无 terminal- 任务落库（spawn 未发生）
    assert!(
        !wal.rows
            .lock()
            .unwrap()
            .keys()
            .any(|k| k.starts_with("terminal-")),
        "gate 拒绝后不得 spawn 后台任务"
    );
    // 工具结果为拒（模型可感知并转告用户）
    let evs = events_of(sink.as_ref());
    assert!(
        evs.iter()
            .any(|e| matches!(e, SessionEvent::ToolResult { ok: false, .. })),
        "应回工具失败结果: {report:?}"
    );
}

/// task.wait 对 terminal 任务：已完成立即返回 [命令完成·done] + 输出
#[test]
fn task_wait_terminal_task_returns_output() {
    let sink = Arc::new(CollectSink::default());
    let model = Arc::new(FakeWaitModel {
        calls: AtomicUsize::new(0),
        args: r#"{"run_id":"terminal-ab01"}"#.into(),
    });
    let wal = Arc::new(SnapLog {
        rows: Mutex::new(
            [(
                "terminal-ab01".to_string(),
                bbrt_session::loop_runner::EventRunSnapshot {
                    status: "done".into(),
                    kind: "terminal".into(),
                    summary: "bg-hello-world\n[exit_code=0]".into(),
                },
            )]
            .into_iter()
            .collect(),
        ),
    });
    let d = wait_deps(model, wal, sink.clone());
    let mut runner =
        SessionRunner::new("s-tw1".into(), "/tmp/ws".into(), PermissionMode::Ask, None);
    let report = runner.run_turn("等命令结果", &d, None);
    assert_eq!(report.tool_calls, 1);
    let evs = events_of(sink.as_ref());
    assert!(
        evs.iter().any(|e| matches!(
            e,
            SessionEvent::ToolResult { summary, .. }
                if summary.contains("[命令完成·done]") && summary.contains("bg-hello-world")
        )),
        "task.wait 应返回命令输出: {evs:?}"
    );
}

// ---------------------------------------------------------------------------
// D35 定时任务无人值守：工具面剔除 ask_user + 硬调防御
// ---------------------------------------------------------------------------

/// 记录模型请求里的工具面（断言过滤用）
struct RecordingModel {
    tools: Mutex<Vec<String>>,
}
impl ChatClient for RecordingModel {
    fn chat(
        &self,
        req: &ChatRequest,
    ) -> Result<
        Box<dyn Iterator<Item = Result<StreamEvent, bbrt_aigw::AigwError>> + Send>,
        bbrt_aigw::AigwError,
    > {
        *self.tools.lock().unwrap() = req.tools.iter().map(|t| t.name.clone()).collect();
        let events: Vec<Result<StreamEvent, bbrt_aigw::AigwError>> = vec![
            Ok(StreamEvent::TextDelta { text: "ok".into() }),
            Ok(StreamEvent::Done {
                finish: FinishReason::Stop,
                usage: Usage {
                    prompt_tokens: 1,
                    completion_tokens: 1,
                    cached_tokens: None,
                },
                model: None,
            }),
        ];
        Ok(Box::new(events.into_iter()))
    }
}

#[test]
fn unattended_filters_ask_user_tool_spec() {
    let sink = Arc::new(CollectSink::default());
    let model = Arc::new(RecordingModel {
        tools: Mutex::new(vec![]),
    });
    let tools = Arc::new(FakeTools {
        confirm: false,
        executed: Mutex::new(vec![]),
        fail: false,
    });
    let d = deps(model.clone(), tools, sink, None);
    let mut runner = SessionRunner::new("s-tools".into(), String::new(), PermissionMode::Ask, None);
    runner.unattended = true;
    let _ = runner.run_turn("列一下工具", &d, None);
    let names = model.tools.lock().unwrap().clone();
    assert!(
        names.contains(&"read_file".to_string()),
        "普通工具应保留: {names:?}"
    );
    assert!(
        !names.contains(&"ask_user".to_string()),
        "无人值守应剔除 ask_user: {names:?}"
    );
}

#[test]
fn unattended_blocks_ask_user_call_without_clarify_event() {
    let sink = Arc::new(CollectSink::default());
    let model = Arc::new(FakeClarifyModel {
        calls: AtomicUsize::new(0),
        ask_args: GOOD_ASK_ARGS.into(),
    });
    let tools = Arc::new(FakeTools {
        confirm: false,
        executed: Mutex::new(vec![]),
        fail: false,
    });
    let d = deps(model, tools, sink.clone(), None);
    let mut runner = SessionRunner::new("s-block".into(), String::new(), PermissionMode::Ask, None);
    runner.unattended = true;
    let rep = runner.run_turn("无人值守跑一下", &d, None);
    assert_eq!(rep.tool_calls, 1);
    let evts = events_of(&sink);
    assert!(
        !evts
            .iter()
            .any(|e| matches!(e, SessionEvent::ClarifyRequest { .. })),
        "无人值守不应发 clarify.request: {evts:?}"
    );
}

/// D55 无人值守审批自动拒绝（2026-12-18 拍板）：gate 返回 NeedConfirm 的工具在
/// 无人值守会话里不得进 waiting_permission、不得发 PermissionRequest、不得执行——
/// 直接以「用户拒绝」同变体（Rejected 8002）回模型，WAL 落 permission.auto_denied，
/// 会话正常收口不挂起（此前无限轮询等宿主回执）
#[test]
fn unattended_auto_denies_need_confirm_without_waiting() {
    struct CountingLog(Mutex<Vec<(String, String)>>);
    impl EventLog for CountingLog {
        fn append(&self, session_id: &str, t: &str, _p: &str) {
            self.0
                .lock()
                .unwrap()
                .push((session_id.to_string(), t.to_string()));
        }
    }
    let log = Arc::new(CountingLog(Mutex::new(vec![])));
    let sink = Arc::new(CollectSink::default());
    let model = Arc::new(FakeModel {
        calls: AtomicUsize::new(0),
        tool_name: Some("run_command".into()),
    });
    let tools = Arc::new(FakeTools {
        confirm: true,
        executed: Mutex::new(vec![]),
        fail: false,
    });
    let d = LoopDeps {
        model,
        tools: tools.clone(),
        memory: None,
        wal: log.clone(),
        sink: sink.clone(),
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig::default(),
        hooks: bbrt_session::hooks::HookSys::offline(),
    };
    let mut runner = SessionRunner::new(
        "s-autodeny".into(),
        "/tmp/ws".into(),
        PermissionMode::Ask,
        None,
    );
    runner.unattended = true;
    let rep = runner.run_turn("无人值守跑个命令", &d, None);
    assert_eq!(rep.tool_calls, 1);
    assert!(
        tools.executed.lock().unwrap().is_empty(),
        "自动拒绝后不得执行"
    );
    let evts = events_of(&sink);
    assert!(
        !evts
            .iter()
            .any(|e| matches!(e, SessionEvent::PermissionRequest { .. })),
        "无人值守不应发 permission.request: {evts:?}"
    );
    assert_states_in_order(&evts, &["running", "idle"]);
    let wal = log.0.lock().unwrap();
    assert!(
        wal.iter().any(|(_, t)| t == "permission.auto_denied"),
        "WAL 须落 permission.auto_denied: {wal:?}"
    );
}

/// 场景落库（2026-11-23）：embedded 场景 form=embedded + conv_id 落库；
/// 任务/项目落 workbench（表 CHECK IN('embedded','workbench')）——复活路径
/// 按库行还原场景，不依赖前端 IDB 映射
#[test]
fn manager_persists_scene_form_and_conv_id() {
    use bbrt_session::manager::SessionManager;
    use bbrt_store::Store;

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Mutex::new(Store::open(&tmp.path().join("t.db")).unwrap()));
    let mk_deps = |sink: Arc<CollectSink>| LoopDeps {
        model: Arc::new(FakeModel {
            calls: AtomicUsize::new(0),
            tool_name: None,
        }),
        tools: Arc::new(FakeTools {
            confirm: false,
            executed: Mutex::new(vec![]),
            fail: false,
        }),
        memory: None,
        wal: Arc::new(NoopEventLog),
        sink,
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig::default(),
        hooks: bbrt_session::hooks::HookSys::offline(),
    };
    // embedded：form=embedded + conv_id
    {
        let mgr = SessionManager::new(
            mk_deps(Arc::new(CollectSink::default())),
            Some(store.clone()),
        );
        mgr.start(
            "s-emb-db".into(),
            StartParams {
                workspace: String::new(),
                mode: PermissionMode::Ask,
                model_override: None,
                title: "与张三的对话".into(),
                restored: None,
                unattended: false,
                scene: Scene::Embedded {
                    conv_id: "886".into(),
                    conv_type: "group".into(),
                },
                display_name: None,
            },
        )
        .unwrap();
        let row = store
            .lock()
            .unwrap()
            .get_session("s-emb-db")
            .unwrap()
            .unwrap();
        assert_eq!(row.form, "embedded");
        assert_eq!(row.conv_id.as_deref(), Some("886"));
    }
    // 任务/项目：form=workbench、无 conv_id（CHECK 约束域内）
    for (sid, ws, scene) in [
        ("s-task-db", String::new(), Scene::Task),
        ("s-proj-db", "/ws".to_string(), Scene::Project),
    ] {
        let mgr = SessionManager::new(
            mk_deps(Arc::new(CollectSink::default())),
            Some(store.clone()),
        );
        mgr.start(
            sid.into(),
            StartParams {
                workspace: ws,
                mode: PermissionMode::Ask,
                model_override: None,
                title: "t".into(),
                restored: None,
                unattended: false,
                scene,
                display_name: None,
            },
        )
        .unwrap();
        let row = store.lock().unwrap().get_session(sid).unwrap().unwrap();
        assert_eq!(row.form, "workbench");
        assert_eq!(row.conv_id, None);
    }
}

// ---------------------------------------------------------------------------
// 汇报缺失兜底（D42 §4.7）：工作回合最终文本为空/过短 → 在其后追加一条 user 轮
// 提醒「给用户汇报」再跑一步，每回合最多一次；记账工具不算干活
// ---------------------------------------------------------------------------

/// 剧本步：一次工具调用（指定工具名）、一段纯文本（finish=stop）、
/// 「一段正文 + 一次工具调用」同一步发出（真实模型常见：边叙述边干活），
/// 或一次 `todo` 调用（参数原样给定，D42 §4.8 计划清单）
enum Step {
    Tool(&'static str),
    Text(&'static str),
    ToolText(&'static str, &'static str),
    Todo(&'static str),
}

/// 充分的最终汇报（≥40 字）
const LONG_REPORT: &str =
    "已完成收口记录门的改造：改了 loop_runner.rs 与测试，cargo test 全绿。剩余：真机验证由你执行。";

/// 按剧本回放并捕获每次请求的消息序列（role, 文本）
struct ReportModel {
    calls: AtomicUsize,
    steps: Vec<Step>,
    seen: Mutex<Vec<Vec<(String, String)>>>,
}

impl ChatClient for ReportModel {
    fn chat(
        &self,
        req: &ChatRequest,
    ) -> Result<
        Box<dyn Iterator<Item = Result<StreamEvent, bbrt_aigw::AigwError>> + Send>,
        bbrt_aigw::AigwError,
    > {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        self.seen.lock().unwrap().push(
            req.messages
                .iter()
                .map(|m| (m.role.clone(), m.content.text().to_string()))
                .collect(),
        );
        let usage = Usage {
            prompt_tokens: 1,
            completion_tokens: 1,
            cached_tokens: None,
        };
        let stop = |text: &str, usage: Usage| {
            vec![
                Ok(StreamEvent::TextDelta { text: text.into() }),
                Ok(StreamEvent::Done {
                    finish: FinishReason::Stop,
                    usage,
                    model: None,
                }),
            ]
        };
        let events: Vec<Result<StreamEvent, bbrt_aigw::AigwError>> = match self.steps.get(n) {
            Some(Step::Tool(name)) => vec![
                Ok(StreamEvent::ToolCallBegin {
                    index: 0,
                    id: format!("c{n}"),
                    name: (*name).into(),
                }),
                Ok(StreamEvent::ToolCallDelta {
                    index: 0,
                    args_delta: "{\"path\":\"a\"}".into(),
                }),
                Ok(StreamEvent::Done {
                    finish: FinishReason::ToolCalls,
                    usage,
                    model: None,
                }),
            ],
            Some(Step::ToolText(name, text)) => vec![
                Ok(StreamEvent::TextDelta {
                    text: (*text).into(),
                }),
                Ok(StreamEvent::ToolCallBegin {
                    index: 0,
                    id: format!("c{n}"),
                    name: (*name).into(),
                }),
                Ok(StreamEvent::ToolCallDelta {
                    index: 0,
                    args_delta: "{\"path\":\"a\"}".into(),
                }),
                Ok(StreamEvent::Done {
                    finish: FinishReason::ToolCalls,
                    usage,
                    model: None,
                }),
            ],
            Some(Step::Todo(args)) => vec![
                Ok(StreamEvent::ToolCallBegin {
                    index: 0,
                    id: format!("c{n}"),
                    name: "todo".into(),
                }),
                Ok(StreamEvent::ToolCallDelta {
                    index: 0,
                    args_delta: (*args).into(),
                }),
                Ok(StreamEvent::Done {
                    finish: FinishReason::ToolCalls,
                    usage,
                    model: None,
                }),
            ],
            Some(Step::Text(t)) => stop(t, usage),
            None => stop("（剧本耗尽）", usage),
        };
        Ok(Box::new(events.into_iter()))
    }
}

/// 跑一个回合，返回（回合报告，各次请求的消息序列）
fn run_report_script(
    steps: Vec<Step>,
) -> (
    bbrt_session::loop_runner::TurnReport,
    Vec<Vec<(String, String)>>,
) {
    let (reports, seen) = run_report_turns(vec![steps]);
    (reports.into_iter().next().expect("一个回合一份报告"), seen)
}

/// 同一个 runner 连跑多个回合（每个内层 Vec 一个回合；剧本按调用次序连续消耗），
/// 返回各回合报告与全部请求的消息序列
fn run_report_turns(
    turns: Vec<Vec<Step>>,
) -> (
    Vec<bbrt_session::loop_runner::TurnReport>,
    Vec<Vec<(String, String)>>,
) {
    let turn_count = turns.len();
    let script: Vec<Step> = turns.into_iter().flatten().collect();
    let model = Arc::new(ReportModel {
        calls: AtomicUsize::new(0),
        steps: script,
        seen: Mutex::new(vec![]),
    });
    let tools = Arc::new(FakeTools {
        confirm: false,
        executed: Mutex::new(vec![]),
        fail: false,
    });
    let sink = Arc::new(CollectSink::default());
    let d = deps(model.clone(), tools, sink, None);
    let mut runner = SessionRunner::new("s-report".into(), "/ws".into(), PermissionMode::Ask, None);
    let reports = (0..turn_count)
        .map(|i| runner.run_turn(&format!("第 {i} 轮"), &d, None))
        .collect();
    let seen = model.seen.lock().unwrap().clone();
    (reports, seen)
}

fn note_count(msgs: &[(String, String)]) -> usize {
    msgs.iter()
        .filter(|(_, t)| t.contains("Give the user the report"))
        .count()
}

/// 干了活、最终文本过短 → 追加一次提醒；提醒之后给出完整汇报才收口
#[test]
fn report_missing_nudge_once_after_work() {
    let (report, seen) = run_report_script(vec![
        Step::Tool("write_file"),
        Step::Text("完成了。"),
        Step::Text(LONG_REPORT),
    ]);
    assert_eq!(seen.len(), 3, "写文件 → 过短收口被提醒 → 汇报");
    // 第二次请求以工具结果收尾；模型给出过短文本后不直接收口
    assert_eq!(seen[1].last().unwrap().0, "tool");
    // 第三次请求：过短文本之后紧跟一条 user 轮提醒（不是追加在更早的工具结果尾部）
    let n = seen[2].len();
    assert_eq!(seen[2][n - 2].0, "assistant");
    assert_eq!(seen[2][n - 2].1, "完成了。");
    assert_eq!(seen[2][n - 1].0, "user");
    assert!(seen[2][n - 1].1.contains("not the user"));
    assert!(report.report_nudged);
    assert_eq!(report.work_writes, 1);
    assert_eq!(report.steps, 3);
}

/// 最终文本充分 → 不提醒
#[test]
fn report_sufficient_no_nudge() {
    let (report, seen) = run_report_script(vec![Step::Tool("write_file"), Step::Text(LONG_REPORT)]);
    assert_eq!(seen.len(), 2);
    assert!(!report.report_nudged);
    assert_eq!(note_count(&seen[1]), 0);
}

/// 总结在回合更早已给出、收尾只剩一句短话 → 不提醒（ZCode 真实数据：自然收口且
/// 最终文本不足 40 字的 41 个工作回合里 35 个是这种形态——按最终文本判会多提醒 35 次）
#[test]
fn report_earlier_in_turn_short_tail_no_nudge() {
    let (report, seen) = run_report_script(vec![
        Step::ToolText("read_file", LONG_REPORT),
        Step::Tool("write_file"),
        Step::Text("已记录。"),
    ]);
    assert_eq!(seen.len(), 3, "总结在前、收尾一句在后：不该被要求重写汇报");
    assert!(!report.report_nudged);
    assert_eq!(note_count(&seen[2]), 0);
    assert_eq!(report.max_text_chars, LONG_REPORT.chars().count());
}

/// 纯问答（没干活）→ 短回答是正常的，不提醒
#[test]
fn report_nudge_skipped_without_work() {
    let (report, seen) = run_report_script(vec![Step::Text("好的。")]);
    assert_eq!(seen.len(), 1);
    assert!(!report.report_nudged);
}

/// 提醒过一次仍过短 → 直接收口，不循环
#[test]
fn report_nudge_at_most_once() {
    let (report, seen) = run_report_script(vec![
        Step::Tool("write_file"),
        Step::Text("完成了。"),
        Step::Text("好了。"),
    ]);
    assert_eq!(seen.len(), 3);
    assert_eq!(note_count(&seen[2]), 1);
    assert!(report.report_nudged);
}

/// 以问号收尾的短文本是向用户提问，不算汇报缺失
#[test]
fn report_nudge_skips_question() {
    let (report, seen) = run_report_script(vec![
        Step::Tool("write_file"),
        Step::Text("要用方案 A 还是 B？"),
    ]);
    assert_eq!(seen.len(), 2);
    assert!(!report.report_nudged);
}

/// 记账工具（记忆/台账）不算干活：只存了记忆就过短收口，不提醒
#[test]
fn bookkeeping_is_not_work() {
    let (report, seen) = run_report_script(vec![Step::Tool("memory_save"), Step::Text("完成了。")]);
    assert_eq!(seen.len(), 2);
    assert_eq!(report.work_ok, 0);
    assert_eq!(report.work_writes, 0);
    assert!(!report.report_nudged);
}

fn ledger_note_count(msgs: &[(String, String)]) -> usize {
    msgs.iter()
        .filter(|(_, t)| t.contains("The ledger update is recorded"))
        .count()
}

/// 台账收尾提醒（D42 §4.9）：本批最后一个工具是 progress_update 且成功 → 工具结果后
/// 追加一条 user 轮把最终轮拉回「回答原始请求」；非台账工具后不追加；再次写台账再追加
#[test]
fn ledger_final_note_after_progress_update() {
    let (report, seen) = run_report_script(vec![
        Step::Tool("write_file"),
        Step::Tool("progress_update"),
        Step::Tool("read_file"),
        Step::Tool("progress_update"),
        Step::Text(LONG_REPORT),
    ]);
    assert_eq!(seen.len(), 5, "写文件 → 台账 → 读文件 → 台账 → 最终消息");
    // 第三次请求尾部：assistant(台账调用) → tool 结果 → user 轮提醒（不多跑一轮）
    let n = seen[2].len();
    assert_eq!(seen[2][n - 3].0, "assistant");
    assert_eq!(seen[2][n - 2].0, "tool");
    assert_eq!(seen[2][n - 1].0, "user");
    assert!(seen[2][n - 1].1.contains("not a restatement of the ledger"));
    assert_eq!(ledger_note_count(&seen[2]), 1);
    // 非台账工具收尾的那一轮：仍以工具结果收尾，提醒不增
    assert_eq!(seen[3].last().unwrap().0, "tool");
    assert_eq!(ledger_note_count(&seen[3]), 1);
    // 再次写台账：最终轮之前再追加一次（不限每回合一次）
    assert_eq!(seen[4].last().unwrap().0, "user");
    assert_eq!(ledger_note_count(&seen[4]), 2);
    assert!(!report.interrupted);
    assert!(!report.report_nudged);
}

/// 台账被阻止（如日常会话无工作目录）：模型看到的是错误不是台账回显，不追加提醒
#[test]
fn ledger_final_note_skipped_when_blocked() {
    let model = Arc::new(ReportModel {
        calls: AtomicUsize::new(0),
        steps: vec![Step::Tool("progress_update"), Step::Text(LONG_REPORT)],
        seen: Mutex::new(vec![]),
    });
    let tools = Arc::new(FakeTools {
        confirm: false,
        executed: Mutex::new(vec![]),
        fail: true,
    });
    let sink = Arc::new(CollectSink::default());
    let d = deps(model.clone(), tools, sink, None);
    let mut runner = SessionRunner::new("s-ledger-blocked".into(), "/ws".into(), PermissionMode::Ask, None);
    let report = runner.run_turn("第 0 轮", &d, None);
    let seen = model.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[1].last().unwrap().0, "tool");
    assert_eq!(ledger_note_count(&seen[1]), 0);
    assert!(!report.interrupted);
}

/// 只读调用累计到阈值也算干活
#[test]
fn reads_reaching_threshold_count_as_work() {
    let (report, seen) = run_report_script(vec![
        Step::Tool("read_file"),
        Step::Tool("read_file"),
        Step::Tool("read_file"),
        Step::Text("完成了。"),
        Step::Text(LONG_REPORT),
    ]);
    assert_eq!(seen.len(), 5);
    assert!(report.report_nudged);
    assert_eq!(report.work_ok, 3);
    assert_eq!(report.work_writes, 0);
}

// ---------------------------------------------------------------------------
// 会话级计划清单（D42 §4.8）：todo 专用路径 + 收口时未完成项提醒（2026-12-12 已关）
// ---------------------------------------------------------------------------

const PLAN_OPEN: &str = r#"{"items":[{"content":"改自然停止分支","status":"in_progress"},{"content":"补测试","status":"pending"}]}"#;
const PLAN_DONE: &str = r#"{"items":[{"content":"改自然停止分支","status":"completed"},{"content":"补测试","status":"completed"}]}"#;
const PLAN_EMPTY: &str = r#"{"items":[]}"#;
const PLAN_NOTE_MARK: &str = "Your plan still has";

/// todo：整表替换会话计划，计数与清单作为工具结果回给模型；全完成的计划收口不提醒
#[test]
fn todo_replaces_plan_and_echoes_to_model() {
    let (report, seen) = run_report_script(vec![Step::Todo(PLAN_DONE), Step::Text(LONG_REPORT)]);
    assert_eq!(seen.len(), 2);
    let (role, summary) = &seen[1].last().unwrap();
    assert_eq!(role, "tool");
    assert!(
        summary.contains("计划已更新（2 项：已完成 2 · 进行中 0 · 待办 0）"),
        "{summary}"
    );
    assert!(summary.contains("- [x] 改自然停止分支"), "{summary}");
    assert!(!report.plan_nudged);
}

/// 收口时计划还有未完成项 → 默认不提醒（2026-12-12 关闭：现场把完整汇报顶成记账尾巴，
/// 见 PLAN_OPEN_NUDGE 注释）：汇报即最终消息，不多跑一轮，计划 chip 显示未完成项
#[test]
fn plan_open_items_not_nudged_by_default() {
    let (report, seen) = run_report_script(vec![
        Step::Todo(PLAN_OPEN),
        Step::Tool("write_file"),
        Step::Text(LONG_REPORT),
    ]);
    assert_eq!(seen.len(), 3, "todo → 写文件 → 汇报即收口");
    assert!(!seen[2].iter().any(|(_, t)| t.contains(PLAN_NOTE_MARK)));
    assert_eq!(seen[2].last().unwrap().0, "tool");
    assert!(!report.plan_nudged);
    assert!(!report.report_nudged, "回合已有成段汇报，汇报提醒也不触发");
}

/// 计划全部完成 → 不提醒
#[test]
fn plan_complete_no_nudge() {
    let (report, seen) = run_report_script(vec![
        Step::Todo(PLAN_DONE),
        Step::Tool("write_file"),
        Step::Text(LONG_REPORT),
    ]);
    assert_eq!(seen.len(), 3);
    assert!(!report.plan_nudged);
}

/// 最终文本以问号收尾=在等用户 → 即使计划有未完成项也不打扰
#[test]
fn plan_open_but_asking_user_no_nudge() {
    let (report, seen) = run_report_script(vec![
        Step::Todo(PLAN_OPEN),
        Step::Tool("write_file"),
        Step::Text("第二项要现在做吗？"),
    ]);
    assert_eq!(seen.len(), 3);
    assert!(!report.plan_nudged);
}

/// 上一回合留下的旧计划不在新回合末尾被翻出来催（提醒只针对本回合写过的计划）
#[test]
fn stale_plan_from_previous_turn_not_nudged() {
    let (reports, seen) = run_report_turns(vec![
        vec![Step::Todo(PLAN_OPEN), Step::Text("先列了计划，方向对吗？")],
        vec![Step::Tool("write_file"), Step::Text(LONG_REPORT)],
    ]);
    assert_eq!(seen.len(), 4);
    assert!(!reports[0].plan_nudged, "问号收尾不提醒");
    assert!(!reports[1].plan_nudged, "新回合没写计划，旧计划不催");
    assert!(!seen[3].iter().any(|(_, t)| t.contains(PLAN_NOTE_MARK)));
}

/// 参数非法 → 被阻止（模型可修正重发），计划不变、不算写过
#[test]
fn todo_invalid_args_blocked() {
    let (report, seen) = run_report_script(vec![
        Step::Todo("{\"items\":[{\"content\":\"x\"}]}"),
        Step::Text(LONG_REPORT),
    ]);
    assert_eq!(seen.len(), 2);
    let (role, summary) = &seen[1].last().unwrap();
    assert_eq!(role, "tool");
    assert!(
        summary.contains("[被阻止 8002]") && summary.contains("第 1 项 status"),
        "{summary}"
    );
    assert!(!report.plan_nudged);
}

/// 空清单清掉计划 → 收口无未完成项，不提醒
#[test]
fn todo_empty_list_clears_plan() {
    let (report, seen) = run_report_script(vec![
        Step::Todo(PLAN_OPEN),
        Step::Todo(PLAN_EMPTY),
        Step::Text(LONG_REPORT),
    ]);
    assert_eq!(seen.len(), 3);
    assert!(seen[2].last().unwrap().1.contains("计划已清空"));
    assert!(!report.plan_nudged);
}

/// 主循环构造的工具调用携带会话中断旗（2026-12-03 停止立即生效）：
/// 执行层（pipeline run_command 分片轮询）靠 invocation.cancel 感知「停止」
/// ——旗没传到位=取消语义整链失效。断言捕获到的令牌与 manager.interrupt
/// 置位的是同一面旗（置位后捕获侧读到 true）
#[test]
fn tool_invocations_carry_session_interrupt_flag() {
    let sink = Arc::new(CollectSink::default());
    let model = Arc::new(FakeModel {
        calls: AtomicUsize::new(0),
        tool_name: Some("run_command".into()),
    });
    let tools = Arc::new(CancelProbeTools::default());
    let d = LoopDeps {
        model,
        tools: tools.clone(),
        memory: None,
        wal: Arc::new(NoopEventLog),
        sink: sink.clone(),
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig::default(),
        hooks: bbrt_session::hooks::HookSys::offline(),
    };
    let mgr = Arc::new(SessionManager::new(d, None));
    mgr.start(
        "s-flag".into(),
        StartParams {
            workspace: "/w".into(),
            mode: PermissionMode::Ask,
            model_override: None,
            title: "t".into(),
            restored: None,
            unattended: false,
            scene: Default::default(),
            display_name: None,
        },
    )
    .unwrap();
    let turn_mgr = Arc::clone(&mgr);
    let turn = std::thread::spawn(move || turn_mgr.run_turn("s-flag", "跑个命令", None).unwrap());
    // 等工具被调到一次（令牌已捕获）
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while tools.captured.lock().unwrap().is_none() {
        assert!(std::time::Instant::now() < deadline, "3s 内未捕获工具调用");
        std::thread::sleep(Duration::from_millis(10));
    }
    let flag = tools.captured.lock().unwrap().clone().expect("已捕获");
    assert!(
        flag.is_some(),
        "主循环工具调用必须携带取消令牌（执行层靠它停止即杀）"
    );
    // 停止后：捕获到的令牌被置位=与 manager.interrupt 同一 Arc
    mgr.interrupt("s-flag").unwrap();
    let flag = flag.expect("Some 已断言");
    turn.join().unwrap();
    assert!(
        flag.load(std::sync::atomic::Ordering::Relaxed),
        "captured 令牌应与 manager.interrupt_flag 同源（interrupt 后读到置位）"
    );
}

/// 捕获取消令牌的工具桩：execute 记下 invocation.cancel 供断言
#[derive(Default)]
struct CancelProbeTools {
    captured: Mutex<Option<Option<std::sync::Arc<std::sync::atomic::AtomicBool>>>>,
}
impl ToolExecutor for CancelProbeTools {
    fn check(&self, _mode: PermissionMode, _call: &ToolInvocation) -> CheckOutcome {
        CheckOutcome::Allow {
            source: "matrix".into(),
        }
    }
    fn execute(&self, _mode: PermissionMode, call: &ToolInvocation) -> ToolOutcome {
        *self.captured.lock().unwrap() = Some(call.cancel.clone());
        // 模拟在途执行（令牌置位后由 pipeline 负责杀——本桩只验证传导）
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
        vec![ToolSpec {
            name: "run_command".into(),
            description: "跑命令".into(),
            input_schema: serde_json::json!({"type":"object"}),
        }]
    }
}

// ---------------------------------------------------------------------------
// 消息回退（2026-12-03 session.rollback：工作台消息编辑重发）
// ---------------------------------------------------------------------------

/// manager 级回退闭环（真实 Store 同挂 deps.wal 与 manager 持久层，bin 同款装配）：
/// 两回合后回退到第 0 条用户消息——WAL 物理截断到回合前、内存历史重建，
/// 随后第三回合正常跑（runner 在位=空闲态可回退）
#[test]
fn rollback_to_user_truncates_wal_and_allows_next_turn() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Mutex::new(
        bbrt_store::Store::open(&dir.path().join("runtime.db")).unwrap(),
    ));
    let sink = Arc::new(CollectSink::default());
    let model = Arc::new(FakeModel {
        calls: AtomicUsize::new(0),
        tool_name: None,
    });
    let tools = Arc::new(FakeTools {
        confirm: false,
        executed: Mutex::new(vec![]),
        fail: false,
    });
    let wal: Arc<dyn EventLog> = store.clone();
    let mgr = Arc::new(SessionManager::new(
        LoopDeps {
            model,
            tools,
            memory: None,
            wal,
            sink: sink.clone(),
            skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
            budget: BudgetConfig::default(),
        hooks: bbrt_session::hooks::HookSys::offline(),
        },
        Some(store.clone()),
    ));
    mgr.start(
        "s-rb".into(),
        StartParams {
            workspace: dir.path().display().to_string(),
            mode: PermissionMode::Ask,
            model_override: None,
            title: "t".into(),
            restored: None,
            unattended: false,
            scene: Scene::default(),
            display_name: None,
        },
    )
    .unwrap();
    mgr.run_turn("s-rb", "第一个问题", None).unwrap();
    mgr.run_turn("s-rb", "第二个问题", None).unwrap();
    let user_texts = |store: &Arc<Mutex<bbrt_store::Store>>| -> Vec<String> {
        let store = store.lock().unwrap();
        store
            .events_after("s-rb", 0, 10_000)
            .unwrap()
            .into_iter()
            .filter(|e| e.type_ == "user.text")
            .map(|e| {
                serde_json::from_str::<serde_json::Value>(&e.payload).unwrap()["text"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect()
    };
    assert_eq!(
        user_texts(&store),
        vec!["第一个问题".to_string(), "第二个问题".to_string()]
    );

    // 回退第 0 条：两条 user.text 及其后全部事件删除（含 session.start 保留）
    let outcome = mgr.rollback_to_user("s-rb", 0, "第一个问题").unwrap();
    // 回执带剩余用量投影（2026-12-03）：全删后应为零值 totals（前端据此覆盖本地表）
    assert_eq!(outcome.session_usage.calls, 0);
    assert_eq!(outcome.session_usage.in_tokens, 0);
    assert_eq!(outcome.last_usage, None);
    {
        let store = store.lock().unwrap();
        let left = store.events_after("s-rb", 0, 10_000).unwrap();
        assert!(
            left.iter().all(|e| e.type_ == "session.start"),
            "回退后应只剩 session.start 起点行，实际: {:?}",
            left.iter().map(|e| e.type_.clone()).collect::<Vec<_>>()
        );
    }
    assert!(user_texts(&store).is_empty());

    // 重建后的内存历史可继续正常回合（第三回合照常落 WAL）
    mgr.run_turn("s-rb", "第三个问题", None).unwrap();
    assert_eq!(user_texts(&store), vec!["第三个问题".to_string()]);
}

/// 回退守门：回合进行中拒绝 Busy；序数越界/原文不符拒绝 Mismatch；
/// 未知会话拒绝 NotFound——三者都不动 WAL
#[test]
fn rollback_guards_busy_mismatch_notfound() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Mutex::new(
        bbrt_store::Store::open(&dir.path().join("runtime.db")).unwrap(),
    ));
    let sink = Arc::new(CollectSink::default());
    let model = Arc::new(FakeModel {
        calls: AtomicUsize::new(0),
        tool_name: Some("run_command".into()),
    });
    // confirm=true → 阻塞在等审批（runner 被取走的窗口）
    let tools = Arc::new(FakeTools {
        confirm: true,
        executed: Mutex::new(vec![]),
        fail: false,
    });
    let wal: Arc<dyn EventLog> = store.clone();
    let mgr = Arc::new(SessionManager::new(
        LoopDeps {
            model,
            tools: tools.clone(),
            memory: None,
            wal,
            sink: sink.clone(),
            skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
            budget: BudgetConfig::default(),
        hooks: bbrt_session::hooks::HookSys::offline(),
        },
        Some(store.clone()),
    ));
    mgr.start(
        "s-rg".into(),
        StartParams {
            workspace: dir.path().display().to_string(),
            mode: PermissionMode::Ask,
            model_override: None,
            title: "t".into(),
            restored: None,
            unattended: false,
            scene: Scene::default(),
            display_name: None,
        },
    )
    .unwrap();
    let turn_mgr = Arc::clone(&mgr);
    let turn = std::thread::spawn(move || turn_mgr.run_turn("s-rg", "跑个命令", None).unwrap());
    // 等审批卡出现（=runner 已被取走）
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while !events_of(sink.as_ref())
        .iter()
        .any(|e| matches!(e, SessionEvent::PermissionRequest { .. }))
    {
        assert!(
            std::time::Instant::now() < deadline,
            "3s 内未出现审批卡，turn 未进入等待"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let err = mgr.rollback_to_user("s-rg", 0, "跑个命令").unwrap_err();
    assert!(matches!(err, bbrt_session::manager::ManagerError::Busy(_)));
    // 等审批不超时（2026-11-25 拍板），join 前先 interrupt 作废未决审批收口
    // （与真实「停止→回退」用户流程同构）
    mgr.interrupt("s-rg").unwrap();
    turn.join().unwrap();

    // 空闲后：序数越界与原文不符 → Mismatch；未知会话 → NotFound；WAL 未动
    let err = mgr.rollback_to_user("s-rg", 5, "跑个命令").unwrap_err();
    assert!(matches!(
        err,
        bbrt_session::manager::ManagerError::Mismatch(_)
    ));
    let err = mgr.rollback_to_user("s-rg", 0, "不是原文").unwrap_err();
    assert!(matches!(
        err,
        bbrt_session::manager::ManagerError::Mismatch(_)
    ));
    let err = mgr.rollback_to_user("s-无", 0, "x").unwrap_err();
    assert!(matches!(
        err,
        bbrt_session::manager::ManagerError::NotFound(_)
    ));
    let n_user = {
        let store = store.lock().unwrap();
        store
            .events_after("s-rg", 0, 10_000)
            .unwrap()
            .iter()
            .filter(|e| e.type_ == "user.text")
            .count()
    };
    assert_eq!(n_user, 1, "守门失败路径不得动 WAL");
}
