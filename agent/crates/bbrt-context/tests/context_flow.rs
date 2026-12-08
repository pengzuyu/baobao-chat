//! 跨模块协作冒烟（纯内存）：预算体检 → 组装 → 压缩 → 摘录 → 关键文件 map。

use bbrt_context::{
    assemble, budget_report, compact, excerpt, is_sensitive_path, AssembleParts, BudgetConfig,
    CompactionMode, FileMap, Round, Summarizer, SummaryInput, COMPACTION_PREFIX,
};

/// 固定小摘要的模型 stub（生产实现为会话层适配器）
struct StubSummarizer;
impl Summarizer for StubSummarizer {
    fn summarize(&self, input: SummaryInput<'_>) -> Result<String, String> {
        assert!(input.text.contains("[user]"), "摘要器拿到的是渲染文本");
        Ok("## User Request and Intent\n改日志为 JSON".to_string())
    }
}

#[test]
fn 全链路_预算_组装_压缩_摘录_文件map() {
    let cfg = BudgetConfig {
        window_tokens: 10_000,
    };

    // 8 轮历史，每轮 est 900
    let history: Vec<Round> = (0..8)
        .map(|i| Round::User {
            content: format!("{}t{i}", "a".repeat(3_596)),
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

    // 1) 预算体检：软上限 = 窗口 × 70% = 7000，量整个请求。只量历史时 7210 已越线；
    //    给一段更短的历史，固定部分不计时不触发、计入 3500 时触发
    let short: Vec<Round> = (0..4)
        .map(|i| Round::User {
            content: format!("{}t{i}", "a".repeat(3_596)),
            attachments: Vec::new(),
        })
        .collect();
    let report = budget_report(&cfg, &short, 0); // 3600 < 7000
    assert_eq!(report.t_ctx, 9_000);
    assert_eq!(report.soft_limit, 7_000);
    assert_eq!(report.history_est, 3_600);
    assert!(!report.needs_compaction);
    // 真实 usage 校准：粗估低估一成时 3960，仍不压
    assert!(!report.needs_compaction_at(1.1));
    let report = budget_report(&cfg, &short, 3_500); // 3600 + 3500 ≥ 7000
    assert_eq!(report.request_est, 7_100);
    assert!(report.needs_compaction);
    assert!(!report.needs_compaction_at(0.7)); // 粗估高估三成：真实 4620 → 不压
    let report = budget_report(&cfg, &history, 0);
    assert_eq!(report.history_est, 7_210);
    assert!(report.needs_compaction);

    // 2) 组装：预算内全保留（历史预算 6300+余量 1349 ≥ 7210）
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

    // 3) 压缩（窗口 10k：软上限 7000、尾部预算 1400、够用线 5600）：没有可清理的旧
    //    工具结果，7210 降不到够用线 → 走摘要。尾部保底 8 轮，旧区只有 t0 一轮 →
    //    换成一轮压缩摘要
    let outcome = compact(&cfg, &history, 0, &StubSummarizer, 1.0, None)
        .unwrap()
        .expect("有可压的旧区");
    assert_eq!(outcome.mode, CompactionMode::Summarize);
    assert_eq!(outcome.kept_rounds, 8);
    assert_eq!(outcome.summarized_rounds, 1);
    assert!(!outcome.degraded);
    assert!(outcome.freed_tokens > 0, "摘要比被压掉的那轮短");
    assert_eq!(outcome.history.len(), 1 + 8);
    assert_eq!(outcome.history[1..], history[1..], "尾部原样");
    match &outcome.history[0] {
        Round::Compaction { body, anchor } => {
            assert!(body.starts_with("## User Request and Intent"));
            // 尾部里已有最新用户消息 t7：不再附锚点
            assert_eq!(anchor, "");
        }
        other => panic!("首轮应为压缩摘要，实得 {other:?}"),
    }

    // 4) 摘录：短文件全量带行号
    let ex = excerpt("l1\nl2\nl3\n", 1, 400);
    assert_eq!(ex.body, "1 l1\n2 l2\n3 l3");
    assert_eq!(ex.total_lines, 3);
    assert!(!ex.truncated);

    // 5) 敏感路径与关键文件 map（compaction 后仍在）
    assert!(is_sensitive_path(".env.local"));
    let mut fm = FileMap::new();
    fm.note("src/main.rs", "程序入口", &[1, 20]);
    let outcome2 = compact(&cfg, &history, 0, &StubSummarizer, 1.0, None)
        .unwrap()
        .expect("有可压的旧区");
    assert_eq!(outcome2.kept_rounds, 8);
    assert_eq!(fm.get("src/main.rs").unwrap().key_lines, vec![1, 20]); // map 不随压缩清除
}

/// 压缩后的历史再组装：预算吃紧时摘要轮仍在最前，其余是连续后缀，不拆调用组
#[test]
fn 压缩后组装_摘要轮保留_调用组不拆() {
    let cfg = BudgetConfig {
        window_tokens: 10_000,
    };
    let mut history = vec![Round::Compaction {
        body: "字".repeat(300),
        anchor: "把日志改成 JSON".to_string(),
    }];
    for i in 0..16 {
        history.push(Round::Assistant {
            content: String::new(),
            tool_calls: vec![bbrt_context::ToolCallRecord {
                id: format!("c{i}").to_string(),
                name: "read_file".to_string(),
                args_digest: "{}".to_string(),
                arguments: "{}".to_string(),
            }],
            thinking: String::new(),
        });
        history.push(Round::Tool {
            call_id: format!("c{i}").to_string(),
            name: "read_file".to_string(),
            summary: format!("{}r{i}", "x".repeat(1_996)),
        });
    }
    // 技能/项目占满 → 历史预算 6300；每组约 500 → 装不下全部
    let skills = "s".repeat(1_800);
    let project = "p".repeat(3_600);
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
    assert!(
        out.history.len() < history.len(),
        "前置：确实发生了装填丢弃"
    );
    // 首轮是压缩摘要（原样），进模型的说明标记在其正文之外，由会话层拼装
    assert!(matches!(&out.history[0], Round::Compaction { body, .. } if body == &"字".repeat(300)));
    // 其余是连续后缀，且每条 assistant 后面紧跟它的工具结果
    let suffix = &out.history[1..];
    let start = history
        .iter()
        .position(|r| r == &suffix[0])
        .expect("后缀首轮来自原历史");
    assert_eq!(suffix, &history[start..]);
    for w in out.history[1..].chunks(2) {
        match w {
            [Round::Assistant { tool_calls, .. }, Round::Tool { call_id, .. }] => {
                assert_eq!(tool_calls.len(), 1);
                assert_eq!(&tool_calls[0].id, call_id);
            }
            _ => panic!("调用组被拆开: {w:?}"),
        }
    }
    assert!(out.est_tokens <= cfg.t_ctx_tokens());
    // 摘要进模型的形态由 compaction_message 拼装（user 角色、带说明与结束标记）
    let m = bbrt_context::compaction_message("正文", "把日志改成 JSON");
    assert!(m.starts_with(COMPACTION_PREFIX));
}
