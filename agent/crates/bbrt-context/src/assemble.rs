//! 上下文组装（D11 §2.3 assemble.rs + §5.1 弹性规则）。
//!
//! 上下文组装（D11 §2.3 assemble.rs + §5.1 弹性规则）。
//!
//! 五个区块：system / 技能 / 项目 / 记忆索引 / 会话历史（含工具结果）。
//! - 文本区块超自身预算即截断（尾部 `…[truncated]` 标注）；
//! - 弹性让渡：技能、项目两块未用满的余量让渡给历史（system 与记忆索引
//!   不让渡）；工具结果随历史单源计量后（2026-12-02，见 budget.rs）§5.1 原分给
//!   独立工具结果区块的 30% 也在历史预算里；
//! - 历史自最新一轮向前整轮装填（保持后缀连续，不"跳轮"），仅剩单轮且超预算时
//!   就地截断该轮；
//! - 任何区块不得挤占 T_out：全部区块预算合计 = T_ctx，组装结果 est_tokens ≤ T_ctx。

use serde::{Deserialize, Serialize};

use crate::budget::{block_budgets, estimate_tokens, BudgetConfig};
use crate::truncate::fit_text;
use crate::types::{Round, ToolCallRecord};

/// 组装输入（借用视图：调用方持有原文，组装产出裁剪后的 Owned 副本）
#[derive(Debug, Clone, Copy)]
pub struct AssembleParts<'a> {
    /// 系统提示词
    pub system: &'a str,
    /// 技能描述（命中技能的拼装文本）
    pub skills: &'a str,
    /// 项目上下文（AGENTS.md + 关键文件 map + git 摘要等拼装文本）
    pub project: &'a str,
    /// 记忆索引（D15 双轨记忆的索引段）
    pub memory_index: &'a str,
    /// 会话历史（时间升序；工具结果以 [`Round::Tool`] 在其中）
    pub history: &'a [Round],
    /// 历史粗估的校准系数 = 上游真实 prompt tokens ÷ 同一请求粗估（会话层每次
    /// 响应后更新；无 usage 时 1.0）。历史装填预算按其缩放：粗估高估（系数 <1）
    /// 时不把真实还没超预算的轮次丢掉，粗估低估（>1）时不装到真实超窗口——
    /// 压缩判定（[`crate::BudgetReport::needs_compaction_at`]）用的是同一系数，
    /// 两处口径须一致，否则「判定不压、组装却裁」。非正/非有限按 1.0
    pub calibration: f64,
}

/// 组装产物（各区块裁剪后的最终形态 + 总估算）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Assembled {
    /// 裁剪后的系统提示词
    pub system: String,
    /// 裁剪后的技能段
    pub skills: String,
    /// 裁剪后的项目上下文段
    pub project: String,
    /// 裁剪后的记忆索引段
    pub memory_index: String,
    /// 保留的历史轮次（原时间序的连续后缀；单轮超预算时可能被就地截断）
    pub history: Vec<Round>,
    /// 全部区块 token 估算合计（≤ T_ctx）
    pub est_tokens: usize,
    /// 任一区块发生截断/丢弃即为 true
    pub truncated: bool,
}

/// 组装上下文：区块截断 + 弹性让渡 + 历史装填。
pub fn assemble(cfg: &BudgetConfig, parts: AssembleParts) -> Assembled {
    let bb = block_budgets(cfg);

    // 1) 文本区块：超自身预算即截断（尾部 …[truncated] 标注）
    let (system, sys_t) = fit_block(parts.system, bb.system);
    let (skills, skill_t) = fit_block(parts.skills, bb.skills);
    let (project, proj_t) = fit_block(parts.project, bb.project);
    let (memory_index, mem_t) = fit_block(parts.memory_index, bb.memory_index);

    // 2) 弹性让渡（§5.1）：技能/项目未用满的余量让渡给历史。工具结果已随历史
    //    单源计量（budget.rs：独立区块预算恒 0），余量随之全归历史——原按 4:3
    //    分给两个独立区块，现在 3/7 那份若仍单列就白白浪费
    let leftover =
        (bb.skills - estimate_tokens(&skills)) + (bb.project - estimate_tokens(&project));
    // 历史预算按校准系数缩放（见 AssembleParts::calibration）：预算本身是真实 token
    // 口径，而轮次 est 是粗估——系数 <1 时粗估偏大，同样的预算该装下更多轮
    let k = if parts.calibration.is_finite() && parts.calibration > 0.0 {
        parts.calibration
    } else {
        1.0
    };
    let history_budget = ((bb.history + leftover) as f64 / k) as usize;

    // 3) 历史装填（自最新向前；整轮优先）
    let (history, hist_t) = pack_rounds(parts.history, history_budget);

    // 4) 总估算：五区块求和（区块预算合计 = T_ctx，故 est_tokens ≤ T_ctx，不挤占 T_out）
    let est_tokens = estimate_tokens(&system)
        + estimate_tokens(&skills)
        + estimate_tokens(&project)
        + estimate_tokens(&memory_index)
        + history.iter().map(Round::est_tokens).sum::<usize>();

    Assembled {
        system,
        skills,
        project,
        memory_index,
        history,
        est_tokens,
        truncated: sys_t || skill_t || proj_t || mem_t || hist_t,
    }
}

/// 文本区块截断：预算内原样克隆；超预算 fit_text（带尾标注）
fn fit_block(text: &str, budget: usize) -> (String, bool) {
    if estimate_tokens(text) <= budget {
        (text.to_string(), false)
    } else {
        (fit_text(text, budget), true)
    }
}

/// 历史装填：自最新一轮向前整轮累加，装不下即停（更旧轮次被丢弃；保持后缀连续
/// 不跳轮）。最新单轮即超预算时就地截断该轮——丢掉最新一轮不可接受。
fn pack_rounds(history: &[Round], budget: usize) -> (Vec<Round>, bool) {
    let mut kept_rev: Vec<Round> = Vec::new();
    let mut used = 0usize;
    let mut truncated = false;
    for r in history.iter().rev() {
        let est = r.est_tokens();
        if used + est <= budget {
            used += est;
            kept_rev.push(r.clone());
        } else if kept_rev.is_empty() {
            // 单轮超预算：截断保留（est(r) > budget 必然发生截断）
            let fitted = fit_round(r, budget);
            truncated = true;
            used += fitted.est_tokens();
            kept_rev.push(fitted);
        } else {
            truncated = true; // 更旧轮次被丢弃
            break;
        }
    }
    kept_rev.reverse();
    (kept_rev, truncated)
}

/// 单轮就地截断：id/name 等协议回填必需的小字段保留，可变文本（content /
/// args_digest / summary）按占比分配预算；结果 est ≤ max（小字段先天超预算的
/// 极端配置除外，由上层 OverLimit 兜底）。
fn fit_round(r: &Round, max: usize) -> Round {
    if r.est_tokens() <= max {
        return r.clone();
    }
    match r {
        Round::User {
            content,
            attachments,
        } => {
            // 附件标记整份保留（路径/图片估算是固定开销）：只截文本
            let fixed: usize = attachments.iter().map(|a| a.est_tokens()).sum();
            Round::User {
                content: fit_text(content, max.saturating_sub(fixed)),
                attachments: attachments.clone(),
            }
        }
        Round::Tool {
            call_id,
            name,
            summary,
        } => {
            // call_id/name 为回填必需字段：先扣除其开销，剩余给 summary
            let fixed = estimate_tokens(call_id) + estimate_tokens(name);
            let budget = max.saturating_sub(fixed);
            Round::Tool {
                call_id: call_id.clone(),
                name: name.clone(),
                summary: fit_text(summary, budget),
            }
        }
        Round::Assistant {
            content,
            tool_calls,
            thinking,
        } => {
            // 回传字段不裁剪（2026-12-05）：原始参数与思考逐字节原样——arguments
            // 是模型自己给过的合法参数，reasoning 改写会破坏上游的交错思考约定。
            // 两者计入固定开销，可裁的仍只有 content 与展示摘要 args_digest
            let fixed: usize = tool_calls
                .iter()
                .map(|c| {
                    estimate_tokens(&c.id)
                        + estimate_tokens(&c.name)
                        + estimate_tokens(&c.arguments)
                })
                .sum::<usize>()
                + estimate_tokens(thinking);
            let free = max.saturating_sub(fixed);
            let content_est = estimate_tokens(content);
            let digest_est_total: usize = tool_calls
                .iter()
                .map(|c| estimate_tokens(&c.args_digest))
                .sum();
            let var_total = content_est + digest_est_total;
            if var_total == 0 {
                // 无可变文本：仅保留小字段
                return Round::Assistant {
                    content: content.clone(),
                    tool_calls: tool_calls.clone(),
                    thinking: thinking.clone(),
                };
            }
            // 按占比分配：digest 取整份额，余量归 content（保证 Σ ≤ free）
            // var_total > 0（上方早退保证），digest_est_total 为 0 时份额自然为 0
            let digest_budget_total = free * digest_est_total / var_total;
            let content_budget = free - digest_budget_total;
            let new_calls = tool_calls
                .iter()
                .map(|c| {
                    // 分母取 max(1)：digest 总估算为 0 时分子亦为 0，结果仍为 0
                    let alloc = digest_budget_total * estimate_tokens(&c.args_digest)
                        / digest_est_total.max(1);
                    ToolCallRecord {
                        id: c.id.clone(),
                        name: c.name.clone(),
                        args_digest: fit_text(&c.args_digest, alloc),
                        arguments: c.arguments.clone(),
                    }
                })
                .collect();
            Round::Assistant {
                content: fit_text(content, content_budget),
                tool_calls: new_calls,
                thinking: thinking.clone(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// est 恰为 tokens 的 User 轮（尾部 4 字符标记便于识别）
    fn round_est(tag: &str, tokens: usize) -> Round {
        Round::User {
            content: format!("{}{}", "a".repeat((tokens - 1) * 4), tag),
            attachments: Vec::new(),
        }
    }

    /// est 恰为 tokens 的工具结果轮（call_id/name 小字段一并计入）
    fn tool_est(tag: &str, tokens: usize) -> Round {
        Round::Tool {
            call_id: "c1".to_string(),     // 1
            name: "read_file".to_string(), // 3
            summary: format!("{}{}", "x".repeat((tokens - 5) * 4), tag),
        }
    }

    /// 占满技能+项目预算的输入（让渡余量 = 0）
    fn full_static_parts<'a>(
        system: &'a str,
        skills: &'a str,
        project: &'a str,
    ) -> AssembleParts<'a> {
        AssembleParts {
            system,
            skills,
            project,
            memory_index: "",
            history: &[],
            calibration: 1.0,
        }
    }

    // 窗口 10k → T_ctx 9000：system/skills 450、project/memory 900、历史 6300
    // （40% + 工具结果 30%）、工具结果独立区块 0

    #[test]
    fn 组装_预算内全量保留() {
        let cfg = BudgetConfig {
            window_tokens: 10_000,
        };
        let mut history: Vec<Round> = (0..8).map(|i| round_est(&format!("t{i}"), 500)).collect();
        history.push(tool_est("r", 7)); // 工具结果以 Round::Tool 随历史
        let out = assemble(
            &cfg,
            AssembleParts {
                system: "sys", // est 1
                skills: "",
                project: "abc", // est 1
                memory_index: "",
                history: &history,
                calibration: 1.0,
            },
        );
        assert!(!out.truncated);
        assert_eq!(out.history.len(), 9);
        // est = system 1 + skills 0 + project 1 + memory 0 + history 4000 + tool 7
        assert_eq!(out.est_tokens, 4_009);
        // 预算合计 = T_ctx = 9000
        assert!(out.est_tokens <= cfg.t_ctx_tokens());
    }

    #[test]
    fn 组装_弹性让渡_技能项目余量全给历史() {
        let cfg = BudgetConfig {
            window_tokens: 10_000,
        };
        // b_skill=450、b_proj=900；skills 空、project est 1 → 余量 450+899=1349
        // 历史预算 6300+1349=7649（原按 4:3 分给历史与独立工具结果区块）
        // 历史 14 轮 × 500 = 7000 > 6300（无让渡装不下）≤ 7649（让渡后全保留）
        let history: Vec<Round> = (0..14).map(|i| round_est(&format!("t{i}"), 500)).collect();
        let out = assemble(
            &cfg,
            AssembleParts {
                system: "sys",
                skills: "",
                project: "abc",
                memory_index: "",
                history: &history,
                calibration: 1.0,
            },
        );
        assert!(!out.truncated);
        assert_eq!(out.history.len(), 14); // 让渡生效：7000 轮历史全保留
    }

    #[test]
    fn 组装_无让渡时历史丢弃最旧轮次() {
        let cfg = BudgetConfig {
            window_tokens: 10_000,
        };
        // 技能 est 恰 450、项目 est 恰 900：让渡余量 0 → 历史预算 6300
        let skills = "s".repeat(1_800);
        let project = "p".repeat(3_600);
        let history: Vec<Round> = (0..14)
            .map(|i| round_est(&format!("t{i:02}"), 500))
            .collect();
        let out = assemble(
            &cfg,
            AssembleParts {
                system: "sys",
                skills: &skills,
                project: &project,
                memory_index: "",
                history: &history,
                calibration: 1.0,
            },
        );
        assert!(out.truncated);
        assert_eq!(out.history.len(), 12); // 6000 ≤ 6300 < 6500
                                           // 保留的是连续后缀：最旧 t00/t01 被丢，t02..t13 保留
        assert!(matches!(&out.history[0], Round::User { content, .. } if content.ends_with("t02")));
        assert!(
            matches!(&out.history[11], Round::User { content, .. } if content.ends_with("t13"))
        );
        // est = 1 + 450 + 900 + 0 + 6000 = 7351
        assert_eq!(out.est_tokens, 7_351);
    }

    #[test]
    fn 组装_工具结果轮随历史装填_超预算丢最旧() {
        let cfg = BudgetConfig {
            window_tokens: 10_000,
        };
        // 工具结果不再是独立区块：以 Round::Tool 走同一条历史装填路径——
        // 自最新向前整轮累加，装不下即停，保住后缀连续（工具结果与其调用的
        // 配对关系不被拆散）
        let skills = "s".repeat(1_800);
        let project = "p".repeat(3_600); // 让渡余量 0 → 历史预算 6300
        let history: Vec<Round> = (1..=10).map(|i| tool_est(&format!("c{i}"), 800)).collect(); // 10 × 800 = 8000 > 6300
        let out = assemble(
            &cfg,
            AssembleParts {
                system: "",
                skills: &skills,
                project: &project,
                memory_index: "",
                history: &history,
                calibration: 1.0,
            },
        );
        assert!(out.truncated);
        // 自最新向前：800×7=5600 ≤ 6300 < 6400 → 保留 c4..c10
        assert_eq!(out.history.len(), 7);
        assert!(matches!(&out.history[0], Round::Tool { summary, .. } if summary.ends_with("c4")));
        assert!(matches!(&out.history[6], Round::Tool { summary, .. } if summary.ends_with("c10")));
    }

    #[test]
    fn 组装_文本区块超预算截断带标注() {
        let cfg = BudgetConfig {
            window_tokens: 10_000,
        };
        let system = "a".repeat(10_000); // est 2500 > 5%×9000=450
        let memory = "m".repeat(8_000); // est 2000 > 10%×9000=900
        let out = assemble(&cfg, full_static_parts(&system, "", ""));
        // full_static_parts 不带 memory：换成手工构造校验 memory_index
        let out_mem = assemble(
            &cfg,
            AssembleParts {
                system: "",
                skills: "",
                project: "",
                memory_index: &memory,
                history: &[],
                calibration: 1.0,
            },
        );
        assert!(out.system.ends_with("…[truncated]"));
        assert!(estimate_tokens(&out.system) <= 450);
        assert!(out_mem.memory_index.ends_with("…[truncated]"));
        assert!(estimate_tokens(&out_mem.memory_index) <= 900);
        assert!(out.truncated && out_mem.truncated);
    }

    #[test]
    fn 组装_最新单轮超预算就地截断保住() {
        let cfg = BudgetConfig {
            window_tokens: 1_000,
        };
        // T_ctx=900；历史 70%=630，技能+项目全空 → 让渡 45+90=135 → 历史预算 765
        let history = vec![round_est("t0", 1_000)];
        let out = assemble(
            &cfg,
            AssembleParts {
                system: "",
                skills: "",
                project: "",
                memory_index: "",
                history: &history,
                calibration: 1.0,
            },
        );
        assert!(out.truncated);
        assert_eq!(out.history.len(), 1); // 不丢最新轮
        assert!(out.history[0].est_tokens() <= 765);
        assert!(out.est_tokens <= cfg.t_ctx_tokens());
    }

    #[test]
    fn 组装_全线超载仍不挤占t_out() {
        let cfg = BudgetConfig {
            window_tokens: 2_000,
        }; // T_ctx=1800
        let system = "s".repeat(80_000);
        let skills = "k".repeat(80_000);
        let project = "p".repeat(80_000);
        let memory = "m".repeat(80_000);
        let history: Vec<Round> = (0..50)
            .map(|i| round_est(&format!("t{i:02}"), 1_000))
            .collect();
        let out = assemble(
            &cfg,
            AssembleParts {
                system: &system,
                skills: &skills,
                project: &project,
                memory_index: &memory,
                history: &history,
                calibration: 1.0,
            },
        );
        assert!(out.truncated);
        assert!(out.est_tokens <= 1_800); // est ≤ T_ctx，T_out 永不被挤占
        assert_eq!(out.history.len(), 1); // 历史预算 1260：装 1 轮，再往前 2000 超出 → 保最新
        assert!(!out.history.is_empty());
    }
}
