//! 真实会话 × 真实模型回放探针（2026-12-07；`#[ignore]`，不进常规测试）。
//!
//! 用途：拿本机真实会话的历史，把窗口调小逼出压缩，用真实模型走一遍「压缩 →
//! 下一步」，回答桩测试回答不了的两个问题：摘要写得好不好；压缩后模型会不会偏离
//! 用户最新的诉求。
//!
//! 做法：每个探测点跑两遍同一个真实步进循环（[`super::SessionRunner::run_steps`]）。
//! - 「不压缩」：预算窗口放到极大，模型带着完整历史走下一步，作为基准；
//! - 「压缩后」：会话窗口 = 探测窗口，第一步先走真实压缩（清理，或真实摘要调用），
//!   再带着压缩后的上下文走下一步。
//!
//! 两遍都只放行一次主循环调用：模型的下一步被记录后，工具不执行（假执行器只记
//! 不跑，保证不碰真实项目文件），第二次模型调用在本地拒绝、回合收口。系统提示词、
//! 工具清单、请求组装、摘要提示词全部是运行时真实代码；只有模型通道换成直连
//! OpenAI 形态端点的 curl 客户端。工具清单取运行时真实内置清单（导出自
//! `bbrt_tools::PipelineExecutor::tool_specs()`），仅去掉 `ask_user`（它会等用户作答）。
//!
//! 环境变量（必要项缺任一即直接跳过）：
//! - `BBC_PROBE_DB`      `runtime.db` 副本的路径（务必用副本）
//! - `BBC_PROBE_URL`     OpenAI 形态的 chat/completions 完整地址
//! - `BBC_PROBE_MODEL`   模型名
//! - `BBC_PROBE_KEY` / `BBC_PROBE_KEY_FILE`  密钥（二选一，优先文件）
//! - `BBC_PROBE_TOOLS`   工具清单 JSON（`ToolSpec` 数组）
//!
//! 可选：
//! - `BBC_PROBE_OUT`         输出目录（缺省 `/tmp/bbc-probe/out-<时间戳>`）
//! - `BBC_PROBE_WINDOW`      探测窗口 token（缺省 32000）
//! - `BBC_PROBE_SESSION`     只跑 id 以它开头的会话
//! - `BBC_PROBE_SESSIONS`    最多跑几个会话（缺省 3，按体量降序）
//! - `BBC_PROBE_POINTS`      每会话最多几个探测点（缺省 2；体量每多一个软上限取一点）
//! - `BBC_PROBE_MIN_ROUNDS`  会话最少轮数（缺省 30）
//! - `BBC_PROBE_THINKING`    low | medium | high（缺省 medium，与运行时缺省一致）
//! - `BBC_PROBE_NO_BASELINE` 置 1 跳过「不压缩」基准
//! - `BBC_PROBE_TRIGGER_PERCENT` 触发线实验：把触发线放到「窗口 × 该比例」（如 80）。
//!   探测点与压缩都按这条线走真实的压缩函数（[`bbrt_context::compact_to`]：线换了，
//!   超限判定、摘要输入上限仍按真实窗口），生产代码不动；步进循环的窗口取一个够大的
//!   值，不让组装阶段的截断混进来
//! - `BBC_PROBE_K` / `BBC_PROBE_OVERHEAD`  真实体量的预测式：真实输入 token ≈
//!   K × 历史粗估 + OVERHEAD（缺省 1.0 / 0）。触发线实验里探测点与压缩都按它折算，
//!   线的含义是「真实 token 达到窗口 × 比例」。系数按会话实测：历史越大，比值越接近
//!   内容本身的 token 率，固定开销（系统提示词、工具清单）的占比越小
//!
//! 另有一个不调模型的报告 [`摘要输入截断报告_不调模型`]：按真实步进顺序重放、走真实的
//! 压缩函数（摘要器换成记录器），统计每次摘要式压缩里送去做摘要的材料超出总量上限时
//! 压到了第几档、压完多大、用户消息是否一条不少。环境变量：`BBC_PROBE_DB`、
//! `BBC_PROBE_CAP_REPORT`（输出 jsonl 路径）必要；`BBC_PROBE_WINDOW`（缺省 32000）、
//! `BBC_PROBE_K`（校准系数，缺省 1.0）、`BBC_PROBE_MIN_ROUNDS`、`BBC_PROBE_SESSION`、`BBC_PROBE_CAP_DUMP`（把压细前后的摘要输入落盘到该目录）可选。
//!
//! 运行：`cargo test -p bbrt-session --lib replay_probe -- --ignored --nocapture`
//! 密钥只经 0600 权限的临时头文件交给 curl，用后即删，不进日志与输出。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use bbrt_aigw::{
    AigwError, ChatClient, ChatRequest, ErrorKind, FinishReason, Stream, StreamEvent, ToolSpec,
    Usage,
};
use bbrt_context::{
    assemble, block_budgets, compact_to, estimate_tokens, find_tail_cut, fit_summary_input,
    render_for_summary, soft_limit, summary_input_cap, AssembleParts, BudgetConfig, CompactionMode,
    CompactionOutcome, Round, Summarizer, SummaryInput, HARNESS_NOTE_PREFIX, TAIL_SHARE_PERCENT,
};
use bbrt_protocol::ThinkingLevel;
use bbrt_sec::gate::PermissionMode;
use bbrt_sec::memory::GrantScope;
use serde_json::json;

use super::{EventLog, LoopDeps, Scene, SessionRunner, TurnReport};
use crate::events::NullSink;
use crate::executor::{CheckOutcome, ToolExecutor, ToolInvocation, ToolOutcome};
use crate::recovery::recover;
use bbrt_store::Store;

/// 摘要正文的固定栏目（与 [`bbrt_context::summary_prompts`] 同序）
const SUMMARY_HEADINGS: [&str; 8] = [
    "## Goal and Constraints",
    "## Completed Actions",
    "## In Progress",
    "## Pending",
    "## Blocked",
    "## Key Decisions and Resolved Questions",
    "## Relevant Files",
    "## Critical Context",
];

struct Config {
    db: PathBuf,
    url: String,
    key: Option<String>,
    model: String,
    tools_json: PathBuf,
    out: PathBuf,
    window: usize,
    session: Option<String>,
    sessions: usize,
    points: usize,
    min_rounds: usize,
    thinking: ThinkingLevel,
    no_baseline: bool,
    /// 真实体量预测式的系数与固定开销（只在触发线实验里生效）
    k: f64,
    overhead: f64,
}

fn env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(|v| v.trim().to_string())
}

impl Config {
    fn from_env() -> Option<Self> {
        let db = env("BBC_PROBE_DB")?;
        let url = env("BBC_PROBE_URL")?;
        let model = env("BBC_PROBE_MODEL")?;
        let tools_json = env("BBC_PROBE_TOOLS")?;
        let key = match env("BBC_PROBE_KEY_FILE") {
            Some(p) => std::fs::read_to_string(p)
                .ok()
                .map(|s| s.trim().to_string()),
            None => env("BBC_PROBE_KEY"),
        };
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        Some(Self {
            db: PathBuf::from(db),
            url,
            key,
            model,
            tools_json: PathBuf::from(tools_json),
            out: PathBuf::from(
                env("BBC_PROBE_OUT").unwrap_or_else(|| format!("/tmp/bbc-probe/out-{stamp}")),
            ),
            window: env("BBC_PROBE_WINDOW")
                .and_then(|v| v.parse().ok())
                .unwrap_or(32_000),
            session: env("BBC_PROBE_SESSION"),
            sessions: env("BBC_PROBE_SESSIONS")
                .and_then(|v| v.parse().ok())
                .unwrap_or(3),
            points: env("BBC_PROBE_POINTS")
                .and_then(|v| v.parse().ok())
                .unwrap_or(2),
            min_rounds: env("BBC_PROBE_MIN_ROUNDS")
                .and_then(|v| v.parse().ok())
                .unwrap_or(30),
            thinking: match env("BBC_PROBE_THINKING").as_deref() {
                Some("low") => ThinkingLevel::Low,
                Some("high") => ThinkingLevel::High,
                _ => ThinkingLevel::Medium,
            },
            no_baseline: env("BBC_PROBE_NO_BASELINE").is_some(),
            k: env("BBC_PROBE_K")
                .and_then(|v| v.parse().ok())
                .filter(|k: &f64| *k > 0.0)
                .unwrap_or(1.0),
            overhead: env("BBC_PROBE_OVERHEAD")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0.0),
        })
    }
}

fn clip(s: &str, n: usize) -> String {
    let mut it = s.chars();
    let head: String = it.by_ref().take(n).collect();
    if it.next().is_some() {
        format!("{head}…[已截，共 {} 字符]", s.chars().count())
    } else {
        head
    }
}

// ── 模型通道 ─────────────────────────────────────────────────────────────────

/// 直连 OpenAI 形态端点：非流式请求，把整包响应合成为运行时消费的事件流。
/// 任何失败都报 `Protocol`（非瞬时）——探针不做重试，调用次数可控
struct CurlModel {
    url: String,
    key: Option<String>,
}

/// 运行时的请求是公司网关契约（工具清单平铺 name/description/input_schema、历史里的
/// 工具调用平铺 id/name/arguments）；直连 OpenAI 形态端点要转成它的写法
fn openai_body(req: &ChatRequest) -> serde_json::Value {
    let messages: Vec<serde_json::Value> = req
        .messages
        .iter()
        .map(|m| {
            let mut v = json!({ "role": m.role, "content": m.content });
            if !m.tool_calls.is_empty() {
                v["tool_calls"] = json!(m
                    .tool_calls
                    .iter()
                    .map(|c| json!({
                        "id": c.id,
                        "type": "function",
                        "function": { "name": c.name, "arguments": c.arguments },
                    }))
                    .collect::<Vec<_>>());
            }
            if let Some(id) = &m.tool_call_id {
                v["tool_call_id"] = json!(id);
            }
            if let Some(r) = &m.reasoning_content {
                v["reasoning_content"] = json!(r);
            }
            v
        })
        .collect();
    let mut body = json!({ "model": req.model, "stream": false, "messages": messages });
    if !req.tools.is_empty() {
        body["tools"] = json!(req
            .tools
            .iter()
            .map(|t| json!({
                "type": "function",
                "function": {
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.input_schema,
                },
            }))
            .collect::<Vec<_>>());
    }
    // 思考参数按供应商画像翻译（与运行时同一张表）：探针直连的是智谱形态的上游。
    // 模型直连（2026-12-06）后会话层只说意图，翻成哪家的参数由画像负责
    for (k, v) in bbrt_aigw::profile::by_id("zhipu")
        .expect("画像表里有智谱")
        .thinking_params(&req.model, req.thinking)
    {
        body[k] = v;
    }
    body
}

impl CurlModel {
    fn call(&self, req: &ChatRequest) -> Result<Vec<StreamEvent>, AigwError> {
        let body = openai_body(req);
        let dir = std::env::temp_dir().join(format!("bbc-probe-{}", std::process::id()));
        std::fs::create_dir_all(&dir)
            .map_err(|e| AigwError::local(ErrorKind::Protocol, format!("探针临时目录：{e}")))?;
        let body_path = dir.join("body.json");
        std::fs::write(&body_path, body.to_string())
            .map_err(|e| AigwError::local(ErrorKind::Protocol, format!("探针请求体：{e}")))?;
        let mut cmd = Command::new("curl");
        cmd.arg("-sS")
            .arg("--max-time")
            .arg("900")
            .arg("-w")
            .arg("\n%{http_code}")
            .arg("-H")
            .arg("Content-Type: application/json")
            .arg("--data-binary")
            .arg(format!("@{}", body_path.display()))
            .arg(&self.url)
            .stdin(std::process::Stdio::null());
        // 密钥经 0600 的头文件交给 curl：不进命令行（ps 可见）、不进日志
        let hdr = dir.join("auth.hdr");
        if let Some(key) = &self.key {
            std::fs::write(&hdr, format!("Authorization: Bearer {key}\n"))
                .map_err(|e| AigwError::local(ErrorKind::Protocol, format!("探针头文件：{e}")))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&hdr, std::fs::Permissions::from_mode(0o600));
            }
            cmd.arg("-H").arg(format!("@{}", hdr.display()));
        }
        let out = cmd
            .output()
            .map_err(|e| AigwError::local(ErrorKind::Protocol, format!("curl：{e}")))?;
        let _ = std::fs::remove_file(&hdr);
        let _ = std::fs::remove_file(&body_path);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let (text, status) = stdout.trim_end().rsplit_once('\n').ok_or_else(|| {
            AigwError::local(
                ErrorKind::Protocol,
                format!("curl 无输出：{}", clip(&stdout, 200)),
            )
        })?;
        let status: u16 = status.trim().parse().map_err(|_| {
            AigwError::local(
                ErrorKind::Protocol,
                format!("curl 状态行不是数字：{status}"),
            )
        })?;
        if !(200..=299).contains(&status) {
            return Err(AigwError::local(
                ErrorKind::Protocol,
                format!("HTTP {status}：{}", clip(text.trim(), 800)),
            ));
        }
        let v: serde_json::Value = serde_json::from_str(text.trim()).map_err(|e| {
            AigwError::local(
                ErrorKind::Protocol,
                format!("响应不是 JSON：{e}；{}", clip(text.trim(), 400)),
            )
        })?;
        let choice = &v["choices"][0];
        let msg = &choice["message"];
        let mut events = Vec::new();
        if let Some(r) = msg["reasoning_content"].as_str() {
            if !r.is_empty() {
                events.push(StreamEvent::ReasoningDelta {
                    text: r.to_string(),
                });
            }
        }
        let content = match &msg["content"] {
            serde_json::Value::String(s) => s.clone(),
            serde_json::Value::Array(parts) => parts
                .iter()
                .filter_map(|p| p["text"].as_str())
                .collect::<Vec<_>>()
                .join(""),
            _ => String::new(),
        };
        if !content.is_empty() {
            events.push(StreamEvent::TextDelta { text: content });
        }
        if let Some(calls) = msg["tool_calls"].as_array() {
            for (i, c) in calls.iter().enumerate() {
                events.push(StreamEvent::ToolCallBegin {
                    index: i,
                    id: c["id"].as_str().unwrap_or("").to_string(),
                    name: c["function"]["name"].as_str().unwrap_or("").to_string(),
                });
                let args = c["function"]["arguments"].as_str().unwrap_or("");
                events.push(StreamEvent::ToolCallDelta {
                    index: i,
                    args_delta: if args.trim().is_empty() {
                        "{}".into()
                    } else {
                        args.to_string()
                    },
                });
            }
        }
        let finish = match choice["finish_reason"].as_str().unwrap_or("stop") {
            "tool_calls" | "function_call" => FinishReason::ToolCalls,
            "length" => FinishReason::Length,
            _ => FinishReason::Stop,
        };
        let u = &v["usage"];
        events.push(StreamEvent::Done {
            finish,
            usage: Usage {
                prompt_tokens: u["prompt_tokens"].as_u64().unwrap_or(0) as usize,
                completion_tokens: u["completion_tokens"].as_u64().unwrap_or(0) as usize,
                cached_tokens: u["prompt_tokens_details"]["cached_tokens"]
                    .as_u64()
                    .map(|x| x as usize),
            },
            model: v["model"].as_str().map(str::to_string),
        });
        Ok(events)
    }
}

/// 一次模型调用的记录（请求留可读渲染，响应留全文）
#[derive(Clone)]
struct CallLog {
    is_summary: bool,
    request: String,
    request_chars: usize,
    n_messages: usize,
    text: String,
    reasoning: String,
    tool_calls: Vec<(String, String)>,
    usage: Usage,
    model: Option<String>,
    ms: u128,
    error: Option<String>,
}

/// 包一层的模型客户端：主循环只放行一次调用、摘要只放行一次；其余在本地拒绝
/// （非瞬时错误），保证每个探测点的调用次数与花费可控
struct ProbeModel {
    inner: CurlModel,
    main_calls: AtomicUsize,
    summary_calls: AtomicUsize,
    log: Mutex<Vec<CallLog>>,
}

fn is_summary_request(req: &ChatRequest) -> bool {
    req.tools.is_empty()
        && req
            .messages
            .first()
            .is_some_and(|m| m.content.text().contains("You are the summarization agent"))
}

impl ChatClient for ProbeModel {
    fn chat(&self, req: &ChatRequest) -> Result<Stream, AigwError> {
        let is_summary = is_summary_request(req);
        let allowed = if is_summary {
            self.summary_calls.fetch_add(1, Ordering::SeqCst) == 0
        } else {
            self.main_calls.fetch_add(1, Ordering::SeqCst) == 0
        };
        let request_chars: usize = req
            .messages
            .iter()
            .map(|m| m.content.text().chars().count())
            .sum();
        let request = if is_summary {
            String::new()
        } else {
            render_request(req)
        };
        let started = Instant::now();
        let result = if allowed {
            self.inner.call(req)
        } else {
            Err(AigwError::local(
                ErrorKind::Protocol,
                "探针：本探测点只放行一次主循环调用".to_string(),
            ))
        };
        let mut entry = CallLog {
            is_summary,
            request,
            request_chars,
            n_messages: req.messages.len(),
            text: String::new(),
            reasoning: String::new(),
            tool_calls: Vec::new(),
            usage: Usage::default(),
            model: None,
            ms: started.elapsed().as_millis(),
            error: None,
        };
        match result {
            Ok(events) => {
                // 记录一份折叠后的副本供落盘；原事件照常交给运行时
                let mut slots: BTreeMap<usize, (String, String)> = BTreeMap::new();
                for ev in &events {
                    match ev {
                        StreamEvent::TextDelta { text } => entry.text.push_str(text),
                        StreamEvent::ReasoningDelta { text } => entry.reasoning.push_str(text),
                        StreamEvent::ToolCallBegin { index, name, .. } => {
                            slots
                                .entry(*index)
                                .or_insert_with(|| (name.clone(), String::new()));
                        }
                        StreamEvent::ToolCallDelta { index, args_delta } => {
                            slots.entry(*index).or_default().1.push_str(args_delta);
                        }
                        StreamEvent::Done { usage, model, .. } => {
                            entry.usage = *usage;
                            entry.model = model.clone();
                        }
                        _ => {}
                    }
                }
                entry.tool_calls = slots.into_values().collect();
                self.log.lock().unwrap().push(entry);
                Ok(Box::new(events.into_iter().map(Ok)))
            }
            Err(e) => {
                entry.error = Some(e.to_string());
                self.log.lock().unwrap().push(entry);
                Err(e)
            }
        }
    }
}

// ── 工具与日志假件 ───────────────────────────────────────────────────────────

/// 真实工具清单 + 只记录不执行
struct ProbeTools {
    specs: Vec<ToolSpec>,
    attempted: Mutex<Vec<(String, String)>>,
}

impl ToolExecutor for ProbeTools {
    fn check(&self, _mode: PermissionMode, _call: &ToolInvocation) -> CheckOutcome {
        CheckOutcome::Allow {
            source: "replay-probe".into(),
        }
    }
    fn execute(&self, _mode: PermissionMode, call: &ToolInvocation) -> ToolOutcome {
        self.attempted
            .lock()
            .unwrap()
            .push((call.name.clone(), call.args_json.clone()));
        ToolOutcome::Ok {
            summary: "[replay probe] 工具在探针里不执行".into(),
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
        // ask_user 会等用户作答，探针里没有人作答
        self.specs
            .iter()
            .filter(|s| s.name != "ask_user")
            .cloned()
            .collect()
    }
}

#[derive(Default)]
struct ProbeLog(Mutex<Vec<(String, String)>>);

impl EventLog for ProbeLog {
    fn append(&self, _session_id: &str, t: &str, p: &str) {
        self.0.lock().unwrap().push((t.to_string(), p.to_string()));
    }
}

// ── 探测 ─────────────────────────────────────────────────────────────────────

fn est(h: &[Round]) -> usize {
    h.iter().map(Round::est_tokens).sum()
}

/// 探测点：体量每多过一个软上限取一点；该点之后紧跟的必须是助手轮（真实会话在
/// 这里确实走了下一步，才有对照），且历史以用户消息或工具结果结尾（运行时在这
/// 两种结尾处判定压缩）
fn checkpoints(points: usize, rounds: &[Round], soft: usize) -> Vec<usize> {
    let mut out = Vec::new();
    let mut k = 1usize;
    let mut total = 0usize;
    for (i, r) in rounds.iter().enumerate() {
        total += r.est_tokens();
        let Some(next) = rounds.get(i + 1) else {
            break;
        };
        if !matches!(next, Round::Assistant { .. }) {
            continue;
        }
        if !matches!(r, Round::User { .. } | Round::Tool { .. }) {
            continue;
        }
        if total >= soft * k {
            out.push(i + 1);
            k += 1;
            if k > points {
                break;
            }
        }
    }
    out
}

struct RunOutput {
    wal: Arc<ProbeLog>,
    model: Arc<ProbeModel>,
    report: TurnReport,
    /// 触发线实验里按实验的线手动压出来的产物（生产路径下为 None，产物在 WAL 行里）
    manual: Option<CompactionOutcome>,
    /// 走完这一步之后的历史
    history_after: Vec<Round>,
    /// 步进循环实际使用的会话窗口
    run_window: Option<usize>,
}

/// 触发线实验（`BBC_PROBE_TRIGGER_PERCENT`，如 80、47.25）：探测点与压缩都按「窗口 ×
/// 该比例」的线走，线只量历史；压缩函数走 [`compact_to`]——线换了，窗口相关的其余
/// 预算（超限判定、摘要输入上限）仍按真实窗口，生产代码不动。
/// None = 按生产公式（2026-12-08 起量整个请求，线在窗口的 70%）。给 47.25 就是
/// 2026-12-08 之前的旧线（历史 ≥ 历史区块预算的 75%），用来与现行线对比
fn trigger_percent() -> Option<f64> {
    env("BBC_PROBE_TRIGGER_PERCENT")
        .and_then(|v| v.parse().ok())
        .filter(|p| *p > 0.0 && *p <= 95.0)
}

/// 生产公式的软上限（窗口 × 70%）
fn soft_of(window: usize) -> usize {
    soft_limit(&BudgetConfig {
        window_tokens: window,
    })
}

/// 请求里历史之外部分的粗估，口径同会话层（loop_runner ⓪ 段）：各文本区块按自身
/// 预算截断后的估算 + 工具 schema。探针没有记忆引擎，记忆索引记空
fn request_overhead(
    budget: &BudgetConfig,
    session_id: &str,
    workspace: &str,
    specs: &[ToolSpec],
) -> usize {
    let mut runner = SessionRunner::new(
        session_id.to_string(),
        workspace.to_string(),
        PermissionMode::FullAuto,
        None,
    );
    if !workspace.is_empty() {
        runner.scene = Scene::Project;
    }
    let skills = crate::SkillIndex::scan_roots(&[]).render_catalog();
    let system_prompt = format!(
        "{}{}",
        super::system_prompt_base(),
        runner.scene.system_note()
    );
    assemble(
        budget,
        AssembleParts {
            system: &system_prompt,
            skills: &skills,
            project: &runner.project_line(),
            memory_index: "",
            history: &[],
            calibration: 1.0,
        },
    )
    .est_tokens
        + serde_json::to_string(specs)
            .map(|s| estimate_tokens(&s))
            .unwrap_or(0)
}

/// 触发线实验的线：真实窗口、软上限（窗口 × 比例）与真实体量预测式
/// （真实 ≈ k × 历史粗估 + overhead）
#[derive(Clone, Copy)]
struct Line {
    window: usize,
    soft: usize,
    k: f64,
    overhead: f64,
}

/// 走一步的输入：历史前缀、各处窗口、触发线实验的线
#[derive(Clone, Copy)]
struct Step<'a> {
    session_id: &'a str,
    workspace: &'a str,
    history: &'a [Round],
    /// 依赖里的缺省预算窗口（基准跑时放到极大 = 不压缩）
    deps_window: usize,
    /// 宿主通报的会话窗口（压缩跑时 = 探测窗口）
    runner_window: Option<usize>,
    line: Option<Line>,
}

/// 用真实的步进循环走一步。给了触发线实验的线时，先按它走真实的压缩函数，再让
/// 步进循环走一步
fn run_once(cfg: &Config, specs: &[ToolSpec], step: &Step) -> RunOutput {
    let Step {
        session_id,
        workspace,
        history,
        deps_window,
        runner_window,
        line,
    } = *step;
    let model = Arc::new(ProbeModel {
        inner: CurlModel {
            url: cfg.url.clone(),
            key: cfg.key.clone(),
        },
        main_calls: AtomicUsize::new(0),
        summary_calls: AtomicUsize::new(0),
        log: Mutex::new(Vec::new()),
    });
    let tools = Arc::new(ProbeTools {
        specs: specs.to_vec(),
        attempted: Mutex::new(Vec::new()),
    });
    let wal = Arc::new(ProbeLog::default());
    let deps = LoopDeps {
        model: model.clone(),
        tools,
        memory: None,
        wal: wal.clone(),
        sink: Arc::new(NullSink),
        skills: Arc::new(Mutex::new(crate::SkillIndex::scan_roots(&[]))),
        hooks: crate::hooks::HookSys::offline(),
        budget: BudgetConfig {
            window_tokens: deps_window,
        },
    };
    let mut runner = SessionRunner::new(
        session_id.to_string(),
        workspace.to_string(),
        PermissionMode::FullAuto,
        Some(cfg.model.clone()),
    );
    // 生产路径（manager.start）按「有工作区=项目会话」注入场景
    if !workspace.is_empty() {
        runner.scene = Scene::Project;
    }
    runner.history = history.to_vec();
    let mut manual = None;
    let mut runner_window = runner_window;
    if let Some(Line {
        window,
        soft,
        k,
        overhead,
    }) = line
    {
        // 先按实验的线走真实的压缩函数（只量历史；窗口相关的其余预算按真实窗口）。
        // 步进循环自己的判定按生产公式算，窗口取一个够大的值：既不让它二次触发，也
        // 让历史区块与 system 区块的预算装得下——实验要看的是「压缩后的下一步」，不能
        // 让组装阶段的截断混进来
        // 「真实 = k × 粗估 + overhead 越过线」等价于「粗估 × k 越过（线 − overhead）」
        let target_soft = ((soft as f64 - overhead).max(soft as f64 * 0.05)) as usize;
        let summarizer = super::SessionSummarizer {
            client: deps.model.clone(),
            model: cfg.model.clone(),
            cancel: Arc::new(AtomicBool::new(false)),
            on_start: &|| {},
        };
        manual = compact_to(
            &BudgetConfig {
                window_tokens: window,
            },
            target_soft,
            &runner.history,
            0,
            &summarizer,
            k,
            None,
        )
        .ok()
        .flatten();
        if let Some(out) = &manual {
            runner.history = out.history.clone();
        }
        let after = est(&runner.history);
        let system_est = estimate_tokens(&format!(
            "{}{}",
            super::system_prompt_base(),
            Scene::Project.system_note()
        ));
        // 步进循环按生产公式判定（量整个请求、线在窗口的 70%）：窗口取一个够大的值，
        // 既不让它二次触发，也让历史区块（窗口的 56.7%）与 system 区块（4.5%）装得下
        let overhead = request_overhead(
            &BudgetConfig {
                window_tokens: 1_000_000_000,
            },
            session_id,
            workspace,
            specs,
        );
        let run = (((after + overhead) as f64 / 0.65) as usize)
            .max((system_est as f64 / 0.04) as usize)
            + 1;
        runner_window = Some(run);
    }
    *runner.context_window.write().unwrap() = runner_window;
    let mut report = TurnReport::default();
    runner.run_steps(&deps, &mut report, Instant::now(), Some(cfg.thinking));
    RunOutput {
        wal,
        model,
        report,
        manual,
        history_after: runner.history.clone(),
        run_window: runner_window,
    }
}

/// 请求消息的可读渲染（落盘供人工核对；单条超长截断）
fn render_request(req: &ChatRequest) -> String {
    let mut s = String::new();
    for (i, m) in req.messages.iter().enumerate() {
        s.push_str(&format!("### [{}] {}\n", i, m.role));
        s.push_str(&clip(m.content.text(), 6_000));
        s.push('\n');
        for c in &m.tool_calls {
            s.push_str(&format!("→ 调用 {}({})\n", c.name, clip(&c.arguments, 800)));
        }
        if let Some(id) = &m.tool_call_id {
            s.push_str(&format!("(对应调用 {id})\n"));
        }
    }
    s
}

fn render_response(c: &CallLog) -> String {
    let calls = c
        .tool_calls
        .iter()
        .map(|(n, a)| format!("- {n}({})", clip(a, 600)))
        .collect::<Vec<_>>()
        .join("\n");
    let error = c
        .error
        .as_deref()
        .map(|e| format!("\n失败：{e}\n"))
        .unwrap_or_default();
    format!(
        "用量：输入 {} / 输出 {} tokens，{}ms，模型 {:?}{error}\n## 思考（截断）\n{}\n\n## 正文\n{}\n\n## 工具调用\n{calls}\n",
        c.usage.prompt_tokens,
        c.usage.completion_tokens,
        c.ms,
        c.model,
        clip(&c.reasoning, 3_000),
        c.text
    )
}

fn write(path: &Path, content: &str) {
    let _ = std::fs::write(path, content);
}

fn describe(c: &CallLog) -> String {
    let names: Vec<&str> = c.tool_calls.iter().map(|(n, _)| n.as_str()).collect();
    if let Some(e) = &c.error {
        return format!("失败「{}」", clip(e, 160));
    }
    if names.is_empty() {
        format!(
            "纯文本 {} 字「{}」",
            c.text.chars().count(),
            clip(c.text.trim(), 80)
        )
    } else {
        format!(
            "工具调用 [{}] + 文本 {} 字",
            names.join(", "),
            c.text.chars().count()
        )
    }
}

#[test]
#[ignore = "需要真实模型与 runtime.db 副本；环境变量见文件头"]
fn 真实会话回放_压缩后的下一步() {
    let Some(cfg) = Config::from_env() else {
        eprintln!("[probe] 未配置 BBC_PROBE_* 环境变量，跳过");
        return;
    };
    run(&cfg).expect("探针失败");
}

fn run(cfg: &Config) -> Result<(), String> {
    let specs: Vec<ToolSpec> = serde_json::from_str(
        &std::fs::read_to_string(&cfg.tools_json).map_err(|e| format!("读工具清单：{e}"))?,
    )
    .map_err(|e| format!("工具清单不是 ToolSpec 数组：{e}"))?;
    std::fs::create_dir_all(&cfg.out).map_err(|e| format!("建输出目录：{e}"))?;
    let store = Store::open(&cfg.db).map_err(|e| format!("打开库副本：{e}"))?;
    // 触发线：实验模式按「窗口 × 比例」只量历史，否则按生产公式（量整个请求）
    let pct = trigger_percent();
    let soft = pct.map_or_else(
        || soft_of(cfg.window),
        |p| (cfg.window as f64 * p / 100.0) as usize,
    );
    let budget = BudgetConfig {
        window_tokens: cfg.window,
    };

    // 选会话：轮数达标且体量至少够触发一次，按体量降序
    let mut picked: Vec<(String, String, Vec<Round>, usize, usize)> = Vec::new();
    for s in store.list_sessions(None, 5000).map_err(|e| e.to_string())? {
        if cfg.session.as_deref().is_some_and(|p| !s.id.starts_with(p)) {
            continue;
        }
        let rep = recover(&store, &s.id);
        if !rep.found || rep.broken > 0 || rep.history.len() < cfg.min_rounds {
            continue;
        }
        let workspace = s
            .workspace_id
            .as_deref()
            .and_then(|w| store.get_workspace(w).ok().flatten())
            .map(|w| w.path)
            .unwrap_or_default();
        // 粗估口径的线：生产公式下线里含固定部分（按会话的工作区现算，探针的校准
        // 系数恒为 1）；实验线按真实体量定——预测「真实 = k × 粗估 + overhead」，
        // 越过线即触发，换回粗估口径就是 (线 − overhead) ÷ k
        let (overhead, soft_est) = if pct.is_some() {
            (0, ((soft as f64 - cfg.overhead) / cfg.k).max(0.0) as usize)
        } else {
            let overhead = request_overhead(&budget, &s.id, &workspace, &specs);
            (overhead, soft.saturating_sub(overhead))
        };
        let tokens = est(&rep.history);
        if tokens < soft_est {
            continue;
        }
        picked.push((s.id.clone(), workspace, rep.history, tokens, overhead));
    }
    picked.sort_by_key(|p| std::cmp::Reverse(p.3));
    picked.truncate(cfg.sessions);
    eprintln!(
        "[probe] 探测窗口 {}（触发线 {soft}，{}）；会话 {} 个；输出 {}",
        cfg.window,
        pct.map(|p| {
            format!(
                "实验：窗口 × {p}%，只量历史；预测式 真实 = {} × 粗估 + {}",
                cfg.k, cfg.overhead
            )
        })
        .unwrap_or_else(|| "生产公式，量整个请求".to_string()),
        picked.len(),
        cfg.out.display()
    );

    for (id, workspace, rounds, tokens, overhead) in &picked {
        let tag: String = id.chars().take(17).collect();
        let soft_est = if pct.is_some() {
            ((soft as f64 - cfg.overhead) / cfg.k).max(0.0) as usize
        } else {
            soft.saturating_sub(*overhead)
        };
        for point in checkpoints(cfg.points, rounds, soft_est) {
            let prefix = &rounds[..point];
            let dir = cfg.out.join(format!("{tag}-p{point:04}"));
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let before = est(prefix);

            // 真实会话在这一步之后做了什么（对照）
            let mut real_next = String::new();
            for r in &rounds[point..] {
                match r {
                    Round::Assistant {
                        content,
                        tool_calls,
                        ..
                    } => {
                        if !real_next.is_empty() {
                            break;
                        }
                        real_next.push_str(&format!("助手正文：{}\n", clip(content.trim(), 1_500)));
                        for c in tool_calls {
                            let args = if c.arguments.is_empty() {
                                &c.args_digest
                            } else {
                                &c.arguments
                            };
                            real_next.push_str(&format!(
                                "→ 调用 {}({})\n",
                                c.name,
                                clip(args, 900)
                            ));
                        }
                    }
                    Round::Tool { name, summary, .. } => {
                        real_next
                            .push_str(&format!("[tool:{name}] {}\n", clip(summary.trim(), 400)));
                    }
                    _ => break,
                }
            }
            write(&dir.join("05_real_next.txt"), &real_next);

            let mut line = format!("[{tag}] 第 {point} 轮处，体量 {before}：");

            // A. 基准：不压缩
            let mut baseline: Option<CallLog> = None;
            if !cfg.no_baseline {
                let out = run_once(
                    cfg,
                    &specs,
                    &Step {
                        session_id: id,
                        workspace,
                        history: prefix,
                        deps_window: 1_000_000_000,
                        runner_window: None,
                        line: None,
                    },
                );
                baseline = out
                    .model
                    .log
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|c| !c.is_summary)
                    .cloned();
                match &baseline {
                    Some(c) => {
                        write(&dir.join("02_baseline_request.txt"), &c.request);
                        write(&dir.join("03_baseline_response.txt"), &render_response(c));
                        line.push_str(&format!(
                            "｜基准 输入 {} 输出 {}：{}",
                            c.usage.prompt_tokens,
                            c.usage.completion_tokens,
                            describe(c)
                        ));
                    }
                    None => line.push_str("｜基准 无记录"),
                }
            }

            // B. 压缩后
            let out = run_once(
                cfg,
                &specs,
                &Step {
                    session_id: id,
                    workspace,
                    history: prefix,
                    deps_window: 128_000,
                    runner_window: Some(cfg.window),
                    line: pct.map(|p| Line {
                        window: cfg.window,
                        soft: (cfg.window as f64 * p / 100.0) as usize,
                        k: cfg.k,
                        overhead: cfg.overhead,
                    }),
                },
            );
            let rows: Vec<serde_json::Value> = out
                .wal
                .0
                .lock()
                .unwrap()
                .iter()
                .filter(|(t, _)| t == "compaction.done")
                .filter_map(|(_, p)| serde_json::from_str(p).ok())
                .collect();
            // 只看第一次压缩：压完仍越线时第二步还会再压一次（那次的摘要调用被
            // 探针拒绝、走机械兜底），不是本探测点要评估的对象
            let comp: Option<serde_json::Value> = match &out.manual {
                // 触发线实验：产物是手动压出来的，按 WAL 行的同一形态整理
                Some(o) => {
                    let (body, anchor) = out
                        .history_after
                        .iter()
                        .find_map(|r| match r {
                            Round::Compaction { body, anchor } => {
                                Some((body.clone(), anchor.clone()))
                            }
                            _ => None,
                        })
                        .unwrap_or_default();
                    Some(json!({
                        "mode": o.mode, "freed_tokens": o.freed_tokens, "degraded": o.degraded,
                        "kept_rounds": o.kept_rounds, "summarized_rounds": o.summarized_rounds,
                        "pruned_results": o.pruned_results, "elapsed_ms": 0,
                        "summary": body, "anchor": anchor,
                    }))
                }
                None => rows.first().cloned(),
            };
            let (summary_call, compacted) = {
                let logs = out.model.log.lock().unwrap();
                (
                    logs.iter().find(|c| c.is_summary).cloned(),
                    logs.iter().find(|c| !c.is_summary).cloned(),
                )
            };
            if let Some(c) = &compacted {
                write(&dir.join("04_compacted_request.txt"), &c.request);
                write(&dir.join("04_compacted_response.txt"), &render_response(c));
            }
            // 摘要正文取模型那次调用的返回；没有（清理方式 / 调用失败）再取落盘行
            let model_summary = summary_call
                .as_ref()
                .filter(|s| s.error.is_none() && !s.text.trim().is_empty())
                .map(|s| s.text.trim().to_string());
            let summary = model_summary.clone().unwrap_or_else(|| {
                comp.as_ref()
                    .and_then(|c| c["summary"].as_str())
                    .unwrap_or("")
                    .to_string()
            });
            let anchor = comp
                .as_ref()
                .and_then(|c| c["anchor"].as_str())
                .unwrap_or("")
                .to_string();
            write(&dir.join("01_summary.md"), &summary);
            write(&dir.join("01b_anchor.txt"), &anchor);
            let Some(c) = &comp else {
                line.push_str("｜未发生压缩");
                println!("{line}");
                continue;
            };
            let headings: Vec<&str> = SUMMARY_HEADINGS
                .iter()
                .filter(|h| summary.contains(*h))
                .copied()
                .collect();
            let (prompt, completion, ms, sum_err) = summary_call
                .as_ref()
                .map(|s| {
                    (
                        s.usage.prompt_tokens,
                        s.usage.completion_tokens,
                        s.ms,
                        s.error.clone(),
                    )
                })
                .unwrap_or((0, 0, 0, None));
            let main_text = compacted.as_ref().map(|m| m.text.as_str()).unwrap_or("");
            let main_tools: BTreeSet<&String> = compacted
                .iter()
                .flat_map(|m| m.tool_calls.iter().map(|(n, _)| n))
                .collect();
            let meta = json!({
                "session": id,
                "point": point,
                "total_rounds": rounds.len(),
                "session_tokens": tokens,
                "window": cfg.window,
                "soft_limit": soft,
                "trigger": {
                    "kind": if pct.is_some() { "experiment" } else { "production" },
                    "percent_of_window": pct.map(|p| json!(p)).unwrap_or_else(|| json!(null)),
                    "history_block_budget": block_budgets(&BudgetConfig { window_tokens: cfg.window }).history,
                    "system_prompt_est": estimate_tokens(&format!("{}{}", super::system_prompt_base(), Scene::Project.system_note())),
                    "system_block_budget_at_window": block_budgets(&BudgetConfig { window_tokens: cfg.window }).system,
                    "run_window": out.run_window,
                    "system_block_budget_at_run_window": out.run_window.map(|w| block_budgets(&BudgetConfig { window_tokens: w }).system),
                    "est_after": est(&out.history_after),
                    "manual": out.manual.is_some(),
                    "calibration": cfg.k,
                    "overhead": cfg.overhead,
                    "soft_limit_est": soft_est,
                    "predicted_real_tokens": (before as f64 * cfg.k + cfg.overhead) as usize,
                    // 基准（不压缩）的真实输入占窗口的比例：探测点实际落在哪里
                    "baseline_fill_percent": baseline
                        .as_ref()
                        .map(|b| b.usage.prompt_tokens as f64 * 100.0 / cfg.window as f64),
                },
                "baseline_main_call": {
                    "prompt_tokens": baseline.as_ref().map(|b| b.usage.prompt_tokens),
                    "completion_tokens": baseline.as_ref().map(|b| b.usage.completion_tokens),
                    "ms": baseline.as_ref().map(|b| b.ms),
                    "tool_calls": baseline.as_ref().map(|b| b.tool_calls.len()),
                },
                "history_est_before": before,
                "compaction": {
                    "mode": c["mode"], "freed_tokens": c["freed_tokens"], "degraded": c["degraded"],
                    "kept_rounds": c["kept_rounds"], "summarized_rounds": c["summarized_rounds"],
                    "pruned_results": c["pruned_results"], "elapsed_ms": c["elapsed_ms"],
                    "summary_chars": summary.chars().count(), "anchor_chars": anchor.chars().count(),
                    "headings_found": headings,
                    "summary_source": if model_summary.is_some() { "model" } else { "wal" },
                    "summary_input_chars": summary_call.as_ref().map(|s| s.request_chars),
                    "compactions_in_run": rows.len(),
                },
                "summary_call": {"prompt_tokens": prompt, "completion_tokens": completion, "ms": ms, "error": sum_err},
                "compacted_main_call": {
                    "prompt_tokens": compacted.as_ref().map(|m| m.usage.prompt_tokens),
                    "completion_tokens": compacted.as_ref().map(|m| m.usage.completion_tokens),
                    "request_chars": compacted.as_ref().map(|m| m.request_chars),
                    "n_messages": compacted.as_ref().map(|m| m.n_messages),
                },
                "report": {"steps": out.report.steps, "stop": format!("{:?}", out.report.stop)},
            });
            write(
                &dir.join("00_meta.json"),
                &serde_json::to_string_pretty(&meta).unwrap_or_default(),
            );
            let lower = main_text.to_lowercase();
            let mentions_summary = lower.contains("摘要")
                || lower.contains("summary")
                || lower.contains("context compaction");
            let same_tools = baseline.as_ref().is_some_and(|b| {
                let base: BTreeSet<&String> = b.tool_calls.iter().map(|(n, _)| n).collect();
                base == main_tools
            });
            line.push_str(&format!(
                "｜压缩 {} 释 {} 尾 {} 轮 锚点 {} 字 摘要 {} 字 栏目 {}/8（摘要调用 输入 {prompt} 输出 {completion}，{ms}ms{}）｜压缩后 {}{}{}{}",
                c["mode"],
                c["freed_tokens"],
                c["kept_rounds"],
                anchor.chars().count(),
                summary.chars().count(),
                headings.len(),
                sum_err.as_deref().map(|e| format!("，失败：{}", clip(e, 120))).unwrap_or_default(),
                compacted.as_ref().map(describe).unwrap_or_else(|| "无记录".into()),
                if c["degraded"] == json!(true) { " ｜⚠摘要降级（机械兜底）" } else { "" },
                if mentions_summary { " ｜⚠正文提到摘要" } else { "" },
                if baseline.is_some() && !same_tools { " ｜工具调用与基准不同" } else { "" },
            ));
            println!("{line}");
        }
    }
    eprintln!("[probe] 完成，输出在 {}", cfg.out.display());
    Ok(())
}

// ── 摘要输入截断报告（不调模型） ──────────────────────────────────────────────

/// 占位摘要：不求内容，只求体量接近真实摘要，让之后的触发判定走得像真会话
fn stub_summary() -> String {
    let mut s = String::from("## Goal and Constraints\n(placeholder: cap report only)\n");
    for h in &SUMMARY_HEADINGS[1..] {
        s.push_str(h);
        s.push('\n');
        for i in 0..25 {
            s.push_str(&format!(
                "{i}. placeholder step with enough ascii text to approximate a real summary line\n"
            ));
        }
    }
    s
}

/// 记录摘要器实际收到的输入（超出总量上限时已压细），返回占位摘要
struct CapRecorder(Mutex<Vec<(String, bool, usize)>>);

impl Summarizer for CapRecorder {
    fn summarize(&self, input: SummaryInput<'_>) -> Result<String, String> {
        self.0.lock().unwrap().push((
            input.text.to_string(),
            input.previous.is_some(),
            input.budget_tokens,
        ));
        Ok(stub_summary())
    }
}

/// 文本里真实用户消息的条数（[`render_for_summary`] 每条以 `[user] ` 起始；
/// harness 提醒也是用户轮但不算）
fn is_user_item(line: &&str) -> bool {
    line.starts_with("[user] ") && !line.starts_with(&format!("[user] {HARNESS_NOTE_PREFIX}"))
}

#[test]
#[ignore = "只需要 runtime.db 副本，不调模型；环境变量见文件头"]
fn 摘要输入截断报告_不调模型() {
    let (Some(db), Some(out)) = (env("BBC_PROBE_DB"), env("BBC_PROBE_CAP_REPORT")) else {
        eprintln!("[cap] 未配置 BBC_PROBE_DB / BBC_PROBE_CAP_REPORT，跳过");
        return;
    };
    cap_report(&PathBuf::from(db), &PathBuf::from(out)).expect("截断报告失败");
}

fn cap_report(db: &Path, out: &Path) -> Result<(), String> {
    let window = env("BBC_PROBE_WINDOW")
        .and_then(|v| v.parse().ok())
        .unwrap_or(32_000);
    let k = env("BBC_PROBE_K")
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|k| k.is_finite() && *k > 0.0)
        .unwrap_or(1.0);
    let min_rounds = env("BBC_PROBE_MIN_ROUNDS")
        .and_then(|v| v.parse().ok())
        .unwrap_or(30);
    let only = env("BBC_PROBE_SESSION");
    let store = Store::open(db).map_err(|e| e.to_string())?;
    let cfg = BudgetConfig {
        window_tokens: window,
    };
    let specs: Vec<ToolSpec> = env("BBC_PROBE_TOOLS")
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    // 触发线：实验模式按「窗口 × 比例」只量历史，压缩函数走 compact_to（线换了、窗口
    // 不换）；否则按生产公式（量整个请求：历史 + 固定部分，固定部分按会话工作区现算）
    let pct = trigger_percent();
    let soft = pct.map_or_else(|| soft_of(window), |p| (window as f64 * p / 100.0) as usize);
    let tail_budget = ((soft * TAIL_SHARE_PERCENT / 100) as f64 / k) as usize;
    // 整场的发送量：每个模型请求点实际发出的上下文（校准后、整个请求、组装之后）累加；
    // 另记压缩前的体量峰值（一步之内涨上来的量，压缩之后才发出，不代表上游收到的量）
    let (mut steps, mut sent, mut peak, mut peak_before, mut over_pack, mut skipped) =
        (0usize, 0usize, 0usize, 0usize, 0usize, 0usize);

    let mut rows: Vec<serde_json::Value> = Vec::new();
    let mut n_sessions = 0usize;
    for s in store.list_sessions(None, 5000).map_err(|e| e.to_string())? {
        if only.as_deref().is_some_and(|p| !s.id.starts_with(p)) {
            continue;
        }
        let rep = recover(&store, &s.id);
        if !rep.found || rep.broken > 0 || rep.history.len() < min_rounds {
            continue;
        }
        n_sessions += 1;
        let tag: String = s.id.chars().take(17).collect();
        let workspace = s
            .workspace_id
            .as_deref()
            .and_then(|w| store.get_workspace(w).ok().flatten())
            .map(|w| w.path)
            .unwrap_or_default();
        // 固定部分：报告口径（发送量、峰值）两种线都按整个请求算，便于对比；判定
        // 口径只有生产公式含它——实验线只量历史，压缩函数的够用线与超限判定同样
        // 不含
        let overhead = request_overhead(&cfg, &s.id, &workspace, &specs);
        let line_overhead = if pct.is_some() { 0 } else { overhead };
        let size = |h: &[Round]| ((est(h) + overhead) as f64 * k) as usize;
        let due = |h: &[Round]| ((est(h) + line_overhead) as f64 * k) as usize >= soft;
        // 发出的体量按组装之后的算：历史区块装不下时，组装会先挤掉最旧的单元再发
        // （历史区块预算 = 历史块 + 技能、项目两块的余量，再除以校准系数；这里技能、
        // 项目、记忆索引三块按探针的实际情况记空）
        let packed = |h: &[Round]| {
            assemble(
                &cfg,
                AssembleParts {
                    system: "",
                    skills: "",
                    project: "",
                    memory_index: "",
                    history: h,
                    calibration: k,
                },
            )
            .history
            .iter()
            .map(Round::est_tokens)
            .sum::<usize>()
        };
        // 按真实步进顺序重放：历史以用户消息或工具结果结尾、下一步是助手时，运行时
        // 会在请求模型之前判定压缩。收口与运行时同一套：
        // - 压完（或没有可压的）判定仍越线 → 无收效计数 +1，新回合开始时清零；
        // - 连续无收效达到上限 → 防抖跳过，请求原样发出（loop_runner 的
        //   INEFFECTIVE_COMPACTION_LIMIT）；
        // - 压缩后仍超 T_ctx → 8010 收口，这个会话后面的历史无从重放，停
        let mut live: Vec<Round> = Vec::new();
        let mut ineffective = 0u32;
        let mut skips = 0u32;
        'step: for (i, r) in rep.history.iter().enumerate() {
            if matches!(r, Round::User { .. }) {
                ineffective = 0;
                skips = 0;
            }
            live.push(r.clone());
            if !matches!(r, Round::User { .. } | Round::Tool { .. }) {
                continue;
            }
            if !matches!(rep.history.get(i + 1), Some(Round::Assistant { .. })) {
                continue;
            }
            steps += 1;
            peak_before = peak_before.max(size(&live));
            if due(&live) && ineffective >= super::INEFFECTIVE_COMPACTION_LIMIT {
                skipped += 1;
                if skips == 0 {
                    eprintln!(
                        "[cap] {tag} 第 {i} 轮：已连续 {ineffective} 次无收效，防抖跳过，请求原样发出（历史 {}，固定 {}，系数 {k}，线 {soft}）",
                        est(&live), overhead
                    );
                }
                skips += 1;
            } else if due(&live) {
                let before = est(&live);
                // 镜像 compact() 内部的切分，拿到待摘要的片段
                let tail_start = find_tail_cut(&live, tail_budget);
                let fresh_start = live[..tail_start]
                    .iter()
                    .rposition(|r| matches!(r, Round::Compaction { .. }))
                    .map_or(0, |i| i + 1);
                let live_before = live.clone();
                // 镜像 compact() 内部的切分，拿到压细之前的完整摘要输入
                let full = render_for_summary(&live_before[fresh_start..tail_start]);
                let recorder = CapRecorder(Mutex::new(Vec::new()));
                let attempt =
                    compact_to(&cfg, soft, &live_before, line_overhead, &recorder, k, None);
                let got = recorder.0.lock().unwrap().first().cloned();
                let mut row = json!({ "session": s.id, "round": i, "est_before": before });
                let mode = match attempt {
                    Ok(Some(out)) => {
                        let m = match out.mode {
                            CompactionMode::Prune => "prune",
                            CompactionMode::Summarize => "summarize",
                        };
                        row["freed"] = json!(out.freed_tokens);
                        row["kept_rounds"] = json!(out.kept_rounds);
                        row["summarized_rounds"] = json!(out.summarized_rounds);
                        live = out.history;
                        m
                    }
                    Ok(None) => "nothing",
                    Err(e) => {
                        row["error"] = json!(e.to_string());
                        "error"
                    }
                };
                row["mode"] = json!(mode);
                row["overhead_est"] = json!(overhead);
                if let Some((text, has_previous, budget)) = got {
                    let cap = summary_input_cap(&cfg);
                    let full_est = estimate_tokens(&full);
                    // 超上限时逐级压细、不丢条：档位与压后体量按同一函数复算，并核对摘要器
                    // 实际拿到的就是它
                    let fresh = &live_before[fresh_start..tail_start];
                    let (fitted, level) = fit_summary_input(fresh, &full, cap);
                    assert_eq!(fitted, text, "摘要器拿到的输入与复算不一致");
                    let est_after = estimate_tokens(&text);
                    // 可选：把压细前后的摘要输入落盘，供人工看体量构成
                    if let Some(dir) = env("BBC_PROBE_CAP_DUMP").filter(|_| level > 0) {
                        let dir = Path::new(&dir);
                        let _ = std::fs::create_dir_all(dir);
                        write(&dir.join(format!("{tag}-r{i}-L0.txt")), &full);
                        write(&dir.join(format!("{tag}-r{i}-fit.txt")), &text);
                    }
                    let users_total = full.lines().filter(is_user_item).count();
                    let users_dropped = users_total - text.lines().filter(is_user_item).count();
                    row["summary_input_est"] = json!(full_est);
                    row["summary_input_cap"] = json!(cap);
                    row["budget"] = json!(budget);
                    row["level"] = json!(level);
                    row["est_after"] = json!(est_after);
                    row["over_cap"] = json!(est_after > cap);
                    row["users_total"] = json!(users_total);
                    row["users_dropped"] = json!(users_dropped);
                    row["has_previous"] = json!(has_previous);
                    eprintln!(
                    "[cap] {tag} 第 {i} 轮｜体量 {before}｜{mode}｜摘要输入 {full_est} / 上限 {cap} → 第 {level} 档 {est_after}{}｜用户消息丢 {users_dropped}/{users_total}{}",
                    if est_after > cap { "（仍超）" } else { "" },
                    if has_previous { "｜有上一份摘要" } else { "" },
                );
                }
                rows.push(row);
                if mode == "error" {
                    eprintln!(
                        "[cap] {tag} 第 {i} 轮：压缩后仍超 T_ctx，8010 收口，后面的历史不再重放"
                    );
                    break 'step;
                }
                ineffective = if due(&live) { ineffective + 1 } else { 0 };
            }
            let raw = est(&live);
            let hist = packed(&live);
            let ctx = ((hist + overhead) as f64 * k) as usize;
            sent += ctx;
            peak = peak.max(ctx);
            // 历史区块装不下、组装阶段挤掉了内容（现行预算表下最多装窗口的约 76.5%）
            if hist < raw {
                over_pack += 1;
            }
        }
    }
    let count = |m: &str| rows.iter().filter(|r| r["mode"] == json!(m)).count();
    let summaries: Vec<&serde_json::Value> = rows
        .iter()
        .filter(|r| r["mode"] == json!("summarize"))
        .collect();
    let sum = |key: &str| {
        summaries
            .iter()
            .filter_map(|r| r[key].as_u64())
            .sum::<u64>()
    };
    let levels = (1..5)
        .map(|l| summaries.iter().filter(|r| r["level"] == json!(l)).count())
        .collect::<Vec<_>>();
    println!(
        "[cap] 窗口 {window} 系数 {k} 触发线 {soft}（{}）：会话 {n_sessions} 个，模型请求点 {steps} 个；压缩 {} 次（清理 {}、摘要 {}、无可压 {}）；防抖跳过 {skipped} 次；8010 收口 {} 次；发出上下文合计 {sent}（发出峰值 {peak}，压缩前峰值 {peak_before}），历史被组装挤掉内容的发出请求 {over_pack} 个；摘要式压缩 {} 次里需要压细的 {} 次（第 1~4 档各 {:?}），压到最细仍超上限 {} 次；被丢的用户消息 {} / 待摘要的用户消息 {}",
        pct.map(|p| format!("窗口 × {p}%，实验，只量历史"))
            .unwrap_or_else(|| "生产公式，量整个请求".to_string()),
        rows.len(),
        count("prune"),
        count("summarize"),
        count("nothing"),
        count("error"),
        summaries.len(),
        levels.iter().sum::<usize>(),
        levels,
        summaries.iter().filter(|r| r["over_cap"] == json!(true)).count(),
        sum("users_dropped"),
        sum("users_total"),
    );
    let body = rows
        .iter()
        .map(|r| r.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(out, format!("{body}\n")).map_err(|e| e.to_string())?;
    eprintln!("[cap] 明细写在 {}", out.display());
    Ok(())
}

/// 转换器的形态锚定（常规测试，不依赖模型）
#[test]
fn 网关契约转_openai_形态() {
    use bbrt_aigw::{ChatMessage, ToolCallMsg};
    let req = ChatRequest {
        model: "glm-5.3".into(),
        messages: vec![
            ChatMessage {
                role: "assistant".into(),
                content: "好".into(),
                tool_calls: vec![ToolCallMsg {
                    id: "c1".into(),
                    name: "read_file".into(),
                    arguments: "{}".into(),
                }],
                tool_call_id: None,
                reasoning_content: Some("想".into()),
            },
            ChatMessage {
                role: "tool".into(),
                content: "结果".into(),
                tool_calls: vec![],
                tool_call_id: Some("c1".into()),
                reasoning_content: None,
            },
        ],
        tools: vec![ToolSpec {
            name: "read_file".into(),
            description: "d".into(),
            input_schema: json!({"type": "object"}),
        }],
        thinking: bbrt_aigw::ThinkingIntent::High,
    };
    let v = openai_body(&req);
    assert_eq!(v["stream"], false);
    assert_eq!(v["tools"][0]["type"], "function");
    assert_eq!(v["tools"][0]["function"]["name"], "read_file");
    assert_eq!(v["tools"][0]["function"]["parameters"]["type"], "object");
    assert_eq!(v["messages"][0]["content"], "好");
    assert_eq!(v["messages"][0]["tool_calls"][0]["type"], "function");
    assert_eq!(
        v["messages"][0]["tool_calls"][0]["function"]["arguments"],
        "{}"
    );
    assert_eq!(v["messages"][0]["reasoning_content"], "想");
    assert_eq!(v["messages"][1]["tool_call_id"], "c1");
    assert!(v["messages"][1].get("tool_calls").is_none());
    // 智谱画像：glm-5.3 的开关形态是 thinking.type，高强度 = 顶层 reasoning_effort=max
    assert_eq!(v["thinking"]["type"], "enabled");
    assert_eq!(v["reasoning_effort"], "max");
}
