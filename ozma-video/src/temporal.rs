// SPDX-License-Identifier: AGPL-3.0-only
//! Exact motion prediction from an immutable, acknowledged packed RGBA8 frame.
//! Authenticate packets and supply fresh session state on both paths. Checksums
//! detect reconstruction errors only. Promote decoded pixels only after success
//! and use an independent refresh outside this codec when confirmation is lost.

const TILE: usize = 32;
const RANGE: usize = 16;
const HEADER: usize = 4 + 4 * 8 + 4 + 2 * 8 + 1;
const SAME: u8 = 0;
const RAW: u8 = 1;
const PATCH: u8 = 2;
const COPY: u8 = 3;
const COPY_PATCH: u8 = 4;

#[derive(Clone, Copy, Debug)]
pub struct Reference<'a> {
    pub epoch: u64,
    pub revision: u64,
    pub sequence: u64,
    pub width: u16,
    pub height: u16,
    pub rgba: &'a [u8],
}

/// Trusted current grant and receiver acknowledgement. Epoch identifies the
/// source and configuration; revision changes on grant replacement.
#[derive(Clone, Copy, Debug)]
pub struct Authority {
    pub epoch: u64,
    pub revision: u64,
    pub allowed: bool,
    pub confirmed: Option<u64>,
    pub next: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Unauthorized,
    Sequence,
    Frame,
    Packet,
    Checksum,
}

impl Reference<'_> {
    fn validate(self, a: Authority) -> Result<(), Error> {
        if !a.allowed || (self.epoch, self.revision) != (a.epoch, a.revision) {
            return Err(Error::Unauthorized);
        }
        if self.sequence == 0
            || a.confirmed != Some(self.sequence)
            || self.sequence.checked_add(1) != Some(a.next)
        {
            return Err(Error::Sequence);
        }
        if !(1..=8192).contains(&self.width)
            || !(1..=8192).contains(&self.height)
            || self.rgba.len() > 64 * 1024 * 1024
            || self.rgba.len() != self.width as usize * self.height as usize * 4
        {
            return Err(Error::Frame);
        }
        Ok(())
    }

    fn blocks(self) -> impl Iterator<Item = Block> {
        let (width, height) = (self.width as usize, self.height as usize);
        (0..height).step_by(TILE).flat_map(move |y| {
            (0..width).step_by(TILE).map(move |x| Block {
                x,
                y,
                w: TILE.min(width - x),
                h: TILE.min(height - y),
                width,
                height,
            })
        })
    }
}

#[derive(Clone, Copy)]
struct Block {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    width: usize,
    height: usize,
}

impl Block {
    fn offset(self, row: usize) -> usize {
        ((self.y + row) * self.width + self.x) * 4
    }
    fn read(self, frame: &[u8], out: &mut Vec<u8>) {
        out.clear();
        for y in 0..self.h {
            let i = self.offset(y);
            out.extend_from_slice(&frame[i..i + self.w * 4]);
        }
    }
    fn source(self, dx: i8, dy: i8) -> Option<Self> {
        let x = self.x.checked_add_signed(dx as isize)?;
        let y = self.y.checked_add_signed(dy as isize)?;
        (x.abs_diff(self.x) <= RANGE
            && y.abs_diff(self.y) <= RANGE
            && x + self.w <= self.width
            && y + self.h <= self.height)
            .then_some(Self { x, y, ..self })
    }
}

fn tag(bytes: &[u8]) -> [u8; 8] {
    bytes
        .iter()
        .fold(0xcbf29ce484222325u64, |h, &b| {
            (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
        })
        .to_le_bytes()
}

// Compare actual serialized lengths. Stop once the candidate cannot win.
fn consider(
    base: &[u8],
    target: &[u8],
    vector: Option<(i8, i8)>,
    best: &mut Vec<u8>,
    trial: &mut Vec<u8>,
) {
    trial.clear();
    if let Some((dx, dy)) = vector {
        trial.extend([COPY, dx as u8, dy as u8]);
    } else {
        trial.push(SAME);
    }
    if base != target {
        if trial.len() + 2 + 22 >= best.len() {
            return;
        }
        trial[0] = if vector.is_some() { COPY_PATCH } else { PATCH };
        trial.extend([0, 0]);
        let start = trial.len();
        trial.extend(b"OVD1");
        trial.extend(tag(base));
        let mut gap = 0usize;
        for (&a, &b) in base.iter().zip(target) {
            if a == b {
                gap += 1;
                continue;
            }
            while gap >= 128 {
                trial.push(gap as u8 | 128);
                gap >>= 7;
            }
            trial.extend([gap as u8, b.wrapping_sub(a)]);
            gap = 0;
            if trial.len() + 8 >= best.len() {
                return;
            }
        }
        trial.extend(tag(&trial[start..]));
        let len = (trial.len() - start) as u16;
        trial[start - 2..start].copy_from_slice(&len.to_be_bytes());
    }
    if trial.len() < best.len() {
        std::mem::swap(best, trial);
    }
}

/// Returns `None` when the complete packet exceeds `budget`. At most 33×33
/// source positions per block, shortlisted by three pixel probes. Fully score
/// at most four matches plus the previous winning displacement. A missed
/// match affects compression only. Sources can straddle any tile boundary.
pub fn encode(
    r: Reference<'_>,
    a: Authority,
    rgba: &[u8],
    budget: usize,
) -> Result<Option<Vec<u8>>, Error> {
    r.validate(a)?;
    if rgba.len() != r.rgba.len() {
        return Err(Error::Frame);
    }
    if budget < HEADER {
        return Ok(None);
    }
    let mut out = b"OVT1".to_vec();
    for n in [r.epoch, r.revision, r.sequence, a.next] {
        out.extend(n.to_be_bytes());
    }
    out.extend(r.width.to_be_bytes());
    out.extend(r.height.to_be_bytes());
    out.extend(tag(r.rgba));
    out.extend(tag(rgba));
    out.push(0);
    let (mut target, mut source, mut best, mut trial) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut previous = None;
    for b in r.blocks() {
        b.read(rgba, &mut target);
        b.read(r.rgba, &mut source);
        best.clear();
        best.push(RAW);
        best.extend_from_slice(&target);
        consider(&source, &target, None, &mut best, &mut trial);
        if best.len() > 3 {
            if let Some((dx, dy)) = previous {
                if let Some(s) = b.source(dx, dy) {
                    s.read(r.rgba, &mut source);
                    consider(&source, &target, previous, &mut best, &mut trial);
                }
            }
        }
        if best.len() > 3 {
            let mut remaining = 4;
            'search: for y in b.y.saturating_sub(RANGE)..=(b.y + RANGE).min(b.height - b.h) {
                for x in b.x.saturating_sub(RANGE)..=(b.x + RANGE).min(b.width - b.w) {
                    let s = Block { x, y, ..b };
                    let v = Some((
                        (x as isize - b.x as isize) as i8,
                        (y as isize - b.y as isize) as i8,
                    ));
                    if v == previous || v == Some((0, 0)) {
                        continue;
                    }
                    let mut hits = 0;
                    for (i, j) in [(0, 0), (b.w / 2, b.h / 2), (b.w - 1, b.h - 1)] {
                        let p = s.offset(j) + 4 * i;
                        let q = (j * b.w + i) * 4;
                        hits += usize::from(r.rgba[p..p + 4] == target[q..q + 4]);
                    }
                    if hits < 2 {
                        continue;
                    }
                    s.read(r.rgba, &mut source);
                    consider(&source, &target, v, &mut best, &mut trial);
                    remaining -= 1;
                    if best.len() == 3 || remaining == 0 {
                        break 'search;
                    }
                }
            }
        }
        if matches!(best[0], COPY | COPY_PATCH) {
            previous = Some((best[1] as i8, best[2] as i8));
        }
        if out.len() + best.len() >= HEADER + rgba.len() {
            if HEADER + rgba.len() > budget {
                return Ok(None);
            }
            out.truncate(HEADER);
            out[HEADER - 1] = 1;
            out.extend_from_slice(rgba);
            break;
        }
        if out.len() + best.len() > budget {
            return Ok(None);
        }
        out.extend_from_slice(&best);
    }
    Ok(Some(out))
}

fn take<'a>(input: &mut &'a [u8], n: usize) -> Result<&'a [u8], Error> {
    let (part, rest) = input.split_at_checked(n).ok_or(Error::Packet)?;
    *input = rest;
    Ok(part)
}

fn patch(pixels: &mut [u8], input: &mut &[u8]) -> Result<(), Error> {
    let n = u16::from_be_bytes(take(input, 2)?.try_into().unwrap()) as usize;
    if !(22..=20 + 2 * pixels.len()).contains(&n) {
        return Err(Error::Packet);
    }
    let (body, sum) = take(input, n)?.split_at(n - 8);
    if &body[..4] != b"OVD1" || body[4..12] != tag(pixels) || sum != tag(body) {
        return Err(Error::Checksum);
    }
    let mut edits = &body[12..];
    let mut pos = 0;
    while !edits.is_empty() {
        let first = take(&mut edits, 1)?[0];
        pos += usize::from(first & 127);
        // A packed tile is at most 4096 bytes, hence two gap bytes suffice.
        if first >= 128 {
            let high = take(&mut edits, 1)?[0];
            if !(1..=31).contains(&high) {
                return Err(Error::Packet);
            }
            pos += usize::from(high) << 7;
        }
        let delta = take(&mut edits, 1)?[0];
        if delta == 0 {
            return Err(Error::Packet);
        }
        let p = pixels.get_mut(pos).ok_or(Error::Packet)?;
        *p = p.wrapping_add(delta);
        pos += 1;
    }
    Ok(())
}

/// Independent parser. All copies read the confirmed image, never an earlier
/// destination. No partially reconstructed image escapes on failure.
pub fn decode(r: Reference<'_>, a: Authority, mut input: &[u8]) -> Result<Vec<u8>, Error> {
    r.validate(a)?;
    if input.len() > HEADER + r.rgba.len() || take(&mut input, 4)? != b"OVT1" {
        return Err(Error::Packet);
    }
    for n in [r.epoch, r.revision, r.sequence, a.next] {
        if take(&mut input, 8)? != n.to_be_bytes() {
            return Err(Error::Packet);
        }
    }
    if take(&mut input, 2)? != r.width.to_be_bytes()
        || take(&mut input, 2)? != r.height.to_be_bytes()
    {
        return Err(Error::Frame);
    }
    if take(&mut input, 8)? != tag(r.rgba) {
        return Err(Error::Checksum);
    }
    let expected = take(&mut input, 8)?;
    let mut frame = vec![0; r.rgba.len()];
    match take(&mut input, 1)?[0] {
        1 => frame.copy_from_slice(take(&mut input, r.rgba.len())?),
        0 => {
            let mut tile = Vec::new();
            for b in r.blocks() {
                let op = take(&mut input, 1)?[0];
                match op {
                    SAME | PATCH => b.read(r.rgba, &mut tile),
                    RAW => {
                        tile.clear();
                        tile.extend_from_slice(take(&mut input, b.w * b.h * 4)?);
                    }
                    COPY | COPY_PATCH => {
                        let v = take(&mut input, 2)?;
                        b.source(v[0] as i8, v[1] as i8)
                            .ok_or(Error::Packet)?
                            .read(r.rgba, &mut tile);
                    }
                    _ => return Err(Error::Packet),
                }
                if matches!(op, PATCH | COPY_PATCH) {
                    patch(&mut tile, &mut input)?;
                }
                for (y, row) in tile.chunks_exact(b.w * 4).enumerate() {
                    let i = b.offset(y);
                    frame[i..i + row.len()].copy_from_slice(row);
                }
            }
        }
        _ => return Err(Error::Packet),
    }
    if !input.is_empty() {
        return Err(Error::Packet);
    }
    if tag(&frame) != expected {
        return Err(Error::Checksum);
    }
    Ok(frame)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    const AUTH: Authority = Authority {
        epoch: 7,
        revision: 3,
        allowed: true,
        confirmed: Some(1),
        next: 2,
    };
    fn reference(width: u16, height: u16, rgba: &[u8]) -> Reference<'_> {
        Reference {
            width,
            height,
            rgba,
            epoch: 7,
            revision: 3,
            sequence: 1,
        }
    }
    // Sample a larger deterministic texture so exposed edges contain new data.
    fn scene(w: usize, h: usize, dx: usize, dy: usize) -> Vec<u8> {
        let mut image = Vec::with_capacity(w * h * 4);
        for y in dy..dy + h {
            for x in dx..dx + w {
                let n = ((y * 8192 + x) as u32).wrapping_mul(0x9e3779b9);
                image.extend((n ^ n.rotate_right(13)).to_le_bytes());
            }
        }
        image
    }

    #[test]
    fn crossing_tiles_with_alpha_edit_and_partial_edges() {
        let base = scene(99, 67, 0, 0);
        let r = reference(99, 67, &base);
        let mut next = scene(99, 67, 7, 5);
        next[(31 * 99 + 31) * 4 + 3] ^= 255;
        let packet = encode(r, AUTH, &next, usize::MAX).unwrap().unwrap();
        assert_eq!(&packet[HEADER..HEADER + 3], &[COPY_PATCH, 7, 5]);
        assert_eq!(&packet[HEADER + 5..HEADER + 9], b"OVD1");
        assert_eq!(decode(r, AUTH, &packet).unwrap(), next);
        assert_eq!(encode(r, AUTH, &next, packet.len() - 1), Ok(None));
        assert_eq!(
            encode(r, AUTH, &next, packet.len()).unwrap().unwrap(),
            packet
        );
        for i in [
            0,
            4,
            12,
            20,
            28,
            36,
            40,
            48,
            56,
            HEADER,
            HEADER + 1,
            HEADER + 3,
            HEADER + 5,
            HEADER + 18,
            HEADER + 23,
            packet.len() - 1,
        ] {
            let mut bad = packet.clone();
            bad[i] ^= 128;
            assert!(decode(r, AUTH, &bad).is_err(), "offset {i}");
        }
        let mut wrong = base.clone();
        wrong[0] ^= 1;
        assert_eq!(
            decode(reference(99, 67, &wrong), AUTH, &packet),
            Err(Error::Checksum)
        );
    }

    #[test]
    fn reverse_motion_reads_original_even_after_overwrite() {
        let base = scene(96, 32, 16, 0);
        let r = reference(96, 32, &base);
        let next = scene(96, 32, 0, 0);
        let packet = encode(r, AUTH, &next, usize::MAX).unwrap().unwrap();
        assert_eq!(&packet[packet.len() - 6..], &[COPY, 240, 0, COPY, 240, 0]);
        assert_eq!(decode(r, AUTH, &packet).unwrap(), next);
    }

    #[test]
    fn reject_unconfirmed_stale_or_revoked_inputs() {
        let r = reference(1, 1, &[1; 4]);
        let packet = encode(r, AUTH, r.rgba, 100).unwrap().unwrap();
        for a in [
            Authority {
                allowed: false,
                ..AUTH
            },
            Authority { epoch: 8, ..AUTH },
            Authority {
                revision: 4,
                ..AUTH
            },
            Authority {
                confirmed: None,
                ..AUTH
            },
            Authority {
                confirmed: Some(2),
                ..AUTH
            },
            Authority { next: 3, ..AUTH },
            Authority { next: 1, ..AUTH },
        ] {
            assert!(encode(r, a, r.rgba, 100).is_err());
            assert!(decode(r, a, &packet).is_err());
        }
        let max = Reference {
            sequence: u64::MAX,
            ..r
        };
        assert_eq!(
            encode(
                max,
                Authority {
                    confirmed: Some(u64::MAX),
                    next: 0,
                    ..AUTH
                },
                r.rgba,
                100
            ),
            Err(Error::Sequence)
        );
        assert_eq!(
            encode(Reference { width: 0, ..r }, AUTH, r.rgba, 100),
            Err(Error::Frame)
        );
    }

    #[test]
    fn stationary_sparse_and_raw_costs_and_framing() {
        let r = reference(32, 32, &[0; 4096]);
        let mut next = r.rgba.to_vec();
        for (mode, len) in [(SAME, 1), (PATCH, 26), (RAW, 4096)] {
            match mode {
                PATCH => next[4095] = 1,
                RAW => next.fill(255),
                _ => {}
            }
            let mut p = encode(r, AUTH, &next, HEADER + len).unwrap().unwrap();
            assert_eq!(p.len(), HEADER + len);
            if mode == RAW {
                assert_eq!(p[HEADER - 1], 1);
            } else {
                assert_eq!(p[HEADER], mode);
            }
            assert_eq!(decode(r, AUTH, &p).unwrap(), next);
            assert!(decode(r, AUTH, &p[..p.len() - 1]).is_err());
            p.push(0);
            assert!(decode(r, AUTH, &p).is_err());
        }
    }

    #[test]
    #[ignore = "synthetic throughput and wire sizes; run in release mode"]
    fn benchmark_motion() {
        use crate::tiles::TiledEncoder;
        const W: usize = 640;
        const H: usize = 360;
        for (dx, dy) in [(0, 8), (7, 5)] {
            let mut tiled = TiledEncoder::new(W as u32, H as u32, TILE as u32, 7).unwrap();
            let mut base = scene(W, H, 0, 0);
            tiled.encode(&base, true, usize::MAX).unwrap().unwrap();
            let (mut bytes, mut baseline) = (0, 0);
            let (mut enc, mut dec) = (Duration::ZERO, Duration::ZERO);
            for seq in 1..=30 {
                let mut next = scene(W, H, seq * dx, seq * dy);
                next[4 * (W * 100 + 100) + 3] ^= 1;
                let r = Reference {
                    sequence: seq as u64,
                    ..reference(W as u16, H as u16, &base)
                };
                let a = Authority {
                    confirmed: Some(r.sequence),
                    next: r.sequence + 1,
                    ..AUTH
                };
                let start = Instant::now();
                let p = encode(r, a, &next, usize::MAX).unwrap().unwrap();
                enc += start.elapsed();
                bytes += p.len();
                let start = Instant::now();
                let reconstructed = decode(r, a, &p).unwrap();
                dec += start.elapsed();
                assert_eq!(next, reconstructed);
                baseline += tiled
                    .encode(&next, false, usize::MAX)
                    .unwrap()
                    .unwrap()
                    .iter()
                    .map(|(_, p)| 4 + p.len())
                    .sum::<usize>();
                base = reconstructed;
            }
            println!("640x360 30 deltas ({dx},{dy}): temporal={bytes} tiled={baseline} encode/frame={:?} decode/frame={:?}",enc/30,dec/30);
            assert!(bytes < baseline);
        }
    }
}
