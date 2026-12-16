//! Sliding-window throughput and ETA estimation.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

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

    #[test]
    fn eta_cases() {
        assert_eq!(eta_secs(0, 0.0), Some(0));
        assert_eq!(eta_secs(100, 0.0), None);
        assert_eq!(eta_secs(1000, 1000.0), Some(1));
        assert_eq!(eta_secs(1001, 1000.0), Some(2));
        assert_eq!(eta_secs(1, f64::NAN), None);
    }
}
