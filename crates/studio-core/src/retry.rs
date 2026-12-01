//! 出站请求的重试与退避。
//!
//! 参考实现的 `resolveRetryPolicy` 有三个旋钮：`maxRetries` / `retryableCodes` /
//! `backoff{initialDelayMs, maxDelayMs, jitterRatio}`。这里照同一套做，理由一样：
//!
//! 1. **只重试「再试一次可能就成功」的失败** —— 429 限流、5xx、网络抖动。
//!    401/403/400 重试一百次也还是那个结果，只会把用户的等待时间拉长。
//! 2. **指数退避 + 抖动**。没有退避的立即重试等于对上游发起一次小型攻击，
//!    限流反而更久；没有抖动则多个任务会同步重试，形成尖峰。
//! 3. **总时长有上限**。用户等不了无限久，超了就该老实报错，而不是继续挂着他。

use std::time::Duration;

/// 一次重试决策的结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetryDecision {
    /// 再等等，然后重试。
    RetryAfter(Duration),
    /// 到此为止，把错误原样交上去。
    GiveUp,
}

/// 重试策略。默认值照参考实现：3 次、起始 500ms、封顶 8s、抖动 20%。
#[derive(Clone, Copy, Debug)]
pub struct RetryPolicy {
    pub max_retries: u32,
    pub initial_delay: Duration,
    pub max_delay: Duration,
    /// 0..1；0 表示不抖动。
    pub jitter_ratio: f32,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 3,
            initial_delay: Duration::from_millis(500),
            max_delay: Duration::from_secs(8),
            jitter_ratio: 0.2,
        }
    }
}

impl RetryPolicy {
    /// 第 `attempt` 次失败之后该怎么做（attempt 从 0 开始数）。
    ///
    /// `retryable` 来自上游错误的语义（429 / 5xx / 网络），由调用方判断 ——
    /// 这一层不该去猜 HTTP 状态码，那是适配器的事。
    pub fn decide(&self, attempt: u32, retryable: bool, seed: u64) -> RetryDecision {
        if !retryable || attempt >= self.max_retries {
            return RetryDecision::GiveUp;
        }
        // 指数退避：500ms、1s、2s、4s…… 封顶 max_delay。
        let factor = 1u32 << attempt.min(16);
        let base = self.initial_delay.saturating_mul(factor);
        let capped = base.min(self.max_delay);
        RetryDecision::RetryAfter(self.apply_jitter(capped, seed))
    }

    /// 抖动：把等待时间随机化 ±jitter_ratio，避免多个任务同时重试。
    ///
    /// 用调用方传进来的 seed 而不是系统时钟：测试里要能复现。
    fn apply_jitter(&self, delay: Duration, seed: u64) -> Duration {
        if self.jitter_ratio <= 0.0 {
            return delay;
        }
        // xorshift：够用、无依赖、可复现。
        let mut x = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        x ^= x >> 33;
        x = x.wrapping_mul(0xff51afd7ed558ccd);
        x ^= x >> 33;
        // 映射到 [-1, 1]
        let unit = ((x >> 11) as f64) / ((1u64 << 53) as f64);
        let signed = (unit * 2.0 - 1.0) as f32;
        let ratio = 1.0 + signed * self.jitter_ratio;
        let ms = (delay.as_millis() as f32) * ratio.clamp(0.1, 5.0);
        Duration::from_millis(ms.max(1.0) as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_retryable_failures_give_up_immediately() {
        let policy = RetryPolicy::default();
        assert_eq!(policy.decide(0, false, 1), RetryDecision::GiveUp);
        // 即使还有次数，不可重试就到此为止。
        assert_eq!(policy.decide(0, false, 999), RetryDecision::GiveUp);
    }

    #[test]
    fn retries_stop_at_the_configured_limit() {
        let policy = RetryPolicy { max_retries: 2, ..Default::default() };
        assert!(matches!(policy.decide(0, true, 7), RetryDecision::RetryAfter(_)));
        assert!(matches!(policy.decide(1, true, 7), RetryDecision::RetryAfter(_)));
        // 第 3 次（attempt=2）到顶了。
        assert_eq!(policy.decide(2, true, 7), RetryDecision::GiveUp);
    }

    #[test]
    fn delays_grow_exponentially_and_are_capped() {
        let policy = RetryPolicy {
            max_retries: 10,
            initial_delay: Duration::from_millis(200),
            max_delay: Duration::from_millis(1000),
            jitter_ratio: 0.0,
        };
        let d0 = delay(policy.decide(0, true, 1));
        let d1 = delay(policy.decide(1, true, 1));
        let d2 = delay(policy.decide(2, true, 1));
        assert_eq!(d0, Duration::from_millis(200));
        assert_eq!(d1, Duration::from_millis(400));
        assert_eq!(d2, Duration::from_millis(800));
        // 第 4 次本该 1600ms，被 max_delay 压回 1000ms。
        let d3 = delay(policy.decide(3, true, 1));
        assert_eq!(d3, Duration::from_millis(1000), "超过上限应被封顶");
    }

    #[test]
    fn jitter_stays_within_the_requested_band() {
        let policy = RetryPolicy {
            max_retries: 10,
            initial_delay: Duration::from_millis(1000),
            max_delay: Duration::from_secs(10),
            jitter_ratio: 0.2,
        };
        // 抖动 ±20% → 800..=1200ms
        for seed in 0..200u64 {
            let d = delay(policy.decide(0, true, seed));
            assert!(d >= Duration::from_millis(799), "seed={seed} d={d:?}");
            assert!(d <= Duration::from_millis(1201), "seed={seed} d={d:?}");
        }
    }

    #[test]
    fn jitter_actually_varies_across_seeds() {
        let policy = RetryPolicy { jitter_ratio: 0.3, ..Default::default() };
        let a = delay(policy.decide(0, true, 1));
        let b = delay(policy.decide(0, true, 12345));
        assert_ne!(a, b, "不同 seed 应当给出不同的等待时间");
    }

    fn delay(decision: RetryDecision) -> Duration {
        match decision {
            RetryDecision::RetryAfter(d) => d,
            RetryDecision::GiveUp => panic!("期望重试，实际放弃"),
        }
    }
}
