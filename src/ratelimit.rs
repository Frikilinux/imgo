use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

struct Bucket {
    tokens: f64,
    last_refill: Instant,
}

/// Simple in-memory token bucket keyed by client identity (IP or API key).
///
/// This is intentionally process-local: with multiple replicas each one keeps
/// its own counters. For a single instance (the current target) it is enough.
pub struct RateLimiter {
    rate_per_second: f64,
    burst: f64,
    buckets: Mutex<HashMap<String, Bucket>>,
}

impl RateLimiter {
    pub fn new(per_minute: u32, burst: u32) -> Self {
        Self {
            rate_per_second: per_minute as f64 / 60.0,
            burst: burst.max(1) as f64,
            buckets: Mutex::new(HashMap::new()),
        }
    }

    /// Returns `Err(retry_after_seconds)` when the request must be rejected.
    /// A `per_minute` of zero disables rate limiting.
    pub fn check(&self, key: &str) -> Result<(), u64> {
        if self.rate_per_second <= 0.0 {
            return Ok(());
        }

        let now = Instant::now();
        let mut buckets = self
            .buckets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let bucket = buckets.entry(key.to_string()).or_insert(Bucket {
            tokens: self.burst,
            last_refill: now,
        });

        let elapsed = now
            .saturating_duration_since(bucket.last_refill)
            .as_secs_f64();
        bucket.tokens = (bucket.tokens + elapsed * self.rate_per_second).min(self.burst);
        bucket.last_refill = now;

        if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            Ok(())
        } else {
            let missing = 1.0 - bucket.tokens;
            let seconds = (missing / self.rate_per_second).ceil() as u64;
            Err(seconds.max(1))
        }
    }

    /// Drops buckets that have been idle long enough to be irrelevant.
    pub fn cleanup(&self) {
        let now = Instant::now();
        let mut buckets = self
            .buckets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        buckets.retain(|_, bucket| {
            now.saturating_duration_since(bucket.last_refill) < Duration::from_secs(600)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_after_burst() {
        let limiter = RateLimiter::new(1, 2);
        assert!(limiter.check("ip:1").is_ok());
        assert!(limiter.check("ip:1").is_ok());
        let retry = limiter.check("ip:1").unwrap_err();
        assert!(retry >= 1);
        assert!(limiter.check("ip:2").is_ok());
    }

    #[test]
    fn zero_rate_disables_limit() {
        let limiter = RateLimiter::new(0, 1);
        for _ in 0..100 {
            assert!(limiter.check("ip:1").is_ok());
        }
    }
}
