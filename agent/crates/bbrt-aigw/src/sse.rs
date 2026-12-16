//! SSE 流解析（D11 §2.7：SSE 流解析 → stream.delta）。
//!
//! 消费 `text/event-stream` 响应体，产出 [`StreamEvent`]：
//! - OpenAI 形态 chunk：`choices[0].delta.content` → [`StreamEvent::TextDelta`]；
//!   思考增量 → [`StreamEvent::ReasoningDelta`]；
//!   `delta.tool_calls[{index,id,function:{name,arguments}}] →
//!   [`StreamEvent::ToolCallBegin`] / [`StreamEvent::ToolCallDelta`]；
//!   `finish_reason` 与 `usage`（可能在最后一个 chunk，也可能在独立的 usage 终帧）
//!   汇总为 [`StreamEvent::Done`]（缺省 usage=0）。
//! - `[DONE]` 哨兵终止；SSE 规范语义：`:` 开头注释/心跳行忽略、一个事件内多个
//!   `data:` 行以 `\n` 拼接、其它字段（event/id/retry）忽略（前向兼容）。
//! - `:` 开头注释行产出 [`StreamEvent::KeepAlive`]（不关心者忽略）。
//! - 流中错误帧（`{"error":{"code":"1305","message":"…"}}`、`{"error":"…"}`、扁平
//!   `{code,message}` 三种形态）→ 经 [`classify_stream_error_for`] 归类报错。
//! - `finish_reason` 为内容过滤类 → 归「内容被安全策略拦截」，不当协议错误。
//! - 事件产出后任何读失败/响应体结束但无 [DONE] 与 finish_reason →
//!   [`AigwError::StreamInterrupted`]（载荷区分空闲超时/连接重置/提前关闭/缺结束
//!   标记/本地取消；本 crate 不重放，重试归调用方策略）。
//!
//! # 解析器是通用引擎，供应商习惯来自画像（2026-12-07 供应商适配层）
//! - **思考字段**：各家叫法不同（`reasoning_content` / `reasoning` / `thinking`），按
//!   画像给的字段名顺序取；
//! - **`<think>` 标签**：没配思考解析器的自托管服务把思考混在正文里，画像开了开关
//!   就拆成思考事件；
//! - **工具调用分片归一**：每个逻辑调用恰好一次 Begin、且 Begin 先于它的参数片段。
//!   下游三个消费方不必各自防御上游的分片脾气；
//! - **结束原因**：先查画像的别名表，再查全局兜底表；没见过的取值按正常结束收口
//!   并留一行日志（此前当成协议错误掐断回合）。
//!
//! v0.1 只取 `choices[0]`（D11 stream.delta 单通道）。

use std::collections::{HashMap, VecDeque};
use std::io::Read;

use serde::Deserialize;

use crate::classify::{classify_stream_error_for, parse_upstream_error, ErrorKind};
use crate::error::{AigwError, StreamBreak};
use crate::http::BodyReader;
use crate::profile::{self, CodeRule, FinishRule, ProviderProfile};
use crate::toolname::ToolNameMap;
use crate::types::{FinishReason, StreamEvent, Usage};

/// 流解析要知道的供应商习惯（取自画像）
#[derive(Debug, Clone, Copy)]
pub(crate) struct StreamRules {
    /// 思考内容可能出现的 delta 字段名（按序取第一个非空的）
    reasoning_keys: &'static [&'static str],
    /// 正文里的 `<think>…</think>` 拆成思考事件
    think_tags: bool,
    /// 画像里的结束原因别名（先于全局兜底表）
    finish: &'static [(&'static str, FinishRule)],
    /// 画像里的错误码表（流中错误帧归类用）
    codes: &'static [CodeRule],
}

impl Default for StreamRules {
    /// 没给画像 = 通用兼容（三个思考字段名都认、拆 think 标签）
    fn default() -> Self {
        Self::from(profile::generic())
    }
}

impl From<&'static ProviderProfile> for StreamRules {
    fn from(p: &'static ProviderProfile) -> Self {
        Self {
            reasoning_keys: p.reasoning_keys,
            think_tags: p.think_tags,
            finish: p.finish_reasons,
            codes: p.error_codes,
        }
    }
}

/// 结束原因的全局兜底归一表：各 OpenAI 兼容端点文档里出现过的取值。画像里的别名
/// 表优先于它
const FINISH_RULES: &[(&str, FinishRule)] = &[
    ("stop", FinishRule::Stop),
    ("stop_sequence", FinishRule::Stop),
    ("end_turn", FinishRule::Stop),
    ("completed", FinishRule::Stop),
    ("tool_calls", FinishRule::ToolCalls),
    ("function_call", FinishRule::ToolCalls),
    ("tool_use", FinishRule::ToolCalls),
    ("length", FinishRule::Length),
    ("max_tokens", FinishRule::Length),
    ("max_output_tokens", FinishRule::Length),
    ("content_filter", FinishRule::ContentBlocked),
    ("sensitive", FinishRule::ContentBlocked),
    ("refusal", FinishRule::ContentBlocked),
    ("guardrail_intervened", FinishRule::ContentBlocked),
    ("content_filtered", FinishRule::ContentBlocked),
];

/// OpenAI 兼容 SSE chunk（wire 形态，snake_case 按 OpenAI 实际字段解析）。
#[derive(Debug, Deserialize)]
struct ChatChunkDto {
    /// 上游实际模型名（OpenAI 每个 chunk 顶层都带；D36 捕获后供客户端解析上下文上限）
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    choices: Vec<ChoiceDto>,
    /// usage 终帧可能在最后 chunk 内，也可能是独立的 usage 帧（无 choices）。
    #[serde(default)]
    usage: Option<UsageDto>,
    /// 把 usage 放在**顶层**的形态（prompt_tokens/completion_tokens；旧公司网关的
    /// 终帧就是这样）——作为兜底解析；cached_tokens 预留同名字段前向兼容。
    #[serde(default)]
    prompt_tokens: Option<usize>,
    #[serde(default)]
    completion_tokens: Option<usize>,
    #[serde(default)]
    cached_tokens: Option<usize>,
    /// 流中错误帧：`{"error":{…}}` 对象或 `{"error":"…"}` 字符串
    #[serde(default)]
    error: Option<serde_json::Value>,
    /// 扁平错误帧：`{"code":"1305","message":"…"}`（无 error 键）
    #[serde(default)]
    code: Option<serde_json::Value>,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ChoiceDto {
    #[serde(default)]
    index: usize,
    #[serde(default)]
    delta: Option<DeltaDto>,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct DeltaDto {
    #[serde(default)]
    content: Option<String>,
    /// 思考增量的三种叫法（取哪个由画像决定，见 [`StreamRules::reasoning_keys`]）：
    /// `reasoning_content`（智谱、DeepSeek、通义、Kimi 等）、`reasoning`（vLLM 新版、
    /// Ollama）、`thinking`（Ollama 原生）
    #[serde(default)]
    reasoning_content: Option<String>,
    #[serde(default)]
    reasoning: Option<String>,
    #[serde(default)]
    thinking: Option<String>,
    #[serde(default)]
    tool_calls: Vec<ToolCallDeltaDto>,
}

#[derive(Debug, Deserialize)]
struct ToolCallDeltaDto {
    #[serde(default)]
    index: usize,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: Option<FunctionDeltaDto>,
}

#[derive(Debug, Deserialize)]
struct FunctionDeltaDto {
    #[serde(default)]
    name: Option<String>,
    /// 参数 JSON 增量（流式逐段拼接）。
    #[serde(default)]
    arguments: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct UsageDto {
    #[serde(default)]
    prompt_tokens: Option<usize>,
    #[serde(default)]
    completion_tokens: Option<usize>,
    /// OpenAI 风格：`prompt_tokens_details.cached_tokens`
    #[serde(default)]
    prompt_tokens_details: Option<PromptTokensDetailsDto>,
    /// DeepSeek 风格：`prompt_cache_hit_tokens`
    #[serde(default)]
    prompt_cache_hit_tokens: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
struct PromptTokensDetailsDto {
    #[serde(default)]
    cached_tokens: Option<usize>,
}

impl UsageDto {
    /// 缓存命中 tokens（两种上游字段二选一；都没有=None=未知）
    fn cached_tokens(&self) -> Option<usize> {
        self.prompt_tokens_details
            .as_ref()
            .and_then(|d| d.cached_tokens)
            .or(self.prompt_cache_hit_tokens)
    }
}

fn finish_rule(reason: &str, profile: &[(&str, FinishRule)]) -> Option<FinishRule> {
    let reason = reason.trim().to_lowercase();
    profile
        .iter()
        .chain(FINISH_RULES.iter())
        .find(|(name, _)| *name == reason)
        .map(|(_, rule)| *rule)
}

/// finish_reason → FinishReason（画像别名表 → 全局兜底表；内容过滤类归「内容被安全
/// 策略拦截」而不是协议错误；没见过的取值按正常结束）
fn map_finish_reason(
    reason: &str,
    profile: &[(&str, FinishRule)],
) -> Result<FinishReason, AigwError> {
    match finish_rule(reason, profile) {
        Some(FinishRule::Stop) => Ok(FinishReason::Stop),
        Some(FinishRule::ToolCalls) => Ok(FinishReason::ToolCalls),
        Some(FinishRule::Length) => Ok(FinishReason::Length),
        Some(FinishRule::ContentBlocked) => Err(AigwError::local(
            ErrorKind::ContentBlocked,
            "输出被供应商安全策略过滤",
        )),
        Some(FinishRule::ContextOverflow) => Err(AigwError::local(
            ErrorKind::ContextOverflow,
            format!("超出模型上下文窗口（上游结束原因：{reason}）"),
        )),
        Some(FinishRule::Retryable) => Err(AigwError::local(
            ErrorKind::ServerError,
            format!("模型推理异常（上游结束原因：{reason}）"),
        )),
        // 没见过的取值：内容多半已经收完，按正常结束并留一行日志——不当协议错误
        // 把整个回合掐断（此前智谱的 network_error 就是这样被掐的）
        None => {
            eprintln!("[model] 未知的结束原因 {reason:?}，按正常结束处理");
            Ok(FinishReason::Stop)
        }
    }
}

/// 一个逻辑工具调用的槽位。上游分片在这里归一后再对外发 Begin / Delta
#[derive(Debug, Default)]
struct ToolSlot {
    id: String,
    name: String,
    /// 工具名还没到时先攒着的参数片段（Begin 晚到无法补发——下游会拿到没有工具名的调用）
    held: String,
    begun: bool,
}

const THINK_OPEN: &str = "<think>";
const THINK_CLOSE: &str = "</think>";

/// 上游工具名 → 内部名（没接映射表时原样返回）。写成自由函数是因为调用点还握着
/// `self.slots` 的可变借用——只能按字段拆借
fn native_tool_name(map: Option<&ToolNameMap>, wire: &str) -> String {
    match map {
        Some(map) => map.native_name(wire).into_owned(),
        None => wire.to_string(),
    }
}

/// 扣住缓冲末尾可能是不完整标签的开头（如 `<thi`、`</`），等下一片到齐再处理。
/// 返回（可处理的部分，扣住的部分）
fn hold_partial_tag(buf: &str) -> (&str, &str) {
    let cut = buf.char_indices().map(|(i, _)| i).find(|&i| {
        let tail = &buf[i..];
        THINK_OPEN.starts_with(tail) || THINK_CLOSE.starts_with(tail)
    });
    match cut {
        Some(i) => (&buf[..i], &buf[i..]),
        None => (buf, ""),
    }
}

/// SSE → StreamEvent 迭代器（同步阻塞，逐事件产出）。
pub(crate) struct SseEventIterator<R: Read> {
    reader: BodyReader<R>,
    rules: StreamRules,
    /// SSE 事件累积中的 data 行。
    data_lines: Vec<String>,
    /// 同一 chunk 拆出的多个事件（如并行工具调用）先入队再逐个产出。
    pending: VecDeque<StreamEvent>,
    finish: Option<FinishReason>,
    usage: Usage,
    /// 上游实际模型名（D36：随 Done 外发；同一流内后到的非空值覆盖先前的）
    model: Option<String>,
    saw_done: bool,
    done_emitted: bool,
    finished: bool,
    /// 工具调用槽位（下标即对外槽位序号）
    slots: Vec<ToolSlot>,
    /// 上游序号 → 槽位
    slot_of_upstream: HashMap<usize, usize>,
    /// `<think>` 拆分状态：None = 还没见过标签；Some(true) = 标签内；Some(false) = 标签外
    in_think: Option<bool>,
    /// 被扣住的正文尾巴（可能是半个标签）
    text_tail: String,
    /// 本次请求的工具名映射表（出站名 → 内部名）。None = 不还原（单元测试的裸流）
    tool_names: Option<std::sync::Arc<crate::toolname::ToolNameMap>>,
}

impl<R: Read> SseEventIterator<R> {
    /// 通用兼容习惯（没给画像时；生产路径都按画像解析）
    #[cfg(test)]
    pub(crate) fn new(reader: BodyReader<R>) -> Self {
        Self::with_rules(reader, StreamRules::default())
    }

    /// 按供应商画像解析
    pub(crate) fn with_rules(reader: BodyReader<R>, rules: StreamRules) -> Self {
        Self {
            reader,
            rules,
            data_lines: Vec::new(),
            pending: VecDeque::new(),
            finish: None,
            usage: Usage::default(),
            model: None,
            saw_done: false,
            done_emitted: false,
            finished: false,
            slots: Vec::new(),
            slot_of_upstream: HashMap::new(),
            in_think: None,
            text_tail: String::new(),
            tool_names: None,
        }
    }

    /// 接上本次请求的工具名映射表：上游回吐的是出站名（`mcp__corp__im_send`），
    /// `ToolCallBegin` 必须发内部名（`mcp.corp.im_send`）——下游注册表/门控/UI 都按
    /// 内部名认。映射走表不切分（见 `toolname.rs`）
    pub(crate) fn with_tool_names(
        mut self,
        names: std::sync::Arc<crate::toolname::ToolNameMap>,
    ) -> Self {
        self.tool_names = Some(names);
        self
    }

    /// 处理一个完整 SSE 事件的 data 载荷：解析 chunk 并更新汇总状态。
    /// 返回待产出事件（可能为空）。
    fn handle_payload(&mut self, payload: &str) -> Result<Vec<StreamEvent>, AigwError> {
        if payload == "[DONE]" {
            self.saw_done = true;
            return Ok(Vec::new());
        }
        let chunk: ChatChunkDto = serde_json::from_str(payload).map_err(|e| {
            AigwError::local(ErrorKind::Protocol, format!("SSE chunk 解析失败：{e}"))
        })?;
        let ChatChunkDto {
            model,
            choices,
            usage,
            prompt_tokens,
            completion_tokens,
            cached_tokens,
            error,
            code,
            message,
        } = chunk;
        // 流中错误帧：三种形态都交给分类器（按措辞归类、决定可否重发），不再静默吞。
        // 扁平形态须无 choices/usage 才算——正常 chunk 不会同时带 code 与 message
        let flat_error = error.is_none()
            && choices.is_empty()
            && usage.is_none()
            && message.as_deref().is_some_and(|m| !m.trim().is_empty())
            && code.is_some();
        if error.is_some() || flat_error {
            let parsed = parse_upstream_error(payload);
            return Err(AigwError::Rejected(classify_stream_error_for(
                &parsed.code,
                &parsed.message,
                self.rules.codes,
            )));
        }
        // D36：上游实际模型名（每个 chunk 都带；空串忽略）
        if let Some(m) = model {
            if !m.is_empty() {
                self.model = Some(m);
            }
        }
        let mut events = Vec::new();
        // v0.1 单 choice：只取 choices[0]
        if let Some(choice) = choices.into_iter().next() {
            let _ = choice.index; // 多 choice 场景 v0.1 不支持，index 恒按 0 处理
            if let Some(delta) = choice.delta {
                if let Some(content) = delta.content {
                    if !content.is_empty() {
                        self.push_text(&mut events, &content);
                    }
                }
                // 思考增量：按画像给的字段名顺序取第一个非空的（个别上游两个字段同时
                // 带，不能重复取）
                for key in self.rules.reasoning_keys {
                    let piece = match *key {
                        "reasoning_content" => delta.reasoning_content.as_deref(),
                        "reasoning" => delta.reasoning.as_deref(),
                        "thinking" => delta.thinking.as_deref(),
                        _ => None,
                    };
                    if let Some(piece) = piece.filter(|s| !s.is_empty()) {
                        events.push(StreamEvent::ReasoningDelta {
                            text: piece.to_string(),
                        });
                        break;
                    }
                }
                for tc in delta.tool_calls {
                    self.absorb_tool_delta(tc, &mut events);
                }
            }
            if let Some(reason) = choice.finish_reason {
                if !reason.is_empty() && self.finish.is_none() {
                    self.finish = Some(map_finish_reason(&reason, self.rules.finish)?);
                }
            }
        }
        // usage 终帧（可能在最后 chunk，也可能是独立帧）
        if let Some(u) = usage {
            self.usage = Usage {
                prompt_tokens: u.prompt_tokens.unwrap_or(0),
                completion_tokens: u.completion_tokens.unwrap_or(0),
                cached_tokens: u.cached_tokens(),
            };
        }
        // 把 usage 放顶层的形态（上游未回 usage 对象时的兜底）——
        // cached 只在不覆盖已有值的前提下采纳
        if let Some(p) = prompt_tokens {
            self.usage.prompt_tokens = p;
            if let Some(c) = completion_tokens {
                self.usage.completion_tokens = c;
            }
            if cached_tokens.is_some() {
                self.usage.cached_tokens = cached_tokens;
            }
        }
        Ok(events)
    }

    /// 正文增量入队。画像开了 think 标签拆分时，先扣住末尾可能是不完整标签的部分
    fn push_text(&mut self, events: &mut Vec<StreamEvent>, text: &str) {
        if !self.rules.think_tags {
            events.push(StreamEvent::TextDelta {
                text: text.to_string(),
            });
            return;
        }
        self.text_tail.push_str(text);
        let (ready, held) = hold_partial_tag(&self.text_tail);
        let (ready, held) = (ready.to_string(), held.to_string());
        self.text_tail.clear();
        self.text_tail.push_str(&held);
        self.split_think(&ready, events);
    }

    /// `<think>…</think>` 拆分：标签内的归思考、标签外的归正文。没见过标签前一律当正文
    fn split_think(&mut self, text: &str, events: &mut Vec<StreamEvent>) {
        let mut rest = text;
        loop {
            let (tag, enter) = if self.in_think == Some(true) {
                (THINK_CLOSE, false)
            } else {
                (THINK_OPEN, true)
            };
            match rest.find(tag) {
                Some(at) => {
                    let (before, after) = rest.split_at(at);
                    self.emit_piece(before, events);
                    self.in_think = Some(enter);
                    rest = &after[tag.len()..];
                }
                None => {
                    self.emit_piece(rest, events);
                    return;
                }
            }
        }
    }

    fn emit_piece(&self, piece: &str, events: &mut Vec<StreamEvent>) {
        if piece.is_empty() {
            return;
        }
        if self.in_think == Some(true) {
            events.push(StreamEvent::ReasoningDelta {
                text: piece.to_string(),
            });
        } else {
            events.push(StreamEvent::TextDelta {
                text: piece.to_string(),
            });
        }
    }

    /// 收尾前处理被扣住的正文尾巴（流已结束，不会有下一片来补全标签）
    fn flush_text_tail(&mut self, events: &mut Vec<StreamEvent>) {
        if self.text_tail.is_empty() {
            return;
        }
        let tail = std::mem::take(&mut self.text_tail);
        self.split_think(&tail, events);
    }

    /// 吃一片工具调用增量，归一成「每个逻辑调用恰好一次 Begin、且 Begin 先于它的
    /// 参数片段」。上游的几种脾气都在这里抹平，下游三个消费方不必各自防御：
    /// - 后续分片重复带 id / name：不重复发 Begin（此前每带一次 id 就当一次新调用，
    ///   下游会清空已累积的参数）；
    /// - 同一个序号换了 id（Ollama 对一批并行调用复用序号）：新的逻辑调用，另给槽位；
    /// - 参数片段先于 id 到达：先建槽位，不丢参数；
    /// - name 晚于参数到达：参数先攒着，name 到了再发 Begin。
    fn absorb_tool_delta(&mut self, tc: ToolCallDeltaDto, events: &mut Vec<StreamEvent>) {
        let upstream_index = tc.index;
        let id = tc.id.filter(|s| !s.is_empty());
        let (name, args) = match tc.function {
            Some(f) => (
                f.name.filter(|s| !s.is_empty()),
                f.arguments.filter(|s| !s.is_empty()),
            ),
            None => (None, None),
        };
        // 还没有 id 的槽位（参数先于 id 到达）认下后到的 id，不算新调用
        let is_new_call = match (&id, self.slot_of_upstream.get(&upstream_index)) {
            // 同一序号换了 id = 新的逻辑调用
            (Some(id), Some(slot)) => {
                !self.slots[*slot].id.is_empty() && self.slots[*slot].id != *id
            }
            (Some(_), None) => true,
            (None, _) => false,
        };
        let slot_at = if is_new_call {
            let at = self.slots.len();
            self.slots.push(ToolSlot {
                id: id.clone().unwrap_or_default(),
                ..Default::default()
            });
            self.slot_of_upstream.insert(upstream_index, at);
            at
        } else if let Some(at) = self.slot_of_upstream.get(&upstream_index) {
            *at
        } else {
            // 参数片段先于任何 id 到达：先建一个无名槽位
            let at = self.slots.len();
            self.slots.push(ToolSlot::default());
            self.slot_of_upstream.insert(upstream_index, at);
            at
        };
        let slot = &mut self.slots[slot_at];
        // 首个分片没带、后面才到的 id
        if slot.id.is_empty() {
            if let Some(id) = &id {
                slot.id = id.clone();
            }
        }
        if let Some(n) = name {
            slot.name = n;
        }
        let Some(args) = args else { return };
        if slot.name.is_empty() && !slot.begun {
            // 工具名还没到：先攒着（Begin 晚到无法补发）
            slot.held.push_str(&args);
            return;
        }
        let out = slot_at;
        if !slot.begun {
            slot.begun = true;
            let (id, wire, held) = (
                slot.id.clone(),
                std::mem::take(&mut slot.name),
                std::mem::take(&mut slot.held),
            );
            let name = native_tool_name(self.tool_names.as_deref(), &wire);
            events.push(StreamEvent::ToolCallBegin {
                index: out,
                id,
                name,
            });
            // 工具名没到时攒下的参数片段先于本片发出（保持到达顺序）
            if !held.is_empty() {
                events.push(StreamEvent::ToolCallDelta {
                    index: out,
                    args_delta: held,
                });
            }
        }
        events.push(StreamEvent::ToolCallDelta {
            index: out,
            args_delta: args,
        });
    }

    /// 流结束：还没发 Begin 的槽位补发（始终没等到工具名的在这里以空名发出，攒着的
    /// 参数一并给出——不丢调用）
    fn flush_tool_slots(&mut self, events: &mut Vec<StreamEvent>) {
        for (out, slot) in self.slots.iter_mut().enumerate() {
            if slot.begun {
                continue;
            }
            slot.begun = true;
            let (id, wire, held) = (
                std::mem::take(&mut slot.id),
                std::mem::take(&mut slot.name),
                std::mem::take(&mut slot.held),
            );
            events.push(StreamEvent::ToolCallBegin {
                index: out,
                id,
                name: native_tool_name(self.tool_names.as_deref(), &wire),
            });
            if !held.is_empty() {
                events.push(StreamEvent::ToolCallDelta {
                    index: out,
                    args_delta: held,
                });
            }
        }
    }

    /// 出错收口：迭代到此为止（之后的 next 恒为 None）
    fn fail(&mut self, e: AigwError) -> AigwError {
        self.finished = true;
        self.done_emitted = true;
        e
    }

    /// 收尾：[DONE] 或 body 结束时产出 Done；既无 [DONE] 也无 finish_reason 则判为断流。
    /// 扣住的正文尾巴与未发 Begin 的工具调用先补发，Done 排在它们之后
    fn emit_done(&mut self) -> Option<Result<StreamEvent, AigwError>> {
        if !self.finished {
            self.finished = true;
            let mut tail = Vec::new();
            self.flush_text_tail(&mut tail);
            self.flush_tool_slots(&mut tail);
            self.pending.extend(tail);
        }
        if let Some(ev) = self.pending.pop_front() {
            return Some(Ok(ev));
        }
        if self.done_emitted {
            return None;
        }
        self.done_emitted = true;
        if self.saw_done || self.finish.is_some() {
            let finish = self.finish.take().unwrap_or(FinishReason::Stop);
            Some(Ok(StreamEvent::Done {
                finish,
                usage: self.usage,
                model: self.model.take(),
            }))
        } else {
            // 响应体结束但流未正常终止（无 [DONE]、无 finish_reason）→ 断流
            Some(Err(AigwError::StreamInterrupted(
                StreamBreak::EndedWithoutDone,
            )))
        }
    }
}

impl<R: Read> Iterator for SseEventIterator<R> {
    type Item = Result<StreamEvent, AigwError>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(ev) = self.pending.pop_front() {
            return Some(Ok(ev));
        }
        // 收尾中（已见到 [DONE] 或 body 已结束）：补发的事件出完后由 emit_done 给出
        // 收尾事件；出过错则它直接给出 None
        if self.finished {
            return self.emit_done();
        }
        loop {
            match self.reader.read_line() {
                Ok(Some(raw)) => {
                    // 行内容含行终止符：SSE 字段解析前剥掉 \r\n（data 载荷不应包含终止符）
                    let line = raw.trim_end_matches(['\r', '\n']);
                    if line.is_empty() {
                        // 事件分隔符：分发累积的 data
                        if self.data_lines.is_empty() {
                            continue;
                        }
                        let payload = std::mem::take(&mut self.data_lines).join("\n");
                        match self.handle_payload(&payload) {
                            Ok(events) => self.pending.extend(events),
                            Err(e) => return Some(Err(self.fail(e))),
                        }
                        if self.saw_done {
                            return self.emit_done();
                        }
                        if let Some(ev) = self.pending.pop_front() {
                            return Some(Ok(ev));
                        }
                        continue;
                    }
                    if line.starts_with(':') {
                        // 注释行 / 心跳行：对外产出 KeepAlive（调用方据此在等待期
                        // 获得检查点；无需关心者忽略）
                        return Some(Ok(StreamEvent::KeepAlive));
                    }
                    if let Some(rest) = line.strip_prefix("data:") {
                        // SSE 规范：冒号后仅剥一个空格
                        self.data_lines
                            .push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
                    }
                    // 其余字段（event:/id:/retry:）忽略——前向兼容
                }
                Ok(None) => return self.emit_done(),
                Err(e) => return Some(Err(self.fail(e))),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试用内存 reader：每次 read 最多 max 字节，驱动跨边界解析。
    struct ChunksReader {
        data: Vec<u8>,
        pos: usize,
        max: usize,
    }

    impl ChunksReader {
        fn new(data: &[u8], max: usize) -> Self {
            Self {
                data: data.to_vec(),
                pos: 0,
                max,
            }
        }
    }

    impl Read for ChunksReader {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            if self.pos >= self.data.len() {
                return Ok(0);
            }
            let n = out.len().min(self.max).min(self.data.len() - self.pos);
            out[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    type Ev = Result<StreamEvent, AigwError>;

    /// 把一段 SSE 文本喂给迭代器（EOF body 模式），收集全部产出。
    fn run_sse(body: &str, max_read: usize) -> Vec<Ev> {
        let reader = BodyReader::new(ChunksReader::new(body.as_bytes(), max_read));
        let mut reader = reader;
        reader.set_mode(crate::http::BodyMode::Eof);
        SseEventIterator::new(reader).collect()
    }

    fn ok_events(events: Vec<Ev>) -> Vec<StreamEvent> {
        events
            .into_iter()
            .map(|e| e.expect("应为 Ok 事件"))
            .collect()
    }

    /// OpenAI 形态文本流：心跳行产出 KeepAlive、delta.content 增量、其余 SSE 字段
    /// （event/id）忽略、[DONE] 终止、usage 汇总。
    #[test]
    fn parses_text_stream_with_done_and_usage() {
        let body = concat!(
            ": stream open heartbeat\n",
            "\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"你\"},\"finish_reason\":null}]}\n",
            "\n",
            "event: message\n",
            "id: 42\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"好\"},\"finish_reason\":null}]}\n",
            "\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":7}}\n",
            "\n",
            "data: [DONE]\n",
            "\n",
        );
        for max in [1, 3, 4096] {
            let events = ok_events(run_sse(body, max));
            assert_eq!(
                events,
                vec![
                    StreamEvent::KeepAlive,
                    StreamEvent::TextDelta {
                        text: "你".to_string()
                    },
                    StreamEvent::TextDelta {
                        text: "好".to_string()
                    },
                    StreamEvent::Done {
                        finish: FinishReason::Stop,
                        usage: Usage {
                            prompt_tokens: 11,
                            completion_tokens: 7,
                            cached_tokens: None,
                        },
                        model: None,
                    },
                ],
                "max_read={max}"
            );
        }
    }

    /// 工具调用流：首帧 Begin（index+id+name），后续参数增量 Delta。
    #[test]
    fn parses_tool_call_begin_and_deltas() {
        let body = concat!(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call-1\",\"type\":\"function\",\"function\":{\"name\":\"read_file\",\"arguments\":\"\"}}]},\"finish_reason\":null}]}\n",
            "\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"{\\\"pa\"}}]},\"finish_reason\":null}]}\n",
            "\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"th\\\":\\\"a.rs\\\"}\"}}]},\"finish_reason\":null}]}\n",
            "\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n",
            "\n",
            "data: [DONE]\n",
            "\n",
        );
        let events = ok_events(run_sse(body, 8));
        assert_eq!(
            events,
            vec![
                StreamEvent::ToolCallBegin {
                    index: 0,
                    id: "call-1".to_string(),
                    name: "read_file".to_string()
                },
                StreamEvent::ToolCallDelta {
                    index: 0,
                    args_delta: "{\"pa".to_string()
                },
                StreamEvent::ToolCallDelta {
                    index: 0,
                    args_delta: "th\":\"a.rs\"}".to_string()
                },
                StreamEvent::Done {
                    finish: FinishReason::ToolCalls,
                    usage: Usage::default(),
                    model: None,
                },
            ]
        );
    }

    /// usage 终帧独立于 finish chunk（docs/19 §4.1-⑦：结束帧后附 usage 终帧再 [DONE]）。
    #[test]
    fn usage_terminal_frame_after_finish_chunk() {
        let body = concat!(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n",
            "\n",
            "data: {\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":2}}\n",
            "\n",
            "data: [DONE]\n",
            "\n",
        );
        let events = ok_events(run_sse(body, 4));
        assert_eq!(
            events,
            vec![
                StreamEvent::TextDelta {
                    text: "ok".to_string()
                },
                StreamEvent::Done {
                    finish: FinishReason::Stop,
                    usage: Usage {
                        prompt_tokens: 5,
                        completion_tokens: 2,
                        cached_tokens: None,
                    },
                    model: None,
                },
            ]
        );
    }

    /// 一个事件内多个 data: 行按 SSE 规范以 \n 拼接（pretty-printed JSON chunk）。
    #[test]
    fn multiple_data_lines_join_into_one_payload() {
        let body = concat!(
            "data: {\n",
            "data:   \"choices\": [\n",
            "data:     {\"delta\": {\"content\": \"多行\"}}\n",
            "data:   ]\n",
            "data: }\n",
            "\n",
            "data: [DONE]\n",
            "\n",
        );
        let events = ok_events(run_sse(body, 2));
        assert_eq!(
            events,
            vec![
                StreamEvent::TextDelta {
                    text: "多行".to_string()
                },
                StreamEvent::Done {
                    finish: FinishReason::Stop,
                    usage: Usage::default(),
                    model: None,
                },
            ]
        );
    }

    /// finish_reason 三种映射；内容过滤归安全拦截；未知值按正常结束收口。
    #[test]
    fn finish_reason_mapping_and_unknown_tolerated() {
        for (wire, expect) in [
            ("stop", FinishReason::Stop),
            ("tool_calls", FinishReason::ToolCalls),
            ("length", FinishReason::Length),
        ] {
            let body = format!(
                "data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"{wire}\"}}]}}\n\ndata: [DONE]\n\n"
            );
            let events = ok_events(run_sse(&body, 16));
            assert_eq!(
                events.last(),
                Some(&StreamEvent::Done {
                    finish: expect,
                    usage: Usage::default(),
                    model: None,
                })
            );
        }

        let bad = "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"content_filter\"}]}\n\n";
        let events = run_sse(bad, 16);
        assert_eq!(
            events[0].as_ref().unwrap_err().kind(),
            ErrorKind::ContentBlocked,
            "内容过滤应归安全拦截：{events:?}"
        );

        // 没见过的取值：内容已经收完，按正常结束收口（此前当成协议错误掐断整个回合）
        let unknown = "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"mystery\"}]}\n\ndata: [DONE]\n\n";
        let events = ok_events(run_sse(unknown, 16));
        assert_eq!(
            events,
            vec![StreamEvent::Done {
                finish: FinishReason::Stop,
                usage: Usage::default(),
                model: None
            }]
        );
    }

    /// 非法 JSON 载荷 → 协议类别（不重试）；随后迭代终止。
    #[test]
    fn invalid_json_payload_is_protocol_error() {
        let events = run_sse("data: {broken\n\n", 16);
        let err = events[0].as_ref().unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Protocol);
        assert!(!err.is_retryable());
    }

    /// 流中错误帧三种形态都归类报错（不再静默吞成「零正文正常收口」）：
    /// 嵌套对象 / 字符串 / 扁平 {code,message}
    #[test]
    fn stream_error_frames_are_classified() {
        let nested = run_sse(
            "data: {\"error\":{\"code\":\"1305\",\"message\":\"您当前使用该 API 的频率过高\"}}\n\n",
            8,
        );
        let err = nested[0].as_ref().unwrap_err();
        assert_eq!(err.kind(), ErrorKind::RateLimit);
        assert!(err.is_retryable());
        assert!(err.to_string().contains("频率过高"), "{err}");

        let flat = run_sse(
            "data: {\"code\":\"1113\",\"message\":\"余额不足，请充值\"}\n\n",
            8,
        );
        let err = flat[0].as_ref().unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Billing);
        assert!(!err.is_retryable());

        let string = run_sse("data: {\"error\":\"Invalid API key\"}\n\n", 8);
        assert_eq!(string[0].as_ref().unwrap_err().kind(), ErrorKind::Auth);
    }

    /// 正常 chunk 不会被误判成扁平错误帧：带 choices 的 chunk 即使有 message 字段
    /// 也是正常数据
    #[test]
    fn normal_chunk_is_not_mistaken_for_error_frame() {
        let body = "data: {\"id\":\"x\",\"message\":\"ok\",\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\ndata: [DONE]\n\n";
        let events = run_sse(body, 16);
        assert!(events[0].is_ok(), "{events:?}");
    }

    /// body 结束但无 [DONE]/finish_reason（EOF 断流）→ StreamInterrupted；
    /// 已产出的增量事件保留在前面。
    #[test]
    fn eof_without_done_is_stream_interrupted() {
        let events = run_sse(
            "data: {\"choices\":[{\"delta\":{\"content\":\"部分\"}}]}\n\n",
            16,
        );
        assert_eq!(events.len(), 2);
        assert_eq!(
            events[0],
            Ok(StreamEvent::TextDelta {
                text: "部分".to_string()
            })
        );
        assert!(matches!(
            &events[1],
            Err(AigwError::StreamInterrupted(StreamBreak::EndedWithoutDone))
        ));
        // 迭代器在错误后终止：半行残留（无 data: 前缀）不产出事件，EOF 收尾即断流错误
        let reader = BodyReader::new(ChunksReader::new(b"garbage no newline", 4));
        let mut reader = reader;
        reader.set_mode(crate::http::BodyMode::Eof);
        let mut it = SseEventIterator::new(reader);
        assert!(matches!(
            it.next(),
            Some(Err(AigwError::StreamInterrupted(
                StreamBreak::EndedWithoutDone
            )))
        ));
        assert!(it.next().is_none());
    }

    /// [DONE] 缺失 finish_reason 时按 Stop 收尾（宽容），usage 缺省 0。
    #[test]
    fn done_without_finish_reason_defaults_to_stop() {
        let events = ok_events(run_sse("data: [DONE]\n\n", 16));
        assert_eq!(
            events,
            vec![StreamEvent::Done {
                finish: FinishReason::Stop,
                usage: Usage::default(),
                model: None,
            }]
        );
    }

    /// D36：上游 chunk 的 model + usage.prompt_tokens_details.cached_tokens
    /// → Done.model / Usage.cached_tokens（客户端解析上下文上限/缓存命中率）。
    #[test]
    fn captures_model_and_cached_tokens_from_upstream() {
        let body = concat!(
            "data: {\"model\":\"glm-4.6\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n",
            "\n",
            "data: {\"model\":\"glm-4.6\",\"choices\":[],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":5,\"prompt_tokens_details\":{\"cached_tokens\":80}}}\n",
            "\n",
            "data: [DONE]\n",
            "\n",
        );
        let events = ok_events(run_sse(body, 4));
        assert_eq!(
            events,
            vec![
                StreamEvent::TextDelta {
                    text: "ok".to_string()
                },
                StreamEvent::Done {
                    finish: FinishReason::Stop,
                    usage: Usage {
                        prompt_tokens: 100,
                        completion_tokens: 5,
                        cached_tokens: Some(80),
                    },
                    model: Some("glm-4.6".to_string()),
                },
            ]
        );
    }

    /// D36：DeepSeek 风格 `prompt_cache_hit_tokens` 同样识别为缓存命中。
    #[test]
    fn captures_deepseek_cache_hit_tokens() {
        let body = concat!(
            "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n",
            "\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":50,\"completion_tokens\":1,\"prompt_cache_hit_tokens\":40}}\n",
            "\n",
            "data: [DONE]\n",
            "\n",
        );
        let events = ok_events(run_sse(body, 4));
        assert_eq!(
            events,
            vec![StreamEvent::Done {
                finish: FinishReason::Stop,
                usage: Usage {
                    prompt_tokens: 50,
                    completion_tokens: 1,
                    cached_tokens: Some(40),
                },
                model: None,
            }]
        );
    }

    /// D36：把 usage 放顶层的终帧形态（上游未回 usage 对象时的兜底）——不得覆盖
    /// 已捕获的 cached/model。
    #[test]
    fn top_level_usage_frame_fills_tokens() {
        let body = concat!(
            "data: {\"model\":\"glm-4.6\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n",
            "\n",
            "data: {\"request_id\":\"x\",\"prompt_tokens\":7,\"completion_tokens\":3,\"tier\":\"strong\"}\n",
            "\n",
            "data: [DONE]\n",
            "\n",
        );
        let events = ok_events(run_sse(body, 4));
        assert_eq!(
            events,
            vec![
                StreamEvent::TextDelta {
                    text: "ok".to_string()
                },
                StreamEvent::Done {
                    finish: FinishReason::Stop,
                    usage: Usage {
                        prompt_tokens: 7,
                        completion_tokens: 3,
                        cached_tokens: None,
                    },
                    model: Some("glm-4.6".to_string()),
                },
            ]
        );
    }
    /// 按供应商画像解析
    fn run_sse_with(body: &str, profile_id: &str) -> Vec<Ev> {
        let reader = BodyReader::new(ChunksReader::new(body.as_bytes(), 3));
        let mut reader = reader;
        reader.set_mode(crate::http::BodyMode::Eof);
        SseEventIterator::with_rules(
            reader,
            StreamRules::from(crate::profile::by_id(profile_id).unwrap()),
        )
        .collect()
    }

    /// 思考字段名跟画像走：智谱只认 reasoning_content；Ollama / vLLM 的 `reasoning`、
    /// Ollama 原生的 `thinking` 也认；同一个 delta 里两个字段同时带时只取一个
    #[test]
    fn reasoning_key_follows_profile() {
        let chunk = |delta: &str| {
            format!("data: {{\"choices\":[{{\"delta\":{delta},\"finish_reason\":\"stop\"}}]}}\n\ndata: [DONE]\n\n")
        };
        let reasoning = |body: String| -> Vec<String> {
            ok_events(run_sse_with(&body, "ollama"))
                .into_iter()
                .filter_map(|e| match e {
                    StreamEvent::ReasoningDelta { text } => Some(text),
                    _ => None,
                })
                .collect()
        };
        assert_eq!(
            reasoning(chunk(r#"{"reasoning_content":"想"}"#)),
            vec!["想".to_string()]
        );
        assert_eq!(
            reasoning(chunk(r#"{"reasoning":"想"}"#)),
            vec!["想".to_string()]
        );
        assert_eq!(
            reasoning(chunk(r#"{"thinking":"想"}"#)),
            vec!["想".to_string()]
        );
        // 两个字段同时带：只取画像顺序里靠前的那个
        assert_eq!(
            reasoning(chunk(r#"{"reasoning":"想","thinking":"想"}"#)),
            vec!["想".to_string()]
        );
        // 智谱画像只认 reasoning_content：别的名字当普通未知字段（不出思考事件）
        let events = ok_events(run_sse_with(&chunk(r#"{"reasoning":"想"}"#), "zhipu"));
        assert_eq!(
            events.last(),
            Some(&StreamEvent::Done {
                finish: FinishReason::Stop,
                usage: Usage::default(),
                model: None,
            })
        );
        assert!(events
            .iter()
            .all(|e| !matches!(e, StreamEvent::ReasoningDelta { .. })));
        // OpenAI 标准画像：没有思考字段
        assert!(ok_events(run_sse_with(
            &chunk(r#"{"reasoning_content":"想"}"#),
            "openai"
        ))
        .iter()
        .all(|e| !matches!(e, StreamEvent::ReasoningDelta { .. })));
    }

    /// `<think>…</think>` 拆分（vLLM 没配思考解析器时思考混在正文里）：标签跨片
    /// （`<thi` + `nk>`）也不漏到正文；闭合标签后恢复正文
    #[test]
    fn think_tags_split_into_reasoning() {
        let body = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"<thi\"}}]}\n",
            "\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"nk>让我想想</think>答\"}}]}\n",
            "\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"案\"},\"finish_reason\":\"stop\"}]}\n",
            "\n",
            "data: [DONE]\n",
            "\n",
        );
        let text = |events: Vec<StreamEvent>| -> Vec<String> {
            events
                .into_iter()
                .map(|e| match e {
                    StreamEvent::TextDelta { text } => format!("T:{text}"),
                    StreamEvent::ReasoningDelta { text } => format!("R:{text}"),
                    other => format!("{other:?}"),
                })
                .collect()
        };
        assert_eq!(
            text(ok_events(run_sse_with(body, "vllm"))),
            vec![
                "R:让我想想".to_string(),
                "T:答".to_string(),
                "T:案".to_string(),
                format!(
                    "{:?}",
                    StreamEvent::Done {
                        finish: FinishReason::Stop,
                        usage: Usage::default(),
                        model: None
                    }
                ),
            ]
        );
        // 没开 think 标签拆分的画像：原样当正文
        assert_eq!(
            text(ok_events(run_sse_with(body, "zhipu")))[..3],
            vec![
                "T:<thi".to_string(),
                "T:nk>让我想想</think>答".to_string(),
                "T:案".to_string()
            ]
        );
        // 标签没闭合就结束：其后的内容都算思考，不丢
        let open = "data: {\"choices\":[{\"delta\":{\"content\":\"<think>想\"},\"finish_reason\":\"length\"}]}\n\ndata: [DONE]\n\n";
        assert_eq!(
            text(ok_events(run_sse_with(open, "vllm")))[0],
            "R:想".to_string()
        );
    }

    /// 工具调用分片归一（上游脾气都在解析器里抹平，下游不必各自防御）：
    /// - 每片重复带 id + name：只发一次 Begin（此前每带一次 id 就当一次新调用）；
    /// - 同一序号换了 id：新的逻辑调用，另给槽位；
    /// - 参数片段先于 id 到达：不丢参数。
    #[test]
    fn tool_call_deltas_are_normalized() {
        let chunk = |finish: &str, calls: &str| {
            format!("data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{calls}]}},\"finish_reason\":{finish}}}]}}\n\n")
        };
        let begin = |index: usize, id: &str, name: &str| StreamEvent::ToolCallBegin {
            index,
            id: id.to_string(),
            name: name.to_string(),
        };
        let delta = |index: usize, args: &str| StreamEvent::ToolCallDelta {
            index,
            args_delta: args.to_string(),
        };
        let done = StreamEvent::Done {
            finish: FinishReason::ToolCalls,
            usage: Usage::default(),
            model: None,
        };

        // 每片重复带 id + name
        let repeated = format!(
            "{}{}{}data: [DONE]\n\n",
            chunk(
                "null",
                r#"{"index":0,"id":"c1","function":{"name":"read","arguments":""}}"#
            ),
            chunk(
                "null",
                r#"{"index":0,"id":"c1","function":{"name":"read","arguments":"{\"a\""}}"#
            ),
            chunk(
                r#""tool_calls""#,
                r#"{"index":0,"id":"c1","function":{"name":"read","arguments":":1}"}}"#
            ),
        );
        assert_eq!(
            ok_events(run_sse(&repeated, 7)),
            vec![
                begin(0, "c1", "read"),
                delta(0, "{\"a\""),
                delta(0, ":1}"),
                done.clone()
            ]
        );

        // 同一序号换了 id（Ollama 对一批并行调用复用序号）
        let reused = format!(
            "{}{}{}data: [DONE]\n\n",
            chunk(
                "null",
                r#"{"index":0,"id":"c1","function":{"name":"read","arguments":"{}"}}"#
            ),
            chunk(
                "null",
                r#"{"index":0,"id":"c2","function":{"name":"grep","arguments":"{}"}}"#
            ),
            chunk(
                r#""tool_calls""#,
                r#"{"index":0,"id":"c2","function":{"arguments":" x"}}"#
            ),
        );
        assert_eq!(
            ok_events(run_sse(&reused, 9)),
            vec![
                begin(0, "c1", "read"),
                delta(0, "{}"),
                begin(1, "c2", "grep"),
                delta(1, "{}"),
                delta(1, " x"),
                done.clone()
            ]
        );

        // 参数片段先于 id 到达、name 更晚：参数不丢，Begin 带着工具名先于参数发出
        let late = format!(
            "{}{}{}data: [DONE]\n\n",
            chunk("null", r#"{"index":0,"function":{"arguments":"{\"p\""}}"#),
            chunk("null", r#"{"index":0,"id":"c9"}"#),
            chunk(
                r#""tool_calls""#,
                r#"{"index":0,"id":"c9","function":{"name":"write","arguments":":1}"}}"#
            ),
        );
        assert_eq!(
            ok_events(run_sse(&late, 5)),
            vec![
                begin(0, "c9", "write"),
                delta(0, "{\"p\""),
                delta(0, ":1}"),
                done.clone()
            ]
        );

        // 始终没给工具名：收尾时以空名补发 Begin，参数一并给出（不丢调用）
        let nameless = format!(
            "{}data: [DONE]\n\n",
            chunk(
                r#""tool_calls""#,
                r#"{"index":0,"id":"c7","function":{"arguments":"{}"}}"#
            ),
        );
        assert_eq!(
            ok_events(run_sse(&nameless, 4096)),
            vec![begin(0, "c7", ""), delta(0, "{}"), done]
        );
    }

    /// 结束原因：画像别名表先于全局兜底表——智谱的上下文超长归 ContextOverflow、
    /// network_error 归可重试的服务端错误；DeepSeek 的资源不足可重试；通义没登记
    /// 这些别名，同一个取值按全局兜底（未知 → 正常结束）
    #[test]
    fn finish_reason_follows_profile_aliases() {
        let body = |reason: &str| {
            format!("data: {{\"choices\":[{{\"delta\":{{\"content\":\"…\"}},\"finish_reason\":\"{reason}\"}}]}}\n\ndata: [DONE]\n\n")
        };
        let only_err = |reason: &str, profile_id: &str| -> AigwError {
            let events = run_sse_with(&body(reason), profile_id);
            assert_eq!(events.len(), 1, "{reason}/{profile_id}: {events:?}");
            events[0].as_ref().unwrap_err().clone()
        };

        let overflow = only_err("model_context_window_exceeded", "zhipu");
        assert_eq!(overflow.kind(), ErrorKind::ContextOverflow);
        assert!(!overflow.is_retryable());

        let network = only_err("network_error", "zhipu");
        assert_eq!(network.kind(), ErrorKind::ServerError);
        assert!(network.is_retryable());

        let busy = only_err("insufficient_system_resource", "deepseek");
        assert_eq!(busy.kind(), ErrorKind::ServerError);
        assert!(busy.is_retryable());

        // 别名只属于登记它的画像：智谱的 network_error 在 DeepSeek 画像下是未知取值
        let events = ok_events(run_sse_with(&body("network_error"), "deepseek"));
        assert!(matches!(
            events.last(),
            Some(StreamEvent::Done {
                finish: FinishReason::Stop,
                ..
            })
        ));
    }

    /// 流中错误帧先查画像码表：措辞像限流、码却说是欠费——信码不重试；码表里带
    /// 参数名的码把参数带出来（请求体据此一次性去掉该参数）
    #[test]
    fn stream_error_frames_follow_profile_codes() {
        let frame = |code: &str, message: &str| {
            format!("data: {{\"error\":{{\"code\":\"{code}\",\"message\":\"{message}\"}}}}\n\n")
        };
        let err = |code: &str, message: &str| -> AigwError {
            run_sse_with(&frame(code, message), "qwen")[0]
                .as_ref()
                .unwrap_err()
                .clone()
        };

        // 措辞像限流、码却说是欠费：信码，不重试
        let arrears = err(
            "Arrearage",
            "Requests rate limit exceeded, please try again later.",
        );
        let AigwError::Rejected(c) = &arrears else {
            panic!("应为 Rejected：{arrears:?}");
        };
        assert_eq!(c.kind, ErrorKind::Billing);
        assert!(!c.retryable);

        let rejected = err(
            "InvalidParameter.NotSupportEnableThinking",
            "enable_thinking is not supported for this model",
        );
        let AigwError::Rejected(c) = &rejected else {
            panic!("应为 Rejected：{rejected:?}");
        };
        assert_eq!(c.kind, ErrorKind::BadRequest);
        assert_eq!(c.param.as_deref(), Some("enable_thinking"));

        // 同一帧在通用兼容画像下：只靠措辞 → 限流（可重试）
        let generic = run_sse(
            &frame(
                "Arrearage",
                "Requests rate limit exceeded, please try again later.",
            ),
            64,
        );
        let AigwError::Rejected(c) = generic[0].as_ref().unwrap_err() else {
            panic!()
        };
        assert_eq!(c.kind, ErrorKind::RateLimit);
    }

    /// 工具名线上化（2026-12-16 修复）：上游回吐的是出站名，ToolCallBegin 必须发内部名
    /// （下游注册表/门控/UI 都按内部名认）；映射走表——server 与 tool 名里的下划线不会
    /// 把它切错
    #[test]
    fn 回吐的工具名按映射表还原成内部名() {
        let names = std::sync::Arc::new(ToolNameMap::build(["mcp.corp.im_send", "read_file"]));
        let body = concat!(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call-1\",\"type\":\"function\",\"function\":{\"name\":\"mcp__corp__im_send\",\"arguments\":\"{}\"}}]},\"finish_reason\":null}]}\n",
            "\n",
            "data: [DONE]\n",
            "\n",
        );
        let mut reader = BodyReader::new(ChunksReader::new(body.as_bytes(), 8));
        reader.set_mode(crate::http::BodyMode::Eof);
        let events: Vec<StreamEvent> = SseEventIterator::new(reader)
            .with_tool_names(names)
            .map(|e| e.expect("应为 Ok 事件"))
            .collect();
        assert_eq!(
            events[0],
            StreamEvent::ToolCallBegin {
                index: 0,
                id: "call-1".to_string(),
                name: "mcp.corp.im_send".to_string(),
            },
            "应还原成内部名"
        );
    }
}
