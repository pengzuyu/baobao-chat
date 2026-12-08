//! 智谱 GLM（开放平台 bigmodel；OpenAI 兼容地址 `https://open.bigmodel.cn/api/paas/v4`，
//! Coding Plan 为 `https://open.bigmodel.cn/api/coding/paas/v4`——同一主机）。
//!
//! 口径出处（2026-12-07 核实官方文档）：
//! - **思考开关**（对话补全 API 参考 / 深度思考指南）：`thinking.type` 取 enabled /
//!   disabled，默认 enabled，仅 GLM-4.5 及以上支持此参数；子字段只有 `type` 与
//!   `clear_thinking`，**没有预算类子字段**。强度走顶层 `reasoning_effort`：「仅
//!   GLM-5.2 及以上模型支持」，GLM-5.4 / 5.3 / 5.3-FLASH 只认 low / high / max，默认 max。
//! - **关不掉的模型**（深度思考指南）：「GLM-5.4 GLM-5.3 GLM-5.3-FLASH 不再支持关闭
//!   思考（API 请求中 thinking.type 传 disabled 将会报错）」——所以「低」档发「开 +
//!   最低强度」。
//! - **历史思考回传**（思考模式指南）：「当您在使用“交错思考 + 工具”时，必须显式
//!   保留 Reasoning content，并在返回工具结果时一并返回」；跨轮是否采纳由上游的
//!   `clear_thinking` 决定（5.4 及以上默认保留）→ 原样回传。
//! - **流式思考字段**：`choices[0].delta.reasoning_content`。
//! - **结束原因**：stop / tool_calls / length / sensitive / network_error，非流式另有
//!   model_context_window_exceeded。流式异常不返回错误码，而在 finish_reason 里给原因。
//! - **错误码**（错误码页）：1000 / 1001 / 1003 / 1005 鉴权；1210 参数有误；1211 模型
//!   不存在；1212 / 1213 / 1214 参数类；1261 Prompt 超长；1301 敏感内容；1113 欠费
//!   （HTTP 429）；1302 速率限制、1305 访问量过大（HTTP 429）。
//!   实测补记（2026-12-08，无效密钥打 OpenAI 兼容地址）：回的是
//!   `{"error":{"code":"401","message":"令牌已过期或验证不正确"}}`——码直接是 HTTP 状态
//!   数字，不是错误码页里的 1001，一并收进鉴权类。
//!
//! 未核实、没写进画像：`stream_options.include_usage` 是否被接受（文档只列了
//! `chunk_include_usage`，拒收时靠一次性去掉兜）；`tool_choice` 只支持 auto（我们不发）。

use super::{CodeRule, FinishRule, ProviderProfile, ReasoningReplay, ThinkingDialect};
use crate::classify::ErrorKind;

pub static PROFILE: ProviderProfile = ProviderProfile {
    id: "zhipu",
    label: "智谱",
    hosts: &["bigmodel.cn"],
    thinking: ThinkingDialect::ThinkingType,
    effort_models: &["glm-5.2", "glm-5.3", "glm-5.4"],
    effort_low: Some("low"),
    effort_high: Some("max"),
    forced_models: &["glm-5.3", "glm-5.4"],
    model_rules: &[],
    reasoning_replay: ReasoningReplay::Keep,
    reasoning_keys: &["reasoning_content"],
    think_tags: false,
    finish_reasons: &[
        ("network_error", FinishRule::Retryable),
        ("model_context_window_exceeded", FinishRule::ContextOverflow),
    ],
    error_codes: &[
        CodeRule::new("1000", ErrorKind::Auth, false),
        CodeRule::new("1001", ErrorKind::Auth, false),
        CodeRule::new("1003", ErrorKind::Auth, false),
        CodeRule::new("1005", ErrorKind::Auth, false),
        CodeRule::new("401", ErrorKind::Auth, false),
        CodeRule::new("1113", ErrorKind::Billing, false),
        CodeRule::new("1210", ErrorKind::BadRequest, false),
        CodeRule::new("1211", ErrorKind::ModelNotFound, false),
        CodeRule::new("1212", ErrorKind::BadRequest, false),
        CodeRule::new("1213", ErrorKind::BadRequest, false),
        CodeRule::new("1214", ErrorKind::BadRequest, false),
        CodeRule::new("1261", ErrorKind::ContextOverflow, false),
        CodeRule::new("1301", ErrorKind::ContentBlocked, false),
        CodeRule::new("1302", ErrorKind::RateLimit, true),
        CodeRule::new("1305", ErrorKind::RateLimit, true),
    ],
    adaptive: false,
};
