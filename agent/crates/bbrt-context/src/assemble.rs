//! 上下文组装（D11 §2.3 assemble.rs + §5.1 弹性规则）。
//!
//! 上下文组装（D11 §2.3 assemble.rs + §5.1 弹性规则）。
//!
//! 五个区块：system / 技能 / 项目 / 记忆索引 / 会话历史（含工具结果）。
//! - 文本区块超自身预算即截断（尾部 `…[truncated]` 标注）；
//! - 弹性让渡：技能、项目两块未用满的余量让渡给历史（system 与记忆索引
//!   不让渡）；工具结果随历史单源计量后（2026-12-02，见 budget.rs）§5.1 原分给
//!   独立工具结果区块的 30% 也在历史预算里；
//! - 历史自最新向前按装填单元（用户轮 / 压缩摘要轮 / assistant + 其工具结果）
//!   整体装填，保持后缀连续、不拆调用组，压缩摘要轮始终保留；仅最新单元单独
//!   超预算时整组就地截断；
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
    /// 保留的历史轮次：原时间序的连续后缀（按装填单元，不拆 assistant 与它的工具
    /// 结果）；压缩摘要轮被挤出后缀时仍放在最前；最新单元单独超预算时整组就地截断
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

/// 历史装填（兜底路径：压缩没触发或没压动、估算仍超历史预算时才会走到）：自最新
/// 向前按**装填单元**整体累加，装不下即停（更旧单元被丢弃；保持后缀连续不跳单元）。
///
/// 单元（[`unit_starts`]）= 一轮用户消息 / 一轮压缩摘要 / 一条 assistant 连同它紧随的
/// 全部工具结果。按轮装填会把 assistant 挤掉却留下它的工具结果——请求以一条没有
/// 归属的 tool 消息开头，严格上游直接拒收（此前即如此）。
///
/// - 最新单元单独就超预算：整组就地截断（丢掉最新一轮不可接受）；
/// - 压缩摘要轮始终保留在头部（任务目标所在；装不下就为其让出更旧的单元，再不行
///   截正文）；
/// - 保留的后缀不以没有归属的工具结果开头。
fn pack_rounds(history: &[Round], budget: usize) -> (Vec<Round>, bool) {
    if history.is_empty() {
        return (Vec::new(), false);
    }
    let starts = unit_starts(history);
    let n = starts.len();
    let range = |j: usize| starts[j]..starts.get(j + 1).copied().unwrap_or(history.len());
    let unit_est = |j: usize| {
        history[range(j)]
            .iter()
            .map(Round::est_tokens)
            .sum::<usize>()
    };

    let mut truncated = false;
    // 最新单元单独超预算时就地截断后的副本（否则为空，保留的是原轮次）
    let mut prefix: Vec<Round> = Vec::new();
    let newest_fitted = unit_est(n - 1) > budget;
    let mut used = if newest_fitted {
        prefix = fit_group(&history[range(n - 1)], budget);
        truncated = true;
        prefix.iter().map(Round::est_tokens).sum()
    } else {
        unit_est(n - 1)
    };
    // 从最新单元往前装
    let mut first = n - 1;
    for j in (0..n - 1).rev() {
        let est = unit_est(j);
        if used + est <= budget {
            used += est;
            first = j;
        } else {
            truncated = true; // 更旧的单元装不下：丢弃
            break;
        }
    }
    // 后缀不以没有归属的工具结果开头（最新单元本身如此时无从丢弃，原样保留）
    while first < n - 1 && matches!(history[starts[first]], Round::Tool { .. }) {
        used -= unit_est(first);
        first += 1;
        truncated = true;
    }
    // 压缩摘要轮被挤掉了：始终保留——先让出更旧的保留单元，仍不够就截正文。
    // `first < n - 1` 保证最新单元永远在（它可能已就地截短，占的是 prefix 的量）
    let summary_j = (0..first)
        .rev()
        .find(|&j| matches!(history[starts[j]], Round::Compaction { .. }));
    let mut out: Vec<Round> = Vec::new();
    if let Some(sj) = summary_j {
        let s_est = unit_est(sj);
        while used + s_est > budget && first < n - 1 {
            used -= unit_est(first);
            first += 1;
            truncated = true;
        }
        let summary = &history[starts[sj]];
        if used + s_est <= budget {
            out.push(summary.clone());
        } else {
            // 只剩最新单元（可能已截短）与摘要争预算：正文按余量截断，余量连固定
            // 说明都放不下时放弃摘要
            let room = budget.saturating_sub(used);
            let fixed = Round::Compaction {
                body: String::new(),
                anchor: match summary {
                    Round::Compaction { anchor, .. } => anchor.clone(),
                    _ => unreachable!("summary_j 只挑压缩摘要轮"),
                },
            }
            .est_tokens();
            if room > fixed {
                out.push(fit_round(summary, room));
            }
            truncated = true;
        }
    }
    out.extend(prefix);
    // 最新单元已就地截短时它不在原后缀里（否则重复）
    let end = if newest_fitted {
        starts[n - 1]
    } else {
        history.len()
    };
    out.extend_from_slice(&history[starts[first]..end]);
    (out, truncated)
}

/// 装填单元的起始下标（时间序）。工具结果归前一轮：前一轮是工具结果则同属一个
/// 单元（它们与再往前的 assistant 是一组）；前一轮是用户消息/压缩摘要（不应出现：
/// WAL 截断恢复等极端情况）则自成一个没有归属的单元
fn unit_starts(history: &[Round]) -> Vec<usize> {
    history
        .iter()
        .enumerate()
        .filter(|&(i, r)| match r {
            Round::Tool { .. } => {
                i == 0
                    || matches!(
                        history[i - 1],
                        Round::User { .. } | Round::Compaction { .. }
                    )
            }
            _ => true,
        })
        .map(|(i, _)| i)
        .collect()
}

/// 整组就地截断：预算按各轮估算占比分配（末轮拿余量），逐轮 [`fit_round`]
fn fit_group(group: &[Round], budget: usize) -> Vec<Round> {
    let total: usize = group.iter().map(Round::est_tokens).sum();
    let mut out = Vec::with_capacity(group.len());
    let mut allocated = 0usize;
    for (i, r) in group.iter().enumerate() {
        let share = if i + 1 == group.len() {
            budget.saturating_sub(allocated)
        } else {
            budget.saturating_mul(r.est_tokens()) / total.max(1)
        };
        allocated += share;
        out.push(fit_round(r, share));
    }
    out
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
        // 说明与逐字锚点是固定开销（锚点是任务目标，截了就丢），只截摘要正文——
        // 正文按栏目顺序排，用户请求在第一栏，截尾不伤它
        Round::Compaction { body, anchor } => {
            let fixed = estimate_tokens(&crate::compaction::compaction_message("", anchor));
            Round::Compaction {
                body: fit_text(body, max.saturating_sub(fixed)),
                anchor: anchor.clone(),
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

    /// est 恰为 tokens 的工具结果轮（call_id/name 小字段一并计入）
    fn tool_est(tag: &str, tokens: usize) -> Round {
        Round::Tool {
            call_id: "c1".to_string(),     // 1
            name: "read_file".to_string(), // 3
            summary: format!("{}{}", "x".repeat((tokens - 5) * 4), tag),
        }
    }

    /// est 恰为 tokens 的「assistant（发起一个调用）+ 工具结果」一组；tag 为调用 id
    fn group(tag: &str, tokens: usize) -> Vec<Round> {
        // 小字段：assistant 侧 id + name(3) + arguments(1)，tool 侧 call_id + name(3)
        let fixed = 8 + 2 * estimate_tokens(tag);
        vec![
            Round::Assistant {
                content: String::new(),
                tool_calls: vec![ToolCallRecord {
                    id: tag.to_string(),
                    name: "read_file".to_string(),
                    args_digest: "{}".to_string(),
                    arguments: "{}".to_string(),
                }],
                thinking: String::new(),
            },
            Round::Tool {
                call_id: tag.to_string(),
                name: "read_file".to_string(),
                summary: format!("{}{}", "x".repeat((tokens - fixed) * 4), tag),
            },
        ]
    }

    fn history_est(rounds: &[Round]) -> usize {
        rounds.iter().map(Round::est_tokens).sum()
    }

    fn assistant_saying(text: &str, call_id: &str) -> Round {
        Round::Assistant {
            content: text.to_string(),
            tool_calls: vec![ToolCallRecord {
                id: call_id.to_string(),
                name: "read_file".to_string(),
                args_digest: "{}".to_string(),
                arguments: "{}".to_string(),
            }],
            thinking: String::new(),
        }
    }

    #[test]
    fn 组装_调用组整体装填_不拆assistant与工具结果() {
        let cfg = BudgetConfig {
            window_tokens: 10_000,
        };
        // 工具结果不再是独立区块：以 Round::Tool 走同一条历史装填路径——自最新向前
        // 按「assistant + 它的工具结果」整体累加，装不下即停
        let skills = "s".repeat(1_800);
        let project = "p".repeat(3_600); // 让渡余量 0 → 历史预算 6300
        let mut history: Vec<Round> = Vec::new();
        for i in 0..10 {
            history.extend(group(&format!("{i}"), 800)); // 10 × 800 = 8000 > 6300
        }
        assert_eq!(history_est(&history), 8_000);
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
        // 自最新向前：800×7=5600 ≤ 6300 < 6400 → 保留第 3..9 组，共 14 轮
        assert_eq!(out.history.len(), 14);
        assert!(
            matches!(&out.history[0], Round::Assistant { tool_calls, .. } if tool_calls[0].id == "3")
        );
        assert!(matches!(&out.history[1], Round::Tool { call_id, .. } if call_id == "3"));
        assert!(matches!(&out.history[13], Round::Tool { call_id, .. } if call_id == "9"));
        assert_eq!(out.history, history[6..]);
    }

    #[test]
    fn 装填_后缀不以没有归属的工具结果开头() {
        // 开头一条没有 assistant 的工具结果（WAL 截断恢复等极端情况）自成一个单元
        let mut h: Vec<Round> = vec![Round::Tool {
            call_id: "orphan".to_string(),
            name: "read_file".to_string(),
            summary: "x".repeat(3_164),
        }];
        for tag in ["a", "b", "c"] {
            h.extend(group(tag, 800));
        }
        assert_eq!(history_est(&h[1..]), 2_400);
        // 预算装得下全部：保留后缀本会以那条孤儿工具结果开头 → 丢掉它
        let (out, truncated) = pack_rounds(&h, 3_200);
        assert!(truncated);
        assert_eq!(out, h[1..]);
        // 预算只装得下三组：孤儿单元本来就在丢弃区
        let (out, truncated) = pack_rounds(&h, 2_400);
        assert!(truncated);
        assert_eq!(out, h[1..]);
        // 预算充裕且没有孤儿：原样保留、不算截断
        let (out, truncated) = pack_rounds(&h[1..], 2_400);
        assert!(!truncated);
        assert_eq!(out, h[1..]);
    }

    #[test]
    fn 装填_压缩摘要轮始终保留() {
        let summary = Round::Compaction {
            body: "字".repeat(500),
            anchor: "把日志改成 JSON".to_string(),
        };
        let mut h: Vec<Round> = vec![summary.clone()];
        h.extend((0..14).map(|i| round_est(&format!("t{i:02}"), 500)));
        // 预算 6300：用户轮留 12 条（6000）后摘要放不下 → 让出最旧的用户轮给摘要
        let (out, truncated) = pack_rounds(&h, 6_300);
        assert!(truncated);
        assert_eq!(out[0], summary, "摘要轮原样保留在最前（正文与锚点都不截）");
        let kept_users = out.len() - 1;
        assert_eq!(&out[1..], &h[h.len() - kept_users..], "其余是连续后缀");
        assert!(history_est(&out) <= 6_300);
        assert_eq!(kept_users, 11, "12 条放不下摘要、让出 1 条后放得下");
        // 摘要本来就在保留后缀里：不重复、不多丢
        let mut short = vec![summary.clone()];
        short.extend((0..4).map(|i| round_est(&format!("t{i:02}"), 500)));
        let (out, truncated) = pack_rounds(&short, 6_300);
        assert!(!truncated);
        assert_eq!(out, short);
    }

    #[test]
    fn 装填_摘要与最新单元争预算时截正文_放不下则放弃() {
        let summary = Round::Compaction {
            body: "字".repeat(2_000),
            anchor: "把日志改成 JSON".to_string(),
        };
        let h = vec![summary.clone(), round_est("t0", 1_000)];
        // 最新单元占 1000，余量 500：摘要正文截到余量内，锚点不动
        let (out, truncated) = pack_rounds(&h, 1_500);
        assert!(truncated);
        assert_eq!(out.len(), 2);
        assert!(out[0].est_tokens() <= 500, "{}", out[0].est_tokens());
        assert!(
            matches!(&out[0], Round::Compaction { body, anchor } if body.ends_with("…[truncated]") && anchor == "把日志改成 JSON")
        );
        assert_eq!(out[1], h[1]);
        // 余量连固定说明都放不下：放弃摘要，只留最新单元
        let (out, truncated) = pack_rounds(&h, 1_050);
        assert!(truncated);
        assert_eq!(out, h[1..]);
    }

    #[test]
    fn 装填_最新调用组超预算时整组就地截断() {
        // 最新一组：assistant 正文 100 + 小字段 5，工具结果 1,996 + 小字段 4
        let big = vec![
            assistant_saying(&"c".repeat(400), "z"),
            Round::Tool {
                call_id: "z".to_string(),
                name: "read_file".to_string(),
                summary: "x".repeat(1_996 * 4),
            },
        ];
        assert_eq!(history_est(&big), 2_105);
        let mut h: Vec<Round> = Vec::new();
        h.extend(group("a", 800));
        h.extend(big.clone());
        // 最新一组 2105 > 预算 1000：按占比整组截断（不丢 assistant、不丢它的结果）
        let (out, truncated) = pack_rounds(&h, 1_000);
        assert!(truncated);
        assert_eq!(out.len(), 2, "更旧的一组装不下被丢；最新组不重复出现");
        assert!(matches!(&out[0], Round::Assistant { tool_calls, .. } if tool_calls[0].id == "z"));
        assert!(matches!(&out[1], Round::Tool { call_id, .. } if call_id == "z"));
        assert!(out[0].est_tokens() <= 500 && out[1].est_tokens() <= 2_000);
        assert!(history_est(&out) <= 1_000, "{}", history_est(&out));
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
