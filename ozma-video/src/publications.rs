// SPDX-License-Identifier: AGPL-3.0-only
//! Pull-based forwarding of complete encoded units. One Publication owns one
//! source epoch; replace it on source, policy domain or configuration changes.
//! The trusted session owner installs grants after authentication and checks
//! `current` immediately before dispatch. Serialize dispatch with revocation.
use ozma_media::video_plan::Format;
use std::{
    collections::{BTreeMap, VecDeque},
    sync::Arc,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rendition {
    pub id: u8,
    pub codec: Format,
    /// Identifies the complete negotiated decoder configuration within this source.
    pub config: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Layer {
    pub spatial: u8,
    pub temporal: u8,
}

impl Layer {
    fn includes(self, other: Self) -> bool {
        other.spatial <= self.spatial && other.temporal <= self.temporal
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Grant {
    pub viewer: u64,
    pub rendition: Rendition,
    pub ceiling: Layer,
    /// Earliest authorized unit, including any cached start and its prerequisites.
    pub first: u64,
}

#[derive(Clone, Debug)]
pub struct Unit {
    /// Strictly increasing in decode order within a rendition, including SVC units.
    pub sequence: u64,
    pub layer: Layer,
    /// Empty only for a complete base refresh including decoder initialization.
    /// Otherwise all direct dependencies, in the same rendition and refresh epoch.
    pub references: Arc<[u64]>,
    pub payload: Arc<[u8]>,
}

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub viewers: usize,
    pub units_per_rendition: usize,
    pub bytes_per_rendition: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidLimits,
    Incompatible,
    Capacity,
    InvalidUnit,
    Unauthorized,
    Pending,
    Stale,
}

struct Stream {
    rendition: Rendition,
    history: VecDeque<Unit>,
    bytes: usize,
    refresh: Option<u64>,
}

struct Viewer {
    grant: Grant,
    selected: Layer,
    cursor: Option<u64>,
    confirmed: VecDeque<u64>,
    pending: Option<Receipt>,
    recovering: bool,
}

/// Opaque identity prevents delayed confirmations crossing switches, viewers,
/// reconnects or publication lifetimes, even when sequence numbers repeat.
#[derive(Clone, Debug)]
pub struct Receipt {
    viewer: u64,
    sequence: u64,
    identity: Arc<()>,
}

#[derive(Debug)]
pub enum Poll {
    Ready {
        rendition: Rendition,
        unit: Unit,
        receipt: Receipt,
    },
    LiveEdge,
    /// Request a new random access point. Base units can still flow while
    /// recovering an enhancement whose references were lost or filtered.
    NeedRefresh(Rendition),
}

pub struct Publication {
    limits: Limits,
    streams: BTreeMap<u8, Stream>,
    viewers: BTreeMap<u64, Viewer>,
}

impl Publication {
    pub fn new(limits: Limits, renditions: &[Rendition]) -> Result<Self, Error> {
        if limits.viewers == 0 || limits.units_per_rendition == 0 || limits.bytes_per_rendition == 0
        {
            return Err(Error::InvalidLimits);
        }
        let mut streams = BTreeMap::new();
        if renditions.is_empty() {
            return Err(Error::Incompatible);
        }
        for &rendition in renditions {
            if rendition.codec == Format::ExperimentalLuma || streams.contains_key(&rendition.id) {
                return Err(Error::Incompatible);
            }
            streams.insert(
                rendition.id,
                Stream {
                    rendition,
                    history: VecDeque::new(),
                    bytes: 0,
                    refresh: None,
                },
            );
        }
        Ok(Self {
            limits,
            streams,
            viewers: BTreeMap::new(),
        })
    }

    /// Publisher supplies validated codec metadata. Unknown past references
    /// (e.g. upstream loss) are handled independently at each viewer.
    pub fn publish(&mut self, rendition: Rendition, unit: Unit) -> Result<(), Error> {
        let stream = self
            .streams
            .get_mut(&rendition.id)
            .filter(|s| s.rendition == rendition)
            .ok_or(Error::Incompatible)?;
        let size = unit.payload.len();
        if size == 0
            || size > self.limits.bytes_per_rendition
            || unit.references.len() > self.limits.units_per_rendition
            || stream
                .history
                .back()
                .is_some_and(|u| u.sequence >= unit.sequence)
            || unit
                .references
                .iter()
                .any(|&r| r >= unit.sequence || stream.refresh.is_some_and(|k| r < k))
            || (unit.references.is_empty() && unit.layer != Layer::default())
        {
            return Err(Error::InvalidUnit);
        }
        if unit.references.is_empty() {
            stream.refresh = Some(unit.sequence);
            stream.history.clear();
            stream.bytes = 0;
        }
        while stream.history.len() >= self.limits.units_per_rendition
            || stream.bytes > self.limits.bytes_per_rendition - size
        {
            stream.bytes -= stream.history.pop_front().unwrap().payload.len();
        }
        stream.bytes += size;
        stream.history.push_back(unit);
        Ok(())
    }

    /// Install or replace authority, including a simulcast switch. Invalid
    /// requests leave the previous subscription unchanged. Use revoke for denial.
    /// Poll immediately to obtain the latest retained, authorized refresh.
    pub fn subscribe(&mut self, grant: Grant) -> Result<(), Error> {
        if !self
            .streams
            .get(&grant.rendition.id)
            .is_some_and(|s| s.rendition == grant.rendition)
        {
            return Err(Error::Incompatible);
        }
        if self.viewers.len() >= self.limits.viewers && !self.viewers.contains_key(&grant.viewer) {
            return Err(Error::Capacity);
        }
        self.viewers.insert(
            grant.viewer,
            Viewer {
                grant,
                selected: grant.ceiling,
                cursor: None,
                confirmed: VecDeque::new(),
                pending: None,
                recovering: true,
            },
        );
        Ok(())
    }

    pub fn revoke(&mut self, viewer: u64) -> bool {
        self.viewers.remove(&viewer).is_some()
    }

    /// Adapt SVC without interrupting confirmed base prediction.
    pub fn select(&mut self, viewer: u64, layer: Layer) -> Result<(), Error> {
        let v = self.viewers.get_mut(&viewer).ok_or(Error::Unauthorized)?;
        if !v.grant.ceiling.includes(layer) {
            return Err(Error::Unauthorized);
        }
        if v.pending.is_some() {
            return Err(Error::Pending);
        }
        v.selected = layer;
        Ok(())
    }

    pub fn poll(&mut self, viewer: u64) -> Result<Poll, Error> {
        let v = self.viewers.get_mut(&viewer).ok_or(Error::Unauthorized)?;
        if v.pending.is_some() {
            return Err(Error::Pending);
        }
        let rendition = v.grant.rendition;
        let stream = &self.streams[&rendition.id];
        for unit in &stream.history {
            if unit.sequence < v.grant.first || v.cursor.is_some_and(|last| last >= unit.sequence) {
                continue;
            }
            v.cursor = Some(unit.sequence);
            if !v.selected.includes(unit.layer) {
                continue;
            }
            if unit.references.is_empty() {
                v.confirmed.clear();
                v.recovering = false;
            } else if !unit.references.iter().all(|r| v.confirmed.contains(r)) {
                v.recovering = true;
                continue;
            }
            let receipt = Receipt {
                viewer,
                sequence: unit.sequence,
                identity: Arc::new(()),
            };
            v.pending = Some(receipt.clone());
            return Ok(Poll::Ready {
                rendition,
                unit: unit.clone(),
                receipt,
            });
        }
        Ok(if v.recovering {
            Poll::NeedRefresh(rendition)
        } else {
            Poll::LiveEdge
        })
    }

    pub fn current(&self, receipt: &Receipt) -> bool {
        self.viewers
            .get(&receipt.viewer)
            .and_then(|v| v.pending.as_ref())
            .is_some_and(|p| Arc::ptr_eq(&p.identity, &receipt.identity))
    }

    /// Confirm only usable receiver state. On timeout or loss pass false;
    /// dependent units are suppressed without blocking independent chains.
    pub fn finish(&mut self, receipt: &Receipt, usable: bool) -> Result<(), Error> {
        if !self.current(receipt) {
            return Err(Error::Stale);
        }
        let v = self.viewers.get_mut(&receipt.viewer).unwrap();
        v.pending = None;
        if usable {
            if v.confirmed.len() == self.limits.units_per_rendition {
                v.confirmed.pop_front();
            }
            v.confirmed.push_back(receipt.sequence);
        } else {
            v.recovering = true;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const A: Rendition = Rendition {
        id: 1,
        codec: Format::Avc,
        config: 10,
    };
    const B: Rendition = Rendition {
        id: 2,
        codec: Format::Av1,
        config: 20,
    };
    const BASE: Layer = Layer {
        spatial: 0,
        temporal: 0,
    };
    const HIGH: Layer = Layer {
        spatial: 1,
        temporal: 1,
    };

    fn publication() -> Publication {
        Publication::new(
            Limits {
                viewers: 2,
                units_per_rendition: 8,
                bytes_per_rendition: 16,
            },
            &[A, B],
        )
        .unwrap()
    }
    fn grant(viewer: u64) -> Grant {
        Grant {
            viewer,
            rendition: A,
            ceiling: HIGH,
            first: 0,
        }
    }
    fn unit(sequence: u64, layer: Layer, references: &[u64]) -> Unit {
        Unit {
            sequence,
            layer,
            references: references.into(),
            payload: Arc::from([sequence as u8, 42]),
        }
    }
    fn take(p: &mut Publication, viewer: u64, seq: u64) -> Receipt {
        let Poll::Ready { unit, receipt, .. } = p.poll(viewer).unwrap() else {
            panic!("expected {seq}")
        };
        assert_eq!(unit.sequence, seq);
        assert_eq!(&*unit.payload, &[seq as u8, 42]);
        receipt
    }
    fn accept(p: &mut Publication, viewer: u64, seq: u64) {
        let receipt = take(p, viewer, seq);
        p.finish(&receipt, true).unwrap();
    }

    #[test]
    fn cached_start_obeys_configuration_and_acquisition_fence() {
        let mut p = publication();
        for u in [unit(0, BASE, &[]), unit(2, BASE, &[]), unit(3, BASE, &[2])] {
            p.publish(A, u).unwrap();
        }
        for rendition in [
            Rendition { config: 11, ..A },
            Rendition {
                codec: Format::Hevc,
                ..A
            },
        ] {
            assert_eq!(
                p.subscribe(Grant {
                    rendition,
                    ..grant(1)
                }),
                Err(Error::Incompatible)
            );
        }
        p.subscribe(grant(1)).unwrap();
        p.subscribe(Grant {
            first: 3,
            ..grant(2)
        })
        .unwrap();
        accept(&mut p, 1, 2);
        accept(&mut p, 1, 3);
        assert!(matches!(p.poll(1), Ok(Poll::LiveEdge)));
        assert!(matches!(p.poll(2), Ok(Poll::NeedRefresh(A))));
        p.publish(A, unit(4, BASE, &[])).unwrap();
        accept(&mut p, 2, 4);
    }

    #[test]
    fn simulcast_switch_revoke_and_resubscribe_invalidate_pending() {
        let mut p = publication();
        p.publish(A, unit(1, BASE, &[])).unwrap();
        p.publish(B, unit(1, BASE, &[0])).unwrap();
        p.subscribe(grant(1)).unwrap();
        p.subscribe(grant(2)).unwrap();
        let old = take(&mut p, 1, 1);
        assert!(matches!(p.poll(1), Err(Error::Pending)));
        let other = take(&mut p, 2, 1);
        p.subscribe(Grant {
            rendition: B,
            ..grant(1)
        })
        .unwrap();
        assert!(!p.current(&old));
        assert!(matches!(p.poll(1), Ok(Poll::NeedRefresh(B))));
        p.publish(B, unit(2, BASE, &[])).unwrap();
        let switched = take(&mut p, 1, 2);
        assert!(p.revoke(1));
        assert!(matches!(p.poll(1), Err(Error::Unauthorized)));
        p.subscribe(grant(1)).unwrap();
        let fresh = take(&mut p, 1, 1);
        for stale in [old, switched] {
            assert_eq!(p.finish(&stale, true), Err(Error::Stale));
        }
        assert!(p.current(&fresh));
        p.finish(&other, true).unwrap();
        assert_eq!(p.finish(&other, true), Err(Error::Stale));
    }

    #[test]
    fn svc_requires_every_reference_and_isolates_loss() {
        let mut p = publication();
        for u in [
            unit(0, BASE, &[]),
            unit(1, HIGH, &[0]),
            unit(2, BASE, &[0]),
            unit(3, HIGH, &[2, 1]),
            unit(4, BASE, &[2]),
        ] {
            p.publish(A, u).unwrap();
        }
        for id in 1..=2 {
            p.subscribe(grant(id)).unwrap();
            accept(&mut p, id, 0);
            let enhancement = take(&mut p, id, 1);
            p.finish(&enhancement, id == 2).unwrap();
            accept(&mut p, id, 2);
        }
        accept(&mut p, 1, 4);
        accept(&mut p, 2, 3);
        accept(&mut p, 2, 4);
        assert!(matches!(p.poll(1), Ok(Poll::NeedRefresh(A))));
        assert!(matches!(p.poll(2), Ok(Poll::LiveEdge)));
        p.publish(A, unit(5, BASE, &[])).unwrap();
        accept(&mut p, 1, 5);
        assert!(matches!(p.poll(1), Ok(Poll::LiveEdge)));
    }

    #[test]
    fn selection_filters_both_axes_and_never_assumes_skipped_predictions() {
        let mut p = publication();
        p.subscribe(grant(1)).unwrap();
        p.subscribe(Grant {
            ceiling: BASE,
            ..grant(2)
        })
        .unwrap();
        assert_eq!(p.select(2, HIGH), Err(Error::Unauthorized));
        p.select(1, BASE).unwrap();
        for u in [
            unit(0, BASE, &[]),
            unit(
                1,
                Layer {
                    temporal: 1,
                    ..BASE
                },
                &[0],
            ),
            unit(2, Layer { spatial: 1, ..BASE }, &[0]),
            unit(3, BASE, &[0]),
            unit(4, HIGH, &[1, 2]),
            unit(5, HIGH, &[3]),
        ] {
            p.publish(A, u).unwrap();
        }
        accept(&mut p, 1, 0);
        accept(&mut p, 1, 3);
        p.select(1, HIGH).unwrap();
        accept(&mut p, 1, 5);
    }

    #[test]
    fn bounded_history_allows_live_progress_but_late_join_needs_refresh() {
        let mut p = publication();
        p.limits.bytes_per_rendition = 6;
        p.subscribe(grant(1)).unwrap();
        p.publish(A, unit(0, BASE, &[])).unwrap();
        accept(&mut p, 1, 0);
        for seq in 1..100 {
            p.publish(A, unit(seq, BASE, &[seq - 1])).unwrap();
            accept(&mut p, 1, seq);
        }
        assert_eq!(p.streams[&A.id].history.len(), 3);
        assert_eq!(p.viewers[&1].confirmed.len(), 8);
        p.subscribe(grant(2)).unwrap();
        assert_eq!(p.subscribe(grant(3)), Err(Error::Capacity));
        assert!(matches!(p.poll(2), Ok(Poll::NeedRefresh(A))));
        for invalid in [
            unit(99, BASE, &[]),
            unit(100, HIGH, &[]),
            unit(100, BASE, &[100]),
            Unit {
                payload: Arc::from([0; 7]),
                ..unit(100, BASE, &[])
            },
        ] {
            assert_eq!(p.publish(A, invalid), Err(Error::InvalidUnit));
        }
        p.publish(A, unit(100, BASE, &[])).unwrap();
        accept(&mut p, 2, 100);
        assert_eq!(
            p.publish(A, unit(101, BASE, &[99])),
            Err(Error::InvalidUnit)
        );
    }
}
