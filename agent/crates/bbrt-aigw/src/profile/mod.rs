//! 供应商画像（2026-12-07 供应商适配层）。
//!
//! 会话层只说「意图」——[`ThinkingIntent`]、规范形态的历史消息（思考内容完整保留）；
//! 各家供应商的差异集中在这里：**一张声明式的画像表**。画像不是「每家一个子类」，
//! 而是几个通用能力维度的组合（[`ProviderProfile`]）——新增一家通常是加一条数据
//! （本目录下各家文件），出现新的形态才给某个维度加一个枚举值，且只改那一处。
//! 请求体构造（`types.rs`）、流解析（`sse.rs`）、错误归类（`classify.rs`）是通用
//! 引擎：只读画像，不含任何厂商名分支。
//!
//! 画像里只写官方文档核实过的口径（出处见各家文件头）；没核实的条目不写，交给
//! 通用措辞规则兜。
//!
//! # 厂商识别（显式的一步）
//! 用户在设置里声明优先；没声明按地址主机名匹配；都不中走「通用兼容」
//! （[`GENERIC_ID`]，即画像机制之前的行为：先按带思考扩展的形态发，被拒再改）。

mod deepseek;
mod doubao;
mod generic;
mod kimi;
mod ollama;
mod openai;
mod qwen;
mod siliconflow;
mod vllm;
mod zhipu;

use serde::{Deserialize, Serialize};

use crate::classify::ErrorKind;

/// 思考意图——会话层的统一用语，厂商参数形态由画像翻译
/// （[`ProviderProfile::thinking_params`]）。三档语义：**低 = 这家支持的最低档（能关
/// 就关，关不掉的模型落到最低强度）；中 = 开、强度用厂商默认；高 = 开、强度用厂商
/// 最高档**。个别厂商上两档会等价（如智谱 5.4 系列的厂商默认就是最高档）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThinkingIntent {
    /// 关。辅助调用（压缩摘要、记忆提炼、看图）一律用它
    Off,
    Low,
    #[default]
    Medium,
    High,
}

/// 思考开关的线上形态（把意图翻成哪一种参数）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThinkingDialect {
    /// 不发任何思考参数（OpenAI 标准：强度参数未核实，这一轮只做「不发」）
    None,
    /// `thinking: {"type": "enabled" | "disabled"}`（智谱、DeepSeek、豆包、Kimi k2.6）。
    /// 认强度参数的模型另带顶层 `reasoning_effort`
    ThinkingType,
    /// 顶层 `enable_thinking: true | false`（通义千问、硅基流动）
    EnableThinking,
    /// 只有顶层 `reasoning_effort`，没有开关（Kimi K3 系列等）
    ReasoningEffort,
    /// `chat_template_kwargs: {"enable_thinking": false}`，只用来关；开 = 不发（vLLM）
    ChatTemplateKwarg,
    /// 通用兼容：沿用智谱形态，被上游拒收再现场学（见 [`crate::RequestCompat`]）
    Adaptive,
}

impl ThinkingDialect {
    /// 这一形态里代表「开关」的顶层参数名（现场学形态时据此认「上游拒收了它」）
    pub(crate) fn switch_param(self) -> Option<&'static str> {
        match self {
            Self::None | Self::ReasoningEffort => None,
            Self::ThinkingType | Self::Adaptive => Some("thinking"),
            Self::EnableThinking => Some("enable_thinking"),
            Self::ChatTemplateKwarg => Some("chat_template_kwargs"),
        }
    }
}

/// 历史思考内容（assistant 消息的 `reasoning_content`）发往上游时怎么处理。
/// **规范历史里的思考永远完整保留**，这里只决定出站副本。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReasoningReplay {
    /// 原样回传，缺了不补（智谱、通义、豆包、本机推理服务）
    Keep,
    /// 原样回传；assistant 消息没有思考的补一个空格——严格上游要求每条都带
    /// （DeepSeek 带工具时缺了 400；Kimi 要求完整 assistant 消息原样回传）。空格占位
    /// 是各家都收的形态，空串会被部分上游拒
    KeepPad,
    /// 不回传（上游按未声明字段拒收——OpenAI 官方系）
    Strip,
    /// 通用兼容：先原样发，被拒后依次试「去掉」「补占位」并记住
    Adaptive,
}

/// 流式结束原因的归一结果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinishRule {
    Stop,
    ToolCalls,
    Length,
    /// 输出被安全策略过滤
    ContentBlocked,
    /// 超出模型上下文窗口
    ContextOverflow,
    /// 上游推理异常（瞬时，可重试）
    Retryable,
}

/// 一条文档化的错误码规则。`param` 非空表示「这个模型不支持该请求参数」——请求体
/// 据此一次性去掉该参数并按（供应商, 模型）记住。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodeRule {
    pub code: &'static str,
    pub kind: ErrorKind,
    pub retryable: bool,
    pub param: Option<&'static str>,
}

impl CodeRule {
    pub const fn new(code: &'static str, kind: ErrorKind, retryable: bool) -> Self {
        Self {
            code,
            kind,
            retryable,
            param: None,
        }
    }

    /// 「该模型不支持这个请求参数」：归请求被拒，并点名参数
    pub const fn rejects_param(code: &'static str, param: &'static str) -> Self {
        Self {
            code,
            kind: ErrorKind::BadRequest,
            retryable: false,
            param: Some(param),
        }
    }
}

/// 一家供应商的接口习惯：全部是数据，通用引擎只读它。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderProfile {
    /// 稳定标识（进本机配置与 `model.providers` 帧；界面的「接口习惯」下拉用它）
    pub id: &'static str,
    /// 人读名（日志与探测回执用；界面文案在前端另有表）
    pub label: &'static str,
    /// 按地址识别用：主机名（或 `主机:端口`）后缀。空 = 只能显式选择
    pub hosts: &'static [&'static str],
    /// 思考开关形态；个别模型线不同见 `model_rules`
    pub thinking: ThinkingDialect,
    /// 认强度参数（`reasoning_effort`）的模型名前缀（不分大小写）；**空 = 全部模型**
    pub effort_models: &'static [&'static str],
    /// 「低」档用的强度值；None = 不发强度参数
    pub effort_low: Option<&'static str>,
    /// 「高」档用的强度值；None = 不发
    pub effort_high: Option<&'static str>,
    /// 关不掉思考的模型名前缀：对这些模型，「关 / 低」都发「开 + 最低强度」——
    /// 传「关」上游直接报错
    pub forced_models: &'static [&'static str],
    /// 个别模型线的开关形态与默认不同（模型名前缀 → 形态）
    pub model_rules: &'static [(&'static str, ThinkingDialect)],
    pub reasoning_replay: ReasoningReplay,
    /// 流式帧里思考内容可能出现的字段名（按序取第一个非空的）。各家叫法不同：
    /// `reasoning_content`（国内各家、DeepSeek）、`reasoning`（vLLM 新版、Ollama）、
    /// `thinking`（Ollama 原生）
    pub reasoning_keys: &'static [&'static str],
    /// 正文里的 `<think>…</think>` 要不要拆成思考事件（没配思考解析器的本机推理服务
    /// 会把思考混在正文里）
    pub think_tags: bool,
    /// 全局兜底表之外的结束原因别名
    pub finish_reasons: &'static [(&'static str, FinishRule)],
    /// 文档化的错误码（信码：已知厂商的码语义精确，先于措辞与状态码）
    pub error_codes: &'static [CodeRule],
    /// 被上游拒收字段时是否现场学形态（只有通用兼容开；已知厂商的行为由画像
    /// 决定，不靠试错。但「该模型不支持思考参数」的一次性去掉对所有画像都生效）
    pub adaptive: bool,
}

impl ProviderProfile {
    /// 按模型名取开关形态（`model_rules` 优先）
    pub fn thinking_dialect(&self, model: &str) -> ThinkingDialect {
        let model = model.to_lowercase();
        self.model_rules
            .iter()
            .find(|(prefix, _)| model.starts_with(prefix))
            .map(|(_, dialect)| *dialect)
            .unwrap_or(self.thinking)
    }

    /// 该模型关不掉思考
    pub fn thinking_is_forced(&self, model: &str) -> bool {
        let model = model.to_lowercase();
        self.forced_models.iter().any(|p| model.starts_with(p))
    }

    /// 该模型认强度参数
    pub fn effort_applies(&self, model: &str) -> bool {
        let model = model.to_lowercase();
        self.effort_models.is_empty() || self.effort_models.iter().any(|p| model.starts_with(p))
    }

    /// 意图 → 该模型的强度参数值（None = 不发）
    pub fn effort_for(&self, model: &str, intent: ThinkingIntent) -> Option<&'static str> {
        if !self.effort_applies(model) {
            return None;
        }
        // 关不掉 = 厂商侧强制，或者这一家根本没有开关参数（Kimi K3、Ollama 只有强度）
        let cannot_switch_off =
            self.thinking_is_forced(model) || self.thinking_dialect(model).switch_param().is_none();
        match intent {
            // 关 / 低：关得掉 = 关掉就是最低档，不另给强度；关不掉的 = 最低强度
            // （两档在关得掉的模型上等价——没有比「关」更低的档）
            ThinkingIntent::Off | ThinkingIntent::Low => {
                cannot_switch_off.then_some(self.effort_low).flatten()
            }
            ThinkingIntent::Medium => None,
            ThinkingIntent::High => self.effort_high,
        }
    }

    /// 意图 → 顶层请求参数（顺序即发出顺序）。通用引擎照单全收；「被该模型拒收」
    /// 的去掉由 [`crate::RequestCompat`] 叠在上面
    pub fn thinking_params(
        &self,
        model: &str,
        intent: ThinkingIntent,
    ) -> Vec<(&'static str, serde_json::Value)> {
        let dialect = self.thinking_dialect(model);
        let forced = self.thinking_is_forced(model);
        let want_on = match intent {
            ThinkingIntent::Off | ThinkingIntent::Low => forced,
            ThinkingIntent::Medium | ThinkingIntent::High => true,
        };
        let mut out = Vec::new();
        match dialect {
            ThinkingDialect::None | ThinkingDialect::ReasoningEffort => {}
            ThinkingDialect::ThinkingType | ThinkingDialect::Adaptive => {
                out.push((
                    "thinking",
                    serde_json::json!({"type": if want_on { "enabled" } else { "disabled" }}),
                ));
            }
            ThinkingDialect::EnableThinking => {
                out.push(("enable_thinking", serde_json::json!(want_on)))
            }
            // 只用来关；开思考 = 不发（模板默认）
            ThinkingDialect::ChatTemplateKwarg => {
                if !want_on {
                    out.push((
                        "chat_template_kwargs",
                        serde_json::json!({"enable_thinking": false}),
                    ));
                }
            }
        }
        if let Some(level) = self.effort_for(model, intent) {
            out.push(("reasoning_effort", serde_json::json!(level)));
        }
        out
    }
}

/// 通用兼容画像的标识（认不出厂商、且用户没指定时的落点）
pub const GENERIC_ID: &str = "generic";

/// 通用兼容画像（注册表里必须有，启动即定）
pub fn generic() -> &'static ProviderProfile {
    by_id(GENERIC_ID).expect("通用兼容画像必须在注册表里")
}

/// 画像注册表。顺序即界面下拉的顺序（通用兼容固定在最后）
static REGISTRY: &[ProviderProfile] = &[
    zhipu::PROFILE,
    deepseek::PROFILE,
    qwen::PROFILE,
    kimi::PROFILE,
    doubao::PROFILE,
    siliconflow::PROFILE,
    ollama::PROFILE,
    vllm::PROFILE,
    openai::PROFILE,
    generic::PROFILE,
];

/// 全部画像
pub fn all() -> &'static [ProviderProfile] {
    REGISTRY
}

/// 按标识取画像；不认识返回 None（调用方降级）
pub fn by_id(profile_id: &str) -> Option<&'static ProviderProfile> {
    let id = profile_id.trim();
    REGISTRY.iter().find(|p| p.id == id)
}

/// 按地址识别：`authority` 是地址里的 `主机[:端口]`。规则命中 = 完全相等或以
/// `.规则` 结尾（`bigmodel.cn` 命中 `open.bigmodel.cn`，不会误伤 `notbigmodel.cn`）
pub fn infer(authority: &str) -> Option<&'static ProviderProfile> {
    let authority = authority.to_lowercase();
    REGISTRY.iter().find(|p| {
        p.hosts.iter().any(|rule| {
            let rule = rule.to_lowercase();
            authority == rule || authority.ends_with(&format!(".{rule}"))
        })
    })
}

/// 解析画像：显式声明优先 → 按地址识别 → 通用兼容。声明了但不认识的标识按没
/// 声明处理（旧配置、手改的文件、后续版本才加的厂商）
pub fn resolve(profile_id: &str, authority: &str) -> &'static ProviderProfile {
    by_id(profile_id)
        .or_else(|| infer(authority))
        .unwrap_or_else(|| by_id(GENERIC_ID).expect("通用兼容画像必须在注册表里"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn params(id: &str, model: &str, intent: ThinkingIntent) -> serde_json::Value {
        by_id(id)
            .unwrap()
            .thinking_params(model, intent)
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect::<serde_json::Map<String, serde_json::Value>>()
            .into()
    }

    /// 画像标识唯一、通用兼容在表里
    #[test]
    fn registry_is_well_formed() {
        let mut seen = std::collections::HashSet::new();
        for p in all() {
            assert!(seen.insert(p.id), "画像标识重复：{}", p.id);
            assert!(!p.id.is_empty() && !p.label.is_empty());
            for (prefix, _) in p.model_rules {
                assert!(!prefix.is_empty());
            }
            for rule in p.error_codes {
                assert!(!rule.code.trim().is_empty(), "{} 空错误码", p.id);
            }
        }
        assert!(by_id(GENERIC_ID).is_some());
        assert_eq!(all().last().unwrap().id, GENERIC_ID, "通用兼容固定在最后");
    }

    /// 显式声明优先；不认识的标识按没声明；认不出走通用兼容
    #[test]
    fn resolve_prefers_declaration_then_host() {
        assert_eq!(resolve("openai", "open.bigmodel.cn").id, "openai");
        assert_eq!(resolve("", "open.bigmodel.cn").id, "zhipu");
        assert_eq!(
            resolve("no-such-profile", "api.deepseek.com").id,
            "deepseek"
        );
        assert_eq!(resolve("", "example.internal").id, GENERIC_ID);
        assert_eq!(
            resolve("no-such-profile", "example.internal").id,
            GENERIC_ID
        );
        // 子域命中、相似域名不误伤
        assert_eq!(resolve("", "api.deepseek.com").id, "deepseek");
        assert_eq!(infer("notdeepseek.com"), None);
        // 通义的新旧域名都认
        assert_eq!(resolve("", "dashscope.aliyuncs.com").id, "qwen");
        assert_eq!(
            resolve("", "ws-abc.cn-beijing.maas.aliyuncs.com").id,
            "qwen"
        );
        // 本机地址按端口区分：11434 是 Ollama，别的端口不猜
        assert_eq!(resolve("", "localhost:11434").id, "ollama");
        assert_eq!(resolve("", "127.0.0.1:11434").id, "ollama");
        assert_eq!(resolve("", "localhost:8000").id, GENERIC_ID);
    }

    /// 智谱：thinking.type 开关；5.2 起带 reasoning_effort；5.4 / 5.3 关不掉——
    /// 「低」档发「开 + 最低强度」而不是「关」
    #[test]
    fn zhipu_thinking_levels() {
        // GLM-5.4：只能开，强度 low / max
        assert_eq!(
            params("zhipu", "glm-5.4", ThinkingIntent::Low),
            json!({"thinking": {"type": "enabled"}, "reasoning_effort": "low"})
        );
        assert_eq!(
            params("zhipu", "GLM-5.3-FLASH", ThinkingIntent::Off),
            json!({"thinking": {"type": "enabled"}, "reasoning_effort": "low"})
        );
        assert_eq!(
            params("zhipu", "glm-5.4", ThinkingIntent::Medium),
            json!({"thinking": {"type": "enabled"}})
        );
        assert_eq!(
            params("zhipu", "glm-5.4", ThinkingIntent::High),
            json!({"thinking": {"type": "enabled"}, "reasoning_effort": "max"})
        );
        // GLM-5.2：能关，也认强度
        assert_eq!(
            params("zhipu", "glm-5.2", ThinkingIntent::Low),
            json!({"thinking": {"type": "disabled"}})
        );
        assert_eq!(
            params("zhipu", "glm-5.2", ThinkingIntent::High),
            json!({"thinking": {"type": "enabled"}, "reasoning_effort": "max"})
        );
        // GLM-4.x：只有开关（没有 budget_tokens 这类子字段）
        assert_eq!(
            params("zhipu", "glm-4.7-flash", ThinkingIntent::Off),
            json!({"thinking": {"type": "disabled"}})
        );
        assert_eq!(
            params("zhipu", "glm-4.6", ThinkingIntent::High),
            json!({"thinking": {"type": "enabled"}})
        );
        assert_eq!(zhipu::PROFILE.reasoning_replay, ReasoningReplay::Keep);
    }

    /// DeepSeek：默认开；强度 low / max；带工具时历史思考必带 → 缺了补占位
    #[test]
    fn deepseek_thinking_levels() {
        assert_eq!(
            params("deepseek", "deepseek-v4-pro", ThinkingIntent::Off),
            json!({"thinking": {"type": "disabled"}})
        );
        assert_eq!(
            params("deepseek", "deepseek-v4-pro", ThinkingIntent::Medium),
            json!({"thinking": {"type": "enabled"}})
        );
        assert_eq!(
            params("deepseek", "deepseek-v4-pro", ThinkingIntent::High),
            json!({"thinking": {"type": "enabled"}, "reasoning_effort": "max"})
        );
        assert_eq!(
            params("deepseek", "deepseek-v4-pro", ThinkingIntent::Low),
            json!({"thinking": {"type": "disabled"}})
        );
        assert_eq!(deepseek::PROFILE.reasoning_replay, ReasoningReplay::KeepPad);
    }

    /// 通义：非标准顶层参数 enable_thinking；托管的强制思考模型不给 false
    #[test]
    fn qwen_thinking_levels() {
        assert_eq!(
            params("qwen", "qwen3.6-plus", ThinkingIntent::Low),
            json!({"enable_thinking": false})
        );
        assert_eq!(
            params("qwen", "qwen3.6-plus", ThinkingIntent::Medium),
            json!({"enable_thinking": true})
        );
        assert_eq!(
            params("qwen", "qwen3.6-plus", ThinkingIntent::High),
            json!({"enable_thinking": true})
        );
        assert_eq!(
            params("qwen", "glm-5.3", ThinkingIntent::Low),
            json!({"enable_thinking": true})
        );
    }

    /// Kimi：K3 系列只有 reasoning_effort；k2.6 是 thinking.type
    #[test]
    fn kimi_thinking_levels() {
        assert_eq!(
            params("kimi", "kimi-k3.1-pro", ThinkingIntent::Low),
            json!({"reasoning_effort": "low"})
        );
        assert_eq!(
            params("kimi", "kimi-k3.1-pro", ThinkingIntent::Medium),
            json!({})
        );
        assert_eq!(
            params("kimi", "kimi-k3.1-pro", ThinkingIntent::High),
            json!({"reasoning_effort": "max"})
        );
        assert_eq!(
            params("kimi", "kimi-k2.6", ThinkingIntent::Low),
            json!({"thinking": {"type": "disabled"}})
        );
        assert_eq!(
            params("kimi", "kimi-k2.6", ThinkingIntent::Medium),
            json!({"thinking": {"type": "enabled"}})
        );
    }

    /// 其余各家
    #[test]
    fn other_profiles_thinking_levels() {
        // 豆包：只有开关，强度参数哪些模型认未核实 → 不发
        assert_eq!(
            params("doubao", "doubao-seed-2-1-pro", ThinkingIntent::Low),
            json!({"thinking": {"type": "disabled"}})
        );
        assert_eq!(
            params("doubao", "doubao-seed-2-1-pro", ThinkingIntent::High),
            json!({"thinking": {"type": "enabled"}})
        );
        // 硅基流动
        assert_eq!(
            params("siliconflow", "Qwen/Qwen3-235B-A22B", ThinkingIntent::Low),
            json!({"enable_thinking": false})
        );
        assert_eq!(
            params("siliconflow", "Qwen/Qwen3-235B-A22B", ThinkingIntent::High),
            json!({"enable_thinking": true})
        );
        // Ollama：档位名是模型自定义的别名
        assert_eq!(
            params("ollama", "qwen3:8b", ThinkingIntent::Off),
            json!({"reasoning_effort": "none"})
        );
        assert_eq!(
            params("ollama", "qwen3:8b", ThinkingIntent::Medium),
            json!({})
        );
        assert_eq!(
            params("ollama", "qwen3:8b", ThinkingIntent::High),
            json!({"reasoning_effort": "high"})
        );
        // vLLM：只发「关」
        assert_eq!(
            params("vllm", "Qwen/Qwen3-32B", ThinkingIntent::Low),
            json!({"chat_template_kwargs": {"enable_thinking": false}})
        );
        assert_eq!(
            params("vllm", "Qwen/Qwen3-32B", ThinkingIntent::High),
            json!({})
        );
        // OpenAI 标准：什么都不发
        assert_eq!(params("openai", "gpt-5", ThinkingIntent::High), json!({}));
        assert_eq!(openai::PROFILE.reasoning_replay, ReasoningReplay::Strip);
        // 通用兼容：沿用智谱形态；去掉此前「高」档带的 budget_tokens（不是任何一家的字段）
        assert_eq!(
            params(GENERIC_ID, "m", ThinkingIntent::Low),
            json!({"thinking": {"type": "disabled"}})
        );
        assert_eq!(
            params(GENERIC_ID, "m", ThinkingIntent::High),
            json!({"thinking": {"type": "enabled"}})
        );
        assert!(generic::PROFILE.adaptive);
        assert_eq!(generic::PROFILE.reasoning_replay, ReasoningReplay::Adaptive);
    }
}
