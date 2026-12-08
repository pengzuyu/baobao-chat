//! SiliconFlow 硅基流动（聚合平台；OpenAI 兼容地址 `https://api.siliconflow.cn/v1`）。
//!
//! 口径出处（2026-12-07 核实官方文档）：
//! - **思考开关**（Chat Completions）：`enable_thinking`（布尔，「在推理模式与非推理
//!   模式之间切换」）；`thinking_budget` 128–32768；`reasoning_effort` 只有 high / max
//!   且仅个别模型（DeepSeek-V4、GLM-5.2）认 → 不发强度。
//! - **流式思考字段**：`reasoning_content`，与 content 同级；思考 token 在
//!   `completion_tokens_details.reasoning_tokens`。历史回传规则文档未说明 → 原样回传。
//! - **错误**（错误码页）：错误体是**扁平**的 `{"code":20012,"message":"…","data":null}`
//!   （没有 error 包装）；20012「Model does not exist」；402 账户欠费；403 权限不够
//!   （常见于需要实名）；429 限流；503 的 50505「Model service overloaded」。
//!   实测补记（2026-12-08，无效密钥）：HTTP 401 + `{"code":30014,"data":null,
//!   "message":"Token is invalid."}`——码是数字不是字符串，解析后按文本 `30014` 查表。

use super::{CodeRule, ProviderProfile, ReasoningReplay, ThinkingDialect};
use crate::classify::ErrorKind;

pub static PROFILE: ProviderProfile = ProviderProfile {
    id: "siliconflow",
    label: "SiliconFlow",
    hosts: &["siliconflow.cn", "siliconflow.com"],
    thinking: ThinkingDialect::EnableThinking,
    effort_models: &[],
    effort_low: None,
    effort_high: None,
    forced_models: &[],
    model_rules: &[],
    reasoning_replay: ReasoningReplay::Keep,
    reasoning_keys: &["reasoning_content"],
    think_tags: false,
    finish_reasons: &[],
    error_codes: &[
        CodeRule::new("30014", ErrorKind::Auth, false),
        CodeRule::new("20012", ErrorKind::ModelNotFound, false),
        CodeRule::new("50505", ErrorKind::Overloaded, true),
    ],
    adaptive: false,
};
