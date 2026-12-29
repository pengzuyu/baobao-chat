//! D57 v7 §4：事项判定器（L2）——壳侧调度与回填。
//!
//! 判定器不是会话、不是 supervisor：一次 `exec.start`（runId 前缀 `j-` → RT 侧
//! `ExecMode::Judge`，零工具、一次 chat），拿回一段 JSON，过两道校验后回填事项卡。
//! **不投 steer、不打断回合、不改进度之外的任何字段**（2026-12-24 拍板）。
//!
//! 壳拥有 `sessions.json`（issueId → 事项会话，`{userDir}/evolution/projects/<ws>/`）：
//! 事项会话本身由 RT 管（`agent_session` + WAL），壳只记「哪个 issue 用哪个 sid、
//! 上一个判定轮判到哪一轮」，重启后不重判、不丢映射。
//!
//! 数据链：
//!   WS 事件（tool.call/tool.result/stream.done/session.state）
//!     → [`DigestBook`] 机械累积本轮摘要（零额外协议）
//!     → session 收口 idle → [`Runtime::start_judge`] 拼输入 + `exec.start`
//!     → `{state}/judge/<runId>.json`（worker 写）
//!     → [`Runtime::consume_judges`] 校验 + 回填 issues.json + 写一行进展
//!
//! 失败口径（§4.4）：超时/报错/非法输出 → **卡不动**，只追加一行
//! `判定未给出结论（原因）`。宁可不动，不可乱动。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::agent_bridge::AgentHost;

use super::{new_id, notify, now_ms, workers, Runtime};

/// 判定轮的步数与时长预算（一次 chat，超了就兜底）
const JUDGE_MINUTES: u32 = 5;
/// 判定轮出门的最长宽限：超了还没落盘就当丢了（写一行兜底，不再等）
const JUDGE_TIMEOUT_MS: i64 = (JUDGE_MINUTES as i64 + 2) * 60_000;
/// 同一事项两次判定之间的静默期（避免收口抖动连判）
const JUDGE_COOLDOWN_MS: i64 = 5_000;
/// 重启补判的冷却：同一事项的恢复判定至少隔这么久（判定失败时不会每 tick 重烧）
const RECOVER_COOLDOWN_MS: i64 = 60_000;
/// 连续「判定未给出结论」最多补判到这么多条（之后等新回合收口重置）
const RECOVER_MAX_FAIL_STREAK: usize = 6;
/// 一个回合里最多记多少条工具（判定器看不到更远的过去）
const DIGEST_MAX_TOOLS: usize = 60;
/// 待决策的判定轮上限（超过就不起新判定，等下个收口）
const MAX_PENDING_JUDGES: usize = 4;

// ── sessions.json（壳拥有：issueId → 事项会话） ─────────────────────────────

fn sessions_path(dir: &Path) -> PathBuf {
    dir.join("sessions.json")
}

/// 一条事项会话的壳侧登记
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct IssueSession {
    pub issue_id: String,
    /// 事项会话 id（`sess_*`）；空=尚未建
    pub session_id: String,
    /// 会话根（隔离 worktree，§5.2）；空=项目根
    pub workspace: String,
    /// 建会话时用的分支（`issue/<id>`）
    pub branch: String,
    /// 上次判定时刻（冷却用）
    pub last_judge_at: Option<i64>,
    /// 已下发过的 nextStep（同一句不重复注入）
    pub injected_step: String,
    pub created_at: i64,
    pub updated_at: i64,
}

/// 全部登记（读失败=空表；写失败不阻断调度）
pub fn read_sessions(dir: &Path) -> HashMap<String, IssueSession> {
    std::fs::read_to_string(sessions_path(dir))
        .ok()
        .and_then(|raw| serde_json::from_str::<Vec<IssueSession>>(&raw).ok())
        .map(|v| v.into_iter().map(|s| (s.issue_id.clone(), s)).collect())
        .unwrap_or_default()
}

pub fn write_sessions(dir: &Path, map: &HashMap<String, IssueSession>) -> Result<(), String> {
    let mut v: Vec<IssueSession> = map.values().cloned().collect();
    v.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    let raw = serde_json::to_string_pretty(&v).unwrap_or_else(|_| "[]".into());
    let tmp = sessions_path(dir).with_extension("json.tmp");
    std::fs::write(&tmp, raw).map_err(|e| format!("写 sessions.json 失败：{e}"))?;
    std::fs::rename(&tmp, sessions_path(dir)).map_err(|e| format!("落 sessions.json 失败：{e}"))
}

/// 由会话 id 反查事项登记（dispatch 过滤用）
pub fn session_of<'a>(
    map: &'a HashMap<String, IssueSession>,
    sid: &str,
) -> Option<&'a IssueSession> {
    map.values().find(|s| s.session_id == sid)
}

/// 由会话 id 找到它所属的项目目录（返回 (项目状态目录, ws-id)）。
///
/// 项目状态目录在 `{user_dir}/evolution/projects/<ws-id>`
/// （[`EvolutionProject::project_dir`]）——**不能直接 read_dir(user_dir)**：它下面只有
/// `evolution/`、`workspace/` 等，没有 project.json。2026-12-25 查实：旧实现就写了
/// read_dir(user_dir) → 永远找不到任何项目 → `start_judge` 从未被调过，事项会话干完的
/// 活一直回填不到卡上（卡停在负责人上一次写的「待用户拍板」，judge/ 目录从未出现过）。
pub fn project_dir_of_session(user_dir: &Path, sid: &str) -> Option<(PathBuf, String)> {
    let root = user_dir.join("evolution").join("projects");
    let entries = std::fs::read_dir(&root).ok()?;
    for e in entries.flatten() {
        let pdir = e.path();
        if !pdir.join("project.json").exists() {
            continue;
        }
        let map = read_sessions(&pdir);
        if session_of(&map, sid).is_some() {
            let ws = e.file_name().to_string_lossy().into_owned();
            return Some((pdir, ws));
        }
    }
    None
}

// ── 本轮摘要（机械累积，零额外协议） ────────────────────────────────────────

/// 一个回合的工具调用（call/result 配对后成形）
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pair {
    pub name: String,
    pub args: String,
    pub ok: bool,
    pub excerpt: String,
}

/// 正在累积的会话摘要
#[derive(Clone, Debug, Default)]
pub struct Live {
    /// 本回合起点（`turn.start` 或上一回合收口）
    pub pairs: Vec<Pair>,
    /// 最近一条正文（本回合最后一段）
    pub final_text: String,
    /// 本回合错误
    pub errors: Vec<String>,
    /// 流式累积的正文（stream.delta channel=text）
    pub streaming: String,
}

/// 会话 id → 摘要。RT 事件在泵线程上到达，这里只做加锁累积
#[derive(Default)]
pub struct DigestBook {
    inner: Mutex<HashMap<String, Live>>,
    /// 已收口、等着起判定轮的会话（按收口顺序）
    idle: Mutex<Vec<String>>,
}

impl DigestBook {
    pub fn new() -> Self {
        Self::default()
    }

    fn with<R>(&self, sid: &str, f: impl FnOnce(&mut Live) -> R) -> R {
        let mut m = self.inner.lock().unwrap();
        f(m.entry(sid.to_string()).or_default())
    }

    /// 工具调用（参数随 call 到；结果随 result 到，按 callId 配对）
    pub fn on_tool_call(&self, sid: &str, name: &str, args: &str) {
        self.with(sid, |l| {
            if l.pairs.len() >= DIGEST_MAX_TOOLS {
                l.pairs.remove(0);
            }
            l.pairs.push(Pair {
                name: name.to_string(),
                args: args.to_string(),
                ok: true,
                excerpt: String::new(),
            });
        });
    }

    /// 工具结果：就近配对同名未回填的一条（RT 没给 callId 时按名配）
    pub fn on_tool_result(&self, sid: &str, name: &str, ok: bool, excerpt: &str) {
        self.with(sid, |l| {
            if let Some(p) = l
                .pairs
                .iter_mut()
                .rev()
                .find(|p| p.excerpt.is_empty() && (name.is_empty() || p.name == name))
            {
                p.ok = ok;
                p.excerpt = excerpt.to_string();
            }
        });
    }

    pub fn on_delta(&self, sid: &str, channel: &str, delta: &str) {
        if channel != "text" {
            return;
        }
        self.with(sid, |l| l.streaming.push_str(delta));
    }

    /// 回合收口（正文定格）+ 错误行
    pub fn on_turn_end(&self, sid: &str, error: Option<&str>) {
        self.with(sid, |l| {
            if !l.streaming.trim().is_empty() {
                l.final_text = std::mem::take(&mut l.streaming);
            }
            if let Some(e) = error {
                l.errors.push(e.to_string());
            }
        });
    }

    /// 会话收口（idle）：返回自上次消费以来的回合增量，并把窗口清空
    pub fn take(&self, sid: &str) -> Live {
        self.with(sid, |l| std::mem::take(l))
    }

    pub fn forget(&self, sid: &str) {
        self.inner.lock().unwrap().remove(sid);
        self.idle.lock().unwrap().retain(|s| s != sid);
    }

    /// 标记会话已收口（去重：同一个 sid 只排一次）
    pub fn mark_idle(&self, sid: &str) {
        let mut q = self.idle.lock().unwrap();
        if !q.iter().any(|s| s == sid) {
            q.push(sid.to_string());
        }
    }

    /// 取一批待判定的会话（tick 消费）
    pub fn take_idle(&self) -> Vec<String> {
        std::mem::take(&mut *self.idle.lock().unwrap())
    }

    /// 这个会话是否已收口、正等着起判定轮（前端「评估中」状态用）
    pub fn is_idle(&self, sid: &str) -> bool {
        self.idle.lock().unwrap().iter().any(|s| s == sid)
    }
}

/// 把累积摘要折成判定输入要的 `round`（`bbrt_project::judge::RoundDigest` 的壳侧镜像）
pub fn round_value(live: &Live) -> Value {
    json!({
        "turns": live.pairs.len().max(1),
        "tools": live.pairs.iter().map(|p| json!({
            "name": p.name,
            "args": p.args.chars().take(120).collect::<String>(),
            "ok": p.ok,
            "excerpt": p.excerpt.chars().take(200).collect::<String>(),
        })).collect::<Vec<_>>(),
        "notes": Vec::<String>::new(),
        "finalText": live.final_text.chars().take(1500).collect::<String>(),
        "errors": live.errors,
    })
}

/// 拼判定输入：`{"issue": {...}, "round": {...}}`（字段口径同 `bbrt_project::judge::judge_input`）
pub fn judge_input(issue: &Value, live: &Live, progress_tail: &[String]) -> Value {
    let reqs: Vec<String> = issue["requirements"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|r| r["text"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let plan: Vec<String> = issue["plan"]["steps"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|s| s["title"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    json!({
        "issue": {
            "id": issue["id"].as_str().unwrap_or(""),
            "title": issue["title"].as_str().unwrap_or(""),
            "kind": issue["kind"].as_str().unwrap_or(""),
            "stage": issue["stage"].as_str().unwrap_or(""),
            "runState": issue["runState"].as_str().unwrap_or(""),
            "outcome": issue["outcome"].as_str().unwrap_or(""),
            "requirements": reqs,
            "plan": plan,
            "nextStep": issue["nextStep"].as_str().unwrap_or(""),
            "summary": issue["summary"].as_str().unwrap_or(""),
            "progressTail": progress_tail.to_vec(),
        },
        "round": round_value(live),
    })
}

// ── 判定结果的解析与校验（壳侧镜像 RT 的 `bbrt_project::judge`） ─────────────

/// 判定结果的白名单字段（其余一律忽略——判定器没有写别的权力）
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Verdict {
    pub stage: String,
    pub run_state: String,
    pub outcome: String,
    pub next_step: String,
    pub summary: String,
    pub progress: String,
    /// D61 A6（2026-12-29）：判定输出可选 `evidence`（证据锚点，收尾报告带了就收纳；
    /// 缺省允许）——进 notice_text 的证据段
    pub evidence: Vec<String>,
}

/// 解析模型输出：整段 JSON 优先，其次取首 `{` 到末 `}`；只读白名单键
pub fn parse_verdict(text: &str) -> Result<Verdict, String> {
    let t = text.trim();
    let v: Value = match serde_json::from_str::<Value>(t) {
        Ok(v) => v,
        Err(_) => {
            let (Some(a), Some(b)) = (t.find('{'), t.rfind('}')) else {
                return Err("输出里没有 JSON 对象".into());
            };
            if b <= a {
                return Err("输出里的 JSON 不完整".into());
            }
            serde_json::from_str::<Value>(&t[a..=b]).map_err(|e| format!("JSON 解析失败：{e}"))?
        }
    };
    let s = |k: &str| v[k].as_str().unwrap_or("").trim().to_string();
    // D61：evidence 可选，数组形态（与 TaskResult.evidence 同风格）；客错也收单条字符串
    let evidence: Vec<String> = match &v["evidence"] {
        Value::Array(a) => a
            .iter()
            .filter_map(|x| x.as_str())
            .map(str::to_string)
            .collect(),
        Value::String(s) if !s.trim().is_empty() => vec![s.trim().to_string()],
        _ => Vec::new(),
    };
    let out = Verdict {
        stage: s("stage"),
        run_state: s("runState"),
        outcome: s("outcome"),
        next_step: s("nextStep"),
        summary: s("summary"),
        progress: s("progress"),
        evidence,
    };
    if out.stage.is_empty() && out.run_state.is_empty() {
        return Err("输出里既没有 stage 也没有 runState".into());
    }
    Ok(out)
}

/// 取值域——**逐字照抄 RT 的权威常量**（`bbrt-project/src/issue.rs`：
/// `ISSUE_STAGES` / `ISSUE_RUN_STATES` / `ISSUE_OUTCOMES` / `DONE_OUTCOMES` / `is_terminal`）。
/// 壳侧曾经是另一套（`waiting_for_decision` / `in_review` / `planned`…）：判定提示词教的
/// 是 RT 的取值（`waiting_decision` / `diagnosed`），模型照写、壳这边判「不在取值域」→
/// 整条判定被丢 → 卡面永远不动（2026-12-28 真机：I-074/I-078/I-080 全撞这个）。
/// 改 RT 那几张表时必须同步这里（`whitelist_matches_rt_issue_constants` 锁着）。
const STAGES: &[&str] = &[
    "received",
    "investigating",
    "diagnosed",
    "planning",
    "reviewing",
    "ready",
    "implementing",
    "verifying",
    "accepted",
    "done",
    "cancelled",
    "paused",
];
const RUN_STATES: &[&str] = &[
    "idle",
    "queued",
    "running",
    "waiting_dependency",
    "waiting_decision",
    "blocked",
    "paused",
    "ended",
    "unknown",
];
const OUTCOMES: &[&str] = &[
    "none",
    "confirmed",
    "not_reproduced",
    "no_change_needed",
    "completed",
    "partial",
    "failed",
    "verify_failed",
    "verified",
    "needs_human",
    "unknown",
];
const DONE_OUTCOMES: &[&str] = &["completed", "verified", "no_change_needed"];
const TERMINAL: &[&str] = &["done", "cancelled"];

fn is_terminal(stage: &str) -> bool {
    TERMINAL.contains(&stage)
}

/// 把判定结果合到卡上（返回新卡；不合法 Err，调用方走机械兜底）。
///
/// 只写五字段：stage / runState / outcome / nextStep / summary。
/// requirements / plan / priority / autoState / links **一律不碰**（§2.2）。
pub fn apply(issue: &Value, v: &Verdict, now: i64) -> Result<Value, String> {
    if !v.stage.is_empty() && !STAGES.contains(&v.stage.as_str()) {
        return Err(format!("stage 不在取值域：{}", v.stage));
    }
    if !v.run_state.is_empty() && !RUN_STATES.contains(&v.run_state.as_str()) {
        return Err(format!("runState 不在取值域：{}", v.run_state));
    }
    if !v.outcome.is_empty() && !OUTCOMES.contains(&v.outcome.as_str()) {
        return Err(format!("outcome 不在取值域：{}", v.outcome));
    }
    let cur_stage = issue["stage"].as_str().unwrap_or("received");
    let next_stage = if v.stage.is_empty() {
        cur_stage.to_string()
    } else {
        v.stage.clone()
    };
    // 终态只能被显式重开（received）带出来，否则视为误判
    if is_terminal(cur_stage) && next_stage != cur_stage && next_stage != "received" {
        return Err(format!("事项已终态（{cur_stage}），判定器不能改阶段"));
    }
    let next_outcome = if v.outcome.is_empty() {
        issue["outcome"].as_str().unwrap_or("none").to_string()
    } else {
        v.outcome.clone()
    };
    // §4.4 校验一：done 必须有 completed/verified/no_change_needed
    if is_terminal(&next_stage) && !DONE_OUTCOMES.contains(&next_outcome.as_str()) {
        return Err(format!(
            "阶段 {next_stage} 需要 outcome 为 completed/verified/no_change_needed，收到 {next_outcome}"
        ));
    }
    // 非终态必须有 nextStep（原文不动或本次给出，两者皆空即拒）
    let next_step = if v.next_step.is_empty() {
        issue["nextStep"].as_str().unwrap_or("").to_string()
    } else {
        v.next_step.clone()
    };
    let next_run_state = if v.run_state.is_empty() {
        issue["runState"].as_str().unwrap_or("idle").to_string()
    } else {
        v.run_state.clone()
    };
    if !is_terminal(&next_stage) && next_step.trim().is_empty() {
        return Err("非终态必须给出 nextStep".into());
    }
    if next_run_state == "paused" && issue["pauseReason"].as_str().unwrap_or("").is_empty() {
        return Err("runState=paused 需要 pauseReason（判定器无权设置）".into());
    }
    let mut next = issue.clone();
    let obj = next.as_object_mut().ok_or("事项不是对象")?;
    obj.insert("stage".into(), json!(next_stage));
    obj.insert("runState".into(), json!(next_run_state));
    obj.insert("outcome".into(), json!(next_outcome));
    obj.insert("nextStep".into(), json!(next_step));
    if !v.summary.is_empty() {
        obj.insert("summary".into(), json!(v.summary));
    }
    obj.insert("updatedAt".into(), json!(now));
    Ok(next)
}

/// 机械兜底的一行进展（判定轮超时/报错/输出非法）
pub fn fallback_progress(reason: &str) -> String {
    format!("判定未给出结论（{reason}）")
}

// ── §4.5 nextStep 注入（`[事项状态]` 前缀） ────────────────────────────────

pub(crate) fn stage_cn(stage: &str) -> &'static str {
    // 与 RT `bbrt_project::issue::stage_label` 同一份措辞（同一个词给会话与用户看）
    match stage {
        "received" => "已接收",
        "investigating" => "调查中",
        "diagnosed" => "已定位",
        "planning" => "制定方案",
        "reviewing" => "方案评审",
        "ready" => "方案就绪",
        "implementing" => "实施中",
        "verifying" => "验证中",
        "accepted" => "已验收",
        "done" => "已完成",
        "cancelled" => "已取消",
        "paused" => "已暂停",
        _ => "未知阶段",
    }
}

/// 下一轮开跑前给事项会话的前缀（§4.5 格式，**不是系统提示、不是 steer**）。
///
/// 只在内容真变了才注入（同一个 nextStep 不重复）——重复注入只会把历史泡大。
pub fn state_block(issue: &Value, progress_tail: &[String]) -> String {
    let id = issue["id"].as_str().unwrap_or("");
    let stage = issue["stage"].as_str().unwrap_or("received");
    let auto = issue["autoState"].as_str().unwrap_or("free");
    let mut out = format!(
        "[事项状态] {id} · 阶段：{} · 自主度：{auto}\n",
        stage_cn(stage)
    );
    let step = issue["nextStep"].as_str().unwrap_or("");
    if !step.trim().is_empty() {
        out.push_str(&format!("下一步：{step}\n"));
    }
    if !progress_tail.is_empty() {
        out.push_str("最近进展：\n");
        for line in progress_tail {
            out.push_str(&format!("- {line}\n"));
        }
    }
    out
}

// ── 文件侧：判定输入/产出的读写 ─────────────────────────────────────────────

fn judge_dir(dir: &Path) -> PathBuf {
    dir.join("judge")
}

fn progress_dir(dir: &Path) -> PathBuf {
    dir.join("progress")
}

/// 事项最近几行进展（`progress/<issueId>.jsonl` 尾 3 行文本）
fn progress_tail(dir: &Path, issue_id: &str) -> Vec<String> {
    let path = progress_dir(dir).join(format!("{issue_id}.jsonl"));
    let raw = std::fs::read_to_string(path).unwrap_or_default();
    let mut out: Vec<String> = raw
        .lines()
        .rev()
        .take(3)
        .filter_map(|l| {
            let v: Value = serde_json::from_str(l).ok()?;
            v["text"].as_str().map(str::to_string)
        })
        .collect();
    out.reverse();
    out
}

/// 判定「连续没给出结论」的条数（`progress/<id>.jsonl` 尾部连续的兜底行）
fn fallback_streak(dir: &Path, issue_id: &str) -> usize {
    let path = progress_dir(dir).join(format!("{issue_id}.jsonl"));
    let raw = std::fs::read_to_string(path).unwrap_or_default();
    raw.lines()
        .rev()
        .take_while(|l| {
            serde_json::from_str::<Value>(l)
                .ok()
                .and_then(|v| v["text"].as_str().map(|t| t.starts_with("判定未给出结论")))
                .unwrap_or(false)
        })
        .count()
}

/// 补判判据（纯函数）：会话在 lastJudgeAt 之后有新活动（收口事件丢了）→ 必补；
/// 上次判定没结论（streak>0）且没超上限 → 重判；刚起过判定（冷却内）→ 不补。
fn should_recover(
    last_judge_at: Option<i64>,
    session_updated_at: i64,
    streak: usize,
    now: i64,
) -> bool {
    let last = last_judge_at.unwrap_or(0);
    if last > 0 && now - last < RECOVER_COOLDOWN_MS {
        return false;
    }
    if session_updated_at > last {
        return true;
    }
    streak > 0 && streak < RECOVER_MAX_FAIL_STREAK
}

/// 从 RT `session.history` 重建「最近一回合」摘要（重启后 digest 内存已空）：
/// 最后一条 user 之后的条目——tool 成对、assistant 正文、error 文案。
fn live_from_history(host: &AgentHost, sid: &str) -> Option<Live> {
    let rep = host
        .request("session.history", json!({ "sessionId": sid }))
        .ok()?;
    let items = rep["items"].as_array()?;
    let start = items
        .iter()
        .rposition(|it| it["kind"].as_str() == Some("user"))
        .map(|i| i + 1)
        .unwrap_or(0);
    let mut live = Live::default();
    for it in &items[start..] {
        match it["kind"].as_str() {
            Some("assistant") => {
                let t = it["text"].as_str().unwrap_or("");
                if !t.trim().is_empty() {
                    live.final_text = t.to_string();
                }
            }
            Some("tool") => {
                if live.pairs.len() >= DIGEST_MAX_TOOLS {
                    live.pairs.remove(0);
                }
                live.pairs.push(Pair {
                    name: it["tool"].as_str().unwrap_or("").to_string(),
                    args: it["args"].as_str().unwrap_or("").to_string(),
                    ok: it["ok"].as_bool().unwrap_or(true),
                    excerpt: it["summary"].as_str().unwrap_or("").to_string(),
                });
            }
            Some("error") => {
                live.errors
                    .push(it["message"].as_str().unwrap_or("").to_string());
            }
            _ => {}
        }
    }
    if live.pairs.is_empty() && live.final_text.trim().is_empty() && live.errors.is_empty() {
        None
    } else {
        Some(live)
    }
}

/// 该事项是否有一张未决决策卡（`decisions/*.json` 里 status=pending 且 issueId 命中）
fn has_pending_decision(dir: &Path, issue_id: &str) -> bool {
    let Ok(rd) = std::fs::read_dir(dir.join("decisions")) else {
        return false;
    };
    rd.flatten().any(|e| {
        std::fs::read_to_string(e.path())
            .ok()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .is_some_and(|d| {
                d["status"].as_str() == Some("pending") && d["issueId"].as_str() == Some(issue_id)
            })
    })
}

/// 判定写回卡时的决策卡不变量（2026-12-28 / 12-29）：状态与盘上的 pending 决策卡必须一致
///
/// ①`waiting_decision` 却没有 pending 卡 → **仍停在** `waiting_decision`（2026-12-29 改：此前退回
/// idle，事项下一轮照旧自动续跑，用户却什么也看不到），回 needs_card=true 让调用方叫助手
/// 补卡；补不出来就一直停着，不自动续跑；
/// ②卡还在 pending 而判定想把 runState 改走 → 拉回 `waiting_decision`（事项会话自己
/// project_decision_request 建的卡，不能被收口判定抹平）。
///
/// 返回 (要追在进展行后的说明, 是否缺卡)。
fn apply_decision_gate(next: &mut Value, pending: bool) -> (String, bool) {
    let is_waiting = next["runState"].as_str() == Some("waiting_decision");
    if is_waiting && !pending {
        return (
            "（判定要用户拍板但没有决策卡 → 事项停在「等你决定」等助手补卡，不自动续跑）".to_string(),
            true,
        );
    }
    if pending && !is_waiting {
        next["runState"] = json!("waiting_decision");
    }
    (String::new(), false)
}

/// 追加一行进展（RT 的 `progress/<issueId>.jsonl` 同目录；壳只在判定回填时写）
fn append_progress(dir: &Path, issue_id: &str, text: &str) {
    let pd = progress_dir(dir);
    let _ = std::fs::create_dir_all(&pd);
    let line = json!({ "at": now_ms(), "source": "judge", "text": text }).to_string();
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(pd.join(format!("{issue_id}.jsonl")))
    {
        use std::io::Write;
        let _ = writeln!(f, "{line}");
    }
}

// ── Runtime 侧：起判定轮 / 消费判定结果 ─────────────────────────────────────

impl Runtime {
    /// §4.2：把一条 WS 事件喂进本轮摘要。**不区分会话类型**（判定窗口靠 `sessions.json`
    /// 筛，普通会话的摘要表会随 `session.ended` / 重启自然清掉）。
    pub(crate) fn feed_digest(&self, ty: &str, sid: &str, p: &Value) {
        if sid.is_empty() {
            return;
        }
        match ty {
            "tool.call" => {
                let name = p["name"].as_str().unwrap_or("");
                let args = p["args"].as_str().map(str::to_string).unwrap_or_else(|| {
                    p["args_json"]
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| p["arguments"].to_string())
                });
                self.digest.on_tool_call(sid, name, &args);
            }
            "tool.result" => {
                let name = p["name"].as_str().unwrap_or("");
                let ok = p["ok"]
                    .as_bool()
                    .unwrap_or_else(|| p["error"].as_str().map(|e| e.is_empty()).unwrap_or(true));
                let excerpt = p["result"]
                    .as_str()
                    .or_else(|| p["output"].as_str())
                    .or_else(|| p["error"].as_str())
                    .unwrap_or("");
                self.digest.on_tool_result(sid, name, ok, excerpt);
            }
            "stream.delta" => {
                let ch = p["channel"].as_str().unwrap_or("text");
                let d = p["text"]
                    .as_str()
                    .or_else(|| p["delta"].as_str())
                    .unwrap_or("");
                self.digest.on_delta(sid, ch, d);
            }
            "stream.done" => {
                let err = p["error"].as_str().filter(|e| !e.is_empty());
                self.digest.on_turn_end(sid, err);
            }
            _ => {}
        }
    }

    /// §4.5：判定改了 nextStep → **下一轮开跑前**把 `[事项状态]` 块注入事项会话。
    ///
    /// 幂等：`sessions.json` 的 `injectedStep` 记已下发的 nextStep，同一句不重复注入。
    /// 会话不在跑（idle/paused）也照发——那正是「下一轮开跑前」的时刻；发不出去就留着
    /// 下一 tick 再试（不记 `injectedStep`）。
    pub(crate) fn inject_next_steps(&self, host: &AgentHost) {
        let projects = self.store.all();
        for p in projects {
            if !p.enabled {
                continue;
            }
            let Some(dir) = self.store.project_dir_of(&p.workspace_id) else {
                continue;
            };
            let mut map = read_sessions(&dir);
            if map.is_empty() {
                continue;
            }
            let issues = workers::read_issues(&dir);
            let mut dirty = false;
            for card in &issues {
                let id = card["id"].as_str().unwrap_or("");
                let Some(entry) = map.get(id).cloned() else {
                    continue;
                };
                if entry.session_id.is_empty() {
                    continue;
                }
                let step = card["nextStep"].as_str().unwrap_or("").trim().to_string();
                // 没改过就不重复注入；已在等决策/已终态也不追
                if step.is_empty() || step == entry.injected_step {
                    continue;
                }
                if matches!(card["stage"].as_str(), Some("done" | "cancelled")) {
                    continue;
                }
                // 2026-12-29：等人拍板（有没有卡都算）与用户停下的事项不自动续跑——
                // 定夺走 send_decision_to_issue_session，恢复走用户/助手改状态
                if matches!(
                    card["runState"].as_str(),
                    Some("waiting_decision" | "paused")
                ) || card["autoState"].as_str() == Some("hold")
                {
                    continue;
                }
                let block = state_block(card, &progress_tail(&dir, id));
                let rep = host.request(
                    "user.message",
                    json!({
                        "sessionId": entry.session_id,
                        "text": block,
                        "attachments": [],
                        "thinking": Value::Null,
                        "source": "external",
                        "bg": false,
                    }),
                );
                match rep {
                    Ok(r) if r["type"] != "error" => {
                        if let Some(e) = map.get_mut(id) {
                            e.injected_step = step;
                            e.updated_at = now_ms();
                        }
                        dirty = true;
                    }
                    _ => {
                        // 发不出去（会话已 end / RT 忙）：留到下一 tick，不记已注入
                        crate::hlog!("[bbc-evolution] 事项 {id} 的 nextStep 注入未成功，下轮再试");
                    }
                }
            }
            if dirty {
                let _ = write_sessions(&dir, &map);
            }
        }
    }

    /// §4.3：事项会话刚收口——记下「这个 sid 要判一轮」，实际起轮在 tick（需要 host）。
    pub(crate) fn mark_issue_idle(&self, sid: &str, state: &str) {
        if sid.is_empty() {
            return;
        }
        // 收口错也判（用户拍板：不跳过），只靠兜底行留下来龙去脉
        if state == "ended" {
            self.digest.forget(sid);
            return;
        }
        self.digest.mark_idle(sid);
        // D57 v8 §4.1（可见性）：进入「评估中」——推一次项目变更，前端重新拉事项
        // （否则用户只看到会话停了、卡面不动，以为活停了）
        if let Some(dir) = self.store.user_dir() {
            if let Some((_, ws)) = project_dir_of_session(&dir, sid) {
                if let Some(p) = self.store.get(&ws) {
                    self.project_changed(&p);
                }
            }
        }
    }

    /// D57 v8 §4.1（可见性）：这个事项现在在「评估中」吗——
    /// ①事项会话已收口、等判定轮（排队中）；②判定轮已起、还没回填。
    /// 前端据此在事项行上出「评估中…」状态（不然用户以为停了）。
    pub(crate) fn is_judging(&self, ws_id: &str, issue_id: &str, session_id: &str) -> bool {
        if self
            .judge_pending
            .lock()
            .unwrap()
            .iter()
            .any(|(w, i, _, _)| w == ws_id && i == issue_id)
        {
            return true;
        }
        !session_id.is_empty() && self.digest.is_idle(session_id)
    }

    /// 2026-12-31：这个会话现在是否正在干活（running / 等审批 / 等回答 / 派子 agent）。
    /// 事项行「处理中」徽标用；不落盘——重启后 RT 已不在跑，返回 false 是对的。
    pub(crate) fn session_active(&self, sid: &str) -> bool {
        if sid.is_empty() {
            return false;
        }
        matches!(
            self.session_states
                .lock()
                .unwrap()
                .get(sid)
                .map(|s| s.as_str()),
            Some("running" | "waiting_permission" | "waiting_clarify" | "subagent_fanout")
        )
    }

    /// tick 入口：处理所有待判定的事项会话 + 待判的 worker 任务结果
    pub(crate) fn run_pending_judges(&self, host: &AgentHost) {
        for sid in self.digest.take_idle() {
            let Some(dir) = self.store.user_dir() else {
                continue;
            };
            if let Some((pdir, ws)) = project_dir_of_session(&dir, &sid) {
                self.start_judge(host, &pdir, &ws, &sid);
            }
        }
        // 2026-12-28：worker 任务结果 → 判定轮直接消化（不再把每条结果丢给 lead 起轻回合）
        let items = std::mem::take(&mut *self.pending_task_judges.lock().unwrap());
        for (ws, issue_id, text) in items {
            self.start_task_judge(host, &ws, &issue_id, &text);
        }
        // 重启/丢消息后的补判（内存队列已空，会话收口过但没判成的事项靠这里接上）
        self.recover_pending_judges(host);
    }

    /// 2026-12-28：任务结果 → 判定器（零工具一次 chat，输入=卡 + 任务结果文本）。
    /// 与 [`Self::start_judge`] 共用 `judge_pending` / `consume_judges` 回填链路——
    /// 回填成功后的「收尾/卡住入队」「nextStep 注入」全部照旧。
    pub(crate) fn start_task_judge(
        &self,
        host: &AgentHost,
        ws_id: &str,
        issue_id: &str,
        text: &str,
    ) {
        if text.trim().is_empty() {
            return;
        }
        let Some(dir) = self.store.project_dir_of(ws_id) else {
            return;
        };
        if self.judge_pending.lock().unwrap().len() >= MAX_PENDING_JUDGES {
            crate::hlog!(
                "[bbc-evolution] 判定轮排队已满，任务结果本次不判（{ws_id} {issue_id}）"
            );
            return;
        }
        let issues = workers::read_issues(&dir);
        let Some(issue) = issues.iter().find(|i| i["id"].as_str() == Some(issue_id)) else {
            return;
        };
        if is_terminal(issue["stage"].as_str().unwrap_or("")) {
            return;
        }
        let live = Live {
            final_text: text.to_string(),
            ..Default::default()
        };
        let input = judge_input(issue, &live, &progress_tail(&dir, issue_id));
        let workspace = {
            let p = self.store.get(ws_id);
            match p {
                Some(p) if !p.workspace_path.trim().is_empty() => p.workspace_path,
                _ => return,
            }
        };
        let now = now_ms();
        let run_id = new_id("j");
        let rep = host.request(
            "exec.start",
            json!({
                "runId": run_id,
                "taskId": format!("judge-{issue_id}"),
                "workspace": workspace,
                "text": input.to_string(),
                "maxSteps": 1,
                "maxMinutes": JUDGE_MINUTES,
            }),
        );
        match rep {
            Ok(v) if v["type"] != "error" => {
                self.judge_pending.lock().unwrap().push((
                    ws_id.to_string(),
                    issue_id.to_string(),
                    run_id.clone(),
                    now,
                ));
                crate::hlog!(
                    "[bbc-evolution] 事项 {issue_id} 任务结果判定轮已起（{run_id}）"
                );
                if let Some(p) = self.store.get(ws_id) {
                    self.project_changed(&p);
                }
            }
            other => crate::hlog!(
                "[bbc-evolution] 事项 {issue_id} 任务结果判定轮起不来：{:?}",
                other
            ),
        }
    }

    /// 事项会话收口（idle）→ 起一个判定轮（§4.3）。
    ///
    /// 触发口径（2026-12-24 拍板第 5 条）：**每回合收口都判**——`hold` /
    /// `waiting_for_decision` 也不跳过。冷却只防抖动，不是「不判」。
    pub(crate) fn start_judge(&self, host: &AgentHost, dir: &Path, ws_id: &str, sid: &str) {
        self.start_judge_inner(host, dir, ws_id, sid, None);
    }

    /// `live_override` = 重启补判从 `session.history` 重建的摘要；None = 用内存 digest
    fn start_judge_inner(
        &self,
        host: &AgentHost,
        dir: &Path,
        ws_id: &str,
        sid: &str,
        live_override: Option<Live>,
    ) {
        let sessions = read_sessions(dir);
        let Some(entry) = sessions.values().find(|s| s.session_id == sid).cloned() else {
            return;
        };
        let now = now_ms();
        if entry
            .last_judge_at
            .is_some_and(|at| now - at < JUDGE_COOLDOWN_MS)
        {
            return;
        }
        if self.judge_pending.lock().unwrap().len() >= MAX_PENDING_JUDGES {
            crate::hlog!("[bbc-evolution] 判定轮排队已满，本次收口不判（{ws_id}）");
            return;
        }
        let issues = workers::read_issues(dir);
        let Some(issue) = issues
            .iter()
            .find(|i| i["id"].as_str() == Some(entry.issue_id.as_str()))
        else {
            return;
        };
        // 终态不再判（卡不会再动）
        if is_terminal(issue["stage"].as_str().unwrap_or("")) {
            return;
        }
        let live = match live_override {
            Some(l) => l,
            None => self.digest.take(sid),
        };
        // 空回合（没工具、没正文、没错）不值得起一次模型调用
        if live.pairs.is_empty() && live.final_text.trim().is_empty() && live.errors.is_empty() {
            return;
        }
        let input = judge_input(issue, &live, &progress_tail(dir, &entry.issue_id));
        // `exec.start` 的 workspace 决定状态目录（`{evolution}/projects/<ws-id>`，由
        // 登记表反查）——必须传**项目根**，不能传项目状态目录。判定轮不写文件，
        // worktree 被清理也不影响它
        let workspace = {
            let p = self.store.get(ws_id);
            match p {
                Some(p) if !p.workspace_path.trim().is_empty() => p.workspace_path,
                _ => return,
            }
        };
        let run_id = new_id("j");
        let rep = host.request(
            "exec.start",
            json!({
                "runId": run_id,
                "taskId": format!("judge-{}", entry.issue_id),
                "workspace": workspace,
                "text": input.to_string(),
                "maxSteps": 1,
                "maxMinutes": JUDGE_MINUTES,
            }),
        );
        match rep {
            Ok(v) if v["type"] != "error" => {
                self.judge_pending.lock().unwrap().push((
                    ws_id.to_string(),
                    entry.issue_id.clone(),
                    run_id.clone(),
                    now,
                ));
                let mut e = entry.clone();
                e.last_judge_at = Some(now);
                e.updated_at = now;
                let mut map = sessions;
                map.insert(e.issue_id.clone(), e);
                let _ = write_sessions(dir, &map);
                crate::hlog!(
                    "[bbc-evolution] 事项 {} 判定轮已起（{run_id}）",
                    entry.issue_id
                );
                // D57 v8 §4.1：判定轮已起——推一次项目变更，前端出「评估中」
                if let Some(p) = self.store.get(ws_id) {
                    self.project_changed(&p);
                }
            }
            other => crate::hlog!(
                "[bbc-evolution] 事项 {} 判定轮起不来：{:?}",
                entry.issue_id,
                other
            ),
        }
    }

    /// 重启/丢消息后的补判（2026-12-28 真机：重启后 digest 与 judge_pending 都清空，
    /// 已收口但没判成的事项就永久停住——不派发、不注入、也不再起判定轮）。
    ///
    /// 补判判据（[`should_recover`]）：
    /// ① 会话在 `lastJudgeAt` 之后又有活动（那次回合的收口事件丢了）→ 必补；
    /// ② 上次判定没给出结论（progress 尾部是兜底行）且没超重试上限 → 重判。
    /// 摘要从 RT `session.history` 重建（内存 digest 已随重启丢掉）。
    pub(crate) fn recover_pending_judges(&self, host: &AgentHost) {
        let mut cands: Vec<(String, PathBuf, String, String)> = Vec::new();
        for p in self.store.all() {
            if !p.enabled {
                continue;
            }
            let Some(dir) = self.store.project_dir_of(&p.workspace_id) else {
                continue;
            };
            let map = read_sessions(&dir);
            if map.is_empty() {
                continue;
            }
            let issues = workers::read_issues(&dir);
            if issues.is_empty() {
                continue;
            }
            let pending = self.judge_pending.lock().unwrap();
            for (issue_id, e) in &map {
                if e.session_id.is_empty() || self.digest.is_idle(&e.session_id) {
                    continue;
                }
                if pending
                    .iter()
                    .any(|(w, i, _, _)| w == &p.workspace_id && i == issue_id)
                {
                    continue;
                }
                let Some(card) = issues
                    .iter()
                    .find(|c| c["id"].as_str() == Some(issue_id.as_str()))
                else {
                    continue;
                };
                if is_terminal(card["stage"].as_str().unwrap_or("")) {
                    continue;
                }
                cands.push((
                    p.workspace_id.clone(),
                    dir.clone(),
                    issue_id.clone(),
                    e.session_id.clone(),
                ));
            }
        }
        if cands.is_empty() {
            return;
        }
        // 只在真有候选时拉一次 RT 会话表（camelCase 原样）——按 id 拿 status / updatedAt
        let rows = host.list_all_sessions_raw();
        if rows.is_empty() {
            return;
        }
        let mut state: HashMap<String, (String, i64)> = HashMap::new();
        for it in &rows {
            let Some(id) = it["id"].as_str() else {
                continue;
            };
            let status = it["status"].as_str().unwrap_or("").to_string();
            let updated = it["updatedAt"]
                .as_i64()
                .or_else(|| it["updated_at"].as_i64())
                .unwrap_or(0);
            state.insert(id.to_string(), (status, updated));
        }
        let now = now_ms();
        for (ws_id, dir, issue_id, sid) in cands {
            let Some((status, updated_at)) = state.get(&sid) else {
                continue;
            };
            // 只在 RT 里 idle 的会话上补判（跑着的不抢）
            if status != "idle" {
                continue;
            }
            let Some(entry) = read_sessions(&dir).get(&issue_id).cloned() else {
                continue;
            };
            let streak = fallback_streak(&dir, &issue_id);
            if !should_recover(entry.last_judge_at, *updated_at, streak, now) {
                continue;
            }
            let Some(live) = live_from_history(host, &sid) else {
                continue;
            };
            crate::hlog!(
                "[bbc-evolution] 事项 {issue_id} 补判（上次判定={:?} 会话 updated={updated_at} 兜底 streak={streak}）",
                entry.last_judge_at
            );
            self.start_judge_inner(host, &dir, &ws_id, &sid, Some(live));
        }
    }

    /// 消费判定产出：校验 → 回填卡 → 写一行进展；不合法整条丢弃 + 兜底行（§4.4）
    pub(crate) fn consume_judges(&self, projects: &[(String, PathBuf)]) {
        let pending: Vec<(String, String, String, i64)> =
            std::mem::take(&mut *self.judge_pending.lock().unwrap());
        if pending.is_empty() {
            return;
        }
        let mut still = Vec::new();
        let mut touched: Vec<String> = Vec::new();
        for (ws_id, issue_id, run_id, started) in pending {
            let Some((_, dir)) = projects.iter().find(|(w, _)| *w == ws_id) else {
                continue;
            };
            if !touched.iter().any(|w| w == &ws_id) {
                touched.push(ws_id.clone());
            }
            let path = judge_dir(dir).join(format!("{run_id}.json"));
            let Ok(raw) = std::fs::read_to_string(&path) else {
                // 还没落盘：留到下一 tick（判定轮可能还在跑）；超过预算还没产出就丢弃
                // 并写一行兜底——不然「评估中」会永远挂着，pending 槽位也被占死
                if now_ms() - started > JUDGE_TIMEOUT_MS {
                    append_progress(dir, &issue_id, &fallback_progress("判定轮超时未产出"));
                } else {
                    still.push((ws_id, issue_id, run_id, started));
                }
                continue;
            };
            let out: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
            let _ = std::fs::remove_file(&path);
            let ok = out["ok"].as_bool().unwrap_or(false);
            let text = out["text"].as_str().unwrap_or("");
            let reason = out["reason"].as_str().unwrap_or("").to_string();
            let issues = workers::read_issues(dir);
            let card = issues
                .iter()
                .find(|i| i["id"].as_str() == Some(issue_id.as_str()))
                .cloned();
            // §4.4 兑底：只追一行进展卡不动；v8 §2 ③ 连败两次 → 叫负责人换路线
            let fallback = |why: &str| {
                append_progress(dir, &issue_id, &fallback_progress(why));
                if let Some(card) = card.as_ref() {
                    if fallback_streak(dir, &issue_id) == 2 {
                        let msg = notify::notice_text(notify::KIND_FAILED, card, "", why, &[], &[]);
                        if let Err(e) =
                            notify::enqueue(dir, notify::KIND_FAILED, &issue_id, &msg, now_ms())
                        {
                            crate::hlog!("[bbc-evolution] 事项 {issue_id} 动态入队失败：{e}");
                        }
                    }
                }
            };
            if !ok {
                fallback(&reason);
                continue;
            }
            let verdict = match parse_verdict(text) {
                Ok(v) => v,
                Err(e) => {
                    fallback(&e);
                    continue;
                }
            };
            let Some(issue) = card.as_ref() else {
                continue;
            };
            // 校验不过就整条丢弃（不写半截）
            match apply(issue, &verdict, now_ms()) {
                Ok(mut next) => {
                    // 2026-12-28：等用户决定必须配一张决策卡（decisions/ 里 status=pending 且 issueId 命中）——
                    // 只写 runState=waiting_decision 不给卡时，用户只看到「等你决定」却看不到要决定什么
                    // → 2026-12-29 起停在等人 + 叫助手补卡（不自动续跑）；反方向（卡还在 pending 却把
                    // waiting_decision 改走）同样拉回
                    let (gate_note, needs_card) =
                        apply_decision_gate(&mut next, has_pending_decision(dir, &issue_id));
                    match workers::write_issue(dir, &next) {
                        Ok(()) => {
                            let mut line = if verdict.progress.trim().is_empty() {
                                format!(
                                    "判定：阶段 {}，下一步 {}",
                                    next["stage"].as_str().unwrap_or(""),
                                    next["nextStep"].as_str().unwrap_or("")
                                )
                            } else {
                                verdict.progress.clone()
                            };
                            if !gate_note.is_empty() {
                                line.push_str(&gate_note);
                            }
                            append_progress(dir, &issue_id, &line);
                            // 缺卡 → 叫助手补卡（可见轮：对话流里用户能看到助手在补什么）
                            // D61：等用户的信号优先于收尾/里程碑——同事项只留最新（notify 状态机），
                            // 缺卡入队后不再另发 route_kind 那条，免得把它挤掉
                            if needs_card {
                                let from = issue["stage"].as_str().unwrap_or("");
                                let msg = notify::notice_text(
                                    notify::KIND_NEEDS_CARD,
                                    &next,
                                    from,
                                    "",
                                    &[],
                                    &[],
                                );
                                if let Err(e) = notify::enqueue(
                                    dir,
                                    notify::KIND_NEEDS_CARD,
                                    &issue_id,
                                    &msg,
                                    now_ms(),
                                ) {
                                    crate::hlog!(
                                        "[bbc-evolution] 事项 {issue_id} 缺卡通知入队失败：{e}"
                                    );
                                }
                            }
                            // D61 B3（2026-12-29）入队路由：刚收尾按「人在等」（askedInChat，
                            // 对话来源必入队；自主/巡检来源成功收尾不进对话流）；刚卡住 = 偏差
                            // 恒入队；阶段跃迁 → 里程碑（仅跃迁）。同阶段再判不入队（幂等）
                            if !needs_card {
                                if let Some(kind) = notify::route_kind(issue, &next) {
                                    let from = issue["stage"].as_str().unwrap_or("");
                                    let artifacts = notify::collect_artifacts(dir, &next);
                                    let msg = notify::notice_text(
                                        kind,
                                        &next,
                                        from,
                                        "",
                                        &verdict.evidence,
                                        &artifacts,
                                    );
                                    if let Err(e) =
                                        notify::enqueue(dir, kind, &issue_id, &msg, now_ms())
                                    {
                                        crate::hlog!(
                                            "[bbc-evolution] 事项 {issue_id} 动态入队失败：{e}"
                                        );
                                    }
                                }
                            }
                        }
                        Err(e) => fallback(&e),
                    };
                }
                Err(e) => fallback(&e),
            }
        }
        if !still.is_empty() {
            self.judge_pending.lock().unwrap().extend(still);
        }
        // D57 v8 §4.1（可见性）：回填完推一次项目变更——前端把「评估中」收回、卡面刷新
        for ws in touched {
            if let Some(p) = self.store.get(&ws) {
                self.project_changed(&p);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card() -> Value {
        json!({
            "id": "I-007",
            "title": "登录超时",
            "stage": "implementing",
            "runState": "running",
            "outcome": "none",
            "nextStep": "把 A/B 两个调用点改成异步",
            "summary": "调查完成",
            "requirements": [{"text": "登录不再 5s 超时"}],
            "plan": {"steps": [{"id": "s1", "title": "定位调用点", "status": "done"}]},
        })
    }

    fn verdict(stage: &str, run: &str, outcome: &str) -> Verdict {
        Verdict {
            stage: stage.into(),
            run_state: run.into(),
            outcome: outcome.into(),
            next_step: String::new(),
            summary: String::new(),
            progress: String::new(),
            evidence: Vec::new(),
        }
    }

    #[test]
    fn parse_reads_whitelisted_keys_only_and_ignores_extras() {
        let v = parse_verdict(
            r#"{"stage":"verifying","runState":"idle","outcome":"none",
                "nextStep":"跑一遍 e2e","summary":"改完了","progress":"改了 2 个文件",
                "requirements":["被忽略"],"autoState":"confirm"}"#,
        )
        .unwrap();
        assert_eq!(v.stage, "verifying");
        assert_eq!(v.next_step, "跑一遍 e2e");
        // D61：没写 evidence → 空（缺省允许）
        assert!(v.evidence.is_empty());
    }

    /// D61 A6（2026-12-29）：判定输出可选 evidence（数组）；单条字符串也客错收下
    #[test]
    fn parse_collects_optional_evidence() {
        let v = parse_verdict(
            r#"{"stage":"done","runState":"done","outcome":"completed",
                "nextStep":"","summary":"登录改完","progress":"",
                "evidence":["src/auth.rs:42","cargo test 214 passed"]}"#,
        )
        .unwrap();
        assert_eq!(
            v.evidence,
            vec![
                "src/auth.rs:42".to_string(),
                "cargo test 214 passed".to_string()
            ]
        );
        let single = parse_verdict(r#"{"stage":"done","evidence":"src/main.rs:7"}"#).unwrap();
        assert_eq!(single.evidence, vec!["src/main.rs:7".to_string()]);
        let wrong = parse_verdict(r#"{"stage":"done","evidence":42}"#).unwrap();
        assert!(wrong.evidence.is_empty());
    }

    #[test]
    fn parse_rejects_garbage() {
        assert!(parse_verdict("我觉得做完了").is_err());
        assert!(parse_verdict("{}").is_err());
    }

    #[test]
    fn apply_keeps_untouched_fields() {
        let out = apply(&card(), &verdict("verifying", "idle", ""), 999).unwrap();
        assert_eq!(out["stage"], "verifying");
        assert_eq!(out["outcome"], "none");
        // nextStep 原样保留，requirements/plan 不碰
        assert_eq!(out["nextStep"], "把 A/B 两个调用点改成异步");
        assert_eq!(out["requirements"][0]["text"], "登录不再 5s 超时");
        assert_eq!(out["plan"]["steps"][0]["title"], "定位调用点");
        assert_eq!(out["updatedAt"], 999);
    }

    #[test]
    fn apply_drops_illegal_verdicts_whole() {
        // done 但 outcome 不是三种完成态 → 整条丢弃（验收 ⑬）
        assert!(apply(&card(), &verdict("done", "done", "partial"), 1).is_err());
        // 取值域外
        assert!(apply(&card(), &verdict("finished", "idle", "none"), 1).is_err());
        // 非终态且没 nextStep（卡上原本有 → 可用；这里把原值抹掉模拟缺失）
        let mut bare = card();
        bare["nextStep"] = json!("");
        assert!(apply(&bare, &verdict("implementing", "idle", "none"), 1).is_err());
    }

    /// 2026-12-28：壳侧白名单必须与 RT `bbrt-project/src/issue.rs` 的常量逐字一致——
    /// 判定提示词教的是 RT 的取值（waiting_decision / diagnosed），旧壳表是另一套
    /// （waiting_for_decision / in_review…）→ 判定整条被丢、卡面永远不动。
    #[test]
    fn whitelist_matches_rt_issue_constants() {
        let stages = [
            "received",
            "investigating",
            "diagnosed",
            "planning",
            "reviewing",
            "ready",
            "implementing",
            "verifying",
            "accepted",
            "done",
            "cancelled",
            "paused",
        ];
        let run_states = [
            "idle",
            "queued",
            "running",
            "waiting_dependency",
            "waiting_decision",
            "blocked",
            "paused",
            "ended",
            "unknown",
        ];
        let outcomes = [
            "none",
            "confirmed",
            "not_reproduced",
            "no_change_needed",
            "completed",
            "partial",
            "failed",
            "verify_failed",
            "verified",
            "needs_human",
            "unknown",
        ];
        assert_eq!(STAGES, &stages[..]);
        assert_eq!(RUN_STATES, &run_states[..]);
        assert_eq!(OUTCOMES, &outcomes[..]);
        assert_eq!(
            DONE_OUTCOMES,
            &["completed", "verified", "no_change_needed"][..]
        );
        assert_eq!(TERMINAL, &["done", "cancelled"][..]);
        // 2026-12-28 真机撞过的两个值：等待拍板的 waiting_decision、已定位的 diagnosed
        assert!(apply(
            &card(),
            &verdict("diagnosed", "waiting_decision", "confirmed"),
            1
        )
        .is_ok());
    }

    #[test]
    fn pending_decision_gate_reads_decisions_dir() {
        let dir = std::env::temp_dir().join(format!("bbc-judge-pdg-{}", new_id("t")));
        std::fs::create_dir_all(dir.join("decisions")).unwrap();
        std::fs::write(
            dir.join("decisions/D-001.json"),
            json!({"id":"D-001","status":"resolved","issueId":"I-007"}).to_string(),
        )
        .unwrap();
        assert!(!has_pending_decision(&dir, "I-007"));
        std::fs::write(
            dir.join("decisions/D-002.json"),
            json!({"id":"D-002","status":"pending","issueId":"I-007"}).to_string(),
        )
        .unwrap();
        assert!(has_pending_decision(&dir, "I-007"));
        assert!(!has_pending_decision(&dir, "I-008"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 2026-12-29：卡还在 pending → 判定不能把 waiting_decision 改走（事项会话自己
    /// project_decision_request 建的卡，判定说 idle 就把它抹平了）；没卡却说要等用户 →
    /// 停在等人并叫助手补卡（不再退回 idle 自动续跑）
    #[test]
    fn decision_gate_keeps_state_in_sync_with_pending_card() {
        // waiting_decision 无卡 → 仍停在等人 + 要补卡
        let mut c = json!({"runState": "waiting_decision"});
        let (note, needs_card) = apply_decision_gate(&mut c, false);
        assert_eq!(c["runState"], json!("waiting_decision"));
        assert!(needs_card, "没有卡要叫助手补");
        assert!(note.contains("补卡"), "{note}");
        // 判定说 idle 但卡还在 pending → 拉回 waiting_decision，不算缺卡
        let mut c = json!({"runState": "idle"});
        let (note, needs_card) = apply_decision_gate(&mut c, true);
        assert_eq!(c["runState"], json!("waiting_decision"));
        assert!(!needs_card && note.is_empty());
        // 一致的两态原样不动
        let mut c = json!({"runState": "waiting_decision"});
        assert_eq!(apply_decision_gate(&mut c, true), (String::new(), false));
        assert_eq!(c["runState"], json!("waiting_decision"));
        let mut c = json!({"runState": "running"});
        assert_eq!(apply_decision_gate(&mut c, false), (String::new(), false));
        assert_eq!(c["runState"], json!("running"));
    }

    #[test]
    fn should_recover_covers_lost_close_and_rejected_judge() {
        let now = 1_000_000;
        // 从没判过 + 会话有活动 → 补
        assert!(should_recover(None, 10, 0, now));
        // 刚起过判定（冷却内）→ 不补
        assert!(!should_recover(Some(now - 1_000), 10, 0, now));
        // 会话在 lastJudgeAt 之后又有活动（收口事件丢了）→ 补
        assert!(should_recover(Some(now - 120_000), now - 60_000, 0, now));
        // 判过了、没新活动、也没兜底 → 不补
        assert!(!should_recover(Some(now - 120_000), now - 180_000, 0, now));
        // 上次判定被拒（兜底行）且没超上限 → 重判
        assert!(should_recover(Some(now - 120_000), now - 180_000, 1, now));
        // 兜底到上限 → 不补（等新回合收口重置）
        assert!(!should_recover(
            Some(now - 120_000),
            now - 180_000,
            RECOVER_MAX_FAIL_STREAK,
            now
        ));
    }

    #[test]
    fn apply_refuses_to_push_a_terminal_card() {
        let mut done = card();
        done["stage"] = json!("done");
        done["outcome"] = json!("completed");
        assert!(apply(&done, &verdict("implementing", "running", "none"), 1).is_err());
    }

    #[test]
    fn digest_pairs_calls_with_results() {
        let book = DigestBook::new();
        book.on_tool_call("sess_a", "edit_file", r#"{"path":"a.rs"}"#);
        book.on_tool_result("sess_a", "edit_file", true, "已替换 1 处");
        book.on_tool_call("sess_a", "run_command", r#"{"cmd":"go test"}"#);
        book.on_tool_result("sess_a", "run_command", false, "FAILED");
        book.on_delta("sess_a", "text", "跑完测试，");
        book.on_delta("sess_a", "text", "两个失败。");
        let live = book.take("sess_a");
        assert_eq!(live.pairs.len(), 2);
        assert!(live.pairs[0].ok);
        assert!(!live.pairs[1].ok);
        assert_eq!(live.pairs[1].excerpt, "FAILED");
        // take 清空窗口
        assert!(book.take("sess_a").pairs.is_empty());
    }

    #[test]
    fn state_block_matches_the_documented_shape() {
        let card = card();
        let out = state_block(&card, &["第 3 步完成：定位到 fs.rs:580".into()]);
        assert!(out.starts_with("[事项状态] I-007 · 阶段：实施中"));
        assert!(out.contains("下一步：把 A/B 两个调用点改成异步"));
        assert!(out.contains("- 第 3 步完成：定位到 fs.rs:580"));
    }

    #[test]
    fn injected_step_tracks_what_was_sent() {
        // §4.5 的幂等键：`injectedStep` 记已下发的 nextStep，同一句不重复注入
        let card = card();
        let mut e = IssueSession::default();
        let step = card["nextStep"].as_str().unwrap();
        assert!(e.injected_step.is_empty());
        e.injected_step = step.to_string();
        assert_eq!(e.injected_step, "把 A/B 两个调用点改成异步");
        // 内容变了（nextStep 改一句）就不相等 → 会再下发
        assert_ne!(e.injected_step, "跑一遍 e2e");
    }

    #[test]
    fn sessions_json_roundtrips() {
        let dir = std::env::temp_dir().join(format!("bbc-judge-{}", new_id("t")));
        std::fs::create_dir_all(&dir).unwrap();
        let mut map = HashMap::new();
        map.insert(
            "I-007".to_string(),
            IssueSession {
                issue_id: "I-007".into(),
                session_id: "sess_1".into(),
                last_judge_at: Some(3),
                created_at: 1,
                ..Default::default()
            },
        );
        write_sessions(&dir, &map).unwrap();
        let back = read_sessions(&dir);
        assert_eq!(back["I-007"].session_id, "sess_1");
        assert_eq!(back["I-007"].last_judge_at, Some(3));
        assert_eq!(session_of(&back, "sess_1").unwrap().issue_id, "I-007");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 2026-12-25：事项会话收口后找项目目录必须走 `{user_dir}/evolution/projects/<ws-id>`——
    /// 旧实现直接 read_dir(user_dir) 找不到任何项目，判定器从未起过（卡一直停在旧文字）。
    /// 本用例锁住目录层级（写一个不存在的层级就红）
    #[test]
    fn project_dir_of_session_looks_under_evolution_projects() {
        let root = std::env::temp_dir().join(format!("bbc-judge-pd-{}", new_id("t")));
        let pdir = root.join("evolution/projects/ws-9");
        std::fs::create_dir_all(&pdir).unwrap();
        std::fs::write(pdir.join("project.json"), "{}").unwrap();
        let mut map = HashMap::new();
        map.insert(
            "I-009".to_string(),
            IssueSession {
                issue_id: "I-009".into(),
                session_id: "sess_9".into(),
                created_at: 1,
                ..Default::default()
            },
        );
        write_sessions(&pdir, &map).unwrap();
        // 顶层的 evolution 目录本身带 project.json 时也不该误认（旧实现就是这个症状）
        std::fs::write(root.join("evolution/project.json"), "{}").unwrap();
        let got = project_dir_of_session(&root, "sess_9").expect("应找到 ws-9");
        assert_eq!(got.1, "ws-9");
        assert_eq!(got.0, pdir);
        assert!(project_dir_of_session(&root, "sess-unknown").is_none());
        let _ = std::fs::remove_dir_all(&root);
    }
}
