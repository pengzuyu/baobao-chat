//! 插件页面的出站转发（D45 决策 11 / §6.7）。
//!
//! 页面不持任何票：桥收到 `bbc/request { target: 'plugin' }` 后由主窗口调本命令，
//! 壳带本地换来的委托票直接请求插件清单声明的后端地址。每次请求在这里把关：
//!   1. 插件已装且启用（或处于开发挂载）；
//!   2. 清单声明了 `ui.api.baseUrl`，地址规则在壳里复跑一遍（上传的插件另拒环回 /
//!      链路本地 / 云元数据；开发挂载放行环回——开发后端通常就在本机）；
//!   3. 路径规范化 + `allowedPaths` 前缀，拼出的目标必须仍在 baseUrl 下；
//!   4. 页面自带的请求头过白名单——`authorization` / `cookie` / `host` 等出现即拒；
//!   5. 取票（单独一批换，见 `AgentHost::plugin_ticket`）；
//!   6. 发出：不带 cookie、**不跟随重定向**（跟随会把票带到别的 host）。
//! 票与 MCP 车道同形（`client_id = bbc-agent`、`act.sub = desktop-{did}`），应用后端
//! 按 `aud` 区分来源。

use std::collections::HashMap;
use std::io::Read;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde::Deserialize;
use serde_json::{json, Value};
use tauri::State;
use url::Url;

use crate::agent_bridge::AgentHost;
use crate::plugin_commands::{read_plugin_json, read_state, valid_plugin_id};
use crate::plugin_ui::dev_mount_dir;

type Host<'a> = State<'a, Arc<AgentHost>>;

/// 请求体上限（D41 §4.2 限额沿用）
const MAX_BODY_BYTES: usize = 8 << 20;
/// 响应体上限（要过 IPC 回主窗口；超限报错不截断）
const MAX_RESP_BYTES: usize = 32 << 20;
const TIMEOUT: Duration = Duration::from_secs(60);
/// 单插件并发上限
const MAX_INFLIGHT: usize = 8;

// 错误码前缀：前端桥据此映射错误文案（`{CODE}: 说明`）
pub const E_REQUEST: &str = "EREQUEST"; // 请求本身不合规（目的地 / 路径 / 请求头 / 方法）
pub const E_NOAUTH: &str = "ENOAUTH"; // 没有身份票（未登录 / 换票失败）
pub const E_UNREACH: &str = "EUNREACH"; // 后端不可达
pub const E_TIMEOUT: &str = "ETIMEOUT";
pub const E_TOO_LARGE: &str = "ETOOLARGE";
pub const E_BUSY: &str = "EBUSY";

const ALLOWED_METHODS: [&str; 7] = ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginHttpRequest {
    plugin_id: String,
    method: String,
    /// 路径（含 query），相对于清单里的 baseUrl
    path: String,
    #[serde(default)]
    headers: Option<HashMap<String, String>>,
    /// 请求体：文本原样；二进制用 body_b64（两者都给时以 body 为准）
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    body_b64: Option<String>,
}

/// 清单里的后端地址声明
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiTarget {
    pub base_url: String,
    pub allowed_paths: Vec<String>,
    pub scopes: Vec<String>,
}

// ── 清单读取 ───────────────────────────────────────────────────────────────

/// baseUrl 的壳侧规则（与服务端校验器同口径）。allow_loopback 仅开发挂载为 true
fn valid_base_url(s: &str, allow_loopback: bool) -> bool {
    let Ok(u) = Url::parse(s) else {
        return false;
    };
    if !matches!(u.scheme(), "http" | "https") || s.contains("${") || s.len() > 2048 {
        return false;
    }
    if u.query().is_some()
        || u.fragment().is_some()
        || !u.username().is_empty()
        || u.password().is_some()
    {
        return false;
    }
    let Some(host) = u.host_str() else {
        return false;
    };
    !host.is_empty() && (allow_loopback || !is_local_only_host(host))
}

fn str_list(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// 来源目录的清单里声明了后端地址 → 目标。没声明 / 声明不合法 → None（不合法的记一条日志）
/// `views` 为空时 `api` 不生效（与服务端「只写 api 不写视图 → 拒」同口径）
pub(crate) fn api_of(dir: &Path, is_dev: bool) -> Option<ApiTarget> {
    let raw = read_plugin_json(dir)?;
    let views = raw
        .get("bbc")
        .and_then(|b| b.get("ui"))
        .and_then(|u| u.get("views"))
        .and_then(Value::as_array)
        .map(|a| !a.is_empty())
        .unwrap_or(false);
    let api = raw
        .get("bbc")
        .and_then(|b| b.get("ui"))
        .and_then(|u| u.get("api"))?;
    let base = api.get("baseUrl").and_then(Value::as_str).unwrap_or("");
    if base.is_empty() {
        return None;
    }
    if !views || !valid_base_url(base, is_dev) {
        crate::hlog!("[plugin-proxy] 后端地址声明不生效（视图为空或地址不合法）: {base}");
        return None;
    }
    Some(ApiTarget {
        base_url: base.to_string(),
        allowed_paths: str_list(api.get("allowedPaths")),
        scopes: str_list(api.get("scopes")),
    })
}

/// 已装且启用、声明了后端地址的插件 → (audience = baseUrl, scopes)。
/// 换票的受众清单每次现算（盘上事实即受众）：装 / 卸 / 启禁后不用另挂重算钩子，
/// 卸载后剩下的票最多再活一代就过期。开发挂载的地址也在内（环回放行）
pub fn api_targets(user_dir: &Path) -> Vec<(String, Vec<String>)> {
    let plugins_dir = user_dir.join("eco/plugins");
    let installed = crate::plugin_commands::scan_local_plugins(&plugins_dir);
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    let mut push = |t: ApiTarget| {
        if !out.iter().any(|(a, _)| *a == t.base_url) {
            out.push((t.base_url, t.scopes));
        }
    };
    for e in &installed {
        if e["enabled"].as_bool() == Some(false) {
            continue;
        }
        let (Some(id), Some(ver)) = (e["pluginId"].as_str(), e["activeVersion"].as_str()) else {
            continue;
        };
        // 开发挂载遮蔽已装副本
        let dev = dev_mount_dir(id);
        let dir = dev
            .clone()
            .unwrap_or_else(|| plugins_dir.join(id).join(ver));
        if let Some(t) = api_of(&dir, dev.is_some()) {
            push(t);
        }
    }
    // 只在开发挂载里、本机没装的插件
    for (id, dir) in crate::plugin_ui::dev_mounts_snapshot() {
        if !installed.iter().any(|e| e["pluginId"] == id.as_str()) {
            if let Some(t) = api_of(&dir, true) {
                push(t);
            }
        }
    }
    out
}

/// 插件来源目录（转发用）：开发挂载优先，否则已装且启用的激活版本目录
pub(crate) fn plugin_source(host: &AgentHost, plugin_id: &str) -> Result<(PathBuf, bool), String> {
    if !valid_plugin_id(plugin_id) {
        return Err(format!("{E_REQUEST}: plugin_id 非法"));
    }
    if let Some(dir) = dev_mount_dir(plugin_id) {
        return Ok((dir, true));
    }
    let root = host
        .user_data_dir()?
        .join("eco")
        .join("plugins")
        .join(plugin_id);
    let state = read_state(&root);
    let active = state
        .get("activeVersion")
        .and_then(Value::as_str)
        .unwrap_or("");
    if active.is_empty() {
        return Err("EUNINSTALLED: 插件未安装".into());
    }
    if state.get("enabled").and_then(Value::as_bool) == Some(false) {
        return Err("EDISABLED: 插件已停用".into());
    }
    Ok((root.join(active), false))
}

// ── 规则（纯函数） ──────────────────────────────────────────────────────────

/// 环回 / 链路本地 / 未指定地址（云元数据 169.254.169.254 落在链路本地段）。
/// 服务端校验器 `isLocalOnlyHost` 的同口径
pub(crate) fn is_local_only_host(host: &str) -> bool {
    if host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    let Ok(ip) = host.parse::<IpAddr>() else {
        return false;
    };
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_unspecified() || is_link_local_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return v4.is_loopback() || v4.is_unspecified() || is_link_local_v4(v4);
            }
            v6.is_loopback() || v6.is_unspecified() || v6.is_unicast_link_local()
        }
    }
}

fn is_link_local_v4(v4: std::net::Ipv4Addr) -> bool {
    let o = v4.octets();
    o[0] == 169 && o[1] == 254
}

/// 把清单 baseUrl 与页面给的路径拼成目标地址，并核对仍在 baseUrl 下、落在允许的
/// 路径前缀内。路径须以 `/` 开头，不许反斜杠、fragment、`..` / `.` 段与前导 `//`
pub(crate) fn build_url(base_url: &str, path: &str, allowed: &[String]) -> Result<Url, String> {
    let bad = |msg: &str| format!("{E_REQUEST}: {msg}");
    if !path.starts_with('/') || path.contains('\\') || path.contains('#') {
        return Err(bad("path 须以 / 开头，不含反斜杠与 #"));
    }
    let path_only = path.split('?').next().unwrap_or("");
    if path_only.starts_with("//") || path_only.split('/').any(|s| s == ".." || s == ".") {
        return Err(bad("path 含非法段"));
    }
    let base = Url::parse(base_url).map_err(|e| bad(&format!("baseUrl 不可解析: {e}")))?;
    let full = Url::parse(&format!("{base_url}{path}"))
        .map_err(|e| bad(&format!("目标地址不可解析: {e}")))?;
    if full.scheme() != base.scheme()
        || full.host_str() != base.host_str()
        || full.port_or_known_default() != base.port_or_known_default()
        || !full.path().starts_with(base.path())
    {
        return Err(bad("目标地址不在声明的 baseUrl 下"));
    }
    if !allowed.is_empty() && !allowed.iter().any(|p| full.path().starts_with(p.as_str())) {
        return Err(bad("路径不在清单允许的范围内"));
    }
    Ok(full)
}

/// 页面自带的请求头过白名单：常规内容协商头与自定义 `x-*`；身份由宿主带，Cookie /
/// Host / Referer 等由宿主定，`x-bbc-*` 是平台保留——出现即拒，不静默丢弃
pub(crate) fn filter_headers(
    input: Option<HashMap<String, String>>,
) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    for (k, v) in input.unwrap_or_default() {
        let lk = k.trim().to_ascii_lowercase();
        let ok = matches!(
            lk.as_str(),
            "content-type"
                | "accept"
                | "accept-language"
                | "cache-control"
                | "if-none-match"
                | "if-modified-since"
                | "range"
        ) || (lk.starts_with("x-") && !lk.starts_with("x-bbc-"));
        if lk.is_empty() || !ok {
            return Err(format!(
                "{E_REQUEST}: 不允许的请求头 `{k}`（身份由宿主携带，Cookie / Host 等由宿主决定）"
            ));
        }
        if v.contains('\r') || v.contains('\n') {
            return Err(format!("{E_REQUEST}: 请求头 `{k}` 的值含换行"));
        }
        out.push((lk, v));
    }
    Ok(out)
}

fn decode_body(body: Option<String>, body_b64: Option<String>) -> Result<Vec<u8>, String> {
    let bytes = match (body, body_b64) {
        (Some(t), _) => t.into_bytes(),
        (None, Some(b)) => base64::engine::general_purpose::STANDARD
            .decode(&b)
            .map_err(|e| format!("{E_REQUEST}: body_b64 解码失败: {e}"))?,
        (None, None) => Vec::new(),
    };
    if bytes.len() > MAX_BODY_BYTES {
        return Err(format!(
            "{E_TOO_LARGE}: 请求体超限（>{}MB）",
            MAX_BODY_BYTES >> 20
        ));
    }
    Ok(bytes)
}

fn read_capped(r: impl Read, max: usize) -> Result<Vec<u8>, String> {
    let mut buf = Vec::new();
    r.take(max as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("{E_UNREACH}: 响应读取中断: {e}"))?;
    if buf.len() > max {
        return Err(format!("{E_TOO_LARGE}: 响应体超限（>{}MB）", max >> 20));
    }
    Ok(buf)
}

/// 响应头里不回给页面的：Set-Cookie（会话不应跨到页面）、逐跳头，以及与回传正文
/// 对不上的长度头（正文按文本或 base64 回给主窗口，长度已不是后端给的那个）
fn is_hop_header(name: &str) -> bool {
    matches!(
        name,
        "set-cookie"
            | "connection"
            | "keep-alive"
            | "transfer-encoding"
            | "upgrade"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "trailer"
            | "te"
            | "content-length"
    )
}

fn map_send_err(e: reqwest::Error) -> String {
    if e.is_timeout() {
        format!("{E_TIMEOUT}: 后端在 {}s 内没有回应", TIMEOUT.as_secs())
    } else {
        format!("{E_UNREACH}: 后端不可达: {e}")
    }
}

/// 发请求（阻塞 HTTP；调用方须在独立 OS 线程里跑——reqwest::blocking 的内部 runtime
/// 不能在 Tauri 的 async 命令线程上创建/销毁）
pub(crate) fn send(
    method: &str,
    url: &str,
    headers: Vec<(String, String)>,
    ticket: &str,
    body: Vec<u8>,
) -> Result<Value, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(TIMEOUT)
        // 跟随重定向会把票带到别的 host；3xx 原样回给页面，由页面决定
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("{E_UNREACH}: {e}"))?;
    let method =
        reqwest::Method::from_bytes(method.as_bytes()).map_err(|e| format!("{E_REQUEST}: {e}"))?;
    let mut rb = client.request(method, url).bearer_auth(ticket);
    for (k, v) in headers {
        rb = rb.header(k, v);
    }
    if !body.is_empty() {
        rb = rb.body(body);
    }
    let resp = rb.send().map_err(map_send_err)?;
    let status = resp.status().as_u16();
    let mut out_headers = serde_json::Map::new();
    for (k, v) in resp.headers() {
        let name = k.as_str();
        if is_hop_header(name) {
            continue;
        }
        out_headers.insert(
            name.to_string(),
            Value::String(String::from_utf8_lossy(v.as_bytes()).into_owned()),
        );
    }
    let bytes = read_capped(resp, MAX_RESP_BYTES)?;
    // 能按 UTF-8 解的回文本，否则回 base64（bodyBase64=true），由桥按 responseType 解
    let (text, b64) = match String::from_utf8(bytes) {
        Ok(s) => (s, false),
        Err(e) => (
            base64::engine::general_purpose::STANDARD.encode(e.as_bytes()),
            true,
        ),
    };
    Ok(json!({
        "status": status,
        "headers": out_headers,
        "body": text,
        "bodyBase64": b64,
    }))
}

// ── 并发闸 ─────────────────────────────────────────────────────────────────

fn inflight() -> &'static Mutex<HashMap<String, usize>> {
    static M: OnceLock<Mutex<HashMap<String, usize>>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 单插件并发名额（RAII：离开作用域即归还，错误路径同样归还）
#[derive(Debug)]
struct Inflight<'a>(&'a str);

impl Drop for Inflight<'_> {
    fn drop(&mut self) {
        if let Ok(mut m) = inflight().lock() {
            if let Some(n) = m.get_mut(self.0) {
                *n = n.saturating_sub(1);
            }
        }
    }
}

fn acquire(plugin_id: &str) -> Result<Inflight<'_>, String> {
    let mut m = inflight().lock().map_err(|_| "并发闸不可用".to_string())?;
    let n = m.entry(plugin_id.to_string()).or_insert(0);
    if *n >= MAX_INFLIGHT {
        return Err(format!(
            "{E_BUSY}: 该插件的并发请求已达上限（{MAX_INFLIGHT}）"
        ));
    }
    *n += 1;
    Ok(Inflight(plugin_id))
}

// ── 命令 ───────────────────────────────────────────────────────────────────

/// 页面出站请求（D45 §6.7）。返回 `{ status, headers, body, bodyBase64 }`；
/// 错误形如 `ECODE: 说明`
#[tauri::command(async)]
pub fn plugin_http_request(host: Host, req: PluginHttpRequest) -> Result<Value, String> {
    let started = Instant::now();
    let PluginHttpRequest {
        plugin_id,
        method,
        path,
        headers,
        body,
        body_b64,
    } = req;
    let (ver_dir, is_dev) = plugin_source(&host, &plugin_id)?;
    let Some(api) = api_of(&ver_dir, is_dev) else {
        return Err(format!(
            "{E_REQUEST}: 该插件未声明可用的后端接口（ui.api.baseUrl）"
        ));
    };
    let full = build_url(&api.base_url, &path, &api.allowed_paths)?;
    let method = method.trim().to_ascii_uppercase();
    if !ALLOWED_METHODS.contains(&method.as_str()) {
        return Err(format!("{E_REQUEST}: 不支持的请求方法"));
    }
    let headers = filter_headers(headers)?;
    let body = decode_body(body, body_b64)?;
    // 票先于并发名额：换票最长 5s，不该占着名额等
    let ticket = host.plugin_ticket(&api.base_url)?;
    let _guard = acquire(&plugin_id)?;
    let path_only = full.path().to_string();
    let result = send(&method, full.as_str(), headers, &ticket, body);
    // 审计行只记方法 / 路径 / 结果 / 耗时：query 可能带业务参数，不落请求体与票
    crate::hlog!(
        "[plugin-proxy] plugin={} dev={} {} {} -> {} {}ms",
        plugin_id,
        is_dev,
        method,
        path_only,
        match &result {
            Ok(v) => v["status"].to_string(),
            Err(e) => e.split(':').next().unwrap_or("?").to_string(),
        },
        started.elapsed().as_millis()
    );
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .join(format!("bbc-plugin-http-test-{}", std::process::id()))
            .join(tag);
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn put(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    /// 已装插件的最小目录树（清单 + state）→ 版本目录
    fn install(user: &Path, id: &str, manifest: &str, enabled: bool) -> PathBuf {
        let root = user.join("eco/plugins").join(id).join("1.0.0");
        put(&root.join(".bbc-plugin/plugin.json"), manifest);
        let state = if enabled {
            r#"{"activeVersion":"1.0.0","enabled":true}"#
        } else {
            r#"{"activeVersion":"1.0.0","enabled":false}"#
        };
        put(
            &user.join("eco/plugins").join(id).join("plugin-state.json"),
            state,
        );
        root
    }

    fn ui_manifest(name: &str, api: Option<&str>) -> String {
        let api = api
            .map(|b| format!(r#","api":{{"baseUrl":"{b}","scopes":["a:read"]}}"#))
            .unwrap_or_default();
        r#"{"name":"NAME","version":"1.0.0","description":"d","bbc":{"ui":{"views":[{"id":"v","title":"V","placement":"dock","entry":"ui/v/index.html"}]API}}}"#
            .replace("NAME", name)
            .replace("API", &api)
    }

    /// 临时 HTTP 服务：每个连接回同一份响应，把收到的请求头段原文发回来。
    /// 返回 (base_url, 请求头段接收端, 请求数计数)。测试里的请求都不带正文
    fn spawn_server(
        status_line: &'static str,
        headers: Vec<(&'static str, String)>,
        body: Vec<u8>,
    ) -> (String, mpsc::Receiver<String>, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
        let count = Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        std::thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        seen.fetch_add(1, Ordering::SeqCst);
                        stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
                        let mut raw = Vec::new();
                        let mut tmp = [0u8; 4096];
                        loop {
                            match stream.read(&mut tmp) {
                                Ok(0) => break,
                                Ok(n) => {
                                    raw.extend_from_slice(&tmp[..n]);
                                    if raw.windows(4).any(|w| w == b"\r\n\r\n") {
                                        break;
                                    }
                                }
                                Err(_) => break,
                            }
                        }
                        let mut resp = format!(
                            "HTTP/1.1 {status_line}\r\ncontent-length: {}\r\nconnection: close\r\n",
                            body.len()
                        );
                        for (k, v) in &headers {
                            resp.push_str(&format!("{k}: {v}\r\n"));
                        }
                        resp.push_str("\r\n");
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.write_all(&body);
                        let _ = stream.flush();
                        let _ = tx.send(String::from_utf8_lossy(&raw).into_owned());
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(5)),
                }
            }
        });
        (base, rx, count)
    }

    #[test]
    fn 转发_带票与自定义头_不跟随重定向() {
        let (base, rx, count) = spawn_server(
            "302 Found",
            vec![
                ("location", "/elsewhere".into()),
                ("set-cookie", "sid=1; Path=/".into()),
            ],
            Vec::new(),
        );
        let url = format!("{base}/api/v1/x");
        let out = send(
            "GET",
            &url,
            vec![("x-trace".to_string(), "1".to_string())],
            "tkt-123",
            Vec::new(),
        )
        .unwrap();
        assert_eq!(out["status"], 302);
        assert_eq!(out["headers"]["location"], "/elsewhere");
        // Set-Cookie 不回给页面：会话不能跨到页面里去
        assert!(out["headers"].get("set-cookie").is_none());
        assert!(out["headers"].get("content-length").is_none());

        let raw = rx.recv().unwrap();
        assert!(raw.starts_with("GET /api/v1/x HTTP/1.1"), "{raw}");
        let lower = raw.to_ascii_lowercase();
        assert!(lower.contains("authorization: bearer tkt-123\r\n"), "{raw}");
        assert!(lower.contains("x-trace: 1\r\n"), "{raw}");
        assert!(!lower.contains("\r\ncookie:"), "{raw}");
        // 没有跟随重定向：后端只收到这一个请求
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn 转发_文本与二进制响应体() {
        let (base, rx, _) = spawn_server(
            "200 OK",
            vec![("content-type", "text/plain".into())],
            "hello 中文".as_bytes().to_vec(),
        );
        let out = send("GET", &format!("{base}/a"), vec![], "t", Vec::new()).unwrap();
        assert_eq!(out["status"], 200);
        assert_eq!(out["body"], "hello 中文");
        assert_eq!(out["bodyBase64"], false);
        assert_eq!(out["headers"]["content-type"], "text/plain");
        assert!(rx.recv().unwrap().starts_with("GET /a HTTP/1.1"));

        let bytes = vec![0xff, 0x00, 0x81, 0x7f];
        let (base, _, _) = spawn_server("200 OK", vec![], bytes.clone());
        let out = send("GET", &format!("{base}/b"), vec![], "t", Vec::new()).unwrap();
        assert_eq!(out["bodyBase64"], true);
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(out["body"].as_str().unwrap())
            .unwrap();
        assert_eq!(decoded, bytes);
    }

    #[test]
    fn 转发_后端不可达() {
        let err = send("GET", "http://127.0.0.1:1/x", vec![], "t", Vec::new()).unwrap_err();
        assert!(err.starts_with(E_UNREACH), "{err}");
    }

    #[test]
    fn 响应读上限_超限报错不截断() {
        let data = vec![7u8; 100];
        assert_eq!(
            read_capped(std::io::Cursor::new(data.clone()), 100).unwrap(),
            data
        );
        let err = read_capped(std::io::Cursor::new(data), 99).unwrap_err();
        assert!(err.starts_with(E_TOO_LARGE), "{err}");
    }

    #[test]
    fn 地址规则_环回与链路本地() {
        for h in [
            "localhost",
            "a.localhost",
            "127.0.0.1",
            "127.8.8.8",
            "::1",
            "169.254.169.254",
            "0.0.0.0",
            "::ffff:127.0.0.1",
            "fe80::1",
        ] {
            assert!(is_local_only_host(h), "应判为本地地址: {h}");
        }
        // 私网其余段放行：内网明文目的地是主流形态
        for h in [
            "oa.internal",
            "10.0.0.1",
            "192.168.1.1",
            "172.16.0.5",
            "2400:da00::1",
        ] {
            assert!(!is_local_only_host(h), "不应判为本地地址: {h}");
        }
    }

    #[test]
    fn 地址规则_后端地址() {
        assert!(valid_base_url("http://oa.internal:8080/api", false));
        assert!(valid_base_url("https://oa.example.com", false));
        assert!(valid_base_url("http://10.0.0.9:3000", false));
        for bad in [
            "ftp://oa.internal/api",
            "http://${HOST}/api",
            "http://oa.internal/api?x=1",
            "http://oa.internal/api#f",
            "http://user:pw@oa.internal/api",
            "oa.internal/api",
        ] {
            assert!(!valid_base_url(bad, false), "应拒: {bad}");
            assert!(!valid_base_url(bad, true), "开发挂载同样应拒: {bad}");
        }
        // 环回：已装插件拒，开发挂载放行
        assert!(!valid_base_url("http://127.0.0.1:3000", false));
        assert!(valid_base_url("http://127.0.0.1:3000", true));
    }

    #[test]
    fn 地址规则_拼接与路径前缀() {
        let base = "http://oa.internal:8080/api";
        let ok = |p: &str| build_url(base, p, &[]).map(|u| u.to_string());
        assert_eq!(
            ok("/v1/list?x=1").unwrap(),
            "http://oa.internal:8080/api/v1/list?x=1"
        );
        assert_eq!(ok("/").unwrap(), "http://oa.internal:8080/api/");
        for bad in [
            "v1",
            "//evil.example/x",
            "/v1/../admin",
            "/v1/./x",
            "/v1\\x",
            "/v1#f",
            "",
        ] {
            assert!(ok(bad).is_err(), "应拒: {bad}");
        }
        // allowedPaths 非空 → 前缀匹配
        let allowed = ["/api/v1/".to_string()];
        assert!(build_url(base, "/v1/list", &allowed).is_ok());
        let err = build_url(base, "/admin/x", &allowed).unwrap_err();
        assert!(
            err.starts_with(E_REQUEST) && err.contains("允许的范围"),
            "{err}"
        );
        // 空清单 = 全部放行；无路径的 baseUrl
        assert!(build_url(base, "/admin/x", &[]).is_ok());
        assert_eq!(
            build_url("http://h:8080", "/v1", &[]).unwrap().as_str(),
            "http://h:8080/v1"
        );
    }

    #[test]
    fn 请求头白名单() {
        let mut h = HashMap::new();
        h.insert("Content-Type".to_string(), "application/json".to_string());
        h.insert("X-Trace".to_string(), "1".to_string());
        h.insert("ACCEPT".to_string(), "*/*".to_string());
        let mut out = filter_headers(Some(h)).unwrap();
        out.sort();
        assert_eq!(
            out,
            vec![
                ("accept".to_string(), "*/*".to_string()),
                ("content-type".to_string(), "application/json".to_string()),
                ("x-trace".to_string(), "1".to_string()),
            ]
        );
        assert!(filter_headers(None).unwrap().is_empty());
        for bad in [
            "Authorization",
            "authorization",
            "Cookie",
            "Host",
            "Origin",
            "Referer",
            "Content-Length",
            "X-Bbc-Trace",
            "Sec-Fetch-Mode",
        ] {
            let mut h = HashMap::new();
            h.insert(bad.to_string(), "x".to_string());
            let err = filter_headers(Some(h)).unwrap_err();
            assert!(
                err.starts_with(E_REQUEST) && err.contains(bad),
                "{bad}: {err}"
            );
        }
        let mut h = HashMap::new();
        h.insert("X-Ok".to_string(), "a\r\nInjected: 1".to_string());
        assert!(filter_headers(Some(h)).unwrap_err().contains("换行"));
    }

    /// 换票的受众每次从盘上现算：已装启用且声明了 ui.api 的才在内
    #[test]
    fn 受众_按盘上事实现算() {
        let user = scratch("targets");
        install(
            &user,
            "a-ui",
            &ui_manifest("a-ui", Some("http://oa.internal:8080/api")),
            true,
        );
        install(
            &user,
            "b-off",
            &ui_manifest("b-off", Some("http://off.internal/api")),
            false,
        );
        install(
            &user,
            "c-noui",
            r#"{"name":"c-noui","version":"1.0.0","description":"d"}"#,
            true,
        );
        install(
            &user,
            "d-loop",
            &ui_manifest("d-loop", Some("http://127.0.0.1:3001")),
            true,
        );
        install(
            &user,
            "e-var",
            &ui_manifest("e-var", Some("http://${HOST}/api")),
            true,
        );
        install(&user, "f-noapi", &ui_manifest("f-noapi", None), true);
        let got = api_targets(&user);
        let has = |a: &str| got.iter().any(|(x, _)| x == a);
        assert!(has("http://oa.internal:8080/api"), "{got:?}");
        assert_eq!(got[0].1, vec!["a:read".to_string()]);
        // 停用 / 没有界面块 / 环回 / 带变量的都不换票（挂载表是进程级的，别的用例的挂载不在断言里）
        for absent in [
            "http://off.internal/api",
            "http://127.0.0.1:3001",
            "http://${HOST}/api",
        ] {
            assert!(!has(absent), "{got:?}");
        }
    }

    /// 开发挂载：环回地址放行；同一插件 id 挂载遮蔽已装副本
    #[test]
    fn 受众_开发挂载环回放行且遮蔽已装副本() {
        let user = scratch("targets-dev");
        install(
            &user,
            "h-shadow",
            &ui_manifest("h-shadow", Some("http://old.internal/api")),
            true,
        );
        let dir = scratch("targets-dev-dir");
        put(
            &dir.join(".bbc-plugin/plugin.json"),
            &ui_manifest("h-shadow", Some("http://127.0.0.1:3000")),
        );
        crate::plugin_ui::set_dev_mount("h-shadow", dir);
        let got = api_targets(&user);
        assert!(
            got.contains(&(
                "http://127.0.0.1:3000".to_string(),
                vec!["a:read".to_string()]
            )),
            "{got:?}"
        );
        assert!(
            !got.iter().any(|(a, _)| a == "http://old.internal/api"),
            "{got:?}"
        );
    }

    #[test]
    fn 并发闸_每插件八个_归还后可再取() {
        let id = "inflow-test";
        let guards: Vec<Inflight<'_>> = (0..MAX_INFLIGHT).map(|_| acquire(id).unwrap()).collect();
        let err = acquire(id).unwrap_err();
        assert!(err.starts_with(E_BUSY), "{err}");
        drop(guards);
        assert!(acquire(id).is_ok());
    }
}
