//! 技能加载器（10 篇 §3.3/§4.5 衔接）。
//!
//! 宿主安装/更新/卸载技能包后发 `tools.reload{reason: skill}`，Runtime 扫描
//! `{dataDir}/eco/skills/*/SKILL.md` 载 frontmatter 元数据（name/triggers/
//! allowedTools/risk）进技能索引；正文按 08 篇 §4.3 预算命中注入——
//! 用户消息含 trigger 关键词的技能正文进组装 skills 区块（context 预算
//! 5% 截断兜底）。
//!
//! v0.1 边界：allowedTools 仅随正文提示模型（工具面收紧待 pick_tools
//! 接线，10 篇 §4.6）；frontmatter 行级解析（键值/列表），不引 yaml 依赖。

use std::path::{Path, PathBuf};

/// 单条技能（SKILL.md = frontmatter 元数据 + 正文指令）
#[derive(Debug, Clone, PartialEq)]
pub struct SkillEntry {
    /// 技能名（frontmatter name；缺省取目录名）
    pub name: String,
    /// 触发关键词（用户消息包含即命中；大小写不敏感）
    pub triggers: Vec<String>,
    /// 一句话描述（frontmatter description；Claude 格式插件技能常见——
    /// 进技能索引区供模型知晓存在，D22 §2.1）
    pub description: String,
    /// 允许工具（allowedTools；v0.1 随正文提示模型）
    pub allowed_tools: Vec<String>,
    /// low | medium | high（缺省 low）
    pub risk: String,
    /// 正文指令（frontmatter 围栏之后全部）
    pub body: String,
    /// 来源目录（诊断/审计）
    pub dir: PathBuf,
}

/// 技能索引（bin 装配持有 `Arc<Mutex<SkillIndex>>`；tools.reload 重扫替换）
#[derive(Debug, Clone, Default)]
pub struct SkillIndex {
    /// 按目录名字典序（扫描确定性；命中顺序稳定）
    pub entries: Vec<SkillEntry>,
    /// 内容代际：tools.reload 重扫后目录文本真变才 +1（`replaced_by`）。会话级
    /// 目录快照（loop_runner skills_snapshot）据此判断是否重渲染——升级插件后
    /// 老会话能看到新增/删除的技能，而无关的 reload（纯 MCP 配置改动、个人
    /// server 增删）不打掉活跃会话的缓存前缀
    pub generation: u64,
}

/// 单轮最多注入技能数（防撑爆 skills 预算；10 篇 §4.6"按需注入"）
const MAX_INJECT: usize = 3;

/// 技能目录区上限（全量技能一行一条；D22 §2.1）。此前 12——装了几个插件后
/// 第 13 条起对模型不可见，新增技能恰好排在后面等于白加；目录行进稳定前缀
/// 走缓存，放宽成本可控，超出部分落一行溢出提示
const MAX_INDEX_LINES: usize = 50;

/// 索引区 description 截断（字符）
const INDEX_DESC_MAX: usize = 40;

impl SkillIndex {
    /// 扫描 `eco/skills/*/SKILL.md`（目录缺失/子目录无 SKILL.md 静默跳过；
    /// 单份解析失败不阻塞其余——降级语义同生态工具装载）
    pub fn scan(eco_dir: &Path) -> Self {
        let mut dirs: Vec<PathBuf> = match std::fs::read_dir(eco_dir) {
            Ok(rd) => rd
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect(),
            Err(_) => return Self::default(),
        };
        dirs.sort(); // 确定性：命中顺序稳定可测
        let entries = dirs
            .iter()
            .filter_map(|dir| {
                let text = std::fs::read_to_string(dir.join("SKILL.md")).ok()?;
                Some(parse_skill(dir, &text))
            })
            .collect();
        Self {
            entries,
            generation: 0,
        }
    }

    /// 多根扫描合并（D22 §5.3/L3：生态技能根 + 各启用插件的版本目录 skills 根）。
    /// 根顺序即优先级：**同名技能先到先得**（生态技能优先，插件技能重名跳过——
    /// 防触发词互相踩）；根缺失静默空。
    pub fn scan_roots(roots: &[PathBuf]) -> Self {
        let mut merged = Self::default();
        let mut seen: Vec<String> = vec![];
        for root in roots {
            for e in Self::scan(root).entries {
                if seen.contains(&e.name) {
                    continue;
                }
                seen.push(e.name.clone());
                merged.entries.push(e);
            }
        }
        merged
    }

    /// tools.reload 的替换口径：以 `next` 为新索引，**目录文本**（会话快照所
    /// 见）变了才代际 +1。只看目录文本不看 entries——正文改了但 name/description
    /// 没变时目录无需重渲染（`skill` 工具按 live 索引取的已是新正文），版本
    /// 目录路径变化（1.0.0→1.1.0）同理
    pub fn replaced_by(&self, mut next: SkillIndex) -> SkillIndex {
        next.generation = if next.render_catalog() == self.render_catalog() {
            self.generation
        } else {
            self.generation + 1
        };
        next
    }

    /// 技能目录区文本（D33 §3.1：全量技能一行一条 `name：description`，引导
    /// 模型显式调用 `skill` 工具加载——隐式触发词注入退役；空索引=空串。
    /// **无 description 只列名**——不取 body 开头当描述（未加载不漏正文）。
    /// 超 `MAX_INDEX_LINES` 的部分落一行溢出提示（skill 工具未命中时回全量名单）
    pub fn render_catalog(&self) -> String {
        let total = self.entries.len();
        let mut lines: Vec<String> = self
            .entries
            .iter()
            .take(MAX_INDEX_LINES)
            .map(|e| {
                if e.description.is_empty() {
                    format!("- {}", e.name)
                } else {
                    let desc: String = e.description.chars().take(INDEX_DESC_MAX).collect();
                    format!("- {}: {}", e.name, desc)
                }
            })
            .collect();
        if total > MAX_INDEX_LINES {
            lines.push(format!(
                "- … and {} more (call the skill tool with any name to get the full list)",
                total - MAX_INDEX_LINES
            ));
        }
        if lines.is_empty() {
            String::new()
        } else {
            format!(
                "(Available skills catalog; call the skill tool to load a skill's full spec)\n{}",
                lines.join("\n")
            )
        }
    }

    /// 【退役 2026-11-17 D33】技能加载改显式 `skill` 工具调用——本组隐式注入
    /// 三件（match_for/render/render_index）不再进组装路径，保留供既有测试。
    /// 技能索引区文本（未命中技能一行一条：`name：description`——让模型知道
    /// 存在、提及名字即可触发；空索引/全命中=空串。matched 中的技能已注入
    /// 正文不出现在索引，避免重复。**无 description 只列名**——不取 body
    /// 开头当描述（保持"未命中不漏正文"的严格语义，正文只在命中注入）
    pub fn render_index(&self, matched: &[&SkillEntry]) -> String {
        let matched_names: Vec<&str> = matched.iter().map(|e| e.name.as_str()).collect();
        let lines: Vec<String> = self
            .entries
            .iter()
            .filter(|e| !matched_names.contains(&e.name.as_str()))
            .take(MAX_INDEX_LINES)
            .map(|e| {
                if e.description.is_empty() {
                    format!("- {}", e.name)
                } else {
                    let desc: String = e.description.chars().take(INDEX_DESC_MAX).collect();
                    format!("- {}: {}", e.name, desc)
                }
            })
            .collect();
        if lines.is_empty() {
            String::new()
        } else {
            format!(
                "(Available skills catalog; mention a name or keyword to load the skill)\n{}",
                lines.join("\n")
            )
        }
    }

    /// 用户消息命中（trigger 包含匹配；≤ MAX_INJECT 条）
    pub fn match_for(&self, user_text: &str) -> Vec<&SkillEntry> {
        let hay = user_text.to_lowercase();
        self.entries
            .iter()
            .filter(|e| {
                e.triggers
                    .iter()
                    .any(|t| !t.is_empty() && hay.contains(&t.to_lowercase()))
            })
            .take(MAX_INJECT)
            .collect()
    }

    /// 命中技能拼装 skills 区块文本（空命中=空串；allowedTools 随行提示）
    pub fn render(&self, matched: &[&SkillEntry]) -> String {
        matched
            .iter()
            .map(|e| {
                let tools = if e.allowed_tools.is_empty() {
                    String::new()
                } else {
                    format!(
                        "\n(Tools allowed for this skill: {})",
                        e.allowed_tools.join(", ")
                    )
                };
                format!("# Skill: {} (risk: {}){tools}\n{}", e.name, e.risk, e.body)
            })
            .collect::<Vec<_>>()
            .join("\n\n---\n\n")
    }

    /// 已载技能数（诊断/测试）
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 是否为空
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 按名渲染单条技能正文（D33 §3.1：skill 工具执行体——格式与退役的
    /// 隐式注入 render() 单条同构；未命中 None）
    pub fn render_entry(&self, name: &str) -> Option<String> {
        self.entries.iter().find(|e| e.name == name).map(|e| {
            let tools = if e.allowed_tools.is_empty() {
                String::new()
            } else {
                format!(
                    "\n(Tools allowed for this skill: {})",
                    e.allowed_tools.join(", ")
                )
            };
            format!("# Skill: {} (risk: {}){tools}\n{}", e.name, e.risk, e.body)
        })
    }

    /// 全部技能名（skill 工具未命中时引导清单用，D33）
    pub fn names(&self) -> Vec<&str> {
        self.entries.iter().map(|e| e.name.as_str()).collect()
    }
}

/// 技能扫描根集合（D22 §5.3/L3）：生态根在前（同名技能优先）+ 各启用插件
/// activeVersion 目录的 skills 根。三处共用同一函数：bbrt 启动扫描、tools.reload
/// 热重扫、skill_manage 写后重扫——漏插件根会把插件技能从索引里挤掉。
/// 插件根=读 {pluginsDir}/{id}/plugin-state.json（enabled=true 且 activeVersion
/// 非空）；state 缺失/坏 JSON 跳过该插件；plugins_dir 不存在=只有生态根。
pub fn skill_roots(skills_dir: &Path, plugins_dir: &Path) -> Vec<PathBuf> {
    let mut roots = vec![skills_dir.to_path_buf()];
    let Ok(rd) = std::fs::read_dir(plugins_dir) else {
        return roots;
    };
    let mut plugin_ids: Vec<String> = rd
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().to_str().map(str::to_string))
        .collect();
    plugin_ids.sort();
    for id in plugin_ids {
        let base = plugins_dir.join(&id);
        let Ok(state) = std::fs::read_to_string(base.join("plugin-state.json")) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&state) else {
            continue;
        };
        let enabled = v.get("enabled").and_then(|x| x.as_bool()).unwrap_or(true);
        let Some(ver) = v.get("activeVersion").and_then(|x| x.as_str()) else {
            continue;
        };
        if !enabled || ver.is_empty() {
            continue;
        }
        let ver_dir = base.join(ver);
        // 清单声明的 skills 目录优先（声明了自定义路径的插件发布校验能过、装上
        // 后技能却静默不生效）；净化口径与 list_plugins 现扫同源
        let declared = crate::plugins::component_dir(
            crate::plugins::read_manifest(&ver_dir).as_ref(),
            "skills",
            "skills",
        );
        let skills = ver_dir.join(declared);
        if skills.is_dir() {
            roots.push(skills);
        }
    }
    roots
}

/// 解析单份 SKILL.md：`---` 围栏 frontmatter（行级键值/列表）+ 正文；
/// 无围栏/未闭合围栏视为纯正文（容错：坏文件最多丢元数据，不 panic）。
/// triggers 缺省兜底 `[name]`（D22 §2.1：Claude 格式技能只有 description——
/// kebab-case 英文名本身作触发词，配合索引区让模型/用户提及即命中）
fn parse_skill(dir: &Path, text: &str) -> SkillEntry {
    let t = text.trim_start_matches('\u{feff}').trim();
    let (mut name, mut triggers, mut description, mut allowed, mut risk) = (
        None,
        Vec::new(),
        String::new(),
        Vec::new(),
        "low".to_string(),
    );
    let mut body = t.to_string();

    if let Some(rest) = t.strip_prefix("---") {
        if let Some((fm, after)) = rest.trim_start_matches('\n').split_once("\n---") {
            for line in fm.lines() {
                let Some((k, v)) = line.split_once(':') else {
                    continue;
                };
                let (k, v) = (k.trim(), v.trim());
                match k {
                    "name" => name = Some(v.to_string()),
                    "triggers" => triggers = parse_list(v),
                    "description" => description = v.to_string(),
                    "allowedTools" => allowed = parse_list(v),
                    "risk" if !v.is_empty() => risk = v.to_string(),
                    _ => {} // 未知键忽略（前向兼容）
                }
            }
            body = after.trim_start_matches('\n').trim().to_string();
        }
    }

    let name = name.unwrap_or_else(|| {
        dir.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "unnamed".into())
    });
    if triggers.is_empty() {
        triggers.push(name.clone()); // 兜底：名字即触发词
    }
    SkillEntry {
        name,
        triggers,
        description,
        allowed_tools: allowed,
        risk,
        body,
        dir: dir.to_path_buf(),
    }
}

/// 列表值解析：`[a, b]` 或裸 `a`（空段过滤）
fn parse_list(v: &str) -> Vec<String> {
    v.trim_start_matches('[')
        .trim_end_matches(']')
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_skill(eco: &Path, dir: &str, content: &str) {
        let d = eco.join(dir);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("SKILL.md"), content).unwrap();
    }

    fn temp_eco(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "bbrt-skills-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// 扫描+解析：frontmatter 全字段；缺 name 取目录名；无 SKILL.md 的目录跳过；
    /// 目录缺失返回空索引。
    #[test]
    fn scan_parses_frontmatter() {
        let eco = temp_eco("scan");
        write_skill(
            &eco,
            "expense",
            "---\nname: 报销助手\ntriggers: [报销, 费用]\nallowedTools: [oa.todo.list]\nrisk: medium\n---\n提交报销前先确认事由与金额。",
        );
        write_skill(&eco, "bare", "纯正文技能，无 frontmatter。");
        std::fs::create_dir_all(eco.join("no-skill")).unwrap(); // 无 SKILL.md：跳过

        let idx = SkillIndex::scan(&eco);
        assert_eq!(idx.len(), 2);
        // 字节序：bare < expense
        let expense = &idx.entries[1];
        assert_eq!(expense.name, "报销助手");
        assert_eq!(expense.triggers, vec!["报销", "费用"]);
        assert_eq!(expense.allowed_tools, vec!["oa.todo.list"]);
        assert_eq!(expense.risk, "medium");
        assert_eq!(expense.body, "提交报销前先确认事由与金额。");
        // 无 frontmatter：name 缺省目录名，risk 缺省 low
        assert_eq!(idx.entries[0].name, "bare");
        assert_eq!(idx.entries[0].risk, "low");

        assert!(SkillIndex::scan(&eco.join("不存在")).is_empty());
        let _ = std::fs::remove_dir_all(&eco);
    }

    /// 命中：关键词包含（大小写不敏感）、take 上限、无命中空。
    #[test]
    fn match_and_render() {
        let eco = temp_eco("match");
        write_skill(
            &eco,
            "a",
            "---\nname: A\ntriggers: [PPT, 演示]\n---\n制作幻灯片的规范。",
        );
        write_skill(&eco, "b", "---\nname: B\ntriggers: [报销]\n---\n报销流程。");
        let idx = SkillIndex::scan(&eco);

        let m = idx.match_for("帮我做个ppt 谢谢");
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].name, "A");
        let text = idx.render(&m);
        assert!(text.contains("[Skills]") || text.contains("# Skill: A"));
        assert!(text.contains("制作幻灯片的规范。"));

        assert!(idx.match_for("今天天气不错").is_empty());
        assert_eq!(idx.render(&[]), "");
        let _ = std::fs::remove_dir_all(&eco);
    }

    /// 热重载语义（tools.reload 后 bin 重扫）：目录新增技能即被发现。
    #[test]
    fn rescan_picks_up_new_skill() {
        let eco = temp_eco("reload");
        write_skill(
            &eco,
            "one",
            "---\nname: 一号\ntriggers: [甲]\n---\n正文一。",
        );
        let idx = SkillIndex::scan(&eco);
        assert_eq!(idx.len(), 1);

        write_skill(
            &eco,
            "two",
            "---\nname: 二号\ntriggers: [乙]\n---\n正文二。",
        );
        let idx2 = SkillIndex::scan(&eco);
        assert_eq!(idx2.len(), 2);
        assert!(idx2.match_for("乙任务").iter().any(|e| e.name == "二号"));
        let _ = std::fs::remove_dir_all(&eco);
    }

    /// D22 §2.1/L3：无 triggers 兜底 name 作触发词（Claude 格式技能只有
    /// description）；description 解析进索引区。
    #[test]
    fn no_triggers_falls_back_to_name() {
        let eco = temp_eco("fallback");
        write_skill(
            &eco,
            "deploy",
            "---\nname: deploy-helper\ndescription: 发布流程助手\n---\n发布正文。",
        );
        let idx = SkillIndex::scan(&eco);
        assert_eq!(idx.entries[0].triggers, vec!["deploy-helper"]);
        assert_eq!(idx.entries[0].description, "发布流程助手");
        // 名字命中
        let m = idx.match_for("按 deploy-helper 的规范来");
        assert_eq!(m.len(), 1);
        let _ = std::fs::remove_dir_all(&eco);
    }

    /// D22 §5.3/L3：多根扫描合并——根顺序即优先级，同名技能先到先得。
    #[test]
    fn scan_roots_merges_with_priority() {
        let eco = temp_eco("roots");
        let plugin = temp_eco("pluginroot");
        write_skill(
            &eco,
            "shared",
            "---\nname: 同名技能\ntriggers: [生态版]\n---\n生态正文。",
        );
        write_skill(
            &plugin,
            "shared",
            "---\nname: 同名技能\ntriggers: [插件版]\n---\n插件正文。",
        );
        write_skill(
            &plugin,
            "extra",
            "---\nname: 插件专属\ntriggers: [专属]\n---\n专属正文。",
        );
        let idx = SkillIndex::scan_roots(&[eco.clone(), plugin.clone()]);
        assert_eq!(idx.len(), 2, "同名去重：生态版优先");
        assert!(idx.match_for("生态版").len() == 1);
        assert!(idx.match_for("插件版").is_empty(), "被去重的插件版不可触发");
        assert!(idx.match_for("专属").len() == 1);
        let _ = std::fs::remove_dir_all(&eco);
        let _ = std::fs::remove_dir_all(&plugin);
    }

    /// D22 §2.1/L3：索引区——未命中技能一行一条（name：description），
    /// 命中的不重复；无 description 只列名（不漏正文）。
    #[test]
    fn render_index_lists_unmatched_only() {
        let eco = temp_eco("index");
        write_skill(
            &eco,
            "a",
            "---\nname: 甲\ntriggers: [甲]\ndescription: 甲的描述\n---\n甲正文。",
        );
        write_skill(
            &eco,
            "b",
            "---\nname: 乙\ntriggers: [乙]\n---\n乙正文第一句。",
        );
        let idx = SkillIndex::scan(&eco);

        let matched = idx.match_for("甲任务");
        let text = idx.render_index(&matched);
        assert!(text.contains("skills catalog"), "索引区有引导句");
        assert!(text.contains("乙"), "未命中技能列名");
        assert!(!text.contains("乙正文"), "无 description 不漏正文");
        assert!(!text.contains("甲"), "命中技能不进索引");
        // 全命中 → 索引区空
        let idx2 = SkillIndex::scan(&eco);
        let all: Vec<&SkillEntry> = idx2.entries.iter().collect();
        assert_eq!(idx2.render_index(&all), "");
        let _ = std::fs::remove_dir_all(&eco);
    }

    /// 代际（tools.reload 替换口径）：目录文本不变则代际不变——哪怕版本目录
    /// 路径变了（插件升级、内容同）、或只改了正文；新增/删除/改描述才 +1
    #[test]
    fn replaced_by_bumps_only_when_catalog_text_changes() {
        let v1 = temp_eco("gen-v1");
        let v2 = temp_eco("gen-v2");
        let v3 = temp_eco("gen-v3");
        write_skill(&v1, "a", "---\nname: A\ndescription: 甲\n---\n旧正文。");
        write_skill(&v2, "a", "---\nname: A\ndescription: 甲\n---\n新正文。");
        write_skill(&v3, "a", "---\nname: A\ndescription: 甲\n---\n新正文。");
        write_skill(&v3, "b", "---\nname: B\ndescription: 乙\n---\n乙正文。");
        let cur = SkillIndex::scan(&v1).replaced_by(SkillIndex::scan(&v1));
        assert_eq!(cur.generation, 0, "同内容重扫：不变");

        let upgraded = cur.replaced_by(SkillIndex::scan(&v2));
        assert_eq!(
            upgraded.generation, 0,
            "换版本目录+改正文、目录文本同：不变"
        );
        assert!(
            upgraded.render_entry("A").unwrap().contains("新正文。"),
            "正文取新索引"
        );

        let added = upgraded.replaced_by(SkillIndex::scan(&v3));
        assert_eq!(added.generation, 1, "新增技能：+1");

        let same_again = added.replaced_by(SkillIndex::scan(&v3));
        assert_eq!(same_again.generation, 1, "再扫同内容：不变");

        let removed = same_again.replaced_by(SkillIndex::scan(&temp_eco("gen-empty")));
        assert_eq!(removed.generation, 2, "删除技能：+1");
        for d in [&v1, &v2, &v3] {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    /// 目录区上限 50：超出部分不逐条列，落一行溢出提示；总量与全量名单仍可经
    /// skill 工具未命中回执取得
    #[test]
    fn render_catalog_caps_lines_with_overflow_hint() {
        let eco = temp_eco("catalog-cap");
        for i in 0..60 {
            write_skill(
                &eco,
                &format!("s{i:02}"),
                &format!("---\nname: skill-{i:02}\ndescription: d{i}\n---\n正文。"),
            );
        }
        let idx = SkillIndex::scan(&eco);
        assert_eq!(idx.len(), 60);
        let text = idx.render_catalog();
        let body_lines = text.lines().skip(1).count();
        assert_eq!(body_lines, MAX_INDEX_LINES + 1, "50 条 + 1 行溢出提示");
        assert!(text.contains("… and 10 more"), "溢出行报剩余数");
        assert!(text.contains("skill-49"));
        assert!(!text.contains("skill-50"), "第 51 条起不逐条列");
        assert_eq!(idx.names().len(), 60, "全量名单不受上限影响");
        let _ = std::fs::remove_dir_all(&eco);
    }
}
