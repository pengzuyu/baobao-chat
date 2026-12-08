//! 豆包 / 火山方舟（OpenAI 兼容地址 `https://ark.cn-beijing.volces.com/api/v3`）。
//!
//! 口径出处（2026-12-07 核实官方文档）：
//! - **思考开关**（深度思考）：`thinking: {"type": "enabled" | "disabled"}`，另有一个
//!   auto（由模型判断），默认值因模型而异（带「深度思考」标签的模型默认开）；
//!   `reasoning_effort` 在支持的模型上接受 7 档——哪些模型支持未逐一核实 → 不发强度。
//! - **历史思考回传**（深度思考）：「保留历史对话的 reasoning_content 字段，由模型
//!   自行判断是否将该字段加入到推理输入中」；工具调用场景要求回传的是加密原文
//!   `encrypted_content`，「未回传思考内容相关字段：不会报错」，只是效果下降。
//!   我们不保存加密原文 → 原样回传 reasoning_content；多轮工具调用的效果可能略降
//!   （不报错）。回传加密原文需要单独存储字段，留作后续。
//! - **流式思考字段**：`delta.reasoning_content`（思考内容摘要）。
//! - **错误**（错误码页）：400 InvalidParameter；401 AuthenticationError；403
//!   AccessDenied；404 NotFound（模型或接入点不存在）；429 RateLimitExceeded.*、
//!   QuotaExceeded、RequestBurstTooFast；500 InternalServiceError；503 NoAvailableService。
//!   InvalidParameter 太宽泛（参数、上下文长度都走它）→ 不进码表，交给措辞规则。

use super::{CodeRule, ProviderProfile, ReasoningReplay, ThinkingDialect};
use crate::classify::ErrorKind;

pub static PROFILE: ProviderProfile = ProviderProfile {
    id: "doubao",
    label: "豆包",
    hosts: &["volces.com"],
    thinking: ThinkingDialect::ThinkingType,
    effort_models: &[],
    effort_low: None,
    effort_high: None,
    // 方舟上模型多以致接入点 ID（ep-…）调用，按模型名判断关不掉与否不可靠 → 不列
    forced_models: &[],
    model_rules: &[],
    reasoning_replay: ReasoningReplay::Keep,
    reasoning_keys: &["reasoning_content"],
    think_tags: false,
    finish_reasons: &[],
    error_codes: &[
        CodeRule::new("AuthenticationError", ErrorKind::Auth, false),
        CodeRule::new("AccessDenied", ErrorKind::Auth, false),
        CodeRule::new("NotFound", ErrorKind::ModelNotFound, false),
        CodeRule::new(
            "RateLimitExceeded.EndpointTPMExceeded",
            ErrorKind::RateLimit,
            true,
        ),
        CodeRule::new(
            "RateLimitExceeded.EndpointRPMExceeded",
            ErrorKind::RateLimit,
            true,
        ),
        CodeRule::new("RequestBurstTooFast", ErrorKind::RateLimit, true),
        CodeRule::new("QuotaExceeded", ErrorKind::Billing, false),
        CodeRule::new("InternalServiceError", ErrorKind::ServerError, true),
        CodeRule::new("NoAvailableService", ErrorKind::Overloaded, true),
        CodeRule::new("ServerOverloaded", ErrorKind::Overloaded, true),
    ],
    adaptive: false,
};
