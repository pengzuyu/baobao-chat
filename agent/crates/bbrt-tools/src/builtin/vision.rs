//! vision_analyze：图片识别工具（转述路径，2026-12-02 参考 change-my-life/hermes
//! 同名工具）。
//!
//! 图片字节经 [`bbrt_session::attachments`] 现成管线（20MB/16MP 上限 → 可选
//! region 裁剪 → 1568 最长边缩放 → 铺白 → JPEG → data URL）后，与「看图问题」
//! 组成单条多模态 user 消息（形态与会话附带图完全一致），发给**会话当前模型**
//! （set_session_model 登记表路由，缺省回默认档——与主对话同脑，用户切的模型
//! 就是看图的模型）做一次独立调用，文字描述作为工具结果回流主对话。
//!
//! 转述而非工具结果带图（native path）：工具结果通道纯文本（Round::Tool.summary
//! 为 String），且多数模型/网关拒收 tool 角色携带图片（GLM-4.5V 直接 400）；
//! 转述有一跳延迟与信息损耗，但图片字节不进会话历史（native 的 base64 会在
//! 后续每轮重发），主对话上下文零膨胀。
//!
//! 与随消息附带的图片互补：附带图走视觉通道自动进上下文（用户主动给），本工具
//! 是 agent **主动**看图（工作区/inbox 里的图、截图细节、region 局部）。

use std::sync::Arc;

use bbrt_aigw::{
    ChatClient, ChatMessage, ChatRequest, ContentPart, ImageUrl, MessageContent, StreamEvent,
};
use serde_json::{json, Value};

use super::{deny, resolve_against, str_arg, timed, ExecEnv, ExecOutput, ToolBlock};
use crate::registry::{RiskLevel, ToolDef};

/// 单个工具参数错误统一 8002（工具未授权/不可执行族；14 篇 8xxx 表）
const CODE_TOOL_ARGS: u32 = 8002;

/// 描述文本上限（字符数；工具结果直接进主对话上下文，防一次看图吃穿预算）
const DESCRIPTION_MAX_CHARS: usize = 4000;

// ---------------------------------------------------------------------------
// vision_analyze
// ---------------------------------------------------------------------------

/// vision_analyze 实现：读授权（与 read_file 同口径）→ 加载（可选 region 裁剪）
/// → 会话模型一次性看图调用 → 描述文本。
///
/// `client`/`model` 由 pipeline 分发时注入（ToolsConfig.model + 会话模型登记表）。
pub(crate) fn analyze(
    env: &ExecEnv,
    args: &Value,
    client: Option<&Arc<dyn ChatClient>>,
    model: &str,
) -> Result<ExecOutput, ToolBlock> {
    let path = str_arg(args, "path")
        .ok_or_else(|| deny(CODE_TOOL_ARGS, "vision_analyze 缺少 path 参数"))?;
    let question = str_arg(args, "question").unwrap_or_default();
    let region = parse_region(args)?;
    let Some(client) = client else {
        return Err(deny(
            CODE_TOOL_ARGS,
            "vision_analyze 不可用：模型客户端未装配（升级客户端后重试）",
        ));
    };

    let (result, ms) = timed(|| {
        let target = resolve_against(&env.workspace, &path);
        // 读授权（工作区内自动/附件自动/审批票据/full-auto 工作区外放行；
        // 敏感红卡仅本次；未装配句柄退化为工作区内放行——单测/嵌入式兜底）
        let resolved = super::read_access::authorize_read(env, "vision_analyze", &target)?;
        let target_str = resolved.to_string_lossy();

        // 读盘/裁剪/缩放/编码（复用会话附件管线；错误面带实际尺寸供模型自愈）
        let data_url = match region {
            Some(r) => bbrt_session::attachments::load_image_region_data_url(&target_str, r),
            None => bbrt_session::attachments::load_image_data_url(&target_str)
                .map_err(bbrt_session::attachments::RegionError::File),
        }
        .map_err(|e| deny(CODE_TOOL_ARGS, load_error_message(&path, &e)))?;

        // 单条多模态 user 消息（无 system；与 VisionState::user_content 同形态，
        // 网关原样透传 image_url 内容块）
        let req = ChatRequest {
            model: model.to_string(),
            messages: vec![ChatMessage {
                role: "user".into(),
                content: MessageContent::Parts(vec![
                    ContentPart::Text {
                        text: describe_prompt(&question),
                    },
                    ContentPart::ImageUrl {
                        image_url: ImageUrl { url: data_url },
                    },
                ]),
                tool_calls: vec![],
                tool_call_id: None,
            }],
            tools: vec![],
            thinking: None,
        };
        // 同步阻塞收流（ChatClient 套接字超时 60s；与压缩/提炼等辅助调用同口径）
        let iter = client
            .chat(&req)
            .map_err(|e| deny(CODE_TOOL_ARGS, format!("视觉模型调用失败: {e}")))?;
        let mut out = String::new();
        for ev in iter {
            match ev {
                Ok(StreamEvent::TextDelta { text }) => out.push_str(&text),
                Ok(_) => {}
                Err(e) => return Err(deny(CODE_TOOL_ARGS, format!("视觉模型调用失败: {e}"))),
            }
        }
        let text = strip_box_markers(&out);
        if text.is_empty() {
            return Err(deny(
                CODE_TOOL_ARGS,
                "视觉模型返回空描述（模型或网关不支持图片输入时向用户说明，勿重试工作区外手段）",
            ));
        }
        // 截断（超出标注——模型可带更聚焦的 question/region 二次细看）
        let (summary, truncated) = if text.chars().count() > DESCRIPTION_MAX_CHARS {
            (
                text.chars().take(DESCRIPTION_MAX_CHARS).collect::<String>(),
                true,
            )
        } else {
            (text, false)
        };
        let region_note = match region {
            Some([x1, y1, x2, y2]) => format!(", region [{x1},{y1},{x2},{y2}]"),
            None => String::new(),
        };
        Ok(ExecOutput {
            summary: format!("Image analysis (source: {path}{region_note}):\n\n{summary}"),
            truncated,
            exit_code: None,
            duration_ms: 0,
        })
    });
    result.map(|mut out| {
        out.duration_ms = ms;
        out
    })
}

/// 加载失败 → 模型可自愈的错误文案（对齐 read_file 口径；越界带实际尺寸）
fn load_error_message(path: &str, e: &bbrt_session::attachments::RegionError) -> String {
    use bbrt_session::attachments::{ImageLoadError, RegionError};
    match e {
        RegionError::File(ImageLoadError::NotFound) => {
            format!("读取图片失败 {path}: 文件不存在或不是普通文件")
        }
        RegionError::File(ImageLoadError::TooLarge) => format!(
            "读取图片失败 {path}: 超过源文件 20MB 或 1600 万像素上限，可先压缩/裁剪后再调用"
        ),
        RegionError::File(ImageLoadError::Decode) => {
            format!("无法解码图片 {path}（支持 PNG/JPEG/GIF/WebP；可能是不支持的格式）")
        }
        RegionError::InvalidRegion => {
            "region 非法：要求 x1<x2 且 y1<y2（四整数 [x1,y1,x2,y2] 像素坐标）".to_string()
        }
        RegionError::OutOfBounds { width, height } => format!(
            "region 超出图片边界：图片实际尺寸 {width}x{height}。请给出 \
             0<=x1<x2<={width} 且 0<=y1<y2<={height} 的 region，或省略 region 分析全图"
        ),
    }
}

/// region 参数解析：缺省/null → None；须为恰好 4 个非负整数
fn parse_region(args: &Value) -> Result<Option<[u32; 4]>, ToolBlock> {
    let Some(v) = args.get("region").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let Some(arr) = v.as_array() else {
        return Err(deny(
            CODE_TOOL_ARGS,
            "region 须为 [x1,y1,x2,y2] 四整数数组（像素坐标）",
        ));
    };
    if arr.len() != 4 {
        return Err(deny(
            CODE_TOOL_ARGS,
            "region 须为恰好 4 个整数的数组 [x1,y1,x2,y2]",
        ));
    }
    let mut out = [0u32; 4];
    for (i, item) in arr.iter().enumerate() {
        match item.as_i64() {
            Some(n) if (0..=u32::MAX as i64).contains(&n) => out[i] = n as u32,
            _ => return Err(deny(CODE_TOOL_ARGS, "region 坐标须为非负整数")),
        }
    }
    Ok(Some(out))
}

/// 看图提示词（英文——提示词体系英文化；先逐字转录可见文本再回答问题，
/// 截图/表格/图表对转录 verbatim 要求）
fn describe_prompt(question: &str) -> String {
    let q = question.trim();
    let question_line = if q.is_empty() {
        "(no specific question — give the full description)"
    } else {
        q
    };
    format!(
        "Fully describe this image for someone who cannot see it: transcribe ALL visible \
         text verbatim (UI labels, chat messages, timestamps, table cells, chart axes), \
         describe layout and any charts/diagrams with their data. Then answer the question \
         below.\n\nQuestion: {question_line}"
    )
}

/// GLM 系视觉模型偶发把回答包在 <|begin_of_box|>...<|end_of_box|> 里，剥掉
fn strip_box_markers(s: &str) -> String {
    s.replace("<|begin_of_box|>", "")
        .replace("<|end_of_box|>", "")
        .trim()
        .to_string()
}

// ---------------------------------------------------------------------------
// ToolDef 导出
// ---------------------------------------------------------------------------

/// vision_analyze 工具定义（只读：看图不落盘不外发，全档自动；读授权在读审批层）
pub fn vision_analyze_def() -> ToolDef {
    ToolDef {
        name: "vision_analyze".into(),
        description: "Analyze an image so you can understand its content: the image is sent \
                      to the conversation model's vision channel, which returns a full text \
                      description (transcribes visible text verbatim, describes layout and \
                      charts) answering your question — the result IS the answer. Accepts a \
                      local path (absolute, ~/ or relative to the workspace): inbox \
                      attachments, pasted screenshots and saved images all work; optional \
                      region [x1,y1,x2,y2] crops in pixels (applied before scaling, keeps \
                      full resolution) to inspect detail. IMPORTANT: this is the ONLY \
                      supported way to understand image content — do NOT install OCR \
                      libraries or write your own OCR script as a substitute; if this tool \
                      fails, tell the user instead of attempting workarounds."
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Image file path (absolute, ~/ or relative to the workspace)"},
                "question": {"type": "string", "description": "What you want to learn from the image (sent with the image as the analysis purpose)"},
                "region": {"type": "array", "items": {"type": "integer"}, "minItems": 4, "maxItems": 4, "description": "Optional crop [x1,y1,x2,y2] in pixels (left-top / right-bottom; applied before scaling)"}
            },
            "required": ["path", "question"]
        }),
        risk: RiskLevel::Low,
        category: bbrt_sec::gate::ActionCategory::ReadOnly,
    }
}

// ---------------------------------------------------------------------------
// 单元测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn region解析_缺省null合法四元组与非法形态() {
        assert_eq!(parse_region(&json!({})).unwrap(), None);
        assert_eq!(parse_region(&json!({"region": null})).unwrap(), None);
        assert_eq!(
            parse_region(&json!({"region": [1, 2, 3, 4]})).unwrap(),
            Some([1, 2, 3, 4])
        );
        assert!(parse_region(&json!({"region": [1, 2, 3]})).is_err());
        assert!(parse_region(&json!({"region": [1, 2, 3, -4]})).is_err());
        assert!(parse_region(&json!({"region": "0,0,1,1"})).is_err());
    }

    #[test]
    fn 提示词_空问题给全量描述兜底() {
        assert!(describe_prompt("").contains("no specific question"));
        assert!(describe_prompt("  ").contains("no specific question"));
        assert!(describe_prompt("图里有几根柱子？").contains("图里有几根柱子？"));
    }

    #[test]
    fn box标记剥离() {
        assert_eq!(
            strip_box_markers("<|begin_of_box|>答案 A<|end_of_box|>"),
            "答案 A"
        );
        assert_eq!(strip_box_markers("普通描述"), "普通描述");
    }
}
