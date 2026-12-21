//! vision_analyze：图片识别工具（转述路径，2026-12-02 参考 change-my-life/hermes
//! 同名工具）。
//!
//! 图片字节经 [`bbrt_session::attachments`] 现成管线（20MB/16MP 上限 → 可选
//! region 裁剪 → 1568 最长边缩放 → 铺白 → JPEG → data URL）后，与主 Agent 写的
//! **完整看图指令**（`question` 原样下发，harness 不加固定模板；留空回落全量
//! 描述——2026-12-04 用户拍板：提示词由主模型按当时情景自己定）组成单条多模态
//! user 消息（形态与会话附带图完全一致），发给**会话当前模型**（set_session_model
//! 登记表路由，缺省回本地默认模型——与主对话同脑，用户切的模型就是看图的模型）做
//! 一次独立调用（显式关思考），回复文字作为工具结果回流主对话。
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

        let req = vision_request(model, &describe_prompt(&question), data_url);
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
                "视觉模型返回空描述（模型不支持图片输入时向用户说明，勿重试工作区外手段）",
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

/// 看图请求：单条多模态 user 消息（指令 + 图片；无 system——与
/// VisionState::user_content 同形态，image_url 内容块按 OpenAI 形态直发上游）、无工具
fn vision_request(model: &str, prompt: &str, data_url: String) -> ChatRequest {
    ChatRequest {
        model: model.to_string(),
        messages: vec![ChatMessage {
            role: "user".into(),
            content: MessageContent::Parts(vec![
                ContentPart::Text {
                    text: prompt.to_string(),
                },
                ContentPart::ImageUrl {
                    image_url: ImageUrl { url: data_url },
                },
            ]),
            tool_calls: vec![],
            tool_call_id: None,
            reasoning_content: None,
        }],
        tools: vec![],
        // 显式关思考（2026-12-04）：此前 None=字段不上 wire=上游默认，本地默认模型
        // 默认开思考——与 12-02 压缩摘要踩过的同一个坑（见 loop_runner::chat_text），
        // 一次看图要先等整段推理。转录/问答用不上推理。不认识 thinking 字段的上游
        // 回 400 时由客户端的请求体自适应去掉该字段重发（按供应商+地址+模型记住）
        thinking: bbrt_aigw::ThinkingIntent::Off,
    }
}

/// question 留空时的全量描述兜底文案（先逐字转录可见文本再描述——截图/表格/
/// 图表对转录 verbatim 要求）
const FULL_DESCRIPTION_PROMPT: &str = "Fully describe this image for someone who cannot \
     see it: transcribe ALL visible text verbatim (UI labels, chat messages, timestamps, \
     table cells, chart axes), describe layout and any charts/diagrams with their data.";

/// 看图指令（2026-12-04 用户拍板：由主模型自己定）：question 就是完整指令，
/// **原样**下发——harness 不加固定前后缀。表格照片要逐格转录、报错弹窗只要
/// 一句原文、设计稿要布局配色，只有主 Agent 知道当时要什么；原固定模板「先
/// 全量描述再回答」（沿袭自参考项目 hermes-agent 的旧模板）让窄问题也等长
/// 回答。怎么写指令由工具 description 约束主模型；question 留空才回落全量描述
fn describe_prompt(question: &str) -> String {
    let q = question.trim();
    if q.is_empty() {
        FULL_DESCRIPTION_PROMPT.to_string()
    } else {
        q.to_string()
    }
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
        description: "Analyze an image so you can understand its content: the image and \
                      your question are sent to the conversation model's vision channel, \
                      and its reply comes back as this tool's result — the result IS the \
                      answer. Your question is passed to the vision model as-is, as its \
                      complete instruction (nothing is added), so write it as a complete \
                      instruction for a model that cannot see the image: say exactly what \
                      to report — for example 'quote the exact error text in the dialog', \
                      'transcribe every row of this table into markdown', 'describe the \
                      layout and colors' — and ask for verbatim transcription whenever you \
                      need exact text. Leave the question empty to get a full description \
                      instead (all visible text transcribed, layout and charts). Accepts a \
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
                "question": {"type": "string", "description": "Complete instruction for the vision model — sent with the image as-is, nothing is added; empty = full description of the image"},
                "region": {"type": "array", "items": {"type": "integer"}, "minItems": 4, "maxItems": 4, "description": "Optional crop [x1,y1,x2,y2] in pixels (left-top / right-bottom; applied before scaling)"}
            },
            "required": ["path", "question"]
        }),
        risk: RiskLevel::Low,
        category: bbrt_sec::gate::ActionCategory::ReadOnly,
        read_only: true,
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

    /// 提示词由主模型定（2026-12-04）：question 原样下发、不加任何前后缀；
    /// 留空才回落全量描述兜底
    #[test]
    fn 提示词_问题原样下发_空问题回落全量描述() {
        assert_eq!(
            describe_prompt("引用弹窗里的报错原文"),
            "引用弹窗里的报错原文"
        );
        assert_eq!(
            describe_prompt("  transcribe every row  "),
            "transcribe every row"
        );
        assert_eq!(describe_prompt(""), FULL_DESCRIPTION_PROMPT);
        assert_eq!(describe_prompt("   "), FULL_DESCRIPTION_PROMPT);
        assert!(FULL_DESCRIPTION_PROMPT.contains("transcribe ALL visible text verbatim"));
    }

    /// 看图请求形态：单条多模态 user 消息（指令原文 + 图片）、无工具、显式关思考
    /// （此前 None=字段不上 wire=上游默认开思考）
    #[test]
    fn 看图请求_单条多模态消息_无工具_显式关思考() {
        let req = vision_request(
            "p:9:glm-4.5v",
            "什么颜色？",
            "data:image/jpeg;base64,AAA".into(),
        );
        assert_eq!(req.model, "p:9:glm-4.5v");
        assert!(req.tools.is_empty());
        assert_eq!(req.thinking, bbrt_aigw::ThinkingIntent::Off);
        assert_eq!(req.messages.len(), 1);
        assert_eq!(req.messages[0].role, "user");
        assert!(req.messages[0].tool_calls.is_empty());
        let MessageContent::Parts(parts) = &req.messages[0].content else {
            panic!("应为 Parts: {:?}", req.messages[0].content);
        };
        assert!(matches!(
            &parts[0],
            ContentPart::Text { text } if text == "什么颜色？"
        ));
        assert!(matches!(
            &parts[1],
            ContentPart::ImageUrl { image_url }
                if image_url.url == "data:image/jpeg;base64,AAA"
        ));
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
