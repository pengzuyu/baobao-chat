//! AI 网关客户端（D11 §2.7 client.rs：POST /v1/chat/completions + SSE → stream.delta）。
//!
//! 请求：`POST {base}/v1/chat/completions`，头 `Authorization: Bearer <token>` /
//! `Content-Type: application/json` / `Accept: text/event-stream`，body 为 ChatRequest
//! JSON（wire 层注入 `stream:true`，docs/19 §6.2）。
//!
//! 两个入口（2026-12-02 回合韧性修订）：
//! - [`AigwClient::chat`]——辅助调用入口（压缩/蒸馏/看图等一次性请求）。单次尝试
//!   失败且调用方尚未拿到流时按 [`RetryPolicy`] 自动重试：连接失败 / 非 2xx 的
//!   429、5xx；指数退避+抖动+时间预算（见 retry.rs）。重试耗尽后：连接失败 →
//!   [`AigwError::Unavailable`]，等响应头超时 → [`AigwError::HeadTimeout`]，
//!   其余 → [`AigwError::HttpStatus`]。
//! - [`ChatClient::chat_once`]——会话主循环入口：只做一次尝试，重试策略归会话层
//!   （可见、可被用户中断、计数准确；流已出字后的断流也只有会话层能重发并替换界面
//!   上的半截内容）。
//! - 鉴权被拒（HTTP 401 / 网关 1003、1004）：两个入口都先触发一次续签再重试一次
//!   （`with_renew_hook` 注入；每次调用至多一次，不占重试预算）——票据被服务端提前
//!   吊销/换钥时不必等用户重新登录才发现。
//! - 已拿到流之后的断流（[`AigwError::StreamInterrupted`]）与流中错误帧本 crate 一律
//!   不重放（docs/19 §4.5：生成式无续传），由调用方按 [`AigwError::is_transient`]
//!   决定是否重发。
//!
//! 传输：std::net::TcpStream 手写 HTTP/1.1（v0.1 仅 http://，HTTPS 为已登记开放问题）。
//! 超时分三段（http.rs）：连接 15s / 等响应头 330s / 流体空闲 60s。

use std::io::{self, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::error::{parse_gateway_error_body, AigwError, GatewayError, StreamBreak};
use crate::http::{
    build_request_bytes, parse_base_url, read_response_head, BodyReader, CONNECT_TIMEOUT,
    HEAD_TIMEOUT, IO_TIMEOUT,
};
use crate::retry::RetryPolicy;
use crate::sse::SseEventIterator;
use crate::types::{wire_body, ChatRequest, StreamEvent};

/// 流迭代器类型（chat/chat_once 的 Ok 值）。
pub type Stream = Box<dyn Iterator<Item = Result<StreamEvent, AigwError>> + Send>;

/// chat 客户端抽象（session/bin 依赖此 trait 解耦传输实现）。
pub trait ChatClient: Send + Sync {
    /// 发起一轮流式对话（辅助调用入口：连接失败/429/5xx 内部重试，见 client.rs）。
    fn chat(&self, req: &ChatRequest) -> Result<Stream, AigwError>;

    /// 单次尝试（不重试）——会话主循环用它自管重试策略。缺省= [`Self::chat`]
    /// （测试假件零改动：假件的 chat 本就不重试）。
    fn chat_once(&self, req: &ChatRequest) -> Result<Stream, AigwError> {
        self.chat(req)
    }
}

/// AI 网关客户端（默认指向本机网关/本地代理，如 `http://127.0.0.1:8080`）。
pub struct AigwClient {
    base: String,
    /// OBO token 提供者：每次请求（含重试）现取，token 过期由 hostapi 侧续签后自然生效。
    token: Arc<dyn Fn() -> String + Send + Sync>,
    retry: RetryPolicy,
    /// 鉴权被拒时的续签钩子（None=无）：宿主注入——向宿主发 obo.renew，宿主回
    /// obo.token 更新缓存后 token 闭包取到新值。
    renew: Option<Arc<dyn Fn() + Send + Sync>>,
    /// 等响应头上限（缺省 HEAD_TIMEOUT；测试可缩短）
    head_timeout: Duration,
    /// 流体空闲超时（缺省 IO_TIMEOUT；测试可缩短）
    io_timeout: Duration,
}

/// 续签后等新票落地的时间上限（token 闭包取到不同值即提前结束轮询）：宿主续签=
/// 一次服务端换票调用，内网通常亚秒级。超时=宿主无法续签（未登录/服务端拒绝），
/// 不按旧票重试（必再 401），直接如实报鉴权失败；等太久只会把 401 卡片推迟
const RENEW_WAIT: Duration = Duration::from_secs(2);
/// 续签轮询间隔
const RENEW_POLL: Duration = Duration::from_millis(250);

/// 带 TCP 握手超时的连接（std 的 `TcpStream::connect` 不接受超时且逐地址回退——
/// 这里同口径：解析出的地址逐个尝试，全部失败报最后一个错误）。
fn connect_with_timeout(host: &str, port: u16) -> io::Result<TcpStream> {
    let mut last = io::Error::new(io::ErrorKind::AddrNotAvailable, "无可用地址");
    for addr in (host, port).to_socket_addrs()? {
        let attempt = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT);
        match attempt {
            Ok(stream) => return Ok(stream),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// 连接失败的具体原因（进 Unavailable 文案）。
fn connect_reason(e: &io::Error) -> &'static str {
    match e.kind() {
        io::ErrorKind::ConnectionRefused => "连接被拒绝",
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => "连接超时",
        _ => "网络不可达",
    }
}

impl AigwClient {
    /// `token_provider` 每次请求时被调用，返回当前有效的 Bearer token。
    pub fn new(
        base_url: &str,
        token_provider: impl Fn() -> String + Send + Sync + 'static,
    ) -> Self {
        Self {
            base: base_url.to_string(),
            token: Arc::new(token_provider),
            retry: RetryPolicy::default(),
            renew: None,
            head_timeout: HEAD_TIMEOUT,
            io_timeout: IO_TIMEOUT,
        }
    }

    /// 切换网关地址（如宿主注入新的本地代理地址）。
    pub fn set_base_url(&mut self, base: &str) {
        self.base = base.to_string();
    }

    /// 注入退避基数（默认 1s；测试用 1ms 加速重试用例）。
    pub fn with_backoff_base(mut self, base: Duration) -> Self {
        self.retry = self.retry.with_backoff_base(base);
        self
    }

    /// 注入鉴权被拒时的续签钩子（宿主装配：向宿主发 obo.renew）。
    pub fn with_renew_hook(mut self, renew: impl Fn() + Send + Sync + 'static) -> Self {
        self.renew = Some(Arc::new(renew));
        self
    }

    /// 注入等响应头上限（测试缩短，避免真等 330s）。
    pub fn with_head_timeout(mut self, d: Duration) -> Self {
        self.head_timeout = d;
        self
    }

    /// 注入流体空闲超时（测试缩短）。
    pub fn with_io_timeout(mut self, d: Duration) -> Self {
        self.io_timeout = d;
        self
    }

    /// 单次尝试：连接 → 写请求 → 读响应头 → 2xx 交给 SSE 迭代器 / 非 2xx 读错误体。
    fn attempt(&self, body: &str) -> Result<SseEventIterator<TcpStream>, AttemptFailure> {
        let base = parse_base_url(&self.base).map_err(AttemptFailure::Fatal)?;
        let mut stream = connect_with_timeout(&base.host, base.port)
            .map_err(|e| AttemptFailure::Fatal(AigwError::Unavailable(connect_reason(&e))))?;
        let _ = stream.set_write_timeout(Some(self.io_timeout));
        // 等响应头阶段：长超时（HEAD_TIMEOUT 注释——旧值 60s 把「上游首字慢」误判成
        // 「网关不可达」）
        let _ = stream.set_read_timeout(Some(self.head_timeout));
        let token = (self.token)();
        let request = build_request_bytes(&base, &token, body);
        stream
            .write_all(&request)
            .map_err(|_| AttemptFailure::Fatal(AigwError::Unavailable("请求写入失败")))?;
        let mut reader = BodyReader::new(stream);
        let head = read_response_head(&mut reader).map_err(|e| {
            AttemptFailure::Fatal(match e {
                // 空闲超时=网关在等上游首字（或候选逐个拖死）→ 等响应头超时
                AigwError::StreamInterrupted(StreamBreak::IdleTimeout) => AigwError::HeadTimeout {
                    waited_secs: self.head_timeout.as_secs(),
                },
                // 其余响应头阶段断连：归并「网关不可达」
                AigwError::StreamInterrupted(StreamBreak::ClosedEarly) => {
                    AigwError::Unavailable("响应头到达前网关关闭了连接")
                }
                other => match other {
                    AigwError::StreamInterrupted(_) => AigwError::Unavailable("响应头阶段连接中断"),
                    o => o,
                },
            })
        })?;
        reader.set_mode(head.body_mode());
        // 响应头已到：之后是流体——空闲超时回落（服务端心跳保活下的存活检测）
        reader.set_read_timeout(self.io_timeout);
        if (200..=299).contains(&head.status) {
            // 2xx 一律按 SSE 消费（v0.1 强制流式请求；不校验 Content-Type，宽容网关缺头）
            return Ok(SseEventIterator::new(reader));
        }
        // 非 2xx：尽力读错误体并解析 code/message（docs/19 §6.2/§6.6）
        let bytes = reader.read_body_bytes();
        let gw = parse_gateway_error_body(&String::from_utf8_lossy(&bytes));
        Err(AttemptFailure::Status {
            http: head.status,
            gw,
        })
    }

    /// 失败 → 对外错误。
    fn failure_error(failure: AttemptFailure) -> AigwError {
        match failure {
            AttemptFailure::Fatal(e) => e,
            AttemptFailure::Status { http, gw } => AigwError::HttpStatus {
                // 网关错误体 code（8xxx）优先，否则 HTTP 状态码；原文随 detail
                // 透传到 8011 文案（用户卡片可见上游原话，如智谱「无效的令牌」）
                code: gw.as_ref().map(|g| g.code).unwrap_or(http),
                detail: gw
                    .map(|g| {
                        if g.message.is_empty() {
                            String::new()
                        } else {
                            format!("（{}）", g.message)
                        }
                    })
                    .unwrap_or_default(),
                http: Some(http),
            },
        }
    }

    /// 鉴权被拒时续签一次并等新票落地；返回是否已触发（未注入钩子/票据未变=false）。
    fn try_renew(&self) -> bool {
        let Some(renew) = self.renew.as_ref() else {
            return false;
        };
        let stale = (self.token)();
        renew();
        let started = Instant::now();
        while started.elapsed() < RENEW_WAIT {
            if (self.token)() != stale {
                return true;
            }
            std::thread::sleep(RENEW_POLL);
        }
        false
    }

    /// 一次尝试 + 鉴权被拒时「续签一次再试一次」（两入口共用；`renewed` 跨调用记忆，
    /// 每次 chat/chat_once 至多续签一次）。
    fn attempt_with_renew(
        &self,
        body: &str,
        renewed: &mut bool,
    ) -> Result<SseEventIterator<TcpStream>, AttemptFailure> {
        let failure = match self.attempt(body) {
            Ok(iter) => return Ok(iter),
            Err(f) => f,
        };
        if !*renewed && is_auth_failure(&failure) {
            *renewed = true;
            if self.try_renew() {
                return self.attempt(body);
            }
        }
        Err(failure)
    }

    /// 失败是否值得立即重发：瞬时且不是「等响应头超时」（后者单次等待已耗尽预算，
    /// 立即重发只会让用户再干等一轮）。
    fn worth_retrying(err: &AigwError) -> bool {
        err.is_transient() && !matches!(err, AigwError::HeadTimeout { .. })
    }
}

impl ChatClient for AigwClient {
    fn chat(&self, req: &ChatRequest) -> Result<Stream, AigwError> {
        let body = wire_body(req);
        let mut retries_used: u32 = 0;
        let mut renewed = false;
        let started = Instant::now();
        loop {
            match self.attempt_with_renew(&body, &mut renewed) {
                Ok(iter) => return Ok(Box::new(iter)),
                Err(failure) => {
                    let err = Self::failure_error(failure);
                    if let Some(delay) = self.retry.next_delay(started, retries_used) {
                        if Self::worth_retrying(&err) {
                            retries_used += 1;
                            std::thread::sleep(delay);
                            continue;
                        }
                    }
                    return Err(err);
                }
            }
        }
    }

    fn chat_once(&self, req: &ChatRequest) -> Result<Stream, AigwError> {
        let mut renewed = false;
        self.attempt_with_renew(&wire_body(req), &mut renewed)
            .map(|iter| Box::new(iter) as Stream)
            .map_err(Self::failure_error)
    }
}

/// 非重试性判定：鉴权被拒——HTTP 401，或网关错误体 1003 过期/1004 无效（与
/// [`AigwError::is_auth_rejected`] 同口径；旧版服务端验票失败回 401+兜底码 9004，
/// 故 401 单独成立）。
fn is_auth_failure(failure: &AttemptFailure) -> bool {
    match failure {
        AttemptFailure::Status { http, gw } => {
            *http == 401 || gw.as_ref().is_some_and(|g| matches!(g.code, 1003 | 1004))
        }
        AttemptFailure::Fatal(_) => false,
    }
}

/// 单次尝试的失败分类。
enum AttemptFailure {
    /// 非 2xx 响应（429/5xx 可重试）。
    Status { http: u16, gw: Option<GatewayError> },
    /// 其余失败（base_url 非法 / 协议违规 / 连接与响应头阶段 IO 失败 / 等响应头超时）。
    /// 是否重试由对应 [`AigwError`] 的 [`AigwError::is_transient`] 决定。
    Fatal(AigwError),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ChatMessage;

    fn sample_req() -> ChatRequest {
        ChatRequest {
            model: "bbc-default".to_string(),
            messages: vec![ChatMessage {
                role: "user".to_string(),
                content: "hi".into(),
                tool_calls: vec![],
                tool_call_id: None,
                reasoning_content: None,
            }],
            tools: vec![],
            thinking: None,
        }
    }

    /// https:// base_url：立即报 Protocol（开放问题：待网关上 TLS），不发起网络请求。
    #[test]
    fn https_base_url_rejected_immediately() {
        let client = AigwClient::new("https://gw.example.com", || "t".to_string())
            .with_backoff_base(Duration::from_millis(1));
        let err = match ChatClient::chat(&client, &sample_req()) {
            Err(e) => e,
            Ok(_) => panic!("https base_url 应被拒绝"),
        };
        assert!(matches!(err, AigwError::Protocol(_)));
    }

    /// set_base_url 生效：非法 scheme 切换后立即 Protocol。
    #[test]
    fn set_base_url_takes_effect() {
        let mut client = AigwClient::new("http://127.0.0.1:1", || "t".to_string());
        client.set_base_url("ftp://bad");
        let err = match ChatClient::chat(&client, &sample_req()) {
            Err(e) => e,
            Ok(_) => panic!("非法 scheme 应被拒绝"),
        };
        assert!(matches!(err, AigwError::Protocol(_)));
    }

    /// 等响应头超时不立即重发：worth_retrying 对 HeadTimeout 恒 false（瞬时但预算已耗尽）
    #[test]
    fn head_timeout_is_transient_but_not_worth_retrying() {
        let e = AigwError::HeadTimeout { waited_secs: 330 };
        assert!(e.is_transient());
        assert!(!AigwClient::worth_retrying(&e));
        // 其余瞬时失败照常可重试
        assert!(AigwClient::worth_retrying(&AigwError::Unavailable(
            "连接被拒绝"
        )));
        assert!(AigwClient::worth_retrying(&AigwError::StreamInterrupted(
            StreamBreak::ConnectionReset
        )));
        // 非瞬时：鉴权/参数/协议
        assert!(!AigwClient::worth_retrying(&AigwError::HttpStatus {
            code: 401,
            detail: String::new(),
            http: Some(401),
        }));
        assert!(!AigwClient::worth_retrying(&AigwError::HttpStatus {
            code: 8052,
            detail: String::new(),
            http: Some(400),
        }));
    }

    /// 鉴权被拒判定：HTTP 401（即使网关错误体落兜底码 9004）、1003/1004
    #[test]
    fn auth_rejected_detection() {
        let mk = |code: u16, http: Option<u16>| AigwError::HttpStatus {
            code,
            detail: String::new(),
            http,
        };
        assert!(mk(9004, Some(401)).is_auth_rejected());
        assert!(mk(1003, Some(401)).is_auth_rejected());
        assert!(mk(1004, None).is_auth_rejected());
        assert!(!mk(8051, Some(503)).is_auth_rejected());
        assert!(!mk(9004, Some(500)).is_auth_rejected());
    }
}
