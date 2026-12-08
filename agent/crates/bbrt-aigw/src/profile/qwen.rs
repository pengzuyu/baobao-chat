//! 通义千问 / 阿里云百炼 DashScope 的 OpenAI 兼容接口。
//!
//! 地址：`https://dashscope.aliyuncs.com/compatible-mode/v1`（国际站
//! `dashscope-intl.aliyuncs.com`、美国 `dashscope-us.aliyuncs.com`），以及新的业务空间
//! 专属域名 `https://{WorkspaceId}.cn-beijing.maas.aliyuncs.com/compatible-mode/v1`。
//!
//! 口径出处（2026-12-07 核实官方文档）：
//! - **思考开关**（深度思考 / OpenAI 兼容）：顶层 `enable_thinking: true | false`
//!   ——「enable_thinking非 OpenAI 标准参数」。默认值因模型而异（qwen4-max 等混合
//!   思考模型默认开，qwen-plus / qwen-flash 默认关）。部分开源模型思考时只支持
//!   流式输出（我们恒为流式）。
//! - **关不掉的模型**（DashScope 参考）：「该模型始终开启思考，enable_thinking 仅支持
//!   true，传入 false 会导致 API 请求失败」——百炼上托管了别家的强制思考模型
//!   （glm-5.3、kimi-k2.7-code、MiniMax-M2.5 等），对这些模型「低」档也发 true。
//! - **历史思考回传**（深度思考 / Function Calling）：跨轮由 `preserve_thinking` 控制，
//!   「若历史消息中不包含 reasoning_content，开启此参数不会报错」；托管的部分第三方
//!   思考模型做工具调用时要求保留 reasoning_content → 原样回传，不补占位。
//! - **流式思考字段**：`reasoning_content`；思考 token 在
//!   `completion_tokens_details.reasoning_tokens`。
//! - **错误**（错误码页）：错误体 `{"error":{"message","type","param","code"}}`。
//!   注意 HTTP 429 同时用于限流（Throttling.*）与欠费、预算类（Arrearage 在 400、
//!   CommodityNotPurchased 等在 429）——靠码表区分。模型不存在或无权在 404。
//!
//! 未核实、没写进画像：各模型是否认 `reasoning_effort`（不发强度参数）；`thinking_budget`。

use super::{CodeRule, ProviderProfile, ReasoningReplay, ThinkingDialect};
use crate::classify::ErrorKind;

pub static PROFILE: ProviderProfile = ProviderProfile {
    id: "qwen",
    label: "通义千问",
    hosts: &["dashscope.aliyuncs.com", "maas.aliyuncs.com"],
    thinking: ThinkingDialect::EnableThinking,
    effort_models: &[],
    effort_low: None,
    effort_high: None,
    forced_models: &["glm-5.3", "kimi-k2.7", "minimax-m2.5", "qwen3.8-2.4t"],
    model_rules: &[],
    reasoning_replay: ReasoningReplay::Keep,
    reasoning_keys: &["reasoning_content"],
    think_tags: false,
    finish_reasons: &[],
    error_codes: &[
        // 鉴权
        CodeRule::new("InvalidApiKey", ErrorKind::Auth, false),
        CodeRule::new("invalid_api_key", ErrorKind::Auth, false),
        // 欠费、未开通、免费额度与预算用尽
        CodeRule::new("Arrearage", ErrorKind::Billing, false),
        CodeRule::new("isv.OUT_OF_SERVICE", ErrorKind::Billing, false),
        CodeRule::new("AccessDenied.Unpurchased", ErrorKind::Billing, false),
        CodeRule::new("AllocationQuota.FreeTierOnly", ErrorKind::Billing, false),
        CodeRule::new("CommodityNotPurchased", ErrorKind::Billing, false),
        CodeRule::new("PrepaidBillOverdue", ErrorKind::Billing, false),
        CodeRule::new("PostpaidBillOverdue", ErrorKind::Billing, false),
        CodeRule::new("BudgetLimitExceeded", ErrorKind::Billing, false),
        CodeRule::new("AccountOverdue", ErrorKind::Billing, false),
        // 模型不存在或无权
        CodeRule::new("ModelNotFound", ErrorKind::ModelNotFound, false),
        CodeRule::new("model_not_found", ErrorKind::ModelNotFound, false),
        CodeRule::new("model_not_supported", ErrorKind::ModelNotFound, false),
        CodeRule::new("Model.AccessDenied", ErrorKind::ModelNotFound, false),
        CodeRule::new("invalid_parameter_error", ErrorKind::BadRequest, false),
        // 该模型不认思考开关：一次性去掉 enable_thinking 并按模型记住
        CodeRule::rejects_param(
            "InvalidParameter.NotSupportEnableThinking",
            "enable_thinking",
        ),
        CodeRule::new("context_length_exceeded", ErrorKind::ContextOverflow, false),
        CodeRule::new("DataInspectionFailed", ErrorKind::ContentBlocked, false),
        CodeRule::new("data_inspection_failed", ErrorKind::ContentBlocked, false),
        // 限流（瞬时）与过载
        CodeRule::new("Throttling.RateQuota", ErrorKind::RateLimit, true),
        // 官方错误码页原文即如此拼写（AllocationQuota 的两种写法都收）
        CodeRule::new("Throttging.AllocationQuota", ErrorKind::RateLimit, true),
        CodeRule::new("Throttling.AllocationQuota", ErrorKind::RateLimit, true),
        CodeRule::new("Throttling.BurstRate", ErrorKind::RateLimit, true),
        CodeRule::new("Throttling.Concurrency", ErrorKind::RateLimit, true),
        CodeRule::new("Throttling.ServiceOverloaded", ErrorKind::Overloaded, true),
        CodeRule::new("Throttling.ResourceExhausted", ErrorKind::RateLimit, true),
        CodeRule::new("LimitRequests", ErrorKind::RateLimit, true),
        CodeRule::new("ResourceExhausted", ErrorKind::RateLimit, true),
        CodeRule::new("rate_limit_exceeded", ErrorKind::RateLimit, true),
        // 服务端
        CodeRule::new("InternalError", ErrorKind::ServerError, true),
        CodeRule::new("internal_error", ErrorKind::ServerError, true),
        CodeRule::new("InternalError.Algo", ErrorKind::ServerError, true),
        CodeRule::new("SystemError", ErrorKind::ServerError, true),
        CodeRule::new("ModelServiceFailed", ErrorKind::ServerError, true),
        CodeRule::new("RequestTimeOut", ErrorKind::Timeout, true),
        CodeRule::new("ServiceUnavailable", ErrorKind::Overloaded, true),
        CodeRule::new("service_unavailable", ErrorKind::Overloaded, true),
        CodeRule::new("ModelUnavailable", ErrorKind::Overloaded, true),
    ],
    adaptive: false,
};
