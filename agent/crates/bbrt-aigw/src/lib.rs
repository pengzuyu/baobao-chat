//! bbrt-aigw —— Agent Runtime 的模型客户端 crate（D11 §2.7）。
//!
//! # 职责
//! - **直连用户自配的 OpenAI 兼容供应商**（2026-12-06：服务端 AI 网关退役，公司
//!   默认档一并退役）：`POST {baseUrl}/chat/completions`，地址与密钥按模型引用从
//!   注册表（`model.rs`）解析；
//! - SSE 流式解析 → [`StreamEvent`]（session 侧转发为 stream.delta / stream.done）；
//! - 失败归类（`classify.rs`）：每次失败都带类别与「是否可重试」，会话层据此退避
//!   重发还是立即收口，前端据类别出标题与建议动作；
//! - **供应商适配**（2026-12-07，[`profile`]）：会话层只说思考意图
//!   （[`ThinkingIntent`]），各家的参数形态、历史思考回传、流式思考字段名、结束原因、
//!   错误码由一张声明式画像表决定——用户声明优先，否则按地址识别，都不中是「通用
//!   兼容」。请求体构造、流解析、错误归类是通用引擎，不含厂商名分支；
//! - 请求体形态自适应：上游以「请求被拒」点名字段时去掉该字段重发，试通的形态按
//!   （供应商, 地址, 模型）记住（[`RequestCompat`]）；请求默认带
//!   `stream_options.include_usage`——不带它 OpenAI 本家不在流里回用量；
//! - 重试：[`AigwClient::chat`]（辅助调用）在「可重试类别且尚未拿到流」时按
//!   [`RetryPolicy`] 重试（指数退避+抖动+时间预算，`Retry-After` 优先）；会话主循环
//!   走 [`ChatClient::chat_once`] 自管重试。已拿到流后的断流 →
//!   [`AigwError::StreamInterrupted`]，本 crate 不重放；
//! - 测试连接（[`AigwClient::probe`]）：`GET {baseUrl}/models`，与真实调用同一套
//!   传输、证书与分类器；回执带解析出的画像；
//! - usage 计量透出（prompt/completion tokens，缺省 0）。
//!
//! # 实现口径
//! - **传输：`std::net::TcpStream` 手写 HTTP/1.1**，不引入任何 HTTP 库；https 用
//!   rustls(ring) 包在裸 TcpStream 上，根证书 = webpki Mozilla 内置集 + 系统证书库。
//!   单请求单连接。
//! - 同步阻塞 API：`chat()` 返回逐事件产出的迭代器。超时分段——连接（含 TLS 握手）
//!   30s / 等响应头 330s（推理模型首字要等几分钟）/ 响应开始后空闲 180s。等待期间
//!   每秒查一次取消旗（[`ChatClient::chat_once_cancellable`]）。
//! - 内部类型（[`ChatMessage`] 等）是 camelCase，发往上游的线上形态是 OpenAI 官方
//!   snake_case（见 `types.rs`）。
//!
//! # 模块布局
//! - `types.rs`    公共请求/事件类型与 OpenAI wire 序列化、请求形态自适应
//! - `model.rs`    供应商注册表与模型引用解析（密钥掩码）
//! - `profile/`     供应商画像：类型与注册表（`mod.rs`）+ 各家一个数据文件
//! - `classify.rs` 错误分类器（模式表含中文报错；通用纠偏码表 + 画像码表）
//! - `error.rs`    [`AigwError`] 与流中断形态
//! - `http.rs`     手写 HTTP/1.1 + TLS：连接、请求写、响应头解析、三种 body 读法、等待控制
//! - `sse.rs`      SSE 行解析 → StreamEvent 迭代器
//! - `toolname.rs` 工具名线上化：内部层级名（`mcp.{server}.{tool}`）↔ 模型 API 合法的
//!   函数名（`mcp__{server}__{tool}`，点与非法字符不在其字符集里）
//! - `retry.rs`    重试策略：指数退避+抖动+时间预算+Retry-After
//! - `client.rs`   [`AigwClient`] 与 [`ChatClient`] trait、测试连接
//! - `merge.rs`    [`merge_stream_events`]：流事件合并为一轮（session 收尾用）

mod classify;
mod client;
mod error;
mod http;
mod merge;
mod model;
pub mod profile;
mod retry;
mod sse;
mod toolname;
mod types;

pub use classify::{ClassifiedError, ErrorKind};
pub use client::{AigwClient, ChatClient, ProbeError, ProbeResult, ProbeStatus, Stream};
pub use error::{AigwError, StreamBreak};
pub use merge::{merge_stream_events, MergedTurn};
pub use model::{
    is_model_ref, mask_key, new_registry, parse_model_ref, replace_registry, snapshot_registry,
    ModelRegistry, ModelRegistryHandle, ProviderEntry, ProviderModel, ResolvedModel,
};
pub use profile::{ProviderProfile, ThinkingIntent};
pub use retry::RetryPolicy;
pub use types::{
    ChatMessage, ChatRequest, ContentPart, FinishReason, ImageUrl, MessageContent, ReasoningMode,
    RequestCompat, StreamEvent, ToolCallMsg, ToolSpec, Usage,
};
