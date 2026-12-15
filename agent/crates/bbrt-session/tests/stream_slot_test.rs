//! 流收集槽位语义（2026-12-02 并行 tool_call 错配修复）的端到端用例
//! （bbrt-session 侧）。
//!
//! 背景：D11 起实时收集是「ToolCallBegin 按到达顺序 push + ToolCallDelta 按
//! index 取条目」——两规则不对称：上游 Begin 不按 index 序到达时参数写错
//! 条目；Delta 抢在 Begin 前到达时分片被静默丢弃（残缺 JSON → 「参数不是
//! 合法 JSON / missing query」）。单调用（index 恒 0）两写法等价，并行批次
//! 才有分歧。修复对齐 merge_stream_events 落历史路径的槽位语义。
//!
//! 插件断连主动通知（[Plugin status] 每轮注入）2026-12-03 已整段退役：断连
//! 感知走调用时 8002 点名报错（用例见 bbrt-tools pipeline.rs plugin_status_tests）。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bbrt_aigw::{ChatClient, ChatMessage, ChatRequest, FinishReason, StreamEvent, ToolSpec, Usage};
use bbrt_context::BudgetConfig;
use bbrt_sec::gate::PermissionMode;
use bbrt_sec::memory::GrantScope;

use bbrt_session::events::{SessionEvent, SessionSink};
use bbrt_session::executor::{CheckOutcome, ToolExecutor, ToolInvocation, ToolOutcome};
use bbrt_session::loop_runner::{LoopDeps, NoopEventLog, SessionRunner};

/// 收集 sink（事件仅供排障断言兜底）
#[derive(Default)]
struct CollectSink(Mutex<Vec<SessionEvent>>);
impl SessionSink for CollectSink {
    fn emit(&self, evt: SessionEvent) {
        self.0.lock().unwrap().push(evt);
    }
}

/// 剧本模型：第 0 轮发「乱序 Begin + 交错 Delta」的并行双调用流，其余轮纯文本
/// 收尾。请求消息序列存档
struct SlotModel {
    calls: AtomicUsize,
    seen_requests: Mutex<Vec<Vec<ChatMessage>>>,
}
impl ChatClient for SlotModel {
    fn chat(
        &self,
        req: &ChatRequest,
    ) -> Result<
        Box<dyn Iterator<Item = Result<StreamEvent, bbrt_aigw::AigwError>> + Send>,
        bbrt_aigw::AigwError,
    > {
        self.seen_requests
            .lock()
            .unwrap()
            .push(req.messages.clone());
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        let events: Vec<Result<StreamEvent, bbrt_aigw::AigwError>> = if n == 0 {
            // 缺陷现场复刻：index=1 的 Begin 先于 index=0 到达（上游不保证首帧
            // 按 index 序）；两调用的 Delta 交错。旧写法下 vec[0]=call-b，Delta
            // index=0 会把 grep 的参数挂到 read_file 上
            vec![
                Ok(StreamEvent::TextDelta {
                    text: "并行查两个。".into(),
                }),
                Ok(StreamEvent::ToolCallBegin {
                    index: 1,
                    id: "call-b".into(),
                    name: "read_file".into(),
                }),
                Ok(StreamEvent::ToolCallBegin {
                    index: 0,
                    id: "call-a".into(),
                    name: "grep_files".into(),
                }),
                Ok(StreamEvent::ToolCallDelta {
                    index: 0,
                    args_delta: "{\"pattern\":\"alpha\"}".into(),
                }),
                Ok(StreamEvent::ToolCallDelta {
                    index: 1,
                    args_delta: "{\"path\":\"b.txt\"}".into(),
                }),
                Ok(StreamEvent::Done {
                    finish: FinishReason::ToolCalls,
                    usage: Usage {
                        prompt_tokens: 100,
                        completion_tokens: 20,
                        cached_tokens: None,
                    },
                    model: None,
                }),
            ]
        } else {
            vec![
                Ok(StreamEvent::TextDelta {
                    text: "完成。".into(),
                }),
                Ok(StreamEvent::Done {
                    finish: FinishReason::Stop,
                    usage: Usage {
                        prompt_tokens: 120,
                        completion_tokens: 8,
                        cached_tokens: None,
                    },
                    model: None,
                }),
            ]
        };
        Ok(Box::new(events.into_iter()))
    }
}

/// 孤儿流模型：第 0 轮只有 Delta 无 Begin（上游异常流形态）
struct OrphanModel {
    calls: AtomicUsize,
}
impl ChatClient for OrphanModel {
    fn chat(
        &self,
        _req: &ChatRequest,
    ) -> Result<
        Box<dyn Iterator<Item = Result<StreamEvent, bbrt_aigw::AigwError>> + Send>,
        bbrt_aigw::AigwError,
    > {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        let events: Vec<Result<StreamEvent, bbrt_aigw::AigwError>> = if n == 0 {
            vec![
                Ok(StreamEvent::ToolCallDelta {
                    index: 0,
                    args_delta: "{\"x\":1}".into(),
                }),
                Ok(StreamEvent::Done {
                    finish: FinishReason::ToolCalls,
                    usage: Usage {
                        prompt_tokens: 50,
                        completion_tokens: 5,
                        cached_tokens: None,
                    },
                    model: None,
                }),
            ]
        } else {
            vec![
                Ok(StreamEvent::TextDelta {
                    text: "完成。".into(),
                }),
                Ok(StreamEvent::Done {
                    finish: FinishReason::Stop,
                    usage: Usage {
                        prompt_tokens: 60,
                        completion_tokens: 5,
                        cached_tokens: None,
                    },
                    model: None,
                }),
            ]
        };
        Ok(Box::new(events.into_iter()))
    }
}

/// 工具执行记录（name, args_json）
struct RecordingTools {
    executed: Mutex<Vec<(String, String)>>,
}
impl ToolExecutor for RecordingTools {
    fn check(&self, _mode: PermissionMode, _call: &ToolInvocation) -> CheckOutcome {
        CheckOutcome::Allow {
            source: "matrix".into(),
        }
    }
    fn execute(&self, _mode: PermissionMode, call: &ToolInvocation) -> ToolOutcome {
        self.executed
            .lock()
            .unwrap()
            .push((call.name.clone(), call.args_json.clone()));
        ToolOutcome::Ok {
            summary: "ok".into(),
            truncated: false,
            exit_code: Some(0),
            duration_ms: 5,
        }
    }
    fn record_grant(
        &self,
        _m: PermissionMode,
        _c: &ToolInvocation,
        _s: GrantScope,
    ) -> Result<(), String> {
        Ok(())
    }
    fn tool_specs(&self) -> Vec<ToolSpec> {
        vec![
            ToolSpec {
                name: "read_file".into(),
                description: "读".into(),
                input_schema: serde_json::json!({"type":"object"}),
            },
            ToolSpec {
                name: "grep_files".into(),
                description: "搜".into(),
                input_schema: serde_json::json!({"type":"object"}),
            },
        ]
    }
}

fn deps<M: ChatClient + 'static>(
    model: Arc<M>,
    tools: Arc<RecordingTools>,
    sink: Arc<CollectSink>,
) -> LoopDeps {
    LoopDeps {
        model,
        tools,
        memory: None,
        wal: Arc::new(NoopEventLog),
        sink,
        skills: Arc::new(Mutex::new(bbrt_session::SkillIndex::default())),
        budget: BudgetConfig::default(),
        hooks: bbrt_session::hooks::HookSys::offline(),
    }
}

/// 乱序 Begin + 交错 Delta：args 按 index 正确配对（旧「按到达序 push +
/// Delta 按 index 取」会把 grep 的参数挂到 read_file 上——本用例在旧代码下失败）
#[test]
fn parallel_tool_calls_pair_args_by_index() {
    let sink = Arc::new(CollectSink::default());
    let model = Arc::new(SlotModel {
        calls: AtomicUsize::new(0),
        seen_requests: Mutex::new(vec![]),
    });
    let tools = Arc::new(RecordingTools {
        executed: Mutex::new(vec![]),
    });
    let d = deps(model, tools.clone(), sink);

    let mut runner =
        SessionRunner::new("s-slot".into(), "/tmp/ws".into(), PermissionMode::Ask, None);
    let report = runner.run_turn("并行查两个", &d, None);

    assert_eq!(report.steps, 2, "工具轮 + 收尾轮");
    assert_eq!(report.tool_calls, 2);
    let executed = tools.executed.lock().unwrap().clone();
    assert_eq!(executed.len(), 2, "{executed:?}");
    // 按 index 配对：index 0 = grep_files + alpha；index 1 = read_file + b.txt
    // （到达序是 read_file 的 Begin 先到——配对看 index 不看到达序）
    let grep = executed
        .iter()
        .find(|(n, _)| n == "grep_files")
        .expect("grep_files 应被执行");
    assert_eq!(grep.1, "{\"pattern\":\"alpha\"}", "{executed:?}");
    let read = executed
        .iter()
        .find(|(n, _)| n == "read_file")
        .expect("read_file 应被执行");
    assert_eq!(read.1, "{\"path\":\"b.txt\"}", "{executed:?}");
}

/// 未见 Begin 的 Delta 孤儿不丢：保留到收尾如实进执行层（旧代码静默丢弃）
#[test]
fn orphan_delta_is_kept() {
    let sink = Arc::new(CollectSink::default());
    let model = Arc::new(OrphanModel {
        calls: AtomicUsize::new(0),
    });
    let tools = Arc::new(RecordingTools {
        executed: Mutex::new(vec![]),
    });
    let d = deps(model, tools.clone(), sink);

    let mut runner = SessionRunner::new(
        "s-orphan".into(),
        "/tmp/ws".into(),
        PermissionMode::Ask,
        None,
    );
    let report = runner.run_turn("查一下", &d, None);

    let executed = tools.executed.lock().unwrap().clone();
    assert!(
        executed.iter().any(|(_, args)| args == "{\"x\":1}"),
        "孤儿 Delta 的参数应保留进执行层：{executed:?}"
    );
    assert_eq!(report.tool_calls, 1, "孤儿调用计一次");
}

/// [Plugin status] 注入退役（2026-12-03 用户拍板）：任何请求尾部都不再出现
/// 该段——断连感知走调用时 8002 点名（bbrt-tools pipeline.rs plugin_status_tests）
#[test]
fn plugin_status_injection_retired() {
    // 有断连（fake 已不再暴露断连清单，构造纯工具桩）：
    let sink = Arc::new(CollectSink::default());
    let model = Arc::new(SlotModel {
        calls: AtomicUsize::new(0),
        seen_requests: Mutex::new(vec![]),
    });
    let tools = Arc::new(RecordingTools {
        executed: Mutex::new(vec![]),
    });
    let d = deps(model.clone(), tools, sink);
    let mut runner = SessionRunner::new(
        "s-status".into(),
        "/tmp/ws".into(),
        PermissionMode::Ask,
        None,
    );
    runner.run_turn("并行查两个", &d, None);

    // [Plugin status] 主动注入已退役（2026-12-03）：请求尾部不应再出现该段
    let requests = model.seen_requests.lock().unwrap().clone();
    assert!(!requests.is_empty(), "至少发出一轮请求");
    let has_status = requests.iter().flatten().any(|m| {
        matches!(&m.content, bbrt_aigw::MessageContent::Text(t) if t.contains("[Plugin status]"))
    });
    assert!(!has_status, "退役后不应再注入：{requests:?}");
}
