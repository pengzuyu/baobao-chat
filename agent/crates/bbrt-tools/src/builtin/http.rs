//! http_fetch 工具（D11 §2.4 builtin/http.rs）。
//!
//! 网络出站不设白名单（2026-12-23 放开外网检索）：目标主机不预检，门控由
//! gate 层按 ActionCategory::NetworkEgress 跟档（auto-edit+ ✅、ask 档弹卡）。
//!
//! 进程执行：经 SandboxLauncher 跑系统 curl（`--max-time` 限 30s；无 curl 可执行
//! 文件则拒绝执行）。
//!
//! 未做：响应体大小限制沿用 launcher 的 1MB 输出截断；HTTPS 证书校验跟随系统 curl。

use serde_json::{json, Value};

use super::cmd::run_with_launcher;
use super::{deny, str_arg, ExecEnv, ExecOutput, ToolBlock};
use crate::registry::{RiskLevel, ToolDef};
use bbrt_sec::gate::ActionCategory;
use bbrt_sec::sandbox::launcher::RunSpec;

/// curl 缺失时的拒绝码（沙箱执行器不可用族，8020）
const CODE_NO_CURL: u32 = 8020;

/// curl 命中白名单后的出站超时（秒）
const FETCH_TIMEOUT_SECS: u64 = 30;

/// 常见 curl 绝对路径（按序探测；Seatbelt 内建议绝对路径）
const CURL_CANDIDATES: [&str; 3] = [
    "/usr/bin/curl",
    "/usr/local/bin/curl",
    "/opt/homebrew/bin/curl",
];

/// http_fetch 实现
pub(crate) fn fetch(env: &ExecEnv, args: &Value) -> Result<ExecOutput, ToolBlock> {
    let url = str_arg(args, "url").ok_or_else(|| deny(8002, "http_fetch 缺少 url 参数"))?;

    // 沙箱 curl 执行（无 curl → 拒绝；不自带 HTTP 客户端）
    let Some(curl) = CURL_CANDIDATES
        .iter()
        .find(|p| std::path::Path::new(p).is_file())
        .map(|p| p.to_string())
    else {
        return Err(deny(
            CODE_NO_CURL,
            "沙箱内 curl 不可用（8020）：v0.1 http_fetch 依赖系统 curl 执行",
        ));
    };
    let spec = RunSpec {
        program: curl,
        args: vec![
            "-sS".to_string(),
            "--max-time".to_string(),
            FETCH_TIMEOUT_SECS.to_string(),
            url.clone(),
        ],
        cwd: Some(env.workspace.clone()),
        env: Vec::new(),
        raw_arg: None,
    };
    let opts = super::cmd::base_run_opts(env);
    run_with_launcher(env, spec, opts)
}

/// http_fetch 工具定义（D13-A2 行 6：网络出站，跟档门控；可记忆）
pub fn http_fetch_def() -> ToolDef {
    ToolDef {
        name: "http_fetch".into(),
        description: "HTTP GET fetch (any host — intranet or public internet; runs via the \
                      system curl inside the sandbox, 30s timeout, response truncated at 1MB)"
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "url": {"type": "string", "description": "Target URL (host must be in the egress allowlist)"}
            },
            "required": ["url"]
        }),
        risk: RiskLevel::Medium,
        category: ActionCategory::NetworkEgress,
        read_only: false,
    }
}
