//! 手写 HTTP/1.1 传输层（v0.1 口径：不引任何 HTTP 库）。
//!
//! 2026-12-06 模型直连重写——此前只连公司网关（`http://host:port` 固定路径
//! `/v1/chat/completions`），现在直连用户自配的任意 OpenAI 兼容端点：
//! - base_url 解析：`http(s)://host[:port][/path]`（路径段进请求行，智谱
//!   `/api/paas/v4` 这类带版本前缀的地址照常工作）；**Base URL 需自带版本路径**，
//!   运行时不自动补 `/v1`；
//! - TLS：rustls(ring) 包在裸 `TcpStream` 上，根证书 = webpki Mozilla 内置集 +
//!   系统证书库（内网自签 https 的供应商）。连接后**显式完成握手**——证书错误在
//!   这里就被翻译成 [`ErrorKind::Tls`]（不重试、带人话），而不是等到第一次写请求
//!   时以一个含糊的 IO 错误冒出来；
//! - 等待：套接字读超时恒设为 1 秒轮询片，每片到期查一次取消旗与空闲计时——等
//!   首字（最长 330s）与流空闲期（最长 180s）点停止都能立刻断开。此前靠公司网关
//!   每 15s 一条的 SSE 心跳给会话循环制造检查点，直连后没有这层。
//!
//! 错误映射：IO 失败与「声明长度未读完即断开」→ [`AigwError::StreamInterrupted`]
//! （载荷区分空闲超时/连接重置/提前关闭/本地取消）；帧格式违规（非法 chunk 大小
//! 等）→ 协议类别。`client.rs` 在响应头阶段把空闲超时映射为
//! [`AigwError::HeadTimeout`]、断连归并为「连不上」。

use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use crate::classify::ErrorKind;
use crate::error::{AigwError, StreamBreak};

/// TCP + TLS 握手超时（总时长）。hermes-agent 同为 30s。
pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// 等响应头上限。对齐旧网关对上游的单次请求超时（300s）并略高：推理模型思考
/// 久的首字要等几分钟，旧值 60s 会把「慢」误判成「不可达」并终止回合。
pub(crate) const HEAD_TIMEOUT: Duration = Duration::from_secs(330);

/// 响应开始后的空闲超时（两次读之间）。直连上游没有心跳，它就是存活检测——
/// 流中途停顿这么久即判定对端已死。hermes-agent 的陈旧检测同为 180s。
pub(crate) const IO_TIMEOUT: Duration = Duration::from_secs(180);

/// 请求写入超时（带图请求体可达数 MB，上行慢时不能太短）。
pub(crate) const WRITE_TIMEOUT: Duration = Duration::from_secs(60);

/// 等待期间的轮询片：每片到期查一次取消旗与空闲计时。
pub(crate) const POLL_SLICE: Duration = Duration::from_secs(1);

/// 解析后的 base_url。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedBaseUrl {
    pub secure: bool,
    pub host: String,
    pub port: u16,
    /// 路径前缀（已去掉首尾斜杠；可能为空）
    pub path: String,
}

impl ParsedBaseUrl {
    /// 是否用的是协议默认端口
    pub(crate) fn default_port(&self) -> bool {
        self.port == if self.secure { 443 } else { 80 }
    }

    /// `Host` 请求头的值：默认端口不带端口（与各家官方 SDK 一致），IPv6 字面量
    /// 带方括号
    pub fn host_header(&self) -> String {
        let is_ipv6 = self.host.contains(':');
        let mut out = String::new();
        if is_ipv6 {
            out.push('[');
            out.push_str(&self.host);
            out.push(']');
        } else {
            out.push_str(&self.host);
        }
        if !self.default_port() {
            out.push(':');
            out.push_str(&self.port.to_string());
        }
        out
    }

    /// 某个接口的完整请求路径：`{path前缀}{suffix}`（如 `/v1` + `/chat/completions`）
    pub fn endpoint(&self, suffix: &str) -> String {
        if self.path.is_empty() {
            suffix.to_string()
        } else {
            format!("/{}{}", self.path, suffix)
        }
    }
}

fn bad_endpoint(message: String) -> AigwError {
    AigwError::local(ErrorKind::BadEndpoint, message)
}

/// 解析 base_url：`http(s)://host[:port][/path]`。尾随斜杠、查询串、片段都容忍。
/// 不支持 userinfo（`user:pass@host`）。
pub(crate) fn parse_base_url(base: &str) -> Result<ParsedBaseUrl, AigwError> {
    let trimmed = base.trim();
    let (secure, rest) = match trimmed.strip_prefix("https://") {
        Some(r) => (true, r),
        None => match trimmed.strip_prefix("http://") {
            Some(r) => (false, r),
            None => {
                return Err(bad_endpoint(format!(
                    "接口地址必须以 http:// 或 https:// 开头，当前是 {trimmed:?}"
                )))
            }
        },
    };
    // 查询串与片段不进请求路径
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let rest = rest.trim_end_matches('/');
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], rest[i + 1..].trim_matches('/').to_string()),
        None => (rest, String::new()),
    };
    if authority.is_empty() {
        return Err(bad_endpoint("接口地址缺少主机名".to_string()));
    }
    if authority.contains('@') || authority.chars().any(char::is_whitespace) {
        return Err(bad_endpoint(format!("接口地址的主机段非法：{authority:?}")));
    }
    // IPv6 字面量：[::1] 或 [::1]:port
    let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
        match bracketed.split_once(']') {
            Some((host, tail)) => {
                if host.is_empty() {
                    return Err(bad_endpoint("接口地址缺少主机名".to_string()));
                }
                let port = match tail {
                    "" => None,
                    tail if tail.starts_with(':') => Some(&tail[1..]),
                    _ => return Err(bad_endpoint(format!("接口地址的主机段非法：{authority:?}"))),
                };
                (host.to_string(), port)
            }
            None => {
                return Err(bad_endpoint(format!(
                    "IPv6 地址需写在方括号里：{authority:?}"
                )))
            }
        }
    } else {
        match authority.rsplit_once(':') {
            Some((host, port_str)) => (host.to_string(), Some(port_str)),
            None => (authority.to_string(), None),
        }
    };
    if host.is_empty() {
        return Err(bad_endpoint("接口地址缺少主机名".to_string()));
    }
    let port = match port {
        Some(p) if !p.is_empty() => p
            .parse::<u16>()
            .map_err(|_| bad_endpoint(format!("接口地址的端口非法：{p:?}")))?,
        _ if secure => 443,
        _ => 80,
    };
    Ok(ParsedBaseUrl {
        secure,
        host,
        port,
        path,
    })
}

/// 一次请求的规格（请求行 + 头部 + 可选 body）。
pub(crate) struct RequestSpec<'a> {
    pub method: &'static str,
    /// 完整请求路径（含路径前缀），如 `/v1/chat/completions`
    pub path: String,
    /// Bearer 令牌；空串/None 时不发 Authorization 头（本地推理服务常无鉴权）
    pub bearer: Option<&'a str>,
    pub accept: &'static str,
    pub body: Option<&'a str>,
}

/// 构造完整 HTTP/1.1 请求字节流（Connection: close——单请求单连接，无 keep-alive 复用）。
pub(crate) fn build_request_bytes(base: &ParsedBaseUrl, spec: &RequestSpec<'_>) -> Vec<u8> {
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\n\
         Host: {host}\r\n",
        method = spec.method,
        path = spec.path,
        host = base.host_header(),
    );
    // 密钥原样拼进请求头：含控制字符（换行等）的值一律不发——那会拆开请求头、
    // 把后续字节注成新请求。密钥出自用户自配，正常密钥全是可见 ASCII；混入
    // 控制字符只会是粘贴事故，拒发后上游回 401，错误卡照常指路
    if let Some(token) = spec
        .bearer
        .filter(|t| !t.is_empty() && t.bytes().all(|b| (0x21..0x7e).contains(&b)))
    {
        head.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    if let Some(body) = spec.body {
        head.push_str(&format!(
            "Content-Type: application/json\r\n\
             Content-Length: {len}\r\n",
            len = body.len(),
        ));
    }
    head.push_str(&format!(
        "Accept: {accept}\r\n\
         User-Agent: {ua}\r\n\
         Connection: close\r\n\
         \r\n",
        accept = spec.accept,
        ua = concat!("bbrt-aigw/", env!("CARGO_PKG_VERSION")),
    ));
    let mut out = head.into_bytes();
    if let Some(body) = spec.body {
        out.extend_from_slice(body.as_bytes());
    }
    out
}

/// 连接（裸 TCP 或 TLS 包装）。
pub(crate) enum Conn {
    Plain(TcpStream),
    /// TLS 连接状态自带收发缓冲（约 1KB），装箱避免每次按值移动整块
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

impl Read for Conn {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Conn::Plain(s) => s.read(buf),
            Conn::Tls(s) => s.read(buf),
        }
    }
}

impl Write for Conn {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Conn::Plain(s) => s.write(buf),
            Conn::Tls(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Conn::Plain(s) => s.flush(),
            Conn::Tls(s) => s.flush(),
        }
    }
}

impl Conn {
    fn sock(&self) -> &TcpStream {
        match self {
            Conn::Plain(s) => s,
            Conn::Tls(s) => &s.sock,
        }
    }

    fn sock_mut(&mut self) -> &mut TcpStream {
        match self {
            Conn::Plain(s) => s,
            Conn::Tls(s) => &mut s.sock,
        }
    }

    /// 设读写超时：读=轮询片（等待逻辑见 [`BodyReader::fill`]），写=整段上限
    pub(crate) fn set_timeouts(&self) {
        let sock = self.sock();
        let _ = sock.set_read_timeout(Some(POLL_SLICE));
        let _ = sock.set_write_timeout(Some(WRITE_TIMEOUT));
    }
}

/// 供 [`BodyReader::with_read_timeout_tuner`] 用：逐片调整连接的读超时
pub(crate) fn tune_conn(conn: &mut Conn, d: Duration) -> io::Result<()> {
    conn.sock_mut().set_read_timeout(Some(d))
}

impl std::fmt::Debug for Conn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Conn::Plain(_) => "Conn(Plain)",
            Conn::Tls(_) => "Conn(Tls)",
        })
    }
}

type TlsConn = rustls::StreamOwned<rustls::ClientConnection, TcpStream>;

/// TLS 客户端配置（进程内只建一次）：内置 Mozilla 根 + 系统证书库；ALPN 只报
/// http/1.1——不设的话部分同时支持 h2 的服务端会协商到 h2，手写的 HTTP/1.1 请求
/// 随即失配。
fn tls_client_config(roots: rustls::RootCertStore) -> Arc<rustls::ClientConfig> {
    let mut config = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Arc::new(config)
}

/// 默认根证书：webpki Mozilla 内置集 + 系统证书库。系统库读取失败只影响内网自签
/// https 的供应商（会以「签发机构不受信任」报出来），不阻断启动。
fn default_roots() -> rustls::RootCertStore {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let native = rustls_native_certs::load_native_certs();
    for cert in native.certs {
        let _ = roots.add(cert);
    }
    roots
}

fn default_tls_config() -> Arc<rustls::ClientConfig> {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CONFIG
        .get_or_init(|| tls_client_config(default_roots()))
        .clone()
}

fn cancelled() -> AigwError {
    AigwError::StreamInterrupted(StreamBreak::Cancelled)
}

fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|c| c.load(Ordering::Relaxed))
}

fn connect_failed(reason: &str) -> AigwError {
    AigwError::local(ErrorKind::ConnectFailed, reason)
}

/// 连接失败的具体原因（进错误卡文案）。
fn connect_reason(e: &io::Error) -> &'static str {
    match e.kind() {
        io::ErrorKind::ConnectionRefused => "连接被拒绝（该地址上没有服务在监听）",
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => "连接超时",
        _ if is_lookup_failure(e) => "域名解析失败（检查地址里的主机名拼写，或本机 DNS 是否可用）",
        _ => "网络不可达",
    }
}

/// 是不是域名解析失败。不能只看 `ErrorKind`：std 把 getaddrinfo 的失败包成
/// 「Uncategorized + `failed to lookup address information: …`」，并不是
/// `NotFound`——只认 kind 的话这条分支永远走不到，主机名拼错的人只会看到
/// 「网络不可达」。固定前缀之外再认几种各平台的原文，防 std 换措辞。
fn is_lookup_failure(e: &io::Error) -> bool {
    let msg = e.to_string();
    msg.contains("lookup address information")
        || msg.contains("getaddrinfo")
        || msg.contains("nodename nor servname")
        || msg.contains("Name or service not known")
        || msg.contains("No such host is known")
}

/// 证书错误翻成人话——这一类用户必须知道该去修什么（换地址、装根证书），而不是
/// 对着一串库内部枚举发呆。
fn certificate_reason(reason: &rustls::CertificateError) -> String {
    use rustls::CertificateError as CE;
    match reason {
        CE::Expired | CE::ExpiredContext { .. } => "证书已过期",
        CE::NotValidYet | CE::NotValidYetContext { .. } => "证书尚未生效",
        CE::NotValidForName | CE::NotValidForNameContext { .. } => "证书与主机名不匹配",
        CE::UnknownIssuer => "签发机构不受信任（自签证书，或企业根证书没有加入本机系统证书库）",
        CE::Revoked => "证书已被吊销",
        other => return format!("证书无效（{other}）"),
    }
    .to_string()
}

/// TLS 握手中的 IO/rustls 错误 → 类别。证书校验与对端告警归 [`ErrorKind::Tls`]
/// （不重试）；底层超时/断连归「连不上」（可重试）。
fn tls_failure(e: &io::Error) -> AigwError {
    if let Some(inner) = e.get_ref() {
        if let Some(rustls_err) = inner.downcast_ref::<rustls::Error>() {
            return match rustls_err {
                rustls::Error::InvalidCertificate(reason) => AigwError::local(
                    ErrorKind::Tls,
                    format!("TLS 证书校验未通过：{}", certificate_reason(reason)),
                ),
                rustls::Error::AlertReceived(alert) => AigwError::local(
                    ErrorKind::Tls,
                    format!("TLS 握手被对端拒绝（{alert:?}）——对方可能不支持 HTTPS，或协议版本/加密套件不匹配"),
                ),
                other => AigwError::local(ErrorKind::Tls, format!("TLS 握手失败：{other}")),
            };
        }
    }
    match e.kind() {
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => connect_failed("TLS 握手超时"),
        io::ErrorKind::ConnectionReset
        | io::ErrorKind::ConnectionAborted
        | io::ErrorKind::UnexpectedEof => {
            connect_failed("TLS 握手时连接被对端关闭（该端口可能不是 HTTPS 服务）")
        }
        _ => connect_failed("TLS 握手失败"),
    }
}

/// 完成握手（带总时限与取消检查）。读超时已是 1 秒轮询片，每片到期回来一次。
fn handshake(
    stream: &mut TlsConn,
    timeout: Duration,
    cancel: Option<&AtomicBool>,
) -> Result<(), AigwError> {
    let started = Instant::now();
    while stream.conn.is_handshaking() {
        if is_cancelled(cancel) {
            return Err(cancelled());
        }
        if started.elapsed() >= timeout {
            return Err(connect_failed("TLS 握手超时"));
        }
        match stream.conn.complete_io(&mut stream.sock) {
            Ok(_) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(e) => return Err(tls_failure(&e)),
        }
    }
    Ok(())
}

/// 建立连接：TCP（握手超时 [`CONNECT_TIMEOUT`]，地址逐个尝试）→ https 时 TLS
/// 握手（同 [`CONNECT_TIMEOUT`] 预算）。`cancel` 只在 TLS 握手期间检查。
pub(crate) fn connect(
    base: &ParsedBaseUrl,
    timeout: Duration,
    cancel: Option<&AtomicBool>,
    tls: Option<&Arc<rustls::ClientConfig>>,
) -> Result<Conn, AigwError> {
    let started = Instant::now();
    let addrs = (base.host.as_str(), base.port)
        .to_socket_addrs()
        .map_err(|e| connect_failed(connect_reason(&e)))?;
    let mut last: Option<io::Error> = None;
    let mut tcp: Option<TcpStream> = None;
    for addr in addrs {
        if is_cancelled(cancel) {
            return Err(cancelled());
        }
        // 多地址（IPv4/IPv6 双栈）逐个试，总时长不超预算
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            break;
        }
        match TcpStream::connect_timeout(&addr, remaining) {
            Ok(s) => {
                tcp = Some(s);
                break;
            }
            Err(e) => last = Some(e),
        }
    }
    let tcp = tcp
        .ok_or_else(|| connect_failed(last.as_ref().map(connect_reason).unwrap_or("无可用地址")))?;
    if !base.secure {
        let _ = tcp.set_nodelay(true);
        return Ok(Conn::Plain(tcp));
    }
    // 握手期的读写超时必须在进入握手前就设好：handshake 靠每个轮询片回来一次
    // 才能查预算与取消旗。此前只在请求期（exchange_inner 的 set_timeouts）设，
    // 对端握手半途停发（连接 ESTABLISHED 却再无字节）时 read 永久阻塞——30s 预算
    // 与用户停止都到不了（真机 sess_60980069 就这样卡死）。
    let _ = tcp.set_read_timeout(Some(POLL_SLICE));
    let _ = tcp.set_write_timeout(Some(WRITE_TIMEOUT));
    let config = match tls {
        Some(c) => Arc::clone(c),
        None => default_tls_config(),
    };
    let server_name = rustls::pki_types::ServerName::try_from(base.host.clone())
        .map_err(|_| bad_endpoint(format!("接口地址的主机名无法用于 TLS：{:?}", base.host)))?;
    let conn = rustls::ClientConnection::new(config, server_name)
        .map_err(|e| AigwError::local(ErrorKind::Tls, format!("TLS 初始化失败：{e}")))?;
    let mut stream = rustls::StreamOwned::new(conn, tcp);
    handshake(
        &mut stream,
        timeout.saturating_sub(started.elapsed()),
        cancel,
    )?;
    let _ = stream.sock.set_nodelay(true);
    Ok(Conn::Tls(Box::new(stream)))
}

/// 响应状态行 + 头部（头部名已转小写便于查找）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResponseHead {
    pub status: u16,
    pub headers: Vec<(String, String)>,
}

impl ResponseHead {
    /// 按名取头部值（不区分大小写——存的时候已小写）。
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    /// 依据头部确定 body 读法。
    pub fn body_mode(&self) -> BodyMode {
        if let Some(te) = self.header("transfer-encoding") {
            if te.to_ascii_lowercase().contains("chunked") {
                return BodyMode::Chunked;
            }
        }
        if let Some(cl) = self.header("content-length") {
            if let Ok(n) = cl.trim().parse::<usize>() {
                return BodyMode::Length { remaining: n };
            }
        }
        // 既无长度也无 chunked：读到连接关闭（错误体常见形态）
        BodyMode::Eof
    }
}

/// body 读法。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BodyMode {
    /// Content-Length 定长。
    Length { remaining: usize },
    /// chunked 分块（手写解码）。
    Chunked,
    /// 读到连接关闭。
    Eof,
}

/// chunked 解码内部状态。
#[derive(Debug, Clone, PartialEq, Eq)]
enum ChunkState {
    /// 等待读取下一块的大小行。
    AtHeader,
    /// 当前块剩余字节数。
    InData(usize),
    /// 终止块（0 长度）+ trailer 节已读完。
    Done,
}

/// 带内部缓冲的 body 读取器：先用于读响应头（原始行），切换 `BodyMode` 后按对应
/// 语义逐字节/逐行读 body。泛型 `R` 便于用内存 reader 做单元测试。
///
/// 等待控制（[`BodyReader::set_wait`]）：设了空闲上限后，底层读超时（轮询片）
/// 不再直接判定失败，而是回来查取消旗、给空闲计时续期；累计无数据超过上限才报
/// 空闲超时。没设上限的 reader（内存测试件）保持「一次读超时即空闲超时」。
pub(crate) struct BodyReader<R: Read> {
    inner: R,
    buf: Vec<u8>,
    pos: usize,
    mode: BodyMode,
    chunk_state: ChunkState,
    /// 连续无数据的上限；None=不做等待控制
    idle_limit: Option<Duration>,
    /// 等待期间置位即断开（用户停止）
    cancel: Option<Arc<AtomicBool>>,
    /// 逐片调整底层读超时（真实套接字用；内存测试件为 None）
    tune: Option<fn(&mut R, Duration) -> io::Result<()>>,
}

impl<R: Read> BodyReader<R> {
    /// 初始为 Eof 模式（读响应头阶段模式无意义，头部读完务必 `set_mode`）。
    pub fn new(inner: R) -> Self {
        Self {
            inner,
            buf: Vec::new(),
            pos: 0,
            mode: BodyMode::Eof,
            chunk_state: ChunkState::AtHeader,
            idle_limit: None,
            cancel: None,
            tune: None,
        }
    }

    /// 注入「调整底层读超时」的手段（套接字）。注入后每个轮询片的长度取
    /// 「轮询片与剩余空闲额度」的较小值——空闲上限短于轮询片时也能准点超时。
    pub fn with_read_timeout_tuner(mut self, tune: fn(&mut R, Duration) -> io::Result<()>) -> Self {
        self.tune = Some(tune);
        self
    }

    /// 等待控制：连续无数据超过 `idle_limit` 报空闲超时；`cancel` 置位即断开。
    /// （套接字的读超时须已是短轮询片，见 [`Conn::set_timeouts`]。）
    pub fn set_wait(&mut self, idle_limit: Duration, cancel: Option<Arc<AtomicBool>>) {
        self.idle_limit = Some(idle_limit);
        self.cancel = cancel;
    }

    /// 头部读完之后切换 body 读法。
    pub fn set_mode(&mut self, mode: BodyMode) {
        if mode == BodyMode::Chunked {
            self.chunk_state = ChunkState::AtHeader;
        }
        self.mode = mode;
    }

    fn check_cancel(&self) -> Result<(), AigwError> {
        if is_cancelled(self.cancel.as_deref()) {
            Err(cancelled())
        } else {
            Ok(())
        }
    }

    /// 从底层读取填充缓冲；返回 false 表示底层干净 EOF。
    fn fill(&mut self) -> Result<bool, AigwError> {
        if self.pos < self.buf.len() {
            return Ok(true);
        }
        self.buf.clear();
        self.pos = 0;
        let mut tmp = [0u8; 16 * 1024];
        let idle_started = Instant::now();
        loop {
            self.check_cancel()?;
            // 空闲额度耗尽（先于 read 判，免得给套接字设 0 时长超时）
            if matches!(self.idle_limit, Some(limit) if idle_started.elapsed() >= limit) {
                return Err(AigwError::StreamInterrupted(StreamBreak::IdleTimeout));
            }
            // 每片 = min(轮询片, 剩余空闲额度)：片到期回来看取消旗与计时
            if let Some(tune) = self.tune {
                let slice = match self.idle_limit {
                    Some(limit) => POLL_SLICE.min(limit.saturating_sub(idle_started.elapsed())),
                    None => POLL_SLICE,
                };
                let _ = (tune)(&mut self.inner, slice);
            }
            match self.inner.read(&mut tmp) {
                Ok(0) => return Ok(false),
                Ok(n) => {
                    self.buf.extend_from_slice(&tmp[..n]);
                    return Ok(true);
                }
                // EINTR 重试
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                // 轮询片到期（WouldBlock/TimedOut）：继续循环（循环顶查取消、看额度）；
                // 没设等待控制的 reader 一次读超时即空闲超时
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    if self.idle_limit.is_none() {
                        return Err(AigwError::StreamInterrupted(StreamBreak::IdleTimeout));
                    }
                }
                // 其余 IO 错误=连接被重置/中止
                Err(_) => return Err(AigwError::StreamInterrupted(StreamBreak::ConnectionReset)),
            }
        }
    }

    /// 取下一个原始字节（不经 body 模式语义）；None = 干净 EOF。
    fn next_raw_byte(&mut self) -> Result<Option<u8>, AigwError> {
        if !self.fill()? {
            return Ok(None);
        }
        let b = self.buf[self.pos];
        self.pos += 1;
        Ok(Some(b))
    }

    /// 按 body 模式取下一个 body 字节：
    /// - Length：耗尽即 body 结束（Ok(None)）；未耗尽遇 EOF → 断流；
    /// - Chunked：跨块透明续读，0 长度块 + trailer 后结束（Ok(None)）；帧不完整 → 断流；
    /// - Eof：连接关闭即结束（Ok(None)）。
    fn next_body_byte(&mut self) -> Result<Option<u8>, AigwError> {
        match self.mode {
            BodyMode::Eof => self.next_raw_byte(),
            BodyMode::Length { remaining } => {
                if remaining == 0 {
                    return Ok(None);
                }
                let b = self
                    .next_raw_byte()?
                    .ok_or(AigwError::StreamInterrupted(StreamBreak::ClosedEarly))?;
                if let BodyMode::Length { remaining } = &mut self.mode {
                    *remaining -= 1;
                }
                Ok(Some(b))
            }
            BodyMode::Chunked => loop {
                match self.chunk_state {
                    ChunkState::Done => return Ok(None),
                    ChunkState::InData(n) => {
                        if n == 0 {
                            // 上一块数据已读完：吃掉块尾 CRLF（宽容处理，读到行尾即可）
                            self.read_raw_line()?
                                .ok_or(AigwError::StreamInterrupted(StreamBreak::ClosedEarly))?;
                            self.chunk_state = ChunkState::AtHeader;
                        } else {
                            let b = self
                                .next_raw_byte()?
                                .ok_or(AigwError::StreamInterrupted(StreamBreak::ClosedEarly))?;
                            self.chunk_state = ChunkState::InData(n - 1);
                            return Ok(Some(b));
                        }
                    }
                    ChunkState::AtHeader => {
                        let line = self
                            .read_raw_line()?
                            .ok_or(AigwError::StreamInterrupted(StreamBreak::ClosedEarly))?;
                        let size = parse_chunk_size(&line)?;
                        if size == 0 {
                            // 终止块：trailer 节以空行结束
                            loop {
                                let trailer = self.read_raw_line()?.ok_or(
                                    AigwError::StreamInterrupted(StreamBreak::ClosedEarly),
                                )?;
                                if trailer.trim().is_empty() {
                                    break;
                                }
                            }
                            self.chunk_state = ChunkState::Done;
                            return Ok(None);
                        }
                        self.chunk_state = ChunkState::InData(size);
                    }
                }
            },
        }
    }

    /// 读一行（原始层：不区分 body 模式，读到底层 `\n` 为止；行内容含 `\n`）。
    /// None = 读取前已干净 EOF；行中途 EOF 视为断流。
    fn read_raw_line(&mut self) -> Result<Option<String>, AigwError> {
        let mut out = Vec::new();
        loop {
            match self.next_raw_byte()? {
                Some(b) => {
                    out.push(b);
                    if b == b'\n' {
                        break;
                    }
                }
                None => {
                    if out.is_empty() {
                        return Ok(None);
                    }
                    // 帧中途断开
                    return Err(AigwError::StreamInterrupted(StreamBreak::ClosedEarly));
                }
            }
        }
        Ok(Some(String::from_utf8_lossy(&out).into_owned()))
    }

    /// 读一行 SSE 数据（经 body 模式语义）。None = body 干净结束；
    /// body 末尾无换行的残留半行也会作为最后一行返回。
    pub fn read_line(&mut self) -> Result<Option<String>, AigwError> {
        let mut out = Vec::new();
        loop {
            match self.next_body_byte()? {
                Some(b) => {
                    out.push(b);
                    if b == b'\n' {
                        break;
                    }
                }
                None => {
                    if out.is_empty() {
                        return Ok(None);
                    }
                    break;
                }
            }
        }
        Ok(Some(String::from_utf8_lossy(&out).into_owned()))
    }

    /// 尽力读取剩余 body 字节（错误体解析用；上限 64KB，出错/截断容忍）。
    pub fn read_body_bytes(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        while out.len() < 64 * 1024 {
            match self.next_body_byte() {
                Ok(Some(b)) => out.push(b),
                _ => break,
            }
        }
        out
    }
}

/// 解析 chunk 大小行（"1a\r\n" / "1a;ext=1\r\n"），十六进制。
fn parse_chunk_size(line: &str) -> Result<usize, AigwError> {
    let hex = line.trim().split(';').next().unwrap_or("").trim();
    usize::from_str_radix(hex, 16).map_err(|_| {
        AigwError::local(
            ErrorKind::Protocol,
            format!("非法 chunked 大小行：{line:?}"),
        )
    })
}

/// 读取响应状态行 + 头部。头部阶段任何 IO 失败由调用方归类。
pub(crate) fn read_response_head<R: Read>(
    reader: &mut BodyReader<R>,
) -> Result<ResponseHead, AigwError> {
    // 状态行之前即 EOF：对端收到请求后未回任何字节就断开——由 client.rs 归并「连不上」
    let status_line = reader
        .read_raw_line()?
        .ok_or(AigwError::StreamInterrupted(StreamBreak::ClosedEarly))?;
    let mut parts = status_line.trim_end().splitn(3, ' ');
    let version = parts.next().unwrap_or_default();
    if !version.starts_with("HTTP/") {
        return Err(AigwError::local(
            ErrorKind::BadEndpoint,
            format!("对端返回的不是 HTTP 响应：{status_line:?}"),
        ));
    }
    let status = parts
        .next()
        .and_then(|s| s.trim().parse::<u16>().ok())
        .ok_or_else(|| {
            AigwError::local(
                ErrorKind::Protocol,
                format!("状态码不可解析：{status_line:?}"),
            )
        })?;
    let mut headers = Vec::new();
    loop {
        let line = reader
            .read_raw_line()?
            .ok_or(AigwError::StreamInterrupted(StreamBreak::ClosedEarly))?;
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
        }
    }
    Ok(ResponseHead { status, headers })
}

/// `Retry-After` 头 → 时长。只认「秒数」形态（HTTP 日期形态少见，忽略）。
pub(crate) fn parse_retry_after(value: &str) -> Option<Duration> {
    let secs: u64 = value.trim().parse().ok()?;
    // 荒谬的大值按「没给」处理——调用方回落到退避节奏，而不是真的等一年
    (secs <= 3600).then(|| Duration::from_secs(secs))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 模拟 TCP 分段的 reader：每次 read 至多返回 max 字节，
    /// 用于验证 chunked/定长解码在任意读块边界下都正确。
    struct ChunksReader {
        data: Vec<u8>,
        pos: usize,
        max: usize,
    }

    impl ChunksReader {
        fn new(data: &[u8], max: usize) -> Self {
            Self {
                data: data.to_vec(),
                pos: 0,
                max,
            }
        }
    }

    impl Read for ChunksReader {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            if self.pos >= self.data.len() {
                return Ok(0);
            }
            let n = out.len().min(self.max).min(self.data.len() - self.pos);
            out[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    /// 模拟「迟迟不来数据」的套接字：读超时表现为 WouldBlock，可由外部置位放行
    /// 或永久无数据。
    struct StalledReader {
        data: Vec<u8>,
        pos: usize,
        /// 每次读超时前真实等待的时长（模拟 1 秒轮询片，测试里压到毫秒级）
        stall: Duration,
    }

    impl Read for StalledReader {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            if self.pos < self.data.len() {
                let n = out.len().min(self.data.len() - self.pos);
                out[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
                self.pos += n;
                return Ok(n);
            }
            std::thread::sleep(self.stall);
            Err(io::Error::new(io::ErrorKind::WouldBlock, "timed out"))
        }
    }

    fn url(s: &str) -> ParsedBaseUrl {
        parse_base_url(s).unwrap_or_else(|e| panic!("{s} 应可解析：{e}"))
    }

    #[test]
    fn parse_base_url_variants() {
        // http + 显式端口
        assert_eq!(
            url("http://127.0.0.1:8091"),
            ParsedBaseUrl {
                secure: false,
                host: "127.0.0.1".into(),
                port: 8091,
                path: String::new()
            }
        );
        // https 默认 443；尾随斜杠容忍
        assert_eq!(url("https://api.openai.com/").port, 443);
        // 带版本路径（智谱）
        let zhipu = url("https://open.bigmodel.cn/api/paas/v4");
        assert!(zhipu.secure);
        assert_eq!(zhipu.path, "api/paas/v4");
        assert_eq!(
            zhipu.endpoint("/chat/completions"),
            "/api/paas/v4/chat/completions"
        );
        // 无路径前缀
        assert_eq!(
            url("http://127.0.0.1:11434/v1").endpoint("/models"),
            "/v1/models"
        );
        assert_eq!(
            url("http://localhost").endpoint("/chat/completions"),
            "/chat/completions"
        );
        // IPv6 字面量
        let v6 = url("http://[::1]:8080/v1/");
        assert_eq!(v6.host, "::1");
        assert_eq!(v6.port, 8080);
        // 查询串与片段不进路径
        assert_eq!(url("https://h.example/v1?x=1#frag").path, "v1");
    }

    #[test]
    fn parse_base_url_rejects_invalid() {
        let cases = [
            "127.0.0.1:8091",      // 缺协议
            "ftp://h/v1",          // 未知协议
            "http://",             // 缺主机
            "http://user:pw@h/v1", // 不支持 userinfo
            "http://h:notaport",   // 端口非法
            "http://[::1/v1",      // IPv6 缺右括号
            "http://h:80x/v1",     // 端口非法（带尾部字母）
        ];
        for case in cases {
            let err = parse_base_url(case).expect_err(case);
            assert_eq!(err.kind(), ErrorKind::BadEndpoint, "{case} → {err}");
            assert!(!err.is_retryable(), "{case} 不应可重试");
        }
    }

    #[test]
    fn host_header_omits_default_port() {
        assert_eq!(
            url("https://api.openai.com/v1").host_header(),
            "api.openai.com"
        );
        assert_eq!(url("http://h.example").host_header(), "h.example");
        assert_eq!(
            url("http://127.0.0.1:11434/v1").host_header(),
            "127.0.0.1:11434"
        );
        assert_eq!(url("https://h:8443").host_header(), "h:8443");
        assert_eq!(url("http://[::1]:8080").host_header(), "[::1]:8080");
    }

    #[test]
    fn build_request_contains_method_path_headers_and_body() {
        let base = url("https://api.openai.com/v1");
        let bytes = build_request_bytes(
            &base,
            &RequestSpec {
                method: "POST",
                path: base.endpoint("/chat/completions"),
                bearer: Some("sk-xyz"),
                accept: "text/event-stream",
                body: Some(r#"{"model":"m"}"#),
            },
        );
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.starts_with("POST /v1/chat/completions HTTP/1.1\r\n"));
        assert!(text.contains("Host: api.openai.com\r\n"));
        assert!(text.contains("Authorization: Bearer sk-xyz\r\n"));
        assert!(text.contains("Content-Type: application/json\r\n"));
        assert!(text.contains("Accept: text/event-stream\r\n"));
        assert!(text.contains("Content-Length: 13\r\n"));
        assert!(text.contains("Connection: close\r\n"));
        assert!(text.ends_with(r#"{"model":"m"}"#));
    }

    /// 无密钥的供应商（本地推理服务）：不发 Authorization 头；GET 无 body 无 Content-Length
    #[test]
    fn build_request_omits_auth_and_body_when_absent() {
        let base = url("http://127.0.0.1:11434/v1");
        let text = String::from_utf8(build_request_bytes(
            &base,
            &RequestSpec {
                method: "GET",
                path: base.endpoint("/models"),
                bearer: Some(""),
                accept: "application/json",
                body: None,
            },
        ))
        .unwrap();
        assert!(text.starts_with("GET /v1/models HTTP/1.1\r\n"));
        assert!(!text.contains("Authorization"), "{text}");
        assert!(!text.contains("Content-Length"), "{text}");
        assert!(text.contains("Host: 127.0.0.1:11434\r\n"));
    }

    /// 密钥含控制字符（换行/制表/非 ASCII）：拒发 Authorization 头——原样拼进请求
    /// 头会拆开请求、注入后续头行；粘贴事故只应表现为 401，不该变成畸形请求
    #[test]
    fn build_request_refuses_bearer_with_control_chars() {
        let base = url("https://api.openai.com/v1");
        for bad in [
            "sk-a\r\nX-Injected: 1",
            "sk-a\nsk-b",
            "sk\ta",
            "sk\u{7f}a",
            "sk-a\u{80}",
            "sk a",
        ] {
            let text = String::from_utf8(build_request_bytes(
                &base,
                &RequestSpec {
                    method: "GET",
                    path: base.endpoint("/models"),
                    bearer: Some(bad),
                    accept: "application/json",
                    body: None,
                },
            ))
            .unwrap();
            assert!(!text.contains("Authorization"), "{bad:?}: {text}");
            assert!(!text.contains("X-Injected"), "{bad:?}: {text}");
        }
    }

    #[test]
    fn retry_after_header_parsing() {
        assert_eq!(parse_retry_after("7"), Some(Duration::from_secs(7)));
        assert_eq!(parse_retry_after(" 12 "), Some(Duration::from_secs(12)));
        // HTTP 日期形态 / 负数 / 荒谬大值：按没给处理
        assert_eq!(parse_retry_after("Wed, 21 Oct 2026 07:28:00 GMT"), None);
        assert_eq!(parse_retry_after("-1"), None);
        assert_eq!(parse_retry_after("999999"), None);
    }

    /// chunked 解码：数据块跨任意读块边界（每次底层 read 仅 1~3 字节）仍正确。
    #[test]
    fn chunked_decode_across_read_boundaries() {
        let frame1 = "data: {\"a\"}\n\n";
        let frame2 = "x";
        let mut wire = String::new();
        wire.push_str(&format!("{:x}\r\n{}\r\n", frame1.len(), frame1));
        wire.push_str(&format!("{:x}\r\n{}\r\n", frame2.len(), frame2));
        wire.push_str("0\r\n\r\n");

        for max in [1, 2, 3, 4096] {
            let mut reader = BodyReader::new(ChunksReader::new(wire.as_bytes(), max));
            reader.set_mode(BodyMode::Chunked);
            let line = reader.read_line().unwrap().unwrap();
            assert_eq!(line, "data: {\"a\"}\n");
            let blank = reader.read_line().unwrap().unwrap();
            assert_eq!(blank, "\n");
            let tail = reader.read_line().unwrap().unwrap();
            assert_eq!(tail, "x");
            assert!(
                reader.read_line().unwrap().is_none(),
                "max={max} 应干净结束"
            );
        }
    }

    /// chunked：chunk 扩展（";ext=1"）、trailer 节、read_body_bytes 全量读。
    #[test]
    fn chunked_with_extensions_and_trailers() {
        let wire = "5;ext=1\r\nhello\r\n0\r\nX-Trace: t1\r\nX-Trace: t2\r\n\r\n";
        let mut reader = BodyReader::new(ChunksReader::new(wire.as_bytes(), 3));
        reader.set_mode(BodyMode::Chunked);
        assert_eq!(reader.read_body_bytes(), b"hello".to_vec());
        assert!(reader.read_line().unwrap().is_none());
    }

    /// 非法 chunk 大小行 → 协议类别（不重试）。
    #[test]
    fn chunked_bad_size_line_is_protocol_error() {
        let wire = "zz\r\nhello\r\n";
        let mut reader = BodyReader::new(ChunksReader::new(wire.as_bytes(), 8));
        reader.set_mode(BodyMode::Chunked);
        let err = reader.read_line().unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Protocol);
        assert!(!err.is_retryable());
    }

    /// Content-Length：读满即止；声明长度未读完即 EOF → 断流。
    #[test]
    fn content_length_mode_exact_and_premature_eof() {
        let mut reader = BodyReader::new(ChunksReader::new(b"abcde", 2));
        reader.set_mode(BodyMode::Length { remaining: 5 });
        assert_eq!(reader.read_body_bytes(), b"abcde".to_vec());
        assert!(reader.read_line().unwrap().is_none());

        let mut short = BodyReader::new(ChunksReader::new(b"abc", 8));
        short.set_mode(BodyMode::Length { remaining: 5 });
        assert_eq!(
            short.read_line().unwrap_err(),
            AigwError::StreamInterrupted(StreamBreak::ClosedEarly)
        );
    }

    /// EOF 模式：连接关闭即 body 结束（错误体常见：无 CL、Connection: close）。
    #[test]
    fn eof_mode_reads_until_close() {
        let mut reader = BodyReader::new(ChunksReader::new(b"{\"code\":8050}", 4));
        reader.set_mode(BodyMode::Eof);
        assert_eq!(reader.read_body_bytes(), b"{\"code\":8050}".to_vec());
        assert!(reader.read_line().unwrap().is_none());
    }

    /// 响应头解析 + 头部决定 body 模式；非 HTTP 响应 → 接口地址不对。
    #[test]
    fn read_response_head_and_body_mode() {
        let wire = b"HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nRetry-After: 3\r\nContent-Length: 9\r\n\r\n{\"x\":1}";
        let mut reader = BodyReader::new(ChunksReader::new(wire, 5));
        let head = read_response_head(&mut reader).unwrap();
        assert_eq!(head.status, 429);
        assert_eq!(head.header("content-type"), Some("application/json"));
        assert_eq!(head.header("retry-after"), Some("3"));
        assert_eq!(head.body_mode(), BodyMode::Length { remaining: 9 });
        reader.set_mode(head.body_mode());
        assert_eq!(reader.read_body_bytes(), b"{\"x\":1}".to_vec());

        let chunked = b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n";
        let mut r2 = BodyReader::new(ChunksReader::new(chunked, 7));
        let h2 = read_response_head(&mut r2).unwrap();
        assert_eq!(h2.status, 200);
        assert_eq!(h2.body_mode(), BodyMode::Chunked);

        let close = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n";
        let mut r3 = BodyReader::new(ChunksReader::new(close, 7));
        let h3 = read_response_head(&mut r3).unwrap();
        assert_eq!(h3.body_mode(), BodyMode::Eof);

        // 状态行损坏（如连到了非 HTTP 服务）→ 接口地址不对
        let mut r4 = BodyReader::new(ChunksReader::new(b"GARBAGE\r\n\r\n", 7));
        let err = read_response_head(&mut r4).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::BadEndpoint);
    }

    /// 设了等待控制：读超时后循环顶先看额度是否耗尽，未耗尽继续等
    #[test]
    fn wait_control_rechecks_budget_before_next_read() {
        let mut reader = BodyReader::new(StalledReader {
            data: Vec::new(),
            pos: 0,
            stall: Duration::from_millis(1),
        });
        reader.set_wait(Duration::from_millis(30), None);
        assert_eq!(
            reader.read_line().unwrap_err(),
            AigwError::StreamInterrupted(StreamBreak::IdleTimeout)
        );
    }

    /// 没设等待控制的 reader：一次读超时即空闲超时（旧语义，内存测试件走这里）
    #[test]
    fn without_wait_control_timeout_is_idle_immediately() {
        let mut reader = BodyReader::new(StalledReader {
            data: b"HTTP/1.1 200 OK\r\n\r\n".to_vec(),
            pos: 0,
            stall: Duration::from_millis(1),
        });
        // 已有数据照常读到
        assert_eq!(reader.read_line().unwrap().unwrap(), "HTTP/1.1 200 OK\r\n");
        assert_eq!(reader.read_line().unwrap().unwrap(), "\r\n");
        // 数据耗尽后一次读超时即空闲超时
        let err = reader.read_line().unwrap_err();
        assert_eq!(err, AigwError::StreamInterrupted(StreamBreak::IdleTimeout));
    }

    /// 等待控制下：读超时只是轮询片，数据迟迟不来时累计到空闲上限才报超时
    #[test]
    fn wait_control_reports_idle_after_limit() {
        let mut reader = BodyReader::new(StalledReader {
            data: Vec::new(),
            pos: 0,
            stall: Duration::from_millis(5),
        });
        reader.set_wait(Duration::from_millis(60), None);
        let started = Instant::now();
        let err = reader.read_line().unwrap_err();
        assert_eq!(err, AigwError::StreamInterrupted(StreamBreak::IdleTimeout));
        let waited = started.elapsed();
        assert!(waited >= Duration::from_millis(60), "提前放弃：{waited:?}");
        assert!(waited < Duration::from_secs(2), "等太久：{waited:?}");
    }

    /// 等待控制下：取消旗在空闲期置位 → 立刻以「已取消」断开，不必等到空闲上限
    #[test]
    fn wait_control_breaks_on_cancel() {
        let cancel = Arc::new(AtomicBool::new(false));
        let mut reader = BodyReader::new(StalledReader {
            data: Vec::new(),
            pos: 0,
            stall: Duration::from_millis(5),
        });
        // 空闲上限设得很长：没有取消的话这个用例会跑满 60 秒
        reader.set_wait(Duration::from_secs(60), Some(Arc::clone(&cancel)));
        let setter = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            cancel.store(true, Ordering::Relaxed);
        });
        let started = Instant::now();
        let err = reader.read_line().unwrap_err();
        assert!(err.is_cancelled(), "{err}");
        assert!(!err.is_retryable());
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "取消后应立刻返回，实际 {:?}",
            started.elapsed()
        );
        setter.join().unwrap();
    }

    /// 取消旗已置位时再读：不等轮询片，直接取消
    #[test]
    fn wait_control_cancel_checked_before_read() {
        let cancel = Arc::new(AtomicBool::new(true));
        let mut reader = BodyReader::new(ChunksReader::new(b"data: x\n\n", 4));
        reader.set_wait(Duration::from_secs(60), Some(cancel));
        assert!(reader.read_line().unwrap_err().is_cancelled());
    }

    /// 本机回环上的真实连接：http 明文连通，`Conn` 可读可写。
    #[test]
    fn connect_plain_round_trip() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let n = sock.read(&mut buf).unwrap();
            let got = String::from_utf8_lossy(&buf[..n]).to_string();
            let body = "pong";
            sock.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .unwrap();
            got
        });
        let base = url(&format!("http://127.0.0.1:{port}/v1"));
        let mut conn = connect(&base, CONNECT_TIMEOUT, None, None).unwrap();
        conn.set_timeouts();
        let spec = RequestSpec {
            method: "GET",
            path: base.endpoint("/models"),
            bearer: None,
            accept: "application/json",
            body: None,
        };
        conn.write_all(&build_request_bytes(&base, &spec)).unwrap();
        let mut reader = BodyReader::new(conn);
        reader.set_wait(Duration::from_secs(10), None);
        let head = read_response_head(&mut reader).unwrap();
        assert_eq!(head.status, 200);
        reader.set_mode(head.body_mode());
        assert_eq!(reader.read_body_bytes(), b"pong".to_vec());
        let got = server.join().unwrap();
        assert!(got.starts_with("GET /v1/models HTTP/1.1\r\n"), "{got}");
    }

    /// 连不上：端口上没有服务 → 「连不上」类别（可重试）；原因进文案
    #[test]
    fn connect_refused_is_connect_failed() {
        // 借一个临时端口后立刻释放：这个端口上没有监听
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let base = url(&format!("http://127.0.0.1:{port}"));
        let err = connect(&base, CONNECT_TIMEOUT, None, None).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::ConnectFailed);
        assert!(err.is_retryable());
        assert!(err.to_string().contains("连接被拒绝"), "{err}");
    }

    /// 主机名拼错 → 原因要写明「域名解析失败」（而不是笼统的「网络不可达」）。
    /// std 在 macOS 上实测给的是 `Uncategorized` + 「failed to lookup address
    /// information: nodename nor servname provided, or not known」，不是 `NotFound`；
    /// `Uncategorized` 在稳定版 Rust 里构造不出来，测试用 `io::Error::other` 配同样的原文
    #[test]
    fn connect_reason_names_lookup_failure() {
        let lookup_errors = [
            // macOS / BSD：std 的固定前缀 + 系统给的原因
            io::Error::other(
                "failed to lookup address information: nodename nor servname provided, or not known",
            ),
            // glibc
            io::Error::new(
                io::ErrorKind::NotFound,
                "failed to lookup address information: Name or service not known",
            ),
            // Windows 的系统措辞单独出现也要认（防 std 换前缀）
            io::Error::other("No such host is known. (os error 11001)"),
        ];
        for e in &lookup_errors {
            let reason = connect_reason(e);
            assert!(reason.contains("域名解析失败"), "{e} → {reason}");
        }
        // 别的原因不受影响
        let unreachable = connect_reason(&io::Error::other("Network is unreachable"));
        assert!(unreachable.contains("网络不可达"), "{unreachable}");
        let timed_out = connect_reason(&io::Error::new(io::ErrorKind::TimedOut, "timed out"));
        assert!(timed_out.contains("连接超时"), "{timed_out}");
    }

    /// 真去解析一个不存在的主机：无论本机解析器回什么措辞，都应落到「域名解析失败」
    #[test]
    fn connect_reason_on_real_lookup_failure() {
        // .invalid 是保留顶级域（RFC 6761），永远解析不出来
        let err = ("no-such-host.bbc-probe.invalid", 443u16)
            .to_socket_addrs()
            .expect_err(".invalid 域名不应解析成功");
        let reason = connect_reason(&err);
        assert!(reason.contains("域名解析失败"), "{err} → {reason}");
    }
}
#[cfg(test)]
mod tls_tests {
    use super::*;
    use rustls::pki_types::pem::PemObject;
    use std::net::TcpListener;

    /// 测试用自签证书：CN 与 SAN 只有 IP 127.0.0.1，有效期 100 年。生成命令：
    /// `openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes
    ///  -subj "/CN=127.0.0.1" -addext "subjectAltName=IP:127.0.0.1"
    ///  -addext "basicConstraints=critical,CA:FALSE" -addext "extendedKeyUsage=serverAuth"
    ///  -days 36500`
    ///
    /// `CA:FALSE` 不能省：openssl 默认给自签证书 `CA:TRUE`，rustls 的校验器拒绝
    /// 把 CA 证书当服务器证书用（`CaUsedAsEndEntity`）——内网自签证书照默认参数
    /// 做就会撞上，届时错误卡显示「证书无效」。
    /// （只做测试件，无敏感性）。没有 DNS 名——正好用来验「证书与主机名不匹配」。
    const CERT: &str = r#"
-----BEGIN CERTIFICATE-----
MIIBojCCAUigAwIBAgIUNN9EY/HtYg1QPTLqaeH+gPkovHMwCgYIKoZIzj0EAwIw
FDESMBAGA1UEAwwJMTI3LjAuMC4xMCAXDTI2MTIwNjA5MDIwNVoYDzIxMjYxMTEy
MDkwMjA1WjAUMRIwEAYDVQQDDAkxMjcuMC4wLjEwWTATBgcqhkjOPQIBBggqhkjO
PQMBBwNCAATmQW8EVkC4rlSfPvyNtsXND5qT41hku302HHahi4L183Bxfi5ZPTft
1Bcixn2XrNIwTJNyqxmbFOvFXH13oKdQo3YwdDAdBgNVHQ4EFgQUXVsWvjBGBcCe
24KlKvxJmuHmwXMwHwYDVR0jBBgwFoAUXVsWvjBGBcCe24KlKvxJmuHmwXMwDwYD
VR0RBAgwBocEfwAAATAMBgNVHRMBAf8EAjAAMBMGA1UdJQQMMAoGCCsGAQUFBwMB
MAoGCCqGSM49BAMCA0gAMEUCIQDgsut65QTehcVX+WaXcOr4UFMZkloSlJVFTQwS
wPQzzgIgC3MsWeT1cgXZt4/ArSYhloWwZuJaxZLxFXTIHdTSwWY=
-----END CERTIFICATE-----
        "#;
    const KEY: &str = r#"
-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgUKeNaUzlmQQ1lLns
rjhTzxceA8kFESui++zg3HGcE7ShRANCAATmQW8EVkC4rlSfPvyNtsXND5qT41hk
u302HHahi4L183Bxfi5ZPTft1Bcixn2XrNIwTJNyqxmbFOvFXH13oKdQ
-----END PRIVATE KEY-----
        "#;
    fn server_config() -> Arc<rustls::ServerConfig> {
        let cert = rustls::pki_types::CertificateDer::from_pem_slice(CERT.as_bytes())
            .expect("解析测试证书");
        let key =
            rustls::pki_types::PrivateKeyDer::from_pem_slice(KEY.as_bytes()).expect("解析测试私钥");
        let mut config = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .expect("组装服务端配置");
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Arc::new(config)
    }

    /// 起一个 TLS 服务端：每条连接完成握手、读到请求头后回 `respond` 给的响应。
    /// 返回端口。
    fn tls_server(
        config: Arc<rustls::ServerConfig>,
        respond: impl Fn(&str) -> Vec<u8> + Send + 'static,
    ) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let mut tls = match rustls::ServerConnection::new(Arc::clone(&config)) {
                    Ok(conn) => rustls::StreamOwned::new(conn, stream),
                    Err(_) => continue,
                };
                while tls.conn.is_handshaking() {
                    match tls.conn.complete_io(&mut tls.sock) {
                        Ok(_) => {}
                        Err(e)
                            if matches!(
                                e.kind(),
                                io::ErrorKind::WouldBlock
                                    | io::ErrorKind::TimedOut
                                    | io::ErrorKind::Interrupted
                            ) => {}
                        Err(_) => break,
                    }
                }
                let _ = tls.sock.set_read_timeout(Some(Duration::from_secs(5)));
                let mut raw = Vec::new();
                let mut buf = [0u8; 1024];
                while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
                    match tls.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => raw.extend_from_slice(&buf[..n]),
                    }
                }
                let response = respond(&String::from_utf8_lossy(&raw));
                let _ = tls.write_all(&response);
                let _ = tls.flush();
            }
        });
        port
    }

    /// 信任测试证书的客户端配置
    fn trusting_config() -> Arc<rustls::ClientConfig> {
        let mut roots = rustls::RootCertStore::empty();
        roots
            .add(rustls::pki_types::CertificateDer::from_pem_slice(CERT.as_bytes()).unwrap())
            .unwrap();
        tls_client_config(roots)
    }

    fn models_request() -> RequestSpec<'static> {
        RequestSpec {
            method: "GET",
            path: "/v1/models".to_string(),
            bearer: None,
            accept: "application/json",
            body: None,
        }
    }

    fn round_trip(conn: &mut Conn, base: &ParsedBaseUrl) -> String {
        conn.set_timeouts();
        conn.write_all(&build_request_bytes(base, &models_request()))
            .unwrap();
        // 经 TLS 连接逐片调整底层套接字的读超时（生产路径用的同一回调）
        let mut reader =
            BodyReader::new(&mut *conn).with_read_timeout_tuner(|conn, d| tune_conn(conn, d));
        reader.set_wait(Duration::from_secs(10), None);
        let head = read_response_head(&mut reader).unwrap();
        assert_eq!(head.status, 200);
        reader.set_mode(head.body_mode());
        String::from_utf8_lossy(&reader.read_body_bytes()).into_owned()
    }

    /// 握手完成、ALPN 协商到 http/1.1、经 TLS 发请求读响应。
    #[test]
    fn tls_handshake_and_round_trip() {
        let port = tls_server(server_config(), |_| function_response());
        let base = parse_base_url(&format!("https://127.0.0.1:{port}/v1")).unwrap();
        let mut conn = connect(&base, CONNECT_TIMEOUT, None, Some(&trusting_config())).unwrap();
        if let Conn::Tls(tls) = &conn {
            assert_eq!(tls.conn.alpn_protocol(), Some(b"http/1.1".as_slice()));
        } else {
            panic!("https 应建立 TLS 连接");
        }
        assert_eq!(round_trip(&mut conn, &base), "pong");
    }

    fn function_response() -> Vec<u8> {
        b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\npong".to_vec()
    }

    /// 证书不在信任链上（自签、系统证书库里没有）→ 「证书校验失败」，不重试，
    /// 文案说明该去修什么。
    #[test]
    fn tls_untrusted_certificate_is_reported_as_tls() {
        let port = tls_server(server_config(), |_| function_response());
        let base = parse_base_url(&format!("https://127.0.0.1:{port}")).unwrap();
        let err = connect(&base, CONNECT_TIMEOUT, None, None).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Tls, "{err}");
        assert!(!err.is_retryable());
        assert!(err.to_string().contains("签发机构不受信任"), "{err}");
    }

    /// 证书与主机名不匹配（证书只有 IP 名，却用 localhost 访问）→ 同样不重试
    #[test]
    fn tls_hostname_mismatch_is_reported_as_tls() {
        let port = tls_server(server_config(), |_| function_response());
        let base = parse_base_url(&format!("https://localhost:{port}")).unwrap();
        let err = connect(&base, CONNECT_TIMEOUT, None, Some(&trusting_config())).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Tls, "{err}");
        assert!(err.to_string().contains("主机名不匹配"), "{err}");
    }

    /// 对端在握手时直接关闭连接 → 归「连不上」（可重试）：这可能是瞬时断连，不该
    /// 当证书问题判死；重试仍失败时文案提示该端口可能不是 HTTPS 服务。
    #[test]
    fn tls_against_plain_http_server_fails_fast() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (sock, _) = listener.accept().unwrap();
            let _ = sock.shutdown(std::net::Shutdown::Both);
        });
        let base = parse_base_url(&format!("https://127.0.0.1:{port}")).unwrap();
        let started = Instant::now();
        let err = connect(
            &base,
            Duration::from_secs(5),
            None,
            Some(&trusting_config()),
        )
        .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::ConnectFailed, "{err}");
        assert!(err.is_retryable());
        assert!(err.to_string().contains("不是 HTTPS"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(5), "应快速失败");
    }

    /// 对端建连后握手半途停发（连接 ESTABLISHED 却再无字节；真机 sess_60980069
    /// 就这样卡了 11 分钟+）→ 必须在握手预算内报「TLS 握手超时」归「连不上」。
    /// 此前握手期没设读超时，read 永久阻塞，预算与取消旗都到不了。
    #[test]
    fn tls_handshake_stall_times_out_within_budget() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        // 黑洞服务端：收下连接后一个字节都不回，也不关
        std::thread::spawn(move || {
            let (sock, _) = listener.accept().unwrap();
            std::thread::sleep(Duration::from_secs(60));
            drop(sock);
        });
        let base = parse_base_url(&format!("https://127.0.0.1:{port}")).unwrap();
        let started = Instant::now();
        let err = connect(
            &base,
            Duration::from_secs(2),
            None,
            Some(&trusting_config()),
        )
        .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::ConnectFailed, "{err}");
        assert!(err.is_retryable());
        assert!(err.to_string().contains("TLS 握手超时"), "{err}");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "应在预算附近失败：{:?}",
            started.elapsed()
        );
    }
}
