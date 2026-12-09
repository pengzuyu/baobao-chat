//! 未读角标（2026-12-03）：应用图标叠未读数（D03 §8「导航徽标+托盘角标同源」落地面）。
//!
//! - `win_set_badge(count)`：count=IM 总未读（前端 MainLayout 按 store `unreadBadge`
//!   求和后调用，与左栏「消息」徽标同源）。count=0 清除。
//!   - Windows：`ITaskbarList3::SetOverlayIcon`——任务栏图标右下角叠 32×32 红圆白字
//!     数字角标（微信式）；count 较上次增大且窗口不在前台时 `FlashWindowEx` 闪任务栏
//!     按钮（FLASHW_TIMERNOFG：窗口到前台自动停，无需手动撤销）。
//!   - macOS：dock 图标角标（NSDockTile.badgeLabel）。
//!   - Linux：无对应的任务栏角标单标 API（Unity launcher API 已废），挂账 no-op。
//!
//! 数字绘制零外部依赖：内置 5×7 点阵字模（0-9）放大绘制，不引字体文件/GDI 文本调用。

/// 角标位数封顶（与前端导航徽标 overflowCount=99 同口径）
const BADGE_CAP: u32 = 99;

/* ── 纯函数（可单测；仅 Windows 叠角标与单测消费，macOS dock 徽标是原生文本标签）── */

/// 角标边长（像素）
#[cfg(any(target_os = "windows", test))]
const BADGE_SIZE: usize = 32;

/// 5×7 点阵数字字模（行优先，bit 4=最左列）
#[cfg(any(target_os = "windows", test))]
const DIGIT_GLYPHS: [[u8; 7]; 10] = [
    [
        0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
    ], // 0
    [
        0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
    ], // 1
    [
        0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b01000, 0b11111,
    ], // 2
    [
        0b11111, 0b00010, 0b00100, 0b00010, 0b00001, 0b10001, 0b01110,
    ], // 3
    [
        0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
    ], // 4
    [
        0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110,
    ], // 5
    [
        0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110,
    ], // 6
    [
        0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
    ], // 7
    [
        0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
    ], // 8
    [
        0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100,
    ], // 9
];

/// 角标 32×32 RGBA：红圆底 + 白色数字（居中，两位数间 2px 间隙）。
/// `count` 封顶 99；0 也返回整图（调用方对 0 走清除路径，不消费此图）。
#[cfg(any(target_os = "windows", test))]
fn badge_rgba(count: u32) -> Vec<u8> {
    let s = BADGE_SIZE;
    let mut px = vec![0u8; s * s * 4];
    // 红圆底：留 0.5px 边距
    let center = (s as f32 - 1.0) / 2.0;
    let radius = s as f32 / 2.0 - 0.5;
    for y in 0..s {
        for x in 0..s {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            if dx * dx + dy * dy <= radius * radius {
                let i = (y * s + x) * 4;
                px[i] = 230; // R #E63442
                px[i + 1] = 52; // G
                px[i + 2] = 66; // B
                px[i + 3] = 255;
            }
        }
    }
    let digits: Vec<usize> = {
        let n = count.min(BADGE_CAP);
        if n >= 10 {
            vec![n as usize / 10, n as usize % 10]
        } else {
            vec![n as usize]
        }
    };
    // 数字：2 倍放大（10×14 / 22×14）居中，整体落在圆内（32px 圆内径 ~30px）
    const GLYPH_W: usize = 5;
    const GLYPH_H: usize = 7;
    const SCALE: usize = 2;
    let total_w = digits.len() * GLYPH_W * SCALE + (digits.len() - 1) * SCALE;
    let total_h = GLYPH_H * SCALE;
    let ox = (s - total_w) / 2;
    let oy = (s - total_h) / 2;
    for (gi, &d) in digits.iter().enumerate() {
        let gx = ox + gi * (GLYPH_W * SCALE + SCALE);
        for (row, bits) in DIGIT_GLYPHS[d].iter().enumerate() {
            for col in 0..GLYPH_W {
                if (bits >> (GLYPH_W - 1 - col)) & 1 == 1 {
                    for yy in 0..SCALE {
                        for xx in 0..SCALE {
                            let x = gx + col * SCALE + xx;
                            let y = oy + row * SCALE + yy;
                            let i = (y * s + x) * 4;
                            px[i] = 255;
                            px[i + 1] = 255;
                            px[i + 2] = 255;
                            px[i + 3] = 255;
                        }
                    }
                }
            }
        }
    }
    px
}

/// 上次角标值：闪烁判定（仅 count 增大=新消息到达才闪，读后递减/清零不闪）
static LAST_BADGE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[tauri::command]
pub fn win_set_badge(window: tauri::WebviewWindow, count: u32) -> Result<(), String> {
    use std::sync::atomic::Ordering;
    use tauri::Manager;
    let count = count.min(BADGE_CAP);
    let prev = LAST_BADGE.swap(count, Ordering::Relaxed);
    if count == prev {
        return Ok(()); // 幂等：前端重复调用零副作用
    }
    let flash = count > prev; // 是否真失焦由平台路径用前台窗口复核
                              // 主线程执行：macOS AppKit 必须主线程；Windows 顺带对齐（COM apartment 已由
                              // tao 事件循环初始化，主线程重入拿 S_FALSE 即可）
    let app = window.app_handle().clone();
    window
        .run_on_main_thread(move || platform_set_badge(&app, count, flash))
        .map_err(|e| e.to_string())
}

#[cfg(target_os = "macos")]
fn platform_set_badge(_app: &tauri::AppHandle, count: u32, _flash: bool) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSApplication;
    use objc2_foundation::NSString;
    let Some(mtm) = MainThreadMarker::new() else {
        return; // 不在主线程（理论上不可能：run_on_main_thread 已保证）
    };
    let nsapp = NSApplication::sharedApplication(mtm);
    let label = (count > 0).then(|| NSString::from_str(&count.to_string()));
    nsapp.dockTile().setBadgeLabel(label.as_deref());
}

#[cfg(target_os = "windows")]
fn platform_set_badge(app: &tauri::AppHandle, count: u32, flash: bool) {
    use tauri::Manager;
    use windows::core::{GUID, PCWSTR};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_APARTMENTTHREADED,
        COINIT_MULTITHREADED,
    };
    use windows::Win32::UI::Shell::ITaskbarList3;
    use windows::Win32::UI::WindowsAndMessaging::{
        DestroyIcon, FlashWindowEx, GetForegroundWindow, FLASHWINFO, FLASHW_ALL, FLASHW_TIMERNOFG,
        HICON,
    };

    // windows crate 0.62 未生成 shell 类 GUID（老 winapi 才有），手写 CLSID_TaskbarList
    // {56FDF344-FD6D-11d0-958A-006097C9A090}
    const CLSID_TASKBARLIST: GUID = GUID::from_u128(0x56FDF344_FD6D_11d0_958A_006097C9A090);

    let Some(win) = app.get_webview_window("main") else {
        return;
    };
    let Ok(raw) = win.hwnd() else {
        return;
    };
    let hwnd = HWND(raw.0);
    // 失焦复核：前台窗口不是本窗（含最小化态）才闪，避免已在前台时闪栏
    let flash = flash && unsafe { GetForegroundWindow() } != hwnd;

    // COM apartment：主线程已被 tao 以 STA 初始化时同模式重入拿 S_FALSE。两模式都失败
    // （极罕见）则直接放弃——角标非关键路径
    let mut owns_init = false;
    for mode in [COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED] {
        if unsafe { CoInitializeEx(None, mode) }.is_ok() {
            owns_init = true;
            break;
        }
    }
    let result = (|| -> Result<(), String> {
        let tb: ITaskbarList3 = unsafe { CoCreateInstance(&CLSID_TASKBARLIST, None, CLSCTX_ALL) }
            .map_err(|e| format!("CoCreateInstance(TaskbarList): {e}"))?;
        unsafe { tb.HrInit() }.map_err(|e| format!("HrInit: {e}"))?;
        unsafe {
            if count == 0 {
                // 空 HICON = 移除角标
                tb.SetOverlayIcon(hwnd, HICON::default(), PCWSTR::null())
                    .map_err(|e| e.to_string())
            } else {
                let hicon = icon_from_rgba(&badge_rgba(count)).map_err(|e| e.to_string())?;
                let r = tb
                    .SetOverlayIcon(hwnd, hicon, PCWSTR::null())
                    .map_err(|e| e.to_string());
                // 任务栏持有 HICON 副本，设置完即可销毁本地句柄
                let _ = DestroyIcon(hicon);
                r
            }
        }
    })();
    if flash {
        let info = FLASHWINFO {
            cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
            hwnd,
            dwFlags: FLASHW_ALL | FLASHW_TIMERNOFG,
            uCount: 0,
            dwTimeout: 0,
        };
        let _ = unsafe { FlashWindowEx(&info) };
    }
    if owns_init {
        unsafe { CoUninitialize() };
    }
    if let Err(e) = result {
        crate::hlog!("[bbc-badge] {e}");
    }
}

/// RGBA → 32bpp HICON（DIBSection 顶行优先 BGRA + 1bpp 全 0 掩码；掩码 0=不透明，
/// 可见性由颜色位图自身 alpha 承载）
#[cfg(target_os = "windows")]
fn icon_from_rgba(rgba: &[u8]) -> Result<windows::Win32::UI::WindowsAndMessaging::HICON, String> {
    use windows::Win32::Graphics::Gdi::{
        CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS,
    };
    use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, ICONINFO};

    let s = BADGE_SIZE as i32;
    let bgra: Vec<u8> = rgba
        .chunks_exact(4)
        .flat_map(|p| [p[2], p[1], p[0], p[3]])
        .collect();
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: s,
            biHeight: -s, // 负值 = top-down，与 RGBA 行序一致
            biPlanes: 1,
            biBitCount: 32,
            biCompression: 0, // BI_RGB
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    let hbm_color = unsafe { CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) }
        .map_err(|e| format!("CreateDIBSection: {e}"))?;
    if bits.is_null() {
        unsafe {
            let _ = DeleteObject(hbm_color.into());
        }
        return Err("CreateDIBSection 返回空指针".into());
    }
    unsafe { std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits as *mut u8, bgra.len()) };
    // 1bpp 单色掩码：行宽按 WORD 对齐（32px=4 字节恰对齐），全 0=全部不透明
    let mask = vec![0u8; (s as usize) * 4 * (s as usize)];
    let hbm_mask = unsafe { CreateBitmap(s, s, 1, 1, Some(mask.as_ptr() as *const _)) };
    let info = ICONINFO {
        fIcon: true.into(),
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: hbm_mask,
        hbmColor: hbm_color,
    };
    let hicon = unsafe { CreateIconIndirect(&info) };
    unsafe {
        // HBITMAP → HGDIOBJ（DeleteObject 收宽类型句柄）
        let _ = DeleteObject(hbm_color.into());
        let _ = DeleteObject(hbm_mask.into());
    }
    hicon.map_err(|e| format!("CreateIconIndirect: {e}"))
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn platform_set_badge(_app: &tauri::AppHandle, _count: u32, _flash: bool) {
    // Linux：任务栏角标无跨发行版单标 API，挂账
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn badge_image_is_disc_with_white_digit_and_transparent_corner() {
        let px = badge_rgba(3);
        assert_eq!(px.len(), BADGE_SIZE * BADGE_SIZE * 4);
        let s = BADGE_SIZE;
        // 「3」顶横笔画（字模行 0 全列填充）：白色。ox=11、oy=9 → 像素 (11,9)
        let glyph = (9 * s + 11) * 4;
        assert_eq!(&px[glyph..glyph + 4], &[255, 255, 255, 255]);
        // 圆心：字模行 3 笔画不经过圆心，是红底
        let c = ((s / 2) * s + s / 2) * 4;
        assert_eq!(&px[c..c + 4], &[230, 52, 66, 255]);
        // 圆外角：全透明
        assert_eq!(&px[0..4], &[0, 0, 0, 0]);
    }

    #[test]
    fn badge_two_digits_render_and_cap_at_99() {
        // 99 封顶：999 与 99 同图
        assert_eq!(badge_rgba(999), badge_rgba(99));
        // 两位数：数字顶行（行 0=顶部横笔画）应有足够白色像素
        let px = badge_rgba(25);
        let s = BADGE_SIZE;
        let y = 10; // oy=9，数字行 0 覆盖 y=9..11，「2」「5」顶横都在此行
        let white = (0..s)
            .filter(|&x| {
                let i = (y * s + x) * 4;
                px[i] == 255 && px[i + 1] == 255 && px[i + 2] == 255
            })
            .count();
        assert!(white >= 16, "两位数顶行应有 ≥16 白色像素，实得 {white}");
    }
}
