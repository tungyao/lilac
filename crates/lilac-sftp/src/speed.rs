//! Sliding-window throughput and ETA estimation, plus a token-bucket
//! [`RateLimiter`] shared by transfer pumps.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;

/// Sliding-window speed meter. Keeps cumulative byte samples over a short
/// window (2 seconds by default) and derives bytes/second from the endpoints.
#[derive(Debug, Clone)]
pub(crate) struct SpeedMeter {
    window: Duration,
    samples: VecDeque<(Instant, u64)>,
    last_speed_bps: f64,
}

impl SpeedMeter {
    pub(crate) fn new() -> Self {
        Self {
            window: Duration::from_secs(2),
            samples: VecDeque::with_capacity(32),
            last_speed_bps: 0.0,
        }
    }

    /// Record a new cumulative transfer total measured at `now`.
    /// Returns the current speed estimate in bytes per second.
    pub(crate) fn update(&mut self, transferred: u64, now: Instant) -> f64 {
        if let Some((_, last_bytes)) = self.samples.back()
            && transferred < *last_bytes
        {
            // Progress restarted (source changed / non-resumable retry).
            self.samples.clear();
            self.last_speed_bps = 0.0;
        }

        self.samples.push_back((now, transferred));
        while self.samples.len() > 2 {
            let oldest = self.samples.front().copied().unwrap();
            if now.saturating_duration_since(oldest.0) > self.window {
                self.samples.pop_front();
            } else {
                break;
            }
        }
        if self.samples.len() > 512 {
            let drop = self.samples.len() - 512;
            self.samples.drain(..drop);
        }

        if let (Some(&(t0, b0)), Some(&(t1, b1))) = (self.samples.front(), self.samples.back()) {
            let dt = t1.saturating_duration_since(t0).as_secs_f64();
            if dt > 0.0 && b1 >= b0 {
                self.last_speed_bps = (b1 - b0) as f64 / dt;
            }
        }
        self.last_speed_bps
    }

    pub(crate) fn speed_bps(&self) -> f64 {
        self.last_speed_bps
    }
}

impl Default for SpeedMeter {
    fn default() -> Self {
        Self::new()
    }
}

/// Token-bucket rate limiter for transfer pumps.
///
/// `None` limit (stored as 0) means unlimited. While paused, acquirers wait
/// without accumulating tokens, so resuming does not produce a burst beyond
/// one second's worth of tokens. All waits are cancellation-aware.
#[derive(Debug)]
pub struct RateLimiter {
    limit_bps: AtomicU64,
    paused: AtomicBool,
    state: Mutex<(f64, Instant)>,
}

impl RateLimiter {
    /// New limiter: unlimited and not paused.
    pub fn new() -> Self {
        Self {
            limit_bps: AtomicU64::new(0),
            paused: AtomicBool::new(false),
            state: Mutex::new((0.0, Instant::now())),
        }
    }

    /// Set the throughput cap in bytes/second (`None` = unlimited).
    pub fn set_limit_bps(&self, bps: Option<u64>) {
        self.limit_bps.store(bps.unwrap_or(0), Ordering::Relaxed);
    }

    /// Current throughput cap (`None` = unlimited).
    pub fn limit_bps(&self) -> Option<u64> {
        match self.limit_bps.load(Ordering::Relaxed) {
            0 => None,
            v => Some(v),
        }
    }

    /// Pause or resume transfers gated by this limiter.
    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }

    /// Whether transfers gated by this limiter are paused.
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    /// Wait until `bytes` worth of tokens are available. Returns `Err(())`
    /// when `cancel` fires.
    pub async fn acquire(&self, bytes: u64, cancel: &CancellationToken) -> Result<(), ()> {
        if bytes == 0 || cancel.is_cancelled() {
            return if cancel.is_cancelled() {
                Err(())
            } else {
                Ok(())
            };
        }
        loop {
            if cancel.is_cancelled() {
                return Err(());
            }
            if self.paused.load(Ordering::Relaxed) {
                // Do not accumulate tokens while paused.
                if let Ok(mut guard) = self.state.lock() {
                    guard.1 = Instant::now();
                }
                tokio::select! {
                    _ = cancel.cancelled() => return Err(()),
                    _ = tokio::time::sleep(Duration::from_millis(100)) => {}
                }
                continue;
            }
            let limit = self.limit_bps.load(Ordering::Relaxed);
            if limit == 0 {
                return Ok(());
            }
            let wait = {
                let mut guard = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let now = Instant::now();
                let elapsed = now.saturating_duration_since(guard.1).as_secs_f64();
                let cap = (limit as f64).max(bytes as f64);
                guard.0 = (guard.0 + elapsed * limit as f64).min(cap);
                guard.1 = now;
                if guard.0 >= bytes as f64 {
                    guard.0 -= bytes as f64;
                    return Ok(());
                }
                let deficit_secs = (bytes as f64 - guard.0) / limit as f64;
                Duration::from_secs_f64(deficit_secs.min(0.25))
            };
            tokio::select! {
                _ = cancel.cancelled() => return Err(()),
                _ = tokio::time::sleep(wait) => {}
            }
        }
    }
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::new()
    }
}

/// Estimate remaining seconds for `remaining` bytes at `speed_bps`.
pub(crate) fn eta_secs(remaining: u64, speed_bps: f64) -> Option<u64> {
    if remaining == 0 {
        return Some(0);
    }
    if !speed_bps.is_finite() || speed_bps <= 0.5 {
        return None;
    }
    Some(((remaining as f64) / speed_bps).ceil() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_is_computed_over_window() {
        let t0 = Instant::now();
        let mut m = SpeedMeter::new();
        assert_eq!(m.update(0, t0), 0.0);
        let s = m.update(1024 * 1024, t0 + Duration::from_millis(500));
        assert!((s - 2.0 * 1024.0 * 1024.0).abs() < 1.0, "speed={s}");
        let s = m.update(2 * 1024 * 1024, t0 + Duration::from_millis(1000));
        assert!((s - 2.0 * 1024.0 * 1024.0).abs() < 1.0, "speed={s}");
    }

    #[test]
    fn reset_clears_meter() {
        let t0 = Instant::now();
        let mut m = SpeedMeter::new();
        m.update(1000, t0);
        let s = m.update(500, t0 + Duration::from_secs(1));
        assert_eq!(s, 0.0);
        let s = m.update(600, t0 + Duration::from_secs(2));
        assert!(s > 0.0);
    }

    fn block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    #[test]
    fn rate_limiter_unlimited_is_immediate() {
        let limiter = RateLimiter::new();
        assert_eq!(limiter.limit_bps(), None);
        let cancel = CancellationToken::new();
        let started = Instant::now();
        block_on(limiter.acquire(1 << 20, &cancel)).unwrap();
        assert!(started.elapsed() < Duration::from_millis(50));
        // Cancellation still honoured when unlimited.
        cancel.cancel();
        assert!(block_on(limiter.acquire(1, &cancel)).is_err());
    }

    #[test]
    fn rate_limiter_throttles_to_configured_rate() {
        let limiter = RateLimiter::new();
        limiter.set_limit_bps(Some(10_000));
        assert_eq!(limiter.limit_bps(), Some(10_000));
        let cancel = CancellationToken::new();
        let started = Instant::now();
        // First 10_000 bytes: bucket cap is one second, so this is immediate.
        block_on(limiter.acquire(10_000, &cancel)).unwrap();
        // Second 10_000 bytes must wait ~1s for refill.
        block_on(limiter.acquire(10_000, &cancel)).unwrap();
        assert!(
            started.elapsed() >= Duration::from_millis(700),
            "elapsed={:?}",
            started.elapsed()
        );
    }

    #[test]
    fn rate_limiter_pause_blocks_until_resumed() {
        let limiter = std::sync::Arc::new(RateLimiter::new());
        limiter.set_paused(true);
        assert!(limiter.is_paused());
        let gate = limiter.clone();
        let check = limiter.clone();
        let cancel = CancellationToken::new();
        let started = Instant::now();
        let result = block_on(async move {
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(150)).await;
                gate.set_paused(false);
            });
            limiter.acquire(1024, &cancel).await
        });
        assert!(result.is_ok());
        assert!(started.elapsed() >= Duration::from_millis(120));
        assert!(!check.is_paused());
    }

    #[test]
    fn eta_cases() {
        assert_eq!(eta_secs(0, 0.0), Some(0));
        assert_eq!(eta_secs(100, 0.0), None);
        assert_eq!(eta_secs(1000, 1000.0), Some(1));
        assert_eq!(eta_secs(1001, 1000.0), Some(2));
        assert_eq!(eta_secs(1, f64::NAN), None);
    }
}
