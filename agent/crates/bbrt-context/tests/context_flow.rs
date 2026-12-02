//! 跨模块协作冒烟（纯内存）：预算体检 → 组装 → 压缩 → 摘录 → 关键文件 map。

use bbrt_context::{
    assemble, budget_report, compact, excerpt, is_sensitive_path, AssembleParts, BudgetConfig,
    FileMap, Round, Summarizer,
};

/// 固定小摘要的快模型 stub（生产实现为 aigw 适配层）
struct StubSummarizer;
impl Summarizer for StubSummarizer {
    fn summarize(&self, _text: &str) -> Result<String, String> {
        Ok("要点1：完成A；要点2：进行B".to_string())
    }
}

#[test]
fn 全链路_预算_组装_压缩_摘录_文件map() {
    let cfg = BudgetConfig {
        window_tokens: 10_000,
    };

    // 8 轮历史，每轮 est 500
    let history: Vec<Round> = (0..8)
        .map(|i| Round::User {
            content: format!("{}t{i}", "a".repeat(1_996)),
            attachments: Vec::new(),
        })
        .collect();
    // 工具结果以 Round::Tool 随历史（2026-12-02 单源计量）：call_id 1 + name 3 + summary 6
    let mut history: Vec<Round> = history;
    history.push(Round::Tool {
        call_id: "c1".to_string(),
        name: "read_file".to_string(),
        summary: "读取配置文件".to_string(),
    });

    // 1) 预算体检：4010 < 软上限 4725，不触发 compaction
    let report = budget_report(&cfg, &history);
    assert_eq!(report.t_ctx, 9_000);
    assert_eq!(report.soft_limit, 4_725); // 75% × (6300+0)：历史区块含工具结果份额
    assert_eq!(report.history_est, 4_010);
    assert!(!report.needs_compaction);
    // 真实 usage 校准：粗估低估三成时该压缩
    assert!(!report.needs_compaction_at(1.1));
    let big: Vec<Round> = (0..12)
        .map(|i| Round::User {
            content: format!("{}t{i}", "a".repeat(1_996)),
            attachments: Vec::new(),
        })
        .collect();
    let big = budget_report(&cfg, &big); // 6000 ≥ 4725
    assert!(big.needs_compaction);
    assert!(!big.needs_compaction_at(0.7)); // 粗估高估四成：真实 4200 → 不压

    // 2) 组装：预算内全保留（历史预算 6300+余量 1349 ≥ 4010）
    let assembled = assemble(
        &cfg,
        AssembleParts {
            system: "sys",
            skills: "",
            project: "proj",
            memory_index: "",
            history: &history,
            calibration: 1.0,
        },
    );
    assert!(!assembled.truncated);
    assert_eq!(assembled.history.len(), 9);
    assert!(assembled.est_tokens <= cfg.t_ctx_tokens());

    // 3) 压缩：keep 最近 6 轮，归档段带标注
    let outcome = compact(&cfg, &history, &StubSummarizer).unwrap();
    assert_eq!(outcome.kept_rounds.len(), 6);
    assert!(outcome
        .archived_summary
        .starts_with("[已压缩摘要，原文见本地事件镜像]"));
    assert!(!outcome.degraded_to_truncation);
    assert!(outcome.freed_tokens > 0);

    // 4) 摘录：短文件全量带行号
    let ex = excerpt("l1\nl2\nl3\n", 1, 400);
    assert_eq!(ex.body, "1 l1\n2 l2\n3 l3");
    assert_eq!(ex.total_lines, 3);
    assert!(!ex.truncated);

    // 5) 敏感路径与关键文件 map（compaction 后仍在）
    assert!(is_sensitive_path(".env.local"));
    let mut fm = FileMap::new();
    fm.note("src/main.rs", "程序入口", &[1, 20]);
    let outcome2 = compact(&cfg, &history, &StubSummarizer).unwrap();
    assert_eq!(outcome2.kept_rounds.len(), 6);
    assert_eq!(fm.get("src/main.rs").unwrap().key_lines, vec![1, 20]); // map 不随压缩清除
}
