//! mock 上游集成测试：std::net::TcpListener + 每连接一线程 accept，手写 HTTP 响应
//! （SSE 流 / 错误 JSON / 网页 / chunked 编码），走真实 TcpStream 全链路。
//!
//! 2026-12-06 模型直连重写：此前这里 mock 的是公司网关（固定 `/v1/chat/completions`
//! + 网关错误码），现在 mock 用户自配的 OpenAI 兼容供应商。
//!
//! 覆盖场景：
//! 1.  happy path：请求断言（路径/Bearer/OpenAI 形态 body）+ SSE 文本流；
//! 2.  chunked 传输的双工具调用流 + merge_stream_events 收尾；
//! 3.  重试：429 退避重试成功、`Retry-After` 优先采用、5xx 重试耗尽、确定性错误
//!     0 次重试（400 / 401 / 内容安全）、chat_once 单次尝试、响应头前断连可重试；
//! 4.  请求体自适应：上游 400 点名 `thinking` / `reasoning_content` 时换形态重发，
//!     并按（供应商, 模型）记住；关档强度值被拒（模型关不掉思考）只记关 / 低不发强度；
//! 5.  流：中途断连、流中错误帧、内容过滤 finish_reason、等响应头超时、流空闲超时；
//! 6.  取消：等响应头期间、流中途，取消旗置位即断开；
//! 7.  注册表：多供应商按引用路由（密钥与地址绑定）、整代替换、默认模型、
//!     未配置/失效引用/非法地址不联网；
//! 8.  响应形态：200 但非事件流（网页 / 完整回复对象 / 包着 error）、413、请求写入失败；
//! 9.  密钥回显被掩码；
//! 10. 测试连接四态（有效 / 被拒 / 无法验证 / 地址不对 + `/v1` 候选建议）。
//! 11. stream_options：默认带 `include_usage`、上游不认时去掉并记住、只带用量的收尾帧。
//!
//! TLS 握手本身在 `http.rs` 的单元测试里（需要注入信任根，属 crate 私有接口）。

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use bbrt_aigw::{
    merge_stream_events, new_registry, replace_registry, AigwClient, AigwError, ChatClient,
    ChatMessage, ChatRequest, ClassifiedError, ErrorKind, FinishReason, MergedTurn, ModelRegistry,
    ModelRegistryHandle, ProbeStatus, ProviderEntry, ProviderModel, StreamBreak, StreamEvent,
    ToolCallMsg, ToolSpec, Usage,
};

/// 每条连接的处理函数：`idx` 从 0 起（重试会产生新连接），`request` 是刚读到的
/// 完整请求文本（`start_raw` 模式下为空串）。
type ConnHandler = Arc<dyn Fn(usize, &str, TcpStream) + Send + Sync>;

/// mock 上游：accept 线程逐连接读完整请求 → 记录 → 交给 handler 回写。
struct MockGateway {
    base_url: String,
    port: u16,
    connections: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<String>>>,
}

impl MockGateway {
    fn start(handler: ConnHandler) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("绑定本地端口");
        let addr = listener.local_addr().expect("本地地址");
        let connections = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let conn_counter = Arc::clone(&connections);
        let req_log = Arc::clone(&requests);
        thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(mut stream) = conn else { break };
                let idx = conn_counter.fetch_add(1, Ordering::SeqCst);
                let request = read_request(&mut stream);
                req_log.lock().unwrap().push(request.clone());
                handler(idx, &request, stream);
            }
        });
        Self {
            base_url: format!("http://127.0.0.1:{}", addr.port()),
            port: addr.port(),
            connections,
            requests,
        }
    }

    /// 不预读请求的变体：handler 自己决定读到哪、何时回、何时断（制造「请求体没
    /// 读完就被拒」这类场景）。
    fn start_raw(handler: ConnHandler) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("绑定本地端口");
        let addr = listener.local_addr().expect("本地地址");
        let connections = Arc::new(AtomicUsize::new(0));
        let conn_counter = Arc::clone(&connections);
        let requests = Arc::new(Mutex::new(Vec::new()));
        let req_log = Arc::clone(&requests);
        thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(stream) = conn else { break };
                let idx = conn_counter.fetch_add(1, Ordering::SeqCst);
                req_log.lock().unwrap().push(String::new());
                handler(idx, "", stream);
            }
        });
        Self {
            base_url: format!("http://127.0.0.1:{}", addr.port()),
            port: addr.port(),
            connections,
            requests,
        }
    }

    fn connection_count(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    fn request(&self, idx: usize) -> String {
        self.requests.lock().unwrap()[idx].clone()
    }

    /// 第 idx 条请求的 body（头部之后）
    fn body(&self, idx: usize) -> String {
        let request = self.request(idx);
        let at = request.find("\r\n\r\n").expect("应有头部终止行") + 4;
        request[at..].to_string()
    }
}

/// 读取一条完整 HTTP 请求（头部 + Content-Length 定长的 body）。
fn read_request(stream: &mut TcpStream) -> String {
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("设置 mock 读超时");
    let mut buf: Vec<u8> = Vec::new();
    let head_end = loop {
        if let Some(pos) = find_subsequence(&buf, b"\r\n\r\n") {
            break pos;
        }
        let mut chunk = [0u8; 1024];
        let n = stream.read(&mut chunk).expect("读取客户端请求");
        assert!(n > 0, "客户端连接后未发送请求即关闭");
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let content_length = head
        .lines()
        .find(|l| l.to_ascii_lowercase().starts_with("content-length:"))
        .and_then(|l| l.rsplit(':').next())
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(0);
    while buf.len() < head_end + 4 + content_length {
        let mut chunk = [0u8; 64 * 1024];
        let n = stream.read(&mut chunk).expect("读取请求体");
        assert!(n > 0, "请求体不完整");
        buf.extend_from_slice(&chunk[..n]);
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// 手写响应（Content-Length 定长 body）。
fn response_with(status: u16, reason: &str, headers: &[(&str, &str)], body: &str) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 {status} {reason}\r\n");
    for (name, value) in headers {
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    out.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    ));
    out.push_str(body);
    out.into_bytes()
}

/// 200 + SSE 响应（Content-Length 定长 body）。
fn sse_response(events: &str) -> Vec<u8> {
    response_with(200, "OK", &[("Content-Type", "text/event-stream")], events)
}

/// 200 + chunked SSE 响应：每个 frame 一个 chunk，最后 0 长度块收尾。
fn chunked_sse_response(frames: &[&str]) -> Vec<u8> {
    let mut out = String::from(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
    );
    for frame in frames {
        out.push_str(&format!("{:x}\r\n{}\r\n", frame.len(), frame));
    }
    out.push_str("0\r\n\r\n");
    out.into_bytes()
}

/// 非 2xx 错误 JSON 响应（OpenAI 风格嵌套错误体）。
fn error_response(status: u16, reason: &str, body: &str) -> Vec<u8> {
    response_with(
        status,
        reason,
        &[("Content-Type", "application/json")],
        body,
    )
}

/// 400 + OpenAI 风格错误体
fn bad_request(message: &str) -> Vec<u8> {
    error_response(
        400,
        "Bad Request",
        &format!(r#"{{"error":{{"message":"{message}","type":"invalid_request_error"}}}}"#),
    )
}

fn write_all(stream: &mut TcpStream, bytes: &[u8]) {
    let _ = stream.write_all(bytes);
    let _ = stream.flush();
}

/// 一段文本帧 + `[DONE]` 的定长 SSE 响应
fn done_sse(text: &str) -> Vec<u8> {
    sse_response(&format!(
        "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"{text}\"}},\"finish_reason\":\"stop\"}}]}}\n\ndata: [DONE]\n\n"
    ))
}

/// 一个只含文本增量的 SSE 帧（不收尾，供挂住的流用）
const PARTIAL_FRAME: &str =
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"先到\"},\"finish_reason\":null}]}\n\n";

/// chunked 响应头（事件流）
const CHUNKED_SSE_HEAD: &str =
    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";

/// 测试用密钥（够长，掩码后保留首尾各 4 位）
const KEY: &str = "test-key-abcdef123456";

/// 单供应商注册表：id `p1`，默认模型 `p1:test-model`
fn one_provider(base_url: &str) -> ModelRegistryHandle {
    providers(
        &[("p1", "测试供应商", base_url, KEY)],
        Some("p1:test-model"),
    )
}

/// 多供应商注册表：(id, 名称, 地址, 密钥)
fn providers(list: &[(&str, &str, &str, &str)], default: Option<&str>) -> ModelRegistryHandle {
    let registry = new_registry();
    replace_registry(
        &registry,
        ModelRegistry {
            providers: list
                .iter()
                .map(|(id, name, base_url, api_key)| ProviderEntry {
                    id: (*id).to_string(),
                    name: (*name).to_string(),
                    base_url: (*base_url).to_string(),
                    api_key: (*api_key).to_string(),
                    models: vec![ProviderModel {
                        id: "test-model".to_string(),
                        label: None,
                    }],
                    profile: String::new(),
                })
                .collect(),
            default_model: default.map(str::to_string),
        },
    );
    registry
}

fn user_message(content: &str) -> ChatMessage {
    ChatMessage {
        role: "user".to_string(),
        content: content.into(),
        tool_calls: vec![],
        tool_call_id: None,
        reasoning_content: None,
    }
}

fn assistant_message(content: &str, reasoning: Option<&str>) -> ChatMessage {
    ChatMessage {
        role: "assistant".to_string(),
        content: content.into(),
        tool_calls: vec![],
        tool_call_id: None,
        reasoning_content: reasoning.map(str::to_string),
    }
}

fn sample_request() -> ChatRequest {
    ChatRequest {
        thinking: bbrt_aigw::ThinkingIntent::Off,
        model: "p:p1:test-model".to_string(),
        messages: vec![user_message("读取 a.rs")],
        tools: vec![ToolSpec {
            name: "read_file".to_string(),
            description: "读取工作区文件".to_string(),
            input_schema: serde_json::json!({"type":"object"}),
        }],
    }
}

/// 测试客户端：1ms 退避（加速重试用例）。
fn fast_client(registry: &ModelRegistryHandle) -> AigwClient {
    AigwClient::new(Arc::clone(registry)).with_backoff_base(Duration::from_millis(1))
}

/// 消费迭代器：Ok 事件收集，首个 Err 后停止。
fn collect_events(
    iter: Box<dyn Iterator<Item = Result<StreamEvent, AigwError>> + Send>,
) -> (Vec<StreamEvent>, Option<AigwError>) {
    let mut events = Vec::new();
    let mut error = None;
    for item in iter {
        match item {
            Ok(ev) => events.push(ev),
            Err(e) => {
                error = Some(e);
                break;
            }
        }
    }
    (events, error)
}

/// chat() 的 Ok 值是 dyn Iterator（无 Debug），用本 helper 替代 expect()。
fn expect_stream(
    result: Result<Box<dyn Iterator<Item = Result<StreamEvent, AigwError>> + Send>, AigwError>,
    ctx: &str,
) -> Box<dyn Iterator<Item = Result<StreamEvent, AigwError>> + Send> {
    match result {
        Ok(it) => it,
        Err(e) => panic!("{ctx}：应成功建立流，得到 {e:?}"),
    }
}

/// chat() 应失败：替代 unwrap_err()（Ok 值无 Debug）。
fn expect_chat_err(
    result: Result<Box<dyn Iterator<Item = Result<StreamEvent, AigwError>> + Send>, AigwError>,
    ctx: &str,
) -> AigwError {
    match result {
        Err(e) => e,
        Ok(_) => panic!("{ctx}：应失败却成功建立流"),
    }
}

/// 断言错误出自指定类别的确定性错误（不可重试），返回结构化错误供进一步断言
fn expect_rejected(err: &AigwError, kind: ErrorKind) -> ClassifiedError {
    let c = err.classify();
    assert_eq!(c.kind, kind, "类别不符：{err:?}");
    assert!(!err.is_retryable(), "{kind:?} 不应可重试：{err:?}");
    c
}

// ── 1. happy path ───────────────────────────────────────────────────────────

/// 请求形态：`POST {base}/chat/completions`（base 自带 `/v1`）、Bearer 取供应商密钥、
/// body 是 OpenAI 官方形态（模型名=引用第三段、`stream:true`、工具包 function 壳）；
/// SSE 事件：注释行产出 KeepAlive、usage 汇总进 Done。
#[test]
fn happy_path_sse_with_request_assertions() {
    let sse = concat!(
        ": stream open\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\"},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"开始\"},\"finish_reason\":null}]}\n\n",
        "data: {\"model\":\"test-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"分析\"},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":21,\"completion_tokens\":5}}\n\n",
        "data: [DONE]\n\n",
    );
    let gw = MockGateway::start(Arc::new(|_idx, _req, mut stream| {
        write_all(&mut stream, &sse_response(sse));
    }));

    // 经 trait 对象调用（session 实际用法），证明对象安全
    let client: Arc<dyn ChatClient> =
        Arc::new(fast_client(&one_provider(&format!("{}/v1", gw.base_url))));
    let (events, error) = collect_events(expect_stream(client.chat(&sample_request()), "happy"));
    assert!(error.is_none(), "unexpected error: {error:?}");
    assert_eq!(
        events,
        vec![
            StreamEvent::KeepAlive,
            StreamEvent::TextDelta {
                text: "开始".to_string()
            },
            StreamEvent::TextDelta {
                text: "分析".to_string()
            },
            StreamEvent::Done {
                finish: FinishReason::Stop,
                usage: Usage {
                    prompt_tokens: 21,
                    completion_tokens: 5,
                    cached_tokens: None,
                },
                model: Some("test-model".to_string()),
            },
        ]
    );

    // 请求断言
    assert_eq!(gw.connection_count(), 1);
    let request = gw.request(0);
    assert!(
        request.starts_with("POST /v1/chat/completions HTTP/1.1\r\n"),
        "请求行不符：{}",
        &request[..request.len().min(60)]
    );
    assert!(
        request.contains(&format!("Host: 127.0.0.1:{}\r\n", gw.port)),
        "非默认端口应带端口：{request}"
    );
    assert!(
        request.contains(&format!("Authorization: Bearer {KEY}\r\n")),
        "{request}"
    );
    assert!(request.contains("Content-Type: application/json\r\n"));
    assert!(request.contains("Accept: text/event-stream\r\n"));
    let body = gw.body(0);
    assert!(
        body.starts_with(r#"{"model":"test-model","stream":true,"messages":["#),
        "body={body}"
    );
    assert!(
        body.contains(r#""tools":[{"type":"function","function":{"name":"read_file""#),
        "body={body}"
    );
    assert!(!body.contains("p:p1"), "模型引用不得原样发给上游：{body}");
    assert!(
        !body.contains("inputSchema"),
        "内部形态的键名不得上线：{body}"
    );
    // 流式用量帧开关（2026-12-06）：不带它 OpenAI 本家不在流里回用量
    assert!(
        body.contains(r#""stream_options":{"include_usage":true}"#),
        "body={body}"
    );
}

/// 带版本前缀的地址（智谱 `/api/paas/v4` 形态）：路径前缀进请求行。
#[test]
fn base_url_with_path_prefix() {
    let gw = MockGateway::start(Arc::new(|_idx, _req, mut stream| {
        write_all(&mut stream, &done_sse("好"));
    }));
    let client = fast_client(&one_provider(&format!("{}/api/paas/v4", gw.base_url)));
    let (_events, error) = collect_events(expect_stream(client.chat(&sample_request()), "带前缀"));
    assert!(error.is_none(), "{error:?}");
    let request = gw.request(0);
    assert!(
        request.starts_with("POST /api/paas/v4/chat/completions HTTP/1.1\r\n"),
        "{}",
        &request[..60.min(request.len())]
    );
}

// ── 2. chunked + 工具调用 ───────────────────────────────────────────────────

/// chunked 传输 + 双工具调用流 + merge_stream_events 收尾。
#[test]
fn chunked_tool_call_stream_and_merge() {
    let frames = [
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"type\":\"function\",\"function\":{\"name\":\"read_file\",\"arguments\":\"\"}}]},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":1,\"id\":\"c2\",\"type\":\"function\",\"function\":{\"name\":\"read_file\",\"arguments\":\"\"}}]},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"{\\\"path\\\":\"}}]},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":1,\"function\":{\"arguments\":\"{\\\"path\\\":\"}}]},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"a.rs\\\"}\"}}]},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":1,\"function\":{\"arguments\":\"\\\"b.rs\\\"}\"}}]},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: {\"usage\":{\"prompt_tokens\":77,\"completion_tokens\":12}}\n\n",
        "data: [DONE]\n\n",
    ];
    let response = chunked_sse_response(&frames);
    let gw = MockGateway::start(Arc::new(move |_idx, _req, mut stream| {
        write_all(&mut stream, &response);
    }));

    let client = fast_client(&one_provider(&gw.base_url));
    let (events, error) =
        collect_events(expect_stream(client.chat(&sample_request()), "chunked 流"));
    assert!(error.is_none(), "unexpected error: {error:?}");

    let merged: MergedTurn = merge_stream_events(events);
    assert_eq!(merged.text, "");
    assert_eq!(
        merged.tool_calls,
        vec![
            ToolCallMsg {
                id: "c1".to_string(),
                name: "read_file".to_string(),
                arguments: "{\"path\":\"a.rs\"}".to_string(),
            },
            ToolCallMsg {
                id: "c2".to_string(),
                name: "read_file".to_string(),
                arguments: "{\"path\":\"b.rs\"}".to_string(),
            },
        ]
    );
    assert_eq!(merged.finish, FinishReason::ToolCalls);
    assert_eq!(merged.usage.prompt_tokens, 77);
    assert_eq!(merged.usage.completion_tokens, 12);
    assert_eq!(gw.connection_count(), 1);
}

/// 工具名线上化（2026-12-16「k3.1-pro 报 function name is invalid」修复，端到端）：
/// 带点的 MCP 工具名出站换成 `mcp__server__tool`；上游回吐的出站名再还原成内部名——
/// 模型只认工具面里的名字，下游（注册表/门控/UI/WAL）只认内部名，两边都不能错
#[test]
fn dotted_mcp_tool_names_are_mapped_on_the_wire() {
    let frames = [
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"type\":\"function\",\"function\":{\"name\":\"mcp__corp__im_send\",\"arguments\":\"\"}}]},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"{\\\"text\\\":\\\"hi\\\"}\"}}]},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n",
    ];
    let response = chunked_sse_response(&frames);
    let gw = MockGateway::start(Arc::new(move |_idx, _req, mut stream| {
        write_all(&mut stream, &response);
    }));

    let mut req = sample_request();
    req.tools = vec![ToolSpec {
        name: "mcp.corp.im_send".to_string(),
        description: "发消息".to_string(),
        input_schema: serde_json::json!({"type":"object"}),
    }];
    let client = fast_client(&one_provider(&gw.base_url));
    let (events, error) = collect_events(expect_stream(client.chat(&req), "工具名映射"));
    assert!(error.is_none(), "unexpected error: {error:?}");

    let body = gw.body(0);
    assert!(
        body.contains(r#"{"type":"function","function":{"name":"mcp__corp__im_send""#),
        "出站名必须是合法函数名：{body}"
    );
    assert!(!body.contains("mcp.corp.im_send"), "点号名不得出站：{body}");

    let merged: MergedTurn = merge_stream_events(events);
    assert_eq!(
        merged.tool_calls,
        vec![ToolCallMsg {
            id: "c1".to_string(),
            name: "mcp.corp.im_send".to_string(),
            arguments: "{\"text\":\"hi\"}".to_string(),
        }],
        "回吐的出站名应还原成内部名"
    );
}

// ── 3. 重试 ─────────────────────────────────────────────────────────────────

/// 429 → 退避重试成功（第 2 条连接 200），重发请求体一致（幂等重发）。
#[test]
fn rate_limit_then_200_retries_with_backoff() {
    let gw = MockGateway::start(Arc::new(|idx, _req, mut stream| {
        if idx == 0 {
            write_all(
                &mut stream,
                &error_response(
                    429,
                    "Too Many Requests",
                    r#"{"error":{"message":"Rate limit reached","code":"1303"}}"#,
                ),
            );
        } else {
            write_all(&mut stream, &done_sse("好"));
        }
    }));
    let client = fast_client(&one_provider(&gw.base_url));
    let (_events, error) = collect_events(expect_stream(client.chat(&sample_request()), "重试后"));
    assert!(error.is_none(), "{error:?}");
    assert_eq!(gw.connection_count(), 2, "429 后应恰好重试 1 次");
    // 幂等重发：两次请求完全一致
    assert_eq!(gw.request(0), gw.request(1));
}

/// 上游带 `Retry-After` 时按它等待，而不是走指数退避（1ms 基数下原本几乎不等）。
#[test]
fn retry_after_is_honored() {
    let gw = MockGateway::start(Arc::new(|idx, _req, mut stream| {
        if idx == 0 {
            write_all(
                &mut stream,
                &response_with(
                    429,
                    "Too Many Requests",
                    &[("Content-Type", "application/json"), ("Retry-After", "1")],
                    r#"{"error":{"message":"slow down"}}"#,
                ),
            );
        } else {
            write_all(&mut stream, &done_sse("好"));
        }
    }));
    let client = fast_client(&one_provider(&gw.base_url));
    let started = Instant::now();
    let (_events, error) =
        collect_events(expect_stream(client.chat(&sample_request()), "Retry-After"));
    assert!(error.is_none(), "{error:?}");
    assert_eq!(gw.connection_count(), 2);
    assert!(
        started.elapsed() >= Duration::from_millis(1000),
        "应至少等满 Retry-After 指示的 1 秒，实际 {:?}",
        started.elapsed()
    );
}

/// 5xx 重试耗尽（1+5=6 条连接，次数硬上限）→ 归「过载」，保留真实状态码与上游原文。
#[test]
fn overloading_exhausts_retries() {
    let gw = MockGateway::start(Arc::new(|_idx, _req, mut stream| {
        write_all(
            &mut stream,
            &error_response(
                503,
                "Service Unavailable",
                r#"{"error":{"code":"overloaded","message":"上游繁忙"}}"#,
            ),
        );
    }));
    let client = fast_client(&one_provider(&gw.base_url));
    let err = expect_chat_err(client.chat(&sample_request()), "5xx 耗尽");
    assert_eq!(err.kind(), ErrorKind::Overloaded, "{err:?}");
    let c = err.classify();
    assert_eq!(c.http, Some(503));
    assert_eq!(c.upstream_code, "overloaded");
    assert_eq!(c.upstream_message, "上游繁忙");
    assert!(c.retryable, "过载本身是可重试类别（只是预算耗尽）");
    assert_eq!(
        gw.connection_count(),
        6,
        "首发 1 次 + 重试 5 次（次数硬上限）"
    );
}

/// 400 与请求体字段无关：不可重试、不自适应（单次连接），上游原文透传。
#[test]
fn unrelated_400_is_not_retried_nor_adapted() {
    let gw = MockGateway::start(Arc::new(|_idx, _req, mut stream| {
        write_all(
            &mut stream,
            &error_response(
                400,
                "Bad Request",
                r#"{"error":{"code":"1214","message":"参数非法：messages 不能为空"}}"#,
            ),
        );
    }));
    let client = fast_client(&one_provider(&gw.base_url));
    let err = expect_chat_err(client.chat(&sample_request()), "400 不可重试");
    let c = expect_rejected(&err, ErrorKind::BadRequest);
    assert!(c.upstream_message.contains("messages 不能为空"), "{c:?}");
    assert_eq!(gw.connection_count(), 1);
}

/// 连接不可达（绑定后立即释放的端口）→ 「连不上」；连接失败是可重试类别，内部
/// 重试到次数硬上限才放弃。
#[test]
fn connect_refused_is_connect_failed() {
    let probe = TcpListener::bind("127.0.0.1:0").expect("绑定探测端口");
    let port = probe.local_addr().unwrap().port();
    drop(probe);

    let client = fast_client(&one_provider(&format!("http://127.0.0.1:{port}/v1")));
    let err = expect_chat_err(client.chat(&sample_request()), "不可达");
    assert_eq!(err.kind(), ErrorKind::ConnectFailed, "得到 {err:?}");
    assert!(err.to_string().contains("连接被拒绝"), "{err}");
}

/// chat_once 单次尝试——5xx 也不在客户端层重试（重试策略归会话主循环）。
#[test]
fn chat_once_does_not_retry() {
    let gw = MockGateway::start(Arc::new(|_idx, _req, mut stream| {
        write_all(
            &mut stream,
            &error_response(
                503,
                "Service Unavailable",
                r#"{"error":{"message":"上游繁忙"}}"#,
            ),
        );
    }));
    let client = fast_client(&one_provider(&gw.base_url));
    let err = expect_chat_err(client.chat_once(&sample_request()), "单次尝试");
    assert_eq!(err.kind(), ErrorKind::Overloaded, "得到 {err:?}");
    assert!(err.is_retryable(), "会话层可据此决定重发");
    assert_eq!(gw.connection_count(), 1);
}

/// 响应头到达前上游断连（如滚动发布瞬间）→ 「连不上」，属可重试类别，辅助入口
/// 内部重试；第二次连接成功即恢复。
#[test]
fn head_phase_close_is_retried() {
    let gw = MockGateway::start(Arc::new(|idx, _req, mut stream| {
        if idx == 0 {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        } else {
            write_all(&mut stream, &done_sse("好"));
        }
    }));
    let client = fast_client(&one_provider(&gw.base_url));
    let (_events, error) =
        collect_events(expect_stream(client.chat(&sample_request()), "断连重试后"));
    assert!(error.is_none(), "{error:?}");
    assert_eq!(
        gw.connection_count(),
        2,
        "响应头前断连 1 次 + 重试成功 1 次"
    );
}
// ── 4. 请求体自适应 ─────────────────────────────────────────────────────────

/// 上游不认顶层 `thinking` 字段（OpenAI 官方系）：首次 400 → 去掉后重发成功；
/// 学到的形态按（供应商, 模型）记住——之后的请求直接不带，不再多一次被拒往返。
#[test]
fn drops_thinking_after_400_and_remembers() {
    let gw = MockGateway::start(Arc::new(|_idx, req, mut stream| {
        if req.contains(r#""thinking""#) {
            write_all(
                &mut stream,
                &bad_request("Unrecognized request argument supplied: thinking"),
            );
        } else {
            write_all(&mut stream, &done_sse("好"));
        }
    }));
    let client = fast_client(&one_provider(&gw.base_url));
    let mut req = sample_request();
    req.thinking = bbrt_aigw::ThinkingIntent::Off;

    let (_e, err) = collect_events(expect_stream(client.chat(&req), "首次"));
    assert!(err.is_none(), "{err:?}");
    assert_eq!(gw.connection_count(), 2, "被拒 1 次 + 换形态重发 1 次");
    assert!(
        gw.body(0).contains(r#""thinking":{"type":"disabled"}"#),
        "{}",
        gw.body(0)
    );
    assert!(!gw.body(1).contains("\"thinking\""), "{}", gw.body(1));

    // 记住：之后的请求只发一次，且不带 thinking
    let (_e, err) = collect_events(expect_stream(client.chat(&req), "第二次"));
    assert!(err.is_none(), "{err:?}");
    assert_eq!(gw.connection_count(), 3, "已学形态不再被拒");
    assert!(!gw.body(2).contains("\"thinking\""), "{}", gw.body(2));
}

/// 上游不认 `stream_options`（按未声明字段拒收）：400 点名 → 去掉后重发成功，并按
/// （供应商, 模型）记住——这一路此后拿不到流式用量，但聊得上优先。
#[test]
fn drops_stream_options_after_400_and_remembers() {
    let gw = MockGateway::start(Arc::new(|_idx, req, mut stream| {
        if req.contains("stream_options") {
            write_all(
                &mut stream,
                &bad_request("Unrecognized request argument supplied: stream_options"),
            );
        } else {
            write_all(&mut stream, &done_sse("好"));
        }
    }));
    let client = fast_client(&one_provider(&gw.base_url));
    let (_e, err) = collect_events(expect_stream(client.chat(&sample_request()), "去掉后"));
    assert!(err.is_none(), "{err:?}");
    assert_eq!(gw.connection_count(), 2, "被拒 1 次 + 去掉重发 1 次");
    assert!(
        gw.body(0)
            .contains(r#""stream_options":{"include_usage":true}"#),
        "{}",
        gw.body(0)
    );
    assert!(!gw.body(1).contains("stream_options"), "{}", gw.body(1));

    // 记住：之后的请求只发一次，且不带
    let (_e, err) = collect_events(expect_stream(client.chat(&sample_request()), "第二次"));
    assert!(err.is_none(), "{err:?}");
    assert_eq!(gw.connection_count(), 3, "已学形态不再被拒");
    assert!(!gw.body(2).contains("stream_options"), "{}", gw.body(2));
}

/// 模型关不掉思考（2026-12-17 报修：gpt-6.3-astra 对 `reasoning_effort: "none"` 回
/// 400「does not support reasoning effort "none"; use low, medium, high, xhigh or
/// max」，压缩摘要因此退化成机械整理）：关档的强度值被拒 → 去掉后重发成功，并按
/// （供应商, 模型）记住「关 / 低不发强度」；高档的强度照旧发——不是整个参数不认。
#[test]
fn off_effort_rejected_learns_cant_switch_off_and_keeps_high() {
    let gw = MockGateway::start(Arc::new(|_idx, req, mut stream| {
        if req.contains(r#""reasoning_effort":"none""#) {
            write_all(
                &mut stream,
                &error_response(
                    400,
                    "Bad Request",
                    r#"{"error":{"message":"gpt-6.3-astra does not support reasoning effort \"none\"; use low, medium, high, xhigh or max","type":"invalid_request_error"}}"#,
                ),
            );
        } else {
            write_all(&mut stream, &done_sse("好"));
        }
    }));
    // Ollama 画像：只有强度参数、没有开关——关档发 "none"
    let registry = new_registry();
    replace_registry(
        &registry,
        ModelRegistry {
            providers: vec![ProviderEntry {
                id: "p1".into(),
                name: "测试供应商".into(),
                base_url: gw.base_url.clone(),
                api_key: KEY.into(),
                models: vec![],
                profile: "ollama".into(),
            }],
            default_model: Some("p1:gpt-6.3-astra".into()),
        },
    );
    let client = fast_client(&registry);
    let mut req = sample_request();
    req.model = "p:p1:gpt-6.3-astra".to_string();
    req.thinking = bbrt_aigw::ThinkingIntent::Off;

    let (_e, err) = collect_events(expect_stream(client.chat(&req), "关档"));
    assert!(err.is_none(), "{err:?}");
    assert_eq!(gw.connection_count(), 2, "被拒 1 次 + 去掉强度重发 1 次");
    assert!(
        gw.body(0).contains(r#""reasoning_effort":"none""#),
        "{}",
        gw.body(0)
    );
    assert!(!gw.body(1).contains("reasoning_effort"), "{}", gw.body(1));

    // 记住：之后的关档请求只发一次，且不带强度
    let (_e, err) = collect_events(expect_stream(client.chat(&req), "关档第二次"));
    assert!(err.is_none(), "{err:?}");
    assert_eq!(gw.connection_count(), 3, "已学形态不再被拒");
    assert!(!gw.body(2).contains("reasoning_effort"), "{}", gw.body(2));

    // 高档不受影响：强度照发、一次通过（参数本身认，只是 none 不认）
    req.thinking = bbrt_aigw::ThinkingIntent::High;
    let (_e, err) = collect_events(expect_stream(client.chat(&req), "高档"));
    assert!(err.is_none(), "{err:?}");
    assert_eq!(gw.connection_count(), 4, "高档不被拒");
    assert!(
        gw.body(3).contains(r#""reasoning_effort":"high""#),
        "{}",
        gw.body(3)
    );
}

/// OpenAI 本家的流式用量形态：`include_usage` 之后收尾处多一帧只带 usage、choices
/// 为空的 chunk——用量要汇进 Done，不能当成坏帧或断流。
#[test]
fn usage_only_final_chunk_is_collected_into_done() {
    let sse = concat!(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"答\"},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":321,\"completion_tokens\":7,\"total_tokens\":328}}\n\n",
        "data: [DONE]\n\n",
    );
    let gw = MockGateway::start(Arc::new(move |_idx, _req, mut stream| {
        write_all(&mut stream, &sse_response(sse));
    }));
    let client = fast_client(&one_provider(&gw.base_url));
    let (events, error) = collect_events(expect_stream(client.chat(&sample_request()), "用量帧"));
    assert!(error.is_none(), "{error:?}");
    assert!(
        gw.request(0)
            .contains(r#""stream_options":{"include_usage":true}"#),
        "{}",
        gw.request(0)
    );
    assert_eq!(
        events.last(),
        Some(&StreamEvent::Done {
            finish: FinishReason::Stop,
            usage: Usage {
                prompt_tokens: 321,
                completion_tokens: 7,
                cached_tokens: None,
            },
            model: None,
        }),
        "{events:?}"
    );
}

/// 上游不认 `reasoning_content`：带着被拒 → 去掉后成功，并记住。
#[test]
fn strips_reasoning_after_400() {
    let gw = MockGateway::start(Arc::new(|_idx, req, mut stream| {
        if req.contains("reasoning_content") {
            write_all(
                &mut stream,
                &bad_request("Unrecognized request argument supplied: reasoning_content"),
            );
        } else {
            write_all(&mut stream, &done_sse("好"));
        }
    }));
    let client = fast_client(&one_provider(&gw.base_url));
    let mut req = sample_request();
    req.messages
        .push(assistant_message("先看看", Some("先读文件")));

    let (_e, err) = collect_events(expect_stream(client.chat(&req), "去掉后"));
    assert!(err.is_none(), "{err:?}");
    assert_eq!(gw.connection_count(), 2);
    assert!(gw.body(0).contains(r#""reasoning_content":"先读文件""#));
    assert!(!gw.body(1).contains("reasoning_content"), "{}", gw.body(1));

    // 记住：Strip
    let (_e, err) = collect_events(expect_stream(client.chat(&req), "第二次"));
    assert!(err.is_none(), "{err:?}");
    assert_eq!(gw.connection_count(), 3);
    assert!(!gw.body(2).contains("reasoning_content"), "{}", gw.body(2));
}

/// 上游要求每条 assistant 消息都带 `reasoning_content`（严格上游）：请求本就没带、
/// 无从去掉 → 直接补一个空格占位，成功后记住。
#[test]
fn pads_reasoning_when_upstream_requires_it() {
    let gw = MockGateway::start(Arc::new(|_idx, req, mut stream| {
        if req.contains("reasoning_content") {
            write_all(&mut stream, &done_sse("好"));
        } else {
            write_all(
                &mut stream,
                &bad_request("reasoning_content is required for assistant messages"),
            );
        }
    }));
    let client = fast_client(&one_provider(&gw.base_url));
    let mut req = sample_request();
    req.messages.push(assistant_message("先看看", None));

    let (_e, err) = collect_events(expect_stream(client.chat(&req), "补占位后"));
    assert!(err.is_none(), "{err:?}");
    assert_eq!(gw.connection_count(), 2, "被拒 1 次 + 补占位重发 1 次");
    assert!(
        gw.body(1).contains(r#""reasoning_content":" ""#),
        "{}",
        gw.body(1)
    );

    let (_e, err) = collect_events(expect_stream(client.chat(&req), "第二次"));
    assert!(err.is_none(), "{err:?}");
    assert_eq!(gw.connection_count(), 3, "已学形态不再被拒");
    assert!(
        gw.body(2).contains(r#""reasoning_content":" ""#),
        "{}",
        gw.body(2)
    );
}

/// 依次尝试：上游要求**每条** assistant 消息都带 `reasoning_content`，而请求里有的
/// 带、有的不带。首发（原样）被拒 → 先试「去掉」（更缺）仍被拒 → 再试「补占位」：
/// 已有的思考保留、缺的补空格，这才通。
#[test]
fn strip_then_pad_then_succeeds() {
    let gw = MockGateway::start(Arc::new(|_idx, req, mut stream| {
        let assistants = req.matches(r#""role":"assistant""#).count();
        let carried = req.matches(r#""reasoning_content""#).count();
        if assistants > 0 && assistants == carried {
            write_all(&mut stream, &done_sse("好"));
        } else {
            write_all(
                &mut stream,
                &bad_request("every assistant message must carry reasoning_content"),
            );
        }
    }));
    let client = fast_client(&one_provider(&gw.base_url));
    let mut req = sample_request();
    req.messages = vec![
        user_message("读取 a.rs"),
        assistant_message("先看看", Some("先读文件")),
        assistant_message("再想想", None),
        user_message("继续"),
    ];

    let (_e, err) = collect_events(expect_stream(client.chat(&req), "三步"));
    assert!(err.is_none(), "{err:?}");
    assert_eq!(
        gw.connection_count(),
        3,
        "首发（一条带、一条缺）→ 去掉 → 补占位"
    );
    assert_eq!(gw.body(0).matches("reasoning_content").count(), 1);
    assert_eq!(
        gw.body(1).matches("reasoning_content").count(),
        0,
        "{}",
        gw.body(1)
    );
    let padded = gw.body(2);
    assert_eq!(padded.matches("reasoning_content").count(), 2, "{padded}");
    // 已有的思考保留，缺的补空格
    assert!(
        padded.contains(r#""reasoning_content":"先读文件""#),
        "{padded}"
    );
    assert!(padded.contains(r#""reasoning_content":" ""#), "{padded}");
}

/// 两种形态都试过仍被拒 → 按原错误收口，不再换形态（也不无限重发）。
#[test]
fn gives_up_after_both_forms_rejected() {
    let gw = MockGateway::start(Arc::new(|_idx, _req, mut stream| {
        write_all(
            &mut stream,
            &bad_request("Unrecognized request argument supplied: reasoning_content"),
        );
    }));
    let client = fast_client(&one_provider(&gw.base_url));
    let mut req = sample_request();
    req.messages
        .push(assistant_message("先看看", Some("先读文件")));

    let err = expect_chat_err(client.chat(&req), "无解");
    let c = expect_rejected(&err, ErrorKind::BadRequest);
    assert!(
        c.upstream_message
            .contains("Unrecognized request argument supplied"),
        "{c:?}"
    );
    assert_eq!(gw.connection_count(), 3, "首发 + 去掉 + 补占位，之后收口");
    // 都被拒的形态不记：下一次仍从默认形态出发（记下会把该模型卡死在错误形态）
    let err = expect_chat_err(client.chat(&req), "无解再来");
    expect_rejected(&err, ErrorKind::BadRequest);
    assert_eq!(
        gw.connection_count(),
        6,
        "没记住被拒的形态，仍从默认形态试起"
    );
    assert!(
        gw.body(3).contains("\"reasoning_content\""),
        "{}",
        gw.body(3)
    );
}

/// 「提到字段」不等于「拒收字段」：400 里出现了 reasoning_content，但说的是别的
/// 问题——不换形态（此前提到就换，白白多发几次）。
#[test]
fn mention_without_rejection_wording_does_not_adapt() {
    let gw = MockGateway::start(Arc::new(|_idx, _req, mut stream| {
        write_all(
            &mut stream,
            &bad_request("reasoning_content: something else is wrong"),
        );
    }));
    let client = fast_client(&one_provider(&gw.base_url));
    let mut req = sample_request();
    req.messages
        .push(assistant_message("先看看", Some("先读文件")));

    let err = expect_chat_err(client.chat(&req), "只提到");
    let c = expect_rejected(&err, ErrorKind::BadRequest);
    assert!(
        c.upstream_message.contains("something else is wrong"),
        "{c:?}"
    );
    assert_eq!(gw.connection_count(), 1, "不该换形态重发");
    assert!(
        gw.body(0).contains("\"reasoning_content\""),
        "{}",
        gw.body(0)
    );
}

/// 形态记忆按（供应商, 模型）各记各的：同一供应商下另一个模型仍按默认形态首发。
#[test]
fn compat_memory_is_per_model() {
    let gw = MockGateway::start(Arc::new(|_idx, req, mut stream| {
        // 只对 test-model 拒 thinking；other-model 来者不拒
        if req.contains(r#""model":"test-model""#) && req.contains(r#""thinking""#) {
            write_all(
                &mut stream,
                &bad_request("Unrecognized request argument supplied: thinking"),
            );
        } else {
            write_all(&mut stream, &done_sse("好"));
        }
    }));
    let registry = new_registry();
    replace_registry(
        &registry,
        ModelRegistry {
            providers: vec![ProviderEntry {
                id: "p1".into(),
                name: "测试供应商".into(),
                base_url: gw.base_url.clone(),
                api_key: KEY.into(),
                models: vec![],
                profile: String::new(),
            }],
            default_model: Some("p1:test-model".into()),
        },
    );
    let client = fast_client(&registry);
    let mut req = sample_request();
    req.thinking = bbrt_aigw::ThinkingIntent::Off;

    let (_e, err) = collect_events(expect_stream(client.chat(&req), "test-model"));
    assert!(err.is_none(), "{err:?}");
    assert_eq!(gw.connection_count(), 2, "test-model 被拒一次后学到");

    // 另一个模型：不带引用前缀之外的变化，只是模型名不同——按默认形态首发（带 thinking），一次通过
    req.model = "p:p1:other-model".to_string();
    let (_e, err) = collect_events(expect_stream(client.chat(&req), "other-model"));
    assert!(err.is_none(), "{err:?}");
    assert_eq!(gw.connection_count(), 3);
    assert!(
        gw.body(2).contains(r#""thinking""#),
        "另一个模型不受影响：{}",
        gw.body(2)
    );
}
// ── 5. 流 ───────────────────────────────────────────────────────────────────

/// 已产出事件后上游断连（无 [DONE]、无 finish_reason）→ 流中断（提前关闭）；
/// 断连前的事件保留。
#[test]
fn mid_stream_close_is_stream_interrupted() {
    let gw = MockGateway::start(Arc::new(|_idx, _req, mut stream| {
        write_all(&mut stream, CHUNKED_SSE_HEAD.as_bytes());
        write_all(
            &mut stream,
            format!("{:x}\r\n{}\r\n", PARTIAL_FRAME.len(), PARTIAL_FRAME).as_bytes(),
        );
        // 不发终止块，直接关闭连接
        let _ = stream.shutdown(std::net::Shutdown::Both);
    }));
    let client = fast_client(&one_provider(&gw.base_url));
    let (events, error) = collect_events(expect_stream(client.chat(&sample_request()), "前半段"));
    assert_eq!(
        events,
        vec![StreamEvent::TextDelta {
            text: "先到".to_string()
        }],
        "断连前的事件应已产出"
    );
    let err = error.expect("应报错");
    assert!(
        matches!(err, AigwError::StreamInterrupted(StreamBreak::ClosedEarly)),
        "得到 {err:?}"
    );
    assert!(err.is_retryable());
}

/// 上游流中错误帧（200 SSE 里夹 `{"error":{code,message}}`）→ 按措辞归类报错，
/// 原文可见。2026-11-30 前该帧被静默吞掉，表现为「零正文正常收口」。
#[test]
fn mid_stream_error_frame_is_classified() {
    let gw = MockGateway::start(Arc::new(|_idx, _req, mut stream| {
        write_all(
            &mut stream,
            &sse_response(
                "data: {\"error\":{\"code\":\"1305\",\"message\":\"您当前使用该 API 的频率过高\"}}\n\ndata: [DONE]\n\n",
            ),
        );
    }));
    let client = fast_client(&one_provider(&gw.base_url));
    let (events, error) = collect_events(expect_stream(client.chat(&sample_request()), "错误帧"));
    assert!(events.is_empty(), "错误帧不应产出正文事件");
    let err = error.expect("应报错");
    assert_eq!(err.kind(), ErrorKind::RateLimit, "{err:?}");
    assert!(err.is_retryable(), "流中限流是瞬时的");
    assert!(err.to_string().contains("频率过高"), "{err}");
    let c = err.classify();
    assert_eq!(c.http, None, "流中错误帧没有 HTTP 状态可依");
    assert_eq!(c.upstream_code, "1305");
}

/// finish_reason 是内容过滤（OpenAI `content_filter`）→ 「内容被安全策略拦截」，
/// 不是协议错误。
#[test]
fn content_filter_finish_is_content_blocked() {
    let gw = MockGateway::start(Arc::new(|_idx, _req, mut stream| {
        write_all(
            &mut stream,
            &sse_response(
                "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"content_filter\"}]}\n\n",
            ),
        );
    }));
    let client = fast_client(&one_provider(&gw.base_url));
    let (_events, error) =
        collect_events(expect_stream(client.chat(&sample_request()), "内容过滤"));
    let err = error.expect("应报错");
    assert_eq!(err.kind(), ErrorKind::ContentBlocked, "{err:?}");
    assert!(!err.is_retryable());
}

/// 等响应头超时 → HeadTimeout，且**不立即重发**（单次等待已耗尽预算）。
#[test]
fn head_timeout_reported_and_not_retried() {
    let gw = MockGateway::start(Arc::new(|_idx, _req, stream| {
        // 收下请求后挂住不回（模拟上游在推理、首字迟迟不来）
        thread::sleep(Duration::from_millis(1500));
        let _ = stream.shutdown(std::net::Shutdown::Both);
    }));
    let client =
        fast_client(&one_provider(&gw.base_url)).with_head_timeout(Duration::from_millis(300));
    let err = expect_chat_err(client.chat(&sample_request()), "等响应头超时");
    assert!(matches!(err, AigwError::HeadTimeout { .. }), "得到 {err:?}");
    assert_eq!(gw.connection_count(), 1, "等响应头超时不立即重发");
}

/// 响应头已到、流中途空闲超时 → 流中断（空闲超时），归「超时」类（会话层可重发）。
#[test]
fn idle_timeout_mid_stream_is_timeout() {
    let gw = MockGateway::start(Arc::new(|_idx, _req, mut stream| {
        write_all(&mut stream, CHUNKED_SSE_HEAD.as_bytes());
        write_all(
            &mut stream,
            format!("{:x}\r\n{}\r\n", PARTIAL_FRAME.len(), PARTIAL_FRAME).as_bytes(),
        );
        // 挂住不发终止块：客户端按空闲超时判定
        thread::sleep(Duration::from_millis(1500));
        let _ = stream.shutdown(std::net::Shutdown::Both);
    }));
    let client =
        fast_client(&one_provider(&gw.base_url)).with_io_timeout(Duration::from_millis(300));
    let (events, error) = collect_events(expect_stream(client.chat(&sample_request()), "空闲超时"));
    assert_eq!(
        events,
        vec![StreamEvent::TextDelta {
            text: "先到".to_string()
        }]
    );
    let err = error.expect("应报空闲超时");
    assert!(
        matches!(err, AigwError::StreamInterrupted(StreamBreak::IdleTimeout)),
        "得到 {err:?}"
    );
    assert_eq!(err.kind(), ErrorKind::Timeout);
    assert!(err.is_retryable());
}

// ── 6. 取消 ─────────────────────────────────────────────────────────────────

/// 等响应头期间取消：上游迟迟不回，300ms 后置位取消旗 → 约 1 秒内以「已取消」断开
/// （此前要等满 330 秒的等首字上限，或等上游出下一个事件）。
#[test]
fn cancel_while_waiting_for_head() {
    let gw = MockGateway::start(Arc::new(|_idx, _req, stream| {
        thread::sleep(Duration::from_millis(3000));
        let _ = stream.shutdown(std::net::Shutdown::Both);
    }));
    let client = fast_client(&one_provider(&gw.base_url));
    let cancel = Arc::new(AtomicBool::new(false));
    let setter = {
        let cancel = Arc::clone(&cancel);
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            cancel.store(true, Ordering::SeqCst);
        })
    };
    let started = Instant::now();
    let err = match client.chat_once_cancellable(&sample_request(), Arc::clone(&cancel)) {
        Err(e) => e,
        Ok(_) => panic!("取消后不应建立流"),
    };
    setter.join().unwrap();
    assert!(err.is_cancelled(), "得到 {err:?}");
    assert!(!err.is_retryable());
    assert!(
        started.elapsed() < Duration::from_millis(1500),
        "取消应在约 1 秒内生效，实际 {:?}",
        started.elapsed()
    );
}

/// 流中途取消：已到的事件保留，取消旗置位后下一次读以「已取消」断开。
#[test]
fn cancel_mid_stream() {
    let gw = MockGateway::start(Arc::new(|_idx, _req, mut stream| {
        write_all(&mut stream, CHUNKED_SSE_HEAD.as_bytes());
        write_all(
            &mut stream,
            format!("{:x}\r\n{}\r\n", PARTIAL_FRAME.len(), PARTIAL_FRAME).as_bytes(),
        );
        thread::sleep(Duration::from_millis(3000));
        let _ = stream.shutdown(std::net::Shutdown::Both);
    }));
    // 空闲上限设长：确保断开是取消所致，不是空闲超时
    let client = fast_client(&one_provider(&gw.base_url)).with_io_timeout(Duration::from_secs(30));
    let cancel = Arc::new(AtomicBool::new(false));
    let mut iter = expect_stream(
        client.chat_once_cancellable(&sample_request(), Arc::clone(&cancel)),
        "流",
    );
    assert_eq!(
        iter.next(),
        Some(Ok(StreamEvent::TextDelta {
            text: "先到".to_string()
        })),
        "取消前已到的事件保留"
    );
    let setter = {
        let cancel = Arc::clone(&cancel);
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(200));
            cancel.store(true, Ordering::SeqCst);
        })
    };
    let started = Instant::now();
    let next = iter.next();
    setter.join().unwrap();
    match next {
        Some(Err(e)) => assert!(e.is_cancelled(), "得到 {e:?}"),
        other => panic!(
            "流中途取消应报已取消，得到 {other:?}（事件 {:?}）",
            other.as_ref().map(|r| r.is_ok())
        ),
    }
    assert!(
        started.elapsed() < Duration::from_millis(1500),
        "取消应在约 1 秒内生效，实际 {:?}",
        started.elapsed()
    );
}

/// 不带取消旗的入口不受影响：同样挂住的上游，等满空闲上限才断。
#[test]
fn without_cancel_flag_waits_for_idle_limit() {
    let gw = MockGateway::start(Arc::new(|_idx, _req, stream| {
        thread::sleep(Duration::from_millis(1500));
        let _ = stream.shutdown(std::net::Shutdown::Both);
    }));
    let client =
        fast_client(&one_provider(&gw.base_url)).with_head_timeout(Duration::from_millis(400));
    let started = Instant::now();
    let err = expect_chat_err(client.chat_once(&sample_request()), "无取消旗");
    assert!(matches!(err, AigwError::HeadTimeout { .. }), "{err:?}");
    assert!(
        started.elapsed() >= Duration::from_millis(400),
        "应等满等首字上限"
    );
}
// ── 7. 注册表 ───────────────────────────────────────────────────────────────

/// 多供应商按引用路由：地址与密钥出自同一条供应商记录——打到 A 的请求带 A 的密钥，
/// 打到 B 的带 B 的密钥；模型名取引用第三段。
#[test]
fn routes_by_reference_with_matching_key() {
    let gw_a = MockGateway::start(Arc::new(|_idx, _req, mut stream| {
        write_all(&mut stream, &done_sse("来自 A"));
    }));
    let gw_b = MockGateway::start(Arc::new(|_idx, _req, mut stream| {
        write_all(&mut stream, &done_sse("来自 B"));
    }));
    let registry = providers(
        &[
            ("a", "甲", &gw_a.base_url, "key-of-provider-a"),
            ("b", "乙", &gw_b.base_url, "key-of-provider-b"),
        ],
        Some("p:a:unused"),
    );
    let client = fast_client(&registry);

    let mut req = sample_request();
    req.model = "p:a:model-x".to_string();
    let (events, err) = collect_events(expect_stream(client.chat(&req), "A"));
    assert!(err.is_none(), "{err:?}");
    assert_eq!(
        events[0],
        StreamEvent::TextDelta {
            text: "来自 A".to_string()
        }
    );
    req.model = "p:b:model-y".to_string();
    let (events, err) = collect_events(expect_stream(client.chat(&req), "B"));
    assert!(err.is_none(), "{err:?}");
    assert_eq!(
        events[0],
        StreamEvent::TextDelta {
            text: "来自 B".to_string()
        }
    );

    assert_eq!((gw_a.connection_count(), gw_b.connection_count()), (1, 1));
    assert!(gw_a
        .request(0)
        .contains("Authorization: Bearer key-of-provider-a\r\n"));
    assert!(!gw_a.request(0).contains("key-of-provider-b"));
    assert!(gw_b
        .request(0)
        .contains("Authorization: Bearer key-of-provider-b\r\n"));
    assert!(
        gw_a.body(0).starts_with(r#"{"model":"model-x""#),
        "{}",
        gw_a.body(0)
    );
    assert!(
        gw_b.body(0).starts_with(r#"{"model":"model-y""#),
        "{}",
        gw_b.body(0)
    );
}

/// 无密钥的供应商（本地推理服务）：不发 Authorization 头。
#[test]
fn provider_without_key_sends_no_authorization() {
    let gw = MockGateway::start(Arc::new(|_idx, _req, mut stream| {
        write_all(&mut stream, &done_sse("本地模型"));
    }));
    let registry = providers(&[("p1", "本地", &gw.base_url, "")], Some("p1:test-model"));
    let client = fast_client(&registry);
    let (_events, err) = collect_events(expect_stream(client.chat(&sample_request()), "无密钥"));
    assert!(err.is_none(), "{err:?}");
    assert!(
        !gw.request(0).contains("Authorization"),
        "{}",
        gw.request(0)
    );
}

/// 注册表整代替换后，后续请求打到新地址（密钥随之更换）。
#[test]
fn registry_replacement_takes_effect() {
    let gw_old = MockGateway::start(Arc::new(|_idx, _req, mut stream| {
        write_all(&mut stream, &done_sse("旧"));
    }));
    let gw_new = MockGateway::start(Arc::new(|_idx, _req, mut stream| {
        write_all(&mut stream, &done_sse("新"));
    }));
    let registry = one_provider(&gw_old.base_url);
    let client = fast_client(&registry);

    let (events, err) = collect_events(expect_stream(client.chat(&sample_request()), "替换前"));
    assert!(err.is_none(), "{err:?}");
    assert_eq!(
        events[0],
        StreamEvent::TextDelta {
            text: "旧".to_string()
        }
    );

    replace_registry(
        &registry,
        ModelRegistry {
            providers: vec![ProviderEntry {
                id: "p1".into(),
                name: "新供应商".into(),
                base_url: format!("{}/v1", gw_new.base_url),
                api_key: "rotated-key-000000".into(),
                models: vec![],
                profile: String::new(),
            }],
            default_model: Some("p1:test-model".into()),
        },
    );
    let (events, err) = collect_events(expect_stream(client.chat(&sample_request()), "替换后"));
    assert!(err.is_none(), "{err:?}");
    assert_eq!(
        events[0],
        StreamEvent::TextDelta {
            text: "新".to_string()
        }
    );
    assert_eq!(gw_old.connection_count(), 1, "不应再命中旧地址");
    assert_eq!(gw_new.connection_count(), 1);
    assert!(gw_new
        .request(0)
        .contains("Authorization: Bearer rotated-key-000000\r\n"));
    assert!(gw_new
        .request(0)
        .starts_with("POST /v1/chat/completions HTTP/1.1\r\n"));
}

/// 空串模型 = 本地默认模型。
#[test]
fn empty_model_means_default() {
    let gw = MockGateway::start(Arc::new(|_idx, _req, mut stream| {
        write_all(&mut stream, &done_sse("默认"));
    }));
    let registry = providers(
        &[("p1", "测试", &gw.base_url, KEY)],
        Some("p:p1:the-default"),
    );
    let client = fast_client(&registry);
    let mut req = sample_request();
    req.model = String::new();
    let (_events, err) = collect_events(expect_stream(client.chat(&req), "默认模型"));
    assert!(err.is_none(), "{err:?}");
    assert!(
        gw.body(0).starts_with(r#"{"model":"the-default""#),
        "{}",
        gw.body(0)
    );
}

/// 未配置供应商、模型引用失效（旧服务端数字 ID）、接口地址非法：都是确定性错误，
/// 且不联网（0 连接）。
#[test]
fn unconfigured_stale_and_malformed_targets_fail_without_network() {
    let gw = MockGateway::start(Arc::new(|_idx, _req, mut stream| {
        write_all(&mut stream, &done_sse("不该被请求"));
    }));

    // 完全未配置
    let client = fast_client(&new_registry());
    let err = expect_chat_err(client.chat(&sample_request()), "未配置");
    expect_rejected(&err, ErrorKind::NotConfigured);
    // 配了供应商但没设默认模型，请求又用空串
    let registry = providers(&[("p1", "测试", &gw.base_url, KEY)], None);
    let client = fast_client(&registry);
    let mut req = sample_request();
    req.model = String::new();
    let err = expect_chat_err(client.chat(&req), "无默认模型");
    expect_rejected(&err, ErrorKind::NotConfigured);

    // 旧服务端时代的数字 ID 引用：不会误路由到本地另一个供应商
    let client = fast_client(&one_provider(&gw.base_url));
    let mut req = sample_request();
    req.model = "p:1:glm-5.3".to_string();
    let err = expect_chat_err(client.chat(&req), "失效引用");
    let c = expect_rejected(&err, ErrorKind::NotConfigured);
    assert!(c.upstream_message.contains("不存在"), "{c:?}");

    // 接口地址非法
    let client = fast_client(&providers(
        &[("p1", "测试", "127.0.0.1:8091", KEY)],
        Some("p1:test-model"),
    ));
    let err = expect_chat_err(client.chat(&sample_request()), "地址非法");
    let c = expect_rejected(&err, ErrorKind::BadEndpoint);
    assert!(c.upstream_message.contains("http:// 或 https://"), "{c:?}");

    assert_eq!(gw.connection_count(), 0, "以上任何一种都不应发出网络请求");
}

// ── 8. 响应形态 ─────────────────────────────────────────────────────────────

/// 200 但返回网页（Base URL 指向了站点首页）：显式报「接口地址不对」，不重试。
/// 此前不拦的话逐行扫不到 `data:` 行，表现为「零正文正常收口」。
#[test]
fn html_200_is_bad_endpoint() {
    let gw = MockGateway::start(Arc::new(|_idx, _req, mut stream| {
        write_all(
            &mut stream,
            &response_with(
                200,
                "OK",
                &[("Content-Type", "text/html; charset=utf-8")],
                "<!DOCTYPE html><html><head><title>new-api</title></head><body>app</body></html>",
            ),
        );
    }));
    let client = fast_client(&one_provider(&gw.base_url));
    let err = expect_chat_err(client.chat(&sample_request()), "网页");
    let c = expect_rejected(&err, ErrorKind::BadEndpoint);
    assert!(c.upstream_message.contains("/v1"), "{c:?}");
    assert_eq!(gw.connection_count(), 1);
}

/// 200 + 完整回复对象（接口没按流式返回）→ 「接口地址不对」并说明原因。
#[test]
fn completion_json_200_is_bad_endpoint() {
    let gw = MockGateway::start(Arc::new(|_idx, _req, mut stream| {
        write_all(
            &mut stream,
            &response_with(
                200,
                "OK",
                &[("Content-Type", "application/json")],
                r#"{"id":"x","object":"chat.completion","choices":[{"index":0,"message":{"role":"assistant","content":"hi"},"finish_reason":"stop"}]}"#,
            ),
        );
    }));
    let client = fast_client(&one_provider(&gw.base_url));
    let err = expect_chat_err(client.chat(&sample_request()), "非流式");
    let c = expect_rejected(&err, ErrorKind::BadEndpoint);
    assert!(c.upstream_message.contains("流式"), "{c:?}");
}

/// 200 但 body 是包着 error 的 JSON（上游把失败装成成功状态）→ 按措辞归类。
#[test]
fn error_json_200_is_classified() {
    let gw = MockGateway::start(Arc::new(|_idx, _req, mut stream| {
        write_all(
            &mut stream,
            &response_with(
                200,
                "OK",
                &[("Content-Type", "application/json")],
                r#"{"error":{"code":"1113","message":"余额不足，请充值"}}"#,
            ),
        );
    }));
    let client = fast_client(&one_provider(&gw.base_url));
    let err = expect_chat_err(client.chat(&sample_request()), "包着 error 的 200");
    expect_rejected(&err, ErrorKind::Billing);
}

/// 请求体过大被上游拒绝（413）→ 「上下文超长」，不重试。
#[test]
fn payload_too_large_is_context_overflow() {
    let gw = MockGateway::start(Arc::new(|_idx, _req, mut stream| {
        write_all(
            &mut stream,
            &error_response(
                413,
                "Payload Too Large",
                r#"{"error":{"message":"request entity too large"}}"#,
            ),
        );
    }));
    let client = fast_client(&one_provider(&gw.base_url));
    let err = expect_chat_err(client.chat(&sample_request()), "413");
    let c = expect_rejected(&err, ErrorKind::ContextOverflow);
    assert_eq!(c.http, Some(413));
    assert_eq!(gw.connection_count(), 1);
}

/// 重定向不跟随：308 → 「接口地址不对」。
#[test]
fn redirect_is_not_followed() {
    let gw = MockGateway::start(Arc::new(|_idx, _req, mut stream| {
        write_all(
            &mut stream,
            &response_with(
                308,
                "Permanent Redirect",
                &[("Location", "/v1/chat/completions")],
                "",
            ),
        );
    }));
    let client = fast_client(&one_provider(&gw.base_url));
    let err = expect_chat_err(client.chat(&sample_request()), "重定向");
    expect_rejected(&err, ErrorKind::BadEndpoint);
    assert_eq!(gw.connection_count(), 1);
}

/// 请求体还没写完连接就断了（对端在读请求体阶段关闭）→ 「连不上」且说明是写入失败，
/// 不卡死、不误报成别类。
///
/// 走哪条内部分支取决于内核缓冲时序：写被重置 → 直接报写入失败；写刚好全部落到
/// 本地缓冲 → 随后读响应被重置。两条分支的类别都是「连不上」，这里只断言这一点。
#[test]
fn write_failure_is_connect_failed() {
    let gw = MockGateway::start_raw(Arc::new(|_idx, _req, mut stream| {
        // 只读到请求头就关闭：带未读数据的关闭会让对端的写入被重置
        let mut buf = [0u8; 4096];
        let mut got = Vec::new();
        while !got.windows(4).any(|w| w == b"\r\n\r\n") {
            match stream.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => got.extend_from_slice(&buf[..n]),
            }
        }
        let _ = stream.shutdown(std::net::Shutdown::Both);
    }));
    let client = fast_client(&one_provider(&gw.base_url))
        .with_head_timeout(Duration::from_secs(2))
        .with_backoff_base(Duration::from_millis(1));
    let mut req = sample_request();
    // 远大于环回套接字缓冲的请求体，确保写入不会在对端关闭前完成
    req.messages = vec![user_message(&"a".repeat(32 * 1024 * 1024))];

    let started = Instant::now();
    let err = expect_chat_err(client.chat(&req), "写入失败");
    assert_eq!(err.kind(), ErrorKind::ConnectFailed, "{err:?}");
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "不应长时间挂住：{:?}",
        started.elapsed()
    );
}
// ── 9. 鉴权与密钥掩码 ───────────────────────────────────────────────────────

/// 401 → 「密钥无效或无权限」，不重试（重发只会得到同样结果）；上游原话可见。
#[test]
fn auth_rejected_fails_fast() {
    let gw = MockGateway::start(Arc::new(|_idx, _req, mut stream| {
        write_all(
            &mut stream,
            &error_response(
                401,
                "Unauthorized",
                r#"{"error":{"code":"1002","message":"Authorization 不正确"}}"#,
            ),
        );
    }));
    let client = fast_client(&one_provider(&gw.base_url));
    let err = expect_chat_err(client.chat(&sample_request()), "鉴权被拒");
    let c = expect_rejected(&err, ErrorKind::Auth);
    assert!(c.upstream_message.contains("Authorization 不正确"), "{c:?}");
    assert_eq!(gw.connection_count(), 1, "鉴权失败不重试");
}

/// 上游报错里回显了密钥：错误文本中密钥被掩码，不能原样带进错误卡与日志。
#[test]
fn echoed_key_is_masked_in_error_text() {
    let gw = MockGateway::start(Arc::new(|_idx, _req, mut stream| {
        write_all(
            &mut stream,
            &error_response(
                401,
                "Unauthorized",
                &format!(
                    r#"{{"error":{{"message":"Incorrect API key provided: {KEY}","code":"invalid_api_key"}}}}"#
                ),
            ),
        );
    }));
    let client = fast_client(&one_provider(&gw.base_url));
    let err = expect_chat_err(client.chat(&sample_request()), "回显密钥");
    expect_rejected(&err, ErrorKind::Auth);
    let text = err.to_string();
    assert!(!text.contains(KEY), "错误文本不得含密钥原值：{text}");
    assert!(text.contains("test…3456"), "应以掩码替代：{text}");
}

/// 流中错误帧同样可能回显密钥：流出错的载荷也要脱敏（它不经过请求阶段的出口）。
#[test]
fn echoed_key_is_masked_in_stream_error() {
    let gw = MockGateway::start(Arc::new(|_idx, _req, mut stream| {
        write_all(
            &mut stream,
            &sse_response(&format!(
                "data: {{\"error\":{{\"code\":\"1002\",\"message\":\"invalid key: {KEY}\"}}}}\n\n"
            )),
        );
    }));
    let client = fast_client(&one_provider(&gw.base_url));
    let (_events, error) =
        collect_events(expect_stream(client.chat(&sample_request()), "流中回显"));
    let err = error.expect("应报错");
    assert_eq!(err.kind(), ErrorKind::Auth, "{err:?}");
    let text = err.to_string();
    assert!(!text.contains(KEY), "错误文本不得含密钥原值：{text}");
    assert!(text.contains("test…3456"), "应以掩码替代：{text}");
}

// ── 10. 测试连接 ────────────────────────────────────────────────────────────

/// 有效：`/models` 返回清单 → 报耗时与模型数。
#[test]
fn probe_ok_reports_model_count() {
    let gw = MockGateway::start(Arc::new(|_idx, _req, mut stream| {
        write_all(
            &mut stream,
            &response_with(
                200,
                "OK",
                &[("Content-Type", "application/json")],
                r#"{"object":"list","data":[{"id":"glm-5.4"},{"id":"glm-4.7"},{"id":"glm-4.5-air"}]}"#,
            ),
        );
    }));
    let client = fast_client(&one_provider(&gw.base_url));
    let result = client.probe(&format!("{}/v1", gw.base_url), KEY, "");
    assert_eq!(result.status, ProbeStatus::Ok, "{result:?}");
    assert_eq!(result.model_count, Some(3));
    // 清单随回执带回（界面点选候选；去重保序）
    assert_eq!(result.models, vec!["glm-5.4", "glm-4.7", "glm-4.5-air"]);
    assert!(result.error.is_none(), "{result:?}");
    assert!(result.suggested_base_url.is_none());
    assert_eq!(gw.connection_count(), 1);
    // 探测请求：GET {base}/models，带密钥
    let request = gw.request(0);
    assert!(
        request.starts_with("GET /v1/models HTTP/1.1\r\n"),
        "{}",
        &request[..40]
    );
    assert!(request.contains(&format!("Authorization: Bearer {KEY}\r\n")));
}

/// 被拒：401 → 归「密钥无效或无权限」，带上游原话。
#[test]
fn probe_rejected_on_bad_key() {
    let gw = MockGateway::start(Arc::new(|_idx, _req, mut stream| {
        write_all(
            &mut stream,
            &error_response(401, "Unauthorized", r#"{"error":{"message":"无效的令牌"}}"#),
        );
    }));
    let client = fast_client(&one_provider(&gw.base_url));
    let result = client.probe(&format!("{}/v1", gw.base_url), "wrong-key-000000", "");
    assert_eq!(result.status, ProbeStatus::Rejected, "{result:?}");
    let error = result.error.expect("应有原因");
    assert_eq!(error.reason, "auth");
    assert!(error.message.contains("无效的令牌"), "{error:?}");
}

/// 地址不对：当前地址 404，但「加上 /v1」的候选可用 → 仍判地址不对并给出建议地址，
/// 不替用户改写。
#[test]
fn probe_bad_endpoint_suggests_v1_candidate() {
    let gw = MockGateway::start(Arc::new(|_idx, req, mut stream| {
        if req.starts_with("GET /v1/models ") {
            write_all(
                &mut stream,
                &response_with(
                    200,
                    "OK",
                    &[("Content-Type", "application/json")],
                    r#"{"object":"list","data":[{"id":"m"}]}"#,
                ),
            );
        } else {
            write_all(
                &mut stream,
                &response_with(
                    404,
                    "Not Found",
                    &[("Content-Type", "text/plain")],
                    "404 page not found",
                ),
            );
        }
    }));
    let client = fast_client(&one_provider(&gw.base_url));
    // 用户漏写了 /v1
    let result = client.probe(&gw.base_url, KEY, "");
    assert_eq!(result.status, ProbeStatus::BadEndpoint, "{result:?}");
    assert_eq!(
        result.suggested_base_url.as_deref(),
        Some(format!("{}/v1", gw.base_url).as_str())
    );
    assert_eq!(gw.connection_count(), 2, "原地址一次 + 候选地址一次");

    // 反向：用户多写了 /v1（地址本身已含版本前缀）→ 建议去掉
    let result = client.probe(&format!("{}/v1", gw.base_url), KEY, "");
    assert_eq!(result.status, ProbeStatus::Ok, "这次原地址就通：{result:?}");
}

/// 地址不对且候选也不通：不给建议。
#[test]
fn probe_bad_endpoint_without_viable_candidate() {
    let gw = MockGateway::start(Arc::new(|_idx, _req, mut stream| {
        write_all(
            &mut stream,
            &response_with(
                200,
                "OK",
                &[("Content-Type", "text/html")],
                "<html><body>站点首页</body></html>",
            ),
        );
    }));
    let client = fast_client(&one_provider(&gw.base_url));
    let result = client.probe(&gw.base_url, KEY, "");
    assert_eq!(result.status, ProbeStatus::BadEndpoint, "{result:?}");
    assert!(result.suggested_base_url.is_none(), "{result:?}");
}

/// 无法验证：连不上 / 等不到响应 / 限流——只说明「没验成」，不等于密钥错。
#[test]
fn probe_unverifiable_when_upstream_unreachable_or_busy() {
    // 连不上
    let probe = TcpListener::bind("127.0.0.1:0").expect("绑定探测端口");
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let client = fast_client(&one_provider("http://127.0.0.1:1/v1"));
    let result = client.probe(&format!("http://127.0.0.1:{port}/v1"), KEY, "");
    assert_eq!(result.status, ProbeStatus::Unverifiable, "{result:?}");
    assert_eq!(
        result.error.as_ref().map(|e| e.reason.as_str()),
        Some("connect_failed")
    );

    // 限流：密钥可能完全正常，只是此刻太频繁
    let gw = MockGateway::start(Arc::new(|_idx, _req, mut stream| {
        write_all(
            &mut stream,
            &error_response(
                429,
                "Too Many Requests",
                r#"{"error":{"message":"too busy"}}"#,
            ),
        );
    }));
    let client = fast_client(&one_provider(&gw.base_url));
    let result = client.probe(&format!("{}/v1", gw.base_url), KEY, "");
    assert_eq!(result.status, ProbeStatus::Unverifiable, "{result:?}");
    assert_eq!(
        result.error.as_ref().map(|e| e.reason.as_str()),
        Some("rate_limit")
    );
}

/// 地址非法：直接判地址不对（不联网）。
#[test]
fn probe_invalid_url() {
    let gw = MockGateway::start(Arc::new(|_idx, _req, mut stream| {
        write_all(&mut stream, &done_sse("不该被请求"));
    }));
    let _ = gw;
    let client = fast_client(&new_registry());
    let result = client.probe("api.example.com/v1", KEY, "");
    assert_eq!(result.status, ProbeStatus::BadEndpoint, "{result:?}");
    assert!(result.error.expect("应有原因").message.contains("http://"));
    assert!(result.suggested_base_url.is_none());
}

/// 探测结果可序列化（`model.probe.result` 回执载荷）。
#[test]
fn probe_result_serializes_camel_case() {
    let gw = MockGateway::start(Arc::new(|_idx, _req, mut stream| {
        write_all(
            &mut stream,
            &response_with(
                200,
                "OK",
                &[("Content-Type", "application/json")],
                r#"{"data":[]}"#,
            ),
        );
    }));
    let client = fast_client(&one_provider(&gw.base_url));
    let result = client.probe(&gw.base_url, KEY, "");
    let json = serde_json::to_value(&result).unwrap();
    assert_eq!(json["status"], "ok");
    assert_eq!(json["modelCount"], 0);
    assert!(json.get("error").is_none());
    assert!(json.get("elapsedMs").is_some());
}
