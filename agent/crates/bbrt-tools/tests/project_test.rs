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
    ];
    for name in names {
        let def = reg.get(name).unwrap_or_else(|| panic!("{name} 未注册"));
        // 只有快照是纯读（worker 子面 explorer 类收紧靠它）
        assert_eq!(def.read_only, name == "project_snapshot", "{name}");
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
