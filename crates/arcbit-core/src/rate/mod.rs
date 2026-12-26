//! Async hierarchical token-bucket rate limiter and sliding-window speed meter.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Async token-bucket rate limiter (`limit_bps == 0` means unlimited).
pub struct RateLimiter {
    limit_bps: AtomicU64,
    bucket: Mutex<BucketState>,
}

struct BucketState {
    tokens: f64,
    last_refill: Instant,
}

impl RateLimiter {
    pub fn new(limit_bps: u64) -> Self {
        Self {
            limit_bps: AtomicU64::new(limit_bps),
            bucket: Mutex::new(BucketState {
                tokens: limit_bps as f64,
                last_refill: Instant::now(),
            }),
        }
    }

    pub fn set_limit(&self, limit_bps: u64) {
        self.limit_bps.store(limit_bps, Ordering::Relaxed);
        if let Ok(mut b) = self.bucket.lock() {
            b.tokens = b.tokens.min(limit_bps as f64);
            b.last_refill = Instant::now();
        }
    }

    pub fn limit(&self) -> u64 {
        self.limit_bps.load(Ordering::Relaxed)
    }

    /// Wait until `bytes` tokens are available. Immediately returns if unlimited (`0`).
    pub async fn acquire(&self, bytes: usize) {
        let mut remaining = bytes as f64;
        while remaining > 0.0 {
            let limit = self.limit_bps.load(Ordering::Relaxed);
            if limit == 0 {
                return;
            }
            let wait_dur = {
                let mut state = self.bucket.lock().unwrap();
                let now = Instant::now();
                let elapsed = now.duration_since(state.last_refill).as_secs_f64();
                state.last_refill = now;
                let max_burst = (limit as f64).max(32_768.0);
                state.tokens = (state.tokens + elapsed * (limit as f64)).min(max_burst);

                if state.tokens >= remaining {
                    state.tokens -= remaining;
                    remaining = 0.0;
                    None
                } else if state.tokens > 0.0 {
                    remaining -= state.tokens;
                    state.tokens = 0.0;
                    let secs = (remaining / (limit as f64)).min(0.05);
                    Some(Duration::from_secs_f64(secs.max(0.005)))
                } else {
                    let secs = (remaining / (limit as f64)).min(0.05);
                    Some(Duration::from_secs_f64(secs.max(0.005)))
                }
            };
            if let Some(d) = wait_dur {
                tokio::time::sleep(d).await;
            }
        }
    }
}

/// Sliding-window throughput meter (defaults to 3-second smoothing window).
#[derive(Debug)]
pub struct SpeedMeter {
    window: Duration,
    samples: VecDeque<(Instant, u64)>,
    window_bytes: u64,
    total_bytes: u64,
}

impl SpeedMeter {
    pub fn new(window: Duration) -> Self {
        Self {
            window,
            samples: VecDeque::new(),
            window_bytes: 0,
            total_bytes: 0,
        }
    }

    pub fn record(&mut self, bytes: u64) {
        let now = Instant::now();
        self.total_bytes += bytes;
        self.window_bytes += bytes;
        self.samples.push_back((now, bytes));
        self.prune(now);
    }

    pub fn bytes_per_sec(&mut self) -> u64 {
        let now = Instant::now();
        self.prune(now);
        if self.window_bytes == 0 {
            return 0;
        }
        let span = self
            .samples
            .front()
            .map(|(t, _)| now.duration_since(*t).as_secs_f64().max(0.5))
            .unwrap_or(1.0)
            .min(self.window.as_secs_f64());
        (self.window_bytes as f64 / span) as u64
    }

    pub fn total(&self) -> u64 {
        self.total_bytes
    }

    pub fn set_initial_total(&mut self, total: u64) {
        self.total_bytes = total;
    }

    fn prune(&mut self, now: Instant) {
        while let Some(&(t, b)) = self.samples.front() {
            if now.duration_since(t) > self.window {
                self.samples.pop_front();
                self.window_bytes = self.window_bytes.saturating_sub(b);
            } else {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn unlimited_returns_immediately() {
        let rl = RateLimiter::new(0);
        let start = Instant::now();
        rl.acquire(10_000_000).await;
        assert!(start.elapsed() < Duration::from_millis(50));
    }

    #[tokio::test]
    async fn enforces_rate_cap() {
        // 200 KB/s cap, request 100 KB after draining burst -> takes ~250-600ms
        let rl = RateLimiter::new(200_000);
        // Drain initial burst
        rl.acquire(200_000).await;
        let start = Instant::now();
        rl.acquire(60_000).await;
        let elapsed = start.elapsed();
        assert!(elapsed >= Duration::from_millis(200));
    }
}
