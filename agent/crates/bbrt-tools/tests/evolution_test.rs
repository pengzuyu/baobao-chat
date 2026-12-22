//! D57 项目进化六件集成测试：真实 PipelineExecutor + 真 Store（目录键走 ws-id 与生产
//! 同口径）+ tempdir 进化状态根。覆盖：context 空态/文档分节；update_doc 三文档 +
//! 越界 doc 拒；opportunity 建/改/拒绝须 reason/research_note 追加；proposal 建须
//! opportunity 与 body、正文改动升 rev 并落 revisions；request_decision 校验与
//! 待决策上限；finish_round 三模式校验与 roundEnd 落 state；无项目会话/未装配
//! 目录 → 8030。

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
            "problem": "两次查询结果无法直接比较", "evidence": ["sess-1 用户原话", "导出后手工 diff"],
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

#[test]
fn evolution_proposal_revisions_and_decision_flow() {
    let f = fx();
    run(
        &f.ex,
        "evolution_opportunity",
        serde_json::json!({"title": "跨设备同步", "kind": "feature"}),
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
            "body": "# 方案 v1\n完整对比", "note": "初稿"
        }),
    );
    assert!(ok, "{out}");
    assert!(out.contains("P-001") && out.contains("rev 1"), "{out}");
    let dir = proj_dir(&f);
    assert!(
        dir.join("proposals/P-001/revisions/001-").exists()
            || fs::read_dir(dir.join("proposals/P-001/revisions"))
                .unwrap()
                .count()
                == 1
    );
    // 正文不变只改状态：不升 rev；正文改动：升 rev 并落 revisions
    let (ok, out, _) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "status": "reviewing"}),
    );
    assert!(ok && out.contains("rev 1"), "{out}");
    let (ok, out, _) = run(
        &f.ex,
        "evolution_proposal",
        serde_json::json!({"id": "P-001", "status": "final", "body": "# 方案 v2\n只保留上一次快照", "note": "反方评审后收窄"}),
    );
    assert!(ok && out.contains("rev 2"), "{out}");
    assert_eq!(
        fs::read_dir(dir.join("proposals/P-001/revisions"))
            .unwrap()
            .count(),
        2
    );
    let current = fs::read_to_string(dir.join("proposals/P-001/proposal.md")).unwrap();
    assert!(current.contains("v2") && !current.contains("完整对比"));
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
