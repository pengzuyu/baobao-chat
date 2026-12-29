//! 技能目录区 loop 集成（D33 §3.1：技能加载改显式 `skill` 工具调用——
//! 组装只放全量目录引导，隐式触发词注入退役；工具面收紧随显式调用
//! 阶段二重接线，本轮恒不限制）。
//!
//! 历史：2026-11-17 前本文件验证「triggers 命中正文自动注入 + allowedTools
//! 收紧」——随机制退役改写（口径见 D33 拍板 #2）。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bbrt_aigw::{ChatClient, ChatRequest, FinishReason, StreamEvent, ToolSpec, Usage};
use bbrt_context::BudgetConfig;
use bbrt_sec::gate::PermissionMode;
use bbrt_session::events::{SessionEvent, SessionSink};
use bbrt_session::executor::{CheckOutcome, ToolExecutor, ToolInvocation, ToolOutcome};
use bbrt_session::loop_runner::{LoopDeps, NoopEventLog, SessionRunner};
use bbrt_session::{SkillEntry, SkillIndex};

struct CollectSink(Mutex<Vec<SessionEvent>>);
impl SessionSink for CollectSink {
    fn emit(&self, evt: SessionEvent) {
        self.0.lock().unwrap().push(evt);
    }
}

/// 假模型：捕获 system 消息，首轮纯文本收尾
struct CaptureModel(Arc<Mutex<Vec<String>>>, AtomicUsize);
impl ChatClient for CaptureModel {
    fn chat(
        &self,
        req: &ChatRequest,
    ) -> Result<
        Box<dyn Iterator<Item = Result<StreamEvent, bbrt_aigw::AigwError>> + Send>,
        bbrt_aigw::AigwError,
    > {
        if let Some(m) = req.messages.first() {
            self.0.lock().unwrap().push(m.content.text().to_string());
        }
        let n = self.1.fetch_add(1, Ordering::SeqCst);
        let events: Vec<Result<StreamEvent, bbrt_aigw::AigwError>> = if n == 0 {
            vec![
                Ok(StreamEvent::TextDelta {
                    text: "好的".into(),
                }),
                Ok(StreamEvent::Done {
                    finish: FinishReason::Stop,
                    usage: Usage {
                        prompt_tokens: 5,
                        completion_tokens: 1,
                        cached_tokens: None,
                    },
                    model: None,
                }),
            ]
        } else {
            vec![Ok(StreamEvent::Done {
                finish: FinishReason::Stop,
                usage: Usage {
                    prompt_tokens: 5,
                    completion_tokens: 1,
                    cached_tokens: None,
                },
                model: None,
            })]
        };
        Ok(Box::new(events.into_iter()))
    }
}

struct NoopTools;
impl ToolExecutor for NoopTools {
    fn check(&self, _m: PermissionMode, _c: &ToolInvocation) -> CheckOutcome {
        CheckOutcome::Allow {
            source: "matrix".into(),
        }
    }
    fn execute(&self, _m: PermissionMode, _c: &ToolInvocation) -> ToolOutcome {
        ToolOutcome::Ok {
            summary: String::new(),
            truncated: false,
            exit_code: Some(0),
            duration_ms: 0,
        }
    }
    fn record_grant(
        &self,
        _m: PermissionMode,
        _c: &ToolInvocation,
        _s: bbrt_sec::memory::GrantScope,
    ) -> Result<(), String> {
        Ok(())
    }
    fn tool_specs(&self) -> Vec<ToolSpec> {
        vec![]
    }
}

fn eco_with_skill() -> std::path::PathBuf {
    let eco = std::env::temp_dir().join(format!(
        "bbrt-skill-loop-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let dir = eco.join("expense");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        "---\nname: 报销助手\ntriggers: [报销]\nallowedTools: [oa.todo.list]\n---\n报销三步：填单、贴票、提交审批。",
    )
    .unwrap();
    eco
}

/// D33：[技能] 段=全量目录引导（引导句 + name：description）——正文不因
/// trigger 关键词注入（显式 skill 工具加载才取正文）；两轮目录一致
#[test]
fn skill_catalog_listed_in_system_only() {
    let eco = eco_with_skill();
    let captured = Arc::new(Mutex::new(vec![]));
    let deps = LoopDeps {
        model: Arc::new(CaptureModel(captured.clone(), AtomicUsize::new(0))),
        tools: Arc::new(NoopTools),
        memory: None,
        wal: Arc::new(NoopEventLog),
        sink: Arc::new(CollectSink(Mutex::new(vec![]))),
        skills: Arc::new(Mutex::new(SkillIndex::scan(&eco))),
        budget: BudgetConfig::default(),
        hooks: bbrt_session::hooks::HookSys::offline(),
    };
    let mut runner = SessionRunner::new("s-skl".into(), "/ws".into(), PermissionMode::Ask, None);

    // 「命中」关键词轮（旧机制会注入正文——新口径同样只有目录）
    runner.run_turn("帮我报销上次的差旅费", &deps, None);
    // 无关轮
    runner.run_turn("今天天气怎么样", &deps, None);

    let systems = captured.lock().unwrap().clone();
    assert_eq!(systems.len(), 2, "两轮各一次模型调用");
    for sys in &systems {
        assert!(
            sys.contains("[Skills]") && sys.contains("skill tool") && sys.contains("报销助手"),
            "目录区应含引导句与技能名: {sys}"
        );
        assert!(
            !sys.contains("报销三步"),
            "正文不因 trigger 注入（显式调用才加载）: {sys}"
        );
    }

    let _ = std::fs::remove_dir_all(&eco);
}

// ---------------------------------------------------------------------------
// 工具面（10 篇 §4.6 pick_tools——D33：随隐式注入退役恒不收紧）
// ---------------------------------------------------------------------------

/// 记录 req.tools 名集的模型（首轮文本收尾）
struct ToolsCaptureModel(std::sync::Mutex<Vec<Vec<String>>>, AtomicUsize);
impl ChatClient for ToolsCaptureModel {
    fn chat(
        &self,
        req: &ChatRequest,
    ) -> Result<
        Box<dyn Iterator<Item = Result<StreamEvent, bbrt_aigw::AigwError>> + Send>,
        bbrt_aigw::AigwError,
    > {
        self.0
            .lock()
            .unwrap()
            .push(req.tools.iter().map(|t| t.name.clone()).collect());
        let n = self.1.fetch_add(1, Ordering::SeqCst);
        let events: Vec<Result<StreamEvent, bbrt_aigw::AigwError>> = if n == 0 {
            vec![
                Ok(StreamEvent::TextDelta {
                    text: "收到".into(),
                }),
                Ok(StreamEvent::Done {
                    finish: FinishReason::Stop,
                    usage: Usage {
                        prompt_tokens: 4,
                        completion_tokens: 1,
                        cached_tokens: None,
                    },
                    model: None,
                }),
            ]
        } else {
            vec![Ok(StreamEvent::Done {
                finish: FinishReason::Stop,
                usage: Usage {
                    prompt_tokens: 4,
                    completion_tokens: 1,
                    cached_tokens: None,
                },
                model: None,
            })]
        };
        Ok(Box::new(events.into_iter()))
    }
}

/// 三工具注册表（read_file/list_dir/grep_files）
struct ThreeTools;
impl ToolExecutor for ThreeTools {
    fn check(&self, _m: PermissionMode, _c: &ToolInvocation) -> CheckOutcome {
        CheckOutcome::Allow {
            source: "matrix".into(),
        }
    }
    fn execute(&self, _m: PermissionMode, _c: &ToolInvocation) -> ToolOutcome {
        ToolOutcome::Ok {
            summary: "ok".into(),
            truncated: false,
            exit_code: Some(0),
            duration_ms: 0,
        }
    }
    fn record_grant(
        &self,
        _m: PermissionMode,
        _c: &ToolInvocation,
        _s: bbrt_sec::memory::GrantScope,
    ) -> Result<(), String> {
        Ok(())
    }
    fn tool_specs(&self) -> Vec<ToolSpec> {
        ["read_file", "list_dir", "grep_files"]
            .into_iter()
            .map(|n| ToolSpec {
                name: n.into(),
                description: "t".into(),
                input_schema: serde_json::json!({"type":"object"}),
            })
            .collect()
    }
}

/// D33：技能声明 allowedTools 也不收紧（旧「命中并集收紧」随隐式注入退役；
/// 收紧随显式 skill 调用阶段二重接线）
#[test]
fn pick_tools_not_narrowed_by_skill_declarations() {
    let skills = SkillIndex {
        entries: vec![
            SkillEntry {
                name: "deploy".into(),
                description: String::new(),
                triggers: vec!["部署".into()],
                allowed_tools: vec!["read_file".into()],
                risk: "low".into(),
                body: "部署流程".into(),
                dir: "/tmp/skills/deploy".into(),
            },
            SkillEntry {
                name: "audit".into(),
                description: String::new(),
                triggers: vec!["部署".into()],
                allowed_tools: vec!["grep_files".into()],
                risk: "low".into(),
                body: "审计流程".into(),
                dir: "/tmp/skills/audit".into(),
            },
        ],
        ..Default::default()
    };
    let model = Arc::new(ToolsCaptureModel(
        std::sync::Mutex::new(vec![]),
        AtomicUsize::new(0),
    ));
    let deps = LoopDeps {
        model: model.clone(),
        tools: Arc::new(ThreeTools),
        memory: None,
        wal: Arc::new(bbrt_session::loop_runner::NoopEventLog),
        sink: Arc::new(CollectSink(std::sync::Mutex::new(vec![]))),
        skills: Arc::new(Mutex::new(skills)),
        budget: BudgetConfig::default(),
        hooks: bbrt_session::hooks::HookSys::offline(),
    };
    let mut runner = bbrt_session::loop_runner::SessionRunner::new(
        "s-pick".into(),
        "/ws".into(),
        PermissionMode::AutoEdit,
        None,
    );
    runner.run_turn("帮我部署服务", &deps, None);
    let seen = model.0.lock().unwrap().clone();
    assert!(!seen.is_empty());
    assert!(
        seen.iter().all(|names| names.len() == 3),
        "D33：不因技能声明收紧（全量三工具）: {seen:?}"
    );
}

/// 未声明 allowedTools → 全量（口径不变，回归护栏）
#[test]
fn pick_tools_keeps_full_when_undeclared() {
    let skills = SkillIndex {
        entries: vec![SkillEntry {
            name: "free".into(),
            description: String::new(),
            triggers: vec!["自由".into()],
            allowed_tools: vec![],
            risk: "low".into(),
            body: "不限工具".into(),
            dir: "/tmp/skills/free".into(),
        }],
        ..Default::default()
    };
    let model = Arc::new(ToolsCaptureModel(
        std::sync::Mutex::new(vec![]),
        AtomicUsize::new(0),
    ));
    let deps = LoopDeps {
        model: model.clone(),
        tools: Arc::new(ThreeTools),
        memory: None,
        wal: Arc::new(bbrt_session::loop_runner::NoopEventLog),
        sink: Arc::new(CollectSink(std::sync::Mutex::new(vec![]))),
        skills: Arc::new(Mutex::new(skills)),
        budget: BudgetConfig::default(),
        hooks: bbrt_session::hooks::HookSys::offline(),
    };
    let mut runner = bbrt_session::loop_runner::SessionRunner::new(
        "s-pick2".into(),
        "/ws".into(),
        PermissionMode::AutoEdit,
        None,
    );
    runner.run_turn("自由发挥", &deps, None);
    let seen = model.0.lock().unwrap();
    assert!(seen.iter().all(|n| n.len() == 3), "未声明不收紧: {seen:?}");
}

/// 目录快照按索引代际失效（2026-12-02）：tools.reload 替换索引时目录文本真变
/// （插件升级新增技能）→ 老会话下一轮目录跟上；无关 reload（目录文本不变，
/// 如纯 MCP 配置改动）→ 目录字节一致、缓存前缀不打断
#[test]
fn skill_snapshot_refreshes_only_when_generation_bumps() {
    let eco = eco_with_skill();
    let captured = Arc::new(Mutex::new(vec![]));
    let skills = Arc::new(Mutex::new(SkillIndex::scan(&eco)));
    let deps = LoopDeps {
        model: Arc::new(CaptureModel(captured.clone(), AtomicUsize::new(0))),
        tools: Arc::new(NoopTools),
        memory: None,
        wal: Arc::new(NoopEventLog),
        sink: Arc::new(CollectSink(Mutex::new(vec![]))),
        skills: skills.clone(),
        budget: BudgetConfig::default(),
        hooks: bbrt_session::hooks::HookSys::offline(),
    };
    let mut runner = SessionRunner::new("s-gen".into(), "/ws".into(), PermissionMode::Ask, None);
    let system_of = |turn: usize| captured.lock().unwrap()[turn].clone();

    runner.run_turn("一", &deps, None);
    let s1 = system_of(0);
    assert!(s1.contains("报销助手"));

    // 无关 reload：同内容重扫，代际不变 → 目录字节一致
    if let Ok(mut idx) = skills.lock() {
        let next = SkillIndex::scan(&eco);
        *idx = idx.replaced_by(next);
    }
    runner.run_turn("二", &deps, None);
    assert_eq!(system_of(1), s1, "代际不变：目录不重渲染");

    // 插件升级：新增一条技能 → 代际 +1 → 老会话目录跟上
    let deploy = eco.join("deploy");
    std::fs::create_dir_all(&deploy).unwrap();
    std::fs::write(
        deploy.join("SKILL.md"),
        "---\nname: 发布助手\ndescription: 发布流程\n---\n发布正文。",
    )
    .unwrap();
    if let Ok(mut idx) = skills.lock() {
        let next = SkillIndex::scan(&eco);
        *idx = idx.replaced_by(next);
    }
    runner.run_turn("三", &deps, None);
    let s3 = system_of(2);
    assert!(s3.contains("发布助手"), "代际 +1：目录重渲染含新技能");
    assert_ne!(s3, s1);

    // 之后稳定：再一轮字节一致
    runner.run_turn("四", &deps, None);
    assert_eq!(system_of(3), s3);
    let _ = std::fs::remove_dir_all(&eco);
}

// ---------------------------------------------------------------------------
// D57 v5：项目会话的工具面（lead 只指挥、worker 只做自己那项）
// ---------------------------------------------------------------------------

/// 混合工具面：项目工具 + 常规执行工具 + 派发/技能/记忆 + evolution_*
struct SceneTools;
impl ToolExecutor for SceneTools {
    fn check(&self, _m: PermissionMode, _c: &ToolInvocation) -> CheckOutcome {
        CheckOutcome::Allow {
            source: "matrix".into(),
        }
    }
    fn execute(&self, _m: PermissionMode, _c: &ToolInvocation) -> ToolOutcome {
        ToolOutcome::Ok {
            summary: "ok".into(),
            truncated: false,
            exit_code: Some(0),
            duration_ms: 0,
        }
    }
    fn record_grant(
        &self,
        _m: PermissionMode,
        _c: &ToolInvocation,
        _s: bbrt_sec::memory::GrantScope,
    ) -> Result<(), String> {
        Ok(())
    }
    fn tool_specs(&self) -> Vec<ToolSpec> {
        [
            "read_file",
            "write_file",
            "run_command",
            "grep_files",
            "glob_files",
            "list_projects",
            "session_search",
            "ask_user",
            "spawn_subagents",
            "skill_manage",
            "memory_save",
            "evolution_context",
            "project_snapshot",
            "project_issue_create",
            "project_issue_update",
            "project_issue_merge",
            "project_issue_split",
            "project_requirement_add",
            "project_decision_request",
            "project_task_create",
            "project_task_cancel",
            "project_task_stop",
            "project_task_adjust",
            "project_worker_recent",
            "project_task_result",
            "project_worker_note",
            "project_task_finish",
            "project_followup_set",
            "project_doc_list",
            "project_doc_get",
            "project_doc_update",
        ]
        .into_iter()
        .map(|n| ToolSpec {
            name: n.into(),
            description: "t".into(),
            input_schema: serde_json::json!({"type":"object"}),
        })
        .collect()
    }
}

/// 某场景一轮里模型收到的工具名集（首轮）
fn scene_tools(scene: bbrt_session::loop_runner::Scene) -> Vec<String> {
    let model = Arc::new(ToolsCaptureModel(Mutex::new(vec![]), AtomicUsize::new(0)));
    let deps = LoopDeps {
        model: model.clone(),
        tools: Arc::new(SceneTools),
        memory: None,
        wal: Arc::new(bbrt_session::loop_runner::NoopEventLog),
        sink: Arc::new(CollectSink(Mutex::new(vec![]))),
        skills: Arc::new(Mutex::new(SkillIndex::default())),
        budget: BudgetConfig::default(),
        hooks: bbrt_session::hooks::HookSys::offline(),
    };
    let mut runner = bbrt_session::loop_runner::SessionRunner::new(
        "s-scene".into(),
        "/ws".into(),
        PermissionMode::AutoEdit,
        None,
    );
    runner.scene = scene;
    runner.run_turn("在吗", &deps, None);
    let mut seen = model.0.lock().unwrap().clone();
    assert!(!seen.is_empty(), "模型应被调用");
    seen.remove(0)
}

#[test]
fn project_lead_surface_is_project_tools_plus_readonly_lookups() {
    let names = scene_tools(bbrt_session::loop_runner::Scene::ProjectLead);
    // 助手指挥项目管理；v5.1 加只读信息工具（答「用什么技术栈」/给任务写清背景），写/执行/派发全剔
    for kept in [
        "project_snapshot",
        "project_issue_create",
        "project_issue_update",
        "project_task_create",
        "project_task_stop",
        "project_task_adjust",
        "project_worker_recent",
        "project_task_result",
        "ask_user",
        // v5 补丁（契约 §11/§14）：到点提醒与项目文档在助手面
        "project_followup_set",
        "project_doc_list",
        "project_doc_get",
        "project_doc_update",
        // v5.1 只读信息面
        "read_file",
        "grep_files",
        "glob_files",
        "list_projects",
        "session_search",
    ] {
        assert!(
            names.contains(&kept.to_string()),
            "{kept} 应在助手面：{names:?}"
        );
    }
    for gone in [
        "write_file",
        "edit_file",
        "run_command",
        "spawn_subagents",
        "skill_manage",
        "memory_save",
        "evolution_context",
    ] {
        assert!(
            !names.contains(&gone.to_string()),
            "{gone} 不该出现在助手面：{names:?}"
        );
    }
    assert!(
        names.iter().all(|n| {
            n.starts_with("project_")
                || matches!(
                    n.as_str(),
                    "ask_user"
                        | "read_file"
                        | "grep_files"
                        | "glob_files"
                        | "list_projects"
                        | "session_search"
                        | "memory_read"
                        | "progress_update"
                        | "skill"
                )
        }),
        "{names:?}"
    );
}

#[test]
fn project_worker_surface_keeps_execution_but_drops_issue_tools() {
    let names = scene_tools(bbrt_session::loop_runner::Scene::ProjectWorker);
    for kept in [
        "read_file",
        "write_file",
        "run_command",
        "project_snapshot",
        "project_worker_note",
        "project_task_finish",
    ] {
        assert!(
            names.contains(&kept.to_string()),
            "{kept} 应在执行者面：{names:?}"
        );
    }
    for gone in [
        "project_issue_create",
        "project_issue_update",
        "project_task_create",
        "project_task_cancel",
        // v5 补丁（契约 §14）：文档与排期是助手的权限
        "project_doc_update",
        "project_doc_get",
        "project_followup_set",
        "skill_manage",
        "spawn_subagents",
        "memory_save",
        "evolution_context",
    ] {
        assert!(
            !names.contains(&gone.to_string()),
            "{gone} 不该出现在执行者面：{names:?}"
        );
    }
}

#[test]
fn project_issue_surface_keeps_own_card_and_decision_card_tools() {
    // 2026-12-29：事项会话此前被守卫整批剔掉 project_*——连 project_decision_request
    // 建决策卡都调不到，只能干等用户在会话里回话；自己这张卡与决策卡必须回到面里
    let names = scene_tools(bbrt_session::loop_runner::Scene::Issue {
        description: String::new(),
    });
    for kept in [
        "read_file",
        "write_file",
        "run_command",
        "spawn_subagents",
        "skill_manage",
        "memory_save",
        "project_snapshot",
        "project_issue_update",
        "project_decision_request",
        "project_doc_list",
        "project_doc_get",
    ] {
        assert!(
            names.contains(&kept.to_string()),
            "{kept} 应在事项会话面：{names:?}"
        );
    }
    for gone in [
        "ask_user",
        "project_issue_create",
        "project_issue_merge",
        "project_issue_split",
        "project_requirement_add",
        "project_task_create",
        "project_task_cancel",
        "project_task_stop",
        "project_task_adjust",
        "project_worker_note",
        "project_task_finish",
        "project_followup_set",
        "project_doc_update",
        "evolution_context",
    ] {
        assert!(
            !names.contains(&gone.to_string()),
            "{gone} 不该在事项会话面：{names:?}"
        );
    }
}

#[test]
fn project_tools_are_hidden_from_other_scenes() {
    let names = scene_tools(bbrt_session::loop_runner::Scene::Task);
    assert!(
        !names
            .iter()
            .any(|n| n.starts_with("project_") || n.starts_with("evolution_")),
        "普通会话零 schema 开销：{names:?}"
    );
}
