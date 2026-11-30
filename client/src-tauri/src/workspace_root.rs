//! 根工作空间定位（D40 增量，2026-11-27 四次收终版）：
//!
//! **规范目录归规范，数据归数据**：
//! - 机器级文件（device-id/接入面令牌/bbrt.log/调度锁/公司日历）全在平台规范目录
//!   `{appData}/agent-runtime/`（macOS=~/Library/Application Support、Windows=
//!   %APPDATA%、Linux=~/.local/share）——随应用卸载被规范管理；
//! - **根工作空间**（全部用户数据的父目录，用户按 `u-{uid}` 隔离）默认落
//!   `~/.baobaochat/`（用户家目录、可见好找），app 启动最开始由向导**一次性**
//!   选择位置（setup 只做一次，不分用户），之后可整体迁移动（所有用户一起搬）。
//!   每个用户**不再单独**设置位置。
//!
//! 根位置记录在规范目录的 `workspace-root.json`（机器级配置一份）：缺失=未初始化
//! （解析回落默认 `~/.baobaochat`，向导触发）；指向默认=默认位置；指向其它=自选。
//!
//! ```text
//! {appData}/agent-runtime/                  ← 规范目录（机器级，卸载随应用管理）
//! ├── device-id  external-agent-token/.json  bbrt.log
//! ├── scheduler/{.scheduler-lock/, calendar-<year>.json}
//! └── workspace-root.json                   ← 根工作空间地址索引（全局一份）
//!
//! <根工作空间>/                             ← 默认 ~/.baobaochat/，setup 可自选其它盘
//! └── u-{uid}/                              ← 用户数据根（uid 隔离，D40 不变）
//!     ├── runtime.db(-wal/-shm)  agent/memory/  eco/  schedules/  asset_grants.json
//!     └── workspace/                        ← 该用户任务文件区（恒在数据根内）
//! ```
//! uid 已过 agent_bridge::user_dir_name 白名单，此处直接拼目录名。

use std::path::{Path, PathBuf};

/// 默认根工作空间：`~/.baobaochat/`。HOME 缺失回落当前目录（与
/// agent_bridge::home_dir / RT 侧 default_user_workspace 同口径）
pub fn default_root() -> PathBuf {
    #[cfg(test)]
    if let Some(d) = TEST_DEFAULT_ROOT.lock().unwrap().clone() {
        return d; // 测试覆写：不落真 HOME
    }
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".into());
    Path::new(&home).join(".baobaochat")
}

#[cfg(test)]
static TEST_DEFAULT_ROOT: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// 测试覆写默认根（仅 cfg(test)；与 WS_OVERRIDE_LOCK 串行锁配套防并行互踩）
#[cfg(test)]
pub(crate) fn use_default_root_for_test(dir: Option<PathBuf>) {
    *TEST_DEFAULT_ROOT.lock().unwrap() = dir;
}

/// 索引文件：规范目录下的 `workspace-root.json`（机器级配置一份，全局不分用户）
fn index_path(machine_root: &Path) -> PathBuf {
    machine_root.join("workspace-root.json")
}

/// 核心解析（machine_root 注入：索引随宿主参数走，测试天然自密）
fn resolve_from(machine_root: &Path) -> Option<PathBuf> {
    let raw = std::fs::read_to_string(index_path(machine_root)).ok()?;
    let v = serde_json::from_str::<serde_json::Value>(&raw).ok()?;
    let p = v["dataRoot"].as_str()?.trim().to_string();
    if p.is_empty() {
        return None;
    }
    Some(PathBuf::from(p))
}

/// 根工作空间解析：索引命中=自选位置；缺失/损坏=未初始化，回落默认 `~/.baobaochat`
pub fn resolve_root(machine_root: &Path) -> PathBuf {
    resolve_from(machine_root).unwrap_or_else(default_root)
}

/// 根工作空间是否已初始化（索引存在=setup 已完成；缺失=启动待向导）
pub fn is_initialized(machine_root: &Path) -> bool {
    index_path(machine_root).exists()
}

/// 当前是否处于默认位置（索引指向默认、或未初始化尚在兜底）
pub fn is_default_location(machine_root: &Path) -> bool {
    match resolve_from(machine_root) {
        Some(root) => root == default_root(),
        None => true,
    }
}

/// 写地址索引（setup 初始化/整体迁移完成后调用）
pub fn write_root_index(machine_root: &Path, root: &Path) -> Result<(), String> {
    if let Some(parent) = index_path(machine_root).parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("规范目录创建失败: {e}"))?;
    }
    let raw = serde_json::json!({ "version": 1, "dataRoot": root.display().to_string() });
    std::fs::write(
        index_path(machine_root),
        serde_json::to_string_pretty(&raw).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("地址索引写入失败: {e}"))
}

/// 整目录搬移：同卷 rename（原子、秒级）；跨卷回退递归拷贝+删源。
/// 目标父目录由调用侧先建；拷贝阶段不动源，全量成功才删源——中途失败旧数据完整。
pub fn move_dir(src: &Path, dst: &Path) -> Result<(), String> {
    if std::fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    copy_dir_recursive(src, dst)?;
    std::fs::remove_dir_all(src).map_err(|e| format!("旧目录清理失败（数据已在新位置）: {e}"))
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dst).map_err(|e| format!("目标目录创建失败: {e}"))?;
    for entry in std::fs::read_dir(src).map_err(|e| format!("源目录读取失败: {e}"))? {
        let entry = entry.map_err(|e| format!("源目录遍历失败: {e}"))?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            copy_dir_recursive(&from, &to)?;
        } else {
            std::fs::copy(&from, &to)
                .map_err(|e| format!("文件拷贝失败 {}: {e}", from.display()))?;
        }
    }
    Ok(())
}

/// dst 是否落在 src 内部（src/dst 均应为已 canonicalize 的路径）
pub fn is_inside(dst: &Path, src: &Path) -> bool {
    dst.starts_with(src)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 索引解析_缺失未初始化_命中与坏文件回退() {
        let machine = std::env::temp_dir().join(format!("bbc-wsroot-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&machine);
        std::fs::create_dir_all(&machine).unwrap();
        // 索引缺失 → 未初始化（回落默认根）
        assert!(!is_initialized(&machine));
        // 命中 → 自选根
        let moved = machine.parent().unwrap().join("D盘模拟/baobao-data");
        write_root_index(&machine, &moved).unwrap();
        assert!(is_initialized(&machine));
        assert_eq!(resolve_root(&machine), moved);
        // 坏 JSON → 未初始化兜底，不 panic
        std::fs::write(index_path(&machine), "not-json").unwrap();
        assert_eq!(resolve_root(&machine), default_root());
        let _ = std::fs::remove_dir_all(&machine);
    }

    #[test]
    fn 目录搬移_rename与嵌套拷贝_判内部() {
        let dir = std::env::temp_dir().join(format!("bbc-wsmove-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let src = dir.join("old/u-7");
        std::fs::create_dir_all(src.join("workspace/deep")).unwrap();
        std::fs::write(src.join("runtime.db"), "db-bytes").unwrap();
        std::fs::write(src.join("workspace/deep/a.txt"), "hello").unwrap();

        // 同卷 rename（目标父目录先建，目标本身不存在）
        let dst = dir.join("new/u-7");
        std::fs::create_dir_all(dst.parent().unwrap()).unwrap();
        move_dir(&src, &dst).unwrap();
        assert!(!src.exists());
        assert_eq!(
            std::fs::read_to_string(dst.join("runtime.db")).unwrap(),
            "db-bytes"
        );
        assert_eq!(
            std::fs::read_to_string(dst.join("workspace/deep/a.txt")).unwrap(),
            "hello"
        );

        // 嵌套多目录拷贝
        let src2 = dir.join("old2");
        std::fs::create_dir_all(src2.join("a/b")).unwrap();
        std::fs::write(src2.join("a/b/f.txt"), "x").unwrap();
        let dst2 = dir.join("new2");
        move_dir(&src2, &dst2).unwrap();
        assert!(!src2.exists());
        assert_eq!(
            std::fs::read_to_string(dst2.join("a/b/f.txt")).unwrap(),
            "x"
        );

        // is_inside 判定（canonicalize 后前缀比较）
        let root = std::fs::canonicalize(dir.join("new/u-7")).unwrap();
        let inner = std::fs::canonicalize(dir.join("new/u-7/workspace")).unwrap();
        let outer = std::fs::canonicalize(&dir).unwrap();
        assert!(is_inside(&inner, &root));
        assert!(!is_inside(&root, &inner));
        assert!(!is_inside(&outer, &root)); // 外层不算内部
        let _ = std::fs::remove_dir_all(&dir);
    }
}
