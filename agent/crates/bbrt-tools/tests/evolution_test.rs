//! D57 项目进化六件集成测试：真实 PipelineExecutor + 真 Store（目录键走 ws-id 与生产
//! 同口径）+ tempdir 进化状态根。覆盖：context 空态/文档分节；update_doc 三文档 +
//! 越界 doc 拒；opportunity 建/改/拒绝须 reason/research_note 追加；proposal 建须
//! opportunity 与 body、正文改动升 rev 并落 revisions；request_decision 校验与
//! 待决策上限；finish_round 三模式校验与 roundEnd 落 state；无项目会话/未装配
//! 目录 → 8030。
//!
//! v2 机制修订（§2.1/§2.4/§3.2/§3.3/§3.7/§3.8）：evidence 格式准入、confirm 同轮幂等、
//! confirmed_rounds=0 不得升提案、倾向硬预算与好奇心配额、severity=high 绕过上限、
//! 否决查重与 explicit_not_duplicate_of 放行。预算/幂等依赖壳写的 project.json
//! （activeRoundId/tendency/budget），夹具用 `write_project` 注入；无该文件时 roundId=None，
//! 预算与同轮幂等不校验（现有 V1 用例照旧）。
//!
//! v3 常驻协调者（§3）：confirm 创建轮被拒（跨一轮复核）、`since_round` 增量只列变化 /
//! 查不到回落全量 / 轮 id 进 rounds 段、context 巡检建议段（status=new 最近 20 条）、
//! evidence 认 `user：<原话>`。evolution_suggest 写入与上限见 evolution.rs 的 suggest_tests。

use std::fs;
use std::sync::{Arc, Mutex};

use bbrt_sec::gate::{PermissionMode, ToolPolicy};
use bbrt_session::{SessionWorkspaces, ToolExecutor, ToolInvocation, ToolOutcome};
use bbrt_tools::{PipelineExecutor, ToolsConfig};

fn call(name: &str, args: serde_json::Value, session: &str) -> ToolInvocation {
    ToolInvocation {
        call_id: format!("c-{name}"),
        name: name.into(),
        args_json: serde_json::to_string(&args).unwrap(),
        session_id: session.into(),
        cancel: None,
    }
}

/// 夹具：项目目录 + 用户目录 + 真 Store 登记 + evolution_dir
struct Fx {
    #[allow(dead_code)]
    proj: tempfile::TempDir,
    evo: tempfile::TempDir,
    ex: PipelineExecutor,
}

fn fx() -> Fx {
    let proj = tempfile::tempdir().expect("proj");
    let evo = tempfile::tempdir().expect("evo");
    let store_dir = tempfile::tempdir().expect("store");
    let store = Arc::new(Mutex::new(
        bbrt_store::Store::open(&store_dir.path().join("runtime.sqlite3")).expect("store"),
    ));
    let real = fs::canonicalize(proj.path()).unwrap();
    bbrt_session::register_workspace(
        &store.lock().unwrap(),
        &real.to_string_lossy(),
        Some("Demo"),
        1,
    );
    let reg = SessionWorkspaces::new();
    reg.set("sess-evo", Some(real.clone()));
    reg.set("sess-none", None);
    let mut cfg = ToolsConfig::new(real.clone());
    cfg.policy = Some(ToolPolicy::default());
    cfg.session_workspaces = Some(reg);
    cfg.default_workspace = Some(tempfile::tempdir().unwrap().path().to_path_buf());
    cfg.store = Some(store);
    cfg.evolution_dir = Some(evo.path().join("evolution"));
    Fx {
        proj,
        evo,
        ex: PipelineExecutor::new(Arc::new(cfg)),
    }
}

fn run(ex: &PipelineExecutor, name: &str, args: serde_json::Value) -> (bool, String, Option<u32>) {
    match ex.execute(PermissionMode::AutoEdit, &call(name, args, "sess-evo")) {
        ToolOutcome::Ok { summary, .. } => (true, summary, None),
        ToolOutcome::Blocked { code, summary } => (false, summary, Some(code)),
        ToolOutcome::Rejected { code, summary } => (false, summary, Some(code)),
    }
}

/// 状态目录 = evolution/projects/<ws-id>（夹具里只有一个项目，直接取唯一子目录）
fn proj_dir(f: &Fx) -> std::path::PathBuf {
    // 读类工具不建目录：先写一份用户文档保证 projects/<ws-id>/ 已存在
    let _ = fs::create_dir_all(f.evo.path().join("evolution/projects"));
    let root = f.evo.path().join("evolution/projects");
    let mut entries: Vec<_> = fs::read_dir(&root)
        .expect("projects dir")
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.path())
        .collect();
    assert_eq!(entries.len(), 1, "应只有一个项目目录");
    entries.remove(0)
}

/// 壳写的 project.json（本模块只读）：activeRoundId 驱动 confirm 幂等与本轮预算，
/// tendency 决定硬预算表，budget.maxNewOpportunitiesPerRound 为用户覆盖值
fn write_project(f: &Fx, active_round: &str, tendency: u32, override_max: Option<u32>) {
    // 读类工具不建目录：先写一份 RT 文档让 projects/<ws-id>/ 出现
    let _ = run(
        &f.ex,
        "evolution_update_doc",
        serde_json::json!({"doc": "capabilities", "content": "# 能力"}),
    );
    let dir = proj_dir(f);
    let mut v = serde_json::json!({
        "activeRoundId": active_round, "tendency": tendency, "status": "running"
    });
    if let Some(m) = override_max {
        v["budget"] = serde_json::json!({ "maxNewOpportunitiesPerRound": m });
    }
    fs::write(dir.join("project.json"), v.to_string()).unwrap();
}

fn state_json(f: &Fx) -> serde_json::Value {
    serde_json::from_str(&fs::read_to_string(proj_dir(f).join("state.json")).unwrap()).unwrap()
}

#[test]
fn evolution_context_empty_then_sections() {
    let f = fx();
    // 空态：无 project.json / 文档 / 状态——不报错，各段给空提示
    let (ok, out, _) = run(&f.ex, "evolution_context", serde_json::json!({}));
    assert!(ok, "{out}");
    assert!(out.contains("(none open)"), "{out}");
    assert!(out.contains("evolution not enabled"), "{out}");
    // 用户拥有文档只读进上下文；RT 文档经 update_doc 写入后进上下文
    run(
        &f.ex,
        "evolution_update_doc",
        serde_json::json!({"doc": "capabilities", "content": "# 能力"}),
    );
    let dir = proj_dir(&f);
    fs::write(dir.join("GOALS.md"), "# 目标\n做成最轻量的 SQL 编辑器").unwrap();
    let (ok, out, _) = run(
        &f.ex,
        "evolution_update_doc",
        serde_json::json!({"doc": "overview", "content": "# 项目\n桌面数据库工具"}),
    );
    assert!(ok, "{out}");
    let (ok, out, _) = run(
        &f.ex,
        "evolution_context",
        serde_json::json!({"include": ["goals", "overview"]}),
    );
    assert!(ok, "{out}");
    assert!(out.contains("最轻量的 SQL 编辑器"), "{out}");
    assert!(out.contains("桌面数据库工具"), "{out}");
    assert!(
        !out.contains("## Opportunities"),
        "include 应限制段落: {out}"
    );
    // 越界 doc 拒（GOALS/PRINCIPLES 用户拥有）
    let (ok, _, code) = run(
        &f.ex,
        "evolution_update_doc",
        serde_json::json!({"doc": "goals", "content": "x"}),
    );
    assert!(!ok);
    assert_eq!(code, Some(8002));
    assert!(
        !dir.join("GOALS.md").to_string_lossy().contains("x")
            || fs::read_to_string(dir.join("GOALS.md"))
                .unwrap()
                .contains("最轻量")
    );
}

#[test]
fn evolution_opportunity_lifecycle() {
    let f = fx();
    let (ok, out, _) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({
            "title": "查询结果对比", "kind": "feature", "source": "sessions",
            "problem": "两次查询结果无法直接比较", "evidence": ["见 sess_1a2b3c4d 用户原话", "docs/compare.md:12 导出后手工 diff"],
            "goal": "提升 SQL 开发效率", "research_note": "现有导出可部分覆盖"
        }),
    );
    assert!(ok, "{out}");
    assert!(out.contains("O-001"), "{out}");
    // 更新状态 + 追加研究笔记
    let (ok, _, _) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"id": "O-001", "status": "evaluating", "research_note": "竞品均内置对比视图"}),
    );
    assert!(ok);
    let dir = proj_dir(&f);
    let notes = fs::read_to_string(dir.join("research/O-001.md")).unwrap();
    assert_eq!(notes.matches("## ").count(), 2, "两条笔记: {notes}");
    // 拒绝须 reason
    let (ok, _, code) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"id": "O-001", "status": "rejected"}),
    );
    assert!(!ok);
    assert_eq!(code, Some(8002));
    let (ok, _, _) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"id": "O-001", "status": "rejected", "reason": "与定位不符"}),
    );
    assert!(ok);
    // 终态机会不进默认上下文清单，按 id 可读
    let (_, out, _) = run(&f.ex, "evolution_context", serde_json::json!({}));
    assert!(
        out.contains("(none open)") && out.contains("1 rejected"),
        "{out}"
    );
    let (ok, out, _) = run(
        &f.ex,
        "evolution_context",
        serde_json::json!({"id": "O-001"}),
    );
    assert!(ok);
    assert!(out.contains("竞品均内置对比视图"), "{out}");
    // 不存在的 id
    let (ok, _, code) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"id": "O-009", "status": "watching"}),
    );
    assert_eq!((ok, code), (false, Some(8030)));
}

/// v2.1 四段式 body 夹具
fn body(approach: &str) -> serde_json::Value {
    serde_json::json!({
        "scenario": "同时开着多个项目时，会话列表混在一起找不到当前项目的会话",
        "current": "按时间排序，项目名只在悬停提示里",
        "approach": approach,
        "cost": "列表高度增加；折叠后新会话不易被注意"
    })
}

#[test]
fn evolution_proposal_revisions_and_decision_flow() {
    let f = fx();
    run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"title": "跨设备同步", "kind": "feature", "evidence": ["src/sync.rs:40"]}),
    );
    // 机会未确认 → 建提案 8030；确认后再建
    let (ok, _, code) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"title": "同步方案", "status": "draft", "opportunity_id": "O-001", "body": body("项目为一级")}),
    );
    assert_eq!((ok, code), (false, Some(8030)));
    write_project(&f, "r1", 3, None);
    run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"id": "O-001", "action": "confirm"}),
    );
    // 新建须 opportunity + body
    let (ok, _, code) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"title": "同步方案", "status": "draft"}),
    );
    assert_eq!((ok, code), (false, Some(8002)));
    let (ok, out, _) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({
            "title": "兼容第三方同步目录", "status": "shaping", "opportunity_id": "O-001",
            "body": body("项目为一级、会话为二级"), "note": "初稿"
        }),
    );
    assert!(ok, "{out}");
    assert!(out.contains("P-001") && out.contains("rev 1"), "{out}");
    let dir = proj_dir(&f);
    assert_eq!(
        fs::read_dir(dir.join("proposals/P-001/revisions"))
            .unwrap()
            .count(),
        1
    );
    // 四段渲染成固定格式的 proposal.md
    let md = fs::read_to_string(dir.join("proposals/P-001/proposal.md")).unwrap();
    for head in ["## 场景", "## 现状", "## 方案", "## 代价", "\n---\n初稿"] {
        assert!(md.contains(head), "缺 {head}: {md}");
    }
    // 正文不变只改状态（shaping → shaping）：不升 rev；正文改动：升 rev 并落 revisions
    let (ok, out, _) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "status": "shaping"}),
    );
    assert!(ok && out.contains("rev 1"), "{out}");
    let (ok, out, _) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "status": "shaping", "body": body("只保留上一次快照"), "note": "反方评审后收窄"}),
    );
    assert!(ok && out.contains("rev 2"), "{out}");
    assert_eq!(
        fs::read_dir(dir.join("proposals/P-001/revisions"))
            .unwrap()
            .count(),
        2
    );
    let current = fs::read_to_string(dir.join("proposals/P-001/proposal.md")).unwrap();
    assert!(current.contains("只保留上一次快照") && !current.contains("项目为一级、会话为二级"));
    // 结构化四段落 state.json
    let st = state_json(&f);
    assert_eq!(
        st["proposals"][0]["scenario"],
        "同时开着多个项目时，会话列表混在一起找不到当前项目的会话"
    );
    assert_eq!(st["proposals"][0]["approach"], "只保留上一次快照");
    // 按 id 读提案带当前正文
    let (_, out, _) = run(
        &f.ex,
        "evolution_context",
        serde_json::json!({"id": "P-001"}),
    );
    assert!(out.contains("只保留上一次快照"), "{out}");
    // 决策：options ≥2、推荐越界拒、关联须存在
    let (ok, _, code) = run(
        &f.ex,
        "evolution_request_decision",
        serde_json::json!({"title": "是否持久化快照", "why_user": "涉及隐私", "options": [{"label": "只留内存"}]}),
    );
    assert_eq!((ok, code), (false, Some(8002)));
    let (ok, _, code) = run(
        &f.ex,
        "evolution_request_decision",
        serde_json::json!({"title": "t", "why_user": "w", "options": [{"label": "a"}, {"label": "b"}], "recommendation": 5}),
    );
    assert_eq!((ok, code), (false, Some(8002)));
    let (ok, out, _) = run(
        &f.ex,
        "evolution_request_decision",
        serde_json::json!({
            "title": "是否允许本地保留历史查询结果", "why_user": "涉及用户数据与隐私边界", "recommendation": 1,
            "options": [{"label": "只保留内存快照", "tradeoff": "重启丢失"}, {"label": "允许本地持久化", "tradeoff": "需清理策略"}],
            "opportunity_id": "O-001", "proposal_id": "P-001", "note": "持久化体验更好但需隐私说明"
        }),
    );
    assert!(ok && out.contains("D-001"), "{out}");
    assert!(dir.join("decisions/D-001.json").exists());
    // 待决策上限：再建 5 条后第 7 条被拒 8030（上限 6）
    for i in 2..=6 {
        let (ok, out, _) = run(
            &f.ex,
            "evolution_request_decision",
            serde_json::json!({"title": format!("q{i}"), "why_user": "w", "options": [{"label": "a"}, {"label": "b"}]}),
        );
        assert!(ok, "{out}");
    }
    let (ok, _, code) = run(
        &f.ex,
        "evolution_request_decision",
        serde_json::json!({"title": "q7", "why_user": "w", "options": [{"label": "a"}, {"label": "b"}]}),
    );
    assert_eq!((ok, code), (false, Some(8030)));
    // 上下文决策段只列 pending，不把已 resolved 混进去（本例全 pending）
    let (_, out, _) = run(&f.ex, "evolution_context", serde_json::json!({}));
    assert!(
        out.contains("D-001 [pending]") && out.contains("(none)\n")
            || out.contains("### Resolved decisions"),
        "{out}"
    );
}

#[test]
fn evolution_finish_round_validates_and_records() {
    let f = fx();
    let bad = |args: serde_json::Value| run(&f.ex, "evolution_finish_round", args);
    // 缺 reason / 非法 mode / after 越界 / at 过去 / on_decision 不存在
    let (ok, _, _) = bad(
        serde_json::json!({"outcome": "no_action", "summary": "s", "next_wakeup": {"mode": "after", "after_seconds": 3600}}),
    );
    assert!(!ok);
    let (ok, _, _) = bad(
        serde_json::json!({"outcome": "no_action", "summary": "s", "next_wakeup": {"mode": "weekly", "reason": "r"}}),
    );
    assert!(!ok);
    let (ok, _, _) = bad(
        serde_json::json!({"outcome": "no_action", "summary": "s", "next_wakeup": {"mode": "after", "after_seconds": 5, "reason": "r"}}),
    );
    assert!(!ok);
    let (ok, _, _) = bad(
        serde_json::json!({"outcome": "no_action", "summary": "s", "next_wakeup": {"mode": "at", "at_ms": 1, "reason": "r"}}),
    );
    assert!(!ok);
    let (ok, _, code) = bad(
        serde_json::json!({"outcome": "waiting_decision", "summary": "s", "next_wakeup": {"mode": "on_decision", "decision_ids": ["D-404"], "reason": "r"}}),
    );
    assert_eq!((ok, code), (false, Some(8030)));
    let (ok, _, _) = bad(
        serde_json::json!({"outcome": "bogus", "summary": "s", "next_wakeup": {"mode": "after", "after_seconds": 3600, "reason": "r"}}),
    );
    assert!(!ok);
    // 正常 no_action：roundEnd 落 state.json
    let (ok, out, _) = run(
        &f.ex,
        "evolution_finish_round",
        serde_json::json!({
            "outcome": "no_action", "summary": "没有发现值得推进的事项", "reason": "目标已被计划覆盖",
            "next_wakeup": {"mode": "after", "after_seconds": 86400, "reason": "项目近期无变化", "focus": "检查新提交"}
        }),
    );
    assert!(ok, "{out}");
    let dir = proj_dir(&f);
    let state: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("state.json")).unwrap()).unwrap();
    assert_eq!(state["roundEnd"]["outcome"], "no_action");
    assert_eq!(state["roundEnd"]["nextWakeup"]["afterSeconds"], 86400);
    assert_eq!(state["roundEnd"]["nextWakeup"]["focus"], "检查新提交");
}

#[test]
fn evolution_tools_require_bound_project_and_dir() {
    // 无项目会话（sess-none）→ 8030；未装配 evolution_dir → 8030
    let f = fx();
    match f.ex.execute(
        PermissionMode::AutoEdit,
        &call("evolution_context", serde_json::json!({}), "sess-none"),
    ) {
        ToolOutcome::Blocked { code, .. } => assert_eq!(code, 8030),
        other => panic!("{other:?}"),
    }
    let proj = tempfile::tempdir().unwrap();
    let reg = SessionWorkspaces::new();
    reg.set("s", Some(proj.path().to_path_buf()));
    let mut cfg = ToolsConfig::new(proj.path());
    cfg.policy = Some(ToolPolicy::default());
    cfg.session_workspaces = Some(reg);
    let ex = PipelineExecutor::new(Arc::new(cfg));
    match ex.execute(
        PermissionMode::AutoEdit,
        &call("evolution_context", serde_json::json!({}), "s"),
    ) {
        ToolOutcome::Blocked { code, .. } => assert_eq!(code, 8030),
        other => panic!("{other:?}"),
    }
    // 六件都在注册表；ReadOnly 类别：ask 档不弹确认
    let names: Vec<String> = f.ex.tool_specs().into_iter().map(|s| s.name).collect();
    for n in [
        "evolution_context",
        "evolution_update_doc",
        "evolution_opportunity",
        "evolution_proposal",
        "evolution_request_decision",
        "evolution_finish_round",
    ] {
        assert!(names.iter().any(|x| x == n), "缺 {n}");
    }
    let c = call(
        "evolution_opportunity",
        serde_json::json!({"title": "x"}),
        "sess-evo",
    );
    assert!(matches!(
        f.ex.check(PermissionMode::Ask, &c),
        bbrt_session::CheckOutcome::Allow { .. }
    ));
}

// ── v2 机制修订 ──────────────────────────────────────────────────────────────

#[test]
fn evolution_v2_evidence_must_be_verifiable() {
    let f = fx();
    // 无 evidence → 8002
    let (ok, out, code) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"title": "暗色模式", "problem": "夜间刺眼"}),
    );
    assert_eq!((ok, code), (false, Some(8002)), "{out}");
    // 空数组同效
    let (ok, _, code) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"title": "暗色模式", "evidence": []}),
    );
    assert_eq!((ok, code), (false, Some(8002)));
    // 不可核实的条目被点名，三种合规形态在文案里
    let (ok, out, code) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"title": "暗色模式", "evidence": ["用户觉得不错", "src/theme.rs:88"]}),
    );
    assert_eq!((ok, code), (false, Some(8002)), "{out}");
    assert!(
        out.contains("「用户觉得不错」") && !out.contains("「src/theme.rs:88」"),
        "{out}"
    );
    assert!(
        out.contains("路径:行号") && out.contains("sess_") && out.contains("http"),
        "{out}"
    );
    // 三种合规形态各建一条
    for ev in [
        serde_json::json!("client/src/theme.rs:120"),
        serde_json::json!("见会话 sess_deadbeef00112233 的讨论"),
        serde_json::json!("https://example.com/contrast-guide"),
    ] {
        let (ok, out, _) = run(
            &f.ex,
            "evolution_opportunity",
            serde_json::json!({"title": format!("暗色模式 {ev}"), "evidence": [ev]}),
        );
        assert!(ok, "{ev}: {out}");
    }
    // 更新已有机会时传了 evidence 也检：合规通过，不合规拒
    let (ok, out, _) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"id": "O-001", "evidence": ["docs/dark.md:3"]}),
    );
    assert!(ok, "{out}");
    let (ok, _, code) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"id": "O-001", "evidence": ["随便说说"]}),
    );
    assert_eq!((ok, code), (false, Some(8002)));
    // 未知 budget_class → 8002
    let (ok, _, code) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"title": "x", "evidence": ["a.rs:1"], "budget_class": "whim"}),
    );
    assert_eq!((ok, code), (false, Some(8002)));
}

#[test]
fn evolution_v2_confirm_is_idempotent_per_round_and_gates_promote() {
    let f = fx();
    run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"title": "结果对比", "evidence": ["src/cmp.rs:10"]}),
    );
    // 首轮创建 confirmed_rounds=0 → proposed 被拒 8030
    let (ok, out, code) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"id": "O-001", "status": "proposed"}),
    );
    assert_eq!((ok, code), (false, Some(8030)), "{out}");
    assert!(
        out.contains("confirmed_rounds=0") && out.contains("下轮复核"),
        "{out}"
    );
    // 上下文标待复核 + confirmed: 0
    let (_, out, _) = run(
        &f.ex,
        "evolution_context",
        serde_json::json!({"include": ["opportunities"]}),
    );
    assert!(
        out.contains("待复核（confirmed=0，本轮先复核）: O-001") && out.contains("confirmed: 0"),
        "{out}"
    );
    // confirm 须给 id
    let (ok, _, code) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"action": "confirm"}),
    );
    assert_eq!((ok, code), (false, Some(8002)));
    // 壳写当前轮 r1；同轮两次 confirm 只计一次
    write_project(&f, "r1", 3, None);
    let (ok, out, _) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"id": "O-001", "action": "confirm"}),
    );
    assert!(ok && out.contains("confirmed_rounds=1"), "{out}");
    let (ok, out, _) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"id": "O-001", "action": "confirm"}),
    );
    assert!(ok && out.contains("本轮已确认过"), "{out}");
    let st = state_json(&f);
    assert_eq!(st["opportunities"][0]["confirmedRounds"], 1);
    assert_eq!(st["opportunities"][0]["lastConfirmedRound"], "r1");
    assert_eq!(
        st["opportunities"][0]["status"], "investigating",
        "confirm 不改 status"
    );
    // confirm 后可升提案
    let (ok, out, _) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"id": "O-001", "status": "proposed"}),
    );
    assert!(ok, "{out}");
    // 下一轮再确认 +1
    write_project(&f, "r2", 3, None);
    run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"id": "O-001", "action": "confirm"}),
    );
    assert_eq!(state_json(&f)["opportunities"][0]["confirmedRounds"], 2);
}

#[test]
fn evolution_v2_tendency_budget_and_curiosity_quota() {
    let f = fx();
    // tendency=1：新机会/轮 = 0 → 任何新建被拒
    write_project(&f, "r1", 1, None);
    let (ok, out, code) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"title": "a", "evidence": ["a.rs:1"]}),
    );
    assert_eq!((ok, code), (false, Some(8030)), "{out}");
    assert!(
        out.contains("tendency=1") && out.contains("上限 0") && out.contains("下轮再提"),
        "{out}"
    );
    // 复核不吃预算：没机会可复核，这里只验用户覆盖值生效
    write_project(&f, "r1", 1, Some(1));
    let (ok, out, _) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"title": "a", "evidence": ["a.rs:1"]}),
    );
    assert!(ok, "覆盖值优先于倾向表: {out}");
    let (ok, _, code) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"title": "b", "evidence": ["b.rs:1"]}),
    );
    assert_eq!((ok, code), (false, Some(8030)), "覆盖上限 1，第二条超");
    // 新一轮预算重新计
    write_project(&f, "r2", 1, Some(1));
    let (ok, out, _) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"title": "c", "evidence": ["c.rs:1"]}),
    );
    assert!(ok, "{out}");
    // tendency=3：上限 2，curiosity 配额 1——两条 goal 后第三条拒；curiosity 第二条拒
    write_project(&f, "r3", 3, None);
    let (ok, out, _) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"title": "g1", "evidence": ["g.rs:1"]}),
    );
    assert!(ok, "{out}");
    let (ok, out, _) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"title": "c1", "evidence": ["c.rs:1"], "budget_class": "curiosity"}),
    );
    assert!(ok, "{out}");
    let c1 = state_json(&f)["opportunities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["title"] == "c1")
        .cloned()
        .expect("c1");
    assert_eq!(c1["budgetClass"], "curiosity");
    assert_eq!(c1["originRound"], "r3");
    let (ok, out, code) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"title": "g2", "evidence": ["g.rs:2"]}),
    );
    assert_eq!((ok, code), (false, Some(8030)), "新机会上限 2: {out}");
    assert!(out.contains("上限 2"), "{out}");
    // 用户覆盖放开新机会数后，curiosity 仍受配额 1 约束
    write_project(&f, "r3", 3, Some(5));
    let (ok, out, code) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"title": "c2", "evidence": ["c.rs:2"], "budget_class": "curiosity"}),
    );
    assert_eq!((ok, code), (false, Some(8030)), "{out}");
    assert!(
        out.contains("好奇心配额") && out.contains("配额 1"),
        "{out}"
    );
    let (ok, out, _) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"title": "g3", "evidence": ["g.rs:3"]}),
    );
    assert!(ok, "{out}");
    // 更新已有机会不吃预算
    let (ok, out, _) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"id": "O-001", "status": "watching"}),
    );
    assert!(ok, "{out}");
}

#[test]
fn evolution_v2_severity_high_bypasses_pending_cap() {
    let f = fx();
    // 枚举校验
    let (ok, out, code) = run(
        &f.ex,
        "evolution_request_decision",
        serde_json::json!({"title": "t", "why_user": "w", "options": [{"label": "a"}, {"label": "b"}], "severity": "critical"}),
    );
    assert_eq!((ok, code), (false, Some(8002)), "{out}");
    let (ok, _, code) = run(
        &f.ex,
        "evolution_request_decision",
        serde_json::json!({"title": "t", "why_user": "w", "options": [{"label": "a"}, {"label": "b"}], "kind": "budget"}),
    );
    assert_eq!((ok, code), (false, Some(8002)));
    for i in 1..=6 {
        let (ok, out, _) = run(
            &f.ex,
            "evolution_request_decision",
            serde_json::json!({"title": format!("q{i}"), "why_user": "w", "options": [{"label": "a"}, {"label": "b"}]}),
        );
        assert!(ok, "{out}");
    }
    let (ok, out, code) = run(
        &f.ex,
        "evolution_request_decision",
        serde_json::json!({"title": "q7", "why_user": "w", "options": [{"label": "a"}, {"label": "b"}]}),
    );
    assert_eq!((ok, code), (false, Some(8030)), "{out}");
    assert!(
        out.contains("待决策已满 6 条") && out.contains("severity=high"),
        "{out}"
    );
    // severity=high 穿透上限，落盘 severity/kind
    let (ok, out, _) = run(
        &f.ex,
        "evolution_request_decision",
        serde_json::json!({
            "title": "线上数据是否会丢", "why_user": "风险偏好", "options": [{"label": "回滚"}, {"label": "热修"}],
            "severity": "high", "kind": "risk"
        }),
    );
    assert!(ok && out.contains("D-007"), "{out}");
    let d: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(proj_dir(&f).join("decisions/D-007.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        (d["severity"].as_str(), d["kind"].as_str()),
        (Some("high"), Some("risk"))
    );
    // 缺省 normal/other
    let d1: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(proj_dir(&f).join("decisions/D-001.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        (d1["severity"].as_str(), d1["kind"].as_str()),
        (Some("normal"), Some("other"))
    );
}

#[test]
fn evolution_v2_rejected_duplicate_check_and_explicit_override() {
    let f = fx();
    run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"title": "导出查询结果为 CSV 文件", "problem": "用户要把结果发给同事", "evidence": ["src/export.rs:20"]}),
    );
    run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"id": "O-001", "status": "rejected", "reason": "用户已经有导出 Excel 插件，不做"}),
    );
    // 上下文出已否决段
    let (_, out, _) = run(
        &f.ex,
        "evolution_context",
        serde_json::json!({"include": ["rejected"]}),
    );
    assert!(
        out.contains("## Rejected (do not re-raise")
            && out.contains("- O-001 导出查询结果为 CSV 文件 — 用户已经有导出 Excel 插件"),
        "{out}"
    );
    assert!(!out.contains("## Opportunities"), "{out}");
    // 换说法但主题与理由重合 → 8030 并点名（Jaccard ≥0.4）
    let (ok, out, code) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"title": "导出查询结果为 CSV 文件", "problem": "用户已经有导出 Excel 插件，不做", "evidence": ["src/export.rs:21"]}),
    );
    assert_eq!((ok, code), (false, Some(8030)), "{out}");
    assert!(
        out.contains("与 O-001 已否决事项相似度过高")
            && out.contains("explicit_not_duplicate_of=[\"O-001\"]"),
        "{out}"
    );
    // 不同话题不受影响；同一话题但措辞差异大（重合度 <0.4）也放行——查重只拦近似重提
    for (t, p) in [
        ("深色主题", "夜间刺眼"),
        ("把查询结果导出为 CSV", "用户要发给同事"),
    ] {
        let (ok, out, _) = run(
            &f.ex,
            "evolution_opportunity",
            serde_json::json!({"title": t, "problem": p, "evidence": ["src/theme.rs:3"]}),
        );
        assert!(ok, "{t}: {out}");
    }
    // 显式声明放行
    let (ok, out, _) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({
            "title": "导出查询结果为 CSV 文件", "problem": "用户已经有导出 Excel 插件，不做", "evidence": ["src/export.rs:22"],
            "explicit_not_duplicate_of": ["O-001"]
        }),
    );
    assert!(ok, "{out}");
    // 提案同样查重：已否决提案 vs 新提案 title+note
    let opp = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"title": "快捷键体系", "evidence": ["src/keys.rs:1"]}),
    );
    assert!(opp.0, "{}", opp.1);
    let o_id = ["O-004", "O-005", "O-006"]
        .into_iter()
        .find(|id| opp.1.contains(id))
        .expect("快捷键机会 id");
    // 建提案须先经一轮确认（v2 两轮确认制）
    let (ok, out, _) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"title": "统一用 Vim 风格快捷键", "status": "draft", "opportunity_id": o_id, "body": body("统一用 Vim 风格"), "note": "用户习惯 Emacs 键位，不做"}),
    );
    assert!(!ok, "未确认不得建提案: {out}");
    run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"id": o_id, "action": "confirm"}),
    );
    let (ok, out, _) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"title": "统一用 Vim 风格快捷键", "status": "draft", "opportunity_id": o_id, "body": body("统一用 Vim 风格"), "note": "用户习惯 Emacs 键位，不做"}),
    );
    assert!(ok, "{out}");
    run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "status": "rejected", "note": "用户习惯 Emacs 键位，不做"}),
    );
    let (ok, out, code) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"title": "统一用 Vim 风格的快捷键", "status": "draft", "opportunity_id": o_id, "body": body("统一用 Vim 风格 b2"), "note": "用户习惯 Emacs 键位，不做"}),
    );
    assert_eq!((ok, code), (false, Some(8030)), "{out}");
    assert!(out.contains("与 P-001 已否决事项相似度过高"), "{out}");
    let (ok, out, _) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"title": "统一用 Vim 风格的快捷键", "status": "draft", "opportunity_id": o_id, "body": body("统一用 Vim 风格 b3"), "note": "用户习惯 Emacs 键位，不做", "explicit_not_duplicate_of": ["P-001"]}),
    );
    assert!(ok, "{out}");
    // 已否决段含提案、按更新时间倒序（P-001 最新在前）、不带 include 时也在
    let (_, out, _) = run(&f.ex, "evolution_context", serde_json::json!({}));
    let r = out.find("## Rejected").expect("rejected section");
    let tail = &out[r..];
    let p1 = tail
        .find("- P-001 统一用 Vim 风格快捷键 — 用户习惯 Emacs 键位，不做")
        .expect("P-001 line");
    let o1 = tail.find("- O-001 ").expect("O-001 line");
    assert!(p1 < o1, "最新在前: {tail}");
}

#[test]
fn evolution_v2_rounds_section_carries_visible_outcome() {
    let f = fx();
    let _ = run(
        &f.ex,
        "evolution_update_doc",
        serde_json::json!({"doc": "overview", "content": "# 项目"}),
    );
    let dir = proj_dir(&f);
    let mut lines = Vec::new();
    for (i, vis) in [(1, true), (2, false)] {
        let mut v = serde_json::json!({
            "startedAt": 1700 + i, "trigger": "schedule", "outcome": "no_action", "summary": format!("s{i}")
        });
        if i == 1 {
            v["visibleOutcome"] = serde_json::json!(vis);
        }
        lines.push(v.to_string());
    }
    fs::write(dir.join("rounds.jsonl"), lines.join("\n") + "\n").unwrap();
    let (_, out, _) = run(
        &f.ex,
        "evolution_context",
        serde_json::json!({"include": ["rounds"]}),
    );
    let l1 = out
        .lines()
        .find(|l| l.contains("[1702]"))
        .expect("round 2 line");
    let l2 = out
        .lines()
        .find(|l| l.contains("[1701]"))
        .expect("round 1 line");
    assert!(
        l1.ends_with(":: s2") && !l1.contains("visibleOutcome"),
        "{l1}"
    );
    assert!(
        l2.contains("visibleOutcome=true") && l2.ends_with(":: s1"),
        "{l2}"
    );
}

// ── v2.1 提案四段式 / 反方评审 / 状态迁移 ────────────────────────────────────
//
// 前置：一个已确认的机会（两轮确认制），返回其 id。无 project.json 时 confirm 不做同轮幂等。

fn confirmed_opportunity(f: &Fx, overlap: bool) -> &'static str {
    let (ok, out, _) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({
            "title": "会话列表按项目分组", "evidence": ["src/list.rs:10"],
            "user_activity_overlap": overlap
        }),
    );
    assert!(ok, "{out}");
    assert!(out.contains("O-001"), "{out}");
    "O-001"
}

#[test]
fn evolution_v21_body_must_be_structured_four_parts_without_code() {
    let f = fx();
    let o = confirmed_opportunity(&f, false);
    run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"id": o, "action": "confirm"}),
    );
    // body 为字符串（V1 自由 Markdown）→ 8002
    let (ok, out, code) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"title": "t", "status": "draft", "opportunity_id": o, "body": "# 方案 v1\n自由正文"}),
    );
    assert_eq!((ok, code), (false, Some(8002)), "{out}");
    assert!(out.contains("body 须为对象"), "{out}");
    // 缺 cost → 8002 并点名
    let (ok, out, code) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"title": "t", "status": "draft", "opportunity_id": o,
            "body": {"scenario": "a", "current": "b", "approach": "c"}}),
    );
    assert_eq!((ok, code), (false, Some(8002)), "{out}");
    assert!(out.contains("cost"), "{out}");
    // 空串同缺
    let (ok, _, code) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"title": "t", "status": "draft", "opportunity_id": o,
            "body": {"scenario": "a", "current": "b", "approach": "c", "cost": "  "}}),
    );
    assert_eq!((ok, code), (false, Some(8002)));
    // 四段含文件名 .tsx → 8002；其它代码标识符形态逐个拒（fn / function / 调用 / research 笔记引用以外的扩展名）
    for bad in [
        serde_json::json!("改 SessionList.tsx 的排序"),
        serde_json::json!("新增 fn group_by_sessions"),
        serde_json::json!("调用 function renderGroup()"),
        serde_json::json!("复用 groupSessions( )"),
        serde_json::json!("复用 groupSessions()"),
        serde_json::json!("见 src/main.rs 与 docs/a.md"),
    ] {
        let (ok, out, code) = run(
            &f.ex,
            "evolution_proposal",
            serde_json::json!({"title": "t", "status": "draft", "opportunity_id": o,
                "body": {"scenario": bad, "current": "b", "approach": "c", "cost": "d"}}),
        );
        assert_eq!((ok, code), (false, Some(8002)), "{bad}: {out}");
        assert!(out.contains("不写实现细节"), "{out}");
    }
    // note 同受扫描；中文括号与句末括号不算调用形态；括号内不闭合也不算
    let (ok, _, code) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"title": "t", "status": "draft", "opportunity_id": o,
            "body": {"scenario": "a", "current": "b", "approach": "c", "cost": "d"}, "note": "见 foo.rs:12"}),
    );
    assert_eq!((ok, code), (false, Some(8002)));
    for fine in [
        "按项目分组（折叠态显示角标）",
        "折叠后的高度变化（见下）",
        "仅保留最近 N 个（可配置）",
        "代价是列表变高（约 20%）",
    ] {
        let (ok, out, _) = run(
            &f.ex,
            "evolution_proposal",
            serde_json::json!({"title": "t", "status": "draft", "opportunity_id": o,
                "body": {"scenario": fine, "current": "b", "approach": "c", "cost": "d"}}),
        );
        assert!(ok, "{fine}: {out}");
    }
    // 超长（>200 字）→ 8002；research_ref 可选且可指向 research 文件
    let long = "字".repeat(201);
    let (ok, out, code) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"title": "t", "status": "draft", "opportunity_id": o,
            "body": {"scenario": long, "current": "b", "approach": "c", "cost": "d"}}),
    );
    assert_eq!((ok, code), (false, Some(8002)), "{out}");
    assert!(out.contains("scenario（201 字）"), "{out}");
    let (ok, out, _) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"title": "t", "status": "draft", "opportunity_id": o,
            "body": {"scenario": "a", "current": "b", "approach": "c", "cost": "d", "research_ref": "技术细节见 research/O-001.md"}}),
    );
    assert!(ok, "{out}");
    let st = state_json(&f);
    let last = st["proposals"].as_array().unwrap().last().unwrap();
    assert_eq!(last["researchRef"], "技术细节见 research/O-001.md");
    assert_eq!(last["userVisible"], false);
    assert!(last["reviews"].as_array().unwrap().is_empty());
    let pid = last["id"].as_str().unwrap();
    let md = fs::read_to_string(proj_dir(&f).join(format!("proposals/{pid}/proposal.md"))).unwrap();
    assert!(
        md.contains("技术细节：技术细节见 research/O-001.md"),
        "{md}"
    );
    // 前面几条没传 research_ref 的提案：字段缺省空串，文件里不出「技术细节」行
    let first = fs::read_to_string(proj_dir(&f).join("proposals/P-001/proposal.md")).unwrap();
    assert!(!first.contains("技术细节"), "{first}");
}

#[test]
fn evolution_v21_overlap_opportunity_needs_second_confirmation() {
    let f = fx();
    let o = confirmed_opportunity(&f, true);
    // overlap=true：confirmed=1 建提案 → 8030
    run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"id": o, "action": "confirm"}),
    );
    let (ok, out, code) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"title": "t", "status": "draft", "opportunity_id": o, "body": body("x")}),
    );
    assert_eq!((ok, code), (false, Some(8030)), "{out}");
    assert!(
        out.contains("与用户近期活动重叠") && out.contains("再观察一轮"),
        "{out}"
    );
    // 标记落盘；再确认一轮后可建
    assert_eq!(
        state_json(&f)["opportunities"][0]["userActivityOverlap"],
        true
    );
    run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"id": o, "action": "confirm"}),
    );
    let (ok, out, _) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"title": "t", "status": "draft", "opportunity_id": o, "body": body("x")}),
    );
    assert!(ok, "{out}");
}

/// 已建好的 shaping 提案 + 一个 pending 的方向决策 D-001
fn shaping_proposal(f: &Fx, user_visible: bool) -> (&'static str, &'static str) {
    let o = confirmed_opportunity(f, false);
    run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"id": o, "action": "confirm"}),
    );
    let (ok, out, _) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"title": "会话列表分组", "status": "shaping", "opportunity_id": o,
            "body": body("项目为一级"), "user_visible": user_visible}),
    );
    assert!(ok && out.contains("P-001"), "{out}");
    let (ok, out, _) = run(
        &f.ex,
        "evolution_request_decision",
        serde_json::json!({
            "title": "列表按项目还是按时间", "why_user": "改变每日看到的界面", "kind": "direction",
            "options": [{"label": "按项目分组"}, {"label": "保持按时间"}],
            "proposal_id": "P-001"
        }),
    );
    assert!(ok && out.contains("D-001"), "{out}");
    ("O-001", "D-001")
}

/// 模拟壳侧 evolution_comment：追加 UserComment 并把 status 回 shaping
fn push_comment(f: &Fx, pid: &str, text: &str) {
    let path = proj_dir(f).join("state.json");
    let mut st: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    let p = st["proposals"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|p| p["id"] == pid)
        .unwrap();
    p["status"] = serde_json::json!("shaping");
    p["userComments"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({"at": 1, "text": text, "consumedRound": null}));
    fs::write(&path, st.to_string()).unwrap();
}

/// 模拟壳侧 evolution_decide：把决策置 resolved 并记 resolution
fn resolve_decision(f: &Fx, did: &str, option_index: usize) {
    let path = proj_dir(f).join(format!("decisions/{did}.json"));
    let mut d: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    d["status"] = serde_json::json!("resolved");
    d["resolution"] =
        serde_json::json!({"optionIndex": option_index, "text": "", "note": "", "at": 2});
    d["resolvedAt"] = serde_json::json!(2);
    fs::write(path, d.to_string()).unwrap();
}

#[test]
fn evolution_v21_reviewing_gates_consumed_comments_and_direction_decision() {
    let f = fx();
    let (_o, did) = shaping_proposal(&f, true);
    // (a) 未消化补充 → 8030
    push_comment(&f, "P-001", "希望折叠态显示运行数");
    let (ok, out, code) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "status": "reviewing"}),
    );
    assert_eq!((ok, code), (false, Some(8030)), "{out}");
    assert!(
        out.contains("未消化") && out.contains("consumed_comment_idx"),
        "{out}"
    );
    // 上下文行带 comments pending: 1 / userVisible=true
    let (_, out, _) = run(
        &f.ex,
        "evolution_context",
        serde_json::json!({"include": ["proposals"]}),
    );
    assert!(
        out.contains("userVisible=true; comments pending: 1; reviews: 0"),
        "{out}"
    );
    // 消化下标越界 → 8002；消化后 consumed_round 落当前 round
    let (ok, _, code) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "status": "reviewing", "consumed_comment_idx": [3]}),
    );
    assert_eq!((ok, code), (false, Some(8002)));
    write_project(&f, "r5", 3, None);
    // (b) 补充已消化，但 user_visible 且决策仍 pending → 8030
    let (ok, out, code) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "status": "reviewing", "direction_decision_id": did, "consumed_comment_idx": [0]}),
    );
    assert_eq!((ok, code), (false, Some(8030)), "{out}");
    assert!(out.contains("须先建方向决策卡"), "{out}");
    // consumed_round 已置（即使本次迁移被拒，消化是事实）
    let st = state_json(&f);
    assert_eq!(st["proposals"][0]["userComments"][0]["consumedRound"], "r5");
    assert_eq!(st["proposals"][0]["directionDecisionId"], did);
    // 决策 resolved 后放行进 reviewing
    resolve_decision(&f, did, 0);
    let (ok, out, _) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "status": "reviewing"}),
    );
    assert!(ok, "{out}");
    assert_eq!(state_json(&f)["proposals"][0]["status"], "reviewing");
    // direction_decision_id 指向不存在的决策 → 8030
    let (ok, _, code) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "status": "shaping", "direction_decision_id": "D-404"}),
    );
    assert_eq!((ok, code), (false, Some(8030)));
    // 非 user_visible 提案不看方向决策
    let f2 = fx();
    let _ = shaping_proposal(&f2, false);
    let (ok, out, _) = run(
        &f2.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "status": "reviewing"}),
    );
    assert!(ok, "非 user_visible 直接进 reviewing: {out}");
}

#[test]
fn evolution_v21_final_requires_approved_review_with_all_objections_addressed() {
    let f = fx();
    let _ = shaping_proposal(&f, false);
    run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "status": "reviewing"}),
    );
    // 无 Review 直接 final → 8030
    let (ok, out, code) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "status": "final"}),
    );
    assert_eq!((ok, code), (false, Some(8030)), "{out}");
    assert!(out.contains("未经反方评审通过"), "{out}");
    // review 参数校验：缺 run_id / verdict 三值 / objections ≤8 / addressed 等长 / 无空回应
    let (ok, _, code) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "action": "review", "verdict": "approve"}),
    );
    assert_eq!((ok, code), (false, Some(8002)));
    let (ok, _, code) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "action": "review", "run_id": "agent-1", "verdict": "meh"}),
    );
    assert_eq!((ok, code), (false, Some(8002)));
    let (ok, out, code) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "action": "review", "run_id": "agent-1", "verdict": "revise",
        "objections": ["a", "b"], "addressed": ["x"]}),
    );
    assert_eq!((ok, code), (false, Some(8002)), "{out}");
    assert!(out.contains("等长"), "{out}");
    let nine: Vec<String> = (1..=9).map(|i| format!("o{i}")).collect();
    let (ok, _, code) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "action": "review", "run_id": "agent-1", "verdict": "revise",
        "objections": nine, "addressed": Vec::<String>::new()}),
    );
    assert_eq!((ok, code), (false, Some(8002)));
    let (ok, _, code) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "action": "review", "run_id": "agent-1", "verdict": "revise",
        "objections": ["a"], "addressed": [""]}),
    );
    assert_eq!((ok, code), (false, Some(8002)));
    let (ok, _, code) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-404", "action": "review", "run_id": "agent-1", "verdict": "approve"}),
    );
    assert_eq!((ok, code), (false, Some(8030)));
    assert!(
        state_json(&f)["proposals"][0]["reviews"]
            .as_array()
            .unwrap()
            .is_empty(),
        "被拒的 review 不落盘"
    );
    // verdict=revise 落记录、不改 status
    write_project(&f, "r7", 3, None);
    let (ok, out, _) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "action": "review", "run_id": "agent-1", "verdict": "revise",
        "objections": ["折叠态看不出哪个项目在跑"], "addressed": ["接受，加运行数角标"]}),
    );
    assert!(
        ok && out.contains("评审 #1") && out.contains("verdict=revise"),
        "{out}"
    );
    let st = state_json(&f);
    assert_eq!(
        st["proposals"][0]["status"], "reviewing",
        "revise 不改 status"
    );
    assert_eq!(st["proposals"][0]["reviews"][0]["roundId"], "r7");
    assert_eq!(
        st["proposals"][0]["reviews"][0]["verified"],
        serde_json::Value::Null
    );
    // 最后一条是 revise → final 仍拒
    let (ok, _, code) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "status": "final"}),
    );
    assert_eq!((ok, code), (false, Some(8030)));
    // approve + 等长回应 → final 通过
    let (ok, out, _) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "action": "review", "run_id": "agent-2", "verdict": "approve",
        "objections": ["成本一栏没提折叠后的高度"], "addressed": ["已补进 cost"]}),
    );
    assert!(ok && out.contains("评审 #2"), "{out}");
    let (ok, out, _) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "status": "final"}),
    );
    assert!(ok, "{out}");
    // 上下文行 reviews: 2 (last=approve)；详情把评审与回应逐条列出
    let (_, out, _) = run(
        &f.ex,
        "evolution_context",
        serde_json::json!({"include": ["proposals"]}),
    );
    assert!(out.contains("reviews: 2 (last=approve)"), "{out}");
    let (_, out, _) = run(
        &f.ex,
        "evolution_context",
        serde_json::json!({"id": "P-001"}),
    );
    assert!(
        out.contains("## Reviews")
            && out.contains("verdict=revise run=agent-1")
            && out.contains("反方: 成本一栏没提折叠后的高度")
            && out.contains("回应: 已补进 cost"),
        "{out}"
    );
    // verified=false 的 approve（壳侧对账判编造）视同未通过：回 shaping 再 final → 8030
    {
        let path = proj_dir(&f).join("state.json");
        let mut st: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let p = st["proposals"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .next()
            .unwrap();
        p["status"] = serde_json::json!("shaping");
        p["reviews"][1]["verified"] = serde_json::json!(false);
        fs::write(path, st.to_string()).unwrap();
    }
    let (ok, out, code) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "status": "final"}),
    );
    assert_eq!((ok, code), (false, Some(8030)), "{out}");
    assert!(out.contains("verified=false"), "{out}");
}

#[test]
fn evolution_v21_review_reject_auto_rejects_until_revised() {
    let f = fx();
    let _ = shaping_proposal(&f, false);
    run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "status": "reviewing"}),
    );
    // reject 无 objections 不合理 → 8002
    let (ok, _, code) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "action": "review", "run_id": "r1", "verdict": "reject"}),
    );
    assert_eq!((ok, code), (false, Some(8002)));
    let (ok, out, _) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "action": "review", "run_id": "r1", "verdict": "reject",
        "objections": ["与上个月否决的方案相同", "成本被低估"], "addressed": ["不成立，情况已变", "已补数据"]}),
    );
    assert!(ok && out.contains("已自动置 rejected"), "{out}");
    let st = state_json(&f);
    assert_eq!(st["proposals"][0]["status"], "rejected");
    assert_eq!(
        st["proposals"][0]["note"],
        "反方评审否决：与上个月否决的方案相同"
    );
    // 进已否决清单（否决查重源）
    let (_, out, _) = run(
        &f.ex,
        "evolution_context",
        serde_json::json!({"include": ["rejected"]}),
    );
    assert!(
        out.contains("- P-001 会话列表分组 — 反方评审否决：与上个月否决的方案相同"),
        "{out}"
    );
    // 被拒后不改正文直接回 reviewing → 8030
    let (ok, out, code) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "status": "reviewing"}),
    );
    assert_eq!((ok, code), (false, Some(8030)), "{out}");
    assert!(out.contains("上次评审被拒"), "{out}");
    // 修订正文（rev +1）后可回 reviewing
    let (ok, out, _) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "status": "reviewing", "body": body("按项目分组，折叠态显示运行数")}),
    );
    assert!(ok && out.contains("rev 2"), "{out}");
    assert_eq!(state_json(&f)["proposals"][0]["status"], "reviewing");
    // 仍不能 final：最后一条评审是 reject（且发生在旧 revision）→ 须新一轮 approve
    let (ok, _, code) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "status": "final"}),
    );
    assert_eq!((ok, code), (false, Some(8030)));
    // 显式 rejected 须给 note（理由）
    let (ok, _, code) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "status": "rejected"}),
    );
    assert_eq!((ok, code), (false, Some(8002)));
    let (ok, _, _) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "status": "rejected", "note": "用户觉得不值"}),
    );
    assert!(ok);
    // accepted / deferred 不拦（用户的定夺）
    let (ok, _, _) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "status": "deferred"}),
    );
    assert!(ok);
}

// ── v3 §5 实施轮：evolution_finish_implement ──────────────────────────────────

/// v3 前置：一个定稿（final）的提案 P-001。两轮确认制按跨轮走——机会在 r1 建，r2 才 confirm
/// （project.json 的 activeRoundId 两次不同：confirm 同轮不计，与 r1 建机会的那轮区分开）
fn v3_final_proposal(f: &Fx) -> &'static str {
    write_project(f, "r1", 3, None);
    let o = confirmed_opportunity(f, false);
    assert_eq!(state_json(f)["opportunities"][0]["originRound"], "r1");
    write_project(f, "r2", 3, None);
    let (ok, out, _) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"id": o, "action": "confirm"}),
    );
    assert!(
        ok && out.contains("confirmed_rounds=1"),
        "跨轮 confirm 应计 1: {out}"
    );
    let (ok, out, _) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"title": "会话列表按项目分组", "status": "shaping", "opportunity_id": o,
            "body": body("项目为一级")}),
    );
    assert!(ok && out.contains("P-001"), "{out}");
    let (ok, out, _) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "status": "reviewing"}),
    );
    assert!(ok, "{out}");
    let (ok, out, _) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "action": "review", "run_id": "agent-v3", "verdict": "approve",
            "objections": ["cost 没提折叠后的高度"], "addressed": ["已补进 cost"]}),
    );
    assert!(ok, "{out}");
    let (ok, out, _) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "status": "final"}),
    );
    assert!(ok, "{out}");
    assert_eq!(state_json(f)["proposals"][0]["status"], "final");
    "P-001"
}

#[test]
fn evolution_v3_finish_implement_writes_record_and_sets_status() {
    let f = fx();
    let pid = v3_final_proposal(&f);
    // 参数校验：缺 proposal_id / 未知 outcome / summary 超长 → 8002；提案不存在 → 8030
    let (ok, _, code) = run(
        &f.ex,
        "evolution_finish_implement",
        serde_json::json!({"outcome": "implemented", "summary": "x"}),
    );
    assert_eq!((ok, code), (false, Some(8002)));
    let (ok, _, code) = run(
        &f.ex,
        "evolution_finish_implement",
        serde_json::json!({"proposal_id": pid, "outcome": "done", "summary": "x"}),
    );
    assert_eq!((ok, code), (false, Some(8002)));
    let (ok, _, code) = run(
        &f.ex,
        "evolution_finish_implement",
        serde_json::json!({"proposal_id": pid, "outcome": "partial", "summary": "x"}),
    );
    assert_eq!((ok, code), (false, Some(8002)), "partial 须给 branch");
    let (ok, _, code) = run(
        &f.ex,
        "evolution_finish_implement",
        serde_json::json!({"proposal_id": "P-404", "outcome": "aborted", "summary": "x"}),
    );
    assert_eq!((ok, code), (false, Some(8030)));
    assert!(
        !proj_dir(&f).join("proposals/P-404/implement.json").exists(),
        "被拒的调用不落盘"
    );
    // 实施状态只能经 finish_implement 写入（协调者直接置 implemented → 8030）
    let (ok, _, code) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": pid, "status": "implemented"}),
    );
    assert_eq!((ok, code), (false, Some(8030)));
    // implemented：implement.json 落一条（带 at / roundId=r2 / 分支 / commits / 门禁证据），状态 implemented
    let (ok, out, _) = run(
        &f.ex,
        "evolution_finish_implement",
        serde_json::json!({
            "proposal_id": pid, "outcome": "implemented",
            "summary": "会话列表按项目分组，折叠态显示运行数",
            "branch": "evo/P-001-1734880000", "commits": ["a1b2c3 列表按项目分组", "d4e5f6 折叠态角标"],
            "impl_dir": "/data/evolution/worktrees/P-001-1734880000",
            "tests_run": 12, "tests_passed": 12,
            "gate_tail": "cargo test -p client: 12 passed\nmake verify: OK"
        }),
    );
    assert!(
        ok && out.contains("#1") && out.contains("implemented"),
        "{out}"
    );
    let path = proj_dir(&f)
        .join("proposals")
        .join(pid)
        .join("implement.json");
    let recs: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    let recs = recs.as_array().unwrap();
    assert_eq!(recs.len(), 1);
    assert_eq!(recs[0]["outcome"], "implemented");
    assert_eq!(recs[0]["roundId"], "r2");
    assert_eq!(recs[0]["branch"], "evo/P-001-1734880000");
    assert_eq!(recs[0]["commits"][1], "d4e5f6 折叠态角标");
    assert_eq!(recs[0]["testsRun"], 12);
    assert_eq!(recs[0]["testsPassed"], 12);
    assert!(recs[0]["at"].as_i64().unwrap() > 0);
    let st = state_json(&f);
    assert_eq!(st["proposals"][0]["status"], "implemented");
    // 再跑一轮（partial）：历史 append 为 #2，状态保持 implemented
    let (ok, out, _) = run(
        &f.ex,
        "evolution_finish_implement",
        serde_json::json!({"proposal_id": pid, "outcome": "partial", "summary": "剩余：Windows 分支未验",
            "branch": "evo/P-001-1734890000", "tests_run": 3, "tests_passed": 2, "gate_tail": "1 failed"}),
    );
    assert!(ok && out.contains("#2"), "{out}");
    let recs: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(recs.as_array().unwrap().len(), 2);
    assert_eq!(recs[1]["outcome"], "partial");
    assert_eq!(state_json(&f)["proposals"][0]["status"], "implemented");
    // failed：记录落盘但状态不动（另一夹具：final 提案 → failed → 仍 final）
    let f2 = fx();
    let pid2 = v3_final_proposal(&f2);
    let (ok, out, _) = run(
        &f2.ex,
        "evolution_finish_implement",
        serde_json::json!({"proposal_id": pid2, "outcome": "failed", "summary": "门禁不过，方案不成立",
            "branch": "evo/P-001-x", "tests_run": 5, "tests_passed": 3, "gate_tail": "2 failed"}),
    );
    assert!(ok, "{out}");
    assert_eq!(state_json(&f2)["proposals"][0]["status"], "final");
    assert!(proj_dir(&f2)
        .join("proposals")
        .join(pid2)
        .join("implement.json")
        .exists());
    // 只有定稿提案可实施：reviewing 的提案 → 8030（同样跨轮确认）
    let f3 = fx();
    write_project(&f3, "r1", 3, None);
    let o = confirmed_opportunity(&f3, false);
    write_project(&f3, "r2", 3, None);
    run(
        &f3.ex,
        "evolution_opportunity",
        serde_json::json!({"id": o, "action": "confirm"}),
    );
    let (ok, out, _) = run(
        &f3.ex,
        "evolution_proposal",
        serde_json::json!({"title": "t", "status": "shaping", "opportunity_id": o, "body": body("a")}),
    );
    assert!(ok, "{out}");
    let (ok, _, code) = run(
        &f3.ex,
        "evolution_finish_implement",
        serde_json::json!({"proposal_id": "P-001", "outcome": "aborted", "summary": "x"}),
    );
    assert_eq!((ok, code), (false, Some(8030)), "非 final 提案不可实施");
}

// ── v3 常驻协调者（D57-v3 §3）：confirm 跨轮 / since_round 增量 / 巡检建议段 ──────────
//
// evolution_suggest 的写入与每轮上限在 evolution.rs 的 suggest_tests 里直测（注册/派发接线归主线，
// 执行器路径调不到）；这里经执行器验 context 的新增面。

#[test]
fn evolution_v3_confirm_rejected_in_origin_round() {
    let f = fx();
    write_project(&f, "r1", 3, None);
    // 线索形态：evidence 引用用户原话（user：<原话>）
    let (ok, out, _) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"title": "登录偶尔白屏", "evidence": ["user：登录后偶尔白屏，刷新一下就好"]}),
    );
    assert!(ok, "{out}");
    assert_eq!(state_json(&f)["opportunities"][0]["originRound"], "r1");
    // 创建轮不能确认 → 8030，不计数
    let (ok, out, code) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"id": "O-001", "action": "confirm"}),
    );
    assert_eq!((ok, code), (false, Some(8030)), "{out}");
    assert!(
        out.contains("机会须跨一轮复核") && out.contains("本轮创建的不能本轮确认"),
        "{out}"
    );
    let st = state_json(&f);
    assert_eq!(st["opportunities"][0]["confirmedRounds"], 0);
    assert!(st["opportunities"][0]["lastConfirmedRound"].is_null());
    // 空原话的 user: 形态不算证据
    let (ok, _, code) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"title": "x", "evidence": ["user："]}),
    );
    assert_eq!((ok, code), (false, Some(8002)));
    // origin_round 缺失（v2 前的旧数据）不拦
    let path = proj_dir(&f).join("state.json");
    let mut st: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    st["opportunities"][0]["originRound"] = serde_json::Value::Null;
    fs::write(&path, st.to_string()).unwrap();
    let (ok, out, _) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"id": "O-001", "action": "confirm"}),
    );
    assert!(ok && out.contains("confirmed_rounds=1"), "{out}");
    // 回到「创建于 r1」的事实，下一轮才确认
    st["opportunities"][0]["originRound"] = serde_json::json!("r1");
    st["opportunities"][0]["confirmedRounds"] = serde_json::json!(0);
    st["opportunities"][0]["lastConfirmedRound"] = serde_json::Value::Null;
    fs::write(&path, st.to_string()).unwrap();
    write_project(&f, "r2", 3, None);
    let (ok, out, _) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"id": "O-001", "action": "confirm"}),
    );
    assert!(ok && out.contains("confirmed_rounds=1"), "{out}");
    assert_eq!(
        state_json(&f)["opportunities"][0]["lastConfirmedRound"],
        "r2"
    );
}

#[test]
fn evolution_v3_context_since_round_lists_only_changes() {
    let f = fx();
    write_project(&f, "r-0", 3, None);
    run(
        &f.ex,
        "evolution_request_decision",
        serde_json::json!({"title": "d0", "why_user": "w", "options": [{"label": "a"}, {"label": "b"}]}),
    );
    let (ok, out, _) = run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"title": "登录偶尔白屏", "evidence": ["user：登录后偶尔白屏"]}),
    );
    assert!(ok, "{out}");
    // 参照点 = 后建的 O-001 的 updatedAt（D-001 / O-001 都不晚于它）
    let u1 = state_json(&f)["opportunities"][0]["updatedAt"]
        .as_i64()
        .unwrap();
    let dir = proj_dir(&f);
    fs::write(
        dir.join("rounds.jsonl"),
        format!(
            "{}\n{}\n",
            serde_json::json!({"id": "r-0", "startedAt": u1 - 1000, "trigger": "init", "outcome": "progressed", "summary": "s0"}),
            serde_json::json!({"id": "r-1", "startedAt": u1, "trigger": "scheduled", "outcome": "no_action", "summary": "s1"})
        ),
    )
    .unwrap();
    // since r-1：三段都无变化，但段首标增量、待复核提醒仍看全部
    let (_, out, _) = run(
        &f.ex,
        "evolution_context",
        serde_json::json!({"include": ["opportunities", "proposals", "decisions"], "since_round": "r-1"}),
    );
    assert!(
        out.contains("增量（自 r-1）；全量请不传 since_round"),
        "{out}"
    );
    assert!(
        !out.contains("- O-001 [") && !out.contains("- D-001 ["),
        "{out}"
    );
    assert!(
        out.contains("(none changed)") && out.contains("(no pending decisions changed)"),
        "{out}"
    );
    assert!(
        out.contains("待复核（confirmed=0，本轮先复核）: O-001"),
        "{out}"
    );
    assert!(!out.contains("not found"), "{out}");
    // 变化发生在 r-1 之后：确认旧机会 + 新建机会
    std::thread::sleep(std::time::Duration::from_millis(3));
    write_project(&f, "r-2", 3, None);
    run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"id": "O-001", "action": "confirm"}),
    );
    run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"title": "导出模板", "evidence": ["user：每天手动导出两次"]}),
    );
    let (_, out, _) = run(
        &f.ex,
        "evolution_context",
        serde_json::json!({"include": ["opportunities", "proposals", "decisions"], "since_round": "r-1"}),
    );
    assert!(
        out.contains("- O-001 [investigating]") && out.contains("confirmed: 1"),
        "{out}"
    );
    assert!(out.contains("- O-002 [investigating]"), "{out}");
    assert!(!out.contains("- D-001 ["), "r-1 之前建的决策不列: {out}");
    assert!(out.contains("(no pending decisions changed)"), "{out}");
    // include 照旧生效
    let (_, out, _) = run(
        &f.ex,
        "evolution_context",
        serde_json::json!({"include": ["opportunities"], "since_round": "r-1"}),
    );
    assert!(
        out.contains("## Opportunities")
            && !out.contains("## Decisions")
            && !out.contains("## Proposals"),
        "{out}"
    );
    // 查不到的轮 → 回落全量并标注
    let (_, out, _) = run(
        &f.ex,
        "evolution_context",
        serde_json::json!({"include": ["opportunities", "decisions"], "since_round": "r-404"}),
    );
    assert!(
        out.contains("since_round r-404 not found") && !out.contains("增量（自"),
        "{out}"
    );
    assert!(
        out.contains("- D-001 [pending]") && !out.contains("(none changed)"),
        "{out}"
    );
    // 轮 id 进 rounds 段（since_round 的候选来源）
    let (_, out, _) = run(
        &f.ex,
        "evolution_context",
        serde_json::json!({"include": ["rounds"]}),
    );
    assert!(
        out.contains("r-1 trigger=\"scheduled\"") && out.contains("r-0 trigger=\"init\""),
        "{out}"
    );
}

#[test]
fn evolution_v3_context_suggestions_section_lists_new_only() {
    let f = fx();
    let _ = run(
        &f.ex,
        "evolution_update_doc",
        serde_json::json!({"doc": "overview", "content": "# 项目"}),
    );
    let dir = proj_dir(&f);
    let items: Vec<_> = (1..=25)
        .map(|i| {
            serde_json::json!({
                "id": format!("S-{i:03}"), "title": format!("t{i}"), "why": format!("w{i}"),
                "ask": "", "at": i, "roundId": "r1",
                "status": if i == 25 { "dismissed" } else { "new" }
            })
        })
        .collect();
    fs::write(
        dir.join("suggestions.json"),
        serde_json::to_string(&items).unwrap(),
    )
    .unwrap();
    let (_, out, _) = run(
        &f.ex,
        "evolution_context",
        serde_json::json!({"include": ["suggestions"]}),
    );
    assert!(out.contains("## Suggestions"), "{out}");
    assert!(
        out.contains("- S-024 t24") && !out.contains("S-025"),
        "忽略掉的与最新在前: {out}"
    );
    assert_eq!(out.lines().filter(|l| l.starts_with("- S-")).count(), 20);
    assert!(!out.contains("## Opportunities"), "include 照旧: {out}");
    // 默认（不传 include）也带建议段；无文件时空态
    let (_, out, _) = run(&f.ex, "evolution_context", serde_json::json!({}));
    assert!(
        out.contains("## Suggestions") && out.contains("- S-024 t24"),
        "{out}"
    );
    fs::remove_file(dir.join("suggestions.json")).unwrap();
    let (_, out, _) = run(
        &f.ex,
        "evolution_context",
        serde_json::json!({"include": ["suggestions"]}),
    );
    assert!(
        out.contains("## Suggestions") && out.contains("(none)"),
        "{out}"
    );
}
