//! 工具发现：list_tools 结果 → `mcp.{server}.{tool}` 命名空间条目。
//!
//! 只读声明（MCP 标准 `annotations.readOnlyHint`，缺省 false）：工具不改环境的
//! 自述——只读子 agent（explorer）的工具面按它筛，未声明的工具不进。规范口径
//! 这是 server 的提示而非安全边界，审批档位另走 `x-bbc-risk`/九步门控。
//!
//! 风险级：server 清单可经 tool.annotations["x-bbc-risk"] 声明
//! （low|medium|high），缺失默认 **Medium**（D14 §6.1：MCP 工具风险级
//! 默认"中"，治理属性仍以 09 篇 §3.1 表为权威源）。

use bbrt_protocol::RiskLevel;
use serde::{Deserialize, Serialize};

/// 发现到的工具条目（供 bbrt-tools 注册表注入：ToolDef 的 mcp 来源）。
/// serde 用于工具目录落盘（断连期间按最近一次成功发现的清单装配工具面）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolEntry {
    /// 全名 mcp.{server}.{tool}
    pub full_name: String,
    pub server: String,
    /// server 侧原工具名
    pub name: String,
    pub description: String,
    /// jsonschema inputSchema
    pub input_schema: serde_json::Value,
    pub risk: RiskLevel,
    /// 标准 `annotations.readOnlyHint`（缺省 false）
    pub read_only: bool,
}

impl ToolEntry {
    /// MCP tools/list 条目 → 命名空间化 ToolEntry
    pub fn from_mcp(server: &str, tool: &serde_json::Value) -> Self {
        let name = tool
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        let annotations = tool.get("annotations");
        let risk = annotations
            .and_then(|a| a.get("x-bbc-risk"))
            .and_then(|v| v.as_str())
            .map(|s| match s {
                "low" => RiskLevel::Low,
                "high" => RiskLevel::High,
                _ => RiskLevel::Medium,
            })
            .unwrap_or(RiskLevel::Medium);
        Self {
            full_name: format!("mcp.{server}.{name}"),
            server: server.to_string(),
            name,
            description: tool
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            input_schema: tool
                .get("inputSchema")
                .cloned()
                .unwrap_or(serde_json::json!({"type": "object"})),
            risk,
            read_only: annotations
                .and_then(|a| a.get("readOnlyHint"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        }
    }
}
