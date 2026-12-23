//! D57 v5 项目运行十件（project_*）集成测试：真实 PipelineExecutor + 真 Store（目录键走
//! ws-id 与生产同口径）+ tempdir 状态根。覆盖：事项编号递增；状态迁移被拒（非法 stage、
//! done 需 verified）；要求追加升版本并回受影响任务；建任务回写事项 links/runState；
//! worker 进展（claims.json 反查 runId，无领取记录 → 8030）；收尾写 results 并置
//! done/failed；合并/拆分；快照含事项与可领取任务。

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

/// 夹具：项目目录 + 用户数据根（evolution/ 在其下）+ 真 Store 登记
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
    reg.set("sess-lead", Some(real.clone()));
    // worker 会话：同一项目目录（壳建 worker 会话时会挂同一项目根）
    reg.set("sess-worker", Some(real.clone()));
    reg.set("sess-none", None);
    let mut cfg = ToolsConfig::new(real);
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

impl Fx {
    /// 项目助手会话（lead）调工具
    fn run(&self, name: &str, args: serde_json::Value) -> (bool, String, Option<u32>) {
        self.run_as("sess-lead", name, args)
    }

    /// 指定会话（worker 用）
    fn run_as(
        &self,
        session: &str,
        name: &str,
        args: serde_json::Value,
    ) -> (bool, String, Option<u32>) {
        match self
            .ex
            .execute(PermissionMode::AutoEdit, &call(name, args, session))
        {
            ToolOutcome::Ok { summary, .. } => (true, summary, None),
            ToolOutcome::Blocked { code, summary } => (false, summary, Some(code)),
            ToolOutcome::Rejected { code, summary } => (false, summary, Some(code)),
        }
    }
}

/// 状态目录 = evolution/projects/<ws-id>（夹具里只有一个项目，子目录唯一）
fn proj_dir(f: &Fx) -> std::path::PathBuf {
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

fn issues_json(f: &Fx) -> serde_json::Value {
    serde_json::from_str(&fs::read_to_string(proj_dir(f).join("issues.json")).unwrap()).unwrap()
}

fn jsonl(f: &Fx, name: &str) -> Vec<serde_json::Value> {
    fs::read_to_string(proj_dir(f).join(name))
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// 任务的当前行（tasks.jsonl 同日后者覆盖前者）
fn task_row(f: &Fx, id: &str) -> serde_json::Value {
    jsonl(f, "tasks.jsonl")
        .into_iter()
        .rev()
        .find(|t| t["id"] == id)
        .unwrap_or(serde_json::Value::Null)
}

/// 壳写的领取记录（RT 只读）：worker 的 runId 从这里反查
fn write_claim(f: &Fx, task: &str, run: &str, session: &str, state: &str) {
    let path = proj_dir(f).join("claims.json");
    let mut v: serde_json::Value = fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_else(|| serde_json::json!({ "version": 1, "claims": {} }));
    v["claims"][task] = serde_json::json!({
        "taskId": task, "runId": run, "sessionId": session, "worker": "w-1",
        "attempt": 1, "leasedAt": 1, "heartbeatAt": 1, "state": state, "error": ""
    });
    fs::write(path, v.to_string()).unwrap();
}

/// 建一个事项（返回编号）
fn make_issue(f: &Fx, title: &str) -> String {
    let (ok, out, _) = f.run(
        "project_issue_create",
        serde_json::json!({ "title": title, "kind": "defect", "priority": "high", "summary": "现状" }),
    );
    assert!(ok, "{out}");
    issues_json(f).as_array().unwrap().last().unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string()
}

// ── 注册面 ────────────────────────────────────────────────────────────────

#[test]
fn all_ten_project_tools_are_registered() {
    let reg = bbrt_tools::ToolRegistry::builtin();
    let names = [
        "project_snapshot",
        "project_issue_create",
        "project_issue_update",
        "project_issue_merge",
        "project_issue_split",
        "project_requirement_add",
        "project_task_create",
        "project_task_cancel",
        "project_worker_note",
        "project_task_finish",
        // v5 补丁（契约 §11/§14）：到点提醒与项目文档四件
        "project_followup_set",
        "project_doc_list",
        "project_doc_get",
        "project_doc_update",
    ];
    for name in names {
        let def = reg.get(name).unwrap_or_else(|| panic!("{name} 未注册"));
        // 只有纯读的三件是 read_only（worker 子面 explorer 类收紧靠它）
        let read_only = matches!(
            name,
            "project_snapshot" | "project_doc_list" | "project_doc_get"
        );
        assert_eq!(def.read_only, read_only, "{name}");
        assert!(!def.description.is_empty(), "{name}");
    }
}

// ── 事项 ────────────────────────────────────────────────────────────────────

#[test]
fn issue_ids_increment_and_requirements_are_kept() {
    let f = fx();
    let first = make_issue(&f, "历史会话过程记录缺失");
    let (ok, out, _) = f.run(
        "project_issue_create",
        serde_json::json!({
            "title": "会话列表不刷新", "kind": "defect",
            "requirements": ["只在重新打开时出现", "重启也偶发"]
        }),
    );
    assert!(ok, "{out}");
    assert_eq!(first, "I-001");
    let issues = issues_json(&f);
    let arr = issues.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[1]["id"], "I-002");
    // 要求逐条追加，来源标记 user
    assert_eq!(arr[1]["requirements"].as_array().unwrap().len(), 2);
    assert_eq!(arr[1]["requirements"][0]["source"], "user");
    // 新建即「已接收 · 待安排」，下一步由模型给
    assert_eq!(arr[1]["stage"], "received");
    assert_eq!(arr[1]["runState"], "idle");
    assert!(!arr[1]["nextStep"].as_str().unwrap().is_empty());
    // 非法 kind 被拒（8002）
    let (ok, out, code) = f.run(
        "project_issue_create",
        serde_json::json!({ "title": "x", "kind": "bug" }),
    );
    assert!(!ok && code == Some(8002), "{out}");
}

#[test]
fn issue_update_rejects_unknown_stage_with_8030() {
    let f = fx();
    let id = make_issue(&f, "某缺陷");
    let (ok, out, code) = f.run(
        "project_issue_update",
        serde_json::json!({ "id": id, "stage": "investigatingg" }),
    );
    assert!(!ok, "{out}");
    assert_eq!(code, Some(8030));
    assert!(out.contains("不在允许取值内"), "{out}");
    // 拒了就一个字都不该落盘
    assert_eq!(issues_json(&f)[0]["stage"], "received");
    // 合法迁移照常
    let (ok, out, _) = f.run(
        "project_issue_update",
        serde_json::json!({ "id": id, "stage": "investigating", "nextStep": "技术分析调查中" }),
    );
    assert!(ok, "{out}");
    assert_eq!(issues_json(&f)[0]["stage"], "investigating");
}

#[test]
fn done_needs_a_verified_outcome_but_partial_is_refused() {
    let f = fx();
    let id = make_issue(&f, "某缺陷");
    let (ok, out, code) = f.run(
        "project_issue_update",
        serde_json::json!({ "id": id, "stage": "done", "outcome": "partial" }),
    );
    assert!(!ok, "{out}");
    assert_eq!(code, Some(8030));
    assert!(out.contains("verified"), "{out}");
    let (ok, out, _) = f.run(
        "project_issue_update",
        serde_json::json!({ "id": id, "stage": "done", "outcome": "verified" }),
    );
    assert!(ok, "{out}");
    let issues = issues_json(&f);
    assert_eq!(issues[0]["stage"], "done");
    assert_eq!(issues[0]["outcome"], "verified");
    // 暂停必须有原因
    let id2 = make_issue(&f, "另一件事");
    let (ok, out, code) = f.run(
        "project_issue_update",
        serde_json::json!({ "id": id2, "runState": "paused" }),
    );
    assert!(!ok && code == Some(8030), "{out}");
    assert!(out.contains("pauseReason"), "{out}");
}

#[test]
fn merge_moves_requirements_and_cancels_the_source() {
    let f = fx();
    let a = make_issue(&f, "甲");
    let b = make_issue(&f, "乙");
    let (ok, out, _) = f.run(
        "project_requirement_add",
        serde_json::json!({ "id": b, "text": "乙的要求" }),
    );
    assert!(ok, "{out}");
    let (ok, out, _) = f.run(
        "project_issue_merge",
        serde_json::json!({ "source_ids": [b], "target_id": a }),
    );
    assert!(ok, "{out}");
    let issues = issues_json(&f);
    assert_eq!(issues[0]["id"], a);
    assert!(issues[0]["requirements"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["text"] == "乙的要求"));
    assert_eq!(issues[1]["id"], b);
    assert_eq!(issues[1]["stage"], "cancelled");
    assert!(issues[1]["nextStep"].as_str().unwrap().contains(&a));
}

#[test]
fn split_derives_a_new_issue_with_the_same_requirements() {
    let f = fx();
    let (ok, out, _) = f.run(
        "project_issue_create",
        serde_json::json!({ "title": "混在一起的两件事", "requirements": ["甲侧现象", "乙侧现象"] }),
    );
    assert!(ok, "{out}");
    let (ok, out, _) = f.run(
        "project_issue_split",
        serde_json::json!({ "id": "I-001", "title": "乙侧现象" }),
    );
    assert!(ok, "{out}");
    let issues = issues_json(&f);
    assert_eq!(issues[1]["id"], "I-002");
    assert_eq!(issues[1]["title"], "乙侧现象");
    assert_eq!(issues[1]["requirements"].as_array().unwrap().len(), 2);
    assert_eq!(issues[1]["stage"], "received");
    // 原事项不动
    assert_eq!(issues[0]["id"], "I-001");
}

#[test]
fn requirement_add_bumps_the_version_and_lists_queued_tasks() {
    let f = fx();
    let id = make_issue(&f, "某缺陷");
    let (ok, out, _) = f.run(
        "project_task_create",
        serde_json::json!({
            "issueId": id, "kind": "investigate", "goal": "确认是否存在",
            "scope": "readonly", "acceptance": "给出复现条件与原因"
        }),
    );
    assert!(ok, "{out}");
    let (ok, out, _) = f.run(
        "project_requirement_add",
        serde_json::json!({ "id": id, "text": "只在重新打开会话时出现" }),
    );
    assert!(ok, "{out}");
    assert!(out.contains("版本 2"), "{out}");
    assert!(out.contains("T-001-1"), "{out}");
    let issues = issues_json(&f);
    assert_eq!(issues[0]["requirementVersion"], 2);
    assert_eq!(
        issues[0]["requirements"][0]["text"],
        "只在重新打开会话时出现"
    );
    assert_eq!(issues[0]["requirements"][0]["consumed"], false);
}

// ── 任务 ────────────────────────────────────────────────────────────────────

#[test]
fn task_create_writes_back_links_and_run_state() {
    let f = fx();
    let id = make_issue(&f, "某缺陷");
    let (ok, out, _) = f.run(
        "project_task_create",
        serde_json::json!({
            "issueId": id, "kind": "investigate", "goal": "确认问题是否存在并定位发生环节",
            "scope": "readonly", "acceptance": "给出复现条件、原因与证据",
            "priority": "high", "maxMinutes": 20
        }),
    );
    assert!(ok, "{out}");
    assert!(out.contains("T-001-1"), "{out}");
    // 任务行：rev 取派发时的要求版本
    let t = task_row(&f, "T-001-1");
    assert_eq!(t["issueId"], "I-001");
    assert_eq!(t["status"], "queued");
    assert_eq!(t["kind"], "investigate");
    assert_eq!(t["scope"], "readonly");
    assert_eq!(t["rev"], 1);
    assert_eq!(t["maxMinutes"], 20);
    // 事项：任务号进 links、运行态排队中、下一步=任务目标
    let issues = issues_json(&f);
    assert_eq!(issues[0]["links"]["taskIds"][0], "T-001-1");
    assert_eq!(issues[0]["runState"], "queued");
    assert!(issues[0]["nextStep"].as_str().unwrap().contains("排队中"));
    // 序号递增
    let (ok, out, _) = f.run(
        "project_task_create",
        serde_json::json!({
            "issueId": id, "kind": "verify", "goal": "验证修复",
            "scope": "workspace", "acceptance": "测试通过", "dependsOn": ["T-001-1"]
        }),
    );
    assert!(ok, "{out}");
    assert!(out.contains("T-001-2"), "{out}");
    assert_eq!(task_row(&f, "T-001-2")["dependsOn"][0], "T-001-1");
}

#[test]
fn task_cancel_returns_the_issue_to_idle() {
    let f = fx();
    let id = make_issue(&f, "某缺陷");
    let (ok, out, _) = f.run(
        "project_task_create",
        serde_json::json!({
            "issueId": id, "kind": "investigate", "goal": "确认是否存在",
            "scope": "readonly", "acceptance": "结论"
        }),
    );
    assert!(ok, "{out}");
    let (ok, out, _) = f.run(
        "project_task_cancel",
        serde_json::json!({ "taskId": "T-001-1", "reason": "用户改主意" }),
    );
    assert!(ok, "{out}");
    assert_eq!(task_row(&f, "T-001-1")["status"], "cancelled");
    let issues = issues_json(&f);
    assert_eq!(issues[0]["runState"], "idle");
    assert!(issues[0]["nextStep"].as_str().unwrap().contains("待安排"));
    // 已结束的任务不能再取消
    let (ok, out, code) = f.run(
        "project_task_cancel",
        serde_json::json!({ "taskId": "T-001-1" }),
    );
    assert!(!ok && code == Some(8030), "{out}");
}

// ── worker ──────────────────────────────────────────────────────────────────

#[test]
fn worker_note_needs_a_claim_and_writes_progress() {
    let f = fx();
    let id = make_issue(&f, "某缺陷");
    let (ok, out, _) = f.run(
        "project_task_create",
        serde_json::json!({
            "issueId": id, "kind": "investigate", "goal": "确认是否存在",
            "scope": "readonly", "acceptance": "结论"
        }),
    );
    assert!(ok, "{out}");
    // 没有领取记录（壳还没派）→ 8030，工具只在 worker 会话有意义
    let (ok, out, code) = f.run_as(
        "sess-worker",
        "project_worker_note",
        serde_json::json!({ "text": "已确认历史数据中存在对应记录" }),
    );
    assert!(!ok && code == Some(8030), "{out}");
    assert!(out.contains("任务会话"), "{out}");
    // 壳写 claim 之后按会话反查 runId 落进展
    write_claim(&f, "T-001-1", "r-7f3a", "sess-worker", "running");
    let (ok, out, _) = f.run_as(
        "sess-worker",
        "project_worker_note",
        serde_json::json!({ "text": "已确认历史数据中存在对应记录" }),
    );
    assert!(ok, "{out}");
    assert!(out.contains("r-7f3a"), "{out}");
    let lines = jsonl(&f, "progress/r-7f3a.jsonl");
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["kind"], "note");
    assert_eq!(lines[0]["text"], "已确认历史数据中存在对应记录");
}

#[test]
fn task_finish_writes_result_and_marks_the_task() {
    let f = fx();
    let id = make_issue(&f, "某缺陷");
    let (ok, out, _) = f.run(
        "project_task_create",
        serde_json::json!({
            "issueId": id, "kind": "investigate", "goal": "确认是否存在",
            "scope": "readonly", "acceptance": "结论"
        }),
    );
    assert!(ok, "{out}");
    write_claim(&f, "T-001-1", "r-7f3a", "sess-worker", "running");
    let (ok, out, _) = f.run_as(
        "sess-worker",
        "project_task_finish",
        serde_json::json!({
            "taskId": "T-001-1", "outcome": "confirmed",
            "summary": "历史恢复阶段过滤掉了一类事件（src/history.rs:88）",
            "evidence": ["src/history.rs:88"], "testsPassed": 12
        }),
    );
    assert!(ok, "{out}");
    assert_eq!(task_row(&f, "T-001-1")["status"], "done");
    let result: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(proj_dir(&f).join("results/T-001-1.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(result["taskId"], "T-001-1");
    assert_eq!(result["runId"], "r-7f3a");
    assert_eq!(result["outcome"], "confirmed");
    assert_eq!(result["testsPassed"], 12);
    assert!(result["finishedAt"].as_i64().unwrap() > 0);
    // 收尾同时落一条 phase 进展
    let lines = jsonl(&f, "progress/r-7f3a.jsonl");
    assert!(lines.iter().any(|l| l["kind"] == "phase"), "{lines:?}");
    // 事项状态不由 worker 改（那是助手的事）
    assert_eq!(issues_json(&f)[0]["stage"], "received");
}

/// v5 M4：实施类任务收口后自动派生一条独立验证任务——「代码写完了」不等于「问题解决了」；
/// 验证任务依赖实施任务、只读、并把事项推进到 verifying
#[test]
fn implement_finish_derives_a_verify_task() {
    let f = fx();
    let id = make_issue(&f, "历史会话记录缺失");
    let (ok, out, _) = f.run(
        "project_task_create",
        serde_json::json!({
            "issueId": id, "kind": "implement", "goal": "补齐历史事件回放",
            "scope": "workspace", "acceptance": "回放不再丢记录"
        }),
    );
    assert!(ok, "{out}");
    // 助手把事项推进到实施中（真实流程里由 lead 更新）
    let (ok, out, _) = f.run(
        "project_issue_update",
        serde_json::json!({ "id": id, "stage": "implementing", "runState": "running", "nextStep": "实施中" }),
    );
    assert!(ok, "{out}");
    write_claim(&f, "T-001-1", "r-impl", "sess-worker", "running");
    let (ok, out, _) = f.run_as(
        "sess-worker",
        "project_task_finish",
        serde_json::json!({
            "taskId": "T-001-1", "outcome": "verified",
            "summary": "已补齐回放并跑通测试"
        }),
    );
    assert!(ok, "{out}");
    assert!(out.contains("独立验证任务 T-001-2"), "{out}");
    let v = task_row(&f, "T-001-2");
    assert_eq!(v["kind"], "verify");
    assert_eq!(v["scope"], "readonly");
    assert_eq!(v["status"], "queued");
    assert_eq!(v["dependsOn"][0], "T-001-1");
    // 事项推进到验证中，下一步指向验证任务
    let issue = &issues_json(&f)[0];
    assert_eq!(issue["stage"], "verifying");
    assert_eq!(issue["runState"], "queued");
    assert!(issue["nextStep"].as_str().unwrap().contains("T-001-2"));
    assert!(issue["links"]["taskIds"]
        .as_array()
        .unwrap()
        .iter()
        .any(|x| x == "T-001-2"));

    // 只读调查类任务收口不派生验证（避免无意义的验证链）
    let (ok, out, _) = f.run(
        "project_task_create",
        serde_json::json!({
            "issueId": id, "kind": "investigate", "goal": "再查一遍",
            "scope": "readonly", "acceptance": "结论"
        }),
    );
    assert!(ok, "{out}");
    write_claim(&f, "T-001-3", "r-q", "sess-worker", "running");
    let (ok, out, _) = f.run_as(
        "sess-worker",
        "project_task_finish",
        serde_json::json!({ "taskId": "T-001-3", "outcome": "confirmed", "summary": "确认存在" }),
    );
    assert!(ok, "{out}");
    assert!(!out.contains("独立验证任务"), "{out}");
}

#[test]
fn task_finish_with_failure_marks_the_task_failed() {
    let f = fx();
    let id = make_issue(&f, "某缺陷");
    let (ok, out, _) = f.run(
        "project_task_create",
        serde_json::json!({
            "issueId": id, "kind": "implement", "goal": "修好它",
            "scope": "workspace", "acceptance": "测试通过"
        }),
    );
    assert!(ok, "{out}");
    write_claim(&f, "T-001-1", "r-1", "sess-worker", "running");
    let (ok, out, _) = f.run_as(
        "sess-worker",
        "project_task_finish",
        serde_json::json!({
            "taskId": "T-001-1", "outcome": "needs_human",
            "summary": "两种修法都改语义，要人定方向"
        }),
    );
    assert!(ok, "{out}");
    assert_eq!(task_row(&f, "T-001-1")["status"], "failed");
    let result: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(proj_dir(&f).join("results/T-001-1.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(result["outcome"], "needs_human");
    assert!(result["summary"].as_str().unwrap().contains("要人定方向"));
    // 非法 outcome 被拒
    let (ok, out, code) = f.run_as(
        "sess-worker",
        "project_task_finish",
        serde_json::json!({ "taskId": "T-001-1", "outcome": "done", "summary": "x" }),
    );
    assert!(!ok && code == Some(8002), "{out}");
}

// ── 快照 ────────────────────────────────────────────────────────────────────

#[test]
fn snapshot_lists_issues_and_claimable_tasks() {
    let f = fx();
    let id = make_issue(&f, "历史会话过程记录缺失");
    let (ok, out, _) = f.run(
        "project_task_create",
        serde_json::json!({
            "issueId": id, "kind": "investigate", "goal": "确认问题是否存在并定位发生环节",
            "scope": "readonly", "acceptance": "结论"
        }),
    );
    assert!(ok, "{out}");
    let (ok, out, _) = f.run("project_snapshot", serde_json::json!({}));
    assert!(ok, "{out}");
    assert!(out.contains("## 事项") && out.contains("## 任务"), "{out}");
    assert!(
        out.contains("I-001") && out.contains("历史会话过程记录缺失"),
        "{out}"
    );
    assert!(out.contains("T-001-1") && out.contains("可领取"), "{out}");
    assert!(out.contains("## 最近事件"), "{out}");
    // 无项目目录的会话 → 8030（快照也不越界）
    let (ok, out, code) = f.run_as("sess-none", "project_snapshot", serde_json::json!({}));
    assert!(!ok && code == Some(8030), "{out}");
}

// ── 跟进提醒（契约 §11）────────────────────────────────────────────────────

fn followups(f: &Fx) -> Vec<serde_json::Value> {
    serde_json::from_str(&fs::read_to_string(proj_dir(f).join("followups.json")).unwrap()).unwrap()
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

#[test]
fn followup_set_writes_file_and_increments_id() {
    let f = fx();
    let before = now_ms();
    let (ok, out, _) = f.run(
        "project_followup_set",
        serde_json::json!({ "inMinutes": 30, "text": "汇总今天三个协议事项的进展" }),
    );
    assert!(ok, "{out}");
    assert!(out.contains("F-001") && out.contains("30 分钟"), "{out}");
    let rows = followups(&f);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["id"], "F-001");
    assert_eq!(rows[0]["text"], "汇总今天三个协议事项的进展");
    assert_eq!(rows[0]["createdBy"], "agent");
    let at = rows[0]["at"].as_i64().unwrap();
    assert!(
        at >= before + 30 * 60_000 && at < before + 31 * 60_000,
        "at={at} 应为 30 分钟后"
    );
    // 第二条递增编号，不覆盖第一条
    let (ok, out, _) = f.run(
        "project_followup_set",
        serde_json::json!({ "inMinutes": 24 * 60, "text": "明天的进度" }),
    );
    assert!(ok, "{out}");
    assert!(out.contains("F-002") && out.contains("1 天"), "{out}");
    let rows = followups(&f);
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[1]["id"], "F-002");
}

#[test]
fn followup_set_rejects_bad_time_arguments() {
    let f = fx();
    // 先排一条合法的（后续看坏参数是否真的没落盘）
    let (ok, out, _) = f.run(
        "project_followup_set",
        serde_json::json!({ "inMinutes": 10, "text": "合法的那一条" }),
    );
    assert!(ok, "{out}");
    // 同时给 inMinutes 与 at
    let (ok, out, code) = f.run(
        "project_followup_set",
        serde_json::json!({ "inMinutes": 10, "at": 1_800_000_000_000i64, "text": "x" }),
    );
    assert!(!ok && code == Some(8002), "{out}");
    assert!(out.contains("二选一"), "{out}");
    // 两个都不给
    let (ok, out, code) = f.run(
        "project_followup_set",
        serde_json::json!({ "text": "汇总进展" }),
    );
    assert!(!ok && code == Some(8002), "{out}");
    // 超过 7 天 / 0 分钟
    for bad in [0, 10081] {
        let (ok, out, code) = f.run(
            "project_followup_set",
            serde_json::json!({ "inMinutes": bad, "text": "x" }),
        );
        assert!(!ok && code == Some(8002), "{bad}: {out}");
    }
    // at 已过去
    let (ok, out, code) = f.run(
        "project_followup_set",
        serde_json::json!({ "at": 1_000, "text": "x" }),
    );
    assert!(!ok && code == Some(8002), "{out}");
    // 坏参数一次都没落盘（只有开头那一条）
    let rows = followups(&f);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["text"], "合法的那一条");
}

// ── 项目文档（契约 §14）────────────────────────────────────────────────────

#[test]
fn doc_update_and_get_share_the_evolution_doc_file() {
    let f = fx();
    // 1) evolution_update_doc 写的 OVERVIEW.md，project_doc_get 读回一致（同一份文件）
    let (ok, out, _) = f.run(
        "evolution_update_doc",
        serde_json::json!({ "doc": "overview", "content": "# 概览\n协议编辑器，单仓。" }),
    );
    assert!(ok, "{out}");
    let (ok, out, _) = f.run("project_doc_get", serde_json::json!({ "doc": "overview" }));
    assert!(ok, "{out}");
    assert!(out.contains("协议编辑器，单仓。"), "{out}");
    // 2) project_doc_update 写的也是同一个文件（不另建副本）
    let (ok, out, _) = f.run(
        "project_doc_update",
        serde_json::json!({ "doc": "overview", "text": "# 概览\n协议编辑器，多仓。" }),
    );
    assert!(ok, "{out}");
    let disk = fs::read_to_string(proj_dir(&f).join("OVERVIEW.md")).unwrap();
    assert!(disk.contains("多仓") && !disk.contains("单仓"), "{disk}");
    let (_, out, _) = f.run("project_doc_get", serde_json::json!({ "doc": "overview" }));
    assert!(out.contains("多仓"), "{out}");
    // 3) goals/principles/knowledge 落在同一目录下的既有/新增文档
    for (doc, file) in [
        ("goals", "GOALS.md"),
        ("principles", "PRINCIPLES.md"),
        ("knowledge", "KNOWLEDGE.md"),
    ] {
        let (ok, out, _) = f.run(
            "project_doc_update",
            serde_json::json!({ "doc": doc, "text": format!("# {doc}") }),
        );
        assert!(ok, "{doc}: {out}");
        assert_eq!(
            fs::read_to_string(proj_dir(&f).join(file)).unwrap().trim(),
            format!("# {doc}")
        );
    }
    // 没被写的文档不动
    assert!(fs::read_to_string(proj_dir(&f).join("OVERVIEW.md"))
        .unwrap()
        .contains("多仓"));
}

#[test]
fn doc_tools_reject_unknown_doc_and_empty_text() {
    let f = fx();
    // 先写一份合法的，后续看坏参数是否把它改坏
    let (ok, out, _) = f.run(
        "project_doc_update",
        serde_json::json!({ "doc": "goals", "text": "# 目标\n最轻量的协议编辑器" }),
    );
    assert!(ok, "{out}");
    for tool in ["project_doc_get", "project_doc_update"] {
        // 不在契约取值内（capabilities/roadmap 属 evolution 面）
        let (ok, out, code) = f.run(tool, serde_json::json!({ "doc": "roadmap", "text": "x" }));
        assert!(!ok && code == Some(8002), "{tool}: {out}");
        assert!(out.contains("goals"), "{tool} 应列出允许取值：{out}");
        // 缺 doc
        let (ok, out, code) = f.run(tool, serde_json::json!({ "text": "x" }));
        assert!(!ok && code == Some(8002), "{tool}: {out}");
    }
    // 空正文被拒
    let (ok, out, code) = f.run(
        "project_doc_update",
        serde_json::json!({ "doc": "goals", "text": "   " }),
    );
    assert!(!ok && code == Some(8002), "{out}");
    // 文件没被坏参数改坏
    let disk = fs::read_to_string(proj_dir(&f).join("GOALS.md")).unwrap();
    assert!(disk.contains("最轻量的协议编辑器"), "{disk}");
}

#[test]
fn doc_list_reports_each_project_doc() {
    let f = fx();
    let (ok, out, _) = f.run("project_doc_list", serde_json::json!({}));
    assert!(ok, "{out}");
    for doc in ["goals", "principles", "knowledge", "overview"] {
        assert!(out.contains(doc), "{out}");
        // 一份都没写时全标「（空）」
        assert!(out.contains("（空）"), "{out}");
    }
    let (ok, out, _) = f.run(
        "project_doc_update",
        serde_json::json!({ "doc": "goals", "text": "# 目标\n最轻量的协议编辑器" }),
    );
    assert!(ok, "{out}");
    let (_, out, _) = f.run("project_doc_list", serde_json::json!({}));
    assert!(out.contains("GOALS.md") && out.contains("字符"), "{out}");
    assert!(!out.contains("- goals（GOALS.md）：（空）"), "{out}");
}

/// 助手场景段（v5 补丁三条分支）：巡检 / 定时汇报 / 文档直改
#[test]
fn lead_note_carries_patrol_followup_and_docs() {
    let note = bbrt_project::scenario::lead_note();
    assert!(note.starts_with("\n\n[Scene: Project Lead]"), "{note}");
    assert!(note.contains("【巡检】"), "{note}");
    assert!(note.contains("source=patrol"), "{note}");
    assert!(note.contains("【定时汇报】") && note.contains("project_followup_set"));
    assert!(note.contains("project_doc_update") && note.contains("explicitly asks"));
    assert!(note.contains("≤400 characters"), "{note}");
}
