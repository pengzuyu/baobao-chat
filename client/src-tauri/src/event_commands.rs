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
