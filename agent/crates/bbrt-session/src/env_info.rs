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
//!
//! 2026-12-02 增量·宿主目录行：路径同样是运行时事实——根工作空间启动向导可
//! 自选、设置页可整体迁移，用户数据根再按 u-{uid} 分区，机器级目录（bbrt.log
//! 所在）更在 appData 下。静态文案（技能/文档）只能写平台默认值，照着答必错；
//! 让 agent 自己探要读 appData 下的地址索引（工作区外读，自主档弹审批卡）。故
//! 由宿主把实际值经 env 注入（BBC_RT_DATA_DIR / BBC_RT_MACHINE_DIR），此处原样
//! 进稳定前缀（切用户=重启 RT，OnceLock 不会串账号）。

use std::path::{Path, PathBuf};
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

/// 宿主注入的用户数据根（与 bbrt/src/main.rs 的 data_dir 同一个 env：runtime.db/
/// agent/memory/ eco/ schedules/ workspace/ 全在其下）
const ENV_DATA_DIR: &str = "BBC_RT_DATA_DIR";

/// 宿主注入的机器级目录（规范目录 {appData}/agent-runtime：bbrt.log 与根工作空间
/// 地址索引 workspace-root.json 所在；裸跑/测试无此 env=不出目录行）
const ENV_MACHINE_DIR: &str = "BBC_RT_MACHINE_DIR";

fn build_env_note() -> String {
    let host = build_host_note();
    let paths = paths_note(
        env_path(ENV_DATA_DIR).as_deref(),
        env_path(ENV_MACHINE_DIR).as_deref(),
    );
    format!("{host}{paths}")
}

/// Host 行：OS/架构/实际解释 shell/PATH 工具
fn build_host_note() -> String {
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

/// 宿主目录 env 取值（空串视为未注入——与壳侧 BBC_RT_DEFAULT_WORKSPACE 的口径一致）
fn env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
}

/// 宿主目录行（环境段第二行；两个 env 都缺=空串，环境段与增量前逐字节一致）。
/// 只给本机实际值，不写三平台默认规则（其中 2/3 对当前机器无用）；「默认
/// ~/.baobaochat、可迁移」一句是纠偏——被问「数据目录/会话/日志在哪」时报实际
/// 路径，不凭常识报默认值。工作空间完整路径 [Project] 行已有，这里只列目录名
fn paths_note(data_dir: Option<&Path>, machine_dir: Option<&Path>) -> String {
    let data = data_dir.map(|d| {
        format!(
            "data root {} — holds everything user-owned: runtime.db (sessions and transcripts), \
             agent/memory/ (long-term memory), eco/ (skills, plugins, experts, personal MCP), \
             schedules/, workspace/. It sits under the workspace root chosen at setup (default \
             ~/.baobaochat; relocatable in Settings), so report these actual paths rather than a \
             platform default",
            d.display()
        )
    });
    let machine = machine_dir.map(|m| {
        format!(
            "machine dir {} — bbrt.log (runtime log) and workspace-root.json (records where the \
             data root currently is)",
            m.display()
        )
    });
    let parts: Vec<String> = [data, machine].into_iter().flatten().collect();
    if parts.is_empty() {
        String::new()
    } else {
        format!("\nPaths on this machine — {}.", parts.join("; "))
    }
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

    /// 宿主目录行三形态：双 env 全量 / 仅数据根 / 仅机器级目录；两缺=空串
    /// （环境段与增量前逐字节一致——裸跑/测试进程形态）
    #[test]
    fn paths_note_shapes() {
        let data = Path::new("/home/u/.baobaochat/u-abc");
        let machine = Path::new("/home/u/Library/Application Support/app/agent-runtime");

        let both = paths_note(Some(data), Some(machine));
        assert!(both.starts_with(&format!(
            "\nPaths on this machine — data root {} — holds everything user-owned: ",
            data.display()
        )));
        // 会话库/记忆/生态/调度/工作区五个落盘点齐全（被问「XX 存在哪」时的直接答案）
        for needle in [
            "runtime.db (sessions and transcripts)",
            "agent/memory/ (long-term memory)",
            "eco/ (skills, plugins, experts, personal MCP)",
            "schedules/, workspace/",
        ] {
            assert!(both.contains(needle), "缺 {needle}: {both}");
        }
        // 纠偏句：数据根可迁移，报实际值不报默认值
        assert!(both.contains("default ~/.baobaochat; relocatable in Settings"));
        assert!(both.contains("rather than a platform default"));
        assert!(both.contains(&format!(
            "; machine dir {} — bbrt.log (runtime log) and workspace-root.json",
            machine.display()
        )));

        let only_data = paths_note(Some(data), None);
        assert!(only_data.contains("data root") && !only_data.contains("machine dir"));
        assert!(only_data.ends_with("rather than a platform default."));

        let only_machine = paths_note(None, Some(machine));
        assert!(only_machine.starts_with(&format!(
            "\nPaths on this machine — machine dir {}",
            machine.display()
        )));
        assert!(only_machine.ends_with("currently is)."));

        assert_eq!(paths_note(None, None), "");
    }

    /// 衔接契约：Host 行以 "unreachable here." 收口、目录行以单个换行起头且自身
    /// 不含空行段头——拼接后 [Environment] 仍是单段（system_prompt_base 的「环境段
    /// 是基底最后一段」断言依赖此，有目录行时同样成立）
    #[test]
    fn host_and_paths_join_into_single_section() {
        let host = build_host_note();
        assert!(host.starts_with("\n\n[Environment] Host: "));
        assert!(host.ends_with("unreachable here."));

        let joined = format!(
            "{host}{}",
            paths_note(Some(Path::new("/d")), Some(Path::new("/m")))
        );
        assert!(joined.contains("unreachable here.\nPaths on this machine — "));
        assert_eq!(
            joined.matches("\n\n[").count(),
            1,
            "段内不得再起段头: {joined}"
        );
        assert!(joined.trim_end().ends_with("currently is)."));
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
