//! 重试/退避策略（D11 §2.7 retry.rs；2026-12-02 回合韧性修订）。
//!
//! 旧口径（线性 500ms×n、n≤3，合计 3 秒）只够挡「连接被拒」这种瞬时失败——网关
//! 滚动发布/上游抖动十几秒的故障窗口 3 秒内必然耗尽，整个回合随之夭折。现口径：
//! - 指数退避叠加抖动：第 n 次重试前等待上限 `base×2^(n-1)`（封顶 `max_delay`），
//!   实际取 [上限/2, 上限] 随机——多客户端同时失败时错开重试洪峰；
//! - **时间预算**：自首次发起累计（含各次尝试自身耗时）不超过 `budget`，另设次数
//!   硬上限；等响应头超时这类「单次就耗尽预算」的失败自然不再重试；
//! - 什么算可重试见 [`crate::AigwError::is_transient`]，策略本身不区分失败种类；
//! - 两处使用：[`crate::AigwClient::chat`]（辅助调用——压缩/蒸馏/看图等一次性请求的
//!   内部重试）与会话主循环（[`crate::ChatClient::chat_once`] + 自管重试：可见、
//!   可被用户中断、重试计数准确）；
//! - 基数/预算可注入（测试加速）。

use std::time::{Duration, Instant};

/// 退避策略参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryPolicy {
    /// 重试时间预算：自首次发起累计（含各次尝试自身耗时与退避等待），超过即停。
    budget: Duration,
    /// 退避基数：第 n 次重试（n 从 1 起）前等待上限 base×2^(n-1)。
    backoff_base: Duration,
    /// 单次退避上限。
    max_delay: Duration,
    /// 重试次数硬上限（不含首发）：基数极小时（测试）预算形同虚设，靠它收口。
    max_retries: u32,
}

impl Default for RetryPolicy {
    /// 生产缺省：预算 60s；等待上限 1s/2s/4s/8s/16s 共 5 次重试（含尝试耗时在内
    /// 不超预算）——覆盖网关滚动发布与常见上游抖动窗口，又不让用户干等数分钟。
    fn default() -> Self {
        Self {
            budget: Duration::from_secs(60),
            backoff_base: Duration::from_secs(1),
            max_delay: Duration::from_secs(16),
            max_retries: 5,
        }
    }
}

impl RetryPolicy {
    /// 退避基数（测试加速：1ms）。
    pub fn with_backoff_base(mut self, base: Duration) -> Self {
        self.backoff_base = base;
        self
    }

    /// 时间预算（测试：压到 0 验证「预算耗尽不再重试」）。
    pub fn with_budget(mut self, budget: Duration) -> Self {
        self.budget = budget;
        self
    }

    /// 重试次数硬上限（不含首发）。
    pub fn max_retries(&self) -> u32 {
        self.max_retries
    }

    /// 已重试 `retries_used` 次后，下一次重试前的等待时长；None=不再重试
    /// （次数到顶，或等待后累计将超预算）。
    pub fn next_delay(&self, started: Instant, retries_used: u32) -> Option<Duration> {
        if retries_used >= self.max_retries {
            return None;
        }
        let exp = self
            .backoff_base
            .saturating_mul(1u32 << retries_used.min(16));
        let delay = jittered(exp.min(self.max_delay));
        if started.elapsed().saturating_add(delay) > self.budget {
            return None;
        }
        Some(delay)
    }
}

/// 全抖动：取 [cap/2, cap] 随机（上限保证退避节奏，随机错开并发重试）。
/// 无随机数依赖：线程本地 nanos 播种的 xorshift64，质量够抖动用。
fn jittered(cap: Duration) -> Duration {
    use std::sync::atomic::{AtomicU64, Ordering};
    static STATE: AtomicU64 = AtomicU64::new(0);
    let mut seed = STATE.load(Ordering::Relaxed);
    if seed == 0 {
        seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15)
            | 1;
    }
    seed ^= seed << 13;
    seed ^= seed >> 7;
    seed ^= seed << 17;
    STATE.store(seed, Ordering::Relaxed);
    let nanos = cap.as_nanos();
    let half = nanos / 2;
    if half == 0 {
        return cap;
    }
    Duration::from_nanos((half + u128::from(seed % (half as u64 + 1))) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 缺省：第 n 次重试等待落在 [上限/2, 上限]，上限 1s/2s/4s/8s/16s；
    /// 第 6 次（retries_used=5）次数到顶
    #[test]
    fn default_delays_grow_exponentially_within_bounds() {
        let policy = RetryPolicy::default();
        let started = Instant::now();
        for (n, cap_secs) in [1u64, 2, 4, 8, 16].into_iter().enumerate() {
            let cap = Duration::from_secs(cap_secs);
            let d = policy
                .next_delay(started, n as u32)
                .unwrap_or_else(|| panic!("第 {} 次重试应允许", n + 1));
            assert!(d >= cap / 2, "第 {} 次等待 {d:?} 低于半上限", n + 1);
            assert!(d <= cap, "第 {} 次等待 {d:?} 超上限", n + 1);
        }
        assert_eq!(policy.next_delay(started, 5), None, "次数硬上限");
    }

    /// 预算耗尽不再重试：预算 0 恒 None；缺省预算下首次发起已超过 60s 也 None
    #[test]
    fn budget_exhausted_stops_retrying() {
        let zero = RetryPolicy::default().with_budget(Duration::ZERO);
        assert_eq!(zero.next_delay(Instant::now(), 0), None);

        let policy = RetryPolicy::default();
        let long_ago = Instant::now() - Duration::from_secs(61);
        assert_eq!(policy.next_delay(long_ago, 0), None);
        // 预算边缘：已过 59.6s，余量不足 1s 档的最小抖动等待（0.5s）→ 不再重试；
        // 刚发起 30s 时放得下 → 仍可重试
        assert_eq!(
            policy.next_delay(Instant::now() - Duration::from_millis(59_600), 0),
            None
        );
        assert!(policy
            .next_delay(Instant::now() - Duration::from_secs(30), 0)
            .is_some());
    }

    /// 测试注入：1ms 基数仍受 5 次硬上限收口
    #[test]
    fn injectable_backoff_base_keeps_hard_cap() {
        let policy = RetryPolicy::default().with_backoff_base(Duration::from_millis(1));
        assert_eq!(policy.max_retries(), 5);
        let started = Instant::now();
        let d = policy.next_delay(started, 0).unwrap();
        assert!(d <= Duration::from_millis(1), "首退避 {d:?} 不应超 1ms");
        assert!(policy.next_delay(started, 4).is_some());
        assert_eq!(policy.next_delay(started, 5), None);
    }

    #[test]
    fn retryable_status_codes() {
        assert!(crate::error::is_retryable_status(429));
        assert!(crate::error::is_retryable_status(500));
        assert!(crate::error::is_retryable_status(503));
        assert!(!crate::error::is_retryable_status(400));
        assert!(!crate::error::is_retryable_status(401));
        assert!(!crate::error::is_retryable_status(404));
        assert!(!crate::error::is_retryable_status(200));
    }

    /// 流中错误帧没有 HTTP 状态可依：只认 8050 限流 / 8051 供应商不可用
    #[test]
    fn retryable_gateway_codes() {
        assert!(crate::error::is_retryable_gateway_code(8050));
        assert!(crate::error::is_retryable_gateway_code(8051));
        assert!(!crate::error::is_retryable_gateway_code(8052));
        assert!(!crate::error::is_retryable_gateway_code(9004));
    }
}
