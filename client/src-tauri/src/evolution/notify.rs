//! D57 v8 §3：事项动态（notify）——判定器把事项推进到「收尾 / 卡住 / 反复失败」时入队一条；
//! 项目空闲时取队首，以一条**可见用户消息**发给负责人会话（对话流里就是一条用户气泡 +
//! 负责人一轮可见回复）。常规轮次（调查中→实施中…）**不入队**——那些用户直接看卡面与时间线。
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

/// 四种通知 trigger（`LIGHT_TRIGGERS` 与 `bg` 判定共用）
pub const NOTICE_TRIGGERS: &[&str] = &[KIND_DONE, KIND_BLOCKED, KIND_FAILED, KIND_NEEDS_CARD];

/// 一条「事项动态」（落盘在 `notify.json` 的数组里）
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Notice {
    pub id: String,
    /// `issue_done` / `issue_blocked` / `issue_failed` / `issue_needs_card`（同时也是 wake 的 trigger）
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

/// 判定器给的对话流消息正文（负责人那一轮的首条消息；§4 模板）
pub fn notice_text(kind: &str, issue: &Value, from_stage: &str, reason: &str) -> String {
    let id = issue["id"].as_str().unwrap_or("");
    let title = issue["title"].as_str().unwrap_or("");
    let stage = issue["stage"].as_str().unwrap_or("");
    let outcome = issue["outcome"].as_str().unwrap_or("none");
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
    if kind == KIND_FAILED {
        let why = reason.trim();
        out.push_str(&format!(
            "阶段：{}（卡面未动）\n原因：判定连续两次没给出结论{}\n",
            stage_cn(stage),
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
    let summary = issue["summary"].as_str().unwrap_or("").trim();
    if !summary.is_empty() {
        out.push_str(&format!("结论：{summary}\n"));
    }
    let next = issue["nextStep"].as_str().unwrap_or("").trim();
    if !next.is_empty() && !matches!(stage, "done" | "cancelled" | "rolled_back") {
        out.push_str(&format!("下一步：{next}\n"));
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
        );
        assert!(m.contains("等你决定（还缺一张决策卡）"), "{m}");
        assert!(
            m.contains("没有建决策卡") && m.contains("不会自己往下跑"),
            "{m}"
        );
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
        let done = notice_text(
            KIND_DONE,
            &card("done", "completed", "done"),
            "verifying",
            "",
        );
        assert!(done.starts_with("【事项动态】I-007 登录超时 · 已完成"));
        assert!(done.contains("阶段：验证中 → 已完成（completed）"));
        assert!(done.contains("结论：token 刷新同步锁改成异步"));
        assert!(!done.contains("下一步")); // 终态不带下一步
        let blocked = notice_text(
            KIND_BLOCKED,
            &card("blocked", "blocked", "blocked"),
            "implementing",
            "",
        );
        assert!(blocked.starts_with("【事项动态】I-007 登录超时 · 卡住了"));
        assert!(blocked.contains("下一步：跑 e2e"));
        let failed = notice_text(KIND_FAILED, &card("retrying", "none", "idle"), "", "超时");
        assert!(failed.starts_with("【事项动态】I-007 登录超时 · 判定反复失败"));
        assert!(failed.contains("最近一次：超时"));
    }
}
