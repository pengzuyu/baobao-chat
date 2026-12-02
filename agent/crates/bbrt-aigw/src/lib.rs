//! bbrt-aigw —— Agent Runtime 的 AI 网关客户端 crate（D11 §2.7）。
//!
//! # 职责
//! - 调用 ai-gateway 的 OpenAI 兼容接口 `POST /v1/chat/completions`（docs/19 §6.2）；
//! - SSE 流式解析 → [`StreamEvent`]（session 侧转发为 stream.delta / stream.done，D11 §4）；
//! - 失败重试（2026-12-02 回合韧性修订）：[`AigwClient::chat`]（辅助调用）在
//!   "连接失败 / 5xx / 429 且尚未拿到流"时按 [`RetryPolicy`] 重试（指数退避+抖动+
//!   时间预算）；会话主循环走 [`ChatClient::chat_once`] 自管重试。已拿到流后的断流
//!   → [`AigwError::StreamInterrupted`]（载荷区分空闲超时/连接重置/提前关闭/缺结束
//!   标记），本 crate 不重放；鉴权被拒两入口均先续签一次再试一次；
//! - usage 计量透出（prompt/completion tokens，缺省 0）。
//!
//! # v0.1 明确口径（写入实现约定）
//! - **传输：`std::net::TcpStream` 手写 HTTP/1.1**，不引入任何 HTTP 库依赖；
//!   目标 base_url 形如 `http://127.0.0.1:8080`（本机网关/本地代理）。
//!   **开放问题（已登记）：HTTPS 版待网关侧上 TLS 后切换 rustls，本版 `https://` 直接
//!   报 [`AigwError::Protocol`]。**
//! - 同步阻塞 API：`chat()` 返回逐事件产出的迭代器；超时分三段——连接 15s /
//!   等响应头 330s（对齐服务端对上游的 300s，旧值 60s 会把「上游首字慢」误判成
//!   「网关不可达」）/ 流体空闲 60s（服务端 SSE 心跳 15s 一次，产出
//!   [`StreamEvent::KeepAlive`]）。
//! - 请求嵌套 struct 序列化为 camelCase（v0.1 锁定形态，见 `types.rs` 注释与测试）。
//! - 降档（strong→fast）归 session 决策，本 crate 仅透出错误 kind 供其映射 8011。
//!
//! # 模块布局（对齐 D11 §2.7）
//! - `types.rs`  公共请求/事件类型与 wire 序列化
//! - `error.rs`  AigwError 与网关错误体（code/message）解析
//! - `http.rs`   手写 HTTP/1.1：请求写、响应头解析、Content-Length/chunked/EOF 三种 body 读法
//! - `sse.rs`    SSE 行解析 → StreamEvent 迭代器
//! - `retry.rs`  重试策略：指数退避+抖动+时间预算（可注入基数/预算）
//! - `client.rs` [`AigwClient`] 与 [`ChatClient`] trait
//! - `merge.rs`  [`merge_stream_events`]：流事件合并为一轮（session 收尾用）

mod client;
mod error;
mod http;
mod merge;
mod retry;
mod sse;
mod types;

pub use client::Stream;
pub use client::{AigwClient, ChatClient};
pub use error::{parse_gateway_error_body, AigwError, GatewayError, StreamBreak};
pub use merge::{merge_stream_events, MergedTurn};
pub use retry::RetryPolicy;
pub use types::{
    ChatMessage, ChatRequest, ContentPart, FinishReason, ImageUrl, MessageContent, StreamEvent,
    ToolCallMsg, ToolSpec, Usage,
};
