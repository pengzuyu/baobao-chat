//! 回合韧性测试（2026-12-02；2026-12-06 模型直连后按错误类别改写）：模型请求瞬时
//! 失败的回合内重试（含已出字后重发+界面替换半截段）、确定性错误的立即收口、
//! 回合级信息落盘、结构化错误详情随事件与 WAL 同行、输出截断、续跑
//! （session.resume 的 runner/manager 层）。
//!
//! 2026-12-06 之前所有模型失败都是 8011；现在密钥无效、余额不足、模型不存在、
//! 未配置供应商各自可辨（detail.reason），未配置/引用失效单列 8013。

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use bbrt_aigw::{
    AigwClient, AigwError, ChatClient, ChatRequest, ClassifiedError, ErrorKind, FinishReason,
    ModelRegistry, ProviderEntry, RetryPolicy, StreamBreak, StreamEvent, Usage,
};
use bbrt_context::BudgetConfig;
use bbrt_protocol::{ErrorDetail, TurnEndInfo};
use bbrt_sec::gate::PermissionMode;
use bbrt_sec::memory::GrantScope;

use bbrt_session::events::{SessionEvent, SessionSink};
use bbrt_session::executor::{CheckOutcome, ToolExecutor, ToolInvocation, ToolOutcome};
use bbrt_session::loop_runner::{
    EventLog, LoopDeps, ResumeError, SessionRunner, TurnReport, TurnStop,
};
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

/// WAL 收集器（type, payload）；`set_session_model` 也记成一行（type=`set_model`）
#[derive(Default)]
struct CaptureLog(Mutex<Vec<(String, String)>>);
impl EventLog for CaptureLog {
    fn append(&self, _session_id: &str, t: &str, p: &str) {
        self.0.lock().unwrap().push((t.to_string(), p.to_string()));
    }
    fn set_session_model(&self, _session_id: &str, model: Option<&str>) -> bool {
        self.0
            .lock()
            .unwrap()
            .push(("set_model".into(), model.unwrap_or("<default>").to_string()));
        true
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
/// 连不上（连接被拒）：瞬时，回合内自动重试
fn unavailable() -> AigwError {
    AigwError::local(ErrorKind::ConnectFailed, "连接被拒绝")
}
/// 密钥无效（HTTP 401）：确定性拒绝，不自动重试
fn auth_rejected() -> AigwError {
    AigwError::http(ErrorKind::Auth, 401)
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
        hooks: bbrt_session::hooks::HookSys::offline(),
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
/// 回合里的错误事件（code, message, detail）
fn error_events(evs: &[SessionEvent]) -> Vec<(u32, String, Option<ErrorDetail>)> {
    evs.iter()
        .filter_map(|e| match e {
            SessionEvent::Error {
                code,
                message,
                detail,
                ..
            } => Some((*code, message.clone(), detail.clone())),
            _ => None,
        })
        .collect()
}
fn json_of(payload: &str) -> serde_json::Value {
    serde_json::from_str(payload).unwrap_or_else(|e| panic!("应为 JSON：{e}：{payload}"))
}

/// 只出一幕失败的回合：返回（runner, 报告, 事件, WAL）
fn single_failure(
    e: AigwError,
) -> (
    SessionRunner,
    TurnReport,
    Vec<SessionEvent>,
    Arc<CaptureLog>,
) {
    let model = ScriptModel::new(vec![Err(e)]);
    let log = Arc::new(CaptureLog::default());
    let sink = Arc::new(CollectSink::default());
    let mut r = runner();
    let report = r.run_turn(
        "查一下",
        &script_deps(&model, log.clone(), sink.clone()),
        None,
    );
    (r, report, events_of(sink.as_ref()), log)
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
    assert_eq!(retry, (1, 5, false, "连不上模型服务：连接被拒绝".into()));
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
/// 同载荷、turn.end 带停止原因、状态事件 reason 不再是笼统的 stop。结构化详情
/// （类别/原文/已重试次数）随错误事件与 WAL 同行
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
    assert_eq!(report.stop, TurnStop::ModelUnreachable);
    let evs = events_of(sink.as_ref());
    assert_eq!(
        turn_info(&evs),
        Some(TurnEndInfo {
            reason: "gateway_unreachable".into(),
            steps: 0,
            attempts: 5,
            resumable: true,
            stop_hook_blocks: Some(0),
        })
    );
    let errors = error_events(&evs);
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].0, 8011);
    let detail = errors[0].2.as_ref().expect("模型错误应带结构化详情");
    assert_eq!(detail.reason, "connect_failed");
    assert_eq!(detail.upstream_message, "连接被拒绝");
    assert!(detail.retryable);
    assert_eq!(detail.attempts, 5);
    assert!(detail.host.is_none(), "没有目标供应商时不编造定位行");
    let wal_err = rows_of(log.as_ref(), "turn.error");
    assert_eq!(wal_err.len(), 1);
    let payload = json_of(&wal_err[0]);
    assert_eq!(payload["code"], 8011);
    assert_eq!(
        payload["turn"]["reason"], "gateway_unreachable",
        "{payload}"
    );
    assert_eq!(payload["turn"]["resumable"], true, "{payload}");
    // 重开回放时错误卡与直播同源：详情整段落盘
    assert_eq!(payload["detail"]["reason"], "connect_failed", "{payload}");
    assert_eq!(
        payload["detail"]["upstreamMessage"], "连接被拒绝",
        "{payload}"
    );
    assert_eq!(payload["detail"]["attempts"], 5, "{payload}");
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

/// 鉴权被拒不重试（重发无意义）；仍可续跑——用户换好密钥回来点「重试」即可，
/// 不必重打问题（2026-12-02 起的既有语义：重新登录后点重试）。错误卡拿得到
/// 类别与状态码
#[test]
fn auth_rejected_is_not_retried_but_resumable() {
    let model = ScriptModel::new(vec![Err(auth_rejected())]);
    let log = Arc::new(CaptureLog::default());
    let sink = Arc::new(CollectSink::default());
    let mut r = runner();
    let report = r.run_turn("查一下", &script_deps(&model, log, sink.clone()), None);
    assert_eq!(model.calls(), 1);
    assert_eq!(report.retries, 0);
    assert_eq!(report.stop, TurnStop::ModelRejected);
    assert!(r.can_resume());
    let evs = events_of(sink.as_ref());
    assert_eq!(
        final_state(&evs),
        ("idle".into(), "gateway_rejected".into())
    );
    let (code, message, detail) = error_events(&evs).pop().unwrap();
    assert_eq!(code, 8011);
    let detail = detail.unwrap();
    assert_eq!(detail.reason, "auth");
    assert_eq!(detail.http_status, Some(401));
    assert!(!detail.retryable);
    assert_eq!(
        message, "密钥无效或无权限（HTTP 401）",
        "文案=类别短语+状态码"
    );
}

/// 自动重试次数跟错误类别走（2026-12-06 模型直连）：瞬时类（限流/过载/服务端错误）
/// 重试到上限后收口为「繁忙」；确定性拒绝（余额不足、模型不存在、参数被拒、内容
/// 安全、证书、地址不对）一次即收口；上下文超长 8010 与协议错各自单列且不续跑
#[test]
fn retry_count_follows_error_category() {
    for (kind, status, reason) in [
        (ErrorKind::RateLimit, 429, "rate_limit"),
        (ErrorKind::Overloaded, 503, "overloaded"),
        (ErrorKind::ServerError, 500, "server_error"),
    ] {
        let (r, report, evs, log) = single_failure(AigwError::http(kind, status));
        assert_eq!(report.retries, 5, "{reason} 是瞬时错误，重试到上限");
        assert_eq!(report.stop, TurnStop::ModelBusy, "{reason}");
        let info = turn_info(&evs).unwrap();
        assert_eq!(info.reason, "gateway_rejected", "{reason}");
        assert!(info.resumable, "{reason}");
        let payload = json_of(&rows_of(log.as_ref(), "turn.error")[0]);
        assert_eq!(payload["code"], 8011, "{reason}");
        assert_eq!(payload["detail"]["reason"], reason, "{payload}");
        assert_eq!(payload["detail"]["httpStatus"], status, "{payload}");
        assert_eq!(payload["detail"]["attempts"], 5, "{payload}");
        assert!(r.can_resume(), "{reason}");
    }

    let deterministic = [
        (AigwError::http(ErrorKind::Billing, 402), "billing"),
        (
            AigwError::http(ErrorKind::ModelNotFound, 404),
            "model_not_found",
        ),
        (AigwError::http(ErrorKind::BadRequest, 400), "bad_request"),
        (
            AigwError::http(ErrorKind::ContentBlocked, 400),
            "content_blocked",
        ),
        (AigwError::local(ErrorKind::Tls, "证书已过期"), "tls"),
        (AigwError::http(ErrorKind::BadEndpoint, 404), "bad_endpoint"),
    ];
    for (e, reason) in deterministic {
        let (r, report, evs, _) = single_failure(e);
        assert_eq!(report.retries, 0, "{reason} 是确定性错误，不自动重试");
        assert_eq!(report.stop, TurnStop::ModelRejected, "{reason}");
        let (code, _, detail) = error_events(&evs).pop().unwrap();
        assert_eq!(code, 8011, "{reason}");
        let detail = detail.unwrap();
        assert_eq!(detail.reason, reason);
        assert!(!detail.retryable, "{reason}");
        assert_eq!(detail.attempts, 0, "{reason}");
        // 修好之后可以接着跑：续跑入口保留（是否「建议」重试由前端按 retryable 定）
        assert!(r.can_resume(), "{reason}");
        assert!(turn_info(&evs).unwrap().resumable, "{reason}");
    }

    // 上下文超长：8010，不重试、不续跑（要先压缩）
    let (_, report, evs, _) = single_failure(AigwError::http(ErrorKind::ContextOverflow, 400));
    assert_eq!(report.retries, 0);
    assert_eq!(report.stop, TurnStop::ContextOverflow);
    assert_eq!(error_events(&evs)[0].0, 8010);
    let info = turn_info(&evs).unwrap();
    assert_eq!(info.reason, "context_overflow");
    assert!(!info.resumable);

    // 协议错：不重试、不续跑
    let (_, report, evs, _) =
        single_failure(AigwError::local(ErrorKind::Protocol, "坏 chunked 帧"));
    assert_eq!(report.retries, 0);
    assert_eq!(report.stop, TurnStop::ProtocolError);
    let info = turn_info(&evs).unwrap();
    assert_eq!(info.reason, "protocol_error");
    assert!(!info.resumable);
}

/// 上游带 Retry-After 时按它等（优先于退避基数；2026-12-06）：1ms 退避基数的 runner
/// 面对要求等 300ms 的 429，实际等待不少于 300ms；通知与详情带上游原文
#[test]
fn retry_after_is_honored_over_backoff() {
    let limited = || {
        AigwError::Rejected(ClassifiedError {
            kind: ErrorKind::RateLimit,
            http: Some(429),
            upstream_code: "1302".into(),
            upstream_message: "并发超限".into(),
            retry_after: Some(Duration::from_millis(300)),
            param: None,
            retryable: true,
        })
    };
    let model = ScriptModel::new(vec![Err(limited()), Ok(text_answer("好了"))]);
    let log = Arc::new(CaptureLog::default());
    let sink = Arc::new(CollectSink::default());
    let started = Instant::now();
    let report = runner().run_turn("查一下", &script_deps(&model, log, sink.clone()), None);
    assert_eq!(report.stop, TurnStop::Completed);
    assert_eq!(model.calls(), 2);
    assert!(
        started.elapsed() >= Duration::from_millis(300),
        "应按上游 Retry-After 等，实际 {:?}",
        started.elapsed()
    );
    let reason = events_of(sink.as_ref())
        .iter()
        .find_map(|e| match e {
            SessionEvent::StreamRetry { reason, .. } => Some(reason.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(reason, "请求过于频繁（HTTP 429）：并发超限");
}

/// 尚未配置供应商（8013）：不重试、单列错误码、detail 标明 not_configured；续跑入口
/// 保留——用户配好供应商回来点「重试」即可（真实客户端的接缝见下一个用例）
#[test]
fn not_configured_is_reported_as_8013() {
    let (r, report, evs, log) = single_failure(AigwError::local(ErrorKind::NotConfigured, ""));
    assert_eq!(report.retries, 0);
    assert_eq!(report.stop, TurnStop::ModelRejected);
    let (code, message, detail) = error_events(&evs).pop().unwrap();
    assert_eq!(code, 8013);
    assert_eq!(message, "尚未配置模型供应商", "说明为空时不重复类别短语");
    let detail = detail.unwrap();
    assert_eq!(detail.reason, "not_configured");
    assert!(!detail.retryable);
    assert!(turn_info(&evs).unwrap().resumable);
    assert!(r.can_resume());
    let payload = json_of(&rows_of(log.as_ref(), "turn.error")[0]);
    assert_eq!(payload["code"], 8013);
    assert_eq!(payload["detail"]["reason"], "not_configured");
}

/// 最小 OpenAI 兼容假上游：只服务一条连接——读完请求回一段文本流；返回根地址与
/// 命中计数
fn one_shot_upstream(answer: &str) -> (String, Arc<AtomicUsize>) {
    let answer = answer.to_string();
    let listener = TcpListener::bind("127.0.0.1:0").expect("绑定本地端口");
    let base_url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&hits);
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("应有一次连接");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        // 读到头部终止行 + Content-Length 定长的请求体（字节级定位：请求体里有
        // 多字节中文，不能按有损转换后的字符位置切）
        let mut buf: Vec<u8> = Vec::new();
        loop {
            let head_end = buf.windows(4).position(|w| w == b"\r\n\r\n");
            let body_len = head_end.map(|pos| {
                String::from_utf8_lossy(&buf[..pos])
                    .lines()
                    .find(|l| l.to_ascii_lowercase().starts_with("content-length:"))
                    .and_then(|l| l.rsplit(':').next())
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .unwrap_or(0)
            });
            if let Some(pos) = head_end {
                if buf.len() >= pos + 4 + body_len.unwrap_or(0) {
                    break;
                }
            }
            let mut chunk = [0u8; 4096];
            let n = stream.read(&mut chunk).expect("读取请求");
            assert!(n > 0, "请求体不完整");
            buf.extend_from_slice(&chunk[..n]);
        }
        counter.fetch_add(1, Ordering::SeqCst);
        let body = format!(
            "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"{answer}\"}},\"finish_reason\":\"stop\"}}]}}\n\ndata: [DONE]\n\n"
        );
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).unwrap();
    });
    (base_url, hits)
}

/// 真实客户端接缝：供应商清单为空时请求不联网即以 8013 收口；用户配好供应商
/// （清单整代下发）后点「重试」——续跑那一发真的打到上游，历史不重复用户消息
#[test]
fn unconfigured_turn_is_8013_then_resumes_after_provider_added() {
    let models = bbrt_aigw::new_registry();
    let client = Arc::new(AigwClient::new(Arc::clone(&models)));
    let log = Arc::new(CaptureLog::default());
    let sink = Arc::new(CollectSink::default());
    let mut r = SessionRunner::new(
        "s-8013".into(),
        "/tmp/ws".into(),
        PermissionMode::AutoEdit,
        None,
    );
    r.models = Some(Arc::clone(&models));
    let first = r.run_turn(
        "查一下",
        &deps(client.clone(), log.clone(), sink.clone()),
        None,
    );
    assert_eq!(first.stop, TurnStop::ModelRejected);
    assert_eq!(first.retries, 0, "未配置不是瞬时错误，不自动重试");
    let (code, _, detail) = error_events(&events_of(sink.as_ref())).pop().unwrap();
    assert_eq!(code, 8013);
    assert_eq!(detail.unwrap().reason, "not_configured");

    let (base_url, hits) = one_shot_upstream("接上了");
    bbrt_aigw::replace_registry(
        &models,
        ModelRegistry {
            providers: vec![ProviderEntry {
                id: "a1".into(),
                name: "测试供应商".into(),
                base_url,
                api_key: "test-key-abcdef123456".into(),
                models: vec![],
                profile: String::new(),
            }],
            default_model: Some("p:a1:test-model".into()),
        },
    );
    let second = r
        .resume_turn(&deps(client, log.clone(), sink.clone()))
        .unwrap();
    assert_eq!(second.stop, TurnStop::Completed);
    assert_eq!(hits.load(Ordering::SeqCst), 1, "续跑那一发应打到上游");
    let deltas: Vec<String> = events_of(sink.as_ref())
        .iter()
        .filter_map(|e| match e {
            SessionEvent::StreamDelta { delta, .. } => Some(delta.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(deltas, vec!["接上了".to_string()]);
    assert_eq!(
        rows_of(log.as_ref(), "user.text").len(),
        1,
        "续跑不重复用户消息"
    );
}

/// 单供应商注册表，默认模型 `p:<id>:<model>`
fn registry_with(id: &str, model: &str) -> ModelRegistry {
    ModelRegistry {
        providers: vec![ProviderEntry {
            id: id.into(),
            name: format!("供应商{id}"),
            base_url: "http://127.0.0.1:9/v1".into(),
            api_key: String::new(),
            models: vec![],
            profile: String::new(),
        }],
        default_model: Some(format!("p:{id}:{model}")),
    }
}
fn switched_events(evs: &[SessionEvent]) -> Vec<(Option<String>, String)> {
    evs.iter()
        .filter_map(|e| match e {
            SessionEvent::ModelSwitched {
                model_override,
                reason,
                ..
            } => Some((model_override.clone(), reason.clone())),
            _ => None,
        })
        .collect()
}

/// 会话指向的模型已解析不到（旧会话指向服务端时代的供应商、供应商被删）：回合
/// 开始时回落本地默认模型，并同步前端事件与库——否则每发一条都撞 8013
#[test]
fn stale_model_ref_heals_to_default_at_turn_start() {
    let models = bbrt_aigw::new_registry();
    bbrt_aigw::replace_registry(&models, registry_with("a1", "glm-5.4"));
    let model = ScriptModel::new(vec![Ok(text_answer("好了"))]);
    let log = Arc::new(CaptureLog::default());
    let sink = Arc::new(CollectSink::default());
    let mut r = SessionRunner::new(
        "s-stale".into(),
        "/tmp/ws".into(),
        PermissionMode::AutoEdit,
        Some("p:1:glm-5.3".into()),
    );
    r.models = Some(Arc::clone(&models));
    let report = r.run_turn(
        "查一下",
        &script_deps(&model, log.clone(), sink.clone()),
        None,
    );
    assert_eq!(report.stop, TurnStop::Completed);
    assert_eq!(
        switched_events(&events_of(sink.as_ref())),
        vec![(None, "stale".into())]
    );
    assert_eq!(
        rows_of(log.as_ref(), "model.switched"),
        vec![r#"{"model":null,"reason":"stale"}"#]
    );
    assert_eq!(
        rows_of(log.as_ref(), "set_model"),
        vec!["<default>".to_string()]
    );
}

/// 续跑同样自愈：首回合因密钥被拒收口 → 用户去设置页删了原供应商、另配一个 →
/// 点「重试」时回落到新默认模型。引用有效时不触发（首回合无切换事件）
#[test]
fn resume_heals_stale_model_after_provider_replaced() {
    let models = bbrt_aigw::new_registry();
    bbrt_aigw::replace_registry(&models, registry_with("old", "m"));
    let model = ScriptModel::new(vec![Err(auth_rejected()), Ok(text_answer("续上了"))]);
    let log = Arc::new(CaptureLog::default());
    let sink = Arc::new(CollectSink::default());
    let mut r = SessionRunner::new(
        "s-stale2".into(),
        "/tmp/ws".into(),
        PermissionMode::AutoEdit,
        Some("p:old:m".into()),
    );
    r.models = Some(Arc::clone(&models));
    assert_eq!(
        r.run_turn(
            "查一下",
            &script_deps(&model, log.clone(), sink.clone()),
            None
        )
        .stop,
        TurnStop::ModelRejected
    );
    assert!(
        switched_events(&events_of(sink.as_ref())).is_empty(),
        "引用有效时不动会话模型"
    );
    assert!(
        rows_of(log.as_ref(), "set_model").is_empty(),
        "没发生自愈就不写库"
    );

    bbrt_aigw::replace_registry(&models, registry_with("new", "m2"));
    let report = r
        .resume_turn(&script_deps(&model, log.clone(), sink.clone()))
        .unwrap();
    assert_eq!(report.stop, TurnStop::Completed);
    assert_eq!(model.calls(), 2);
    assert_eq!(
        switched_events(&events_of(sink.as_ref())),
        vec![(None, "stale".into())]
    );
    // 库里存的会话模型同步改掉（重开会话不再指向已删的供应商）
    assert_eq!(
        rows_of(log.as_ref(), "set_model"),
        vec!["<default>".to_string()]
    );
}

/// 清单还是空的时候不下结论（宿主尚未下发 `model.providers`，或用户还没配）：
/// 有效引用原样保留，不被误判失效清掉
#[test]
fn empty_registry_does_not_heal_valid_ref() {
    let models = bbrt_aigw::new_registry();
    let model = ScriptModel::new(vec![Ok(text_answer("好了"))]);
    let log = Arc::new(CaptureLog::default());
    let sink = Arc::new(CollectSink::default());
    let mut r = SessionRunner::new(
        "s-empty".into(),
        "/tmp/ws".into(),
        PermissionMode::AutoEdit,
        Some("p:a1:m".into()),
    );
    r.models = Some(Arc::clone(&models));
    let report = r.run_turn(
        "查一下",
        &script_deps(&model, log.clone(), sink.clone()),
        None,
    );
    assert_eq!(report.stop, TurnStop::Completed);
    assert!(switched_events(&events_of(sink.as_ref())).is_empty());
    assert!(rows_of(log.as_ref(), "model.switched").is_empty());
    assert!(rows_of(log.as_ref(), "set_model").is_empty());
}

/// 等首字期间点停止（2026-12-06 模型直连）：主循环把自己的中断旗交给带取消旗的
/// 请求入口；旗一置位传输层以 Cancelled 断开，回合按「用户中断」收口，不出错误卡
struct WaitUntilCancelled {
    calls: AtomicUsize,
}
impl ChatClient for WaitUntilCancelled {
    fn chat(&self, _req: &ChatRequest) -> Result<Stream, AigwError> {
        panic!("主循环应走带取消旗的入口 chat_once_cancellable");
    }
    fn chat_once_cancellable(
        &self,
        _req: &ChatRequest,
        cancel: Arc<AtomicBool>,
    ) -> Result<Stream, AigwError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !cancel.load(Ordering::SeqCst) {
            assert!(
                Instant::now() < deadline,
                "5 秒内取消旗未被置位：主循环没把自己的中断旗交进来"
            );
            thread::sleep(Duration::from_millis(5));
        }
        Err(AigwError::StreamInterrupted(StreamBreak::Cancelled))
    }
}

#[test]
fn cancel_while_waiting_for_first_token_ends_as_user_interrupt() {
    let model = Arc::new(WaitUntilCancelled {
        calls: AtomicUsize::new(0),
    });
    let sink = Arc::new(CollectSink::default());
    let mut r = SessionRunner::new(
        "s-cancel".into(),
        "/tmp/ws".into(),
        PermissionMode::AutoEdit,
        None,
    );
    let flag = Arc::clone(&r.interrupted);
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(30));
        flag.store(true, Ordering::SeqCst);
    });
    let report = r.run_turn(
        "查一下",
        &deps(model.clone(), Arc::new(CaptureLog::default()), sink.clone()),
        None,
    );
    assert_eq!(model.calls.load(Ordering::SeqCst), 1);
    assert!(report.interrupted);
    assert_eq!(report.stop, TurnStop::Interrupted);
    assert_eq!(report.retries, 0, "取消不算失败，不重发");
    let evs = events_of(sink.as_ref());
    assert!(
        !evs.iter().any(|e| matches!(e, SessionEvent::Error { .. })),
        "取消不出错误卡：{evs:?}"
    );
    assert_eq!(final_state(&evs), ("idle".into(), "user-interrupt".into()));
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
    assert_eq!(report.stop, TurnStop::ModelUnreachable);
}

/// 错误卡定位行（2026-12-06）：会话模型解析得到时，详情带供应商名、上游模型名与
/// 主机名——用户一眼看到是「哪一家、哪个模型」出的事；只给主机，不给完整地址
#[test]
fn detail_locates_provider_model_and_host() {
    let models = bbrt_aigw::new_registry();
    bbrt_aigw::replace_registry(
        &models,
        ModelRegistry {
            providers: vec![ProviderEntry {
                id: "a1".into(),
                name: "智谱".into(),
                base_url: "https://open.bigmodel.cn/api/paas/v4/secret-path".into(),
                api_key: "sk-secret-key-1234567890".into(),
                models: vec![],
                profile: String::new(),
            }],
            default_model: Some("p:a1:glm-5.4".into()),
        },
    );
    let model = ScriptModel::new(vec![Err(AigwError::http(ErrorKind::Billing, 402))]);
    let log = Arc::new(CaptureLog::default());
    let sink = Arc::new(CollectSink::default());
    let mut r = SessionRunner::new(
        "s-locate".into(),
        "/tmp/ws".into(),
        PermissionMode::AutoEdit,
        Some("p:a1:glm-4.7".into()),
    );
    r.models = Some(models);
    r.run_turn("查一下", &script_deps(&model, log, sink.clone()), None);
    let (_, _, detail) = error_events(&events_of(sink.as_ref())).pop().unwrap();
    let detail = detail.unwrap();
    assert_eq!(detail.provider_id.as_deref(), Some("a1"));
    assert_eq!(detail.provider.as_deref(), Some("智谱"));
    assert_eq!(detail.model.as_deref(), Some("glm-4.7"));
    assert_eq!(detail.host.as_deref(), Some("open.bigmodel.cn"));
    let serialized = serde_json::to_string(&detail).unwrap();
    assert!(
        !serialized.contains("secret-path"),
        "不外泄完整地址：{serialized}"
    );
    assert!(
        !serialized.contains("sk-secret"),
        "不外泄密钥：{serialized}"
    );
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
        Err(auth_rejected()),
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
    let model = ScriptModel::new(vec![Err(auth_rejected()), Ok(text_answer("续上的回复"))]);
    let log = Arc::new(CaptureLog::default());
    let sink = Arc::new(CollectSink::default());
    let mut r = runner();
    let first = r.run_turn(
        "查一下",
        &script_deps(&model, log.clone(), sink.clone()),
        None,
    );
    assert_eq!(first.stop, TurnStop::ModelRejected);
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
    assert_eq!(first.stop, TurnStop::ModelUnreachable);
    let second = r.resume_turn(&script_deps(&model, log, sink)).unwrap();
    assert_eq!(model.calls(), 7);
    assert_eq!(second.stop, TurnStop::Completed);
    assert_eq!(second.retries, 0, "续跑回合的重试计数独立");
}

/// manager 层：正常结束的会话拒绝续跑；因模型错误中断的会话可续。manager 建的
/// runner 用生产重试策略（1s 起步退避），故剧本用鉴权失败（不重试）构造可续跑形态
#[test]
fn manager_resume_rejects_completed_and_allows_interrupted() {
    let model = ScriptModel::new(vec![
        Ok(text_answer("第一次就完成")),
        Err(auth_rejected()),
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
        display_name: None,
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
        TurnStop::ModelRejected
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
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(30));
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

/// 流内心跳=等待期检查点：首字迟迟不来时，KeepAlive 事件到达后循环查中断旗并收口
/// （公司网关心跳已随网关退役，这里验的是主循环对流内事件的既有处理；「等首字
/// 期间点停止」现在由带取消旗的请求入口保证，见上一个用例）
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
                    // 上游先来一条心跳
                    1 => {
                        thread::sleep(Duration::from_millis(80));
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
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(30));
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
