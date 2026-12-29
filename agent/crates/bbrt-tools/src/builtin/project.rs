//! D57 v5 项目运行工具（`project_*`）：项目助手的读写面 + worker 的进展与收尾面。
//!
//! 定位（契约 `out/d57-v5-contract.md` §1/§8）：用户指挥项目助手，助手指挥项目管理——
//! 助手只创建事项/任务与定优先级，工作由队列自动领取，worker 会话自己领活干。两侧各写
//! 各的文件：RT 写「是什么/做到哪」（`issues.json` / `tasks.jsonl` / `progress/` /
//! `results/`），壳写「谁在跑/何时丢」（`claims.json` / `events.jsonl` / `inbox.jsonl`）。
//!
//! 目录：`{evolution_dir}/projects/<ws-id>/`（与 v1~v4 同一份，由
//! [`super::evolution::project_dir`] 解析：会话项目目录 + 工作台登记行 id）。
//!
//! 风险档位：全部 ReadOnly 类别（写入目标=本应用自己的项目状态目录，不是用户项目文件；
//! 队列自动领取属无人值守，FileEdit 档会被自动拒）。`read_only` 只给 `project_snapshot`。
//! 错误码：8002 参数；8030 状态目录不可用、对象不存在、状态迁移被拒（`check_transition`
//! 的 Err 文案原样回给模型，模型据此自己纠正）。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use bbrt_project::issue::{
    self, ClaimsFile, Issue, IssueEvent, Plan, PlanStep, ProjectEvent, Task, TaskResult,
};
use bbrt_store::Store;

use super::{deny, ok_output, str_arg, ExecOutput, ToolBlock};
use crate::registry::{RiskLevel, ToolDef};

const CODE_ARGS: u32 = 8002;
/// 项目状态目录不可用 / 对象不存在 / 状态迁移被拒
const CODE_STATE: u32 = 8030;

/// worker 一条进展的字数上限（契约 §5）
const NOTE_CAP: usize = 200;
/// 快照读多少行事件、展示多少条（契约 §8：最近 10 条）
const EVENT_LINES: usize = 20;
const EVENT_SHOW: usize = 10;
/// 事项 nextStep 里引用的任务目标截断长度
const NEXT_STEP_GOAL_CAP: usize = 20;
const TASK_MAX_MINUTES_CAP: u32 = 240;
/// 跟进提醒最长能排到多少分钟后（契约 §11 补丁：上限 7 天）
const FOLLOWUP_MAX_MINUTES: u32 = 7 * 24 * 60;
/// 一条跟进提醒的 `text` 字数上限（写到点要做什么，不是长文）
const FOLLOWUP_TEXT_CAP: usize = 200;
/// 助手可读写的项目文档（契约 §14；文件名映射见 [`super::evolution::doc_file`]）
const PROJECT_DOCS: &[&str] = &["goals", "principles", "knowledge", "overview"];

const ISSUE_KINDS: &[&str] = &[
    "defect",
    "improvement",
    "research",
    "maintenance",
    "question",
];
const PRIORITIES: &[&str] = &["high", "normal", "low"];
/// 事项来源（契约 §2）
const ISSUE_SOURCES: &[&str] = &["user", "agent", "patrol"];
const TASK_KINDS: &[&str] = &[
    "investigate",
    "design",
    "implement",
    "verify",
    "review",
    "research",
];
const TASK_SCOPES: &[&str] = &["readonly", "workspace", "isolated-worktree"];
const PLAN_STATUSES: &[&str] = &["todo", "doing", "done", "dropped"];
/** worker 可写的任务结果（`done` 判据用 [`TASK_DONE_OUTCOMES`]；cancelled/needs_human
/// 一律落 failed，原因留在 summary 里）。v5.1 新增 `completed`：执行方判断活干完了就是
/// 完了，不要求先过一道验证；`verified` 仍用于「确实做了验证」的场合 */
const WORKER_OUTCOMES: &[&str] = &[
    "confirmed",
    "not_reproduced",
    "no_change_needed",
    "completed",
    "verified",
    "partial",
    "failed",
    "verify_failed",
    "needs_human",
    "cancelled",
];
/// 任务层面「这项活干完了」的结果集（契约 §3/§8）：比事项阶段的收口口径宽——调查任务确认
/// 了问题、或确认不存在/无需改动，任务本身就结束了；事项能不能推到 done 由助手按
/// [`issue::DONE_OUTCOMES`]（completed / verified / no_change_needed）决定
const TASK_DONE_OUTCOMES: &[&str] = &[
    "confirmed",
    "not_reproduced",
    "no_change_needed",
    "completed",
    "verified",
];

// ── 目录与文件 ──────────────────────────────────────────────────────────────

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

/// 项目状态目录 `{evolution_dir}/projects/<ws-id>`——与 evolution_* 同一份解析，
/// 失败文案换成 project_* 口径（调用方看的是自己在用的工具名）
pub(crate) fn state_dir(
    workspace: Option<&Path>,
    evolution_dir: Option<&Path>,
    store: Option<&Arc<Mutex<Store>>>,
) -> Result<PathBuf, ToolBlock> {
    super::evolution::project_dir(workspace, evolution_dir, store)
        .map_err(|b| deny(b.code, b.message.replacen("evolution_*", "project_*", 1)))
}

fn write_issues(dir: &Path, issues: &[Issue]) -> Result<(), ToolBlock> {
    issue::write_json_atomic(&issue::issues_path(dir), &issues).map_err(|e| deny(CODE_STATE, e))
}

/// 写一条事项时间线（best-effort：时间线写不进去不影响主操作本身）
fn timeline(dir: &Path, issue_id: &str, kind: &str, text: String) {
    if issue_id.is_empty() {
        return;
    }
    let ev = IssueEvent {
        at: now_ms(),
        issue_id: issue_id.to_string(),
        kind: kind.to_string(),
        text,
        ..Default::default()
    };
    let _ = issue::append_timeline(dir, &ev);
}

/// 时间线正文截断（单条太长会把时间线撑得没法读）
fn timeline_cap(text: &str, cap: usize) -> String {
    let t = text.trim();
    if t.chars().count() <= cap {
        t.to_string()
    } else {
        format!("{}…", t.chars().take(cap).collect::<String>())
    }
}

/// claims.json（壳写；缺失/坏文件按空——项目刚建立时本来就没有）
fn read_claims(dir: &Path) -> ClaimsFile {
    fs::read_to_string(issue::claims_path(dir))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

/// events.jsonl 最近 N 行（壳写；坏行跳过）
fn read_events(dir: &Path, limit: usize) -> Vec<ProjectEvent> {
    let raw = fs::read_to_string(issue::events_path(dir)).unwrap_or_default();
    let mut out: Vec<ProjectEvent> = raw
        .lines()
        .rev()
        .take(limit)
        .filter_map(|l| serde_json::from_str(l.trim()).ok())
        .collect();
    out.reverse();
    out
}

/// 本会话对应的领取记录 → (runId, taskId)。先按任务号找（worker 收尾时任务可能已被壳
/// 标 failed/lost），再按会话 id 找（进展登记只有会话没有任务号）
fn run_of(dir: &Path, session_id: &str, task_id: Option<&str>) -> Option<(String, String)> {
    let claims = read_claims(dir);
    if let Some(c) = task_id.and_then(|t| claims.claims.get(t)) {
        if !c.run_id.is_empty() {
            return Some((c.run_id.clone(), c.task_id.clone()));
        }
    }
    claims
        .claims
        .values()
        .find(|c| c.session_id == session_id && !c.run_id.is_empty())
        .map(|c| (c.run_id.clone(), c.task_id.clone()))
}

// ── 跟进提醒（契约 §11）─────────────────────────────────────────────────────

/// `followups.json` 一行：RT 写、壳到点读（壳起【定时汇报】轻回合后把 id 写进
/// `followups-fired.json`，两边不改对方文件）
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Followup {
    id: String,
    /// 触发时刻 epoch 毫秒
    at: i64,
    /// 到点要做什么
    text: String,
    /// user | agent（本工具只写 agent）
    created_by: String,
}

fn followups_path(dir: &Path) -> PathBuf {
    dir.join("followups.json")
}

/// 已排期的提醒（缺文件/坏文件按空——刚建的项目本来就没有）
fn read_followups(dir: &Path) -> Vec<Followup> {
    fs::read_to_string(followups_path(dir))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn next_followup_id(list: &[Followup]) -> String {
    let max = list
        .iter()
        .filter_map(|f| f.id.strip_prefix("F-"))
        .filter_map(|n| n.parse::<u32>().ok())
        .max()
        .unwrap_or(0);
    format!("F-{:03}", max.saturating_add(1))
}

/// 还要等多久的人读文案（向上取整到分钟；≥60 分给小时、≥24 小时给天）
fn human_delay(ms: i64) -> String {
    let mins = (ms.max(0) + 59_999) / 60_000;
    if mins < 60 {
        format!("{mins} 分钟")
    } else if mins < 24 * 60 {
        let (h, m) = (mins / 60, mins % 60);
        if m == 0 {
            format!("{h} 小时")
        } else {
            format!("{h} 小时 {m} 分")
        }
    } else {
        let (d, h) = (mins / (24 * 60), (mins % (24 * 60)) / 60);
        if h == 0 {
            format!("{d} 天")
        } else {
            format!("{d} 天 {h} 小时")
        }
    }
}

// ── 小工具 ──────────────────────────────────────────────────────────────────

fn find_issue(issues: &[Issue], id: &str) -> Result<usize, ToolBlock> {
    issues.iter().position(|i| i.id == id).ok_or_else(|| {
        deny(
            CODE_STATE,
            format!("事项 {id} 不存在（先用 project_snapshot 看现有事项）"),
        )
    })
}

fn next_issue_id(issues: &[Issue]) -> String {
    let max = issues
        .iter()
        .filter_map(|i| i.id.strip_prefix("I-"))
        .filter_map(|n| n.parse::<u32>().ok())
        .max()
        .unwrap_or(0);
    format!("I-{:03}", max.saturating_add(1))
}

/// 事项号后缀（I-001 → 001），任务号 T-<事项号>-<序号> 用它
fn issue_num(id: &str) -> String {
    let n = id.trim_start_matches('I').trim_start_matches('-');
    if n.is_empty() {
        "0".into()
    } else {
        n.to_string()
    }
}

fn next_task_id(tasks: &[Task], issue_id: &str) -> String {
    let prefix = format!("T-{}-", issue_num(issue_id));
    let max = tasks
        .iter()
        .filter_map(|t| t.id.strip_prefix(&prefix))
        .filter_map(|n| n.parse::<u32>().ok())
        .max()
        .unwrap_or(0);
    format!("{prefix}{}", max.saturating_add(1))
}

fn str_list(args: &Value, key: &str) -> Option<Vec<String>> {
    args.get(key).and_then(|v| v.as_array()).map(|arr| {
        arr.iter()
            .filter_map(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    })
}

fn check_enum(value: &str, allowed: &[&str], what: &str) -> Result<(), ToolBlock> {
    if allowed.contains(&value) {
        Ok(())
    } else {
        Err(deny(
            CODE_ARGS,
            format!("{what}「{value}」不在允许取值内：{}", allowed.join(" / ")),
        ))
    }
}

/// `doc` 参数 → 文档文件名（校验取值；文件名与 `evolution_update_doc` 同一张表）
fn doc_file_arg(args: &Value) -> Result<&'static str, ToolBlock> {
    let doc = str_arg(args, "doc")
        .ok_or_else(|| deny(CODE_ARGS, format!("缺 doc（{}）", PROJECT_DOCS.join(" / "))))?;
    check_enum(&doc, PROJECT_DOCS, "doc")?;
    super::evolution::doc_file(&doc)
        .ok_or_else(|| deny(CODE_ARGS, format!("doc「{doc}」没有对应文档")))
}

/// plan 参数 → 计划步骤（id 缺省 s1..sN、status 缺省 todo）
fn parse_steps(plan: &Value) -> Result<Vec<PlanStep>, ToolBlock> {
    let arr = plan
        .get("steps")
        .and_then(|v| v.as_array())
        .ok_or_else(|| {
            deny(
                CODE_ARGS,
                "plan 需形如 { steps: [{ id?, title, status? }] }",
            )
        })?;
    let mut out = Vec::with_capacity(arr.len());
    for (i, s) in arr.iter().enumerate() {
        let title = s
            .get("title")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| deny(CODE_ARGS, format!("plan.steps[{i}] 缺 title")))?;
        let id = s
            .get("id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(|t| t.to_string())
            .unwrap_or_else(|| format!("s{}", i + 1));
        let status = s
            .get("status")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .unwrap_or("todo")
            .to_string();
        check_enum(&status, PLAN_STATUSES, &format!("plan.steps[{i}].status"))?;
        out.push(PlanStep {
            id,
            title: title.to_string(),
            status,
        });
    }
    Ok(out)
}

// ── 工具定义 ────────────────────────────────────────────────────────────────

fn def(name: &str, description: &str, schema: Value, read_only: bool) -> ToolDef {
    ToolDef {
        name: name.into(),
        description: description.into(),
        input_schema: schema,
        risk: RiskLevel::Low,
        category: bbrt_sec::gate::ActionCategory::ReadOnly,
        read_only,
    }
}

pub fn snapshot_def() -> ToolDef {
    def(
        "project_snapshot",
        "读本项目精简快照：事项（编号/优先级/标题/阶段/运行态/结果/下一步）+ 可领取任务 + 最近事件。\
         每回合开头先调它，不要读整个项目。",
        json!({ "type": "object", "properties": {} }),
        true,
    )
}

pub fn issue_create_def() -> ToolDef {
    def(
        "project_issue_create",
        "新建事项（自动编号 I-nnn）。用户给的细节逐条写进 requirements，不要改写他的话。\
         来自对话分诊（用户在对话页问的/派的）建的事项置 asked_in_chat: true——收尾时结论\
         会回到发起对话。",
        json!({
            "type": "object",
            "properties": {
                "title": { "type": "string", "description": "一句话说清要做什么" },
                "kind": { "type": "string", "enum": ISSUE_KINDS },
                "priority": { "type": "string", "enum": PRIORITIES },
                "summary": { "type": "string", "description": "现状一两句（用户原话要点）" },
                "requirements": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "用户补充的要求/现象，逐条追加（只增不改）"
                },
                "source": {
                    "type": "string",
                    "enum": ["user", "agent", "patrol"],
                    "description": "这件事是谁发现的（用户说的=user、你自己想到的=agent、巡检轮发现的=patrol）"
                },
                "asked_in_chat": {
                    "type": "boolean",
                    "description": "是否源自用户在对话里的提问/指派（缺省 false）；true=有人在对话页等结论，收尾时结论回投发起对话"
                }
            },
            "required": ["title"]
        }),
        false,
    )
}

pub fn issue_update_def() -> ToolDef {
    def(
        "project_issue_update",
        "改事项的状态与描述。stage 表示做到哪一步（received→investigating→diagnosed→planning\
         →reviewing→ready→implementing→verifying→accepted→done / cancelled），runState 表示\
         现在能不能继续，outcome 表示当前成果。硬规矩：未结束的事项必须有 nextStep；\
         stage=done 需要 outcome 为 completed（执行方报完成）、verified（有独立验证）或 \
         no_change_needed；runState=paused 必须给 \
         pauseReason；runState=waiting_decision 必须先有一张该事项的 pending 决策卡\
         （要问用户请用 project_decision_request 建卡，它会自动置 waiting_decision）。\
         不合规会被拒并说明原因。阶段不是必经流程——按事情性质自己决定走哪几步。",
        json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "description": "事项编号 I-nnn" },
                "stage": { "type": "string", "description": "工作阶段" },
                "runState": { "type": "string", "description": "运行状态" },
                "outcome": { "type": "string", "description": "工作结果" },
                "priority": { "type": "string", "enum": PRIORITIES },
                "nextStep": { "type": "string", "description": "下一步是什么（未结束的事项必填）" },
                "summary": { "type": "string", "description": "现状说明（覆盖写整段）" },
                "pauseReason": { "type": "string", "description": "runState=paused 时必填" },
                "nextCheckAt": {
                    "type": "integer",
                    "description": "下次该推进这张卡的时刻（epoch 毫秒）：等 CI/等外部回复/先放一放→设一个绝对时刻；到点壳会叫你（【继续推进】）。不传=不安排"
                },
                "autoState": {
                    "type": "string",
                    "enum": ["free", "confirm", "hold"],
                    "description": "自主度：free（默认，自己定方案/自己实施/自己关单）/ confirm（方案选型、实施前、关单前要用户点头）/ hold（用户让先停）"
                },
                "plan": {
                    "type": "object",
                    "description": "解决计划（整体替换；版本号随之 +1）",
                    "properties": {
                        "steps": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "id": { "type": "string", "description": "缺省 s1、s2…" },
                                    "title": { "type": "string" },
                                    "status": { "type": "string", "enum": PLAN_STATUSES }
                                },
                                "required": ["title"]
                            }
                        }
                    },
                    "required": ["steps"]
                }
            },
            "required": ["id"]
        }),
        false,
    )
}

pub fn issue_merge_def() -> ToolDef {
    def(
        "project_issue_merge",
        "把若干事项合并进 target_id：要求、任务号、计划步骤一并并入，源事项置「已取消」并保留\
         文件记录（不删除、历史可查）。重复的事项合并掉，别留一堆碎片。",
        json!({
            "type": "object",
            "properties": {
                "source_ids": { "type": "array", "items": { "type": "string" }, "description": "被合并的事项编号" },
                "target_id": { "type": "string", "description": "保留的事项编号" }
            },
            "required": ["source_ids", "target_id"]
        }),
        false,
    )
}

pub fn issue_split_def() -> ToolDef {
    def(
        "project_issue_split",
        "从事项派生一个新事项（自动编号，复制要求与现状说明，从「已接收」重新开始）。一件事\
         其实包含两件独立的事时用它拆开。",
        json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "description": "原事项编号 I-nnn" },
                "title": { "type": "string", "description": "新事项标题（缺省「<原标题>（拆分）」）" }
            },
            "required": ["id"]
        }),
        false,
    )
}

pub fn requirement_add_def() -> ToolDef {
    def(
        "project_requirement_add",
        "给事项追加一条要求/补充说明（只增不改，版本号 +1）。系统会把它即时送进正在跑的事项会话（用户不必再去事项页说一遍；送达记录见事项时间线），下一轮开跑也会带上。用户在对话里补一句、改一句口径、说「先别推只改代码」都走这里；不要改写既有要求。",
        json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "description": "事项编号 I-nnn" },
                "text": { "type": "string", "description": "要求原文（尽量用用户的话）" }
            },
            "required": ["id", "text"]
        }),
        false,
    )
}

pub fn task_create_def() -> ToolDef {
    def(
        "project_task_create",
        "给事项安排一个任务（自动编号 T-<事项号>-<序号>，并在事项上置「排队中」）。任务写好\
         后由队列自动领取，你不要等待、不要自己执行——建完就用一句话回执结束回合。\
         kind=investigate（调查定位）/design（方案）/implement（实施）/verify（验证）/\
         review（评审）/research（外部调研）；scope=readonly（只读）/workspace（改工作区，\
         同事项内与其它写任务互斥）/isolated-worktree（隔离分支实施）。acceptance 可选：有\
         明确要求就写（用户原话/约束/交付形态），没有就留空——worker 自己判断怎么算完成。",
        json!({
            "type": "object",
            "properties": {
                "issueId": { "type": "string", "description": "所属事项编号 I-nnn" },
                "kind": { "type": "string", "enum": TASK_KINDS },
                "goal": { "type": "string", "description": "要达成什么（一句话，写清背景与交付形态）" },
                "scope": { "type": "string", "enum": TASK_SCOPES },
                "acceptance": { "type": "string", "description": "要求/约束（可选：用户原话、不能动什么、交付成什么样）" },
                "dependsOn": { "type": "array", "items": { "type": "string" }, "description": "前置任务号（全部 done 才可领取）" },
                "priority": { "type": "string", "enum": PRIORITIES },
                "maxMinutes": { "type": "integer", "description": "时限预算（分钟，缺省 30）" }
            },
            "required": ["issueId", "kind", "goal", "scope"]
        }),
        false,
    )
}

pub fn task_cancel_def() -> ToolDef {
    def(
        "project_task_cancel",
        "取消一个还在排队中的任务（已开始/已结束的任务由壳体停止，这里不适用）。取消后该事项\
         若没有别的可领取任务，运行态回到「待安排」。",
        json!({
            "type": "object",
            "properties": {
                "taskId": { "type": "string", "description": "任务号 T-<事项号>-<序号>" },
                "reason": { "type": "string", "description": "为什么取消（记进事项下一步）" }
            },
            "required": ["taskId"]
        }),
        false,
    )
}

pub fn worker_note_def() -> ToolDef {
    def(
        "project_worker_note",
        "记一条工作进展（≤200 字）：写「确认了什么 / 还差什么」，不写长日志、不贴代码。每完成\
         一个关键步骤调一次，它会让用户看到你在做什么。只有被领取的任务会话可用。",
        json!({
            "type": "object",
            "properties": { "text": { "type": "string", "description": "一句话进展（≤200 字）" } },
            "required": ["text"]
        }),
        false,
    )
}

pub fn task_finish_def() -> ToolDef {
    def(
        "project_task_finish",
        "收尾本任务（每次执行恰好调一次，作为最后一个动作）：写结果并把任务置为完成/失败。\
         outcome=completed（活干完了——你自己判断完成就是完成）/confirmed（问题确认存在）\
         /not_reproduced（没复现）/no_change_needed（无需改动）/verified（改完且做了验证）\
         /partial（做了一部分）/failed（做不下去）/verify_failed（验证没过）/needs_human（要人定）\
         /cancelled（被叫停）。拿不到结论就如实写 failed 或 needs_human，别编通过。\
         evidence/artifacts/testsPassed 有就写，没有不影响完成。",
        json!({
            "type": "object",
            "properties": {
                "taskId": { "type": "string", "description": "任务号" },
                "outcome": { "type": "string", "enum": WORKER_OUTCOMES },
                "summary": { "type": "string", "description": "结论（场景与机制，不贴大段代码）" },
                "evidence": { "type": "array", "items": { "type": "string" }, "description": "证据：path:line、命令与结果、数据" },
                "artifacts": { "type": "array", "items": { "type": "string" }, "description": "产物路径（文件/分支/提交）" },
                "testsPassed": { "type": "integer", "description": "通过的测试数（没跑就不填）" }
            },
            "required": ["taskId", "outcome", "summary"]
        }),
        false,
    )
}

pub fn followup_set_def() -> ToolDef {
    def(
        "project_followup_set",
        "排一个到点提醒/汇报（写 followups.json，到点系统会以【定时汇报】叫醒你）。inMinutes 与 at \
         二选一：近处用 inMinutes（≤10080=7 天），绝对时刻用 at（epoch 毫秒）。text 写清到点要 \
         做什么（如「汇总今天三个协议事项的进展」），一句话即可。",
        json!({
            "type": "object",
            "properties": {
                "inMinutes": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": FOLLOWUP_MAX_MINUTES,
                    "description": "多少分钟后（≤10080，即 7 天）"
                },
                "at": { "type": "integer", "description": "绝对时刻 epoch 毫秒（与 inMinutes 二选一）" },
                "text": { "type": "string", "description": "到点要做什么，例如「汇总今天三个协议事项的进展」" }
            },
            "required": ["text"]
        }),
        false,
    )
}

pub fn doc_list_def() -> ToolDef {
    def(
        "project_doc_list",
        "列本项目四份文档（goals 目标 / principles 原则 / knowledge 知识 / overview 概览）\
         及各自字数——先看哪份要读，不要一份份试。",
        json!({ "type": "object", "properties": {} }),
        true,
    )
}

pub fn doc_get_def() -> ToolDef {
    def(
        "project_doc_get",
        "读一份项目文档全文（doc: goals / principles / knowledge / overview）。查目标/原则/\
         已沉淀的知识用这一件，不要靠猜。",
        json!({
            "type": "object",
            "properties": {
                "doc": { "type": "string", "enum": PROJECT_DOCS, "description": "哪一份" }
            },
            "required": ["doc"]
        }),
        true,
    )
}

pub fn doc_update_def() -> ToolDef {
    def(
        "project_doc_update",
        "整份替换一份项目文档（doc: goals / principles / knowledge / overview）。只用在用户\
         明确要求改目标/原则/知识时；不是「写文档流水账」的入口——进展写事项，不写文档。",
        json!({
            "type": "object",
            "properties": {
                "doc": { "type": "string", "enum": PROJECT_DOCS, "description": "哪一份" },
                "text": { "type": "string", "description": "文档全文（Markdown，整份覆盖）" }
            },
            "required": ["doc", "text"]
        }),
        false,
    )
}

// ── 执行体 ──────────────────────────────────────────────────────────────────

pub(crate) fn snapshot(
    workspace: Option<&Path>,
    evolution_dir: Option<&Path>,
    store: Option<&Arc<Mutex<Store>>>,
    _args: &Value,
) -> Result<ExecOutput, ToolBlock> {
    let dir = state_dir(workspace, evolution_dir, store)?;
    let issues = issue::read_issues(&dir);
    let tasks = issue::read_tasks(&dir);
    let claims = read_claims(&dir);
    let events = read_events(&dir, EVENT_LINES);
    // 2026-12-29：每事项附「最近一行进展 + 待定夺决策卡」——助手据此答「刚做了什么 / 等用户什么」
    let mut notes = std::collections::BTreeMap::new();
    let pending = read_decisions(&dir);
    for i in &issues {
        let progress = issue::recent_progress(&dir, &i.id, 1)
            .pop()
            .map(|p| p.text)
            .unwrap_or_default();
        let decision = pending
            .iter()
            .find(|d| {
                d["status"].as_str() == Some("pending")
                    && d["issueId"].as_str() == Some(i.id.as_str())
            })
            .map(|d| {
                format!(
                    "{} {}",
                    d["id"].as_str().unwrap_or(""),
                    d["title"].as_str().unwrap_or("")
                )
            })
            .unwrap_or_default();
        notes.insert(i.id.clone(), issue::IssueNote { progress, decision });
    }
    Ok(ok_output(issue::snapshot_text(
        &issues, &tasks, &claims, &events, EVENT_SHOW, &notes,
    )))
}

pub(crate) fn issue_create(
    workspace: Option<&Path>,
    evolution_dir: Option<&Path>,
    store: Option<&Arc<Mutex<Store>>>,
    args: &Value,
) -> Result<ExecOutput, ToolBlock> {
    let dir = state_dir(workspace, evolution_dir, store)?;
    let title =
        str_arg(args, "title").ok_or_else(|| deny(CODE_ARGS, "缺 title（一句话说清要做什么）"))?;
    let kind = str_arg(args, "kind").unwrap_or_else(|| "defect".into());
    check_enum(&kind, ISSUE_KINDS, "kind")?;
    let priority = str_arg(args, "priority").unwrap_or_else(|| "normal".into());
    check_enum(&priority, PRIORITIES, "priority")?;
    // 来源（契约 §2：user | agent | patrol）——巡检轮建的事项不能当成用户提的
    let source = str_arg(args, "source").unwrap_or_else(|| "user".into());
    check_enum(&source, ISSUE_SOURCES, "source")?;
    // D61 A4（2026-12-29）：来自对话分诊的置位——收尾结论按它路由回发起对话
    // （壳读 issues.json 的 askedInChat）；非布尔形态明说，不静默当 false
    let asked_in_chat = match args.get("asked_in_chat") {
        None => false,
        Some(v) => v.as_bool().ok_or_else(|| {
            deny(
                CODE_ARGS,
                "asked_in_chat 取 true / false（这件事是否源自用户在对话里的提问）",
            )
        })?,
    };
    let mut issues = issue::read_issues(&dir);
    let now = now_ms();
    let id = next_issue_id(&issues);
    let mut item = Issue::new(&id, &title, now);
    item.kind = kind.clone();
    item.source = source.clone();
    item.priority = priority.clone();
    item.asked_in_chat = asked_in_chat;
    if let Some(s) = str_arg(args, "summary") {
        item.summary = s;
    }
    for text in str_list(args, "requirements").unwrap_or_default() {
        item.push_requirement(&text, "user", now);
    }
    let next_step = item.next_step.clone();
    issues.push(item);
    write_issues(&dir, &issues)?;
    timeline(
        &dir,
        &id,
        "issue.created",
        format!("创建事项（来源 {source} · {priority} 优先）：{title}"),
    );
    Ok(ok_output(format!(
        "已建 {id}（{kind} · {priority}）：{title}{}\n下一步：{next_step}；要动起来就用 project_task_create 建任务",
        if asked_in_chat {
            "\n已标记 askedInChat：来自对话——完成时结论会回到发起对话，收尾不得静默"
        } else {
            ""
        }
    )))
}

pub(crate) fn issue_update(
    workspace: Option<&Path>,
    evolution_dir: Option<&Path>,
    store: Option<&Arc<Mutex<Store>>>,
    args: &Value,
) -> Result<ExecOutput, ToolBlock> {
    let dir = state_dir(workspace, evolution_dir, store)?;
    let id = str_arg(args, "id").ok_or_else(|| deny(CODE_ARGS, "缺 id（事项编号 I-nnn）"))?;
    let mut issues = issue::read_issues(&dir);
    let idx = find_issue(&issues, &id)?;
    let cur = issues[idx].clone();
    let now = now_ms();
    let mut next = cur.clone();
    if let Some(v) = str_arg(args, "stage") {
        next.stage = v;
    }
    if let Some(v) = str_arg(args, "runState") {
        next.run_state = v;
    }
    if let Some(v) = str_arg(args, "outcome") {
        next.outcome = v;
    }
    if let Some(v) = str_arg(args, "priority") {
        check_enum(&v, PRIORITIES, "priority")?;
        next.priority = v;
    }
    if let Some(v) = str_arg(args, "nextStep") {
        next.next_step = v;
    }
    if let Some(v) = str_arg(args, "summary") {
        next.summary = v;
    }
    if let Some(v) = str_arg(args, "pauseReason") {
        next.pause_reason = v;
    }
    // D57 v6 §3.1：到点再看（绝对时刻，毫秒）与自主度
    if let Some(v) = args.get("nextCheckAt").and_then(|v| v.as_i64()) {
        if v <= now {
            return Err(deny(
                CODE_ARGS,
                "nextCheckAt 必须是未来时刻（要现在推进就直接改 nextStep/建任务）",
            ));
        }
        next.next_check_at = Some(v);
    }
    if let Some(v) = str_arg(args, "autoState") {
        if !matches!(v.as_str(), "free" | "confirm" | "hold") {
            return Err(deny(
                CODE_ARGS,
                format!("autoState 取 free / confirm / hold（收到 {v}）"),
            ));
        }
        next.auto_state = v;
    }
    // 终态卡不再安排「到点再看」
    if next.is_terminal() {
        next.next_check_at = None;
    }
    // 计划整体替换时版本号 +1（契约 §2：改 plan 目标同样推进要求版本）
    let mut plan_changed = false;
    if let Some(plan) = args.get("plan").filter(|v| !v.is_null()) {
        next.plan = Plan {
            steps: parse_steps(plan)?,
            updated_at: now,
        };
        plan_changed = true;
    }
    next.updated_at = now;
    cur.check_transition(&next)
        .map_err(|e| deny(CODE_STATE, e))?;
    // D57 v7 §问人（2026-12-28）：waiting_decision 必须配一张该事项的 pending 决策卡——
    // 只写 runState 时用户只看到「等你决定」却看不到要决定什么（真机 I-078/I-080 撞到）。
    // 要问用户走 project_decision_request（它自动把事项置 waiting_decision），否则改回 idle。
    if next.run_state == "waiting_decision" {
        let has_card = read_decisions(&dir).iter().any(|d| {
            d["status"].as_str() == Some("pending") && d["issueId"].as_str() == Some(id.as_str())
        });
        if !has_card {
            return Err(deny(
                CODE_STATE,
                format!(
                    "{id} 置 waiting_decision 需要先有一张该事项的 pending 决策卡（decisions/D-nnn.json）——只写 runState 时用户只会看到「等你决定」而看不到要决定什么。要问用户请用 project_decision_request 建卡（它会自动置 waiting_decision）；不需问用户就改回 idle"
                ),
            ));
        }
    }
    if plan_changed {
        next.requirement_version = next.requirement_version.saturating_add(1);
    }
    // 时间线：把三维状态 / 优先级 / 计划 / 下一步的变化拍成一条可读的流转记录
    let mut changes: Vec<String> = Vec::new();
    if cur.stage != next.stage {
        changes.push(format!(
            "阶段：{} → {}",
            issue::stage_label(&cur.stage),
            issue::stage_label(&next.stage)
        ));
    }
    if cur.run_state != next.run_state {
        changes.push(format!(
            "运行状态：{} → {}",
            issue::run_state_label(&cur.run_state),
            issue::run_state_label(&next.run_state)
        ));
    }
    if cur.outcome != next.outcome {
        changes.push(format!(
            "结果：{} → {}",
            issue::outcome_label(&cur.outcome),
            issue::outcome_label(&next.outcome)
        ));
    }
    if cur.priority != next.priority {
        changes.push(format!(
            "优先级：{} → {}",
            issue::priority_label(&cur.priority),
            issue::priority_label(&next.priority)
        ));
    }
    if cur.auto_state() != next.auto_state() {
        changes.push(format!("自主度：{} → {}", cur.auto_state(), next.auto_state()));
    }
    if plan_changed {
        changes.push(format!("计划更新（{} 步）", next.plan.steps.len()));
    }
    if cur.next_step != next.next_step {
        changes.push(format!("下一步：{}", timeline_cap(&next.next_step, 120)));
    }
    issues[idx] = next.clone();
    write_issues(&dir, &issues)?;
    if !changes.is_empty() {
        timeline(&dir, &id, "issue.updated", changes.join("；"));
    }
    Ok(ok_output(format!(
        "{id} 已更新：{} · {} · 结果 {} · 下一步：{}\n要求版本 {}",
        issue::stage_label(&next.stage),
        issue::run_state_label(&next.run_state),
        issue::outcome_label(&next.outcome),
        next.next_step,
        next.requirement_version,
    )))
}

pub(crate) fn issue_merge(
    workspace: Option<&Path>,
    evolution_dir: Option<&Path>,
    store: Option<&Arc<Mutex<Store>>>,
    args: &Value,
) -> Result<ExecOutput, ToolBlock> {
    let dir = state_dir(workspace, evolution_dir, store)?;
    let target_id = str_arg(args, "target_id")
        .ok_or_else(|| deny(CODE_ARGS, "缺 target_id（保留哪个事项）"))?;
    let sources = str_list(args, "source_ids")
        .or_else(|| str_list(args, "sourceIds"))
        .filter(|v| !v.is_empty())
        .ok_or_else(|| deny(CODE_ARGS, "缺 source_ids（要合并掉的事项编号）"))?;
    let mut issues = issue::read_issues(&dir);
    let t_idx = find_issue(&issues, &target_id)?;
    let now = now_ms();
    let mut merged: Vec<String> = Vec::new();
    for sid in &sources {
        if sid == &target_id {
            return Err(deny(CODE_ARGS, "source_ids 不能包含 target_id"));
        }
        let s_idx = find_issue(&issues, sid)?;
        let src = issues[s_idx].clone();
        // 要求并入（同文不重复追加）
        for r in &src.requirements {
            if !issues[t_idx].requirements.iter().any(|x| x.text == r.text) {
                issues[t_idx].requirements.push(r.clone());
            }
        }
        // 任务号并入（去重保序；任务自身的 issueId 不变，壳按 id 找人）
        for t in &src.links.task_ids {
            if !issues[t_idx].links.task_ids.contains(t) {
                issues[t_idx].links.task_ids.push(t.clone());
            }
        }
        // 计划步骤并入（id 撞了带源编号后缀）
        for step in &src.plan.steps {
            let mut step = step.clone();
            if issues[t_idx].plan.steps.iter().any(|x| x.id == step.id) {
                step.id = format!("{}-{}", step.id, issue_num(sid));
            }
            issues[t_idx].plan.steps.push(step);
        }
        // 源事项：置取消并保留整条记录（不删文件、历史可查）
        let mut done = src.clone();
        done.stage = "cancelled".into();
        done.run_state = "ended".into();
        done.next_step = format!("已合并到 {target_id}");
        done.updated_at = now;
        src.check_transition(&done)
            .map_err(|e| deny(CODE_STATE, format!("{sid}：{e}")))?;
        issues[s_idx] = done;
        merged.push(sid.clone());
    }
    let target = &mut issues[t_idx];
    target.requirement_version = target.requirement_version.saturating_add(1);
    target.plan.updated_at = now;
    target.updated_at = now;
    if target.next_step.trim().is_empty() {
        target.next_step = "确定处理方式".into();
    }
    write_issues(&dir, &issues)?;
    timeline(
        &dir,
        &target_id,
        "issue.merged",
        format!("合并了 {}", merged.join("、")),
    );
    for sid in &merged {
        timeline(&dir, sid, "issue.merged", format!("已合并到 {target_id}"));
    }
    Ok(ok_output(format!(
        "已把 {} 合并到 {target_id}（要求/任务/计划步骤已并入，源事项置「已取消」保留记录）",
        merged.join("、")
    )))
}

pub(crate) fn issue_split(
    workspace: Option<&Path>,
    evolution_dir: Option<&Path>,
    store: Option<&Arc<Mutex<Store>>>,
    args: &Value,
) -> Result<ExecOutput, ToolBlock> {
    let dir = state_dir(workspace, evolution_dir, store)?;
    let id = str_arg(args, "id").ok_or_else(|| deny(CODE_ARGS, "缺 id（原事项编号 I-nnn）"))?;
    let mut issues = issue::read_issues(&dir);
    let idx = find_issue(&issues, &id)?;
    let src = issues[idx].clone();
    let now = now_ms();
    let new_id = next_issue_id(&issues);
    let title = str_arg(args, "title").unwrap_or_else(|| format!("{}（拆分）", src.title));
    let mut item = Issue::new(&new_id, &title, now);
    item.kind = src.kind.clone();
    item.priority = src.priority.clone();
    item.summary = src.summary.clone();
    item.requirements = src.requirements.clone();
    item.requirement_version = 1u32.saturating_add(item.requirements.len() as u32);
    // links 只搬机会/提案/决策：任务定义上的 issueId 不变，搬过来会一条任务双挂两事项
    item.links.opportunity_id = src.links.opportunity_id.clone();
    item.links.proposal_id = src.links.proposal_id.clone();
    item.links.decision_ids = src.links.decision_ids.clone();
    issues.push(item);
    write_issues(&dir, &issues)?;
    timeline(&dir, &id, "issue.split", format!("拆出 {new_id}：{title}"));
    timeline(&dir, &new_id, "issue.created", format!("从 {id} 拆出：{title}"));
    Ok(ok_output(format!(
        "已从 {id} 拆出 {new_id}：{title}（要求与现状说明已复制，阶段已接收）"
    )))
}

pub(crate) fn requirement_add(
    workspace: Option<&Path>,
    evolution_dir: Option<&Path>,
    store: Option<&Arc<Mutex<Store>>>,
    args: &Value,
) -> Result<ExecOutput, ToolBlock> {
    let dir = state_dir(workspace, evolution_dir, store)?;
    let id = str_arg(args, "id").ok_or_else(|| deny(CODE_ARGS, "缺 id（事项编号 I-nnn）"))?;
    let text = str_arg(args, "text").ok_or_else(|| deny(CODE_ARGS, "缺 text（要求原文）"))?;
    let mut issues = issue::read_issues(&dir);
    let idx = find_issue(&issues, &id)?;
    let now = now_ms();
    let version = issues[idx].push_requirement(&text, "user", now);
    // 2026-12-29：助手的补充说明要即时送到正在跑的事项会话（此前只落盘，用户得去事项页
    // 再说一遍）——写一条指令，壳 tick 消费后直送会话；没会话/发不出去也不影响已落盘，
    // 下一轮 [事项状态] 注入照旧带上
    let _ = append_directive(
        &dir,
        &json!({ "kind": "issue.supplement", "issueId": id, "text": text, "at": now }),
    );
    let tasks = issue::read_tasks(&dir);
    let affected: Vec<String> = tasks
        .iter()
        .filter(|t| t.issue_id == id && t.is_queued())
        .map(|t| format!("{}（rev {}）", t.id, t.rev))
        .collect();
    write_issues(&dir, &issues)?;
    timeline(
        &dir,
        &id,
        "requirement.added",
        format!("补充要求：{}", timeline_cap(&text, 160)),
    );
    Ok(ok_output(format!(
        "{id} 要求已追加（版本 {version}）：{text}\n已通知调度即时送进该事项的会话（它在跑则当下就能反应；送达记录见事项时间线；没在跑则下一轮开跑时带上）。\n排队中、将按新要求执行的任务：{}",
        if affected.is_empty() {
            "（无）".to_string()
        } else {
            affected.join("、")
        }
    )))
}

pub(crate) fn task_create(
    workspace: Option<&Path>,
    evolution_dir: Option<&Path>,
    store: Option<&Arc<Mutex<Store>>>,
    args: &Value,
) -> Result<ExecOutput, ToolBlock> {
    let dir = state_dir(workspace, evolution_dir, store)?;
    let issue_id = str_arg(args, "issueId")
        .or_else(|| str_arg(args, "issue_id"))
        .ok_or_else(|| deny(CODE_ARGS, "缺 issueId（所属事项编号 I-nnn）"))?;
    let kind = str_arg(args, "kind").unwrap_or_else(|| "investigate".into());
    check_enum(&kind, TASK_KINDS, "kind")?;
    let scope = str_arg(args, "scope").unwrap_or_else(|| "readonly".into());
    check_enum(&scope, TASK_SCOPES, "scope")?;
    let goal = str_arg(args, "goal").ok_or_else(|| deny(CODE_ARGS, "缺 goal（要达成什么）"))?;
    // v5.1：acceptance 可选——相信 worker 自己判断怎么算完成；有明确要求才写
    let acceptance = str_arg(args, "acceptance").unwrap_or_default();
    let mut issues = issue::read_issues(&dir);
    let i_idx = find_issue(&issues, &issue_id)?;
    let cur = issues[i_idx].clone();
    if cur.is_terminal() {
        return Err(deny(
            CODE_STATE,
            format!(
                "{issue_id} 已处于终态（{}），不能建任务；要重开请先 project_issue_update stage=received",
                issue::stage_label(&cur.stage)
            ),
        ));
    }
    // 2026-12-28（一事项一通道）：该事项已有事项会话在推进→不再给它派 worker 任务；
    // 同一件事两条通道会重复干活（I-067 实证：事项会话 169 步自查 + 两条 worker 任务
    // 做同一件事）。改卡/改 nextStep 用 project_issue_update（下轮自动注入给那个会话）
    let has_session = std::fs::read_to_string(dir.join("sessions.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .any(|s| {
            s["issueId"].as_str() == Some(issue_id.as_str())
                && s["sessionId"].as_str().is_some_and(|x| !x.is_empty())
        });
    if has_session {
        return Err(deny(
            CODE_STATE,
            format!(
                "{issue_id} 已有事项会话在推进（一事项一会话）：不要给它建 worker 任务。\
                 要推进就用 project_issue_update 改 stage/outcome/nextStep（下一轮自动注入给那个会话），\
                 要补充要求用 project_requirement_add。"
            ),
        ));
    }
    let priority = str_arg(args, "priority").unwrap_or_else(|| cur.priority.clone());
    check_enum(&priority, PRIORITIES, "priority")?;
    let max_minutes = args
        .get("maxMinutes")
        .and_then(|v| v.as_u64())
        .map(|v| (v as u32).clamp(1, TASK_MAX_MINUTES_CAP))
        .unwrap_or(30);
    let depends = str_list(args, "dependsOn").unwrap_or_default();
    let tasks = issue::read_tasks(&dir);
    let now = now_ms();
    let id = next_task_id(&tasks, &issue_id);
    let mut task = Task::new(&id, &issue_id, now);
    task.kind = kind.clone();
    task.scope = scope.clone();
    task.goal = goal.clone();
    task.acceptance = acceptance;
    task.priority = priority;
    task.depends_on = depends.clone();
    task.rev = cur.requirement_version;
    task.max_minutes = max_minutes;
    issue::append_task(&dir, &task).map_err(|e| deny(CODE_STATE, e))?;
    // 写回事项：任务号入 links、运行态置排队中、下一步=当前任务目标
    let mut item = cur.clone();
    item.links.task_ids.push(id.clone());
    if item.run_state != "paused" {
        item.run_state = "queued".into();
    }
    item.next_step = format!(
        "{}（排队中）",
        goal.chars().take(NEXT_STEP_GOAL_CAP).collect::<String>()
    );
    item.updated_at = now;
    issues[i_idx] = item;
    write_issues(&dir, &issues)?;
    timeline(
        &dir,
        &issue_id,
        "task.created",
        format!(
            "安排任务 {id}（{kind} · {scope} · 限 {max_minutes} 分钟）：{}",
            timeline_cap(&goal, 120)
        ),
    );
    Ok(ok_output(format!(
        "已建任务 {id}（{kind} · {scope} · 版本 {} · ≤{max_minutes} 分钟）：{goal}\n{}",
        task.rev,
        if depends.is_empty() {
            "已进入队列，具体由队列自动领取——回执一句就好，不要等待".to_string()
        } else {
            format!("等前置任务 {} 完成后再领取", depends.join("、"))
        }
    )))
}

pub(crate) fn task_cancel(
    workspace: Option<&Path>,
    evolution_dir: Option<&Path>,
    store: Option<&Arc<Mutex<Store>>>,
    args: &Value,
) -> Result<ExecOutput, ToolBlock> {
    let dir = state_dir(workspace, evolution_dir, store)?;
    let task_id = str_arg(args, "taskId")
        .or_else(|| str_arg(args, "task_id"))
        .ok_or_else(|| deny(CODE_ARGS, "缺 taskId（任务号 T-<事项号>-<序号>）"))?;
    let reason = str_arg(args, "reason").unwrap_or_default();
    let mut tasks = issue::read_tasks(&dir);
    let t_idx = tasks.iter().position(|t| t.id == task_id).ok_or_else(|| {
        deny(
            CODE_STATE,
            format!("任务 {task_id} 不存在（先用 project_snapshot 看任务）"),
        )
    })?;
    if !tasks[t_idx].is_queued() {
        return Err(deny(
            CODE_STATE,
            format!(
                "任务 {task_id} 已是 {}，不能取消（运行中的任务用 project_task_stop）",
                tasks[t_idx].status
            ),
        ));
    }
    let issue_id = tasks[t_idx].issue_id.clone();
    tasks[t_idx].status = "cancelled".into();
    issue::append_task(&dir, &tasks[t_idx]).map_err(|e| deny(CODE_STATE, e))?;
    // 事项没有别的可领取任务 → 运行态回「待安排」
    let mut idle = false;
    if !tasks
        .iter()
        .any(|t| t.issue_id == issue_id && t.is_queued())
    {
        let mut issues = issue::read_issues(&dir);
        if let Some(i) = issues.iter().position(|i| i.id == issue_id) {
            issues[i].run_state = "idle".into();
            if !issues[i].is_terminal() {
                issues[i].next_step = if reason.is_empty() {
                    format!("待安排（{task_id} 已取消）")
                } else {
                    format!("待安排（{task_id} 已取消：{reason}）")
                };
            }
            issues[i].updated_at = now_ms();
            write_issues(&dir, &issues)?;
            idle = true;
        }
    }
    timeline(
        &dir,
        &issue_id,
        "task.cancelled",
        if reason.is_empty() {
            format!("取消任务 {task_id}")
        } else {
            format!("取消任务 {task_id}：{}", timeline_cap(&reason, 120))
        },
    );
    Ok(ok_output(format!(
        "{task_id} 已取消{}{}",
        if reason.is_empty() {
            String::new()
        } else {
            format!("（{reason}）")
        },
        if idle {
            format!("；{issue_id} 已无待跑任务，运行态置「待安排」")
        } else {
            String::new()
        }
    )))
}

pub(crate) fn worker_note(
    workspace: Option<&Path>,
    evolution_dir: Option<&Path>,
    store: Option<&Arc<Mutex<Store>>>,
    session_id: &str,
    args: &Value,
) -> Result<ExecOutput, ToolBlock> {
    let dir = state_dir(workspace, evolution_dir, store)?;
    let text = str_arg(args, "text").ok_or_else(|| {
        deny(
            CODE_ARGS,
            "缺 text（一句进展：确认了什么 / 还差什么，≤200 字）",
        )
    })?;
    let Some((run_id, task_id)) = run_of(&dir, session_id, None) else {
        return Err(deny(
            CODE_STATE,
            "project_worker_note 只在被领取的任务会话里可用（claims.json 里没有本会话的领取记录）",
        ));
    };
    issue::append_progress(&dir, &run_id, "note", &text, now_ms())
        .map_err(|e| deny(CODE_STATE, e))?;
    Ok(ok_output(format!(
        "已记进展（{task_id} · {run_id}）：{}",
        text.chars().take(NOTE_CAP).collect::<String>()
    )))
}

// ── v5.1 负责人指挥工具（契约 §9 的 RT 面）────────────────────────────────────
//
// 停止/补充要动的是另一个会话（worker），那是壳的能力；RT 侧不直接碰别的会话，而是
// 写一条指令到 `directives.jsonl`，壳 tick（worker 在跑时 5s）消费后调自己的
// task_stop / task_adjust，文件改名为 .consumed（与 results/ 同一套防重）。查进展与
// 读成果是纯读文件，直接做。

/// 助手指令文件（RT 写、壳消费）
fn directives_path(dir: &Path) -> PathBuf {
    dir.join("directives.jsonl")
}

fn append_directive(dir: &Path, v: &Value) -> Result<(), ToolBlock> {
    let line = serde_json::to_string(v).map_err(|e| deny(CODE_STATE, format!("序列化指令失败：{e}")))?;
    let path = directives_path(dir);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| deny(CODE_STATE, format!("建目录失败：{e}")))?;
    }
    use std::io::Write;
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| deny(CODE_STATE, format!("打开指令文件失败：{e}")))?;
    writeln!(f, "{line}").map_err(|e| deny(CODE_STATE, format!("写指令失败：{e}")))
}

pub fn task_stop_def() -> ToolDef {
    def(
        "project_task_stop",
        "停掉正在运行的任务（用户说先停/方向不对/已不需要）。只对正在执行的任务有效；排队中的用 \
         project_task_cancel。停止是异步的：写入指令后最多几秒生效，回执说明是否已请求停止。",
        json!({
            "type": "object",
            "properties": {
                "taskId": { "type": "string", "description": "任务号" },
                "reason": { "type": "string", "description": "为什么停（给用户看）" }
            },
            "required": ["taskId"]
        }),
        false,
    )
}

pub(crate) fn task_stop(
    workspace: Option<&Path>,
    evolution_dir: Option<&Path>,
    store: Option<&Arc<Mutex<Store>>>,
    args: &Value,
) -> Result<ExecOutput, ToolBlock> {
    let dir = state_dir(workspace, evolution_dir, store)?;
    let task_id = str_arg(args, "taskId")
        .or_else(|| str_arg(args, "task_id"))
        .ok_or_else(|| deny(CODE_ARGS, "缺 taskId"))?;
    let reason = str_arg(args, "reason").unwrap_or_default();
    let claims = read_claims(&dir);
    let Some(c) = claims.claims.get(&task_id) else {
        return Err(deny(CODE_STATE, format!("任务 {task_id} 没有领取记录（还没被领走）——排队中的用 project_task_cancel")));
    };
    if c.state != "running" {
        return Err(deny(
            CODE_STATE,
            format!("任务 {task_id} 已不在运行（{}）", c.state),
        ));
    }
    append_directive(
        &dir,
        &json!({
            "at": now_ms(), "kind": "stop", "source": "lead",
            "taskId": task_id, "runId": c.run_id, "sessionId": c.session_id,
            "reason": reason,
        }),
    )?;
    Ok(ok_output(format!(
        "已请求停止 {task_id}（run {}）——几秒内生效；生效后会有任务结果回报。{}",
        c.run_id,
        if reason.is_empty() { String::new() } else { format!("理由：{reason}") }
    )))
}

pub fn task_adjust_def() -> ToolDef {
    def(
        "project_task_adjust",
        "给正在运行的任务补一句话（用户补充要求/改方向/提醒注意什么）。运行中会直接投递给 worker；\
         已结束则记下、下次安排时带上。",
        json!({
            "type": "object",
            "properties": {
                "taskId": { "type": "string", "description": "任务号" },
                "text": { "type": "string", "description": "补充内容（一句话，直接给 worker 看）" }
            },
            "required": ["taskId", "text"]
        }),
        false,
    )
}

pub(crate) fn task_adjust(
    workspace: Option<&Path>,
    evolution_dir: Option<&Path>,
    store: Option<&Arc<Mutex<Store>>>,
    args: &Value,
) -> Result<ExecOutput, ToolBlock> {
    let dir = state_dir(workspace, evolution_dir, store)?;
    let task_id = str_arg(args, "taskId")
        .or_else(|| str_arg(args, "task_id"))
        .ok_or_else(|| deny(CODE_ARGS, "缺 taskId"))?;
    let text = str_arg(args, "text")
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .ok_or_else(|| deny(CODE_ARGS, "缺 text（要补充什么）"))?;
    let claims = read_claims(&dir);
    let Some(c) = claims.claims.get(&task_id) else {
        return Err(deny(CODE_STATE, format!("任务 {task_id} 没有领取记录——还没被领走，用 project_requirement_add 挂到事项上")));
    };
    append_directive(
        &dir,
        &json!({
            "at": now_ms(), "kind": "adjust", "source": "lead",
            "taskId": task_id, "runId": c.run_id, "sessionId": c.session_id,
            "text": text,
        }),
    )?;
    Ok(ok_output(format!(
        "已投递补充给 {task_id}（{}）：{}",
        if c.state == "running" { "运行中，几秒内送达" } else { "已结束，记下待下次安排时带上" },
        text.chars().take(NOTE_CAP).collect::<String>()
    )))
}

pub fn worker_recent_def() -> ToolDef {
    def(
        "project_worker_recent",
        "看某个任务最近几条进展（用户问「做到哪了」）。返回 worker 主动记的进展行 + 当前运行态；\
         为空不代表没在干活，只代表它没记。",
        json!({
            "type": "object",
            "properties": {
                "taskId": { "type": "string", "description": "任务号" },
                "limit": { "type": "integer", "description": "几条（缺省 5）" }
            },
            "required": ["taskId"]
        }),
        true,
    )
}

pub(crate) fn worker_recent(
    workspace: Option<&Path>,
    evolution_dir: Option<&Path>,
    store: Option<&Arc<Mutex<Store>>>,
    args: &Value,
) -> Result<ExecOutput, ToolBlock> {
    let dir = state_dir(workspace, evolution_dir, store)?;
    let task_id = str_arg(args, "taskId")
        .or_else(|| str_arg(args, "task_id"))
        .ok_or_else(|| deny(CODE_ARGS, "缺 taskId"))?;
    let limit = args
        .get("limit")
        .and_then(|v| v.as_u64())
        .unwrap_or(5)
        .clamp(1, 20) as usize;
    let claims = read_claims(&dir);
    let Some(c) = claims.claims.get(&task_id) else {
        return Err(deny(CODE_STATE, format!("任务 {task_id} 还没有领取记录")));
    };
    let lines = issue::recent_progress(&dir, &c.run_id, limit);
    let mut s = format!(
        "{task_id} · run {} · 态 {} · 执行者 {}",
        c.run_id, c.state, c.worker
    );
    if lines.is_empty() {
        s.push_str("\n（还没记进展）");
    } else {
        for l in &lines {
            s.push_str(&format!("\n{} {}", l.kind, l.text));
        }
    }
    Ok(ok_output(s))
}

pub fn task_result_def() -> ToolDef {
    def(
        "project_task_result",
        "读某个任务的完整工作成果（结论/证据/产物/测试数）——任务结果回报里的摘要不够时用这个。\
         已消费的结果也能读。",
        json!({
            "type": "object",
            "properties": {
                "taskId": { "type": "string", "description": "任务号" }
            },
            "required": ["taskId"]
        }),
        true,
    )
}

pub(crate) fn task_result(
    workspace: Option<&Path>,
    evolution_dir: Option<&Path>,
    store: Option<&Arc<Mutex<Store>>>,
    args: &Value,
) -> Result<ExecOutput, ToolBlock> {
    let dir = state_dir(workspace, evolution_dir, store)?;
    let task_id = str_arg(args, "taskId")
        .or_else(|| str_arg(args, "task_id"))
        .ok_or_else(|| deny(CODE_ARGS, "缺 taskId"))?;
    // 壳消费后会把 <id>.json 改名 <id>.json.consumed——两处都找
    let p = issue::result_path(&dir, &task_id);
    let path = if p.exists() {
        p
    } else {
               let c = p.with_extension("json.consumed");
        if c.exists() {
            c
        } else {
            return Err(deny(CODE_STATE, format!("任务 {task_id} 还没有结果（没做完，或不是本项目的任务）")));
        }
    };
    let raw = fs::read_to_string(&path).map_err(|e| deny(CODE_STATE, format!("读结果失败：{e}")))?;
    let v: Value = serde_json::from_str(&raw).map_err(|e| deny(CODE_STATE, format!("结果不是合法 JSON：{e}")))?;
    Ok(ok_output(serde_json::to_string_pretty(&v).unwrap_or(raw)))
}

pub(crate) fn task_finish(
    workspace: Option<&Path>,
    evolution_dir: Option<&Path>,
    store: Option<&Arc<Mutex<Store>>>,
    session_id: &str,
    // executor 直接给 runId（无会话可反查）；会话路径传 None
    run_id_hint: Option<&str>,
    args: &Value,
) -> Result<ExecOutput, ToolBlock> {
    let dir = state_dir(workspace, evolution_dir, store)?;
    let task_id = str_arg(args, "taskId")
        .or_else(|| str_arg(args, "task_id"))
        .ok_or_else(|| deny(CODE_ARGS, "缺 taskId（任务号）"))?;
    let outcome = str_arg(args, "outcome").ok_or_else(|| deny(CODE_ARGS, "缺 outcome"))?;
    check_enum(&outcome, WORKER_OUTCOMES, "outcome")?;
    let summary =
        str_arg(args, "summary").ok_or_else(|| deny(CODE_ARGS, "缺 summary（结论，别编通过）"))?;
    let evidence = str_list(args, "evidence").unwrap_or_default();
    let artifacts = str_list(args, "artifacts").unwrap_or_default();
    let tests_passed = args
        .get("testsPassed")
        .and_then(|v| v.as_u64())
        .map(|v| v as u32);
    let tasks = issue::read_tasks(&dir);
    let t_idx = tasks.iter().position(|t| t.id == task_id).ok_or_else(|| {
        deny(
            CODE_STATE,
            format!("任务 {task_id} 不存在（先说清是哪一项任务）"),
        )
    })?;
    let (run_id, _) = run_id_hint
        .map(|r| (r.to_string(), task_id.clone()))
        .or_else(|| run_of(&dir, session_id, Some(&task_id)))
        .unwrap_or_default();
    let now = now_ms();
    let passed = TASK_DONE_OUTCOMES.contains(&outcome.as_str());
    let result = TaskResult {
        task_id: task_id.clone(),
        run_id: run_id.clone(),
        outcome: outcome.clone(),
        summary: summary.clone(),
        evidence,
        artifacts,
        tests_passed,
        finished_at: now,
    };
    issue::write_json_atomic(&issue::result_path(&dir, &task_id), &result)
        .map_err(|e| deny(CODE_STATE, e))?;
    let mut task = tasks[t_idx].clone();
    task.status = if passed { "done" } else { "failed" }.into();
    issue::append_task(&dir, &task).map_err(|e| deny(CODE_STATE, e))?;
    if !run_id.is_empty() {
        issue::append_progress(
            &dir,
            &run_id,
            "phase",
            &format!(
                "收尾：{} — {}",
                issue::outcome_label(&outcome),
                summary.chars().take(NOTE_CAP).collect::<String>()
            ),
            now,
        )
        .map_err(|e| deny(CODE_STATE, e))?;
    }
    // v5.1：不再自动派生验证任务——相信模型的完成判断，验证是助手按事情性质自己安排的
    // 可选手段（project_task_create kind=verify），不是每个实施任务必经的环节
    Ok(ok_output(format!(
        "{task_id} 已收尾：{}（{}）· 结果已写 results/{task_id}.json\n{}",
        issue::outcome_label(&outcome),
        task.status,
        summary
    )))
}

// ── 跟进提醒与项目文档（契约 §11 / §14）────────────────────────────────────

pub(crate) fn followup_set(
    workspace: Option<&Path>,
    evolution_dir: Option<&Path>,
    store: Option<&Arc<Mutex<Store>>>,
    args: &Value,
) -> Result<ExecOutput, ToolBlock> {
    let dir = state_dir(workspace, evolution_dir, store)?;
    let text =
        str_arg(args, "text").ok_or_else(|| deny(CODE_ARGS, "缺 text（到点要做什么，一句话）"))?;
    if text.chars().count() > FOLLOWUP_TEXT_CAP {
        return Err(deny(
            CODE_ARGS,
            format!("text 超过 {FOLLOWUP_TEXT_CAP} 字符——一句话写清到点要做什么"),
        ));
    }
    let in_minutes = args.get("inMinutes").and_then(|v| v.as_u64());
    let at_arg = args.get("at").and_then(|v| v.as_i64());
    let now = now_ms();
    // inMinutes 与 at 二选一（同时给= 8002：模型想混用时宁可让它重填，不替它猜）
    let at = match (in_minutes, at_arg) {
        (Some(_), Some(_)) => {
            return Err(deny(
                CODE_ARGS,
                "inMinutes 与 at 二选一，不要同时给（近处用 inMinutes，绝对时刻用 at）",
            ))
        }
        (Some(m), None) => {
            if m == 0 || m > FOLLOWUP_MAX_MINUTES as u64 {
                return Err(deny(
                    CODE_ARGS,
                    format!("inMinutes 取 1..={FOLLOWUP_MAX_MINUTES}（最长 7 天）"),
                ));
            }
            now + (m as i64) * 60_000
        }
        (None, Some(a)) => {
            if a <= now {
                return Err(deny(
                    CODE_ARGS,
                    "at 已经过去——给未来的 epoch 毫秒，或改用 inMinutes",
                ));
            }
            a
        }
        (None, None) => {
            return Err(deny(
                CODE_ARGS,
                "缺 inMinutes 或 at（二选一：多少分钟后 / 绝对时刻）",
            ))
        }
    };
    let mut list = read_followups(&dir);
    let id = next_followup_id(&list);
    list.push(Followup {
        id: id.clone(),
        at,
        text: text.clone(),
        created_by: "agent".into(),
    });
    issue::write_json_atomic(&followups_path(&dir), &list).map_err(|e| deny(CODE_STATE, e))?;
    Ok(ok_output(format!(
        "{id} 已排期：{}后提醒「{text}」\n（到点系统以【定时汇报】叫醒你，按这条要求汇总）",
        human_delay(at - now)
    )))
}

pub(crate) fn doc_list(
    workspace: Option<&Path>,
    evolution_dir: Option<&Path>,
    store: Option<&Arc<Mutex<Store>>>,
    _args: &Value,
) -> Result<ExecOutput, ToolBlock> {
    let dir = state_dir(workspace, evolution_dir, store)?;
    let mut out = String::from("项目文档（project_doc_get 读全文，project_doc_update 整份替换）：");
    for doc in PROJECT_DOCS {
        let name = super::evolution::doc_file(doc).unwrap_or(doc);
        let body = super::evolution::read_doc(&dir.join(name));
        let state = if body.trim().is_empty() {
            "（空）".to_string()
        } else {
            format!("{} 字符", body.chars().count())
        };
        out.push_str(&format!("\n- {doc}（{name}）：{state}"));
    }
    out.push_str("\n只在用户明确要求改目标/原则/知识时才写，不要主动重写。");
    Ok(ok_output(out))
}

pub(crate) fn doc_get(
    workspace: Option<&Path>,
    evolution_dir: Option<&Path>,
    store: Option<&Arc<Mutex<Store>>>,
    args: &Value,
) -> Result<ExecOutput, ToolBlock> {
    let dir = state_dir(workspace, evolution_dir, store)?;
    let name = doc_file_arg(args)?;
    let body = super::evolution::read_doc(&dir.join(name));
    if body.trim().is_empty() {
        return Ok(ok_output(format!(
            "{name} 还是空的——用户明确要求时可以用 project_doc_update 写（现在先按项目现状判断）"
        )));
    }
    Ok(ok_output(body))
}

pub(crate) fn doc_update(
    workspace: Option<&Path>,
    evolution_dir: Option<&Path>,
    store: Option<&Arc<Mutex<Store>>>,
    args: &Value,
) -> Result<ExecOutput, ToolBlock> {
    let dir = state_dir(workspace, evolution_dir, store)?;
    let name = doc_file_arg(args)?;
    let text = args
        .get("text")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| deny(CODE_ARGS, "缺 text（整份文档正文，Markdown）"))?;
    let chars = text.chars().count();
    if chars > super::evolution::DOC_CAP {
        return Err(deny(
            CODE_ARGS,
            format!("text 超过 {} 字符，请精简", super::evolution::DOC_CAP),
        ));
    }
    // 与 evolution_update_doc 同一落盘函数与同一份文件（契约 §14：不另建一份）
    super::evolution::write_atomic(&dir.join(name), &format!("{text}\n"))?;
    Ok(ok_output(format!(
        "已更新 {name}（{chars} 字符）——只改了这一份，其余文档没动"
    )))
}

// ── 决策卡（问用户）────────────────────────────────────────────────────────

/// 决策卡目录：与 evolution_* 同一份 `{state_dir}/decisions`（壳侧「决策」页与
/// 「需要你决定」都从这读；定夺走 evolution_decide）
fn decisions_dir(dir: &Path) -> PathBuf {
    dir.join("decisions")
}

/// 已有决策卡（坏文件跳过——只为算编号与待定夺数）
fn read_decisions(dir: &Path) -> Vec<Value> {
    let mut out: Vec<Value> = fs::read_dir(decisions_dir(dir))
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
                .filter_map(|e| fs::read_to_string(e.path()).ok())
                .filter_map(|raw| serde_json::from_str::<Value>(&raw).ok())
                .collect()
        })
        .unwrap_or_default();
    out.sort_by_key(|d| d["createdAt"].as_i64().unwrap_or(0));
    out
}

/// 下一个决策编号 D-nnn（按盘上已有最大号 +1，坏文件不影响）
fn next_decision_id(dir: &Path) -> String {
    let max = read_decisions(dir)
        .iter()
        .filter_map(|d| d["id"].as_str())
        .filter_map(|id| id.strip_prefix("D-"))
        .filter_map(|n| n.parse::<u32>().ok())
        .max()
        .unwrap_or(0);
    format!("D-{:03}", max + 1)
}

/// 项目预算里的待决策上限（project.json 由壳写；读不到按 6）
fn pending_decision_cap(dir: &Path) -> u32 {
    fs::read_to_string(dir.join("project.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| v["budget"]["maxPendingDecisions"].as_u64())
        .map(|v| v as u32)
        .unwrap_or(6)
}

/// 建一张决策卡并把事项置「等你决定」（D57 v7 §问人：负责人轮是无人值守，
/// ask_user 不在面，问用户只能落到这张落盘的卡上——重启后它仍在，定夺会叫醒负责人）
pub(crate) fn decision_request(
    workspace: Option<&Path>,
    evolution_dir: Option<&Path>,
    store: Option<&Arc<Mutex<Store>>>,
    args: &Value,
) -> Result<ExecOutput, ToolBlock> {
    let dir = state_dir(workspace, evolution_dir, store)?;
    let issue_id = str_arg(args, "issueId")
        .ok_or_else(|| deny(CODE_ARGS, "缺 issueId（事项编号 I-nnn）"))?;
    let title = str_arg(args, "title").ok_or_else(|| deny(CODE_ARGS, "缺 title"))?;
    let why = str_arg(args, "whyUser")
        .ok_or_else(|| deny(CODE_ARGS, "缺 whyUser（为什么必须由用户决定）"))?;
    let options: Vec<Value> = args
        .get("options")
        .and_then(|o| o.as_array())
        .ok_or_else(|| deny(CODE_ARGS, "缺 options"))?
        .iter()
        .map(|o| {
            json!({
                "label": o.get("label").and_then(|v| v.as_str()).unwrap_or("").trim(),
                "description": o.get("description").and_then(|v| v.as_str()).unwrap_or("").trim(),
                "tradeoff": o.get("tradeoff").and_then(|v| v.as_str()).unwrap_or("").trim(),
            })
        })
        .collect();
    if options.len() < 2
        || options
            .iter()
            .any(|o| o["label"].as_str().unwrap_or("").is_empty())
    {
        return Err(deny(CODE_ARGS, "options 至少 2 项且每项须有 label"));
    }
    let recommendation = args.get("recommendation").and_then(|v| v.as_u64());
    if let Some(r) = recommendation {
        if r as usize >= options.len() {
            return Err(deny(CODE_ARGS, "recommendation 越界"));
        }
    }
    let severity = str_arg(args, "severity").unwrap_or_else(|| "normal".into());
    if !matches!(severity.as_str(), "normal" | "high") {
        return Err(deny(
            CODE_ARGS,
            format!("未知 severity「{severity}」（normal|high）"),
        ));
    }
    // 2026-12-29 授权门：卡上写清「用户点选后放行什么」（implement 改代码 / push 推送 /
    // external 对外发送、发布、部署）——壳 decide 时并进事项的 grants，工具层据此放行
    let grants: Vec<String> = args
        .get("grants")
        .and_then(|g| g.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    if let Some(bad) = grants
        .iter()
        .find(|g| !issue::ISSUE_GRANTS.contains(&g.as_str()))
    {
        return Err(deny(
            CODE_ARGS,
            format!(
                "grants「{bad}」不在取值内（implement 改代码 / push 推送 / external 对外发送、发布、部署）"
            ),
        ));
    }
    let mut issues = issue::read_issues(&dir);
    let idx = find_issue(&issues, &issue_id)?;
    if issues[idx].is_terminal() {
        return Err(deny(
            CODE_STATE,
            format!(
                "{issue_id} 已处于终态（{}），不能对它建决策卡；要重开请先 project_issue_update stage=received",
                issue::stage_label(&issues[idx].stage)
            ),
        ));
    }
    let pending = read_decisions(&dir)
        .iter()
        .filter(|d| d["status"].as_str() == Some("pending"))
        .count() as u32;
    let cap = pending_decision_cap(&dir);
    if severity != "high" && pending >= cap {
        return Err(deny(
            CODE_STATE,
            format!(
                "待用户定夺的决策已有 {pending} 条（上限 {cap}），先推进别的事项或合并问题；情况紧急可标 severity=high"
            ),
        ));
    }
    let now = now_ms();
    let did = next_decision_id(&dir);
    let card = json!({
        "id": did,
        "title": title.chars().take(120).collect::<String>(),
        "whyUser": why,
        "options": options,
        "recommendation": recommendation,
        "note": str_arg(args, "note").unwrap_or_default(),
        "opportunityId": "",
        "proposalId": "",
        "issueId": issue_id,
        "status": "pending",
        "resolution": Value::Null,
        "createdAt": now,
        "resolvedAt": Value::Null,
        "severity": severity,
        "kind": "other",
        "grants": grants,
    });
    let dd = decisions_dir(&dir);
    fs::create_dir_all(&dd).map_err(|e| deny(CODE_STATE, format!("建决策目录失败: {e}")))?;
    super::evolution::write_atomic(
        &dd.join(format!("{did}.json")),
        &serde_json::to_string_pretty(&card).unwrap_or_default(),
    )?;
    // 事项置「等你决定」：不再领取任务；nextStep 指向这张卡（未结束事项必须有下一步）
    let mut next = issues[idx].clone();
    next.run_state = "waiting_decision".into();
    next.next_step = format!("等你定夺 {did}：{title}");
    next.updated_at = now;
    issues[idx]
        .check_transition(&next)
        .map_err(|e| deny(CODE_STATE, e))?;
    issues[idx] = next;
    write_issues(&dir, &issues)?;
    timeline(
        &dir,
        &issue_id,
        "decision.requested",
        format!("需要你决定 {did}：{}", timeline_cap(&title, 120)),
    );
    Ok(ok_output(format!(
        "已建决策卡 {did}「{title}」（{} 个选项{}{}{}），事项 {issue_id} 置「等你决定」；用户定夺后壳会叫醒你。别等待——一句话回执结束回合。",
        options.len(),
        recommendation
            .map(|r| format!("，推荐第 {} 项", r + 1))
            .unwrap_or_default(),
        if severity == "high" { "，标注紧急" } else { "" },
        if grants.is_empty() {
            String::new()
        } else {
            format!(
                "；用户点选后放行：{}",
                grants
                    .iter()
                    .map(|g| issue::grant_label(g))
                    .collect::<Vec<_>>()
                    .join(" · ")
            )
        },
    )))
}

pub fn decision_request_def() -> ToolDef {
    def(
        "project_decision_request",
        "请用户拍板时建一张决策卡：用户会在项目页「需要你决定」看到它并选项作答；写盘\
         （decisions/D-nnn.json）并把事项置 runState=waiting_decision（该事项不再领取任务），\
         用户定夺后壳会叫醒你（触发：用户已对决策作出定夺）。硬规矩：options 至少 2 项且\
         每项须有 label；自主度 confirm 的事项在转折点（方案选型 / 实施前 / 关单前）必须\
         建卡，不能只在 nextStep 里写「等你拍板」。待决策已到项目上限时先推进别的事项。\
         授权门：事项改代码（implement）/ 推送（push）/ 对外发送·发布·部署（external）都要用户\
         先批准——被拦（8030 授权）或实施前要确认时，在这张卡的 grants 里写清点选后放行哪几类，\
         选项文字里说清要做什么；用户点选后工具层自动放行。",
        json!({
            "type": "object",
            "properties": {
                "issueId": { "type": "string", "description": "所属事项编号 I-nnn" },
                "title": { "type": "string", "description": "要用户决定什么（一句话，≤120 字）" },
                "whyUser": { "type": "string", "description": "为什么必须由用户决定（一两句）" },
                "options": {
                    "type": "array",
                    "description": "可选方案（至少 2 项）；每项 label 必填，description/tradeoff 写清是什么与代价",
                    "items": {
                        "type": "object",
                        "properties": {
                            "label": { "type": "string" },
                            "description": { "type": "string" },
                            "tradeoff": { "type": "string" }
                        },
                        "required": ["label"]
                    }
                },
                "recommendation": { "type": "integer", "description": "推荐第几项（0 起；可选）" },
                "note": { "type": "string", "description": "补充说明（可选）" },
                "severity": { "type": "string", "enum": ["normal", "high"], "description": "normal（默认）| high（紧急，不受待决策上限约束）" },
                "grants": {
                    "type": "array",
                    "items": { "type": "string", "enum": ["implement", "push", "external"] },
                    "description": "用户点选后放行的范围（可选）：implement=改代码与提交 · push=推送到远端 · external=对外发送/评论/发布/部署"
                }
            },
            "required": ["issueId", "title", "whyUser", "options"]
        }),
        false,
    )
}
