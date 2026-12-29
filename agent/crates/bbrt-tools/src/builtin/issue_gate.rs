//! 事项会话授权门（2026-12-29；用户口径「要做什么一定要经过用户确定才去做」+「保持平滑，
//! 不是所有事都要问」）。
//!
//! 事项会话仍是零拦截（审批链 / 权限点 / 危险规则 / 读审批全跳），但「做什么」分三类，
//! 要用户先批准——批准记在事项卡 `grants` 上，只由用户定夺带 grants 的决策卡时追加
//! （壳 decide），事项会话与助手都不能自授：
//! - `implement` 改代码与提交：write_file / edit_file / 不只读、也不在构建白名单里的命令
//! - `push`     推送到远端：git push / gh pr …
//! - `external` 对外发送、评论、发布、部署：CorpWrite 工具、非只读声明的 MCP 工具、
//!   helm/kubectl 写动作、docker push、npm/cargo publish、curl 写形态、ssh/scp
//!
//! 调查自由：读 / 搜 / 只读命令 / 构建测试工具直调不受限。事项被用户停下
//! （runState=paused 或自主度 hold）时三类一律拦。纯函数便于单测；接入点在
//! `pipeline::check` 的零拦截分支。

use bbrt_project::issue::{grant_label, Issue, ISSUE_GRANTS};
use bbrt_sec::gate::{is_plain_direct_invocation, prefix_match};
use bbrt_sec::shell_readonly::is_readonly_command;
use serde_json::Value;

pub const IMPLEMENT: &str = "implement";
pub const PUSH: &str = "push";
pub const EXTERNAL: &str = "external";

/// 事项工作树 `{userDir}/evolution/wt/<I-nnn>` → 事项编号（不是这个形态回 None：
/// 其它零拦截会话不受本门约束）
pub fn issue_id_of_workspace(ws: &std::path::Path) -> Option<String> {
    let name = ws.file_name()?.to_str()?;
    let digits = name.strip_prefix("I-")?;
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())).then(|| name.to_string())
}

/// 命令行是否属于「推送」：git push（含 `git -C 目录 push` 形态）或 gh pr 的写动作
fn is_push(tokens: &[&str]) -> bool {
    for (i, t) in tokens.iter().enumerate() {
        if *t == "git" && tokens[i + 1..(i + 5).min(tokens.len())].contains(&"push") {
            return true;
        }
        if *t == "gh" && tokens.get(i + 1) == Some(&"pr") && i == 0 {
            return true;
        }
    }
    false
}

/// 命令是否属于「对外」：部署/发布/远端执行/写形态的网络请求
fn is_external(first: &str, tokens: &[&str]) -> bool {
    let has = |verbs: &[&str]| tokens.iter().any(|t| verbs.contains(t));
    match first {
        "helm" => has(&[
            "upgrade",
            "install",
            "uninstall",
            "rollback",
            "create",
            "delete",
            "patch",
        ]),
        "kubectl" | "k" => has(&[
            "apply", "set", "delete", "create", "rollout", "patch", "scale", "replace", "edit",
            "exec", "cp",
        ]),
        "docker" | "podman" | "nerdctl" => has(&["push"]),
        "npm" | "pnpm" | "yarn" | "bun" => has(&["publish"]),
        "mvn" | "mvnd" | "gradle" | "gradlew" | "./gradlew" => {
            has(&["deploy", "publish", "release"])
        }
        "cargo" => has(&["publish"]),
        "twine" => has(&["upload"]),
        "curl" => {
            // 写形态：-X POST/PUT/DELETE/PATCH、带请求体、上传
            tokens.windows(2).any(|w| {
                w[0] == "-x" && matches!(w[1], "post" | "put" | "delete" | "patch" | "lock")
            }) || has(&[
                "-d",
                "--data",
                "--data-raw",
                "--data-binary",
                "--json",
                "-F",
                "--form",
                "-T",
                "--upload-file",
            ])
        }
        "wget" => has(&["--post-data", "--post-file", "--method"]),
        "ssh" | "scp" | "sftp" => true,
        _ => false,
    }
}

/// 构建 / 测试 / 静态检查工具直调：调查阶段复现问题、验证假设都靠它们，不算「实施」
/// （含发布动词的已在前一步判成对外）。make/just 这类任务运行器不在此列（跑的是仓内任意脚本）
fn is_build_test(first: &str, tokens: &[&str]) -> bool {
    let has = |verbs: &[&str]| tokens.iter().any(|t| verbs.contains(t));
    match first {
        "cargo" => !has(&["install"]),
        "go" => !has(&["install", "get"]),
        "mvn" | "mvnd" | "gradle" | "gradlew" | "./gradlew" => true,
        "pytest" | "py.test" | "tsc" | "jest" | "vitest" | "mocha" | "ruff" | "clippy"
        | "rustfmt" | "gofmt" => true,
        "python" | "python3" => tokens.iter().any(|t| *t == "pytest"),
        "npm" | "pnpm" | "yarn" | "bun" | "npx" => has(&[
            "test",
            "build",
            "lint",
            "check",
            "typecheck",
            "tsc",
            "vitest",
            "jest",
        ]),
        _ => false,
    }
}

/// run_command 的命令属于哪一类（None = 不受限：只读命令 / 构建测试工具直调）
pub fn command_class(cmd: &str, whitelist: &[String]) -> Option<&'static str> {
    if is_readonly_command(cmd) {
        return None;
    }
    let lower = cmd.to_ascii_lowercase();
    let tokens: Vec<&str> = lower.split_whitespace().collect();
    if is_push(&tokens) {
        return Some(PUSH);
    }
    let first = tokens
        .first()
        .copied()
        .unwrap_or("")
        .rsplit('/')
        .next()
        .unwrap_or("");
    if is_external(first, &tokens) {
        return Some(EXTERNAL);
    }
    // 不带写形态的 curl / wget 就是读网页（调查自由）；写形态已在上面判成对外
    if matches!(first, "curl" | "wget") {
        return None;
    }
    if is_build_test(first, &tokens) {
        return None;
    }
    if whitelist.iter().any(|p| prefix_match(p, cmd)) && is_plain_direct_invocation(cmd) {
        return None;
    }
    Some(IMPLEMENT)
}

/// 公司域写（与 gate 静态表 CorpWrite 一份名单）+ 凭据写：对外、落他人或共享面
const CORP_WRITE: &[&str] = &[
    "doc_write",
    "im_send",
    "file_upload",
    "app_write",
    "mail_send",
    "group_create",
    "group_invite",
    "schedule_create",
    "schedule_cancel",
    "secret_set",
    "secret_del",
];

/// 一次工具调用属于哪一类（None = 不受限）。
///
/// `mcp_read_only`：MCP 工具是否声明了标准 readOnlyHint——没声明的第三方 MCP 写面
/// 一律按「对外」要批准（宁可多问一次，不让事项悄悄动外部系统）
pub fn tool_class(
    tool: &str,
    mcp_read_only: bool,
    args: &Value,
    whitelist: &[String],
) -> Option<&'static str> {
    let bare = bbrt_sec::gate::bare_tool_name(tool);
    if matches!(tool, "write_file" | "edit_file") {
        return Some(IMPLEMENT);
    }
    if tool == "run_command" {
        let cmd = args.get("command").and_then(Value::as_str).unwrap_or("");
        return command_class(cmd, whitelist);
    }
    if tool.starts_with("mcp.") || tool.contains("__") {
        return if mcp_read_only { None } else { Some(EXTERNAL) };
    }
    if CORP_WRITE.contains(&bare) {
        return Some(EXTERNAL);
    }
    None
}

/// 判定：事项停着（用户说先停）→ 三类一律拦；否则看卡上有没有这一类的批准。
/// Err 文案直接给模型看：说清缺哪一类、怎么补（建带 grants 的决策卡）
pub fn check(issue: &Issue, class: &str) -> Result<(), String> {
    let label = grant_label(class);
    if issue.run_state == "paused" || issue.auto_state() == "hold" {
        return Err(format!(
            "事项 {} 已被用户停下（{}），「{}」类动作不放行；等用户恢复（或 project_snapshot 看最新状态）再继续",
            issue.id,
            if issue.run_state == "paused" { "已暂停" } else { "自主度 hold" },
            label
        ));
    }
    if issue.grants.iter().any(|g| g == class) {
        return Ok(());
    }
    let have: Vec<&str> = issue
        .grants
        .iter()
        .map(|g| {
            ISSUE_GRANTS
                .iter()
                .find(|x| *x == g)
                .map(|x| grant_label(x))
                .unwrap_or("未知")
        })
        .collect();
    Err(format!(
        "这一步属于「{}」，用户还没批准{}。先调查/读/搜索/跑测试都不受限；要动手请用 \
         project_decision_request 建一张决策卡：选项写清你打算做什么，grants=[\"{}\"] 表示用户\
         点选后放行这一类；用户点选后这里自动放行。不要换别的命令或工具绕过去。",
        label,
        if have.is_empty() {
            String::new()
        } else {
            format!("（已批准：{}）", have.join(" · "))
        },
        class
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wl() -> Vec<String> {
        vec!["cargo test".into(), "mvn".into()]
    }

    #[test]
    fn workspace_name_maps_to_issue_id() {
        assert_eq!(
            issue_id_of_workspace(std::path::Path::new("/x/evolution/wt/I-003")),
            Some("I-003".into())
        );
        assert_eq!(
            issue_id_of_workspace(std::path::Path::new("/x/evolution/wt/other")),
            None
        );
        assert_eq!(
            issue_id_of_workspace(std::path::Path::new("/x/evolution/wt/I-")),
            None
        );
        assert_eq!(issue_id_of_workspace(std::path::Path::new("/proj")), None);
    }

    #[test]
    fn commands_split_into_free_implement_push_external() {
        let wl = wl();
        // 调查自由
        assert_eq!(command_class("ls -la", &wl), None);
        assert_eq!(command_class("git status", &wl), None);
        assert_eq!(command_class("grep -rn foo src", &wl), None);
        assert_eq!(command_class("cargo test -p bbrt", &wl), None);
        assert_eq!(command_class("mvn -q test", &wl), None);
        assert_eq!(command_class("./gradlew test", &wl), None);
        assert_eq!(command_class("go test ./...", &wl), None);
        assert_eq!(command_class("python3 -m pytest -q", &wl), None);
        assert_eq!(command_class("npm run build", &wl), None);
        assert_eq!(command_class("tsc --noEmit", &wl), None);
        // 发布动词的构建工具 → 对外
        assert_eq!(command_class("mvn deploy", &wl), Some(EXTERNAL));
        assert_eq!(command_class("npm publish", &wl), Some(EXTERNAL));
        // 实施
        assert_eq!(command_class("git add -A", &wl), Some(IMPLEMENT));
        assert_eq!(command_class("git commit -m x", &wl), Some(IMPLEMENT));
        assert_eq!(command_class("sh scripts/build.sh", &wl), Some(IMPLEMENT));
        assert_eq!(
            command_class("make all", &wl),
            Some(IMPLEMENT),
            "任务运行器跑的是仓内任意脚本"
        );
        assert_eq!(command_class("npm install", &wl), Some(IMPLEMENT));
        // 推送
        assert_eq!(command_class("git push origin HEAD", &wl), Some(PUSH));
        assert_eq!(command_class("git -C ../x push -f", &wl), Some(PUSH));
        assert_eq!(command_class("cd .. && git push", &wl), Some(PUSH));
        assert_eq!(command_class("gh pr create --fill", &wl), Some(PUSH));
        // 对外
        assert_eq!(command_class("helm upgrade bbc chart", &wl), Some(EXTERNAL));
        assert_eq!(
            command_class("kubectl set image deploy/x x=y", &wl),
            Some(EXTERNAL)
        );
        assert_eq!(command_class("docker push reg/x:1", &wl), Some(EXTERNAL));
        assert_eq!(
            command_class("curl -X POST https://x/hook -d '{}'", &wl),
            Some(EXTERNAL)
        );
        assert_eq!(
            command_class("curl https://x/api", &wl),
            None,
            "GET 不算对外"
        );
        assert_eq!(command_class("ssh box 'ls'", &wl), Some(EXTERNAL));
    }

    #[test]
    fn tools_split_by_class() {
        let wl = wl();
        assert_eq!(
            tool_class("edit_file", false, &Value::Null, &wl),
            Some(IMPLEMENT)
        );
        assert_eq!(
            tool_class("write_file", false, &Value::Null, &wl),
            Some(IMPLEMENT)
        );
        assert_eq!(tool_class("read_file", false, &Value::Null, &wl), None);
        assert_eq!(tool_class("grep_files", false, &Value::Null, &wl), None);
        assert_eq!(tool_class("memory_save", false, &Value::Null, &wl), None);
        assert_eq!(
            tool_class("project_issue_update", false, &Value::Null, &wl),
            None
        );
        assert_eq!(
            tool_class("spawn_subagents", false, &Value::Null, &wl),
            None
        );
        assert_eq!(
            tool_class("im_send", false, &Value::Null, &wl),
            Some(EXTERNAL)
        );
        assert_eq!(
            tool_class("secret_set", false, &Value::Null, &wl),
            Some(EXTERNAL)
        );
        assert_eq!(
            tool_class("mcp.corp.im_history", true, &Value::Null, &wl),
            None
        );
        assert_eq!(
            tool_class("mcp.gitlab.mr_merge", false, &Value::Null, &wl),
            Some(EXTERNAL)
        );
        assert_eq!(
            tool_class("mcp__gitlab__pipeline_run", false, &Value::Null, &wl),
            Some(EXTERNAL)
        );
        let args = serde_json::json!({ "command": "git push" });
        assert_eq!(tool_class("run_command", false, &args, &wl), Some(PUSH));
    }

    fn issue(grants: &[&str]) -> Issue {
        let mut i = Issue::new("I-003", "t", 0);
        i.grants = grants.iter().map(|s| s.to_string()).collect();
        i
    }

    #[test]
    fn grant_check_is_per_class_and_paused_blocks_all() {
        let i = issue(&["implement"]);
        assert!(check(&i, IMPLEMENT).is_ok());
        let err = check(&i, PUSH).unwrap_err();
        assert!(
            err.contains("推送")
                && err.contains("已批准：改代码")
                && err.contains("grants=[\"push\"]"),
            "{err}"
        );
        assert!(check(&issue(&[]), EXTERNAL)
            .unwrap_err()
            .contains("还没批准。"));
        let mut held = issue(&["implement", "push", "external"]);
        held.run_state = "paused".into();
        assert!(check(&held, IMPLEMENT).unwrap_err().contains("已暂停"));
        let mut hold = issue(&["implement"]);
        hold.auto_state = "hold".into();
        assert!(check(&hold, IMPLEMENT).unwrap_err().contains("hold"));
    }
}
