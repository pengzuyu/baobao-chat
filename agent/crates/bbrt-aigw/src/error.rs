//! 错误类型（D11 §2.7）。
//!
//! kind 划分与 session 侧映射约定（2026-12-02 回合韧性修订：每种失败带可读的具体
//! 形态——此前 Unavailable/StreamInterrupted 两个单元变体把「连不上」「等响应头超时」
//! 「连接被重置」「空闲超时」并成同一句文案，真机事故无从定位）：
//! - [`AigwError::Unavailable`]：网关不可达（TCP 连接失败 / 响应头到达前连接中断）。
//! - [`AigwError::HeadTimeout`]：连接与请求写入成功，但等响应头上限内未收到响应头。
//!   服务端无 TTFB 超时、逐候选阻塞等上游首帧——上游首字慢/候选逐个拖死都落到这里；
//!   旧实现把它并进「不可达」，用户以为是网络断了，其实是慢。
//! - [`AigwError::HttpStatus`]：网关返回非 2xx，或 SSE 流中错误帧（docs/19 §6.2
//!   `{"error":{"code":…,"message":…}}`——网关心跳改造后，「已发响应头」才发生的供应商
//!   失败走此形态而非 HTTP 503）。`code` 优先取网关错误 JSON 体的 `code` 字段
//!   （8xxx，docs/19 §6.6：8050 限流 / 8051 供应商不可用 / 8052 档位未配置），
//!   解析不到时回退 HTTP 状态码。
//! - [`AigwError::StreamInterrupted`]：已开始消费 SSE 后断流，[`StreamBreak`] 说明
//!   具体形态（空闲超时 / 连接重置 / 提前关闭 / 缺结束标记）。
//! - [`AigwError::Protocol`]：HTTP/SSE 协议违规（非法 base_url、坏 chunked 帧、未知
//!   finish_reason 等）。
//! - [`AigwError::Serialization`]：JSON 编解码失败。
//!
//! 重放语义：**本 crate 不重放已产出事件的流**（docs/19 §4.5：生成式无续传）；
//! [`AigwError::is_transient`] 只回答「这类失败重发同一请求是否有机会成功」，重试
//! 归调用方策略——辅助调用走 [`crate::AigwClient::chat`] 的内部重试，会话主循环用
//! [`crate::ChatClient::chat_once`] 自管（可见、可中断、计数准确）。工具调用要等流
//! 正常结束才执行，流失败时重发同一请求没有副作用。

use thiserror::Error;

/// AI 网关客户端统一错误。
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum AigwError {
    /// 网关不可达：TCP 连接失败，或响应头到达前连接中断。附具体原因（连接被拒/
    /// 连接超时/写入失败/对端关闭）——进 8011 卡片文案。
    #[error("AI 网关不可达（{0}）")]
    Unavailable(&'static str),
    /// 等响应头超时：`waited_secs` 内未收到响应头。单次等待已耗尽重试预算
    /// （不低于服务端对上游的单次请求超时），调用方不应立即重发。
    #[error("等待网关响应超时（{waited_secs} 秒内未收到响应头）")]
    HeadTimeout { waited_secs: u64 },
    /// 非 2xx 响应或流中错误帧；code = 网关错误体 code（8xxx）优先，否则 HTTP 状态码。
    /// detail = 网关/上游错误原文（2026-11-30 起透传——此前只显裸 code，用户见不到
    /// 「无效的令牌」等原话，8011 卡片无从排查；无原文时空串）。
    /// http = 实际 HTTP 状态码（流中错误帧发生在 200 响应内，恒 None）——网关错误体
    /// code 落兜底值时（如旧版服务端验票失败回 9004）仍能据 401 判定鉴权被拒。
    #[error("AI 网关返回错误响应，code={code}{detail}")]
    HttpStatus {
        code: u16,
        detail: String,
        http: Option<u16>,
    },
    /// HTTP / SSE / chunked 协议层违规。
    #[error("AI 网关协议错误：{0}")]
    Protocol(String),
    /// 已开始消费 SSE 后断流；载荷说明具体形态。
    #[error("模型响应流中断（{0}）")]
    StreamInterrupted(StreamBreak),
    /// JSON 序列化/反序列化失败。
    #[error("序列化失败：{0}")]
    Serialization(String),
}

/// 流中断的具体形态（诊断口径：进错误卡文案，并决定重试）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamBreak {
    /// 空闲超时：连续 `IO_TIMEOUT` 无数据（套接字读超时）。服务端心跳 15s 一次，
    /// 60s 无数据=连续 4 次心跳缺席
    IdleTimeout,
    /// 连接被重置/中止，或写入失败
    ConnectionReset,
    /// 连接在对端未发完时关闭：声明长度未读完 / chunk 帧不完整 / 行读到一半
    ClosedEarly,
    /// 响应体正常结束但既无 [DONE] 也无 finish_reason（流未正常收尾）
    EndedWithoutDone,
}

impl std::fmt::Display for StreamBreak {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::IdleTimeout => write!(
                f,
                "连续 {} 秒无数据，空闲超时",
                crate::http::IO_TIMEOUT.as_secs()
            ),
            Self::ConnectionReset => f.write_str("连接被重置"),
            Self::ClosedEarly => f.write_str("连接提前关闭"),
            Self::EndedWithoutDone => f.write_str("响应流提前结束（缺少结束标记）"),
        }
    }
}

impl AigwError {
    /// 瞬时失败：重发同一请求有机会成功（连接失败/等响应头超时/断流/HTTP 429/5xx，
    /// 及流中错误帧的限流 8050、供应商不可用 8051）。鉴权失败、参数错误、档位未
    /// 配置、协议/序列化错误恒 false——重发只会得到同样结果。
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Unavailable(_) | Self::HeadTimeout { .. } | Self::StreamInterrupted(_) => true,
            Self::HttpStatus { code, http, .. } => match http {
                Some(status) => is_retryable_status(*status),
                None => is_retryable_gateway_code(*code),
            },
            Self::Protocol(_) | Self::Serialization(_) => false,
        }
    }

    /// 网关鉴权拒绝（HTTP 401，或网关错误体 1003 过期/1004 无效——与服务端 httpx.Auth
    /// 同口径）：调用方应先续签再重试一次，原样重发无意义。
    pub fn is_auth_rejected(&self) -> bool {
        match self {
            Self::HttpStatus { code, http, .. } => {
                *http == Some(401) || matches!(code, 1003 | 1004)
            }
            _ => false,
        }
    }
}

/// HTTP 状态码是否可重试（429 / 5xx）。
pub(crate) fn is_retryable_status(code: u16) -> bool {
    code == 429 || code >= 500
}

/// 网关错误体 code（8xxx）是否可重试：8050 限流、8051 供应商不可用。流中错误帧
/// 没有 HTTP 状态可依，只能按 code 判；8052 档位未配置等其余码不重试。
pub(crate) fn is_retryable_gateway_code(code: u16) -> bool {
    matches!(code, 8050 | 8051)
}

/// 网关错误 JSON 体解析结果（docs/19 §6.2：OpenAI 风格错误体，code 填 8xxx）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatewayError {
    /// 网关错误码（8xxx 段）。
    pub code: u16,
    /// 人类可读错误信息。
    pub message: String,
}

/// 解析网关错误响应体。支持两种形态（均按容错解析）：
///
/// - OpenAI 风格嵌套：`{"error":{"code":8051,"message":"供应商不可用"}}`
/// - 扁平：`{"code":8050,"message":"网关限流"}`
///
/// `code` 接受数字或数字字符串；解析失败（非 JSON / 无 code / code 非数字）返回 None。
pub fn parse_gateway_error_body(body: &str) -> Option<GatewayError> {
    let value: serde_json::Value = serde_json::from_str(body.trim()).ok()?;
    let obj = value.get("error").unwrap_or(&value);
    let raw_code = obj.get("code")?;
    let code_u64 = match raw_code {
        serde_json::Value::Number(n) => n.as_u64().filter(|v| *v <= u64::from(u16::MAX)),
        serde_json::Value::String(s) => s.trim().parse::<u16>().ok().map(u64::from),
        _ => None,
    }?;
    let code = u16::try_from(code_u64).ok()?;
    let message = obj
        .get("message")
        .and_then(|m| m.as_str())
        .unwrap_or_default()
        .to_string();
    Some(GatewayError { code, message })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_openai_style_nested_error_body() {
        let gw = parse_gateway_error_body(
            r#"{"error":{"code":8051,"message":"供应商不可用","provider_status":"red"}}"#,
        )
        .unwrap();
        assert_eq!(gw.code, 8051);
        assert_eq!(gw.message, "供应商不可用");
    }

    #[test]
    fn parse_flat_error_body_and_numeric_string_code() {
        let gw = parse_gateway_error_body(r#"{"code":8050,"message":"网关限流"}"#).unwrap();
        assert_eq!(gw.code, 8050);
        let s = parse_gateway_error_body(r#"{"error":{"code":"8052","message":"档位未配置"}}"#)
            .unwrap();
        assert_eq!(s.code, 8052);
        assert_eq!(s.message, "档位未配置");
    }

    #[test]
    fn parse_invalid_error_body_returns_none() {
        assert!(parse_gateway_error_body("not json").is_none());
        assert!(parse_gateway_error_body(r#"{"message":"无 code"}"#).is_none());
        assert!(parse_gateway_error_body(r#"{"code":"abc"}"#).is_none());
        assert!(parse_gateway_error_body("").is_none());
    }
}
