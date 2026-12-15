// SPDX-License-Identifier: AGPL-3.0-only
//! Switch-path latency: from the `focus.activate` call to the return, which
//! covers validation, the in-memory install, `focus.changed` publication and
//! the input-route delivery. Since C3.1 the state-file write of a focus-only
//! change happens after the return, on the registry's writer thread, so it is
//! not part of the sample.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use serde::Serialize;

/// Samples kept for the percentiles (the most recent ones).
pub const WINDOW: usize = 4096;

#[derive(Default)]
pub struct LatencyRecorder {
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    samples: VecDeque<u64>,
    total: u64,
}

/// Percentiles over the window, in microseconds.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct LatencySummary {
    /// Switches recorded since start (the window holds at most [`WINDOW`]).
    pub count: u64,
    pub window: usize,
    pub p50_us: f64,
    pub p99_us: f64,
    pub max_us: f64,
}

/// Nearest-rank percentile of sorted samples.
fn rank(sorted: &[u64], p: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let n = sorted.len();
    let i = ((p / 100.0) * n as f64).ceil() as usize;
    sorted[i.clamp(1, n) - 1]
}

impl LatencyRecorder {
    pub fn record(&self, d: Duration) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.samples.len() == WINDOW {
            g.samples.pop_front();
        }
        g.samples.push_back(u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
        g.total += 1;
    }

    pub fn summary(&self) -> LatencySummary {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut s: Vec<u64> = g.samples.iter().copied().collect();
        s.sort_unstable();
        let us = |ns: u64| ns as f64 / 1000.0;
        LatencySummary {
            count: g.total,
            window: s.len(),
            p50_us: us(rank(&s, 50.0)),
            p99_us: us(rank(&s, 99.0)),
            max_us: us(s.last().copied().unwrap_or(0)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_rank() {
        let r = LatencyRecorder::default();
        for i in 1..=100u64 {
            r.record(Duration::from_micros(i));
        }
        let s = r.summary();
        assert_eq!((s.count, s.window), (100, 100));
        assert_eq!(s.p50_us, 50.0);
        assert_eq!(s.p99_us, 99.0);
        assert_eq!(s.max_us, 100.0);
    }

    #[test]
    fn window_is_bounded() {
        let r = LatencyRecorder::default();
        for _ in 0..WINDOW + 10 {
            r.record(Duration::from_nanos(1));
        }
        let s = r.summary();
        assert_eq!(s.window, WINDOW);
        assert_eq!(s.count, (WINDOW + 10) as u64);
    }
}
