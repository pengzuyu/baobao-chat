//! skill_manage 工具（2026-12-27）：用户级技能的创建/更新/删除——模型沉淀
//! 可复用流程的唯一合法持久化通道。
//!
//! 背景：skill 扫描根={dataDir}/eco/skills（生态根）+ 插件版本目录，而沙箱
//! 写白名单只有会话工作区——模型经 write_file 建 skill 两条路都死（写生态根
//! 8020 硬拒；写 workspace 落盘成功却永不被扫描=死文件）。本工具直接写生态
//! 根（不经沙箱：路径由本模块拼装、name 词法校验防注入），写完**原地换共享
//! 索引**（lock + replaced_by，与 tools.reload 同构；实例与主/子 agent/组装
//! 三处共享）——即写即生效，无需壳侧配合。
//!
//! 档位：Medium/FileEdit（与 write_file 同族——ask 逐次确认、auto-edit+ 自动，
//! 2026-12-27 用户拍板「跟随变更档位」）。内容是持久化提示词（影响后续所有
//! 会话），目录区一行全靠 description——无 description 拒绝（没有摘要的技能
//! 模型不会调，等于白建）。
//!
//! 子 agent 工具面剔除（subagent.rs main_only）：沉淀由主 agent 决定，与
//! memory_save 同族。

use serde_json::json;
use std::path::Path;
use std::sync::{Arc, Mutex};

use bbrt_session::skills::{skill_roots, SkillIndex};

use super::{deny, ok_output};
use crate::registry::{RiskLevel, ToolDef};

/// 单份 SKILL.md 上限：技能是给模型读的指令文本，不是文件存储；超大基本是
/// 贴错了内容（普通技能 <20KB）
const MAX_SKILL_BYTES: usize = 256 << 10;

const CODE_TOOL_ARGS: u32 = 8002;

pub fn skill_manage_def() -> ToolDef {
    ToolDef {
        name: "skill_manage".into(),
        description: "Create/update/delete a user-level skill: a persisted SKILL.md that \
                      appears in the skills catalog for ALL future sessions. Use when the \
                      user asks to save a repeatable workflow/procedure as a skill. \
                      `content` (create/update) is the full SKILL.md text — it MUST start \
                      with a `---` frontmatter block containing a `description:` line \
                      (that one line is what the model sees in the catalog — write the \
                      trigger scenario, and keep the key trigger words within the first \
                      40 chars since the catalog truncates there; the field itself has \
                      no length cap); an optional `name:` line must equal the `name` \
                      argument. Takes effect immediately, no restart. A \
                      user-level skill shadows plugin/built-in skills with the same name"
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "op": {"type": "string", "enum": ["create", "update", "delete"],
                       "description": "create=new skill (fails if the user-level skill already exists — use update); update=replace an existing user-level skill; delete=remove it"},
                "name": {"type": "string",
                         "description": "Skill name = directory name: [a-z0-9][a-z0-9_-]*, ≤64 chars"},
                "content": {"type": "string",
                            "description": "Full SKILL.md text (required for create/update)"}
            },
            "required": ["op", "name"]
        }),
        risk: RiskLevel::Medium,
        category: bbrt_sec::gate::ActionCategory::FileEdit,
        read_only: false,
    }
}

/// name 词法（=目录名）：小写字母/数字开头，仅小写字母数字与 _ -，≤64。
/// 目录名即技能名（frontmatter 缺 name 的兜底），词法约束同时防路径注入
/// （无 / 无 .. 无反斜杠）
fn valid_skill_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    bytes
        .iter()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_' || *c == b'-')
}

/// frontmatter 轻量行级提取（与 session::skills parse_skill 同口径的子集）：
/// 返回（name, description）——只认 `---` 开头到下一个 `---` 之间的 `key: value` 行。
fn frontmatter(text: &str) -> (Option<String>, Option<String>) {
    let mut lines = text.lines();
    if lines.next().map(|l| l.trim()) != Some("---") {
        return (None, None);
    }
    let mut name = None;
    let mut description = None;
    for line in lines {
        if line.trim() == "---" {
            break;
        }
        if let Some(v) = line.strip_prefix("name:") {
            name = Some(v.trim().to_string());
        } else if let Some(v) = line.strip_prefix("description:") {
            description = Some(v.trim().to_string());
        }
    }
    (name, description)
}

/// 校验 create/update 的 content，返回（frontmatter name 声明，错误文案）
fn validate_content(content: &str) -> Result<(), String> {
    if content.len() > MAX_SKILL_BYTES {
        return Err(format!(
            "content 超限（>{}KB）：技能是指令文本不是文件存储，瘦身或拆分",
            MAX_SKILL_BYTES >> 10
        ));
    }
    let (fm_name, description) = frontmatter(content);
    if description.as_deref().unwrap_or("").is_empty() {
        return Err(
            "content 缺少 frontmatter description：技能目录区一行全靠它（模型据此决定何时加载），\
             必须在 --- 围栏内写一行 description（触发场景 + 关键词，触发词放前 40 字符——目录区只显示前 40）"
                .into(),
        );
    }
    if let Some(n) = fm_name {
        // name 一致性在调用处比对参数（这里只占位保持结构清晰）
        let _ = n;
    }
    Ok(())
}

/// 写后原地换共享索引（与 main.rs tools.reload 同构：lock + replaced_by）。
/// 目录区文本（name+description）真变时代际 +1，活跃会话下轮即见；只改正文
/// 时目录区不变（skill 工具取 live 索引已是新正文）——skills.rs replaced_by 口径。
fn rescan(shared: &Mutex<SkillIndex>, skills_dir: &Path, plugins_dir: Option<&Path>) {
    let mut idx = shared.lock().unwrap_or_else(|p| p.into_inner());
    // plugins_dir=None（单测/嵌入式）传不存在路径：skill_roots read_dir 失败
    // 静默回落只有生态根
    let none = Path::new("");
    let roots = skill_roots(skills_dir, plugins_dir.unwrap_or(none));
    *idx = idx.replaced_by(SkillIndex::scan_roots(&roots));
}

/// skill_manage 实现：op ∈ create|update|delete。写生态根 + 原地换索引。
pub(crate) fn run(
    skills: Option<&Arc<Mutex<SkillIndex>>>,
    skills_dir: Option<&Path>,
    plugins_dir: Option<&Path>,
    args: &serde_json::Value,
) -> Result<crate::builtin::ExecOutput, crate::builtin::ToolBlock> {
    let op = super::str_arg(args, "op").ok_or_else(|| {
        deny(
            CODE_TOOL_ARGS,
            "skill_manage 缺少 op 参数（create/update/delete）",
        )
    })?;
    let name = super::str_arg(args, "name")
        .ok_or_else(|| deny(CODE_TOOL_ARGS, "skill_manage 缺少 name 参数"))?;
    if !valid_skill_name(&name) {
        return Err(deny(
            CODE_TOOL_ARGS,
            "skill_manage name 非法：[a-z0-9] 开头，仅小写字母/数字/_/-，≤64 字符",
        ));
    }
    let dir = skills_dir.ok_or_else(|| {
        deny(
            CODE_TOOL_ARGS,
            "技能存储未装配（skills_dir=None）：本环境不支持 skill_manage",
        )
    })?;
    let skill_dir = dir.join(&name);
    let skill_md = skill_dir.join("SKILL.md");
    let index = skills.ok_or_else(|| {
        deny(
            CODE_TOOL_ARGS,
            "技能索引未装配（skills=None）：本环境不支持 skill_manage",
        )
    })?;

    match op.as_str() {
        "create" | "update" => {
            let content = args
                .get("content")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| deny(CODE_TOOL_ARGS, "skill_manage 缺少 content 参数"))?;
            validate_content(content).map_err(|e| deny(CODE_TOOL_ARGS, e))?;
            let (fm_name, _) = frontmatter(content);
            if let Some(n) = fm_name {
                if n != name {
                    return Err(deny(
                        CODE_TOOL_ARGS,
                        format!("frontmatter name={n:?} 与参数 name={name:?} 不一致——技能名即目录名，两者必须相同"),
                    ));
                }
            }
            let exists = skill_md.is_file();
            if op == "create" && exists {
                return Err(deny(
                    CODE_TOOL_ARGS,
                    format!("技能 {name} 已存在（{skill_md:?}）——更新请用 op=update"),
                ));
            }
            if op == "update" && !exists {
                return Err(deny(
                    CODE_TOOL_ARGS,
                    format!("技能 {name} 不存在——新建请用 op=create"),
                ));
            }
            // 遮蔽提示在重扫**前**判定：写完重扫后生态根先到先得，同名 entry
            // 的来源已是生态根，再也判不出「刚才遮蔽了谁」
            let note = {
                let idx = index.lock().unwrap_or_else(|p| p.into_inner());
                if op == "create"
                    && idx.names().contains(&name.as_str())
                    && !idx
                        .entries
                        .iter()
                        .any(|e| e.name == name && e.dir.starts_with(dir))
                {
                    "（注意：存在同名插件/内置技能，本用户级技能优先生效）".to_string()
                } else {
                    String::new()
                }
            };
            std::fs::create_dir_all(&skill_dir)
                .map_err(|e| deny(CODE_TOOL_ARGS, format!("目录创建失败: {e}")))?;
            std::fs::write(&skill_md, content)
                .map_err(|e| deny(CODE_TOOL_ARGS, format!("SKILL.md 写入失败: {e}")))?;
            rescan(index, dir, plugins_dir);
            Ok(ok_output(format!(
                "技能 {name} 已{}（即写即生效，下轮对话目录区可见）{}。路径：{}",
                if op == "create" { "创建" } else { "更新" },
                note,
                skill_md.display()
            )))
        }
        "delete" => {
            if !skill_md.is_file() {
                return Err(deny(
                    CODE_TOOL_ARGS,
                    format!("技能 {name} 不存在（{}）", skill_md.display()),
                ));
            }
            std::fs::remove_dir_all(&skill_dir)
                .map_err(|e| deny(CODE_TOOL_ARGS, format!("技能目录删除失败: {e}")))?;
            rescan(index, dir, plugins_dir);
            Ok(ok_output(format!("技能 {name} 已删除（即写即生效）")))
        }
        other => Err(deny(
            CODE_TOOL_ARGS,
            format!("skill_manage op 非法：{other:?}（create/update/delete）"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtin::{ExecOutput, ToolBlock};
    use serde_json::json;
    use std::path::PathBuf;

    const CONTENT: &str = "---\nname: deploy-steps\ndescription: 部署三步走：构建、推镜像、helm 升级\n---\n\n# 部署\n\n1. 构建\n2. 推送\n3. 升级\n";

    fn fixture(tag: &str) -> (PathBuf, PathBuf, Arc<Mutex<SkillIndex>>) {
        let base = std::env::temp_dir()
            .join(format!("bbc-skill-mgmt-{}", std::process::id()))
            .join(tag);
        let _ = std::fs::remove_dir_all(&base);
        let skills_dir = base.join("eco/skills");
        let plugins_dir = base.join("eco/plugins");
        std::fs::create_dir_all(&skills_dir).unwrap();
        let idx = Arc::new(Mutex::new(SkillIndex::scan_roots(&skill_roots(
            &skills_dir,
            &plugins_dir,
        ))));
        (skills_dir, plugins_dir, idx)
    }

    fn call(
        idx: &Arc<Mutex<SkillIndex>>,
        skills_dir: &Path,
        plugins_dir: &Path,
        body: serde_json::Value,
    ) -> Result<ExecOutput, ToolBlock> {
        run(Some(idx), Some(&skills_dir), Some(&plugins_dir), &body)
    }

    #[test]
    fn create_writes_file_and_index_picks_it_up() {
        let (skills_dir, plugins_dir, idx) = fixture("create");
        let out = call(
            &idx,
            &skills_dir,
            &plugins_dir,
            json!({"op":"create","name":"deploy-steps","content":CONTENT}),
        )
        .unwrap();
        assert!(out.exit_code.is_none(), "{}", out.summary);
        let on_disk = std::fs::read_to_string(skills_dir.join("deploy-steps/SKILL.md")).unwrap();
        assert_eq!(on_disk, CONTENT);
        assert!(
            idx.lock().unwrap().render_entry("deploy-steps").is_some(),
            "写后索引应即时可见"
        );
        let gen = idx.lock().unwrap().generation;
        assert!(gen > 0, "目录区应有代际推进");
    }

    #[test]
    fn create_existing_fails_update_missing_fails() {
        let (skills_dir, plugins_dir, idx) = fixture("create-update");
        let ok = json!({"op":"create","name":"deploy-steps","content":CONTENT});
        call(&idx, &skills_dir, &plugins_dir, ok.clone()).unwrap();
        let err = call(&idx, &skills_dir, &plugins_dir, ok).unwrap_err();
        assert!(err.message.contains("已存在"), "{}", err.message);
        // content 的 frontmatter name 与参数一致，纯测「update 不存在」路径
        let nope =
            json!({"op":"update","name":"nope","content":CONTENT.replace("deploy-steps", "nope")});
        let err2 = call(&idx, &skills_dir, &plugins_dir, nope).unwrap_err();
        assert!(err2.message.contains("不存在"), "{}", err2.message);
    }

    #[test]
    fn update_replaces_body_and_index_refreshes() {
        let (skills_dir, plugins_dir, idx) = fixture("update");
        call(
            &idx,
            &skills_dir,
            &plugins_dir,
            json!({"op":"create","name":"deploy-steps","content":CONTENT}),
        )
        .unwrap();
        let v2 = CONTENT.replace("1. 构建", "1. 构建（改）");
        call(
            &idx,
            &skills_dir,
            &plugins_dir,
            json!({"op":"update","name":"deploy-steps","content":v2}),
        )
        .unwrap();
        assert!(idx
            .lock()
            .unwrap()
            .render_entry("deploy-steps")
            .unwrap()
            .contains("（改）"));
    }

    #[test]
    fn delete_removes_dir_and_index_entry() {
        let (skills_dir, plugins_dir, idx) = fixture("delete");
        call(
            &idx,
            &skills_dir,
            &plugins_dir,
            json!({"op":"create","name":"deploy-steps","content":CONTENT}),
        )
        .unwrap();
        call(
            &idx,
            &skills_dir,
            &plugins_dir,
            json!({"op":"delete","name":"deploy-steps"}),
        )
        .unwrap();
        assert!(!skills_dir.join("deploy-steps").exists());
        assert!(idx.lock().unwrap().render_entry("deploy-steps").is_none());
        let err = call(
            &idx,
            &skills_dir,
            &plugins_dir,
            json!({"op":"delete","name":"deploy-steps"}),
        )
        .unwrap_err();
        assert!(err.message.contains("不存在"));
    }

    #[test]
    fn invalid_inputs_are_rejected() {
        let (skills_dir, plugins_dir, idx) = fixture("invalid");
        // name 词法（空串走「缺少参数」分支，同样拒绝——不在本断言内）
        for bad in ["Bad", "a/b", "..", "a b"] {
            let err = call(
                &idx,
                &skills_dir,
                &plugins_dir,
                json!({"op":"create","name":bad,"content":CONTENT}),
            )
            .unwrap_err();
            assert!(err.message.contains("name 非法"), "{bad}: {}", err.message);
        }
        // content 缺 description
        let no_desc = "---\nname: x\n---\nbody";
        let err = call(
            &idx,
            &skills_dir,
            &plugins_dir,
            json!({"op":"create","name":"x","content":no_desc}),
        )
        .unwrap_err();
        assert!(err.message.contains("description"), "{}", err.message);
        // frontmatter name 与参数不一致
        let err = call(
            &idx,
            &skills_dir,
            &plugins_dir,
            json!({"op":"create","name":"alpha","content":CONTENT}),
        )
        .unwrap_err();
        assert!(err.message.contains("不一致"), "{}", err.message);
        // op 非法
        let err = call(
            &idx,
            &skills_dir,
            &plugins_dir,
            json!({"op":"list","name":"x"}),
        )
        .unwrap_err();
        assert!(err.message.contains("op 非法"), "{}", err.message);
    }

    #[test]
    fn create_notes_plugin_shadowing() {
        let (skills_dir, plugins_dir, idx) = fixture("shadow");
        // 预置一个「插件」：eco/plugins/p/1.0.0/skills/deploy-steps/SKILL.md + state
        let pver = plugins_dir.join("p/1.0.0");
        std::fs::create_dir_all(pver.join("skills/deploy-steps")).unwrap();
        std::fs::write(pver.join("skills/deploy-steps/SKILL.md"), CONTENT).unwrap();
        std::fs::write(
            plugins_dir.join("p/plugin-state.json"),
            r#"{"activeVersion":"1.0.0","enabled":true}"#,
        )
        .unwrap();
        // 索引先含插件技能
        *idx.lock().unwrap() = SkillIndex::scan_roots(&skill_roots(&skills_dir, &plugins_dir));
        assert!(idx.lock().unwrap().render_entry("deploy-steps").is_some());
        // 用户级 create 同名 → 成功且带遮蔽提示
        let out = call(
            &idx,
            &skills_dir,
            &plugins_dir,
            json!({"op":"create","name":"deploy-steps","content":CONTENT}),
        )
        .unwrap();
        assert!(out.summary.contains("同名插件/内置技能"), "{}", out.summary);
        let bound = idx.lock().unwrap();
        let e = bound
            .entries
            .iter()
            .find(|e| e.name == "deploy-steps")
            .unwrap();
        assert!(
            e.dir.starts_with(&skills_dir),
            "生态根优先，应切到用户版：{:?}",
            e.dir
        );
    }
}
