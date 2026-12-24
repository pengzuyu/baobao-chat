//! run_command 工具（D11 §2.4 builtin/cmd.rs；D13-B9 分层防御管线的编排层）。
//!
//! 执行路径（09 §4.3）：
//! 1. 命令文本解析（`command` 字符串 / `cmd` 字符串或数组；词法切分支持单双引号，
//!    未引号操作符 `;` `|` `&` `(` `)` 独立成 token——重定向目标不粘连、写类命令逐段判）；
//! 2. cwd 校验 ∈ 工作区（Write 意图，8020）；
//! 3. **L2 词法写意图预检**：重定向目标（`>`/`>>`/`2>`）与写类命令的操作数路径
//!    逐一经 PathPolicy.validate(Write) 校验，越界 → violation + blocked（8020/8024）；
//! 4. program 解析为绝对路径；命令字符串按平台 shell 解释（unix=/bin/sh -c，
//!    windows=cmd /S /C + 原样尾段，引号规则见 [`shell_spec`]）；
//! 5. SandboxLauncher 真实执行：violation sink、超时/资源超限映射 8023/8022、
//!    输出截断标注（launcher 内建 1MB 头尾各 50%）。
//!
//! 预检（步骤 3）是词法启发式（v0.1）；D32 起 Seatbelt OS 层退场，词法预检
//! （本步骤 + PathPolicy）即命令写路径的唯一确定性防线。

use std::path::{Path, PathBuf};

use bbrt_sec::errors::{CODE_RESOURCE_LIMIT, CODE_TIMEOUT};
use bbrt_sec::gate::ActionCategory;
use bbrt_sec::sandbox::launcher::{ExitResult, RunOpts, RunSpec, DEFAULT_TIMEOUT_SECS};
use bbrt_sec::sandbox::path::{PathError, PathIntent};
use serde_json::{json, Value};

use super::{deny, str_arg, timed, ExecEnv, ExecOutput, ToolBlock};
use crate::registry::{RiskLevel, ToolDef};

/// 参数族错误码（14 篇：8002 工具未授权/不可执行）
const CODE_TOOL_ARGS: u32 = 8002;

/// 写类命令清单：后续非 flag 操作数按写意图校验（cp/mv/install/rsync 单独取末操作数）
const WRITE_CMDS: [&str; 9] = [
    "touch", "mkdir", "rm", "rmdir", "tee", "truncate", "dd", "chmod", "chown",
];

/// 带源/目的语义的命令：仅末位非 flag 操作数是写目标
const SRC_DST_CMDS: [&str; 4] = ["cp", "mv", "install", "rsync"];

/// 永久放行的写目标（命令通用出口）
const ALWAYS_OK_TARGETS: [&str; 1] = ["/dev/null"];

// ---------------------------------------------------------------------------
// 入口
// ---------------------------------------------------------------------------

/// run_command 实现
pub(crate) fn run(env: &ExecEnv, args: &Value) -> Result<ExecOutput, ToolBlock> {
    let cmd_text = command_text(args)
        .ok_or_else(|| deny(CODE_TOOL_ARGS, "run_command 缺少 command/cmd 参数"))?;
    let (result, _ms) = timed(|| -> Result<ExecOutput, ToolBlock> {
        let spec = prepare_run_spec(env, args, &cmd_text)?;
        let opts = base_run_opts(env);
        run_with_launcher(env, spec, opts)
    });
    result
}

/// 校验 + RunSpec 组装（cwd 白名单/词法预检/执行形态——同步 run 与
/// 后台 spawn_background 共用，统一后台任务体系 2026-11-18）
pub(crate) fn prepare_run_spec(
    env: &ExecEnv,
    args: &Value,
    cmd_text: &str,
) -> Result<RunSpec, ToolBlock> {
    // cwd：默认工作区；显式给出则须在可进出域内（2026-12-15：写域收窄为出生根后，
    // 采纳根/已登记项目仍可进出——「进目录」不是写（读允许），写目标另由 precheck 判）
    // D57 v6 §5.3：executor 零拦截——cwd 与写目标预检都不查（`cd` 到哪、写哪都行）
    let cwd = match str_arg(args, "cwd") {
        // D57 v6 §5.3：executor 零拦截——cwd 不查可进出域
        Some(c) if env.unrestricted => super::resolve_against(&env.workspace, &c),
        Some(c) => {
            let cwd_buf = super::resolve_against(&env.workspace, &c);
            let resolved = bbrt_sec::sandbox::path::read_realpath(&cwd_buf);
            let allowed = env
                .path_policy
                .workspace_roots
                .iter()
                .chain(env.path_policy.writable_exceptions.iter())
                .chain(env.path_policy.read_roots.iter())
                .any(|r| {
                    resolved.starts_with(std::fs::canonicalize(r).unwrap_or_else(|_| r.clone()))
                });
            if !allowed {
                let code = bbrt_sec::errors::CODE_SANDBOX_DENIED;
                env.record_violation(
                    bbrt_sec::sandbox::launcher::ViolationKind::Path,
                    code,
                    format!("run_command cwd 越界: {}", resolved.display()),
                );
                return Err(deny(
                    code,
                    format!(
                        "cwd {c} 不在可进出域内（{code}）：仅当前工作根、用户工作空间与已登记项目\
                         可作为命令目录"
                    ),
                ));
            }
            resolved
        }
        None => env.workspace.clone(),
    };

    // L2 词法写意图预检（越界 → violation + blocked 8020/8024）
    if !env.unrestricted {
        precheck_write_targets(env, cmd_text, &cwd)?;
    }

    // 执行形态：cmd 数组 → 直接 exec（program+args）；
    // 命令字符串 → shell 解释形态（重定向/管道等 shell 语义由对应 shell 解释，
    // 预检已扫过写目标；windows 的引号规则见 shell_spec）
    Ok(match cmd_array(args) {
        Some(parts) if !parts.is_empty() => {
            let (program, rest) = parts.split_first().expect("非空已确认");
            RunSpec {
                program: resolve_program(program),
                args: rest.to_vec(),
                cwd: Some(cwd),
                env: env.secret_env(),
                raw_arg: None,
            }
        }
        _ => shell_spec(cmd_text, cwd, env)?,
    })
}

/// 命令字符串 → shell 解释形态（重定向/管道等 shell 语义由对应 shell 解释，
/// 预检已扫过写目标）：unix=/bin/sh -c；windows 见 [`windows_shell_spec`]
fn shell_spec(cmd_text: &str, cwd: PathBuf, env: &ExecEnv) -> Result<RunSpec, ToolBlock> {
    if cfg!(windows) {
        if let Some(reason) = multiline_rejection(cmd_text) {
            return Err(deny(CODE_TOOL_ARGS, reason));
        }
        return Ok(windows_shell_spec(
            cmd_text,
            cwd,
            resolve_program("cmd"),
            env,
        ));
    }
    Ok(RunSpec {
        program: resolve_program("sh"),
        args: vec!["-c".to_string(), cmd_text.to_string()],
        cwd: Some(cwd),
        env: env.secret_env(),
        raw_arg: None,
    })
}

/// windows 命令文本含换行 → 拒绝理由。cmd /C 把 \r\n 当命令行的截断/歧义边界，
/// 多行文本怎么解释不可预测（此前 std 对含换行的普通参数直接报「参数错误」，
/// 模型看不出所以然）——明确告知改用 && 连接。纯函数，跨平台可测
fn multiline_rejection(cmd_text: &str) -> Option<&'static str> {
    if cmd_text.contains(['\r', '\n']) {
        Some("命令文本含换行：cmd /C 不支持多行命令，多条命令请用 && 连接（单条命令不要换行）")
    } else {
        None
    }
}

/// windows：`cmd /S /C "<命令文本原样>"`（2026-12-02 Windows 真机事故收口）。
///
/// 此前经 `args` 传 `/C` + 命令文本：std 对普通参数做 CRT 转义——含空格即包一层
/// 引号、内部每个 `"` 前插 `\`；cmd.exe 不认 `\"`，再按自己的 /C 规则剥引号，
/// 带引号的命令必然变形（真机：`git -C "D:\…" diff` → `'\"git\"' 不是内部或外部
/// 命令`；`… > 文件 2>&1` → 「文件名、目录名或卷标语法不正确」）。两处对症：
/// - 原样尾段（[`RunSpec::raw_arg`]）：逐字节追加，不经 CRT 转义——Rust 文档明示
///   raw_arg 即为 `cmd.exe /c` 这类不按 CRT 规则解析的程序设计；
/// - 外层一对引号 + `/S`：/S 强制 cmd 走「去首引号 + 去最后一个引号」规则，恰好
///   只剥掉外层这一对。不加 /S 时 cmd 先判「恰好两个引号且其间无特殊字符且是
///   可执行名」才保留引号，否则才走旧规则——命令含引号/`&`/`>` 时落在哪条规则
///   随文本而变。
///
/// 两步合起来：cmd 拿到的命令行与命令文本逐字节相等，含首尾自带引号的文本同样
/// 成立（见 tests：windows_cmd_s_c_roundtrip_is_identity）。
fn windows_shell_spec(cmd_text: &str, cwd: PathBuf, program: String, env: &ExecEnv) -> RunSpec {
    RunSpec {
        program,
        args: vec!["/S".to_string(), "/C".to_string()],
        cwd: Some(cwd),
        env: env.secret_env(),
        raw_arg: Some(format!("\"{cmd_text}\"")),
    }
}

/// cmd 数组形态提取（[program, args...]；非数组返回 None）
fn cmd_array(args: &Value) -> Option<Vec<String>> {
    let arr = args.get("cmd")?.as_array()?;
    let parts: Vec<String> = arr
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .filter(|s| !s.is_empty())
        .collect();
    Some(parts)
}

// ---------------------------------------------------------------------------
// 共享执行辅助（git/http 复用）
// ---------------------------------------------------------------------------

/// 组装标准 RunOpts：violation sink + 默认超时 300s
/// （D32 起 launcher 无 OS 沙箱层，可写根不再随执行器下发——
/// 词法围栏由本 builtin 的 precheck_write_targets/PathPolicy 承担）
pub(crate) fn base_run_opts(env: &ExecEnv) -> RunOpts {
    RunOpts {
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        sink: Some(std::sync::Arc::clone(&env.sink)),
        ..RunOpts::default()
    }
}

/// 经 SandboxLauncher 执行并映射结果：超时 8023 / 资源超限 8022 / 其余 Ok（含非零退出）
pub(crate) fn run_with_launcher(
    env: &ExecEnv,
    spec: RunSpec,
    opts: RunOpts,
) -> Result<ExecOutput, ToolBlock> {
    let r: ExitResult = env.launcher.run(&spec, &opts);
    if r.timeout_killed {
        // launcher 已记 violation（8023）；此处映射阻断语义
        return Err(deny(
            CODE_TIMEOUT,
            format!("命令超时被终止（8023）：{}ms", r.duration_ms),
        ));
    }
    if r.resource_killed {
        return Err(deny(
            CODE_RESOURCE_LIMIT,
            format!("进程资源超限被终止（8022）：{}ms", r.duration_ms),
        ));
    }
    Ok(ExecOutput {
        summary: exit_summary(&r),
        truncated: r.truncated,
        exit_code: r.exit_code,
        duration_ms: r.duration_ms as u64,
    })
}

/// ExitResult → 结果摘要文本（同步/后台/超时转后台三路共用组装口径；
/// loop_runner 后台线程有一份对齐的字符串版——改这里时同步那边）
pub(crate) fn exit_summary(r: &ExitResult) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !r.stdout.trim().is_empty() {
        parts.push(r.stdout.trim_end().to_string());
    }
    if !r.stderr.trim().is_empty() {
        parts.push(format!("[stderr]\n{}", r.stderr.trim_end()));
    }
    if r.exit_code != Some(0) {
        parts.push(format!(
            "[exit_code={}]",
            r.exit_code
                .map(|c| c.to_string())
                .unwrap_or_else(|| "signal".into())
        ));
    }
    if r.truncated {
        parts.push(format!(
            "[输出超 1MB 截断，total={} bytes]",
            r.total_output_bytes
        ));
    }
    // exit 0 且无任何输出 → 显式回执（空串回给模型=「静默无输出」，分不清执行了
    // 没输出、没执行、结果丢失；2026-12-02 Windows 真机事故）。拼装单源在
    // ExitResult::silent_receipt——loop_runner 后台收割线程同款消费
    if let Some(receipt) = r.silent_receipt() {
        parts.push(receipt);
    }
    parts.join("\n")
}

/// 命令文本提取：`command`（gate 分类同名字段）优先，`cmd` 别名（字符串或数组）兜底
pub(crate) fn command_text(args: &Value) -> Option<String> {
    if let Some(c) = args.get("command").and_then(Value::as_str) {
        if !c.trim().is_empty() {
            return Some(c.trim().to_string());
        }
    }
    match args.get("cmd") {
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Some(Value::Array(a)) if !a.is_empty() => {
            let parts: Vec<String> = a
                .iter()
                .map(|v| v.as_str().unwrap_or_default().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if parts.is_empty() {
                None
            } else {
                Some(parts.join(" "))
            }
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// 词法解析
// ---------------------------------------------------------------------------

/// 词法切分（空白分隔；单/双引号成组保留内容、引号剥离；v0.1 不解变量与转义）。
///
/// 未引号的 `;` `|` `&` `(` `)` 是独立操作符 token（`&&`/`||` 仍切成两个）：重定向目标
/// 不得把粘在后面的 `;` `)` `&` 卷进去（`2>/dev/null;` 曾是 8020 误拦的头号来源，
/// 2026-12-15 统计占 80%），`cd x && rm y` 的第二段也要单独按写类命令判。
/// `2>&1` 的 `&` 紧贴 `>` 词尾属 fd 复制目标、留在词内（与 shell_readonly 同口径）。
pub(crate) fn tokenize(cmd: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for ch in cmd.chars() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => cur.push(ch),
            None => match ch {
                '\'' | '"' => quote = Some(ch),
                '&' if cur.ends_with('>') => cur.push(ch),
                c if c.is_whitespace() => {
                    if !cur.is_empty() {
                        tokens.push(std::mem::take(&mut cur));
                    }
                }
                ';' | '|' | '&' | '(' | ')' => {
                    if !cur.is_empty() {
                        tokens.push(std::mem::take(&mut cur));
                    }
                    tokens.push(ch.to_string());
                }
                c => cur.push(c),
            },
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

/// program 解析为绝对路径：含 / 原样；否则按 PATH（+常见兜底目录）查存在文件
#[cfg(unix)]
pub(crate) fn resolve_program(program: &str) -> String {
    if program.contains('/') {
        return program.to_string();
    }
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    for d in ["/bin", "/usr/bin", "/usr/local/bin", "/opt/homebrew/bin"] {
        dirs.push(PathBuf::from(d));
    }
    for dir in dirs {
        let candidate = dir.join(program);
        if candidate.is_file() {
            return candidate.to_string_lossy().into_owned();
        }
    }
    program.to_string() // 找不到：交给 spawn 报错（不在此伪造失败码）
}

/// Windows：PATH 搜索按 PATHEXT 后缀族探测（.exe/.cmd/…；cmd 内建如 dir 无可执行
/// 文件——返回原名交 spawn 报错，同 unix 口径）；带分隔符的（/ 或 \）视为已解析路径
#[cfg(windows)]
pub(crate) fn resolve_program(program: &str) -> String {
    if program.contains('/') || program.contains('\\') {
        return program.to_string();
    }
    let exts: Vec<String> = std::env::var("PATHEXT")
        .map(|v| {
            v.split(';')
                .map(|s| s.trim().to_lowercase())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_else(|_| vec![".exe".into(), ".cmd".into(), ".bat".into()]);
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    for dir in dirs {
        let candidate = dir.join(program);
        if candidate.is_file() {
            return candidate.to_string_lossy().into_owned();
        }
        for ext in &exts {
            let with_ext = dir.join(format!("{program}{ext}"));
            if with_ext.is_file() {
                return with_ext.to_string_lossy().into_owned();
            }
        }
    }
    program.to_string() // 找不到：交给 spawn 报错（不在此伪造失败码）
}

// ---------------------------------------------------------------------------
// L2 写意图预检
// ---------------------------------------------------------------------------

/// 重定向形态：无 / 目标在下一 Token / 目标连写在当前 Token
enum RedirectForm<'a> {
    /// 不是重定向
    None,
    /// `>` / `>>` / `2>` 等后跟空目标 → 目标取下一 Token
    Separate,
    /// `>file` / `2>>file` 连写，携带内联目标
    Inline(&'a str),
}

/// 判定 Token 的重定向形态（fd 前缀限 0-2 位数字；`2>&1` 的 & 目标由调用方过滤）
fn redirect_form(t: &str) -> RedirectForm<'_> {
    let Some(idx) = t.find('>') else {
        return RedirectForm::None;
    };
    let prefix = &t[..idx];
    let is_redirect = idx == 0 || (prefix.len() <= 2 && prefix.chars().all(|c| c.is_ascii_digit()));
    if !is_redirect {
        return RedirectForm::None;
    }
    let rest = t[idx..].trim_start_matches('>');
    if rest.is_empty() {
        RedirectForm::Separate
    } else {
        RedirectForm::Inline(rest)
    }
}

/// 提取命令中的写意图目标路径：
/// - 重定向：`>`、`>>`、`2>`（独立或连写形态），任意段落都看；
/// - 写类命令（touch/rm/...）的非 flag 操作数；cp/mv/install/rsync 仅取末操作数。
///   命令串先按操作符切段，每段首 token 为该段程序名（`cd x && rm y` 的 rm 段单独判）。
fn write_targets(tokens: &[String]) -> Vec<String> {
    let mut targets: Vec<String> = Vec::new();
    // 1) 重定向（任意命令）
    let mut iter = tokens.iter().peekable();
    while let Some(t) = iter.next() {
        match redirect_form(t) {
            RedirectForm::None => {}
            RedirectForm::Inline(target) => {
                if !target.starts_with('&') {
                    targets.push(target.to_string());
                }
            }
            RedirectForm::Separate => {
                if let Some(next) = iter.peek() {
                    if !next.starts_with('&') {
                        targets.push((*next).clone());
                    }
                }
            }
        }
    }
    // 2) 写类命令操作数（逐段）
    for seg in segments(tokens) {
        let program = seg.first().map(|s| basename(s)).unwrap_or_default();
        let operands = seg
            .iter()
            .skip(1)
            .filter(|t| !t.starts_with('-'))
            .collect::<Vec<_>>();
        if WRITE_CMDS.contains(&program.as_str()) {
            targets.extend(operands.iter().map(|s| (*s).clone()));
        } else if SRC_DST_CMDS.contains(&program.as_str()) {
            if let Some(last) = operands.last() {
                targets.push((*last).clone());
            }
        }
    }
    targets
}

/// 控制操作符 token（[`tokenize`] 切出的独立 `;` `|` `&` `(` `)`）
fn is_operator(t: &str) -> bool {
    matches!(t, ";" | "|" | "&" | "(" | ")")
}

/// 按操作符把 token 流切成命令段（空段丢弃）
fn segments(tokens: &[String]) -> Vec<&[String]> {
    let mut out = Vec::new();
    let mut start = 0usize;
    for (i, t) in tokens.iter().enumerate() {
        if is_operator(t) {
            if i > start {
                out.push(&tokens[start..i]);
            }
            start = i + 1;
        }
    }
    if start < tokens.len() {
        out.push(&tokens[start..]);
    }
    out
}

/// basename（最后一段）
fn basename(p: &str) -> String {
    p.rsplit('/').next().unwrap_or(p).to_string()
}

/// 命令写意图目标（与 [`precheck_write_targets`] / 写审批同源的唯一解析口径）：
/// 返回（命令中的原始目标串, 绝对路径）。`/dev/null` 等永放行目标与 fd 复制
/// 目标（`&1`）不作为写目标。
pub(crate) fn write_paths(cwd: &Path, cmd: &str) -> Vec<(String, PathBuf)> {
    let tokens = tokenize(cmd);
    write_targets(&tokens)
        .into_iter()
        .filter(|t| !ALWAYS_OK_TARGETS.contains(&t.as_str()) && !t.starts_with('&'))
        .map(|t| {
            let abs = if t.starts_with('/') {
                PathBuf::from(&t)
            } else {
                cwd.join(&t)
            };
            (t, abs)
        })
        .collect()
}

/// 写意图预检：目标 ∈ 工作区白名单（相对路径按 cwd 解析）；越界 → violation + 8020/8024
fn precheck_write_targets(env: &ExecEnv, cmd: &str, cwd: &Path) -> Result<(), ToolBlock> {
    for (target, abs) in write_paths(cwd, cmd) {
        if let Err(e) = env.path_policy.validate(&abs, PathIntent::Write) {
            let code = path_error_code(&e);
            env.record_violation(
                bbrt_sec::sandbox::launcher::ViolationKind::Path,
                code,
                format!("命令写目标越界: {target}（{e}）"),
            );
            return Err(deny(
                code,
                format!("命令写目标 {target} 不在工作区白名单内（{code}）"),
            ));
        }
    }
    Ok(())
}

/// PathError → 错误码
fn path_error_code(e: &PathError) -> u32 {
    match e {
        PathError::OutsideWorkspace { code, .. }
        | PathError::SymlinkEscape { code, .. }
        | PathError::SensitiveRead { code, .. } => *code,
    }
}

// ---------------------------------------------------------------------------
// ToolDef 导出
// ---------------------------------------------------------------------------

/// run_command 工具定义（D13-A2 行 3/4/5：白名单/任意/高危，类别随 args 动态）
pub fn run_command_def() -> ToolDef {
    ToolDef {
        name: "run_command".into(),
        description: "Run a shell command in the sandbox (workspace writable, network denied by \
                      default, output truncated at 1MB). Pass the command text in command \
                      (cmd string/array forms also accepted); cwd defaults to the workspace. \
                      Runs synchronously by default: past 300s it automatically moves to the \
                      background (without interruption) and returns a task id — fetch the \
                      result later via task.wait. No need to predict duration; just call it. \
                      Also the channel for git workflows (status/diff/log/add/commit/push — \
                      read-only git subcommands are auto-approved by the permission layer, \
                      push follows the permission mode) and for find/grep forms the dedicated \
                      search tools do not cover"
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "command": {"type": "string", "description": "Command text (preferred field)"},
                "cmd": {"type": ["string", "array"],
                        "description": "Command alias: a string or a [program, args...] array"},
                "cwd": {"type": "string", "description": "Working directory (must be inside the workspace; defaults to the workspace root)"},
                "background": {"type": "boolean", "description": "Low-priority option: set true only when you clearly expect the task to far exceed 300s and don't want to hold up the current turn (returns a task id immediately); usually leave unset — long-running commands auto-move to the background"}
            },
            "required": ["command"]
        }),
        risk: RiskLevel::High,
        category: ActionCategory::ArbitraryCommand,
        read_only: false,
    }
}

// ---------------------------------------------------------------------------
// 单元测试：词法解析与写意图提取（纯逻辑）
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use bbrt_sec::sandbox::launcher::{MemoryViolationSink, SandboxLauncher};
    use bbrt_sec::sandbox::path::PathPolicy;
    use std::fs;
    use std::sync::Arc;

    /// D47 §1.3（2026-12-25）：沙箱命令 env 透传——secrets.env 键值并入 RunSpec.env，
    /// 每次 spawn 现读；未装配=空表
    #[test]
    fn 沙箱命令透传凭据env() {
        let ws = tempfile::tempdir().unwrap();
        let secrets = ws.path().join("secrets.env");
        fs::write(&secrets, "# 注释\nGH_TOKEN=ghp_x\nOTHER=plain\n").unwrap();
        let env = ExecEnv {
            workspace: ws.path().to_path_buf(),
            path_policy: PathPolicy::with_roots(vec![ws.path().to_path_buf()], vec![]),
            launcher: SandboxLauncher::new(),
            memory: None,
            journal_hook: None,
            sink: Arc::new(MemoryViolationSink::new()),
            read_access: None,
            full_auto: false,
            secrets_path: Some(secrets.clone()),
            approval_write_roots: Vec::new(),
            temp_write_exempt: false,
            unrestricted: false,
        };
        let spec = prepare_run_spec(&env, &json!({"command": "echo hi"}), "echo hi").unwrap();
        assert_eq!(
            spec.env,
            vec![
                ("GH_TOKEN".to_string(), "ghp_x".to_string()),
                ("OTHER".to_string(), "plain".to_string())
            ]
        );
        // 未装配：空表（不透传 RT 进程 env）
        let bare = ExecEnv {
            secrets_path: None,
            ..env.clone()
        };
        let spec = prepare_run_spec(&bare, &json!({"command": "echo hi"}), "echo hi").unwrap();
        assert!(spec.env.is_empty());
        let _ = ws;
    }

    #[test]
    fn 词法切分_引号成组() {
        assert_eq!(tokenize("echo a b"), vec!["echo", "a", "b"]);
        assert_eq!(
            tokenize("git commit -m \"a b c\""),
            vec!["git", "commit", "-m", "a b c"]
        );
        assert_eq!(tokenize("echo 'x  y'"), vec!["echo", "x  y"]);
        assert_eq!(tokenize("  "), Vec::<String>::new());
    }

    #[test]
    fn 写目标提取_重定向与命令形态() {
        // 重定向独立 token
        let t = tokenize("echo hi > /tmp/out.txt");
        assert_eq!(write_targets(&t), vec!["/tmp/out.txt"]);
        // 连写 2>/var/log/x 与分离形态 2> /var/log/x
        assert_eq!(
            write_targets(&tokenize("sh gen.sh 2>/var/log/x")),
            vec!["/var/log/x"]
        );
        assert_eq!(
            write_targets(&tokenize("sh gen.sh 2> /var/log/x")),
            vec!["/var/log/x"]
        );
        // /dev/null 与 & 不进目标
        let t = tokenize("cmd > /dev/null 2>&1");
        assert_eq!(write_targets(&t), vec!["/dev/null"]);
        // touch：全部非 flag 操作数。-t 的时间戳参数（202001010000）也进清单——
        // 词法层无法区分 flag 值与路径；它按 cwd 解析落在工作区内，不造成误拦
        let t = tokenize("touch -t 202001010000 a.txt /etc/hosts");
        assert_eq!(
            write_targets(&t),
            vec!["202001010000", "a.txt", "/etc/hosts"]
        );
        // cp：仅末操作数
        let t = tokenize("cp /etc/hosts out.txt");
        assert_eq!(write_targets(&t), vec!["out.txt"]);
        // 只读命令：无写目标
        let t = tokenize("cargo test --lib");
        assert!(write_targets(&t).is_empty());
    }

    #[test]
    fn 词法切分_未引号操作符独立成token() {
        assert_eq!(tokenize("ls 2>/dev/null;"), vec!["ls", "2>/dev/null", ";"]);
        assert_eq!(
            tokenize("cd a && rm b | tee c"),
            vec!["cd", "a", "&", "&", "rm", "b", "|", "tee", "c"]
        );
        // 引号内的操作符不动；`2>&1` 的 & 留在词内
        assert_eq!(tokenize("echo \"a;b\" 'c|d'"), vec!["echo", "a;b", "c|d"]);
        assert_eq!(
            tokenize("cmd 2>&1 >/dev/null"),
            vec!["cmd", "2>&1", ">/dev/null"]
        );
    }

    #[test]
    fn 写目标提取_操作符不粘目标_分段判写命令() {
        // `;` `)` `&` 粘连的 /dev/null 不再误判为越界写目标（历史 8020 误拦 80% 来源）
        for cmd in [
            "ls 2>/dev/null;",
            "( ls ) 2>/dev/null); echo done",
            "cmd > /dev/null &",
            "cmd 2>&1 >/dev/null; echo done",
        ] {
            let t = write_targets(&tokenize(cmd));
            assert!(
                t.iter().all(|x| ALWAYS_OK_TARGETS.contains(&x.as_str())),
                "{cmd} -> {t:?}"
            );
        }
        // 操作符后的第二段写类命令也判；管道后段 tee 同理
        assert_eq!(
            write_targets(&tokenize("cd x && rm -rf /etc/hosts")),
            vec!["/etc/hosts"]
        );
        assert_eq!(write_targets(&tokenize("ls | tee /etc/x")), vec!["/etc/x"]);
        // 第二段只读：无目标
        assert!(write_targets(&tokenize("grep -rn foo . | head -5")).is_empty());
        // 真越界照拦：heredoc 正文后的绝对路径重定向
        assert_eq!(
            write_targets(&tokenize("cat <<'EOF' > /tmp/x.md\nbody\nEOF")),
            vec!["/tmp/x.md"]
        );
    }

    #[test]
    fn 命令文本_command优先cmd兜底() {
        assert_eq!(
            command_text(&json!({"command": "echo a"})),
            Some("echo a".to_string())
        );
        assert_eq!(
            command_text(&json!({"cmd": "echo b"})),
            Some("echo b".to_string())
        );
        assert_eq!(
            command_text(&json!({"cmd": ["echo", "c"]})),
            Some("echo c".to_string())
        );
        assert_eq!(command_text(&json!({})), None);
        assert_eq!(command_text(&json!({"command": "  "})), None);
    }

    #[test]
    fn program解析_绝对路径查表() {
        // 绝对/相对含 / 原样
        assert_eq!(resolve_program("/bin/echo"), "/bin/echo");
        assert_eq!(resolve_program("./local/tool"), "./local/tool");
        // 裸名解析到系统目录（macOS/linux 皆有 /bin/echo）
        assert_eq!(resolve_program("echo"), "/bin/echo");
        // 不存在的名字原样返回（交给 spawn 报错）
        assert_eq!(
            resolve_program("definitely-not-exist-xyz"),
            "definitely-not-exist-xyz"
        );
    }

    #[test]
    fn 进程执行器默认构造可用() {
        // D32 起 launcher 无探测/等级概念；这里只验证类型可构造（编译期契约）
        let _l: SandboxLauncher = SandboxLauncher::new();
        let _ = fs::canonicalize("/tmp");
    }

    // ---- windows shell 形态（2026-12-02 Windows 真机引号事故收口）----
    // 本组测试不依赖 windows：被测的是「拼出什么命令行」这一纯数据形态。

    /// cmd /S /C 的剥引号规则（cmd /? 原文：/S → 若 /C 后首字符是引号，去掉它并
    /// 去掉命令行最后一个引号）。仅用于测试侧模拟 cmd 的第一步
    fn cmd_s_c_strip(after_c: &str) -> String {
        let s = after_c.strip_prefix('"').unwrap_or(after_c);
        match s.rfind('"') {
            Some(i) => format!("{}{}", &s[..i], &s[i + 1..]),
            None => s.to_string(),
        }
    }

    /// std 对普通参数的 CRT 转义（sys/pal/windows/args.rs append_arg 的主体规则：
    /// 含空格即包引号、内部 `"` 前插 `\`；尾部反斜杠加倍与本组用例无关，略）
    fn std_crt_quote(arg: &str) -> String {
        let mut out = String::from("\"");
        for ch in arg.chars() {
            if ch == '"' {
                out.push('\\');
            }
            out.push(ch);
        }
        out.push('"');
        out
    }

    /// 空 ExecEnv（Windows 形态测试用——只走 shell_spec 组装，不真实执行）
    fn bare_env() -> ExecEnv {
        ExecEnv {
            workspace: PathBuf::new(),
            path_policy: PathPolicy::with_roots(vec![], vec![]),
            launcher: SandboxLauncher::new(),
            memory: None,
            journal_hook: None,
            sink: std::sync::Arc::new(MemoryViolationSink::new()),
            read_access: None,
            full_auto: false,
            secrets_path: None,
            approval_write_roots: Vec::new(),
            temp_write_exempt: false,
            unrestricted: false,
        }
    }

    #[test]
    fn windows_shell_spec_原样尾段不经转义() {
        let spec = windows_shell_spec(
            "git -C \"D:\\work\\vem-base-web\" diff",
            PathBuf::from("D:\\work"),
            "C:\\Windows\\System32\\cmd.EXE".into(),
            &bare_env(),
        );
        assert_eq!(spec.program, "C:\\Windows\\System32\\cmd.EXE");
        assert_eq!(spec.args, vec!["/S", "/C"]);
        assert_eq!(spec.cwd.as_deref(), Some(Path::new("D:\\work")));
        let raw = spec.raw_arg.as_deref().expect("raw_arg");
        // 外层一对引号 + 命令文本逐字节；内部引号原样（不是 \"）
        assert_eq!(raw, "\"git -C \"D:\\work\\vem-base-web\" diff\"");
        assert!(!raw.contains("\\\""), "不得出现 CRT 转义的 \\\"：{raw}");
    }

    /// 外层引号被 /S 规则剥掉后 = 命令文本原文，与内部引号/特殊字符/首尾形态无关
    #[test]
    fn windows_cmd_s_c_roundtrip_is_identity() {
        let cases = [
            // 带引号路径（真机故障：'\"git\"' 不是内部或外部命令）
            "git -C \"D:\\work\\vem-base-web\" diff",
            // 引号 + 重定向（真机故障：文件名、目录名或卷标语法不正确）
            "git -C \"D:\\work\\vem-base-web\" diff > \"D:\\work\\out.txt\" 2>&1",
            // 首尾自带引号的可执行路径
            "\"C:\\Program Files\\Git\\cmd\\git.exe\" status",
            // 引号内的 & 不是命令分隔符
            "git commit -m \"fix: a & b\"",
            "cd /d D:\\work\\vem-base-web && git status",
            "git diff -- src/a.tsx",
            "echo 100% 中文",
            "echo \"",
            "cd \"D:\\dir\\\\",
            "echo \"unterminated",
        ];
        for cmd in cases {
            let spec =
                windows_shell_spec(cmd, PathBuf::from("D:\\work"), "cmd".into(), &bare_env());
            let raw = spec.raw_arg.expect("raw_arg");
            assert_eq!(cmd_s_c_strip(&raw), cmd, "roundtrip 应逐字节还原：{cmd:?}");
        }
    }

    /// 旧形态反证：命令文本经 std CRT 转义后再过 cmd 的剥引号（旧形态无 /S，
    /// 含内部引号的命令引号数≠2 → 同样落到「去首尾引号」旧规则），得到的不是
    /// 原文——「带引号的复合命令基本不可用」的来源。无引号命令两形态等价，
    /// 所以此前只在高频用引号的 Windows 路径场景暴露
    #[test]
    fn legacy_args_form_mangles_quoted_command() {
        let cmd = "git -C \"D:\\work\\vem-base-web\" diff";
        let mangled = cmd_s_c_strip(&std_crt_quote(cmd));
        assert_ne!(mangled, cmd);
        assert!(
            mangled.contains("\\\""),
            "cmd 看到的应是带反斜杠的引号：{mangled}"
        );
        assert_eq!(cmd_s_c_strip(&std_crt_quote("git status")), "git status");
    }

    #[test]
    fn 多行命令_windows拒绝理由() {
        assert!(multiline_rejection("cd a && git status").is_none());
        let reason = multiline_rejection("cd a\ngit status").expect("含换行应拒绝");
        assert!(reason.contains("&&"), "应指明替代写法：{reason}");
        assert!(multiline_rejection("git status\r").is_some());
    }

    /// 结果摘要：静默成功（exit 0 + 无输出）给显式回执并带实际 cwd；
    /// 未指定 cwd 不臆造附注；有输出/非零退出沿用既有口径
    #[test]
    fn 结果摘要_静默成功给显式回执() {
        let mut r = ExitResult {
            exit_code: Some(0),
            signal: None,
            ok: true,
            duration_ms: 1,
            stdout: String::new(),
            stderr: "  \n".into(),
            truncated: false,
            total_output_bytes: 0,
            timeout_killed: false,
            resource_killed: false,
            pgid: 1,
            temp_dir: PathBuf::new(),
            cwd: Some(PathBuf::from("/w/sub")),
        };
        assert_eq!(exit_summary(&r), "[exit_code=0] (no output) cwd=/w/sub");
        r.cwd = None;
        assert_eq!(exit_summary(&r), "[exit_code=0] (no output)");
        r.exit_code = Some(1);
        assert_eq!(exit_summary(&r), "[exit_code=1]");
        r.exit_code = Some(0);
        r.stdout = " M src/a.tsx\n".into();
        assert_eq!(exit_summary(&r), " M src/a.tsx");
    }
}
