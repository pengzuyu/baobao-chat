//! 执行模型档位（D57 v4 §2）：项目助手按工作性质给 worker 选模型。
//!
//! 档位是**语义**，不是型号：助手说「这个任务要深推理」而不是「用 qwen-max」。具体
//! 型号由用户配的模型池（壳侧 project.json 的 `modelPool`）决定，缺省跟随会话模型。
//! 因此项目进化不引入新的供应商配置——只用用户已有的模型清单。

/// 一个执行档位
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelProfile {
    /// 档位标识（场景段与派工参数里用的词）
    pub id: &'static str,
    /// 中文名（界面与汇报用）
    pub label: &'static str,
    /// 适合什么工作（写进场景段，供助手判断该指定哪一档）
    pub usage: &'static str,
}

/// 四档（顺序即展示顺序）
pub const PROFILES: [ModelProfile; 4] = [
    ModelProfile {
        id: "strong",
        label: "深推理",
        usage: "复杂缺陷定位、架构取舍、方案设计、向用户解释机制",
    },
    ModelProfile {
        id: "balanced",
        label: "常规执行",
        usage: "普通代码调查、证据汇总、按四段式写提案",
    },
    ModelProfile {
        id: "fast",
        label: "快速执行",
        usage: "目标已经明确的编码、补测试、整理文档、写进展摘要",
    },
    ModelProfile {
        id: "review",
        label: "独立评审",
        usage: "对已定稿的提案或已完成的改动做反方评审（尽量不用实施者的同一个模型）",
    },
];

/// 按 id 查档位
pub fn profile(id: &str) -> Option<&'static ModelProfile> {
    PROFILES.iter().find(|p| p.id == id)
}

/// 模型引用是否形态合法：`p:<供应商 ID>:<上游模型名>`（与 bbrt-aigw 同构，本 crate
/// 不依赖它，只做形态判定；能不能解析由执行侧拿注册表判断）。
pub fn looks_like_model_ref(text: &str) -> bool {
    let Some(rest) = text.strip_prefix("p:") else {
        return false;
    };
    matches!(rest.split_once(':'), Some((id, model)) if !id.is_empty() && !model.is_empty())
}

/// 场景段的「执行模型池」说明：档位→用途，模型引用怎么写、不填怎么办。
pub fn dispatch_note() -> String {
    let lines = PROFILES
        .iter()
        .map(|p| format!("- {}（{}）：{}", p.id, p.label, p.usage))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "\n\nExecution models: spawn_subagents accepts an optional `model` per task \
         (a model ref `p:<provider-id>:<model-name>` exactly as listed in the 【执行模型池】 \
         block of your first message). Pick the cheapest profile that can do the job — \
         already-decided coding, test writing and summarizing are `fast` work; open-ended \
         investigation is `balanced`; architecture trade-offs and hard root-cause analysis \
         are `strong`; an independent review should use `review` (a different model than the \
         implementer's). Leave `model` unset to follow the session model; never invent a ref \
         that the block does not list.\n{lines}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_cover_the_four_ids_in_order() {
        let ids: Vec<&str> = PROFILES.iter().map(|p| p.id).collect();
        assert_eq!(ids, vec!["strong", "balanced", "fast", "review"]);
        assert!(profile("fast").is_some());
        assert!(profile("turbo").is_none());
    }

    #[test]
    fn model_ref_shape_is_checked_not_guessed() {
        assert!(looks_like_model_ref("p:zhipu:glm-4-flash"));
        assert!(!looks_like_model_ref("glm-4-flash"));
        assert!(!looks_like_model_ref("p::glm-4"));
        assert!(!looks_like_model_ref("p:zhipu:"));
        assert!(!looks_like_model_ref(""));
    }

    #[test]
    fn dispatch_note_names_every_profile_and_the_ref_shape() {
        let note = dispatch_note();
        for p in PROFILES {
            assert!(note.contains(p.id), "缺少档位 {}", p.id);
            assert!(note.contains(p.usage), "缺少用途 {}", p.id);
        }
        assert!(note.contains("p:<provider-id>:<model-name>"));
        assert!(note.contains("never invent a ref"));
    }
}
