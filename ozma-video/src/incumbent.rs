// SPDX-License-Identifier: AGPL-3.0-only
//! Bounded selection for one region and receiver contract. Supply a fresh,
//! stable snapshot per picture, in startup preference order. Reset on scope
//! changes. IDs identify configurations, never grants or decoder state.
//! Trials must be isolated; only commit the selected output after rechecking
//! authority and confirming delivery. The controller retains no media.

pub const MAX_OPTIONS: usize = 64;

#[derive(Clone, Copy, Debug)]
pub struct Candidate {
    pub id: u64,
    pub authorized: bool,
    pub compatible: bool,
    /// True for independent pictures or a confirmed matching decoder base.
    pub history_ready: bool,
    /// Hard reservation for a synchronous trial, including failed attempts.
    pub trial_us: u64,
    pub scratch_bytes: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max_error: u8,
    pub bytes: u64,
    /// Remaining picture time including all trials and selected delivery.
    pub latency_us: u64,
    /// Reusable trial workspace; caller budgets retained outputs separately.
    pub scratch_bytes: u64,
    /// Zero disables probes. Otherwise probe every Nth valid call.
    pub probe_every: u64,
    /// Probe only with strictly more than this much time left after primary.
    pub probe_headroom_us: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Measurement {
    pub max_error: u8,
    pub bytes: u64,
    /// Wire, queue and decode latency after selection, excluding trial time.
    pub delivery_us: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Choice {
    pub id: u64,
    pub measured: Measurement,
    pub fallback: bool,
}

#[derive(Clone, Default, Debug)]
pub struct Controller {
    incumbent: Option<u64>,
    since_probe: u64,
    cursor: usize,
}

impl Controller {
    /// At most one primary, one rotating challenger and one last resort.
    /// Duplicate IDs or oversized menus fail closed before any trial. Caller
    /// enforces declared trial bounds and returns None on measurement failure.
    /// A fallback never becomes the preferred encoder. Equal sizes favor
    /// continuity. Selection alone never confirms history for the next call.
    pub fn choose(
        &mut self,
        options: &[Candidate],
        fallback: Option<Candidate>,
        limits: Limits,
        mut measure: impl FnMut(&Candidate) -> Option<Measurement>,
    ) -> Option<Choice> {
        if options.len() > MAX_OPTIONS
            || options.iter().enumerate().any(|(i, c)| {
                fallback.is_some_and(|f| f.id == c.id)
                    || options[..i].iter().any(|other| other.id == c.id)
            })
        {
            return None;
        }

        self.since_probe = self.since_probe.saturating_add(1);
        let due = limits.probe_every != 0 && self.since_probe >= limits.probe_every;
        if due || limits.probe_every == 0 {
            self.since_probe = 0;
        }
        let eligible = |c: &Candidate, left: u64| {
            c.authorized
                && c.compatible
                && c.history_ready
                && c.scratch_bytes <= limits.scratch_bytes
                && c.trial_us <= left
        };
        let mut trial = |c: &Candidate, left: &mut u64, fallback| {
            *left = left.checked_sub(c.trial_us)?;
            let measured = measure(c)?;
            (measured.max_error <= limits.max_error
                && measured.bytes <= limits.bytes
                && measured.delivery_us <= *left)
                .then_some(Choice {
                    id: c.id,
                    measured,
                    fallback,
                })
        };

        let mut left = limits.latency_us;
        let primary = options
            .iter()
            .filter(|c| eligible(c, left))
            .min_by_key(|c| Some(c.id) != self.incumbent);
        let mut best = primary.and_then(|c| trial(c, &mut left, false));
        if due && left > limits.probe_headroom_us {
            // Even a failed probe must leave the current winner deliverable.
            let spare = left - best.map_or(0, |b| b.measured.delivery_us);
            for offset in 0..options.len() {
                let i = (self.cursor + offset) % options.len();
                let c = &options[i];
                if primary.is_some_and(|p| p.id == c.id) || !eligible(c, spare) {
                    continue;
                }
                self.cursor = i + 1;
                if let Some(probe) = trial(c, &mut left, false) {
                    if best.is_none_or(|b| probe.measured.bytes < b.measured.bytes) {
                        best = Some(probe);
                    }
                }
                break;
            }
        }
        self.incumbent = best.map(|b| b.id);
        best.or_else(|| {
            let c = fallback.filter(|c| eligible(c, left))?;
            trial(&c, &mut left, true)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: Limits = Limits {
        max_error: 2,
        bytes: 100,
        latency_us: 30,
        scratch_bytes: 64,
        probe_every: 2,
        probe_headroom_us: 8,
    };

    fn candidate(id: u64) -> Candidate {
        Candidate {
            id,
            authorized: true,
            compatible: true,
            history_ready: true,
            trial_us: 5,
            scratch_bytes: 64,
        }
    }

    fn sample(bytes: u64) -> Measurement {
        Measurement {
            max_error: 2,
            bytes,
            delivery_us: 10,
        }
    }

    #[test]
    fn rotates_promotes_and_tracks_identity_across_reordering() {
        let mut ctl = Controller::default();
        let mut menu = [candidate(1), candidate(2), candidate(3)];
        let mut calls = Vec::new();
        for expected in [1, 1, 1, 3, 3] {
            let pick = ctl
                .choose(&menu, None, LIMITS, |c| {
                    calls.push(c.id);
                    Some(sample(if c.id == 3 { 50 } else { 100 }))
                })
                .unwrap();
            assert_eq!(pick.id, expected);
            if expected == 3 {
                menu.swap(1, 2);
            }
        }
        assert_eq!(calls, [1, 1, 2, 1, 1, 3, 3]);
    }

    #[test]
    fn rechecks_authority_history_and_resources_before_work() {
        let mut ctl = Controller::default();
        let mut menu = [1, 2, 3, 4, 5].map(candidate);
        ctl.choose(&menu, None, LIMITS, |_| Some(sample(1)))
            .unwrap();
        menu[0].authorized = false;
        menu[1].history_ready = false;
        menu[2].compatible = false;
        menu[3].scratch_bytes += 1;
        menu[4].trial_us = u64::MAX;
        let fallback = Candidate { id: 6, ..menu[0] };
        assert_eq!(
            ctl.choose(&menu, Some(fallback), LIMITS, |_| panic!()),
            None
        );
    }

    #[test]
    fn failed_trials_are_charged_and_fallback_is_checked() {
        let menu = [candidate(1), candidate(2)];
        let limits = Limits {
            probe_every: 1,
            ..LIMITS
        };
        for delivery_us in [15, 16, u64::MAX] {
            let mut calls = Vec::new();
            let result = Controller::default().choose(&menu, Some(candidate(3)), limits, |c| {
                calls.push(c.id);
                Some(match c.id {
                    1 => Measurement {
                        max_error: 3,
                        ..sample(1)
                    },
                    2 => sample(101),
                    _ => Measurement {
                        delivery_us,
                        ..sample(100)
                    },
                })
            });
            assert_eq!(calls, [1, 2, 3]);
            assert_eq!(
                result.map(|b| (b.id, b.fallback)),
                (delivery_us == 15).then_some((3, true))
            );
        }
    }

    #[test]
    fn probe_cannot_expire_primary_or_exceed_headroom() {
        for (delivery_us, headroom) in [(21, 0), (10, 25)] {
            let limits = Limits {
                probe_every: 1,
                probe_headroom_us: headroom,
                ..LIMITS
            };
            let pick = Controller::default().choose(
                &[candidate(1), candidate(2)],
                Some(candidate(3)),
                limits,
                |c| {
                    assert_eq!(c.id, 1);
                    Some(Measurement {
                        delivery_us,
                        ..sample(100)
                    })
                },
            );
            assert_eq!(pick.unwrap().id, 1);
        }
    }

    #[test]
    fn rejects_ambiguous_or_oversize_input() {
        let mut ctl = Controller::default();
        let menu: Vec<_> = (0..=MAX_OPTIONS as u64).map(candidate).collect();
        assert_eq!(ctl.choose(&menu, None, LIMITS, |_| panic!()), None);
        assert_eq!(
            ctl.choose(&menu[..1], Some(menu[0]), LIMITS, |_| panic!()),
            None
        );
        assert_eq!(ctl.choose(&[menu[0]; 2], None, LIMITS, |_| panic!()), None);
    }
}
