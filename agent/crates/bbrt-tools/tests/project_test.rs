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
    reg.set("sess-w", Some(real.clone()));
    reg.set("sess-w2", Some(real.clone()));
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
        // v5.1 负责人指挥四件：停止/补充写 directives、看进展/读成果纯读
        "project_task_stop",
        "project_task_adjust",
        "project_worker_recent",
        "project_task_result",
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
            "project_snapshot"
                | "project_doc_list"
                | "project_doc_get"
                | "project_worker_recent"
                | "project_task_result"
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
fn task_create_refuses_when_issue_has_session() {
    // 2026-12-28（一事项一通道）：事项已有事项会话（sessions.json 有 sessionId）→ 不再派 worker 任务
    let f = fx();
    let id = make_issue(&f, "某缺陷");
    fs::write(
        proj_dir(&f).join("sessions.json"),
        serde_json::json!([{ "issueId": id, "sessionId": "sess-issue-1" }]).to_string(),
    )
    .unwrap();
    let (ok, out, code) = f.run(
        "project_task_create",
        serde_json::json!({ "issueId": id, "kind": "investigate", "goal": "确认问题", "scope": "readonly" }),
    );
    assert!(!ok, "{out}");
    assert_eq!(code, Some(8030), "{out}");
    assert!(out.contains("已有事项会话"), "{out}");
    // 空 sessionId（登记了但尚未建起来）不拦
    fs::write(
        proj_dir(&f).join("sessions.json"),
        serde_json::json!([{ "issueId": id, "sessionId": "" }]).to_string(),
    )
    .unwrap();
    let (ok, out, _) = f.run(
        "project_task_create",
        serde_json::json!({ "issueId": id, "kind": "investigate", "goal": "确认问题", "scope": "readonly" }),
    );
    assert!(ok, "{out}");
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

/// v5.1：实施任务收口**不再**自动派生验证任务——相信模型的完成判断；助手要验证自己建
#[test]
fn implement_finish_does_not_derive_a_verify_task() {
    let f = fx();
    let id = make_issue(&f, "历史会话记录缺失");
    let (ok, out, _) = f.run(
        "project_task_create",
        serde_json::json!({
            "issueId": id, "kind": "implement", "goal": "补齐历史事件回放",
            "scope": "workspace"
        }),
    );
    assert!(ok, "{out}");
    let (ok, out, _) = f.run(
        "project_issue_update",
        serde_json::json!({ "id": id, "stage": "implementing", "runState": "running", "nextStep": "实施中" }),
    );
    assert!(ok, "{out}");
    write_claim(&f, "T-001-1", "r-impl", "sess-worker", "running");
    // outcome=completed：worker 自己判断干完了就是完成，不要求先过一道验证
    let (ok, out, _) = f.run_as(
        "sess-worker",
        "project_task_finish",
        serde_json::json!({
            "taskId": "T-001-1", "outcome": "completed",
            "summary": "已补齐回放并跑通测试"
        }),
    );
    assert!(ok, "{out}");
    assert!(out.contains("已完成"), "{out}");
    assert!(!out.contains("验证任务"), "v5.1 不再自动派验证：{out}");
    let t = task_row(&f, "T-001-1");
    assert_eq!(t["status"], "done");
    assert!(
        !fs::read_to_string(proj_dir(&f).join("tasks.jsonl")).unwrap().contains("T-001-2"),
        "不该派生出验证任务"
    );
    // 事项阶段不被改写（lead 自己决定下一步）
    assert_eq!(issues_json(&f)[0]["stage"], "implementing");

    // 事项直接推到 done：completed 放行（以前要 verified）
    let (ok, out, _) = f.run(
        "project_issue_update",
        serde_json::json!({ "id": id, "stage": "done", "outcome": "completed" }),
    );
    assert!(ok, "{out}");
    assert_eq!(issues_json(&f)[0]["stage"], "done");
}

/// v5.1 负责人指挥工具：stop/adjust 写 directives.jsonl（壳消费），recent 读进展，result 读完整成果
#[test]
fn lead_control_tools_write_directives_and_read_results() {
    let f = fx();
    let id = make_issue(&f, "某缺陷");
    let (ok, out, _) = f.run(
        "project_task_create",
        serde_json::json!({ "issueId": id, "kind": "investigate", "goal": "查", "scope": "readonly" }),
    );
    assert!(ok, "{out}");
    // 还没被领走 → stop / adjust / recent 都拒
    for tool in ["project_task_stop", "project_task_adjust", "project_worker_recent"] {
        let args = serde_json::json!({ "taskId": "T-001-1", "text": "x" });
        let (ok, out, code) = f.run(tool, args);
        assert!(!ok && code == Some(8030), "{tool}: {out}");
    }
    let (ok, _, code) = f.run("project_task_result", serde_json::json!({ "taskId": "T-001-1" }));
    assert!(!ok && code == Some(8030));
    write_claim(&f, "T-001-1", "r-run", "sess-w", "running");
    let (ok, out, _) = f.run_as("sess-w", "project_worker_note", serde_json::json!({ "text": "已排除存储层" }));
    assert!(ok, "{out}");
    let (ok, out, _) = f.run_as(
        "sess-w",
        "project_task_finish",
        serde_json::json!({ "taskId": "T-001-1", "outcome": "confirmed", "summary": "根因是恢复阶段过滤", "evidence": ["src/a.rs:12"] }),
    );
    assert!(ok, "{out}");
    // recent：能读到 worker 记的进展
    let (ok, out, _) = f.run("project_worker_recent", serde_json::json!({ "taskId": "T-001-1" }));
    assert!(ok, "{out}");
    assert!(out.contains("已排除存储层"), "{out}");
    // result：完整结论与证据
    let (ok, out, _) = f.run("project_task_result", serde_json::json!({ "taskId": "T-001-1" }));
    assert!(ok, "{out}");
    assert!(out.contains("恢复阶段过滤") && out.contains("src/a.rs:12"), "{out}");
    // 消费后（.consumed）仍能读
    fs::rename(
        proj_dir(&f).join("results").join("T-001-1.json"),
        proj_dir(&f).join("results").join("T-001-1.json.consumed"),
    )
    .unwrap();
    let (ok, out, _) = f.run("project_task_result", serde_json::json!({ "taskId": "T-001-1" }));
    assert!(ok && out.contains("恢复阶段过滤"), "{out}");
    // stop：任务已 done → 拒（只有运行中能停）。壳 tick 消费结果后会把 claim 置 done，这里模拟那一步
    write_claim(&f, "T-001-1", "r-run", "sess-w", "done");
    let (ok, _, code) = f.run("project_task_stop", serde_json::json!({ "taskId": "T-001-1" }));
    assert!(!ok && code == Some(8030));
    // adjust：已结束 → 仍写指令（壳落 inbox，下次安排带上）
    let (ok, out, _) = f.run("project_task_adjust", serde_json::json!({ "taskId": "T-001-1", "text": "只看重新打开后" }));
    assert!(ok, "{out}");
    let d = fs::read_to_string(proj_dir(&f).join("directives.jsonl")).unwrap();
    assert!(d.contains("\"kind\":\"adjust\"") && d.contains("只看重新打开后"), "{d}");
    // 再建一条任务、领走、运行中 → stop 写指令
    let (ok, out, _) = f.run(
        "project_task_create",
        serde_json::json!({ "issueId": id, "kind": "design", "goal": "方案", "scope": "readonly" }),
    );
    assert!(ok, "{out}");
    write_claim(&f, "T-001-2", "r-run2", "sess-w2", "running");
    let (ok, out, _) = f.run("project_task_stop", serde_json::json!({ "taskId": "T-001-2", "reason": "方向不对" }));
    assert!(ok, "{out}");
    assert!(out.contains("已请求停止"), "{out}");
    let d = fs::read_to_string(proj_dir(&f).join("directives.jsonl")).unwrap();
    assert!(d.contains("\"kind\":\"stop\"") && d.contains("T-001-2") && d.contains("方向不对"), "{d}");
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


/// v5.1：隔离工作树里的 worker——cwd 是 worktree（不是登记项目），project_* 要顺着 .git 文件
/// 指回主仓库解析到原项目的状态目录，任务/成果才落得回去（以前落 fallback 键、找不到任务）
#[test]
fn worktree_session_resolves_to_the_main_project_state_dir() {
    let f = fx();
    let id = make_issue(&f, "某缺陷");
    let (ok, out, _) = f.run(
        "project_task_create",
        serde_json::json!({ "issueId": id, "kind": "implement", "goal": "改", "scope": "isolated-worktree" }),
    );
    assert!(ok, "{out}");
    // 主仓建一个 worktree（与壳 create_worktree 同形：<root>/<taskId>-<ts>）
    let main = f.proj.path();
    let run = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(main)
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    run(&["init", "-q"]);
    run(&["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "--allow-empty", "-m", "init"]);
    let wt_root = f.evo.path().join("worktrees");
    std::fs::create_dir_all(&wt_root).unwrap();
    let wt = wt_root.join("T-001-1-1700");
    run(&["worktree", "add", "-q", wt.to_str().unwrap(), "-b", "evo/T-001-1-1700", "HEAD"]);
    assert!(wt.join(".git").is_file(), "worktree 的 .git 应是文件");
    // worker 会话挂在 worktree 路径上
    let real_wt = fs::canonicalize(&wt).unwrap();
    let reg = f.ex.session_workspaces_for_test().expect("装配了 session_workspaces");
    reg.set("sess-wt", Some(real_wt.clone()));
    // 从 worktree 会话调 project_snapshot：应能看到主项目的事项（同一个状态目录）
    let (ok, out, _) = f.run_as("sess-wt", "project_snapshot", serde_json::json!({}));
    assert!(ok, "{out}");
    assert!(out.contains(id.as_str()), "worktree 会话要看到原项目的状态目录：{out}");
    write_claim(&f, "T-001-1", "r-impl", "sess-wt", "running");
    let (ok, out, _) = f.run_as(
        "sess-wt",
        "project_task_finish",
        serde_json::json!({ "taskId": "T-001-1", "outcome": "completed", "summary": "改完了" }),
    );
    assert!(ok, "worktree 里收尾要能找到任务：{out}");
    assert!(proj_dir(&f).join("results").join("T-001-1.json").exists(), "结果落回原项目");
}

/// D57 v7 §问人（2026-12-24）：project_decision_request —— 决策卡落盘
/// （decisions/D-001.json）+ 事项置 runState=waiting_decision + nextStep 指卡 +
/// 编号递增；终态事项拒建；待决策达项目上限拒建（severity=high 可破）
#[test]
fn decision_request_writes_card_and_marks_issue_waiting() {
    let f = fx();
    let id = make_issue(&f, "渠道身份能不能用数据源");
    let (ok, out, _) = f.run(
        "project_decision_request",
        serde_json::json!({
            "issueId": id,
            "title": "渠道数据主体三档选哪个",
            "whyUser": "决定谁能看到数据，得你拍板",
            "options": [
                { "label": "不开启", "description": "默认不给数据面" },
                { "label": "指定本地用户", "tradeoff": "要配一个服务账号" }
            ],
            "recommendation": 0
        }),
    );
    assert!(ok, "{out}");
    let card: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(proj_dir(&f).join("decisions/D-001.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(card["status"], "pending");
    assert_eq!(card["issueId"], id.as_str());
    assert_eq!(card["options"].as_array().unwrap().len(), 2);
    assert_eq!(card["recommendation"], 0);
    let json = issues_json(&f);
    let it = json.as_array().unwrap().iter().find(|x| x["id"] == id.as_str()).unwrap();
    assert_eq!(it["runState"], "waiting_decision");
    assert!(
        it["nextStep"].as_str().unwrap().contains("D-001"),
        "nextStep 应指向决策卡：{}",
        it["nextStep"]
    );

    // 编号递增
    let (ok, out, _) = f.run(
        "project_decision_request",
        serde_json::json!({
            "issueId": id, "title": "第二个问题", "whyUser": "也得你定",
            "options": [{ "label": "A" }, { "label": "B" }]
        }),
    );
    assert!(ok, "{out}");
    assert!(proj_dir(&f).join("decisions/D-002.json").exists());

    // 参数校验：options 少于 2 项被拒
    let (ok, out, code) = f.run(
        "project_decision_request",
        serde_json::json!({
            "issueId": id, "title": "坏卡", "whyUser": "x",
            "options": [{ "label": "只有一项" }]
        }),
    );
    assert!(!ok && code == Some(8002), "{out}");

    // 终态事项拒建
    let (ok, out, _) = f.run(
        "project_issue_update",
        serde_json::json!({ "id": id, "stage": "done", "outcome": "completed", "nextStep": "完" }),
    );
    assert!(ok, "{out}");
    let (ok, out, code) = f.run(
        "project_decision_request",
        serde_json::json!({
            "issueId": id, "title": "已完事项还想问", "whyUser": "x",
            "options": [{ "label": "A" }, { "label": "B" }]
        }),
    );
    assert!(!ok && code == Some(8030), "{out}");
}

/// 待决策达项目上限（project.json 的 budget.maxPendingDecisions）拒建；
/// severity=high 不受限
#[test]
fn decision_request_caps_pending_but_high_bypasses() {
    let f = fx();
    let id = make_issue(&f, "待决策配额");
    // 先把项目预算的上限设成 1（project.json 由壳写）
    fs::write(
        proj_dir(&f).join("project.json"),
        serde_json::json!({ "budget": { "maxPendingDecisions": 1 } }).to_string(),
    )
    .unwrap();
    let args = |title: &str| {
        serde_json::json!({
            "issueId": id, "title": title, "whyUser": "得你定",
            "options": [{ "label": "A" }, { "label": "B" }]
        })
    };
    let (ok, out, _) = f.run("project_decision_request", args("第一张"));
    assert!(ok, "{out}");
    let (ok, out, code) = f.run("project_decision_request", args("第二张"));
    assert!(!ok && code == Some(8030), "超过上限应被拒：{out}");
    assert!(out.contains("上限"), "{out}");
    let mut high = args("紧急问题");
    high["severity"] = serde_json::json!("high");
    let (ok, out, _) = f.run("project_decision_request", high);
    assert!(ok, "severity=high 不受上限约束：{out}");
}

/// 2026-12-29 授权门：决策卡可带 grants（用户点选后放行改代码/推送/对外）——落盘在卡上，
/// 取值外的拒建；快照里能看到待决卡
#[test]
fn decision_request_stores_grants_and_rejects_unknown() {
    let f = fx();
    let id = make_issue(&f, "六点意见");
    let mut args = serde_json::json!({
        "issueId": id, "title": "六点意见怎么处理", "whyUser": "改已提交的 PR 并对外回复",
        "options": [{"label": "全部采纳并改代码"}, {"label": "先回复，代码后改"}],
        "grants": ["implement"]
    });
    let (ok, out, _) = f.run("project_decision_request", args.clone());
    assert!(ok, "{out}");
    assert!(out.contains("点选后放行：改代码"), "{out}");
    let card: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(proj_dir(&f).join("decisions/D-001.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(card["grants"], serde_json::json!(["implement"]));
    args["grants"] = serde_json::json!(["everything"]);
    let (ok, out, code) = f.run("project_decision_request", args);
    assert!(!ok && code == Some(8002), "{out}");
    let (ok, out, _) = f.run("project_snapshot", serde_json::json!({}));
    assert!(ok && out.contains("待决：D-001 六点意见怎么处理"), "{out}");
}

/// 2026-12-29：助手的补充说明除了落盘，还写一条指令让壳即时送进事项会话
#[test]
fn requirement_add_queues_an_issue_supplement_directive() {
    let f = fx();
    let id = make_issue(&f, "登录超时");
    let (ok, out, _) = f.run(
        "project_requirement_add",
        serde_json::json!({ "id": id, "text": "先别推，只改代码" }),
    );
    assert!(ok, "{out}");
    assert!(out.contains("即时送进"), "{out}");
    let raw = fs::read_to_string(proj_dir(&f).join("directives.jsonl")).unwrap();
    let v: serde_json::Value = serde_json::from_str(raw.trim()).unwrap();
    assert_eq!(v["kind"], "issue.supplement");
    assert_eq!(v["issueId"], id.as_str());
    assert_eq!(v["text"], "先别推，只改代码");
}

/// 事项时间线（timeline.jsonl）：建事项 / 状态流转 / 补充要求 / 建取消任务 / 决策卡
/// 各落一条可读记录，按事项号归属（前端抽屉「事件流转」的数据源）
#[test]
fn timeline_records_key_issue_transitions() {
    let f = fx();
    let id = make_issue(&f, "登录超时");
    // 状态流转：阶段 + 优先级 + 下一步一起改 → 一条合并记录
    let (ok, out, _) = f.run(
        "project_issue_update",
        serde_json::json!({
            "id": id, "stage": "investigating", "runState": "running",
            "priority": "low", "nextStep": "查超时配置在哪"
        }),
    );
    assert!(ok, "{out}");
    let (ok, out, _) = f.run(
        "project_requirement_add",
        serde_json::json!({ "id": id, "text": "改成可配置" }),
    );
    assert!(ok, "{out}");
    let (ok, out, _) = f.run(
        "project_task_create",
        serde_json::json!({
            "issueId": id, "kind": "investigate", "goal": "定位超时来源", "scope": "readonly"
        }),
    );
    assert!(ok, "{out}");
    let task_id = task_row(&f, "T-001-1")["id"].as_str().unwrap().to_string();
    let (ok, out, _) = f.run(
        "project_task_cancel",
        serde_json::json!({ "taskId": task_id, "reason": "换个思路" }),
    );
    assert!(ok, "{out}");
    let (ok, out, _) = f.run(
        "project_decision_request",
        serde_json::json!({
            "issueId": id, "title": "用哪种缓存", "whyUser": "取舍得你定",
            "options": [{ "label": "A" }, { "label": "B" }]
        }),
    );
    assert!(ok, "{out}");

    let tl = jsonl(&f, "timeline.jsonl");
    let for_issue: Vec<&serde_json::Value> = tl.iter().filter(|e| e["issueId"] == id).collect();
    let kinds: Vec<&str> = for_issue
        .iter()
        .filter_map(|e| e["kind"].as_str())
        .collect();
    assert_eq!(
        kinds,
        vec![
            "issue.created",
            "issue.updated",
            "requirement.added",
            "task.created",
            "task.cancelled",
            "decision.requested"
        ],
        "{tl:?}"
    );
    // 状态流转那条把三维变化写成人话
    let upd = for_issue[1]["text"].as_str().unwrap();
    assert!(upd.contains("阶段：已接收 → 调查中"), "{upd}");
    assert!(upd.contains("运行状态：待安排 → 运行中"), "{upd}");
    assert!(upd.contains("优先级：高 → 低"), "{upd}");
    assert!(upd.contains("下一步：查超时配置在哪"), "{upd}");
    assert!(for_issue[2]["text"].as_str().unwrap().contains("改成可配置"));
    assert!(for_issue[3]["text"].as_str().unwrap().contains("定位超时来源"));
    assert!(for_issue[4]["text"].as_str().unwrap().contains("换个思路"));
    assert!(for_issue[5]["text"].as_str().unwrap().contains("用哪种缓存"));
    // 无变化的一次更新不刷时间线
    let before = jsonl(&f, "timeline.jsonl").len();
    let (ok, out, _) = f.run(
        "project_issue_update",
        serde_json::json!({ "id": id, "summary": "只是改了现状描述" }),
    );
    assert!(ok, "{out}");
    assert_eq!(jsonl(&f, "timeline.jsonl").len(), before, "仅改 summary 不该记时间线");
}

/// 2026-12-28：waiting_decision 必须配一张 pending 决策卡——只写 runState 被拒并指路
/// project_decision_request（否则用户只看到「等你决定」看不到要决定什么，真机 I-078/I-080）；
/// 有 pending 卡时照常放行，改回 idle 不受门禁影响
#[test]
fn waiting_decision_requires_pending_decision_card() {
    let f = fx();
    let id = make_issue(&f, "主模型换不换");
    let (ok, out, code) = f.run(
        "project_issue_update",
        serde_json::json!({ "id": id, "runState": "waiting_decision", "nextStep": "等用户拍板换哪个模型" }),
    );
    assert!(
        !ok && code == Some(8030),
        "无决策卡置 waiting_decision 应被拒：{out}"
    );
    assert!(out.contains("project_decision_request"), "{out}");
    let (ok, out, _) = f.run(
        "project_decision_request",
        serde_json::json!({
            "issueId": id, "title": "换模型吗", "whyUser": "改生产配置得你点头",
            "options": [{ "label": "换" }, { "label": "不换" }]
        }),
    );
    assert!(ok, "{out}");
    let (ok, out, _) = f.run(
        "project_issue_update",
        serde_json::json!({ "id": id, "runState": "waiting_decision", "nextStep": "等你定夺 D-001：换模型吗" }),
    );
    assert!(ok, "有 pending 决策卡时 waiting_decision 放行：{out}");
    let (ok, out, _) = f.run(
        "project_issue_update",
        serde_json::json!({ "id": id, "runState": "idle" }),
    );
    assert!(ok, "{out}");
}

/// 2026-12-29 授权门：事项会话（零拦截）里调查自由，但改代码 / 推送 / 对外要先有用户批准
/// （事项卡 grants，由用户点选带 grants 的决策卡时并进）；用户停下的事项三类一律拦
#[test]
fn issue_session_actions_need_user_grants() {
    let proj = tempfile::tempdir().unwrap();
    let evo = tempfile::tempdir().unwrap();
    let store_dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Mutex::new(
        bbrt_store::Store::open(&store_dir.path().join("runtime.sqlite3")).unwrap(),
    ));
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(proj.path())
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}");
    };
    git(&["init", "-q"]);
    git(&[
        "-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "--allow-empty", "-m", "init",
    ]);
    // 事项工作树（与壳 issue_dispatch 同形：<evo>/wt/<issueId>，.git 是文件指回主仓）
    let wt = evo.path().join("wt").join("I-001");
    fs::create_dir_all(wt.parent().unwrap()).unwrap();
    git(&["worktree", "add", "-q", wt.to_str().unwrap(), "-b", "issue/I-001", "HEAD"]);
    let real_wt = fs::canonicalize(&wt).unwrap();
    let real = fs::canonicalize(proj.path()).unwrap();
    bbrt_session::register_workspace(&store.lock().unwrap(), &real.to_string_lossy(), Some("Demo"), 1);
    let reg = SessionWorkspaces::new();
    reg.set("sess-lead", Some(real.clone()));
    reg.set("sess-issue", Some(real_wt.clone()));
    let unr = Arc::new(Mutex::new(std::collections::HashSet::new()));
    unr.lock().unwrap().insert("sess-issue".to_string());
    let mut cfg = ToolsConfig::new(real);
    cfg.policy = Some(ToolPolicy::default());
    cfg.session_workspaces = Some(reg);
    cfg.default_workspace = Some(tempfile::tempdir().unwrap().path().to_path_buf());
    cfg.store = Some(store);
    cfg.evolution_dir = Some(evo.path().join("evolution"));
    cfg.unrestricted_sessions = Some(unr);
    let ex = PipelineExecutor::new(Arc::new(cfg));
    // 会话循环的真实顺序：先 check（授权门在这）再 execute
    let run = |s: &str, name: &str, args: serde_json::Value| {
        let c = call(name, args, s);
        match ex.check(PermissionMode::AutoEdit, &c) {
            bbrt_session::CheckOutcome::Deny { code, message } => return Err((code, message)),
            bbrt_session::CheckOutcome::NeedConfirm { reason, .. } => return Err((8002, reason)),
            bbrt_session::CheckOutcome::Allow { .. } => {}
        }
        match ex.execute(PermissionMode::AutoEdit, &c) {
            ToolOutcome::Ok { summary, .. } => Ok(summary),
            ToolOutcome::Blocked { code, summary } => Err((code, summary)),
            ToolOutcome::Rejected { code, summary } => Err((code, summary)),
        }
    };
    let (ok, out, _) = match run("sess-lead", "project_issue_create", serde_json::json!({"title": "六点意见"})) {
        Ok(s) => (true, s, None),
        Err((c, s)) => (false, s, Some(c)),
    };
    assert!(ok, "{out}");
    let state_dir = {
        let root = evo.path().join("evolution/projects");
        let mut entries: Vec<_> = fs::read_dir(&root).unwrap().flatten().filter(|e| e.path().is_dir()).collect();
        assert_eq!(entries.len(), 1);
        entries.remove(0).path()
    };
    let set_card = |patch: serde_json::Value| {
        let path = state_dir.join("issues.json");
        let mut issues: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let card = issues.as_array_mut().unwrap().iter_mut().find(|i| i["id"] == "I-001").unwrap();
        for (k, v) in patch.as_object().unwrap() {
            card[k] = v.clone();
        }
        fs::write(&path, issues.to_string()).unwrap();
    };

    // 调查自由：读 / 搜 / 只读命令
    assert!(run("sess-issue", "glob_files", serde_json::json!({"pattern": "**/*"})).is_ok());
    assert!(run("sess-issue", "run_command", serde_json::json!({"command": "git status"})).is_ok());
    // 没批准：改代码被拦（8030），文案指路建带 grants 的卡
    let (code, msg) = run(
        "sess-issue",
        "write_file",
        serde_json::json!({"path": real_wt.join("a.txt"), "content": "x"}),
    )
    .unwrap_err();
    assert_eq!(code, 8030, "{msg}");
    assert!(msg.contains("还没批准") && msg.contains("grants=[\"implement\"]"), "{msg}");
    // 推送也拦，且点名另一类
    let (code, msg) = run(
        "sess-issue",
        "run_command",
        serde_json::json!({"command": "git push origin HEAD"}),
    )
    .unwrap_err();
    assert_eq!(code, 8030, "{msg}");
    assert!(msg.contains("推送"), "{msg}");
    // 用户批准「改代码」（壳 decide 并进 grants）→ 改代码放行，推送仍拦
    set_card(serde_json::json!({"grants": ["implement"]}));
    assert!(run(
        "sess-issue",
        "write_file",
        serde_json::json!({"path": real_wt.join("a.txt"), "content": "x"})
    )
    .is_ok());
    assert!(real_wt.join("a.txt").exists());
    let (code, msg) = run(
        "sess-issue",
        "run_command",
        serde_json::json!({"command": "git push origin HEAD"}),
    )
    .unwrap_err();
    assert_eq!(code, 8030, "{msg}");
    assert!(msg.contains("已批准：改代码"), "{msg}");
    // 用户说先停（runState=paused）→ 连已批准的改代码也拦
    set_card(serde_json::json!({"runState": "paused", "pauseReason": "用户说先停"}));
    let (code, msg) = run(
        "sess-issue",
        "write_file",
        serde_json::json!({"path": real_wt.join("b.txt"), "content": "x"}),
    )
    .unwrap_err();
    assert_eq!(code, 8030, "{msg}");
    assert!(msg.contains("已暂停"), "{msg}");
    // 负责人会话不在零拦截表里，照旧走常规门控（这里只验证没被授权门误伤）
    assert!(run("sess-lead", "project_snapshot", serde_json::json!({})).is_ok());
}
