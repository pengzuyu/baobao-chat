//! 压缩重做回归（2026-12-06；跑真实 SessionRunner 主循环，假模型按请求形态出剧本）。
//!
//! 此前两批护栏（2026-12-02 影子缓冲双重计数、校准系数）保留；本批锁的是三段式
//! 算法在主循环里的行为：
//!
//! 1. 清理够用（旧工具结果留头尾后回到线下）→ 不调摘要模型、不发 start；
//! 2. 清理不够 → 结构化摘要：压缩后的请求 = 一条摘要消息 + 原样尾部，不出现
//!    缺少归属的 tool 消息，用户原话逐字在摘要消息里；再次压缩走迭代更新；
//! 3. 摘要器失败 → 确定性交接 + degraded 标记（事件与 WAL 行都带）；
//! 4. 压不动（尾部本身越线 / 没有可压的内容）→ 连续 `INEFFECTIVE_COMPACTION_LIMIT`
//!    次后停手，期间不白付摘要调用；
//! 5. 摘要中途被停止 → 本次压缩作废、历史不动，回合按中断收口，下一回合照常再压；
//! 6. 上游回填的真实 prompt tokens 对粗估校准（两条保留）。
//!
//! 预算算术见各用例注释。一轮工具步 = A(id 1 + name 3 + arguments "{}" 1 [+ 思考])
//! 加 T(call_id 1 + name 3 + summary)。A 轮按回传的原始参数计量；展示摘要
//! args_digest 不进请求、不计（2026-12-05）。

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bbrt_aigw::{
    AigwError, ChatClient, ChatRequest, ErrorKind, FinishReason, StreamEvent, ToolSpec, Usage,
};
use bbrt_context::{BudgetConfig, CompactionMode};
use bbrt_sec::gate::PermissionMode;
use bbrt_sec::memory::GrantScope;

use bbrt_session::events::{SessionEvent, SessionSink};
use bbrt_session::executor::{CheckOutcome, ToolExecutor, ToolInvocation, ToolOutcome};
use bbrt_session::loop_runner::{EventLog, LoopDeps, SessionRunner, TurnStop};

type Stream = Box<dyn Iterator<Item = Result<StreamEvent, AigwError>> + Send>;
type Scene = Vec<Result<StreamEvent, AigwError>>;

const USER_TEXT: &str = "把日志改成 JSON"; // est 7

#[derive(Default)]
struct CollectSink(Mutex<Vec<SessionEvent>>);
impl SessionSink for CollectSink {
    fn emit(&self, evt: SessionEvent) {
        self.0.lock().unwrap().push(evt);
    }
}

#[derive(Default)]
struct CaptureLog(Mutex<Vec<(String, String)>>);
impl EventLog for CaptureLog {
    fn append(&self, _session_id: &str, t: &str, p: &str) {
        self.0.lock().unwrap().push((t.to_string(), p.to_string()));
    }
}

/// 压缩事件摘录（按发出顺序）
#[derive(Debug, Clone, PartialEq)]
struct CompactionEv {
    phase: &'static str,
    mode: Option<CompactionMode>,
    freed_tokens: usize,
    kept_rounds: usize,
    summary: String,
    degraded: bool,
    degraded_reason: Option<String>,
}
fn compaction_events(sink: &CollectSink) -> Vec<CompactionEv> {
    sink.0
        .lock()
        .unwrap()
        .iter()
        .filter_map(|e| match e {
            SessionEvent::Compaction {
                session_id: _,
                phase,
                mode,
                freed_tokens,
                kept_rounds,
                summary,
                degraded,
                degraded_reason,
            } => Some(CompactionEv {
                phase: match phase.as_str() {
                    "start" => "start",
                    "done" => "done",
                    "cancelled" => "cancelled",
                    other => panic!("未知 phase {other}"),
                },
                mode: *mode,
                freed_tokens: *freed_tokens,
                kept_rounds: *kept_rounds,
                summary: summary.clone(),
                degraded: *degraded,
                degraded_reason: degraded_reason.clone(),
            }),
            _ => None,
        })
        .collect()
}

fn wal_rows(wal: &CaptureLog, kind: &str) -> Vec<serde_json::Value> {
    wal.0
        .lock()
        .unwrap()
        .iter()
        .filter(|(t, _)| t == kind)
        .map(|(_, p)| serde_json::from_str(p).unwrap())
        .collect()
}

/// 每次执行返回固定体量的工具结果：summary 为 ASCII，est ≈ `summary_tokens` + 4。
/// `unique`=各次结果内容互不相同（长度相同）——不会被当成重复结果，只走留头留尾
struct BulkTools {
    summary_tokens: usize,
    unique: bool,
}
impl ToolExecutor for BulkTools {
    fn check(&self, _mode: PermissionMode, _call: &ToolInvocation) -> CheckOutcome {
        CheckOutcome::Allow {
            source: "matrix".into(),
        }
    }
    fn execute(&self, _mode: PermissionMode, call: &ToolInvocation) -> ToolOutcome {
        let mut summary = "x".repeat(self.summary_tokens * 4);
        if self.unique {
            let n = call.call_id.len();
            summary.replace_range(0..n, &call.call_id);
        }
        ToolOutcome::Ok {
            summary,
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
            name: "read_file".into(),
            description: "read".into(),
            input_schema: serde_json::json!({"type": "object"}),
        }]
    }
}

fn done(finish: FinishReason, prompt_tokens: usize) -> Result<StreamEvent, AigwError> {
    Ok(StreamEvent::Done {
        finish,
        usage: Usage {
            prompt_tokens,
            completion_tokens: 1,
            cached_tokens: None,
        },
        model: None,
    })
}

/// 一次工具调用步的剧本（单个 read_file，args 空）；`thinking_tokens` > 0 时先出
/// 一段思考（ASCII，est = thinking_tokens）
fn tool_step(id: &str, thinking_tokens: usize) -> Scene {
    let mut scene = Vec::new();
    if thinking_tokens > 0 {
        scene.push(Ok(StreamEvent::ReasoningDelta {
            text: "k".repeat(thinking_tokens * 4),
        }));
    }
    scene.push(Ok(StreamEvent::ToolCallBegin {
        index: 0,
        id: id.into(),
        name: "read_file".into(),
    }));
    scene.push(Ok(StreamEvent::ToolCallDelta {
        index: 0,
        args_delta: "{}".into(),
    }));
    scene.push(done(FinishReason::ToolCalls, 0));
    scene
}

/// 一次纯文本收尾步的剧本。正文 ≥ 40 字符：D42 汇报缺失兜底按「干了活却没一段
/// 成段正文」判定，太短会追加一轮提醒再多跑一步（与压缩无关，避开）
fn text_step() -> Scene {
    vec![
        Ok(StreamEvent::TextDelta {
            text:
                "All requested files were read; the walkthrough is complete and nothing is pending."
                    .into(),
        }),
        done(FinishReason::Stop, 0),
    ]
}

/// `n` 个工具步 + 一个文本收尾步
fn script(n_tools: usize, thinking_tokens: usize) -> Vec<Scene> {
    (1..=n_tools)
        .map(|i| tool_step(&format!("c{i}"), thinking_tokens))
        .chain(std::iter::once(text_step()))
        .collect()
}

/// 摘要调用的正常剧本：短摘要
fn summary_scene() -> Scene {
    vec![
        Ok(StreamEvent::TextDelta {
            text: "summary".into(),
        }),
        done(FinishReason::Stop, 0),
    ]
}

/// 摘要调用的阻塞剧本：进入即登记 `entered`，等到 `release`（或 5s 兜底）才出字
/// ——模拟「摘要模型迟迟不回」时用户点停止
struct BlockingSummary {
    entered: Arc<AtomicBool>,
    release: Arc<AtomicBool>,
    emitted: bool,
}
impl Iterator for BlockingSummary {
    type Item = Result<StreamEvent, AigwError>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.emitted {
            return None;
        }
        self.entered.store(true, Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !self.release.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        self.emitted = true;
        Some(Ok(StreamEvent::TextDelta {
            text: "late summary".into(),
        }))
    }
}

#[derive(Clone)]
enum SummaryBehavior {
    Ok,
    /// 按给定的错误失败：确定性错误不重试，立即失败（退化路径用例）
    Fail(AigwError),
    Block {
        entered: Arc<AtomicBool>,
        release: Arc<AtomicBool>,
    },
}

/// 请求粗估的近似（校准用例给假模型回填 usage 用）：各消息 content 之和 + 工具
/// schema。与会话层的 `assembled.est_tokens + tools_est` 只差几个拼接标记
fn request_est(req: &ChatRequest) -> usize {
    let text: usize = req
        .messages
        .iter()
        .map(|m| bbrt_context::estimate_tokens(m.content.text()))
        .sum();
    let tools = serde_json::to_string(&req.tools)
        .map(|s| bbrt_context::estimate_tokens(&s))
        .unwrap_or(0);
    text + tools
}

/// 摘要请求的识别：`tools` 为空、messages 恰两条、system 是摘要提示词
/// （bbrt_context::summary_prompts）
fn is_summary_request(req: &ChatRequest) -> bool {
    req.tools.is_empty()
        && req.messages.len() == 2
        && req.messages[0]
            .content
            .text()
            .contains("You are the summarization agent")
}

/// 按主循环调用序出剧本的假模型。压缩摘要调用走同一客户端（SessionSummarizer
/// 持有同一个 `Arc<dyn ChatClient>`、跑在辅助线程上），按请求形态识别。
///
/// `calibration`=Some(k) 时每次主循环响应回填 usage.prompt_tokens = 请求粗估 × k
/// ——模拟「粗估与真实 token 率相差 k 倍」的上游；None 则 usage 为 0（不校准）
struct ScriptModel {
    script: Vec<Scene>,
    calibration: Option<f64>,
    summary: SummaryBehavior,
    main_calls: AtomicUsize,
    compaction_calls: AtomicUsize,
    main_requests: Mutex<Vec<ChatRequest>>,
    summary_requests: Mutex<Vec<ChatRequest>>,
}
impl ScriptModel {
    fn new(script: Vec<Scene>, calibration: Option<f64>, summary: SummaryBehavior) -> Arc<Self> {
        Arc::new(Self {
            script,
            calibration,
            summary,
            main_calls: AtomicUsize::new(0),
            compaction_calls: AtomicUsize::new(0),
            main_requests: Mutex::new(Vec::new()),
            summary_requests: Mutex::new(Vec::new()),
        })
    }
    fn main_calls(&self) -> usize {
        self.main_calls.load(Ordering::SeqCst)
    }
    fn compaction_calls(&self) -> usize {
        self.compaction_calls.load(Ordering::SeqCst)
    }
    fn main_requests(&self) -> Vec<ChatRequest> {
        self.main_requests.lock().unwrap().clone()
    }
    fn summary_requests(&self) -> Vec<ChatRequest> {
        self.summary_requests.lock().unwrap().clone()
    }
}
impl ChatClient for ScriptModel {
    fn chat(&self, req: &ChatRequest) -> Result<Stream, AigwError> {
        if is_summary_request(req) {
            self.compaction_calls.fetch_add(1, Ordering::SeqCst);
            self.summary_requests.lock().unwrap().push(req.clone());
            return match &self.summary {
                SummaryBehavior::Ok => Ok(Box::new(summary_scene().into_iter())),
                SummaryBehavior::Fail(e) => Err(e.clone()),
                SummaryBehavior::Block { entered, release } => Ok(Box::new(BlockingSummary {
                    entered: Arc::clone(entered),
                    release: Arc::clone(release),
                    emitted: false,
                })),
            };
        }
        let n = self.main_calls.fetch_add(1, Ordering::SeqCst);
        self.main_requests.lock().unwrap().push(req.clone());
        let mut scene = self.script[n.min(self.script.len() - 1)].clone();
        if let Some(k) = self.calibration {
            let prompt_tokens = (request_est(req) as f64 * k) as usize;
            if let Some(Ok(StreamEvent::Done { usage, .. })) = scene.last_mut() {
                usage.prompt_tokens = prompt_tokens;
            }
        }
        Ok(Box::new(scene.into_iter()))
    }
}

struct Harness {
    model: Arc<ScriptModel>,
    sink: Arc<CollectSink>,
    wal: Arc<CaptureLog>,
    deps: LoopDeps,
}

#[allow(clippy::too_many_arguments)]
fn harness(
    script: Vec<Scene>,
    calibration: Option<f64>,
    summary: SummaryBehavior,
    summary_tokens: usize,
    unique: bool,
    window: usize,
) -> Harness {
    let model = ScriptModel::new(script, calibration, summary);
    let sink = Arc::new(CollectSink::default());
    let wal = Arc::new(CaptureLog::default());
    let deps = LoopDeps {
        model: model.clone(),
        tools: Arc::new(BulkTools {
            summary_tokens,
            unique,
        }),
        memory: None,
        wal: wal.clone(),
        sink: sink.clone(),
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        hooks: bbrt_session::hooks::HookSys::offline(),
        budget: BudgetConfig {
            window_tokens: window,
        },
    };
    Harness {
        model,
        sink,
        wal,
        deps,
    }
}

fn runner() -> SessionRunner {
    SessionRunner::new(
        "s-compaction".into(),
        "/tmp/ws".into(),
        PermissionMode::Ask,
        None,
    )
}

/// 请求的消息序列必须合法：每条 tool 消息紧跟在声明它的 assistant 调用之后、按声明
/// 顺序回填；assistant/user 消息之前不能还有没回填的工具调用
fn assert_valid_sequence(req: &ChatRequest, label: &str) {
    let mut open: Vec<String> = Vec::new();
    for (i, m) in req.messages.iter().enumerate() {
        match m.role.as_str() {
            "system" => assert_eq!(i, 0, "{label}: system 只能在首位"),
            "assistant" => {
                assert!(
                    open.is_empty(),
                    "{label}: 第 {i} 条 assistant 前还有未回填的工具调用 {open:?}"
                );
                open = m.tool_calls.iter().map(|t| t.id.clone()).collect();
            }
            "user" => assert!(
                open.is_empty(),
                "{label}: 第 {i} 条 user 前还有未回填的工具调用 {open:?}"
            ),
            "tool" => {
                let id = m.tool_call_id.clone().unwrap_or_default();
                assert_eq!(
                    open.first().map(String::as_str),
                    Some(id.as_str()),
                    "{label}: 第 {i} 条 tool({id}) 没有归属的 assistant 调用或顺序错位（未回填 {open:?}）"
                );
                open.remove(0);
            }
            other => panic!("{label}: 未知角色 {other}"),
        }
    }
}

/// 窗口 15k：软上限 = 窗口 × 70% = 10,500（量整个请求），尾部预算 2,100，够用线
/// 8,400。固定部分（系统提示词按区块预算截到约 675 + 工具 schema）约 700。工具结果
/// 6,000 字符（est 1,500）且各不相同 → 每步 1,509。
///
/// step 8 开头首次越线（历史 7 + 7×1,509 = 10,570，加固定部分约 11,260）：尾部保底
/// 8 轮 = 4 步（6,036），旧区 3 条结果各从 6,000 字符截到约 430（est 110）→ 整个
/// 请求约 7,080 ≤ 8,400 → **只清理，不调模型**
#[test]
fn 清理够用时回到线下_不调摘要模型() {
    let h = harness(
        script(10, 0),
        None,
        SummaryBehavior::Ok,
        1_500,
        true,
        15_000,
    );
    let report = runner().run_turn(USER_TEXT, &h.deps, None);
    assert_eq!(report.stop, TurnStop::Completed);
    assert_eq!(h.model.main_calls(), 11, "10 工具步 + 1 收尾");
    assert_eq!(
        h.model.compaction_calls(),
        0,
        "清理够用：摘要模型一次都不该被调"
    );
    let evs = compaction_events(&h.sink);
    // step 8 与 step 11（收尾步）开头各清理一次（step 10 开头约 10,100 还在线下）
    assert_eq!(evs.len(), 2, "{evs:?}");
    for ev in &evs {
        assert_eq!(ev.phase, "done", "清理不调模型，不发 start：{ev:?}");
        assert_eq!(ev.mode, Some(CompactionMode::Prune));
        assert!(!ev.degraded);
        assert_eq!(ev.summary, "");
        assert_eq!(ev.kept_rounds, 8);
        assert!(ev.freed_tokens >= 3_000, "{ev:?}");
    }
    // WAL 行：方式/清理条数/尾部轮数；清理不落摘要正文
    let rows = wal_rows(&h.wal, "compaction.done");
    assert_eq!(rows.len(), 2, "{rows:?}");
    for row in &rows {
        assert_eq!(row["mode"], "prune");
        assert_eq!(row["summary"], "");
        assert_eq!(row["kept_rounds"], 8);
        assert_eq!(row["pruned_results"], 3);
        assert_eq!(row["degraded"], false);
        assert!(row["elapsed_ms"].as_u64().unwrap() < 1_000, "清理是毫秒级");
    }
    // 主循环请求：轮数不减（只改旧结果内容），体量在压缩步骤骤减
    let reqs = h.model.main_requests();
    assert_eq!(reqs.len(), 11);
    for (i, r) in reqs.iter().enumerate() {
        // 只清理不删轮：第 n 步的请求恒为 system + 用户 + 2(n-1) 轮
        assert_eq!(r.messages.len(), 2 * (i + 1), "第 {i} 次请求");
        assert_valid_sequence(r, &format!("第 {i} 次请求"));
    }
    let est = |i: usize| request_est(&reqs[i]) as i64;
    // 相邻两次请求的固定部分（系统提示/项目行/工具 schema）相同。step 7 → step 8
    // 之间历史新增一步（+1,509）、旧区 3 条结果各从 1,500 截到约 110：净降约 2,670
    let drop = est(6) - est(7);
    assert!(
        (2_400..=2_900).contains(&drop),
        "step 8 开头清理省下约 2,670：{} vs {}",
        est(6),
        est(7)
    );
    assert!(est(8) > est(7) && est(9) > est(8), "其后逐步增长");
    assert!(
        (2_400..=2_900).contains(&(est(9) - est(10))),
        "step 11 开头再清理一次：{} vs {}",
        est(9),
        est(10)
    );
}

/// 窗口 2k：T_ctx 1,800，软上限 = 窗口 × 70% = 1,400（量整个请求，固定部分约
/// 105），摘要预算上限 100。每步带 120 token 思考（est 125 的 assistant + 104 的
/// 结果 ≈ 230）——思考不可清理，清理必然不够。
///
/// step 7 开头首次越线（历史 7 + 6×230 ≈ 1,390，加固定部分约 1,490）：旧区 =
/// [用户, 2 个工具步] → 走摘要；step 8、9 开头再越线 → 上一份摘要 + 新内容迭代
/// 更新。极小窗口下尾部保底 8 轮（约 920）连同摘要轮与固定部分已占软上限九成，
/// 压完只留一步余量，所以每步都压——真实窗口（128k 起）尾部约占两成，两次压缩
/// 之间有二三十步
#[test]
fn 清理不够走摘要_请求为摘要消息加原样尾部_迭代更新不套娃() {
    let h = harness(script(8, 120), None, SummaryBehavior::Ok, 100, false, 2_000);
    let report = runner().run_turn(USER_TEXT, &h.deps, None);
    assert_eq!(report.stop, TurnStop::Completed);
    assert_eq!(h.model.main_calls(), 9);
    assert_eq!(h.model.compaction_calls(), 3, "step 7、8、9 各一次摘要调用");

    let evs = compaction_events(&h.sink);
    assert_eq!(
        evs.iter().map(|e| e.phase).collect::<Vec<_>>(),
        vec!["start", "done", "start", "done", "start", "done"],
        "{evs:?}"
    );
    for (i, e) in evs.iter().filter(|e| e.phase == "done").enumerate() {
        assert_eq!(e.mode, Some(CompactionMode::Summarize));
        assert_eq!(e.summary, "summary");
        assert_eq!(e.kept_rounds, 8, "尾部 = 4 个工具步");
        assert!(!e.degraded);
        // 首次压缩的旧区只有用户消息 + 2 个工具步（约 345 token），摘要消息自身的
        // 说明与结束标记（hermes 口径，约 250 token）就占去一大半；其后每次是把新
        // 并入的一步换成对上一份摘要的更新，释放量回到一步的体量
        assert!(
            if i == 0 {
                e.freed_tokens > 50
            } else {
                e.freed_tokens > 100
            },
            "{e:?}"
        );
    }
    for e in evs.iter().filter(|e| e.phase == "start") {
        assert_eq!(e.mode, Some(CompactionMode::Summarize));
        assert!(e.summary.is_empty() && e.freed_tokens == 0);
    }

    // 摘要请求：会话当前模型、关思考、无工具；提示词来自 summary_prompts
    let sums = h.model.summary_requests();
    assert_eq!(sums.len(), 3);
    for s in &sums {
        assert_eq!(s.model, bbrt_session::DEFAULT_MODEL_REF, "跟随会话当前模型");
        assert!(s.tools.is_empty());
        assert_eq!(
            s.thinking,
            bbrt_aigw::ThinkingIntent::Off,
            "摘要是整理而非推理：显式关思考"
        );
        assert!(s.messages[0]
            .content
            .text()
            .contains("## Goal and Constraints"));
        assert!(s.messages[0]
            .content
            .text()
            .contains("Target about 100 tokens (hard cap 130)"));
        assert!(
            !s.messages[1].content.text().contains("kkkk"),
            "思考不进摘要器"
        );
        assert!(
            s.messages[1]
                .content
                .text()
                .contains("[tool_call] read_file ({})"),
            "工具动作进摘要器"
        );
    }
    assert!(
        sums[0].messages[1]
            .content
            .text()
            .starts_with("TURNS TO SUMMARIZE:\n[user] 把日志改成 JSON"),
        "{}",
        sums[0].messages[1].content.text()
    );
    for again in &sums[1..] {
        let text = again.messages[1].content.text();
        assert!(
            text.starts_with("PREVIOUS SUMMARY (from the previous compaction):\nsummary"),
            "{text}"
        );
        assert!(text.contains("NEW TURNS SINCE THEN:"));
        assert!(!text.contains("[user]"), "上一份摘要不混进待压文本");
    }

    // 压缩后的请求 = 一条摘要消息 + 原样尾部
    let reqs = h.model.main_requests();
    for (i, r) in reqs.iter().enumerate() {
        assert_valid_sequence(r, &format!("第 {i} 次请求"));
    }
    assert_eq!(
        reqs[5].messages.len(),
        12,
        "压缩前：system + 用户 + 5 个工具步"
    );
    assert_eq!(reqs[5].messages[1].content.text(), USER_TEXT);
    assert_eq!(
        reqs[6].messages.len(),
        10,
        "压缩后：system + 摘要 + 4 个工具步"
    );
    let first = reqs[6].messages[1].content.text();
    assert!(
        first.starts_with(bbrt_context::COMPACTION_PREFIX),
        "{first}"
    );
    assert!(first.contains("do not redo it"), "说明段：已完成的不要重做");
    assert!(
        first.contains("use session_search"),
        "说明段：原文可在本地事件日志查"
    );
    // 顺序：摘要正文 → 结束标记 → 用户原话逐字（只回应摘要之后的用户消息）
    assert!(
        first.ends_with(&format!(
            "\nsummary\n\n{}\n\n{USER_TEXT}",
            bbrt_context::COMPACTION_END
        )),
        "摘要正文之后是结束标记，再之后逐字接用户最新消息：{first}"
    );
    assert_eq!(reqs[6].messages[2].role, "assistant");
    assert_eq!(
        reqs[6].messages[2].tool_calls[0].id, "c3",
        "尾部从第 3 步的 assistant 起"
    );
    for (n, step) in [(7, "c4"), (8, "c5")] {
        let r = &reqs[n];
        assert_eq!(r.messages.len(), 10, "再次压缩：摘要被新的替换，不越积越多");
        assert!(r.messages[1]
            .content
            .text()
            .starts_with(bbrt_context::COMPACTION_PREFIX));
        assert_eq!(
            r.messages[2].tool_calls[0].id, step,
            "尾部每次前移一个工具步"
        );
    }

    // WAL 行带压缩态：恢复点
    let rows = wal_rows(&h.wal, "compaction.done");
    assert_eq!(rows.len(), 3);
    for row in &rows {
        assert_eq!(row["mode"], "summarize");
        assert_eq!(row["summary"], "summary");
        assert_eq!(row["anchor"], USER_TEXT);
        assert_eq!(row["kept_rounds"], 8);
        assert_eq!(row["degraded"], false);
    }
}

/// 摘要器失败（确定性错误，不重试）→ 确定性交接：用户原话逐字带出，degraded 标记
/// 进事件与 WAL 行（此前桥接层丢了它，界面直播时永远显示不出）。退化原因=错误
/// 原文，同样随事件与 WAL 行上行（2026-12-06 模型直连：辅助调用失败不中断回合，
/// 但界面的压缩提示行要说明「摘要没做成、为什么」；此前原因在 compact() 里被丢弃）
#[test]
fn 摘要器失败走确定性交接_带降级标记与原因() {
    let h = harness(
        script(8, 120),
        None,
        SummaryBehavior::Fail(AigwError::http(ErrorKind::Billing, 402)),
        100,
        false,
        2_000,
    );
    let report = runner().run_turn(USER_TEXT, &h.deps, None);
    assert_eq!(report.stop, TurnStop::Completed, "摘要失败不终结回合");
    assert!(h.model.compaction_calls() >= 1);
    let evs = compaction_events(&h.sink);
    let done: Vec<_> = evs.iter().filter(|e| e.phase == "done").collect();
    assert!(!done.is_empty());
    // 每次摘要调用都成对：start 之后必有 done（失败不是静默的）
    assert_eq!(
        evs.iter().filter(|e| e.phase == "start").count(),
        done.len()
    );
    for e in &done {
        assert!(e.degraded, "{e:?}");
        assert_eq!(e.mode, Some(CompactionMode::Summarize));
        assert!(
            e.summary.starts_with("(Deterministic fallback handoff"),
            "{e:?}"
        );
        assert_eq!(
            e.degraded_reason.as_deref(),
            Some("额度或余额不足（HTTP 402）"),
            "退化原因=错误原文（类别短语+状态码）"
        );
    }
    let rows = wal_rows(&h.wal, "compaction.done");
    assert_eq!(rows.len(), done.len());
    for row in &rows {
        assert_eq!(row["degraded"], true);
        // WAL 行内部沿用蛇形键（与同行的 freed_tokens 一致）；驼峰只在线上协议
        assert_eq!(
            row["degraded_reason"], "额度或余额不足（HTTP 402）",
            "{row}"
        );
        assert!(row["summary"]
            .as_str()
            .unwrap()
            .starts_with("(Deterministic fallback handoff"));
    }
    // 交接文档进了下一步请求：用户原话逐字、工具动作一行摘要
    let reqs = h.model.main_requests();
    for (i, r) in reqs.iter().enumerate() {
        assert_valid_sequence(r, &format!("第 {i} 次请求"));
    }
    let first = reqs[6].messages[1].content.text();
    assert!(first.starts_with(bbrt_context::COMPACTION_PREFIX));
    assert!(first.contains("## User messages"));
    assert!(first.contains(&format!("1. {USER_TEXT}")), "{first}");
    assert!(first.contains("[tool_call] read_file"));
    assert!(
        first.ends_with(&format!(
            "{}\n\n把日志改成 JSON",
            bbrt_context::COMPACTION_END
        )),
        "确定性交接同样把用户原话接在结束标记之后：{first}"
    );
}

/// 每步 859 token（思考 750）：step 3 开头越线时历史只有 5 轮——尾部保底 8 轮即全部
/// 历史，没有可压的内容（不调模型）；连续 2 次后停手。组装层按调用组装填兜底
#[test]
fn 没有可压内容时连续两次后停手_组装兜底不拆调用组() {
    let h = harness(script(5, 750), None, SummaryBehavior::Ok, 100, false, 2_000);
    let report = runner().run_turn(USER_TEXT, &h.deps, None);
    assert_eq!(report.stop, TurnStop::Completed);
    assert_eq!(h.model.main_calls(), 6);
    assert_eq!(
        h.model.compaction_calls(),
        0,
        "没有可压的内容：不白付摘要调用"
    );
    assert!(
        compaction_events(&h.sink).is_empty(),
        "无可压不发任何压缩事件"
    );
    assert!(wal_rows(&h.wal, "compaction.done").is_empty());
    // 主循环请求：step 3 起组装层兜底——最新调用组 [assistant, tool] 整组保留，
    // 不会以没有归属的 tool 消息开头
    let reqs = h.model.main_requests();
    assert_eq!(
        reqs.iter().map(|r| r.messages.len()).collect::<Vec<_>>(),
        vec![2, 4, 3, 3, 3, 3]
    );
    for (i, r) in reqs.iter().enumerate() {
        assert_valid_sequence(r, &format!("第 {i} 次请求"));
    }
}

/// 上游真实体量只有粗估一半（如粗估对英文代码偏保守）：step 8 开头整个请求粗估
/// 约 1,500 ≥ 1,400，不校准会压；校准后约 750 < 1,400 → 整回合不压。每步带 90 token
/// 思考（每步约 199）：思考清理不动，不校准时的那次压缩必然走到摘要
#[test]
fn 真实usage校准_粗估高估时不误压() {
    let h = harness(
        script(9, 90),
        Some(0.5),
        SummaryBehavior::Ok,
        100,
        false,
        2_000,
    );
    let report = runner().run_turn(USER_TEXT, &h.deps, None);
    assert_eq!(report.stop, TurnStop::Completed);
    assert_eq!(
        h.model.compaction_calls(),
        0,
        "真实体量只有粗估一半，远未到软上限，不该压缩"
    );
    assert!(compaction_events(&h.sink).is_empty());
    assert!(wal_rows(&h.wal, "compaction.done").is_empty());
    let lens: Vec<usize> = h
        .model
        .main_requests()
        .iter()
        .map(|r| r.messages.len())
        .collect();
    assert!(
        lens.windows(2).all(|w| w[1] >= w[0]),
        "全程无压缩，历史只增不减：{lens:?}"
    );
    // 对照：同一剧本不校准会压（且压到了摘要）
    let h2 = harness(script(9, 90), None, SummaryBehavior::Ok, 100, false, 2_000);
    runner().run_turn(USER_TEXT, &h2.deps, None);
    assert!(h2.model.compaction_calls() >= 1);
}

/// 上游真实体量是粗估两倍（如粗估对纯中文偏低）：step 7 开头整个请求粗估约 770，
/// 不校准 770 < 1,400 不压；校准后 1,540 ≥ 1,400 → 压
#[test]
fn 真实usage校准_粗估低估时该压就压() {
    let h = harness(
        script(8, 0),
        Some(2.0),
        SummaryBehavior::Ok,
        100,
        false,
        2_000,
    );
    let report = runner().run_turn(USER_TEXT, &h.deps, None);
    assert_eq!(report.stop, TurnStop::Completed);
    assert_eq!(h.model.main_calls(), 9);
    assert_eq!(
        h.model.compaction_calls(),
        2,
        "step 7、8 开头各压一次；压完仍越线（尾部本身超线）→ 连续两次后停手"
    );
    let evs = compaction_events(&h.sink);
    assert_eq!(
        evs.iter().map(|e| e.phase).collect::<Vec<_>>(),
        vec!["start", "done", "start", "done"]
    );
    // 压缩发生在 step 7（0 基序 6）。旧区换成一条摘要轮后消息条数减少，直接看首条
    let reqs = h.model.main_requests();
    assert_eq!(
        reqs[5].messages[1].content.text(),
        USER_TEXT,
        "step 6 还没压"
    );
    assert!(reqs[6].messages[1]
        .content
        .text()
        .starts_with(bbrt_context::COMPACTION_PREFIX));
    assert_eq!(
        reqs[6].messages[1].content.text(),
        bbrt_context::compaction_message("summary", USER_TEXT),
        "用户原话被压掉：逐字附在摘要消息里"
    );
    // 对照：同剧本不校准时整个请求粗估最高约 900 < 1,400，整回合不压
    let h2 = harness(script(8, 0), None, SummaryBehavior::Ok, 100, false, 2_000);
    runner().run_turn(USER_TEXT, &h2.deps, None);
    assert_eq!(h2.model.compaction_calls(), 0);
}

/// 摘要中途点停止：摘要调用在辅助线程上阻塞，回合线程一看到停止信号就放弃本次
/// 压缩——发 cancelled（不发 done）、不落 WAL 行、历史不动、回合按中断收口；
/// 下一回合历史仍在，照常再压
#[test]
fn 摘要中途停止_立即收口_历史不动() {
    let entered = Arc::new(AtomicBool::new(false));
    let release = Arc::new(AtomicBool::new(false));
    let h = harness(
        script(8, 120),
        None,
        SummaryBehavior::Block {
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
        },
        100,
        false,
        2_000,
    );
    let mut runner = runner();
    let interrupt_flag = Arc::clone(&runner.interrupted);
    let watcher = std::thread::spawn(move || {
        // 等摘要调用真正进入（step 7 开头），再置停止信号
        let deadline = Instant::now() + Duration::from_secs(10);
        while !entered.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(entered.load(Ordering::SeqCst), "摘要调用没有发生");
        interrupt_flag.store(true, Ordering::SeqCst);
    });
    let started = Instant::now();
    let report = runner.run_turn(USER_TEXT, &h.deps, None);
    let elapsed = started.elapsed();
    release.store(true, Ordering::SeqCst);
    watcher.join().unwrap();
    assert!(report.interrupted, "回合按中断收口：{report:?}");
    assert!(
        elapsed < Duration::from_secs(3),
        "停止不用等摘要自己结束：{elapsed:?}"
    );
    assert_eq!(h.model.main_calls(), 6, "step 7 的请求没有发出");
    assert_eq!(h.model.compaction_calls(), 1);
    let evs = compaction_events(&h.sink);
    assert_eq!(
        evs.iter().map(|e| e.phase).collect::<Vec<_>>(),
        vec!["start", "cancelled"],
        "{evs:?}"
    );
    assert!(
        wal_rows(&h.wal, "compaction.done").is_empty(),
        "作废的压缩不落盘"
    );

    // 下一回合：历史原样仍在（越线状态没变），摘要器这次正常 → 压缩成功
    let report2 = runner.run_turn("继续", &h.deps, None);
    assert_eq!(report2.stop, TurnStop::Completed);
    assert!(h.model.compaction_calls() >= 2);
    let evs = compaction_events(&h.sink);
    assert_eq!(evs[2].phase, "start");
    assert_eq!(
        (evs[3].phase, evs[3].summary.as_str()),
        ("done", "late summary")
    );
    assert!(
        !wal_rows(&h.wal, "compaction.done").is_empty(),
        "成功的压缩才落盘"
    );
    let reqs = h.model.main_requests();
    for (i, r) in reqs.iter().enumerate() {
        assert_valid_sequence(r, &format!("第 {i} 次请求"));
    }
    let after = &reqs[6];
    assert!(after.messages[1]
        .content
        .text()
        .starts_with(bbrt_context::COMPACTION_PREFIX));
    // 尾部里已有最新一条用户消息（「继续」）：摘要消息以结束标记收尾，不再附锚点
    assert!(after.messages[1]
        .content
        .text()
        .ends_with(bbrt_context::COMPACTION_END));
    assert_eq!(
        after.messages.last().unwrap().content.text(),
        "继续",
        "新消息在尾部原样保留"
    );
}
