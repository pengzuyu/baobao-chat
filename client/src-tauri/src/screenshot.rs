//! 截图（2026-12-09 IM 截图·粘贴）：全局快捷键唤醒 → 全屏透明覆盖窗选区/标注 →
//! 成品写系统剪贴板 → 聊天输入框直接粘贴。
//!
//! 壳侧只做「系统能力」那一段，选区/形状/文字/拖动等交互全在前端覆盖窗里：
//! - **全局快捷键**（tauri-plugin-global-shortcut）：应用在后台也要能唤醒。键位存
//!   `{appData}/shortcut.json`，默认 `Ctrl+Alt+A`（用户拍板；避开微信 ⌥⌘A、QQ ⌃⌘A）。
//!   同一组合全系统只能一个进程注册成功——注册失败不阻断启动，只告警；设置页可改键。
//! - **`shot_start`**：按「截图时隐藏本应用」偏好（同文件 `hideApp`，默认关）决定主窗去留——
//!   关：主窗原样留在画面里，截图能截到本应用界面（微信/QQ/系统截图同款）；开：主窗从屏幕
//!   采集中**排除但不隐藏**（Windows SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE) /
//!   macOS NSWindowSharingNone；失败回落 hide→抓屏→show）→ 抓鼠标所在显示器全屏像素 →
//!   临时目录存 PNG（覆盖窗显示用；像素本体留内存供合成）→ 建覆盖窗（透明、置顶、全屏、
//!   无装饰、铺该屏）→ 信息存进会话；
//!   覆盖窗挂载后 `shot_info` 取图路径与屏参开始交互。
//! - **`shot_finish`**：前端只交回选区（CSS 像素）与**标注层**（透明 PNG，只含矢量标注、
//!   不含底图），成品由壳侧合成：内存里的原截图按 scale 裁切 → 叠标注层 → 写系统剪贴板
//!   （arboard；WKWebView 的 navigator.clipboard.write 对 image/png 不稳且要求页面在前台
//!   ——截图确认时覆盖窗随即销毁，走 Rust 侧更可靠）→ 落 inbox/ → 关覆盖窗 + 主窗回来 →
//!   emit `shot://done` 给主窗（输入框插卡用，不自动发送）。
//!   **底图不能进 webview canvas**：底图经 asset 协议加载（Windows `http://asset.localhost`、
//!   macOS `asset://localhost`）与页面不同源，画进 canvas 即被污染，toDataURL/toBlob 必抛
//!   （Chromium「Tainted canvases may not be exported」/ WebKit「The operation is insecure」
//!   ——2026-12-28 两端真机同报）。标注层 canvas 不画底图，不会被污染。
//! - **`shot_cancel`**：Esc 退出，关覆盖窗不写剪贴板，主窗回来。
//! - **`shot_set_hotkey`**：改键（校验能解析 + 能注册；注册失败回滚到旧键）。
//!   `shot_reset_hotkey`：重置回默认键位（同一条链路）。
//!
//! macOS 屏幕录制权限：首次抓屏系统弹授权框（TCC），拒绝时抓屏得黑屏/空图——返回
//! 明确错误文案让前端提示「系统设置 → 隐私与安全性 → 屏幕录制」。
//!
//! 坐标口径：覆盖窗与显示器同尺寸（物理像素铺满），前端按 CSS 像素交互；shot_finish
//! 收 CSS 像素选区，壳按 scale 换算物理像素裁切（源矩形 clamp 到图边界，差 ≤1px 时
//! 缩放到选区尺寸——与前端原 drawImage 口径一致）。多屏只抓鼠标所在屏（覆盖窗也只铺
//! 那一屏），跨屏选区不做（与微信/QQ 行为一致）。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use arboard::{Clipboard, ImageData};
use base64::Engine;
use image::imageops::{FilterType, crop_imm, overlay, resize};
use image::{ExtendedColorType, ImageEncoder, RgbaImage};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut};

const WIN_LABEL: &str = "screenshot";
const EVENT_DONE: &str = "shot://done";
/** 覆盖窗前端入口（与主窗同 devUrl/frontDist，hash 路由区分；见 main.tsx 的 /__shot 分流） */
pub const SHOT_ROUTE: &str = "index.html#/__shot";

/// 默认截图快捷键（用户拍板 2026-12-09）：避开微信 ⌥⌘A / QQ ⌃⌘A
pub const DEFAULT_HOTKEY: &str = "Ctrl+Alt+A";

/// 截图偏好持久化 `{appData}/shortcut.json`（单文件多键：`screenshot`=键位，
/// `hideApp`=截图时是否把主窗从画面里剔掉；各键读写互不抹除）
fn pref_path(app: &AppHandle) -> std::path::PathBuf {
    app.path()
        .app_data_dir()
        .unwrap_or_else(|_| std::env::temp_dir())
        .join("shortcut.json")
}

/// 读整个偏好文件（无文件/坏 JSON/根不是对象 → 空对象，各键回落默认）
fn load_prefs(path: &std::path::Path) -> serde_json::Value {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .filter(|v| v.is_object())
        .unwrap_or_else(|| serde_json::json!({}))
}

/// 改一个键写回，其它键原样保留
fn save_pref(path: &std::path::Path, key: &str, value: serde_json::Value) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("创建配置目录失败：{e}"))?;
    }
    let mut prefs = load_prefs(path);
    prefs[key] = value;
    std::fs::write(path, prefs.to_string()).map_err(|e| format!("写入截图偏好失败：{e}"))
}

/// 读已保存键位（无文件/解析失败回落默认）
pub fn load_hotkey(app: &AppHandle) -> String {
    load_hotkey_from(&pref_path(app))
}

fn load_hotkey_from(path: &std::path::Path) -> String {
    load_prefs(path)
        .get("screenshot")
        .and_then(|x| x.as_str())
        .map(String::from)
        .unwrap_or_else(|| DEFAULT_HOTKEY.to_string())
}

fn save_hotkey(app: &AppHandle, hotkey: &str) -> Result<(), String> {
    save_pref(&pref_path(app), "screenshot", serde_json::json!(hotkey))
}

/// 「截图时隐藏本应用」：默认关——截图能截到本应用界面（微信/QQ/系统截图同款；用户
/// 报修「有时候就需要截图我们自身的 app」）；开=主窗从画面里剔掉（截不到自身）
pub fn load_hide_app(app: &AppHandle) -> bool {
    load_hide_app_from(&pref_path(app))
}

fn load_hide_app_from(path: &std::path::Path) -> bool {
    load_prefs(path)
        .get("hideApp")
        .and_then(|x| x.as_bool())
        .unwrap_or(false)
}

fn save_hide_app(app: &AppHandle, hide: bool) -> Result<(), String> {
    save_pref(&pref_path(app), "hideApp", serde_json::json!(hide))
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
/// 原截图像素（shot_start 抓屏后存入，shot_finish 裁切合成用；与 SESSION 同生命周期）。
/// 成品合成在壳侧：底图进不了 webview canvas（跨源污染），前端只交选区+标注层
static FULL_IMG: Mutex<Option<RgbaImage>> = Mutex::new(None);
/// 标注层 PNG 字节累积（shot_chunk 按序追加；shot_finish 取走清空；无标注=空）。仍分块
/// 512KB 送：全屏画笔标注层可达数 MB，一次 invoke 走 WKWebView postMessage 大字符串有
/// 被静默丢弃的先例（表现为「点完成没反应」）
static CHUNKS: Mutex<Vec<u8>> = Mutex::new(Vec::new());
/// 截图开始时主窗是否可见（2026-12-29 关闭到托盘）：主窗隐在托盘时经全局快捷键截图
/// （给别的应用贴图），收尾不再把它拉出来——只在截图前可见时恢复 show+focus
static MAIN_WAS_VISIBLE: AtomicBool = AtomicBool::new(true);

/// 主窗在本轮截图开始前是否可见（lib.rs 覆盖窗被系统直接关掉时的兜底恢复同用）
pub fn main_was_visible() -> bool {
    MAIN_WAS_VISIBLE.load(Ordering::Relaxed)
}

fn with_session<R>(f: impl FnOnce(&mut Option<serde_json::Value>) -> R) -> R {
    let mut guard = SESSION.lock().unwrap_or_else(|p| p.into_inner());
    f(&mut guard)
}

/// 抓鼠标所在显示器 → 临时 PNG → 开覆盖窗；连按快捷键时先关旧窗再重开（不叠窗）。
/// 主窗默认留在画面里（能截到本应用界面）；「截图时隐藏本应用」开着才从采集中排除。
/// async 命令：抓屏 50-200ms 不占主线程
#[tauri::command(async)]
pub fn shot_start(app: AppHandle) -> Result<serde_json::Value, String> {
    let main_win = app.get_webview_window("main");
    // 先记主窗可见性再动任何窗口：下面关残留覆盖窗会走 Destroyed 兜底，那里要读本轮的值
    MAIN_WAS_VISIBLE.store(
        main_win
            .as_ref()
            .map(|w| w.is_visible().unwrap_or(true))
            .unwrap_or(true),
        Ordering::Relaxed,
    );
    if let Some(w) = app.get_webview_window(WIN_LABEL) {
        let _ = w.close();
    }
    // 上一轮残留（覆盖窗被系统直接关掉、没走 finish/cancel）的临时图顺手清掉
    if let Some(f) = with_session(|s| s.take()) {
        if let Some(f) = f.get("full").and_then(|x| x.as_str()) {
            let _ = std::fs::remove_file(f);
        }
    }
    FULL_IMG.lock().unwrap_or_else(|p| p.into_inner()).take();
    // 「截图时隐藏本应用」默认关：主窗不动，抓到的画面里有它——用户能截本应用界面（微信/
    // QQ/系统截图同款）。开着才把主窗从屏幕采集中排除（不隐藏）：抓到的画面没有它，窗口
    // 本身全程可见、位置焦点不动。不用 hide→抓屏→show：show 回来在真机不是立即可见
    // （「应用在截图开始就隐藏、左键拖动后才显示回来」两端报修）。排除失败（Win10 2004 以下
    // 不支持 WDA_EXCLUDEFROMCAPTURE）才回落 hide，抓完 show 回来（覆盖窗 always_on_top 盖在
    // 它上面；一直隐着本应用会被系统切到后台，覆盖窗拿不到键盘焦点——主窗本就隐在托盘时
    // 另说，见 MAIN_WAS_VISIBLE）
    let hide_app = load_hide_app(&app);
    let mut excluded = false;
    if hide_app {
        if let Some(main) = &main_win {
            match set_excluded_from_capture(main, true) {
                Ok(()) => excluded = true,
                Err(e) => {
                    crate::hlog!("[bbc-shot] 主窗排除采集失败（{e}），回落隐藏窗口");
                    let _ = main.hide();
                }
            }
        }
        // 给合成器时间应用排除标记/撤下窗口（macOS/Windows 都实测需要；少了会拍到残影）；
        // 主窗不动时不用等，直接抓
        let settle_ms = if excluded { 120 } else { 180 };
        std::thread::sleep(std::time::Duration::from_millis(settle_ms));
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
    // 抓屏（主窗按偏好：已被排除采集，或原样在画面里）
    let captured = capture_screen(picked);
    // 抓完立即恢复主窗（只在剔过它时）：保持本应用在前台，覆盖窗才能拿到键盘焦点（Esc/双击）
    if hide_app {
        if let Some(main) = &main_win {
            if excluded {
                if let Err(e) = set_excluded_from_capture(main, false) {
                    crate::hlog!(
                        "[bbc-shot] 主窗恢复采集失败（{e}）：本窗口在其它录屏/截图软件里将持续不可见，重启应用可恢复"
                    );
                }
            } else if main_was_visible() {
                let _ = main.show();
            }
        }
    }
    match captured {
        Ok(info) => {
            // 开覆盖窗（always_on_top，盖在主窗上面）；失败只报错，主窗状态已复原
            open_overlay(&app, info)
        }
        Err(e) => Err(e),
    }
}

/// 本轮截图信息（抓屏产物 + 屏参；open_overlay 存进会话）
struct Captured {
    full: PathBuf,
    /// 原截图像素（成品合成的裁切源；临时 PNG 只是覆盖窗的显示副本）
    img: RgbaImage,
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
    // 覆盖窗逻辑尺寸 = 显示器逻辑尺寸；scale = 物理/逻辑（shot_finish 裁切换算用）
    Ok(Captured {
        full,
        img,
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
    let cap_img = c.img;
    *FULL_IMG.lock().unwrap_or_else(|p| p.into_inner()) = Some(cap_img);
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
    FULL_IMG.lock().unwrap_or_else(|p| p.into_inner()).take();
    // 临时全屏图随会话清掉（4K 屏一张 30MB+，不清会越积越多）
    let full = with_session(|s| s.take())
        .and_then(|v| v.get("full").and_then(|f| f.as_str()).map(String::from));
    if let Some(f) = full {
        let _ = std::fs::remove_file(f);
    }
    let _ = window.close();
    // 主窗只在截图前可见时才拉回来（隐在托盘时截图是给别的应用贴图，别把窗口弹出来）
    if main_was_visible() {
        if let Some(main) = app.get_webview_window("main") {
            let _ = main.show();
            let _ = main.set_focus();
        }
    }
}

/// 退出截图（Esc）：关覆盖窗、不写剪贴板
#[tauri::command]
pub fn shot_cancel(app: AppHandle, window: tauri::WebviewWindow) -> Result<(), String> {
    close_overlay(&app, &window);
    Ok(())
}

/// 成品分块（前端按序 await 调用，天然有序；512KB/块）/// 标注层分块（前端按序 await 调用，天然有序；512KB/块）
#[tauri::command(async)]
pub fn shot_chunk(data_base64: String) -> Result<usize, String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data_base64.as_bytes())
        .map_err(|e| format!("截图分块解码失败：{e}"))?;
    let mut buf = CHUNKS.lock().unwrap_or_else(|p| p.into_inner());
    buf.extend_from_slice(&bytes);
    Ok(buf.len())
}

/// 完成截图：按前端选区（CSS 像素）裁切内存里的原截图 → 叠标注层（shot_chunk 累积的
/// 透明 PNG；无标注=空）→ 写系统剪贴板 → 落用户工作空间 inbox/ → 关覆盖窗 → 广播
/// `shot://done` 给主窗（只带路径+尺寸——成品字节不走 IPC，主窗经 readPathFiles 读文件
/// 插卡，与拖入本机文件同链路）
#[tauri::command(async)]
pub fn shot_finish(
    app: AppHandle,
    window: tauri::WebviewWindow,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
) -> Result<(), String> {
    let layer_bytes = std::mem::take(&mut *CHUNKS.lock().unwrap_or_else(|p| p.into_inner()));
    // 标注层先解码（可能失败）：失败时会话原样保留，用户改选区后还能再完成
    let layer = if layer_bytes.is_empty() {
        None
    } else {
        Some(decode_png(&layer_bytes)?)
    };
    let (scale, px_w, px_h) = with_session(|s| {
        let v = s
            .as_ref()
            .ok_or("截图会话不存在（覆盖窗已失效）——按 Esc 退出重试")?;
        let f = |k: &str| {
            v.get(k)
                .and_then(|x| x.as_f64())
                .ok_or_else(|| format!("截图会话缺字段 {k}"))
        };
        Ok::<_, String>((f("scale")?, f("pxWidth")?, f("pxHeight")?))
    })?;
    let full = FULL_IMG
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .take()
        .ok_or("全屏截图像素不存在（会话已失效）——按 Esc 退出重试")?;
    let out = compose(
        &full,
        (x, y, w, h),
        scale,
        (px_w as u32, px_h as u32),
        layer.as_ref(),
    )?;
    let (w, h) = out.dimensions();
    let mut cb = Clipboard::new().map_err(|e| format!("打开系统剪贴板失败：{e}"))?;
    cb.set_image(ImageData {
        width: w as usize,
        height: h as usize,
        bytes: std::borrow::Cow::Owned(out.as_raw().clone()),
    })
    .map_err(|e| format!("写入系统剪贴板失败：{e}"))?;
    let bytes = encode_png(&out)?;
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

/// 成品合成（纯函数，单测覆盖）：`sel`=选区 CSS 像素 (x,y,w,h)，按 scale 换算物理像素；
/// 源矩形 clamp 到原截图边界（与前端原 drawImage 口径一致），差 ≤1px 时缩放到选区尺寸；
/// 标注层（透明 PNG，缺省无）尺寸不一致时同样缩放后叠在最上面（alpha 混合）
fn compose(
    full: &RgbaImage,
    sel: (f64, f64, f64, f64),
    scale: f64,
    px: (u32, u32),
    layer: Option<&RgbaImage>,
) -> Result<RgbaImage, String> {
    let (px_w, px_h) = px;
    let (x, y, w, h) = sel;
    if px_w == 0
        || px_h == 0
        || !scale.is_finite()
        || scale <= 0.0
        || ![x, y, w, h].iter().all(|v| v.is_finite())
        || w <= 0.0
        || h <= 0.0
    {
        return Err(format!(
            "选区参数非法：scale={scale} 选区 {w}×{h}@({x},{y})"
        ));
    }
    let out_w = ((w * scale).round() as u32).max(1);
    let out_h = ((h * scale).round() as u32).max(1);
    let sx = ((x * scale).round().max(0.0) as u32).min(px_w - 1);
    let sy = ((y * scale).round().max(0.0) as u32).min(px_h - 1);
    let sw = ((w * scale).round() as u32).max(1).min(px_w - sx);
    let sh = ((h * scale).round() as u32).max(1).min(px_h - sy);
    let mut out = crop_imm(full, sx, sy, sw, sh).to_image();
    if out.dimensions() != (out_w, out_h) {
        out = resize(&out, out_w, out_h, FilterType::Triangle);
    }
    if let Some(l) = layer {
        let scaled;
        let l = if l.dimensions() == (out_w, out_h) {
            l
        } else {
            scaled = resize(l, out_w, out_h, FilterType::Triangle);
            &scaled
        };
        overlay(&mut out, l, 0, 0);
    }
    Ok(out)
}

/// PNG 字节 → RGBA（标注层）
fn decode_png(bytes: &[u8]) -> Result<RgbaImage, String> {
    image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
        .map(|d| d.into_rgba8())
        .map_err(|e| format!("截图标注层 PNG 解码失败：{e}"))
}

/// RGBA → PNG 字节（成品落盘；剪贴板走原始像素不经此）
fn encode_png(img: &RgbaImage) -> Result<Vec<u8>, String> {
    let mut buf = Vec::new();
    image::codecs::png::PngEncoder::new(&mut std::io::Cursor::new(&mut buf))
        .write_image(img.as_raw(), img.width(), img.height(), ExtendedColorType::Rgba8)
        .map_err(|e| format!("截图成品 PNG 编码失败：{e}"))?;
    Ok(buf)
}

/// 主窗从屏幕采集中排除/恢复（**窗口不隐藏**，位置焦点都不动；抓到的画面只是没有它）。
/// 原生句柄操作必须在主线程：经 run_on_main_thread 调度并同步等结果。失败原样上抛，
/// 调用方回落 hide/show
fn set_excluded_from_capture(win: &tauri::WebviewWindow, exclude: bool) -> Result<(), String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let w = win.clone();
    win.app_handle()
        .run_on_main_thread(move || {
            let _ = tx.send(set_excluded_impl(&w, exclude));
        })
        .map_err(|e| format!("调度到主线程失败：{e}"))?;
    rx.recv()
        .map_err(|_| "主线程未返回采集排除结果".to_string())?
}

/// Win10 2004+：WDA_EXCLUDEFROMCAPTURE——窗口正常显示，DXGI 桌面复制（xcap 抓屏路径）
/// 不含它；老系统 SetWindowDisplayAffinity 回 ERROR_INVALID_PARAMETER → 回落 hide/show
#[cfg(target_os = "windows")]
fn set_excluded_impl(win: &tauri::WebviewWindow, exclude: bool) -> Result<(), String> {
    use windows::Win32::UI::WindowsAndMessaging::{
        SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
    };
    let hwnd = win.hwnd().map_err(|e| e.to_string())?;
    unsafe {
        SetWindowDisplayAffinity(
            hwnd,
            if exclude {
                WDA_EXCLUDEFROMCAPTURE
            } else {
                WDA_NONE
            },
        )
    }
    .map_err(|e| format!("SetWindowDisplayAffinity：{e}"))
}

/// NSWindowSharingNone：CGWindowListCreateImage（xcap 抓屏路径）不含该窗口；默认值
/// ReadOnly，抓完恢复
#[cfg(target_os = "macos")]
fn set_excluded_impl(win: &tauri::WebviewWindow, exclude: bool) -> Result<(), String> {
    use objc2_app_kit::{NSWindow, NSWindowSharingType};
    let ptr = win.ns_window().map_err(|e| e.to_string())?;
    if ptr.is_null() {
        return Err("ns_window 为空".into());
    }
    // 安全性：主线程上取的是 tao 持有的 NSWindow 强引用，调用期间不会释放
    let ns = unsafe { &*(ptr as *const NSWindow) };
    ns.setSharingType(if exclude {
        NSWindowSharingType::None
    } else {
        NSWindowSharingType::ReadOnly
    });
    Ok(())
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

/// 读「截图时隐藏本应用」（设置页）
#[tauri::command]
pub fn shot_get_hide_app(app: AppHandle) -> bool {
    load_hide_app(&app)
}

/// 改「截图时隐藏本应用」（设置页）；下一次 shot_start 读文件即生效，无需重启
#[tauri::command]
pub fn shot_set_hide_app(app: AppHandle, hide: bool) -> Result<bool, String> {
    save_hide_app(&app, hide)?;
    Ok(hide)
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

    /// 「截图时隐藏本应用」与键位同文件：各改各的键互不抹除；缺键/坏 JSON/根不是对象都回落
    /// 默认（关=截图能截到本应用）
    #[test]
    fn 隐藏本应用开关与键位同文件互不抹除() {
        let dir = std::env::temp_dir().join(format!("bbc-shot-pref-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("shortcut.json");
        // 无文件 → 默认关
        assert!(!load_hide_app_from(&p));
        save_pref(&p, "hideApp", serde_json::json!(true)).unwrap();
        assert!(load_hide_app_from(&p));
        // 改键位不抹开关；改开关不抹键位
        save_pref(&p, "screenshot", serde_json::json!("Alt+Shift+KeyQ")).unwrap();
        assert!(load_hide_app_from(&p), "改键位不能抹掉开关");
        assert_eq!(load_hotkey_from(&p), "Alt+Shift+KeyQ");
        save_pref(&p, "hideApp", serde_json::json!(false)).unwrap();
        assert!(!load_hide_app_from(&p));
        assert_eq!(load_hotkey_from(&p), "Alt+Shift+KeyQ", "改开关不能抹掉键位");
        // 坏 JSON / 根不是对象 → 回落默认，且下一次写入整体重置为对象
        std::fs::write(&p, "[1,2]").unwrap();
        assert!(!load_hide_app_from(&p));
        assert_eq!(load_hotkey_from(&p), DEFAULT_HOTKEY);
        save_pref(&p, "hideApp", serde_json::json!(true)).unwrap();
        assert!(load_hide_app_from(&p));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 成品合成：按 scale 裁切取到正确物理区域；标注层按 alpha 混合；越界选区 clamp 后缩放；
    /// 标注层尺寸差 1px 时缩放再叠；非法参数拒
    #[test]
    fn 成品合成_裁切叠层与边界() {
        use image::Rgba;
        // 100×80 原图：像素颜色=(x, y, 0)，便于核对取到的物理坐标
        let full = RgbaImage::from_fn(100, 80, |x, y| Rgba([x as u8, y as u8, 0, 255]));
        // scale=2，选区 CSS (10,20,30,20) → 物理 (20,40) 起 60×40
        let out = compose(&full, (10.0, 20.0, 30.0, 20.0), 2.0, (100, 80), None).unwrap();
        assert_eq!(out.dimensions(), (60, 40));
        assert_eq!(out.get_pixel(0, 0).0, [20, 40, 0, 255]);
        assert_eq!(out.get_pixel(59, 39).0, [79, 79, 0, 255]);
        // 标注层：60×40 全红 alpha=128 → 混合 = 0.5×标注色 + 0.5×原值（底不透明）
        let layer = RgbaImage::from_pixel(60, 40, Rgba([255, 0, 0, 128]));
        let out = compose(
            &full,
            (10.0, 20.0, 30.0, 20.0),
            2.0,
            (100, 80),
            Some(&layer),
        )
        .unwrap();
        let p = out.get_pixel(0, 0).0;
        let expect = |fg: u8, orig: u8| (0.5 * fg as f32 + 0.5 * orig as f32) as i32;
        assert!(
            (p[0] as i32 - expect(255, 20)).abs() <= 1
                && (p[1] as i32 - expect(0, 40)).abs() <= 1
                && p[3] >= 254,
            "{p:?}"
        );
        // 越界选区：CSS (45,35,10,10) → 物理 (90,70) 起 20×20，但图只到 100×80 → 源 10×10
        // 缩放到 20×20
        let out = compose(&full, (45.0, 35.0, 10.0, 10.0), 2.0, (100, 80), None).unwrap();
        assert_eq!(out.dimensions(), (20, 20));
        assert_eq!(out.get_pixel(0, 0).0, [90, 70, 0, 255]);
        // 标注层尺寸不匹配（前端 round 与壳 clamp 差 1px 的边界）：缩放后叠
        let small = RgbaImage::from_pixel(59, 39, Rgba([255, 0, 0, 255]));
        let out = compose(
            &full,
            (10.0, 20.0, 30.0, 20.0),
            2.0,
            (100, 80),
            Some(&small),
        )
        .unwrap();
        assert_eq!(out.dimensions(), (60, 40));
        assert_eq!(out.get_pixel(0, 0).0, [255, 0, 0, 255]);
        // 非法参数
        assert!(compose(&full, (0.0, 0.0, 0.0, 10.0), 2.0, (100, 80), None).is_err());
        assert!(
            compose(&full, (0.0, 0.0, 10.0, 10.0), f64::NAN, (100, 80), None).is_err()
        );
    }

    /// 标注层 PNG 往返：编码→解码像素一致（shot_chunk 累积的字节走同一解码）
    #[test]
    fn 标注层png编解码往返() {
        let layer =
            RgbaImage::from_fn(7, 5, |x, y| image::Rgba([x as u8 * 3, y as u8 * 5, 9, 128]));
        let bytes = encode_png(&layer).unwrap();
        assert_eq!(decode_png(&bytes).unwrap(), layer);
    }
}
