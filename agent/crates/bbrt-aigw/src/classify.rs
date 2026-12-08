//! 模型调用错误分类（2026-12-06 模型直连）。
//!
//! 直连后上游五花八门：同一类故障各家的状态码与措辞都不同（密钥无效有的回 401、
//! 有的在 400 里写 invalid api key；余额不足散落在 402/403/404/400；有的网关把
//! 「未知参数」这种确定性错误包成 502）。这里把一次失败归到 [`ErrorKind`]，并给出
//! 「是否可重试」——会话层据此决定退避重发还是立即收口，前端据类别出标题与建议。
//!
//! 分类管线按优先级排序（参考 hermes-agent 的 error_classifier，含它踩过的坑）：
//! 1. 内容安全拦截（任意状态码——同一条请求重发只会得到同样结果）；
//! 2. HTTP 状态码细化（账单/限流措辞、模型不存在措辞）；
//! 3. 请求体参数校验先于「上下文超长」判断——`max_tokens` 既是参数名又是超长关键词；
//! 4. 5xx 里夹着参数校验措辞的不算服务端故障，不重试（否则一次坏请求变成重试风暴）；
//! 5. 泛化的 404 不算「模型不存在」——多半是 Base URL 填错，归「接口地址不对」。
//!
//! 认得出厂商时先查它的错误码表（`profile/` 各家文件；2026-12-07 供应商适配层）：
//! 同一个状态码各家含义不同（通义 429 既是限流也是欠费），码比状态码精确。
//!
//! 比 hermes 多做对的两点：证书校验失败单列且不重试（它被并进可重试的超时）；
//! 网络错误细分到连不上 / 超时 / 证书（它只显示一句 Connection error）。

use std::time::Duration;

use crate::profile::CodeRule;

/// 错误类别（线上的稳定标识：前端据此出标题与建议动作，不要随意改拼写）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorKind {
    /// 本地尚未配置供应商，或模型引用解析不到（8013）
    NotConfigured,
    /// 密钥无效或无权限（401；403 且无计费措辞）
    Auth,
    /// 额度或余额不足
    Billing,
    /// 请求过于频繁（429；402 带瞬时信号）
    RateLimit,
    /// 模型不存在或无权使用
    ModelNotFound,
    /// 内容被供应商安全策略拦截
    ContentBlocked,
    /// 上下文超长（8010）
    ContextOverflow,
    /// 请求被拒绝：未知参数等确定性错误（重发无效）
    BadRequest,
    /// 模型服务内部错误（500 / 502）
    ServerError,
    /// 模型服务繁忙 / 过载（503 / 529）
    Overloaded,
    /// 连不上模型服务（连接被拒、域名解析失败）
    ConnectFailed,
    /// 等待响应超时
    Timeout,
    /// TLS 证书校验失败
    Tls,
    /// 接口地址不对（返回了网页、泛化 404、非流式响应）
    BadEndpoint,
    /// 响应流中断（已出字后断流）
    StreamInterrupted,
    /// 协议 / 序列化错误
    Protocol,
    /// 归类不了的错误（按可重试处理）
    Unknown,
}

impl ErrorKind {
    /// 线上标识（错误事件 detail.reason；前端映射表的键）
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotConfigured => "not_configured",
            Self::Auth => "auth",
            Self::Billing => "billing",
            Self::RateLimit => "rate_limit",
            Self::ModelNotFound => "model_not_found",
            Self::ContentBlocked => "content_blocked",
            Self::ContextOverflow => "context_overflow",
            Self::BadRequest => "bad_request",
            Self::ServerError => "server_error",
            Self::Overloaded => "overloaded",
            Self::ConnectFailed => "connect_failed",
            Self::Timeout => "timeout",
            Self::Tls => "tls",
            Self::BadEndpoint => "bad_endpoint",
            Self::StreamInterrupted => "stream_interrupted",
            Self::Protocol => "protocol",
            Self::Unknown => "unknown",
        }
    }

    /// 类别的中文短语（错误卡标题；具体上游原文另附）
    pub fn label(self) -> &'static str {
        match self {
            Self::NotConfigured => "尚未配置模型供应商",
            Self::Auth => "密钥无效或无权限",
            Self::Billing => "额度或余额不足",
            Self::RateLimit => "请求过于频繁",
            Self::ModelNotFound => "模型不存在或无权使用",
            Self::ContentBlocked => "内容被供应商安全策略拦截",
            Self::ContextOverflow => "上下文超长",
            Self::BadRequest => "请求被模型服务拒绝",
            Self::ServerError => "模型服务出错",
            Self::Overloaded => "模型服务繁忙",
            Self::ConnectFailed => "连不上模型服务",
            Self::Timeout => "等待模型响应超时",
            Self::Tls => "证书校验失败",
            Self::BadEndpoint => "接口地址不对",
            Self::StreamInterrupted => "模型响应中断",
            Self::Protocol => "协议错误",
            Self::Unknown => "模型服务返回错误",
        }
    }

    /// 这类错误原样重发是否有机会成功。确定性错误（密钥、余额、参数、地址、证书）
    /// 一律 false——重发只会得到同样结果，直接收口并告诉用户去哪儿修。
    pub fn retryable(self) -> bool {
        !matches!(
            self,
            Self::NotConfigured
                | Self::Auth
                | Self::Billing
                | Self::ModelNotFound
                | Self::ContentBlocked
                | Self::ContextOverflow
                | Self::BadRequest
                | Self::Tls
                | Self::BadEndpoint
                | Self::Protocol
        )
    }
}

/// 一次模型调用的结构化错误（随错误事件上报给前端，也是重试裁决的依据）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassifiedError {
    pub kind: ErrorKind,
    /// HTTP 状态码；流中错误帧与本地错误没有
    pub http: Option<u16>,
    /// 上游错误体里的 code / type（原样，可能为空）
    pub upstream_code: String,
    /// 上游原文摘要（去标签、压单行、截断；本地错误为说明文字）
    pub upstream_message: String,
    /// 上游 Retry-After 头（秒）
    pub retry_after: Option<Duration>,
    /// 上游点名的请求参数（如 `thinking`、`max_tokens`）——请求体自适应的依据
    pub param: Option<String>,
    /// 是否可重试（按类别，流中错误帧另算）
    pub retryable: bool,
}

impl ClassifiedError {
    /// 本地产生的错误（没有上游原文）
    pub fn local(kind: ErrorKind, message: impl Into<String>) -> Self {
        let retryable = kind.retryable();
        Self {
            kind,
            http: None,
            upstream_code: String::new(),
            upstream_message: message.into(),
            retry_after: None,
            param: None,
            retryable,
        }
    }

    /// 上游返回了 HTTP 错误状态
    pub fn http(kind: ErrorKind, status: u16) -> Self {
        let retryable = kind.retryable();
        Self {
            kind,
            http: Some(status),
            upstream_code: String::new(),
            upstream_message: String::new(),
            retry_after: None,
            param: None,
            retryable,
        }
    }

    pub fn with_message(mut self, message: impl Into<String>) -> Self {
        self.upstream_message = message.into();
        self
    }

    pub fn with_code(mut self, code: impl Into<String>) -> Self {
        self.upstream_code = code.into();
        self
    }

    /// 错误是否出自「请求被服务端以 4xx 拒绝」（带图请求据此尝试视觉降级）
    pub fn is_client_rejection(&self) -> bool {
        matches!(self.http, Some(status) if (400..500).contains(&status))
    }
}

impl std::fmt::Display for ClassifiedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.kind.label())?;
        if let Some(status) = self.http {
            write!(f, "（HTTP {status}）")?;
        }
        if let Some(param) = &self.param {
            write!(f, "：参数 {param} 不被支持")?;
        }
        if !self.upstream_message.is_empty() {
            write!(f, "：{}", self.upstream_message)?;
        }
        Ok(())
    }
}

// ── 模式表（匹配前统一转小写；含中文报错）──────────────────────────────────

/// 余额或额度耗尽（不是瞬时限流）
const BILLING_PATTERNS: &[&str] = &[
    "insufficient credits",
    "insufficient_quota",
    "insufficient balance",
    "credit balance",
    "credits exhausted",
    "exhausted your credits",
    "no usable credits",
    "top up your credits",
    "payment required",
    "billing hard limit",
    "exceeded your current quota",
    "account is deactivated",
    "plan does not include",
    "out of funds",
    "run out of funds",
    "balance_depleted",
    "model_not_supported_on_free_tier",
    "not available on the free tier",
    "余额不足",
    "欠费",
    "额度已用完",
    "资源包已用完",
    "调用次数已达上限",
    "账户已被锁定",
];

/// 限流（瞬时，会自行恢复）
const RATE_LIMIT_PATTERNS: &[&str] = &[
    "rate limit",
    "rate_limit",
    "too many requests",
    "throttled",
    "requests per minute",
    "tokens per minute",
    "requests per day",
    "try again in",
    "please retry after",
    "resource_exhausted",
    "rate increased too quickly",
    "请求过于频繁",
    "频率超限",
    "频率过高",
    "速率超限",
    "并发数超限",
    "并发数过高",
    "请求过多",
];

/// 用量限制（可能是瞬时限流，也可能是额度耗尽——需结合瞬时信号词消歧）
const USAGE_LIMIT_PATTERNS: &[&str] = &[
    "usage limit",
    "quota",
    "limit exceeded",
    "key limit exceeded",
];

/// 用量限制是「周期性配额」的信号词（等一等会恢复）
const USAGE_LIMIT_TRANSIENT_SIGNALS: &[&str] = &[
    "try again",
    "retry",
    "resets at",
    "reset in",
    "wait",
    "requests remaining",
    "periodic",
    "window",
];

/// 上下文超长（不含 `max_tokens`——它同时是参数名，见下）
const CONTEXT_OVERFLOW_PATTERNS: &[&str] = &[
    "context length",
    "context size",
    "maximum context",
    "token limit",
    "too many tokens",
    "reduce the length",
    "exceeds the limit",
    "context window",
    "prompt is too long",
    "prompt exceeds max length",
    "maximum number of tokens",
    "exceeds the max_model_len",
    "max_model_len",
    "prompt length",
    "input is too long",
    "maximum model length",
    "context length exceeded",
    "truncating input",
    "超过最大长度",
    "上下文长度",
    "超出上下文",
    "上下文过长",
    "输入内容超长",
    "输入过长",
    "内容过长",
];

/// 模型不存在
const MODEL_NOT_FOUND_PATTERNS: &[&str] = &[
    "is not a valid model",
    "invalid model",
    "model not found",
    "model_not_found",
    "does not exist",
    "no such model",
    "unknown model",
    "unsupported model",
    "模型不存在",
    "无效的模型",
    "不支持的模型",
];

/// 请求体参数校验——请求本身有毛病，每次重发都得到同样的拒绝
const REQUEST_VALIDATION_PATTERNS: &[&str] = &[
    "unknown parameter",
    "unsupported parameter",
    "unrecognized request argument",
    "unknown_parameter",
    "unsupported_parameter",
    "unsupported request argument",
    "extra inputs are not permitted",
    "not supported with this model",
];

/// 内容安全拦截（措辞刻意收窄，避免与「usage policies exceeded」之类的计费文案撞车）
const CONTENT_BLOCKED_PATTERNS: &[&str] = &[
    "violates our usage policies",
    "violates openai's usage policies",
    "your request was flagged by",
    "prompt was flagged by our safety",
    "content_filter",
    "responsibleaipolicyviolation",
    "不安全或敏感",
    "敏感内容",
    "内容安全",
];

/// 鉴权失败（流中错误帧与 400 里写「invalid api key」的供应商都会用到）
const AUTH_PATTERNS: &[&str] = &[
    "invalid api key",
    "invalid_api_key",
    "incorrect api key",
    "unauthorized",
    "authentication",
    "令牌无效",
    "无效的令牌",
    "鉴权失败",
    "认证失败",
    "身份验证失败",
];

/// 服务过载（瞬时，会自行恢复）
const OVERLOADED_PATTERNS: &[&str] = &["overloaded", "服务繁忙"];

/// 服务内部错误（瞬时，可能持续一阵）
const SERVER_ERROR_PATTERNS: &[&str] = &["server error", "internal error", "服务内部错误"];

/// 等待超时
const TIMEOUT_PATTERNS: &[&str] = &["timeout", "timed out", "超时"];

fn hits(text: &str, patterns: &[&str]) -> bool {
    patterns.iter().any(|p| text.contains(p))
}

/// 通用纠偏码表：**没有画像可依、或措辞判不出来时才用**。各家数字码空间独立、含义
/// 可能撞车，所以只收录文档公开、含义稳定的码——智谱 bigmodel 的数字码与 OpenAI
/// 官方的字符串码。认得出厂商时以画像自带的码表为准（`profile/` 各家文件）：那张表
/// 先于措辞与状态码；这张表只在「措辞/状态码判成限流、过载、服务端错误、未知，码
/// 却说是确定性错误」时用来纠偏（「已达上限，请稍后重试」撞上日配额码——重试只会
/// 白等）。
const GENERIC_CODES: &[(&str, ErrorKind, bool)] = &[
    ("1000", ErrorKind::Auth, false),
    ("1001", ErrorKind::Auth, false),
    ("1002", ErrorKind::Auth, false),
    ("1003", ErrorKind::Auth, false),
    ("1004", ErrorKind::Auth, false),
    ("1112", ErrorKind::Billing, false),
    ("1113", ErrorKind::Billing, false),
    ("1211", ErrorKind::ModelNotFound, false),
    ("1261", ErrorKind::ContextOverflow, false),
    ("1301", ErrorKind::ContentBlocked, false),
    ("1302", ErrorKind::RateLimit, true),
    ("1303", ErrorKind::RateLimit, true),
    ("1304", ErrorKind::Billing, false),
    ("1305", ErrorKind::RateLimit, true),
    ("invalid_api_key", ErrorKind::Auth, false),
    ("insufficient_quota", ErrorKind::Billing, false),
    ("model_not_found", ErrorKind::ModelNotFound, false),
    ("context_length_exceeded", ErrorKind::ContextOverflow, false),
    ("content_filter", ErrorKind::ContentBlocked, false),
    ("rate_limit_exceeded", ErrorKind::RateLimit, true),
    ("overloaded_error", ErrorKind::Overloaded, true),
];

fn generic_code(code: &str) -> Option<(ErrorKind, bool)> {
    let code = code.trim();
    if code.is_empty() {
        return None;
    }
    GENERIC_CODES
        .iter()
        .find(|(known, _, _)| *known == code)
        .map(|(_, kind, retryable)| (*kind, *retryable))
}

/// 画像码表查码（码值大小写不敏感：字符串码各家大小写写法不一）
pub(crate) fn rule_for_code<'a>(codes: &'a [CodeRule], code: &str) -> Option<&'a CodeRule> {
    let code = code.trim();
    if code.is_empty() {
        return None;
    }
    codes
        .iter()
        .find(|rule| rule.code.eq_ignore_ascii_case(code))
}

/// 纠偏：判成「可重试」的类别，通用码表却说是确定性错误 → 信码
fn correct_by_code(kind: ErrorKind, retryable: bool, code: &str) -> (ErrorKind, bool) {
    if let Some((code_kind, _)) = generic_code(code) {
        if !code_kind.retryable()
            && matches!(
                kind,
                ErrorKind::RateLimit
                    | ErrorKind::Overloaded
                    | ErrorKind::ServerError
                    | ErrorKind::Unknown
            )
        {
            return (code_kind, false);
        }
    }
    (kind, retryable)
}
/// 取错误载荷里的 code / type。有的服务端把 HTTP 状态当 code 填（"400"），对分类
/// 没有信息量，丢弃。
fn code_of(v: &serde_json::Value) -> String {
    scalar_code(v.get("code").or_else(|| v.get("type")))
}

fn scalar_code(v: Option<&serde_json::Value>) -> String {
    let raw = match v {
        Some(serde_json::Value::String(s)) => s.trim().to_string(),
        Some(serde_json::Value::Number(n)) => n.to_string(),
        _ => String::new(),
    };
    if raw == "400" {
        String::new()
    } else {
        raw
    }
}

/// 上游错误体解析结果
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct UpstreamError {
    pub code: String,
    pub message: String,
    /// 上游点名的请求参数（OpenAI 形态的 `error.param`；多数厂商不带）
    pub param: Option<String>,
    /// 响应体是一个完整的 chat completion 对象（接口没按流式返回）
    pub non_stream: bool,
}

/// 解析上游错误体。兼容常见形态：
/// - `{"error":{"message":"…","type":"…","code":"…","param":"…"}}`（OpenAI 风格，
///   code 可为数字或串，param 可缺）
/// - `{"error":"…"}`（字符串）
/// - `{"code":…,"message":"…"}`（扁平；部分服务端流中错误帧）
/// - 网页 / 纯文本：取去标签后的前 200 字
pub(crate) fn parse_upstream_error(body: &str) -> UpstreamError {
    let trimmed = body.trim();
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) {
        let mut out = UpstreamError::default();
        if value.get("choices").is_some() {
            out.non_stream = true;
        }
        let param_of = |obj: &serde_json::Map<String, serde_json::Value>| {
            obj.get("param")
                .and_then(|p| p.as_str())
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_string)
        };
        match value.get("error") {
            Some(serde_json::Value::Object(err)) => {
                out.code = scalar_code(err.get("code").or_else(|| err.get("type")));
                out.param = param_of(err);
                if let Some(serde_json::Value::String(m)) = err.get("message") {
                    out.message = m.trim().to_string();
                }
            }
            Some(serde_json::Value::String(s)) => out.message = s.trim().to_string(),
            _ => {
                out.code = code_of(&value);
                if let Some(obj) = value.as_object() {
                    out.param = param_of(obj);
                }
                if let Some(serde_json::Value::String(m)) = value.get("message") {
                    out.message = m.trim().to_string();
                }
            }
        }
        if out.message.is_empty() && !out.non_stream {
            out.message = summarize_plain_text(trimmed);
        }
        return out;
    }
    UpstreamError {
        code: String::new(),
        message: summarize_plain_text(trimmed),
        param: None,
        non_stream: false,
    }
}
/// 去网页标签、压成单行、截断——错误卡与日志里给人看的原文摘要
pub(crate) fn summarize_plain_text(raw: &str) -> String {
    let mut text = String::with_capacity(raw.len().min(600));
    let mut in_tag = false;
    for ch in raw.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => text.push(ch),
            _ => {}
        }
    }
    let collapsed: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    for (i, ch) in collapsed.chars().enumerate() {
        if i >= 300 {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

/// 从参数校验类报错里取出被点名的参数名（`Unsupported parameter: 'max_tokens' …`）。
fn extract_param(text: &str) -> Option<String> {
    for phrase in REQUEST_VALIDATION_PATTERNS {
        if let Some(at) = text.find(phrase) {
            let rest = &text[at + phrase.len()..];
            let window: String = rest.chars().take(80).collect();
            // 引号里的名字优先
            for quote in ['\'', '"', '`'] {
                if let Some(open) = window.find(quote) {
                    if let Some(close) = window[open + 1..].find(quote) {
                        let name = &window[open + 1..open + 1 + close];
                        if !name.trim().is_empty() {
                            return Some(name.trim().to_string());
                        }
                    }
                }
            }
            // 否则取短语后第一个标识符形态的词
            let candidate: String = window
                .trim_start_matches([' ', ':', '‘', '“'])
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '.')
                .collect();
            if !candidate.is_empty() && candidate != "parameter" {
                return Some(candidate);
            }
        }
    }
    None
}

/// 状态码分类（不认厂商时的口径；见 [`classify_http_status_for`]）。
#[cfg(test)]
pub fn classify_http_status(
    status: u16,
    body: &str,
    retry_after: Option<Duration>,
) -> ClassifiedError {
    classify_http_status_for(status, body, retry_after, &[])
}

/// 状态码分类（响应头已到的 HTTP 错误）。`body` 是错误体原文，`retry_after` 取自
/// 同名响应头，`codes` 是这家供应商画像的错误码表。
///
/// 顺序：
/// 1. **画像码表命中 → 信码**——通义用 429 同时表示限流与欠费，只看状态码会把欠费
///    当限流重试五次；
/// 2. 内容安全拦截（先于状态码，防被降格成普通参数错误）；
/// 3. 状态码管线；
/// 4. 纠偏：判成限流 / 过载 / 服务端错误，通用码表却说是确定性错误 → 信码。
pub fn classify_http_status_for(
    status: u16,
    body: &str,
    retry_after: Option<Duration>,
    codes: &[CodeRule],
) -> ClassifiedError {
    let upstream = parse_upstream_error(body);
    let text = format!("{} {}", upstream.message, upstream.code).to_lowercase();
    let text_param = extract_param(&text);
    let build = |kind: ErrorKind, retryable: bool, param: Option<String>| ClassifiedError {
        kind,
        http: Some(status),
        upstream_code: upstream.code.clone(),
        upstream_message: upstream.message.clone(),
        retry_after,
        param,
        retryable,
    };

    // 1. 画像码表
    if !(200..300).contains(&status) {
        if let Some(rule) = rule_for_code(codes, &upstream.code) {
            let param = rule
                .param
                .map(str::to_string)
                .or_else(|| upstream.param.clone())
                .or_else(|| text_param.clone());
            return build(rule.kind, rule.retryable, param);
        }
    }

    // 2. 内容安全拦截：同一条请求重发结果不变
    if hits(&text, CONTENT_BLOCKED_PATTERNS) {
        return build(ErrorKind::ContentBlocked, false, None);
    }

    // 2xx 走到这里只可能是「接口没按流式返回」
    if (200..300).contains(&status) {
        return build(ErrorKind::BadEndpoint, false, None);
    }

    let (kind, retryable) = match status {
        401 => (ErrorKind::Auth, false),
        403 => {
            if hits(&text, BILLING_PATTERNS) {
                (ErrorKind::Billing, false)
            } else {
                (ErrorKind::Auth, false)
            }
        }
        402 => {
            // 有的 402 是伪装成付费错误的周期性配额：「usage limit, try again in 5 minutes」
            if hits(&text, USAGE_LIMIT_PATTERNS) && hits(&text, USAGE_LIMIT_TRANSIENT_SIGNALS) {
                (ErrorKind::RateLimit, true)
            } else {
                (ErrorKind::Billing, false)
            }
        }
        404 => {
            if hits(&text, BILLING_PATTERNS) {
                (ErrorKind::Billing, false)
            } else if hits(&text, MODEL_NOT_FOUND_PATTERNS) {
                (ErrorKind::ModelNotFound, false)
            } else {
                // 泛化 404：多半是 Base URL 填错（本地推理服务少写 /v1 最常见），
                // 不是「模型不存在」——按后者处理会误导用户去改模型名
                (ErrorKind::BadEndpoint, false)
            }
        }
        413 => (ErrorKind::ContextOverflow, false),
        429 => (ErrorKind::RateLimit, true),
        400 if text_param.is_some() || hits(&text, REQUEST_VALIDATION_PATTERNS) => {
            // 参数校验先于上下文超长：`Unsupported parameter: 'max_tokens'` 里含
            // max_tokens 这个超长关键词，顺序反了就会被判成上下文问题
            (ErrorKind::BadRequest, false)
        }
        400 => {
            if hits(&text, CONTEXT_OVERFLOW_PATTERNS) {
                (ErrorKind::ContextOverflow, false)
            } else if hits(&text, MODEL_NOT_FOUND_PATTERNS) {
                (ErrorKind::ModelNotFound, false)
            }
            // 计费措辞先于限流：「今日调用次数已达上限，请稍后重试」明天才恢复，
            // 当成瞬时限流去重试只会白等
            else if hits(&text, BILLING_PATTERNS) {
                (ErrorKind::Billing, false)
            } else if hits(&text, RATE_LIMIT_PATTERNS) {
                (ErrorKind::RateLimit, true)
            } else {
                (ErrorKind::BadRequest, false)
            }
        }
        500 | 502 => {
            // 有的网关用 5xx 返回参数校验错误——确定性错误，按服务端故障重试会造成风暴
            if text_param.is_some() || hits(&text, REQUEST_VALIDATION_PATTERNS) {
                (ErrorKind::BadRequest, false)
            } else {
                (ErrorKind::ServerError, true)
            }
        }
        503 | 529 => (ErrorKind::Overloaded, true),
        // 重定向：我们不跟随——接口地址指向了别处（常见于少写/多写路径段），
        // 原样重发只会再吃一次重定向
        300..=399 => (ErrorKind::BadEndpoint, false),
        // 服务端等我方请求体超时：瞬时，重发有机会
        408 => (ErrorKind::Timeout, true),
        // 该地址不支持 POST / 不收 JSON：多半是 Base URL 指错了接口
        405 | 415 => (ErrorKind::BadEndpoint, false),
        other if (400..500).contains(&other) => (ErrorKind::BadRequest, false),
        _ => (ErrorKind::ServerError, true),
    };

    // 4. 纠偏 + 错误体点名的参数（只在「请求被拒」类上带：其余类别里 param 只是
    // 附带信息，带出去会被读成「这个参数不被支持」）
    let (kind, retryable) = correct_by_code(kind, retryable, &upstream.code);
    let param = match kind {
        ErrorKind::BadRequest => upstream.param.clone().or(text_param),
        _ => text_param,
    };
    build(kind, retryable, param)
}

/// 2xx 但响应不是事件流时的分类（不认厂商时的口径；见 [`classify_non_sse_200_for`]）。
#[cfg(test)]
pub(crate) fn classify_non_sse_200(body: &str) -> ClassifiedError {
    classify_non_sse_200_for(body, &[])
}

/// 2xx 但响应不是事件流时的分类（接口地址不对的三种形态）。`body` 是响应体前若干
/// 字节：完整回复对象=接口没按流式返回；包着 error 的 200=上游把失败装成功状态；
/// 其余（网页等）=地址指向了非模型接口。
pub(crate) fn classify_non_sse_200_for(body: &str, codes: &[CodeRule]) -> ClassifiedError {
    let parsed = parse_upstream_error(body);
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(body.trim()) {
        if value.get("choices").is_some() {
            return ClassifiedError::local(
                ErrorKind::BadEndpoint,
                "接口没有按流式返回（收到的是完整的回复对象）",
            );
        }
        if value.get("error").is_some() {
            return classify_stream_error_for(&parsed.code, &parsed.message, codes);
        }
    }
    ClassifiedError::local(
        ErrorKind::BadEndpoint,
        "接口返回了网页或其它内容，不是模型响应——Base URL 可能填错（OpenAI 兼容地址通常以 /v1 结尾）",
    )
}

/// 流中错误帧分类（不认厂商时的口径；见 [`classify_stream_error_for`]）。
#[cfg(test)]
pub fn classify_stream_error(code: &str, message: &str) -> ClassifiedError {
    classify_stream_error_for(code, message, &[])
}

/// 流中错误帧分类（发生在 200 响应内，没有状态码可依）：先查画像码表（已知厂商
/// 的码语义精确），再看措辞，措辞归不了类再看通用码表。
pub fn classify_stream_error_for(code: &str, message: &str, codes: &[CodeRule]) -> ClassifiedError {
    let trimmed = code.trim();
    let base = ClassifiedError {
        kind: ErrorKind::Unknown,
        http: None,
        upstream_code: trimmed.to_string(),
        upstream_message: summarize_plain_text(message),
        retry_after: None,
        param: None,
        retryable: true,
    };
    // 画像码表命中：信码
    if let Some(rule) = rule_for_code(codes, trimmed) {
        return ClassifiedError {
            kind: rule.kind,
            retryable: rule.retryable,
            param: rule.param.map(str::to_string),
            ..base
        };
    }
    let text = format!("{message} {code}").to_lowercase();
    let overloaded = hits(&text, OVERLOADED_PATTERNS);
    let wording = if hits(&text, CONTENT_BLOCKED_PATTERNS) {
        Some(ErrorKind::ContentBlocked)
    } else if hits(&text, BILLING_PATTERNS) {
        Some(ErrorKind::Billing)
    } else if hits(&text, AUTH_PATTERNS) {
        Some(ErrorKind::Auth)
    } else if hits(&text, MODEL_NOT_FOUND_PATTERNS) {
        Some(ErrorKind::ModelNotFound)
    } else if hits(&text, CONTEXT_OVERFLOW_PATTERNS) {
        Some(ErrorKind::ContextOverflow)
    } else if hits(&text, TIMEOUT_PATTERNS) {
        Some(ErrorKind::Timeout)
    } else if overloaded {
        Some(ErrorKind::Overloaded)
    } else if hits(&text, SERVER_ERROR_PATTERNS) {
        Some(ErrorKind::ServerError)
    } else if hits(&text, RATE_LIMIT_PATTERNS)
        || (hits(&text, USAGE_LIMIT_PATTERNS) && hits(&text, USAGE_LIMIT_TRANSIENT_SIGNALS))
    {
        Some(ErrorKind::RateLimit)
    } else {
        None
    };
    let by_code = generic_code(code.trim());
    let mut kind = wording
        .or_else(|| by_code.map(|(k, _)| k))
        .unwrap_or(ErrorKind::Unknown);
    let mut retryable = match kind {
        ErrorKind::RateLimit
        | ErrorKind::Overloaded
        | ErrorKind::Timeout
        | ErrorKind::ServerError => true,
        // 归类不了的按可重试处理（宁可多试一次，不把偶发故障判死）
        ErrorKind::Unknown => true,
        _ => false,
    };
    // 措辞说「限流/过载」或归不了类、码却说是确定性错误（「已达上限，请稍后重试」
    // 撞上日配额码）：信码——码的语义比一句客套话精确
    if let Some((code_kind, _)) = by_code {
        if !code_kind.retryable()
            && matches!(
                kind,
                ErrorKind::RateLimit | ErrorKind::Overloaded | ErrorKind::Unknown
            )
        {
            kind = code_kind;
            retryable = false;
        }
    }
    ClassifiedError {
        kind,
        retryable,
        ..base
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn classify(status: u16, body: &str) -> ClassifiedError {
        classify_http_status(status, body, None)
    }

    #[test]
    fn auth_401() {
        let c = classify(
            401,
            r#"{"error":{"message":"Incorrect API key provided: sk-abc","type":"invalid_request_error","code":"invalid_api_key"}}"#,
        );
        assert_eq!(c.kind, ErrorKind::Auth);
        assert!(!c.retryable);
        assert_eq!(c.upstream_code, "invalid_api_key");
        assert!(c.upstream_message.starts_with("Incorrect API key"));
        assert!(c.to_string().contains("密钥无效或无权限"));
        assert!(c.to_string().contains("HTTP 401"));
    }

    #[test]
    fn billing_disambiguation() {
        assert_eq!(
            classify(
                402,
                r#"{"error":{"message":"Insufficient credits","code":"insufficient_credits"}}"#
            )
            .kind,
            ErrorKind::Billing
        );
        assert_eq!(classify(403, r#"{"error":{"message":"You exceeded your current quota","code":"insufficient_quota"}}"#).kind, ErrorKind::Billing);
        // 伪装成付费错误的周期性配额
        assert_eq!(
            classify(
                402,
                r#"{"error":{"message":"usage limit reached, try again in 5 minutes"}}"#
            )
            .kind,
            ErrorKind::RateLimit
        );
        assert_eq!(classify(429, "{}").kind, ErrorKind::RateLimit);
        assert!(classify(429, "{}").retryable);
    }

    #[test]
    fn model_not_found_vs_generic_404() {
        assert_eq!(classify(404, r#"{"error":{"message":"The model `gpt-x` does not exist","code":"model_not_found"}}"#).kind, ErrorKind::ModelNotFound);
        // 泛化 404（Base URL 填错）不能报成模型不存在
        let c = classify(404, "404 page not found");
        assert_eq!(c.kind, ErrorKind::BadEndpoint);
        assert_eq!(
            classify(
                404,
                "<!DOCTYPE html><html><head><title>new-api</title></head><body>app</body></html>"
            )
            .kind,
            ErrorKind::BadEndpoint
        );
        // 网页原文给出去标签后的摘要
        assert!(!c.upstream_message.is_empty());
    }

    #[test]
    fn param_validation_beats_context_overflow() {
        // max_tokens 既是参数名又是超长关键词：先判参数错误
        let c = classify(
            400,
            r#"{"error":{"message":"Unsupported parameter: 'max_tokens' is not supported with this model. Use 'max_completion_tokens' instead.","type":"invalid_request_error"}}"#,
        );
        assert_eq!(c.kind, ErrorKind::BadRequest);
        assert_eq!(c.param.as_deref(), Some("max_tokens"));
        assert!(!c.retryable);
        assert_eq!(classify(400, r#"{"error":{"message":"This model's maximum context length is 128000 tokens","code":"context_length_exceeded"}}"#).kind, ErrorKind::ContextOverflow);
        assert_eq!(classify(413, "{}").kind, ErrorKind::ContextOverflow);
    }

    #[test]
    fn gateway_5xx_with_validation_wording_is_not_retried() {
        let c = classify(
            502,
            r#"{"error":{"message":"unknown parameter: thinking"}}"#,
        );
        assert_eq!(c.kind, ErrorKind::BadRequest);
        assert!(!c.retryable);
        assert_eq!(
            classify(500, r#"{"error":{"message":"internal server error"}}"#).kind,
            ErrorKind::ServerError
        );
        assert_eq!(classify(503, "{}").kind, ErrorKind::Overloaded);
    }

    #[test]
    fn content_blocked_wins_over_status() {
        let c = classify(
            400,
            r#"{"error":{"message":"Your request was flagged by our safety system.","code":"content_filter"}}"#,
        );
        assert_eq!(c.kind, ErrorKind::ContentBlocked);
        assert!(!c.retryable);
    }

    #[test]
    fn chinese_wording() {
        assert_eq!(
            classify(
                400,
                r#"{"error":{"code":"1113","message":"余额不足，请充值"}}"#
            )
            .kind,
            ErrorKind::Billing
        );
        assert_eq!(
            classify(
                429,
                r#"{"error":{"code":"1302","message":"您当前使用该 API 的并发数过高"}}"#
            )
            .kind,
            ErrorKind::RateLimit
        );
        assert_eq!(
            classify(
                400,
                r#"{"error":{"code":"1211","message":"模型不存在，请检查模型代码"}}"#
            )
            .kind,
            ErrorKind::ModelNotFound
        );
        assert_eq!(classify(400, r#"{"error":{"code":"1301","message":"系统检测到输入或生成内容可能包含不安全或敏感内容"}}"#).kind, ErrorKind::ContentBlocked);
        assert_eq!(
            classify(
                401,
                r#"{"error":{"code":"1000","message":"身份验证失败,请确保您的令牌有效"}}"#
            )
            .kind,
            ErrorKind::Auth
        );
    }

    #[test]
    fn non_stream_2xx_is_bad_endpoint() {
        let c = classify(
            200,
            r#"{"choices":[{"message":{"role":"assistant","content":"hi"}}]}"#,
        );
        assert_eq!(c.kind, ErrorKind::BadEndpoint);
    }

    /// 重定向不跟随、不重试：归「接口地址不对」而不是服务端错误
    #[test]
    fn redirect_is_bad_endpoint_not_retryable() {
        let c = classify(302, "");
        assert_eq!(c.kind, ErrorKind::BadEndpoint);
        assert!(!c.retryable);
    }

    /// 其余 4xx 细分：408 瞬时可重试；405/415 指示地址不对；别的才是「请求被拒」
    #[test]
    fn remaining_4xx_split() {
        let c = classify(408, "{}");
        assert_eq!(c.kind, ErrorKind::Timeout);
        assert!(c.retryable);
        assert_eq!(
            classify(405, "Method Not Allowed").kind,
            ErrorKind::BadEndpoint
        );
        assert_eq!(classify(415, "{}").kind, ErrorKind::BadEndpoint);
        let c = classify(422, r#"{"error":{"message":"unprocessable"}} "#);
        assert_eq!(c.kind, ErrorKind::BadRequest);
        assert!(!c.retryable);
        // 500 以上兜底仍是服务端错误
        assert_eq!(classify(507, "{}").kind, ErrorKind::ServerError);
    }

    /// 2xx 但响应不是事件流：完整回复对象（接口没按流式返回）、包着 error 的 200、
    /// 网页——都归「接口地址不对」，并区分说明
    #[test]
    fn non_sse_200_body_classification() {
        let completion = classify_non_sse_200(
            r#"{"id":"x","choices":[{"message":{"role":"assistant","content":"hi"}}]}"#,
        );
        assert_eq!(completion.kind, ErrorKind::BadEndpoint);
        assert!(
            completion.upstream_message.contains("流式"),
            "{}",
            completion.upstream_message
        );

        let wrapped =
            classify_non_sse_200(r#"{"error":{"code":"1113","message":"余额不足，请充值"}}"#);
        assert_eq!(wrapped.kind, ErrorKind::Billing);

        let page = classify_non_sse_200("<!DOCTYPE html><html><body>new-api</body></html>");
        assert_eq!(page.kind, ErrorKind::BadEndpoint);
        assert!(
            page.upstream_message.contains("Base URL"),
            "{}",
            page.upstream_message
        );
    }

    #[test]
    fn retry_after_carried() {
        let c = classify_http_status(429, "{}", Some(Duration::from_secs(7)));
        assert_eq!(c.retry_after, Some(Duration::from_secs(7)));
    }

    #[test]
    fn stream_error_frame_classification() {
        assert_eq!(
            classify_stream_error("1305", "您当前使用该 API 的频率过高").kind,
            ErrorKind::RateLimit
        );
        assert_eq!(
            classify_stream_error("", "Rate limit reached for requests").kind,
            ErrorKind::RateLimit
        );
        assert_eq!(
            classify_stream_error("1301", "系统检测到输入或生成内容可能包含不安全或敏感内容").kind,
            ErrorKind::ContentBlocked
        );
        assert!(
            !classify_stream_error("", "系统检测到输入或生成内容可能包含不安全或敏感内容")
                .retryable
        );
        assert_eq!(
            classify_stream_error("1002", "授权验证失败").kind,
            ErrorKind::Auth
        );
        let unknown = classify_stream_error("", "something went wrong");
        assert_eq!(unknown.kind, ErrorKind::Unknown);
        assert!(unknown.retryable, "归类不了的按可重试处理");
    }

    /// 错误码是措辞判不出来时的补充；措辞像限流而码是确定性错误时信码
    #[test]
    fn stream_error_code_fills_in_and_overrides() {
        // 措辞归不了类 → 看码
        let c = classify_stream_error("1261", "");
        assert_eq!(c.kind, ErrorKind::ContextOverflow);
        assert!(!c.retryable);
        assert_eq!(
            classify_stream_error("", "internal server error").kind,
            ErrorKind::ServerError
        );

        // 措辞只像限流、码是日配额（明天才恢复）：信码，不当瞬时限流去重试
        let c = classify_stream_error("1304", "请求过于频繁");
        assert_eq!(c.kind, ErrorKind::Billing);
        assert!(!c.retryable);

        // 码不认识的，措辞照常生效
        assert_eq!(
            classify_stream_error("9999", "请求过于频繁").kind,
            ErrorKind::RateLimit
        );
    }

    /// 计费措辞先于限流：带「请稍后重试」的日配额错误不会被当成瞬时限流
    #[test]
    fn daily_quota_is_billing_not_rate_limit() {
        let c = classify(
            400,
            r#"{"error":{"code":"1304","message":"该 API 今日调用次数已达上限，请稍后重试"}}"#,
        );
        assert_eq!(c.kind, ErrorKind::Billing);
        assert!(!c.retryable);
    }

    #[test]
    fn error_body_shapes() {
        assert_eq!(parse_upstream_error(r#"{"error":"boom"}"#).message, "boom");
        assert_eq!(
            parse_upstream_error(r#"{"code":"1301","message":"不安全"}"#).code,
            "1301"
        );
        // HTTP 状态被当 code 填时丢弃
        assert_eq!(
            parse_upstream_error(r#"{"error":{"code":400,"message":"bad"}}"#).code,
            ""
        );
        assert_eq!(
            parse_upstream_error("<html><body>Not Found</body></html>").message,
            "Not Found"
        );
        let long = "x".repeat(1000);
        assert!(parse_upstream_error(&long).message.ends_with('…'));
    }

    #[test]
    fn kind_wire_names_stable() {
        // 前端映射表按这些拼写取文案与按钮——改拼写等于改协议
        assert_eq!(ErrorKind::NotConfigured.as_str(), "not_configured");
        assert_eq!(ErrorKind::BadEndpoint.as_str(), "bad_endpoint");
        assert_eq!(ErrorKind::StreamInterrupted.as_str(), "stream_interrupted");
    }

    /// HTTP 状态码路径按画像码表归类：同一个状态码在各家含义不同时信码。
    /// 错误体用 2026-12-08 用无效密钥打各家属实拿到的原文（鉴权类）与官方错误码页
    /// 的码值（限流 / 欠费 / 超长）。
    #[test]
    fn http_status_follows_profile_code_table() {
        let table = |id: &str| crate::profile::by_id(id).unwrap().error_codes;
        let with = |status: u16, id: &str, body: &str| {
            classify_http_status_for(status, body, None, table(id))
        };

        // 通义用 429 同时表示限流与欠费：只看状态码会把欠费当限流重试
        let arrears = r#"{"error":{"code":"Arrearage","message":"Arrearage. Access denied, please make sure you have enough balance."}}"#;
        assert_eq!(classify(429, arrears).kind, ErrorKind::RateLimit);
        assert!(classify(429, arrears).retryable);
        let c = with(429, "qwen", arrears);
        assert_eq!(c.kind, ErrorKind::Billing);
        assert!(!c.retryable);
        assert_eq!(c.upstream_code, "Arrearage");
        let c = with(
            429,
            "qwen",
            r#"{"error":{"code":"Throttling.RateQuota","message":"Requests rate-limit exceeded, please retry later."}}"#,
        );
        assert_eq!(c.kind, ErrorKind::RateLimit);
        assert!(c.retryable);

        // 智谱：1113 欠费同样是 HTTP 429；1302 才是限流；1261 是超长
        let c = with(
            429,
            "zhipu",
            r#"{"error":{"code":"1113","message":"您的账户已欠费，请充值后重试。"}}"#,
        );
        assert_eq!(c.kind, ErrorKind::Billing);
        assert!(!c.retryable);
        let c = with(
            429,
            "zhipu",
            r#"{"error":{"code":"1302","message":"您当前使用该 API 的并发数过高。"}}"#,
        );
        assert_eq!(c.kind, ErrorKind::RateLimit);
        assert!(c.retryable);
        assert_eq!(
            with(
                400,
                "zhipu",
                r#"{"error":{"code":"1261","message":"输入内容超长。"}}"#
            )
            .kind,
            ErrorKind::ContextOverflow
        );

        // 鉴权类·各家无效密钥的实测原文
        let c = with(
            401,
            "zhipu",
            r#"{"error":{"code":"401","message":"令牌已过期或验证不正确"}}"#,
        );
        assert_eq!((c.kind, c.retryable), (ErrorKind::Auth, false));
        assert_eq!(c.upstream_code, "401");
        // 硅基流动：扁平错误体、码是数字；状态码被中间层改写时码表仍能定类
        let sf = r#"{"code":30014,"data":null,"message":"Token is invalid."}"#;
        let c = with(401, "siliconflow", sf);
        assert_eq!(
            (c.kind, c.retryable, c.upstream_code.as_str()),
            (ErrorKind::Auth, false, "30014")
        );
        let c = with(500, "siliconflow", sf);
        assert_eq!((c.kind, c.retryable), (ErrorKind::Auth, false));
        assert_eq!(classify(500, sf).kind, ErrorKind::ServerError);
        // Kimi：只有 type 没有 code
        let c = with(
            401,
            "kimi",
            r#"{"error":{"message":"Invalid Authentication","type":"invalid_authentication_error"}}"#,
        );
        assert_eq!((c.kind, c.retryable), (ErrorKind::Auth, false));
        assert_eq!(c.upstream_code, "invalid_authentication_error");
        let c = with(
            401,
            "doubao",
            r#"{"error":{"code":"AuthenticationError","message":"The API key format is incorrect.","param":"","type":"Unauthorized"}}"#,
        );
        assert_eq!(c.kind, ErrorKind::Auth);
        assert_eq!(c.upstream_code, "AuthenticationError");
        let c = with(
            401,
            "qwen",
            r#"{"error":{"message":"Incorrect API key provided.","type":"invalid_request_error","param":null,"code":"invalid_api_key"},"request_id":"8e4117e0"}"#,
        );
        assert_eq!(c.kind, ErrorKind::Auth);
        assert_eq!(c.upstream_code, "invalid_api_key");

        // 通义：该模型不认思考开关 → 参数类，并点名字段（请求体自适应的依据）
        let c = with(
            400,
            "qwen",
            r#"{"error":{"code":"InvalidParameter.NotSupportEnableThinking","message":"The model does not support enable_thinking.","type":"invalid_request_error"}}"#,
        );
        assert_eq!(c.kind, ErrorKind::BadRequest);
        assert_eq!(c.param.as_deref(), Some("enable_thinking"));
        assert_eq!(
            with(400, "qwen", r#"{"error":{"code":"context_length_exceeded","message":"The request exceeds the context length."}}"#).kind,
            ErrorKind::ContextOverflow
        );
    }
}
