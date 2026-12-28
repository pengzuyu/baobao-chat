//! 插件本地落盘命令层（D22 §5.1/§5.2 / 批次 L2）：
//! 前端 fflate 解压后逐文件 base64 传输；本层只做**路径安全与落盘**——
//! zip slip 防线（../·绝对路径·反斜杠全拒 + 目录注入字符校验）、总量上限、
//! plugin-state.json（enabled/activeVersion）管理与安装冲突检测。
//! 完整组件校验在服务端发布时（Go 校验器）；装配（skills/MCP）随 L3。
//!
//! 落盘布局（D22 §5.1；D40 起落当前用户数据目录 u-{uid} 下——换账号互不可见）：
//!   {dataDir}/u-{uid}/eco/plugins/{plugin_id}/{version}/...   版本目录（多版本共存）
//!   {dataDir}/u-{uid}/eco/plugins/{plugin_id}/plugin-state.json
//! 用户配置（声明键值）2026-12-27 起统一住 {dataDir}/u-{uid}/eco/secrets.env
//! （CONFIG/SECRET 同池，D22 §6.1 追记）——本目录不再有 config.json

use base64::Engine as _;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tauri::State;

use crate::plugin_ui::ChangeEmitter;

use crate::agent_bridge::AgentHost;

type Host<'a> = State<'a, Arc<AgentHost>>;

/// 包体上限（非 UI 档；D47 §3.3 Rust 原生二进制插件多目标同包后与服务端 big tier
/// 同档 32MB——服务端小档包体仍 10MB、前端安装预检同口径，这里是落盘兜底）
const PLUGIN_MAX_BYTES: usize = 32 << 20;
/// 单文件上限（非 UI 档）：Rust 原生二进制 3-8 MB（D47 §3.3）放行，SKILL.md/命令/
/// 专家/server.js 远小于此；服务端小档单文件读到 10MB 截止（plugin_validate.go）
const PLUGIN_FILE_MAX_BYTES: usize = 8 << 20;
/// 带界面插件（清单 views 非空）的放宽上限（D45 §4，与服务端带视图一档一致）
const PLUGIN_MAX_BYTES_UI: usize = 32 << 20;
const PLUGIN_FILE_MAX_BYTES_UI: usize = 16 << 20;
/// 视图图标上限（与服务端一致）
const PLUGIN_ICON_MAX_BYTES: usize = 64 << 10;
/// 本机 README 读取上限（与服务端 PluginMaxReadmeBytes 一致，D39：超限不读不截断）
const PLUGIN_README_MAX_BYTES: usize = 64 << 10;

/// 前端传输单元（content_b64 = 文件内容 base64）
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginFile {
    path: String,
    content_b64: String,
}

/// id 合法性（与服务端 rePluginID 同口径：小写字母数字 . _ -，字母数字开头 ≤64）
pub(crate) fn valid_plugin_id(id: &str) -> bool {
    let n = id.len();
    if n == 0 || n > 64 {
        return false;
    }
    let mut chars = id.chars();
    let first = chars.next().unwrap();
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return false;
    }
    id.chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '_' || c == '-')
}

/// 语义化版本（x.y.z 数字段）
pub(crate) fn valid_version(v: &str) -> bool {
    let parts: Vec<&str> = v.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 8 && p.chars().all(|c| c.is_ascii_digit()))
}

/// 条目内路径安全（zip slip 三拒 + 长度）
fn safe_rel_path(p: &str) -> bool {
    !p.is_empty() && p.len() <= 255 && !p.starts_with('/') && !p.contains("..") && !p.contains('\\')
}

fn plugin_root(host: &Host, plugin_id: &str) -> Result<PathBuf, String> {
    if !valid_plugin_id(plugin_id) {
        return Err(format!("plugin_id 非法: {plugin_id}"));
    }
    Ok(host
        .user_data_dir()?
        .join("eco")
        .join("plugins")
        .join(plugin_id))
}

pub(crate) fn read_state(root: &Path) -> Value {
    match fs::read_to_string(root.join("plugin-state.json")) {
        Ok(s) => serde_json::from_str(&s).unwrap_or_else(|_| json!({})),
        Err(_) => json!({}),
    }
}

/// 原子落盘：先写同目录临时文件再 rename 覆盖。此前 state/config 直接覆盖写——
/// 恰在写入瞬间崩溃留下半截 JSON，`read_state` 回退空对象，插件显示为未安装
/// （版本目录都还在）；rename 在同一卷上是原子的，最坏只多一个 .tmp
fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    if let Err(e) = fs::write(&tmp, bytes) {
        eprintln!("[bbc-plugin] write_atomic write {tmp:?} 失败: {e}");
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp, path) {
        eprintln!("[bbc-plugin] write_atomic rename {tmp:?} → {path:?} 失败: {e}");
        return Err(e);
    }
    Ok(())
}

pub(crate) fn write_state(root: &Path, state: &Value) -> Result<(), String> {
    fs::create_dir_all(root).map_err(|e| format!("目录创建失败: {e}"))?;
    let body = serde_json::to_string_pretty(state).map_err(|e| e.to_string())?;
    write_atomic(&root.join("plugin-state.json"), body.as_bytes())
        .map_err(|e| format!("state 写入失败 {}: {e}", root.join("plugin-state.json").display()))
}

/// 激活成功后清理非 active 的版本目录（历史版本 + 中途失败留下的半成品）。
/// 没有回滚入口，旧目录留存只占磁盘，半成品还会被 `installed_versions` 数进
/// 「共 N 版」；config.json 与 state 在插件根不受影响。失败只告警（下次升级再清）
pub(crate) fn gc_stale_versions(root: &Path, active: &str) -> Vec<String> {
    let mut removed = Vec::new();
    let Ok(rd) = fs::read_dir(root) else {
        return removed;
    };
    for entry in rd.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let fname = entry.file_name();
        let Some(name) = fname.to_str() else {
            continue;
        };
        if name == active || !valid_version(name) {
            continue;
        }
        match fs::remove_dir_all(&dir) {
            Ok(()) => removed.push(name.to_string()),
            Err(e) => crate::hlog!("[bbc-plugin] 旧版本目录清理失败 {dir:?}: {e}"),
        }
    }
    removed
}

/// 单条目落盘（D47 §3.3）：`bin/` 首段目录下的文件置 0755——Rust 原生二进制插件的
/// stdio server 落这里；前端 fflate 解压不带 mode、`fs::write` 缺省 0644，不补执行位
/// Unix 下装上即 EACCES。按目录约定判（zip 结构不动），其余文件维持缺省；Windows
/// 不看执行位，忽略
fn write_entry(ver_dir: &Path, rel: &str, bytes: &[u8]) -> std::io::Result<()> {
    let dest = ver_dir.join(rel);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&dest, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if rel.split('/').next() == Some("bin") {
            fs::set_permissions(&dest, fs::Permissions::from_mode(0o755))?;
        }
    }
    Ok(())
}

/// 写入一个版本的全部文件并激活（D22 §5.2 安装/更新：先落版本目录、
/// 全部成功才切 activeVersion——中途失败 state 不动，旧版不受影响）。
/// finalize=false 只写文件（大批次分传的中间批）；缺省 true=写完切版。
#[tauri::command(async)]
pub fn plugin_write_files(
    host: Host,
    plugin_id: String,
    version: String,
    files: Vec<PluginFile>,
    finalize: Option<bool>,
    with_ui: Option<bool>,
    app: tauri::AppHandle,
) -> Result<Value, String> {
    if !valid_version(&version) {
        return Err(format!("version 非法（x.y.z）: {version}"));
    }
    if files.is_empty() {
        return Err("文件清单为空".into());
    }
    // 落盘上限按带不带界面分档（D45 §4）：带视图的包 32MB / 单文件 16MB，否则 32MB / 8MB。
    // 带不带取自服务端清单快照 components.ui > 0——前端分批传文件时每批都带同一值
    let (max_pkg, max_file) = if with_ui.unwrap_or(false) {
        (PLUGIN_MAX_BYTES_UI, PLUGIN_FILE_MAX_BYTES_UI)
    } else {
        (PLUGIN_MAX_BYTES, PLUGIN_FILE_MAX_BYTES)
    };
    let mut total = 0usize;
    for f in &files {
        if !safe_rel_path(&f.path) {
            return Err(format!("包内路径非法（zip slip）: {}", f.path));
        }
        total += f.content_b64.len();
    }
    if total > max_pkg * 2 {
        return Err(format!("包体超限（>{})", max_pkg >> 20) + "MB");
    }
    let root = plugin_root(&host, &plugin_id)?;
    let ver_dir = root.join(&version);
    fs::create_dir_all(&ver_dir).map_err(|e| format!("版本目录创建失败: {e}"))?;
    for f in files {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&f.content_b64)
            .map_err(|e| format!("文件 {} base64 解码失败: {e}", f.path))?;
        if bytes.len() > max_file {
            return Err(format!("单文件超限（>{}MB）: {}", max_file >> 20, f.path));
        }
        write_entry(&ver_dir, &f.path, &bytes)
            .map_err(|e| format!("文件写入失败 {}: {e}", f.path))?;
    }
    // 全量落盘成功 → 激活该版（enabled 不动；保留 config）→ 装配推送（L3：
    // mcp.config 全量 + tools.reload{plugin}；失败仅告警——落盘已成功，
    // RT 侧重启后由 ready 重推兜底）→ 专家翻译同步（L5：agents/*.md →
    // eco/experts/plugin_{id}_*.yaml）
    if finalize.unwrap_or(true) {
        // 环境变量名冲突检测（2026-12-27 拍板）：本包契约键撞其它已装插件
        // 声明键或保留名 → 拒装（作者改名重发）。激活前拦截——版本目录已落盘
        // 但 state 未动，属既有「中途失败」语义
        check_config_key_conflicts(
            root.parent().expect("插件目录必有 eco/plugins 父目录"),
            &plugin_id,
            &ver_dir,
        )?;
        let mut state = read_state(&root);
        state["activeVersion"] = json!(version);
        // D53：必填配置没填就不激活（首次安装与「等配置」态都按当下重算）——
        // 避免「装完显示已启用、工具却调不到」；填齐后 plugin_write_config 自动启用
        let missing = host
            .user_data_dir()
            .ok()
            .map(|ud| {
                let pool: HashMap<String, String> = crate::agent_bridge::read_secrets_env(
                    &ud.join("eco/secrets.env"),
                )
                .into_iter()
                .collect();
                missing_required(&ver_dir, &pool)
            })
            .unwrap_or_default();
        let pending = state
            .get("activationPending")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if state.get("enabled").is_none() || pending {
            state["enabled"] = json!(missing.is_empty());
            if missing.is_empty() {
                if let Some(obj) = state.as_object_mut() {
                    obj.remove("activationPending");
                }
            } else {
                state["activationPending"] = json!(true);
            }
        }
        write_state(&root, &state)?;
        // D47 §2：插件数据目录（版本无关——升级/重装不丢运行数据）
        fs::create_dir_all(root.join("data"))
            .map_err(|e| format!("数据目录创建失败: {e}"))?;
        let stale = gc_stale_versions(&root, &version);
        if !stale.is_empty() {
            crate::hlog!(
                "[bbc-plugin] {plugin_id} 激活 v{version}，已清理旧版本目录: {}",
                stale.join(", ")
            );
        }
        sync_plugin_experts(&root, &plugin_id);
        if let Err(e) = host.push_mcp_assembly() {
            crate::hlog!("[bbc-plugin] 装配推送失败（降级，重启会话后生效）: {e}");
        }
        // 视图注册表据此重取（D45 §5.1）
        let _ = app.emit_changed(&plugin_id, "install");
        return Ok(json!({
            // D53：装完是否即启用（缺必填=false，前端据此直接弹配置框）
            "activated": state.get("enabled").and_then(Value::as_bool).unwrap_or(true),
            "configMissing": missing,
        }));
    }
    Ok(json!({ "activated": true }))
}

/// keep_config=true 的卸载目录操作：删全部版本目录与 state 骨架，保留
/// data/（D47 §2：插件运行数据版本无关，重装即恢复；配置住 secrets.env 恒
/// 保留——keep_config 现只关乎 data/）
fn remove_versions_keep_state(root: &Path) -> Result<(), String> {
    for v in installed_versions(root) {
        fs::remove_dir_all(root.join(&v)).map_err(|e| format!("版本目录删除失败 {v}: {e}"))?;
    }
    let _ = fs::remove_file(root.join("plugin-state.json"));
    Ok(())
}

/// state 是否为平台内置插件（bundled 标记由 bundled_plugins.rs 对账时写入）
pub(crate) fn is_bundled(root: &Path) -> bool {
    read_state(root)
        .get("bundled")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// 平台内置插件守门（2026-12-27 拍板：不可禁用/不可卸载）：守在壳侧——前端
/// 藏按钮之外，任何 IPC 入口都挡住
pub(crate) fn guard_bundled(root: &Path, action: &str) -> Result<(), String> {
    if is_bundled(root) {
        Err(format!("平台内置插件不可{action}（随客户端升级自动更新）"))
    } else {
        Ok(())
    }
}

/// 卸载（2026-12-27 收敛）：keep_config=true 保留 data/（插件运行数据版本
/// 无关——重装即恢复任务记录类状态），只删版本目录与 state 骨架；配置住
/// secrets.env 恒保留（键是用户环境事实，重装免重填）；false 连 data/ 一并清除
#[tauri::command(async)]
pub fn plugin_remove_local(
    host: Host,
    plugin_id: String,
    keep_config: bool,
    app: tauri::AppHandle,
) -> Result<(), String> {
    let root = plugin_root(&host, &plugin_id)?;
    if !root.exists() {
        return Ok(()); // 幂等
    }
    guard_bundled(&root, "卸载")?;
    if keep_config {
        remove_versions_keep_state(&root)?;
    } else {
        fs::remove_dir_all(&root).map_err(|e| format!("目录删除失败: {e}"))?;
    }
    remove_plugin_experts(&host, &plugin_id);
    if let Err(e) = host.push_mcp_assembly() {
        crate::hlog!("[bbc-plugin] 装配推送失败（降级，重启会话后生效）: {e}");
    }
    let _ = app.emit_changed(&plugin_id, "remove");
    Ok(())
}

/// 启用/禁用（禁用=装配剔除与专家翻译移除；目录与配置不动）。
/// 启用前置：必填配置没填就拒（D53「没配好不许激活」）；禁用永不拦
#[tauri::command(async)]
pub fn plugin_set_enabled(
    host: Host,
    plugin_id: String,
    enabled: bool,
    app: tauri::AppHandle,
) -> Result<(), String> {
    let root = plugin_root(&host, &plugin_id)?;
    if !root.exists() {
        return Err("插件未安装".into());
    }
    if !enabled {
        guard_bundled(&root, "禁用")?;
    }
    if enabled {
        let state = read_state(&root);
        let ver_dir = root.join(
            state
                .get("activeVersion")
                .and_then(Value::as_str)
                .unwrap_or(""),
        );
        let pool: HashMap<String, String> = host
            .user_data_dir()
            .map(|ud| {
                crate::agent_bridge::read_secrets_env(&ud.join("eco/secrets.env"))
                    .into_iter()
                    .collect()
            })
            .unwrap_or_default();
        let missing = missing_required(&ver_dir, &pool);
        if !missing.is_empty() {
            return Err(format!("必填配置未填写：{}", missing.join("、")));
        }
    }
    apply_enabled(&host, &app, &plugin_id, enabled)
}

/// 启用/禁用落地（门禁之后）：写标志 → 专家翻译 → 装配重推 → 失效通知
fn apply_enabled(
    host: &Host,
    app: &tauri::AppHandle,
    plugin_id: &str,
    enabled: bool,
) -> Result<(), String> {
    let root = plugin_root(host, plugin_id)?;
    let mut state = read_state(&root);
    state["enabled"] = json!(enabled);
    if enabled {
        // 真正启用成功才算「配置已就绪」，清掉装完留下的等待标记
        if let Some(obj) = state.as_object_mut() {
            obj.remove("activationPending");
        }
    }
    write_state(&root, &state)?;
    if enabled {
        sync_plugin_experts(&root, plugin_id);
    } else {
        remove_plugin_experts(host, plugin_id);
    }
    if let Err(e) = host.push_mcp_assembly() {
        crate::hlog!("[bbc-plugin] 装配推送失败（降级，重启会话后生效）: {e}");
    }
    let _ = app.emit_changed(plugin_id, if enabled { "enable" } else { "disable" });
    Ok(())
}

/// 配置写完后把「等必填配置」的插件重算一遍：填齐的自动启用（D53）。
/// 返回被自动启用的插件 id（前端据此提示「配置已保存，插件已启用」）
fn activate_pending(host: &Host, app: &tauri::AppHandle) -> Vec<String> {
    let mut out = Vec::new();
    let Ok(ud) = host.user_data_dir() else {
        return out;
    };
    let pool: HashMap<String, String> =
        crate::agent_bridge::read_secrets_env(&ud.join("eco/secrets.env"))
            .into_iter()
            .collect();
    let Ok(rd) = fs::read_dir(ud.join("eco/plugins")) else {
        return out;
    };
    for entry in rd.flatten() {
        let root = entry.path();
        if !root.is_dir() {
            continue;
        }
        let Some(id) = root.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let state = read_state(&root);
        if !state
            .get("activationPending")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            continue;
        }
        let Some(active) = state
            .get("activeVersion")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if !missing_required(&root.join(active), &pool).is_empty() {
            continue;
        }
        if apply_enabled(host, app, id, true).is_ok() {
            out.push(id.to_string());
        }
    }
    out
}

/// 本机已装版本目录名（x.y.z 升序；local_state 与已装清单共用）
fn installed_versions(root: &std::path::Path) -> Vec<String> {
    let mut versions: Vec<String> = Vec::new();
    if let Ok(rd) = fs::read_dir(root) {
        for entry in rd.flatten() {
            if !entry.path().is_dir() {
                continue;
            }
            if let Some(name) = entry.file_name().to_str() {
                if valid_version(name) {
                    versions.push(name.to_string());
                }
            }
        }
    }
    versions.sort();
    versions
}

/// 本地态（已安装页对照：版本线/激活版/启禁/契约键当前值——secrets.env 回读）
#[tauri::command(async)]
pub fn plugin_local_state(host: Host, plugin_id: String) -> Result<Value, String> {
    let root = plugin_root(&host, &plugin_id)?;
    if !root.exists() {
        return Ok(Value::Null);
    }
    let state = read_state(&root);
    let versions = installed_versions(&root);
    let active_version = state
        .get("activeVersion")
        .and_then(Value::as_str)
        .unwrap_or("");
    let (discovered, servers) = (!active_version.is_empty())
        .then(|| crate::agent_bridge::read_plugin_mcp_doc(&root.join(active_version)))
        .flatten()
        .map(|doc| discover_config_keys(&doc, &state))
        .unwrap_or((json!([]), json!([])));
    // 声明键值同住 secrets.env（2026-12-27 收敛）：config 只出契约键
    // （清单 bbc.config ∪ mcp 定义 ${CONFIG:key} 引用）的当前值，缺=空串
    let pool: HashMap<String, String> =
        crate::agent_bridge::read_secrets_env(&host.user_data_dir()?.join("eco/secrets.env"))
            .into_iter()
            .collect();
    let mut config = serde_json::Map::new();
    let mut contract = if active_version.is_empty() {
        Vec::new()
    } else {
        contract_keys(&root.join(active_version))
    };
    // MCP 自定义请求头的值来源键（用户自选/自填，不在清单契约里）也要回读——
    // 配置页据此判断「已填」并回填编辑框
    if let Some(map) = state.get("mcpAuth").and_then(Value::as_object) {
        for a in map.values() {
            if let Some(k) = a.get("envKey").and_then(Value::as_str) {
                if !k.is_empty() && !contract.iter().any(|c| c == k) {
                    contract.push(k.to_string());
                }
            }
        }
    }
    for k in contract {
        config.insert(k.clone(), Value::String(pool.get(&k).cloned().unwrap_or_default()));
    }
    // D53：配置弹窗的填报指引（label/description/placeholder）与必填状态
    let ver_dir = root.join(active_version);
    let decls = config_decls(&ver_dir);
    let required = required_config_keys(&ver_dir);
    let config_missing = if active_version.is_empty() {
        Vec::new()
    } else {
        missing_required(&ver_dir, &pool)
    };
    let activation = activation_state(&state, &config_missing);
    Ok(json!({
        "enabled": state.get("enabled").and_then(Value::as_bool).unwrap_or(true),
        "activeVersion": active_version,
        "versions": versions,
        "config": config,
        "configDecls": decls,
        "configRequired": required,
        "configMissing": config_missing,
        "activationState": activation,
        // 配置项自动发现（2026-11-25 拍板）：mcp 定义实际引用的 ${CONFIG:key}
        // ——清单未声明 configKeys 的插件也有配置入口（详情抽屉合并渲染）
        "discoveredConfigKeys": discovered,
        // MCP server 概览（身份开关可见性判定 + 目的地展示）
        "mcpServers": servers,
        // 平台内置插件（2026-12-27）：抽屉据此禁用启用开关、文案改「随客户端升级」
        "bundled": is_bundled(&root),
    }))
}

/// 本机已装插件清单（已安装页对账）：Agent 装配只认本机安装目录
/// （agent_bridge::assemble_mcp_servers），服务端安装记录可能缺失——数据
/// 重置、换账号、记录被清除后的本机遗留照样对 Agent 生效。页面拿本清单与
/// /eco/plugins/mine 做并集，「仅本机」条目据此可见、可禁用、可卸载。
/// 纯本地只读，不访问服务端
#[tauri::command(async)]
pub fn plugin_list_local(host: Host) -> Result<Value, String> {
    // 用户作用域（D40）：插件落盘在 u-{uid}/eco/plugins，机器级根扫不到已装插件
    Ok(Value::Array(crate::plugin_ui::merge_dev_mounts(
        scan_local_plugins(&host.user_data_dir()?.join("eco/plugins")),
    )))
}

/// 扫描 eco/plugins：合法 id 目录升序；未安装态（见 local_plugin_summary）剔除
pub(crate) fn scan_local_plugins(plugins_dir: &std::path::Path) -> Vec<Value> {
    let Ok(rd) = fs::read_dir(plugins_dir) else {
        return vec![];
    };
    // 契约键值同住 eco/secrets.env（2026-12-27 收敛）——读一次供各插件统计已填数
    let pool: HashMap<String, String> = plugins_dir
        .parent()
        .map(|eco| crate::agent_bridge::read_secrets_env(&eco.join("secrets.env")))
        .unwrap_or_default()
        .into_iter()
        .collect();
    let mut ids: Vec<String> = rd
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().to_str().map(str::to_string))
        .filter(|id| valid_plugin_id(id))
        .collect();
    ids.sort();
    ids.iter()
        .filter_map(|id| local_plugin_summary(&plugins_dir.join(id), id, Some(&pool)))
        .collect()
}

/// 单个本机插件概览：activeVersion 为空=未安装（卸载保留配置的骨架目录、
/// state 缺失或损坏）→ None。版本目录缺失仍算已装（Agent 装配不上，但用户
/// 要能看见并有入口清掉）——清单/README 降级空值。
/// pool=secrets.env 键值表（调用方读一次共享）；configTotal/configSet=契约键
/// 总数与已填数（2026-12-27 配置状态卡片直出，抽屉不再出配置区）
pub(crate) fn local_plugin_summary(
    root: &std::path::Path,
    plugin_id: &str,
    pool: Option<&HashMap<String, String>>,
) -> Option<Value> {
    let state = read_state(root);
    let active = state
        .get("activeVersion")
        .and_then(Value::as_str)
        .unwrap_or("");
    if active.is_empty() {
        return None;
    }
    let ver_dir = root.join(active);
    let contract = contract_keys(&ver_dir);
    let decls = config_decls(&ver_dir);
    let required = required_config_keys(&ver_dir);
    let (config_total, config_set, config_missing, optional_total, optional_set) = match pool {
        Some(p) => {
            let filled = |k: &str| p.get(k).is_some_and(|v| !v.trim().is_empty());
            let optional: Vec<&Value> = decls
                .iter()
                .filter(|c| !c.get("required").and_then(Value::as_bool).unwrap_or(false))
                .collect();
            (
                contract.len(),
                contract.iter().filter(|k| filled((**k).as_str())).count(),
                required
                    .iter()
                    .filter(|k| !filled((**k).as_str()))
                    .cloned()
                    .collect::<Vec<_>>(),
                optional.len(),
                optional.iter().filter(|c| filled(config_key(c))).count(),
            )
        }
        None => (0, 0, Vec::new(), 0, 0),
    };
    let activation = activation_state(&state, &config_missing);
    Some(json!({
        "pluginId": plugin_id,
        "enabled": state.get("enabled").and_then(Value::as_bool).unwrap_or(true),
        "activeVersion": active,
        "versions": installed_versions(root),
        "manifest": local_manifest(&ver_dir, plugin_id, active),
        "readme": read_local_readme(&ver_dir),
        "configTotal": config_total,
        "configSet": config_set,
        // D53：必填配置状态——configMissing 点名缺哪几个键（UI 用 configDecls
        // 查 label 显示），activationState 区分「装完等配置」与「用户手动关」
        "configDecls": decls,
        "configRequired": required,
        "configMissing": config_missing,
        "configOptionalTotal": optional_total,
        "configOptionalSet": optional_set,
        "activationState": activation,
        // 平台内置插件（bundled_plugins.rs）：前端据此出「平台内置」标签、
        // 隐藏卸载/禁用/更新入口
        "bundled": state.get("bundled").and_then(Value::as_bool).unwrap_or(false),
    }))
}

/// 清单所在目录（三目录名规范，首个带 plugin.json 者）
pub(crate) fn manifest_dir(ver_dir: &std::path::Path) -> Option<&'static str> {
    [".bbc-plugin", ".claude-plugin", ".zcode-plugin"]
        .into_iter()
        .find(|dir| ver_dir.join(dir).join("plugin.json").is_file())
}

/// 插件清单原文（manifest_dir/plugin.json；缺失或损坏=None）
pub(crate) fn read_plugin_json(ver_dir: &std::path::Path) -> Option<Value> {
    let dir = manifest_dir(ver_dir)?;
    let text = fs::read_to_string(ver_dir.join(dir).join("plugin.json")).ok()?;
    serde_json::from_str(&text).ok()
}

/// 字符串字段（非空才取）
fn non_empty(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str)
        .map(str::to_string)
        .filter(|s| !s.is_empty())
}

/// 组件目录：清单声明路径优先，缺省约定目录（同 Go 校验器 join 口径；
/// 计数与装配四处——skills 根/commands/experts——共用，此前装配侧硬编码默认
/// 目录，声明了自定义路径的插件计数对、装配不认）。
/// 声明须为包内相对路径：含 `..`、反斜杠或以 `/` 开头一律回默认目录——发布
/// 校验按包内路径匹配会拒掉这类声明，此处是装配侧最后一道（直接 join 逃出
/// 版本目录就会读到别处）
fn component_dir(raw: &Value, key: &str, default: &str) -> String {
    non_empty(raw.get(key))
        .filter(|p| !p.contains("..") && !p.contains('\\') && !p.starts_with('/'))
        .unwrap_or_else(|| default.to_string())
}

/// bbc.config 条目的 key
fn config_key(c: &Value) -> &str {
    c.get("key").and_then(Value::as_str).unwrap_or("")
}

/// 目录内文件计数（keep 判定文件名；max_depth=向下递归的目录层数，0=只认
/// 顶层）。目录不存在=0
fn count_dir_files(dir: &std::path::Path, max_depth: usize, keep: &dyn Fn(&str) -> bool) -> usize {
    let mut n = 0;
    let Ok(rd) = fs::read_dir(dir) else {
        return 0;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if max_depth > 0 {
                n += count_dir_files(&path, max_depth - 1, keep);
            }
        } else if entry.file_name().to_str().is_some_and(keep) {
            n += 1;
        }
    }
    n
}

fn is_skill_md(name: &str) -> bool {
    name == "SKILL.md"
}

fn is_md(name: &str) -> bool {
    name.ends_with(".md")
}

/// 盘上清单 → 服务端 PluginManifest 同形状（已安装页「仅本机」条目直接当
/// PluginEntry.manifest 用）。组件计数与 Go 校验器同口径：skills=SKILL.md
/// （顶层或一层子目录）、commands/agents=顶层 *.md、mcpServers=server 数、
/// hooks=声明文件或 hooks/hooks.json；身份=声明 x-bbc-auth 或引用
/// ${BBC_USER_*} 变量（authAudiences 仅取 x-bbc-auth 的 http server url）。
/// 空值字段不下发（omitempty 同语义）
pub(crate) fn local_manifest(
    ver_dir: &std::path::Path,
    plugin_id: &str,
    fallback_version: &str,
) -> Value {
    let raw = read_plugin_json(ver_dir).unwrap_or(Value::Null);
    let bbc = raw.get("bbc");
    let mcp_doc = crate::agent_bridge::read_plugin_mcp_doc(ver_dir);
    let servers = mcp_doc
        .as_ref()
        .and_then(|d| d.get("mcpServers"))
        .and_then(Value::as_object);
    let mcp_servers = servers.map_or(0, |m| m.len());
    let mut auth_audiences: Vec<String> = servers
        .into_iter()
        .flat_map(|m| m.values())
        .filter(|def| def.get("x-bbc-auth").is_some_and(|a| !a.is_null()))
        .filter_map(|def| non_empty(def.get("url")))
        .collect();
    auth_audiences.sort();
    let mcp_text = mcp_doc.map(|d| d.to_string()).unwrap_or_default();
    let uses_identity = !auth_audiences.is_empty()
        || ["${BBC_USER_TOKEN}", "${BBC_USER_ID}", "${BBC_USER_NAME}"]
            .iter()
            .any(|v| mcp_text.contains(v));
    // D50 hooks 披露：声明文件或缺省 hooks/hooks.json 解析出 事件 × matcher ×
    // 命令原文（安装确认页/详情页逐条披露；解析失败/结构非法=None 视同无 hooks）
    let hooks_declared = match non_empty(raw.get("hooks")) {
        Some(rel) => ver_dir.join(rel.trim_start_matches("./")),
        None => ver_dir.join("hooks/hooks.json"),
    };
    let hooks = hooks_declared.exists();
    let hooks_list: Vec<Value> = std::fs::read_to_string(&hooks_declared)
        .ok()
        .and_then(|text| disclose_hooks_local(&text))
        .unwrap_or_default();
    let config: Vec<&Value> = bbc
        .and_then(|b| b.get("config"))
        .and_then(Value::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    let config_keys: Vec<&str> = config
        .iter()
        .map(|c| config_key(c))
        .filter(|k| !k.is_empty())
        .collect();
    let config_secrets: Vec<&str> = config
        .iter()
        .filter(|c| c.get("type").and_then(Value::as_str) == Some("secret"))
        .map(|c| config_key(c))
        .collect();
    let skills_dir = ver_dir.join(component_dir(&raw, "skills", "skills"));
    let commands_dir = ver_dir.join(component_dir(&raw, "commands", "commands"));
    let agents_dir = ver_dir.join(component_dir(&raw, "agents", "agents"));
    let skills = count_dir_files(&skills_dir, 1, &is_skill_md);
    let commands = count_dir_files(&commands_dir, 0, &is_md);
    let agents = count_dir_files(&agents_dir, 0, &is_md);
    let mut m = json!({
        "name": non_empty(raw.get("name")).unwrap_or_else(|| plugin_id.to_string()),
        "version": non_empty(raw.get("version"))
            .unwrap_or_else(|| fallback_version.to_string()),
        "description": non_empty(raw.get("description")).unwrap_or_default(),
        "components": {
            "skills": skills,
            "mcpServers": mcp_servers,
            "commands": commands,
            "agents": agents,
            "hooks": hooks,
        },
        // D50：hooks 明细（安装确认页逐条披露；空=无 hooks）
        "hooksList": hooks_list,
        "usesIdentity": uses_identity,
    });
    // 客户端扩展块（bbc.ext）原样透传（2026-12-24「市场只管最关键的」）：本地清单
    // 与服务端快照同口径——语音包等纯 ext 包在「已安装」页与市场一致可见、可被消费。
    // 这里不做 kind 白名单；值非对象的坏块原样透传（服务端发布侧已拒，本地目录加载
    // 的调试包由消费方自己兜底）
    if let Some(ext) = bbc.and_then(|b| b.get("ext")).and_then(Value::as_object) {
        if !ext.is_empty() {
            m["components"]["ext"] = json!(ext.len());
            m["ext"] = Value::Object(ext.clone());
        }
    }
    // 界面块（D45 §4）：视图清单逐项带默认值下发，图标转 data URL（读不到就省略）。
    // 不合法的视图（缺 id / entry、落位不认识）这里直接丢——注册表只认合法项，
    // 一个坏插件不拖垮导航栏
    if let Some(ui) = bbc.and_then(|b| b.get("ui")) {
        let mut out: Vec<Value> = Vec::new();
        for v in ui
            .get("views")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let (Some(id), Some(entry)) = (non_empty(v.get("id")), non_empty(v.get("entry")))
            else {
                continue;
            };
            // 入口文件不存在（多半是开发挂载目录里写错了）→ 这条视图不出现
            if !ver_dir.join(entry.trim_start_matches("./")).is_file() {
                continue;
            }
            let placement = v.get("placement").and_then(Value::as_str).unwrap_or("nav");
            if !matches!(placement, "nav" | "dock") {
                continue;
            }
            let title = non_empty(v.get("title")).unwrap_or_else(|| id.clone());
            let mut view = json!({
                "id": id,
                "title": title,
                "placement": placement,
                "entry": entry,
                "order": v.get("order").and_then(Value::as_i64).unwrap_or(0),
                "defaultVisible": v.get("defaultVisible").and_then(Value::as_bool).unwrap_or(true),
                "nav": v.get("nav").and_then(Value::as_str).unwrap_or("auto"),
            });
            if let Some(icon) = icon_data_url(ver_dir, v.get("icon")) {
                view["iconDataUrl"] = Value::String(icon);
            }
            out.push(view);
        }
        m["components"]["ui"] = json!(out.len());
        if !out.is_empty() {
            let mut u = json!({ "views": out });
            let api = ui.get("api");
            if let Some(base) = api
                .and_then(|a| a.get("baseUrl"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                u["hasApi"] = json!(true);
                u["apiBaseUrl"] = json!(base);
                if let Some(p) = api
                    .and_then(|a| a.get("allowedPaths"))
                    .filter(|v| v.as_array().is_some_and(|a| !a.is_empty()))
                {
                    u["apiAllowedPaths"] = p.clone();
                }
                if let Some(sc) = api
                    .and_then(|a| a.get("scopes"))
                    .filter(|v| v.as_array().is_some_and(|a| !a.is_empty()))
                {
                    u["apiScopes"] = sc.clone();
                }
            }
            if let Some(allow) = ui
                .get("bbcApi")
                .and_then(|b| b.get("allow"))
                .filter(|v| v.as_array().is_some_and(|a| !a.is_empty()))
            {
                u["bbcApiAllow"] = allow.clone();
            }
            m["ui"] = u;
        }
    }
    for key in ["risk", "category", "displayName"] {
        if let Some(v) = non_empty(bbc.and_then(|b| b.get(key))) {
            m[key] = json!(v);
        }
    }
    if let Some(v) = bbc
        .and_then(|b| b.get("netAllow"))
        .filter(|v| v.as_array().is_some_and(|a| !a.is_empty()))
    {
        m["netAllow"] = v.clone();
    }
    if !config_keys.is_empty() {
        m["configKeys"] = json!(config_keys);
        m["configSecrets"] = json!(config_secrets);
    }
    // D53：声明的填报指引（label/description/placeholder）与必填标记——
    // configKeys/configSecrets 是它的两列投影，老消费方不变
    let decls = config_decls(ver_dir);
    if !decls.is_empty() {
        m["configDecls"] = json!(decls);
    }
    if !auth_audiences.is_empty() {
        m["authAudiences"] = json!(auth_audiences);
    }
    m
}

/// 视图图标 → data URL（D45 §5.1：壳在每个视图上多给一个 iconDataUrl）。
/// 只认 svg / png、≤64KB、包内相对路径；读不到或超限返回 None（前端用通用应用图标）
fn icon_data_url(ver_dir: &std::path::Path, icon: Option<&Value>) -> Option<String> {
    let rel = non_empty(icon)?;
    if !safe_rel_path(&rel) {
        return None;
    }
    let mime = match rel.rsplit('.').next()? {
        "svg" => "image/svg+xml",
        "png" => "image/png",
        _ => return None,
    };
    let bytes = fs::read(ver_dir.join(rel.trim_start_matches("./"))).ok()?;
    if bytes.len() > PLUGIN_ICON_MAX_BYTES {
        return None;
    }
    Some(format!(
        "data:{mime};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    ))
}

/// 本机 README（D39 同口径：包根优先、清单目录次之，命中即止；超限不读
/// 不截断；CRLF→LF 归一）
pub(crate) fn read_local_readme(ver_dir: &std::path::Path) -> Option<String> {
    let mut candidates = vec![ver_dir.join("README.md")];
    if let Some(dir) = manifest_dir(ver_dir) {
        candidates.push(ver_dir.join(dir).join("README.md"));
    }
    for path in candidates {
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        if bytes.len() > PLUGIN_README_MAX_BYTES {
            return None;
        }
        return Some(String::from_utf8_lossy(&bytes).replace("\r\n", "\n"));
    }
    None
}

/// mcp 定义扫描（配置项自动发现 + server 概览）：
/// - `${CONFIG:key}` 占位递归收集；出现在 headers → secret=true（值进请求头），
///   其余（env/args/url）secret=false；同名取并集
/// - server 概览：name/kind/url（stdio 缺 url——command 不是网络目的地）/
///   stdio 的 command+args（原始定义，含 `${CONFIG:key}` 占位不含真值——用户
///   据此审查插件将在本机执行什么；env 不列：作者硬编码的值无审查价值，
///   用户配置的值另在配置表单）；身份声明态；**有效认证态**（2026-12-27：
///   用户显式选择优先，未选择按作者声明/旧开关推导——配置页据此出三选一）
fn discover_config_keys(doc: &Value, state: &Value) -> (Value, Value) {
    let mut keys: Vec<Value> = Vec::new();
    let mut servers: Vec<Value> = Vec::new();
    let Some(map) = doc.get("mcpServers").and_then(Value::as_object) else {
        return (Value::Array(vec![]), Value::Array(vec![]));
    };
    // 旧插件级开关（2026-11-25）——仅作未配置时的默认推导输入，新 UI 不再写它
    let use_identity = state
        .get("useIdentity")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    for (name, def) in map {
        let kind = if def.get("url").is_some() {
            "http"
        } else {
            "stdio"
        };
        let command = def
            .get("command")
            .and_then(Value::as_str)
            .map(str::to_string);
        let args: Vec<String> = def
            .get("args")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        // 身份已声明（装配层恒注入统一身份，无需用户开关）：显式 x-bbc-auth
        // 或 headers 含 ${BBC_USER_TOKEN} 占位（配置值引用经装配归一的等价形态
        // 同样算——装配后 headers 落盘态由 discover 复扫，此处看作者原始声明）
        let auth_declared = def.get("x-bbc-auth").is_some()
            || def
                .get("headers")
                .and_then(Value::as_object)
                .is_some_and(|m| {
                    m.values()
                        .any(|v| v.to_string().contains("${BBC_USER_TOKEN}"))
                });
        // 按目的地分组（通用配置页分区：headers→认证、env→环境变量、其余→基础）
        let mut env_keys = Vec::new();
        let mut hdr_keys = Vec::new();
        if let Some(env) = def.get("env") {
            collect_config_key_names(env, &mut env_keys);
        }
        if let Some(hdr) = def.get("headers") {
            collect_config_key_names(hdr, &mut hdr_keys);
        }
        let mut all_keys = Vec::new();
        collect_config_key_names(def, &mut all_keys);
        let other_keys: Vec<String> = all_keys
            .into_iter()
            .filter(|k| !env_keys.contains(k) && !hdr_keys.contains(k))
            .collect();
        let auth = crate::agent_bridge::effective_mcp_auth(
            &crate::agent_bridge::auth_probe(def),
            state.get("mcpAuth").and_then(|m| m.get(name)),
            use_identity,
        );
        servers.push(json!({
            "name": name,
            "kind": kind,
            "url": def.get("url").cloned().unwrap_or(Value::Null),
            "authDeclared": auth_declared,
            "auth": auth,
            "command": command,
            "args": args,
            "configEnv": env_keys,
            "configHeaders": hdr_keys,
            "configOther": other_keys,
        }));
        // headers 值先收（secret=true），其余值后收（secret=false）——同名 headers 优先
        for (secret, node) in [(true, def.get("headers")), (false, Some(def))] {
            let Some(node) = node else { continue };
            collect_config_keys(node, secret, &mut keys);
        }
    }
    (Value::Array(keys), Value::Array(servers))
}

/// 递归收集 `${CONFIG:key}` 的 key 名（去重保序；分组用——带 secret 标记的完整
/// 收集见 collect_config_keys）
fn collect_config_key_names(node: &Value, out: &mut Vec<String>) {
    match node {
        Value::String(text) => {
            let mut rest = text.as_str();
            while let Some(start) = rest.find("${CONFIG:") {
                let after = &rest[start + "${CONFIG:".len()..];
                let Some(end) = after.find('}') else { break };
                let key = &after[..end];
                if !key.is_empty() && !out.iter().any(|k| k == key) {
                    out.push(key.to_string());
                }
                rest = &after[end + 1..];
            }
        }
        Value::Array(a) => a.iter().for_each(|v| collect_config_key_names(v, out)),
        Value::Object(m) => m.values().for_each(|v| collect_config_key_names(v, out)),
        _ => {}
    }
}

/// 递归收集字符串值中的 `${CONFIG:key}`（BTreeMap 语义由后续排序保证稳定；
/// 同 key 以首次写入的 secret 标记为准——headers 分支先扫即优先）
fn collect_config_keys(node: &Value, secret: bool, out: &mut Vec<Value>) {
    match node {
        Value::String(text) => {
            let mut rest = text.as_str();
            while let Some(start) = rest.find("${CONFIG:") {
                let after = &rest[start + "${CONFIG:".len()..];
                let Some(end) = after.find('}') else { break };
                let key = &after[..end];
                if !key.is_empty() && !out.iter().any(|k| k["key"] == Value::String(key.into())) {
                    out.push(json!({ "key": key, "secret": secret }));
                }
                rest = &after[end + 1..];
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_config_keys(item, secret, out);
            }
        }
        Value::Object(map) => {
            for v in map.values() {
                collect_config_keys(v, secret, out);
            }
        }
        _ => {}
    }
}

/// 契约键 = 清单 bbc.config[].key ∪ mcp 定义 ${CONFIG:key} 引用（去重保序）。
/// 配置页渲染取值（plugin_local_state）与安装冲突检测共用
fn contract_keys(ver_dir: &std::path::Path) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if let Some(m) = read_plugin_json(ver_dir) {
        if let Some(arr) = m["bbc"]["config"].as_array() {
            for c in arr {
                let k = config_key(c).to_string();
                if !k.is_empty() && !out.contains(&k) {
                    out.push(k);
                }
            }
        }
    }
    if let Some(doc) = crate::agent_bridge::read_plugin_mcp_doc(ver_dir) {
        collect_config_key_names(&doc, &mut out);
    }
    out
}

/// 配置项声明完整形态（D53）：清单 `bbc.config[]` 原样透传——key/label/type/
/// required/description/placeholder 由插件作者声明，宿主不解释内容
pub(crate) fn config_decls(ver_dir: &std::path::Path) -> Vec<Value> {
    read_plugin_json(ver_dir)
        .and_then(|m| m["bbc"]["config"].as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter(|c| !config_key(c).is_empty())
        .collect()
}

/// 必填键（`bbc.config[].required == true`）：只认作者显式声明的——mcp 定义里的
/// `${CONFIG:key}` 引用只代表「插件要用这个键」，不代表「没它就跑不起来」（D53）
pub(crate) fn required_config_keys(ver_dir: &std::path::Path) -> Vec<String> {
    config_decls(ver_dir)
        .iter()
        .filter(|c| c.get("required").and_then(Value::as_bool).unwrap_or(false))
        .map(|c| config_key(c).to_string())
        .collect()
}

/// 必填键里还没填的（值缺失或 trim 后为空），保持声明顺序
pub(crate) fn missing_required(
    ver_dir: &std::path::Path,
    pool: &HashMap<String, String>,
) -> Vec<String> {
    required_config_keys(ver_dir)
        .into_iter()
        .filter(|k| pool.get(k).map_or(true, |v| v.trim().is_empty()))
        .collect()
}

/// 激活态三态（D53）：`config_missing`=装完在等必填配置（不是用户关的）、
/// `ready`=已启用、`disabled`=用户手动关的
fn activation_state(state: &Value, missing: &[String]) -> &'static str {
    let pending = state
        .get("activationPending")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if pending && !missing.is_empty() {
        return "config_missing";
    }
    if state
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(true)
    {
        "ready"
    } else {
        "disabled"
    }
}

/// 保留名（防撞沙箱与装配注入的系统变量；BBC_ 前缀=平台身份/编译期注入保留段）
fn reserved_config_key(k: &str) -> bool {
    k.starts_with("BBC_") || matches!(k, "PATH" | "HOME" | "TMPDIR" | "USER" | "SHELL")
}

/// 环境变量名冲突检测（2026-12-27 拍板）：本包契约键撞「其它已装插件的同源键」
/// 或保留名 → 拒装，由插件作者调整变量名后重新发布安装。用户经 secret_set /
/// 配置页写进 secrets.env 的自由值不算冲突（键是用户环境事实，装上即绑定）
pub(crate) fn check_config_key_conflicts(
    plugins_dir: &std::path::Path,
    self_id: &str,
    ver_dir: &std::path::Path,
) -> Result<(), String> {
    let own = contract_keys(ver_dir);
    if own.is_empty() {
        return Ok(());
    }
    let reserved: Vec<&String> = own.iter().filter(|k| reserved_config_key(k)).collect();
    if !reserved.is_empty() {
        return Err(format!(
            "环境变量名保留（{}）——由插件作者调整变量名后重新发布安装",
            reserved.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("、")
        ));
    }
    let mut conflicts: Vec<String> = Vec::new();
    if let Ok(rd) = fs::read_dir(plugins_dir) {
        let mut ids: Vec<String> = rd
            .flatten()
            .filter(|e| e.path().is_dir())
            .filter_map(|e| e.file_name().to_str().map(str::to_string))
            .filter(|id| valid_plugin_id(id) && id != self_id)
            .collect();
        ids.sort();
        for id in ids {
            let base = plugins_dir.join(&id);
            let state = read_state(&base);
            let Some(ver) = state
                .get("activeVersion")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            for k in contract_keys(&base.join(ver)) {
                if own.contains(&k) && !conflicts.iter().any(|c| c.starts_with(&format!("{k}（"))) {
                    conflicts.push(format!("{k}（已由插件 {id} 声明）"));
                }
            }
        }
    }
    if conflicts.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "环境变量名冲突：{}——由插件作者调整变量名后重新发布安装",
            conflicts.join("、")
        ))
    }
}

/// 写用户配置（2026-12-27 收敛）：声明键值统一合并写用户级 secrets.env——
/// CONFIG 与 SECRET 同池（装配查同一张表），skill 沙箱全量透传白拿；
/// 提交空串=撤销（删键，同旧 secret 撤销口径）。钥匙串链退役（D47 决策 1 执行完）
///
/// 返回 `autoEnabled`：本次写完后因必填填齐而被自动启用的插件 id（D53）
///
/// MCP 认证（2026-12-27 拍板）：`mcp_auth` = 本次提交的每 server 认证选择
/// （identity/header/none），写 plugin-state.json 后即时重推装配。认证是显式
/// 选择——缺 mode（或 header 模式缺点名/值来源）直接拒绝保存；它**不进**必填
/// 项计数（那只算环境变量/声明配置项）
#[tauri::command(async)]
pub fn plugin_write_config(
    host: Host,
    plugin_id: Option<String>,
    values: HashMap<String, String>,
    mcp_auth: Option<Value>,
    app: tauri::AppHandle,
) -> Result<Value, String> {
    if let Some(auth) = &mcp_auth {
        validate_mcp_auth(auth)?;
    }
    if let (Some(id), Some(auth)) = (&plugin_id, &mcp_auth) {
        let root = plugin_root(&host, id)?;
        if root.exists() {
            let mut state = read_state(&root);
            state["mcpAuth"] = auth.clone();
            write_state(&root, &state)?;
        }
    }
    let eco = host.user_data_dir()?.join("eco");
    fs::create_dir_all(&eco).map_err(|e| format!("目录创建失败: {e}"))?;
    merge_secrets_env(&eco.join("secrets.env"), &values)?;
    // D53：填齐了必填项的「装完待配置」插件自动启用（少一次开关点击）
    let auto_enabled = activate_pending(&host, &app);
    // 配置变更 → 装配重推（CONFIG:* 已静态进 wire）
    if let Err(e) = host.push_mcp_assembly() {
        crate::hlog!("[bbc-plugin] 配置变更装配重推失败（降级，重启会话后生效）: {e}");
    }
    Ok(json!({ "autoEnabled": auto_enabled }))
}

fn validate_mcp_auth(auth: &Value) -> Result<(), String> {
    let Some(map) = auth.as_object() else {
        return Err("MCP 认证配置格式非法".into());
    };
    for (server, a) in map {
        match a.get("mode").and_then(Value::as_str).unwrap_or("") {
            "identity" | "none" => {}
            "header" => {
                if a.get("headerName")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .is_empty()
                {
                    return Err(format!("MCP「{server}」的请求头名称不能为空"));
                }
                if a.get("envKey")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .is_empty()
                {
                    return Err(format!("MCP「{server}」还没选凭据值"));
                }
            }
            _ => return Err(format!("MCP「{server}」还没选择认证方式")),
        }
    }
    Ok(())
}

/// secrets.env 合并写多键：保留注释与顺序、有则原位覆盖无则尾部追加、
/// 空串值=删键。解析/渲染/原子写语义与 agent/crates/bbrt-sec/src/secrets.rs
/// **同源锁定**（壳不依赖 agent crates 的独立实现），改动须两处同步
fn merge_secrets_env(path: &Path, values: &HashMap<String, String>) -> Result<(), String> {
    let existing = fs::read_to_string(path).unwrap_or_default();
    let mut remaining: HashMap<&String, &String> = values.iter().collect();
    let mut out_lines: Vec<String> = Vec::new();
    for line in existing.lines() {
        match line_key(line) {
            Some(k) if values.contains_key(&k) => {
                let v = &values[&k];
                if !v.is_empty() {
                    out_lines.push(render_env_line(&k, v));
                }
                remaining.remove(&k);
            }
            _ => out_lines.push(line.to_string()),
        }
    }
    let mut fresh: Vec<(&String, &String)> =
        remaining.into_iter().filter(|(_, v)| !v.is_empty()).collect();
    if !fresh.is_empty() {
        fresh.sort_by(|a, b| a.0.cmp(b.0));
        if let Some(last) = out_lines.last() {
            let t = last.trim();
            if !t.is_empty() && !t.starts_with('#') {
                out_lines.push(String::new());
            }
        }
        for (k, v) in fresh {
            out_lines.push(render_env_line(k, v));
        }
    }
    let mut out = out_lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    atomic_write_secrets(path, &out)
}

/// 行的键名（同 bbrt-sec parse_line：export 前缀、键名字符集；注释/非法行=None）
fn line_key(line: &str) -> Option<String> {
    let t = line.trim();
    if t.is_empty() || t.starts_with('#') {
        return None;
    }
    let body = t.strip_prefix("export ").unwrap_or(t);
    let eq = body.find('=')?;
    let key = body[..eq].trim();
    if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    Some(key.to_string())
}

/// `KEY=value` 渲染（同 bbrt-sec render_line：含空格/#/空值加双引号）
fn render_env_line(key: &str, value: &str) -> String {
    if value.contains(' ') || value.contains('#') || value.is_empty() {
        format!("{key}=\"{value}\"")
    } else {
        format!("{key}={value}")
    }
}

/// 原子写 0600（同 bbrt-sec atomic_write：同目录临时文件 + rename）
fn atomic_write_secrets(path: &Path, text: &str) -> Result<(), String> {
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("凭据路径非法")?;
    let tmp = path.with_file_name(format!(".{file_name}.tmp-{}", std::process::id()));
    fs::write(&tmp, text).map_err(|e| format!("凭据文件写入失败: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("凭据文件替换失败: {e}")
    })
}

// ── L5：命令清单与专家翻译（D22 §2）──

/// 解析 `---` 围栏 frontmatter（行级键值；与 bbrt skills.rs 同取向）。
/// 返回 (键值表, 正文)；无围栏=(空表, 全文)
fn split_frontmatter(text: &str) -> (Vec<(String, String)>, String) {
    let t = text.trim_start_matches('\u{feff}').trim();
    let Some(rest) = t.strip_prefix("---") else {
        return (vec![], t.to_string());
    };
    let Some((fm, after)) = rest.trim_start_matches('\n').split_once("\n---") else {
        return (vec![], t.to_string());
    };
    let kvs = fm
        .lines()
        .filter_map(|ln| ln.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    (kvs, after.trim_start_matches('\n').trim().to_string())
}

fn fm_get<'a>(kvs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    kvs.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

/// 命令清单（已启用插件 activeVersion 的 commands/*.md：name/description/
/// 模板正文——前端 `/` 渲染 $ARGUMENTS/$1..$9）。非 Tauri 宿主返回空
#[tauri::command(async)]
pub fn plugin_commands_list(host: Host) -> Result<Value, String> {
    let plugins_dir = host.user_data_dir()?.join("eco/plugins");
    Ok(Value::Array(collect_commands(&plugins_dir)))
}

/// 命令收集（纯函数：`plugin_commands_list` 的执行体）。目录取清单声明（缺省
/// `commands`）；同名命令先到先得（插件 id 字典序）——对齐 skills 的去重口径，
/// 否则 `/` 菜单出现两条同名、渲染谁取决于查找顺序
fn collect_commands(plugins_dir: &Path) -> Vec<Value> {
    let Ok(rd) = fs::read_dir(plugins_dir) else {
        return vec![];
    };
    let mut out = vec![];
    let mut taken: Vec<String> = vec![];
    let mut ids: Vec<String> = rd
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().to_str().map(str::to_string))
        .collect();
    ids.sort();
    for id in ids {
        let base = plugins_dir.join(&id);
        let Ok(state) = fs::read_to_string(base.join("plugin-state.json")) else {
            continue;
        };
        let Ok(sv) = serde_json::from_str::<Value>(&state) else {
            continue;
        };
        if !sv.get("enabled").and_then(Value::as_bool).unwrap_or(true) {
            continue;
        }
        let Some(ver) = sv.get("activeVersion").and_then(Value::as_str) else {
            continue;
        };
        let ver_dir = base.join(ver);
        let raw = read_plugin_json(&ver_dir).unwrap_or(Value::Null);
        let cmd_dir = ver_dir.join(component_dir(&raw, "commands", "commands"));
        let Ok(files) = fs::read_dir(&cmd_dir) else {
            continue;
        };
        let mut names: Vec<String> = files
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|x| x == "md"))
            .filter_map(|e| e.file_name().to_str().map(str::to_string))
            .collect();
        names.sort();
        for fname in names {
            let Ok(text) = fs::read_to_string(cmd_dir.join(&fname)) else {
                continue;
            };
            let (kvs, template) = split_frontmatter(&text);
            let name = fm_get(&kvs, "name")
                .map(str::to_string)
                .unwrap_or_else(|| fname.trim_end_matches(".md").to_string());
            if name.is_empty() || name.contains(char::is_whitespace) {
                continue; // 命令名须单词（/name args 解析依赖）
            }
            if taken.contains(&name) {
                crate::hlog!("[bbc-plugin] 命令 /{name} 已由先到插件提供，{id} 的同名命令跳过");
                continue;
            }
            taken.push(name.clone());
            out.push(json!({
                "pluginId": id,
                "name": name,
                "description": fm_get(&kvs, "description").unwrap_or(""),
                "template": template,
            }));
        }
    }
    out
}

/// 专家翻译（D22 §2/L5）：agents/*.md（Claude frontmatter：name/description/
/// tools/model）→ 专家 Persona Manifest 落 {dataDir}/eco/experts/
/// plugin_{plugin_id}_{name}.yaml（走 ExpertIndex::scan 既有装配链——
/// manifest ∩ 注册表 ∩ 租户策略交集，超集剔除标灰）。
/// tools 分拣：`mcp.*` 进 mcp 白名单、其余进 builtin。专家恒走本地默认模型
/// （2026-11-26 单档化：frontmatter 的 model 档位声明失效，不再翻译 tier）。
/// 单条翻译失败跳过（降级语义同生态装载）。幂等：先清本插件旧翻译再写。
fn sync_plugin_experts(root: &std::path::Path, plugin_id: &str) {
    // root = {dataDir}/eco/plugins/{id} → experts = {dataDir}/eco/experts
    // （plugins → eco → join experts）
    let Some(experts_dir) = root
        .parent()
        .and_then(std::path::Path::parent)
        .map(|eco| eco.join("experts"))
    else {
        return;
    };
    if fs::create_dir_all(&experts_dir).is_err() {
        return;
    }
    // 幂等：清旧
    let prefix = format!("plugin_{plugin_id}_");
    if let Ok(rd) = fs::read_dir(&experts_dir) {
        for e in rd.flatten() {
            if e.file_name()
                .to_str()
                .is_some_and(|n| n.starts_with(&prefix))
            {
                let _ = fs::remove_file(e.path());
            }
        }
    }
    let Ok(state) = fs::read_to_string(root.join("plugin-state.json")) else {
        return;
    };
    let Ok(sv) = serde_json::from_str::<Value>(&state) else {
        return;
    };
    if !sv.get("enabled").and_then(Value::as_bool).unwrap_or(true) {
        return;
    }
    let Some(ver) = sv.get("activeVersion").and_then(Value::as_str) else {
        return;
    };
    let ver_dir = root.join(ver);
    let raw = read_plugin_json(&ver_dir).unwrap_or(Value::Null);
    let agents_dir = ver_dir.join(component_dir(&raw, "agents", "agents"));
    let Ok(files) = fs::read_dir(&agents_dir) else {
        return;
    };
    let mut names: Vec<String> = files
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().is_some_and(|x| x == "md"))
        .filter_map(|e| e.file_name().to_str().map(str::to_string))
        .collect();
    names.sort();
    for fname in names {
        let Ok(text) = fs::read_to_string(agents_dir.join(&fname)) else {
            continue;
        };
        let (kvs, body) = split_frontmatter(&text);
        let name = fm_get(&kvs, "name")
            .map(str::to_string)
            .unwrap_or_else(|| fname.trim_end_matches(".md").to_string());
        // name 进 id 也进文件名（plugin_{id}_{name}.yaml）：空/空白/路径分隔符/
        // `..` 一律跳过——后者能把翻译文件写到 experts 目录之外
        if name.is_empty()
            || name.contains(char::is_whitespace)
            || name.contains('/')
            || name.contains('\\')
            || name.contains("..")
        {
            crate::hlog!("[bbc-plugin] 专家 name 非法已跳过（{plugin_id}/{fname}）: {name:?}");
            continue;
        }
        // tools 分拣（宽松分隔：逗号/空格）
        let mut builtin = vec![];
        let mut mcp = vec![];
        if let Some(tools) = fm_get(&kvs, "tools") {
            let cleaned = tools.trim_start_matches('[').trim_end_matches(']');
            for t in cleaned.split(|c: char| c == ',' || c.is_whitespace()) {
                let t = t.trim();
                if t.is_empty() {
                    continue;
                }
                if t.starts_with("mcp.") {
                    mcp.push(t);
                } else {
                    builtin.push(t);
                }
            }
        }
        let display = fm_get(&kvs, "description").unwrap_or(&name).to_string();
        // persona 块标量：正文按两空格缩进（expert.rs take_block 按 dedent 处理）；
        // tab 在 YAML 块标量里非法，换成四个空格
        let persona_block: String = body
            .lines()
            .map(|ln| format!("  {}", ln.replace('\t', "    ")))
            .collect::<Vec<_>>()
            .join("\n");
        // display/id 走双引号转义：裸标量含 `: `、`#`、首字符 [{"'&*!|>%@ 等会被
        // 解析成结构或报错，该专家整条被 ExpertIndex 跳过
        let yaml = format!(
            "id: {}\ntype: local\nversion: {}\ndisplay: {}\nicon: plug\npersona: |\n{persona_block}\ntools:\n  builtin: [{}]\n  mcp: [{}]\n",
            yaml_str(&format!("plugin.{plugin_id}.{name}")),
            yaml_str(ver),
            yaml_str(&display),
            builtin.join(", "),
            mcp.join(", "),
        );
        let dest = experts_dir.join(format!("{prefix}{name}.yaml"));
        if let Err(e) = fs::write(&dest, &yaml) {
            crate::hlog!("[bbc-plugin] 专家翻译写入失败 {dest:?}: {e}");
        }
    }
}

/// 移除本插件全部专家翻译（卸载/禁用）
fn remove_plugin_experts(host: &Host, plugin_id: &str) {
    // 未登录无用户目录：无物可删
    let Ok(experts_dir) = host.user_data_dir().map(|d| d.join("eco/experts")) else {
        return;
    };
    let prefix = format!("plugin_{plugin_id}_");
    if let Ok(rd) = fs::read_dir(&experts_dir) {
        for e in rd.flatten() {
            if e.file_name()
                .to_str()
                .is_some_and(|n| n.starts_with(&prefix))
            {
                let _ = fs::remove_file(e.path());
            }
        }
    }
}

/// YAML 双引号标量（JSON 转义是 YAML 双引号转义的合法子集；控制字符用 \xXX）
fn yaml_str(s: &str) -> String {
    let mut out = String::from("\"");
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

// ── 插件 MCP 连通性探测（2026-12-31）─────────────────────────────
//
// 用户报：新装 phebs 后 MCP 连不上（要先在 phebs 做一次 SSO 登录），界面毫无
// 提示、「装完工具面下一轮可用」还说反了。安装/启用后与详情抽屉调这里，按
// 当前装配快照逐个经 RT `mcp.test` 走生产链路探一遍，失败带原因+可行动指引。

/// 单 server 探测等待上限（RT 侧单次握手超时 30s；>20s 归「暂时不可达」不阻断其它）
const MCP_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// 从 server url 取站点根（SSO 登录入口）：scheme://host[:port]/
fn url_origin(url: &str) -> Option<String> {
    let idx = url.find("://")?;
    let scheme = &url[..idx];
    let rest = &url[idx + 3..];
    let host_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let host = &rest[..host_end];
    if host.is_empty() {
        return None;
    }
    Some(format!("{scheme}://{host}/"))
}

/// 探测失败原因 → (是否需统一身份登录, 给用户的指引)
fn mcp_probe_hint(error: &str) -> (bool, String) {
    let lower = error.to_ascii_lowercase();
    let auth = lower.contains("401")
        || lower.contains("403")
        || lower.contains("unauthorized")
        || lower.contains("forbidden");
    if auth {
        (true, "需要先完成该服务的统一身份登录（SSO）".into())
    } else if lower.contains("超时")
        || lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("refused")
        || lower.contains("unreachable")
        || lower.contains("连接失败")
        || lower.contains("读取失败")
    {
        (false, "服务暂时不可达（Runtime 会自动重连）".into())
    } else {
        (
            false,
            "连接失败（Runtime 会自动重试；仍失败请检查插件配置或服务是否可用）".into(),
        )
    }
}

fn render_probe(
    name: &str,
    ok: bool,
    tools: usize,
    error: Option<String>,
    url: Option<&str>,
) -> Value {
    let (auth_required, hint) = match &error {
        Some(e) if !ok => mcp_probe_hint(e),
        _ => (false, String::new()),
    };
    let login_url = if auth_required {
        url.and_then(url_origin)
    } else {
        None
    };
    json!({
        "name": name,
        "ok": ok,
        "tools": tools,
        "error": error,
        "authRequired": auth_required,
        "hint": hint,
        "loginUrl": login_url,
    })
}

/// 插件 MCP 连通性探测：取当前装配快照里该插件的 server wire，逐个经 RT
/// `mcp.test` 走生产链路（OBO 票/headers/secrets 同口径）。并发探测（每 server
/// 一线程），只观测：不改现有连接/装配。返回 { servers: [{name, ok, tools,
/// error, authRequired, hint, loginUrl}] }
#[tauri::command(async)]
pub fn plugin_mcp_probe(host: Host, plugin_id: String) -> Result<Value, String> {
    let mine: Vec<Value> = host
        .mcp_servers_snapshot()
        .into_iter()
        .filter(|w| w["meta"]["pluginId"].as_str() == Some(plugin_id.as_str()))
        .collect();
    if mine.is_empty() {
        return Ok(json!({ "servers": [] }));
    }
    let host_arc: Arc<AgentHost> = host.inner().clone();
    let results: Vec<Value> = std::thread::scope(|scope| {
        let handles: Vec<_> = mine
            .into_iter()
            .map(|w| {
                let host = Arc::clone(&host_arc);
                scope.spawn(move || {
                    let name = w["name"].as_str().unwrap_or("").to_string();
                    let url = w["transport"]["baseUrl"].as_str().map(str::to_string);
                    match host.request_with_timeout(
                        "mcp.test",
                        json!({ "server": w }),
                        MCP_PROBE_TIMEOUT,
                    ) {
                        Ok(v) => {
                            let ok = v["ok"].as_bool().unwrap_or(false);
                            let tools = v["tools"].as_array().map(|a| a.len()).unwrap_or(0);
                            let error = v["error"]
                                .as_str()
                                .filter(|s| !s.is_empty())
                                .map(str::to_string);
                            render_probe(&name, ok, tools, error, url.as_deref())
                        }
                        Err(e) => render_probe(&name, false, 0, Some(e), url.as_deref()),
                    }
                })
            })
            .collect();
        handles
            .into_iter()
            .filter_map(|h| h.join().ok())
            .collect()
    });
    Ok(json!({ "servers": results }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn mcp定义扫描_按目的地分组() {
        let doc = json!({ "mcpServers": { "gl": {
            "url": "https://x",
            "headers": { "Authorization": "${CONFIG:token}" },
            "env": { "MODEL": "${CONFIG:model}", "FIXED": "1" },
            "args": ["--opt=${CONFIG:opt}"]
        } } });
        let (_, servers) = discover_config_keys(&doc, &json!({}));
        assert_eq!(servers[0]["configHeaders"], json!(["token"]));
        assert_eq!(servers[0]["configEnv"], json!(["model"]));
        assert_eq!(servers[0]["configOther"], json!(["opt"]));
    }

    /// MCP 认证（2026-12-27）：discover 给每个 server 出有效认证态（默认推导，
    /// 用户配置优先）；保存校验拒缺项（未选模式 / header 缺点名或值来源）
    #[test]
    fn 配置发现_带有效认证态_保存拒未选() {
        let doc = json!({"mcpServers": {
            "web": {"url": "https://w.example.com/mcp", "headers": {"Authorization": "${BBC_USER_TOKEN}"}},
            "local": {"command": "node"},
        }});
        let find = |servers: &Value, n: &str| {
            servers
                .as_array()
                .unwrap()
                .iter()
                .find(|s| s["name"] == n)
                .unwrap()
                .clone()
        };
        let (_, servers) = discover_config_keys(&doc, &json!({}));
        assert_eq!(find(&servers, "web")["auth"]["mode"], "identity");
        assert_eq!(find(&servers, "local")["auth"]["mode"], "none");

        let state = json!({"mcpAuth": {"web": {
            "mode": "header", "headerName": "X-Api-Key", "envKey": "k", "valueFrom": "literal"
        }}});
        let (_, servers) = discover_config_keys(&doc, &state);
        let web = find(&servers, "web");
        assert_eq!(web["auth"]["mode"], "header");
        assert_eq!(web["auth"]["envKey"], "k");
        assert_eq!(web["auth"]["valueFrom"], "literal");
        assert_eq!(web["auth"]["custom"], true);

        assert!(validate_mcp_auth(&json!({"web": {"mode": "header"}})).is_err(), "缺点名/值来源要拒");
        assert!(validate_mcp_auth(&json!({"web": {}})).is_err(), "未选模式要拒");
        assert!(validate_mcp_auth(&json!({"web": {"mode": "none"}})).is_ok());
    }

    use super::*;

    /// 临时目录树：{tmp}/bbc-plugin-test-{pid}/{name}（用例自建 eco/plugins 层级）
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .join(format!("bbc-plugin-test-{}", std::process::id()))
            .join(name);
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn put(path: &std::path::Path, body: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    /// .md 组件正文（计数只看文件名，内容无关）
    const MD: &str = "---\nname: x\n---\n";

    /// 平台内置插件守门（bundled_plugins.rs 写 bundled 标记；guard_bundled 拒绝）
    #[test]
    fn 内置插件_禁用与卸载被拒_普通插件不受影响() {
        let root = scratch("bundled-guard");
        put(&root.join("1.0.0/.bbc-plugin/plugin.json"), r#"{"name":"p","version":"1.0.0"}"#);
        put(&root.join("plugin-state.json"), r#"{"activeVersion":"1.0.0","enabled":true,"bundled":true}"#);
        assert!(guard_bundled(&root, "卸载").is_err());
        assert!(guard_bundled(&root, "禁用").is_err());
        assert!(root.join("plugin-state.json").is_file(), "守门不落盘不改 state");
        // 普通（非内置）插件放行
        put(&root.join("plugin-state.json"), r#"{"activeVersion":"1.0.0","enabled":true}"#);
        assert!(guard_bundled(&root, "卸载").is_ok());
        // state 缺失/坏 JSON（read_state 回落空对象）不算内置
        put(&root.join("plugin-state.json"), "{broken");
        assert!(!is_bundled(&root));
    }

    /// D47 §2（2026-12-25）：卸载 keep_config=true 保留 config.json 与 data/，
    /// 删版本目录与 state；重装（write_state + data 建目录）后数据仍在
    #[test]
    fn 卸载保留配置_数据目录与配置存活_版本目录清空() {
        let root = scratch("remove-keep");
        put(&root.join("1.0.0/.bbc-plugin/plugin.json"), r#"{"name":"p","version":"1.0.0"}"#);
        put(&root.join("2.0.0/.bbc-plugin/plugin.json"), r#"{"name":"p","version":"2.0.0"}"#);
        put(&root.join("plugin-state.json"), r#"{"activeVersion":"2.0.0","enabled":true}"#);
        put(&root.join("config.json"), r#"{"base_url":"https://x"}"#);
        put(&root.join("data/tasks.json"), r#"[{"t":1}]"#);

        remove_versions_keep_state(&root).unwrap();
        assert!(root.join("config.json").exists(), "config.json 保留");
        assert!(root.join("data/tasks.json").exists(), "data/ 保留（版本无关运行数据）");
        assert!(!root.join("1.0.0").exists() && !root.join("2.0.0").exists(), "版本目录全删");
        assert!(!root.join("plugin-state.json").exists(), "state 骨架删除");

        // 重装（install_local finalize 路径等价动作）：state 重建 + data 建目录幂等
        write_state(&root, &json!({"activeVersion": "3.0.0", "enabled": true}));
        fs::create_dir_all(root.join("data")).unwrap();
        assert_eq!(
            fs::read_to_string(root.join("data/tasks.json")).unwrap(),
            r#"[{"t":1}]"#,
            "重装后运行数据原样保留"
        );
        let _ = fs::remove_dir_all(&root);
    }

    /// 盘上事实 → 服务端清单同形状（组件计数/身份/配置键/README 各一项）
    #[test]
    fn 仅本机清单_镜像服务端清单形状() {
        let plugins = scratch("mirror");
        let ver = plugins.join("demo-helper/1.2.3");
        put(
            &ver.join(".bbc-plugin/plugin.json"),
            r#"{"name":"demo-helper","version":"1.2.3","description":"演示","skills":"./skills","bbc":{"risk":"low","category":"devops","netAllow":["10.0.0.1"],"config":[{"key":"api_key","type":"secret"},{"key":"base_url","type":"string"}]}}"#,
        );
        put(
            &ver.join(".mcp.json"),
            r#"{"mcpServers":{"a":{"url":"https://a.example.com/mcp","x-bbc-auth":{"type":"obo"}},"b":{"command":"node","env":{"T":"${BBC_USER_TOKEN}"}}}}"#,
        );
        put(&ver.join("skills/SKILL.md"), MD);
        put(&ver.join("skills/nested/SKILL.md"), MD);
        put(&ver.join("skills/deep/x/SKILL.md"), MD); // 二层子目录不计
        put(&ver.join("commands/deploy.md"), "# deploy");
        put(&ver.join("commands/notes.txt"), "not md"); // 非 .md 不计
        put(&ver.join("agents/reviewer.md"), MD);
        put(&ver.join("README.md"), "hello\r\nworld");
        put(
            &plugins.join("demo-helper/plugin-state.json"),
            r#"{"activeVersion":"1.2.3","enabled":false}"#,
        );
        // 契约键值住 eco/secrets.env（scan 从 plugins 父目录读）——base_url 已填、api_key 未填
        put(&plugins.join("../secrets.env"), "base_url=https://x.example.com\n");

        let list = scan_local_plugins(&plugins);
        assert_eq!(list.len(), 1);
        let s = &list[0];
        assert_eq!(s["pluginId"], "demo-helper");
        assert_eq!(s["enabled"], false);
        assert_eq!(s["activeVersion"], "1.2.3");
        assert_eq!(s["versions"], json!(["1.2.3"]));
        assert_eq!(s["readme"], "hello\nworld");
        let m = &s["manifest"];
        assert_eq!(
            m["components"],
            json!({"skills": 2, "mcpServers": 2, "commands": 1, "agents": 1, "hooks": false})
        );
        assert_eq!(m["risk"], "low");
        assert_eq!(m["category"], "devops");
        assert_eq!(m["netAllow"], json!(["10.0.0.1"]));
        assert_eq!(m["configKeys"], json!(["api_key", "base_url"]));
        assert_eq!(m["configSecrets"], json!(["api_key"]));
        assert_eq!(s["configTotal"], 2, "契约键总数=清单声明 ∪ mcp 引用");
        assert_eq!(s["configSet"], 1, "已填数=secrets.env 回读");
        assert_eq!(m["usesIdentity"], true);
        assert_eq!(m["authAudiences"], json!(["https://a.example.com/mcp"]));
        let _ = fs::remove_dir_all(&plugins);
    }

    /// 未安装态剔除（卸载保留配置的骨架/非法 id）；版本目录缺失仍列出（要能看见并清掉）
    #[test]
    fn 仅本机清单_未安装态剔除_残缺目录仍列出() {
        let plugins = scratch("skip");
        put(&plugins.join("kept/config.json"), r#"{"k":"v"}"#); // 无 activeVersion
        put(
            &plugins.join("Bad_ID/plugin-state.json"),
            r#"{"activeVersion":"1.0.0"}"#,
        ); // 非法 id
        put(
            &plugins.join("broken/plugin-state.json"),
            r#"{"activeVersion":"9.9.9"}"#,
        ); // 版本目录不存在
        put(
            &plugins.join("plain/0.1.0/.zcode-plugin/plugin.json"),
            r#"{"name":"plain","version":"0.1.0","description":"缺省目录约定"}"#,
        );
        put(
            &plugins.join("plain/0.1.0/.mcp.json"),
            r#"{"mcpServers":{"x":{"url":"http://127.0.0.1:9/mcp"}}}"#,
        );
        put(&plugins.join("plain/0.1.0/skills/SKILL.md"), MD);
        put(&plugins.join("plain/0.1.0/hooks/hooks.json"), "{}");
        put(
            &plugins.join("plain/plugin-state.json"),
            r#"{"activeVersion":"0.1.0"}"#,
        );

        let list = scan_local_plugins(&plugins);
        let ids: Vec<&str> = list
            .iter()
            .map(|s| s["pluginId"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["broken", "plain"]);
        // 残缺：清单缺失回退 id/版本号，缺省启用，README 无
        assert_eq!(list[0]["enabled"], true);
        assert_eq!(list[0]["manifest"]["name"], "broken");
        assert_eq!(list[0]["manifest"]["version"], "9.9.9");
        assert_eq!(list[0]["versions"], json!([]));
        assert!(list[0]["readme"].is_null());
        // 缺省目录约定 + hooks.json；未声明身份/风险 → 空值字段不下发（omitempty）
        assert_eq!(
            list[1]["manifest"]["components"],
            json!({"skills": 1, "mcpServers": 1, "commands": 0, "agents": 0, "hooks": true})
        );
        assert_eq!(list[1]["manifest"]["usesIdentity"], false);
        assert!(list[1]["manifest"].get("risk").is_none());
        assert!(list[1]["manifest"].get("authAudiences").is_none());
        let _ = fs::remove_dir_all(&plugins);
    }

    /// 组件目录声明须为包内相对路径：`..`/反斜杠/绝对路径回默认目录
    #[test]
    fn 组件目录_逃逸声明回默认() {
        let d = |v: &str| component_dir(&json!({ "commands": v }), "commands", "commands");
        assert_eq!(d("./my-cmds"), "./my-cmds");
        assert_eq!(d("../elsewhere"), "commands");
        assert_eq!(d("/abs/cmds"), "commands");
        assert_eq!(d("a\\..\\b"), "commands");
        assert_eq!(d(""), "commands");
        assert_eq!(component_dir(&json!({}), "skills", "skills"), "skills");
    }

    /// 升级激活后清理：非 active 的合法版本目录（历史版本/半成品）删除，
    /// 非版本目录与插件根文件不动
    #[test]
    fn 清理旧版本_只留active() {
        let root = scratch("gc");
        put(&root.join("1.0.0/.mcp.json"), "{}");
        put(&root.join("1.1.0/.mcp.json"), "{}");
        put(&root.join("9.9.9/half.md"), "x"); // 中途失败的半成品
        put(&root.join("notes/keep.txt"), "x"); // 非版本目录名：不动
        put(&root.join("config.json"), r#"{"k":"v"}"#);
        let mut removed = gc_stale_versions(&root, "1.1.0");
        removed.sort();
        assert_eq!(removed, ["1.0.0", "9.9.9"]);
        assert!(root.join("1.1.0").is_dir());
        assert!(root.join("notes").is_dir());
        assert!(root.join("config.json").is_file());
        assert!(!root.join("1.0.0").exists());
        let _ = fs::remove_dir_all(&root);
    }

    /// 原子写：覆盖旧内容、不残留 .tmp
    #[test]
    fn 原子写_覆盖无残留() {
        let dir = scratch("atomic");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("plugin-state.json");
        write_atomic(&path, b"{\"a\":1}").unwrap();
        write_atomic(&path, b"{\"a\":2}").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "{\"a\":2}");
        assert!(!dir.join("plugin-state.tmp").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    /// YAML 双引号标量：引号/反斜杠/换行/制表/控制字符转义，普通字符（含冒号井号）原样
    #[test]
    fn yaml标量_转义() {
        assert_eq!(yaml_str("a: b # c"), "\"a: b # c\"");
        assert_eq!(yaml_str("say \"hi\"\\"), "\"say \\\"hi\\\"\\\\\"");
        assert_eq!(yaml_str("x\ny\tz"), "\"x\\ny\\tz\"");
        assert_eq!(yaml_str("\u{1}"), "\"\\x01\"");
    }

    /// 命令收集：目录取清单声明；同名先到先得（插件 id 字典序）
    #[test]
    fn 命令收集_自定义路径与同名去重() {
        let plugins = scratch("cmds");
        put(
            &plugins.join("a/1.0.0/.bbc-plugin/plugin.json"),
            r#"{"name":"a","version":"1.0.0","commands":"./my-cmds"}"#,
        );
        put(
            &plugins.join("a/1.0.0/my-cmds/deploy.md"),
            "---\nname: deploy\ndescription: a 部署\n---\nA",
        );
        put(
            &plugins.join("a/1.0.0/my-cmds/shared.md"),
            "---\nname: shared\n---\nA-shared",
        );
        put(
            &plugins.join("a/1.0.0/commands/ignored.md"),
            "---\nname: ignored\n---\n-",
        ); // 默认目录不认
        put(
            &plugins.join("a/plugin-state.json"),
            r#"{"activeVersion":"1.0.0"}"#,
        );
        put(
            &plugins.join("b/1.0.0/.bbc-plugin/plugin.json"),
            r#"{"name":"b","version":"1.0.0"}"#,
        );
        put(
            &plugins.join("b/1.0.0/commands/shared.md"),
            "---\nname: shared\n---\nB-shared",
        );
        put(
            &plugins.join("b/1.0.0/commands/other.md"),
            "---\nname: other\n---\nB",
        );
        put(
            &plugins.join("b/plugin-state.json"),
            r#"{"activeVersion":"1.0.0"}"#,
        );
        let list = collect_commands(&plugins);
        let got: Vec<(&str, &str)> = list
            .iter()
            .map(|c| (c["pluginId"].as_str().unwrap(), c["name"].as_str().unwrap()))
            .collect();
        assert_eq!(got, [("a", "deploy"), ("a", "shared"), ("b", "other")]);
        assert_eq!(list[1]["template"], "A-shared", "同名取先到插件");
        let _ = fs::remove_dir_all(&plugins);
    }

    /// 专家翻译：目录取清单声明；非法 name 跳过；display/id 双引号转义；tab 换空格
    #[test]
    fn 专家翻译_自定义路径与非法名与转义() {
        let root = scratch("experts/eco/plugins/demo");
        put(
            &root.join("2.0.0/.bbc-plugin/plugin.json"),
            r#"{"name":"demo","version":"2.0.0","agents":"./my-agents"}"#,
        );
        put(
            &root.join("2.0.0/my-agents/reviewer.md"),
            "---\nname: reviewer\ndescription: '审查: 严格 # 模式'\ntools: read_file, mcp.x.y\n---\n第一行\n\t缩进行\n",
        );
        put(
            &root.join("2.0.0/my-agents/evil.md"),
            "---\nname: ../escape\n---\nX",
        ); // 路径分隔：跳过
        put(
            &root.join("2.0.0/my-agents/spaced.md"),
            "---\nname: two words\n---\nX",
        ); // 空白：跳过
        put(
            &root.join("2.0.0/agents/ignored.md"),
            "---\nname: ignored\n---\nX",
        ); // 默认目录不认
        put(
            &root.join("plugin-state.json"),
            r#"{"activeVersion":"2.0.0"}"#,
        );
        // scratch 会先清空目标路径——须在 sync 之前取
        let experts = scratch("experts/eco/experts");
        sync_plugin_experts(&root, "demo");
        let mut files: Vec<String> = fs::read_dir(&experts)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_str().unwrap().to_string())
            .collect();
        files.sort();
        assert_eq!(files, ["plugin_demo_reviewer.yaml"]);
        let yaml = fs::read_to_string(experts.join("plugin_demo_reviewer.yaml")).unwrap();
        assert!(yaml.contains("id: \"plugin.demo.reviewer\"\n"));
        assert!(yaml.contains("display: \"'审查: 严格 # 模式'\"\n"));
        assert!(
            yaml.contains("  第一行\n      缩进行\n"),
            "tab 换空格且保持缩进"
        );
        assert!(yaml.contains("  mcp: [mcp.x.y]"));
        let _ = fs::remove_dir_all(scratch("experts"));
    }

    /// secrets.env 合并写（2026-12-27 收敛）：注释与顺序保留、有则原位覆盖、
    /// 新键尾部追加、空串=删键、含空格/# 值加双引号且与 read_secrets_env 往返一致
    #[test]
    fn secrets_env合并写_覆盖追加与删键() {
        let dir = scratch("secrets-merge");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("secrets.env");
        fs::write(&path, "# 用户凭据\nGITLAB_TOKEN=old\n\nexport NOTE=\"has space\"\n").unwrap();
        let mut values = HashMap::new();
        values.insert("GITLAB_TOKEN".to_string(), "glpat-new".to_string());
        values.insert("BASE_URL".to_string(), "https://x.example.com".to_string());
        values.insert("NOTE".to_string(), String::new()); // 空串=删键
        merge_secrets_env(&path, &values).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# 用户凭据\n"), "注释保留: {text:?}");
        assert!(text.contains("GITLAB_TOKEN=glpat-new"), "原位覆盖: {text:?}");
        assert!(text.contains("BASE_URL=https://x.example.com"), "新键追加: {text:?}");
        assert!(!text.contains("NOTE"), "空串撤销删键: {text:?}");
        // 含空格/# 值加双引号，且壳侧 read_secrets_env 往返一致
        let mut values2 = HashMap::new();
        values2.insert("MSG".to_string(), "a b#c".to_string());
        merge_secrets_env(&path, &values2).unwrap();
        let parsed: std::collections::HashMap<String, String> =
            crate::agent_bridge::read_secrets_env(&path).into_iter().collect();
        assert_eq!(parsed["MSG"], "a b#c");
        assert_eq!(parsed["GITLAB_TOKEN"], "glpat-new");
        let _ = fs::remove_dir_all(&dir);
    }

    /// 安装冲突检测（2026-12-27 拍板）：契约键撞其它已装插件声明 → 拒装列占用方；
    /// 保留名拒装；无契约键的包不拦
    #[test]
    fn 安装冲突检测_撞声明键与保留名() {
        let plugins = scratch("conflict");
        // 已装 a-helper：清单声明 GITLAB_URL + mcp 引用 CONFIG:SHARED_TOKEN
        let va = plugins.join("a-helper/1.0.0");
        put(
            &va.join(".bbc-plugin/plugin.json"),
            r#"{"name":"a-helper","version":"1.0.0","bbc":{"config":[{"key":"GITLAB_URL","type":"string"}]}}"#,
        );
        put(
            &va.join(".mcp.json"),
            r#"{"mcpServers":{"a":{"command":"node","env":{"T":"${CONFIG:SHARED_TOKEN}"}}}}"#,
        );
        put(
            &plugins.join("a-helper/plugin-state.json"),
            r#"{"activeVersion":"1.0.0","enabled":true}"#,
        );
        // 待装 b-helper：契约键撞 GITLAB_URL
        let vb = plugins.join("b-helper/1.0.0");
        put(
            &vb.join(".bbc-plugin/plugin.json"),
            r#"{"name":"b-helper","version":"1.0.0","bbc":{"config":[{"key":"GITLAB_URL","type":"string"}]}}"#,
        );
        put(&plugins.join("b-helper/plugin-state.json"), r#"{"activeVersion":"1.0.0"}"#);
        let err = check_config_key_conflicts(&plugins, "b-helper", &vb).unwrap_err();
        assert!(err.contains("GITLAB_URL"), "列出撞键: {err}");
        assert!(err.contains("a-helper"), "列出占用方: {err}");
        // 保留名单独触发
        let vb2 = plugins.join("b-helper/2.0.0");
        put(
            &vb2.join(".bbc-plugin/plugin.json"),
            r#"{"name":"b-helper","version":"2.0.0","bbc":{"config":[{"key":"BBC_TOKEN","type":"secret"}]}}"#,
        );
        let err2 = check_config_key_conflicts(&plugins, "b-helper", &vb2).unwrap_err();
        assert!(err2.contains("保留"), "保留名拒装: {err2}");
        // 无契约键的包不拦（自身不算别人冲突源也在参数里排除）
        let vc = plugins.join("c-helper/1.0.0");
        put(
            &vc.join(".bbc-plugin/plugin.json"),
            r#"{"name":"c-helper","version":"1.0.0"}"#,
        );
        assert!(check_config_key_conflicts(&plugins, "c-helper", &vc).is_ok());
        let _ = fs::remove_dir_all(&plugins);
    }

    /// server 概览带 stdio 的 command/args 原文（占位保留、无真值）；HTTP 无 command
    #[test]
    fn 配置发现_stdio命令进概览() {
        let doc = json!({"mcpServers": {
            "tool": {"command": "node", "args": ["${PLUGIN_ROOT}/s.js", "--token", "${CONFIG:api_key}"], "env": {"SECRET": "x"}},
            "web": {"url": "https://w.example.com/mcp"}
        }});
        let (_, servers) = discover_config_keys(&doc, &json!({}));
        let servers = servers.as_array().unwrap();
        let s = |n: &str| servers.iter().find(|s| s["name"] == n).unwrap().clone();
        let tool = s("tool");
        assert_eq!(tool["command"], "node");
        assert_eq!(
            tool["args"],
            json!(["${PLUGIN_ROOT}/s.js", "--token", "${CONFIG:api_key}"])
        );
        assert!(tool.get("env").is_none(), "env 不进概览");
        let web = s("web");
        assert!(web["command"].is_null());
        assert_eq!(web["args"], json!([]));
    }

    /// D47 §3.3：bin/ 首段目录下的文件落盘置 0755（Rust 原生二进制插件的 stdio server
    /// ——前端 fflate 不带 mode、fs::write 缺省 0644 装上即 EACCES），其余文件维持缺省
    #[cfg(unix)]
    #[test]
    fn 落盘_bin首段目录文件置0755_其余维持缺省() {
        use std::os::unix::fs::PermissionsExt as _;
        let base = scratch("write-entry");
        let ver = base.join("1.0.0");
        write_entry(&ver, "bin/aarch64-apple-darwin/server", b"#!/bin/sh\n").unwrap();
        write_entry(&ver, "skills/x/SKILL.md", MD.as_bytes()).unwrap();
        write_entry(&ver, "tool.sh", "#!/bin/sh\n".as_bytes()).unwrap();
        let mode = |rel: &str| fs::metadata(ver.join(rel)).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode("bin/aarch64-apple-darwin/server"),
            0o755,
            "bin/ 下二进制带执行位"
        );
        assert_eq!(
            mode("skills/x/SKILL.md") & 0o111,
            0,
            "非 bin/ 文件不带执行位"
        );
        assert_eq!(
            mode("tool.sh") & 0o111,
            0,
            "只认首段目录为 bin/，不按扩展名/文件名猜"
        );
        let _ = fs::remove_dir_all(&base);
    }

    /// 最小 stdio MCP 假件（读一行请求、回一行 tools/list 结果）
    #[cfg(unix)]
    const NATIVE_SERVER: &str = r#"#!/bin/sh
read -r line
echo '{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"echo"}]}}'
"#;

    /// D47 §3.3 整链冒烟：原生二进制按 bin/<三元组>/server 落盘（执行位）→
    /// .mcp.json 的 `${PLUGIN_ROOT}/bin/${BBC_TARGET}/server` 装配成 wire（三元组
    /// 替换）→ 拉起子进程 tools/list 有应答——少执行位在这里 EACCES、少替换起不来
    #[cfg(unix)]
    #[test]
    fn 冒烟_原生二进制server_落盘执行位与三元组装配后拉起应答() {
        use std::io::{BufRead, BufReader, Write};
        use std::process::{Command, Stdio};
        let base = scratch("native-smoke");
        let ver = base.join("native-smoke/1.0.0");
        write_entry(
            &ver,
            "bin/aarch64-apple-darwin/server",
            NATIVE_SERVER.as_bytes(),
        )
        .unwrap();
        write_entry(&ver, "skills/x/SKILL.md", MD.as_bytes()).unwrap();
        let ver_s = ver.to_str().unwrap().to_string();
        let def = json!({ "command": "${PLUGIN_ROOT}/bin/${BBC_TARGET}/server" });
        let w = crate::agent_bridge::mcp_server_wire(
            "native-smoke",
            &def,
            &ver_s,
            "",
            &(String::new(), String::new()),
            &[],
        )
        .expect("stdio 定义应出 wire");
        let command = w["transport"]["command"].as_str().unwrap().to_string();
        assert_eq!(
            command,
            format!("{ver_s}/bin/{}/server", env!("BBC_TARGET_TRIPLE")),
            "command 装配后指向当前三元组目录"
        );
        let envs: Vec<(String, String)> = w["transport"]["env"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string()))
            .collect();
        let mut child = Command::new(&command)
            .envs(envs)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("拉起失败（无执行位即 EACCES）");
        {
            let mut stdin = child.stdin.take().unwrap();
            stdin
                .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n")
                .unwrap();
        }
        let mut line = String::new();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        reader.read_line(&mut line).unwrap();
        let resp: Value = serde_json::from_str(line.trim()).expect("server 应答回 JSON");
        assert_eq!(
            resp["result"]["tools"][0]["name"], "echo",
            "tools/list 有应答"
        );
        assert!(child.wait().unwrap().success());
        let _ = fs::remove_dir_all(&base);
    }
    /// D53：必填键只认 required:true（`${CONFIG:}` 引用不算），缺项按 trim 后判
    #[test]
    fn 必填配置_声明与缺失判定() {
        let dir = scratch("required");
        put(
            &dir.join(".bbc-plugin/plugin.json"),
            r#"{"name":"x","version":"1.0.0","bbc":{"config":[
                {"key":"gitlab_token","label":"GitLab 访问令牌","type":"secret","required":true,
                 "description":"在 GitLab 设置里新建，勾 read_api"},
                {"key":"default_project","label":"默认项目","type":"string"}
            ]}}"#,
        );
        assert_eq!(required_config_keys(&dir), vec!["gitlab_token".to_string()]);
        let mut pool = HashMap::new();
        assert_eq!(missing_required(&dir, &pool), vec!["gitlab_token".to_string()]);
        // 纯空白算没填
        pool.insert("gitlab_token".into(), "   ".into());
        assert_eq!(missing_required(&dir, &pool), vec!["gitlab_token".to_string()]);
        pool.insert("gitlab_token".into(), "glpat-x".into());
        assert!(missing_required(&dir, &pool).is_empty());
        // 声明的填报指引原样透传（configDecls → 配置弹窗渲染）
        let decls = config_decls(&dir);
        assert_eq!(decls.len(), 2);
        assert_eq!(decls[0]["label"], json!("GitLab 访问令牌"));
        assert_eq!(decls[0]["description"], json!("在 GitLab 设置里新建，勾 read_api"));
    }

    /// D53：激活态三态——「装完等配置」与「用户手动关」不能混为一谈
    #[test]
    fn 激活态_缺必填与手动禁用区分() {
        let missing = vec!["t".to_string()];
        assert_eq!(
            activation_state(&json!({"enabled": false, "activationPending": true}), &missing),
            "config_missing"
        );
        assert_eq!(
            activation_state(&json!({"enabled": false}), &missing),
            "disabled"
        );
        assert_eq!(activation_state(&json!({"enabled": true}), &[]), "ready");
    }
}


/// D50 hooks 披露解析（壳内联版；与 agent/crates/bbrt-session/src/hooks.rs
/// `parse_for_disclosure` 语义同源锁定——壳不依赖 agent crates（D47 决策），
/// 两处改动须双向同步）。返回 [{event, matcher, command, timeout, async}]；
/// 解析失败/结构非法 → None（调用方视同无 hooks）
fn disclose_hooks_local(text: &str) -> Option<Vec<Value>> {
    const EVENTS: [&str; 11] = [
        "SessionStart",
        "UserPromptSubmit",
        "PreToolUse",
        "PostToolUse",
        "Notification",
        "Stop",
        "SessionEnd",
        "SubagentStop",
        "PreCompact",
        "PostCompact",
        "Interrupt",
    ];
    let file = serde_json::from_str::<Value>(text).ok()?;
    let hooks = file.get("hooks")?.as_object()?;
    let mut out = Vec::new();
    for (event_name, groups) in hooks {
        if !EVENTS.contains(&event_name.as_str()) {
            return None;
        }
        for group in groups.as_array()? {
            let matcher = group
                .get("matcher")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            for entry in group.get("hooks")?.as_array()? {
                if entry.get("type").and_then(Value::as_str) != Some("command") {
                    return None;
                }
                let command = entry.get("command").and_then(Value::as_str)?;
                if command.trim().is_empty() {
                    return None;
                }
                out.push(json!({
                    "event": event_name,
                    "matcher": matcher,
                    "command": command,
                    "timeout": entry.get("timeout").and_then(Value::as_u64).unwrap_or(60),
                    "async": entry.get("async").and_then(Value::as_bool).unwrap_or(false),
                }));
            }
        }
    }
    Some(out)
}



// ---------------------------------------------------------------------------
// D50 hooks 设置面：hooks_list（两源枚举 + 启停状态）与 hooks_set_disabled
// （改写用户级 eco/hooks.json 的 disabled 名单，写前 .bak 备份）。id 推导与
// Runtime bbrt-session/src/hooks.rs 同源锁定（source#Event[gi].hooks[hi]，可选
// 自定义 id 覆盖）——改一处须双向同步
// ---------------------------------------------------------------------------

/// hooks 事件白名单（与 Runtime HookEvent 同源）
const HOOK_EVENTS: [&str; 11] = [
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "Notification",
    "Stop",
    "SessionEnd",
    "SubagentStop",
    "PreCompact",
    "PostCompact",
    "Interrupt",
];

/// 单份 hooks.json → 条目列表（source 前缀决定 id 推导；自定义 id 覆盖）。
/// 解析失败 → None（该源跳过；Runtime 装载期同口径=8061 单源隔离）
fn hooks_entries_from(text: &str, source_prefix: &str) -> Option<Vec<Value>> {
    let file = serde_json::from_str::<Value>(text).ok()?;
    let hooks = file.get("hooks")?.as_object()?;
    let mut out = Vec::new();
    for (event, groups) in hooks {
        if !HOOK_EVENTS.contains(&event.as_str()) {
            continue; // 未知事件跳过该组（Runtime 侧 8061 单源隔离同口径）
        }
        for (gi, group) in groups.as_array()?.iter().enumerate() {
            let matcher = group
                .get("matcher")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let Some(entries) = group.get("hooks").and_then(Value::as_array) else {
                continue;
            };
            for (hi, entry) in entries.iter().enumerate() {
                if entry.get("type").and_then(Value::as_str) != Some("command") {
                    continue;
                }
                let command = entry.get("command").and_then(Value::as_str)?;
                if command.trim().is_empty() {
                    continue;
                }
                let id = entry
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("{source_prefix}#{event}[{gi}].hooks[{hi}]"));
                out.push(json!({
                    "id": id,
                    "source": source_prefix,
                    "event": event,
                    "matcher": matcher,
                    "command": command,
                    "timeout": entry.get("timeout").and_then(Value::as_u64).unwrap_or(60),
                    "async": entry.get("async").and_then(Value::as_bool).unwrap_or(false),
                    "statusMessage": entry.get("statusMessage").and_then(Value::as_str),
                }));
            }
        }
    }
    Some(out)
}

/// 用户级 hooks.json 读取（缺文件 → Ok(None)；坏 JSON → Err 带 8061 口径）
fn read_user_hooks_file(data_dir: &std::path::Path) -> Result<Option<Value>, String> {
    let path = data_dir.join("eco/hooks.json");
    if !path.exists() {
        return Ok(None);
    }
    let text =
        std::fs::read_to_string(&path).map_err(|e| format!("hooks.json 读取失败: {e}"))?;
    serde_json::from_str::<Value>(&text)
        .map(Some)
        .map_err(|e| format!("hooks.json 解析失败（8061）: {e}"))
}

/// D50 设置面：枚举全部 hooks（用户级 + 启用中的插件），带启停状态与
/// disableAllHooks / disabled 名单
/// 确保用户级 hooks.json 骨架存在（缺失则建 eco/ 目录 + 最小骨架；
/// 已存在则原样不动——绝不覆盖用户配置）。返回文件路径。
fn ensure_hooks_skeleton(data_dir: &std::path::Path) -> Result<std::path::PathBuf, String> {
    let path = data_dir.join("eco/hooks.json");
    if path.exists() {
        return Ok(path);
    }
    std::fs::create_dir_all(data_dir.join("eco"))
        .map_err(|e| format!("eco 目录创建失败: {e}"))?;
    let skeleton = "{\n  \"version\": 1,\n  \"hooks\": {}\n}\n";
    std::fs::write(&path, skeleton).map_err(|e| format!("hooks.json 创建失败: {e}"))?;
    Ok(path)
}

#[tauri::command(async)]
pub fn hooks_list(host: Host) -> Result<Value, String> {
    let data_dir = host.user_data_dir()?;
    // 空态先落骨架：设置页「打开配置文件」永远有文件可开（sys_reveal_path 要求
    // 文件存在），用户照骨架直接填 hooks
    let hooks_path = ensure_hooks_skeleton(&data_dir)?;
    let user_file = read_user_hooks_file(&data_dir)?;
    let disabled: Vec<String> = user_file
        .as_ref()
        .and_then(|v| v.get("disabled"))
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let disable_all = user_file
        .as_ref()
        .and_then(|v| v.get("disableAllHooks"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut items: Vec<Value> = Vec::new();
    // 用户级
    if let Ok(text) = std::fs::read_to_string(data_dir.join("eco/hooks.json")) {
        if let Some(entries) = hooks_entries_from(&text, "user") {
            items.extend(entries);
        }
    }
    // 插件源（启用中的插件；清单 hooks 字段或缺省 hooks/hooks.json）
    let plugins_dir = data_dir.join("eco/plugins");
    if let Ok(rd) = std::fs::read_dir(&plugins_dir) {
        let mut bases: Vec<_> = rd.flatten().map(|e| e.path()).collect();
        bases.sort();
        for base in bases {
            if !base.is_dir() {
                continue;
            }
            let state = std::fs::read_to_string(base.join("plugin-state.json")).ok();
            let state: Value =
                state.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
            if !state.get("enabled").and_then(Value::as_bool).unwrap_or(false) {
                continue; // 禁用插件的 hooks 不生效（Runtime 装载同口径）
            }
            let Some(version) = state.get("activeVersion").and_then(Value::as_str) else {
                continue;
            };
            let ver_dir = base.join(version);
            let Some(manifest) = read_plugin_json(&ver_dir) else {
                continue;
            };
            let hooks_path = match manifest
                .get("hooks")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            {
                Some(rel) => ver_dir.join(rel.trim_start_matches("./")),
                None => ver_dir.join("hooks/hooks.json"),
            };
            let Ok(text) = std::fs::read_to_string(&hooks_path) else {
                continue;
            };
            let prefix = format!("plugin:{}@{}", 
                base.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                version);
            if let Some(entries) = hooks_entries_from(&text, &prefix) {
                items.extend(entries);
            }
        }
    }
    Ok(json!({
        "disableAllHooks": disable_all,
        "disabled": disabled,
        "items": items,
        // 用户级配置文件路径（「打开配置文件」入口；空态已建骨架）
        "hooksPath": hooks_path.to_string_lossy().into_owned(),
    }))
}

/// D50 设置面：改写用户级 disabled 名单（全量替换语义——前端以 hooks_list 的
/// id 列表为真值源）。文件不存在则以最小骨架创建；写前 `.bak.<时间戳>` 备份
#[tauri::command(async)]
pub fn hooks_set_disabled(host: Host, disabled: Vec<String>) -> Result<Value, String> {
    let data_dir = host.user_data_dir()?;
    let path = data_dir.join("eco/hooks.json");
    ensure_hooks_skeleton(&data_dir)?;
    let mut root = read_user_hooks_file(&data_dir)?.unwrap_or_else(|| json!({ "version": 1, "hooks": {} }));
    if !root.is_object() {
        return Err("hooks.json 顶层须为对象（8061）".into());
    }
    // 写前备份（eb-tracker / Claude Code settings 同款 .bak.<iso> 口径）
    if path.exists() {
        let iso = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let bak = path.with_extension(format!("json.bak.{iso}"));
        let _ = std::fs::copy(&path, &bak);
    }
    root["version"] = json!(1);
    root["disabled"] = Value::Array(disabled.iter().map(|s| json!(s)).collect());
    if let Some(obj) = root.as_object_mut() {
        obj.entry("hooks").or_insert_with(|| json!({}));
    }
    let text = serde_json::to_string_pretty(&root)
        .map_err(|e| format!("hooks.json 序列化失败: {e}"))?;
    std::fs::write(&path, text).map_err(|e| format!("hooks.json 写入失败: {e}"))?;
    Ok(json!({ "disabled": disabled }))
}

#[cfg(test)]
mod hooks_skeleton_tests {
    use super::*;

    #[test]
    fn skeleton_created_when_missing_and_preserved_when_present() {
        let dir = std::env::temp_dir().join(format!("bbc-hooks-skel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = ensure_hooks_skeleton(&dir).unwrap();
        assert!(p.exists());
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!(v["version"], 1);
        assert!(v["hooks"].is_object());
        std::fs::write(&p, r#"{"version":1,"hooks":{"Stop":[]}}"#).unwrap();
        ensure_hooks_skeleton(&dir).unwrap();
        let again = std::fs::read_to_string(&p).unwrap();
        assert!(again.contains("Stop"), "用户配置不得被骨架覆盖: {again}");
    }
}

#[cfg(test)]
mod mcp_probe_tests {
    use super::{mcp_probe_hint, url_origin};

    #[test]
    fn url_origin_keeps_scheme_host_port() {
        assert_eq!(
            url_origin("http://172.16.105.109:30700/api/mcp").as_deref(),
            Some("http://172.16.105.109:30700/")
        );
        assert_eq!(
            url_origin("https://phebs.example.com/mcp").as_deref(),
            Some("https://phebs.example.com/")
        );
        assert_eq!(url_origin("not-a-url"), None);
    }

    #[test]
    fn probe_hint_classifies_auth_and_unreachable() {
        let (auth, hint) = mcp_probe_hint("连接失败: MCP 网关 HTTP 401: unauthorized");
        assert!(auth);
        assert!(hint.contains("SSO"));
        let (auth, hint) = mcp_probe_hint("Runtime 响应超时: mcp.test");
        assert!(!auth);
        assert!(hint.contains("不可达"));
    }
}
