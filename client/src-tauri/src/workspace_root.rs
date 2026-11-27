//! 工作空间位置（D40 增量，2026-11-27 二次拍板+三次收正）：
//!
//! **`~/.baobaochat/` 是软件固定总入口（不可挪动）**——设备号、外部接入面令牌/
//! 端口发现、调度锁、公司日历、bbrt.log、地址索引都在这，以及**未初始化时的默认
//! 数据根兜底**（`data/`）。appData（`{appData}/com.baobaochat.client/`）不再存放
//! 任何我们写入的数据（WebView 自身存储归系统管，非业务数据）。
//!
//! **可挪动的是「某个用户自己的工作空间」（用户数据根）**：`accounts/<uid>.json`
//! 地址索引 `{"dataRoot": ...}` 决定其位置；**索引缺失=该账号未初始化**（首次登录
//! 走 setup 向导选位置，一键默认或自选其它盘）。三态语义：
//! - 索引缺失 → 未初始化（解析回落默认 `~/.baobaochat/data`，headless/外部调用可用）
//! - 索引指向默认 → 已初始化且处于默认位置
//! - 索引指向其它 → 已初始化且自选位置
//!
//! ```text
//! ~/.baobaochat/                           # 固定总入口
//! ├── device-id / external-agent-token / external-agent.json / bbrt.log
//! ├── scheduler/{.scheduler-lock/, calendar-<year>.json}
//! ├── accounts/<uid>.json                  # 地址索引（缺失=未初始化）
//! └── data/u-{uid}/                        # 默认数据根（未 setup 兜底）
//!     └── workspace/                       # 工作区恒在数据根内（随根整体搬移）
//! <dataRoot>/u-{uid}/                      # setup 自选后的数据根（与默认完全同构）
//! ```
//! 搬移/初始化语义见 [`crate::agent_bridge::AgentHost::relocate_user_root`]；
//! uid 已过 agent_bridge::user_dir_name 白名单，此处直接拼文件名不再重复净化。

use std::path::{Path, PathBuf};

/// 软件固定总入口 `~/.baobaochat/`。HOME 缺失回落当前目录，与
/// agent_bridge::home_dir / RT 侧 default_user_workspace 同口径
pub fn entry_root() -> PathBuf {
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".into());
    Path::new(&home).join(".baobaochat")
}

/// 总入口下 accounts 目录（地址索引所在）
pub fn accounts_dir() -> PathBuf {
    #[cfg(test)]
    if let Some(d) = TEST_ACCOUNTS_DIR.lock().unwrap().clone() {
        return d; // 测试覆写：relocate 全链路测试不读写真 HOME
    }
    entry_root().join("accounts")
}

/// 默认数据根父目录（未初始化兜底）：`~/.baobaochat/data`。用户数据根恒为
/// `<dataRoot>/u-{uid}`，默认与自选完全同构
pub fn default_data_root() -> PathBuf {
    #[cfg(test)]
    if let Some(d) = TEST_DEFAULT_DATA_ROOT.lock().unwrap().clone() {
        return d; // 测试覆写：不落真 HOME
    }
    entry_root().join("data")
}

#[cfg(test)]
static TEST_DEFAULT_DATA_ROOT: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// 测试覆写默认数据根（仅 cfg(test)；与 accounts 覆写配套——同进程并行测试
/// 无第二个消费者）
#[cfg(test)]
pub(crate) fn use_default_data_root_for_test(dir: Option<PathBuf>) {
    *TEST_DEFAULT_DATA_ROOT.lock().unwrap() = dir;
}

#[cfg(test)]
static TEST_ACCOUNTS_DIR: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// 测试覆写 accounts 目录（仅 cfg(test) 可见；桥级 relocate 测试用——
/// 单实例语义下同进程并行测试无第二个消费者）。传 None 还原
#[cfg(test)]
pub(crate) fn use_accounts_dir_for_test(dir: Option<PathBuf>) {
    *TEST_ACCOUNTS_DIR.lock().unwrap() = dir;
}

/// 核心解析（base 注入：测试不突变进程级 HOME）
fn resolve_from(base: &Path, uid: &str) -> Option<PathBuf> {
    let idx = base.join(format!("{uid}.json"));
    let raw = std::fs::read_to_string(idx).ok()?;
    let v = serde_json::from_str::<serde_json::Value>(&raw).ok()?;
    let p = v["dataRoot"].as_str()?.trim().to_string();
    if p.is_empty() {
        return None;
    }
    Some(PathBuf::from(p))
}

/// 自选数据根（索引命中 Some；缺失/损坏/空值=None=未初始化，回落默认位置）
pub fn resolve_custom_root(uid: &str) -> Option<PathBuf> {
    resolve_from(&accounts_dir(), uid)
}

fn has_index_at(base: &Path, uid: &str) -> bool {
    base.join(format!("{uid}.json")).exists()
}

/// 该账号是否已初始化（索引存在=setup 已完成；缺失=首次登录待向导）
pub fn is_initialized(uid: &str) -> bool {
    has_index_at(&accounts_dir(), uid)
}

/// 当前是否处于默认位置：解析出的数据根与默认 dataRoot 同路（初始化时选了默认、
/// 或回默认后索引指向默认，都算默认）
pub fn is_default_location(uid: &str) -> bool {
    match resolve_custom_root(uid) {
        Some(root) => root == default_data_root(),
        None => true, // 未初始化=尚在默认兜底
    }
}

fn write_index(base: &Path, uid: &str, root: &Path) -> Result<(), String> {
    std::fs::create_dir_all(base).map_err(|e| format!("accounts 目录创建失败: {e}"))?;
    let raw = serde_json::json!({ "version": 1, "dataRoot": root.display().to_string() });
    std::fs::write(
        base.join(format!("{uid}.json")),
        serde_json::to_string_pretty(&raw).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("地址索引写入失败: {e}"))
}

/// 写地址索引（setup 初始化/搬移完成后调用；清索引不再使用——清了会被判定为
/// 未初始化重新触发向导，保留函数仅供测试）
fn write_at(base: &Path, uid: &str, root: &Path) -> Result<(), String> {
    write_index(base, uid, root)
}

/// 清除地址索引=回到未初始化态（下次登录重新进 setup 向导；仅供测试与调试，
/// 业务链路不使用——「回默认位置」应写索引指向默认而非清除）
#[allow(dead_code)]
pub(crate) fn clear_account_index_for_test(uid: &str) -> Result<(), String> {
    match std::fs::remove_file(accounts_dir().join(format!("{uid}.json"))) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("地址索引删除失败: {e}")),
    }
}

/// 写地址索引（setup 初始化/搬移完成后调用）
pub fn write_account_index(uid: &str, root: &Path) -> Result<(), String> {
    write_at(&accounts_dir(), uid, root)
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
        let base = std::env::temp_dir().join(format!("bbc-wsroot-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        // 索引缺失 → 未初始化（None=回落默认）
        assert!(!has_index_at(&base, "7"));
        assert_eq!(resolve_from(&base, "7"), None);
        // 命中 → 自选根
        let moved = base.parent().unwrap().join("D盘模拟/baobao-data");
        write_at(&base, "7", &moved).unwrap();
        assert!(has_index_at(&base, "7"));
        assert_eq!(resolve_from(&base, "7"), Some(moved.clone()));
        // 坏 JSON → None（未初始化兜底，不 panic）
        std::fs::write(base.join("8.json"), "not-json").unwrap();
        assert_eq!(resolve_from(&base, "8"), None);
        let _ = std::fs::remove_dir_all(&base);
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
