//! 事件中心命令层（D48 §4）：源/规则配置读写、webhook secret 轮换、收件箱、
//! 测试事件注入。全部 per-user（host.user_data_dir() 现取——D40 跟随切换）。

use serde_json::{json, Value};
use std::sync::Arc;
use tauri::State;

use crate::agent_bridge::AgentHost;
use crate::event_ingress::EventCenter;

type Host<'a> = State<'a, Arc<AgentHost>>;
type Center<'a> = State<'a, Arc<EventCenter>>;

fn user_dir_of(host: &AgentHost) -> Result<std::path::PathBuf, String> {
    host.user_data_dir()
}

/// 配置读（sources + rules + listen）
#[tauri::command(async)]
pub fn event_config_get(host: Host, center: Center<'_>) -> Result<Value, String> {
    let ud = user_dir_of(&host)?;
    Ok(center.config_json(&ud))
}

/// 配置写（sources + rules；listen 变更重启应用生效）
#[tauri::command(async)]
pub fn event_config_set(
    host: Host,
    center: Center<'_>,
    config: Value,
) -> Result<(), String> {
    let ud = user_dir_of(&host)?;
    center.set_config(&ud, &config)
}

/// webhook secret 轮换（生成随机串写 secrets.env；明文仅此一次返回——抄到平台侧）
#[tauri::command(async)]
pub fn event_secret_rotate(
    host: Host,
    center: Center<'_>,
    source: String,
) -> Result<Value, String> {
    let ud = user_dir_of(&host)?;
    let secret = center.rotate_secret(&ud, &source)?;
    Ok(json!({ "secret": secret, "envKey": format!("{}_WEBHOOK_SECRET", source.to_ascii_uppercase().replace('-', "_")) }))
}

/// 收件箱（尾部 N 条，时间倒序）
#[tauri::command(async)]
pub fn event_inbox_list(
    host: Host,
    center: Center<'_>,
    limit: Option<u32>,
) -> Result<Value, String> {
    let ud = user_dir_of(&host)?;
    Ok(json!({ "items": center.inbox_list(&ud, limit.unwrap_or(50).min(500) as usize) }))
}

/// 测试事件注入（走完整管道：鉴权用当前 secret——未配置报错提示先轮换）
#[tauri::command(async)]
pub fn event_fire_test(
    host: Host,
    center: Center<'_>,
    source: String,
) -> Result<Value, String> {
    let ud = user_dir_of(&host)?;
    center.fire_test(&host, &ud, &source)
}

/// 监听地址（事件中心展示 webhook URL 拼接用）
#[tauri::command(async)]
pub fn event_listen_addr(host: Host, center: Center<'_>) -> Result<String, String> {
    let ud = user_dir_of(&host)?;
    Ok(center.listen_addr(&ud))
}

/// 源 secret 确保存在（缺失才生成；明文仅新建这一次返回，已有不回读）。
/// 自定义源「起名即出 secret」一步到位
#[tauri::command(async)]
pub fn event_source_secret_ensure(
    host: Host,
    center: Center<'_>,
    source: String,
) -> Result<Value, String> {
    let ud = user_dir_of(&host)?;
    center.ensure_secret(&ud, &source)
}

/// 本机候选地址（事件中心拼真实 webhook URL：不用再让人自己找 IP）。
/// 原生枚举不开 socket（unix getifaddrs / Windows GetAdaptersAddresses——UDP 探测在
/// Windows/macOS 防火墙下会弹授权）；按真实掩码判「与编译期注入的 BBC 服务端同网段」
/// （webhook 推送方与之同内网概率最高）并排前；末位恒补 127.0.0.1
#[tauri::command(async)]
pub fn event_host_addrs(host: Host, center: Center<'_>) -> Result<Value, String> {
    let ud = user_dir_of(&host)?;
    let listen = center.listen_addr(&ud);
    let gw_host = gateway_host_of(host.gateway_url());
    let addrs = crate::event_ingress::local_host_addrs(gw_host.as_deref())
        .into_iter()
        .map(|a| json!({ "ip": a.ip, "name": a.name, "sameSubnet": a.same_subnet_as_gateway, "loopback": a.loopback }))
        .collect::<Vec<_>>();
    Ok(json!({
        "listen": listen,
        "port": listen.rsplit(':').next().unwrap_or(""),
        "gatewayHost": gw_host,
        "addrs": addrs,
    }))
}

/// 网关 URL → host（去掉 scheme/path；IP 字面量才可用于选路探测，域名返回 None）
fn gateway_host_of(gateway: &str) -> Option<String> {
    let rest = gateway
        .strip_prefix("http://")
        .or_else(|| gateway.strip_prefix("https://"))
        .unwrap_or(gateway);
    let authority = rest.split('/').next().unwrap_or("");
    let host = authority.split(':').next().unwrap_or(authority);
    if host.split('.').all(|s| s.parse::<u8>().is_ok()) && host.contains('.') {
        Some(host.to_string())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::gateway_host_of;

    #[test]
    fn 网关host解析_仅IP字面量() {
        assert_eq!(
            gateway_host_of("http://172.16.105.109:30808").as_deref(),
            Some("172.16.105.109")
        );
        assert_eq!(gateway_host_of("https://bbc.example.com"), None);
        assert_eq!(gateway_host_of("http://localhost:8080"), None);
        assert_eq!(gateway_host_of("http://127.0.0.1:8080").as_deref(), Some("127.0.0.1"));
    }
}
