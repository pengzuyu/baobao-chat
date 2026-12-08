//! DeepSeek（OpenAI 兼容地址 `https://api.deepseek.com`，`/v1` 是等价写法）。
//!
//! 口径出处（2026-12-07 核实官方文档）：
//! - **思考开关**（思考模式指南 / 对话补全参考）：`thinking: {"type": "enabled" |
//!   "disabled"}`，「思考模式默认打开，且 effort 默认为 high」；强度 `reasoning_effort`
//!   取 low / high / max（minimal 映射为 low，medium / xhigh 映射为 high）。
//! - **历史思考回传**（思考模式指南）：「携带了 tools 参数的请求，在后续所有请求中，
//!   必须完整回传 reasoning_content 给 API——即使该轮模型未实际进行工具调用」；
//!   「若您的代码中未正确回传 reasoning_content，API 会返回 400 报错」。不带 tools 时
//!   「即使传入 API，也会被忽略」。agent 的请求几乎恒带工具，所以一律原样回传；
//!   没有思考的 assistant 消息补一个空格（文档没写占位做法，空格是各家都收的形态，
//!   空串会被拒）。
//! - **流式思考字段**：`delta.reasoning_content`，与 content 同级。
//! - **结束原因**（对话补全参考）：stop / length / content_filter / tool_calls /
//!   insufficient_system_resource / aborted。流式保活是 SSE 注释行（`: keep-alive`）。
//! - **错误**：文档只给状态码——401 认证失败、402 余额不足、422 参数错误、429 速率或
//!   并发达上限、503 服务器负载过高；没有稳定的错误码表 → 不写码表，走状态码管线。
//! - 思考模式下 `tool_choice` 不支持 required 与指定函数（我们不发）。

use super::{FinishRule, ProviderProfile, ReasoningReplay, ThinkingDialect};

pub static PROFILE: ProviderProfile = ProviderProfile {
    id: "deepseek",
    label: "DeepSeek",
    hosts: &["deepseek.com"],
    thinking: ThinkingDialect::ThinkingType,
    // 现行模型都认 reasoning_effort
    effort_models: &[],
    effort_low: Some("low"),
    effort_high: Some("max"),
    forced_models: &[],
    model_rules: &[],
    reasoning_replay: ReasoningReplay::KeepPad,
    reasoning_keys: &["reasoning_content"],
    think_tags: false,
    finish_reasons: &[
        ("insufficient_system_resource", FinishRule::Retryable),
        ("aborted", FinishRule::Retryable),
    ],
    error_codes: &[],
    adaptive: false,
};
