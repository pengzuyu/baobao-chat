//! 项目进化（D57）：以**项目**为进化对象的常驻多 Agent 工作区（壳侧）。
//!
//! 壳拥有 `project.json`（配置 + 运行态）与 `rounds.jsonl`（每轮一行 RoundRecord）；
//! RT 拥有 `state.json`（opportunities / proposals 元数据 / round_end）、`decisions/`
//! 与各 Markdown 文档。目录：`{userDir}/evolution/projects/<ws-id>/`（契约 §1）。
//!
//! 调度：独立线程 `bbc-evolution`（无单实例锁），`tick()` 唤醒 `status=sleeping &&
//! nextWakeup.at<=now` 的项目、做超时看门狗（running 超过 budget.maxMinutesPerRound
//! → interrupt + settle）、登录/启动把遗留 running 改 sleeping +60s 合并补跑。
//!
//! 收口：事件旁路 `dispatch`（挂在 lib.rs emit 闭包，与 `schedule::Runtime::dispatch`
//! 并列）按 `activeSessionId` 过滤——`session.state idle/error/ended` → `settle()`
//! 读 `state.json.roundEnd`（at ≥ 本轮 startedAt 才算本轮；无则 outcome=blocked）；
//! `subagent.spawn/join/trace`、`tool.call/result`、`stream.delta` → 累积 agents +
//! 转发 `evolution://event`（kind=agent_spawned/agent_joined/trace）。

mod awake;
mod due;
mod issue_dispatch;
mod issues;
mod judge;
mod notify;
mod patrol;
mod store;
pub mod workers;

pub use issues::{IssueCounts, IssueProgress, IssueRefs, IssueView};
pub use store::{
    Budget, Decision, DecisionOption, DecisionResolution, EvolutionProject, LastRound, ModelPool,
    NextWakeup, RoundAgent, RoundRecord, Scope, State, Store,
};

use std::collections::HashMap;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter};

use crate::agent_bridge::{AgentHost, UserScope};

use std::path::{Path, PathBuf};
use store::{SchedulerConfig, DEFAULT_MAX_CONCURRENT};

// ── 常量 ────────────────────────────────────────────────────────────────────

/// 用户改下次唤醒时间的边界（与 RT finish_round 的 WAKE_MIN/MAX 同口径）
const WAKE_MIN_MS: i64 = 60_000;
const WAKE_MAX_MS: i64 = 30 * 86_400 * 1000;
/// v6 §4.3：连续失败到这个次数就自动 pause（Orca `LOOK_FAILURES_TO_TURN_OFF` 同口径）
const ERROR_PAUSE_AT: u32 = 10;
/// 退避：连续 no_action ≥2 次起 ×streak，封顶 7 天
const BACKOFF_CAP_MS: i64 = 7 * 86_400 * 1000;
/// 遗留 running / 恢复（resume）：合并补跑 / 安排唤醒的延迟
const STALE_RUNNING_MS: i64 = 60_000;
const RESUME_DELAY_MS: i64 = 5 * 60_000;
/// 空闲兜底上限：没有执行体在跑、也没有任何待办时，最多睡这么久再看一眼。
/// 用户口径（24h 跑、慢一点没关系）：60s → 5min——空转一次只是读几个小 JSON、
/// 比时间戳，没必要每分钟醒；一天做不了几个决策，节拍本来就在小时级。
const TICK_IDLE_MAX_MS: u64 = 300_000;
/// 有待办（排队任务 / 待派事项 / 待消费回报 / 待跑判定 / 巡检预筛在跑）时的上限：
/// 比空闲紧一档，让「建完任务 → 开跑」「worker 收口 → 助手接手」不至于等满 5 分钟
const TICK_BUSY_MAX_MS: u64 = 30_000;
/// settle 无 roundEnd 的文案
const NO_FINISH_SUMMARY: &str = "负责人未调用 evolution_finish_round（可能超时/中断）";
const TIMEOUT_REASON: &str = "超过本轮时间预算，已中断";
const CANCEL_REASON: &str = "用户取消了本轮";
const SWITCH_REASON: &str = "用户已登出或切换账号，本轮中断";
/// 用户可写的提案态度（壳是 proposals[].status 中这四个值的权威）
const USER_PROPOSAL_STATUSES: &[&str] = &["accepted", "deferred", "rejected", "final"];
/// v2：cheap_precheck 连续跳过达此次数后，下次 after 翻倍（与无成果退避叠加，同封顶）
const PRECHECK_SKIP_BACKOFF_AT: u32 = 3;
/// v2：文档「实质变更」门槛——OVERVIEW/CAPABILITIES/ROADMAP 相比轮开始时的 diff 行数
const DOC_SUBSTANTIAL_DIFF_LINES: usize = 10;

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 授权范围的人读名（与 RT `bbrt_project::issue::grant_label` 同一份措辞）
fn grant_cn(grant: &str) -> &'static str {
    match grant {
        "implement" => "改代码",
        "push" => "推送",
        "external" => "对外发送/发布/部署",
        _ => "未知",
    }
}

fn new_id(prefix: &str) -> String {
    format!("{prefix}-{}", uuid::Uuid::new_v4())
}

// ── 纯函数（单测锚点） ──────────────────────────────────────────────────────

/// v2 §3.1 闸 2 ②：项目目录近 `since` 是否有文件变化。只扫顶层 + 一层子目录（非递归；
/// 排除 .git/node_modules/target/dist/build/out 等生成目录）。大仓库不递归——这是粗判，
/// 漏掉子目录深处的变化只会让 precheck 少跳一次（多跑一轮），不会错过真实变化。
///
/// 与 `compute_next_wakeup` 一样是纯函数（可测）。
fn project_tree_changed(root: &Path, since_ms: i64) -> bool {
    let skip = |name: &str| {
        matches!(
            name,
            ".git" | "node_modules" | "target" | "dist" | "build" | "out" | ".idea" | ".vscode"
        )
    };
    let mtime_ms = |p: &Path| -> Option<i64> {
        p.metadata()
            .ok()?
            .modified()
            .ok()?
            .duration_since(UNIX_EPOCH)
            .ok()
            .map(|d| d.as_millis() as i64)
    };
    let Ok(top) = std::fs::read_dir(root) else {
        return true; // 读不到目录当有变化（宁多跑不误跳）
    };
    for e in top.flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().to_string();
        if skip(&name) {
            continue;
        }
        if mtime_ms(&p).is_some_and(|m| m >= since_ms) {
            return true;
        }
        if p.is_dir() {
            if let Ok(sub) = std::fs::read_dir(&p) {
                for s in sub.flatten() {
                    if mtime_ms(&s.path()).is_some_and(|m| m >= since_ms) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// 宿主 workspace 清单（agent_bridge list_workspaces 归一后 snake_case 行）里取某项目的
/// last_opened_at（ms）；查不到 None
fn last_opened_of(workspace_id: &str, workspaces: &[Value]) -> Option<i64> {
    workspaces
        .iter()
        .find(|w| w["id"].as_str() == Some(workspace_id))
        .and_then(|w| w["last_opened_at"].as_i64())
}

/// 轻回合触发（v3 A2）：后台子 agent 回报消化——不计进化轮预算、不要求 finish_round、
/// 不算 RoundRecord（只在 rounds.jsonl 记 trigger=subagent_report 的轻行）；会话 idle 即收口
const LIGHT_TRIGGERS: &[&str] = &[
    "subagent_report",
    "patrol",
    "followup",
    "chat",
    "checkback",
    "catchup",
    // D57 v8 §4：事项动态（收尾/卡住/连败/缺卡）——轻回合，但**可见**（不进 bg）
    "issue_done",
    "issue_blocked",
    "issue_failed",
    "issue_needs_card",
    // D61 B2（2026-12-29）：阶段跃迁的里程碑——同样轻回合、可见（对话流可见但不推）
    "issue_milestone",
];

/// v5：能不能复用常驻会话。只有 ProjectLead 场景的会话能复用——v4 遗留的 evolution
/// 会话工具面没有 `project_*`，复用会让助手「看不见事项」，所以按未标记处理、丢弃重开一次
///
/// 2026-12-28：**两个会话**——用户对话（chat 轮 + 事项动态可见轮）用 residentSessionId
/// （「与助手对话」读的就是它）；其余后台轮用独立的 bgSessionId。这样后台回报/巡检/
/// 到期轮不会再占住用户对话会话与轮次槽位
pub(crate) fn is_chat_session_trigger(trigger: &str) -> bool {
    trigger == "chat" || notify::NOTICE_TRIGGERS.contains(&trigger)
}

fn reusable_resident(p: &EvolutionProject, trigger: &str) -> Option<String> {
    if trigger == "implement" || p.status == "error" || !p.lead_session {
        return None;
    }
    let sid = if is_chat_session_trigger(trigger) {
        &p.resident_session_id
    } else {
        &p.bg_session_id
    };
    sid.clone().filter(|s| !s.is_empty())
}

/// 把 RT `finish_round` 给的唤醒意图落成绝对时间（契约 §5）。
/// - `after`：now + afterSeconds；无可见成果 streak ≥2 时 ×streak，封顶 7 天（v2）
/// - `at`：clamp(now+60s, now+30d)
/// - `on_decision`：None（status=waiting_event，等 evolution_decide 唤醒）
pub(crate) fn compute_next_wakeup(
    intent: &NextWakeup,
    now: i64,
    no_action_streak: u32,
) -> Option<i64> {
    match intent.mode.as_str() {
        "after" => {
            let secs = intent.after_seconds.unwrap_or(0).max(WAKE_MIN_MS / 1000);
            let mut ms = secs * 1000;
            // v2：退避看「无可见成果」连续轮次（不是模型报的 no_action）
            if no_action_streak >= 2 {
                ms = ms.saturating_mul(no_action_streak as i64);
            }
            Some((now + ms).min(now + BACKOFF_CAP_MS))
        }
        "at" => {
            let at = intent.at.unwrap_or(now);
            Some(at.clamp(now + WAKE_MIN_MS, now + WAKE_MAX_MS))
        }
        _ => None,
    }
}

/// 该决策被定夺时是否应唤醒项目：项目 waiting_event 且 id 在登记表（多 id 只触发一次
/// 由调用方在 wake 后清登记表保证）
pub(crate) fn should_wake_on_decision(p: &EvolutionProject, decision_id: &str) -> bool {
    p.status == "waiting_event"
        && p.next_wakeup.as_ref().is_some_and(|w| {
            w.mode == "on_decision" && w.decision_ids.iter().any(|d| d == decision_id)
        })
}

/// 定夺唤醒的首条消息：把定夺内容原文送进负责人——否则它只知道「用户定夺了」，
/// 还得自己去对卡片（project_snapshot 里没有决策卡正文）
fn decision_wake_text(d: &Decision) -> String {
    let picked = d
        .resolution
        .as_ref()
        .and_then(|r| r.option_index)
        .and_then(|i| d.options.get(i))
        .map(|o| o.label.clone())
        .unwrap_or_default();
    let free = d
        .resolution
        .as_ref()
        .map(|r| r.text.trim().to_string())
        .unwrap_or_default();
    let note = d
        .resolution
        .as_ref()
        .map(|r| r.note.trim().to_string())
        .unwrap_or_default();
    let mut text = format!("【决策定夺】{}「{}」", d.id, d.title);
    if !picked.is_empty() {
        text.push_str(&format!("\n用户选的选项：{picked}"));
    }
    if !free.is_empty() {
        text.push_str(&format!("\n用户自由填写：{free}"));
    }
    if !note.is_empty() {
        text.push_str(&format!("\n用户备注：{note}"));
    }
    if !d.issue_id.is_empty() {
        text.push_str(&format!("\n对应事项：{}", d.issue_id));
    }
    text
}

/// wake 首条消息（契约 §5：init/normal/chat 三形态 + 预算行）
#[allow(clippy::too_many_arguments)]
pub(crate) fn first_message(
    trigger: &str,
    round_no: usize,
    user_text: Option<&str>,
    name: &str,
    vision: &str,
    max_minutes: u32,
    max_pending: u32,
    initialized: bool,
    patrol_every: u32,
) -> String {
    let budget = format!(
        "本轮 ≤{max_minutes} 分钟；待决策 ≥{max_pending} 时不要再建决策（用户注意力有限）。"
    );
    match trigger {
        "init" => format!(
            "【项目接手】你是「{name}」项目的负责人。先 project_snapshot 看现状（可能已有事项）；再 project_doc_list / project_doc_get 看已有的目标/原则/知识（没有就当空白）。然后把这个项目摸清：用 project_task_create 建一条只读调查任务（kind=research、scope=readonly，目标=通读项目建立认知：结构、模块、依赖、测试、近期提交，并把结论写成 overview 文档），让队列去跑；同时用 project_doc_update 把用户愿景写进 goals（用户愿景：{}）。两件事做完用一句话回执并结束回合——不要自己读仓、不要等调查结果（结果回来会叫你）。{budget}",
            if vision.trim().is_empty() { "（未填写）" } else { vision.trim() }
        ),
        // 用户对话轮：首条消息就是用户原文（对话流里显示的就是用户真正说的话）；
        // 「怎么处理每类消息」的纪律已在 lead 场景段（PROJECT_LEAD_NOTE）里，不再往
        // 用户消息上套一层说明
        "chat" => user_text.unwrap_or("").trim().to_string(),
        // 背景回报与定时汇报：壳已把首条消息编排好（【任务结果】/【定时汇报】前缀），原样送
        // v6：【继续推进】（到期）与【接续】（重启）同样由壳编好，直接送
        "subagent_report" | "followup" | "checkback" | "catchup" => {
            user_text.unwrap_or("").to_string()
        }
        // D57 v8 §4：事项动态——对话流里就像用户发的一条消息；尾巴一句告诉负责人
        // 这是系统发的、由它决定要不要跟用户说话（不是用户的话）
        // 2026-12-29：判定要用户拍板但事项没建卡——助手补卡（事项停在等人，不自动续跑）
        "issue_needs_card" => format!(
            "{}\n\n（这是系统在判定回填时发的通知，不是用户发的话：这张事项停在「等你决定」但缺决策卡，用户看不到要决定什么——现在就用 project_decision_request 补一张：issueId 见上文，title 写要决定什么，whyUser 写为什么必须用户定，2 个以上具体选项、推荐项在前，grants 写用户点选后放行什么（实施计划→implement；推送/回复外部→push / external）；建完一句话回执结束回合，用户点选后事项会带着答案续跑。不调 evolution_finish_round。）",
            user_text.unwrap_or("").trim()
        ),
        // D61 B2（2026-12-29）：阶段跃迁的里程碑——对话流可见（§8 面②），一句话确认即可
        "issue_milestone" => format!(
            "{}\n\n（阶段推进的系统通知：一句话确认即可，无事不必展开；不调 evolution_finish_round。）",
            user_text.unwrap_or("").trim()
        ),
        // D61 B1（2026-12-29）：转述是义务不是可选——结论必须回到对话（答案必回家）；
        // 旧文案「按情况决定…或什么都不做」废弃（不得静默收尾）
        "issue_done" | "issue_blocked" | "issue_failed" => format!(
            "{}\n\n（系统自动通知，不是用户发的话——通知只带事实指针，结论你自己去取：project_snapshot 看卡面与时间线，要细节用 session_search 按上面的事项会话 id 找收口报告。取到后带回对话：用户在等的（source=user、调查/修复类）完整说结论、证据锚点与下一步；自主来源一行带过；要拍板则指路决策卡（「需要你决定」区）。不得静默收尾。不调 evolution_finish_round。）",
            user_text.unwrap_or("").trim()
        ),
        "patrol" => format!(
            "【巡检结果】（来自无会话只读预筛）{}\n\n按 autoState 决定：值得做就 project_issue_create(source=patrol) + 一个只读调查任务；不值得就什么都不建、回 [quiet]。不调 evolution_finish_round。",
            user_text.unwrap_or("").trim()
        ),
        // D57 v7 §问人：用户刚定夺了一张决策卡——把定夺内容原文送进，紧跟一句收口要求
        "decision" => format!(
            "{}\n\n请据此推进：把对应事项的 runState 从 waiting_decision 改回来（idle），按定夺更新 nextStep；\n需要干活就 project_task_create 派一条任务（建完一句话回执就结束回合，别等）。{budget}",
            user_text.unwrap_or("").trim()
        ),
        "implement" => format!(
            "{}\n本轮 ≤{max_minutes} 分钟。",
            user_text.unwrap_or("")
        ),
        other => {
            let trigger_desc = match other {
                "scheduled" => "按计划的自主唤醒",
                "manual" => "用户手动唤醒",
                "decision" => "用户已对等待中的决策作出定夺，请据此继续推进",
                "goal" => "用户更新了项目愿景/目标",
                _ => other,
            };
            format!(
                "【项目巡看·第 {round_no} 轮】触发：{trigger_desc}。先 project_snapshot 看事项与任务现状：有停在半路的事项就推下一步（project_task_create / project_issue_update），有结果没消化的就消化，没事可做就直接结束（无事可做是正常结果，不要为了有产出而建任务）。做完用一句话收尾。{}{budget}",
                if initialized { "" } else { "（项目尚未初始化：先补 overview 文档。）" }
            )
        }
    }
}


/// v3 A1：后台回报 → 轻回合首条消息（助手读结论、落状态、凝练汇报，不调 finish_round）
fn report_text(ev: &Value) -> String {
    let role = ev["role"].as_str().unwrap_or("子 agent");
    let mut lines = String::new();
    if let Some(rs) = ev["results"].as_array() {
        for r in rs {
            let ok = r["ok"].as_bool().unwrap_or(false);
            let s = r["summary"].as_str().unwrap_or("");
            lines.push_str(&format!(
                "- [{}] {}\n{}\n",
                if ok { "完成" } else { "失败" },
                r["sub_id"].as_str().unwrap_or(""),
                truncate_chars(s, 600)
            ));
        }
    }
    if lines.is_empty() {
        lines = "（无回报正文）\n".into();
    }
    format!(
        "【后台回报】你派出的「{role}」已完成：\n{lines}\n请消化：把结论写进对应机会的研究笔记；判断该机会是否可以 confirm 或升提案（两轮确认制照旧）；然后用不超过 300 字向用户汇报（讲场景与机制，不讲代码）。这是轻回合：不要派子 agent、不要调 evolution_finish_round，汇报完即结束。（同一份回报可能也以工具结果形式出现在本轮——同一 run 只处理一次。）"
    )
}

// ── 运行时 ──────────────────────────────────────────────────────────────────

/// 后台轮运行期间用户发来的对话（对话流里后台轮整轮不显示，steer 进去用户看不到）——
/// 排队等本项目空闲后由 tick 起一个 chat 轮（用户自己的消息 + 回答才是对话流的内容）。
/// 2026-12-28：落盘 `{project_dir}/pending-chats.json`（进程退出/重启不丢）
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct PendingChat {
    pub workspace_id: String,
    pub text: String,
    pub attachments: Vec<Value>,
    /// 入队时刻（ms；落盘去重与保序用）
    pub at: i64,
}

/// 定夺到达时项目正跑着别的轮（连续定夺多张卡时很常见：前一张卡的 decision 轮
/// 还没收口）——此刻 wake 起不来，定夺内容若丢弃，事项会永远停在 waiting_decision。
/// 先排队，等轮收口后由 tick 起 decision 轮（同 PendingChat 口径）
#[derive(Clone)]
pub(crate) struct PendingDecisionWake {
    workspace_id: String,
    text: String,
}

/// 事件出口（生产=AppHandle.emit("evolution://event")；单测=空实现）
type EventSink = Arc<dyn Fn(&str, Value) + Send + Sync>;

pub struct Runtime {
    emit_sink: EventSink,
    store: Arc<Store>,
    /// 活动会话 id → 项目 ws-id（事件旁路按它过滤；settle 后摘除）
    sessions: Mutex<HashMap<String, String>>,
    /// 已发 interrupt 但尚未收口的会话 → reason（settle 时优先取用，避免超时/取消
    /// 被当作正常收口）
    interrupt_reason: Mutex<HashMap<String, String>>,
    /// v2：全局调度（并发上限 + 到期排队），落 {userDir}/evolution/scheduler.json
    scheduler: Mutex<Option<SchedulerConfig>>,
    /// v2：轮开始时的项目文档快照（settle 时算「文档实质变更」用）ws-id → (doc 名 → 内容)
    doc_snapshot: Mutex<HashMap<String, HashMap<String, String>>>,
    /// v3 A1：后台子 agent 回报待消化（subagent.join 到达时项目不在跑 → tick 里起轻回合）
    pending_reports: Mutex<Vec<(String, Value)>>,
    /// v5：待消化的轻回合（任务结果 / 定时汇报；项目空闲时 tick 里起）
    pending_worker_reports: Mutex<Vec<workers::PendingWorkerReport>>,
    /// 后台轮运行中发来的用户对话（项目空闲后 tick 起 chat 轮）
    pending_chats: Mutex<Vec<PendingChat>>,
    /// 2026-12-28：worker 任务结果待判定（ws, issueId, 结果文本）——tick 走判定轮消化，
    /// 不再每条任务结果都叫醒 lead 起一个轻回合
    pending_task_judges: Mutex<Vec<(String, String, String)>>,
    /// 未能当场叫醒的定夺（项目正跑着别的轮）——项目空闲后 tick 起 decision 轮
    pending_decision_wakes: Mutex<Vec<PendingDecisionWake>>,
    /// v5：当前正在跑的 worker 数（>0 时 tick 间隔收紧到 5s——任务收口后助手要尽快接手）
    workers_running: std::sync::atomic::AtomicUsize,
    /// v5：多项目领取的轮转起点（每 tick 递增，避免同优先级总是第一个项目先领）
    worker_cursor: std::sync::atomic::AtomicUsize,
    /// D57 v6 §4.1：清醒时钟（睡眠不计超时）
    awake: awake::AwakeClock,
    /// D57 v6 §3.4：正在跑的巡检预筛（ws-id），避免同一项目重复起
    probe_running: Mutex<std::collections::HashSet<String>>,
    /// D57 v7 §4：事项会话的本轮摘要（机械累积，零额外协议）
    digest: judge::DigestBook,
    /// 2026-12-31：会话实时态（sid → session.state，RT 事件旁路更新）
    /// ——事项行「处理中」徽标用（不落盘：重启后会话不再在跑）
    session_states: Mutex<HashMap<String, String>>,
    /// D57 v7 §4.3：已起、尚未消费的判定轮（ws-id, issueId, runId）
    judge_pending: Mutex<Vec<(String, String, String, i64)>>,
    /// 上一个 tick 是否留下待办（排队任务/待派事项/待消化回报/待跑判定/预筛在跑）：
    /// 有则 tick 收紧到 TICK_BUSY_MAX_MS，没有才允许睡满 TICK_IDLE_MAX_MS
    pending_work: std::sync::atomic::AtomicBool,
}

impl Runtime {
    pub fn new(app: AppHandle) -> Arc<Self> {
        let sink: EventSink = Arc::new(move |kind: &str, mut payload: Value| {
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("kind".into(), Value::String(kind.into()));
            }
            let _ = app.emit("evolution://event", payload);
        });
        Self::with_sink(sink)
    }

    fn with_sink(sink: EventSink) -> Arc<Self> {
        Arc::new(Self {
            emit_sink: sink,
            store: Store::new(),
            sessions: Mutex::new(HashMap::new()),
            interrupt_reason: Mutex::new(HashMap::new()),
            scheduler: Mutex::new(None),
            doc_snapshot: Mutex::new(HashMap::new()),
            pending_reports: Mutex::new(Vec::new()),
            pending_worker_reports: Mutex::new(Vec::new()),
            pending_chats: Mutex::new(Vec::new()),
            pending_task_judges: Mutex::new(Vec::new()),
            pending_decision_wakes: Mutex::new(Vec::new()),
            workers_running: std::sync::atomic::AtomicUsize::new(0),
            worker_cursor: std::sync::atomic::AtomicUsize::new(0),
            awake: awake::AwakeClock::new(),
            probe_running: Mutex::new(std::collections::HashSet::new()),
            digest: judge::DigestBook::new(),
            session_states: Mutex::new(HashMap::new()),
            judge_pending: Mutex::new(Vec::new()),
            pending_work: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// 单测用：事件丢弃
    #[cfg(test)]
    fn new_for_test() -> Arc<Self> {
        Self::with_sink(Arc::new(|_: &str, _: Value| {}))
    }

    /// 用户切换（lib.rs 经 host.on_user_switch 登记）：清会话映射（在途会话随 RT 停）、
    /// Store 重绑到新用户目录重载；有新用户则把遗留 running 改 sleeping+60s 补跑
    pub fn on_user_switch(&self, scope: &UserScope) {
        let dir = scope.data_dir.clone();
        self.sessions.lock().unwrap().clear();
        self.interrupt_reason.lock().unwrap().clear();
        self.pending_chats.lock().unwrap().clear();
        self.pending_task_judges.lock().unwrap().clear();
        self.store.rebind(dir);
        if !scope.uid.is_empty() {
            self.close_stale_running();
            self.load_pending_chats();
        }
    }

    /// 应用退出/切换遗留的 running → sleeping + now+60s（会话映射已丢，无法再收口；
    /// 合并补跑一次）
    fn close_stale_running(&self) {
        let now = now_ms();
        for mut p in self.store.all() {
            // D57 v8 §3：处理中的事项动态退回待发（那一轮已随进程断掉，不丢、不重排）
            if let Some(dir) = self.store.project_dir_of(&p.workspace_id) {
                let n = notify::reset_processing(&dir, now);
                if n > 0 {
                    crate::hlog!(
                        "[bbc-evolution] 项目 {} 退回 {n} 条未收口的事项动态",
                        p.name
                    );
                }
            }
            if p.status != "running" {
                continue;
            }
            // D57 v6 §4.2：重启时把这一轮记成「待接续」——醒来第一轮用 trigger=catchup
            // 告诉负责人「上一轮被打断，接着做」，而不是当作正常轮重开
            p.catchup_pending = Some(p.active_round_id.clone().unwrap_or_default());
            if let Some(r) = self
                .store
                .round_by_id(&p.workspace_id, p.active_round_id.as_deref().unwrap_or(""))
            {
                if !r.finished {
                    let mut r = r;
                    r.finished = true;
                    r.finished_at = Some(now);
                    r.outcome = Some("blocked".into());
                    r.reason = SWITCH_REASON.into();
                    r.summary = NO_FINISH_SUMMARY.into();
                    let _ = self.store.upsert_round(r);
                }
            }
            p.status = "sleeping".into();
            p.active_round_id = None;
            p.active_session_id = None;
            p.next_wakeup = Some(NextWakeup {
                mode: "at".into(),
                at: Some(now + STALE_RUNNING_MS),
                after_seconds: None,
                reason: "应用重启/切换账号时上一轮未收口，合并补跑".into(),
                focus: String::new(),
                decision_ids: vec![],
            });
            p.updated_at = now;
            let _ = self.store.put(p);
        }
    }

    /// 调度线程等待：最近 nextWakeup 距今，clamp(1s, 60s)
    pub fn wait_ms(&self) -> u64 {
        // v5：有 worker 在跑就勤快点（5s）——任务收口后最多 5s 就让助手接手；
        // 没有 worker 时按最近唤醒时间/60s 照旧，不空转
        if self
            .workers_running
            .load(std::sync::atomic::Ordering::Relaxed)
            > 0
        {
            return 5_000;
        }
        let now = now_ms();
        let next = self
            .store
            .all()
            .iter()
            .filter(|p| p.status == "sleeping" && p.enabled)
            .filter_map(|p| p.next_wakeup.as_ref().and_then(|w| w.at))
            .min();
        let cap = if self
            .pending_work
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            TICK_BUSY_MAX_MS
        } else {
            TICK_IDLE_MAX_MS
        };
        match next {
            Some(ms) => (ms - now).clamp(1_000, cap as i64) as u64,
            None => cap,
        }
    }

    /// tick：唤醒到期 sleeping 项目（经并发闸 + 零模型 precheck）+ 超时看门狗
    pub fn tick(&self, host: &AgentHost) {
        // D57 v6 §4：两把钟分开用——
        // `now`（墙钟）= 绝对时刻比较（nextWakeup.at / nextCheckAt / lastPatrolAt / 冷却）；
        // `awake`（清醒钟）= 时长类判断（claim 心跳/租约/卡住/轮预算），合盖不算
        let now = now_ms();
        let awake = self.awake.now_ms();
        // 醒来未稳（dark wake / 刚合盖起来）不起新活：先等 2 分钟
        let settled = self.awake.settled();
        // v5 §11：先排到点的定时汇报（与任务结果同一条轻回合通道；本 tick 就能起）
        self.scan_followups(now);
        // D57 v7 §5.2：先把该开跑的事项卡派出去（建 worktree + 起会话），再处理收口的
        let mut pending = self.run_issue_dispatch(host);
        // D57 v7 §4.5：判定改了 nextStep → 下一轮开跑前注入 `[事项状态]` 块
        self.inject_next_steps(host);
        // D57 v7 §4：事项会话在本 tick 前收口的 → 起判定轮（零会话、一次 chat）
        self.run_pending_judges(host);
        // 已跑的判定轮落了盘 → 校验回填（不合法则兜底一行，卡不动）
        let dirs: Vec<(String, PathBuf)> = self
            .store
            .all()
            .iter()
            .filter_map(|p| {
                self.store
                    .project_dir_of(&p.workspace_id)
                    .map(|d| (p.workspace_id.clone(), d))
            })
            .collect();
        self.consume_judges(&dirs);
        let projects = self.store.all();
        let running_now = projects
            .iter()
            .filter(|p| p.enabled && p.status == "running")
            .count() as u32;
        let mut slots = self
            .scheduler
            .lock()
            .unwrap()
            .as_ref()
            .map(|s| s.max_concurrent_running)
            .unwrap_or(DEFAULT_MAX_CONCURRENT)
            .max(1)
            .saturating_sub(running_now);
        // 2026-12-28：**用户对话优先**——排在后台回报/任务结果之前拿槽位。此前回报在前，
        // 一条接一条的任务收尾轮番插队，用户的补充消息能被驳住十几分钟（I-067 实证）。
        // 同时：排队落盘 `pending-chats.json`（进程退出/重启不丢）
        let chats = std::mem::take(&mut *self.pending_chats.lock().unwrap());
        let mut still_chats = Vec::new();
        let mut touched_chats: Vec<String> = Vec::new();
        for c in chats {
            if !touched_chats.iter().any(|w| w == &c.workspace_id) {
                touched_chats.push(c.workspace_id.clone());
            }
            let Some(p) = self.store.get(&c.workspace_id) else {
                continue;
            };
            if !p.enabled || p.status == "running" || p.status == "paused" || slots == 0 {
                still_chats.push(c);
                continue;
            }
            slots -= 1;
            if let Err(e) = self.wake_with_attachments(
                host,
                &c.workspace_id,
                "chat",
                Some(&c.text),
                c.attachments.clone(),
            ) {
                crate::hlog!("[bbc-evolution] 项目 {} 排队对话起轮失败：{e}", p.name);
            }
        }
        self.pending_chats.lock().unwrap().extend(still_chats);
        for ws in &touched_chats {
            self.persist_pending_chats(ws);
        }
        // v3 A1：再消化后台回报——项目空闲（非 running）时起轻回合让助手读结论
        let reports: Vec<(String, Value)> =
            std::mem::take(&mut *self.pending_reports.lock().unwrap());
        let mut still_pending = Vec::new();
        for (ws, ev) in reports {
            let Some(p) = self.store.get(&ws) else {
                continue;
            };
            if !p.enabled || p.status == "running" || p.status == "paused" || slots == 0 {
                still_pending.push((ws, ev));
                continue;
            }
            slots -= 1;
            if let Err(e) = self.wake(host, &ws, "subagent_report", Some(&report_text(&ev))) {
                crate::hlog!("[bbc-evolution] 项目 {} 后台回报轻回合起失败：{e}", p.name);
            }
        }
        *self.pending_reports.lock().unwrap() = still_pending;
        // v5：worker 任务结果 / 定时汇报的轻回合（与子 agent 回报同一槽位与规则：项目空闲才起）
        let worker_reports = std::mem::take(&mut *self.pending_worker_reports.lock().unwrap());
        let mut still_worker = Vec::new();
        for rep in worker_reports {
            let ws = rep.ws_id.clone();
            let Some(p) = self.store.get(&ws) else {
                continue;
            };
            if !p.enabled || p.status == "running" || p.status == "paused" || slots == 0 {
                still_worker.push(rep);
                continue;
            }
            slots -= 1;
            // 定时汇报单独一个 trigger：轮记录里能区分「worker 收口」与「到点汇报」
            let trigger = if rep.followup_id.is_some() {
                "followup"
            } else {
                "subagent_report"
            };
            match self.wake(host, &ws, trigger, Some(&rep.text)) {
                Ok(_) => {
                    // §11：轻回合真起来了才算这条定时汇报已用掉（失败/排队中不标记）
                    if let Some(id) = rep.followup_id.as_deref() {
                        if let Some(dir) = self.store.project_dir_of(&ws) {
                            if let Err(e) = workers::mark_followup_fired(&dir, id) {
                                crate::hlog!("[bbc-evolution] 写 followups-fired.json 失败：{e}");
                            }
                        }
                    }
                }
                Err(e) => {
                    crate::hlog!("[bbc-evolution] 项目 {} 任务结果轻回合起失败：{e}", p.name);
                }
            }
        }
        self.pending_worker_reports
            .lock()
            .unwrap()
            .extend(still_worker);
        // 定夺排队：定夺到达时项目正跑着别的轮（wake 当场起不来）→ 本项目空闲后起 decision 轮
        let dec_wakes = std::mem::take(&mut *self.pending_decision_wakes.lock().unwrap());
        let mut still_dec = Vec::new();
        for dw in dec_wakes {
            let Some(p) = self.store.get(&dw.workspace_id) else {
                continue;
            };
            if !p.enabled || p.status == "running" || p.status == "paused" || slots == 0 {
                still_dec.push(dw);
                continue;
            }
            slots -= 1;
            if let Err(e) = self.wake(host, &dw.workspace_id, "decision", Some(&dw.text)) {
                crate::hlog!("[bbc-evolution] 项目 {} 排队定夺起轮失败：{e}", p.name);
            }
        }
        self.pending_decision_wakes
            .lock()
            .unwrap()
            .extend(still_dec);
        // D57 v8 §2/§4：事项收尾/卡住 → 队列里待发的「事项动态」→ 一条可见用户消息发给负责人
        self.pump_notices(host, &mut slots);
        let running = projects
            .iter()
            .filter(|p| p.enabled && p.status == "running")
            .count() as u32;
        let max_running = self
            .scheduler
            .lock()
            .unwrap()
            .as_ref()
            .map(|s| s.max_concurrent_running)
            .unwrap_or(DEFAULT_MAX_CONCURRENT)
            .max(1);
        let mut slots = max_running.saturating_sub(running);
        let mut queue = self
            .scheduler
            .lock()
            .unwrap()
            .as_ref()
            .map(|s| s.queue.clone())
            .unwrap_or_default();
        // 闸 1：到期项目先全部入队（按到期时间 FIFO），再按空位出队
        let mut due: Vec<(i64, String)> = projects
            .iter()
            .filter(|p| {
                p.enabled
                    && p.status == "sleeping"
                    && p.next_wakeup
                        .as_ref()
                        .and_then(|w| w.at)
                        .is_some_and(|at| at <= now)
            })
            .filter(|p| !queue.iter().any(|q| q == &p.workspace_id))
            .map(|p| {
                (
                    p.next_wakeup.as_ref().and_then(|w| w.at).unwrap_or(now),
                    p.workspace_id.clone(),
                )
            })
            .collect();
        due.sort_by_key(|(at, _)| *at);
        queue.extend(due.into_iter().map(|(_, id)| id));
        let mut woke = 0u32;
        // 宿主 workspace 清单（只在有待出队项目时拉一次；precheck ③ 用）
        let workspaces = if queue.is_empty() {
            vec![]
        } else {
            host.list_workspaces().unwrap_or_default()
        };
        while slots > 0 {
            let Some(next) = queue.first().cloned() else {
                break;
            };
            queue.remove(0);
            let Some(mut p) = self.store.get(&next) else {
                continue;
            };
            if !p.enabled || p.status != "sleeping" {
                continue;
            }
            // 闸 2：零模型 precheck——无成果、无文件变化、无用户活动且无决策定夺 → 跳过
            if self.cheap_precheck_skip(&p, now, last_opened_of(&p.workspace_id, &workspaces)) {
                self.skip_round(&p, now);
                continue;
            }
            // D57 v6 §4.2：重启后第一轮用 catchup（告诉负责人「上一轮被打断，接着做」）
            let catchup = p.catchup_pending.take();
            if catchup.is_some() {
                // 清掉要落盘：take() 发生在本地副本上，不写回的话下个 tick 又从盘里读到
                // catchupPending，一轮收口后又起一轮接续（实测 45 秒内连起 4 轮）
                let _ = self.store.put(p.clone());
            }
            let trigger = if p.initialized_at.is_none() {
                "init"
            } else if catchup.is_some() {
                "catchup"
            } else {
                "scheduled"
            };
            let catchup_text = catchup.as_ref().map(|rid| {
                format!(
                    "【接续】上一轮（{rid}）在应用重启/合盖时被打断，没跑完。\
                     先 project_snapshot 看现状（事项、任务、claims），接着把它做完：\
                     该查的已查过就不重查，该建的任务直接建，但不要从头再来。"
                )
            });
            let queued_ms = now - p.next_wakeup.as_ref().and_then(|w| w.at).unwrap_or(now);
            match self.wake(host, &p.workspace_id, trigger, catchup_text.as_deref()) {
                Ok(mut r) => {
                    if queued_ms > 0 {
                        r.queued_ms = queued_ms;
                        let _ = self.store.upsert_round(r);
                    }
                    slots -= 1;
                    woke += 1;
                }
                Err(_) => {
                    // wake 失败已把项目置 error，不占槽
                }
            }
        }
        // 仍排队的：记进 scheduler.json（重启重算，但列表可见）
        self.set_queue(queue);
        if woke > 0 {
            crate::hlog!(
                "[bbc-evolution] tick 唤醒 {woke} 个项目（running {running}/{max_running}）"
            );
        }
        // v3 D / v6 §3.4：巡检——到点先跑**无会话只读预筛**（executor probe），空则只
        // 写一行 patrol.quiet：不起会话、不进对话流、不占 lead 上下文
        if settled {
            self.start_due_patrols(host, &projects, now);
        }
        // v6 §3.4：消费预筛产出——有发现才叫 lead（bg 轮）
        self.consume_patrols(host, &projects, now);
        // v6 §3.3：事项到期（显式/停住/卡住）→ 合成一条【继续推进】叫 lead
        if settled {
            self.wake_due_cards(host, &projects, now, awake);
        }
        for p in projects
            .iter()
            .filter(|p| p.enabled && p.status == "running")
        {
            let started = self
                .store
                .round_by_id(&p.workspace_id, p.active_round_id.as_deref().unwrap_or(""))
                .map(|r| r.started_at)
                .unwrap_or(now);
            let budget_ms = if p.active_round_id.as_deref().is_some_and(|_| {
                self.store
                    .round_by_id(&p.workspace_id, p.active_round_id.as_deref().unwrap_or(""))
                    .is_some_and(|r| r.trigger == "implement")
            }) {
                p.budget.max_minutes_per_implement.max(1) as i64 * 60_000
            } else {
                p.budget.max_minutes_per_round.max(1) as i64 * 60_000
            };
            // v6 §4.2：预算用**清醒时长**——合盖两小时不该把在跑的一轮当超时杀掉
            let started_awake = if p.round_started_awake > 0 {
                p.round_started_awake
            } else {
                started
            };
            if self.awake.now_ms() - started_awake > budget_ms {
                crate::hlog!(
                    "[bbc-evolution] 项目 {} 本轮超过 {} 分钟预算，中断",
                    p.name,
                    p.budget.max_minutes_per_round
                );
                if let Some(sid) = p.active_session_id.clone() {
                    self.interrupt_reason
                        .lock()
                        .unwrap()
                        .insert(sid.clone(), TIMEOUT_REASON.into());
                    let _ = host.fire("session.interrupt", json!({ "sessionId": sid }));
                }
                // interrupt 不保证 RT 一定回 idle（会话可能已不在跑）：直接收口
                self.settle(&p.workspace_id);
            }
        }
        // v5：任务队列自动领取 + worker 执行管理（合约 §7；与上面轮调度互不干扰）
        let queued = self.worker_tick(host, awake, now);
        pending = pending
            || queued
            || !self.pending_reports.lock().unwrap().is_empty()
            || !self.pending_worker_reports.lock().unwrap().is_empty()
            || !self.pending_chats.lock().unwrap().is_empty()
            || !self.pending_task_judges.lock().unwrap().is_empty()
            || !self.pending_decision_wakes.lock().unwrap().is_empty()
            || !self.judge_pending.lock().unwrap().is_empty()
            || !self.probe_running.lock().unwrap().is_empty()
            || self.any_notice_pending();
        self.pending_work
            .store(pending, std::sync::atomic::Ordering::Relaxed);
    }

    /// v5：把一批任务结果登记成「待助手消化」（下一轮 tick 起轻回合）
    pub(crate) fn queue_worker_report(&self, ws_id: &str, text: String) {
        self.pending_worker_reports
            .lock()
            .unwrap()
            .push(workers::PendingWorkerReport {
                ws_id: ws_id.to_string(),
                text,
                followup_id: None,
            });
    }

    /// 2026-12-28：worker 任务结果 → 待判定（tick 里 `start_task_judge` 消化：零工具一次 chat）
    pub(crate) fn queue_task_judge(&self, ws_id: &str, issue_id: &str, text: &str) {
        self.pending_task_judges.lock().unwrap().push((
            ws_id.to_string(),
            issue_id.to_string(),
            text.to_string(),
        ));
        self.store.notify();
    }

    /// 把某项目的待发用户对话写回磁盘（`pending-chats.json`；空队列就删文件）
    fn persist_pending_chats(&self, ws_id: &str) {
        let Some(dir) = self.store.project_dir_of(ws_id) else {
            return;
        };
        let items: Vec<PendingChat> = self
            .pending_chats
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.workspace_id == ws_id)
            .cloned()
            .collect();
        let path = dir.join("pending-chats.json");
        if items.is_empty() {
            let _ = std::fs::remove_file(&path);
            return;
        }
        let Ok(raw) = serde_json::to_string_pretty(&items) else {
            return;
        };
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, raw).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }

    /// 登录/切用户后把落盘的待发对话读回来（重启不丢；同条去重）
    fn load_pending_chats(&self) {
        let mut loaded: Vec<PendingChat> = Vec::new();
        for p in self.store.all() {
            let Some(dir) = self.store.project_dir_of(&p.workspace_id) else {
                continue;
            };
            let Ok(raw) = std::fs::read_to_string(dir.join("pending-chats.json")) else {
                continue;
            };
            let Ok(items) = serde_json::from_str::<Vec<PendingChat>>(&raw) else {
                continue;
            };
            for mut c in items {
                c.workspace_id = p.workspace_id.clone();
                loaded.push(c);
            }
        }
        if loaded.is_empty() {
            return;
        }
        let mut q = self.pending_chats.lock().unwrap();
        for c in loaded {
            if !q
                .iter()
                .any(|x| x.workspace_id == c.workspace_id && x.at == c.at && x.text == c.text)
            {
                q.push(c);
            }
        }
    }

    /// v5：worker 在跑数量（供 tick 间隔与调试查看）
    pub(crate) fn set_workers_running(&self, n: usize) {
        self.workers_running
            .store(n, std::sync::atomic::Ordering::Relaxed);
    }

    /// D57 v8 §2/§4：把队列里待发的「事项动态」发出去——一条可见用户消息（上对话流）
    /// 发给负责人。D61（2026-12-29）：收尾/卡住那一轮必须把结论转述回对话（尾注义务），
    /// 里程碑一句话确认。
    /// 按项目串行：项目在跑/暂停就等；全局受 slots（maxConcurrentRunning）约束。
    /// 同一个项目一个 tick 最多发一条。
    pub(crate) fn pump_notices(&self, host: &AgentHost, slots: &mut u32) {
        if *slots == 0 {
            return;
        }
        let now = now_ms();
        for p in self.store.all() {
            if *slots == 0 {
                break;
            }
            if !p.enabled || p.status == "running" || p.status == "paused" {
                continue;
            }
            // 2026-12-30 用户口径（参照 Orca 完成通知 + 单助手会话适配）：助手 5 分钟
            // 内有轮活动（在跑或刚收口）就不插通知——让它先专心做一件事；通知在队里等
            let busy_recently = p
                .last_round
                .as_ref()
                .map(|lr| now.saturating_sub(lr.at) < 5 * 60_000)
                .unwrap_or(false);
            if busy_recently {
                continue;
            }
            let Some(dir) = self.store.project_dir_of(&p.workspace_id) else {
                continue;
            };
            let Some(item) = notify::next_pending(&dir, now) else {
                continue;
            };
            *slots -= 1;
            match self.wake(host, &p.workspace_id, &item.kind, Some(&item.text)) {
                Ok(r) => notify::mark_processing(&dir, &item.id, &r.id, now),
                Err(e) => {
                    crate::hlog!("[bbc-evolution] 项目 {} 事项动态起轮失败：{e}", p.name);
                    notify::retry_failed_by_id(&dir, &item.id, &e, now);
                }
            }
        }
    }

    /// D57 v8：还有待发的事项动态吗（tick 的 pending_work 判据）
    fn any_notice_pending(&self) -> bool {
        self.store.all().iter().any(|p| {
            p.enabled
                && self
                    .store
                    .project_dir_of(&p.workspace_id)
                    .is_some_and(|d| notify::has_pending(&d))
        })
    }

    fn set_queue(&self, queue: Vec<String>) {
        let mut guard = self.scheduler.lock().unwrap();
        let root = self.store.user_dir();
        let cfg = guard.get_or_insert_with(|| {
            root.as_deref()
                .map(SchedulerConfig::load)
                .unwrap_or_else(|| SchedulerConfig {
                    max_concurrent_running: DEFAULT_MAX_CONCURRENT,
                    ..Default::default()
                })
        });
        cfg.queue = queue;
        if let Some(root) = root {
            let _ = cfg.save(&root);
        }
    }

    /// v2 §3.1 闸 2：零模型 precheck。四条全满足 → 跳过本轮（不起会话）：
    /// ① 上轮无可见成果 ② 项目目录近 after_seconds 无文件 mtime 变化
    /// ③ 本项目近 24h 无用户会话活动 ④ 无 pending 决策被定夺（waiting_event 不会进 sleeping，天然满足；
    /// 这里只排除「上轮 trigger=decision」的情形）
    /// init 轮 / 恢复轮 / 上轮 blocked/failed 不跳（必须真跑一次重建状态）
    /// `last_opened`：宿主 workspace 清单里本项目的 last_opened_at（ms；None=查不到，不跳）
    fn cheap_precheck_skip(
        &self,
        p: &EvolutionProject,
        now: i64,
        last_opened: Option<i64>,
    ) -> bool {
        if p.initialized_at.is_none() {
            return false;
        }
        let Some(last) = p.last_round.as_ref() else {
            return false;
        };
        if matches!(last.outcome.as_str(), "blocked" | "failed") {
            return false;
        }
        if p.no_visible_outcome_streak == 0 {
            return false;
        }
        let window_ms = p
            .next_wakeup
            .as_ref()
            .and_then(|w| w.after_seconds)
            .unwrap_or(3600)
            .max(60)
            * 1000;
        // ② 项目目录变化（只扫顶层 + 一层子目录的 mtime，排除 .git/node_modules/target/dist；
        //    大仓库不递归——这是粗判，精确遍历放 V2）
        let since = now - window_ms;
        if project_tree_changed(Path::new(&p.workspace_path), since) {
            return false;
        }
        // ③ 用户近 24h 在本项目有会话活动
        if let Some(at) = last_opened {
            if at > 0 && now - at < 24 * 3_600_000 {
                return false;
            }
        } else {
            return false;
        }
        true
    }

    /// precheck 跳过：不起会话，记一条 skipped 轮，休眠延长一个原 after，连续 3 次翻倍
    fn skip_round(&self, p: &EvolutionProject, now: i64) {
        let mut p = p.clone();
        let after = p
            .next_wakeup
            .as_ref()
            .and_then(|w| w.after_seconds)
            .unwrap_or(3600)
            .max(60);
        p.precheck_skip_streak = p.precheck_skip_streak.saturating_add(1);
        let mut secs = after;
        if p.precheck_skip_streak >= PRECHECK_SKIP_BACKOFF_AT {
            secs = secs.saturating_mul(
                1 << (p.precheck_skip_streak - PRECHECK_SKIP_BACKOFF_AT + 1).min(6),
            );
        }
        let at = (now + secs * 1000).min(now + BACKOFF_CAP_MS);
        let round = RoundRecord {
            id: new_id("er"),
            project_id: p.workspace_id.clone(),
            trigger: "precheck".into(),
            started_at: now,
            finished_at: Some(now),
            outcome: Some("skipped".into()),
            summary: "项目无变化、上轮无成果、无用户活动：零模型预检跳过本轮".into(),
            reason: format!("连续第 {} 次", p.precheck_skip_streak),
            session_id: String::new(),
            finished: true,
            sleep_cut: false,
            next_wakeup: None,
            agents: vec![],
            visible_outcome: false,
            new_opportunities: 0,
            queued_ms: 0,
            tokens_in: 0,
            tokens_out: 0,
        };
        let _ = self.store.upsert_round(round.clone());
        p.status = "sleeping".into();
        p.next_wakeup = Some(NextWakeup {
            mode: "after".into(),
            at: Some(at),
            after_seconds: Some(secs),
            reason: "预检跳过：无变化".into(),
            focus: String::new(),
            decision_ids: vec![],
        });
        p.updated_at = now;
        let _ = self.store.put(p.clone());
        self.emit(
            "round_finished",
            json!({ "projectId": p.workspace_id, "round": round }),
        );
        self.project_changed(&p);
    }

    fn emit(&self, kind: &str, payload: Value) {
        (self.emit_sink)(kind, payload);
    }

    fn project_changed(&self, p: &EvolutionProject) {
        // D62：事件载荷与 evolution_list 同形（契约 §4）——补 issueStats 聚合与状态归一，
        // 前端 upsert 后「需要决定/事项运行」chips 与角标不陈旧（载荷缺这两个键会把
        // 旧值留在 store 里：attention 归零后角标不掉）
        let mut project = serde_json::to_value(p).unwrap_or(Value::Null);
        if let Some(obj) = project.as_object_mut() {
            if obj.get("status").and_then(|s| s.as_str()) == Some("") {
                obj.insert("status".into(), json!("disabled"));
            }
            obj.insert("issueStats".into(), self.issue_stats(&p.workspace_id));
        }
        self.emit(
            "project_changed",
            json!({ "projectId": p.workspace_id, "project": project }),
        );
    }

    /// 开启项目：写配置 → status=initializing → 立即起首轮（trigger=init）。
    /// 项目未登记（project.json 不存在）时按 workspace 行新建
    #[allow(clippy::too_many_arguments)]
    pub fn enable(
        &self,
        host: &AgentHost,
        workspace_id: &str,
        vision: Option<String>,
        tendency: Option<u32>,
        mode: Option<String>,
        external_research: Option<bool>,
        session_history: Option<bool>,
    ) -> Result<EvolutionProject, String> {
        let now = now_ms();
        let mut p = match self.store.get(workspace_id) {
            Some(p) => p,
            None => {
                let ws = self.find_workspace(host, workspace_id)?;
                let p = EvolutionProject::new(
                    ws["id"].as_str().unwrap_or(workspace_id),
                    ws["path"].as_str().unwrap_or(""),
                    ws["name"].as_str().unwrap_or(workspace_id),
                    now,
                );
                p
            }
        };
        if let Some(v) = vision {
            p.vision = v.trim().to_string();
        }
        if let Some(t) = tendency {
            p.tendency = t.clamp(1, 5);
        }
        if let Some(m) = mode {
            p.mode = validate_mode(&m)?;
        }
        if let Some(e) = external_research {
            p.scope.external_research = e;
        }
        if let Some(s) = session_history {
            p.scope.session_history = s;
        }
        p.enabled = true;
        p.enabled_at = Some(now);
        if p.status == "disabled" || p.status == "paused" || p.status == "error" {
            p.status = "initializing".into();
        }
        p.updated_at = now;
        // 目录随 enable 创建（RT 工具按 ws-id 定位目录；不存在时 evolution_* 拒绝）
        if let Some(dir) = self.store.project_dir_of(&p.workspace_id) {
            let _ = std::fs::create_dir_all(&dir);
        }
        self.store.put(p.clone())?;
        self.project_changed(&p);
        let trigger = if p.initialized_at.is_none() {
            "init"
        } else {
            "manual"
        };
        self.wake(host, &p.workspace_id, trigger, None)?;
        Ok(self.store.get(&p.workspace_id).unwrap_or(p))
    }

    fn find_workspace(&self, host: &AgentHost, workspace_id: &str) -> Result<Value, String> {
        host.list_workspaces()?
            .into_iter()
            .find(|w| w["id"].as_str() == Some(workspace_id))
            .ok_or_else(|| format!("项目 {workspace_id} 未登记"))
    }

    /// 关闭：停进行中会话、清 nextWakeup、enabled=false,status=disabled
    pub fn disable(
        &self,
        host: &AgentHost,
        workspace_id: &str,
    ) -> Result<EvolutionProject, String> {
        let mut p = self
            .store
            .get(workspace_id)
            .ok_or_else(|| "项目未开启进化".to_string())?;
        if p.status == "running" {
            if let Some(sid) = p.active_session_id.clone() {
                self.interrupt_reason
                    .lock()
                    .unwrap()
                    .insert(sid.clone(), "用户关闭了赛博包工头".into());
                let _ = host.fire("session.interrupt", json!({ "sessionId": sid }));
            }
            self.settle(workspace_id);
            p = self.store.get(workspace_id).unwrap_or(p);
        }
        p.enabled = false;
        p.status = "disabled".into();
        p.next_wakeup = None;
        p.updated_at = now_ms();
        self.store.put(p.clone())?;
        self.project_changed(&p);
        Ok(p)
    }

    /// 改设置；vision 变化且项目开启中（非 running）→ 触发一轮（trigger=goal）
    #[allow(clippy::too_many_arguments)]
    pub fn update_settings(
        &self,
        host: &AgentHost,
        workspace_id: &str,
        vision: Option<String>,
        tendency: Option<u32>,
        mode: Option<String>,
        model: Option<Option<String>>,
        model_pool: Option<ModelPool>,
        external_research: Option<bool>,
        session_history: Option<bool>,
        max_new_opportunities_per_round: Option<Option<u32>>,
        patrol_every_minutes: Option<u32>,
    ) -> Result<EvolutionProject, String> {
        let mut p = self
            .store
            .get(workspace_id)
            .ok_or_else(|| "项目未开启进化".to_string())?;
        let mut vision_changed = false;
        if let Some(v) = vision {
            let v = v.trim().to_string();
            vision_changed = v != p.vision;
            p.vision = v;
        }
        if let Some(t) = tendency {
            p.tendency = t.clamp(1, 5);
        }
        if let Some(m) = mode {
            p.mode = validate_mode(&m)?;
        }
        // 三态：Some(None)=显式 null → 清空回默认模型；Some(Some(s))=设置
        if let Some(m) = model {
            p.model = match m {
                Some(s) => normalize_model(&s)?,
                None => None,
            };
        }
        // v4 §2.1：四档执行模型池——逐档形态宽松校验（空串=跟随会话模型）
        if let Some(pool) = model_pool {
            p.model_pool = ModelPool {
                strong: normalize_model(&pool.strong)?.unwrap_or_default(),
                balanced: normalize_model(&pool.balanced)?.unwrap_or_default(),
                fast: normalize_model(&pool.fast)?.unwrap_or_default(),
                review: normalize_model(&pool.review)?.unwrap_or_default(),
            };
        }
        if let Some(e) = external_research {
            p.scope.external_research = e;
        }
        if let Some(s) = session_history {
            p.scope.session_history = s;
        }
        // v2：预算覆盖——Some(Some(n)) 设覆盖，Some(None) 恢复按倾向推导，None 不动
        if let Some(o) = max_new_opportunities_per_round {
            if o.is_some_and(|n| n > 20) {
                return Err("每轮新机会上限不能超过 20".into());
            }
            p.budget.max_new_opportunities_per_round = o;
        }
        if let Some(m) = patrol_every_minutes {
            if !(store::PATROL_MIN_MINUTES..=store::PATROL_MAX_MINUTES).contains(&m) {
                return Err(format!(
                    "巡检间隔须在 {}–{} 分钟",
                    store::PATROL_MIN_MINUTES,
                    store::PATROL_MAX_MINUTES
                ));
            }
            p.patrol_every_minutes = m;
        }
        p.updated_at = now_ms();
        self.store.put(p.clone())?;
        self.project_changed(&p);
        if vision_changed && p.enabled && p.status != "running" {
            self.wake(host, workspace_id, "goal", None)?;
            return Ok(self.store.get(workspace_id).unwrap_or(p));
        }
        Ok(p)
    }

    pub fn pause(&self, host: &AgentHost, workspace_id: &str) -> Result<EvolutionProject, String> {
        let mut p = self
            .store
            .get(workspace_id)
            .ok_or_else(|| "项目未开启进化".to_string())?;
        if p.status == "running" {
            if let Some(sid) = p.active_session_id.clone() {
                self.interrupt_reason
                    .lock()
                    .unwrap()
                    .insert(sid.clone(), "用户暂停了赛博包工头".into());
                let _ = host.fire("session.interrupt", json!({ "sessionId": sid }));
            }
            self.settle(workspace_id);
            p = self.store.get(workspace_id).unwrap_or(p);
        }
        p.status = "paused".into();
        p.next_wakeup = None;
        p.updated_at = now_ms();
        self.store.put(p.clone())?;
        self.project_changed(&p);
        Ok(p)
    }

    /// 恢复：安排 5 分钟后唤醒
    pub fn resume(&self, workspace_id: &str) -> Result<EvolutionProject, String> {
        let mut p = self
            .store
            .get(workspace_id)
            .ok_or_else(|| "项目未开启进化".to_string())?;
        if !p.enabled {
            return Err("项目已关闭进化，请先开启".into());
        }
        let now = now_ms();
        p.status = "sleeping".into();
        p.next_wakeup = Some(NextWakeup {
            mode: "at".into(),
            at: Some(now + RESUME_DELAY_MS),
            after_seconds: Some(RESUME_DELAY_MS / 1000),
            reason: "用户恢复进化，5 分钟后开始".into(),
            focus: String::new(),
            decision_ids: vec![],
        });
        p.updated_at = now;
        self.store.put(p.clone())?;
        self.store.notify();
        self.project_changed(&p);
        Ok(p)
    }

    pub fn wake_now(&self, host: &AgentHost, workspace_id: &str) -> Result<RoundRecord, String> {
        let p = self
            .store
            .get(workspace_id)
            .ok_or_else(|| "项目未开启进化".to_string())?;
        if p.status == "running" {
            return Err("本轮进行中，不能重复唤醒".into());
        }
        if !p.enabled {
            return Err("项目已关闭进化，请先开启".into());
        }
        self.wake(host, workspace_id, "manual", None)
    }

    /// 用户改下次唤醒时间（≥now+60s，≤30 天）；只对 sleeping/waiting_event 项目有意义
    pub fn set_wakeup_at(&self, workspace_id: &str, at: i64) -> Result<EvolutionProject, String> {
        let mut p = self
            .store
            .get(workspace_id)
            .ok_or_else(|| "项目未开启进化".to_string())?;
        let now = now_ms();
        if !(now + WAKE_MIN_MS..=now + WAKE_MAX_MS).contains(&at) {
            return Err("唤醒时间须在 1 分钟后到 30 天内".into());
        }
        if p.status == "running" {
            return Err("本轮进行中，收口后再修改下次唤醒".into());
        }
        if !p.enabled {
            return Err("项目已关闭进化，请先开启".into());
        }
        p.status = "sleeping".into();
        let prev = p.next_wakeup.take();
        p.next_wakeup = Some(NextWakeup {
            mode: "at".into(),
            at: Some(at),
            after_seconds: None,
            reason: "用户指定".into(),
            focus: prev.map(|w| w.focus).unwrap_or_default(),
            decision_ids: vec![],
        });
        p.updated_at = now;
        self.store.put(p.clone())?;
        self.store.notify();
        self.project_changed(&p);
        Ok(p)
    }

    /// 唤醒：activeRoundId 非空则拒；起会话 → 落 RoundRecord（finished:false）→
    /// status=running → 发首条 user.message（source=external，D56 无人值守）
    pub fn wake(
        &self,
        host: &AgentHost,
        workspace_id: &str,
        trigger: &str,
        user_text: Option<&str>,
    ) -> Result<RoundRecord, String> {
        self.wake_with_attachments(host, workspace_id, trigger, user_text, Vec::new())
    }

    /// 带附件的唤醒（用户对话轮：附件随首条消息送出）
    pub fn wake_with_attachments(
        &self,
        host: &AgentHost,
        workspace_id: &str,
        trigger: &str,
        user_text: Option<&str>,
        attachments: Vec<Value>,
    ) -> Result<RoundRecord, String> {
        let mut p = self
            .store
            .get(workspace_id)
            .ok_or_else(|| "项目未开启进化".to_string())?;
        if p.active_round_id.is_some() || p.status == "running" {
            return Err("本轮进行中，不能重复唤醒".into());
        }
        if !p.enabled {
            return Err("项目已关闭进化，请先开启".into());
        }
        if p.workspace_path.trim().is_empty() {
            return Err("项目未关联工作目录".into());
        }
        let now = now_ms();
        let round_no = self.store.rounds_of(workspace_id).len().saturating_add(1);
        let round = RoundRecord {
            id: new_id("er"),
            project_id: workspace_id.to_string(),
            trigger: trigger.to_string(),
            started_at: now,
            session_id: String::new(),
            ..Default::default()
        };
        // v2：记轮开始时的项目文档快照（settle 算「文档实质变更」用）
        self.doc_snapshot.lock().unwrap().insert(
            workspace_id.to_string(),
            self.store.read_docs_snapshot(workspace_id),
        );
        let title = format!("[进化] {}", p.name);
        // v3 A1 常驻会话：项目已有活跃会话则复用（上下文跨轮累积，压缩照常），
        // 否则新建；值守按回合（D56）：首条 user.message 带 source=external；origin=evolution
        // 让 RT 判定 Scene::Evolution（工具面剔除写工具）
        let reused = reusable_resident(&p, trigger);
        // 2026-12-28（P2-9）：后台会话用模型池的「快档」（配了才用）；用户对话会话跟随 p.model
        let session_model: Option<String> =
            if !is_chat_session_trigger(trigger) && !p.model_pool.fast.trim().is_empty() {
                Some(p.model_pool.fast.trim().to_string())
            } else {
                p.model.clone()
            };
        let sid = match reused {
            Some(sid) => sid,
            None => host
                .start_session(
                    &p.workspace_path,
                    &p.mode,
                    session_model.as_deref(),
                    Some(&title),
                    Some(match trigger {
                        "implement" => "evolution-implement",
                        // v5：项目助手就是 ProjectLead（工具面只有 project_* + ask_user）；
                        // 巡检 / 定时汇报 / 后台回报 / 对话 / 定时轮全走它
                        _ => "project-lead",
                    }),
                    None,
                    None,
                )
                .inspect_err(|e| {
                    let mut r = round.clone();
                    r.finished = true;
                    r.finished_at = Some(now);
                    r.outcome = Some("failed".into());
                    r.reason = e.clone();
                    let _ = self.store.upsert_round(r);
                    // v6 §4.3：出错自愈（退避重试，连续 10 次才 pause）
                    let mut p2 = p.clone();
                    p2.resident_session_id = None;
                    p2.bg_session_id = None;
                    p2.active_round_id = None;
                    p2.active_session_id = None;
                    self.fail_project(&mut p2, e, now);
                    let _ = self.store.put(p2.clone());
                    self.project_changed(&p2);
                })?,
        };
        // 先落库再发消息：RT 可能在 user.message 回执前就发 session.state
        p.status = "running".into();
        p.active_round_id = Some(round.id.clone());
        p.active_session_id = Some(sid.clone());
        // v3 A1：常驻会话只记协调者的；实施轮是独立会话（工具面不同），不覆盖
        // 2026-12-28：拆成两个会话——用户对话（chat + 事项动态可见轮）记 residentSessionId，
        // 其余后台轮记 bgSessionId（不再和用户对话抢同一个会话/轮次槽）
        if trigger != "implement" {
            if is_chat_session_trigger(trigger) {
                p.resident_session_id = Some(sid.clone());
            } else {
                p.bg_session_id = Some(sid.clone());
            }
            // v5：记下这是 lead 场景的会话（复用时据此判断能不能用）
            p.lead_session = true;
        }
        // v3 A2：轻回合保留原 nextWakeup（settle 时恢复）
        p.next_wakeup_before_light = if LIGHT_TRIGGERS.contains(&trigger) && trigger != "catchup" {
            p.next_wakeup.take()
        } else {
            None
        };
        p.next_wakeup = None;
        p.updated_at = now;
        // v6 §4.2：记下本轮开始时的睡眠计数（收口时比较→ sleep_cut）与清醒时刻（看门狗用）
        p.round_sleeps = self.awake.sleeps();
        p.round_started_awake = self.awake.now_ms();
        p.error_streak = 0;
        p.next_retry_at = None;
        self.sessions
            .lock()
            .unwrap()
            .insert(sid.clone(), workspace_id.to_string());
        let _ = self.store.put(p.clone());
        let mut r = round;
        r.session_id = sid.clone();
        let _ = self.store.upsert_round(r.clone());
        self.emit(
            "round_started",
            json!({ "projectId": workspace_id, "round": r }),
        );
        self.project_changed(&p);

        let text = first_message(
            trigger,
            round_no,
            user_text,
            &p.name,
            &p.vision,
            p.budget.max_minutes_per_round,
            p.budget.max_pending_decisions,
            p.initialized_at.is_some(),
            p.patrol_every_minutes.max(1),
        );
        // v5 §5：统一全局模型——首条消息不再注入按任务选模型的清单
        // D57 v6 §2.2：除用户对话（chat）外一律后台回合——`bg=true` 让 `user.text`
        // 带标记，历史投影跳过、前端整轮不渲染（用户看不到巡检/到期/回报轮）
        // D57 v6 §2.2：除用户对话（chat）与事项动态（v8 §4：那条消息就得让用户看见）外一律后台回合
        let bg = trigger != "chat" && !notify::NOTICE_TRIGGERS.contains(&trigger);
        let rep = match host.request(
            "user.message",
            json!({ "sessionId": sid, "text": text, "attachments": attachments, "thinking": Value::Null, "source": "external", "bg": bg }),
        ) {
            Ok(rep) => rep,
            Err(e) => {
                self.sessions.lock().unwrap().remove(&sid);
                let _ = host.fire("session.end", json!({ "sessionId": sid, "reason": "normal" }));
                let mut r2 = r.clone();
                r2.finished = true;
                r2.finished_at = Some(now_ms());
                r2.outcome = Some("failed".into());
                r2.reason = e.clone();
                let _ = self.store.upsert_round(r2.clone());
                p.active_round_id = None;
                p.active_session_id = None;
                p.resident_session_id = None;
                p.bg_session_id = None;
                p.updated_at = now_ms();
                self.fail_project(&mut p, &e, now_ms());
                let _ = self.store.put(p.clone());
                self.emit("round_finished", json!({ "projectId": workspace_id, "round": r2 }));
                self.project_changed(&self.store.get(workspace_id).unwrap_or_default());
                return Err(e);
            }
        };
        if rep["type"] == "error" {
            let msg = format!(
                "消息被拒：{}",
                rep["message"].as_str().unwrap_or("runtime error")
            );
            self.sessions.lock().unwrap().remove(&sid);
            let _ = host.fire(
                "session.end",
                json!({ "sessionId": sid, "reason": "normal" }),
            );
            let mut r2 = r;
            r2.finished = true;
            r2.finished_at = Some(now_ms());
            r2.outcome = Some("failed".into());
            r2.reason = msg.clone();
            let _ = self.store.upsert_round(r2.clone());
            p.active_round_id = None;
            p.active_session_id = None;
            p.resident_session_id = None;
            p.bg_session_id = None;
            p.updated_at = now_ms();
            self.fail_project(&mut p, &msg, now);
            let _ = self.store.put(p.clone());
            self.emit(
                "round_finished",
                json!({ "projectId": workspace_id, "round": r2 }),
            );
            self.project_changed(&p);
            return Err(msg);
        }
        Ok(r)
    }

    /// D57 v6 §4.3：出错自愈——按错因分类退避重试，连续 10 次才自动 pause。
    /// 401/403（凭据失效）不重试直接 pause；429 等 15 分钟；其余 5min×连败，封顶 1h。
    /// 状态从 error 改成 sleeping + nextWakeup（error 曾是死状态，只能人工 enable）
    fn fail_project(&self, p: &mut store::EvolutionProject, reason: &str, now: i64) {
        p.error_streak = p.error_streak.saturating_add(1);
        p.last_error = truncate_chars(reason, 300);
        let fatal = reason.contains("401")
            || reason.contains("403")
            || reason.to_ascii_lowercase().contains("unauthorized")
            || reason.contains("凭据")
            || reason.contains("未配置供应商")
            || reason.contains("8013");
        if fatal || p.error_streak >= ERROR_PAUSE_AT {
            p.status = "paused".into();
            p.next_wakeup = None;
            p.next_retry_at = None;
            let msg = if fatal {
                format!("模型凭据/供应商不可用，已暂停进化：{reason}")
            } else {
                format!("连续 {} 次失败，已暂停进化，先看一下日志", p.error_streak)
            };
            self.emit(
                "project_paused",
                json!({ "projectId": p.workspace_id, "reason": msg }),
            );
            crate::hlog!("[bbc-evolution] 项目 {} {msg}", p.name);
            return;
        }
        let backoff_ms = if reason.contains("429") {
            15 * 60_000
        } else {
            (5 * 60_000 * p.error_streak as i64).min(60 * 60_000)
        };
        p.status = "sleeping".into();
        p.next_retry_at = Some(now + backoff_ms);
        p.next_wakeup = Some(store::NextWakeup {
            mode: "at".into(),
            at: Some(now + backoff_ms),
            after_seconds: Some(backoff_ms / 1000),
            reason: format!("第 {} 次出错，{} 分钟后重试", p.error_streak, backoff_ms / 60_000),
            focus: String::new(),
            decision_ids: vec![],
        });
    }

    /// v2 §2.5：本轮是否有用户可见成果（任一成立）——提案进 final / 决策建卡 / 机会升提案 /
    /// 文档实质变更。被中断（超时/取消/切换）的轮恒 false。
    fn visible_outcome_of(
        &self,
        ws: &str,
        r: &RoundRecord,
        state: &store::State,
        interrupt: Option<&str>,
    ) -> bool {
        if interrupt.is_some() {
            return false;
        }
        let since = r.started_at;
        // v5.1：lead 写的是 issues.json（事项/任务）与项目文档，不是 v1~v4 的机会/提案——
        // 本轮里有事项被创建或推进就是可见成果
        if let Some(dir) = self.store.project_dir_of(ws) {
            let touched = workers::read_issues(&dir).iter().any(|i| {
                let u = i["updatedAt"].as_i64().unwrap_or(0);
                let created = i["createdAt"].as_i64().unwrap_or(0);
                u >= since || created >= since
            });
            if touched {
                return true;
            }
        }
        if state
            .proposals
            .iter()
            .any(|p| p.status == "final" && p.updated_at >= since)
        {
            return true;
        }
        if state.proposals.iter().any(|p| p.created_at >= since) {
            return true;
        }
        if self
            .store
            .list_decisions(ws)
            .iter()
            .any(|d| d.created_at >= since)
        {
            return true;
        }
        let before = self.doc_snapshot.lock().unwrap().get(ws).cloned();
        let after = self.store.read_docs_snapshot(ws);
        let Some(before) = before else {
            return false;
        };
        ["OVERVIEW.md", "CAPABILITIES.md", "ROADMAP.md"]
            .iter()
            .any(|name| {
                let a = before.get(*name).map(String::as_str).unwrap_or("");
                let b = after.get(*name).map(String::as_str).unwrap_or("");
                diff_lines(a, b) >= DOC_SUBSTANTIAL_DIFF_LINES
            })
    }

    /// 收口：读 state.json.roundEnd（at ≥ round.startedAt 才算本轮）；无 → blocked。
    /// 有 → lastRound、noActionStreak、nextWakeup 绝对化、waiting_event 登记 decisionIds。
    /// 写 rounds 行、刷新 attention、emit round_finished + project_changed
    pub fn settle(&self, workspace_id: &str) {
        let Some(mut p) = self.store.get(workspace_id) else {
            return;
        };
        let Some(round_id) = p.active_round_id.clone() else {
            return;
        };
        let Some(mut r) = self.store.round_by_id(workspace_id, &round_id) else {
            return;
        };
        if r.finished {
            return;
        }
        // 存盘时间戳（round.startedAt / nextWakeup.at）统一用墙钟：与 issues/claims 里的
        // 更新时间、文件 mtime、界面展示同源；「多久了」类判断用清醒时钟（round_started_awake）
        let now = now_ms();
        let sid = p.active_session_id.clone();
        // v6 §4.2：本轮是否被合盖截断（开轮后判过睡）——不算失败、不退避，醒后补跑
        let sleep_cut = self.awake.sleeps() > p.round_sleeps;
        r.sleep_cut = sleep_cut;
        let interrupt = sid
            .as_ref()
            .and_then(|s| self.interrupt_reason.lock().unwrap().remove(s));
        let state = self.store.read_state(workspace_id);
        let round_end = state.round_end.clone().filter(|re| {
            re.at >= r.started_at
                && !matches!(
                    interrupt.as_deref(),
                    Some(TIMEOUT_REASON) | Some(CANCEL_REASON) | Some(SWITCH_REASON)
                )
        });
        // v2 §2.5：可见成果由壳算（不信任模型 outcome）。init 轮恒 true（写了认知文档）
        let visible = if r.trigger == "init" {
            true
        } else {
            self.visible_outcome_of(workspace_id, &r, &state, interrupt.as_deref())
        };
        r.visible_outcome = visible;
        r.new_opportunities = state
            .opportunities
            .iter()
            .filter(|o| o.origin_round.as_deref() == Some(r.id.as_str()))
            .count() as u32;
        // v5.1：项目助手（lead 场景）没有 evolution_finish_round——它的每一轮都是
        // 「模型说完了就完了」，不走 v1~v4 的 round_end 收口。以前 lead 轮落到下面
        // round_end=None 分支被标 blocked 一小时重试，是新旧协议没切干净。
        // chat / patrol / report / followup 保留原唤醒；scheduled / manual / decision /
        // goal / init 这些「完整轮」按可见成果退避（v2 §3.4 同口径），由壳定时间——
        // lead 没有 next_wakeup 工具，自主节奏由壳代管
        if p.lead_session && r.trigger != "implement" {
            if r.trigger == "init" && p.initialized_at.is_none() {
                p.initialized_at = Some(now);
            }
            if LIGHT_TRIGGERS.contains(&r.trigger.as_str()) && r.trigger != "catchup" {
                r.outcome = Some(if r.trigger == "patrol" { "patrol" } else { "report" }.into());
                r.visible_outcome = true;
                let restore = p
                    .next_wakeup_before_light
                    .as_ref()
                    .is_some_and(|w| w.mode == "on_decision");
                p.status = if restore { "waiting_event" } else { "sleeping" }.into();
                p.next_wakeup = p.next_wakeup_before_light.take();
            } else {
                // 完整轮（chat 首次起轮 / scheduled / manual / decision / goal / init）：
                // 可见成果 → 按基础间隔；无成果 → 连续计数退避（复用 v2 §3.4 的 ×streak 封顶）
                // v6 §4.2：被合盖截断的轮不算失败（不计 streak），醒后 1 分钟补跑一次
                if sleep_cut {
                    p.status = "sleeping".into();
                    p.next_wakeup = Some(NextWakeup {
                        mode: "at".into(),
                        at: Some(now + WAKE_MIN_MS),
                        after_seconds: Some(WAKE_MIN_MS / 1000),
                        reason: "合盖打断了这一轮，醒来接着做".into(),
                        focus: String::new(),
                        decision_ids: vec![],
                    });
                } else {
                    p.no_visible_outcome_streak = if visible {
                        0
                    } else {
                        p.no_visible_outcome_streak.saturating_add(1)
                    };
                    let base_ms = p.budget.max_minutes_per_round.max(1) as i64 * 60_000;
                    let mut ms = (base_ms * 3).max(WAKE_MIN_MS);
                    if p.no_visible_outcome_streak >= 2 {
                        ms = ms.saturating_mul(p.no_visible_outcome_streak as i64);
                    }
                    let at = (now + ms).min(now + BACKOFF_CAP_MS);
                    let summary = r.summary.clone();
                    p.last_round = Some(LastRound {
                        at: now,
                        outcome: if visible { "progress" } else { "no_action" }.into(),
                        summary: truncate_chars(&summary, 400),
                        session_id: sid.clone().unwrap_or_default(),
                    });
                    p.status = "sleeping".into();
                    p.next_wakeup = Some(NextWakeup {
                        mode: "at".into(),
                        at: Some(at),
                        after_seconds: Some(ms / 1000),
                        reason: if visible {
                            "有进展，按计划再看".into()
                        } else {
                            "本轮无可见成果，稍后再看".into()
                        },
                        focus: String::new(),
                        decision_ids: vec![],
                    });
                }
            }
            r.finished = true;
            r.finished_at = Some(now);
            r.reason = interrupt.clone().unwrap_or_default();
            // D57 v7 §问人：盘上有待用户定夺的决策卡（project_decision_request 建的）→
            // 不排定时唤醒，改成 waiting_event + on_decision 登记——用户定夺时
            // evolution_decide 即叫醒（should_wake_on_decision）；否则按上面的时间醒。
            let pending_ids: Vec<String> = self
                .store
                .list_decisions(workspace_id)
                .iter()
                .filter(|d| d.status == "pending")
                .map(|d| d.id.clone())
                .collect();
            if !pending_ids.is_empty() {
                p.status = "waiting_event".into();
                p.next_wakeup = Some(NextWakeup {
                    mode: "on_decision".into(),
                    at: None,
                    after_seconds: None,
                    reason: "等你定夺决策".into(),
                    focus: String::new(),
                    decision_ids: pending_ids,
                });
            }
            p.active_round_id = None;
            p.active_session_id = None;
            p.updated_at = now;
            if let Some(s) = sid.as_ref() {
                self.sessions.lock().unwrap().remove(s);
            }
            let _ = self.store.put(p.clone());
            let _ = self.store.upsert_round(r.clone());
            // D57 v8 §3：事项动态那一轮收口了——正常完成 → done；被中断/超时 → 退回重试
            if notify::NOTICE_TRIGGERS.contains(&r.trigger.as_str()) {
                if let Some(dir) = self.store.project_dir_of(workspace_id) {
                    match interrupt.as_deref() {
                        Some(why) => notify::retry_failed_by_round(&dir, &r.id, why, now),
                        None => notify::done_by_round(&dir, &r.id, now),
                    }
                }
            }
            self.doc_snapshot.lock().unwrap().remove(workspace_id);
            self.emit(
                "round_finished",
                json!({ "projectId": workspace_id, "round": r }),
            );
            self.project_changed(&p);
            self.store.notify();
            return;
        }
        // v3 A2：轻回合（后台回报/巡检）——不要求 finish_round、不计退避、保留原 nextWakeup
        // 2026-12-25：catchup 不算轻回合——它的“原 nextWakeup”是重启时那条补跑定时（已过期），
        // 恢复它就等于立即又到期 → 接续轮收口后马上再起一轮。接续轮按完整轮排下次唤醒。
        if LIGHT_TRIGGERS.contains(&r.trigger.as_str()) && r.trigger != "catchup" {
            let outcome = if r.trigger == "patrol" {
                "patrol"
            } else {
                "report"
            };
            r.outcome = Some(outcome.into());
            r.visible_outcome = true;
            r.finished = true;
            r.finished_at = Some(now);
            r.reason = interrupt.clone().unwrap_or_default();
            let restore = p
                .next_wakeup_before_light
                .as_ref()
                .is_some_and(|w| w.mode == "on_decision");
            p.status = if restore { "waiting_event" } else { "sleeping" }.into();
            p.next_wakeup = p.next_wakeup_before_light.take();
            p.active_round_id = None;
            p.active_session_id = None;
            p.updated_at = now;
            // 轻回合不动 no_visible_outcome_streak；也不碰 lastRound（那是完整轮的结论）
            if let Some(s) = sid.as_ref() {
                self.sessions.lock().unwrap().remove(s);
            }
            let _ = self.store.put(p.clone());
            let _ = self.store.upsert_round(r.clone());
            self.doc_snapshot.lock().unwrap().remove(workspace_id);
            self.emit(
                "round_finished",
                json!({ "projectId": workspace_id, "round": r }),
            );
            self.project_changed(&p);
            return;
        }
        let outcome;
        let next_wakeup: Option<NextWakeup>;
        match round_end {
            Some(re) => {
                outcome = re.outcome.clone();
                r.summary = re.summary.clone();
                r.reason = re.reason.clone();
                if outcome == "no_action" {
                    p.no_action_streak = p.no_action_streak.saturating_add(1);
                } else {
                    p.no_action_streak = 0;
                }
                // v2 §3.4：退避看无可见成果；init 轮不计
                p.no_visible_outcome_streak = if visible {
                    0
                } else {
                    p.no_visible_outcome_streak.saturating_add(1)
                };
                if p.initialized_at.is_none() {
                    p.initialized_at = Some(now);
                }
                let intent = re.next_wakeup.clone();
                match intent.mode.as_str() {
                    "on_decision" => {
                        p.status = "waiting_event".into();
                        next_wakeup = Some(NextWakeup {
                            mode: "on_decision".into(),
                            at: None,
                            after_seconds: None,
                            reason: intent.reason.clone(),
                            focus: intent.focus.clone(),
                            decision_ids: intent.decision_ids.clone(),
                        });
                    }
                    _ => {
                        p.status = "sleeping".into();
                        let at = compute_next_wakeup(&intent, now, p.no_visible_outcome_streak)
                            .unwrap_or(now + 3_600_000);
                        next_wakeup = Some(NextWakeup {
                            mode: intent.mode.clone(),
                            at: Some(at),
                            after_seconds: intent.after_seconds,
                            reason: intent.reason.clone(),
                            focus: intent.focus.clone(),
                            decision_ids: vec![],
                        });
                    }
                }
                p.last_round = Some(LastRound {
                    at: now,
                    outcome: outcome.clone(),
                    summary: truncate_chars(&re.summary, 400),
                    session_id: r.session_id.clone(),
                });
            }
            None => {
                outcome = "blocked".into();
                r.summary = NO_FINISH_SUMMARY.into();
                r.reason = interrupt.unwrap_or_default();
                p.status = "sleeping".into();
                // 未收口：一小时后再试（不退避——不是 no_action）
                next_wakeup = Some(NextWakeup {
                    mode: "at".into(),
                    at: Some(now + 3_600_000),
                    after_seconds: Some(3600),
                    reason: "上一轮未收口，一小时后重试".into(),
                    focus: String::new(),
                    decision_ids: vec![],
                });
            }
        }
        r.outcome = Some(outcome);
        r.finished = true;
        r.finished_at = Some(now);
        r.next_wakeup = next_wakeup.clone();
        p.active_round_id = None;
        p.active_session_id = None;
        p.next_wakeup = next_wakeup;
        p.updated_at = now;
        self.store.refresh_attention(&mut p);
        if let Some(s) = sid.as_ref() {
            self.sessions.lock().unwrap().remove(s);
        }
        let _ = self.store.put(p.clone());
        // v2 §2.3：对账本轮 Review 的 run_id 是否真是本轮 role 含「评审」的子 agent
        let reviewers: Vec<String> = r
            .agents
            .iter()
            .filter(|a| a.role.contains("评审"))
            .map(|a| a.run_id.clone())
            .collect();
        if !reviewers.is_empty() {
            self.store
                .verify_proposal_reviews(workspace_id, &r.id, &reviewers);
        }
        let _ = self.store.upsert_round(r.clone());
        self.doc_snapshot.lock().unwrap().remove(workspace_id);
        self.emit(
            "round_finished",
            json!({ "projectId": workspace_id, "round": r }),
        );
        self.project_changed(&p);
        self.store.notify();
    }

    /// RT 事件旁路（lib.rs emit 闭包；仅 activeSessionId 匹配）
    pub fn dispatch(&self, payload: &Value) {
        let ty = payload["type"].as_str().unwrap_or("");
        // 项目工具改动了队列/事项（建任务、建事项、改卡、加要求、停任务、约汇报）→
        // 立刻叫醒调度线程，不等兜底周期（空闲期最长 5 分钟）
        if ty == "tool.result" {
            let name = payload["name"].as_str().unwrap_or("");
            if matches!(
                name,
                "project_task_create"
                    | "project_task_cancel"
                    | "project_task_stop"
                    | "project_issue_create"
                    | "project_issue_update"
                    | "project_issue_merge"
                    | "project_issue_split"
                    | "project_requirement_add"
                    | "project_followup_set"
            ) {
                self.store.notify();
            }
        }
        match ty {
            "session.state" | "session.ended" => {
                let sid = payload["session_id"].as_str().unwrap_or("");
                // 2026-12-31：记会话实时态（事项行「处理中」徽标的真相源；ended 即摘除）
                if !sid.is_empty() {
                    let mut m = self.session_states.lock().unwrap();
                    if ty == "session.ended" {
                        m.remove(sid);
                    } else {
                        m.insert(
                            sid.to_string(),
                            payload["state"].as_str().unwrap_or("").to_string(),
                        );
                    }
                }
                // D57 v7 §4.3：事项会话收口 → 下个 tick 起判定轮（dispatch 没有 host，
                // 只登记、不在这里发请求）
                if ty == "session.state" {
                    let state = payload["state"].as_str().unwrap_or("");
                    if matches!(state, "idle" | "error" | "ended") {
                        self.mark_issue_idle(sid, state);
                    } else if state == "running" {
                        // D62：事项会话起跑 → live=processing 出现，推一次项目变更
                        // （左栏「事项运行 N」chip / 事项行「处理中」徽标跟着亮）
                        self.notify_issue_project(sid);
                    }
                }
                let ws = {
                    let m = self.sessions.lock().unwrap();
                    match m.get(sid) {
                        Some(w) => w.clone(),
                        None => return,
                    }
                };
                if ty == "session.ended" {
                    self.settle(&ws);
                    return;
                }
                match payload["state"].as_str().unwrap_or("") {
                    "idle" | "error" | "ended" => self.settle(&ws),
                    _ => {}
                }
            }
            "subagent.spawn" | "subagent.join" | "subagent.trace" | "tool.call" | "tool.result"
            | "stream.delta" | "stream.done" => {
                let sid = payload["session_id"].as_str().unwrap_or("");
                // D57 v7 §4.2：先给事项会话摘要喂一口（命中判定窗口才留，普通会话
                // 最多留在表里等一个 `forget`，成本是一行 HashMap）
                self.feed_digest(ty, sid, payload);
                let ws = {
                    let m = self.sessions.lock().unwrap();
                    match m.get(sid) {
                        Some(w) => w.clone(),
                        None => return,
                    }
                };
                let active_round = self.store.get(&ws).and_then(|p| p.active_round_id);
                // v2 §3.10：模型用量累加到本轮（子 agent 的 stream.done 走 subagent.trace 不进来）
                if ty == "stream.done" {
                    if let Some(rid) = active_round.as_ref() {
                        if let Some(mut r) = self.store.round_by_id(&ws, rid) {
                            r.tokens_in += payload["usage_in"].as_u64().unwrap_or(0);
                            r.tokens_out += payload["usage_out"].as_u64().unwrap_or(0);
                            let _ = self.store.upsert_round(r);
                        }
                    }
                    return;
                }
                match ty {
                    "subagent.spawn" => {
                        if let Some(rid) = active_round.as_ref() {
                            if let Some(mut r) = self.store.round_by_id(&ws, rid) {
                                r.agents.push(RoundAgent {
                                    // 壳层收到的是 agent_bridge::normalize_event 归一后的
                                    // snake_case 键（sub_id/task_digest），非协议 camelCase
                                    run_id: payload["sub_id"].as_str().unwrap_or("").into(),
                                    role: payload["role"].as_str().unwrap_or("").into(),
                                    kind: payload["kind"].as_str().unwrap_or("").into(),
                                    summary: payload["task_digest"].as_str().unwrap_or("").into(),
                                    ok: true,
                                    duration_ms: 0,
                                });
                                let _ = self.store.upsert_round(r);
                            }
                        }
                        let mut ev = payload.clone();
                        ev["projectId"] = json!(ws);
                        self.emit("agent_spawned", ev);
                    }
                    "subagent.join" => {
                        if let Some(rid) = active_round.as_ref() {
                            if let Some(mut r) = self.store.round_by_id(&ws, rid) {
                                if let Some(results) = payload["results"].as_array() {
                                    for res in results {
                                        let sub = res["sub_id"].as_str().unwrap_or("");
                                        let ok = res["ok"].as_bool().unwrap_or(false);
                                        let summary =
                                            res["summary"].as_str().unwrap_or("").to_string();
                                        if let Some(a) =
                                            r.agents.iter_mut().find(|a| a.run_id == sub)
                                        {
                                            a.ok = ok;
                                            a.summary = truncate_chars(&summary, 400);
                                        } else {
                                            r.agents.push(RoundAgent {
                                                run_id: sub.into(),
                                                role: String::new(),
                                                kind: String::new(),
                                                summary: truncate_chars(&summary, 400),
                                                ok,
                                                duration_ms: 0,
                                            });
                                        }
                                    }
                                }
                                let _ = self.store.upsert_round(r);
                            }
                        } else {
                            // v3 A1：项目不在跑时后台 worker 才回报（超窗转后台的子 agent）
                            // → 登记待消化，tick 起轻回合让助手读结论（不等定时）
                            let role = self
                                .store
                                .rounds_of(&ws)
                                .iter()
                                .flat_map(|r| r.agents.iter().map(move |a| (r.id.clone(), a)))
                                .find(|(_, a)| {
                                    payload["results"].as_array().is_some_and(|rs| {
                                        rs.iter().any(|x| {
                                            x["sub_id"].as_str() == Some(a.run_id.as_str())
                                        })
                                    })
                                })
                                .map(|(_, a)| a.role.clone())
                                .unwrap_or_default();
                            let mut ev = payload.clone();
                            ev["projectId"] = json!(ws);
                            if !role.is_empty() {
                                ev["role"] = json!(role);
                            }
                            self.pending_reports.lock().unwrap().push((ws.clone(), ev));
                        }
                        let mut ev = payload.clone();
                        ev["projectId"] = json!(ws);
                        self.emit("agent_joined", ev);
                    }
                    _ => {
                        let mut ev = payload.clone();
                        ev["projectId"] = json!(ws);
                        self.emit("trace", ev);
                    }
                }
            }
            _ => {}
        }
    }

    /// 定夺决策：写 decision 文件 → 若项目 waiting_event 且该 id 在登记表 → wake(decision)
    #[allow(clippy::too_many_arguments)]
    pub fn decide(
        &self,
        host: &AgentHost,
        workspace_id: &str,
        decision_id: &str,
        action: &str,
        option_index: Option<usize>,
        text: Option<String>,
        note: Option<String>,
    ) -> Result<(Decision, bool), String> {
        let mut d = self
            .store
            .list_decisions(workspace_id)
            .into_iter()
            .find(|d| d.id == decision_id)
            .ok_or_else(|| format!("决策 {decision_id} 不存在"))?;
        if d.status != "pending" {
            return Err(format!("决策已处理（当前状态 {}）", d.status));
        }
        let now = now_ms();
        match action {
            "resolve" => {
                let text = text.map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
                let idx = match option_index {
                    Some(i) => {
                        if i >= d.options.len() {
                            return Err("optionIndex 越界".into());
                        }
                        Some(i)
                    }
                    None => {
                        if text.is_none() {
                            return Err("请选择一个选项或填写自由文本".into());
                        }
                        None
                    }
                };
                d.status = "resolved".into();
                d.resolution = Some(DecisionResolution {
                    option_index: idx,
                    text: text.unwrap_or_default(),
                    note: note.unwrap_or_default(),
                    at: now,
                });
            }
            "defer" => {
                d.status = "deferred".into();
                d.resolution = None;
                if let Some(n) = note {
                    d.note = n;
                }
            }
            other => return Err(format!("action 非法（resolve|defer）：{other}")),
        }
        d.resolved_at = Some(now);
        self.store.write_decision(workspace_id, &d)?;
        // 2026-12-29 授权门：用户点了选项 → 卡上的 grants 并进事项卡（工具层据此放行
        // 改代码 / 推送 / 对外）；自由文本定夺不放行任何一类（没点选项就没有明确授权）
        let granted = self.apply_decision_grants(workspace_id, &d);
        let wake = self
            .store
            .get(workspace_id)
            .is_some_and(|p| should_wake_on_decision(&p, decision_id));
        self.emit(
            "decision_changed",
            json!({ "projectId": workspace_id, "decision": d }),
        );
        // 刷新 attention（pending 减一）
        if let Some(mut p) = self.store.get(workspace_id) {
            self.store.refresh_attention(&mut p);
            let _ = self.store.put(p.clone());
            self.project_changed(&p);
        }
        // D57 v7 §问人：把定夺内容原文送进负责人
        let mut text = decision_wake_text(&d);
        if let Some(g) = &granted {
            text.push_str(&format!(
                "\n（用户已批准：{}；没列出的类别——推送/对外——仍要另建卡）",
                g.join(" · ")
            ));
        }
        // 2026-12-28（P2-8）：定夺直送——决策卡挂在事项上、该事项又有事项会话时，把定夺原文
        // 直接送进事项会话（它自己改自己的卡），不再绕经负责人起一轮 decision relay
        if self.send_decision_to_issue_session(host, workspace_id, &d.issue_id, &text) {
            // 项目等在 on_decision 上、且已无待定夺决策 → 回到 sleeping（不然永远 waiting_event）
            if let Some(mut p) = self.store.get(workspace_id) {
                let still_pending = self
                    .store
                    .list_decisions(workspace_id)
                    .iter()
                    .any(|x| x.status == "pending");
                if p.status == "waiting_event"
                    && p.next_wakeup.as_ref().is_some_and(|w| w.mode == "on_decision")
                    && !still_pending
                {
                    p.status = "sleeping".into();
                    p.next_wakeup = Some(NextWakeup {
                        mode: "at".into(),
                        at: Some(now + 3_600_000),
                        after_seconds: Some(3600),
                        reason: "已定夺，等执行侧推进再看".into(),
                        focus: String::new(),
                        decision_ids: vec![],
                    });
                    p.updated_at = now;
                    let _ = self.store.put(p.clone());
                    self.project_changed(&p);
                }
            }
            return Ok((d, false));
        }
        let mut woke = false;
        if wake {
            // 清掉登记（多 id 只触发一次）
            if let Some(mut p) = self.store.get(workspace_id) {
                p.status = "initializing".into();
                p.next_wakeup = None;
                p.updated_at = now;
                let _ = self.store.put(p.clone());
            }
            match self.wake(host, workspace_id, "decision", Some(&text)) {
                Ok(_) => woke = true,
                Err(e) => {
                    // 起轮失败（如另一轮刚起）：排队补起，别把定夺丢掉
                    crate::hlog!(
                        "[bbc-evolution] 决策 {} 定夺后起轮失败（{e}），排队补起",
                        d.id
                    );
                    self.queue_decision_wake(workspace_id, text);
                }
            }
        } else if self
            .store
            .get(workspace_id)
            .is_some_and(|p| p.enabled && p.status != "paused")
        {
            // 定夺到达时项目正跑着别的轮（连续定夺多张卡时很常见：前一张卡的
            // decision 轮还没收口）——should_wake_on_decision 要求 waiting_event，
            // 此刻判 false；就此丢弃的话事项会永远停在 waiting_decision。
            // 先排队，等轮收口后由 tick 起 decision 轮。
            self.queue_decision_wake(workspace_id, text);
        }
        Ok((d, woke))
    }

    /// 2026-12-29 授权门：定夺点了选项且卡带 grants → 并进事项卡 grants（去重）+
    /// 时间线一条。回「本次新增的人读名」（已全有则 None）；事项不存在/无 grants → None
    fn apply_decision_grants(&self, workspace_id: &str, d: &Decision) -> Option<Vec<String>> {
        if d.grants.is_empty()
            || !matches!(d.resolution.as_ref().and_then(|r| r.option_index), Some(_))
        {
            return None;
        }
        let dir = self.store.project_dir_of(workspace_id)?;
        let mut issues = workers::read_issues(&dir);
        let card = issues
            .iter_mut()
            .find(|i| i["id"].as_str() == Some(d.issue_id.as_str()))?;
        let mut have: Vec<String> = card["grants"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let mut added = Vec::new();
        for g in &d.grants {
            if !have.iter().any(|h| h == g) {
                have.push(g.clone());
                added.push(grant_cn(g).to_string());
            }
        }
        card["grants"] = json!(have);
        card["updatedAt"] = json!(now_ms());
        workers::write_issue(&dir, card).ok()?;
        let mut ev = workers::event(
            now_ms(),
            "issue.granted",
            workspace_id,
            format!(
                "用户批准：{}（决策 {}）",
                d.grants
                    .iter()
                    .map(|g| grant_cn(g))
                    .collect::<Vec<_>>()
                    .join(" · "),
                d.id
            ),
        );
        ev.issue_id = Some(d.issue_id.clone());
        workers::append_event(&dir, &ev);
        (!added.is_empty()).then_some(added)
    }

    /// 定夺未能当场叫醒（项目正跑着别的轮）→ 排队，tick 等本项目空闲后起 decision 轮
    fn queue_decision_wake(&self, workspace_id: &str, text: String) {
        self.pending_decision_wakes
            .lock()
            .unwrap()
            .push(PendingDecisionWake {
                workspace_id: workspace_id.to_string(),
                text,
            });
        self.store.notify();
    }

    /// 2026-12-28（P2-8）：把定夺原文直送事项会话（该决策有关联事项、且该事项有会话）。
    /// 成功返回 true（调用方随即返回，不再叫醒 lead）。
    fn send_decision_to_issue_session(
        &self,
        host: &AgentHost,
        workspace_id: &str,
        issue_id: &str,
        text: &str,
    ) -> bool {
        if issue_id.trim().is_empty() {
            return false;
        }
        let Some(dir) = self.store.project_dir_of(workspace_id) else {
            return false;
        };
        let sessions = judge::read_sessions(&dir);
        let Some(entry) = sessions.get(issue_id) else {
            return false;
        };
        if entry.session_id.is_empty() {
            return false;
        }
        let msg = format!(
            "{text}\n\n（你之前提的这张决策卡已被用户定夺：据此推进该事项，把 runState 从 waiting_decision 改回来并更新 nextStep。）"
        );
        let rep = host.request(
            "user.message",
            json!({
                "sessionId": entry.session_id,
                "text": msg,
                "attachments": [],
                "thinking": Value::Null,
                "source": "external",
                "bg": false,
            }),
        );
        match rep {
            Ok(r) if r["type"] != "error" => {
                // 事项卡：waiting_decision → idle（不然卡在等人态，派发/到期都不看它）
                if let Some(mut card) = workers::read_issues(&dir)
                    .into_iter()
                    .find(|i| i["id"].as_str() == Some(issue_id))
                {
                    if card["runState"].as_str() == Some("waiting_decision") {
                        card["runState"] = json!("idle");
                        card["updatedAt"] = json!(now_ms());
                        let _ = workers::write_issue(&dir, &card);
                    }
                }
                true
            }
            _ => false,
        }
    }

    /// 与负责人对话：空闲 → 起新一轮（trigger=chat）；运行中且本轮就是 chat 轮 → steer
    /// 注入；运行中的是后台轮（巡检/回报/到期/…）→ 排队等本轮收口后由 tick 起 chat 轮
    /// （bg 回合对话流整轮不显示，steer 进去用户看不到自己的消息也看不到回答）
    pub fn chat(
        &self,
        host: &AgentHost,
        workspace_id: &str,
        text: &str,
        attachments: Vec<Value>,
    ) -> Result<Value, String> {
        let text = text.trim();
        if text.is_empty() && attachments.is_empty() {
            return Err("消息不能为空".into());
        }
        let p = self
            .store
            .get(workspace_id)
            .ok_or_else(|| "项目未开启进化".to_string())?;
        if p.status == "running" {
            // 活动轮的 trigger：chat=对话流里的轮（可见，可 steer）；其余都是后台轮
            let trigger = p
                .active_round_id
                .as_deref()
                .and_then(|rid| self.store.round_by_id(workspace_id, rid))
                .map(|r| r.trigger);
            if matches!(trigger.as_deref(), Some("chat") | None) {
                if let Some(sid) = p.active_session_id.clone() {
                    let rep = host.request(
                        "user.message",
                        json!({ "sessionId": sid, "text": text, "attachments": attachments, "thinking": Value::Null }),
                    )?;
                    if rep["type"] == "error" {
                        return Err(format!(
                            "消息被拒：{}",
                            rep["message"].as_str().unwrap_or("runtime error")
                        ));
                    }
                    return Ok(
                        json!({ "round": self.store.round_by_id(workspace_id, p.active_round_id.as_deref().unwrap_or("")), "steered": true }),
                    );
                }
            }
            self.pending_chats.lock().unwrap().push(PendingChat {
                workspace_id: workspace_id.to_string(),
                text: text.to_string(),
                attachments,
                at: now_ms(),
            });
            self.persist_pending_chats(workspace_id);
            self.store.notify();
            return Ok(json!({ "round": Value::Null, "steered": false, "queued": true }));
        }
        if !p.enabled {
            return Err("项目已关闭进化，请先开启".into());
        }
        let r = self.wake_with_attachments(host, workspace_id, "chat", Some(text), attachments)?;
        Ok(json!({ "round": r, "steered": false }))
    }

    /// v3 C：采纳并实施——final 提案 → 隔离 worktree → 实施轮（独立会话，origin=evolution-implement）
    pub fn implement(
        &self,
        host: &AgentHost,
        workspace_id: &str,
        proposal_id: &str,
    ) -> Result<RoundRecord, String> {
        let p = self
            .store
            .get(workspace_id)
            .ok_or_else(|| "项目未开启进化".to_string())?;
        if p.status == "running" {
            return Err("协调者正在跑，等它收口后再实施".into());
        }
        let state = self.store.read_state(workspace_id);
        let prop = state
            .proposals
            .iter()
            .find(|x| x.id == proposal_id)
            .ok_or_else(|| format!("提案 {proposal_id} 不存在"))?;
        if prop.status != "final" {
            return Err(format!("只有 final 提案可实施（当前 {}）", prop.status));
        }
        let body = self
            .store
            .read_proposal_body(workspace_id, proposal_id)
            .unwrap_or_default();
        // 隔离 worktree：{userDir}/evolution/worktrees/P-xxx-<ts>，分支 evo/P-xxx-<ts>
        let ts = now_ms();
        let branch = format!("evo/{proposal_id}-{ts}");
        let impl_dir = self
            .store
            .user_dir()
            .map(|d| {
                d.join("evolution")
                    .join("worktrees")
                    .join(format!("{proposal_id}-{ts}"))
            })
            .ok_or("未登录：登录后才能实施")?;
        std::fs::create_dir_all(&impl_dir).map_err(|e| e.to_string())?;
        // worktree add 要求目标目录为空：上面 create_dir_all 建的空目录 git 会拒——用父目录 + -b
        let _ = std::fs::remove_dir(&impl_dir);
        std::fs::create_dir_all(impl_dir.parent().unwrap()).map_err(|e| e.to_string())?;
        let out = std::process::Command::new("git")
            .args([
                "worktree",
                "add",
                "-b",
                &branch,
                impl_dir.to_string_lossy().as_ref(),
                "HEAD",
            ])
            .current_dir(&p.workspace_path)
            .output()
            .map_err(|e| format!("git 不可用：{e}"))?;
        if !out.status.success() {
            return Err(format!(
                "建隔离 worktree 失败：{}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        let payload = json!({
            "id": proposal_id,
            "title": prop.title,
            "implDir": impl_dir.to_string_lossy(),
            "body": truncate_chars(&body, 12_000),
        });
        let mut r = self.wake(host, workspace_id, "implement", Some(&payload.to_string()))?;
        r.summary = branch.clone();
        let _ = self.store.upsert_round(r.clone());
        Ok(r)
    }

    /// 停止当前轮（interrupt 会话）→ settle 记 blocked
    pub fn cancel_round(
        &self,
        host: &AgentHost,
        workspace_id: &str,
    ) -> Result<EvolutionProject, String> {
        let p = self
            .store
            .get(workspace_id)
            .ok_or_else(|| "项目未开启进化".to_string())?;
        if p.status != "running" {
            return Err("当前没有进行中的轮次".into());
        }
        if let Some(sid) = p.active_session_id.clone() {
            self.interrupt_reason
                .lock()
                .unwrap()
                .insert(sid.clone(), CANCEL_REASON.into());
            // session.interrupt 是事件回执，不走 REQ→RES 等待
            let _ = host.fire("session.interrupt", json!({ "sessionId": sid }));
        }
        self.settle(workspace_id);
        self.store
            .get(workspace_id)
            .ok_or_else(|| "项目不存在".into())
    }

    /// 列表：全部已登记项目（含未开启）的摘要视图，合并 workspace.list 的
    /// sessionCount/lastOpenedAt/isRepo（按 path 对齐）
    pub fn list(&self, host: &AgentHost) -> Value {
        let workspaces: Vec<Value> = host.list_workspaces().unwrap_or_default();
        let sessions: Vec<Value> = host.list_sessions();
        let mut projects = self.store.all();
        // 未开启的登记项目也列出（status=disabled 视图，不落 project.json）
        let known: Vec<String> = projects.iter().map(|p| p.workspace_path.clone()).collect();
        for ws in &workspaces {
            let path = ws["path"].as_str().unwrap_or("");
            if path.is_empty() || known.iter().any(|k| k == path) {
                continue;
            }
            projects.push(EvolutionProject::new(
                ws["id"].as_str().unwrap_or(""),
                path,
                ws["name"].as_str().unwrap_or(""),
                ws["createdAt"].as_i64().unwrap_or(0),
            ));
        }
        let views: Vec<Value> = projects
            .iter()
            .map(|p| {
                let ws = workspaces
                    .iter()
                    .find(|w| w["path"].as_str() == Some(p.workspace_path.as_str()));
                let session_count = sessions
                    .iter()
                    .filter(|s| s["workspace"].as_str() == Some(p.workspace_path.as_str()))
                    .count();
                let mut v = serde_json::to_value(p).unwrap_or(Value::Null);
                // v2 §3.10 成本：近 7 天轮次 / token（所有已收口轮，含 skipped 不计 token）
                let since7 = now_ms() - 7 * 86_400_000;
                let stats = self.store.rounds_of(&p.workspace_id).into_iter().fold(
                    (0u32, 0u64, 0u64, 0u64),
                    |acc, r| {
                        if r.started_at < since7 {
                            return acc;
                        }
                        (acc.0 + 1, acc.1 + r.tokens_in, acc.2 + r.tokens_out, acc.3 + r.queued_ms as u64)
                    },
                );
                if let Some(obj) = v.as_object_mut() {
                    obj.insert("sessionCount".into(), json!(session_count));
                    obj.insert(
                        "lastOpenedAt".into(),
                        json!(ws.and_then(|w| w["lastOpenedAt"].as_i64()).unwrap_or(0)),
                    );
                    obj.insert(
                        "isRepo".into(),
                        json!(ws.and_then(|w| w["isRepo"].as_bool()).unwrap_or(false)),
                    );
                    obj.insert(
                        "cost7d".into(),
                        json!({
                            "rounds": stats.0,
                            "tokensIn": stats.1,
                            "tokensOut": stats.2,
                            "queuedMs": stats.3,
                        }),
                    );
                    // v2 §5.2 提案全景漏斗（供左栏/全览汇总；全览页另从 state 算）
                    let st = self.store.read_state(&p.workspace_id);
                    obj.insert(
                        "funnel".into(),
                        json!({
                            "opportunities": st.opportunities.iter().filter(|o| !matches!(o.status.as_str(), "rejected" | "archived" | "superseded")).count(),
                            "confirmed": st.opportunities.iter().filter(|o| o.confirmed_rounds > 0 && !matches!(o.status.as_str(), "rejected" | "archived" | "superseded")).count(),
                            "proposals": st.proposals.iter().filter(|x| matches!(x.status.as_str(), "draft" | "shaping" | "reviewing")).count(),
                            "final": st.proposals.iter().filter(|x| x.status == "final").count(),
                            "decided": self.store.list_decisions(&p.workspace_id).iter().filter(|d| matches!(d.status.as_str(), "resolved" | "deferred")).count(),
                        }),
                    );
                    // D62：空串状态归一 disabled（合成项目此前落进「已开启」组、状态文案为空）；
                    // 事项聚合（processing/judging/waiting，与 project_issues 同口径只数数）
                    if obj.get("status").and_then(|s| s.as_str()) == Some("") {
                        obj.insert("status".into(), json!("disabled"));
                    }
                    obj.insert("issueStats".into(), self.issue_stats(&p.workspace_id));
                }
                v
            })
            .collect();
        json!({ "projects": views })
    }

    /// 详情：docs 六项 + state + decisions + rounds
    pub fn get(&self, workspace_id: &str) -> Result<Value, String> {
        let project = self
            .store
            .get(workspace_id)
            .ok_or_else(|| "项目未开启进化".to_string())?;
        let state = self.store.read_state(workspace_id);
        let decisions = self.store.list_decisions(workspace_id);
        let rounds = self.store.rounds_of(workspace_id);
        let docs = json!({
            "goals": self.store.read_doc(workspace_id, "goals"),
            "principles": self.store.read_doc(workspace_id, "principles"),
            "overview": self.store.read_doc(workspace_id, "overview"),
            "capabilities": self.store.read_doc(workspace_id, "capabilities"),
            "roadmap": self.store.read_doc(workspace_id, "roadmap"),
        });
        let (max_new, max_sub, curiosity) = store::budget_for(project.tendency);
        // v2：预算法览——实际生效的新机会/轮（用户覆盖优先）+ 倾向推导的子 agent/好奇心配额
        let budget_view = json!({
            "maxNewOpportunitiesPerRound": project.budget.max_new_opportunities_per_round.unwrap_or(max_new),
            "customized": project.budget.max_new_opportunities_per_round.is_some(),
            "maxSubagentsPerRound": max_sub,
            "curiosityQuota": curiosity,
        });
        let suggestions = self.store.read_suggestions(workspace_id);
        // v4 §1：同一份事项视图（前端全览直接用这份，免得两次往返）
        let issues = self.store.issues(workspace_id);
        // D62：project 与 evolution_list/事件载荷同形——补 issueStats（全览状态卡
        // 「事项运行 N」chip 读的是这份 detail，缺了 chip 恒不亮）
        let mut project_v = serde_json::to_value(&project).unwrap_or(Value::Null);
        if let Some(obj) = project_v.as_object_mut() {
            if obj.get("status").and_then(|s| s.as_str()) == Some("") {
                obj.insert("status".into(), json!("disabled"));
            }
            obj.insert("issueStats".into(), self.issue_stats(&project.workspace_id));
        }
        Ok(json!({
            "project": project_v,
            "budget": budget_view,
            "suggestions": suggestions,
            "issues": issues,
            "state": state,
            "decisions": decisions,
            "rounds": rounds,
            "docs": docs,
        }))
    }
}

fn validate_mode(mode: &str) -> Result<String, String> {
    match mode {
        "ask" | "auto-edit" | "full-auto" => Ok(mode.to_string()),
        _ => Err("档位非法（ask/auto-edit/full-auto）".into()),
    }
}

fn normalize_model(model: &str) -> Result<Option<String>, String> {
    let m = model.trim();
    if m.is_empty() {
        return Ok(None);
    }
    let parts: Vec<&str> = m.splitn(3, ':').collect();
    if parts.len() != 3 || parts[0] != "p" || parts[1].is_empty() || parts[2].is_empty() {
        return Err("模型引用格式非法（p:<供应商ID>:<模型>；留空=默认模型）".into());
    }
    Ok(Some(m.to_string()))
}

/// 两段文本的粗略 diff 行数（以行为单位的多重集差；不真做 LCS——「实质变更」门槛用）
fn diff_lines(a: &str, b: &str) -> usize {
    use std::collections::HashMap as Map;
    let mut count: Map<&str, i64> = Map::new();
    for l in a.lines().filter(|l| !l.trim().is_empty()) {
        *count.entry(l).or_insert(0) += 1;
    }
    for l in b.lines().filter(|l| !l.trim().is_empty()) {
        *count.entry(l).or_insert(0) -= 1;
    }
    count.values().map(|v| v.unsigned_abs() as usize).sum()
}

fn truncate_chars(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    s.chars().take(n).collect()
}

// ── 调度线程 ────────────────────────────────────────────────────────────────

/// 等待期间采样清醒时钟的最长间隔。必须明显小于 `awake::SLEEP_GAP_MS`（60s），
/// 否则每次等待都会被当成「进程没在跑」扣掉（见 [`start`] 注释）。
const AWAKE_SAMPLE_SLICE: Duration = Duration::from_secs(20);

/// `bbc-evolution` 线程：`loop { tick; 等待(wait) }`（无单实例锁）
///
/// 等待不能一把睡满：`AwakeClock::now_ms()` 只在被调用时采样，两次采样间隔超过
/// `SLEEP_GAP_MS`（60s）就判定为「睡眠/App Nap 停摆」并把这段从清醒时长里扣掉。
/// 空闲时等待上限是 `TICK_IDLE_MAX_MS`（5 分钟）——直接 `recv_timeout(5min)` 会让
/// **每一次**采样都把整整 5 分钟当睡眠扣掉，清醒时钟于是几乎冻结：claim 心跳超时、
/// 本轮预算、`settled()` 全部失效（表现为任务卡在 running 永不判丢、到期卡片不推进、
/// 巡检被跳过）。所以这里分片等待，每片先采一次时钟。
pub fn start(rt: Arc<Runtime>, host: Arc<AgentHost>) -> bool {
    let (tx, rx) = mpsc::channel::<()>();
    rt.store.set_wake(tx);
    let engine = rt.clone();
    let spawned = std::thread::Builder::new()
        .name("bbc-evolution".into())
        .spawn(move || loop {
            engine.tick(&host);
            let wait = engine.wait_ms();
            let deadline = std::time::Instant::now() + Duration::from_millis(wait);
            loop {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                if left.is_zero() {
                    break;
                }
                match rx.recv_timeout(left.min(AWAKE_SAMPLE_SLICE)) {
                    // 被敲门（工具结果/用户操作）→ 立刻回去跑 tick
                    Ok(()) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        // 采样一次，让清醒时钟知道进程一直在跑
                        engine.awake.now_ms();
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }
        });
    if let Err(e) = spawned {
        crate::hlog!("[bbc-evolution] 调度线程启动失败: {e}");
        return false;
    }
    true
}

// ── Tauri 命令（契约 §3；参数 camelCase） ───────────────────────────────────

#[tauri::command(async)]
pub fn evolution_list(
    rt: tauri::State<'_, Arc<Runtime>>,
    host: tauri::State<'_, Arc<AgentHost>>,
) -> Result<Value, String> {
    Ok(rt.list(&host))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnableInput {
    pub workspace_id: String,
    pub vision: Option<String>,
    pub tendency: Option<u32>,
    pub mode: Option<String>,
    pub external_research: Option<bool>,
    pub session_history: Option<bool>,
}

#[tauri::command(async)]
pub fn evolution_enable(
    rt: tauri::State<'_, Arc<Runtime>>,
    host: tauri::State<'_, Arc<AgentHost>>,
    input: EnableInput,
) -> Result<Value, String> {
    let project = rt.enable(
        &host,
        &input.workspace_id,
        input.vision,
        input.tendency,
        input.mode,
        input.external_research,
        input.session_history,
    )?;
    Ok(json!({ "project": project }))
}

#[tauri::command(async)]
pub fn evolution_disable(
    rt: tauri::State<'_, Arc<Runtime>>,
    host: tauri::State<'_, Arc<AgentHost>>,
    workspace_id: String,
) -> Result<Value, String> {
    Ok(json!({ "project": rt.disable(&host, &workspace_id)? }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSettingsInput {
    pub workspace_id: String,
    pub vision: Option<String>,
    pub tendency: Option<u32>,
    pub mode: Option<String>,
    /// 三态：缺键=不改；显式 null=清空回默认模型；字符串=设置
    #[serde(default, deserialize_with = "deserialize_double_option_string")]
    pub model: Option<Option<String>>,
    /// v4 §2.1：四档执行模型池（不传=不动；传了逐档覆盖，空串=跟随会话模型）
    pub model_pool: Option<ModelPool>,
    pub external_research: Option<bool>,
    pub session_history: Option<bool>,
    /// v2：每轮新机会上限；传数字=覆盖，传 null=恢复按倾向推导，不传=不动
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub max_new_opportunities_per_round: Option<Option<u32>>,
    /// v3：巡检间隔（分钟，30…1440）
    pub patrol_every_minutes: Option<u32>,
}

/// 同上，字符串形态：缺键 → None；显式 null → Some(None)；字符串 → Some(Some(s))
fn deserialize_double_option_string<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<Option<String>>, D::Error> {
    let v: Option<serde_json::Value> = Option::deserialize(d)?;
    Ok(Some(v.and_then(|x| x.as_str().map(|s| s.to_string()))))
}

/// 三态字段：缺键 → None；显式 null → Some(None)；数字 → Some(Some(n))
fn deserialize_double_option<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<Option<u32>>, D::Error> {
    let v: Option<serde_json::Value> = Option::deserialize(d)?;
    Ok(Some(v.and_then(|x| x.as_u64()).map(|n| n as u32)))
}

#[tauri::command(async)]
pub fn evolution_update_settings(
    rt: tauri::State<'_, Arc<Runtime>>,
    host: tauri::State<'_, Arc<AgentHost>>,
    input: UpdateSettingsInput,
) -> Result<Value, String> {
    Ok(json!({
        "project": rt.update_settings(
            &host,
            &input.workspace_id,
            input.vision,
            input.tendency,
            input.mode,
            input.model,
            input.model_pool,
            input.external_research,
            input.session_history,
            input.max_new_opportunities_per_round,
            input.patrol_every_minutes,
        )?
    }))
}

#[tauri::command(async)]
pub fn evolution_pause(
    rt: tauri::State<'_, Arc<Runtime>>,
    host: tauri::State<'_, Arc<AgentHost>>,
    workspace_id: String,
) -> Result<Value, String> {
    Ok(json!({ "project": rt.pause(&host, &workspace_id)? }))
}

#[tauri::command(async)]
pub fn evolution_resume(
    rt: tauri::State<'_, Arc<Runtime>>,
    workspace_id: String,
) -> Result<Value, String> {
    Ok(json!({ "project": rt.resume(&workspace_id)? }))
}

#[tauri::command(async)]
pub fn evolution_wake_now(
    rt: tauri::State<'_, Arc<Runtime>>,
    host: tauri::State<'_, Arc<AgentHost>>,
    workspace_id: String,
) -> Result<Value, String> {
    Ok(json!({ "round": rt.wake_now(&host, &workspace_id)? }))
}

#[tauri::command(async)]
pub fn evolution_set_wakeup(
    rt: tauri::State<'_, Arc<Runtime>>,
    workspace_id: String,
    at: i64,
) -> Result<Value, String> {
    Ok(json!({ "project": rt.set_wakeup_at(&workspace_id, at)? }))
}

#[tauri::command(async)]
pub fn evolution_save_docs(
    rt: tauri::State<'_, Arc<Runtime>>,
    workspace_id: String,
    goals: Option<String>,
    principles: Option<String>,
) -> Result<Value, String> {
    rt.store
        .get(&workspace_id)
        .ok_or_else(|| "项目未开启进化".to_string())?;
    if let Some(g) = goals.as_deref() {
        rt.store.write_user_doc(&workspace_id, "goals", g)?;
    }
    if let Some(p) = principles.as_deref() {
        rt.store.write_user_doc(&workspace_id, "principles", p)?;
    }
    Ok(json!({
        "goals": rt.store.read_doc(&workspace_id, "goals"),
        "principles": rt.store.read_doc(&workspace_id, "principles"),
    }))
}

#[tauri::command(async)]
pub fn evolution_read_doc(
    rt: tauri::State<'_, Arc<Runtime>>,
    workspace_id: String,
    name: String,
    proposal_id: Option<String>,
) -> Result<Value, String> {
    rt.store
        .get(&workspace_id)
        .ok_or_else(|| "项目未开启进化".to_string())?;
    if name == "proposal" {
        let pid = proposal_id.ok_or("读提案须给 proposalId")?;
        let dir = rt
            .store
            .project_dir_of(&workspace_id)
            .ok_or("未登录：登录后才能读取项目文档")?;
        let path = dir.join("proposals").join(pid).join("proposal.md");
        let content = std::fs::read_to_string(&path).unwrap_or_default();
        return Ok(json!({ "content": content }));
    }
    if name == "research" {
        // v2.1 §3.5 技术细节折叠区：research/<O-id>.md（proposalId 位置传的是机会 id）
        let oid = proposal_id.ok_or("读研究笔记须给 opportunityId")?;
        if !oid.starts_with("O-") {
            return Err("研究笔记 id 须以 O- 开头".into());
        }
        let dir = rt
            .store
            .project_dir_of(&workspace_id)
            .ok_or("未登录：登录后才能读取项目文档")?;
        let path = dir.join("research").join(format!("{oid}.md"));
        let content = std::fs::read_to_string(&path).unwrap_or_default();
        return Ok(json!({ "content": content }));
    }
    Ok(json!({ "content": rt.store.read_doc(&workspace_id, &name) }))
}

#[tauri::command(async)]
#[allow(clippy::too_many_arguments)]
pub fn evolution_decide(
    rt: tauri::State<'_, Arc<Runtime>>,
    host: tauri::State<'_, Arc<AgentHost>>,
    workspace_id: String,
    decision_id: String,
    option_index: Option<usize>,
    text: Option<String>,
    note: Option<String>,
    action: String,
) -> Result<Value, String> {
    let (decision, woke) = rt.decide(
        &host,
        &workspace_id,
        &decision_id,
        &action,
        option_index,
        text,
        note,
    )?;
    Ok(json!({ "decision": decision, "woke": woke }))
}

// ── v2.1 提案共创 ──────────────────────────────────────────────────────────

/// v3 C：用户对 final 提案点「采纳并实施」→ 建隔离 worktree → wake(implement)。
/// 分支 evo/P-xxx-<ts>；worktree 落 {userDir}/evolution/worktrees/P-xxx-<ts>；不合入不 push
#[tauri::command(async)]
pub fn evolution_implement(
    rt: tauri::State<'_, Arc<Runtime>>,
    host: tauri::State<'_, Arc<AgentHost>>,
    workspace_id: String,
    proposal_id: String,
) -> Result<Value, String> {
    let round = rt.implement(&host, &workspace_id, &proposal_id)?;
    Ok(json!({ "round": round }))
}

/// v3 D：巡检建议采纳/忽略（只改 status；adopted 后由前端 chat 发「先做建议：…」起轮）
#[tauri::command(async)]
pub fn evolution_suggest_decide(
    rt: tauri::State<'_, Arc<Runtime>>,
    workspace_id: String,
    id: String,
    action: String,
) -> Result<Value, String> {
    let status = match action.as_str() {
        "adopt" => "adopted",
        "ignore" => "ignored",
        _ => return Err("action 须为 adopt|ignore".into()),
    };
    let suggestion = rt.store.set_suggestion_status(&workspace_id, &id, status)?;
    Ok(json!({ "suggestion": suggestion }))
}

/// v3 B：机会「不要这个」——rejected + 「用户否决：」理由（进已否决清单）
#[tauri::command(async)]
pub fn evolution_reject_opportunity(
    rt: tauri::State<'_, Arc<Runtime>>,
    workspace_id: String,
    opportunity_id: String,
    reason: String,
) -> Result<Value, String> {
    let reason = reason.trim();
    if reason.is_empty() {
        return Err("请说明为什么不要这个（进已否决清单，避免重复提）".into());
    }
    let opportunity =
        rt.store
            .reject_opportunity_with_reason(&workspace_id, &opportunity_id, reason)?;
    Ok(json!({ "opportunity": opportunity }))
}

/// 用户对提案写一句话补充（D57 v2 §3.5）：追加 userComments、提案回 shaping；
/// accepted/rejected/final 态拒（已定稿的不接受补充）
#[tauri::command(async)]
pub fn evolution_comment(
    rt: tauri::State<'_, Arc<Runtime>>,
    workspace_id: String,
    proposal_id: String,
    text: String,
) -> Result<Value, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("补充内容不能为空".into());
    }
    if text.chars().count() > 1000 {
        return Err("补充内容不超过 1000 字".into());
    }
    let proposal = rt
        .store
        .add_proposal_comment(&workspace_id, &proposal_id, text)?;
    rt.emit(
        "proposal_changed",
        json!({ "projectId": workspace_id, "proposal": proposal }),
    );
    Ok(json!({ "proposal": proposal }))
}

/// 「方向不对」一键拒（D57 v2 §3.5）：rejected + 理由进 note（已否决清单）
#[tauri::command(async)]
pub fn evolution_reject_proposal(
    rt: tauri::State<'_, Arc<Runtime>>,
    workspace_id: String,
    proposal_id: String,
    reason: String,
) -> Result<Value, String> {
    let reason = reason.trim();
    if reason.is_empty() {
        return Err("请说明为什么方向不对（进已否决清单，避免重复提）".into());
    }
    let proposal = rt
        .store
        .reject_proposal_with_reason(&workspace_id, &proposal_id, reason)?;
    if let Some(mut p) = rt.store.get(&workspace_id) {
        rt.store.refresh_attention(&mut p);
        let _ = rt.store.put(p.clone());
    }
    rt.emit(
        "proposal_changed",
        json!({ "projectId": workspace_id, "proposal": proposal }),
    );
    Ok(json!({ "proposal": proposal }))
}

#[tauri::command(async)]
pub fn evolution_set_proposal_status(
    rt: tauri::State<'_, Arc<Runtime>>,
    workspace_id: String,
    proposal_id: String,
    status: String,
) -> Result<Value, String> {
    rt.store
        .get(&workspace_id)
        .ok_or_else(|| "项目未开启进化".to_string())?;
    if !USER_PROPOSAL_STATUSES.contains(&status.as_str()) {
        return Err("提案状态非法（accepted/deferred/rejected/final）".into());
    }
    let proposal = rt
        .store
        .set_proposal_status(&workspace_id, &proposal_id, &status)?;
    if let Some(mut p) = rt.store.get(&workspace_id) {
        rt.store.refresh_attention(&mut p);
        let _ = rt.store.put(p.clone());
        // D62：走 project_changed()——载荷补 issueStats/状态归一（与 evolution_list 同形）
        rt.project_changed(&p);
    }
    Ok(json!({ "proposal": proposal }))
}

#[tauri::command(async)]
pub fn evolution_chat(
    rt: tauri::State<'_, Arc<Runtime>>,
    host: tauri::State<'_, Arc<AgentHost>>,
    assets: tauri::State<'_, Arc<crate::asset_grants::AssetGrants>>,
    app: AppHandle,
    workspace_id: String,
    text: String,
    attachments: Option<Value>,
) -> Result<Value, String> {
    let list: Vec<Value> = attachments
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default();
    // 附件校验同 agent_input：路径存在且是普通文件；每条消息 ≤20 个（只传本机路径引用）
    const MAX_ATTACHMENTS: usize = 20;
    if list.len() > MAX_ATTACHMENTS {
        return Err(format!(
            "附件过多：{} 个（上限 {MAX_ATTACHMENTS} 个）",
            list.len()
        ));
    }
    let mut image_paths: Vec<String> = Vec::new();
    for a in &list {
        let path = a["path"].as_str().unwrap_or_default();
        let meta = std::fs::metadata(path).map_err(|_| format!("附件不存在：{path}"))?;
        if !meta.is_file() {
            return Err(format!("附件不是普通文件：{path}"));
        }
        if a["kind"].as_str() == Some("image") {
            image_paths.push(path.to_string());
        }
    }
    let res = rt.chat(&host, &workspace_id, &text, list)?;
    // 图片显示授权登记（与 agent_input 同口径：气泡缩略图/重启后历史回放）
    if !image_paths.is_empty() {
        let sid = res["round"]["sessionId"]
            .as_str()
            .map(str::to_string)
            .or_else(|| {
                rt.store
                    .get(&workspace_id)
                    .and_then(|p| p.resident_session_id)
            })
            .unwrap_or_default();
        if !sid.is_empty() {
            assets.grant_session(&sid, &image_paths);
            crate::asset_grants::allow_scope(&app, &image_paths);
        }
    }
    Ok(res)
}

#[tauri::command(async)]
pub fn evolution_get(
    rt: tauri::State<'_, Arc<Runtime>>,
    workspace_id: String,
) -> Result<Value, String> {
    rt.get(&workspace_id)
}

/// v4 §1：事项视图（派生列表；全览用 evolution_get 里的同一份）
#[tauri::command(async)]
pub fn evolution_issues(
    rt: tauri::State<'_, Arc<Runtime>>,
    workspace_id: String,
) -> Result<Value, String> {
    let issues = rt.store.issues(&workspace_id);
    Ok(json!({ "issues": issues }))
}

#[tauri::command(async)]
pub fn evolution_cancel_round(
    rt: tauri::State<'_, Arc<Runtime>>,
    host: tauri::State<'_, Arc<AgentHost>>,
    workspace_id: String,
) -> Result<Value, String> {
    Ok(json!({ "project": rt.cancel_round(&host, &workspace_id)? }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use store::ROUNDS_KEEP_PER_PROJECT;

    fn tmp_store() -> (Arc<Store>, PathBuf) {
        let dir = std::env::temp_dir().join(format!("bbc-evo-test-{}", uuid::Uuid::new_v4()));
        let s = Store::new();
        s.rebind(Some(dir.clone()));
        (s, dir)
    }

    fn project(id: &str) -> EvolutionProject {
        let mut p = EvolutionProject::new(id, "/tmp/x", "x", 1_000);
        p.status = "sleeping".into();
        p.enabled = true;
        p.initialized_at = Some(1_000);
        p
    }

    fn intent(mode: &str, after: Option<i64>, at: Option<i64>) -> NextWakeup {
        NextWakeup {
            mode: mode.into(),
            at,
            after_seconds: after,
            reason: "r".into(),
            focus: String::new(),
            decision_ids: vec![],
        }
    }

    const NOW: i64 = 1_700_000_000_000;

    #[test]
    fn project_json_roundtrip_and_tolerant_read() {
        let (s, dir) = tmp_store();
        let mut p = project("ws-1");
        p.vision = "成为内部标准".into();
        s.put(p.clone()).unwrap();
        let on_disk: Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join("evolution/projects/ws-1/project.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(on_disk["workspaceId"], "ws-1");
        assert_eq!(on_disk["tendency"], 3);
        assert!(on_disk["nextWakeup"].is_null());
        // 只有一个键的残缺文件也能读（serde default 容错）
        let dir2 = dir.join("evolution/projects/ws-2");
        std::fs::create_dir_all(&dir2).unwrap();
        std::fs::write(dir2.join("project.json"), r#"{"workspaceId":"ws-2"}"#).unwrap();
        let (ps, _) = Store::load_from(Some(&dir));
        let p2 = ps.get("ws-2").unwrap();
        assert_eq!(p2.name, "");
        assert_eq!(p2.mode, "");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn rounds_jsonl_upsert_keeps_200() {
        let (s, dir) = tmp_store();
        for i in 0..(ROUNDS_KEEP_PER_PROJECT + 5) {
            let mut r = RoundRecord::default();
            r.id = format!("er-{i}");
            r.project_id = "ws-r".into();
            r.started_at = i as i64;
            s.upsert_round(r).unwrap();
        }
        let v = s.rounds_of("ws-r");
        assert_eq!(v.len(), ROUNDS_KEEP_PER_PROJECT);
        // 205 → 保最后 200（er-5..er-204）
        assert_eq!(v[0].id, "er-5");
        // 在保留窗口内的 id 再 upsert = 原位更新、条数不变
        let mut r = RoundRecord::default();
        r.id = "er-100".into();
        r.project_id = "ws-r".into();
        r.summary = "updated".into();
        s.upsert_round(r).unwrap();
        let v = s.rounds_of("ws-r");
        assert_eq!(v.len(), ROUNDS_KEEP_PER_PROJECT);
        assert_eq!(s.round_by_id("ws-r", "er-100").unwrap().summary, "updated");
        let lines =
            std::fs::read_to_string(dir.join("evolution/projects/ws-r/rounds.jsonl")).unwrap();
        assert_eq!(lines.lines().count(), ROUNDS_KEEP_PER_PROJECT);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// v2 §3.3：壳/RT 两侧 `budget_for` 同口径锁定（RT 侧在 bbrt-tools/builtin/evolution.rs，
    /// 壳侧算 budget_view 给前端；两处任一改动必须同步）
    #[test]
    fn budget_table_matches_rt_side() {
        assert_eq!(store::budget_for(1), (0, 2, 0));
        assert_eq!(store::budget_for(2), (1, 3, 0));
        assert_eq!(store::budget_for(3), (2, 4, 1));
        assert_eq!(store::budget_for(4), (3, 6, 2));
        assert_eq!(store::budget_for(5), (4, 8, 3));
        assert_eq!(store::budget_for(0), (2, 4, 1), "表外按 3");
        assert_eq!(store::budget_for(9), (2, 4, 1), "表外按 3");
    }

    #[test]
    fn next_wakeup_after_with_backoff() {
        let w = intent("after", Some(3600), None);
        assert_eq!(compute_next_wakeup(&w, NOW, 0), Some(NOW + 3_600_000));
        assert_eq!(compute_next_wakeup(&w, NOW, 1), Some(NOW + 3_600_000));
        // streak≥2：×streak
        assert_eq!(compute_next_wakeup(&w, NOW, 2), Some(NOW + 7_200_000));
        assert_eq!(compute_next_wakeup(&w, NOW, 5), Some(NOW + 18_000_000));
        // 封顶 7 天（1 天 ×30 → 7 天）
        let d = intent("after", Some(86_400), None);
        assert_eq!(compute_next_wakeup(&d, NOW, 30), Some(NOW + 7 * 86_400_000));
        // 下限 60s
        let tiny = intent("after", Some(1), None);
        assert_eq!(compute_next_wakeup(&tiny, NOW, 0), Some(NOW + 60_000));
    }

    #[test]
    fn next_wakeup_at_clamped_and_on_decision_none() {
        // at 太近 → now+60s；太远 → now+30d
        assert_eq!(
            compute_next_wakeup(&intent("at", None, Some(NOW - 5)), NOW, 0),
            Some(NOW + WAKE_MIN_MS)
        );
        assert_eq!(
            compute_next_wakeup(&intent("at", None, Some(NOW + 40 * 86_400_000)), NOW, 0),
            Some(NOW + WAKE_MAX_MS)
        );
        let in_range = NOW + 3_600_000;
        assert_eq!(
            compute_next_wakeup(&intent("at", None, Some(in_range)), NOW, 0),
            Some(in_range)
        );
        assert_eq!(
            compute_next_wakeup(&intent("on_decision", None, None), NOW, 0),
            None
        );
    }

    #[test]
    fn decide_wake_only_when_waiting_and_registered() {
        let mut p = project("ws-d");
        p.status = "waiting_event".into();
        p.next_wakeup = Some(NextWakeup {
            mode: "on_decision".into(),
            decision_ids: vec!["D-001".into(), "D-002".into()],
            ..Default::default()
        });
        assert!(should_wake_on_decision(&p, "D-001"));
        assert!(!should_wake_on_decision(&p, "D-003"));
        p.status = "sleeping".into();
        assert!(!should_wake_on_decision(&p, "D-001"));
    }

    #[test]
    fn settle_three_branches() {
        let (rt, dir) = rt_with_dir();
        // A：有 roundEnd（after 意图）→ sleeping + 绝对 at + lastRound
        let mut p = project("ws-a");
        p.status = "running".into();
        p.active_round_id = Some("er-a".into());
        p.active_session_id = Some("sess_a".into());
        rt.store.put(p.clone()).unwrap();
        let mut r = RoundRecord::default();
        r.id = "er-a".into();
        r.project_id = "ws-a".into();
        r.started_at = NOW - 1000;
        r.session_id = "sess_a".into();
        rt.store.upsert_round(r).unwrap();
        write_state(
            &dir,
            "ws-a",
            r#"{"roundEnd":{"at":__NOW__,"outcome":"researched","summary":"读懂了模块","reason":"","nextWakeup":{"mode":"after","afterSeconds":3600,"reason":"r","focus":""}}}"#,
        );
        rt.settle("ws-a");
        let p = rt.store.get("ws-a").unwrap();
        assert_eq!(p.status, "sleeping");
        assert_eq!(p.no_action_streak, 0);
        let at = p.next_wakeup.as_ref().unwrap().at.unwrap();
        assert!(at > 0);
        assert_eq!(p.last_round.as_ref().unwrap().outcome, "researched");
        let r = rt.store.round_by_id("ws-a", "er-a").unwrap();
        assert!(r.finished);
        assert_eq!(r.outcome.as_deref(), Some("researched"));
        assert!(rt.sessions.lock().unwrap().is_empty());

        // B：无 roundEnd → blocked + 一小时后重试
        let mut p = project("ws-b");
        p.status = "running".into();
        p.active_round_id = Some("er-b".into());
        p.active_session_id = Some("sess_b".into());
        rt.store.put(p.clone()).unwrap();
        let mut r = RoundRecord::default();
        r.id = "er-b".into();
        r.project_id = "ws-b".into();
        r.started_at = NOW;
        rt.store.upsert_round(r).unwrap();
        rt.settle("ws-b");
        let p = rt.store.get("ws-b").unwrap();
        assert_eq!(p.status, "sleeping");
        let r = rt.store.round_by_id("ws-b", "er-b").unwrap();
        assert_eq!(r.outcome.as_deref(), Some("blocked"));
        assert_eq!(r.summary, NO_FINISH_SUMMARY);

        // C：roundEnd 过期（at < startedAt）→ 视同无 → blocked
        let mut p = project("ws-c");
        p.status = "running".into();
        p.active_round_id = Some("er-c".into());
        rt.store.put(p.clone()).unwrap();
        let mut r = RoundRecord::default();
        r.id = "er-c".into();
        r.project_id = "ws-c".into();
        r.started_at = 1_700_000_500_000;
        rt.store.upsert_round(r).unwrap();
        write_state(
            &dir,
            "ws-c",
            r#"{"roundEnd":{"at":1600000000000,"outcome":"researched","summary":"old","reason":"","nextWakeup":{"mode":"after","afterSeconds":3600,"reason":"r","focus":""}}}"#,
        );
        rt.settle("ws-c");
        let r = rt.store.round_by_id("ws-c", "er-c").unwrap();
        assert_eq!(r.outcome.as_deref(), Some("blocked"));

        // D：no_action 连续 → streak 递增；on_decision → waiting_event + 登记
        let mut p = project("ws-d");
        p.status = "running".into();
        p.active_round_id = Some("er-d".into());
        rt.store.put(p.clone()).unwrap();
        let mut r = RoundRecord::default();
        r.id = "er-d".into();
        r.project_id = "ws-d".into();
        r.started_at = NOW - 10;
        rt.store.upsert_round(r).unwrap();
        write_state(
            &dir,
            "ws-d",
            r#"{"roundEnd":{"at":__NOW__,"outcome":"no_action","summary":"无事","reason":"","nextWakeup":{"mode":"on_decision","decisionIds":["D-001"],"reason":"r","focus":""}}}"#,
        );
        rt.settle("ws-d");
        let p = rt.store.get("ws-d").unwrap();
        assert_eq!(p.no_action_streak, 1);
        assert_eq!(p.status, "waiting_event");
        assert!(p.next_wakeup.as_ref().unwrap().at.is_none());
        assert_eq!(
            p.next_wakeup.as_ref().unwrap().decision_ids,
            vec!["D-001".to_string()]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// v2 §2.5/§3.4：可见成果由壳算，退避看无可见成果——模型写一条小机会但无提案/决策/文档变更
    /// 仍算无成果；有提案进 final 算有成果；init 轮恒有成果；被中断恒无
    #[test]
    fn settle_visible_outcome_and_streak_backoff() {
        let (rt, dir) = rt_with_dir();
        // A：无成果（只有 no_action）→ visible=false，streak=1；第二次 → streak=2 且 at=after×2
        let mut p = project("ws-v");
        p.status = "running".into();
        p.active_round_id = Some("er-v1".into());
        p.initialized_at = Some(NOW - 100_000);
        rt.store.put(p.clone()).unwrap();
        let mut r = RoundRecord::default();
        r.id = "er-v1".into();
        r.project_id = "ws-v".into();
        r.trigger = "scheduled".into();
        r.started_at = NOW - 10;
        rt.store.upsert_round(r).unwrap();
        rt.doc_snapshot
            .lock()
            .unwrap()
            .insert("ws-v".into(), HashMap::new());
        write_state(
            &dir,
            "ws-v",
            r#"{"roundEnd":{"at":__NOW__,"outcome":"no_action","summary":"无事","reason":"","nextWakeup":{"mode":"after","afterSeconds":3600,"reason":"r","focus":""}}}"#,
        );
        rt.settle("ws-v");
        let p = rt.store.get("ws-v").unwrap();
        let r = rt.store.round_by_id("ws-v", "er-v1").unwrap();
        assert!(!r.visible_outcome);
        assert_eq!(p.no_visible_outcome_streak, 1);
        let at1 = p.next_wakeup.as_ref().unwrap().at.unwrap();
        let d1 = (at1 - (now_ms() + 3_600_000)).abs();
        assert!(d1 < 60_000, "streak=1 不退避（偏差 {d1}ms）");

        // 第二轮同样无成果 → streak=2 → after×2
        let mut p = rt.store.get("ws-v").unwrap();
        p.status = "running".into();
        p.active_round_id = Some("er-v2".into());
        p.next_wakeup = None;
        rt.store.put(p).unwrap();
        let mut r = RoundRecord::default();
        r.id = "er-v2".into();
        r.project_id = "ws-v".into();
        r.trigger = "scheduled".into();
        r.started_at = now_ms() - 10;
        rt.store.upsert_round(r).unwrap();
        rt.doc_snapshot
            .lock()
            .unwrap()
            .insert("ws-v".into(), HashMap::new());
        write_state(
            &dir,
            "ws-v",
            r#"{"roundEnd":{"at":__NOW__,"outcome":"researched","summary":"写了一条小机会","reason":"","nextWakeup":{"mode":"after","afterSeconds":3600,"reason":"r","focus":""}}}"#,
        );
        rt.settle("ws-v");
        let p = rt.store.get("ws-v").unwrap();
        assert_eq!(p.no_visible_outcome_streak, 2);
        let at2 = p.next_wakeup.as_ref().unwrap().at.unwrap();
        let d2 = (at2 - (now_ms() + 7_200_000)).abs();
        assert!(d2 < 60_000, "streak=2 → after×2（偏差 {d2}ms）");

        // B：有提案进 final → visible=true，streak 清零
        let mut p = rt.store.get("ws-v").unwrap();
        p.status = "running".into();
        p.active_round_id = Some("er-v3".into());
        p.next_wakeup = None;
        rt.store.put(p).unwrap();
        let r_start = now_ms() - 10;
        let mut r = RoundRecord::default();
        r.id = "er-v3".into();
        r.project_id = "ws-v".into();
        r.trigger = "scheduled".into();
        r.started_at = r_start;
        rt.store.upsert_round(r).unwrap();
        rt.doc_snapshot
            .lock()
            .unwrap()
            .insert("ws-v".into(), HashMap::new());
        let since = r_start + 1;
        let st = json!({
            "proposals": [{"id": "P-001", "status": "final", "opportunityId": "O-001", "title": "t", "createdAt": since, "updatedAt": since}],
            "roundEnd": {"at": now_ms(), "outcome": "proposed", "summary": "提案定稿", "reason": "",
                "nextWakeup": {"mode": "after", "afterSeconds": 3600, "reason": "r", "focus": ""}}
        });
        let dir_p = dir.join("evolution").join("projects").join("ws-v");
        std::fs::create_dir_all(&dir_p).unwrap();
        std::fs::write(dir_p.join("state.json"), st.to_string()).unwrap();
        rt.settle("ws-v");
        let p = rt.store.get("ws-v").unwrap();
        let r = rt.store.round_by_id("ws-v", "er-v3").unwrap();
        assert!(r.visible_outcome);
        assert_eq!(p.no_visible_outcome_streak, 0);

        // C：init 轮恒有成果（即使无提案）
        let mut p = project("ws-i");
        p.status = "running".into();
        p.active_round_id = Some("er-i".into());
        rt.store.put(p).unwrap();
        let mut r = RoundRecord::default();
        r.id = "er-i".into();
        r.project_id = "ws-i".into();
        r.trigger = "init".into();
        r.started_at = now_ms() - 10;
        rt.store.upsert_round(r).unwrap();
        write_state(
            &dir,
            "ws-i",
            r#"{"roundEnd":{"at":__NOW__,"outcome":"no_action","summary":"初始化","reason":"","nextWakeup":{"mode":"after","afterSeconds":3600,"reason":"r","focus":""}}}"#,
        );
        rt.settle("ws-i");
        let r = rt.store.round_by_id("ws-i", "er-i").unwrap();
        assert!(r.visible_outcome, "init 轮恒有成果");

        // D：new_opportunities 从 state 对账 origin_round
        let mut p = rt.store.get("ws-v").unwrap();
        p.status = "running".into();
        p.active_round_id = Some("er-v4".into());
        p.next_wakeup = None;
        rt.store.put(p).unwrap();
        let mut r = RoundRecord::default();
        r.id = "er-v4".into();
        r.project_id = "ws-v".into();
        r.trigger = "scheduled".into();
        r.started_at = now_ms() - 10;
        rt.store.upsert_round(r).unwrap();
        rt.doc_snapshot
            .lock()
            .unwrap()
            .insert("ws-v".into(), HashMap::new());
        let st = json!({
            "opportunities": [
                {"id": "O-1", "status": "investigating", "originRound": "er-v4"},
                {"id": "O-2", "status": "investigating", "originRound": "er-v1"}
            ],
            "roundEnd": {"at": now_ms(), "outcome": "discovered", "summary": "", "reason": "",
                "nextWakeup": {"mode": "after", "afterSeconds": 3600, "reason": "r", "focus": ""}}
        });
        std::fs::write(dir_p.join("state.json"), st.to_string()).unwrap();
        rt.settle("ws-v");
        let r = rt.store.round_by_id("ws-v", "er-v4").unwrap();
        assert_eq!(r.new_opportunities, 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// v8：tick 间隔两档——彻底空闲睡满 5 分钟，有待办收紧到 30 秒
    #[test]
    fn wait_ms_idles_5min_and_tightens_to_30s_with_pending_work() {
        let rt = Runtime::new_for_test();
        assert_eq!(rt.wait_ms(), TICK_IDLE_MAX_MS);
        rt.pending_work
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(rt.wait_ms(), TICK_BUSY_MAX_MS);
        rt.pending_work
            .store(false, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(rt.wait_ms(), TICK_IDLE_MAX_MS);
    }

    /// v2 §3.1：并发闸——max=1 时第二个到期项目进 queue 不起；project_tree_changed 只看顶层+一层
    #[test]
    fn tick_concurrency_gate_queues_and_scheduler_json() {
        let (rt, dir) = rt_with_dir();
        let mut cfg = SchedulerConfig {
            max_concurrent_running: 1,
            queue: vec![],
            ..Default::default()
        };
        cfg.save(&dir).unwrap();
        *rt.scheduler.lock().unwrap() = Some(cfg);
        // 一个已在 running（占满 1 槽），另一个到期 → 入队
        let mut a = project("ws-a");
        a.status = "running".into();
        a.active_round_id = Some("er-a".into());
        rt.store.put(a).unwrap();
        let mut b = project("ws-b");
        b.status = "sleeping".into();
        b.next_wakeup = Some(NextWakeup {
            mode: "after".into(),
            at: Some(now_ms() - 5_000),
            after_seconds: Some(60),
            reason: "r".into(),
            focus: String::new(),
            decision_ids: vec![],
        });
        rt.store.put(b).unwrap();
        // 只跑 queue 计算，不起会话：wake 需要 host——这里直接验证入队逻辑
        let running = rt
            .store
            .all()
            .iter()
            .filter(|p| p.enabled && p.status == "running")
            .count() as u32;
        assert_eq!(running, 1);
        let max = rt
            .scheduler
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .max_concurrent_running;
        assert_eq!(max.saturating_sub(running), 0, "满槽");
        rt.set_queue(vec!["ws-b".into()]);
        let on_disk: SchedulerConfig = SchedulerConfig::load(&dir);
        assert_eq!(on_disk.queue, vec!["ws-b".to_string()]);
        // project_tree_changed：新目录无变化 → false；touch 一个文件 → true；生成目录不算
        let proj = dir.join("proj");
        std::fs::create_dir_all(proj.join("node_modules")).unwrap();
        let since = now_ms() - 60_000;
        assert!(!project_tree_changed(&proj, since));
        std::fs::write(proj.join("node_modules").join("x.js"), "x").unwrap();
        assert!(!project_tree_changed(&proj, since), "node_modules 不计");
        std::fs::write(proj.join("README.md"), "x").unwrap();
        assert!(project_tree_changed(&proj, since), "顶层文件变化计");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// v2.1 §3.5/§2.3：提案共创三件——补充回 shaping 且已定稿拒、「方向不对」理由进 note、
    /// settle 对账 Review 的 run_id（不在本轮评审子 agent 集合 → verified=false）
    #[test]
    fn proposal_comment_reject_and_review_verification() {
        let (rt, dir) = rt_with_dir();
        let p = project("ws-c");
        rt.store.put(p).unwrap();
        let dir_p = dir.join("evolution").join("projects").join("ws-c");
        std::fs::create_dir_all(&dir_p).unwrap();
        let st = json!({
            "proposals": [
                {"id": "P-001", "status": "reviewing", "opportunityId": "O-001", "title": "t", "createdAt": 1, "updatedAt": 1},
                {"id": "P-002", "status": "final", "opportunityId": "O-001", "title": "t2", "createdAt": 1, "updatedAt": 1}
            ]
        });
        std::fs::write(dir_p.join("state.json"), st.to_string()).unwrap();

        // 补充：reviewing → shaping，追加 userComments
        let p1 = rt
            .store
            .add_proposal_comment("ws-c", "P-001", "折叠态要能看到待处理数")
            .unwrap();
        assert_eq!(p1["status"], "shaping");
        assert_eq!(p1["userComments"].as_array().unwrap().len(), 1);
        assert_eq!(p1["userComments"][0]["consumedRound"], Value::Null);
        // 已 final 的拒
        let err = rt
            .store
            .add_proposal_comment("ws-c", "P-002", "x")
            .unwrap_err();
        assert!(err.contains("已final"), "{err}");

        // 方向不对：rejected + note 前缀
        let p2 = rt
            .store
            .reject_proposal_with_reason("ws-c", "P-001", "不该按项目分，该按状态分")
            .unwrap();
        assert_eq!(p2["status"], "rejected");
        assert_eq!(p2["note"], "用户否决：不该按项目分，该按状态分");

        // Review 对账：本轮 er-1 的两个 Review，run_id 一个命中一个编造
        let st = json!({
            "proposals": [{
                "id": "P-003", "status": "reviewing", "opportunityId": "O-001", "title": "t3", "createdAt": 1, "updatedAt": 1,
                "reviews": [
                    {"at": 1, "runId": "agent-real", "roundId": "er-1", "verdict": "approve", "objections": [], "addressed": []},
                    {"at": 2, "runId": "agent-fake", "roundId": "er-1", "verdict": "approve", "objections": [], "addressed": []},
                    {"at": 3, "runId": "agent-fake", "roundId": "er-0", "verdict": "approve", "objections": [], "addressed": []}
                ]
            }]
        });
        std::fs::write(dir_p.join("state.json"), st.to_string()).unwrap();
        rt.store
            .verify_proposal_reviews("ws-c", "er-1", &["agent-real".into()]);
        let st: Value =
            serde_json::from_str(&std::fs::read_to_string(dir_p.join("state.json")).unwrap())
                .unwrap();
        let reviews = st["proposals"][0]["reviews"].as_array().unwrap();
        assert_eq!(
            reviews[0]["verified"],
            Value::Bool(true),
            "本轮真评审 → true"
        );
        assert_eq!(
            reviews[1]["verified"],
            Value::Bool(false),
            "本轮编造 → false"
        );
        assert_eq!(reviews[2]["verified"], Value::Null, "非本轮不动");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// v3 A2：轻回合（后台回报）——settle 不要求 finish_round、保留原 nextWakeup、不计退避
    #[test]
    fn settle_light_round_restores_wakeup_and_skips_streak() {
        let (rt, dir) = rt_with_dir();
        let mut p = project("ws-l");
        p.status = "running".into();
        p.initialized_at = Some(NOW - 100_000);
        p.no_visible_outcome_streak = 2;
        p.active_round_id = Some("er-l".into());
        let saved = NextWakeup {
            mode: "after".into(),
            at: Some(now_ms() + 7_200_000),
            after_seconds: Some(7200),
            reason: "r".into(),
            focus: String::new(),
            decision_ids: vec![],
        };
        p.next_wakeup_before_light = Some(saved.clone());
        p.next_wakeup = None;
        rt.store.put(p).unwrap();
        let mut r = RoundRecord::default();
        r.id = "er-l".into();
        r.project_id = "ws-l".into();
        r.trigger = "subagent_report".into();
        r.started_at = now_ms() - 10;
        rt.store.upsert_round(r).unwrap();
        // state.json 无 roundEnd（轻回合不调 finish_round）
        write_state(&dir, "ws-l", r#"{"roundEnd":null}"#);
        rt.settle("ws-l");
        let p = rt.store.get("ws-l").unwrap();
        let r = rt.store.round_by_id("ws-l", "er-l").unwrap();
        assert_eq!(r.outcome.as_deref(), Some("report"));
        assert!(r.finished);
        assert_eq!(p.status, "sleeping");
        assert_eq!(p.next_wakeup, Some(saved), "轻回合恢复原 nextWakeup");
        assert_eq!(p.no_visible_outcome_streak, 2, "轻回合不动退避 streak");
        assert!(p.next_wakeup_before_light.is_none());
        assert!(p.active_round_id.is_none());
        // waiting_event 恢复
        let mut p = rt.store.get("ws-l").unwrap();
        p.status = "running".into();
        p.active_round_id = Some("er-l2".into());
        p.next_wakeup = None;
        p.next_wakeup_before_light = Some(NextWakeup {
            mode: "on_decision".into(),
            at: None,
            after_seconds: None,
            reason: "r".into(),
            focus: String::new(),
            decision_ids: vec!["D-1".into()],
        });
        rt.store.put(p).unwrap();
        let mut r = RoundRecord::default();
        r.id = "er-l2".into();
        r.project_id = "ws-l".into();
        r.trigger = "patrol".into();
        r.started_at = now_ms() - 10;
        rt.store.upsert_round(r).unwrap();
        rt.settle("ws-l");
        let p = rt.store.get("ws-l").unwrap();
        let r = rt.store.round_by_id("ws-l", "er-l2").unwrap();
        assert_eq!(p.status, "waiting_event");
        assert_eq!(r.outcome.as_deref(), Some("patrol"));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// D57 v8 §3：事项动态那一轮收口——正常完成 → done；被中断（超时）→ 退回重试（不丢）
    #[test]
    fn settle_issue_notice_round_marks_done_or_retries() {
        let (rt, dir) = rt_with_dir();
        let pdir = dir.join("evolution/projects/ws-n");
        std::fs::create_dir_all(&pdir).unwrap();
        let mut p = project("ws-n");
        p.lead_session = true;
        p.status = "running".into();
        p.active_round_id = Some("er-n1".into());
        p.active_session_id = Some("sess-n".into());
        rt.store.put(p).unwrap();
        let n =
            notify::enqueue(&pdir, notify::KIND_DONE, "I-007", "【事项动态】x", now_ms()).unwrap();
        let _ = notify::next_pending(&pdir, now_ms()).unwrap();
        notify::mark_processing(&pdir, &n.id, "er-n1", now_ms());
        let mut r = RoundRecord::default();
        r.id = "er-n1".into();
        r.project_id = "ws-n".into();
        r.trigger = notify::KIND_DONE.into();
        r.started_at = now_ms() - 10;
        rt.store.upsert_round(r).unwrap();
        write_state(&dir, "ws-n", r#"{"roundEnd":null}"#);
        rt.settle("ws-n");
        let got = notify::read(&pdir)
            .into_iter()
            .find(|x| x.id == n.id)
            .unwrap();
        assert_eq!(got.state, "done", "正常收口 → done");
        assert_eq!(got.round_id, "er-n1");

        // 被超时中断 → 退回 pending（attempts+1），下个 tick 再发
        let mut p = rt.store.get("ws-n").unwrap();
        p.status = "running".into();
        p.active_round_id = Some("er-n2".into());
        p.active_session_id = Some("sess-n".into());
        rt.store.put(p).unwrap();
        let m = notify::enqueue(
            &pdir,
            notify::KIND_BLOCKED,
            "I-008",
            "【事项动态】y",
            now_ms(),
        )
        .unwrap();
        let _ = notify::next_pending(&pdir, now_ms()).unwrap();
        notify::mark_processing(&pdir, &m.id, "er-n2", now_ms());
        let mut r = RoundRecord::default();
        r.id = "er-n2".into();
        r.project_id = "ws-n".into();
        r.trigger = notify::KIND_BLOCKED.into();
        r.started_at = now_ms() - 10;
        rt.store.upsert_round(r).unwrap();
        rt.interrupt_reason
            .lock()
            .unwrap()
            .insert("sess-n".into(), TIMEOUT_REASON.into());
        rt.settle("ws-n");
        let got = notify::read(&pdir)
            .into_iter()
            .find(|x| x.id == m.id)
            .unwrap();
        assert_eq!(got.state, "pending", "被中断不标 done");
        assert_eq!(got.attempts, 1);
        assert!(got.note.contains("中断"), "{}", got.note);
        let _ = std::fs::remove_dir_all(dir);
    }
    /// v5.1 核心修复：lead 场景没有 evolution_finish_round——chat / scheduled 轮 state.json
    /// 无 roundEnd 时**不能再标 blocked 一小时重试**。chat 保留原唤醒；scheduled 按可见成果
    /// （本轮 issues.json 有动过）定下次唤醒；init 落 initializedAt
    #[test]
    fn settle_lead_round_never_blocks_without_finish_round() {
        let (rt, dir) = rt_with_dir();
        // chat 轮：保留原唤醒，不 blocked
        let mut p = project("ws-l");
        p.lead_session = true;
        p.status = "running".into();
        p.initialized_at = Some(NOW - 100_000);
        p.active_round_id = Some("er-c".into());
        let saved = NextWakeup {
            mode: "after".into(),
            at: Some(now_ms() + 3_600_000),
            after_seconds: Some(3600),
            reason: "r".into(),
            focus: String::new(),
            decision_ids: vec![],
        };
        p.next_wakeup_before_light = Some(saved.clone());
        rt.store.put(p).unwrap();
        let mut r = RoundRecord::default();
        r.id = "er-c".into();
        r.project_id = "ws-l".into();
        r.trigger = "chat".into();
        r.started_at = now_ms() - 10;
        rt.store.upsert_round(r).unwrap();
        write_state(&dir, "ws-l", r#"{"roundEnd":null}"#);
        rt.settle("ws-l");
        let p = rt.store.get("ws-l").unwrap();
        let r = rt.store.round_by_id("ws-l", "er-c").unwrap();
        assert!(r.finished);
        assert_ne!(r.outcome.as_deref(), Some("blocked"), "lead chat 轮不能因为没有 finish_round 就 blocked");
        assert_eq!(p.status, "sleeping");
        assert_eq!(p.next_wakeup, Some(saved), "chat 保留原唤醒");
        assert!(p.active_round_id.is_none());

        // scheduled 轮（无 roundEnd）：本轮 issues.json 有事项被改过 → 有进展 → 排下次唤醒
        let mut p = rt.store.get("ws-l").unwrap();
        p.status = "running".into();
        p.active_round_id = Some("er-s".into());
        p.next_wakeup = None;
        p.no_visible_outcome_streak = 0;
        rt.store.put(p).unwrap();
        let mut r = RoundRecord::default();
        r.id = "er-s".into();
        r.project_id = "ws-l".into();
        r.trigger = "scheduled".into();
        r.started_at = now_ms() - 10;
        rt.store.upsert_round(r).unwrap();
        let dir_p = dir.join("evolution").join("projects").join("ws-l");
        std::fs::create_dir_all(&dir_p).unwrap();
        std::fs::write(
            dir_p.join("issues.json"),
            json!([{"id": "I-1", "createdAt": now_ms(), "updatedAt": now_ms()}]).to_string(),
        )
        .unwrap();
        rt.settle("ws-l");
        let p = rt.store.get("ws-l").unwrap();
        let r = rt.store.round_by_id("ws-l", "er-s").unwrap();
        assert_ne!(r.outcome.as_deref(), Some("blocked"));
        assert_eq!(p.status, "sleeping");
        let w = p.next_wakeup.as_ref().expect("scheduled 轮要排下次唤醒");
        assert!(w.at.unwrap() > now_ms());
        assert_eq!(p.no_visible_outcome_streak, 0, "有进展清零");
        assert_eq!(p.last_round.as_ref().map(|l| l.outcome.as_str()), Some("progress"));

        // scheduled 轮无进展 → streak +1、下次唤醒退避
        let mut p = rt.store.get("ws-l").unwrap();
        p.status = "running".into();
        p.active_round_id = Some("er-s2".into());
        p.next_wakeup = None;
        rt.store.put(p).unwrap();
        let mut r = RoundRecord::default();
        r.id = "er-s2".into();
        r.project_id = "ws-l".into();
        r.trigger = "scheduled".into();
        r.started_at = now_ms() + 5;
        rt.store.upsert_round(r).unwrap();
        rt.settle("ws-l");
        let p = rt.store.get("ws-l").unwrap();
        assert_eq!(p.no_visible_outcome_streak, 1, "无进展 streak+1");
        assert!(p.next_wakeup.is_some(), "也要排下次，不 blocked");

        // init 轮：落 initializedAt
        let mut p = rt.store.get("ws-l").unwrap();
        p.lead_session = true;
        p.status = "running".into();
        p.initialized_at = None;
        p.active_round_id = Some("er-i".into());
        p.next_wakeup = None;
        rt.store.put(p).unwrap();
        let mut r = RoundRecord::default();
        r.id = "er-i".into();
        r.project_id = "ws-l".into();
        r.trigger = "init".into();
        r.started_at = now_ms() + 10;
        rt.store.upsert_round(r).unwrap();
        rt.settle("ws-l");
        let p = rt.store.get("ws-l").unwrap();
        assert!(p.initialized_at.is_some(), "init 轮落 initializedAt");
        assert!(p.next_wakeup.is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// v3 C：实施——非 final 拒；final 建隔离 worktree（本地 git 仓）→ 实施轮 trigger=implement、
    /// 常驻会话不被实施轮覆盖（本测试无 host，只测前置校验与 worktree 命令拼装不跑）
    #[test]
    fn implement_requires_final_proposal() {
        let (rt, dir) = rt_with_dir();
        let p = project("ws-i");
        rt.store.put(p).unwrap();
        let dir_p = dir.join("evolution").join("projects").join("ws-i");
        std::fs::create_dir_all(&dir_p).unwrap();
        let st = json!({"proposals": [
            {"id": "P-001", "status": "shaping", "opportunityId": "O-001", "title": "t", "createdAt": 1, "updatedAt": 1},
            {"id": "P-002", "status": "final", "opportunityId": "O-001", "title": "t2", "createdAt": 1, "updatedAt": 1}
        ]});
        std::fs::write(dir_p.join("state.json"), st.to_string()).unwrap();
        // 非 final 拒（不碰 host：校验在 wake 之前）
        let host = AgentHost::new(std::env::temp_dir(), Arc::new(|_: Value| {}));
        let err = rt.implement(&host, "ws-i", "P-001").unwrap_err();
        assert!(err.contains("只有 final"), "{err}");
        let err = rt.implement(&host, "ws-i", "P-999").unwrap_err();
        assert!(err.contains("不存在"), "{err}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// v2 §2.5：文档实质变更按行多重集差 ≥10 行算
    #[test]
    fn diff_lines_multiset() {
        assert_eq!(diff_lines("a\nb\n", "a\nb\n"), 0);
        assert_eq!(diff_lines("a\nb\n", "a\nc\n"), 2);
        let big: String = (0..12).map(|i| format!("line {i}\n")).collect();
        assert_eq!(diff_lines("", &big), 12);
        assert_eq!(diff_lines(&big, ""), 12);
        assert_eq!(diff_lines(&big, &big), 0);
    }

    /// 可测运行时：事件丢弃，Store 绑到临时目录
    fn rt_with_dir() -> (Arc<Runtime>, PathBuf) {
        let rt = Runtime::new_for_test();
        let dir = std::env::temp_dir().join(format!("bbc-evo-test-{}", uuid::Uuid::new_v4()));
        rt.store.rebind(Some(dir.clone()));
        (rt, dir)
    }

    /// D62：issue_stats 聚合——processing（事项会话在跑 / 执行体在跑）、judging（收口等判定）、
    /// waiting（runState=waiting_decision）；左栏「需要决定 / 事项运行」chips 的数据源。
    #[test]
    fn issue_stats_counts_processing_judging_and_waiting() {
        let (rt, dir) = rt_with_dir();
        rt.store.put(project("ws-stats")).unwrap();
        let proj = dir.join("evolution/projects/ws-stats");
        std::fs::create_dir_all(&proj).unwrap();
        // 事项：I-1 会话在跑（processing）、I-2 收口等判定（judging）、I-3 等你决定、I-4 闲着
        std::fs::write(
            workers::project_file(&proj, "issues.json"),
            serde_json::to_string_pretty(&json!([
                {"id": "I-1", "title": "a", "stage": "investigating", "runState": "running", "updatedAt": 1},
                {"id": "I-2", "title": "b", "stage": "investigating", "runState": "idle", "updatedAt": 1},
                {"id": "I-3", "title": "c", "stage": "reviewing", "runState": "waiting_decision", "updatedAt": 1},
                {"id": "I-4", "title": "d", "stage": "received", "runState": "idle", "updatedAt": 1},
            ]))
            .unwrap(),
        )
        .unwrap();
        let mut sess = std::collections::HashMap::new();
        for (iid, sid) in [("I-1", "sess-1"), ("I-2", "sess-2")] {
            sess.insert(
                iid.to_string(),
                judge::IssueSession {
                    issue_id: iid.to_string(),
                    session_id: sid.to_string(),
                    updated_at: 1,
                    ..Default::default()
                },
            );
        }
        judge::write_sessions(&proj, &sess).unwrap();
        rt.session_states
            .lock()
            .unwrap()
            .insert("sess-1".into(), "running".into());
        // I-2 收口 → digest 标 idle（走真实入口，顺带覆盖 notify 分支——项目在 store 里）
        rt.mark_issue_idle("sess-2", "idle");
        let stats = rt.issue_stats("ws-stats");
        assert_eq!(stats["processing"], json!(1));
        assert_eq!(stats["judging"], json!(1));
        assert_eq!(stats["waiting"], json!(1));
        // 没登记事项的项目 → 全 0（不报错）
        let empty = rt.issue_stats("ws-none");
        assert_eq!(empty["processing"], json!(0));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 2026-12-28：用户对话排队落盘 pending-chats.json——进程退出/重启不丢，
    /// 同一用户重登后回灌；不同用户不串
    #[test]
    fn pending_chats_persist_and_reload() {
        let (rt, dir) = rt_with_dir();
        let mut p = project("ws-q");
        p.status = "running".into();
        p.active_round_id = Some("er-1".into());
        rt.store.put(p).unwrap();
        rt.pending_chats.lock().unwrap().push(PendingChat {
            workspace_id: "ws-q".into(),
            text: "补充：这个也修一下".into(),
            attachments: vec![],
            at: 123,
        });
        rt.persist_pending_chats("ws-q");
        let path = dir
            .join("evolution/projects/ws-q/pending-chats.json");
        assert!(path.exists());
        // 模拟重启：新 Runtime 读盘回灌
        let rt2 = Runtime::new_for_test();
        rt2.store.rebind(Some(dir.clone()));
        rt2.load_pending_chats();
        {
            let q = rt2.pending_chats.lock().unwrap();
            assert_eq!(q.len(), 1);
            assert_eq!(q[0].text, "补充：这个也修一下");
            assert_eq!(q[0].workspace_id, "ws-q");
        }
        // 同一条再加载一次不重复
        rt2.load_pending_chats();
        assert_eq!(rt2.pending_chats.lock().unwrap().len(), 1);
        // 队列空 → 文件删掉
        rt2.pending_chats.lock().unwrap().clear();
        rt2.persist_pending_chats("ws-q");
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 事件旁路字段口径锁定（2026-12-21 集成复核发现）：dispatch 收到的是
    /// agent_bridge::normalize_event 归一后的 **snake_case** 载荷（sub_id/task_digest），
    /// 不是协议 camelCase——首版按 camelCase 读，run_id 恒空、join 匹配不到 agent
    /// 重复追加。此测试用生产形态的 snake_case 载荷锁死口径
    #[test]
    fn dispatch_reads_snake_cased_payload_and_fills_round_agents() {
        let dir = std::env::temp_dir().join(format!("bbc-evo-test-{}", uuid::Uuid::new_v4()));
        let emitted = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink: EventSink = {
            let emitted = emitted.clone();
            Arc::new(move |kind: &str, payload: Value| {
                if kind == "trace" {
                    assert_eq!(payload["projectId"], "ws-s");
                }
                emitted.lock().unwrap().push(kind.to_string());
            })
        };
        let rt = Runtime::with_sink(sink);
        rt.store.rebind(Some(dir.clone()));
        let mut p = project("ws-s");
        p.status = "running".into();
        p.active_round_id = Some("er-s".into());
        p.active_session_id = Some("sess_s".into());
        rt.store.put(p).unwrap();
        let mut r = RoundRecord::default();
        r.id = "er-s".into();
        r.project_id = "ws-s".into();
        r.session_id = "sess_s".into();
        r.started_at = now_ms() - 1;
        rt.store.upsert_round(r).unwrap();
        rt.sessions
            .lock()
            .unwrap()
            .insert("sess_s".into(), "ws-s".into());
        // 非本项目会话：忽略
        rt.dispatch(&json!({"type": "subagent.spawn", "session_id": "sess_other", "sub_id": "x"}));
        // spawn（snake_case 生产形态）
        rt.dispatch(&json!({
            "type": "subagent.spawn", "session_id": "sess_s", "sub_id": "agent-1",
            "task_digest": "检查结果集", "role": "技术分析", "kind": "explorer", "task": "…"
        }));
        let r = rt.store.round_by_id("ws-s", "er-s").unwrap();
        assert_eq!(r.agents.len(), 1, "非本项目会话不计数");
        assert_eq!(r.agents[0].run_id, "agent-1");
        assert_eq!(r.agents[0].role, "技术分析");
        assert_eq!(r.agents[0].kind, "explorer");
        assert_eq!(r.agents[0].summary, "检查结果集");
        // join：按 sub_id 命中已有 agent，不重复追加
        rt.dispatch(&json!({
            "type": "subagent.join", "session_id": "sess_s",
            "results": [{"sub_id": "agent-1", "ok": true, "summary": "可复用缓存"}]
        }));
        let r = rt.store.round_by_id("ws-s", "er-s").unwrap();
        assert_eq!(r.agents.len(), 1, "join 命中已有 agent 不追加");
        assert!(r.agents[0].ok);
        assert_eq!(r.agents[0].summary, "可复用缓存");
        // trace 类事件透传（带 projectId）
        rt.dispatch(&json!({"type": "subagent.trace", "session_id": "sess_s", "sub_id": "agent-1",
            "item": {"kind": "tool_call", "call_id": "c1", "tool": "read_file", "args_masked": "{}", "risk": "low"}}));
        rt.dispatch(&json!({"type": "tool.call", "session_id": "sess_s", "call_id": "c2", "tool": "evolution_context", "args": "{}", "risk": "low"}));
        // v2 §3.10：stream.done 累加 token 到本轮；非本项目会话不计
        rt.dispatch(&json!({"type": "stream.done", "session_id": "sess_other", "usage_in": 999, "usage_out": 999}));
        rt.dispatch(&json!({"type": "stream.done", "session_id": "sess_s", "finish": "tool_calls", "usage_in": 1200, "usage_out": 300, "cached_tokens": 100}));
        rt.dispatch(&json!({"type": "stream.done", "session_id": "sess_s", "finish": "stop", "usage_in": 800, "usage_out": 200}));
        let r = rt.store.round_by_id("ws-s", "er-s").unwrap();
        assert_eq!(r.tokens_in, 2000);
        assert_eq!(r.tokens_out, 500);
        let kinds = emitted.lock().unwrap().clone();
        assert_eq!(
            kinds,
            vec!["agent_spawned", "agent_joined", "trace", "trace"],
            "stream.done 不转发"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    fn write_state(dir: &Path, ws: &str, body: &str) {
        let d = dir.join("evolution/projects").join(ws);
        std::fs::create_dir_all(&d).unwrap();
        let body = body.replace("__NOW__", &now_ms().to_string());
        std::fs::write(d.join("state.json"), body).unwrap();
    }

    #[test]
    fn first_message_shapes() {
        let init = first_message("init", 1, None, "DB", "", 60, 6, false, 240);
        assert!(init.starts_with("【项目接手】"));
        assert!(init.contains("project_snapshot") && init.contains("project_doc_list"));
        assert!(!init.contains("evolution_"), "v5.1：lead 没有 evolution_* 工具，首条消息不能再要求它调");
        assert!(init.contains("本轮 ≤60 分钟"));
        assert!(init.contains("project_task_create"), "init 要派调查任务建认知");
        let chat = first_message(
            "chat",
            2,
            Some("  请关注性能  "),
            "DB",
            "",
            60,
            6,
            true,
            240,
        );
        // 用户对话轮：首条消息=用户原文（对话流展示的就是用户说的话；纪律在 lead 场景段）
        assert_eq!(chat, "请关注性能");
        let sched = first_message("scheduled", 3, None, "DB", "", 60, 6, true, 240);
        assert!(sched.contains("按计划的自主唤醒"));
        let goal = first_message("goal", 4, None, "DB", "", 60, 6, true, 240);
        assert!(goal.contains("用户更新了项目愿景"));
        // v6：patrol 的输入现在是「预筛 findings」，首条消息只做包装；checkback/catchup 原样透传
        let patrol = first_message("patrol", 5, Some("【巡检结果】发现 X"), "DB", "", 60, 6, true, 120);
        assert!(
            patrol.starts_with("【巡检结果】")
                && patrol.contains("发现 X")
                && patrol.contains("[quiet]")
                && patrol.contains("source=patrol")
        );
        let chk = first_message("checkback", 6, Some("【继续推进】I-1 到点"), "DB", "", 60, 6, true, 120);
        assert!(chk.contains("【继续推进】"));
        let cup = first_message("catchup", 7, Some("【接续】上一轮被打断"), "DB", "", 60, 6, true, 120);
        assert!(cup.contains("【接续】"));
        let rep = first_message(
            "subagent_report",
            6,
            Some("【后台回报】x"),
            "DB",
            "",
            60,
            6,
            true,
            240,
        );
        assert_eq!(rep, "【后台回报】x");
        let imp = first_message(
            "implement",
            7,
            Some("【实施】P-1"),
            "DB",
            "",
            120,
            6,
            true,
            240,
        );
        assert!(imp.starts_with("【实施】P-1") && imp.contains("≤120 分钟"));
        // D61 B1（2026-12-29）：收尾/卡住尾注——转述是义务，不得静默收尾
        let done = first_message(
            "issue_done",
            8,
            Some("【事项动态】I-1 登录 · 已完成"),
            "DB",
            "",
            60,
            6,
            true,
            240,
        );
        assert!(done.starts_with("【事项动态】I-1 登录 · 已完成"));
        // D61 v2（2026-12-30 参照 Orca）：尾注改「事实指针→自己去取结论→分档转述」
        assert!(done.contains("通知只带事实指针"));
        assert!(done.contains("结论你自己去取"));
        assert!(done.contains("project_snapshot") && done.contains("session_search"));
        assert!(done.contains("完整说结论") && done.contains("一行带过"));
        assert!(done.contains("不得静默收尾"));
        assert!(
            !done.contains("或什么都不做"),
            "D61：旧「按情况决定…或什么都不做」废弃"
        );
        // D61 B2：里程碑——一句话确认即可的尾注
        let ms = first_message(
            "issue_milestone",
            9,
            Some("【里程碑】I-1 登录 · 阶段：实施中 → 验证中"),
            "DB",
            "",
            60,
            6,
            true,
            240,
        );
        assert!(ms.starts_with("【里程碑】I-1 登录 · 阶段：实施中 → 验证中"));
        assert!(ms.contains("阶段推进的系统通知") && ms.contains("一句话确认即可"));
        assert!(LIGHT_TRIGGERS.contains(&"issue_milestone"));
        let milestone = &notify::KIND_MILESTONE;
        assert!(notify::NOTICE_TRIGGERS.contains(&milestone));
    }

    #[test]
    fn decision_write_and_attention_refresh() {
        let (s, dir) = tmp_store();
        let d = Decision {
            id: "D-001".into(),
            title: "t".into(),
            options: vec![
                DecisionOption {
                    label: "a".into(),
                    ..Default::default()
                },
                DecisionOption {
                    label: "b".into(),
                    ..Default::default()
                },
            ],
            status: "pending".into(),
            created_at: 1,
            ..Default::default()
        };
        s.write_decision("ws-x", &d).unwrap();
        write_state(
            &dir,
            "ws-x",
            r#"{"proposals":[{"id":"P-001","status":"final","opportunityId":"O-001","title":"p"}]}"#,
        );
        let mut p = project("ws-x");
        s.refresh_attention(&mut p);
        assert_eq!(p.attention.pending_decisions, 1);
        assert_eq!(p.attention.final_proposals, 1);
        // 写回 proposal status：定点改、其余字段保留
        let changed = s.set_proposal_status("ws-x", "P-001", "accepted").unwrap();
        assert_eq!(changed["status"], "accepted");
        let raw: Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join("evolution/projects/ws-x/state.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(raw["proposals"][0]["title"], "p");
        assert!(s.set_proposal_status("ws-x", "P-404", "accepted").is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn user_docs_only_goals_principles() {
        let (s, dir) = tmp_store();
        s.write_user_doc("ws-u", "goals", "# 目标\n").unwrap();
        assert_eq!(s.read_doc("ws-u", "goals"), "# 目标\n");
        assert!(s.write_user_doc("ws-u", "overview", "x").is_err());
        assert_eq!(s.read_doc("ws-u", "overview"), "");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// v5：常驻会话只有 lead 场景才能复用——v4 遗留会话（lead_session=false）要丢弃重开，
    /// 否则助手拿到的会话没有 project_* 工具面（「看不见事项」这种故障很难查）
    /// 2026-12-28：拆成两个会话——chat/事项动态用 resident，其余后台轮用 bg
    #[test]
    fn only_lead_scene_resident_session_is_reused() {
        let mut p = project("ws-lead");
        p.resident_session_id = Some("sess-chat".into());
        p.bg_session_id = Some("sess-bg".into());
        p.lead_session = true;
        assert_eq!(reusable_resident(&p, "chat").as_deref(), Some("sess-chat"));
        assert_eq!(
            reusable_resident(&p, "issue_done").as_deref(),
            Some("sess-chat")
        );
        assert_eq!(reusable_resident(&p, "scheduled").as_deref(), Some("sess-bg"));
        assert_eq!(reusable_resident(&p, "followup").as_deref(), Some("sess-bg"));
        // 实施轮永远是独立会话
        assert!(reusable_resident(&p, "implement").is_none());
        // 出错状态不复用（避免把坏会话带下去）
        p.status = "error".into();
        assert!(reusable_resident(&p, "scheduled").is_none());
        // v4 遗留：有会话 id 但没有 lead 标记 → 不复用
        p.status = "sleeping".into();
        p.lead_session = false;
        assert!(reusable_resident(&p, "scheduled").is_none());
        p.lead_session = true;
        p.bg_session_id = Some(String::new());
        assert!(reusable_resident(&p, "scheduled").is_none());
        // 各建各的：没建过的那种会话不复用（互不串）
        p.bg_session_id = None;
        assert!(reusable_resident(&p, "scheduled").is_none());
        assert_eq!(reusable_resident(&p, "chat").as_deref(), Some("sess-chat"));
    }

    /// v4 §1：实施轮在跑时，那条提案的事项卡应显示「实施中」而不是仍停「方案就绪」
    /// （轮记录 summary=分支名 evo/P-xxx-<ts>，事项视图从它反解提案）
    #[test]
    fn issues_show_implementing_while_implement_round_runs() {
        let (s, dir) = tmp_store();
        let mut p = project("ws-impl");
        p.status = "running".into();
        p.active_round_id = Some("r-impl-1".into());
        s.put(p).unwrap();
        let st = json!({
                "opportunities": [{"id":"O-001","title":"会话记录缺失","status":"proposed",
                                   "kind":"bug","source":"user","problem":"重新打开后没有过程记录。",
                                   "createdAt":10,"updatedAt":10}],
                "proposals": [{"id":"P-001","opportunityId":"O-001","title":"补齐回放","status":"final",
                               "scenario":"回放漏了一批事件。","createdAt":20,"updatedAt":20}]
        });
        let dir_p = dir.join("evolution").join("projects").join("ws-impl");
        std::fs::create_dir_all(&dir_p).unwrap();
        std::fs::write(dir_p.join("state.json"), st.to_string()).unwrap();
        let mut r = RoundRecord {
            id: "r-impl-1".into(),
            project_id: "ws-impl".into(),
            trigger: "implement".into(),
            started_at: 5,
            summary: "evo/P-001-1750000000000".into(),
            ..Default::default()
        };
        s.upsert_round(r.clone()).unwrap();
        let issues = s.issues("ws-impl");
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert_eq!(issues[0].stage, "implementing");
        assert_eq!(issues[0].next_action, "实施中 · evo/P-001-1750000000000");
        assert_eq!(issues[0].progress.implement, "current");

        // 轮收口后回到「方案就绪」
        r.finished = true;
        s.upsert_round(r).unwrap();
        let issues = s.issues("ws-impl");
        assert_eq!(issues[0].stage, "planned");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// v4 §2.1：四档执行模型池——不传不动、逐档覆盖（空串=跟随会话）、形态非法拒、落盘有 modelPool
    #[test]
    fn update_settings_accepts_model_pool() {
        let (rt, dir) = rt_with_dir();
        let mut p = project("ws-m");
        p.enabled = false; // 不触发 wake（无需真实 host）
        rt.store.put(p).unwrap();
        assert_eq!(
            rt.store.get("ws-m").unwrap().model_pool,
            ModelPool::default()
        );

        let host = AgentHost::new(std::env::temp_dir(), Arc::new(|_: Value| {}));
        let saved = rt
            .update_settings(
                &host,
                "ws-m",
                None,
                None,
                None,
                None,
                Some(ModelPool {
                    strong: "p:a:big".into(),
                    balanced: "".into(),
                    fast: " p:a:small ".into(),
                    review: "p:b:other".into(),
                }),
                None,
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!(saved.model_pool.strong, "p:a:big");
        assert!(saved.model_pool.balanced.is_empty(), "空串=跟随会话");
        assert_eq!(saved.model_pool.fast, "p:a:small", "两端空白被归一");
        assert_eq!(saved.model_pool.review, "p:b:other");
        let on_disk: Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join("evolution/projects/ws-m/project.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(on_disk["modelPool"]["strong"], "p:a:big");
        assert_eq!(on_disk["modelPool"]["balanced"], "");

        // 不传 modelPool = 不动
        let again = rt
            .update_settings(
                &host,
                "ws-m",
                None,
                Some(4),
                None,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!(again.model_pool.strong, "p:a:big");

        // 形态非法拒（与 model 字段同口径）
        let err = rt
            .update_settings(
                &host,
                "ws-m",
                None,
                None,
                None,
                None,
                Some(ModelPool {
                    strong: "big".into(),
                    ..Default::default()
                }),
                None,
                None,
                None,
                None,
            )
            .unwrap_err();
        assert!(err.contains("模型引用格式非法"), "{err}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 2026-12-31：model 三态——显式 null 能清回默认模型（此前 null 被当「不改」，填过就退不回默认）
    #[test]
    fn update_settings_clears_model_on_explicit_null() {
        let (rt, dir) = rt_with_dir();
        let mut p = project("ws-mc");
        p.enabled = false;
        rt.store.put(p).unwrap();
        let host = AgentHost::new(std::env::temp_dir(), Arc::new(|_: Value| {}));
        let set = rt
            .update_settings(&host, "ws-mc", None, None, None, Some(Some("p:a:big".into())), None, None, None, None, None)
            .unwrap();
        assert_eq!(set.model.as_deref(), Some("p:a:big"));
        // 不传 = 不动
        let keep = rt
            .update_settings(&host, "ws-mc", None, None, None, None, None, None, None, None, None)
            .unwrap();
        assert_eq!(keep.model.as_deref(), Some("p:a:big"));
        // 显式 null = 清回默认模型
        let cleared = rt
            .update_settings(&host, "ws-mc", None, None, None, Some(None), None, None, None, None, None)
            .unwrap();
        assert_eq!(cleared.model, None);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 2026-12-31：会话实时态——session.state 记下、session.ended 摘除；只有活着态算「在处理」
    #[test]
    fn session_state_tracks_active_for_live_badge() {
        let (rt, dir) = rt_with_dir();
        rt.dispatch(&json!({"type": "session.state", "session_id": "s1", "state": "running"}));
        assert!(rt.session_active("s1"));
        assert!(!rt.session_active("s2"));
        rt.dispatch(&json!({"type": "session.state", "session_id": "s1", "state": "waiting_permission"}));
        assert!(rt.session_active("s1"));
        rt.dispatch(&json!({"type": "session.state", "session_id": "s1", "state": "idle"}));
        assert!(!rt.session_active("s1"));
        rt.dispatch(&json!({"type": "session.state", "session_id": "s1", "state": "running"}));
        rt.dispatch(&json!({"type": "session.ended", "session_id": "s1"}));
        assert!(!rt.session_active("s1"));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// D57 v7 §问人（2026-12-24）：盘上有待用户定夺的决策卡时，一轮收口不排定时
    /// 唤醒，改置 waiting_event + on_decision 登记（用户定夺即叫醒）；定夺后
    /// should_wake_on_decision 命中
    #[test]
    fn settle_with_pending_decision_waits_for_user() {
        let (rt, dir) = rt_with_dir();
        let mut p = project("ws-q");
        p.status = "running".into();
        p.active_round_id = Some("er-q".into());
        p.lead_session = true;
        rt.store.put(p.clone()).unwrap();
        let mut r = RoundRecord::default();
        r.id = "er-q".into();
        r.project_id = "ws-q".into();
        r.trigger = "chat".into();
        r.started_at = now_ms() - 10;
        rt.store.upsert_round(r).unwrap();
        // 负责人在这一轮建了一张待定夺的决策卡（project_decision_request 落盘的形状）
        let d = Decision {
            id: "D-001".into(),
            title: "渠道数据主体三档选哪个".into(),
            why_user: "决定谁能看到数据".into(),
            issue_id: "I-002".into(),
            status: "pending".into(),
            created_at: now_ms(),
            ..Default::default()
        };
        rt.store.write_decision("ws-q", &d).unwrap();
        rt.settle("ws-q");
        let p = rt.store.get("ws-q").unwrap();
        assert_eq!(p.status, "waiting_event", "有待定夺决策就不排定时唤醒");
        let nw = p.next_wakeup.as_ref().expect("应登记 on_decision");
        assert_eq!(nw.mode, "on_decision");
        assert!(nw.at.is_none());
        assert_eq!(nw.decision_ids, vec!["D-001".to_string()]);
        assert!(should_wake_on_decision(&p, "D-001"));
        assert!(!should_wake_on_decision(&p, "D-999"));
        // 没有待定夺决策时照旧定时唤醒（不进入 waiting_event）
        let mut d2 = d.clone();
        d2.status = "resolved".into();
        rt.store.write_decision("ws-q", &d2).unwrap();
        let mut p = rt.store.get("ws-q").unwrap();
        p.status = "running".into();
        p.active_round_id = Some("er-q2".into());
        p.lead_session = true;
        rt.store.put(p).unwrap();
        let mut r = RoundRecord::default();
        r.id = "er-q2".into();
        r.project_id = "ws-q".into();
        r.trigger = "scheduled".into();
        r.started_at = now_ms() - 10;
        rt.store.upsert_round(r).unwrap();
        rt.settle("ws-q");
        let p = rt.store.get("ws-q").unwrap();
        assert_eq!(p.status, "sleeping");
        assert_eq!(p.next_wakeup.as_ref().unwrap().mode, "at");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 定夺唤醒的首条消息要把定夺内容原文送进负责人（不然它只知「用户定夺了」）
    #[test]
    fn first_message_decision_carries_verdict() {
        let m = first_message(
            "decision",
            3,
            Some("【决策定夺】D-001「渠道数据主体」\n用户选的选项：不开启\n对应事项：I-002"),
            "DB",
            "",
            60,
            6,
            true,
            240,
        );
        assert!(m.contains("【决策定夺】D-001"), "{m}");
        assert!(m.contains("用户选的选项：不开启"), "{m}");
        assert!(m.contains("waiting_decision"), "要告诉它把事项 runState 改回来：{m}");
    }

    /// 2026-12-25 真机事故（D-005）：连续定夺多张卡，前一张的 decision 轮还在跑，
    /// 后一张定夺到达 → should_wake_on_decision 要求 waiting_event、此刻是 running 判
    /// false → 定夺内容丢失，对应事项永远停在 waiting_decision（界面「需要你决定」里
    /// 只剩一行没有选项的旧 nextStep）。修：当场起不了轮就排队，轮收口后 tick 补起。
    #[test]
    fn decide_while_round_running_queues_the_wake() {
        let (rt, dir) = rt_with_dir();
        let mut p = project("ws-r");
        p.status = "running".into();
        p.active_round_id = Some("er-r".into());
        rt.store.put(p).unwrap();
        let d = Decision {
            id: "D-001".into(),
            title: "21 笔未推送提交要 push 还是出镜像进 Docker 验收？".into(),
            why_user: "对外可见的动作".into(),
            issue_id: "I-051".into(),
            options: vec![
                store::DecisionOption { label: "A push + 出镜像".into(), ..Default::default() },
                store::DecisionOption { label: "B 暂不推".into(), ..Default::default() },
            ],
            status: "pending".into(),
            created_at: now_ms(),
            ..Default::default()
        };
        rt.store.write_decision("ws-r", &d).unwrap();
        let host = AgentHost::new(std::env::temp_dir(), Arc::new(|_: Value| {}));
        let (got, woke) = rt
            .decide(&host, "ws-r", "D-001", "resolve", Some(0), None, None)
            .unwrap();
        assert_eq!(got.status, "resolved");
        assert!(!woke, "轮在跑，当场叫不醒");
        {
            let q = rt.pending_decision_wakes.lock().unwrap();
            assert_eq!(q.len(), 1, "定夺不能丢：应排队");
            assert_eq!(q[0].workspace_id, "ws-r");
            assert!(q[0].text.contains("【决策定夺】D-001"), "{}", q[0].text);
            assert!(q[0].text.contains("用户选的选项：A push + 出镜像"), "{}", q[0].text);
            assert!(q[0].text.contains("对应事项：I-051"), "{}", q[0].text);
        }
        // 暂停的项目不排队（用户停了就不叫醒）
        let mut p = rt.store.get("ws-r").unwrap();
        p.status = "paused".into();
        rt.store.put(p).unwrap();
        let d2 = Decision {
            id: "D-002".into(),
            status: "pending".into(),
            ..d.clone()
        };
        rt.store.write_decision("ws-r", &d2).unwrap();
        assert!(rt
            .decide(&host, "ws-r", "D-002", "resolve", Some(0), None, None)
            .is_ok());
        assert_eq!(
            rt.pending_decision_wakes.lock().unwrap().len(),
            1,
            "暂停的项目不再排队"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 2026-12-29 授权门：用户点了带 grants 的卡的选项 → 并进事项卡 grants + 时间线一条；
    /// 自由文本定夺（没点选项）不授权
    #[test]
    fn decide_applies_card_grants_to_the_issue() {
        let (rt, dir) = rt_with_dir();
        let mut p = project("ws-g");
        p.status = "running".into();
        p.active_round_id = Some("er-g".into());
        rt.store.put(p).unwrap();
        let pdir = rt.store.project_dir_of("ws-g").unwrap();
        std::fs::write(
            pdir.join("issues.json"),
            json!([{
                "id": "I-003", "title": "六点意见", "stage": "reviewing",
                "runState": "waiting_decision", "outcome": "none", "nextStep": "等你定夺 D-001",
                "summary": "", "requirements": [], "plan": {"steps": []}
            }])
            .to_string(),
        )
        .unwrap();
        let host = AgentHost::new(std::env::temp_dir(), Arc::new(|_: Value| {}));
        let card = |id: &str, grants: &[&str]| Decision {
            id: id.into(),
            title: "六点意见怎么处理".into(),
            why_user: "改已提交的 PR 并对外回复".into(),
            issue_id: "I-003".into(),
            options: vec![
                store::DecisionOption {
                    label: "全部采纳并改代码".into(),
                    ..Default::default()
                },
                store::DecisionOption {
                    label: "先回复".into(),
                    ..Default::default()
                },
            ],
            grants: grants.iter().map(|s| s.to_string()).collect(),
            status: "pending".into(),
            created_at: now_ms(),
            ..Default::default()
        };
        rt.store
            .write_decision("ws-g", &card("D-001", &["implement"]))
            .unwrap();
        rt.decide(&host, "ws-g", "D-001", "resolve", Some(0), None, None)
            .unwrap();
        let issue = workers::read_issues(&pdir)
            .into_iter()
            .find(|i| i["id"] == "I-003")
            .unwrap();
        assert_eq!(issue["grants"], json!(["implement"]), "{issue}");
        let ev = std::fs::read_to_string(pdir.join("events.jsonl")).unwrap();
        assert!(
            ev.contains("issue.granted") && ev.contains("用户批准：改代码（决策 D-001）"),
            "{ev}"
        );
        // 自由文本定夺（没点选项）不授权任何一类
        rt.store
            .write_decision("ws-g", &card("D-002", &["push"]))
            .unwrap();
        rt.decide(
            &host,
            "ws-g",
            "D-002",
            "resolve",
            None,
            Some("先这样".into()),
            None,
        )
        .unwrap();
        let issue = workers::read_issues(&pdir)
            .into_iter()
            .find(|i| i["id"] == "I-003")
            .unwrap();
        assert_eq!(
            issue["grants"],
            json!(["implement"]),
            "自由文本不放行：{issue}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 2026-12-25 真机事故：重启接续轮（trigger=catchup）收口后不能把重启时那条
    /// 「合并补跑」定时（已过期）原样恢复——否则立刻又到期，接续轮一轮接一轮
    /// （实测 45 秒内连起 4 轮【接续】）。接续轮按完整轮排下次唤醒。
    #[test]
    fn catchup_round_settle_schedules_fresh_wakeup() {
        let (rt, dir) = rt_with_dir();
        let past = now_ms() - 60_000;
        let mut p = project("ws-c");
        p.status = "running".into();
        p.active_round_id = Some("er-c".into());
        p.lead_session = true;
        p.next_wakeup_before_light = Some(NextWakeup {
            mode: "at".into(),
            at: Some(past),
            after_seconds: None,
            reason: "应用重启/切换账号时上一轮未收口，合并补跑".into(),
            focus: String::new(),
            decision_ids: vec![],
        });
        rt.store.put(p).unwrap();
        let mut r = RoundRecord::default();
        r.id = "er-c".into();
        r.project_id = "ws-c".into();
        r.trigger = "catchup".into();
        r.started_at = now_ms() - 10;
        rt.store.upsert_round(r).unwrap();
        rt.settle("ws-c");
        let p = rt.store.get("ws-c").unwrap();
        assert_eq!(p.status, "sleeping");
        let nw = p.next_wakeup.expect("接续轮收口要按完整轮排下次唤醒");
        assert_eq!(nw.mode, "at");
        assert!(
            nw.at.unwrap() > now_ms() + 60_000,
            "不能恢复过期的那条补跑定时：{:?}",
            nw.at
        );
        let _ = std::fs::remove_dir_all(dir);
    }

}
