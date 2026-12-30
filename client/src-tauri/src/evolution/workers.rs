//! D57 v5 任务队列与 Worker 执行（壳侧，契约 §1/§3/§4/§7/§9）。
//!
//! 分工（契约 §1）：RT 写 `issues.json` / `tasks.jsonl` / `progress/<runId>.jsonl` /
//! `results/<taskId>.json`（「是什么/做到哪」）；壳写 `claims.json` / `events.jsonl` /
//! `inbox.jsonl`（「谁在跑/何时丢」）。**互不改对方的文件**。
//!
//! 每轮 tick：
//! 1. 心跳推进活着的 claim（`heartbeatAt = now`）；
//! 2. 消费 `results/*.json`（对应 claim 置 done/failed、写 events、文件改名 `.consumed`）；
//! 3. 会话对账 + 判丢：worker 会话不存在/已结束却没写结果（§15，不等 60s TTL）或
//!    `now - heartbeatAt > 60s` —— `attempt < 2` 且 scope 为 `readonly`/`design` 则
//!    `state=lost`（可重新领取），否则 `state=failed`；
//! 4. 领取：按契约 §7 六条规则选一个任务 → 写 claim → 起 worker 会话（auto-edit）
//!    → 发任务书首条消息；并发上限 `scheduler.json` 的 `maxWorkers`（缺省 3、封顶 6）；
//!    `scope=isolated-worktree` 在派发前先代建隔离工作树（§12）。
//! 5. 定时汇报（§11）：`followups.json` 里到点且未触发的登记 → 与任务结果同一条轻回合通道。
//!
//! 与 v3/v4 能力的关系：worker 会话**不**进 `Runtime::sessions` 旁路（不进常驻会话、
//! 不触发 evolution 轮收口），只在 claim 里记 sessionId，靠轮询判活；常驻协调者
//! （`resident_session_id`）、轻回合、巡检、实施轮一律不动。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::agent_bridge::AgentHost;
use crate::schedule::write_atomic;

use super::store::{EvolutionProject, SchedulerConfig, DEFAULT_MAX_WORKERS};
use super::{now_ms, truncate_chars, Runtime};

// ── 常量 ────────────────────────────────────────────────────────────────────

/// 租约：`now - heartbeatAt > TTL` 判 lost（契约 §7）
pub const CLAIM_TTL_MS: i64 = 60_000;
/// 租约可重排的 attempt 上限（attempt < 此值才重排）
pub const REQUEUE_MAX_ATTEMPT: u32 = 2;
/// 壳侧并发封顶（`maxWorkers` 再大也压到这里）
pub const MAX_WORKERS_CAP: u32 = 6;
/// 领取保护窗（契约 §15）：`leasedAt` 距今小于此值的 claim 不判「会话不存在/已结束」——
/// worker 执行体从 `exec.start` 到出现在 `exec.list` 快照之间有窗口，否则刚领就判丢
pub const LEASE_GRACE_MS: i64 = 5_000;
/// worker 执行体步数上限（D57 v6 §5：executor 自己的预算，与任务 maxMinutes 并列）。
/// 2026-12-28：30 → 60——只读自查类任务实测 30 步几乎必撞上限（T-067-2 连撞四次 partial），
/// 撞了还要重新排队再撞，任务永远完不成、上层还得自己接手干
pub const WORKER_MAX_STEPS: u32 = 60;
/// `project_worker_recent` 缺省条数（契约 §9）
pub const RECENT_DEFAULT: usize = 5;

const TASKS_FILE: &str = "tasks.jsonl";
const ISSUES_FILE: &str = "issues.json";
const CLAIMS_FILE: &str = "claims.json";
const EVENTS_FILE: &str = "events.jsonl";
/// RT 写的事项时间线（状态流转/要求/任务/决策；壳只读）
const TIMELINE_FILE: &str = "timeline.jsonl";
const INBOX_FILE: &str = "inbox.jsonl";
const PROGRESS_DIR: &str = "progress";
const RESULTS_DIR: &str = "results";
const FOLLOWUPS_FILE: &str = "followups.json";
const FOLLOWUPS_FIRED_FILE: &str = "followups-fired.json";
/// 隔离工作树根：`{userDir}/evolution/worktrees`（契约 §12）
const WORKTREES_DIR: &str = "worktrees";

// ── 数据模型（契约 §3/§4） ──────────────────────────────────────────────────

/// 任务定义（`tasks.jsonl`，RT 写；同 id 后者覆盖前者）
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Task {
    pub id: String,
    pub issue_id: String,
    /// investigate|design|implement|verify|review|research
    pub kind: String,
    pub goal: String,
    /// readonly|workspace|isolated-worktree
    pub scope: String,
    pub acceptance: String,
    /// high|normal|low
    pub priority: String,
    pub depends_on: Vec<String>,
    pub rev: i64,
    /// queued|done|failed|cancelled（定义层；非 queued 不再领取）
    pub status: String,
    pub max_minutes: u32,
    pub created_at: i64,
}

/// 领取记录（`claims.json`，壳写）
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Claim {
    pub task_id: String,
    pub run_id: String,
    pub session_id: String,
    pub worker: String,
    pub attempt: u32,
    pub leased_at: i64,
    pub heartbeat_at: i64,
    /// running|done|failed|cancelled|lost
    pub state: String,
    pub ended_at: Option<i64>,
    pub error: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Claims {
    pub version: u32,
    /// taskId → Claim
    pub claims: HashMap<String, Claim>,
}

impl Default for Claims {
    fn default() -> Self {
        Self {
            version: 1,
            claims: HashMap::new(),
        }
    }
}

/// v5 §7：任务收口的轻回合首条消息——助手据此推进事项、建后续任务或问用户
fn worker_report_text(ws_id: &str, lines: &[String]) -> String {
    format!(
        "【任务结果】项目 {ws_id} 有任务已收口：\n{}\n\n请消化：先用 project_snapshot 对齐事项与任务现状；摘要不够就用 project_task_result 读完整结论/证据/产物；然后 project_issue_update 推进事项的 stage/outcome/nextStep（阶段推到 done 需要 outcome 为 completed / verified / no_change_needed——worker 报完成你就可以推进，不必再安排一道验证；要验证是你按事情性质自己决定的）。需要下一步就用 project_task_create 建后续任务，或者建决策问用户。最后用不超过 300 字向用户汇报（讲场景与机制，不讲代码）。这是轻回合：不要调 evolution_finish_round，汇报完即结束。",
        lines.join("\n")
    )
}

/// `events.jsonl` 一行（壳写，RT 读）
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ProjectEvent {
    pub at: i64,
    /// task.leased|task.done|task.failed|task.lost|issue.paused|issue.resumed|worker.note
    pub kind: String,
    pub ws_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub text: String,
}

pub(crate) fn event(now: i64, kind: &str, ws_id: &str, text: String) -> ProjectEvent {
    ProjectEvent {
        at: now,
        kind: kind.into(),
        ws_id: ws_id.into(),
        text,
        ..Default::default()
    }
}

fn task_event(
    now: i64,
    kind: &str,
    ws_id: &str,
    t: &Task,
    run_id: &str,
    text: String,
) -> ProjectEvent {
    ProjectEvent {
        at: now,
        kind: kind.into(),
        ws_id: ws_id.into(),
        issue_id: Some(t.issue_id.clone()).filter(|s| !s.is_empty()),
        task_id: Some(t.id.clone()),
        run_id: Some(run_id.to_string()),
        text,
    }
}

// ── 文件读写（原子写 / 追加写） ─────────────────────────────────────────────

pub fn project_file(dir: &Path, name: &str) -> PathBuf {
    dir.join(name)
}

/// `tasks.jsonl`（同 id 后者覆盖前者）
pub fn read_tasks(dir: &Path) -> Vec<Task> {
    let raw = fs::read_to_string(project_file(dir, TASKS_FILE)).unwrap_or_default();
    let mut order: Vec<String> = Vec::new();
    let mut by_id: HashMap<String, Task> = HashMap::new();
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(t) = serde_json::from_str::<Task>(line) else {
            continue;
        };
        if t.id.is_empty() {
            continue;
        }
        if !by_id.contains_key(&t.id) {
            order.push(t.id.clone());
        }
        by_id.insert(t.id.clone(), t);
    }
    order
        .into_iter()
        .filter_map(|id| by_id.remove(&id))
        .collect()
}

/// `issues.json`（RT 写；壳只读，字段原样保留给前端）
pub fn read_issues(dir: &Path) -> Vec<Value> {
    fs::read_to_string(project_file(dir, ISSUES_FILE))
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
}

/// `issues.json` 按 id 回填一张卡（**只给判定器回填用**，D57 v7 §4.4）。
///
/// RT 仍然拥有这张文件的语义（schema、校验、其它字段）；壳只把已经过
/// `judge::apply` 五字段白名单校验的那张卡换回去，其余卡原样保留。
pub fn write_issue(dir: &Path, card: &Value) -> Result<(), String> {
    let id = card["id"].as_str().unwrap_or("");
    if id.is_empty() {
        return Err("事项缺 id".into());
    }
    let mut all = read_issues(dir);
    let Some(slot) = all.iter_mut().find(|i| i["id"].as_str() == Some(id)) else {
        return Err(format!("事项 {id} 不存在"));
    };
    *slot = card.clone();
    write_atomic(
        &project_file(dir, ISSUES_FILE),
        &serde_json::to_string_pretty(&all).unwrap_or_else(|_| "[]".into()),
    )
}

/// issueId → runState（缺失即「事项不存在」，契约 §7 规则 2 直接拒）
pub fn issue_run_states(dir: &Path) -> HashMap<String, String> {
    read_issues(dir)
        .iter()
        .filter_map(|i| {
            Some((
                i["id"].as_str()?.to_string(),
                i["runState"].as_str().unwrap_or("").to_string(),
            ))
        })
        .collect()
}

/// D57 v7：把事项的 `runState` 与任务/领取记录对齐（返回是否有改动）。
///
/// 之前只有「建任务 → queued」与「取消任务 → idle」两个写点，于是任务跑起来不变成
/// running、跑完也不归位，卡片会永远显示「排队中」——用户看到的就是「什么也没在做」。
/// 只派生下面四个“机械态”：running（有执行体）/ queued（有待领任务）/ idle（都没了，
/// 还有下一步可做）/ ended（终态）；`paused`、`waiting_decision`、`blocked` 是有人
/// 显式拍的，一律不碰。
pub fn sync_issue_run_states(
    dir: &Path,
    tasks: &[Task],
    claims: &Claims,
    active_issues: &std::collections::HashSet<String>,
) -> bool {
    let mut issues = read_issues(dir);
    if issues.is_empty() {
        return false;
    }
    let now = now_ms();
    let mut changed = false;
    for card in issues.iter_mut() {
        let Some(id) = card["id"].as_str().map(str::to_string) else {
            continue;
        };
        let cur = card["runState"].as_str().unwrap_or("");
        if matches!(cur, "paused" | "waiting_decision" | "blocked" | "waiting_dependency") {
            continue;
        }
        let stage = card["stage"].as_str().unwrap_or("");
        let terminal = matches!(stage, "done" | "cancelled");
        let mine: Vec<&Task> = tasks.iter().filter(|t| t.issue_id == id).collect();
        let running = active_issues.contains(&id)
            || mine.iter().any(|t| {
                claims
                    .claims
                    .get(&t.id)
                    .is_some_and(|c| c.state == "running")
            });
        let queued = mine.iter().any(|t| {
            t.status == "queued"
                && !claims.claims.get(&t.id).is_some_and(|c| {
                    matches!(c.state.as_str(), "running" | "failed" | "cancelled")
                })
        });
        let next = if terminal {
            "ended"
        } else if running {
            "running"
        } else if queued {
            "queued"
        } else {
            "idle"
        };
        if cur == next {
            continue;
        }
        card["runState"] = json!(next);
        card["updatedAt"] = json!(now);
        changed = true;
    }
    if changed {
        let raw = serde_json::to_string_pretty(&Value::Array(issues)).unwrap_or_else(|_| "[]".into());
        let _ = write_atomic(&project_file(dir, ISSUES_FILE), &raw);
    }
    changed
}

/// 2026-12-28（单通道）：该事项已有事项会话（sessions.json 有 sessionId）→ 它上面
/// 残留的 worker 任务作废（claim 置 cancelled + 写一条 task.cancelled），不再被领取。
/// 同一件事两条通道会重复干活（I-067 实证：事项会话 169 步自查 + 两条 worker 任务做
/// 同一件事）。正在跑的不打断；已完/已停的跳过。
fn retire_session_issue_tasks(
    ws_id: &str,
    tasks: &[Task],
    claims: &mut Claims,
    session_issues: &std::collections::HashSet<String>,
    now: i64,
) -> Vec<ProjectEvent> {
    let mut out = Vec::new();
    for t in tasks {
        if t.status != "queued" || t.issue_id.is_empty() || !session_issues.contains(&t.issue_id) {
            continue;
        }
        let prev = claims.claims.get(&t.id).map(|c| c.state.clone()).unwrap_or_default();
        if matches!(prev.as_str(), "running" | "done" | "failed" | "cancelled") {
            continue;
        }
        let c = claims.claims.entry(t.id.clone()).or_insert_with(|| Claim {
            task_id: t.id.clone(),
            state: "cancelled".into(),
            ..Default::default()
        });
        c.state = "cancelled".into();
        c.ended_at = Some(now);
        c.error = "事项已由事项会话推进，任务作废（不再领取）".into();
        out.push(task_event(
            now,
            "task.cancelled",
            ws_id,
            t,
            &c.run_id.clone(),
            format!(
                "{} 作废：事项 {} 已由事项会话推进（一事项一通道）",
                t.id, t.issue_id
            ),
        ));
    }
    out
}

pub fn read_claims(dir: &Path) -> Claims {
    fs::read_to_string(project_file(dir, CLAIMS_FILE))
        .ok()
        .and_then(|raw| serde_json::from_str::<Claims>(&raw).ok())
        .unwrap_or_default()
}

pub fn write_claims(dir: &Path, claims: &Claims) -> Result<(), String> {
    let mut c = claims.clone();
    c.version = 1;
    let raw = serde_json::to_string_pretty(&c).unwrap_or_else(|_| "{}".into());
    write_atomic(&project_file(dir, CLAIMS_FILE), &raw)
}

fn append_line(path: &Path, line: &str) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{line}");
    }
}

/// `events.jsonl` 追加一行（对 RT 的唯一出口；失败不阻断调度）
pub fn append_event(dir: &Path, ev: &ProjectEvent) {
    let line = serde_json::to_string(ev).unwrap_or_default();
    if line.is_empty() {
        return;
    }
    append_line(&project_file(dir, EVENTS_FILE), &line);
}

/// `inbox.jsonl` 追加一行（用户指令 / 补充，供 RT 恢复对账）
pub fn append_inbox(dir: &Path, v: &Value) {
    let line = serde_json::to_string(v).unwrap_or_default();
    if line.is_empty() {
        return;
    }
    append_line(&project_file(dir, INBOX_FILE), &line);
}

fn read_jsonl_tail(path: &Path, n: usize) -> Vec<Value> {
    let raw = fs::read_to_string(path).unwrap_or_default();
    let rows: Vec<Value> = raw
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .collect();
    let start = rows.len().saturating_sub(n.max(1));
    rows[start..].to_vec()
}

/// `events.jsonl` 最近 n 条（快照用）
pub fn read_events_tail(dir: &Path, n: usize) -> Vec<Value> {
    read_jsonl_tail(&project_file(dir, EVENTS_FILE), n)
}

// ── 定时汇报（契约 §11：followups.json 由 RT 写、壳只读；fired 由壳写） ────

/// 定时汇报登记（`followups.json` 数组元素）
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Followup {
    pub id: String,
    /// epoch ms：到点即触发
    pub at: i64,
    pub text: String,
    /// user|agent
    pub created_by: String,
}

/// `followups.json`（RT 写；坏行/坏元素跳过，不阻断调度）
pub fn read_followups(dir: &Path) -> Vec<Followup> {
    fs::read_to_string(project_file(dir, FOLLOWUPS_FILE))
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|v| serde_json::from_value::<Followup>(v).ok())
        .filter(|f| !f.id.is_empty())
        .collect()
}

/// `followups-fired.json` 的 `{fired:[...]}`（壳写；缺失即空）
pub fn read_fired_followups(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = fs::read_to_string(project_file(dir, FOLLOWUPS_FIRED_FILE))
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| v.get("fired").and_then(|x| x.as_array()).cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|x| x.as_str().map(str::to_string))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// 标记一条 followup 已触发（幂等；排序后落盘，便于人看 diff）
pub fn mark_followup_fired(dir: &Path, id: &str) -> Result<(), String> {
    if id.is_empty() {
        return Ok(());
    }
    let mut fired = read_fired_followups(dir);
    if !fired.iter().any(|f| f == id) {
        fired.push(id.to_string());
        fired.sort();
    }
    // F-nnn 单调递增：只留最近 200 条，防止 fired 清单随着长期运行无限增长
    const FIRED_KEEP: usize = 200;
    if fired.len() > FIRED_KEEP {
        fired.drain(..fired.len() - FIRED_KEEP);
    }
    let raw = serde_json::to_string_pretty(&json!({ "fired": fired }))
        .unwrap_or_else(|_| "{\n  \"fired\": []\n}".into());
    write_atomic(&project_file(dir, FOLLOWUPS_FIRED_FILE), &raw)
}

/// 到点且未触发的 followup（契约 §11），按 `at` → `id` 升序
pub fn due_followups(dir: &Path, now: i64) -> Vec<Followup> {
    let fired = read_fired_followups(dir);
    let mut out: Vec<Followup> = read_followups(dir)
        .into_iter()
        .filter(|f| f.at <= now && !fired.iter().any(|x| x == &f.id))
        .collect();
    out.sort_by_key(|f| (f.at, f.id.clone()));
    out
}

/// §11 定时汇报的轻回合首条消息（走与【任务结果】同一条通道）
pub fn followup_text(f: &Followup) -> String {
    let text = f.text.trim();
    format!(
        "【定时汇报】{}\n\n请读快照（project_snapshot + 各事项现状）后按这条要求汇报：事项阶段、任务结果、待决策；≤400 字。这是轻回合：不额外派任务（用户明确要求除外），汇报完即结束、不要调 evolution_finish_round。",
        if text.is_empty() {
            "（这条登记没写内容：汇总项目当前进展与待决策）"
        } else {
            text
        }
    )
}

// ── 隔离工作树（契约 §12：派发前由壳代建） ────────────────────────────────

/// 隔离工作树
#[derive(Clone, Debug, PartialEq)]
pub struct Worktree {
    pub path: PathBuf,
    pub branch: String,
}

/// 任务 id → 可直接当目录名/分支名的段（RT 写的 id 不信；非法字符换 `_`）
fn safe_segment(s: &str) -> String {
    let mut out = String::new();
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "task".into()
    } else {
        out
    }
}

/// §12：`git -C <项目目录> worktree add <root>/<taskId>-<ts> -b evo/<taskId>-<ts> HEAD`
///
/// 失败即 Err（调用方把 claim 置 failed + 写事件，本 tick 不再重试）；半成品目录清掉，
/// 免得下次同名撞车。成功的工作树**不自动删除**（留待用户评审/合入）。
pub fn create_worktree(
    project_dir: &Path,
    worktrees_root: &Path,
    task_id: &str,
    ts: i64,
) -> Result<Worktree, String> {
    let name = format!("{}-{ts}", safe_segment(task_id));
    let path = worktrees_root.join(&name);
    let branch = format!("evo/{name}");
    fs::create_dir_all(worktrees_root).map_err(|e| format!("建工作树目录失败：{e}"))?;
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(project_dir)
        .arg("worktree")
        .arg("add")
        .arg(&path)
        .arg("-b")
        .arg(&branch)
        .arg("HEAD")
        .output()
        .map_err(|e| format!("运行 git 失败：{e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let _ = fs::remove_dir_all(&path);
        let why = if stderr.is_empty() {
            "git worktree add 退出非零"
        } else {
            stderr.as_str()
        };
        return Err(format!(
            "为 {task_id} 建隔离工作树失败：{}",
            truncate_chars(why, 300)
        ));
    }
    Ok(Worktree { path, branch })
}

/// §12：隔离任务的额外约束（追加在任务书末尾）
pub fn worktree_note(wt: &Worktree) -> String {
    format!(
        "\n\n本次工作在独立工作树内：{}（分支 {}）。只在这个工作树里改，不要动主工作目录、不要切分支；不合入、不 push、不要删工作树（留待用户评审）。",
        wt.path.display(),
        wt.branch
    )
}

// ── 纯函数：领取 / 心跳 / 判丢 / 消费结果（单测锚点） ───────────────────────

fn priority_rank(priority: &str) -> u8 {
    match priority {
        "high" => 0,
        "low" => 2,
        _ => 1,
    }
}

/// 该 issue 的 runState 是否允许领取（契约 §7 规则 2）。
/// `session` 是壳侧哨兵：该事项由事项会话推进（有 sessions.json 映射），worker 任务不领
fn issue_claimable(run_state: &str) -> bool {
    !matches!(
        run_state,
        "paused" | "cancelled" | "ended" | "waiting_decision" | "session"
    )
}

/// 判丢处置：可重排（attempt 用尽前 + 只读类 scope）→ `lost`，否则 `failed`（契约 §7）
fn requeuable(claim: &Claim, task_scope: &str) -> bool {
    claim.attempt < REQUEUE_MAX_ATTEMPT && matches!(task_scope, "readonly" | "design")
}

/// 契约 §7 六条规则（规则 5「并发未满」由调用方先判，其余在此）：
/// 1. status=queued；2. 所属 issue 存在且 runState 允许；3. dependsOn 全部 done；
/// 4. 该 task 无 state=running 的 claim；6. 该 issue 无其它 scope≠readonly 的运行中任务。
///
/// 另加壳侧防抖（不改变上面六条语义）：`state=failed` 且 `endedAt` 在
/// `FAILED_COOLDOWN_MS` 内的任务不重领——否则失败的 worker 会每 tick 被重新拉起。
///
/// 2026-12-28：上面那条是 v5 的防线（只冷却 10 分钟）。实测「failed 任务每 10 分钟复活」：
/// 失败的只读任务 tasks.jsonl 里 status 仍是 queued，冷却一过又被领走、又失败、又产一条
/// 回报，把项目拖成无限循环。改为 **failed 即终态**：不再自动重领；要重试由负责人/判定器
/// 建新任务。
pub fn pick_task(
    tasks: &[Task],
    issue_states: &HashMap<String, String>,
    claims: &Claims,
    _now: i64,
) -> Option<Task> {
    let done: HashSet<&str> = tasks
        .iter()
        .filter(|t| t.status == "done")
        .map(|t| t.id.as_str())
        .collect();
    let running: HashSet<&str> = claims
        .claims
        .values()
        .filter(|c| c.state == "running")
        .map(|c| c.task_id.as_str())
        .collect();
    // 规则 6：有 scope≠readonly 的运行中任务的 issue 整体暂不领（写冲突互斥）
    let busy_issue: HashSet<&str> = tasks
        .iter()
        .filter(|t| t.scope != "readonly" && running.contains(t.id.as_str()))
        .map(|t| t.issue_id.as_str())
        .collect();
    let mut candidates: Vec<&Task> = tasks
        .iter()
        .filter(|t| t.status == "queued")
        .filter(|t| {
            issue_states
                .get(&t.issue_id)
                .is_some_and(|rs| issue_claimable(rs))
        })
        .filter(|t| t.depends_on.iter().all(|d| done.contains(d.as_str())))
        .filter(|t| !running.contains(t.id.as_str()))
        .filter(|t| !busy_issue.contains(t.issue_id.as_str()))
        .filter(|t| {
            !matches!(
                claims.claims.get(&t.id),
                Some(c) if matches!(c.state.as_str(), "failed" | "cancelled")
            )
        })
        .collect();
    candidates.sort_by_key(|t| (priority_rank(&t.priority), t.created_at, t.id.clone()));
    candidates.first().map(|t| (*t).clone())
}

/// 单项目每 tick 的领取名额：全局上限按活跃项目数均分，至少 1（契约 §7 公平性补丁）。
/// 任务多的项目不能一次把槽位占满，否则别的项目长期不推进
fn per_project_quota(max: u32, active_projects: usize) -> u32 {
    if active_projects == 0 {
        return 1;
    }
    (max as usize / active_projects).max(1) as u32
}

/// 续租：活着的 claim（执行体还在 `exec.list` 里）推进 heartbeatAt，返回推进条数
pub fn advance_heartbeats(claims: &mut Claims, alive: &HashSet<String>, now: i64) -> usize {
    let mut n = 0;
    for c in claims.claims.values_mut() {
        if c.state != "running" || c.run_id.is_empty() {
            continue;
        }
        if !alive.contains(&c.run_id) {
            continue;
        }
        c.heartbeat_at = now;
        n += 1;
    }
    n
}

/// 判丢/判失的单一处置（契约 §7）：可重排（attempt 用尽前 + 只读类 scope）→ `lost`，
/// 否则 `failed`。心跳超时与「会话不存在/已结束」共用这一套，不留第二条规则。
fn settle_lost(
    c: &mut Claim,
    task: Option<&Task>,
    ws_id: &str,
    now: i64,
    reason: &str,
) -> ProjectEvent {
    let scope = task.map(|t| t.scope.clone()).unwrap_or_default();
    let run_id = c.run_id.clone();
    c.ended_at = Some(now);
    let requeue = requeuable(c, &scope);
    if requeue {
        c.state = "lost".into();
    } else {
        c.state = "failed".into();
        c.error = reason.to_string();
    }
    let text = if requeue {
        format!("{} {reason}，重新排队（第 {} 次）", c.task_id, c.attempt)
    } else {
        format!(
            "{} {reason}，标记失败（attempt {}，不再自动重排）",
            c.task_id, c.attempt
        )
    };
    let kind = if requeue { "task.lost" } else { "task.failed" };
    match task {
        Some(t) => task_event(now, kind, ws_id, t, &run_id, text),
        None => event(now, kind, ws_id, text),
    }
}

/// 租约超时判丢（契约 §7）：`now - heartbeatAt > TTL` → 按 §7 处置
pub fn sweep_lost(claims: &mut Claims, tasks: &[Task], ws_id: &str, now: i64) -> Vec<ProjectEvent> {
    let mut out = Vec::new();
    for c in claims.claims.values_mut() {
        if c.state != "running" || now - c.heartbeat_at <= CLAIM_TTL_MS {
            continue;
        }
        let tid = c.task_id.clone();
        let task = tasks.iter().find(|t| t.id == tid);
        let reason = format!("心跳超时（{}s）", (now - c.heartbeat_at) / 1000);
        out.push(settle_lost(c, task, ws_id, now, &reason));
    }
    out
}

/// 执行体不在 `exec.list` 里但没写结果 → 与租约超时同一处置（契约 §7/§15）。
///
/// §15 启动对账：`runId` 不在本次 `exec.list` 快照里（RT 重启后执行体必然消失）
/// 直接按 lost 处理，不等 60s TTL；两者是**同一条规则**，不分开写。
/// 刚领取的 claim（`leasedAt` 距今 < `LEASE_GRACE_MS`）跳过——执行体从
/// `exec.start` 到出现在快照之间有窗口。
pub fn close_ended_or_missing(
    claims: &mut Claims,
    tasks: &[Task],
    running: &HashSet<String>,
    ws_id: &str,
    now: i64,
) -> Vec<ProjectEvent> {
    let mut out = Vec::new();
    for c in claims.claims.values_mut() {
        if c.state != "running" || now - c.leased_at < LEASE_GRACE_MS {
            continue;
        }
        if running.contains(&c.run_id) {
            continue;
        }
        let reason = "执行体已结束但没写结果（或随应用重启消失）";
        let tid = c.task_id.clone();
        let task = tasks.iter().find(|t| t.id == tid);
        out.push(settle_lost(c, task, ws_id, now, reason));
    }
    out
}

/// 任务结果 outcome 视为失败（契约 §6/§2.3）
fn outcome_is_failure(outcome: &str) -> bool {
    matches!(outcome, "failed" | "verify_failed")
}

/// 消费 `results/<taskId>.json`：对应 claim 置 done/failed + 写 events，随后改名
/// `*.json.consumed` 防重复消费（runId 不匹配的旧结果只改名、不改 claim）
pub fn consume_results_in(
    dir: &Path,
    claims: &mut Claims,
    ws_id: &str,
    now: i64,
) -> Vec<ProjectEvent> {
    let rdir = dir.join(RESULTS_DIR);
    let Ok(entries) = fs::read_dir(&rdir) else {
        return Vec::new();
    };
    // 事件按事项归属：results 里只有 taskId，得从 tasks.jsonl 反查 issueId
    let tasks = read_tasks(dir);
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
        .collect();
    paths.sort();
    let mut out = Vec::new();
    for path in paths {
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let task_id = v["taskId"]
            .as_str()
            .map(str::to_string)
            .or_else(|| path.file_stem().map(|s| s.to_string_lossy().into_owned()))
            .unwrap_or_default();
        let run_id = v["runId"].as_str().unwrap_or("").to_string();
        let summary = v["summary"].as_str().unwrap_or("").trim().to_string();
        let outcome = v["outcome"].as_str().unwrap_or("").to_string();
        let matched = claims
            .claims
            .get(&task_id)
            .is_some_and(|c| c.state == "running" && c.run_id == run_id);
        if matched {
            let failed = outcome_is_failure(&outcome);
            if let Some(c) = claims.claims.get_mut(&task_id) {
                c.state = if failed { "failed" } else { "done" }.into();
                c.ended_at = Some(now);
                c.heartbeat_at = now;
                if failed {
                    c.error = summary.clone();
                }
            }
            // 助手（lead）没有 read_file 工具，只有这条回报能看——所以把结论、证据、
            // 产物都带进事件文本，否则「判断证据是否充分」无从谈起
            let list = |key: &str, cap: usize| -> Vec<String> {
                v[key]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str())
                            .take(cap)
                            .map(|s| s.to_string())
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let mut text = if summary.is_empty() {
                format!("{task_id} 收尾（outcome={outcome}）")
            } else {
                format!(
                    "{task_id} 收尾（outcome={outcome}）：{}",
                    truncate_chars(&summary, 600)
                )
            };
            let evidence = list("evidence", 5);
            if !evidence.is_empty() {
                text.push_str(&format!("\n证据：{}", evidence.join("；")));
            }
            let artifacts = list("artifacts", 5);
            if !artifacts.is_empty() {
                text.push_str(&format!("\n产物：{}", artifacts.join("；")));
            }
            if let Some(n) = v["testsPassed"].as_u64() {
                text.push_str(&format!("\n通过测试：{n}"));
            }
            out.push(ProjectEvent {
                at: now,
                kind: if failed { "task.failed" } else { "task.done" }.into(),
                ws_id: ws_id.into(),
                issue_id: tasks
                    .iter()
                    .find(|t| t.id == task_id)
                    .map(|t| t.issue_id.clone())
                    .filter(|s| !s.is_empty()),
                task_id: Some(task_id.clone()),
                run_id: Some(run_id.clone()).filter(|r| !r.is_empty()),
                text,
            });
        }
        // 无论是否消费：改名，避免下一 tick 重复看到（旧 runId 的结果是过期产物）
        let consumed = path.with_extension("json.consumed");
        let _ = fs::rename(&path, &consumed);
    }
    out
}

/// 助手指令消费需要的宿主动作（生产=AgentHost；测试用内存桩），与具体宿主解耦
pub trait DirectiveSink {
    /// 停一个执行体（D57 v6 §5：exec.cancel；事件回执，不等结果）
    fn stop_exec(&self, run_id: &str, reason: &str);
    /// 给运行中的 worker 投一句话；回 true=送达（执行体无会话，一律走 inbox）
    fn steer(&self, session_id: &str, text: &str) -> bool;
    /// 给运行中的事项会话投一句话（2026-12-29：助手的补充说明）——与 UI 的补充要求
    /// 同一条通道（external 来源、可见轮）；缺省等同 steer
    fn steer_issue(&self, session_id: &str, text: &str) -> bool {
        self.steer(session_id, text)
    }
}

impl DirectiveSink for AgentHost {
    fn stop_exec(&self, run_id: &str, reason: &str) {
        let _ = self.request("exec.cancel", json!({ "runId": run_id }));
        let _ = reason;
    }
    fn steer(&self, session_id: &str, text: &str) -> bool {
        self.request(
            "user.message",
            json!({ "sessionId": session_id, "text": text, "attachments": [], "thinking": Value::Null }),
        )
        .map(|rep| rep["type"] != "error")
        .unwrap_or(false)
    }
    fn steer_issue(&self, session_id: &str, text: &str) -> bool {
        self.request(
            "user.message",
            json!({
                "sessionId": session_id, "text": text, "attachments": [],
                "thinking": Value::Null, "source": "external", "bg": false,
            }),
        )
        .map(|rep| rep["type"] != "error")
        .unwrap_or(false)
    }
}

/// v5.1 消费助手指令 `directives.jsonl`（RT 的 project_task_stop / project_task_adjust 写，
/// 每行 {kind: stop|adjust, taskId, text?, reason?}）：stop → 中断 worker 会话 + claim 置
/// cancelled；adjust → 运行中 steer 投递、已结束落 inbox。处理完整份改名 `.consumed`
/// （与 results 同一套防重），回事件列表给 tick 落 events.jsonl
pub fn consume_directives_in(
    dir: &Path,
    claims: &mut Claims,
    ws_id: &str,
    sink: &dyn DirectiveSink,
    now: i64,
) -> Vec<ProjectEvent> {
    let path = dir.join("directives.jsonl");
    let Ok(raw) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in raw.lines().filter(|l| !l.trim().is_empty()) {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let kind = v["kind"].as_str().unwrap_or("");
        // 2026-12-29：助手的补充说明（RT project_requirement_add 写）→ 直送该事项的会话，
        // 与 UI 的补充要求同一条通道；没会话/发不出去也不影响要求已落盘（下一轮注入带上）
        if kind == "issue.supplement" {
            let (Some(issue_id), Some(text)) = (
                v["issueId"].as_str(),
                v["text"].as_str().map(str::trim).filter(|t| !t.is_empty()),
            ) else {
                continue;
            };
            let sid = super::judge::read_sessions(dir)
                .get(issue_id)
                .map(|e| e.session_id.clone())
                .filter(|s| !s.is_empty());
            let card = read_issues(dir)
                .into_iter()
                .find(|i| i["id"].as_str() == Some(issue_id));
            let delivered = match (sid, card) {
                (Some(sid), Some(card)) => sink.steer_issue(
                    &sid,
                    &format!(
                        "{}\n【用户补充要求】{text}",
                        super::judge::state_block(&card, &[])
                    ),
                ),
                _ => false,
            };
            if delivered {
                let mut ev = event(
                    now,
                    "issue.supplement_delivered",
                    ws_id,
                    format!(
                        "助手的补充说明已送达事项会话：{}",
                        truncate_chars(text, 160)
                    ),
                );
                ev.issue_id = Some(issue_id.to_string());
                out.push(ev);
            } else {
                crate::hlog!(
                    "[bbc-evolution] 助手对 {issue_id} 的补充说明未能即时送达（已落盘，下轮注入）"
                );
            }
            continue;
        }
        let Some(task_id) = v["taskId"].as_str() else {
            continue;
        };
        match kind {
            "stop" => {
                let Some(c) = claims.claims.get(task_id) else {
                    continue;
                };
                if c.state != "running" {
                    continue;
                }
                let (_sid, run_id) = (c.session_id.clone(), c.run_id.clone());
                // D57 v6 §5：执行侧无会话——停靠 exec.cancel（执行体自己杀子进程/收口）
                if !run_id.is_empty() {
                    sink.stop_exec(&run_id, "负责人停止任务");
                }
                if let Some(c) = claims.claims.get_mut(task_id) {
                    c.state = "cancelled".into();
                    c.ended_at = Some(now);
                    c.error = "负责人停止".into();
                }
                let task = read_tasks(dir).into_iter().find(|t| t.id == task_id);
                out.push(match task.as_ref() {
                    Some(t) => task_event(
                        now,
                        "task.failed",
                        ws_id,
                        t,
                        &run_id,
                        format!("负责人停止了 {task_id}（claim=cancelled）"),
                    ),
                    None => event(
                        now,
                        "task.failed",
                        ws_id,
                        format!("负责人停止了 {task_id}（claim=cancelled）"),
                    ),
                });
            }
            "adjust" => {
                let Some(text) = v["text"].as_str().map(str::trim).filter(|t| !t.is_empty()) else {
                    continue;
                };
                let claim = claims.claims.get(task_id).cloned();
                let sid = claim
                    .as_ref()
                    .filter(|c| c.state == "running" && !c.session_id.is_empty())
                    .map(|c| c.session_id.clone());
                let delivered = match sid {
                    Some(sid) => sink.steer(&sid, &format!("【项目补充指令 · {task_id}】{text}")),
                    None => false,
                };
                if !delivered {
                    append_inbox(
                        dir,
                        &json!({
                            "at": now, "kind": "adjust", "source": "lead",
                            "taskId": task_id,
                            "runId": claim.as_ref().map(|c| c.run_id.clone()).unwrap_or_default(),
                            "text": text,
                        }),
                    );
                }
            }
            _ => {}
        }
    }
    let _ = fs::rename(&path, path.with_extension("jsonl.consumed"));
    out
}

fn new_run_id() -> String {
    let s = uuid::Uuid::new_v4().simple().to_string();
    format!("r-{}", &s[..8])
}

/// 写一条领取记录（attempt 接着旧记录 +1，`lost` 重排后仍能触发 attempt 上限）
pub fn lease(claims: &mut Claims, task: &Task, worker_no: u32, now: i64) -> Claim {
    let attempt = claims
        .claims
        .get(&task.id)
        .map(|c| c.attempt)
        .unwrap_or(0)
        .saturating_add(1);
    let claim = Claim {
        task_id: task.id.clone(),
        run_id: new_run_id(),
        session_id: String::new(),
        worker: format!("w-{}", worker_no.max(1)),
        attempt,
        leased_at: now,
        heartbeat_at: now,
        state: "running".into(),
        ended_at: None,
        error: String::new(),
    };
    claims.claims.insert(task.id.clone(), claim.clone());
    claim
}

// ── 会话状态 ────────────────────────────────────────────────────────────────

/// 正在跑的执行体（`exec.list`）：壳据此判 claim 死活。
/// 2026-12-23 D57 v6 §5：判活从 `session.list` 改到 `exec.list`——执行侧已不建会话
fn running_execs(host: &AgentHost) -> HashSet<String> {
    host.request("exec.list", json!({}))
        .ok()
        .and_then(|r| r["runs"].as_array().cloned())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

// ── 任务书（契约 §8：worker 首条消息） ──────────────────────────────────────

fn kind_label(kind: &str) -> &str {
    match kind {
        "investigate" => "调查",
        "design" => "设计",
        "implement" => "实施",
        "verify" => "验证",
        "review" => "评审",
        "research" => "调研",
        other => other,
    }
}

fn scope_hint(scope: &str) -> &'static str {
    match scope {
        "readonly" => "只做只读调查——不写文件、不改状态，结论进证据",
        "isolated-worktree" => "在壳准备的独立工作目录里改动，不动主工作树",
        _ => "可在项目目录内读写",
    }
}

/// worker 首条消息：任务 id/目标/验收/scope + issue 背景 + 收尾要求
pub fn worker_first_message(
    p: &EvolutionProject,
    task: &Task,
    issue: Option<&Value>,
    run_id: &str,
) -> String {
    let mut s = format!(
        "【项目任务 {}】{} · scope={}（run {run_id}）\n目标：{}",
        task.id,
        kind_label(&task.kind),
        if task.scope.is_empty() {
            "workspace"
        } else {
            &task.scope
        },
        task.goal.trim(),
    );
    let acc = task.acceptance.trim();
    if !acc.is_empty() {
        s.push_str(&format!("\n要求：{acc}"));
    }
    if let Some(i) = issue {
        let title = i["title"].as_str().unwrap_or("");
        let stage = i["stage"].as_str().unwrap_or("");
        let run_state = i["runState"].as_str().unwrap_or("");
        s.push_str(&format!(
            "\n\n事项 {}「{title}」{stage}/{run_state}",
            task.issue_id
        ));
        let summary = i["summary"].as_str().unwrap_or("").trim();
        if !summary.is_empty() {
            s.push_str(&format!("\n背景：{summary}"));
        }
        let next = i["nextStep"].as_str().unwrap_or("").trim();
        if !next.is_empty() {
            s.push_str(&format!("\n当前下一步：{next}"));
        }
        if let Some(reqs) = i["requirements"].as_array() {
            let tail: Vec<String> = reqs
                .iter()
                .rev()
                .take(3)
                .filter_map(|r| r["text"].as_str())
                .map(|t| format!("- {}", truncate_chars(t.trim(), 120)))
                .collect();
            if !tail.is_empty() {
                s.push_str("\n用户补充：\n");
                s.push_str(&tail.into_iter().rev().collect::<Vec<_>>().join("\n"));
            }
        }
    }
    s.push_str(&format!(
        "\n\n你在「{}」项目目录内工作：{}。本任务 scope 约束：{}。\n\
进展随时用 project_worker_note 记一条（≤200 字）；完成时**必须**调用 project_task_finish\
（outcome=completed 表示你判断活干完了；evidence/artifacts/testsPassed 有就写）收尾——没写结果会被判为任务丢失。\
不要改事项与任务定义（那是项目助手的职责）。本任务 ≤{} 分钟。",
        p.name,
        p.workspace_path.trim(),
        scope_hint(if task.scope.is_empty() {
            "workspace"
        } else {
            &task.scope
        }),
        task.max_minutes.max(1)
    ));
    s
}

/// worker 首条消息：任务书 + （隔离任务）工作树约束
pub fn worker_message(
    p: &EvolutionProject,
    task: &Task,
    issue: Option<&Value>,
    run_id: &str,
    wt: Option<&Worktree>,
) -> String {
    let mut s = worker_first_message(p, task, issue, run_id);
    if let Some(w) = wt {
        s.push_str(&worktree_note(w));
    }
    s
}

// ── 运行时：调度（挂在 mod.rs 的 tick 里） ──────────────────────────────────

/// 待消化的轻回合（任务结果与定时汇报共用一条通道；tick 里项目空闲时起）
#[derive(Clone, Debug)]
pub(crate) struct PendingWorkerReport {
    pub ws_id: String,
    pub text: String,
    /// §11：定时汇报的登记 id——轻回合真正起来后才写进 `followups-fired.json`
    pub followup_id: Option<String>,
}

struct ProjectCtx {
    p: EvolutionProject,
    dir: PathBuf,
    tasks: Vec<Task>,
    claims: Claims,
}

impl Runtime {
    /// worker 并发上限：`scheduler.json` 的 maxWorkers（缺省 3，夹到 1..=6）
    pub fn max_workers(&self) -> u32 {
        let cached = self
            .scheduler
            .lock()
            .unwrap()
            .as_ref()
            .map(|s| s.max_workers);
        let n = match cached {
            Some(n) => n,
            None => self
                .store
                .user_dir()
                .map(|r| SchedulerConfig::load(&r).max_workers)
                .unwrap_or(DEFAULT_MAX_WORKERS),
        };
        n.clamp(1, MAX_WORKERS_CAP)
    }

    /// 每个 evolution tick 调一次：心跳 → 消费结果 → 会话对账/判丢 → 领取 → 起 worker
    /// `awake`=清醒时钟（claim 心跳/租约/卡住判定）；`wall`=墙钟（事件时间、绝对时刻）
    pub fn worker_tick(&self, host: &AgentHost, awake: i64, _wall: i64) -> bool {
        let now = awake;
        let mut ctxs: Vec<ProjectCtx> = Vec::new();
        for p in self.store.all() {
            if !p.enabled {
                continue;
            }
            let Some(dir) = self.store.project_dir_of(&p.workspace_id) else {
                continue;
            };
            let tasks = read_tasks(&dir);
            // 没任务也没领取记录的项目不参与（省一次 session.list）
            if tasks.is_empty() && !project_file(&dir, CLAIMS_FILE).exists() {
                continue;
            }
            let claims = read_claims(&dir);
            ctxs.push(ProjectCtx {
                p,
                dir,
                tasks,
                claims,
            });
        }
        if ctxs.is_empty() {
            return false;
        }
        // D57 v6 §5：判活改看执行体（`exec.list`）——执行侧不再建会话
        let alive = running_execs(host);
        let max = self.max_workers();
        let mut running_global: u32 = 0;

        // pass 1：续租 / 消费结果 / 判丢
        for ctx in ctxs.iter_mut() {
            let before = ctx.claims.clone();
            advance_heartbeats(&mut ctx.claims, &alive, now);
            // 2026-12-28（单通道）：事项已有事项会话 → 它上面残留的 worker 任务先作废
            let session_issues: std::collections::HashSet<String> =
                super::judge::read_sessions(&ctx.dir)
                    .into_iter()
                    .filter(|(_, e)| !e.session_id.is_empty())
                    .map(|(id, _)| id)
                    .collect();
            let mut events = retire_session_issue_tasks(
                &ctx.p.workspace_id,
                &ctx.tasks,
                &mut ctx.claims,
                &session_issues,
                now,
            );
            events.extend(consume_results_in(
                &ctx.dir,
                &mut ctx.claims,
                &ctx.p.workspace_id,
                now,
            ));
            // v5.1：消费助手指令（stop/adjust）——在结果之后：worker 刚收口的结果先落
            // done，同 tick 的 stop 看到 state≠running 就不执行，不会把已完成的任务标成取消
            events.extend(consume_directives_in(
                &ctx.dir,
                &mut ctx.claims,
                &ctx.p.workspace_id,
                host,
                now,
            ));
            // §15：先按「会话不存在/已结束」对账（不等 60s TTL），再按租约超时判丢——
            // 两条途径共用 settle_lost 同一套处置（readonly/design 且 attempt<2 重排，否则 failed）
            events.extend(close_ended_or_missing(
                &mut ctx.claims,
                &ctx.tasks,
                &alive,
                &ctx.p.workspace_id,
                now,
            ));
            events.extend(sweep_lost(
                &mut ctx.claims,
                &ctx.tasks,
                &ctx.p.workspace_id,
                now,
            ));
            // v5 §7 / 2026-12-28：收口/失败/判丢的处理——属事项的任务结果交给**判定器**消化
            //（零工具一次 chat，回填卡 + nextStep），不再把每条任务结果都丢给 lead 起一个
            // 带全量上下文的轻回合；只有没有事项归属的任务才回落到 lead 回报
            let issues_now = read_issues(&ctx.dir);
            let mut report: Vec<String> = Vec::new();
            for e in &events {
                append_event(&ctx.dir, e);
                if matches!(e.kind.as_str(), "task.done" | "task.failed" | "task.lost") {
                    let task_id = e.task_id.clone().unwrap_or_default();
                    let issue_id = e.issue_id.clone().unwrap_or_default();
                    let known = !issue_id.is_empty()
                        && issues_now.iter().any(|i| i["id"].as_str() == Some(issue_id.as_str()));
                    if known {
                        self.queue_task_judge(&ctx.p.workspace_id, &issue_id, &e.text);
                    } else {
                        report.push(format!("- {task_id} {}", e.text));
                    }
                }
            }
            if !report.is_empty() {
                self.queue_worker_report(
                    &ctx.p.workspace_id,
                    worker_report_text(&ctx.p.workspace_id, &report),
                );
            }
            if ctx.claims != before {
                if let Err(e) = write_claims(&ctx.dir, &ctx.claims) {
                    crate::hlog!("[bbc-evolution] 写 claims.json 失败：{e}");
                }
            }
            running_global += ctx
                .claims
                .claims
                .values()
                .filter(|c| c.state == "running" && alive.contains(&c.run_id))
                .count() as u32;
        }

        // pass 2：领取（受全局并发约束）
        // 有任务暂时领不到（并发满/依赖未满足/失败冷却中）时回传 true，
        // 让 tick 保持 30s 节奏，而不是睡满空闲上限
        let mut pending = false;
        // 公平：每轮从轮转起点开始遍历项目，且单项目每 tick 领取不超过
        // max(1, 全局上限 / 活跃项目数)——否则任务多的项目会把槽位一次占满，
        // 别的项目饿死（多项目都用同一个模型配额，饿死的观感是「这个项目不动」）
        let active: Vec<usize> = ctxs
            .iter()
            .enumerate()
            .filter(|(_, c)| c.p.status != "paused")
            .map(|(i, _)| i)
            .collect();
        let per_project = per_project_quota(max, active.len());
        if ctxs.len() > 1 {
            let start = self
                .worker_cursor
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                % ctxs.len();
            ctxs.rotate_left(start);
        }
        for ctx in ctxs.iter_mut() {
            if ctx.p.status == "paused" {
                continue;
            }
            let mut issue_states = issue_run_states(&ctx.dir);
            // 2026-12-28（单通道）：已有事项会话的事项不再由 worker 任务推进——
            // 同一件事两条通道会重复干活（I-067 实证：事项会话 169 步自查 + 两条
            // worker 任务做同一件事）。这里用不可领取态哨兵盖掉，pick_task 自然跳过
            for (iid, entry) in super::judge::read_sessions(&ctx.dir) {
                if !entry.session_id.is_empty() {
                    issue_states.insert(iid, "session".into());
                }
            }
            let mut dirty = false;
            let mut leased_here: u32 = 0;
            loop {
                if running_global >= max || leased_here >= per_project {
                    break;
                }
                let Some(task) = pick_task(&ctx.tasks, &issue_states, &ctx.claims, now) else {
                    break;
                };
                let claim = lease(&mut ctx.claims, &task, running_global + 1, now);
                dirty = true;
                match self.spawn_worker(host, &ctx.p, &ctx.dir, &task, &claim.run_id) {
                    Ok(_) => {
                        let ev = task_event(
                            now,
                            "task.leased",
                            &ctx.p.workspace_id,
                            &task,
                            &claim.run_id,
                            format!(
                                "{} 领取 {}（{}）：{}",
                                claim.worker,
                                task.id,
                                claim.run_id,
                                truncate_chars(task.goal.trim(), 120)
                            ),
                        );
                        append_event(&ctx.dir, &ev);
                        running_global += 1;
                        leased_here += 1;
                    }
                    Err(e) => {
                        if let Some(c) = ctx.claims.claims.get_mut(&task.id) {
                            c.state = "failed".into();
                            c.ended_at = Some(now_ms());
                            c.error = e.clone();
                        }
                        let ev = task_event(
                            now,
                            "task.failed",
                            &ctx.p.workspace_id,
                            &task,
                            &claim.run_id,
                            format!("{} 起 worker 失败：{e}", task.id),
                        );
                        append_event(&ctx.dir, &ev);
                        crate::hlog!(
                            "[bbc-evolution] 项目 {} 任务 {} 起 worker 失败：{e}",
                            ctx.p.name,
                            task.id
                        );
                        // 起不来的话同一个任务别在本 tick 内反复重试
                        break;
                    }
                }
            }
            if dirty {
                if let Err(e) = write_claims(&ctx.dir, &ctx.claims) {
                    crate::hlog!("[bbc-evolution] 写 claims.json 失败：{e}");
                }
            }
            // 2026-12-31：事项会话正在跑也算 running——单通道后有会话的事项不再领 worker
            // 任务，不认会话的话这里会把 running 抹成 idle（行上看不到在干，到期判定还会
            // 把长会话当「停住 4h」）
            let active_issues: std::collections::HashSet<String> =
                super::judge::read_sessions(&ctx.dir)
                    .into_iter()
                    .filter(|(_, e)| self.session_active(&e.session_id))
                    .map(|(id, _)| id)
                    .collect();
            // D57 v7：卡片运行态跟着任务/领取记录对齐（running/queued/idle/ended）
            sync_issue_run_states(&ctx.dir, &ctx.tasks, &ctx.claims, &active_issues);
            // D57 v7：有待领取的任务、或有执行体在跑，都要把 tick 收紧——
            // 否则执行体卡住时，要到下一个空闲周期（5 分钟）才会被发现。
            let running_here = ctx
                .claims
                .claims
                .values()
                .any(|c| c.state == "running");
            if running_here || pick_task(&ctx.tasks, &issue_states, &ctx.claims, now).is_some() {
                pending = true;
            }
        }
        // v5：在跑的执行体数（>0 时 tick 收紧到 5s）。
        // D57 v6 起执行体不建会话，认的是 runId 不是 sessionId——沿旧字段这里恒为 0，
        // “有 worker 时 5s”从未生效。
        let active = ctxs
            .iter()
            .flat_map(|c| c.claims.claims.values())
            .filter(|c| c.state == "running" && alive.contains(&c.run_id))
            .count();
        self.set_workers_running(active);
        pending
    }

    /// §11：到点的定时汇报 → 与任务结果同一条轻回合通道（项目暂停/未启用不起、不标记，
    /// 等恢复；已排在队列里没起来的也不重复排）
    pub(crate) fn scan_followups(&self, now: i64) {
        let mut queued: HashSet<(String, String)> = self
            .pending_worker_reports
            .lock()
            .unwrap()
            .iter()
            .filter_map(|r| {
                r.followup_id
                    .as_ref()
                    .map(|id| (r.ws_id.clone(), id.clone()))
            })
            .collect();
        for p in self.store.all() {
            if !p.enabled || p.status == "paused" {
                continue;
            }
            let Some(dir) = self.store.project_dir_of(&p.workspace_id) else {
                continue;
            };
            for f in due_followups(&dir, now) {
                if !queued.insert((p.workspace_id.clone(), f.id.clone())) {
                    continue;
                }
                self.pending_worker_reports
                    .lock()
                    .unwrap()
                    .push(PendingWorkerReport {
                        ws_id: p.workspace_id.clone(),
                        text: followup_text(&f),
                        followup_id: Some(f.id),
                    });
            }
        }
    }

    /// 起 worker 会话并发任务书。worker 会话**不**登记进 `sessions` 旁路——轮询判活，
    /// 不参与 evolution 轮收口；权限档固定 auto-edit（永不 full-auto）
    fn spawn_worker(
        &self,
        host: &AgentHost,
        p: &EvolutionProject,
        dir: &Path,
        task: &Task,
        run_id: &str,
    ) -> Result<String, String> {
        if p.workspace_path.trim().is_empty() {
            return Err("项目未关联工作目录".into());
        }
        // §12：isolated-worktree 由壳**派发前**代建；失败即 Err（claim=failed + 事件，
        // 本 tick 不重试；任务定义不变，重派由 RT 决定）
        let wt = if task.scope == "isolated-worktree" {
            let root = self
                .store
                .user_dir()
                .ok_or_else(|| "未登录：建隔离工作树需要用户目录".to_string())?;
            let worktrees_root = root.join("evolution").join(WORKTREES_DIR);
            Some(create_worktree(
                Path::new(p.workspace_path.trim()),
                &worktrees_root,
                &task.id,
                now_ms(),
            )?)
        } else {
            None
        };
        let workspace = match wt.as_ref() {
            Some(w) => w.path.to_string_lossy().into_owned(),
            None => p.workspace_path.trim().to_string(),
        };
        let issue = read_issues(dir)
            .into_iter()
            .find(|i| i["id"].as_str() == Some(task.issue_id.as_str()));
        let text = worker_message(p, task, issue.as_ref(), run_id, wt.as_ref());
        // D57 v6 §5：执行侧自研 executor——**不起工作台会话**（不建 agent_session 行、
        // 不进会话列表、不跑 hooks、无审批卡），而是一个独立的执行线程
        let rep = match host.request(
            "exec.start",
            json!({
                "runId": run_id,
                "taskId": task.id,
                "workspace": workspace,
                "text": text,
                "model": p.model,
                "maxSteps": WORKER_MAX_STEPS,
                "maxMinutes": task.max_minutes.max(1),
            }),
        ) {
            Ok(v) => v,
            Err(e) => return Err(e),
        };
        if rep["type"] == "error" {
            return Err(format!(
                "执行体未起来：{}",
                rep["message"].as_str().unwrap_or("runtime error")
            ));
        }
        Ok(run_id.to_string())
    }

    // ── 壳命令的后端（契约 §9） ─────────────────────────────────────────────

    fn ctx_dir(&self, ws_id: &str) -> Result<PathBuf, String> {
        self.store
            .project_dir_of(ws_id)
            .ok_or_else(|| "未登录：登录后才能读取项目任务".to_string())
    }

    /// 精简快照（契约 §8/§9，与 RT `project_snapshot` 同口径）
    pub fn project_snapshot(&self, ws_id: &str) -> Result<Value, String> {
        let dir = self.ctx_dir(ws_id)?;
        let p = self.store.get(ws_id);
        let issues = read_issues(&dir);
        let tasks = read_tasks(&dir);
        let claims = read_claims(&dir);
        let brief: Vec<Value> = issues
            .iter()
            .map(|i| {
                json!({
                    "id": i["id"], "title": i["title"], "stage": i["stage"],
                    "runState": i["runState"], "nextStep": i["nextStep"], "priority": i["priority"],
                })
            })
            .collect();
        let task_rows: Vec<Value> = tasks
            .iter()
            .map(|t| {
                let c = claims.claims.get(&t.id);
                json!({
                    "id": t.id, "issueId": t.issue_id, "kind": t.kind, "status": t.status,
                    "scope": t.scope, "priority": t.priority, "goal": t.goal,
                    "claimState": c.map(|x| x.state.clone()).unwrap_or_default(),
                    "runId": c.map(|x| x.run_id.clone()).unwrap_or_default(),
                })
            })
            .collect();
        let decisions: Vec<Value> = self
            .store
            .list_decisions(ws_id)
            .into_iter()
            .filter(|d| d.status == "pending")
            .map(|d| json!({ "id": d.id, "title": d.title }))
            .collect();
        let claim_rows: Vec<Value> = claims
            .claims
            .values()
            .filter_map(|c| serde_json::to_value(c).ok())
            .collect();
        Ok(json!({
            "projectId": ws_id,
            "name": p.as_ref().map(|p| p.name.clone()).unwrap_or_default(),
            "status": p.as_ref().map(|p| p.status.clone()).unwrap_or_default(),
            "issues": brief,
            "tasks": task_rows,
            "claims": claim_rows,
            "decisions": decisions,
            "events": read_events_tail(&dir, 10),
        }))
    }

    /// 事项全量视图：issues.json 全字段 + 该事项的 tasks（带 claim）+ claims + running{taskId:runId}
    pub fn project_issues(&self, ws_id: &str) -> Result<Value, String> {
        let dir = self.ctx_dir(ws_id)?;
        let tasks = read_tasks(&dir);
        let claims = read_claims(&dir);
        let mut out: Vec<Value> = Vec::new();
        // 事项会话映射（一个项目一份，循环外读一次）
        let sess = super::judge::read_sessions(&dir);
        for issue in read_issues(&dir) {
            let iid = issue["id"].as_str().unwrap_or("").to_string();
            let mut rows: Vec<Value> = Vec::new();
            let mut claim_rows: Vec<Value> = Vec::new();
            let mut running: serde_json::Map<String, Value> = serde_json::Map::new();
            for t in tasks.iter().filter(|t| t.issue_id == iid) {
                let claim = claims.claims.get(&t.id);
                if claim.is_some_and(|c| c.state == "running") {
                    running.insert(
                        t.id.clone(),
                        json!(claim.map(|c| c.run_id.clone()).unwrap_or_default()),
                    );
                }
                if let Some(c) = claim.and_then(|c| serde_json::to_value(c).ok()) {
                    claim_rows.push(c);
                }
                let mut row = match serde_json::to_value(t) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                if let Some(obj) = row.as_object_mut() {
                    obj.insert(
                        "claim".into(),
                        claim
                            .and_then(|c| serde_json::to_value(c).ok())
                            .unwrap_or(Value::Null),
                    );
                }
                rows.push(row);
            }
            let mut obj = issue.clone();
            if let Some(m) = obj.as_object_mut() {
                m.insert("tasks".into(), json!(rows));
                m.insert("claims".into(), json!(claim_rows));
                let has_running_claim = !running.is_empty();
                m.insert("running".into(), Value::Object(running));
                // D57 v7 §8：事项会话 id（`sessions.json` 壳拥有）——前端据此出
                // 「看过程」入口。事项会话不在左栏（origin=project-issue），
                // 不给这个口子用户就拿不到过程。
                m.insert(
                    "sessionId".into(),
                    match sess.get(&iid) {
                        Some(e) if !e.session_id.is_empty() => json!(e.session_id),
                        _ => Value::Null,
                    },
                );
                // D57 v8 §4.1（可见性）：正在评估（事项会话已收口等判定 / 判定轮已起）——
                // 前端事项行据此出「评估中…」，不然用户只看到会话停了、卡面不动
                let sid = sess
                    .get(&iid)
                    .map(|e| e.session_id.clone())
                    .unwrap_or_default();
                let judging = self.is_judging(ws_id, &iid, &sid);
                m.insert("judging".into(), json!(judging));
                // 2026-12-31：实时态（与静态状态标签分开的那条）——
                // processing=正在干活（事项会话跑着一轮或执行体在跑）/ judging=评估中 / 空=没在干
                m.insert(
                    "live".into(),
                    json!(if self.session_active(&sid) || has_running_claim {
                        "processing"
                    } else if judging {
                        "judging"
                    } else {
                        ""
                    }),
                );
            }
            out.push(obj);
        }
        Ok(json!({ "issues": out }))
    }

    /// D62：事项聚合（左栏项目卡「需要决定 / 事项运行」chips 的数据源）——与
    /// [`Self::project_issues`] 同一套判定源（issues + tasks + claims + sessions.json +
    /// is_judging + session_states），只数数不出行；`list()` 视图逐项目带上。
    /// waiting=runState=waiting_decision（并入「需要决定」合计）。
    pub fn issue_stats(&self, ws_id: &str) -> Value {
        let mut processing = 0u32;
        let mut judging = 0u32;
        let mut waiting = 0u32;
        if let Ok(dir) = self.ctx_dir(ws_id) {
            let tasks = read_tasks(&dir);
            let claims = read_claims(&dir);
            let sess = super::judge::read_sessions(&dir);
            for issue in read_issues(&dir) {
                let Some(iid) = issue["id"].as_str() else {
                    continue;
                };
                let sid = sess
                    .get(iid)
                    .map(|e| e.session_id.clone())
                    .unwrap_or_default();
                let has_running_claim = tasks.iter().any(|t| {
                    t.issue_id == iid
                        && claims
                            .claims
                            .get(&t.id)
                            .is_some_and(|c| c.state == "running")
                });
                // live 判定与 project_issues 同口径：会话在跑或执行体在跑=处理中；判定中=评估中
                if self.session_active(&sid) || has_running_claim {
                    processing += 1;
                } else if self.is_judging(ws_id, iid, &sid) {
                    judging += 1;
                }
                if issue["runState"].as_str() == Some("waiting_decision") {
                    waiting += 1;
                }
            }
        }
        json!({ "processing": processing, "judging": judging, "waiting": waiting })
    }

    /// 事项会话 → (事项号, 所属项目 workspace 路径)：工作台左栏把事项会话归到项目下面
    /// （事项会话跑在隔离 worktree `evolution/wt/<issueId>`，不归到父项目就会报成「I-003 项目」）
    pub fn issue_session_map(&self) -> HashMap<String, (String, String)> {
        let mut out: HashMap<String, (String, String)> = HashMap::new();
        for p in self.store.all() {
            if p.workspace_path.trim().is_empty() {
                continue;
            }
            let Some(dir) = self.store.project_dir_of(&p.workspace_id) else {
                continue;
            };
            for (issue_id, e) in super::judge::read_sessions(&dir) {
                if !e.session_id.is_empty() {
                    out.insert(e.session_id, (issue_id, p.workspace_path.clone()));
                }
            }
        }
        out
    }

    /// 事项时间线（前端抽屉「事件流转」）：合并三个源 ——
    /// ① RT 的 `timeline.jsonl`（创建/状态流转/补充要求/任务/决策）
    /// ② 壳的 `events.jsonl`（任务领取·收尾·判丢、用户指令；按 issueId 或该事项的任务号归属）
    /// ③ `progress/<issueId>.jsonl`（判定轮进展）
    /// 按时间升序，返回最近 `limit` 条；每条正文截到 400 字（events 里的 worker 结论很长）
    pub fn project_issue_timeline(
        &self,
        ws_id: &str,
        issue_id: &str,
        limit: usize,
    ) -> Result<Value, String> {
        let dir = self.ctx_dir(ws_id)?;
        Ok(issue_timeline(&dir, issue_id, limit))
    }

    /// 立即停止某任务的执行体（exec.cancel + claim 置 cancelled + events）
    pub fn task_stop(&self, host: &AgentHost, ws_id: &str, task_id: &str) -> Result<Value, String> {
        let dir = self.ctx_dir(ws_id)?;
        let mut claims = read_claims(&dir);
        let now = now_ms();
        let Some(claim) = claims.claims.get(task_id).cloned() else {
            return Err(format!("任务 {task_id} 没有领取记录"));
        };
        if claim.state != "running" {
            return Err(format!("任务 {task_id} 当前不在运行（{}）", claim.state));
        }
        // D57 v6 §5：停靠 exec.cancel（取消旗→run_command 杀子进程、模型流可中断）
        if !claim.run_id.is_empty() {
            let _ = host.request("exec.cancel", json!({ "runId": claim.run_id }));
        }
        if let Some(c) = claims.claims.get_mut(task_id) {
            c.state = "cancelled".into();
            c.ended_at = Some(now);
            c.error = "用户停止".into();
        }
        write_claims(&dir, &claims)?;
        let task = read_tasks(&dir).into_iter().find(|t| t.id == task_id);
        let ev = match task.as_ref() {
            Some(t) => task_event(
                now,
                "task.failed",
                ws_id,
                t,
                &claim.run_id,
                format!("用户停止了 {task_id}（claim=cancelled）"),
            ),
            None => event(
                now,
                "task.failed",
                ws_id,
                format!("用户停止了 {task_id}（claim=cancelled）"),
            ),
        };
        append_event(&dir, &ev);
        Ok(json!({ "ok": true, "event": ev }))
    }

    /// 给运行中的 worker 派补充指令（steer）；已结束则记一条 inbox 指令
    pub fn task_adjust(
        &self,
        host: &AgentHost,
        ws_id: &str,
        task_id: &str,
        text: &str,
    ) -> Result<Value, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("补充内容不能为空".into());
        }
        let dir = self.ctx_dir(ws_id)?;
        let now = now_ms();
        let claims = read_claims(&dir);
        let claim = claims.claims.get(task_id).cloned();
        // D57 v6 §5：执行体没有会话，也就没有运行中 steer 通道——补充指令一律落
        // inbox（下一轮由负责人重新建任务时带上；运行中的这一轮不打断）
        let alive_session: Option<String> = None;
        let _ = claim;
        if let Some(sid) = alive_session {
            let msg = format!("【项目补充指令 · {task_id}】{text}");
            let rep = host.request(
                "user.message",
                json!({ "sessionId": sid, "text": msg, "attachments": [], "thinking": Value::Null }),
            )?;
            if rep["type"] == "error" {
                return Err(format!(
                    "补充指令被拒：{}",
                    rep["message"].as_str().unwrap_or("runtime error")
                ));
            }
            return Ok(json!({ "ok": true, "steered": true, "sessionId": sid }));
        }
        append_inbox(
            &dir,
            &json!({
                "at": now, "kind": "adjust", "source": "user",
                "taskId": task_id,
                "runId": claim.as_ref().map(|c| c.run_id.clone()).unwrap_or_default(),
                "text": text,
            }),
        );
        Ok(json!({ "ok": true, "steered": false }))
    }

    /// worker 最近进展（`progress/<runId>.jsonl` 末尾 N 行）
    pub fn worker_recent(&self, ws_id: &str, task_id: &str, limit: usize) -> Result<Value, String> {
        let dir = self.ctx_dir(ws_id)?;
        let claims = read_claims(&dir);
        let claim = claims
            .claims
            .get(task_id)
            .ok_or_else(|| format!("任务 {task_id} 还没有领取记录"))?;
        let path = dir
            .join(PROGRESS_DIR)
            .join(format!("{}.jsonl", claim.run_id));
        let lines = read_jsonl_tail(&path, limit.max(1));
        Ok(json!({
            "taskId": task_id,
            "runId": claim.run_id,
            "worker": claim.worker,
            "state": claim.state,
            "lines": lines,
        }))
    }

    /// 事项指令（暂停/恢复/关闭/重开/改优先级/补充要求）：壳**直接写** issues.json
    /// （用户指令要立即生效，不再等负责人起一个回合；负责人下一轮读盘就看到新状态），
    /// 再补一条 events（时间线）+ inbox 记录。
    ///
    /// `value`：pause=暂停原因（可空）；priority=high|normal|low；requirement=要求原文。
    pub fn issue_directive(
        &self,
        host: &AgentHost,
        ws_id: &str,
        issue_id: &str,
        action: &str,
        value: &str,
    ) -> Result<Value, String> {
        let dir = self.ctx_dir(ws_id)?;
        let now = now_ms();
        let value = value.trim();
        let issues = read_issues(&dir);
        let Some(card) = issues.iter().find(|i| i["id"].as_str() == Some(issue_id)) else {
            return Err(format!("事项 {issue_id} 不存在"));
        };
        let (next, kind, text) = apply_issue_directive(card, action, value, now)?;
        write_issue(&dir, &next)?;
        append_inbox(
            &dir,
            &json!({
                "at": now, "kind": "directive", "source": "user",
                "issueId": issue_id, "action": action, "note": value, "text": text,
            }),
        );
        let mut ev = event(now, kind, ws_id, text.clone());
        ev.issue_id = Some(issue_id.to_string());
        append_event(&dir, &ev);
        // 补充要求：事项会话是这个事项的对话，直接送进去（它当下就能反应）；
        // 发不出去（还没派发会话 / 会话忙）也不影响要求已落盘，下一轮注入照旧
        let mut delivered = false;
        if action == "requirement" {
            let map = super::judge::read_sessions(&dir);
            if let Some(sid) = map
                .get(issue_id)
                .map(|e| e.session_id.clone())
                .filter(|s| !s.is_empty())
            {
                let msg = format!("{}\n【用户补充要求】{value}", super::judge::state_block(&next, &[]));
                match host.request(
                    "user.message",
                    json!({
                        "sessionId": sid, "text": msg, "attachments": [],
                        "thinking": Value::Null, "source": "external", "bg": false,
                    }),
                ) {
                    Ok(rep) if rep["type"] != "error" => delivered = true,
                    _ => crate::hlog!("[bbc-evolution] 补充要求投递事项会话 {sid} 失败（已落盘，下轮注入）"),
                }
            }
        }
        Ok(json!({
            "ok": true, "issueId": issue_id, "kind": kind, "text": text,
            "delivered": delivered, "event": ev,
        }))
    }
}

/// 事项时间线合并（纯函数，便于单测）：RT 的 `timeline.jsonl` + 壳的 `events.jsonl`
/// + `progress/<issueId>.jsonl`（判定进展），按时间升序取最近 `limit` 条。
pub fn issue_timeline(dir: &Path, issue_id: &str, limit: usize) -> Value {
    let cap = |s: &str, n: usize| -> String {
        if s.chars().count() <= n {
            s.to_string()
        } else {
            format!("{}…", s.chars().take(n).collect::<String>())
        }
    };
    let mut rows: Vec<(i64, Value)> = Vec::new();
    // ① RT 时间线（事项状态流转/要求/任务/决策）
    for v in read_jsonl_tail(&project_file(dir, TIMELINE_FILE), 1000) {
        if v["issueId"].as_str() != Some(issue_id) {
            continue;
        }
        rows.push((
            v["at"].as_i64().unwrap_or(0),
            json!({
                "at": v["at"],
                "kind": v["kind"],
                "text": v["text"],
                "taskId": v.get("taskId").cloned().unwrap_or(Value::Null),
                "runId": v.get("runId").cloned().unwrap_or(Value::Null),
            }),
        ));
    }
    // ② 壳事件（issueId 直命中；历史行只有 taskId 时按该事项的任务号补认）
    let task_ids: HashSet<String> = read_tasks(dir)
        .into_iter()
        .filter(|t| t.issue_id == issue_id)
        .map(|t| t.id)
        .collect();
    for v in read_jsonl_tail(&project_file(dir, EVENTS_FILE), 4000) {
        let by_issue = v["issueId"].as_str() == Some(issue_id);
        let by_task = v["taskId"]
            .as_str()
            .is_some_and(|t| task_ids.contains(t));
        if !by_issue && !by_task {
            continue;
        }
        if v["kind"].as_str() == Some("patrol.quiet") {
            continue;
        }
        rows.push((
            v["at"].as_i64().unwrap_or(0),
            json!({
                "at": v["at"],
                "kind": v["kind"],
                "text": cap(v["text"].as_str().unwrap_or(""), 400),
                "taskId": v.get("taskId").cloned().unwrap_or(Value::Null),
                "runId": v.get("runId").cloned().unwrap_or(Value::Null),
            }),
        ));
    }
    // ③ 判定进展（progress/<issueId>.jsonl）
    let ppath = dir.join(PROGRESS_DIR).join(format!("{issue_id}.jsonl"));
    for v in read_jsonl_tail(&ppath, 400) {
        rows.push((
            v["at"].as_i64().unwrap_or(0),
            json!({
                "at": v["at"],
                "kind": "judge",
                "text": cap(v["text"].as_str().unwrap_or(""), 400),
            }),
        ));
    }
    // 同一毫秒内保持插入顺序（stable sort）
    rows.sort_by_key(|(at, _)| *at);
    let total = rows.len();
    let keep = limit.max(1);
    let start = total.saturating_sub(keep);
    let events: Vec<Value> = rows[start..].iter().map(|(_, v)| v.clone()).collect();
    json!({ "events": events, "total": total })
}

/// 优先级中文名（事件文案用）
fn priority_cn(p: &str) -> &'static str {
    match p {
        "high" => "高",
        "low" => "低",
        _ => "中",
    }
}

/// 用户指令 → 事项卡的新状态 + 事件类型 + 事件文案（纯函数，便于单测）。
///
/// 校验口径与 RT 的 `Issue::check_transition` 同源：未结束的事项必须有下一步；
/// 终态只能靠 reopen 回去（reopen 恒回到 received）；paused 必须带原因。
pub fn apply_issue_directive(
    card: &Value,
    action: &str,
    value: &str,
    now: i64,
) -> Result<(Value, &'static str, String), String> {
    let id = card["id"].as_str().unwrap_or("");
    let value = value.trim();
    let stage = card["stage"].as_str().unwrap_or("");
    let terminal = matches!(stage, "done" | "cancelled");
    let mut next = card.clone();
    let (kind, text): (&'static str, String) = match action {
        "pause" => {
            if terminal {
                return Err("事项已结束（已完成/已关闭），不能暂停；要重开请点「重新打开」".into());
            }
            let reason = if value.is_empty() {
                "用户让先放着（先不做）"
            } else {
                value
            };
            next["runState"] = json!("paused");
            next["autoState"] = json!("hold");
            next["pauseReason"] = json!(reason);
            (
                "issue.paused",
                format!("用户让先停一下（{id}）：{reason}"),
            )
        }
        "resume" => {
            if terminal {
                return Err("事项已结束，不能恢复；要重开请点「重新打开」".into());
            }
            next["runState"] = json!("idle");
            next["autoState"] = json!("free");
            next["pauseReason"] = json!("");
            ("issue.resumed", format!("用户恢复了事项 {id}"))
        }
        "close" => {
            if stage == "cancelled" {
                return Err(format!("事项 {id} 已经关闭"));
            }
            next["stage"] = json!("cancelled");
            next["runState"] = json!("ended");
            if let Some(o) = next.as_object_mut() {
                o.remove("nextCheckAt");
            }
            (
                "issue.closed",
                if value.is_empty() {
                    format!("用户关闭了事项 {id}")
                } else {
                    format!("用户关闭了事项 {id}：{value}")
                },
            )
        }
        "reopen" => {
            next["stage"] = json!("received");
            next["runState"] = json!("idle");
            next["outcome"] = json!("none");
            next["autoState"] = json!("free");
            next["pauseReason"] = json!("");
            if let Some(o) = next.as_object_mut() {
                o.remove("nextCheckAt");
            }
            (
                "issue.reopened",
                format!("用户重新打开了事项 {id}"),
            )
        }
        "priority" => {
            if !matches!(value, "high" | "normal" | "low") {
                return Err("优先级只能是 high / normal / low".into());
            }
            let old = card["priority"].as_str().unwrap_or("normal");
            next["priority"] = json!(value);
            (
                "issue.priority",
                format!(
                    "用户把优先级改为 {}（原 {}）",
                    priority_cn(value),
                    priority_cn(old)
                ),
            )
        }
        "requirement" => {
            if value.is_empty() {
                return Err("补充要求不能为空".into());
            }
            let mut reqs = card["requirements"].as_array().cloned().unwrap_or_default();
            reqs.push(json!({"at": now, "text": value, "source": "user", "consumed": false}));
            next["requirements"] = json!(reqs);
            let ver = card["requirementVersion"].as_u64().unwrap_or(0) + 1;
            next["requirementVersion"] = json!(ver);
            (
                "requirement.added",
                format!("用户补充要求：{}", truncate_chars(value, 160)),
            )
        }
        other => return Err(format!("未知事项指令 {other}")),
    };
    // 未结束的事项必须有下一步（与 RT check_transition 同口径）
    if !matches!(next["stage"].as_str(), Some("done" | "cancelled"))
        && next["nextStep"].as_str().unwrap_or("").trim().is_empty()
    {
        next["nextStep"] = json!("等用户决定下一步");
    }
    next["updatedAt"] = json!(now);
    Ok((next, kind, text))
}

// ── Tauri 命令（契约 §9；参数 camelCase） ───────────────────────────────────

#[tauri::command(async)]
pub fn project_snapshot(
    rt: tauri::State<'_, Arc<Runtime>>,
    workspace_id: String,
) -> Result<Value, String> {
    rt.project_snapshot(&workspace_id)
}

#[tauri::command(async)]
pub fn project_issues(
    rt: tauri::State<'_, Arc<Runtime>>,
    workspace_id: String,
) -> Result<Value, String> {
    rt.project_issues(&workspace_id)
}

#[tauri::command(async)]
pub fn project_issue_timeline(
    rt: tauri::State<'_, Arc<Runtime>>,
    workspace_id: String,
    issue_id: String,
    limit: Option<usize>,
) -> Result<Value, String> {
    rt.project_issue_timeline(&workspace_id, &issue_id, limit.unwrap_or(200))
}

#[tauri::command(async)]
pub fn project_task_stop(
    rt: tauri::State<'_, Arc<Runtime>>,
    host: tauri::State<'_, Arc<AgentHost>>,
    workspace_id: String,
    task_id: String,
) -> Result<Value, String> {
    rt.task_stop(&host, &workspace_id, &task_id)
}

#[tauri::command(async)]
pub fn project_task_adjust(
    rt: tauri::State<'_, Arc<Runtime>>,
    host: tauri::State<'_, Arc<AgentHost>>,
    workspace_id: String,
    task_id: String,
    text: String,
) -> Result<Value, String> {
    rt.task_adjust(&host, &workspace_id, &task_id, &text)
}

#[tauri::command(async)]
pub fn project_worker_recent(
    rt: tauri::State<'_, Arc<Runtime>>,
    workspace_id: String,
    task_id: String,
    limit: Option<usize>,
) -> Result<Value, String> {
    rt.worker_recent(&workspace_id, &task_id, limit.unwrap_or(RECENT_DEFAULT))
}

#[tauri::command(async)]
pub fn project_issue_pause(
    rt: tauri::State<'_, Arc<Runtime>>,
    host: tauri::State<'_, Arc<AgentHost>>,
    workspace_id: String,
    issue_id: String,
    note: Option<String>,
) -> Result<Value, String> {
    rt.issue_directive(
        &host,
        &workspace_id,
        &issue_id,
        "pause",
        &note.unwrap_or_default(),
    )
}

#[tauri::command(async)]
pub fn project_issue_resume(
    rt: tauri::State<'_, Arc<Runtime>>,
    host: tauri::State<'_, Arc<AgentHost>>,
    workspace_id: String,
    issue_id: String,
    note: Option<String>,
) -> Result<Value, String> {
    rt.issue_directive(
        &host,
        &workspace_id,
        &issue_id,
        "resume",
        &note.unwrap_or_default(),
    )
}

#[tauri::command(async)]
pub fn project_issue_close(
    rt: tauri::State<'_, Arc<Runtime>>,
    host: tauri::State<'_, Arc<AgentHost>>,
    workspace_id: String,
    issue_id: String,
    note: Option<String>,
) -> Result<Value, String> {
    rt.issue_directive(
        &host,
        &workspace_id,
        &issue_id,
        "close",
        &note.unwrap_or_default(),
    )
}

#[tauri::command(async)]
pub fn project_issue_reopen(
    rt: tauri::State<'_, Arc<Runtime>>,
    host: tauri::State<'_, Arc<AgentHost>>,
    workspace_id: String,
    issue_id: String,
    note: Option<String>,
) -> Result<Value, String> {
    rt.issue_directive(
        &host,
        &workspace_id,
        &issue_id,
        "reopen",
        &note.unwrap_or_default(),
    )
}

/// 改优先级（壳直写 issues.json，立即生效）
#[tauri::command(async)]
pub fn project_issue_priority(
    rt: tauri::State<'_, Arc<Runtime>>,
    host: tauri::State<'_, Arc<AgentHost>>,
    workspace_id: String,
    issue_id: String,
    priority: String,
) -> Result<Value, String> {
    rt.issue_directive(&host, &workspace_id, &issue_id, "priority", &priority)
}

/// 给事项补一条要求（壳直写 issues.json + 送进事项会话）
#[tauri::command(async)]
pub fn project_issue_requirement(
    rt: tauri::State<'_, Arc<Runtime>>,
    host: tauri::State<'_, Arc<AgentHost>>,
    workspace_id: String,
    issue_id: String,
    text: String,
) -> Result<Value, String> {
    rt.issue_directive(&host, &workspace_id, &issue_id, "requirement", &text)
}

// ── 单测 ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bbc-workers-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn task(id: &str, issue: &str, scope: &str) -> Task {
        Task {
            id: id.into(),
            issue_id: issue.into(),
            kind: "investigate".into(),
            goal: format!("{id} 目标"),
            scope: scope.into(),
            acceptance: "给结论".into(),
            priority: "normal".into(),
            status: "queued".into(),
            max_minutes: 30,
            created_at: 1_000,
            ..Default::default()
        }
    }

    fn running_claim(id: &str, run: &str, attempt: u32, at: i64) -> Claim {
        Claim {
            task_id: id.into(),
            run_id: run.into(),
            session_id: "sess_x".into(),
            worker: "w-1".into(),
            attempt,
            leased_at: at,
            heartbeat_at: at,
            state: "running".into(),
            ..Default::default()
        }
    }

    fn claims_with(items: Vec<Claim>) -> Claims {
        let mut c = Claims::default();
        for it in items {
            c.claims.insert(it.task_id.clone(), it);
        }
        c
    }

    /// D57 v7：卡片运行态跟着任务/领取记录走——不能永远停在「排队中」。
    #[test]
    fn syncs_card_run_state_with_claims() {
        let dir = std::env::temp_dir().join(format!("bbc-rs-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let card = |id: &str, run: &str| {
            json!({"id": id, "title": "x", "stage": "investigating", "runState": run, "updatedAt": 1})
        };
        let write = |cards: Vec<Value>| {
            let raw = serde_json::to_string_pretty(&Value::Array(cards)).unwrap();
            std::fs::write(project_file(&dir, ISSUES_FILE), raw).unwrap();
        };
        let get = |id: &str| {
            read_issues(&dir)
                .into_iter()
                .find(|i| i["id"] == json!(id))
                .and_then(|i| i["runState"].as_str().map(str::to_string))
                .unwrap()
        };

        let mut t1 = task("T-1-1", "I-1", "workspace");
        t1.status = "queued".into();
        let none: std::collections::HashSet<String> = std::collections::HashSet::new();

        // 1) 建了任务还没领 → queued
        write(vec![card("I-1", "idle")]);
        assert!(sync_issue_run_states(&dir, &[t1.clone()], &Claims::default(), &none));
        assert_eq!(get("I-1"), "queued");

        // 2) 被领取并在跑 → running（这个转之前不存在，卡片会永远写“排队中”）
        let claims = claims_with(vec![running_claim("T-1-1", "r-1", 1, 2_000)]);
        assert!(sync_issue_run_states(&dir, &[t1.clone()], &claims, &none));
        assert_eq!(get("I-1"), "running");
        // 值没变就不写盘（不制造无意义的 updatedAt 变动）
        assert!(!sync_issue_run_states(&dir, &[t1.clone()], &claims, &none));

        // 3) 任务收口、且没别的任务 → 回 idle
        let mut done = t1.clone();
        done.status = "done".into();
        let mut done_claims = claims.clone();
        done_claims.claims.get_mut("T-1-1").unwrap().state = "done".into();
        assert!(sync_issue_run_states(&dir, &[done.clone()], &done_claims, &none));
        assert_eq!(get("I-1"), "idle");

        // 3b) 单通道：没 worker 任务但事项会话在跑 → 也算 running（不被抹成 idle）
        let active: std::collections::HashSet<String> = ["I-1".to_string()].into_iter().collect();
        assert!(sync_issue_run_states(&dir, &[done.clone()], &done_claims, &active));
        assert_eq!(get("I-1"), "running");
        assert!(!sync_issue_run_states(&dir, &[done.clone()], &done_claims, &active));

        // 4) 有人显式拍的态（等决策/暂停）不被覆盖
        write(vec![card("I-1", "waiting_decision")]);
        assert!(!sync_issue_run_states(&dir, &[t1.clone()], &claims, &none));
        assert_eq!(get("I-1"), "waiting_decision");

        // 5) 终态 → ended
        write(vec![json!({"id": "I-1", "stage": "done", "runState": "queued", "updatedAt": 1})]);
        assert!(sync_issue_run_states(&dir, &[t1.clone()], &Claims::default(), &none));
        assert_eq!(get("I-1"), "ended");

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn states(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    /// 规则 3：dependsOn 未 done 不领；ready 后可领
    #[test]
    fn pick_rejects_unfinished_dependency() {
        let mut a = task("T-1-1", "I-1", "workspace");
        let b = task("T-1-2", "I-1", "workspace");
        a.status = "queued".into();
        let mut b_blocked = b.clone();
        b_blocked.depends_on = vec!["T-1-1".into()];
        let iss = states(&[("I-1", "running")]);
        let claims = Claims::default();
        assert!(pick_task(&[a.clone(), b_blocked.clone()], &iss, &claims, 2_000).is_some());
        // a 未 done → b 不可领；把 a 置 done 后才能领 b
        let only_b = pick_task(&[a.clone(), b_blocked.clone()], &iss, &claims, 2_000);
        assert_eq!(only_b.unwrap().id, "T-1-1");
        a.status = "done".into();
        let picked = pick_task(&[a, b_blocked], &iss, &claims, 2_000).unwrap();
        assert_eq!(picked.id, "T-1-2");
    }

    /// 多项目公平：名额按活跃项目均分、至少 1（3 个槽 / 2 个项目 = 每项目 1，第 3 个槽
    /// 由轮转顺序决定谁先领）
    #[test]
    fn per_project_quota_splits_the_global_slots() {
        assert_eq!(per_project_quota(3, 1), 3);
        assert_eq!(per_project_quota(3, 2), 1);
        assert_eq!(per_project_quota(6, 2), 3);
        assert_eq!(per_project_quota(3, 5), 1, "项目比槽多也至少给 1");
        assert_eq!(per_project_quota(3, 0), 1);
    }

    /// 跨侧契约：RT 侧真实写出的 issues.json / tasks.jsonl（camelCase、rev 数字、
    /// requirementVersion/plan/links 都在）必须被壳侧原样读懂并选出任务——
    /// 两侧各自实现同一份 JSON 契约，这是它们唯一的连接点，必须有护栏
    #[test]
    fn reads_rt_written_files_and_picks_the_task() {
        let dir = tmpdir();
        fs::write(
            dir.join(ISSUES_FILE),
            json!([{
                "id": "I-001",
                "title": "历史会话记录缺失",
                "kind": "defect",
                "source": "user",
                "priority": "high",
                "stage": "investigating",
                "runState": "queued",
                "outcome": "none",
                "requirements": [{"at": 1, "text": "只在重新打开时出现", "source": "user", "consumed": false}],
                "requirementVersion": 2,
                "plan": {"steps": [{"id": "s1", "title": "补齐回放", "status": "todo"}], "updatedAt": 1},
                "links": {"opportunityId": "", "proposalId": "", "decisionIds": [], "taskIds": ["T-001-1"]},
                "nextStep": "技术分析调查中",
                "pauseReason": "",
                "summary": "重新打开后没有过程记录。",
                "createdAt": 1,
                "updatedAt": 2
            }])
            .to_string(),
        )
        .unwrap();
        fs::write(
            dir.join(TASKS_FILE),
            format!(
                "{}\n",
                json!({
                    "id": "T-001-1", "issueId": "I-001", "kind": "investigate",
                    "goal": "确认问题是否存在", "scope": "readonly", "acceptance": "给结论",
                    "priority": "high", "dependsOn": [], "rev": 2, "status": "queued",
                    "maxMinutes": 30, "createdAt": 3
                })
            ),
        )
        .unwrap();
        let tasks = read_tasks(&dir);
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].rev, 2, "RT 的 requirementVersion 快照要能读进来");
        assert_eq!(tasks[0].scope, "readonly");
        let picked = pick_task(&tasks, &issue_run_states(&dir), &Claims::default(), 10).unwrap();
        assert_eq!(picked.id, "T-001-1");
        assert_eq!(picked.issue_id, "I-001");
        let _ = fs::remove_dir_all(dir);
    }

    /// 规则 2：issue 暂停/结束/不存在都不领
    #[test]
    fn pick_rejects_paused_ended_or_missing_issue() {
        let t = task("T-1-1", "I-1", "workspace");
        let claims = Claims::default();
        for rs in ["paused", "cancelled", "ended", "waiting_decision"] {
            let iss = states(&[("I-1", rs)]);
            assert!(
                pick_task(std::slice::from_ref(&t), &iss, &claims, 2_000).is_none(),
                "{rs} 不该领"
            );
        }
        // issue 不存在
        assert!(pick_task(std::slice::from_ref(&t), &HashMap::new(), &claims, 2_000).is_none());
        // idle 可以领
        let iss = states(&[("I-1", "idle")]);
        assert!(pick_task(std::slice::from_ref(&t), &iss, &claims, 2_000).is_some());
        // 任务非 queued（RT 已标 done/cancelled）不领
        let mut done = t.clone();
        done.status = "done".into();
        assert!(pick_task(&[done], &iss, &claims, 2_000).is_none());
    }

    /// 规则 4：该 task 已有 running claim 不重复领；failed 之后永不再领（2026-12-28 改）
    #[test]
    fn pick_rejects_task_with_running_claim() {
        let t = task("T-1-1", "I-1", "workspace");
        let iss = states(&[("I-1", "running")]);
        let claims = claims_with(vec![running_claim("T-1-1", "r-aaaa", 1, 1_000)]);
        assert!(pick_task(std::slice::from_ref(&t), &iss, &claims, 2_000).is_none());
        // claim 结束（done）后可领
        let mut done_claim = claims.clone();
        if let Some(c) = done_claim.claims.get_mut("T-1-1") {
            c.state = "done".into();
        }
        assert!(pick_task(std::slice::from_ref(&t), &iss, &done_claim, 2_000).is_some());
        // failed：不再自动重领（2026-12-28：failed 即终态，冷却复活是实测的无限循环源头）
        let mut failed = claims.clone();
        if let Some(c) = failed.claims.get_mut("T-1-1") {
            c.state = "failed".into();
            c.ended_at = Some(2_000);
        }
        assert!(pick_task(std::slice::from_ref(&t), &iss, &failed, 2_000).is_none());
        let later = 2_000 + 24 * 3_600_000;
        assert!(pick_task(std::slice::from_ref(&t), &iss, &failed, later).is_none());
    }

    /// 2026-12-28（单通道）：issue_run_states 里盖哨兵值 `session`（事项由事项会话推进）→ 不领
    #[test]
    fn pick_skips_issue_managed_by_session() {
        let t = task("T-1-1", "I-1", "workspace");
        let iss = states(&[("I-1", "session")]);
        assert!(pick_task(std::slice::from_ref(&t), &iss, &Claims::default(), 2_000).is_none());
    }

    /// 2026-12-28（单通道）：事项已有事项会话 → 残留 worker 任务作废（claim=cancelled），
    /// 正在跑的不打断；作废后不再被领取
    #[test]
    fn retire_session_issue_tasks_cancels_only_idle_ones() {
        let a = task("T-1-1", "I-1", "workspace");
        let b = task("T-2-1", "I-2", "readonly");
        let mut claims = claims_with(vec![running_claim("T-2-1", "r-bb", 1, 1_000)]);
        claims.claims.insert(
            "T-1-1".into(),
            Claim {
                task_id: "T-1-1".into(),
                state: "lost".into(),
                ..Default::default()
            },
        );
        let mut session_issues = std::collections::HashSet::new();
        session_issues.insert("I-1".to_string());
        session_issues.insert("I-2".to_string());
        let evs = retire_session_issue_tasks(
            "ws-a",
            &[a.clone(), b.clone()],
            &mut claims,
            &session_issues,
            2_000,
        );
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].kind, "task.cancelled");
        assert_eq!(claims.claims["T-1-1"].state, "cancelled");
        assert_eq!(claims.claims["T-2-1"].state, "running", "在跑的不打断");
        let iss = states(&[("I-1", "running"), ("I-2", "running")]);
        assert!(pick_task(std::slice::from_ref(&a), &iss, &claims, 2_000).is_none());
        // 再跑一次无新事件（幂等）
        let evs2 = retire_session_issue_tasks("ws-a", &[a, b], &mut claims, &session_issues, 3_000);
        assert!(evs2.is_empty());
    }

    /// 规则 6：同事项已有非只读任务在跑 → 该事项别的任务一律不领（写冲突互斥）
    #[test]
    fn pick_rejects_write_conflict_in_same_issue() {
        let running = task("T-1-1", "I-1", "workspace");
        let other = task("T-1-2", "I-1", "readonly");
        let unrelated = task("T-2-1", "I-2", "workspace");
        let iss = states(&[("I-1", "running"), ("I-2", "running")]);
        let claims = claims_with(vec![running_claim("T-1-1", "r-aaaa", 1, 1_000)]);
        let picked = pick_task(
            &[running.clone(), other.clone(), unrelated.clone()],
            &iss,
            &claims,
            2_000,
        );
        // I-1 有写任务在跑 → 只可能领到别的 issue
        assert_eq!(picked.map(|t| t.id), Some("T-2-1".into()));
        // 运行中的是只读任务时，同事项的排他任务可以领
        let ro_claims = claims_with(vec![running_claim("T-1-2", "r-bbbb", 1, 1_000)]);
        let mut ro_running = other.clone();
        ro_running.status = "queued".into();
        let picked2 = pick_task(
            &[ro_running, task("T-1-3", "I-1", "workspace")],
            &iss,
            &ro_claims,
            2_000,
        );
        assert_eq!(picked2.map(|t| t.id), Some("T-1-3".into()));
        // 同事项另一条只读任务在跑：不影响领取（规则 6 只看 scope≠readonly）
        let picked3 = pick_task(
            &[task("T-1-4", "I-1", "readonly")],
            &iss,
            &claims_with(vec![running_claim("T-1-2", "r-cccc", 1, 1_000)]),
            2_000,
        );
        assert_eq!(picked3.map(|t| t.id), Some("T-1-4".into()));
    }

    /// 优先级 high > normal > low，同级按 createdAt，再按 id
    #[test]
    fn pick_orders_by_priority_then_created_at() {
        let mut a = task("T-1-1", "I-1", "readonly");
        a.priority = "low".into();
        a.created_at = 10;
        let mut b = task("T-2-1", "I-2", "readonly");
        b.priority = "high".into();
        b.created_at = 30;
        let mut c = task("T-3-1", "I-3", "readonly");
        c.priority = "normal".into();
        c.created_at = 20;
        let iss = states(&[("I-1", "idle"), ("I-2", "idle"), ("I-3", "idle")]);
        let picked = pick_task(&[a, b, c], &iss, &Claims::default(), 2_000).unwrap();
        assert_eq!(picked.id, "T-2-1");
    }

    /// 租约超时：只读类且 attempt<2 → lost（可重排）
    #[test]
    fn sweep_requeues_readonly_when_attempt_left() {
        let t = task("T-1-1", "I-1", "readonly");
        let mut claims = claims_with(vec![running_claim("T-1-1", "r-aaaa", 1, 1_000)]);
        let now = 1_000 + CLAIM_TTL_MS + 1;
        let evs = sweep_lost(&mut claims, std::slice::from_ref(&t), "ws-a", now);
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].kind, "task.lost");
        assert_eq!(evs[0].task_id.as_deref(), Some("T-1-1"));
        let c = claims.claims.get("T-1-1").unwrap();
        assert_eq!(c.state, "lost");
        assert_eq!(c.ended_at, Some(now));
        // lost 不再挡领取（规则 4 只看 running）
        let iss = states(&[("I-1", "running")]);
        assert!(pick_task(std::slice::from_ref(&t), &iss, &claims, now).is_some());
        // 心跳还在窗口内的不动
        let mut fresh = claims_with(vec![running_claim("T-1-1", "r-aaaa", 1, now)]);
        assert!(sweep_lost(&mut fresh, std::slice::from_ref(&t), "ws-a", now).is_empty());
        assert_eq!(fresh.claims.get("T-1-1").unwrap().state, "running");
    }

    /// 租约超时：写类 scope 或 attempt 已用尽 → failed
    #[test]
    fn sweep_fails_writable_or_exhausted_attempt() {
        let writable = task("T-1-1", "I-1", "workspace");
        let ro = task("T-2-1", "I-2", "readonly");
        let now = 1_000 + CLAIM_TTL_MS + 1;
        // workspace scope 第一次超时也直接 failed（不重排）
        let mut c1 = claims_with(vec![running_claim("T-1-1", "r-aaaa", 1, 1_000)]);
        let evs = sweep_lost(&mut c1, std::slice::from_ref(&writable), "ws-a", now);
        assert_eq!(evs[0].kind, "task.failed");
        assert_eq!(c1.claims.get("T-1-1").unwrap().state, "failed");
        // readonly 但 attempt 已到 2 → failed
        let mut c2 = claims_with(vec![running_claim("T-2-1", "r-bbbb", 2, 1_000)]);
        let evs = sweep_lost(&mut c2, std::slice::from_ref(&ro), "ws-a", now);
        assert_eq!(evs[0].kind, "task.failed");
        assert_eq!(c2.claims.get("T-2-1").unwrap().state, "failed");
        // 会话已不存在/已结束但没写结果（已过 5s 保护窗）：readonly attempt=1 → lost
        let mut c3 = claims_with(vec![running_claim("T-2-1", "r-cccc", 1, now - 10_000)]);
        let evs = close_ended_or_missing(
            &mut c3,
            std::slice::from_ref(&ro),
            &HashSet::new(),
            "ws-a",
            now,
        );
        assert_eq!(evs[0].kind, "task.lost");
    }

    /// 结果消费：claim 置 done、写 events、文件改名；重跑不再消费第二次
    #[test]
    fn consume_results_marks_claim_once() {
        let dir = tmpdir();
        let rdir = dir.join(RESULTS_DIR);
        fs::create_dir_all(&rdir).unwrap();
        fs::write(
            rdir.join("T-1-1.json"),
            json!({
                "taskId": "T-1-1", "runId": "r-aaaa", "outcome": "confirmed",
                "summary": "历史恢复阶段过滤掉了一类事件（src/history.rs:88）。",
                "evidence": ["src/history.rs:88"], "artifacts": [], "finishedAt": 2_000
            })
            .to_string(),
        )
        .unwrap();
        let mut claims = claims_with(vec![running_claim("T-1-1", "r-aaaa", 1, 1_000)]);
        let evs = consume_results_in(&dir, &mut claims, "ws-a", 2_100);
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].kind, "task.done");
        let c = claims.claims.get("T-1-1").unwrap();
        assert_eq!(c.state, "done");
        assert_eq!(c.ended_at, Some(2_100));
        // 文件已改名，第二次不再命中
        assert!(!rdir.join("T-1-1.json").exists());
        assert!(rdir.join("T-1-1.json.consumed").exists());
        let again = consume_results_in(&dir, &mut claims, "ws-a", 2_200);
        assert!(again.is_empty());
        assert_eq!(claims.claims.get("T-1-1").unwrap().ended_at, Some(2_100));
    }

    /// 结果 outcome=failed → claim failed；runId 不匹配（过期结果）只改名不改 claim
    #[test]
    fn consume_results_handles_failure_and_stale_run() {
        let dir = tmpdir();
        let rdir = dir.join(RESULTS_DIR);
        fs::create_dir_all(&rdir).unwrap();
        fs::write(
            rdir.join("T-1-1.json"),
            json!({ "taskId": "T-1-1", "runId": "r-aaaa", "outcome": "failed", "summary": "构建不过" })
                .to_string(),
        )
        .unwrap();
        fs::write(
            rdir.join("T-1-2.json"),
            json!({ "taskId": "T-1-2", "runId": "r-old", "outcome": "confirmed" }).to_string(),
        )
        .unwrap();
        let mut claims = claims_with(vec![
            running_claim("T-1-1", "r-aaaa", 1, 1_000),
            running_claim("T-1-2", "r-new", 1, 1_000),
        ]);
        let evs = consume_results_in(&dir, &mut claims, "ws-a", 2_100);
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].kind, "task.failed");
        assert_eq!(claims.claims.get("T-1-1").unwrap().state, "failed");
        // 过期结果（runId 不符）不改 claim，但文件已改名
        assert_eq!(claims.claims.get("T-1-2").unwrap().state, "running");
        assert!(rdir.join("T-1-2.json.consumed").exists());
    }

    /// 内存桩：记下中断/投递，不碰宿主
    #[derive(Default)]
    struct SinkStub {
        interrupted: std::sync::Mutex<Vec<String>>,
        steered: std::sync::Mutex<Vec<(String, String)>>,
        steer_ok: bool,
    }
    impl DirectiveSink for SinkStub {
        fn stop_exec(&self, run_id: &str, _reason: &str) {
            self.interrupted.lock().unwrap().push(run_id.to_string());
        }
        fn steer(&self, session_id: &str, text: &str) -> bool {
            self.steered.lock().unwrap().push((session_id.to_string(), text.to_string()));
            self.steer_ok
        }
    }

    /// 2026-12-29：助手的补充说明（RT project_requirement_add 写的 issue.supplement 指令）
    /// → 直送该事项的会话（带 [事项状态] 块）+ 时间线一条；没会话/发不出去只记日志
    #[test]
    fn consume_directives_delivers_issue_supplement_to_its_session() {
        let dir = tmpdir();
        fs::write(
            dir.join("issues.json"),
            json!([{ "id": "I-003", "title": "六点意见", "stage": "reviewing",
                "runState": "running", "outcome": "none", "nextStep": "等批复",
                "summary": "", "requirements": [], "plan": {"steps": []} }]).to_string(),
        )
        .unwrap();
        fs::write(
            dir.join("sessions.json"),
            json!([{ "issueId": "I-003", "sessionId": "sess-issue", "injectedStep": "" }]).to_string(),
        )
        .unwrap();
        fs::write(
            dir.join("directives.jsonl"),
            concat!(
                "{\"kind\":\"issue.supplement\",\"issueId\":\"I-003\",\"text\":\"先别推，只改代码\"}\n",
                "{\"kind\":\"issue.supplement\",\"issueId\":\"I-009\",\"text\":\"没这张卡\"}\n"
            ),
        )
        .unwrap();
        let sink = SinkStub { steer_ok: true, ..Default::default() };
        let mut claims = Claims::default();
        let evs = consume_directives_in(&dir, &mut claims, "ws-a", &sink, 2_100);
        let steered = sink.steered.lock().unwrap().clone();
        assert_eq!(steered.len(), 1, "只送给有会话的事项：{steered:?}");
        assert_eq!(steered[0].0, "sess-issue");
        assert!(steered[0].1.starts_with("[事项状态] I-003"), "{}", steered[0].1);
        assert!(steered[0].1.contains("【用户补充要求】先别推，只改代码"), "{}", steered[0].1);
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].kind, "issue.supplement_delivered");
        assert_eq!(evs[0].issue_id.as_deref(), Some("I-003"));
        assert!(dir.join("directives.jsonl.consumed").exists(), "整份改名防重");
    }

    /// v5.1 助手指令：stop 中断会话 + claim cancelled + 事件；adjust 运行中 steer 送达；
    /// 已完成的任务 stop 不生效；整份文件改名防重
    #[test]
    fn consume_directives_stops_running_and_steers_alive() {
        let dir = tmpdir();
        fs::write(
            dir.join("directives.jsonl"),
            concat!(
                "{\"kind\":\"stop\",\"taskId\":\"T-1-1\",\"reason\":\"方向不对\"}\n",
                "{\"kind\":\"adjust\",\"taskId\":\"T-1-2\",\"text\":\"只看重新打开后的情况\"}\n",
                "{\"kind\":\"stop\",\"taskId\":\"T-1-3\"}\n",
                "not json\n",
            ),
        )
        .unwrap();
        let mut claims = claims_with(vec![
            running_claim("T-1-1", "r-a", 1, 1_000),
            running_claim("T-1-2", "r-b", 1, 1_000),
            Claim { state: "done".into(), ..running_claim("T-1-3", "r-c", 1, 1_000) },
        ]);
        let sink = SinkStub { steer_ok: true, ..Default::default() };
        let evs = consume_directives_in(&dir, &mut claims, "ws-a", &sink, 2_100);
        assert_eq!(evs.len(), 1, "只有 stop 产事件");
        assert_eq!(evs[0].kind, "task.failed");
        assert_eq!(claims.claims.get("T-1-1").unwrap().state, "cancelled");
        assert_eq!(claims.claims.get("T-1-3").unwrap().state, "done", "已完成的 stop 不生效");
        assert_eq!(*sink.interrupted.lock().unwrap(), vec!["r-a".to_string()]);
        let st = sink.steered.lock().unwrap().clone();
        assert_eq!(st.len(), 1);
        assert!(st[0].1.contains("只看重新打开后"));
        assert!(dir.join("directives.jsonl.consumed").exists());
        // 再跑一次：文件已改名，零事件
        assert!(consume_directives_in(&dir, &mut claims, "ws-a", &sink, 2_200).is_empty());
    }

    /// steer 没送达（会话刚结束）→ 落 inbox，下次安排时带上
    #[test]
    fn consume_directives_falls_back_to_inbox_when_steer_fails() {
        let dir = tmpdir();
        fs::write(
            dir.join("directives.jsonl"),
            "{\"kind\":\"adjust\",\"taskId\":\"T-1-1\",\"text\":\"补一句\"}\n",
        )
        .unwrap();
        let mut claims = claims_with(vec![running_claim("T-1-1", "r-a", 1, 1_000)]);
        let sink = SinkStub { steer_ok: false, ..Default::default() };
        assert!(consume_directives_in(&dir, &mut claims, "ws-a", &sink, 2_100).is_empty());
        let inbox = fs::read_to_string(dir.join("inbox.jsonl")).unwrap();
        assert!(inbox.contains("补一句") && inbox.contains("\"source\":\"lead\""), "{inbox}");
    }

    /// 心跳只推活着的执行体；已消失的保持原时刻（供 sweep 判丢）
    #[test]
    fn heartbeat_advances_only_alive_sessions() {
        let mut claims = claims_with(vec![
            running_claim("T-1-1", "r-aaaa", 1, 100),
            running_claim("T-1-2", "r-bbbb", 1, 100),
        ]);
        let alive: HashSet<String> = ["r-aaaa".to_string()].into_iter().collect();
        assert_eq!(advance_heartbeats(&mut claims, &alive, 5_000), 1);
        assert_eq!(claims.claims.get("T-1-1").unwrap().heartbeat_at, 5_000);
        assert_eq!(claims.claims.get("T-1-2").unwrap().heartbeat_at, 100);
    }

    /// 存量 scheduler.json（无 maxWorkers）读回缺省 3；0 被夹到 1、超 6 被夹到 6
    #[test]
    fn scheduler_json_without_max_workers_defaults_to_three() {
        let root = tmpdir();
        let evo = root.join("evolution");
        fs::create_dir_all(&evo).unwrap();
        fs::write(
            evo.join("scheduler.json"),
            json!({ "maxConcurrentRunning": 1, "queue": [] }).to_string(),
        )
        .unwrap();
        assert_eq!(
            SchedulerConfig::load(&root).max_workers,
            DEFAULT_MAX_WORKERS
        );
        fs::write(
            evo.join("scheduler.json"),
            json!({ "maxWorkers": 0 }).to_string(),
        )
        .unwrap();
        assert_eq!(
            SchedulerConfig::load(&root).max_workers,
            0,
            "落盘值原样读回（夹取在 max_workers()）"
        );
    }

    /// tasks.jsonl：同 id 后者覆盖前者；坏行跳过
    #[test]
    fn tasks_jsonl_last_wins_and_tolerates_bad_lines() {
        let dir = tmpdir();
        let mut t1 = task("T-1-1", "I-1", "readonly");
        t1.status = "queued".into();
        let mut t1b = t1.clone();
        t1b.status = "done".into();
        let mut t2 = task("T-1-2", "I-1", "workspace");
        t2.status = "queued".into();
        let body = format!(
            "{}\n{}\nnot-json\n{}\n",
            serde_json::to_string(&t1).unwrap(),
            serde_json::to_string(&t1b).unwrap(),
            serde_json::to_string(&t2).unwrap()
        );
        fs::write(dir.join(TASKS_FILE), body).unwrap();
        let tasks = read_tasks(&dir);
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0].id, "T-1-1");
        assert_eq!(tasks[0].status, "done");
        assert_eq!(tasks[1].id, "T-1-2");
    }

    /// 领取记录：attempt 递增（lost 重排后仍受 attempt 上限约束）
    #[test]
    fn lease_increments_attempt_and_writes_claim() {
        let dir = tmpdir();
        let t = task("T-1-1", "I-1", "readonly");
        let mut claims = Claims::default();
        let c1 = lease(&mut claims, &t, 1, 1_000);
        assert_eq!(c1.attempt, 1);
        assert_eq!(c1.state, "running");
        assert_eq!(c1.worker, "w-1");
        assert!(c1.run_id.starts_with("r-"));
        assert_eq!(c1.run_id.len(), 10);
        // lost 后重领：attempt=2
        if let Some(c) = claims.claims.get_mut("T-1-1") {
            c.state = "lost".into();
        }
        let c2 = lease(&mut claims, &t, 2, 2_000);
        assert_eq!(c2.attempt, 2);
        assert_eq!(c2.worker, "w-2");
        assert_ne!(c1.run_id, c2.run_id);
        write_claims(&dir, &claims).unwrap();
        let back = read_claims(&dir);
        assert_eq!(back.claims.get("T-1-1").unwrap().attempt, 2);
        assert_eq!(back.version, 1);
    }

    // ── §11 定时汇报 ────────────────────────────────────────────────────────

    fn followup_json(id: &str, at: i64, text: &str) -> Value {
        json!({ "id": id, "at": at, "text": text, "createdBy": "user" })
    }

    /// 到期 → 轻回合首条消息以【定时汇报】开头；标记后不再重复触发（幂等）
    #[test]
    fn due_followup_fires_once_with_report_prefix() {
        let dir = tmpdir();
        fs::write(
            dir.join(FOLLOWUPS_FILE),
            json!([followup_json("F-001", 1_000, "汇总三个协议事项的进展")]).to_string(),
        )
        .unwrap();
        let due = due_followups(&dir, 2_000);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].created_by, "user");
        let text = followup_text(&due[0]);
        assert!(
            text.starts_with("【定时汇报】汇总三个协议事项的进展"),
            "首条消息必须带【定时汇报】前缀 + 登记正文：{text}"
        );
        assert!(text.contains("≤400 字"), "{text}");
        assert!(text.contains("不额外派任务"), "{text}");
        mark_followup_fired(&dir, "F-001").unwrap();
        assert!(due_followups(&dir, 2_000).is_empty(), "已触发的不再重复");
        // 幂等：同一 id 重复标记不重复计
        mark_followup_fired(&dir, "F-001").unwrap();
        assert_eq!(read_fired_followups(&dir), vec!["F-001".to_string()]);
        let _ = fs::remove_dir_all(dir);
    }

    /// 未到点的不动，也不写 fired
    #[test]
    fn followup_not_due_is_ignored() {
        let dir = tmpdir();
        fs::write(
            dir.join(FOLLOWUPS_FILE),
            json!([
                followup_json("F-001", 5_000, "晚点再说"),
                followup_json("F-002", 1_000, "到点了"),
            ])
            .to_string(),
        )
        .unwrap();
        let due = due_followups(&dir, 2_000);
        assert_eq!(
            due.iter().map(|f| f.id.as_str()).collect::<Vec<_>>(),
            vec!["F-002"]
        );
        assert!(!dir.join(FOLLOWUPS_FIRED_FILE).exists());
        let _ = fs::remove_dir_all(dir);
    }

    /// 项目暂停/未启用：不排轻回合、不标记（恢复后还能补）；恢复后只排一条
    #[test]
    fn paused_project_does_not_fire_followup() {
        let rt = super::Runtime::new_for_test();
        let root = tmpdir();
        rt.store.rebind(Some(root.clone()));
        let ws = "ws-a";
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        let mut p = EvolutionProject::new(ws, repo.to_string_lossy().as_ref(), "演示项目", 1);
        p.enabled = true;
        p.status = "paused".into();
        rt.store.put(p.clone()).unwrap();
        let dir = rt.store.project_dir_of(ws).unwrap();
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(FOLLOWUPS_FILE),
            json!([followup_json("F-001", 1_000, "汇总进展")]).to_string(),
        )
        .unwrap();
        rt.scan_followups(2_000);
        assert!(
            rt.pending_worker_reports.lock().unwrap().is_empty(),
            "暂停不排轻回合"
        );
        assert!(
            !dir.join(FOLLOWUPS_FIRED_FILE).exists(),
            "暂停时不标记（恢复后要能补）"
        );
        // 恢复：排一条；重复扫不重复排（已排队的不再入）
        p.status = "sleeping".into();
        rt.store.put(p.clone()).unwrap();
        rt.scan_followups(2_000);
        rt.scan_followups(2_500);
        {
            let q = rt.pending_worker_reports.lock().unwrap();
            assert_eq!(q.len(), 1, "同一登记只排一次");
            assert_eq!(q[0].followup_id.as_deref(), Some("F-001"));
            assert!(q[0].text.starts_with("【定时汇报】"));
        }
        // 未启用：同样不排
        p.enabled = false;
        p.status = "sleeping".into();
        rt.store.put(p).unwrap();
        rt.pending_worker_reports.lock().unwrap().clear();
        rt.scan_followups(3_000);
        assert!(rt.pending_worker_reports.lock().unwrap().is_empty());
        let _ = fs::remove_dir_all(root);
    }

    // ── §12 隔离工作树 ──────────────────────────────────────────────────────

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.email=t@example.com", "-c", "user.name=t"])
            .args(args)
            .output()
            .expect("git 可执行");
        assert!(
            out.status.success(),
            "git {args:?} 失败：{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// 建树成功：新分支 evo/<taskId>-<ts> + 工作树有效；任务书带分支与禁 push
    #[test]
    fn isolated_worktree_creates_branch_and_message_forbids_push() {
        let root = tmpdir();
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        fs::write(repo.join("a.txt"), "hi").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "init"]);

        let wt_root = root.join("evolution").join(WORKTREES_DIR);
        let wt = create_worktree(&repo, &wt_root, "T-001-1", 1_700).expect("建树应成功");
        assert_eq!(wt.branch, "evo/T-001-1-1700");
        assert_eq!(wt.path, wt_root.join("T-001-1-1700"));
        assert!(wt.path.join("a.txt").exists(), "工作树要真检出仓库内容");
        assert_eq!(
            git(&wt.path, &["rev-parse", "--abbrev-ref", "HEAD"]),
            wt.branch
        );
        // 主工作树没被切分支（仍是原分支）
        assert_ne!(
            git(&repo, &["rev-parse", "--abbrev-ref", "HEAD"]),
            wt.branch
        );

        let p = EvolutionProject::new("ws-a", repo.to_string_lossy().as_ref(), "演示", 1);
        let t = task("T-001-1", "I-1", "isolated-worktree");
        let text = worker_message(&p, &t, None, "r-aaaa", Some(&wt));
        assert!(text.contains("evo/T-001-1-1700"), "任务书要写分支：{text}");
        assert!(
            text.contains("不 push") && text.contains("不合入"),
            "{text}"
        );
        assert!(text.contains("只在这个工作树里改"), "{text}");
        // 不隔离的任务不附工作树约束
        let plain = worker_message(&p, &t, None, "r-aaaa", None);
        assert!(!plain.contains("独立工作树内"));
        let _ = fs::remove_dir_all(root);
    }

    /// 建树失败（不是 git 仓库）：返回可读错误且不留半成品目录
    #[test]
    fn isolated_worktree_failure_is_an_error() {
        let root = tmpdir();
        let plain = root.join("plain");
        fs::create_dir_all(&plain).unwrap();
        let wt_root = root.join("worktrees");
        let err = create_worktree(&plain, &wt_root, "T-9-9", 42).unwrap_err();
        assert!(err.contains("建隔离工作树失败"), "{err}");
        assert!(
            !wt_root.join("T-9-9-42").exists(),
            "失败后不留半成品目录（下次同名不会撞车）"
        );
        let _ = fs::remove_dir_all(root);
    }

    // ── §15 启动对账（会话不存在） ───────────────────────────────────────────

    /// 会话不在快照里：只读且 attempt<2 → lost（可重排）；写类 → failed + 事件
    #[test]
    fn missing_session_requeues_readonly_and_fails_writable() {
        let now = 100_000;
        let ro = task("T-1-1", "I-1", "readonly");
        let wr = task("T-1-2", "I-2", "workspace");
        let mut claims = claims_with(vec![
            running_claim("T-1-1", "r-aaaa", 1, now - 30_000),
            running_claim("T-1-2", "r-bbbb", 1, now - 30_000),
        ]);
        // 两条执行体都不在 exec.list 快照里（RT 重启后执行体必然消失）
        let evs =
            close_ended_or_missing(&mut claims, &[ro.clone(), wr], &HashSet::new(), "ws-a", now);
        assert_eq!(evs.len(), 2);
        assert_eq!(claims.claims["T-1-1"].state, "lost");
        assert_eq!(claims.claims["T-1-2"].state, "failed");
        assert!(claims.claims["T-1-1"].error.is_empty());
        assert!(claims.claims["T-1-2"].error.contains("没写结果"));
        assert!(evs.iter().any(|e| e.kind == "task.lost"));
        assert!(evs.iter().any(|e| e.kind == "task.failed"));
        // lost 不挡重排（规则 4 只看 running）
        let iss = states(&[("I-1", "running")]);
        assert!(pick_task(&[ro], &iss, &claims, now).is_some());
    }

    /// 领取 5s 内不误判（会话还没登记）；过窗后才按 lost/failed；活会话不动
    #[test]
    fn freshly_leased_claim_is_not_judged_missing() {
        let now = 100_000;
        let t = task("T-1-1", "I-1", "workspace");
        let mut claims = claims_with(vec![running_claim("T-1-1", "r-aaaa", 1, now - 1_000)]);
        assert!(
            close_ended_or_missing(
                &mut claims,
                std::slice::from_ref(&t),
                &HashSet::new(),
                "ws-a",
                now
            )
            .is_empty(),
            "刚领取的 claim（执行体还没出现在快照）不能判丢"
        );
        assert_eq!(claims.claims["T-1-1"].state, "running");
        // 过保护窗仍未出现 → 写类 failed
        let later = now - 1_000 + LEASE_GRACE_MS;
        let evs = close_ended_or_missing(
            &mut claims,
            std::slice::from_ref(&t),
            &HashSet::new(),
            "ws-a",
            later,
        );
        assert_eq!(evs.len(), 1);
        assert_eq!(claims.claims["T-1-1"].state, "failed");
        // 执行体活着（在 exec.list 里）：不动
        let mut alive = claims_with(vec![running_claim("T-2-1", "r-cccc", 1, now - 30_000)]);
        let mut st = HashSet::new();
        st.insert("r-cccc".to_string());
        assert!(close_ended_or_missing(
            &mut alive,
            &[task("T-2-1", "I-2", "workspace")],
            &st,
            "ws-a",
            now
        )
        .is_empty());
        assert_eq!(alive.claims["T-2-1"].state, "running");
        // 执行体跑完消失但没写结果：同一套处置
        let evs = close_ended_or_missing(
            &mut alive,
            &[task("T-2-1", "I-2", "workspace")],
            &HashSet::new(),
            "ws-a",
            now,
        );
        assert_eq!(evs.len(), 1);
        assert!(evs[0].text.contains("没写结果"));
    }

    // ── 事项指令直写（2026-12-31）：暂停/恢复/关闭/重开/优先级/补充要求 ──────────

    fn card_for(id: &str) -> Value {
        json!({
            "id": id, "title": "登录超时", "kind": "defect", "source": "user",
            "priority": "normal", "stage": "investigating", "runState": "running",
            "outcome": "none", "requirements": [{"at": 1, "text": "旧要求", "source": "user"}],
            "requirementVersion": 1, "nextStep": "查配置", "summary": "s",
            "autoState": "free", "pauseReason": "", "updatedAt": 1,
        })
    }

    #[test]
    fn directive_pause_sets_hold_and_reason() {
        let (next, kind, text) = apply_issue_directive(&card_for("I-1"), "pause", "", 100).unwrap();
        assert_eq!(kind, "issue.paused");
        assert_eq!(next["runState"], "paused");
        assert_eq!(next["autoState"], "hold");
        assert!(!next["pauseReason"].as_str().unwrap().is_empty());
        assert!(text.contains("I-1"));
        // 带原因就用原因
        let (next, _, text) = apply_issue_directive(&card_for("I-1"), "pause", "先等评审", 100).unwrap();
        assert_eq!(next["pauseReason"], "先等评审");
        assert!(text.contains("先等评审"));
        // 终态不能暂停
        let mut done = card_for("I-1");
        done["stage"] = json!("done");
        assert!(apply_issue_directive(&done, "pause", "", 100).is_err());
    }

    #[test]
    fn directive_resume_clears_hold_and_reason() {
        let mut paused = card_for("I-1");
        paused["runState"] = json!("paused");
        paused["autoState"] = json!("hold");
        paused["pauseReason"] = json!("先放着");
        let (next, kind, _) = apply_issue_directive(&paused, "resume", "", 100).unwrap();
        assert_eq!(kind, "issue.resumed");
        assert_eq!(next["runState"], "idle");
        assert_eq!(next["autoState"], "free");
        assert_eq!(next["pauseReason"], "");
    }

    #[test]
    fn directive_close_and_reopen_roundtrip() {
        let (closed, kind, text) = apply_issue_directive(&card_for("I-1"), "close", "不做了", 100).unwrap();
        assert_eq!(kind, "issue.closed");
        assert_eq!(closed["stage"], "cancelled");
        assert_eq!(closed["runState"], "ended");
        assert!(text.contains("不做了"));
        assert!(closed.get("nextCheckAt").is_none());
        // 重复关闭被拒
        assert!(apply_issue_directive(&closed, "close", "", 100).is_err());
        // 已关闭不能暂停 / 恢复
        assert!(apply_issue_directive(&closed, "pause", "", 100).is_err());
        assert!(apply_issue_directive(&closed, "resume", "", 100).is_err());
        // 重开回到 received / idle / free / outcome=none
        let (re, kind, _) = apply_issue_directive(&closed, "reopen", "", 100).unwrap();
        assert_eq!(kind, "issue.reopened");
        assert_eq!(re["stage"], "received");
        assert_eq!(re["runState"], "idle");
        assert_eq!(re["autoState"], "free");
        assert_eq!(re["outcome"], "none");
    }

    #[test]
    fn directive_priority_and_requirement() {
        let (next, kind, text) = apply_issue_directive(&card_for("I-1"), "priority", "high", 100).unwrap();
        assert_eq!(kind, "issue.priority");
        assert_eq!(next["priority"], "high");
        assert!(text.contains("高"));
        assert!(apply_issue_directive(&card_for("I-1"), "priority", "urgent", 100).is_err());

        let (next, kind, text) =
            apply_issue_directive(&card_for("I-1"), "requirement", "改成可配置", 100).unwrap();
        assert_eq!(kind, "requirement.added");
        let reqs = next["requirements"].as_array().unwrap();
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[1]["text"], "改成可配置");
        assert_eq!(reqs[1]["source"], "user");
        assert_eq!(next["requirementVersion"], 2);
        assert!(text.contains("改成可配置"));
        assert!(apply_issue_directive(&card_for("I-1"), "requirement", "  ", 100).is_err());
        assert!(apply_issue_directive(&card_for("I-1"), "whatever", "", 100).is_err());
        // 非终态 nextStep 空 → 补一句（与 RT check_transition 同口径）
        let mut blank = card_for("I-1");
        blank["nextStep"] = json!("");
        let (next, _, _) = apply_issue_directive(&blank, "priority", "low", 100).unwrap();
        assert!(!next["nextStep"].as_str().unwrap().is_empty());
    }

    /// 时间线合并三源：RT timeline.jsonl、壳 events.jsonl（含只有 taskId 的历史行）、
    /// 判定进展；与别的事项无关的事件滤掉
    #[test]
    fn issue_timeline_merges_three_sources_in_order() {
        let dir = tmpdir();
        let write = |name: &str, lines: Vec<Value>| {
            let body: Vec<String> = lines.iter().map(|v| v.to_string()).collect();
            std::fs::write(dir.join(name), body.join("\n") + "\n").unwrap();
        };
        write(
            "timeline.jsonl",
            vec![
                json!({"at": 10, "issueId": "I-1", "kind": "issue.created", "text": "创建事项"}),
                json!({"at": 50, "issueId": "I-1", "kind": "issue.updated", "text": "阶段：调查中 → 已定位"}),
                json!({"at": 15, "issueId": "I-2", "kind": "issue.created", "text": "别的事项"}),
            ],
        );
        std::fs::write(
            dir.join("tasks.jsonl"),
            format!("{}\n", json!({"id": "T-1-1", "issueId": "I-1"})),
        )
        .unwrap();
        write(
            "events.jsonl",
            vec![
                json!({"at": 20, "kind": "issue.dispatched", "wsId": "ws", "issueId": "I-1", "text": "派发事项会话 sess_1"}),
                // 历史行只有 taskId（没有 issueId）→ 按任务号归属
                json!({"at": 30, "kind": "task.done", "wsId": "ws", "taskId": "T-1-1", "text": "T-1-1 收尾"}),
                json!({"at": 25, "kind": "patrol.quiet", "wsId": "ws", "text": "巡检 · 无事"}),
                json!({"at": 40, "kind": "task.done", "wsId": "ws", "issueId": "I-2", "taskId": "T-2-1", "text": "别的事"}),
            ],
        );
        std::fs::create_dir_all(dir.join("progress")).unwrap();
        std::fs::write(
            dir.join("progress/I-1.jsonl"),
            format!("{}\n", json!({"at": 45, "source": "judge", "text": "判定：阶段 已定位"})),
        )
        .unwrap();
        let out = issue_timeline(&dir, "I-1", 100);
        let evs = out["events"].as_array().unwrap();
        let ats: Vec<i64> = evs.iter().map(|e| e["at"].as_i64().unwrap()).collect();
        assert_eq!(ats, vec![10, 20, 30, 45, 50], "{evs:?}");
        let kinds: Vec<&str> = evs.iter().map(|e| e["kind"].as_str().unwrap()).collect();
        assert_eq!(
            kinds,
            vec!["issue.created", "issue.dispatched", "task.done", "judge", "issue.updated"]
        );
        // limit 只留最近的
        let out = issue_timeline(&dir, "I-1", 2);
        let evs = out["events"].as_array().unwrap();
        assert_eq!(evs.len(), 2);
        assert_eq!(evs[1]["kind"], "issue.updated");
        // 超长正文被截断（events 里的 worker 结论可能几百字）
        let long = "长".repeat(600);
        write(
            "events.jsonl",
            vec![json!({"at": 9, "kind": "task.done", "issueId": "I-1", "text": long})],
        );
        let out = issue_timeline(&dir, "I-1", 100);
        let t = out["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["kind"] == "task.done")
            .unwrap()["text"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(t.chars().count() <= 401, "{}", t.chars().count());
        assert!(t.ends_with('…'));
    }
}
