//! 后台回合标记（bg）逐回合传参，不再放 manager 级共享槽（2026-12-25 真机事故）。
//!
//! 事故：`user.message` 分支把 bg 写进 `SessionManager.next_bg`（整个 manager 一个
//! bool），由下一个开跑的回合 take 走。16:02:13 事项会话派发（bg=false，会话
//! sess_991c3012）与负责人「接续」轮（bg=true，会话 sess_51f0f18b）同一毫秒起动，
//! 两个回合线程互相顶掉了对方的标记——负责人轮拿到 bg=false，后台提示词【接续】
//! 直接漏进对话流（用户在「与助手对话」里看到一条自己没发过的用户消息）。
//! 现在 bg 是 `run_turn_mode` 的参数：谁的回合带谁的标记。

use std::sync::{Arc, Mutex};
use std::time::Duration;

use bbrt_aigw::{ChatClient, ChatRequest, FinishReason, StreamEvent, ToolSpec, Usage};
use bbrt_sec::gate::PermissionMode;
use bbrt_session::events::{SessionEvent, SessionSink};
use bbrt_session::executor::{CheckOutcome, ToolExecutor, ToolInvocation, ToolOutcome};
use bbrt_session::loop_runner::{EventLog, LoopDeps};
use bbrt_session::manager::{SessionManager, StartParams};

#[derive(Default)]
struct CollectSink(Mutex<Vec<SessionEvent>>);
impl SessionSink for CollectSink {
    fn emit(&self, evt: SessionEvent) {
        self.0.lock().unwrap().push(evt);
    }
}

/// 回一段文本；稍钝 30ms，让两个会话的回合真的叠在一起跑
struct SlowTextModel;
impl ChatClient for SlowTextModel {
    fn chat(
        &self,
        _req: &ChatRequest,
    ) -> Result<
        Box<dyn Iterator<Item = Result<StreamEvent, bbrt_aigw::AigwError>> + Send>,
        bbrt_aigw::AigwError,
    > {
        std::thread::sleep(Duration::from_millis(30));
        let events: Vec<Result<StreamEvent, bbrt_aigw::AigwError>> = vec![
            Ok(StreamEvent::TextDelta {
                text: "好的，收到。".into(),
            }),
            Ok(StreamEvent::Done {
                finish: FinishReason::Stop,
                usage: Usage {
                    prompt_tokens: 3,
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

/// 记录型 WAL：带 session id，按会话找 user.text
#[derive(Default)]
struct CaptureLog(Mutex<Vec<(String, String, String)>>);
impl EventLog for CaptureLog {
    fn append(&self, session_id: &str, t: &str, p: &str) {
        self.0
            .lock()
            .unwrap()
            .push((session_id.to_string(), t.to_string(), p.to_string()));
    }
}

fn deps(log: Arc<CaptureLog>) -> LoopDeps {
    LoopDeps {
        model: Arc::new(SlowTextModel),
        tools: Arc::new(NopTools),
        memory: None,
        wal: log,
        sink: Arc::new(CollectSink::default()),
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        hooks: bbrt_session::hooks::HookSys::offline(),
        budget: Default::default(),
    }
}

fn params(title: &str) -> StartParams {
    StartParams {
        workspace: "/ws".into(),
        mode: PermissionMode::AutoEdit,
        model_override: None,
        title: title.into(),
        restored: None,
        unattended: false,
        scene: Default::default(),
        display_name: None,
    }
}

/// 两个会话的回合同时起动（一个 bg、一个非 bg）：各拿各的标记，不互相顶掉
#[test]
fn bg_flag_follows_its_own_turn_not_a_manager_slot() {
    let log = Arc::new(CaptureLog::default());
    let mgr = Arc::new(SessionManager::new(deps(log.clone()), None));
    for sid in ["s-bg", "s-fg"] {
        mgr.start(sid.into(), params(sid)).unwrap();
    }
    let m1 = mgr.clone();
    let a = std::thread::spawn(move || {
        m1.run_turn_mode("s-bg", "后台轮：接续", &[], None, false, true)
            .unwrap()
    });
    let m2 = mgr.clone();
    let b = std::thread::spawn(move || {
        m2.run_turn_mode("s-fg", "前台消息", &[], None, true, false)
            .unwrap()
    });
    a.join().unwrap();
    b.join().unwrap();

    let rows = log.0.lock().unwrap();
    let text_of = |sid: &str| {
        rows.iter()
            .find(|(s, t, _)| s == sid && t == "user.text")
            .map(|(_, _, p)| p.clone())
            .expect("缺 user.text 行")
    };
    let bg = text_of("s-bg");
    assert!(
        bg.contains("\"bg\":true"),
        "后台回合的 user.text 必须带 bg:true：{bg}"
    );
    let fg = text_of("s-fg");
    assert!(
        !fg.contains("\"bg\""),
        "非后台回合不能带上别的回合的 bg 标记：{fg}"
    );
}
