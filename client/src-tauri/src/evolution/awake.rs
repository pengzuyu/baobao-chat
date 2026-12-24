//! D57 v6 §4.1：清醒时钟（照 Orca `awake-clock.ts` 的口径，Rust 采样实现）。
//!
//! 为什么需要它：合盖两小时，墙钟照走，于是「claim 心跳超时」「本轮超预算」
//! 「这张卡停了两天」全部误判——醒来一瞬间把在跑的 worker 判丢、把 lead 轮杀掉。
//! 本模块只回答一个问题：**这台机器真正醒着的时长**（睡眠期不推进），
//! 于是所有超时口径换成它；墙钟只用于展示与用户/负责人设的绝对时刻。
//!
//! 判睡的两种证据（Orca 同款，缺一不可）：
//! - 单调钟走了很远（Linux CLOCK_MONOTONIC 计睡时就是它）；
//! - 墙钟比单调钟走得多（macOS/Windows 的单调钟不计睡，只剩墙钟差可看）。
//!
//! 没有任何 OS 电源事件依赖——Windows/Linux 没有可靠通知，Orca 的 orcad 也是纯采样。

use std::sync::Mutex;
use std::time::Instant;

/// 两次采样之间超过这么久，就认为进程没在跑（睡眠或 App Nap 级停摆）
const SLEEP_GAP_MS: i64 = 60_000;

/// 醒来后要持续清醒这么久才允许起模型调用：dark wake（macOS 维护唤醒 / Power Nap）
/// 只持续几秒，在里面起一轮只会被下一次睡眠截断
pub const WAKE_SETTLE_MS: i64 = 120_000;

struct Inner {
    started_wall: i64,
    started_mono: Instant,
    /// 累计睡眠时长（ms）
    slept_ms: i64,
    last_wall: i64,
    last_mono_ms: i64,
    /// 最近一次醒来时的「清醒时长」读数
    last_wake_awake: i64,
    /// 判过几次睡（轮记录据此标 sleep_cut）
    sleeps: u32,
}

/// 进程级清醒时钟（tick 单线程使用；Mutex 只为 worker 线程读得到）
pub struct AwakeClock {
    inner: Mutex<Inner>,
}

impl AwakeClock {
    pub fn new() -> Self {
        let wall = wall_ms();
        Self {
            inner: Mutex::new(Inner {
                started_wall: wall,
                started_mono: Instant::now(),
                slept_ms: 0,
                last_wall: wall,
                last_mono_ms: 0,
                last_wake_awake: 0,
                sleeps: 0,
            }),
        }
    }

    /// 清醒毫秒（睡眠期不推进）
    pub fn now_ms(&self) -> i64 {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let awake = observe(&mut g);
        g.started_wall + awake
    }

    /// 是否已「醒稳」（醒来后持续清醒 ≥ WAKE_SETTLE_MS；刚启动也算醒稳）
    pub fn settled(&self) -> bool {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let awake = observe(&mut g);
        // 启动以来没判过睡：没有醒来历史，直接可用
        g.sleeps == 0 || awake - g.last_wake_awake >= WAKE_SETTLE_MS
    }

    /// 判过的睡眠次数（轮开始时取一次、收口时再取，变大=这一轮被睡眠截断）
    pub fn sleeps(&self) -> u32 {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        observe(&mut g);
        g.sleeps
    }
}

impl Default for AwakeClock {
    fn default() -> Self {
        Self::new()
    }
}

/// 采样一次并把「进程没在跑的那段」记成睡眠
fn observe(g: &mut Inner) -> i64 {
    let wall = wall_ms();
    let mono = g.started_mono.elapsed().as_millis() as i64;
    let mono_gap = mono - g.last_mono_ms;
    let wall_gap = wall - g.last_wall;
    // 墙钟走得比单调钟多出来的部分 = 睡眠期（单调钟计睡时差额≈0，由 mono_gap 兜底）
    let extra = (wall_gap - mono_gap).max(0);
    if mono_gap > SLEEP_GAP_MS || extra > SLEEP_GAP_MS {
        g.slept_ms += extra.max(mono_gap);
        g.sleeps = g.sleeps.saturating_add(1);
        g.last_wake_awake = mono - g.slept_ms;
    }
    g.last_wall = wall;
    g.last_mono_ms = mono;
    mono - g.slept_ms
}

fn wall_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_clock_is_settled_and_monotonic() {
        let c = AwakeClock::new();
        assert!(c.settled(), "刚启动应当直接可用（没有醒来历史）");
        let a = c.now_ms();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let b = c.now_ms();
        assert!(b >= a);
        assert_eq!(c.sleeps(), 0);
    }

    #[test]
    fn sleep_gap_is_excluded_from_awake_time() {
        let mut g = Inner {
            started_wall: 1_000_000,
            started_mono: Instant::now(),
            slept_ms: 0,
            last_wall: 1_000_000,
            last_mono_ms: 0,
            last_wake_awake: 0,
            sleeps: 0,
        };
        // 假装上次采样在 10ms 前，但墙钟已经走了 2 小时（合盖两小时）
        g.last_mono_ms = 10;
        g.last_wall = 1_000_000 - 2 * 3_600_000;
        let awake = observe(&mut g);
        assert_eq!(g.sleeps, 1);
        // 清醒时长只算真实运行的 ~10ms 级，不把两小时算进来
        assert!(awake < 60_000, "awake={awake}");
        assert!(g.slept_ms >= 2 * 3_600_000 - 60_000);
    }
}
