//! 系统托盘与「关闭到托盘」（2026-12-29，D01 §3）：主窗口点关闭不再退出进程，而是隐藏到
//! 托盘后台常驻——Agent 会话、定时任务、项目进化、外部接入面照常运行。托盘图标左键拉回
//! 主窗（菜单走右键：「显示主窗口 / 退出」），「退出」才是真退出（macOS ⌘Q / Dock 退出同）。
//! 托盘创建失败时不拦截关闭——回到旧行为（关窗即退），不留一个没有任何入口的后台进程。

use std::sync::atomic::{AtomicBool, Ordering};

use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Manager, Runtime,
};

/// 托盘已就绪（=主窗关闭可拦截为隐藏）
static READY: AtomicBool = AtomicBool::new(false);

pub fn close_to_tray() -> bool {
    READY.load(Ordering::Relaxed)
}

/// 把主窗口拉到前台：托盘点击/菜单、第二实例唤起、macOS Dock 重开、系统通知点击共用
pub fn show_main<R: Runtime>(app: &AppHandle<R>) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
    }
}

/// setup 期创建托盘图标与菜单；失败只告警（READY 保持 false，关窗仍走退出）
pub fn setup(app: &AppHandle) {
    if let Err(e) = build(app) {
        crate::hlog!("[bbc-tray] 托盘创建失败（{e}）：关闭主窗将直接退出");
    }
}

fn build(app: &AppHandle) -> tauri::Result<()> {
    let show = MenuItem::with_id(app, "tray_show", "显示主窗口", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "tray_quit", "退出", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &quit])?;
    TrayIconBuilder::with_id("main")
        // 与窗口图标同源（32×32，Windows 托盘 16/24/32、macOS 菜单栏 18pt 缩放都够）
        .icon(tauri::include_image!("icons/32x32.png"))
        .tooltip("BaobaoChat")
        .menu(&menu)
        // 三平台一致：左键直接显示主窗，菜单走右键（macOS 左键出菜单的惯例让位给少一次点击）
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "tray_show" => show_main(app),
            "tray_quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main(tray.app_handle());
            }
        })
        .build(app)?;
    READY.store(true, Ordering::Relaxed);
    Ok(())
}
