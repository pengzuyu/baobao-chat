//! todo 工具定义（D42 §4.8：会话级计划清单——ZCode 式「先列计划、随做随标记完成」）。
//!
//! **无执行体**：本工具在 bbrt-session loop_runner::run_tool 按名拦截（同 ask_user
//! 的专用路径口径）——整表替换会话计划状态，清单与计数作为工具结果回给模型，
//! 不走 pipeline 门控/执行。此处只提供 ToolDef（模型可发现性 + specs 导出）。
//! 低风险 ReadOnly（只改会话内的计划状态，无外部副作用）；不进
//! WORKSPACE_BOUND_TOOLS——日常会话同样可用。子 agent 工具面恒剔除（计划只属
//! 主 agent，见 bbrt_session::subagent）。

use serde_json::json;

use crate::registry::{RiskLevel, ToolDef};

pub fn todo_def() -> ToolDef {
    ToolDef {
        name: "todo".into(),
        description: "Create or update the plan for the task at hand — the full list every \
                      time (each call replaces it). Use it for any task that takes more than a \
                      couple of steps: write the plan before you start changing things, keep \
                      exactly one item in_progress, and mark an item completed the moment it is \
                      done. Items are concrete outcomes, not commands. Skip it for a single \
                      focused question or a one-step change"
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "items": {
                    "type": "array",
                    "maxItems": bbrt_session::plan::PLAN_MAX_ITEMS,
                    "items": {
                        "type": "object",
                        "properties": {
                            "content": {
                                "type": "string",
                                "description": "One concrete outcome (≤200 chars)"
                            },
                            "status": {
                                "type": "string",
                                "enum": ["pending", "in_progress", "completed"],
                                "description": "pending = not started; in_progress = the one item you are working on now; completed = done"
                            }
                        },
                        "required": ["content", "status"]
                    },
                    "description": "The whole plan (an empty list clears it)"
                }
            },
            "required": ["items"]
        }),
        risk: RiskLevel::Low,
        category: bbrt_sec::gate::ActionCategory::ReadOnly,
        read_only: true,
    }
}
