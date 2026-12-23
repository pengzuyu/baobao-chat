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
//!   GOALS.md PRINCIPLES.md   用户拥有（工作台 UI 编辑）——本模块只读；v5 起项目助手在
//!                            用户明确要求时可经 project_doc_update 写同一份（见 `super::project`）
//!   KNOWLEDGE.md             v5 新增的项目知识文档（同上归属：用户拥有，助手在明确要求时可写）
//!   OVERVIEW.md CAPABILITIES.md ROADMAP.md   RT 拥有（evolution_update_doc）
//!   proposals/<P-n>/proposal.md + revisions/<rev>.md   提案正文与历史版本
//!   proposals/<P-n>/implement.json   v3 实施记录（evolution_finish_implement append 的数组）
//!   research/<O-n>.md  机会的研究笔记（evolution_opportunity 的 research_note 追加）
//! ```
//!
//! 目录键 = 工作台项目登记行 id（`ws-<ms>-<n>`，store.get_workspace_by_path 查得；
//! 无 store 时回落「目录名-fnv16」）。同一文件只有一个写方：RT 写 state.json 与
//! 正文，壳写 project.json 与决策定夺——两进程不做同文件并发写。
//!
//! 风险档位：全部 ReadOnly 类别（写入目标=本应用自己的进化状态目录，不是用户文件；
//! 进化轮次无人值守，FileEdit 档会被自动拒绝）。`read_only` 只给 evolution_context
//! （子 agent 工具面另整体剔除 evolution_*，见 bbrt_session::subagent；v3 实施轮例外：
//! 子 agent 保留 evolution_context 与 evolution_finish_implement）。
//! 错误码：8002 参数；8030 进化状态不可用/读写失败，以及 v2 的准入/预算/否决查重拒绝。
//!
//! v2 机制修订（D57-v2 §2.1/§2.4/§3.2/§3.3/§3.7/§3.8）：机会 evidence 格式校验、两轮确认制
//! （confirm 动作 + confirmed_rounds）、倾向硬预算表、否决查重（Jaccard）、决策 severity 例外。
//! 这些约束依赖壳写的 project.json（activeRoundId / tendency / budget）；测试环境无该文件时
//! roundId=None、tendency 按 3——不做预算与 confirm 校验。
//!
//! v2.1（D57-v2 §2.2/§2.3/§3.5/§3.6/§3.9）：提案 body 改结构化四段（scenario/current/approach/cost，
//! 各 ≤200 字、禁代码标识符，渲染成固定格式 proposal.md）；新建须机会 confirmed（与用户活跃重叠
//! 须 ≥2）；状态迁移校验（reviewing：补充全消化 + user_visible 须方向决策 resolved + 被拒后须修订；
//! final：最后一条 Review approve 且 objections 全回应且 verified≠false；rejected：须给 note）；
//! `action=review` 写 Review 记录（run_id/verdict/objections≤8/addressed 等长），verdict=reject 自动置
//! rejected。`verified` 与 Review 对账归壳；RT 只写 None。
//!
//! v3（D57-v3 §5）实施轮：Scene::EvolutionImplement 会话按定稿提案四段式在隔离 worktree 实施，
//! 收尾经 `evolution_finish_implement` 写 `proposals/<P-n>/implement.json`（append 历史）并把提案
//! 置 `implemented`（failed/aborted 不改）；实施状态只能经该工具写入（evolution_proposal 直接置
//! implemented 被 8030 拦）。不合入不 push——合入由用户定。
//!
//! v3（D57-v3 §3）常驻协调者：同一 Scene::Evolution 会话被壳按多种触发唤醒（scheduled / chat /
//! subagent_report / patrol），场景段改为「协调者」口径（见 bbrt_session SCENE_EVOLUTION）。本模块随之：
//! ①confirm 须跨一轮——创建轮（origin_round）不能确认；②`evolution_context` 增量模式（since_round：
//! 从 rounds.jsonl 查该轮 startedAt，只列之后变化的机会/提案/决策，查不到回落全量）；③巡检建议
//! `evolution_suggest` 写 `suggestions.json`（每轮 ≤5，壳渲染建议卡、改 status）；④evidence 认
//! `user：<原话>` 形态（用户在对话里给的线索）。

use std::cmp::Reverse;
use std::collections::HashSet;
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

pub(crate) const DOC_CAP: usize = 60_000;
const CONTEXT_DOC_CAP: usize = 12_000;
const CONTEXT_TOTAL_CAP: usize = 48_000;
const PROPOSAL_BODY_CAP: usize = 60_000;
const RESEARCH_NOTE_CAP: usize = 20_000;
/// 注意力预算（D57 §14）：同项目待决策上限，超过拒建——负责人须合并或自行解决；
/// v2：severity=high 的决策不受此限（§3.8）
const PENDING_DECISION_CAP: usize = 6;
const WAKE_MIN_SECS: i64 = 60;
const WAKE_MAX_SECS: i64 = 30 * 86_400;
/// 否决查重（§3.7）：新建与已否决事项的 Jaccard 相似度达到此值即拒建
const REJECT_SIMILARITY: f64 = 0.4;
/// 上下文「已否决」段最多列多少条
const REJECTED_LIST_CAP: usize = 30;
const DECISION_SEVERITIES: &[&str] = &["normal", "high"];
const DECISION_KINDS: &[&str] = &["direction", "scope", "cost", "risk", "other"];
const BUDGET_CLASSES: &[&str] = &["goal", "problem", "curiosity"];
/// v2 提案四段式（§3.5）：四段各 ≤200 字；research_ref 同限
const PROPOSAL_SECTION_CAP: usize = 200;
/// v2 反方评审（§2.3）：objections ≤8 条、各 ≤200 字
const REVIEW_OBJECTIONS_CAP: usize = 8;
const REVIEW_VERDICTS: &[&str] = &["approve", "revise", "reject"];
/// v3 巡检建议（§6）：每轮上限、三段字数上限、上下文只列最近多少条 status=new
const SUGGEST_PER_ROUND_CAP: usize = 5;
const SUGGEST_TITLE_CAP: usize = 80;
const SUGGEST_WHY_CAP: usize = 400;
const SUGGEST_ASK_CAP: usize = 2_000;
const SUGGEST_LIST_CAP: usize = 20;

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
    // v3 §5：实施轮收尾写入（只能经 evolution_finish_implement）
    "implemented",
];
/// v3 §5 实施结论
const IMPLEMENT_OUTCOMES: &[&str] = &["implemented", "partial", "failed", "aborted"];
const IMPLEMENT_TEXT_CAP: usize = 2000;
const IMPLEMENT_COMMITS_CAP: usize = 100;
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
    /// v2 两轮确认制（§3.2）：被复核确认的轮次数，≥1 才可升提案（status=proposed）
    #[serde(default)]
    pub confirmed_rounds: u32,
    /// v2：最近一次确认所在 round id——同一轮重复 confirm 不计（幂等）
    #[serde(default)]
    pub last_confirmed_round: Option<String>,
    /// v2：创建所在 round id——「本轮已建数」预算按它统计
    #[serde(default)]
    pub origin_round: Option<String>,
    /// v2 预算归类（§3.3）：goal | problem | curiosity（curiosity 另受好奇心配额约束）
    #[serde(default = "default_budget_class")]
    pub budget_class: String,
    /// v2（§3.9）：与用户近 24h 活跃重叠——升提案须 confirmed_rounds ≥2（多观察一轮）
    #[serde(default)]
    pub user_activity_overlap: bool,
}

fn default_budget_class() -> String {
    "goal".into()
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
    // ── v2 四段式（§2.2/§3.5）：各 ≤200 字，禁代码标识符；正文文件由四段渲染 ──
    #[serde(default)]
    pub scenario: String,
    #[serde(default)]
    pub current: String,
    #[serde(default)]
    pub approach: String,
    #[serde(default)]
    pub cost: String,
    /// v2：技术细节指向 research/<O-n>.md 的引用（可选，≤200 字）
    #[serde(default)]
    pub research_ref: String,
    /// v2：是否改变用户可见行为——进 reviewing 前须方向决策卡 resolved
    #[serde(default)]
    pub user_visible: bool,
    /// v2：用户在提案卡下的一句话补充（壳侧 evolution_comment 追加，只追加不删）
    #[serde(default)]
    pub user_comments: Vec<UserComment>,
    /// v2：征询决策卡 id（user_visible=true 时进 reviewing 前须 resolved）
    #[serde(default)]
    pub direction_decision_id: Option<String>,
    /// v2：反方评审记录（action=review 写入；verified 由壳对账后写，RT 不动）
    #[serde(default)]
    pub reviews: Vec<Review>,
}

/// v2（§2.2）：用户的一句话补充；`consumed_round` 为 None 表示负责人尚未在修订里消化
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct UserComment {
    pub at: i64,
    pub text: String,
    #[serde(default)]
    pub consumed_round: Option<String>,
}

/// v2（§2.3）：评审记录——评审子 agent 的回报由负责人带 run_id 写入；
/// `verified` 由壳在 settle 时对账（run_id 是否为本轮评审子 agent），None=未对账
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Review {
    pub at: i64,
    pub run_id: String,
    #[serde(default)]
    pub round_id: String,
    /// approve | revise | reject
    pub verdict: String,
    #[serde(default)]
    pub objections: Vec<String>,
    #[serde(default)]
    pub addressed: Vec<String>,
    #[serde(default)]
    pub verified: Option<bool>,
    /// 写入该评审时提案的 revision——「被拒后正文是否已改」的机械判据（§2.2 4c）
    #[serde(default)]
    pub revision_at: u32,
}

/// v3（§5）实施轮结论（evolution_finish_implement 写；壳 settle 与前端「查看 diff」读）。
/// `proposals/<P-n>/implement.json` 是它的数组——同一提案可多轮实施，最新一条在末尾
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct ImplementRecord {
    pub at: i64,
    #[serde(default)]
    pub round_id: String,
    /// implemented | partial | failed | aborted
    pub outcome: String,
    pub summary: String,
    /// 隔离分支名（evo/P-xxx-<ts>；aborted 可空）
    #[serde(default)]
    pub branch: String,
    /// 分支上的提交（<hash> <subject>）
    #[serde(default)]
    pub commits: Vec<String>,
    /// 隔离 worktree 的绝对路径
    #[serde(default)]
    pub impl_dir: String,
    #[serde(default)]
    pub tests_run: u32,
    #[serde(default)]
    pub tests_passed: u32,
    /// 门禁输出尾部（≤2000 字）
    #[serde(default)]
    pub gate_tail: String,
}

/// v3（§6）巡检建议：patrol 轮只读扫描的产物，壳读 suggestions.json 渲染建议卡（「采纳为机会」
/// = 把 ask 作为 chat 消息发回常驻会话 / 「忽略」）。RT 只追加 status=new；adopted / dismissed
/// 由壳改。`id` S-nnn 按文件内最大序号递增（壳裁剪旧条目不撞号）
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Suggestion {
    pub id: String,
    pub title: String,
    pub why: String,
    /// 用户点「采纳」时发回常驻会话的一句话请求（可空）
    #[serde(default)]
    pub ask: String,
    pub at: i64,
    /// v3：产出所在 round id——「本轮 ≤5」按它统计；无 project.json 时 None（不限）
    #[serde(default)]
    pub round_id: Option<String>,
    /// new | adopted | dismissed（后两者壳写）
    pub status: String,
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
    /// v2（§2.4/§3.8）：normal | high——high 不受 pending 上限约束，UI 置顶
    #[serde(default = "default_severity")]
    pub severity: String,
    /// v2（§2.4）：direction | scope | cost | risk | other
    #[serde(default = "default_decision_kind")]
    pub kind: String,
}

fn default_severity() -> String {
    "normal".into()
}

fn default_decision_kind() -> String {
    "other".into()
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
pub(crate) fn project_dir(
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
        // v5.1：隔离工作树里的 worker——cwd 是 worktree（壳代建，不是登记项目），
        // 按它解不到登记行；顺着 worktree 的 .git 文件指回主仓库再查一次，任务/成果
        // 才能落回原项目的状态目录（否则落 fallback 键、找不到任务）
        .or_else(|| {
            let main = worktree_main_repo(&real)?;
            store.and_then(|s| {
                let st = lock_store(s);
                st.get_workspace_by_path(&main.to_string_lossy())
                    .ok()
                    .flatten()
                    .map(|w| w.id)
            })
            .filter(|id| !id.is_empty())
        })
        .unwrap_or_else(|| fallback_key(&real));
    Ok(root.join("projects").join(id))
}

/// git worktree 的根目录里 `.git` 是个文件（不是目录），内容 `gitdir: <主仓>/.git/worktrees/<名>`；
/// 由此指回主仓库根。不是 worktree（.git 是目录 / 文件读不到 / 格式不认）回 None
fn worktree_main_repo(ws: &Path) -> Option<PathBuf> {
    let git_file = ws.join(".git");
    if !git_file.is_file() {
        return None;
    }
    let raw = fs::read_to_string(&git_file).ok()?;
    let line = raw.lines().next()?.trim();
    let gitdir = line.strip_prefix("gitdir:")?.trim();
    let gitdir = Path::new(gitdir);
    // <主仓>/.git/worktrees/<名> → 砍三层
    let wt = gitdir.parent()?; // .../.git/worktrees
    if wt.file_name()?.to_str()? != "worktrees" {
        return None;
    }
    let dot_git = wt.parent()?; // .../.git
    if dot_git.file_name()?.to_str()? != ".git" {
        return None;
    }
    let main = dot_git.parent()?; // 主仓根
    // 相对路径形态（老 git）按 worktree 根解析
    let abs = if main.is_relative() { ws.join(main) } else { main.to_path_buf() };
    fs::canonicalize(abs).ok()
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

pub(crate) fn write_atomic(path: &Path, content: &str) -> Result<(), ToolBlock> {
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

pub(crate) fn read_doc(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

/// 文档名 → 文件名（D57 v5 §14：`project_doc_*` 与 `evolution_update_doc` 读写同一批文件，
/// 都在 `{项目目录}/<NAME>.md`——两套工具共用一份，不另建目录或副本）
pub(crate) fn doc_file(doc: &str) -> Option<&'static str> {
    match doc {
        "goals" => Some("GOALS.md"),
        "principles" => Some("PRINCIPLES.md"),
        "knowledge" => Some("KNOWLEDGE.md"),
        "overview" => Some("OVERVIEW.md"),
        _ => None,
    }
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

// ── v2 机制：预算 / 否决查重 / evidence 格式 ───────────────────────────────

/// 进化倾向 → 每轮硬预算（§3.3）：(新机会/轮, 子 agent/轮, 好奇心配额)；表外值按 3（平衡）
pub(super) fn budget_for(tendency: u32) -> (u32, u32, u32) {
    match tendency {
        1 => (0, 2, 0),
        2 => (1, 3, 0),
        3 => (2, 4, 1),
        4 => (3, 6, 2),
        5 => (4, 8, 3),
        _ => (2, 4, 1),
    }
}

/// 壳写的 project.json 里本模块只读的键：当前轮 id（confirm 幂等 / 预算统计）、倾向、
/// 用户覆盖的新机会上限。文件缺失或解析失败 → None（测试环境/未开启进化）。
/// D57 v2 §3.3：进化项目每轮子 agent 预算（给 loop_runner 的 spawn 截断用）。
/// 非进化目录 / 未装配 → None。与壳侧 `store::budget_for` 同表。
pub(crate) fn spawn_cap_for(
    workspace: Option<&Path>,
    evolution_dir: Option<&Path>,
    store: Option<&Arc<Mutex<Store>>>,
) -> Option<u32> {
    let dir = project_dir(workspace, evolution_dir, store).ok()?;
    let project = read_project_json(&dir)?;
    let tendency = project.get("tendency").and_then(Value::as_u64).unwrap_or(3) as u32;
    Some(budget_for(tendency).1)
}

pub(crate) fn read_project_json(dir: &Path) -> Option<Value> {
    let raw = fs::read_to_string(dir.join("project.json")).ok()?;
    if raw.trim().is_empty() {
        return None;
    }
    serde_json::from_str::<Value>(&raw).ok()
}

fn current_round_id(project: Option<&Value>) -> Option<String> {
    project
        .and_then(|v| v.get("activeRoundId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// v3 增量模式（§3）：rounds.jsonl（壳写，每轮一行）里该轮的 startedAt——since_round 的参照点；
/// 查不到 / 行坏 / 无 startedAt → None（调用方回落全量）
fn round_started_at(dir: &Path, round_id: &str) -> Option<i64> {
    fs::read_to_string(dir.join("rounds.jsonl"))
        .ok()?
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v.get("id").and_then(Value::as_str) == Some(round_id))
        .and_then(|v| v.get("startedAt").and_then(Value::as_i64))
}

/// 否决查重的分词（§3.7）：英文/数字按 `\w+` 切小写；中文按每 2 个相邻汉字一个 token
/// （单个孤立汉字丢弃）；长度 <2 的 token 丢弃
fn tokens(s: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    let mut word = String::new();
    let mut cjk: Vec<char> = Vec::new();
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            word.push(ch);
            cjk.clear();
        } else {
            if word.chars().count() >= 2 {
                out.insert(word.to_lowercase());
            }
            word.clear();
            if ('一'..='鿿').contains(&ch) {
                cjk.push(ch);
                if cjk.len() == 2 {
                    let t: String = cjk.iter().collect();
                    out.insert(t);
                    cjk.remove(0);
                }
            } else {
                cjk.clear();
            }
        }
    }
    if word.chars().count() >= 2 {
        out.insert(word.to_lowercase());
    }
    out
}

fn jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.iter().filter(|t| b.contains(*t)).count();
    let union = a.len() + b.len() - inter;
    if union == 0 {
        0.0
    } else {
        inter as f64 / union as f64
    }
}

/// evidence 合规形态（§2.1）：`路径:行号` / `sess_xxxxxxxx` / `http(s)://` 任一——包含匹配，
/// 条目可带前后说明文字（「src/a.rs:12 导出后手工 diff」合规）
fn evidence_ok(item: &str) -> bool {
    let s = item.trim();
    if s.contains("http://") || s.contains("https://") {
        return true;
    }
    // v3（§3）：用户在对话里给的线索——「user：<原话>」/「用户：<原话>」四种写法（协调者不读仓库，
    // 线索的可核实处就是常驻会话的对话记录）
    if let Some(rest) = ["user:", "user：", "用户:", "用户："]
        .iter()
        .find_map(|p| s.strip_prefix(p))
    {
        return !rest.trim().is_empty();
    }
    if let Some(p) = s.find("sess_") {
        let hex: String = s[p + 5..]
            .chars()
            .take_while(|c| c.is_ascii_hexdigit())
            .collect();
        if hex.len() >= 8 {
            return true;
        }
    }
    // 路径:行号 —— 概念正则 [\w./-]+\.\w+:\d+：扩展名(≥1 字母数字) + ':' + 数字，后不以数字续
    let bytes: Vec<char> = s.chars().collect();
    for (i, ch) in bytes.iter().enumerate() {
        if *ch != ':' {
            continue;
        }
        let mut j = i;
        while j > 0
            && (bytes[j - 1].is_alphanumeric() || matches!(bytes[j - 1], '.' | '_' | '/' | '-'))
        {
            j -= 1;
        }
        // [j, i) 是路径；要求 形如 stem.ext（ext 非空、全字母数字）
        let path: String = bytes[j..i].iter().collect();
        let has_ext = path
            .rfind('.')
            .map(|d| {
                d > 0 && d + 1 < path.len() && path[d + 1..].chars().all(|c| c.is_alphanumeric())
            })
            .unwrap_or(false);
        if !has_ext {
            continue;
        }
        let mut k = i + 1;
        while k < bytes.len() && bytes[k].is_ascii_digit() {
            k += 1;
        }
        if k > i + 1 {
            return true;
        }
    }
    false
}

fn evidence_error(bad: &[String]) -> ToolBlock {
    deny(
        CODE_ARGS,
        format!(
            "evolution_opportunity：evidence 须 ≥1 条且每条可核实，以下 {} 条不合规：{}；合规形态任一：① 路径:行号（如 src/main.rs:120）② 会话 id（sess_ 开头 8 位 hex）③ http(s):// 链接 ④ user：<用户原话>（用户在对话里给的线索）",
            bad.len(),
            bad.iter().map(|b| format!("「{b}」")).collect::<Vec<_>>().join("、")
        ),
    )
}

/// 否决查重（§3.7）：title+problem（机会）/ title+note（提案）与所有已否决事项比对，
/// Jaccard ≥ REJECT_SIMILARITY 即返回命中的 (id, title)；`explicit` 里列了该 id 则跳过。
/// 任一侧 token 集为空不比（无可比内容）。
fn rejected_duplicate_of<'a>(
    state: &'a State,
    text_a: &str,
    text_b: &str,
    explicit: &[String],
) -> Option<(&'a str, &'a str)> {
    let mine = tokens(&format!("{text_a} {text_b}"));
    if mine.is_empty() {
        return None;
    }
    let candidates: Vec<(&str, &str, String)> = state
        .opportunities
        .iter()
        .filter(|o| o.status == "rejected")
        .map(|o| (o.id.as_str(), o.title.as_str(), o.reason.clone()))
        .chain(
            state
                .proposals
                .iter()
                .filter(|p| p.status == "rejected")
                .map(|p| (p.id.as_str(), p.title.as_str(), p.note.clone())),
        )
        .collect();
    for (id, title, reason) in candidates {
        if explicit.iter().any(|e| e == id) {
            continue;
        }
        let theirs = tokens(&format!("{title} {reason}"));
        if jaccard(&mine, &theirs) >= REJECT_SIMILARITY {
            return Some((id, title));
        }
    }
    None
}

fn not_duplicate_error(id: &str, title: &str) -> ToolBlock {
    deny(
        CODE_STATE,
        format!(
            "与 {id} 已否决事项相似度过高：{title}；若情况已变可传 explicit_not_duplicate_of=[\"{id}\"]"
        ),
    )
}

// ── v2.1 提案四段式 / 反方评审 ────────────────────────────────────────────────

/// 提案正文（§3.5）：结构化四段，`research_ref` 可选
#[derive(Clone, Debug, Default)]
struct ProposalBody {
    scenario: String,
    current: String,
    approach: String,
    cost: String,
    research_ref: String,
}

impl ProposalBody {
    fn sections(&self) -> [(&'static str, &str); 4] {
        [
            ("scenario", &self.scenario),
            ("current", &self.current),
            ("approach", &self.approach),
            ("cost", &self.cost),
        ]
    }

    /// 四段 → proposal.md（§3.5 固定格式：四节标题 + 分隔线 + note）
    fn render(&self, note: &str) -> String {
        let mut s = String::new();
        for (i, (_, text)) in self.sections().iter().enumerate() {
            let head = match i {
                0 => "## 场景",
                1 => "## 现状",
                2 => "## 方案",
                _ => "## 代价",
            };
            s.push_str(head);
            s.push('\n');
            s.push_str(text.trim());
            s.push('\n');
        }
        if !self.research_ref.trim().is_empty() {
            s.push_str(&format!("技术细节：{}\n", self.research_ref.trim()));
        }
        s.push_str("\n---\n");
        s.push_str(note.trim());
        s.push('\n');
        s
    }
}

/// 解析 `body` 参数：对象形态（§3.5）；字符串形态是 V1 的自由 Markdown，拒（8002）。
/// 缺段与超长在此拒；代码标识符扫描见 `code_identifier_hit`。
fn parse_body(body: Option<&Value>, note: &str) -> Result<ProposalBody, ToolBlock> {
    let body_err = || {
        deny(
            CODE_ARGS,
            "evolution_proposal：body 须为对象 {scenario, current, approach, cost}（四段各非空且 ≤200 字，不写实现细节）",
        )
    };
    let obj = body.and_then(Value::as_object).ok_or_else(body_err)?;
    let get = |k: &str| {
        obj.get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_string()
    };
    let b = ProposalBody {
        scenario: get("scenario"),
        current: get("current"),
        approach: get("approach"),
        cost: get("cost"),
        research_ref: get("research_ref"),
    };
    let missing: Vec<&str> = b
        .sections()
        .iter()
        .filter(|(_, s)| s.is_empty())
        .map(|(k, _)| *k)
        .collect();
    if !missing.is_empty() {
        return Err(deny(
            CODE_ARGS,
            format!(
                "evolution_proposal：body 缺少或为空的段：{}（四段 scenario/current/approach/cost 均必填）",
                missing.join("、")
            ),
        ));
    }
    let too_long: Vec<String> = b
        .sections()
        .iter()
        .filter(|(_, s)| s.chars().count() > PROPOSAL_SECTION_CAP)
        .map(|(k, s)| format!("{k}（{} 字）", s.chars().count()))
        .chain(
            (b.research_ref.chars().count() > PROPOSAL_SECTION_CAP)
                .then(|| format!("research_ref（{} 字）", b.research_ref.chars().count())),
        )
        .collect();
    if !too_long.is_empty() {
        return Err(deny(
            CODE_ARGS,
            format!(
                "evolution_proposal：以下段超过 {PROPOSAL_SECTION_CAP} 字：{}",
                too_long.join("、")
            ),
        ));
    }
    if let Some(hit) = b
        .sections()
        .iter()
        .map(|(_, s)| *s)
        .chain(std::iter::once(b.research_ref.as_str()))
        .chain(std::iter::once(note))
        .find_map(code_identifier_hit)
    {
        return Err(deny(
            CODE_ARGS,
            format!(
                "evolution_proposal：提案正文不写实现细节（不含文件名/函数名），技术细节放 research 笔记；命中「{hit}」"
            ),
        ));
    }
    Ok(b)
}

/// 代码标识符扫描（§2.2，手写、不引 regex）：概念正则
/// `[A-Za-z_][\w.-]*\.(ts|tsx|rs|go|py|java|vue|js|jsx|css|html|md|sql|sh)\b`、`\bfn\s+\w+`、
/// `\bfunction\s+\w+`、`\b\w+\(\w*\)`（函数调用形态；中文括号不算，括号内可空）。
/// 返回首个命中片段（供错误文案点名）。
fn code_identifier_hit(s: &str) -> Option<String> {
    const EXTS: &[&str] = &[
        "ts", "tsx", "rs", "go", "py", "java", "vue", "js", "jsx", "css", "html", "md", "sql", "sh",
    ];
    let ch: Vec<char> = s.chars().collect();
    let n = ch.len();
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    for i in 0..n {
        if ch[i] != '.' {
            continue;
        }
        // 点前须是标识符字符，且起点（向前走到非 [\w.-]）以字母/下划线开头
        if i == 0 || !is_word(ch[i - 1]) {
            continue;
        }
        let mut j = i;
        while j > 0 && (is_word(ch[j - 1]) || ch[j - 1] == '.') {
            j -= 1;
        }
        if j >= i || !(ch[j].is_ascii_alphabetic() || ch[j] == '_') {
            continue;
        }
        let mut k = i + 1;
        while k < n && ch[k].is_ascii_alphanumeric() {
            k += 1;
        }
        let ext: String = ch[i + 1..k].iter().collect();
        if EXTS.contains(&ext.as_str()) && (k >= n || !is_word(ch[k])) {
            return Some(ch[j..k].iter().collect());
        }
    }
    for kw in ["fn", "function"] {
        let kwc: Vec<char> = kw.chars().collect();
        let mut i = 0;
        while i + kwc.len() <= n {
            if ch[i..i + kwc.len()] == kwc[..]
                && (i == 0 || !(is_word(ch[i - 1]) || ch[i - 1] == '-'))
            {
                let ws = i + kwc.len();
                let mut k = ws;
                while k < n && ch[k].is_whitespace() {
                    k += 1;
                }
                if k > ws && k < n && (ch[k].is_alphabetic() || ch[k] == '_') {
                    let mut e = k;
                    while e < n && is_word(ch[e]) {
                        e += 1;
                    }
                    return Some(ch[i..e].iter().collect());
                }
                i = ws.max(i + 1);
                continue;
            }
            i += 1;
        }
    }
    // 函数调用形态：`\b\w+\(` —— 左括号前紧贴 \w，括号内只允许 \w 与空白，到右括号闭合成命中。
    // 中文括号（（ ））不在扫描范围；未闭合不算。
    for i in 0..n {
        if ch[i] != '(' || i == 0 || !is_word(ch[i - 1]) {
            continue;
        }
        let mut j = i;
        while j > 0 && is_word(ch[j - 1]) {
            j -= 1;
        }
        if j == i {
            continue;
        }
        let mut k = i + 1;
        while k < n && (is_word(ch[k]) || ch[k].is_whitespace()) {
            k += 1;
        }
        if k < n && ch[k] == ')' {
            return Some(ch[j..=k].iter().collect());
        }
    }
    None
}

/// 解析 `consumed_comment_idx`（§3.5）：非负整数数组；越界下标拒（8002）
fn consumed_comment_idx(args: &Value, comments: &[UserComment]) -> Result<Vec<usize>, ToolBlock> {
    let raw = match args.get("consumed_comment_idx") {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(a)) => a.clone(),
        Some(_) => {
            return Err(deny(
                CODE_ARGS,
                "evolution_proposal：consumed_comment_idx 须为整数数组（user_comments 的下标）",
            ))
        }
    };
    let mut out = Vec::new();
    for v in raw {
        let i = v.as_u64().ok_or_else(|| {
            deny(
                CODE_ARGS,
                "evolution_proposal：consumed_comment_idx 须为整数数组",
            )
        })? as usize;
        if i >= comments.len() {
            return Err(deny(
                CODE_ARGS,
                format!(
                    "evolution_proposal：consumed_comment_idx 下标 {i} 越界（该提案有 {} 条用户补充）",
                    comments.len()
                ),
            ));
        }
        out.push(i);
    }
    Ok(out)
}

/// 状态迁移校验（§2.2）：按「当前 status → 目标 status」拦；其它迁移不拦
fn check_proposal_transition(
    dir: &Path,
    p: &Proposal,
    target: &str,
    note: &str,
) -> Result<(), ToolBlock> {
    if p.status == target {
        return Ok(());
    }
    match target {
        "reviewing" => {
            let pending = p
                .user_comments
                .iter()
                .filter(|c| c.consumed_round.is_none())
                .count();
            if pending > 0 {
                return Err(deny(
                    CODE_STATE,
                    format!("用户有 {pending} 条未消化的补充，先修订并标 consumed_comment_idx"),
                ));
            }
            if p.user_visible {
                let did = p.direction_decision_id.as_deref().unwrap_or("");
                let resolved = !did.is_empty()
                    && list_decisions(dir)
                        .into_iter()
                        .any(|d| d.id == did && d.status == "resolved");
                if !resolved {
                    return Err(deny(
                        CODE_STATE,
                        "涉及用户可见变化，须先建方向决策卡并等用户定夺（direction_decision_id 指向 resolved 的 kind=direction 决策）",
                    ));
                }
            }
            if let Some(last) = p.reviews.last() {
                if last.verdict == "reject" && p.revision <= last.revision_at {
                    return Err(deny(CODE_STATE, "上次评审被拒，请先修订"));
                }
            }
            Ok(())
        }
        "final" => {
            let Some(last) = p.reviews.last() else {
                return Err(deny(CODE_STATE, "未经反方评审通过不得定稿（无评审记录）"));
            };
            let passed = last.verdict == "approve"
                && last.objections.len() == last.addressed.len()
                && last.addressed.iter().all(|a| !a.trim().is_empty())
                && last.verified != Some(false);
            if !passed {
                return Err(deny(
                    CODE_STATE,
                    format!(
                        "未经反方评审通过不得定稿（最后一条评审 verdict={}，objections {} 条 / addressed {} 条，verified={}）",
                        last.verdict,
                        last.objections.len(),
                        last.addressed.len(),
                        last.verified.map(|b| b.to_string()).unwrap_or_else(|| "未对账".into())
                    ),
                ));
            }
            Ok(())
        }
        "rejected" => {
            if note.trim().is_empty() {
                return Err(deny(CODE_ARGS, "evolution_proposal：拒绝须给理由（note）"));
            }
            Ok(())
        }
        // v3 §5：实施状态只能经 evolution_finish_implement 写入（它落 implement.json 证据）
        "implemented" => {
            if !dir
                .join("proposals")
                .join(&p.id)
                .join("implement.json")
                .is_file()
            {
                return Err(deny(
                    CODE_STATE,
                    "实施状态只能经 evolution_finish_implement 写入（先在隔离分支完成实施并留门禁证据）",
                ));
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

// ── 工具定义 ────────────────────────────────────────────────────────────────

pub fn context_def() -> ToolDef {
    ToolDef {
        name: "evolution_context".into(),
        description: "Read the shared evolution state of this project (the only memory that \
                      persists between evolution rounds): project config (tendency, vision), \
                      GOALS.md / PRINCIPLES.md (user-owned), OVERVIEW.md / CAPABILITIES.md / \
                      ROADMAP.md, active opportunities, proposals, pending decisions and the \
                      last rounds' conclusions. Call it first in every turn. Pass `id` \
                      (O-…/P-…/D-…) to read one object in full (proposal body / research \
                      notes included); pass `include` to limit sections: config, goals, \
                      principles, overview, capabilities, roadmap, opportunities, proposals, \
                      decisions, rejected, rounds, suggestions. In the resident session pass \
                       `since_round` (the previous round id, listed in the rounds section) to \
                       get only the opportunities / proposals / decisions changed after that \
                       round started instead of the full lists"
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
                },
                "since_round": {
                    "type": "string",
                    "description": "Incremental mode: a previous round id (from the rounds section) — opportunities / proposals / decisions sections then list only what changed after that round started; unknown id falls back to the full lists"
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
        description: "Create, update or confirm an improvement opportunity (机会) in the \
                      shared pool. Every candidate must state the problem and at least one \
                      verifiable evidence item (a `path:line`, a session id `sess_…`, or an \
                      http(s) link); statuses move forward investigating → evidence → \
                      evaluating → shaping → reviewing → proposed, or sideways to watching / \
                      waiting_decision; rejected, archived and superseded require `reason`. \
                      Two-round rule: an opportunity becomes `proposed` only after it was \
                      re-confirmed in a later round (`action=confirm`), never in the round it \
                      was created. Each round has a hard budget of new opportunities derived \
                      from the project's tendency (curiosity-class ones have a smaller quota); \
                      re-confirming existing opportunities is not budgeted. Items too similar to \
                      a previously rejected one are refused — pass `explicit_not_duplicate_of` \
                      only if circumstances really changed. Fewer, well-evidenced opportunities \
                      beat many vague ones. `research_note` appends a dated note to the \
                      opportunity's research file"
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "description": "Existing opportunity id (O-…); omit to create; required for action=confirm" },
                "action": { "type": "string", "enum": ["confirm"], "description": "confirm: re-confirm this opportunity still holds (counts once per round; needed before it can become proposed)" },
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
                "evidence": { "type": "array", "items": { "type": "string" }, "description": "≥1 verifiable item, each one of: `path:line` (src/main.rs:120), a session id (sess_xxxxxxxx), or an http(s):// link, or `user:<the user's words>` for a clue the user gave in the chat" },
                "budget_class": { "type": "string", "enum": BUDGET_CLASSES, "description": "goal (serves a stated goal) | problem (fixes a pain) | curiosity (exploratory; smaller per-round quota)" },
                "user_activity_overlap": { "type": "boolean", "description": "Overlaps with what the user worked on in the last 24h (then it needs a second confirmation round before becoming a proposal)" },
                "explicit_not_duplicate_of": { "type": "array", "items": { "type": "string" }, "description": "Rejected object ids (O-…/P-…) you knowingly re-raise because circumstances changed" },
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
        description: "Create, update or review a proposal (提案) for an existing opportunity. \
                       `body` is structured (four parts, each ≤200 chars, no code identifiers \
                       — file names / function names / calls belong in the research note): \
                       scenario (which interaction, what the user hits), current (how it \
                       works today), approach (what to change, in product terms), cost \
                       (trade-offs); `research_ref` optionally points at research/<O-id>.md. \
                       Every body change on an existing proposal is saved as a new revision. \
                       Statuses and their gates: draft → shaping (free) → reviewing (all user \
                       comments must be consumed via `consumed_comment_idx`; if \
                       `user_visible` the `direction_decision_id` decision must be resolved; \
                       after a rejected review the body must be revised first) → final (the \
                       last `action=review` record must be verdict=approve with every \
                       objection addressed, and not flagged unverified). `rejected` requires \
                       `note` (the reason). accepted / deferred are the user's calls. \
                       `action=review` records the adversarial reviewer subagent's verdict: \
                       `run_id` required, `verdict` approve|revise|reject, `objections` ≤8 \
                       (each ≤200 chars), `addressed` must be the same length (your reply \
                       to each objection; empty array only when there are no objections). \
                       verdict=reject sets the proposal to rejected automatically. \
                       Creating requires the opportunity to be confirmed in a later round \
                       (twice if it overlaps with recent user activity). One proposal per \
                       opportunity unless the scope genuinely splits"
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "description": "Existing proposal id (P-…); omit to create" },
                "opportunity_id": { "type": "string", "description": "O-… (required when creating)" },
                "title": { "type": "string", "maxLength": 120 },
                "status": { "type": "string", "enum": PROPOSAL_STATUSES, "description": "Target status; transitions are validated (see reviewing / final / rejected gates)" },
                "body": {
                    "type": "object",
                    "properties": {
                        "scenario": { "type": "string", "description": "Which interaction scenario, what the user runs into (non-empty, ≤200 chars, no code identifiers)" },
                        "current": { "type": "string", "description": "How it works today (non-empty, ≤200 chars)" },
                        "approach": { "type": "string", "description": "What to change, in product terms (non-empty, ≤200 chars)" },
                        "cost": { "type": "string", "description": "Cost / trade-offs (non-empty, ≤200 chars)" },
                        "research_ref": { "type": "string", "description": "Optional pointer to technical details, e.g. research/O-001.md (≤200 chars)" }
                    },
                    "required": ["scenario", "current", "approach", "cost"]
                },
                "note": { "type": "string", "description": "What changed in this revision / why; required when status is rejected" },
                "user_visible": { "type": "boolean", "description": "The proposal changes user-visible behaviour (then reviewing needs a resolved direction decision)" },
                "direction_decision_id": { "type": "string", "description": "D-… of the direction decision (kind=direction) backing a user_visible proposal" },
                "consumed_comment_idx": { "type": "array", "items": { "type": "integer" }, "description": "Indexes into user_comments that this revision addressed (marks them consumed in the current round)" },
                "action": { "type": "string", "enum": ["review"], "description": "review: record the adversarial reviewer's verdict (needs id, run_id, verdict, objections, addressed)" },
                "run_id": { "type": "string", "description": "action=review: the reviewer subagent's run id (verified by the shell at round settle)" },
                "verdict": { "type": "string", "enum": REVIEW_VERDICTS, "description": "action=review: approve | revise | reject" },
                "objections": { "type": "array", "items": { "type": "string" }, "description": "action=review: the reviewer's objections (≤8, each ≤200 chars)" },
                "addressed": { "type": "array", "items": { "type": "string" }, "description": "action=review: your reply to each objection, same length as objections, none empty" },
                "explicit_not_duplicate_of": { "type": "array", "items": { "type": "string" }, "description": "Rejected object ids you knowingly re-raise because circumstances changed" }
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
                "severity": { "type": "string", "enum": DECISION_SEVERITIES, "description": "normal (default) | high — urgent, bypasses the pending cap and is pinned on top" },
                "kind": { "type": "string", "enum": DECISION_KINDS, "description": "direction | scope | cost | risk | other (default)" },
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
                      user will read, and when to wake the project lead again. Only for rounds \
                      whose first message asks for it (init / scheduled / manual / decision / \
                      goal): call it exactly once, as the last action. Never in chat, \
                      【后台回报】 or 【巡检】 turns — those end without it (the shell keeps \
                      the planned wakeup). outcome=no_action \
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

/// v3 §5 实施轮收尾件：只在 Scene::EvolutionImplement 工具面（协调者与其它会话不进面）
pub fn finish_implement_def() -> ToolDef {
    ToolDef {
        name: "evolution_finish_implement".into(),
        description: "Close the implementation round for one proposal — call it exactly once, as \
                       the last action. Records what was implemented on the isolated branch, the \
                       commits, the gate evidence (what ran / how many passed / output tail) and \
                       the outcome: implemented = done and the gate passed; partial = budget ran \
                       out (state precisely what remains); failed = the implementation cannot \
                       work; aborted = could not start. An honest failure beats a claimed pass. \
                       Sets the proposal status to implemented (failed/aborted leave it); nothing \
                       is merged — the user decides"
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "proposal_id": { "type": "string", "description": "The proposal being implemented (P-xxx)" },
                "outcome": { "type": "string", "enum": IMPLEMENT_OUTCOMES },
                "summary": { "type": "string", "maxLength": 2000, "description": "What was done / what remains, for the user (≤2000 chars)" },
                "branch": { "type": "string", "description": "Isolated branch name (evo/P-xxx-<ts>); required for implemented/partial" },
                "commits": { "type": "array", "items": { "type": "string" }, "description": "Commits on the branch: `<hash> <subject>`" },
                "impl_dir": { "type": "string", "description": "Absolute path of the isolated worktree" },
                "tests_run": { "type": "integer", "description": "Tests executed by the gate (0 if the project has none)" },
                "tests_passed": { "type": "integer", "description": "Tests passed" },
                "gate_tail": { "type": "string", "maxLength": 2000, "description": "Tail of the gate output (≤2000 chars); name the commands that ran" }
            },
            "required": ["proposal_id", "outcome", "summary"]
        }),
        risk: RiskLevel::Low,
        category: bbrt_sec::gate::ActionCategory::ReadOnly,
        read_only: false,
    }
}

/// v3 巡检建议（§6）：只在 【巡检】 轮用——只读扫描后把值得看的事项写成建议卡，壳渲染
/// 「采纳为机会 / 忽略」；无事不调（回 quiet marker）。注册与派发接线在 builtin/mod.rs 与
/// pipeline.rs，gate.rs 静态表登记 ReadOnly（漏登记会落任意命令档弹卡）
pub fn suggest_def() -> ToolDef {
    ToolDef {
        name: "evolution_suggest".into(),
        description: "Record one patrol suggestion (巡检建议) as a card the user can adopt as an \
                       opportunity or dismiss. Use it only in 【巡检】 turns after a read-only \
                       scan: `title` = what to look at (≤80 chars), `why` = the evidence and \
                       expected value in product terms (≤400 chars), `ask` = the one-line \
                       request sent to the coordinator when the user taps 采纳 (optional, \
                       ≤2000 chars). At most 5 per round. Nothing worth suggesting → do \
                       not call this tool, reply `[quiet]`"
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "title": { "type": "string", "maxLength": SUGGEST_TITLE_CAP, "description": "What to look at, in one line" },
                "why": { "type": "string", "maxLength": SUGGEST_WHY_CAP, "description": "Evidence and expected value, in product terms (no code identifiers)" },
                "ask": { "type": "string", "maxLength": SUGGEST_ASK_CAP, "description": "The one-line request to send when the user adopts it (e.g. 先做 O-xxx …)" }
            },
            "required": ["title", "why"]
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
    // v3 增量模式（§3）：since_round=上一轮 id → opportunities / proposals / decisions 只列
    // 该轮 startedAt 之后变化的对象（常驻会话每轮不必重读全量）；rounds.jsonl 查不到该轮 →
    // 回落全量并在开头标注
    let since_round = str_arg(args, "since_round");
    let since_ms = since_round
        .as_deref()
        .and_then(|rid| round_started_at(&dir, rid));
    let incremental = since_ms.is_some();
    // 对象时间戳是否晚于参照轮（全量模式恒 true）
    let changed = |at: i64| since_ms.is_none_or(|t| at > t);
    // 增量段首标（opportunities / proposals / decisions 三段各标一次）
    let inc_line: Option<String> = since_round
        .as_ref()
        .filter(|_| incremental)
        .map(|rid| format!("增量（自 {rid}）；全量请不传 since_round\n"));
    let mut out = String::new();
    if let Some(rid) = since_round.as_deref().filter(|_| !incremental) {
        out.push_str(&format!(
            "(since_round {rid} not found in rounds.jsonl — showing full context)\n"
        ));
    }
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
        if let Some(l) = &inc_line {
            out.push_str(l);
        }
        let all_active: Vec<&Opportunity> = state
            .opportunities
            .iter()
            .filter(|o| !matches!(o.status.as_str(), "rejected" | "archived" | "superseded"))
            .collect();
        // v3 增量：只列参照轮之后动过的
        let active: Vec<&Opportunity> = all_active
            .iter()
            .copied()
            .filter(|o| changed(o.updated_at.max(o.created_at)))
            .collect();
        if active.is_empty() {
            out.push_str(if incremental {
                "(none changed)\n"
            } else {
                "(none open)\n"
            });
        }
        // v2（§3.2）：confirmed_rounds=0 的先复核——每轮第一件事（增量模式下仍看全部未关闭的：
        // 复核义务不随增量消失，没列出的按 id 读）
        let to_review: Vec<&str> = all_active
            .iter()
            .filter(|o| o.confirmed_rounds == 0)
            .map(|o| o.id.as_str())
            .collect();
        if !to_review.is_empty() {
            out.push_str(&format!(
                "待复核（confirmed=0，本轮先复核）: {}\n",
                to_review.join(", ")
            ));
        }
        for o in &active {
            out.push_str(&format!(
                "- {} [{}] {} — confirmed: {}; goal: {}; problem: {}; evidence: {}; unknowns: {}\n",
                o.id,
                o.status,
                o.title,
                o.confirmed_rounds,
                o.goal,
                truncate_chars(&o.problem, 240).replace('\n', " "),
                o.evidence.len(),
                o.unknowns.len()
            ));
        }
        let closed = state.opportunities.len() - all_active.len();
        out.push_str(&format!(
            "({closed} rejected/archived/superseded — read by id)\n"
        ));
    }
    if want("proposals") {
        out.push_str("\n## Proposals\n");
        if let Some(l) = &inc_line {
            out.push_str(l);
        }
        let proposals: Vec<&Proposal> = state
            .proposals
            .iter()
            .filter(|p| changed(p.updated_at.max(p.created_at)))
            .collect();
        if proposals.is_empty() {
            out.push_str(if incremental {
                "(none changed)\n"
            } else {
                "(none)\n"
            });
        }
        for p in &proposals {
            // v2.1：方向可见性 / 未消化补充 / 评审概要——进 reviewing 前要同时看这三样
            let pending = p
                .user_comments
                .iter()
                .filter(|c| c.consumed_round.is_none())
                .count();
            let reviews = match p.reviews.last() {
                Some(r) => format!("{} (last={})", p.reviews.len(), r.verdict),
                None => "0".to_string(),
            };
            out.push_str(&format!(
                "- {} [{}] {} (for {}; rev {}; userVisible={}; comments pending: {}; reviews: {}) — {}\n",
                p.id,
                p.status,
                p.title,
                p.opportunity_id,
                p.revision,
                p.user_visible,
                pending,
                reviews,
                truncate_chars(&p.note, 200).replace('\n', " ")
            ));
        }
    }
    // v2（§3.7）：已否决清单——新建同类事项会被查重拒建，情况变了要显式声明
    if want("rejected") {
        out.push_str(
            "\n## Rejected (do not re-raise; if circumstances changed, pass explicit_not_duplicate_of)\n",
        );
        let mut lines: Vec<(i64, String)> = Vec::new();
        for o in state
            .opportunities
            .iter()
            .filter(|o| o.status == "rejected")
        {
            lines.push((
                o.updated_at,
                format!(
                    "- {} {} — {}\n",
                    o.id,
                    o.title,
                    truncate_chars(&o.reason, 120).replace('\n', " ")
                ),
            ));
        }
        for p in state.proposals.iter().filter(|p| p.status == "rejected") {
            lines.push((
                p.updated_at,
                format!(
                    "- {} {} — {}\n",
                    p.id,
                    p.title,
                    truncate_chars(&p.note, 120).replace('\n', " ")
                ),
            ));
        }
        if lines.is_empty() {
            out.push_str("(none)\n");
        } else {
            lines.sort_by_key(|(at, _)| Reverse(*at));
            for (_, l) in lines.iter().take(REJECTED_LIST_CAP) {
                out.push_str(l);
            }
        }
    }
    let decisions = list_decisions(&dir);
    if want("decisions") {
        out.push_str("\n## Decisions\n");
        if let Some(l) = &inc_line {
            out.push_str(l);
        }
        // v3 增量：新建的 pending 与该轮之后定夺的 resolved 算「变化」
        let pending: Vec<&Decision> = decisions
            .iter()
            .filter(|d| d.status == "pending" && changed(d.created_at))
            .collect();
        if pending.is_empty() {
            out.push_str(if incremental {
                "(no pending decisions changed)\n"
            } else {
                "(no pending decisions)\n"
            });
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
            .filter(|d| d.status == "resolved" && changed(d.resolved_at.unwrap_or(d.created_at)))
            .collect();
        out.push_str("\n### Resolved decisions (user's calls — binding)\n");
        if resolved.is_empty() {
            out.push_str(if incremental {
                "(none changed)\n"
            } else {
                "(none)\n"
            });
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
    // v3 巡检建议（§6）：status=new 的最近 SUGGEST_LIST_CAP 条（采纳/忽略后先掉）；用户点「采纳」
    // 时壳把 ask 作为 chat 消息发回常驻会话——协调者按线索/指令处理
    if want("suggestions") {
        out.push_str("\n## Suggestions (patrol cards, status=new, newest first)\n");
        let list: Vec<Suggestion> = read_json(&dir.join("suggestions.json"))?.unwrap_or_default();
        let mut fresh: Vec<&Suggestion> = list.iter().filter(|s| s.status == "new").collect();
        if fresh.is_empty() {
            out.push_str("(none)\n");
        }
        fresh.reverse();
        for s in fresh.iter().take(SUGGEST_LIST_CAP) {
            out.push_str(&format!(
                "- {} {} — {}\n",
                s.id,
                s.title,
                truncate_chars(&s.why, 160).replace('\n', " ")
            ));
        }
    }
    if want("rounds") {
        out.push_str("\n## Last rounds (shell log, newest first; id = since_round 候选)\n");
        let mut lines: Vec<String> = fs::read_to_string(dir.join("rounds.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| l.to_string())
            .filter(|l| !l.trim().is_empty())
            .collect();
        lines.reverse();
        for l in lines.iter().take(6) {
            let v: Value = serde_json::from_str(l).unwrap_or(Value::Null);
            let visible = match v.get("visibleOutcome") {
                Some(Value::Bool(b)) => format!(" visibleOutcome={b}"),
                _ => String::new(),
            };
            // v3：轮 id 进列表（since_round 要用；旧日志无 id 不显）
            let rid = match v["id"].as_str().filter(|s| !s.is_empty()) {
                Some(id) => format!("{id} "),
                None => String::new(),
            };
            out.push_str(&format!(
                "- [{}] {}trigger={} outcome={}{} :: {}\n",
                v["startedAt"],
                rid,
                v["trigger"],
                v["outcome"],
                visible,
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
        // v2.1：评审记录与用户补充单独成节（to_string_pretty 已含这两段，这里再列一遍便于
        // 负责人按时间顺序读；空则不出节标题）
        if !p.user_comments.is_empty() {
            s.push_str("\n\n## User comments (壳侧追加；consumedRound 为空=未消化)\n");
            for (i, c) in p.user_comments.iter().enumerate() {
                s.push_str(&format!(
                    "- [{}] {} consumed={}\n",
                    i,
                    c.text.replace('\n', " "),
                    c.consumed_round.as_deref().unwrap_or("-")
                ));
            }
        }
        if !p.reviews.is_empty() {
            s.push_str("\n\n## Reviews (反方评审记录，按时间顺序)\n");
            for (i, r) in p.reviews.iter().enumerate() {
                s.push_str(&format!(
                    "- [{}] {} verdict={} run={} round={} verified={}\n",
                    i,
                    r.at,
                    r.verdict,
                    r.run_id,
                    r.round_id,
                    r.verified
                        .map(|b| b.to_string())
                        .unwrap_or_else(|| "-".into())
                ));
                for (k, o) in r.objections.iter().enumerate() {
                    let reply = r.addressed.get(k).map(String::as_str).unwrap_or("");
                    s.push_str(&format!(
                        "    - 反方: {}\n      回应: {}\n",
                        o.replace('\n', " "),
                        reply.replace('\n', " ")
                    ));
                }
            }
        }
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
    // 壳写的当前轮：confirm 幂等与本轮预算都按它判；无 project.json（测试环境）则不校验
    let project = read_project_json(&dir);
    let round_id = current_round_id(project.as_ref());
    // v2 confirm 动作（§3.2）：同轮重复确认不计
    if str_arg(args, "action").as_deref() == Some("confirm") {
        return confirm_opportunity(&dir, &mut state, args, round_id.as_deref());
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
            fresh.origin_round = round_id.clone();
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
    // v2 准入（§2.1）：evidence ≥1 条且每条可核实——新建必检，更新传了也检
    if existing.is_none() || args.get("evidence").is_some() {
        if o.evidence.is_empty() {
            return Err(deny(
                CODE_ARGS,
                "evolution_opportunity：evidence 至少 1 条且可核实；合规形态任一：① 路径:行号（如 src/main.rs:120）② 会话 id（sess_ 开头 8 位 hex）③ http(s):// 链接 ④ user：<用户原话>",
            ));
        }
        let bad: Vec<String> = o
            .evidence
            .iter()
            .filter(|e| !evidence_ok(e))
            .cloned()
            .collect();
        if !bad.is_empty() {
            return Err(evidence_error(&bad));
        }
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
    if let Some(v) = str_arg(args, "budget_class") {
        if !BUDGET_CLASSES.contains(&v.as_str()) {
            return Err(deny(
                CODE_ARGS,
                format!(
                    "evolution_opportunity：未知 budget_class「{v}」（goal|problem|curiosity）"
                ),
            ));
        }
        o.budget_class = v;
    }
    // v2（§3.9）：与用户近 24h 活跃重叠——升提案须多观察一轮
    if let Some(Value::Bool(b)) = args.get("user_activity_overlap") {
        o.user_activity_overlap = *b;
    }
    // v2 两轮确认制（§2.1/§3.2）：status=proposed 须至少跨一轮复核
    if o.status == "proposed" && o.confirmed_rounds == 0 {
        return Err(deny(
            CODE_STATE,
            "机会尚未经第二轮确认（confirmed_rounds=0），下轮复核后再提",
        ));
    }
    if existing.is_none() {
        // v2 否决查重（§3.7）
        let explicit = str_list(args, "explicit_not_duplicate_of").unwrap_or_default();
        if let Some((rid, rtitle)) = rejected_duplicate_of(&state, &o.title, &o.problem, &explicit)
        {
            return Err(not_duplicate_error(rid, rtitle));
        }
        // v2 硬预算（§3.3）：本轮新建数按 origin_round 统计；tendency 由 project.json 读，
        // 用户覆盖的 budget.maxNewOpportunitiesPerRound 优先。无 project.json 时 round_id=None 跳过。
        if let Some(rid) = round_id.as_deref() {
            let tendency = project
                .as_ref()
                .and_then(|v| v.get("tendency"))
                .and_then(Value::as_u64)
                .map(|t| t as u32)
                .unwrap_or(3);
            let (table_max, _, curiosity) = budget_for(tendency);
            let max_new = project
                .as_ref()
                .and_then(|v| v.get("budget"))
                .and_then(|b| b.get("maxNewOpportunitiesPerRound"))
                .and_then(Value::as_u64)
                .map(|m| m as u32)
                .unwrap_or(table_max);
            let made_this_round = state
                .opportunities
                .iter()
                .filter(|x| x.origin_round.as_deref() == Some(rid))
                .count() as u32;
            if made_this_round >= max_new {
                return Err(deny(
                    CODE_STATE,
                    format!("本轮机会预算已用完（tendency={tendency}，上限 {max_new}），下轮再提"),
                ));
            }
            if o.budget_class == "curiosity" {
                let curiosity_made = state
                    .opportunities
                    .iter()
                    .filter(|x| {
                        x.origin_round.as_deref() == Some(rid) && x.budget_class == "curiosity"
                    })
                    .count() as u32;
                if curiosity_made >= curiosity {
                    return Err(deny(
                        CODE_STATE,
                        format!(
                            "本轮好奇心配额已用完（tendency={tendency}，配额 {curiosity}）；curiosity 类机会下轮再提"
                        ),
                    ));
                }
            }
        }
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

/// v2 confirm 动作（§3.2）：须给 id；`last_confirmed_round == 当前 roundId` 则幂等直接返回，
/// 否则 confirmed_rounds += 1。不改 status、不吃预算（复核是义务不是预算）。
/// 无 project.json（roundId=None）时只累加，不做同轮幂等判断。
/// v3：创建轮（origin_round）不能确认——两轮确认制要的是真的跨一轮；origin_round 为 None（旧数据/
/// 无 project.json）跳过
fn confirm_opportunity(
    dir: &Path,
    state: &mut State,
    args: &Value,
    round_id: Option<&str>,
) -> Result<ExecOutput, ToolBlock> {
    let id = str_arg(args, "id").ok_or_else(|| {
        deny(
            CODE_ARGS,
            "evolution_opportunity：confirm 须给 id（要复核确认的机会）",
        )
    })?;
    let o = state
        .opportunities
        .iter_mut()
        .find(|o| o.id == id)
        .ok_or_else(|| deny(CODE_STATE, format!("机会 {id} 不存在")))?;
    if matches!(round_id, Some(r) if o.last_confirmed_round.as_deref() == Some(r)) {
        return Ok(ok_output(format!(
            "机会 {id} 本轮已确认过（confirmed_rounds={}），不重复计",
            o.confirmed_rounds
        )));
    }
    if let (Some(cur), Some(origin)) = (round_id, o.origin_round.as_deref()) {
        if cur == origin {
            return Err(deny(
                CODE_STATE,
                format!(
                    "机会须跨一轮复核（本轮创建的不能本轮确认）：{id} 创建于 {origin}，下一轮再 confirm"
                ),
            ));
        }
    }
    o.confirmed_rounds += 1;
    o.last_confirmed_round = round_id.map(str::to_string);
    o.updated_at = now_ms();
    let n = o.confirmed_rounds;
    save_state(dir, state)?;
    Ok(ok_output(format!(
        "已确认机会 {id}（confirmed_rounds={n}{}）",
        if n >= 1 { "，可以升提案" } else { "" }
    )))
}

/// v3 巡检建议（§6）：追加一条 status=new 到 `suggestions.json`，带 at / roundId（当前轮，来自
/// project.json）；每轮 ≤SUGGEST_PER_ROUND_CAP（无 project.json 时不限）。三段字数超限 8002，
/// 上限 8030。id 按文件内最大序号 +1（壳裁剪旧条目不撞号）
pub(crate) fn suggest(
    workspace: Option<&Path>,
    evolution_dir: Option<&Path>,
    store: Option<&Arc<Mutex<Store>>>,
    args: &Value,
) -> Result<ExecOutput, ToolBlock> {
    let dir = project_dir(workspace, evolution_dir, store)?;
    let title = str_arg(args, "title").ok_or_else(|| {
        deny(
            CODE_ARGS,
            "evolution_suggest 缺 title（建议看什么，一句话）",
        )
    })?;
    let why = str_arg(args, "why")
        .ok_or_else(|| deny(CODE_ARGS, "evolution_suggest 缺 why（依据与预期价值）"))?;
    let ask = str_arg(args, "ask").unwrap_or_default();
    for (name, value, cap) in [
        ("title", &title, SUGGEST_TITLE_CAP),
        ("why", &why, SUGGEST_WHY_CAP),
        ("ask", &ask, SUGGEST_ASK_CAP),
    ] {
        if value.chars().count() > cap {
            return Err(deny(
                CODE_ARGS,
                format!("evolution_suggest：{name} 超过 {cap} 字符，请精简"),
            ));
        }
    }
    let path = dir.join("suggestions.json");
    let mut list: Vec<Suggestion> = read_json(&path)?.unwrap_or_default();
    let round_id = current_round_id(read_project_json(&dir).as_ref());
    if let Some(rid) = round_id.as_deref() {
        let made = list
            .iter()
            .filter(|s| s.round_id.as_deref() == Some(rid))
            .count();
        if made >= SUGGEST_PER_ROUND_CAP {
            return Err(deny(
                CODE_STATE,
                format!("本轮巡检建议已达上限（{SUGGEST_PER_ROUND_CAP} 条/轮），只留最重要的"),
            ));
        }
    }
    let next = list
        .iter()
        .filter_map(|s| s.id.strip_prefix("S-").and_then(|n| n.parse::<u32>().ok()))
        .max()
        .unwrap_or(0)
        + 1;
    let s = Suggestion {
        id: format!("S-{next:03}"),
        title,
        why,
        ask,
        at: now_ms(),
        round_id: round_id.clone(),
        status: "new".into(),
    };
    let id = s.id.clone();
    list.push(s);
    let made = round_id
        .clone()
        .map(|rid| {
            list.iter()
                .filter(|s| s.round_id.as_deref() == Some(rid.as_str()))
                .count()
        })
        .unwrap_or(list.len());
    let raw = serde_json::to_string_pretty(&list)
        .map_err(|e| deny(CODE_STATE, format!("巡检建议序列化失败: {e}")))?;
    write_atomic(&path, &raw)?;
    Ok(ok_output(format!(
        "已记录巡检建议 {id}（本轮 {made}{}）",
        if round_id.is_some() {
            format!("/{SUGGEST_PER_ROUND_CAP}")
        } else {
            String::new()
        }
    )))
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
    let project = read_project_json(&dir);
    let round_id = current_round_id(project.as_ref());
    // v2.1（§2.3）：评审动作单独走——不碰 status 参数，校验面不同
    if str_arg(args, "action").as_deref() == Some("review") {
        return review_proposal(&dir, &mut state, args, round_id.as_deref());
    }
    let status =
        str_arg(args, "status").ok_or_else(|| deny(CODE_ARGS, "evolution_proposal 缺 status"))?;
    if !PROPOSAL_STATUSES.contains(&status.as_str()) {
        return Err(deny(
            CODE_ARGS,
            format!("evolution_proposal：未知 status「{status}」"),
        ));
    }
    // v2.1（§3.5）：body 结构化四段；字符串形态（V1 自由 Markdown）拒。更新时可不传 body。
    let note_arg = str_arg(args, "note").unwrap_or_default();
    let body = match args.get("body") {
        None | Some(Value::Null) => None,
        Some(Value::Object(_)) => Some(parse_body(args.get("body"), &note_arg)?),
        Some(Value::String(_)) => {
            return Err(deny(
                CODE_ARGS,
                "evolution_proposal：body 须为对象 {scenario, current, approach, cost}（四段各非空且 ≤200 字，不写实现细节）",
            ))
        }
        Some(_) => {
            return Err(deny(
                CODE_ARGS,
                "evolution_proposal：body 须为对象 {scenario, current, approach, cost}",
            ))
        }
    };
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
            let opp = state
                .opportunities
                .iter()
                .find(|o| o.id == opp_id)
                .ok_or_else(|| deny(CODE_STATE, format!("机会 {opp_id} 不存在")))?;
            // v2 两轮确认制（§2.2）：新建须 confirmed_rounds ≥1；与用户近 24h 活跃重叠的机会
            // 须 ≥2（§3.9，多观察一轮——用户可能已经做完了）
            let need = if opp.user_activity_overlap { 2 } else { 1 };
            if opp.confirmed_rounds < need {
                return Err(deny(
                    CODE_STATE,
                    if need == 2 {
                        "与用户近期活动重叠的机会需再观察一轮（confirmed_rounds ≥2 才能建提案）"
                            .into()
                    } else {
                        format!(
                            "机会尚未经第二轮确认（confirmed_rounds={}），下轮复核后再提",
                            opp.confirmed_rounds
                        )
                    },
                ));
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
            "evolution_proposal：新建须给 body（四段式对象 {scenario, current, approach, cost}）",
        ));
    }
    if existing.is_none() {
        // v2 否决查重（§3.7）：title+note 对所有已否决机会/提案
        let explicit = str_list(args, "explicit_not_duplicate_of").unwrap_or_default();
        if let Some((rid, rtitle)) = rejected_duplicate_of(&state, &p.title, &note_arg, &explicit) {
            return Err(not_duplicate_error(rid, rtitle));
        }
    }
    // v2.1（§2.2/§3.6）：user_visible / direction_decision_id 可随更新传；决策 id 须指向存在的决策
    if let Some(Value::Bool(b)) = args.get("user_visible") {
        p.user_visible = *b;
    }
    if let Some(did) = str_arg(args, "direction_decision_id") {
        if !did.is_empty() && !list_decisions(&dir).iter().any(|d| d.id == did) {
            return Err(deny(CODE_STATE, format!("决策 {did} 不存在")));
        }
        p.direction_decision_id = if did.is_empty() { None } else { Some(did) };
    }
    // v2.1（§3.5）：标 consumed——消化是事实，即便随后的迁移校验拦下本次 status 变更也要落盘
    let consumed = consumed_comment_idx(args, &p.user_comments)?;
    for i in &consumed {
        p.user_comments[*i].consumed_round = Some(round_id.clone().unwrap_or_else(|| "-".into()));
    }
    if let Some(n) = str_arg(args, "note") {
        p.note = n;
    }
    // 四段落进结构（正文文件见下）
    if let Some(b) = &body {
        p.scenario = b.scenario.clone();
        p.current = b.current.clone();
        p.approach = b.approach.clone();
        p.cost = b.cost.clone();
        p.research_ref = b.research_ref.clone();
    }
    p.updated_at = now;
    let id = p.id.clone();
    // 迁移校验先于任何落盘：被拦下时磁盘与 state 都不动（否则 proposal.md 升了 rev 而 state 没记）。
    // 「修订后」的 revision 预判：正文文件内容将变化才 +1
    let pdir = dir.join("proposals").join(&id);
    let new_body = body.as_ref().map(|b| b.render(&p.note));
    let body_changes = new_body
        .as_ref()
        .is_some_and(|nb| *nb != read_doc(&pdir.join("proposal.md")));
    if body_changes && existing.is_some() {
        p.revision += 1;
    }
    // 拒绝理由须随本次调用给出（§3.5「方向不对」按钮的前端弹框即此形态），不拿旧 note 充数
    if let Err(e) = check_proposal_transition(&dir, &p, &status, &note_arg) {
        // 迁移被拦：只把「消化补充 / 关联方向决策 / 可见性」这几项事实落盘
        // （不改 status / revision / 正文），再把迁移错误抛给模型——否则模型修一处又被另一处拦时，
        // 前面已过的那处会被重复拦
        if let Some(i) = existing {
            let before = &state.proposals[i];
            let touched = !consumed.is_empty()
                || before.direction_decision_id != p.direction_decision_id
                || before.user_visible != p.user_visible;
            if touched {
                let mut kept = before.clone();
                kept.user_comments = p.user_comments.clone();
                kept.direction_decision_id = p.direction_decision_id.clone();
                kept.user_visible = p.user_visible;
                kept.updated_at = now;
                state.proposals[i] = kept;
                save_state(&dir, &mut state)?;
            }
        }
        return Err(e);
    }
    p.status = status.clone();
    let saved_rev = p.revision;
    if let Some(nb) = new_body.filter(|_| body_changes) {
        write_atomic(&pdir.join("proposal.md"), &nb)?;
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
            &format!("{header}{nb}"),
        )?;
    }
    let consumed_msg = if consumed.is_empty() {
        String::new()
    } else {
        format!("，已消化补充 {consumed:?}")
    };
    match existing {
        Some(i) => state.proposals[i] = p,
        None => state.proposals.push(p),
    }
    save_state(&dir, &mut state)?;
    Ok(ok_output(format!(
        "已保存提案 {id} [{status}] rev {saved_rev}{consumed_msg}"
    )))
}

/// v2.1（§2.3）`action=review`：把反方评审子 agent 的回报写成一条 Review 记录。
/// verdict=reject → 提案自动置 rejected，note 前缀「反方评审否决：」+ 第一条 objection；
/// approve 不改 status（负责人仍须显式 final，触发 check_proposal_transition 的 final 校验）。
/// `verified` 留 None，由壳在 settle 时对账 run_id 后写。
fn review_proposal(
    dir: &Path,
    state: &mut State,
    args: &Value,
    round_id: Option<&str>,
) -> Result<ExecOutput, ToolBlock> {
    let id = str_arg(args, "id").ok_or_else(|| {
        deny(
            CODE_ARGS,
            "evolution_proposal：review 须给 id（被评审的提案）",
        )
    })?;
    let run_id = str_arg(args, "run_id")
        .filter(|r| !r.trim().is_empty())
        .ok_or_else(|| {
            deny(
                CODE_ARGS,
                "evolution_proposal：review 须给 run_id（评审子 agent 的 run id）",
            )
        })?;
    let verdict = str_arg(args, "verdict").ok_or_else(|| {
        deny(
            CODE_ARGS,
            "evolution_proposal：review 须给 verdict（approve|revise|reject）",
        )
    })?;
    if !REVIEW_VERDICTS.contains(&verdict.as_str()) {
        return Err(deny(
            CODE_ARGS,
            format!("evolution_proposal：未知 verdict「{verdict}」（approve|revise|reject）"),
        ));
    }
    // str_list 会过滤空串与空白项——objections/addressed 的等长判定必须按原始数组算，
    // 否则「一条空回应」被静默吞掉变成等长假绿
    let raw_list = |key: &str| -> Vec<String> {
        args.get(key)
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|v| v.as_str().unwrap_or("").trim().to_string())
                    .collect()
            })
            .unwrap_or_default()
    };
    let objections = raw_list("objections");
    let addressed = raw_list("addressed");
    if objections.len() > REVIEW_OBJECTIONS_CAP {
        return Err(deny(
            CODE_ARGS,
            format!(
                "evolution_proposal：objections 至多 {REVIEW_OBJECTIONS_CAP} 条（收到 {} 条）",
                objections.len()
            ),
        ));
    }
    if let Some(long) = objections
        .iter()
        .find(|o| o.chars().count() > PROPOSAL_SECTION_CAP)
    {
        return Err(deny(
            CODE_ARGS,
            format!(
                "evolution_proposal：objections 每条 ≤{PROPOSAL_SECTION_CAP} 字（「{}」超长）",
                truncate_chars(long, 40)
            ),
        ));
    }
    if addressed.len() != objections.len() {
        return Err(deny(
            CODE_ARGS,
            format!(
                "evolution_proposal：addressed 须与 objections 等长（objections {} 条，addressed {} 条）——逐条回应反方要点",
                objections.len(),
                addressed.len()
            ),
        ));
    }
    if objections.is_empty() && verdict != "approve" {
        return Err(deny(
            CODE_ARGS,
            format!("evolution_proposal：verdict={verdict} 须列出至少 1 条 objection（说明理由）"),
        ));
    }
    if let Some(empty) = addressed.iter().position(|a| a.is_empty()) {
        return Err(deny(
            CODE_ARGS,
            format!("evolution_proposal：addressed 第 {empty} 条为空——每条 objection 都要有回应"),
        ));
    }
    let p = state
        .proposals
        .iter_mut()
        .find(|p| p.id == id)
        .ok_or_else(|| deny(CODE_STATE, format!("提案 {id} 不存在")))?;
    let now = now_ms();
    let auto_reject = verdict == "reject";
    p.reviews.push(Review {
        at: now,
        run_id,
        round_id: round_id.unwrap_or("").to_string(),
        verdict: verdict.clone(),
        objections: objections.clone(),
        addressed,
        verified: None,
        revision_at: p.revision,
    });
    let review_no = p.reviews.len();
    let mut note_msg = String::new();
    if auto_reject {
        p.status = "rejected".into();
        let first = objections.first().cloned().unwrap_or_default();
        p.note = format!("反方评审否决：{first}");
        note_msg = "；已自动置 rejected".into();
    }
    p.updated_at = now;
    save_state(dir, state)?;
    Ok(ok_output(format!(
        "已记录评审 #{review_no}（{id} verdict={verdict}，objections {}）{note_msg}；verified 待壳侧对账",
        objections.len()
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
    // v2（§2.4）：severity / kind 枚举校验，缺省 normal / other
    let severity = str_arg(args, "severity").unwrap_or_else(|| "normal".into());
    if !DECISION_SEVERITIES.contains(&severity.as_str()) {
        return Err(deny(
            CODE_ARGS,
            format!("evolution_request_decision：未知 severity「{severity}」（normal|high）"),
        ));
    }
    let kind = str_arg(args, "kind").unwrap_or_else(|| "other".into());
    if !DECISION_KINDS.contains(&kind.as_str()) {
        return Err(deny(
            CODE_ARGS,
            format!("evolution_request_decision：未知 kind「{kind}」（direction|scope|cost|risk|other）"),
        ));
    }
    // v2（§3.8）：severity=high 不受 pending 上限约束
    let pending = list_decisions(&dir)
        .iter()
        .filter(|d| d.status == "pending")
        .count();
    if severity != "high" && pending >= PENDING_DECISION_CAP {
        return Err(deny(
            CODE_STATE,
            format!("待决策已满 {pending} 条，请先处理或合并；若情况紧急可标 severity=high"),
        ));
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
        severity,
        kind,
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

/// v3 §5 实施轮收尾：写 `proposals/<P>/implement.json`（append 历史，带 at/roundId），
/// implemented/partial 把提案置 implemented（failed/aborted 不改）。校验失败 8002；
/// 提案不存在或非 final/implemented → 8030（只有定稿提案可实施——壳侧 wake 前已查，
/// 这里是工具层兜底）
pub(crate) fn finish_implement(
    workspace: Option<&Path>,
    evolution_dir: Option<&Path>,
    store: Option<&Arc<Mutex<Store>>>,
    args: &Value,
) -> Result<ExecOutput, ToolBlock> {
    let dir = project_dir(workspace, evolution_dir, store)?;
    let pid = str_arg(args, "proposal_id")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            deny(
                CODE_ARGS,
                "evolution_finish_implement 缺 proposal_id（P-xxx）",
            )
        })?;
    let outcome = str_arg(args, "outcome")
        .ok_or_else(|| deny(CODE_ARGS, "evolution_finish_implement 缺 outcome"))?;
    if !IMPLEMENT_OUTCOMES.contains(&outcome.as_str()) {
        return Err(deny(
            CODE_ARGS,
            format!(
                "evolution_finish_implement：未知 outcome「{outcome}」（implemented|partial|failed|aborted）"
            ),
        ));
    }
    let summary = str_arg(args, "summary").unwrap_or_default();
    if summary.trim().is_empty() {
        return Err(deny(
            CODE_ARGS,
            "evolution_finish_implement 缺 summary（做了什么 / 还剩什么）",
        ));
    }
    if summary.chars().count() > IMPLEMENT_TEXT_CAP {
        return Err(deny(
            CODE_ARGS,
            format!("evolution_finish_implement：summary 超过 {IMPLEMENT_TEXT_CAP} 字符"),
        ));
    }
    let gate_tail = str_arg(args, "gate_tail").unwrap_or_default();
    if gate_tail.chars().count() > IMPLEMENT_TEXT_CAP {
        return Err(deny(
            CODE_ARGS,
            format!("evolution_finish_implement：gate_tail 超过 {IMPLEMENT_TEXT_CAP} 字符"),
        ));
    }
    // 做了东西就得说清在哪条分支上；aborted/failed 可以没有
    let branch = str_arg(args, "branch")
        .unwrap_or_default()
        .trim()
        .to_string();
    if branch.is_empty() && matches!(outcome.as_str(), "implemented" | "partial") {
        return Err(deny(
            CODE_ARGS,
            "evolution_finish_implement：implemented/partial 须给 branch（隔离分支名）",
        ));
    }
    let tests_run = args.get("tests_run").and_then(Value::as_u64).unwrap_or(0) as u32;
    let tests_passed = args
        .get("tests_passed")
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    if tests_passed > tests_run {
        return Err(deny(
            CODE_ARGS,
            format!("evolution_finish_implement：tests_passed（{tests_passed}）不得大于 tests_run（{tests_run}）"),
        ));
    }
    let mut state = load_state(&dir)?;
    let idx = state
        .proposals
        .iter()
        .position(|p| p.id == pid)
        .ok_or_else(|| deny(CODE_STATE, format!("提案 {pid} 不存在")))?;
    let status = state.proposals[idx].status.clone();
    if !matches!(status.as_str(), "final" | "implemented") {
        return Err(deny(
            CODE_STATE,
            format!("提案 {pid} 状态为 {status}，只有定稿（final）的提案可实施"),
        ));
    }
    let project = read_project_json(&dir);
    let now = now_ms();
    let rec = ImplementRecord {
        at: now,
        round_id: current_round_id(project.as_ref()).unwrap_or_default(),
        outcome: outcome.clone(),
        summary,
        branch: branch.clone(),
        commits: str_list(args, "commits")
            .unwrap_or_default()
            .into_iter()
            .take(IMPLEMENT_COMMITS_CAP)
            .collect(),
        impl_dir: str_arg(args, "impl_dir")
            .unwrap_or_default()
            .trim()
            .to_string(),
        tests_run,
        tests_passed,
        gate_tail,
    };
    // 证据先落盘再改 state：implement.json 写失败时提案状态不动
    let pdir = dir.join("proposals").join(&pid);
    fs::create_dir_all(&pdir).map_err(|e| {
        deny(
            CODE_STATE,
            format!("提案目录创建失败 {}: {e}", pdir.display()),
        )
    })?;
    let path = pdir.join("implement.json");
    let mut history: Vec<ImplementRecord> = read_json(&path)?.unwrap_or_default();
    let nth = history.len() + 1;
    history.push(rec);
    let body = serde_json::to_string_pretty(&history)
        .map_err(|e| deny(CODE_STATE, format!("实施记录序列化失败：{e}")))?;
    write_atomic(&path, &body)?;
    if matches!(outcome.as_str(), "implemented" | "partial") {
        state.proposals[idx].status = "implemented".into();
    }
    state.proposals[idx].updated_at = now;
    save_state(&dir, &mut state)?;
    Ok(ok_output(format!(
        "实施记录 #{nth} 已落盘（{pid} · {outcome} · 分支 {branch}）；提案状态 {}。本回合可以结束（不要再做其它工作）",
        state.proposals[idx].status
    )))
}

/// v3 `evolution_suggest` 执行体直测：注册（builtin/mod.rs）与派发（pipeline.rs）接线归主线，
/// 而 ExecOutput / ToolBlock 是 crate 私有类型——集成测试经执行器调不到，只能在本 crate 内验
#[cfg(test)]
mod suggest_tests {
    use super::*;

    /// (项目目录, 进化根, 该项目的进化状态目录)——无 store，目录键走 fallback_key
    fn setup() -> (tempfile::TempDir, tempfile::TempDir, PathBuf) {
        let proj = tempfile::tempdir().expect("proj");
        let evo = tempfile::tempdir().expect("evo");
        let dir = project_dir(Some(proj.path()), Some(evo.path()), None).expect("dir");
        fs::create_dir_all(&dir).expect("mkdir");
        (proj, evo, dir)
    }

    fn set_round(dir: &Path, round: &str) {
        fs::write(
            dir.join("project.json"),
            json!({ "activeRoundId": round, "tendency": 3 }).to_string(),
        )
        .expect("project.json");
    }

    fn call(proj: &Path, evo: &Path, args: Value) -> Result<ExecOutput, ToolBlock> {
        suggest(Some(proj), Some(evo), None, &args)
    }

    fn sugg(title: &str) -> Value {
        json!({ "title": title, "why": "用户每天手动导出两次同样的表", "ask": format!("先做 {title}") })
    }

    fn list(dir: &Path) -> Vec<Suggestion> {
        read_json(&dir.join("suggestions.json"))
            .expect("read")
            .unwrap_or_default()
    }

    #[test]
    fn suggest_appends_with_round_id_and_caps_per_round() {
        let (proj, evo, dir) = setup();
        // 无 project.json（roundId=None）：不限，roundId 落 null
        let out = call(proj.path(), evo.path(), sugg("导出模板")).expect("ok");
        assert!(
            out.summary.starts_with("已记录巡检建议 S-001"),
            "{}",
            out.summary
        );
        let l = list(&dir);
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].status, "new");
        assert!(l[0].round_id.is_none());
        assert!(l[0].at > 0);
        assert_eq!(l[0].ask, "先做 导出模板");
        // r1：5 条凑满上限，第 6 条 8030 且不落盘
        set_round(&dir, "r1");
        for i in 0..5 {
            let out = call(proj.path(), evo.path(), sugg(&format!("r1-{i}"))).expect("ok");
            let expect = format!("本轮 {}/5", i + 1);
            assert!(out.summary.contains(&expect), "{}", out.summary);
        }
        let err = call(proj.path(), evo.path(), sugg("over")).unwrap_err();
        assert_eq!(err.code, CODE_STATE);
        assert!(
            err.message.contains("本轮巡检建议已达上限"),
            "{}",
            err.message
        );
        assert_eq!(list(&dir).len(), 6, "超限不落盘");
        // 新轮重新计；id 接最大序号不回退
        set_round(&dir, "r2");
        let out = call(proj.path(), evo.path(), sugg("r2")).expect("ok");
        assert!(out.summary.contains("S-007"), "{}", out.summary);
        assert!(out.summary.contains("本轮 1/5"), "{}", out.summary);
        let l = list(&dir);
        let r1 = l
            .iter()
            .filter(|s| s.round_id.as_deref() == Some("r1"))
            .count();
        assert_eq!(r1, 5);
        assert_eq!(l.last().unwrap().round_id.as_deref(), Some("r2"));
        // 壳裁剪旧条目后序号仍递增（不撞号）
        let trimmed = serde_json::to_string_pretty(&l[6..]).unwrap();
        fs::write(dir.join("suggestions.json"), trimmed).unwrap();
        let out = call(proj.path(), evo.path(), sugg("after-trim")).expect("ok");
        assert!(out.summary.contains("S-008"), "{}", out.summary);
        assert_eq!(list(&dir)[0].id, "S-007");
    }

    #[test]
    fn suggest_validates_args_and_declares_readonly() {
        let (proj, evo, _dir) = setup();
        let e = |v: Value| call(proj.path(), evo.path(), v).unwrap_err();
        assert_eq!(e(json!({ "why": "w" })).code, CODE_ARGS, "缺 title");
        assert_eq!(e(json!({ "title": "t" })).code, CODE_ARGS, "缺 why");
        assert_eq!(
            e(json!({ "title": "   ", "why": "w" })).code,
            CODE_ARGS,
            "空白 title"
        );
        assert_eq!(
            e(json!({ "title": "x".repeat(81), "why": "w" })).code,
            CODE_ARGS
        );
        assert_eq!(
            e(json!({ "title": "t", "why": "x".repeat(401) })).code,
            CODE_ARGS
        );
        assert_eq!(
            e(json!({ "title": "t", "why": "w", "ask": "a".repeat(2001) })).code,
            CODE_ARGS
        );
        // def 口径：ReadOnly 类别——gate.rs 静态表须同名登记，否则落任意命令档弹卡
        let d = suggest_def();
        assert_eq!(d.name, "evolution_suggest");
        assert!(matches!(
            d.category,
            bbrt_sec::gate::ActionCategory::ReadOnly
        ));
        assert!(!d.read_only);
    }
}
