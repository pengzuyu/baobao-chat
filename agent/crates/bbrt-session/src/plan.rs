//! 会话级计划清单（D42 §4.8）：ZCode 式「先列计划、随做随标记完成」。
//!
//! - 载体：`todo` 工具（bbrt-tools 只登记可发现性）在 loop_runner::run_tool 按名
//!   拦截——每次调用**整表替换**会话计划，清单与计数作为工具结果回给模型；
//! - 作用域：会话内、步骤级（这一件事分几步、做到哪），不落跨会话存储——跨会话
//!   靠台账（progress_update）与记忆（memory_save）；
//! - 本文件只放纯函数：参数解析、清单渲染、未完成计数（loop_runner 与单测共用）。

/// 单次提交的条数上限（防失控；超出整表拒收，模型裁剪后重发）
pub const PLAN_MAX_ITEMS: usize = 30;
/// 单项内容字符上限
pub const PLAN_MAX_ITEM_CHARS: usize = 200;

/// 计划项状态
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanStatus {
    /// 未开始
    Pending,
    /// 正在做（约定同一时间只有一项）
    InProgress,
    /// 已完成
    Completed,
}

/// 计划项
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanItem {
    pub content: String,
    pub status: PlanStatus,
}

/// 解析 todo 工具参数：`{"items":[{"content","status"}]}`。
/// 非法返回原因（直接作 Blocked 文案，模型可修正重发）。
pub fn parse_plan(args: &serde_json::Value) -> Result<Vec<PlanItem>, String> {
    let Some(items) = args.get("items").and_then(|v| v.as_array()) else {
        return Err("todo 参数非法：items 必须是数组".into());
    };
    if items.len() > PLAN_MAX_ITEMS {
        return Err(format!(
            "todo 参数非法：条目超过 {PLAN_MAX_ITEMS} 项上限（收到 {}），请合并或裁剪后重发",
            items.len()
        ));
    }
    let mut out = Vec::with_capacity(items.len());
    for (i, it) in items.iter().enumerate() {
        let content = it
            .get("content")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        let status = match it.get("status").and_then(|v| v.as_str()) {
            Some("pending") => PlanStatus::Pending,
            Some("in_progress") => PlanStatus::InProgress,
            Some("completed") => PlanStatus::Completed,
            other => {
                return Err(format!(
                    "todo 参数非法：第 {} 项 status 须为 pending/in_progress/completed，收到 {other:?}",
                    i + 1
                ));
            }
        };
        if content.is_empty() {
            return Err(format!("todo 参数非法：第 {} 项 content 不能为空", i + 1));
        }
        if content.chars().count() > PLAN_MAX_ITEM_CHARS {
            return Err(format!(
                "todo 参数非法：第 {} 项 content 超过 {PLAN_MAX_ITEM_CHARS} 字",
                i + 1
            ));
        }
        out.push(PlanItem {
            content: content.to_string(),
            status,
        });
    }
    Ok(out)
}

/// 未完成项数（待办 + 进行中）
pub fn plan_open(items: &[PlanItem]) -> usize {
    items
        .iter()
        .filter(|i| i.status != PlanStatus::Completed)
        .count()
}

fn mark_of(status: PlanStatus) -> &'static str {
    match status {
        PlanStatus::Completed => "x",
        PlanStatus::InProgress => ">",
        PlanStatus::Pending => " ",
    }
}

fn line_of(item: &PlanItem) -> String {
    format!("- [{}] {}", mark_of(item.status), item.content)
}

/// 整张清单文本：`- [x]` 完成 / `- [>]` 进行中 / `- [ ]` 待办
pub fn plan_lines(items: &[PlanItem]) -> String {
    items.iter().map(line_of).collect::<Vec<_>>().join("\n")
}

/// 未完成项的清单行（未完成提醒文案用）
pub fn plan_open_lines(items: &[PlanItem]) -> String {
    items
        .iter()
        .filter(|i| i.status != PlanStatus::Completed)
        .map(line_of)
        .collect::<Vec<_>>()
        .join("\n")
}

/// 工具结果摘要：计数 + 清单
pub fn plan_summary(items: &[PlanItem]) -> String {
    if items.is_empty() {
        return "计划已清空".into();
    }
    let open = plan_open(items);
    let in_progress = items
        .iter()
        .filter(|i| i.status == PlanStatus::InProgress)
        .count();
    format!(
        "计划已更新（{} 项：已完成 {} · 进行中 {in_progress} · 待办 {}）\n{}",
        items.len(),
        items.len() - open,
        open - in_progress,
        plan_lines(items)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_valid_full_list() {
        let items = parse_plan(&json!({"items": [
            {"content": " 改自然停止分支 ", "status": "in_progress"},
            {"content": "补测试", "status": "pending"},
            {"content": "读代码", "status": "completed"}
        ]}))
        .unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].content, "改自然停止分支", "内容去首尾空白");
        assert_eq!(items[0].status, PlanStatus::InProgress);
        assert_eq!(plan_open(&items), 2);
        assert_eq!(
            plan_summary(&items),
            "计划已更新（3 项：已完成 1 · 进行中 1 · 待办 1）\n- [>] 改自然停止分支\n- [ ] 补测试\n- [x] 读代码"
        );
    }

    #[test]
    fn parse_empty_clears() {
        let items = parse_plan(&json!({"items": []})).unwrap();
        assert!(items.is_empty());
        assert_eq!(plan_summary(&items), "计划已清空");
    }

    #[test]
    fn parse_rejects_bad_input() {
        assert!(parse_plan(&json!({}))
            .unwrap_err()
            .contains("items 必须是数组"));
        assert!(parse_plan(&json!({"items": "x"})).is_err());
        assert!(parse_plan(&json!({"items": [{"content": "a"}]}))
            .unwrap_err()
            .contains("第 1 项 status"));
        assert!(parse_plan(&json!({"items": [{"content": "a", "status": "done"}]})).is_err());
        assert!(
            parse_plan(&json!({"items": [{"content": "  ", "status": "pending"}]}))
                .unwrap_err()
                .contains("content 不能为空")
        );
        let long = "长".repeat(PLAN_MAX_ITEM_CHARS + 1);
        assert!(
            parse_plan(&json!({"items": [{"content": long, "status": "pending"}]}))
                .unwrap_err()
                .contains("超过")
        );
        let too_many: Vec<serde_json::Value> = (0..=PLAN_MAX_ITEMS)
            .map(|i| json!({"content": format!("项{i}"), "status": "pending"}))
            .collect();
        assert!(parse_plan(&json!({"items": too_many}))
            .unwrap_err()
            .contains("上限"));
    }

    #[test]
    fn open_lines_only_unfinished() {
        let items = vec![
            PlanItem {
                content: "a".into(),
                status: PlanStatus::Completed,
            },
            PlanItem {
                content: "b".into(),
                status: PlanStatus::InProgress,
            },
            PlanItem {
                content: "c".into(),
                status: PlanStatus::Pending,
            },
        ];
        assert_eq!(plan_open_lines(&items), "- [>] b\n- [ ] c");
    }
}
