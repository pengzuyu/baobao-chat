//! D57 v8 §3：事项动态（notify）——判定器把事项推进到「收尾 / 卡住 / 反复失败」时入队一条；
//! 项目空闲时取队首，以一条**可见用户消息**发给负责人会话（对话流里就是一条用户气泡 +
//! 负责人一轮可见回复）。常规轮次（调查中→实施中…）**不入队**——那些用户直接看卡面与时间线。
//!
//! 2026-12-29 D61 §7/§8：入队路由升级——阶段跃迁 → 里程碑（`issue_milestone`，可见不推）；
//! 收尾按「人在等」（issues.json 的 `askedInChat`）：对话来源必入队，自主/巡检来源
//! 仅偏差（卡住/连败/缺卡）入队，成功收尾只落卡面与时间线（环境态）。
//!
//! 落盘 `{project_dir}/notify.json`（壳单写方，tmp + rename 原子写）。状态机：
//!   pending ──(tick 取队首起轮成功)──▶ processing ──(轮正常收口)──▶ done
//!      ▲                                    │
//!      └──(轮失败/超时，attempts+1；≥3→failed)┘
//! 同 issueId 的新条目入队时，旧的 pending / processing → superseded（只留最新）。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::judge::stage_cn;

/// 一条通知最多尝试起轮几次（超过 → failed，不再重试）
const MAX_ATTEMPTS: u32 = 3;

/// 通知类型（也是负责人那一轮的 trigger 名）
pub const KIND_DONE: &str = "issue_done";
pub const KIND_BLOCKED: &str = "issue_blocked";
pub const KIND_FAILED: &str = "issue_failed";
/// 2026-12-29：收口判定说「要用户拍板」但事项没建决策卡——叫助手补卡（事项停在等人、不自动续跑）
pub const KIND_NEEDS_CARD: &str = "issue_needs_card";
/// 2026-12-29 D61 §7 回流三档之**里程碑**：阶段跃迁（方案定了/开始改造/在跑验证）——
/// 对话流可见但不推送（§8 面②）；仅跃迁入队，同一阶段再判不重复
pub const KIND_MILESTONE: &str = "issue_milestone";

/// 通知 trigger（`LIGHT_TRIGGERS` 与 `bg` 判定共用；全部走常驻会话、可见）
pub const NOTICE_TRIGGERS: &[&str] = &[
    KIND_DONE,
    KIND_BLOCKED,
    KIND_FAILED,
    KIND_NEEDS_CARD,
    KIND_MILESTONE,
];

/// 一条「事项动态」（落盘在 `notify.json` 的数组里）
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Notice {
    pub id: String,
    /// `issue_done` / `issue_blocked` / `issue_failed` / `issue_needs_card` /
    /// `issue_milestone`（同时也是 wake 的 trigger）
    pub kind: String,
    pub issue_id: String,
    pub at: i64,
    /// 就绪的对话流消息正文（负责人那一轮的首条消息）
    pub text: String,
    /// `pending` 待发 · `processing` 已发出、等负责人这一轮收口 · `done` 已处理 ·
    /// `superseded` 被同事项新条目覆盖 · `failed` 已放弃
    pub state: String,
    pub attempts: u32,
    /// 处理它的那一轮（`er-…`）
    pub round_id: String,
    pub note: String,
    pub updated_at: i64,
}

fn notify_path(dir: &Path) -> PathBuf {
    dir.join("notify.json")
}

/// 读全部条目（读失败/坏文件 → 空表；不阻断调度）
pub fn read(dir: &Path) -> Vec<Notice> {
    std::fs::read_to_string(notify_path(dir))
        .ok()
        .and_then(|raw| serde_json::from_str::<Vec<Notice>>(&raw).ok())
        .unwrap_or_default()
}

pub fn write(dir: &Path, items: &[Notice]) -> Result<(), String> {
    let raw = serde_json::to_string_pretty(items).unwrap_or_else(|_| "[]".into());
    let path = notify_path(dir);
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, raw).map_err(|e| format!("写 notify.json 失败：{e}"))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("落 notify.json 失败：{e}"))
}

/// 入队一条：同 issueId 的 pending / processing → superseded（只留最新）
pub fn enqueue(
    dir: &Path,
    kind: &str,
    issue_id: &str,
    text: &str,
    now: i64,
) -> Result<Notice, String> {
    let mut items = read(dir);
    for it in items.iter_mut() {
        if it.issue_id == issue_id && matches!(it.state.as_str(), "pending" | "processing") {
            it.state = "superseded".into();
            it.note = "newer".into();
            it.updated_at = now;
        }
    }
    let notice = Notice {
        id: format!("n-{}", uuid::Uuid::new_v4()),
        kind: kind.to_string(),
        issue_id: issue_id.to_string(),
        at: now,
        text: text.to_string(),
        state: "pending".into(),
        attempts: 0,
        round_id: String::new(),
        note: String::new(),
        updated_at: now,
    };
    items.push(notice.clone());
    write(dir, &items)?;
    Ok(notice)
}

/// 有没有待发的条目（tick 的 pending_work 判据）
pub fn has_pending(dir: &Path) -> bool {
    read(dir).iter().any(|n| n.state == "pending")
}

/// 取队首一条待发（最早的先发）并置 processing；没有则 None
pub fn next_pending(dir: &Path, now: i64) -> Option<Notice> {
    let mut items = read(dir);
    let mut idx: Option<usize> = None;
    for (i, it) in items.iter().enumerate() {
        if it.state != "pending" {
            continue;
        }
        if idx.map_or(true, |j| it.at < items[j].at) {
            idx = Some(i);
        }
    }
    let i = idx?;
    items[i].state = "processing".into();
    items[i].updated_at = now;
    let picked = items[i].clone();
    if let Err(e) = write(dir, &items) {
        crate::hlog!("[bbc-evolution] 写 notify.json 失败：{e}");
        return None;
    }
    Some(picked)
}

/// 起轮成功：把那一轮的 id 记到条目上（收口按 roundId 找回来）
pub fn mark_processing(dir: &Path, id: &str, round_id: &str, now: i64) {
    let mut items = read(dir);
    if let Some(it) = items.iter_mut().find(|n| n.id == id) {
        it.round_id = round_id.to_string();
        it.updated_at = now;
        let _ = write(dir, &items);
    }
}

/// 轮正常收口 → done
pub fn done_by_round(dir: &Path, round_id: &str, now: i64) {
    let mut items = read(dir);
    let mut hit = false;
    for it in items.iter_mut() {
        if it.state == "processing" && it.round_id == round_id {
            it.state = "done".into();
            it.updated_at = now;
            hit = true;
        }
    }
    if hit {
        let _ = write(dir, &items);
    }
}

/// 轮失败/超时/被中断 → attempts+1 退回 pending；≥MAX_ATTEMPTS → failed
pub fn retry_failed_by_round(dir: &Path, round_id: &str, reason: &str, now: i64) {
    let mut items = read(dir);
    let mut hit = false;
    for it in items.iter_mut() {
        if it.state == "processing" && it.round_id == round_id {
            bump_attempt(it, reason, now);
            hit = true;
        }
    }
    if hit {
        let _ = write(dir, &items);
    }
}

/// 起轮直接就失败（wake 返回 Err，还没到 roundId 记录这一步）→ 按 id 退回
pub fn retry_failed_by_id(dir: &Path, id: &str, reason: &str, now: i64) {
    let mut items = read(dir);
    let mut hit = false;
    for it in items.iter_mut() {
        if it.id == id {
            bump_attempt(it, reason, now);
            hit = true;
        }
    }
    if hit {
        let _ = write(dir, &items);
    }
}

fn bump_attempt(it: &mut Notice, reason: &str, now: i64) {
    it.attempts += 1;
    it.updated_at = now;
    if it.attempts >= MAX_ATTEMPTS {
        it.state = "failed".into();
        it.note = format!(
            "连续 {MAX_ATTEMPTS} 次起轮失败：{}",
            reason.chars().take(120).collect::<String>()
        );
    } else {
        it.state = "pending".into();
        it.note = reason.chars().take(120).collect();
    }
}

/// 应用重启/切换账号：处理中的条目一律退回待发（那一轮已随进程断掉）。返回退回条数
pub fn reset_processing(dir: &Path, now: i64) -> usize {
    let mut items = read(dir);
    let mut n = 0;
    for it in items.iter_mut() {
        if it.state == "processing" {
            it.state = "pending".into();
            it.updated_at = now;
            it.round_id.clear();
            n += 1;
        }
    }
    if n > 0 {
        let _ = write(dir, &items);
    }
    n
}

// ── 入队判据与消息模板（纯函数，单测锚点） ────────────────────────────────────

/// 卡面落到这三种之一才通知：`done`/`cancelled`/`rolled_back` → issue_done；
/// `blocked` 或结果 blocked/failed 或 runState=failed → issue_blocked
pub fn notice_kind(stage: &str, outcome: &str, run_state: &str) -> Option<&'static str> {
    if matches!(stage, "done" | "cancelled" | "rolled_back") {
        return Some(KIND_DONE);
    }
    if stage == "blocked" || matches!(outcome, "blocked" | "failed") || run_state == "failed" {
        return Some(KIND_BLOCKED);
    }
    None
}

/// 只有**刚进入**收尾/卡住那一刻才入队（常规推进、已卡住再判到的相同状态都不入队）
pub fn entered_kind(old: &Value, new: &Value) -> Option<&'static str> {
    let kind_of = |v: &Value| {
        notice_kind(
            v["stage"].as_str().unwrap_or(""),
            v["outcome"].as_str().unwrap_or("none"),
            v["runState"].as_str().unwrap_or("idle"),
        )
    };
    let before = kind_of(old);
    let after = kind_of(new)?;
    if before == Some(after) {
        None
    } else {
        Some(after)
    }
}

// ── D61（2026-12-29）§8 注意力路由：收尾按「人在等」、阶段跃迁 → 里程碑 ───────────

/// issues.json 的壳侧只读镜像（只要来源信号这一个字段；写入方在 RT 侧 A4）。
/// key 与 issues.json 现有字段同 camelCase casing（`askedInChat`）；serde default
/// 容错——缺 key / 类型不对 / 卡不是对象都按 false（自主/巡检来源）
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct IssueSource {
    asked_in_chat: bool,
}

/// D61 §8 来源信号：这件事是不是对话里问出来的（对话来源 = 用户明确在等结论回流；
/// 自主/巡检来源 = 默认不在等，成功收尾只落卡面与时间线 = 环境态）
pub fn asked_in_chat(issue: &Value) -> bool {
    serde_json::from_value::<IssueSource>(issue.clone())
        .map(|f| f.asked_in_chat)
        .unwrap_or(false)
}

/// D61 B3：判定回填后的入队路由（纯函数，单测锚点）
/// - 刚收尾（`issue_done`）→ 按「人在等」：`askedInChat=true`（对话来源）必入队
///   （可见 + 转述义务）；false（自主/巡检来源）的成功收尾不进对话流
/// - 刚卡住（`issue_blocked`）→ 偏差，恒入队（不管来源）
/// - 阶段跃迁（非收尾/卡住落点）→ `issue_milestone`（仅跃迁；同一阶段再判不入队）
///
/// 幂等沿用 entered_kind 的「再判到相同落点不入队」——重试/重复判定不会重复入队。
/// D61 v2（2026-12-30 参照 Orca + 用户拍板）：**终态必达**——done 恒入队（判定层
/// 不猜来源，askedInChat 降级为转述分档的提示元数据，不再门控路由）；blocked/
/// needs_card 既有恒入队不变。里程碑仅在阶段跃迁且事项已静默 ≥30 分钟时入队
/// （短事项只发完成，防「转入实施+完成」双发刷屏）。
pub fn route_kind(old: &Value, new: &Value) -> Option<&'static str> {
    match entered_kind(old, new) {
        Some(kind) => Some(kind),
        None => {
            let from = old["stage"].as_str().unwrap_or("");
            let to = new["stage"].as_str().unwrap_or("");
            let quiet = new["updatedAt"].as_i64().unwrap_or(0)
                - old["updatedAt"].as_i64().unwrap_or(0);
            if !from.is_empty()
                && from != to
                && quiet >= MILESTONE_MIN_QUIET_MS
            {
                Some(KIND_MILESTONE)
            } else {
                None
            }
        }
    }
}

/// 里程碑最小静默时长：阶段跃迁前事项至少 30 分钟没动静才值得发一条心跳
pub const MILESTONE_MIN_QUIET_MS: i64 = 30 * 60_000;

/// D61 B4 产物段：事项关联任务（links.taskIds）的 `results/<taskId>.json[.consumed]`
/// 里登记的 artifacts（分支/报告路径，给想深入的人）。读不到/没有 → 空表
/// （模板回落「见事项详情」）。`.consumed` 是壳消费后改的名，收尾判定时通常已改名
pub fn collect_artifacts(dir: &Path, issue: &Value) -> Vec<String> {
    let Some(ids) = issue["links"]["taskIds"].as_array() else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    for id in ids.iter().filter_map(|v| v.as_str()) {
        for name in [format!("{id}.json"), format!("{id}.json.consumed")] {
            let Ok(raw) = std::fs::read_to_string(dir.join("results").join(&name)) else {
                continue;
            };
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                if let Some(a) = v["artifacts"].as_array() {
                    for x in a.iter().filter_map(|x| x.as_str()) {
                        if !x.is_empty() && !out.contains(&x.to_string()) {
                            out.push(x.to_string());
                        }
                    }
                }
            }
            break;
        }
    }
    out.into_iter().take(5).collect()
}

/// 判定器给的对话流消息正文（负责人那一轮的首条消息）。
/// - `issue_done` / `issue_blocked`：D61 B4 四段模板——结论（summary）/ 证据（判定
///   JSON 可选 `evidence`，缺省跳行）/ 下一步（nextStep，终态不带）/ 产物（有分支/
///   报告信息则列，否则「见事项详情」）；其余部分沿用 v8 模板
/// - `issue_milestone`：D61 B2 一行模板「【里程碑】… · 阶段：A → B」
/// - `issue_failed` / `issue_needs_card`：沿 v8 原样
/// D61 v2（2026-12-30 用户拍板「参考 Orca」）：通知只带**事实指针**——事项号、
/// 事项会话 id、交付物（分支/产物文件）；**不带结论正文**。结论由负责人自己去取
/// （project_snapshot 看卡面与时间线 / 会话可回看全文），取到再按转述纪律带回对话
/// ——防通知体膨胀 + 防二手结论（转述的一定是取来的一手结论）。
pub fn notice_text(
    kind: &str,
    issue: &Value,
    from_stage: &str,
    reason: &str,
    session_id: &str,
    artifacts: &[String],
) -> String {
    let id = issue["id"].as_str().unwrap_or("");
    let title = issue["title"].as_str().unwrap_or("");
    let stage = issue["stage"].as_str().unwrap_or("");
    let outcome = issue["outcome"].as_str().unwrap_or("none");
    if kind == KIND_MILESTONE {
        return format!(
            "【里程碑】{id} {title} · 阶段：{} → {}",
            stage_cn(from_stage),
            stage_cn(stage)
        );
    }
    let label = match kind {
        KIND_DONE => match stage {
            "cancelled" => "已取消",
            "rolled_back" => "已回滚",
            _ => "已完成",
        },
        KIND_BLOCKED => "卡住了",
        KIND_FAILED => "判定反复失败",
        KIND_NEEDS_CARD => "等你决定（还缺一张决策卡）",
        _ => "事项动态",
    };
    let mut out = format!("【事项动态】{id} {title} · {label}\n");
    if !session_id.is_empty() {
        out.push_str(&format!("事项会话：{session_id}\n"));
    }
    if kind == KIND_FAILED {
        let why = reason.trim();
        out.push_str(&format!(
            "原因：判定连续两次没给出结论{}\n",
            if why.is_empty() {
                String::new()
            } else {
                format!("（最近一次：{why}）")
            }
        ));
        return out.trim_end().to_string();
    }
    out.push_str(&format!(
        "阶段：{} → {}（{outcome}）\n",
        stage_cn(from_stage),
        stage_cn(stage)
    ));
    // 交付物：事实指针（分支按事项固定规则 issue/<id>；产物文件来自任务结果）
    if matches!(kind, KIND_DONE | KIND_BLOCKED) {
        let mut items: Vec<String> = vec![format!("分支 issue/{id}")];
        items.extend(artifacts.iter().cloned());
        out.push_str(&format!("交付：{}\n", items.join("；")));
    }
    if kind == KIND_NEEDS_CARD {
        out.push_str(
            "判定：这一轮需要用户决定，但事项会话没有建决策卡——事项已停在「等你决定」，不会自己往下跑；用户现在看不到要决定什么。\n",
        );
    }
    out.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tmp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bbc-notify-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn card(stage: &str, outcome: &str, run_state: &str) -> Value {
        json!({
            "id": "I-007",
            "title": "登录超时",
            "stage": stage,
            "outcome": outcome,
            "runState": run_state,
            "nextStep": "跑 e2e",
            "summary": "token 刷新同步锁改成异步",
        })
    }

    /// 2026-12-29：缺卡通知要说清「在等人但没卡、用户看不到要决定什么」，助手据此补卡
    #[test]
    fn needs_card_notice_tells_the_lead_to_build_the_card() {
        let m = notice_text(
            KIND_NEEDS_CARD,
            &card("reviewing", "none", "waiting_decision"),
            "reviewing",
            "",
            "sess_issue_9",
            &[],
        );
        assert!(m.contains("等你决定（还缺一张决策卡）"), "{m}");
        assert!(
            m.contains("没有建决策卡") && m.contains("不会自己往下跑"),
            "{m}"
        );
        assert!(m.contains("事项会话：sess_issue_9"), "{m}");
        assert!(NOTICE_TRIGGERS.contains(&KIND_NEEDS_CARD));
    }

    #[test]
    fn enqueue_supersedes_same_issue_only() {
        let dir = tmp_dir("merge");
        let a = enqueue(&dir, KIND_DONE, "I-007", "A", 1).unwrap();
        let b = enqueue(&dir, KIND_DONE, "I-008", "B", 2).unwrap();
        let c = enqueue(&dir, KIND_BLOCKED, "I-007", "C", 3).unwrap();
        let items = read(&dir);
        assert_eq!(items.len(), 3);
        let get = |id: &str| items.iter().find(|n| n.id == id).unwrap().clone();
        assert_eq!(get(&a.id).state, "superseded");
        assert_eq!(get(&a.id).note, "newer");
        assert_eq!(get(&b.id).state, "pending");
        assert_eq!(get(&c.id).state, "pending");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn state_machine_pending_processing_done_and_retry_cap() {
        let dir = tmp_dir("sm");
        let n = enqueue(&dir, KIND_DONE, "I-007", "x", 1).unwrap();
        // 取队首 → processing，同一轮只取一次（不会重复发）
        let p = next_pending(&dir, 2).unwrap();
        assert_eq!(p.id, n.id);
        assert_eq!(p.state, "processing");
        assert!(next_pending(&dir, 3).is_none());
        // 起轮成功记 roundId；轮收口 → done
        mark_processing(&dir, &n.id, "er-1", 4);
        done_by_round(&dir, "er-1", 5);
        assert_eq!(
            read(&dir).iter().find(|x| x.id == n.id).unwrap().state,
            "done"
        );
        // 失败：attempts 累到 3 → failed
        let m = enqueue(&dir, KIND_BLOCKED, "I-008", "y", 6).unwrap();
        let _ = next_pending(&dir, 7).unwrap();
        for round in ["er-2", "er-3"] {
            mark_processing(&dir, &m.id, round, 8);
            retry_failed_by_round(&dir, round, "超时", 9);
            let cur = read(&dir).into_iter().find(|x| x.id == m.id).unwrap();
            assert_eq!(cur.state, "pending");
            let _ = next_pending(&dir, 10).unwrap();
        }
        mark_processing(&dir, &m.id, "er-4", 11);
        retry_failed_by_round(&dir, "er-4", "超时", 12);
        let cur = read(&dir).into_iter().find(|x| x.id == m.id).unwrap();
        assert_eq!(cur.state, "failed");
        assert_eq!(cur.attempts, 3);
        assert!(cur.note.contains("超时"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wake_failure_retries_by_id_and_restart_resets_processing() {
        let dir = tmp_dir("wake");
        let n = enqueue(&dir, KIND_DONE, "I-007", "x", 1).unwrap();
        // tick 已取走（processing）但 wake 当场失败 → 退回 pending
        let _ = next_pending(&dir, 2).unwrap();
        retry_failed_by_id(&dir, &n.id, "项目正在跑", 3);
        let cur = read(&dir).into_iter().find(|x| x.id == n.id).unwrap();
        assert_eq!(cur.state, "pending");
        assert_eq!(cur.attempts, 1);
        // 已发出等收口，进程重启 → processing 退回 pending（不丢、不重排）
        let _ = next_pending(&dir, 4).unwrap();
        mark_processing(&dir, &n.id, "er-9", 5);
        assert_eq!(reset_processing(&dir, 6), 1);
        let cur = read(&dir).into_iter().find(|x| x.id == n.id).unwrap();
        assert_eq!(cur.state, "pending");
        assert!(cur.round_id.is_empty());
        assert!(has_pending(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_settled_or_blocked_transitions_enqueue() {
        // 常规推进（调查中 → 实施中）不入队
        assert_eq!(
            entered_kind(
                &card("investigating", "none", "idle"),
                &card("implementing", "none", "idle")
            ),
            None
        );
        // 刚收尾 → issue_done
        assert_eq!(
            entered_kind(
                &card("verifying", "none", "idle"),
                &card("done", "completed", "done")
            ),
            Some(KIND_DONE)
        );
        // 刚卡住 → issue_blocked
        assert_eq!(
            entered_kind(
                &card("implementing", "none", "idle"),
                &card("blocked", "blocked", "blocked")
            ),
            Some(KIND_BLOCKED)
        );
        // 已卡住再判到同一状态 → 不再入队
        assert_eq!(
            entered_kind(
                &card("blocked", "blocked", "blocked"),
                &card("blocked", "blocked", "blocked")
            ),
            None
        );
        // 卡住 → 完成：又是一次新落点
        assert_eq!(
            entered_kind(
                &card("blocked", "blocked", "blocked"),
                &card("done", "completed", "done")
            ),
            Some(KIND_DONE)
        );
    }

    #[test]
    fn text_shape_done_and_blocked_and_failed() {
        // D61 v2：事实指针模板——不携带结论/证据/下一步正文（助手自己取），带会话与交付
        let done = notice_text(
            KIND_DONE,
            &card("done", "completed", "done"),
            "verifying",
            "",
            "sess_i7",
            &[],
        );
        assert!(done.starts_with("【事项动态】I-007 登录超时 · 已完成"));
        assert!(done.contains("事项会话：sess_i7"));
        assert!(done.contains("阶段：验证中 → 已完成（completed）"));
        assert!(done.contains("交付：分支 issue/I-007"));
        assert!(
            !done.contains("结论：") && !done.contains("证据：") && !done.contains("下一步"),
            "结论由助手自己去取，通知只带事实：{done}"
        );
        let blocked = notice_text(
            KIND_BLOCKED,
            &card("blocked", "blocked", "blocked"),
            "implementing",
            "",
            "sess_i7",
            &[],
        );
        assert!(blocked.starts_with("【事项动态】I-007 登录超时 · 卡住了"));
        assert!(blocked.contains("交付：分支 issue/I-007"));
        assert!(!blocked.contains("下一步：跑 e2e"), "事实指针不带下一步正文");
        let failed = notice_text(
            KIND_FAILED,
            &card("retrying", "none", "idle"),
            "",
            "超时",
            "sess_i7",
            &[],
        );
        assert!(failed.starts_with("【事项动态】I-007 登录超时 · 判定反复失败"));
        assert!(failed.contains("最近一次：超时"));
    }

    /// D61 v2（2026-12-30 参照 Orca + 用户拍板）：终态必达——done 恒入队（不问来源，
    /// askedInChat 降级为转述分档提示）；卡住/缺卡恒入队；里程碑=阶段跃迁且静默≥30 分钟
    #[test]
    fn route_kind_done_always_and_milestone_needs_quiet() {
        let mut fast = card("investigating", "none", "idle");
        fast["updatedAt"] = json!(1000);
        let mut fast2 = card("implementing", "none", "idle");
        fast2["updatedAt"] = json!(1100); // 100 秒就跃迁——短事项不发里程碑（完成时一次说清）
        assert_eq!(route_kind(&fast, &fast2), None);
        let mut slow = card("investigating", "none", "idle");
        slow["updatedAt"] = json!(1000);
        let mut slow2 = card("implementing", "none", "idle");
        slow2["updatedAt"] = json!(1000 + 30 * 60_000 + 1); // 静默 30 分钟后跃迁 → 心跳值得一条
        assert_eq!(route_kind(&slow, &slow2), Some(KIND_MILESTONE));
        // 同一阶段再判 → 不入队
        let mut again = card("implementing", "none", "idle");
        again["updatedAt"] = json!(2000);
        assert_eq!(route_kind(&slow2, &again), None);
        // done 恒入队：自主来源（无 askedInChat）也必达——详略后置到转述分档
        let mut quiet_done = card("done", "completed", "done");
        quiet_done["updatedAt"] = json!(3000);
        assert_eq!(
            route_kind(&card("verifying", "none", "idle"), &quiet_done),
            Some(KIND_DONE)
        );
        // 卡住是偏差——恒入队
        assert_eq!(
            route_kind(&card("implementing", "none", "idle"), &card("blocked", "blocked", "blocked")),
            Some(KIND_BLOCKED)
        );
        // 幂等：已收尾再判到同一收尾态 → 不重复入队（重试/重判不会二次进流）
        assert_eq!(
            route_kind(&card("done", "completed", "done"), &card("done", "completed", "done")),
            None
        );
    }

    /// askedInChat 只读容错：camelCase 同 issues.json；缺 key/类型不对/非对象按 false
    /// （D61 v2：不再门控路由，保留给转述分档与统计读）
    #[test]
    fn asked_in_chat_reads_camel_case_with_default_false() {
        let mut c = card("received", "none", "idle");
        assert!(!asked_in_chat(&c));
        c["askedInChat"] = json!(true);
        assert!(asked_in_chat(&c));
        c["askedInChat"] = json!("true");
        assert!(!asked_in_chat(&c));
        assert!(!asked_in_chat(&Value::Null));
    }

    /// D61 v2（2026-12-30 用户拍板）：通知=事实指针——会话 id 恒在（有则）、交付含
    /// 分支与产物、结论/证据/下一步一律不带（助手自己取）
    #[test]
    fn text_shape_facts_only_with_session_and_deliverables() {
        // 无产物：交付只有分支（事实指针的最小形态）
        let bare = notice_text(
            KIND_DONE,
            &card("done", "completed", "done"),
            "verifying",
            "",
            "sess_i7",
            &[],
        );
        assert!(bare.contains("事项会话：sess_i7"), "{bare}");
        assert!(bare.contains("交付：分支 issue/I-007"), "{bare}");
        // 有产物：分支 + 产物文件并列为交付
        let full = notice_text(
            KIND_DONE,
            &card("done", "completed", "done"),
            "verifying",
            "",
            "sess_i7",
            &["report.md".into()],
        );
        assert!(
            full.contains("交付：分支 issue/I-007；report.md"),
            "{full}"
        );
        // 无会话登记（未建会话的卡）：跳过会话行，其余事实照给
        let no_sess = notice_text(
            KIND_DONE,
            &card("done", "completed", "done"),
            "verifying",
            "",
            "",
            &[],
        );
        assert!(!no_sess.contains("事项会话："), "{no_sess}");
        assert!(no_sess.contains("交付：分支 issue/I-007"), "{no_sess}");
        // 里程碑仍是一行模板（不带事实段）
        let ms = notice_text(
            KIND_MILESTONE,
            &card("verifying", "none", "idle"),
            "implementing",
            "",
            "sess_i7",
            &["不应出现".into()],
        );
        assert_eq!(ms, "【里程碑】I-007 登录超时 · 阶段：实施中 → 验证中");
        assert!(NOTICE_TRIGGERS.contains(&KIND_MILESTONE));
    }

    /// D61 B4 产物段：从关联任务的 results 里收（含已消费改名的 .consumed）
    #[test]
    fn collect_artifacts_reads_linked_task_results() {
        let dir = tmp_dir("art");
        std::fs::create_dir_all(dir.join("results")).unwrap();
        std::fs::write(
            dir.join("results/T-1.json.consumed"),
            json!({"taskId":"T-1","artifacts":["branch evo/I-1","report.md"]}).to_string(),
        )
        .unwrap();
        let mut c = card("done", "completed", "done");
        c["links"] = json!({"taskIds": ["T-1", "T-x"]});
        let got = collect_artifacts(&dir, &c);
        assert_eq!(
            got,
            vec!["branch evo/I-1".to_string(), "report.md".to_string()]
        );
        // 没有关联任务 → 空（模板回落「见事项详情」）
        assert!(collect_artifacts(&dir, &card("done", "completed", "done")).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
