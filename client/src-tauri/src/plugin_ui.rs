//! 插件界面资源协议 `bbc-plugin://`（D45 §6.2）+「从本地目录加载」的开发挂载（§6.5）。
//!
//! 地址：`{scheme}://{host}/{pluginId}/{version}/{path}`——macOS / Linux 是
//! `bbc-plugin://localhost/…`，Windows 是 `http://bbc-plugin.localhost/…`（壳只看路径）。
//! 只出插件来源目录下 `ui/` 的文件，只读；不是 IPC 命令、不受 capabilities 管辖。
//!
//! 两种来源：已装且启用的激活版本目录（版本段必须等于 activeVersion——插件升级后
//! 旧地址自然 404，容器按版本重挂）；开发挂载目录（`plugin_dev_mount`，进程内有效，
//! 同一插件 id 时优先于已装副本）。
//!
//! 导航类请求一律拒（纵深防御，D41 §9.4）：入口 HTML 由主窗口 `fetch` 成文本后以
//! srcdoc 注入，不以协议 URL 直接作 iframe 的 src。判据按引擎分开，2026-12-07 三引擎
//! 实测：Chromium 系发 `Sec-Fetch-*`（看 mode 与 dest）；WebKit（macOS / Linux）不发布
//! 发这组头，只好看 Accept 是否以 `text/html` 开头——取入口的 fetch 带的是 `Accept: */*`，
//! 不受影响。
//!
//! 响应头 `Access-Control-Allow-Origin: *`：沙箱文档发的请求带 `Origin: null`，回主窗口
//! 源或不回都会让 ES module 与 fetch 失败（2026-12-05 Chromium 实测）。协议只出包内
//! 只读静态文件，`*` 无凭证风险。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{json, Value};
use tauri::http::{header, Request, Response, StatusCode};
use tauri::Manager;
use tauri::State;

use crate::agent_bridge::AgentHost;
use crate::plugin_commands::{local_manifest, manifest_dir, valid_plugin_id, valid_version};

/// 协议名（同时是 Windows 下 `{scheme}.localhost` 主机名的前缀）
pub const SCHEME: &str = "bbc-plugin";

/// 开发挂载的版本段（地址与清单里的 activeVersion 都用它）
pub const DEV_VERSION: &str = "dev";

/// 单文件上限（与服务端带界面一档的 16MB 一致）
const MAX_FILE_BYTES: u64 = 16 << 20;

// ── 来源解析 ───────────────────────────────────────────────────────────────

/// 开发挂载表（plugin_id → 目录）。进程内有效：这是给插件作者改完即看的，不做持久化
fn dev_mounts() -> &'static Mutex<HashMap<String, PathBuf>> {
    static MOUNTS: OnceLock<Mutex<HashMap<String, PathBuf>>> = OnceLock::new();
    MOUNTS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn dev_mount_dir(plugin_id: &str) -> Option<PathBuf> {
    dev_mounts().lock().ok()?.get(plugin_id).cloned()
}

/// 全部开发挂载（id → 目录），顺序按 id 升序
/// 登记一条开发挂载（命令入口与单测共用）
pub(crate) fn set_dev_mount(plugin_id: &str, dir: PathBuf) {
    if let Ok(mut m) = dev_mounts().lock() {
        m.insert(plugin_id.to_string(), dir);
    }
}

pub(crate) fn dev_mounts_snapshot() -> Vec<(String, PathBuf)> {
    let Ok(m) = dev_mounts().lock() else {
        return Vec::new();
    };
    let mut v: Vec<(String, PathBuf)> = m.iter().map(|(k, d)| (k.clone(), d.clone())).collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v
}

/// 插件来源目录：开发挂载优先；否则已装且启用的激活版本目录。
/// 返回 (目录, 是否开发挂载)。未装 / 已停用 / id 或版本不合法 → None
pub(crate) fn source_root(
    user_dir: Option<&Path>,
    plugin_id: &str,
    version: &str,
) -> Option<(PathBuf, bool)> {
    if !valid_plugin_id(plugin_id) {
        return None;
    }
    if let Some(dir) = dev_mount_dir(plugin_id) {
        return (version == DEV_VERSION).then_some((dir, true));
    }
    let user_dir = user_dir?;
    if !valid_version(version) {
        return None;
    }
    let root = user_dir.join("eco").join("plugins").join(plugin_id);
    let state = crate::plugin_commands::read_state(&root);
    let active = state
        .get("activeVersion")
        .and_then(Value::as_str)
        .unwrap_or("");
    let enabled = state
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    (enabled && !active.is_empty() && active == version).then(|| (root.join(active), false))
}

// ── 请求判据 ───────────────────────────────────────────────────────────────

/// 导航类请求判定（见模块注释）。有 `Sec-Fetch-*` 时只认它，没有时才看 Accept
pub(crate) fn is_navigation(headers: &tauri::http::HeaderMap) -> bool {
    let fetch = |k: &str| {
        headers
            .get(k)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim().to_ascii_lowercase())
    };
    let mode = fetch("sec-fetch-mode");
    let dest = fetch("sec-fetch-dest");
    if mode.as_deref() == Some("navigate") || mode.as_deref() == Some("nested-navigate") {
        return true;
    }
    if dest
        .as_deref()
        .is_some_and(|d| matches!(d, "document" | "iframe" | "embed" | "object"))
    {
        return true;
    }
    if mode.is_some() || dest.is_some() {
        return false;
    }
    headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|a| a.trim_start().to_ascii_lowercase().starts_with("text/html"))
}

fn mime_of(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json; charset=utf-8",
        "txt" | "md" => "text/plain; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" | "avif" => "image/webp",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "wasm" => "application/wasm",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "ogg" => "audio/ogg",
        "wav" => "audio/wav",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

fn respond(status: StatusCode, ctype: &'static str, body: Vec<u8>) -> Response<Vec<u8>> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, ctype)
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CACHE_CONTROL, "no-store")
        .body(body)
        .expect("build response")
}

fn text(status: StatusCode, msg: &str) -> Response<Vec<u8>> {
    respond(status, "text/plain; charset=utf-8", msg.as_bytes().to_vec())
}

/// 协议处理（纯函数，便于单测）。`resolve(plugin_id, version)` 给出来源目录。
/// 路径形如 `/{pluginId}/{version}/{rest}`，rest 必须落在 `ui/` 下
pub(crate) fn serve(
    request: &Request<Vec<u8>>,
    resolve: &dyn Fn(&str, &str) -> Option<(PathBuf, bool)>,
) -> Response<Vec<u8>> {
    if !matches!(request.method().as_str(), "GET" | "HEAD") {
        return text(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    }
    if is_navigation(request.headers()) {
        return text(StatusCode::FORBIDDEN, "navigation is not allowed");
    }
    let path = request.uri().path();
    let mut parts = path.trim_start_matches('/').splitn(3, '/');
    let (Some(plugin_id), Some(version), rest) = (parts.next(), parts.next(), parts.next()) else {
        return text(StatusCode::NOT_FOUND, "not found");
    };
    let Some(rest) = rest else {
        return text(StatusCode::NOT_FOUND, "not found");
    };
    let Some((root, _is_dev)) = resolve(plugin_id, version) else {
        return text(StatusCode::NOT_FOUND, "not found");
    };
    if rest.is_empty()
        || !rest.starts_with("ui/")
        || rest.starts_with('/')
        || rest.contains('\\')
        || rest.split('/').any(|seg| seg == "..")
    {
        return text(StatusCode::FORBIDDEN, "forbidden");
    }
    let file = root.join(rest);
    // 符号链接逃逸：解析后的真实路径必须仍在 ui/ 下（两侧都 canonicalize——macOS 的
    // /var 与 /private/var 是同一处，只规范化一侧会误判）
    let Ok(ui_real) = root.join("ui").canonicalize() else {
        return text(StatusCode::NOT_FOUND, "not found");
    };
    let Ok(file_real) = file.canonicalize() else {
        return text(StatusCode::NOT_FOUND, "not found");
    };
    if !file_real.starts_with(&ui_real) {
        return text(StatusCode::FORBIDDEN, "forbidden");
    }
    let meta = match std::fs::metadata(&file_real) {
        Ok(m) if m.is_file() => m,
        _ => return text(StatusCode::NOT_FOUND, "not found"),
    };
    if meta.len() > MAX_FILE_BYTES {
        return text(StatusCode::PAYLOAD_TOO_LARGE, "file too large");
    }
    match std::fs::read(&file_real) {
        Ok(bytes) => {
            let body = if request.method() == "HEAD" {
                Vec::new()
            } else {
                bytes
            };
            respond(StatusCode::OK, mime_of(rest), body)
        }
        Err(_) => text(StatusCode::NOT_FOUND, "not found"),
    }
}

/// 挂到构建链上（D45 §8：只读、不是 IPC 命令）。来源目录经 AgentHost 取当前用户数据目录
pub fn register(builder: tauri::Builder<tauri::Wry>) -> tauri::Builder<tauri::Wry> {
    builder.register_asynchronous_uri_scheme_protocol(SCHEME, move |ctx, request, responder| {
        let host: Option<State<'_, Arc<AgentHost>>> = ctx.app_handle().try_state();
        let user_dir = host.as_ref().and_then(|h| h.user_data_dir().ok());
        let resolve =
            |plugin_id: &str, version: &str| source_root(user_dir.as_deref(), plugin_id, version);
        let resp = serve(&request, &resolve);
        let status = resp.status();
        if status != StatusCode::OK {
            // 非 200 才记：导航被拒、路径越界、升级后旧地址 404——排障时都要能看到
            crate::hlog!(
                "[plugin-ui] {} {} -> {}",
                request.method(),
                request.uri().path(),
                status.as_u16()
            );
        }
        responder.respond(resp);
    })
}

// ── 从本地目录加载（D45 决策 9 / §6.5） ──────────────────────────────────────

/// 开发挂载：选一个本地目录作为清单与 `ui/` 的来源，免打包、改完文件刷新即见。
/// 目录里须有清单（三目录名任一），`name` 即插件 id；同一 id 已挂载则覆盖。
/// 已装的同一个插件被它遮蔽（资源与转发都走挂载目录）直到卸载挂载或重启
#[tauri::command(async)]
pub fn plugin_dev_mount(app: tauri::AppHandle, dir: String) -> Result<Value, String> {
    let root = PathBuf::from(&dir);
    if !root.is_dir() {
        return Err(format!("目录不存在: {dir}"));
    }
    let Some(mdir) = manifest_dir(&root) else {
        return Err(
            "目录里没有插件清单（.bbc-plugin / .claude-plugin / .zcode-plugin 下的 plugin.json）"
                .into(),
        );
    };
    let text = std::fs::read_to_string(root.join(mdir).join("plugin.json"))
        .map_err(|e| format!("清单读取失败: {e}"))?;
    let raw: Value = serde_json::from_str(&text).map_err(|e| format!("清单解析失败: {e}"))?;
    let plugin_id = raw
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| valid_plugin_id(s))
        .ok_or_else(|| "清单 name 非法（小写字母数字与 . _ -，字母数字开头，≤64）".to_string())?
        .to_string();
    set_dev_mount(&plugin_id, root.clone());
    let summary = dev_summary(&plugin_id);
    let _ = app.emit_changed(&plugin_id, "mount");
    Ok(summary)
}

#[tauri::command(async)]
pub fn plugin_dev_unmount(app: tauri::AppHandle, plugin_id: String) -> Result<(), String> {
    let removed = dev_mounts()
        .lock()
        .map_err(|_| "挂载表不可用".to_string())?
        .remove(&plugin_id)
        .is_some();
    if !removed {
        return Err("该插件没有开发挂载".into());
    }
    let _ = app.emit_changed(&plugin_id, "unmount");
    Ok(())
}

/// 挂载条目（与本机清单同形状；activeVersion=dev，devSource=目录）
pub(crate) fn dev_summary(plugin_id: &str) -> Value {
    let Some(dir) = dev_mount_dir(plugin_id) else {
        return Value::Null;
    };
    json!({
        "pluginId": plugin_id,
        "enabled": true,
        "activeVersion": DEV_VERSION,
        "versions": [DEV_VERSION],
        "manifest": local_manifest(&dir, plugin_id, DEV_VERSION),
        "readme": crate::plugin_commands::read_local_readme(&dir),
        "devSource": dir.display().to_string(),
    })
}

/// 把本机清单与开发挂载合并（`plugin_list_local` 用）：同一 id 挂载优先——清单与
/// README 换成挂载目录的，并带 devSource；没装的直接成为一条「已装」条目
pub(crate) fn merge_dev_mounts(mut list: Vec<Value>) -> Vec<Value> {
    let Ok(mounts) = dev_mounts().lock() else {
        return list;
    };
    let ids: Vec<String> = mounts.keys().cloned().collect();
    drop(mounts);
    for id in ids {
        let summary = dev_summary(&id);
        if summary.is_null() {
            continue;
        }
        match list.iter_mut().find(|e| e["pluginId"] == id) {
            Some(e) => {
                // 整条按挂载目录走：资源地址与转发都以 dev 为版本段（来源解析只认它）
                e["activeVersion"] = json!(DEV_VERSION);
                e["versions"] = json!([DEV_VERSION]);
                e["manifest"] = summary["manifest"].clone();
                e["readme"] = summary["readme"].clone();
                e["devSource"] = summary["devSource"].clone();
            }
            None => list.push(summary),
        }
    }
    list
}

/// 装载变化通知的统一出口（`plugin://changed`：视图注册表据此重取）
pub(crate) trait ChangeEmitter {
    fn emit_changed(&self, plugin_id: &str, kind: &str) -> Result<(), String>;
}

impl ChangeEmitter for tauri::AppHandle {
    fn emit_changed(&self, plugin_id: &str, kind: &str) -> Result<(), String> {
        use tauri::Emitter;
        self.emit(
            "plugin://changed",
            json!({ "pluginId": plugin_id, "kind": kind }),
        )
        .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri::http::{header, Method};

    /// 临时目录（按用例名隔离；进程级前缀避免与别的测试串目录）
    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .join(format!("bbc-plugin-ui-test-{}", std::process::id()))
            .join(tag);
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn put(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    fn req(
        method: Method,
        uri: &str,
        headers: &[(&'static str, &'static str)],
    ) -> Request<Vec<u8>> {
        let mut b = Request::builder().method(method).uri(uri);
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        b.body(Vec::new()).unwrap()
    }

    /// 已装插件的最小目录树：state + ui/ 两个文本文件 + ui 外的一个私密文件
    fn fixture(tag: &str, id: &str) -> (PathBuf, PathBuf) {
        let user = scratch(tag);
        let root = user.join("eco/plugins").join(id).join("1.0.0");
        put(&root.join("ui/app/index.html"), "<p>hello</p>");
        put(&root.join("ui/app/style.css"), "body{}");
        std::fs::write(root.join("ui/app/blob.dat"), [0u8, 255]).unwrap();
        put(&root.join("secret.txt"), "top secret");
        put(
            &user.join("eco/plugins").join(id).join("plugin-state.json"),
            r#"{"activeVersion":"1.0.0","enabled":true}"#,
        );
        (user, root)
    }

    fn resolved(root: &Path) -> impl Fn(&str, &str) -> Option<(PathBuf, bool)> + '_ {
        move |_, _| Some((root.to_path_buf(), false))
    }

    fn body_of(resp: &Response<Vec<u8>>) -> String {
        String::from_utf8(resp.body().clone()).unwrap()
    }

    #[test]
    fn 资源协议_只出_ui_下的文件() {
        let (_user, root) = fixture("serve-ok", "demo-serve");
        let r = resolved(&root);
        let resp = serve(
            &req(
                Method::GET,
                "/demo-app/1.0.0/ui/app/index.html",
                &[("accept", "*/*")],
            ),
            &r,
        );
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(body_of(&resp), "<p>hello</p>");
        assert_eq!(
            resp.headers().get(header::CONTENT_TYPE).unwrap(),
            "text/html; charset=utf-8"
        );
        // 沙箱文档的请求带 Origin: null——必须回 *，否则 ES module 与 fetch 全挂
        assert_eq!(
            resp.headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .unwrap(),
            "*"
        );
        assert_eq!(
            resp.headers().get(header::X_CONTENT_TYPE_OPTIONS).unwrap(),
            "nosniff"
        );

        let css = serve(
            &req(Method::GET, "/demo-app/1.0.0/ui/app/style.css", &[]),
            &r,
        );
        assert_eq!(
            css.headers().get(header::CONTENT_TYPE).unwrap(),
            "text/css; charset=utf-8"
        );
        let unknown = serve(
            &req(Method::GET, "/demo-app/1.0.0/ui/app/blob.dat", &[]),
            &r,
        );
        assert_eq!(
            unknown.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/octet-stream"
        );
    }

    #[test]
    fn 资源协议_拒绝导航类请求() {
        let (_user, root) = fixture("serve-nav", "demo-serve");
        let r = resolved(&root);
        let uri = "/demo-app/1.0.0/ui/app/index.html";
        let get = |headers: &[(&'static str, &'static str)]| {
            serve(&req(Method::GET, uri, headers), &r).status()
        };
        // Chromium：顶层导航 / 内嵌导航
        assert_eq!(
            get(&[
                ("sec-fetch-mode", "navigate"),
                ("sec-fetch-dest", "document")
            ]),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            get(&[
                ("sec-fetch-mode", "nested-navigate"),
                ("sec-fetch-dest", "iframe")
            ]),
            StatusCode::FORBIDDEN
        );
        assert_eq!(get(&[("sec-fetch-dest", "iframe")]), StatusCode::FORBIDDEN);
        // WebKit 不发 Sec-Fetch-*：只好看 Accept
        assert_eq!(
            get(&[("accept", " text/html,application/xhtml+xml")]),
            StatusCode::FORBIDDEN
        );
        // 取入口的 fetch：Accept: */*
        assert_eq!(get(&[("accept", "*/*")]), StatusCode::OK);
        // 子资源：Chromium 的 cors / no-cors 与各种 dest 都不是导航
        for (mode, dest) in [
            ("cors", "empty"),
            ("no-cors", "script"),
            ("no-cors", "style"),
            ("no-cors", "image"),
            ("same-origin", "worker"),
        ] {
            let m: &str = mode;
            let d: &str = dest;
            assert_eq!(
                get(&[
                    ("sec-fetch-mode", m),
                    ("sec-fetch-dest", d),
                    ("accept", "*/*")
                ]),
                StatusCode::OK,
                "{mode}/{dest}"
            );
        }
        // 有 Sec-Fetch-* 但不是导航时，Accept 写 text/html 也不拒（以引擎给的为准）
        assert_eq!(
            get(&[
                ("sec-fetch-mode", "cors"),
                ("sec-fetch-dest", "empty"),
                ("accept", "text/html")
            ]),
            StatusCode::OK
        );
    }

    #[test]
    fn 资源协议_方法与路径边界() {
        let (_user, root) = fixture("serve-edge", "demo-serve");
        let r = resolved(&root);
        let status = |m: Method, uri: &str| serve(&req(m, uri, &[("accept", "*/*")]), &r).status();
        assert_eq!(
            status(Method::POST, "/demo-app/1.0.0/ui/app/index.html"),
            StatusCode::METHOD_NOT_ALLOWED
        );
        // HEAD：头齐全、无正文
        let head = serve(
            &req(Method::HEAD, "/demo-app/1.0.0/ui/app/index.html", &[]),
            &r,
        );
        assert_eq!(head.status(), StatusCode::OK);
        assert!(head.body().is_empty());
        // 上溯、逃出 ui/、反斜杠
        assert_eq!(
            status(Method::GET, "/demo-app/1.0.0/ui/../secret.txt"),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            status(Method::GET, "/demo-app/1.0.0/ui/app/../../secret.txt"),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            status(Method::GET, "/demo-app/1.0.0/secret.txt"),
            StatusCode::FORBIDDEN
        );
        // 不做百分号解码：编码过的上溯段只是个不存在的文件名
        assert_eq!(
            status(Method::GET, "/demo-app/1.0.0/ui/%2e%2e/secret.txt"),
            StatusCode::NOT_FOUND
        );
        // 不存在 / 目录 / 空路径
        assert_eq!(
            status(Method::GET, "/demo-app/1.0.0/ui/app/missing.html"),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            status(Method::GET, "/demo-app/1.0.0/ui/app"),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            status(Method::GET, "/demo-app/1.0.0/ui/"),
            StatusCode::NOT_FOUND
        );
        // 地址段不足
        assert_eq!(status(Method::GET, "/demo-app"), StatusCode::NOT_FOUND);
        // 未装 / 已停用（来源解析不到）
        let none = |_: &str, _: &str| None;
        assert_eq!(
            serve(
                &req(Method::GET, "/demo-app/1.0.0/ui/app/index.html", &[]),
                &none
            )
            .status(),
            StatusCode::NOT_FOUND
        );
    }

    #[cfg(unix)]
    #[test]
    fn 资源协议_符号链接逃逸被拒() {
        let (_user, root) = fixture("serve-symlink", "demo-serve");
        std::os::unix::fs::symlink(root.join("secret.txt"), root.join("ui/leak.txt")).unwrap();
        let r = resolved(&root);
        let resp = serve(
            &req(
                Method::GET,
                "/demo-app/1.0.0/ui/leak.txt",
                &[("accept", "*/*")],
            ),
            &r,
        );
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    #[test]
    fn 来源解析_版本与启停() {
        let (user, root) = fixture("source-installed", "demo-installed");
        assert_eq!(
            source_root(Some(&user), "demo-installed", "1.0.0"),
            Some((root.clone(), false))
        );
        // 版本段须等于 activeVersion：插件升级后旧地址自然 404
        assert_eq!(source_root(Some(&user), "demo-installed", "1.0.1"), None);
        // id / 版本不合法
        assert_eq!(source_root(Some(&user), "../demo-app", "1.0.0"), None);
        assert_eq!(source_root(Some(&user), "demo-installed", "latest"), None);
        // 未登录（没有用户数据目录）
        assert_eq!(source_root(None, "demo-absent", "1.0.0"), None);
        // 停用后资源不可取
        put(
            &user.join("eco/plugins/demo-installed/plugin-state.json"),
            r#"{"activeVersion":"1.0.0","enabled":false}"#,
        );
        assert_eq!(source_root(Some(&user), "demo-installed", "1.0.0"), None);
    }

    #[test]
    fn 来源解析_开发挂载优先() {
        let dir = scratch("source-dev");
        put(&dir.join("ui/x/index.html"), "<p>dev</p>");
        // 用带随机后缀的 id：挂载表是进程级的，不能与别的用例撞
        let id = "dev-only".to_string();
        set_dev_mount(&id, dir.clone());
        assert_eq!(
            source_root(None, &id, DEV_VERSION),
            Some((dir.clone(), true))
        );
        // 挂载目录只认版本段 dev
        assert_eq!(source_root(None, &id, "1.0.0"), None);
        let r = |_: &str, _: &str| Some((dir.clone(), true));
        let resp = serve(
            &req(
                Method::GET,
                &format!("/{id}/{DEV_VERSION}/ui/x/index.html"),
                &[("accept", "*/*")],
            ),
            &r,
        );
        assert_eq!(body_of(&resp), "<p>dev</p>");
    }

    #[test]
    fn 开发挂载_遮蔽已装副本并合并进本机清单() {
        let (user, root) = fixture("mount-merge", "demo-mount");
        put(
            &root.join(".bbc-plugin/plugin.json"),
            r#"{"name":"demo-mount","version":"1.0.0","description":"d"}"#,
        );
        let list = merge_dev_mounts(crate::plugin_commands::scan_local_plugins(
            &user.join("eco/plugins"),
        ));
        let own = list
            .iter()
            .find(|e| e["pluginId"] == "demo-mount")
            .expect("本机扫描应含已装副本");
        assert!(own.get("devSource").is_none());

        let dir = scratch("mount-merge-dev");
        put(
            &dir.join(".bbc-plugin/plugin.json"),
            r#"{"name":"demo-mount","version":"1.0.0","description":"dev copy","bbc":{"ui":{"views":[{"id":"a","title":"A","placement":"dock","entry":"ui/a/index.html"}]}}}"#,
        );
        put(&dir.join("ui/a/index.html"), "<p>a</p>");
        set_dev_mount("demo-mount", dir.clone());
        let list = merge_dev_mounts(crate::plugin_commands::scan_local_plugins(
            &user.join("eco/plugins"),
        ));
        let own = list
            .iter()
            .find(|e| e["pluginId"] == "demo-mount")
            .expect("合并后应仍在");
        assert_eq!(own["devSource"], dir.display().to_string());
        assert_eq!(own["manifest"]["description"], "dev copy");
        assert_eq!(own["manifest"]["components"]["ui"], 1);
        assert_eq!(own["activeVersion"], DEV_VERSION); // 整条按挂载目录走
                                                       // 没装的插件：挂载直接成为一条「已装」条目
        let solo = scratch("mount-solo");
        put(
            &solo.join(".bbc-plugin/plugin.json"),
            r#"{"name":"solo-dev","version":"0.0.1","description":"solo"}"#,
        );
        set_dev_mount("solo-dev", solo.clone());
        let list = merge_dev_mounts(vec![]);
        let solo = list
            .iter()
            .find(|e| e["pluginId"] == "solo-dev")
            .expect("没装的挂载应成为一条条目");
        assert_eq!(solo["activeVersion"], DEV_VERSION);
        assert_eq!(solo["enabled"], true);
        assert!(solo.get("manifest").is_some());
    }

    /// 本机清单的界面块（D45 §4）：视图带默认值、图标转 data URL、后端地址声明原样透出；
    /// 不合法的视图被丢掉
    #[test]
    fn 本机清单_界面块带默认值与图标() {
        let ver = scratch("manifest-ui");
        put(
            &ver.join(".bbc-plugin/plugin.json"),
            r#"{"name":"expense-plus","version":"1.0.0","description":"d","bbc":{"ui":{
                "views":[
                    {"id":"expense","title":"报销","icon":"ui/icons/i.svg","placement":"nav","entry":"ui/expense/index.html","nav":"hidden"},
                    {"id":"todo","title":"我的待办","placement":"dock","entry":"ui/todo/index.html","order":10,"defaultVisible":false},
                    {"placement":"nav","entry":"ui/x.html"},
                    {"id":"bad2","title":"坏落位","placement":"panel","entry":"ui/x.html"}
                ],
                "api":{"baseUrl":"http://oa.internal:8080/api","allowedPaths":["/v1/"],"scopes":["expense:read"]},
                "bbcApi":{"allow":["/directory/"]}}}}"#,
        );
        put(
            &ver.join("ui/icons/i.svg"),
            "<svg xmlns=\"http://www.w3.org/2000/svg\"/>",
        );
        put(&ver.join("ui/expense/index.html"), "<p>e</p>");
        put(&ver.join("ui/todo/index.html"), "<p>t</p>");
        let m = local_manifest(&ver, "expense-plus", "1.0.0");
        assert_eq!(m["components"]["ui"], 2);
        let v = &m["ui"]["views"];
        assert_eq!(v[0]["id"], "expense");
        assert_eq!(v[0]["nav"], "hidden");
        assert_eq!(v[0]["order"], 0);
        assert_eq!(v[0]["defaultVisible"], true);
        assert_eq!(v[0]["entry"], "ui/expense/index.html");
        assert!(
            v[0]["iconDataUrl"]
                .as_str()
                .unwrap()
                .starts_with("data:image/svg+xml;base64,"),
            "图标应转成 data URL"
        );
        assert_eq!(v[1]["order"], 10);
        assert_eq!(v[1]["defaultVisible"], false);
        assert_eq!(v[1]["nav"], "auto");
        assert!(v[1].get("iconDataUrl").is_none());
        assert_eq!(m["ui"]["hasApi"], true);
        assert_eq!(m["ui"]["apiBaseUrl"], "http://oa.internal:8080/api");
        assert_eq!(m["ui"]["apiAllowedPaths"][0], "/v1/");
        assert_eq!(m["ui"]["apiScopes"][0], "expense:read");
        assert_eq!(m["ui"]["bbcApiAllow"][0], "/directory/");

        // 没有界面块的插件：components.ui=0、不带 ui 键
        let plain = scratch("manifest-plain");
        put(
            &plain.join(".bbc-plugin/plugin.json"),
            r#"{"name":"p","version":"1.0.0","description":"d"}"#,
        );
        let m = local_manifest(&plain, "p", "1.0.0");
        // 没有界面块时不带 ui 键（与服务端快照省略同形；现有清单形状测试按整对象比对）
        assert_eq!(m["components"]["ui"].as_u64().unwrap_or(0), 0);
        assert!(m.get("ui").is_none());
    }
}
