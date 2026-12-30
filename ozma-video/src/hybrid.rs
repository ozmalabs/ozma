// SPDX-License-Identifier: AGPL-3.0-only
//! Select a measured regional operation under an explicit receiver contract.
//! Input must already be scoped to the current grant, source and decoder profile.

#[derive(Clone, Copy, Debug)]
pub struct Measurement {
    pub bytes: u64,
    pub encode_us: u64,
    pub decode_us: u64,
    pub max_error: u8,
    pub compatible: bool,
    pub reference_confirmed: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max_error: u8,
    pub bytes: u64,
    pub latency_us: u64,
    pub link_bps: u64,
}

/// Common upload charged once, followed by independent viewer links. The
/// slowest downstream determines batch latency; all links contribute bytes.
pub struct Fanout<'a> {
    pub upload: Measurement,
    pub upload_bps: u64,
    pub outputs: &'a [(Measurement, u64)],
    pub queue_us: u64,
    pub memory: u64,
    pub authorized: bool,
}

impl Fanout<'_> {
    pub fn cost(&self, max_error: u8) -> Option<(u64, u64)> {
        let leg = |m: &Measurement, bps: u64| {
            if !m.compatible || !m.reference_confirmed || bps == 0 {
                return None;
            }
            let wire = (u128::from(m.bytes) * 8_000_000).div_ceil(bps.into());
            u64::try_from(wire)
                .ok()?
                .checked_add(m.encode_us)?
                .checked_add(m.decode_us)
        };
        if !self.authorized || self.outputs.is_empty() {
            return None;
        }
        let upload = leg(&self.upload, self.upload_bps)?.checked_add(self.queue_us)?;
        let mut bytes = self.upload.bytes;
        let mut slowest = 0;
        for (output, bps) in self.outputs {
            if self.upload.max_error.checked_add(output.max_error)? > max_error {
                return None;
            }
            bytes = bytes.checked_add(output.bytes)?;
            slowest = slowest.max(leg(output, *bps)?);
        }
        Some((bytes, upload.checked_add(slowest)?))
    }
}

/// Candidates must represent the same authorized set of consumers, in order.
pub fn choose_fanout(
    routes: &[Fanout<'_>],
    viewers: usize,
    max_error: u8,
    max_bytes: u64,
    max_us: u64,
    max_memory: u64,
) -> Option<usize> {
    routes
        .iter()
        .enumerate()
        .filter_map(|(i, route)| {
            if route.memory > max_memory || route.outputs.len() != viewers {
                return None;
            }
            let (bytes, us) = route.cost(max_error)?;
            (bytes <= max_bytes && us <= max_us).then_some((bytes, us, route.memory, i))
        })
        .min()
        .map(|(_, _, _, i)| i)
}

impl Limits {
    pub fn choose(&self, candidates: &[Measurement]) -> Option<usize> {
        if self.link_bps == 0 {
            return None;
        }
        candidates
            .iter()
            .enumerate()
            .filter_map(|(index, m)| {
                if !m.compatible
                    || !m.reference_confirmed
                    || m.bytes > self.bytes
                    || m.max_error > self.max_error
                {
                    return None;
                }
                let wire = (u128::from(m.bytes) * 8_000_000).div_ceil(self.link_bps.into());
                let cost = wire + u128::from(m.encode_us) + u128::from(m.decode_us);
                (cost <= self.latency_us.into()).then_some((m.bytes, m.max_error, cost, index))
            })
            .min()
            .map(|(_, _, _, index)| index)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeliveryKind {
    Reuse,
    Region,
    AvcDelta,
    AvcKey,
    Replace,
}

#[derive(Clone, Copy, Debug)]
pub struct DeliveryCandidate {
    pub kind: DeliveryKind,
    pub measurement: Measurement,
    /// Exact required sequence, or `None` for an independent key or replacement.
    pub base: Option<u64>,
}

/// Receiver-confirmed state. Start a new history for each grant, source, or
/// configuration change, even if sequence numbers continue across the change.
#[derive(Clone, Copy, Debug, Default)]
pub struct DeliveryHistory {
    pub reconstructed: Option<u64>,
    pub avc: Option<u64>,
}

impl DeliveryHistory {
    fn accepts(&self, seq: u64, candidate: &DeliveryCandidate) -> bool {
        if self.reconstructed.is_some_and(|last| seq <= last)
            || self.avc.is_some_and(|last| seq <= last)
        {
            return false;
        }
        match candidate.kind {
            DeliveryKind::Reuse | DeliveryKind::Region => {
                candidate.base.is_some() && candidate.base == self.reconstructed
            }
            DeliveryKind::AvcDelta => candidate.base.is_some() && candidate.base == self.avc,
            DeliveryKind::AvcKey | DeliveryKind::Replace => candidate.base.is_none(),
        }
    }

    /// Return the original candidate index without advancing receiver state.
    pub fn choose(
        &self,
        seq: u64,
        candidates: &[DeliveryCandidate],
        limits: &Limits,
    ) -> Option<usize> {
        let measurements: Vec<_> = candidates
            .iter()
            .map(|candidate| {
                let mut measurement = candidate.measurement;
                measurement.reference_confirmed &= self.accepts(seq, candidate);
                measurement
            })
            .collect();
        limits.choose(&measurements)
    }

    /// Keep an eligible predictive stream when switching away would strand
    /// later deltas. The per-picture byte, error and latency ceilings still
    /// apply. Independent replacements remain available after loss.
    pub fn choose_continuous(
        &self,
        seq: u64,
        candidates: &[DeliveryCandidate],
        limits: &Limits,
    ) -> Option<usize> {
        if self.avc.is_some() {
            let mut active = None;
            for (index, c) in candidates.iter().enumerate() {
                if matches!(c.kind, DeliveryKind::AvcKey | DeliveryKind::AvcDelta)
                    && self.accepts(seq, c)
                    && limits.choose(&[c.measurement]).is_some()
                {
                    let rank = (
                        c.measurement.bytes,
                        c.measurement.max_error,
                        c.measurement
                            .encode_us
                            .saturating_add(c.measurement.decode_us),
                        index,
                    );
                    active = Some(active.map_or(rank, |prior| std::cmp::min(prior, rank)));
                }
            }
            if let Some((_, _, _, index)) = active {
                return Some(index);
            }
        }
        self.choose(seq, candidates, limits)
    }

    /// Call only after the receiver confirms reconstruction of this delivery.
    pub fn confirm(&mut self, seq: u64, candidate: &DeliveryCandidate) -> bool {
        if !candidate.measurement.compatible
            || !candidate.measurement.reference_confirmed
            || !self.accepts(seq, candidate)
        {
            return false;
        }
        self.reconstructed = Some(seq);
        self.avc = match candidate.kind {
            DeliveryKind::AvcKey | DeliveryKind::AvcDelta => Some(seq),
            DeliveryKind::Reuse | DeliveryKind::Region | DeliveryKind::Replace => None,
        };
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delivery(kind: DeliveryKind, base: Option<u64>, bytes: u64) -> DeliveryCandidate {
        DeliveryCandidate {
            kind,
            base,
            measurement: Measurement {
                bytes,
                encode_us: 1,
                decode_us: 1,
                max_error: 0,
                compatible: true,
                reference_confirmed: true,
            },
        }
    }

    #[test]
    fn continuity_obeys_quality_and_does_not_bridge_loss() {
        use DeliveryKind::*;
        let mut history = DeliveryHistory::default();
        let limits = Limits {
            bytes: 100,
            latency_us: 102,
            max_error: 0,
            link_bps: 8_000_000,
        };
        assert!(history.confirm(4, &delivery(AvcKey, None, 50)));
        let mut choices = [delivery(Reuse, Some(4), 0), delivery(AvcDelta, Some(4), 80)];
        assert_eq!(history.choose(5, &choices, &limits), Some(0));
        assert_eq!(history.choose_continuous(5, &choices, &limits), Some(1));
        choices[1].measurement.max_error = 1;
        assert_eq!(history.choose_continuous(5, &choices, &limits), Some(0));
        choices[1] = delivery(AvcDelta, Some(5), 10);
        assert_eq!(history.choose_continuous(6, &choices, &limits), Some(0));
    }

    #[test]
    fn selection_requires_confirmed_dependencies_and_respects_limits() {
        use DeliveryKind::*;
        let limits = Limits {
            bytes: 100,
            latency_us: 102,
            max_error: 0,
            link_bps: 8_000_000,
        };
        let mut history = DeliveryHistory::default();
        let key = delivery(AvcKey, None, 100);
        let delta = delivery(AvcDelta, Some(1), 10);
        let candidates = [delta, delivery(Replace, None, 101), key];
        assert_eq!(history.choose(1, &candidates, &limits), Some(2));
        assert_eq!(history.choose(2, &[delta], &limits), None);
        assert!(!history.confirm(2, &delta));
        assert!(history.confirm(1, &key));
        assert_eq!(history.choose(1, &candidates, &limits), None);
        assert_eq!(history.choose(2, &candidates, &limits), Some(0));
        // Sequence 2 was selected but skipped. Only sequence 1 is available.
        let skipped = delivery(AvcDelta, Some(2), 1);
        assert_eq!(history.choose(3, &[skipped, delta], &limits), Some(1));
        assert!(!history.confirm(3, &skipped));
        assert!(history.confirm(3, &delta));
        assert!(!history.confirm(2, &key));
        assert_eq!((history.reconstructed, history.avc), (Some(3), Some(3)));
    }

    #[test]
    fn non_avc_confirmation_breaks_the_avc_chain() {
        use DeliveryKind::*;
        for kind in [Reuse, Region, Replace] {
            let mut history = DeliveryHistory::default();
            assert!(history.confirm(1, &delivery(AvcKey, None, 100)));
            let base = (kind != Replace).then_some(1);
            assert!(history.confirm(2, &delivery(kind, base, 10)));
            assert_eq!(history.avc, None);
            for seq in [1, 2] {
                assert!(!history.confirm(3, &delivery(AvcDelta, Some(seq), 1)));
            }
            assert!(!history.confirm(3, &delivery(Region, Some(1), 1)));
            assert!(history.confirm(3, &delivery(Reuse, Some(2), 1)));
        }
    }

    #[test]
    fn invalid_confirmations_leave_history_empty() {
        use DeliveryKind::*;
        let mut history = DeliveryHistory::default();
        for kind in [Reuse, Region, AvcDelta] {
            assert!(!history.confirm(1, &delivery(kind, None, 1)));
        }
        for kind in [AvcKey, Replace] {
            assert!(!history.confirm(1, &delivery(kind, Some(0), 1)));
            let mut candidate = delivery(kind, None, 1);
            candidate.measurement.compatible = false;
            assert!(!history.confirm(1, &candidate));
            candidate.measurement.compatible = true;
            candidate.measurement.reference_confirmed = false;
            assert!(!history.confirm(1, &candidate));
        }
        assert_eq!((history.reconstructed, history.avc), (None, None));
    }

    #[test]
    fn charge_upload_once_and_require_all_receivers() {
        let m = Measurement {
            bytes: 100,
            encode_us: 1,
            decode_us: 1,
            max_error: 0,
            compatible: true,
            reference_confirmed: true,
        };
        let outputs = [(m, 8_000_000), (m, 4_000_000)];
        let via = Fanout {
            upload: m,
            upload_bps: 8_000_000,
            outputs: &outputs,
            queue_us: 10,
            memory: 100,
            authorized: true,
        };
        assert_eq!(via.cost(0), Some((300, 314)));
        let direct = Fanout {
            upload: Measurement { bytes: 0, ..m },
            outputs: &[(Measurement { bytes: 180, ..m }, 8_000_000); 2],
            ..via
        };
        let routes = [via, direct];
        assert_eq!(choose_fanout(&routes, 2, 0, 400, 314, 100), Some(0));
        assert_eq!(choose_fanout(&routes, 2, 0, 400, 313, 100), Some(1));
        assert_eq!(choose_fanout(&routes, 3, 0, 400, 314, 100), None);
        assert_eq!(choose_fanout(&routes, 2, 0, 400, 314, 99), None);
    }

    #[test]
    fn exact_and_bounded_admission() {
        let raw = Measurement {
            bytes: 16384,
            encode_us: 1,
            decode_us: 1,
            max_error: 0,
            compatible: true,
            reference_confirmed: true,
        };
        let codec = Measurement {
            bytes: 88,
            encode_us: 80000,
            decode_us: 70000,
            max_error: 4,
            ..raw
        };
        let corrected = Measurement {
            bytes: 11368,
            encode_us: 150000,
            max_error: 0,
            ..codec
        };
        let candidates = [raw, codec, corrected];
        let mut limits = Limits {
            link_bps: 100_000_000,
            bytes: 16384,
            max_error: 0,
            latency_us: 250000,
        };
        assert_eq!(limits.choose(&candidates), Some(2));
        limits.max_error = 4;
        assert_eq!(limits.choose(&candidates), Some(1));
        limits.latency_us = 16667;
        assert_eq!(limits.choose(&candidates), Some(0));
        limits.link_bps = 1_000_000;
        assert_eq!(limits.choose(&candidates), None);
        limits.latency_us = u64::MAX;
        limits.bytes = u64::MAX;
        assert_eq!(
            limits.choose(&[
                Measurement {
                    reference_confirmed: false,
                    ..raw
                },
                Measurement {
                    compatible: false,
                    ..raw
                },
                Measurement {
                    bytes: u64::MAX,
                    ..raw
                }
            ]),
            None
        );
    }
}
