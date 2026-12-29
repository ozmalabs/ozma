// SPDX-License-Identifier: AGPL-3.0-only
//! Packed RGBA8 to one OVO1 operation per frame. Transport supplies authentication.

pub(crate) const HEADER: usize = 41;
const SEED: u8 = 0;
const REPLACE: u8 = 1;
const RESIDUAL: u8 = 2;

#[derive(Debug, PartialEq, Eq)]
pub enum LiveError {
    Dimensions,
    FrameLength,
    SequenceExhausted,
    Allocation,
}

/// One encoder per epoch. Retains a single reference (at most 64 MiB).
#[derive(Clone)]
pub struct LiveEncoder {
    width: usize,
    height: usize,
    epoch: u64,
    sequence: u64,
    reference: Vec<u8>,
}

impl LiveEncoder {
    pub(crate) fn unchanged(&self, rgba: &[u8]) -> bool {
        self.reference == rgba
    }

    pub fn new(width: u32, height: u32, epoch: u64) -> Result<Self, LiveError> {
        if !(1..=8192).contains(&width)
            || !(1..=8192).contains(&height)
            || width * height * 4 > 64 * 1024 * 1024
        {
            return Err(LiveError::Dimensions);
        }
        Ok(Self {
            width: width as usize,
            height: height as usize,
            epoch,
            sequence: 0,
            reference: Vec::new(),
        })
    }

    /// The first successful call seeds sequence 1. Force a seed after packet loss.
    /// Errors leave the sequence and reference unchanged.
    pub fn encode(&mut self, rgba: &[u8], force_seed: bool) -> Result<Vec<u8>, LiveError> {
        self.schedule(rgba, force_seed, usize::MAX)?
            .ok_or(LiveError::Allocation)
    }

    /// Select a complete operation before allocating its payload. A rejected
    /// picture consumes neither sequence nor reference. After a failed send,
    /// callers must force a fresh seed or discard the encoder.
    pub fn schedule(
        &mut self,
        rgba: &[u8],
        force_seed: bool,
        available_bytes: usize,
    ) -> Result<Option<Vec<u8>>, LiveError> {
        if rgba.len() != self.width * self.height * 4 {
            return Err(LiveError::FrameLength);
        }
        let next = self
            .sequence
            .checked_add(1)
            .ok_or(LiveError::SequenceExhausted)?;
        let full = Region {
            x: 0,
            y: 0,
            w: self.width,
            h: self.height,
            stride: self.width * 4,
        };
        let (kind, region, len) = if force_seed || self.reference.is_empty() {
            (SEED, full, rgba.len())
        } else if let Some(rect) = full.changes(&self.reference, rgba) {
            // All headers cost 41 bytes. Count edits without allocating losing candidates.
            let raw = rect.w * rect.h * 4;
            let mut sparse = 20; // magic and two FNV tags
            for (gap, _) in rect.edits(&self.reference, rgba) {
                sparse += 1 + (usize::BITS - (gap | 1).leading_zeros()).div_ceil(7) as usize;
                if sparse >= raw {
                    break;
                }
            }
            if sparse < raw {
                (RESIDUAL, rect, sparse)
            } else if raw < rgba.len() {
                (REPLACE, rect, raw)
            } else {
                (SEED, full, raw)
            }
        } else {
            (RESIDUAL, full, 0)
        };

        if HEADER + len > available_bytes {
            return Ok(None);
        }
        let mut out = Vec::new();
        out.try_reserve_exact(HEADER + len)
            .map_err(|_| LiveError::Allocation)?;
        out.extend_from_slice(b"OVO1");
        out.push(kind);
        let base = if kind == SEED { 0 } else { self.sequence };
        for value in [self.epoch, base, next] {
            out.extend_from_slice(&value.to_be_bytes());
        }
        for value in [region.x, region.y, region.w, region.h] {
            out.extend_from_slice(&(value as u16).to_be_bytes());
        }
        out.extend_from_slice(&(len as u32).to_be_bytes());
        if kind == SEED {
            out.extend_from_slice(rgba);
        } else if kind == REPLACE {
            for row in region.rows(rgba) {
                out.extend_from_slice(row);
            }
        } else if len != 0 {
            out.extend_from_slice(b"OVD1");
            out.extend(tag(region.rows(&self.reference).flatten()));
            for (mut gap, delta) in region.edits(&self.reference, rgba) {
                while gap >= 128 {
                    out.push(gap as u8 | 128);
                    gap >>= 7;
                }
                out.extend([gap as u8, delta]);
            }
            out.extend(tag(out[HEADER..].iter()));
        }
        debug_assert_eq!(out.len(), HEADER + len);
        if self.reference.is_empty() {
            self.reference
                .try_reserve_exact(rgba.len())
                .map_err(|_| LiveError::Allocation)?;
            self.reference.extend_from_slice(rgba);
        } else if len != 0 {
            self.reference.copy_from_slice(rgba);
        }
        self.sequence = next;
        Ok(Some(out))
    }
}

#[derive(Clone, Copy)]
struct Region {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    stride: usize,
}

impl Region {
    fn rows(self, frame: &[u8]) -> impl Iterator<Item = &[u8]> {
        frame
            .chunks_exact(self.stride)
            .skip(self.y)
            .take(self.h)
            .map(move |row| &row[self.x * 4..(self.x + self.w) * 4])
    }

    fn changes(self, before: &[u8], after: &[u8]) -> Option<Self> {
        let (mut left, mut top, mut right, mut bottom) = (self.w, self.h, 0, 0);
        for (y, (a, b)) in self.rows(before).zip(self.rows(after)).enumerate() {
            if a == b {
                continue;
            }
            let mut pixels = a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0);
            left = left.min(pixels.clone().position(|(a, b)| a != b).unwrap());
            right = right.max(pixels.rposition(|(a, b)| a != b).unwrap() + 1);
            top = top.min(y);
            bottom = y + 1;
        }
        (bottom != 0).then(|| Self {
            x: left,
            y: top,
            w: right - left,
            h: bottom - top,
            stride: self.stride,
        })
    }

    // Gaps count packed bytes since the previous edit, excluding row padding.
    fn edits<'a>(
        self,
        before: &'a [u8],
        after: &'a [u8],
    ) -> impl Iterator<Item = (usize, u8)> + 'a {
        let mut next = 0;
        self.rows(before)
            .flatten()
            .zip(self.rows(after).flatten())
            .enumerate()
            .filter_map(move |(i, (&a, &b))| {
                if a == b {
                    return None;
                }
                let gap = i - next;
                next = i + 1;
                Some((gap, b.wrapping_sub(a)))
            })
    }
}

fn tag<'a>(bytes: impl Iterator<Item = &'a u8>) -> [u8; 8] {
    bytes
        .fold(0xcbf29ce484222325u64, |hash, &b| {
            (hash ^ u64::from(b)).wrapping_mul(0x100000001b3)
        })
        .to_le_bytes()
}

#[cfg(test)]
mod tests {
    #[test]
    fn rejected_unit_preserves_last_admitted_reference() {
        let mut encoder = super::LiveEncoder::new(2, 1, 1).unwrap();
        let original = [0u8; 8];
        assert!(encoder.schedule(&original, false, 48).unwrap().is_none());
        assert_eq!(
            encoder
                .schedule(&original, false, 49)
                .unwrap()
                .unwrap()
                .len(),
            49
        );
        assert!(encoder.schedule(&[1; 8], false, 45).unwrap().is_none());
        let reuse = encoder.schedule(&original, false, 41).unwrap().unwrap();
        assert_eq!(&reuse[13..21], &1u64.to_be_bytes());
        assert_eq!(&reuse[21..29], &2u64.to_be_bytes());
        assert_eq!(reuse.len(), 41);
    }
    use super::*;

    #[test]
    fn ovo1_sequence_refresh_and_unchanged() {
        let mut encoder = LiveEncoder::new(1, 1, 0x0102030405060708).unwrap();
        let pixel = [1, 2, 3, 4];
        assert_eq!(
            encoder.encode(&pixel, false).unwrap(),
            [
                79, 86, 79, 49, 0, 1, 2, 3, 4, 5, 6, 7, 8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                0, 0, 1, 0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 4, 1, 2, 3, 4
            ]
        );
        assert_eq!(encoder.encode(&[], true), Err(LiveError::FrameLength));
        let same = encoder.encode(&pixel, false).unwrap();
        assert_eq!(same.len(), 41);
        assert_eq!((same[4], same[20], same[28], same[40]), (2, 1, 2, 0));
        for (force, frame, next) in [(true, pixel, 3), (false, [9; 4], 4)] {
            let seed = encoder.encode(&frame, force).unwrap();
            assert_eq!((seed[4], seed[20], seed[28]), (0, 0, next));
            assert_eq!(&seed[41..], &frame);
        }
        encoder.sequence = u64::MAX;
        assert_eq!(
            encoder.encode(&pixel, true),
            Err(LiveError::SequenceExhausted)
        );
    }

    #[test]
    fn packed_region_ovd1_tags_multibyte_gap_and_wrap() {
        let mut encoder = LiveEncoder::new(34, 3, 7).unwrap();
        let mut frame = [255; 408];
        encoder.encode(&frame, false).unwrap();
        frame[144] = 1;
        frame[406] = 254;
        let op = encoder.encode(&frame, false).unwrap();
        assert_eq!(op[4], 2);
        assert_eq!(&op[29..41], &[0, 2, 0, 1, 0, 32, 0, 2, 0, 0, 0, 25]);
        assert_eq!(
            &op[41..],
            &[
                79, 86, 68, 49, 37, 128, 128, 87, 52, 175, 144, 37, 0, 2, 253, 1, 255, 134, 28,
                154, 243, 96, 214, 15, 101
            ]
        );
        frame[144] = 5;
        frame[280] = 6;
        let op = encoder.encode(&frame, false).unwrap();
        assert_eq!((op[4], op[20], op[28]), (1, 2, 3));
        assert_eq!(&op[29..37], &[0, 2, 0, 1, 0, 1, 0, 2]);
        assert_eq!(&op[41..], &[5, 255, 255, 255, 6, 255, 255, 255]);
    }

    #[test]
    fn limits_and_exact_cost_boundary() {
        for (w, h) in [(0, 1), (1, 0), (8193, 1), (8192, 2049), (1, u32::MAX)] {
            assert!(LiveEncoder::new(w, h, 0).is_err());
        }
        assert!(LiveEncoder::new(8192, 2048, 0).is_ok());
        for (width, kind) in [(6, SEED), (7, RESIDUAL)] {
            let mut encoder = LiveEncoder::new(width, 1, 0).unwrap();
            let mut frame = vec![0; width as usize * 4];
            encoder.encode(&frame, false).unwrap();
            frame[0] = 1;
            *frame.last_mut().unwrap() = 2;
            let op = encoder.encode(&frame, false).unwrap();
            assert_eq!((op[4], op.len()), (kind, 41 + 24));
        }
    }
}
