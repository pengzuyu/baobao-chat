//! D57 v6 §3.3：事项到期判定（壳侧，零模型）。
//!
//! 四类「该让负责人出手了」：
//! - **到期**：`nextCheckAt` 到了（负责人自己安排的「等 CI / 等回复 / 明天再看」）
//! - **停住**：非终态且没在跑、没排队，`updatedAt` 超过 STALE_MS 没人动过
//! - **卡住**：有运行中的 claim，但心跳超过 STUCK_MS 没推进（worker 活着却没动静）
//! - **醒了**：上一轮被睡眠截断（由 caller 直接起 checkback，不在这里判）
//!
//! 纯函数、只读 issues/tasks/claims 的 JSON（壳读 RT 写的文件），便于单测。

use serde_json::Value;

/// 停住多久算「没人推进」（v6 §3.3 取 4 小时：一个实施任务本来就可能跑一小时）
pub const STALE_MS: i64 = 4 * 60 * 60 * 1000;
/// 运行中任务心跳超过这么久没推进 → 卡住（心跳由壳每 tick 推进，worker 活着才有）
pub const STUCK_MS: i64 = 5 * 60 * 1000;

#[derive(Clone, Debug, PartialEq)]
pub struct DueCard {
    pub id: String,
    pub title: String,
    /// 到点 / 停住 4h / 卡住 6m
    pub reason: String,
}

/// 算出该推进的卡（同项目内去重，显式到期优先）
/// `now`=墙钟（nextCheckAt / updatedAt 都是墙钟写入）；`awake`=清醒钟（心跳间隔是时长）
pub fn due_cards(issues: &[Value], tasks: &[Value], claims: &Value, now: i64, awake: i64) -> Vec<DueCard> {
    let running_tasks: Vec<&str> = claims
        .get("claims")
        .and_then(|c| c.as_object())
        .map(|m| {
            m.values()
                .filter(|c| c["state"].as_str() == Some("running"))
                .filter_map(|c| c["taskId"].as_str())
                .collect()
        })
        .unwrap_or_default();
    let heartbeat_of = |task_id: &str| -> Option<i64> {
        claims
            .get("claims")
            .and_then(|c| c.get(task_id))
            .and_then(|c| c["heartbeatAt"].as_i64())
    };
    let mut out: Vec<DueCard> = Vec::new();
    // 2026-12-28：failed/cancelled 的任务已判死不再被领（拾取侧永久排除）——它
    // tasks.jsonl 里仍是 queued，不能再当作「有人在排队」把停住判定压掉
    let failed_claim = |task_id: &str| -> bool {
        matches!(
            claims
                .get("claims")
                .and_then(|c| c.get(task_id))
                .and_then(|c| c["state"].as_str()),
            Some("failed" | "cancelled")
        )
    };
    for i in issues {
        let stage = i["stage"].as_str().unwrap_or("");
        if matches!(stage, "done" | "cancelled") {
            continue;
        }
        let id = i["id"].as_str().unwrap_or("").to_string();
        if id.is_empty() {
            continue;
        }
        // 2026-12-28（到期收窄）：先不做（autoState=hold）的卡不叫 lead
        if i["autoState"].as_str() == Some("hold") {
            continue;
        }
        let title = i["title"].as_str().unwrap_or("").to_string();
        let run_state = i["runState"].as_str().unwrap_or("");
        let updated = i["updatedAt"].as_i64().unwrap_or(0);
        let my_tasks: Vec<&Value> = tasks
            .iter()
            .filter(|t| t["issueId"].as_str() == Some(id.as_str()))
            .collect();
        let has_queued = my_tasks.iter().any(|t| {
            t["status"].as_str() == Some("queued") && !t["id"].as_str().is_some_and(failed_claim)
        });
        let my_running: Vec<&str> = my_tasks
            .iter()
            .filter_map(|t| t["id"].as_str())
            .filter(|tid| running_tasks.contains(tid))
            .collect();

        // ① 显式到期
        if let Some(at) = i["nextCheckAt"].as_i64() {
            if at <= now {
                out.push(DueCard {
                    id,
                    title,
                    reason: "到点".into(),
                });
                continue;
            }
        }
        // ② 卡住（有任务在跑，但心跳很久没动）
        if let Some(tid) = my_running.first() {
            if let Some(hb) = heartbeat_of(tid) {
                if awake - hb > STUCK_MS {
                    out.push(DueCard {
                        id,
                        title,
                        reason: format!("卡住 {}m", (awake - hb) / 60_000),
                    });
                }
            }
            continue;
        }
        // ③ 停住（不在跑、不在排队、没人动）——显式预约了 nextCheckAt 的不算停住
        //（那是 lead 自己安排的「到点再看」，不用反复叫人）
        let parked = i["nextCheckAt"].is_i64();
        let idling = !matches!(
            run_state,
            "running" | "queued" | "paused" | "waiting_decision" | "blocked"
        );
        if idling && !has_queued && !parked && updated > 0 && now - updated > STALE_MS {
            let hrs = (now - updated) / 3_600_000;
            out.push(DueCard {
                id,
                title,
                reason: if hrs >= 1 {
                    format!("停住 {hrs}h")
                } else {
                    format!("停住 {}m", (now - updated) / 60_000)
                },
            });
        }
    }
    out
}

/// 【继续推进】首条消息（一项目一条，逐卡列出该出手的理由）
pub fn due_message(project_name: &str, cards: &[DueCard]) -> String {
    let mut s = format!(
        "【继续推进】「{project_name}」有 {} 张卡该动一下了：\n",
        cards.len()
    );
    for c in cards {
        s.push_str(&format!("- {}「{}」· {}\n", c.id, c.title, c.reason));
    }
    s.push_str(
        "\n这不是要汇报：读 project_snapshot 后逐张决定并直接把下一步做掉（建任务 / 改阶段 / \
         关单 / 真有等待就设 nextCheckAt）。autoState=free 的卡自己走到底、不要问用户；\
         confirm 的卡到关键节点才出一张决策卡。做完一句话说清推进了什么就结束回合。",
    );
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn issue(id: &str, stage: &str, run: &str, updated: i64) -> Value {
        json!({ "id": id, "title": format!("{id} 标题"), "stage": stage, "runState": run, "updatedAt": updated })
    }

    #[test]
    fn explicit_next_check_at_is_due() {
        let mut i = issue("I-1", "investigating", "idle", 0);
        i["nextCheckAt"] = json!(1_000);
        let d = due_cards(&[i], &[], &json!({}), 2_000, 2_000);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].reason, "到点");
        // 未到点不报
        let mut j = issue("I-2", "investigating", "idle", 0);
        j["nextCheckAt"] = json!(9_000);
        assert!(due_cards(&[j], &[], &json!({}), 2_000, 2_000).is_empty());
    }

    #[test]
    fn idle_issue_is_due_after_stale_window() {
        let now = 100 * 3_600_000;
        let d = due_cards(
            &[issue("I-1", "investigating", "idle", now - STALE_MS - 60_000)],
            &[],
            &json!({}),
            now,
            now,
        );
        assert_eq!(d.len(), 1);
        assert!(d[0].reason.starts_with("停住"), "{}", d[0].reason);
        // 一小时前刚动过：不报
        assert!(due_cards(
            &[issue("I-1", "investigating", "idle", now - 3_600_000)],
            &[],
            &json!({}),
            now,
            now
        )
        .is_empty());
        // 终态不报
        assert!(due_cards(
            &[issue("I-1", "done", "idle", now - 10 * STALE_MS)],
            &[],
            &json!({}),
            now,
            now
        )
        .is_empty());
        // 暂停/等决策不报（那是在等人，不是没人管）
        assert!(due_cards(
            &[issue("I-1", "investigating", "paused", now - 10 * STALE_MS)],
            &[],
            &json!({}),
            now,
            now
        )
        .is_empty());
    }

    #[test]
    fn running_claim_with_stale_heartbeat_is_stuck() {
        let now = 10_000_000;
        let tasks = vec![json!({ "id": "T-1", "issueId": "I-1", "status": "queued" })];
        let claims = json!({ "claims": { "T-1": { "taskId": "T-1", "state": "running", "heartbeatAt": now - STUCK_MS - 1_000 } } });
        let d = due_cards(&[issue("I-1", "implementing", "running", now)], &tasks, &claims, now, now);
        assert_eq!(d.len(), 1);
        assert!(d[0].reason.starts_with("卡住"), "{}", d[0].reason);
        // 心跳新鲜：在正常干活，不打扰
        let fresh = json!({ "claims": { "T-1": { "taskId": "T-1", "state": "running", "heartbeatAt": now } } });
        assert!(due_cards(&[issue("I-1", "implementing", "running", now)], &tasks, &fresh, now, now).is_empty());
    }

    /// 2026-12-28（到期收窄）：autoState=hold、或已显式预约了 nextCheckAt（未到点）的卡
    /// 不算停住——先不做 / 到点再看，不该反复叫人
    #[test]
    fn hold_and_parked_cards_are_not_due() {
        let now = 100 * 3_600_000;
        let mut hold = issue("I-1", "investigating", "idle", now - 10 * STALE_MS);
        hold["autoState"] = json!("hold");
        assert!(due_cards(&[hold], &[], &json!({}), now, now).is_empty());
        let mut parked = issue("I-2", "investigating", "idle", now - 10 * STALE_MS);
        parked["nextCheckAt"] = json!(now + 86_400_000);
        assert!(due_cards(&[parked], &[], &json!({}), now, now).is_empty());
    }
}
