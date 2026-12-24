//! 模型上下文窗口通报（2026-12-05，model.context_window）：压缩阈值跟模型真实
//! 窗口走——窗口由宿主按桌面端上下文注册表解析后通报，runtime 采信规则与生效
//! 时机在此锁定。可观测口径=WAL 行 model.window 的 applied 字段
//! （live=已装载会话即时生效 / start=会话装载时套用 / rejected=未采信）。

use std::sync::{Arc, Mutex};

use bbrt_aigw::{ChatClient, ChatRequest, FinishReason, StreamEvent, ToolSpec, Usage};
use bbrt_sec::gate::PermissionMode;
use bbrt_session::events::{SessionEvent, SessionSink};
use bbrt_session::executor::{CheckOutcome, ToolExecutor, ToolInvocation, ToolOutcome};
use bbrt_session::loop_runner::{EventLog, LoopDeps};
use bbrt_session::manager::{SessionManager, StartParams};
use bbrt_session::ReplayReport;

#[derive(Default)]
struct CollectSink(Mutex<Vec<SessionEvent>>);
impl SessionSink for CollectSink {
    fn emit(&self, evt: SessionEvent) {
        self.0.lock().unwrap().push(evt);
    }
}

/// 固定回一段文本的模型
struct TextModel;
impl ChatClient for TextModel {
    fn chat(
        &self,
        _req: &ChatRequest,
    ) -> Result<
        Box<dyn Iterator<Item = Result<StreamEvent, bbrt_aigw::AigwError>> + Send>,
        bbrt_aigw::AigwError,
    > {
        let events: Vec<Result<StreamEvent, bbrt_aigw::AigwError>> = vec![
            Ok(StreamEvent::TextDelta {
                text: "收到，这一轮已完整处理完毕，没有待办事项需要继续跟进。".into(),
            }),
            Ok(StreamEvent::Done {
                finish: FinishReason::Stop,
                usage: Usage {
                    prompt_tokens: 5,
                    completion_tokens: 2,
                    cached_tokens: None,
                },
                model: Some("glm-5.4".into()),
            }),
        ];
        Ok(Box::new(events.into_iter()))
    }
}

struct NopTools;
impl ToolExecutor for NopTools {
    fn check(&self, _mode: PermissionMode, _call: &ToolInvocation) -> CheckOutcome {
        CheckOutcome::Allow {
            source: String::new(),
        }
    }
    fn execute(&self, _mode: PermissionMode, _call: &ToolInvocation) -> ToolOutcome {
        ToolOutcome::Ok {
            summary: "ok".into(),
            truncated: false,
            exit_code: None,
            duration_ms: 0,
        }
    }
    fn record_grant(
        &self,
        _mode: PermissionMode,
        _call: &ToolInvocation,
        _scope: bbrt_sec::memory::GrantScope,
    ) -> Result<(), String> {
        Ok(())
    }
    fn tool_specs(&self) -> Vec<ToolSpec> {
        vec![]
    }
}

/// 记录型 WAL：只看 model.window 行的 applied
#[derive(Default)]
struct CaptureLog(Mutex<Vec<(String, String)>>);
impl EventLog for CaptureLog {
    fn append(&self, _session_id: &str, t: &str, p: &str) {
        self.0.lock().unwrap().push((t.to_string(), p.to_string()));
    }
}

fn deps(log: Arc<CaptureLog>) -> LoopDeps {
    LoopDeps {
        model: Arc::new(TextModel),
        tools: Arc::new(NopTools),
        memory: None,
        wal: log,
        sink: Arc::new(CollectSink::default()),
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        hooks: bbrt_session::hooks::HookSys::offline(),
        budget: Default::default(),
    }
}

/// 本套件里 model.window 行的 applied 序列（按发生先后）
fn applied(log: &CaptureLog) -> Vec<String> {
    log.0
        .lock()
        .unwrap()
        .iter()
        .filter(|(t, _)| t == "model.window")
        .map(|(_, p)| {
            serde_json::from_str::<serde_json::Value>(p).unwrap()["applied"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect()
}

fn params(model_override: Option<&str>, restored: Option<ReplayReport>) -> StartParams {
    StartParams {
        workspace: "/ws".into(),
        mode: PermissionMode::AutoEdit,
        model_override: model_override.map(str::to_string),
        title: "窗口通报".into(),
        restored,
        unattended: false,
        scene: Default::default(),
        display_name: None,
    }
}

/// 会话装载前到达的通报进待套用表（不落 WAL），装载时套用：按直达引用解析的
/// 恒采信——应用重启后前端读历史即下发，早于首条消息触发的复活
#[test]
fn window_before_load_applied_at_start_when_from_ref() {
    let log = Arc::new(CaptureLog::default());
    let mgr = SessionManager::new(deps(log.clone()), None);
    mgr.set_context_window("s-w1", "glm-5.4", 1_048_576, true);
    assert!(applied(&log).is_empty(), "未装载：只记待套用表");
    mgr.start("s-w1".into(), params(Some("p:3:glm-5.4"), None))
        .unwrap();
    assert_eq!(applied(&log), vec!["start"]);
    mgr.end("s-w1", "").unwrap();
    // 会话结束后待套用表清空：旧值不会带给下一次装载
    assert_eq!(applied(&log).len(), 1);
}

/// 按上游回报名解析的通报有条件采信：新建会话（没有任何响应）与「切过模型后
/// 还没收到响应」都不采——宿主手里是上一个模型的回报名，窗口对新模型不成立
#[test]
fn upstream_window_rejected_without_response_under_current_model() {
    let log = Arc::new(CaptureLog::default());
    let mgr = SessionManager::new(deps(log.clone()), None);
    // 装载前到达 + 新建会话
    mgr.set_context_window("s-w2", "glm-5.4", 1_048_576, false);
    mgr.start("s-w2".into(), params(None, None)).unwrap();
    assert_eq!(applied(&log), vec!["rejected"]);

    // 已装载但没有响应过
    mgr.set_context_window("s-w2", "glm-5.4", 1_048_576, false);
    assert_eq!(applied(&log), vec!["rejected", "rejected"]);

    // 响应过一次（出自当前模型）→ 采信
    mgr.run_turn("s-w2", "你好", None).unwrap();
    mgr.set_context_window("s-w2", "glm-5.4", 1_048_576, false);
    assert_eq!(applied(&log), vec!["rejected", "rejected", "live"]);

    // 切模型=清空，回到「未响应」；直达引用的通报不受影响
    mgr.switch_model(Some("s-w2"), Some("p:3:glm-4.5"), "user")
        .unwrap();
    mgr.set_context_window("s-w2", "glm-5.4", 1_048_576, false);
    mgr.set_context_window("s-w2", "glm-4.5", 131_072, true);
    assert_eq!(
        applied(&log),
        vec!["rejected", "rejected", "live", "rejected", "live"]
    );
}

/// 复活会话：重放事实「最近一次响应出自当前模型」为真时，装载前的上游回报名
/// 通报直接套用——长会话重启后首个请求就按模型真实窗口判压缩
#[test]
fn revived_session_accepts_upstream_window_when_last_response_is_current() {
    let log = Arc::new(CaptureLog::default());
    let mgr = SessionManager::new(deps(log.clone()), None);
    mgr.set_context_window("s-w3", "glm-5.4", 1_048_576, false);
    let restored = ReplayReport {
        found: true,
        response_under_current_model: true,
        ..Default::default()
    };
    mgr.start("s-w3".into(), params(None, Some(restored)))
        .unwrap();
    assert_eq!(applied(&log), vec!["start"]);

    // 切过模型后才重启：不采，等新模型的响应回报名
    mgr.set_context_window("s-w4", "glm-5.4", 1_048_576, false);
    let switched = ReplayReport {
        found: true,
        response_under_current_model: false,
        ..Default::default()
    };
    mgr.start("s-w4".into(), params(None, Some(switched)))
        .unwrap();
    assert_eq!(applied(&log), vec!["start", "rejected"]);
}

/// 回退（消息编辑重发）不把窗口打回默认 128k（2026-12-24 真机 sess_319b6cee）：
/// 回退掉的若是当前模型的第一次响应，采信状态会按重放事实变回「未响应」；此时
/// 按直达引用解析的窗口仍要重新套用——否则本会话后续各轮都按 128k 默认窗口判
/// 压缩（真机：1M 模型压缩完估 158913 对 115200 直接 8010）
#[test]
fn rollback_reapplies_from_ref_window() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Mutex::new(
        bbrt_store::Store::open(&dir.path().join("runtime.db")).unwrap(),
    ));
    let wal: Arc<dyn EventLog> = store.clone();
    let mgr = SessionManager::new(
        LoopDeps {
            model: Arc::new(TextModel),
            tools: Arc::new(NopTools),
            memory: None,
            wal,
            sink: Arc::new(CollectSink::default()),
            skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
            hooks: bbrt_session::hooks::HookSys::offline(),
            budget: Default::default(),
        },
        Some(store.clone()),
    );
    mgr.start("s-rbwf".into(), params(Some("p:3:glm-5.4"), None))
        .unwrap();
    mgr.set_context_window("s-rbwf", "glm-5.4", 1_048_576, true);
    mgr.run_turn("s-rbwf", "第一个问题", None).unwrap();
    assert_eq!(
        store_windows(&store, "s-rbwf").last().map(|w| w.0.clone()),
        Some("live".to_string())
    );

    // 回退掉这轮（也是当前模型的第一次响应）：直达引用的窗口重新套用
    mgr.rollback_to_user("s-rbwf", 0, "第一个问题").unwrap();
    let windows = store_windows(&store, "s-rbwf");
    assert_eq!(
        windows.last().map(|w| w.0.clone()),
        Some("live".to_string()),
        "回退后应重新套用直达引用窗口: {windows:?}"
    );
    assert_eq!(windows.last().unwrap().1, Some(1_048_576));
}

/// 按上游回报名解析的窗口在回退后仍保守：被回退掉的是当前模型唯一一次响应时
/// 采信状态无从证实，仍回落默认值（等下一次响应再采信）
#[test]
fn rollback_drops_upstream_window_without_response() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Mutex::new(
        bbrt_store::Store::open(&dir.path().join("runtime.db")).unwrap(),
    ));
    let wal: Arc<dyn EventLog> = store.clone();
    let mgr = SessionManager::new(
        LoopDeps {
            model: Arc::new(TextModel),
            tools: Arc::new(NopTools),
            memory: None,
            wal,
            sink: Arc::new(CollectSink::default()),
            skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
            hooks: bbrt_session::hooks::HookSys::offline(),
            budget: Default::default(),
        },
        Some(store.clone()),
    );
    mgr.start("s-rbup".into(), params(None, None)).unwrap();
    mgr.run_turn("s-rbup", "第一个问题", None).unwrap();
    mgr.set_context_window("s-rbup", "glm-5.4", 1_048_576, false);
    assert_eq!(
        store_windows(&store, "s-rbup").last().map(|w| w.0.clone()),
        Some("live".to_string())
    );

    mgr.rollback_to_user("s-rbup", 0, "第一个问题").unwrap();
    let windows = store_windows(&store, "s-rbup");
    assert_eq!(
        windows.last().map(|w| w.0.clone()),
        Some("rejected".to_string()),
        "回退后无响应可证，上游回报名不采: {windows:?}"
    );
    // 行里仍记通报原文（供排障），采信与否看 applied
    assert_eq!(windows.last().unwrap().1, Some(1_048_576));
}

/// 会话的 model.window 行（按发生先后）：（applied、window）
fn store_windows(
    store: &Arc<Mutex<bbrt_store::Store>>,
    session_id: &str,
) -> Vec<(String, Option<u64>)> {
    let store = store.lock().unwrap();
    store
        .events_after(session_id, 0, 10_000)
        .unwrap()
        .into_iter()
        .filter(|e| e.type_ == "model.window")
        .map(|e| {
            let v: serde_json::Value = serde_json::from_str(&e.payload).unwrap();
            (
                v["applied"].as_str().unwrap_or("").to_string(),
                v["context_window"].as_u64(),
            )
        })
        .collect()
}

/// 非法值（0）不当作窗口：采信后回落默认值
#[test]
fn zero_window_means_default() {
    let log = Arc::new(CaptureLog::default());
    let mgr = SessionManager::new(deps(log.clone()), None);
    mgr.start("s-w5".into(), params(None, None)).unwrap();
    mgr.run_turn("s-w5", "你好", None).unwrap();
    mgr.set_context_window("s-w5", "glm-5.4", 0, false);
    let last = {
        let rows = log.0.lock().unwrap();
        rows.iter()
            .filter(|(t, _)| t == "model.window")
            .last()
            .map(|(_, p)| p.clone())
            .unwrap()
    };
    let v: serde_json::Value = serde_json::from_str(&last).unwrap();
    assert_eq!(v["applied"], "live");
    assert!(v["context_window"].is_null(), "0 不当作窗口: {v}");
}
