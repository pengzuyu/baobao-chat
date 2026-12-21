//! bbrt-tools 集成测试：tempdir 真实执行（沙箱/文件系统/记忆引擎均真跑）。
//!
//! 覆盖面对照任务口径：
//! - registry 注册/查询/未注册 8002；read_file 正常/截断/敏感 8026/越界 8020；
//! - write/edit 白名单内外与 journal 回调；glob_files/grep_files 检索（glob/正则/
//!   行号/三输出模式/跳过目录与根豁免/二进制嗅探）；
//! - run_command 真实沙箱 echo/越界写 violation+blocked/Baseline 降级；
//! - gate 集成（ask 确认卡预览、full-auto 任意命令首次确认、只读全档放行）；
//! - record_grant session 记忆命中 / 高危永久拒绝；memory_save 落盘 MEMORY.md；
//! - masking 打码；ToolExecutor trait 对象装配 LoopDeps（编译期断言）。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use bbrt_sec::gate::{
    Decision, GateCtx, PermissionMode, ToolCall, ToolPolicy, PERM_FULL_AUTO, PERM_RUN_COMMAND,
};
use bbrt_sec::memory::{GrantScope, GrantStore};
use bbrt_sec::sandbox::launcher::{MemoryViolationSink, SandboxLauncher};
use bbrt_session::{CheckOutcome, LoopDeps, ToolExecutor, ToolInvocation, ToolOutcome};
use bbrt_tools::{PipelineExecutor, ToolsConfig};

// ---------------------------------------------------------------------------
// 辅助
// ---------------------------------------------------------------------------

/// 空闲模型桩（LoopDeps 装配用）
struct NopModel;

impl bbrt_aigw::ChatClient for NopModel {
    fn chat(
        &self,
        _req: &bbrt_aigw::ChatRequest,
    ) -> Result<
        Box<dyn Iterator<Item = Result<bbrt_aigw::StreamEvent, bbrt_aigw::AigwError>> + Send>,
        bbrt_aigw::AigwError,
    > {
        Ok(Box::new(std::iter::empty()))
    }
}

/// 测试夹具：工作区 tempdir + 带默认策略的配置 + 内存 violation sink
struct Fixture {
    #[allow(dead_code)] // 保留目录存活
    ws: tempfile::TempDir,
    cfg: Arc<ToolsConfig>,
    sink: Arc<MemoryViolationSink>,
    journal: Arc<Mutex<Vec<String>>>,
}

impl Fixture {
    fn new() -> Self {
        Self::build(None, None)
    }

    /// 通用装配：`store`/`session_workspaces` 为 None 即基础夹具；带会话工作区表时
    /// 日常会话默认工作区指向 tempdir（执行路径不碰真实 HOME）
    fn build(
        store: Option<Arc<Mutex<bbrt_store::Store>>>,
        session_workspaces: Option<bbrt_session::SessionWorkspaces>,
    ) -> Self {
        let ws = tempfile::tempdir().expect("tempdir");
        let sink = Arc::new(MemoryViolationSink::new());
        let journal = Arc::new(Mutex::new(Vec::new()));
        let mut cfg = ToolsConfig::new(ws.path());
        // 显式给出默认策略：走真实矩阵行为（None=策略缺失最严档）
        cfg.policy = Some(ToolPolicy::default());
        cfg.violation_sink = Some(sink.clone());
        let hook_sink = Arc::clone(&journal);
        cfg.journal_hook = Some(Arc::new(move |event: &str| {
            hook_sink.lock().unwrap().push(event.to_string());
        }));
        cfg.store = store;
        if session_workspaces.is_some() {
            cfg.default_workspace = Some(ws.path().join("user-ws"));
        }
        cfg.session_workspaces = session_workspaces;
        Self {
            ws,
            cfg: Arc::new(cfg),
            sink,
            journal,
        }
    }

    fn executor(&self) -> PipelineExecutor {
        PipelineExecutor::new(Arc::clone(&self.cfg))
    }

    fn journal_events(&self) -> Vec<String> {
        self.journal.lock().unwrap().clone()
    }
}

fn call(name: &str, args: serde_json::Value) -> ToolInvocation {
    ToolInvocation {
        call_id: "c1".into(),
        name: name.into(),
        args_json: serde_json::to_string(&args).unwrap(),
        session_id: "sess-test".into(),
        cancel: None,
    }
}

fn ok_of(out: ToolOutcome) -> (String, bool, Option<i32>, u64) {
    match out {
        ToolOutcome::Ok {
            summary,
            truncated,
            exit_code,
            duration_ms,
        } => (summary, truncated, exit_code, duration_ms),
        ToolOutcome::Blocked { code, summary } => {
            panic!("期望 Ok，实际 Blocked({code}): {summary}")
        }
        // 2a69bd4 新增变体（用户拒绝=流程控制非执行失败）；套件断言面不消费
        ToolOutcome::Rejected { code, summary } => {
            panic!("期望 Ok，实际 Rejected({code}): {summary}")
        }
    }
}

fn blocked_code(out: ToolOutcome) -> (u32, String) {
    match out {
        ToolOutcome::Blocked { code, summary } => (code, summary),
        ToolOutcome::Ok { summary, .. } => panic!("期望 Blocked，实际 Ok: {summary}"),
        ToolOutcome::Rejected { code, summary } => {
            panic!("期望 Blocked，实际 Rejected({code}): {summary}")
        }
    }
}

// ---------------------------------------------------------------------------
// registry 与未注册 8002
// ---------------------------------------------------------------------------

#[test]
fn 注册表_内置清单查询与未注册8002() {
    let f = Fixture::new();
    let ex = f.executor();
    // specs 覆盖内置工具全集（git 四件 2026-11-27 整域退役，git 走 run_command）
    let specs = ex.tool_specs();
    let names: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
    for expect in [
        "read_file",
        "list_dir",
        "write_file",
        "edit_file",
        "glob_files",
        "grep_files",
        "run_command",
        "http_fetch",
        "memory_save",
        "ask_user",
        "todo",
    ] {
        assert!(names.contains(&expect), "缺少内置工具 {expect}");
    }
    // ask_user 契约：question/options 必填（执行由 loop_runner 拦截，不经 pipeline）
    let ask = specs.iter().find(|s| s.name == "ask_user").unwrap();
    let required = ask.input_schema["required"].as_array().unwrap();
    assert!(required.iter().any(|v| v == "question"));
    assert!(required.iter().any(|v| v == "options"));
    // todo 契约（D42 §4.8）：items 必填，整表替换；status 三态枚举；执行同样由
    // loop_runner 拦截不经 pipeline
    let todo = specs.iter().find(|s| s.name == "todo").unwrap();
    let todo_required = todo.input_schema["required"].as_array().unwrap();
    assert!(todo_required.iter().any(|v| v == "items"));
    let status_enum = todo.input_schema["properties"]["items"]["items"]["properties"]["status"]
        ["enum"]
        .as_array()
        .unwrap();
    assert_eq!(status_enum.len(), 3);
    // 未注册 → check Deny 8002（D11 §6 步骤 1）
    match ex.check(
        PermissionMode::Ask,
        &call("mystery_tool", serde_json::json!({})),
    ) {
        CheckOutcome::Deny { code, message } => {
            assert_eq!(code, 8002);
            assert!(message.contains("未注册"));
        }
        other => panic!("{other:?}"),
    }
    // execute 分发兜底同样 8002
    let (code, _) = blocked_code(ex.execute(
        PermissionMode::Ask,
        &call("mystery_tool", serde_json::json!({})),
    ));
    assert_eq!(code, 8002);
}

#[test]
fn check_参数非法json拒绝8002() {
    let f = Fixture::new();
    let ex = f.executor();
    let mut bad = call("run_command", serde_json::json!({}));
    bad.args_json = "{not-json".into();
    match ex.check(PermissionMode::Ask, &bad) {
        CheckOutcome::Deny { code, .. } => assert_eq!(code, 8002),
        other => panic!("{other:?}"),
    }
}

/// 零参数工具的空串 arguments（模型常发 `arguments:""`；2026-12-02 Windows 真机
/// list_plugins 被 8002 拒 + 工具卡误标中危）：空/全空白按 `{}` 放行执行，风险级
/// 按声明 low 而非兜底 medium；非空非法 JSON 仍 8002
#[test]
fn 空参数按空对象_放行执行且风险级按声明() {
    let f = Fixture::new();
    let ex = f.executor();
    for name in ["list_plugins", "list_projects"] {
        for raw in ["", "  \n\t"] {
            let mut c = call(name, serde_json::json!({}));
            c.args_json = raw.into();
            assert!(
                matches!(
                    ex.check(PermissionMode::Ask, &c),
                    CheckOutcome::Allow { .. }
                ),
                "{name} 空参只读应放行"
            );
            assert_eq!(ex.risk_of_call(&c), "low", "{name} 空参风险级应按声明");
            match ex.execute(PermissionMode::Ask, &c) {
                ToolOutcome::Ok { .. } => {}
                other => panic!("{name} 空参应执行成功: {other:?}"),
            }
        }
    }
    // 对照：非空的非法 JSON 不被当作「无参数」
    let mut bad = call("list_plugins", serde_json::json!({}));
    bad.args_json = "{not-json".into();
    match ex.check(PermissionMode::Ask, &bad) {
        CheckOutcome::Deny { code, .. } => assert_eq!(code, 8002),
        other => panic!("{other:?}"),
    }
}

/// list_plugins 经执行器带本机插件根（接线：config.plugins_dir → 管线 → builtin）：
/// 盘上现扫的纯 skill/commands 插件可见（此前只读 MCP inventory 时完全不可见）。
/// 更细的合并/遮蔽/声明未加载断言见 builtin/plugins.rs 单测
#[test]
fn list_plugins_经执行器现扫插件根() {
    let ws = tempfile::tempdir().unwrap();
    let plugins = ws.path().join("eco/plugins");
    let base = plugins.join("doc-helper/1.0.0");
    for (rel, text) in [
        (
            "skills/format/SKILL.md",
            "---\nname: format-docs\ndescription: d\n---\n正文",
        ),
        ("commands/lint.md", "---\nname: lint\n---\n模板"),
    ] {
        let p = base.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    std::fs::write(
        plugins.join("doc-helper/plugin-state.json"),
        r#"{"activeVersion":"1.0.0","enabled":true}"#,
    )
    .unwrap();
    let mut cfg = ToolsConfig::new(ws.path());
    cfg.policy = Some(ToolPolicy::default());
    cfg.plugins_dir = Some(plugins);
    let ex = PipelineExecutor::new(Arc::new(cfg));
    let (summary, _, exit_code, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call("list_plugins", serde_json::json!({})),
    ));
    assert_eq!(exit_code, None, "{summary}");
    assert_eq!(
        summary,
        "Plugins: 1\n\
         - doc-helper v1.0.0 [enabled]\n  \
         skills: format-docs\n  \
         commands: /lint\n\
         load a skill by name with the skill tool; commands are typed by the user as /name."
    );
}

// ---------------------------------------------------------------------------
// read_file / list_dir
// ---------------------------------------------------------------------------

#[test]
fn read_file_正常摘录带行号() {
    let f = Fixture::new();
    fs::write(f.ws.path().join("a.txt"), "alpha\nbeta\ngamma").unwrap();
    let ex = f.executor();
    let (summary, truncated, exit_code, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call("read_file", serde_json::json!({"path": "a.txt"})),
    ));
    assert_eq!(summary, "1 alpha\n2 beta\n3 gamma");
    assert!(!truncated);
    assert_eq!(exit_code, None);
}

#[test]
fn read_file_默认400行截断并可分页() {
    let f = Fixture::new();
    let content = (1..=500)
        .map(|i| format!("line{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(f.ws.path().join("big.txt"), content).unwrap();
    let ex = f.executor();
    // 默认窗口：400 行 + 截断标注（context::excerpt 语义）
    let (summary, truncated, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call("read_file", serde_json::json!({"path": "big.txt"})),
    ));
    assert!(truncated);
    assert!(summary.contains("400 line400"));
    assert!(summary.contains("[truncated, next offset=401, total=500]"));
    // offset=401 续读恰好到 EOF：无标注
    let (summary2, truncated2, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call(
            "read_file",
            serde_json::json!({"path": "big.txt", "offset": 401, "limit": 100}),
        ),
    ));
    assert!(!truncated2);
    assert!(summary2.starts_with("401 line401"));
    assert!(summary2.ends_with("500 line500"));
}

#[test]
fn read_file_敏感文件拒读8026() {
    let f = Fixture::new();
    fs::write(f.ws.path().join(".env.local"), "PASSWORD=x\nTOKEN=y").unwrap();
    let ex = f.executor();
    let (code, msg) = blocked_code(ex.execute(
        PermissionMode::Ask,
        &call("read_file", serde_json::json!({"path": ".env.local"})),
    ));
    assert_eq!(code, 8026);
    assert!(msg.contains("敏感"));
    assert!(f.sink.has_code(8026), "violation 应记录 8026");
}

#[test]
fn read_file_工作区外路径8020() {
    let f = Fixture::new();
    let ex = f.executor();
    let (code, _) = blocked_code(ex.execute(
        PermissionMode::Ask,
        &call("read_file", serde_json::json!({"path": "/etc/hosts"})),
    ));
    assert_eq!(code, 8020);
    assert!(f.sink.has_code(8020));
}

#[test]
fn list_dir_类型前缀与排序() {
    let f = Fixture::new();
    fs::write(f.ws.path().join("z.txt"), "x").unwrap();
    fs::write(f.ws.path().join("a.txt"), "x").unwrap();
    fs::create_dir(f.ws.path().join("sub")).unwrap();
    let ex = f.executor();
    let (summary, truncated, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call("list_dir", serde_json::json!({"path": "."})),
    ));
    assert!(!truncated);
    assert!(summary.contains("f a.txt"));
    assert!(summary.contains("f z.txt"));
    assert!(summary.contains("d sub"));
}

// ---------------------------------------------------------------------------
// write_file / edit_file
// ---------------------------------------------------------------------------

#[test]
fn write_file_白名单内真实写入并记journal事件() {
    let f = Fixture::new();
    let ex = f.executor();
    let target = f.ws.path().join("src").join("new.rs");
    let (summary, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call(
            "write_file",
            serde_json::json!({"path": target.to_string_lossy(), "content": "fn main() {}\n"}),
        ),
    ));
    assert!(summary.contains("已写入"));
    assert!(summary.contains("new.rs"));
    // 文件真实落盘（父目录自动创建）
    assert_eq!(fs::read_to_string(&target).unwrap(), "fn main() {}\n");
    // 修改前 journal 回调：file.changed 字符串事件
    let events = f.journal_events();
    assert!(events
        .iter()
        .any(|e| e.contains("file.changed") && e.contains("new.rs")));
}

#[test]
fn write_file_白名单外拒绝8020() {
    let f = Fixture::new();
    let outside = tempfile::tempdir().expect("tempdir outside");
    let ex = f.executor();
    let target = outside.path().join("escape.txt");
    let (code, _) = blocked_code(ex.execute(
        PermissionMode::Ask,
        &call(
            "write_file",
            serde_json::json!({"path": target.to_string_lossy(), "content": "x"}),
        ),
    ));
    assert_eq!(code, 8020);
    assert!(!target.exists(), "越界文件不应被写入");
    assert!(f.sink.has_code(8020));
    // journal 不应有事件（未发生修改）
    assert!(f.journal_events().is_empty());
}

#[test]
fn edit_file_首处替换与journal事件() {
    let f = Fixture::new();
    fs::write(f.ws.path().join("cfg.txt"), "aaa bbb aaa").unwrap();
    let ex = f.executor();
    let (summary, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call(
            "edit_file",
            serde_json::json!({"path": "cfg.txt", "old": "aaa", "new": "zzz"}),
        ),
    ));
    assert!(summary.contains("已替换 1 处"));
    assert_eq!(
        fs::read_to_string(f.ws.path().join("cfg.txt")).unwrap(),
        "zzz bbb aaa"
    );
    assert!(f.journal_events().iter().any(|e| e.contains("edit_file")));
    // all=true 全量替换（bbb 仅 1 处，与首处替换等价）
    let _ = ok_of(ex.execute(
        PermissionMode::Ask,
        &call(
            "edit_file",
            serde_json::json!({"path": "cfg.txt", "old": "bbb", "new": "ccc", "all": true}),
        ),
    ));
    assert_eq!(
        fs::read_to_string(f.ws.path().join("cfg.txt")).unwrap(),
        "zzz ccc aaa"
    );
}

#[test]
fn edit_file_old未命中不动文件() {
    let f = Fixture::new();
    fs::write(f.ws.path().join("x.txt"), "content").unwrap();
    let ex = f.executor();
    let (code, _) = blocked_code(ex.execute(
        PermissionMode::Ask,
        &call(
            "edit_file",
            serde_json::json!({"path": "x.txt", "old": "nope", "new": "y"}),
        ),
    ));
    assert_eq!(code, 8002);
    assert_eq!(
        fs::read_to_string(f.ws.path().join("x.txt")).unwrap(),
        "content"
    );
}

#[test]
fn edit_file_多项一次应用_expect断言_锚点区间() {
    let f = Fixture::new();
    fs::write(
        f.ws.path().join("m.rs"),
        "fn a() {\n    let x = 1;\n}\n\nfn b() {\n    let y = 2;\n}\n\nmod tests {\n    fn t() {}\n}\n",
    )
    .unwrap();
    let ex = f.executor();
    // edits[]：逐字节替换（带 expect 断言）+ 锚点区间（换掉 fn b 函数体，两锚保留）顺序应用
    let (summary, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call(
            "edit_file",
            serde_json::json!({"path": "m.rs", "edits": [
                {"old": "let x = 1;", "new": "let x = 10;", "expect": 1},
                {"start_anchor": "fn b() {", "end_anchor": "}\n\nmod tests",
                 "new": "\n    let y = 20;\n    let z = 30;\n"}
            ]}),
        ),
    ));
    assert!(
        summary.contains("已替换 2 处") && summary.contains("2 项编辑"),
        "{summary}"
    );
    assert_eq!(
        fs::read_to_string(f.ws.path().join("m.rs")).unwrap(),
        "fn a() {\n    let x = 10;\n}\n\nfn b() {\n    let y = 20;\n    let z = 30;\n}\n\nmod tests {\n    fn t() {}\n}\n"
    );
    // include_anchors=true：连锚一起换
    let _ = ok_of(ex.execute(
        PermissionMode::Ask,
        &call(
            "edit_file",
            serde_json::json!({"path": "m.rs", "start_anchor": "mod tests {",
                "end_anchor": "fn t() {}", "new": "mod new_tests {", "include_anchors": true}),
        ),
    ));
    let s = fs::read_to_string(f.ws.path().join("m.rs")).unwrap();
    assert!(s.ends_with("mod new_tests {\n}\n"), "{s}");
}

#[test]
fn edit_file_expect不符_整次不写盘并说明() {
    let f = Fixture::new();
    fs::write(f.ws.path().join("c.txt"), "a a b").unwrap();
    let ex = f.executor();
    let (code, msg) = blocked_code(ex.execute(
        PermissionMode::Ask,
        &call(
            "edit_file",
            serde_json::json!({"path": "c.txt", "edits": [
                {"old": "b", "new": "B"},
                {"old": "a", "new": "X", "expect": 1}
            ]}),
        ),
    ));
    assert_eq!(code, 8002);
    assert!(
        msg.contains("edits[1]") && msg.contains("命中 2 处") && msg.contains("expect=1"),
        "{msg}"
    );
    // 第一项本可成功，但整次未写
    assert_eq!(
        fs::read_to_string(f.ws.path().join("c.txt")).unwrap(),
        "a a b"
    );
    // 多命中未给 expect/all：照旧替换首处，但回执说明只换了首处
    let (summary, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call(
            "edit_file",
            serde_json::json!({"path": "c.txt", "old": "a", "new": "X"}),
        ),
    ));
    assert!(summary.contains("命中 2 处，只替换了首处"), "{summary}");
}

#[test]
fn edit_file_未命中提示近似位置与打码() {
    let f = Fixture::new();
    fs::write(
        f.ws.path().join("h.rs"),
        "fn main() {\n    let token = \"abc123\";\n}\n",
    )
    .unwrap();
    let ex = f.executor();
    // 行内空白不同（第二行少了缩进）：提示行号
    let (_, msg) = blocked_code(ex.execute(
        PermissionMode::Ask,
        &call(
            "edit_file",
            serde_json::json!({"path": "h.rs", "old": "fn main() {\nlet token = \"abc123\";", "new": "x"}),
        ),
    ));
    assert!(
        msg.contains("仅空白不同") && msg.contains("第 1 行"),
        "{msg}"
    );
    // old 含 ***（照抄了打码回显）：明说原因并指路锚点区间
    let (_, msg) = blocked_code(ex.execute(
        PermissionMode::Ask,
        &call(
            "edit_file",
            serde_json::json!({"path": "h.rs", "old": "let token = \"***\";", "new": "x"}),
        ),
    ));
    assert!(msg.contains("***") && msg.contains("start_anchor"), "{msg}");
    // 首行在、后续不在：给首行行号
    fs::write(f.ws.path().join("h2.rs"), "alpha\nbeta\ngamma\n").unwrap();
    let (_, msg) = blocked_code(ex.execute(
        PermissionMode::Ask,
        &call(
            "edit_file",
            serde_json::json!({"path": "h2.rs", "old": "alpha\ndelta", "new": "x"}),
        ),
    ));
    assert!(msg.contains("第 1 行"), "{msg}");
    // 首行在、后续不在：候选行原文直接喂回（模型下一轮复制即可用，不必再 read_file）
    fs::write(f.ws.path().join("h3.rs"), "    fn target() {\n        x();\n    }\n").unwrap();
    let (_, msg) = blocked_code(ex.execute(
        PermissionMode::Ask,
        &call(
            "edit_file",
            serde_json::json!({"path": "h3.rs", "old": "    fn target() {\n        y();", "new": "x"}),
        ),
    ));
    assert!(
        msg.contains("第 1 行「    fn target() {」") && msg.contains("逐字节原文"),
        "{msg}"
    );
    // 缺参文案列出收到的键（长 old/new 常把 path 挤掉）
    let (_, msg) = blocked_code(ex.execute(
        PermissionMode::Ask,
        &call("edit_file", serde_json::json!({"old": "a", "new": "b"})),
    ));
    assert!(
        msg.contains("缺少 path") && msg.contains("old") && msg.contains("new"),
        "{msg}"
    );
}

#[test]
fn edit_file_中文old未命中不崩并给线索() {
    // 2026-12-21 修：whitespace_insensitive_line 曾用字节偏移当字符索引进 map，
    // 含中文文件必 8027——模型拿不到线索只能转 python
    let f = Fixture::new();
    let zh: String = (1..=80)
        .map(|i| format!("// 第 {i} 行：这是一段足够长的中文注释，用来把字节长度撑过字符长度\n"))
        .collect();
    fs::write(
        f.ws.path().join("zh.rs"),
        format!("{zh}fn 目标函数() {{\n    调用();\n}}\n"),
    )
    .unwrap();
    let ex = f.executor();
    let (_, msg) = blocked_code(ex.execute(
        PermissionMode::Ask,
        &call(
            "edit_file",
            serde_json::json!({"path": "zh.rs", "old": "fn 目标函数() {\n    其它();", "new": "x"}),
        ),
    ));
    assert!(!msg.contains("崩溃"), "不应 8027: {msg}");
    assert!(msg.contains("old 首行出现在以下行") && msg.contains("fn 目标函数()"), "{msg}");
    // 仅空白不同：给行号而非崩溃
    let (_, msg) = blocked_code(ex.execute(
        PermissionMode::Ask,
        &call(
            "edit_file",
            serde_json::json!({"path": "zh.rs", "old": "fn 目标函数() {\n调用();", "new": "x"}),
        ),
    ));
    assert!(msg.contains("仅空白不同") && msg.contains("第 81 行"), "{msg}");
}

#[test]
fn edit_file_files多文件批改_按文件独立判定() {
    let f = Fixture::new();
    fs::write(f.ws.path().join("a.rs"), "use old_mod;\n").unwrap();
    fs::write(f.ws.path().join("b.rs"), "use other;\n").unwrap();
    fs::write(f.ws.path().join("c.rs"), "use old_mod;\nuse old_mod;\n").unwrap();
    let ex = f.executor();
    let (s, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call(
            "edit_file",
            serde_json::json!({"files": ["a.rs", "b.rs", "c.rs"], "old": "old_mod", "new": "new_mod"}),
        ),
    ));
    // a 命中 1 处、c 首处 1 处（默认首处）、b 未命中跳过
    assert!(s.contains("已替换 2 处（2 个文件）：a.rs、c.rs"), "{s}");
    assert!(s.contains("跳过 1 个：b.rs") && s.contains("old 未命中"), "{s}");
    assert_eq!(fs::read_to_string(f.ws.path().join("a.rs")).unwrap(), "use new_mod;\n");
    assert_eq!(fs::read_to_string(f.ws.path().join("b.rs")).unwrap(), "use other;\n");
    assert_eq!(fs::read_to_string(f.ws.path().join("c.rs")).unwrap(), "use new_mod;\nuse old_mod;\n");
    // all=true 全量
    let (s, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call(
            "edit_file",
            serde_json::json!({"files": ["a.rs", "c.rs"], "old": "old_mod", "new": "new_mod", "all": true}),
        ),
    ));
    assert!(s.contains("已替换 1 处（1 个文件）：c.rs") && s.contains("跳过 1 个：a.rs"), "{s}");
    assert_eq!(fs::read_to_string(f.ws.path().join("c.rs")).unwrap(), "use new_mod;\nuse new_mod;\n");
    // files 与 path 互斥
    let (_, msg) = blocked_code(ex.execute(
        PermissionMode::Ask,
        &call(
            "edit_file",
            serde_json::json!({"files": ["a.rs"], "path": "b.rs", "old": "x", "new": "y"}),
        ),
    ));
    assert!(msg.contains("不能同时给"), "{msg}");
    // 空数组
    let (_, msg) = blocked_code(ex.execute(
        PermissionMode::Ask,
        &call("edit_file", serde_json::json!({"files": [], "old": "x", "new": "y"})),
    ));
    assert!(msg.contains("不能为空数组"), "{msg}");
}

#[test]
fn edit_file_接受claude_code词表别名() {
    let f = Fixture::new();
    fs::write(f.ws.path().join("alias.txt"), "k k").unwrap();
    let ex = f.executor();
    let (summary, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call(
            "edit_file",
            serde_json::json!({"file_path": "alias.txt", "old_string": "k", "new_string": "v", "replace_all": true}),
        ),
    ));
    assert!(summary.contains("已替换 2 处"), "{summary}");
    assert_eq!(
        fs::read_to_string(f.ws.path().join("alias.txt")).unwrap(),
        "v v"
    );
    // read_file 同样认 file_path
    let (s, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call("read_file", serde_json::json!({"file_path": "alias.txt"})),
    ));
    assert!(s.contains("v v"), "{s}");
}

#[test]
fn read_file_源码赋值形态不打码() {
    let f = Fixture::new();
    fs::write(
        f.ws.path().join("src.rs"),
        "let token = \"abc123\";\nlet password = \"hunter2\";\n",
    )
    .unwrap();
    let ex = f.executor();
    // 工作区源码：赋值型键名不打码（否则照抄构造 edit_file 的 old 必然未命中）；
    // 敏感文件名仍全量打码的分支见 pipeline::mask_policy_tests
    let (s, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call("read_file", serde_json::json!({"path": "src.rs"})),
    ));
    assert!(
        s.contains("\"abc123\"") && s.contains("\"hunter2\""),
        "源码回显不应打码: {s}"
    );
    // grep_files 同口径
    let (s, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call("grep_files", serde_json::json!({"pattern": "hunter2"})),
    ));
    assert!(s.contains("\"hunter2\""), "{s}");
    // run_command 回显口径不变（全量）
    let (s, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call(
            "run_command",
            serde_json::json!({"command": "echo token=abc123"}),
        ),
    ));
    assert!(s.contains("token=***"), "{s}");
}

#[test]
fn run_command_dev_null带分号不再8020() {
    let f = Fixture::new();
    let ex = f.executor();
    let (summary, _, exit, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call(
            "run_command",
            serde_json::json!({"command": "echo hi 2>/dev/null; echo done"}),
        ),
    ));
    assert_eq!(exit, Some(0));
    assert!(summary.contains("done"), "{summary}");
}

// ---------------------------------------------------------------------------
// glob_files / grep_files（2026-11-27 工具面改造：search_files 双语义拆分）
// ---------------------------------------------------------------------------

#[test]
fn grep_files_正则命中带行号() {
    let f = Fixture::new();
    fs::create_dir_all(f.ws.path().join("deep").join("deeper")).unwrap();
    fs::write(f.ws.path().join("top.md"), "nothing here\n").unwrap();
    fs::write(
        f.ws.path().join("deep").join("m1.rs"),
        "fn needle() {}\nother\n",
    )
    .unwrap();
    fs::write(
        f.ws.path().join("deep").join("deeper").join("m2.rs"),
        "x\nneedle_found\nneedle_again\n",
    )
    .unwrap();
    let ex = f.executor();
    let (summary, truncated, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call("grep_files", serde_json::json!({"pattern": "needle\\w*"})),
    ));
    assert!(!truncated);
    // 行号格式 path:line:text；正则词尾匹配全中
    assert!(
        summary.contains("m1.rs:1:fn needle() {}"),
        "命中行格式: {summary}"
    );
    assert!(summary.contains("m2.rs:2:needle_found"));
    assert!(summary.contains("m2.rs:3:needle_again"));
    assert!(!summary.contains("top.md"), "未命中文件不应出现");
}

#[test]
fn grep_files_ignore_case与glob过滤() {
    let f = Fixture::new();
    fs::write(f.ws.path().join("a.rs"), "Password = 1\n").unwrap();
    fs::write(f.ws.path().join("b.md"), "password = 2\n").unwrap();
    let ex = f.executor();
    // 默认大小写敏感：只中小写命中文件
    let (s1, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call("grep_files", serde_json::json!({"pattern": "password"})),
    ));
    assert!(s1.contains("b.md"));
    assert!(!s1.contains("a.rs"));
    // ignore_case 两文件全中
    let (s2, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call(
            "grep_files",
            serde_json::json!({"pattern": "password", "ignore_case": true}),
        ),
    ));
    assert!(s2.contains("a.rs") && s2.contains("b.md"), "{s2}");
    // glob 过滤只搜 .rs
    let (s3, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call(
            "grep_files",
            serde_json::json!({"pattern": "password", "ignore_case": true, "glob": "*.rs"}),
        ),
    ));
    assert!(s3.contains("a.rs"));
    assert!(!s3.contains("b.md"), "glob 过滤应排除 .md: {s3}");
}

#[test]
fn grep_files_files与count模式() {
    let f = Fixture::new();
    fs::write(f.ws.path().join("a.txt"), "x\nhit\nhit\n").unwrap();
    fs::write(f.ws.path().join("b.txt"), "hit\n").unwrap();
    let ex = f.executor();
    let (sf, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call(
            "grep_files",
            serde_json::json!({"pattern": "hit", "output_mode": "files"}),
        ),
    ));
    assert_eq!(sf.lines().count(), 2, "files 模式每文件一行: {sf}");
    let (sc, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call(
            "grep_files",
            serde_json::json!({"pattern": "hit", "output_mode": "count"}),
        ),
    ));
    assert!(sc.contains("a.txt:2"), "count 模式 path:count: {sc}");
    assert!(sc.contains("b.txt:1"), "{sc}");
}

#[test]
fn grep_files_context上下文行_区间合并且保留缩进() {
    let f = Fixture::new();
    // 1-based：l1 / hit_a(2) / l3 / l4 / hit_b(5) / l6 —— l4 是 hit_a 的后一行也是 hit_b 的前一行
    fs::write(
        f.ws.path().join("c.rs"),
        "l1\n    fn hit_a() {}\nl3\nl4\n    fn hit_b() {}\nl6\n",
    )
    .unwrap();
    let ex = f.executor();
    let (s, truncated, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call(
            "grep_files",
            serde_json::json!({"pattern": "hit_", "context": 1}),
        ),
    ));
    assert!(!truncated, "{s}");
    // 输出路径相对工作区根（display_path）：模型可直接复制给 read_file/edit_file
    assert!(!s.contains(f.ws.path().display().to_string().as_str()), "不应含绝对路径: {s}");
    let got: Vec<String> = s.lines().map(str::to_string).collect();
    assert_eq!(
        got,
        vec![
            "c.rs-1-l1",
            "c.rs:2:    fn hit_a() {}",
            "c.rs-3-l3",
            "c.rs-4-l4",
            "c.rs:5:    fn hit_b() {}",
            "c.rs-6-l6",
        ]
    );
    // 文件首行命中：不越界到第 0 行
    let (s, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call(
            "grep_files",
            serde_json::json!({"pattern": "^l1$", "context": 3}),
        ),
    ));
    let got: Vec<String> = s.lines().map(str::to_string).collect();
    assert_eq!(
        got,
        vec![
            "c.rs:1:l1",
            "c.rs-2-    fn hit_a() {}",
            "c.rs-3-l3",
            "c.rs-4-l4",
        ]
    );
}

#[test]
fn grep_files_invert反选与count() {
    let f = Fixture::new();
    fs::write(f.ws.path().join("v.rs"), "a\nkeep me\nb\nkeep too\n").unwrap();
    let ex = f.executor();
    let (s, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call(
            "grep_files",
            serde_json::json!({"pattern": "^[ab]$", "invert": true}),
        ),
    ));
    let got: Vec<String> = s.lines().map(str::to_string).collect();
    assert_eq!(got, vec!["v.rs:2:keep me", "v.rs:4:keep too"]);
    let (sc, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call(
            "grep_files",
            serde_json::json!({"pattern": "^[ab]$", "invert": true, "output_mode": "count"}),
        ),
    ));
    assert!(sc.contains("v.rs:2"), "{sc}");
}

#[test]
fn grep_files_context展示行封顶() {
    let f = Fixture::new();
    // 每文件 10 个命中、间隔 3 行、context=2 → 区间连成一片 28 行；15 文件 > 400 行
    let body: String = (0..10)
        .map(|i| format!("hit{i}\nx\ny\n"))
        .collect::<Vec<_>>()
        .join("");
    for i in 0..15 {
        fs::write(f.ws.path().join(format!("f{i}.txt")), &body).unwrap();
    }
    let ex = f.executor();
    let (s, truncated, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call(
            "grep_files",
            serde_json::json!({"pattern": "^hit", "context": 2}),
        ),
    ));
    assert!(truncated, "{s}");
    assert!(s.contains("showing 400 lines with context"), "{s}");
    // 封顶行数以内：正好 400 行正文 + 1 行标注
    assert_eq!(s.lines().count(), 401, "{s}");
}

#[test]
fn grep_files_非法正则8002() {
    let f = Fixture::new();
    let ex = f.executor();
    let (code, msg) = blocked_code(ex.execute(
        PermissionMode::Ask,
        &call("grep_files", serde_json::json!({"pattern": "a(b"})),
    ));
    assert_eq!(code, 8002);
    assert!(msg.contains("正则"), "{msg}");
}

#[test]
fn grep_files_跳过目录与根豁免() {
    let f = Fixture::new();
    fs::create_dir_all(f.ws.path().join("target")).unwrap();
    fs::write(f.ws.path().join("target").join("gen.rs"), "needle here\n").unwrap();
    fs::write(f.ws.path().join("keep.rs"), "needle here\n").unwrap();
    // 二进制文件（头部含 NUL）静默跳过
    fs::write(f.ws.path().join("blob.bin"), b"\x00\x01needle\x00").unwrap();
    let ex = f.executor();
    let (s1, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call("grep_files", serde_json::json!({"pattern": "needle"})),
    ));
    assert!(s1.contains("keep.rs"));
    assert!(!s1.contains("target"), "构建产物目录默认跳过: {s1}");
    assert!(!s1.contains("blob.bin"), "二进制文件跳过: {s1}");
    // 显式 path 指入跳过目录 → 根豁免，可命中
    let (s2, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call(
            "grep_files",
            serde_json::json!({"pattern": "needle", "path": "target"}),
        ),
    ));
    assert!(s2.contains("gen.rs"), "根指向构建目录时豁免跳过: {s2}");
}

#[test]
fn glob_files_文件名与路径glob() {
    let f = Fixture::new();
    fs::create_dir_all(f.ws.path().join("src").join("lib")).unwrap();
    fs::write(f.ws.path().join("main.rs"), "").unwrap();
    fs::write(f.ws.path().join("notes.txt"), "").unwrap();
    fs::write(f.ws.path().join("src").join("api.rs"), "").unwrap();
    fs::write(f.ws.path().join("src").join("lib").join("util.rs"), "").unwrap();
    let ex = f.executor();
    // 不含 / 的 pattern：对文件名任意深度匹配
    let (s1, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call("glob_files", serde_json::json!({"pattern": "*.rs"})),
    ));
    assert!(
        s1.contains("main.rs") && s1.contains("api.rs") && s1.contains("util.rs"),
        "{s1}"
    );
    assert!(!s1.contains("notes.txt"));
    // 含 / 的 pattern：对相对路径匹配，** 跨段
    let (s2, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call("glob_files", serde_json::json!({"pattern": "src/**/*.rs"})),
    ));
    assert!(s2.contains("api.rs") && s2.contains("util.rs"), "{s2}");
    assert!(!s2.contains("main.rs"), "** 路径 glob 不含根外文件: {s2}");
    // 单星不跨段
    let (s3, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call("glob_files", serde_json::json!({"pattern": "src/*.rs"})),
    ));
    assert!(s3.contains("api.rs"));
    assert!(!s3.contains("util.rs"), "单星不应跨段: {s3}");
}

#[test]
fn glob_files_200条上限截断标注() {
    let f = Fixture::new();
    let dir = f.ws.path().join("many");
    fs::create_dir_all(&dir).unwrap();
    for i in 0..250 {
        fs::write(dir.join(format!("hit{i:03}.txt")), "").unwrap();
    }
    let ex = f.executor();
    let (summary, truncated, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call(
            "glob_files",
            serde_json::json!({"pattern": "*.txt", "path": "many"}),
        ),
    ));
    assert!(truncated, "250 命中 > 200 上限");
    assert!(summary.contains("[truncated, showing 200]"));
    assert_eq!(summary.lines().count(), 201); // 200 行 + 标注行
}

/// 2026-11-23 修「search 卡死」回归（grep_files 承接）：命中行超长且截断点落在
/// 多字节字符中间时旧实现 &line[..N] 直接 panic 杀会话循环线程（UI 永久执行中
/// 且无法停止）。现按字符截断（200 字符）——250 个'为'（750 字节）截到 200 字符，
/// 不 panic 且不切半字符（无 U+FFFD）。
#[test]
fn grep_files_多字节截断不panic() {
    let f = Fixture::new();
    fs::write(
        f.ws.path().join("a2a-doc.md"),
        format!("{}needle\n", "为".repeat(250)),
    )
    .unwrap();
    let ex = f.executor();
    let (summary, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call("grep_files", serde_json::json!({"pattern": "needle"})),
    ));
    assert!(
        summary.contains("a2a-doc.md"),
        "命中文件应在结果中: {summary}"
    );
    assert!(!summary.contains('\u{FFFD}'), "不得切半字符: {summary}");
    let first = summary.lines().next().unwrap_or("");
    let body = first.rsplit(':').next().unwrap_or("");
    assert_eq!(body.chars().count(), 200, "展示行恰 200 字符: {first}");
}

// ---------------------------------------------------------------------------
// run_command（真实沙箱）
// ---------------------------------------------------------------------------

#[test]
fn run_command_echo真实沙箱exit0() {
    let f = Fixture::new();
    let ex = f.executor();
    let (summary, truncated, exit_code, duration) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call(
            "run_command",
            serde_json::json!({"command": "echo bbc-tools-echo"}),
        ),
    ));
    assert_eq!(exit_code, Some(0), "stderr 分支: {summary}");
    assert!(!truncated);
    assert!(summary.contains("bbc-tools-echo"));
    assert!(duration < 30_000, "沙箱 echo 不应超过 30s");
}

#[test]
fn run_command_工作区内写文件成功() {
    let f = Fixture::new();
    let ex = f.executor();
    let target = f.ws.path().join("out.txt");
    let cmd = format!("echo sandboxed > {}", target.to_string_lossy());
    let (_, _, exit_code, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call("run_command", serde_json::json!({"command": cmd})),
    ));
    assert_eq!(exit_code, Some(0));
    assert_eq!(fs::read_to_string(&target).unwrap().trim(), "sandboxed");
}

#[test]
fn run_command_越界写命令violation加blocked8020() {
    let f = Fixture::new();
    let outside = tempfile::tempdir().expect("tempdir outside");
    let ex = f.executor();
    let target = outside.path().join("pwn.txt");
    let cmd = format!("touch {}", target.to_string_lossy());
    let (code, msg) = blocked_code(ex.execute(
        PermissionMode::Ask,
        &call("run_command", serde_json::json!({"command": cmd})),
    ));
    assert_eq!(code, 8020);
    assert!(msg.contains("pwn.txt"), "拒绝信息应含命令目标: {msg}");
    assert!(f.sink.has_code(8020), "violation 应记录 8020");
    assert!(!target.exists(), "越界目标不应被创建（预检先行阻断）");
}

#[test]
fn run_command_注入执行器仍执行() {
    let f = Fixture::new();
    // D32 起 launcher 无探测/降级概念（原 from_probe 注入位保留为默认构造对照）
    let mut cfg = ToolsConfig::new(f.ws.path());
    cfg.policy = Some(ToolPolicy::default());
    cfg.launcher = Some(SandboxLauncher::new());
    let ex = PipelineExecutor::new(Arc::new(cfg));
    let (summary, _, exit_code, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call(
            "run_command",
            serde_json::json!({"command": "echo injected-ok"}),
        ),
    ));
    assert_eq!(exit_code, Some(0), "注入执行器仍应执行: {summary}");
    assert!(summary.contains("injected-ok"));
}

#[test]
fn run_command_非零退出码回传() {
    let f = Fixture::new();
    let ex = f.executor();
    let (summary, _, exit_code, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call("run_command", serde_json::json!({"command": "false"})),
    ));
    assert_eq!(exit_code, Some(1));
    assert!(summary.contains("[exit_code=1]"));
}

// ---------------------------------------------------------------------------
// gate 集成（check 路径）
// ---------------------------------------------------------------------------

#[test]
fn gate_ask档run_command需确认_预览含命令原文() {
    let f = Fixture::new();
    let ex = f.executor();
    // 2026-11-24 只读分类器接入：echo 归只读档全档放行，改用写语义样本
    match ex.check(
        PermissionMode::Ask,
        &call(
            "run_command",
            serde_json::json!({"command": "touch confirm-me.tmp"}),
        ),
    ) {
        CheckOutcome::NeedConfirm {
            reason,
            preview,
            options,
            ..
        } => {
            assert!(!reason.is_empty());
            assert_eq!(preview.kind, "command");
            assert_eq!(preview.content, "touch confirm-me.tmp");
            // ask 档任意命令：once/session（无 permanent——非 full-auto 首确认场景）
            assert!(options.contains(&"once".to_string()));
            assert!(options.contains(&"session".to_string()));
            assert!(!options.contains(&"permanent".to_string()));
        }
        other => panic!("ask 档 run_command 应需确认: {other:?}"),
    }
}

#[test]
fn gate_fullauto任意命令直接放行() {
    let f = Fixture::new();
    let ex = f.executor();
    // D32 矩阵修订：full-auto 任意命令 ✅（原「首确认可记忆」随矩阵放行消亡；
    // 词法围栏=precheck_write_targets/PathPolicy）
    match ex.check(
        PermissionMode::FullAuto,
        &call(
            "run_command",
            serde_json::json!({"command": "python3 gen.py"}),
        ),
    ) {
        CheckOutcome::Allow { .. } => {}
        other => panic!("full-auto 任意命令应直接放行: {other:?}"),
    }
}

#[test]
fn gate_只读工具三档全放行matrix() {
    let f = Fixture::new();
    let ex = f.executor();
    for mode in [
        PermissionMode::Ask,
        PermissionMode::AutoEdit,
        PermissionMode::FullAuto,
    ] {
        match ex.check(mode, &call("read_file", serde_json::json!({"path": "a"}))) {
            CheckOutcome::Allow { source } => assert_eq!(source, "matrix"),
            other => panic!("{mode:?} 只读应放行: {other:?}"),
        }
    }
}

#[test]
fn gate_write_file_ask确认且预览为diff() {
    let f = Fixture::new();
    let ex = f.executor();
    match ex.check(
        PermissionMode::Ask,
        &call(
            "write_file",
            serde_json::json!({"path": "a.txt", "content": "hello"}),
        ),
    ) {
        CheckOutcome::NeedConfirm { preview, .. } => {
            assert_eq!(preview.kind, "diff");
            assert!(preview.content.contains("a.txt"));
            assert!(preview.content.contains("hello"));
        }
        other => panic!("ask 档写文件应确认: {other:?}"),
    }
}

#[test]
fn gate_权限点缺失拒绝8002() {
    let f = Fixture::new();
    let mut cfg = ToolsConfig::new(f.ws.path());
    cfg.policy = Some(ToolPolicy::default());
    cfg.permission_points.clear(); // 无 run_command 权限点 → 工具隐藏语义
    let ex = PipelineExecutor::new(Arc::new(cfg));
    match ex.check(
        PermissionMode::Ask,
        &call("run_command", serde_json::json!({"command": "echo x"})),
    ) {
        CheckOutcome::Deny { code, .. } => assert_eq!(code, 8002),
        other => panic!("{other:?}"),
    }
}

// ---------------------------------------------------------------------------
// record_grant（三级记忆）
// ---------------------------------------------------------------------------

#[test]
fn record_grant_session级记忆后同调用放行() {
    let f = Fixture::new();
    let ex = f.executor();
    // 2026-11-24 只读分类器接入：echo 归只读档全档放行，改用写语义样本
    let c = call(
        "run_command",
        serde_json::json!({"command": "touch grant-me.tmp"}),
    );
    // ask 档：先确认
    assert!(matches!(
        ex.check(PermissionMode::Ask, &c),
        CheckOutcome::NeedConfirm { .. }
    ));
    // 审批通过（session）→ 落记忆
    ex.record_grant(PermissionMode::Ask, &c, GrantScope::Session)
        .expect("session 授权应可落库");
    // 同调用再 check → Allow{source=memory}
    match ex.check(PermissionMode::Ask, &c) {
        CheckOutcome::Allow { source } => {
            assert!(source.contains("memory"), "source={source}");
            assert!(source.contains("session"));
        }
        other => panic!("记忆命中应放行: {other:?}"),
    }
    // 不同命令不命中
    let other_call = call(
        "run_command",
        serde_json::json!({"command": "touch other.tmp"}),
    );
    assert!(matches!(
        ex.check(PermissionMode::Ask, &other_call),
        CheckOutcome::NeedConfirm { .. }
    ));
}

#[test]
fn record_grant_高危命令永久记忆拒绝() {
    let f = Fixture::new();
    let ex = f.executor();
    // rm -rf 系统路径命中危险规则库 → permanent 拒绝（D13-A5）
    let danger = call(
        "run_command",
        serde_json::json!({"command": "rm -rf /etc/old"}),
    );
    let err = ex
        .record_grant(PermissionMode::FullAuto, &danger, GrantScope::Permanent)
        .unwrap_err();
    assert!(err.contains("永久"), "{err}");
    // 永不全自动工具（git_push）permanent 由 GrantStore 硬名单拒绝
    let push = call("git_push", serde_json::json!({"remote": "origin"}));
    assert!(ex
        .record_grant(PermissionMode::Ask, &push, GrantScope::Permanent)
        .is_err());
    // session 级不受影响
    assert!(ex
        .record_grant(PermissionMode::Ask, &push, GrantScope::Session)
        .is_ok());
}

// ---------------------------------------------------------------------------
// memory_save（W1 写入路径）
// ---------------------------------------------------------------------------

#[test]
fn memory_save_十类直通公共层与四类回落() {
    let data = tempfile::tempdir().expect("memory data dir");
    let engine = Arc::new(
        bbrt_memory::MemoryEngine::open(data.path(), Arc::new(bbrt_memory::SystemClock)).unwrap(),
    );
    let mut cfg = ToolsConfig::new(fixture_workspace());
    cfg.policy = Some(ToolPolicy::default());
    cfg.memory = Some(engine);
    let ex = PipelineExecutor::new(Arc::new(cfg));
    // ① 十类直通：偏好 → USER.md 一行 + journal 落盘
    let (summary, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call(
            "memory_save",
            serde_json::json!({"title": "先结论后细节", "type": "偏好", "body": "汇报先给结论"}),
        ),
    ));
    assert!(summary.contains("[偏好]"), "{summary}");
    let global_dir = data.path().join("agent").join("memory").join("global");
    let view = fs::read_to_string(global_dir.join("USER.md")).unwrap();
    assert!(view.contains("[偏好] 先结论后细节"), "{view}");
    assert!(global_dir.join("journal.jsonl").exists(), "journal 应生成");
    // ② 四类兼容：user → 引擎路由公共层（画像回落，不再落用户级文件族）
    let (summary, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call(
            "memory_save",
            serde_json::json!({"title": "后端为主", "type": "user", "body": "主语言 Go"}),
        ),
    ));
    assert!(
        summary.contains("画像"),
        "user 类应回落公共层画像：{summary}"
    );
    let view = fs::read_to_string(global_dir.join("USER.md")).unwrap();
    assert!(view.contains("[画像] 后端为主"), "{view}");
    // ③ 非法 type 拒绝（8002）
    let (code, _) = blocked_code(ex.execute(
        PermissionMode::Ask,
        &call(
            "memory_save",
            serde_json::json!({"title": "t", "type": "hacker", "body": "b"}),
        ),
    ));
    assert_eq!(code, 8002);
    // ④ D37：status 手工写入拒绝（项目进度台账唯一写入方=会话结束自动合并）
    let (code, msg) = blocked_code(ex.execute(
        PermissionMode::Ask,
        &call(
            "memory_save",
            serde_json::json!({"title": "项目进度台账", "type": "status", "body": "## 已做\n- x"}),
        ),
    ));
    assert_eq!(code, 8002);
    assert!(msg.contains("项目进度台账"), "拒绝文案应说明台账：{msg}");
}

/// 独立工作区（memory 测试不依赖主夹具的 tempdir 生命周期）
fn fixture_workspace() -> PathBuf {
    std::env::temp_dir().join(format!(
        "bbc-tools-mem-ws-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

#[test]
fn memory_save_未装配引擎拒绝() {
    let f = Fixture::new(); // cfg.memory = None
    let ex = f.executor();
    let (code, msg) = blocked_code(ex.execute(
        PermissionMode::Ask,
        &call(
            "memory_save",
            serde_json::json!({"title": "t", "body": "b"}),
        ),
    ));
    assert_eq!(code, 8002);
    assert!(msg.contains("未装配"));
}

/// D23/M2：memory_forget（更正第一步）与 memory_read（项目正文拉取+touch）
#[test]
fn memory_forget移除清单与memory_read项目正文() {
    let data = tempfile::tempdir().expect("memory data dir");
    let proj = tempfile::tempdir().expect("proj ws");
    let engine = Arc::new(
        bbrt_memory::MemoryEngine::open(data.path(), Arc::new(bbrt_memory::SystemClock)).unwrap(),
    );
    let mut cfg = ToolsConfig::new(proj.path().to_path_buf());
    cfg.policy = Some(ToolPolicy::default());
    cfg.memory = Some(engine.clone());
    cfg.session_workspaces = Some(ws_registry(proj.path()));
    let ex = PipelineExecutor::new(Arc::new(cfg));

    // 项目会话写一条项目知识（sess-a 已注册工作区）
    ok_of(ex.execute(
        PermissionMode::Ask,
        &call_in(
            "memory_save",
            serde_json::json!({"title": "端口约定", "type": "project", "body": "开发服务固定走 8090"}),
            "sess-a",
        ),
    ));
    // ① memory_read：正文按需拉取（slug=标题 slug 化）
    let (summary, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call_in(
            "memory_read",
            serde_json::json!({"name": "端口约定"}),
            "sess-a",
        ),
    ));
    assert!(summary.contains("8090"), "{summary}");
    // ② 日常会话 memory_read → 8002 引导（公共层已全文注入）
    let (code, msg) = blocked_code(ex.execute(
        PermissionMode::Ask,
        &call_in(
            "memory_read",
            serde_json::json!({"name": "x"}),
            "sess-daily",
        ),
    ));
    assert_eq!(code, 8002);
    assert!(msg.contains("USER.md"), "{msg}");
    // ③ memory_forget：画像改名两步链
    ok_of(ex.execute(
        PermissionMode::Ask,
        &call_in(
            "memory_save",
            serde_json::json!({"title": "用户叫小红", "type": "画像", "body": ""}),
            "sess-a",
        ),
    ));
    let (summary, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call_in(
            "memory_forget",
            serde_json::json!({"type": "画像", "contains": "小红"}),
            "sess-a",
        ),
    ));
    assert!(summary.contains("已移除 1 条"), "{summary}");
    assert!(summary.contains("用户叫小红"), "{summary}");
    let view = fs::read_to_string(data.path().join("agent/memory/global/USER.md")).unwrap();
    assert!(!view.contains("小红"), "更正后视图即净：{view}");
    // ④ 未命中回显
    let (summary, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call_in(
            "memory_forget",
            serde_json::json!({"type": "画像", "contains": "不存在"}),
            "sess-a",
        ),
    ));
    assert!(summary.contains("无匹配"), "{summary}");
    // ⑤ last_used 已被 touch（read 后条目 frontmatter 带 last_used 时间戳）
    ok_of(ex.execute(
        PermissionMode::Ask,
        &call_in(
            "memory_read",
            serde_json::json!({"name": "端口约定"}),
            "sess-a",
        ),
    ));
    let partition = fs::read_dir(data.path().join("agent/memory/projects"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.is_dir())
        .expect("项目分区应存在");
    let md = fs::read_to_string(partition.join("端口约定.md")).unwrap();
    assert!(
        md.contains("last_used: 2"),
        "touch 应写 last_used 时间戳：{md}"
    );
}

// ---------------------------------------------------------------------------
// masking / git / http
// ---------------------------------------------------------------------------

#[test]
fn masking_输出password被打码() {
    let f = Fixture::new();
    let ex = f.executor();
    let (summary, _, exit_code, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call(
            "run_command",
            serde_json::json!({"command": "echo password=hunter2secret"}),
        ),
    ));
    assert_eq!(exit_code, Some(0));
    assert!(summary.contains("password=***"), "summary={summary}");
    assert!(!summary.contains("hunter2secret"), "明文密码不得出现在结果");
}

/// git 专用工具 2026-11-27 整域退役：git 统一经 run_command 通道——只读子命令
/// （shell_readonly PLAIN 表）在 ask 档零审批直执行，输出/退出码与原工具等价。
#[test]
fn run_command_git_只读子命令ask直执行() {
    let f = Fixture::new();
    // 测试准备：真实 git init + 未跟踪文件（不经过被测代码）
    let ok = std::process::Command::new("git")
        .arg("init")
        .arg("--quiet")
        .current_dir(f.ws.path())
        .status()
        .expect("git 可用");
    assert!(ok.success(), "git init 失败");
    fs::write(f.ws.path().join("README.md"), "# t\n").unwrap();
    let ex = f.executor();
    // check：ask 档只读分类 → Allow（零审批，等价原 git_status 工具的 ReadOnly 档）
    match ex.check(
        PermissionMode::Ask,
        &call(
            "run_command",
            serde_json::json!({"command": "git status --porcelain=v1 --branch"}),
        ),
    ) {
        CheckOutcome::Allow { .. } => {}
        other => panic!("git status 应只读自动放行，实际 {other:?}"),
    }
    let (summary, _, exit_code, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call(
            "run_command",
            serde_json::json!({"command": "git status --porcelain=v1 --branch"}),
        ),
    ));
    assert_eq!(exit_code, Some(0), "git 输出: {summary}");
    assert!(
        summary.contains("?? README.md"),
        "porcelain 输出: {summary}"
    );
    assert!(summary.contains("## "), "分支头行: {summary}");
}

#[test]
fn http_fetch_任意主机经沙箱curl执行() {
    let f = Fixture::new();
    let mut cfg = ToolsConfig::new(f.ws.path());
    cfg.policy = Some(ToolPolicy::default());
    let ex = PipelineExecutor::new(Arc::new(cfg));
    // 回环 1 端口无监听：curl exit 7（连接拒绝）——验证无白名单预检、直抵真实执行路径
    let (summary, _, exit_code, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call(
            "http_fetch",
            serde_json::json!({"url": "http://127.0.0.1:1/x"}),
        ),
    ));
    assert_eq!(exit_code, Some(7), "期望 curl 连接拒绝: {summary}");
    assert!(summary.contains("[exit_code=7]"));
}

// ---------------------------------------------------------------------------
// trait 对象兼容（LoopDeps 装配编译期断言）
// ---------------------------------------------------------------------------

#[test]
fn tool_executor_trait对象可装配loopdeps() {
    let f = Fixture::new();
    // Arc<dyn ToolExecutor>：session LoopDeps.tools 字段的精确类型
    let executor: Arc<dyn ToolExecutor> = Arc::new(f.executor());
    // 经 trait 对象调用四个契约方法
    let specs = executor.tool_specs();
    assert!(!specs.is_empty());
    match executor.check(
        PermissionMode::Ask,
        &call("read_file", serde_json::json!({"path": "a"})),
    ) {
        CheckOutcome::Allow { source } => assert_eq!(source, "matrix"),
        other => panic!("{other:?}"),
    }
    let _ = executor.execute(
        PermissionMode::Ask,
        &call("read_file", serde_json::json!({"path": "a"})),
    );
    let c = call("run_command", serde_json::json!({"command": "echo trait"}));
    assert!(executor
        .record_grant(PermissionMode::Ask, &c, GrantScope::Session)
        .is_ok());
    // 完整 LoopDeps 装配（编译期类型断言：tools 字段即 Arc<dyn ToolExecutor>）
    let deps = LoopDeps {
        model: Arc::new(NopModel),
        tools: executor,
        memory: None,
        wal: Arc::new(bbrt_session::NoopEventLog),
        sink: Arc::new(bbrt_session::NullSink),
        hooks: bbrt_session::hooks::HookSys::offline(),
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: Default::default(),
    };
    let _ = &deps;
}

// ---------------------------------------------------------------------------
// 与 bbrt-sec 门控原语的交叉验证（gate 行为锚定，防止依赖语义漂移）
// ---------------------------------------------------------------------------

#[test]
fn gate_原语行为锚定_决策矩阵与记忆() {
    // 直接调用 sec 的 permission_gate 验证我们依赖的语义假设：
    // 1) 只读全档 Allow；2) 白名单前缀 + full-auto Allow；3) 记忆命中 Allow{Memory}
    let rules = bbrt_sec::DangerRuleSet::builtin();
    let memory = GrantStore::new();
    let policy = ToolPolicy::default();
    let whitelist = vec!["cargo test".to_string()];
    let ctx = GateCtx {
        policy: Some(&policy),
        permission_points: &[PERM_RUN_COMMAND, PERM_FULL_AUTO],
        memory: Some(&memory),
        rules: &rules,
        whitelist_prefixes: &whitelist,
        untrusted: false,
    };
    let args = serde_json::json!({"command": "cargo test --lib"});
    let c = ToolCall {
        tool: "run_command",
        args: &args,
    };
    // full-auto + 白名单命令 → Allow（A2 行 3）
    assert!(matches!(
        bbrt_sec::gate::permission_gate(PermissionMode::FullAuto, &c, &ctx),
        Decision::Allow { .. }
    ));
    // ask 档同命令 → Confirm
    assert!(matches!(
        bbrt_sec::gate::permission_gate(PermissionMode::Ask, &c, &ctx),
        Decision::Confirm { .. }
    ));
}

// ---------------------------------------------------------------------------
// 杂项：extra_writable 例外目录（ToolsConfig 契约）
// ---------------------------------------------------------------------------

#[test]
fn write_file_例外可写目录放行() {
    let f = Fixture::new();
    let extra = tempfile::tempdir().expect("extra writable");
    let mut cfg = ToolsConfig::new(f.ws.path());
    cfg.policy = Some(ToolPolicy::default());
    cfg.extra_writable = vec![extra.path().to_path_buf()];
    let ex = PipelineExecutor::new(Arc::new(cfg));
    let target: &Path = &extra.path().join("cache.txt");
    let (_, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call(
            "write_file",
            serde_json::json!({"path": target.to_string_lossy(), "content": "ok"}),
        ),
    ));
    assert_eq!(fs::read_to_string(target).unwrap(), "ok");
}

/// MCP 工具分派（D11 §2.10 dispatch_by_source）：装配空 client → 发现 0 工具、
/// mcp.* 执行走 McpClient 转发分支（未连接 server → 8002 标灰语义）。
#[test]
fn mcp_dispatch_degrades_to_8002() {
    let (client, _) =
        bbrt_mcp::McpClient::connect(&[], bbrt_mcp::no_token(), std::sync::Arc::new(Vec::new));
    let ex = PipelineExecutor::new(ToolsConfig {
        mcp: Some(std::sync::Arc::new(client)),
        ..ToolsConfig::new(std::path::Path::new("."))
    });
    assert!(
        !ex.registry().names().iter().any(|n| n.starts_with("mcp.")),
        "空连接表不应注册 mcp 工具"
    );
    let c = ToolInvocation {
        call_id: "c1".into(),
        name: "mcp.fake.echo".into(),
        args_json: "{}".into(),
        session_id: "s".into(),
        cancel: None,
    };
    match ex.execute(bbrt_sec::gate::PermissionMode::Ask, &c) {
        ToolOutcome::Blocked { code, .. } => assert_eq!(code, 8002),
        other => panic!("未连接 server 的 mcp 调用应 8002 拒绝: {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// D19 按会话路由沙箱（项目隔离 + 日常拒绝 + memory 分级）
// ---------------------------------------------------------------------------

fn call_in(name: &str, args: serde_json::Value, session: &str) -> ToolInvocation {
    ToolInvocation {
        call_id: "c-d19".into(),
        name: name.into(),
        args_json: serde_json::to_string(&args).unwrap(),
        session_id: session.into(),
        cancel: None,
    }
}

/// 会话表装配（sess-a→项目A、sess-daily→日常）
fn ws_registry(a: &Path) -> bbrt_session::SessionWorkspaces {
    let reg = bbrt_session::SessionWorkspaces::new();
    reg.set("sess-a", Some(a.to_path_buf()));
    reg.set("sess-daily", None);
    reg
}

/// A 项目会话写 A 目录自动放行；写 **未登记** 的 B 目录同样弹写审批卡（2026-12-15
/// 二修：不再有「不可批」的路径），未批准时执行层 8020 且不落盘。
#[test]
fn d19_项目会话沙箱根只认本项目() {
    let proj_a = tempfile::tempdir().expect("proj a");
    let proj_b = tempfile::tempdir().expect("proj b");
    let user_ws = tempfile::tempdir().expect("user ws");
    let sink = Arc::new(MemoryViolationSink::new());
    let mut cfg = ToolsConfig::new(proj_a.path()); // 兜底根=A（真实装配=sidecar cwd）
    cfg.policy = Some(ToolPolicy::default());
    cfg.violation_sink = Some(sink.clone());
    // 用户工作空间指向独立 tmp：proj-b 既非当前根、非用户工作空间、也未登记
    cfg.default_workspace = Some(user_ws.path().to_path_buf());
    cfg.session_workspaces = Some(ws_registry(proj_a.path()));
    let ex = PipelineExecutor::new(Arc::new(cfg));

    // A 内写：成功
    let inside = proj_a.path().join("src/main.rs");
    ok_of(ex.execute(
        PermissionMode::Ask,
        &call_in(
            "write_file",
            serde_json::json!({
                "path": inside.to_string_lossy(), "content": "fn main() {}"
            }),
            "sess-a",
        ),
    ));
    assert!(inside.exists(), "A 内写应成功");

    // B 内写：未登记目录也走审批卡（不再硬拒），未批准时执行层 8020 + 不落盘
    let outside = proj_b.path().join("pwn.txt");
    let wb = call_in(
        "write_file",
        serde_json::json!({
            "path": outside.to_string_lossy(), "content": "x"
        }),
        "sess-a",
    );
    assert!(
        matches!(
            ex.check(PermissionMode::AutoEdit, &wb),
            CheckOutcome::NeedConfirm { .. }
        ),
        "未登记目录也应可审批"
    );
    let (code, msg) = blocked_code(ex.execute(PermissionMode::Ask, &wb));
    assert_eq!(code, 8020);
    assert!(!outside.exists(), "未批准不应落盘");
    assert!(
        msg.contains("8020") || msg.contains("越界") || msg.contains("白名单"),
        "{msg}"
    );
}

/// 跨项目写（2026-12-15 用户拍板「别的项目也该能读能改，只是要审批」）：写工作台
/// 已登记项目 → auto-edit 下弹写审批卡（kind=write）；未批准时执行层仍 8020（子
/// 代理/专家直调 execute 同口径）；批准 session 后白名单扩整根。
#[test]
fn 跨项目写_已登记项目走审批_批准后白名单扩根() {
    let sf = StoreFixture::new(); // sess-test=日常会话（工作根=user-ws）
    let proj_b = register_project(&sf.store, sf.f.ws.path(), "proj-b");
    let ex = sf.executor();
    let target = proj_b.join("demo.txt");
    let c = call(
        "write_file",
        serde_json::json!({"path": target.to_string_lossy(), "content": "hi"}),
    );

    // 门控：审批卡（本次=精确目标 / 本会话=整个目录），风险 high
    assert_eq!(ex.risk_of_call(&c), "high", "跨项目写应标红");
    match ex.check(PermissionMode::AutoEdit, &c) {
        CheckOutcome::NeedConfirm {
            preview,
            options,
            reason,
            ..
        } => {
            assert_eq!(preview.kind, "write");
            assert_eq!(options, vec!["once".to_string(), "session".to_string()]);
            assert!(reason.contains("proj-b"), "{reason}");
        }
        other => panic!("期望 NeedConfirm，实际 {other:?}"),
    }

    // 未批准：执行层 8020 + 不落盘
    let (code, msg) = blocked_code(ex.execute(PermissionMode::AutoEdit, &c));
    assert_eq!(code, 8020, "{msg}");
    assert!(!target.exists(), "未批准不应落盘");

    // 批准 session：整根可写（同根另一文件也不再弹卡）
    ex.record_grant(PermissionMode::AutoEdit, &c, GrantScope::Session)
        .unwrap();
    ok_of(ex.execute(PermissionMode::AutoEdit, &c));
    assert_eq!(fs::read_to_string(&target).unwrap(), "hi");
    let other_file = proj_b.join("other.txt");
    let c2 = call(
        "write_file",
        serde_json::json!({"path": other_file.to_string_lossy(), "content": "y"}),
    );
    assert!(
        matches!(
            ex.check(PermissionMode::AutoEdit, &c2),
            CheckOutcome::Allow { .. }
        ),
        "session 授权应覆盖整根，不再弹卡"
    );
    ok_of(ex.execute(PermissionMode::AutoEdit, &c2));
    assert_eq!(fs::read_to_string(&other_file).unwrap(), "y");
}

/// 日常会话（无目录）：2026-11-12 ZCode 式口径修订——workspace 类工具挂
/// 默认用户工作区（cfg.default_workspace 注入 tmp 免写真实 HOME）：区内可用、
/// 越界仍 8020 双拦（原「整体拒绝」废除）。
#[test]
fn d19_日常会话默认用户工作区可用且越界仍拒() {
    let ws = tempfile::tempdir().expect("ws");
    let daily = tempfile::tempdir().expect("daily");
    let sink = Arc::new(MemoryViolationSink::new());
    let mut cfg = ToolsConfig::new(ws.path());
    cfg.policy = Some(ToolPolicy::default());
    cfg.violation_sink = Some(sink.clone());
    cfg.session_workspaces = Some(ws_registry(ws.path()));
    cfg.default_workspace = Some(daily.path().to_path_buf());
    let ex = PipelineExecutor::new(Arc::new(cfg));

    // 区内写 + 读：应成功（沙箱根=默认用户工作区）
    let inside = daily.path().join("note.md");
    ok_of(ex.execute(
        PermissionMode::Ask,
        &call_in(
            "write_file",
            serde_json::json!({
                "path": inside.to_string_lossy(), "content": "hi daily"
            }),
            "sess-daily",
        ),
    ));
    assert!(inside.exists(), "默认工作区内写应成功");

    // 区内命令：cwd=默认工作区（产物落区内验证）
    ok_of(ex.execute(
        PermissionMode::Ask,
        &call_in(
            "run_command",
            serde_json::json!({"command": "touch cwd-probe.txt"}),
            "sess-daily",
        ),
    ));
    assert!(
        daily.path().join("cwd-probe.txt").exists(),
        "命令 cwd 应=默认用户工作区"
    );

    // 越界（兜底根外）：8020 + 不落盘 + violation
    let outside = ws.path().join("escape.txt");
    let (code, msg) = blocked_code(ex.execute(
        PermissionMode::Ask,
        &call_in(
            "write_file",
            serde_json::json!({
                "path": outside.to_string_lossy(), "content": "x"
            }),
            "sess-daily",
        ),
    ));
    assert_eq!(code, 8020, "越界应 8020");
    assert!(!outside.exists(), "越界路径不应被写入");
    assert!(
        msg.contains("8020") || msg.contains("越界") || msg.contains("白名单"),
        "{msg}"
    );
    assert!(sink.has_code(8020), "violation 应记录越界拦截");
}

/// memory_save 分级：项目会话 project 类落项目分区、user 类落用户级；
/// 日常会话一律用户级。
#[test]
fn d19_memory_save按会话作用域分级() {
    let data = tempfile::tempdir().expect("memory data");
    let proj = tempfile::tempdir().expect("proj");
    let engine = Arc::new(
        bbrt_memory::MemoryEngine::open(data.path(), Arc::new(bbrt_memory::SystemClock)).unwrap(),
    );
    let mut cfg = ToolsConfig::new(proj.path());
    cfg.policy = Some(ToolPolicy::default());
    cfg.memory = Some(engine.clone());
    cfg.session_workspaces = Some(ws_registry(proj.path()));
    let ex = PipelineExecutor::new(Arc::new(cfg));

    // 项目会话：project 类 → 项目分区
    ok_of(ex.execute(
        PermissionMode::Ask,
        &call_in(
            "memory_save",
            serde_json::json!({
                "title": "构建端口 8090", "type": "project", "body": "服务端口固定 8090"
            }),
            "sess-a",
        ),
    ));
    // 项目会话：user 类 → 用户级
    ok_of(ex.execute(
        PermissionMode::Ask,
        &call_in(
            "memory_save",
            serde_json::json!({
                "title": "偏好中文", "type": "user", "body": "回答用中文"
            }),
            "sess-a",
        ),
    ));
    // 日常会话：project 类回落用户级
    ok_of(ex.execute(
        PermissionMode::Ask,
        &call_in(
            "memory_save",
            serde_json::json!({
                "title": "临时事实", "type": "project", "body": "日常会话记录的事实"
            }),
            "sess-daily",
        ),
    ));

    let proj_titles: Vec<String> = engine
        .list_scoped(Some(proj.path()))
        .iter()
        .map(|m| m.title.clone())
        .collect();
    assert_eq!(
        proj_titles,
        ["构建端口 8090"],
        "项目分区应只有 project 类条目"
    );
    let mut user_titles: Vec<String> = engine
        .list_scoped(None)
        .iter()
        .map(|m| m.title.clone())
        .collect();
    user_titles.sort();
    assert_eq!(
        user_titles,
        ["临时事实：日常会话记录的事实", "偏好中文：回答用中文"],
        "公共层=user 类与日常回落的 project 类（D23：文本=标题：首行，均画像档）"
    );
}

/// 2026-12-02 记录闭环：项目进度台账由模型按增量维护——合并护栏（加法/去重/
/// todo→done 对账）复用引擎 `merge_status`；日常会话无工作目录拒绝；全空增量拒绝。
#[test]
fn progress_update_台账增量合并与日常会话拒绝() {
    let data = tempfile::tempdir().expect("memory data");
    let proj = tempfile::tempdir().expect("proj");
    let engine = Arc::new(
        bbrt_memory::MemoryEngine::open(data.path(), Arc::new(bbrt_memory::SystemClock)).unwrap(),
    );
    let mut cfg = ToolsConfig::new(proj.path());
    cfg.policy = Some(ToolPolicy::default());
    cfg.memory = Some(engine.clone());
    cfg.session_workspaces = Some(ws_registry(proj.path()));
    let ex = PipelineExecutor::new(Arc::new(cfg));

    // 首批增量 → 台账建立（三段各一条）
    let (summary, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call_in(
            "progress_update",
            serde_json::json!({
                "done": ["12-02 D41: 台账工具落地，测试全绿"],
                "todo": ["真机验收两会话脚本"],
                "decisions": ["台账按五段，不做周视图"]
            }),
            "sess-a",
        ),
    ));
    assert!(summary.contains("新增 3 条"), "{summary}");
    let body = engine.status_body(proj.path()).expect("台账正文");
    for needle in [
        "12-02 D41: 台账工具落地，测试全绿",
        "- [ ] 真机验收两会话脚本",
        "台账按五段，不做周视图",
    ] {
        assert!(body.contains(needle), "台账缺 {needle}:\n{body}");
    }

    // 去重：重复提交零新增 → 无变化（不空转重写）
    let (summary, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call_in(
            "progress_update",
            serde_json::json!({"done": ["12-02 D41: 台账工具落地，测试全绿"]}),
            "sess-a",
        ),
    ));
    assert!(summary.contains("无变化"), "{summary}");

    // todo→done 对账：匹配的 done 到达，待办自动关闭
    let (summary, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call_in(
            "progress_update",
            serde_json::json!({"done": ["真机验收两会话脚本"]}),
            "sess-a",
        ),
    ));
    assert!(summary.contains("对账完成 1 项"), "{summary}");
    let body = engine.status_body(proj.path()).unwrap();
    assert!(
        !body.contains("- [ ] 真机验收两会话脚本"),
        "待办应对账移除:\n{body}"
    );

    // 日常会话：无工作目录 → 8002 引导
    let (code, msg) = blocked_code(ex.execute(
        PermissionMode::Ask,
        &call_in(
            "progress_update",
            serde_json::json!({"todo": ["x"]}),
            "sess-daily",
        ),
    ));
    assert_eq!(code, 8002);
    assert!(msg.contains("项目会话"), "{msg}");

    // 全空增量 → 8002
    let (code, _) = blocked_code(ex.execute(
        PermissionMode::Ask,
        &call_in("progress_update", serde_json::json!({}), "sess-a"),
    ));
    assert_eq!(code, 8002);
}

/// 2026-12-02 用户拍板：密码/密钥等凭证允许落盘进记忆（D15 §4 拒写作废）；
/// `name` 参数=按名更新既有条目（补充记忆不产生重复），未命中报错不新建。
#[test]
fn memory_save_凭证可写与按名更新() {
    let data = tempfile::tempdir().expect("memory data");
    let proj = tempfile::tempdir().expect("proj");
    let engine = Arc::new(
        bbrt_memory::MemoryEngine::open(data.path(), Arc::new(bbrt_memory::SystemClock)).unwrap(),
    );
    let mut cfg = ToolsConfig::new(proj.path());
    cfg.policy = Some(ToolPolicy::default());
    cfg.memory = Some(engine.clone());
    cfg.session_workspaces = Some(ws_registry(proj.path()));
    let ex = PipelineExecutor::new(Arc::new(cfg));

    let pem = "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBg..\n-----END PRIVATE KEY-----";
    ok_of(ex.execute(
        PermissionMode::Ask,
        &call_in(
            "memory_save",
            serde_json::json!({"title": "测试机登录", "type": "reference",
                               "body": "测试机 10.0.0.5：root / Abc@123，ssh 22"}),
            "sess-a",
        ),
    ));
    ok_of(ex.execute(
        PermissionMode::Ask,
        &call_in(
            "memory_save",
            serde_json::json!({"title": "签名私钥", "type": "project", "body": pem}),
            "sess-a",
        ),
    ));

    // 按名更新：标题不同也更新原条目（文件名不变）
    let (summary, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call_in(
            "memory_save",
            serde_json::json!({"title": "测试机登录方式", "type": "reference",
                               "body": "测试机 10.0.0.5：root / NewPass!", "name": "测试机登录"}),
            "sess-a",
        ),
    ));
    assert!(summary.contains("更新"), "{summary}");

    // 未命中 → 8002 且不新建
    let (code, msg) = blocked_code(ex.execute(
        PermissionMode::Ask,
        &call_in(
            "memory_save",
            serde_json::json!({"title": "x", "type": "project", "body": "y", "name": "没有这条"}),
            "sess-a",
        ),
    ));
    assert_eq!(code, 8002);
    assert!(msg.contains("条目不存在"), "{msg}");

    let items = engine.list_scoped(Some(proj.path()));
    assert_eq!(items.len(), 2, "按名更新不新增条目：{items:?}");
    assert_eq!(
        engine
            .read_scoped_entry(Some(proj.path()), "测试机登录")
            .unwrap(),
        "测试机 10.0.0.5：root / NewPass!",
        "凭证正文原样落盘"
    );
    assert_eq!(
        engine
            .read_scoped_entry(Some(proj.path()), "签名私钥")
            .unwrap(),
        pem,
        "私钥正文原样落盘"
    );
}

/// run_command 的 cwd 同样受会话沙箱根约束（A 会话 cd B → 8020）。
#[test]
fn d19_项目会话cwd越界8020() {
    let proj_a = tempfile::tempdir().expect("a");
    let proj_b = tempfile::tempdir().expect("b");
    let mut cfg = ToolsConfig::new(proj_a.path());
    cfg.policy = Some(ToolPolicy::default());
    cfg.session_workspaces = Some(ws_registry(proj_a.path()));
    let ex = PipelineExecutor::new(Arc::new(cfg));
    let (code, msg) = blocked_code(ex.execute(
        PermissionMode::Ask,
        &call_in(
            "run_command",
            serde_json::json!({
                "command": "echo x > escape.txt",
                "cwd": proj_b.path().join("sub").to_string_lossy()
            }),
            "sess-a",
        ),
    ));
    assert_eq!(code, 8020);
    assert!(msg.contains("cwd"), "应指明 cwd 越界: {msg}");
}

// ---------------------------------------------------------------------------
// AGENTS.md 白名单装配（缺口修复 2026-11-24：v0.1 通道恒空从未接上）
// ---------------------------------------------------------------------------

/// 项目会话 AGENTS.md `bbc-whitelist` 块生效：cargo test 命中白名单档
/// （risk=low、ask 确认卡 reason=白名单通道）；复合形态仍被守卫拦回任意命令档；
/// 未登记会话不误命中
#[test]
fn agents_md_whitelist_resolves_per_session_workspace() {
    let proj = tempfile::tempdir().expect("proj");
    let daily = tempfile::tempdir().expect("daily");
    fs::write(
        proj.path().join("AGENTS.md"),
        "# 项目约定\n\n```bbc-whitelist\ncargo test\ngo build ./...\n```\n",
    )
    .expect("写 AGENTS.md");
    let mut cfg = ToolsConfig::new(proj.path());
    cfg.policy = Some(ToolPolicy::default());
    let reg = bbrt_session::SessionWorkspaces::new();
    reg.set("sess-a", Some(proj.path().to_path_buf()));
    reg.set("sess-daily", None);
    cfg.session_workspaces = Some(reg);
    cfg.default_workspace = Some(daily.path().to_path_buf()); // 隔离真实 HOME
    let ex = PipelineExecutor::new(Arc::new(cfg));

    // ① 项目会话：白名单命中 → WhitelistCommand（risk=low）
    let c = call_in(
        "run_command",
        serde_json::json!({"command": "cargo test --lib"}),
        "sess-a",
    );
    assert_eq!(ex.risk_of_call(&c), "low", "白名单命中应为 low");
    // ask 档确认卡走白名单通道（区别于任意命令文案）
    match ex.check(PermissionMode::Ask, &c) {
        CheckOutcome::NeedConfirm { reason, .. } => {
            assert!(reason.contains("白名单"), "应走白名单通道: {reason}")
        }
        other => panic!("ask 档白名单命令应确认: {other:?}"),
    }
    // ② 复合形态守卫：前缀命中但 && 落任意命令档（risk=medium）
    let compound = call_in(
        "run_command",
        serde_json::json!({"command": "cargo test && ls /"}),
        "sess-a",
    );
    assert_eq!(
        ex.risk_of_call(&compound),
        "medium",
        "复合形态应守卫回任意命令"
    );
    // ③ 只读命令不依赖白名单（P1 分类器优先）：ls 仍 low
    let ls = call_in(
        "run_command",
        serde_json::json!({"command": "ls -la"}),
        "sess-a",
    );
    assert_eq!(ex.risk_of_call(&ls), "low", "只读分类器应先行");
    // ④ 日常会话无 AGENTS.md：cargo test 不误命中（任意命令档）
    let daily_call = call_in(
        "run_command",
        serde_json::json!({"command": "cargo test --lib"}),
        "sess-daily",
    );
    assert_eq!(
        ex.risk_of_call(&daily_call),
        "medium",
        "日常会话不应命中项目白名单"
    );
}

/// AGENTS.md 编辑后（mtime 变化）会话内即时生效：新增条目马上命中
#[test]
fn agents_md_whitelist_reloads_on_change() {
    let proj = tempfile::tempdir().expect("proj");
    fs::write(
        proj.path().join("AGENTS.md"),
        "```bbc-whitelist\ncargo test\n```\n",
    )
    .expect("初版");
    let mut cfg = ToolsConfig::new(proj.path());
    cfg.policy = Some(ToolPolicy::default());
    let reg = bbrt_session::SessionWorkspaces::new();
    reg.set("sess-a", Some(proj.path().to_path_buf()));
    cfg.session_workspaces = Some(reg);
    let ex = PipelineExecutor::new(Arc::new(cfg));
    let go = call_in(
        "run_command",
        serde_json::json!({"command": "go vet ./..."}),
        "sess-a",
    );
    assert_eq!(ex.risk_of_call(&go), "medium", "未声明前不应命中");
    // mtime 粒度秒级——确保 mtime 变化再重写（有的文件系统 mtime 精度 1s）
    std::thread::sleep(std::time::Duration::from_millis(1100));
    fs::write(
        proj.path().join("AGENTS.md"),
        "```bbc-whitelist\ncargo test\ngo vet\n```\n",
    )
    .expect("追加 go vet");
    assert_eq!(ex.risk_of_call(&go), "low", "编辑 AGENTS.md 后应即时生效");
}

// ---------------------------------------------------------------------------
// 任务感知工作台：list_projects / use_project / session_search
// ---------------------------------------------------------------------------

/// 工作台夹具：执行器 + Runtime 本地库 + 会话工作区表（库的临时目录保活到测试结束；
/// 日常会话 sess-test 已登记）
struct StoreFixture {
    f: Fixture,
    #[allow(dead_code)] // 保留库目录存活
    dir: tempfile::TempDir,
    store: Arc<Mutex<bbrt_store::Store>>,
}

impl StoreFixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("store dir");
        let store = Arc::new(Mutex::new(
            bbrt_store::Store::open(&dir.path().join("runtime.sqlite3")).expect("store"),
        ));
        let reg = bbrt_session::SessionWorkspaces::new();
        reg.set("sess-test", None);
        let f = Fixture::build(Some(Arc::clone(&store)), Some(reg));
        Self { f, dir, store }
    }

    fn executor(&self) -> PipelineExecutor {
        self.f.executor()
    }

    /// 日常会话的默认用户工作区（Fixture::build 指到 tempdir）
    fn user_ws(&self) -> PathBuf {
        self.f.ws.path().join("user-ws")
    }
}

/// 落一行未绑定项目的会话
fn seed_session(store: &Arc<Mutex<bbrt_store::Store>>, id: &str, form: &str) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    store
        .lock()
        .unwrap()
        .insert_session(&bbrt_store::SessionRow {
            id: id.into(),
            workspace_id: None,
            title: format!("会话{id}"),
            form: form.into(),
            mode: "ask".into(),
            model_override: None,
            status: "idle".into(),
            share_enabled: false,
            created_at: now,
            updated_at: now,
            ended_at: None,
            summary: None,
            conv_id: None,
        })
        .unwrap();
}

/// 在 `root` 下建目录并登记为工作台项目，返回真实路径
fn register_project(store: &Arc<Mutex<bbrt_store::Store>>, root: &Path, name: &str) -> PathBuf {
    fs::create_dir_all(root.join(name)).unwrap();
    let real = fs::canonicalize(root.join(name)).unwrap();
    store
        .lock()
        .unwrap()
        .upsert_workspace(&bbrt_store::Workspace {
            id: format!("ws-{name}"),
            path: real.to_string_lossy().into_owned(),
            name: name.into(),
            is_repo: false,
            trusted: true,
            extra_dirs: None,
            last_opened_at: 1_000,
            created_at: 1_000,
        })
        .unwrap();
    real
}

/// 往会话追加一条文本事件，返回事件 id
fn append_event(store: &Arc<Mutex<bbrt_store::Store>>, sid: &str, kind: &str, text: &str) -> i64 {
    let payload = serde_json::json!({ "text": text }).to_string();
    let s = store.lock().unwrap();
    let seq = s.next_event_seq(sid).unwrap();
    s.append_event(sid, seq, kind, &payload).unwrap();
    s.events_after(sid, seq - 1, 1).unwrap().remove(0).id
}

/// 未装配本地库（单测/嵌入式）：三工具降级不阻断
#[test]
fn 工作台工具_未装配降级() {
    let f = Fixture::new();
    let ex = f.executor();
    let (summary, _, exit_code, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call("list_projects", serde_json::json!({})),
    ));
    assert_eq!(exit_code, Some(1));
    assert!(summary.contains("not assembled"), "{summary}");
    let (_, _, exit_code, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call("use_project", serde_json::json!({"path": "/x"})),
    ));
    assert_eq!(exit_code, Some(1));
    let (_, _, exit_code, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call("session_search", serde_json::json!({"query": "登录超时"})),
    ));
    assert_eq!(exit_code, Some(1));
}

/// list_projects 经管线执行：登记项目逐项可见；只读工具三档全放行
#[test]
fn list_projects_管线执行与只读放行() {
    let sf = StoreFixture::new();
    let proj = register_project(&sf.store, sf.f.ws.path(), "proj-a");
    let ex = sf.executor();
    for mode in [
        PermissionMode::Ask,
        PermissionMode::AutoEdit,
        PermissionMode::FullAuto,
    ] {
        match ex.check(mode, &call("list_projects", serde_json::json!({}))) {
            CheckOutcome::Allow { .. } => {}
            other => panic!("{other:?}"),
        }
    }
    let (summary, _, exit_code, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call("list_projects", serde_json::json!({})),
    ));
    assert_eq!(exit_code, None);
    assert!(
        summary.contains(&format!("proj-a — {} (not a git repo;", proj.display())),
        "{summary}"
    );
}

/// use_project 采纳后（2026-12-15 A+ 用户拍板）：相对路径基准跟着走（解析到项目目录），
/// 但**写域不跟着走**——写采纳根仍需审批（弹卡 → 未批准 8020 → 批准后写入）。
#[test]
fn use_project_采纳后相对路径落项目目录但写仍需审批() {
    let sf = StoreFixture::new();
    seed_session(&sf.store, "sess-test", "workbench");
    let proj = register_project(&sf.store, sf.f.ws.path(), "proj-a");
    let ex = sf.executor();
    let path = proj.to_string_lossy().into_owned();

    let (summary, _, _, _) = ok_of(ex.execute(
        PermissionMode::Ask,
        &call("use_project", serde_json::json!({"path": path})),
    ));
    assert!(summary.contains("switched to project"), "{summary}");

    // 相对路径以采纳根为基准 → 弹写审批卡（写域仍是用户工作空间）
    let w = call(
        "write_file",
        serde_json::json!({"path": "notes.txt", "content": "hello\n"}),
    );
    match ex.check(PermissionMode::AutoEdit, &w) {
        CheckOutcome::NeedConfirm {
            preview,
            options,
            ..
        } => {
            assert_eq!(preview.kind, "write");
            assert!(
                preview.content.ends_with("proj-a/notes.txt"),
                "相对路径应落到采纳根: {}",
                preview.content
            );
            assert_eq!(
                options,
                vec!["once".to_string(), "session".to_string()],
                "已登记项目可会话级授权"
            );
        }
        other => panic!("采纳根写应弹审批卡，实际 {other:?}"),
    }
    // 未批准：8020 且不落盘
    let (code, _) = blocked_code(ex.execute(PermissionMode::Ask, &w));
    assert_eq!(code, 8020);
    assert!(!proj.join("notes.txt").exists(), "未批准不应落盘");

    // 批准 session → 写域扩到该根 → 写入成功
    ex.record_grant(PermissionMode::Ask, &w, GrantScope::Session)
        .unwrap();
    ok_of(ex.execute(PermissionMode::Ask, &w));
    assert_eq!(
        fs::read_to_string(proj.join("notes.txt")).unwrap(),
        "hello\n"
    );

    // 切回：相对路径回用户工作空间（写域本来就在那）
    ok_of(ex.execute(
        PermissionMode::Ask,
        &call("use_project", serde_json::json!({})),
    ));
    ok_of(ex.execute(
        PermissionMode::Ask,
        &call(
            "write_file",
            serde_json::json!({"path": "back.txt", "content": "b\n"}),
        ),
    ));
    assert_eq!(
        fs::read_to_string(sf.user_ws().join("back.txt")).unwrap(),
        "b\n"
    );
}

/// 范围校验经管线：聊天唤起会话（embedded）与项目会话均拒绝 8006，登记表不变
#[test]
fn use_project_聊天会话与项目会话拒绝() {
    let sf = StoreFixture::new();
    seed_session(&sf.store, "sess-test", "embedded");
    seed_session(&sf.store, "sess-proj", "workbench");
    let proj = register_project(&sf.store, sf.f.ws.path(), "proj-a");
    let path = proj.to_string_lossy().into_owned();
    {
        let s = sf.store.lock().unwrap();
        let wid = s.get_workspace_by_path(&path).unwrap().unwrap().id;
        s.set_session_workspace("sess-proj", Some(&wid)).unwrap();
    }
    let ex = sf.executor();

    let (code, msg) = blocked_code(ex.execute(
        PermissionMode::Ask,
        &call("use_project", serde_json::json!({"path": path})),
    ));
    assert_eq!(code, 8006);
    assert!(msg.contains("chat-invoked"), "{msg}");

    // 未登记路径：8002 且列出可用项目
    seed_session(&sf.store, "sess-task", "workbench");
    let (code, msg) = blocked_code(ex.execute(
        PermissionMode::Ask,
        &call_in(
            "use_project",
            serde_json::json!({"path": "/not/registered"}),
            "sess-task",
        ),
    ));
    assert_eq!(code, 8002);
    assert!(msg.contains(&path), "{msg}");
}

/// session_search 经管线：搜索命中其他会话并带命中点上下文，默认排除当前会话；
/// 通读与翻页按参数组合推断，显式指定会话不受排除限制；只读工具三档全放行
#[test]
fn session_search_管线搜索翻页通读() {
    let sf = StoreFixture::new();
    seed_session(&sf.store, "sess-old", "workbench");
    seed_session(&sf.store, "sess-test", "workbench");
    let hit = append_event(&sf.store, "sess-old", "user.text", "登录页的超时时间太短了");
    append_event(
        &sf.store,
        "sess-old",
        "assistant.done",
        "已把登录页的超时改成 30 秒",
    );
    append_event(
        &sf.store,
        "sess-test",
        "user.text",
        "当前会话也提到登录页的超时",
    );
    let ex = sf.executor();

    for mode in [
        PermissionMode::Ask,
        PermissionMode::AutoEdit,
        PermissionMode::FullAuto,
    ] {
        let c = call(
            "session_search",
            serde_json::json!({"query": "登录页的超时"}),
        );
        match ex.check(mode, &c) {
            CheckOutcome::Allow { .. } => {}
            other => panic!("{other:?}"),
        }
    }
    let run = |args: serde_json::Value| -> serde_json::Value {
        let (summary, _, exit_code, _) =
            ok_of(ex.execute(PermissionMode::Ask, &call("session_search", args)));
        assert_eq!(exit_code, None, "{summary}");
        serde_json::from_str(&summary).expect("结果应为 JSON")
    };

    // 搜索：当前会话虽命中但被排除
    let v = run(serde_json::json!({"query": "登录页的超时", "limit": 5}));
    assert_eq!(v["mode"], "discover");
    let results = v["results"].as_array().unwrap();
    assert_eq!(results.len(), 1, "{v}");
    assert_eq!(results[0]["session_id"], "sess-old");
    let snippet = results[0]["snippet"].as_str().unwrap();
    assert!(snippet.contains(">>>登录页的超时<<<"), "{snippet}");
    let window = results[0]["window"].as_array().unwrap();
    assert_eq!(window[0]["anchor"], serde_json::json!(true));
    assert_eq!(window[1]["text"], "已把登录页的超时改成 30 秒");

    // 通读：显式指定的会话不受排除限制
    let v = run(serde_json::json!({"session_id": "sess-test"}));
    assert_eq!(v["mode"], "read");
    assert_eq!(v["event_count"], 1);

    // 翻页：锚点前无内容、后有一条
    let v = run(serde_json::json!({"session_id": "sess-old", "around_event_id": hit}));
    assert_eq!(v["mode"], "scroll");
    assert_eq!(v["events_before"], 0);
    assert_eq!(v["events_after"], 1);
}

// ---------------------------------------------------------------------------
// 读审批化（2026-11-26）：工作区外读需审批 / 敏感红卡 / full-auto 放行 / 附件自动授权
// ---------------------------------------------------------------------------

/// 带会话表夹具（sess-daily=日常会话 → 默认用户工作区=ws/user-ws；执行层
/// session_env 注入读授权句柄）
fn read_approval_fixture() -> (Fixture, PipelineExecutor, tempfile::TempDir) {
    let ws = tempfile::tempdir().expect("ws");
    let reg = {
        let r = bbrt_session::SessionWorkspaces::new();
        r.set("sess-a", Some(ws.path().to_path_buf()));
        r.set("sess-daily", None);
        r
    };
    let f = Fixture::build(None, Some(reg));
    let ex = f.executor();
    (f, ex, ws)
}

#[test]
fn 读审批_ask档工作区外弹卡_批准once后放行且票据一次性() {
    let (_f, ex, ws) = read_approval_fixture();
    let outside = tempfile::tempdir().expect("outside");
    let f = outside.path().join("note.txt");
    fs::write(&f, "secret-ish").unwrap();

    // check：门控矩阵放行（ReadOnly）后追加读判定 → 弹卡
    let c = call_in(
        "read_file",
        serde_json::json!({"path": f.to_string_lossy()}),
        "sess-daily",
    );
    match ex.check(PermissionMode::Ask, &c) {
        CheckOutcome::NeedConfirm {
            reason,
            preview,
            options,
            ..
        } => {
            assert!(reason.contains("工作区外"), "{reason}");
            assert_eq!(preview.kind, "read");
            assert_eq!(preview.content, {
                bbrt_sec::sandbox::path::read_realpath(&f)
                    .to_string_lossy()
                    .into_owned()
            });
            assert_eq!(options, vec!["once".to_string(), "session".to_string()]);
        }
        other => panic!("期望 NeedConfirm，实际 {other:?}"),
    }
    // 执行层无票据：拒绝
    let (code, msg) = blocked_code(ex.execute(PermissionMode::Ask, &c));
    assert_eq!(code, bbrt_sec::errors::CODE_SANDBOX_DENIED, "{msg}");
    // 审批通过（once）→ 放行
    ex.record_grant(PermissionMode::Ask, &c, GrantScope::Once)
        .unwrap();
    let (summary, ..) = ok_of(ex.execute(PermissionMode::Ask, &c));
    assert!(summary.contains("secret-ish"), "{summary}");
    // once 票据已消费 → 再读拒绝
    blocked_code(ex.execute(PermissionMode::Ask, &c));
    let _ = ws;
}

#[test]
fn 凭据读审批_本会话同文件只问一次_换命令形态也免_不同文件仍问() {
    let (_f, ex, ws) = read_approval_fixture();
    let cred = ws.path().join(".git-credentials");
    fs::write(&cred, "https://u:p@github.com").unwrap();

    // 1) 首次：凭据读取 → 弹卡，且给「本会话」
    let c1 = call_in(
        "run_command",
        serde_json::json!({"command": format!("cat {}", cred.display())}),
        "sess-a",
    );
    match ex.check(PermissionMode::AutoEdit, &c1) {
        CheckOutcome::NeedConfirm { options, .. } => {
            assert!(options.contains(&"session".to_string()), "{options:?}");
            assert!(!options.contains(&"permanent".to_string()), "{options:?}");
        }
        other => panic!("首次应弹卡，实际 {other:?}"),
    }

    // 2) 批准「本会话」→ 记忆键=凭据文件本身
    ex.record_grant(PermissionMode::AutoEdit, &c1, GrantScope::Session)
        .unwrap();

    // 3) 换命令形态读同一文件：不再弹卡
    let c2 = call_in(
        "run_command",
        serde_json::json!({"command": format!("head -1 {}", cred.display())}),
        "sess-a",
    );
    assert!(
        matches!(
            ex.check(PermissionMode::AutoEdit, &c2),
            CheckOutcome::Allow { .. }
        ),
        "同一凭据文件的另一命令形态应命中会话记忆"
    );

    // 4) 同目录另一个凭据文件：仍要问（记忆按文件而非目录）
    let other = ws.path().join(".env");
    fs::write(&other, "TOKEN=x").unwrap();
    let c3 = call_in(
        "run_command",
        serde_json::json!({"command": format!("cat {}", other.display())}),
        "sess-a",
    );
    let got = ex.check(PermissionMode::AutoEdit, &c3);
    assert!(
        matches!(got, CheckOutcome::NeedConfirm { .. }),
        "不同凭据文件不连带放行，实际 {got:?}"
    );
}

#[test]
fn 读审批_敏感文件红卡_风险标high_session只放本文件() {
    let (_f, ex, _ws) = read_approval_fixture();
    let outside = tempfile::tempdir().expect("outside");
    let secret = outside.path().join("id_rsa_test");
    fs::write(&secret, "PRIVATE KEY").unwrap();
    let c = call_in(
        "read_file",
        serde_json::json!({"path": secret.to_string_lossy()}),
        "sess-daily",
    );
    assert_eq!(ex.risk_of_call(&c), "high", "敏感读应标 high（红卡）");
    match ex.check(PermissionMode::Ask, &c) {
        CheckOutcome::NeedConfirm {
            preview, options, ..
        } => {
            assert_eq!(preview.kind, "read-sensitive");
            // 2026-12-21：敏感读也给「本会话」，但只放**同一文件**（不绽开目录）
            assert_eq!(options, vec!["once".to_string(), "session".to_string()]);
        }
        other => panic!("期望 NeedConfirm，实际 {other:?}"),
    }
    // 敏感文件的「会话」授权只记精确文件（record_grant 内 sensitive→sensitive_files）：
    // 同目录另一敏感文件不得连带放行
    let secret2 = outside.path().join(".env.local");
    fs::write(&secret2, "PASSWORD=x").unwrap();
    let c2 = call_in(
        "read_file",
        serde_json::json!({"path": secret2.to_string_lossy()}),
        "sess-daily",
    );
    ex.record_grant(PermissionMode::Ask, &c, GrantScope::Session)
        .unwrap();
    let (s, ..) = ok_of(ex.execute(PermissionMode::Ask, &c));
    assert!(!s.is_empty());
    blocked_code(ex.execute(PermissionMode::Ask, &c2));
    // 目录树授权对敏感文件无效：先给 note 的 session 授权，敏感文件仍拦
    let note = outside.path().join("note.txt");
    fs::write(&note, "x").unwrap();
    let cn = call_in(
        "read_file",
        serde_json::json!({"path": note.to_string_lossy()}),
        "sess-daily",
    );
    ex.record_grant(PermissionMode::Ask, &cn, GrantScope::Session)
        .unwrap();
    blocked_code(ex.execute(PermissionMode::Ask, &c2));
}

#[test]
fn 读审批_fullauto工作区外自动放行_session档目录树放行() {
    let (_f, ex, _ws) = read_approval_fixture();
    let outside = tempfile::tempdir().expect("outside");
    let f1 = outside.path().join("a.txt");
    let f2 = outside.path().join("b.txt");
    fs::write(&f1, "AAA").unwrap();
    fs::write(&f2, "BBB").unwrap();
    let c1 = call_in(
        "read_file",
        serde_json::json!({"path": f1.to_string_lossy()}),
        "sess-daily",
    );
    // full-auto：check 直接放行、execute 不需要票据
    assert!(matches!(
        ex.check(PermissionMode::FullAuto, &c1),
        CheckOutcome::Allow { .. }
    ));
    ok_of(ex.execute(PermissionMode::FullAuto, &c1));
    // ask 档弹卡批准「本会话」（目录树）→ 同目录其它文件免再批
    let c2 = call_in(
        "read_file",
        serde_json::json!({"path": f2.to_string_lossy()}),
        "sess-daily",
    );
    assert!(matches!(
        ex.check(PermissionMode::Ask, &c2),
        CheckOutcome::NeedConfirm { .. }
    ));
    ex.record_grant(PermissionMode::Ask, &c2, GrantScope::Session)
        .unwrap();
    let (s2, ..) = ok_of(ex.execute(PermissionMode::Ask, &c2));
    assert!(s2.contains("BBB"), "{s2}");
    let (s1, ..) = ok_of(ex.execute(PermissionMode::Ask, &c1));
    assert!(s1.contains("AAA"), "{s1}");
}

#[test]
fn 读审批_附件自动授权_用户亲自给的敏感文件也放行() {
    let (_f, ex, _ws) = read_approval_fixture();
    let outside = tempfile::tempdir().expect("outside");
    let plain = outside.path().join("report.pdf");
    let secret = outside.path().join(".env.local");
    fs::write(&plain, "PDF").unwrap();
    fs::write(&secret, "PASSWORD=x").unwrap();
    let atts = vec![
        bbrt_context::AttachmentRef {
            path: plain.to_string_lossy().into_owned(),
            kind: bbrt_context::AttachmentKind::File,
            name: "report.pdf".into(),
            size: 3,
            mime: None,
        },
        bbrt_context::AttachmentRef {
            path: secret.to_string_lossy().into_owned(),
            kind: bbrt_context::AttachmentKind::File,
            name: ".env.local".into(),
            size: 10,
            mime: None,
        },
    ];
    ex.register_attachments("sess-daily", &atts);
    let cp = call_in(
        "read_file",
        serde_json::json!({"path": plain.to_string_lossy()}),
        "sess-daily",
    );
    let cs = call_in(
        "read_file",
        serde_json::json!({"path": secret.to_string_lossy()}),
        "sess-daily",
    );
    // 附带文件（含敏感）ask 档直接放行——用户亲自给的
    assert!(matches!(
        ex.check(PermissionMode::Ask, &cp),
        CheckOutcome::Allow { .. }
    ));
    assert!(matches!(
        ex.check(PermissionMode::Ask, &cs),
        CheckOutcome::Allow { .. }
    ));
    ok_of(ex.execute(PermissionMode::Ask, &cs));
    ok_of(ex.execute(PermissionMode::Ask, &cp));
    // 未附带的工作区外文件照旧弹卡
    let other = outside.path().join("other.txt");
    fs::write(&other, "x").unwrap();
    let co = call_in(
        "read_file",
        serde_json::json!({"path": other.to_string_lossy()}),
        "sess-daily",
    );
    assert!(matches!(
        ex.check(PermissionMode::Ask, &co),
        CheckOutcome::NeedConfirm { .. }
    ));
}

#[test]
fn 读审批_波浪号路径展开后正确判定() {
    let (_f, ex, _ws) = read_approval_fixture();
    // ~/ 不存在的工作区外路径：ask 弹卡（read_realpath 尽力解析不 panic）
    let c = call_in(
        "read_file",
        serde_json::json!({"path": "~/bbc-nonexistent-probe.txt"}),
        "sess-daily",
    );
    assert!(matches!(
        ex.check(PermissionMode::Ask, &c),
        CheckOutcome::NeedConfirm { .. }
    ));
}

// ---------------------------------------------------------------------------
// 恒可信读区（2026-12-04 用户拍板）：用户工作空间 ∪ 工作台已登记项目，与会话
// 当前工作根无关；未登记目录照旧弹卡；敏感清单不变；读根不进写白名单
// ---------------------------------------------------------------------------

/// 可信读区夹具：Runtime 本地库（登记项目 proj-a）+ 会话工作区表——
/// sess-daily=日常会话（根=用户工作空间 user-ws）、sess-proj=项目会话（根=proj-a）；
/// outside=未登记目录
struct TrustedReadFixture {
    f: Fixture,
    ex: PipelineExecutor,
    /// 库目录与项目根的父目录（保活到测试结束）
    #[allow(dead_code)]
    keep: (tempfile::TempDir, tempfile::TempDir),
    store: Arc<Mutex<bbrt_store::Store>>,
    proj: PathBuf,
    outside: tempfile::TempDir,
}

impl TrustedReadFixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("store dir");
        let store = Arc::new(Mutex::new(
            bbrt_store::Store::open(&dir.path().join("runtime.sqlite3")).expect("store"),
        ));
        let proj_root = tempfile::tempdir().expect("proj root");
        let proj = register_project(&store, proj_root.path(), "proj-a");
        let reg = bbrt_session::SessionWorkspaces::new();
        reg.set("sess-daily", None);
        reg.set("sess-proj", Some(proj.clone()));
        let f = Fixture::build(Some(Arc::clone(&store)), Some(reg));
        let ex = f.executor();
        Self {
            f,
            ex,
            keep: (dir, proj_root),
            store,
            proj,
            outside: tempfile::tempdir().expect("outside"),
        }
    }

    /// 用户工作空间（Fixture::build 指到 tempdir 下；首用建目录——读根按
    /// canonicalize 比对，目录须真实存在）
    fn user_ws(&self) -> PathBuf {
        let p = self.f.ws.path().join("user-ws");
        fs::create_dir_all(&p).unwrap();
        p
    }
}

fn read_call(sid: &str, path: &Path) -> ToolInvocation {
    call_in(
        "read_file",
        serde_json::json!({"path": path.to_string_lossy()}),
        sid,
    )
}

/// 行 1：用户工作空间恒在可信读区——项目会话读它 ask 档不弹卡；但读根不进写
/// 白名单，项目会话写它走审批（2026-12-15）——未批准的 execute 仍 8020
#[test]
fn 可信读区_项目会话读用户工作空间免审批_写未批准仍拒() {
    let tf = TrustedReadFixture::new();
    let user_ws = tf.user_ws();
    let brief = user_ws.join("brief.md");
    fs::write(&brief, "需求说明").unwrap();

    let c = read_call("sess-proj", &brief);
    assert!(matches!(
        tf.ex.check(PermissionMode::Ask, &c),
        CheckOutcome::Allow { .. }
    ));
    let (summary, ..) = ok_of(tf.ex.execute(PermissionMode::Ask, &c));
    assert!(summary.contains("需求说明"), "{summary}");

    // 写不放开：项目会话往用户工作空间写 → 未批准时执行层 8020
    let w = call_in(
        "write_file",
        serde_json::json!({"path": user_ws.join("x.txt").to_string_lossy(), "content": "x"}),
        "sess-proj",
    );
    let (code, _) = blocked_code(tf.ex.execute(PermissionMode::Ask, &w));
    assert_eq!(code, 8020);
    assert!(!user_ws.join("x.txt").exists());
}

/// 行 2：已登记项目恒在可信读区——任务会话未采纳也能读（五个读工具同一入口）；
/// 敏感清单对读根同样生效（ask 红卡仅本次、full-auto 放行）；未登记目录照旧弹卡
#[test]
fn 可信读区_任务会话读已登记项目免审批_敏感ask红卡_fullauto放行_未登记仍弹卡() {
    let tf = TrustedReadFixture::new();
    let src = tf.proj.join("main.rs");
    fs::write(&src, "fn main() {}").unwrap();
    let secret = tf.proj.join(".env");
    fs::write(&secret, "TOKEN=x").unwrap();

    // 任务会话（根=用户工作空间）读项目文件：ask 档直接放行
    let c = read_call("sess-daily", &src);
    assert!(matches!(
        tf.ex.check(PermissionMode::Ask, &c),
        CheckOutcome::Allow { .. }
    ));
    let (summary, ..) = ok_of(tf.ex.execute(PermissionMode::Ask, &c));
    assert!(summary.contains("fn main()"), "{summary}");
    // glob_files 同一授权入口
    let g = call_in(
        "glob_files",
        serde_json::json!({"path": tf.proj.to_string_lossy(), "pattern": "**/*.rs"}),
        "sess-daily",
    );
    assert!(matches!(
        tf.ex.check(PermissionMode::Ask, &g),
        CheckOutcome::Allow { .. }
    ));
    ok_of(tf.ex.execute(PermissionMode::Ask, &g));

    // 读根内的敏感文件：ask 红卡仅本次；full-auto 放行（2026-12-25 拍板）
    let cs = read_call("sess-daily", &secret);
    assert_eq!(tf.ex.risk_of_call(&cs), "high");
    match tf.ex.check(PermissionMode::Ask, &cs) {
        CheckOutcome::NeedConfirm {
            preview, options, ..
        } => {
            assert_eq!(preview.kind, "read-sensitive");
            // 2026-12-21：本会话同一文件不再问（once + session）
            assert_eq!(options, vec!["once".to_string(), "session".to_string()]);
        }
        other => panic!("Ask 期望 NeedConfirm，实际 {other:?}"),
    }
    assert!(matches!(
        tf.ex.check(PermissionMode::FullAuto, &cs),
        CheckOutcome::Allow { .. }
    ));
    let (summary, ..) = ok_of(tf.ex.execute(PermissionMode::FullAuto, &cs));
    assert!(summary.contains("TOKEN=x"), "{summary}");

    // 未登记目录：照旧弹卡、执行层拦截
    let stray = tf.outside.path().join("note.txt");
    fs::write(&stray, "x").unwrap();
    let co = read_call("sess-daily", &stray);
    match tf.ex.check(PermissionMode::Ask, &co) {
        CheckOutcome::NeedConfirm { reason, .. } => {
            assert!(reason.contains("已登记项目"), "{reason}");
        }
        other => panic!("期望 NeedConfirm，实际 {other:?}"),
    }
    let (code, _) = blocked_code(tf.ex.execute(PermissionMode::Ask, &co));
    assert_eq!(code, bbrt_sec::errors::CODE_SANDBOX_DENIED);
}

/// 登记表每次取新鲜值：新登记的项目立即可读、移除登记后回到弹卡；A 项目会话读
/// B 项目同样免审批（跨项目读）
#[test]
fn 可信读区_登记变更即时生效_跨项目读免审批() {
    let tf = TrustedReadFixture::new();
    let doc = tf.outside.path().join("doc.md");
    fs::write(&doc, "B 项目文档").unwrap();
    // 登记前：界外
    assert!(matches!(
        tf.ex
            .check(PermissionMode::Ask, &read_call("sess-daily", &doc)),
        CheckOutcome::NeedConfirm { .. }
    ));
    // 登记为 proj-b：任务会话与 A 项目会话都免审批
    let real = fs::canonicalize(tf.outside.path()).unwrap();
    let id = "ws-proj-b";
    tf.store
        .lock()
        .unwrap()
        .upsert_workspace(&bbrt_store::Workspace {
            id: id.into(),
            path: real.to_string_lossy().into_owned(),
            name: "proj-b".into(),
            is_repo: false,
            trusted: true,
            extra_dirs: None,
            last_opened_at: 2_000,
            created_at: 2_000,
        })
        .unwrap();
    for sid in ["sess-daily", "sess-proj"] {
        assert!(
            matches!(
                tf.ex.check(PermissionMode::Ask, &read_call(sid, &doc)),
                CheckOutcome::Allow { .. }
            ),
            "{sid}"
        );
    }
    let (summary, ..) = ok_of(
        tf.ex
            .execute(PermissionMode::Ask, &read_call("sess-proj", &doc)),
    );
    assert!(summary.contains("B 项目文档"), "{summary}");
    // 移除登记：回到界外
    assert!(tf.store.lock().unwrap().remove_workspace(id).unwrap());
    assert!(matches!(
        tf.ex
            .check(PermissionMode::Ask, &read_call("sess-proj", &doc)),
        CheckOutcome::NeedConfirm { .. }
    ));
}

/// agent 自己的记忆目录在可信读区（2026-12-08 用户拍板）：记忆以文件为载体、正文要
/// 按文件读——用户级文件与项目分区经 read_file 读取 ask 档不弹卡；用户数据目录其余
/// 部分照旧弹卡；读根不进写白名单——write_file 写记忆目录仍 8020（写记忆走
/// memory_save / progress_update）
#[test]
fn 可信读区_记忆目录免审批_数据目录其余仍弹卡_写仍被拒() {
    let data = tempfile::tempdir().expect("data dir");
    let memory = Arc::new(
        bbrt_memory::MemoryEngine::open(data.path(), Arc::new(bbrt_memory::SystemClock))
            .expect("memory"),
    );
    let root = memory.memory_root().to_path_buf();
    let user_md = root.join("global").join("USER.md");
    let project_note = root.join("projects").join("p-demo").join("progress.md");
    fs::create_dir_all(project_note.parent().unwrap()).unwrap();
    fs::write(&project_note, "台账：待办两项").unwrap();
    // 记忆目录的同级文件（用户数据目录其余部分）：不在可信读区
    let other = data.path().join("agent").join("other.txt");
    fs::write(&other, "x").unwrap();

    let ws = tempfile::tempdir().expect("ws");
    let reg = bbrt_session::SessionWorkspaces::new();
    reg.set("sess-daily", None);
    let mut cfg = ToolsConfig::new(ws.path());
    cfg.policy = Some(ToolPolicy::default());
    cfg.default_workspace = Some(ws.path().join("user-ws"));
    cfg.session_workspaces = Some(reg);
    cfg.memory = Some(Arc::clone(&memory));
    let ex = PipelineExecutor::new(Arc::new(cfg));

    // 用户级记忆与项目分区：ask 档直接放行
    for path in [&user_md, &project_note] {
        assert!(
            matches!(
                ex.check(PermissionMode::Ask, &read_call("sess-daily", path)),
                CheckOutcome::Allow { .. }
            ),
            "{}",
            path.display()
        );
    }
    let (summary, ..) =
        ok_of(ex.execute(PermissionMode::Ask, &read_call("sess-daily", &project_note)));
    assert!(summary.contains("台账：待办两项"), "{summary}");

    // 记忆目录之外：照旧弹卡
    assert!(matches!(
        ex.check(PermissionMode::Ask, &read_call("sess-daily", &other)),
        CheckOutcome::NeedConfirm { .. }
    ));

    // 读根不进写白名单
    let w = call_in(
        "write_file",
        serde_json::json!({
            "path": project_note.to_string_lossy(),
            "content": "direct write\n",
        }),
        "sess-daily",
    );
    let (code, _) = blocked_code(ex.execute(PermissionMode::Ask, &w));
    assert_eq!(code, 8020);
    assert_eq!(fs::read_to_string(&project_note).unwrap(), "台账：待办两项");
}

// ---------------------------------------------------------------------------
// vision_analyze（2026-12-02）：转述路径看图——会话模型跟随 / region 裁剪 /
// 读审批复用 / 模型客户端注入（假 ChatClient 捕获请求断言 wire 形态）
// ---------------------------------------------------------------------------

/// 假视觉模型：捕获请求 + 固定回复（fail=true 时返回 400 模拟模型不支持图片）
struct FakeVisionModel {
    requests: Arc<Mutex<Vec<bbrt_aigw::ChatRequest>>>,
    reply: String,
    fail: bool,
}

impl bbrt_aigw::ChatClient for FakeVisionModel {
    fn chat(
        &self,
        req: &bbrt_aigw::ChatRequest,
    ) -> Result<
        Box<dyn Iterator<Item = Result<bbrt_aigw::StreamEvent, bbrt_aigw::AigwError>> + Send>,
        bbrt_aigw::AigwError,
    > {
        self.requests.lock().unwrap().push(req.clone());
        if self.fail {
            return Err(bbrt_aigw::AigwError::Rejected(
                bbrt_aigw::ClassifiedError::http(bbrt_aigw::ErrorKind::BadRequest, 400)
                    .with_message("image input not supported"),
            ));
        }
        Ok(Box::new(
            vec![
                Ok(bbrt_aigw::StreamEvent::TextDelta {
                    text: self.reply.clone(),
                }),
                Ok(bbrt_aigw::StreamEvent::Done {
                    finish: bbrt_aigw::FinishReason::Stop,
                    usage: bbrt_aigw::Usage::default(),
                    model: None,
                }),
            ]
            .into_iter(),
        ))
    }
}

/// vision 夹具：工作区 + 会话表（sess-daily=日常→ws/user-ws）+ 假模型注入
struct VisionFixture {
    #[allow(dead_code)] // 保留目录存活
    ws: tempfile::TempDir,
    ex: PipelineExecutor,
    requests: Arc<Mutex<Vec<bbrt_aigw::ChatRequest>>>,
}

impl VisionFixture {
    fn new(reply: &str) -> Self {
        Self::build(reply, false)
    }

    fn build(reply: &str, fail: bool) -> Self {
        let ws = tempfile::tempdir().expect("ws");
        let reg = {
            let r = bbrt_session::SessionWorkspaces::new();
            r.set("sess-daily", None);
            r
        };
        let requests = Arc::new(Mutex::new(Vec::new()));
        let mut cfg = ToolsConfig::new(ws.path());
        cfg.policy = Some(ToolPolicy::default());
        cfg.default_workspace = Some(ws.path().join("user-ws"));
        cfg.session_workspaces = Some(reg);
        cfg.model = Some(Arc::new(FakeVisionModel {
            requests: Arc::clone(&requests),
            reply: reply.into(),
            fail,
        }));
        Self {
            ws,
            ex: PipelineExecutor::new(Arc::new(cfg)),
            requests,
        }
    }

    fn captured(&self) -> Vec<bbrt_aigw::ChatRequest> {
        self.requests.lock().unwrap().clone()
    }
}

fn vision_call(path: &Path, question: &str, region: Option<[i64; 4]>) -> ToolInvocation {
    let mut args = serde_json::json!({
        "path": path.to_string_lossy(),
        "question": question,
    });
    if let Some(r) = region {
        args["region"] = serde_json::json!(r);
    }
    call_in("vision_analyze", args, "sess-daily")
}

/// 夹具 PNG（父目录不存在则创建）
fn write_test_png(dir: &Path, name: &str, w: u32, h: u32) -> PathBuf {
    fs::create_dir_all(dir).unwrap();
    let img = image::RgbImage::from_fn(w, h, |x, _| image::Rgb([(x % 256) as u8, 200, 100]));
    let p = dir.join(name);
    img.save_with_format(&p, image::ImageFormat::Png).unwrap();
    p
}

/// 解码 data URL 里的图片，返回 (宽, 高)
fn data_url_dims(url: &str) -> (u32, u32) {
    use base64::Engine;
    let b64 = url.split_once("base64,").expect("data url").1;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .unwrap();
    let img = image::load_from_memory(&bytes).unwrap();
    (img.width(), img.height())
}

/// happy path：转述回流 + 请求 wire 形态（单条多模态 user 消息/会话模型跟随）+
/// region 字节同步（发出的图就是裁剪区——参考项目 payload 不同步回归）
#[test]
fn vision_analyze_转述回流_请求带图与会话模型跟随_region字节同步() {
    let f = VisionFixture::new("A red square on white background.");
    let png = write_test_png(&f.ws.path().join("user-ws"), "shot.png", 320, 200);

    // 会话模型登记（生产路径每轮 turn 开始由 loop_runner 推送；测试直推）
    f.ex.set_session_model("sess-daily", "p:9:glm-4.5v");
    let c = vision_call(&png, "什么颜色？", Some([10, 20, 110, 70]));
    assert!(
        matches!(
            f.ex.check(PermissionMode::Ask, &c),
            CheckOutcome::Allow { .. }
        ),
        "工作区内只读读图应免审批"
    );
    let (summary, truncated, exit_code, _) = ok_of(f.ex.execute(PermissionMode::Ask, &c));
    assert_eq!(exit_code, None);
    assert!(!truncated);
    assert!(summary.contains("Image analysis"), "{summary}");
    assert!(summary.contains("A red square"), "{summary}");
    assert!(summary.contains("shot.png"), "{summary}");

    let reqs = f.captured();
    assert_eq!(reqs.len(), 1);
    let req = &reqs[0];
    // 会话模型跟随：请求 model=登记值
    assert_eq!(req.model, "p:9:glm-4.5v");
    // 单条多模态 user 消息：文本段=主模型指令原样（2026-12-04 提示词由主模型定，
    // harness 不加固定前后缀）、图像段 data URL、无工具、显式关思考
    assert_eq!(req.messages.len(), 1);
    assert_eq!(req.messages[0].role, "user");
    assert!(req.tools.is_empty());
    // 此前 None=字段不上 wire=上游默认开思考（同 12-02 压缩摘要的坑）；意图是
    // Off，翻成哪家的参数由 bbrt-aigw 的画像负责
    assert_eq!(req.thinking, bbrt_aigw::ThinkingIntent::Off);
    let bbrt_aigw::MessageContent::Parts(parts) = &req.messages[0].content else {
        panic!("应为 Parts: {:?}", req.messages[0].content);
    };
    assert_eq!(parts.len(), 2);
    assert!(
        matches!(
            &parts[0],
            bbrt_aigw::ContentPart::Text { text } if text == "什么颜色？"
        ),
        "指令应原样下发、不加前后缀: {parts:?}"
    );
    let url = match &parts[1] {
        bbrt_aigw::ContentPart::ImageUrl { image_url } => &image_url.url,
        other => panic!("第二段应为图像: {other:?}"),
    };
    assert!(url.starts_with("data:image/jpeg;base64,"));
    // region [10,20,110,70] 对 320×200：发出去的就是 100×50 裁剪区
    assert_eq!(data_url_dims(url), (100, 50));
}

/// 未登记会话回默认档（与主循环缺省口径一致）；无 region 读全图（小图不缩放）
#[test]
fn vision_analyze_未登记会话回默认档_无region读全图() {
    let f = VisionFixture::new("full image description");
    let png = write_test_png(&f.ws.path().join("user-ws"), "small.png", 64, 32);
    let c = vision_call(&png, "describe", None);
    let (summary, ..) = ok_of(f.ex.execute(PermissionMode::Ask, &c));
    assert!(summary.contains("full image description"), "{summary}");
    assert!(summary.contains("small.png"), "{summary}");
    let reqs = f.captured();
    assert_eq!(reqs[0].model, bbrt_session::DEFAULT_MODEL_REF);
    let bbrt_aigw::MessageContent::Parts(parts) = &reqs[0].messages[0].content else {
        panic!("应为 Parts");
    };
    let url = match &parts[1] {
        bbrt_aigw::ContentPart::ImageUrl { image_url } => &image_url.url,
        other => panic!("{other:?}"),
    };
    assert_eq!(data_url_dims(url), (64, 32), "小图不放大不缩放");
}

/// question 留空 → 回落全量描述兜底文案（主模型没写指令时的缺省；非空指令
/// 原样下发的断言见 happy path）
#[test]
fn vision_analyze_空问题回落全量描述() {
    let f = VisionFixture::new("full image description");
    let png = write_test_png(&f.ws.path().join("user-ws"), "blank-q.png", 64, 32);
    let c = vision_call(&png, "  ", None);
    let (summary, ..) = ok_of(f.ex.execute(PermissionMode::Ask, &c));
    assert!(summary.contains("full image description"), "{summary}");
    let reqs = f.captured();
    let bbrt_aigw::MessageContent::Parts(parts) = &reqs[0].messages[0].content else {
        panic!("应为 Parts");
    };
    assert!(
        matches!(
            &parts[0],
            bbrt_aigw::ContentPart::Text { text }
                if text.contains("transcribe ALL visible text verbatim")
        ),
        "空问题应回落全量描述: {parts:?}"
    );
}

/// 越界 region：显式报错带实际尺寸（模型可自愈），不 clamp、不发起模型调用
#[test]
fn vision_analyze_region越界报错带实际尺寸() {
    let f = VisionFixture::new("never called");
    let png = write_test_png(&f.ws.path().join("user-ws"), "shot.png", 320, 200);
    let c = vision_call(&png, "x", Some([0, 0, 999, 999]));
    let (code, msg) = blocked_code(f.ex.execute(PermissionMode::Ask, &c));
    assert_eq!(code, 8002, "{msg}");
    assert!(msg.contains("320x200"), "{msg}");
    assert!(f.captured().is_empty(), "越界不应发起模型调用");
}

/// 非图片/损坏文件：解码失败文案清晰，不发起模型调用
#[test]
fn vision_analyze_非图片解码失败() {
    let f = VisionFixture::new("never");
    let dir = f.ws.path().join("user-ws");
    fs::create_dir_all(&dir).unwrap();
    let p = dir.join("fake.png");
    fs::write(&p, b"not an image").unwrap();
    let c = vision_call(&p, "x", None);
    let (code, msg) = blocked_code(f.ex.execute(PermissionMode::Ask, &c));
    assert_eq!(code, 8002, "{msg}");
    assert!(msg.contains("无法解码图片"), "{msg}");
    assert!(f.captured().is_empty());
}

/// 模型调用失败：错误透传（含上游原文）——常见于当前模型不支持图片输入
#[test]
fn vision_analyze_模型调用失败透传() {
    let f = VisionFixture::build("never", true);
    let png = write_test_png(&f.ws.path().join("user-ws"), "shot.png", 64, 32);
    let c = vision_call(&png, "x", None);
    let (code, msg) = blocked_code(f.ex.execute(PermissionMode::Ask, &c));
    assert_eq!(code, 8002, "{msg}");
    assert!(msg.contains("视觉模型调用失败"), "{msg}");
    assert!(msg.contains("image input not supported"), "{msg}");
}

/// 客户端未装配（旧壳/嵌入式）：明确拒绝不 panic
#[test]
fn vision_analyze_客户端未装配拒绝() {
    let ws = tempfile::tempdir().unwrap();
    let mut cfg = ToolsConfig::new(ws.path());
    cfg.policy = Some(ToolPolicy::default());
    let ex = PipelineExecutor::new(Arc::new(cfg));
    let png = write_test_png(ws.path(), "shot.png", 64, 32);
    let c = call(
        "vision_analyze",
        serde_json::json!({"path": png.to_string_lossy(), "question": "x"}),
    );
    let (code, msg) = blocked_code(ex.execute(PermissionMode::Ask, &c));
    assert_eq!(code, 8002, "{msg}");
    assert!(msg.contains("模型客户端未装配"), "{msg}");
}

/// 工作区外读图：读审批复用（Ask 档弹卡 / full-auto 放行）——inbox 附件经
/// register_attachments 自动放行同 read_file 口径
#[test]
fn vision_analyze_工作区外读弹审批卡_fullauto放行() {
    let f = VisionFixture::new("outside desc");
    let outside = tempfile::tempdir().expect("outside");
    let png = write_test_png(outside.path(), "shot.png", 64, 32);
    let c = vision_call(&png, "x", None);
    assert!(matches!(
        f.ex.check(PermissionMode::Ask, &c),
        CheckOutcome::NeedConfirm { .. }
    ));
    assert!(matches!(
        f.ex.check(PermissionMode::FullAuto, &c),
        CheckOutcome::Allow { .. }
    ));
    // full-auto 直接执行成功
    let (summary, ..) = ok_of(f.ex.execute(PermissionMode::FullAuto, &c));
    assert!(summary.contains("outside desc"), "{summary}");
}

/// 超长描述截断标注（工具结果直接进主对话上下文，防一次看图吃穿预算）
#[test]
fn vision_analyze_超长描述截断标注() {
    let long = "很长的描述。".repeat(1000); // 6000 字符
    let f = VisionFixture::new(&long);
    let png = write_test_png(&f.ws.path().join("user-ws"), "shot.png", 64, 32);
    let c = vision_call(&png, "x", None);
    let (summary, truncated, ..) = ok_of(f.ex.execute(PermissionMode::Ask, &c));
    assert!(truncated);
    assert!(
        summary.chars().count() < long.chars().count(),
        "截断后不应超过上限+头部: {}",
        summary.chars().count()
    );
}

/// 附件自动授权复用：inbox 里的图（用户引用附件预取落盘后登记）免审批直接看
#[test]
fn vision_analyze_附件登记免审批() {
    let f = VisionFixture::new("inbox desc");
    let inbox = f.ws.path().join("user-ws").join("inbox");
    fs::create_dir_all(&inbox).unwrap();
    let png = write_test_png(&inbox, "paste-1.png", 64, 32);
    // 工作区内本就免审批；这里验证登记路径（工作区外场景同 read_file 测试覆盖）
    let atts = vec![bbrt_context::AttachmentRef {
        path: png.to_string_lossy().into_owned(),
        kind: bbrt_context::AttachmentKind::Image,
        name: "paste-1.png".into(),
        size: 100,
        mime: Some("image/png".into()),
    }];
    f.ex.register_attachments("sess-daily", &atts);
    let c = vision_call(&png, "x", None);
    assert!(matches!(
        f.ex.check(PermissionMode::Ask, &c),
        CheckOutcome::Allow { .. }
    ));
    let (summary, ..) = ok_of(f.ex.execute(PermissionMode::Ask, &c));
    assert!(summary.contains("inbox desc"), "{summary}");
}
