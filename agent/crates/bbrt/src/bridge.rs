//! bin 桥接层：SessionEvent → stdio 协议消息映射 + 审批路由表。

use std::collections::HashMap;
use std::sync::Mutex;

use bbrt_protocol::{
    Blocked, ClarifyResolution, CompactionMode, CompactionPhase, Envelope, GrantScope,
    ModelSwitchReason, Preview, ResolvedDecision, RiskLevel, RuntimeToHost, SessionState,
    StreamChannel, Usage,
};
use bbrt_session::events::SessionEvent;
use bbrt_session::SessionSink;

/// 事件出口：写协议信封 + 维护审批 request→session 路由表。
/// 写口用全局 std::io::stdout()（内部自锁、跨线程安全；不持有 !Send 的 StdoutLock）
pub struct BrtSink {
    /// request_id → session_id（permission.response 无会话字段，按表路由）
    pub pending: Mutex<HashMap<String, String>>,
    pub seq: Mutex<u64>,
}

impl BrtSink {
    pub fn route_of(&self, request_id: &str) -> Option<String> {
        self.pending.lock().unwrap().get(request_id).cloned()
    }
}

impl SessionSink for BrtSink {
    fn emit(&self, evt: SessionEvent) {
        // 审批路由登记
        if let SessionEvent::PermissionRequest {
            ref request_id,
            ref session_id,
            ..
        } = evt
        {
            self.pending
                .lock()
                .unwrap()
                .insert(request_id.clone(), session_id.clone());
        }
        // 澄清路由登记（D20：clarify.response 同样无会话字段，按表路由）
        if let SessionEvent::ClarifyRequest {
            ref question_id,
            ref session_id,
            ..
        } = evt
        {
            self.pending
                .lock()
                .unwrap()
                .insert(question_id.clone(), session_id.clone());
        }
        let Some(msg) = map_event(&evt) else { return };
        let id = {
            let mut n = self.seq.lock().unwrap();
            *n += 1;
            format!("r-evt-{n}")
        };
        if let Ok(env) = Envelope::wrap(1, id, &msg) {
            let mut out = std::io::stdout();
            let _ = bbrt_protocol::codec::write_message(&mut out, &env);
            use std::io::Write as _;
            let _ = out.flush();
        }
    }
}

fn risk(s: &str) -> RiskLevel {
    match s {
        "low" => RiskLevel::Low,
        "medium" => RiskLevel::Medium,
        _ => RiskLevel::High,
    }
}

/// SessionEvent → RuntimeToHost（未映射的事件返回 None 静默）
pub fn map_event(evt: &SessionEvent) -> Option<RuntimeToHost> {
    Some(match evt {
        SessionEvent::TurnScope { session_id, bg } => RuntimeToHost::SessionTurnScope {
            session_id: session_id.clone(),
            bg: *bg,
        },
        SessionEvent::SubagentSpawned {
            session_id,
            sub_id,
            task_digest,
            task,
            tool_subset,
            kind,
            role,
        } => RuntimeToHost::SubagentSpawn {
            session_id: session_id.clone(),
            sub_id: sub_id.clone(),
            task_digest: task_digest.clone(),
            task: task.clone(),
            tool_subset: tool_subset.clone(),
            kind: kind.clone(),
            role: role.clone(),
        },
        SessionEvent::SubagentProbeEvt {
            session_id,
            sub_id,
            phase,
            summary,
        } => RuntimeToHost::SubagentEvent {
            session_id: session_id.clone(),
            sub_id: sub_id.clone(),
            phase: match phase.as_str() {
                "spawn" => bbrt_protocol::SubagentPhase::Spawn,
                "delta" => bbrt_protocol::SubagentPhase::Delta,
                "fail" => bbrt_protocol::SubagentPhase::Fail,
                _ => bbrt_protocol::SubagentPhase::Done,
            },
            summary: summary.clone(),
        },
        SessionEvent::SubagentJoined {
            session_id,
            results,
        } => RuntimeToHost::SubagentJoin {
            session_id: session_id.clone(),
            results: results.clone(),
        },
        // D33：probe 过程明细直通（item 含 risk 枚举，无需字符串转换）
        SessionEvent::SubagentTrace {
            session_id,
            sub_id,
            item,
        } => RuntimeToHost::SubagentTrace {
            session_id: session_id.clone(),
            sub_id: sub_id.clone(),
            item: item.clone(),
        },
        SessionEvent::SessionReady {
            session_id,
            restored,
            replayed_events,
        } => RuntimeToHost::SessionReady {
            session_id: session_id.clone(),
            restored: *restored,
            replayed_events: Some(*replayed_events),
            warnings: vec![],
        },
        SessionEvent::StateChanged {
            session_id,
            state,
            reason,
        } => RuntimeToHost::SessionStateReport {
            session_id: session_id.clone(),
            state: SessionState::parse(state)?,
            reason: reason.clone(),
        },
        SessionEvent::StreamDelta {
            session_id,
            delta,
            seq,
            channel,
        } => RuntimeToHost::StreamDelta {
            session_id: session_id.clone(),
            delta: delta.clone(),
            seq: *seq as u64,
            channel: match channel {
                bbrt_session::events::StreamChannel::Text => StreamChannel::Text,
                bbrt_session::events::StreamChannel::Reasoning => StreamChannel::Reasoning,
            },
        },
        SessionEvent::StreamDone {
            session_id,
            finish,
            usage_in,
            usage_out,
            cached_tokens,
            model,
        } => RuntimeToHost::StreamDone {
            session_id: session_id.clone(),
            finish_reason: finish.clone(),
            usage: Usage {
                in_tokens: *usage_in,
                out_tokens: *usage_out,
                cached_tokens: *cached_tokens,
                model: model.clone(),
            },
        },
        // 回合内自动重试通知（2026-12-02）：前端丢弃半截流式段并出「正在重试」提示
        SessionEvent::StreamRetry {
            session_id,
            attempt,
            max_attempts,
            reason,
            reset,
        } => RuntimeToHost::StreamRetry {
            session_id: session_id.clone(),
            attempt: *attempt,
            max_attempts: *max_attempts,
            reason: reason.clone(),
            reset: *reset,
        },
        // D49 steer：补充指令处置通知（角标「补充」→「已生效」/「未处理」）
        SessionEvent::SteerEvent {
            session_id,
            state,
            seqs,
        } => RuntimeToHost::SteerEvent {
            session_id: session_id.clone(),
            state: *state,
            seqs: seqs.clone(),
        },
        // D50 hooks：过程区「hooks」组一行 + systemMessage 顶部提示
        SessionEvent::HookEvent {
            session_id,
            event,
            hook_id,
            source,
            phase,
            decision,
            exit,
            duration_ms,
            timed_out,
            message,
        } => RuntimeToHost::HookEvent {
            session_id: session_id.clone(),
            event: event.as_str().to_string(),
            hook_id: hook_id.clone(),
            source: source.clone(),
            phase: match phase {
                bbrt_session::events::HookPhase::Finished => "finished",
                bbrt_session::events::HookPhase::Skipped => "skipped",
                bbrt_session::events::HookPhase::Notice => "notice",
            }
            .to_string(),
            decision: decision.clone(),
            exit: *exit,
            duration_ms: *duration_ms,
            timed_out: *timed_out,
            message: message.clone(),
        },
        SessionEvent::ToolCall {
            session_id,
            call_id,
            tool,
            args_masked,
            risk: r,
        } => RuntimeToHost::ToolCall {
            call_id: call_id.clone(),
            session_id: session_id.clone(),
            tool: tool.clone(),
            args: serde_json::Value::String(args_masked.clone()),
            risk: risk(r),
            parallel: false,
            source: bbrt_protocol::ToolSource::Local,
        },
        SessionEvent::ToolResult {
            session_id,
            call_id,
            ok,
            summary,
            truncated,
            exit_code,
            duration_ms,
            blocked_code,
        } => RuntimeToHost::ToolResult {
            // 2026-11-12 补：同 permission.request——wire 无会话字段则宿主壳无法
            // 路由，前端工具行永停 running（真机「命令执行完圈圈不停」根因）
            session_id: session_id.clone(),
            call_id: call_id.clone(),
            ok: *ok,
            summary: summary.clone(),
            truncated: *truncated,
            exit_code: *exit_code,
            blocked: if let Some(code) = blocked_code {
                Some(Blocked {
                    rule: format!("sandbox-{code}"),
                    kind: "sandbox".into(),
                })
            } else if *ok {
                None
            } else {
                Some(Blocked {
                    rule: "denied".into(),
                    kind: "gate".into(),
                })
            },
            duration_ms: Some(*duration_ms),
        },
        SessionEvent::PermissionRequest {
            session_id,
            request_id,
            tool,
            risk: r,
            args_masked,
            reason,
            preview_kind,
            preview,
            options,
            ..
        } => {
            RuntimeToHost::PermissionRequest {
                // 2026-11-12：协议补会话字段——原「不带会话字段（D11 §4 原样）」导致
                // 宿主壳无法路由，真机审批弹框永不弹、120s 全超时（request_id 路由表
                // 仅服务下行应答，从未上行告知宿主）
                session_id: session_id.clone(),
                request_id: request_id.clone(),
                tool: tool.clone(),
                risk: risk(r),
                args: serde_json::Value::String(args_masked.clone()),
                reason: reason.clone(),
                preview: Some(match preview_kind.as_str() {
                    "diff" => Preview::Diff {
                        path: preview.clone(),
                    },
                    // 读审批（2026-11-26）：read-sensitive=敏感红卡
                    "read" | "read-sensitive" => Preview::Read {
                        path: preview.clone(),
                        sensitive: preview_kind.as_str() == "read-sensitive",
                    },
                    // 写审批（2026-12-28）：工作根之外的已登记目录写入
                    "write" => Preview::Write {
                        path: preview.clone(),
                    },
                    _ => Preview::Command {
                        command: preview.clone(),
                    },
                }),
                options: options
                    .iter()
                    .filter_map(|o| match o.as_str() {
                        "once" => Some(GrantScope::Once),
                        "session" => Some(GrantScope::Session),
                        "permanent" => Some(GrantScope::Permanent),
                        _ => None,
                    })
                    .collect(),
            }
        }
        // 审批落定镜像上行（2026-12-02）：原按「宿主自己发的，不回显」丢弃——但循环层
        // 发出的是权威落定事件，其中 cancelled 是「停止」中断时运行时主动作废，宿主
        // 无从得知 → 审批弹层停止后残留。用户应答（allow/deny）的镜像到达时宿主已
        // 本地先行落定，前端按「未决才写」幂等，回传无副作用
        SessionEvent::PermissionResolved {
            session_id,
            request_id,
            decision,
            scope,
        } => RuntimeToHost::PermissionResolved {
            session_id: session_id.clone(),
            request_id: request_id.clone(),
            decision: match decision.as_str() {
                "allow" => ResolvedDecision::Allow,
                "deny" => ResolvedDecision::Deny,
                _ => ResolvedDecision::Cancelled,
            },
            scope: match scope.as_str() {
                "session" => GrantScope::Session,
                "permanent" => GrantScope::Permanent,
                _ => GrantScope::Once,
            },
        },
        // D20 澄清：question_id 已进路由表（emit 处登记）；2026-11-12 协议补会话字段
        // （同 permission.request——无会话字段则宿主壳无法路由，提问卡永不弹）
        SessionEvent::ClarifyRequest {
            session_id,
            question_id,
            question,
            header,
            options_json,
            multi_select,
            ..
        } => {
            let options: Vec<bbrt_protocol::ClarifyOption> =
                serde_json::from_str(options_json).unwrap_or_default();
            RuntimeToHost::ClarifyRequest {
                session_id: session_id.clone(),
                question_id: question_id.clone(),
                question: question.clone(),
                header: header.clone(),
                options,
                multi_select: *multi_select,
            }
        }
        // 提问落定镜像上行（同审批：cancelled=「停止」中断作废，须到达宿主）
        SessionEvent::ClarifyResolved {
            session_id,
            question_id,
            decision,
            answers,
        } => RuntimeToHost::ClarifyResolved {
            session_id: session_id.clone(),
            question_id: question_id.clone(),
            decision: match decision.as_str() {
                "answered" => ClarifyResolution::Answered,
                _ => ClarifyResolution::Cancelled,
            },
            answers: answers.clone(),
        },
        SessionEvent::Compaction {
            session_id,
            phase,
            mode,
            freed_tokens,
            kept_rounds,
            summary,
            degraded,
            degraded_reason,
        } => RuntimeToHost::CompactionEvent {
            session_id: session_id.clone(),
            phase: match phase.as_str() {
                "start" => CompactionPhase::Start,
                "cancelled" => CompactionPhase::Cancelled,
                _ => CompactionPhase::Done,
            },
            // start/cancelled 只有方式；done 才带释放量/尾部轮数（释放量为 0 也照发，
            // 前端按字段存在性区分「还没完成」与「完成了没省下」）/摘要正文
            mode: mode.map(|m| match m {
                bbrt_context::CompactionMode::Prune => CompactionMode::Prune,
                bbrt_context::CompactionMode::Summarize => CompactionMode::Summarize,
            }),
            freed_tokens: (phase != "start" && phase != "cancelled")
                .then_some(*freed_tokens as u64),
            kept_rounds: (phase != "start" && phase != "cancelled").then_some(*kept_rounds as u32),
            degraded: *degraded,
            summary: (!summary.is_empty()).then_some(summary.clone()),
            degraded_reason: degraded_reason.clone(),
        },
        SessionEvent::ModelSwitched {
            session_id,
            model_override,
            reason,
        } => RuntimeToHost::ModelSwitched {
            session_id: session_id.clone(),
            model: model_override.clone(),
            reason: match reason.as_str() {
                "user" => ModelSwitchReason::User,
                "downgrade" => ModelSwitchReason::Downgrade,
                "stale" => ModelSwitchReason::Stale,
                _ => ModelSwitchReason::Auto,
            },
        },
        SessionEvent::SessionEnded {
            session_id,
            summary,
        } => RuntimeToHost::SessionEnded {
            session_id: session_id.clone(),
            summary: summary.clone(),
        },
        SessionEvent::MemorySaved {
            session_id,
            name,
            title,
            memory_type,
            updated,
            scope,
            workspace_name,
        } => RuntimeToHost::MemorySaved {
            session_id: session_id.clone(),
            name: name.clone(),
            title: title.clone(),
            memory_type: memory_type.clone(),
            updated: *updated,
            // D19 作用域透传（"project" → 枚举；user 省略=旧口径兼容）
            scope: scope.as_deref().map(|s| match s {
                "project" => bbrt_protocol::MemoryScope::Project,
                _ => bbrt_protocol::MemoryScope::User,
            }),
            workspace_name: workspace_name.clone(),
        },
        SessionEvent::MemoryEvicted {
            session_id,
            name,
            reason,
        } => RuntimeToHost::MemoryEvicted {
            session_id: Some(session_id.clone()),
            name: name.clone(),
            reason: reason.clone(),
        },
        SessionEvent::Error {
            session_id,
            code,
            message,
            fatal,
            turn,
            detail,
        } => RuntimeToHost::Error {
            code: *code,
            message: message.clone(),
            fatal: *fatal,
            session_id: Some(session_id.clone()),
            turn: turn.clone(),
            detail: detail.clone(),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use bbrt_protocol::{ClarifyResolution, ResolvedDecision};
    use serde_json::json;

    /// 「停止」中断作废未决审批/提问的镜像须上行（2026-12-02 用户报修：审批与提问
    /// 弹窗在停止后不关）。原实现把两个镜像事件当「宿主自己发的」丢弃，而作废
    /// 只有运行时知道——宿主收不到，弹层按「未决」一直显示
    #[test]
    fn resolved_mirrors_map_upstream_with_wire_shape() {
        // 审批：cancelled（运行时主动作废）
        let cancelled = map_event(&SessionEvent::PermissionResolved {
            session_id: "sess-1".into(),
            request_id: "pr-c1".into(),
            decision: "cancelled".into(),
            scope: "once".into(),
        })
        .expect("镜像事件不得丢弃");
        assert_eq!(
            cancelled,
            RuntimeToHost::PermissionResolved {
                session_id: "sess-1".into(),
                request_id: "pr-c1".into(),
                decision: ResolvedDecision::Cancelled,
                scope: GrantScope::Once,
            }
        );
        // 信封形态=壳泵读的 type/payload：type 在信封层，payload 键 camelCase
        // （壳 normalize_event 递归转 snake 后与前端既有 permission.response case 对齐）
        let env = Envelope::wrap(1, "r-evt-1", &cancelled).unwrap();
        assert_eq!(env.msg_type, "permission.response");
        assert_eq!(
            env.payload,
            json!({
                "sessionId": "sess-1",
                "requestId": "pr-c1",
                "decision": "cancelled",
                "scope": "once"
            })
        );
        // 审批：用户应答回执（allow/session、deny/permanent 原样映射）
        let allowed = map_event(&SessionEvent::PermissionResolved {
            session_id: "sess-1".into(),
            request_id: "pr-c2".into(),
            decision: "allow".into(),
            scope: "session".into(),
        })
        .unwrap();
        assert!(matches!(
            allowed,
            RuntimeToHost::PermissionResolved {
                decision: ResolvedDecision::Allow,
                scope: GrantScope::Session,
                ..
            }
        ));
        let denied = map_event(&SessionEvent::PermissionResolved {
            session_id: "sess-1".into(),
            request_id: "pr-c3".into(),
            decision: "deny".into(),
            scope: "permanent".into(),
        })
        .unwrap();
        assert!(matches!(
            denied,
            RuntimeToHost::PermissionResolved {
                decision: ResolvedDecision::Deny,
                scope: GrantScope::Permanent,
                ..
            }
        ));

        // 提问：cancelled
        let q_cancelled = map_event(&SessionEvent::ClarifyResolved {
            session_id: "sess-1".into(),
            question_id: "q-c9".into(),
            decision: "cancelled".into(),
            answers: String::new(),
        })
        .expect("镜像事件不得丢弃");
        assert_eq!(
            q_cancelled,
            RuntimeToHost::ClarifyResolved {
                session_id: "sess-1".into(),
                question_id: "q-c9".into(),
                decision: ClarifyResolution::Cancelled,
                answers: String::new(),
            }
        );
        let env = Envelope::wrap(1, "r-evt-2", &q_cancelled).unwrap();
        assert_eq!(env.msg_type, "clarify.response");
        assert_eq!(
            env.payload,
            json!({"sessionId": "sess-1", "questionId": "q-c9", "decision": "cancelled", "answers": ""})
        );
        // 提问：已作答（wire 值 answered——前端按此值区分，不得套用审批的 allow）
        let q_answered = map_event(&SessionEvent::ClarifyResolved {
            session_id: "sess-1".into(),
            question_id: "q-c9".into(),
            decision: "answered".into(),
            answers: "方案 A".into(),
        })
        .unwrap();
        let env = Envelope::wrap(1, "r-evt-3", &q_answered).unwrap();
        assert_eq!(
            env.payload,
            json!({"sessionId": "sess-1", "questionId": "q-c9", "decision": "answered", "answers": "方案 A"})
        );
    }
}
