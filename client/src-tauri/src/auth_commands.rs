//! 认证宿主命令（D28 批0/Q0）：稳定设备号生成与持久化；登录态钥匙串托管（Q0-1）。
//! did 是普通标识非机密 → 存固定总入口 ~/.baobaochat/device-id 明文（三次收正
//! 2026-11-27：appData 不再存放业务数据；旧 app_config_dir 的 device-id 首读迁移，
//! did 变更会连坐 refresh token 设备绑定，一次文件搬运换零重登）。
//! 全部声明 `(async)`（2026-11-23 登录卡死修复）：钥匙串/文件 IO 不占主线程——
//! 同步命令会在 WebView2 主线程内联执行，Credential Manager RPC 慢时整窗冻结。

use std::fs;
use tauri::Manager;

fn device_id_path() -> Result<std::path::PathBuf, String> {
    Ok(crate::workspace_root::entry_root().join("device-id"))
}

/// 稳定设备号（Q0-3）：首启生成 uuid v4 落 ~/.baobaochat/device-id，此后跨启动复用同一值。
/// 三处消费：登录/refresh 的 did 绑定（03 §2.2）、WS 连接认证、OBO agent_session_id 归因前缀。
#[tauri::command(async)]
pub fn device_id(app: tauri::AppHandle) -> Result<String, String> {
    let path = device_id_path()?;
    if let Some(v) = fs::read_to_string(&path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        return Ok(v);
    }
    // 旧位置迁移（三次收正：appData → ~/.baobaochat）
    if let Ok(old) = app
        .path()
        .app_config_dir()
        .map_err(|e| format!("配置目录不可用: {e}"))
        .map(|d| d.join("device-id"))
    {
        if let Some(v) = fs::read_to_string(&old)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::write(&path, &v);
            return Ok(v);
        }
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("目录创建失败: {e}"))?;
    }
    let did = uuid::Uuid::new_v4().to_string();
    fs::write(&path, &did).map_err(|e| format!("写入失败: {e}"))?;
    Ok(did)
}

// ── 登录态钥匙串托管（D28 批0/Q0-1）─────────────────────────────────────────
// refresh token 唯一落盘点：服务端只存哈希、本机只存 OS 钥匙串（禁止 localStorage，
// D01 §12.2-5）。「长期登录」= 30 天滑动窗口内启动免密（03 §2.3）；一次性轮换下
// 收到新值即由前端第一时间回写——轮换后崩溃的极小窗口会触发服务端重放检测（全下线
// 重登），属既定安全语义而非缺陷。

fn keyring_entry() -> Result<keyring::Entry, String> {
    keyring::Entry::new("com.baobaochat.auth", "refresh-token")
        .map_err(|e| format!("钥匙串不可用: {e}"))
}

/// 钥匙串后端自检（2026-11-27）：keyring 未开本平台 feature 时是内存 mock——写入随
/// Entry 析构丢失、不报错，表现为「重启必重登、密钥重启即丢」（此前自 D22 起即如此
/// 而无人察觉）。启动期用一次「写入→换 Entry 读回→删除」往返探测，mock 或钥匙串
/// 不可用则打告警；只让缺陷可见，不改变行为。返回是否可用
pub fn keyring_self_check() -> bool {
    const PROBE: &str = "self-test";
    let ok = (|| -> Option<bool> {
        let entry = keyring::Entry::new("com.baobaochat.auth", PROBE).ok()?;
        entry.set_password("probe").ok()?;
        // 必须换一个新 Entry 读：mock 的「持久化」只在原对象内
        let back = keyring::Entry::new("com.baobaochat.auth", PROBE)
            .ok()?
            .get_password()
            .ok();
        let _ = entry.delete_credential(); // 只要写入成功就清探测条目，读回失败也不残留
        Some(back.as_deref() == Some("probe"))
    })()
    .unwrap_or(false);
    if !ok {
        eprintln!(
            "[bbc-keyring] 警告：系统钥匙串不可用或为内存 mock（keyring 未启用本平台原生 feature）\
             ——refresh token 与插件/MCP 密钥不会持久化，重启需重新登录"
        );
    }
    ok
}

/// 登录/刷新成功后保存 refresh token（与插件/MCP 钥匙串 service 分离，互不影响）
#[tauri::command(async)]
pub fn auth_save_login(refresh_token: String) -> Result<(), String> {
    keyring_entry()?
        .set_password(&refresh_token)
        .map_err(|e| format!("写入失败: {e}"))
}

/// 启动恢复读取（无凭据返回 None；钥匙串不可用等错误显式上抛）
#[tauri::command(async)]
pub fn auth_load_login() -> Result<Option<String>, String> {
    match keyring_entry()?.get_password() {
        Ok(v) if !v.is_empty() => Ok(Some(v)),
        Ok(_) => Ok(None),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(format!("读取失败: {e}")),
    }
}

/// 登出弃凭据（显式登出调用；恢复失败也由前端调用——过期/吊销/重放均弃）
#[tauri::command(async)]
pub fn auth_clear_login() -> Result<(), String> {
    match keyring_entry()?.delete_credential() {
        Ok(()) => Ok(()),
        Err(keyring::Error::NoEntry) => Ok(()), // 无凭据视为已清
        Err(e) => Err(format!("清除失败: {e}")),
    }
}
