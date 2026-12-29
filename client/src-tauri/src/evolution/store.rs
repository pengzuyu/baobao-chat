//! 项目进化（D57）存储：project.json（壳拥有，配置 + 运行态）与 rounds.jsonl。
//!
//! 目录：`{userDir}/evolution/projects/<ws-id>/{project.json, rounds.jsonl}`；其余
//! （state.json / decisions/ / Markdown 文档）由 RT 拥有，壳只读或经命令定点写回。
//! 未登录（user_dir=None）时内存清单为空、不落盘；project.json 读时容错——
//! 契约 §2 全部字段带 `#[serde(default)]`，坏文件/缺字段按空处理。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::now_ms;
use crate::schedule::write_atomic;

/// 每项目保留的轮次记录上限（整体重写）
pub const ROUNDS_KEEP_PER_PROJECT: usize = 200;

// ── project.json（壳拥有，camelCase） ───────────────────────────────────────

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Scope {
    pub external_research: bool,
    pub session_history: bool,
}

impl Scope {
    pub fn standard() -> Self {
        Self {
            external_research: false,
            session_history: true,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Budget {
    pub max_minutes_per_round: u32,
    pub max_pending_decisions: u32,
    /// v2：每轮新建机会上限；None=按 tendency 推导（budget_for），Some=用户覆盖
    pub max_new_opportunities_per_round: Option<u32>,
    /// v3：实施轮预算（默认 120 分钟）
    pub max_minutes_per_implement: u32,
}

impl Budget {
    pub fn standard() -> Self {
        Self {
            max_minutes_per_round: 60,
            max_pending_decisions: 6,
            max_new_opportunities_per_round: None,
            max_minutes_per_implement: 120,
        }
    }
}

/// 进化倾向 → 每轮硬预算（D57 v2 §3.3）：(新机会/轮, 子 agent/轮, 好奇心配额)
/// RT 侧 `builtin/evolution.rs::budget_for` 同口径——改动须同步
pub fn budget_for(tendency: u32) -> (u32, u32, u32) {
    match tendency {
        1 => (0, 2, 0),
        2 => (1, 3, 0),
        4 => (3, 6, 2),
        5 => (4, 8, 3),
        _ => (2, 4, 1),
    }
}

/// v4 §2.1：执行模型池——四档各存模型引用 `p:<供应商>:<模型>`，空串=跟随会话模型
#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelPool {
    /// 项目助手本人 / 架构·复杂缺陷分析等深推理
    pub strong: String,
    /// 常规代码调查 / 方案汇总
    pub balanced: String,
    /// 目标明确的编码 / 测试 / 文档整理 / 进展摘要
    pub fast: String,
    /// 独立评审（与实施者不同的模型）
    pub review: String,
}

impl ModelPool {
    /// 四档全空 = 未配置（注入文本走「未配置」那一行）
    pub fn is_unset(&self) -> bool {
        [&self.strong, &self.balanced, &self.fast, &self.review]
            .iter()
            .all(|s| s.trim().is_empty())
    }
}

/// 全局调度参数（D57 v2 §3.1）：同时 running 的项目上限 + 到期排队；
/// v5 增 `maxWorkers`（同时执行的后台任务数，契约 §7 规则 5）
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SchedulerConfig {
    pub max_concurrent_running: u32,
    /// 到期但因并发上限等待的项目（FIFO）
    pub queue: Vec<String>,
    /// v5：同时运行的 worker 任务上限（默认 3，壳侧再夹到 1..=6）
    pub max_workers: u32,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            max_concurrent_running: DEFAULT_MAX_CONCURRENT,
            queue: vec![],
            max_workers: DEFAULT_MAX_WORKERS,
        }
    }
}

impl SchedulerConfig {
    pub fn load(root: &Path) -> Self {
        fs::read_to_string(root.join("evolution").join("scheduler.json"))
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }
    pub fn save(&self, root: &Path) -> Result<(), String> {
        let dir = root.join("evolution");
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        write_atomic(
            &dir.join("scheduler.json"),
            &serde_json::to_string_pretty(self).unwrap_or_default(),
        )
    }
}

pub const DEFAULT_MAX_CONCURRENT: u32 = 2;

/// 到期叫醒的冷却记录（壳写 project.json；不回写 RT 拥有的 issues.json）
#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct DueNotice {
    pub at: i64,
    pub ids: Vec<String>,
}
/// 巡检间隔：默认一天两次；下限 2 小时（再密就是「每分钟巡检」的老毛病）
pub const PATROL_DEFAULT_MINUTES: u32 = 720;
pub const PATROL_MIN_MINUTES: u32 = 120;
pub const PATROL_MAX_MINUTES: u32 = 1440;
/// v5：worker 并发缺省值（契约 §7 规则 5）
pub const DEFAULT_MAX_WORKERS: u32 = 3;

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct NextWakeup {
    /// after|at|on_decision
    pub mode: String,
    /// after/at 落成的绝对 epoch ms；on_decision 为 null
    pub at: Option<i64>,
    /// 原始意图（展示用）
    pub after_seconds: Option<i64>,
    pub reason: String,
    pub focus: String,
    pub decision_ids: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct LastRound {
    pub at: i64,
    pub outcome: String,
    pub summary: String,
    pub session_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Attention {
    pub pending_decisions: u32,
    pub final_proposals: u32,
}

/// project.json 本体（契约 §2）。`tendency`/`status` 等以 String/u32 裸存，默认值
/// 由 [`EvolutionProject::new`] 给出（serde default 只保证读时容错）
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct EvolutionProject {
    pub version: u32,
    pub workspace_id: String,
    pub workspace_path: String,
    pub name: String,
    pub vision: String,
    /// 1 稳定维护 … 5 大胆创新
    pub tendency: u32,
    /// ask|auto-edit|full-auto
    pub mode: String,
    /// null=默认；"p:<provider>:<model>"
    pub model: Option<String>,
    /// v4 §2.1：四档执行模型池（空串=跟随会话模型）
    pub model_pool: ModelPool,
    pub scope: Scope,
    pub budget: Budget,
    /// disabled|initializing|running|sleeping|waiting_event|paused|error
    pub status: String,
    pub enabled: bool,
    pub enabled_at: Option<i64>,
    pub initialized_at: Option<i64>,
    pub next_wakeup: Option<NextWakeup>,
    pub last_round: Option<LastRound>,
    pub no_action_streak: u32,
    /// v2：连续「无可见成果」轮次（退避用这个，不用 no_action_streak）
    pub no_visible_outcome_streak: u32,
    /// v2：连续被 cheap_precheck 跳过次数（连续 3 次后 after 翻倍）
    pub precheck_skip_streak: u32,
    pub active_round_id: Option<String>,
    pub active_session_id: Option<String>,
    /// v3 A1：常驻会话 id——跨轮复用（上下文累积、压缩照常），只在关闭/暂停/换用户/出错时销毁
    /// 2026-12-28：它是**用户对话**（chat 轮 + 事项动态可见轮）的会话，「与助手对话」读它
    pub resident_session_id: Option<String>,
    /// 2026-12-28：负责人后台轮（回报/巡检/到期/定夺/接续…）独立会话——不再和用户对话共用
    /// 一个会话/一个轮次槽，用户消息不被后台轮挡住
    pub bg_session_id: Option<String>,
    /// v5：该常驻会话是 ProjectLead 场景（工具面有 project_*）。v4 遗留的 evolution
    /// 会话没有它，复用会导致助手「看不见事项」——未标记即丢弃重开
    pub lead_session: bool,
    /// v3 D：巡检间隔（分钟，默认 720）与上次巡检时间
    pub patrol_every_minutes: u32,
    pub last_patrol_at: Option<i64>,
    /// D57 v6 §3.3：到期叫醒的冷却记录（同一批卡 30 分钟内只叫一次）
    pub due_notice: Option<DueNotice>,
    /// D57 v6 §4.3：出错自愈——连续失败次数与下次重试时刻、最后一次错因
    pub error_streak: u32,
    pub next_retry_at: Option<i64>,
    pub last_error: String,
    /// D57 v6 §4.2：重启时留下的轮 id——醒来（或下个 tick）接着做一次
    pub catchup_pending: Option<String>,
    /// D57 v6 §4.2：本轮开始时的睡眠计数（收口时变大 = 本轮被合盖截断）
    pub round_sleeps: u32,
    /// 本轮开始时的清醒时刻（轮预算看门狗用：睡眠不计入）
    pub round_started_awake: i64,
    /// v3 A2：轻回合（后台回报/巡检）开始前的 nextWakeup——settle 时恢复，不被轻回合覆盖
    pub next_wakeup_before_light: Option<NextWakeup>,
    pub attention: Attention,
    pub created_at: i64,
    pub updated_at: i64,
}

impl EvolutionProject {
    pub fn new(workspace_id: &str, workspace_path: &str, name: &str, now: i64) -> Self {
        Self {
            version: 1,
            workspace_id: workspace_id.into(),
            workspace_path: workspace_path.into(),
            name: name.into(),
            tendency: 3,
            mode: "auto-edit".into(),
            scope: Scope::standard(),
            budget: Budget::standard(),
            patrol_every_minutes: PATROL_DEFAULT_MINUTES,
            created_at: now,
            updated_at: now,
            ..Default::default()
        }
    }

    pub fn project_dir(root: &Path, workspace_id: &str) -> PathBuf {
        root.join("evolution").join("projects").join(workspace_id)
    }
}

// ── rounds.jsonl（壳写：每轮一行） ──────────────────────────────────────────

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct RoundAgent {
    pub run_id: String,
    pub role: String,
    pub kind: String,
    pub summary: String,
    pub ok: bool,
    pub duration_ms: u64,
}

/// scheduled|manual|decision|goal|chat|init
#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct RoundRecord {
    pub id: String,
    pub project_id: String,
    pub trigger: String,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    /// null|no_action|discovered|researched|progressed|need_decision|proposed|rejected|waiting_decision|blocked|failed
    pub outcome: Option<String>,
    pub summary: String,
    pub reason: String,
    pub session_id: String,
    pub finished: bool,
    pub next_wakeup: Option<NextWakeup>,
    pub agents: Vec<RoundAgent>,
    /// v2：本轮是否有用户可见成果（壳在 settle 时算，不信任模型的 outcome）——退避判据
    pub visible_outcome: bool,
    /// v2：本轮新建机会数（从 state.json 对账 origin_round 得出；预算用）
    pub new_opportunities: u32,
    /// v2：因全局并发上限排队等待的时长（ms；0=未排队）
    pub queued_ms: i64,
    /// v2：本轮模型用量（stream.done usage 累加；子 agent 不计）
    pub tokens_in: u64,
    pub tokens_out: u64,
    /// D57 v6 §4.2：本轮被睡眠截断（合盖）——不算失败、不退避，醒后合并补跑
    pub sleep_cut: bool,
}

// ── state.json（RT 拥有，壳只读；部分反序列化） ─────────────────────────────

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Counters {
    pub opportunity: u32,
    pub proposal: u32,
    pub decision: u32,
}

/// proposals[] 只取壳需要的字段（其余忽略）
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct StateProposal {
    pub id: String,
    pub status: String,
    pub opportunity_id: String,
    pub title: String,
    /// v2：settle 算可见成果用（本轮内新建 / 进 final）
    pub created_at: i64,
    pub updated_at: i64,
    /// v4：事项卡一句话现状（四段式第一段）
    #[serde(default)]
    pub scenario: String,
    /// v4：被否决/暂缓时的说明（壳写「用户否决：…」）
    #[serde(default)]
    pub note: String,
    /// v4：一句话补充条数（事项卡 counts.comments）
    #[serde(default)]
    pub user_comments: Vec<Value>,
}

/// opportunities[] 全字段（与 RT `Opportunity` 同形）
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct StateOpportunity {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub source: String,
    pub status: String,
    pub goal: String,
    pub problem: String,
    pub evidence: Vec<String>,
    pub expected_value: String,
    pub alternatives: Vec<String>,
    pub risks: Vec<String>,
    pub unknowns: Vec<String>,
    pub reason: String,
    pub created_at: i64,
    pub updated_at: i64,
    /// v2：创建所在轮 id（RT 写；settle 统计本轮新建机会数）
    pub origin_round: Option<String>,
    /// v2：两轮确认计数（列表漏斗用）
    pub confirmed_rounds: u32,
}

/// RT `finish_round` 落的 roundEnd（at/outcome/summary/reason/nextWakeup）
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct RoundEnd {
    pub at: i64,
    pub outcome: String,
    pub summary: String,
    pub reason: String,
    pub next_wakeup: NextWakeup,
}

/// state.json 只反序列化壳要用的部分
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct State {
    pub version: u32,
    pub updated_at: i64,
    pub counters: Counters,
    pub opportunities: Vec<StateOpportunity>,
    pub proposals: Vec<StateProposal>,
    pub round_end: Option<RoundEnd>,
}

// ── decisions/D-001.json（与 RT `Decision` 同形；壳定夺后写回） ──────────────

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct DecisionOption {
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub tradeoff: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct DecisionResolution {
    pub option_index: Option<usize>,
    pub text: String,
    pub note: String,
    pub at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Decision {
    pub id: String,
    pub title: String,
    pub why_user: String,
    pub options: Vec<DecisionOption>,
    pub recommendation: Option<usize>,
    pub note: String,
    pub opportunity_id: String,
    pub proposal_id: String,
    /// D57 v7：这条决策属于哪个事项（负责人用 project_decision_request 建的卡才有）
    #[serde(default)]
    pub issue_id: String,
    /// 2026-12-29 授权门：用户点选选项后放行的范围（implement / push / external）——
    /// 定夺时并进事项卡 grants，事项会话的工具层据此放行
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grants: Vec<String>,
    /// pending|resolved|deferred|obsolete
    pub status: String,
    pub resolution: Option<DecisionResolution>,
    pub created_at: i64,
    pub resolved_at: Option<i64>,
}

// ── Store ───────────────────────────────────────────────────────────────────

/// 进化项目存储：内存清单按 ws-id 索引；未登录 None 时为空。project.json 原子写；
/// rounds.jsonl 按项目内存 Vec 维护（启动读入、每项目保 200 条、upsert 按 id、整体重写）
pub struct Store {
    /// 当前用户的 evolution 目录（`{userDir}/evolution`）；未登录 None
    user_dir: RwLock<Option<PathBuf>>,
    projects: Mutex<HashMap<String, EvolutionProject>>,
    /// ws-id → rounds（按 startedAt 升序；活动 round 以 finished=false 行存在）
    rounds: Mutex<HashMap<String, Vec<RoundRecord>>>,
    wake: Mutex<Option<std::sync::mpsc::Sender<()>>>,
}

impl Store {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            user_dir: RwLock::new(None),
            projects: Mutex::new(HashMap::new()),
            rounds: Mutex::new(HashMap::new()),
            wake: Mutex::new(None),
        })
    }

    /// 当前用户根目录（未登录 None）
    pub fn user_dir(&self) -> Option<PathBuf> {
        self.user_dir.read().unwrap().clone()
    }

    /// 用户切换重绑：换目录并从磁盘重载清单与轮次
    pub fn rebind(&self, user_dir: Option<PathBuf>) {
        let (projects, rounds) = Self::load_from(user_dir.as_deref());
        {
            let mut dir = self.user_dir.write().unwrap();
            *self.projects.lock().unwrap() = projects;
            *self.rounds.lock().unwrap() = rounds;
            *dir = user_dir;
        }
        self.notify();
    }

    fn projects_root(user_dir: Option<&Path>) -> Option<PathBuf> {
        user_dir.map(|d| d.join("evolution").join("projects"))
    }

    /// 读目录下全部 project.json（缺失/坏文件跳过）
    pub(crate) fn load_from(
        user_dir: Option<&Path>,
    ) -> (
        HashMap<String, EvolutionProject>,
        HashMap<String, Vec<RoundRecord>>,
    ) {
        let mut projects = HashMap::new();
        let mut rounds = HashMap::new();
        let Some(root) = Self::projects_root(user_dir) else {
            return (projects, rounds);
        };
        let Ok(entries) = fs::read_dir(&root) else {
            return (projects, rounds);
        };
        for entry in entries.flatten() {
            if !entry.path().is_dir() {
                continue;
            }
            let dir = entry.path();
            if let Ok(raw) = fs::read_to_string(dir.join("project.json")) {
                if let Ok(mut p) = serde_json::from_str::<EvolutionProject>(&raw) {
                    if !p.workspace_id.is_empty() {
                        // 2026-12-23 止血：盘上存量 `patrolEveryMinutes < 120`（含 0——
                        // 曾被 tick 的 `.max(1)` 当成「每分钟巡检」）在加载时愈合为默认值，
                        // 否则一恢复项目就每分钟烧一轮模型
                        if p.patrol_every_minutes < PATROL_MIN_MINUTES {
                            crate::hlog!(
                                "[bbc-evolution] 项目 {} 巡检间隔 {} 分钟越界（<{}），已愈合为 {}",
                                p.workspace_id,
                                p.patrol_every_minutes,
                                PATROL_MIN_MINUTES,
                                PATROL_DEFAULT_MINUTES
                            );
                            p.patrol_every_minutes = PATROL_DEFAULT_MINUTES;
                            let _ = write_atomic(
                                &dir.join("project.json"),
                                &serde_json::to_string_pretty(&p).unwrap_or_default(),
                            );
                        }
                        let id = p.workspace_id.clone();
                        projects.insert(id.clone(), p);
                        rounds.insert(id, Self::read_rounds(&dir));
                    }
                }
            }
        }
        (projects, rounds)
    }

    /// 读某项目的 rounds.jsonl（每行一条；坏行跳过；只保最近 200 条）
    pub fn read_rounds(dir: &Path) -> Vec<RoundRecord> {
        let mut out = Vec::new();
        if let Ok(raw) = fs::read_to_string(dir.join("rounds.jsonl")) {
            for line in raw.lines() {
                if let Ok(r) = serde_json::from_str::<RoundRecord>(line) {
                    out.push(r);
                }
            }
        }
        if out.len() > ROUNDS_KEEP_PER_PROJECT {
            let cut = out.len() - ROUNDS_KEEP_PER_PROJECT;
            out.drain(0..cut);
        }
        out
    }

    fn write_rounds(dir: &Path, rounds: &[RoundRecord]) -> Result<(), String> {
        let mut out = String::new();
        for r in rounds {
            if let Ok(line) = serde_json::to_string(r) {
                out.push_str(&line);
                out.push('\n');
            }
        }
        write_atomic(&dir.join("rounds.jsonl"), &out)
    }

    fn write_project(&self, p: &EvolutionProject) -> Result<(), String> {
        let dir = self.user_dir.read().unwrap();
        let Some(user_dir) = dir.as_ref() else {
            return Ok(()); // 未登录：无落盘目标
        };
        let d = EvolutionProject::project_dir(user_dir, &p.workspace_id);
        let raw = serde_json::to_string_pretty(p).map_err(|e| e.to_string())?;
        write_atomic(&d.join("project.json"), &raw)
    }

    /// 写回并替换内存清单（原子写失败时仍更新内存——返回 Err 让命令层报错）
    pub fn put(&self, p: EvolutionProject) -> Result<(), String> {
        let wid = p.workspace_id.clone();
        let r = self.write_project(&p);
        self.projects.lock().unwrap().insert(wid, p);
        r
    }

    pub fn get(&self, ws_id: &str) -> Option<EvolutionProject> {
        self.projects.lock().unwrap().get(ws_id).cloned()
    }

    /// 全部项目快照（未登录为空；按创建时间升序）
    pub fn all(&self) -> Vec<EvolutionProject> {
        let mut v: Vec<EvolutionProject> =
            self.projects.lock().unwrap().values().cloned().collect();
        v.sort_by_key(|a| a.created_at);
        v
    }

    /// 只替换内存清单（不落盘；启动修正后由调用方统一 persist）
    pub fn replace(&self, p: EvolutionProject) {
        self.projects
            .lock()
            .unwrap()
            .insert(p.workspace_id.clone(), p);
    }

    // ── rounds.jsonl ──

    pub fn rounds_of(&self, ws_id: &str) -> Vec<RoundRecord> {
        self.rounds
            .lock()
            .unwrap()
            .get(ws_id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn round_by_id(&self, ws_id: &str, round_id: &str) -> Option<RoundRecord> {
        self.rounds
            .lock()
            .unwrap()
            .get(ws_id)
            .and_then(|v| v.iter().find(|r| r.id == round_id).cloned())
    }

    /// upsert 按 id（活动 round 累积 agents 时反复调用）；每项目保 200 条、整体重写。
    /// 2026-12-28：整段（改内存 + 写盘）持有 rounds 锁——先改内存再锁外写盘时，
    /// 两个线程交错写入会把先写的 finished 覆盖成旧的（checkback 轮挂死实证）
    pub fn upsert_round(&self, r: RoundRecord) -> Result<(), String> {
        let dir = self.user_dir.read().unwrap().clone();
        let wid = r.project_id.clone();
        let mut map = self.rounds.lock().unwrap();
        let v = map.entry(wid.clone()).or_default();
        match v.iter_mut().find(|x| x.id == r.id) {
            Some(slot) => *slot = r,
            None => v.push(r),
        }
        if v.len() > ROUNDS_KEEP_PER_PROJECT {
            let cut = v.len() - ROUNDS_KEEP_PER_PROJECT;
            v.drain(0..cut);
        }
        let Some(user_dir) = dir.as_ref() else {
            return Ok(()); // 未登录：内存可写，无落盘目标
        };
        Self::write_rounds(&EvolutionProject::project_dir(user_dir, &wid), v)
    }

    /// 调度线程登记/唤醒（与 schedule::Store 同口径）
    pub fn set_wake(&self, tx: std::sync::mpsc::Sender<()>) {
        *self.wake.lock().unwrap() = Some(tx);
    }

    pub fn notify(&self) {
        if let Some(tx) = self.wake.lock().unwrap().as_ref() {
            let _ = tx.send(());
        }
    }

    // ── state.json / decisions（RT 拥有；壳读 + 定点写回） ──

    /// 项目目录（未登录 → None）
    pub fn project_dir_of(&self, ws_id: &str) -> Option<PathBuf> {
        let dir = self.user_dir.read().unwrap();
        dir.as_ref()
            .map(|d| EvolutionProject::project_dir(d, ws_id))
    }

    /// v2：三份 RT 文档的当前正文快照（wake 时记、settle 时比，算「文档实质变更」）
    pub fn read_docs_snapshot(&self, ws_id: &str) -> HashMap<String, String> {
        let mut m = HashMap::new();
        let Some(dir) = self.project_dir_of(ws_id) else {
            return m;
        };
        for name in ["OVERVIEW.md", "CAPABILITIES.md", "ROADMAP.md"] {
            m.insert(
                name.to_string(),
                fs::read_to_string(dir.join(name)).unwrap_or_default(),
            );
        }
        m
    }

    /// v3 C：读提案正文（四段式渲染后的 proposal.md）
    pub fn read_proposal_body(&self, ws_id: &str, proposal_id: &str) -> Option<String> {
        let dir = self.project_dir_of(ws_id)?;
        fs::read_to_string(dir.join("proposals").join(proposal_id).join("proposal.md")).ok()
    }

    /// v4 §1.1：实施记录（RT `evolution_finish_implement` append 的数组，最新在末尾）
    pub fn read_implement_records(&self, ws_id: &str, proposal_id: &str) -> Vec<Value> {
        let Some(dir) = self.project_dir_of(ws_id) else {
            return vec![];
        };
        fs::read_to_string(
            dir.join("proposals")
                .join(proposal_id)
                .join("implement.json"),
        )
        .ok()
        .and_then(|raw| serde_json::from_str::<Vec<Value>>(&raw).ok())
        .unwrap_or_default()
    }

    /// v4 §1：事项视图（派生，不写盘）—— opportunities/proposals + decisions +
    /// suggestions + implement.json 拍平成前端列表卡
    pub fn issues(&self, ws_id: &str) -> Vec<super::issues::IssueView> {
        let state = self.read_state(ws_id);
        let decisions = self.list_decisions(ws_id);
        let suggestions = self.read_suggestions(ws_id);
        let mut impls: HashMap<String, Vec<Value>> = HashMap::new();
        for p in &state.proposals {
            if p.status != "implemented" {
                continue;
            }
            let recs = self.read_implement_records(ws_id, &p.id);
            if !recs.is_empty() {
                impls.insert(p.id.clone(), recs);
            }
        }
        // v4：实施轮正在跑时把那条提案置 implementing。轮记录里 summary=branch
        // (`evo/P-001-<ts>`)——实施入口写回的，从它反解提案 id
        let implementing = self
            .get(ws_id)
            .and_then(|p| p.active_round_id)
            .and_then(|rid| {
                self.rounds_of(ws_id)
                    .into_iter()
                    .find(|r| r.id == rid && r.trigger == "implement" && !r.finished)
            })
            .and_then(|r| {
                let branch = r.summary.trim().to_string();
                let pid = branch
                    .strip_prefix("evo/")?
                    .rsplit_once('-')
                    .map(|(id, _)| id.to_string())?;
                Some((pid, branch))
            });
        let implementing_ref = implementing
            .as_ref()
            .map(|(pid, branch)| (pid.as_str(), branch.as_str()));
        super::issues::build(
            &state,
            &decisions,
            &suggestions,
            &impls,
            implementing_ref,
        )
    }

    /// v3 D：巡检建议（RT 写 suggestions.json；壳只读透传 + 改 status）
    pub fn read_suggestions(&self, ws_id: &str) -> Vec<Value> {
        let Some(dir) = self.project_dir_of(ws_id) else {
            return vec![];
        };
        fs::read_to_string(dir.join("suggestions.json"))
            .ok()
            .and_then(|raw| serde_json::from_str::<Vec<Value>>(&raw).ok())
            .unwrap_or_default()
    }

    /// v3 D：建议采纳/忽略——只改 status（adopted 由前端另发 chat 起轮）
    pub fn set_suggestion_status(
        &self,
        ws_id: &str,
        id: &str,
        status: &str,
    ) -> Result<Value, String> {
        let dir = self.project_dir_of(ws_id).ok_or("未登录：登录后才能操作")?;
        let path = dir.join("suggestions.json");
        let raw = fs::read_to_string(&path).map_err(|_| "建议文件不存在".to_string())?;
        let mut arr: Vec<Value> =
            serde_json::from_str(&raw).map_err(|e| format!("suggestions.json 解析失败：{e}"))?;
        let mut found = None;
        for s in arr.iter_mut() {
            if s.get("id").and_then(Value::as_str) == Some(id) {
                if let Some(obj) = s.as_object_mut() {
                    obj.insert("status".into(), Value::String(status.into()));
                }
                found = Some(s.clone());
                break;
            }
        }
        let s = found.ok_or_else(|| format!("建议 {id} 不存在"))?;
        let out = serde_json::to_string_pretty(&arr).map_err(|e| e.to_string())?;
        write_atomic(&path, &out)?;
        Ok(s)
    }

    /// v3 B：「不要这个」——机会 rejected + 理由（raw Value 定点改，保未知字段）
    pub fn reject_opportunity_with_reason(
        &self,
        ws_id: &str,
        opportunity_id: &str,
        reason: &str,
    ) -> Result<Value, String> {
        let dir = self.project_dir_of(ws_id).ok_or("未登录：登录后才能操作")?;
        let path = dir.join("state.json");
        let raw = fs::read_to_string(&path).map_err(|_| "state.json 不存在".to_string())?;
        let mut v: Value =
            serde_json::from_str(&raw).map_err(|e| format!("state.json 解析失败：{e}"))?;
        let arr = v
            .get_mut("opportunities")
            .and_then(Value::as_array_mut)
            .ok_or("state.json 缺 opportunities")?;
        let mut found = None;
        for o in arr.iter_mut() {
            if o.get("id").and_then(Value::as_str) == Some(opportunity_id) {
                let Some(obj) = o.as_object_mut() else {
                    continue;
                };
                obj.insert("status".into(), Value::String("rejected".into()));
                obj.insert(
                    "reason".into(),
                    Value::String(format!("用户否决：{}", reason.trim())),
                );
                obj.insert("updatedAt".into(), Value::from(now_ms()));
                found = Some(o.clone());
                break;
            }
        }
        let o = found.ok_or_else(|| format!("机会 {opportunity_id} 不存在"))?;
        let out = serde_json::to_string_pretty(&v).map_err(|e| e.to_string())?;
        write_atomic(&path, &out)?;
        Ok(o)
    }

    /// 读 state.json（缺失/坏文件 → 默认空 State）
    pub fn read_state(&self, ws_id: &str) -> State {
        let Some(dir) = self.project_dir_of(ws_id) else {
            return State::default();
        };
        fs::read_to_string(dir.join("state.json"))
            .ok()
            .and_then(|raw| serde_json::from_str::<State>(&raw).ok())
            .unwrap_or_default()
    }

    /// 列 decisions/*.json（按 createdAt 升序；坏文件跳过）
    pub fn list_decisions(&self, ws_id: &str) -> Vec<Decision> {
        let Some(dir) = self.project_dir_of(ws_id) else {
            return Vec::new();
        };
        let mut out: Vec<Decision> = fs::read_dir(dir.join("decisions"))
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
                    .filter_map(|e| fs::read_to_string(e.path()).ok())
                    .filter_map(|raw| serde_json::from_str::<Decision>(&raw).ok())
                    .collect()
            })
            .unwrap_or_default();
        out.sort_by_key(|d| d.created_at);
        out
    }

    /// 写回单个决策文件（原子）
    pub fn write_decision(&self, ws_id: &str, d: &Decision) -> Result<(), String> {
        let dir = self
            .project_dir_of(ws_id)
            .ok_or_else(|| "未登录：登录后才能定夺决策".to_string())?;
        let raw = serde_json::to_string_pretty(d).map_err(|e| e.to_string())?;
        write_atomic(&dir.join("decisions").join(format!("{}.json", d.id)), &raw)
    }

    /// 把 proposals[].status 写回 state.json（壳是这一字段的权威，RT 只写
    /// draft/shaping/reviewing/final）。先读原始 JSON 为 Value 再定点改——不经
    /// State 反序列化回写，避免丢掉壳不认识的字段
    pub fn set_proposal_status(
        &self,
        ws_id: &str,
        proposal_id: &str,
        status: &str,
    ) -> Result<Value, String> {
        let dir = self
            .project_dir_of(ws_id)
            .ok_or_else(|| "未登录：登录后才能操作提案".to_string())?;
        let path = dir.join("state.json");
        let raw = fs::read_to_string(&path)
            .map_err(|_| "state.json 不存在（项目尚未初始化）".to_string())?;
        let mut v: Value =
            serde_json::from_str(&raw).map_err(|e| format!("state.json 解析失败：{e}"))?;
        let arr = v
            .get_mut("proposals")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| "state.json 缺 proposals".to_string())?;
        let mut found = None;
        for p in arr.iter_mut() {
            if p.get("id").and_then(Value::as_str) == Some(proposal_id) {
                if let Some(obj) = p.as_object_mut() {
                    obj.insert("status".into(), Value::String(status.into()));
                    obj.insert("updatedAt".into(), Value::from(now_ms()));
                }
                found = Some(p.clone());
                break;
            }
        }
        let p = found.ok_or_else(|| format!("提案 {proposal_id} 不存在"))?;
        let out = serde_json::to_string_pretty(&v).map_err(|e| e.to_string())?;
        write_atomic(&path, &out)?;
        Ok(p)
    }

    /// v2 §3.5：用户对提案写一句话补充——追加 userComments、status 回 shaping、清掉
    /// directionDecisionId 以外的评审状态（评审作废：内容要改）。壳是 userComments 的权威
    pub fn add_proposal_comment(
        &self,
        ws_id: &str,
        proposal_id: &str,
        text: &str,
    ) -> Result<Value, String> {
        let dir = self
            .project_dir_of(ws_id)
            .ok_or_else(|| "未登录：登录后才能操作提案".to_string())?;
        let path = dir.join("state.json");
        let raw = fs::read_to_string(&path)
            .map_err(|_| "state.json 不存在（项目尚未初始化）".to_string())?;
        let mut v: Value =
            serde_json::from_str(&raw).map_err(|e| format!("state.json 解析失败：{e}"))?;
        let arr = v
            .get_mut("proposals")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| "state.json 缺 proposals".to_string())?;
        let mut found = None;
        for p in arr.iter_mut() {
            if p.get("id").and_then(Value::as_str) == Some(proposal_id) {
                let Some(obj) = p.as_object_mut() else {
                    continue;
                };
                let status = obj
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if matches!(status.as_str(), "accepted" | "rejected" | "final") {
                    return Err(format!("提案已{status}，不能再补充；请先由负责人重新打开"));
                }
                let mut comments = obj
                    .get("userComments")
                    .cloned()
                    .unwrap_or_else(|| Value::Array(vec![]));
                if !comments.is_array() {
                    comments = Value::Array(vec![]);
                }
                comments.as_array_mut().unwrap().push(serde_json::json!({
                    "at": now_ms(),
                    "text": text,
                    "consumedRound": null
                }));
                obj.insert("userComments".into(), comments);
                // 补充=内容要改：回成形中，作废已有评审通过（负责人修订后重新评审）
                obj.insert("status".into(), Value::String("shaping".into()));
                obj.insert("updatedAt".into(), Value::from(now_ms()));
                found = Some(p.clone());
                break;
            }
        }
        let p = found.ok_or_else(|| format!("提案 {proposal_id} 不存在"))?;
        let out = serde_json::to_string_pretty(&v).map_err(|e| e.to_string())?;
        write_atomic(&path, &out)?;
        Ok(p)
    }

    /// v2 §3.5「方向不对」一键拒：status=rejected + note 前缀「用户否决：」+ 理由（进已否决清单）
    pub fn reject_proposal_with_reason(
        &self,
        ws_id: &str,
        proposal_id: &str,
        reason: &str,
    ) -> Result<Value, String> {
        let dir = self
            .project_dir_of(ws_id)
            .ok_or_else(|| "未登录：登录后才能操作提案".to_string())?;
        let path = dir.join("state.json");
        let raw = fs::read_to_string(&path)
            .map_err(|_| "state.json 不存在（项目尚未初始化）".to_string())?;
        let mut v: Value =
            serde_json::from_str(&raw).map_err(|e| format!("state.json 解析失败：{e}"))?;
        let arr = v
            .get_mut("proposals")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| "state.json 缺 proposals".to_string())?;
        let mut found = None;
        for p in arr.iter_mut() {
            if p.get("id").and_then(Value::as_str) == Some(proposal_id) {
                let Some(obj) = p.as_object_mut() else {
                    continue;
                };
                obj.insert("status".into(), Value::String("rejected".into()));
                obj.insert(
                    "note".into(),
                    Value::String(format!("用户否决：{}", reason.trim())),
                );
                obj.insert("updatedAt".into(), Value::from(now_ms()));
                found = Some(p.clone());
                break;
            }
        }
        let p = found.ok_or_else(|| format!("提案 {proposal_id} 不存在"))?;
        let out = serde_json::to_string_pretty(&v).map_err(|e| e.to_string())?;
        write_atomic(&path, &out)?;
        Ok(p)
    }

    /// v2 §2.3：settle 时对账——本轮写入的 Review 里 run_id 不在本轮评审子 agent 集合 →
    /// verified=false（final 校验视同未评审）。只动 verified 字段，其余原样
    pub fn verify_proposal_reviews(
        &self,
        ws_id: &str,
        round_id: &str,
        reviewer_run_ids: &[String],
    ) {
        let Some(dir) = self.project_dir_of(ws_id) else {
            return;
        };
        let path = dir.join("state.json");
        let Ok(raw) = fs::read_to_string(&path) else {
            return;
        };
        let Ok(mut v) = serde_json::from_str::<Value>(&raw) else {
            return;
        };
        let Some(arr) = v.get_mut("proposals").and_then(Value::as_array_mut) else {
            return;
        };
        let mut touched = false;
        for p in arr.iter_mut() {
            let Some(reviews) = p.get_mut("reviews").and_then(Value::as_array_mut) else {
                continue;
            };
            for rv in reviews.iter_mut() {
                let Some(obj) = rv.as_object_mut() else {
                    continue;
                };
                if obj.get("roundId").and_then(Value::as_str) != Some(round_id) {
                    continue;
                }
                let run = obj
                    .get("runId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let ok = reviewer_run_ids.iter().any(|r| r == &run);
                obj.insert("verified".into(), Value::Bool(ok));
                touched = true;
            }
        }
        if !touched {
            return;
        }
        if let Ok(out) = serde_json::to_string_pretty(&v) {
            let _ = write_atomic(&path, &out);
        }
    }

    /// 刷新 attention（冗余缓存：pendingDecisions=decisions 目录 status=pending 数；
    /// finalProposals=state.proposals status=final 数）
    pub fn refresh_attention(&self, p: &mut EvolutionProject) {
        p.attention.pending_decisions = self
            .list_decisions(&p.workspace_id)
            .iter()
            .filter(|d| d.status == "pending")
            .count() as u32;
        p.attention.final_proposals = self
            .read_state(&p.workspace_id)
            .proposals
            .iter()
            .filter(|x| x.status == "final")
            .count() as u32;
    }

    /// 读文档正文（缺省空串）
    pub fn read_doc(&self, ws_id: &str, name: &str) -> String {
        let Some(dir) = self.project_dir_of(ws_id) else {
            return String::new();
        };
        let file = match name {
            "goals" => "GOALS.md",
            "principles" => "PRINCIPLES.md",
            "overview" => "OVERVIEW.md",
            "capabilities" => "CAPABILITIES.md",
            "roadmap" => "ROADMAP.md",
            _ => return String::new(),
        };
        fs::read_to_string(dir.join(file)).unwrap_or_default()
    }

    /// 写用户拥有的文档（只许 GOALS.md / PRINCIPLES.md）
    pub fn write_user_doc(&self, ws_id: &str, name: &str, content: &str) -> Result<(), String> {
        let dir = self
            .project_dir_of(ws_id)
            .ok_or_else(|| "未登录：登录后才能编辑项目文档".to_string())?;
        let file = match name {
            "goals" => "GOALS.md",
            "principles" => "PRINCIPLES.md",
            _ => {
                return Err(
                    "只允许编辑 GOALS.md / PRINCIPLES.md（其余文档由项目负责人维护）".into(),
                )
            }
        };
        write_atomic(&dir.join(file), content)
    }
}
