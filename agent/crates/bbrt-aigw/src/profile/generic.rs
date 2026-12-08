//! 通用兼容——认不出厂商、用户也没指定时的落点。行为与画像机制之前一致：
//! 先按带思考扩展的形态发（`thinking.type` + 历史思考原样回传），被上游拒收再换
//! 形态重发并按（供应商, 模型）记住（`RequestCompat`）。
//!
//! 适用：不在预设里的厂商、内网自建或聚合网关。用户可以在设置里显式指定更贴近的
//! 接口习惯（如 vLLM、OpenAI 标准），免掉首次请求的那次 400。

use super::{ProviderProfile, ReasoningReplay, ThinkingDialect};

pub static PROFILE: ProviderProfile = ProviderProfile {
    id: super::GENERIC_ID,
    label: "通用兼容",
    hosts: &[],
    thinking: ThinkingDialect::Adaptive,
    effort_models: &[],
    effort_low: None,
    effort_high: None,
    forced_models: &[],
    model_rules: &[],
    reasoning_replay: ReasoningReplay::Adaptive,
    // 思考字段三个名字都认：认不出厂商，上游叫什么都有可能
    reasoning_keys: &["reasoning_content", "reasoning", "thinking"],
    // 没配思考解析器的自托管服务把思考混在正文里
    think_tags: true,
    finish_reasons: &[],
    // 不设「信码」的码表：认不出厂商，数字码空间可能撞车；智谱数字码与 OpenAI
    // 字符码只作纠偏用（见 classify.rs 的通用码表）
    error_codes: &[],
    adaptive: true,
};
