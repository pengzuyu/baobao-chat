//! vLLM（自托管推理服务；OpenAI 兼容地址通常是 `http://<主机>:8000/v1`）。
//!
//! 口径出处（2026-12-07 核实官方文档）：
//! - **思考开关**（Reasoning Outputs / OpenAI 兼容服务）：取决于模型的对话模板——
//!   Qwen3 系列默认开，`chat_template_kwargs: {"enable_thinking": false}` 关；未声明的
//!   模板变量「is harmlessly filtered out」。思考开关**按部署而异**，所以这个画像不做
//!   地址识别，只能由用户在设置里显式选择。
//! - **流式思考字段**：`delta.reasoning`（「`reasoning` used to be called
//!   `reasoning_content`」——新版改了名，旧版仍是旧名）→ 两个名字都认；需要服务端
//!   配了 `--reasoning-parser` 才有，没配时思考混在正文里 → 开 `<think>` 标签拆分。
//! - **历史回传**：文档未说明 → 原样回传。错误：未知模型回 404。

use super::{ProviderProfile, ReasoningReplay, ThinkingDialect};

pub static PROFILE: ProviderProfile = ProviderProfile {
    id: "vllm",
    label: "vLLM",
    hosts: &[],
    thinking: ThinkingDialect::ChatTemplateKwarg,
    effort_models: &[],
    effort_low: None,
    effort_high: None,
    forced_models: &[],
    model_rules: &[],
    reasoning_replay: ReasoningReplay::Keep,
    reasoning_keys: &["reasoning", "reasoning_content"],
    think_tags: true,
    finish_reasons: &[],
    error_codes: &[],
    adaptive: false,
};
