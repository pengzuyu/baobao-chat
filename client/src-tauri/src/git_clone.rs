//! Git 克隆（2026-12-28 添加项目·Git 仓库）：工作台「+」除了打开本地目录，还能给一个
//! Git 地址由壳侧克隆到用户选的位置，克隆完的目录与本地目录同一条登记链路。
//!
//! - `git_clone_start`：校验地址/保存位置/目录名 + 确认 git 可用即返回；`git clone
//!   --progress` 在独立 OS 线程跑，进度/日志/完成/失败经 `git://clone-*` 事件上行
//!   （与 downloads.rs 同款形态）。
//! - 认证复用用户本机 Git 环境（credential helper / SSH 配置），壳不另存一套；
//!   `GIT_TERMINAL_PROMPT=0` 禁终端询问——GUI 进程没有 tty，不设会让 git 等输入到天荒地老。
//! - 协议白名单双保险：地址形态校验 + `GIT_ALLOW_PROTOCOL`（`ext::` 这类可执行任意命令的
//!   传输层在任何情况下都到不了 git）。
//! - 地址里若带了凭据（`https://user:token@host/…`），stderr 回传前把 userinfo 打码。
//! - 取消/失败只清理本次克隆写入的内容：目标目录本不存在就整个删掉，本就是用户的空目录
//!   就只清里面新增的东西。

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter};

const EVENT_PROGRESS: &str = "git://clone-progress";
const EVENT_LOG: &str = "git://clone-log";
const EVENT_DONE: &str = "git://clone-done";
const EVENT_FAILED: &str = "git://clone-failed";
/// 进度事件最小间隔（git 按对象刷 `\r` 行，大仓库每秒几十次；阶段切换不受限）
const PROGRESS_INTERVAL: Duration = Duration::from_millis(150);
/// 失败时随错误带回的 stderr 尾部行数
const LOG_TAIL: usize = 40;
/// 允许的传输协议（与 validate_url 的形态校验同口径）
const ALLOWED_PROTOCOLS: &str = "http:https:ssh:git:file";

/* ── 错误与进度（随命令回执 / 事件序列化）── */

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct CloneError {
    /// url / dir_name / parent_dir / git_missing / not_found / auth / network /
    /// hostkey / dir_exists / already_repo / cancelled / unknown
    pub code: String,
    pub message: String,
    /// 与目录相关的错误带目标路径（已是不空目录 → 前端据此提供「直接打开已有项目」）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// 失败时 git stderr 尾部（凭据已打码）
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub log: Vec<String>,
}

fn err(code: &str, message: impl Into<String>) -> CloneError {
    CloneError {
        code: code.to_string(),
        message: message.into(),
        path: None,
        log: Vec::new(),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Progress {
    /// prepare（远程枚举/压缩）/ receive（接收对象）/ resolve（解析增量）/ checkout（检出）
    pub phase: &'static str,
    pub percent: u32,
    pub received: Option<u64>,
    pub total: Option<u64>,
    /// 已接收体积（git 原文，如 "36.80 MiB"）
    pub bytes: Option<String>,
    /// 速率（git 原文，如 "8.20 MiB/s"）
    pub speed: Option<String>,
}

/* ── 纯函数（可单测）── */

/// 仓库地址形态校验：带 scheme 的只认白名单协议；无 scheme 只认 scp 形式 `[user@]host:path`
/// （无用户名时主机名 ≥2 字符——单字母加冒号是 Windows 盘符）。`ext::` 等带 `::` 的一律拒
fn validate_url(raw: &str) -> Result<(), CloneError> {
    if raw.is_empty() {
        return Err(err("url", "请填写仓库地址"));
    }
    if raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(err("url", "仓库地址不能包含空白或控制字符"));
    }
    if let Some((scheme, _)) = raw.split_once("://") {
        return match scheme.to_ascii_lowercase().as_str() {
            "http" | "https" | "ssh" | "git" | "file" => Ok(()),
            _ => Err(err("url", "不支持的协议：请使用 http / https / ssh 地址")),
        };
    }
    if raw.contains("::") {
        return Err(err(
            "url",
            "不支持的仓库地址（请使用 https://… 或 git@host:path 形式）",
        ));
    }
    match raw.split_once(':') {
        Some((host, path)) if !path.is_empty() => {
            let hostname = host.rsplit('@').next().unwrap_or("");
            let hostname_ok = hostname
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
            if hostname_ok && (host.contains('@') || hostname.len() >= 2) {
                Ok(())
            } else {
                Err(err(
                    "url",
                    "仓库地址须是 URL（https://…）或 user@host:path 形式",
                ))
            }
        }
        _ => Err(err(
            "url",
            "仓库地址须是 URL（https://…）或 user@host:path 形式",
        )),
    }
}

/// 目录名校验：不允许路径分隔符 / Windows 非法字符 / 保留名 / 尾部点或空格——
/// 前端自动解析的名字用户可改，这里兜底保证 `parent.join(name)` 不越界、三平台都落得了盘
fn validate_dir_name(name: &str) -> Result<(), CloneError> {
    if name.is_empty() {
        return Err(err("dir_name", "请填写项目目录名"));
    }
    if name.len() > 120 {
        return Err(err("dir_name", "项目目录名过长（不超过 120 字节）"));
    }
    if name == "." || name == ".." || name.contains('/') || name.contains('\\') {
        return Err(err("dir_name", "目录名不能包含路径分隔符"));
    }
    if name
        .chars()
        .any(|c| c.is_control() || "<>:\"|?*".contains(c))
    {
        return Err(err("dir_name", "目录名不能包含 <>:\"|?* 或控制字符"));
    }
    if name.ends_with(' ') || name.ends_with('.') {
        return Err(err("dir_name", "目录名不能以空格或点结尾"));
    }
    const RESERVED: &[&str] = &[
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    if RESERVED.contains(&stem.as_str()) {
        return Err(err(
            "dir_name",
            "「{name}」是 Windows 保留名，请换一个目录名".replace("{name}", name),
        ));
    }
    Ok(())
}

/// stderr 行里的 URL userinfo 打码：`https://user:token@host/…` → `https://***@host/…`
/// （git 的 fatal 行会原样回显远程地址）
fn mask_credentials(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(pos) = rest.find("://") {
        let (head, tail) = rest.split_at(pos + 3);
        out.push_str(head);
        // userinfo 到下一个 '/' 或行尾为止；其中有 '@' 才是凭据
        let end = tail.find('/').unwrap_or(tail.len());
        let (authority, after) = tail.split_at(end);
        match authority.rfind('@') {
            Some(at) => {
                out.push_str("***");
                out.push_str(&authority[at..]);
            }
            None => out.push_str(authority),
        }
        rest = after;
        if rest.is_empty() {
            return out;
        }
    }
    out.push_str(rest);
    out
}

/// git 进度行解析（`--progress` 的 stderr）：
/// - `Receiving objects:  68% (12436/18288), 36.80 MiB | 8.20 MiB/s`
/// - `Resolving deltas:   0% (0/12000)` / `Checking out files:  100% (320/320), done.`
/// - `remote: Enumerating objects: 18288, done.` / `Counting objects: 100% (18288/18288), done.`
///
/// 认不出的行回 None（当普通日志行）
fn parse_progress(line: &str) -> Option<Progress> {
    let line = line.strip_prefix("remote: ").unwrap_or(line).trim();
    let (stage, rest) = line.split_once(": ")?;
    let phase = match stage.trim() {
        "Receiving objects" => "receive",
        "Resolving deltas" => "resolve",
        "Checking out files" => "checkout",
        "Counting objects" | "Compressing objects" | "Enumerating objects" => "prepare",
        _ => return None,
    };
    let mut rest = rest.trim();
    let mut percent = None;
    if let Some((p, tail)) = rest.split_once('%') {
        percent = p.trim().parse::<u32>().ok();
        rest = tail.trim();
    }
    let (mut received, mut total) = (None, None);
    if let Some(after) = rest.strip_prefix('(') {
        if let Some((counts, tail)) = after.split_once(')') {
            let mut it = counts.split('/');
            received = it.next().and_then(|s| s.trim().parse().ok());
            total = it.next().and_then(|s| s.trim().parse().ok());
            rest = tail.trim();
        }
    }
    let rest = rest.trim_start_matches(',').trim();
    let (mut bytes, mut speed) = (None, None);
    if rest != "done." && !rest.is_empty() {
        let mut it = rest.splitn(2, " | ");
        let b = it.next().unwrap_or("").trim();
        if !b.is_empty() && b != "done." {
            bytes = Some(b.to_string());
        }
        if let Some(s) = it.next() {
            let s = s.trim().trim_end_matches(", done.").trim();
            if !s.is_empty() {
                speed = Some(s.to_string());
            }
        }
    }
    // 无百分比的阶段行都是「…, done.」收尾行
    let percent = percent.unwrap_or(100).min(100);
    Some(Progress {
        phase,
        percent,
        received,
        total,
        bytes,
        speed,
    })
}

/// 失败原因归类：按 stderr 尾部关键字给用户可行动的提示；认不出的保留原文让用户自己看
fn classify_failure(log: &[String]) -> CloneError {
    let start = log.len().saturating_sub(LOG_TAIL);
    let tail: Vec<String> = log[start..].to_vec();
    let lower = tail.join("\n").to_lowercase();
    let (code, message) = if lower.contains("repository not found")
        || lower.contains("could not be found")
        || lower.contains("does not appear to be a git repository")
        || lower.contains("does not exist")
        || (lower.contains("not found") && lower.contains("repository"))
    {
        (
            "not_found",
            "仓库不存在，或你没有访问权限（私有仓库请先在本机配置 Git 凭据）",
        )
    } else if lower.contains("authentication failed")
        || lower.contains("could not read username")
        || lower.contains("invalid username or password")
        || lower.contains("permission denied")
        || lower.contains("access denied")
        || lower.contains("http 401")
        || lower.contains("http 403")
        || lower.contains("401 unauthorized")
        || lower.contains("403 forbidden")
    {
        (
            "auth",
            "认证失败：请确认本机 Git 凭据 / SSH 密钥有权访问该仓库（可先在终端 git clone 一次验证）",
        )
    } else if lower.contains("host key verification failed") {
        (
            "hostkey",
            "SSH 主机指纹未信任：请先在终端 ssh git@<主机> 一次并确认指纹",
        )
    } else if lower.contains("could not resolve host")
        || lower.contains("connection refused")
        || lower.contains("timed out")
        || lower.contains("failed to connect")
        || lower.contains("unable to access")
        || lower.contains("connection was reset")
        || lower.contains("network is unreachable")
        || lower.contains("could not connect")
    {
        ("network", "连不上远程仓库：请检查地址、网络或代理设置")
    } else if lower.contains("already exists and is not an empty directory") {
        ("dir_exists", "目标目录已存在且非空，请换个目录名或保存位置")
    } else if lower.contains("xcode-select") || lower.contains("developer tools") {
        (
            "git_missing",
            "本机 Git 不可用：请在终端执行 xcode-select --install 安装命令行工具后重试",
        )
    } else {
        (
            "unknown",
            "克隆失败，请查看详细错误；可先在终端用同一地址 git clone 验证",
        )
    };
    CloneError {
        code: code.to_string(),
        message: message.to_string(),
        path: None,
        log: tail,
    }
}

/// `~/x` 展开（HOME / Windows USERPROFILE），其余原样
fn expand_home(raw: &str) -> PathBuf {
    if raw == "~" || raw.starts_with("~/") || raw.starts_with("~\\") {
        if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
            if !home.is_empty() {
                let rest = raw
                    .strip_prefix('~')
                    .unwrap_or("")
                    .trim_start_matches(['/', '\\']);
                return PathBuf::from(home).join(rest);
            }
        }
    }
    PathBuf::from(raw)
}

#[derive(Debug)]
enum TargetState {
    /// 本不存在，git 自己建
    Fresh,
    /// 已存在的空目录，git 允许克隆进去
    EmptyExisting,
}

/// 目标目录判定：不许覆盖任何已有内容；已是 Git 仓库的直接告诉用户去打开本地目录
fn check_target(parent: &Path, dir_name: &str) -> Result<(PathBuf, TargetState), CloneError> {
    let target = parent.join(dir_name);
    let display = target.display().to_string();
    match std::fs::metadata(&target) {
        Ok(meta) if meta.is_dir() => {
            let entries = std::fs::read_dir(&target)
                .map_err(|_| err("dir_exists", format!("无法读取目标目录：{display}")))?;
            if entries.flatten().next().is_some() {
                if target.join(".git").exists() {
                    return Err(CloneError {
                        code: "already_repo".into(),
                        message: format!("「{dir_name}」已经是一个 Git 仓库，可直接作为项目打开"),
                        path: Some(display),
                        log: Vec::new(),
                    });
                }
                return Err(err(
                    "dir_exists",
                    format!("目标目录已存在且非空：{display}，请换个目录名或保存位置"),
                ));
            }
            Ok((target, TargetState::EmptyExisting))
        }
        Ok(_) => Err(err(
            "dir_exists",
            format!("目标位置已有同名文件：{display}"),
        )),
        Err(_) => Ok((target, TargetState::Fresh)),
    }
}

/// 清理本次克隆写入的内容（取消/失败）：目录是本次新建就整个删；本就是用户的空目录只清内容
fn cleanup_target(target: &Path, state: &TargetState) {
    match state {
        TargetState::Fresh => {
            let _ = std::fs::remove_dir_all(target);
        }
        TargetState::EmptyExisting => {
            if let Ok(entries) = std::fs::read_dir(target) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if p.is_dir() {
                        let _ = std::fs::remove_dir_all(&p);
                    } else {
                        let _ = std::fs::remove_file(&p);
                    }
                }
            }
        }
    }
}

/* ── 进行中的克隆登记（取消用）── */

type ChildSlot = Arc<Mutex<Option<Child>>>;

/// id → 子进程句柄；线程结束即摘除。None = 已被取消路径 kill 并回收
fn running() -> &'static Mutex<HashMap<String, ChildSlot>> {
    static RUNNING: OnceLock<Mutex<HashMap<String, ChildSlot>>> = OnceLock::new();
    RUNNING.get_or_init(|| Mutex::new(HashMap::new()))
}

enum Outcome {
    Success,
    Failed,
    Cancelled,
}

fn handle_line<F: Fn(&str, Value)>(
    emit: F,
    id: &str,
    line: &str,
    log: &mut Vec<String>,
    last_emit: &mut Instant,
    last_phase: &mut Option<&'static str>,
) {
    let line = mask_credentials(line.trim());
    if line.is_empty() {
        return;
    }
    match parse_progress(&line) {
        Some(p) => {
            let phase_changed = *last_phase != Some(p.phase);
            if phase_changed || p.percent == 100 || last_emit.elapsed() >= PROGRESS_INTERVAL {
                emit(EVENT_PROGRESS, json!({ "id": id, "progress": p }));
                *last_emit = Instant::now();
                *last_phase = Some(p.phase);
            }
            // 进度行只在收尾（done.）时进日志，日志面板保持可读
            if line.ends_with("done.") {
                push_log(emit, id, line, log);
            }
        }
        None => push_log(emit, id, line, log),
    }
}

fn push_log<F: Fn(&str, Value)>(emit: F, id: &str, line: String, log: &mut Vec<String>) {
    if log.len() >= 300 {
        log.remove(0);
    }
    log.push(line.clone());
    emit(EVENT_LOG, json!({ "id": id, "line": line }));
}

/// 克隆线程主体：读 stderr（`\r`/`\n` 都是行界——git 进度靠 `\r` 原地刷新）→ 解析 →
/// 等退出 → 收尾事件。取消路径已把子进程 kill+回收并把槽位置 None，这里据此判「已取消」。
/// emit 是事件出口（命令里传 AppHandle::emit；单测直接收进 Vec）
fn run_clone<F>(
    emit: F,
    id: String,
    slot: ChildSlot,
    mut stderr: Box<dyn Read + Send>,
    target: PathBuf,
    state: TargetState,
) where
    F: Fn(&str, Value) + Send,
{
    let emit = &emit;
    let mut log: Vec<String> = Vec::new();
    let mut pending: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 8192];
    let mut last_emit = Instant::now();
    let mut last_phase: Option<&'static str> = None;
    loop {
        let n = match stderr.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => break,
        };
        pending.extend_from_slice(&chunk[..n]);
        while let Some(pos) = pending.iter().position(|&b| b == b'\r' || b == b'\n') {
            let line: Vec<u8> = pending.drain(..pos).collect();
            pending.drain(..1);
            let line = String::from_utf8_lossy(&line).into_owned();
            handle_line(emit, &id, &line, &mut log, &mut last_emit, &mut last_phase);
        }
    }
    if !pending.is_empty() {
        let line = String::from_utf8_lossy(&pending).into_owned();
        handle_line(emit, &id, &line, &mut log, &mut last_emit, &mut last_phase);
    }
    let outcome = {
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        match guard.as_mut() {
            None => Outcome::Cancelled,
            Some(child) => match child.wait() {
                Ok(status) if status.success() => Outcome::Success,
                _ => Outcome::Failed,
            },
        }
    };
    running()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&id);
    let path = target.display().to_string();
    match outcome {
        Outcome::Success if target.join(".git").exists() => {
            crate::hlog!("[git-clone] 完成 {path}");
            emit(EVENT_DONE, json!({ "id": id, "path": path }));
        }
        Outcome::Cancelled => {
            cleanup_target(&target, &state);
            crate::hlog!("[git-clone] 已取消 {path}");
            emit(
                EVENT_FAILED,
                json!({ "id": id, "error": CloneError { code: "cancelled".into(), message: "已取消克隆".into(), path: None, log: Vec::new() } }),
            );
        }
        Outcome::Success => {
            cleanup_target(&target, &state);
            let error = CloneError {
                code: "unknown".into(),
                message: "克隆未能生成仓库目录".into(),
                path: None,
                log: Vec::new(),
            };
            emit(EVENT_FAILED, json!({ "id": id, "error": error }));
        }
        Outcome::Failed => {
            cleanup_target(&target, &state);
            let error = classify_failure(&log);
            crate::hlog!("[git-clone] 失败 {path}: {} {}", error.code, error.message);
            emit(EVENT_FAILED, json!({ "id": id, "error": error }));
        }
    }
}

/* ── 命令 ── */

/// git 可用性探测（`git --version`）：缺失/是 Xcode CLT 的占位 shim 都在此拦下
fn check_git() -> Result<(), CloneError> {
    match Command::new("git").arg("--version").output() {
        Err(e) => Err(err(
            "git_missing",
            format!("未检测到 Git（{e}）：请先安装 Git 后重试（https://git-scm.com/downloads）"),
        )),
        Ok(out) if out.status.success() => Ok(()),
        Ok(out) => {
            let hint = String::from_utf8_lossy(&out.stderr).trim().to_string();
            if hint.contains("xcode-select")
                || hint.contains("dev tools")
                || hint.contains("Developer")
            {
                Err(err(
                    "git_missing",
                    "本机 Git 不可用：请在终端执行 xcode-select --install 安装命令行工具后重试",
                ))
            } else {
                Err(err(
                    "git_missing",
                    format!(
                        "Git 不可用：{}",
                        if hint.is_empty() {
                            "请重新安装 Git".to_string()
                        } else {
                            hint
                        }
                    ),
                ))
            }
        }
    }
}

/// 开始克隆：id 由前端生成（事件按 id 路由）；校验 + git 探测 + 起进程即返回 `{path}`。
/// 后续：`git://clone-progress` {id, progress} / `git://clone-log` {id, line} /
/// `git://clone-done` {id, path} / `git://clone-failed` {id, error}
#[tauri::command(async)]
pub fn git_clone_start(
    app: AppHandle,
    id: String,
    url: String,
    parent_dir: String,
    dir_name: String,
) -> Result<Value, CloneError> {
    if id.trim().is_empty() {
        return Err(err("id", "缺少任务 id"));
    }
    let url = url.trim();
    validate_url(url)?;
    let parent = expand_home(parent_dir.trim());
    if !parent.is_absolute() {
        return Err(err("parent_dir", "保存位置须是绝对路径"));
    }
    match std::fs::metadata(&parent) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => {
            return Err(err(
                "parent_dir",
                format!("保存位置不是目录：{}", parent.display()),
            ))
        }
        Err(_) => {
            return Err(err(
                "parent_dir",
                format!("保存位置不存在或不可访问：{}", parent.display()),
            ))
        }
    }
    let dir_name = dir_name.trim();
    validate_dir_name(dir_name)?;
    let (target, state) = check_target(&parent, dir_name)?;
    check_git()?;

    let (slot, stderr) = spawn_clone(url, &target)?;
    running()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id.clone(), slot.clone());
    let path = target.display().to_string();
    crate::hlog!("[git-clone] 开始 {path} ← {}", mask_credentials(url));
    let id_thread = id.clone();
    std::thread::Builder::new()
        .name("bbc-git-clone".into())
        .spawn(move || {
            run_clone(
                move |event, payload| {
                    let _ = app.emit(event, payload);
                },
                id_thread,
                slot,
                stderr,
                target,
                state,
            )
        })
        .map_err(|e| {
            running()
                .lock()
                .unwrap_or_else(|x| x.into_inner())
                .remove(&id);
            err("spawn", format!("克隆线程启动失败：{e}"))
        })?;
    Ok(json!({ "id": id, "path": path }))
}

/// 起 `git clone --progress -- <url> <target>`：参数数组传递不拼 shell，`--` 后只认位置参数
/// （地址以 `-` 开头也不会被当选项）；stdin 关、stdout 丢（clone 只写 stderr）、stderr 管道
fn spawn_clone(url: &str, target: &Path) -> Result<(ChildSlot, Box<dyn Read + Send>), CloneError> {
    let mut child = Command::new("git")
        .arg("clone")
        .arg("--progress")
        .arg("--")
        .arg(url)
        .arg(target)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ALLOW_PROTOCOL", ALLOWED_PROTOCOLS)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| err("spawn", format!("无法启动 git：{e}")))?;
    let stderr: Box<dyn Read + Send> = match child.stderr.take() {
        Some(s) => Box::new(s),
        None => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(err("spawn", "无法读取 git 输出"));
        }
    };
    Ok((Arc::new(Mutex::new(Some(child))), stderr))
}

/// 取消克隆：kill 子进程并回收（线程读到 EOF 后按「已取消」收尾并清理目录）
#[tauri::command(async)]
pub fn git_clone_cancel(id: String) -> Result<(), CloneError> {
    let slot = running()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&id)
        .cloned()
        .ok_or_else(|| err("not_running", "该克隆已结束"))?;
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(child) = guard.as_mut() {
        let _ = child.kill();
        let _ = child.wait();
        *guard = None;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_accepts_common_forms_and_rejects_transport_tricks() {
        for ok in [
            "https://gitlab.example.com/team/demo.git",
            "http://172.16.105.101:3010/claudecode/eb-tracker.git",
            "ssh://git@github.com/team/demo.git",
            "git@example.com:team/demo.git",
            "gitlab.example.com:team/demo.git",
            "file:///srv/git/demo.git",
        ] {
            assert!(validate_url(ok).is_ok(), "should accept {ok}");
        }
        for (bad, code) in [
            ("", "url"),
            ("ext::sh -c id", "url"),
            ("https://user name@host/repo.git", "url"),
            ("ftp://host/repo.git", "url"),
            ("C:\\repo", "url"),
            ("just-a-path", "url"),
        ] {
            assert_eq!(
                validate_url(bad).unwrap_err().code,
                code,
                "should reject {bad}"
            );
        }
    }

    #[test]
    fn dir_name_blocks_traversal_and_windows_unfriendly_names() {
        for ok in ["demo", "baobao-chat", "my.project", "项目 1"] {
            assert!(validate_dir_name(ok).is_ok(), "should accept {ok}");
        }
        for bad in [
            "",
            ".",
            "..",
            "a/b",
            "a\\b",
            "con",
            "NUL.txt",
            "trailing.",
            "trailing ",
            "a:b",
            "x\u{1}y",
        ] {
            assert!(validate_dir_name(bad).is_err(), "should reject {bad:?}");
        }
    }

    #[test]
    fn masks_userinfo_in_stderr_lines() {
        assert_eq!(
            mask_credentials("fatal: unable to access 'https://user:tok@host/x.git/': 401"),
            "fatal: unable to access 'https://***@host/x.git/': 401"
        );
        assert_eq!(
            mask_credentials("https://tok@host:8443/x.git"),
            "https://***@host:8443/x.git"
        );
        assert_eq!(mask_credentials("git@host:x.git"), "git@host:x.git");
        assert_eq!(mask_credentials("no scheme here"), "no scheme here");
    }

    #[test]
    fn parses_git_progress_lines() {
        let p = parse_progress("Receiving objects:  68% (12436/18288), 36.80 MiB | 8.20 MiB/s")
            .unwrap();
        assert_eq!(
            p,
            Progress {
                phase: "receive",
                percent: 68,
                received: Some(12436),
                total: Some(18288),
                bytes: Some("36.80 MiB".into()),
                speed: Some("8.20 MiB/s".into()),
            }
        );
        let p = parse_progress("Resolving deltas:   0% (0/12000)").unwrap();
        assert_eq!(
            (p.phase, p.percent, p.received, p.total),
            ("resolve", 0, Some(0), Some(12000))
        );
        let p = parse_progress("remote: Enumerating objects: 18288, done.").unwrap();
        assert_eq!((p.phase, p.percent, p.received), ("prepare", 100, None));
        let p = parse_progress("Checking out files:  100% (320/320), done.").unwrap();
        assert_eq!((p.phase, p.percent, p.bytes), ("checkout", 100, None));
        let p =
            parse_progress("Receiving objects: 100% (18288/18288), 48.00 MiB | 9.10 MiB/s, done.")
                .unwrap();
        assert_eq!((p.percent, p.speed.as_deref()), (100, Some("9.10 MiB/s")));
        assert!(parse_progress("Cloning into 'demo'...").is_none());
        assert!(parse_progress("fatal: repository not found").is_none());
    }

    #[test]
    fn classifies_common_failures() {
        let c = |lines: &[&str]| {
            classify_failure(&lines.iter().map(|s| s.to_string()).collect::<Vec<_>>())
        };
        assert_eq!(
            c(&["fatal: repository 'https://x/y.git/' not found"]).code,
            "not_found"
        );
        assert_eq!(
            c(&[
                "remote: HTTP Basic: Access denied",
                "fatal: Authentication failed"
            ])
            .code,
            "auth"
        );
        assert_eq!(
            c(&["ssh: connect to host x port 22: Connection refused"]).code,
            "network"
        );
        assert_eq!(
            c(&[
                "Host key verification failed.",
                "fatal: Could not read from remote repository."
            ])
            .code,
            "hostkey"
        );
        assert_eq!(
            c(&["xcode-select: note: no developer tools were found"]).code,
            "git_missing"
        );
        assert_eq!(c(&["fatal: something odd"]).code, "unknown");
    }

    #[test]
    fn check_target_refuses_non_empty_and_existing_repo() {
        let root = std::env::temp_dir().join(format!("bbc-git-clone-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("repo/.git")).unwrap();
        std::fs::create_dir_all(root.join("busy")).unwrap();
        std::fs::write(root.join("busy/a.txt"), "x").unwrap();
        std::fs::create_dir_all(root.join("empty")).unwrap();
        std::fs::write(root.join("file"), "x").unwrap();

        let (path, fresh) = check_target(&root, "new").unwrap();
        assert!(path.ends_with("new"));
        assert!(matches!(fresh, TargetState::Fresh) && !path.exists());
        let (_, empty) = check_target(&root, "empty").unwrap();
        assert!(matches!(empty, TargetState::EmptyExisting));
        assert_eq!(
            check_target(&root, "repo").unwrap_err().code,
            "already_repo"
        );
        assert_eq!(check_target(&root, "busy").unwrap_err().code, "dir_exists");
        assert_eq!(check_target(&root, "file").unwrap_err().code, "dir_exists");

        // 清理只动本次写入：新建目录整个删、既有空目录只清内容
        std::fs::create_dir_all(root.join("new/.git")).unwrap();
        cleanup_target(&root.join("new"), &TargetState::Fresh);
        assert!(!root.join("new").exists());
        std::fs::create_dir_all(root.join("empty/.git")).unwrap();
        cleanup_target(&root.join("empty"), &TargetState::EmptyExisting);
        assert!(
            root.join("empty").is_dir()
                && std::fs::read_dir(root.join("empty"))
                    .unwrap()
                    .next()
                    .is_none()
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// 本地源仓库（普通仓库两次提交、几十个文件——让 git 真的输出 Receiving/Resolving 进度）
    fn make_source_repo(dir: &Path) -> PathBuf {
        let src = dir.join("src");
        std::fs::create_dir_all(&src).unwrap();
        let git = |args: &[&str], cwd: &Path| {
            let status = Command::new("git")
                .args(args)
                .current_dir(cwd)
                .status()
                .expect("spawn git");
            assert!(status.success(), "git {args:?} failed");
        };
        git(&["init", "-q", "-b", "main"], &src);
        for i in 0..40 {
            let sub = src.join(format!("d{}", i % 4));
            std::fs::create_dir_all(&sub).unwrap();
            std::fs::write(
                sub.join(format!("f{i}.txt")),
                format!("content {i} {}\n", "x".repeat(i * 50)),
            )
            .unwrap();
        }
        git(&["add", "-A"], &src);
        git(
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@x",
                "commit",
                "-q",
                "-m",
                "init",
            ],
            &src,
        );
        std::fs::write(src.join("README.md"), "second\n").unwrap();
        git(&["add", "-A"], &src);
        git(
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@x",
                "commit",
                "-q",
                "-m",
                "second",
            ],
            &src,
        );
        src
    }

    /// 收事件到 Vec（单测用的事件出口）
    #[derive(Clone, Default)]
    struct Collector(Arc<Mutex<Vec<(String, Value)>>>);

    impl Collector {
        fn take(&self) -> Vec<(String, Value)> {
            std::mem::take(&mut *self.0.lock().unwrap())
        }
    }

    /// 端到端：本地裸仓库 → 真 git clone → done 事件 + 目标是完整工作目录 + 有进度事件
    #[test]
    fn clones_local_repo_end_to_end() {
        if Command::new("git").arg("--version").output().is_err() {
            return; // 本机无 git：纯函数用例已覆盖，跳过
        }
        let root = std::env::temp_dir().join(format!("bbc-git-clone-e2e-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let src = make_source_repo(&root);
        let parent = root.join("dest");
        std::fs::create_dir_all(&parent).unwrap();
        let url = format!("file://{}", src.display());
        validate_url(&url).unwrap();
        let (target, state) = check_target(&parent, "demo").unwrap();
        let (slot, stderr) = spawn_clone(&url, &target).unwrap();
        let collector = Collector::default();
        let sink = collector.clone();
        run_clone(
            move |ev, v| sink.0.lock().unwrap().push((ev.to_string(), v)),
            "t1".into(),
            slot,
            stderr,
            target.clone(),
            state,
        );

        let events = collector.take();
        assert!(target.join(".git").exists(), "目标应是完整仓库");
        assert!(std::fs::read_to_string(target.join("README.md"))
            .unwrap()
            .contains("second"));
        let done = events
            .iter()
            .find(|(e, _)| e == EVENT_DONE)
            .expect("应有 done 事件")
            .1
            .clone();
        assert_eq!(done["id"], "t1");
        assert_eq!(done["path"], target.display().to_string().as_str());
        assert!(
            events.iter().any(|(e, _)| e == EVENT_PROGRESS),
            "应有进度事件：{:?}",
            events
        );
        assert!(events
            .iter()
            .any(|(e, v)| e == EVENT_LOG
                && v["line"].as_str().unwrap_or("").contains("Cloning into")));
        assert!(running().lock().unwrap().is_empty(), "登记表应已清空");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 失败路径：仓库不存在 → failed 事件带归类错误 + stderr 尾部；本次新建的目标目录被清掉
    #[test]
    fn failed_clone_reports_error_and_cleans_target() {
        if Command::new("git").arg("--version").output().is_err() {
            return;
        }
        let root = std::env::temp_dir().join(format!("bbc-git-clone-fail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let url = format!("file://{}/nope.git", root.display());
        let (target, state) = check_target(&root, "demo").unwrap();
        let (slot, stderr) = spawn_clone(&url, &target).unwrap();
        let collector = Collector::default();
        let sink = collector.clone();
        run_clone(
            move |ev, v| sink.0.lock().unwrap().push((ev.to_string(), v)),
            "t2".into(),
            slot,
            stderr,
            target.clone(),
            state,
        );

        let events = collector.take();
        assert!(!events.iter().any(|(e, _)| e == EVENT_DONE), "不应有 done");
        let failed = events
            .iter()
            .find(|(e, _)| e == EVENT_FAILED)
            .expect("应有 failed 事件")
            .1
            .clone();
        let error = &failed["error"];
        assert_eq!(error["code"], "not_found", "实际：{error}");
        assert!(
            !error["log"].as_array().unwrap().is_empty(),
            "应带 stderr 尾部"
        );
        assert!(
            !target.exists(),
            "失败后目标目录应清理：{}",
            target.display()
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
