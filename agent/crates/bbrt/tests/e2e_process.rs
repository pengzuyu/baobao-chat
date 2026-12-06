//! 进程级端到端：mock 网关（SSE）驱动 bbrt 二进制走通
//! 握手→会话→工具调用（真实文件读取）→记忆启发式→日报→结束全链路。
//! 权威：D11 §4 消息表、D15 双轨、08 §4.1 循环。

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use bbrt_protocol::{Envelope, HostToRuntime};

/// 收到的信封行（线程泵出的 stdout 行）
fn spawn_line_pump<R: Read + Send + 'static>(r: R) -> receiver::LineRx {
    let (tx, rx) = channel();
    thread::spawn(move || {
        let mut reader = BufReader::new(r);
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            }
        }
    });
    receiver::LineRx { rx }
}
mod receiver {
    use super::*;
    pub struct LineRx {
        pub rx: std::sync::mpsc::Receiver<String>,
    }
    impl LineRx {
        /// 读下一条合法信封（跳过空行；5s 超时失败）
        pub fn next_envelope(&self, ctx: &str) -> Envelope {
            let deadline = Duration::from_secs(5);
            let start = std::time::Instant::now();
            loop {
                let remain = deadline
                    .checked_sub(start.elapsed())
                    .unwrap_or(Duration::from_millis(1));
                match self.rx.recv_timeout(remain) {
                    Ok(line) => {
                        let line = line.trim();
                        if line.is_empty() {
                            continue;
                        }
                        match serde_json::from_str::<Envelope>(line) {
                            Ok(env) => return env,
                            Err(e) => panic!("{ctx}: 非法信封行 {line:?}: {e}"),
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => panic!("{ctx}: 等信封超时"),
                    Err(RecvTimeoutError::Disconnected) => panic!("{ctx}: stdout 已关闭"),
                }
            }
        }
    }
}

/// 等 type 出现（收集途中其它信封供断言）
fn until(rx: &receiver::LineRx, want: &str, seen: &mut Vec<Envelope>) -> Envelope {
    for _ in 0..64 {
        let env = rx.next_envelope(&format!("等 {want}"));
        if env.msg_type == want {
            return env;
        }
        seen.push(env);
    }
    panic!(
        "64 条信封内未见 {want}（已见: {:?}）",
        seen.iter().map(|e| e.msg_type.clone()).collect::<Vec<_>>()
    );
}

// ---- mock 网关 ----

fn serve_mock_gateway(listener: TcpListener, script: Arc<Mutex<Vec<String>>>) {
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { break };
            let Some(resp) = script.lock().unwrap().pop() else {
                break;
            };
            let mut s = stream;
            if read_http_request(&mut s).is_err() {
                continue;
            }
            write_sse(&mut s, &resp);
        }
    });
}

/// 读掉请求头+体（Content-Length）
fn read_http_request(s: &mut TcpStream) -> Result<usize, String> {
    s.set_read_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    let mut head_end = 0;
    while !buf.ends_with(b"\r\n\r\n") {
        match s.read(&mut byte) {
            Ok(0) => return Err("eof".into()),
            Ok(_) => {
                buf.push(byte[0]);
                head_end += 1;
                if head_end > 65536 {
                    return Err("head too big".into());
                }
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    let head = String::from_utf8_lossy(&buf);
    // 修复：先过滤出 Content-Length 头再取值（原写法 .and(Some(l)) 对任意头都 Some，恒解析失败归 0）
    let len: usize = head
        .lines()
        .find(|l| {
            l.split(':')
                .next()
                .map(|k| k.trim().eq_ignore_ascii_case("content-length"))
                .unwrap_or(false)
        })
        .and_then(|l| l.split(':').nth(1))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0);
    let mut body = vec![0u8; len];
    s.read_exact(&mut body).map_err(|e| e.to_string())?;
    Ok(len)
}

/// 写 SSE 响应（Content-Length 一次体，非 chunked——客户端两种都支持）
fn write_sse(s: &mut TcpStream, events_json: &str) {
    let body = events_json.as_bytes();
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = s.write_all(head.as_bytes());
    let _ = s.write_all(body);
    let _ = s.flush();
}

fn sse_line(data: &str) -> String {
    format!("data: {data}\n\n")
}

#[test]
fn e2e_full_runtime_process() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("foo.txt"), "hello runtime").unwrap();

    // 剧本（栈：pop 顺序与请求相反；先压第二轮再第一轮）。用户发消息后的
    // 第一个请求就是主请求——2026-11-26 前此处还压着一轮「隐藏判定」的响应
    // （任务分解判定先于主请求跑，用户只见「正在处理」），该前置调用已退役
    let round1 = format!(
        "{}{}{}{}",
        sse_line(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call-1","function":{"name":"read_file","arguments":""}}]}}]}"#
        ),
        sse_line(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"path\":\"foo.txt\"}"}}]}}]}"#
        ),
        sse_line(
            r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":42,"completion_tokens":7}}"#
        ),
        sse_line("[DONE]")
    );
    let round2 = format!(
        "{}{}{}",
        sse_line(r#"{"choices":[{"delta":{"content":"文件内容是 hello runtime"}}]}"#),
        sse_line(
            r#"{"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":80,"completion_tokens":12}}"#
        ),
        sse_line("[DONE]")
    );
    let script = Arc::new(Mutex::new(vec![round2, round1]));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    serve_mock_gateway(listener, script);

    let mut child: Child = Command::new(env!("CARGO_BIN_EXE_bbrt"))
        .env("BBC_RT_DATA_DIR", tmp.path())
        .env("BBC_RT_GATEWAY", format!("http://127.0.0.1:{port}"))
        .env("BBC_RT_TOKEN", "e2e-token")
        .current_dir(tmp.path()) // 工作区=进程 cwd（bin v0.1 workspace 解析口径）
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("拉起 bbrt 进程");

    let stdin = child.stdin.take().unwrap();
    let mut stdin = stdin;
    let pump = spawn_line_pump(child.stdout.take().unwrap());
    let mut seen: Vec<Envelope> = vec![];

    // ① 握手
    send_msg(
        &mut stdin,
        "h-1",
        &HostToRuntime::Initialize {
            protocol_version: 1,
            capabilities: vec!["session".into()],
            data_dir: tmp.path().to_string_lossy().into_owned(),
            proxy_config: None,
        },
    );
    let init = until(&pump, "initialize.result", &mut seen);
    assert!(init.payload.get("capabilities").is_some());
    let _ready = until(&pump, "runtime.ready", &mut seen);

    // ② 会话
    send_msg(
        &mut stdin,
        "h-2",
        &HostToRuntime::SessionStart {
            session_id: "sess-e2e".into(),
            workspace: tmp.path().to_string_lossy().into_owned(),
            mode: bbrt_protocol::PermissionMode::Ask,
            model: None,
            skills: vec![],
            history_ref: None,
            title: None,
            unattended: false,
            origin: None,
            conv_id: None,
            conv_type: None,
        },
    );
    let _sr = until(&pump, "session.ready", &mut seen);

    // ③ 用户输入（含"记住"触发主动轨启发式）
    send_msg(
        &mut stdin,
        "h-3",
        &HostToRuntime::UserMessage {
            session_id: "sess-e2e".into(),
            text: "读一下 foo.txt，并记住内容是 hello runtime".into(),
            attachments: vec![],
            slash: None,
            thinking: None,
        },
    );

    // ④ 断言链：state(running) → delta → tool.call(read_file) → tool.result(ok, 含文件内容) → memory.saved → stream.done → state(idle)
    let running = until(&pump, "session.state", &mut seen);
    assert_eq!(
        running.payload.get("state").and_then(|s| s.as_str()),
        Some("running")
    );
    // memory.saved 在 turn 起点发（早于工具轮），须先于 tool.call 断言
    let _mem = until(&pump, "memory.saved", &mut seen);
    let tc = until(&pump, "tool.call", &mut seen);
    assert_eq!(
        tc.payload.get("tool").and_then(|t| t.as_str()),
        Some("read_file")
    );
    let tr = until(&pump, "tool.result", &mut seen);
    assert_eq!(
        tr.payload.get("ok").and_then(|o| o.as_bool()),
        Some(true),
        "读文件应成功: {}",
        tr.payload
    );
    let summary = tr
        .payload
        .get("summary")
        .and_then(|s| s.as_str())
        .unwrap_or_default();
    assert!(
        summary.contains("hello runtime"),
        "工具结果应含文件内容: {summary}"
    );
    let done = until(&pump, "stream.done", &mut seen);
    assert_eq!(
        done.payload.get("finishReason").and_then(|f| f.as_str()),
        Some("stop")
    );
    let idle = until(&pump, "session.state", &mut seen);
    assert_eq!(
        idle.payload.get("state").and_then(|s| s.as_str()),
        Some("idle")
    );

    // ⑤ 结束 → session.ended（日报已随 UI 整域退役移除）
    send_msg(
        &mut stdin,
        "h-4",
        &HostToRuntime::SessionEnd {
            session_id: "sess-e2e".into(),
            reason: bbrt_protocol::EndReason::Normal,
        },
    );
    let _ended = until(&pump, "session.ended", &mut seen);

    // 产物落盘核验：记忆 md + SQLite WAL
    let agent_dir = tmp.path().join("agent");
    assert!(
        agent_dir.join("memory").join("MEMORY.md").exists(),
        "MEMORY.md 应存在"
    );
    assert!(tmp.path().join("runtime.db").exists(), "SQLite 应存在");

    let _ = child.kill();
    let _ = child.wait();
}

/// 进程级端到端·停止中断作废未决审批（2026-12-02 用户报修「审批/提问弹窗在停止后
/// 没有关闭」）：Ask 档高危命令触发审批等待 → 宿主发 session.interrupt →
/// permission.response{cancelled} **上行到宿主**（此前被 bridge 丢弃——作废只有
/// 运行时知道，宿主收不到，弹层一直挂着）→ 状态收口 reason=user-interrupt →
/// session.history 回放带 turnInterrupted（前端据此还原「已停止」提示）
#[test]
fn e2e_interrupt_voids_pending_permission_upstream() {
    let tmp = tempfile::tempdir().unwrap();
    // 一轮：模型要跑高危命令（Ask 档必审批）。中断后回合结束，网关不再被请求
    let round1 = format!(
        "{}{}{}",
        sse_line(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call-rm","function":{"name":"run_command","arguments":""}}]}}]}"#
        ),
        sse_line(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"command\":\"rm -rf ./nope\"}"}}]}}]}"#
        ),
        sse_line(
            r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":10,"completion_tokens":3}}"#
        ),
    );
    let script = Arc::new(Mutex::new(vec![round1]));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    serve_mock_gateway(listener, script);

    let mut child: Child = Command::new(env!("CARGO_BIN_EXE_bbrt"))
        .env("BBC_RT_DATA_DIR", tmp.path())
        .env("BBC_RT_GATEWAY", format!("http://127.0.0.1:{port}"))
        .env("BBC_RT_TOKEN", "e2e-token")
        .current_dir(tmp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("拉起 bbrt 进程");

    let stdin = child.stdin.take().unwrap();
    let mut stdin = stdin;
    let pump = spawn_line_pump(child.stdout.take().unwrap());
    let mut seen: Vec<Envelope> = vec![];

    send_msg(
        &mut stdin,
        "h-1",
        &HostToRuntime::Initialize {
            protocol_version: 1,
            capabilities: vec!["session".into()],
            data_dir: tmp.path().to_string_lossy().into_owned(),
            proxy_config: None,
        },
    );
    let _init = until(&pump, "initialize.result", &mut seen);
    let _ready = until(&pump, "runtime.ready", &mut seen);
    send_msg(
        &mut stdin,
        "h-2",
        &HostToRuntime::SessionStart {
            session_id: "sess-stop".into(),
            workspace: tmp.path().to_string_lossy().into_owned(),
            mode: bbrt_protocol::PermissionMode::Ask,
            model: None,
            skills: vec![],
            history_ref: None,
            title: None,
            unattended: false,
            origin: None,
            conv_id: None,
            conv_type: None,
        },
    );
    let _sr = until(&pump, "session.ready", &mut seen);
    send_msg(
        &mut stdin,
        "h-3",
        &HostToRuntime::UserMessage {
            session_id: "sess-stop".into(),
            text: "删掉 nope".into(),
            attachments: vec![],
            slash: None,
            thinking: None,
        },
    );

    // 审批请求上行（带会话字段）→ 等待中
    let req = until(&pump, "permission.request", &mut seen);
    assert_eq!(
        req.payload.get("sessionId").and_then(|s| s.as_str()),
        Some("sess-stop")
    );
    let request_id = req
        .payload
        .get("requestId")
        .and_then(|s| s.as_str())
        .unwrap_or_default()
        .to_string();
    assert!(
        !request_id.is_empty(),
        "审批请求应带 requestId: {}",
        req.payload
    );

    // 宿主「停止」
    send_msg(
        &mut stdin,
        "h-4",
        &HostToRuntime::SessionInterrupt {
            session_id: "sess-stop".into(),
        },
    );

    // 作废镜像上行到宿主（本用例的核心断言：修前这条永远不发）
    let resolved = until(&pump, "permission.response", &mut seen);
    assert_eq!(
        resolved.payload.get("sessionId").and_then(|s| s.as_str()),
        Some("sess-stop"),
        "作废镜像须带会话字段: {}",
        resolved.payload
    );
    assert_eq!(
        resolved.payload.get("requestId").and_then(|s| s.as_str()),
        Some(request_id.as_str())
    );
    assert_eq!(
        resolved.payload.get("decision").and_then(|s| s.as_str()),
        Some("cancelled")
    );

    // 状态收口：idle + reason=user-interrupt（前端据此落「已停止」提示行）
    let mut idle: Option<Envelope> = None;
    for _ in 0..8 {
        let env = until(&pump, "session.state", &mut seen);
        if env.payload.get("state").and_then(|s| s.as_str()) == Some("idle") {
            idle = Some(env);
            break;
        }
    }
    let idle = idle.expect("中断后应收口 idle");
    assert_eq!(
        idle.payload.get("reason").and_then(|s| s.as_str()),
        Some("user-interrupt")
    );

    // 高危命令不得被执行（作废=拒绝，不是放行）
    assert!(
        !seen.iter().chain(std::iter::once(&resolved)).any(|e| {
            e.msg_type == "tool.result"
                && e.payload.get("ok").and_then(|o| o.as_bool()) == Some(true)
        }),
        "被中断的审批不应产生成功的工具结果"
    );

    // 重开回放：turn.end 的 interrupted 旗 → turnInterrupted 条目
    send_msg(
        &mut stdin,
        "h-5",
        &HostToRuntime::SessionHistory {
            session_id: "sess-stop".into(),
        },
    );
    let hist = until(&pump, "session.history.result", &mut seen);
    let items = hist
        .payload
        .get("items")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    assert!(
        items
            .iter()
            .any(|it| it.get("kind").and_then(|k| k.as_str()) == Some("turnInterrupted")),
        "历史应带 turnInterrupted: {items:?}"
    );

    let _ = child.kill();
    let _ = child.wait();
}

/// 进程级端到端·回合续跑（2026-12-02 回合韧性）：网关鉴权拒绝（401）→ 回合以 8011
/// 中断，error 事件携带回合级信息（reason=gateway_rejected、resumable=true）且状态
/// 收口 reason 不再是笼统的 "stop" → 宿主发 session.resume → runtime 原样重发（不追加
/// 用户消息）→ 正文回流 → 正常完成 → 再续跑回 8002。覆盖协议→宿主分发→manager→
/// runner→事件全链路。
#[test]
fn e2e_resume_after_gateway_rejection() {
    let tmp = tempfile::tempdir().unwrap();

    // 响应剧本（栈：pop 顺序与请求相反）：首发 401 → runtime 向宿主请求续签（本用例的
    // 测试宿主不回票）→ 不按旧票重试、回合以鉴权失败中断；续跑那次 200
    let body = format!(
        "{}{}",
        sse_line(r#"{"choices":[{"delta":{"content":"续上了"},"finish_reason":"stop"}]}"#),
        sse_line("[DONE]")
    );
    let replies = Arc::new(Mutex::new(vec![
        (200u16, "text/event-stream", body),
        (
            401u16,
            "application/json",
            r#"{"error":{"code":1003,"message":"令牌已过期"}}"#.to_string(),
        ),
    ]));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    {
        let replies = Arc::clone(&replies);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { break };
                let Some((status, ctype, body)) = replies.lock().unwrap().pop() else {
                    break;
                };
                if read_http_request(&mut s).is_err() {
                    continue;
                }
                let head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(body.as_bytes());
                let _ = s.flush();
            }
        });
    }

    let mut child: Child = Command::new(env!("CARGO_BIN_EXE_bbrt"))
        .env("BBC_RT_DATA_DIR", tmp.path())
        .env("BBC_RT_GATEWAY", format!("http://127.0.0.1:{port}"))
        .env("BBC_RT_TOKEN", "e2e-token")
        .current_dir(tmp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("拉起 bbrt 进程");
    let mut stdin = child.stdin.take().unwrap();
    let pump = spawn_line_pump(child.stdout.take().unwrap());
    let mut seen: Vec<Envelope> = vec![];
    let sid = "sess-e2e-resume";

    // ① 握手 ② 会话 ③ 用户输入
    send_msg(
        &mut stdin,
        "h-1",
        &HostToRuntime::Initialize {
            protocol_version: 1,
            capabilities: vec!["session".into()],
            data_dir: tmp.path().to_string_lossy().into_owned(),
            proxy_config: None,
        },
    );
    let _ = until(&pump, "initialize.result", &mut seen);
    let _ = until(&pump, "runtime.ready", &mut seen);
    send_msg(
        &mut stdin,
        "h-2",
        &HostToRuntime::SessionStart {
            session_id: sid.into(),
            workspace: tmp.path().to_string_lossy().into_owned(),
            mode: bbrt_protocol::PermissionMode::Ask,
            model: None,
            skills: vec![],
            history_ref: None,
            title: None,
            unattended: false,
            origin: None,
            conv_id: None,
            conv_type: None,
        },
    );
    let _ = until(&pump, "session.ready", &mut seen);
    send_msg(
        &mut stdin,
        "h-3",
        &HostToRuntime::UserMessage {
            session_id: sid.into(),
            text: "说点什么".into(),
            attachments: vec![],
            slash: None,
            thinking: None,
        },
    );

    // ④ 中断：首发被拒后 runtime 先向宿主发 obo.renew（途经信封被收集），续签无果
    //    不重试 → 错误事件带回合级信息，状态 reason=gateway_rejected
    let err = until(&pump, "error", &mut seen);
    assert!(
        seen.iter().any(|e| e.msg_type == "obo.renew"),
        "鉴权被拒应先向宿主请求续签：{:?}",
        seen.iter().map(|e| e.msg_type.as_str()).collect::<Vec<_>>()
    );
    assert_eq!(err.payload.get("code").and_then(|c| c.as_u64()), Some(8011));
    let turn = err.payload.get("turn").expect("错误事件应带回合级信息");
    assert_eq!(
        turn.get("reason").and_then(|r| r.as_str()),
        Some("gateway_rejected")
    );
    assert_eq!(turn.get("resumable").and_then(|r| r.as_bool()), Some(true));
    assert_eq!(
        turn.get("attempts").and_then(|a| a.as_u64()),
        Some(0),
        "鉴权失败不重试"
    );
    let idle = until(&pump, "session.state", &mut seen);
    assert_eq!(
        (
            idle.payload.get("state").and_then(|s| s.as_str()),
            idle.payload.get("reason").and_then(|r| r.as_str()),
        ),
        (Some("idle"), Some("gateway_rejected")),
        "状态收口应带停止原因"
    );

    // ⑤ 续跑：原样重发（网关这次放行）→ 正文 → 正常完成
    send_msg(
        &mut stdin,
        "h-4",
        &HostToRuntime::SessionResume {
            session_id: sid.into(),
        },
    );
    let delta = until(&pump, "stream.delta", &mut seen);
    assert_eq!(
        delta.payload.get("delta").and_then(|d| d.as_str()),
        Some("续上了")
    );
    let _ = until(&pump, "stream.done", &mut seen);
    let idle = until(&pump, "session.state", &mut seen);
    assert_eq!(
        (
            idle.payload.get("state").and_then(|s| s.as_str()),
            idle.payload.get("reason").and_then(|r| r.as_str()),
        ),
        (Some("idle"), Some("completed"))
    );

    // ⑥ 上一回合已正常结束 → 再续跑回 8002（不进入运行态）
    send_msg(
        &mut stdin,
        "h-5",
        &HostToRuntime::SessionResume {
            session_id: sid.into(),
        },
    );
    let err2 = until(&pump, "error", &mut seen);
    assert_eq!(
        err2.payload.get("code").and_then(|c| c.as_u64()),
        Some(8002)
    );

    let _ = child.kill();
    let _ = child.wait();
}

/// 读取一条完整 HTTP 请求并返回头部原文（鉴权头断言用；body 读掉丢弃）
fn read_http_request_text(s: &mut TcpStream) -> Result<String, String> {
    s.set_read_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        match s.read(&mut byte) {
            Ok(0) => return Err("eof".into()),
            Ok(_) => buf.push(byte[0]),
            Err(e) => return Err(e.to_string()),
        }
    }
    let head = String::from_utf8_lossy(&buf).to_string();
    let len: usize = head
        .lines()
        .find(|l| {
            l.split(':')
                .next()
                .map(|k| k.trim().eq_ignore_ascii_case("content-length"))
                .unwrap_or(false)
        })
        .and_then(|l| l.split(':').nth(1))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0);
    let mut body = vec![0u8; len];
    s.read_exact(&mut body).map_err(|e| e.to_string())?;
    Ok(head)
}

/// 进程级端到端·鉴权被拒续签一次（2026-12-02 回合韧性）：首发 401 → runtime 向宿主发
/// obo.renew → 宿主回 obo.token（新票）→ runtime 以新票重试一次成功。覆盖客户端续签
/// 钩子→宿主往返→票缓存更新→重试全链路；此前票据被提前吊销/换钥只能等看护线程的
/// 到期窗口，期间每个回合都 401。
#[test]
fn e2e_auth_rejected_renews_once_then_succeeds() {
    let tmp = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    // 每次请求的 Authorization 头（断言首发旧票、重试新票）
    let auths: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(vec![]));
    {
        let auths = Arc::clone(&auths);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { break };
                let Ok(text) = read_http_request_text(&mut s) else {
                    continue;
                };
                let bearer = text
                    .lines()
                    .find(|l| l.to_ascii_lowercase().starts_with("authorization:"))
                    .map(str::to_string)
                    .unwrap_or_default();
                let n = {
                    let mut a = auths.lock().unwrap();
                    a.push(bearer);
                    a.len()
                };
                let (status, ctype, body) = if n == 1 {
                    (
                        401u16,
                        "application/json",
                        r#"{"error":{"code":1003,"message":"令牌已过期"}}"#.to_string(),
                    )
                } else {
                    (
                        200u16,
                        "text/event-stream",
                        format!(
                            "{}{}",
                            sse_line(
                                r#"{"choices":[{"delta":{"content":"新票通过"},"finish_reason":"stop"}]}"#
                            ),
                            sse_line("[DONE]")
                        ),
                    )
                };
                let head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(body.as_bytes());
                let _ = s.flush();
            }
        });
    }

    let mut child: Child = Command::new(env!("CARGO_BIN_EXE_bbrt"))
        .env("BBC_RT_DATA_DIR", tmp.path())
        .env("BBC_RT_GATEWAY", format!("http://127.0.0.1:{port}"))
        .env("BBC_RT_TOKEN", "e2e-token")
        .current_dir(tmp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("拉起 bbrt 进程");
    let mut stdin = child.stdin.take().unwrap();
    let pump = spawn_line_pump(child.stdout.take().unwrap());
    let mut seen: Vec<Envelope> = vec![];
    let sid = "sess-e2e-renew";

    send_msg(
        &mut stdin,
        "h-1",
        &HostToRuntime::Initialize {
            protocol_version: 1,
            capabilities: vec!["session".into()],
            data_dir: tmp.path().to_string_lossy().into_owned(),
            proxy_config: None,
        },
    );
    let _ = until(&pump, "initialize.result", &mut seen);
    let _ = until(&pump, "runtime.ready", &mut seen);
    send_msg(
        &mut stdin,
        "h-2",
        &HostToRuntime::SessionStart {
            session_id: sid.into(),
            workspace: tmp.path().to_string_lossy().into_owned(),
            mode: bbrt_protocol::PermissionMode::Ask,
            model: None,
            skills: vec![],
            history_ref: None,
            title: None,
            unattended: false,
            origin: None,
            conv_id: None,
            conv_type: None,
        },
    );
    let _ = until(&pump, "session.ready", &mut seen);
    send_msg(
        &mut stdin,
        "h-3",
        &HostToRuntime::UserMessage {
            session_id: sid.into(),
            text: "说点什么".into(),
            attachments: vec![],
            slash: None,
            thinking: None,
        },
    );

    // 扮演宿主：收到 runtime 的续签请求即回新票；随后正文应到达
    let exp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
        + 3600;
    let mut delta: Option<Envelope> = None;
    for _ in 0..16 {
        let env = pump.next_envelope("等续签请求/正文");
        match env.msg_type.as_str() {
            "obo.renew" => send_msg(
                &mut stdin,
                "h-renew",
                &HostToRuntime::OboToken {
                    tokens: vec![bbrt_protocol::OboTokenEntry {
                        audience: bbrt_protocol::AUD_AIGW.into(),
                        token: "fresh-ticket".into(),
                        exp,
                        scopes: vec![],
                    }],
                },
            ),
            "stream.delta" => {
                delta = Some(env);
                break;
            }
            _ => {}
        }
    }
    let delta = delta.expect("续签后应收到正文");
    assert_eq!(
        delta.payload.get("delta").and_then(|d| d.as_str()),
        Some("新票通过")
    );
    let _ = until(&pump, "stream.done", &mut seen);
    let idle = until(&pump, "session.state", &mut seen);
    assert_eq!(
        (
            idle.payload.get("state").and_then(|s| s.as_str()),
            idle.payload.get("reason").and_then(|r| r.as_str()),
        ),
        (Some("idle"), Some("completed"))
    );
    // 首发旧票、重试新票，恰好两次请求；全程无错误事件
    let auths = auths.lock().unwrap();
    assert_eq!(auths.len(), 2, "首发 + 续签后重试一次：{auths:?}");
    assert!(auths[0].contains("e2e-token"), "{}", auths[0]);
    assert!(auths[1].contains("fresh-ticket"), "{}", auths[1]);
    assert!(
        !seen.iter().any(|e| e.msg_type == "error"),
        "续签成功不应出错误事件"
    );

    let _ = child.kill();
    let _ = child.wait();
}

fn send_msg<W: Write>(w: &mut W, id: &str, msg: &HostToRuntime) {
    let env = Envelope::wrap(1, id, msg).expect("打包信封");
    let mut buf = Vec::new();
    bbrt_protocol::codec::write_message(&mut buf, &env).expect("序列化");
    w.write_all(&buf).expect("写 stdin");
    w.flush().expect("flush stdin");
}

/// 读取一条完整 HTTP 请求并返回体原文（revive 上下文断言用：捕获发给网关的
/// ChatReq；与 read_http_request_text 同骨架，留头取体）
fn read_http_request_body(s: &mut TcpStream) -> Result<String, String> {
    s.set_read_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        match s.read(&mut byte) {
            Ok(0) => return Err("eof".into()),
            Ok(_) => buf.push(byte[0]),
            Err(e) => return Err(e.to_string()),
        }
    }
    let head = String::from_utf8_lossy(&buf);
    let len: usize = head
        .lines()
        .find(|l| {
            l.split(':')
                .next()
                .map(|k| k.trim().eq_ignore_ascii_case("content-length"))
                .unwrap_or(false)
        })
        .and_then(|l| l.split(':').nth(1))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0);
    let mut body = vec![0u8; len];
    s.read_exact(&mut body).map_err(|e| e.to_string())?;
    Ok(String::from_utf8_lossy(&body).into_owned())
}

/// 进程级端到端·重启复活不丢上下文（2026-12-02 用户报修「中断/重启后发『继续』，
/// agent 反而去调会话历史接口找上下文」）：进程 1 跑完整回合（工具轮+正文轮，
/// WAL 落 runtime.db）→ 直接杀进程模拟异常终止/应用重启（不走 session.end）→
/// 进程 2 同数据目录**不发 session.start** 直接 user.message（会话不在内存 →
/// NotFound → revive）→ 断言 session.ready{restored} 与发给网关的请求体：
/// 上一轮 assistant 原文/用户原文/工具调用声明（toolCalls）全部在场。修复前
/// recover() 重建的 assistant 轮恒空串——模型看不到自己说过什么，只能靠
/// session_search/im_history 自己找补（UI 投影 wal_history 一直读原文，界面
/// 正常掩盖了模型侧的丢失）
#[test]
fn e2e_revive_restores_assistant_context() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("foo.txt"), "hello runtime").unwrap();

    // 进程 1 剧本（栈：pop 顺序与请求相反）：先工具轮再正文轮
    let round1 = format!(
        "{}{}{}{}",
        sse_line(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call-1","function":{"name":"read_file","arguments":""}}]}}]}"#
        ),
        sse_line(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"path\":\"foo.txt\"}"}}]}}]}"#
        ),
        sse_line(
            r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":42,"completion_tokens":7}}"#
        ),
        sse_line("[DONE]")
    );
    let round2 = format!(
        "{}{}{}",
        sse_line(
            r#"{"choices":[{"delta":{"content":"文件内容是 hello runtime，索引方案已给出"}}]}"#
        ),
        sse_line(
            r#"{"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":80,"completion_tokens":12}}"#
        ),
        sse_line("[DONE]")
    );
    let listener1 = TcpListener::bind("127.0.0.1:0").unwrap();
    let port1 = listener1.local_addr().unwrap().port();
    serve_mock_gateway(listener1, Arc::new(Mutex::new(vec![round2, round1])));

    // 进程 1：完整回合后杀掉（模拟异常终止）
    let mut child: Child = Command::new(env!("CARGO_BIN_EXE_bbrt"))
        .env("BBC_RT_DATA_DIR", tmp.path())
        .env("BBC_RT_GATEWAY", format!("http://127.0.0.1:{port1}"))
        .env("BBC_RT_TOKEN", "e2e-token")
        .current_dir(tmp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("拉起 bbrt 进程（1）");
    let mut stdin = child.stdin.take().unwrap();
    let pump = spawn_line_pump(child.stdout.take().unwrap());
    let mut seen: Vec<Envelope> = vec![];
    send_msg(
        &mut stdin,
        "h-1",
        &HostToRuntime::Initialize {
            protocol_version: 1,
            capabilities: vec!["session".into()],
            data_dir: tmp.path().to_string_lossy().into_owned(),
            proxy_config: None,
        },
    );
    let _ = until(&pump, "initialize.result", &mut seen);
    let _ = until(&pump, "runtime.ready", &mut seen);
    send_msg(
        &mut stdin,
        "h-2",
        &HostToRuntime::SessionStart {
            session_id: "sess-e2e-revive".into(),
            workspace: tmp.path().to_string_lossy().into_owned(),
            mode: bbrt_protocol::PermissionMode::Ask,
            model: None,
            skills: vec![],
            history_ref: None,
            title: None,
            unattended: false,
            origin: None,
            conv_id: None,
            conv_type: None,
        },
    );
    let _ = until(&pump, "session.ready", &mut seen);
    send_msg(
        &mut stdin,
        "h-3",
        &HostToRuntime::UserMessage {
            session_id: "sess-e2e-revive".into(),
            text: "读一下 foo.txt 并给出方案".into(),
            attachments: vec![],
            slash: None,
            thinking: None,
        },
    );
    // 等待顺序对齐 e2e_full_runtime_process：先消费工具轮事件，再等最终收口
    // （stream.done 每轮模型响应各发一次，先到的 finishReason=tool_calls）
    let tc = until(&pump, "tool.call", &mut seen);
    assert_eq!(
        tc.payload.get("tool").and_then(|t| t.as_str()),
        Some("read_file")
    );
    let tr = until(&pump, "tool.result", &mut seen);
    assert_eq!(
        tr.payload.get("ok").and_then(|o| o.as_bool()),
        Some(true),
        "读文件应成功: {}",
        tr.payload
    );
    let done = until(&pump, "stream.done", &mut seen);
    assert_eq!(
        done.payload.get("finishReason").and_then(|f| f.as_str()),
        Some("stop")
    );
    let idle = until(&pump, "session.state", &mut seen);
    assert_eq!(
        idle.payload.get("state").and_then(|s| s.as_str()),
        Some("idle")
    );
    assert!(tmp.path().join("runtime.db").exists(), "WAL 应已落盘");
    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();

    // 网关 2（捕获请求体）+ 进程 2 剧本：纯文本收口
    let reply = format!(
        "{}{}{}",
        sse_line(r#"{"choices":[{"delta":{"content":"继续完成"}}]}"#),
        sse_line(
            r#"{"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":100,"completion_tokens":5}}"#
        ),
        sse_line("[DONE]")
    );
    let captured: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(vec![]));
    let listener2 = TcpListener::bind("127.0.0.1:0").unwrap();
    let port2 = listener2.local_addr().unwrap().port();
    {
        let captured = Arc::clone(&captured);
        let script = Arc::new(Mutex::new(vec![reply]));
        thread::spawn(move || {
            for stream in listener2.incoming() {
                let Ok(mut s) = stream else { break };
                let Some(resp) = script.lock().unwrap().pop() else {
                    break;
                };
                match read_http_request_body(&mut s) {
                    Ok(body) => captured.lock().unwrap().push(body),
                    Err(_) => continue,
                }
                write_sse(&mut s, &resp);
            }
        });
    }

    // 进程 2：同数据目录，不发 session.start——user.message 直接触发 revive
    let mut child2: Child = Command::new(env!("CARGO_BIN_EXE_bbrt"))
        .env("BBC_RT_DATA_DIR", tmp.path())
        .env("BBC_RT_GATEWAY", format!("http://127.0.0.1:{port2}"))
        .env("BBC_RT_TOKEN", "e2e-token")
        .current_dir(tmp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("拉起 bbrt 进程（2）");
    let mut stdin2 = child2.stdin.take().unwrap();
    let pump2 = spawn_line_pump(child2.stdout.take().unwrap());
    let mut seen2: Vec<Envelope> = vec![];
    send_msg(
        &mut stdin2,
        "k-1",
        &HostToRuntime::Initialize {
            protocol_version: 1,
            capabilities: vec!["session".into()],
            data_dir: tmp.path().to_string_lossy().into_owned(),
            proxy_config: None,
        },
    );
    let _ = until(&pump2, "initialize.result", &mut seen2);
    let _ = until(&pump2, "runtime.ready", &mut seen2);
    send_msg(
        &mut stdin2,
        "k-2",
        &HostToRuntime::UserMessage {
            session_id: "sess-e2e-revive".into(),
            text: "继续".into(),
            attachments: vec![],
            slash: None,
            thinking: None,
        },
    );
    // revive 路径证据：session.ready 带 restored=true 且重放行数 > 0
    let ready = until(&pump2, "session.ready", &mut seen2);
    assert!(
        ready
            .payload
            .get("restored")
            .and_then(|r| r.as_bool())
            .unwrap_or(false),
        "应走 revive 路径: {}",
        ready.payload
    );
    assert!(
        ready
            .payload
            .get("replayedEvents")
            .and_then(|r| r.as_u64())
            .unwrap_or(0)
            > 0,
        "应有重放事件: {}",
        ready.payload
    );
    let done2 = until(&pump2, "stream.done", &mut seen2);
    assert_eq!(
        done2.payload.get("finishReason").and_then(|f| f.as_str()),
        Some("stop")
    );
    let idle2 = until(&pump2, "session.state", &mut seen2);
    assert_eq!(
        idle2.payload.get("state").and_then(|s| s.as_str()),
        Some("idle")
    );

    // 核心断言：进程 2 发给网关的请求体含上一轮全部上下文
    let bodies = captured.lock().unwrap().clone();
    assert!(!bodies.is_empty(), "网关应收到模型请求");
    let req = bodies.last().unwrap();
    assert!(
        req.contains("索引方案已给出"),
        "revive 后请求应含上一轮 assistant 原文: {req}"
    );
    assert!(
        req.contains("读一下 foo.txt 并给出方案"),
        "revive 后请求应含用户原文: {req}"
    );
    assert!(req.contains("继续"), "本轮输入应在场: {req}");
    assert!(
        req.contains("toolCalls"),
        "assistant 轮应带工具调用声明（wire 形态对齐 live）: {req}"
    );

    let _ = child2.kill();
    let _ = child2.wait();
}

/// 重启后对「未装载」会话切模型（2026-12-03 真机报修「切换模型不起作用」）：
/// RT 会话表只在 session.start 时装载——应用重启后前端打开旧会话只读历史投影
/// （session.history），不发 session.start，RT 侧并无该会话。user.message /
/// session.resume 对 NotFound 都走 revive_session 自愈；model.switch 此前是裸的
/// `let _ = mgr.switch_model(..)`：NotFound 被吞、不发事件、不落库——界面 chip
/// 永不更新，而同一会话发消息却正常（自愈路径掩盖了缺口）。剧本：进程 1 建会话
/// （不跑回合）后杀掉 → 进程 2 同数据目录、不发 session.start 直接 model.switch
/// → 应走 revive 并收到 model.switched 携带目标引用；再重启经 session.list 核对
/// 已落库（前端 chip 的兜底数据源=会话行 modelOverride）
#[test]
fn e2e_model_switch_on_unloaded_session_revives() {
    let tmp = tempfile::tempdir().unwrap();
    // 本用例不发消息，网关应零请求：空剧本
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    serve_mock_gateway(listener, Arc::new(Mutex::new(vec![])));
    let sid = "sess-e2e-ms";
    let target = "p:1:glm-5.3";

    // 进程 1：建会话（公司默认档，不跑回合）后杀掉
    let mut child: Child = Command::new(env!("CARGO_BIN_EXE_bbrt"))
        .env("BBC_RT_DATA_DIR", tmp.path())
        .env("BBC_RT_GATEWAY", format!("http://127.0.0.1:{port}"))
        .env("BBC_RT_TOKEN", "e2e-token")
        .current_dir(tmp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("拉起 bbrt 进程（1）");
    let mut stdin = child.stdin.take().unwrap();
    let pump = spawn_line_pump(child.stdout.take().unwrap());
    let mut seen: Vec<Envelope> = vec![];
    send_msg(
        &mut stdin,
        "m-1",
        &HostToRuntime::Initialize {
            protocol_version: 1,
            capabilities: vec!["session".into()],
            data_dir: tmp.path().to_string_lossy().into_owned(),
            proxy_config: None,
        },
    );
    let _ = until(&pump, "initialize.result", &mut seen);
    let _ = until(&pump, "runtime.ready", &mut seen);
    send_msg(
        &mut stdin,
        "m-2",
        &HostToRuntime::SessionStart {
            session_id: sid.into(),
            workspace: tmp.path().to_string_lossy().into_owned(),
            mode: bbrt_protocol::PermissionMode::Ask,
            model: None,
            skills: vec![],
            history_ref: None,
            title: Some("旧会话".into()),
            unattended: false,
            origin: None,
            conv_id: None,
            conv_type: None,
        },
    );
    let _ = until(&pump, "session.ready", &mut seen);
    assert!(tmp.path().join("runtime.db").exists(), "库应已落盘");
    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();

    // 进程 2：同数据目录，不发 session.start——直接 model.switch（前端打开旧会话
    // 后切模型的真实时序：此前只发过 session.list / session.history）
    let mut child2: Child = Command::new(env!("CARGO_BIN_EXE_bbrt"))
        .env("BBC_RT_DATA_DIR", tmp.path())
        .env("BBC_RT_GATEWAY", format!("http://127.0.0.1:{port}"))
        .env("BBC_RT_TOKEN", "e2e-token")
        .current_dir(tmp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("拉起 bbrt 进程（2）");
    let mut stdin2 = child2.stdin.take().unwrap();
    let pump2 = spawn_line_pump(child2.stdout.take().unwrap());
    let mut seen2: Vec<Envelope> = vec![];
    send_msg(
        &mut stdin2,
        "n-1",
        &HostToRuntime::Initialize {
            protocol_version: 1,
            capabilities: vec!["session".into()],
            data_dir: tmp.path().to_string_lossy().into_owned(),
            proxy_config: None,
        },
    );
    let _ = until(&pump2, "initialize.result", &mut seen2);
    let _ = until(&pump2, "runtime.ready", &mut seen2);
    send_msg(
        &mut stdin2,
        "n-2",
        &HostToRuntime::ModelSwitch {
            session_id: Some(sid.into()),
            model: Some(target.into()),
            reason: Some("user".into()),
        },
    );
    // 核心断言：应收到 model.switched 携带目标引用（修复前：等不到——NotFound 被吞）
    let switched = until(&pump2, "model.switched", &mut seen2);
    assert_eq!(
        switched.payload.get("sessionId").and_then(|s| s.as_str()),
        Some(sid)
    );
    assert_eq!(
        switched.payload.get("model").and_then(|m| m.as_str()),
        Some(target),
        "应携带目标直达引用: {}",
        switched.payload
    );
    // revive 路径证据：切换前先收到 restored=true 的 session.ready
    let ready = seen2
        .iter()
        .find(|e| e.msg_type == "session.ready")
        .unwrap_or_else(|| {
            panic!(
                "未装载会话切模型应先走 revive（session.ready）: {:?}",
                seen2.iter().map(|e| e.msg_type.clone()).collect::<Vec<_>>()
            )
        });
    assert!(
        ready
            .payload
            .get("restored")
            .and_then(|r| r.as_bool())
            .unwrap_or(false),
        "session.ready 应带 restored=true: {}",
        ready.payload
    );
    drop(stdin2);
    let _ = child2.kill();
    let _ = child2.wait();

    // 进程 3：再重启经 session.list 核对已落库（前端 chip 兜底读会话行 modelOverride）
    let mut child3: Child = Command::new(env!("CARGO_BIN_EXE_bbrt"))
        .env("BBC_RT_DATA_DIR", tmp.path())
        .env("BBC_RT_GATEWAY", format!("http://127.0.0.1:{port}"))
        .env("BBC_RT_TOKEN", "e2e-token")
        .current_dir(tmp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("拉起 bbrt 进程（3）");
    let mut stdin3 = child3.stdin.take().unwrap();
    let pump3 = spawn_line_pump(child3.stdout.take().unwrap());
    let mut seen3: Vec<Envelope> = vec![];
    send_msg(
        &mut stdin3,
        "o-1",
        &HostToRuntime::Initialize {
            protocol_version: 1,
            capabilities: vec!["session".into()],
            data_dir: tmp.path().to_string_lossy().into_owned(),
            proxy_config: None,
        },
    );
    let _ = until(&pump3, "initialize.result", &mut seen3);
    let _ = until(&pump3, "runtime.ready", &mut seen3);
    send_msg(
        &mut stdin3,
        "o-2",
        &HostToRuntime::SessionList { limit: None },
    );
    let listed = until(&pump3, "session.listed", &mut seen3);
    let row = listed
        .payload
        .get("items")
        .and_then(|i| i.as_array())
        .and_then(|items| {
            items
                .iter()
                .find(|it| it.get("id").and_then(|v| v.as_str()) == Some(sid))
        })
        .unwrap_or_else(|| panic!("清单应含该会话: {}", listed.payload));
    assert_eq!(
        row.get("modelOverride").and_then(|m| m.as_str()),
        Some(target),
        "切换应落库 agent_session.model_override: {row}"
    );
    drop(stdin3);
    let _ = child3.kill();
    let _ = child3.wait();
}

/// 进程级端到端·消息回退（2026-12-03 工作台消息编辑重发）：两轮问答 →
/// session.rollback 删第 0 条用户消息及其后全部事件 → session.history 断言
/// 已截断（items 空）→ 新 user.message 后网关请求体断言：本轮输入在场、
/// 被回退的用户消息与回答**均不在场**（模型上下文确已回退，仅对话历史回退、
/// 文件不动）
#[test]
fn e2e_rollback_truncates_history_and_context() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("foo.txt"), "hello runtime").unwrap();

    // 网关剧本（栈：pop 顺序与请求相反）+ 请求体捕获。三轮纯文本：前两轮
    // 是被回退的问答，第三轮是回退后重问
    let mk_round = |answer: &str| {
        format!(
            "{}{}{}",
            sse_line(format!(r#"{{"choices":[{{"delta":{{"content":"{answer}"}}}}]}}"#).as_str()),
            sse_line(
                r#"{"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":80,"completion_tokens":12}}"#
            ),
            sse_line("[DONE]")
        )
    };
    let script = Arc::new(Mutex::new(vec![
        mk_round("第三轮回答"),
        mk_round("第二轮回答内容"),
        mk_round("第一轮回答内容"),
    ]));
    let captured: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(vec![]));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    {
        let script = Arc::clone(&script);
        let captured = Arc::clone(&captured);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { break };
                let Some(resp) = script.lock().unwrap().pop() else {
                    break;
                };
                match read_http_request_body(&mut s) {
                    Ok(body) => captured.lock().unwrap().push(body),
                    Err(_) => continue,
                }
                write_sse(&mut s, &resp);
            }
        });
    }

    let mut child: Child = Command::new(env!("CARGO_BIN_EXE_bbrt"))
        .env("BBC_RT_DATA_DIR", tmp.path())
        .env("BBC_RT_GATEWAY", format!("http://127.0.0.1:{port}"))
        .env("BBC_RT_TOKEN", "e2e-token")
        .current_dir(tmp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("拉起 bbrt 进程");
    let mut stdin = child.stdin.take().unwrap();
    let pump = spawn_line_pump(child.stdout.take().unwrap());
    let mut seen: Vec<Envelope> = vec![];

    send_msg(
        &mut stdin,
        "h-1",
        &HostToRuntime::Initialize {
            protocol_version: 1,
            capabilities: vec!["session".into()],
            data_dir: tmp.path().to_string_lossy().into_owned(),
            proxy_config: None,
        },
    );
    let _ = until(&pump, "initialize.result", &mut seen);
    let _ = until(&pump, "runtime.ready", &mut seen);
    send_msg(
        &mut stdin,
        "h-2",
        &HostToRuntime::SessionStart {
            session_id: "sess-e2e-rb".into(),
            workspace: tmp.path().to_string_lossy().into_owned(),
            mode: bbrt_protocol::PermissionMode::Ask,
            model: None,
            skills: vec![],
            history_ref: None,
            title: None,
            unattended: false,
            origin: None,
            conv_id: None,
            conv_type: None,
        },
    );
    let _ = until(&pump, "session.ready", &mut seen);

    // 两轮问答，各自等收口（stream.done + state(idle)）
    for (id, q) in [
        ("h-3", "第一问：读一下 foo.txt"),
        ("h-4", "第二问：继续深入"),
    ] {
        send_msg(
            &mut stdin,
            id,
            &HostToRuntime::UserMessage {
                session_id: "sess-e2e-rb".into(),
                text: q.into(),
                attachments: vec![],
                slash: None,
                thinking: None,
            },
        );
        let done = until(&pump, "stream.done", &mut seen);
        assert_eq!(
            done.payload.get("finishReason").and_then(|f| f.as_str()),
            Some("stop")
        );
        let idle = until(&pump, "session.state", &mut seen);
        assert_eq!(
            idle.payload.get("state").and_then(|s| s.as_str()),
            Some("idle")
        );
    }
    // 基线：第二轮请求含前两轮全部交换（上下文正常累积）
    {
        let bodies = captured.lock().unwrap().clone();
        assert_eq!(bodies.len(), 2, "两轮各一次模型请求");
        assert!(
            bodies[1].contains("第一问"),
            "第二轮请求应含第一问: {}",
            bodies[1]
        );
        assert!(
            bodies[1].contains("第一轮回答内容"),
            "第二轮请求应含第一轮回答: {}",
            bodies[1]
        );
    }

    // 回退第 0 条用户消息及其后全部
    send_msg(
        &mut stdin,
        "h-5",
        &HostToRuntime::SessionRollback {
            session_id: "sess-e2e-rb".into(),
            user_index: 0,
            expect_text: "第一问：读一下 foo.txt".into(),
        },
    );
    let rb = until(&pump, "session.rollback.result", &mut seen);
    assert_eq!(
        rb.payload.get("sessionId").and_then(|s| s.as_str()),
        Some("sess-e2e-rb")
    );

    // 历史投影已截断：items 为空
    send_msg(
        &mut stdin,
        "h-6",
        &HostToRuntime::SessionHistory {
            session_id: "sess-e2e-rb".into(),
        },
    );
    let hist = until(&pump, "session.history.result", &mut seen);
    assert!(
        hist.payload
            .get("items")
            .and_then(|i| i.as_array())
            .is_some_and(|a| a.is_empty()),
        "回退后历史应为空: {}",
        hist.payload
    );

    // 回退后重问：请求体不含被回退交换
    send_msg(
        &mut stdin,
        "h-7",
        &HostToRuntime::UserMessage {
            session_id: "sess-e2e-rb".into(),
            text: "重问：读一下 foo.txt".into(),
            attachments: vec![],
            slash: None,
            thinking: None,
        },
    );
    let done = until(&pump, "stream.done", &mut seen);
    assert_eq!(
        done.payload.get("finishReason").and_then(|f| f.as_str()),
        Some("stop")
    );
    let idle = until(&pump, "session.state", &mut seen);
    assert_eq!(
        idle.payload.get("state").and_then(|s| s.as_str()),
        Some("idle")
    );
    {
        let bodies = captured.lock().unwrap().clone();
        assert_eq!(bodies.len(), 3, "回退后重问应再发一次请求");
        let req = &bodies[2];
        assert!(req.contains("重问"), "本轮输入应在场: {req}");
        assert!(!req.contains("第一问"), "被回退的用户消息不得在场: {req}");
        assert!(!req.contains("第二问"), "被回退的第二问不得在场: {req}");
        assert!(
            !req.contains("第一轮回答内容"),
            "被回退的回答不得在场: {req}"
        );
        assert!(
            !req.contains("第二轮回答内容"),
            "被回退的第二轮回答不得在场: {req}"
        );
    }

    let _ = child.kill();
    let _ = child.wait();
}

/// 进程级端到端·历史回传形态（2026-12-05）：第一步上游给思考 + 工具调用 → 第二步
/// 请求体（真实 RT 进程经 AigwClient 发出的线上字节）里 assistant 消息带
/// reasoning_content 原文与工具调用的真实 arguments，工具结果归属 id 是裸调用 id。
/// 此前思考不入史、arguments 回放为空串：模型每一步看到的「自己的历史」既没有
/// 思考也没有参数（GLM 交错思考要求工具结果连同 reasoning_content 一并回传）
#[test]
fn e2e_history_replays_reasoning_and_tool_arguments() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("foo.txt"), "hello runtime").unwrap();

    let round1 = format!(
        "{}{}{}{}{}",
        sse_line(
            r#"{"choices":[{"delta":{"reasoning_content":"先读 foo.txt 再回答"}}]}"#
        ),
        sse_line(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call-r1","type":"function","function":{"name":"read_file","arguments":""}}]}}]}"#
        ),
        sse_line(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"path\":\"foo.txt\"}"}}]}}]}"#
        ),
        sse_line(
            r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":42,"completion_tokens":7},"model":"glm-5.4"}"#
        ),
        sse_line("[DONE]")
    );
    // 收尾正文 ≥ 40 字：避开 D42 汇报缺失兜底追加的一轮提醒（与回传形态无关）
    let round2 = format!(
        "{}{}{}",
        sse_line(
            r#"{"choices":[{"delta":{"content":"文件 foo.txt 的内容是 hello runtime；已经读完，没有其它待办事项，本轮到此结束。"}}]}"#
        ),
        sse_line(
            r#"{"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":80,"completion_tokens":12},"model":"glm-5.4"}"#
        ),
        sse_line("[DONE]")
    );
    let script = Arc::new(Mutex::new(vec![round2, round1]));
    let captured: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(vec![]));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    {
        let script = Arc::clone(&script);
        let captured = Arc::clone(&captured);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { break };
                let Some(resp) = script.lock().unwrap().pop() else {
                    break;
                };
                match read_http_request_body(&mut s) {
                    Ok(body) => captured.lock().unwrap().push(body),
                    Err(_) => continue,
                }
                write_sse(&mut s, &resp);
            }
        });
    }

    let mut child: Child = Command::new(env!("CARGO_BIN_EXE_bbrt"))
        .env("BBC_RT_DATA_DIR", tmp.path())
        .env("BBC_RT_GATEWAY", format!("http://127.0.0.1:{port}"))
        .env("BBC_RT_TOKEN", "e2e-token")
        .current_dir(tmp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("拉起 bbrt 进程");
    let mut stdin = child.stdin.take().unwrap();
    let pump = spawn_line_pump(child.stdout.take().unwrap());
    let mut seen: Vec<Envelope> = vec![];

    send_msg(
        &mut stdin,
        "h-1",
        &HostToRuntime::Initialize {
            protocol_version: 1,
            capabilities: vec!["session".into()],
            data_dir: tmp.path().to_string_lossy().into_owned(),
            proxy_config: None,
        },
    );
    let _ = until(&pump, "initialize.result", &mut seen);
    let _ = until(&pump, "runtime.ready", &mut seen);
    send_msg(
        &mut stdin,
        "h-2",
        &HostToRuntime::SessionStart {
            session_id: "sess-e2e-replay".into(),
            workspace: tmp.path().to_string_lossy().into_owned(),
            mode: bbrt_protocol::PermissionMode::Ask,
            model: None,
            skills: vec![],
            history_ref: None,
            title: None,
            unattended: false,
            origin: None,
            conv_id: None,
            conv_type: None,
        },
    );
    let _ = until(&pump, "session.ready", &mut seen);
    send_msg(
        &mut stdin,
        "h-3",
        &HostToRuntime::UserMessage {
            session_id: "sess-e2e-replay".into(),
            text: "读一下 foo.txt".into(),
            attachments: vec![],
            slash: None,
            thinking: None,
        },
    );
    let tc = until(&pump, "tool.call", &mut seen);
    assert_eq!(
        tc.payload.get("tool").and_then(|t| t.as_str()),
        Some("read_file")
    );
    // 此前已消费 turn 起点的 state(running)；下一条 state 即回合收口
    let idle = until(&pump, "session.state", &mut seen);
    assert_eq!(
        idle.payload.get("state").and_then(|s| s.as_str()),
        Some("idle")
    );

    let bodies = captured.lock().unwrap().clone();
    assert_eq!(bodies.len(), 2, "一步工具调用 + 一步收尾，恰好两次模型请求");
    assert!(
        !bodies[0].contains("reasoning_content"),
        "首个请求没有历史可回传: {}",
        bodies[0]
    );
    let req = &bodies[1];
    assert!(
        req.contains(r#""reasoning_content":"先读 foo.txt 再回答""#),
        "第二步请求应回传上一步思考原文: {req}"
    );
    assert!(
        req.contains(r#""arguments":"{\"path\":\"foo.txt\"}""#),
        "历史工具调用应带真实参数（此前回放为空串）: {req}"
    );
    assert!(
        req.contains(r#""id":"call-r1","name":"read_file""#),
        "工具调用声明在场: {req}"
    );
    assert!(
        req.contains(r#""toolCallId":"call-r1""#),
        "工具结果归属 id 应为裸调用 id: {req}"
    );
    assert!(
        !req.contains("read_file:call-r1"),
        "归属 id 不再带工具名前缀（须与 tool_calls[].id 逐字相等）: {req}"
    );

    let _ = child.kill();
    let _ = child.wait();
}

/// 进程级端到端·模型上下文窗口通报（2026-12-05）：model.context_window 是 NTF，
/// 入口 match 末尾有通配臂——漏接会被静默吞掉（压缩阈值悄悄回落 128k、无任何
/// 报错），只能在进程级测。断言口径=stderr 的 [budget] 留痕：按直达引用解析的
/// 即时生效；按上游回报名解析的在会话还没响应过时不采信
#[test]
fn e2e_model_context_window_notification_takes_effect() {
    let tmp = tempfile::tempdir().unwrap();
    // 本用例不发消息，网关应零请求：空剧本
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    serve_mock_gateway(listener, Arc::new(Mutex::new(vec![])));

    let mut child: Child = Command::new(env!("CARGO_BIN_EXE_bbrt"))
        .env("BBC_RT_DATA_DIR", tmp.path())
        .env("BBC_RT_GATEWAY", format!("http://127.0.0.1:{port}"))
        .env("BBC_RT_TOKEN", "e2e-token")
        .current_dir(tmp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("拉起 bbrt 进程");
    let mut stdin = child.stdin.take().unwrap();
    let pump = spawn_line_pump(child.stdout.take().unwrap());
    // stderr 逐行转进通道（[budget] 留痕在此）
    let (err_tx, err_rx) = std::sync::mpsc::channel::<String>();
    {
        let stderr = child.stderr.take().unwrap();
        thread::spawn(move || {
            use std::io::BufRead;
            for line in std::io::BufReader::new(stderr).lines() {
                let Ok(line) = line else { break };
                if err_tx.send(line).is_err() {
                    break;
                }
            }
        });
    }
    let wait_log = |needle: &str| -> String {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            match err_rx.recv_timeout(left.max(Duration::from_millis(50))) {
                Ok(line) if line.contains(needle) => return line,
                Ok(_) => continue,
                Err(e) => panic!("等 stderr「{needle}」失败: {e}"),
            }
        }
    };
    let mut seen: Vec<Envelope> = vec![];

    send_msg(
        &mut stdin,
        "h-1",
        &HostToRuntime::Initialize {
            protocol_version: 1,
            capabilities: vec!["session".into()],
            data_dir: tmp.path().to_string_lossy().into_owned(),
            proxy_config: None,
        },
    );
    let _ = until(&pump, "initialize.result", &mut seen);
    let _ = until(&pump, "runtime.ready", &mut seen);
    // 通报先于 session.start 到达：进待套用表，装载时套用
    send_msg(
        &mut stdin,
        "h-2",
        &HostToRuntime::ModelContextWindow {
            session_id: "sess-e2e-win".into(),
            model: "glm-5.4".into(),
            context_window: 1_048_576,
            source: bbrt_protocol::ContextWindowSource::Ref,
        },
    );
    send_msg(
        &mut stdin,
        "h-3",
        &HostToRuntime::SessionStart {
            session_id: "sess-e2e-win".into(),
            workspace: tmp.path().to_string_lossy().into_owned(),
            mode: bbrt_protocol::PermissionMode::Ask,
            model: Some("p:3:glm-5.4".into()),
            skills: vec![],
            history_ref: None,
            title: None,
            unattended: false,
            origin: None,
            conv_id: None,
            conv_type: None,
        },
    );
    let _ = until(&pump, "session.ready", &mut seen);
    let applied = wait_log("[budget] session=sess-e2e-win");
    assert!(
        applied.contains("工作窗口 1024k") && applied.contains("直达引用") && applied.contains("会话装载时生效"),
        "装载时应套用装载前通报的窗口: {applied}"
    );

    // 已装载但还没响应过：按上游回报名解析的不采信
    send_msg(
        &mut stdin,
        "h-4",
        &HostToRuntime::ModelContextWindow {
            session_id: "sess-e2e-win".into(),
            model: "glm-4.7".into(),
            context_window: 200 * 1024,
            source: bbrt_protocol::ContextWindowSource::Upstream,
        },
    );
    let rejected = wait_log("未采信");
    assert!(
        rejected.contains("session=sess-e2e-win") && rejected.contains("glm-4.7"),
        "未响应过的会话不应采信上游回报名来源的窗口: {rejected}"
    );

    let _ = child.kill();
    let _ = child.wait();
}
