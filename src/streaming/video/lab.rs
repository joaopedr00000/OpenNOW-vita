// SPDX-License-Identifier: MPL-2.0
//! Bounded per-stage timing windows for Latency Lab 0.1.
//! No per-frame logging, allocation or network traffic.
use std::sync::Mutex;
use std::time::Duration;

#[derive(Default)]
struct Window {
    count: u64,
    sum_us: u64,
    max_us: u64,
    buckets: [u64; 12],
}

// Upper bounds in microseconds; final bucket is overflow.
const BOUNDS: [u64; 11] = [100, 250, 500, 1000, 2000, 4000, 8000, 16000, 33000, 66000, 125000];

#[derive(Default)]
pub struct LabTiming(Mutex<Window>);

impl LabTiming {
    pub fn record(&self, elapsed: Duration) {
        let us = elapsed.as_micros().min(u64::MAX as u128) as u64;
        if let Ok(mut w) = self.0.lock() {
            w.count = w.count.saturating_add(1);
            w.sum_us = w.sum_us.saturating_add(us);
            w.max_us = w.max_us.max(us);
            let bucket = BOUNDS.iter().position(|&bound| us <= bound).unwrap_or(BOUNDS.len());
            w.buckets[bucket] = w.buckets[bucket].saturating_add(1);
        }
    }

    /// count/mean_us/p95_upper_us/max_us; '-' means no samples or overflow.
    pub fn take(&self) -> String {
        let Ok(mut guard) = self.0.lock() else { return "0/-/-/-".into() };
        let w = std::mem::take(&mut *guard);
        drop(guard);
        if w.count == 0 { return "0/-/-/-".into(); }
        let rank = w.count.saturating_mul(95).div_ceil(100);
        let mut cumulative = 0u64;
        let bucket = w.buckets.iter().position(|&n| {
            cumulative = cumulative.saturating_add(n);
            cumulative >= rank
        });
        let p95 = bucket.and_then(|i| BOUNDS.get(i)).map(|v| v.to_string()).unwrap_or_else(|| ">125000".into());
        format!("{}/{}/{}/{}", w.count, w.sum_us / w.count, p95, w.max_us)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn empty_and_reset() {
        let t = LabTiming::default();
        assert_eq!(t.take(), "0/-/-/-");
        t.record(Duration::from_micros(150));
        t.record(Duration::from_micros(350));
        assert_eq!(t.take(), "2/250/500/350");
        assert_eq!(t.take(), "0/-/-/-");
    }
    #[test]
    fn overflow_is_explicit() {
        let t = LabTiming::default();
        t.record(Duration::from_millis(200));
        assert_eq!(t.take(), "1/200000/>125000/200000");
    }
}

pub const PROFILES: [u8; 10] = [0, 1, 2, 4, 7, 7, 4, 2, 1, 0];
pub const WINDOWS_PER_PHASE: usize = 6;
pub const WAKE: u8 = 1;
pub const DRAIN: u8 = 2;
pub const INPUT: u8 = 4;
pub fn profile_name(p: u8) -> &'static str {
    match p { 0 => "fixed", 1 => "wake", 2 => "drain", 4 => "input", 7 => "combined", _ => "unknown" }
}
#[cfg(test)]
#[test]
fn balanced_plan() {
    assert_eq!(PROFILES.len() * WINDOWS_PER_PHASE * 5, 300);
    for i in 0..5 { assert_eq!(PROFILES[i], PROFILES[9-i]); }
}
