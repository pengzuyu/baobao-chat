//! token 预算公式与估算（D11 §5.1）。
//!
//! - `W = min(模型窗口, 租户上限)`，默认 128k（租户/模型差异由上层折算后传入
//!   [`BudgetConfig`]；2026-12-05 起会话层用宿主经 `model.context_window` 通报的
//!   模型真实窗口——桌面端上下文注册表解析，标称 1M 窗口的模型此前也按 128k 算，
//!   压缩在真实窗口 6% 处就触发；宿主没通报的仍回落默认值）；
//! - `T_out = 10% × W` 输出预留（不占上下文）；`T_ctx = W − T_out`；
//! - 区块预算（T_ctx 占比）：system 5% | 技能 5% | 项目 10% | 历史 40% | 工具结果 30%；
//!   §5.1 未单列记忆索引，取 5+5+10+40+30=90% 之外的 10% 余量（不参与让渡）；
//! - **工具结果随历史单源计量**（2026-12-02）：工具结果以 [`crate::Round::Tool`]
//!   存放于会话历史、也只以该形态进请求，§5.1 的「工具结果 30%」份额并入历史
//!   区块预算（70%）；[`BlockBudgets::tool_results`] 恒 0。此前另有一份独立的
//!   工具结果列表参与计量：同一份内容被计两遍，且 compact 只压历史、该列表只增
//!   不减——其估算单独越过软上限后每一步都触发压缩（真机实证 39 步 28 步）；
//! - 软上限（2026-12-08 起按窗口定、量整个请求）：`estimate(history) + 固定部分` 的
//!   粗估 × 校准系数 ≥ [`SOFT_LIMIT_WINDOW_PERCENT`]% × W 触发 compaction（见
//!   [`BudgetReport::needs_compaction_at`]）。固定部分 = 系统提示词、技能、项目、
//!   记忆索引、工具 schema——每个请求必带，但不全在区块预算里（工具 schema 不在）。
//!   此前是 `estimate(history) × 校准系数 ≥ 75% × (40%+30%) × T_ctx`（≈ 窗口的
//!   47%，只量历史）：校准系数的分母是整个请求，折算到真实体量上固定部分被漏算，
//!   同一条线在不同窗口下位置并不相同——固定部分占比小的大窗口实际在五六成触发，
//!   32k 这类小窗口要等到八成以上。
//!
//! `estimate_tokens` 启发式：CJK/非 ASCII 1 字 ≈ 1 token，ASCII 4 字符 ≈ 1 token
//! （向上取整，按字符类别累计、与切分位置无关）。**该比率是写死的粗估**：中文
//! 与英文的真实 token 率因模型 tokenizer 而异（GLM 系中文 1 字常在 1~1.5 token，
//! 代码约 3 字符/token），纯启发式对纯中文可低估数成。校准不靠改公式，而靠
//! 上游回填的真实 prompt tokens：会话层以「真实 usage ÷ 同一请求的粗估」反推
//! 校准系数（见 loop_runner），判定用校准后的估算——中英文比例、模型差异都
//! 被系数吸收。"每模型校准表修正"为 D11 §13 开放问题 3，当前不做静态表。

use serde::{Deserialize, Serialize};

use crate::types::Round;

/// 默认模型窗口 W（128k；D11 §5.1）
pub const DEFAULT_WINDOW_TOKENS: usize = 128_000;

/// 输出预留占比：T_out = 10% × W（任何区块不得挤占）
pub const OUT_RESERVE_PERCENT: usize = 10;

/// system 区块占比（T_ctx 的 5%）
pub const SYSTEM_SHARE_PERCENT: usize = 5;
/// 技能区块占比（T_ctx 的 5%）
pub const SKILLS_SHARE_PERCENT: usize = 5;
/// 项目上下文区块占比（T_ctx 的 10%）
pub const PROJECT_SHARE_PERCENT: usize = 10;
/// 会话历史区块占比（T_ctx 的 40%）。实际历史区块预算另加工具结果份额——
/// 工具结果以 [`Round::Tool`] 在历史里单源存放（见模块文档）
pub const HISTORY_SHARE_PERCENT: usize = 40;
/// 工具结果份额（D11 §5.1 原为独立区块，T_ctx 的 30%）。工具结果实际随历史
/// 存放与进请求，本份额并入 [`BlockBudgets::history`]；单独的工具结果区块
/// 预算恒 0
pub const TOOL_RESULTS_SHARE_PERCENT: usize = 30;
/// 记忆索引占比：§5.1 分配表未单列，占用 T_ctx 剩余 10% 余量（5+5+10+40+30=90）
pub const MEMORY_INDEX_SHARE_PERCENT: usize = 10;
/// 软上限占窗口的比例：整个请求（历史 + 固定部分）校准后的估算达到窗口的 70%
/// 触发 compaction（2026-12-08 用户拍板，由「历史 ≥ 历史区块预算的 75%」≈ 窗口的
/// 47% 挪过来）。不高于历史区块的装填上限（窗口的 63% + 技能、项目两块的余量），
/// 压缩总在组装开始丢最旧单元之前触发
pub const SOFT_LIMIT_WINDOW_PERCENT: usize = 70;

/// 单张图片的上下文 token 固定估算（2026-11-26 视觉通道）：图片以图像段进请求体，
/// 文本启发式估不出——按主流视觉模型 1k 出头的量级取值，只保证预算不被零成本漏记
pub const IMAGE_TOKENS: usize = 1_100;

/// token 预算配置（W 已由上层按 `min(模型窗口, 租户上限)` 折算）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BudgetConfig {
    /// 模型窗口 W（tokens）
    pub window_tokens: usize,
}

impl Default for BudgetConfig {
    fn default() -> Self {
        Self {
            window_tokens: DEFAULT_WINDOW_TOKENS,
        }
    }
}

impl BudgetConfig {
    /// 输出预留 T_out = 10% × W（不占上下文）
    pub fn t_out_tokens(&self) -> usize {
        self.window_tokens * OUT_RESERVE_PERCENT / 100
    }

    /// 可用上下文 T_ctx = W − T_out
    pub fn t_ctx_tokens(&self) -> usize {
        self.window_tokens - self.t_out_tokens()
    }
}

/// 文本 token 估算（启发式：非 ASCII 1 字 ≈ 1 token；ASCII 4 字符 ≈ 1 token 向上取整）。
///
/// 按字符类别累计、与切分位置无关：`"你a好b"` = 2 CJK + 2 ASCII = 2 + 1 = 3。
pub fn estimate_tokens(text: &str) -> usize {
    let mut cjk = 0usize;
    let mut ascii = 0usize;
    for ch in text.chars() {
        if ch.is_ascii() {
            ascii += 1;
        } else {
            cjk += 1;
        }
    }
    cjk + ascii.div_ceil(4)
}

/// §5.1 区块预算表（均为 T_ctx 的整数百分比，逐级向下取整）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockBudgets {
    /// system 区块预算
    pub system: usize,
    /// 技能区块预算
    pub skills: usize,
    /// 项目上下文区块预算
    pub project: usize,
    /// 记忆索引区块预算（T_ctx 剩余 10% 余量）
    pub memory_index: usize,
    /// 会话历史区块预算（含并入的工具结果份额：40% + 30%）
    pub history: usize,
    /// 工具结果区块预算——恒 0：工具结果已并入 `history`。字段保留只为 §5.1
    /// 分配表「会话历史 40% + 工具结果 30%」两行的字面连续性
    pub tool_results: usize,
}

/// 计算区块预算表（§5.1 分配表；弹性让渡在 assemble 内叠加）
pub fn block_budgets(cfg: &BudgetConfig) -> BlockBudgets {
    let t_ctx = cfg.t_ctx_tokens();
    let pct = |share: usize| t_ctx * share / 100;
    BlockBudgets {
        system: pct(SYSTEM_SHARE_PERCENT),
        skills: pct(SKILLS_SHARE_PERCENT),
        project: pct(PROJECT_SHARE_PERCENT),
        memory_index: pct(MEMORY_INDEX_SHARE_PERCENT),
        history: pct(HISTORY_SHARE_PERCENT + TOOL_RESULTS_SHARE_PERCENT),
        tool_results: 0,
    }
}

/// 预算体检报告（软上限判定，供会话层决定是否触发 compaction）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BudgetReport {
    /// 可用上下文 T_ctx
    pub t_ctx: usize,
    /// 软上限 = 窗口 × [`SOFT_LIMIT_WINDOW_PERCENT`]%（整个请求口径，见 [`soft_limit`]）
    pub soft_limit: usize,
    /// 固定部分 token 估算（系统提示词、技能、项目、记忆索引、工具 schema；调用方给）
    pub overhead_est: usize,
    /// 会话历史 token 估算（含 [`Round::Tool`]——工具结果随历史单源计量）
    pub history_est: usize,
    /// 整个请求的 token 估算 = [`BudgetReport::history_est`] + [`BudgetReport::overhead_est`]
    pub request_est: usize,
    /// 是否达到软上限（≥ 触发 compaction）——未校准口径（系数 1.0）；
    /// 会话层应改用 [`BudgetReport::needs_compaction_at`] 传入真实 usage 校准系数
    pub needs_compaction: bool,
}

impl BudgetReport {
    /// 校准后的压缩判定：`request_est × calibration ≥ soft_limit`。
    ///
    /// `calibration` = 上游回填的真实 prompt tokens ÷ 同一请求的粗估（会话层每次
    /// 响应后更新）。粗估比率写死（CJK 1 字 1 token / ASCII 4 字符 1 token），纯
    /// 中文、代码等内容的真实比率与之有数成偏差——系数把它吸收，压缩时机跟真实
    /// 上下文走而不是跟启发式走。`calibration` 非正或非有限时按 1.0 处理。
    pub fn needs_compaction_at(&self, calibration: f64) -> bool {
        let k = if calibration.is_finite() && calibration > 0.0 {
            calibration
        } else {
            1.0
        };
        (self.request_est as f64 * k) as usize >= self.soft_limit
    }
}

/// 软上限 = 窗口 × [`SOFT_LIMIT_WINDOW_PERCENT`]%
pub fn soft_limit(cfg: &BudgetConfig) -> usize {
    cfg.window_tokens * SOFT_LIMIT_WINDOW_PERCENT / 100
}

/// 体检：历史估算、请求估算与软上限触发。
///
/// 历史只量 [`Round`]（工具结果以 [`Round::Tool`] 在历史里，是进请求的唯一形态，
/// 也是预算的唯一口径——此前另收一份独立工具结果列表，同一内容计两遍且不随
/// compact 下降，见模块文档）。`overhead_est` 是请求里历史之外的部分（见
/// [`BudgetReport::overhead_est`]），由调用方按当前会话的固定内容估。
pub fn budget_report(cfg: &BudgetConfig, history: &[Round], overhead_est: usize) -> BudgetReport {
    let t_ctx = cfg.t_ctx_tokens();
    let soft_limit = soft_limit(cfg);
    let history_est = history.iter().map(Round::est_tokens).sum();
    let request_est = history_est + overhead_est;
    BudgetReport {
        t_ctx,
        soft_limit,
        overhead_est,
        history_est,
        request_est,
        needs_compaction: request_est >= soft_limit,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_est(tokens: usize) -> Round {
        // 构造 est_tokens == tokens 的 User 轮（ASCII 4 字符 ≈ 1 token）
        Round::User {
            content: "a".repeat(tokens * 4),
            attachments: Vec::new(),
        }
    }

    #[test]
    fn estimate_用户轮图片按固定估算计入() {
        // 文本 3 + 图片 1 张（IMAGE_TOKENS）+ 路径 "/a.png"（2）+ 文件名 "a.png"（2）
        let r = Round::User {
            content: "你好abc".to_string(),
            attachments: vec![crate::types::AttachmentRef {
                path: "/a.png".to_string(),
                kind: crate::types::AttachmentKind::Image,
                name: "a.png".to_string(),
                size: 1,
                mime: None,
            }],
        };
        assert_eq!(r.est_tokens(), 3 + IMAGE_TOKENS + 2 + 2);
        // 普通文件附件不计图片估算
        let f = Round::User {
            content: String::new(),
            attachments: vec![crate::types::AttachmentRef {
                path: "/a.pdf".to_string(),
                kind: crate::types::AttachmentKind::File,
                name: "a.pdf".to_string(),
                size: 1,
                mime: None,
            }],
        };
        assert_eq!(f.est_tokens(), 2 + 2);
    }

    #[test]
    fn estimate_纯cjk_一字一token() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("你好"), 2);
        assert_eq!(estimate_tokens("你好世界"), 4);
    }

    #[test]
    fn estimate_纯ascii_四字符一token_向上取整() {
        assert_eq!(estimate_tokens("a"), 1); // ceil(1/4)
        assert_eq!(estimate_tokens("aaa"), 1);
        assert_eq!(estimate_tokens("aaaa"), 1);
        assert_eq!(estimate_tokens("aaaaa"), 2);
        assert_eq!(estimate_tokens("abcdefgh"), 2);
    }

    #[test]
    fn estimate_中英混合_按类别累计与位置无关() {
        assert_eq!(estimate_tokens("你好abc"), 2 + 1); // 2 CJK + ceil(3/4)
        assert_eq!(estimate_tokens("ab你好"), 1 + 2);
        assert_eq!(estimate_tokens("你a好b"), 2 + 1); // 交错不影响结果
        assert_eq!(estimate_tokens("你好world"), 2 + 2); // ceil(5/4)=2
    }

    #[test]
    fn 默认配置_t_out与t_ctx() {
        let cfg = BudgetConfig::default();
        assert_eq!(cfg.window_tokens, 128_000);
        assert_eq!(cfg.t_out_tokens(), 12_800); // 10% × W，不占上下文
        assert_eq!(cfg.t_ctx_tokens(), 115_200);
    }

    #[test]
    fn 区块预算_各比例() {
        let bb = block_budgets(&BudgetConfig::default());
        assert_eq!(bb.system, 5_760); // 5% × 115200
        assert_eq!(bb.skills, 5_760);
        assert_eq!(bb.project, 11_520); // 10%
        assert_eq!(bb.memory_index, 11_520); // 剩余 10% 余量
        assert_eq!(bb.history, 80_640); // 40% + 工具结果 30%（随历史单源计量）
        assert_eq!(bb.tool_results, 0); // 已并入历史
    }

    #[test]
    fn 软上限_窗口的七成() {
        // 软上限 = 窗口 × 70%，不再由区块预算推导（此前是历史区块的 75% ≈ 窗口的 47%）
        assert_eq!(soft_limit(&BudgetConfig::default()), 89_600);
        assert_eq!(
            soft_limit(&BudgetConfig {
                window_tokens: 32_000
            }),
            22_400
        );
        assert_eq!(
            soft_limit(&BudgetConfig {
                window_tokens: 1_000_000
            }),
            700_000
        );
    }

    #[test]
    fn needs_compaction_at_校准系数放大与缩小() {
        let cfg = BudgetConfig::default();
        // 历史 60 轮 × 1000 + 固定部分 20000 = 80000 < 89600
        let history: Vec<Round> = (0..60).map(|_| round_est(1_000)).collect();
        let report = budget_report(&cfg, &history, 20_000);
        assert_eq!(report.history_est, 60_000);
        assert_eq!(report.request_est, 80_000);
        assert!(!report.needs_compaction); // 未校准：80000 < 89600

        // 粗估低估纯中文（真实 1.3 倍）：校准后 104000 ≥ 89600 → 该压缩
        assert!(report.needs_compaction_at(1.3));
        // 粗估高估（真实 0.8 倍）：校准后 64000 → 不压缩
        assert!(!report.needs_compaction_at(0.8));

        // 未校准时过线：历史 70000 + 固定部分 20000 = 90000 ≥ 89600；真实 0.9 倍
        // （81000）则不压
        let heavy: Vec<Round> = (0..70).map(|_| round_est(1_000)).collect();
        let report = budget_report(&cfg, &heavy, 20_000);
        assert!(report.needs_compaction);
        assert!(!report.needs_compaction_at(0.9));
        assert!(report.needs_compaction_at(1.0));

        // 非法系数按 1.0（heavy：90000 ≥ 89600 → 仍判压缩）
        assert!(report.needs_compaction_at(0.0));
        assert!(report.needs_compaction_at(f64::NAN));
        assert!(report.needs_compaction_at(f64::INFINITY));
    }

    #[test]
    fn 软上限_量整个请求_固定部分计入() {
        let cfg = BudgetConfig::default();
        // 同一段历史 70000：不算固定部分时离线还远，算上 20000 就越线
        let history: Vec<Round> = (0..70).map(|_| round_est(1_000)).collect();
        assert!(!budget_report(&cfg, &history, 0).needs_compaction);
        assert!(budget_report(&cfg, &history, 20_000).needs_compaction);
    }

    #[test]
    fn budget_report_未达软上限() {
        let cfg = BudgetConfig::default();
        // 60 轮 × 1000 = 60000 < 89600
        let history: Vec<Round> = (0..60).map(|_| round_est(1_000)).collect();
        let report = budget_report(&cfg, &history, 0);
        assert_eq!(report.t_ctx, 115_200);
        assert_eq!(report.soft_limit, 89_600); // 窗口 128000 × 70%
        assert_eq!(report.history_est, 60_000);
        assert_eq!(report.request_est, 60_000);
        assert!(!report.needs_compaction);
    }

    #[test]
    fn budget_report_达到软上限触发压缩() {
        let cfg = BudgetConfig::default();
        let history: Vec<Round> = (0..90).map(|_| round_est(1_000)).collect();
        let report = budget_report(&cfg, &history, 0);
        assert_eq!(report.history_est, 90_000);
        assert!(report.needs_compaction); // 90000 ≥ 89600
    }

    #[test]
    fn budget_report_工具结果随历史单源计量() {
        // 工具结果以 Round::Tool 在历史里：按 summary 文本估（call_id/name 小字段一并计）
        let history = vec![
            round_est(84_000),
            Round::Tool {
                call_id: "c1".to_string(),
                name: "read_file".to_string(),
                summary: "a".repeat(6_000),
            },
        ];
        let report = budget_report(&BudgetConfig::default(), &history, 0);
        // 84000 + ceil(2/4)=1 + ceil(9/4)=3 + 1500 = 85504 < 89600
        assert_eq!(report.history_est, 85_504);
        assert!(!report.needs_compaction);
        // 同一份工具结果只计一遍：此前独立列表再计一次会得到 87008 → 仍差一截，
        // 但列表不随 compact 下降，累计后单独越线即每步压缩（真机实证）
        let history = vec![
            round_est(84_000),
            Round::Tool {
                call_id: "c1".to_string(),
                name: "read_file".to_string(),
                summary: "a".repeat(24_000), // 6000 tokens
            },
        ];
        // 84000 + 4 + 6000 = 90004 ≥ 89600
        assert!(budget_report(&BudgetConfig::default(), &history, 0).needs_compaction);
    }
}
