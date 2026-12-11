//! 截图（2026-12-09 IM 截图·粘贴）：全局快捷键唤醒 → 全屏透明覆盖窗选区/标注 →
//! 成品写系统剪贴板 → 聊天输入框直接粘贴。
//!
//! 壳侧只做「系统能力」那一段，选区/形状/文字/拖动等交互全在前端覆盖窗里：
//! - **全局快捷键**（tauri-plugin-global-shortcut）：应用在后台也要能唤醒。键位存
//!   `{appData}/shortcut.json`，默认 `Ctrl+Alt+A`（用户拍板；避开微信 ⌥⌘A、QQ ⌃⌘A）。
//!   同一组合全系统只能一个进程注册成功——注册失败不阻断启动，只告警；设置页可改键。
//! - **`shot_start`**：主窗先隐（否则自己会出现在截图里）→ 抓鼠标所在显示器全屏像素 →
//!   临时目录存 PNG → 建覆盖窗（透明、置顶、全屏、无装饰、铺该屏）→ 信息存进会话；
//!   覆盖窗挂载后 `shot_info` 取图路径与屏参开始交互。
//! - **`shot_finish`**：前端把成品（选区+标注合成图，canvas 导出 PNG base64）交回 → 写
//!   系统剪贴板（arboard；WKWebView 的 navigator.clipboard.write 对 image/png 不稳且要求
//!   页面在前台——截图确认时覆盖窗随即销毁）→ 关覆盖窗 + 主窗回来 → emit `shot://done`
//!   给主窗（输入框插卡用，不自动发送；成品字节随事件带上）。
//! - **`shot_cancel`**：Esc 退出，关覆盖窗不写剪贴板，主窗回来。
//! - **`shot_set_hotkey`**：改键（校验能解析 + 能注册；注册失败回滚到旧键）。
//!   `shot_reset_hotkey`：重置回默认键位（同一条链路）。
//!
//! macOS 屏幕录制权限：首次抓屏系统弹授权框（TCC），拒绝时抓屏得黑屏/空图——返回
//! 明确错误文案让前端提示「系统设置 → 隐私与安全性 → 屏幕录制」。
//!
//! 坐标口径：覆盖窗与显示器同尺寸（物理像素铺满），前端按 CSS 像素交互；成品由前端
//! canvas 合成（物理像素），壳只做剪贴板写入，不再二次裁切。多屏只抓鼠标所在屏（覆盖窗
//! 也只铺那一屏），跨屏选区不做（与微信/QQ 行为一致）。

use std::path::PathBuf;
use std::sync::Mutex;

use arboard::{Clipboard, ImageData};
use base64::Engine;
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut};

const WIN_LABEL: &str = "screenshot";
const EVENT_DONE: &str = "shot://done";
/** 覆盖窗前端入口（与主窗同 devUrl/frontDist，hash 路由区分；见 main.tsx 的 /__shot 分流） */
pub const SHOT_ROUTE: &str = "index.html#/__shot";

/// 默认截图快捷键（用户拍板 2026-12-09）：避开微信 ⌥⌘A / QQ ⌃⌘A
pub const DEFAULT_HOTKEY: &str = "Ctrl+Alt+A";

/// 快捷键持久化 `{appData}/shortcut.json`
fn pref_path(app: &AppHandle) -> std::path::PathBuf {
    app.path()
        .app_data_dir()
        .unwrap_or_else(|_| std::env::temp_dir())
        .join("shortcut.json")
}

/// 读已保存键位（无文件/解析失败回落默认）
pub fn load_hotkey(app: &AppHandle) -> String {
    load_hotkey_from(&pref_path(app))
}

fn load_hotkey_from(path: &std::path::Path) -> String {
    let saved = std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| {
            v.get("screenshot")
                .and_then(|x| x.as_str())
                .map(String::from)
        });
    saved.unwrap_or_else(|| DEFAULT_HOTKEY.to_string())
}

fn save_hotkey(app: &AppHandle, hotkey: &str) -> Result<(), String> {
    let p = pref_path(app);
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("创建配置目录失败：{e}"))?;
    }
    let json = serde_json::json!({ "screenshot": hotkey });
    std::fs::write(p, json.to_string()).map_err(|e| format!("写入快捷键配置失败：{e}"))
}

/// 解析键位串（`Ctrl+Alt+A` 形式；接受 Code/Modifiers 的名称：Ctrl/Shift/Alt/Super/
/// Command/KeyA/Digit1/F1…；修饰键在前、末段是主键）
fn parse_hotkey(s: &str) -> Result<Shortcut, String> {
    s.trim()
        .parse::<Shortcut>()
        .map_err(|_| format!("无法识别的快捷键「{s}」（形如 Ctrl+Alt+A）"))
}

/// 启动期注册当前键位（注册失败只告警——典型原因是组合已被其它应用占用）
pub fn register_hotkey(app: &AppHandle) {
    let hotkey = load_hotkey(app);
    match parse_hotkey(&hotkey) {
        Ok(sc) => {
            if let Err(e) = app.global_shortcut().register(sc) {
                crate::hlog!(
                    "[bbc-shot] 截图快捷键 {hotkey} 注册失败：{e}（可能已被其它应用占用）"
                );
            }
        }
        Err(e) => crate::hlog!("[bbc-shot] {e}，截图快捷键未注册"),
    }
}

/// 主窗广播（主窗不在前台也照发；前端挂载后 listen）
fn emit_main(app: &AppHandle, payload: serde_json::Value) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.emit(EVENT_DONE, payload);
    }
}

/// 本轮截图会话（覆盖窗前端经 shot_info 取；start 覆盖、finish/cancel 清空）
static SESSION: Mutex<Option<serde_json::Value>> = Mutex::new(None);
/// 成品字节累积（shot_chunk 按序追加；shot_finish 取走清空）。成品 PNG 在 Retina 4K 下
/// 30-60MB base64，一次 invoke 走 WKWebView postMessage 这么大的字符串会被静默丢弃
/// （表现为「点完成没反应」），分块 512KB 送
static CHUNKS: Mutex<Vec<u8>> = Mutex::new(Vec::new());

fn with_session<R>(f: impl FnOnce(&mut Option<serde_json::Value>) -> R) -> R {
    let mut guard = SESSION.lock().unwrap_or_else(|p| p.into_inner());
    f(&mut guard)
}

/// 抓鼠标所在显示器 → 临时 PNG → 开覆盖窗；连按快捷键时先关旧窗再重开（不叠窗）。
/// 主窗先隐（微信/QQ 同款：否则自己会出现在截图里），覆盖窗关掉时再 show 回来
/// （见 shot_cancel / shot_finish 的 close_overlay）。async 命令：抓屏 50-200ms 不占主线程
#[tauri::command(async)]
pub fn shot_start(app: AppHandle) -> Result<serde_json::Value, String> {
    if let Some(w) = app.get_webview_window(WIN_LABEL) {
        let _ = w.close();
    }
    // 上一轮残留（覆盖窗被系统直接关掉、没走 finish/cancel）的临时图顺手清掉
    if let Some(f) = with_session(|s| s.take()) {
        if let Some(f) = f.get("full").and_then(|x| x.as_str()) {
            let _ = std::fs::remove_file(f);
        }
    }
    // 主窗先隐（微信/QQ 同款：否则自己会出现在截图里）。只隐到抓屏结束——抓完立即
    // show 回来（覆盖窗 always_on_top 盖在它上面）：若一直隐着，本应用因无可见窗口被
    // 系统切到后台，覆盖窗拿不到键盘焦点（Esc 失效），用户看到的就是「整个桌面被一块
    // 色块盖住、退不出去」
    let main_win = app.get_webview_window("main");
    if let Some(main) = &main_win {
        let _ = main.hide();
        // 给合成器时间把窗口撤下（macOS/Windows 都实测需要；少了会拍到半透明残影）
        std::thread::sleep(std::time::Duration::from_millis(180));
    }
    // 抓鼠标所在屏（多屏各屏独立）。两平台 xcap 口径不同：
    // - macOS：x/y/width/height 是 CGDisplayBounds 的**逻辑点**，capture_image 出**物理**像素
    //   （Retina 2×）——显示器矩形原样就是逻辑坐标，只有图像尺寸要除 scale；
    // - Windows：DEVMODE 的**物理**像素——矩形要除 scale 才是逻辑
    // Tauri cursor_position 两平台都是「逻辑 × 主屏 scale」的物理值，统一除主屏 scale
    let cur = app
        .cursor_position()
        .map_err(|e| format!("读取鼠标位置失败：{e}"))?;
    let mons = xcap::Monitor::all().map_err(|e| format!("枚举显示器失败：{e}"))?;
    let primary_sf = app
        .primary_monitor()
        .ok()
        .flatten()
        .map(|m| m.scale_factor())
        .filter(|s| *s > 0.0)
        .unwrap_or(1.0);
    let (cur_x, cur_y) = (cur.x / primary_sf, cur.y / primary_sf);
    // (monitor, 逻辑 x, 逻辑 y, 逻辑 w, 逻辑 h)
    let mut picked: Option<(xcap::Monitor, f64, f64, f64, f64)> = None;
    for m in mons {
        let (Ok(x), Ok(y), Ok(w), Ok(h), Ok(sf)) =
            (m.x(), m.y(), m.width(), m.height(), m.scale_factor())
        else {
            continue;
        };
        let sf = if cfg!(target_os = "macos") {
            1.0
        } else {
            sf as f64
        };
        let (lx, ly) = (x as f64 / sf, y as f64 / sf);
        let (lw, lh) = (w as f64 / sf, h as f64 / sf);
        if cur_x >= lx && cur_x < lx + lw && cur_y >= ly && cur_y < ly + lh {
            picked = Some((m, lx, ly, lw, lh));
            break;
        }
    }
    // 抓屏（主窗此刻是隐着的）
    let captured = capture_screen(picked);
    // 抓完立即把主窗放回来：保持本应用在前台，覆盖窗才能拿到键盘焦点（Esc/双击）
    if let Some(main) = &main_win {
        let _ = main.show();
    }
    match captured {
        Ok(info) => {
            // 开覆盖窗（always_on_top，盖在刚 show 回来的主窗上面）；失败只报错，主窗已在
            open_overlay(&app, info)
        }
        Err(e) => Err(e),
    }
}

/// 本轮截图信息（抓屏产物 + 屏参；open_overlay 存进会话）
struct Captured {
    full: PathBuf,
    logical_w: f64,
    logical_h: f64,
    scale: f64,
    px_w: u32,
    px_h: u32,
    mon_x: f64,
    mon_y: f64,
}

/// 抓鼠标所在屏 → 临时 PNG（不碰窗口；shot_start 在抓屏前后自己管主窗显隐）
fn capture_screen(picked: Option<(xcap::Monitor, f64, f64, f64, f64)>) -> Result<Captured, String> {
    let (mon, mon_x, mon_y, logical_w, logical_h) = picked.ok_or("无法定位鼠标所在的显示器")?;
    // macOS 屏幕录制权限：**不用 CGPreflightScreenCaptureAccess 做闸门**——对 ad-hoc 签名
    // app 它恒返回 false（tccd 按 cdhash 记、换包即失效，无证书无法让它变 true），但用户在
    // 系统设置里开了开关后 CGWindowListCreateImage 实际能抓到完整画面（2026-12-11 探针实测：
    // preflight=false 且抓到 2880×1800 真实桌面）。只在首次抓屏时主动 request 一次触发授权
    // 弹框（之后不再弹），授权与否以抓屏结果判（全黑/纯色=未授权）
    #[cfg(target_os = "macos")]
    {
        let access = core_graphics::access::ScreenCaptureAccess::default();
        if !access.preflight() {
            static REQUESTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !REQUESTED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                access.request();
            }
        }
    }
    // 物理像素抓屏；macOS 未授权屏幕录制时这里得黑图/报错
    let img = mon.capture_image().map_err(|e| {
        format!("抓屏失败：{e}（macOS 请到「系统设置 → 隐私与安全性 → 屏幕录制」允许本应用）")
    })?;
    // 落临时 PNG：覆盖窗前端经 asset 协议读（convertFileSrc 走 tauri.localhost，大图
    // 不经 IPC base64——4K 屏一张 30MB+ 的 base64 会把 WebView 卡死）
    let dir = std::env::temp_dir().join("baobaochat-shot");
    std::fs::create_dir_all(&dir).map_err(|e| format!("临时目录创建失败：{e}"))?;
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default();
    let full = dir.join(format!("full-{ts}.png"));
    img.save(&full).map_err(|e| format!("截图落盘失败：{e}"))?;
    let (px_w, px_h) = (img.width(), img.height());
    // 授权与否以抓屏结果判（预检对 ad-hoc 签名 app 不可信）：macOS 未授权时
    // CGWindowListCreateImage 给的是纯黑/纯色图（没有窗口内容）。采样网格统计不同颜色数，
    // 少于 8 种视为未授权——真实桌面不可能只有几种颜色
    #[cfg(target_os = "macos")]
    {
        let mut colors = std::collections::HashSet::new();
        let step_x = (px_w as usize / 24).max(1);
        let step_y = (px_h as usize / 24).max(1);
        for y in (0..px_h as usize).step_by(step_y) {
            for x in (0..px_w as usize).step_by(step_x) {
                colors.insert(img.get_pixel(x as u32, y as u32).0);
            }
        }
        if colors.len() < 8 {
            let _ = std::fs::remove_file(&full);
            return Err(
                "未获得屏幕录制权限（抓到的是纯色画面）：请在「系统设置 → 隐私与安全性 → 屏幕录制」开启 BaobaoChat，并完全退出 app（⌘Q）后重开".into(),
            );
        }
    }
    // 覆盖窗逻辑尺寸 = 显示器逻辑尺寸；scale = 物理/逻辑（前端成品合成用）
    Ok(Captured {
        full,
        logical_w,
        logical_h,
        scale: px_w as f64 / logical_w,
        px_w,
        px_h,
        mon_x,
        mon_y,
    })
}

/// 开覆盖窗（透明 + 置顶 + 无装饰 + 铺鼠标所在屏）并把信息存进会话；开窗失败清临时图
fn open_overlay(app: &AppHandle, c: Captured) -> Result<serde_json::Value, String> {
    let win = WebviewWindowBuilder::new(app, WIN_LABEL, WebviewUrl::App(SHOT_ROUTE.into()))
        .title("BaobaoChat 截图")
        .decorations(false)
        .transparent(true)
        .always_on_top(true)
        // 全屏 Space 之上也能盖（否则用户在别的应用全屏时按快捷键，覆盖窗落到另一个
        // Space，看起来像「桌面被切走/什么都没发生」）
        .visible_on_all_workspaces(true)
        .resizable(false)
        .skip_taskbar(true)
        .position(c.mon_x, c.mon_y)
        .inner_size(c.logical_w, c.logical_h)
        .build();
    let win = match win {
        Ok(w) => w,
        Err(e) => {
            let _ = std::fs::remove_file(&c.full);
            return Err(format!("截图窗口创建失败：{e}"));
        }
    };
    // 覆盖窗自身读全屏图：asset scope 授权（只放这一张临时图）。
    // 路径先 canonicalize：macOS 的 temp_dir 是 /var/folders/…（符号链接到 /private/var/…），
    // asset 协议校验 scope 时会解析真实路径——授权用未解析路径就对不上，图片 403 加载失败
    // （表现为「拖动前只见桌面、拖动后才有暗罩」——底图从来没显示出来）
    let full = std::fs::canonicalize(&c.full).unwrap_or_else(|_| c.full.clone());
    let _ = win.asset_protocol_scope().allow_file(&full);
    let _ = win.set_focus();
    // 文件存在性与大小随会话下发（覆盖窗显示状态角标——真机排错用：底图 403/404 时
    // 角标直接写出 HTTP 码，不用猜）
    let file_ok = full.is_file();
    let file_len = std::fs::metadata(&full).map(|m| m.len()).unwrap_or(0);
    let info = serde_json::json!({
        "full": full.to_string_lossy(),
        "width": c.logical_w,
        "height": c.logical_h,
        "scale": c.scale,
        "pxWidth": c.px_w,
        "pxHeight": c.px_h,
        "fileOk": file_ok,
        "fileLen": file_len,
    });
    with_session(|s| *s = Some(info.clone()));
    Ok(info)
}

/// 覆盖窗前端取本轮截图信息（全屏图路径 + 屏参）；无会话=直接关窗
#[tauri::command]
pub fn shot_info(window: tauri::WebviewWindow) -> Result<serde_json::Value, String> {
    with_session(|s| s.clone()).ok_or_else(|| {
        let _ = window.close();
        "截图会话不存在".to_string()
    })
}

/// 关覆盖窗 + 清临时图 + 主窗回来（finish/cancel 共用尾段）
fn close_overlay(app: &AppHandle, window: &tauri::WebviewWindow) {
    CHUNKS.lock().unwrap_or_else(|p| p.into_inner()).clear();
    // 临时全屏图随会话清掉（4K 屏一张 30MB+，不清会越积越多）
    let full = with_session(|s| s.take())
        .and_then(|v| v.get("full").and_then(|f| f.as_str()).map(String::from));
    if let Some(f) = full {
        let _ = std::fs::remove_file(f);
    }
    let _ = window.close();
    if let Some(main) = app.get_webview_window("main") {
        let _ = main.show();
        let _ = main.set_focus();
    }
}

/// 退出截图（Esc）：关覆盖窗、不写剪贴板
#[tauri::command]
pub fn shot_cancel(app: AppHandle, window: tauri::WebviewWindow) -> Result<(), String> {
    close_overlay(&app, &window);
    Ok(())
}

/// 成品分块（前端按序 await 调用，天然有序；512KB/块）
#[tauri::command(async)]
pub fn shot_chunk(data_base64: String) -> Result<usize, String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data_base64.as_bytes())
        .map_err(|e| format!("截图分块解码失败：{e}"))?;
    let mut buf = CHUNKS.lock().unwrap_or_else(|p| p.into_inner());
    buf.extend_from_slice(&bytes);
    Ok(buf.len())
}

/// 完成截图：累积的成品 PNG 写系统剪贴板 → 落用户工作空间 inbox/ → 关覆盖窗 → 广播
/// `shot://done` 给主窗（只带路径+尺寸——成品字节不再走 IPC，主窗经 readPathFiles 读文件
/// 插卡，与拖入本机文件同链路）
#[tauri::command(async)]
pub fn shot_finish(app: AppHandle, window: tauri::WebviewWindow) -> Result<(), String> {
    let bytes = std::mem::take(&mut *CHUNKS.lock().unwrap_or_else(|p| p.into_inner()));
    if bytes.is_empty() {
        return Err("截图数据为空".into());
    }
    let img = decode_png_rgba(&bytes)?;
    let (w, h) = (img.width, img.height);
    let mut cb = Clipboard::new().map_err(|e| format!("打开系统剪贴板失败：{e}"))?;
    cb.set_image(img)
        .map_err(|e| format!("写入系统剪贴板失败：{e}"))?;
    // 落盘到用户工作空间 inbox/（与粘贴图同目录；主窗据此读文件插卡，机器人模式也走同
    // 一路径）。落盘失败**不阻断**：剪贴板已写成功，主窗只是没法自动插卡（用户自己粘即可）
    let path = app
        .try_state::<crate::agent_bridge::AgentHost>()
        .and_then(|host| {
            let inbox = host.user_workspace().ok()?.join("inbox");
            std::fs::create_dir_all(&inbox).ok()?;
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or_default();
            let p = inbox.join(format!("shot-{ts}.png"));
            std::fs::write(&p, &bytes).ok()?;
            Some(p.to_string_lossy().to_string())
        });
    close_overlay(&app, &window);
    emit_main(
        &app,
        serde_json::json!({ "type": "done", "path": path, "width": w, "height": h }),
    );
    Ok(())
}

/// PNG 字节 → arboard ImageData（'static：像素所有权移交，不借 buffer）
fn decode_png_rgba(bytes: &[u8]) -> Result<ImageData<'static>, String> {
    let img = image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
        .map_err(|e| format!("截图 PNG 解码失败：{e}"))?
        .into_rgba8();
    let (w, h) = img.dimensions();
    Ok(ImageData {
        width: w as usize,
        height: h as usize,
        bytes: std::borrow::Cow::Owned(img.into_raw()),
    })
}

/// 读当前键位（设置页展示）
#[tauri::command]
pub fn shot_get_hotkey(app: AppHandle) -> String {
    load_hotkey(&app)
}

/// 改键：校验能解析 → 解绑旧键 → 注册新键（失败回滚旧键并报错）→ 持久化
#[tauri::command]
pub fn shot_set_hotkey(app: AppHandle, hotkey: String) -> Result<String, String> {
    let sc = parse_hotkey(&hotkey)?;
    let old = load_hotkey(&app);
    if old == hotkey {
        return Ok(hotkey);
    }
    // 先解绑旧键：新键若与旧键同修饰（Ctrl+Alt+A → Ctrl+Alt+S）注册会撞
    let old_sc = parse_hotkey(&old).ok();
    if let Some(o) = old_sc {
        let _ = app.global_shortcut().unregister(o);
    }
    match app.global_shortcut().register(sc) {
        Ok(()) => {
            save_hotkey(&app, &hotkey)?;
            Ok(hotkey)
        }
        Err(e) => {
            // 回滚：把旧键挂回去，用户手上至少还有一个能用的键
            if let Some(o) = old_sc {
                let _ = app.global_shortcut().register(o);
            }
            Err(format!(
                "快捷键 {hotkey} 注册失败（可能已被其它应用占用）：{e}"
            ))
        }
    }
}

/// 重置回默认键位（已注册当前键且当前键≠默认才走注册；失败回滚旧键并报错）
#[tauri::command]
pub fn shot_reset_hotkey(app: AppHandle) -> Result<String, String> {
    let old = load_hotkey(&app);
    if old == DEFAULT_HOTKEY {
        return Ok(old);
    }
    let old_sc = parse_hotkey(&old).ok();
    let default_sc = parse_hotkey(DEFAULT_HOTKEY)?;
    match app.global_shortcut().register(default_sc) {
        Ok(()) => {
            if let Some(o) = old_sc {
                let _ = app.global_shortcut().unregister(o);
            }
            save_hotkey(&app, DEFAULT_HOTKEY)?;
            Ok(DEFAULT_HOTKEY.to_string())
        }
        Err(e) => Err(format!(
            "默认快捷键 {DEFAULT_HOTKEY} 注册失败（可能已被其它应用占用）：{e}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 默认键位必须能解析（tauri-plugin-global-shortcut 的 serde 名：Ctrl/Alt/Shift/Super）
    #[test]
    fn 默认截图快捷键可解析() {
        let sc = parse_hotkey(DEFAULT_HOTKEY).expect("默认键位必须合法");
        // 回读形态与输入一致（Shortcut Display/Debug 不保证格式，只验 to_string 可再解析）
        let again: Shortcut = sc.to_string().parse().expect("to_string 可再解析");
        assert_eq!(sc, again);
    }

    /// 设置页录制的键位串形态（前端 hotkeyFromEvent 产出）都要能解析：修饰键 + KeyX/Digit/Fn
    #[test]
    fn 前端录制键位形态可解析() {
        for k in [
            "Ctrl+Alt+A",
            "Alt+Shift+A",
            "Ctrl+Shift+KeyS",
            "Super+Shift+Digit4",
            "Ctrl+Alt+F1",
            "Alt+KeyZ",
        ] {
            assert!(parse_hotkey(k).is_ok(), "应能解析：{k}");
        }
        // 非法：只有修饰键 / 空串 / 不认识的键名
        for k in ["", "Ctrl+Alt", "Ctrl+Foo"] {
            assert!(parse_hotkey(k).is_err(), "应拒绝：{k}");
        }
    }

    /// 快捷键文件读写往返；无文件回落默认；坏 JSON 也回落默认（不因一行坏配置丢键位）
    #[test]
    fn 快捷键持久化往返与回落() {
        let dir = std::env::temp_dir().join(format!("bbc-shot-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("shortcut.json");
        // 无文件 → 默认
        assert_eq!(load_hotkey_from(&p), DEFAULT_HOTKEY);
        std::fs::write(
            &p,
            serde_json::json!({ "screenshot": "Alt+Shift+KeyQ" }).to_string(),
        )
        .unwrap();
        assert_eq!(load_hotkey_from(&p), "Alt+Shift+KeyQ");
        // 坏 JSON → 回落默认（不因一行坏配置丢键位）
        std::fs::write(&p, "{not json").unwrap();
        assert_eq!(load_hotkey_from(&p), DEFAULT_HOTKEY);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
