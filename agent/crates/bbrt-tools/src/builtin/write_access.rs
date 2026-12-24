//! 写权限模型（2026-12-15 用户拍板）：工作根外的写一律走审批，不设硬拦截。
//!
//! 口径（2026-12-15 二修：用户明示「不再设置硬拒这种机制，所有的都是审批」）：
//! - 会话当前工作根（∪ 例外可写目录）内的写：自动放行（不再逐次问）；
//! - **其余任何路径**（已登记项目、用户工作空间、系统目录、数据目录……）的写：
//!   ask/auto-edit 弹审批卡（本次精确目标 / 本会话若干目录）；**full-auto 放行**
//!   （与读审批 2026-12-25 拍板同口径）；
//! - 审批粒度的「目录」：命已登记项目/用户工作空间时可写根=那个根（本会话可写
//!   整棵树）；完全界外时回落到目标所在目录（父目录），不把整个 `/` 一口气授出；
//! - 授权只活到本会话（不做永久）。
//!
//! 与读审批（read_access）同构，差异在授权落地方式：读是「知情」动作，执行层
//! 用票据校验；写是「结果」动作，批准的可写目录由 pipeline 在 `session_env` 里
//! 并入 `PathPolicy::writable_exceptions`，于是各 builtin 的 `validate(Write)` 自然
//! 放行。**未批准的目标仍是 8020**——那是「没批准就写不进」的深度防御（子代理/
//! 专家直调 execute 无审批链天然被拦），不是「不给审批机会」。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use bbrt_sec::memory::GrantScope;
use bbrt_sec::sandbox::path::{read_realpath, PathIntent};

use super::{cmd, resolve_against, str_arg, ExecEnv};

/// 写类工具（会落盘的内置工具；run_command 的写意图按命令词法解析）
const WRITE_TOOLS: &[&str] = &["write_file", "edit_file", "run_command"];

/// 工具名是否写审批适用
pub(crate) fn is_write_tool(tool: &str) -> bool {
    WRITE_TOOLS.contains(&tool)
}

/// 从工具参数提取写目标（绝对路径，未规范化）。
/// - write_file/edit_file：`path`（`file_path` 别名）——缺省空（由工具自身报 8002）；
///   edit_file 的 `files[]` 多文件批改展开为多个目标；
/// - run_command：命令词法的写意图目标（与执行层预检同源，见 [`cmd::write_paths`]）。
pub(crate) fn write_targets_of(
    env: &ExecEnv,
    tool: &str,
    args: &serde_json::Value,
) -> Vec<PathBuf> {
    match tool {
        "write_file" | "edit_file" => {
            let files: Vec<PathBuf> = args
                .get("files")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str())
                        .map(|p| resolve_against(&env.workspace, p))
                        .collect()
                })
                .unwrap_or_default();
            if !files.is_empty() {
                return files;
            }
            str_arg(args, "path")
                .or_else(|| str_arg(args, "file_path"))
                .map(|p| vec![resolve_against(&env.workspace, &p)])
                .unwrap_or_default()
        }
        "run_command" => {
            let Some(cmd_text) = cmd::command_text(args) else {
                return Vec::new();
            };
            let cwd = str_arg(args, "cwd")
                .map(|c| resolve_against(&env.workspace, &c))
                .unwrap_or_else(|| env.workspace.clone());
            cmd::write_paths(&cwd, &cmd_text)
                .into_iter()
                .map(|(_, abs)| abs)
                .collect()
        }
        _ => Vec::new(),
    }
}

/// 门控判定结论
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WriteDecision {
    /// 放行（界内 / 已授权 / full-auto）
    Allowed,
    /// 需用户审批：`targets`=本次要写的越界目标；`roots`=可授权的目录；
    /// `allow_session`=这些目录能否做**会话级**授权（2026-12-15 A+：只有
    /// 用户工作空间/已登记项目可以；其余路径只能「本次」）
    NeedsApproval {
        targets: Vec<PathBuf>,
        roots: Vec<PathBuf>,
        allow_session: bool,
    },
}

/// 单会话写授权集
#[derive(Debug, Default)]
struct Grants {
    /// 「本会话」批准的可写根（整棵树）
    roots: Vec<PathBuf>,
    /// 「本次」批准的目标（精确路径；执行完由 pipeline 消费清空）
    once: Vec<PathBuf>,
}

/// 会话写授权登记表（进程级单例；PipelineExecutor 持 Arc，session_env 共享）
#[derive(Debug, Default)]
pub(crate) struct WriteAccess {
    inner: Mutex<HashMap<String, Grants>>,
}

impl WriteAccess {
    /// 门控判定（不消费授权）。界内/已授权 → Allowed；其余一律 → NeedsApproval
    /// （2026-12-15 二修：不再有「不可批」的路径）
    pub(crate) fn decide(&self, env: &ExecEnv, targets: &[PathBuf]) -> WriteDecision {
        let Some((roots, pending)) = pending_targets(env, targets) else {
            return WriteDecision::Allowed;
        };
        if env.full_auto {
            return WriteDecision::Allowed;
        }
        // A+（2026-12-15）：会话级授权只给「用户工作空间/已登记项目」这一档；
        // 任一目标落在其它路径 → 只能「本次」
        let allow_session = pending.iter().all(|t| {
            env.approval_write_roots
                .iter()
                .any(|r| t.starts_with(canonical(r)))
        });
        WriteDecision::NeedsApproval {
            targets: pending,
            roots,
            allow_session,
        }
    }

    /// 待审批的目录（record_grant 用；无需审批时 None）
    pub(crate) fn approval_roots(
        &self,
        env: &ExecEnv,
        targets: &[PathBuf],
    ) -> Option<Vec<PathBuf>> {
        pending_targets(env, targets).map(|(roots, _)| roots)
    }

    /// 审批通过落授权：session=整个可写根（仅限用户工作空间/已登记项目，
    /// 2026-12-15 A+ 收窄）；once=精确目标；permanent 不支持
    /// （与读审批同口径：写授权不跨会话记忆）
    pub(crate) fn record_grant(
        &self,
        env: &ExecEnv,
        session_id: &str,
        roots: &[PathBuf],
        targets: &[PathBuf],
        scope: GrantScope,
    ) -> Result<(), String> {
        let mut g = self.lock();
        let grants = g.entry(session_id.to_string()).or_default();
        match scope {
            GrantScope::Permanent => Err("写入授权不支持永久记忆".into()),
            GrantScope::Session => {
                // 界外路径（/etc、数据目录等）不提供会话级授权：防止「批一次
                // 就整棵树可写」（2026-12-15 A+ 用户拍板）
                for root in roots {
                    let canonical_root = read_realpath(root);
                    if !env
                        .approval_write_roots
                        .iter()
                        .any(|r| canonical_root.starts_with(canonical(r)))
                    {
                        return Err(format!(
                            "会话级写授权仅适用于用户工作空间与已登记项目：{} 只支持「本次」",
                            canonical_root.display()
                        ));
                    }
                    if !grants.roots.contains(&canonical_root) {
                        grants.roots.push(canonical_root);
                    }
                }
                Ok(())
            }
            GrantScope::Once => {
                grants.once.extend(targets.iter().map(|t| read_realpath(t)));
                Ok(())
            }
        }
    }

    /// 本会话已授权的写白名单扩展（pipeline 在 session_env 并入
    /// `PathPolicy::writable_exceptions`）：会话根 + 尚未消费的一次性目标
    pub(crate) fn writable_extra(&self, session_id: &str) -> Vec<PathBuf> {
        let g = self.lock();
        g.get(session_id)
            .map(|gr| {
                let mut out = gr.roots.clone();
                out.extend(gr.once.iter().cloned());
                out
            })
            .unwrap_or_default()
    }

    /// 一次性授权消费（pipeline 每次 execute 收尾调用）
    pub(crate) fn consume_once(&self, session_id: &str) {
        let mut g = self.lock();
        if let Some(gr) = g.get_mut(session_id) {
            gr.once.clear();
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Grants>> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// 待审批目标：返回（可写目录清单, 越界目标清单）。全部界内（含已授权）→ None。
/// 目录粒度：命中已登记项目/用户工作空间取那个根；否则回落目标所在目录（不把
/// 整个 `/` 一口气授出）。多目标时逐个求，去重。
fn pending_targets(env: &ExecEnv, targets: &[PathBuf]) -> Option<(Vec<PathBuf>, Vec<PathBuf>)> {
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut pending: Vec<PathBuf> = Vec::new();
    for target in targets {
        if env.path_policy.validate(target, PathIntent::Write).is_ok() {
            continue;
        }
        // 2026-12-21（用户拍板）：系统临时目录属可丢弃面——写它不改仓库、
        // 不碰共享面，不再弹审批（此前 `cargo test > /tmp/x.log`、
        // `git diff > /tmp/x.diff` 每次一张卡）。执行动作本身仍过 gate。
        // 跨平台：Windows 无 /tmp，取 `std::env::temp_dir()`(%TEMP%) + 系统常量。
        if env.temp_write_exempt && is_temp_path(target) {
            continue;
        }
        let resolved = read_realpath(target);
        let root = env
            .approval_write_roots
            .iter()
            .find(|r| resolved.starts_with(canonical(r)))
            .map(|r| canonical(r))
            // 2026-12-15 二修：界外不再不可批——授权粒度落到目标所在目录
            .unwrap_or_else(|| match resolved.parent() {
                Some(parent) if parent != Path::new("") => parent.to_path_buf(),
                _ => resolved.clone(),
            });
        if !roots.contains(&root) {
            roots.push(root);
        }
        pending.push(resolved);
    }
    if roots.is_empty() {
        None
    } else {
        Some((roots, pending))
    }
}

fn canonical(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// 系统临时目录根（跨平台）。
/// - 通用：`std::env::temp_dir()` —— macOS 取 `$TMPDIR`（`/var/folders/…/T/`）
///   否则 `/tmp`；Linux `/tmp`；Windows `%TEMP%`
/// - Unix 补：`/tmp` `/var/tmp` `/var/folders`（macOS `/tmp`→`/private/tmp`、
///   `$TMPDIR`→`/private/var/folders/…`，比较前双方都走 realpath 对齐）
/// - Windows 补：`%TMP%`、`%SystemRoot%\Temp`（无 `/tmp` 这个路径）
fn temp_roots() -> Vec<PathBuf> {
    let mut roots = vec![std::env::temp_dir()];
    #[cfg(unix)]
    {
        roots.push(PathBuf::from("/tmp"));
        roots.push(PathBuf::from("/var/tmp"));
        roots.push(PathBuf::from("/var/folders"));
    }
    #[cfg(windows)]
    {
        if let Ok(p) = std::env::var("TMP") {
            if !p.is_empty() {
                roots.push(PathBuf::from(p));
            }
        }
        if let Ok(w) = std::env::var("SystemRoot") {
            if !w.is_empty() {
                roots.push(PathBuf::from(w).join("Temp"));
            }
        }
    }
    roots
}

/// 是否落在系统临时目录内（写审批豁免）。
/// 按**目录边界**比较：`/tmpfoo` 不算 `/tmp` 内；比较前按平台归一大小写与分隔符
fn is_temp_path(p: &Path) -> bool {
    let target = norm_path(&read_realpath(p));
    temp_roots().iter().any(|root| {
        let root = norm_path(&canonical(root));
        // 根退化成 "/"（盘符根/系统根）时不拿它做前缀——否则等于全域放行
        if root.len() <= 1 {
            return false;
        }
        target == root || target.starts_with(&format!("{root}/"))
    })
}

/// 路径比较归一：分隔符统一 `/`；Windows 小写（盘符/目录名大小写不敏感）；去末分隔符
fn norm_path(p: &Path) -> String {
    let mut s = p.to_string_lossy().replace('\\', "/");
    while s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    if cfg!(windows) {
        s = s.to_ascii_lowercase();
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use bbrt_sec::sandbox::launcher::{MemoryViolationSink, SandboxLauncher};
    use bbrt_sec::sandbox::path::PathPolicy;
    use std::sync::Arc;

    /// 夹具目录：**不能**落在系统临时目录（2026-12-21 起临时目录写免审批，
    /// tempfile 造的夹具会让「界外/可审批根」断言全部失真）。落在仓库
    /// `agent/target/`（已被 .gitignore 的 `agent/target/` 覆盖）。
    fn fixture_root(tag: &str) -> std::path::PathBuf {
        let base = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("target/test-fixtures");
        let p = base.join(format!("{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    /// 夹具：会话根 A + 另一个「已登记项目」B（可审批）+ 完全界外 C
    /// （目录必须随测试存活：可审批根不存在会退化到「目标所在目录」粒度）
    fn fixture() -> (
        ExecEnv,
        std::path::PathBuf,
        std::path::PathBuf,
        std::path::PathBuf,
        std::path::PathBuf,
    ) {
        let a = fixture_root("a");
        let b = fixture_root("b");
        let env = ExecEnv {
            workspace: a.clone(),
            path_policy: PathPolicy::with_roots(vec![a.clone()], vec![]),
            launcher: SandboxLauncher::new(),
            memory: None,
            journal_hook: None,
            sink: Arc::new(MemoryViolationSink::new()),
            read_access: None,
            full_auto: false,
            secrets_path: None,
            approval_write_roots: vec![b.clone()],
            temp_write_exempt: false,
            unrestricted: false,
        };
        let inside = a.join("a.txt");
        let other = b.join("b.txt");
        (env, inside, other, a, b)
    }

    /// 2026-12-21（用户拍板）：系统临时目录的写免审批——`cargo test > /tmp/x.log`
    /// 这类测试副产品不再弹卡。跨平台取 `std::env::temp_dir()`（Windows 无 /tmp）。
    /// 开关（temp_write_exempt）由装配层开启，测试夹具默认关
    #[test]
    fn 临时目录写免审批_开关生效且不越界() {
        let (mut env, inside, _other, _a, _b) = fixture();
        let wa = WriteAccess::default();
        let log = std::env::temp_dir().join("bbc-wa-temp-exempt.log");
        // 开关关（测试夹具口径=生产装配前）：越界照样弹卡
        assert!(matches!(
            wa.decide(&env, std::slice::from_ref(&log)),
            WriteDecision::NeedsApproval { .. }
        ));
        // 生产口径：临时目录直接放行
        env.temp_write_exempt = true;
        assert_eq!(
            wa.decide(&env, std::slice::from_ref(&log)),
            WriteDecision::Allowed
        );
        // 非临时目录不受影响（界内照旧自动、界外照旧弹卡）
        assert_eq!(
            wa.decide(&env, std::slice::from_ref(&inside)),
            WriteDecision::Allowed
        );
        assert!(matches!(
            wa.decide(&env, &[PathBuf::from("/etc/hosts")]),
            WriteDecision::NeedsApproval { .. }
        ));
    }

    #[test]
    fn 界内自动_界外一律弹卡_fullauto放行() {
        let (mut env, inside, other, _a, _b) = fixture();
        let wa = WriteAccess::default();
        assert_eq!(
            wa.decide(&env, std::slice::from_ref(&inside)),
            WriteDecision::Allowed
        );
        // 已登记项目内：审批粒度=那个根，可会话级授权
        match wa.decide(&env, std::slice::from_ref(&other)) {
            WriteDecision::NeedsApproval {
                targets,
                roots,
                allow_session,
            } => {
                assert_eq!(targets, vec![read_realpath(&other)]);
                assert_eq!(roots, vec![canonical(&env.approval_write_roots[0])]);
                assert!(allow_session, "已登记项目可会话级授权");
            }
            other => panic!("期望 NeedsApproval，实际 {other:?}"),
        }
        // full-auto：放行（与读审批同口径）
        env.full_auto = true;
        assert_eq!(
            wa.decide(&env, std::slice::from_ref(&other)),
            WriteDecision::Allowed
        );
        env.full_auto = false;
        // 完全界外（2026-12-15 二修：不再硬拒）——同样弹卡，但只能「本次」
        match wa.decide(&env, &[PathBuf::from("/etc/hosts")]) {
            WriteDecision::NeedsApproval {
                roots,
                allow_session,
                ..
            } => {
                // macOS 上 /etc 是 /private/etc 的软链，粒度取解析后的父目录
                assert_eq!(roots, vec![read_realpath(Path::new("/etc"))]);
                assert!(!allow_session, "界外路径不提供会话级授权（A+）");
            }
            other => panic!("界外也应可批，实际 {other:?}"),
        }
    }

    #[test]
    fn 混合目标_全部进同一张卡且只能本次() {
        let (env, _inside, other, _a, _b) = fixture();
        let wa = WriteAccess::default();
        match wa.decide(&env, &[other, PathBuf::from("/etc/hosts")]) {
            WriteDecision::NeedsApproval {
                targets,
                roots,
                allow_session,
            } => {
                assert_eq!(targets.len(), 2);
                assert_eq!(roots.len(), 2, "已登记根 + /etc 各自一个粒度: {roots:?}");
                assert!(!allow_session, "混了界外就只能本次");
            }
            other => panic!("期望 NeedsApproval，实际 {other:?}"),
        }
    }

    #[test]
    fn edit_file_files多文件_写目标全部展开() {
        let (env, _inside, _other, _a, _b) = fixture();
        let args = serde_json::json!({
            "files": ["src/a.rs", "src/b.rs"],
            "old": "x", "new": "y"
        });
        let targets = write_targets_of(&env, "edit_file", &args);
        assert_eq!(targets.len(), 2, "{targets:?}");
        assert!(targets[0].starts_with(&env.workspace), "{targets:?}");
        // 单文件 path 照旧
        let single = write_targets_of(
            &env,
            "edit_file",
            &serde_json::json!({"path": "x.rs", "old": "x", "new": "y"}),
        );
        assert_eq!(single.len(), 1);
    }

    #[test]
    fn session授权整根_once只精确目标且执行后清空() {
        let (env, _inside, other, _a, _b) = fixture();
        let wa = WriteAccess::default();
        let roots = wa
            .approval_roots(&env, std::slice::from_ref(&other))
            .unwrap();

        // 未授权：白名单无扩展
        assert!(wa.writable_extra("s1").is_empty());

        // once：只扩精确目标
        wa.record_grant(
            &env,
            "s1",
            &roots,
            std::slice::from_ref(&other),
            GrantScope::Once,
        )
        .unwrap();
        let extra = wa.writable_extra("s1");
        assert_eq!(extra, vec![read_realpath(&other)], "once 只扩精确目标");
        wa.consume_once("s1");
        assert!(wa.writable_extra("s1").is_empty());

        // session：扩整根（已登记项目，允许）
        wa.record_grant(&env, "s1", &roots, &[], GrantScope::Session)
            .unwrap();
        assert_eq!(wa.writable_extra("s1"), roots);

        // session：界外路径拒绝（A+ 收窄——只能本次）
        let etc = vec![read_realpath(Path::new("/etc"))];
        assert!(
            wa.record_grant(&env, "s1", &etc, &[], GrantScope::Session)
                .is_err(),
            "界外目录不得做会话级授权"
        );

        // permanent：拒绝
        assert!(wa
            .record_grant(&env, "s1", &roots, &[], GrantScope::Permanent)
            .is_err());
    }
}
