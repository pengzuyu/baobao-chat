//! bbrt-mcp 集成测试：拉起测试专用 stdio server（CARGO_BIN_EXE），
//! 全链路验证 initialize→list_tools→call 的命名空间/风险级/身份注入/策略过滤。

use std::sync::Arc;

use bbrt_mcp::{no_token, McpClient, McpError, McpServerConfig, PolicyFilter, TransportConfig};

fn fake_server_cfg() -> McpServerConfig {
    McpServerConfig {
        name: "fake".into(),
        transport: TransportConfig::Stdio {
            command: env!("CARGO_BIN_EXE_mcp-fake-server").into(),
            args: vec![],
            env: vec![],
        },
        audience: None,
        meta: None,
    }
}

/// 握手→发现：3 工具命名空间化；风险级默认 Medium、x-bbc-risk 声明 High。
#[test]
fn initialize_and_discover_namespaced_tools() {
    let (client, results) = McpClient::connect(&[fake_server_cfg()], no_token(), std::sync::Arc::new(Vec::new));
    assert!(
        results.iter().all(|(_, r)| r.is_ok()),
        "fake server 应连接成功: {results:?}"
    );

    let tools = client.list_tools(&PolicyFilter::default());
    let names: Vec<&str> = tools.iter().map(|t| t.full_name.as_str()).collect();
    assert_eq!(
        names,
        vec!["mcp.fake.echo", "mcp.fake.risky_op", "mcp.fake.fail_probe"]
    );
    let echo = &tools[0];
    assert_eq!(echo.risk, bbrt_protocol::RiskLevel::Medium, "缺省风险级=中");
    let risky = &tools[1];
    assert_eq!(
        risky.risk,
        bbrt_protocol::RiskLevel::High,
        "x-bbc-risk 声明应生效"
    );
}

/// stdio 传输恒匿名（D38 拍板 8：stdio 无跨网络边界，永不需要令牌——
/// audience 恒 None，_meta.bbcObo 不再注入；HTTP 统一身份注入见 mcp_http_test）。
#[test]
fn stdio_call_has_no_identity_injection() {
    let tokens: Arc<dyn Fn(&str) -> Option<String> + Send + Sync> =
        Arc::new(|_: &str| Some("tok-42".into()));
    let (client, _) = McpClient::connect(&[fake_server_cfg()], tokens, std::sync::Arc::new(Vec::new));

    let out = client
        .call("mcp.fake.echo", serde_json::json!({"text": "你好"}))
        .unwrap();
    // 即便令牌提供者有票：stdio 无受众声明 → 不注入（echo 回显 obo:none）
    assert_eq!(out.text, "echo:你好 obo:none");
    assert!(!out.is_error);
}

/// 用户「停止」（2026-12-14）：取消旗置位即不等响应（此前 stdio 调用不看旗，
/// 要等 30s 超时）；迟到的响应按乱序入缓冲，不串到后续请求
#[test]
fn call_cancellable_stops_waiting_on_flag() {
    let (client, results) = McpClient::connect(&[fake_server_cfg()], no_token(), std::sync::Arc::new(Vec::new));
    assert!(results.iter().all(|(_, r)| r.is_ok()), "{results:?}");
    let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let setter = {
        let flag = Arc::clone(&flag);
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            flag.store(true, std::sync::atomic::Ordering::Relaxed);
        })
    };
    let started = std::time::Instant::now();
    let err = client
        .call_cancellable(
            "mcp.fake.slow_echo",
            serde_json::json!({"text": "x"}),
            Some(&flag),
        )
        .unwrap_err();
    assert!(matches!(err, McpError::Cancelled(_)), "{err:?}");
    setter.join().unwrap();
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "置旗后应立即放弃等待，实际 {:?}",
        started.elapsed()
    );
    // 迟到的 slow_echo 回包（id 配对不上）入缓冲：后续请求照常配对
    let out = client.call("mcp.fake.echo", serde_json::json!({"text": "after"})).unwrap();
    assert_eq!(out.text, "echo:after obo:none");
}

/// 归因身份（act）：call_as 携带 expert 归因（bbcAct 注入——fake server 不回显，仅验通路不炸）。
#[test]
fn call_with_expert_attribution() {
    let (client, _) = McpClient::connect(&[fake_server_cfg()], no_token(), std::sync::Arc::new(Vec::new));
    let out = client
        .call_as(
            "mcp.fake.echo",
            serde_json::json!({"text": "x"}),
            "expert:corp.ppt-maker:run-1",
        )
        .unwrap();
    assert!(out.text.starts_with("echo:x"));
}

/// MCP 语义：业务失败 = isError 结果（非 JSON-RPC error）；未知工具 = JSON-RPC error。
#[test]
fn is_error_semantics_vs_rpc_error() {
    let (client, _) = McpClient::connect(&[fake_server_cfg()], no_token(), std::sync::Arc::new(Vec::new));

    let out = client
        .call("mcp.fake.fail_probe", serde_json::json!({}))
        .unwrap();
    assert!(out.is_error, "业务失败应是 isError=true 的正常回包");
    assert!(!out.text.is_empty());

    // 工具名存在但 server 侧 method 未知 → 走 JSON-RPC error（Err）
    // （fake server 对已知 method 内的未知工具名返回 isError，此处验证的是
    //  client 对不存在 server 的拒绝路径）
    let err = client
        .call("mcp.不存在.echo", serde_json::json!({}))
        .unwrap_err();
    assert!(
        matches!(err, McpError::Call(_)),
        "未连接 server 应拒绝: {err}"
    );
}

/// 策略过滤：禁用 server → 工具不可见（策略作用于发现层，调用层不复查——
/// 注册表注入时已被过滤，未注册名走 8002）。
#[test]
fn policy_disables_server() {
    let (client, _) = McpClient::connect(&[fake_server_cfg()], no_token(), std::sync::Arc::new(Vec::new));
    let policy = PolicyFilter::new(vec!["fake".into()]);
    assert!(client.list_tools(&policy).is_empty(), "禁用后不应发现工具");
    // 不过滤的名单照常发现
    assert_eq!(client.list_tools(&PolicyFilter::default()).len(), 3);
}

/// 动态重配（D22 §5.3 / D26 OQ-3 收口）：connect 空表 → reconfigure 追加
/// fake → list_tools 懒补连发现工具；再 reconfigure 移除 → 断开不可见。
/// 这是"装插件后 agent 看得见工具"的连接层前提（注册表热重建在 bbrt-tools）。
#[test]
fn reconfigure_adds_and_removes_servers() {
    let (client, results) = McpClient::connect(&[], no_token(), std::sync::Arc::new(Vec::new));
    assert!(results.is_empty());

    // 追加：reconfigure 只更新配置表（不连接），list_tools 入口懒补连
    client.reconfigure(vec![fake_server_cfg()]);
    let tools = client.list_tools(&PolicyFilter::default());
    let names: Vec<&str> = tools.iter().map(|t| t.full_name.as_str()).collect();
    assert_eq!(
        names,
        vec!["mcp.fake.echo", "mcp.fake.risky_op", "mcp.fake.fail_probe"],
        "懒补连后应可发现新 server 工具"
    );

    // 追加的 server 可直接调用
    let out = client
        .call("mcp.fake.echo", serde_json::json!({"text": "热"}))
        .unwrap();
    assert_eq!(out.text, "echo:热 obo:none");

    // 移除：配置表清空 → 连接断开 → 不可见不可调
    client.reconfigure(vec![]);
    assert!(client.list_tools(&PolicyFilter::default()).is_empty());
    let err = client
        .call("mcp.fake.echo", serde_json::json!({"text": "x"}))
        .unwrap_err();
    assert!(matches!(err, McpError::Call(_)), "移除后应拒绝: {err}");
}

/// 连接失败与不支持传输：单 server 失败不阻塞（降级语义）。
#[test]
fn connect_failures_degrade() {
    // 不存在的命令 → Connect 错误
    let bad = McpServerConfig {
        name: "bad".into(),
        transport: TransportConfig::Stdio {
            command: "/nonexistent/bbrt-mcp-server".into(),
            args: vec![],
            env: vec![],
        },
        audience: None,
        meta: None,
    };
    let (client, results) = McpClient::connect(&[bad], no_token(), std::sync::Arc::new(Vec::new));
    assert!(matches!(results[0].1, Err(McpError::Connect(_))));
    assert!(client.list_tools(&PolicyFilter::default()).is_empty());

    // HTTP 传输：闭端口 → Connect 错误（HTTP 传输已实现，见 mcp_http_test）
    let http = McpServerConfig {
        name: "gw".into(),
        transport: TransportConfig::Http {
            base_url: "http://127.0.0.1:1/mcp".into(), // 端口 1 无监听
            headers: vec![],
            audience: None,
        },
        audience: None,
        meta: None,
    };
    let (_, results) = McpClient::connect(&[http], no_token(), std::sync::Arc::new(Vec::new));
    assert!(matches!(results[0].1, Err(McpError::Connect(_))));
}

/// 退避：同一 server 连续失败后不再每轮重试——装插件会连推多轮装配/
/// 发现，此前每轮都重吃一次完整握手超时（2026-12-15 超时根治）
#[test]
fn failed_server_backs_off() {
    let bad = McpServerConfig {
        name: "bad".into(),
        transport: TransportConfig::Stdio {
            command: "/nonexistent/bbrt-mcp-server".into(),
            args: vec![],
            env: vec![],
        },
        audience: None,
        meta: None,
    };
    let (client, _) = McpClient::connect(&[bad], no_token(), std::sync::Arc::new(Vec::new));
    // 构造期连接失败不计退避 → 首次补连真的重试一次
    let first = client.connect_missing();
    assert_eq!(first.len(), 1, "首次补连应真的重试: {first:?}");
    assert!(first[0].1.is_err());
    // 已进 15s 退避期 → 后续补连直接跳过，不再吃握手
    assert!(client.connect_missing().is_empty(), "退避期内不应再重试");
}

/// 在飞去重：同一 server 已有线程在连时，第二个入口不重复拉起、也不等待
/// ——连接在表锁外做（RT 主线因此不会被 30s 握手拖住）
#[cfg(unix)]
#[test]
fn concurrent_connect_is_deduplicated() {
    let slow = McpServerConfig {
        name: "slow".into(),
        transport: TransportConfig::Stdio {
            command: "/bin/sh".into(),
            args: vec!["-c".into(), "sleep 2".into()],
            env: vec![],
        },
        audience: None,
        meta: None,
    };
    let (client, _) = McpClient::connect(&[], no_token(), std::sync::Arc::new(Vec::new));
    let client = Arc::new(client);
    client.reconfigure(vec![slow]);
    let bg = Arc::clone(&client);
    let h = std::thread::spawn(move || bg.connect_missing());
    std::thread::sleep(std::time::Duration::from_millis(300));
    let t0 = std::time::Instant::now();
    assert!(
        client.connect_missing().is_empty(),
        "在飞去重：第二个入口应跳过"
    );
    assert!(
        t0.elapsed() < std::time::Duration::from_secs(1),
        "第二个入口不应等待握手"
    );
    let _ = h.join().expect("后台补连线程");
}
