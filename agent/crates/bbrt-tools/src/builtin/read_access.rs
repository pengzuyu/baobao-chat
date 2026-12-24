//! 读权限模型（2026-11-26）：文件读取从「工作区硬拦 8020」改为「工作区外读需审批」。
//!
//! 口径（当日拍板）：
//! - 工作区内读取自动放行（三档）；
//! - 用户随消息附带的文件视为已授权（用户亲自给的，路径在工作区外也不弹卡）；
//! - 工作区外未授权读取：ask/auto-edit 弹审批卡（本次/本会话该目录树），
//!   **full-auto 放行**（用户拍板：全自动档不弹）；
//! - 敏感文件（密钥/凭据清单命中）：ask/auto-edit 弹红卡、仅「本次」——用户批准
//!   后凭一次性票据读取；**full-auto 放行**（2026-12-25 用户拍板：个人 agent
//!   明文凭据落盘是正当诉求，与 Claude Code 同路线；硬拒/全档弹卡对个人工具
//!   过严，自动扩散风险由用户选自主档时自担）；
//! - 审批记忆只到本会话（不做永久授权）；
//! - `run_command` 只读命令（cat 等）暂不纳入（拍板：命令通道维持现状）。
//!
//! 2026-12-04 修订（恒可信读区，用户拍板）：「工作区内」= 会话当前工作根 ∪ 例外
//! 可写目录 ∪ **恒可信读根**（用户工作空间 ∪ 工作台已登记项目，pipeline 在
//! session_env 装配进 `PathPolicy::read_roots`）。可信读区按类划=用户的工作文件，
//! 与会话当前工作根无关；应用内部状态（用户数据目录下的运行库/插件与 MCP
//! 配置）不放开。敏感清单对可信读区同样生效；读根不进写白名单。
//! 2026-12-08 修订（用户拍板）：agent 自己的记忆目录（索引/用户级/项目分区/归档）
//! 纳入恒可信读根——记忆以文件为载体，提示词只注入索引、正文要按文件读，读自己的
//! 记忆不该审批（memory_read 仅覆盖项目会话内本项目分区的单条）。
//!
//! 两个入口：
//! - [`ReadAccess::decide`]：门控判定用（不消费票据）——pipeline::check 在
//!   permission_gate 放行后对三个读工具追加调用；
//! - [`ReadAccess::authorize`]：执行层校验用（消费一次性票据）——fs.rs /
//!   search.rs 统一入口。执行层校验保证子代理/专家直调 execute 时同样被拦
//!   （他们没有审批链，未授权读会收到 Blocked 提示回主会话授权）。
//!
//! 适用工具：read_file / list_dir / glob_files / grep_files。

use std::collections::HashMap;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use bbrt_context::AttachmentRef;
use bbrt_sec::errors::CODE_SANDBOX_DENIED;
use bbrt_sec::sandbox::launcher::ViolationKind;
use bbrt_sec::sandbox::path::{is_sensitive_file, read_realpath};

use super::{deny, ExecEnv, ToolBlock};

/// 读工具清单（path 缺省=工作区根；vision_analyze 看图读盘同口径——inbox 附件
/// 自动授权、工作区外读弹卡、敏感红卡仅本次，全部复用既有读审批）
pub(crate) const READ_TOOLS: &[&str] = &[
    "read_file",
    "list_dir",
    "glob_files",
    "grep_files",
    "vision_analyze",
];

/// 工具名是否读审批适用
pub(crate) fn is_read_tool(tool: &str) -> bool {
    READ_TOOLS.contains(&tool)
}

/// 从工具参数提取读取目标（缺省=工作区根，glob_files/grep_files 同口径）
pub(crate) fn read_target(workspace: &Path, args: &serde_json::Value) -> PathBuf {
    args.get("path")
        .and_then(|v| v.as_str())
        .map(|p| super::resolve_against(workspace, p))
        .unwrap_or_else(|| workspace.to_path_buf())
}

/// 门控/执行判定结论
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadDecision {
    /// 放行（工作区内非敏感/已授权/附带/full-auto 工作区外或敏感文件）
    Allowed,
    /// 需用户审批（sensitive=true=红卡仅本次；false=工作区外普通读）
    NeedsApproval { sensitive: bool, path: PathBuf },
}

/// 单会话授权集
#[derive(Debug, Default)]
struct Grants {
    /// 用户随消息附带的文件（realpath 精确集合；敏感与否都放行）
    attached: HashSet<PathBuf>,
    /// 「本会话」批准的目录树（父目录前缀；敏感文件不进这里——仅 once）
    dirs: Vec<PathBuf>,
    /// 「本次」票据（realpath 精确；执行时消费）
    once: HashSet<PathBuf>,
    /// 2026-12-21「本会话该文件」：敏感文件的会话级授权。
    /// 精确路径而非目录树——批准读一个 `.env` 不等于批准读同目录的私钥。
    sensitive_files: HashSet<PathBuf>,
}

impl Grants {
    /// 是否放行（consume=true 时消费一次性票据）。
    /// attached/once 精确路径对敏感文件同样生效（用户亲自给的/单独批准的）；
    /// **目录树授权只对非敏感生效**——批准某目录不等于批准读它下面的密钥
    fn covers(&mut self, resolved: &Path, sensitive: bool, consume: bool) -> bool {
        if self.attached.contains(resolved) {
            return true;
        }
        if self.once.contains(resolved) {
            if consume {
                self.once.remove(resolved);
            }
            return true;
        }
        // 敏感文件：只对**同一文件**的会话级授权生效（不绽开目录）
        if sensitive && self.sensitive_files.contains(resolved) {
            return true;
        }
        !sensitive && self.dirs.iter().any(|d| resolved.starts_with(d))
    }
}

/// 会话读授权登记表（进程级单例；PipelineExecutor 持 Arc，session_env 克隆共享）
#[derive(Debug, Default)]
pub struct ReadAccess {
    inner: Mutex<HashMap<String, Grants>>,
}

impl ReadAccess {
    /// 用户附带登记（run_turn_with 经 ToolExecutor::register_attachments 调用）：
    /// realpath 落集合（文件不存在也登记——执行时 NotFound 由读取报错，不在此拦）
    pub fn register_attachments(&self, session_id: &str, attachments: &[AttachmentRef]) {
        let mut g = self.lock();
        let grants = g.entry(session_id.to_string()).or_default();
        for a in attachments {
            grants.attached.insert(read_realpath(Path::new(&a.path)));
        }
    }

    /// 审批通过落授权（loop_runner NeedConfirm→Allow 链的 record_grant 路由）：
    /// scope=once 或敏感 → 精确路径票据；scope=session 且非敏感 → 父目录树，
    /// 敏感文件则记「本会话该文件」（精确路径）。
    /// permanent 在读审批不存在（confirm options 不给；防御性报错）
    pub fn record_grant(
        &self,
        session_id: &str,
        resolved: &Path,
        scope: bbrt_sec::memory::GrantScope,
        sensitive: bool,
    ) -> Result<(), String> {
        use bbrt_sec::memory::GrantScope as GS;
        // 入口统一 realpath（调用方可能传原始路径——macOS /var↔/private/var
        // 前缀差异会让后续 starts_with 全部失配；canonicalize 幂等无害）
        let resolved = read_realpath(resolved);
        let mut g = self.lock();
        let grants = g.entry(session_id.to_string()).or_default();
        match (scope, sensitive) {
            (GS::Permanent, _) => {
                return Err("读取授权不支持永久记忆".into());
            }
            // 敏感文件：session=本会话同一文件不再问（2026-12-21：此前敏感读只给
            // 「本次」，同一 `.git-credentials` 在单会话被读十几次就弹十几次）；
            // once 仍走一次性票据，目录树授权对密钥无效的原则不变
            (GS::Session, true) => {
                grants.sensitive_files.insert(resolved.to_path_buf());
            }
            (_, true) | (GS::Once, _) => {
                grants.once.insert(resolved.to_path_buf());
            }
            (GS::Session, false) => {
                // 父目录树：list_dir("某目录") 授权其下递归读取
                if let Some(parent) = resolved.parent() {
                    grants.dirs.push(parent.to_path_buf());
                }
                grants.once.insert(resolved.to_path_buf());
            }
        }
        Ok(())
    }

    /// 门控判定（不消费票据）。workspace_roots/exceptions 来自 env.path_policy。
    pub fn decide(&self, env: &ExecEnv, session_id: &str, target: &Path) -> ReadDecision {
        let resolved = read_realpath(target);
        let sensitive = is_sensitive_file(&resolved);
        let inside = inside_roots(env, &resolved);
        let mut g = self.lock();
        let granted = g
            .get_mut(session_id)
            .map(|gr| gr.covers(&resolved, sensitive, false))
            .unwrap_or(false);
        drop(g);
        match (granted, sensitive, inside) {
            (true, ..) => ReadDecision::Allowed,
            // 工作区内非敏感=自动；工作区内敏感=弹红卡（原 8026 审批化）
            (_, false, true) => ReadDecision::Allowed,
            // 敏感文件：ask/auto-edit 弹红卡（仅本次）；full-auto 放行
            (_, true, _) if !env.full_auto => ReadDecision::NeedsApproval {
                sensitive: true,
                path: resolved,
            },
            (_, true, _) => ReadDecision::Allowed,
            // 工作区外非敏感：full-auto 放行（拍板），其余弹卡
            (_, false, false) if env.full_auto => ReadDecision::Allowed,
            (_, false, false) => ReadDecision::NeedsApproval {
                sensitive: false,
                path: resolved,
            },
        }
    }

    /// 执行层统一校验（fs.rs/search.rs 入口；消费一次性票据）。
    /// 返回 Ok(resolved)。子代理/专家直调 execute 无审批链——未授权在此拦下。
    pub fn authorize(
        &self,
        env: &ExecEnv,
        session_id: &str,
        tool: &str,
        target: &Path,
    ) -> Result<PathBuf, ToolBlock> {
        let resolved = read_realpath(target);
        let sensitive = is_sensitive_file(&resolved);
        let inside = inside_roots(env, &resolved);
        let mut g = self.lock();
        let granted = g
            .get_mut(session_id)
            .map(|gr| gr.covers(&resolved, sensitive, true))
            .unwrap_or(false);
        drop(g);
        // 敏感文件 full-auto 同样放行（与 decide 同口径）
        let ok = granted
            || (inside && !sensitive)
            || (!inside && !sensitive && env.full_auto)
            || (sensitive && env.full_auto);
        if ok {
            return Ok(resolved);
        }
        // violation 记录（审计口径同旧 8020/8026 拦截）
        let (code, why) = if sensitive {
            (8026, "敏感文件需批准读取")
        } else {
            (CODE_SANDBOX_DENIED, "读取未授权（工作区外）")
        };
        env.record_violation(
            ViolationKind::Path,
            code,
            format!("{tool} 读授权拦截: {}", resolved.display()),
        );
        Err(deny(
            code,
            format!(
                "{why}（{code}）: {} 不在当前工作区、用户工作空间和已登记项目内，且未经批准。\
                 请让用户在审批卡中批准，或请用户把文件作为附件随消息发送",
                resolved.display()
            ),
        ))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Grants>> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// 读授权统一入口（fs.rs / search.rs 调用；消费一次性票据）。
/// env.read_access=会话绑定句柄时走完整判定；None（全局兜底 env——单测/嵌入式）
/// 退化为旧口径：工作区内非敏感放行，其余拦截。
pub(crate) fn authorize_read(
    env: &ExecEnv,
    tool: &str,
    target: &Path,
) -> Result<PathBuf, ToolBlock> {
    // D57 v6 §5.3：executor 零拦截——读不查界内/敏感（凭据文件也照读）
    if env.unrestricted {
        return Ok(read_realpath(target));
    }
    match &env.read_access {
        Some(ra) => ra.authorize(env, &ra.session_id, tool, target),
        None => {
            let resolved = read_realpath(target);
            let sensitive = is_sensitive_file(&resolved);
            if inside_roots(env, &resolved) && !sensitive {
                return Ok(resolved);
            }
            let (code, why) = if sensitive {
                (8026, "敏感文件需批准读取")
            } else {
                (CODE_SANDBOX_DENIED, "读取未授权（工作区外）")
            };
            env.record_violation(
                ViolationKind::Path,
                code,
                format!("{tool} 读授权拦截: {}", resolved.display()),
            );
            Err(deny(
                code,
                format!("{why}（{code}）: {}", resolved.display()),
            ))
        }
    }
}

/// 界内判定（读授权口径）：会话工作区根 ∪ 例外可写目录 ∪ 恒可信读根（2026-12-04：
/// 用户工作空间 ∪ 已登记项目，pipeline 在 session_env 装配）。canonicalize 对齐
/// PathPolicy 口径。写白名单不含读根（见 PathPolicy::validate）
fn inside_roots(env: &ExecEnv, resolved: &Path) -> bool {
    env.path_policy
        .workspace_roots
        .iter()
        .chain(env.path_policy.writable_exceptions.iter())
        .chain(env.path_policy.read_roots.iter())
        .any(|r| resolved.starts_with(std::fs::canonicalize(r).unwrap_or_else(|_| r.clone())))
}

/// 会话绑定句柄（ExecEnv 持有；authorize/decide 调用免传 session_id）
#[derive(Clone)]
pub struct SessionReadAccess {
    pub(crate) session_id: String,
    pub(crate) access: Arc<ReadAccess>,
}

impl std::ops::Deref for SessionReadAccess {
    type Target = ReadAccess;
    fn deref(&self) -> &ReadAccess {
        &self.access
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bbrt_context::AttachmentKind;
    use bbrt_sec::sandbox::launcher::MemoryViolationSink;
    use bbrt_sec::sandbox::path::PathPolicy;

    /// 夹具：工作区 tempdir + 全局 env（read_access 句柄由测试各自构造）
    fn fixture() -> (ExecEnv, std::sync::Arc<ReadAccess>, tempfile::TempDir) {
        let ws = tempfile::tempdir().unwrap();
        let env = ExecEnv {
            workspace: ws.path().to_path_buf(),
            path_policy: PathPolicy::with_roots(vec![ws.path().to_path_buf()], vec![]),
            launcher: bbrt_sec::sandbox::launcher::SandboxLauncher::new(),
            memory: None,
            journal_hook: None,
            sink: Arc::new(MemoryViolationSink::new()),
            read_access: None,
            full_auto: false,
            secrets_path: None,
            approval_write_roots: Vec::new(),
            temp_write_exempt: false,
            unrestricted: false,
        };
        (env, Arc::new(ReadAccess::default()), ws)
    }

    fn att(path: &str) -> AttachmentRef {
        AttachmentRef {
            path: path.into(),
            kind: AttachmentKind::File,
            name: "f".into(),
            size: 1,
            mime: None,
        }
    }

    fn inside_ws(ws: &tempfile::TempDir, name: &str) -> PathBuf {
        let p = ws.path().join(name);
        std::fs::write(&p, "hello").unwrap();
        p
    }

    #[test]
    fn 工作区内自动_工作区外ask弹卡_fullauto放行() {
        let (mut env, ra, ws) = fixture();
        let outside = tempfile::tempdir().unwrap();
        let f = outside.path().join("note.txt");
        std::fs::write(&f, "x").unwrap();
        // 工作区内：Allowed
        assert_eq!(
            ra.decide(&env, "s1", &inside_ws(&ws, "a.txt")),
            ReadDecision::Allowed
        );
        // 工作区外 ask：NeedsApproval
        assert_eq!(
            ra.decide(&env, "s1", &f),
            ReadDecision::NeedsApproval {
                sensitive: false,
                path: read_realpath(&f)
            }
        );
        // full-auto：放行（拍板）
        env.full_auto = true;
        assert_eq!(ra.decide(&env, "s1", &f), ReadDecision::Allowed);
    }

    /// 恒可信读区（2026-12-04）：读根内的普通文件 ask 档自动放行、执行层免票据；
    /// 敏感清单对读根同样生效
    #[test]
    fn 恒可信读区_读根内ask档自动放行_敏感仍红卡() {
        let (mut env, ra, _ws) = fixture();
        let user_ws = tempfile::tempdir().unwrap();
        let note = user_ws.path().join("brief.md");
        std::fs::write(&note, "x").unwrap();
        let secret = user_ws.path().join(".env");
        std::fs::write(&secret, "K=V").unwrap();
        // 装配读根前：界外普通文件 ask 弹卡
        assert!(matches!(
            ra.decide(&env, "s1", &note),
            ReadDecision::NeedsApproval {
                sensitive: false,
                ..
            }
        ));
        // 装配读根后：界内自动，执行层不需票据
        env.path_policy.read_roots = vec![user_ws.path().to_path_buf()];
        assert_eq!(ra.decide(&env, "s1", &note), ReadDecision::Allowed);
        assert!(ra.authorize(&env, "s1", "read_file", &note).is_ok());
        // 读根内的敏感文件照旧红卡
        assert!(matches!(
            ra.decide(&env, "s1", &secret),
            ReadDecision::NeedsApproval {
                sensitive: true,
                ..
            }
        ));
    }

    #[test]
    fn 敏感文件ask弹卡_fullauto放行_附件登记即授权_目录树不覆盖敏感() {
        let (mut env, ra, _ws) = fixture();
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("id_rsa");
        std::fs::write(&secret, "KEY").unwrap();
        let note = outside.path().join("note.txt");
        std::fs::write(&note, "x").unwrap();
        // 敏感：ask 弹红卡
        let assert_red = |ra: &ReadAccess, env: &ExecEnv| {
            assert_eq!(
                ra.decide(env, "s1", &secret),
                ReadDecision::NeedsApproval {
                    sensitive: true,
                    path: read_realpath(&secret)
                }
            );
            assert!(ra.authorize(env, "s1", "read_file", &secret).is_err());
        };
        assert_red(&ra, &env);
        env.full_auto = true;
        assert_eq!(ra.decide(&env, "s1", &secret), ReadDecision::Allowed);
        assert!(ra.authorize(&env, "s1", "read_file", &secret).is_ok());
        env.full_auto = false;
        // session 目录树授权后：普通文件放行、同目录敏感仍弹卡（covers 非敏感限定）
        ra.record_grant("s1", &note, bbrt_sec::memory::GrantScope::Session, false)
            .unwrap();
        assert_eq!(ra.decide(&env, "s1", &note), ReadDecision::Allowed);
        assert_eq!(
            ra.decide(&env, "s1", &secret),
            ReadDecision::NeedsApproval {
                sensitive: true,
                path: read_realpath(&secret)
            }
        );
        // 附件登记（用户亲自给的敏感文件也放行）
        ra.register_attachments("s2", &[att(secret.to_str().unwrap())]);
        assert_eq!(ra.decide(&env, "s2", &secret), ReadDecision::Allowed);
    }

    #[test]
    fn 一次票据消费即失效_violation记录() {
        let (env, ra, _ws) = fixture();
        let outside = tempfile::tempdir().unwrap();
        let f = outside.path().join("a.txt");
        std::fs::write(&f, "x").unwrap();
        ra.record_grant("s1", &f, bbrt_sec::memory::GrantScope::Once, false)
            .unwrap();
        // 第一次消费成功
        assert!(ra.authorize(&env, "s1", "read_file", &f).is_ok());
        // once 票据已消费 → 拒 + violation 记录
        assert!(ra.authorize(&env, "s1", "read_file", &f).is_err());
        // （violation 记录经 env.sink——MemoryViolationSink 可查码，此处仅断言拒绝）
    }

    #[test]
    fn 永久授权拒绝_会话间隔离() {
        let (env, ra, ws) = fixture();
        let f = inside_ws(&ws, "x.txt");
        assert!(ra
            .record_grant("s1", &f, bbrt_sec::memory::GrantScope::Permanent, false)
            .is_err());
        // s2 无授权：工作区内文件也只对 s1 有效——登记表按会话隔离
        ra.record_grant("s1", &f, bbrt_sec::memory::GrantScope::Session, false)
            .unwrap();
        assert_eq!(ra.decide(&env, "s1", &f), ReadDecision::Allowed);
        // s2 对同一工作区内文件同样 Allowed（工作区内自动，与登记无关）——
        // 隔离断言用工作区外路径
        let outside = tempfile::tempdir().unwrap();
        let o = outside.path().join("o.txt");
        std::fs::write(&o, "x").unwrap();
        assert_eq!(
            ra.decide(&env, "s2", &o),
            ReadDecision::NeedsApproval {
                sensitive: false,
                path: read_realpath(&o)
            }
        );
    }
}
