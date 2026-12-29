// SPDX-License-Identifier: AGPL-3.0-only
//! Receiver admission for pre-encoded alternatives of the same interval.
//! Callers supply local calibration and restrict the set to authorized inputs.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Representation {
    Baseline,
    High,
    Hevc,
    Av1,
    Elv1,
    Elv1Sequential,
    Delta,
}

pub struct Sample<'a> {
    pub kind: Representation,
    pub bytes: u64,
    pub restart_bytes: u64,
    pub rss_kib: u64,
    pub peak_error: u8,
    pub mse_millionths: u64,
    /// Cumulative host observations from a cold decode, in display order.
    pub ready_us: &'a [u64],
}

pub struct Receiver<'a> {
    pub supported: &'a [Representation],
    pub frames: usize,
    pub max_error: u8,
    pub max_rss_kib: u64,
    pub max_bytes: u64,
    pub deadline_us: u64,
    pub period_us: u64,
    pub queue_frames: usize,
    /// Relative weights in byte, decode microsecond, peak KiB and MSE millionth order.
    pub weights: [u64; 4],
}

impl Receiver<'_> {
    pub fn score(&self, s: &Sample<'_>) -> Option<u128> {
        let bytes = s.bytes.checked_add(s.restart_bytes)?;
        if self.frames == 0
            || self.period_us == 0
            || self.queue_frames == 0
            || s.ready_us.len() != self.frames
            || !self.supported.contains(&s.kind)
            || s.peak_error > self.max_error
            || s.rss_kib > self.max_rss_kib
            || bytes > self.max_bytes
            || s.bytes == 0
            || s.rss_kib == 0
        {
            return None;
        }
        // A full output queue stalls further decode until its oldest frame is presented.
        let mut previous = 0;
        let mut finish = 0u64;
        for (i, &ready) in s.ready_us.iter().enumerate() {
            let due = self
                .deadline_us
                .checked_add(self.period_us.checked_mul(i as u64)?)?;
            if i >= self.queue_frames {
                finish = finish.max(due - self.period_us * self.queue_frames as u64);
            }
            finish = finish.checked_add(ready.checked_sub(previous)?)?;
            if finish > due {
                return None;
            }
            previous = ready;
        }
        [bytes, previous, s.rss_kib, s.mse_millionths]
            .into_iter()
            .zip(self.weights)
            .try_fold(0u128, |total, (n, w)| {
                total.checked_add(u128::from(n) * u128::from(w))
            })
    }

    pub fn choose(&self, samples: &[Sample<'_>]) -> Option<Representation> {
        samples
            .iter()
            .filter_map(|s| Some((self.score(s)?, s.kind)))
            .min_by_key(|x| x.0)
            .map(|x| x.1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Representation::*;
    fn policy() -> Receiver<'static> {
        Receiver {
            supported: &[High, Elv1],
            frames: 3,
            max_error: 10,
            max_rss_kib: 100,
            max_bytes: 100,
            deadline_us: 10,
            period_us: 10,
            queue_frames: 2,
            weights: [1, 0, 0, 0],
        }
    }
    fn sample() -> Sample<'static> {
        Sample {
            kind: High,
            bytes: 50,
            restart_bytes: 0,
            rss_kib: 10,
            peak_error: 0,
            mse_millionths: 0,
            ready_us: &[1, 4, 18],
        }
    }
    #[test]
    fn bounded_queue() {
        let mut r = policy();
        assert!(r.score(&sample()).is_some());
        r.queue_frames = 1;
        assert!(r.score(&sample()).is_none());
    }
    #[test]
    fn hard_limits() {
        let r = policy();
        for s in [
            Sample {
                kind: Av1,
                ..sample()
            },
            Sample {
                ready_us: &[3, 2, 4],
                ..sample()
            },
            Sample {
                ready_us: &[11, 12, 13],
                ..sample()
            },
            Sample {
                restart_bytes: u64::MAX,
                ..sample()
            },
            Sample {
                rss_kib: 101,
                ..sample()
            },
            Sample {
                peak_error: 11,
                ..sample()
            },
        ] {
            assert_eq!(r.score(&s), None);
        }
    }
    #[test]
    fn receiver_changes_choice() {
        let mut r = policy();
        let choices = [
            sample(),
            Sample {
                kind: Elv1,
                bytes: 48,
                ready_us: &[5, 10, 25],
                ..sample()
            },
        ];
        assert_eq!(r.choose(&choices), Some(Elv1));
        r.weights[1] = 1;
        assert_eq!(r.choose(&choices), Some(High));
    }
}
