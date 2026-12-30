//! bbrt-protocol 集成测试：
//! 1) 全消息类型 serde roundtrip（HostToRuntime 15 变体 + RuntimeToHost 21 变体）；
//! 2) JSON 字符串 → 枚举 → JSON 的黄金样本断言（字段名/可选性/枚举值逐项对齐 D11 §4）；
//! 3) 信封 wrap/unwrap 与 codec 行式读写。

use std::io::Cursor;

use bbrt_protocol::{
    read_message, write_message, Attachment, AttachmentKind, Blocked, ClarifyOption,
    ClarifyResolution, CodecError, CompactionMode, CompactionPhase, ContextWindowSource, Decision,
    EndReason, Envelope, ErrorDetail, GrantScope, HistoryItem, HostToRuntime, McpServerWire,
    McpTransportWire, MemoryListItem, MemoryScope, MessageSource, ModelProviderModelWire,
    ModelProviderWire, ModelSwitchReason, OboTokenEntry, PermissionMode, Preview, ProbeError,
    ProbeStatus, ProtocolError, RenewReason, ResolvedDecision, RiskLevel, RuntimeToHost,
    SessionState, SteerMark, SteerState, StreamChannel, SubagentPhase, SubagentResult,
    ThinkingLevel, ToolSource, ToolsReloadReason, TurnEndInfo, Usage, UsageTotals,
    PROTOCOL_VERSION,
};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};

// ---------------------------------------------------------------------------
// 构造样本
// ---------------------------------------------------------------------------

fn all_host_to_runtime() -> Vec<HostToRuntime> {
    vec![
        HostToRuntime::Initialize {
            protocol_version: 1,
            capabilities: vec!["stdio".into()],
            data_dir: "/data/agent".into(),
            proxy_config: Some(json!({"host": "127.0.0.1", "port": 7890})),
        },
        HostToRuntime::SessionStart {
            session_id: "sess-1".into(),
            workspace: "~/code/bbc".into(),
            mode: PermissionMode::AutoEdit,
            model: Some("p:1:glm-5.3".into()),
            skills: vec!["sql-review".into()],
            history_ref: None,
            title: None,
            unattended: false,
            origin: None,
            conv_id: None,
            conv_type: None,
            display_name: None,
        },
        HostToRuntime::UserMessage {
            session_id: "sess-1".into(),
            text: "修复登录超时 bug".into(),
            attachments: vec![Attachment {
                path: "/Users/u/Desktop/a.png".into(),
                kind: AttachmentKind::Image,
                name: "a.png".into(),
                size: 1_024,
                mime: Some("image/png".into()),
            }],
            slash: Some("/strong".into()),
            thinking: Some(ThinkingLevel::High),
            source: None,
            bg: None,
        },
        HostToRuntime::PermissionResponse {
            request_id: "req-1".into(),
            decision: Decision::Allow,
            scope: GrantScope::Session,
            edited_args: Some(json!({"cmd": "cargo test"})),
            accepted_hunks: None,
        },
        // D20 澄清回答
        HostToRuntime::ClarifyResponse {
            question_id: "q-call-1".into(),
            answers: vec!["加漂移窗口".into()],
            free_text: Some("顺带补一条单测".into()),
        },
        HostToRuntime::RunCancel {
            session_id: "sess-1".into(),
            run_id: "terminal-1".into(),
            graceful: true,
        },
        HostToRuntime::SessionInterrupt {
            session_id: "sess-1".into(),
        },
        HostToRuntime::SessionSetMode {
            session_id: "sess-1".into(),
            mode: PermissionMode::FullAuto,
        },
        HostToRuntime::SessionRename {
            session_id: "sess-1".into(),
            title: "与张三的对话".into(),
        },
        HostToRuntime::SessionEnd {
            session_id: "sess-1".into(),
            reason: EndReason::Logout,
        },
        HostToRuntime::OboToken {
            tokens: vec![OboTokenEntry {
                audience: "bbc-corp".into(),
                token: "tok-xyz".into(),
                exp: 1_730_000_000,
                scopes: vec!["kb:read".into()],
            }],
        },
        HostToRuntime::ToolsReload {
            reason: ToolsReloadReason::Skill,
        },
        HostToRuntime::Ping,
        HostToRuntime::Pong,
        // D15 §2.4/§3.3 追加
        HostToRuntime::MemoryList {
            limit: Some(7),
            scope: None,
            workspace_path: None,
        },
        HostToRuntime::MemoryDelete {
            scope: None,
            workspace_path: None,
            name: "gitee-remote".into(),
        },
        HostToRuntime::ModelSwitch {
            session_id: Some("s1".into()),
            model: Some("p:2:deepseek-chat".into()),
            reason: Some("user".into()),
        },
        // 2026-12-05 模型上下文窗口通报（宿主→RT，NTF）
        HostToRuntime::ModelContextWindow {
            session_id: "s1".into(),
            model: "glm-5.4".into(),
            context_window: 1_048_576,
            source: ContextWindowSource::Ref,
        },
        // D33 §3.3：run 历史回放
        HostToRuntime::RunHistory {
            run_id: "r-9".into(),
        },
        // 2026-12-03 消息回退（工作台消息编辑重发）
        HostToRuntime::SessionRollback {
            session_id: "sess-1".into(),
            user_index: 2,
            expect_text: "修复登录超时 bug".into(),
        },
        // 2026-12-06 模型直连：供应商清单下发 + 测试连接
        HostToRuntime::ModelProviders {
            providers: vec![ModelProviderWire {
                id: "3f1c9a2e".into(),
                name: "智谱".into(),
                base_url: "https://open.bigmodel.cn/api/paas/v4".into(),
                api_key: "sk-zhipu-test-000000".into(),
                models: vec![ModelProviderModelWire {
                    id: "glm-5.4".into(),
                    label: Some("GLM-5.4".into()),
                }],
                profile: "zhipu".into(),
            }],
            default_model: Some("p:3f1c9a2e:glm-5.4".into()),
        },
        HostToRuntime::ModelProbe {
            base_url: "https://api.deepseek.com/v1".into(),
            api_key: "sk-ds-test-0000000".into(),
            profile: "deepseek".into(),
        },
        // 2026-12-28「会话清理」：占用统计 + 回收空闲页
        HostToRuntime::SessionStorage,
        HostToRuntime::StoreVacuum,
    ]
}

fn all_runtime_to_host() -> Vec<RuntimeToHost> {
    vec![
        RuntimeToHost::InitializeResult {
            runtime_version: "0.1.0".into(),
            tools: vec!["read_file".into(), "run_command".into()],
            capabilities: vec!["stdio".into()],
        },
        RuntimeToHost::RuntimeReady {
            runtime_version: "0.1.0".into(),
            active_sessions: 0,
            wal_healthy: true,
        },
        RuntimeToHost::SessionReady {
            session_id: "sess-1".into(),
            restored: true,
            replayed_events: Some(42),
            warnings: vec!["压缩退化为截断".into()],
        },
        RuntimeToHost::StreamDelta {
            session_id: "sess-1".into(),
            delta: "正在定位".into(),
            seq: 7,
            channel: StreamChannel::Text,
        },
        RuntimeToHost::StreamDone {
            session_id: "sess-1".into(),
            finish_reason: "stop".into(),
            usage: Usage {
                in_tokens: 1200,
                out_tokens: 300,
                ..Default::default()
            },
        },
        RuntimeToHost::ToolCall {
            call_id: "call-1".into(),
            session_id: "sess-1".into(),
            tool: "run_command".into(),
            args: json!({"cmd": "cargo test"}),
            risk: RiskLevel::High,
            parallel: false,
            source: ToolSource::Local,
        },
        RuntimeToHost::ToolResult {
            session_id: "sess-1".into(),
            call_id: "call-1".into(),
            ok: false,
            summary: "被危险命令规则阻断".into(),
            truncated: false,
            exit_code: None,
            blocked: Some(Blocked {
                rule: "rm -rf".into(),
                kind: "danger-cmd".into(),
            }),
            duration_ms: Some(12),
        },
        RuntimeToHost::PermissionRequest {
            session_id: "sess-1".into(),
            request_id: "req-1".into(),
            tool: "run_command".into(),
            risk: RiskLevel::High,
            args: json!({"cmd": "cargo build"}),
            reason: "高危命令需确认".into(),
            preview: Some(Preview::Command {
                command: "cargo build".into(),
            }),
            options: vec![GrantScope::Once, GrantScope::Session, GrantScope::Permanent],
        },
        // D20 澄清提问（不超时）
        RuntimeToHost::ClarifyRequest {
            session_id: "sess-1".into(),
            question_id: "q-call-1".into(),
            question: "用哪种方式修复？".into(),
            header: Some("修复方式".into()),
            options: vec![
                ClarifyOption {
                    label: "加漂移窗口".into(),
                    description: Some("±60s 容忍时钟偏移".into()),
                },
                ClarifyOption {
                    label: "对齐 NTP".into(),
                    description: None,
                },
            ],
            multi_select: false,
        },
        // 2026-12-02 审批/提问落定镜像上行（停止中断作废须到达宿主）
        RuntimeToHost::PermissionResolved {
            session_id: "sess-1".into(),
            request_id: "pr-call-1".into(),
            decision: ResolvedDecision::Cancelled,
            scope: GrantScope::Once,
        },
        RuntimeToHost::ClarifyResolved {
            session_id: "sess-1".into(),
            question_id: "q-call-1".into(),
            decision: ClarifyResolution::Cancelled,
            answers: String::new(),
        },
        RuntimeToHost::CompactionEvent {
            session_id: "sess-1".into(),
            phase: CompactionPhase::Done,
            mode: Some(CompactionMode::Summarize),
            freed_tokens: Some(42_000),
            kept_rounds: Some(36),
            degraded: true,
            summary: Some("## User Request and Intent\n改日志".into()),
            degraded_reason: None,
        },
        RuntimeToHost::ModelSwitched {
            session_id: "sess-1".into(),
            model: Some("p:1:glm-5.3".into()),
            reason: ModelSwitchReason::Auto,
        },
        RuntimeToHost::SubagentSpawn {
            session_id: "sess-1".into(),
            sub_id: "sub-1".into(),
            task_digest: "定位超时来源".into(),
            task: "仓库根：/repo。只调查、不改代码：定位超时来源，给出 file:line。".into(),
            tool_subset: vec!["read_file".into(), "grep_files".into()],
            kind: "explorer".into(),
            role: "技术分析".into(),
        },
        RuntimeToHost::SubagentEvent {
            session_id: "sess-1".into(),
            sub_id: "sub-1".into(),
            phase: SubagentPhase::Delta,
            summary: Some("已读 3 个文件".into()),
        },
        RuntimeToHost::SubagentJoin {
            session_id: "sess-1".into(),
            results: vec![SubagentResult {
                sub_id: "sub-1".into(),
                ok: true,
                summary: "超时源于 30s 数据库等待".into(),
            }],
        },
        // D33 §3.2：probe 过程明细
        RuntimeToHost::SubagentTrace {
            session_id: "sess-1".into(),
            sub_id: "r-9".into(),
            item: bbrt_protocol::SubagentTraceItem::ToolCall {
                call_id: "c1".into(),
                tool: "read_file".into(),
                args_masked: "{\"path\":\"a.rs\"}".into(),
                risk: bbrt_protocol::RiskLevel::Low,
            },
        },
        RuntimeToHost::SubagentTrace {
            session_id: "sess-1".into(),
            sub_id: "r-9".into(),
            item: bbrt_protocol::SubagentTraceItem::Reasoning {
                text: "先看超时阈值再查连接池".into(),
                delta: false,
            },
        },
        RuntimeToHost::SubagentTrace {
            session_id: "sess-1".into(),
            sub_id: "r-9".into(),
            item: bbrt_protocol::SubagentTraceItem::Text {
                text: "已定位问题".into(),
            },
        },
        RuntimeToHost::RunHistoryResult {
            run_id: "r-9".into(),
            items: vec![bbrt_protocol::HistoryItem::User {
                text: "定位超时来源".into(),
                ts: None,
                turn_done_at: None,
                attachments: vec![],
                llm_calls: None,
                steer: None,
            source: None,
            }],
        },
        RuntimeToHost::SessionStateReport {
            session_id: "sess-1".into(),
            state: SessionState::WaitingPermission,
            reason: "门控第⑥步 confirm".into(),
        },
        RuntimeToHost::SessionStateReport {
            session_id: "sess-1".into(),
            state: SessionState::WaitingClarify,
            reason: "ask_user 等待澄清回答".into(),
        },
        RuntimeToHost::SessionEnded {
            session_id: "sess-1".into(),
            summary: "修复登录超时并跑通测试".into(),
        },
        // 2026-11-11 标题/中断回执
        RuntimeToHost::SessionInterrupted {
            session_id: "sess-1".into(),
        },
        // D49 steer：补充指令受理回执 + 处置通知（injected/dropped 同变体）
        RuntimeToHost::SteerAccepted {
            session_id: "sess-1".into(),
            seq: 3,
        },
        RuntimeToHost::SteerEvent {
            session_id: "sess-1".into(),
            state: SteerState::Injected,
            seqs: vec![3, 4],
        },
        RuntimeToHost::SteerEvent {
            session_id: "sess-1".into(),
            state: SteerState::Dropped,
            seqs: vec![5],
        },
        RuntimeToHost::SessionRenamed {
            session_id: "sess-1".into(),
            title: "修复登录超时".into(),
        },
        RuntimeToHost::OboRenew {
            reason: RenewReason::Expiring,
        },
        RuntimeToHost::Ping,
        RuntimeToHost::Pong,
        RuntimeToHost::Error {
            code: 8011,
            message: "连不上模型服务（连接被拒绝）".into(),
            fatal: false,
            session_id: Some("sess-1".into()),
            turn: None,
            detail: None,
        },
        // D15 §2.4/§3.3 追加（3 UNT + 3 回执）
        RuntimeToHost::MemorySaved {
            session_id: "sess-1".into(),
            name: "gitee-remote".into(),
            title: "Gitee 远端".into(),
            memory_type: "knowledge".into(),
            updated: true,
            scope: None,
            workspace_name: None,
        },
        RuntimeToHost::MemoryEvicted {
            session_id: None,
            name: "old-note".into(),
            reason: "capacity".into(),
        },
        RuntimeToHost::MemoryListResult {
            items: vec![MemoryListItem {
                name: "gitee-remote".into(),
                title: "Gitee 远端".into(),
                memory_type: "knowledge".into(),
                updated_at: 1_790_000_000_000,
                hook: "记住.*远端".into(),
                scope: None,
                workspace_name: None,
                global_type: None,
            }],
        },
        RuntimeToHost::MemoryDeleteResult { ok: true },
        // D23/M3：公共层移除回执
        RuntimeToHost::MemoryForgetResult {
            removed: vec!["[画像] 用户叫小红".into()],
        },
        // 2026-12-03 消息回退回执（错误走 Error{8001/8002/8003}）
        RuntimeToHost::SessionRollbackResult {
            session_id: "sess-1".into(),
            last_usage: None,
            session_usage: None,
        },
        // 2026-12-06 供应商测试连接回执
        RuntimeToHost::ModelProbeResult {
            status: ProbeStatus::Ok,
            elapsed_ms: 412,
            model_count: Some(3),

            models: vec!["glm-5.4".into(), "glm-4.7".into()],
            error: None,
            suggested_base_url: None,
            profile: "zhipu".into(),
        },
        // 2026-12-28「会话清理」：占用统计回执 + 回收空闲页回执
        RuntimeToHost::SessionStorageResult {
            items: vec![bbrt_protocol::SessionStorageItem {
                id: "sess-1".into(),
                events: 12,
                bytes: 4_096,
            }],
        },
        RuntimeToHost::StoreVacuumResult {
            before_bytes: 456_982_528,
            after_bytes: 295_297_024,
        },
    ]
}

// ---------------------------------------------------------------------------
// 工具函数
// ---------------------------------------------------------------------------

fn roundtrip<M>(msg: &M)
where
    M: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let s = serde_json::to_string(msg).expect("serialize");
    let back: M = serde_json::from_str(&s).expect("deserialize");
    assert_eq!(&back, msg, "roundtrip 不一致，线路形态: {s}");
}

fn golden<T: Serialize>(msg: &T, expected: Value) {
    assert_eq!(serde_json::to_value(msg).expect("serialize"), expected);
}

// ---------------------------------------------------------------------------
// 全类型 roundtrip
// ---------------------------------------------------------------------------

#[test]
fn roundtrip_all_host_to_runtime() {
    let all = all_host_to_runtime();
    assert_eq!(
        all.len(),
        24,
        "D11 §4 宿主→RT 15 类型 + D15 追加 3 类型 + model.switch + 双向 ping/pong + D20 clarify.response + session.set_mode + 2026-12-03 session.rollback + 2026-12-05 model.context_window + 2026-12-06 model.providers/model.probe（委派 delegate.* 已随委派域退役，run.cancel 取代）+ 2026-12-28 session.storage/store.vacuum"
    );
    for msg in &all {
        roundtrip(msg);
    }
}

#[test]
fn roundtrip_all_runtime_to_host() {
    let all = all_runtime_to_host();
    assert_eq!(
        all.len(),
        41,
        "D11 §4 RT→宿主 21 类型 + 双向 ping/pong + 2026-11-11 interrupted/renamed + D20 clarify.request/状态样本 + D23 memory.forget.result + 2026-12-02 permission.response/clarify.response 落定镜像 + 2026-12-03 session.rollback.result + 2026-12-06 model.probe.result + 2026-12-12 subagent.trace reasoning + D49 steer.accepted/steer.event + 2026-12-28 session.storage.result/store.vacuum.result"
    );
    for msg in &all {
        roundtrip(msg);
    }
}

// ---------------------------------------------------------------------------
// 黄金样本：JSON → 枚举 → JSON
// ---------------------------------------------------------------------------

#[test]
fn golden_session_start() {
    // Option 字段缺席不出现（historyRef/backendHint/title）
    golden(
        &HostToRuntime::SessionStart {
            session_id: "sess-1".into(),
            workspace: "~/code/bbc".into(),
            mode: PermissionMode::Ask,
            model: None, // None=缺席不序列化(golden)
            skills: vec!["sql-review".into()],
            history_ref: None,
            title: None,
            unattended: false,
            origin: None,
            conv_id: None,
            conv_type: None,
            display_name: None,
        },
        json!({
            "type": "session.start",
            "sessionId": "sess-1",
            "workspace": "~/code/bbc",
            "mode": "ask",
            "skills": ["sql-review"]
        }),
    );
    // 反向：JSON 字符串 → 枚举（2026-11-26 单档化：旧宿主 JSON 仍带 modelPolicy，
    // 现为被容忍的未知字段）
    let m: HostToRuntime = serde_json::from_str(
        r#"{"type":"session.start","sessionId":"s","workspace":"w","mode":"full-auto","modelPolicy":"auto","skills":[]}"#,
    )
    .unwrap();
    assert!(matches!(
        m,
        HostToRuntime::SessionStart {
            mode: PermissionMode::FullAuto,
            ..
        }
    ));
}

#[test]
fn session_start_unattended_fields_roundtrip() {
    // D35：unattended 双向；缺省不序列化（旧 golden 兼容）。审批等待窗口
    // approvalTimeoutSecs 已随「审批不超时」拍板退役（2026-11-25），旧宿主
    // 多发该字段被 serde 忽略
    let msg = HostToRuntime::SessionStart {
        session_id: "sess-u".into(),
        workspace: String::new(),
        mode: PermissionMode::Ask,
        model: None,
        skills: vec![],
        history_ref: None,
        title: None,
        unattended: true,
        origin: None,
        conv_id: None,
        conv_type: None,
        display_name: None,
    };
    let payload = serde_json::to_value(&msg).unwrap();
    assert_eq!(payload["unattended"], json!(true));
    assert!(payload.get("approvalTimeoutSecs").is_none());
    let back: HostToRuntime = serde_json::from_value(payload).unwrap();
    assert_eq!(back, msg);
    // 旧宿主多发已退役字段：解析不报错、缺席语义
    let legacy = serde_json::json!({
        "type": "session.start", "sessionId": "sess-u2", "workspace": "",
        "mode": "ask", "modelPolicy": "auto", "skills": [],
        "unattended": true, "approvalTimeoutSecs": 1800,
    });
    let m: HostToRuntime = serde_json::from_value(legacy).unwrap();
    assert!(matches!(
        m,
        HostToRuntime::SessionStart {
            unattended: true,
            ..
        }
    ));
}

#[test]
fn session_start_origin_fields_roundtrip() {
    // 2026-11-23 场景提示词：origin/convId/convType 双向；缺省不序列化
    let msg = HostToRuntime::SessionStart {
        session_id: "sess-e".into(),
        workspace: String::new(),
        mode: PermissionMode::Ask,
        model: None,
        skills: vec![],
        history_ref: None,
        title: Some("与张三的对话".into()),
        unattended: false,
        origin: Some("embedded".into()),
        conv_id: Some("886".into()),
        conv_type: Some("group".into()),
        display_name: None,
    };
    let payload = serde_json::to_value(&msg).unwrap();
    assert_eq!(payload["origin"], json!("embedded"));
    assert_eq!(payload["convId"], json!("886"));
    assert_eq!(payload["convType"], json!("group"));
    let back: HostToRuntime = serde_json::from_value(payload).unwrap();
    assert_eq!(back, msg);
    // 缺省不序列化（旧宿主兼容）
    let bare = HostToRuntime::SessionStart {
        session_id: "s".into(),
        workspace: "w".into(),
        mode: PermissionMode::Ask,
        model: None,
        skills: vec![],
        history_ref: None,
        title: None,
        unattended: false,
        origin: None,
        conv_id: None,
        conv_type: None,
        display_name: None,
    };
    let v = serde_json::to_value(&bare).unwrap();
    assert!(v.get("origin").is_none());
    assert!(v.get("convId").is_none());
    assert!(v.get("convType").is_none());
}

#[test]
fn golden_stream_channels() {
    for (channel, name) in [
        (StreamChannel::Text, "text"),
        (StreamChannel::Reasoning, "reasoning"),
    ] {
        golden(
            &RuntimeToHost::StreamDelta {
                session_id: "s".into(),
                delta: "x".into(),
                seq: 1,
                channel,
            },
            json!({"type":"stream.delta","sessionId":"s","delta":"x","seq":1,"channel":name}),
        );
    }
}

#[test]
fn golden_tool_call_and_result() {
    golden(
        &RuntimeToHost::ToolCall {
            call_id: "c1".into(),
            session_id: "s".into(),
            tool: "edit_file".into(),
            args: json!({"path": "a.rs"}),
            risk: RiskLevel::Medium,
            parallel: false,
            source: ToolSource::Local,
        },
        json!({
            "type":"tool.call","callId":"c1","sessionId":"s","tool":"edit_file",
            "args":{"path":"a.rs"},"risk":"medium","parallel":false,"source":"self"
        }),
    );
    golden(
        &RuntimeToHost::ToolResult {
            session_id: "s".into(),
            call_id: "c1".into(),
            ok: false,
            summary: "命令被阻断".into(),
            truncated: false,
            exit_code: Some(9),
            blocked: Some(Blocked {
                rule: "sudo".into(),
                kind: "rule".into(),
            }),
            duration_ms: None,
        },
        json!({
            "type":"tool.result","sessionId":"s","callId":"c1","ok":false,"summary":"命令被阻断",
            "truncated":false,"exitCode":9,"blocked":{"rule":"sudo","kind":"rule"}
        }),
    );
}

#[test]
fn golden_permission_request_and_response() {
    golden(
        &RuntimeToHost::PermissionRequest {
            session_id: "sess-9".into(),
            request_id: "req-9".into(),
            tool: "run_command".into(),
            risk: RiskLevel::High,
            args: json!({"cmd": "cargo build"}),
            reason: "高危命令需确认".into(),
            preview: Some(Preview::Command {
                command: "cargo build".into(),
            }),
            options: vec![GrantScope::Once, GrantScope::Session, GrantScope::Permanent],
        },
        json!({
            "type":"permission.request","sessionId":"sess-9","requestId":"req-9","tool":"run_command",
            "risk":"high","args":{"cmd":"cargo build"},"reason":"高危命令需确认",
            "preview":{"kind":"command","command":"cargo build"},
            "options":["once","session","permanent"]
        }),
    );
    golden(
        &HostToRuntime::PermissionResponse {
            request_id: "req-9".into(),
            decision: Decision::Deny,
            scope: GrantScope::Once,
            edited_args: None,
            accepted_hunks: None,
        },
        json!({
            "type":"permission.response","requestId":"req-9",
            "decision":"deny","scope":"once"
        }),
    );
}

/// D20 澄清提问双契约（wire 锁定：camelCase 键 + multiSelect 默认缺省 false 不上线路）
#[test]
fn golden_clarify_request_and_response() {
    golden(
        &RuntimeToHost::ClarifyRequest {
            session_id: "sess-9".into(),
            question_id: "q-call-9".into(),
            question: "用哪种方式修复？".into(),
            header: Some("修复方式".into()),
            options: vec![
                ClarifyOption {
                    label: "加漂移窗口".into(),
                    description: Some("±60s 容忍时钟偏移".into()),
                },
                ClarifyOption {
                    label: "对齐 NTP".into(),
                    description: None,
                },
            ],
            multi_select: true,
        },
        json!({
            "type":"clarify.request","sessionId":"sess-9","questionId":"q-call-9",
            "question":"用哪种方式修复？","header":"修复方式",
            "options":[
                {"label":"加漂移窗口","description":"±60s 容忍时钟偏移"},
                {"label":"对齐 NTP"}
            ],
            "multiSelect":true
        }),
    );
    golden(
        &HostToRuntime::ClarifyResponse {
            question_id: "q-call-9".into(),
            answers: vec!["加漂移窗口".into()],
            free_text: None,
        },
        json!({
            "type":"clarify.response","questionId":"q-call-9",
            "answers":["加漂移窗口"]
        }),
    );
}

/// 审批/提问落定镜像上行双契约（2026-12-02）：与下行应答同名双向；上行带 sessionId
/// （宿主按会话落流），decision 取值与前端 bridge/tauri.ts 既有 case 的字面判断对齐
/// （审批 allow|deny|cancelled、提问 answered|cancelled）
#[test]
fn golden_resolved_mirrors_upstream() {
    golden(
        &RuntimeToHost::PermissionResolved {
            session_id: "sess-9".into(),
            request_id: "req-9".into(),
            decision: ResolvedDecision::Cancelled,
            scope: GrantScope::Once,
        },
        json!({
            "type":"permission.response","sessionId":"sess-9","requestId":"req-9",
            "decision":"cancelled","scope":"once"
        }),
    );
    // 用户应答回执形态
    golden(
        &RuntimeToHost::PermissionResolved {
            session_id: "sess-9".into(),
            request_id: "req-9".into(),
            decision: ResolvedDecision::Allow,
            scope: GrantScope::Session,
        },
        json!({
            "type":"permission.response","sessionId":"sess-9","requestId":"req-9",
            "decision":"allow","scope":"session"
        }),
    );
    golden(
        &RuntimeToHost::ClarifyResolved {
            session_id: "sess-9".into(),
            question_id: "q-call-9".into(),
            decision: ClarifyResolution::Cancelled,
            answers: String::new(),
        },
        json!({
            "type":"clarify.response","sessionId":"sess-9","questionId":"q-call-9",
            "decision":"cancelled","answers":""
        }),
    );
    golden(
        &RuntimeToHost::ClarifyResolved {
            session_id: "sess-9".into(),
            question_id: "q-call-9".into(),
            decision: ClarifyResolution::Answered,
            answers: "加漂移窗口".into(),
        },
        json!({
            "type":"clarify.response","sessionId":"sess-9","questionId":"q-call-9",
            "decision":"answered","answers":"加漂移窗口"
        }),
    );
    // 同名下行的两个变体互不串扰：上行带 sessionId，下行不带
    let up: RuntimeToHost = serde_json::from_str(
        r#"{"type":"permission.response","sessionId":"sess-9","requestId":"req-9","decision":"cancelled","scope":"once"}"#,
    )
    .unwrap();
    assert!(matches!(
        up,
        RuntimeToHost::PermissionResolved {
            decision: ResolvedDecision::Cancelled,
            ..
        }
    ));
    let down: HostToRuntime = serde_json::from_str(
        r#"{"type":"permission.response","requestId":"req-9","decision":"deny","scope":"once"}"#,
    )
    .unwrap();
    assert!(matches!(down, HostToRuntime::PermissionResponse { .. }));
}

#[test]
fn golden_compaction_and_model_switched() {
    golden(
        &RuntimeToHost::CompactionEvent {
            session_id: "s".into(),
            phase: CompactionPhase::Start,
            mode: None,
            freed_tokens: None,
            kept_rounds: None,
            degraded: false,
            summary: None,
            degraded_reason: None,
        },
        json!({"type":"compaction.event","sessionId":"s","phase":"start"}),
    );
    // 2026-12-06 压缩重做：start 带方式（只有摘要方式才发 start）；done 带方式/
    // 真实尾部轮数/degraded（此前桥接层丢弃）/摘要正文；cancelled=摘要中途被停止
    golden(
        &RuntimeToHost::CompactionEvent {
            session_id: "s".into(),
            phase: CompactionPhase::Start,
            mode: Some(CompactionMode::Summarize),
            freed_tokens: None,
            kept_rounds: None,
            degraded: false,
            summary: None,
            degraded_reason: None,
        },
        json!({"type":"compaction.event","sessionId":"s","phase":"start","mode":"summarize"}),
    );
    // 摘要失败退化：degraded 与原因随事件上行（2026-12-06）
    golden(
        &RuntimeToHost::CompactionEvent {
            session_id: "s".into(),
            phase: CompactionPhase::Done,
            mode: Some(CompactionMode::Summarize),
            freed_tokens: Some(9_000),
            kept_rounds: Some(6),
            degraded: true,
            summary: Some("## User Request and Intent\n（摘要器失败，确定性交接）".into()),
            degraded_reason: Some("额度或余额不足（HTTP 402）".into()),
        },
        json!({"type":"compaction.event","sessionId":"s","phase":"done","mode":"summarize","freedTokens":9000,"keptRounds":6,"degraded":true,"summary":"## User Request and Intent\n（摘要器失败，确定性交接）","degradedReason":"额度或余额不足（HTTP 402）"}),
    );
    golden(
        &RuntimeToHost::CompactionEvent {
            session_id: "s".into(),
            phase: CompactionPhase::Done,
            mode: Some(CompactionMode::Prune),
            freed_tokens: Some(8_000),
            kept_rounds: Some(40),
            degraded: false,
            summary: None,
            degraded_reason: None,
        },
        json!({"type":"compaction.event","sessionId":"s","phase":"done","mode":"prune","freedTokens":8000,"keptRounds":40}),
    );
    golden(
        &RuntimeToHost::CompactionEvent {
            session_id: "s".into(),
            phase: CompactionPhase::Done,
            mode: Some(CompactionMode::Summarize),
            freed_tokens: Some(42_000),
            kept_rounds: Some(36),
            degraded: true,
            summary: Some("## User Request and Intent\n改日志".into()),
            degraded_reason: None,
        },
        json!({"type":"compaction.event","sessionId":"s","phase":"done","mode":"summarize","freedTokens":42000,"keptRounds":36,"degraded":true,"summary":"## User Request and Intent\n改日志"}),
    );
    golden(
        &RuntimeToHost::CompactionEvent {
            session_id: "s".into(),
            phase: CompactionPhase::Cancelled,
            mode: Some(CompactionMode::Summarize),
            freed_tokens: None,
            kept_rounds: None,
            degraded: false,
            summary: None,
            degraded_reason: None,
        },
        json!({"type":"compaction.event","sessionId":"s","phase":"cancelled","mode":"summarize"}),
    );
    golden(
        &RuntimeToHost::ModelSwitched {
            session_id: "s".into(),
            model: None,
            reason: ModelSwitchReason::Downgrade,
        },
        json!({"type":"model.switched","sessionId":"s","reason":"downgrade"}),
    );
    // 2026-11-26 单档化：档位字段 from/to 退役——旧 WAL 行多出这两个字段，
    // 反序列化忽略、回放不断裂（同 approvalTimeoutSecs 的退役口径）
    let legacy: RuntimeToHost = serde_json::from_value(json!({
        "type":"model.switched","sessionId":"s","from":"strong","to":"fast",
        "reason":"downgrade"
    }))
    .unwrap();
    assert!(matches!(
        legacy,
        RuntimeToHost::ModelSwitched {
            session_id,
            model: None,
            reason: ModelSwitchReason::Downgrade,
        } if session_id == "s"
    ));
    // model.switch 同理：旧宿主多带 to 被忽略，model 缺席=回公司默认档
    let legacy_switch: HostToRuntime = serde_json::from_value(json!({
        "type":"model.switch","sessionId":"s","to":"fast"
    }))
    .unwrap();
    assert!(matches!(
        legacy_switch,
        HostToRuntime::ModelSwitch {
            session_id: Some(_),
            model: None,
            ..
        }
    ));
}

#[test]
fn golden_subagent_join() {
    golden(
        &RuntimeToHost::SubagentJoin {
            session_id: "s".into(),
            results: vec![
                SubagentResult {
                    sub_id: "sub-1".into(),
                    ok: true,
                    summary: "命中 3 处".into(),
                },
                SubagentResult {
                    sub_id: "sub-2".into(),
                    ok: false,
                    summary: "超步自杀，部分结果".into(),
                },
            ],
        },
        json!({
            "type":"subagent.join","sessionId":"s",
            "results":[
                {"subId":"sub-1","ok":true,"summary":"命中 3 处"},
                {"subId":"sub-2","ok":false,"summary":"超步自杀，部分结果"}
            ]
        }),
    );
}

/// D33 §3.2：probe 过程明细——item tag=kind 三态；WAL 行 payload 同构
#[test]
fn golden_d33_subagent_trace_and_run_history() {
    golden(
        &RuntimeToHost::SubagentTrace {
            session_id: "s".into(),
            sub_id: "r-9".into(),
            item: bbrt_protocol::SubagentTraceItem::ToolCall {
                call_id: "c1".into(),
                tool: "run_command".into(),
                args_masked: "{\"command\":\"cargo test\"}".into(),
                risk: bbrt_protocol::RiskLevel::High,
            },
        },
        json!({
            "type":"subagent.trace","sessionId":"s","subId":"r-9",
            "item":{
                "kind":"tool_call","callId":"c1","tool":"run_command",
                "argsMasked":"{\"command\":\"cargo test\"}","risk":"high"
            }
        }),
    );
    golden(
        &RuntimeToHost::SubagentTrace {
            session_id: "s".into(),
            sub_id: "r-9".into(),
            item: bbrt_protocol::SubagentTraceItem::ToolResult {
                call_id: "c1".into(),
                ok: true,
                summary: "12 passed".into(),
                duration_ms: 4200,
                exit_code: Some(0),
                truncated: false,
                blocked_code: None,
            },
        },
        json!({
            "type":"subagent.trace","sessionId":"s","subId":"r-9",
            // exitCode=Some(0) 照发；truncated=false / blockedCode=None 不占线
            "item":{"kind":"tool_result","callId":"c1","ok":true,"summary":"12 passed","durationMs":4200,"exitCode":0}
        }),
    );
    // 2026-12-12：拦截结果结构化（工具卡红条「被阻止 · 8020」此前只显「失败」）
    golden(
        &RuntimeToHost::SubagentTrace {
            session_id: "s".into(),
            sub_id: "r-9".into(),
            item: bbrt_protocol::SubagentTraceItem::ToolResult {
                call_id: "c2".into(),
                ok: false,
                summary: "[被拦] 命令写目标 /dev/null; 不在工作区白名单内".into(),
                duration_ms: 0,
                exit_code: None,
                truncated: false,
                blocked_code: Some(8020),
            },
        },
        json!({
            "type":"subagent.trace","sessionId":"s","subId":"r-9",
            "item":{"kind":"tool_result","callId":"c2","ok":false,
                    "summary":"[被拦] 命令写目标 /dev/null; 不在工作区白名单内","durationMs":0,"blockedCode":8020}
        }),
    );
    // 2026-12-12：思考——delta=true 流式增量（直播）、false 整段（WAL 回放）
    golden(
        &RuntimeToHost::SubagentTrace {
            session_id: "s".into(),
            sub_id: "r-9".into(),
            item: bbrt_protocol::SubagentTraceItem::Reasoning {
                text: "先看超时阈值".into(),
                delta: true,
            },
        },
        json!({
            "type":"subagent.trace","sessionId":"s","subId":"r-9",
            "item":{"kind":"reasoning","text":"先看超时阈值","delta":true}
        }),
    );
    golden(
        &RuntimeToHost::SubagentTrace {
            session_id: "s".into(),
            sub_id: "r-9".into(),
            item: bbrt_protocol::SubagentTraceItem::Reasoning {
                text: "先看超时阈值再查连接池".into(),
                delta: false,
            },
        },
        json!({
            "type":"subagent.trace","sessionId":"s","subId":"r-9",
            "item":{"kind":"reasoning","text":"先看超时阈值再查连接池","delta":false}
        }),
    );
    golden(
        &RuntimeToHost::SubagentTrace {
            session_id: "s".into(),
            sub_id: "r-9".into(),
            item: bbrt_protocol::SubagentTraceItem::Text {
                text: "已定位问题".into(),
            },
        },
        json!({
            "type":"subagent.trace","sessionId":"s","subId":"r-9",
            "item":{"kind":"text","text":"已定位问题"}
        }),
    );
    golden(
        &HostToRuntime::RunHistory {
            run_id: "r-9".into(),
        },
        json!({"type":"run.history","runId":"r-9"}),
    );
    golden(
        &RuntimeToHost::RunHistoryResult {
            run_id: "r-9".into(),
            items: vec![bbrt_protocol::HistoryItem::Tool {
                call_id: "c1".into(),
                tool: "read_file".into(),
                ok: Some(true),
                summary: Some("42 行".into()),
                args: Some("{\"path\":\"a.rs\"}".into()),
                risk: None,
                exit_code: None,
                duration_ms: None,
                blocked_code: None,
                truncated: None,
            }],
        },
        json!({
            "type":"run.history.result","runId":"r-9",
            "items":[{"kind":"tool","callId":"c1","tool":"read_file","ok":true,"summary":"42 行","args":"{\"path\":\"a.rs\"}"}]
        }),
    );
    // 2026-12-12：run.history 回放对齐直播——工具行带 risk/exit/耗时/拦截码/截断
    golden(
        &RuntimeToHost::RunHistoryResult {
            run_id: "r-9".into(),
            items: vec![
                bbrt_protocol::HistoryItem::Reasoning {
                    text: "先 curl 探活再解析".into(),
                },
                bbrt_protocol::HistoryItem::Tool {
                    call_id: "c3".into(),
                    tool: "run_command".into(),
                    ok: Some(false),
                    summary: Some("[被拦] 命令写目标 /dev/null; 不在工作区白名单内".into()),
                    args: Some("{\"command\":\"ls > /dev/null\"}".into()),
                    risk: Some(bbrt_protocol::RiskLevel::Medium),
                    exit_code: None,
                    duration_ms: Some(12),
                    blocked_code: Some(8020),
                    truncated: Some(false),
                },
            ],
        },
        json!({
            "type":"run.history.result","runId":"r-9",
            "items":[
                {"kind":"reasoning","text":"先 curl 探活再解析"},
                {"kind":"tool","callId":"c3","tool":"run_command","ok":false,
                 "summary":"[被拦] 命令写目标 /dev/null; 不在工作区白名单内","args":"{\"command\":\"ls > /dev/null\"}",
                 "risk":"medium","durationMs":12,"blockedCode":8020,"truncated":false}
            ]
        }),
    );
}

#[test]
fn golden_run_cancel() {
    golden(
        &HostToRuntime::RunCancel {
            session_id: "sess-1".into(),
            run_id: "terminal-9".into(),
            graceful: false,
        },
        json!({"type":"run.cancel","sessionId":"sess-1","runId":"terminal-9","graceful":false}),
    );
}

#[test]
fn golden_stream_done_usage_and_error() {
    golden(
        &RuntimeToHost::StreamDone {
            session_id: "s".into(),
            finish_reason: "tool_calls".into(),
            usage: Usage {
                in_tokens: 10,
                out_tokens: 20,
                ..Default::default()
            },
        },
        json!({"type":"stream.done","sessionId":"s","finishReason":"tool_calls","usage":{"in":10,"out":20}}),
    );
    golden(
        &RuntimeToHost::Error {
            code: 8011,
            message: "模型响应流中断（连接被重置）".into(),
            fatal: false,
            session_id: None,
            turn: None,
            detail: None,
        },
        // 无 detail 时线路字节与旧版逐字节一致（非模型类错误不受影响）
        json!({"type":"error","code":8011,"message":"模型响应流中断（连接被重置）","fatal":false}),
    );
}

#[test]
fn golden_stream_done_cached_and_model() {
    // D36：usage 增 cached_tokens/model（桌面端据此解析上下文上限）
    golden(
        &RuntimeToHost::StreamDone {
            session_id: "s".into(),
            finish_reason: "stop".into(),
            usage: Usage {
                in_tokens: 1000,
                out_tokens: 50,
                cached_tokens: Some(900),
                model: Some("glm-4.6".into()),
            },
        },
        json!({"type":"stream.done","sessionId":"s","finishReason":"stop","usage":{"in":1000,"out":50,"cached_tokens":900,"model":"glm-4.6"}}),
    );
    // D36：session.history.result 增 lastUsage（重启后状态条恢复）
    golden(
        &RuntimeToHost::SessionHistoryResult {
            session_id: "s".into(),
            items: vec![],
            last_usage: Some(Usage {
                in_tokens: 10,
                out_tokens: 2,
                cached_tokens: Some(8),
                model: Some("gpt-4o".into()),
            }),
            session_usage: Some(UsageTotals {
                in_tokens: 2010,
                cached_tokens: 908,
                cached_in_tokens: 1010,
                calls: 2,
                cached_calls: 1,
                model: Some("gpt-4o".into()),
            }),
        },
        json!({"type":"session.history.result","sessionId":"s","items":[],"lastUsage":{"in":10,"out":2,"cached_tokens":8,"model":"gpt-4o"},
               "sessionUsage":{"in":2010,"cached":908,"cachedIn":1010,"calls":2,"cachedCalls":1,"model":"gpt-4o"}}),
    );
}

#[test]
fn golden_ping_empty_payload() {
    golden(&HostToRuntime::Ping, json!({"type":"ping"}));
    golden(&HostToRuntime::Pong, json!({"type":"pong"}));
    golden(&RuntimeToHost::Ping, json!({"type":"ping"}));
    golden(&RuntimeToHost::Pong, json!({"type":"pong"}));
}

// ---------------------------------------------------------------------------
// D15 §2.4/§3.3 协议增量：六个消息 + 三个 REQ 回执的逐字断言
// ---------------------------------------------------------------------------

#[test]
fn golden_d15_memory_messages() {
    // memory.saved：变体字段名 memory_type（内部 tag 模式不得与 tag 名 type 同名），线路名 memoryType
    golden(
        &RuntimeToHost::MemorySaved {
            session_id: "sess-1".into(),
            name: "gitee-remote".into(),
            title: "Gitee 远端".into(),
            memory_type: "knowledge".into(),
            updated: false,
            scope: None,
            workspace_name: None,
        },
        json!({
            "type":"memory.saved","sessionId":"sess-1","name":"gitee-remote",
            "title":"Gitee 远端","memoryType":"knowledge","updated":false
        }),
    );
    // memory.evicted：sessionId 可缺省（会话外 LRU 淘汰）
    golden(
        &RuntimeToHost::MemoryEvicted {
            session_id: None,
            name: "old-note".into(),
            reason: "capacity".into(),
        },
        json!({"type":"memory.evicted","name":"old-note","reason":"capacity"}),
    );
    golden(
        &RuntimeToHost::MemoryEvicted {
            session_id: Some("sess-1".into()),
            name: "old-note".into(),
            reason: "capacity".into(),
        },
        json!({"type":"memory.evicted","sessionId":"sess-1","name":"old-note","reason":"capacity"}),
    );
    // 宿主→RT 三个 REQ：limit 可缺省
    golden(
        &HostToRuntime::MemoryList {
            limit: Some(7),
            scope: None,
            workspace_path: None,
        },
        json!({"type":"memory.list","limit":7}),
    );
    golden(
        &HostToRuntime::MemoryList {
            limit: None,
            scope: None,
            workspace_path: None,
        },
        json!({"type":"memory.list"}),
    );
    golden(
        &HostToRuntime::MemoryDelete {
            scope: None,
            workspace_path: None,
            name: "gitee-remote".into(),
        },
        json!({"type":"memory.delete","name":"gitee-remote"}),
    );

    // 三个 REQ 回执：条目 wire 名逐字照 D15（type/updated_at 保留原样）
    golden(
        &RuntimeToHost::MemoryListResult {
            items: vec![MemoryListItem {
                name: "gitee-remote".into(),
                title: "Gitee 远端".into(),
                memory_type: "knowledge".into(),
                updated_at: 1_790_000_000_000,
                hook: "记住.*远端".into(),
                scope: None,
                workspace_name: None,
                // D23/M3：携带=公共层条目（删除走 memory.forget）
                global_type: Some("画像".into()),
            }],
        },
        json!({
            "type":"memory.list.result",
            "items":[{"name":"gitee-remote","title":"Gitee 远端","type":"knowledge",
                      "updated_at":1790000000000u64,"hook":"记住.*远端","globalType":"画像"}]
        }),
    );
    golden(
        &RuntimeToHost::MemoryDeleteResult { ok: true },
        json!({"type":"memory.delete.result","ok":true}),
    );
    golden(
        &RuntimeToHost::MemoryForgetResult {
            removed: vec!["用户叫小红".into()],
        },
        json!({"type":"memory.forget.result","removed":["用户叫小红"]}),
    );

    // 信封路径：memory.saved 打包后 payload 不含 type 键，unwrap 可原样还原
    let saved = RuntimeToHost::MemorySaved {
        session_id: "sess-1".into(),
        name: "gitee-remote".into(),
        title: "Gitee 远端".into(),
        memory_type: "knowledge".into(),
        updated: true,
        scope: None,
        workspace_name: None,
    };
    let env = Envelope::wrap(PROTOCOL_VERSION, "r-1", &saved).expect("wrap");
    assert_eq!(env.msg_type, "memory.saved");
    assert_eq!(
        env.payload,
        json!({"sessionId":"sess-1","name":"gitee-remote","title":"Gitee 远端",
               "memoryType":"knowledge","updated":true})
    );
    assert_eq!(env.unwrap::<RuntimeToHost>().expect("unwrap"), saved);
}

#[test]
fn golden_session_state_report_names() {
    // D11 §3 枚举线路名逐一核对（snake_case）
    let names = [
        ("starting", SessionState::Starting),
        ("idle", SessionState::Idle),
        ("running", SessionState::Running),
        ("waiting_permission", SessionState::WaitingPermission),
        ("waiting_clarify", SessionState::WaitingClarify),
        ("subagent_fanout", SessionState::SubagentFanout),
        ("paused", SessionState::Paused),
        ("error", SessionState::Error),
        ("ended", SessionState::Ended),
    ];
    for (name, st) in names {
        assert_eq!(serde_json::to_value(st).unwrap(), json!(name));
        assert_eq!(SessionState::parse(name), Some(st));
        assert_eq!(st.to_string(), name);
        golden(
            // SessionStateReport 是 RuntimeToHost 的变体（非独立 struct），线路形态即消息 JSON
            &RuntimeToHost::SessionStateReport {
                session_id: "s".into(),
                state: st,
                reason: "test".into(),
            },
            json!({"type":"session.state","sessionId":"s","state":name,"reason":"test"}),
        );
    }
    assert_eq!(SessionState::parse("active"), None); // 08 篇旧枚举不得再出现
}

// ---------------------------------------------------------------------------
// 前向兼容
// ---------------------------------------------------------------------------

#[test]
fn golden_steer_messages_and_history_mark() {
    // D49 steer：回执与处置通知的 wire 形态（camelCase 字段；state 小写枚举值）
    golden(
        &RuntimeToHost::SteerAccepted {
            session_id: "sess-1".into(),
            seq: 7,
        },
        json!({"type":"steer.accepted","sessionId":"sess-1","seq":7}),
    );
    golden(
        &RuntimeToHost::SteerEvent {
            session_id: "sess-1".into(),
            state: SteerState::Injected,
            seqs: vec![7, 8],
        },
        json!({"type":"steer.event","sessionId":"sess-1","state":"injected","seqs":[7,8]}),
    );
    golden(
        &RuntimeToHost::SteerEvent {
            session_id: "sess-1".into(),
            state: SteerState::Dropped,
            seqs: vec![9],
        },
        json!({"type":"steer.event","sessionId":"sess-1","state":"dropped","seqs":[9]}),
    );
    // 历史条目：受理未处置（state 缺省不出键）/ 已注入 / 已丢弃；普通提问不出 steer 键
    golden(
        &HistoryItem::User {
            text: "别用 sed 了".into(),
            ts: Some(1_000),
            turn_done_at: Some(8_000),
            attachments: vec![],
            llm_calls: None,
            source: None,
            steer: Some(SteerMark {
                seq: 7,
                state: None,
            }),
        },
        json!({"kind":"user","text":"别用 sed 了","ts":1000,"turnDoneAt":8000,"steer":{"seq":7}}),
    );
    golden(
        &HistoryItem::User {
            text: "别用 sed 了".into(),
            ts: Some(1_000),
            turn_done_at: Some(8_000),
            attachments: vec![],
            llm_calls: None,
            source: None,
            steer: Some(SteerMark {
                seq: 7,
                state: Some(SteerState::Injected),
            }),
        },
        json!({"kind":"user","text":"别用 sed 了","ts":1000,"turnDoneAt":8000,"steer":{"seq":7,"state":"injected"}}),
    );
    let plain: HistoryItem =
        serde_json::from_str(r#"{"kind":"user","text":"旧消息","ts":1000}"#).unwrap();
    assert!(matches!(plain, HistoryItem::User { steer: None,
            source: None, .. }));
    // 丢弃后的系统提示行（steer.dropped WAL 行投影；count=本行条数，文案在前端）
    golden(
        &HistoryItem::SteerDropped { count: 2 },
        json!({"kind":"steerDropped","count":2}),
    );
}

#[test]
fn unknown_message_type_fails_decode_but_not_panics() {
    // D11 §4：未知 type → 忽略+计数上报（调用方决策）。此处仅保证可判别不 panic。
    let res: Result<HostToRuntime, _> = serde_json::from_str(r#"{"type":"future.thing","x":1}"#);
    assert!(res.is_err());
    let res: Result<RuntimeToHost, _> = serde_json::from_str(r#"{"type":"another.future"}"#);
    assert!(res.is_err());
}

#[test]
fn unknown_fields_are_tolerated() {
    // 前向兼容：不开 deny_unknown_fields，新版本宿主多带字段不报错
    let m: HostToRuntime = serde_json::from_str(
        r#"{"type":"session.start","sessionId":"s","workspace":"w","mode":"ask",
            "modelPolicy":"auto","skills":[],"futureField":{"a":1}}"#,
    )
    .unwrap();
    assert_eq!(
        m,
        HostToRuntime::SessionStart {
            session_id: "s".into(),
            workspace: "w".into(),
            mode: PermissionMode::Ask,
            model: None,
            skills: vec![],
            history_ref: None,
            title: None,
            unattended: false,
            origin: None,
            conv_id: None,
            conv_type: None,
            display_name: None,
        }
    );
}

// ---------------------------------------------------------------------------
// 信封
// ---------------------------------------------------------------------------

#[test]
fn envelope_wrap_unwrap_roundtrip() {
    let msg = HostToRuntime::SessionStart {
        session_id: "sess-1".into(),
        workspace: "~/code/bbc".into(),
        mode: PermissionMode::Ask,
        model: None,
        skills: vec![],
        history_ref: None,
        title: None,
        unattended: false,
        origin: None,
        conv_id: None,
        conv_type: None,
        display_name: None,
    };
    let env = Envelope::wrap(PROTOCOL_VERSION, "h-1", &msg).expect("wrap");
    assert_eq!(env.msg_type, "session.start");
    assert_eq!(
        env.payload,
        json!({"sessionId":"sess-1","workspace":"~/code/bbc","mode":"ask","skills":[]})
    );
    // 线路形态：type 在信封层、payload 嵌套，reply_to/ts 缺席
    assert_eq!(
        serde_json::to_value(&env).unwrap(),
        json!({
            "v":1,"id":"h-1","type":"session.start",
            "payload":{"sessionId":"sess-1","workspace":"~/code/bbc","mode":"ask","skills":[]}
        })
    );
    let back: HostToRuntime = env.unwrap().expect("unwrap");
    assert_eq!(back, msg);

    // reply_to / ts 注入
    let env = env.with_reply_to("r-9").with_ts(1_730_000_000);
    let shape = serde_json::to_value(&env).unwrap();
    assert_eq!(shape["reply_to"], json!("r-9"));
    assert_eq!(shape["ts"], json!(1_730_000_000));
}

#[test]
fn envelope_unwrap_ping_without_payload() {
    // ping 无字段：信封可无 payload 键
    let env: Envelope = serde_json::from_str(r#"{"v":1,"id":"h-7","type":"ping"}"#).unwrap();
    assert_eq!(env.payload, Value::Null);
    assert_eq!(env.unwrap::<HostToRuntime>().unwrap(), HostToRuntime::Ping);
}

#[test]
fn envelope_unwrap_payload_must_be_object() {
    let env: Envelope =
        serde_json::from_str(r#"{"v":1,"id":"h-7","type":"session.start","payload":[1,2]}"#)
            .unwrap();
    assert!(matches!(
        env.unwrap::<HostToRuntime>(),
        Err(ProtocolError::PayloadNotObject)
    ));
}

// ---------------------------------------------------------------------------
// codec 行式读写
// ---------------------------------------------------------------------------

#[test]
fn codec_write_read_roundtrip() {
    let mut buf = Vec::new();
    let env1 = Envelope::wrap(PROTOCOL_VERSION, "h-1", &HostToRuntime::Ping).unwrap();
    let env2 = Envelope::wrap(
        PROTOCOL_VERSION,
        "r-2",
        &RuntimeToHost::Error {
            code: 8010,
            message: "压缩后仍超限".into(),
            fatal: false,
            session_id: None,
            turn: None,
            detail: None,
        },
    )
    .unwrap();
    write_message(&mut buf, &env1).unwrap();
    write_message(&mut buf, &env2).unwrap();
    assert_eq!(buf.iter().filter(|b| **b == b'\n').count(), 2); // 每行一条

    let mut cur = Cursor::new(buf);
    assert_eq!(read_message(&mut cur).unwrap(), Some(env1));
    assert_eq!(read_message(&mut cur).unwrap(), Some(env2));
    assert_eq!(read_message(&mut cur).unwrap(), None); // EOF
}

#[test]
fn codec_tolerates_bom_and_blank_lines() {
    let data = "\u{feff}{\"v\":1,\"id\":\"h-1\",\"type\":\"ping\"}\n\n{\"v\":1,\"id\":\"h-2\",\"type\":\"pong\"}\n";
    let mut cur = Cursor::new(data.as_bytes().to_vec());
    let m1 = read_message(&mut cur).unwrap().unwrap();
    let m2 = read_message(&mut cur).unwrap().unwrap();
    assert_eq!(m1.id, "h-1");
    assert_eq!(m2.id, "h-2");
    assert_eq!(read_message(&mut cur).unwrap(), None);
}

#[test]
fn codec_rejects_oversize_line() {
    let big = format!("{}{}", "\"", "x".repeat(256 * 1024)); // > 255KB
    let mut cur = Cursor::new(format!("{}\n", big).into_bytes());
    assert!(matches!(
        read_message(&mut cur),
        Err(CodecError::LineTooLong)
    ));
}

#[test]
fn codec_rejects_malformed_json_and_bad_utf8() {
    let mut cur = Cursor::new(b"{not json}\n".to_vec());
    assert!(matches!(
        read_message(&mut cur),
        Err(CodecError::MalformedJson(_))
    ));
    let mut cur = Cursor::new(vec![0xff, b'\n']);
    assert!(matches!(
        read_message(&mut cur),
        Err(CodecError::InvalidUtf8)
    ));
}

// ---------------------------------------------------------------------------
// 错误类型实现 std::error::Error（编译期断言）
// ---------------------------------------------------------------------------

#[test]
fn error_types_impl_std_error() {
    fn assert_error<E: std::error::Error>() {}
    assert_error::<CodecError>();
    assert_error::<ProtocolError>();
    let e = TransitionProbe::Illegal {
        from: SessionState::Idle,
        to: SessionState::Running,
    };
    assert!(!e.to_string().is_empty());
}

// 本地探针：验证 thiserror 风格错误可 Display（bbrt-session TransitionError 的等价形态在
// 其自身测试中断言；这里只覆盖 protocol crate 的两个错误类型）
#[derive(Debug, thiserror::Error)]
#[error("非法状态迁移: {from:?} → {to:?}")]
enum TransitionProbe {
    Illegal {
        from: SessionState,
        to: SessionState,
    },
}

// ---------------------------------------------------------------------------
// D19 项目/日常双区协议增量：workspace 三 REQ + session.list + memory 作用域
// ---------------------------------------------------------------------------

#[test]
fn golden_d19_workspace_and_session_list_messages() {
    use bbrt_protocol::{SessionListItem, WorkspaceItem};

    let item = WorkspaceItem {
        id: "ws-1790000000-0".into(),
        path: "/Users/me/code/baobao-chat".into(),
        name: "baobao-chat".into(),
        is_repo: true,
        trusted: true,
        last_opened_at: 1_790_000_000_000,
        created_at: 1_780_000_000_000,
    };
    golden(
        &HostToRuntime::WorkspaceRegister {
            path: "/Users/me/code/baobao-chat".into(),
            name: None,
        },
        json!({"type":"workspace.register","path":"/Users/me/code/baobao-chat"}),
    );
    golden(
        &HostToRuntime::WorkspaceList,
        json!({"type":"workspace.list"}),
    );
    golden(
        &HostToRuntime::WorkspaceForget { id: "ws-1".into() },
        json!({"type":"workspace.forget","id":"ws-1"}),
    );
    golden(
        &HostToRuntime::SessionList {
            limit: Some(50),
            offset: None,
        },
        json!({"type":"session.list","limit":50}),
    );
    golden(
        &RuntimeToHost::WorkspaceRegistered { item: item.clone() },
        json!({
            "type":"workspace.registered",
            "item":{"id":"ws-1790000000-0","path":"/Users/me/code/baobao-chat","name":"baobao-chat",
                    "isRepo":true,"trusted":true,"lastOpenedAt":1790000000000i64,"createdAt":1780000000000i64}
        }),
    );
    golden(
        &RuntimeToHost::WorkspaceListed { items: vec![item] },
        json!({
            "type":"workspace.listed",
            "items":[{"id":"ws-1790000000-0","path":"/Users/me/code/baobao-chat","name":"baobao-chat",
                      "isRepo":true,"trusted":true,"lastOpenedAt":1790000000000i64,"createdAt":1780000000000i64}]
        }),
    );
    golden(
        &RuntimeToHost::WorkspaceForgot { ok: true },
        json!({"type":"workspace.forgot","ok":true}),
    );
    golden(
        &RuntimeToHost::SessionListed {
            items: vec![
                SessionListItem {
                    id: "sess-1".into(),
                    title: "会话 1".into(),
                    workspace: "/Users/me/code/baobao-chat".into(),
                    mode: "ask".into(),
                    form: "workbench".into(),
                    conv_id: None,
                    origin: None,
                    model_override: None,
                    status: "ended".into(),
                    created_at: 1_780_000_000_000,
                    updated_at: 1_790_000_000_000,
                    ended_at: Some(1_790_000_000_500),
                    summary: Some("收口".into()),
                },
                // embedded 行锁 form/convId 线格式（2026-12-01 贯通：左栏日常/任务
                // 二分权威源；convId 缺省=None 时整键省略由首行锁定）
                SessionListItem {
                    id: "sess-2".into(),
                    title: "与张三的对话".into(),
                    workspace: "".into(),
                    mode: "auto-edit".into(),
                    form: "embedded".into(),
                    conv_id: Some("1001".into()),
                    origin: None,
                    model_override: None,
                    status: "idle".into(),
                    created_at: 1_780_000_000_000,
                    updated_at: 1_790_000_000_000,
                    ended_at: None,
                    summary: None,
                },
            ],
        },
        json!({
            "type":"session.listed",
            "items":[{"id":"sess-1","title":"会话 1","workspace":"/Users/me/code/baobao-chat",
                      "mode":"ask","form":"workbench","status":"ended",
                      "createdAt":1780000000000i64,"updatedAt":1790000000000i64,
                      "endedAt":1790000000500i64,"summary":"收口"},
                     {"id":"sess-2","title":"与张三的对话","workspace":"",
                      "mode":"auto-edit","form":"embedded","convId":"1001","status":"idle",
                      "createdAt":1780000000000i64,"updatedAt":1790000000000i64}]
        }),
    );
}

#[test]
fn golden_session_cleanup_messages() {
    // 2026-12-28「会话清理」：占用统计 + 回收空闲页（线格式锁定）
    golden(
        &HostToRuntime::SessionStorage,
        json!({"type":"session.storage"}),
    );
    golden(&HostToRuntime::StoreVacuum, json!({"type":"store.vacuum"}));
    golden(
        &RuntimeToHost::SessionStorageResult {
            items: vec![bbrt_protocol::SessionStorageItem {
                id: "sess-1".into(),
                events: 12,
                bytes: 4_096,
            }],
        },
        json!({"type":"session.storage.result","items":[{"id":"sess-1","events":12,"bytes":4096}]}),
    );
    golden(
        &RuntimeToHost::StoreVacuumResult {
            before_bytes: 100,
            after_bytes: 40,
        },
        json!({"type":"store.vacuum.result","beforeBytes":100,"afterBytes":40}),
    );
}

#[test]
fn golden_session_history_messages() {
    // 2026-11-11 会话历史：工作台打开会话加载聊天记录（直读 WAL，跨端同会话）
    use bbrt_protocol::HistoryItem;

    golden(
        &HostToRuntime::SessionHistory {
            session_id: "sess-1".into(),
        },
        json!({"type":"session.history","sessionId":"sess-1"}),
    );
    golden(
        &RuntimeToHost::SessionHistoryResult {
            session_id: "sess-1".into(),
            items: vec![
                HistoryItem::User {
                    text: "修复登录超时".into(),
                    ts: Some(1_000),
                    turn_done_at: Some(8_000),
                    attachments: vec![],
                    llm_calls: None,
                    steer: None,
            source: None,
                },
                HistoryItem::Reasoning {
                    text: "先看超时阈值再查连接池".into(),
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
                    text: "已修复".into(),
                },
                HistoryItem::Error {
                    code: 8011,
                    message: "连不上模型服务（连接超时）".into(),
                    fatal: false,
                    turn: None,
                    detail: None,
                },
            ],
            last_usage: None,
            session_usage: None,
        },
        json!({
            "type":"session.history.result",
            "sessionId":"sess-1",
            "items":[
                {"kind":"user","text":"修复登录超时","ts":1000,"turnDoneAt":8000},
                {"kind":"reasoning","text":"先看超时阈值再查连接池"},
                {"kind":"tool","callId":"c1","tool":"read_file","ok":true,"summary":"42 行"},
                {"kind":"assistant","text":"已修复"},
                {"kind":"error","code":8011,"message":"连不上模型服务（连接超时）","fatal":false}
            ]
        }),
    );
    // 旧 WAL 降级行：tool 无 ok/summary（Option 缺席不序列化）
    golden(
        &HistoryItem::Tool {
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
        json!({"kind":"tool","callId":"c9","tool":"bash"}),
    );
    // 2026-12-02 用户中断回放条目（turn.end interrupted 旗投影；文案在前端单源）
    golden(
        &HistoryItem::TurnInterrupted,
        json!({"kind":"turnInterrupted"}),
    );
    // 2026-12-03 压缩完成回放条目（compaction.done 行投影；文案在前端单源）
    golden(
        &HistoryItem::Compaction {
            freed_tokens: 12_300,
            degraded: false,
            mode: None,
            kept_rounds: None,
            summary: None,
            degraded_reason: None,
        },
        json!({"kind":"compaction","freedTokens":12300,"degraded":false}),
    );
    // 2026-12-06 压缩重做：方式/尾部轮数/摘要正文随行（旧行三者皆无 → 字段不出现）
    golden(
        &HistoryItem::Compaction {
            freed_tokens: 42_000,
            degraded: false,
            mode: Some(CompactionMode::Summarize),
            kept_rounds: Some(36),
            summary: Some("## User Request and Intent\n改日志".into()),
            degraded_reason: None,
        },
        json!({"kind":"compaction","freedTokens":42000,"degraded":false,"mode":"summarize","keptRounds":36,"summary":"## User Request and Intent\n改日志"}),
    );
    // 摘要失败退化：degraded 与原因随行（2026-12-06）
    golden(
        &HistoryItem::Compaction {
            freed_tokens: 9_000,
            degraded: true,
            mode: Some(CompactionMode::Summarize),
            kept_rounds: Some(6),
            summary: Some("## User Request and Intent\n（摘要器失败，确定性交接）".into()),
            degraded_reason: Some("额度或余额不足（HTTP 402）".into()),
        },
        json!({"kind":"compaction","freedTokens":9000,"degraded":true,"mode":"summarize","keptRounds":6,"summary":"## User Request and Intent\n（摘要器失败，确定性交接）","degradedReason":"额度或余额不足（HTTP 402）"}),
    );
}

#[test]
fn golden_session_rollback() {
    // 2026-12-03 消息回退（工作台消息编辑重发）：删第 user_index 条用户消息及其后全部
    golden(
        &HostToRuntime::SessionRollback {
            session_id: "sess-1".into(),
            user_index: 2,
            expect_text: "修复登录超时 bug".into(),
        },
        json!({"type":"session.rollback","sessionId":"sess-1","userIndex":2,
               "expectText":"修复登录超时 bug"}),
    );
    golden(
        &RuntimeToHost::SessionRollbackResult {
            session_id: "sess-1".into(),
            last_usage: None,
            session_usage: None,
        },
        json!({"type":"session.rollback.result","sessionId":"sess-1"}),
    );
    // 2026-12-03 增：回执带回退后剩余用量（前端覆盖本地用量表，防被删回合残留失真）
    golden(
        &RuntimeToHost::SessionRollbackResult {
            session_id: "sess-1".into(),
            last_usage: Some(Usage {
                in_tokens: 800,
                out_tokens: 50,
                cached_tokens: None,
                model: Some("glm-b".into()),
            }),
            session_usage: Some(UsageTotals {
                in_tokens: 2100,
                cached_tokens: 900,
                cached_in_tokens: 1200,
                calls: 4,
                cached_calls: 1,
                model: Some("glm-b".into()),
            }),
        },
        json!({"type":"session.rollback.result","sessionId":"sess-1",
               "lastUsage":{"in":800,"out":50,"model":"glm-b"},
               "sessionUsage":{"in":2100,"cached":900,"cachedIn":1200,"calls":4,"cachedCalls":1,"model":"glm-b"}}),
    );
}

#[test]
fn golden_user_message_thinking_levels() {
    // 2026-11-11 思考三档轮级契约：low/medium/high；缺省缺席=medium 兼容旧口径
    golden(
        &HostToRuntime::UserMessage {
            session_id: "sess-1".into(),
            text: "深挖这个问题".into(),
            attachments: vec![],
            slash: None,
            thinking: Some(ThinkingLevel::High),
            source: None,
            bg: None,
        },
        json!({"type":"user.message","sessionId":"sess-1","text":"深挖这个问题",
               "attachments":[],"thinking":"high"}),
    );
    golden(
        &HostToRuntime::UserMessage {
            session_id: "sess-1".into(),
            text: "快速回答".into(),
            attachments: vec![],
            slash: None,
            thinking: Some(ThinkingLevel::Low),
            source: None,
            bg: None,
        },
        json!({"type":"user.message","sessionId":"sess-1","text":"快速回答",
               "attachments":[],"thinking":"low"}),
    );
    // 旧格式（无 thinking 字段）反序列化 → None
    let m: HostToRuntime = serde_json::from_str(
        r#"{"type":"user.message","sessionId":"s","text":"t","attachments":[]}"#,
    )
    .unwrap();
    assert!(matches!(
        m,
        HostToRuntime::UserMessage { thinking: None, .. }
    ));
}

/// D56 消息来源契约：source=external 序列化为 snake_case；缺省不写字段（旧宿主零负担）；
/// 旧消息（无 source）反序列化为 None=用户输入
#[test]
fn golden_user_message_source() {
    golden(
        &HostToRuntime::UserMessage {
            session_id: "sess-1".into(),
            text: "分析这条评论".into(),
            attachments: vec![],
            slash: None,
            thinking: None,
            source: Some(MessageSource::External),
            bg: None,
        },
        json!({"type":"user.message","sessionId":"sess-1","text":"分析这条评论",
               "attachments":[],"source":"external"}),
    );
    let m: HostToRuntime = serde_json::from_str(
        r#"{"type":"user.message","sessionId":"s","text":"t","attachments":[],"source":"external"}"#,
    )
    .unwrap();
    assert!(matches!(
        m,
        HostToRuntime::UserMessage {
            source: Some(MessageSource::External),
            ..
        }
    ));
    let m: HostToRuntime = serde_json::from_str(
        r#"{"type":"user.message","sessionId":"s","text":"t","attachments":[]}"#,
    )
    .unwrap();
    assert!(matches!(m, HostToRuntime::UserMessage { source: None, .. }));
}

/// 2026-11-26 附件契约：本机路径引用（不内联字节），camelCase，普通文件 mime 省略
fn sample_attachment(kind: AttachmentKind) -> Attachment {
    Attachment {
        path: "/Users/u/Desktop/截图.png".into(),
        kind,
        name: "截图.png".into(),
        size: 2_048,
        mime: (kind == AttachmentKind::Image).then(|| "image/png".to_string()),
    }
}

#[test]
fn golden_user_message_attachments() {
    golden(
        &HostToRuntime::UserMessage {
            session_id: "sess-1".into(),
            text: "帮我看这张图".into(),
            attachments: vec![sample_attachment(AttachmentKind::Image)],
            slash: None,
            thinking: None,
            source: None,
            bg: None,
        },
        json!({"type":"user.message","sessionId":"sess-1","text":"帮我看这张图",
               "attachments":[{"path":"/Users/u/Desktop/截图.png","kind":"image","name":"截图.png",
                               "size":2048,"mime":"image/png"}]}),
    );
    // 普通文件：mime 缺席不序列化
    golden(
        &sample_attachment(AttachmentKind::File),
        json!({"path":"/Users/u/Desktop/截图.png","kind":"file","name":"截图.png","size":2048}),
    );
    // 只带附件不带文字：text 允许空串（前端「仅附件发送」）
    golden(
        &HostToRuntime::UserMessage {
            session_id: "sess-1".into(),
            text: String::new(),
            attachments: vec![sample_attachment(AttachmentKind::File)],
            slash: None,
            thinking: None,
            source: None,
            bg: None,
        },
        json!({"type":"user.message","sessionId":"sess-1","text":"",
               "attachments":[{"path":"/Users/u/Desktop/截图.png","kind":"file","name":"截图.png",
                               "size":2048}]}),
    );
    // 附件字段整体缺席（更老的宿主）→ 空数组
    let m: HostToRuntime =
        serde_json::from_str(r#"{"type":"user.message","sessionId":"s","text":"t"}"#).unwrap();
    assert!(matches!(
        m,
        HostToRuntime::UserMessage { attachments, .. } if attachments.is_empty()
    ));
}

#[test]
fn golden_history_user_attachments() {
    // 带附件：空时不序列化（上方黄金 `"kind":"user","text":...` 不含 attachments 即证）
    golden(
        &HistoryItem::User {
            text: "帮我看这张图".into(),
            ts: Some(1_000),
            turn_done_at: Some(8_000),
            attachments: vec![sample_attachment(AttachmentKind::Image)],
            llm_calls: None,
            steer: None,
            source: None,
        },
        json!({"kind":"user","text":"帮我看这张图","ts":1000,"turnDoneAt":8000,
               "attachments":[{"path":"/Users/u/Desktop/截图.png","kind":"image","name":"截图.png",
                               "size":2048,"mime":"image/png"}]}),
    );
    // 本回合 LLM 调用数（2026-12-02）：wire 名 llmCalls（变体级 camelCase 传导到字段——
    // 字面量金样锁定，前端只认这个名字）；None 不出键（上方黄金不含即证），0 照常出
    golden(
        &HistoryItem::User {
            text: "17 次调用".into(),
            ts: Some(1_000),
            turn_done_at: Some(8_000),
            attachments: vec![],
            llm_calls: Some(17),
            steer: None,
            source: None,
        },
        json!({"kind":"user","text":"17 次调用","ts":1000,"turnDoneAt":8000,"llmCalls":17}),
    );
    let it: HistoryItem =
        serde_json::from_str(r#"{"kind":"user","text":"旧消息","ts":1000,"turnDoneAt":8000}"#)
            .unwrap();
    // 旧行/旧 RT：无 llmCalls 键 → None（前端回退 stages 推算）
    assert!(matches!(
        &it,
        HistoryItem::User {
            llm_calls: None,
            source: None,
            ..
        }
    ));
    // 旧 WAL 行（无 attachments 字段）→ 空
    assert!(matches!(
        it,
        HistoryItem::User { attachments, .. } if attachments.is_empty()
    ));
}

#[test]
fn golden_session_title_and_interrupt() {
    // 2026-11-11：session.start 带 title / session.rename / session.interrupt 双向契约
    golden(
        &HostToRuntime::SessionStart {
            session_id: "sess-1".into(),
            workspace: String::new(),
            mode: PermissionMode::Ask,
            model: None,
            skills: vec![],
            history_ref: None,
            title: Some("与张三的对话".into()),
            unattended: false,
            origin: None,
            conv_id: None,
            conv_type: None,
            display_name: None,
        },
        json!({
            "type":"session.start","sessionId":"sess-1","workspace":"","mode":"ask",
            "skills":[],"title":"与张三的对话"
        }),
    );
    golden(
        &HostToRuntime::SessionInterrupt {
            session_id: "sess-1".into(),
        },
        json!({"type":"session.interrupt","sessionId":"sess-1"}),
    );
    golden(
        &HostToRuntime::SessionSetMode {
            session_id: "sess-1".into(),
            mode: PermissionMode::FullAuto,
        },
        json!({"type":"session.set_mode","sessionId":"sess-1","mode":"full-auto"}),
    );
    golden(
        &HostToRuntime::SessionRename {
            session_id: "sess-1".into(),
            title: "修复登录超时".into(),
        },
        json!({"type":"session.rename","sessionId":"sess-1","title":"修复登录超时"}),
    );
    golden(
        &RuntimeToHost::SessionInterrupted {
            session_id: "sess-1".into(),
        },
        json!({"type":"session.interrupted","sessionId":"sess-1"}),
    );
    golden(
        &RuntimeToHost::SessionRenamed {
            session_id: "sess-1".into(),
            title: "修复登录超时".into(),
        },
        json!({"type":"session.renamed","sessionId":"sess-1","title":"修复登录超时"}),
    );
}

#[test]
fn golden_d19_memory_scope_fields() {
    // memory.list 带 scope=project + workspacePath；条目带 scope/workspaceName
    golden(
        &HostToRuntime::MemoryList {
            limit: None,
            scope: Some(MemoryScope::Project),
            workspace_path: Some("/Users/me/code/baobao-chat".into()),
        },
        json!({"type":"memory.list","scope":"project","workspacePath":"/Users/me/code/baobao-chat"}),
    );
    golden(
        &HostToRuntime::MemoryDelete {
            scope: Some(MemoryScope::Project),
            workspace_path: Some("/Users/me/code/baobao-chat".into()),
            name: "端口-8090".into(),
        },
        json!({"type":"memory.delete","scope":"project","workspacePath":"/Users/me/code/baobao-chat","name":"端口-8090"}),
    );
    // memory.saved 项目作用域
    golden(
        &RuntimeToHost::MemorySaved {
            session_id: "sess-1".into(),
            name: "端口-8090".into(),
            title: "端口 8090 约定".into(),
            memory_type: "project".into(),
            updated: false,
            scope: Some(MemoryScope::Project),
            workspace_name: Some("baobao-work-72ab07a9e501bc35".into()),
        },
        json!({
            "type":"memory.saved","sessionId":"sess-1","name":"端口-8090",
            "title":"端口 8090 约定","memoryType":"project","updated":false,
            "scope":"project","workspaceName":"baobao-work-72ab07a9e501bc35"
        }),
    );
}

// ---------------------------------------------------------------------------
// MCP 装配 wire 对家契约（壳侧 agent_bridge 手拼 JSON 的真实形状；
// 2026-11-26 真机破案回归：Http 变体字段漏 rename_all 致 `baseUrl`
// 永久 9001 解析失败——corp 恒在 servers 首位，每次 mcp.config 全军覆没）
// ---------------------------------------------------------------------------

#[test]
fn golden_mcp_config_accepts_host_camelcase_wire() {
    let raw = json!({
        "type": "mcp.config",
        "servers": [
            {
                "name": "corp",
                "transport": { "kind": "http", "baseUrl": "http://gw:30808/mcp/corp",
                    "auth": { "type": "obo", "audience": "bbc-corp", "scope": [] } },
                "meta": { "source": "corp" }
            },
            {
                "name": "phebs",
                "transport": { "kind": "stdio", "command": "node",
                    "args": ["/eco/plugins/xiaohailing_plugin_phebs/0.1.0/server.mjs"],
                    "env": { "PHEBS_URL": "http://phebs" } },
                "meta": { "source": "plugin", "pluginId": "xiaohailing_plugin_phebs",
                    "pluginName": "phebs", "version": "0.1.0" }
            }
        ]
    });
    let parsed: HostToRuntime =
        serde_json::from_value(raw).expect("宿主 camelCase wire 必须可解析");
    match parsed {
        HostToRuntime::McpConfig { servers } => {
            assert_eq!(servers.len(), 2);
            assert_eq!(servers[0].name, "corp");
            match &servers[0].transport {
                McpTransportWire::Http { base_url, auth, .. } => {
                    assert_eq!(base_url, "http://gw:30808/mcp/corp");
                    assert!(auth.is_some());
                }
                other => panic!("corp 应为 http 形态: {other:?}"),
            }
            assert_eq!(servers[1].name, "phebs");
            assert!(matches!(
                &servers[1].transport,
                McpTransportWire::Stdio { .. }
            ));
            assert_eq!(
                servers[1].meta.as_ref().unwrap().plugin_id.as_deref(),
                Some("xiaohailing_plugin_phebs")
            );
        }
        other => panic!("应为 mcp.config: {other:?}"),
    }

    // 线路契约 camel：序列化端同形出 baseUrl（headers/auth 恒在无 skip）
    let wire = McpServerWire {
        name: "corp".into(),
        transport: McpTransportWire::Http {
            base_url: "http://gw/mcp/corp".into(),
            headers: Default::default(),
            auth: None,
        },
        meta: None,
    };
    assert_eq!(
        serde_json::to_value(&wire).unwrap(),
        json!({"name":"corp","transport":{"kind":"http","baseUrl":"http://gw/mcp/corp","headers":{},"auth":null}}),
    );

    // mcp.test REQ：壳侧固定 {"server": wire} 包装（mcp_commands.rs）
    let test_req = json!({"type":"mcp.test","server":{"name":"phebs","transport":{"kind":"http","baseUrl":"http://phebs/api/mcp"}}});
    let parsed: HostToRuntime = serde_json::from_value(test_req).expect("mcp.test 包装必须可解析");
    assert!(matches!(parsed, HostToRuntime::McpTest { .. }));
}

/// model.context_window 线格式锁定（2026-12-05）：壳侧是手拼 JSON
/// （agent_commands.rs：sessionId/model/contextWindow/source），键名须与枚举
/// 的 camelCase 逐字对上——带下划线的键在 serde 侧不折叠，拼错=整段静默丢弃
#[test]
fn golden_model_context_window() {
    let msg = HostToRuntime::ModelContextWindow {
        session_id: "s1".into(),
        model: "glm-5.4".into(),
        context_window: 1_048_576,
        source: ContextWindowSource::Upstream,
    };
    golden(
        &msg,
        json!({"type":"model.context_window","sessionId":"s1","model":"glm-5.4","contextWindow":1048576,"source":"upstream"}),
    );
    let parsed: HostToRuntime = serde_json::from_value(json!({
        "type":"model.context_window","sessionId":"s1","model":"glm-5.4","contextWindow":1048576,"source":"ref"
    }))
    .expect("壳侧手拼形态必须可解析");
    assert_eq!(
        parsed,
        HostToRuntime::ModelContextWindow {
            session_id: "s1".into(),
            model: "glm-5.4".into(),
            context_window: 1_048_576,
            source: ContextWindowSource::Ref,
        }
    );
}

/// 2026-12-06 模型直连：供应商清单下发。键名逐字锁定——壳手拼的 JSON 必须按
/// 这里的 camelCase 对上（带下划线的键在 serde 侧不折叠，拼错=整段静默丢弃；
/// D26 的 mcp.config 恒 9001 就是这么来的）
#[test]
fn golden_model_providers() {
    let msg = HostToRuntime::ModelProviders {
        providers: vec![
            ModelProviderWire {
                id: "3f1c9a2e".into(),
                name: "智谱".into(),
                base_url: "https://open.bigmodel.cn/api/paas/v4".into(),
                api_key: "sk-zhipu-test-000000".into(),
                models: vec![
                    ModelProviderModelWire {
                        id: "glm-5.4".into(),
                        label: Some("GLM-5.4".into()),
                    },
                    ModelProviderModelWire {
                        id: "glm-4.7".into(),
                        label: None,
                    },
                ],
                // 用户声明的接口习惯（2026-12-07 供应商适配层）
                profile: "zhipu".into(),
            },
            // 本地推理服务：无密钥、手填模型清单可为空；没声明接口习惯 = 按地址
            // 识别（键不出现）
            ModelProviderWire {
                id: "local-1".into(),
                name: "本地".into(),
                base_url: "http://127.0.0.1:11434/v1".into(),
                api_key: String::new(),
                models: vec![],
                profile: String::new(),
            },
        ],
        default_model: Some("p:3f1c9a2e:glm-5.4".into()),
    };
    golden(
        &msg,
        json!({
            "type":"model.providers",
            "providers":[
                {"id":"3f1c9a2e","name":"智谱","baseUrl":"https://open.bigmodel.cn/api/paas/v4",
                 "apiKey":"sk-zhipu-test-000000","profile":"zhipu",
                 "models":[{"id":"glm-5.4","label":"GLM-5.4"},{"id":"glm-4.7"}]},
                {"id":"local-1","name":"本地","baseUrl":"http://127.0.0.1:11434/v1",
                 "apiKey":"","models":[]}
            ],
            "defaultModel":"p:3f1c9a2e:glm-5.4"
        }),
    );
    // 壳侧手拼形态（snake_case 键名是常见笔误）必须可解析并落对字段
    let parsed: HostToRuntime = serde_json::from_value(json!({
        "type":"model.providers",
        "providers":[{"id":"a1","name":"n","baseUrl":"http://h/v1","apiKey":"k","profile":"qwen",
                      "models":[{"id":"m","label":"M"}]}],
        "defaultModel":"p:a1:m"
    }))
    .expect("壳侧手拼形态必须可解析");
    assert_eq!(
        parsed,
        HostToRuntime::ModelProviders {
            providers: vec![ModelProviderWire {
                id: "a1".into(),
                name: "n".into(),
                base_url: "http://h/v1".into(),
                api_key: "k".into(),
                models: vec![ModelProviderModelWire {
                    id: "m".into(),
                    label: Some("M".into()),
                }],
                profile: "qwen".into(),
            }],
            default_model: Some("p:a1:m".into()),
        }
    );
    // 未配置任何供应商（清空）：providers/defaultModel 都可缺省
    let empty: HostToRuntime = serde_json::from_value(json!({"type":"model.providers"})).unwrap();
    assert_eq!(
        empty,
        HostToRuntime::ModelProviders {
            providers: vec![],
            default_model: None,
        }
    );
    roundtrip(&msg);
}

#[test]
fn golden_model_probe_and_result() {
    golden(
        &HostToRuntime::ModelProbe {
            base_url: "https://api.deepseek.com/v1".into(),
            api_key: "sk-ds".into(),
            profile: "deepseek".into(),
        },
        json!({"type":"model.probe","baseUrl":"https://api.deepseek.com/v1","apiKey":"sk-ds",
               "profile":"deepseek"}),
    );
    // 没声明接口习惯：键不出现（旧壳的形态）
    golden(
        &HostToRuntime::ModelProbe {
            base_url: "https://api.deepseek.com/v1".into(),
            api_key: "sk-ds".into(),
            profile: String::new(),
        },
        json!({"type":"model.probe","baseUrl":"https://api.deepseek.com/v1","apiKey":"sk-ds"}),
    );
    // 四种结果的线路形态
    let ok = RuntimeToHost::ModelProbeResult {
        status: ProbeStatus::Ok,
        elapsed_ms: 412,
        model_count: Some(3),

        models: vec!["glm-5.4".into(), "glm-4.7".into()],
        error: None,
        suggested_base_url: None,
        // 回执带解析出的接口习惯：用户没声明时是按地址识别的结果
        profile: "deepseek".into(),
    };
    golden(
        &ok,
        json!({"type":"model.probe.result","status":"ok","elapsedMs":412,"modelCount":3,
               "models":["glm-5.4","glm-4.7"],"profile":"deepseek"}),
    );
    let rejected = RuntimeToHost::ModelProbeResult {
        status: ProbeStatus::Rejected,
        elapsed_ms: 380,
        model_count: None,

        models: vec![],
        error: Some(ProbeError {
            reason: "auth".into(),
            message: "密钥无效或无权限（HTTP 401）：无效的令牌".into(),
        }),
        suggested_base_url: None,
        profile: String::new(),
    };
    golden(
        &rejected,
        json!({"type":"model.probe.result","status":"rejected","elapsedMs":380,
               "error":{"reason":"auth","message":"密钥无效或无权限（HTTP 401）：无效的令牌"}}),
    );
    let bad_endpoint = RuntimeToHost::ModelProbeResult {
        status: ProbeStatus::BadEndpoint,
        elapsed_ms: 90,
        model_count: None,

        models: vec![],
        error: Some(ProbeError {
            reason: "bad_endpoint".into(),
            message: "接口地址不对（HTTP 404）：404 page not found".into(),
        }),
        suggested_base_url: Some("https://api.deepseek.com/v1".into()),
        profile: String::new(),
    };
    golden(
        &bad_endpoint,
        json!({"type":"model.probe.result","status":"bad_endpoint","elapsedMs":90,
               "error":{"reason":"bad_endpoint","message":"接口地址不对（HTTP 404）：404 page not found"},
               "suggestedBaseUrl":"https://api.deepseek.com/v1"}),
    );
    let unverifiable = RuntimeToHost::ModelProbeResult {
        status: ProbeStatus::Unverifiable,
        elapsed_ms: 30_004,
        model_count: None,

        models: vec![],
        error: Some(ProbeError {
            reason: "connect_failed".into(),
            message: "连不上模型服务（连接超时）".into(),
        }),
        suggested_base_url: None,
        profile: String::new(),
    };
    golden(
        &unverifiable,
        json!({"type":"model.probe.result","status":"unverifiable","elapsedMs":30004,
               "error":{"reason":"connect_failed","message":"连不上模型服务（连接超时）"}}),
    );
    for msg in [&ok, &rejected, &bad_endpoint, &unverifiable] {
        roundtrip(msg);
    }
}

/// 模型调用失败的结构化详情：错误事件与历史条目同载荷；没有详情的旧消息/旧 WAL 行
/// 照常解析（向后兼容）。
#[test]
fn golden_error_with_model_detail() {
    let detail = ErrorDetail {
        reason: "auth".into(),
        http_status: Some(401),
        upstream_code: "1002".into(),
        upstream_message: "无效的令牌".into(),
        provider_id: Some("3f1c9a2e".into()),
        provider: Some("智谱".into()),
        model: Some("glm-5.4".into()),
        host: Some("open.bigmodel.cn".into()),
        retryable: false,
        attempts: 0,
        param: None,
    };
    let evt = RuntimeToHost::Error {
        code: 8011,
        message: "密钥无效或无权限（HTTP 401）：无效的令牌".into(),
        fatal: false,
        session_id: Some("sess-1".into()),
        turn: Some(TurnEndInfo {
            reason: "gateway_rejected".into(),
            steps: 2,
            attempts: 0,
            resumable: false,
            stop_hook_blocks: None,
        }),
        detail: Some(detail.clone()),
    };
    let wire = json!({
        "type":"error","code":8011,
        "message":"密钥无效或无权限（HTTP 401）：无效的令牌",
        "fatal":false,"sessionId":"sess-1",
        "turn":{"reason":"gateway_rejected","steps":2,"attempts":0,"resumable":false},
        "detail":{"reason":"auth","httpStatus":401,"upstreamCode":"1002",
                  "upstreamMessage":"无效的令牌","providerId":"3f1c9a2e","provider":"智谱",
                  "model":"glm-5.4","host":"open.bigmodel.cn","retryable":false,"attempts":0}
    });
    golden(&evt, wire.clone());
    // 解析回去等价（直播与重开回放同源）
    let back: RuntimeToHost = serde_json::from_value(wire).unwrap();
    assert_eq!(back, evt);
    roundtrip(&evt);

    // 历史条目同载荷（turn.error WAL 行投影）
    let item = HistoryItem::Error {
        code: 8013,
        message: "尚未配置模型供应商".into(),
        fatal: false,
        turn: None,
        detail: Some(ErrorDetail {
            reason: "not_configured".into(),
            http_status: None,
            upstream_code: String::new(),
            upstream_message: "尚未配置模型供应商".into(),
            provider_id: None,
            provider: None,
            model: None,
            host: None,
            retryable: false,
            attempts: 0,
            param: None,
        }),
    };
    golden(
        &item,
        json!({"kind":"error","code":8013,"message":"尚未配置模型供应商","fatal":false,
               "detail":{"reason":"not_configured","upstreamMessage":"尚未配置模型供应商",
                         "retryable":false,"attempts":0}}),
    );
    roundtrip(&item);

    // 旧 WAL 行 / 旧运行时的错误不带 detail：照常解析为 None
    let legacy: HistoryItem = serde_json::from_value(json!({
        "kind":"error","code":8011,"message":"模型不可用","fatal":false
    }))
    .unwrap();
    assert_eq!(
        legacy,
        HistoryItem::Error {
            code: 8011,
            message: "模型不可用".into(),
            fatal: false,
            turn: None,
            detail: None,
        }
    );
}

#[test]
fn golden_hook_event_and_history_item() {
    // hook.event 直播通知（D50）
    let v = json!({
        "type": "hook.event",
        "sessionId": "sess-1",
        "event": "PreToolUse",
        "hookId": "user#PreToolUse[0].hooks[0]",
        "source": "user",
        "phase": "finished",
        "decision": "deny",
        "exit": 2,
        "durationMs": 84,
        "timedOut": false,
        "message": "禁 push --force"
    });
    let evt: RuntimeToHost = serde_json::from_value(v.clone()).expect("HookEvent 反序列化");
    match &evt {
        RuntimeToHost::HookEvent {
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
        } => {
            assert_eq!(session_id, "sess-1");
            assert_eq!(event, "PreToolUse");
            assert_eq!(hook_id, "user#PreToolUse[0].hooks[0]");
            assert_eq!(source, "user");
            assert_eq!(phase, "finished");
            assert_eq!(decision.as_deref(), Some("deny"));
            assert_eq!(*exit, Some(2));
            assert_eq!(*duration_ms, Some(84));
            assert!(!timed_out);
            assert_eq!(message.as_deref(), Some("禁 push --force"));
        }
        other => panic!("应反序列化为 HookEvent，实际 {other:?}"),
    }
    let back = serde_json::to_value(&evt).unwrap();
    assert_eq!(back, v, "roundtrip 逐字段一致");
}

#[test]
fn golden_hook_history_item() {
    let v = json!({
        "kind": "hook",
        "event": "Stop",
        "hookId": "plugin:codelog@1.0.0#Stop[0].hooks[0]",
        "source": "plugin:codelog@1.0.0",
        "decision": "block",
        "durationMs": 120,
        "summary": "先跑 cargo test"
    });
    let item: HistoryItem = serde_json::from_value(v.clone()).expect("Hook 反序列化");
    match &item {
        HistoryItem::Hook {
            event,
            hook_id,
            decision,
            summary,
            ..
        } => {
            assert_eq!(event, "Stop");
            assert_eq!(hook_id, "plugin:codelog@1.0.0#Stop[0].hooks[0]");
            assert_eq!(decision.as_deref(), Some("block"));
            assert_eq!(summary.as_deref(), Some("先跑 cargo test"));
        }
        other => panic!("应反序列化为 Hook，实际 {other:?}"),
    }
    let back = serde_json::to_value(&item).unwrap();
    assert_eq!(back, v, "roundtrip 逐字段一致");
    // 旧行兼容：无 decision/summary 字段可缺省
    let old = json!({"kind": "hook", "event": "Stop", "hookId": "h", "source": "user"});
    let item: HistoryItem = serde_json::from_value(old).expect("旧行缺省字段");
    assert!(matches!(item, HistoryItem::Hook { decision: None, .. }));
}

#[test]
fn tools_reload_reason_hook_variant() {
    let v = json!({"sessionId":"s","reason":"hook"});
    let m: HostToRuntime = serde_json::from_value(json!({
        "type": "tools.reload", "sessionId": "s", "reason": "hook"
    }))
    .expect("ToolsReloadReason::Hook 反序列化");
    assert!(matches!(
        m,
        HostToRuntime::ToolsReload {
            reason: ToolsReloadReason::Hook,
            ..
        }
    ));
    let _ = v;
}
