//! 工作空间位置（D40 增量，2026-11-27 二次拍板：账号数据根可整体挪动）：
//!
//! `~/.baobaochat/` 是软件总入口，但**只保留一个地址索引**（`accounts/<uid>.json`
//! 的 `{"dataRoot": ...}`）——用户级数据根的实际位置由它决定，缺失=默认位置。
//! 动机：Windows 上 AppData 全在 C 盘，用户需要能把数据整体指到 D 盘等任意位置。
//!
//! 布局（默认=索引缺失，与 D40 基线完全一致；自选=索引命中）：
//! ```text
//! ~/.baobaochat/accounts/<uid>.json        # 地址索引（唯一常驻项）
//! 默认：{appData}/agent-runtime/u-{uid}/    # 用户数据根（runtime.db/记忆/定时任务/插件）
//!       ~/.baobaochat/u-{uid}/workspace     # 默认工作区（避开 AppData，D40 既有拍板）
//! 自选：<dataRoot>/u-{uid}/                 # 数据根整体落自选位置
//!       <dataRoot>/u-{uid}/workspace        # 默认工作区跟随（库与任务文件不再分居两处）
//! ```
//! 搬移语义见 [`crate::agent_bridge::AgentHost::relocate_user_root`]；uid 已过
//! agent_bridge::user_dir_name 白名单，此处直接拼文件名不再重复净化。

use std::path::{Path, PathBuf};

/// 总入口下 accounts 目录（地址索引所在）。HOME 缺失回落当前目录，与
/// agent_bridge::home_dir / RT 侧 default_user_workspace 同口径
pub fn accounts_dir() -> PathBuf {
    #[cfg(test)]
    if let Some(d) = TEST_ACCOUNTS_DIR.lock().unwrap().clone() {
        return d; // 测试覆写：relocate 全链路测试不读写真 HOME
    }
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".into());
    Path::new(&home).join(".baobaochat").join("accounts")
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

/// 自选数据根（索引命中 Some；缺失/损坏/空值=None 用默认位置）
pub fn resolve_custom_root(uid: &str) -> Option<PathBuf> {
    resolve_from(&accounts_dir(), uid)
}

fn is_default_from(base: &Path, uid: &str) -> bool {
    !base.join(format!("{uid}.json")).exists()
}

/// 该账号当前是否处于默认位置（索引文件不存在=默认）
pub fn is_default_location(uid: &str) -> bool {
    is_default_from(&accounts_dir(), uid)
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

fn clear_index(base: &Path, uid: &str) -> Result<(), String> {
    match std::fs::remove_file(base.join(format!("{uid}.json"))) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("地址索引删除失败: {e}")),
    }
}

/// 写地址索引（搬移完成后调用）
pub fn write_account_index(uid: &str, root: &Path) -> Result<(), String> {
    write_index(&accounts_dir(), uid, root)
}

/// 清除地址索引=回默认位置（索引不存在是幂等成功）
pub fn clear_account_index(uid: &str) -> Result<(), String> {
    clear_index(&accounts_dir(), uid)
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
    fn 索引解析_缺失为None_命中与坏文件回退() {
        let base = std::env::temp_dir().join(format!("bbc-wsroot-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        // 索引缺失 → None（默认位置）
        assert_eq!(resolve_from(&base, "7"), None);
        // 命中 → 自选根
        let moved = base.parent().unwrap().join("D盘模拟/baobao-data");
        write_index(&base, "7", &moved).unwrap();
        assert_eq!(resolve_from(&base, "7"), Some(moved.clone()));
        assert!(!is_default_from(&base, "7"));
        // 坏 JSON → None
        std::fs::write(base.join("8.json"), "not-json").unwrap();
        assert_eq!(resolve_from(&base, "8"), None);
        // 清除 → 回默认
        clear_index(&base, "7").unwrap();
        assert!(is_default_from(&base, "7"));
        assert_eq!(resolve_from(&base, "7"), None);
        // 清除不存在的索引=幂等成功
        clear_index(&base, "7").unwrap();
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
