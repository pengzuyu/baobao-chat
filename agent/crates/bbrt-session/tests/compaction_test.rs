//! 压缩判定回归（2026-12-02 真机实证）：工具结果曾另有一份影子副本参与预算，与
//! `Round::Tool` 双重计入且不随 compact 下降；影子估算单独越过软上限后，每一步都
//! 触发一次同步摘要调用（sess_d687aad5：39 步 28 步，真实上下文仅 11k–23k，单步
//! 「工具结果→模型输出」中位 2.6s → 25.5s）。本文件锁定三道护栏：
//!
//! 1. 压缩有收效 → 之后只在真的再越线时才压（不是压完每步都压）；
//! 2. 压不动（保留窗口本身越线）→ 连续 `INEFFECTIVE_COMPACTION_LIMIT` 次后停手，
//!    不再每步白付一次摘要调用（参考 hermes-agent anti-thrashing）；
//! 3. 上游回填的真实 prompt tokens 对粗估校准 → 粗估高估的会话不被误压、
//!    粗估低估的会话该压就压（中英文 token 率差异由系数吸收）。
//!
//! 预算算术（窗口 2000）：T_ctx 1800，历史区块 70% = 1260，软上限 75% = 945。
//! 一次工具步 = A(id 1 + name 3 + arguments "{}" 1 = 5) + T(call_id 1 + name 3 +
//! summary)；工具结果 100 token 时每步 +109，500 token 时每步 +509。（A 轮按
//! 回传的原始参数计量；展示摘要 args_digest 不进请求、不计——2026-12-05）

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bbrt_aigw::{
    AigwError, ChatClient, ChatRequest, ErrorKind, FinishReason, StreamEvent, ToolSpec, Usage,
};
use bbrt_context::BudgetConfig;
use bbrt_sec::gate::PermissionMode;
use bbrt_sec::memory::GrantScope;

use bbrt_session::events::{SessionEvent, SessionSink};
use bbrt_session::executor::{CheckOutcome, ToolExecutor, ToolInvocation, ToolOutcome};
use bbrt_session::loop_runner::{EventLog, LoopDeps, SessionRunner, TurnStop};

type Stream = Box<dyn Iterator<Item = Result<StreamEvent, AigwError>> + Send>;
type Scene = Vec<Result<StreamEvent, AigwError>>;

const WINDOW: usize = 2_000;

#[derive(Default)]
struct CollectSink(Mutex<Vec<SessionEvent>>);
impl SessionSink for CollectSink {
    fn emit(&self, evt: SessionEvent) {
        self.0.lock().unwrap().push(evt);
    }
}
fn compaction_starts(sink: &CollectSink) -> usize {
    sink.0
        .lock()
        .unwrap()
        .iter()
        .filter(|e| matches!(e, SessionEvent::Compaction { phase, .. } if phase == "start"))
        .count()
}

#[derive(Default)]
struct CaptureLog(Mutex<Vec<(String, String)>>);
impl EventLog for CaptureLog {
    fn append(&self, _session_id: &str, t: &str, p: &str) {
        self.0.lock().unwrap().push((t.to_string(), p.to_string()));
    }
}

/// 每次执行返回固定体量的工具结果：summary 为 ASCII，est ≈ `summary_tokens` + 4
struct BulkTools {
    summary_tokens: usize,
}
impl ToolExecutor for BulkTools {
    fn check(&self, _mode: PermissionMode, _call: &ToolInvocation) -> CheckOutcome {
        CheckOutcome::Allow {
            source: "matrix".into(),
        }
    }
    fn execute(&self, _mode: PermissionMode, _call: &ToolInvocation) -> ToolOutcome {
        ToolOutcome::Ok {
            summary: "x".repeat(self.summary_tokens * 4),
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

/// 压缩摘要调用的剧本：短摘要
fn summary_step() -> Scene {
    vec![
        Ok(StreamEvent::TextDelta {
            text: "summary".into(),
        }),
        done(FinishReason::Stop, 0),
    ]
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

/// 一次工具调用步的剧本（单个 read_file，args 空）
fn tool_step(id: &str) -> Scene {
    vec![
        Ok(StreamEvent::ToolCallBegin {
            index: 0,
            id: id.into(),
            name: "read_file".into(),
        }),
        Ok(StreamEvent::ToolCallDelta {
            index: 0,
            args_delta: "{}".into(),
        }),
        done(FinishReason::ToolCalls, 0),
    ]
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
fn script(n_tools: usize) -> Vec<Scene> {
    (1..=n_tools)
        .map(|i| tool_step(&format!("c{i}")))
        .chain(std::iter::once(text_step()))
        .collect()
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

/// 按主循环调用序出剧本的假模型。压缩摘要调用走同一客户端（FastSummarizer 持有
/// 同一 `deps.model`），按请求形态识别：`tools` 为空、messages 恰两条、system 含
/// 「压缩」且 user 以「[user]」开头（见 bbrt_context::compaction::render_rounds）。
///
/// `calibration`=Some(k) 时每次主循环响应回填 usage.prompt_tokens = 请求粗估 × k
/// ——模拟「粗估与真实 token 率相差 k 倍」的上游；None 则 usage 为 0（不校准）
struct ScriptModel {
    script: Vec<Scene>,
    calibration: Option<f64>,
    main_calls: AtomicUsize,
    compaction_calls: AtomicUsize,
    /// 每次主循环请求的消息条数：压缩对应一次骤减
    main_msg_lens: Mutex<Vec<usize>>,
    /// Some(e)=摘要调用恒以 e 失败（退化路径用例）
    summary_error: Option<AigwError>,
}
impl ScriptModel {
    fn new(script: Vec<Scene>, calibration: Option<f64>) -> Arc<Self> {
        Self::new_with(script, calibration, None)
    }
    fn new_with(
        script: Vec<Scene>,
        calibration: Option<f64>,
        summary_error: Option<AigwError>,
    ) -> Arc<Self> {
        Arc::new(Self {
            script,
            calibration,
            main_calls: AtomicUsize::new(0),
            compaction_calls: AtomicUsize::new(0),
            main_msg_lens: Mutex::new(Vec::new()),
            summary_error,
        })
    }
    fn compaction_calls(&self) -> usize {
        self.compaction_calls.load(Ordering::SeqCst)
    }
    fn main_calls(&self) -> usize {
        self.main_calls.load(Ordering::SeqCst)
    }
    fn msg_lens(&self) -> Vec<usize> {
        self.main_msg_lens.lock().unwrap().clone()
    }
}
impl ChatClient for ScriptModel {
    fn chat(&self, req: &ChatRequest) -> Result<Stream, AigwError> {
        let is_compaction = req.tools.is_empty()
            && req.messages.len() == 2
            && req.messages[0].content.text().contains("压缩")
            && req.messages[1].content.text().starts_with("[user]");
        if is_compaction {
            self.compaction_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(e) = &self.summary_error {
                return Err(e.clone());
            }
            return Ok(Box::new(summary_step().into_iter()));
        }
        let n = self.main_calls.fetch_add(1, Ordering::SeqCst);
        self.main_msg_lens.lock().unwrap().push(req.messages.len());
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

fn run(
    script: Vec<Scene>,
    calibration: Option<f64>,
    summary_tokens: usize,
) -> (
    bbrt_session::loop_runner::TurnReport,
    Arc<ScriptModel>,
    Arc<CollectSink>,
) {
    let model = ScriptModel::new(script, calibration);
    let sink = Arc::new(CollectSink::default());
    let d = LoopDeps {
        model: model.clone(),
        tools: Arc::new(BulkTools { summary_tokens }),
        memory: None,
        wal: Arc::new(CaptureLog::default()),
        sink: sink.clone(),
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig {
            window_tokens: WINDOW,
        },
    };
    let mut runner = SessionRunner::new("s-c".into(), "/tmp/ws".into(), PermissionMode::Ask, None);
    let report = runner.run_turn("t", &d, None);
    (report, model, sink)
}

/// 回归主体：15 个工具步（每步 +109）+ 收尾。历史在 step 10 开头首次越线
/// （1 + 9×109 = 982 ≥ 945）→ 压缩后回到线下（≈ 345）→ 再走 5 步才重新越线。
/// 旧实现里影子副本只增不减，step 10 之后每一步都压（会压 7 次）；现在恰好 2 次
#[test]
fn 压缩有收效后_只在真的再越线时才压() {
    let (report, model, sink) = run(script(15), None, 100);
    assert_eq!(report.stop, TurnStop::Completed);
    assert_eq!(model.main_calls(), 16, "15 工具步 + 1 收尾");
    assert_eq!(
        model.compaction_calls(),
        2,
        "首次越线压一次、回到线下再走 5 步重新越线压一次；压完每步都压=影子副本回归"
    );
    assert_eq!(
        compaction_starts(&sink),
        2,
        "每次摘要调用对应一次 compaction 事件"
    );
    // 每次压缩 = 主循环请求的历史体量骤减一次；其余步只增不减
    let lens = model.msg_lens();
    let drops: Vec<usize> = lens
        .windows(2)
        .enumerate()
        .filter(|(_, w)| w[1] < w[0])
        .map(|(i, _)| i + 1)
        .collect();
    assert_eq!(
        drops,
        vec![9, 15],
        "压缩发生在 step 10 与 step 16 的请求里（0 基序 9、15）"
    );
    assert!(lens[9] < lens[8], "压缩后请求体量应小于压缩前");
    assert!(
        lens[10] > lens[9] && lens[14] > lens[10],
        "压缩后的 5 步历史连续增长，未再压缩"
    );
}

/// 工具结果 500 token（每步 +509）：保留窗口 6 轮本身 ≈ 1527 ≥ 945，压完仍越线。
/// step 3 开头历史仅 5 轮（无可压轮次，不调模型）；step 4 开头压 #1（调模型，仍越线）
/// → 计数满 → step 5/6 不再尝试
#[test]
fn 压不动时连续两次后停手() {
    let (report, model, sink) = run(script(5), None, 500);
    assert_eq!(report.stop, TurnStop::Completed);
    assert_eq!(model.main_calls(), 6);
    assert_eq!(
        model.compaction_calls(),
        1,
        "只有 step 4 那次真的调了模型；压不动之后不再每步白付摘要调用"
    );
    assert_eq!(
        compaction_starts(&sink),
        2,
        "尝试次数 = INEFFECTIVE_COMPACTION_LIMIT（step 3 无可压轮次 + step 4 调模型），之后跳过"
    );
    // 主循环请求的消息条数：step 3 历史仅 5 轮（无可压轮次，归档段为空、不再插入
    // 空摘要轮）→ 6；step 4 压缩后保留窗口 7 轮仍越线，组装层按预算兜底裁到 5 轮
    // → 6；step 5/6 跳过压缩，组合同样裁到 5 轮 → 6（不再每步付一次摘要调用）
    let lens = model.msg_lens();
    assert_eq!(
        lens,
        vec![2, 4, 6, 6, 6, 6],
        "step 5 起只剩组装层兜底裁剪，不再有压缩"
    );
}

/// 上游真实体量只有粗估一半（如粗估对英文代码偏保守）：step 10 开头粗估 982 ≥ 945，
/// 不校准会压；校准后 491 < 945 → 整回合不压
#[test]
fn 真实usage校准_粗估高估时不误压() {
    let (report, model, sink) = run(script(15), Some(0.5), 100);
    assert_eq!(report.stop, TurnStop::Completed);
    assert_eq!(
        model.compaction_calls(),
        0,
        "真实体量只有粗估一半，远未到软上限，不该压缩"
    );
    assert_eq!(compaction_starts(&sink), 0);
    let lens = model.msg_lens();
    assert!(
        lens.windows(2).all(|w| w[1] >= w[0]),
        "全程无压缩，历史只增不减：{lens:?}"
    );
    // 对照：同一剧本不校准会压（即上面的回归主体）
    let (_, m2, _) = run(script(15), None, 100);
    assert!(m2.compaction_calls() >= 1);
}

/// 上游真实体量是粗估两倍（如粗估对纯中文偏低）：粗估 546 时真实已 1092 ≥ 945，
/// 不校准不压；校准后 step 6 开头就压
#[test]
fn 真实usage校准_粗估低估时该压就压() {
    let (report, model, sink) = run(script(6), Some(2.0), 100);
    assert_eq!(report.stop, TurnStop::Completed);
    assert_eq!(model.main_calls(), 7);
    assert_eq!(
        model.compaction_calls(),
        1,
        "step 6 开头校准后越线压一次；压后 345×2 = 690 < 945 不再压"
    );
    assert_eq!(compaction_starts(&sink), 1);
    let lens = model.msg_lens();
    let drops: Vec<usize> = lens
        .windows(2)
        .enumerate()
        .filter(|(_, w)| w[1] < w[0])
        .map(|(i, _)| i + 1)
        .collect();
    assert_eq!(
        drops,
        vec![5],
        "压缩发生在 step 6（0 基序 5）——比不校准时（step 10）更早"
    );
    // 对照：同剧本不校准时粗估 655 < 945，整回合不压
    let (_, m2, _) = run(script(6), None, 100);
    assert_eq!(m2.compaction_calls(), 0);
}

/// 摘要调用失败（2026-12-06 模型直连：辅助调用失败不中断回合，但要说明原因）：
/// 压缩退化为截断、回合照常走完；完成事件与 WAL 行带退化原因（错误原文），界面
/// 的压缩提示行据此告诉用户「摘要没做成、为什么」。此前原因在 compact() 里被丢弃，
/// 界面只知道「退化了」
#[test]
fn 摘要失败_退化为截断并带原因() {
    let model = ScriptModel::new_with(
        script(15),
        None,
        Some(AigwError::http(ErrorKind::Billing, 402)),
    );
    let sink = Arc::new(CollectSink::default());
    let log = Arc::new(CaptureLog::default());
    let d = LoopDeps {
        model: model.clone(),
        tools: Arc::new(BulkTools {
            summary_tokens: 100,
        }),
        memory: None,
        wal: log.clone(),
        sink: sink.clone(),
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig {
            window_tokens: WINDOW,
        },
    };
    let mut runner = SessionRunner::new(
        "s-degraded".into(),
        "/tmp/ws".into(),
        PermissionMode::Ask,
        None,
    );
    runner.retry_policy =
        bbrt_aigw::RetryPolicy::default().with_backoff_base(std::time::Duration::from_millis(1));
    let report = runner.run_turn("t", &d, None);
    assert_eq!(report.stop, TurnStop::Completed, "摘要失败不中断回合");
    assert_eq!(model.main_calls(), 16, "15 工具步 + 1 收尾照常走完");
    assert_eq!(
        model.compaction_calls(),
        2,
        "确定性错误不重试：每次压缩只调一次"
    );
    let dones: Vec<(bool, Option<String>)> = sink
        .0
        .lock()
        .unwrap()
        .iter()
        .filter_map(|e| match e {
            SessionEvent::Compaction {
                phase,
                degraded,
                degraded_reason,
                ..
            } if phase == "done" => Some((*degraded, degraded_reason.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(dones.len(), 2);
    for (degraded, reason) in &dones {
        assert!(degraded, "摘要失败应标记退化");
        assert_eq!(
            reason.as_deref(),
            Some("额度或余额不足（HTTP 402）"),
            "退化原因=错误原文（类别短语+状态码）"
        );
    }
    let rows: Vec<String> = log
        .0
        .lock()
        .unwrap()
        .iter()
        .filter(|(t, _)| t == "compaction.done")
        .map(|(_, p)| p.clone())
        .collect();
    assert_eq!(rows.len(), 2, "WAL 行数与完成事件一致");
    for row in &rows {
        let v: serde_json::Value = serde_json::from_str(row).unwrap();
        assert_eq!(v["degraded"], true, "{row}");
        // WAL 行内部沿用蛇形键（与同行的 freed_tokens 一致）；驼峰只在线上协议
        assert_eq!(v["degraded_reason"], "额度或余额不足（HTTP 402）", "{row}");
    }
}
