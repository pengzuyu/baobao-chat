//! 模型注册表（2026-12-06 停用服务端 AI 网关、改为每人自配供应商）。
//!
//! 宿主（桌面壳）把用户在设置页配置的供应商清单经 stdin 通知帧 `model.providers`
//! 整代下发，运行时按模型引用解析出「打哪个地址、用哪把密钥」。
//!
//! - 模型引用形态不变：`p:<供应商ID>:<模型>`。本地供应商 ID 是 uuid，不沿用服务端
//!   时代的数字 ID——旧会话里的 `p:1:glm-5.3` 解析不到，按失效处理（否则会被解析成
//!   本地另一个供应商，把对话发给用户没选的地方）。
//! - 空串 = 本地默认模型（`defaultModel`）。会话未指定模型、压缩摘要/看图等内部辅助
//!   调用都用它。
//! - 密钥与地址在同一条 [`ProviderEntry`] 里，解析结果整体返回——不存在「密钥发往
//!   别家主机」的组合可能（参考 hermes-agent 的凭据-主机绑定教训：它靠额外的白名单
//!   才做到，我们靠数据结构）。
//!
//! 明文：供应商配置与密钥由用户选择明文保存在本机（2026-12-06 拍板），运行时只在
//! 内存持有，不写盘、不进日志（日志里对密钥做掩码，见 client.rs）。

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};

use crate::classify::ErrorKind;
use crate::error::AigwError;
use crate::profile::ProviderProfile;

/// 供应商下的一个模型（`label` 是界面显示名，可为空）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderModel {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// 一个供应商（OpenAI 兼容）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderEntry {
    pub id: String,
    pub name: String,
    /// OpenAI 兼容根地址，**需自带版本路径**（如 `https://api.deepseek.com/v1`、
    /// 智谱 `https://open.bigmodel.cn/api/paas/v4`）——运行时不自动补 `/v1`
    pub base_url: String,
    /// 用户 API Key，明文（`models` 请求与对话请求都带 `Authorization: Bearer`）
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub models: Vec<ProviderModel>,
    /// 接口习惯（画像标识）。空 = 按地址识别；见 `profile/mod.rs`
    #[serde(default)]
    pub profile: String,
}

impl ProviderEntry {
    /// 地址里的 `主机[:端口]`（不含路径）——按地址识别画像用
    fn authority(&self) -> &str {
        let after_scheme = self
            .base_url
            .split_once("://")
            .map(|(_, rest)| rest)
            .unwrap_or(&self.base_url);
        after_scheme.split('/').next().unwrap_or(after_scheme)
    }

    /// 地址里的主机名（错误卡与日志只显示主机，不显示完整地址与密钥）
    pub fn host(&self) -> &str {
        let authority = self.authority();
        // [::1]:8080 → [::1]
        match authority.rsplit_once(':') {
            Some((host, _)) if !host.contains(']') => host,
            _ => authority,
        }
    }

    /// 这家供应商按哪个画像处理：用户声明优先，否则按地址识别，都不中是通用兼容
    pub fn profile(&self) -> &'static ProviderProfile {
        crate::profile::resolve(&self.profile, self.authority())
    }
}
/// 注册表（一整代供应商清单 + 默认模型引用）
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRegistry {
    #[serde(default)]
    pub providers: Vec<ProviderEntry>,
    /// 本地默认模型引用（`p:<id>:<model>`）；None = 用户还没配
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
}

/// 解析成功的目标：发往哪个地址、用哪把密钥、上游模型名是什么
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedModel {
    pub provider_id: String,
    pub provider_name: String,
    pub base_url: String,
    pub api_key: String,
    /// 上游模型名（引用的第三段）
    pub model: String,
    /// 这家供应商的接口习惯（解析供应商记录时定下）
    pub profile: &'static ProviderProfile,
}

impl ResolvedModel {
    pub fn host(&self) -> String {
        ProviderEntry {
            id: String::new(),
            name: String::new(),
            base_url: self.base_url.clone(),
            api_key: String::new(),
            models: vec![],
            profile: String::new(),
        }
        .host()
        .to_string()
    }
}

/// 模型引用是否形态合法（`p:<非空ID>:<非空模型>`）；空串是合法的「默认」
pub fn is_model_ref(text: &str) -> bool {
    text.is_empty() || parse_model_ref(text).is_some()
}

/// 拆模型引用为（供应商 ID, 上游模型名）
pub fn parse_model_ref(text: &str) -> Option<(&str, &str)> {
    let rest = text.strip_prefix("p:")?;
    let (id, model) = rest.split_once(':')?;
    if id.is_empty() || model.is_empty() {
        return None;
    }
    Some((id, model))
}

impl ModelRegistry {
    /// 解析模型引用。空串取默认模型；引用不到（供应商已删、旧数字 ID、未配置）
    /// 返回 [`AigwError::NotConfigured`]——调用方据此回落默认或引导用户去配置。
    pub fn resolve(&self, model_ref: &str) -> Result<ResolvedModel, AigwError> {
        let effective = if model_ref.is_empty() {
            self.default_model.as_deref().ok_or_else(|| {
                // 说明留空：类别短语本身就是「尚未配置模型供应商」，重复一遍读起来
                // 是两遍同句
                not_configured(if self.providers.is_empty() {
                    ""
                } else {
                    "尚未设置默认模型"
                })
            })?
        } else {
            model_ref
        };
        let (id, model) = parse_model_ref(effective).ok_or_else(|| {
            not_configured(format!(
                "模型引用无效（应为 p:<供应商ID>:<模型>）：{effective}"
            ))
        })?;
        let provider = self
            .providers
            .iter()
            .find(|p| p.id == id)
            .ok_or_else(|| not_configured(format!("供应商「{id}」不存在（可能已被删除）")))?;
        if provider.base_url.trim().is_empty() {
            return Err(not_configured(format!(
                "供应商「{}」没有填写接口地址",
                provider.name
            )));
        }
        Ok(ResolvedModel {
            provider_id: provider.id.clone(),
            provider_name: provider.name.clone(),
            base_url: provider.base_url.trim().trim_end_matches('/').to_string(),
            api_key: provider.api_key.trim().to_string(),
            model: model.to_string(),
            profile: provider.profile(),
        })
    }

    /// 引用是否指向当前清单里的供应商（会话开始前的失效自愈用；空串恒有效）
    pub fn is_resolvable(&self, model_ref: &str) -> bool {
        self.resolve(model_ref).is_ok()
    }

    fn index(&self) -> HashMap<&str, &ProviderEntry> {
        self.providers.iter().map(|p| (p.id.as_str(), p)).collect()
    }

    /// 清单是否有效：供应商 ID 唯一且非空、默认模型引用能解析到。返回首个问题的说明。
    pub fn validate(&self) -> Result<(), String> {
        let mut seen = std::collections::HashSet::new();
        for p in &self.providers {
            if p.id.trim().is_empty() {
                return Err("供应商 ID 不能为空".into());
            }
            if !seen.insert(p.id.as_str()) {
                return Err(format!("供应商 ID 重复：{}", p.id));
            }
        }
        if let Some(default) = &self.default_model {
            let _ = self.index();
            self.resolve(default)
                .map_err(|e| format!("默认模型无效：{e}"))?;
        }
        Ok(())
    }
}

/// 共享句柄：`model.providers` 帧到达时整代替换，各处读取方拿同一份
pub type ModelRegistryHandle = Arc<RwLock<ModelRegistry>>;

/// 新建空注册表句柄（未配置任何供应商）
pub fn new_registry() -> ModelRegistryHandle {
    Arc::new(RwLock::new(ModelRegistry::default()))
}

/// 整代替换注册表内容（`model.providers` 帧）
pub fn replace_registry(handle: &ModelRegistryHandle, registry: ModelRegistry) {
    if let Ok(mut guard) = handle.write() {
        *guard = registry;
    }
}

/// 读取注册表快照
pub fn snapshot_registry(handle: &ModelRegistryHandle) -> ModelRegistry {
    handle.read().map(|g| g.clone()).unwrap_or_default()
}

/// 密钥掩码（日志用）：短于 12 字符整体掩掉，否则保留前 4 后 4
pub fn mask_key(key: &str) -> String {
    let chars: Vec<char> = key.chars().collect();
    if chars.len() < 12 {
        return "***".to_string();
    }
    format!(
        "{}…{}",
        chars[..4].iter().collect::<String>(),
        chars[chars.len() - 4..].iter().collect::<String>()
    )
}

/// 把文本里出现的密钥原值替换成掩码——上游报错有时会回显密钥片段，错误卡与
/// 日志不能原样带出。按已知密钥精确替换，比按前缀猜更可靠。真实密钥远长于 8 个
/// 字符；更短的「密钥」不做替换（误伤普通文本的风险大于泄露风险）。
pub fn redact_key(text: &str, key: &str) -> String {
    if key.chars().count() < 8 {
        return text.to_string();
    }
    text.replace(key, &mask_key(key))
}

fn not_configured(message: impl Into<String>) -> AigwError {
    AigwError::local(ErrorKind::NotConfigured, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry() -> ModelRegistry {
        ModelRegistry {
            providers: vec![
                ProviderEntry {
                    id: "a1".into(),
                    name: "智谱".into(),
                    base_url: "https://open.bigmodel.cn/api/paas/v4/".into(),
                    api_key: " k1 ".into(),
                    models: vec![ProviderModel {
                        id: "glm-5.4".into(),
                        label: None,
                    }],
                    profile: String::new(),
                },
                ProviderEntry {
                    id: "b2".into(),
                    name: "本地".into(),
                    base_url: "http://127.0.0.1:11434/v1".into(),
                    api_key: String::new(),
                    models: vec![],
                    profile: String::new(),
                },
            ],
            default_model: Some("p:a1:glm-5.4".into()),
        }
    }

    /// 解析结果带画像：没声明按地址识别；声明优先（即使地址指向别家）；不认识的
    /// 声明按没声明处理
    #[test]
    fn resolve_carries_profile() {
        let mut r = registry();
        assert_eq!(r.resolve("p:a1:glm-5.4").unwrap().profile.id, "zhipu");
        // 本机 11434 端口 = Ollama
        assert_eq!(r.providers[1].profile().id, "ollama");

        // 声明优先：聚合网关挂在智谱域名下但按 OpenAI 习惯
        r.providers[0].profile = "openai".into();
        assert_eq!(r.resolve("p:a1:glm-5.4").unwrap().profile.id, "openai");
        // 不认识的声明：回落到按地址识别
        r.providers[0].profile = "no-such".into();
        assert_eq!(r.resolve("p:a1:glm-5.4").unwrap().profile.id, "zhipu");
    }

    #[test]
    fn resolve_ref_and_default() {
        let r = registry();
        let direct = r.resolve("p:a1:glm-4.7").unwrap();
        assert_eq!(direct.provider_name, "智谱");
        assert_eq!(direct.model, "glm-4.7");
        // 尾随斜杠与密钥两端空白被规整
        assert_eq!(direct.base_url, "https://open.bigmodel.cn/api/paas/v4");
        assert_eq!(direct.api_key, "k1");
        let default = r.resolve("").unwrap();
        assert_eq!(default.model, "glm-5.4");
        assert_eq!(default.host(), "open.bigmodel.cn");
        assert_eq!(r.resolve("p:b2:x").unwrap().host(), "127.0.0.1");
    }

    #[test]
    fn stale_and_invalid_refs_are_not_configured() {
        let r = registry();
        // 旧服务端数字 ID：解析不到（不会误路由到别的供应商）
        assert!(
            matches!(r.resolve("p:1:glm-5.3"), Err(AigwError::Rejected(c)) if c.kind == ErrorKind::NotConfigured)
        );
        assert!(
            matches!(r.resolve("bbc-default"), Err(AigwError::Rejected(c)) if c.kind == ErrorKind::NotConfigured)
        );
        assert!(
            matches!(r.resolve("p:a1:"), Err(AigwError::Rejected(c)) if c.kind == ErrorKind::NotConfigured)
        );
        assert!(!r.is_resolvable("p:1:glm-5.3"));
        assert!(r.is_resolvable(""));
    }

    #[test]
    fn no_default_when_unconfigured() {
        let r = ModelRegistry::default();
        assert!(
            matches!(r.resolve(""), Err(AigwError::Rejected(c)) if c.kind == ErrorKind::NotConfigured)
        );
        assert!(r.validate().is_ok());
    }

    #[test]
    fn wire_shape_is_camel_case_and_tolerates_missing_optionals() {
        let r = registry();
        let json = serde_json::to_string(&r).unwrap();
        assert!(json.contains("\"baseUrl\""));
        assert!(json.contains("\"defaultModel\""));
        assert!(json.contains("\"apiKey\":\" k1 \""));
        let parsed: ModelRegistry = serde_json::from_str(
            r#"{"providers":[{"id":"x","name":"n","baseUrl":"http://h/v1"}]}"#,
        )
        .unwrap();
        assert_eq!(parsed.providers[0].api_key, "");
        assert!(parsed.providers[0].models.is_empty());
        assert!(parsed.default_model.is_none());
    }

    #[test]
    fn validate_catches_duplicates_and_broken_default() {
        let mut r = registry();
        r.providers.push(r.providers[0].clone());
        assert!(r.validate().unwrap_err().contains("重复"));
        let mut r = registry();
        r.default_model = Some("p:zz:m".into());
        assert!(r.validate().unwrap_err().contains("默认模型无效"));
    }

    #[test]
    fn key_masking_and_redaction() {
        assert_eq!(mask_key("short"), "***");
        assert_eq!(mask_key("sk-abcdefghij1234"), "sk-a…1234");
        let key = "sk-abcdefghij1234";
        assert_eq!(
            redact_key("Incorrect API key provided: sk-abcdefghij1234", key),
            "Incorrect API key provided: sk-a…1234"
        );
        // 太短的密钥不替换（避免把常见子串替换掉）
        assert_eq!(redact_key("abcdefg in text", "abcdefg"), "abcdefg in text");
        // 长密钥即使整体掩掉（不足 12 字符）也要替换掉原值
        assert_eq!(redact_key("key abcdefghi end", "abcdefghi"), "key *** end");
    }
}
