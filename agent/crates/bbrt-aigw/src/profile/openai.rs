//! OpenAI 官方接口（`https://api.openai.com/v1`）——「OpenAI 标准」方言。
//!
//! 口径（2026-12-07）：官方文档站本机网络不通，依据的是官方 Python SDK 的类型定义
//! （由 OpenAPI 规范生成），不是文档页：
//! - Chat Completions 的流式 delta 里**没有**思考字段（思考不外显）→ 历史思考不回传
//!   （上游按未声明字段拒收 `reasoning_content`）。
//! - `reasoning_effort` 取 none / minimal / low / medium / high / xhigh / max，「Not
//!   all reasoning models support every value」——哪些模型认哪档未核实，这一轮**不发
//!   任何思考参数**，三档在该画像上等价。
//! - 结束原因：stop / length / tool_calls / content_filter / function_call。
//! - 错误码：invalid_api_key、insufficient_quota、model_not_found、
//!   context_length_exceeded、content_filter、rate_limit_exceeded（通用措辞规则也在用）。

use super::{CodeRule, ProviderProfile, ReasoningReplay, ThinkingDialect};
use crate::classify::ErrorKind;

pub static PROFILE: ProviderProfile = ProviderProfile {
    id: "openai",
    label: "OpenAI 标准",
    hosts: &["api.openai.com"],
    thinking: ThinkingDialect::None,
    effort_models: &[],
    effort_low: None,
    effort_high: None,
    forced_models: &[],
    model_rules: &[],
    reasoning_replay: ReasoningReplay::Strip,
    reasoning_keys: &[],
    think_tags: false,
    finish_reasons: &[],
    error_codes: &[
        CodeRule::new("invalid_api_key", ErrorKind::Auth, false),
        CodeRule::new("insufficient_quota", ErrorKind::Billing, false),
        CodeRule::new("model_not_found", ErrorKind::ModelNotFound, false),
        CodeRule::new("context_length_exceeded", ErrorKind::ContextOverflow, false),
        CodeRule::new("content_filter", ErrorKind::ContentBlocked, false),
        CodeRule::new("rate_limit_exceeded", ErrorKind::RateLimit, true),
    ],
    adaptive: false,
};
