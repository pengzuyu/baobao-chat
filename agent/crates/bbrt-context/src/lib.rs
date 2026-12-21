//! bbrt-context：Agent Runtime 上下文引擎（D11 §5 / §2.3）。
//!
//! 职责：
//! - token 预算与估算（§5.1：T_out/T_ctx、区块分配表、软上限；CJK 1 字 ≈ 1 token、
//!   ASCII 4 字符 ≈ 1 token 的启发式估算，压缩判定另以上游真实 usage 校准——
//!   见 [`BudgetReport::needs_compaction_at`]；工具结果以 [`Round::Tool`] 随历史
//!   单源计量，2026-12-02 起不再另收独立列表）；
//! - 上下文组装 [`assemble`]：区块截断 + 技能/项目余量弹性让渡给历史，
//!   任何区块不挤占 T_out；历史按装填单元（用户轮 / 压缩摘要轮 / assistant + 其
//!   工具结果）整体装填，压缩摘要轮始终保留；
//! - compaction 状态机 [`compact`]（§5.2，2026-12-06 重做）：越线后先**清理**旧区
//!   （工具结果留头尾、去重、大参数截短——不调模型），够用即止；不够才生成**结构化
//!   摘要**（固定栏目的交接文档，有上一份则迭代更新），摘要器失败退确定性交接并
//!   标记降级；压缩后仍超 T_ctx 返回 8010 语义错误；摘要器以 [`Summarizer`] trait
//!   注入；产物是独立的 [`Round::Compaction`]，进模型的形态见
//!   [`compaction_message`]；
//! - read_file 摘录 [`excerpt`]（§5.3：默认 400 行或 32KB 先到为准、行号前缀、
//!   offset 分页与 `[truncated, next offset=N, total=M]` 标注）与敏感路径判定
//!   [`is_sensitive_path`]（默认拒读名单）；
//! - 关键文件 map [`FileMap`]（§5.4：path → 用途一句话 + 关键行号，LRU ≤64，
//!   compaction 不清除）。
//!
//! 纯逻辑 crate：零文件/网络 IO、不依赖 aigw/store（持久化与事件发射由上层
//! session/store 承担）。serde 一律 camelCase。

#![forbid(unsafe_code)]

pub mod assemble;
pub mod budget;
pub mod compaction;
pub mod excerpt;
pub mod file_map;
pub mod truncate;
pub mod types;

pub use assemble::{assemble, AssembleParts, Assembled};
pub use budget::{
    block_budgets, budget_report, estimate_tokens, soft_limit, BlockBudgets, BudgetConfig,
    BudgetReport, DEFAULT_WINDOW_TOKENS, IMAGE_TOKENS, SOFT_LIMIT_WINDOW_PERCENT,
};
pub use compaction::{
    compact, compact_to, compaction_message, fallback_summary, find_tail_cut, fit_summary_input,
    latest_user_anchor, prune_old_rounds, render_for_summary, summary_budget, summary_input_cap,
    summary_prompts, CompactionMode, CompactionOutcome, Summarizer, SummaryInput, ANCHOR_MAX_CHARS,
    ARGS_LEAF_KEEP, ARGS_SHRINK_THRESHOLD, COMPACTION_END, COMPACTION_PREFIX, DEDUPE_MIN_CHARS,
    EXTERNAL_EVENT_PREFIX, FALLBACK_MAX_CHARS, HARNESS_NOTE_PREFIX, PRUNE_ENOUGH_PERCENT,
    PRUNE_HEAD_CHARS, PRUNE_TAIL_CHARS, SUMMARY_HARD_CAP_DEN, SUMMARY_HARD_CAP_NUM,
    SUMMARY_INPUT_MIN_TOKENS, SUMMARY_INPUT_WINDOW_PERCENT, SUMMARY_MAX_TOKENS, SUMMARY_MIN_TOKENS,
    SUMMARY_RATIO_PERCENT, SUMMARY_WINDOW_PERCENT, TAIL_MIN_ROUNDS, TAIL_SHARE_PERCENT,
};
pub use excerpt::{
    excerpt, is_sensitive_path, Excerpt, DEFAULT_EXCERPT_LIMIT_LINES, DEFAULT_EXCERPT_MAX_BYTES,
};
pub use file_map::{FileMap, FileMapEntry, FILE_MAP_CAPACITY};
pub use truncate::{fit_text, fit_text_tail, TRUNCATION_MARKER};
pub use types::{AttachmentKind, AttachmentRef, ContextError, Round, ToolCallRecord};
