//! MCP 工具目录缓存（2026-12-31）：「MCP 当下连不上」不应把工具从工具面整片抹掉。
//! 覆盖：成功发现→目录落盘；断连/连接失败→`list_tools` 回落目录；调用报错带原因与指引；
//! reconfigure 移除 server 时目录同步清理。

use std::sync::Arc;

use bbrt_mcp::{
    connect_error_hint, no_token, McpClient, McpError, McpServerConfig, PolicyFilter,
    TransportConfig,
};

fn catalog_file(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "bbrt-mcp-catalog-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("catalog.json")
}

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

/// 连不上的同名 server（不存在的命令）：同名配置、连接必失败
fn unreachable_server_cfg() -> McpServerConfig {
    McpServerConfig {
        name: "fake".into(),
        transport: TransportConfig::Stdio {
            command: "/nonexistent-bbrt-mcp-server-xyz".into(),
            args: vec![],
            env: vec![],
        },
        audience: None,
        meta: None,
    }
}

#[test]
fn catalog_falls_back_when_server_disconnected() {
    let path = catalog_file("fallback");
    // 1) 先连上真 server：发现成功 → 目录落盘
    let (client, results) = McpClient::connect_with_catalog(
        &[fake_server_cfg()],
        no_token(),
        Arc::new(Vec::new),
        Some(path.clone()),
    );
    assert!(results.iter().all(|(_, r)| r.is_ok()), "{results:?}");
    let tools = client.list_tools(&PolicyFilter::default());
    assert_eq!(tools.len(), 3, "首次发现 3 个工具");
    let saved = std::fs::read_to_string(&path).expect("目录应落盘");
    assert!(saved.contains("mcp.fake.echo"), "{saved}");

    // 2) 同一目录、同名 server 但连不上：list_tools 回落缓存目录（工具不消失）
    let (down, results) = McpClient::connect_with_catalog(
        &[unreachable_server_cfg()],
        no_token(),
        Arc::new(Vec::new),
        Some(path.clone()),
    );
    assert!(results.iter().all(|(_, r)| r.is_err()), "{results:?}");
    let tools = down.list_tools(&PolicyFilter::default());
    let names: Vec<&str> = tools.iter().map(|t| t.full_name.as_str()).collect();
    assert!(
        names.contains(&"mcp.fake.echo"),
        "断连期间应回落目录：{names:?}"
    );
    assert_eq!(tools.len(), 3, "缓存目录 3 工具全在");

    // 3) 断连原因与调用指引：inventory 带 last_error；调用报错含原因与「可行动」提示
    let inv = down.inventory();
    assert!(!inv[0].connected);
    assert!(inv[0].last_error.is_some(), "应记最近一次连接失败原因");
    match down.call("mcp.fake.echo", serde_json::json!({})) {
        Err(McpError::Call(msg)) => {
            assert!(msg.contains("当前未连通"), "{msg}");
            assert!(msg.contains("自动重试") || msg.contains("重试"), "{msg}");
        }
        other => panic!("未连通应报 Err：{other:?}"),
    }
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

/// reconfigure 移除 server（卸载/禁用插件）→ 目录同步清理并落盘，旧工具不复活
#[test]
fn catalog_pruned_on_reconfigure() {
    let path = catalog_file("prune");
    let (client, _) = McpClient::connect_with_catalog(
        &[fake_server_cfg()],
        no_token(),
        Arc::new(Vec::new),
        Some(path.clone()),
    );
    let _ = client.list_tools(&PolicyFilter::default());
    assert!(std::fs::read_to_string(&path)
        .unwrap()
        .contains("mcp.fake.echo"));

    client.reconfigure(vec![]);
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(
        !saved.contains("mcp.fake.echo"),
        "已移除 server 的目录应清掉: {saved}"
    );
    assert!(client.list_tools(&PolicyFilter::default()).is_empty());
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

/// 连接失败原因 → 提示分类：401/403 归「需先 SSO 登录」、超时/不可达归「自动重连」
#[test]
fn connect_error_hint_classifies_auth_and_unreachable() {
    assert!(connect_error_hint("连接失败: MCP 网关 HTTP 401: unauthorized").contains("SSO"));
    assert!(connect_error_hint("连接失败: MCP 网关 HTTP 403").contains("SSO"));
    assert!(connect_error_hint("连接失败: Operation timed out (os error 60)").contains("不可达"));
    assert!(connect_error_hint("连接失败: Connection refused").contains("不可达"));
    assert!(connect_error_hint("连接失败: 别的什么错").contains("自动重试"));
}
