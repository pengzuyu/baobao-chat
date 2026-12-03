//! 聊天文件下载落盘 + 本机副本登记（2026-12-03）。
//!
//! 背景：文件卡片/群文件列表的下载此前走 `window.open(url, "_blank")`——壳没有注册任何
//! 新窗口处理器，wry 对 window.open 直接返回 None（静默丢弃），装包版点下载毫无反应。
//!
//! - `sys_download_file`：票据 URL 流式下载到**当前用户工作空间** `downloads/`
//!   （`<根工作空间>/u-{uid}/workspace/downloads`，与粘贴图 `inbox/` 同级）。下载位置
//!   跟随用户在向导里选的工作空间根并按账号分区（D40）；落在 Agent 工作目录内，下完
//!   即可被直接读取，且随「迁移工作空间」整体搬走。同名自动追加 ` (n)`（07 篇 §7.3，
//!   不覆盖不报错），先写 `.part` 再原子改名；进度/完成/失败经 `download://*` 事件上行。
//!   命令只做参数校验与目标路径预留即返回，传输在独立 OS 线程（reqwest::blocking 的
//!   内部 runtime 不能在 tokio 上下文创建/销毁，见 agent_bridge 换票处同款注释）。
//! - 本机副本登记 `file-copies.json`（用户数据根内）：`file_id → 本机路径`。两个写入源：
//!   下载完成、本机文件上传成功后前端回填（`sys_file_copy_put`）。消费方=文件卡片动作
//!   「已知本机副本且文件仍在 → 在文件管理器中定位，否则下载」——自己发出的文件因此
//!   不再需要下载按钮，别人发的文件下载一次后同样变为定位。走 `user_data_dir()`：
//!   换账号互不可见，登出不清。

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, State};

use crate::agent_bridge::AgentHost;

type Host<'a> = State<'a, Arc<AgentHost>>;

/// 下载目录名（用户工作空间内，与 inbox/ 同级）
const DOWNLOADS_DIR: &str = "downloads";
/// 本机副本登记表文件名（用户数据根内，随 u-{uid} 整体迁移）
const COPIES_FILE: &str = "file-copies.json";
/// 连接超时；读超时不设——大文件慢速链路不应被掐断
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// 进度事件最小间隔
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);
/// 读写缓冲（进度按缓冲刷写粒度上行）
const IO_BUF: usize = 256 * 1024;
/// 残留 .part 清理阈值：进程退出没删掉的半成品，超过此时长视为陈旧
const STALE_PART_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// 登记表写锁：多下载线程并发完成与命令回填的 load-modify-save 串行化
static COPIES_LOCK: Mutex<()> = Mutex::new(());

fn copies_lock() -> MutexGuard<'static, ()> {
    // 持锁期间 panic 属程序错误：登记表只是缓存，不该因毒化而整体不可用
    COPIES_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/* ── 纯函数（可单测）── */

/// 文件名净化：只取末段（防路径穿越），去掉控制字符与 Windows 非法字符，尾部点/空格
/// 去掉（Windows 落不了盘）；结果为空回落 "download"
fn safe_name(raw: &str) -> String {
    let last = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = last
        .chars()
        .filter(|c| !c.is_control() && !"<>:\"/\\|?*".contains(*c))
        .collect();
    let trimmed = cleaned.trim_end_matches(['.', ' ']).trim();
    if trimmed.is_empty() {
        "download".to_string()
    } else {
        trimmed.to_string()
    }
}

/// 扩展名切分：点在首个字符之后且不在末尾才算（".env"/"report" 无扩展名）
fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 && i < name.len() - 1 => (&name[..i], &name[i..]),
        _ => (name, ""),
    }
}

/// 同目录同名自动追加 " (n)"（07 篇 §7.3：不覆盖不报错）。返回 (.part 路径, 成品路径)。
/// 一个名字算「已占用」=成品已存在 **或** .part 被占；.part 用 create_new 原子创建来
/// 定名——并发同名下载各自拿到不同序号，不存在「先查后写」的覆盖窗口（成品只会由
/// 自己的 .part 改名而来：改名前 .part 挡住并发，改名后成品挡住后来者）。残留的同名
/// .part（上次异常退出）也会自然顺延
fn reserve_part(dir: &Path, name: &str) -> std::io::Result<(PathBuf, PathBuf)> {
    let (stem, ext) = split_ext(name);
    for n in 0..10_000 {
        let final_path = if n == 0 {
            dir.join(name)
        } else {
            dir.join(format!("{stem} ({n}){ext}"))
        };
        // .part 后缀用追加而不是 with_extension（后者会替换末段扩展名，a.pdf/a.doc 撞成同名 part）
        if final_path.exists() {
            continue; // 同名成品已在（之前的下载已完成）：绝不能被覆盖
        }
        let part = PathBuf::from(format!("{}.part", final_path.display()));
        match OpenOptions::new().write(true).create_new(true).open(&part) {
            Ok(_) => return Ok((part, final_path)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "同名下载过多",
    ))
}

/// 登记值口径：用户数据根内的路径存**相对路径**（迁移工作空间后仍解析得到——绝对路径
/// 会随搬移失效，卡片会误回落下载），根外的本机文件（如桌面上的原文件）保持绝对路径
fn registry_value(user_dir: &Path, local: &Path) -> String {
    match local.strip_prefix(user_dir) {
        Ok(rel) if !rel.as_os_str().is_empty() => rel.to_string_lossy().into_owned(),
        _ => local.to_string_lossy().into_owned(),
    }
}

/// 登记值 → 绝对路径（相对路径按**当前**用户数据根解析）
fn resolve_copy(user_dir: &Path, value: &str) -> PathBuf {
    let p = Path::new(value);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        user_dir.join(p)
    }
}

fn copies_load(path: &Path) -> HashMap<String, String> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn copies_save(path: &Path, map: &HashMap<String, String>) -> Result<(), String> {
    let tmp = PathBuf::from(format!("{}.tmp", path.display()));
    let bytes = serde_json::to_vec(map).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, bytes).map_err(|e| format!("登记表写入失败：{e}"))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("登记表替换失败：{e}"))
}

fn copy_put(copies: &Path, user_dir: &Path, file_id: &str, local: &Path) -> Result<(), String> {
    let _guard = copies_lock();
    let mut map = copies_load(copies);
    map.insert(file_id.to_string(), registry_value(user_dir, local));
    copies_save(copies, &map)
}

/* ── 命令 ── */

/// 当前用户的下载目录（建目录；未登录 Err）：设置页展示 + 「打开下载目录」用
#[tauri::command(async)]
pub fn sys_downloads_dir(host: Host) -> Result<Value, String> {
    let dir = host.user_workspace()?.join(DOWNLOADS_DIR);
    std::fs::create_dir_all(&dir).map_err(|e| format!("下载目录创建失败：{e}"))?;
    Ok(json!({ "path": dir.display().to_string() }))
}

/// 开始下载：立即返回预留的落盘路径 `{path}`，传输在独立线程，进度/完成/失败经事件上行
/// （`download://progress` {fileId,received,total} / `download://done` {fileId,path} /
/// `download://failed` {fileId,path,error}）。
/// url=票据绝对地址（Local 模式前端已拼 API origin，S3 预签名绝对地址直用——票据即凭证，
/// 不带 Authorization）；file_id 有值时完成即登记本机副本。
#[tauri::command(async)]
pub fn sys_download_file(
    host: Host,
    app: AppHandle,
    url: String,
    name: String,
    file_id: String,
) -> Result<Value, String> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("下载地址无效".into());
    }
    let user_dir = host.user_data_dir()?;
    let dir = host.user_workspace()?.join(DOWNLOADS_DIR);
    std::fs::create_dir_all(&dir).map_err(|e| format!("下载目录创建失败：{e}"))?;
    sweep_stale_parts(&dir);
    let (part_path, final_path) =
        reserve_part(&dir, &safe_name(&name)).map_err(|e| format!("下载文件名预留失败：{e}"))?;
    let reserved = final_path.display().to_string();
    let copies = user_dir.join(COPIES_FILE);
    std::thread::Builder::new()
        .name("bbc-download".into())
        .spawn(move || {
            let on_progress = |received: u64, total: Option<u64>| {
                let _ = app.emit(
                    "download://progress",
                    json!({ "fileId": file_id, "received": received, "total": total }),
                );
            };
            let outcome = fetch_to_file(&on_progress, &url, &part_path, &final_path);
            let event = match &outcome {
                Ok(()) => {
                    if let Err(e) = copy_put(&copies, &user_dir, &file_id, &final_path) {
                        // 登记失败不影响已落盘的文件，只是卡片仍显示下载
                        eprintln!(
                            "[bbc-download] 本机副本登记失败 {}: {e}",
                            final_path.display()
                        );
                    }
                    "download://done"
                }
                Err(_) => {
                    // 半成品清理；真因随事件带出（outcome 在下方统一序列化）
                    let _ = std::fs::remove_file(&part_path);
                    "download://failed"
                }
            };
            let _ = app.emit(
                event,
                json!({
                    "fileId": file_id,
                    "path": final_path.display().to_string(),
                    "error": outcome.as_ref().err(),
                }),
            );
        })
        .map_err(|e| format!("下载线程启动失败：{e}"))?;
    Ok(json!({ "path": reserved }))
}

/// 批量查本机副本：只回文件仍在的条目，失效条目顺手清掉（卡片挂载时批量调用）
#[tauri::command(async)]
pub fn sys_file_copies_get(host: Host, file_ids: Vec<String>) -> Result<Value, String> {
    let user_dir = host.user_data_dir()?;
    let path = user_dir.join(COPIES_FILE);
    let _guard = copies_lock();
    let mut map = copies_load(&path);
    let mut items = Vec::new();
    let mut stale = false;
    for id in &file_ids {
        let hit = map
            .get(id)
            .map(|v| resolve_copy(&user_dir, v))
            .filter(|p| p.is_file());
        match hit {
            Some(p) => items.push(json!({ "fileId": id, "path": p })),
            None if map.contains_key(id) => {
                // 登记过但文件已不在（被移走/删除）：作废，卡片回落下载
                map.remove(id);
                stale = true;
            }
            None => {}
        }
    }
    if stale {
        if let Err(e) = copies_save(&path, &map) {
            eprintln!("[bbc-download] 登记表清理失败 {}: {e}", path.display());
        }
    }
    Ok(json!({ "items": items }))
}

/// 登记本机副本（本机文件上传成功：file_id → 原路径）。路径不是普通文件则忽略不报错
#[tauri::command(async)]
pub fn sys_file_copy_put(host: Host, file_id: String, path: String) -> Result<(), String> {
    let local = Path::new(&path);
    if !local.is_file() {
        return Ok(());
    }
    let user_dir = host.user_data_dir()?;
    copy_put(&user_dir.join(COPIES_FILE), &user_dir, &file_id, local)
}

/// 作废本机副本登记（定位时发现文件已被移走/删除 → 回落下载）
#[tauri::command(async)]
pub fn sys_file_copy_forget(host: Host, file_id: String) -> Result<(), String> {
    let path = host.user_data_dir()?.join(COPIES_FILE);
    let _guard = copies_lock();
    let mut map = copies_load(&path);
    if map.remove(&file_id).is_some() {
        copies_save(&path, &map)?;
    }
    Ok(())
}

/* ── 传输 ── */

/// 进度回执 sink：计数 + 节流上报；文件写入错误原样透出（io::copy 据此中止）。
/// 上报走回调而不是直接持 AppHandle——传输函数可以脱离 Tauri 应用单测
struct ProgressSink<'a> {
    file: File,
    received: u64,
    total: Option<u64>,
    last_emit: Option<Instant>,
    on_progress: &'a dyn Fn(u64, Option<u64>),
}

impl Write for ProgressSink<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.file.write(buf)?;
        self.received += n as u64;
        let now = Instant::now();
        if self
            .last_emit
            .map_or(true, |t| now.duration_since(t) >= PROGRESS_INTERVAL)
        {
            self.last_emit = Some(now);
            (self.on_progress)(self.received, self.total);
        }
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

/// 失败响应文案：状态码兜底；JSON 错误包（服务端信封）带出 message 与码
fn status_error(resp: &mut reqwest::blocking::Response) -> String {
    let status = resp.status().as_u16();
    let is_json = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map_or(false, |v| v.contains("json"));
    if is_json {
        let mut body = String::new();
        let _ = resp.by_ref().take(4096).read_to_string(&mut body);
        if let Ok(v) = serde_json::from_str::<Value>(&body) {
            let code = v["code"].as_i64().unwrap_or(0);
            if code != 0 {
                let msg = v["message"].as_str().unwrap_or("").trim();
                if !msg.is_empty() {
                    return format!("下载被拒（{code}）：{msg}");
                }
            }
        }
    }
    match status {
        403 => "下载被拒绝（票据可能已过期，请重试）".into(),
        404 => "文件不存在或已被删除".into(),
        s => format!("下载失败（HTTP {s}）"),
    }
}

/// 流式落盘：`.part` 写完（长度对得上 Content-Length）才改名到目标路径。
/// on_progress(已收字节, 总长)：传输中节流上报 + 收尾必报一次全量（界面进度条不会
/// 停在旧值）。失败时 .part 留给调用方清理
fn fetch_to_file(
    on_progress: &dyn Fn(u64, Option<u64>),
    url: &str,
    part: &Path,
    final_path: &Path,
) -> Result<(), String> {
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .build()
        .map_err(|e| format!("下载客户端初始化失败：{e}"))?;
    let mut resp = client
        .get(url)
        .send()
        .map_err(|e| format!("下载请求失败：{e}"))?;
    if !resp.status().is_success() {
        return Err(status_error(&mut resp));
    }
    let total = resp.content_length();
    let file = File::create(part).map_err(|e| format!("下载文件创建失败：{e}"))?;
    let sink = ProgressSink {
        file,
        received: 0,
        total,
        last_emit: None,
        on_progress,
    };
    let mut writer = BufWriter::with_capacity(IO_BUF, sink);
    let mut reader = BufReader::with_capacity(IO_BUF, resp);
    let copied = std::io::copy(&mut reader, &mut writer).map_err(|e| format!("下载中断：{e}"))?;
    writer.flush().map_err(|e| format!("下载写入失败：{e}"))?;
    let sink = writer
        .into_inner()
        .map_err(|e| format!("下载写入失败：{}", e.into_error()))?;
    sink.file
        .sync_all()
        .map_err(|e| format!("下载落盘失败：{e}"))?;
    if let Some(t) = total {
        if copied != t {
            return Err(format!("下载不完整（{copied}/{t} 字节，连接提前结束）"));
        }
    }
    std::fs::rename(part, final_path).map_err(|e| format!("下载文件落位失败：{e}"))?;
    on_progress(copied, total);
    Ok(())
}

/// 清掉陈旧 .part（上次进程异常退出留下的半成品；在跑的下载 mtime 是新的，不受影响）
fn sweep_stale_parts(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        // 目标名追加 .part（report.pdf.part），扩展名即 part
        if !p.extension().is_some_and(|e| e == "part") {
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > STALE_PART_AGE);
        if stale {
            let _ = std::fs::remove_file(&p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_name_strips_path_and_illegal_chars() {
        assert_eq!(safe_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_name("C:\\dir\\报告:v2?.pdf "), "报告v2.pdf");
        assert_eq!(safe_name("..."), "download");
        assert_eq!(safe_name(""), "download");
        assert_eq!(safe_name(".env"), ".env");
    }

    #[test]
    fn reserve_part_appends_counter_and_never_reuses_a_taken_name() {
        let dir = tempfile_dir("reserve");
        let (_, a) = reserve_part(&dir, "a.tar.gz").unwrap();
        assert_eq!(a.file_name().unwrap().to_str().unwrap(), "a.tar.gz");
        // 第二个同名下载：.part 已被占用 → 顺延到 (1)；成品改名后 (2) 继续
        let (part_b, b) = reserve_part(&dir, "a.tar.gz").unwrap();
        assert_eq!(b.file_name().unwrap().to_str().unwrap(), "a.tar (1).gz");
        assert_eq!(
            part_b.file_name().unwrap().to_str().unwrap(),
            "a.tar (1).gz.part"
        );
        std::fs::rename(&part_b, &b).unwrap();
        let (_, c) = reserve_part(&dir, "a.tar.gz").unwrap();
        assert_eq!(c.file_name().unwrap().to_str().unwrap(), "a.tar (2).gz");
        // 残留的同名 .part（上次异常退出）不会被覆盖：直接跳到下一个序号
        std::fs::write(dir.join("b.pdf.part"), b"stale").unwrap();
        let (part_d, d) = reserve_part(&dir, "b.pdf").unwrap();
        assert_eq!(d.file_name().unwrap().to_str().unwrap(), "b (1).pdf");
        assert_eq!(std::fs::read(dir.join("b.pdf.part")).unwrap(), b"stale");
        assert_eq!(part_d, dir.join("b (1).pdf.part"));
        assert!(part_d.exists());
        // 无扩展名
        assert_eq!(split_ext("README"), ("README", ""));
        assert_eq!(split_ext(".env"), (".env", ""));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn registry_stores_relative_inside_user_dir_and_absolute_outside() {
        let root = Path::new("/ws/u-7");
        // 根内：相对路径（迁移后仍解析得到）
        assert_eq!(
            registry_value(root, Path::new("/ws/u-7/workspace/downloads/x.pdf")),
            "workspace/downloads/x.pdf"
        );
        // 根外：保持绝对路径
        assert_eq!(
            registry_value(root, Path::new("/Users/me/Desktop/x.pdf")),
            "/Users/me/Desktop/x.pdf"
        );
        // 解析：相对值挂到当前根（迁移后换成新根即可），绝对值原样
        let moved = Path::new("/Volumes/data/u-7");
        assert_eq!(
            resolve_copy(moved, "workspace/downloads/x.pdf"),
            moved.join("workspace/downloads/x.pdf")
        );
        assert_eq!(
            resolve_copy(moved, "/Users/me/Desktop/x.pdf"),
            PathBuf::from("/Users/me/Desktop/x.pdf")
        );
    }

    #[test]
    fn copies_roundtrip_and_overwrite() {
        let dir = tempfile_dir("copies");
        let path = dir.join(COPIES_FILE);
        assert!(copies_load(&path).is_empty());
        copy_put(&path, &dir, "f1", Path::new("/tmp/a.txt")).unwrap();
        copy_put(&path, &dir, "f2", &dir.join("workspace/downloads/in.pdf")).unwrap();
        copy_put(&path, &dir, "f1", Path::new("/tmp/c.txt")).unwrap();
        let map = copies_load(&path);
        assert_eq!(map.len(), 2);
        assert_eq!(map["f1"], "/tmp/c.txt");
        assert_eq!(map["f2"], "workspace/downloads/in.pdf");
        // 坏文件不炸：按空表处理
        std::fs::write(&path, b"{not json").unwrap();
        assert!(copies_load(&path).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 最小 HTTP 服务：单次连接原样回写预置响应（真 TCP，供 reqwest 真连）
    fn serve_once(response: Vec<u8>) -> std::net::SocketAddr {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 8192];
            let _ = stream.read(&mut buf); // GET 请求头一次读尽即可
            let _ = stream.write_all(&response);
            let _ = stream.flush();
        });
        addr
    }

    /// 拼响应（Content-Length 按实际 body 计算）；declare_len=声称的长度（截断场景虚报）
    fn http_response(status: &str, content_type: &str, body: &[u8], declare_len: usize) -> Vec<u8> {
        let head = format!("HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {declare_len}\r\nConnection: close\r\n\r\n");
        let mut raw = head.into_bytes();
        raw.extend_from_slice(body);
        raw
    }

    #[test]
    fn fetch_to_file_streams_then_renames_with_full_progress() {
        // 300KB > 256KB 缓冲：走多次刷写
        let body: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        let addr = serve_once(http_response(
            "200 OK",
            "application/octet-stream",
            &body,
            body.len(),
        ));
        let dir = tempfile_dir("fetch-ok");
        let (part, final_path) = (dir.join("x.bin.part"), dir.join("x.bin"));
        let events: Arc<Mutex<Vec<(u64, Option<u64>)>>> = Arc::new(Mutex::new(Vec::new()));
        let sink_events = events.clone();
        let on_progress = move |received: u64, total: Option<u64>| {
            sink_events.lock().unwrap().push((received, total))
        };
        fetch_to_file(
            &on_progress,
            &format!("http://{addr}/f"),
            &part,
            &final_path,
        )
        .unwrap();
        assert_eq!(
            std::fs::read(&final_path).unwrap(),
            body,
            "落盘内容逐字节一致"
        );
        assert!(!part.exists(), ".part 已改名");
        let events = events.lock().unwrap().clone();
        // 首次刷写即上报（不受节流影响）：BufWriter 是「放不下才刷」，首包小于缓冲上限
        let (first_rx, first_total) = events[0];
        assert!(
            first_rx > 0 && first_rx < body.len() as u64 && first_total == Some(300_000),
            "first={first_rx}/{first_total:?}"
        );
        assert_eq!(
            events.last(),
            Some(&(300_000, Some(300_000))),
            "收尾必报全量"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fetch_to_file_surfaces_error_envelope_and_leaves_no_file() {
        let body = r#"{"code":4005,"message":"文件不存在或已被删除","trace_id":"t1"}"#;
        let addr = serve_once(http_response(
            "404 Not Found",
            "application/json; charset=utf-8",
            body.as_bytes(),
            body.len(),
        ));
        let dir = tempfile_dir("fetch-err");
        let (part, final_path) = (dir.join("x.pdf.part"), dir.join("x.pdf"));
        let err =
            fetch_to_file(&|_, _| {}, &format!("http://{addr}/f"), &part, &final_path).unwrap_err();
        assert_eq!(err, "下载被拒（4005）：文件不存在或已被删除");
        assert!(!final_path.exists() && !part.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fetch_to_file_rejects_truncated_body() {
        let body = b"only half of the promised bytes";
        // 声称 100 字节只给 29：连接关闭后对不上 Content-Length → 报错且不落成品文件
        let addr = serve_once(http_response(
            "200 OK",
            "application/octet-stream",
            body,
            100,
        ));
        let dir = tempfile_dir("fetch-trunc");
        let (part, final_path) = (dir.join("x.bin.part"), dir.join("x.bin"));
        let err =
            fetch_to_file(&|_, _| {}, &format!("http://{addr}/f"), &part, &final_path).unwrap_err();
        assert!(
            err.starts_with("下载中断") || err.starts_with("下载不完整"),
            "actual: {err}"
        );
        assert!(!final_path.exists(), "截断不得留下成品文件");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn tempfile_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "bbc-downloads-test-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
