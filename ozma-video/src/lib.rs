// SPDX-License-Identifier: AGPL-3.0-only
//! Runtime video operations and offline route qualification.
pub mod conference;
pub mod correction;
pub mod distribution;
pub mod hybrid;
pub mod incumbent;
pub mod join;
pub mod live;
pub mod operations;
pub mod output_cache;
pub mod progressive;
pub mod publications;
pub mod regions;
pub mod reservations;
pub mod retention;
pub mod temporal;
pub mod tiles;
pub mod window;
use ozma_media::video_plan::{admit, Envelope, Format, Op};
pub mod receiver;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Forward,
    Transcode,
}
impl Route {
    pub fn codec(self) -> Format {
        match self {
            Self::Forward => Format::Avc,
            Self::Transcode => Format::Hevc,
        }
    }
    pub fn graph(self) -> Vec<Op> {
        let mut ops = vec![Op::Input(Format::Avc)];
        if self == Self::Transcode {
            ops.extend([
                Op::Decode(0),
                Op::Encode {
                    pixels: 1,
                    hints: None,
                    format: Format::Hevc,
                },
            ]);
        }
        ops
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ticket {
    pub sequence: u64,
    pub revision: u64,
    pub route: Route,
    pub refresh: bool,
}

#[derive(Default)]
pub struct Compiler {
    sequence: u64,
    revision: u64,
    active: Option<Route>,
    pending: Option<Ticket>,
}
impl Compiler {
    /// Prefer forwarding under the soft traffic target. Use measured complete
    /// candidate bytes; hard byte limits apply to the actual selected packet.
    pub fn prepare(
        &mut self,
        accepted: &[Format],
        avc: usize,
        hevc: Option<usize>,
        target: usize,
        hard: usize,
    ) -> Option<Ticket> {
        if self.pending.is_some() {
            return None;
        }
        let mut routes = vec![(Route::Forward, avc)];
        if let Some(n) = hevc {
            routes.push((Route::Transcode, n));
        }
        let limit = Envelope {
            wire_bps: 0,
            latency_us: 0,
            max_abs_error: 0,
        };
        let (route, _) = routes
            .into_iter()
            .filter(|(r, n)| {
                *n > 0 && *n <= hard && admit(&r.graph(), accepted, limit, limit).is_ok()
            })
            .min_by_key(|(r, n)| {
                (
                    *n > target,
                    if *n > target { *n } else { 0 },
                    *r == Route::Transcode,
                )
            })?;
        let refresh = self.active != Some(route);
        let sequence = self.sequence.checked_add(1)?;
        let revision = self.revision.checked_add(u64::from(refresh))?;
        let t = Ticket {
            sequence,
            revision,
            route,
            refresh,
        };
        self.sequence = sequence;
        self.revision = revision;
        self.pending = Some(t);
        Some(t)
    }
    pub fn finish(&mut self, t: Ticket, success: bool) -> bool {
        if self.pending != Some(t) {
            return false;
        }
        self.pending = None;
        self.active = success.then_some(t.route);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const BOTH: &[Format] = &[Format::Avc, Format::Hevc];
    #[test]
    fn failed_or_stale_confirmation_does_not_commit() {
        let mut c = Compiler::default();
        let first = c.prepare(BOTH, 80, Some(30), 90, 100).unwrap();
        assert!(first.refresh);
        assert_eq!(first.route, Route::Forward);
        assert!(c.prepare(BOTH, 80, None, 90, 100).is_none());
        assert!(!c.finish(
            Ticket {
                revision: 2,
                ..first
            },
            true
        ));
        assert!(c.finish(first, true));
        let next = c.prepare(BOTH, 80, None, 90, 100).unwrap();
        assert!(!next.refresh);
        assert_eq!(next.revision, first.revision);
        assert!(!c.finish(first, true));
        assert!(c.finish(next, false));
        let retry = c.prepare(BOTH, 80, None, 90, 100).unwrap();
        assert!(retry.refresh);
        assert_eq!(retry.revision, 2);
    }
    #[test]
    fn traffic_and_capability_switch() {
        let mut c = Compiler::default();
        assert!(c.prepare(&[Format::Hevc], 80, None, 30, 90).is_none());
        assert!(c.prepare(BOTH, 80, Some(31), 30, 30).is_none());
        let t = c.prepare(BOTH, 80, Some(30), 30, 90).unwrap();
        assert_eq!(t.route, Route::Transcode);
        assert!(c.finish(t, true));
        let f = c.prepare(BOTH, 80, None, 30, 90).unwrap();
        assert!(f.refresh);
        assert_eq!(f.route, Route::Forward);
    }
}
