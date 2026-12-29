// SPDX-License-Identifier: AGPL-3.0-only
//! Volatile, single-stream recording. The owner supplies authenticated scope and
//! monotonic microseconds, and calls `tick` during idle periods. PTS is a separate
//! media clock. Only independently decodable or linear previous-frame video is
//! supported; dependency metadata must come from the encoder.
use ozma_media::EncodedFrame;
use std::{collections::VecDeque, sync::Arc};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scope {
    pub tenant: u64,
    pub publication: u64,
    pub rendition: u64,
    pub publisher_epoch: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub frames: usize,
    pub payload_bytes: usize,
    /// Exclusive maximum age by both arrival time and media time.
    pub window_us: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub frames: usize,
    pub payload_bytes: usize,
    pub evicted_frames: u64,
    pub replayed_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub first_pts_us: u64,
    pub live_pts_us: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidLimits,
    WrongScope,
    ClockRegression,
    Revoked,
    Expired,
    OutOfOrder,
    InvalidDependency,
    Capacity,
    OutsideWindow,
    StaleCursor,
}

struct Entry {
    at: u64,
    frame: EncodedFrame,
}

/// Holds no media and cannot pin an evicted group. The identity also prevents
/// reuse across two caches with identical public scope fields.
#[derive(Debug)]
pub struct Cursor {
    identity: Arc<()>,
    next: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Playback<'a> {
    Frame(&'a EncodedFrame),
    /// All admitted frames consumed. Poll again for subsequent live frames.
    Live,
}

pub struct Recording {
    scope: Scope,
    limits: Limits,
    expires_at: u64,
    now: u64,
    revoked: bool,
    identity: Arc<()>,
    entries: VecDeque<Entry>,
    // Admission ordinals, independent of sequence gaps at refresh points.
    end: u64,
    last: Option<(u64, u64)>,
    usage: Usage,
}

impl Recording {
    pub fn new(scope: Scope, limits: Limits, expires_at_us: u64) -> Result<Self, Error> {
        if limits.frames == 0 || limits.payload_bytes == 0 || limits.window_us == 0 {
            return Err(Error::InvalidLimits);
        }
        Ok(Self {
            scope,
            limits,
            expires_at: expires_at_us,
            now: 0,
            revoked: false,
            identity: Arc::new(()),
            entries: VecDeque::new(),
            end: 0,
            last: None,
            usage: Usage::default(),
        })
    }

    pub fn usage(&self) -> Usage {
        self.usage
    }

    fn discard_group(&mut self) {
        while let Some(entry) = self.entries.pop_front() {
            self.usage.frames -= 1;
            self.usage.payload_bytes -= entry.frame.len();
            self.usage.evicted_frames = self.usage.evicted_frames.saturating_add(1);
            if self.entries.front().is_none_or(|e| e.frame.is_keyframe()) {
                break;
            }
        }
    }

    fn purge(&mut self) {
        while !self.entries.is_empty() {
            self.discard_group();
        }
        self.last = None;
    }

    /// Terminal for this recording, including all outstanding cursors.
    pub fn revoke(&mut self) {
        self.revoked = true;
        self.purge();
    }

    /// A publisher restart requires a new keyframe and invalidates all readers.
    pub fn advance_epoch(&mut self, epoch: u64, now: u64) -> Result<(), Error> {
        self.tick(now)?;
        if epoch <= self.scope.publisher_epoch {
            return Err(Error::OutOfOrder);
        }
        self.purge();
        self.scope.publisher_epoch = epoch;
        self.identity = Arc::new(());
        self.end = 0;
        Ok(())
    }

    pub fn tick(&mut self, now: u64) -> Result<(), Error> {
        if self.revoked {
            return Err(Error::Revoked);
        }
        if now < self.now {
            return Err(Error::ClockRegression);
        }
        self.now = now;
        if now >= self.expires_at {
            self.purge();
            return Err(Error::Expired);
        }
        while self
            .entries
            .front()
            .is_some_and(|e| now - e.at >= self.limits.window_us)
        {
            self.discard_group();
        }
        Ok(())
    }

    fn check(&mut self, scope: Scope, now: u64) -> Result<(), Error> {
        if self.scope != scope {
            return Err(Error::WrongScope);
        }
        self.tick(now)
    }

    /// `parent` is the referenced sequence, or None for a keyframe. Admission
    /// failure preserves unexpired history. A group too large needs a refresh.
    pub fn push(
        &mut self,
        scope: Scope,
        now: u64,
        frame: &EncodedFrame,
        parent: Option<u64>,
    ) -> Result<(), Error> {
        self.check(scope, now)?;
        let pts = frame.pts_micros();
        let seq = frame.sequence();
        if self.last.is_some_and(|(s, t)| seq <= s || pts < t) {
            return Err(Error::OutOfOrder);
        }
        if frame.is_keyframe() != parent.is_none() {
            return Err(Error::InvalidDependency);
        }
        if let Some(p) = parent {
            let prev = &self.entries.back().ok_or(Error::InvalidDependency)?.frame;
            if prev.sequence() != p
                || p.checked_add(1) != Some(seq)
                || prev.format() != frame.format()
            {
                return Err(Error::InvalidDependency);
            }
        }
        let end = self.end.checked_add(1).ok_or(Error::Capacity)?;
        let available = self
            .limits
            .payload_bytes
            .checked_sub(frame.len())
            .ok_or(Error::Capacity)?;
        // Plan the entire eviction before committing it. Never orphan a delta.
        let mut bytes = self.usage.payload_bytes;
        let mut drop_count = 0;
        for e in &self.entries {
            if e.frame.is_keyframe()
                && bytes <= available
                && self.entries.len() - drop_count < self.limits.frames
                && pts - e.frame.pts_micros() < self.limits.window_us
            {
                break;
            }
            bytes -= e.frame.len();
            drop_count += 1;
        }
        if drop_count == self.entries.len() && !frame.is_keyframe() {
            return Err(Error::Capacity);
        }
        // Detach from potentially much larger shared Bytes backing allocations.
        let owned = EncodedFrame::new(
            frame.format().clone(),
            pts,
            seq,
            frame.is_keyframe(),
            frame.data().to_vec(),
        )
        .map_err(|_| Error::InvalidDependency)?;
        let keep = self.entries.len() - drop_count;
        while self.entries.len() > keep {
            self.discard_group();
        }
        self.entries.push_back(Entry {
            at: now,
            frame: owned,
        });
        self.end = end;
        self.last = Some((seq, pts));
        self.usage.frames += 1;
        self.usage.payload_bytes += frame.len();
        Ok(())
    }

    pub fn window(&mut self, scope: Scope, now: u64) -> Result<Option<Window>, Error> {
        self.check(scope, now)?;
        Ok(self
            .entries
            .front()
            .zip(self.entries.back())
            .map(|(first, last)| Window {
                first_pts_us: first.frame.pts_micros(),
                live_pts_us: last.frame.pts_micros(),
            }))
    }

    /// Start decoding at the latest refresh at or before the requested PTS.
    /// The renderer may suppress pre-roll until the requested presentation time.
    pub fn rewind(&mut self, scope: Scope, now: u64, pts_us: u64) -> Result<Cursor, Error> {
        let window = self.window(scope, now)?.ok_or(Error::OutsideWindow)?;
        if pts_us > window.live_pts_us {
            return Err(Error::OutsideWindow);
        }
        let offset = self
            .entries
            .iter()
            .rev()
            .position(|e| e.frame.is_keyframe() && e.frame.pts_micros() <= pts_us)
            .ok_or(Error::OutsideWindow)?;
        Ok(Cursor {
            identity: self.identity.clone(),
            next: self.end - 1 - offset as u64,
        })
    }

    /// Pull one frame per call so the caller controls catch-up pacing and cost.
    pub fn next(
        &mut self,
        scope: Scope,
        now: u64,
        cursor: &mut Cursor,
    ) -> Result<Playback<'_>, Error> {
        self.check(scope, now)?;
        if !Arc::ptr_eq(&self.identity, &cursor.identity) {
            return Err(Error::StaleCursor);
        }
        let first = self.end - self.entries.len() as u64;
        let index = cursor.next.checked_sub(first).ok_or(Error::OutsideWindow)?;
        if cursor.next == self.end {
            return Ok(Playback::Live);
        }
        let frame = &self.entries[index as usize].frame;
        cursor.next += 1;
        self.usage.replayed_bytes = self.usage.replayed_bytes.saturating_add(frame.len() as u64);
        Ok(Playback::Frame(frame))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ozma_media::{Codec, MediaFormat};

    const S: Scope = Scope {
        tenant: 1,
        publication: 2,
        rendition: 3,
        publisher_epoch: 4,
    };
    const LIMITS: Limits = Limits {
        frames: 4,
        payload_bytes: 12,
        window_us: 100,
    };

    fn frame(n: u64, key: bool) -> EncodedFrame {
        EncodedFrame::new(
            MediaFormat::new(Codec::H264, 64, 48, 30, 2000),
            n * 10,
            n,
            key,
            vec![n as u8; 3],
        )
        .unwrap()
    }

    fn recording() -> Recording {
        let mut r = Recording::new(S, LIMITS, 500).unwrap();
        r.push(S, 0, &frame(1, true), None).unwrap();
        r.push(S, 1, &frame(2, false), Some(1)).unwrap();
        r
    }

    #[test]
    fn rewind_preroll_then_follow_moving_live_edge() {
        let mut r = recording();
        r.push(S, 2, &frame(5, true), None).unwrap();
        r.push(S, 3, &frame(6, false), Some(5)).unwrap();
        for pts in [9, 61] {
            assert_eq!(r.rewind(S, 3, pts).unwrap_err(), Error::OutsideWindow);
        }
        let mut c = r.rewind(S, 3, 59).unwrap();
        assert_eq!(r.next(S, 3, &mut c), Ok(Playback::Frame(&frame(5, true))));
        r.push(S, 4, &frame(7, false), Some(6)).unwrap();
        for n in [6, 7] {
            assert_eq!(r.next(S, 4, &mut c), Ok(Playback::Frame(&frame(n, false))));
        }
        assert_eq!(r.next(S, 4, &mut c), Ok(Playback::Live));
        r.push(S, 5, &frame(8, true), None).unwrap();
        assert_eq!(r.next(S, 5, &mut c), Ok(Playback::Frame(&frame(8, true))));
        assert_eq!(
            r.usage(),
            Usage {
                frames: 4,
                payload_bytes: 12,
                evicted_frames: 2,
                replayed_bytes: 12
            }
        );
    }

    #[test]
    fn scope_epoch_and_instance_isolation() {
        let mut r = recording();
        let mut c = r.rewind(S, 1, 20).unwrap();
        for other in [
            Scope { tenant: 0, ..S },
            Scope {
                publication: 0,
                ..S
            },
            Scope { rendition: 0, ..S },
            Scope {
                publisher_epoch: 0,
                ..S
            },
        ] {
            assert_eq!(r.next(other, 1, &mut c), Err(Error::WrongScope));
            assert_eq!(
                r.push(other, 1, &frame(3, true), None),
                Err(Error::WrongScope)
            );
        }
        assert_eq!(recording().next(S, 1, &mut c), Err(Error::StaleCursor));
        assert_eq!(r.advance_epoch(4, 1), Err(Error::OutOfOrder));
        r.advance_epoch(5, 1).unwrap();
        assert_eq!(r.usage().payload_bytes, 0);
        let new = Scope {
            publisher_epoch: 5,
            ..S
        };
        assert_eq!(r.window(S, 1), Err(Error::WrongScope));
        assert_eq!(
            r.push(new, 1, &frame(3, false), Some(2)),
            Err(Error::InvalidDependency)
        );
        r.push(new, 1, &frame(0, true), None).unwrap();
        assert_eq!(r.next(new, 1, &mut c), Err(Error::StaleCursor));
    }

    #[test]
    fn expiry_and_revocation_are_terminal() {
        for error in [Error::Revoked, Error::Expired] {
            let mut r = recording();
            let mut c = r.rewind(S, 1, 10).unwrap();
            if error == Error::Revoked {
                r.revoke();
            }
            assert_eq!(r.next(S, 500, &mut c), Err(error));
            assert_eq!(r.usage().frames, 0);
            assert_eq!(r.push(S, 501, &frame(3, true), None), Err(error));
            assert_eq!(r.advance_epoch(5, 501), Err(error));
        }
    }

    #[test]
    fn idle_and_media_age_expire_whole_groups() {
        let mut r = recording();
        let mut c = r.rewind(S, 1, 20).unwrap();
        assert_eq!(r.tick(0), Err(Error::ClockRegression));
        r.push(S, 2, &frame(11, true), None).unwrap();
        assert_eq!(r.next(S, 2, &mut c), Err(Error::OutsideWindow));
        assert_eq!(
            r.window(S, 101).unwrap(),
            Some(Window {
                first_pts_us: 110,
                live_pts_us: 110
            })
        );
        assert_eq!(r.window(S, 102).unwrap(), None);
        assert_eq!(
            r.push(S, 102, &frame(11, true), None),
            Err(Error::OutOfOrder)
        );
    }

    #[test]
    fn rejects_gaps_wrong_parents_and_format_changes() {
        let mut r = recording();
        let changed = EncodedFrame::new(
            MediaFormat::new(Codec::H264, 128, 48, 30, 2000),
            30,
            3,
            false,
            vec![1],
        )
        .unwrap();
        for (bad, parent) in [
            (frame(3, false), None),
            (frame(3, true), Some(2)),
            (frame(4, false), Some(2)),
            (frame(3, false), Some(1)),
            (changed, Some(2)),
        ] {
            assert_eq!(r.push(S, 2, &bad, parent), Err(Error::InvalidDependency));
        }
        r.push(S, 2, &frame(3, false), Some(2)).unwrap();
        assert_eq!(r.usage().frames, 3);
    }

    #[test]
    fn independent_caps_and_atomic_refusal() {
        for limits in [
            Limits {
                frames: 2,
                ..LIMITS
            },
            Limits {
                payload_bytes: 6,
                ..LIMITS
            },
        ] {
            let mut r = Recording::new(S, limits, 500).unwrap();
            r.push(S, 0, &frame(1, true), None).unwrap();
            r.push(S, 1, &frame(2, false), Some(1)).unwrap();
            let before = r.usage();
            assert_eq!(
                r.push(S, 2, &frame(3, false), Some(2)),
                Err(Error::Capacity)
            );
            assert_eq!(r.usage(), before);
            r.push(S, 2, &frame(3, true), None).unwrap();
            assert_eq!(r.usage().evicted_frames, 2);
            assert_eq!(r.usage().payload_bytes, 3);
        }
    }
}
