//! 平台内置插件（bbc-platform）：随壳编译分发（include_str!），拉起 RT 前对账安装。
//!
//! 设计（2026-12-27 拍板）：
//! - 纯 skill 插件，平台知识（环境变量/占位符/目录约定）——知识随版本演进，必须
//!   与 app 版本严格对齐，故 version 取壳版本（CARGO_PKG_VERSION，set-version 顶版
//!   即跟随）：每次出包必是新版本号 → 走新版本目录 + GC 旧目录，天然「升级即覆盖」，
//!   且避开同版本号重装只逐文件覆盖、不清已删文件的坑（plugin_write_files 语义）。
//! - 时机：ensure_running 在 spawn_child 之前（agent_bridge）——RT 启动时 skill_roots
//!   直接扫到，不需要 tools.reload；MCP 装配由 ensure_running 尾部的全量重推兜底。
//! - 不可禁用/不可卸载：守门在 plugin_commands（set_enabled/remove_local 读 state 的
//!   bundled 标记拒绝）；本模块对账时强制 enabled=true（纠正手改 plugin-state.json 的
//!   残留），RT 侧 skill_roots 按恒为启用的 state 扫描，零改动。
//! - 不进市场、不记服务端安装态：纯文件操作，离线可装；失败只告警不阻断登录，
//!   下次启动幂等重试（state 未切走时旧版继续可用）。
//! - 用户想覆盖内容：在 eco/skills/<同名技能>/ 放自己的 SKILL.md（生态根优先），
//!   升级不触碰；本插件整包不可覆盖。

use serde_json::{json, Value};
use std::fs;
use std::path::Path;

/// 内置插件 id（字典序排在插件根最前，skill 目录区 50 行上限内不被插件挤掉）
pub(crate) const BUNDLED_ID: &str = "bbc-platform";

/// 内置包内容（构建期校验文件存在；plugin.json 的 version 是占位，安装时改写为壳版本）
const BUNDLED_FILES: &[(&str, &str)] = &[
    (
        ".bbc-plugin/plugin.json",
        include_str!("../bundled-plugins/bbc-platform/.bbc-plugin/plugin.json"),
    ),
    (
        "skills/bbc-runtime-env/SKILL.md",
        include_str!("../bundled-plugins/bbc-platform/skills/bbc-runtime-env/SKILL.md"),
    ),
    (
        "skills/bbc-plugin-vars/SKILL.md",
        include_str!("../bundled-plugins/bbc-platform/skills/bbc-plugin-vars/SKILL.md"),
    ),
    (
        "skills/bbc-paths-secrets/SKILL.md",
        include_str!("../bundled-plugins/bbc-platform/skills/bbc-paths-secrets/SKILL.md"),
    ),
    (
        // 2026-12-27 自 hermes-agent-main（hermes-agent-skill-authoring）适配改写：
        // 教模型写技能本身——路径/工具/生效语义全部换成 BaobaoChat 口径
        "skills/bbc-skill-authoring/SKILL.md",
        include_str!("../bundled-plugins/bbc-platform/skills/bbc-skill-authoring/SKILL.md"),
    ),
];

/// 内置插件版本 = 壳版本（单一真相源 Cargo.toml；set-version.sh 顶版即跟随）
pub(crate) fn bundled_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// state 是否标记为平台内置
fn state_bundled(state: &Value) -> bool {
    state.get("bundled").and_then(Value::as_bool).unwrap_or(false)
}

/// 对账安装（ensure_running 在锁内、spawn 前调用；纯文件操作）：
/// state 缺失/坏 JSON（read_state 回落空对象）或 activeVersion ≠ 内置版本 → 安装；
/// 相等但 bundled 标记缺失或 enabled ≠ true → 补写 state。失败告警不阻断。
pub(crate) fn ensure_bundled_plugins(user_dir: &Path) {
    let root = user_dir.join("eco/plugins").join(BUNDLED_ID);
    let version = bundled_version();
    let state = crate::plugin_commands::read_state(&root);
    let active = state.get("activeVersion").and_then(Value::as_str).unwrap_or("");
    let enabled = state.get("enabled").and_then(Value::as_bool).unwrap_or(true);
    if active == version && enabled && state_bundled(&state) {
        return; // 版本与状态都对齐，零写盘
    }
    if active != version {
        if let Err(e) = install_bundled(&root, version) {
            crate::hlog!("[bbc-plugin] 内置插件 {BUNDLED_ID} 安装失败于 {}（下次启动重试）: {e}", root.display());
            return;
        }
        crate::hlog!("[bbc-plugin] 内置插件 {BUNDLED_ID} 已安装 v{version}（此前 v{active}）");
    }
    // bundled 强制启用：手改 plugin-state.json 的残留每次启动纠正（守门在 plugin_commands）
    let mut state = crate::plugin_commands::read_state(&root);
    state["enabled"] = json!(true);
    state["bundled"] = json!(true);
    if let Err(e) = crate::plugin_commands::write_state(&root, &state) {
        crate::hlog!("[bbc-plugin] 内置插件 state 写入失败: {e}");
    }
}

/// 落盘 + 激活：版本目录写入（plugin.json 的 version 改写为壳版本）→ 契约键冲突
/// 检测（同口径；内置包现无 config，将来加配置自动生效）→ 切 activeVersion → GC 旧
/// 版本目录。差异于 plugin_write_files command：无事件源/MCP/专家组件，跳过对应
/// 副作用；push_mcp_assembly/emit 由调用链（ensure_running 尾部全量重推）兜底。
fn install_bundled(root: &Path, version: &str) -> Result<(), String> {
    let ver_dir = root.join(version);
    fs::create_dir_all(&ver_dir).map_err(|e| format!("版本目录创建失败: {e}"))?;
    for (rel, text) in BUNDLED_FILES {
        let dest = ver_dir.join(rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("目录创建失败 {}: {e}", rel))?;
        }
        let content = if rel.ends_with("plugin.json") {
            let mut m: Value = serde_json::from_str(text)
                .map_err(|e| format!("内置清单损坏: {e}"))?;
            m["version"] = json!(version);
            serde_json::to_string_pretty(&m).map_err(|e| e.to_string())?
        } else {
            (*text).to_string()
        };
        fs::write(&dest, content).map_err(|e| format!("文件写入失败 {}: {e}", rel))?;
    }
    // 与市场安装同口径跑一遍冲突检测（内置包契约键为空时直接放行）
    if let Some(plugins_dir) = root.parent() {
        crate::plugin_commands::check_config_key_conflicts(plugins_dir, BUNDLED_ID, &ver_dir)?;
    }
    let mut state = crate::plugin_commands::read_state(root);
    state["activeVersion"] = json!(version);
    crate::plugin_commands::write_state(root, &state)
        .map_err(|e| format!("state 写入失败（root 存在={}）: {e}", root.exists()))?;
    let stale = crate::plugin_commands::gc_stale_versions(root, version);
    if !stale.is_empty() {
        crate::hlog!("[bbc-plugin] {BUNDLED_ID} 已清理旧版本目录: {}", stale.join(", "));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::path::PathBuf;

    /// 临时目录树（同 plugin_commands::tests 风格，不引 tempfile 依赖）。
    /// 放 target/ 下而非 temp_dir：沙箱里跑 cargo test 时 TMPDIR 指向 bbc-sec-run
    /// 目录、命令收尾即被清——写到一半父树被删会 ENOENT（真机无此问题，但 CI
    /// 与本地全量跑都走这类环境，临时根随 target 生命周期最稳）
    fn scratch(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-tmp")
            .join(format!("bbc-bundled-test-{}", std::process::id()))
            .join(name);
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn ensure(dir: &Path) {
        ensure_bundled_plugins(dir);
    }

    fn state_of(user_dir: &Path) -> Value {
        crate::plugin_commands::read_state(
            &user_dir.join("eco/plugins").join(BUNDLED_ID),
        )
    }

    fn ver_dir(user_dir: &Path, ver: &str) -> PathBuf {
        user_dir.join("eco/plugins").join(BUNDLED_ID).join(ver)
    }

    fn write_state_raw(user_dir: &Path, state: Value) {
        crate::plugin_commands::write_state(
            &user_dir.join("eco/plugins").join(BUNDLED_ID),
            &state,
        )
        .unwrap();
    }

    #[test]
    fn first_install_writes_files_state_and_app_version() {
        let dir = scratch("first-install");
        ensure(&dir);
        let v = bundled_version();
        let manifest: Value = serde_json::from_str(
            &fs::read_to_string(ver_dir(&dir, v).join(".bbc-plugin/plugin.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(manifest["version"], json!(v)); // 清单 version 改写为壳版本
        assert_eq!(manifest["name"], json!(BUNDLED_ID));
        for rel in ["skills/bbc-runtime-env/SKILL.md", "skills/bbc-plugin-vars/SKILL.md", "skills/bbc-paths-secrets/SKILL.md", "skills/bbc-skill-authoring/SKILL.md"] {
            assert!(ver_dir(&dir, v).join(rel).is_file(), "{rel} 缺失");
        }
        let s = state_of(&dir);
        assert_eq!(s["activeVersion"], json!(v));
        assert_eq!(s["enabled"], json!(true));
        assert_eq!(s["bundled"], json!(true));
    }

    #[test]
    fn upgrade_moves_to_new_dir_and_gcs_old() {
        let dir = scratch("upgrade-gc");
        // 预置「旧版本」：state 指向 0.0.9 且旧目录有文件
        write_state_raw(&dir, json!({"activeVersion": "0.0.9", "enabled": true, "bundled": true}));
        let old = ver_dir(&dir, "0.0.9");
        fs::create_dir_all(old.join("skills/old")).unwrap();
        fs::write(old.join("skills/old/SKILL.md"), "old").unwrap();
        ensure(&dir);
        let v = bundled_version();
        assert!(ver_dir(&dir, v).join(".bbc-plugin/plugin.json").is_file());
        assert!(!old.exists(), "旧版本目录应被 GC");
        let s = state_of(&dir);
        assert_eq!(s["activeVersion"], json!(v));
        assert_eq!(s["enabled"], json!(true));
    }

    #[test]
    fn same_version_skips_reinstall() {
        let dir = scratch("same-version");
        ensure(&dir);
        let v = bundled_version();
        // 同版本目录里放一个内置包不含的多余文件
        let marker = ver_dir(&dir, v).join("skills/stray.md");
        fs::write(&marker, "stray").unwrap();
        ensure(&dir); // 版本对齐 → 跳过，不重装不清目录
        assert!(marker.is_file(), "同版本对账不应重装（多余文件应保留）");
    }

    #[test]
    fn hand_disabled_state_is_corrected_and_bundled_flag_backfilled() {
        let dir = scratch("enable-fix");
        // 旧机制装的（无 bundled 标记）且被手改成 disabled——版本对齐也要纠正
        write_state_raw(&dir, json!({"activeVersion": bundled_version(), "enabled": false}));
        ensure(&dir);
        let s = state_of(&dir);
        assert_eq!(s["enabled"], json!(true));
        assert_eq!(s["bundled"], json!(true));
    }
}
