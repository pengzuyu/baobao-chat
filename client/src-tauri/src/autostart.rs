//! 开机自启（2026-12-09）：登录系统后自动拉起 BaobaoChat——走各平台原生登录项，
//! 命令 `sys_get_autostart` / `sys_set_autostart`（D01 §12.3「系统」分组登记名）。
//!
//! 平台机制：
//! - Windows：HKCU Run 键 `Software\Microsoft\Windows\CurrentVersion\Run`，值名=产品名，
//!   数据=`"<exe>"`（路径含空格时 CreateProcess 解析命令行要求可执行段带引号）。仅当前
//!   用户、不需管理员；卸载器不保证清理该值——残留的键指向已删除的 exe，Windows 静默
//!   跳过（本进程 disable 命令负责删）。
//! - macOS：用户域 LaunchAgent `~/Library/LaunchAgents/<identifier>.plist`（RunAtLoad，限定
//!   Aqua 会话），下次登录生效。macOS 13+ 该项同时出现在「系统设置→登录项」的「允许在
//!   后台」列表——用户在那里关掉时 launchd 侧置 disabled，本开关不读那个状态、仍显示开。
//! - Linux：XDG autostart `$XDG_CONFIG_HOME/autostart/<identifier>.desktop`（缺省
//!   ~/.config/autostart）。Exec 必须是绝对路径（登录会话的 PATH 与交互 shell 不同）；
//!   AppImage 形态 current_exe 指向运行时挂载点（退出即消失），改用 AppImage runtime
//!   注入的 `$APPIMAGE`（.AppImage 文件本体，登录时由其 runtime 重新挂载执行）。
//!   Icon 取主二进制名——deb/rpm 装机已随包登记进 hicolor 主题；AppImage 的图标在
//!   挂载点内、登录时不可见，仅启动器缺图标，不影响启动。
//!
//! 共同口径：
//! - **默认开（2026-12-26）**：首次启动且系统无登记项时自动登记一次（`{appData}/
//!   autostart.json` 标记，见 `apply_default_on_startup`）；此后完全跟随用户——应用内
//!   关掉或经系统工具删除后都不再自动补回，开关仍如实反映登记项。dev 构建不自动登记。
//! - **开关状态=系统登记项是否存在**（读注册表/文件，不另存偏好）：用户经系统工具
//!   （任务管理器启动项 / 登录项设置）删除后，本开关如实显示关。
//! - 入口指向**当前可执行文件**：装在会被移动/清理的位置（AppImage 放下载目录、dev 构建
//!   在 target/）时登录找不到即不生效；enable 每次都重写路径，关掉再开一次即修复。
//! - 自研而不用 tauri-plugin-autostart：该插件把 app 名/args 做成构造期推导（Linux 的
//!   Icon、AppImage 的 $APPIMAGE 处理都不可控）；三平台各十来行注册表/文件 IO，自写更直白。

use tauri::Manager;

/// 开关状态（设置页）
#[derive(serde::Serialize)]
pub struct AutostartState {
    pub enabled: bool,
    /// 登录时系统将启动的可执行文件（入口指向当前可执行文件）
    pub path: String,
}

#[tauri::command(async)]
pub fn sys_get_autostart(app: tauri::AppHandle) -> Result<AutostartState, String> {
    let path = target_path()?;
    Ok(AutostartState {
        enabled: platform::is_enabled(&app)?,
        path,
    })
}

#[tauri::command(async)]
pub fn sys_set_autostart(app: tauri::AppHandle, enable: bool) -> Result<(), String> {
    let r = if enable {
        platform::enable(&app, &target_path()?)
    } else {
        platform::disable(&app)
    };
    if r.is_ok() {
        // 用户明确动过开关：落默认标记，此后启动不再自动改（默认开只补「从未配置」的空档）
        mark_defaulted(&app);
    }
    r
}

/// 「默认开」标记 `{appData}/autostart.json`（同 shortcut.json 口径）：标记缺失且系统
/// 无登记项才算「从未配置」，启动时自动登记一次并落标记；标记一旦存在，启动逻辑不再
/// 碰登记项——用户关掉（含经系统工具删除后）不会被悄悄重开。
fn pref_path(app: &tauri::AppHandle) -> std::path::PathBuf {
    app.path()
        .app_data_dir()
        .unwrap_or_else(|_| std::env::temp_dir())
        .join("autostart.json")
}

fn default_applied(app: &tauri::AppHandle) -> bool {
    pref_path(app).is_file()
}

fn mark_defaulted(app: &tauri::AppHandle) {
    let p = pref_path(app);
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&p, r#"{"defaulted":true}"#);
}

/// 启动默认开（lib.rs setup 调用）：已登记（老用户手动开过）只补标记不重写；失败
/// 不阻断启动只告警。dev 构建跳过——target/ 路径登录时无效，登记只是脏登录项。
pub fn apply_default_on_startup(app: &tauri::AppHandle) {
    if cfg!(debug_assertions) || default_applied(app) {
        return;
    }
    match platform::is_enabled(app) {
        Ok(true) => mark_defaulted(app),
        Ok(false) => match target_path().and_then(|p| platform::enable(app, &p)) {
            Ok(()) => {
                mark_defaulted(app);
                crate::hlog!("[bbc-autostart] 默认开启：已登记登录项");
            }
            Err(e) => crate::hlog!("[bbc-autostart] 默认开启登记失败（设置页可手动打开）: {e}"),
        },
        Err(e) => crate::hlog!("[bbc-autostart] 默认开启跳过（读登记项失败）: {e}"),
    }
}

/// 自启入口：Linux AppImage 取 `$APPIMAGE`（文件本体），其余取 current_exe
fn target_path() -> Result<String, String> {
    #[cfg(target_os = "linux")]
    if let Some(p) = std::env::var_os("APPIMAGE") {
        let p = p.to_string_lossy();
        if !p.is_empty() {
            return Ok(p.into_owned());
        }
    }
    let exe = std::env::current_exe().map_err(|e| format!("无法确定应用安装位置：{e}"))?;
    Ok(exe.to_string_lossy().into_owned())
}

/// 登记项显示名：产品名（任务管理器启动项 / 系统设置登录项列表里看到的名字）
#[cfg(any(target_os = "windows", target_os = "linux"))]
fn app_name(app: &tauri::AppHandle) -> String {
    app.config()
        .product_name
        .clone()
        .unwrap_or_else(|| app.config().identifier.clone())
}

#[cfg(target_os = "windows")]
mod platform {
    use super::*;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
    // HKEY 在 Registry 模块（Foundation 没有）；RegCreateKeyExW 被 Win32_Security
    // feature 门控（windows 0.62 note：found an item that was configured out）
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
        RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE,
        REG_OPTION_NON_VOLATILE, REG_SZ,
    };

    const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

    /// Run 键值数据：可执行段加引号
    fn run_value(exe: &str) -> String {
        format!("\"{exe}\"")
    }

    /// UTF-16LE + NUL 结尾（REG_SZ 要求）
    fn reg_sz_bytes(s: &str) -> Vec<u8> {
        s.encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect()
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    pub fn is_enabled(app: &tauri::AppHandle) -> Result<bool, String> {
        let (key, name) = (wide(RUN_KEY), wide(&app_name(app)));
        let mut hkey = HKEY::default();
        // SAFETY: 入参均为有效的以 NUL 结尾宽串
        let r = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR::from_raw(key.as_ptr()),
                None,
                KEY_QUERY_VALUE,
                &mut hkey,
            )
        };
        if r == ERROR_FILE_NOT_FOUND {
            return Ok(false); // Run 键尚不存在 = 没有任何登录项
        }
        r.ok().map_err(|e| format!("读取启动项失败：{e}"))?;
        // lpdata/lpcbdata 传空 = 只查值是否存在
        let exists = unsafe {
            let found = RegQueryValueExW(
                hkey,
                PCWSTR::from_raw(name.as_ptr()),
                None,
                None,
                None,
                None,
            )
            .is_ok();
            let _ = RegCloseKey(hkey);
            found
        };
        Ok(exists)
    }

    pub fn enable(_app: &tauri::AppHandle, exe: &str) -> Result<(), String> {
        let (key, name) = (wide(RUN_KEY), wide(&app_name(_app)));
        let data = reg_sz_bytes(&run_value(exe));
        let mut hkey = HKEY::default();
        // SAFETY: 同上；RegCreateKeyExW 打开或创建 Run 键（HKCU 下不需要管理员）
        unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR::from_raw(key.as_ptr()),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut hkey,
                None,
            )
            .ok()
            .map_err(|e| format!("打开启动项注册表键失败：{e}"))?;
            let r = RegSetValueExW(
                hkey,
                PCWSTR::from_raw(name.as_ptr()),
                None,
                REG_SZ,
                Some(&data),
            );
            let _ = RegCloseKey(hkey);
            r.ok().map_err(|e| format!("写入启动项失败：{e}"))
        }
    }

    pub fn disable(_app: &tauri::AppHandle) -> Result<(), String> {
        let (key, name) = (wide(RUN_KEY), wide(&app_name(_app)));
        let mut hkey = HKEY::default();
        // SAFETY: 同上
        unsafe {
            let r = RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR::from_raw(key.as_ptr()),
                None,
                KEY_SET_VALUE,
                &mut hkey,
            );
            if r == ERROR_FILE_NOT_FOUND {
                return Ok(()); // 幂等：没有登记项即视为已关
            }
            r.ok().map_err(|e| format!("读取启动项失败：{e}"))?;
            let r = RegDeleteValueW(hkey, PCWSTR::from_raw(name.as_ptr()));
            let _ = RegCloseKey(hkey);
            // 值已不存在也当作成功（幂等）
            if r == ERROR_FILE_NOT_FOUND {
                return Ok(());
            }
            r.ok().map_err(|e| format!("删除启动项失败：{e}"))
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn run_value_quotes_exe_path() {
            assert_eq!(
                run_value(r"C:\Apps\BaobaoChat.exe"),
                r#""C:\Apps\BaobaoChat.exe""#
            );
        }

        #[test]
        fn reg_sz_is_utf16le_with_nul_terminator() {
            // 「A中」→ 0x0041 0x4E2D + NUL，小端
            assert_eq!(reg_sz_bytes("A中"), vec![0x41, 0, 0x2D, 0x4E, 0, 0]);
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use std::path::PathBuf;

    fn plist_path(app: &tauri::AppHandle) -> Result<PathBuf, String> {
        let home = app
            .path()
            .home_dir()
            .map_err(|e| format!("无法定位用户主目录：{e}"))?;
        Ok(home
            .join("Library")
            .join("LaunchAgents")
            .join(format!("{}.plist", app.config().identifier)))
    }

    /// XML 文本转义（路径含 & < > 时 plist 才合法）
    fn xml_escape(s: &str) -> String {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    }

    /// LaunchAgent plist 正文
    fn launch_agent(label: &str, exe: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{label}</string>
	<key>ProgramArguments</key>
	<array>
		<string>{exe}</string>
	</array>
	<key>RunAtLoad</key>
	<true/>
	<key>LimitLoadToSessionType</key>
	<string>Aqua</string>
</dict>
</plist>
"#,
            label = xml_escape(label),
            exe = xml_escape(exe),
        )
    }

    pub fn is_enabled(app: &tauri::AppHandle) -> Result<bool, String> {
        Ok(plist_path(app)?.is_file())
    }

    /// 写 LaunchAgent（`path` 由 plist_path 解析；抽成参数便于单测走临时目录）
    fn write_agent(path: &std::path::Path, label: &str, exe: &str) -> Result<(), String> {
        let dir = path.parent().ok_or("LaunchAgents 路径非法")?;
        std::fs::create_dir_all(dir).map_err(|e| format!("创建 LaunchAgents 目录失败：{e}"))?;
        let body = launch_agent(label, exe);
        std::fs::write(path, body).map_err(|e| format!("写入启动项失败：{e}"))
    }

    /// 删 LaunchAgent（幂等：本就不存在即视为已关）
    fn remove_agent(path: &std::path::Path) -> Result<(), String> {
        match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("删除启动项失败：{e}")),
        }
    }

    pub fn enable(app: &tauri::AppHandle, exe: &str) -> Result<(), String> {
        write_agent(&plist_path(app)?, &app.config().identifier, exe)
    }

    pub fn disable(app: &tauri::AppHandle) -> Result<(), String> {
        remove_agent(&plist_path(app)?)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn launch_agent_runs_exe_at_login_in_gui_session_only() {
            let body = launch_agent(
                "com.baobaochat.client",
                "/Applications/BaobaoChat.app/Contents/MacOS/BaobaoChat",
            );
            assert!(body.contains("<key>Label</key>\n\t<string>com.baobaochat.client</string>"));
            assert!(body.contains(
                "<string>/Applications/BaobaoChat.app/Contents/MacOS/BaobaoChat</string>"
            ));
            assert!(body.contains("<key>RunAtLoad</key>\n\t<true/>"));
            assert!(body.contains("<string>Aqua</string>"));
            // 不设 KeepAlive：退出应用后 launchd 不得再拉起
            assert!(!body.contains("KeepAlive"));
        }

        #[test]
        fn launch_agent_escapes_xml_specials_in_path() {
            let body = launch_agent("x.y", "/Users/a/R&D/<app>/Bin");
            assert!(body.contains("<string>/Users/a/R&amp;D/&lt;app&gt;/Bin</string>"));
        }

        /// 真实文件系统往返（临时目录当 LaunchAgents 目录）：写入 → 文件在且内容正确 →
        /// 删除 → 文件不在；删除幂等（本就不存在不报错）
        #[test]
        fn write_remove_roundtrip_on_real_filesystem() {
            let tmp =
                std::env::temp_dir().join(format!("bbc-autostart-test-{}", std::process::id()));
            let path = tmp.join("Library/LaunchAgents/com.baobaochat.client.plist");
            let exe = "/Applications/BaobaoChat.app/Contents/MacOS/BaobaoChat";

            remove_agent(&path).unwrap(); // 不存在也成功
            write_agent(&path, "com.baobaochat.client", exe).unwrap(); // 连目录一起建
            let body = std::fs::read_to_string(&path).unwrap();
            assert!(body.contains("<key>Label</key>\n\t<string>com.baobaochat.client</string>"));
            assert!(body.contains(&format!("<string>{exe}</string>")));

            remove_agent(&path).unwrap();
            assert!(!path.exists());
            let _ = std::fs::remove_dir_all(&tmp);
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::*;
    use std::path::PathBuf;

    fn desktop_path(app: &tauri::AppHandle) -> Result<PathBuf, String> {
        let dir = app
            .path()
            .config_dir()
            .map_err(|e| format!("无法定位用户配置目录：{e}"))?
            .join("autostart");
        Ok(dir.join(format!("{}.desktop", app.config().identifier)))
    }

    /// XDG Desktop Entry 的 Exec 值：整体加双引号，串内保留字符按规范反斜杠转义
    fn exec_arg(path: &str) -> String {
        let mut out = String::from("\"");
        for c in path.chars() {
            if matches!(c, '\\' | '"' | '`' | '$') {
                out.push('\\');
            }
            out.push(c);
        }
        out.push('"');
        out
    }

    /// XDG autostart 桌面项正文（Icon=主二进制名，与 tauri bundler deb 包登记的图标名一致）
    fn desktop_entry(name: &str, exec: &str) -> String {
        format!(
            "[Desktop Entry]\n\
             Type=Application\n\
             Version=1.0\n\
             Name={name}\n\
             Exec={exec}\n\
             Icon={icon}\n\
             Terminal=false\n",
            exec = exec_arg(exec),
            icon = env!("CARGO_PKG_NAME"),
        )
    }

    pub fn is_enabled(app: &tauri::AppHandle) -> Result<bool, String> {
        Ok(desktop_path(app)?.is_file())
    }

    /// 写 desktop 项（`path` 由 desktop_path 解析；抽成参数便于单测走临时目录）
    fn write_entry(path: &std::path::Path, name: &str, exe: &str) -> Result<(), String> {
        let dir = path.parent().ok_or("autostart 路径非法")?;
        std::fs::create_dir_all(dir).map_err(|e| format!("创建 autostart 目录失败：{e}"))?;
        let body = desktop_entry(name, exe);
        std::fs::write(path, body).map_err(|e| format!("写入启动项失败：{e}"))
    }

    /// 删 desktop 项（幂等：本就不存在即视为已关）
    fn remove_entry(path: &std::path::Path) -> Result<(), String> {
        match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("删除启动项失败：{e}")),
        }
    }

    pub fn enable(app: &tauri::AppHandle, exe: &str) -> Result<(), String> {
        write_entry(&desktop_path(app)?, &app_name(app), exe)
    }

    pub fn disable(app: &tauri::AppHandle) -> Result<(), String> {
        remove_entry(&desktop_path(app)?)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn desktop_entry_quotes_exec_and_escapes_reserved_chars() {
            let body = desktop_entry("BaobaoChat", "/home/u/My $Apps/BaobaoChat.AppImage");
            assert!(body.contains("Name=BaobaoChat\n"));
            assert!(body.contains("Exec=\"/home/u/My \\$Apps/BaobaoChat.AppImage\"\n"));
            assert!(body.starts_with("[Desktop Entry]\nType=Application\n"));
        }

        /// 真实文件系统往返（临时目录当 autostart 目录）：写入 → 文件在且内容正确 →
        /// 删除 → 文件不在；删除幂等（本就不存在不报错）
        #[test]
        fn write_remove_roundtrip_on_real_filesystem() {
            let tmp =
                std::env::temp_dir().join(format!("bbc-autostart-test-{}", std::process::id()));
            let path = tmp.join("autostart/com.baobaochat.client.desktop");

            remove_entry(&path).unwrap(); // 不存在也成功
            write_entry(&path, "BaobaoChat", "/home/u/BaobaoChat.AppImage").unwrap(); // 连目录一起建
            let body = std::fs::read_to_string(&path).unwrap();
            assert!(body.contains("Exec=\"/home/u/BaobaoChat.AppImage\"\n"));

            remove_entry(&path).unwrap();
            assert!(!path.exists());
            let _ = std::fs::remove_dir_all(&tmp);
        }
    }
}
