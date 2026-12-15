//! D50 Agent Hooks 执行器（D50 §3.3）：spawn hook 进程、stdin 送 JSON、
//! 退出码/JSON 输出双通道解析、超时杀树、可中断等待、async 后台池。
//!
//! 执行面口径（决策 4 / 6 / 7）：
//! - **默认 fail-open**：exit 2 与 JSON 决策才是阻断；其它非零、超时、缺解释
//!   器、stdout 非法 JSON 一律按「非阻断错误」处理（记 `hook.run`，不喂模型、
//!   不影响回合）；超时 SIGTERM 宽限 1s → SIGKILL 杀进程组
//! - **缺脚本启发式**（Claude Code 同款）：exit 2 且 stdout 为空、stderr 含
//!   `No such file` / `can't open`（大小写不敏感）→ 按非阻断错误处理
//! - **JSON 决策 > exit 2 > exit 0 纯文本**；`hookSpecificOutput.hookEventName`
//!   与当前事件不符则整段忽略
//! - async hook：后台不等、不参与决策（decision/permissionDecision 字段丢弃），
//!   单条硬上限 300s（差异 ③），完成后由池线程直接落 `hook.run`
//!
//! hook 进程**不进 bbrt-sec 沙箱**（决策 8-①：与 stdio MCP server 同级，用户
//! 显式配置的可信代码）；杀树复用 [`crate::loop_runner`] 同款的进程组口径
//! （unix setpgid + kill(-pgid)，Windows taskkill /T，CREATE_NO_WINDOW）。

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::Value;

use crate::hooks::{
    HookDef, HookEvent, HookSource, CONTEXT_CAP_CHARS, CONTEXT_EVENT_CAP_CHARS,
    HOOK_ASYNC_TIMEOUT_MAX_SECS, REASON_CAP_CHARS,
};
use bbrt_sec::sandbox::procgrp::{ProcGroup, SIGKILL, SIGTERM};
use crate::loop_runner::EventLog;

const OUT_CAP_BYTES: u64 = 64 * 1024;
const WAIT_SLICE_MS: u64 = 100;
const KILL_GRACE: Duration = Duration::from_secs(1);

/// PreToolUse 的 JSON 决策（deny > ask > allow 由调用方合并）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookPermission {
    Allow,
    Deny,
    Ask,
}

impl HookPermission {
    pub fn as_str(self) -> &'static str {
        match self {
            HookPermission::Allow => "allow",
            HookPermission::Deny => "deny",
            HookPermission::Ask => "ask",
        }
    }
}

/// 单条 hook 的执行结果（决策字段全按事件语义解释；正文 stdout 不落 WAL）
#[derive(Debug, Clone)]
pub struct HookOutcome {
    pub event: HookEvent,
    pub hook_id: String,
    pub source: String,
    pub exit: Option<i32>,
    pub timed_out: bool,
    pub interrupted: bool,
    /// 缺脚本启发式命中（exit 2 但按非阻断处理）
    pub missing_script: bool,
    /// PreToolUse JSON 决策
    pub permission: Option<HookPermission>,
    pub permission_reason: Option<String>,
    /// Stop 式阻断（顶层 `decision: "block"` 的 reason / exit 2 的 stderr）
    pub block: Option<String>,
    /// 上下文注入（JSON additionalContext；纯文本 stdout 仅 UserPromptSubmit /
    /// SessionStart 有效）
    pub additional_context: Option<String>,
    /// 工作台顶部提示（一次性）
    pub system_message: Option<String>,
    /// PreToolUse 改参（整体替换的输入，调用方做反向别名后重过 gate）
    pub updated_input: Option<Value>,
    /// PostToolUse 反馈（exit 2 stderr / block reason / additionalContext）
    pub feedback: Option<String>,
    pub duration_ms: u64,
    /// stdout 头部（≤200 字符；测试与调试用，不落 WAL）
    pub stdout_head: String,
}

impl HookOutcome {
    /// 非阻断失败（其它非零 / 超时 / 缺脚本）：记 WAL、不影响回合
    pub fn is_nonblocking_error(&self) -> bool {
        !matches!(self.exit, Some(0) | Some(2)) || self.timed_out || self.interrupted
    }
}

/// hook JSON 输出（Claude Code 同形；`continue`/`stopReason`/`terminalSequence`
/// 本宿主不消费——D50 §9）
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct HookJson {
    decision: Option<String>,
    reason: Option<String>,
    system_message: Option<String>,
    hook_specific_output: Option<HookSpecificJson>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct HookSpecificJson {
    hook_event_name: Option<String>,
    permission_decision: Option<String>,
    permission_decision_reason: Option<String>,
    updated_input: Option<Value>,
    additional_context: Option<String>,
}

/// 一次同步执行的全部输入
pub struct SpawnCtx<'a> {
    pub event: HookEvent,
    pub def: &'a HookDef,
    /// 已做兼容层变换（[`crate::hooks::compat_input`]）的 stdin JSON
    pub input: &'a Value,
    /// hook 工作目录 = 会话项目目录（BBC_PROJECT_DIR）
    pub cwd: Option<&'a Path>,
    /// BBC_* / CLAUDE_PROJECT_DIR 等环境注入
    pub extra_env: &'a [(String, String)],
    pub interrupt: Option<&'a AtomicBool>,
    /// async 池传 Some(≤300) 收紧上限
    pub timeout_override: Option<u64>,
}

/// 截断到上限（按字符，CJK 友好；Claude Code 同为字符口径）
pub fn cap_chars(s: &str, cap: usize) -> String {
    if s.chars().count() <= cap {
        return s.to_string();
    }
    s.chars().take(cap).collect()
}

/// 执行单条 hook（同步等齐；async 池内也走这里）
pub fn run_hook(ctx: SpawnCtx) -> HookOutcome {
    let started = Instant::now();
    let mut out = HookOutcome {
        event: ctx.event,
        hook_id: ctx.def.id.clone(),
        source: ctx.def.source.to_string(),
        exit: None,
        timed_out: false,
        interrupted: false,
        missing_script: false,
        permission: None,
        permission_reason: None,
        block: None,
        additional_context: None,
        system_message: None,
        updated_input: None,
        feedback: None,
        duration_ms: 0,
        stdout_head: String::new(),
    };
    let timeout = ctx
        .timeout_override
        .unwrap_or(ctx.def.timeout_secs)
        .min(if ctx.def.is_async {
            HOOK_ASYNC_TIMEOUT_MAX_SECS
        } else {
            600
        })
        .max(1);

    let mut cmd = spawn_command(&ctx.def.command);
    ProcGroup::configure(&mut cmd);
    #[cfg(windows)]
    {
        // hooks 不弹控制台窗：CREATE_NO_WINDOW 与 ProcGroup 的
        // CREATE_NEW_PROCESS_GROUP 一起置（creation_flags 是整体赋值）
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }
    if let Some(dir) = ctx.cwd {
        cmd.current_dir(dir);
    }
    cmd.env("BBC_HOOK_EVENT", ctx.event.as_str())
        .env("BBC_HOOK_ID", &ctx.def.id)
        .env("BBC_HOST", "baobaochat");
    for (k, v) in ctx.extra_env {
        cmd.env(k, v);
    }
    cmd.env_remove("BBC_RT_DATA_DIR");
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(_) => {
            out.exit = Some(-1);
            out.duration_ms = started.elapsed().as_millis() as u64;
            return out;
        }
    };
    if let Some(mut stdin) = child.stdin.take() {
        // 尾部补换行：cat >> log 类记录脚本按行落盘友好（JSON 语法不受影响）
        let _ = stdin.write_all(format!("{}\n", ctx.input.to_string()).as_bytes());
        // drop = 关闭 stdin，脚本读到 EOF
    }
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let out_rx = capture(stdout_pipe);
    let err_rx = capture(stderr_pipe);
    // 杀树句柄（unix=进程组 pgid；windows=Job Object）——先 adopt 再把 child
    // move 进 wait 线程
    let group = ProcGroup::adopt(&child, None);
    let done_rx = wait_thread(child);

    let deadline = started + Duration::from_secs(timeout);
    let mut status: Option<i32> = None;
    loop {
        if let Ok(code) = done_rx.recv_timeout(Duration::from_millis(WAIT_SLICE_MS)) {
            status = Some(code);
            break;
        }
        if let Some(flag) = ctx.interrupt {
            if flag.load(Ordering::Relaxed) {
                out.interrupted = true;
                group.signal(SIGTERM);
                std::thread::sleep(Duration::from_millis(100));
                group.signal(SIGKILL);
                break;
            }
        }
        if Instant::now() >= deadline {
            out.timed_out = true;
            group.signal(SIGTERM);
            std::thread::sleep(Duration::from_millis(100));
            group.signal(SIGKILL);
            break;
        }
    }
    if status.is_none() {
        // 中断 / 超时杀树路径：wait 线程回收退出码（拿不到按 -1 记，防僵尸）
        status = done_rx.recv_timeout(KILL_GRACE).ok().or(Some(-1));
    }
    out.exit = status;
    let stdout = out_rx.recv().unwrap_or_default();
    let stderr = err_rx.recv().unwrap_or_default();
    out.stdout_head = cap_chars(stdout.trim(), 200);
    out.duration_ms = started.elapsed().as_millis() as u64;
    classify(ctx.event, &mut out, &stdout, &stderr);
    out
}

fn spawn_command(command: &str) -> Command {
    #[cfg(unix)]
    {
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(command);
        cmd
    }
    #[cfg(windows)]
    {
        let mut cmd = Command::new("powershell");
        cmd.args(["-NoProfile", "-NonInteractive", "-Command"]).arg(command);
        cmd
    }
}

/// 后台读管道（64KB 截断；stdout/stderr 通用）
fn capture<R: Read + Send + 'static>(pipe: Option<R>) -> std::sync::mpsc::Receiver<String> {
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    if let Some(pipe) = pipe {
        std::thread::Builder::new()
            .name("bbc-hook-cap".into())
            .spawn(move || {
                let mut buf = Vec::new();
                let mut limited = pipe.take(OUT_CAP_BYTES);
                let _ = limited.read_to_end(&mut buf);
                let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
            })
            .ok();
    } else {
        tx.send(String::new()).ok();
    }
    rx
}

fn wait_thread(mut child: Child) -> std::sync::mpsc::Receiver<i32> {
    let (tx, rx) = std::sync::mpsc::channel::<i32>();
    std::thread::Builder::new()
        .name("bbc-hook-wait".into())
        .spawn(move || {
            let code = child.wait().ok().and_then(|s| s.code()).unwrap_or(-1);
            let _ = tx.send(code);
        })
        .ok();
    rx
}

/// 退出码 / JSON 输出双通道判读（D50 §3.3）
fn classify(event: HookEvent, out: &mut HookOutcome, stdout: &str, stderr: &str) {
    let trimmed = stdout.trim();
    let parsed: Option<HookJson> = if trimmed.is_empty() {
        None
    } else {
        serde_json::from_str(trimmed).ok()
    };
    let stderr_trim = stderr.trim();

    // 缺脚本启发式（先于阻断判定；Claude Code 同款）
    if out.exit == Some(2)
        && trimmed.is_empty()
        && (stderr_trim.to_lowercase().contains("no such file")
            || stderr_trim.to_lowercase().contains("can't open"))
    {
        out.missing_script = true;
        return;
    }

    let mut plain_context: Option<String> = None;
    match parsed {
        Some(json) => {
            out.system_message = json
                .system_message
                .as_deref()
                .map(|s| cap_chars(s, REASON_CAP_CHARS));
            if let Some(spec) = json.hook_specific_output {
                // hookEventName 不符 → 整段 specific 忽略（防串事件）
                let matched = spec
                    .hook_event_name
                    .as_deref()
                    .map(|n| n == event.as_str())
                    .unwrap_or(false);
                if matched {
                    out.permission = spec.permission_decision.as_deref().and_then(|d| match d {
                        "allow" => Some(HookPermission::Allow),
                        "deny" => Some(HookPermission::Deny),
                        "ask" => Some(HookPermission::Ask),
                        _ => None,
                    });
                    out.permission_reason = spec
                        .permission_decision_reason
                        .as_deref()
                        .map(|s| cap_chars(s, REASON_CAP_CHARS));
                    out.updated_input = spec.updated_input.clone();
                    out.additional_context = spec
                        .additional_context
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .map(|s| cap_chars(s, CONTEXT_CAP_CHARS));
                }
            }
            if json.decision.as_deref() == Some("block") {
                out.block = Some(cap_chars(
                    json.reason.as_deref().unwrap_or("hook 要求继续"),
                    REASON_CAP_CHARS,
                ));
            }
        }
        None if !trimmed.is_empty() && out.exit == Some(0) => {
            // 纯文本 stdout：仅 UserPromptSubmit / SessionStart 当上下文
            if matches!(event, HookEvent::UserPromptSubmit | HookEvent::SessionStart) {
                plain_context = Some(cap_chars(trimmed, CONTEXT_CAP_CHARS));
            }
        }
        None => {}
    }
    if let Some(ctx) = plain_context {
        out.additional_context = Some(ctx);
    }

    // exit 2 = 阻断（stderr 是消息；JSON 已给决策/原因时优先 JSON）
    if out.exit == Some(2) {
        match event {
            HookEvent::PreToolUse => {
                if out.permission.is_none() {
                    out.permission = Some(HookPermission::Deny);
                    out.permission_reason = Some(cap_chars(stderr_trim, REASON_CAP_CHARS));
                }
            }
            HookEvent::Stop | HookEvent::SubagentStop => {
                if out.block.is_none() {
                    out.block = Some(cap_chars(stderr_trim, REASON_CAP_CHARS));
                }
            }
            HookEvent::UserPromptSubmit => {
                if out.block.is_none() {
                    out.block = Some(cap_chars(stderr_trim, REASON_CAP_CHARS));
                }
            }
            // PostToolUse：exit 2 不撤销已执行的工具，stderr 作为反馈给模型
            HookEvent::PostToolUse => {
                if !stderr_trim.is_empty() {
                    out.feedback = Some(cap_chars(stderr_trim, REASON_CAP_CHARS));
                }
            }
            // SessionStart/SessionEnd/Notification/压缩/中断：仅提示用户，不阻断
            _ => {}
        }
    }
    // feedback 兜底：PostToolUse 的 additionalContext / block reason 都进反馈
    if event == HookEvent::PostToolUse {
        if out.feedback.is_none() {
            if let Some(b) = &out.block {
                out.feedback = Some(b.clone());
            } else if let Some(c) = &out.additional_context {
                out.feedback = Some(c.clone());
            }
        }
        // PostToolUse 无决策语义
        out.permission = None;
        out.block = None;
    }
    // 非 command 事件的决策字段无意义，清掉防误用
    if matches!(
        event,
        HookEvent::Notification
            | HookEvent::SessionEnd
            | HookEvent::PreCompact
            | HookEvent::PostCompact
            | HookEvent::Interrupt
    ) {
        out.permission = None;
        out.block = None;
        out.updated_input = None;
    }
    // 非 PreToolUse 的改参无意义
    if event != HookEvent::PreToolUse {
        out.updated_input = None;
    }
    out.additional_context = out.additional_context.take().filter(|s| !s.trim().is_empty());
    out.reason_normalize();
}

impl HookOutcome {
    fn reason_normalize(&mut self) {
        if let Some(r) = &mut self.block {
            *r = cap_chars(r.trim(), REASON_CAP_CHARS);
        }
        if let Some(r) = &mut self.permission_reason {
            *r = cap_chars(r.trim(), REASON_CAP_CHARS);
        }
    }
}

// ---------- 异步池（D50 §3.3：并发 4、队列 64、硬上限 300s） ----------

const POOL_MAX_CONCURRENT: usize = 4;
const POOL_QUEUE_CAP: usize = 64;

/// 一条待跑的后台 hook
pub struct AsyncJob {
    pub session_id: String,
    pub event: HookEvent,
    pub def: HookDef,
    pub input: Value,
    pub cwd: Option<PathBuf>,
    pub extra_env: Vec<(String, String)>,
}

struct PoolShared {
    running: Mutex<usize>,
    cv: Condvar,
}

/// 后台 hook 池：提交即返回；队列满丢弃（调用方落 `hook.dropped`）。完成由
/// 池线程直接落 `hook.run`（EventLog 是 Arc，会话已结束也能落）。
pub struct AsyncHookPool {
    queue: Mutex<VecDeque<AsyncJob>>,
    shared: Arc<PoolShared>,
}

impl AsyncHookPool {
    /// 启动池（一个 RT 进程一个；dispatcher 线程常驻）
    pub fn spawn(wal: Arc<dyn EventLog>) -> Arc<Self> {
        let pool = Arc::new(AsyncHookPool {
            queue: Mutex::new(VecDeque::new()),
            shared: Arc::new(PoolShared {
                running: Mutex::new(0),
                cv: Condvar::new(),
            }),
        });
        let weak = Arc::downgrade(&pool);
        let wal_dispatcher = Arc::clone(&wal);
        std::thread::Builder::new()
            .name("bbc-hook-pool".into())
            .spawn(move || loop {
                let Some(pool) = weak.upgrade() else { return };
                let mut queue = pool.queue.lock().unwrap_or_else(|e| e.into_inner());
                // 派发：并发 < 4 时从队列取活起线程（worker 收尾后 notify 唤醒）
                {
                    let mut running =
                        pool.shared.running.lock().unwrap_or_else(|e| e.into_inner());
                    while *running < POOL_MAX_CONCURRENT {
                        match queue.pop_front() {
                            Some(job) => {
                                *running += 1;
                                let wal = Arc::clone(&wal_dispatcher);
                                let shared = Arc::clone(&pool.shared);
                                let _ = std::thread::Builder::new()
                                    .name("bbc-hook-async".into())
                                    .spawn(move || {
                                        let def = job.def.clone();
                                        let outcome = run_hook(SpawnCtx {
                                            event: job.event,
                                            def: &def,
                                            input: &job.input,
                                            cwd: job.cwd.as_deref(),
                                            extra_env: &job.extra_env,
                                            interrupt: None,
                                            timeout_override: Some(HOOK_ASYNC_TIMEOUT_MAX_SECS),
                                        });
                                        let payload = run_payload(&outcome, None);
                                        wal.append(
                                            &job.session_id,
                                            "hook.run",
                                            &payload.to_string(),
                                        );
                                        let mut running = shared
                                            .running
                                            .lock()
                                            .unwrap_or_else(|e| e.into_inner());
                                        *running -= 1;
                                        shared.cv.notify_all();
                                    });
                            }
                            None => break,
                        }
                    }
                }
                // 等新提交或 worker 收尾；5s 兜底防漏 notify
                let (guard, _) = pool
                    .shared
                    .cv
                    .wait_timeout(queue, Duration::from_secs(5))
                    .unwrap_or_else(|e| e.into_inner());
                drop(guard);
            })
            .ok();
        pool
    }

    /// 提交（非阻塞）。false=队列满（调用方落 `hook.dropped{reason:queue_full}`）
    pub fn submit(&self, job: AsyncJob) -> bool {
        let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        if queue.len() >= POOL_QUEUE_CAP {
            return false;
        }
        queue.push_back(job);
        drop(queue);
        self.shared.cv.notify_all();
        true
    }

    #[cfg(test)]
    fn pending(&self) -> usize {
        self.queue.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}

/// 插件披露数据（D50 §4：安装确认页/详情页逐条披露 事件 × matcher × 命令原文）。
/// 解析失败返回 None（由调用方按「无 hooks」处理；结构校验在服务端发布侧）
pub fn disclose_hooks(hooks_json_text: &str) -> Option<Vec<Value>> {
    let defs = crate::hooks::parse_for_disclosure(hooks_json_text)?;
    Some(defs)
}

/// `hook.run` 行 payload（stdout 正文不落；reason ≤2KB）
pub fn run_payload(outcome: &HookOutcome, status_message: Option<&str>) -> Value {
    serde_json::json!({
        "event": outcome.event.as_str(),
        "hookId": outcome.hook_id,
        "source": outcome.source,
        "statusMessage": status_message,
        "exit": outcome.exit,
        "decision": outcome.permission.map(|p| p.as_str()),
        "blocked": outcome.block.is_some(),
        "hasContext": outcome.additional_context.is_some(),
        "hasRewrite": outcome.updated_input.is_some(),
        "durationMs": outcome.duration_ms,
        "timedOut": outcome.timed_out,
        "interrupted": outcome.interrupted,
        "missingScript": outcome.missing_script,
        "nonblockingError": outcome.is_nonblocking_error() && outcome.exit != Some(0),
        "reason": outcome.block.as_deref().or(outcome.permission_reason.as_deref()).map(|r| cap_chars(r, REASON_CAP_CHARS)),
        "stdoutHead": outcome.stdout_head,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;

    fn def(command: &str) -> HookDef {
        HookDef {
            id: "user#Test[0].hooks[0]".into(),
            source: HookSource::User,
            event: HookEvent::Stop,
            matcher_raw: String::new(),
            matcher: None,
            command: command.into(),
            timeout_secs: 10,
            is_async: false,
            status_message: None,
            scope: crate::hooks::HookScope::Main,
        }
    }

    fn run(event: HookEvent, command: &str) -> HookOutcome {
        let d = def(command);
        run_hook(SpawnCtx {
            event,
            def: &d,
            input: &serde_json::json!({"session_id": "s1", "hook_event_name": event.as_str()}),
            cwd: None,
            extra_env: &[],
            interrupt: None,
            timeout_override: None,
        })
    }

    #[test]
    fn pretooluse_json_deny() {
        let out = run(
            HookEvent::PreToolUse,
            r#"printf '{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"禁 push --force"}}'"#,
        );
        assert_eq!(out.exit, Some(0));
        assert_eq!(out.permission, Some(HookPermission::Deny));
        assert_eq!(out.permission_reason.as_deref(), Some("禁 push --force"));
    }

    #[test]
    fn wrong_event_name_specific_ignored() {
        let out = run(
            HookEvent::PreToolUse,
            r#"printf '{"hookSpecificOutput":{"hookEventName":"Stop","permissionDecision":"deny"}}'"#,
        );
        assert_eq!(out.permission, None, "hookEventName 不符 → specific 忽略");
    }

    #[test]
    fn stop_exit2_blocks_with_stderr() {
        let out = run(HookEvent::Stop, r#"echo "先跑测试" >&2; exit 2"#);
        assert_eq!(out.exit, Some(2));
        assert_eq!(out.block.as_deref(), Some("先跑测试"));
    }

    #[test]
    fn nonblocking_error_on_other_exit() {
        let out = run(HookEvent::Stop, "exit 3");
        assert!(out.is_nonblocking_error());
        assert!(out.block.is_none());
        assert!(out.permission.is_none());
    }

    #[test]
    fn plain_stdout_is_context_for_prompt_only() {
        let out = run(HookEvent::UserPromptSubmit, "printf '当前需求 IR-1'");
        assert_eq!(out.additional_context.as_deref(), Some("当前需求 IR-1"));
        let out = run(HookEvent::PreToolUse, "printf 'plain'");
        assert!(out.additional_context.is_none(), "工具事件纯文本不当上下文");
    }

    #[test]
    fn missing_script_not_blocking() {
        // exit 2 + stdout 空 + stderr 含 can't open → 非阻断
        let out = run(
            HookEvent::Stop,
            r#"echo "python3: can't open file 'x.py'" >&2; exit 2"#,
        );
        assert!(out.missing_script);
        assert!(out.block.is_none());
        // 真缺脚本：sh 127，天然非阻断
        let out = run(HookEvent::Stop, "./definitely-not-exist-xyz.py");
        assert_eq!(out.exit, Some(127));
        assert!(out.block.is_none());
    }

    #[test]
    fn timeout_kills_process() {
        let started = Instant::now();
        let mut d = def("sleep 5");
        d.timeout_secs = 1; // 1s 后杀（正常 sleep 要 5s）
        let out = run_hook(SpawnCtx {
            event: HookEvent::Notification,
            def: &d,
            input: &serde_json::json!({}),
            cwd: None,
            extra_env: &[],
            interrupt: None,
            timeout_override: None,
        });
        assert!(out.timed_out);
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "应在 timeout 后很快被杀，实际 {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn interrupt_kills_process() {
        let flag = Arc::new(AtomicBool::new(false));
        let d = def("sleep 5");
        let flag2 = Arc::clone(&flag);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            flag2.store(true, Ordering::Relaxed);
        });
        let started = Instant::now();
        let out = run_hook(SpawnCtx {
            event: HookEvent::PreToolUse,
            def: &d,
            input: &serde_json::json!({}),
            cwd: None,
            extra_env: &[],
            interrupt: Some(&flag),
            timeout_override: None,
        });
        assert!(out.interrupted);
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn additional_context_capped() {
        let out = run(
            HookEvent::UserPromptSubmit,
            "printf 'x%.0s' $(seq 1 20000)",
        );
        let ctx = out.additional_context.unwrap();
        assert_eq!(ctx.chars().count(), CONTEXT_CAP_CHARS);
    }

    #[test]
    fn env_and_cwd_reach_hook() {
        let dir = tempfile::tempdir().unwrap();
        let d = def("pwd; echo $BBC_HOOK_ID");
        let out = run_hook(SpawnCtx {
            event: HookEvent::Notification,
            def: &d,
            input: &serde_json::json!({}),
            cwd: Some(dir.path()),
            extra_env: &[("BBC_HOOK_ID".into(), "user#T".into())],
            interrupt: None,
            timeout_override: None,
        });
        assert!(out.stdout_head.contains(dir.path().to_string_lossy().as_ref()));
        assert!(out.stdout_head.contains("user#T"));
    }

    #[derive(Default)]
    struct FakeLog(pub StdMutex<Vec<(String, String)>>);
    impl EventLog for FakeLog {
        fn append(&self, session_id: &str, type_: &str, payload: &str) {
            self.0
                .lock()
                .unwrap()
                .push((format!("{session_id}:{type_}"), payload.to_string()));
        }
    }

    #[test]
    fn async_pool_runs_jobs_and_writes_wal() {
        let log = Arc::new(FakeLog::default());
        let pool = AsyncHookPool::spawn(Arc::clone(&log) as Arc<dyn EventLog>);
        for i in 0..3 {
            assert!(pool.submit(AsyncJob {
                session_id: format!("s{i}"),
                event: HookEvent::PostToolUse,
                def: def("true"),
                input: serde_json::json!({}),
                cwd: None,
                extra_env: Vec::new(),
            }));
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if log.0.lock().unwrap().len() >= 3 {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(log.0.lock().unwrap().len(), 3, "每条 job 一行 hook.run");
        assert!(pool.pending() == 0);
    }
}

// ---------- 回合侧编排（run_event_hooks：匹配 → stdin 组装 → 同步等齐 / 后台池 → WAL + emit） ----------

use crate::events::{HookPhase, SessionEvent};
use crate::hooks::HookSys;
use crate::loop_runner::LoopDeps;

/// 一次事件触发的全部输入（loop_runner 各插入点构造）
pub struct HookEventRun<'a> {
    pub session_id: &'a str,
    pub deps: &'a LoopDeps,
    pub event: HookEvent,
    /// matcher subject：工具事件=归一后的工具名，其余=来源值（startup 等）
    pub subject: Option<&'a str>,
    /// 会话项目目录（BBC_PROJECT_DIR / cwd；None=用户工作空间由 shell 拼在 extra）
    pub cwd: Option<&'a Path>,
    /// ask | auto-edit | full-auto（映射 Claude Code 取值在 extra 侧完成）
    pub permission_mode: &'a str,
    /// 事件专属字段（prompt / tool_name / tool_input / … / bbc_*），原样并入 stdin
    pub extra: Value,
    pub interrupt: Option<&'a AtomicBool>,
    /// true=全部走后台池不等（SessionEnd/Notification/压缩/中断类）
    pub async_only: bool,
}

/// stdin 公共字段（D50 §3.2）：session_id / hook_event_name / transcript_path（恒空串
/// 差异 ①）/ permission_mode（Claude Code 取值）+ bbc_*；cwd 由 SpawnCtx 落在进程
/// cwd 与 BBC_PROJECT_DIR，json 里同样给一份
fn build_stdin(r: &HookEventRun, hooks: &HookSys, prompt_id: Option<u64>) -> Value {
    let cwd = r.cwd.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let mut base = serde_json::json!({
        "session_id": r.session_id,
        "hook_event_name": r.event.as_str(),
        "cwd": cwd,
        "transcript_path": "",
        "permission_mode": cc_permission_mode(r.permission_mode),
        "bbc_host": "baobaochat",
        "bbc_hook_id": "", // 每条 def 覆写
        "bbc_permission_mode": r.permission_mode,
        "bbc_session": { "workspace": cwd, },
        "bbc_data_dir": hooks.data_dir.as_ref().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
    });
    if let Some(pid) = prompt_id {
        base["prompt_id"] = serde_json::json!(format!("p-{pid}"));
    }
    if let Some(obj) = base.as_object_mut() {
        if let Some(extra) = r.extra.as_object() {
            for (k, v) in extra {
                obj.insert(k.clone(), v.clone());
            }
        }
    }
    base
}

/// ask / auto-edit / full-auto → Claude Code 的 default / acceptEdits / bypassPermissions
fn cc_permission_mode(native: &str) -> &'static str {
    match native {
        "ask" => "default",
        "auto-edit" => "acceptEdits",
        _ => "bypassPermissions",
    }
}

/// 单条 outcome 的 decision 线路串（HistoryItem::Hook.decision 同词表）
pub fn decision_str(outcome: &HookOutcome) -> Option<&'static str> {
    if outcome.permission == Some(HookPermission::Deny) {
        return Some("deny");
    }
    if outcome.permission == Some(HookPermission::Ask) {
        return Some("ask");
    }
    if outcome.permission == Some(HookPermission::Allow) {
        return Some("allow");
    }
    if outcome.block.is_some() {
        return Some("block");
    }
    if outcome.updated_input.is_some() {
        return Some("rewrite");
    }
    if outcome.additional_context.is_some() {
        return Some("context");
    }
    if outcome.timed_out || outcome.interrupted || outcome.is_nonblocking_error() {
        return Some("error");
    }
    None
}

/// 触发一个事件上的全部 hooks：匹配 → 逐条执行（同步等齐 / async 投池）→
/// 每条落 WAL `hook.run` + emit `HookEvent`。返回同步路径的 outcomes（决策合并
/// 由调用方做；async_only=true 时返回空）。
pub fn run_event_hooks(r: HookEventRun) -> Vec<HookOutcome> {
    let defs = r.deps.hooks.match_main(r.event, r.subject);
    if defs.is_empty() {
        return Vec::new();
    }
    let stdin = build_stdin(&r, &r.deps.hooks, None);
    let mut outcomes = Vec::new();
    for def in &defs {
        let mut input = stdin.clone();
        if let Some(obj) = input.as_object_mut() {
            obj.insert("bbc_hook_id".into(), serde_json::json!(def.id));
        }
        let mut extra_env: Vec<(String, String)> = Vec::new();
        if let Some(dir) = r.cwd {
            extra_env.push(("BBC_PROJECT_DIR".into(), dir.to_string_lossy().into_owned()));
            extra_env.push(("CLAUDE_PROJECT_DIR".into(), dir.to_string_lossy().into_owned()));
        }
        extra_env.push(("BBC_SESSION_ID".into(), r.session_id.to_string()));
        if let Some(dd) = &r.deps.hooks.data_dir {
            extra_env.push(("BBC_DATA_DIR".into(), dd.to_string_lossy().into_owned()));
        }
        if let HookSource::Plugin { id, version } = &def.source {
            if let Some(dd) = &r.deps.hooks.data_dir {
                extra_env.push((
                    "BBC_PLUGIN_ROOT".into(),
                    dd.join("eco")
                        .join("plugins")
                        .join(id)
                        .join(version)
                        .to_string_lossy()
                        .into_owned(),
                ));
            }
        }
        let status_message = def.status_message.as_deref();
        if def.is_async || r.async_only {
            let submitted = r.deps.hooks.pool.submit(AsyncJob {
                session_id: r.session_id.to_string(),
                event: r.event,
                def: def.clone(),
                input: input.clone(),
                cwd: r.cwd.map(Path::to_path_buf),
                extra_env: extra_env.clone(),
            });
            if !submitted {
                r.deps.wal.append(
                    r.session_id,
                    "hook.dropped",
                    &serde_json::json!({"hookId": def.id, "reason": "queue_full"}).to_string(),
                );
            }
            continue;
        }
        let outcome = run_hook(SpawnCtx {
            event: r.event,
            def,
            input: &input,
            cwd: r.cwd,
            extra_env: &extra_env,
            interrupt: r.interrupt,
            timeout_override: None,
        });
        let payload = run_payload(&outcome, status_message);
        r.deps.wal.append(r.session_id, "hook.run", &payload.to_string());
        let decision = decision_str(&outcome).map(str::to_string);
        let message = outcome
            .block
            .clone()
            .or_else(|| outcome.permission_reason.clone())
            .or_else(|| outcome.system_message.clone());
        r.deps.sink.emit(SessionEvent::HookEvent {
            session_id: r.session_id.to_string(),
            event: r.event,
            hook_id: def.id.clone(),
            source: def.source.to_string(),
            phase: HookPhase::Finished,
            decision,
            exit: outcome.exit,
            duration_ms: Some(outcome.duration_ms),
            timed_out: outcome.timed_out,
            message,
        });
        outcomes.push(outcome);
    }
    outcomes
}

/// 合并一组 PreToolUse outcomes（deny > ask > allow；updatedInput 多源冲突全忽略）
pub fn merge_pretooluse(outcomes: &[HookOutcome]) -> (Option<HookPermission>, Option<String>, Option<Value>, Option<String>) {
    let mut permission: Option<HookPermission> = None;
    let mut reason: Option<String> = None;
    let mut updated: Option<Value> = None;
    let mut updated_conflict = false;
    for o in outcomes {
        if o.updated_input.is_some() {
            if updated.is_some() {
                updated_conflict = true;
            }
        }
        if let Some(u) = &o.updated_input {
            if updated.is_none() {
                updated = Some(u.clone());
            }
        }
        let p = match o.permission {
            Some(HookPermission::Deny) => Some((HookPermission::Deny, o.permission_reason.clone())),
            Some(HookPermission::Ask) => Some((HookPermission::Ask, o.permission_reason.clone())),
            Some(HookPermission::Allow) => Some((HookPermission::Allow, None)),
            None => None,
        };
        if let Some((p2, r2)) = p {
            let replace = match (permission, p2) {
                (None, _) => true,
                (Some(HookPermission::Allow), _) => p2 != HookPermission::Allow,
                (Some(HookPermission::Ask), HookPermission::Deny) => true,
                _ => false,
            };
            if replace {
                permission = Some(p2);
                reason = r2;
            }
        }
        if let Some(b) = &o.block {
            // exit 2 已折成 deny（PreToolUse）；block 字段不该有值——防御归并
            if permission.is_none() {
                permission = Some(HookPermission::Deny);
                reason = Some(b.clone());
            }
        }
    }
    (
        permission,
        reason,
        if updated_conflict { None } else { updated },
        if updated_conflict { Some("多个 hook 同时改参".into()) } else { None },
    )
}

/// Stop/SessionEnd 等事件的多条 block reason 合并（「; 」连接）
pub fn merge_blocks(outcomes: &[HookOutcome]) -> Option<String> {
    let reasons: Vec<String> = outcomes.iter().filter_map(|o| o.block.clone()).collect();
    if reasons.is_empty() {
        None
    } else {
        Some(cap_chars(&reasons.join("; "), REASON_CAP_CHARS))
    }
}

/// 上下文注入合并（注册序拼接；单事件合计 ≤20,000 字符）
pub fn merge_context(outcomes: &[HookOutcome]) -> Option<String> {
    let parts: Vec<String> = outcomes.iter().filter_map(|o| o.additional_context.clone()).collect();
    if parts.is_empty() {
        return None;
    }
    let mut joined = parts.join("\n\n");
    if joined.chars().count() > CONTEXT_EVENT_CAP_CHARS {
        joined = cap_chars(&joined, CONTEXT_EVENT_CAP_CHARS);
    }
    Some(joined)
}

