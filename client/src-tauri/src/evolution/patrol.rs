//! D57 v6 §3.4 / §3.3：巡检预筛（无会话）与事项到期叫醒。
//!
//! 设计要点（用户原话「quiet 就不要弄到会话中去」）：
//! - 巡检**不再起 lead 轮**：先跑一个只读 executor（`runId` 前缀 `p-`，工具面只有
//!   读四件 + run_command），产出写 `{state}/patrol/<runId>.json`；
//! - 空 findings → 只写一行 `events.jsonl{kind:"patrol.quiet"}` 并改名 `.consumed`，
//!   **零会话、零对话流、不占 lead 上下文**；
//! - 有 findings → 起一轮 bg lead 轮（`trigger=patrol`），由负责人决定建不建事项；
//! - 到期（`due.rs`）同理：合成一条【继续推进】叫 lead，同一张卡有冷却，避免刷屏。

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::agent_bridge::AgentHost;

use super::{due, new_id, store, workers, Runtime};

/// 巡检预筛的步数与时长上限（只读扫一遍够用）
const PROBE_STEPS: u32 = 8;
const PROBE_MINUTES: u32 = 10;
/// 同一张卡两次「该推进了」之间的静默期（壳写 project.json，不动 RT 的 issues.json）
pub const DUE_COOLDOWN_MS: i64 = 30 * 60_000;

fn patrol_dir(dir: &Path) -> PathBuf {
    dir.join("patrol")
}

/// 巡检任务书（只读、最多 2 件、结构化收尾——与 executor 的 PROBE_SYSTEM 配套）
fn probe_text(p: &store::EvolutionProject) -> String {
    format!(
        "巡检项目「{}」（目录 {}）。只读扫一遍：找真实缺陷、明显体验问题、与目标不符的地方\
         （最多 2 件，要能指到 file:line）。不要改任何文件，不要问任何人。\n\
         结束输出一行 JSON：{{\"findings\":[{{\"title\":\"…\",\"why\":\"…\",\"kind\":\"defect|improvement\"}}]}}；\
         什么都没发现就输出 {{\"findings\":[]}}。",
        p.name,
        p.workspace_path.trim()
    )
}

impl Runtime {
    /// 到点的巡检：起只读预筛（无会话）。记一次 lastPatrolAt（失败也算，避免每 tick 重试）
    pub(crate) fn start_due_patrols(
        &self,
        host: &AgentHost,
        projects: &[store::EvolutionProject],
        now: i64,
    ) {
        for p in projects {
            if !p.enabled
                || p.initialized_at.is_none()
                || matches!(p.status.as_str(), "paused" | "disabled" | "running")
            {
                continue;
            }
            let every = p.patrol_every_minutes.max(store::PATROL_MIN_MINUTES) as i64 * 60_000;
            if now - p.last_patrol_at.unwrap_or(0) < every {
                continue;
            }
            if self
                .probe_running
                .lock()
                .unwrap()
                .contains(&p.workspace_id)
            {
                continue;
            }
            let Some(dir) = self.store.project_dir_of(&p.workspace_id) else {
                continue;
            };
            let mut p2 = p.clone();
            p2.last_patrol_at = Some(now);
            let _ = self.store.put(p2);
            let run_id = new_id("p");
            let _ = std::fs::create_dir_all(patrol_dir(&dir));
            self.probe_running
                .lock()
                .unwrap()
                .insert(p.workspace_id.clone());
            let rep = host.request(
                "exec.start",
                json!({
                    "runId": run_id,
                    "taskId": "patrol",
                    "workspace": p.workspace_path.trim(),
                    "text": probe_text(p),
                    "maxSteps": PROBE_STEPS,
                    "maxMinutes": PROBE_MINUTES,
                }),
            );
            match rep {
                Ok(v) if v["type"] != "error" => {
                    crate::hlog!("[bbc-evolution] 项目 {} 巡检预筛已起（{run_id}）", p.name);
                }
                other => {
                    self.probe_running.lock().unwrap().remove(&p.workspace_id);
                    crate::hlog!(
                        "[bbc-evolution] 项目 {} 巡检预筛起不来：{:?}",
                        p.name,
                        other
                    );
                }
            }
        }
    }

    /// 消费预筛产出：空 → 一行 patrol.quiet；有发现 → 起 bg lead 轮（项目空闲才起）
    pub(crate) fn consume_patrols(
        &self,
        host: &AgentHost,
        projects: &[store::EvolutionProject],
        now: i64,
    ) {
        for p in projects {
            let Some(dir) = self.store.project_dir_of(&p.workspace_id) else {
                continue;
            };
            let entries = match std::fs::read_dir(patrol_dir(&dir)) {
                Ok(e) => e,
                Err(_) => continue,
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                let raw = match std::fs::read_to_string(&path) {
                    Ok(r) => r,
                    Err(_) => continue,
                };
                let v: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
                let run_id = v["runId"].as_str().unwrap_or("").to_string();
                if !run_id.is_empty() {
                    self.probe_running.lock().unwrap().remove(&p.workspace_id);
                }
                let findings: Vec<Value> = v
                    .get("findings")
                    .and_then(|f| f.as_array())
                    .cloned()
                    .unwrap_or_default();
                if findings.is_empty() {
                    // 无事：只留一行事件（用户看不见），零会话
                    workers::append_event(
                        &dir,
                        &workers::event(now, "patrol.quiet", &p.workspace_id, "巡检 · 无事".into()),
                    );
                    let _ = std::fs::rename(&path, path.with_extension("json.consumed"));
                    continue;
                }
                // 有料才叫负责人（bg 轮）；项目正忙就等下一 tick（文件留着）
                if p.status == "running" || !p.enabled {
                    continue;
                }
                let mut lines = String::from("【巡检结果】只读预筛发现了这些（你决定建不建事项）：\n");
                for f in findings.iter().take(2) {
                    lines.push_str(&format!(
                        "- {}（{}）：{}\n",
                        f["title"].as_str().unwrap_or("").trim(),
                        f["kind"].as_str().unwrap_or("improvement"),
                        f["why"].as_str().unwrap_or("").trim()
                    ));
                }
                lines.push_str(
                    "\n按 autoState 决定：值得做就用 project_issue_create(source=patrol) + 一个只读调查任务；\
                     不值得就什么都不建、回 [quiet]。不要在回合里问用户。",
                );
                if self
                    .wake(host, &p.workspace_id, "patrol", Some(&lines))
                    .is_ok()
                {
                    let _ = std::fs::rename(&path, path.with_extension("json.consumed"));
                }
            }
        }
    }

    /// 事项到期（显式 nextCheckAt / 停住 / 卡住）→ 合成一条【继续推进】叫 lead。
    /// 冷却记在 project.json（`dueNotice`），不回写 RT 拥有的 issues.json
    pub(crate) fn wake_due_cards(
        &self,
        host: &AgentHost,
        projects: &[store::EvolutionProject],
        now: i64,
        awake: i64,
    ) {
        for p in projects {
            if !p.enabled
                || p.initialized_at.is_none()
                || matches!(p.status.as_str(), "paused" | "disabled" | "running")
            {
                continue;
            }
            let Some(dir) = self.store.project_dir_of(&p.workspace_id) else {
                continue;
            };
            let issues = workers::read_issues(&dir);
            let tasks: Vec<Value> = workers::read_tasks(&dir)
                .into_iter()
                .filter_map(|t| serde_json::to_value(t).ok())
                .collect();
            let claims = serde_json::to_value(workers::read_claims(&dir)).unwrap_or(Value::Null);
            let cards = due::due_cards(&issues, &tasks, &claims, now, awake);
            if cards.is_empty() {
                if p.due_notice.is_some() {
                    let mut p2 = p.clone();
                    p2.due_notice = None;
                    let _ = self.store.put(p2);
                }
                continue;
            }
            // 冷却：同一批卡 30 分钟内只叫一次（负责人不响应也不刷屏）
            if let Some(n) = &p.due_notice {
                let same = cards.iter().all(|c| n.ids.iter().any(|i| i == &c.id));
                if same && now - n.at < DUE_COOLDOWN_MS {
                    continue;
                }
            }
            let msg = due::due_message(&p.name, &cards);
            if self.wake(host, &p.workspace_id, "checkback", Some(&msg)).is_ok() {
                let mut p2 = p.clone();
                p2.due_notice = Some(store::DueNotice {
                    at: now,
                    ids: cards.iter().map(|c| c.id.clone()).collect(),
                });
                let _ = self.store.put(p2);
            }
        }
    }
}
