//! 用户级凭据工具（D47 §1）：secret_set / secret_del / secret_list。
//!
//! 口径（2026-12-25 拍板）：凭据=用户级 `eco/secrets.env`，所有插件共享、卸载插件不清；
//! 写/删固定双确认（D13-A2 行 5 语义——三档确认、仅 once、禁记忆，归 DangerousCommand 档）；
//! **无 secret_get**——值走 env / `${SECRET:KEY}` 注入，不经模型上下文；secret_list 只回键名。
//! 文件操作走 bbrt-sec::secrets（合并写保留注释顺序、原子写 0600）。

use std::path::PathBuf;

use serde_json::{json, Value};

use super::{deny, ok_output, ExecEnv, ExecOutput, ToolBlock};
use crate::registry::{RiskLevel, ToolDef};
use bbrt_sec::secrets;

/// 工具参数/装配错误码（14 篇：8002；同 memory.rs 本地常量口径）
const CODE_TOOL_ARGS: u32 = 8002;

/// 键名合法性（与 .env 解析器同口径：ASCII 字母数字下划线）
fn valid_key(key: &str) -> bool {
    !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// 单值上限（凭据不是文件存储；超大值多半是把文件内容当 value 贴进来了）
const VALUE_MAX_CHARS: usize = 4096;

fn secrets_path_of(env: &ExecEnv) -> Result<PathBuf, ToolBlock> {
    env.secrets_path.clone().ok_or_else(|| {
        deny(
            CODE_TOOL_ARGS,
            "凭据存储未装配（secrets_path=None）：本环境不支持凭据工具",
        )
    })
}

/// secret_set 实现：合并写（有则覆盖无则追加）。summary 不回显值。
pub(crate) fn set(env: &ExecEnv, args: &Value) -> Result<ExecOutput, ToolBlock> {
    let key = super::str_arg(args, "key")
        .ok_or_else(|| deny(CODE_TOOL_ARGS, "secret_set 缺少 key 参数"))?;
    let value = args
        .get("value")
        .and_then(Value::as_str)
        .ok_or_else(|| deny(CODE_TOOL_ARGS, "secret_set 缺少 value 参数"))?;
    if !valid_key(&key) {
        return Err(deny(
            CODE_TOOL_ARGS,
            "secret_set key 非法：仅 ASCII 字母/数字/下划线，非空",
        ));
    }
    if value.chars().count() > VALUE_MAX_CHARS {
        return Err(deny(
            CODE_TOOL_ARGS,
            format!(
                "secret_set value 超长（>{VALUE_MAX_CHARS} 字符）：凭据不该这么长，疑似贴错内容"
            ),
        ));
    }
    let path = secrets_path_of(env)?;
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let existed = secrets::load(&path).iter().any(|e| e.key == key);
    secrets::merge_key(&path, &key, value).map_err(|e| deny(CODE_TOOL_ARGS, e))?;
    Ok(ok_output(format!(
        "凭据已{}：{key}（{} 字节）。stdio/HTTP MCP 与沙箱命令将在下次装配/命令执行时取到新值",
        if existed { "更新" } else { "写入" },
        value.len()
    )))
}

/// secret_del 实现：删键（幂等）。
pub(crate) fn del(env: &ExecEnv, args: &Value) -> Result<ExecOutput, ToolBlock> {
    let key = super::str_arg(args, "key")
        .ok_or_else(|| deny(CODE_TOOL_ARGS, "secret_del 缺少 key 参数"))?;
    if !valid_key(&key) {
        return Err(deny(CODE_TOOL_ARGS, "secret_del key 非法"));
    }
    let path = secrets_path_of(env)?;
    secrets::remove_key(&path, &key).map_err(|e| deny(CODE_TOOL_ARGS, e))?;
    Ok(ok_output(format!(
        "凭据已删除：{key}（不存在时无变化）。引用它的 stdio server 需重装配后生效"
    )))
}

/// secret_list 实现：只回键名（值永不出口）。
pub(crate) fn list(env: &ExecEnv, _args: &Value) -> Result<ExecOutput, ToolBlock> {
    let path = secrets_path_of(env)?;
    let entries = secrets::load(&path);
    let summary = if entries.is_empty() {
        "凭据库为空（eco/secrets.env 无条目）。用 secret_set 写入第一颗凭据".to_string()
    } else {
        let mut keys: Vec<String> = entries.iter().map(|e| e.key.clone()).collect();
        keys.sort();
        format!("凭据键名 {} 个：{}", keys.len(), keys.join(", "))
    };
    Ok(ok_output(summary))
}

fn set_def() -> ToolDef {
    ToolDef {
        name: "secret_set".into(),
        description: "Write/update one credential in the user-level secrets store \
                      (eco/secrets.env) shared by ALL plugins: API tokens, passwords, keys. \
                      stdio MCP servers get it via env at next assembly; HTTP MCP reads it \
                      via ${SECRET:KEY} per request; sandbox shell commands get it as an \
                      env var. Requires user double-confirmation each call. No secret_get \
                      exists by design — the value never returns to the conversation; \
                      reference credentials by name (env var / ${SECRET:KEY}) instead."
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "key": {"type": "string", "description": "Credential name: ASCII letters/digits/underscore, e.g. GITHUB_TOKEN, RAGFLOW_API_KEY"},
                "value": {"type": "string", "description": "The credential value (≤4096 chars). Written as plaintext to the local secrets file — user-approved policy"}
            },
            "required": ["key", "value"]
        }),
        risk: RiskLevel::High,
        category: bbrt_sec::gate::ActionCategory::DangerousCommand,
        read_only: false,
    }
}

fn del_def() -> ToolDef {
    ToolDef {
        name: "secret_del".into(),
        description: "Delete one credential by key from the user-level secrets store \
                      (idempotent: deleting a missing key succeeds). Note: stdio MCP servers \
                      that reference it keep the old value until reassembly. Requires user \
                      double-confirmation each call."
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "key": {"type": "string", "description": "Credential name to delete"}
            },
            "required": ["key"]
        }),
        risk: RiskLevel::High,
        category: bbrt_sec::gate::ActionCategory::DangerousCommand,
        read_only: false,
    }
}

fn list_def() -> ToolDef {
    ToolDef {
        name: "secret_list".into(),
        description: "List credential KEY NAMES (never values) in the user-level secrets \
                      store. Use it to check which credentials exist before asking the user \
                      for one, or to see what a plugin can reference via env / ${SECRET:KEY}. \
                      Requires user confirmation."
            .into(),
        input_schema: json!({"type": "object", "properties": {}}),
        risk: RiskLevel::Low,
        category: bbrt_sec::gate::ActionCategory::DangerousCommand,
        read_only: false,
    }
}

pub fn secret_set_def() -> ToolDef {
    set_def()
}
pub fn secret_del_def() -> ToolDef {
    del_def()
}
pub fn secret_list_def() -> ToolDef {
    list_def()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtin::ExecEnv;
    use bbrt_sec::sandbox::launcher::{MemoryViolationSink, SandboxLauncher};
    use bbrt_sec::sandbox::path::PathPolicy;
    use std::sync::Arc;

    fn env_with(path: Option<std::path::PathBuf>) -> (ExecEnv, tempfile::TempDir) {
        let ws = tempfile::tempdir().unwrap();
        let env = ExecEnv {
            workspace: ws.path().to_path_buf(),
            path_policy: PathPolicy::with_roots(vec![ws.path().to_path_buf()], vec![]),
            launcher: SandboxLauncher::new(),
            memory: None,
            journal_hook: None,
            sink: Arc::new(MemoryViolationSink::new()),
            read_access: None,
            full_auto: false,
            secrets_path: path,
            approval_write_roots: Vec::new(),
            temp_write_exempt: false,
            unrestricted: false,
        };
        (env, ws)
    }

    #[test]
    fn set后list可见_del后消失_list不含值() {
        let p = std::env::temp_dir().join(format!("bbc-secret-tools-{}-1.env", std::process::id()));
        let _ = std::fs::remove_file(&p);
        let (env, _g) = env_with(Some(p.clone()));
        set(&env, &json!({"key": "GH_TOKEN", "value": "ghp_xxx"})).unwrap();
        set(&env, &json!({"key": "RAGFLOW_KEY", "value": "rk_yyy"})).unwrap();
        let out = list(&env, &json!({})).unwrap();
        assert!(out.summary.contains("GH_TOKEN"));
        assert!(out.summary.contains("RAGFLOW_KEY"));
        assert!(!out.summary.contains("ghp_xxx"), "list 绝不回值");
        // 覆盖写
        set(&env, &json!({"key": "GH_TOKEN", "value": "ghp_new"})).unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert_eq!(text.matches("GH_TOKEN").count(), 1);
        assert!(text.contains("ghp_new"));
        del(&env, &json!({"key": "GH_TOKEN"})).unwrap();
        let out = list(&env, &json!({})).unwrap();
        assert!(!out.summary.contains("GH_TOKEN"));
        // 幂等删
        del(&env, &json!({"key": "GH_TOKEN"})).unwrap();
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn 非法键与缺参拒绝() {
        let (env, _g) = env_with(None);
        assert!(set(&env, &json!({"key": "bad-key", "value": "v"})).is_err());
        assert!(set(&env, &json!({"key": "OK"})).is_err());
        assert!(del(&env, &json!({})).is_err());
    }

    #[test]
    fn 未装配环境降级拒绝() {
        let (env, _g) = env_with(None);
        let err = set(&env, &json!({"key": "K", "value": "v"})).unwrap_err();
        assert!(err.message.contains("未装配"));
    }
}
