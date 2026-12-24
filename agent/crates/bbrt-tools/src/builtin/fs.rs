//! 文件工具：read_file / list_dir / write_file / edit_file（D11 §2.4 builtin/fs.rs）。
//!
//! - read_file：`context::excerpt` 摘录（默认 400 行/32KB 先到为准、行号前缀、
//!   offset 分页续读）。读授权走 read_access 统一入口（2026-11-26 审批化：
//!   工作区内自动、工作区外 ask/auto-edit 弹卡、full-auto 放行、敏感红卡仅
//!   本次、附件自动授权；执行层校验——子代理直调同样被拦；2026-12-04 起界内
//!   另含恒可信读根=用户工作空间 ∪ 已登记项目，见 read_access.rs）；
//! - write_file/edit_file：工作区白名单外 8020 / 软链逃逸 8024（PathPolicy.validate
//!   Write 意图，口径不变）；修改前先发 journal 字符串事件回调（file.changed，喂被动轨）。
//!   edit_file 三形态（2026-12-15）：逐字节 old→new（默认首处、all 全量）/
//!   start_anchor+end_anchor 锚点区间 / `edits[]` 多项一次应用 + `expect` 命中数断言，
//!   任一项失败不写盘；参数别名 file_path/old_string/new_string/replace_all。
//!
//! 旧「读限制在工作区 ∪ 例外目录」（v0.1 收紧）已退役：B10 原始口径本就是
//! 「全盘可读+敏感拒读」，2026-11-26 恢复全盘可读并叠加读审批（见 read_access.rs）。

use std::fs;
use std::path::{Path, PathBuf};

use bbrt_context::excerpt::excerpt;
use bbrt_sec::errors::CODE_SANDBOX_DENIED;
use bbrt_sec::sandbox::launcher::ViolationKind;
use bbrt_sec::sandbox::path::{PathError, PathIntent};
use serde_json::json;

use super::{deny, resolve_against, str_arg, timed, usize_arg, ExecEnv, ExecOutput, ToolBlock};
use crate::registry::{RiskLevel, ToolDef};

/// 单个工具参数错误统一 8002（工具未授权/不可执行族；14 篇 8xxx 表）
const CODE_TOOL_ARGS: u32 = 8002;

/// 目录列表条数上限（超出截断标注）
const LIST_DIR_MAX: usize = 500;

// ---------------------------------------------------------------------------
// read_file
// ---------------------------------------------------------------------------

/// read_file 实现：读授权统一入口（审批化）→ 摘录
pub(crate) fn read_file(env: &ExecEnv, args: &serde_json::Value) -> Result<ExecOutput, ToolBlock> {
    let path = str_arg(args, "path")
        .or_else(|| str_arg(args, "file_path"))
        .ok_or_else(|| deny(CODE_TOOL_ARGS, missing_arg("read_file", "path", args)))?;
    let offset = usize_arg(args, "offset").unwrap_or(0);
    let limit = usize_arg(args, "limit").unwrap_or(0);

    let (result, ms) = timed(|| -> Result<ExecOutput, ToolBlock> {
        let target = resolve_against(&env.workspace, &path);
        // 读授权（工作区内自动/附件自动/审批票据/full-auto 工作区外；敏感红卡；
        // 未装配句柄退化为工作区内放行——单测/嵌入式兜底）
        let resolved = super::read_access::authorize_read(env, "read_file", &target)?;
        let content = fs::read_to_string(&resolved).map_err(|e| {
            deny(
                CODE_TOOL_ARGS,
                format!("读取失败 {path}: {e}（文件不存在或非 UTF-8 文本）"),
            )
        })?;
        // 摘录（D11 §5.3：默认 400 行/32KB 先到为准，行号前缀，offset 分页）
        let ex = excerpt(&content, offset, limit);
        Ok(ExecOutput {
            summary: ex.body,
            truncated: ex.truncated,
            exit_code: None,
            duration_ms: 0,
        })
    });
    let out = result?;
    Ok(ExecOutput {
        duration_ms: ms,
        ..out
    })
}

// ---------------------------------------------------------------------------
// list_dir
// ---------------------------------------------------------------------------

/// list_dir 实现：读授权统一入口后列目录（d/f 前缀，≤500 条截断标注）
pub(crate) fn list_dir(env: &ExecEnv, args: &serde_json::Value) -> Result<ExecOutput, ToolBlock> {
    let path = str_arg(args, "path")
        .ok_or_else(|| deny(CODE_TOOL_ARGS, missing_arg("list_dir", "path", args)))?;
    let (result, ms) = timed(|| -> Result<ExecOutput, ToolBlock> {
        let target = resolve_against(&env.workspace, &path);
        let resolved = super::read_access::authorize_read(env, "list_dir", &target)?;
        let entries = fs::read_dir(&resolved)
            .map_err(|e| deny(CODE_TOOL_ARGS, format!("列目录失败 {path}: {e}")))?;
        let mut lines: Vec<String> = Vec::new();
        let mut truncated = false;
        for entry in entries.flatten() {
            if lines.len() >= LIST_DIR_MAX {
                truncated = true;
                break;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let prefix = if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                "d"
            } else {
                "f"
            };
            lines.push(format!("{prefix} {name}"));
        }
        lines.sort();
        let mut summary = lines.join("\n");
        if truncated {
            summary.push_str(&format!("\n[truncated, showing {LIST_DIR_MAX}]"));
        }
        Ok(ExecOutput {
            summary,
            truncated,
            exit_code: None,
            duration_ms: 0,
        })
    });
    let out = result?;
    Ok(ExecOutput {
        duration_ms: ms,
        ..out
    })
}

// ---------------------------------------------------------------------------
// write_file / edit_file
// ---------------------------------------------------------------------------

/// write_file 实现：Write 意图校验（8020/8024）→ journal 事件 → 落盘
pub(crate) fn write_file(env: &ExecEnv, args: &serde_json::Value) -> Result<ExecOutput, ToolBlock> {
    let path = str_arg(args, "path")
        .or_else(|| str_arg(args, "file_path"))
        .ok_or_else(|| deny(CODE_TOOL_ARGS, missing_arg("write_file", "path", args)))?;
    let content = args
        .get("content")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| deny(CODE_TOOL_ARGS, missing_arg("write_file", "content", args)))?;

    let (result, ms) = timed(|| -> Result<ExecOutput, ToolBlock> {
        let resolved = validate_write(env, &path)?;
        emit_file_changed(env, "write_file", &resolved, content.len());
        // 父目录随路径创建（路径已通过白名单校验，父目录必在工作区内）
        if let Some(parent) = resolved.parent() {
            let _ = fs::create_dir_all(parent);
        }
        fs::write(&resolved, &content)
            .map_err(|e| deny(CODE_SANDBOX_DENIED, format!("写入失败 {path}: {e}")))?;
        Ok(ExecOutput {
            summary: format!("已写入 {}（{} 字节）", resolved.display(), content.len()),
            truncated: false,
            exit_code: None,
            duration_ms: 0,
        })
    });
    let out = result?;
    Ok(ExecOutput {
        duration_ms: ms,
        ..out
    })
}

/// edit_file 实现：精确文本替换，三种形态（可混在 `edits[]` 里一次调用、顺序应用）——
/// ① `old`→`new`（逐字节；默认首处，`all=true` 全量）；② `start_anchor`/`end_anchor`
/// 锚点区间→`new`（两锚之间的内容；`include_anchors=true` 连锚一起换）；③ `expect=N`
/// 断言 `old`/`start_anchor` 命中数。单文件时任一项失败整次不写盘（8002），错误指明
/// 第几项并提示最近似位置。`files[]` 多文件批改：同一组编辑应用到每个文件，按文件独立
/// 判定——命中的写盘、未命中的跳过并在回执里说明（不整体回滚）。
/// 参数别名 file_path/old_string/new_string/replace_all（Claude Code 词表，与 hooks 兼容层
/// 同口径）。old 不能含 read_file 回显里的打码值 `***`（磁盘原文不同）。
pub(crate) fn edit_file(env: &ExecEnv, args: &serde_json::Value) -> Result<ExecOutput, ToolBlock> {
    let files = parse_target_files(args)?;
    let edits = parse_edits(args)?;

    let (result, ms) = timed(|| -> Result<ExecOutput, ToolBlock> {
        if files.len() == 1 {
            let (note, total) = edit_one(env, &files[0], &edits)?;
            let mut summary = format!("已替换 {total} 处：{}", files[0]);
            summary.push_str(&note);
            return Ok(ExecOutput {
                summary,
                truncated: false,
                exit_code: None,
                duration_ms: 0,
            });
        }
        // 多文件：逐个应用、按文件独立判定；未命中/expect 不符的跳过并说明
        let mut done = Vec::new();
        let mut skipped = Vec::new();
        let mut total = 0usize;
        for path in &files {
            match edit_one(env, path, &edits) {
                Ok((_, n)) => {
                    total += n;
                    done.push(path.clone());
                }
                Err(b) => skipped.push(format!("{}：{}", path, b.message)),
            }
        }
        let mut summary = format!(
            "已替换 {total} 处（{} 个文件）：{}",
            done.len(),
            done.join("、")
        );
        if edits.len() > 1 {
            summary.push_str(&format!("（{} 项编辑）", edits.len()));
        }
        if !skipped.is_empty() {
            summary.push_str(&format!(
                "；跳过 {} 个：{}",
                skipped.len(),
                skipped.join("；")
            ));
        }
        Ok(ExecOutput {
            summary,
            truncated: false,
            exit_code: None,
            duration_ms: 0,
        })
    });
    let out = result?;
    Ok(ExecOutput {
        duration_ms: ms,
        ..out
    })
}

/// 目标文件列表：`files[]`（非空字符串数组）或 `path`/`file_path`；两者互斥
fn parse_target_files(args: &serde_json::Value) -> Result<Vec<String>, ToolBlock> {
    let files = args.get("files");
    let path = str_arg(args, "path").or_else(|| str_arg(args, "file_path"));
    match (files, path) {
        (Some(_), Some(_)) => Err(deny(
            CODE_TOOL_ARGS,
            "edit_file 的 files 与 path 不能同时给",
        )),
        (Some(serde_json::Value::Array(a)), None) if a.is_empty() => {
            Err(deny(CODE_TOOL_ARGS, "edit_file 的 files 不能为空数组"))
        }
        (Some(serde_json::Value::Array(a)), None) => a
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| deny(CODE_TOOL_ARGS, "edit_file 的 files 元素必须是字符串路径"))
            })
            .collect(),
        (Some(_), None) => Err(deny(CODE_TOOL_ARGS, "edit_file 的 files 须为数组")),
        (None, Some(p)) => Ok(vec![p]),
        (None, None) => Err(deny(
            CODE_TOOL_ARGS,
            missing_arg("edit_file", "path（或 files[]）", args),
        )),
    }
}

/// 在一个文件上应用整组编辑并写盘，返回 (附注, 替换处数)；任一项失败不写盘
fn edit_one(env: &ExecEnv, path: &str, edits: &[EditItem]) -> Result<(String, usize), ToolBlock> {
    let resolved = validate_write(env, path)?;
    let content = fs::read_to_string(&resolved)
        .map_err(|e| deny(CODE_TOOL_ARGS, format!("读取失败 {path}: {e}")))?;
    let mut cur = content;
    let mut total = 0usize;
    let mut notes: Vec<String> = Vec::new();
    for (i, item) in edits.iter().enumerate() {
        let label = edit_label(i, edits.len());
        let (updated, count, note) = apply_edit(&cur, item).map_err(|msg| {
            deny(
                CODE_TOOL_ARGS,
                format!("{label}{msg}（{path}），未做任何修改"),
            )
        })?;
        cur = updated;
        total += count;
        notes.extend(note);
    }
    emit_file_changed(env, "edit_file", &resolved, cur.len());
    fs::write(&resolved, &cur)
        .map_err(|e| deny(CODE_SANDBOX_DENIED, format!("写回失败 {path}: {e}")))?;
    let mut out = String::new();
    if edits.len() > 1 {
        out.push_str(&format!("（{} 项编辑）", edits.len()));
    }
    for n in &notes {
        out.push('；');
        out.push_str(n);
    }
    Ok((out, total))
}

// ---------------------------------------------------------------------------
// edit_file 编辑项解析与应用
// ---------------------------------------------------------------------------

/// 一项编辑的形态
enum Edit {
    /// `old`→`new`（逐字节子串；all=true 全量、默认首处）
    Replace { old: String, all: bool },
    /// `start_anchor`..`end_anchor` 区间→`new`（默认保留两锚，include_anchors 连锚一起换）
    Between {
        start: String,
        end: String,
        include_anchors: bool,
    },
}

/// 一项编辑：形态 + 替换文本 + 可选命中数断言
struct EditItem {
    edit: Edit,
    new: String,
    expect: Option<usize>,
}

/// 解析编辑项：`edits[]` 数组（非空）或顶层单形态（old/new/all 或锚点区间 + expect）
fn parse_edits(args: &serde_json::Value) -> Result<Vec<EditItem>, ToolBlock> {
    match args.get("edits") {
        Some(serde_json::Value::Array(items)) if !items.is_empty() => items
            .iter()
            .enumerate()
            .map(|(i, it)| parse_edit(it, &edit_label(i, items.len())))
            .collect(),
        Some(serde_json::Value::Array(_)) => {
            Err(deny(CODE_TOOL_ARGS, "edit_file 的 edits 不能为空数组"))
        }
        Some(_) => Err(deny(CODE_TOOL_ARGS, "edit_file 的 edits 须为数组")),
        None => Ok(vec![parse_edit(args, "")?]),
    }
}

/// 错误文案里的项标签：多项时 `edits[i] `，单项时不带
fn edit_label(i: usize, n: usize) -> String {
    if n > 1 {
        format!("edits[{i}] ")
    } else {
        String::new()
    }
}

/// 解析一项：old 与 start_anchor/end_anchor 二选一；new 必填（空串=删除）；
/// expect 断言 old/start_anchor 的命中数。别名 old_string/new_string/replace_all
fn parse_edit(it: &serde_json::Value, label: &str) -> Result<EditItem, ToolBlock> {
    let raw = |keys: &[&str]| -> Option<String> {
        keys.iter()
            .find_map(|k| it.get(k))
            .and_then(|v| v.as_str())
            .map(str::to_string)
    };
    let new = raw(&["new", "new_string"]).ok_or_else(|| {
        deny(
            CODE_TOOL_ARGS,
            format!(
                "edit_file {label}缺少 new 参数（收到的键：{}）",
                keys_of(it)
            ),
        )
    })?;
    let old = raw(&["old", "old_string"]).filter(|s| !s.is_empty());
    let start = raw(&["start_anchor"]).filter(|s| !s.is_empty());
    let end = raw(&["end_anchor"]).filter(|s| !s.is_empty());
    let expect = it
        .get("expect")
        .and_then(|v| v.as_u64())
        .map(|v| v as usize);
    let edit = match (old, start, end) {
        (Some(_), Some(_), _) | (Some(_), _, Some(_)) => {
            return Err(deny(
                CODE_TOOL_ARGS,
                format!("edit_file {label}old 与 start_anchor/end_anchor 不能同时给"),
            ))
        }
        (Some(old), None, None) => Edit::Replace {
            old,
            all: it
                .get("all")
                .or_else(|| it.get("replace_all"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        },
        (None, Some(start), Some(end)) => Edit::Between {
            start,
            end,
            include_anchors: it
                .get("include_anchors")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        },
        (None, Some(_), None) | (None, None, Some(_)) => {
            return Err(deny(
                CODE_TOOL_ARGS,
                format!("edit_file {label}start_anchor 与 end_anchor 须成对给出"),
            ))
        }
        (None, None, None) => {
            return Err(deny(
                CODE_TOOL_ARGS,
                format!("edit_file {label}缺少 old 参数（或 start_anchor+end_anchor）"),
            ))
        }
    };
    Ok(EditItem { edit, new, expect })
}

/// 在 content 上应用一项编辑 → (新内容, 替换处数, 附注)；失败给可定位的说明
fn apply_edit(content: &str, item: &EditItem) -> Result<(String, usize, Option<String>), String> {
    match &item.edit {
        Edit::Replace { old, all } => {
            let count = content.matches(old.as_str()).count();
            if count == 0 {
                return Err(format!("old 未命中——{}", miss_hint(content, old)));
            }
            check_expect(item.expect, count, "old")?;
            if *all {
                return Ok((content.replace(old.as_str(), &item.new), count, None));
            }
            let i = content.find(old.as_str()).unwrap_or_default();
            let mut out = String::with_capacity(content.len() + item.new.len());
            out.push_str(&content[..i]);
            out.push_str(&item.new);
            out.push_str(&content[i + old.len()..]);
            let note = (count > 1)
                .then(|| format!("old 命中 {count} 处，只替换了首处（all=true 替换全部）"));
            Ok((out, 1, note))
        }
        Edit::Between {
            start,
            end,
            include_anchors,
        } => {
            let count = content.matches(start.as_str()).count();
            if count == 0 {
                return Err(format!(
                    "start_anchor 未命中——{}",
                    miss_hint(content, start)
                ));
            }
            check_expect(item.expect, count, "start_anchor")?;
            let s = content.find(start.as_str()).unwrap_or_default();
            let after = s + start.len();
            let e = content[after..]
                .find(end.as_str())
                .map(|i| after + i)
                .ok_or_else(|| format!("start_anchor 之后找不到 end_anchor「{}」", preview(end)))?;
            let (from, to) = if *include_anchors {
                (s, e + end.len())
            } else {
                (after, e)
            };
            let mut out = String::with_capacity(content.len() + item.new.len());
            out.push_str(&content[..from]);
            out.push_str(&item.new);
            out.push_str(&content[to..]);
            Ok((out, 1, None))
        }
    }
}

/// expect 断言：命中数不符即失败（防「首处」替换落到错误位置）
fn check_expect(expect: Option<usize>, count: usize, what: &str) -> Result<(), String> {
    match expect {
        Some(exp) if exp != count => Err(format!("{what} 命中 {count} 处，与 expect={exp} 不符")),
        _ => Ok(()),
    }
}

/// 未命中线索：逐字节口径 + `***` 打码提示 + 最近似位置——**直接给出候选行原文**
/// （模型下一轮复制即可做 old 或锚点，不必再 read_file 一遍）：仅空白不同
/// 的匹配给行号；否则给 old 首行出现过的前 3 行（带逐字节原文，缩进保留）
fn miss_hint(content: &str, needle: &str) -> String {
    let mut hints = vec!["old 须与文件内容逐字节一致（含缩进与空白）".to_string()];
    if needle.contains("***") {
        hints.push(
            "old 含 ***：read_file 回显里凭证形态的值（token=/password=/secret: 等）被打码而磁盘原文不同，改用不含该值的行做 old 或用 start_anchor/end_anchor 锚定区间"
                .into(),
        );
    }
    if let Some(line) = whitespace_insensitive_line(content, needle) {
        hints.push(format!(
            "发现仅空白不同的匹配：第 {line} 行附近（以 read_file 原文核对缩进）"
        ));
    } else if let Some(hits) = first_line_hits(content, needle) {
        hints.push(format!(
            "old 首行出现在以下行（逐字节原文，复制可直接用）：{}",
            hits
        ));
    } else {
        hints.push("用 grep_files 定位目标行，再以 read_file 原文构造 old".into());
    }
    hints.join("；")
}

/// old 首行（去空白）在原文出现的行（最多 3 个）：`第 N 行「原文」`
fn first_line_hits(content: &str, needle: &str) -> Option<String> {
    let first = needle.lines().map(str::trim).find(|l| !l.is_empty())?;
    let hits: Vec<String> = content
        .lines()
        .enumerate()
        .filter(|(_, l)| l.contains(first))
        .take(3)
        .map(|(i, l)| format!("第 {} 行「{}」", i + 1, truncate_chars(l, 120)))
        .collect();
    (!hits.is_empty()).then(|| hits.join("；"))
}

/// 按字符截断（UTF-8 安全）
fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        s.chars().take(max_chars).collect()
    }
}

/// 空白折叠后能匹配的位置（原文行号）：连续空白折叠为单空格再找，命中则回溯到原文偏移。
/// 按字符索引对齐（2026-12-21 修：此前用 str::find 的字节偏移当字符索引进 map，
/// 含中文的文件必 8027 崩溃——old 未命中时模型拿不到线索只能转 python）
fn whitespace_insensitive_line(content: &str, needle: &str) -> Option<usize> {
    let (c_norm, c_map) = collapse_ws(content);
    let (n_norm, _) = collapse_ws(needle);
    if n_norm.is_empty() {
        return None;
    }
    // 字符级子串查找
    let n: Vec<char> = n_norm.chars().collect();
    let c: Vec<char> = c_norm.chars().collect();
    if n.len() > c.len() {
        return None;
    }
    let p = (0..=c.len() - n.len()).find(|&i| c[i..i + n.len()] == *n)?;
    Some(content[..c_map[p]].matches('\n').count() + 1)
}

/// 连续空白折叠为单空格（首尾空白丢弃）；map[i] = 折叠后第 i 个**字符**在原文的字节偏移
fn collapse_ws(s: &str) -> (String, Vec<usize>) {
    let mut out = String::new();
    let mut map = Vec::new();
    let mut pending_space = false;
    for (i, ch) in s.char_indices() {
        if ch.is_whitespace() {
            pending_space = true;
            continue;
        }
        if pending_space && !out.is_empty() {
            out.push(' ');
            map.push(i);
        }
        pending_space = false;
        out.push(ch);
        map.push(i);
    }
    (out, map)
}

/// 错误文案里的片段预览（换行显式标出、截 40 字符）
fn preview(s: &str) -> String {
    s.chars()
        .map(|c| if c == '\n' { '⏎' } else { c })
        .take(40)
        .collect()
}

/// 缺参文案：列出收到的参数键（长 old/new 常把 path 挤掉——只说「缺少 path」模型看不出哪错了）
fn missing_arg(tool: &str, key: &str, args: &serde_json::Value) -> String {
    format!("{tool} 缺少 {key} 参数（收到的键：{}）", keys_of(args))
}

/// 参数对象的所有键（逗号分隔；非对象或空 → 「无」）
fn keys_of(v: &serde_json::Value) -> String {
    v.as_object()
        .map(|m| m.keys().cloned().collect::<Vec<_>>().join(", "))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "无".into())
}

// ---------------------------------------------------------------------------
// 公共辅助
// ---------------------------------------------------------------------------

/// 写意图校验：PathPolicy.validate(Write) → 8020/8024 + violation 记录；
/// 相对路径以工作区根为基准解析
fn validate_write(env: &ExecEnv, path: &str) -> Result<PathBuf, ToolBlock> {
    let path_buf = resolve_against(&env.workspace, path);
    // D57 v6 §5.3：executor 零拦截——不查写路径（不弹卡、不拒），只把路径归一后交给 fs
    if env.unrestricted {
        return Ok(bbrt_sec::sandbox::path::read_realpath(&path_buf));
    }
    match env.path_policy.validate(&path_buf, PathIntent::Write) {
        Ok(resolved) => Ok(resolved),
        Err(e) => {
            let code = path_error_code(&e);
            env.record_violation(ViolationKind::Path, code, format!("写路径越界: {e}"));
            Err(deny(code, e.to_string()))
        }
    }
}

// 读边界 ensure_inside_roots 已退役（2026-11-26 读审批化）——读走
// read_access::authorize_read 统一入口（见 builtin/read_access.rs）。

/// 修改前 journal 字符串事件（file.changed；bin 侧转 ActivityEvent 喂被动轨）
fn emit_file_changed(env: &ExecEnv, tool: &str, resolved: &Path, bytes: usize) {
    let event = json!({
        "event": "file.changed",
        "tool": tool,
        "path": resolved.display().to_string(),
        "bytes": bytes,
    })
    .to_string();
    env.emit_journal(&event);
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

/// read_file 工具定义（D13-A2 行 1：只读，全档自动）
pub fn read_file_def() -> ToolDef {
    ToolDef {
        name: "read_file".into(),
        description: "Read a text file: returns a numbered excerpt (default 400 lines \
                      or 32KB, whichever comes first). When truncated the last line reads \
                      `[truncated, next offset=N, total=M]` — call again with offset=N to \
                      continue exactly where it stopped. Any local path works — reading needs no \
                      approval inside the session workspace, the user workspace, the projects \
                      registered in the workbench (list_projects) and your own memory directory; \
                      anywhere else an approval card pops up (files attached by the user are \
                      pre-approved; secret/credential-looking files always ask first)"
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "File path (absolute, ~/ or relative to the workspace); file_path also accepted"},
                "offset": {"type": "integer", "description": "Starting line (1-based, default 1). To continue a truncated read, pass the N from its `[truncated, next offset=N]` marker"},
                "limit": {"type": "integer", "description": "Number of lines to read (default 400)"}
            },
            "required": ["path"]
        }),
        risk: RiskLevel::Low,
        category: bbrt_sec::gate::ActionCategory::ReadOnly,
        read_only: true,
    }
}

/// list_dir 工具定义（只读）
pub fn list_dir_def() -> ToolDef {
    ToolDef {
        name: "list_dir".into(),
        description: "List directory contents (d/f prefixes mark types; at most 500 entries, truncated with a marker beyond that)".into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Directory path (absolute, ~/ or relative to the workspace; defaults to the workspace root)"}
            },
            "required": ["path"]
        }),
        risk: RiskLevel::Low,
        category: bbrt_sec::gate::ActionCategory::ReadOnly,
        read_only: true,
    }
}

/// write_file 工具定义（D13-A2 行 2：ask 逐次确认，auto-edit+ 自动）
pub fn write_file_def() -> ToolDef {
    ToolDef {
        name: "write_file".into(),
        description: "Write a file (full-file overwrite; writable only inside the workspace allowlist; a change event is recorded before modifying)".into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Target path (inside the workspace); file_path also accepted"},
                "content": {"type": "string", "description": "Full file content"}
            },
            "required": ["path", "content"]
        }),
        risk: RiskLevel::Medium,
        category: bbrt_sec::gate::ActionCategory::FileEdit,
        read_only: false,
    }
}

/// edit_file 工具定义（文件编辑；逐字节替换 / 锚点区间 / 多项一次应用）
pub fn edit_file_def() -> ToolDef {
    ToolDef {
        name: "edit_file".into(),
        description: "Edit a file by exact text replacement. old must match the file byte for \
                      byte (indentation/whitespace included — copy it verbatim from read_file) \
                      and should be unique unless all=true. Forms, combinable in one call via \
                      edits[] (applied in order): (1) old→new — first occurrence by default, \
                      all=true for every occurrence; (2) start_anchor+end_anchor+new — replace \
                      the text between the first start_anchor and the first end_anchor after it \
                      (anchors kept; include_anchors=true replaces them too) — use it for long \
                      regions or lines that read_file shows with ***; (3) expect=N — assert the \
                      occurrence count of old/start_anchor, nothing is written on mismatch. Any \
                      failed item leaves the file untouched and the error names the item and \
                      hints the nearest matching line. Aliases: file_path→path, \
                      old_string→old, new_string→new, replace_all→all"
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Target file (inside the workspace); file_path also accepted"},
                "old": {"type": "string", "description": "Text to replace — byte-exact (whitespace/indentation included). old_string also accepted"},
                "new": {"type": "string", "description": "Replacement text (empty = delete). new_string also accepted"},
                "all": {"type": "boolean", "description": "true = replace every occurrence (default: first only); replace_all also accepted"},
                "start_anchor": {"type": "string", "description": "Range mode: text opening the region (first occurrence)"},
                "end_anchor": {"type": "string", "description": "Range mode: text closing the region (first occurrence after start_anchor)"},
                "include_anchors": {"type": "boolean", "description": "Range mode: true = replace the anchors too (default: only the text between them)"},
                "expect": {"type": "integer", "description": "Assert the number of occurrences of old (or start_anchor); nothing is written when it differs"},
                "edits": {"type": "array", "items": {"type": "object"}, "description": "Multiple edits applied in order in one call; each item takes the same fields as the top-level form (old/new/all or start_anchor/end_anchor/new, plus expect). Any failed item → nothing is written"}
            },
            "required": ["path"]
        }),
        risk: RiskLevel::Medium,
        category: bbrt_sec::gate::ActionCategory::FileEdit,
        read_only: false,
    }
}
