//! D57 v5 项目运行数据模型：事项（Issue）/ 任务（Task）/ 领取（Claim）与三维状态机。
//!
//! 契约见 `out/d57-v5-contract.md`（§1 文件所有权、§2 事项、§3 任务、§4 领取、§7 调度）。
//! 本模块只放**双方都要理解的数据形状与判定规则**：RT 侧工具用它写盘与校验，壳侧
//! 调度器按同一份契约读盘（壳是独立 Cargo workspace，不引用本 crate，只共用 JSON 形状）。
//!
//! 三维状态是 v5 的核心：`stage` 说明做到哪一步，`run_state` 说明现在能不能继续，
//! `outcome` 说明当前成果如何——三者独立，不能用一个大枚举糊过去（一个事项可能
//! 「实施中 · 已暂停 · 部分完成」）。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

// ── 三维状态的取值与中文名 ──────────────────────────────────────────────────

/// 工作阶段（做到哪一步了）
pub const ISSUE_STAGES: [&str; 12] = [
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

/// 运行状态（现在能不能继续）
pub const ISSUE_RUN_STATES: [&str; 9] = [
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

/// 2026-12-29 授权门：用户批准后事项才被允许做的三类动作（调查/读/搜/构建测试不受限）
pub const ISSUE_GRANTS: [&str; 3] = ["implement", "push", "external"];

/// 授权范围的人读名
pub fn grant_label(grant: &str) -> &'static str {
    match grant {
        "implement" => "改代码",
        "push" => "推送",
        "external" => "对外发送/发布/部署",
        _ => "未知",
    }
}

/// 工作结果（当前成果如何）。`completed` = 执行方报完成即完成（v5.1：相信模型的
/// 完成判断）；`verified` = 确有独立验证通过——两者是「说法不同」不是「高低之分」
pub const ISSUE_OUTCOMES: [&str; 11] = [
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

/// 允许把阶段推到「已完成」的结果集（工具层校验）。v5.1 起相信模型的完成判断：
/// `completed`（执行方报完成）与 `verified`（有独立验证）同等放行——验证是模型可选的
/// 手段，不是系统强制的必经环节；只拦「做了一半/失败/需要人」这类明显没收口的结果
pub const DONE_OUTCOMES: [&str; 3] = ["completed", "verified", "no_change_needed"];

/// 阶段中文名（界面与汇报用；引擎与壳同一份措辞）
pub fn stage_label(stage: &str) -> &'static str {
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

/// 运行状态中文名
pub fn run_state_label(state: &str) -> &'static str {
    match state {
        "idle" => "待安排",
        "queued" => "排队中",
        "running" => "运行中",
        "waiting_dependency" => "等待依赖",
        "waiting_decision" => "等你决定",
        "blocked" => "受阻",
        "paused" => "已暂停",
        "ended" => "已结束",
        _ => "未知",
    }
}

/// 优先级中文名（界面与时间线用）
pub fn priority_label(priority: &str) -> &'static str {
    match priority {
        "high" => "高",
        "low" => "低",
        _ => "中",
    }
}

/// 结果中文名
pub fn outcome_label(outcome: &str) -> &'static str {
    match outcome {
        "none" => "暂无结论",
        "confirmed" => "已确认",
        "not_reproduced" => "未复现",
        "no_change_needed" => "无需改动",
        "completed" => "已完成",
        "partial" => "部分完成",
        "failed" => "执行失败",
        "verify_failed" => "验证失败",
        "verified" => "验证通过",
        "needs_human" => "待人工确认",
        _ => "未知",
    }
}

// ── 数据形状 ────────────────────────────────────────────────────────────────

/// 用户/助手追加的一条要求（只追加不改写；`consumed` 由助手在消化后置 true）
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Requirement {
    pub at: i64,
    pub text: String,
    /// user | agent
    pub source: String,
    pub consumed: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PlanStep {
    pub id: String,
    pub title: String,
    /// todo | doing | done | dropped
    pub status: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Plan {
    pub steps: Vec<PlanStep>,
    pub updated_at: i64,
}

/// 与 v4 已有对象（机会/提案/决策）的关联
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Links {
    pub opportunity_id: String,
    pub proposal_id: String,
    pub decision_ids: Vec<String>,
    pub task_ids: Vec<String>,
}

/// 事项：项目里的一件「要做的事」，用户关心的最小单位
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Issue {
    pub id: String,
    pub title: String,
    /// defect | improvement | research | maintenance | question
    pub kind: String,
    /// user | agent | patrol
    pub source: String,
    /// high | normal | low
    pub priority: String,
    pub stage: String,
    pub run_state: String,
    pub outcome: String,
    pub requirements: Vec<Requirement>,
    pub requirement_version: u32,
    pub plan: Plan,
    pub links: Links,
    /// 未结束的事项必须有下一步（调度器一致性检查用）
    pub next_step: String,
    pub pause_reason: String,
    pub summary: String,
    /// D57 v6 §3.1：下次该推进这张卡的时刻（epoch ms）。负责人自己设（一小时后/
    /// 明天再看）；null=等结果/等任务，壳按隐式规则兜底
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_check_at: Option<i64>,
    /// D57 v6 §3.1 自主度：free（默认，负责人自己定方向自己关单）/ confirm
    /// （方案选型、实施前、关单前要用户点头）/ hold（用户说先停）。空串亦按 free
    pub auto_state: String,
    /// 2026-12-29 授权门：用户已批准的范围（ISSUE_GRANTS：implement 改代码与提交 /
    /// push 推送到远端 / external 对外发送、发布、部署）。只由用户定夺带 grants 的
    /// 决策卡时追加（壳 decide），事项会话与助手都不能自授；工具层按它放行
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub grants: Vec<String>,
    /// D61（2026-12-29）：这件事是否源自用户在对话里的提问/指派。true=有人在
    /// 对话页等结论——收尾时结论必须回投发起对话（壳按它路由收尾通知，见 D61
    /// §8 来源信号）；false=自主/巡检来源，成功收尾只落卡面与时间线。写入方是
    /// project_issue_create（负责人分诊时置位）；serde 缺省 false，存量兼容
    pub asked_in_chat: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

impl Issue {
    pub fn new(id: &str, title: &str, now: i64) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            kind: "defect".into(),
            source: "user".into(),
            priority: "normal".into(),
            stage: "received".into(),
            run_state: "idle".into(),
            outcome: "none".into(),
            requirement_version: 1,
            next_step: "确定处理方式".into(),
            auto_state: "free".into(),
            created_at: now,
            updated_at: now,
            ..Default::default()
        }
    }

    /// 是否终态（不再领取任务、不再要求下一步）
    pub fn is_terminal(&self) -> bool {
        matches!(self.stage.as_str(), "done" | "cancelled")
    }

    /// 自主度（空串/未知值一律按 free）：决定这张卡能不能自己走到底
    pub fn auto_state(&self) -> &str {
        match self.auto_state.as_str() {
            "confirm" => "confirm",
            "hold" => "hold",
            _ => "free",
        }
    }

    /// 能否领取新任务（契约 §7 规则 2）
    pub fn can_take_work(&self) -> bool {
        !self.is_terminal()
            && !matches!(self.run_state.as_str(), "paused" | "waiting_decision")
    }

    /// 追加一条要求（版本 +1）。返回新版本号
    pub fn push_requirement(&mut self, text: &str, source: &str, now: i64) -> u32 {
        self.requirements.push(Requirement {
            at: now,
            text: text.trim().to_string(),
            source: source.into(),
            consumed: false,
        });
        self.requirement_version = self.requirement_version.saturating_add(1);
        self.updated_at = now;
        self.requirement_version
    }

    /// 校验一次状态变更是否合法（工具层调用；Err 里的文案直接回给模型）
    pub fn check_transition(&self, next: &Issue) -> Result<(), String> {
        if !ISSUE_STAGES.contains(&next.stage.as_str()) {
            return Err(format!(
                "stage「{}」不在允许取值内：{}",
                next.stage,
                ISSUE_STAGES.join(" / ")
            ));
        }
        if !ISSUE_RUN_STATES.contains(&next.run_state.as_str()) {
            return Err(format!(
                "runState「{}」不在允许取值内：{}",
                next.run_state,
                ISSUE_RUN_STATES.join(" / ")
            ));
        }
        if !ISSUE_OUTCOMES.contains(&next.outcome.as_str()) {
            return Err(format!(
                "outcome「{}」不在允许取值内：{}",
                next.outcome,
                ISSUE_OUTCOMES.join(" / ")
            ));
        }
        // 已完成必须有过硬的成果（防「自己觉得做完了」）
        if next.stage == "done" && !DONE_OUTCOMES.contains(&next.outcome.as_str()) {
            return Err(format!(
                "阶段推到「已完成」需要 outcome 为 completed（执行方报完成）、verified 或 no_change_needed（当前 {}）——partial/failed 要先把活干完或关掉事项",
                next.outcome
            ));
        }
        // 终态不可再往前推（要重开就显式回到 received，并保留历史）
        if self.is_terminal() && !next.is_terminal() && next.stage != "received" {
            return Err(format!(
                "事项已处于终态（{}），重开请把 stage 置 received",
                stage_label(&self.stage)
            ));
        }
        // 暂停必须说明原因（否则助手自己都不知道为什么停着）
        if next.run_state == "paused" && next.pause_reason.trim().is_empty() {
            return Err("runState=paused 时必须给 pauseReason".into());
        }
        // 非终态必须有下一步
        if !next.is_terminal() && next.next_step.trim().is_empty() {
            return Err("未结束的事项必须有 nextStep（例如「技术分析调查中」「等你选择方案」）".into());
        }
        Ok(())
    }
}

/// 任务：为解决事项安排的一项具体工作
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Task {
    pub id: String,
    pub issue_id: String,
    /// investigate | design | implement | verify | review | research
    pub kind: String,
    pub goal: String,
    /// readonly | workspace | isolated-worktree
    pub scope: String,
    pub acceptance: String,
    pub priority: String,
    pub depends_on: Vec<String>,
    /// 派发时的 requirementVersion 快照（要求变了旧结果不能覆盖新指令）
    pub rev: u32,
    /// queued | done | failed | cancelled
    pub status: String,
    pub max_minutes: u32,
    pub created_at: i64,
}

impl Task {
    pub fn new(id: &str, issue_id: &str, now: i64) -> Self {
        Self {
            id: id.into(),
            issue_id: issue_id.into(),
            kind: "investigate".into(),
            scope: "readonly".into(),
            priority: "normal".into(),
            rev: 1,
            status: "queued".into(),
            max_minutes: 30,
            created_at: now,
            ..Default::default()
        }
    }

    pub fn is_queued(&self) -> bool {
        self.status == "queued"
    }

    /// 写类任务（同事项内与其它写任务互斥，契约 §7 规则 6）
    pub fn is_writer(&self) -> bool {
        self.scope != "readonly"
    }
}

/// 领取记录（壳写，RT 只读）
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Claim {
    pub task_id: String,
    pub run_id: String,
    pub session_id: String,
    pub worker: String,
    pub attempt: u32,
    pub leased_at: i64,
    pub heartbeat_at: i64,
    /// running | done | failed | cancelled | lost
    pub state: String,
    pub ended_at: Option<i64>,
    pub error: String,
}

/// claims.json 整体
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ClaimsFile {
    pub version: u32,
    pub claims: BTreeMap<String, Claim>,
}

impl ClaimsFile {
    /// 正在运行的 claim（同任务重复领取的唯一判据）
    pub fn running_of(&self, task_id: &str) -> Option<&Claim> {
        self.claims
            .get(task_id)
            .filter(|c| c.state == "running")
    }
}

/// 工作进展行（`progress/<runId>.jsonl`）
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProgressLine {
    pub at: i64,
    pub kind: String,
    pub text: String,
}

/// 任务结果（`results/<taskId>.json`）
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TaskResult {
    pub task_id: String,
    pub run_id: String,
    pub outcome: String,
    pub summary: String,
    pub evidence: Vec<String>,
    pub artifacts: Vec<String>,
    pub tests_passed: Option<u32>,
    pub finished_at: i64,
}

/// 项目事件（壳写，RT 读）
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProjectEvent {
    pub at: i64,
    pub kind: String,
    pub ws_id: String,
    pub issue_id: String,
    pub task_id: String,
    pub run_id: String,
    pub text: String,
}

/// 事项时间线条目（RT 写 `timeline.jsonl`，一行一条；壳读它 + 自己的 events.jsonl 合并展示）
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct IssueEvent {
    pub at: i64,
    pub issue_id: String,
    /// issue.created | issue.updated | requirement.added | task.created | task.cancelled
    /// | issue.merged | issue.split | decision.requested
    pub kind: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub task_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub run_id: String,
}

// ── 目录与文件（契约 §1） ────────────────────────────────────────────────────

pub fn issues_path(dir: &Path) -> PathBuf {
    dir.join("issues.json")
}
pub fn tasks_path(dir: &Path) -> PathBuf {
    dir.join("tasks.jsonl")
}
pub fn claims_path(dir: &Path) -> PathBuf {
    dir.join("claims.json")
}
pub fn events_path(dir: &Path) -> PathBuf {
    dir.join("events.jsonl")
}
pub fn inbox_path(dir: &Path) -> PathBuf {
    dir.join("inbox.jsonl")
}
pub fn progress_path(dir: &Path, run_id: &str) -> PathBuf {
    dir.join("progress").join(format!("{run_id}.jsonl"))
}
pub fn result_path(dir: &Path, task_id: &str) -> PathBuf {
    dir.join("results").join(format!("{task_id}.json"))
}

/// 读事项数组（缺失/坏文件按空处理——项目刚建立时本来就没有）
pub fn read_issues(dir: &Path) -> Vec<Issue> {
    std::fs::read_to_string(issues_path(dir))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

/// 原子写 JSON（临时文件 + rename；同目录内 rename 是原子的）
pub fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("建目录失败：{e}"))?;
    }
    let tmp = path.with_extension("json.tmp");
    let body = serde_json::to_string_pretty(value).map_err(|e| format!("序列化失败：{e}"))?;
    std::fs::write(&tmp, body).map_err(|e| format!("写临时文件失败：{e}"))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("替换文件失败：{e}"))?;
    Ok(())
}

/// 读任务表：`tasks.jsonl` 每行一个 Task，同 id 后者覆盖前者
pub fn read_tasks(dir: &Path) -> Vec<Task> {
    let raw = std::fs::read_to_string(tasks_path(dir)).unwrap_or_default();
    let mut by_id: BTreeMap<String, Task> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(task) = serde_json::from_str::<Task>(line) else {
            continue;
        };
        if !by_id.contains_key(&task.id) {
            order.push(task.id.clone());
        }
        by_id.insert(task.id.clone(), task);
    }
    order.into_iter().filter_map(|id| by_id.remove(&id)).collect()
}

/// 追加一行任务（同 id 覆盖语义由 [`read_tasks`] 保证）
pub fn append_task(dir: &Path, task: &Task) -> Result<(), String> {
    if let Some(parent) = tasks_path(dir).parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("建目录失败：{e}"))?;
    }
    let line = serde_json::to_string(task).map_err(|e| format!("序列化失败：{e}"))?;
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(tasks_path(dir))
        .map_err(|e| format!("打开 tasks.jsonl 失败：{e}"))?;
    writeln!(f, "{line}").map_err(|e| format!("写 tasks.jsonl 失败：{e}"))?;
    Ok(())
}

/// 追加一行进展（progress/<runId>.jsonl）
pub fn append_progress(dir: &Path, run_id: &str, kind: &str, text: &str, now: i64) -> Result<(), String> {
    let path = progress_path(dir, run_id);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("建目录失败：{e}"))?;
    }
    let line = serde_json::to_string(&ProgressLine {
        at: now,
        kind: kind.into(),
        text: text.chars().take(200).collect(),
    })
    .map_err(|e| format!("序列化失败：{e}"))?;
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("打开进展文件失败：{e}"))?;
    writeln!(f, "{line}").map_err(|e| format!("写进展失败：{e}"))?;
    Ok(())
}

/// 事项时间线（`timeline.jsonl`，RT 拥有，只追加不改写）
pub fn timeline_path(dir: &Path) -> PathBuf {
    dir.join("timeline.jsonl")
}

/// 追加一条事项时间线（best-effort：写不进去不影响主操作）
pub fn append_timeline(dir: &Path, ev: &IssueEvent) -> Result<(), String> {
    if let Some(parent) = timeline_path(dir).parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("建目录失败：{e}"))?;
    }
    let line = serde_json::to_string(ev).map_err(|e| format!("序列化失败：{e}"))?;
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(timeline_path(dir))
        .map_err(|e| format!("打开 timeline.jsonl 失败：{e}"))?;
    writeln!(f, "{line}").map_err(|e| format!("写 timeline.jsonl 失败：{e}"))?;
    Ok(())
}

/// 读最近 N 行进展
pub fn recent_progress(dir: &Path, run_id: &str, limit: usize) -> Vec<ProgressLine> {
    let raw = std::fs::read_to_string(progress_path(dir, run_id)).unwrap_or_default();
    let mut out: Vec<ProgressLine> = raw
        .lines()
        .filter_map(|l| serde_json::from_str(l.trim()).ok())
        .collect();
    let skip = out.len().saturating_sub(limit);
    out.drain(..skip);
    out
}

/// 快照里每个事项的附注（2026-12-29：助手要答得出「刚做了什么 / 等用户什么」，
/// 只看卡面三字段答不出）。没有就空串
#[derive(Clone, Debug, Default, PartialEq)]
pub struct IssueNote {
    /// 最近一行进展（`progress/<id>.jsonl` 尾行文本）
    pub progress: String,
    /// 待定夺的决策卡「D-001 标题」
    pub decision: String,
}

/// 快照文本（助手每轮开头读它，不读整个项目）——契约 §8 project_snapshot
pub fn snapshot_text(
    issues: &[Issue],
    tasks: &[Task],
    claims: &ClaimsFile,
    events: &[ProjectEvent],
    event_limit: usize,
    notes: &BTreeMap<String, IssueNote>,
) -> String {
    let mut s = String::from("## 事项\n");
    if issues.is_empty() {
        s.push_str("（暂无）\n");
    }
    for i in issues {
        let running = claims
            .claims
            .values()
            .any(|c| c.state == "running" && tasks.iter().any(|t| t.id == c.task_id && t.issue_id == i.id));
        s.push_str(&format!(
            "- {} [{}] {} · {}{} · 结果 {}{} · 下一步：{}{}{}{}{}{}\n",
            i.id,
            i.priority,
            i.title,
            stage_label(&i.stage),
            if i.run_state == "unknown" { String::new() } else { format!("· {}", run_state_label(&i.run_state)) },
            outcome_label(&i.outcome),
            if running { "（有任务在跑）" } else { "" },
            i.next_step,
            // D57 v6 §3.1：自主度与到点（confirm 的卡不能自己关单；nextCheckAt 到点会被叫）
            if i.auto_state() == "free" {
                String::new()
            } else {
                format!(" · 自主度 {}", i.auto_state())
            },
            match i.next_check_at {
                Some(at) if !i.is_terminal() => format!(" · 到点 {}", at),
                _ => String::new(),
            },
            // 2026-12-29：已批准范围 / 最近进展 / 待决卡——助手据此答「批到哪、刚做了什么、等用户什么」
            if i.grants.is_empty() {
                String::new()
            } else {
                format!(
                    " · 已批准：{}",
                    i.grants
                        .iter()
                        .map(|g| grant_label(g))
                        .collect::<Vec<_>>()
                        .join(" · ")
                )
            },
            notes
                .get(&i.id)
                .filter(|n| !n.progress.is_empty())
                .map(|n| {
                    let mut p: String = n.progress.chars().take(120).collect();
                    if n.progress.chars().count() > 120 {
                        p.push('…');
                    }
                    format!(" · 最近：{p}")
                })
                .unwrap_or_default(),
            notes
                .get(&i.id)
                .filter(|n| !n.decision.is_empty())
                .map(|n| format!(" · 待决：{}", n.decision))
                .unwrap_or_default(),
        ));
    }
    s.push_str("\n## 任务\n");
    let open: Vec<&Task> = tasks.iter().filter(|t| t.is_queued()).collect();
    if open.is_empty() {
        s.push_str("（无可领取任务）\n");
    }
    for t in open {
        let claim = claims.running_of(&t.id);
        s.push_str(&format!(
            "- {} [{}] {} · {}{}\n",
            t.id,
            t.priority,
            t.goal.chars().take(60).collect::<String>(),
            if claim.is_some() { "运行中" } else { "可领取" },
            if t.depends_on.is_empty() {
                String::new()
            } else {
                format!(" · 依赖 {}", t.depends_on.join(","))
            },
        ));
    }
    s.push_str("\n## 最近事件\n");
    let start = events.len().saturating_sub(event_limit);
    if events.is_empty() {
        s.push_str("（暂无）\n");
    }
    for e in &events[start..] {
        s.push_str(&format!("- {} {}\n", e.kind, e.text));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn issue() -> Issue {
        let mut i = Issue::new("I-001", "历史会话记录缺失", 1000);
        i.stage = "investigating".into();
        i.run_state = "running".into();
        i
    }

    #[test]
    fn labels_cover_every_declared_value() {
        for s in ISSUE_STAGES {
            assert_ne!(stage_label(s), "未知阶段", "{s}");
        }
        for s in ISSUE_RUN_STATES.iter().filter(|s| **s != "unknown") {
            assert_ne!(run_state_label(s), "未知", "{s}");
        }
        for s in ISSUE_OUTCOMES.iter().filter(|s| **s != "unknown") {
            assert_ne!(outcome_label(s), "未知", "{s}");
        }
    }

    /// D61 A4（2026-12-29）：asked_in_chat 随存量字段用 camelCase 键（askedInChat）
    /// 落盘；旧 issues.json 无此键解析为 false（壳侧同名同 key 兼容）
    #[test]
    fn asked_in_chat_defaults_false_and_serializes_camel_case() {
        let mut i = issue();
        assert!(!i.asked_in_chat, "新建事项缺省 false");
        let legacy = serde_json::json!({
            "id": "I-009",
            "title": "旧格式",
            "stage": "received",
            "runState": "idle",
            "outcome": "none",
            "nextStep": "x",
            "kind": "defect",
            "source": "user",
            "priority": "normal",
            "requirementVersion": 1,
            "autoState": "free",
            "createdAt": 1,
            "updatedAt": 1
        });
        let parsed: Issue = serde_json::from_value(legacy.clone()).expect("存量无键应可解析");
        assert!(!parsed.asked_in_chat, "缺键 → false");
        assert!(serde_json::to_value(&parsed).unwrap()["askedInChat"].is_boolean(),
            "落盘键应为 askedInChat（随既有 camelCase）");
        // 置位后往返不丢
        let mut on = parsed.clone();
        on.asked_in_chat = true;
        let rt: Issue = serde_json::from_value(serde_json::to_value(&on).unwrap()).unwrap();
        assert!(rt.asked_in_chat);
        // 新建路径（Issue::new）字段存在且为 false
        assert!(!Issue::new("I-010", "x", 1).asked_in_chat);
    }

    #[test]
    fn done_accepts_completed_or_verified_but_refuses_partial() {
        let cur = issue();
        let mut next = cur.clone();
        next.stage = "done".into();
        next.outcome = "partial".into();
        let err = cur.check_transition(&next).unwrap_err();
        assert!(err.contains("completed"), "{err}");
        // v5.1：执行方报完成即放行，不要求有独立验证
        next.outcome = "completed".into();
        assert!(cur.check_transition(&next).is_ok());
        next.outcome = "verified".into();
        assert!(cur.check_transition(&next).is_ok());
        next.outcome = "no_change_needed".into();
        assert!(cur.check_transition(&next).is_ok());
    }

    #[test]
    fn paused_needs_a_reason_and_open_issues_need_a_next_step() {
        let cur = issue();
        let mut next = cur.clone();
        next.run_state = "paused".into();
        assert!(cur.check_transition(&next).unwrap_err().contains("pauseReason"));
        next.pause_reason = "用户要求暂缓".into();
        assert!(cur.check_transition(&next).is_ok());

        let mut next2 = cur.clone();
        next2.next_step = " ".into();
        assert!(cur.check_transition(&next2).unwrap_err().contains("nextStep"));
        // 终态不需要下一步
        let mut terminal = cur.clone();
        terminal.stage = "done".into();
        terminal.outcome = "verified".into();
        terminal.next_step = String::new();
        assert!(cur.check_transition(&terminal).is_ok());
    }

    #[test]
    fn terminal_issue_can_only_be_reopened_to_received() {
        let mut cur = issue();
        cur.stage = "done".into();
        cur.outcome = "verified".into();
        let mut back = cur.clone();
        back.stage = "implementing".into();
        assert!(cur.check_transition(&back).unwrap_err().contains("重开"));
        back.stage = "received".into();
        assert!(cur.check_transition(&back).is_ok());
    }

    #[test]
    fn unknown_values_are_rejected_with_the_allowed_list() {
        let cur = issue();
        let mut next = cur.clone();
        next.stage = "investigatingg".into();
        let err = cur.check_transition(&next).unwrap_err();
        assert!(err.contains("investigating"), "{err}");
    }

    #[test]
    fn requirement_push_bumps_version_and_marks_source() {
        let mut i = issue();
        let v = i.push_requirement("  只在重新打开时出现  ", "user", 2000);
        assert_eq!(v, 2);
        assert_eq!(i.requirements.len(), 1);
        assert_eq!(i.requirements[0].text, "只在重新打开时出现");
        assert_eq!(i.requirements[0].source, "user");
        assert!(!i.requirements[0].consumed);
        assert_eq!(i.updated_at, 2000);
    }

    #[test]
    fn task_jsonl_last_line_wins_and_order_is_stable() {
        let dir = std::env::temp_dir().join(format!("bbrt-project-{}", uuid_like()));
        let mut a = Task::new("T-001-1", "I-001", 1);
        a.status = "queued".into();
        append_task(&dir, &a).unwrap();
        let mut b = Task::new("T-001-2", "I-001", 2);
        b.depends_on = vec!["T-001-1".into()];
        append_task(&dir, &b).unwrap();
        // 同 id 覆盖：状态推进后旧的 queued 行仍留在文件里，读时取后者
        let mut a2 = a.clone();
        a2.status = "done".into();
        append_task(&dir, &a2).unwrap();
        let tasks = read_tasks(&dir);
        assert_eq!(tasks.len(), 2, "{tasks:?}");
        assert_eq!(tasks[0].id, "T-001-1");
        assert_eq!(tasks[0].status, "done");
        assert!(!tasks[1].depends_on.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn progress_ring_keeps_recent_lines() {
        let dir = std::env::temp_dir().join(format!("bbrt-project-{}", uuid_like()));
        for i in 0..7 {
            append_progress(&dir, "r-1", "note", &format!("第 {i} 条"), i).unwrap();
        }
        let last = recent_progress(&dir, "r-1", 5);
        assert_eq!(last.len(), 5);
        assert_eq!(last[4].text, "第 6 条");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn snapshot_lists_issues_open_tasks_and_recent_events() {
        let mut i = issue();
        i.next_step = "技术分析调查中".into();
        let mut t = Task::new("T-001-1", "I-001", 1);
        t.goal = "确认问题是否存在".into();
        let mut claims = ClaimsFile::default();
        claims.claims.insert(
            "T-001-1".into(),
            Claim {
                task_id: "T-001-1".into(),
                state: "running".into(),
                run_id: "r-1".into(),
                ..Default::default()
            },
        );
        let mut done = Task::new("T-001-0", "I-001", 1);
        done.status = "done".into();
        let events = vec![ProjectEvent {
            at: 1,
            kind: "task.leased".into(),
            text: "T-001-1 已领取".into(),
            ..Default::default()
        }];
        let text = snapshot_text(&[i], &[t, done], &claims, &events, 5, &BTreeMap::new());
        assert!(text.contains("I-001"), "{text}");
        assert!(text.contains("调查中"), "{text}");
        assert!(text.contains("有任务在跑"), "{text}");
        assert!(text.contains("T-001-1") && text.contains("运行中"), "{text}");
        assert!(!text.contains("T-001-0"), "已完成任务不再列进可领取段");
        assert!(text.contains("task.leased"), "{text}");
    }

    /// 2026-12-29：助手快照要能看到「批到哪 / 刚做了什么 / 等用户什么」
    #[test]
    fn snapshot_carries_grants_progress_and_pending_decision() {
        let mut i = issue();
        i.grants = vec!["implement".into(), "push".into()];
        let mut notes = BTreeMap::new();
        notes.insert(
            i.id.clone(),
            IssueNote {
                progress: "第 3 步：定位到 fs.rs:580".into(),
                decision: "D-001 六点意见怎么处理".into(),
            },
        );
        let text = snapshot_text(&[i], &[], &ClaimsFile::default(), &[], 5, &notes);
        assert!(text.contains("已批准：改代码 · 推送"), "{text}");
        assert!(text.contains("最近：第 3 步：定位到 fs.rs:580"), "{text}");
        assert!(text.contains("待决：D-001 六点意见怎么处理"), "{text}");
        // 没批准、没进展、没卡 → 不出这三段
        let plain = snapshot_text(
            &[issue()],
            &[],
            &ClaimsFile::default(),
            &[],
            5,
            &BTreeMap::new(),
        );
        assert!(
            !plain.contains("已批准") && !plain.contains("最近：") && !plain.contains("待决："),
            "{plain}"
        );
    }

    fn uuid_like() -> String {
        use std::time::{SystemTime, UNIX_EPOCH};
        let n = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        format!("{n:x}")
    }
}
