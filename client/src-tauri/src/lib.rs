// BaobaoChat 客户端 Rust 壳（Tauri 2）
//
// 职责规划（02 篇 §2）：
// - 持有 WSS/REST 连接（UI 重载不断线）、本地 SQLite 缓存与 outbox（阶段二）
// - Agent 宿主桥：拉起 bbrt sidecar + IPC 命令层 + 事件泵（08 篇 §3.1/D11 §3）
// - 窗口/托盘/文件系统等本地能力（命令命名 `模块_动作`，D01 §12.3）

pub mod agent_bridge;
pub mod agent_commands;
pub mod ai_provider_commands;
pub mod asset_grants;
pub mod auth_commands;
pub mod autostart;
pub mod badge;
pub mod brand;
pub mod bundled_plugins;
pub mod downloads;
pub mod evolution;
pub mod ext_agent;
pub mod file_open;
pub mod git_clone;
pub mod host_log;
pub mod mcp_commands;
pub mod plugin_commands;
pub mod plugin_http;
pub mod plugin_ui;
pub mod schedule;
pub mod screenshot;
pub mod tray;
pub mod workspace_root;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tauri::{Emitter, Manager};
use tauri_plugin_global_shortcut::ShortcutState;

use agent_bridge::AgentHost;

/// 打开外部链接：一律走系统浏览器，禁止 WebView 内打开外域（D01 §10）
#[tauri::command]
async fn sys_open_url(url: String) -> Result<(), String> {
    tauri_plugin_opener::open_url(url, None::<&str>).map_err(|e| e.to_string())
}

/// OIDC 深链确认请求暂存（2026-12-01 Windows SSO）：冷启动（深链拉起 App）时
/// setup 期的 oidc://confirm-req emit 早于 WebView 加载完成，前端 listen 尚未注册
/// 事件被丢——落一份内存暂存，前端挂载后经 deeplink_auth_req_pending 主动拉取兜底。
/// 带时间戳只回 10 分钟内的请求（对齐服务端确认码 TTL 量级），陈年请求不复活
static PENDING_AUTH_REQ: Mutex<Option<(String, Instant)>> = Mutex::new(None);
const AUTH_REQ_REPLAY_TTL: Duration = Duration::from_secs(10 * 60);

/// 前端挂载后拉取暂存的确认请求（peek 语义——壳只存最近一条，关卡时前端调 clear）
#[tauri::command]
fn deeplink_auth_req_pending() -> Option<String> {
    PENDING_AUTH_REQ
        .lock()
        .ok()?
        .as_ref()
        .filter(|(_, at)| at.elapsed() < AUTH_REQ_REPLAY_TTL)
        .map(|(req, _)| req.clone())
}

/// 确认卡关闭（手动关/授权完成自动关）时清暂存，避免下次启动复活已处理请求
#[tauri::command]
fn deeplink_auth_req_clear() {
    if let Ok(mut guard) = PENDING_AUTH_REQ.lock() {
        *guard = None;
    }
}

/// HTTP GET 桩：正式版 REST/预签名下载由 Rust 传输引擎统一代理（02 篇），此处仅演示 IPC 结构
#[tauri::command]
async fn http_get_stub(_url: String) -> Result<String, String> {
    Err("尚未实现：等待 Rust 传输引擎接入（02 篇）".into())
}

/// 最小化主窗口（关闭按钮=隐藏到托盘的拦截在 on_window_event 里，见 tray.rs）
#[tauri::command]
fn win_minimize(window: tauri::Window) -> Result<(), String> {
    window.minimize().map_err(|e| e.to_string())
}

/// 把主窗口拉到前台（2026-12-29 关闭到托盘）：主窗隐在托盘时，系统通知点击等后台态唤起用
#[tauri::command]
fn win_show_main(app: tauri::AppHandle) {
    tray::show_main(&app);
}

/// 打开 WebView 调试台（2026-11-23 开发者模式）：DevPanel·环境 Tab 按钮触发；
/// release 可用依赖 Cargo devtools feature（debug 构建默认可用）；浏览器形态前端不走此命令。
/// open_devtools 在 tauri 小版本间签名有差异（() / Result<()>），`let _` 两态兼容，
/// 失败仅静默——feature 已在编译期保证可用性，运行期几乎不存在失败路径。
#[tauri::command]
fn open_devtools(app: tauri::AppHandle) -> Result<(), String> {
    let Some(win) = app.get_webview_window("main") else {
        return Err("主窗口不存在".into());
    };
    let _ = win.open_devtools();
    Ok(())
}

/// 主窗口尺寸按显示器工作区收口（2026-11-23 Windows 真机修复）。
///
/// 根因：`tauri.conf.json` 把窗口写死 1280×800 逻辑像素且不随屏幕变化。Windows 上
/// 只要工作区放不下（1366×768 笔记本 100%、1080p 用 125%/150% 缩放都很常见），窗口
/// 就比屏幕高：贴底部的 UI（左侧栏头像）被切到屏幕外，贴边弹出的弹层（头像菜单、弹窗
/// 内的下拉）也只会按 WebView 视口算位置、不认屏幕边界，于是落进不可见区域——用户看到
/// 的就是「点了完全没反应」。这里启动时把内容区尺寸收口到工作区（扣掉标题栏/边框与
/// 四周余量）并重新居中；屏幕放得下时原样返回，零副作用。
fn fit_window_to_monitor(win: &tauri::WebviewWindow) {
    let (Ok(Some(monitor)), Ok(inner)) = (win.current_monitor(), win.inner_size()) else {
        return;
    };
    let Ok(outer) = win.outer_size() else { return };
    let scale = if monitor.scale_factor() > 0.0 {
        monitor.scale_factor()
    } else {
        1.0
    };
    // 标题栏 + 边框 = 外框与内容区之差（Windows 约 32px 高；macOS 无边框为 0）
    let deco_w = outer.width.saturating_sub(inner.width);
    let deco_h = outer.height.saturating_sub(inner.height);
    let margin = (12.0 * scale).round() as u32; // 四周余量：避免贴屏幕边、窗口阴影被裁
    let area = monitor.work_area();
    let max_w = area.size.width.saturating_sub(deco_w + margin * 2);
    let max_h = area.size.height.saturating_sub(deco_h + margin * 2);
    if max_w == 0 || max_h == 0 || (inner.width <= max_w && inner.height <= max_h) {
        return;
    }
    // 最小尺寸同步收口：配置写死的 960×600 在小屏上同样顶出屏幕，不收口 set_size 不生效
    let _ = win.set_min_size(Some(tauri::LogicalSize::new(
        (max_w as f64 / scale).min(960.0),
        (max_h as f64 / scale).min(600.0),
    )));
    let _ = win.set_size(tauri::PhysicalSize::new(
        inner.width.min(max_w),
        inner.height.min(max_h),
    ));
    // 原窗口可能已被系统把标题栏/底边居中到屏幕外，收口后重新居中
    let _ = win.center();
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // updater 条件注册（16 篇 §5.1）：plugins.updater.pubkey 未填（signer 密钥未生成）
    // 时禁用自动更新而非启动失败——正式密钥由 CI 注入后 conf 填公钥即启用
    let context = tauri::generate_context!();
    let updater_pubkey = context
        .config()
        .plugins
        .0
        .get("updater")
        .and_then(|v| v.get("pubkey"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let mut builder = tauri::Builder::default()
        // 单实例（2026-12-01 Windows SSO）：Windows 深链协议处理器每次都起新进程
        // （macOS LaunchServices 路由给已运行实例，Windows/Linux 无此机制），浏览器点
        // 「打开应用」恒弹第二个 App。第二实例在 Builder::run 之前把 argv 转给主实例
        // 即退出，窗口不会闪；deep-link feature 保证 URL 先转发给 deep-link 插件
        // （主实例 on_open_url 收到 deep-link://new-url）再进本回调——回调只管把主窗拉前台。
        // 必须先于 deep-link 插件注册
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            tray::show_main(app);
        }))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        // 目录/文件选择（D13）
        .plugin(tauri_plugin_dialog::init())
        // relaunch（D21：更新装完一键重启；无条件注册——updater 禁用时前端不调即无感）
        .plugin(tauri_plugin_process::init())
        // 深链 bbc://（D28 批2/Q2b：等待页唤起 desktop 确认卡；scheme 声明在
        // tauri.conf.json plugins.deep-link，dev 形态运行时注册）
        .plugin(tauri_plugin_deep_link::init())
        // WS 传输（0.1.4）：macOS WKWebView 拒 tauri:// 页面的 ws:// 出站，IM 实时
        // 链改经 Rust 侧连接——前端 ws.ts 按 Tauri 宿主判定走插件
        .plugin(tauri_plugin_websocket::init())
        // 全局快捷键（2026-12-09 截图）：应用在后台也能唤醒截图；handler 只转发到
        // 壳内 shot_start（抓屏+开覆盖窗），失败经 shot://error 事件让主窗提示
        // （如 macOS 未授权屏幕录制 / 组合键被其它应用占用）
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, _sc, event| {
                    if event.state() != ShortcutState::Pressed {
                        return;
                    }
                    // 只广播不在主线程抓屏：抓屏 50-200ms 会卡 UI；主窗前端收到后经
                    // invoke('shot_start')（async 命令，工作线程）发起，并顺带能收起弹层
                    if let Some(w) = app.get_webview_window("main") {
                        let _ = w.emit("shot://hotkey", ());
                    }
                })
                .build(),
        );
    if updater_pubkey.is_empty() {
        crate::hlog!(
            "[bbc] updater 未配置签名公钥（tauri.conf.json plugins.updater.pubkey），自动更新禁用；\
             npm run tauri signer generate 生成密钥后填入启用（16 篇 §5.1）"
        );
    } else {
        builder = builder.plugin(tauri_plugin_updater::Builder::new().build());
    }
    // 插件界面资源协议 `bbc-plugin://`（D45 §6.2）：只读、不是 IPC 命令、不受 capabilities
    // 管辖；须在 setup 之前挂上。入口 HTML 由主窗口取文本后以 srcdoc 注入
    builder = crate::plugin_ui::register(builder);
    let app = builder
        .setup(|app| {
            // TEMP 排错仪表（2026-11-11 泵静默死亡排查，验收后移除）：任意线程 panic
            // 落 stderr（tauri dev 日志）——事件泵线程 panic 后进程不死但事件全断
            std::panic::set_hook(Box::new(|info| {
                crate::hlog!("[bbc-panic] {info}");
            }));
            // 钥匙串后端自检（2026-11-27）：keyring 未开平台 feature 时是内存 mock，密钥
            // 静默不持久化。后台线程做一次往返探测（钥匙串 IO 不占主线程），mock 则告警
            std::thread::spawn(auth_commands::keyring_self_check);
            // 窗口尺寸按显示器工作区收口（2026-11-23 Windows 真机：窗口高出屏幕导致
            // 贴底 UI 与贴边弹层落到可视区外，表现为「点了没反应」）
            if let Some(main_win) = app.get_webview_window("main") {
                fit_window_to_monitor(&main_win);
            }
            // 截图全局快捷键（2026-12-09）：键位从 {appData}/shortcut.json 读，注册
            // 失败（组合被其它应用占用）只告警不阻断——设置页可改键
            screenshot::register_hotkey(app.handle());
            // 深链路由（D28 批2/Q2b）：bbc://auth?req={id} → WebView 事件
            // oidc://confirm-req（确认卡组件监听）。冷启动（链接拉起 App）经
            // get_current 补投（⚠该 emit 早于 WebView 加载完成会被前端丢，落
            // PENDING_AUTH_REQ 由前端挂载后拉取兜底）；运行中经 deep-link://new-url
            // （第二实例由单实例插件 deep-link feature 转发而来）。dev 形态 macOS 需
            // 运行时 register（发布形态 Info.plist 由构建注入）
            use tauri_plugin_deep_link::DeepLinkExt;
            {
                // dev（tauri debug 构建）运行时注册 scheme；发布形态 Info.plist 由构建注入
                // （scheme 单源自 brand/brand.json 生成——D31，与 tauri.conf/服务端 env 同源）
                #[cfg(debug_assertions)]
                let _ = app.deep_link().register(brand::SCHEME); // 失败仅告警（已注册/无权限不阻断）
                let emit_handle = app.handle().clone();
                let forward = move |urls: Vec<url::Url>| {
                    for u in urls {
                        if u.host_str() == Some("auth") {
                            let req = u
                                .query_pairs()
                                .find(|(k, _)| k == "req")
                                .map(|(_, v)| v.to_string())
                                .unwrap_or_default();
                            if !req.is_empty() {
                                // 暂存兜底：emit 可能早于前端 listen 注册（冷启动竞态）被丢，
                                // 前端挂载后经 deeplink_auth_req_pending 主动拉取
                                if let Ok(mut guard) = PENDING_AUTH_REQ.lock() {
                                    *guard = Some((req.clone(), Instant::now()));
                                }
                                let _ = emit_handle
                                    .emit("oidc://confirm-req", serde_json::json!({ "req": req }));
                            }
                        } else {
                            crate::hlog!("[bbc-deeplink] 未识别的 {}:// 路径: {u}", brand::SCHEME);
                        }
                    }
                };
                if let Ok(Some(urls)) = app.deep_link().get_current() {
                    forward(urls);
                }
                app.deep_link()
                    .on_open_url(move |event| forward(event.urls()));
            }
            // Agent 宿主桥：机器级根=规范目录 {appData}/agent-runtime（四次收正
            // 2026-11-27：device-id/接入面令牌/bbrt.log/调度锁/公司日历/根工作空间
            // 地址索引都在这，随应用卸载规范管理）；根工作空间默认 ~/.baobaochat
            // （启动向导一次性定位，全部用户 u-{uid} 隔离共居一处）；事件泵→WebView
            let handle = app.handle().clone();
            let data_dir = handle
                .path()
                .app_data_dir()
                .map_err(|e| format!("app_data_dir 不可用: {e}"))?
                .join("agent-runtime");
            let _ = std::fs::create_dir_all(&data_dir);
            // 壳侧告警落盘（此前全走 eprintln——装包版 stderr 不落文件，装配降级
            // 原因无处可看）：此后 hlog! 追加到与 RT 同一个 bbrt.log，带 [host] 前缀
            host_log::init(data_dir.clone());
            // 系统托盘（2026-12-29 关闭到托盘）：就绪后主窗关闭才改为隐藏（tray.rs）
            tray::setup(app.handle());
            // 外部智能体接入面（D30 批1）：ExtHub 先建——emit 闭包 fan-out
            // （WebView + ExtHub.dispatch 任务状态机）+ 命令层防环查询共用
            let hub = Arc::new(ext_agent::ExtHub::new());
            let hub_emit = hub.clone();
            // D35 定时任务：本地调度（tasks/runs/calendar）+ 事件旁路（会话状态→run）。
            // 机器级目录只放调度锁与公司日历；任务/历史随用户登录重绑到 <根工作空间>/u-{uid}/schedules（D40）
            let schedule_store = schedule::Store::open(data_dir.join("schedules"))?;
            let schedule_rt = schedule::Runtime::new(app.handle().clone(), schedule_store);
            let rt_emit = schedule_rt.clone();
            // D57 项目进化：壳拥有 project.json/rounds.jsonl，独立调度线程 + 事件旁路
            let evo_rt = evolution::Runtime::new(app.handle().clone());
            let evo_emit = evo_rt.clone();
            // D47 §1.3 C1 生效链：secret_* 工具的审批请求登记（request_id）——
            // agent_approve 批准命中后触发 MCP 重装配（stdio env 快照更新）
            let secret_approvals: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
            let sa_for_emit = secret_approvals.clone();
            let emit = Arc::new(move |mut payload: serde_json::Value| {
                {
                    // secret_* 审批请求登记（容量上限 64 淘汰最老——防泄漏）
                    let is_pr = payload.get("type").and_then(|t| t.as_str()) == Some("permission.request");
                    let tool = payload.get("tool").and_then(|t| t.as_str()).unwrap_or("");
                    if is_pr && tool.starts_with("secret_") {
                        if let Some(rid) = payload.get("request_id").and_then(|r| r.as_str()) {
                            let mut v = sa_for_emit.lock().unwrap();
                            if v.len() >= 64 {
                                v.remove(0);
                            }
                            v.push(rid.to_string());
                        }
                    }
                }
                hub_emit.dispatch(&payload);
                rt_emit.dispatch(&payload);
                evo_emit.dispatch(&payload);
                // 定时会话的审批请求补真实等待窗口（前端倒计时用）
                rt_emit.patch_event(&mut payload);
                // 派发失败（无窗口监听）不影响桥运行
                let _ = handle.emit("agent://event", payload);
            });
            let host = Arc::new(AgentHost::new(data_dir.clone(), emit));
            host.attach_ext_hub(hub.clone()); // B3：/mcp/local 本地工具面（schedule_*）
            app.manage(host.clone());
            app.manage(hub.clone());
            app.manage(secret_approvals.clone());
            // 附件图片显示授权（2026-11-26）：清单随用户数据目录走（D40），启动时未登录
            // 不绑定；登录后重绑并把历史条目恢复进 webview asset scope
            let asset_grants = Arc::new(asset_grants::AssetGrants::new(Some(app.handle().clone())));
            app.manage(asset_grants.clone());
            // D40 用户切换跟随（switch_user 实际切换后逐个回调）：定时任务 Store 重绑 /
            // 附件授权清单重载 / 外部任务表清空
            {
                let rt = schedule_rt.clone();
                host.on_user_switch(Arc::new(move |scope| rt.on_user_switch(scope)));
            }
            {
                let evo = evo_rt.clone();
                host.on_user_switch(Arc::new(move |scope| evo.on_user_switch(scope)));
            }
            {
                let assets = asset_grants.clone();
                host.on_user_switch(Arc::new(move |scope| assets.rebind(scope.data_dir.clone())));
            }
            {
                let hub_for_switch = hub.clone();
                host.on_user_switch(Arc::new(move |_| hub_for_switch.clear_tasks()));
            }
            // 调度线程：抢到单实例锁才跑；抢不到则后台每 60s 重试，持锁实例
            // 退出后自动接管（不再像旧版只试一次——横幅常驻、任务静默停摆）
            if !schedule::start(schedule_rt.clone(), host.clone()) {
                crate::hlog!("[bbc-schedule] 另一实例持有调度锁，本实例进入待接管重试");
            }
            app.manage(schedule_rt);
            app.manage(evo_rt.clone());
            evolution::start(evo_rt, host.clone());
            ext_agent::start(app.handle().clone(), hub, data_dir);
            // 开机自启默认开（2026-12-26）：首次启动自动登记一次，此后跟随用户操作
            autostart::apply_default_on_startup(app.handle());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            sys_open_url,
            deeplink_auth_req_pending,
            deeplink_auth_req_clear,
            http_get_stub,
            win_minimize,
            win_show_main,
            open_devtools,
            // 开机自启（2026-12-09）：三平台原生登录项（autostart.rs）
            autostart::sys_get_autostart,
            autostart::sys_set_autostart,
            badge::win_set_badge,
            agent_commands::session_list,
            agent_commands::session_history,
            agent_commands::session_rollback,
            agent_commands::run_history,
            agent_commands::agent_start_session,
            agent_commands::agent_input,
            agent_commands::agent_switch_model,
            agent_commands::agent_model_context_window,
            agent_commands::agent_set_mode,
            agent_commands::agent_interrupt,
            agent_commands::agent_resume,
            agent_commands::agent_rename,
            agent_commands::agent_stop,
            agent_commands::agent_delete_session,
            agent_commands::session_storage,
            agent_commands::session_cleanup_delete,
            agent_commands::agent_emergency_stop,
            agent_commands::agent_approve,
            agent_commands::agent_reject,
            agent_commands::agent_clarify_respond,
            agent_commands::agent_run_cancel,
            agent_commands::agent_runs_list,
            agent_commands::agent_attach_stat,
            agent_commands::agent_paste_image,
            agent_commands::agent_save_attachment,
            agent_commands::agent_asset_revoke_session,
            agent_commands::sys_reveal_path,
            agent_commands::sys_paths_exist,
            agent_commands::sys_open_path,
            agent_commands::sys_file_preview,
            agent_commands::sys_editors_installed,
            agent_commands::sys_open_with,
            agent_commands::sys_grant_asset_paths,
            agent_commands::sys_read_file_chunk,
            // 聊天文件下载落盘 + 本机副本登记（2026-12-03）
            downloads::sys_downloads_dir,
            downloads::sys_download_file,
            downloads::sys_file_copies_get,
            downloads::sys_file_copy_put,
            downloads::sys_file_copy_forget,
            // 添加项目·Git 仓库（2026-12-28）：壳侧 git clone，进度经 git://clone-* 事件
            git_clone::git_clone_start,
            git_clone::git_clone_cancel,
            agent_commands::memory_list,
            agent_commands::memory_delete,
            agent_commands::memory_forget,
            agent_commands::auth_switch_user,
            agent_commands::workspace_root_get,
            agent_commands::workspace_root_set,
            agent_commands::workspace_root_reset,
            agent_commands::auth_set_token,
            agent_commands::auth_clear_token,
            auth_commands::device_id,
            auth_commands::auth_save_login,
            auth_commands::auth_load_login,
            auth_commands::auth_clear_login,
            auth_commands::auth_accounts_list,
            auth_commands::auth_accounts_upsert,
            auth_commands::auth_accounts_remove,
            auth_commands::auth_accounts_clear_auto,
            auth_commands::auth_login_password_get,
            auth_commands::auth_login_password_set,
            auth_commands::auth_login_password_delete,
            auth_commands::auth_sso_yield,
            agent_commands::workspace_register,
            agent_commands::workspace_list,
            agent_commands::workspace_forget,
            plugin_commands::plugin_write_files,
            plugin_commands::plugin_remove_local,
            plugin_commands::plugin_set_enabled,
            plugin_commands::plugin_local_state,
            plugin_commands::plugin_list_local,
            plugin_commands::hooks_list,
            plugin_commands::hooks_set_disabled,
            plugin_commands::plugin_write_config,
            plugin_commands::plugin_commands_list,
            plugin_commands::plugin_mcp_probe,
            plugin_http::plugin_http_request,
            plugin_ui::plugin_dev_mount,
            plugin_ui::plugin_dev_unmount,
            mcp_commands::mcp_personal_list,
            mcp_commands::mcp_personal_upsert,
            mcp_commands::mcp_personal_remove,
            mcp_commands::mcp_personal_set_enabled,
            mcp_commands::mcp_test_connection,
            // 模型供应商（2026-12-06 模型直连：每人自配，明文存本机）
            ai_provider_commands::ai_provider_list,
            ai_provider_commands::ai_provider_save,
            ai_provider_commands::ai_provider_delete,
            ai_provider_commands::ai_provider_set_default,
            ai_provider_commands::ai_provider_clear_key,
            ai_provider_commands::ai_provider_probe,
            ext_agent::ext_agent_status,
            ext_agent::ext_agent_token_regen,
            // D35 定时任务（纯本地调度）
            schedule::schedule_list,
            schedule::schedule_runs,
            schedule::schedule_create,
            schedule::schedule_update,
            schedule::schedule_delete,
            schedule::schedule_set_enabled,
            schedule::schedule_run_now,
            schedule::schedule_cancel_run,
            schedule::schedule_sync_calendar,
            schedule::schedule_calendar_status,
            // D57 项目进化（壳侧调度 + 收口 + 决策定夺）
            evolution::evolution_list,
            evolution::evolution_get,
            evolution::evolution_issues,
            evolution::evolution_enable,
            evolution::evolution_disable,
            evolution::evolution_update_settings,
            evolution::evolution_pause,
            evolution::evolution_resume,
            evolution::evolution_wake_now,
            evolution::evolution_set_wakeup,
            evolution::evolution_save_docs,
            evolution::evolution_read_doc,
            evolution::evolution_decide,
            evolution::evolution_set_proposal_status,
            evolution::evolution_comment,
            evolution::evolution_reject_proposal,
            evolution::evolution_implement,
            evolution::evolution_suggest_decide,
            evolution::evolution_reject_opportunity,
            evolution::evolution_chat,
            evolution::evolution_cancel_round,
            evolution::workers::project_snapshot,
            evolution::workers::project_issues,
            evolution::workers::project_issue_timeline,
            evolution::workers::project_task_stop,
            evolution::workers::project_task_adjust,
            evolution::workers::project_worker_recent,
            evolution::workers::project_issue_pause,
            evolution::workers::project_issue_resume,
            evolution::workers::project_issue_close,
            evolution::workers::project_issue_reopen,
            evolution::workers::project_issue_priority,
            evolution::workers::project_issue_requirement,
            // 截图（2026-12-09）：start 供主窗按钮/菜单手动唤起；finish/cancel 由覆盖窗调
            screenshot::shot_start,
            screenshot::shot_info,
            screenshot::shot_chunk,
            screenshot::shot_finish,
            screenshot::shot_cancel,
            screenshot::shot_get_hotkey,
            screenshot::shot_set_hotkey,
            screenshot::shot_reset_hotkey,
            screenshot::shot_get_hide_app,
            screenshot::shot_set_hide_app
        ])
        .on_window_event(|window, event| match event {
            // 主窗关闭=隐藏到托盘（托盘就绪才拦截，D01 §3）：Agent 会话/定时任务照常跑，
            // 真退出走托盘菜单「退出」/ macOS ⌘Q
            tauri::WindowEvent::CloseRequested { api, .. }
                if window.label() == "main" && tray::close_to_tray() =>
            {
                api.prevent_close();
                let _ = window.hide();
            }
            // 截图覆盖窗被系统/快捷键直接关掉（Alt+F4、⌘Q 之外的窗口关闭路径）时主窗
            // 得回来——shot_finish/shot_cancel 正常路径已各自恢复，这里兜底；主窗截图前
            // 本就隐在托盘则不拉出来
            tauri::WindowEvent::Destroyed
                if window.label() == "screenshot" && screenshot::main_was_visible() =>
            {
                if let Some(main) = window.app_handle().get_webview_window("main") {
                    let _ = main.show();
                }
            }
            _ => {}
        })
        .build(context)
        .expect("Tauri 应用启动失败");
    app.run(|app, event| {
        // macOS 点 Dock 图标（主窗已隐藏到托盘）→ 拉回主窗；有可见窗口时系统自己处理。
        // Windows/Linux 无此事件：Dock 角色由单实例插件（再点图标=第二实例转发）承担
        #[cfg(target_os = "macos")]
        if let tauri::RunEvent::Reopen {
            has_visible_windows: false,
            ..
        } = event
        {
            tray::show_main(app);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (app, event);
    });
}
