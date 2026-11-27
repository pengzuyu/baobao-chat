//! 附件图片显示授权（2026-11-26）：assetProtocol scope 的运行时授权清单落盘。
//!
//! 背景：工作台气泡要显示本机图片缩略图（convertFileSrc→asset:// 协议）。
//! Tauri 的 asset scope 只能静态配置或经 plugin-dialog open() 自动加入——拖拽/
//! 粘贴进来的路径前者拿不到授权，且应用重启后 scope 清空（历史气泡图片全挂）。
//! 方案：壳侧维护一份授权清单（应用数据目录 JSON 落盘：全量文件级路径 +
//! 会话关联），登录时逐条加入 webview asset scope 恢复；删除会话时按关联
//! 清理。scope 只加文件级条目，不开放目录（webview 可读面=用户发过的图片
//! 原文件，面最窄）。
//!
//! 按用户分区（D40）：清单落当前用户数据目录 u-{uid}/asset_grants.json，随
//! AgentHost::switch_user 重绑——另一账号发过的图片路径不在本账号清单里。

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;

/// 落盘形态：{"grants":[...], "sessions":{sid:[...]}}
#[derive(serde::Serialize, serde::Deserialize, Default)]
struct Store {
    grants: BTreeSet<String>,
    sessions: HashMap<String, Vec<String>>,
}

/// 授权清单（进程级；Mutex 保护落盘读写）
pub struct AssetGrants {
    /// 当前落盘文件（用户数据目录下 asset_grants.json；未登录 None——无落盘目标）
    path: Mutex<Option<PathBuf>>,
    inner: Mutex<Store>,
    /// webview asset scope 恢复用的句柄（重绑时重新加入；测试传 None 跳过）
    app: Option<tauri::AppHandle>,
}

impl AssetGrants {
    /// 装配：启动时未登录——清单为空、无落盘目标，待用户登录后 [`Self::rebind`] 载入
    pub fn new(app: Option<tauri::AppHandle>) -> Self {
        Self {
            path: Mutex::new(None),
            inner: Mutex::new(Store::default()),
            app,
        }
    }

    /// 用户切换重绑（D40；lib.rs 经 host.on_user_switch 登记）：换到新用户数据目录、
    /// 重载其清单并把历史条目重新加入 webview scope（文件损坏/缺失按空清单起步）；
    /// None=登出（内存清空、无落盘目标）
    pub fn rebind(&self, user_data_dir: Option<PathBuf>) {
        let path = user_data_dir.map(|d| d.join("asset_grants.json"));
        let inner: Store = path
            .as_ref()
            .and_then(|p| fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let paths: Vec<String> = inner.grants.iter().cloned().collect();
        {
            // 锁序恒 path→inner（persist 同序）
            let mut p = self.path.lock().unwrap_or_else(|e| e.into_inner());
            *self.inner.lock().unwrap_or_else(|e| e.into_inner()) = inner;
            *p = path;
        }
        if let Some(app) = &self.app {
            allow_scope(app, &paths);
        }
    }

    /// 会话登记一批图片（agent_input 带图时调用）：全量清单 + 会话关联落盘
    pub fn grant_session(&self, session_id: &str, paths: &[String]) {
        let mut changed = false;
        {
            let mut s = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            let existing: Vec<String> = s.sessions.get(session_id).cloned().unwrap_or_default();
            let mut sess: Vec<String> = existing;
            for p in paths {
                changed |= s.grants.insert(p.clone());
                if !sess.contains(p) {
                    sess.push(p.clone());
                    changed = true;
                }
            }
            s.sessions.insert(session_id.to_string(), sess);
        }
        if changed {
            self.persist();
        }
    }

    /// 会话删除清理：从全量清单与会话关联中移除该会话登记的路径
    pub fn revoke_session(&self, session_id: &str) -> Vec<String> {
        let removed = {
            let mut s = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            let Some(paths) = s.sessions.remove(session_id) else {
                return vec![];
            };
            for p in &paths {
                s.grants.remove(p);
            }
            paths
        };
        self.persist();
        removed
    }

    /// 当前全量清单（scope 恢复/测试）
    pub fn list(&self) -> Vec<String> {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .grants
            .iter()
            .cloned()
            .collect()
    }

    fn persist(&self) {
        let path = self.path.lock().unwrap_or_else(|p| p.into_inner());
        let Some(path) = path.as_ref() else {
            return; // 未登录：无落盘目标
        };
        let s = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let tmp = path.with_extension("json.tmp");
        if fs::write(&tmp, serde_json::to_string(&*s).unwrap_or_default()).is_ok() {
            let _ = fs::rename(&tmp, path);
        }
    }
}

/// webview asset scope 追加（protocol-asset feature；窗口缺失静默跳过——测试）
pub fn allow_scope(app: &tauri::AppHandle, paths: &[String]) {
    use tauri::Manager;
    if let Some(win) = app.get_webview_window("main") {
        let scope = win.asset_protocol_scope();
        for p in paths {
            let _ = scope.allow_file(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 登记落盘与重载恢复_会话清理() {
        let dir = std::env::temp_dir().join(format!("bbc-asset-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        // 未登录：登记只在内存、不落盘（D40）
        let grants = AssetGrants::new(None);
        grants.grant_session("s0", &["/tmp/none.png".into()]);
        assert!(!dir.join("asset_grants.json").exists());
        // 登录后重绑到用户目录：登记落盘
        grants.rebind(Some(dir.clone()));
        assert!(grants.list().is_empty(), "重绑须丢弃未登录期间的内存清单");
        grants.grant_session("s1", &["/tmp/a.png".into(), "/tmp/b.png".into()]);
        grants.grant_session("s2", &["/tmp/c.png".into()]);
        grants.grant_session("s1", &["/tmp/a.png".into()]); // 幂等
        assert_eq!(grants.list().len(), 3);
        // 重载恢复（换账号再回来）
        let other = dir.join("other");
        grants.rebind(Some(other.clone()));
        assert!(grants.list().is_empty(), "另一账号的清单不可见");
        grants.rebind(Some(dir.clone()));
        assert_eq!(grants.list().len(), 3);
        // 删会话清理其关联
        let removed = grants.revoke_session("s1");
        assert_eq!(removed.len(), 2);
        assert_eq!(grants.list().len(), 1);
        assert!(grants.revoke_session("s1").is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn 登出解绑后不落盘() {
        let dir = std::env::temp_dir().join(format!("bbc-asset-logout-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let grants = AssetGrants::new(None);
        grants.rebind(Some(dir.clone()));
        grants.grant_session("s1", &["/tmp/a.png".into()]);
        grants.rebind(None);
        assert!(grants.list().is_empty());
        // 登出态再登记：无落盘目标
        grants.grant_session("s2", &["/tmp/x.png".into()]);
        // 文件仍是登出前的内容（s1 一条）
        let reloaded = AssetGrants::new(None);
        reloaded.rebind(Some(dir.clone()));
        assert_eq!(reloaded.list().len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }
}
