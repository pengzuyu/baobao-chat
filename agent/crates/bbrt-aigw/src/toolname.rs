//! 工具名线上化（2026-12-16「k3.1-pro 报 function name is invalid」修复）。
//!
//! # 为什么需要这一层
//! 内部工具名是带点的层级名：MCP 工具 `mcp.{server}.{tool}`（`discovery.rs`），这个点
//! 承载三件事——租户策略通配 `mcp.{server}.*`、门控裸名归一（`gate::bare_tool_name`）、
//! 工作台工具卡的 server 徽标。MCP 规范本身也把点列为合法工具名字符
//! （tools 章节：字母/数字/下划线/连字符/**点**），所以内部用点没有任何问题。
//!
//! 但**模型 API 的函数名口径更窄**：字母开头，只允许字母、数字、下划线与连字符，上限
//! 64。过去所有上游都不校验，内部名一直原样发出去；遇到严格校验的供应商（首个现场是
//! 内网的 k3.1-pro）就整份请求 400——`tools` 里只要有一个点号名，第一个回合都发不出。
//!
//! # 口径（与 Claude Code 一致）
//! - 出站：`.` → `__`（`mcp.corp.im_send` → `mcp__corp__im_send`），其余非法字符 → `_`，
//!   非字母开头补 `t_`，超 64 截断并接 8 位短哈希；撞名（两个不同内部名映射到同一
//!   出站名）给后来者加 `_2` / `_3` 后缀；
//! - 回吐：模型给的工具名按**本次请求的映射表**精确还原，**不做字符串切分**——server
//!   名与 tool 名本身都可能带下划线，任何「按分隔符反解」都必然歧义；映射表命不中
//!   说明是幻觉名或已下线的工具，原样往上抛（由注册表按未注册工具拒绝）；
//! - 历史消息里的工具调用名一起映射：前一轮发出去的是什么，这一轮必须同名，否则模型
//!   看到同一工具两个名字；工具已不在工具面也照样映射，避免点号再漏出去。
//!
//! 被否方案：可逆转义（组件内 `_`→`-_`、`-`→`--`），编码单射、连表都不用，但名字变得
//! 又长又难认（`mcp__corp__im_send` 成 `mcp-_corp-_im-_send`），模型容易抄错——Claude
//! Code 也选了有损替换 + 查表，可读性更值。

use std::borrow::Cow;
use std::collections::HashMap;

/// 出站函数名上限（OpenAI / Anthropic 同口径 64；MCP 侧 128 更宽，取窄的那个）
const WIRE_NAME_MAX: usize = 64;

/// 超长截断时给短哈希留的宽度（`_` + 8 位十六进制）
const HASH_SUFFIX: usize = 9;

/// 一次请求的工具名映射表（内部名 ↔ 出站名）。按请求构造，不跨请求复用：撞名消歧
/// 的后缀依赖「这一轮都有谁」。
#[derive(Debug, Default, Clone)]
pub struct ToolNameMap {
    to_wire: HashMap<String, String>,
    to_native: HashMap<String, String>,
}

impl ToolNameMap {
    /// 由本次请求涉及的全部内部名建表（工具面 + 历史工具调用名，可重复）
    pub fn build<'a>(names: impl IntoIterator<Item = &'a str>) -> Self {
        let mut map = Self::default();
        for native in names {
            if native.is_empty() || map.to_wire.contains_key(native) {
                continue;
            }
            // 撞名判定按「已占用的出站名」查（to_native 的键是出站名）
            let wire = unique_wire(&map.to_native, native);
            map.to_wire.insert(native.to_string(), wire.clone());
            map.to_native.insert(wire, native.to_string());
        }
        map
    }

    /// 内部名 → 出站名。表里没有的（正常不会发生：建表覆盖了请求里所有名字）仍按同一
    /// 规则现算一个合法名——宁可名字与别处不一致，也不让点号漏给上游把整份请求打回
    pub fn wire_name<'a>(&'a self, native: &'a str) -> Cow<'a, str> {
        match self.to_wire.get(native) {
            Some(wire) => Cow::Borrowed(wire.as_str()),
            None => Cow::Owned(sanitize(native)),
        }
    }

    /// 出站名 → 内部名。命不中原样返回（该名字本来就不是我们发出去的）
    pub fn native_name<'a>(&'a self, wire: &'a str) -> Cow<'a, str> {
        match self.to_native.get(wire) {
            Some(native) => Cow::Borrowed(native.as_str()),
            None => Cow::Borrowed(wire),
        }
    }

    /// 表里登记了几对（测试与诊断用）
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.to_wire.len()
    }
}

/// 单个内部名的确定性出站形态（不含撞名消歧）
fn sanitize(native: &str) -> String {
    let mut out = String::with_capacity(native.len() + 8);
    for ch in native.chars() {
        match ch {
            // 层级分隔符 → 双下划线（与 Claude Code 的 `mcp__server__tool` 同观感）
            '.' => out.push_str("__"),
            c if c.is_ascii_alphanumeric() || c == '_' || c == '-' => out.push(c),
            _ => out.push('_'),
        }
    }
    // 必须是字母开头
    if !out.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
        out.insert_str(0, "t_");
    }
    if out.chars().count() > WIRE_NAME_MAX {
        let head: String = out.chars().take(WIRE_NAME_MAX - HASH_SUFFIX).collect();
        out = format!("{head}_{:08x}", short_hash(native));
    }
    out
}

/// 在已占用的出站名里取一个不撞的（撞了加 `_2` / `_3`…，截断让位给后缀）。
/// `taken` 以出站名为键
fn unique_wire(taken: &HashMap<String, String>, native: &str) -> String {
    let base = sanitize(native);
    if !taken.contains_key(&base) {
        return base;
    }
    for n in 2u32.. {
        let suffix = format!("_{n}");
        let keep = WIRE_NAME_MAX.saturating_sub(suffix.len());
        let head: String = base.chars().take(keep).collect();
        let candidate = format!("{head}{suffix}");
        if !taken.contains_key(&candidate) {
            return candidate;
        }
    }
    unreachable!("出站名消歧不会穷尽")
}

/// FNV-1a 32 位（截断后缀用；只要短且稳定，不需要抗碰撞）
fn short_hash(s: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in s.as_bytes() {
        h ^= u32::from(*b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 点 → 双下划线；内置工具名（本就合法）一个字符都不动
    #[test]
    fn 点换成双下划线_合法名保持原样() {
        let map = ToolNameMap::build(["mcp.corp.im_send", "read_file", "grep_files"]);
        assert_eq!(map.wire_name("mcp.corp.im_send"), "mcp__corp__im_send");
        assert_eq!(map.wire_name("read_file"), "read_file");
        assert_eq!(map.wire_name("grep_files"), "grep_files");
        assert_eq!(map.len(), 3);
    }

    /// 出站名只含字母/数字/下划线/连字符、字母开头且不超 64——即上游函数名的全部要求
    #[test]
    fn 出站名始终合法() {
        let natives = [
            "mcp.corp.im_send",
            "mcp.gitlab.gitlab_mr_approve",
            "带中文的工具名",
            ".点开头的名",
            "9数字开头",
            "mcp.phebs.some_really_long_tool_name_that_goes_on_and_on_and_on_forever_x",
            "",
        ];
        let map = ToolNameMap::build(natives);
        for native in natives {
            let wire = map.wire_name(native).into_owned();
            assert!(
                wire.chars().next().is_some_and(|c| c.is_ascii_alphabetic()),
                "必须是字母开头：{native:?} → {wire:?}"
            );
            assert!(
                wire.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'),
                "含非法字符：{native:?} → {wire:?}"
            );
            assert!(
                wire.chars().count() <= WIRE_NAME_MAX,
                "超长：{native:?} → {wire:?}（{}）",
                wire.chars().count()
            );
        }
    }

    /// 回吐按表精确还原——server/tool 名本身带下划线也不歧义（不切分）
    #[test]
    fn 回吐按表还原且不靠切分() {
        // server / tool 名本身带下划线：单靠字符串切分无法反推边界，必须查表
        let map = ToolNameMap::build(["mcp.corp_im.send", "mcp.a.b__c", "mcp.a__b.c"]);
        let first = map.wire_name("mcp.corp_im.send").into_owned();
        assert_eq!(first, "mcp__corp_im__send");
        assert_eq!(map.native_name(&first), "mcp.corp_im.send");
        // 后两个的内部名不同、出站名撞车（都是 mcp__a__b__c）：后来者加后缀消歧
        let second = map.wire_name("mcp.a.b__c").into_owned();
        let third = map.wire_name("mcp.a__b.c").into_owned();
        assert_eq!(second, "mcp__a__b__c");
        assert_eq!(third, "mcp__a__b__c_2", "撞名加后缀");
        assert_ne!(second, third, "出站名必须唯一");
        assert_eq!(map.native_name(&second), "mcp.a.b__c");
        assert_eq!(map.native_name(&third), "mcp.a__b.c");
    }

    /// 没发出去的名字（模型幻觉）原样返回，交由注册表按未注册工具拒绝
    #[test]
    fn 未登记的名字原样返回() {
        let map = ToolNameMap::build(["mcp.corp.im_send"]);
        assert_eq!(
            map.native_name("mcp__corp__im_sendd"),
            "mcp__corp__im_sendd"
        );
    }

    /// 超长截断 + 短哈希：同名稳定、不同名可区分
    #[test]
    fn 超长截断带稳定短哈希() {
        let long = format!("mcp.corp.{}", "x".repeat(80));
        let other = format!("mcp.corp.{}", "y".repeat(80));
        let map = ToolNameMap::build([long.as_str(), other.as_str()]);
        let a = map.wire_name(&long).into_owned();
        let b = map.wire_name(&other).into_owned();
        assert_eq!(a.chars().count(), WIRE_NAME_MAX);
        assert_eq!(b.chars().count(), WIRE_NAME_MAX);
        assert_ne!(a, b);
        // 稳定：再建一次表结果一致
        let again = ToolNameMap::build([long.as_str()]);
        assert_eq!(again.wire_name(&long), a);
    }

    /// 空名字也给出合法形态（不给上游留空名/点号名的口子）
    #[test]
    fn 空名给合法兜底() {
        let map = ToolNameMap::build([""]);
        assert_eq!(map.len(), 0, "空名不入表");
        assert_eq!(map.wire_name(""), "t_");
    }
}
