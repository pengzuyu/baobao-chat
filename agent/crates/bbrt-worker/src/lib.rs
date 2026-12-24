//! D57 v6 §5 执行侧：自研 executor（**不挂工作台会话**）。
//!
//! 2026-12-23 用户拍板三句：
//! ①「自己写执行的 agent，不要复用工作台 agent 的能力」②「它做任何事情都不需要审批」
//! ③「不要拒绝，做任何事情都允许」。
//!
//! 因此这里没有会话、没有 WAL、没有场景提示词、没有 hooks，也**从不调 gate**——
//! 一个 run 就是一个线程 + 一份 messages + 一份工具面（[`bbrt_tools::exec`]）。
//! 工具执行同理零拦截（`ExecEnv.unrestricted`）。换来的自由度由两点兜底：
//! 任务目录默认落在项目里（写坏了 git 可回滚），每一步的进展与工具摘要都落
//! `progress/<runId>.jsonl`（事后可追）。
//!
//! 与壳的契约：`exec.start` 起、`exec.cancel` 停、`exec.list` 判活；进展与收口事件走
//! `exec.event`，结果文件仍由 `project_task_finish` 写 `results/<taskId>.json`（v5 契约不变）。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bbrt_aigw::{
    AigwClient, ChatMessage, ChatRequest, MessageContent, StreamEvent, ThinkingIntent, ToolCallMsg,
    ToolSpec,
};
use bbrt_store::Store;
use bbrt_tools::exec::ExecSession;
use bbrt_tools::ToolDef;
use serde_json::{json, Value};

/// 执行规格（壳侧 `exec.start` 一一对应）
#[derive(Clone, Debug)]
pub struct ExecSpec {
    pub run_id: String,
    pub task_id: String,
    /// 任务目录（项目根或隔离工作树）——相对路径基准与命令默认 cwd
    pub workspace: PathBuf,
    /// `{userDir}/evolution`（状态根；`progress/`、`results/` 在它下面按项目分）
    pub evolution_dir: Option<PathBuf>,
    /// 首条消息（任务书）
    pub text: String,
    /// 模型直达引用；空=本地默认模型
    pub model: String,
    pub max_steps: u32,
    pub max_minutes: u32,
}

/// 执行结束原因（壳不需要区分太细，只用于日志/事件）
#[derive(Clone, Debug)]
pub struct ExecOutcome {
    pub finished: bool,
    pub steps: u32,
    pub reason: String,
}

const MIN_STEPS: u32 = 1;
const MAX_STEPS: u32 = 200;
/// 单条工具结果回灌模型的上限（字符）。超出部分丢尾并标注——executor 没有压缩器，
/// 靠这个上限把上下文压在可控范围
const TOOL_RESULT_CHARS: usize = 8000;
/// 模型拒收/断流时的重发次数（连同首次共 3 次）
const STEP_RETRIES: u32 = 2;
/// 模型给出最终回答却没调 `project_task_finish` 时，催收尾的次数
const NUDGES: u32 = 2;

const SYSTEM: &str = "\
You are the executor of one task in a software project. You were started by the project's \
dispatcher, not by a person: nobody is watching, nobody will approve anything, and every tool \
call runs immediately.

Rules:
1. Do this one task and nothing else. Its goal, scope and budget are in the first message.
2. Nobody awaits your questions: if something is unclear, take the most reasonable reading and \
state the assumption in your final summary. Never ask.
3. Work in the repository's own style: read before you write, keep the diff minimal, and run the \
commands this repository uses to prove a change when the task says to.
4. Use `project_worker_note` after each meaningful step (<=200 chars: what you confirmed, what is \
still missing). That is what the project owner sees while you work.
5. Finish with exactly one `project_task_finish` call as your last action: outcome=completed when \
you judge the task done, verified when you actually ran a verification, partial/failed/ \
needs_human honestly when that is where it landed. A false pass is worse than an honest gap.
";

/// 跑一个任务。`emit` 把事件交给 RT 主循环（`exec.event` 上行）。
#[allow(clippy::too_many_arguments)]
pub fn run(
    spec: ExecSpec,
    model: Arc<AigwClient>,
    store: Option<Arc<Mutex<Store>>>,
    secrets_path: Option<PathBuf>,
    cancel: Arc<AtomicBool>,
    emit: Arc<dyn Fn(&str, Value) + Send + Sync>,
) -> ExecOutcome {
    let max_steps = spec.max_steps.clamp(MIN_STEPS, MAX_STEPS);
    let deadline = Instant::now() + Duration::from_secs(spec.max_minutes.max(1) as u64 * 60);
    let session = ExecSession::new(
        &spec.workspace,
        spec.evolution_dir.clone(),
        store,
        &spec.run_id,
        secrets_path,
        None,
    );
    let tools: Vec<ToolSpec> = ExecSession::tool_defs()
        .iter()
        .map(to_tool_spec)
        .collect();
    let mut messages = vec![
        message("system", SYSTEM, vec![], None, None),
        message("user", &spec.text, vec![], None, None),
    ];
    emit("started", json!({ "taskId": spec.task_id, "workspace": spec.workspace }));

    let mut steps = 0u32;
    let mut nudges = 0u32;
    loop {
        if cancelled(&cancel) {
            emit("error", json!({ "reason": "cancelled", "steps": steps }));
            return ExecOutcome {
                finished: false,
                steps,
                reason: "cancelled".into(),
            };
        }
        if steps >= max_steps {
            let summary = format!("步数上限 {max_steps} 到，任务未收尾（executor 中止）");
            session.write_fallback_result("partial", &summary, &spec.task_id);
            emit("error", json!({ "reason": "steps_exhausted", "steps": steps }));
            return ExecOutcome {
                finished: false,
                steps,
                reason: "steps_exhausted".into(),
            };
        }
        if Instant::now() >= deadline {
            let summary = format!(
                "{} 分钟预算到，任务未收尾（executor 中止）",
                spec.max_minutes.max(1)
            );
            session.write_fallback_result("partial", &summary, &spec.task_id);
            emit("error", json!({ "reason": "time_budget", "steps": steps }));
            return ExecOutcome {
                finished: false,
                steps,
                reason: "time_budget".into(),
            };
        }

        steps += 1;
        let req = ChatRequest {
            model: spec.model.clone(),
            messages: messages.clone(),
            tools: tools.clone(),
            thinking: ThinkingIntent::Medium,
        };
        let turn = match request_and_read(&model, &req, &cancel, &emit, steps) {
            Ok(t) => t,
            Err(reason) => {
                emit("error", json!({ "reason": reason, "steps": steps }));
                return ExecOutcome {
                    finished: false,
                    steps,
                    reason,
                };
            }
        };

        emit(
            "step",
            json!({ "step": steps, "text": head(&turn.text, 200), "tools": turn.calls.len() }),
        );
        messages.push(message(
            "assistant",
            &turn.text,
            turn.calls.clone(),
            None,
            Some(turn.reasoning.clone()),
        ));
        if !turn.text.trim().is_empty() {
            let _ = bbrt_project::issue::append_progress(
                &session_dir(&session),
                &spec.run_id,
                "say",
                &turn.text.chars().take(400).collect::<String>(),
                now_ms(),
            );
        }

        if turn.calls.is_empty() {
            // 没调工具也没收尾：再给一次机会；两次都不收尾就兜底成 partial
            nudges += 1;
            if nudges > NUDGES {
                let summary = if turn.text.trim().is_empty() {
                    "模型结束但未调用 project_task_finish".to_string()
                } else {
                    turn.text.chars().take(2000).collect()
                };
                session.write_fallback_result("partial", &summary, &spec.task_id);
                return ExecOutcome {
                    finished: false,
                    steps,
                    reason: "no_finish".into(),
                };
            }
            messages.push(message(
                "user",
                "还没收尾：这次任务必须以一次 project_task_finish 调用结束\
                 （outcome/summary，有证据就带 evidence）。现在就收尾。",
                vec![],
                None,
                None,
            ));
            continue;
        }

        for call in &turn.calls {
            if cancelled(&cancel) {
                emit("error", json!({ "reason": "cancelled", "steps": steps }));
                return ExecOutcome {
                    finished: false,
                    steps,
                    reason: "cancelled".into(),
                };
            }
            let args: Value = serde_json::from_str(&call.arguments)
                .unwrap_or_else(|_| json!({ "raw": call.arguments }));
            let started = Instant::now();
            let result = session.execute(&call.name, &args, Some(&cancel));
            emit(
                "tool",
                json!({
                    "step": steps,
                    "tool": call.name,
                    "ok": result.ok,
                    "blocked": result.blocked,
                    "ms": started.elapsed().as_millis() as u64,
                    "summary": head(&result.summary, 300),
                }),
            );
            let mut body = result.summary.clone();
            if body.chars().count() > TOOL_RESULT_CHARS {
                body = format!(
                    "{}…[结果已截断，原长 {} 字符]",
                    body.chars().take(TOOL_RESULT_CHARS).collect::<String>(),
                    body.chars().count()
                );
            }
            messages.push(message(
                "tool",
                &body,
                vec![],
                Some(call.id.clone()),
                None,
            ));
            if call.name == "project_task_finish" {
                emit(
                    "finish",
                    json!({ "step": steps, "outcome": args.get("outcome"), "ok": result.ok }),
                );
                return ExecOutcome {
                    finished: true,
                    steps,
                    reason: "finished".into(),
                };
            }
        }
    }
}

fn session_dir(session: &ExecSession) -> PathBuf {
    session.state_dir()
}
/// 一次模型请求 + 读流（瞬时失败按 STEP_RETRIES 重发；确定性错误直接收口）
fn request_and_read(
    model: &AigwClient,
    req: &ChatRequest,
    cancel: &Arc<AtomicBool>,
    emit: &Arc<dyn Fn(&str, Value) + Send + Sync>,
    step: u32,
) -> Result<Turn, String> {
    let mut attempt = 0u32;
    loop {
        if cancelled(cancel) {
            return Err("cancelled".into());
        }
        match model.chat_cancellable(req, cancel.clone()) {
            Ok(stream) => return read_stream(stream, cancel, emit, step),
            Err(e) => {
                let retryable = e.is_retryable();
                if !retryable || attempt >= STEP_RETRIES {
                    return Err(format!("{e}"));
                }
                attempt += 1;
                emit(
                    "error",
                    json!({ "reason": e.to_string(), "retry": attempt, "step": step }),
                );
                std::thread::sleep(Duration::from_secs(2 * attempt as u64));
            }
        }
    }
}

#[derive(Default)]
struct Turn {
    text: String,
    reasoning: String,
    calls: Vec<ToolCallMsg>,
}

fn read_stream(
    stream: bbrt_aigw::Stream,
    cancel: &Arc<AtomicBool>,
    emit: &Arc<dyn Fn(&str, Value) + Send + Sync>,
    step: u32,
) -> Result<Turn, String> {
    let mut turn = Turn::default();
    // index → (id, name, args)
    let mut slots: Vec<(String, String, String)> = Vec::new();
    for item in stream {
        if cancelled(cancel) {
            return Err("cancelled".into());
        }
        let ev = match item {
            Ok(ev) => ev,
            Err(e) => return Err(format!("{e}")),
        };
        match ev {
            StreamEvent::TextDelta { text } => {
                turn.text.push_str(&text);
                emit("delta", json!({ "step": step, "text": text }));
            }
            StreamEvent::ReasoningDelta { text } => turn.reasoning.push_str(&text),
            StreamEvent::ToolCallBegin { index, id, name } => {
                while slots.len() <= index {
                    slots.push((String::new(), String::new(), String::new()));
                }
                slots[index] = (id, name, String::new());
            }
            StreamEvent::ToolCallDelta { index, args_delta } => {
                if let Some(slot) = slots.get_mut(index) {
                    slot.2.push_str(&args_delta);
                }
            }
            StreamEvent::Done { .. } | StreamEvent::KeepAlive => {}
        }
    }
    turn.calls = slots
        .into_iter()
        .filter(|(id, name, _)| !id.is_empty() && !name.is_empty())
        .map(|(id, name, arguments)| ToolCallMsg {
            id,
            name,
            arguments,
        })
        .collect();
    Ok(turn)
}

fn to_tool_spec(def: &ToolDef) -> ToolSpec {
    ToolSpec {
        name: def.name.clone(),
        description: def.description.clone(),
        input_schema: def.input_schema.clone(),
    }
}

fn message(
    role: &str,
    content: &str,
    tool_calls: Vec<ToolCallMsg>,
    tool_call_id: Option<String>,
    reasoning: Option<String>,
) -> ChatMessage {
    ChatMessage {
        role: role.to_string(),
        content: MessageContent::Text(content.to_string()),
        tool_calls,
        tool_call_id,
        reasoning_content: reasoning.filter(|r| !r.is_empty()),
    }
}

fn cancelled(cancel: &Arc<AtomicBool>) -> bool {
    cancel.load(Ordering::Relaxed)
}

fn head(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    s.chars().take(n).collect()
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_clamp_bounds() {
        assert_eq!(3u32.clamp(MIN_STEPS, MAX_STEPS), 3);
        assert_eq!(0u32.clamp(MIN_STEPS, MAX_STEPS), 1);
        assert_eq!(9999u32.clamp(MIN_STEPS, MAX_STEPS), 200);
    }

    #[test]
    fn head_keeps_multibyte_boundary() {
        assert_eq!(head("中文中文", 2), "中文");
        assert_eq!(head("abc", 5), "abc");
    }

    #[test]
    fn message_carries_tool_call_id_and_skips_empty_reasoning() {
        let m = message("tool", "ok", vec![], Some("c1".into()), Some(String::new()));
        assert_eq!(m.role, "tool");
        assert_eq!(m.tool_call_id.as_deref(), Some("c1"));
        assert!(m.reasoning_content.is_none());
    }
}
