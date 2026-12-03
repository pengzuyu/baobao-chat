//! 宿主（壳进程）告警落盘。
//!
//! 此前壳侧告警一律 `eprintln!`——装包版壳的 stderr 不落任何文件（macOS .app
//! 从 Finder/Dock 启动进 /dev/null；Windows GUI 子系统无控制台），bbrt.log 只接
//! RT 子进程的 stderr。装配降级原因（同名 server 跳过 / 定义非法 / 受众非法 /
//! stdio 拒装 / 推送失败）因此完全不可见，用户只看到「工具没出现」。
//!
//! 统一收口：append 到与 bbrt.log 同一文件（`{machine_dir}/bbrt.log`），行首
//! 带时间与 `[host]` 前缀（与 RT 行 `[bbrt] …` 可区分）。init 前或目录不可用
//! 回退 eprintln（dev 形态 stderr 可见）。每次调用 open 而不持句柄：调用低频，
//! 换来「日志被清后自动重建」与无句柄占用（卸载/迁移不被卡）。
//! 不得 panic（panic hook 也经此落盘）。

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::OnceLock;

static LOG_PATH: OnceLock<Option<PathBuf>> = OnceLock::new();

/// 注册日志文件（lib.rs setup：machine_dir 解析后尽早调用；重复调用无效）
pub fn init(machine_dir: PathBuf) {
    let _ = LOG_PATH.set(Some(machine_dir.join("bbrt.log")));
}

/// 落一行；未 init / 写失败回退 stderr。多行文本原样写入（panic info）
pub fn log(line: &str) {
    match LOG_PATH.get().and_then(Option::as_ref) {
        Some(path) if append_line(path, line) => {}
        _ => eprintln!("{line}"),
    }
}

/// 追加一行到日志文件（时间 + [host] 前缀）；任一步失败返回 false 由调用方回退
fn append_line(path: &std::path::Path, line: &str) -> bool {
    let ts = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S%.3f");
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .ok()
        .and_then(|mut f| {
            writeln!(f, "{ts} [host] {line}").ok()?;
            f.flush().ok()
        })
        .is_some()
}

/// 告警入口（替代壳侧 eprintln!）：`crate::hlog!("[bbc-xxx] …")`
#[macro_export]
macro_rules! hlog {
    ($($arg:tt)*) => {
        $crate::host_log::log(&format!($($arg)*))
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 写入落盘：行首时间 + [host] 前缀，原文保留；追加不覆盖
    #[test]
    fn append_line_writes_prefixed_line() {
        let dir = std::env::temp_dir().join(format!("bbc-hostlog-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("bbrt.log");
        assert!(append_line(&path, "hello 世界"));
        assert!(append_line(&path, "second"));
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "追加两行");
        assert!(lines[0].ends_with(" [host] hello 世界"));
        assert!(lines[1].ends_with(" [host] second"));
        assert!(
            lines[0].starts_with(|c: char| c.is_ascii_digit()),
            "行首为时间"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 目录不存在：返回 false（调用方回退 stderr），不 panic
    #[test]
    fn append_line_missing_dir_returns_false() {
        let path = std::env::temp_dir().join("bbc-hostlog-nope/x/y/bbrt.log");
        let _ = std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap());
        assert!(!append_line(&path, "z"));
    }

    /// 未 init：回退 stderr，不 panic
    #[test]
    fn before_init_falls_back_without_panic() {
        // 测试进程未调用 init（或被其他用例调用过）——两种状态都只要求不 panic
        log("[test] fallback");
    }
}
