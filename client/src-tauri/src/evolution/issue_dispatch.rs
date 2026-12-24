//! D57 v7 §5.2 / §8：事项会话的派发侧——把 `runState=idle` 的事项卡变成一条会话。
//!
//! 链路（每 tick 走一遍，幂等）：
//!
//! 1. 逐项目读 `issues.json`，挑出「该开跑」的卡：非终态、`runState` 是 idle/unknown、
//!    且 `sessions.json` 里还没有活会话（有 sid 且那个会话还在跑 → 跳过）；
//! 2. 建隔离 worktree（`{userDir}/evolution/wt/<issueId>`，分支 `issue/<issueId>`）；
//!    **已存在就复用**（重启后接着跑，同一个目录同一个分支，不新开工作树）；
//! 3. `session.start{origin:'project-issue', title:'[事项] <title>', workspace:<worktree>}`；
//! 4. `sessions.json` 记 `issueId → {sid, workspace, at}`；卡置 `runState=running`；
//! 5. 首条 `user.message` = `[事项状态]` 块 + 事项正文（下一轮起由 judge 的注入接管）。
//!
//! 与任务层（`workers.rs`）无关：事项会话**不派任务**，它自己干。

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use super::judge::{self, write_sessions, IssueSession};
use super::now_ms;
use super::workers::{read_issues, write_issue};
use super::Runtime;
use crate::agent_bridge::AgentHost;

/// 同一事项两次派发之间的冷却（避免建会话失败后每 tick 重试）
const DISPATCH_COOLDOWN_MS: i64 = 60_000;
/// 事项会话登记「还算活着」的窗口：窗口内不重派（回合间的 idle 不算会话结束）。
/// 超窗则视为会话已消失（用户删了 / 壳重启丢了），重新派一条。
const SESSION_ALIVE_WINDOW_MS: i64 = 30 * 60_000;

fn wt_root(user_dir: &Path) -> PathBuf {
    user_dir.join("evolution").join("wt")
}

/// 事项卡该不该开跑。返回 None = 不动（已在跑 / 终态 / 等人 / 冷却中）。
fn should_dispatch(issue: &Value, entry: Option<&IssueSession>, now: i64) -> bool {
    let stage = issue["stage"].as_str().unwrap_or("received");
    if matches!(stage, "done" | "cancelled") {
        return false;
    }
    let run_state = issue["runState"].as_str().unwrap_or("idle");
    // waiting_decision / blocked / paused 都不是「可以自己开跑」的状态
    if !matches!(run_state, "idle" | "unknown" | "") {
        return false;
    }
    // 自主度 hold：用户让先停，不自动开跑
    if issue["autoState"].as_str().unwrap_or("free") == "hold" {
        return false;
    }
    if let Some(e) = entry {
        if now - e.updated_at < DISPATCH_COOLDOWN_MS {
            return false;
        }
        // 已经有事项会话：不重开一个，交给 nextStep 注入继续推进。
        // 只有「会话没建起来（sessionId 空）」或「登记很久没动过（会话大概率没了）」
        // 才重派——否则卡一旦回到 idle（回合间就是 idle），每个冷却周期都会多开一条会话。
        if !e.session_id.is_empty() && now - e.updated_at < SESSION_ALIVE_WINDOW_MS {
            return false;
        }
    }
    true
}

impl Runtime {
    /// tick 入口：逐项目把该开跑的事项卡派出去（幂等，失败下一轮再来）
    pub(crate) fn run_issue_dispatch(&self, host: &AgentHost) -> bool {
        let projects = self.store.all();
        // 有卡该开跑（本轮没派成也算）就回传 true，让 tick 保持 30s 节奏而不是睡满空闲上限
        let mut pending = false;
        for p in projects {
            if !p.enabled || p.workspace_path.trim().is_empty() {
                continue;
            }
            // 用户把项目暂停了就不该自作主张派事项会话（status=paused 是“先停”的信号）
            if p.status == "paused" {
                continue;
            }
            let Some(dir) = self.store.project_dir_of(&p.workspace_id) else {
                continue;
            };
            let issues = read_issues(&dir);
            if issues.is_empty() {
                continue;
            }
            let map = judge::read_sessions(&dir);
            let now = now_ms();
            for card in &issues {
                let id = card["id"].as_str().unwrap_or("");
                if id.is_empty() {
                    continue;
                }
                let entry = map.get(id).cloned();
                if !should_dispatch(card, entry.as_ref(), now) {
                    continue;
                }
                // 有 sid 但会话还活着（上次没刷新过时间戳）→ 按活会话算，不动
                if let Some(e) = entry.as_ref() {
                    if self.session_alive(&e.session_id) {
                        continue;
                    }
                }
                // 本 tick 有卡该开跑：即便派发失败（已记冷却）也让 tick 收紧一档
                pending = true;
                if let Err(e) = self.dispatch_issue(host, &p, &dir, card) {
                    crate::hlog!(
                        "[bbc-evolution] 事项 {} 派发失败：{e}",
                        card["id"].as_str().unwrap_or("?")
                    );
                    // 记一次尝试（冷却），别每 tick 重试
                    let mut m = map.clone();
                    let mut e = m.get(id).cloned().unwrap_or_default();
                    e.issue_id = id.to_string();
                    e.updated_at = now;
                    e.created_at = if e.created_at == 0 { now } else { e.created_at };
                    m.insert(id.to_string(), e);
                    let _ = write_sessions(&dir, &m);
                }
            }
        }
        pending
    }

    /// 单个事项：建/复用 worktree → 起会话 → 落映射 → 置 running → 发首条消息
    fn dispatch_issue(
        &self,
        host: &AgentHost,
        p: &super::store::EvolutionProject,
        dir: &Path,
        card: &Value,
    ) -> Result<(), String> {
        let id = card["id"].as_str().unwrap_or("");
        let title = card["title"].as_str().unwrap_or("").trim().to_string();
        let project_root = PathBuf::from(&p.workspace_path);
        let root = wt_root(&self.store.user_dir().unwrap_or_default());
        let wt_path = root.join(safe_segment(id));
        let branch = format!("issue/{id}");
        // 已存在就复用（重启接着跑）；否则按 §5.2 从项目 HEAD 建
        let workspace = if wt_path.join(".git").exists() {
            wt_path
        } else {
            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            // create_worktree 的命名是 `<taskId>-<ts>`；事项沿用同一套机制，
            // 但目录名去掉 ts（重启要能复用同一路径）
            let wt = create_worktree_named(&project_root, &root, &safe_segment(id), &branch, ts)?;
            wt
        };
        let session_title = format!("[事项] {title}");
        let sid = host.start_session(
            &workspace.to_string_lossy(),
            &p.mode,
            p.model.as_deref(),
            Some(&session_title),
            Some("project-issue"),
            None,
            None,
        )?;
        // 先落映射再发消息：RT 可能在回执前就发 session.state
        let mut map = judge::read_sessions(dir);
        let now = now_ms();
        map.insert(
            id.to_string(),
            IssueSession {
                issue_id: id.to_string(),
                session_id: sid.clone(),
                workspace: workspace.to_string_lossy().into_owned(),
                branch: branch.clone(),
                created_at: now,
                updated_at: now,
                ..Default::default()
            },
        );
        write_sessions(dir, &map)?;
        // 卡置 running（不碰 stage——阶段由会话自己推进）
        let mut next = card.clone();
        next["runState"] = json!("running");
        next["updatedAt"] = json!(now);
        write_issue(dir, &next)?;
        // 首条消息：`[事项状态]` 块 + 正文（下一轮起由 judge 注入接手）
        let block = judge::state_block(&next, &[]);
        let mut text = format!("{block}\n");
        text.push_str(&issue_body(&next));
        // §5.4：事项会话不是后台轮——用户在「看过程」里能看到它整段过程，所以 bg=false
        let rep = host
            .request(
                "user.message",
                json!({
                    "sessionId": sid,
                    "text": text,
                    "attachments": [],
                    "thinking": Value::Null,
                    "source": "external",
                    "bg": false,
                }),
            )
            .map_err(|e| format!("发首条消息失败：{e}"))?;
        if rep["type"] == "error" {
            return Err(format!(
                "消息被拒：{}",
                rep["message"].as_str().unwrap_or("runtime error")
            ));
        }
        crate::hlog!("[bbc-evolution] 事项 {id} 已派发：{sid}");
        Ok(())
    }

    /// 会话是否还活着（`session.list` 里能查到且不在终态）
    fn session_alive(&self, sid: &str) -> bool {
        self.sessions
            .lock()
            .unwrap()
            .get(sid)
            .map(|_| true)
            .unwrap_or(false)
    }
}

/// 事项正文（首条消息里给会话看的那一段）
fn issue_body(card: &Value) -> String {
    let mut out = String::new();
    if let Some(s) = card["summary"].as_str().filter(|s| !s.trim().is_empty()) {
        out.push_str(&format!("{s}\n\n"));
    }
    if let Some(reqs) = card["requirements"].as_array() {
        let live: Vec<&str> = reqs
            .iter()
            .filter_map(|r| r["text"].as_str())
            .filter(|t| !t.trim().is_empty())
            .collect();
        if !live.is_empty() {
            out.push_str("要求：\n");
            for t in live {
                out.push_str(&format!("- {t}\n"));
            }
            out.push('\n');
        }
    }
    if let Some(steps) = card["plan"]["steps"].as_array().filter(|a| !a.is_empty()) {
        out.push_str("计划：\n");
        for s in steps {
            let t = s["title"].as_str().unwrap_or("");
            let st = s["status"].as_str().unwrap_or("todo");
            let mark = match st {
                "done" => "x",
                "doing" => ">",
                _ => " ",
            };
            out.push_str(&format!("- [{mark}] {t}\n"));
        }
        out.push('\n');
    }
    out.push_str(&format!("事项编号 {}.", card["id"].as_str().unwrap_or("")));
    out.shrink_to_fit();
    out
}

/// 目录/分支安全段（与 workers 的 `safe_segment` 同口径，但这里要稳定可复用）
fn safe_segment(raw: &str) -> String {
    let s: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect();
    if s.is_empty() {
        "issue".into()
    } else {
        s
    }
}

/// 建一个**固定名字**的隔离工作树（`git worktree add <root>/<name> -b <branch> HEAD`）。
///
/// 与 `workers::create_worktree` 差一个 ts：事项要跨重启复用同一路径，名字必须稳定。
fn create_worktree_named(
    project_root: &Path,
    worktrees_root: &Path,
    name: &str,
    branch: &str,
    _ts: i64,
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(worktrees_root).map_err(|e| format!("建工作树目录失败：{e}"))?;
    let path = worktrees_root.join(name);
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(project_root)
        .arg("worktree")
        .arg("add")
        .arg(&path)
        .arg("-b")
        .arg(branch)
        .arg("HEAD")
        .output()
        .map_err(|e| format!("运行 git 失败：{e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let _ = std::fs::remove_dir_all(&path);
        return Err(if stderr.is_empty() {
            "git worktree add 退出非零".into()
        } else {
            format!("为 {name} 建隔离工作树失败：{stderr}")
        });
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn card(run_state: &str, stage: &str) -> Value {
        json!({
            "id": "I-007",
            "title": "修复登录超时",
            "summary": "超时时间是硬编码 3s",
            "stage": stage,
            "runState": run_state,
            "autoState": "free",
            "requirements": [{"text": "改成可配置"}],
            "plan": {"steps": [{"title": "定位", "status": "done"}, {"title": "改配置", "status": "todo"}]},
        })
    }

    #[test]
    fn dispatches_idle_cards_only() {
        let now = 1_000_000;
        assert!(should_dispatch(&card("idle", "received"), None, now));
        assert!(should_dispatch(&card("unknown", "implementing"), None, now));
        // 已在跑 / 等决策 / 停了 / 终态，都不派
        assert!(!should_dispatch(
            &card("running", "implementing"),
            None,
            now
        ));
        assert!(!should_dispatch(
            &card("waiting_decision", "implementing"),
            None,
            now
        ));
        assert!(!should_dispatch(&card("paused", "implementing"), None, now));
        assert!(!should_dispatch(&card("idle", "done"), None, now));
        assert!(!should_dispatch(&card("idle", "cancelled"), None, now));
        // autoState=hold：用户让先停
        let mut held = card("idle", "received");
        held["autoState"] = json!("hold");
        assert!(!should_dispatch(&held, None, now));
    }

    #[test]
    fn cooldown_blocks_immediate_retry() {
        let now = 1_000_000_000;
        // 派发失败（没拿到 sessionId）→ 冷却后重试
        let no_sess = IssueSession {
            session_id: String::new(),
            updated_at: now - 1_000,
            created_at: now - 1_000,
            ..Default::default()
        };
        assert!(!should_dispatch(
            &card("idle", "received"),
            Some(&no_sess),
            now
        ));
        let old = IssueSession {
            session_id: String::new(),
            updated_at: now - DISPATCH_COOLDOWN_MS - 1,
            created_at: now - DISPATCH_COOLDOWN_MS - 1,
            ..Default::default()
        };
        assert!(should_dispatch(&card("idle", "received"), Some(&old), now));
    }

    /// 已经有事项会话时不能重开：回合间的 idle 不是「会话结束」。
    #[test]
    fn existing_session_is_not_redispatched() {
        let now = 1_000_000_000;
        let live = IssueSession {
            session_id: "sess-1".into(),
            updated_at: now - 10 * 60_000,
            created_at: now - 10 * 60_000,
            ..Default::default()
        };
        assert!(!should_dispatch(
            &card("idle", "received"),
            Some(&live),
            now
        ));
        // 登记超过窗口（会话大概率没了）→ 重新派一条
        let stale = IssueSession {
            session_id: "sess-1".into(),
            updated_at: now - SESSION_ALIVE_WINDOW_MS - 1,
            created_at: now - SESSION_ALIVE_WINDOW_MS - 1,
            ..Default::default()
        };
        assert!(should_dispatch(
            &card("idle", "received"),
            Some(&stale),
            now
        ));
    }

    #[test]
    fn body_carries_summary_requirements_and_plan() {
        let text = issue_body(&card("idle", "received"));
        assert!(text.contains("超时时间是硬编码 3s"));
        assert!(text.contains("- 改成可配置"));
        assert!(text.contains("- [x] 定位"));
        assert!(text.contains("- [ ] 改配置"));
        assert!(text.ends_with("事项编号 I-007."));
    }

    #[test]
    fn safe_segment_keeps_ids_reusable() {
        assert_eq!(safe_segment("I-007"), "I-007");
        assert_eq!(safe_segment("a/b c"), "a-b-c");
        assert_eq!(safe_segment(""), "issue");
    }
}
