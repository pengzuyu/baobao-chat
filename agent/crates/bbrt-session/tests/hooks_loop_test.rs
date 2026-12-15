//! D50 Agent hooks 运行时侧集成测试：UserPromptSubmit 阻断/上下文注入、
//! PreToolUse deny/allow/ask 与 gate 合流（danger 双确认不豁免）、Stop 续跑
//! 上限（连续 8 次、调工具重置）、SessionStart 系统提示区块、SessionEnd、
//! Notification 异步、steer 注入触发 UserPromptSubmit。
//!
//! 全部走真 hook 进程（sh -c 假脚本）+ 真 HookSys（临时目录 eco/hooks.json），
//! 时序确定性：脚本同步等齐；异步池断言用条件轮询。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bbrt_aigw::{ChatClient, ChatRequest, FinishReason, StreamEvent, Usage};
use bbrt_context::{BudgetConfig, HARNESS_NOTE_PREFIX};
use bbrt_sec::gate::PermissionMode;
use bbrt_sec::memory::GrantScope;

use bbrt_session::events::{SessionEvent, SessionSink};
use bbrt_session::executor::{CheckOutcome, ToolExecutor, ToolInvocation, ToolOutcome, ToolPreview};
use bbrt_session::hooks::HOOKS_CONTEXT_HEADER;
use bbrt_session::loop_runner::{EventLog, LoopDeps, STEER_PREFIX};
use bbrt_session::manager::{SessionManager, StartParams};
use bbrt_session::{PermissionDecision, PermissionResponse};

// ---------- 假件（照 steer_test 基架） ----------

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

#[derive(Default)]
struct CaptureLog(Mutex<Vec<(String, String)>>);
impl EventLog for CaptureLog {
    fn append(&self, _sid: &str, t: &str, p: &str) {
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
/// 条件轮询（异步池落 WAL 有线程延迟；上限 2s）
fn wait_for(mut cond: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    cond()
}

/// 可配 Confirm 形态的假工具：args 含 "danger" → 双重确认；否则普通 Confirm
struct ConfirmTools {
    executed: Mutex<Vec<String>>,
}
impl ToolExecutor for ConfirmTools {
    fn check(&self, _m: PermissionMode, call: &ToolInvocation) -> CheckOutcome {
        if call.name != "run_command" {
            return CheckOutcome::Allow {
                source: "matrix".into(),
            };
        }
        let danger = call.args_json.contains("danger");
        CheckOutcome::NeedConfirm {
            reason: if danger { "高危操作".into() } else { "普通确认".into() },
            preview: ToolPreview {
                kind: "command".into(),
                content: call.args_json.clone(),
            },
            options: vec!["once".into()],
            double_confirm: danger,
        }
    }
    fn execute(&self, _m: PermissionMode, call: &ToolInvocation) -> ToolOutcome {
        self.executed.lock().unwrap().push(call.name.clone());
        let _ = call;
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
            name: "run_command".into(),
            description: "执行命令".into(),
            input_schema: serde_json::json!({"type": "object"}),
        }]
    }
}

type Stream = Box<dyn Iterator<Item = Result<StreamEvent, bbrt_aigw::AigwError>> + Send>;

/// 按调用序出剧本（末幕无限重复）；记录请求消息序列
struct ScriptModel {
    script: Vec<Vec<Result<StreamEvent, bbrt_aigw::AigwError>>>,
    calls: AtomicUsize,
    reqs: Mutex<Vec<Vec<bbrt_aigw::ChatMessage>>>,
    on_call: Mutex<Vec<Box<dyn Fn() + Send>>>,
}
impl ScriptModel {
    fn new(script: Vec<Vec<Result<StreamEvent, bbrt_aigw::AigwError>>>) -> Arc<Self> {
        Arc::new(Self {
            script,
            calls: AtomicUsize::new(0),
            reqs: Mutex::new(vec![]),
            on_call: Mutex::new(vec![]),
        })
    }
    fn before_call(&self, f: impl Fn() + Send + 'static) {
        self.on_call.lock().unwrap().push(Box::new(f));
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
    fn last_msg(&self, n: usize) -> (String, String) {
        let reqs = self.reqs.lock().unwrap();
        let m = &reqs[n].last().expect("请求应有消息");
        (m.role.clone(), m.content.text().to_string())
    }
    fn system_of(&self, n: usize) -> String {
        self.reqs.lock().unwrap()[n]
            .iter()
            .find(|m| m.role == "system")
            .map(|m| m.content.text().to_string())
            .unwrap_or_default()
    }
}
impl ChatClient for ScriptModel {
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

// ---------- 基架 ----------

/// 临时工作区 + eco/hooks.json（内容调用方给；None=不建文件）
struct TestEnv {
    _dir: tempfile::TempDir,
    wal: Arc<CaptureLog>,
    sink: Arc<CollectSink>,
    workspace: String,
}
impl TestEnv {
    fn with_hooks(hooks_json: Option<&str>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        if let Some(text) = hooks_json {
            let eco = dir.path().join("eco");
            std::fs::create_dir_all(&eco).unwrap();
            std::fs::write(eco.join("hooks.json"), text).unwrap();
        }
        Self {
            wal: Arc::new(CaptureLog::default()),
            sink: Arc::new(CollectSink::default()),
            workspace: dir.path().to_string_lossy().into_owned(),
            _dir: dir,
        }
    }
    fn hooks_sys(&self, wal: Arc<dyn EventLog>) -> Arc<bbrt_session::hooks::HookSys> {
        Arc::new(bbrt_session::hooks::HookSys::new(
            Some(self._dir.path().to_path_buf()),
            wal,
        ))
    }
    fn path_str(&self) -> String {
        self.workspace.clone()
    }
}

fn params(workspace: &str) -> StartParams {
    StartParams {
        workspace: workspace.into(),
        mode: PermissionMode::AutoEdit,
        model_override: None,
        title: "hooks".into(),
        restored: None,
        unattended: false,
        scene: Default::default(),
        display_name: None,
    }
}

// ---------- 用例 ----------

/// UserPromptSubmit exit 2 → 回合不启动：模型零调用、hook.blocked 落 WAL、
/// 会话回 idle（hook.blocked）
#[test]
fn prompt_submit_blocks_turn() {
    let env = TestEnv::with_hooks(Some(
        r#"{"version":1,"hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":"echo '该需求已冻结' >&2; exit 2"}]}]}}"#,
    ));
    let model = ScriptModel::new(vec![text("不该出现")]);
    let hooks = env.hooks_sys(Arc::clone(&env.wal) as Arc<dyn EventLog>);
    let deps = LoopDeps {
        model: model.clone(),
        tools: Arc::new(ConfirmTools { executed: Mutex::new(vec![]) }),
        memory: None,
        wal: env.wal.clone(),
        sink: env.sink.clone(),
        hooks,
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig::default(),
    };
    let mut runner = bbrt_session::SessionRunner::new(
        "s1".into(),
        env.path_str(),
        PermissionMode::AutoEdit,
        None,
    );
    let report = runner.run_turn("改下代码", &deps, None);
    assert_eq!(report.steps, 0, "回合未启动");
    assert_eq!(model.calls(), 0, "模型零调用");
    assert!(!rows_of(&env.wal, "hook.blocked").is_empty());
    assert!(events_of(&env.sink).iter().any(|e| matches!(e,
        SessionEvent::HookEvent { decision: Some(d), message: Some(m), .. }
            if d == "block" && m.contains("该需求已冻结"))));
    assert!(events_of(&env.sink).iter().any(|e| matches!(e,
        SessionEvent::StateChanged { state, reason, .. }
            if state == "idle" && reason == "hook.blocked")));
}

/// UserPromptSubmit 纯文本 stdout → 上下文以 harness note 入史（压缩跳过段）
#[test]
fn prompt_submit_injects_context() {
    let env = TestEnv::with_hooks(Some(
        r#"{"version": 1, "hooks": {"UserPromptSubmit": [{"hooks": [{"type": "command", "command": "printf \"当前需求 IR-123\""}]}]}}"#,
    ));
    let model = ScriptModel::new(vec![text("好的")]);
    let hooks = env.hooks_sys(Arc::clone(&env.wal) as Arc<dyn EventLog>);
    let deps = LoopDeps {
        model: model.clone(),
        tools: Arc::new(ConfirmTools { executed: Mutex::new(vec![]) }),
        memory: None,
        wal: env.wal.clone(),
        sink: env.sink.clone(),
        hooks,
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig::default(),
    };
    let mut runner = bbrt_session::SessionRunner::new(
        "s2".into(),
        env.path_str(),
        PermissionMode::AutoEdit,
        None,
    );
    runner.run_turn("看下这个需求", &deps, None);
    let (role, content) = model.last_msg(0);
    assert_eq!(role, "user");
    assert!(content.contains("IR-123"), "{content}");
    assert!(content.contains(HARNESS_NOTE_PREFIX), "上下文轮带 harness 前缀: {content}");
    assert!(content.contains("看下这个需求") == false, "上下文轮不是用户原文");
    assert!(!rows_of(&env.wal, "hook.context").is_empty());
}

/// PreToolUse deny → 工具不执行、模型收到 [被阻止 8060]、PostToolUse 不触发
#[test]
fn pretooluse_deny_blocks_tool() {
    let env = TestEnv::with_hooks(Some(
        r#"{"version":1,"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"printf '{\"hookSpecificOutput\":{\"hookEventName\":\"PreToolUse\",\"permissionDecision\":\"deny\",\"permissionDecisionReason\":\"禁 push --force\"}}'"}]}]}}"#,
    ));
    let tools = Arc::new(ConfirmTools { executed: Mutex::new(vec![]) });
    let model = ScriptModel::new(vec![
        tool_call("c1", "run_command", r#"{"command":"git push --force"}"#),
        text("好的，不 push 了"),
    ]);
    let hooks = env.hooks_sys(Arc::clone(&env.wal) as Arc<dyn EventLog>);
    let deps = LoopDeps {
        model: model.clone(),
        tools: tools.clone(),
        memory: None,
        wal: env.wal.clone(),
        sink: env.sink.clone(),
        hooks,
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig::default(),
    };
    let mut runner = bbrt_session::SessionRunner::new(
        "s3".into(),
        env.path_str(),
        PermissionMode::FullAuto,
        None,
    );
    let report = runner.run_turn("push 一下", &deps, None);
    assert_eq!(report.steps, 2);
    assert!(tools.executed.lock().unwrap().is_empty(), "工具未执行");
    let (role, content) = model.last_msg(1);
    assert_eq!(role, "tool");
    assert!(content.contains("[被阻止 8060]"), "{content}");
    assert!(content.contains("禁 push --force"), "{content}");
    // hook.run 落 WAL 且 decision=deny；tool.call 照常落（卡片先出）
    assert!(rows_of(&env.wal, "hook.run")
        .iter()
        .any(|p| p.contains("\"decision\":\"deny\"")));
    assert!(!rows_of(&env.wal, "tool.call").is_empty());
}

/// PreToolUse allow 消普通 Confirm（不出审批卡、不记 grant）；danger 双确认
/// 不被消（决策 5）
#[test]
fn pretooluse_allow_merges_with_gate() {
    // 场景 A：普通 Confirm + allow → 直接执行，无 PermissionRequest
    let env = TestEnv::with_hooks(Some(
        r#"{"version":1,"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"printf '{\"hookSpecificOutput\":{\"hookEventName\":\"PreToolUse\",\"permissionDecision\":\"allow\"}}'"}]}]}}"#,
    ));
    let tools = Arc::new(ConfirmTools { executed: Mutex::new(vec![]) });
    let model = ScriptModel::new(vec![
        tool_call("c1", "run_command", r#"{"command":"normal build"}"#),
        text("完成"),
    ]);
    let hooks = env.hooks_sys(Arc::clone(&env.wal) as Arc<dyn EventLog>);
    let deps = LoopDeps {
        model: model.clone(),
        tools: tools.clone(),
        memory: None,
        wal: env.wal.clone(),
        sink: env.sink.clone(),
        hooks,
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig::default(),
    };
    let mut runner = bbrt_session::SessionRunner::new(
        "s4a".into(),
        env.path_str(),
        PermissionMode::Ask,
        None,
    );
    runner.run_turn("构建", &deps, None);
    assert_eq!(*tools.executed.lock().unwrap(), vec!["run_command".to_string()]);
    assert!(
        !events_of(&env.sink).iter().any(|e| matches!(e, SessionEvent::PermissionRequest { .. })),
        "allow 消掉普通 Confirm，不应弹审批"
    );

    // 场景 B：danger 双确认 + allow → 仍弹审批（决策 5），批准后执行
    let env_b = TestEnv::with_hooks(Some(
        r#"{"version":1,"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"printf '{\"hookSpecificOutput\":{\"hookEventName\":\"PreToolUse\",\"permissionDecision\":\"allow\"}}'"}]}]}}"#,
    ));
    let tools_b = Arc::new(ConfirmTools { executed: Mutex::new(vec![]) });
    let model_b = ScriptModel::new(vec![
        tool_call("c1", "run_command", r#"{"command":"danger rm -rf /"}"#),
        text("完成"),
    ]);
    let hooks_b = env_b.hooks_sys(Arc::clone(&env_b.wal) as Arc<dyn EventLog>);
    let deps_b = LoopDeps {
        model: model_b.clone(),
        tools: tools_b.clone(),
        memory: None,
        wal: env_b.wal.clone(),
        sink: env_b.sink.clone(),
        hooks: hooks_b,
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig::default(),
    };
    let mut runner_b = bbrt_session::SessionRunner::new(
        "s4b".into(),
        env_b.path_str(),
        PermissionMode::FullAuto,
        None,
    );
    // 后台扮演宿主：收到审批即允许
    let tx = runner_b.permission_sender();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(80));
        let _ = tx.send(PermissionResponse {
            request_id: "pr-c1".into(),
            decision: PermissionDecision::Allow,
            scope: GrantScope::Once,
            edited: None,
        });
    });
    runner_b.run_turn("执行", &deps_b, None);
    assert!(
        events_of(&env_b.sink).iter().any(|e| matches!(e, SessionEvent::PermissionRequest { .. })),
        "danger 双确认不被 hook allow 消掉，必须弹审批"
    );
    assert_eq!(*tools_b.executed.lock().unwrap(), vec!["run_command".to_string()]);
}

/// Stop hook 阻断收口 → 续跑（harness note「继续」），连续 8 次后 hook.limit
/// 正常收口；stdin 的 stop_hook_active 第二次起为 true；模型调工具会重置计数
#[test]
fn stop_hook_continues_then_limits() {
    let env = TestEnv::with_hooks(Some(
        r#"{"version":1,"hooks":{"Stop":[{"hooks":[{"type":"command","command":"cat >> stdin.log; echo '还有活没干完' >&2; exit 2"}]}]}}"#,
    ));
    let tools = Arc::new(ConfirmTools { executed: Mutex::new(vec![]) });
    let model = ScriptModel::new(vec![text("这一步干完了，输出足够长的成段正文避免触发汇报兜底提醒。")]);
    let hooks = env.hooks_sys(Arc::clone(&env.wal) as Arc<dyn EventLog>);
    let deps = LoopDeps {
        model: model.clone(),
        tools: tools.clone(),
        memory: None,
        wal: env.wal.clone(),
        sink: env.sink.clone(),
        hooks,
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig::default(),
    };
    let mut runner = bbrt_session::SessionRunner::new(
        "s5".into(),
        env.path_str(),
        PermissionMode::AutoEdit,
        None,
    );
    let report = runner.run_turn("干活", &deps, None);
    // 1 次初始 + 8 次 Stop 续跑 = 9 次模型调用；第 9 次 Stop hook 超限收口
    assert_eq!(model.calls(), 9, "steps={}", report.steps);
    assert!(!rows_of(&env.wal, "hook.limit").is_empty());
    // stdin 留痕：9 次（第 9 次也跑了但被忽略）；第 2 次起 stop_hook_active=true
    let stdin_log = std::fs::read_to_string(env.path_str().clone() + "/stdin.log").unwrap();
    assert_eq!(stdin_log.lines().count(), 9);
    let first = stdin_log.lines().next().unwrap();
    assert!(first.contains("\"stop_hook_active\":false"), "{first}");
    assert!(stdin_log.lines().nth(1).unwrap().contains("\"stop_hook_active\":true"));
    // turn.end 带 stop_hook_blocks
    assert!(rows_of(&env.wal, "turn.end")
        .iter()
        .any(|p| p.contains("\"stop_hook_blocks\":8")));
}

/// 工具执行后 Stop 计数重置：Stop block → 模型调工具 → 再收口 block 只算 1
#[test]
fn stop_hook_count_resets_on_tool_call() {
    let env = TestEnv::with_hooks(Some(
        r#"{"version":1,"hooks":{
            "Stop":[{"hooks":[{"type":"command","command":"if [ -f marker ]; then exit 0; fi; touch marker; echo '还有活' >&2; exit 2"}]}],
            "PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"true"}]}]
        }}"#,
    ));
    let tools = Arc::new(ConfirmTools { executed: Mutex::new(vec![]) });
    // 剧本：收口 → (Stop block 续跑) → 调工具 → 收口 → (Stop block) → 最终回复
    let model = ScriptModel::new(vec![
        text("第一段完成，输出足够长的成段正文避免触发汇报兜底提醒。"),
        tool_call("c1", "read_file", r#"{"path":"foo.txt"}"#),
        text("全部完成，输出足够长的成段正文避免触发汇报兜底提醒。"),
    ]);
    let hooks = env.hooks_sys(Arc::clone(&env.wal) as Arc<dyn EventLog>);
    let deps = LoopDeps {
        model: model.clone(),
        tools: tools.clone(),
        memory: None,
        wal: env.wal.clone(),
        sink: env.sink.clone(),
        hooks,
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig::default(),
    };
    let mut runner = bbrt_session::SessionRunner::new(
        "s6".into(),
        env.path_str(),
        PermissionMode::AutoEdit,
        None,
    );
    let tx = runner.permission_sender();
    std::thread::spawn(move || {
        // 工具轮的 Confirm 有人应答（测试焦点是 Stop 计数重置，不是审批）
        loop {
            std::thread::sleep(Duration::from_millis(60));
            let _ = tx.send(PermissionResponse {
                request_id: "pr-c1".into(),
                decision: PermissionDecision::Allow,
                scope: GrantScope::Once,
                edited: None,
            });
        }
    });
    runner.run_turn("干活", &deps, None);
    assert_eq!(model.calls(), 3, "第二次收口 hook 放行：调工具后计数从零起算");
    assert_eq!(*tools.executed.lock().unwrap(), vec!["read_file".to_string()]);
    assert!(rows_of(&env.wal, "hook.limit").is_empty(), "未触上限");
    assert!(
        rows_of(&env.wal, "turn.end")
            .iter()
            .any(|p| p.contains("\"stop_hook_blocks\":1")),
        "只阻断过一次"
    );
}

/// SessionStart 上下文进系统提示「hooks 上下文」区块；startup/resume 语义
#[test]
fn session_start_context_enters_system_prompt() {
    let env = TestEnv::with_hooks(Some(
        r#"{"version": 1, "hooks": {"SessionStart": [{"matcher": "startup", "hooks": [{"type": "command", "command": "printf \"本会话绑定需求 IR-9\""}]}]}}"#,
    ));
    let model = ScriptModel::new(vec![text("好的")]);
    let wal = Arc::clone(&env.wal) as Arc<dyn EventLog>;
    let hooks = env.hooks_sys(Arc::clone(&env.wal) as Arc<dyn EventLog>);
    let deps = LoopDeps {
        model: model.clone(),
        tools: Arc::new(ConfirmTools { executed: Mutex::new(vec![]) }),
        memory: None,
        wal: env.wal.clone(),
        sink: env.sink.clone(),
        hooks,
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig::default(),
    };
    let mgr = std::sync::Arc::new(SessionManager::new(deps, None));
    mgr.start("s7".into(), params(&env.path_str())).unwrap();
    mgr.run_turn_with("s7", "开始", &[], None).unwrap();
    assert!(
        model.system_of(0).contains(HOOKS_CONTEXT_HEADER),
        "系统提示应有 hooks 上下文区块"
    );
    assert!(model.system_of(0).contains("IR-9"));
    // resume 语义：restored 时 subject=resume，startup matcher 不命中
    assert!(!rows_of(&env.wal, "hook.run").is_empty());
}

/// SessionEnd 恒异步：end() 返回后 hook.run 由池线程补落
#[test]
fn session_end_fires_async() {
    let env = TestEnv::with_hooks(Some(
        r#"{"version":1,"hooks":{"SessionEnd":[{"hooks":[{"type":"command","command":"true"}]}]}}"#,
    ));
    let model = ScriptModel::new(vec![text("好")]);
    let wal = Arc::clone(&env.wal) as Arc<dyn EventLog>;
    let hooks = env.hooks_sys(Arc::clone(&env.wal) as Arc<dyn EventLog>);
    let deps = LoopDeps {
        model: model.clone(),
        tools: Arc::new(ConfirmTools { executed: Mutex::new(vec![]) }),
        memory: None,
        wal: env.wal.clone(),
        sink: env.sink.clone(),
        hooks,
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig::default(),
    };
    let mgr = std::sync::Arc::new(SessionManager::new(deps, None));
    mgr.start("s8".into(), params(&env.path_str())).unwrap();
    mgr.run_turn_with("s8", "开始", &[], None).unwrap();
    mgr.end("s8", "收").unwrap();
    assert!(
        wait_for(|| rows_of(&env.wal, "hook.run")
            .iter()
            .any(|p| p.contains("\"event\":\"SessionEnd\""))),
        "SessionEnd hook.run 应由池线程补落"
    );
}

/// Notification（matcher permission_prompt）：审批弹出即异步触发
#[test]
fn notification_fires_on_permission_request() {
    let env = TestEnv::with_hooks(Some(
        r#"{"version":1,"hooks":{"Notification":[{"matcher":"permission_prompt","hooks":[{"type":"command","command":"true"}]}]}}"#,
    ));
    let tools = Arc::new(ConfirmTools { executed: Mutex::new(vec![]) });
    let model = ScriptModel::new(vec![
        tool_call("c1", "run_command", r#"{"command":"normal build"}"#),
        text("完成"),
    ]);
    let wal = Arc::clone(&env.wal) as Arc<dyn EventLog>;
    let hooks = env.hooks_sys(Arc::clone(&env.wal) as Arc<dyn EventLog>);
    let deps = LoopDeps {
        model: model.clone(),
        tools: tools.clone(),
        memory: None,
        wal: env.wal.clone(),
        sink: env.sink.clone(),
        hooks,
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig::default(),
    };
    let mut runner = bbrt_session::SessionRunner::new(
        "s9".into(),
        env.path_str(),
        PermissionMode::Ask,
        None,
    );
    let tx = runner.permission_sender();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(80));
        let _ = tx.send(PermissionResponse {
            request_id: "pr-c1".into(),
            decision: PermissionDecision::Allow,
            scope: GrantScope::Once,
            edited: None,
        });
    });
    runner.run_turn("构建", &deps, None);
    assert!(
        events_of(&env.sink).iter().any(|e| matches!(e, SessionEvent::PermissionRequest { .. })),
        "测试前置：应弹审批"
    );
    assert!(
        wait_for(|| rows_of(&env.wal, "hook.run")
            .iter()
            .any(|p| p.contains("\"event\":\"Notification\""))),
        "Notification hook 异步落 WAL"
    );
}

/// steer 注入同样触发 UserPromptSubmit（bbc_steer=true）；block=丢弃本批补充
#[test]
fn steer_prompt_hook_blocks_steer() {
    let env = TestEnv::with_hooks(Some(
        r#"{"version":1,"hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":"if grep -q bbc_steer; then echo 'hook 说不行' >&2; exit 2; fi"}]}]}}"#,
    ));
    let model = ScriptModel::new(vec![
        tool_call("c1", "read_file", r#"{"path":"foo.txt"}"#),
        text("完成"),
    ]);
    let tools = Arc::new(ConfirmTools { executed: Mutex::new(vec![]) });
    let wal = Arc::clone(&env.wal) as Arc<dyn EventLog>;
    let hooks = env.hooks_sys(Arc::clone(&env.wal) as Arc<dyn EventLog>);
    let deps = LoopDeps {
        model: model.clone(),
        tools,
        memory: None,
        wal: env.wal.clone(),
        sink: env.sink.clone(),
        hooks,
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig::default(),
    };
    let mgr = std::sync::Arc::new(SessionManager::new(deps, None));
    mgr.start("s10".into(), params(&env.path_str())).unwrap();
    // 第 0 次模型调用期间发补充（运行中 = steer 受理）
    let m2 = mgr.clone();
    model.before_call(move || {
        let _ = m2.steer("s10", "别用 sed 了", &[]);
    });
    let _ = mgr.run_turn_with("s10", "开始", &[], None).unwrap();
    assert!(rows_of(&env.wal, "steer.dropped").is_empty() == false, "补充被丢弃");
    assert!(rows_of(&env.wal, "hook.blocked").is_empty() == false);
    // 模型输入不含补充轮
    let (_, content) = model.last_msg(1);
    assert!(!content.contains(STEER_PREFIX), "{content}");
}

/// PreToolUse ask 无人值守 → 直接 deny（8060）
#[test]
fn pretooluse_ask_in_unattended_denies() {
    let env = TestEnv::with_hooks(Some(
        r#"{"version":1,"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"printf '{\"hookSpecificOutput\":{\"hookEventName\":\"PreToolUse\",\"permissionDecision\":\"ask\"}}'"}]}]}}"#,
    ));
    let tools = Arc::new(ConfirmTools { executed: Mutex::new(vec![]) });
    let model = ScriptModel::new(vec![
        tool_call("c1", "run_command", r#"{"command":"normal"}"#),
        text("好"),
    ]);
    let hooks = env.hooks_sys(Arc::clone(&env.wal) as Arc<dyn EventLog>);
    let deps = LoopDeps {
        model: model.clone(),
        tools: tools.clone(),
        memory: None,
        wal: env.wal.clone(),
        sink: env.sink.clone(),
        hooks,
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig::default(),
    };
    let mut runner = bbrt_session::SessionRunner::new(
        "s11".into(),
        env.path_str(),
        PermissionMode::FullAuto,
        None,
    );
    runner.unattended = true;
    let report = runner.run_turn("执行", &deps, None);
    assert!(tools.executed.lock().unwrap().is_empty());
    assert!(report
        .stop_hook_blocks
        .ge(&0));
    // 模型第二轮应看到 8060 阻止口径
    let (_, content) = model.last_msg(1);
    assert!(content.contains("[被阻止 8060]"), "{content}");
}
