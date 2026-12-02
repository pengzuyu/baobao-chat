//! 进程执行器（原 L3/L5 沙箱执行器；**D32-2026-11-17 收缩：Seatbelt OS 层退场**，
//! 保留进程生命周期管理。词法层 path.rs/network.rs 不受影响，仍由 builtin 工具内部执行）。
//!
//! 执行语义：
//! - 直接 spawn 目标程序（无 OS 包装）；进程组隔离（pre_exec setpgid(0,0)），
//!   `BBC_SANDBOX=1` 环境标记保留（历史遗留名：曾供委派 procmgr 孤儿扫描，
//!   现为 DetachedCommand 后台命令与外部扫描的兼容口径，不改名）
//! - **生命周期（L5）**：新进程组 → 墙钟超时（默认 300s，可配 1–600s）
//!   → SIGINT → 3s 宽限 → SIGKILL 杀**整组**（kill(-pgid)）；主进程退出后防御性补杀
//!   组内残留（nohup 后台进程场景，B12 行 8）。**stdin 恒 NUL**（agent 命令无人交互；
//!   继承管道会让提示型子进程永挂——2026-12-01 Windows 真机 python -c pass 实证）。
//!   输出经临时文件捕获（不受残留进程持管道影响而挂起），累计 1 MB 截断
//!   （头尾各 50% + `[truncated, total=N bytes]` 标注）；解码 UTF-8 优先、
//!   windows 非 UTF-8 按 OEM 代码页兜底（cmd 内建/Python<3.15 locale 输出为 GBK）。
//! - violation 记录（词法越界/资源超限/超时）经 [`ViolationSink`] 出口，语义不变。
//!
//! darwin/arm64 实测注（2026-11，macOS 26.5）：RLIMIT_AS 设置 EINVAL、RLIMIT_CPU 不被
//! 强制 → 内存上限由 **RSS 看门狗**执行（ps 轮询进程组 RSS，超限杀组记 8022），
//! CPU 由墙钟超时兜底——对应 D13-B10 macOS 列"尽力而为 + 监控杀超限"。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::errors::{CODE_RESOURCE_LIMIT, CODE_TIMEOUT};
use crate::sandbox::procgrp::{exit_and_signal, ProcGroup, SIGINT, SIGKILL};
use crate::sandbox::resource::ResourceLimits;

/// 输出捕获上限：1 MB（09 §4.3 管线 [6]），截断保头尾各 50%
pub const OUTPUT_LIMIT: u64 = 1024 * 1024;

/// 默认超时 300s（09 §4.3 [7]）
pub const DEFAULT_TIMEOUT_SECS: u64 = 300;

/// 超时下限/上限（1–600s 可调）
pub const MIN_TIMEOUT_SECS: u64 = 1;
pub const MAX_TIMEOUT_SECS: u64 = 600;

/// SIGINT 之后的宽限时长（D13-B9 L5：SIGINT → 3s → SIGKILL）
const GRACE: Duration = Duration::from_secs(3);

/// RSS 看门狗轮询间隔（macOS 监控杀超限的执行粒度）
const WATCHDOG_INTERVAL: Duration = Duration::from_millis(200);

// ---------------------------------------------------------------------------
// Violation 记录（09 §5.1 agent_sandbox_violation）
// ---------------------------------------------------------------------------

/// 违规种类（09 §5.1 kind 列）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ViolationKind {
    /// 路径越界/符号链接逃逸
    Path,
    /// 网络出站越白名单
    Network,
    /// 资源超限/超时
    Resource,
    /// 规则库拦截
    Rule,
    /// 危险命令
    DangerCmd,
}

/// 一条沙箱违规记录（UI"被阻止的操作"与审计数据源）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Violation {
    /// 种类
    pub kind: ViolationKind,
    /// 错误码（8020–8026）
    pub code: u32,
    /// 详情（人读）
    pub detail: String,
    /// 时间戳（epoch 毫秒）
    pub ts_ms: u64,
}

impl Violation {
    /// 便捷构造（取当前时间）
    pub fn now(kind: ViolationKind, code: u32, detail: impl Into<String>) -> Self {
        Self {
            kind,
            code,
            detail: detail.into(),
            ts_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
        }
    }
}

/// violation 记录出口（内存/JSONL 两个实现；上层可注入 SQLite/审计链实现）
pub trait ViolationSink: Send + Sync {
    /// 追加一条记录（实现需保证线程安全；不允许 panic 影响主流程）
    fn append(&self, violation: Violation);
}

/// 内存实现（测试与 UI 实时展示）
#[derive(Debug, Default)]
pub struct MemoryViolationSink {
    items: Mutex<Vec<Violation>>,
}

impl MemoryViolationSink {
    /// 空 sink
    pub fn new() -> Self {
        Self::default()
    }

    /// 快照
    pub fn snapshot(&self) -> Vec<Violation> {
        self.items.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// 是否存在指定错误码的记录
    pub fn has_code(&self, code: u32) -> bool {
        self.items
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .any(|v| v.code == code)
    }

    /// 清空
    pub fn clear(&self) {
        self.items.lock().unwrap_or_else(|p| p.into_inner()).clear();
    }
}

impl ViolationSink for MemoryViolationSink {
    fn append(&self, violation: Violation) {
        self.items
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(violation);
    }
}

/// JSONL 追加实现（本地 agent/sandbox/violation 落盘形态，一行一条 JSON）
#[derive(Debug)]
pub struct JsonlViolationSink {
    path: PathBuf,
    file: Mutex<fs::File>,
}

impl JsonlViolationSink {
    /// 打开（追加模式创建）指定 JSONL 文件
    pub fn open(path: impl AsRef<Path>) -> std::io::Result<Self> {
        let file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path.as_ref())?;
        Ok(Self {
            path: path.as_ref().to_path_buf(),
            file: Mutex::new(file),
        })
    }

    /// 落盘路径
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl ViolationSink for JsonlViolationSink {
    fn append(&self, violation: Violation) {
        // 写失败不 panic（磁盘满等）：violation 是尽力记录，主流程不受影响
        if let Ok(mut f) = self.file.lock() {
            if let Ok(line) = serde_json::to_string(&violation) {
                let _ = writeln!(f, "{line}");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 执行器
// ---------------------------------------------------------------------------

/// 进程执行器（无状态；构造无副作用，run 多次。原 detect()/SandboxLevel/DegradedInfo
/// 已随 D32 Seatbelt 退场移除——launcher.rs 曾 unix-only 编不过 Windows，收缩后
/// Windows 移植只剩进程组/信号语义一摊）
#[derive(Debug, Clone, Default)]
pub struct SandboxLauncher;

impl SandboxLauncher {
    /// 构造（保留历史 API 形状：原为 detect() 探测构造）
    pub fn new() -> Self {
        Self
    }

    /// 执行命令（同步；见模块注释的生命周期与截断语义）
    pub fn run(&self, spec: &RunSpec, opts: &RunOpts) -> ExitResult {
        let started = Instant::now();
        let timeout = Duration::from_secs(clamp_timeout(opts.timeout_secs));

        // 临时目录：输出捕获文件 + 命令 TMPDIR（自管理则不清理）
        let temp_dir = match &opts.temp_dir {
            Some(p) => p.clone(),
            None => unique_temp_dir(),
        };
        if let Err(e) = fs::create_dir_all(&temp_dir) {
            return ExitResult::spawn_fail(&temp_dir, &format!("临时目录创建失败: {e}"));
        }
        let _temp_guard = TempDirGuard {
            path: temp_dir.clone(),
            keep: opts.keep_temp || opts.temp_dir.is_some(),
        };

        // 组装命令
        let stdout_file = temp_dir.join("stdout.bin");
        let stderr_file = temp_dir.join("stderr.bin");
        let mut argv: Vec<String> = Vec::new();
        argv.push(spec.program.clone());
        argv.extend(spec.args.iter().cloned());

        // 输出重定向到文件（避免残留进程持管道导致读取挂起）
        let out_f = match fs::File::create(&stdout_file) {
            Ok(f) => f,
            Err(e) => {
                return ExitResult::spawn_fail(&temp_dir, &format!("stdout 文件创建失败: {e}"))
            }
        };
        let err_f = match fs::File::create(&stderr_file) {
            Ok(f) => f,
            Err(e) => {
                return ExitResult::spawn_fail(&temp_dir, &format!("stderr 文件创建失败: {e}"))
            }
        };

        let mut cmd = Command::new(&argv[0]);
        cmd.args(&argv[1..]);
        apply_raw_arg(&mut cmd, spec);
        cmd.stdout(Stdio::from(out_f))
            .stderr(Stdio::from(err_f))
            // stdin 隔离（2026-12-01 Windows 真机事故）：不设则继承本进程 stdin——
            // 提示型子进程（REPL/凭据插件/pip 确认）读 stdin 即永挂。agent 执行的
            // 命令本无人交互，NUL/EOF 让其立即走失败/默认路径（同 delegate 链
            // spawn 后 close_stdin 教训）。曾实证 python -c pass 挂死（bpo-34780 同族）
            .stdin(Stdio::null())
            // Python 输出收 UTF-8 源：否则 Python<3.15 管道/文件输出走 locale 编码
            // （中文 Windows=GBK），解码侧产出整片乱码（解码侧兜底见 read_captured）
            .env("PYTHONUTF8", "1")
            .env("BBC_SANDBOX", "1")
            .env("TMPDIR", &temp_dir)
            .env("TMP", &temp_dir);
        if let Some(cwd) = &spec.cwd {
            cmd.current_dir(cwd);
        }
        for (k, v) in &spec.env {
            cmd.env(k, v);
        }
        opts.limits.apply(&mut cmd);

        // 独立进程组/Job（杀树单位；平台层语义，见 procgrp.rs）
        ProcGroup::configure(&mut cmd);

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                return ExitResult::spawn_fail(&temp_dir, &format!("spawn 失败: {e}"));
            }
        };
        let grp = ProcGroup::adopt(&child, opts.limits.memory_bytes);
        let pgid = grp.group_id();

        // ---- 等待/超时/看门狗循环 ----
        let deadline = started + timeout;
        let mut next_watchdog = Instant::now();
        let mut timeout_killed = false;
        let mut resource_killed = false;
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) => {}
                Err(_) => break, // waitpid 失败按已退出处理，走兜底杀组
            }
            let now = Instant::now();
            if now >= deadline {
                // 超时：SIGINT 组 → 宽限 → SIGKILL 组（8023）。无论 SIGINT 是否已杀掉，
                // 超时事实成立——timeout_killed 先置位再击杀
                timeout_killed = true;
                record(
                    opts,
                    Violation::now(
                        ViolationKind::Resource,
                        CODE_TIMEOUT,
                        format!("进程组 {pgid} 超时（{}s）被终止", timeout.as_secs()),
                    ),
                );
                grp.signal(SIGINT);
                if !wait_grace(&mut child, GRACE) {
                    grp.signal(SIGKILL);
                }
                let _ = child.wait();
                break;
            }
            // RSS 看门狗（macOS 内存上限的执行者；有上限才轮询）
            if let Some(cap) = opts.limits.memory_bytes {
                if now >= next_watchdog {
                    next_watchdog = now + WATCHDOG_INTERVAL;
                    if let Some(rss) = grp.rss_bytes(&child) {
                        if rss > cap {
                            grp.signal(SIGKILL);
                            resource_killed = true;
                            record(
                                opts,
                                Violation::now(
                                    ViolationKind::Resource,
                                    CODE_RESOURCE_LIMIT,
                                    format!("进程组 {pgid} RSS {rss} 超上限 {cap}（8022 监控杀）"),
                                ),
                            );
                            let _ = child.wait();
                            break;
                        }
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        // 主进程已退出：防御性补杀组内残留（nohup/后台 & 场景，B12 行 8）
        grp.signal(SIGKILL);
        let _ = child.wait();
        std::thread::sleep(Duration::from_millis(100)); // 给内核回收时间

        // 资源死亡推断（非超时的信号死亡：如 darwin 上 exec 后 rlimit 触发的 SIGKILL）
        let status = child.wait();
        let (exit_code, signal) = match status {
            Ok(s) => exit_and_signal(&s),
            Err(_) => (None, None),
        };
        if !timeout_killed && !resource_killed && signal.is_some() {
            resource_killed = true;
            record(
                opts,
                Violation::now(
                    ViolationKind::Resource,
                    CODE_RESOURCE_LIMIT,
                    format!("进程组 {pgid} 被信号 {signal:?} 终止（疑似资源超限 8022）"),
                ),
            );
        }

        let (stdout, stdout_trunc, stdout_total) = read_captured(&stdout_file);
        let (stderr, stderr_trunc, stderr_total) = read_captured(&stderr_file);

        ExitResult {
            exit_code,
            signal,
            ok: exit_code == Some(0),
            duration_ms: started.elapsed().as_millis(),
            stdout,
            stderr,
            truncated: stdout_trunc || stderr_trunc,
            total_output_bytes: stdout_total + stderr_total,
            timeout_killed,
            resource_killed,
            pgid,
            temp_dir: temp_dir.clone(),
            cwd: spec.cwd.clone(),
        }
    }
}

/// 超时收敛到 [1,600]s
fn clamp_timeout(secs: u64) -> u64 {
    secs.clamp(MIN_TIMEOUT_SECS, MAX_TIMEOUT_SECS)
}

/// RunSpec.raw_arg 追加（run 与 DetachedCommand::spawn 共用）。windows：经
/// CommandExt::raw_arg 原样附加到命令行末尾，不做 CRT 引号转义（cmd.exe 不按
/// CRT 规则解析——2026-12-02 Windows 真机事故，见 bbrt-tools cmd.rs shell_spec；
/// Rust 文档明示该 API 即为 `cmd.exe /c` 这类程序设计）。其余平台无此形态
/// （raw_arg 恒 None）。
#[allow(unused_variables)]
fn apply_raw_arg(cmd: &mut Command, spec: &RunSpec) {
    #[cfg(windows)]
    if let Some(raw) = &spec.raw_arg {
        use std::os::windows::process::CommandExt;
        cmd.raw_arg(raw);
    }
}

// ---------------------------------------------------------------------------
// DetachedCommand：后台执行原语（统一后台任务体系 2026-11-18）
// ---------------------------------------------------------------------------

/// 后台命令句柄：spawn 立即返回，调用方轮询 [`DetachedCommand::try_wait`]、
/// 可 [`DetachedCommand::signal_group`] 取消，收割后 [`DetachedCommand::finish`]
/// 拿同款 [`ExitResult`]（输出捕获/截断口径与同步 [`SandboxLauncher::run`] 一致）。
/// 无内建超时——后台任务对齐委派口径（长任务不设时长上限，仅调用方取消）。
pub struct DetachedCommand {
    child: Child,
    /// 进程组/Job 句柄（杀树单位；平台层）
    grp: ProcGroup,
    /// 组标识（unix=pgid==pid / windows=pid；ExitResult.pgid 契约与排查用）
    pub pgid: i32,
    started: Instant,
    temp_dir: PathBuf,
    stdout_file: PathBuf,
    stderr_file: PathBuf,
    /// 进程实际工作目录（spawn 时自 RunSpec.cwd 记下，finish 回填 ExitResult）
    cwd: Option<PathBuf>,
}

impl DetachedCommand {
    /// 后台 spawn（独立组/Job + BBC_SANDBOX=1 + 输出重定向临时文件 + limits.apply）
    pub fn spawn(spec: &RunSpec, opts: &RunOpts) -> Result<DetachedCommand, String> {
        let temp_dir = match &opts.temp_dir {
            Some(p) => p.clone(),
            None => unique_temp_dir(),
        };
        fs::create_dir_all(&temp_dir).map_err(|e| format!("临时目录创建失败: {e}"))?;

        let stdout_file = temp_dir.join("stdout.bin");
        let stderr_file = temp_dir.join("stderr.bin");
        let out_f =
            fs::File::create(&stdout_file).map_err(|e| format!("stdout 文件创建失败: {e}"))?;
        let err_f =
            fs::File::create(&stderr_file).map_err(|e| format!("stderr 文件创建失败: {e}"))?;

        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args);
        apply_raw_arg(&mut cmd, spec);
        cmd.stdout(Stdio::from(out_f))
            .stderr(Stdio::from(err_f))
            // stdin 隔离（同 run()：提示型子进程读继承管道即永挂，python -c pass 实证）
            .stdin(Stdio::null())
            // 同 run()：Python<3.15 管道输出走 locale 编码（中文 Windows=GBK），收 UTF-8 源
            .env("PYTHONUTF8", "1")
            .env("BBC_SANDBOX", "1")
            .env("TMPDIR", &temp_dir)
            .env("TMP", &temp_dir);
        if let Some(cwd) = &spec.cwd {
            cmd.current_dir(cwd);
        }
        for (k, v) in &spec.env {
            cmd.env(k, v);
        }
        opts.limits.apply(&mut cmd);
        // 独立进程组/Job（同 run()；平台层语义）
        ProcGroup::configure(&mut cmd);
        let child = cmd.spawn().map_err(|e| format!("spawn 失败: {e}"))?;
        let grp = ProcGroup::adopt(&child, opts.limits.memory_bytes);
        let pgid = grp.group_id();
        Ok(DetachedCommand {
            child,
            grp,
            pgid,
            started: Instant::now(),
            temp_dir,
            stdout_file,
            stderr_file,
            cwd: spec.cwd.clone(),
        })
    }

    /// 非收割探测（None=仍在运行）
    pub fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    /// 对整进程组/Job 发信号（取消路径：调用方先 SIGINT 后 SIGKILL）
    pub fn signal_group(&self, sig: i32) {
        self.grp.signal(sig);
    }

    /// 收割并产出结果（退出后调用；含防御性补杀与输出读回截断）
    pub fn finish(mut self) -> ExitResult {
        let status = self.child.wait();
        // 防御性补杀组内残留（nohup/& 场景，同 run() 收尾口径）
        self.grp.signal(SIGKILL);
        std::thread::sleep(Duration::from_millis(100));
        let (exit_code, signal) = match status {
            Ok(s) => exit_and_signal(&s),
            Err(_) => (None, None),
        };
        let (stdout, stdout_trunc, stdout_total) = read_captured(&self.stdout_file);
        let (stderr, stderr_trunc, stderr_total) = read_captured(&self.stderr_file);
        ExitResult {
            exit_code,
            signal,
            ok: exit_code == Some(0),
            duration_ms: self.started.elapsed().as_millis(),
            stdout,
            stderr,
            truncated: stdout_trunc || stderr_trunc,
            total_output_bytes: stdout_total + stderr_total,
            timeout_killed: false,
            resource_killed: signal.is_some() && exit_code.is_none(),
            pgid: self.pgid,
            temp_dir: self.temp_dir.clone(),
            cwd: self.cwd.clone(),
        }
    }
}

/// 组装唯一临时目录（$TMPDIR/bbc-sec-run-<pid>-<nanos>）
fn unique_temp_dir() -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "bbc-sec-run-{}-{}-{seq}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ))
}

/// 临时目录守卫：离开作用域清理（keep=true 或外部指定目录不清理）
struct TempDirGuard {
    path: PathBuf,
    keep: bool,
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if !self.keep {
            fs::remove_dir_all(&self.path).ok();
        }
    }
}

/// 宽限期内轮询主进程是否退出（true=已退出）
fn wait_grace(child: &mut std::process::Child, grace: Duration) -> bool {
    let deadline = Instant::now() + grace;
    while Instant::now() < deadline {
        if let Ok(Some(_)) = child.try_wait() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

/// 读捕获文件：≤1MB 原样；超限取头 512KB + 尾 512KB + 截断标注。
/// 返回 (内容, 是否截断, 总字节数)。
/// 解码口径见 [`decode_captured`]（2026-12-01 Windows 真机乱码事故收口）。
fn read_captured(path: &Path) -> (String, bool, u64) {
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(_) => return (String::new(), false, 0),
    };
    let total = meta.len();
    if total <= OUTPUT_LIMIT {
        let bytes = fs::read(path).unwrap_or_default();
        return (decode_captured(&bytes), false, total);
    }
    let half = (OUTPUT_LIMIT / 2) as usize;
    use std::io::{Read, Seek, SeekFrom};
    let mut f = match fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return (format!("[truncated, total={total} bytes]"), true, total),
    };
    let mut head = vec![0u8; half];
    let _ = f.read_exact(&mut head);
    let _ = f.seek(SeekFrom::End(-(half as i64)));
    let mut tail = vec![0u8; half];
    let _ = f.read_exact(&mut tail);
    let marker = format!("\n…[truncated, total={total} bytes]…\n");
    let mut out = String::with_capacity(half * 2 + marker.len());
    out.push_str(&decode_captured(&head));
    out.push_str(&marker);
    out.push_str(&decode_captured(&tail));
    (out, true, total)
}

/// 捕获字节 → 文本：严格 UTF-8 校验优先（跨平台程序化输出主流，合法即原样）；
/// 非 UTF-8 且 windows 时按 OEM 代码页兜底——cmd 内建（dir/ping/systeminfo…）
/// 输出走控制台 OEM 代码页、Python<3.15 管道/文件输出走 locale 编码，中文系统
/// 均为 CP936/GBK，直接 lossy 会产出整片 U+FFFD 乱码。GBK 字节几乎不可能
/// 碰巧是合法 UTF-8，该启发式误判面极小。非 windows（恒 UTF-8 环境）退 lossy。
fn decode_captured(bytes: &[u8]) -> String {
    if std::str::from_utf8(bytes).is_ok() {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    #[cfg(windows)]
    {
        decode_by_oem_codepage(bytes)
    }
    #[cfg(not(windows))]
    {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

/// windows：OEM 代码页 → encoding_rs 解码（带替换字符，与 lossy 观感一致）；
/// 未映射的冷门代码页退 lossy 不硬猜
#[cfg(windows)]
#[allow(unsafe_code)]
fn decode_by_oem_codepage(bytes: &[u8]) -> String {
    // SAFETY: GetOEMCP 无参系统调用，返回当前 OEM 代码页标识符
    let cp = unsafe { windows_sys::Win32::Globalization::GetOEMCP() };
    let enc = match cp {
        936 => encoding_rs::GBK,
        54936 => encoding_rs::GB18030,
        950 => encoding_rs::BIG5,
        932 => encoding_rs::SHIFT_JIS,
        949 => encoding_rs::EUC_KR,
        874 => encoding_rs::WINDOWS_874,
        _ => return String::from_utf8_lossy(bytes).into_owned(),
    };
    enc.decode(bytes).0.into_owned()
}

/// 记录 violation（有 sink 才记）
fn record(opts: &RunOpts, v: Violation) {
    if let Some(sink) = &opts.sink {
        sink.append(v);
    }
}

// ---------------------------------------------------------------------------
// 输入/输出结构
// ---------------------------------------------------------------------------

/// 待执行命令（program+args 形态；shell 命令由调用方转 /bin/zsh -c）
#[derive(Debug, Clone, Default)]
pub struct RunSpec {
    /// 程序（建议绝对路径：Seatbelt 内 PATH 解析受 profile 约束）
    pub program: String,
    /// 参数
    pub args: Vec<String>,
    /// 工作目录（必须已在可写白名单内，否则命令自身写 cwd 会失败）
    pub cwd: Option<PathBuf>,
    /// 附加环境变量（PATH/HOME/LANG 等白名单变量由调用方裁剪后传入）
    pub env: Vec<(String, String)>,
    /// 原样尾段（windows `cmd /S /C` 专用）：追加在 args 之后，不经 std 对普通参数
    /// 的 CRT 引号转义（含空格即包引号、内部 `"` 前插 `\`）——cmd.exe 不按 CRT
    /// 规则解析。不得含 \r\n（调用方负责；工具层已拒绝多行命令文本）
    pub raw_arg: Option<String>,
}

/// 执行选项
#[derive(Clone)]
pub struct RunOpts {
    /// 墙钟超时秒数（1–600，默认 300）
    pub timeout_secs: u64,
    /// 资源限制（rlimit + RSS 看门狗）
    pub limits: ResourceLimits,
    /// 外部指定临时目录（指定则不自动清理）
    pub temp_dir: Option<PathBuf>,
    /// violation 出口
    pub sink: Option<Arc<dyn ViolationSink>>,
    /// 保留临时目录（调试/测试检查中间产物）
    pub keep_temp: bool,
}

impl Default for RunOpts {
    fn default() -> Self {
        Self {
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            limits: ResourceLimits::default(),
            temp_dir: None,
            sink: None,
            keep_temp: false,
        }
    }
}

/// 执行结果（09 §4.3 [8]：exit_code/时长/是否截断回填）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExitResult {
    /// 退出码（信号死亡时为 None）
    pub exit_code: Option<i32>,
    /// 致死信号（正常退出为 None）
    pub signal: Option<i32>,
    /// 是否成功（exit_code==0）
    pub ok: bool,
    /// 执行时长（毫秒）
    pub duration_ms: u128,
    /// stdout（截断后）
    pub stdout: String,
    /// stderr（截断后）
    pub stderr: String,
    /// 是否发生截断（stdout 或 stderr 任一）
    pub truncated: bool,
    /// 原始输出总字节（截断前；审计 result_digest 用）
    pub total_output_bytes: u64,
    /// 是否因超时被杀（8023）
    pub timeout_killed: bool,
    /// 是否因资源超限被杀/推断为资源死亡（8022）
    pub resource_killed: bool,
    /// 进程组 id（残留进程排查）
    pub pgid: i32,
    /// 本次执行临时目录（keep_temp 时保留可查）
    pub temp_dir: PathBuf,
    /// 进程实际工作目录（RunSpec.cwd；None=继承本进程 cwd 或 spawn 前置失败）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
}

impl ExitResult {
    /// spawn 前置失败的快捷结果
    fn spawn_fail(temp_dir: &Path, detail: &str) -> Self {
        Self {
            exit_code: None,
            signal: None,
            ok: false,
            duration_ms: 0,
            stdout: String::new(),
            stderr: detail.to_string(),
            truncated: false,
            total_output_bytes: 0,
            timeout_killed: false,
            resource_killed: false,
            pgid: 0,
            temp_dir: temp_dir.to_path_buf(),
            cwd: None,
        }
    }

    /// 静默成功的显式回执：exit 0 且 stdout/stderr 皆空 →
    /// `[exit_code=0] (no output) cwd=…`（未指定 cwd=继承本进程，不带附注）；
    /// 其余情形 None（有输出或非零退出——回执由调用方按既有口径组装）。
    /// 空串回给模型=「静默无输出」：分不清执行了没输出、没执行、结果丢失
    /// （2026-12-02 Windows 真机：`git diff -- <文件>` 无匹配、`cd` 未生效后的
    /// 空跑，都被读成「调用返回完全空白」）。附实际 cwd——空输出最常见的误判
    /// 来源是命令跑在了非预期目录
    pub fn silent_receipt(&self) -> Option<String> {
        if self.exit_code != Some(0)
            || !self.stdout.trim().is_empty()
            || !self.stderr.trim().is_empty()
        {
            return None;
        }
        let cwd = self
            .cwd
            .as_deref()
            .map(|p| format!(" cwd={}", p.display()))
            .unwrap_or_default();
        Some(format!("[exit_code=0] (no output){cwd}"))
    }
}

// ---------------------------------------------------------------------------
// 单元测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// DetachedCommand：spawn 立即返回 → 轮询 try_wait 至退出 → finish 拿输出
    #[test]
    #[cfg(unix)]
    fn detached_command_poll_and_finish_captures_output() {
        let dir = TempDir::new("detach");
        let spec = RunSpec {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "echo bg-out; echo bg-err 1>&2".into()],
            cwd: None,
            env: vec![],
            raw_arg: None,
        };
        let opts = RunOpts {
            temp_dir: Some(dir.path().clone()),
            ..RunOpts::default()
        };
        let mut det = DetachedCommand::spawn(&spec, &opts).expect("spawn");
        // 短命令轮询至退出（上限 5s 防挂）
        let deadline = Instant::now() + Duration::from_secs(5);
        while det.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "后台命令未在 5s 内退出");
            std::thread::sleep(Duration::from_millis(20));
        }
        let r = det.finish();
        assert_eq!(r.exit_code, Some(0));
        assert!(r.stdout.contains("bg-out"));
        assert!(r.stderr.contains("bg-err"));
    }

    /// DetachedCommand：signal_group 取消长眠命令（SIGKILL 直杀）
    #[test]
    #[cfg(unix)]
    fn detached_command_cancel_kills_group() {
        let dir = TempDir::new("detach-kill");
        let spec = RunSpec {
            program: "/bin/sleep".into(),
            args: vec!["60".into()],
            cwd: None,
            env: vec![],
            raw_arg: None,
        };
        let opts = RunOpts {
            temp_dir: Some(dir.path().clone()),
            ..RunOpts::default()
        };
        let det = DetachedCommand::spawn(&spec, &opts).expect("spawn");
        std::thread::sleep(Duration::from_millis(100)); // 让 exec 稳定
        det.signal_group(SIGKILL);
        let r = det.finish();
        assert_ne!(r.exit_code, Some(0), "被杀命令不应成功退出");
        assert!(r.signal.is_some() || r.exit_code.is_none());
    }

    /// 临时目录守卫（panic 也保证清理）
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "bbc-sec-launcher-{tag}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &PathBuf {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }

    #[test]
    fn timeout_clamped_to_design_range() {
        assert_eq!(clamp_timeout(0), 1);
        assert_eq!(clamp_timeout(300), 300);
        assert_eq!(clamp_timeout(60_000), 600);
    }

    /// 样例结果（cwd 可变；其余字段取静默成功的最小形态）
    fn sample_exit(cwd: Option<&Path>) -> ExitResult {
        ExitResult {
            exit_code: Some(0),
            signal: None,
            ok: true,
            duration_ms: 1,
            stdout: String::new(),
            stderr: String::new(),
            truncated: false,
            total_output_bytes: 0,
            timeout_killed: false,
            resource_killed: false,
            pgid: 1,
            temp_dir: PathBuf::new(),
            cwd: cwd.map(Path::to_path_buf),
        }
    }

    /// 静默回执三形态：exit 0 无输出（带 cwd）/ 未指定 cwd（不臆造附注）/
    /// 有输出或非零退出（None——回执由调用方按既有口径组装）
    #[test]
    fn silent_receipt_shapes() {
        let sub = Path::new("/w/sub");
        let r = sample_exit(Some(sub));
        assert_eq!(
            r.silent_receipt().as_deref(),
            Some("[exit_code=0] (no output) cwd=/w/sub")
        );
        // 仅空白的输出也算静默
        let r = ExitResult {
            stdout: " \n".into(),
            ..sample_exit(None)
        };
        assert!(r.silent_receipt().is_some());
        // 非零退出 / 有输出 → None
        let r = ExitResult {
            exit_code: Some(1),
            ok: false,
            ..sample_exit(Some(sub))
        };
        assert!(r.silent_receipt().is_none());
        let r = ExitResult {
            stderr: "x".into(),
            ..sample_exit(Some(sub))
        };
        assert!(r.silent_receipt().is_none());
    }

    /// ExitResult.cwd 回填 + 静默回执：同步 run 与 DetachedCommand 两条真实进程
    /// 路径一致（未指定 cwd=None；spawn 前置失败=None）
    #[test]
    #[cfg(unix)]
    fn exit_result_carries_cwd_and_silent_receipt() {
        let dir = TempDir::new("cwd");
        let spec = RunSpec {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), ":".into()],
            cwd: Some(dir.path().clone()),
            ..RunSpec::default()
        };
        let expected = format!("[exit_code=0] (no output) cwd={}", dir.path().display());

        let r = SandboxLauncher::new().run(&spec, &RunOpts::default());
        assert_eq!(r.cwd.as_deref(), Some(dir.path().as_path()));
        assert_eq!(r.silent_receipt().as_deref(), Some(expected.as_str()));

        let mut det = DetachedCommand::spawn(&spec, &RunOpts::default()).expect("spawn");
        let deadline = Instant::now() + Duration::from_secs(5);
        while det.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "后台命令未在 5s 内退出");
            std::thread::sleep(Duration::from_millis(20));
        }
        let r = det.finish();
        assert_eq!(r.cwd.as_deref(), Some(dir.path().as_path()));
        assert_eq!(r.silent_receipt().as_deref(), Some(expected.as_str()));

        // 未指定 cwd（继承本进程）→ None
        let no_cwd = RunSpec {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), ":".into()],
            ..RunSpec::default()
        };
        let r = SandboxLauncher::new().run(&no_cwd, &RunOpts::default());
        assert_eq!(r.exit_code, Some(0));
        assert!(r.cwd.is_none());
        // 程序不存在（spawn 前置失败）→ None
        let missing = RunSpec {
            program: "/nonexistent/definitely-not-exist-xyz".into(),
            ..RunSpec::default()
        };
        let r = SandboxLauncher::new().run(&missing, &RunOpts::default());
        assert!(r.exit_code.is_none() && !r.stderr.is_empty());
        assert!(r.cwd.is_none());
    }

    /// ExitResult 序列化兼容：cwd=None 不产出键（既有 JSON 形态不变）；
    /// 旧形态（无 cwd 字段）可反序列化
    #[test]
    fn exit_result_serde_backward_compatible() {
        let none = serde_json::to_value(sample_exit(None)).unwrap();
        assert!(none.get("cwd").is_none(), "{none}");
        let some = serde_json::to_value(sample_exit(Some(Path::new("/w")))).unwrap();
        assert_eq!(some["cwd"], "/w");
        let legacy = serde_json::to_value(sample_exit(None)).unwrap();
        let back: ExitResult = serde_json::from_value(legacy).unwrap();
        assert!(back.cwd.is_none());
    }

    #[test]
    fn memory_and_jsonl_violation_sinks() {
        let mem = MemoryViolationSink::new();
        mem.append(Violation::now(ViolationKind::Path, 8020, "x"));
        mem.append(Violation::now(ViolationKind::DangerCmd, 8021, "y"));
        assert!(mem.has_code(8020) && mem.has_code(8021));
        assert_eq!(mem.snapshot().len(), 2);
        mem.clear();
        assert!(mem.snapshot().is_empty());

        let dir = TempDir::new("sink");
        let path = dir.path().join("violations.jsonl");
        let jsonl = JsonlViolationSink::open(&path).unwrap();
        jsonl.append(Violation {
            kind: ViolationKind::Network,
            code: 8025,
            detail: "8.8.8.8".into(),
            ts_ms: 42,
        });
        drop(jsonl);
        let content = fs::read_to_string(&path).unwrap();
        assert!(content.contains("\"code\":8025"));
        assert!(content.contains("\"kind\":\"network\""));
        assert!(content.contains("\"tsMs\":42"));
    }

    #[test]
    fn decode_captured_utf8_passthrough_all_platforms() {
        assert_eq!(decode_captured(b""), "");
        assert_eq!(decode_captured("hello 世界".as_bytes()), "hello 世界");
        // UTF-8 合法即原样（含多字节中文），不走转码
        let bytes = "部署成功 ✓".as_bytes().to_vec();
        assert_eq!(decode_captured(&bytes), "部署成功 ✓");
    }

    /// windows：GBK 字节按 OEM 代码页解码（中文系统 CP936）——
    /// 「中文」GBK 编码 = D6 D0 CE C4，UTF-8 非法，走兜底分支
    #[test]
    #[cfg(windows)]
    fn decode_captured_gbk_fallback() {
        let gbk = [0xD6u8, 0xD0, 0xCE, 0xC4];
        assert_eq!(decode_captured(&gbk), "中文");
        // ASCII 主体 + GBK 中文混排（dir 输出形态）
        let mut mixed = b"Volume in drive C ".to_vec();
        mixed.extend_from_slice(&gbk);
        assert_eq!(decode_captured(&mixed), "Volume in drive C 中文");
    }

    #[test]
    fn read_captured_truncates_head_tail_with_marker() {
        let dir = TempDir::new("cap");
        let f = dir.path().join("big.bin");
        // 头 1MB 填 'H'，中间 'M'，尾 1MB 填 'T'（总 3MB > 1MB 上限）
        let mut buf: Vec<u8> = vec![b'H'; 1024 * 1024];
        buf.extend_from_slice(&vec![b'M'; 1024 * 1024]);
        buf.extend_from_slice(&vec![b'T'; 1024 * 1024]);
        fs::write(&f, &buf).unwrap();

        let (out, truncated, total) = read_captured(&f);
        assert!(truncated);
        assert_eq!(total, 3 * 1024 * 1024);
        assert!(out.contains("[truncated, total=3145728 bytes]"));
        // 头尾各 50%：开头是 H 区、结尾是 T 区
        assert!(out.starts_with('H'));
        assert!(out.ends_with('T'));
        // 结果长度 ≈ 512KB + marker + 512KB
        assert!(out.len() > 1024 * 1024 && out.len() < 1200 * 1024);

        // 小文件原样
        let small = dir.path().join("small.bin");
        fs::write(&small, b"hello").unwrap();
        let (out2, truncated2, total2) = read_captured(&small);
        assert_eq!((out2.as_str(), truncated2, total2), ("hello", false, 5));
    }

    #[test]
    #[cfg(unix)]
    fn run_echo_direct_spawn() {
        let launcher = SandboxLauncher::new();
        let spec = RunSpec {
            program: "/bin/echo".into(),
            args: vec!["hello-sec".into()],
            ..RunSpec::default()
        };
        let opts = RunOpts {
            timeout_secs: 10,
            ..RunOpts::default()
        };
        let r = launcher.run(&spec, &opts);
        assert!(r.ok, "stdout={:?} stderr={:?}", r.stdout, r.stderr);
        assert_eq!(r.stdout.trim(), "hello-sec");
        assert!(!r.truncated);
    }
}
