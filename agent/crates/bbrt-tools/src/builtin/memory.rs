//! memory_save 工具（D11 §2.4 builtin/memory.rs；D15 §2 主动轨 W1 模型写入路径；
//! D23 §3.6 十类直通路由）。
//!
//! 直通 `bbrt_memory::MemoryEngine`：
//! - type=十类（画像/偏好/风格/习惯/禁止/授权/人际/术语/目标/教训）→ **公共层**
//!   journal+USER.md（单条 ≤80 字、同题去重、目标过期自清）；
//! - type=user/project/feedback/reference → 知识记忆（项目分区/回落公共层，
//!   引擎内路由——user 恒公共层画像、日常会话三类回落，D23 落地修订 A）；
//! - name 参数（2026-12-02）=按名更新既有知识条目（补充记忆不产生重复）；
//! - 2026-12-02 用户拍板：密码/密钥等凭证可写——引擎不再做密钥特征拒写；
//! - journal 落 `memory.saved` 事件由 MemoryEngine 自记（被动轨同源）；
//! - 注册为低风险（只读档全模式自动放行）。

use bbrt_memory::{GlobalType, MemoryType, SaveInput};
use serde_json::{json, Value};

use super::{deny, str_arg, timed, ExecEnv, ExecOutput, ToolBlock};
use crate::registry::{RiskLevel, ToolDef};

/// 工具参数/装配错误码（14 篇：8002）
const CODE_TOOL_ARGS: u32 = 8002;

/// memory_save 实现：type 十类直通公共层；四类走引擎分级路由。
pub(crate) fn save(
    env: &ExecEnv,
    args: &Value,
    session_id: &str,
    ws: Option<&std::path::Path>,
) -> Result<ExecOutput, ToolBlock> {
    let title = str_arg(args, "title")
        .ok_or_else(|| deny(CODE_TOOL_ARGS, "memory_save 缺少 title 参数"))?;
    let body = args
        .get("body")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let type_str = str_arg(args, "type").unwrap_or_else(|| "user".to_string());
    let links = args
        .get("links")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    // 按名更新（2026-12-02）：空白视同未给（走标题同题判定）
    let name = str_arg(args, "name").filter(|n| !n.trim().is_empty());

    let (result, ms) = timed(|| -> Result<ExecOutput, ToolBlock> {
        let engine = env.memory.as_ref().ok_or_else(|| {
            deny(
                CODE_TOOL_ARGS,
                "memory_save 不可用（8002）：MemoryEngine 未装配",
            )
        })?;
        // D23 §3.6：十类 → 公共层直通（title(+body 首行) 拼单条文本）
        if let Some(gtype) = GlobalType::parse(&type_str) {
            let text = bbrt_memory::global_line(&title, &body);
            return match engine.save_global(gtype, &text, session_id) {
                Ok(outcome) => {
                    let verb = if outcome.saved.updated {
                        "更新"
                    } else {
                        "写入"
                    };
                    let budget = engine.global().budget_left();
                    let budget_label = if budget < 0 {
                        "（USER.md 超限待压实）".to_string()
                    } else {
                        format!("（USER.md 余量 {budget} 字）")
                    };
                    Ok(ExecOutput {
                        summary: format!(
                            "公共记忆已{verb}：[{type_str}] {}{budget_label}",
                            outcome.saved.title
                        ),
                        truncated: false,
                        exit_code: None,
                        duration_ms: 0,
                    })
                }
                Err(e) => Err(deny(CODE_TOOL_ARGS, format!("公共记忆写入被拒：{e}"))),
            };
        }
        let mtype = MemoryType::parse(&type_str).ok_or_else(|| {
            deny(
                CODE_TOOL_ARGS,
                format!(
                    "type 必须是 画像/偏好/风格/习惯/禁止/授权/人际/术语/目标/教训（公共层）\
                     或 user/project/feedback/reference（项目知识），收到 {type_str}"
                ),
            )
        })?;
        // D37：项目进度台账唯一写入方=W3 会话结束合并——手工写入拒绝
        // （防绕过 status.rs 的加法合并/去重/拒识护栏整篇覆盖台账）
        if mtype == MemoryType::Status {
            return Err(deny(
                CODE_TOOL_ARGS,
                "type=status 是项目进度台账（每次会话结束自动更新），不支持手工写入",
            ));
        }
        let input = SaveInput {
            title,
            mtype,
            body,
            session: session_id.to_string(),
            links,
            name,
        };
        // 引擎内 D23 路由：user 恒公共层；项目会话三类落分区；日常三类回落公共层
        match engine.save_memory_scoped(ws, &input) {
            Ok(outcome) => {
                let verb = if outcome.saved.updated {
                    "更新"
                } else {
                    "写入"
                };
                let scope_label = if outcome.saved.scope == "project" {
                    format!(
                        "，项目分区={}",
                        outcome.saved.workspace_name.unwrap_or_default()
                    )
                } else if let Some(g) = &outcome.saved.global_type {
                    format!("，公共层[{g}]")
                } else {
                    String::new()
                };
                Ok(ExecOutput {
                    summary: format!(
                        "记忆已{verb}：{}（name={}，type={}{}）",
                        outcome.saved.title, outcome.saved.name, type_str, scope_label
                    ),
                    truncated: false,
                    exit_code: None,
                    duration_ms: 0,
                })
            }
            // 含按名更新未命中（EntryNotFound）与公共层 80 字上限等
            Err(e) => Err(deny(CODE_TOOL_ARGS, format!("记忆写入被拒：{e}"))),
        }
    });
    let out = result?;
    Ok(ExecOutput {
        duration_ms: ms,
        ..out
    })
}

/// memory_save 工具定义（D23：双枚举——公共层十类+项目知识四类）。
/// 2026-12-02 记录闭环：描述从「门禁式自问」改为程序式——判据是「用户下次是否
/// 还得再说一遍」（原两问「换个项目还成立吗/明天还成立吗」只保留给公共层十类，
/// 那是它的容量约束不是知识记忆的门槛）；事实写正文首行（索引钩子据此渲染）
pub fn memory_save_def() -> ToolDef {
    ToolDef {
        name: "memory_save".into(),
        description: "Save a long-term memory — anything the user would otherwise have to tell \
                      you again in this project: decisions (with rejected options and why), \
                      conventions, environment facts, connection details, corrections, pitfalls. \
                      One fact per entry; title names the thing; body states the fact on the \
                      first line, then Why and How to apply lines. Types — project: project \
                      facts & decisions / feedback: corrections & lessons / reference: external \
                      pointers & environment details / user: identity & preferences; or, for \
                      facts that must hold in every project, the global layer (user-wide \
                      USER.md) — pass the enum value verbatim: 画像=stable facts about who the \
                      user is / 偏好=content & process choices / 风格=presentation form / \
                      习惯=periodic behavior / 禁止=hard prohibition (lifted only explicitly) / \
                      授权=standing permission / 人际=collaboration facts about a specific \
                      person / 术语=private vocabulary / 目标=phase-scoped direction \
                      (auto-expires past its deadline) / 教训=generalized failure patterns \
                      (ask first: does it hold in a different project and tomorrow? either no → \
                      write project knowledge instead). Project knowledge = one file per fact + \
                      MEMORY.md index (no size limit); casual sessions fall back to the global \
                      layer automatically. To amend an existing entry pass its name instead of \
                      creating a second one. Check the index first; don't duplicate a topic."
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "title": {"type": "string", "description": "One-line title naming the thing (global layer: the item's main sentence; ≤40 chars)"},
                "type": {"type": "string",
                         "enum": ["画像", "偏好", "风格", "习惯", "禁止", "授权",
                                  "人际", "术语", "目标", "教训",
                                  "user", "project", "feedback", "reference"],
                         "description": "Pick the value verbatim from the enum. Ten Chinese types → global USER.md (≤80 chars per item, facts that hold in every project); four English types → project knowledge / fallback (default user)"},
                "body": {"type": "string", "description": "The fact on the first line, then Why and How to apply lines (global layer: first line merges into the single line; project knowledge has no size limit)"},
                "links": {"type": "array", "items": {"type": "string"},
                          "description": "Related memory slugs (project knowledge only; optional)"},
                "name": {"type": "string", "description": "Existing project-knowledge entry to update in place: the file stem inside an index link's parentheses. Omit to create new (a matching title updates in place)"}
            },
            "required": ["title", "body"]
        }),
        risk: RiskLevel::Low,
        category: bbrt_sec::gate::ActionCategory::FileEdit,
        read_only: false,
    }
}

/// memory_forget 实现（D23 §3.5 更正第一步）：公共层条目 tombstone+重投影。
pub(crate) fn forget(
    env: &ExecEnv,
    args: &Value,
    session_id: &str,
) -> Result<ExecOutput, ToolBlock> {
    let type_str = str_arg(args, "type")
        .ok_or_else(|| deny(CODE_TOOL_ARGS, "memory_forget 缺少 type 参数"))?;
    let contains = str_arg(args, "contains")
        .ok_or_else(|| deny(CODE_TOOL_ARGS, "memory_forget 缺少 contains 参数"))?;
    let gtype = GlobalType::parse(&type_str).ok_or_else(|| {
        deny(
            CODE_TOOL_ARGS,
            format!("type 必须是十类公共层类型（画像/偏好/风格/习惯/禁止/授权/人际/术语/目标/教训），收到 {type_str}"),
        )
    })?;
    let (result, ms) = timed(|| -> Result<ExecOutput, ToolBlock> {
        let engine = env.memory.as_ref().ok_or_else(|| {
            deny(
                CODE_TOOL_ARGS,
                "memory_forget 不可用（8002）：MemoryEngine 未装配",
            )
        })?;
        match engine.forget_global(gtype, &contains, session_id) {
            Ok(removed) => {
                let summary = if removed.is_empty() {
                    format!("无匹配条目（[{type_str}] 中不含「{contains}」——可能已移除）")
                } else {
                    let lines: Vec<String> = removed
                        .iter()
                        .map(|t| format!("[{type_str}] {t}"))
                        .collect();
                    format!(
                        "已移除 {} 条：\n{}\n（journal 留审计；误删可用 memory_save 重写）",
                        removed.len(),
                        lines.join("\n")
                    )
                };
                Ok(ExecOutput {
                    summary,
                    truncated: false,
                    exit_code: None,
                    duration_ms: 0,
                })
            }
            Err(e) => Err(deny(CODE_TOOL_ARGS, format!("记忆移除被拒：{e}"))),
        }
    });
    let out = result?;
    Ok(ExecOutput {
        duration_ms: ms,
        ..out
    })
}

/// memory_read 实现（D23 §4.2）：项目分区单条正文 + touch last_used。
pub(crate) fn read(
    env: &ExecEnv,
    args: &Value,
    _session_id: &str,
    ws: Option<&std::path::Path>,
) -> Result<ExecOutput, ToolBlock> {
    let name =
        str_arg(args, "name").ok_or_else(|| deny(CODE_TOOL_ARGS, "memory_read 缺少 name 参数"))?;
    let in_project = ws.is_some_and(|w| !w.as_os_str().is_empty());
    let (result, ms) = timed(|| -> Result<ExecOutput, ToolBlock> {
        if !in_project {
            return Err(deny(
                CODE_TOOL_ARGS,
                "日常会话无项目记忆（公共层 USER.md 已全文注入无需读取；项目记忆请切到项目会话）",
            ));
        }
        let engine = env.memory.as_ref().ok_or_else(|| {
            deny(
                CODE_TOOL_ARGS,
                "memory_read 不可用（8002）：MemoryEngine 未装配",
            )
        })?;
        match engine.read_scoped_entry(ws, &name) {
            Some(body) => Ok(ExecOutput {
                summary: body,
                truncated: false,
                exit_code: None,
                duration_ms: 0,
            }),
            None => Err(deny(
                CODE_TOOL_ARGS,
                format!("项目记忆条目不存在：{name}（slug 见注入的项目记忆索引）"),
            )),
        }
    });
    let out = result?;
    Ok(ExecOutput {
        duration_ms: ms,
        ..out
    })
}

/// memory_forget 工具定义（更正/解除第一步；随后 memory_save 写新事实完成更正）
pub fn memory_forget_def() -> ToolDef {
    ToolDef {
        name: "memory_forget".into(),
        description: "Remove matching entries from the global memory (USER.md) — step one of the \
                      two-step correction flow: first forget the old fact, then write the new \
                      one with memory_save (e.g. a rename: forget(画像, old-name) + \
                      save(画像, new-name)). Lifting hard constraints (禁止/授权) also goes \
                      through here. Entry-granular matching (same type + substring) prevents \
                      same-name collateral damage; returns the removed list so a wrong \
                      removal can be rewritten immediately."
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "type": {"type": "string",
                         "enum": ["画像", "偏好", "风格", "习惯", "禁止", "授权",
                                  "人际", "术语", "目标", "教训"],
                         "description": "Entry type (pick the enum value verbatim)"},
                "contains": {"type": "string", "description": "Match substring (all entries of that type containing it are removed)"}
            },
            "required": ["type", "contains"]
        }),
        risk: RiskLevel::Low,
        category: bbrt_sec::gate::ActionCategory::FileEdit,
        read_only: false,
    }
}

/// memory_read 工具定义（项目记忆正文按需拉取；touch last_used）
pub fn memory_read_def() -> ToolDef {
    ToolDef {
        name: "memory_read".into(),
        description: "Read one project-memory entry body (slugs are listed in the injected \
                      project memory index MEMORY.md; index lines are routing info only — \
                      fetch bodies on demand via this tool). The global USER.md is already \
                      injected in full and needs no reading; casual sessions have no \
                      project memory."
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "name": {"type": "string", "description": "Memory slug (the file-name stem in the index line's parentheses)"}
            },
            "required": ["name"]
        }),
        risk: RiskLevel::Low,
        category: bbrt_sec::gate::ActionCategory::ReadOnly,
        read_only: true,
    }
}

/// progress_update 实现（2026-12-02 记录闭环：项目进度台账开放给模型按**增量**写）。
/// 合并走引擎 `merge_status`——加法合并/去重/todo→done 对账/密钥脱敏护栏原样
/// 复用：模型只提交增量、不能整篇覆盖，D37「不能绕过合并护栏整篇覆盖」的语义
/// 不变（原 `type=status` 手工写入拒绝保留）。日常会话无工作目录 → 拒绝。
pub(crate) fn progress_update(
    env: &ExecEnv,
    args: &Value,
    session_id: &str,
    ws: Option<&std::path::Path>,
) -> Result<ExecOutput, ToolBlock> {
    let Some(ws) = ws.filter(|w| !w.as_os_str().is_empty()) else {
        return Err(deny(
            CODE_TOOL_ARGS,
            "progress_update 仅项目会话可用：日常对话没有工作目录，也就没有项目进度台账",
        ));
    };
    // 参数即 StatusDelta（五段可选字符串数组；未知键忽略）
    let delta: bbrt_memory::StatusDelta = serde_json::from_value(args.clone())
        .map_err(|e| deny(CODE_TOOL_ARGS, format!("progress_update 参数不合法：{e}")))?;
    if delta.done.len()
        + delta.todo.len()
        + delta.blockers.len()
        + delta.decisions.len()
        + delta.pitfalls.len()
        == 0
    {
        return Err(deny(
            CODE_TOOL_ARGS,
            "progress_update 至少提交一个字段（done/todo/blockers/decisions/pitfalls），每项一句话",
        ));
    }

    let (result, ms) = timed(|| -> Result<ExecOutput, ToolBlock> {
        let engine = env.memory.as_ref().ok_or_else(|| {
            deny(
                CODE_TOOL_ARGS,
                "progress_update 不可用（8002）：MemoryEngine 未装配",
            )
        })?;
        match engine.merge_status(ws, &delta, session_id) {
            Ok(Some((_outcome, stats))) => Ok(ExecOutput {
                summary: format!(
                    "进度台账已更新：新增 {} 条，对账完成 {} 项待办",
                    stats.added, stats.completed
                ),
                truncated: false,
                exit_code: None,
                duration_ms: 0,
            }),
            Ok(None) => Ok(ExecOutput {
                summary: "进度台账无变化：提交的条目都已存在或没有可合并的内容".into(),
                truncated: false,
                exit_code: None,
                duration_ms: 0,
            }),
            Err(e) => Err(deny(CODE_TOOL_ARGS, format!("进度台账更新失败：{e}"))),
        }
    });
    let out = result?;
    Ok(ExecOutput {
        duration_ms: ms,
        ..out
    })
}

/// progress_update 工具定义（2026-12-02 记录闭环：台账从「会话结束自动合并」
/// 改为由模型随工作进度增量维护——W3 只在 session.end 触发，正常跑完的会话
/// 台账从不更新）
pub fn progress_update_def() -> ToolDef {
    ToolDef {
        name: "progress_update".into(),
        description: "Update this project's cross-session progress ledger with a delta — the \
                      ledger (done/todo/blockers/decisions/pitfalls) is what the next session \
                      reads first when resuming this project. Call it as each step of the \
                      task lands (a milestone), not saved up for the end; at close only if \
                      something changed since the last update. It is bookkeeping for the \
                      next session, never the shape of your reply — do not restate the \
                      submitted items in the final message. Items merge additively with \
                      dedupe (never overwrite); a todo item is closed automatically when a \
                      matching done item arrives. done = what you completed, one line each, \
                      prefixed with date + task; todo = what remains; blockers = what is stuck \
                      and why; decisions = calls made for this task (generalizable lessons go \
                      to memory_save instead); pitfalls = traps hit this session. Project \
                      sessions only."
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "done": {"type": "array", "items": {"type": "string"},
                         "description": "Completed items, e.g. \"12-02 D41: ledger tool landed, tests green\""},
                "todo": {"type": "array", "items": {"type": "string"},
                         "description": "Next steps that remain"},
                "blockers": {"type": "array", "items": {"type": "string"},
                             "description": "Blockers and risks"},
                "decisions": {"type": "array", "items": {"type": "string"},
                              "description": "Task-scoped decisions made this session"},
                "pitfalls": {"type": "array", "items": {"type": "string"},
                             "description": "Traps hit this session"}
            }
        }),
        risk: RiskLevel::Low,
        category: bbrt_sec::gate::ActionCategory::FileEdit,
        read_only: false,
    }
}

/// subagent.adjust 薄门面（D16 决策⑧：运行中子任务补充指令——探查/专家/
/// 后台命令通用；执行由 session 循环专用路径经 hub 定向下发，execute 不会收到）
pub fn subagent_adjust_def() -> ToolDef {
    ToolDef {
        name: "subagent.adjust".into(),
        description: "Send a follow-up instruction to a running subtask (probe/expert/background \
                      command; run_id is shown on the in-session subtask card or in the run \
                      log) to adjust its direction; takes effect on its next round. Finished \
                      runs cannot be adjusted (just dispatch a new one)"
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "run_id": {"type": "string", "description": "Target task id (agent-/terminal- prefixed)"},
                "instruction": {"type": "string", "description": "Follow-up/adjustment instruction (one sentence)"}
            },
            "required": ["run_id", "instruction"]
        }),
        risk: RiskLevel::Medium,
        category: bbrt_sec::gate::ActionCategory::ReadOnly,
        read_only: true,
    }
}

/// task.wait 薄门面（统一后台任务体系 2026-11-18：等待任意后台任务终态并取回
/// 结果——子 agent（agent-）/terminal 后台命令（terminal-）；
/// 执行由 session 循环专用路径承接，execute 不会收到）
pub fn task_wait_def() -> ToolDef {
    ToolDef {
        name: "task.wait".into(),
        description: "Wait for a background task to finish and return its result summary — works \
                      for subagents (agent- prefixed ids) and background commands (terminal-). \
                      After starting any background task asynchronously, call this when you \
                      need its output to proceed; finished tasks return immediately; on \
                      timeout it returns 'still running' (call again to keep waiting, or \
                      handle other matters first)"
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "run_id": {"type": "string", "description": "目标任务 id（agent-/terminal- 前缀）"},
                "timeout_secs": {"type": "integer", "description": "Max wait in seconds (default 600, cap 3600)"}
            },
            "required": ["run_id"]
        }),
        risk: RiskLevel::Low,
        category: bbrt_sec::gate::ActionCategory::ReadOnly,
        read_only: true,
    }
}

/// subagent.cancel 薄门面（后台任务取消；同上专用路径承接）
pub fn subagent_cancel_def() -> ToolDef {
    ToolDef {
        name: "subagent.cancel".into(),
        description: "Cancel a running background task (subagents/background commands alike; \
                      graceful cancel — partial results already produced are kept)"
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "run_id": {"type": "string", "description": "目标任务 id（agent-/terminal- 前缀）"}
            },
            "required": ["run_id"]
        }),
        risk: RiskLevel::Medium,
        category: bbrt_sec::gate::ActionCategory::ReadOnly,
        read_only: true,
    }
}
