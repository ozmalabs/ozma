// SPDX-License-Identifier: AGPL-3.0-only
//! Admission for optional X11 acquisitions. A refusal leaves normal delivery intact.
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug)]
pub struct JoinBudget {
    /// Per-read BGRX reply and packed RGB payload allowance.
    pub surface_bytes: u64,
    /// Minimum interval between accepted requests across the registry.
    pub spacing: Duration,
    /// Maximum recent capture dispatch to encoder output for every incumbent.
    pub max_age: Duration,
    /// Discard feedback older than this interval.
    pub freshness: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Surface,
    Spacing,
    Unknown,
    Stale,
    Slow,
    Cpu,
    Memory,
    Pressure,
}

#[derive(Clone, Copy, Debug)]
pub struct Headroom {
    /// Process CPU budget in thousandths of one core.
    pub max_millicores: u64,
    pub max_rss: u64,
    pub min_available: u64,
    /// Maximum fraction of wall time with stalled tasks (Linux PSI), per mille.
    pub max_stall: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct Load {
    pub at: Instant,
    pub millicores: u64,
    pub rss: u64,
    pub available: u64,
    pub cpu_stall: u64,
    pub memory_stall: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct Sample {
    pub completed: Instant,
    pub age: Duration,
}

pub struct Admission {
    budget: JoinBudget,
    last: Option<Instant>,
}

impl Admission {
    pub fn checked_request(
        &mut self,
        now: Instant,
        width: u32,
        height: u32,
        incumbents: impl IntoIterator<Item = Option<Sample>>,
        limits: Headroom,
        load: Option<Load>,
    ) -> Decision {
        let Some(load) = load else {
            return Decision::Unknown;
        };
        if now
            .checked_duration_since(load.at)
            .is_none_or(|age| age > self.budget.freshness)
        {
            return Decision::Stale;
        }
        let bytes = u64::from(width)
            .saturating_mul(u64::from(height))
            .saturating_mul(7);
        if load
            .rss
            .checked_add(bytes)
            .is_none_or(|n| n > limits.max_rss)
            || load
                .available
                .checked_sub(bytes)
                .is_none_or(|n| n < limits.min_available)
        {
            return Decision::Memory;
        }
        if load.millicores >= limits.max_millicores {
            return Decision::Cpu;
        }
        if load.cpu_stall.max(load.memory_stall) > limits.max_stall {
            return Decision::Pressure;
        }
        self.request(now, width, height, incumbents)
    }
    pub fn new(budget: JoinBudget) -> Self {
        Self { budget, last: None }
    }
    /// Call only with a free request slot. Charge requests conservatively even
    /// when the next regular read ultimately satisfies the join.
    pub fn request(
        &mut self,
        now: Instant,
        width: u32,
        height: u32,
        incumbents: impl IntoIterator<Item = Option<Sample>>,
    ) -> Decision {
        let pixels = u64::from(width) * u64::from(height);
        if pixels == 0 || pixels > self.budget.surface_bytes / 7 {
            return Decision::Surface;
        }
        if self
            .last
            .is_some_and(|t| now.saturating_duration_since(t) < self.budget.spacing)
        {
            return Decision::Spacing;
        }
        let mut any = false;
        for sample in incumbents {
            let Some(sample) = sample else {
                return Decision::Unknown;
            };
            if now
                .checked_duration_since(sample.completed)
                .is_none_or(|d| d > self.budget.freshness)
            {
                return Decision::Stale;
            }
            if sample.age > self.budget.max_age {
                return Decision::Slow;
            }
            any = true;
        }
        if !any {
            return Decision::Unknown;
        }
        self.last = Some(now);
        Decision::Allow
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pressure_denials_do_not_spend_a_slot() {
        let now = Instant::now();
        let ms = Duration::from_millis;
        let mut gate = Admission::new(JoinBudget {
            surface_bytes: 28,
            spacing: ms(300),
            max_age: ms(20),
            freshness: ms(100),
        });
        let limits = Headroom {
            max_millicores: 800,
            max_rss: 128,
            min_available: 100,
            max_stall: 50,
        };
        let ok = Load {
            at: now,
            millicores: 799,
            rss: 100,
            available: 128,
            cpu_stall: 0,
            memory_stall: 0,
        };
        let mut check = |load| {
            gate.checked_request(
                now,
                2,
                2,
                [Some(Sample {
                    completed: now,
                    age: ms(5),
                })],
                limits,
                load,
            )
        };
        assert_eq!(check(None), Decision::Unknown);
        assert_eq!(
            check(Some(Load {
                at: now + ms(1),
                ..ok
            })),
            Decision::Stale
        );
        assert_eq!(
            check(Some(Load {
                millicores: 800,
                ..ok
            })),
            Decision::Cpu
        );
        assert_eq!(
            check(Some(Load {
                rss: u64::MAX,
                ..ok
            })),
            Decision::Memory
        );
        assert_eq!(
            check(Some(Load {
                available: 127,
                ..ok
            })),
            Decision::Memory
        );
        assert_eq!(
            check(Some(Load {
                memory_stall: 51,
                ..ok
            })),
            Decision::Pressure
        );
        assert_eq!(check(Some(ok)), Decision::Allow);
        assert_eq!(check(Some(ok)), Decision::Spacing);
    }
    #[test]
    fn all_live_encoders_must_have_recent_headroom() {
        let ms = Duration::from_millis;
        let now = Instant::now();
        let mut gate = Admission::new(JoinBudget {
            surface_bytes: 14_515_200,
            spacing: ms(300),
            max_age: ms(20),
            freshness: ms(100),
        });
        let good = Some(Sample {
            completed: now,
            age: ms(20),
        });
        let slow = Some(Sample {
            completed: now,
            age: ms(21),
        });
        assert_eq!(
            gate.request(now, u32::MAX, u32::MAX, [good]),
            Decision::Surface
        );
        assert_eq!(gate.request(now, 1920, 1080, []), Decision::Unknown);
        assert_eq!(
            gate.request(now, 1920, 1080, [good, None]),
            Decision::Unknown
        );
        assert_eq!(gate.request(now, 1920, 1080, [good, slow]), Decision::Slow);
        assert_eq!(
            gate.request(now + ms(101), 1920, 1080, [good]),
            Decision::Stale
        );
        assert_eq!(gate.request(now, 1920, 1080, [good]), Decision::Allow);
        assert_eq!(
            gate.request(now + ms(299), 1920, 1080, [good]),
            Decision::Spacing
        );
        let next = Some(Sample {
            completed: now + ms(300),
            age: ms(10),
        });
        assert_eq!(
            gate.request(now + ms(300), 1920, 1080, [next]),
            Decision::Allow
        );
    }
}
