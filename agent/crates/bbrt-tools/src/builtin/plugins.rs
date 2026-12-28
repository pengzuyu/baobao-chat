//! list_plugins 工具（D22/D26 自省面收口）：agent 感知"自己装了什么"的唯一通道。
//!
//! 背景：MCP 工具以 `mcp.{server}.{tool}` 进模型 tools 数组，但 server 从哪来
//! （哪个插件/什么版本/启停与连接态）模型无从得知；纯 skill/commands/专家插件
//! 更是没有任何通道可见。本工具合并两条数据源回答，按插件 ID 对齐：
//! - 盘上事实：插件根执行时现扫（`bbrt_session::plugins::scan_plugins`）——启停/
//!   版本/各组件名字，装/卸/升级后下一次调用即为新事实；
//! - `McpClient::inventory()`（纯内存快照，零网络）——连接态与来源。
//!
//! 盘上没有的插件（插件根未装配/目录被手删）按 inventory 的来源元数据合成条目。
//! 同名遮蔽如实标注：技能先到先得（生态根 > 插件，`SkillIndex::scan_roots`）、
//! 命令先到先得（插件 ID 序，壳 `collect_commands`）——列出的名字未必是调用时
//! 生效的那个。只读 Low/ReadOnly：全档自动放行。

use std::path::Path;
use std::sync::{Arc, Mutex};

use serde_json::json;

use crate::registry::{RiskLevel, ToolDef};
use bbrt_mcp::McpServerInfo;
use bbrt_session::PluginInfo;

/// 禁用插件的状态标注（其技能/命令/专家/MCP 均不生效）
const DISABLED: &str = "disabled — none of its components are in effect";

pub fn list_plugins_def() -> ToolDef {
    ToolDef {
        name: "list_plugins".into(),
        description: "List installed plugins with their components (skills, commands and agents \
                      by name, plus MCP servers with transport and connection status) and \
                      standalone MCP servers with their source (corp gateway / local host / \
                      personal config). Scans the local plugin directory at call time, so it \
                      reflects the latest install, upgrade or uninstall. Use when the user asks \
                      what plugins, extensions, skills or MCP servers you have, or before \
                      claiming a capability might be missing. MCP tools appear as \
                      mcp__{server}__{tool} in your tools list; load a skill by name with the \
                      skill tool; commands are typed by the user as /name"
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {}
        }),
        risk: RiskLevel::Low,
        category: bbrt_sec::gate::ActionCategory::ReadOnly,
        read_only: true,
    }
}

/// 执行：盘上扫描 + inventory 快照 → 紧凑文本清单。两条通道都未装配（单测/
/// 嵌入式）降级不阻断；只装配其一则按已有的那条回答。
pub(crate) fn list_plugins(
    mcp: Option<&Arc<bbrt_mcp::McpClient>>,
    skills: Option<&Arc<Mutex<bbrt_session::SkillIndex>>>,
    plugins_dir: Option<&Path>,
    _args: &serde_json::Value,
) -> Result<crate::builtin::ExecOutput, crate::builtin::ToolBlock> {
    if mcp.is_none() && plugins_dir.is_none() {
        return Ok(done(
            "MCP not assembled (embedded mode); no plugins or MCP servers",
            Some(1),
        ));
    }
    let inventory: Vec<McpServerInfo> = mcp.map(|m| m.inventory()).unwrap_or_default();
    let mut plugins: Vec<PluginInfo> = plugins_dir
        .map(bbrt_session::plugins::scan_plugins)
        .unwrap_or_default();
    // inventory 里有、盘上没有的插件：按来源元数据合成条目（只有 MCP 一项）
    for s in &inventory {
        let (Some(meta), Some(pid)) = (&s.meta, plugin_id(s)) else {
            continue;
        };
        if plugins.iter().any(|p| p.id == pid) {
            continue;
        }
        plugins.push(PluginInfo {
            id: pid.to_string(),
            display_name: meta
                .plugin_name
                .as_deref()
                .filter(|n| !n.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| pid.to_string()),
            version: meta.version.clone().unwrap_or_default(),
            enabled: true,
            skills: vec![],
            commands: vec![],
            agents: vec![],
            mcp_servers: vec![],
        });
    }
    plugins.sort_by(|a, b| a.id.cmp(&b.id));
    let standalone: Vec<&McpServerInfo> = inventory
        .iter()
        .filter(|s| plugin_id(s).is_none())
        .collect();
    if plugins.is_empty() && standalone.is_empty() {
        return Ok(done(
            "No plugins or MCP servers installed (only built-in tools are available).",
            None,
        ));
    }
    // live 技能索引=装配期多根合并后的胜者表：同名遮蔽以它为准（clone 后即释放锁）
    let live = match (skills, plugins_dir) {
        (Some(idx), Some(root)) => Some((
            idx.lock()
                .unwrap_or_else(|p| p.into_inner())
                .entries
                .clone(),
            root,
        )),
        _ => None,
    };
    Ok(done(
        render(
            &plugins,
            &standalone,
            &inventory,
            mcp.is_some(),
            live.as_ref()
                .map(|(entries, root)| (entries.as_slice(), *root)),
        ),
        None,
    ))
}

fn done(summary: impl Into<String>, exit_code: Option<i32>) -> crate::builtin::ExecOutput {
    crate::builtin::ExecOutput {
        summary: summary.into(),
        truncated: false,
        exit_code,
        duration_ms: 0,
    }
}

/// server 归属的插件 ID（来源元数据；非插件 server = None）
fn plugin_id(s: &McpServerInfo) -> Option<&str> {
    s.meta
        .as_ref()?
        .plugin_id
        .as_deref()
        .filter(|p| !p.is_empty())
}

/// 非 MCP 组件全空的插件行（标题之外无子行时给一行说明，免得像输出被截断）
const NO_COMPONENTS: &str = "  (no skills, commands, agents or MCP servers found on disk)";

/// 标题行：`id (显示名) v版本 [状态]`——显示名与 ID 相同/版本为空则不重复
fn header(p: &PluginInfo) -> String {
    let mut s = p.id.clone();
    if p.display_name != p.id {
        s.push_str(&format!(" ({})", p.display_name));
    }
    if !p.version.is_empty() {
        s.push_str(&format!(" v{}", p.version));
    }
    s
}

/// 技能归属（遮蔽标注用）：插件根下=插件 ID，否则=生态技能
fn skill_owner(dir: &Path, plugins_dir: &Path) -> String {
    match dir
        .strip_prefix(plugins_dir)
        .ok()
        .and_then(|rest| rest.components().next())
    {
        Some(c) => format!("plugin {}", c.as_os_str().to_string_lossy()),
        None => "eco skill".into(),
    }
}

/// 清单文本。`live`=（live 技能条目, 插件根），None 时不判技能遮蔽
fn render(
    plugins: &[PluginInfo],
    standalone: &[&McpServerInfo],
    inventory: &[McpServerInfo],
    mcp_ready: bool,
    live: Option<(&[bbrt_session::SkillEntry], &Path)>,
) -> String {
    let mut lines = vec![format!("Plugins: {}", plugins.len())];
    let mut cmd_owner: Vec<(String, String)> = vec![]; // 命令名 → 先到的插件 ID
    for p in plugins {
        lines.push(format!(
            "- {} [{}]",
            header(p),
            if p.enabled { "enabled" } else { DISABLED }
        ));
        let mut has_component = false;

        if !p.skills.is_empty() {
            has_component = true;
            let names: Vec<String> = p
                .skills
                .iter()
                .map(|n| {
                    let shadower = live.and_then(|(entries, root)| {
                        if !p.enabled {
                            return None;
                        }
                        let winner = entries.iter().find(|e| &e.name == n)?;
                        (!winner.dir.starts_with(root.join(&p.id)))
                            .then(|| skill_owner(&winner.dir, root))
                    });
                    match shadower {
                        Some(o) => format!("{n} (shadowed by {o})"),
                        None => n.clone(),
                    }
                })
                .collect();
            lines.push(format!("  skills: {}", names.join(", ")));
        }

        if !p.commands.is_empty() {
            has_component = true;
            let mut names = vec![];
            for n in &p.commands {
                let mark = if p.enabled {
                    match cmd_owner.iter().find(|(k, _)| k == n) {
                        Some((_, owner)) => Some(format!("shadowed by plugin {owner}")),
                        None => {
                            cmd_owner.push((n.clone(), p.id.clone()));
                            None
                        }
                    }
                } else {
                    None
                };
                names.push(match mark {
                    Some(m) => format!("/{n} ({m})"),
                    None => format!("/{n}"),
                });
            }
            lines.push(format!("  commands: {}", names.join(", ")));
        }

        if !p.agents.is_empty() {
            has_component = true;
            lines.push(format!("  agents: {}", p.agents.join(", ")));
        }

        let mine: Vec<&McpServerInfo> = inventory
            .iter()
            .filter(|s| plugin_id(s) == Some(p.id.as_str()))
            .collect();
        let unloaded: Vec<&String> = p
            .mcp_servers
            .iter()
            .filter(|n| !mine.iter().any(|s| &s.name == *n))
            .collect();
        if !mine.is_empty() || !unloaded.is_empty() {
            has_component = true;
            let mut parts: Vec<String> = mine
                .iter()
                .map(|s| {
                    let state = if s.connected {
                        "connected".to_string()
                    } else {
                        match &s.last_error {
                            Some(e) => format!("disconnected — {e}"),
                            None => "disconnected".to_string(),
                        }
                    };
                    format!("{} ({}, {state})", s.name, s.transport)
                })
                .collect();
            parts.extend(unloaded.into_iter().map(|n| {
                let taken = inventory.iter().any(|s| &s.name == n);
                let note = if !mcp_ready {
                    "MCP not assembled; connection status unavailable"
                } else if taken {
                    "declared; this server name is already taken by another server, so it was skipped"
                } else {
                    "declared, not loaded"
                };
                format!("{n} ({note})")
            }));
            lines.push(format!("  mcp: {}", parts.join(", ")));
        }

        if !has_component {
            lines.push(NO_COMPONENTS.to_string());
        }
    }

    if !standalone.is_empty() {
        lines.push(format!(
            "Standalone MCP servers (not from a plugin): {}",
            standalone.len()
        ));
        for s in standalone {
            let origin = match &s.meta {
                Some(m) => m.source.clone(),
                None => "unknown (env boot)".into(),
            };
            lines.push(format!(
                "- {} [{}] {} {}",
                s.name,
                origin,
                s.transport,
                if s.connected {
                    "connected".to_string()
                } else {
                    match &s.last_error {
                        Some(e) => format!("disconnected — {e}"),
                        None => "disconnected".to_string(),
                    }
                }
            ));
        }
    }

    let mut tips = vec![];
    if !inventory.is_empty() {
        tips.push("MCP tools are named mcp__{server}__{tool} in your tools list");
    }
    if plugins.iter().any(|p| !p.skills.is_empty()) {
        tips.push("load a skill by name with the skill tool");
    }
    if plugins.iter().any(|p| !p.commands.is_empty()) {
        tips.push("commands are typed by the user as /name");
    }
    if !tips.is_empty() {
        lines.push(format!("{}.", tips.join("; ")));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use bbrt_mcp::{McpServerConfig, ServerMeta, TransportConfig};
    use bbrt_session::plugins::scan_plugins;
    use bbrt_session::SkillIndex;

    fn put(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn plugin(root: &Path, id: &str, ver: &str, state: &str, files: &[(&str, &str)]) {
        let base = root.join(id);
        for (rel, text) in files {
            put(&base.join(ver).join(rel), text);
        }
        put(&base.join("plugin-state.json"), state);
    }

    /// 喂给 McpClient 的配置（stdio 指向不存在的命令：reconfigure 不连接，零网络）
    fn cfg(name: &str, meta: Option<ServerMeta>) -> McpServerConfig {
        McpServerConfig {
            name: name.into(),
            transport: TransportConfig::Stdio {
                command: format!("{name}-not-a-real-binary"),
                args: vec![],
                env: vec![],
            },
            audience: None,
            meta,
        }
    }

    /// inventory 条目（render 的直接输入；连接态给定——McpClient 无测试注入点）
    fn info(name: &str, connected: bool, meta: Option<ServerMeta>) -> McpServerInfo {
        McpServerInfo {
            name: name.into(),
            transport: "http".into(),
            connected,
            last_error: None,
            meta,
        }
    }

    fn meta(source: &str, pid: Option<&str>) -> Option<ServerMeta> {
        Some(ServerMeta {
            source: source.into(),
            plugin_id: pid.map(str::to_string),
            plugin_name: None,
            version: None,
        })
    }

    /// 未装配降级：Ok + exit_code=1（非阻断），文案可引导
    #[test]
    fn 未装配_降级不阻断() {
        let out = list_plugins(None, None, None, &serde_json::json!({})).unwrap();
        assert_eq!(out.exit_code, Some(1));
        assert!(out.summary.contains("MCP not assembled"));
    }

    /// 空清单：Ok 正常返回（exit_code=None），文案明确"仅内建"
    #[test]
    fn 空清单_明确无插件() {
        let (client, _) =
            bbrt_mcp::McpClient::connect(&[], bbrt_mcp::no_token(), std::sync::Arc::new(Vec::new));
        let tmp = tempfile::tempdir().unwrap();
        let out = list_plugins(
            Some(&Arc::new(client)),
            None,
            Some(&tmp.path().join("plugins")),
            &serde_json::json!({}),
        )
        .unwrap();
        assert_eq!(out.exit_code, None);
        assert!(out.summary.contains("No plugins or MCP servers"));
    }

    /// 只装配 MCP（插件根 None）：插件来源的 server 按来源元数据合成插件条目，
    /// 显示名/版本取自 meta；连接态与尾行命名提示保留
    #[test]
    fn 仅有mcp_按来源元数据合成插件条目() {
        let meta = ServerMeta {
            source: "plugin".into(),
            plugin_id: Some("deploy-helper".into()),
            plugin_name: Some("发版流程助手".into()),
            version: Some("1.2.0".into()),
        };
        let (client, _) =
            bbrt_mcp::McpClient::connect(&[], bbrt_mcp::no_token(), std::sync::Arc::new(Vec::new));
        client.reconfigure(vec![cfg("gitlab", Some(meta))]);
        let out =
            list_plugins(Some(&Arc::new(client)), None, None, &serde_json::json!({})).unwrap();
        assert_eq!(
            out.summary,
            [
                "Plugins: 1",
                "- deploy-helper (发版流程助手) v1.2.0 [enabled]",
                "  mcp: gitlab (stdio, disconnected)",
                "MCP tools are named mcp__{server}__{tool} in your tools list.",
            ]
            .join("\n")
        );
    }

    /// 合并：盘上组件名字 + inventory 连接态按插件 ID 对齐；非插件 server 单列
    /// 并保留来源；同名技能/命令标注遮蔽方（技能以 live 索引胜者为准、命令以
    /// 插件 ID 序先到先得）；禁用插件照列但不参与遮蔽判定
    #[test]
    fn 合并_组件名与连接态对齐_同名遮蔽标注() {
        let tmp = tempfile::tempdir().unwrap();
        let eco = tmp.path().join("eco");
        let plugins = eco.join("plugins");
        put(
            &eco.join("skills/shared/SKILL.md"),
            "---\nname: shared\n---\n-",
        );
        plugin(
            &plugins,
            "deploy",
            "1.2.0",
            r#"{"activeVersion":"1.2.0","enabled":true}"#,
            &[
                (
                    ".bbc-plugin/plugin.json",
                    r#"{"name":"deploy","bbc":{"displayName":"发版助手"}}"#,
                ),
                ("skills/deploy/SKILL.md", "---\nname: 发版部署\n---\n-"),
                ("skills/shared/SKILL.md", "---\nname: shared\n---\n-"),
                ("commands/ship.md", "---\nname: ship\n---\n-"),
                ("commands/dup.md", "---\nname: dup\n---\n-"),
                ("agents/reviewer.md", "---\nname: reviewer\n---\n-"),
                (".mcp.json", r#"{"mcpServers":{"gitlab":{}}}"#),
            ],
        );
        plugin(
            &plugins,
            "extra",
            "0.1.0",
            r#"{"activeVersion":"0.1.0","enabled":true}"#,
            &[
                ("skills/x/SKILL.md", "---\nname: extra-only\n---\n-"),
                ("commands/dup.md", "---\nname: dup\n---\n-"),
            ],
        );
        plugin(
            &plugins,
            "off",
            "0.2.0",
            r#"{"activeVersion":"0.2.0","enabled":false}"#,
            &[("commands/off.md", "---\nname: off-cmd\n---\n-")],
        );
        let live = SkillIndex::scan_roots(&[
            eco.join("skills"),
            plugins.join("deploy/1.2.0/skills"),
            plugins.join("extra/0.1.0/skills"),
        ]);
        let scanned = scan_plugins(&plugins);
        let inventory = vec![
            info("gitlab", false, meta("plugin", Some("deploy"))),
            info("corp-gw", true, meta("corp", None)),
            info("personal", false, None),
        ];
        let standalone: Vec<&McpServerInfo> = inventory
            .iter()
            .filter(|s| plugin_id(s).is_none())
            .collect();
        let text = render(
            &scanned,
            &standalone,
            &inventory,
            true,
            Some((live.entries.as_slice(), plugins.as_path())),
        );
        assert_eq!(
            text,
            [
                "Plugins: 3",
                "- deploy (发版助手) v1.2.0 [enabled]",
                "  skills: 发版部署, shared (shadowed by eco skill)",
                "  commands: /dup, /ship",
                "  agents: reviewer",
                "  mcp: gitlab (http, disconnected)",
                "- extra v0.1.0 [enabled]",
                "  skills: extra-only",
                "  commands: /dup (shadowed by plugin deploy)",
                "- off v0.2.0 [disabled — none of its components are in effect]",
                "  commands: /off-cmd",
                "Standalone MCP servers (not from a plugin): 2",
                "- corp-gw [corp] http connected",
                "- personal [unknown (env boot)] http disconnected",
                "MCP tools are named mcp__{server}__{tool} in your tools list; load a skill by \
                 name with the skill tool; commands are typed by the user as /name.",
            ]
            .join("\n")
        );
    }

    /// 声明了却不在 inventory 的 MCP server 如实标注（同名被占 / 未加载）；
    /// MCP 未装配时连接态写明不可用而非误报未加载；零组件插件给说明行
    #[test]
    fn 声明未加载的mcp与零组件插件() {
        let tmp = tempfile::tempdir().unwrap();
        let plugins = tmp.path().join("plugins");
        let on = r#"{"activeVersion":"1.0.0","enabled":true}"#;
        plugin(
            &plugins,
            "a",
            "1.0.0",
            on,
            &[(
                ".mcp.json",
                r#"{"mcpServers":{"shared-name":{},"pending":{}}}"#,
            )],
        );
        plugin(
            &plugins,
            "b",
            "1.0.0",
            on,
            &[(".mcp.json", r#"{"mcpServers":{"shared-name":{}}}"#)],
        );
        plugin(&plugins, "c", "1.0.0", on, &[]);
        let (client, _) =
            bbrt_mcp::McpClient::connect(&[], bbrt_mcp::no_token(), std::sync::Arc::new(Vec::new));
        client.reconfigure(vec![cfg("shared-name", meta("personal", None))]);
        let out = list_plugins(
            Some(&Arc::new(client)),
            None,
            Some(&plugins),
            &serde_json::json!({}),
        )
        .unwrap();
        let lines: Vec<&str> = out.summary.lines().collect();
        assert_eq!(lines[0], "Plugins: 3");
        assert_eq!(lines[1], "- a v1.0.0 [enabled]");
        assert!(lines[2].starts_with("  mcp: pending (declared, not loaded), shared-name ("));
        assert!(
            lines[2].contains("already taken by another server"),
            "{}",
            lines[2]
        );
        assert_eq!(lines[3], "- b v1.0.0 [enabled]");
        assert!(lines[4].contains("shared-name (declared; this server name is already taken"));
        assert_eq!(lines[5], "- c v1.0.0 [enabled]");
        assert_eq!(lines[6], NO_COMPONENTS);
        assert!(out
            .summary
            .contains("- shared-name [personal] stdio disconnected"));

        // MCP 未装配：连接态写明不可用，不误报「未加载」
        let out = list_plugins(None, None, Some(&plugins), &serde_json::json!({})).unwrap();
        assert_eq!(out.exit_code, None);
        assert!(out
            .summary
            .contains("pending (MCP not assembled; connection status unavailable)"));
        assert!(!out.summary.contains("not loaded"), "{}", out.summary);
        assert!(
            !out.summary.contains("mcp__{server}__{tool}"),
            "无 MCP 不提示命名规则"
        );
    }

    /// 技能遮蔽：后到插件被先到插件遮蔽时标注插件 ID；只装配插件根（无 MCP）
    /// 照常回答
    #[test]
    fn 技能遮蔽_标注先到的插件() {
        let tmp = tempfile::tempdir().unwrap();
        let plugins = tmp.path().join("plugins");
        let skill = [("skills/common/SKILL.md", "---\nname: common\n---\n-")];
        plugin(
            &plugins,
            "first",
            "1.0.0",
            r#"{"activeVersion":"1.0.0"}"#,
            &skill,
        );
        plugin(
            &plugins,
            "second",
            "1.0.0",
            r#"{"activeVersion":"1.0.0"}"#,
            &skill,
        );
        let live = SkillIndex::scan_roots(&[
            plugins.join("first/1.0.0/skills"),
            plugins.join("second/1.0.0/skills"),
        ]);
        let out = list_plugins(
            None,
            Some(&Arc::new(Mutex::new(live))),
            Some(&plugins),
            &serde_json::json!({}),
        )
        .unwrap();
        assert_eq!(
            out.summary,
            [
                "Plugins: 2",
                "- first v1.0.0 [enabled]",
                "  skills: common",
                "- second v1.0.0 [enabled]",
                "  skills: common (shadowed by plugin first)",
                "load a skill by name with the skill tool.",
            ]
            .join("\n")
        );
    }

    /// 工具定义：只读低危，注册名 list_plugins
    #[test]
    fn 定义_只读低危() {
        let def = list_plugins_def();
        assert_eq!(def.name, "list_plugins");
        assert_eq!(def.risk, RiskLevel::Low);
        assert_eq!(def.category, bbrt_sec::gate::ActionCategory::ReadOnly);
    }
}
