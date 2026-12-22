//! 项目进化业务工具（D57）：「项目负责人」回合与进化状态之间的唯一读写面。
//!
//! 定位：壳侧进化调度器按负责人自主安排的时间唤醒一个 Scene::Evolution 会话
//! （origin=evolution），本轮只做研究/规划——项目文件写工具不进面（硬护栏，见
//! loop_runner run_steps 工具面收紧），业务对象全部经这六件落用户数据目录：
//!
//! ```text
//! {dataDir}/evolution/projects/<ws-id>/
//!   project.json        壳拥有：配置（倾向/愿景/范围）+ 运行态（状态/下次唤醒）——本模块只读
//!   state.json          RT 拥有：机会 / 提案元数据 / 本轮收尾（round_end）——机会与提案写这里
//!   decisions/<D-n>.json  决策：RT 创建（pending），用户经壳侧命令定夺
//!   GOALS.md PRINCIPLES.md   用户拥有（工作台 UI 编辑）——本模块只读
//!   OVERVIEW.md CAPABILITIES.md ROADMAP.md   RT 拥有（evolution_update_doc）
//!   proposals/<P-n>/proposal.md + revisions/<rev>.md   提案正文与历史版本
//!   research/<O-n>.md  机会的研究笔记（evolution_opportunity 的 research_note 追加）
//! ```
//!
//! 目录键 = 工作台项目登记行 id（`ws-<ms>-<n>`，store.get_workspace_by_path 查得；
//! 无 store 时回落「目录名-fnv16」）。同一文件只有一个写方：RT 写 state.json 与
//! 正文，壳写 project.json 与决策定夺——两进程不做同文件并发写。
//!
//! 风险档位：全部 ReadOnly 类别（写入目标=本应用自己的进化状态目录，不是用户文件；
//! 进化轮次无人值守，FileEdit 档会被自动拒绝）。`read_only` 只给 evolution_context
//! （子 agent 工具面另整体剔除 evolution_*，见 bbrt_session::subagent）。
//! 错误码：8002 参数；8030 进化状态不可用/读写失败。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use bbrt_store::Store;

use super::{deny, lock_store, ok_output, str_arg, ExecOutput, ToolBlock};
use crate::registry::{RiskLevel, ToolDef};

const CODE_ARGS: u32 = 8002;
/// 进化状态不可用（未绑定项目 / 目录未装配 / 读写失败 / 对象不存在）
const CODE_STATE: u32 = 8030;

const DOC_CAP: usize = 60_000;
const CONTEXT_DOC_CAP: usize = 12_000;
const CONTEXT_TOTAL_CAP: usize = 48_000;
const PROPOSAL_BODY_CAP: usize = 60_000;
const RESEARCH_NOTE_CAP: usize = 20_000;
/// 注意力预算（D57 §14）：同项目待决策上限，超过拒建——负责人须合并或自行解决
const PENDING_DECISION_CAP: usize = 6;
const WAKE_MIN_SECS: i64 = 60;
const WAKE_MAX_SECS: i64 = 30 * 86_400;

const OPPORTUNITY_STATUSES: &[&str] = &[
    "investigating",
    "evidence",
    "evaluating",
    "shaping",
    "reviewing",
    "watching",
    "waiting_decision",
    "proposed",
    "rejected",
    "archived",
    "superseded",
];
const PROPOSAL_STATUSES: &[&str] = &[
    "draft",
    "shaping",
    "reviewing",
    "final",
    "accepted",
    "deferred",
    "rejected",
];
const OUTCOMES: &[&str] = &[
    "no_action",
    "discovered",
    "researched",
    "progressed",
    "need_decision",
    "proposed",
    "rejected",
    "waiting_decision",
    "blocked",
];

// ── 数据形状 ────────────────────────────────────────────────────────────────

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Opportunity {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub source: String,
    pub status: String,
    #[serde(default)]
    pub goal: String,
    #[serde(default)]
    pub problem: String,
    #[serde(default)]
    pub evidence: Vec<String>,
    #[serde(default)]
    pub expected_value: String,
    #[serde(default)]
    pub alternatives: Vec<String>,
    #[serde(default)]
    pub risks: Vec<String>,
    #[serde(default)]
    pub unknowns: Vec<String>,
    /// 拒绝/归档/被取代时的原因（这三个状态必填）
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Proposal {
    pub id: String,
    pub opportunity_id: String,
    pub title: String,
    pub status: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub revision: u32,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct DecisionOption {
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub tradeoff: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct DecisionResolution {
    #[serde(default)]
    pub option_index: Option<usize>,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub note: String,
    pub at: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Decision {
    pub id: String,
    pub title: String,
    pub why_user: String,
    pub options: Vec<DecisionOption>,
    #[serde(default)]
    pub recommendation: Option<usize>,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub opportunity_id: String,
    #[serde(default)]
    pub proposal_id: String,
    /// pending | resolved | deferred | obsolete
    pub status: String,
    #[serde(default)]
    pub resolution: Option<DecisionResolution>,
    pub created_at: i64,
    #[serde(default)]
    pub resolved_at: Option<i64>,
}

/// 本轮收尾（evolution_finish_round 写；壳侧在会话 idle 时读取并据此安排下次唤醒）
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct NextWakeup {
    /// after | at | on_decision
    pub mode: String,
    #[serde(default)]
    pub after_seconds: Option<i64>,
    #[serde(default)]
    pub at_ms: Option<i64>,
    #[serde(default)]
    pub decision_ids: Vec<String>,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub focus: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct RoundEnd {
    pub at: i64,
    pub outcome: String,
    pub summary: String,
    #[serde(default)]
    pub reason: String,
    pub next_wakeup: NextWakeup,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Counters {
    #[serde(default)]
    pub opportunity: u32,
    #[serde(default)]
    pub proposal: u32,
    #[serde(default)]
    pub decision: u32,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct State {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub updated_at: i64,
    #[serde(default)]
    pub counters: Counters,
    #[serde(default)]
    pub opportunities: Vec<Opportunity>,
    #[serde(default)]
    pub proposals: Vec<Proposal>,
    #[serde(default)]
    pub round_end: Option<RoundEnd>,
}

// ── 目录与文件 ──────────────────────────────────────────────────────────────

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

/// 会话项目目录 → 进化状态目录 `{evolution_dir}/projects/<ws-id>`
fn project_dir(
    workspace: Option<&Path>,
    evolution_dir: Option<&Path>,
    store: Option<&Arc<Mutex<Store>>>,
) -> Result<PathBuf, ToolBlock> {
    let Some(root) = evolution_dir else {
        return Err(deny(
            CODE_STATE,
            "evolution_* 工具未装配（进化状态目录缺失）",
        ));
    };
    let Some(ws) = workspace else {
        return Err(deny(
            CODE_STATE,
            "evolution_* 只在绑定项目的进化会话中可用（本会话无项目目录）",
        ));
    };
    let real = fs::canonicalize(ws).unwrap_or_else(|_| ws.to_path_buf());
    let id = store
        .and_then(|s| {
            let st = lock_store(s);
            st.get_workspace_by_path(&real.to_string_lossy())
                .ok()
                .flatten()
                .map(|w| w.id)
        })
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| fallback_key(&real));
    Ok(root.join("projects").join(id))
}

/// 无 store 时的目录键回落：目录名（ASCII 字母数字与 . _ -，其余折成 '-'，截 32）
/// + FNV-1a 64 的低 16 位 hex——与 bbrt_memory::scope_key 同思路、不引 sha 依赖
fn fallback_key(real: &Path) -> String {
    let name: String = real
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "project".into());
    let mut sane = String::new();
    let mut last_dash = false;
    for ch in name.chars() {
        let ok = ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-');
        if ok {
            sane.push(ch);
            last_dash = false;
        } else if !last_dash {
            sane.push('-');
            last_dash = true;
        }
    }
    let sane = sane.trim_matches('-').to_string();
    let mut sane: String = sane.chars().take(32).collect();
    if sane.is_empty() {
        sane = "project".into();
    }
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in real.to_string_lossy().as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{sane}-{:016x}", h & 0xffff_ffff_ffff_ffff)
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<Option<T>, ToolBlock> {
    match fs::read_to_string(path) {
        Ok(raw) if raw.trim().is_empty() => Ok(None),
        Ok(raw) => serde_json::from_str::<T>(&raw).map(Some).map_err(|e| {
            deny(
                CODE_STATE,
                format!("进化状态文件解析失败 {}: {e}", path.display()),
            )
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(deny(
            CODE_STATE,
            format!("进化状态文件读取失败 {}: {e}", path.display()),
        )),
    }
}

fn write_atomic(path: &Path, content: &str) -> Result<(), ToolBlock> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| deny(CODE_STATE, format!("进化状态目录创建失败: {e}")))?;
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, content).map_err(|e| deny(CODE_STATE, format!("进化状态写入失败: {e}")))?;
    fs::rename(&tmp, path).map_err(|e| deny(CODE_STATE, format!("进化状态落盘失败: {e}")))?;
    Ok(())
}

fn load_state(dir: &Path) -> Result<State, ToolBlock> {
    Ok(read_json::<State>(&dir.join("state.json"))?.unwrap_or_default())
}

fn save_state(dir: &Path, state: &mut State) -> Result<(), ToolBlock> {
    state.version = 1;
    state.updated_at = now_ms();
    let raw = serde_json::to_string_pretty(state)
        .map_err(|e| deny(CODE_STATE, format!("进化状态序列化失败: {e}")))?;
    write_atomic(&dir.join("state.json"), &raw)
}

fn read_doc(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push_str("\n…（已截断）");
    out
}

fn list_decisions(dir: &Path) -> Vec<Decision> {
    let Ok(entries) = fs::read_dir(dir.join("decisions")) else {
        return Vec::new();
    };
    let mut out: Vec<Decision> = entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| read_json::<Decision>(&e.path()).ok().flatten())
        .collect();
    out.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    out
}

fn write_decision(dir: &Path, d: &Decision) -> Result<(), ToolBlock> {
    let raw = serde_json::to_string_pretty(d)
        .map_err(|e| deny(CODE_STATE, format!("决策序列化失败: {e}")))?;
    write_atomic(&dir.join("decisions").join(format!("{}.json", d.id)), &raw)
}

/// 字符串数组参数：接受 ["a","b"]；单个字符串按一条
fn str_list(args: &Value, key: &str) -> Option<Vec<String>> {
    match args.get(key)? {
        Value::Array(arr) => Some(
            arr.iter()
                .filter_map(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
        ),
        Value::String(s) if !s.trim().is_empty() => Some(vec![s.trim().to_string()]),
        _ => None,
    }
}

fn next_id(counters: &mut Counters, prefix: &str) -> String {
    let n = match prefix {
        "O" => {
            counters.opportunity += 1;
            counters.opportunity
        }
        "P" => {
            counters.proposal += 1;
            counters.proposal
        }
        _ => {
            counters.decision += 1;
            counters.decision
        }
    };
    format!("{prefix}-{n:03}")
}

// ── 工具定义 ────────────────────────────────────────────────────────────────

pub fn context_def() -> ToolDef {
    ToolDef {
        name: "evolution_context".into(),
        description: "Read the shared evolution state of this project (the only memory that \
                      persists between evolution rounds): project config (tendency, vision), \
                      GOALS.md / PRINCIPLES.md (user-owned), OVERVIEW.md / CAPABILITIES.md / \
                      ROADMAP.md, active opportunities, proposals, pending decisions and the \
                      last rounds' conclusions. Call it first in every round. Pass `id` \
                      (O-…/P-…/D-…) to read one object in full (proposal body / research \
                      notes included); pass `include` to limit sections: config, goals, \
                      principles, overview, capabilities, roadmap, opportunities, proposals, \
                      decisions, rounds"
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "include": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Sections to include (default: all)"
                },
                "id": {
                    "type": "string",
                    "description": "Read a single object in full: an opportunity (O-…), proposal (P-…) or decision (D-…)"
                }
            }
        }),
        risk: RiskLevel::Low,
        category: bbrt_sec::gate::ActionCategory::ReadOnly,
        read_only: true,
    }
}

pub fn update_doc_def() -> ToolDef {
    ToolDef {
        name: "evolution_update_doc".into(),
        description: "Replace one evolution document of this project with new Markdown: \
                      `overview` (what the project is / current stage / capabilities summary; \
                      keep facts, user decisions, inferences and open hypotheses apart), \
                      `capabilities` (capability map: existing / incomplete / potential / \
                      explicitly out of scope), or `roadmap` (the lead's proposed plan, in \
                      priority order — a proposal, the user owns the real plan). GOALS.md and \
                      PRINCIPLES.md belong to the user: suggest changes in your summary \
                      instead of editing them. Write the whole document each time"
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "doc": { "type": "string", "enum": ["overview", "capabilities", "roadmap"] },
                "content": { "type": "string", "description": "Full Markdown body (≤60k chars)" }
            },
            "required": ["doc", "content"]
        }),
        risk: RiskLevel::Low,
        category: bbrt_sec::gate::ActionCategory::ReadOnly,
        read_only: false,
    }
}

pub fn opportunity_def() -> ToolDef {
    ToolDef {
        name: "evolution_opportunity".into(),
        description: "Create or update an improvement opportunity (机会) in the shared pool. \
                      Every candidate must state the problem and the evidence; statuses move \
                      forward investigating → evidence → evaluating → shaping → reviewing → \
                      proposed, or sideways to watching / waiting_decision; rejected, \
                      archived and superseded require `reason`. Fewer, well-evidenced \
                      opportunities beat many vague ones: merge duplicates, retire stale ones. \
                      `research_note` appends a dated note to the opportunity's research file"
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "description": "Existing opportunity id (O-…); omit to create" },
                "title": { "type": "string", "maxLength": 120 },
                "kind": {
                    "type": "string",
                    "enum": ["bug", "feature", "improvement", "performance", "experience", "innovation", "research"]
                },
                "source": {
                    "type": "string",
                    "description": "Where it was found: code | docs | git | sessions | memory | usage | tests | external | industry | technology | user"
                },
                "status": { "type": "string", "enum": OPPORTUNITY_STATUSES },
                "goal": { "type": "string", "description": "Related project goal (short)" },
                "problem": { "type": "string" },
                "evidence": { "type": "array", "items": { "type": "string" }, "description": "Verifiable evidence: file:line, data, user words, test result" },
                "expected_value": { "type": "string" },
                "alternatives": { "type": "array", "items": { "type": "string" }, "description": "Including 'do nothing' and 'solve without code'" },
                "risks": { "type": "array", "items": { "type": "string" } },
                "unknowns": { "type": "array", "items": { "type": "string" } },
                "reason": { "type": "string", "description": "Required when status is rejected / archived / superseded" },
                "research_note": { "type": "string", "description": "Dated note appended to research/<id>.md (findings, data, references)" }
            },
            "required": ["title"]
        }),
        risk: RiskLevel::Low,
        category: bbrt_sec::gate::ActionCategory::ReadOnly,
        read_only: false,
    }
}

pub fn proposal_def() -> ToolDef {
    ToolDef {
        name: "evolution_proposal".into(),
        description: "Create or update a proposal (提案) for an existing opportunity. `body` \
                      is the full proposal Markdown (background, confirmed user decisions, \
                      scope, explicitly-not-doing, technical approach, risks, rollout, \
                      acceptance criteria, open questions); each body change on an existing \
                      proposal is saved as a new revision. Statuses: draft → shaping → \
                      reviewing → final (only after an independent reviewer subagent \
                      challenged it); accepted / deferred / rejected are the user's calls. \
                      One proposal per opportunity unless the scope genuinely splits"
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "description": "Existing proposal id (P-…); omit to create" },
                "opportunity_id": { "type": "string", "description": "O-… (required when creating)" },
                "title": { "type": "string", "maxLength": 120 },
                "status": { "type": "string", "enum": PROPOSAL_STATUSES },
                "body": { "type": "string", "description": "Full proposal Markdown (≤60k chars)" },
                "note": { "type": "string", "description": "What changed in this revision / why" }
            },
            "required": ["title", "status"]
        }),
        risk: RiskLevel::Low,
        category: bbrt_sec::gate::ActionCategory::ReadOnly,
        read_only: false,
    }
}

pub fn request_decision_def() -> ToolDef {
    ToolDef {
        name: "evolution_request_decision".into(),
        description: "Ask the user to decide something only they can decide (product \
                      direction, scope, cost, risk appetite). The project keeps evolving \
                      on other opportunities while this waits; the round resumes when the \
                      user answers. Before asking: check GOALS.md / PRINCIPLES.md and past \
                      decisions don't already settle it, and that no further research could. \
                      One decision per real fork, options with trade-offs, mark your \
                      recommendation. The user's attention is scarce — group related \
                      questions; at most a handful of pending decisions per project"
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "title": { "type": "string", "maxLength": 120, "description": "The question, in one sentence" },
                "why_user": { "type": "string", "description": "Why this cannot be decided without the user" },
                "options": {
                    "type": "array",
                    "minItems": 2,
                    "items": {
                        "type": "object",
                        "properties": {
                            "label": { "type": "string" },
                            "description": { "type": "string" },
                            "tradeoff": { "type": "string", "description": "Cost / risk / what it rules out" }
                        },
                        "required": ["label", "description"]
                    }
                },
                "recommendation": { "type": "integer", "description": "Index of the option you recommend (0-based) and why, in `note`" },
                "note": { "type": "string", "description": "Context the user needs to decide (evidence summary, your reasoning)" },
                "opportunity_id": { "type": "string" },
                "proposal_id": { "type": "string" }
            },
            "required": ["title", "why_user", "options"]
        }),
        risk: RiskLevel::Low,
        category: bbrt_sec::gate::ActionCategory::ReadOnly,
        read_only: false,
    }
}

pub fn finish_round_def() -> ToolDef {
    ToolDef {
        name: "evolution_finish_round".into(),
        description: "Close this evolution round: record the outcome, a short summary the \
                      user will read, and when to wake the project lead again. Call it \
                      exactly once, as the last action of the round. outcome=no_action \
                      (nothing worth advancing) is a valid, successful result — do not \
                      invent work. next_wakeup.mode: `after` (after_seconds), `at` \
                      (at_ms, epoch ms) or `on_decision` (decision_ids; the round resumes \
                      when the user answers). Sleep longer when the project is quiet or \
                      recent rounds found nothing; wake soon only when there is concrete \
                      work to continue"
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "outcome": { "type": "string", "enum": OUTCOMES },
                "summary": { "type": "string", "maxLength": 2000, "description": "What this round did / found / decided, for the user (≤2000 chars)" },
                "reason": { "type": "string", "description": "Why nothing was advanced (outcome=no_action) or why blocked" },
                "next_wakeup": {
                    "type": "object",
                    "properties": {
                        "mode": { "type": "string", "enum": ["after", "at", "on_decision"] },
                        "after_seconds": { "type": "integer", "description": "mode=after: 60s … 30 days" },
                        "at_ms": { "type": "integer", "description": "mode=at: epoch ms, in the future" },
                        "decision_ids": { "type": "array", "items": { "type": "string" }, "description": "mode=on_decision: the pending decisions to wait for" },
                        "reason": { "type": "string", "description": "Why this time" },
                        "focus": { "type": "string", "maxLength": 500, "description": "What the next round should look at first" }
                    },
                    "required": ["mode", "reason"]
                }
            },
            "required": ["outcome", "summary", "next_wakeup"]
        }),
        risk: RiskLevel::Low,
        category: bbrt_sec::gate::ActionCategory::ReadOnly,
        read_only: false,
    }
}

// ── 执行体 ──────────────────────────────────────────────────────────────────

pub(crate) fn context(
    workspace: Option<&Path>,
    evolution_dir: Option<&Path>,
    store: Option<&Arc<Mutex<Store>>>,
    args: &Value,
) -> Result<ExecOutput, ToolBlock> {
    let dir = project_dir(workspace, evolution_dir, store)?;
    if let Some(id) = str_arg(args, "id") {
        return read_object(&dir, &id);
    }
    let include: Option<Vec<String>> = str_list(args, "include");
    let want = |k: &str| {
        include
            .as_ref()
            .map(|v| v.iter().any(|s| s == k))
            .unwrap_or(true)
    };
    let mut out = String::new();
    if want("config") {
        let raw = fs::read_to_string(dir.join("project.json")).unwrap_or_default();
        out.push_str("## Project config (project.json)\n");
        if raw.trim().is_empty() {
            out.push_str("(missing — evolution not enabled for this project)\n");
        } else {
            // 只挑负责人需要的键，不整份倒（attention 等壳内部字段无意义）
            let v: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
            out.push_str(&format!(
                "- tendency (1 维护 → 5 创新): {}\n- vision: {}\n- status: {}\n- lastRound: {}\n- nextWakeup: {}\n",
                v["tendency"], v["vision"], v["status"],
                v["lastSummary"], v["nextWakeup"]
            ));
        }
    }
    if want("goals") {
        out.push_str("\n## GOALS.md (user-owned)\n");
        out.push_str(&truncate_chars(
            &read_doc(&dir.join("GOALS.md")),
            CONTEXT_DOC_CAP,
        ));
    }
    if want("principles") {
        out.push_str(
            "\n## PRINCIPLES.md (user-owned: product principles / constraints / not-doing)\n",
        );
        out.push_str(&truncate_chars(
            &read_doc(&dir.join("PRINCIPLES.md")),
            CONTEXT_DOC_CAP,
        ));
    }
    if want("overview") {
        out.push_str("\n## OVERVIEW.md\n");
        out.push_str(&truncate_chars(
            &read_doc(&dir.join("OVERVIEW.md")),
            CONTEXT_DOC_CAP,
        ));
    }
    if want("capabilities") {
        out.push_str("\n## CAPABILITIES.md\n");
        out.push_str(&truncate_chars(
            &read_doc(&dir.join("CAPABILITIES.md")),
            CONTEXT_DOC_CAP,
        ));
    }
    if want("roadmap") {
        out.push_str("\n## ROADMAP.md (lead's proposal; user owns the plan)\n");
        out.push_str(&truncate_chars(
            &read_doc(&dir.join("ROADMAP.md")),
            CONTEXT_DOC_CAP,
        ));
    }
    let state = load_state(&dir)?;
    if want("opportunities") {
        out.push_str("\n## Opportunities\n");
        let active: Vec<&Opportunity> = state
            .opportunities
            .iter()
            .filter(|o| !matches!(o.status.as_str(), "rejected" | "archived" | "superseded"))
            .collect();
        if active.is_empty() {
            out.push_str("(none open)\n");
        }
        for o in &active {
            out.push_str(&format!(
                "- {} [{}] {} — goal: {}; problem: {}; evidence: {}; unknowns: {}\n",
                o.id,
                o.status,
                o.title,
                o.goal,
                truncate_chars(&o.problem, 240).replace('\n', " "),
                o.evidence.len(),
                o.unknowns.len()
            ));
        }
        let closed = state.opportunities.len() - active.len();
        out.push_str(&format!(
            "({closed} rejected/archived/superseded — read by id)\n"
        ));
    }
    if want("proposals") {
        out.push_str("\n## Proposals\n");
        if state.proposals.is_empty() {
            out.push_str("(none)\n");
        }
        for p in &state.proposals {
            out.push_str(&format!(
                "- {} [{}] {} (for {}; rev {}) — {}\n",
                p.id,
                p.status,
                p.title,
                p.opportunity_id,
                p.revision,
                truncate_chars(&p.note, 200).replace('\n', " ")
            ));
        }
    }
    let decisions = list_decisions(&dir);
    if want("decisions") {
        out.push_str("\n## Decisions\n");
        let pending: Vec<&Decision> = decisions.iter().filter(|d| d.status == "pending").collect();
        if pending.is_empty() {
            out.push_str("(no pending decisions)\n");
        }
        for d in pending {
            out.push_str(&format!(
                "- {} [pending] {} — why user: {}; options: {}; recommendation: {}\n",
                d.id,
                d.title,
                truncate_chars(&d.why_user, 160).replace('\n', " "),
                d.options
                    .iter()
                    .map(|o| o.label.as_str())
                    .collect::<Vec<_>>()
                    .join(" / "),
                d.recommendation
                    .map(|i| i.to_string())
                    .unwrap_or_else(|| "-".into())
            ));
        }
        let resolved: Vec<&Decision> = decisions
            .iter()
            .filter(|d| d.status == "resolved")
            .collect();
        out.push_str("\n### Resolved decisions (user's calls — binding)\n");
        if resolved.is_empty() {
            out.push_str("(none)\n");
        }
        for d in resolved {
            let r = d.resolution.clone().unwrap_or_default();
            let chosen = match r.option_index.and_then(|i| d.options.get(i)) {
                Some(o) if r.text.is_empty() => o.label.clone(),
                _ => r.text,
            };
            out.push_str(&format!("- {} {} → {}\n", d.id, d.title, chosen));
        }
    }
    if want("rounds") {
        out.push_str("\n## Last rounds (shell log, newest first)\n");
        let mut lines: Vec<String> = fs::read_to_string(dir.join("rounds.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| l.to_string())
            .filter(|l| !l.trim().is_empty())
            .collect();
        lines.reverse();
        for l in lines.iter().take(6) {
            let v: Value = serde_json::from_str(l).unwrap_or(Value::Null);
            out.push_str(&format!(
                "- [{}] trigger={} outcome={} :: {}\n",
                v["startedAt"],
                v["trigger"],
                v["outcome"],
                truncate_chars(v["summary"].as_str().unwrap_or(""), 240).replace('\n', " ")
            ));
        }
    }
    Ok(ok_output(truncate_chars(&out, CONTEXT_TOTAL_CAP)))
}

fn read_object(dir: &Path, id: &str) -> Result<ExecOutput, ToolBlock> {
    let id = id.trim();
    let body = if id.starts_with("O-") {
        let state = load_state(dir)?;
        let Some(o) = state.opportunities.iter().find(|o| o.id == id) else {
            return Err(deny(CODE_STATE, format!("机会 {id} 不存在")));
        };
        let mut s = serde_json::to_string_pretty(o).unwrap_or_default();
        let notes = read_doc(&dir.join("research").join(format!("{id}.md")));
        if !notes.is_empty() {
            s.push_str("\n\n## Research notes\n");
            s.push_str(&truncate_chars(&notes, 20_000));
        }
        s
    } else if id.starts_with("P-") {
        let state = load_state(dir)?;
        let Some(p) = state.proposals.iter().find(|p| p.id == id) else {
            return Err(deny(CODE_STATE, format!("提案 {id} 不存在")));
        };
        let mut s = serde_json::to_string_pretty(p).unwrap_or_default();
        s.push_str("\n\n## Current body (proposal.md)\n");
        s.push_str(&truncate_chars(
            &read_doc(&dir.join("proposals").join(id).join("proposal.md")),
            PROPOSAL_BODY_CAP,
        ));
        s
    } else if id.starts_with("D-") {
        let Some(d) = list_decisions(dir).into_iter().find(|d| d.id == id) else {
            return Err(deny(CODE_STATE, format!("决策 {id} 不存在")));
        };
        serde_json::to_string_pretty(&d).unwrap_or_default()
    } else {
        return Err(deny(
            CODE_ARGS,
            "id 须以 O-（机会）/ P-（提案）/ D-（决策）开头",
        ));
    };
    Ok(ok_output(body))
}

pub(crate) fn update_doc(
    workspace: Option<&Path>,
    evolution_dir: Option<&Path>,
    store: Option<&Arc<Mutex<Store>>>,
    args: &Value,
) -> Result<ExecOutput, ToolBlock> {
    let dir = project_dir(workspace, evolution_dir, store)?;
    let doc = str_arg(args, "doc").ok_or_else(|| {
        deny(
            CODE_ARGS,
            "evolution_update_doc 缺 doc（overview|capabilities|roadmap）",
        )
    })?;
    let name = match doc.as_str() {
        "overview" => "OVERVIEW.md",
        "capabilities" => "CAPABILITIES.md",
        "roadmap" => "ROADMAP.md",
        other => {
            return Err(deny(
                CODE_ARGS,
                format!("evolution_update_doc：未知 doc「{other}」"),
            ))
        }
    };
    let content = args
        .get("content")
        .and_then(|c| c.as_str())
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .ok_or_else(|| deny(CODE_ARGS, "evolution_update_doc 缺 content（或为空）"))?;
    if content.chars().count() > DOC_CAP {
        return Err(deny(
            CODE_ARGS,
            format!("evolution_update_doc：content 超过 {DOC_CAP} 字符，请精简"),
        ));
    }
    write_atomic(&dir.join(name), &format!("{content}\n"))?;
    Ok(ok_output(format!(
        "已更新 {name}（{} 字符）",
        content.chars().count()
    )))
}

pub(crate) fn opportunity(
    workspace: Option<&Path>,
    evolution_dir: Option<&Path>,
    store: Option<&Arc<Mutex<Store>>>,
    args: &Value,
) -> Result<ExecOutput, ToolBlock> {
    let dir = project_dir(workspace, evolution_dir, store)?;
    let mut state = load_state(&dir)?;
    let now = now_ms();
    let status_arg = str_arg(args, "status");
    if let Some(st) = &status_arg {
        if !OPPORTUNITY_STATUSES.contains(&st.as_str()) {
            return Err(deny(
                CODE_ARGS,
                format!("evolution_opportunity：未知 status「{st}」"),
            ));
        }
    }
    let research_note = str_arg(args, "research_note");
    if research_note
        .as_ref()
        .is_some_and(|n| n.chars().count() > RESEARCH_NOTE_CAP)
    {
        return Err(deny(
            CODE_ARGS,
            format!("research_note 超过 {RESEARCH_NOTE_CAP} 字符，请精简"),
        ));
    }
    let existing = match str_arg(args, "id") {
        Some(id) => {
            let idx = state
                .opportunities
                .iter()
                .position(|o| o.id == id)
                .ok_or_else(|| deny(CODE_STATE, format!("机会 {id} 不存在")))?;
            Some(idx)
        }
        None => None,
    };
    let mut o = match existing {
        Some(i) => state.opportunities[i].clone(),
        None => {
            let mut fresh = Opportunity::default();
            fresh.id = next_id(&mut state.counters, "O");
            fresh.status = "investigating".into();
            fresh.created_at = now;
            fresh
        }
    };
    if let Some(t) = str_arg(args, "title") {
        o.title = t.chars().take(120).collect();
    }
    if o.title.trim().is_empty() {
        return Err(deny(CODE_ARGS, "evolution_opportunity 缺 title"));
    }
    if let Some(v) = str_arg(args, "kind") {
        o.kind = v;
    }
    if let Some(v) = str_arg(args, "source") {
        o.source = v;
    }
    if let Some(v) = status_arg {
        o.status = v;
    }
    if let Some(v) = str_arg(args, "goal") {
        o.goal = v;
    }
    if let Some(v) = str_arg(args, "problem") {
        o.problem = v;
    }
    if let Some(v) = str_list(args, "evidence") {
        o.evidence = v;
    }
    if let Some(v) = str_arg(args, "expected_value") {
        o.expected_value = v;
    }
    if let Some(v) = str_list(args, "alternatives") {
        o.alternatives = v;
    }
    if let Some(v) = str_list(args, "risks") {
        o.risks = v;
    }
    if let Some(v) = str_list(args, "unknowns") {
        o.unknowns = v;
    }
    if let Some(v) = str_arg(args, "reason") {
        o.reason = v;
    }
    if matches!(o.status.as_str(), "rejected" | "archived" | "superseded")
        && o.reason.trim().is_empty()
    {
        return Err(deny(
            CODE_ARGS,
            "evolution_opportunity：rejected/archived/superseded 须给出 reason",
        ));
    }
    o.updated_at = now;
    let id = o.id.clone();
    match existing {
        Some(i) => state.opportunities[i] = o,
        None => state.opportunities.push(o),
    }
    if let Some(note) = research_note {
        let path = dir.join("research").join(format!("{id}.md"));
        let mut body = read_doc(&path);
        body.push_str(&format!("\n\n## {now}\n\n{note}\n"));
        write_atomic(&path, body.trim_start())?;
    }
    save_state(&dir, &mut state)?;
    Ok(ok_output(format!(
        "已保存机会 {id} [{}] {}",
        state
            .opportunities
            .iter()
            .find(|x| x.id == id)
            .map(|x| x.status.as_str())
            .unwrap_or(""),
        title_of(&state, &id)
    )))
}

fn title_of(state: &State, id: &str) -> String {
    state
        .opportunities
        .iter()
        .find(|o| o.id == id)
        .map(|o| o.title.clone())
        .unwrap_or_default()
}

pub(crate) fn proposal(
    workspace: Option<&Path>,
    evolution_dir: Option<&Path>,
    store: Option<&Arc<Mutex<Store>>>,
    args: &Value,
) -> Result<ExecOutput, ToolBlock> {
    let dir = project_dir(workspace, evolution_dir, store)?;
    let mut state = load_state(&dir)?;
    let now = now_ms();
    let status =
        str_arg(args, "status").ok_or_else(|| deny(CODE_ARGS, "evolution_proposal 缺 status"))?;
    if !PROPOSAL_STATUSES.contains(&status.as_str()) {
        return Err(deny(
            CODE_ARGS,
            format!("evolution_proposal：未知 status「{status}」"),
        ));
    }
    let body = args.get("body").and_then(|b| b.as_str()).map(str::trim);
    if let Some(b) = body {
        if b.chars().count() > PROPOSAL_BODY_CAP {
            return Err(deny(
                CODE_ARGS,
                format!("evolution_proposal：body 超过 {PROPOSAL_BODY_CAP} 字符，请精简"),
            ));
        }
    }
    let existing = match str_arg(args, "id") {
        Some(id) => {
            let idx = state
                .proposals
                .iter()
                .position(|p| p.id == id)
                .ok_or_else(|| deny(CODE_STATE, format!("提案 {id} 不存在")))?;
            Some(idx)
        }
        None => None,
    };
    let mut p = match existing {
        Some(i) => state.proposals[i].clone(),
        None => {
            let opp_id = str_arg(args, "opportunity_id")
                .ok_or_else(|| deny(CODE_ARGS, "evolution_proposal：新建须给 opportunity_id"))?;
            if !state.opportunities.iter().any(|o| o.id == opp_id) {
                return Err(deny(CODE_STATE, format!("机会 {opp_id} 不存在")));
            }
            let mut fresh = Proposal::default();
            fresh.id = next_id(&mut state.counters, "P");
            fresh.opportunity_id = opp_id;
            fresh.revision = 1;
            fresh.created_at = now;
            fresh
        }
    };
    if let Some(t) = str_arg(args, "title") {
        p.title = t.chars().take(120).collect();
    }
    if p.title.trim().is_empty() {
        return Err(deny(CODE_ARGS, "evolution_proposal 缺 title"));
    }
    if existing.is_none() && body.is_none() {
        return Err(deny(
            CODE_ARGS,
            "evolution_proposal：新建须给 body（完整提案正文）",
        ));
    }
    p.status = status.clone();
    if let Some(n) = str_arg(args, "note") {
        p.note = n;
    }
    p.updated_at = now;
    let id = p.id.clone();
    let pdir = dir.join("proposals").join(&id);
    let mut saved_rev = p.revision;
    if let Some(b) = body {
        let current = read_doc(&pdir.join("proposal.md"));
        let new_body = format!("{b}\n");
        if new_body != current {
            if existing.is_some() {
                p.revision += 1;
            }
            saved_rev = p.revision;
            write_atomic(&pdir.join("proposal.md"), &new_body)?;
            let header = format!(
                "<!-- revision {} · {} · status {} · {} -->\n",
                p.revision,
                now,
                p.status,
                p.note.replace('\n', " ")
            );
            write_atomic(
                &pdir
                    .join("revisions")
                    .join(format!("{:03}-{}.md", p.revision, now)),
                &format!("{header}{new_body}"),
            )?;
        }
    }
    match existing {
        Some(i) => state.proposals[i] = p,
        None => state.proposals.push(p),
    }
    save_state(&dir, &mut state)?;
    Ok(ok_output(format!(
        "已保存提案 {id} [{status}] rev {saved_rev}"
    )))
}

pub(crate) fn request_decision(
    workspace: Option<&Path>,
    evolution_dir: Option<&Path>,
    store: Option<&Arc<Mutex<Store>>>,
    args: &Value,
) -> Result<ExecOutput, ToolBlock> {
    let dir = project_dir(workspace, evolution_dir, store)?;
    let title = str_arg(args, "title")
        .ok_or_else(|| deny(CODE_ARGS, "evolution_request_decision 缺 title"))?;
    let why = str_arg(args, "why_user").ok_or_else(|| {
        deny(
            CODE_ARGS,
            "evolution_request_decision 缺 why_user（为什么必须由用户决定）",
        )
    })?;
    let options: Vec<DecisionOption> = args
        .get("options")
        .and_then(|o| o.as_array())
        .ok_or_else(|| deny(CODE_ARGS, "evolution_request_decision 缺 options"))?
        .iter()
        .map(|o| DecisionOption {
            label: o
                .get("label")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string(),
            description: o
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string(),
            tradeoff: o
                .get("tradeoff")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string(),
        })
        .collect();
    if options.len() < 2 || options.iter().any(|o| o.label.is_empty()) {
        return Err(deny(
            CODE_ARGS,
            "evolution_request_decision：options 至少 2 项且每项须有 label",
        ));
    }
    let recommendation = args
        .get("recommendation")
        .and_then(|v| v.as_u64())
        .map(|v| v as usize);
    if let Some(r) = recommendation {
        if r >= options.len() {
            return Err(deny(
                CODE_ARGS,
                "evolution_request_decision：recommendation 越界",
            ));
        }
    }
    let pending = list_decisions(&dir)
        .iter()
        .filter(|d| d.status == "pending")
        .count();
    if pending >= PENDING_DECISION_CAP {
        return Err(deny(CODE_STATE, format!("待决策已有 {pending} 项（上限 {PENDING_DECISION_CAP}）：用户注意力有限，请合并问题或先自行研究解决")));
    }
    let state = load_state(&dir)?;
    let opp_id = str_arg(args, "opportunity_id").unwrap_or_default();
    if !opp_id.is_empty() && !state.opportunities.iter().any(|o| o.id == opp_id) {
        return Err(deny(CODE_STATE, format!("机会 {opp_id} 不存在")));
    }
    let prop_id = str_arg(args, "proposal_id").unwrap_or_default();
    if !prop_id.is_empty() && !state.proposals.iter().any(|p| p.id == prop_id) {
        return Err(deny(CODE_STATE, format!("提案 {prop_id} 不存在")));
    }
    let mut counters = state.counters.clone();
    let d = Decision {
        id: next_id(&mut counters, "D"),
        title: title.chars().take(120).collect(),
        why_user: why,
        options,
        recommendation,
        note: str_arg(args, "note").unwrap_or_default(),
        opportunity_id: opp_id,
        proposal_id: prop_id,
        status: "pending".into(),
        resolution: None,
        created_at: now_ms(),
        resolved_at: None,
    };
    // 计数回写 state（决策本体在独立文件，壳侧定夺不碰 state.json）
    let mut state = state;
    state.counters = counters;
    save_state(&dir, &mut state)?;
    let id = d.id.clone();
    write_decision(&dir, &d)?;
    Ok(ok_output(format!(
        "已创建待决策 {id}：{}（项目其余事项继续，用户回答后本事项恢复）",
        d.title
    )))
}

pub(crate) fn finish_round(
    workspace: Option<&Path>,
    evolution_dir: Option<&Path>,
    store: Option<&Arc<Mutex<Store>>>,
    args: &Value,
) -> Result<ExecOutput, ToolBlock> {
    let dir = project_dir(workspace, evolution_dir, store)?;
    let outcome = str_arg(args, "outcome")
        .ok_or_else(|| deny(CODE_ARGS, "evolution_finish_round 缺 outcome"))?;
    if !OUTCOMES.contains(&outcome.as_str()) {
        return Err(deny(
            CODE_ARGS,
            format!("evolution_finish_round：未知 outcome「{outcome}」"),
        ));
    }
    let summary = str_arg(args, "summary")
        .ok_or_else(|| deny(CODE_ARGS, "evolution_finish_round 缺 summary"))?;
    if summary.chars().count() > 2000 {
        return Err(deny(
            CODE_ARGS,
            "evolution_finish_round：summary 超过 2000 字符",
        ));
    }
    let nw = args
        .get("next_wakeup")
        .ok_or_else(|| deny(CODE_ARGS, "evolution_finish_round 缺 next_wakeup"))?;
    let mode = nw.get("mode").and_then(|m| m.as_str()).unwrap_or("");
    let mut w = NextWakeup {
        mode: mode.to_string(),
        after_seconds: nw.get("after_seconds").and_then(|v| v.as_i64()),
        at_ms: nw.get("at_ms").and_then(|v| v.as_i64()),
        decision_ids: nw
            .get("decision_ids")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default(),
        reason: nw
            .get("reason")
            .and_then(|r| r.as_str())
            .unwrap_or("")
            .trim()
            .to_string(),
        focus: nw
            .get("focus")
            .and_then(|f| f.as_str())
            .unwrap_or("")
            .trim()
            .chars()
            .take(500)
            .collect(),
    };
    if w.reason.is_empty() {
        return Err(deny(
            CODE_ARGS,
            "evolution_finish_round：next_wakeup 缺 reason（为什么是这个时间）",
        ));
    }
    let now = now_ms();
    match mode {
        "after" => {
            let secs = w
                .after_seconds
                .filter(|s| *s >= WAKE_MIN_SECS && *s <= WAKE_MAX_SECS)
                .ok_or_else(|| {
                    deny(
                        CODE_ARGS,
                        format!(
                            "mode=after 须给 after_seconds（{WAKE_MIN_SECS}s … {}s）",
                            WAKE_MAX_SECS
                        ),
                    )
                })?;
            w.after_seconds = Some(secs);
        }
        "at" => {
            let at = w
                .at_ms
                .filter(|t| *t > now)
                .ok_or_else(|| deny(CODE_ARGS, "mode=at 须给未来的 at_ms（epoch 毫秒）"))?;
            w.at_ms = Some(at.min(now + WAKE_MAX_SECS * 1000));
        }
        "on_decision" => {
            if w.decision_ids.is_empty() {
                return Err(deny(
                    CODE_ARGS,
                    "mode=on_decision 须给 decision_ids（待用户回答的决策）",
                ));
            }
            let decisions = list_decisions(&dir);
            for id in &w.decision_ids {
                if !decisions
                    .iter()
                    .any(|d| &d.id == id && d.status == "pending")
                {
                    return Err(deny(
                        CODE_STATE,
                        format!("决策 {id} 不存在或不处于 pending"),
                    ));
                }
            }
        }
        other => {
            return Err(deny(
                CODE_ARGS,
                format!("next_wakeup.mode 非法「{other}」（after|at|on_decision）"),
            ))
        }
    }
    let mut state = load_state(&dir)?;
    state.round_end = Some(RoundEnd {
        at: now,
        outcome,
        summary,
        reason: str_arg(args, "reason").unwrap_or_default(),
        next_wakeup: w,
    });
    save_state(&dir, &mut state)?;
    Ok(ok_output(
        "本轮已收口：结论与下次唤醒已记录，本回合可以结束（不要再做其它工作）",
    ))
}
