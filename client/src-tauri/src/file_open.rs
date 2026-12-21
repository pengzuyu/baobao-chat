//! 本机文件「打开 / 预览读取 / 用编辑器打开」（2026-12-28 对话文件展示对标 ZCode）。
//! 纯逻辑集中在便于单测；Tauri 命令薄包装见 agent_commands.rs。
//!
//! - 打开：系统默认应用（opener open_path；目录=进目录）。可执行类后缀一律拒绝——
//!   默认应用打开 .exe/.command 等于直接运行，模型输出里的路径不可信
//! - 预览：文本读前 512KB（同 ZCode 预览面板口径，超限标 truncated 不分页），二进制
//!   判定；图片不读字节，交 webview <img>（asset scope 由命令层授权）
//! - 编辑器：静态白名单 ∩ 已安装（同 ZCode，不做设置页）；带行号时 VS Code 系走
//!   `-g path:line`、JetBrains `--line N path`、Sublime/Zed `path:line`——ZCode 的
//!   外部编辑器不跳行，这里多走一步

use std::path::{Path, PathBuf};

/// 文本预览单次读取上限
pub const MAX_PREVIEW_BYTES: usize = 512 * 1024;

/// 交给 webview <img> 渲染的图片后缀（svg 经 <img> 不执行内嵌脚本）
const IMAGE_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "bmp", "avif", "ico", "svg",
];

/// 「默认应用打开 = 直接运行」的后缀（按平台；macOS 的 .sh 默认进编辑器不在列；
/// .exe 在 mac 上也可能是 Wine/CrossOver 关联——全平台拒）
#[cfg(windows)]
const EXECUTABLE_EXTS: &[&str] = &[
    "exe",
    "bat",
    "cmd",
    "msi",
    "msp",
    "mst",
    "com",
    "scr",
    "pif",
    "cpl",
    "inf",
    "reg",
    "lnk",
    "url",
    "vbs",
    "vbe",
    "js",
    "jse",
    "ws",
    "wsf",
    "wsh",
    "ps1",
    "ps1xml",
    "ps2",
    "ps2xml",
    "psc1",
    "psm1",
    "psm1xml",
    "pscc1",
    "sct",
    "hta",
    "jar",
    "gadget",
    "msc",
    "msh",
    "msh1",
    "msh2",
    "mshxml",
    "msh1xml",
    "msh2xml",
    "scf",
    "vb",
    "application",
    "appref-ms",
];
#[cfg(target_os = "macos")]
const EXECUTABLE_EXTS: &[&str] = &[
    "app",
    "command",
    "tool",
    "scpt",
    "scptd",
    "action",
    "pkg",
    "mpkg",
    "terminal",
    "inetloc",
    "fileloc",
    "workflow",
    "osax",
    "prefpane",
    "qlgenerator",
    "saver",
    "jar",
    "exe",
    "msi",
];
#[cfg(all(unix, not(target_os = "macos")))]
const EXECUTABLE_EXTS: &[&str] = &[
    "desktop", "appimage", "run", "bin", "sh", "bash", "deb", "rpm", "exe", "jar",
];

/// 小写扩展名（`.env` 这类点文件无扩展名→空串；`X.app` 的扩展名是 app）
pub fn ext_of(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

pub fn is_executable_ext(path: &Path) -> bool {
    let ext = ext_of(path);
    !ext.is_empty() && EXECUTABLE_EXTS.contains(&ext.as_str())
}

pub fn is_image(path: &Path) -> bool {
    let ext = ext_of(path);
    !ext.is_empty() && IMAGE_EXTS.contains(&ext.as_str())
}

#[derive(Debug, PartialEq, serde::Serialize)]
pub struct Preview {
    /// text / binary / image
    pub kind: &'static str,
    pub text: String,
    pub size: u64,
    /// 文件比读取上限大：text 只含前半段（截到最后一个换行）
    pub truncated: bool,
}

/// 前 8KB 里出现 NUL 或控制字符占比过高即视为二进制（UTF-16 文本靠 NUL 命中）
fn looks_binary(head: &[u8]) -> bool {
    let head = &head[..head.len().min(8192)];
    if head.contains(&0) {
        return true;
    }
    let ctrl = head
        .iter()
        .filter(|&&b| b < 0x20 && b != b'\t' && b != b'\n' && b != b'\r' && b != 0x0c)
        .count();
    !head.is_empty() && ctrl * 10 > head.len()
}

/// 读取文本预览：目录拒绝；图片只报 kind；其余读前 MAX_PREVIEW_BYTES 字节并判二进制
pub fn read_preview(path: &Path) -> Result<Preview, String> {
    let meta = std::fs::metadata(path).map_err(|_| "文件不存在或已被移动".to_string())?;
    if meta.is_dir() {
        return Err("这是一个目录，请在文件管理器中打开".into());
    }
    let size = meta.len();
    if is_image(path) {
        return Ok(Preview {
            kind: "image",
            text: String::new(),
            size,
            truncated: false,
        });
    }
    let mut buf = vec![0u8; MAX_PREVIEW_BYTES];
    let mut f = std::fs::File::open(path).map_err(|e| format!("读取失败：{e}"))?;
    let mut filled = 0usize;
    while filled < buf.len() {
        use std::io::Read;
        let n = f
            .read(&mut buf[filled..])
            .map_err(|e| format!("读取失败：{e}"))?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    let buf = &buf[..filled];
    if looks_binary(buf) {
        return Ok(Preview {
            kind: "binary",
            text: String::new(),
            size,
            truncated: false,
        });
    }
    // 截断点落在多字节字符中间：退到最近的合法边界（非二进制却非法 UTF-8 的极少，按二进制）
    let (text, boundary_cut) = match std::str::from_utf8(buf) {
        Ok(s) => (s.to_string(), false),
        Err(e) => {
            let valid = e.valid_up_to();
            if valid == 0 {
                return Ok(Preview {
                    kind: "binary",
                    text: String::new(),
                    size,
                    truncated: false,
                });
            }
            (String::from_utf8_lossy(&buf[..valid]).into_owned(), true)
        }
    };
    let truncated = (size as usize) > filled || boundary_cut;
    let mut text = text;
    if truncated {
        // 同 ZCode：超限截到最后一个换行，避免半行（按字节找 '\n' 不会切在多字节字符中间；
        // 恰好以换行结尾则不动；整文件无换行=单行超长，保留已按字符边界截断的前半段）
        if let Some(pos) = text.rfind('\n') {
            if pos + 1 < text.len() {
                text.truncate(pos + 1);
            }
        }
    }
    Ok(Preview {
        kind: "text",
        text,
        size,
        truncated,
    })
}

// ─── 外部编辑器 ───────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct EditorInfo {
    pub id: String,
    pub name: String,
}

/// 带行号启动的参数形态
#[derive(Clone, Copy, Debug, PartialEq)]
enum Goto {
    /// VS Code 系：`-g path:line`
    VsCode,
    /// Sublime / Zed：`path:line`
    LineSuffix,
    /// JetBrains：`--line N path`
    JetBrains,
}

struct EditorDef {
    id: &'static str,
    name: &'static str,
    /// macOS 应用包名（/Applications 与 ~/Applications 下探测）
    mac_app: Option<&'static str>,
    /// 命令行启动器名（PATH 上探测；有则优先——只有它能带行号参数）
    cli: Option<&'static str>,
    /// Windows 可执行文件相对 %LOCALAPPDATA%\Programs（或 %ProgramFiles%）的路径；
    /// 以 `*` 开头表示在 %ProgramFiles% 下按目录 glob（JetBrains 按版本分目录）
    win_exe: Option<&'static str>,
    /// 行号回退：已注册的 URL scheme（`<scheme>://file/<path>:<line>`），无 CLI 时用
    scheme: Option<&'static str>,
    goto: Goto,
}

const EDITORS: &[EditorDef] = &[
    EditorDef {
        id: "vscode",
        name: "Visual Studio Code",
        mac_app: Some("Visual Studio Code"),
        cli: Some("code"),
        win_exe: Some("Microsoft VS Code/Code.exe"),
        scheme: Some("vscode"),
        goto: Goto::VsCode,
    },
    EditorDef {
        id: "vscode-insiders",
        name: "Visual Studio Code - Insiders",
        mac_app: Some("Visual Studio Code - Insiders"),
        cli: Some("code-insiders"),
        win_exe: Some("Microsoft VS Code Insiders/Code.exe"),
        scheme: Some("vscode-insiders"),
        goto: Goto::VsCode,
    },
    EditorDef {
        id: "cursor",
        name: "Cursor",
        mac_app: Some("Cursor"),
        cli: Some("cursor"),
        win_exe: Some("Cursor/Cursor.exe"),
        scheme: Some("cursor"),
        goto: Goto::VsCode,
    },
    EditorDef {
        id: "trae",
        name: "Trae",
        mac_app: Some("Trae"),
        cli: Some("trae"),
        win_exe: Some("Trae/Trae.exe"),
        scheme: Some("trae"),
        goto: Goto::VsCode,
    },
    EditorDef {
        id: "trae-cn",
        name: "Trae CN",
        mac_app: Some("Trae CN"),
        cli: None,
        win_exe: Some("Trae CN/Trae CN.exe"),
        scheme: None,
        goto: Goto::VsCode,
    },
    EditorDef {
        id: "windsurf",
        name: "Windsurf",
        mac_app: Some("Windsurf"),
        cli: Some("windsurf"),
        win_exe: Some("Windsurf/Windsurf.exe"),
        scheme: Some("windsurf"),
        goto: Goto::VsCode,
    },
    EditorDef {
        id: "zed",
        name: "Zed",
        mac_app: Some("Zed"),
        cli: Some("zed"),
        win_exe: Some("Zed/Zed.exe"),
        scheme: Some("zed"),
        goto: Goto::LineSuffix,
    },
    EditorDef {
        id: "sublime",
        name: "Sublime Text",
        mac_app: Some("Sublime Text"),
        cli: Some("subl"),
        win_exe: Some("Sublime Text/subl.exe"),
        scheme: None,
        goto: Goto::LineSuffix,
    },
    EditorDef {
        id: "idea",
        name: "IntelliJ IDEA",
        mac_app: Some("IntelliJ IDEA"),
        cli: Some("idea"),
        win_exe: Some("*JetBrains/*/bin/idea64.exe"),
        scheme: None,
        goto: Goto::JetBrains,
    },
    EditorDef {
        id: "webstorm",
        name: "WebStorm",
        mac_app: Some("WebStorm"),
        cli: Some("webstorm"),
        win_exe: Some("*JetBrains/*/bin/webstorm64.exe"),
        scheme: None,
        goto: Goto::JetBrains,
    },
    EditorDef {
        id: "pycharm",
        name: "PyCharm",
        mac_app: Some("PyCharm"),
        cli: Some("pycharm"),
        win_exe: Some("*JetBrains/*/bin/pycharm64.exe"),
        scheme: None,
        goto: Goto::JetBrains,
    },
    EditorDef {
        id: "goland",
        name: "GoLand",
        mac_app: Some("GoLand"),
        cli: Some("goland"),
        win_exe: Some("*JetBrains/*/bin/goland64.exe"),
        scheme: None,
        goto: Goto::JetBrains,
    },
    EditorDef {
        id: "android-studio",
        name: "Android Studio",
        mac_app: Some("Android Studio"),
        cli: Some("studio"),
        win_exe: Some("*Android/Android Studio/bin/studio64.exe"),
        scheme: None,
        goto: Goto::JetBrains,
    },
];

/// 探测所需的文件系统根（生产由环境变量拼；测试注入临时目录）
pub(crate) struct Env {
    mac_app_dirs: Vec<PathBuf>,
    path_dirs: Vec<PathBuf>,
    /// %LOCALAPPDATA%\Programs
    local_programs: Option<PathBuf>,
    /// %ProgramFiles%（含 x86 变体）
    program_files: Vec<PathBuf>,
    mac: bool,
    windows: bool,
}

impl Env {
    fn from_process() -> Self {
        let home = std::env::var("HOME").unwrap_or_default();
        let mut mac_app_dirs = vec![PathBuf::from("/Applications")];
        if !home.is_empty() {
            mac_app_dirs.push(PathBuf::from(&home).join("Applications"));
        }
        let path_dirs = std::env::var("PATH")
            .unwrap_or_default()
            .split([':', ';'])
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .collect();
        let mut program_files = Vec::new();
        for k in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"] {
            if let Ok(v) = std::env::var(k) {
                if !v.trim().is_empty() {
                    program_files.push(PathBuf::from(v.trim()));
                }
            }
        }
        Env {
            mac_app_dirs,
            path_dirs,
            local_programs: std::env::var("LOCALAPPDATA")
                .ok()
                .map(|v| PathBuf::from(v).join("Programs")),
            program_files,
            mac: cfg!(target_os = "macos"),
            windows: cfg!(windows),
        }
    }
}

fn find_in_path(env: &Env, name: &str) -> Option<PathBuf> {
    env.path_dirs
        .iter()
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

/// 编辑器的启动方式（按探测结果择优）
#[derive(Debug, PartialEq)]
enum Launch {
    /// 命令行启动器（macOS/Linux：PATH 上的可执行文件）
    Cli(PathBuf),
    /// Windows 可执行文件（VS Code 系/JetBrains 的 exe 直接吃命令行参数）
    Exe(PathBuf),
    /// macOS 应用包（open -a）
    MacApp(&'static str),
}

fn resolve_win_exe(env: &Env, rel: &str) -> Option<PathBuf> {
    if let Some(rest) = rel.strip_prefix('*') {
        // 在各 ProgramFiles 下按段 glob：`*JetBrains/*/bin/idea64.exe` → <PF>/JetBrains/<任一版本>/bin/idea64.exe
        let parts: Vec<&str> = rest.split('/').collect();
        return env
            .program_files
            .iter()
            .find_map(|root| glob_under(root, &parts));
    }
    env.local_programs
        .as_ref()
        .map(|d| d.join(rel))
        .filter(|p| p.is_file())
}

/// 按路径段逐层下探：含 `*` 的段按目录名包含匹配（取第一个命中的），末段须是文件
fn glob_under(base: &Path, parts: &[&str]) -> Option<PathBuf> {
    let (part, rest) = parts.split_first()?;
    if !part.contains('*') {
        let p = base.join(part);
        return if rest.is_empty() {
            p.is_file().then_some(p)
        } else {
            glob_under(&p, rest)
        };
    }
    let needle = part.trim_matches('*');
    for entry in std::fs::read_dir(base).ok()?.flatten() {
        if !entry.file_name().to_string_lossy().contains(needle) {
            continue;
        }
        if let Some(hit) = glob_under(&entry.path(), rest) {
            return Some(hit);
        }
    }
    None
}

fn resolve_launch(env: &Env, def: &EditorDef) -> Option<Launch> {
    if env.windows {
        if let Some(rel) = def.win_exe {
            if let Some(exe) = resolve_win_exe(env, rel) {
                return Some(Launch::Exe(exe));
            }
        }
        // 只剩 .cmd 包装器（npm 装的 code.cmd 等）不值得经 cmd /c 转——没装 exe 本体就不算已安装
        return None;
    }
    if let Some(cli) = def.cli {
        if let Some(p) = find_in_path(env, cli) {
            return Some(Launch::Cli(p));
        }
    }
    if env.mac {
        if let Some(app) = def.mac_app {
            if env
                .mac_app_dirs
                .iter()
                .any(|d| d.join(format!("{app}.app")).is_dir())
            {
                return Some(Launch::MacApp(app));
            }
        }
    }
    None
}

fn detect_in(env: &Env) -> Vec<(EditorInfo, Launch)> {
    EDITORS
        .iter()
        .filter_map(|def| {
            resolve_launch(env, def).map(|l| {
                (
                    EditorInfo {
                        id: def.id.to_string(),
                        name: def.name.to_string(),
                    },
                    l,
                )
            })
        })
        .collect()
}

/// 已安装编辑器（白名单∩文件系统；无缓存——右键菜单打开时才查，数量十来个 stat）
pub fn detect_editors() -> Vec<EditorInfo> {
    detect_in(&Env::from_process())
        .into_iter()
        .map(|(info, _)| info)
        .collect()
}

fn goto_args(goto: Goto, path: &str, line: Option<u32>) -> Vec<String> {
    match (goto, line) {
        (Goto::VsCode, Some(l)) => vec!["-g".into(), format!("{path}:{l}")],
        (Goto::LineSuffix, Some(l)) => vec![format!("{path}:{l}")],
        (Goto::JetBrains, Some(l)) => vec!["--line".into(), l.to_string(), path.into()],
        _ => vec![path.into()],
    }
}

/// `<scheme>://file/<path>:<line>`（VS Code 系注册的 URL scheme，无 CLI 时带行号的唯一通道）
pub(crate) fn scheme_file_url(scheme: &str, path: &str, line: u32) -> String {
    fn enc(s: &str) -> String {
        let mut out = String::new();
        for b in s.bytes() {
            let ok = b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~');
            if ok {
                out.push(b as char);
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
        out
    }
    // 去掉绝对路径的前导斜杠：`vscode://file/Users/x/a.ts:12`（Windows 盘符 `c:/…` 原样）
    let p = path.strip_prefix('/').unwrap_or(path);
    format!("{scheme}://file/{}:{line}", enc(p))
}

fn spawn_detached(program: &Path, args: &[String]) -> Result<(), String> {
    use std::process::Stdio;
    let mut cmd = std::process::Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // GUI 父进程启动编辑器不弹控制台（同 agent_bridge 拉 bbrt 的口径）
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("启动失败：{e}"))
}

/// 用编辑器打开（带可选行号）。探测不到回 Err；行号只在能带的形态下生效
pub fn open_in_editor(editor_id: &str, path: &str, line: Option<u32>) -> Result<(), String> {
    let env = Env::from_process();
    let def = EDITORS
        .iter()
        .find(|d| d.id == editor_id)
        .ok_or_else(|| format!("未知编辑器：{editor_id}"))?;
    let launch = resolve_launch(&env, def).ok_or_else(|| format!("未找到 {}", def.name))?;
    match launch {
        Launch::Cli(p) | Launch::Exe(p) => spawn_detached(&p, &goto_args(def.goto, path, line)),
        Launch::MacApp(app) => {
            if let (Some(scheme), Some(l)) = (def.scheme, line) {
                let url = scheme_file_url(scheme, path, l);
                if tauri_plugin_opener::open_url(url, None::<&str>).is_ok() {
                    return Ok(());
                }
            }
            tauri_plugin_opener::open_path(path, Some(app)).map_err(|e| format!("打开失败：{e}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bbc-file-open-{}-{}", std::process::id(), name));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn executable_ext_is_platform_scoped() {
        // Windows 双击即运行的后缀在任何平台都不该被「默认应用打开」
        assert!(is_executable_ext(Path::new("/x/a.exe")));
        assert!(!is_executable_ext(Path::new("/x/a.rs")));
        assert!(!is_executable_ext(Path::new("/x/.env")));
        assert!(!is_executable_ext(Path::new("/x/noext")));
        if cfg!(windows) {
            assert!(is_executable_ext(Path::new("C:\\x\\setup.msi")));
            assert!(
                is_executable_ext(Path::new("C:\\x\\a.js")),
                "Windows 下 .js 默认处理器是 WSH"
            );
        }
        if cfg!(target_os = "macos") {
            assert!(is_executable_ext(Path::new("/Applications/X.app")));
            assert!(is_executable_ext(Path::new("/x/run.command")));
            assert!(
                !is_executable_ext(Path::new("/x/a.sh")),
                "macOS 的 .sh 默认进编辑器"
            );
        }
    }

    #[test]
    fn image_exts() {
        assert!(is_image(Path::new("/x/a.PNG")));
        assert!(is_image(Path::new("/x/a.svg")));
        assert!(!is_image(Path::new("/x/a.txt")));
    }

    #[test]
    fn preview_reads_text_and_marks_truncated() {
        let dir = tmp("text");
        let p = dir.join("a.txt");
        std::fs::write(&p, "line1\nline2\n").unwrap();
        let got = read_preview(&p).unwrap();
        assert_eq!(
            (got.kind, got.text.as_str(), got.truncated),
            ("text", "line1\nline2\n", false)
        );

        // 超过上限：截到最后一个换行并标 truncated
        let big = "x".repeat(200) + "\n";
        let rounds = MAX_PREVIEW_BYTES / big.len() + 2;
        let p2 = dir.join("big.log");
        std::fs::write(&p2, big.repeat(rounds)).unwrap();
        let got = read_preview(&p2).unwrap();
        assert!(got.truncated && got.text.len() <= MAX_PREVIEW_BYTES);
        assert!(got.text.ends_with('\n'), "截断落在换行上");
        assert_eq!(got.text.lines().count(), MAX_PREVIEW_BYTES / big.len());

        // 中文文件截断点不落在字符中间
        let p3 = dir.join("zh.md");
        std::fs::write(&p3, "中文内容\n".repeat(MAX_PREVIEW_BYTES / 13 + 10)).unwrap();
        let got = read_preview(&p3).unwrap();
        assert!(got.truncated && got.text.ends_with('\n'));
    }

    #[test]
    fn preview_flags_binary_and_dir() {
        let dir = tmp("bin");
        let p = dir.join("a.bin");
        std::fs::write(&p, vec![0u8; 1024]).unwrap();
        assert_eq!(read_preview(&p).unwrap().kind, "binary");
        let err = read_preview(&dir).unwrap_err();
        assert!(err.contains("目录"), "{err}");
        assert!(read_preview(&dir.join("missing")).is_err());
    }

    #[test]
    fn goto_args_by_editor_family() {
        assert_eq!(
            goto_args(Goto::VsCode, "/a/b.ts", Some(12)),
            vec!["-g", "/a/b.ts:12"]
        );
        assert_eq!(goto_args(Goto::VsCode, "/a/b.ts", None), vec!["/a/b.ts"]);
        assert_eq!(
            goto_args(Goto::LineSuffix, "/a/b.ts", Some(12)),
            vec!["/a/b.ts:12"]
        );
        assert_eq!(
            goto_args(Goto::JetBrains, "/a/b.ts", Some(12)),
            vec!["--line", "12", "/a/b.ts"]
        );
    }

    #[test]
    fn scheme_url_encodes_path() {
        assert_eq!(
            scheme_file_url("vscode", "/Users/x/a b.ts", 12),
            "vscode://file/Users/x/a%20b.ts:12"
        );
        assert_eq!(
            scheme_file_url("cursor", "c:\\x\\a.ts", 3),
            "cursor://file/c%3A%5Cx%5Ca.ts:3"
        );
    }

    #[test]
    fn detect_editors_from_fake_roots() {
        let dir = tmp("editors");
        let path_dir = dir.join("bin");
        std::fs::create_dir_all(&path_dir).unwrap();
        std::fs::write(path_dir.join("code"), "#!/bin/sh\n").unwrap();
        let apps = dir.join("Applications");
        std::fs::create_dir_all(apps.join("Zed.app")).unwrap();
        let pf = dir.join("ProgramFiles");
        std::fs::create_dir_all(
            pf.join("JetBrains")
                .join("IntelliJ IDEA 2024.3")
                .join("bin"),
        )
        .unwrap();
        std::fs::write(
            pf.join("JetBrains")
                .join("IntelliJ IDEA 2024.3")
                .join("bin")
                .join("idea64.exe"),
            "",
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("Programs").join("Cursor")).unwrap();
        std::fs::write(dir.join("Programs").join("Cursor").join("Cursor.exe"), "").unwrap();

        let env = Env {
            mac_app_dirs: vec![apps.clone()],
            path_dirs: vec![path_dir.clone()],
            local_programs: Some(dir.join("Programs")),
            program_files: vec![pf.clone()],
            mac: true,
            windows: false,
        };
        let ids: Vec<String> = detect_in(&env).into_iter().map(|(i, _)| i.id).collect();
        assert_eq!(
            ids,
            vec!["vscode", "zed"],
            "macOS：PATH 上的 code + /Applications 里的 Zed.app"
        );

        let win = Env {
            mac: false,
            windows: true,
            ..env
        };
        let ids: Vec<String> = detect_in(&win).into_iter().map(|(i, _)| i.id).collect();
        assert_eq!(
            ids,
            vec!["cursor", "idea"],
            "Windows：Programs 下的 exe + ProgramFiles 下 JetBrains glob"
        );
    }
}
