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
//! 线上形态里的思考参数长什么样、历史思考发不发，由供应商画像决定（`profile/`，
//! 2026-12-07 供应商适配层）：各家 OpenAI 兼容端点对 `thinking`、`reasoning_content`
//! 的脾气不同且方向相反。[`RequestCompat`] 在此之上叠加「这个模型不认某个参数」的
//! 现场去掉项。
use std::borrow::Cow;

use serde::{Deserialize, Serialize};

use crate::classify::{ClassifiedError, ErrorKind};
use crate::profile::{ProviderProfile, ReasoningReplay, ThinkingIntent};
use crate::toolname::ToolNameMap;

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
    /// 思考意图（2026-12-07 供应商适配层）：会话层只说「关 / 低 / 中 / 高」，翻译成
    /// 哪个参数由供应商画像决定——此前这里透传智谱形态的裸 JSON，写死在会话层。
    /// 缺省 = 中（开、强度用厂商默认；与旧形态「不带思考字段」的实际效果一致）。
    /// 思考增量经 SSE 的思考字段回流 ReasoningDelta
    #[serde(default)]
    pub thinking: ThinkingIntent,
}
/// assistant 消息 `reasoning_content` 的线上处理方式（画像的既定规则，或通用兼容画像
/// 现场学到的状态；见 [`RequestCompat`]）。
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

/// 现场学到的请求形态：上游拒收了某个字段后「不发它」，按（供应商, 地址, 模型）
/// 记住，进程内有效；**试通的形态才记住**。
///
/// 2026-12-07 供应商适配层起，各家的既定差异由画像决定（`profile/`），不靠试错。
/// 这层只剩两种用途：
/// - **通用兼容画像**（认不出厂商）：`thinking` 开关 / `reasoning_content` /
///   `stream_options` 被拒后换形态重发；
/// - **所有画像**：「该模型不认这个参数」的一次性去掉（通义的
///   `InvalidParameter.NotSupportEnableThinking`、个别上游拒收 `stream_options`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestCompat {
    /// 是否发思考开关参数（`thinking` / `enable_thinking` / `chat_template_kwargs`）
    pub send_thinking: bool,
    /// 是否发强度参数（`reasoning_effort`）
    pub send_effort: bool,
    /// 上游拒收了「关 / 低」档的强度值（`does not support reasoning effort "none"`：参数
    /// 本身认，只是这个模型关不掉思考——画像里没列进 forced_models 的模型在此现场
    /// 学）。之后关 / 低两档不发强度（开关照旧），中 / 高档的强度不受影响
    pub effort_off_rejected: bool,
    /// 通用兼容画像下 `reasoning_content` 的处理方式（其余画像由画像决定，不看它）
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
            send_effort: true,
            effort_off_rejected: false,
            reasoning: ReasoningMode::Keep,
            stream_options: true,
        }
    }
}

/// 上游报错文本是否点名了某个字段：引号包裹（`'thinking'` / `"body","thinking"`）、
/// 路径形态（`thinking.type`、`messages[1].reasoning_content`）、裸词
/// （`Unrecognized request argument supplied: thinking`）都算。分词只把 ASCII 字母
/// 数字、下划线、点当作标识符字符——中文紧贴字段名（「参数thinking不存在」）也要
/// 切得开。下划线写成空格或点也算点名（`does not support reasoning effort "none"`、
/// `reasoning.effort`）
fn mentions_field(text: &str, field: &str) -> bool {
    let tokens: Vec<&str> = text
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '.'))
        .collect();
    let dotted = field.replace('_', ".");
    let nested = format!("{field}.");
    if tokens
        .iter()
        .any(|tok| *tok == field || *tok == dotted || tok.starts_with(&nested))
    {
        return true;
    }
    // 空格形态：字段名按下划线拆成的词序列在文本里连着出现
    let words: Vec<&str> = field.split('_').collect();
    tokens.windows(words.len()).any(|w| w == words.as_slice())
}

/// 「这个参数本身有问题」的措辞：拒收 / 不支持 / 缺失 / 取值非法。**只有点名字段
/// 且命中这些措辞才算**——校验类报错提到别的方面（如「thinking 内容过长」）不该
/// 换形态。中英各收文档与实际报错里出现过的说法
const PARAM_REJECTION_CUES: &[&str] = &[
    "unknown parameter",
    "unknown field",
    "unknown argument",
    "unrecognized",
    "unrecognised",
    "unsupported parameter",
    "unsupported request argument",
    "unsupported value",
    "not supported",
    "not support",
    "doesn't support",
    "does not recognize",
    "doesn't recognize",
    "not allowed",
    "extra inputs are not permitted",
    "additional properties",
    "unexpected",
    "invalid parameter",
    "invalidparameter",
    "invalid value",
    "invalid ",
    "not a valid",
    "does not exist",
    "no such",
    "is required",
    "missing",
    "must",
    "参数有误",
    "参数错误",
    "参数不正确",
    "参数非法",
    "非法参数",
    "未知参数",
    "未知",
    "不支持的参数",
    "不支持",
    "参数不存在",
    "不存在",
    "无效",
    "多余",
    "不合法",
    "缺少",
    "缺失",
    "必须",
];

fn has_reasoning(req: &ChatRequest) -> bool {
    req.messages.iter().any(|m| m.reasoning_content.is_some())
}

impl RequestCompat {
    /// 这一档意图下强度参数发不发：被整个拒收的不发；关 / 低档的值被拒时关 / 低两档
    /// 不发（没有比它更低的档可试，等同「关不掉思考」），中 / 高档照旧
    pub(crate) fn sends_effort(&self, intent: ThinkingIntent) -> bool {
        self.send_effort
            && !(self.effort_off_rejected
                && matches!(intent, ThinkingIntent::Off | ThinkingIntent::Low))
    }

    /// 上游因请求体里的某个字段拒收时，给出下一个可试的形态；None = 与可去掉的字段
    /// 无关，或都试过了（此时按原错误收口）。
    ///
    /// 只对「请求被拒」类自适应——鉴权、限流、服务端错误与请求形态无关，换形态
    /// 重发只是白白多发一次。`profile` 与 `model` 决定这次请求带了哪些可去掉的字段。
    pub(crate) fn next_after(
        &self,
        err: &ClassifiedError,
        req: &ChatRequest,
        model: &str,
        profile: &ProviderProfile,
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
        // 画像码表里标成「请求被拒」的码：语义就是参数校验失败，不必再对措辞
        let code_says_rejection = profile.error_codes.iter().any(|rule| {
            rule.kind == ErrorKind::BadRequest
                && rule.code.eq_ignore_ascii_case(err.upstream_code.trim())
        });
        let rejection =
            code_says_rejection || PARAM_REJECTION_CUES.iter().any(|cue| text.contains(cue));
        // 上游点名的参数（错误体 param 字段 / 画像码表里带参数名的码）最准；
        // 否则要「提到 + 是拒收措辞」
        let named = |field: &str| {
            err.param.as_deref() == Some(field) || (mentions_field(&text, field) && rejection)
        };

        // 通用兼容：依次试「不认该字段→去掉」（请求本就没带时无从去掉）、「要求该
        // 字段→补占位」。已知厂商的回传形态由画像定，不在这一项上试错
        if profile.reasoning_replay == ReasoningReplay::Adaptive && named("reasoning_content") {
            let reasoning = match self.reasoning {
                ReasoningMode::Keep if has_reasoning(req) => ReasoningMode::Strip,
                ReasoningMode::Keep | ReasoningMode::Strip => ReasoningMode::Pad,
                ReasoningMode::Pad => return None,
            };
            return Some(Self { reasoning, ..*self });
        }
        // 强度参数被该模型拒收（请求本就没带时无从去掉）。关 / 低档被拒 = 这个模型关
        // 掉思考（参数认、只是这一档不认；关档下不猜措辞，参数整个不认的留给高档那次
        // 发现）：只记「关 / 低不发强度」，中 / 高档的强度照旧；中 / 高档被拒（参数整个
        // 不认，或高档的值不认）：只去强度，开关保留
        if self.sends_effort(req.thinking)
            && profile.effort_for(model, req.thinking).is_some()
            && named("reasoning_effort")
        {
            return Some(
                if matches!(req.thinking, ThinkingIntent::Off | ThinkingIntent::Low) {
                    Self {
                        effort_off_rejected: true,
                        ..*self
                    }
                } else {
                    Self {
                        send_effort: false,
                        ..*self
                    }
                },
            );
        }
        // 开关参数被拒收（如通义托管的强制思考模型不收 enable_thinking）：去掉。
        // 请求本就没带开关（ChatTemplateKwarg 的「开」= 不发）时无从去掉
        if self.send_thinking
            && profile
                .thinking_dialect(model)
                .switch_param()
                .is_some_and(named)
        {
            return Some(Self {
                send_thinking: false,
                ..*self
            });
        }
        // 不认 stream_options（或不认 include_usage）：去掉后这一路再也拿不到用量，
        // 但聊得上比统计重要
        if self.stream_options && named("stream_options") {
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
    /// 工具名（出站形态）：内部名经 [`ToolNameMap`] 映射——`mcp.corp.im_send` 这类带点
    /// 的名字不在模型 API 的函数名字符集里（见 `toolname.rs`）
    name: Cow<'a, str>,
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
    /// 思考开关与强度参数：形态由供应商画像决定（`profile/`），照单平铺到顶层
    #[serde(flatten)]
    thinking: serde_json::Map<String, serde_json::Value>,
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

/// 这次请求里 assistant 消息的思考怎么发：画像的既定规则；通用兼容画像看现场学到
/// 的状态
fn reasoning_mode(profile: &ProviderProfile, compat: &RequestCompat) -> ReasoningMode {
    match profile.reasoning_replay {
        ReasoningReplay::Keep => ReasoningMode::Keep,
        ReasoningReplay::KeepPad => ReasoningMode::Pad,
        ReasoningReplay::Strip => ReasoningMode::Strip,
        ReasoningReplay::Adaptive => compat.reasoning,
    }
}

/// 构造发往上游的请求体：ChatRequest + `stream: true`，OpenAI Chat Completions
/// 形态。`upstream_model` 是模型引用解析出的上游模型名（`req.model` 是引用）；
/// `profile` 决定思考参数的形态与历史思考的去留，`compat` 叠加现场学到的去掉项。
/// 请求体 + 本次请求的工具名映射表（客户端据此把上游回吐的工具名还原成内部名，
/// 见 `toolname.rs`）
pub(crate) fn wire_body_with_names(
    req: &ChatRequest,
    upstream_model: &str,
    profile: &ProviderProfile,
    compat: &RequestCompat,
) -> (String, ToolNameMap) {
    let names = tool_name_map(req);
    let tool_call_ids = normalize_tool_call_ids(&req.messages);
    let reasoning = reasoning_mode(profile, compat);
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
                        name: names.wire_name(&tc.name),
                        description: None,
                        arguments: Some(&tc.arguments),
                        parameters: None,
                    },
                })
                .collect();
            let reasoning_content = match reasoning {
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
    // 思考参数照画像的单发，平铺在顶层；现场学到「这个模型不认」的去掉
    let switch = profile.thinking_dialect(upstream_model).switch_param();
    let thinking: serde_json::Map<String, serde_json::Value> = profile
        .thinking_params(upstream_model, req.thinking)
        .into_iter()
        .filter(|(key, _)| match *key {
            "reasoning_effort" => compat.sends_effort(req.thinking),
            k if Some(k) == switch => compat.send_thinking,
            _ => true,
        })
        .map(|(key, value)| (key.to_string(), value))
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
                        name: names.wire_name(&t.name),
                        description: Some(&t.description),
                        parameters: Some(&t.input_schema),
                        arguments: None,
                    },
                })
                .collect()
        }),
        thinking,
        stream_options: compat.stream_options.then_some(WireStreamOptions {
            include_usage: true,
        }),
    };
    let body = serde_json::to_string(&wire).unwrap_or_else(|_| "{}".to_string());
    (body, names)
}

/// 本次请求涉及的全部工具名（工具面 + 历史里的工具调用名）建映射表。
///
/// 历史名必须一起映射：前一轮发出去的是什么，这一轮必须同名——否则模型看到「上一轮
/// 我调过 `mcp__corp__im_send`、这一轮工具面里叫 `mcp.corp.im_send`」的不一致。工具
/// 已下线（不在工具面里）也照样映射，避免点号再从历史里漏给上游。
fn tool_name_map(req: &ChatRequest) -> ToolNameMap {
    ToolNameMap::build(
        req.tools.iter().map(|t| t.name.as_str()).chain(
            req.messages
                .iter()
                .flat_map(|m| m.tool_calls.iter())
                .map(|tc| tc.name.as_str()),
        ),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::GENERIC_ID;

    /// 只要请求体（工具名映射表另有用处时才取第二个返回值）
    fn wire_body(
        req: &ChatRequest,
        upstream_model: &str,
        profile: &ProviderProfile,
        compat: &RequestCompat,
    ) -> String {
        wire_body_with_names(req, upstream_model, profile, compat).0
    }

    fn profile(id: &str) -> &'static ProviderProfile {
        crate::profile::by_id(id).unwrap_or_else(|| panic!("没有这个画像：{id}"))
    }

    fn sample_request() -> ChatRequest {
        ChatRequest {
            thinking: ThinkingIntent::Off,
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
        let body = wire_body(
            &sample_request(),
            "glm-4.7",
            profile("openai"),
            &RequestCompat::default(),
        );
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
            thinking: ThinkingIntent::Off,
        };
        let body = wire_body(
            &req,
            "default-model",
            profile("openai"),
            &RequestCompat::default(),
        );
        assert!(body.contains(r#""stream":true"#), "body={body}");
        assert!(!body.contains("\"tools\""), "空 tools 应省略，body={body}");
        assert!(
            !body.contains("\"thinking\""),
            "无 thinking 不应出现，body={body}"
        );
        assert!(body.contains(r#""model":"default-model""#));
        // 纯文本 content 仍是 JSON 字符串（线上字节不变——prompt cache 前缀稳定）
        assert!(body.contains(r#""content":"hi""#), "body={body}");

        let with_tools = wire_body(
            &sample_request(),
            "glm-4.7",
            profile("openai"),
            &RequestCompat::default(),
        );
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
        let body = wire_body(&req, "m", profile("openai"), &RequestCompat::default());
        assert!(body.contains(r#""tool_call_id":"call-1""#), "body={body}");

        // 前缀形态「call-1:read_file」
        req.messages[2].tool_call_id = Some("call-1:read_file".into());
        let body = wire_body(&req, "m", profile("openai"), &RequestCompat::default());
        assert!(body.contains(r#""tool_call_id":"call-1""#), "body={body}");

        // 无冒号的标准形态不动；对不上已声明集合的不乱改
        req.messages[2].tool_call_id = Some("call-9".into());
        assert!(
            wire_body(&req, "m", profile("openai"), &RequestCompat::default())
                .contains(r#""tool_call_id":"call-9""#)
        );
        req.messages[2].tool_call_id = Some("other:call-9".into());
        assert!(
            wire_body(&req, "m", profile("openai"), &RequestCompat::default())
                .contains(r#""tool_call_id":"other:call-9""#)
        );
    }

    /// stream_options：默认带 `include_usage`；上游不认时去掉（字段整个不出现）
    #[test]
    fn wire_body_stream_options_toggle() {
        let req = sample_request();
        let default = wire_body(&req, "m", profile("openai"), &RequestCompat::default());
        assert!(
            default.contains(r#""stream_options":{"include_usage":true}"#),
            "{default}"
        );
        let without = RequestCompat {
            stream_options: false,
            ..RequestCompat::default()
        };
        assert!(!wire_body(&req, "m", profile("openai"), &without).contains("stream_options"));
    }

    /// 思考参数：按画像翻译意图（通用兼容沿用智谱形态，没有 budget_tokens 这类
    /// 不属于任何一家的子字段）；`send_thinking=false` 时开关不出现
    #[test]
    fn wire_body_thinking_toggle() {
        let mut req = sample_request();
        req.thinking = ThinkingIntent::Off;
        assert!(
            wire_body(&req, "m", profile(GENERIC_ID), &RequestCompat::default())
                .contains(r#""thinking":{"type":"disabled"}"#)
        );
        let no_thinking = RequestCompat {
            send_thinking: false,
            ..RequestCompat::default()
        };
        assert!(!wire_body(&req, "m", profile(GENERIC_ID), &no_thinking).contains("\"thinking\""));
    }
    /// reasoning_content 三种方式：Keep 原样、Strip 去掉、Pad 给每条 assistant 消息
    /// （含带工具调用的）补一个空格；非 assistant 消息不受影响。
    #[test]
    fn wire_body_reasoning_modes() {
        let mut req = sample_request();
        req.messages[1].reasoning_content = Some("先读文件".into());
        let keep = wire_body(&req, "m", profile(GENERIC_ID), &RequestCompat::default());
        assert!(keep.contains(r#""reasoning_content":"先读文件""#), "{keep}");

        let strip = RequestCompat {
            reasoning: ReasoningMode::Strip,
            ..RequestCompat::default()
        };
        let stripped = wire_body(&req, "m", profile(GENERIC_ID), &strip);
        assert!(!stripped.contains("reasoning_content"), "{stripped}");

        let pad = RequestCompat {
            reasoning: ReasoningMode::Pad,
            ..RequestCompat::default()
        };
        let padded: serde_json::Value =
            serde_json::from_str(&wire_body(&req, "m", profile(GENERIC_ID), &pad)).unwrap();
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
        let padded: serde_json::Value =
            serde_json::from_str(&wire_body(&req, "m", profile(GENERIC_ID), &pad)).unwrap();
        assert_eq!(padded["messages"][1]["reasoning_content"], " ");
    }

    /// 现场学（通用兼容画像）：上游点名 reasoning_content → 依次试 Strip、Pad，都试过
    /// 为止；点名 thinking → 去掉；非「请求被拒」类不自适应。
    #[test]
    fn compat_adapts_to_rejected_fields() {
        let mut req = sample_request();
        req.thinking = ThinkingIntent::Medium;
        let default = RequestCompat::default();
        let generic = profile(GENERIC_ID);

        let reject_thinking = ClassifiedError::local(ErrorKind::BadRequest, "")
            .with_message("Unrecognized request argument supplied: thinking");
        let step = default
            .next_after(&reject_thinking, &req, "m", generic)
            .unwrap();
        assert!(!step.send_thinking);
        assert_eq!(step.reasoning, ReasoningMode::Keep);
        // 已去掉再被点名 thinking：没有下一手
        assert!(step
            .next_after(&reject_thinking, &req, "m", generic)
            .is_none());

        let reject_reasoning = ClassifiedError::local(ErrorKind::BadRequest, "")
            .with_message("Unknown parameter: 'reasoning_content'");
        // 请求没带 reasoning_content：无从去掉，直接试补占位
        let pad = default
            .next_after(&reject_reasoning, &req, "m", generic)
            .unwrap();
        assert_eq!(pad.reasoning, ReasoningMode::Pad);
        assert!(pad
            .next_after(&reject_reasoning, &req, "m", generic)
            .is_none());

        req.messages[1].reasoning_content = Some("先读文件".into());
        let strip = default
            .next_after(&reject_reasoning, &req, "m", generic)
            .unwrap();
        assert_eq!(strip.reasoning, ReasoningMode::Strip);
        assert_eq!(
            strip
                .next_after(&reject_reasoning, &req, "m", generic)
                .unwrap()
                .reasoning,
            ReasoningMode::Pad
        );

        // 点名 stream_options → 去掉（只此一手：去掉后再被点名没有下一手）
        let reject_stream_options = ClassifiedError::local(ErrorKind::BadRequest, "")
            .with_message("Unrecognized request argument supplied: stream_options");
        let no_usage_frame = default
            .next_after(&reject_stream_options, &req, "m", generic)
            .unwrap();
        assert!(!no_usage_frame.stream_options);
        assert_eq!(no_usage_frame.reasoning, ReasoningMode::Keep);
        assert!(no_usage_frame
            .next_after(&reject_stream_options, &req, "m", generic)
            .is_none());

        // 与这些字段无关的 400、以及限流/服务端错误：不自适应
        let other = ClassifiedError::local(ErrorKind::BadRequest, "max_tokens out of range");
        assert!(default.next_after(&other, &req, "m", generic).is_none());
        let limited = ClassifiedError::http(ErrorKind::RateLimit, 429);
        assert!(default.next_after(&limited, &req, "m", generic).is_none());
        // 报错里没点名 thinking 时不误判（如 max_tokens 的校验）
        let no_mention = ClassifiedError::local(ErrorKind::BadRequest, "stream is required");
        assert!(default
            .next_after(&no_mention, &req, "m", generic)
            .is_none());
    }

    /// 「提到字段」不等于「拒收字段」：校验类报错（如思考内容超长）不换形态；中文
    /// 紧贴字段名也切得开；点名字段以错误体的 param 为准
    #[test]
    fn compat_only_adapts_to_param_rejection() {
        let mut req = sample_request();
        req.thinking = ThinkingIntent::High;
        let default = RequestCompat::default();
        let generic = profile(GENERIC_ID);

        // 提到了 thinking，但说的是内容问题，不是不认这个参数
        let mention_only =
            ClassifiedError::local(ErrorKind::BadRequest, "thinking 内容过长，无法处理");
        assert!(default
            .next_after(&mention_only, &req, "m", generic)
            .is_none());
        // 路径形态 + 路径分隔符里的字段名
        let zh = ClassifiedError::local(ErrorKind::BadRequest, "参数thinking不存在");
        assert!(
            !default
                .next_after(&zh, &req, "m", generic)
                .unwrap()
                .send_thinking
        );

        // 错误体 param 字段点名（报错文本里没有字段名）
        let by_param = ClassifiedError {
            param: Some("stream_options".into()),
            ..ClassifiedError::local(ErrorKind::BadRequest, "Extra inputs are not permitted")
        };
        assert!(
            !default
                .next_after(&by_param, &req, "m", generic)
                .unwrap()
                .stream_options
        );
    }

    /// 已知厂商靠画像、不靠试错：回传形态不现场学；「该模型不认这个参数」的一次性
    /// 去掉对所有画像生效
    #[test]
    fn compat_on_known_profiles() {
        let mut req = sample_request();
        req.thinking = ThinkingIntent::High;
        let default = RequestCompat::default();
        let zhipu = profile("zhipu");

        // 强度参数被拒：只去强度，开关保留
        let effort = ClassifiedError::local(
            ErrorKind::BadRequest,
            "Unsupported parameter: 'reasoning_effort'",
        );
        let next = default.next_after(&effort, &req, "glm-5.4", zhipu).unwrap();
        assert!(!next.send_effort && next.send_thinking);
        // 请求本就没带强度（中档）：无从去掉
        req.thinking = ThinkingIntent::Medium;
        assert!(default
            .next_after(&effort, &req, "glm-5.4", zhipu)
            .is_none());

        // 已知厂商不在回传形态上试错
        let reject_reasoning = ClassifiedError::local(ErrorKind::BadRequest, "")
            .with_message("Unknown parameter: 'reasoning_content'");
        assert!(default
            .next_after(&reject_reasoning, &req, "glm-5.4", zhipu)
            .is_none());

        // 画像码表里带参数名的码（通义托管的强制思考模型不收 enable_thinking）：
        // 点名参数，去掉开关
        let qwen = profile("qwen");
        let rejects = ClassifiedError {
            param: Some("enable_thinking".into()),
            ..ClassifiedError::local(ErrorKind::BadRequest, "enable_thinking is not supported")
        };
        let next = default.next_after(&rejects, &req, "glm-5.3", qwen).unwrap();
        assert!(!next.send_thinking);
        assert_eq!(next.reasoning, ReasoningMode::Keep);
        assert!(next.next_after(&rejects, &req, "glm-5.3", qwen).is_none());

        // 画像码表把码标成「请求被拒」：不必再对措辞（智谱 1210 参数有误）
        req.thinking = ThinkingIntent::Medium;
        let coded = ClassifiedError::http(ErrorKind::BadRequest, 400)
            .with_code("1210")
            .with_message("thinking 校验失败");
        assert!(
            !default
                .next_after(&coded, &req, "glm-5.4", zhipu)
                .unwrap()
                .send_thinking
        );
    }

    /// 字段名在报错里的各种写法都算点名：下划线连写、路径、点形态、空格形态
    #[test]
    fn mentions_field_accepts_spaced_and_dotted_forms() {
        assert!(mentions_field(
            "Unrecognized request argument supplied: thinking",
            "thinking"
        ));
        assert!(mentions_field("参数thinking不存在", "thinking"));
        assert!(mentions_field("Invalid 'thinking.type'", "thinking"));
        // 2026-12-17 报修（gpt-6.3-astra，HTTP 400）：字段名写成空格
        assert!(mentions_field(
            "gpt-6.3-astra does not support reasoning effort \"none\"; use low, medium, high, xhigh or max",
            "reasoning_effort"
        ));
        assert!(mentions_field(
            "invalid reasoning.effort",
            "reasoning_effort"
        ));
        // 词序不对、只是别的词，都不算
        assert!(!mentions_field("effort reasoning", "reasoning_effort"));
        assert!(!mentions_field(
            "Unsupported parameter: 'max_tokens'",
            "reasoning_effort"
        ));
        assert!(!mentions_field(
            "does not support reasoning effort \"none\"",
            "thinking"
        ));
    }

    /// 关 / 低档的强度值被拒（`does not support reasoning effort "none"`）：只记「关 /
    /// 低不发强度」，中 / 高档的强度照旧；高档被拒才整个去掉——关档下不猜报错措辞，
    /// 参数整个不认的留给高档那一次去发现
    #[test]
    fn effort_rejected_under_off_learns_cant_switch_off() {
        let ollama = profile("ollama");
        let mut req = sample_request();
        req.thinking = ThinkingIntent::Off;
        assert_eq!(
            ollama.effort_for("gpt-6.3-astra", ThinkingIntent::Off),
            Some("none")
        );

        // 真机报错原文（2026-12-17）：没有 param 字段，只有措辞
        let rejected = ClassifiedError::http(ErrorKind::BadRequest, 400).with_message(
            "gpt-6.3-astra does not support reasoning effort \"none\"; use low, medium, high, xhigh or max",
        );
        let default = RequestCompat::default();
        let next = default
            .next_after(&rejected, &req, "gpt-6.3-astra", ollama)
            .unwrap();
        assert!(next.effort_off_rejected && next.send_effort);
        assert!(!next.sends_effort(ThinkingIntent::Off));
        assert!(!next.sends_effort(ThinkingIntent::Low));
        assert!(next.sends_effort(ThinkingIntent::High));
        // 已学过、关档请求不再带强度：无从再去，按原错误收口（不会无限重发）
        assert!(next
            .next_after(&rejected, &req, "gpt-6.3-astra", ollama)
            .is_none());

        // 高档的值不认：整个去掉（原口径）
        req.thinking = ThinkingIntent::High;
        let next = default
            .next_after(&rejected, &req, "gpt-6.3-astra", ollama)
            .unwrap();
        assert!(!next.send_effort && !next.effort_off_rejected);
        // 参数整个不认（`Unsupported parameter`）：关档下不做文本猜测——同样记「关 / 低
        // 不发强度」（对关档结果一样），留到高档那一次被拒再整个去掉
        let unsupported = ClassifiedError::local(
            ErrorKind::BadRequest,
            "Unsupported parameter: 'reasoning_effort'",
        );
        req.thinking = ThinkingIntent::Off;
        let next = default
            .next_after(&unsupported, &req, "gpt-6.3-astra", ollama)
            .unwrap();
        assert!(next.effort_off_rejected && next.send_effort);
        req.thinking = ThinkingIntent::High;
        let next = default
            .next_after(&unsupported, &req, "gpt-6.3-astra", ollama)
            .unwrap();
        assert!(!next.send_effort && !next.effort_off_rejected);

        // 请求体：学到的形态下关档不带强度，高档照旧带
        let learned = RequestCompat {
            effort_off_rejected: true,
            ..RequestCompat::default()
        };
        req.thinking = ThinkingIntent::Off;
        let body = wire_body(&req, "gpt-6.3-astra", ollama, &learned);
        assert!(!body.contains("reasoning_effort"), "{body}");
        req.thinking = ThinkingIntent::High;
        let body: serde_json::Value =
            serde_json::from_str(&wire_body(&req, "gpt-6.3-astra", ollama, &learned)).unwrap();
        assert_eq!(body["reasoning_effort"], "high");
    }

    /// 画像决定历史思考怎么发：Keep 原样、KeepPad 缺的补空格、Strip 不发；现场学的
    /// reasoning 状态只在通用兼容画像上生效
    #[test]
    fn wire_body_reasoning_replay_follows_profile() {
        let mut req = sample_request();
        req.messages[1].reasoning_content = None;
        let keep: serde_json::Value = serde_json::from_str(&wire_body(
            &req,
            "m",
            profile("zhipu"),
            &RequestCompat::default(),
        ))
        .unwrap();
        assert_eq!(
            keep["messages"][1]["reasoning_content"],
            serde_json::Value::Null
        );

        let pad: serde_json::Value = serde_json::from_str(&wire_body(
            &req,
            "m",
            profile("deepseek"),
            &RequestCompat::default(),
        ))
        .unwrap();
        assert_eq!(pad["messages"][1]["reasoning_content"], " ");
        assert_eq!(
            pad["messages"][0]["reasoning_content"],
            serde_json::Value::Null
        );

        req.messages[1].reasoning_content = Some("先读文件".into());
        let strip: serde_json::Value = serde_json::from_str(&wire_body(
            &req,
            "m",
            profile("openai"),
            &RequestCompat::default(),
        ))
        .unwrap();
        assert!(
            strip["messages"][1].get("reasoning_content").is_none(),
            "{strip}"
        );

        // 已知厂商不靠试错：现场学的 reasoning 状态对它不生效
        let forced_strip = RequestCompat {
            reasoning: ReasoningMode::Strip,
            ..RequestCompat::default()
        };
        assert!(wire_body(&req, "m", profile("zhipu"), &forced_strip)
            .contains(r#""reasoning_content":"先读文件""#));
    }

    /// 思考参数落在顶层（tools 之后、stream_options 之前；思考参数之间按键名排序，
    /// 顺序对上游无意义）；现场学的去掉项（开关 / 强度）叠加在画像之上
    #[test]
    fn wire_body_thinking_params_follow_profile() {
        let mut req = sample_request();
        req.thinking = ThinkingIntent::High;
        let body: serde_json::Value = serde_json::from_str(&wire_body(
            &req,
            "glm-5.4",
            profile("zhipu"),
            &RequestCompat::default(),
        ))
        .unwrap();
        assert_eq!(body["thinking"], serde_json::json!({"type": "enabled"}));
        assert_eq!(body["reasoning_effort"], "max");
        // 线上顺序看原始字符串（解析成对象后键是无序的）：思考参数在 tools 之后、
        // stream_options 之前
        let raw = wire_body(&req, "glm-5.4", profile("zhipu"), &RequestCompat::default());
        let at = |key: &str| {
            raw.find(key)
                .unwrap_or_else(|| panic!("{key} 不在请求体里：{raw}"))
        };
        assert!(at("\"tools\":") < at("\"reasoning_effort\":"));
        assert!(at("\"reasoning_effort\":") < at("\"thinking\":"));
        assert!(at("\"thinking\":") < at("\"stream_options\":"));

        // 强度被该模型拒收：只去强度，开关保留
        let no_effort = RequestCompat {
            send_effort: false,
            ..RequestCompat::default()
        };
        let body: serde_json::Value =
            serde_json::from_str(&wire_body(&req, "glm-5.4", profile("zhipu"), &no_effort))
                .unwrap();
        assert_eq!(body["thinking"], serde_json::json!({"type": "enabled"}));
        assert!(body.get("reasoning_effort").is_none());

        // 开关被拒收：去开关，强度保留
        let no_switch = RequestCompat {
            send_thinking: false,
            ..RequestCompat::default()
        };
        let body: serde_json::Value =
            serde_json::from_str(&wire_body(&req, "glm-5.4", profile("zhipu"), &no_switch))
                .unwrap();
        assert!(body.get("thinking").is_none());
        assert_eq!(body["reasoning_effort"], "max");

        // 不发任何思考参数的画像：四档都不出现
        for intent in [
            ThinkingIntent::Off,
            ThinkingIntent::Low,
            ThinkingIntent::Medium,
            ThinkingIntent::High,
        ] {
            req.thinking = intent;
            let body = wire_body(&req, "gpt-5", profile("openai"), &RequestCompat::default());
            for key in [
                "thinking",
                "reasoning_effort",
                "enable_thinking",
                "chat_template_kwargs",
            ] {
                assert!(
                    !body.contains(&format!("\"{key}\"")),
                    "{intent:?} 不应带 {key}：{body}"
                );
            }
        }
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
                thinking: ThinkingIntent::Off,
            },
            "m",
            profile(GENERIC_ID),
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
                thinking: ThinkingIntent::Off,
            },
            "m",
            profile(GENERIC_ID),
            &RequestCompat::default(),
        );
        assert!(
            body.contains(r#""reasoning_content":"先读文件""#),
            "body={body}"
        );
    }

    /// 工具名线上化（2026-12-16「k3.1-pro 报 function name is invalid」修复）：
    /// 带点的内部名（MCP 工具）出站时换成 `mcp__server__tool`，工具面与历史工具调用
    /// 一并映射；点号一个都不能漏给上游（严格校验的供应商会整份 400）
    #[test]
    fn wire_body_maps_dotted_tool_names() {
        let mut req = sample_request();
        req.tools = vec![ToolSpec {
            name: "mcp.corp.im_send".to_string(),
            description: "发消息".to_string(),
            input_schema: serde_json::json!({"type": "object"}),
        }];
        // 上一轮调过同一个工具：历史里的名字必须跟着映射，否则模型看到同一工具两个名字
        req.messages[1].tool_calls[0].name = "mcp.corp.im_send".to_string();
        let (body, names) =
            wire_body_with_names(&req, "m", profile("openai"), &RequestCompat::default());
        assert!(
            body.contains(r#""name":"mcp__corp__im_send""#),
            "工具定义与历史都应是出站名：{body}"
        );
        assert!(!body.contains("mcp.corp.im_send"), "点号名不得出站：{body}");
        // 内置工具名本就合法，一个字符都不动
        assert!(body.contains(r#""tool_call_id""#), "body={body}");
        assert_eq!(names.native_name("mcp__corp__im_send"), "mcp.corp.im_send");
        assert_eq!(names.wire_name("read_file"), "read_file");
    }
}
