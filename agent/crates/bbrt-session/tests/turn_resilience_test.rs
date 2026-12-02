//! 回合韧性测试（2026-12-02）：模型请求瞬时失败的回合内重试（含已出字后重发+界面
//! 替换半截段）、终止性错误的停止原因与回合级信息落盘、输出截断、续跑
//! （session.resume 的 runner/manager 层）。真机 WAL 实证「长回合中途停止」全是
//! 8011，旧实现一次失败即收口 idle。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bbrt_aigw::{
    AigwError, ChatClient, ChatRequest, FinishReason, RetryPolicy, StreamBreak, StreamEvent, Usage,
};
use bbrt_context::BudgetConfig;
use bbrt_protocol::TurnEndInfo;
use bbrt_sec::gate::PermissionMode;
use bbrt_sec::memory::GrantScope;

use bbrt_session::events::{SessionEvent, SessionSink};
use bbrt_session::executor::{CheckOutcome, ToolExecutor, ToolInvocation, ToolOutcome};
use bbrt_session::loop_runner::{EventLog, LoopDeps, ResumeError, SessionRunner, TurnStop};
use bbrt_session::manager::{ManagerError, SessionManager, StartParams};

type Stream = Box<dyn Iterator<Item = Result<StreamEvent, AigwError>> + Send>;
type Scene = Vec<Result<StreamEvent, AigwError>>;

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

struct NoopTools;
impl ToolExecutor for NoopTools {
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
    fn tool_specs(&self) -> Vec<bbrt_aigw::ToolSpec> {
        vec![]
    }
}

/// 按调用序出剧本的假模型（末幕无限重复）；记录每次请求的消息角色序列
struct ScriptModel {
    script: Vec<Result<Scene, AigwError>>,
    calls: AtomicUsize,
    reqs: Mutex<Vec<Vec<String>>>,
}
impl ScriptModel {
    fn new(script: Vec<Result<Scene, AigwError>>) -> Arc<Self> {
        Arc::new(Self {
            script,
            calls: AtomicUsize::new(0),
            reqs: Mutex::new(vec![]),
        })
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
    fn roles(&self, n: usize) -> Vec<String> {
        self.reqs.lock().unwrap()[n].clone()
    }
}
impl ChatClient for ScriptModel {
    fn chat(&self, req: &ChatRequest) -> Result<Stream, AigwError> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        self.reqs
            .lock()
            .unwrap()
            .push(req.messages.iter().map(|m| m.role.clone()).collect());
        match &self.script[n.min(self.script.len() - 1)] {
            Err(e) => Err(e.clone()),
            Ok(events) => Ok(Box::new(events.clone().into_iter())),
        }
    }
}

fn text_answer(s: &str) -> Scene {
    vec![
        Ok(StreamEvent::TextDelta { text: s.into() }),
        done(FinishReason::Stop),
    ]
}
fn done(finish: FinishReason) -> Result<StreamEvent, AigwError> {
    Ok(StreamEvent::Done {
        finish,
        usage: Usage::default(),
        model: None,
    })
}
fn unavailable() -> AigwError {
    AigwError::Unavailable("连接被拒绝")
}
fn auth_rejected(code: u16) -> AigwError {
    AigwError::HttpStatus {
        code,
        detail: String::new(),
        http: Some(401),
    }
}

fn runner() -> SessionRunner {
    let mut r = SessionRunner::new(
        "s-res".into(),
        "/tmp/ws".into(),
        PermissionMode::AutoEdit,
        None,
    );
    // 1ms 基数：退避几乎不占时（预算/次数语义不变）
    r.retry_policy = RetryPolicy::default().with_backoff_base(Duration::from_millis(1));
    r
}

fn deps(model: Arc<dyn ChatClient>, log: Arc<CaptureLog>, sink: Arc<CollectSink>) -> LoopDeps {
    LoopDeps {
        model,
        tools: Arc::new(NoopTools),
        memory: None,
        wal: log,
        sink,
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig::default(),
    }
}
fn script_deps(model: &Arc<ScriptModel>, log: Arc<CaptureLog>, sink: Arc<CollectSink>) -> LoopDeps {
    deps(model.clone(), log, sink)
}

fn final_state(evs: &[SessionEvent]) -> (String, String) {
    let last = evs.last().expect("应有状态事件");
    match last {
        SessionEvent::StateChanged { state, reason, .. } => (state.clone(), reason.clone()),
        other => panic!("末事件应为 StateChanged，得到 {other:?}"),
    }
}
fn turn_info(evs: &[SessionEvent]) -> Option<TurnEndInfo> {
    evs.iter().find_map(|e| match e {
        SessionEvent::Error { turn, .. } => turn.clone(),
        _ => None,
    })
}

/// 请求阶段瞬时失败（连接被拒绝）→ 回合内重发成功：同一步内完成，不追加步数、
/// 不出错误卡；stream.retry{reset:false} 通知界面
#[test]
fn transient_request_failure_is_retried_in_turn() {
    let model = ScriptModel::new(vec![Err(unavailable()), Ok(text_answer("好了"))]);
    let log = Arc::new(CaptureLog::default());
    let sink = Arc::new(CollectSink::default());
    let report = runner().run_turn("查一下", &script_deps(&model, log, sink.clone()), None);
    assert_eq!(model.calls(), 2, "首发 1 + 重试 1");
    assert_eq!(report.steps, 1, "重试在同一步内，不追加步数");
    assert_eq!(report.retries, 1);
    assert_eq!(report.stop, TurnStop::Completed);
    let evs = events_of(sink.as_ref());
    assert!(
        !evs.iter().any(|e| matches!(e, SessionEvent::Error { .. })),
        "重试成功不应出错误卡"
    );
    let retry = evs
        .iter()
        .find_map(|e| match e {
            SessionEvent::StreamRetry {
                attempt,
                max_attempts,
                reset,
                reason,
                ..
            } => Some((*attempt, *max_attempts, *reset, reason.clone())),
            _ => None,
        })
        .expect("应有 stream.retry 通知");
    assert_eq!(
        retry,
        (
            1,
            5,
            false,
            "模型不可用: AI 网关不可达（连接被拒绝）".into()
        )
    );
    assert_eq!(
        final_state(&evs),
        ("idle".into(), "completed".into()),
        "正常完成的 reason 不再是笼统的 stop"
    );
}

/// 已出字后断流 → 丢弃半截内容（stream.retry{reset:true}）重发；历史里只留完整回复
#[test]
fn mid_stream_break_resets_partial_and_retries() {
    let model = ScriptModel::new(vec![
        Ok(vec![
            Ok(StreamEvent::TextDelta {
                text: "半截".into(),
            }),
            Err(AigwError::StreamInterrupted(StreamBreak::ConnectionReset)),
        ]),
        Ok(text_answer("完整回复")),
    ]);
    let log = Arc::new(CaptureLog::default());
    let sink = Arc::new(CollectSink::default());
    let report = runner().run_turn(
        "查一下",
        &script_deps(&model, log.clone(), sink.clone()),
        None,
    );
    assert_eq!(model.calls(), 2);
    assert_eq!(report.steps, 1);
    assert_eq!(report.retries, 1);
    assert_eq!(report.stop, TurnStop::Completed);
    let evs = events_of(sink.as_ref());
    let reset = evs.iter().any(|e| {
        matches!(
            e,
            SessionEvent::StreamRetry {
                reset: true,
                attempt: 1,
                ..
            }
        )
    });
    assert!(reset, "已出字后断流应通知界面丢弃半截段：{evs:?}");
    // 半截与完整两次增量都流出过（前端按 reset 丢弃前者）；历史只留完整回复
    let deltas: Vec<String> = evs
        .iter()
        .filter_map(|e| match e {
            SessionEvent::StreamDelta { delta, .. } => Some(delta.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(deltas, vec!["半截".to_string(), "完整回复".to_string()]);
    let assistant = rows_of(log.as_ref(), "assistant.done");
    assert_eq!(assistant.len(), 1, "失败那次不入历史");
    assert!(assistant[0].contains("完整回复") && !assistant[0].contains("半截"));
}

/// 重试耗尽：8011 带回合级信息（原因/完成步数/重试次数/可续跑）、WAL turn.error
/// 同载荷、turn.end 带停止原因、状态事件 reason 不再是笼统的 stop
#[test]
fn retries_exhausted_reports_turn_level_end() {
    let model = ScriptModel::new(vec![Err(unavailable())]);
    let log = Arc::new(CaptureLog::default());
    let sink = Arc::new(CollectSink::default());
    let mut r = runner();
    let report = r.run_turn(
        "查一下",
        &script_deps(&model, log.clone(), sink.clone()),
        None,
    );
    assert_eq!(model.calls(), 6, "首发 1 + 重试 5（次数硬上限）");
    assert_eq!(report.retries, 5);
    assert_eq!(report.stop, TurnStop::GatewayUnreachable);
    let evs = events_of(sink.as_ref());
    assert_eq!(
        turn_info(&evs),
        Some(TurnEndInfo {
            reason: "gateway_unreachable".into(),
            steps: 0,
            attempts: 5,
            resumable: true,
        })
    );
    let wal_err = rows_of(log.as_ref(), "turn.error");
    assert_eq!(wal_err.len(), 1);
    assert!(
        wal_err[0].contains(r#""reason":"gateway_unreachable""#),
        "{wal_err:?}"
    );
    assert!(wal_err[0].contains(r#""resumable":true"#), "{wal_err:?}");
    let end = rows_of(log.as_ref(), "turn.end");
    assert_eq!(end.len(), 1);
    assert!(
        end[0].contains(r#""reason":"gateway_unreachable","retries":5"#),
        "turn.end 应带停止原因与重试次数：{end:?}"
    );
    assert_eq!(
        final_state(&evs),
        ("idle".into(), "gateway_unreachable".into())
    );
    assert!(r.can_resume(), "8011 收口后应可续跑");
}

/// 鉴权被拒不重试（重发无意义）；仍可续跑（重新登录后点重试）
#[test]
fn auth_rejected_is_not_retried_but_resumable() {
    let model = ScriptModel::new(vec![Err(AigwError::HttpStatus {
        code: 1003,
        detail: "（令牌已过期）".into(),
        http: Some(401),
    })]);
    let log = Arc::new(CaptureLog::default());
    let sink = Arc::new(CollectSink::default());
    let mut r = runner();
    let report = r.run_turn("查一下", &script_deps(&model, log, sink.clone()), None);
    assert_eq!(model.calls(), 1);
    assert_eq!(report.retries, 0);
    assert_eq!(report.stop, TurnStop::GatewayRejected);
    assert!(r.can_resume());
    assert_eq!(
        final_state(&events_of(sink.as_ref())),
        ("idle".into(), "gateway_rejected".into())
    );
}

/// 等响应头超时：单次等待已耗尽预算，不立即重发
#[test]
fn head_timeout_is_not_retried() {
    let model = ScriptModel::new(vec![Err(AigwError::HeadTimeout { waited_secs: 330 })]);
    let log = Arc::new(CaptureLog::default());
    let sink = Arc::new(CollectSink::default());
    let report = runner().run_turn("查一下", &script_deps(&model, log, sink), None);
    assert_eq!(model.calls(), 1);
    assert_eq!(report.retries, 0);
    assert_eq!(report.stop, TurnStop::GatewayUnreachable);
}

/// 完成过工具步再失败：回合级信息里的完成步数不含失败那步
#[test]
fn completed_steps_exclude_failed_step() {
    let model = ScriptModel::new(vec![
        Ok(vec![
            Ok(StreamEvent::ToolCallBegin {
                index: 0,
                id: "c1".into(),
                name: "read_file".into(),
            }),
            Ok(StreamEvent::ToolCallDelta {
                index: 0,
                args_delta: "{}".into(),
            }),
            done(FinishReason::ToolCalls),
        ]),
        Err(auth_rejected(1004)),
    ]);
    let log = Arc::new(CaptureLog::default());
    let sink = Arc::new(CollectSink::default());
    let report = runner().run_turn("读文件", &script_deps(&model, log, sink.clone()), None);
    assert_eq!(report.steps, 2, "工具步完成 + 失败步");
    assert_eq!(report.tool_calls, 1);
    assert_eq!(
        turn_info(&events_of(sink.as_ref())).map(|t| (t.reason, t.steps, t.resumable)),
        Some(("gateway_rejected".into(), 1, true))
    );
}

/// 续跑：不追加用户消息，请求形态与失败那步的首发完全一致；完成后不可再续
#[test]
fn resume_turn_reissues_same_request_without_user_message() {
    // 首回合：鉴权失败（不重试）即收口；续跑那一幕成功
    let model = ScriptModel::new(vec![
        Err(auth_rejected(1003)),
        Ok(text_answer("续上的回复")),
    ]);
    let log = Arc::new(CaptureLog::default());
    let sink = Arc::new(CollectSink::default());
    let mut r = runner();
    let first = r.run_turn(
        "查一下",
        &script_deps(&model, log.clone(), sink.clone()),
        None,
    );
    assert_eq!(first.stop, TurnStop::GatewayRejected);
    assert!(r.can_resume());
    let report = r
        .resume_turn(&script_deps(&model, log.clone(), sink.clone()))
        .unwrap();
    assert_eq!(model.calls(), 2);
    assert_eq!(report.steps, 1, "续跑步数从零计");
    assert_eq!(report.stop, TurnStop::Completed);
    // 续跑请求=失败那步首发的形态（system+user，无新增用户消息）
    assert_eq!(model.roles(1), model.roles(0));
    assert_eq!(model.roles(1).last().map(String::as_str), Some("user"));
    let starts = rows_of(log.as_ref(), "turn.start");
    assert_eq!(starts.len(), 2);
    assert!(
        starts[1].contains(r#""resumed":true"#),
        "续跑的回合边界应带 resumed 标记：{starts:?}"
    );
    assert_eq!(
        rows_of(log.as_ref(), "user.text").len(),
        1,
        "续跑不落 user.text"
    );
    let resumed = events_of(sink.as_ref()).iter().any(|e| {
        matches!(e, SessionEvent::StateChanged { state, reason, .. }
            if state == "running" && reason == "resume")
    });
    assert!(resumed, "续跑应以 running/resume 状态事件开场");
    // 完成后末轮是模型回复 → 不可再续
    assert!(!r.can_resume());
    assert!(matches!(
        r.resume_turn(&script_deps(&model, log, sink)),
        Err(ResumeError::NotResumable)
    ));
}

/// 重试耗尽后也可续跑：续跑的那一步成功
#[test]
fn resume_after_retries_exhausted() {
    let model = ScriptModel::new(vec![
        Err(unavailable()),
        Err(unavailable()),
        Err(unavailable()),
        Err(unavailable()),
        Err(unavailable()),
        Err(unavailable()),
        Ok(text_answer("续上了")),
    ]);
    let log = Arc::new(CaptureLog::default());
    let sink = Arc::new(CollectSink::default());
    let mut r = runner();
    let first = r.run_turn(
        "查一下",
        &script_deps(&model, log.clone(), sink.clone()),
        None,
    );
    assert_eq!(model.calls(), 6);
    assert_eq!(first.stop, TurnStop::GatewayUnreachable);
    let second = r.resume_turn(&script_deps(&model, log, sink)).unwrap();
    assert_eq!(model.calls(), 7);
    assert_eq!(second.stop, TurnStop::Completed);
    assert_eq!(second.retries, 0, "续跑回合的重试计数独立");
}

/// manager 层：正常结束的会话拒绝续跑；中断的会话可续。manager 建的 runner 用
/// 生产重试策略（1s 起步退避），故剧本用鉴权失败（不重试）构造可续跑形态
#[test]
fn manager_resume_rejects_completed_and_allows_interrupted() {
    let model = ScriptModel::new(vec![
        Ok(text_answer("第一次就完成")),
        Err(auth_rejected(1004)),
        Ok(text_answer("续上")),
    ]);
    let mgr = SessionManager::new(
        deps(
            model.clone(),
            Arc::new(CaptureLog::default()),
            Arc::new(CollectSink::default()),
        ),
        None,
    );
    let params = |title: &str| StartParams {
        workspace: "/w".into(),
        mode: PermissionMode::AutoEdit,
        model_override: None,
        title: title.into(),
        restored: None,
        unattended: false,
        scene: Default::default(),
    };
    mgr.start("sess-done".into(), params("done")).unwrap();
    assert_eq!(
        mgr.run_turn("sess-done", "hi", None).unwrap().stop,
        TurnStop::Completed
    );
    assert!(matches!(
        mgr.resume_turn("sess-done"),
        Err(ManagerError::NotResumable(_))
    ));
    // 被拒后 runner 应已归还：重复续跑稳定被拒（runner 未被吞）
    assert!(matches!(
        mgr.resume_turn("sess-done"),
        Err(ManagerError::NotResumable(sid)) if sid == "sess-done"
    ));

    mgr.start("sess-broken".into(), params("broken")).unwrap();
    assert_eq!(
        mgr.run_turn("sess-broken", "hi", None).unwrap().stop,
        TurnStop::GatewayRejected
    );
    let report = mgr.resume_turn("sess-broken").unwrap();
    assert_eq!(report.stop, TurnStop::Completed);
    assert_eq!(model.calls(), 3);
    assert!(matches!(
        mgr.resume_turn("sess-broken"),
        Err(ManagerError::NotResumable(_))
    ));
    assert!(matches!(
        mgr.resume_turn("sess-missing"),
        Err(ManagerError::NotFound(_))
    ));
}

/// 输出被长度上限截断：停止原因 truncated + WAL turn.truncated（重开回放还原提示）
#[test]
fn truncated_reply_is_reported() {
    let model = ScriptModel::new(vec![Ok(vec![
        Ok(StreamEvent::TextDelta {
            text: "写了一半".into(),
        }),
        done(FinishReason::Length),
    ])]);
    let log = Arc::new(CaptureLog::default());
    let sink = Arc::new(CollectSink::default());
    let report = runner().run_turn(
        "写点东西",
        &script_deps(&model, log.clone(), sink.clone()),
        None,
    );
    assert_eq!(report.stop, TurnStop::Truncated);
    assert_eq!(
        rows_of(log.as_ref(), "turn.truncated"),
        vec!["{}".to_string()]
    );
    assert_eq!(
        final_state(&events_of(sink.as_ref())),
        ("idle".into(), "truncated".into())
    );
}

/// 退避等待期间用户中断：按「用户中断」收口，不出错误卡，不再重发
#[test]
fn interrupt_during_backoff_ends_as_user_interrupt() {
    let model = ScriptModel::new(vec![Err(unavailable())]);
    let log = Arc::new(CaptureLog::default());
    let sink = Arc::new(CollectSink::default());
    let mut r = runner();
    r.retry_policy = RetryPolicy::default().with_backoff_base(Duration::from_millis(400));
    let flag = r.interrupted.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(30));
        flag.store(true, Ordering::SeqCst);
    });
    let report = r.run_turn("查一下", &script_deps(&model, log, sink.clone()), None);
    assert_eq!(model.calls(), 1, "退避等待被中断，不应重发");
    assert!(report.interrupted);
    assert_eq!(report.stop, TurnStop::Interrupted);
    assert_eq!(report.retries, 1, "已进入一次重试等待（计入）");
    let evs = events_of(sink.as_ref());
    assert!(!evs.iter().any(|e| matches!(e, SessionEvent::Error { .. })));
    assert_eq!(final_state(&evs), ("idle".into(), "user-interrupt".into()));
}

/// 网关心跳=等待期检查点：首字迟迟不来时，KeepAlive 事件到达后循环查中断旗并收口
struct SlowKeepAliveModel;
impl ChatClient for SlowKeepAliveModel {
    fn chat(&self, _req: &ChatRequest) -> Result<Stream, AigwError> {
        struct It {
            n: u32,
        }
        impl Iterator for It {
            type Item = Result<StreamEvent, AigwError>;
            fn next(&mut self) -> Option<Self::Item> {
                self.n += 1;
                match self.n {
                    // 模拟网关等上游首字：先来一条心跳
                    1 => {
                        std::thread::sleep(Duration::from_millis(80));
                        Some(Ok(StreamEvent::KeepAlive))
                    }
                    2 => Some(Ok(StreamEvent::TextDelta {
                        text: "不该到达".into(),
                    })),
                    _ => None,
                }
            }
        }
        Ok(Box::new(It { n: 0 }))
    }
}

#[test]
fn keepalive_gives_waiting_phase_interrupt_checkpoint() {
    let sink = Arc::new(CollectSink::default());
    let mut r = SessionRunner::new(
        "s-ka".into(),
        "/tmp/ws".into(),
        PermissionMode::AutoEdit,
        None,
    );
    let flag = r.interrupted.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(30));
        flag.store(true, Ordering::SeqCst);
    });
    let report = r.run_turn(
        "查一下",
        &deps(
            Arc::new(SlowKeepAliveModel),
            Arc::new(CaptureLog::default()),
            sink.clone(),
        ),
        None,
    );
    assert!(report.interrupted);
    assert!(
        !events_of(sink.as_ref())
            .iter()
            .any(|e| matches!(e, SessionEvent::StreamDelta { .. })),
        "心跳后的正文不应到达（中断在检查点生效）"
    );
}
