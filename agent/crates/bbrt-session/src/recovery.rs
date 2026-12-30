//! 崩溃恢复（D11 §9.2 重放协议）：
//! 事件镜像（agent_event）顺序重放 → 重建状态终态与上下文时间线；
//! 未决工具调用视为失败回填；未决提问/审批保留为 pending_gate（2026-12-24 前作废）——
//! 会话恢复时重发卡片、停在 waiting_*，用户回答后补工具结果续跑。
//!
//! 口径：WAL 双写里的 SQLite 侧是唯一重放源（JSONL 侧仅人读镜像，
//! D11 开放问题 6 已登记单写收敛方向）。

use bbrt_context::{Round, ToolCallRecord};
use bbrt_protocol::{CompactionMode, HistoryItem, RiskLevel, Usage, UsageTotals};
use bbrt_store::{EventRow, Store};

use crate::events::SessionEvent;
use crate::state::{self, SessionState};

/// 重放产物
#[derive(Debug)]
pub struct ReplayReport {
    /// 会话不存在时 None
    pub found: bool,
    /// 重放事件条数（seq 连续性校验通过的事件）
    pub replayed_events: u32,
    /// seq 断裂/缺失行数（>0 视为损坏 → 8012 语义，调用方降级只读快照）
    pub broken: u32,
    /// 重建出的会话终态
    pub final_state: SessionState,
    /// 重建出的历史轮次（user/assistant/tool；工具事件仅以摘要重建）。遇带摘要正文的
    /// compaction.done 行时替换为「压缩摘要轮 + 压缩时原样保留的尾部」（2026-12-06），
    /// 重启续会话保持压缩态
    pub history: Vec<Round>,
    /// 未决工具调用（执行中断定失败；recover 内已按「被中断」Tool 轮回填入
    /// history，字段保留供上报/测试断言）
    pub in_flight_tools: Vec<InFlightTool>,
    /// 未决门控（等用户回答问题 / 等审批）——2026-12-24：重启不再作废它们，
    /// 会话恢复时把卡片重发给宿主并停在 waiting_*；用户回答后补上工具结果并续跑
    pub pending_gate: Option<PendingGate>,
    /// 恢复期置 interrupted 的子 Agent run 条数（D16 §3.2；会话无 run 恒 0）
    pub interrupted_runs: u32,
    /// 最近一次模型响应是否出自当前模型（2026-12-05）：WAL 里最后一条
    /// assistant.done 晚于最后一条 model.switched 即 true。manager 据此决定是否
    /// 采信宿主按上游回报名解析的窗口（复活后首个请求就能按模型真实窗口判
    /// 压缩；切过模型后重启则不采，等新模型的响应回报名）
    pub response_under_current_model: bool,
    /// 尾部窗口截掉的更早事件条数（2026-12-24 D57 v7 §7.1）：>0 表示本次重放
    /// 只覆盖最近一段，而不是全会话
    pub truncated: u32,
}

impl Default for ReplayReport {
    fn default() -> Self {
        Self {
            found: false,
            replayed_events: 0,
            broken: 0,
            final_state: SessionState::Idle,
            history: vec![],
            in_flight_tools: vec![],
            pending_gate: None,
            interrupted_runs: 0,
            response_under_current_model: false,
            truncated: 0,
        }
    }
}

/// 执行中的工具调用（重放时遇 tool.call 后无配对 tool.result）
#[derive(Debug, Clone)]
pub struct InFlightTool {
    pub call_id: String,
    pub name: String,
}

/// 未决门控：重启时 WAL 里最后一个 clarify.request / permission.request 没有对应的
/// resolved 行。载荷来自 2026-12-24 起加宽的 WAL 行（question/options_json 或
/// tool/args_masked/preview/…）；更早的行只有 id，重建卡片时按缺省值兑。
#[derive(Debug, Clone, Default)]
pub struct PendingGate {
    /// clarify | permission
    pub kind: String,
    /// question_id / request_id
    pub id: String,
    /// 发起该门控的工具调用 id（回答/批准后补作它的工具结果）
    pub call_id: String,
    /// WAL 行原样载荷
    pub payload: serde_json::Value,
}

/// 从 WAL 载荷组一个 PendingGate：id 取 id_field（question_id / request_id），
/// call_id 优先取载荷里的 call_id，旧行没有就剥 id 的前缀（q- / pr-，live 口径
/// 就是 `format!("{prefix}{call_id}")`）
fn gate_from(
    kind: &str,
    v: serde_json::Value,
    id_field: &str,
    id_prefix: &str,
) -> PendingGate {
    let id = v
        .get(id_field)
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .to_string();
    let call_id = v
        .get("call_id")
        .and_then(|x| x.as_str())
        .map(str::to_string)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| id.strip_prefix(id_prefix).unwrap_or(&id).to_string());
    PendingGate {
        kind: kind.into(),
        id,
        call_id,
        payload: v,
    }
}

/// 恢复重放的尾部窗口（事件条数）——2026-12-24 D57 v7 §7.1：长命会话超过它时
/// 只回放最近一段（按 turn.start 对齐）而不是开头几句。按实测约 100 事件/回合，
/// 1 万事件≈100 轮，与压缩后上下文上限同量级
pub const RECOVER_WINDOW: u32 = 10_000;

/// 重放协议（D11 §9.2）：
/// 1) 完整性校验（seq 从 1 连续递增；断裂计数）
/// 2) 状态机重放（turn.start→running、stop/idle、permission.request→waiting、…）
/// 3) 上下文时间线重建（user.message 原文 / stream.done 的 usage / tool 摘要）
/// 4) 未决处理（in-flight 工具→失败回填；permission.request 无 response→作废）
pub fn recover(store: &Store, session_id: &str) -> ReplayReport {
    let mut report = ReplayReport::default();
    let Some(_row) = store.get_session(session_id).unwrap_or(None) else {
        return report;
    };
    report.found = true;
    report.final_state = SessionState::Idle;

    let (events, truncated) = store
        .events_tail_aligned(session_id, RECOVER_WINDOW, "turn.start")
        .unwrap_or_default();
    report.truncated = truncated;
    // 惰性历史：user.message 记原文；tool.call/tool.result 记摘要；assistant.done
    // 行带 text 原文（D36 起写入），重建时回填——2026-12-02 修复：此前恒空串，
    // revive 后模型看不到自己说过什么/结论是什么，只能靠 session_search/im_history
    // 找回上下文（UI 投影 wal_history 一直读原文，界面正常掩盖了模型侧的丢失）
    let mut open_tools: Vec<InFlightTool> = vec![];
    // 本回合 assistant 轮在 history 的下标——tool.call 回填 ToolCallRecord 的挂点
    // （turn.start/end、session.start 复位：回合外的 tool.call 不挂，坏行防御）
    let mut turn_assistant: Option<usize> = None;
    let mut last_seq = 0i64;
    let mut in_turn = false;
    // 待入历史的用户输入（原文, 附件）——落 Round::User 的时机在首个 assistant.done
    // （或 turn.end/中断收尾），此前先挂起
    let mut pending_user: Option<(String, Vec<bbrt_context::AttachmentRef>)> = None;
    // 已受理未注入的补充指令（D49 `user.steer` 行；seq, 原文, 附件）。入史时机=
    // `steer.injected` 行（运行时在步界安全点写的——与 live 顺序一致）；无注入行
    // 的残留（受理后崩溃）在 turn.end / 恢复收尾 flush。**绝不**夹在
    // Assistant(tool_calls) 与其 Tool 结果之间（OpenAI 要求 tool 结果紧跟 tool_calls）
    let mut pending_steers: Vec<(u64, String, Vec<bbrt_context::AttachmentRef>)> = Vec::new();
    // 未决门控（clarify / permission）：2026-12-24 起重启后保留——见 PendingGate
    let mut pending_gate: Option<PendingGate> = None;
    // 本步思考全文（assistant.thinking 行，置于 assistant.done 前）：挂到紧随的
    // assistant 轮（2026-12-05 回传：重启续会话后模型仍带着工具循环里的思考）
    let mut pending_thinking: String = String::new();
    // 「最近一次响应出自当前模型」的判定素材：最后一条 assistant.done 与最后一条
    // model.switched 的 seq 先后
    let mut last_done_seq: Option<i64> = None;
    let mut last_switch_seq: Option<i64> = None;

    for ev in events {
        // ① seq 连续性
        if ev.seq != last_seq + 1 {
            report.broken += 1;
            last_seq = ev.seq; // 断裂后继续重放（计数上报，不中断）
            continue;
        }
        last_seq = ev.seq;
        report.replayed_events += 1;

        // ②③ 状态与时间线（按 loop_runner 的 WAL 写入点对应）
        match ev.type_.as_str() {
            "session.start" => {
                report.final_state = SessionState::Idle;
                turn_assistant = None;
            }
            "turn.start" => {
                in_turn = true;
                report.final_state = SessionState::Running;
                turn_assistant = None;
                pending_thinking.clear();
            }
            "user.text" => {
                // payload: {"text":"...","attachments":[...]?}（loop_runner 写入契约）；
                // 解析失败退回裸 payload。附件随行还原（2026-11-26：重启续会话后
                // 模型仍知道有哪些附件；图像数据按路径重新读盘）
                let parsed = serde_json::from_str::<serde_json::Value>(&ev.payload).ok();
                let text = parsed
                    .as_ref()
                    .and_then(|v| v.get("text").and_then(|x| x.as_str()).map(str::to_string))
                    .unwrap_or_else(|| ev.payload.clone());
                let attachments = parsed
                    .as_ref()
                    .and_then(|v| v.get("attachments"))
                    .and_then(|x| {
                        serde_json::from_value::<Vec<bbrt_context::AttachmentRef>>(x.clone()).ok()
                    })
                    .unwrap_or_default();
                pending_user = Some((text, attachments));
            }
            // D49 补充指令受理行：挂起等注入（payload {seq,text,attachments?}）
            "user.steer" => {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&ev.payload) {
                    let seq = v.get("seq").and_then(|x| x.as_u64()).unwrap_or(0);
                    let text = v
                        .get("text")
                        .and_then(|x| x.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let attachments = v
                        .get("attachments")
                        .and_then(|x| {
                            serde_json::from_value::<Vec<bbrt_context::AttachmentRef>>(x.clone())
                                .ok()
                        })
                        .unwrap_or_default();
                    pending_steers.push((seq, text, attachments));
                }
            }
            // 注入行：这些 seq 在步界入了模型输入 → 同序落 Round::User（同一步界
            // 多条合并成一轮，与 loop_runner::drain_steers 同形态）。此处是安全点
            // （运行时只在模型调用前写），不会夹进 tool_calls 与结果之间
            "steer.injected" => {
                let seqs: Vec<u64> = serde_json::from_str::<serde_json::Value>(&ev.payload)
                    .ok()
                    .and_then(|v| {
                        v.get("seqs")?
                            .as_array()?
                            .iter()
                            .map(|x| x.as_u64())
                            .collect()
                    })
                    .unwrap_or_default();
                let batch: Vec<_> = pending_steers
                    .iter()
                    .filter(|(s, _, _)| seqs.contains(s))
                    .cloned()
                    .collect();
                pending_steers.retain(|(s, _, _)| !seqs.contains(s));
                flush_steers(&mut report.history, batch);
            }
            // 丢弃行：仍在挂起的对应 seq 移除（不进模型历史）；已注入的忽略
            "steer.dropped" => {
                let seqs: Vec<u64> = serde_json::from_str::<serde_json::Value>(&ev.payload)
                    .ok()
                    .and_then(|v| {
                        v.get("seqs")?
                            .as_array()?
                            .iter()
                            .map(|x| x.as_u64())
                            .collect()
                    })
                    .unwrap_or_default();
                pending_steers.retain(|(s, _, _)| !seqs.contains(s));
            }
            "assistant.thinking" => {
                // payload: {"text":"..."}（loop_runner 写入契约）；回合外的行不挂
                if in_turn {
                    pending_thinking = serde_json::from_str::<serde_json::Value>(&ev.payload)
                        .ok()
                        .and_then(|v| v.get("text").and_then(|x| x.as_str()).map(str::to_string))
                        .unwrap_or_default();
                }
            }
            "assistant.done" => {
                // 一轮模型输出完成（含纯文本轮）：入 assistant 轮，text=回复原文
                // 回填（旧行缺字段 → 空串降级同旧口径——D36 前的 WAL 行无 text）
                if in_turn {
                    if let Some((content, attachments)) = pending_user.take() {
                        report.history.push(Round::User {
                            content,
                            attachments,
                        });
                    }
                    let parsed = serde_json::from_str::<serde_json::Value>(&ev.payload).ok();
                    let text = parsed
                        .as_ref()
                        .and_then(|v| v.get("text").and_then(|x| x.as_str()).map(str::to_string))
                        .unwrap_or_default();
                    report.history.push(Round::Assistant {
                        content: text,
                        tool_calls: vec![],
                        thinking: std::mem::take(&mut pending_thinking),
                    });
                    turn_assistant = Some(report.history.len() - 1);
                    last_done_seq = Some(ev.seq);
                }
            }
            "model.switched" => {
                last_switch_seq = Some(ev.seq);
            }
            "tool.call" => {
                // payload: {"call_id":"..","tool":"..","args":"<脱敏>"}（args=D33
                // §3.4 补记；旧行缺 → 摘要空串）。ToolCallRecord 挂回本回合
                // assistant 轮——revive 后 wire 形态与 live 一致（assistant 消息带
                // tool_calls 声明，role:tool 的 tool_call_id 才有归属）；无挂点
                // （坏行/回合外）只登记未决不入轮
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&ev.payload) {
                    let call_id = v
                        .get("call_id")
                        .and_then(|x| x.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let name = v
                        .get("tool")
                        .and_then(|x| x.as_str())
                        .unwrap_or_default()
                        .to_string();
                    // 回传用的原始参数（2026-12-05）：WAL 存的是脱敏后的参数串，
                    // 合法 JSON 才拿来回放（坏行/缺字段=空，回传层落 "{}" 占位）
                    let arguments = v
                        .get("args")
                        .and_then(|x| x.as_str())
                        .filter(|s| serde_json::from_str::<serde_json::Value>(s).is_ok())
                        .map(str::to_string)
                        .unwrap_or_default();
                    open_tools.push(InFlightTool {
                        call_id: call_id.clone(),
                        name: name.clone(),
                    });
                    if let Some(idx) = turn_assistant {
                        if let Some(Round::Assistant { tool_calls, .. }) =
                            report.history.get_mut(idx)
                        {
                            tool_calls.push(ToolCallRecord {
                                id: call_id,
                                name,
                                args_digest: v
                                    .get("args")
                                    .and_then(|x| x.as_str())
                                    .map(bbrt_sec::masking::args_digest)
                                    .unwrap_or_default(),
                                arguments,
                            });
                        }
                    }
                }
                report.final_state = SessionState::Running;
            }
            "tool.result" => {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&ev.payload) {
                    let call_id = v
                        .get("call_id")
                        .and_then(|x| x.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let idx = open_tools.iter().position(|t| t.call_id == call_id);
                    if let Some(i) = idx {
                        let tool = open_tools.remove(i);
                        report.history.push(Round::Tool {
                            call_id: tool.call_id,
                            name: tool.name,
                            summary: v
                                .get("summary")
                                .and_then(|x| x.as_str())
                                .unwrap_or("")
                                .to_string(),
                        });
                    }
                }
            }
            "permission.request" => {
                report.final_state = SessionState::WaitingPermission;
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&ev.payload) {
                    pending_gate = Some(gate_from("permission", v, "request_id", "pr-"));
                }
            }
            // permission.resolved（用户答案）/ auto_denied（无人值守自动拒）都关闭门控
            "permission.resolved" | "permission.auto_denied" => {
                pending_gate = None;
                report.final_state = SessionState::Running;
            }
            // 2026-12-24：未决提问不再作废（D20 的旧口径）——载荷进 pending_gate，
            // 会话恢复时重发卡片并停在 waiting_clarify，回答后补工具结果续跑
            "clarify.request" => {
                report.final_state = SessionState::WaitingClarify;
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&ev.payload) {
                    pending_gate = Some(gate_from("clarify", v, "question_id", "q-"));
                }
            }
            "clarify.resolved" => {
                pending_gate = None;
                report.final_state = SessionState::Running;
            }
            "turn.end" => {
                in_turn = false;
                turn_assistant = None;
                // 门控只能在回合内：回合收口（正常/中断/取消）即不再有未决门控
                pending_gate = None;
                // 没等到 assistant.done 的半截思考不跨回合挂到下一轮
                pending_thinking.clear();
                if let Some((content, attachments)) = pending_user.take() {
                    report.history.push(Round::User {
                        content,
                        attachments,
                    });
                }
                // 回合正常收口时仍挂起的补充（D49：未被 drop、归还前续跑前崩溃）
                // → 入史，下一回合模型看得到用户说过什么
                flush_steers(&mut report.history, std::mem::take(&mut pending_steers));
                report.final_state = SessionState::Idle;
            }
            "session.ended" => {
                pending_gate = None;
                report.final_state = SessionState::Ended;
            }
            // 压缩态恢复点（2026-12-06）：带摘要正文的行把内存历史替换成「摘要轮 +
            // 压缩时原样保留的尾部」——重启续会话保持压缩态，不再全量还原后重压。
            // 没有正文的行照旧忽略：2026-12-03~05 的旧行只有释放量；清理方式不落
            // 摘要（旧结果原文仍在各自的 tool.result 行里，重启后重清一次即可）
            "compaction.done" => {
                if let Some(checkpoint) = compaction_checkpoint(&ev.payload) {
                    restore_compacted(&mut report, checkpoint, pending_user.is_some());
                    // 更早的未决工具调用已被摘要覆盖：挂点与未决表随旧历史一起作废
                    open_tools.clear();
                    turn_assistant = None;
                    pending_thinking.clear();
                    pending_gate = None;
                }
            }
            _ => {}
        }
    }

    // ④ 未决处理
    report.in_flight_tools = open_tools;
    report.pending_gate = pending_gate;
    // 中断的 turn：残留 pending_user 一并入历史（用户输入不丢）
    if in_turn {
        if let Some((content, attachments)) = pending_user.take() {
            report.history.push(Round::User {
                content,
                attachments,
            });
        }
        // 未决门控保留 waiting_*（不降级为 Paused）——它等的就是用户，不是错误
        let gate_pending = report.pending_gate.is_some();
        if !gate_pending
            && matches!(
                report.final_state,
                SessionState::Running | SessionState::WaitingPermission | SessionState::WaitingClarify
            )
        {
            report.final_state =
                state::pause(SessionState::Running).unwrap_or(SessionState::Paused);
        }
    }
    // 未决工具回填（2026-12-02 与 assistant 原文回填同批）：执行中断的工具以
    // 「被中断」Tool 轮入史，对齐 live 停止作废审批的「[被阻止 code]」形态——
    // 模型能看到该调用未完成而非凭空缺一条结果；此前 ReplayReport 声称
    // 「由调用方入 history 回填」但全仓无消费者。位置天然在史末（未决=最后一步），
    // 二次 revive 重放同批 WAL 时幂等
    // 2026-12-24：未决门控那个调用不回填——它没丢，等用户回答/批准后补真实结果
    let gated_call = report
        .pending_gate
        .as_ref()
        .map(|g| g.call_id.clone())
        .unwrap_or_default();
    for t in &report.in_flight_tools {
        if !gated_call.is_empty() && t.call_id == gated_call {
            continue;
        }
        report.history.push(Round::Tool {
            call_id: t.call_id.clone(),
            name: t.name.clone(),
            summary: "[被中断] 工具调用未完成（会话中断/重启），需要时请重新执行".into(),
        });
    }
    // 回合中途崩溃时仍挂起的补充（受理后未注入；D49 §3.4）→ 入史。置于未决工具
    // 回填**之后**：否则会夹在带 tool_calls 的 Assistant 与其（被中断）结果之间
    flush_steers(&mut report.history, std::mem::take(&mut pending_steers));
    // 「最近一次响应出自当前模型」：有响应，且其后没有再切过模型
    report.response_under_current_model =
        matches!((last_done_seq, last_switch_seq), (Some(d), s) if s.is_none_or(|s| d > s));
    // ⑤ 子 Agent run 收口（D16 §3.2）：进程已死，running 态 run 一律置
    // interrupted（幂等；不做 run 级断点续跑——一次性语义，可重发）
    report.interrupted_runs = store.interrupt_running_runs(session_id).unwrap_or(0) as u32;
    report
}

/// 恢复后的 SessionReady 事件构造（bin 装配：session.start 带 historyRef 时）
pub fn ready_event(session_id: &str, report: &ReplayReport) -> SessionEvent {
    SessionEvent::SessionReady {
        session_id: session_id.to_string(),
        restored: report.found,
        replayed_events: report.replayed_events,
    }
}

/// 挂起的补充指令入史（D49；与 `loop_runner::drain_steers` 同形态：单条=前缀+正文，
/// 多条=`#N` 编号合并成一轮）。空批次不动
fn flush_steers(
    history: &mut Vec<Round>,
    batch: Vec<(u64, String, Vec<bbrt_context::AttachmentRef>)>,
) {
    if batch.is_empty() {
        return;
    }
    let mut attachments = Vec::new();
    let body = if batch.len() == 1 {
        attachments.extend(batch[0].2.iter().cloned());
        batch[0].1.clone()
    } else {
        let mut s = String::new();
        for (i, (_, text, atts)) in batch.iter().enumerate() {
            s.push_str(&format!("#{} {}\n", i + 1, text));
            attachments.extend(atts.iter().cloned());
        }
        s.trim_end().to_string()
    };
    history.push(Round::User {
        content: format!("{}\n{}", crate::loop_runner::STEER_PREFIX, body),
        attachments,
    });
}

/// `compaction.done` 行里的压缩态（2026-12-06）
struct CompactionCheckpoint {
    /// 摘要轮（正文 + 逐字锚点）
    round: Round,
    /// 压缩时原样保留的尾部轮数（loop_runner 写入 `out.kept_rounds`）
    kept_rounds: usize,
}

/// 解析 `compaction.done` 载荷；没有摘要正文的行（旧行 / 清理方式）返回 None
fn compaction_checkpoint(payload: &str) -> Option<CompactionCheckpoint> {
    let v = serde_json::from_str::<serde_json::Value>(payload).ok()?;
    let body = v
        .get("summary")?
        .as_str()
        .filter(|s| !s.trim().is_empty())?
        .to_string();
    let anchor = v
        .get("anchor")
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .to_string();
    let kept_rounds = v.get("kept_rounds").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
    Some(CompactionCheckpoint {
        round: Round::Compaction { body, anchor },
        kept_rounds,
    })
}

/// 把已重建的历史替换成「摘要轮 + 尾部」。
///
/// 尾部 = 此行之前已重建出的最后 `kept_rounds` 轮：压缩时它们没被动过、摘要也
/// 不覆盖，靠原文续接——只还原摘要 + 之后的轮次会把它们丢掉。
///
/// - `pending_user`：压缩发生在回合第一步时，用户消息在 live 历史里（算在
///   `kept_rounds` 内），重建流程里它还挂在 pending、此后的 assistant.done /
///   turn.end 才入史——这里少取一轮，入史后次序与 live 一致；
/// - harness 提醒等不入 WAL 的轮次让重建历史略短：取到头为止；
/// - 尾部不以没有归属的工具结果开头（与 live 的切点对齐同口径：落在工具结果上
///   就前挪到发起它的 assistant）。
fn restore_compacted(report: &mut ReplayReport, cp: CompactionCheckpoint, pending_user: bool) {
    let mut kept = cp.kept_rounds;
    if pending_user {
        kept = kept.saturating_sub(1);
    }
    // start == len 表示尾部为空（没有可对齐的轮次）
    let mut start = report.history.len().saturating_sub(kept);
    while start < report.history.len() && matches!(report.history[start], Round::Tool { .. }) {
        start -= 1;
    }
    let mut restored = Vec::with_capacity(1 + report.history.len() - start);
    restored.push(cp.round);
    restored.extend_from_slice(&report.history[start..]);
    report.history = restored;
}

/// user.text 行的附件投影（缺失/坏数据 → 空；旧 WAL 行无此字段）
fn wal_attachments(payload: &serde_json::Value) -> Vec<bbrt_protocol::Attachment> {
    payload
        .get("attachments")
        .and_then(|x| serde_json::from_value::<Vec<bbrt_protocol::Attachment>>(x.clone()).ok())
        .unwrap_or_default()
}

/// WAL → 会话历史条目（session.history 回执投影，与 recover 同一数据源）。
/// user.text/assistant.done 落原文；tool.call+tool.result 按 call_id 配对
/// （ok/summary 旧行可缺 → name-only）。审批/澄清卡是即时交互不入历史。
/// turn.start/end 行的 created_at 配对盖 user 条目 ts/turnDoneAt——折叠统计行
/// 冻结用时回放还原；assistant.thinking → Reasoning（D33 思考回放批次）；
/// turn.error → Error（2026-11-23：错误卡重开保留）；turn.limit → TurnLimit
/// （2026-12-01 步数收口软化：提示卡重开保留）；compaction.done → Compaction
/// （2026-12-03：压缩灰条重开保留；2026-12-06 起随带方式/尾部轮数/摘要正文）。
pub fn wal_history(events: &[EventRow]) -> Vec<HistoryItem> {
    let mut items: Vec<HistoryItem> = Vec::new();
    let mut turn_started_at: Option<i64> = None;
    // D57 v6 §2.2：在后台回合里——本回合的一切都不进历史投影（用户看不到），
    // 直到遇到下一条 bg 不为 true 的 user.text
    let mut in_bg_turn = false;
    for ev in events {
        let payload: serde_json::Value = match serde_json::from_str(&ev.payload) {
            Ok(v) => v,
            Err(_) => continue, // 坏行跳过（历史加载不因单行损坏整体失败）
        };
        // 回合边界先判：user.text 决定进入/退出后台段；其余行在后台段内直接跳过
        if ev.type_ == "user.text" {
            in_bg_turn = payload
                .get("bg")
                .and_then(|x| x.as_bool())
                .unwrap_or(false);
            if in_bg_turn {
                continue;
            }
        } else if in_bg_turn {
            continue;
        }
        let str_field = |key: &str| {
            payload
                .get(key)
                .and_then(|x| x.as_str())
                .map(str::to_string)
        };
        match ev.type_.as_str() {
            // 续跑起点（resume_turn 的 turn.start{resumed} 行）：之前的「回合已中断」
            // 错误卡已处置（用户重试/换模型续跑），重开回放不再还原——只留后续
            // turn.start 之后的条目（续跑成功的新回答/新失败的新错误卡）
            "turn.start" => {
                turn_started_at = Some(ev.created_at);
                if payload.get("resumed").and_then(|x| x.as_bool()).unwrap_or(false) {
                    while matches!(items.last(), Some(HistoryItem::Error { .. })) {
                        items.pop();
                    }
                }
            }
            "user.text" => {
                if let Some(text) = str_field("text") {
                    items.push(HistoryItem::User {
                        text,
                        ts: turn_started_at,
                        turn_done_at: None,
                        attachments: wal_attachments(&payload),
                        llm_calls: None,
                        steer: None,
                        // D61 v2（2026-12-30）：外部注入（进化事项通知/D56 外部事件）
                        // 带 source=external——投影到历史供前端按系统通知样式渲染
                        source: str_field("source"),
                    });
                }
            }
            // D49 补充指令受理行：同款 user 条目带 steer 标记（state 缺省=受理未处置）。
            // ts=行时刻（受理时间），turnDoneAt 不回填（不是回合起点）
            "user.steer" => {
                if let Some(text) = str_field("text") {
                    items.push(HistoryItem::User {
                        text,
                        ts: Some(ev.created_at),
                        turn_done_at: None,
                        attachments: wal_attachments(&payload),
                        llm_calls: None,
                        steer: Some(bbrt_protocol::SteerMark {
                            seq: payload.get("seq").and_then(|x| x.as_u64()).unwrap_or(0),
                            state: None,
                        }),
                        // 补充指令不是外部注入（用户自己发的），source 不投影
                        source: None,
                    });
                }
            }
            // 注入/丢弃行：回写对应 seq 的 steer 条目处置状态（已不在历史里的 seq 忽略）
            "steer.injected" | "steer.dropped" => {
                let state = if ev.type_ == "steer.injected" {
                    bbrt_protocol::SteerState::Injected
                } else {
                    bbrt_protocol::SteerState::Dropped
                };
                let seqs: Vec<u64> = payload
                    .get("seqs")
                    .and_then(|x| x.as_array())
                    .map(|a| a.iter().filter_map(|v| v.as_u64()).collect())
                    .unwrap_or_default();
                for it in items.iter_mut() {
                    if let HistoryItem::User {
                        steer: Some(bbrt_protocol::SteerMark { seq, state: st }),
                        ..
                    } = it
                    {
                        if seqs.contains(seq) {
                            *st = Some(state);
                        }
                    }
                }
                // 丢弃另出一条系统提示（文案在前端单源「{n} 条补充指令未处理」）
                if state == bbrt_protocol::SteerState::Dropped && !seqs.is_empty() {
                    items.push(HistoryItem::SteerDropped {
                        count: seqs.len() as u32,
                    });
                }
            }
            // 思考全文（D33 思考回放：置于 assistant.done 前，回放顺序=直播顺序）
            "assistant.thinking" => {
                if let Some(text) = str_field("text") {
                    if !text.is_empty() {
                        items.push(HistoryItem::Reasoning { text });
                    }
                }
            }
            // 旧 WAL 行无 text → 跳过（无法渲染的空 assistant 轮）
            "assistant.done" => {
                // 本回合 LLM 调用数（2026-12-02）：每行=一次完成的模型响应（与直播
                // stream.done 在同处先后发出，口径一致）。空正文的行同样计入——模型
                // 无正文直调工具的步骤在条目投影里没有边界，前端无法从 stages 反推。
                // 补充行（D49 steer）不是回合起点，打最后一个**非补充** user
                if let Some(HistoryItem::User { llm_calls, .. }) = items
                    .iter_mut()
                    .rev()
                    .find(|it| matches!(it, HistoryItem::User { steer: None, .. }))
                {
                    *llm_calls = Some(llm_calls.unwrap_or(0) + 1);
                }
                if let Some(text) = str_field("text") {
                    if !text.is_empty() {
                        items.push(HistoryItem::Assistant { text });
                    }
                }
            }
            // 回合错误（2026-11-23 修「错误信息不保留」）：重开回放错误卡，
            // 用户能看到 agent 为何没回复（模型不可用/流中断/超限等）
            "turn.error" => {
                // 回合级信息（2026-12-02）：错误终止了回合时随行落盘，重开回放错误卡
                // 升级为回合级收尾卡；旧行/非回合级错误无此字段 → None
                let turn = payload
                    .get("turn")
                    .cloned()
                    .and_then(|v| serde_json::from_value::<bbrt_protocol::TurnEndInfo>(v).ok());
                // 模型调用失败的结构化详情（2026-12-06）：旧行没有 → None
                let detail = payload
                    .get("detail")
                    .cloned()
                    .and_then(|v| serde_json::from_value::<bbrt_protocol::ErrorDetail>(v).ok());
                items.push(HistoryItem::Error {
                    code: payload.get("code").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
                    message: str_field("message").unwrap_or_default(),
                    fatal: payload
                        .get("fatal")
                        .and_then(|x| x.as_bool())
                        .unwrap_or(false),
                    turn,
                    detail,
                });
            }
            // 输出截断（2026-12-02）：重开回放提示卡——回复被长度上限截断，旧实现按
            // 正常完成静默收口；文案在前端单源
            "turn.truncated" => items.push(HistoryItem::TurnTruncated),
            // 回合步数收口（2026-12-01 软化）：重开回放提示卡——上轮到步数
            // 上限停在半路，回复「继续」接续；文案在前端单源，此处只透传步数
            "turn.limit" => {
                items.push(HistoryItem::TurnLimit {
                    steps: payload.get("steps").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
                });
            }
            // 上下文压缩完成（2026-12-03）：重开回放「已压缩」灰条——压缩过程在
            // 直播是瞬态条（compaction.event start→done 原位替换），凭此行重开可见
            // 该回合压缩过上下文与释放量；文案在前端单源。2026-12-06 起随带方式/
            // 尾部轮数/摘要正文（旧行与清理方式没有正文 → None）
            "compaction.done" => items.push(HistoryItem::Compaction {
                freed_tokens: payload
                    .get("freed_tokens")
                    .and_then(|x| x.as_u64())
                    .unwrap_or(0),
                degraded: payload
                    .get("degraded")
                    .and_then(|x| x.as_bool())
                    .unwrap_or(false),
                mode: payload
                    .get("mode")
                    .and_then(|x| serde_json::from_value::<CompactionMode>(x.clone()).ok()),
                kept_rounds: payload
                    .get("kept_rounds")
                    .and_then(|x| x.as_u64())
                    .map(|v| v as u32),
                summary: payload
                    .get("summary")
                    .and_then(|x| x.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_string),
                degraded_reason: str_field("degraded_reason"),
            }),
            "tool.call" => items.push(HistoryItem::Tool {
                call_id: str_field("call_id").unwrap_or_default(),
                tool: str_field("tool").unwrap_or_default(),
                ok: None,
                summary: None,
                // D33 §3.4：脱敏参数透传（旧 WAL 行无此字段 → None 降级）
                args: str_field("args"),
                risk: None,
                exit_code: None,
                duration_ms: None,
                blocked_code: None,
                truncated: None,
            }),
            "tool.result" => {
                let call_id = str_field("call_id").unwrap_or_default();
                // 从尾向找同 call_id 未配对的 tool 行（同 call_id 不会重复出现）
                if let Some(HistoryItem::Tool { ok, summary, .. }) =
                    items.iter_mut().rev().find(|it| matches!(it, HistoryItem::Tool { call_id: c, ok: None, .. } if *c == call_id))
                {
                    *ok = payload.get("ok").and_then(|x| x.as_bool());
                    *summary = str_field("summary");
                }
            }
            // hook 执行行（D50：过程区「hooks」组回放；旁路观察行，不进模型
            // 上下文——与 permission.request 入状态不入史不同，它连状态也不改）
            "hook.run" => {
                let summary = str_field("reason")
                    .or_else(|| str_field("stdout_head"))
                    .map(|s| {
                        // WAL 里 reason 已 ≤2KB，投影再收一道 200 字防卡面
                        s.chars().take(200).collect::<String>()
                    });
                items.push(HistoryItem::Hook {
                    event: str_field("event").unwrap_or_else(|| "Unknown".into()),
                    hook_id: str_field("hookId").unwrap_or_default().into(),
                    source: str_field("source").unwrap_or_default().into(),
                    decision: str_field("decision").map(Into::into),
                    duration_ms: payload.get("durationMs").and_then(|x| x.as_u64()),
                    summary,
                });
            }
            // 收口时刻回填最后一个 user 条目（与直播收口盖 turnDoneAt 同口径）
            "turn.end" => {
                // 用户中断（2026-12-02）：turn.end 的 interrupted 旗 → 提示条目（与步数/
                // 截断同款重开回放——此前中断的半截回复按正常完成静默呈现）；旧行无此
                // 字段 → false 不出条目。置于回填之前：条目落回合最末。中断优先于步数
                // 收口（与直播 stateChanged 的 reason 取值同序）：同回合两者皆真时
                // 顶掉前一行已投影的步数提示，只留一条
                if payload
                    .get("interrupted")
                    .and_then(|x| x.as_bool())
                    .unwrap_or(false)
                {
                    if matches!(items.last(), Some(HistoryItem::TurnLimit { .. })) {
                        items.pop();
                    }
                    items.push(HistoryItem::TurnInterrupted);
                }
                // 收口时刻回填最后一个**非补充** user 的 turnDoneAt（D49：补充行不是
                // 回合起点，与直播收口盖 turnDoneAt 同口径）
                if let Some(HistoryItem::User { turn_done_at, .. }) = items
                    .iter_mut()
                    .rev()
                    .find(|it| matches!(it, HistoryItem::User { steer: None,
                        source: None, .. }))
                {
                    *turn_done_at = Some(ev.created_at);
                }
            }
            _ => {}
        }
    }
    items
}

/// WAL → 最近一次模型调用用量（D36：session.history.lastUsage，重启后输入框状态条恢复）。
/// 数据源=倒序找最后一条带 usage_in 的 assistant.done（cached_tokens/model 旧行缺省=未知）。
pub fn wal_last_usage(events: &[EventRow]) -> Option<Usage> {
    for ev in events.iter().rev() {
        if ev.type_ != "assistant.done" {
            continue;
        }
        let Ok(payload) = serde_json::from_str::<serde_json::Value>(&ev.payload) else {
            continue; // 坏行跳过（不影响历史加载）
        };
        let Some(in_tokens) = payload.get("usage_in").and_then(|x| x.as_u64()) else {
            continue; // 旧行缺 usage → 继续往前找
        };
        return Some(Usage {
            in_tokens,
            out_tokens: payload
                .get("usage_out")
                .and_then(|x| x.as_u64())
                .unwrap_or(0),
            cached_tokens: payload.get("cached_tokens").and_then(|x| x.as_u64()),
            model: payload
                .get("model")
                .and_then(|x| x.as_str())
                .map(str::to_string),
        });
    }
    None
}

/// WAL → 会话累计模型用量（2026-12-03：session.history.sessionUsage，输入框状态条
/// 「缓存」改会话平均口径的数据源）。与 wal_last_usage 同数据源：assistant.done 行
/// 带 usage_in 计 calls/in；带 cached_tokens 另计缓存三桶（cachedIn=缓存桶内行的 in
/// 合计，平均分母只含可比步）；model=最后一个非空。旧行缺 usage 整行跳过
pub fn wal_usage_totals(events: &[EventRow]) -> UsageTotals {
    let mut totals = UsageTotals {
        in_tokens: 0,
        cached_tokens: 0,
        cached_in_tokens: 0,
        calls: 0,
        cached_calls: 0,
        model: None,
    };
    for ev in events {
        if ev.type_ != "assistant.done" {
            continue;
        }
        let Ok(payload) = serde_json::from_str::<serde_json::Value>(&ev.payload) else {
            continue; // 坏行跳过（不影响历史加载）
        };
        let Some(in_tokens) = payload.get("usage_in").and_then(|x| x.as_u64()) else {
            continue; // 旧行缺 usage → 整行不进累计
        };
        totals.calls += 1;
        totals.in_tokens += in_tokens;
        if let Some(cached) = payload.get("cached_tokens").and_then(|x| x.as_u64()) {
            totals.cached_calls += 1;
            totals.cached_tokens += cached;
            totals.cached_in_tokens += in_tokens;
        }
        if let Some(m) = payload.get("model").and_then(|x| x.as_str()) {
            if !m.is_empty() {
                totals.model = Some(m.to_string());
            }
        }
    }
    totals
}

/// WAL → run 历史条目（D33 §3.3 run.history 回执投影，侧栏子 agent 过程回放）。
/// 数据源=events_by_run 过滤行：subagent.spawn→User
/// （payload.task 摘要——回放有任务种子）、
/// subagent.trace 的 text→Assistant / reasoning→Reasoning（delta 行不落 WAL，
/// 到此的恒为整段）/ tool_call+tool_result 按 call_id 配对→Tool
/// （args=脱敏原文；risk/exit/duration/blocked/truncated 2026-12-12 起随行
/// 投影，旧行缺省）。其余 run 行（input/cancel/join 等）
/// 忽略——侧栏只要过程流。
pub fn wal_run_history(events: &[EventRow]) -> Vec<HistoryItem> {
    let mut items: Vec<HistoryItem> = Vec::new();
    for ev in events {
        let payload: serde_json::Value = match serde_json::from_str(&ev.payload) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let str_field = |key: &str| {
            payload
                .get(key)
                .and_then(|x| x.as_str())
                .map(str::to_string)
        };
        match ev.type_.as_str() {
            "subagent.spawn" => {
                if let Some(task) = str_field("task") {
                    if !task.is_empty()
                        && !items
                            .iter()
                            .any(|it| matches!(it, HistoryItem::User { .. }))
                    {
                        items.push(HistoryItem::User {
                            text: task,
                            // run 级行无 turn.start/end——侧栏回放不带冻结用时
                            ts: None,
                            turn_done_at: None,
                            attachments: vec![],
                            llm_calls: None,
                            steer: None,
                            // 子 agent 任务书不是外部注入，source 不投影
                            source: None,
                        });
                    }
                }
            }
            "subagent.trace" => {
                // payload=SubagentTraceItem 序列化（tag=kind、字段 camelCase——与 wire 同构）
                match payload.get("kind").and_then(|x| x.as_str()) {
                    Some("text") => {
                        let text = str_field("text").unwrap_or_default();
                        if !text.is_empty() {
                            items.push(HistoryItem::Assistant { text });
                        }
                    }
                    Some("reasoning") => {
                        if payload.get("delta").and_then(|x| x.as_bool()) == Some(true) {
                            continue; // 增量行不入回放（防手写 WAL 混入）
                        }
                        let text = str_field("text").unwrap_or_default();
                        if !text.is_empty() {
                            items.push(HistoryItem::Reasoning { text });
                        }
                    }
                    Some("tool_call") => items.push(HistoryItem::Tool {
                        call_id: str_field("callId").unwrap_or_default(),
                        tool: str_field("tool").unwrap_or_default(),
                        ok: None,
                        summary: None,
                        args: str_field("argsMasked"),
                        risk: payload
                            .get("risk")
                            .and_then(|x| x.as_str())
                            .and_then(|r| serde_json::from_value::<RiskLevel>(r.into()).ok()),
                        exit_code: None,
                        duration_ms: None,
                        blocked_code: None,
                        truncated: None,
                    }),
                    Some("tool_result") => {
                        let call_id = str_field("callId").unwrap_or_default();
                        if let Some(HistoryItem::Tool {
                            ok,
                            summary,
                            exit_code,
                            duration_ms,
                            blocked_code,
                            truncated,
                            ..
                        }) = items.iter_mut().rev().find(|it| matches!(it, HistoryItem::Tool { call_id: c, ok: None, .. } if *c == call_id))
                        {
                            *ok = payload.get("ok").and_then(|x| x.as_bool());
                            *summary = str_field("summary");
                            *exit_code = payload
                                .get("exitCode")
                                .and_then(|x| x.as_i64())
                                .map(|c| c as i32);
                            *duration_ms = payload.get("durationMs").and_then(|x| x.as_u64());
                            *blocked_code = payload
                                .get("blockedCode")
                                .and_then(|x| x.as_u64())
                                .map(|c| c as u32);
                            *truncated = Some(
                                payload
                                    .get("truncated")
                                    .and_then(|x| x.as_bool())
                                    .unwrap_or(false),
                            );
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    items
}

#[cfg(test)]
mod history_tests {
    use super::*;

    /// run 回放投影：subagent.spawn 带 task → User 种子；
    /// 过程 subagent.trace tool_call/tool_result 配对 → Tool（args=脱敏原文）
    #[test]
    fn run_history_projects_spawn_seed_and_trace() {
        let events = vec![
            ev(
                1,
                "subagent.spawn",
                r#"{"run_id":"r-1","eta_hint_ms":1000,"task":"修复登录 bug"}"#,
            ),
            ev(
                2,
                "subagent.trace",
                r#"{"kind":"tool_call","callId":"t1","tool":"Bash","argsMasked":"{\"command\":\"cargo test\"}","risk":"low"}"#,
            ),
            ev(
                3,
                "subagent.trace",
                r#"{"kind":"tool_result","callId":"t1","ok":true,"summary":"51 passed","durationMs":1200}"#,
            ),
        ];
        let items = wal_run_history(&events);
        assert_eq!(items.len(), 2);
        match &items[0] {
            HistoryItem::User { text, .. } => assert_eq!(text, "修复登录 bug"),
            other => panic!("首条应为 User: {other:?}"),
        }
        match &items[1] {
            HistoryItem::Tool { tool, ok, args, .. } => {
                assert_eq!(tool, "Bash");
                assert_eq!(*ok, Some(true));
                assert!(args.as_deref().unwrap_or_default().contains("cargo test"));
            }
            other => panic!("次条应为 Tool: {other:?}"),
        }
    }

    fn ev(seq: i64, type_: &str, payload: &str) -> EventRow {
        ev_at(seq, 0, type_, payload)
    }

    fn ev_at(seq: i64, created_at: i64, type_: &str, payload: &str) -> EventRow {
        EventRow {
            id: seq,
            session_id: "sess-1".into(),
            seq,
            type_: type_.into(),
            payload: payload.into(),
            created_at,
            run_id: String::new(),
        }
    }

    /// D57 v6 §2.2：后台回合（user.text 带 bg:true）整轮不进历史投影，
    /// 用户对话照常——重开会话看不到巡检/到期轮的痕迹
    #[test]
    fn wal_history_skips_bg_turns() {
        let events = vec![
            ev(1, "user.text", r#"{"text":"修复登录"}"#),
            ev(2, "assistant.done", r#"{"text":"好"}"#),
            ev(3, "user.text", r#"{"text":"【巡检】看看","bg":true}"#),
            ev(4, "assistant.done", r#"{"text":"[quiet]"}"#),
            ev(5, "tool.call", r#"{"call_id":"c1","tool":"read_file","args":"{}"}"#),
            ev(6, "user.text", r#"{"text":"继续"}"#),
            ev(7, "assistant.done", r#"{"text":"继续做了"}"#),
        ];
        let items = wal_history(&events);
        let texts: Vec<String> = items
            .iter()
            .filter_map(|it| match it {
                HistoryItem::User { text, .. } => Some(format!("u:{text}")),
                HistoryItem::Assistant { text } => Some(format!("a:{text}")),
                _ => None,
            })
            .collect();
        assert_eq!(items.len(), 4, "{texts:?}");
        assert_eq!(texts, vec!["u:修复登录", "a:好", "u:继续", "a:继续做了"]);
    }

    #[test]
    fn wal_history_projects_roundtrip_items() {
        let events = vec![
            ev(1, "session.start", r#"{"workspace":""}"#),
            ev_at(2, 1_000, "turn.start", r#"{"text_len":6}"#),
            ev(3, "user.text", r#"{"text":"修复登录"}"#),
            ev(4, "tool.call", r#"{"call_id":"c1","tool":"read_file"}"#),
            ev(
                5,
                "tool.result",
                r#"{"call_id":"c1","ok":true,"summary":"42 行"}"#,
            ),
            ev(
                6,
                "assistant.done",
                r#"{"finish":"stop","usage_in":10,"usage_out":5,"text":"已修复"}"#,
            ),
            ev_at(
                7,
                8_000,
                "turn.end",
                r#"{"steps":1,"paused":false,"interrupted":false}"#,
            ),
        ];
        assert_eq!(
            wal_history(&events),
            vec![
                // turn.start/end 行 created_at 配对盖 ts/turnDoneAt（冻结用时还原）
                HistoryItem::User {
                    text: "修复登录".into(),
                    ts: Some(1_000),
                    turn_done_at: Some(8_000),
                    attachments: vec![],
                    llm_calls: Some(1),
                    steer: None,
                        source: None,
                },
                HistoryItem::Tool {
                    call_id: "c1".into(),
                    tool: "read_file".into(),
                    ok: Some(true),
                    summary: Some("42 行".into()),
                    args: None,
                    risk: None,
                    exit_code: None,
                    duration_ms: None,
                    blocked_code: None,
                    truncated: None,
                },
                HistoryItem::Assistant {
                    text: "已修复".into()
                },
            ]
        );
    }

    /// 2026-11-26 附件契约：user.text 行的 attachments 随恢复与历史回放读出；
    /// 文本以双引号结尾（escape_json 缺陷修复回归——旧实现写出坏 JSON，重开丢消息）
    #[test]
    fn user_text_附件随恢复与回放还原_结尾引号不丢消息() {
        let att_payload = r#"[{"path":"/Users/u/Desktop/a.png","kind":"image","name":"a.png","size":1024,"mime":"image/png"},{"path":"/tmp/b.pdf","kind":"file","name":"b.pdf","size":9}]"#;
        // recover：assistant.done flush pending_user（含附件）入 Round::User
        let events = vec![
            ev(1, "session.start", r#"{"workspace":""}"#),
            ev(2, "turn.start", r#"{"text_len":5}"#),
            ev(
                3,
                "user.text",
                &format!(r#"{{"text":"他说\"好\"","attachments":{att_payload}}}"#),
            ),
            ev(
                4,
                "assistant.done",
                r#"{"finish":"stop","usage_in":9,"usage_out":3,"text":"好"}"#,
            ),
            ev(
                5,
                "turn.end",
                r#"{"steps":1,"paused":false,"interrupted":false}"#,
            ),
        ];
        let rep = recover_store(&events);
        assert!(matches!(
            rep.history.first(),
            Some(bbrt_context::Round::User { content, attachments })
                if content == "他说\"好\""
                    && attachments.len() == 2
                    && attachments[0].kind == bbrt_context::AttachmentKind::Image
                    && attachments[1].path == "/tmp/b.pdf"
        ));
        // wal_history：同数据源投影出 HistoryItem::User（含附件）
        let items = wal_history(&events[2..3]);
        assert!(matches!(
            items.first(),
            Some(HistoryItem::User { text, attachments, .. })
                if text == "他说\"好\"" && attachments.len() == 2
        ));
        // 旧 WAL 行（无 attachments 键）→ 空数组（须包在回合内——pending_user
        // 只在 assistant.done / turn.end flush）
        let old = vec![
            ev(1, "session.start", r#"{"workspace":""}"#),
            ev(2, "turn.start", r#"{"text_len":6}"#),
            ev(3, "user.text", r#"{"text":"旧消息"}"#),
            ev(
                4,
                "assistant.done",
                r#"{"finish":"stop","usage_in":1,"usage_out":1,"text":"好"}"#,
            ),
        ];
        assert!(matches!(
            recover_store(&old).history.first(),
            Some(bbrt_context::Round::User { attachments, .. }) if attachments.is_empty()
        ));
    }

    /// recover 的内存 store 便捷装配（仅测试用：事件直接落表；需先插会话行——
    /// recover 首查 get_session，无行直接返回未找到）
    fn recover_store(events: &[EventRow]) -> ReplayReport {
        let dir = tempfile::tempdir().unwrap();
        let store = bbrt_store::Store::open(&dir.path().join("t.db")).unwrap();
        store
            .insert_session(&bbrt_store::SessionRow {
                id: "sess-att".into(),
                workspace_id: None,
                title: "t".into(),
                form: "workbench".into(),
                mode: "ask".into(),
                model_override: None,
                status: "idle".into(),
                share_enabled: false,
                created_at: 0,
                updated_at: 0,
                ended_at: None,
                summary: None,
                conv_id: None,
                origin: None,
            })
            .unwrap();
        let mut seq = 0;
        for e in events {
            seq += 1;
            store
                .append_event("sess-att", seq, &e.type_, &e.payload)
                .unwrap();
        }
        drop(store);
        let store = bbrt_store::Store::open(&dir.path().join("t.db")).unwrap();
        recover(&store, "sess-att")
    }

    /// 2026-12-02 revive 上下文保真修复：assistant.done 行的 text 原文回填
    /// assistant 轮（此前恒空串——重启续会话时模型看不到自己说过什么/结论，
    /// 只能去 session_search/im_history 找回上下文；UI 投影 wal_history 一直
    /// 读原文，界面正常掩盖了模型侧的丢失）；tool.call 回填 ToolCallRecord 挂
    /// 本回合 assistant 轮（wire 形态对齐 live：assistant 消息带 tool_calls
    /// 声明，role:tool 的 tool_call_id 才有归属）；旧行缺 text 字段降级空串
    #[test]
    fn recover_restores_assistant_text_and_tool_calls() {
        let rep = recover_store(&[
            ev(1, "turn.start", r#"{"text_len":6}"#),
            ev(2, "user.text", r#"{"text":"帮我优化查询"}"#),
            ev(
                3,
                "assistant.done",
                r#"{"finish":"stop","usage_in":10,"usage_out":20,"text":"我分析了执行计划，建议加索引 idx_a。"}"#,
            ),
            ev(
                4,
                "tool.call",
                r#"{"call_id":"c1","tool":"run_command","args":"{\"command\":\"ls\"}"}"#,
            ),
            ev(
                5,
                "tool.result",
                r#"{"call_id":"c1","ok":true,"summary":"索引已创建"}"#,
            ),
            ev(6, "turn.end", r#"{"steps":2}"#),
        ]);
        assert!(matches!(
            rep.history.get(1),
            Some(Round::Assistant { content, tool_calls, .. })
                if content == "我分析了执行计划，建议加索引 idx_a。"
                    && tool_calls.len() == 1
                    && tool_calls[0].id == "c1"
                    && tool_calls[0].name == "run_command"
                    && !tool_calls[0].args_digest.is_empty()
        ));
        // 旧行（缺 text 字段，D36 前 WAL）→ 空串降级，同旧口径
        let old = recover_store(&[
            ev(1, "turn.start", r#"{"text_len":4}"#),
            ev(2, "user.text", r#"{"text":"旧消息"}"#),
            ev(
                3,
                "assistant.done",
                r#"{"finish":"stop","usage_in":1,"usage_out":1}"#,
            ),
            ev(4, "turn.end", r#"{"steps":1}"#),
        ]);
        assert!(matches!(
            old.history.get(1),
            Some(Round::Assistant { content, .. }) if content.is_empty()
        ));
    }

    /// 未决工具回填（同批修复）：中断时 tool.call 无配对 tool.result → 以
    /// 「被中断」Tool 轮入史（对齐 live 停止作废审批的「[被阻止]」形态，模型
    /// 能看到该调用未完成），未决登记保留供上报；回填不写 WAL，二次重放幂等
    #[test]
    fn recover_backfills_interrupted_tool_as_failed_round() {
        let rep = recover_store(&[
            ev(1, "turn.start", r#"{"text_len":4}"#),
            ev(2, "user.text", r#"{"text":"跑个命令"}"#),
            ev(
                3,
                "assistant.done",
                r#"{"finish":"tool_calls","usage_in":5,"usage_out":5,"text":"我来执行"}"#,
            ),
            ev(
                4,
                "tool.call",
                r#"{"call_id":"c9","tool":"run_command","args":"{\"command\":\"sleep 5\"}"}"#,
            ),
            // 崩溃：无 tool.result / 无 turn.end
        ]);
        assert_eq!(rep.in_flight_tools.len(), 1);
        // assistant 轮带该调用的声明；史末补「被中断」结果轮
        assert!(matches!(
            rep.history.get(1),
            Some(Round::Assistant { content, tool_calls, .. })
                if content == "我来执行" && tool_calls.len() == 1
        ));
        assert!(matches!(
            rep.history.last(),
            Some(Round::Tool { call_id, name, summary })
                if call_id == "c9" && name == "run_command" && summary.contains("被中断")
        ));
    }

    /// 回传形态的恢复（2026-12-05）：重放出的 assistant 轮带思考全文与工具调用的
    /// 原始参数（重启续会话后模型仍带着工具循环里的思考、看得到自己调过什么）；
    /// last_model 取最后一次响应里上游回报的模型名
    #[test]
    fn recover_restores_thinking_tool_arguments_and_response_flag() {
        let rep = recover_store(&[
            ev(1, "turn.start", r#"{"text_len":4}"#),
            ev(2, "user.text", r#"{"text":"读 a.rs"}"#),
            ev(3, "assistant.thinking", r#"{"text":"先读文件"}"#),
            ev(
                4,
                "assistant.done",
                r#"{"finish":"tool_calls","usage_in":5,"usage_out":5,"text":"我来读","model":"glm-5.4"}"#,
            ),
            ev(
                5,
                "tool.call",
                r#"{"call_id":"c1","tool":"read_file","args":"{\"path\":\"a.rs\"}"}"#,
            ),
            ev(
                6,
                "tool.result",
                r#"{"call_id":"c1","ok":true,"summary":"内容"}"#,
            ),
            ev(
                7,
                "assistant.done",
                r#"{"finish":"stop","usage_in":9,"usage_out":2,"text":"完成","model":"glm-5.4"}"#,
            ),
            ev(8, "turn.end", r#"{"steps":2}"#),
        ]);
        assert!(matches!(
            rep.history.get(1),
            Some(Round::Assistant { content, tool_calls, thinking })
                if content == "我来读"
                    && thinking == "先读文件"
                    && tool_calls.len() == 1
                    && tool_calls[0].arguments == r#"{"path":"a.rs"}"#
        ));
        // 第二步没有思考行：不带上一步的思考
        assert!(matches!(
            rep.history.get(3),
            Some(Round::Assistant { content, tool_calls, thinking })
                if content == "完成" && thinking.is_empty() && tool_calls.is_empty()
        ));
        assert!(
            rep.response_under_current_model,
            "有响应且其后没切过模型：宿主按上游回报名解析的窗口可采信"
        );

        // 参数行不是合法 JSON：不拿来回放（回传层落 "{}" 占位）；旧行无 model
        let rep = recover_store(&[
            ev(1, "turn.start", r#"{"text_len":4}"#),
            ev(2, "user.text", r#"{"text":"x"}"#),
            ev(
                3,
                "assistant.done",
                r#"{"finish":"tool_calls","usage_in":1,"usage_out":1,"text":""}"#,
            ),
            ev(
                4,
                "tool.call",
                r#"{"call_id":"c2","tool":"run_command","args":"not-json"}"#,
            ),
            ev(
                5,
                "tool.result",
                r#"{"call_id":"c2","ok":true,"summary":"ok"}"#,
            ),
            ev(6, "turn.end", r#"{"steps":1}"#),
        ]);
        assert!(matches!(
            rep.history.get(1),
            Some(Round::Assistant { tool_calls, .. })
                if tool_calls.len() == 1 && tool_calls[0].arguments.is_empty()
        ));
        // 切模型后还没收到响应就重启：回报名属于上一个模型，不可采信
        let rep = recover_store(&[
            ev(1, "turn.start", r#"{"text_len":4}"#),
            ev(2, "user.text", r#"{"text":"x"}"#),
            ev(
                3,
                "assistant.done",
                r#"{"finish":"stop","usage_in":1,"usage_out":1,"text":"好"}"#,
            ),
            ev(4, "turn.end", r#"{"steps":1}"#),
            ev(
                5,
                "model.switched",
                r#"{"model":"p:3:glm-4.5","reason":"user"}"#,
            ),
        ]);
        assert!(!rep.response_under_current_model);
        let none = recover_store(&[ev(1, "session.start", r#"{"workspace":""}"#)]);
        assert!(!none.response_under_current_model, "没有任何响应");
    }

    /// D33 思考回放：assistant.thinking → Reasoning（置于正文前，回放顺序=
    /// 直播顺序）；空思考行跳过
    #[test]
    fn wal_history_projects_thinking() {
        let events = vec![
            ev_at(1, 1_000, "turn.start", r#"{"text_len":4}"#),
            ev(2, "user.text", r#"{"text":"查下日志"}"#),
            ev(
                3,
                "assistant.thinking",
                r#"{"text":"先 grep error 再看时间线"}"#,
            ),
            ev(
                4,
                "assistant.done",
                r#"{"finish":"stop","usage_in":9,"usage_out":3,"text":"结论如下"}"#,
            ),
            ev_at(
                5,
                5_000,
                "turn.end",
                r#"{"steps":1,"paused":false,"interrupted":false}"#,
            ),
            // 空思考不落条目
            ev(6, "assistant.thinking", r#"{"text":""}"#),
        ];
        assert_eq!(
            wal_history(&events),
            vec![
                HistoryItem::User {
                    text: "查下日志".into(),
                    ts: Some(1_000),
                    turn_done_at: Some(5_000),
                    attachments: vec![],
                    llm_calls: Some(1),
                    steer: None,
                        source: None,
                },
                HistoryItem::Reasoning {
                    text: "先 grep error 再看时间线".into()
                },
                HistoryItem::Assistant {
                    text: "结论如下".into()
                },
            ]
        );
    }

    /// 2026-12-20 错误卡消隐：turn.error 后紧跟 turn.start{resumed:true}（续跑）——
    /// 重开回放不再还原已处置的错误卡；旧格式 turn.start（无 resumed 旗）照常保留
    /// （旧 WAL 的回合起点行不带该键，历史回放不受影响）
    #[test]
    fn wal_history_resumed_turn_drops_settled_error_card() {
        // 续跑成功：错误卡被消费，只剩新回合的条目
        let events = vec![
            ev(1, "session.start", r#"{"workspace":""}"#),
            ev_at(2, 1_000, "turn.start", r#"{"text_len":3}"#),
            ev(3, "user.text", r#"{"text":"帮我查"}"#),
            ev(
                4,
                "turn.error",
                r#"{"code":8011,"message":"超时","fatal":false,"turn":{"reason":"gateway_rejected","steps":1,"attempts":0,"resumable":true},"detail":{"reason":"timeout","retryable":true}}"#,
            ),
            ev_at(5, 4_000, "turn.end", r#"{"steps":1,"paused":false,"interrupted":false}"#),
            ev_at(6, 6_000, "turn.start", r#"{"resumed":true}"#),
            ev(
                7,
                "assistant.done",
                r#"{"finish":"stop","usage_in":5,"usage_out":3,"text":"续跑完成"}"#,
            ),
            ev_at(8, 8_000, "turn.end", r#"{"steps":1,"paused":false,"interrupted":false}"#),
        ];
        let items = wal_history(&events);
        assert_eq!(items.len(), 2);
        assert!(matches!(&items[0], HistoryItem::User { text, .. } if text == "帮我查"));
        assert!(matches!(&items[1], HistoryItem::Assistant { text } if text == "续跑完成"));
        // 错误尚未处置（无续跑起点行）：错误卡照常回放
        let open = vec![
            ev(1, "session.start", r#"{"workspace":""}"#),
            ev_at(2, 1_000, "turn.start", r#"{"text_len":3}"#),
            ev(3, "user.text", r#"{"text":"帮我查"}"#),
            ev(
                4,
                "turn.error",
                r#"{"code":8011,"message":"超时","fatal":false,"turn":{"reason":"gateway_rejected","steps":1,"attempts":0,"resumable":true},"detail":{"reason":"timeout","retryable":true}}"#,
            ),
            ev_at(5, 4_000, "turn.end", r#"{"steps":1,"paused":false,"interrupted":false}"#),
        ];
        assert!(matches!(wal_history(&open).last(), Some(HistoryItem::Error { code: 8011, .. })));
        // 旧格式 turn.start（无 resumed 键）不触发丢弃
        let legacy = vec![
            ev(1, "turn.error", r#"{"code":8011,"message":"x","fatal":false}"#),
            ev(2, "turn.start", r#"{"text_len":1}"#),
            ev(3, "user.text", r#"{"text":"新回合"}"#),
        ];
        let items = wal_history(&legacy);
        assert_eq!(items.len(), 2);
        assert!(matches!(&items[0], HistoryItem::Error { .. }));
        assert!(matches!(&items[1], HistoryItem::User { text, .. } if text == "新回合"));
    }

    /// 2026-11-23 修「错误信息不保留」：turn.error → Error——错误轮重开回放
    /// 错误卡（用户能看到 agent 为何没回复）；旧行缺 code/fatal 字段降级
    #[test]
    fn wal_history_projects_turn_error() {
        let events = vec![
            ev_at(1, 1_000, "turn.start", r#"{"text_len":6}"#),
            ev(2, "user.text", r#"{"text":"帮我查下"}"#),
            ev(
                3,
                "turn.error",
                r#"{"code":8011,"message":"模型不可用: 网关连接失败","fatal":false}"#,
            ),
            ev_at(
                4,
                4_000,
                "turn.end",
                r#"{"steps":1,"paused":false,"interrupted":false}"#,
            ),
        ];
        assert_eq!(
            wal_history(&events),
            vec![
                HistoryItem::User {
                    text: "帮我查下".into(),
                    ts: Some(1_000),
                    turn_done_at: Some(4_000),
                    attachments: vec![],
                    llm_calls: None,
                    steer: None,
                        source: None,
                },
                HistoryItem::Error {
                    code: 8011,
                    message: "模型不可用: 网关连接失败".into(),
                    fatal: false,
                    turn: None,

                    detail: None,
                },
            ]
        );
        // 旧行缺 code/fatal → 0/false 降级不 panic
        assert_eq!(
            wal_history(&[ev(1, "turn.error", r#"{"message":"legacy 行"}"#)]),
            vec![HistoryItem::Error {
                code: 0,
                message: "legacy 行".into(),
                fatal: false,
                turn: None,

                detail: None,
            }]
        );
    }

    /// 2026-12-01 步数收口软化：turn.limit → TurnLimit——重开回放还原提示卡
    /// （上轮到步数上限停在半路，回复「继续」接续；recover() 不投影该行，
    /// 提示只给用户看不进模型上下文）；旧行缺 steps 降级 0
    #[test]
    fn wal_history_projects_turn_limit() {
        let events = vec![
            ev_at(1, 1_000, "turn.start", r#"{"text_len":6}"#),
            ev(2, "user.text", r#"{"text":"跑个长任务"}"#),
            ev(3, "turn.limit", r#"{"steps":200}"#),
            ev_at(
                4,
                4_000,
                "turn.end",
                r#"{"steps":200,"paused":false,"interrupted":false,"steps_exhausted":true}"#,
            ),
        ];
        assert_eq!(
            wal_history(&events),
            vec![
                HistoryItem::User {
                    text: "跑个长任务".into(),
                    ts: Some(1_000),
                    turn_done_at: Some(4_000),
                    attachments: vec![],
                    llm_calls: None,
                    steer: None,
                        source: None,
                },
                HistoryItem::TurnLimit { steps: 200 },
            ]
        );
        // 旧行缺 steps → 0 降级不 panic
        assert_eq!(
            wal_history(&[ev(1, "turn.limit", r#"{}"#)]),
            vec![HistoryItem::TurnLimit { steps: 0 }]
        );
    }

    /// 2026-12-03 压缩灰条：compaction.done → Compaction——重开回放还原「已压缩」
    /// 灰条（直播是 compaction.event 瞬态条，start 不落盘）；旧行缺字段降级 0/false。
    /// 2026-12-06 起随带方式/尾部轮数/摘要正文（旧行与清理方式 → None）
    #[test]
    fn wal_history_projects_compaction() {
        let events = vec![
            ev_at(1, 1_000, "turn.start", r#"{}"#),
            ev(2, "user.text", r#"{"text":"跑个长任务"}"#),
            ev(
                3,
                "compaction.done",
                r#"{"freed_tokens":12300,"degraded":false}"#,
            ),
            ev_at(
                4,
                4_000,
                "turn.end",
                r#"{"steps":30,"paused":false,"interrupted":false,"steps_exhausted":false,"reason":"completed"}"#,
            ),
        ];
        assert_eq!(
            wal_history(&events),
            vec![
                HistoryItem::User {
                    text: "跑个长任务".into(),
                    ts: Some(1_000),
                    turn_done_at: Some(4_000),
                    attachments: vec![],
                    llm_calls: None,
                    steer: None,
                        source: None,
                },
                HistoryItem::Compaction {
                    freed_tokens: 12_300,
                    degraded: false,
                    mode: None,
                    kept_rounds: None,
                    summary: None,
                    degraded_reason: None,
                },
            ]
        );
        // 旧行缺字段 → 0/false 降级不 panic
        assert_eq!(
            wal_history(&[ev(1, "compaction.done", r#"{}"#)]),
            vec![HistoryItem::Compaction {
                freed_tokens: 0,
                degraded: false,
                mode: None,
                kept_rounds: None,
                summary: None,
                degraded_reason: None,
            }]
        );
        // 摘要失败退化（2026-12-06）：原因随行落盘，重开回放的提示行能说明为何退化
        assert_eq!(
            wal_history(&[ev(
                1,
                "compaction.done",
                r#"{"freed_tokens":8000,"degraded":true,"degraded_reason":"密钥无效或无权限（HTTP 401）"}"#,
            )]),
            vec![HistoryItem::Compaction {
                freed_tokens: 8_000,
                degraded: true,
                mode: None,
                kept_rounds: None,
                summary: None,
                degraded_reason: Some("密钥无效或无权限（HTTP 401）".into()),
            }]
        );
        // 2026-12-06：方式/尾部轮数/摘要正文随行透传；清理方式没有正文
        let items = wal_history(&[
            ev(
                1,
                "compaction.done",
                r###"{"mode":"summarize","freed_tokens":9000,"degraded":true,"kept_rounds":12,"summary":"## User Request and Intent\n改日志","anchor":"改日志"}"###,
            ),
            ev(
                2,
                "compaction.done",
                r#"{"mode":"prune","freed_tokens":800,"degraded":false,"kept_rounds":9,"summary":""}"#,
            ),
        ]);
        assert!(matches!(
            &items[0],
            HistoryItem::Compaction {
                freed_tokens: 9000,
                degraded: true,
                mode: Some(CompactionMode::Summarize),
                kept_rounds: Some(12),
                summary: Some(s),
                degraded_reason: None,
            } if s == "## User Request and Intent\n改日志"
        ));
        assert!(matches!(
            &items[1],
            HistoryItem::Compaction {
                freed_tokens: 800,
                degraded: false,
                mode: Some(CompactionMode::Prune),
                kept_rounds: Some(9),
                summary: None,
                degraded_reason: None,
            }
        ));
    }

    /// 压缩态恢复（2026-12-06）：带摘要正文的 compaction.done 行把内存历史替换成
    /// 「摘要轮 + 压缩时原样保留的尾部」。尾部 = 此前已重建出的最后 kept_rounds 轮，
    /// 切点落在工具结果上时前挪到发起它的 assistant（否则请求以没有归属的 tool
    /// 消息开头）；行之后的轮次照常接在后面
    #[test]
    fn recover_restores_compacted_state_with_tail() {
        let rep = recover_store(&[
            ev(1, "turn.start", r#"{"text_len":12}"#),
            ev(2, "user.text", r#"{"text":"把日志改成 JSON"}"#),
            ev(
                3,
                "assistant.done",
                r#"{"finish":"tool_calls","text":"先看现状"}"#,
            ),
            ev(
                4,
                "tool.call",
                r#"{"call_id":"c1","tool":"read_file","args":"{\"path\":\"log.rs\"}"}"#,
            ),
            ev(
                5,
                "tool.result",
                r#"{"call_id":"c1","ok":true,"summary":"文件内容"}"#,
            ),
            ev(6, "assistant.done", r#"{"finish":"tool_calls","text":""}"#),
            ev(
                7,
                "tool.call",
                r#"{"call_id":"c2","tool":"run_command","args":"{\"command\":\"cargo build\"}"}"#,
            ),
            ev(
                8,
                "tool.result",
                r#"{"call_id":"c2","ok":false,"summary":"error[E0432]"}"#,
            ),
            ev(
                9,
                "assistant.done",
                r#"{"finish":"tool_calls","text":"开始修"}"#,
            ),
            ev(
                10,
                "tool.call",
                r#"{"call_id":"c3","tool":"edit_file","args":"{}"}"#,
            ),
            ev(
                11,
                "tool.result",
                r#"{"call_id":"c3","ok":true,"summary":"ok"}"#,
            ),
            ev(
                12,
                "compaction.done",
                r###"{"mode":"summarize","freed_tokens":5000,"degraded":false,"kept_rounds":4,"summarized_rounds":5,"pruned_results":0,"summary":"## User Request and Intent\n改日志","anchor":"把日志改成 JSON"}"###,
            ),
            ev(13, "assistant.done", r#"{"finish":"stop","text":"修好了"}"#),
            ev(14, "turn.end", r#"{"steps":4}"#),
        ]);
        // 行 12 之前重建出 7 轮 [u, a1, t1, a2, t2, a3, t3]；kept 4 → 切点 3 落在 t1
        // 上 → 前挪到 a2
        assert_eq!(rep.history.len(), 6);
        match &rep.history[0] {
            Round::Compaction { body, anchor } => {
                assert_eq!(body, "## User Request and Intent\n改日志");
                assert_eq!(anchor, "把日志改成 JSON");
            }
            other => panic!("首轮应为压缩摘要，实得 {other:?}"),
        }
        // 尾部：a2（带 c2 调用）→ t2 → a3 → t3
        match &rep.history[1] {
            Round::Assistant {
                content,
                tool_calls,
                ..
            } => {
                assert_eq!(content, "");
                assert_eq!(tool_calls.len(), 1);
                assert_eq!(tool_calls[0].id, "c2");
                assert_eq!(tool_calls[0].name, "run_command");
                assert_eq!(tool_calls[0].arguments, r#"{"command":"cargo build"}"#);
            }
            other => panic!("尾部首 Round 应为 a2，实得 {other:?}"),
        }
        assert!(matches!(
            &rep.history[2],
            Round::Tool { call_id, summary, .. } if call_id == "c2" && summary == "error[E0432]"
        ));
        assert!(matches!(
            &rep.history[3],
            Round::Assistant { content, .. } if content == "开始修"
        ));
        assert!(matches!(
            &rep.history[4],
            Round::Tool { call_id, .. } if call_id == "c3"
        ));
        // 行之后的轮次照常接上
        assert!(matches!(
            &rep.history[5],
            Round::Assistant { content, tool_calls, .. } if content == "修好了" && tool_calls.is_empty()
        ));
        // 更早的内容（原始用户消息、a1、t1）已由摘要取代
        assert!(!rep.history.iter().any(|r| matches!(r, Round::User { .. })));
        assert!(rep.in_flight_tools.is_empty());
    }

    /// 压缩发生在回合第一步（新消息到达、模型还没回话时历史已越线）：那条用户消息
    /// 在 live 历史里算在尾部轮数内，重建流程里它还挂在 pending——恢复后它仍在
    /// 尾部末尾，次序与 live 一致
    #[test]
    fn recover_compaction_on_first_step_keeps_pending_user_after_tail() {
        let rep = recover_store(&[
            ev(1, "turn.start", r#"{}"#),
            ev(2, "user.text", r#"{"text":"第一问"}"#),
            ev(3, "assistant.done", r#"{"finish":"tool_calls","text":""}"#),
            ev(
                4,
                "tool.call",
                r#"{"call_id":"c1","tool":"read_file","args":"{}"}"#,
            ),
            ev(
                5,
                "tool.result",
                r#"{"call_id":"c1","ok":true,"summary":"内容"}"#,
            ),
            ev(6, "turn.end", r#"{"steps":2}"#),
            ev(7, "turn.start", r#"{}"#),
            ev(8, "user.text", r#"{"text":"继续"}"#),
            ev(
                9,
                "compaction.done",
                r###"{"mode":"summarize","freed_tokens":100,"degraded":false,"kept_rounds":3,"summary":"## User Request and Intent\n第一问","anchor":""}"###,
            ),
            ev(10, "assistant.done", r#"{"finish":"stop","text":"好了"}"#),
            ev(11, "turn.end", r#"{"steps":1}"#),
        ]);
        let shape: Vec<&str> = rep
            .history
            .iter()
            .map(|r| match r {
                Round::Compaction { .. } => "summary",
                Round::User { content, .. } => match content.as_str() {
                    "第一问" => "u1",
                    "继续" => "u2",
                    _ => "u?",
                },
                Round::Assistant { content, .. } if content == "好了" => "a2",
                Round::Assistant { .. } => "a1",
                Round::Tool { .. } => "t",
            })
            .collect();
        assert_eq!(shape, vec!["summary", "a1", "t", "u2", "a2"]);
    }

    /// 没有摘要正文的行不认：旧行（2026-12-03~05 只有释放量）与清理方式（旧结果
    /// 原文仍在各自的 tool.result 行里）→ 历史照常全量重建；尾部轮数超过已重建
    /// 的轮数（harness 提醒等不入 WAL 的轮次）时取到头为止，不 panic
    #[test]
    fn recover_ignores_compaction_rows_without_summary_and_clamps_tail() {
        let base = |row: &str| {
            vec![
                ev(1, "turn.start", r#"{}"#),
                ev(2, "user.text", r#"{"text":"问"}"#),
                ev(3, "assistant.done", r#"{"finish":"stop","text":"答"}"#),
                ev(4, "turn.end", r#"{"steps":1}"#),
                ev(5, "turn.start", r#"{}"#),
                ev(6, "user.text", r#"{"text":"再问"}"#),
                ev(7, "compaction.done", row),
            ]
        };
        let full = |rep: &ReplayReport| {
            let shape: Vec<&str> = rep
                .history
                .iter()
                .map(|r| match r {
                    Round::User { .. } => "u",
                    Round::Assistant { .. } => "a",
                    Round::Tool { .. } => "t",
                    Round::Compaction { .. } => "summary",
                })
                .collect();
            shape == vec!["u", "a", "u"]
        };
        // 旧行
        let rep = recover_store(&base(r#"{"freed_tokens":12300,"degraded":false}"#));
        assert!(full(&rep), "{:?}", rep.history);
        // 清理方式
        let rep = recover_store(&base(
            r#"{"mode":"prune","freed_tokens":800,"degraded":false,"kept_rounds":9,"summary":""}"#,
        ));
        assert!(full(&rep), "{:?}", rep.history);
        // 摘要方式、尾部轮数 99 > 已重建的 3 轮 → 整段作尾部；摘要后入史的用户消息仍在
        let rep = recover_store(&base(
            r###"{"mode":"summarize","freed_tokens":1,"degraded":false,"kept_rounds":99,"summary":"正文"}"###,
        ));
        assert_eq!(rep.history.len(), 4);
        assert!(matches!(&rep.history[0], Round::Compaction { body, .. } if body == "正文"));
        assert!(matches!(&rep.history[3], Round::User { content, .. } if content == "再问"));
        // 尾部轮数 0 → 只有摘要 + 此后入史的用户消息
        let rep = recover_store(&base(
            r###"{"mode":"summarize","freed_tokens":1,"degraded":false,"kept_rounds":0,"summary":"正文"}"###,
        ));
        assert_eq!(rep.history.len(), 2);
        assert!(matches!(&rep.history[1], Round::User { content, .. } if content == "再问"));
    }

    /// 用户中断重开回放（2026-12-02）：turn.end 的 interrupted 旗 → 提示条目落回合
    /// 最末；旧行无字段/false 不出条目；与步数收口同回合时中断优先只留一条
    #[test]
    fn wal_history_projects_turn_interrupted() {
        let interrupted = vec![
            ev_at(1, 1_000, "turn.start", r#"{}"#),
            ev(2, "user.text", r#"{"text":"写个脚本"}"#),
            ev(
                3,
                "assistant.done",
                r#"{"finish":"stop","text":"先看目录"}"#,
            ),
            ev_at(
                4,
                3_000,
                "turn.end",
                r#"{"steps":1,"paused":false,"interrupted":true,"reason":"user-interrupt","retries":0}"#,
            ),
        ];
        assert_eq!(
            wal_history(&interrupted),
            vec![
                HistoryItem::User {
                    text: "写个脚本".into(),
                    ts: Some(1_000),
                    turn_done_at: Some(3_000),
                    attachments: vec![],
                    llm_calls: Some(1),
                    steer: None,
                        source: None,
                },
                HistoryItem::Assistant {
                    text: "先看目录".into()
                },
                HistoryItem::TurnInterrupted,
            ]
        );
        // 旧行无 interrupted 字段 → 不出条目（存量 WAL 回放不变）
        let legacy = vec![
            ev(1, "user.text", r#"{"text":"旧回合"}"#),
            ev(2, "turn.end", r#"{"steps":1,"paused":false}"#),
        ];
        assert_eq!(wal_history(&legacy).len(), 1);
        // 中断优先于步数收口：顶掉前一行已投影的步数提示
        let both = vec![
            ev(1, "user.text", r#"{"text":"长任务"}"#),
            ev(2, "turn.limit", r#"{"steps":200}"#),
            ev(
                3,
                "turn.end",
                r#"{"steps":200,"paused":false,"interrupted":true,"steps_exhausted":true}"#,
            ),
        ];
        assert_eq!(
            wal_history(&both),
            vec![
                HistoryItem::User {
                    text: "长任务".into(),
                    ts: None,
                    turn_done_at: Some(0),
                    attachments: vec![],
                    llm_calls: None,
                    steer: None,
                        source: None,
                },
                HistoryItem::TurnInterrupted,
            ]
        );
    }

    #[test]
    fn wal_history_degrades_gracefully_on_legacy_rows() {
        // 旧 WAL：assistant.done 无 text、tool.result 无 ok/summary → 跳过/name-only
        let events = vec![
            ev(1, "user.text", r#"{"text":"旧会话问题"}"#),
            ev(
                2,
                "assistant.done",
                r#"{"finish":"stop","usage_in":1,"usage_out":1}"#,
            ),
            ev(3, "tool.call", r#"{"call_id":"c9","tool":"bash"}"#),
            ev(4, "tool.result", r#"{"call_id":"c9"}"#),
            ev(
                5,
                "assistant.done",
                r#"{"finish":"stop","usage_in":1,"usage_out":1,"text":""}"#,
            ),
            ev(6, "not.a.type", "{bad json"),
        ];
        assert_eq!(
            wal_history(&events),
            vec![
                // 无 turn.start/end 行 → 时间戳降级 None（折叠行不带冻结用时）
                HistoryItem::User {
                    text: "旧会话问题".into(),
                    ts: None,
                    turn_done_at: None,
                    attachments: vec![],
                    llm_calls: Some(2),
                    steer: None,
                        source: None,
                },
                HistoryItem::Tool {
                    call_id: "c9".into(),
                    tool: "bash".into(),
                    ok: None,
                    summary: None,
                    args: None,
                    risk: None,
                    exit_code: None,
                    duration_ms: None,
                    blocked_code: None,
                    truncated: None,
                },
            ]
        );
    }

    /// D33 §3.4：tool.call 行带 args（脱敏原文）→ HistoryItem.Tool.args 透传
    #[test]
    fn wal_history_passes_tool_args() {
        let events = vec![
            ev(1, "user.text", r#"{"text":"跑测试"}"#),
            ev(
                2,
                "tool.call",
                r#"{"call_id":"c2","tool":"run_command","args":"{\"command\":\"cargo test\"}"}"#,
            ),
            ev(
                3,
                "tool.result",
                r#"{"call_id":"c2","ok":true,"summary":"12 passed"}"#,
            ),
        ];
        assert_eq!(
            wal_history(&events),
            vec![
                HistoryItem::User {
                    text: "跑测试".into(),
                    ts: None,
                    turn_done_at: None,
                    attachments: vec![],
                    llm_calls: None,
                    steer: None,
                        source: None,
                },
                HistoryItem::Tool {
                    call_id: "c2".into(),
                    tool: "run_command".into(),
                    ok: Some(true),
                    summary: Some("12 passed".into()),
                    args: Some("{\"command\":\"cargo test\"}".into()),
                    risk: None,
                    exit_code: None,
                    duration_ms: None,
                    blocked_code: None,
                    truncated: None,
                },
            ]
        );
    }

    /// D33 §3.3：run 级行投影——spawn→User（task）、trace text→Assistant、
    /// tool_call+tool_result 按 call_id 配对→Tool（args=args_masked）；
    /// input/cancel 等其余 run 行忽略；重复 spawn 不重复 User
    #[test]
    fn wal_run_history_projects_trace_rows() {
        let events = vec![
            EventRow {
                id: 1,
                run_id: "r-9".into(),
                ..ev(
                    11,
                    "subagent.spawn",
                    r#"{"run_id":"r-9","eta_hint_ms":0,"task":"定位超时来源"}"#,
                )
            },
            EventRow {
                id: 2,
                run_id: "r-9".into(),
                ..ev(
                    12,
                    "subagent.trace",
                    r#"{"kind":"tool_call","callId":"c1","tool":"read_file","argsMasked":"{\"path\":\"a.rs\"}","risk":"low"}"#,
                )
            },
            EventRow {
                id: 3,
                run_id: "r-9".into(),
                ..ev(
                    13,
                    "subagent.trace",
                    r#"{"kind":"tool_result","callId":"c1","ok":true,"summary":"42 行","durationMs":18}"#,
                )
            },
            EventRow {
                id: 4,
                run_id: "r-9".into(),
                ..ev(
                    14,
                    "subagent.trace",
                    r#"{"kind":"text","text":"已定位问题"}"#,
                )
            },
            EventRow {
                id: 5,
                run_id: "r-9".into(),
                ..ev(15, "subagent.input", r#"{"run_id":"r-9","text":"补充"}"#)
            },
        ];
        assert_eq!(
            wal_run_history(&events),
            vec![
                HistoryItem::User {
                    text: "定位超时来源".into(),
                    ts: None,
                    turn_done_at: None,
                    attachments: vec![],
                    llm_calls: None,
                    steer: None,
                        source: None,
                },
                HistoryItem::Tool {
                    call_id: "c1".into(),
                    tool: "read_file".into(),
                    ok: Some(true),
                    summary: Some("42 行".into()),
                    args: Some("{\"path\":\"a.rs\"}".into()),
                    // 2026-12-12 起投影随行字段（fixture 行带 risk/durationMs）
                    risk: Some(RiskLevel::Low),
                    exit_code: None,
                    duration_ms: Some(18),
                    blocked_code: None,
                    truncated: Some(false),
                },
                HistoryItem::Assistant {
                    text: "已定位问题".into()
                },
            ]
        );
    }

    /// D36：session.history.lastUsage 取最后一条带 usage_in 的 assistant.done；
    /// 旧行缺 cached_tokens/model → None 降级（不臆造 0）。
    #[test]
    fn last_usage_reads_latest_assistant_done() {
        let events = vec![
            ev(
                1,
                "assistant.done",
                r#"{"finish":"stop","usage_in":10,"usage_out":2,"text":"a"}"#,
            ),
            ev(2, "user.text", r#"{"text":"b"}"#),
            ev(
                3,
                "assistant.done",
                r#"{"finish":"stop","usage_in":1200,"usage_out":300,"cached_tokens":900,"model":"glm-4.6","text":"b"}"#,
            ),
        ];
        let usage = wal_last_usage(&events).expect("应有用量");
        assert_eq!(usage.in_tokens, 1200);
        assert_eq!(usage.out_tokens, 300);
        assert_eq!(usage.cached_tokens, Some(900));
        assert_eq!(usage.model.as_deref(), Some("glm-4.6"));

        let old = wal_last_usage(&events[..1]).expect("旧行也有 in/out");
        assert_eq!(old.in_tokens, 10);
        assert_eq!(old.cached_tokens, None);
        assert_eq!(old.model, None);
    }

    /// 2026-12-03 会话累计用量（「缓存」会话平均口径）：带 usage_in 的行计
    /// calls/in；带 cached_tokens 的行另计缓存三桶（cachedIn=这些行的 in 合计）；
    /// 旧行缺 usage 整行跳过；model 取最后一个非空
    #[test]
    fn wal_usage_totals_accumulates_assistant_done() {
        let events = vec![
            ev(
                1,
                "assistant.done",
                r#"{"finish":"tool_calls","usage_in":100,"usage_out":2,"text":""}"#,
            ),
            // 中断零用量行：calls/in 照计（in=0 不影响比率）
            ev(
                2,
                "assistant.done",
                r#"{"finish":"stop","usage_in":0,"usage_out":0,"text":"半"}"#,
            ),
            ev(
                3,
                "assistant.done",
                r#"{"finish":"stop","usage_in":1200,"usage_out":300,"cached_tokens":900,"model":"glm-a","text":"a"}"#,
            ),
            // 上游未回 cached：进 calls/in 不进缓存桶
            ev(
                4,
                "assistant.done",
                r#"{"finish":"stop","usage_in":800,"usage_out":50,"model":"glm-b","text":"b"}"#,
            ),
            // 旧行缺 usage：整行跳过
            ev(5, "assistant.done", r#"{"finish":"stop","text":"old"}"#),
        ];
        let t = wal_usage_totals(&events);
        assert_eq!(t.calls, 4);
        // 中断零用量行的 in=0 也计入合计（100+0+1200+800）
        assert_eq!(t.in_tokens, 2_100);
        assert_eq!(t.cached_calls, 1);
        assert_eq!(t.cached_tokens, 900);
        assert_eq!(t.cached_in_tokens, 1200);
        assert_eq!(t.model.as_deref(), Some("glm-b"));

        // 空会话=零值 totals（前端 cachedCalls=0 → 显示「缓存 —」）
        let empty = wal_usage_totals(&[]);
        assert_eq!(empty.calls, 0);
        assert_eq!(empty.cached_calls, 0);
        assert_eq!(empty.model, None);
    }

    /// 2026-12-02 回合生命周期：turn.error 带 turn 回合级信息 → 历史错误卡携带
    /// （重开回放升级为回合级收尾卡）；旧行/非回合级错误无此字段 → None；
    /// turn.truncated → TurnTruncated（重开回放还原截断提示）
    #[test]
    fn wal_history_projects_turn_info_and_truncated() {
        let items = wal_history(&[
            ev_at(1, 1_000, "turn.start", r#"{"text_len":6}"#),
            ev(2, "user.text", r#"{"text":"长任务"}"#),
            ev(
                3,
                "turn.error",
                r#"{"code":8011,"message":"模型不可用: AI 网关不可达（连接被拒绝）","fatal":false,"turn":{"reason":"gateway_unreachable","steps":4,"attempts":5,"resumable":true}}"#,
            ),
            ev_at(
                4,
                4_000,
                "turn.end",
                r#"{"steps":5,"paused":false,"interrupted":false,"steps_exhausted":false,"reason":"gateway_unreachable","retries":5}"#,
            ),
        ]);
        assert_eq!(
            items,
            vec![
                HistoryItem::User {
                    text: "长任务".into(),
                    ts: Some(1_000),
                    turn_done_at: Some(4_000),
                    attachments: vec![],
                    llm_calls: None,
                    steer: None,
                        source: None,
                },
                HistoryItem::Error {
                    code: 8011,
                    message: "模型不可用: AI 网关不可达（连接被拒绝）".into(),
                    fatal: false,
                    turn: Some(bbrt_protocol::TurnEndInfo {
                        reason: "gateway_unreachable".into(),
                        steps: 4,
                        attempts: 5,
                        resumable: true,
                        stop_hook_blocks: None,
                    }),

                    detail: None,
                },
            ]
        );
        // 旧 WAL 行无 turn 字段 → None（仅错误行，不出重试按钮）
        assert_eq!(
            wal_history(&[ev(
                1,
                "turn.error",
                r#"{"code":8011,"message":"旧版错误","fatal":false}"#
            )]),
            vec![HistoryItem::Error {
                code: 8011,
                message: "旧版错误".into(),
                fatal: false,
                turn: None,

                detail: None,
            }]
        );
        // 输出截断行投影
        assert_eq!(
            wal_history(&[ev(1, "turn.truncated", "{}")]),
            vec![HistoryItem::TurnTruncated]
        );
    }

    /// 本回合 LLM 调用数（2026-12-02）：按回合内 assistant.done 行数计——空正文的行
    /// （模型无正文直调工具）同样计入，这正是前端无法从条目反推的形态；工具行多少
    /// 不影响；换回合归零；任何 user 之前的无归属响应不计
    #[test]
    fn wal_history_counts_llm_calls_per_turn() {
        let items = wal_history(&[
            ev(1, "assistant.done", r#"{"text":"无归属"}"#),
            ev(2, "user.text", r#"{"text":"第一回合"}"#),
            ev(3, "assistant.done", r#"{"text":"先看看"}"#),
            ev(4, "tool.call", r#"{"call_id":"c1","tool":"read_file"}"#),
            ev(5, "tool.call", r#"{"call_id":"c2","tool":"grep_files"}"#),
            ev(6, "assistant.done", r#"{"finish":"tool_calls","text":""}"#),
            ev(7, "tool.call", r#"{"call_id":"c3","tool":"run_command"}"#),
            ev(8, "assistant.done", r#"{"finish":"stop","text":"好了"}"#),
            ev(9, "turn.end", r#"{"steps":3}"#),
            ev(10, "user.text", r#"{"text":"第二回合"}"#),
            ev(
                11,
                "assistant.done",
                r#"{"finish":"stop","text":"直接回答"}"#,
            ),
            ev(12, "turn.end", r#"{"steps":1}"#),
        ]);
        let calls: Vec<Option<u32>> = items
            .iter()
            .filter_map(|it| match it {
                HistoryItem::User {
                    text, llm_calls, ..
                } => Some((text.as_str(), *llm_calls)),
                _ => None,
            })
            .map(|(t, c)| {
                assert!(t.ends_with("回合"), "不应为无归属响应造 user 条目: {t}");
                c
            })
            .collect();
        assert_eq!(calls, vec![Some(3), Some(1)]);
        // 空正文行（seq 6）不渲染但计数：4 行带正文 → 4 个 assistant 条目
        assert_eq!(
            items
                .iter()
                .filter(|it| matches!(it, HistoryItem::Assistant { .. }))
                .count(),
            4
        );
    }
}
