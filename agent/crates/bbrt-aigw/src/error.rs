//! 模型调用错误（D11 §2.7；2026-12-06 模型直连重写）。
//!
//! 三个变体，每个失败必带类别（[`crate::classify::ErrorKind`]——重试裁决与错误卡
//! 文案的唯一依据）：
//! - [`AigwError::Rejected`]：请求没能拿到可用响应——连不上、证书、未配置、上游
//!   错误状态、协议违规。载荷 [`ClassifiedError`] 说明是哪一类、能否重发、上游原话。
//! - [`AigwError::HeadTimeout`]：连接与请求写入成功，但等响应头上限内没收到响应头。
//!   单列是因为它「瞬时但不值得立即重发」——一次等待已数分钟，重发只会让用户再
//!   干等一轮（[`AigwError::is_retryable`]）。
//! - [`AigwError::StreamInterrupted`]：已开始消费响应后断流，[`StreamBreak`] 说明
//!   具体形态。
//!
//! 重放语义：**本 crate 不重放已产出事件的流**（生成式无续传）；
//! [`AigwError::is_retryable`] 只回答「重发同一请求是否值得」，重试归调用方策略
//! ——辅助调用走 [`crate::AigwClient::chat`] 的内部重试，会话主循环用
//! [`crate::ChatClient::chat_once`] 自管（可见、可中断、计数准确）。工具调用要等流
//! 正常结束才执行，流失败时重发同一请求没有副作用。

use std::time::Duration;

use thiserror::Error;

use crate::classify::{ClassifiedError, ErrorKind};

/// 模型调用统一错误。
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum AigwError {
    /// 请求没能拿到可用响应，带类别（见模块注释）。
    #[error("{0}")]
    Rejected(ClassifiedError),
    /// 等响应头超时：`waited_secs` 内未收到响应头。
    #[error("等待模型响应超时（{waited_secs} 秒内未收到响应头）")]
    HeadTimeout { waited_secs: u64 },
    /// 已开始消费响应后断流；载荷说明具体形态。
    #[error("模型响应流中断（{0}）")]
    StreamInterrupted(StreamBreak),
}

impl AigwError {
    /// 本地产生的失败（没有上游原文）。
    pub fn local(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self::Rejected(ClassifiedError::local(kind, message))
    }

    /// 上游返回了 HTTP 错误状态。
    pub fn http(kind: ErrorKind, status: u16) -> Self {
        Self::Rejected(ClassifiedError::http(kind, status))
    }

    /// 类别（错误事件 detail.reason 的来源）。
    pub fn kind(&self) -> ErrorKind {
        self.classify().kind
    }

    /// 结构化错误（前端错误卡的唯一数据源）。
    pub fn classify(&self) -> ClassifiedError {
        match self {
            Self::Rejected(c) => c.clone(),
            Self::HeadTimeout { waited_secs } => ClassifiedError::local(
                ErrorKind::Timeout,
                format!("{waited_secs} 秒内未收到响应头"),
            ),
            Self::StreamInterrupted(brk) => {
                let (kind, retryable) = match brk {
                    // 空闲超时是「等不到后续数据」：归超时类（文案与重试裁决同队列）
                    StreamBreak::IdleTimeout => (ErrorKind::Timeout, true),
                    // 本地取消不是失败：不重试，调用方按用户中断收口
                    StreamBreak::Cancelled => (ErrorKind::StreamInterrupted, false),
                    _ => (ErrorKind::StreamInterrupted, true),
                };
                let mut c = ClassifiedError::local(kind, brk.to_string());
                c.retryable = retryable;
                c
            }
        }
    }

    /// 重发同一请求是否值得：确定性错误（密钥、余额、参数、地址、证书）与等响应头
    /// 超时恒 false，其余按类别。
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::HeadTimeout { .. } => false,
            other => other.classify().retryable,
        }
    }

    /// 是否出自本地取消（用户点了停止）：调用方按中断收口，不出错误卡。
    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::StreamInterrupted(StreamBreak::Cancelled))
    }

    /// 上游 `Retry-After`（限流时服务端要求等待的时长）。
    pub fn retry_after(&self) -> Option<Duration> {
        self.classify().retry_after
    }
}

impl From<ClassifiedError> for AigwError {
    fn from(c: ClassifiedError) -> Self {
        Self::Rejected(c)
    }
}

/// 流中断的具体形态（诊断口径：进错误卡文案，并决定重试）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamBreak {
    /// 空闲超时：响应开始后连续 [`crate::http::IO_TIMEOUT`] 无数据（直连上游没有
    /// 心跳，它是存活检测——流中途停顿这么久即判定对端已死）
    IdleTimeout,
    /// 连接被重置/中止，或写入失败
    ConnectionReset,
    /// 连接在对端未发完时关闭：声明长度未读完 / chunk 帧不完整 / 行读到一半
    ClosedEarly,
    /// 响应体正常结束但既无 [DONE] 也无 finish_reason（流未正常收尾）
    EndedWithoutDone,
    /// 本地取消（取消旗置位后等待期主动断开）
    Cancelled,
}

impl std::fmt::Display for StreamBreak {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::IdleTimeout => write!(
                f,
                "连续 {} 秒无数据，空闲超时",
                crate::http::IO_TIMEOUT.as_secs()
            ),
            Self::ConnectionReset => f.write_str("连接被重置"),
            Self::ClosedEarly => f.write_str("连接提前关闭"),
            Self::EndedWithoutDone => f.write_str("响应流提前结束（缺少结束标记）"),
            Self::Cancelled => f.write_str("已取消"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_verdict_follows_category() {
        use ErrorKind::*;
        assert!(AigwError::local(ConnectFailed, "连接被拒绝").is_retryable());
        assert!(AigwError::http(RateLimit, 429).is_retryable());
        assert!(AigwError::http(ServerError, 500).is_retryable());
        assert!(!AigwError::http(Auth, 401).is_retryable());
        assert!(!AigwError::http(Billing, 402).is_retryable());
        assert!(!AigwError::local(NotConfigured, "尚未配置").is_retryable());
        assert!(!AigwError::local(Tls, "证书过期").is_retryable());
        assert!(!AigwError::local(BadEndpoint, "返回了网页").is_retryable());
        assert!(!AigwError::local(Protocol, "坏 chunked 帧").is_retryable());
    }

    /// 等响应头超时：归超时类，但立即重发无益
    #[test]
    fn head_timeout_is_timeout_but_not_retryable() {
        let e = AigwError::HeadTimeout { waited_secs: 330 };
        assert_eq!(e.kind(), ErrorKind::Timeout);
        assert!(!e.is_retryable());
        assert!(e.to_string().contains("330 秒"));
    }

    /// 流中断各形态的类别与重试裁决：空闲超时归超时；取消不重试且可识别
    #[test]
    fn stream_break_mapping() {
        let idle = AigwError::StreamInterrupted(StreamBreak::IdleTimeout);
        assert_eq!(idle.kind(), ErrorKind::Timeout);
        assert!(idle.is_retryable());

        let reset = AigwError::StreamInterrupted(StreamBreak::ConnectionReset);
        assert_eq!(reset.kind(), ErrorKind::StreamInterrupted);
        assert!(reset.is_retryable());
        assert!(!reset.is_cancelled());

        let cancelled = AigwError::StreamInterrupted(StreamBreak::Cancelled);
        assert!(cancelled.is_cancelled());
        assert!(!cancelled.is_retryable());
    }

    /// 分类结果原样保留：类别、状态码、上游原文、Retry-After、点名参数
    #[test]
    fn rejected_preserves_classified_error() {
        let c = crate::classify::classify_http_status(
            429,
            r#"{"error":{"message":"Rate limit reached","code":"429"}}"#,
            Some(Duration::from_secs(7)),
        );
        let e = AigwError::from(c);
        assert_eq!(e.kind(), ErrorKind::RateLimit);
        assert_eq!(e.retry_after(), Some(Duration::from_secs(7)));
        assert!(e.to_string().contains("请求过于频繁"));
        assert!(e.to_string().contains("Rate limit reached"));
    }
}
