//! Ollama（本机推理服务；OpenAI 兼容地址 `http://localhost:11434/v1`）。
//!
//! 口径出处（2026-12-07 核实官方文档与源码）：
//! - **思考开关**（OpenAI 兼容说明）：`reasoning_effort` 与 `reasoning.effort` 控制
//!   思考，「model-defined names and compatibility aliases」——档位名由模型定义，
//!   minimal 映射到 low，xhigh / ultra 映射到 max；GPT-OSS 关不掉思考。
//! - **流式思考字段**：兼容说明没写；原生 Chat API 的字段是 `message.thinking`，
//!   OpenAI 兼容层源码里是 `reasoning`——三个名字都认。
//! - **其它**：支持 `stream_options.include_usage`、`max_tokens`、`tools`；不支持
//!   `tool_choice`（我们不发）；`/v1/models` 可用。
//! - **流式工具调用**：并行调用时可能复用同一个 index（靠 id 区分）——流解析器做了
//!   归一，见 `sse.rs`。历史回传规则文档未说明 → 原样回传。
//! - 错误码：文档未提及 → 走状态码管线。

use super::{ProviderProfile, ReasoningReplay, ThinkingDialect};

pub static PROFILE: ProviderProfile = ProviderProfile {
    id: "ollama",
    label: "Ollama",
    // 11434 是 Ollama 的固定默认端口；别的本机端口不猜
    hosts: &["localhost:11434", "127.0.0.1:11434"],
    thinking: ThinkingDialect::ReasoningEffort,
    effort_models: &[],
    effort_low: Some("none"),
    effort_high: Some("high"),
    forced_models: &[],
    model_rules: &[],
    reasoning_replay: ReasoningReplay::Keep,
    reasoning_keys: &["reasoning", "reasoning_content", "thinking"],
    think_tags: false,
    finish_reasons: &[],
    error_codes: &[],
    adaptive: false,
};
