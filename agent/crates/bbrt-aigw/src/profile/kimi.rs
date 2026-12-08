//! Kimi / 月之暗面（OpenAI 兼容地址 `https://api.moonshot.cn/v1`；文档站已迁到
//! platform.kimi.com）。
//!
//! 口径出处（2026-12-07 核实官方文档）：
//! - **思考开关按模型线不同**（Chat API / 思考模型 / 推理强度指南）：
//!   - K3 系列「始终开启思考与 Preserved Thinking，使用顶层 reasoning_effort（支持
//!     low / high / max，默认 max）」，「无需（也不应）传入 thinking 参数」；
//!   - kimi-k2.6 是 `thinking: {"type": "enabled" | "disabled"}`，默认 enabled；
//!   - 关不掉的模型（kimi-k3.1-pro、kimi-k3、kimi-k2.7-code 等）传 disabled 会报错。
//! - **历史思考回传**：「K3 的多轮对话和工具调用必须将 API 返回的完整 assistant
//!   message 原样回传到 messages，包括 reasoning_content 和 tool_calls」→ 原样回传；
//!   文档没写缺思考的消息怎么处理，补一个空格占位（严格上游的通行做法）。
//! - **流式思考字段**：`delta.reasoning_content`，「先于 content 和 tool_calls 下发」。
//! - **流式工具调用**：按工具 `index` 增量返回 `function.arguments`，「同一个 tool call
//!   的片段共享相同的 index」。
//! - **错误**（错误码页）：`{"error":{"type","message","code"}}`。
//!   欠费 `exceeded_current_quota_error` 在 HTTP 429（不是 402）——靠码表区分限流。

use super::{CodeRule, ProviderProfile, ReasoningReplay, ThinkingDialect};
use crate::classify::ErrorKind;

pub static PROFILE: ProviderProfile = ProviderProfile {
    id: "kimi",
    label: "Kimi",
    hosts: &["moonshot.cn", "moonshot.ai", "kimi.com"],
    thinking: ThinkingDialect::ReasoningEffort,
    effort_models: &[],
    effort_low: Some("low"),
    effort_high: Some("max"),
    forced_models: &["kimi-k2.7", "kimi-k3"],
    model_rules: &[("kimi-k2.6", ThinkingDialect::ThinkingType)],
    reasoning_replay: ReasoningReplay::KeepPad,
    reasoning_keys: &["reasoning_content"],
    think_tags: false,
    finish_reasons: &[],
    error_codes: &[
        CodeRule::new("invalid_authentication_error", ErrorKind::Auth, false),
        CodeRule::new("incorrect_api_key_error", ErrorKind::Auth, false),
        CodeRule::new("resource_not_found_error", ErrorKind::ModelNotFound, false),
        CodeRule::new("rate_limit_reached_error", ErrorKind::RateLimit, true),
        CodeRule::new("exceeded_current_quota_error", ErrorKind::Billing, false),
        CodeRule::new("engine_overloaded_error", ErrorKind::Overloaded, true),
        CodeRule::new("server_error", ErrorKind::ServerError, true),
        CodeRule::new("server_unavailable", ErrorKind::Overloaded, true),
    ],
    adaptive: false,
};
