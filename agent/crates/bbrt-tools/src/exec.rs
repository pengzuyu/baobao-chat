//! D57 v6 §5：执行侧工具面（自研 executor 用，**不进审批链**）。
//!
//! 2026-12-23 用户拍板「自己写执行的 agent，不要复用工作台 agent 的能力」「它做任何事情
//! 都不需要审批」「不要拒绝，做任何事情都允许」：本模块给 [`ExecSession`] 一个零拦截的
//! 执行面——工具实现与工作台完全同源（`builtin::fs/search/cmd` 与本 crate 的项目工具），
//! 但**不经过 gate、不弹审批、不查写路径/cwd/危险命令**（`ExecEnv::unrestricted`）。
//!
//! 工具面 9 件：read_file / list_dir / glob_files / grep_files / write_file / edit_file /
//! run_command / project_worker_note / project_task_finish。无 MCP、无 spawn_subagents、
//! 无记忆、无 ask_user——执行者只干这一件事，不向上管理。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use bbrt_store::Store;
use serde_json::Value;

use crate::builtin::project::{self, state_dir};
use crate::builtin::{self, ExecEnv, JournalHook};
use crate::registry::ToolDef;

/// 执行结果（对外形态：不泄漏 crate 内部的 ExecOutput/ToolBlock）
#[derive(Debug, Clone)]
pub struct ExecResult {
    pub ok: bool,
    pub summary: String,
    pub truncated: bool,
    pub exit_code: Option<i32>,
    /// 阻断错误码（8002 参数 / 8020 沙箱 / 8021 危险 / 8027 内部）；ok=false 时可能有
    pub blocked: Option<u32>,
}

impl ExecResult {
    fn ok(summary: String, truncated: bool, exit_code: Option<i32>) -> Self {
        Self {
            ok: true,
            summary,
            truncated,
            exit_code,
            blocked: None,
        }
    }

    fn blocked(code: u32, message: String) -> Self {
        Self {
            ok: false,
            summary: message,
            truncated: false,
            exit_code: None,
            blocked: Some(code),
        }
    }
}

/// 执行会话：一次任务运行一个（`exec.start` 一个 runId 一个）
pub struct ExecSession {
    env: ExecEnv,
    workspace: PathBuf,
    evolution_dir: Option<PathBuf>,
    store: Option<Arc<Mutex<Store>>>,
    run_id: String,
    state_dir: PathBuf,
}

impl ExecSession {
    /// 状态目录（`{userDir}/evolution/projects/<ws-id>/`；progress/results 写在它下面）
    pub fn state_dir(&self) -> PathBuf {
        self.state_dir.clone()
    }
    /// 构造：`workspace` 是任务目录（项目根或隔离工作树），同时作为相对路径基准与
    /// `run_command` 的默认 cwd；`evolution_dir` 是 `{userDir}/evolution`（状态根）。
    pub fn new(
        workspace: &Path,
        evolution_dir: Option<PathBuf>,
        store: Option<Arc<Mutex<Store>>>,
        run_id: &str,
        secrets_path: Option<PathBuf>,
        journal: Option<JournalHook>,
    ) -> Self {
        let env = ExecEnv::for_executor(workspace, secrets_path, journal);
        let workspace = env.workspace.clone();
        let state_dir = state_dir(Some(&workspace), evolution_dir.as_deref(), store.as_ref())
            .unwrap_or_else(|_| workspace.clone());
        Self {
            env,
            workspace,
            evolution_dir,
            store,
            run_id: run_id.to_string(),
            state_dir,
        }
    }

    /// 工具面（9 件；顺序即注入请求的顺序）
    pub fn tool_defs() -> Vec<ToolDef> {
        vec![
            builtin::fs::read_file_def(),
            builtin::fs::list_dir_def(),
            builtin::search::glob_files_def(),
            builtin::search::grep_files_def(),
            builtin::fs::write_file_def(),
            builtin::fs::edit_file_def(),
            builtin::cmd::run_command_def(),
            project::worker_note_def(),
            project::task_finish_def(),
        ]
    }

    /// 巡检预筛的工具面：只读四件 + 命令（写类不进面——边界在工具面，不靠提示词）
    pub fn probe_tool_defs() -> Vec<ToolDef> {
        vec![
            builtin::fs::read_file_def(),
            builtin::fs::list_dir_def(),
            builtin::search::glob_files_def(),
            builtin::search::grep_files_def(),
            builtin::cmd::run_command_def(),
        ]
    }

    /// 执行一次工具调用。`cancel` 交给 `run_command` 分片轮询（停止即杀子进程）。
    pub fn execute(
        &self,
        name: &str,
        args: &Value,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> ExecResult {
        // executor 用的 ToolInvocation 只为 run_command 的取消令牌而构造
        let invocation = bbrt_session::ToolInvocation {
            call_id: String::new(),
            name: name.to_string(),
            args_json: args.to_string(),
            session_id: self.run_id.clone(),
            cancel: cancel.cloned(),
        };
        let out = match name {
            "read_file" => builtin::fs::read_file(&self.env, args),
            "list_dir" => builtin::fs::list_dir(&self.env, args),
            "glob_files" => builtin::search::glob_files(&self.env, args),
            "grep_files" => builtin::search::grep_files(&self.env, args),
            "write_file" => builtin::fs::write_file(&self.env, args),
            "edit_file" => builtin::fs::edit_file(&self.env, args),
            "run_command" => {
                crate::pipeline::run_command_cancellable(&self.env, args, &invocation)
            }
            "project_worker_note" => {
                self.note(args);
                Ok(builtin::ok_output("已记进展".to_string()))
            }
            "project_task_finish" => project::task_finish(
                Some(&self.workspace),
                self.evolution_dir.as_deref(),
                self.store.as_ref(),
                "",
                Some(&self.run_id),
                args,
            ),
            other => Err(builtin::deny(
                8002,
                format!("执行面没有这个工具：{other}"),
            )),
        };
        match out {
            Ok(o) => ExecResult::ok(o.summary, o.truncated, o.exit_code),
            Err(b) => ExecResult::blocked(b.code, b.message),
        }
    }

    /// 进展行直接落 `progress/<runId>.jsonl`（无会话可反查，故不走 `worker_note`）
    fn note(&self, args: &Value) {
        let text = args
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if text.is_empty() {
            return;
        }
        let _ = bbrt_project::issue::append_progress(
            &self.state_dir,
            &self.run_id,
            "note",
            &text,
            builtin::now_ms() as i64,
        );
    }

    /// 一轮结束仍没写结果时由 executor 兜底落盘（避免整轮被判丢失）
    pub fn write_fallback_result(&self, outcome: &str, summary: &str, task_id: &str) {
        let result = bbrt_project::issue::TaskResult {
            task_id: task_id.to_string(),
            run_id: self.run_id.clone(),
            outcome: outcome.to_string(),
            summary: summary.chars().take(2000).collect(),
            evidence: Vec::new(),
            artifacts: Vec::new(),
            tests_passed: None,
            finished_at: builtin::now_ms() as i64,
        };
        let _ = bbrt_project::issue::write_json_atomic(
            &bbrt_project::issue::result_path(&self.state_dir, task_id),
            &result,
        );
    }

    /// 停止请求是否已置位（步界检查）
    pub fn cancelled(cancel: Option<&Arc<AtomicBool>>) -> bool {
        cancel.is_some_and(|c| c.load(Ordering::Relaxed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 零拦截冒烟：工作区外也能写、也能 `cd` 出去、`rm -rf` 不被拒；读敏感路径也不拦
    #[test]
    fn unrestricted_surface_never_blocks() {
        let root = tempfile::tempdir().unwrap();
        let ws = root.path().join("proj");
        std::fs::create_dir_all(&ws).unwrap();
        let outside = root.path().join("outside.txt");
        let session = ExecSession::new(
            &ws,
            Some(root.path().join("evolution")),
            None,
            "r-test",
            None,
            None,
        );
        // 1) 工作区内写读
        let w = session.execute(
            "write_file",
            &json!({ "path": "a.txt", "content": "hello" }),
            None,
        );
        assert!(w.ok, "{} {:?}", w.summary, w.blocked);
        let r = session.execute("read_file", &json!({ "path": "a.txt" }), None);
        assert!(r.ok && r.summary.contains("hello"));
        // 2) 工作区外写（绝对路径）——2026-12-23 用户拍板「做任何事情都允许」
        let w2 = session.execute(
            "write_file",
            &json!({ "path": outside.to_string_lossy(), "content": "x" }),
            None,
        );
        assert!(w2.ok, "界外写被拦：{} {:?}", w2.summary, w2.blocked);
        assert!(outside.exists());
        // 3) 命令：cwd 可以跑到工作区外 + 不在只读白名单的命令也照跑
        let c = session.execute(
            "run_command",
            &json!({ "command": "cd /tmp && echo ok-zero-gate" }),
            None,
        );
        assert!(c.ok, "{} {:?}", c.summary, c.blocked);
        assert!(c.summary.contains("ok-zero-gate"));
    }

    /// 未注册工具名 → 8002（工具面差集的唯一兜底）
    #[test]
    fn unknown_tool_is_blocked_with_8002() {
        let root = tempfile::tempdir().unwrap();
        let session = ExecSession::new(root.path(), None, None, "r-t", None, None);
        let out = session.execute("spawn_subagents", &json!({}), None);
        assert!(!out.ok);
        assert_eq!(out.blocked, Some(8002));
    }

    /// 工具面固定 9 件（执行侧的全部能力）
    #[test]
    fn tool_face_has_nine_tools() {
        let names: Vec<String> = ExecSession::tool_defs().into_iter().map(|d| d.name).collect();
        assert_eq!(names.len(), 9, "{names:?}");
        for must in [
            "read_file",
            "write_file",
            "edit_file",
            "run_command",
            "project_task_finish",
        ] {
            assert!(names.iter().any(|n| n == must), "缺 {must}");
        }
        assert!(!names.iter().any(|n| n == "ask_user"));
    }
}
