// SPDX-License-Identifier: AGPL-3.0-only
//! Independent row-major RGBA8 streams. Bind region ID, geometry, grant and
//! packet together in authenticated transport. Start a new compiler on grant
//! or configuration changes. Both codecs advance the same regional sequence.

use crate::{
    incumbent::{self, Candidate, Controller, Measurement},
    live::{LiveEncoder, LiveError},
    temporal,
};
use std::borrow::Cow;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Packet bytes plus a four-byte region ID per update.
    pub bytes: usize,
    pub updates: usize,
    /// Total pixels admitted to motion search. Zero selects live only.
    pub temporal_pixels: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Analysis {
    /// Up to 256 evenly spaced pixels. Motion counts changed samples that
    /// match a displaced reference pixel, texture counts strong RGB edges.
    pub samples: u16,
    pub changed: u16,
    pub motion: u16,
    pub texture: u16,
}

fn analyze(now: &[u8], before: &[u8], width: usize) -> Analysis {
    let pixels = now.as_chunks::<4>().0;
    let old = before.as_chunks::<4>().0;
    let mut a = Analysis::default();
    let step = pixels.len().div_ceil(256);
    for (sample, start) in (0..pixels.len()).step_by(step).enumerate() {
        let i = start + (sample * 37) % step.min(pixels.len() - start);
        a.samples += 1;
        let p = pixels[i];
        let x = i % width;
        if x > 0 && (0..3).any(|c| p[c].abs_diff(pixels[i - 1][c]) >= 32) {
            a.texture += 1;
        }
        if old.is_empty() || old[i] == p {
            continue;
        }
        a.changed += 1;
        if (1..=16).any(|d| {
            (x >= d && old[i - d] == p)
                || (x + d < width && old[i + d] == p)
                || (i >= d * width && old[i - d * width] == p)
                || old.get(i + d * width) == Some(&p)
        }) {
            a.motion += 1;
        }
    }
    a
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Seed,
    Replace,
    Residual,
    Temporal,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Update {
    pub id: u32,
    pub sequence: u64,
    pub kind: Kind,
    pub analysis: Analysis,
    pub packet: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Batch {
    pub updates: Vec<Update>,
    pub skipped: usize,
    pub bytes: usize,
    pub temporal_pixels: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Live(LiveError),
    Temporal(temporal::Error),
    Confirmations,
    Tiles,
}

struct Stream {
    selector: Controller,
    live: LiveEncoder,
    pixels: Vec<u8>,
    sequence: u64,
}

pub struct Compiler {
    probe_every: u64,
    width: usize,
    height: usize,
    side: usize,
    epoch: u64,
    revision: u64,
    streams: Vec<Stream>,
}

impl Compiler {
    /// At most 64 MiB of source pixels, 4096 regions, and two reference
    /// copies per pixel (live and temporal). Staging can double references.
    pub fn new(
        width: u32,
        height: u32,
        side: u32,
        epoch: u64,
        revision: u64,
    ) -> Result<Self, LiveError> {
        LiveEncoder::new(width, height, epoch)?;
        if !(1..=1024).contains(&side) || width.div_ceil(side) * height.div_ceil(side) > 4096 {
            return Err(LiveError::Dimensions);
        }
        let mut streams = Vec::new();
        for y in (0..height).step_by(side as usize) {
            for x in (0..width).step_by(side as usize) {
                streams.push(Stream {
                    selector: Controller::default(),
                    live: LiveEncoder::new(side.min(width - x), side.min(height - y), epoch)?,
                    pixels: Vec::new(),
                    sequence: 0,
                });
            }
        }
        Ok(Self {
            probe_every: 1,
            width: width as usize,
            height: height as usize,
            side: side as usize,
            epoch,
            revision,
            streams,
        })
    }

    pub fn region_count(&self) -> usize {
        self.streams.len()
    }

    /// Probe motion less often when spatial coding wins. A changed scene
    /// with strong motion evidence can still request an immediate trial.
    pub fn set_probe_interval(&mut self, interval: u64) {
        self.probe_every = interval;
    }

    /// Supply trusted confirmed sequences in region order. None or a mismatch
    /// forces an independent seed even for unchanged pixels. Only call under
    /// the active grant. None returned or any error commits nothing.
    pub fn encode(
        &mut self,
        rgba: &[u8],
        confirmed: &[Option<u64>],
        limits: Limits,
    ) -> Result<Option<Batch>, Error> {
        if rgba.len() != self.width * self.height * 4 {
            return Err(Error::Live(LiveError::FrameLength));
        }
        let stride = self.width * 4;
        self.encode_regions(confirmed, limits, |_, (x, y, w, h)| {
            let mut pixels = Vec::with_capacity(w * h * 4);
            for row in rgba[y * stride..(y + h) * stride].chunks_exact(stride) {
                pixels.extend_from_slice(&row[x * 4..(x + w) * 4]);
            }
            Some(Cow::Owned(pixels))
        })
    }

    /// Supply complete, tightly packed RGBA8 tiles by row-major ID, in any
    /// order. Edge tiles are clipped to the frame. Include every tile on the
    /// first successful encode, then every change since the last commit.
    /// Omitted tiles retain their pixels and are reseeded from cache when
    /// unconfirmed. The grant and atomicity rules of [`Self::encode`] apply.
    pub fn encode_sparse(
        &mut self,
        tiles: &[(u32, Vec<u8>)],
        confirmed: &[Option<u64>],
        limits: Limits,
    ) -> Result<Option<Batch>, Error> {
        let count = self.region_count();
        // Every commit initializes all streams together.
        if tiles.len() > count || (self.streams[0].sequence == 0 && tiles.len() != count) {
            return Err(Error::Tiles);
        }
        let mut indexed = vec![None; count];
        for (id, pixels) in tiles {
            let id = *id as usize;
            let slot = indexed.get_mut(id).ok_or(Error::Tiles)?;
            if slot.replace(pixels.as_slice()).is_some() {
                return Err(Error::Tiles);
            }
            let (_, _, w, h) = self.geometry(id);
            if pixels.len() != w * h * 4 {
                return Err(Error::Live(LiveError::FrameLength));
            }
        }
        self.encode_regions(confirmed, limits, |id, _| indexed[id].map(Cow::Borrowed))
    }

    fn geometry(&self, id: usize) -> (usize, usize, usize, usize) {
        let cols = self.width.div_ceil(self.side);
        let (x, y) = (id % cols * self.side, id / cols * self.side);
        (
            x,
            y,
            self.side.min(self.width - x),
            self.side.min(self.height - y),
        )
    }

    fn encode_regions<'a>(
        &mut self,
        confirmed: &[Option<u64>],
        limits: Limits,
        source: impl Fn(usize, (usize, usize, usize, usize)) -> Option<Cow<'a, [u8]>>,
    ) -> Result<Option<Batch>, Error> {
        if confirmed.len() != self.region_count() {
            return Err(Error::Confirmations);
        }
        let mut batch = Batch {
            updates: Vec::new(),
            skipped: 0,
            bytes: 0,
            temporal_pixels: 0,
        };
        let mut pending = Vec::new();
        for (id, s) in self.streams.iter().enumerate() {
            let geometry = self.geometry(id);
            let (_, _, w, h) = geometry;
            let supplied = source(id, geometry);
            let refresh = s.sequence == 0 || confirmed[id] != Some(s.sequence);
            if !refresh && supplied.as_deref().is_none_or(|p| p == s.pixels) {
                batch.skipped += 1;
                continue;
            }
            let pixels = supplied.unwrap_or(Cow::Borrowed(&s.pixels));
            let mut selector = if refresh {
                Controller::default()
            } else {
                s.selector.clone()
            };
            let available = (limits.bytes - batch.bytes).saturating_sub(4);
            if pending.len() == limits.updates || available < 41 {
                return Ok(None);
            }
            let analysis = analyze(&pixels, &s.pixels, w);
            // Even if OVT1 wins, keep the trial encoder: its next OVO1 delta
            // must refer to the pixels and sequence delivered by OVT1.
            let mut live = s.live.clone();
            let mut packet = live.encode(&pixels, refresh).map_err(Error::Live)?;
            let sequence = s.sequence + 1;
            let mut kind = match packet[4] {
                0 => Kind::Seed,
                1 => Kind::Replace,
                _ => Kind::Residual,
            };
            let budget = available.min(packet.len() - 1);
            if !refresh && budget >= 58 && w * h <= limits.temporal_pixels - batch.temporal_pixels {
                let r = temporal::Reference {
                    epoch: self.epoch,
                    revision: self.revision,
                    sequence: s.sequence,
                    width: w as u16,
                    height: h as u16,
                    rgba: &s.pixels,
                };
                let a = temporal::Authority {
                    epoch: self.epoch,
                    revision: self.revision,
                    allowed: true,
                    confirmed: confirmed[id],
                    next: sequence,
                };
                // LiveEncoder must advance even when motion wins. Its packet
                // is already available for fallback without another trial.
                let spatial = Candidate {
                    id: 0,
                    authorized: true,
                    compatible: true,
                    history_ready: true,
                    trial_us: 0,
                    scratch_bytes: 0,
                };
                let motion = Candidate {
                    id: 1,
                    scratch_bytes: pixels.len() as u64,
                    ..spatial
                };
                let probe_every = if self.probe_every != 0
                    && (analysis.motion > analysis.samples / 2 || packet.len() > available)
                {
                    1
                } else {
                    self.probe_every
                };
                let policy = incumbent::Limits {
                    max_error: 0,
                    bytes: available as u64,
                    latency_us: u64::MAX,
                    scratch_bytes: pixels.len() as u64,
                    probe_every,
                    probe_headroom_us: 0,
                };
                let mut result = None;
                let mut error = None;
                let choice = selector.choose(
                    &[spatial, motion],
                    Some(Candidate { id: 2, ..spatial }),
                    policy,
                    |c| {
                        let bytes = if c.id == 1 {
                            batch.temporal_pixels += w * h;
                            match temporal::encode(r, a, &pixels, budget) {
                                Ok(encoded) => result = encoded,
                                Err(e) => {
                                    error = Some(e);
                                    return None;
                                }
                            }
                            result.as_ref()?.len()
                        } else {
                            packet.len()
                        };
                        Some(Measurement {
                            bytes: bytes as u64,
                            max_error: 0,
                            delivery_us: 0,
                        })
                    },
                );
                if let Some(e) = error {
                    return Err(Error::Temporal(e));
                }
                if choice.is_some_and(|c| c.id == 1) {
                    packet = result.unwrap();
                    kind = Kind::Temporal;
                }
            }
            if packet.len() > available {
                return Ok(None);
            }
            batch.bytes += 4 + packet.len();
            batch.updates.push(Update {
                id: id as u32,
                sequence,
                kind,
                analysis,
                packet,
            });
            pending.push(Stream {
                selector,
                live,
                pixels: pixels.into_owned(),
                sequence,
            });
        }
        for (update, stream) in batch.updates.iter().zip(pending) {
            self.streams[update.id as usize] = stream;
        }
        Ok(Some(batch))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const ALL: Limits = Limits {
        bytes: usize::MAX,
        updates: usize::MAX,
        temporal_pixels: usize::MAX,
    };

    #[test]
    fn atomic_limits_and_partial_refresh() {
        assert!(Compiler::new(8192, 2, 1, 1, 1).is_err());
        let mut c = Compiler::new(3, 2, 2, 1, 1).unwrap();
        let mut f = [0; 24];
        assert_eq!(c.encode(&f, &[], ALL), Err(Error::Confirmations));
        assert_eq!(
            c.encode(&f[..23], &[None; 2], ALL),
            Err(Error::Live(LiveError::FrameLength))
        );
        let seed = c.encode(&f, &[None; 2], ALL).unwrap().unwrap();
        assert_eq!(seed.bytes, 114);
        let ack = [Some(1); 2];
        assert_eq!(
            c.encode(
                &f,
                &ack,
                Limits {
                    bytes: 0,
                    updates: 0,
                    ..ALL
                }
            )
            .unwrap()
            .unwrap()
            .skipped,
            2
        );
        f[0] = 255;
        f[23] = 255;
        for limits in [Limits { bytes: 97, ..ALL }, Limits { updates: 1, ..ALL }] {
            assert_eq!(c.encode(&f, &ack, limits), Ok(None));
        }
        let b = c
            .encode(&f, &ack, Limits { bytes: 98, ..ALL })
            .unwrap()
            .unwrap();
        assert_eq!(b.bytes, 98);
        assert!(b
            .updates
            .iter()
            .all(|u| u.sequence == 2 && u.kind == Kind::Replace));
        let b = c.encode(&f, &[Some(2), Some(1)], ALL).unwrap().unwrap();
        assert_eq!(b.skipped, 1);
        let u = &b.updates[0];
        assert_eq!((u.id, u.sequence, u.kind), (1, 3, Kind::Seed));
        assert_eq!(&u.packet[41..], &[0, 0, 0, 0, 0, 0, 0, 255]);
    }

    #[test]
    fn sparse_validation_atomicity_and_refresh() {
        let mut c = Compiler::new(3, 3, 2, 1, 1).unwrap();
        let mut full = Compiler::new(3, 3, 2, 1, 1).unwrap();
        let mut frame = [0; 36];
        let seed = [
            (3, vec![0; 4]),
            (1, vec![0; 8]),
            (0, vec![0; 16]),
            (2, vec![0; 8]),
        ];
        let none = [None; 4];
        assert_eq!(c.encode_sparse(&seed[..3], &none, ALL), Err(Error::Tiles));
        assert_eq!(
            c.encode_sparse(&seed, &none, ALL),
            full.encode(&frame, &none, ALL)
        );
        let ack = [Some(1); 4];
        assert_eq!(c.encode_sparse(&[], &[], ALL), Err(Error::Confirmations));
        for bad in [vec![(4, vec![0; 4])], vec![(3, vec![1; 4]); 2]] {
            assert_eq!(c.encode_sparse(&bad, &ack, ALL), Err(Error::Tiles));
        }
        assert_eq!(
            c.encode_sparse(&[(3, vec![0; 16])], &ack, ALL),
            Err(Error::Live(LiveError::FrameLength))
        );
        let changes = [(3, vec![2; 4]), (0, vec![1; 16])];
        for limits in [Limits { updates: 1, ..ALL }, Limits { bytes: 100, ..ALL }] {
            assert_eq!(c.encode_sparse(&changes, &ack, limits), Ok(None));
        }
        assert_eq!(
            c.encode_sparse(&[], &ack, ALL),
            full.encode(&frame, &ack, ALL)
        );
        frame[..8].fill(1);
        frame[12..20].fill(1);
        frame[32..].fill(2);
        assert_eq!(
            c.encode_sparse(&changes, &ack, ALL),
            full.encode(&frame, &ack, ALL)
        );
        let stale = [None, Some(1), Some(1), Some(1)];
        assert_eq!(
            c.encode_sparse(&[], &stale, ALL),
            full.encode(&frame, &stale, ALL)
        );
        let ack = [Some(3), Some(1), Some(1), Some(3)];
        assert_eq!(
            c.encode_sparse(&changes, &ack, ALL)
                .unwrap()
                .unwrap()
                .skipped,
            4
        );
    }

    #[test]
    fn sparse_benchmark() {
        use std::time::{Duration, Instant};
        let mut full = Compiler::new(1920, 1080, 128, 1, 1).unwrap();
        let mut sparse = Compiler::new(1920, 1080, 128, 1, 1).unwrap();
        let mut frame = vec![0; 1920 * 1080 * 4];
        let mut tiles = [(0, vec![0; 128 * 128 * 4])];
        let mut ack = vec![None; full.region_count()];
        for c in [&mut full, &mut sparse] {
            c.encode(&frame, &ack, ALL).unwrap().unwrap();
        }
        ack.fill(Some(1));
        let (mut dense_time, mut sparse_time) = (Duration::ZERO, Duration::ZERO);
        for i in 1..=32 {
            frame[0] = i;
            tiles[0].1[0] = i;
            let start = Instant::now();
            let expected = full.encode(&frame, &ack, ALL).unwrap().unwrap();
            dense_time += start.elapsed();
            let start = Instant::now();
            let actual = sparse.encode_sparse(&tiles, &ack, ALL).unwrap().unwrap();
            sparse_time += start.elapsed();
            assert_eq!(actual, expected);
            ack[0] = Some(actual.updates[0].sequence);
        }
        eprintln!("32 1080p frames, one changed 128x128 tile, excluding seed: full {dense_time:?}, sparse {sparse_time:?}");
    }

    const N: usize = 96;
    fn scene(t: usize) -> Vec<u8> {
        let mut f = Vec::new();
        for y in 0..N {
            for region in 0..4 {
                for x in 0..N {
                    let key = match region {
                        0 => (y + t * 4) * N + x,
                        1 => {
                            // Incrementally type a row of T glyphs.
                            let ink = x / 8 < t
                                && (8..18).contains(&y)
                                && (x % 8 == 3 || (y == 8 && x % 8 < 7));
                            f.extend(if ink { [0, 0, 0, 255] } else { [255; 4] });
                            continue;
                        }
                        2 => 123,
                        _ => (t * N + y) * N + x,
                    };
                    let mut v = (key as u32).wrapping_mul(0x9e3779b9);
                    v = (v ^ (v >> 16)).wrapping_mul(0x85ebca6b);
                    f.extend((v | 0xff000000).to_le_bytes());
                }
            }
        }
        f
    }

    fn extract(f: &[u8], id: usize) -> Vec<u8> {
        f.chunks_exact(N * 16)
            .flat_map(|row| row[id * N * 4..(id + 1) * N * 4].iter().copied())
            .collect()
    }

    #[test]
    fn mixed_benchmark() {
        let mut c = Compiler::new(4 * N as u32, N as u32, N as u32, 7, 9).unwrap();
        let mut sparse = Compiler::new(4 * N as u32, N as u32, N as u32, 7, 9).unwrap();
        let mut ack = [None; 4];
        let mut decoded = vec![Vec::new(); 4];
        let mut elapsed = std::time::Duration::ZERO;
        let mut total = 0;
        let mut residuals = 0;
        for t in 0..=12 {
            let frame = scene(t);
            let start = std::time::Instant::now();
            let b = c.encode(&frame, &ack, ALL).unwrap().unwrap();
            elapsed += start.elapsed();
            let tiles: Vec<_> = (0..4)
                .filter(|&id| t == 0 || id != 2)
                .map(|id| (id as u32, extract(&frame, id)))
                .collect();
            assert_eq!(sparse.encode_sparse(&tiles, &ack, ALL).unwrap().unwrap(), b);
            total += b.bytes;
            if t > 0 {
                assert_eq!(b.skipped, 1);
                assert_eq!(
                    b.updates.iter().map(|u| u.id).collect::<Vec<_>>(),
                    [0, 1, 3]
                );
                assert_eq!(b.updates[0].kind, Kind::Temporal);
                assert!(matches!(b.updates[1].kind, Kind::Residual | Kind::Temporal));
                residuals += usize::from(b.updates[1].kind == Kind::Residual);
                assert_eq!(b.updates[2].kind, Kind::Seed);
                assert!(b.updates[0].analysis.motion > 200);
                assert!(b.updates[2].analysis.texture > 200);
            }
            for u in b.updates {
                let id = u.id as usize;
                let p = &u.packet;
                match u.kind {
                    Kind::Temporal => {
                        let r = temporal::Reference {
                            epoch: 7,
                            revision: 9,
                            sequence: ack[id].unwrap(),
                            width: N as u16,
                            height: N as u16,
                            rgba: &decoded[id],
                        };
                        let a = temporal::Authority {
                            epoch: 7,
                            revision: 9,
                            allowed: true,
                            confirmed: ack[id],
                            next: u.sequence,
                        };
                        decoded[id] = temporal::decode(r, a, p).unwrap();
                    }
                    Kind::Seed | Kind::Replace => {
                        assert_eq!(&p[..4], b"OVO1");
                        let n = |off| u16::from_be_bytes([p[off], p[off + 1]]) as usize;
                        let (x, y, w, h) = (n(29), n(31), n(33), n(35));
                        decoded[id].resize(N * N * 4, 0);
                        for j in 0..h {
                            let i = ((y + j) * N + x) * 4;
                            decoded[id][i..i + w * 4]
                                .copy_from_slice(&p[41 + j * w * 4..41 + (j + 1) * w * 4]);
                        }
                    }
                    Kind::Residual => apply_residual(p, &mut decoded[id]),
                }
                ack[id] = Some(u.sequence);
            }
            for (id, pixels) in decoded.iter().enumerate() {
                assert_eq!(pixels, &extract(&frame, id));
            }
        }
        assert!(residuals > 0);
        eprintln!("13 mixed frames incl. seed: {total} bytes, {elapsed:?} encoding; 12 each scrolling temporal, noise seed, static skip; text: {residuals} residual, {} temporal",12-residuals);
        let mut frame = scene(12);
        frame[0] ^= 1;
        frame[(N - 1) * N * 16 + N * 4 - 1] ^= 1;
        let b = c
            .encode(
                &frame,
                &ack,
                Limits {
                    temporal_pixels: 0,
                    ..ALL
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(b.temporal_pixels, 0);
        let u = &b.updates[0];
        assert_eq!((u.id, u.kind, u.sequence), (0, Kind::Residual, 14));
        assert_eq!(&u.packet[13..21], &13u64.to_be_bytes());
        apply_residual(&u.packet, &mut decoded[0]);
        assert_eq!(decoded[0], extract(&frame, 0));
    }

    fn apply_residual(p: &[u8], pixels: &mut [u8]) {
        assert_eq!(&p[..5], b"OVO1\x02");
        assert_eq!(&p[41..45], b"OVD1");
        let n = |off| u16::from_be_bytes([p[off], p[off + 1]]) as usize;
        let (x, y, stride) = (n(29), n(31), n(33) * 4);
        let mut edits = p[53..p.len() - 8].iter().copied();
        let mut pos = 0;
        while let Some(mut byte) = edits.next() {
            let mut shift = 0;
            loop {
                pos += usize::from(byte & 127) << shift;
                if byte < 128 {
                    break;
                }
                shift += 7;
                byte = edits.next().unwrap();
            }
            let index = ((y + pos / stride) * N + x) * 4 + pos % stride;
            pixels[index] = pixels[index].wrapping_add(edits.next().unwrap());
            pos += 1;
        }
    }
}
