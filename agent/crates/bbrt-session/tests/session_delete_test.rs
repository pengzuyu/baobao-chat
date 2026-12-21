//! session.delete 回归（2026-12-21 报修「删除项目下的会话导致整个 app 卡死」）。
//! delete 对已装载会话要先按 end() 口径收口，两者都要拿 manager 的 sessions 表：
//! 旧实现把 `if let Some(entry) = self.sessions.lock()…` 的守卫保活到块尾
//! （edition 2021 的 if-let 临时量生命周期），块内再调 end() 重锁同一把
//! std::sync::Mutex = 同线程自锁——回合主线程永久挂死且永久占表，之后所有
//! session.* 请求都不回执（壳侧逐个 15s 超时），整 app 表现为卡死。
//! 本套件用「工作线程 + 通道超时」把这类挂死变成可读的失败而非 CI 挂起。

use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bbrt_aigw::{ChatClient, ChatRequest, FinishReason, StreamEvent, Usage};
use bbrt_context::BudgetConfig;
use bbrt_sec::gate::PermissionMode;
use bbrt_session::events::{SessionEvent, SessionSink};
use bbrt_session::executor::{CheckOutcome, ToolExecutor, ToolInvocation, ToolOutcome};
use bbrt_session::loop_runner::{LoopDeps, NoopEventLog};
use bbrt_session::manager::{ManagerError, SessionManager, StartParams};
use bbrt_store::Store;

/// 收集 sink（删除路径的事件序断言用）
#[derive(Default)]
struct CollectSink(Mutex<Vec<SessionEvent>>);
impl SessionSink for CollectSink {
    fn emit(&self, evt: SessionEvent) {
        self.0.lock().unwrap().push(evt);
    }
}

/// 纯文本收尾假模型（删除不跑回合，但装配要求一个模型）
struct QuietModel;
impl ChatClient for QuietModel {
    fn chat(
        &self,
        _req: &ChatRequest,
    ) -> Result<
        Box<dyn Iterator<Item = Result<StreamEvent, bbrt_aigw::AigwError>> + Send>,
        bbrt_aigw::AigwError,
    > {
        Ok(Box::new(
            vec![
                Ok(StreamEvent::TextDelta { text: "答".into() }),
                Ok(StreamEvent::Done {
                    finish: FinishReason::Stop,
                    usage: Usage {
                        prompt_tokens: 1,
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

/// 不执行的假工具（删除路径不触工具）
struct NoopTools;
impl ToolExecutor for NoopTools {
    fn check(&self, _mode: PermissionMode, _call: &ToolInvocation) -> CheckOutcome {
        CheckOutcome::Allow {
            source: "test".into(),
        }
    }
    fn execute(&self, _mode: PermissionMode, _call: &ToolInvocation) -> ToolOutcome {
        ToolOutcome::Ok {
            summary: String::new(),
            truncated: false,
            exit_code: Some(0),
            duration_ms: 0,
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
    fn tool_specs(&self) -> Vec<bbrt_aigw::ToolSpec> {
        vec![]
    }
}

/// 带真实 Store 的装配（生产路径：会话行落库 + 删除要清持久层）
fn manager_with_store() -> (tempfile::TempDir, Arc<Mutex<Store>>, Arc<SessionManager>) {
    let dir = tempfile::tempdir().expect("临时目录失败");
    let store = Arc::new(Mutex::new(
        Store::open(&dir.path().join("runtime.db")).expect("打开 Store 失败"),
    ));
    let sink = Arc::new(CollectSink::default());
    let deps = LoopDeps {
        model: Arc::new(QuietModel),
        tools: Arc::new(NoopTools),
        memory: None,
        wal: Arc::new(NoopEventLog),
        sink,
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig::default(),
        hooks: bbrt_session::hooks::HookSys::offline(),
    };
    let mgr = Arc::new(SessionManager::new(deps, Some(store.clone())));
    (dir, store, mgr)
}

fn start(mgr: &SessionManager, id: &str, workspace: &str) {
    mgr.start(
        id.into(),
        StartParams {
            workspace: workspace.into(),
            mode: PermissionMode::Ask,
            model_override: None,
            title: "删除回归".into(),
            restored: None,
            unattended: false,
            scene: Default::default(),
            display_name: None,
        },
    )
    .expect("start 失败");
}

/// 核心回归：删除**已装载且空闲**的会话必须返回，且清掉运行态 + 持久层行。
/// 旧实现（守卫跨 end() 保活）在这里自锁，recv_timeout 触发「卡死」失败。
#[test]
fn delete_loaded_idle_session_returns_without_self_deadlock() {
    let (_dir, store, mgr) = manager_with_store();
    start(&mgr, "s-del", "/ws-del");

    let (tx, rx) = mpsc::channel();
    let worker = mgr.clone();
    std::thread::spawn(move || {
        let _ = tx.send(worker.delete("s-del"));
    });
    let res = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("session.delete 卡死：manager 在 sessions 表守卫内又去锁同一把 Mutex（自锁）");
    res.expect("删除已装载的空闲会话应成功");

    // 运行态摘除：active_count 归零；持久层行已删（get_session 为 None）
    assert_eq!(mgr.active_count(), 0, "删除后 sessions 表应摘除该会话");
    assert!(
        store
            .lock()
            .unwrap()
            .get_session("s-del")
            .unwrap()
            .is_none(),
        "删除后 agent_session 行应已清除"
    );
    // 幂等判据：第二次删除回 NotFound（行已不在）
    assert!(matches!(
        mgr.delete("s-del"),
        Err(ManagerError::NotFound(_s))
    ));
}

/// 未装载的会话（只读持久层，不经过 in-memory sessions 表）同样能删干净——
/// 保证上一条的修法没有把「未装载」路径一起改坏
#[test]
fn delete_unloaded_session_removes_persisted_row() {
    let (_dir, store, mgr) = manager_with_store();
    start(&mgr, "s-out", "/ws-out");
    // 按 end() 口径收口成「已结束、运行态摘除」——等价于宿主重启后未复活的项目会话
    mgr.end("s-out", "").expect("end 失败");
    assert_eq!(mgr.active_count(), 0);
    // end 只改状态不删行——后面的删除才算「已删」（防止把 end 当删来假绿）
    assert!(store
        .lock()
        .unwrap()
        .get_session("s-out")
        .unwrap()
        .is_some());

    let (tx, rx) = mpsc::channel();
    let worker = mgr.clone();
    std::thread::spawn(move || {
        let _ = tx.send(worker.delete("s-out"));
    });
    let res = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("session.delete 卡死（未装载路径）");
    res.expect("删除未装载会话应成功");
    assert!(store
        .lock()
        .unwrap()
        .get_session("s-out")
        .unwrap()
        .is_none());
}

/// 回合进行中（runner 被回合线程借走）删除仍按原口径拒 Busy——不接受
/// 「为了不卡死就放宽成硬删」这种修法；且 Busy 之后回合收口能照常删除
#[test]
fn delete_rejects_busy_session_then_succeeds_after_turn_ends() {
    let (_dir, store, _mgr) = manager_with_store();
    // 阻塞型假模型：进入 chat 后挂住，交回合线程「借走 runner」的真实进行中态
    let gate = BlockingModel::new();
    let deps = LoopDeps {
        model: Arc::new(gate.clone()),
        tools: Arc::new(NoopTools),
        memory: None,
        wal: Arc::new(NoopEventLog),
        sink: Arc::new(CollectSink::default()),
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig::default(),
        hooks: bbrt_session::hooks::HookSys::offline(),
    };
    let mgr = Arc::new(SessionManager::new(deps, Some(store.clone())));
    start(&mgr, "s-busy", "/ws-busy");

    let turn = {
        let m = mgr.clone();
        std::thread::spawn(move || m.run_turn("s-busy", "开工", None))
    };
    gate.wait_entered();

    let (tx, rx) = mpsc::channel();
    let worker = mgr.clone();
    std::thread::spawn(move || {
        let _ = tx.send(worker.delete("s-busy"));
    });
    let res = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("session.delete 卡死（回合进行中路径）");
    assert!(
        matches!(&res, Err(ManagerError::Busy(s)) if s == "s-busy"),
        "回合进行中应拒 Busy，实际: {res:?}"
    );

    gate.release();
    let _ = turn.join().expect("回合线程应正常收口");

    // 回合收口后删除照常走通（Busy 不是死路）
    let (tx, rx) = mpsc::channel();
    let worker = mgr.clone();
    std::thread::spawn(move || {
        let _ = tx.send(worker.delete("s-busy"));
    });
    rx.recv_timeout(Duration::from_secs(5))
        .expect("session.delete 卡死（回合收口后）")
        .expect("回合收口后应能删除");
    assert!(store
        .lock()
        .unwrap()
        .get_session("s-busy")
        .unwrap()
        .is_none());
}

/// 进入 chat 后挂住的假模型（删除的 Busy 分支要用真实「回合进行中」态）。
/// 两对通道都留在 Self 里：`entered` 通知测试「已进 chat」，`gate` 由测试放行——
/// 模型侧被 manager 以 `Arc<dyn ChatClient>` 持有，测试侧另持一份同一实例。
#[derive(Clone)]
struct BlockingModel {
    entered_tx: mpsc::Sender<()>,
    entered_rx: Arc<Mutex<mpsc::Receiver<()>>>,
    gate_tx: Arc<Mutex<mpsc::Sender<()>>>,
    gate_rx: Arc<Mutex<mpsc::Receiver<()>>>,
}

impl BlockingModel {
    fn new() -> Self {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (gate_tx, gate_rx) = mpsc::channel();
        Self {
            entered_tx,
            entered_rx: Arc::new(Mutex::new(entered_rx)),
            gate_tx: Arc::new(Mutex::new(gate_tx)),
            gate_rx: Arc::new(Mutex::new(gate_rx)),
        }
    }

    fn wait_entered(&self) {
        // 先取 entered 通知再放行（chat 里 send 在挂住前）
        let rx = self.entered_rx.lock().unwrap();
        rx.recv_timeout(Duration::from_secs(5))
            .expect("假模型未被调用（回合没进 chat）");
    }

    fn release(&self) {
        let tx = self.gate_tx.lock().unwrap();
        let _ = tx.send(());
    }
}

impl ChatClient for BlockingModel {
    fn chat(
        &self,
        _req: &ChatRequest,
    ) -> Result<
        Box<dyn Iterator<Item = Result<StreamEvent, bbrt_aigw::AigwError>> + Send>,
        bbrt_aigw::AigwError,
    > {
        let _ = self.entered_tx.send(());
        // 等测试放行（回合线程在此挂住 = runner 被借走）
        let rx = self.gate_rx.lock().unwrap();
        let _ = rx.recv();
        Ok(Box::new(
            vec![
                Ok(StreamEvent::TextDelta { text: "答".into() }),
                Ok(StreamEvent::Done {
                    finish: FinishReason::Stop,
                    usage: Usage {
                        prompt_tokens: 1,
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
