// SPDX-License-Identifier: AGPL-3.0-only
//! Bound the number of frames awaiting dependency feedback at 60 fps.

const FPS: u64 = 60;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max: u8,
    /// Number of complete frames the caller can retain within its memory budget.
    pub memory_frames: u8,
    /// Maximum age of useful feedback, including processing time.
    pub deadline_ms: u64,
}

#[derive(Debug)]
pub struct Window {
    cap: u8,
    deadline_ms: u64,
    size: u8,
    trend: i8,
}

impl Window {
    /// Use the fixture's 100 ms feedback budget.
    pub fn new(max: u8) -> Self {
        Self::with_limits(Limits {
            max,
            memory_frames: max,
            deadline_ms: 100,
        })
    }

    /// One frame is always required to make progress. Zero limits disable
    /// pipelining; callers unable to retain even one frame must stop admission.
    pub fn with_limits(limits: Limits) -> Self {
        let slots = limits.deadline_ms.saturating_mul(FPS) / 1000;
        let cap = slots.min(u64::from(limits.max.min(limits.memory_frames)));
        Self {
            cap: cap.max(1) as u8,
            deadline_ms: limits.deadline_ms,
            size: 1,
            trend: 0,
        }
    }

    pub fn size(&self) -> u8 {
        self.size
    }

    /// Record one completed frame. A missed deadline invalidates the timing
    /// estimate; loss halves the speculative dependency chain immediately.
    pub fn observe(&mut self, elapsed_ms: u64, success: bool) {
        if elapsed_ms > self.deadline_ms || !success {
            self.size = if elapsed_ms > self.deadline_ms {
                1
            } else {
                (self.size / 2).max(1)
            };
            self.trend = 0;
            return;
        }

        // Cover the feedback interval, rounding fractional frames up. Require
        // consecutive votes in one direction so boundary jitter cancels out.
        let frames = elapsed_ms.saturating_mul(FPS).div_ceil(1000);
        let target = frames.clamp(1, u64::from(self.cap)) as u8;
        self.trend = match target.cmp(&self.size) {
            std::cmp::Ordering::Greater => self.trend.max(0) + 1,
            std::cmp::Ordering::Less => self.trend.min(0) - 1,
            std::cmp::Ordering::Equal => 0,
        };
        if self.trend.abs() == 3 {
            self.size = self.size.saturating_add_signed(self.trend.signum());
            self.trend = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples(w: &mut Window, ms: u64, count: usize) {
        for _ in 0..count {
            w.observe(ms, true);
        }
    }

    #[test]
    fn tracks_feedback_without_chasing_jitter() {
        let mut w = Window::new(8);
        assert_eq!(w.size(), 1);
        for _ in 0..10 {
            samples(&mut w, 17, 2);
            w.observe(16, true);
            assert_eq!(w.size(), 1);
        }
        samples(&mut w, 50, 3);
        assert_eq!(w.size(), 2);
        samples(&mut w, 50, 12);
        assert_eq!(w.size(), 3);
        samples(&mut w, 0, 6);
        assert_eq!(w.size(), 1);
    }

    #[test]
    fn loss_and_expiry_interrupt_growth() {
        let mut w = Window::new(8);
        samples(&mut w, 100, 11);
        assert_eq!(w.size(), 4);
        w.observe(50, false);
        assert_eq!(w.size(), 2);
        samples(&mut w, 100, 2);
        assert_eq!(w.size(), 2);
        w.observe(100, true);
        assert_eq!(w.size(), 3);
        w.observe(101, true);
        assert_eq!(w.size(), 1);
        w.observe(0, false);
        assert_eq!(w.size(), 1);
    }

    #[test]
    fn tightest_limit_wins() {
        for (max, memory_frames, deadline_ms, expected) in [
            (0, 8, 100, 1),
            (2, 8, 100, 2),
            (8, 3, 100, 3),
            (8, 8, 99, 5),
            (8, 8, 100, 6),
            (255, 255, u64::MAX, 255),
        ] {
            let mut w = Window::with_limits(Limits {
                max,
                memory_frames,
                deadline_ms,
            });
            samples(&mut w, deadline_ms, 800);
            assert_eq!(w.size(), expected);
        }
    }
}
