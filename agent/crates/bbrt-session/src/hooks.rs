//! D50 Agent Hooks：配置模型、装载与工具名兼容层（契约对齐 Claude Code hooks）。
//!
//! 三类参与物：
//! - [`HooksFile`]：一份 `hooks.json` 的原始形状（Claude Code 同形：
//!   `{"hooks": {"Event": [{"matcher": "...", "hooks": [{"type":"command",...}]}]}}`）
//! - [`HookDef`]：校验、夹取后的单条 hook（装载期把三源拍平）
//! - [`HookIndex`] / [`HookRegistry`]：多源合并 + 去重 + 禁用 + mtime 重扫的
//!   查询面（回合入口与每次 match 前做指纹比对，变了才重读盘）
//!
//! 装载口径（D50 §3.1）：用户级 `{dataDir}/eco/hooks.json` + 插件
//! `hooks/hooks.json`（清单 `hooks` 字段或缺省目录，随插件启停）；项目级先不做
//! （2026-12-14 拍板）。校验失败**单源隔离**（8061 语义位：跳过该源、不影响
//! 其它源）；`timeout` 默认 60s、1–600 夹取（差异 ②）；单源条数 ≤64。
//! 去重对齐 Claude Code：相同 handler 在多份配置文件里只跑一次，插件副本独立。
//!
//! 兼容层（决策 1，单一形态无开关）：hook 只看 Claude Code 的工具词汇——
//! `tool_name` 归一（`edit_file`→`Edit`、`mcp.s.t`→`mcp__s__t`），`tool_input`
//! **加键不删键**（`path` 与 `file_path` 并存）；`updatedInput` 回写走
//! [`uncompat_input`] 反向覆盖（别名键优先）。

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use regex::Regex;
use serde::Deserialize;
use serde_json::Value;

/// 工具调用被 hook 阻止（blocked_code；红条「被 hook 阻止 · 8060」）
pub const CODE_HOOK_BLOCKED: u32 = 8060;
/// hooks 配置非法（加载期单源隔离；fatal:false）
pub const CODE_HOOK_CONFIG: u32 = 8061;
/// Stop hook 阻断收口的连续上限（Claude Code 同值；模型调工具即重置）
pub const STOP_HOOK_BLOCK_LIMIT: u32 = 8;
/// SessionStart / UserPromptSubmit 上下文进入系统提示的区块头
pub const HOOKS_CONTEXT_HEADER: &str = "## Session hooks context";

/// `timeout` 缺省 60s（差异 ②：Claude Code 默认 600）
pub const HOOK_TIMEOUT_DEFAULT_SECS: u64 = 60;
/// `timeout` 上限（与 Claude Code 上限同值）
pub const HOOK_TIMEOUT_MAX_SECS: u64 = 600;
/// async hook 硬上限（差异 ③：Claude Code 对 async 不 enforce timeout）
pub const HOOK_ASYNC_TIMEOUT_MAX_SECS: u64 = 300;
/// 单源 hook 条数上限
pub const HOOK_MAX_PER_SOURCE: usize = 64;
/// `additionalContext` 单条上限（Claude Code 同值 10,000 字符）
pub const CONTEXT_CAP_CHARS: usize = 10_000;
/// `additionalContext` 单事件合计上限
pub const CONTEXT_EVENT_CAP_CHARS: usize = 20_000;
/// 回给模型 / 落 WAL 的 reason 上限
pub const REASON_CAP_CHARS: usize = 2_000;

/// 生命周期事件（PascalCase，与 Claude Code 同名；serde 直出变体名）
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub enum HookEvent {
    SessionStart,
    UserPromptSubmit,
    PreToolUse,
    PostToolUse,
    Notification,
    Stop,
    SessionEnd,
    SubagentStop,
    PreCompact,
    PostCompact,
    Interrupt,
}

impl HookEvent {
    pub fn as_str(self) -> &'static str {
        match self {
            HookEvent::SessionStart => "SessionStart",
            HookEvent::UserPromptSubmit => "UserPromptSubmit",
            HookEvent::PreToolUse => "PreToolUse",
            HookEvent::PostToolUse => "PostToolUse",
            HookEvent::Notification => "Notification",
            HookEvent::Stop => "Stop",
            HookEvent::SessionEnd => "SessionEnd",
            HookEvent::SubagentStop => "SubagentStop",
            HookEvent::PreCompact => "PreCompact",
            HookEvent::PostCompact => "PostCompact",
            HookEvent::Interrupt => "Interrupt",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "SessionStart" => HookEvent::SessionStart,
            "UserPromptSubmit" => HookEvent::UserPromptSubmit,
            "PreToolUse" => HookEvent::PreToolUse,
            "PostToolUse" => HookEvent::PostToolUse,
            "Notification" => HookEvent::Notification,
            "Stop" => HookEvent::Stop,
            "SessionEnd" => HookEvent::SessionEnd,
            "SubagentStop" => HookEvent::SubagentStop,
            "PreCompact" => HookEvent::PreCompact,
            "PostCompact" => HookEvent::PostCompact,
            "Interrupt" => HookEvent::Interrupt,
            _ => return None,
        })
    }

    /// matcher 的匹配对象：工具事件=工具名，其余=来源值（SessionStart 的
    /// startup/resume、Notification 的通知类型、SessionEnd 的会话来源等）
    pub fn matcher_subject_kind(self) -> MatcherSubject {
        match self {
            HookEvent::PreToolUse | HookEvent::PostToolUse => MatcherSubject::ToolName,
            _ => MatcherSubject::Source,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatcherSubject {
    ToolName,
    Source,
}

/// hook 来源（项目级先不做，枚举留位）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookSource {
    User,
    Plugin { id: String, version: String },
}

impl fmt::Display for HookSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HookSource::User => write!(f, "user"),
            HookSource::Plugin { id, version } => write!(f, "plugin:{id}@{version}"),
        }
    }
}

/// hook 生效范围（默认只主循环；subagent/all 随 P1 子 agent 步内 hook）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookScope {
    Main,
    Subagent,
    All,
}

/// 校验、夹取后的单条 hook
#[derive(Debug, Clone)]
pub struct HookDef {
    /// 身份：可选 `id` 字段 > `<source>#<Event>[<组>].hooks[<条>]`
    pub id: String,
    pub source: HookSource,
    pub event: HookEvent,
    pub matcher_raw: String,
    pub matcher: Option<Regex>,
    pub command: String,
    pub timeout_secs: u64,
    pub is_async: bool,
    pub status_message: Option<String>,
    pub scope: HookScope,
}

impl HookDef {
    /// 去重键（Claude Code 口径：相同 handler 在多份配置文件里只跑一次；
    /// 判据=事件 + matcher 原文 + 命令）
    fn dedupe_key(&self) -> (HookEvent, &str, &str) {
        (self.event, self.matcher_raw.as_str(), self.command.as_str())
    }
}

// ---------- 配置文件形状（Claude Code 同形） ----------

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct HooksFile {
    version: u8,
    disable_all_hooks: bool,
    disabled: Vec<String>,
    hooks: BTreeMap<String, Vec<HookGroupJson>>,
}

#[derive(Deserialize)]
struct HookGroupJson {
    #[serde(default)]
    matcher: Option<String>,
    #[serde(default)]
    hooks: Vec<HookEntryJson>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HookEntryJson {
    #[serde(rename = "type")]
    hook_type: String,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    command: String,
    #[serde(default)]
    timeout: Option<u64>,
    #[serde(rename = "async", default)]
    is_async: bool,
    #[serde(default)]
    status_message: Option<String>,
    /// main（缺省）| subagent | all
    #[serde(default)]
    scope: Option<String>,
}

fn parse_scope(v: &Option<String>) -> Result<HookScope, String> {
    match v.as_deref() {
        None | Some("main") => Ok(HookScope::Main),
        Some("subagent") => Ok(HookScope::Subagent),
        Some("all") => Ok(HookScope::All),
        Some(other) => Err(format!("scope 非法: {other}（main|subagent|all）")),
    }
}

/// 一份配置文件的装载结果（校验失败=单源隔离的明细）
struct LoadedSource {
    entries: Vec<HookDef>,
    disable_all: bool,
    disabled_ids: Vec<String>,
    errors: Vec<String>,
}

fn load_source(source: &HookSource, text: &str) -> LoadedSource {
    let mut out = LoadedSource {
        entries: Vec::new(),
        disable_all: false,
        disabled_ids: Vec::new(),
        errors: Vec::new(),
    };
    let file: HooksFile = match serde_json::from_str(text) {
        Ok(f) => f,
        Err(e) => {
            out.errors
                .push(format!("{source}: JSON 解析失败（8061）: {e}"));
            return out;
        }
    };
    if !matches!(file.version, 0 | 1) {
        out.errors
            .push(format!("{source}: version 仅支持 1（当前 {}）", file.version));
    }
    out.disable_all = file.disable_all_hooks;
    out.disabled_ids = file.disabled;
    let mut count = 0usize;
    for (event_name, groups) in &file.hooks {
        let Some(event) = HookEvent::parse(event_name) else {
            out.errors.push(format!(
                "{source}: 事件名不认识「{event_name}」（8061，跳过该事件组）"
            ));
            continue;
        };
        for (gi, group) in groups.iter().enumerate() {
            let (matcher, matcher_raw) = match &group.matcher {
                None => (None, String::new()),
                Some(raw) if raw.is_empty() => (None, String::new()),
                Some(raw) => match Regex::new(raw) {
                    Ok(re) => (Some(re), raw.clone()),
                    Err(e) => {
                        out.errors.push(format!(
                            "{source}: {event_name}[{gi}] matcher 编译失败（8061）: {e}"
                        ));
                        continue;
                    }
                },
            };
            for (hi, entry) in group.hooks.iter().enumerate() {
                if count >= HOOK_MAX_PER_SOURCE {
                    out.errors.push(format!(
                        "{source}: hook 条数超上限 {HOOK_MAX_PER_SOURCE}（8061，其余丢弃）"
                    ));
                    return out;
                }
                let mut fail = |msg: String| {
                    out.errors
                        .push(format!("{source}: {event_name}[{gi}].hooks[{hi}] {msg}（8061）"))
                };
                if entry.hook_type != "command" {
                    fail(format!("type 仅支持 command（当前 {}）", entry.hook_type));
                    continue;
                }
                if entry.command.trim().is_empty() {
                    fail("command 不能为空".into());
                    continue;
                }
                if entry.command.len() > 8 * 1024 {
                    fail("command 超过 8KB".into());
                    continue;
                }
                let scope = match parse_scope(&entry.scope) {
                    Ok(s) => s,
                    Err(e) => {
                        fail(e);
                        continue;
                    }
                };
                let timeout = entry
                    .timeout
                    .unwrap_or(HOOK_TIMEOUT_DEFAULT_SECS)
                    .clamp(1, HOOK_TIMEOUT_MAX_SECS);
                count += 1;
                out.entries.push(HookDef {
                    id: entry.id.clone().unwrap_or_else(|| {
                        format!("{source}#{event_name}[{gi}].hooks[{hi}]")
                    }),
                    source: source.clone(),
                    event,
                    matcher_raw: matcher_raw.clone(),
                    matcher: matcher.clone(),
                    command: entry.command.clone(),
                    timeout_secs: timeout,
                    is_async: entry.is_async,
                    status_message: entry.status_message.clone(),
                    scope,
                });
            }
        }
    }
    out
}

// ---------- 兼容层（决策 1） ----------

/// 工具名归一：hook 只看 Claude Code 的名字；表外（含 `mcp.` 之外的表外原生
/// 工具）原样返回
pub fn compat_tool_name(native: &str) -> String {
    match native {
        "edit_file" => "Edit".into(),
        "write_file" => "Write".into(),
        "read_file" => "Read".into(),
        "run_command" => "Bash".into(),
        "glob_files" => "Glob".into(),
        "grep_files" => "Grep".into(),
        "http_fetch" => "WebFetch".into(),
        "todo" => "TodoWrite".into(),
        "ask_user" => "AskUserQuestion".into(),
        "spawn_subagents" => "Task".into(),
        "skill" => "Skill".into(),
        other => mcp_cc_name(other),
    }
}

/// `mcp.<server>.<tool>` → `mcp__<server>__<tool>`（Claude Code 的 MCP 工具名）；
/// 非 MCP 名原样返回
pub fn mcp_cc_name(native: &str) -> String {
    if let Some(rest) = native.strip_prefix("mcp.") {
        let (server, tool) = match rest.split_once('.') {
            Some((s, t)) => (s, t),
            None => return native.into(),
        };
        return format!("mcp__{server}__{tool}");
    }
    native.into()
}

/// 参数别名表：原生键 → Claude Code 键（加键不删键）
fn param_aliases(native: &str) -> &'static [(&'static str, &'static str)] {
    match native {
        "edit_file" => &[("path", "file_path"), ("old", "old_string"), ("new", "new_string")],
        "write_file" | "read_file" => &[("path", "file_path")],
        _ => &[],
    }
}

/// `tool_input` 兼容：在原生参数上**追加** Claude Code 键（原键保留）
pub fn compat_input(native: &str, args: &Value) -> Value {
    let aliases = param_aliases(native);
    if aliases.is_empty() || !args.is_object() {
        return args.clone();
    }
    let mut obj = args.as_object().cloned().unwrap_or_default();
    for (from, to) in aliases {
        if let Some(v) = obj.get(*from).cloned() {
            obj.insert(to.to_string(), v);
        }
    }
    Value::Object(obj)
}

/// `updatedInput` 回写：别名键反向覆盖原生键（`file_path`→`path` 等），
/// 其余键原样——改写后的参数仍是原生形状，gate 看到的与模型发的一致
pub fn uncompat_input(native: &str, updated: &Value) -> Value {
    let aliases = param_aliases(native);
    if aliases.is_empty() || !updated.is_object() {
        return updated.clone();
    }
    let mut obj = updated.as_object().cloned().unwrap_or_default();
    for (from, to) in aliases {
        if let Some(v) = obj.get(*to) {
            obj.insert(from.to_string(), v.clone());
        }
    }
    // 别名键不落回调用参数（模型看不到兼容层）
    for (_, to) in aliases {
        obj.remove(*to);
    }
    Value::Object(obj)
}

// ---------- HookIndex / HookRegistry ----------

/// 装载好的查询面：多源合并 + 去重 + 禁用；`generation` 随盘上事实变化递增
/// （对齐 `SkillIndex` 的文本比较代际，这里用文件指纹）
pub struct HookIndex {
    entries: Vec<HookDef>,
    generation: u64,
    disable_all: bool,
    disabled_ids: Vec<String>,
    pub config_errors: Vec<String>,
    fingerprints: Vec<(PathBuf, u128)>,
}

impl Default for HookIndex {
    fn default() -> Self {
        HookIndex {
            entries: Vec::new(),
            generation: 0,
            disable_all: false,
            disabled_ids: Vec::new(),
            config_errors: Vec::new(),
            fingerprints: Vec::new(),
        }
    }
}

impl HookIndex {
    /// 空索引（无 hooks 配置 / 测试）
    pub fn empty() -> Self {
        Self::default()
    }

    /// 从数据根装载（用户级 eco/hooks.json + 插件 hooks/hooks.json）
    pub fn scan(data_dir: &Path) -> Self {
        let mut idx = Self::default();
        let fingerprints = collect_fingerprints(data_dir);
        let mut entries: Vec<HookDef> = Vec::new();
        let mut errors: Vec<String> = Vec::new();

        let user_path = data_dir.join("eco").join("hooks.json");
        let user = std::fs::read_to_string(&user_path)
            .map_err(|_| ())
            .and_then(|text| {
                let loaded = load_source(&HookSource::User, &text);
                Ok(loaded)
            });
        let mut user_entries: Vec<HookDef> = Vec::new();
        let (mut disable_all, mut disabled_ids) = (false, Vec::new());
        match user {
            Ok(loaded) => {
                disable_all = loaded.disable_all;
                disabled_ids = loaded.disabled_ids;
                errors.extend(loaded.errors);
                user_entries = loaded.entries;
            }
            Err(_) => {
                if user_path.exists() {
                    errors.push(format!(
                        "user: {} 读取失败（8061，跳过用户级源）",
                        user_path.display()
                    ));
                }
            }
        }

        // 配置文件层去重（Claude Code：相同 handler 跨 settings 只跑一次；
        // 插件副本独立）
        let mut seen: Vec<(HookEvent, String, String)> = Vec::new();
        for def in user_entries {
            let key = def.dedupe_key();
            let key = (key.0, key.1.to_string(), key.2.to_string());
            if seen.contains(&key) {
                continue;
            }
            seen.push(key);
            entries.push(def);
        }

        // 插件源：启用中的插件，清单 hooks 字段（或缺省 hooks/hooks.json）
        let plugins_dir = data_dir.join("eco").join("plugins");
        for plugin in crate::plugins::scan_plugins(&plugins_dir) {
            if !plugin.enabled {
                continue;
            }
            let ver_dir = plugins_dir.join(&plugin.id).join(&plugin.version);
            let Some(text) = read_plugin_hooks(&ver_dir) else {
                continue;
            };
            let source = HookSource::Plugin {
                id: plugin.id.clone(),
                version: plugin.version.clone(),
            };
            let loaded = load_source(&source, &text);
            errors.extend(loaded.errors);
            entries.extend(loaded.entries);
        }

        // 禁用名单（用户级 disabled，可关任何来源的单条）
        entries.retain(|def| !disabled_ids.iter().any(|id| *id == def.id));

        idx.entries = entries;
        idx.disable_all = disable_all;
        idx.disabled_ids = disabled_ids;
        idx.config_errors = errors;
        idx.fingerprints = fingerprints;
        idx.generation = 1;
        idx
    }

    /// 盘上事实是否变化（只 stat，不读内容）
    pub fn needs_rescan(&self, data_dir: &Path) -> bool {
        collect_fingerprints(data_dir) != self.fingerprints
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() || self.disable_all
    }

    pub fn disable_all(&self) -> bool {
        self.disable_all
    }

    /// 匹配：按事件过滤 + matcher 对 subject（工具名 / 来源值）求值。
    /// `scope` 过滤在调用侧做（主循环传 Main、子 agent 传 Subagent|All）。
    pub fn match_event(&self, event: HookEvent, subject: Option<&str>) -> Vec<HookDef> {
        if self.disable_all {
            return Vec::new();
        }
        self.entries
            .iter()
            .filter(|def| def.event == event)
            .filter(|def| match (&def.matcher, subject) {
                (None, _) => true,
                (Some(re), Some(s)) => re.is_match(s),
                (Some(_), None) => true,
            })
            .cloned()
            .collect()
    }
}

/// 共享查询面：match 前先做指纹比对，盘上变了才重扫（回合入口与每次 match
/// 共用同一把锁；指纹比对只是几次 stat）
#[derive(Default)]
pub struct HookRegistry {
    inner: Mutex<HookIndex>,
}

impl HookRegistry {
    pub fn empty() -> Self {
        HookRegistry {
            inner: Mutex::new(HookIndex::empty()),
        }
    }

    pub fn new(data_dir: &Path) -> Self {
        HookRegistry {
            inner: Mutex::new(HookIndex::scan(data_dir)),
        }
    }

    /// 匹配前自动重扫（盘上事实变了才读盘）。`scope` 过滤在此统一做。
    pub fn match_event(
        &self,
        data_dir: Option<&Path>,
        event: HookEvent,
        subject: Option<&str>,
        scope: HookScope,
    ) -> Vec<HookDef> {
        let mut idx = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(dir) = data_dir {
            if idx.generation == 0 || idx.needs_rescan(dir) {
                *idx = HookIndex::scan(dir);
            }
        }
        idx.match_event(event, subject)
            .into_iter()
            .filter(|def| match scope {
                HookScope::Main => def.scope == HookScope::Main || def.scope == HookScope::All,
                HookScope::Subagent => {
                    def.scope == HookScope::Subagent || def.scope == HookScope::All
                }
                HookScope::All => true,
            })
            .collect()
    }

    /// 装载错误（8061 明细；取走即清，调用方负责 emit 一次提示）
    pub fn take_config_errors(&self) -> Vec<String> {
        let mut idx = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut idx.config_errors)
    }
}

/// 运行时 hooks 总入口（LoopDeps 单字段；bin 装配 `HookSys::new`，测试
/// `HookSys::offline`）——配置注册表 + 后台池 + 数据根（重扫要用）
pub struct HookSys {
    pub registry: HookRegistry,
    pub pool: Arc<crate::hook_runner::AsyncHookPool>,
    pub data_dir: Option<PathBuf>,
}

impl HookSys {
    pub fn new(data_dir: Option<PathBuf>, wal: Arc<dyn crate::loop_runner::EventLog>) -> Self {
        Self {
            registry: data_dir
                .as_deref()
                .map(HookRegistry::new)
                .unwrap_or_default(),
            pool: crate::hook_runner::AsyncHookPool::spawn(wal),
            data_dir,
        }
    }

    /// 测试 / 未接数据根：空注册表 + 空转池
    pub fn offline() -> Arc<Self> {
        Arc::new(Self::new(
            None,
            Arc::new(crate::loop_runner::NoopEventLog),
        ))
    }

    /// 主循环范围匹配（scope=main|all；子 agent 用 registry 直查）
    pub fn match_main(&self, event: HookEvent, subject: Option<&str>) -> Vec<HookDef> {
        self.registry
            .match_event(self.data_dir.as_deref(), event, subject, HookScope::Main)
    }

    pub fn take_config_errors(&self) -> Vec<String> {
        self.registry.take_config_errors()
    }
}

/// 插件 hooks 文件：清单 `hooks` 字段（相对版本目录的文件路径，拒 `..`/绝对
/// 路径，对齐 `component_dir`）> 缺省 `hooks/hooks.json`（存在才用）
fn read_plugin_hooks(ver_dir: &Path) -> Option<String> {
    let manifest = crate::plugins::read_manifest(ver_dir);
    let declared = manifest
        .as_ref()
        .and_then(|m| m.get("hooks"))
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    let path = match declared {
        Some(rel) => {
            if rel.is_empty() || rel.contains("..") || rel.starts_with('/') || rel.contains('\\') {
                return None;
            }
            ver_dir.join(rel)
        }
        None => {
            let default = ver_dir.join("hooks").join("hooks.json");
            if !default.is_file() {
                return None;
            }
            default
        }
    };
    if !path.is_file() {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

/// 源文件指纹（mtime 毫秒 + 长度；用户级 hooks.json + 每个插件的
/// plugin-state.json 与 hooks 文件。文件消失/出现同样改变指纹）
fn collect_fingerprints(data_dir: &Path) -> Vec<(PathBuf, u128)> {
    let mut out = Vec::new();
    let mut push = |p: PathBuf| {
        let fp = std::fs::metadata(&p)
            .ok()
            .map(|m| {
                let mt = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_millis())
                    .unwrap_or(0);
                ((mt as u128) << 64) | m.len() as u128
            })
            .unwrap_or(u128::MAX); // 不存在也是一个稳定状态
        out.push((p, fp));
    };
    push(data_dir.join("eco").join("hooks.json"));
    let plugins_dir = data_dir.join("eco").join("plugins");
    if let Ok(rd) = std::fs::read_dir(&plugins_dir) {
        let mut ids: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        ids.sort();
        for base in ids {
            if !base.is_dir() {
                continue;
            }
            push(base.join("plugin-state.json"));
            // hooks 文件可能在多个版本目录下：把版本目录也纳入指纹（升级/切换
            // activeVersion 时 state 文件必变，这里兜目录级变化）
            if let Ok(vers) = std::fs::read_dir(&base) {
                let mut vers: Vec<PathBuf> = vers.flatten().map(|e| e.path()).collect();
                vers.sort();
                for v in vers {
                    if v.is_dir() {
                        push(v.join("hooks").join("hooks.json"));
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_claude_code_shaped_config() {
        let text = r#"{
          "version": 1,
          "hooks": {
            "PostToolUse": [
              { "matcher": "Edit|Write",
                "hooks": [{ "type": "command", "command": "python3 log.py posttool",
                            "timeout": 15, "async": true, "statusMessage": "记录" }] }
            ],
            "PreToolUse": [
              { "matcher": "Bash",
                "hooks": [{ "type": "command", "command": "guard.py", "id": "guard-push" }] }
            ]
          }
        }"#;
        let loaded = load_source(&HookSource::User, text);
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
        assert_eq!(loaded.entries.len(), 2);
        let post = loaded
            .entries
            .iter()
            .find(|d| d.event == HookEvent::PostToolUse)
            .unwrap();
        assert_eq!(post.timeout_secs, 15);
        assert!(post.is_async);
        assert_eq!(post.status_message.as_deref(), Some("记录"));
        assert!(post.matcher.as_ref().unwrap().is_match("Edit"));
        assert!(!post.matcher.as_ref().unwrap().is_match("Bash"));
        let pre = loaded
            .entries
            .iter()
            .find(|d| d.event == HookEvent::PreToolUse)
            .unwrap();
        assert_eq!(pre.id, "guard-push");
        assert_eq!(pre.timeout_secs, HOOK_TIMEOUT_DEFAULT_SECS);
        assert!(!pre.is_async);
    }

    #[test]
    fn invalid_entries_are_skipped_with_errors() {
        let text = r#"{"version": 1, "hooks": {
            "PreToolUse": [
                {"matcher": "[", "hooks": [{"type": "command", "command": "y"}]},
                {"hooks": [
                    {"type": "prompt", "command": "x"},
                    {"type": "command", "command": ""},
                    {"type": "command", "command": "ok", "timeout": 9999},
                    {"type": "command", "command": "ok2", "scope": "weird"},
                    {"type": "command", "command": "ok3"}
                ]}
            ],
            "Nope": [{"hooks": [{"type": "command", "command": "y"}]}]
        }}"#;
        let loaded = load_source(&HookSource::User, text);
        assert_eq!(loaded.entries.len(), 2, "只留 ok/ok3");
        assert_eq!(loaded.entries[0].command, "ok");
        assert_eq!(loaded.entries[1].command, "ok3");
        assert_eq!(loaded.entries[0].timeout_secs, HOOK_TIMEOUT_MAX_SECS, "9999 夹取到 600");
        assert_eq!(loaded.entries[1].scope, HookScope::Main, "scope 缺省 main");
        assert!(
            loaded.errors.len() >= 5,
            "类型/空命令/scope/matcher/未知事件各一条: {:?}",
            loaded.errors
        );
        assert!(loaded.errors.iter().all(|e| e.contains("8061")));
    }

    #[test]
    fn unknown_event_and_bad_json_are_single_source_failures() {
        let loaded = load_source(&HookSource::User, "not json");
        assert_eq!(loaded.entries.len(), 0);
        assert!(loaded.errors[0].contains("8061"));
    }

    #[test]
    fn compat_tool_name_table() {
        assert_eq!(compat_tool_name("edit_file"), "Edit");
        assert_eq!(compat_tool_name("run_command"), "Bash");
        assert_eq!(compat_tool_name("todo"), "TodoWrite");
        assert_eq!(compat_tool_name("mcp.gitlab.mr_diff"), "mcp__gitlab__mr_diff");
        assert_eq!(compat_tool_name("secret_set"), "secret_set", "表外保留原名");
        assert_eq!(compat_tool_name("progress_update"), "progress_update");
    }

    #[test]
    fn compat_input_adds_keys_without_removing() {
        let args = json!({"path": "a.rs", "old": "x", "new": "y", "all": true});
        let out = compat_input("edit_file", &args);
        assert_eq!(out["file_path"], "a.rs");
        assert_eq!(out["old_string"], "x");
        assert_eq!(out["new_string"], "y");
        assert_eq!(out["path"], "a.rs", "原生键保留");
        assert_eq!(out["all"], true);
        // 表外工具原样
        assert_eq!(compat_input("run_command", &args), args);
    }

    #[test]
    fn uncompat_input_reverse_alias_overrides_native() {
        let updated = json!({"path": "a.rs", "file_path": "b.rs", "old_string": "n1", "new": "y"});
        let out = uncompat_input("edit_file", &updated);
        assert_eq!(out["path"], "b.rs", "别名键反向覆盖原生键");
        assert_eq!(out["old"], "n1");
        assert_eq!(out["new"], "y");
        assert!(out.get("file_path").is_none(), "别名键不落回调用参数");
        assert!(out.get("old_string").is_none());
    }

    #[test]
    fn index_scan_user_source_and_disable() {
        let dir = tempfile::tempdir().unwrap();
        let eco = dir.path().join("eco");
        std::fs::create_dir_all(&eco).unwrap();
        std::fs::write(
            eco.join("hooks.json"),
            r#"{"version":1,"disabled":["user#Stop[0].hooks[0]"],"hooks":{
                "Stop":[{"hooks":[{"type":"command","command":"a"}]}],
                "Stop":[{"hooks":[{"type":"command","command":"a"}]}],
                "PreToolUse":[{"hooks":[{"type":"command","command":"b"}]}]
            }}"#,
        )
        .unwrap();
        let idx = HookIndex::scan(dir.path());
        // 相同 handler（Stop+空 matcher+a）去重成一条；被 disabled 的那条是
        // 去重后剩下的唯一一条，整体移除
        assert_eq!(idx.match_event(HookEvent::Stop, None).len(), 0);
        assert_eq!(idx.match_event(HookEvent::PreToolUse, None).len(), 1);
    }

    #[test]
    fn registry_rescans_on_file_change() {
        let dir = tempfile::tempdir().unwrap();
        let eco = dir.path().join("eco");
        std::fs::create_dir_all(&eco).unwrap();
        let reg = HookRegistry::new(dir.path());
        assert_eq!(
            reg.match_event(Some(dir.path()), HookEvent::Stop, None, HookScope::Main)
                .len(),
            0
        );
        std::fs::write(
            eco.join("hooks.json"),
            r#"{"version":1,"hooks":{"Stop":[{"hooks":[{"type":"command","command":"push.py"}]}]}}"#,
        )
        .unwrap();
        // mtime 粒度不足时强写内容变化也该触发：追加一个字节
        std::fs::write(eco.join("hooks.json"), format!("{}\n", r#"{"version":1,"hooks":{"Stop":[{"hooks":[{"type":"command","command":"push.py"}]}]}}"#)).unwrap();
        assert_eq!(
            reg.match_event(Some(dir.path()), HookEvent::Stop, None, HookScope::Main)
                .len(),
            1
        );
        assert!(reg.take_config_errors().is_empty());
    }

    #[test]
    fn plugin_hooks_load_and_respect_enabled_state() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("eco").join("plugins").join("codelog");
        let ver = base.join("1.0.0");
        std::fs::create_dir_all(ver.join("hooks")).unwrap();
        std::fs::create_dir_all(ver.join(".bbc-plugin")).unwrap();
        std::fs::write(
            ver.join(".bbc-plugin").join("plugin.json"),
            r#"{"name":"codelog","version":"1.0.0","hooks":"hooks/hooks.json"}"#,
        )
        .unwrap();
        std::fs::write(
            ver.join("hooks").join("hooks.json"),
            r#"{"version":1,"hooks":{"PostToolUse":[{"hooks":[{"type":"command","command":"py posttool"}]}]}}"#,
        )
        .unwrap();
        std::fs::write(
            base.join("plugin-state.json"),
            r#"{"activeVersion":"1.0.0","enabled":true}"#,
        )
        .unwrap();
        let idx = HookIndex::scan(dir.path());
        assert_eq!(idx.match_event(HookEvent::PostToolUse, None).len(), 1);
        let def = &idx.match_event(HookEvent::PostToolUse, None)[0];
        assert_eq!(
            def.source,
            HookSource::Plugin {
                id: "codelog".into(),
                version: "1.0.0".into()
            }
        );
        // 禁用插件 → hooks 不再装载
        std::fs::write(
            base.join("plugin-state.json"),
            r#"{"activeVersion":"1.0.0","enabled":false}"#,
        )
        .unwrap();
        let idx = HookIndex::scan(dir.path());
        assert_eq!(idx.match_event(HookEvent::PostToolUse, None).len(), 0);
    }

    #[test]
    fn scope_filter_at_registry() {
        let dir = tempfile::tempdir().unwrap();
        let eco = dir.path().join("eco");
        std::fs::create_dir_all(&eco).unwrap();
        std::fs::write(
            eco.join("hooks.json"),
            r#"{"version":1,"hooks":{"PreToolUse":[{"hooks":[
                {"type":"command","command":"main-only"},
                {"type":"command","command":"sub-ok","scope":"subagent"},
                {"type":"command","command":"anywhere","scope":"all"}
            ]}]}}"#,
        )
        .unwrap();
        let reg = HookRegistry::new(dir.path());
        let names = |scope| -> Vec<String> {
            reg.match_event(Some(dir.path()), HookEvent::PreToolUse, None, scope)
                .into_iter()
                .map(|d| d.command)
                .collect()
        };
        let main = names(HookScope::Main);
        assert!(main.contains(&"main-only".to_string()));
        assert!(main.contains(&"anywhere".to_string()));
        assert!(!main.contains(&"sub-ok".to_string()));
        let sub = names(HookScope::Subagent);
        assert!(!sub.contains(&"main-only".to_string()));
        assert!(sub.contains(&"sub-ok".to_string()) && sub.contains(&"anywhere".to_string()));
    }
}


/// 披露用轻量解析（壳 `local_manifest` 调用；不落 registry）。返回
/// [{event, matcher, command, timeout, async}]；解析失败/结构非法 → None
pub fn parse_for_disclosure(text: &str) -> Option<Vec<Value>> {
    let file: HooksFile = serde_json::from_str(text).ok()?;
    let mut out = Vec::new();
    for (event_name, groups) in &file.hooks {
        HookEvent::parse(event_name)?;
        for group in groups {
            let matcher_raw = group.matcher.clone().unwrap_or_default();
            for entry in &group.hooks {
                if entry.hook_type != "command" || entry.command.trim().is_empty() {
                    return None;
                }
                out.push(serde_json::json!({
                    "event": event_name,
                    "matcher": matcher_raw,
                    "command": entry.command,
                    "timeout": entry.timeout.unwrap_or(HOOK_TIMEOUT_DEFAULT_SECS),
                    "async": entry.is_async,
                }));
            }
        }
    }
    Some(out)
}
