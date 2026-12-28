// SPDX-License-Identifier: AGPL-3.0-only
//! Exact packed RGBA8 frames split into independent, row-major OVO1 streams.

use crate::live::{LiveEncoder, LiveError};

const ID_BYTES: usize = 4;
// Bound per-stream metadata and packet counts even for one-pixel tiles.
const MAX_TILES: usize = 65_536;

pub type TileOperations = Vec<(u32, Vec<u8>)>;

pub struct TiledEncoder {
    width: usize,
    height: usize,
    tile: usize,
    streams: Vec<LiveEncoder>,
}

impl TiledEncoder {
    /// Uses the live encoder's frame limits and at most 65,536 tiles.
    pub fn new(width: u32, height: u32, tile: u32, epoch: u64) -> Result<Self, LiveError> {
        LiveEncoder::new(width, height, epoch)?;
        if !(1..=8192).contains(&tile) {
            return Err(LiveError::Dimensions);
        }
        let (width, height, tile) = (width as usize, height as usize, tile as usize);
        let count = width.div_ceil(tile) * height.div_ceil(tile);
        if count > MAX_TILES {
            return Err(LiveError::Dimensions);
        }
        let mut streams = Vec::new();
        streams
            .try_reserve_exact(count)
            .map_err(|_| LiveError::Allocation)?;
        for (_, _, w, h) in regions(width, height, tile) {
            streams.push(LiveEncoder::new(w as u32, h as u32, epoch)?);
        }
        Ok(Self {
            width,
            height,
            tile,
            streams,
        })
    }

    /// `None` rejects the entire frame. An empty batch means no changes.
    /// Budget includes four bytes per tile ID. Force all seeds after loss.
    pub fn encode(
        &mut self,
        rgba: &[u8],
        force: bool,
        budget: usize,
    ) -> Result<Option<TileOperations>, LiveError> {
        self.batch(rgba, force, budget, None)
    }

    /// In-process display: seed changed tiles instead of optimizing wire size.
    /// Caller supplies complete canvas damage since the last accepted batch.
    pub fn local_update(
        &mut self,
        rgba: &[u8],
        damage: (usize, usize, usize, usize),
        budget: usize,
    ) -> Result<Option<TileOperations>, LiveError> {
        let (x, y, w, h) = damage;
        if w == 0 || h == 0 || x.saturating_add(w) > self.width || y.saturating_add(h) > self.height
        {
            return Err(LiveError::Dimensions);
        }
        self.batch(rgba, false, budget, Some(damage))
    }

    fn batch(
        &mut self,
        rgba: &[u8],
        force: bool,
        budget: usize,
        damage: Option<(usize, usize, usize, usize)>,
    ) -> Result<Option<TileOperations>, LiveError> {
        let stride = self.width * 4;
        if rgba.len() != stride * self.height {
            return Err(LiveError::FrameLength);
        }
        let mut packed = Vec::new();
        packed
            .try_reserve_exact(self.width.min(self.tile) * self.height.min(self.tile) * 4)
            .map_err(|_| LiveError::Allocation)?;
        let mut pending = Vec::new();
        let mut ops = Vec::new();
        let mut remaining = budget;
        for (id, (x, y, w, h)) in regions(self.width, self.height, self.tile).enumerate() {
            if let Some((dx, dy, dw, dh)) = damage {
                if x >= dx + dw || y >= dy + dh || x + w <= dx || y + h <= dy {
                    continue;
                }
            }
            packed.clear();
            for row in rgba[y * stride..(y + h) * stride].chunks_exact(stride) {
                packed.extend_from_slice(&row[x * 4..(x + w) * 4]);
            }
            if !force && self.streams[id].unchanged(&packed) {
                continue;
            }
            let mut trial = self.streams[id].clone();
            let available = remaining.saturating_sub(ID_BYTES);
            let Some(packet) = trial.schedule(&packed, force || damage.is_some(), available)?
            else {
                return Ok(None);
            };
            remaining -= ID_BYTES + packet.len();
            pending.try_reserve(1).map_err(|_| LiveError::Allocation)?;
            ops.try_reserve(1).map_err(|_| LiveError::Allocation)?;
            pending.push(trial);
            ops.push((id as u32, packet));
        }
        for ((id, _), trial) in ops.iter().zip(pending) {
            self.streams[*id as usize] = trial;
        }
        Ok(Some(ops))
    }
}

fn regions(
    width: usize,
    height: usize,
    tile: usize,
) -> impl Iterator<Item = (usize, usize, usize, usize)> {
    (0..height).step_by(tile).flat_map(move |y| {
        (0..width)
            .step_by(tile)
            .map(move |x| (x, y, tile.min(width - x), tile.min(height - y)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_batch_is_atomic_and_skips_unchanged_tiles() {
        let mut e = TiledEncoder::new(3, 1, 2, 1).unwrap();
        let full = (0, 0, 3, 1);
        let mut pixels = [0; 12];
        assert!(e.local_update(&pixels, full, 101).unwrap().is_none());
        let ops = e.local_update(&pixels, full, 102).unwrap().unwrap();
        assert_eq!(ops.len(), 2);
        pixels[8] = 7;
        let ops = e.local_update(&pixels, full, 49).unwrap().unwrap();
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].0, 1);
        assert_eq!(&ops[0].1[41..], &pixels[8..]);
        assert!(e.encode(&pixels, false, 0).unwrap().unwrap().is_empty());
    }

    #[test]
    fn packs_partial_edges_and_forces_every_seed() {
        let mut encoder = TiledEncoder::new(3, 3, 2, 7).unwrap();
        let frame: Vec<u8> = (0..36).collect();
        let cost = 4 * 45 + frame.len();
        assert_eq!(encoder.encode(&frame, false, cost - 1), Ok(None));
        let seeds = encoder.encode(&frame, false, cost).unwrap().unwrap();
        assert_eq!(seeds.len(), 4);
        for (i, (id, packet)) in seeds.iter().enumerate() {
            assert_eq!(*id, i as u32);
            assert_eq!(&packet[..5], b"OVO1\0");
            assert_eq!(&packet[5..13], &7u64.to_be_bytes());
            assert_eq!(&packet[21..29], &1u64.to_be_bytes());
            assert_eq!(
                &packet[33..37],
                &[0, 2 - *id as u8 % 2, 0, 2 - *id as u8 / 2]
            );
        }
        assert_eq!(&seeds[0].1[41..], [&frame[..8], &frame[12..20]].concat());
        assert_eq!(&seeds[1].1[41..], [&frame[8..12], &frame[20..24]].concat());
        assert_eq!(&seeds[2].1[41..], &frame[24..32]);
        assert_eq!(&seeds[3].1[41..], &frame[32..]);
        assert_eq!(encoder.encode(&frame, false, 0), Ok(Some(vec![])));
        let refresh = encoder.encode(&frame, true, cost).unwrap().unwrap();
        assert_eq!(refresh.len(), 4);
        assert!(refresh.iter().all(|(_, p)| p[4] == 0 && p[28] == 2));
    }

    #[test]
    fn late_rejection_and_omissions_preserve_independent_streams() {
        let mut encoder = TiledEncoder::new(6, 2, 2, 1).unwrap();
        let mut frame = [0; 48];
        encoder.encode(&frame, false, usize::MAX).unwrap().unwrap();
        frame[0] = 1;
        frame[47] = 2;
        assert_eq!(encoder.encode(&frame, false, 97), Ok(None));
        let ops = encoder.encode(&frame, false, 98).unwrap().unwrap();
        assert_eq!(ops.iter().map(|op| op.0).collect::<Vec<_>>(), [0, 2]);
        for (_, p) in ops {
            assert_eq!((p[4], p[20], p[28]), (1, 1, 2));
        }
        frame[8] = 3;
        let ops = encoder.encode(&frame, false, 49).unwrap().unwrap();
        assert_eq!(ops.len(), 1);
        assert_eq!((ops[0].0, ops[0].1[28]), (1, 2));
    }

    #[test]
    fn rejects_invalid_dimensions_and_frame_lengths() {
        for (w, h, t) in [(0, 1, 1), (1, 1, 0), (8192, 2049, 256), (257, 256, 1)] {
            assert!(matches!(
                TiledEncoder::new(w, h, t, 0),
                Err(LiveError::Dimensions)
            ));
        }
        let mut encoder = TiledEncoder::new(1, 1, 32, 0).unwrap();
        assert_eq!(encoder.encode(&[], false, 0), Err(LiveError::FrameLength));
    }
}
