//! 本机插件清单（`list_plugins` 自省面的数据源）。
//!
//! agent 此前只有 MCP inventory 一条通道感知「装了什么」——纯 skill/commands/
//! 专家插件在它眼里不存在；技能目录区又只有 `name：description`，不带归属。
//! 本模块按盘上事实回答：`{dataDir}/eco/plugins/{id}/plugin-state.json`（启停 +
//! activeVersion 指针）→ 版本目录内清单（三目录名规范任一 `plugin.json`）→
//! 组件目录。**执行时现扫**：插件装/卸/升级后下一次调用即为新事实，不需要
//! 热重建通道。只读盘、零网络；只取名字不读正文（技能正文经 skill 工具按需
//! 加载）。

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::skills::SkillIndex;

/// 清单所在目录名（三种插件规范任一；先到先得，与壳 `manifest_dir` / Go
/// 校验器同口径）
const MANIFEST_DIRS: [&str; 3] = [".bbc-plugin", ".claude-plugin", ".zcode-plugin"];

/// 单个插件的盘上事实（各组件只列名字）
#[derive(Debug, Clone, PartialEq)]
pub struct PluginInfo {
    /// 插件 ID（= 目录名）
    pub id: String,
    /// 显示名：清单 `bbc.displayName` > `name` > id（与壳 `local_manifest` 同口径）
    pub display_name: String,
    /// 生效版本（activeVersion）
    pub version: String,
    /// 是否启用（`enabled`，缺省 true）。禁用插件照列——「装了但没生效」正是
    /// 模型被问「能不能 X」时需要分清的事实
    pub enabled: bool,
    /// 技能名：与 [`SkillIndex::scan`] 同解析口径（frontmatter name > 目录名），
    /// 即 skill 工具认的名字
    pub skills: Vec<String>,
    /// 命令名（commands 目录顶层 *.md：frontmatter name > 文件名；须单词）
    pub commands: Vec<String>,
    /// 专家名（agents 目录顶层 *.md）
    pub agents: Vec<String>,
    /// MCP server 名（包根 .mcp.json 优先，其次清单 mcpServers：字符串=路径 /
    /// 对象=内联；与壳 `read_plugin_mcp_doc` 同口径）
    pub mcp_servers: Vec<String>,
}

/// 扫描插件根：每个有生效版本的插件一条，按 ID 字典序。根缺失=空；单个插件
/// state 缺失/坏 JSON/无 activeVersion 跳过（写了一半的目录没有生效版本）
pub fn scan_plugins(plugins_dir: &Path) -> Vec<PluginInfo> {
    subdirs(plugins_dir)
        .into_iter()
        .filter_map(|base| {
            let id = base.file_name()?.to_string_lossy().into_owned();
            let (version, enabled) = read_state(&base)?;
            let ver_dir = base.join(&version);
            let m = read_manifest(&ver_dir);
            let dir =
                |key: &str, default: &str| ver_dir.join(component_dir(m.as_ref(), key, default));
            Some(PluginInfo {
                display_name: display_name(m.as_ref(), &id),
                skills: SkillIndex::scan(&dir("skills", "skills"))
                    .entries
                    .into_iter()
                    .map(|e| e.name)
                    .collect(),
                commands: md_names(&dir("commands", "commands"), false),
                agents: md_names(&dir("agents", "agents"), true),
                mcp_servers: mcp_server_names(&ver_dir, m.as_ref()),
                id,
                version,
                enabled,
            })
        })
        .collect()
}

/// 版本目录的清单（三目录名规范任一；缺失/坏 JSON = None）
pub fn read_manifest(ver_dir: &Path) -> Option<Value> {
    MANIFEST_DIRS
        .iter()
        .find_map(|d| read_json(&ver_dir.join(d).join("plugin.json")))
}

/// 清单声明的组件目录（包内相对路径），缺省 default。声明须为包内相对路径：
/// 含 `..`/反斜杠/绝对路径回默认（与壳 `component_dir` 同口径）
pub fn component_dir(manifest: Option<&Value>, key: &str, default: &str) -> String {
    manifest
        .and_then(|m| m.get(key))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|p| !p.is_empty() && !p.contains("..") && !p.contains('\\') && !p.starts_with('/'))
        .map(str::to_string)
        .unwrap_or_else(|| default.to_string())
}

/// plugin-state.json → (activeVersion, enabled)。缺失/坏 JSON/无生效版本 =
/// None；enabled 缺省 true（与壳 `collect_commands` / `skill_roots` 同口径）
fn read_state(base: &Path) -> Option<(String, bool)> {
    let v: Value = read_json(&base.join("plugin-state.json"))?;
    let version = v.get("activeVersion")?.as_str()?;
    if version.is_empty() {
        return None;
    }
    let enabled = v.get("enabled").and_then(Value::as_bool).unwrap_or(true);
    Some((version.to_string(), enabled))
}

fn read_json(path: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

/// 直接子目录（路径字典序；根缺失 = 空）
fn subdirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return vec![];
    };
    let mut out: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    out.sort();
    out
}

/// 非空字符串字段（trim 后）
fn non_empty(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// 显示名：清单 `bbc.displayName` > `name` > 插件 ID
fn display_name(manifest: Option<&Value>, id: &str) -> String {
    let get = |keys: &[&str]| {
        let mut v = manifest;
        for k in keys {
            v = v.and_then(|m| m.get(*k));
        }
        non_empty(v)
    };
    get(&["bbc", "displayName"])
        .or_else(|| get(&["name"]))
        .unwrap_or_else(|| id.to_string())
}

/// 顶层 *.md 的名字：frontmatter `name` > 文件名去扩展名；按文件名字典序。
/// 空/含空白跳过（命令 `/name args` 解析与专家 id 都要求单词）；strict 再拒
/// 路径分隔符与 `..`（专家名进翻译文件名）——与壳 `collect_commands` /
/// `sync_plugin_experts` 同口径，这里列出的都是壳真正装上的
fn md_names(dir: &Path, strict: bool) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return vec![];
    };
    let mut files: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "md"))
        .collect();
    files.sort();
    files
        .into_iter()
        .filter_map(|path| {
            let text = std::fs::read_to_string(&path).ok()?;
            let name = frontmatter_field(&text, "name")
                .map(str::to_string)
                .unwrap_or_else(|| {
                    path.file_name()
                        .map(|n| n.to_string_lossy().trim_end_matches(".md").to_string())
                        .unwrap_or_default()
                });
            let bad = name.is_empty()
                || name.contains(char::is_whitespace)
                || (strict && (name.contains('/') || name.contains('\\') || name.contains("..")));
            (!bad).then_some(name)
        })
        .collect()
}

/// frontmatter 标量字段（`---` 围栏内首个 `key: value` 行，值 trim；无围栏 /
/// 未闭合 = None）
fn frontmatter_field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let rest = text
        .trim_start_matches('\u{feff}')
        .trim_start()
        .strip_prefix("---")?
        .trim_start_matches('\n');
    let (fm, _) = rest.split_once("\n---")?;
    fm.lines().find_map(|line| {
        let (k, v) = line.split_once(':')?;
        (k.trim() == key).then(|| v.trim())
    })
}

/// MCP server 名（排序求确定性）。定义文档取法同壳 `read_plugin_mcp_doc`：
/// 包根 `.mcp.json` 优先；缺省回落清单 `mcpServers`（string=包内路径 → 读该
/// 文件；object=内联，包一层 `mcpServers` 归一）
fn mcp_server_names(ver_dir: &Path, manifest: Option<&Value>) -> Vec<String> {
    let doc = match std::fs::read_to_string(ver_dir.join(".mcp.json")) {
        Ok(text) => serde_json::from_str(&text).ok(),
        Err(_) => manifest.and_then(|m| match m.get("mcpServers") {
            Some(Value::String(rel)) => read_json(&ver_dir.join(rel.trim_start_matches("./"))),
            Some(obj @ Value::Object(_)) => Some(serde_json::json!({ "mcpServers": obj })),
            _ => None,
        }),
    };
    let mut names: Vec<String> = doc
        .and_then(|d| {
            d.get("mcpServers")
                .and_then(Value::as_object)
                .map(|m| m.keys().cloned().collect())
        })
        .unwrap_or_default();
    names.sort();
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// 写一个插件：版本目录内若干文件 + plugin-state.json（state=None 不写）
    fn plugin(plugins: &Path, id: &str, ver: &str, state: Option<&str>, files: &[(&str, &str)]) {
        let base = plugins.join(id);
        for (rel, text) in files {
            put(&base.join(ver).join(rel), text);
        }
        if let Some(s) = state {
            put(&base.join("plugin-state.json"), s);
        }
    }

    #[test]
    fn 扫描_各组件只列名字且口径同装配侧() {
        let tmp = tempfile::tempdir().unwrap();
        let plugins = tmp.path().join("eco/plugins");
        plugin(
            &plugins,
            "demo",
            "1.2.0",
            Some(r#"{"activeVersion":"1.2.0","enabled":true}"#),
            &[
                (
                    ".bbc-plugin/plugin.json",
                    r#"{"name":"demo","bbc":{"displayName":"发版助手"},"skills":"./my-skills","commands":"cmds"}"#,
                ),
                (
                    "my-skills/deploy/SKILL.md",
                    "---\nname: 发版部署\ndescription: d\n---\n正文",
                ),
                ("my-skills/plain/SKILL.md", "无围栏正文"),
                ("skills/ignored/SKILL.md", "---\nname: 默认目录不扫\n---\n-"),
                ("cmds/ship.md", "---\nname: ship\n---\n模板"),
                ("cmds/two words.md", "---\nname: 有 空格\n---\n-"),
                ("cmds/plain.md", "无围栏模板"),
                ("commands/ignored.md", "---\nname: ignored\n---\n-"),
                ("agents/reviewer.md", "---\nname: reviewer\n---\n-"),
                ("agents/bad.md", "---\nname: a/b\n---\n-"),
                (
                    ".mcp.json",
                    r#"{"mcpServers":{"gitlab":{"url":"https://x/mcp"},"ci":{"command":"node"}}}"#,
                ),
            ],
        );
        let got = scan_plugins(&plugins);
        assert_eq!(got.len(), 1);
        let p = &got[0];
        assert_eq!(p.id, "demo");
        assert_eq!(p.display_name, "发版助手");
        assert_eq!(p.version, "1.2.0");
        assert!(p.enabled);
        assert_eq!(p.skills, ["发版部署", "plain"]);
        assert_eq!(p.commands, ["plain", "ship"]);
        assert_eq!(p.agents, ["reviewer"]);
        assert_eq!(p.mcp_servers, ["ci", "gitlab"]);
    }

    #[test]
    fn 扫描_禁用照列_无生效版本与坏state跳过_根缺失为空() {
        let tmp = tempfile::tempdir().unwrap();
        let plugins = tmp.path().join("eco/plugins");
        let skill = [("skills/x/SKILL.md", "---\nname: 被禁用技能\n---\n-")];
        plugin(
            &plugins,
            "off",
            "1.0.0",
            Some(r#"{"activeVersion":"1.0.0","enabled":false}"#),
            &skill,
        );
        plugin(
            &plugins,
            "half",
            "1.0.0",
            Some(r#"{"enabled":true}"#),
            &skill,
        );
        plugin(&plugins, "broken", "1.0.0", Some("{not json"), &skill);
        plugin(
            &plugins,
            "default-on",
            "1.0.0",
            Some(r#"{"activeVersion":"1.0.0"}"#),
            &skill,
        );
        let got = scan_plugins(&plugins);
        let ids: Vec<&str> = got.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["default-on", "off"]);
        assert!(got[0].enabled, "enabled 缺省 true");
        assert!(!got[1].enabled, "禁用插件照列但标 disabled");
        assert_eq!(got[1].skills, ["被禁用技能"]);
        assert_eq!(got[1].display_name, "off", "无清单回退 ID");
        assert!(scan_plugins(&tmp.path().join("nope")).is_empty());
    }

    #[test]
    fn 扫描_包根mcp定义优先_清单字符串路径与内联对象() {
        let tmp = tempfile::tempdir().unwrap();
        let plugins = tmp.path().join("eco/plugins");
        plugin(
            &plugins,
            "inline",
            "1.0.0",
            Some(r#"{"activeVersion":"1.0.0"}"#),
            &[(
                ".claude-plugin/plugin.json",
                r#"{"name":"x","mcpServers":{"y":{"url":"https://y/mcp"},"x":{"command":"node"}}}"#,
            )],
        );
        plugin(
            &plugins,
            "ref",
            "1.0.0",
            Some(r#"{"activeVersion":"1.0.0"}"#),
            &[
                (
                    ".zcode-plugin/plugin.json",
                    r#"{"name":"x","mcpServers":"./.claude-plugin/mcp.json"}"#,
                ),
                (
                    ".claude-plugin/mcp.json",
                    r#"{"mcpServers":{"z":{"url":"https://z/mcp"}}}"#,
                ),
            ],
        );
        plugin(
            &plugins,
            "both",
            "1.0.0",
            Some(r#"{"activeVersion":"1.0.0"}"#),
            &[
                (
                    ".bbc-plugin/plugin.json",
                    r#"{"name":"x","mcpServers":{"from-manifest":{}}}"#,
                ),
                (".mcp.json", r#"{"mcpServers":{"from-root":{}}}"#),
            ],
        );
        let got = scan_plugins(&plugins);
        assert_eq!(got[0].id, "both");
        assert_eq!(got[0].mcp_servers, ["from-root"], "包根 .mcp.json 优先");
        assert_eq!(got[1].id, "inline");
        assert_eq!(got[1].mcp_servers, ["x", "y"]);
        assert_eq!(got[2].id, "ref");
        assert_eq!(got[2].mcp_servers, ["z"], "清单字符串=包内路径");
    }

    /// 清单声明的组件目录：声明优先，缺省约定目录；逃逸声明回默认
    #[test]
    fn 组件目录_声明优先且逃逸回默认() {
        let dir = |manifest: &str, key: &str| {
            let v = serde_json::from_str::<Value>(manifest).unwrap();
            component_dir(Some(&v), key, "skills")
        };
        assert_eq!(dir(r#"{"skills":"./my-skills"}"#, "skills"), "./my-skills");
        assert_eq!(dir(r#"{"commands":"cmds"}"#, "commands"), "cmds");
        assert_eq!(dir(r#"{"name":"x"}"#, "skills"), "skills");
        assert_eq!(dir(r#"{"skills":""}"#, "skills"), "skills");
        assert_eq!(dir(r#"{"skills":"../other"}"#, "skills"), "skills");
        assert_eq!(dir(r#"{"skills":"/abs/skills"}"#, "skills"), "skills");
        assert_eq!(dir(r#"{"skills":"a\\b"}"#, "skills"), "skills");
        assert_eq!(component_dir(None, "skills", "skills"), "skills");
        let tmp = tempfile::tempdir().unwrap();
        assert!(read_manifest(tmp.path()).is_none(), "无清单目录");
    }

    #[test]
    fn 扫描_显示名_display_name优先_其次name_最后id() {
        let tmp = tempfile::tempdir().unwrap();
        let plugins = tmp.path().join("eco/plugins");
        plugin(
            &plugins,
            "a",
            "1.0.0",
            Some(r#"{"activeVersion":"1.0.0"}"#),
            &[(
                ".bbc-plugin/plugin.json",
                r#"{"name":"a-name","bbc":{"displayName":"A 显示名"}}"#,
            )],
        );
        plugin(
            &plugins,
            "b",
            "1.0.0",
            Some(r#"{"activeVersion":"1.0.0"}"#),
            &[(
                ".bbc-plugin/plugin.json",
                r#"{"name":"b-name","bbc":{"displayName":"  "}}"#,
            )],
        );
        let got = scan_plugins(&plugins);
        assert_eq!(got[0].display_name, "A 显示名");
        assert_eq!(got[1].display_name, "b-name", "displayName 空白回退 name");
    }
}
