//! 公共数据类型与 wire 序列化（D11 §2.7 types.rs：ChatReq/Chunk/ToolCall/Usage）。
//!
//! # 两层 JSON 形态
//! - **内部形态**（本模块类型的 derive）：嵌套 struct 为 camelCase（`toolCalls` /
//!   `toolCallId` / `inputSchema`）——运行时内部与测试夹具用，由单元测试锁定。
//! - **线上形态**（[`wire_body`]）：发往上游的是 OpenAI 官方 snake_case——工具定义
//!   包 `{type:"function",function:{…parameters}}`、工具调用
//!   `{id,type,function:{name,arguments}}`、`tool_call_id`。2026-12-06 模型直连前
//!   这层转换在公司网关做；网关退役后由本模块承担（`normalizeToolsForUpstream` /
//!   `normalizeToolCallIDs` 原样搬入）。响应方向的 chunk DTO 见 `sse.rs`。
//!
//! 线上形态还受 [`RequestCompat`] 约束（按供应商+模型记住的自适应结果）：各家
//! OpenAI 兼容端点对 `thinking`、`reasoning_content`、`stream_options` 的脾气不同
//! 且方向相反。

use std::borrow::Cow;

use serde::{Deserialize, Serialize};

use crate::classify::{ClassifiedError, ErrorKind};

/// 一条对话消息。role 取值：system / user / assistant / tool。
///
/// - assistant 消息可携带 `tool_calls`（历史回放时把整轮工具调用列表发回上游）；
/// - tool 消息携带 `tool_call_id`（对应被执行的调用）；
/// - user 消息的 `content` 可为分段数组（2026-11-26 视觉通道：文本段 + 图像段）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatMessage {
    pub role: String,
    pub content: MessageContent,
    /// assistant 消息的工具调用列表；空时序列化时省略。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCallMsg>,
    /// tool 消息对应的调用 id；None 时序列化时省略。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// assistant 消息的思考内容（2026-12-05 回传）：上游在响应增量里给的
    /// `reasoning_content` 原样随历史回传——GLM 系交错思考要求工具结果连同
    /// `reasoning_content` 一并返回，否则工具循环里模型没有思考通道。键名显式
    /// snake_case：与 `image_url` 同类，是上游模型侧的拼写，不走本 crate 的
    /// camelCase 内部约定。None=上游没给过，序列化时省略。发往前是否保留由
    /// [`ReasoningMode`] 决定。
    #[serde(
        rename = "reasoning_content",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub reasoning_content: Option<String>,
}

/// 消息内容（2026-11-26）：纯文本 or 分段数组（OpenAI 兼容多模态形态）。
///
/// `untagged` 序列化：`Text` 落 JSON 字符串——与 v0.1 线上字节逐字节一致，纯文本
/// 会话的 prompt cache 前缀不受影响；`Parts` 落数组。反序列化按形态自动判别。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MessageContent {
    Text(String),
    Parts(Vec<ContentPart>),
}

impl MessageContent {
    /// 文本部分（Parts 形态=各 text 段拼接；仅做 token 估算/断言用）
    pub fn text(&self) -> &str {
        match self {
            MessageContent::Text(s) => s,
            // Parts 形态的文本段由调用方保证恰好一个；多段取首段
            MessageContent::Parts(parts) => parts
                .iter()
                .find_map(|p| match p {
                    ContentPart::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .unwrap_or(""),
        }
    }

    /// 图像段数量（0=纯文本消息）
    pub fn image_count(&self) -> usize {
        match self {
            MessageContent::Text(_) => 0,
            MessageContent::Parts(parts) => parts
                .iter()
                .filter(|p| matches!(p, ContentPart::ImageUrl { .. }))
                .count(),
        }
    }
}

impl Default for MessageContent {
    fn default() -> Self {
        MessageContent::Text(String::new())
    }
}

impl From<String> for MessageContent {
    fn from(s: String) -> Self {
        MessageContent::Text(s)
    }
}

impl From<&str> for MessageContent {
    fn from(s: &str) -> Self {
        MessageContent::Text(s.to_string())
    }
}

/// 分段内容的一段：文本 or 图像（`type` 用 OpenAI snake_case——多模态 wire 形态，
/// 非本 crate 的 camelCase 嵌套约定：上游模型侧只认这一种拼写）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentPart {
    Text { text: String },
    ImageUrl { image_url: ImageUrl },
}

/// 图像段载荷：`url` 为 data URL（runtime 侧读盘缩放后内联；本 crate 不碰文件）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageUrl {
    pub url: String,
}

/// 一次工具调用（assistant 发起）。`arguments` 为 JSON 字符串——
/// 流式场景下由多个 [`StreamEvent::ToolCallDelta`] 的增量拼接而成。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallMsg {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

/// 工具定义（注入请求 tools 列表）。`input_schema` 为 JSON Schema 值。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
}

/// 一次 chat 请求（D11 §2.7 ChatReq）。`stream: true` 由 wire 层统一注入，
/// 调用方无需（也无法）显式设置。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatRequest {
    /// 模型引用：`p:<供应商ID>:<模型>` 直达，**空串 = 本地默认模型**（2026-12-06
    /// 模型直连：供应商由用户自配，经 `model.providers` 帧下发；解析见 `model.rs`）。
    pub model: String,
    pub messages: Vec<ChatMessage>,
    /// 空时序列化时省略（无工具轮次不占请求体）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<ToolSpec>,
    /// 思考开关透传（2026-11-11：智谱 GLM 系 `{"thinking":{"type":"enabled"}}`；
    /// None=不开；思考增量经 SSE reasoning_content 回流 ReasoningDelta）。上游不认
    /// 该字段时由 [`RequestCompat`] 自动去掉重发。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<serde_json::Value>,
}

/// assistant 消息 `reasoning_content` 的线上处理方式（见 [`RequestCompat`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReasoningMode {
    /// 原样回传
    #[default]
    Keep,
    /// 发往前去掉（上游按未声明字段拒收——OpenAI 官方系）
    Strip,
    /// 每条 assistant 消息都补一个空格（严格上游要求必带、缺了 400——DeepSeek 新
    /// 模型带工具时）。空格占位是各家都收的形态，空串会被部分上游拒
    Pad,
}

/// 请求体形态：接替公司网关「按上游 400 现场学」的那层（provider.go 的
/// reasoningMode）。同一聚合供应商下 GLM 来者不拒、OpenAI 拒收、DeepSeek 缺了就
/// 400，三种脾气按（供应商, 模型）各记各的，进程内有效（重启后多一次探路往返）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestCompat {
    /// 是否发送顶层 `thinking` 字段
    pub send_thinking: bool,
    pub reasoning: ReasoningMode,
    /// 是否发送 `stream_options: {"include_usage": true}`。OpenAI 本家等不带它就
    /// 不在流里回用量——token 统计、上下文窗口校准、截断诊断全部失明（公司网关
    /// 时代上游是 GLM，默认在末帧带用量，问题没暴露）。个别严格上游按未声明字段
    /// 拒收：400 点名时去掉重发并记住
    pub stream_options: bool,
}

impl Default for RequestCompat {
    fn default() -> Self {
        Self {
            send_thinking: true,
            reasoning: ReasoningMode::Keep,
            stream_options: true,
        }
    }
}

/// 上游报错文本是否点名了某个字段：引号包裹（`'thinking'` / `"body","thinking"`）、
/// 路径形态（`thinking.type`）、裸词（`Unrecognized request argument supplied:
/// thinking`）都算。
fn mentions_field(text: &str, field: &str) -> bool {
    text.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.'))
        .any(|tok| tok == field || tok.starts_with(&format!("{field}.")))
}

fn has_reasoning(req: &ChatRequest) -> bool {
    req.messages.iter().any(|m| m.reasoning_content.is_some())
}

impl RequestCompat {
    /// 上游因请求体里的某个字段拒收时，给出下一个可试的形态；None = 与这两个字段
    /// 无关，或都试过了（此时按原错误收口）。
    ///
    /// 只对「请求被拒」类自适应——鉴权、限流、服务端错误与请求形态无关，换形态
    /// 重发只是白白多发一次。
    pub(crate) fn next_after(
        &self,
        err: &ClassifiedError,
        req: &ChatRequest,
    ) -> Option<RequestCompat> {
        if err.kind != ErrorKind::BadRequest {
            return None;
        }
        let text = format!(
            "{} {} {}",
            err.upstream_message,
            err.upstream_code,
            err.param.as_deref().unwrap_or("")
        )
        .to_lowercase();

        // 依次试「不认该字段→去掉」（请求本就没带时无从去掉）、「要求该字段→补占位」
        if mentions_field(&text, "reasoning_content") {
            let reasoning = match self.reasoning {
                ReasoningMode::Keep if has_reasoning(req) => ReasoningMode::Strip,
                ReasoningMode::Keep | ReasoningMode::Strip => ReasoningMode::Pad,
                ReasoningMode::Pad => return None,
            };
            return Some(Self { reasoning, ..*self });
        }
        if self.send_thinking && req.thinking.is_some() && mentions_field(&text, "thinking") {
            return Some(Self {
                send_thinking: false,
                ..*self
            });
        }
        // 不认 stream_options（或不认 include_usage）：去掉后这一路再也拿不到用量，
        // 但聊得上比统计重要
        if self.stream_options && mentions_field(&text, "stream_options") {
            return Some(Self {
                stream_options: false,
                ..*self
            });
        }
        None
    }
}

/// SSE 流式产出的事件（session 侧映射 stream.delta / stream.done）。
#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    /// 上游 SSE 注释行（`:` 开头）。无内容：会话循环借它在等待期多拿一个检查点。
    /// 2026-12-06 模型直连后不再依赖它——等待期的取消检查与空闲计时在传输层
    /// （http.rs `BodyReader::fill`）每秒做一次，不靠上游发心跳。
    KeepAlive,
    /// 文本增量（stream.delta channel=text）。
    TextDelta { text: String },
    /// 思考增量（stream.delta channel=reasoning；SSE reasoning_content，2026-11-11）
    ReasoningDelta { text: String },
    /// 工具调用开始：chunk 首帧携带 id（与 name）。
    ToolCallBegin {
        index: usize,
        id: String,
        name: String,
    },
    /// 工具参数 JSON 增量（按 index 对应到 ToolCallBegin 的槽位，拼接成完整 arguments）。
    ToolCallDelta { index: usize, args_delta: String },
    /// 一轮生成结束：finish_reason + usage 汇总 + 上游实际模型名（D36：客户端据此
    /// 在**桌面端**上下文注册表里解析上限；上游未回 model=None）。
    Done {
        finish: FinishReason,
        usage: Usage,
        model: Option<String>,
    },
}

/// 生成结束原因（OpenAI finish_reason 子集，v0.1 仅映射这三种；未知值报 Protocol）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinishReason {
    Stop,
    ToolCalls,
    Length,
}

/// token 用量计量（缺省 0——上游未回 usage 时按 0 上报）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Usage {
    pub prompt_tokens: usize,
    pub completion_tokens: usize,
    /// 缓存命中 tokens（D36：上游 `usage.prompt_tokens_details.cached_tokens`
    /// 或 DeepSeek 风格 `prompt_cache_hit_tokens`；None=上游未上报，不臆造 0）
    pub cached_tokens: Option<usize>,
}

// ── 线上形态（OpenAI snake_case）影子类型：字段顺序即输出顺序，贴近各家官方 SDK ──

#[derive(Serialize)]
struct WireFunction<'a> {
    name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<&'a str>,
    /// 工具调用里的参数（JSON 字符串）
    #[serde(skip_serializing_if = "Option::is_none")]
    arguments: Option<&'a str>,
    /// 工具定义里的参数 schema
    #[serde(skip_serializing_if = "Option::is_none")]
    parameters: Option<&'a serde_json::Value>,
}

#[derive(Serialize)]
struct WireToolCall<'a> {
    id: &'a str,
    #[serde(rename = "type")]
    kind: &'static str,
    function: WireFunction<'a>,
}

#[derive(Serialize)]
struct WireTool<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    function: WireFunction<'a>,
}

#[derive(Serialize)]
struct WireMessage<'a> {
    role: &'a str,
    content: &'a MessageContent,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tool_calls: Vec<WireToolCall<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<&'a str>,
    #[serde(rename = "reasoning_content", skip_serializing_if = "Option::is_none")]
    reasoning_content: Option<Cow<'a, str>>,
}

#[derive(Serialize)]
struct WireReq<'a> {
    model: &'a str,
    stream: bool,
    messages: Vec<WireMessage<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<WireTool<'a>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<&'a serde_json::Value>,
    /// 流式用量帧开关（见 [`RequestCompat::stream_options`]）
    #[serde(skip_serializing_if = "Option::is_none")]
    stream_options: Option<WireStreamOptions>,
}

#[derive(Serialize)]
struct WireStreamOptions {
    include_usage: bool,
}

/// 工具结果归属 id 归一：`tool_call_id` 必须与某条 `assistant.tool_calls[].id` 逐字
/// 相等，严格上游（OpenAI 系）不匹配即 400。带「工具名:调用 id」这类前缀/后缀的
/// 形态不在已声明集合时改写成裸 id；标准形态不动。
fn normalize_tool_call_ids(messages: &[ChatMessage]) -> Vec<Option<String>> {
    let declared: std::collections::HashSet<&str> = messages
        .iter()
        .flat_map(|m| m.tool_calls.iter().map(|tc| tc.id.as_str()))
        .filter(|id| !id.is_empty())
        .collect();
    messages
        .iter()
        .map(|m| {
            let Some(id) = &m.tool_call_id else {
                return None;
            };
            let Some(colon) = id.find(':') else {
                return Some(id.clone());
            };
            if declared.contains(id.as_str()) {
                return Some(id.clone());
            }
            for part in [&id[colon + 1..], &id[..colon]] {
                if declared.contains(part) {
                    return Some(part.to_string());
                }
            }
            Some(id.clone())
        })
        .collect()
}

/// 构造发往上游的请求体：ChatRequest + `stream: true`，OpenAI Chat Completions
/// 形态。`upstream_model` 是模型引用解析出的上游模型名（`req.model` 是引用）；
/// `compat` 决定 `thinking` / `reasoning_content` 的去留。
pub(crate) fn wire_body(req: &ChatRequest, upstream_model: &str, compat: &RequestCompat) -> String {
    let tool_call_ids = normalize_tool_call_ids(&req.messages);
    let messages: Vec<WireMessage<'_>> = req
        .messages
        .iter()
        .zip(tool_call_ids.iter())
        .map(|(m, tool_call_id)| {
            let tool_calls: Vec<WireToolCall<'_>> = m
                .tool_calls
                .iter()
                .map(|tc| WireToolCall {
                    id: &tc.id,
                    kind: "function",
                    function: WireFunction {
                        name: &tc.name,
                        description: None,
                        arguments: Some(&tc.arguments),
                        parameters: None,
                    },
                })
                .collect();
            let reasoning_content = match compat.reasoning {
                ReasoningMode::Keep => m.reasoning_content.as_deref().map(Cow::Borrowed),
                ReasoningMode::Strip => None,
                ReasoningMode::Pad if m.role == "assistant" => {
                    Some(Cow::Borrowed(m.reasoning_content.as_deref().unwrap_or(" ")))
                }
                ReasoningMode::Pad => None,
            };
            WireMessage {
                role: &m.role,
                content: &m.content,
                tool_calls,
                tool_call_id: tool_call_id.as_deref(),
                reasoning_content,
            }
        })
        .collect();
    let wire = WireReq {
        model: upstream_model,
        stream: true,
        messages,
        tools: (!req.tools.is_empty()).then(|| {
            req.tools
                .iter()
                .map(|t| WireTool {
                    kind: "function",
                    function: WireFunction {
                        name: &t.name,
                        description: Some(&t.description),
                        parameters: Some(&t.input_schema),
                        arguments: None,
                    },
                })
                .collect()
        }),
        thinking: if compat.send_thinking {
            req.thinking.as_ref()
        } else {
            None
        },
        stream_options: compat.stream_options.then_some(WireStreamOptions {
            include_usage: true,
        }),
    };
    serde_json::to_string(&wire).unwrap_or_else(|_| "{}".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_request() -> ChatRequest {
        ChatRequest {
            thinking: None,
            model: "p:a1:glm-4.7".to_string(),
            messages: vec![
                ChatMessage {
                    role: "system".to_string(),
                    content: "你是编码助手".into(),
                    tool_calls: vec![],
                    tool_call_id: None,
                    reasoning_content: None,
                },
                ChatMessage {
                    role: "assistant".to_string(),
                    content: MessageContent::default(),
                    tool_calls: vec![ToolCallMsg {
                        id: "call-1".to_string(),
                        name: "read_file".to_string(),
                        arguments: r#"{"path":"a.rs"}"#.to_string(),
                    }],
                    tool_call_id: None,
                    reasoning_content: None,
                },
                ChatMessage {
                    role: "tool".to_string(),
                    content: "文件内容…".into(),
                    tool_calls: vec![],
                    tool_call_id: Some("call-1".to_string()),
                    reasoning_content: None,
                },
            ],
            tools: vec![ToolSpec {
                name: "read_file".to_string(),
                description: "读取工作区文件".to_string(),
                input_schema: serde_json::json!({"type":"object","properties":{"path":{"type":"string"}}}),
            }],
        }
    }

    /// 内部形态 roundtrip 与字段名（嵌套 struct camelCase）。
    #[test]
    fn chat_request_roundtrip_and_field_names() {
        let req = sample_request();
        let json = serde_json::to_value(&req).unwrap();

        // 字段名断言（camelCase 锁定）
        assert_eq!(json["model"], "p:a1:glm-4.7");
        assert!(json.get("messages").is_some());
        let assistant = &json["messages"][1];
        assert_eq!(assistant["toolCalls"][0]["id"], "call-1");
        assert_eq!(assistant["toolCalls"][0]["name"], "read_file");
        assert_eq!(assistant["toolCalls"][0]["arguments"], r#"{"path":"a.rs"}"#);
        assert_eq!(json["messages"][2]["toolCallId"], "call-1");
        let tool = &json["tools"][0];
        assert_eq!(tool["name"], "read_file");
        assert_eq!(tool["inputSchema"]["type"], "object");

        // roundtrip
        let back: ChatRequest = serde_json::from_value(json).unwrap();
        assert_eq!(back, req);
    }

    /// 线上形态金样：发往上游的是 OpenAI 官方形态——模型名取解析结果、`stream:true`、
    /// `stream_options.include_usage`（拿得到流式用量帧）、工具定义包 function 壳、
    /// 工具调用带 `type`、`tool_call_id` 为裸 id、空 tools 省略。
    #[test]
    fn wire_body_is_openai_shape() {
        let body = wire_body(&sample_request(), "glm-4.7", &RequestCompat::default());
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&body).unwrap(),
            serde_json::json!({
                "model": "glm-4.7",
                "stream": true,
                "messages": [
                    {"role": "system", "content": "你是编码助手"},
                    {"role": "assistant", "content": "", "tool_calls": [
                        {"id": "call-1", "type": "function",
                         "function": {"name": "read_file", "arguments": "{\"path\":\"a.rs\"}"}}
                    ]},
                    {"role": "tool", "content": "文件内容…", "tool_call_id": "call-1"}
                ],
                "tools": [
                    {"type": "function", "function": {
                        "name": "read_file",
                        "description": "读取工作区文件",
                        "parameters": {"type": "object", "properties": {"path": {"type": "string"}}}
                    }}
                ],
                "stream_options": {"include_usage": true}
            }),
            "body={body}"
        );
        // 内部形态的键名不得出现在线上
        assert!(!body.contains("inputSchema"), "{body}");
        assert!(!body.contains("toolCalls"), "{body}");
        assert!(!body.contains("toolCallId"), "{body}");
        assert!(!body.contains("p:a1"), "模型引用不得原样发给上游：{body}");
    }

    /// wire 体：注入 stream:true；空 tools 省略；纯文本 content 仍是 JSON 字符串
    /// （prompt cache 前缀稳定）；无 thinking 时字段不出现。
    #[test]
    fn wire_body_injects_stream_and_skips_empty_tools() {
        let req = ChatRequest {
            model: String::new(),
            messages: vec![ChatMessage {
                role: "user".to_string(),
                content: "hi".into(),
                tool_calls: vec![],
                tool_call_id: None,
                reasoning_content: None,
            }],
            tools: vec![],
            thinking: None,
        };
        let body = wire_body(&req, "default-model", &RequestCompat::default());
        assert!(body.contains(r#""stream":true"#), "body={body}");
        assert!(!body.contains("\"tools\""), "空 tools 应省略，body={body}");
        assert!(
            !body.contains("\"thinking\""),
            "无 thinking 不应出现，body={body}"
        );
        assert!(body.contains(r#""model":"default-model""#));
        // 纯文本 content 仍是 JSON 字符串（线上字节不变——prompt cache 前缀稳定）
        assert!(body.contains(r#""content":"hi""#), "body={body}");

        let with_tools = wire_body(&sample_request(), "glm-4.7", &RequestCompat::default());
        assert!(with_tools.contains(r#""stream":true"#));
        assert!(with_tools.contains("\"tools\":[{\"type\":\"function\",\"function\":{"));
        assert!(with_tools.contains("\"parameters\":"));
    }

    /// 工具结果归属 id 归一：带「工具名:调用 id」「调用 id:工具名」前缀/后缀的改写成
    /// 已声明的裸 id；标准形态与无从归一的保持原样。
    #[test]
    fn wire_body_normalizes_prefixed_tool_call_ids() {
        let mut req = sample_request();
        // 后缀形态「read_file:call-1」
        req.messages[2].tool_call_id = Some("read_file:call-1".into());
        let body = wire_body(&req, "m", &RequestCompat::default());
        assert!(body.contains(r#""tool_call_id":"call-1""#), "body={body}");

        // 前缀形态「call-1:read_file」
        req.messages[2].tool_call_id = Some("call-1:read_file".into());
        let body = wire_body(&req, "m", &RequestCompat::default());
        assert!(body.contains(r#""tool_call_id":"call-1""#), "body={body}");

        // 无冒号的标准形态不动；对不上已声明集合的不乱改
        req.messages[2].tool_call_id = Some("call-9".into());
        assert!(
            wire_body(&req, "m", &RequestCompat::default()).contains(r#""tool_call_id":"call-9""#)
        );
        req.messages[2].tool_call_id = Some("other:call-9".into());
        assert!(wire_body(&req, "m", &RequestCompat::default())
            .contains(r#""tool_call_id":"other:call-9""#));
    }

    /// stream_options：默认带 `include_usage`；上游不认时去掉（字段整个不出现）
    #[test]
    fn wire_body_stream_options_toggle() {
        let req = sample_request();
        let default = wire_body(&req, "m", &RequestCompat::default());
        assert!(
            default.contains(r#""stream_options":{"include_usage":true}"#),
            "{default}"
        );
        let without = RequestCompat {
            stream_options: false,
            ..RequestCompat::default()
        };
        assert!(!wire_body(&req, "m", &without).contains("stream_options"));
    }

    /// thinking 去留：默认透传；`send_thinking=false` 时字段不出现
    #[test]
    fn wire_body_thinking_toggle() {
        let mut req = sample_request();
        req.thinking = Some(serde_json::json!({"type": "disabled"}));
        assert!(wire_body(&req, "m", &RequestCompat::default())
            .contains(r#""thinking":{"type":"disabled"}"#));
        let no_thinking = RequestCompat {
            send_thinking: false,
            ..RequestCompat::default()
        };
        assert!(!wire_body(&req, "m", &no_thinking).contains("\"thinking\""));
    }

    /// reasoning_content 三种方式：Keep 原样、Strip 去掉、Pad 给每条 assistant 消息
    /// （含带工具调用的）补一个空格；非 assistant 消息不受影响。
    #[test]
    fn wire_body_reasoning_modes() {
        let mut req = sample_request();
        req.messages[1].reasoning_content = Some("先读文件".into());
        let keep = wire_body(&req, "m", &RequestCompat::default());
        assert!(keep.contains(r#""reasoning_content":"先读文件""#), "{keep}");

        let strip = RequestCompat {
            reasoning: ReasoningMode::Strip,
            ..RequestCompat::default()
        };
        let stripped = wire_body(&req, "m", &strip);
        assert!(!stripped.contains("reasoning_content"), "{stripped}");

        let pad = RequestCompat {
            reasoning: ReasoningMode::Pad,
            ..RequestCompat::default()
        };
        let padded: serde_json::Value = serde_json::from_str(&wire_body(&req, "m", &pad)).unwrap();
        // 已有的保留，缺的补空格；system/tool 消息不带
        assert_eq!(
            padded["messages"][0]["reasoning_content"],
            serde_json::Value::Null
        );
        assert_eq!(padded["messages"][1]["reasoning_content"], "先读文件");
        assert_eq!(
            padded["messages"][2]["reasoning_content"],
            serde_json::Value::Null
        );

        req.messages[1].reasoning_content = None;
        let padded: serde_json::Value = serde_json::from_str(&wire_body(&req, "m", &pad)).unwrap();
        assert_eq!(padded["messages"][1]["reasoning_content"], " ");
    }

    /// 自适应裁决：上游点名 reasoning_content → 依次试 Strip、Pad，都试过为止；
    /// 点名 thinking → 去掉；非「请求被拒」类不自适应。
    #[test]
    fn compat_adapts_to_rejected_fields() {
        let mut req = sample_request();
        req.thinking = Some(serde_json::json!({"type": "enabled"}));
        let default = RequestCompat::default();

        let reject_thinking = ClassifiedError::local(ErrorKind::BadRequest, "")
            .with_message("Unrecognized request argument supplied: thinking");
        let step = default.next_after(&reject_thinking, &req).unwrap();
        assert!(!step.send_thinking);
        assert_eq!(step.reasoning, ReasoningMode::Keep);
        // 已去掉再被点名 thinking：没有下一手
        assert!(step.next_after(&reject_thinking, &req).is_none());

        let reject_reasoning = ClassifiedError::local(ErrorKind::BadRequest, "")
            .with_message("Unknown parameter: 'reasoning_content'");
        // 请求没带 reasoning_content：无从去掉，直接试补占位
        let pad = default.next_after(&reject_reasoning, &req).unwrap();
        assert_eq!(pad.reasoning, ReasoningMode::Pad);
        assert!(pad.next_after(&reject_reasoning, &req).is_none());

        req.messages[1].reasoning_content = Some("先读文件".into());
        let strip = default.next_after(&reject_reasoning, &req).unwrap();
        assert_eq!(strip.reasoning, ReasoningMode::Strip);
        assert_eq!(
            strip.next_after(&reject_reasoning, &req).unwrap().reasoning,
            ReasoningMode::Pad
        );

        // 点名 stream_options → 去掉（只此一手：去掉后再被点名没有下一手）
        let reject_stream_options = ClassifiedError::local(ErrorKind::BadRequest, "")
            .with_message("Unrecognized request argument supplied: stream_options");
        let no_usage_frame = default.next_after(&reject_stream_options, &req).unwrap();
        assert!(!no_usage_frame.stream_options);
        assert_eq!(no_usage_frame.reasoning, ReasoningMode::Keep);
        assert!(no_usage_frame
            .next_after(&reject_stream_options, &req)
            .is_none());

        // 与这些字段无关的 400、以及限流/服务端错误：不自适应
        let other = ClassifiedError::local(ErrorKind::BadRequest, "max_tokens out of range");
        assert!(default.next_after(&other, &req).is_none());
        let limited = ClassifiedError::http(ErrorKind::RateLimit, 429);
        assert!(default.next_after(&limited, &req).is_none());
        // 报错里没点名 thinking 时不误判（如 max_tokens 的校验）
        let no_mention = ClassifiedError::local(ErrorKind::BadRequest, "stream is required");
        assert!(default.next_after(&no_mention, &req).is_none());
    }

    /// 反序列化容错：历史消息缺失 tool_calls / tool_call_id 字段时按缺省处理。
    #[test]
    fn chat_message_defaults_for_missing_fields() {
        let msg: ChatMessage = serde_json::from_str(r#"{"role":"user","content":"问题"}"#).unwrap();
        assert_eq!(msg.role, "user");
        assert_eq!(msg.content.text(), "问题");
        assert_eq!(msg.content.image_count(), 0);
        assert!(msg.tool_calls.is_empty());
        assert!(msg.tool_call_id.is_none());
    }

    /// 2026-11-26 视觉通道：分段 content（文本段 + 图像段）的线上形态与往返。
    #[test]
    fn message_content_parts_wire_shape_and_roundtrip() {
        let data_url = "data:image/jpeg;base64,/9j/4AAQ";
        let msg = ChatMessage {
            role: "user".to_string(),
            content: MessageContent::Parts(vec![
                ContentPart::Text {
                    text: "帮我看这张图".to_string(),
                },
                ContentPart::ImageUrl {
                    image_url: ImageUrl {
                        url: data_url.to_string(),
                    },
                },
            ]),
            tool_calls: vec![],
            tool_call_id: None,
            reasoning_content: None,
        };
        let json = serde_json::to_value(&msg).unwrap();
        // 多模态 wire 形态：type 用 snake_case（image_url），与 OpenAI/智谱兼容层一致
        assert_eq!(
            json,
            serde_json::json!({
                "role":"user",
                "content":[
                    {"type":"text","text":"帮我看这张图"},
                    {"type":"image_url","image_url":{"url":data_url}}
                ]
            })
        );
        assert_eq!(msg.content.text(), "帮我看这张图");
        assert_eq!(msg.content.image_count(), 1);

        // 往返保形（Parts 不塌回 Text）
        let back: ChatMessage = serde_json::from_value(json).unwrap();
        assert_eq!(back, msg);

        // wire 体同样落数组
        let body = wire_body(
            &ChatRequest {
                model: String::new(),
                messages: vec![msg],
                tools: vec![],
                thinking: None,
            },
            "m",
            &RequestCompat::default(),
        );
        assert!(body.contains(r#""type":"image_url""#), "body={body}");
    }

    /// 2026-12-05 思考回传：assistant 消息带 reasoning_content 的线上形态——键名是
    /// 上游侧的 snake_case，None 时字段不出现（无思考的历史消息线上字节不变）
    #[test]
    fn message_reasoning_content_wire_name_and_roundtrip() {
        let msg = ChatMessage {
            role: "assistant".to_string(),
            content: "".into(),
            tool_calls: vec![],
            tool_call_id: None,
            reasoning_content: Some("先读文件".to_string()),
        };
        let j = serde_json::to_string(&msg).unwrap();
        assert!(j.contains(r#""reasoning_content":"先读文件""#), "j={j}");
        assert!(
            !j.contains("reasoningContent"),
            "键名不应被 camelCase 改写: {j}"
        );
        let back: ChatMessage = serde_json::from_str(&j).unwrap();
        assert_eq!(back, msg);

        let none = ChatMessage {
            reasoning_content: None,
            ..msg.clone()
        };
        let j2 = serde_json::to_string(&none).unwrap();
        assert!(!j2.contains("reasoning_content"), "None 不应上 wire: {j2}");
        // 缺字段容错
        let m: ChatMessage = serde_json::from_str(r#"{"role":"assistant","content":"x"}"#).unwrap();
        assert!(m.reasoning_content.is_none());
        // wire 体同样带（经 AigwClient 发出的就是它）
        let body = wire_body(
            &ChatRequest {
                model: String::new(),
                messages: vec![msg],
                tools: vec![],
                thinking: None,
            },
            "m",
            &RequestCompat::default(),
        );
        assert!(
            body.contains(r#""reasoning_content":"先读文件""#),
            "body={body}"
        );
    }
}
