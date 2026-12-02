//! 运行环境注入（系统提示词 [Environment] 段）。
//!
//! 此前系统提示词不含任何宿主环境事实，agent 生成 run_command 时对平台
//! 盲猜（`sed -i` BSD/GNU 差异、Windows cmd 无 `ls`、包管理器选型等），
//! 首轮命令失败只能靠报错反馈兜底。本模块惰性探测一次（进程级 OnceLock
//! 缓存），结果经 `system_prompt_base()` 拼进稳定前缀——OS/工具链在会话内
//! 不变，prompt cache 前缀稳定（与场景/记忆快照化同口径）。
//!
//! 数据源口径：bbrt 是壳 spawn 的子进程，`std::env::var("PATH")` 已是
//! agent_bridge shell_env 快照注入后的最终值，与 run_command 实际执行环境
//! 同源——探测结果=真实可达环境（打包版 PATH 缺 homebrew/nvm 等事实
//! agent 直接可见，不再臆造「用户 surely 装了某工具」）。工具探测只做
//! PATH 目录下可执行文件的 stat，不 spawn 进程、不取版本号（十几个
//! stat 为微秒级）。会话复活重建提示词时重探测取当前机器状态，换机
//! 自动跟随新环境，属预期行为。

use std::path::Path;
use std::sync::OnceLock;

/// PATH 上探测的常用工具链（有则列出；缺失不提，agent 用到时由
/// command not found 反馈自然发现——负向清单既长又易过时）
const PROBE_TOOLS: &[&str] = &[
    "git", "node", "npm", "pnpm", "yarn", "python3", "python", "pip3", "go", "cargo", "rustc",
    "java", "docker", "kubectl", "make", "cmake", "gcc", "clang", "rg", "jq", "curl", "wget",
    "ffmpeg", "apt", "dnf", "pacman",
];

/// windows 实际解释 shell 的声明（[Environment] Host 行；稳定前缀的一部分，
/// 仅 windows 生效——其余平台前缀逐字节不变）。解释器名之外只声明 harness
/// 自身的行为约定（2026-12-02 拍板，对齐 ZCode 系统提示词的口径）：run_command
/// 每次调用是新进程，`cd` 不带到下一次——分两步「先 cd 再 git」会落在默认 cwd
/// 跑。shell 语言知识不进提示词，由模型自己掌握（cmd 的 cd 要 /d 才切盘符、`;`
/// 不分隔命令、git pathspec 的反斜杠是转义——同日 Windows 真机三者的坑都踩过）
const WINDOWS_SHELL_LABEL: &str = "cmd.exe (`cmd /C`; every call is a fresh process, so cd \
     does not carry over to the next call)";

/// 探测结果缓存（进程级一次；system_prompt_base 每次会话装配/子 agent 都调用）
static ENV_NOTE: OnceLock<String> = OnceLock::new();

/// 系统提示词 [Environment] 追加段（主链路与子 agent 经 system_prompt_base 共用）
pub(crate) fn env_note() -> &'static str {
    ENV_NOTE.get_or_init(build_env_note).as_str()
}

fn build_env_note() -> String {
    let os_label = match std::env::consts::OS {
        "macos" => "macOS",
        "windows" => "Windows",
        "linux" => "Linux",
        other => other,
    };
    let arch_label = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        other => other,
    };
    // 与 run_command 实际解释器对齐（bbrt-tools cmd.rs shell_spec：unix=/bin/sh -c，
    // windows=cmd /C）——引号/管道/重定向语法由它决定，不是用户登录 shell
    let shell_label = if cfg!(windows) {
        WINDOWS_SHELL_LABEL
    } else {
        "POSIX sh (`sh -c`)"
    };
    let tools = probe_path_tools();
    let tools_line = if tools.is_empty() {
        "Tools on PATH: none detected".to_string()
    } else {
        format!("Tools on PATH: {}", tools.join(", "))
    };
    format!(
        "\n\n[Environment] Host: {os_label} ({arch_label}); command strings run in {shell_label}. \
         {tools_line} — this PATH is authoritative for commands; tools that exist only in the \
         user's own shell config may be unreachable here."
    )
}

/// PATH 逐目录 stat 探测（unix 校验可执行位；探测开销=工具数×PATH 目录数的 stat，
/// 无进程 spawn）
fn probe_path_tools() -> Vec<&'static str> {
    let path = match std::env::var_os("PATH") {
        Some(p) => p,
        None => return Vec::new(),
    };
    let dirs: Vec<_> = std::env::split_paths(&path).collect();
    let exe_suffix = if cfg!(windows) { ".exe" } else { "" };
    PROBE_TOOLS
        .iter()
        .filter(|tool| {
            dirs.iter()
                .any(|dir| is_executable_file(&dir.join(format!("{tool}{exe_suffix}"))))
        })
        .copied()
        .collect()
}

#[cfg(unix)]
fn is_executable_file(f: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(f)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(windows)]
fn is_executable_file(f: &Path) -> bool {
    f.is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// windows 声明只含 harness 约定（2026-12-02 拍板，对齐 ZCode 系统提示词的
    /// 口径）：声明「每次调用是新进程、cd 不带到下一次」；shell 语言知识
    /// （cd /d、`;` 分隔符、路径分隔符）不进提示词——反向断言锁住这条取舍
    #[test]
    fn windows_shell_label_states_harness_contract_only() {
        let label = WINDOWS_SHELL_LABEL;
        assert!(label.starts_with("cmd.exe (`cmd /C`"), "{label}");
        for needle in ["fresh process", "cd does not carry over"] {
            assert!(label.contains(needle), "缺 {needle}: {label}");
        }
        for banned in ["/d", "never ;", "forward slash", "pass cwd"] {
            assert!(
                !label.contains(banned),
                "不应含 shell 语言知识 {banned}: {label}"
            );
        }
        // 拼接契约：Host 行仍以 "unreachable here." 收口（见下一用例）
        assert!(!label.contains("\n\n["));
    }

    /// 追加段格式：段头 + 当前 OS 的可读名 + 工具行（不断言具体工具——CI/真机环境各异）
    #[test]
    fn env_note_format() {
        let note = env_note();
        assert!(
            note.starts_with("\n\n[Environment] Host: "),
            "段头格式: {note}"
        );
        let os_label = match std::env::consts::OS {
            "macos" => "macOS",
            "windows" => "Windows",
            "linux" => "Linux",
            other => other,
        };
        // 与 build_env_note 同一映射（aarch64→arm64），断言映射后标签
        let arch_label = match std::env::consts::ARCH {
            "aarch64" => "arm64",
            other => other,
        };
        assert!(
            note.contains(&format!("Host: {os_label} ({arch_label})")),
            "应含 OS+架构: {note}"
        );
        assert!(note.contains(os_label), "应含 OS 可读名: {note}");
        assert!(
            note.contains("command strings run in "),
            "应声明实际解释 shell: {note}"
        );
        assert!(note.contains("Tools on PATH:"), "应含工具行: {note}");
    }

    /// OnceLock 语义：多次调用返回同一静态实例（提示词前缀稳定的前提）
    #[test]
    fn env_note_cached() {
        assert!(std::ptr::eq(env_note(), env_note()));
    }

    /// 探测结果子集性：返回项必在探测清单内且按清单顺序（依赖真实 PATH，
    /// CI 机器至少能命中一个 shell/git 类工具的断言不可靠，只验结构）
    #[test]
    fn probe_result_subset_of_list() {
        let found = probe_path_tools();
        assert!(found.iter().all(|t| PROBE_TOOLS.contains(t)));
        let idxs: Vec<_> = found
            .iter()
            .map(|t| PROBE_TOOLS.iter().position(|p| p == t).unwrap())
            .collect();
        assert!(idxs.windows(2).all(|w| w[0] < w[1]), "应保持清单顺序");
    }

    /// unix 探测语义：用清单内名字（git）造同名文件——非可执行不算命中，
    /// 加可执行位后命中（证明可执行位真在校验，而非只看存在性）
    #[cfg(unix)]
    #[test]
    fn probe_requires_executable_bit() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("bbrt-env-info-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("git");
        std::fs::write(&fake, b"").unwrap();
        let old_path = std::env::var_os("PATH").unwrap();
        // 只在本测试进程内改 PATH；并行用例 probe_result_subset_of_list 只验
        // 结构不依赖命中数、env_note_format 只验格式，交换窗口内运行亦不受影响
        std::env::set_var("PATH", std::env::join_paths([&dir]).unwrap());
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(probe_path_tools().is_empty(), "非可执行文件不应命中");
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(probe_path_tools(), vec!["git"], "可执行位后应命中");
        std::env::set_var("PATH", &old_path);
        std::fs::remove_dir_all(&dir).ok();
    }
}
