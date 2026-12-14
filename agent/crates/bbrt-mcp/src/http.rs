//! 手写 HTTP/1.1 客户端传输原语（v0.1 口径与 bbrt-aigw 一致：不引任何 HTTP
//! 库依赖）。https/TLS 已补（D26 §5）：rustls(ring) + webpki-roots 在裸
//! TcpStream 之上包 `StreamOwned`，其余读写逻辑 http/https 同一套。
//!
//! 单请求单连接（`Connection: close`）：POST + Bearer + JSON body +
//! Content-Length；响应整读后按 `Content-Length` / `Transfer-Encoding: chunked` /
//! 读到 EOF 三种语义解出 body。公司域 MCP 网关（Go 端 /mcp/corp，server/mcpgw）
//! 小响应走 Content-Length，chunked 分支为兼容通用 MCP server 保留。
//!
//! Streamable HTTP 客户端合规面（2026-11-25，phebs/Sourcebot 接入前补齐）：
//! - Accept 双列 `application/json, text/event-stream`（规范硬性要求，单列
//!   会被合规 server 406 拒）；
//! - 应答 Content-Type 透出，SSE（`text/event-stream`）body 由 transport 层
//!   解析（服务端回 JSON 或 SSE 都合规，客户端必须都支持）；
//! - `Mcp-Session-Id` 响应头透出 + 后续请求回带（server 在 initialize 应答
//!   下发后，不带会 404）；
//! - 不做 GET 监听流/resumption——单请求交换模式用不上，规范亦不强制。

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::Arc;
use std::time::Duration;

use crate::McpError;

/// 可取消调用的读切片（用户「停止」的最长反应延迟）
const READ_SLICE: Duration = Duration::from_millis(250);

/// 解析后的端点 URL（`http(s)://host:port/path`；path 缺省 `/`，端口缺省
/// http=80 / https=443）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedUrl {
    pub secure: bool,
    pub host: String,
    pub port: u16,
    pub path: String,
}

/// 解析端点。`http://` 与 `https://`（D26 §5 TLS 补齐）；其余协议报错。
pub(crate) fn parse_url(base: &str) -> Result<ParsedUrl, McpError> {
    let trimmed = base.trim();
    let (secure, rest) = match trimmed.strip_prefix("https://") {
        Some(r) => (true, r),
        None => match trimmed.strip_prefix("http://") {
            Some(r) => (false, r),
            None => {
                return Err(McpError::Protocol(format!(
                    "base_url 必须形如 http(s)://host:port/path，得到 {base:?}"
                )))
            }
        },
    };
    if rest.is_empty() {
        return Err(McpError::Protocol("base_url 缺少主机名".into()));
    }
    let (host_port, path) = match rest.find('/') {
        Some(i) => (&rest[..i], rest[i..].to_string()),
        None => (rest, "/".to_string()),
    };
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) => {
            if h.is_empty() || p.is_empty() {
                return Err(McpError::Protocol(format!(
                    "base_url 主机/端口为空：{base:?}"
                )));
            }
            let port = p
                .parse::<u16>()
                .map_err(|_| McpError::Protocol(format!("base_url 端口非法：{base:?}")))?;
            (h.to_string(), port)
        }
        None => (host_port.to_string(), if secure { 443 } else { 80 }),
    };
    Ok(ParsedUrl {
        secure,
        host,
        port,
        path,
    })
}

/// 读写流组合 trait（裸 TCP 或 TLS 包装），供 post_json/get_text 统一消费
/// （`Box<dyn Read + Write>` 非法——双主 trait，故收拢为一个超 trait）
trait ReadWriteStream: Read + Write {}
impl<T: Read + Write> ReadWriteStream for T {}
type BoxStream = Box<dyn ReadWriteStream>;

/// 建立连接并设置读写超时：http=裸 `TcpStream`；https=TcpStream + rustls
/// `StreamOwned`（ServerName 取 host 作 SNI，webpki Mozilla 根校验——
/// D26 §5；IP 主机 ServerName 亦支持）。读超时与写超时分开给：可取消调用的
/// 读走短切片（片间查取消旗），写仍用整段超时。
fn connect_stream(
    url: &ParsedUrl,
    read_timeout: Duration,
    write_timeout: Duration,
) -> Result<BoxStream, McpError> {
    let tcp = TcpStream::connect((url.host.as_str(), url.port)).map_err(|e| {
        McpError::Connect(format!(
            "MCP server 连接失败（{}:{}）: {e}",
            url.host, url.port
        ))
    })?;
    let _ = tcp.set_read_timeout(Some(read_timeout));
    let _ = tcp.set_write_timeout(Some(write_timeout));
    if !url.secure {
        return Ok(Box::new(tcp));
    }
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let server_name = rustls::pki_types::ServerName::try_from(url.host.clone())
        .map_err(|e| McpError::Connect(format!("TLS ServerName 无效（{}）: {e}", url.host)))?;
    let conn = rustls::ClientConnection::new(Arc::new(config), server_name)
        .map_err(|e| McpError::Connect(format!("TLS 初始化失败: {e}")))?;
    Ok(Box::new(rustls::StreamOwned::new(conn, tcp)))
}

/// POST 交换应答：状态码 + Streamable HTTP 客户端面所需的两项响应头透出
/// （content_type 小写归一去参数，供 SSE/JSON 分派；session_id 即
/// `Mcp-Session-Id`）+ body 文本。
pub(crate) struct HttpResponse {
    pub status: u16,
    pub content_type: Option<String>,
    pub session_id: Option<String>,
    pub body: String,
}

/// 单次 POST 交换。IO 失败/超时 → Connect。
/// extra_headers：自定义头（D22 §6.1/L4）；同名（如 Authorization）覆盖自动 Bearer。
/// session：`Mcp-Session-Id` 回带（HttpTransport 持有，initialize 应答后填入）。
/// cancel：用户「停止」旗（2026-12-14）——带旗时读超时切成短切片（≤
/// [`READ_SLICE`]），片间查旗置位即 [`McpError::Cancelled`]；`timeout` 仍是
/// 空闲上限（每读到字节重置，与不带旗的单次读阻塞口径一致）
#[allow(clippy::too_many_arguments)]
pub(crate) fn post_json(
    url: &ParsedUrl,
    bearer: Option<&str>,
    extra_headers: &[(String, String)],
    session: Option<&str>,
    body: &str,
    timeout: Duration,
    cancel: Option<&AtomicBool>,
) -> Result<HttpResponse, McpError> {
    let read_timeout = if cancel.is_some() {
        READ_SLICE
    } else {
        timeout
    };
    let mut stream = connect_stream(url, read_timeout, timeout)?;

    // 自动 Bearer 之上叠自定义头；同名 Authorization 覆盖由调用方
    // （HttpTransport::exchange）决定 bearer 传 None 实现，本层不做头去重
    let mut header_lines = String::new();
    if let Some(t) = bearer {
        header_lines.push_str(&format!("Authorization: Bearer {t}\r\n"));
    }
    for (k, v) in extra_headers {
        let k = k.trim();
        if k.is_empty()
            || k.eq_ignore_ascii_case("host")
            || k.eq_ignore_ascii_case("content-length")
            || k.eq_ignore_ascii_case("content-type")
            || k.eq_ignore_ascii_case("accept")
            || k.eq_ignore_ascii_case("mcp-session-id")
        {
            continue; // 保留字段不可覆盖（session 由本层参数注入，防重复头）
        }
        header_lines.push_str(&format!("{k}: {v}\r\n"));
    }
    let session_line = match session {
        Some(sid) => format!("Mcp-Session-Id: {sid}\r\n"),
        None => String::new(),
    };
    let head = format!(
        "POST {path} HTTP/1.1\r\n\
         Host: {host}:{port}\r\n\
         {header_lines}\
         {session_line}\
         Content-Type: application/json\r\n\
         Accept: application/json, text/event-stream\r\n\
         User-Agent: {ua}\r\n\
         Content-Length: {len}\r\n\
         Connection: close\r\n\
         \r\n",
        path = url.path,
        host = url.host,
        port = url.port,
        ua = concat!("bbrt-mcp/", env!("CARGO_PKG_VERSION")),
        len = body.len(),
    );
    stream
        .write_all(head.as_bytes())
        .and_then(|_| stream.write_all(body.as_bytes()))
        .and_then(|_| stream.flush())
        .map_err(|e| McpError::Connect(format!("MCP server 写入失败: {e}")))?;

    // 整读响应（Connection: close 保证终止；1MB 上限防御异常 server）。带旗时
    // 读切片到期（TimedOut/WouldBlock）回来看旗与空闲死线；rustls 把底层超时
    // 原样透传（complete_io 对 WouldBlock/Interrupted 之外的 io 错误直接返回），
    // 已读的 TLS 记录都在连接状态里，下一次 read 接着走。超时口径与不带旗时
    // 的单次读阻塞一致：**空闲** timeout 无数据才算超时（每读到字节重置），
    // 慢速持续回包的长响应不会被总时长卡掉
    let mut idle_deadline = std::time::Instant::now() + timeout;
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                idle_deadline = std::time::Instant::now() + timeout;
                raw.extend_from_slice(&buf[..n]);
                if raw.len() > 1 << 20 {
                    return Err(McpError::Protocol("响应超过 1MB 上限".into()));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e)
                if cancel.is_some()
                    && matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
            {
                if cancel.is_some_and(|f| f.load(AtomicOrdering::Relaxed)) {
                    return Err(McpError::Cancelled("等待 MCP server 响应".into()));
                }
                if std::time::Instant::now() >= idle_deadline {
                    return Err(McpError::Connect("MCP server 读取超时".into()));
                }
            }
            Err(e) => return Err(McpError::Connect(format!("MCP server 读取失败: {e}"))),
        }
    }
    split_response(&raw)
}

/// 拆响应：状态行 + 头部 + body（Content-Length / chunked / 原样兜底）。
/// body 按**字节**截取/解码（chunk 大小是字节计数，中文正文跨块也正确）。
/// GET 文本（Agent 拉取生态分发：专家清单/定义包；http(s):// 均可——TLS 与
/// post_json 同一层 connect_stream，D26 §5；Connection: close 单请求单连接惯例同）
pub fn get_text(url: &str) -> Result<String, String> {
    use std::io::{Read, Write as _};

    let parsed = parse_url(url).map_err(|e| format!("url 非法: {e}"))?;
    let mut stream = connect_stream(&parsed, Duration::from_secs(30), Duration::from_secs(30))
        .map_err(|e| format!("连接失败: {e}"))?;
    let req = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nAccept: text/yaml, application/json\r\nConnection: close\r\n\r\n",
        parsed.path, parsed.host
    );
    stream
        .write_all(req.as_bytes())
        .map_err(|e| e.to_string())?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).map_err(|e| e.to_string())?;
    let resp = split_response(&raw).map_err(|e| e.to_string())?;
    if (200..300).contains(&resp.status) {
        Ok(resp.body)
    } else {
        Err(format!("http {}", resp.status))
    }
}

fn split_response(raw: &[u8]) -> Result<HttpResponse, McpError> {
    let split_at = find_subslice(raw, b"\r\n\r\n")
        .ok_or_else(|| McpError::Protocol("响应头不完整（无空行终止）".into()))?;
    let head = String::from_utf8_lossy(&raw[..split_at]).into_owned();
    let body_bytes = &raw[split_at + 4..];

    let mut lines = head.lines();
    let status_line = lines
        .next()
        .ok_or_else(|| McpError::Protocol("响应缺少状态行".into()))?;
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| McpError::Protocol(format!("状态码不可解析：{status_line:?}")))?;

    let mut content_length = None;
    let mut chunked = false;
    let mut content_type = None;
    let mut session_id = None;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim();
            if name == "content-length" {
                content_length = value.parse::<usize>().ok();
            } else if name == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked")
            {
                chunked = true;
            } else if name == "content-type" {
                // 去参数（; charset=...）+ 小写归一，供 SSE/JSON 分派比对
                content_type = Some(
                    value
                        .split(';')
                        .next()
                        .unwrap_or("")
                        .trim()
                        .to_ascii_lowercase(),
                );
            } else if name == "mcp-session-id" {
                session_id = Some(value.to_string());
            }
        }
    }
    let body_bytes = if chunked {
        &decode_chunked(body_bytes)?
    } else if let Some(n) = content_length {
        &body_bytes[..n.min(body_bytes.len())]
    } else {
        body_bytes
    };
    Ok(HttpResponse {
        status,
        content_type,
        session_id,
        body: String::from_utf8_lossy(body_bytes).into_owned(),
    })
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// chunked 解码（hex 大小行 + 数据块 + 0 终止块；trailer 节丢弃）。
fn decode_chunked(body: &[u8]) -> Result<Vec<u8>, McpError> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    loop {
        let line_end = find_subslice(&body[pos..], b"\r\n")
            .ok_or_else(|| McpError::Protocol("chunked 帧不完整".into()))?
            + pos;
        let line = String::from_utf8_lossy(&body[pos..line_end]).into_owned();
        let size = usize::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16)
            .map_err(|_| McpError::Protocol(format!("非法 chunked 大小行：{line:?}")))?;
        pos = line_end + 2;
        if size == 0 {
            break; // 终止块（trailer 节若有已在 body 尾部，随截断丢弃）
        }
        if pos + size > body.len() {
            return Err(McpError::Protocol("chunked 数据块不完整".into()));
        }
        out.extend_from_slice(&body[pos..pos + size]);
        pos += size;
        pos += 2; // 块尾 CRLF
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_url_with_path_and_default_port() {
        assert_eq!(
            parse_url("http://127.0.0.1:8090/mcp/corp").unwrap(),
            ParsedUrl {
                secure: false,
                host: "127.0.0.1".into(),
                port: 8090,
                path: "/mcp/corp".into()
            }
        );
        assert_eq!(
            parse_url("http://localhost").unwrap(),
            ParsedUrl {
                secure: false,
                host: "localhost".into(),
                port: 80,
                path: "/".into()
            }
        );
        // https（D26 §5）：缺省 443；显式端口照解析
        assert_eq!(
            parse_url("https://mcp.example.com").unwrap(),
            ParsedUrl {
                secure: true,
                host: "mcp.example.com".into(),
                port: 443,
                path: "/".into()
            }
        );
        assert_eq!(
            parse_url("https://mcp.example.com:8443/mcp").unwrap(),
            ParsedUrl {
                secure: true,
                host: "mcp.example.com".into(),
                port: 8443,
                path: "/mcp".into()
            }
        );
        assert!(parse_url("ftp://gw").is_err());
        assert!(parse_url("http://").is_err());
    }

    #[test]
    fn split_response_content_length_and_chunked() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\n{\"x\":1}";
        let r = split_response(raw).unwrap();
        assert_eq!((r.status, r.body.as_str()), (200, "{\"x\":1}"));
        assert_eq!(r.content_type, None);
        assert_eq!(r.session_id, None);

        // 两块 chunked：5 "hello" + 1 ","；终止块
        let chunked = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n1\r\n,\r\n0\r\n\r\n";
        let r = split_response(chunked.as_bytes()).unwrap();
        assert_eq!((r.status, r.body.as_str()), (200, "hello,"));
    }

    /// Streamable HTTP 客户端面：content-type（去参数归一）与 Mcp-Session-Id 透出
    #[test]
    fn split_response_streams_headers() {
        let raw = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: Text/Event-Stream; charset=utf-8\r\n\
             Mcp-Session-Id: sid-1846a\r\nContent-Length: 0\r\n\r\n"
        );
        let r = split_response(raw.as_bytes()).unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.content_type.as_deref(), Some("text/event-stream"));
        assert_eq!(r.session_id.as_deref(), Some("sid-1846a"));
    }
}

#[cfg(test)]
mod get_text_tests {
    use super::*;
    use std::io::{Read, Write};

    /// GET 文本：本地假服务（Content-Length 与 chunked 两形态）
    #[test]
    fn get_text_content_length_and_error() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut s, _) = listener.accept().unwrap();
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf);
                let req = String::from_utf8_lossy(&buf);
                if req.contains("/ok") {
                    let body = "id: corp.x\ntype: local\n";
                    let _ = s.write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                        .as_bytes(),
                    );
                } else {
                    let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
                }
            }
        });
        assert_eq!(
            get_text(&format!("http://127.0.0.1:{port}/ok")).unwrap(),
            "id: corp.x\ntype: local\n"
        );
        assert!(get_text(&format!("http://127.0.0.1:{port}/miss"))
            .unwrap_err()
            .contains("404"));
        handle.join().unwrap();
    }
}
