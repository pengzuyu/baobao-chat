//! 模型客户端（D11 §2.7 client.rs；2026-12-06 模型直连重写）。
//!
//! 请求：`POST {baseUrl}/chat/completions`，头 `Authorization: Bearer <密钥>` /
//! `Content-Type: application/json` / `Accept: text/event-stream`，body 为 OpenAI
//! 形态（wire 层注入 `stream:true`）。地址与密钥按请求里的模型引用从注册表解析
//! （`model.rs`）——密钥与地址出自同一条供应商记录，不存在发错主机的组合。
//!
//! 三个入口：
//! - [`AigwClient::chat`]——辅助调用入口（压缩/看图等一次性请求）。失败且调用方
//!   尚未拿到流时按 [`RetryPolicy`] 自动重试（只重试可重试类别）。
//! - [`ChatClient::chat_once`]——会话主循环入口：只做一次逻辑尝试，重试策略归会话层
//!   （可见、可被用户中断、计数准确；流已出字后的断流也只有会话层能重发并替换
//!   界面上的半截内容）。
//! - [`ChatClient::chat_once_cancellable`]——同上，但等待首字与流空闲期间每秒查一次
//!   取消旗：用户点停止约 1 秒内断开（此前要等上游出下一个事件才有检查点）。
//!
//! **请求形态**（2026-12-07 供应商适配层）：思考参数长什么样、历史思考发不发，由
//! 供应商画像决定（[`crate::profile`]；用户声明优先，否则按地址识别，都不中是
//! 「通用兼容」）。上游以「请求被拒」点名某个字段时去掉该字段重发，试通的形态按
//! （供应商, 地址, 模型）记住（[`RequestCompat`]）。它是同一请求的兼容形态，不算
//! 失败重试，对调用方不可见。
//!
//! **测试连接**（[`AigwClient::probe`]）：`GET {baseUrl}/models`，与真实调用共用
//! 传输、证书与分类器——只有一份实现；回执带解析出的画像。
//!
//! 诊断日志：每次失败一行（供应商名/主机/模型/第几次尝试/类别与上游原文），密钥
//! 替换为掩码。供应商配置与密钥不落盘、不进日志。

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::classify::{
    classify_http_status_for, classify_non_sse_200_for, ClassifiedError, ErrorKind,
};
use crate::error::{AigwError, StreamBreak};
use crate::http::{
    build_request_bytes, connect, parse_base_url, parse_retry_after, read_response_head, tune_conn,
    BodyReader, Conn, ParsedBaseUrl, RequestSpec, CONNECT_TIMEOUT, HEAD_TIMEOUT, IO_TIMEOUT,
};
use crate::model::{redact_key, snapshot_registry, ModelRegistryHandle, ResolvedModel};
use crate::profile::{self, CodeRule, ProviderProfile};
use crate::retry::RetryPolicy;
use crate::sse::{SseEventIterator, StreamRules};
use crate::types::{wire_body_with_names, ChatRequest, RequestCompat, StreamEvent};

/// 错误体的等待上限（不该像聊天首字那样久等）
const ERROR_BODY_WAIT: Duration = Duration::from_secs(10);

/// 探测时等响应头的上限（比聊天首字短得多）
const PROBE_HEAD_WAIT: Duration = Duration::from_secs(30);

/// 请求写入失败后，读「对端已回的错误响应」的等待上限（见 `exchange_inner`）
const WRITE_FAIL_WAIT: Duration = Duration::from_secs(3);

/// 一次逻辑尝试里最多换几次请求形态。每一步只朝一个方向前进，实际至多四步
/// （思考回传两步 + 开关 / 强度 / 用量帧开关里命中的那几步）；这个上限只是防跑飞的
/// 保险
const MAX_FORM_ADAPTATIONS: u32 = 5;

/// 探测回执带回的模型 ID 上限：清单是给界面点选的候选，聚合类上游可能回几千个，
/// 截断即可（`modelCount` 仍报上游真实条数）
const PROBE_MODELS_CAP: usize = 200;

/// 流迭代器类型（chat/chat_once 的 Ok 值）。
pub type Stream = Box<dyn Iterator<Item = Result<StreamEvent, AigwError>> + Send>;

/// chat 客户端抽象（session/bin 依赖此 trait 解耦传输实现）。
pub trait ChatClient: Send + Sync {
    /// 发起一轮流式对话（辅助调用入口：可重试类别内部重试，见 client.rs）。
    fn chat(&self, req: &ChatRequest) -> Result<Stream, AigwError>;

    /// 单次尝试（不重试）——会话主循环用它自管重试策略。缺省= [`Self::chat`]
    /// （测试假件零改动：假件的 chat 本就不重试）。
    fn chat_once(&self, req: &ChatRequest) -> Result<Stream, AigwError> {
        self.chat(req)
    }

    /// 带取消旗的单次尝试：等待首字与流空闲期间每秒查旗，置位即以
    /// [`StreamBreak::Cancelled`] 断开。缺省忽略取消旗转 [`Self::chat_once`]
    /// （假件的流由测试自己驱动）。
    fn chat_once_cancellable(
        &self,
        req: &ChatRequest,
        _cancel: Arc<AtomicBool>,
    ) -> Result<Stream, AigwError> {
        self.chat_once(req)
    }
}

/// 模型客户端：持有供应商注册表句柄（宿主经 `model.providers` 帧整代更新）。
pub struct AigwClient {
    registry: ModelRegistryHandle,
    retry: RetryPolicy,
    /// 按（供应商 ID, 地址, 模型）记住的请求形态
    compat: Mutex<HashMap<(String, String, String), RequestCompat>>,
    /// 等响应头上限（缺省 HEAD_TIMEOUT；测试可缩短）
    head_timeout: Duration,
    /// 响应开始后的空闲上限（缺省 IO_TIMEOUT；测试可缩短）
    io_timeout: Duration,
    /// TCP + TLS 握手上限（缺省 CONNECT_TIMEOUT；测试可缩短）
    connect_timeout: Duration,
}

/// 单次 HTTP 交换的结果（`exchange`）
enum Exchange {
    /// 2xx 事件流，交给 SSE 迭代器
    Stream(Box<BodyReader<Conn>>),
    /// 上游以错误状态回应（请求形态自适应要看它）
    Rejected(ClassifiedError),
}

/// 错误里的上游原文做密钥脱敏——上游报错有时会回显密钥片段（各家是否打码不一），
/// 而错误对象会一路流进错误事件、界面错误卡与落盘的对话日志。脱敏在它离开本
/// crate 的边界做一次，诊断日志与对外错误同源。
fn redact_classified(mut c: ClassifiedError, api_key: &str) -> ClassifiedError {
    c.upstream_message = redact_key(&c.upstream_message, api_key);
    c.upstream_code = redact_key(&c.upstream_code, api_key);
    c.param = c.param.as_deref().map(|p| redact_key(p, api_key));
    c
}

fn redact_error(e: AigwError, api_key: &str) -> AigwError {
    match e {
        AigwError::Rejected(c) => AigwError::Rejected(redact_classified(c, api_key)),
        // 其余变体的文案是本 crate 自己的固定短语，不含上游原文
        other => other,
    }
}

/// 流事件迭代器：对流出错的载荷同样脱敏（流中错误帧也可能回显密钥）
struct Redacting<I> {
    inner: I,
    api_key: String,
}

impl<I> Iterator for Redacting<I>
where
    I: Iterator<Item = Result<StreamEvent, AigwError>>,
{
    type Item = I::Item;

    fn next(&mut self) -> Option<Self::Item> {
        self.inner
            .next()
            .map(|item| item.map_err(|e| redact_error(e, &self.api_key)))
    }
}

impl AigwClient {
    /// `registry` 是宿主维护的供应商注册表句柄（每次请求时取当前快照）。
    pub fn new(registry: ModelRegistryHandle) -> Self {
        Self {
            registry,
            retry: RetryPolicy::default(),
            compat: Mutex::new(HashMap::new()),
            head_timeout: HEAD_TIMEOUT,
            io_timeout: IO_TIMEOUT,
            connect_timeout: CONNECT_TIMEOUT,
        }
    }

    /// 注入退避基数（默认 1s；测试用 1ms 加速重试用例）。
    pub fn with_backoff_base(mut self, base: Duration) -> Self {
        self.retry = self.retry.with_backoff_base(base);
        self
    }

    /// 注入等响应头上限（测试缩短，避免真等 330s）。
    pub fn with_head_timeout(mut self, d: Duration) -> Self {
        self.head_timeout = d;
        self
    }

    /// 注入响应开始后的空闲上限（测试缩短）。
    pub fn with_io_timeout(mut self, d: Duration) -> Self {
        self.io_timeout = d;
        self
    }

    /// 注入连接（TCP + TLS 握手）上限（测试缩短）。
    pub fn with_connect_timeout(mut self, d: Duration) -> Self {
        self.connect_timeout = d;
        self
    }

    fn compat_lock(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<(String, String, String), RequestCompat>> {
        // 中毒锁里只有形态缓存，照常复用
        self.compat.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 一次逻辑尝试：解析目标 → 按画像与已学形态发请求 → 被上游以「请求被拒」点名
    /// 字段时换形态重发（去掉该字段），没有下一形态即按原错误收口。`attempt_no` 只
    /// 进日志：辅助调用走 `chat` 自管重试时带序号；会话主循环的单次尝试不带——它
    /// 自管重试，次数记在它自己的日志里，这里写「第 1 次」五遍只会误导人。
    ///
    /// 试通的形态才记住。此前是先记后试：一次误判会把该模型在进程内卡死在错误形态。
    fn send(
        &self,
        req: &ChatRequest,
        cancel: Option<&Arc<AtomicBool>>,
        attempt_no: Option<u32>,
    ) -> Result<Stream, AigwError> {
        let target = snapshot_registry(&self.registry)
            .resolve(&req.model)
            .inspect_err(|e| eprintln!("[model] 请求无法发出：{e}"))?;
        let base = parse_base_url(&target.base_url)?;
        let key = (
            target.provider_id.clone(),
            target.base_url.clone(),
            target.model.clone(),
        );
        let mut compat = self.compat_lock().get(&key).copied().unwrap_or_default();
        let mut adapted = 0u32;

        loop {
            let (body, names) = wire_body_with_names(req, &target.model, target.profile, &compat);
            let rejected = match self.exchange(&target, &base, &body, cancel, attempt_no)? {
                Exchange::Stream(reader) => {
                    if adapted > 0 {
                        self.compat_lock().insert(key.clone(), compat);
                    }
                    return Ok(Box::new(Redacting {
                        inner: SseEventIterator::with_rules(
                            *reader,
                            StreamRules::from(target.profile),
                        )
                        // 回吐的工具名是出站形态，按本次的映射表还原成内部名
                        .with_tool_names(Arc::new(names)),
                        api_key: target.api_key.clone(),
                    }));
                }
                Exchange::Rejected(c) => c,
            };
            let next = match compat.next_after(&rejected, req, &target.model, target.profile) {
                // 每一步只朝一个方向前进（回传两步 + 开关 / 强度 / 用量帧各一步）；
                // 超出说明自适应判定有误——按原错误收口，而不是无限重发
                Some(next) if adapted < MAX_FORM_ADAPTATIONS => next,
                _ => return Err(rejected.into()),
            };
            eprintln!(
                "[model] provider={} model={} profile={} 上游拒绝了请求体字段，去掉后重发（thinking={} effort={} effort_off={} reasoning={:?} stream_options={}）：{}",
                target.provider_name,
                target.model,
                target.profile.id,
                next.send_thinking,
                next.send_effort,
                next.effort_off_rejected,
                next.reasoning,
                next.stream_options,
                rejected
            );
            adapted += 1;
            compat = next;
        }
    }
    /// 单次 HTTP 交换，失败时打一行诊断日志（密钥掩码）。
    fn exchange(
        &self,
        target: &ResolvedModel,
        base: &ParsedBaseUrl,
        body: &str,
        cancel: Option<&Arc<AtomicBool>>,
        attempt_no: Option<u32>,
    ) -> Result<Exchange, AigwError> {
        let started = Instant::now();
        // 两条出口都要脱敏：上游错误状态是「成功返回一个被拒结果」往上传的，
        // 不是 Err——只挂在 map_err 上会漏掉这条主路径
        let result = self
            .exchange_inner(target, base, body, cancel)
            .map(|exchange| match exchange {
                Exchange::Stream(reader) => Exchange::Stream(reader),
                Exchange::Rejected(c) => Exchange::Rejected(redact_classified(c, &target.api_key)),
            })
            .map_err(|e| redact_error(e, &target.api_key));
        if let Err(e) = &result {
            // 取消不是失败；其余每次尝试都留一行，事后可据日志还原故障
            if !e.is_cancelled() {
                let attempt = match attempt_no {
                    Some(n) => format!("第 {n} 次尝试失败"),
                    None => "尝试失败".to_string(),
                };
                eprintln!(
                    "[model] provider={} host={} model={} {attempt}（{}ms）：{}",
                    target.provider_name,
                    target.host(),
                    target.model,
                    started.elapsed().as_millis(),
                    e.classify()
                );
            }
        }
        result
    }

    fn exchange_inner(
        &self,
        target: &ResolvedModel,
        base: &ParsedBaseUrl,
        body: &str,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> Result<Exchange, AigwError> {
        let mut conn = connect(base, self.connect_timeout, cancel.map(Arc::as_ref), None)?;
        conn.set_timeouts();
        let spec = RequestSpec {
            method: "POST",
            path: base.endpoint("/chat/completions"),
            bearer: Some(&target.api_key),
            accept: "text/event-stream",
            body: Some(body),
        };
        // 写入失败不一定是我们这头的问题：对端可能在读请求体时就拒绝并关闭了连接
        // （如 nginx 对超大请求体立即回 413）——先把已经回来的响应读出来再定因
        let write_failed = conn.write_all(&build_request_bytes(base, &spec)).is_err();
        let mut reader = BodyReader::new(conn).with_read_timeout_tuner(tune_conn);
        reader.set_wait(
            if write_failed {
                WRITE_FAIL_WAIT
            } else {
                self.head_timeout
            },
            cancel.cloned(),
        );
        let head = match read_response_head(&mut reader) {
            Ok(head) => head,
            Err(_) if write_failed => {
                return Err(AigwError::local(
                    ErrorKind::ConnectFailed,
                    "请求写入失败（连接被对端关闭）",
                ));
            }
            Err(e) => return Err(head_stage_error(e, self.head_timeout)),
        };
        reader.set_mode(head.body_mode());
        // 2xx 但不是事件流（baseUrl 指向了网页/非流式接口）：显式报错——不拦的话
        // 逐行扫不到 data: 行，表现为「零正文正常收口」，用户侧无任何提示
        let content_type = head
            .header("content-type")
            .unwrap_or("")
            .to_ascii_lowercase();
        let rejected = if !(200..300).contains(&head.status) {
            reader.set_wait(ERROR_BODY_WAIT, cancel.cloned());
            let bytes = reader.read_body_bytes();
            let retry_after = head.header("retry-after").and_then(parse_retry_after);
            Some(classify_http_status_for(
                head.status,
                &String::from_utf8_lossy(&bytes),
                retry_after,
                target.profile.error_codes,
            ))
        } else if !content_type.contains("text/event-stream") && !content_type.is_empty() {
            reader.set_wait(ERROR_BODY_WAIT, cancel.cloned());
            let bytes = reader.read_body_bytes();
            Some(classify_non_sse_200_for(
                &String::from_utf8_lossy(&bytes),
                target.profile.error_codes,
            ))
        } else {
            None
        };
        match rejected {
            Some(c) => Ok(Exchange::Rejected(c)),
            // 响应头已到：之后是流——切到空闲超时
            None => {
                reader.set_wait(self.io_timeout, cancel.cloned());
                Ok(Exchange::Stream(Box::new(reader)))
            }
        }
    }

    /// 测试连接：`GET {baseUrl}/models`。探测与真实调用共用传输、证书与分类器；
    /// 探测失败不代表密钥错——[`ProbeStatus::Unverifiable`] 只说明「没验成」。
    /// 地址不对时自动试「加或去掉 /v1」的另一个候选，成功只给建议，不替用户改。
    /// `profile_id` 是用户声明的接口习惯（空 = 按地址识别）；回执带上解析出的画像，
    /// 界面据此显示「将按某家的习惯处理」。
    pub fn probe(&self, base_url: &str, api_key: &str, profile_id: &str) -> ProbeResult {
        let started = Instant::now();
        let result = match parse_base_url(base_url) {
            Err(e) => probe_result(e.classify(), None, profile::resolve(profile_id, "")),
            Ok(base) => {
                let profile = profile::resolve(profile_id, &authority(&base));
                match self.probe_once(&base, api_key, profile.error_codes) {
                    Ok((count, models)) => ProbeResult {
                        status: ProbeStatus::Ok,
                        elapsed_ms: 0,
                        model_count: Some(count),
                        models,
                        error: None,
                        suggested_base_url: None,
                        profile: profile.id.to_string(),
                    },
                    Err(c) if c.kind == ErrorKind::BadEndpoint => {
                        let c = redact_classified(c, api_key);
                        let suggestion = alt_base_url(base_url)
                            .and_then(|alt| parse_base_url(&alt).ok().map(|parsed| (alt, parsed)))
                            .filter(|(_, parsed)| {
                                self.probe_once(parsed, api_key, profile.error_codes)
                                    .is_ok()
                            })
                            .map(|(alt, _)| alt);
                        probe_result(c, suggestion, profile)
                    }
                    Err(c) => probe_result(redact_classified(c, api_key), None, profile),
                }
            }
        };
        let result = ProbeResult {
            elapsed_ms: started.elapsed().as_millis() as u64,
            ..result
        };
        // 只记地址、画像与结论，不记密钥
        eprintln!(
            "[model] 测试连接 base={} profile={} → {}（{}ms）{}",
            base_url,
            result.profile,
            result.status.as_str(),
            result.elapsed_ms,
            result
                .error
                .as_ref()
                .map(|e| format!("：{}", e.message))
                .unwrap_or_default()
        );
        result
    }

    /// 一次探测交换：成功返回（上游清单条数, 模型 ID 清单），失败返回归类后的错误
    fn probe_once(
        &self,
        base: &ParsedBaseUrl,
        api_key: &str,
        codes: &[CodeRule],
    ) -> Result<(usize, Vec<String>), ClassifiedError> {
        let classified = |e: AigwError| e.classify();
        let mut conn = connect(base, self.connect_timeout, None, None).map_err(classified)?;
        conn.set_timeouts();
        let spec = RequestSpec {
            method: "GET",
            path: base.endpoint("/models"),
            bearer: Some(api_key),
            accept: "application/json",
            body: None,
        };
        conn.write_all(&build_request_bytes(base, &spec))
            .map_err(|_| AigwError::local(ErrorKind::ConnectFailed, "请求写入失败"))
            .map_err(classified)?;
        let mut reader = BodyReader::new(conn).with_read_timeout_tuner(tune_conn);
        reader.set_wait(PROBE_HEAD_WAIT, None);
        let head = read_response_head(&mut reader)
            .map_err(|e| head_stage_error(e, PROBE_HEAD_WAIT))
            .map_err(classified)?;
        reader.set_mode(head.body_mode());
        reader.set_wait(ERROR_BODY_WAIT, None);
        let text = String::from_utf8_lossy(&reader.read_body_bytes()).into_owned();
        if (200..300).contains(&head.status) {
            let content_type = head
                .header("content-type")
                .unwrap_or("")
                .to_ascii_lowercase();
            let listed = (content_type.contains("json") || content_type.is_empty())
                .then(|| {
                    serde_json::from_str::<serde_json::Value>(text.trim())
                        .ok()
                        .and_then(|v| {
                            let data = v.get("data")?.as_array()?;
                            Some((data.len(), collect_model_ids(data)))
                        })
                })
                .flatten();
            return listed.ok_or_else(|| {
                ClassifiedError::local(
                    ErrorKind::BadEndpoint,
                    "接口返回的不是模型清单——Base URL 可能指向了网页，或该服务不提供 /models 接口（聊天接口未必不可用）",
                )
            });
        }
        Err(classify_http_status_for(head.status, &text, None, codes))
    }
}

/// 地址里的 `主机[:端口]`（默认端口不带端口）——按地址识别画像用
fn authority(base: &ParsedBaseUrl) -> String {
    if base.default_port() {
        base.host.clone()
    } else {
        format!("{}:{}", base.host, base.port)
    }
}
/// 上游 `/models` 的 data 数组 → 模型 ID 清单：取各项 id，去重保序，封顶
/// [`PROBE_MODELS_CAP`]。没有 id 字段的项跳过
fn collect_model_ids(data: &[serde_json::Value]) -> Vec<String> {
    let mut seen: HashSet<&str> = HashSet::new();
    let mut ids: Vec<String> = Vec::new();
    for id in data
        .iter()
        .filter_map(|item| item.get("id").and_then(|v| v.as_str()).map(str::trim))
        .filter(|id| !id.is_empty())
    {
        if seen.insert(id) {
            ids.push(id.to_string());
            if ids.len() >= PROBE_MODELS_CAP {
                break;
            }
        }
    }
    ids
}

/// 响应头阶段的读失败归类：空闲超时=上游迟迟不回响应头 → 等响应头超时；断连 →
/// 「连不上」。
fn head_stage_error(e: AigwError, head_timeout: Duration) -> AigwError {
    match e {
        AigwError::StreamInterrupted(StreamBreak::IdleTimeout) => AigwError::HeadTimeout {
            waited_secs: head_timeout.as_secs(),
        },
        AigwError::StreamInterrupted(StreamBreak::ClosedEarly) => {
            AigwError::local(ErrorKind::ConnectFailed, "响应头到达前连接被对端关闭")
        }
        AigwError::StreamInterrupted(StreamBreak::ConnectionReset) => {
            AigwError::local(ErrorKind::ConnectFailed, "读响应头时连接被重置")
        }
        other => other,
    }
}

/// 「加或去掉 /v1」的另一个候选地址（探测用；只给建议，不替用户改）
pub(crate) fn alt_base_url(base: &str) -> Option<String> {
    let trimmed = base.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    Some(match trimmed.strip_suffix("/v1") {
        Some(stem) => stem.to_string(),
        None => format!("{trimmed}/v1"),
    })
}

impl AigwClient {
    /// 可取消的单次流式请求（D57 v6 executor 用）：**不内置重试**——重试策略归
    /// 调用方（它要看得到失败次数与原因），只把取消旗交给传输层，流读期间置位即断。
    pub fn chat_cancellable(
        &self,
        req: &ChatRequest,
        cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<Stream, AigwError> {
        self.send(req, Some(&cancel), None)
    }
}

impl ChatClient for AigwClient {
    fn chat(&self, req: &ChatRequest) -> Result<Stream, AigwError> {
        let mut retries_used = 0u32;
        let started = Instant::now();
        loop {
            match self.send(req, None, Some(retries_used + 1)) {
                Ok(iter) => return Ok(Box::new(iter)),
                Err(e) => {
                    // 次数/预算闸门在前；确定性错误直接收口（重发只会得到同样结果）
                    let Some(delay) =
                        self.retry
                            .next_delay_for(started, retries_used, e.retry_after())
                    else {
                        return Err(e);
                    };
                    if !e.is_retryable() {
                        return Err(e);
                    }
                    retries_used += 1;
                    std::thread::sleep(delay);
                }
            }
        }
    }

    fn chat_once(&self, req: &ChatRequest) -> Result<Stream, AigwError> {
        self.send(req, None, None)
            .map(|iter| Box::new(iter) as Stream)
    }

    fn chat_once_cancellable(
        &self,
        req: &ChatRequest,
        cancel: Arc<AtomicBool>,
    ) -> Result<Stream, AigwError> {
        self.send(req, Some(&cancel), None)
            .map(|iter| Box::new(iter) as Stream)
    }
}

// ── 测试连接的结果 ──────────────────────────────────────────────────────────

/// 探测结果四态（线上标识进 `model.probe.result` 回执）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeStatus {
    /// 2xx 且返回模型清单
    Ok,
    /// 401 / 402 / 403 等：密钥无效、无权限或欠费
    Rejected,
    /// 连不上、超时、证书、限流等：没验成，不等于密钥错
    Unverifiable,
    /// 接口地址不对：返回了网页、泛化 404
    BadEndpoint,
}

impl ProbeStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Rejected => "rejected",
            Self::Unverifiable => "unverifiable",
            Self::BadEndpoint => "bad_endpoint",
        }
    }
}

/// `model.probe.result` 回执载荷
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeResult {
    pub status: ProbeStatus,
    pub elapsed_ms: u64,
    /// 有效时的上游清单条数（截断前的真实条数）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_count: Option<usize>,
    /// 有效时的模型 ID 清单（去重保序，封顶 [`PROBE_MODELS_CAP`]）——给界面点选用：
    /// 用户不必手抄模型 ID。清单常不全（有的上游不列全量模型），界面仍允许手填
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    /// 非有效时的原因
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ProbeError>,
    /// 地址不对、但「加或去掉 /v1」的候选可用时的建议地址
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_base_url: Option<String>,
    /// 解析出的接口习惯（画像标识）：界面据此显示「将按某家的习惯处理」
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub profile: String,
}

/// 探测失败原因：`reason` 是错误类别标识（同错误事件 detail.reason），`message`
/// 是给人看的一句话（含上游原文，密钥已掩码）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeError {
    pub reason: String,
    pub message: String,
}

/// 归类后的错误 → 四态探测结果。`suggested_base_url` 只在地址不对且候选可用时非空。
fn probe_result(
    c: ClassifiedError,
    suggested_base_url: Option<String>,
    profile: &ProviderProfile,
) -> ProbeResult {
    let status = match c.kind {
        ErrorKind::Auth | ErrorKind::Billing | ErrorKind::ModelNotFound => ProbeStatus::Rejected,
        ErrorKind::BadEndpoint => ProbeStatus::BadEndpoint,
        // 连不上、超时、证书、限流、服务端错误：都只说明「没验成」，不等于密钥错
        _ => ProbeStatus::Unverifiable,
    };
    ProbeResult {
        status,
        elapsed_ms: 0,
        model_count: None,
        models: Vec::new(),
        error: Some(ProbeError {
            reason: c.kind.as_str().to_string(),
            message: c.to_string(),
        }),
        suggested_base_url,
        profile: profile.id.to_string(),
    }
}
