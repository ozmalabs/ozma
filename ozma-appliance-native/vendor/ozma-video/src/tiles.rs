// SPDX-License-Identifier: AGPL-3.0-only
//! Row-major OVO1 streams and retained damage for shared local canvases.

use crate::live::{LiveEncoder, LiveError};

const ID_BYTES: usize = 4;
// Bound per-stream metadata and packet counts even for one-pixel tiles.
const MAX_TILES: usize = 65_536;
// Bound the number of texture uploads even for checkerboard damage.
const MAX_REGIONS: usize = 16;
type Region = (usize, usize, usize, usize);

pub type TileOperations = Vec<(u32, Vec<u8>)>;

fn tile_count(width: u32, height: u32, tile: u32) -> Result<usize, LiveError> {
    LiveEncoder::new(width, height, 0)?;
    if !(1..=8192).contains(&tile) {
        return Err(LiveError::Dimensions);
    }
    let count = (width.div_ceil(tile) * height.div_ceil(tile)) as usize;
    if count > MAX_TILES {
        return Err(LiveError::Dimensions);
    }
    Ok(count)
}

/// In-process counterpart of `TiledEncoder::local_update`. The presenter reads
/// the caller's pixels directly. Tile references share one canvas allocation
/// in native pixel order; no wire sequence or packet buffers are required.
pub struct LocalTiles {
    width: usize,
    height: usize,
    tile: usize,
    reference: Vec<u32>,
    // One tile row of scratch bounds (left, top, right, bottom).
    columns: Vec<Option<Region>>,
    regions: [Region; MAX_REGIONS],
    count: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub struct LocalDamage {
    /// Bounds of changed tiles clipped to the supplied damage (x, y, w, h).
    pub region: (usize, usize, usize, usize),
    pub tiles: usize,
    /// Equivalent full OVO1 seeds including tile IDs. No bytes are sent.
    pub seed_bytes: usize,
}

impl LocalTiles {
    pub fn new(width: u32, height: u32, tile: u32) -> Result<Self, LiveError> {
        tile_count(width, height, tile)?;
        let mut reference = Vec::new();
        reference
            .try_reserve_exact((width * height) as usize)
            .map_err(|_| LiveError::Allocation)?;
        let mut columns = Vec::new();
        columns
            .try_reserve_exact(width.div_ceil(tile) as usize)
            .map_err(|_| LiveError::Allocation)?;
        columns.resize(width.div_ceil(tile) as usize, None);
        Ok(Self {
            width: width as usize,
            height: height as usize,
            tile: tile as usize,
            reference,
            columns,
            regions: [(0, 0, 0, 0); MAX_REGIONS],
            count: 0,
        })
    }

    /// Disjoint (x, y, width, height) uploads for the last update. Empty on
    /// no change or error. Fragmented frames fall back to the legacy bounds.
    pub fn regions(&self) -> &[(usize, usize, usize, usize)] {
        &self.regions[..self.count]
    }

    fn push_run(&mut self, (x, y, w, h): Region) {
        if self.count > MAX_REGIONS {
            return;
        }
        for rect in &mut self.regions[..self.count] {
            if rect.0 == x && rect.2 == w && rect.1 + rect.3 == y {
                rect.3 += h;
                return;
            }
        }
        if self.count < MAX_REGIONS {
            self.regions[self.count] = (x, y, w, h);
        }
        // MAX_REGIONS + 1 signals overflow until the final bounds are known.
        self.count += 1;
    }

    /// Seed the whole first frame. Subsequently only pixels inside the supplied
    /// rectangle are compared and retained, even for partially covered tiles.
    pub fn update(
        &mut self,
        pixels: &[u32],
        damage: (usize, usize, usize, usize),
    ) -> Result<Option<LocalDamage>, LiveError> {
        self.count = 0;
        let (width, height, tile) = (self.width, self.height, self.tile);
        if pixels.len() != width * height {
            return Err(LiveError::FrameLength);
        }
        let overhead = ID_BYTES + crate::live::HEADER;
        if self.reference.is_empty() {
            self.reference.extend_from_slice(pixels);
            self.push_run((0, 0, width, height));
            let tiles = width.div_ceil(tile) * height.div_ceil(tile);
            return Ok(Some(LocalDamage {
                region: (0, 0, width, height),
                tiles,
                seed_bytes: tiles * overhead + pixels.len() * 4,
            }));
        }
        let (x, y, w, h) = damage;
        let (end_x, end_y) = (x.saturating_add(w), y.saturating_add(h));
        if w == 0 || h == 0 || end_x > width || end_y > height {
            return Err(LiveError::Dimensions);
        }
        let (mut left, mut top, mut right, mut bottom) = (width, height, 0, 0);
        let (mut tiles, mut seed_bytes) = (0, 0);
        let cols = x / tile..end_x.div_ceil(tile);
        for ty in (y / tile * tile..end_y).step_by(tile) {
            let tile_bottom = (ty + tile).min(height);
            let (y0, y1) = (ty.max(y), tile_bottom.min(end_y));
            // A single damage hint requires checking every declared pixel.
            // Compare contiguous rows first to skip gaps between distant cards.
            for row in y0..y1 {
                let base = row * width;
                let span = base + x..base + end_x;
                if pixels[span.clone()] == self.reference[span] {
                    continue;
                }
                for col in cols.clone() {
                    let start = x.max(col * tile);
                    let end = end_x.min((col + 1) * tile);
                    let span = base + start..base + end;
                    let src = &pixels[span.clone()];
                    let dst = &mut self.reference[span];
                    if src == dst {
                        continue;
                    }
                    let mut pairs = src.iter().zip(dst.iter());
                    let first = pairs.position(|(a, b)| a != b).unwrap();
                    let last = pairs
                        .rposition(|(a, b)| a != b)
                        .map_or(first, |i| first + 1 + i);
                    dst[first..=last].copy_from_slice(&src[first..=last]);
                    let (l, _, r, b) = self.columns[col].get_or_insert((end, row, start, row));
                    *l = (*l).min(start + first);
                    *r = (*r).max(start + last + 1);
                    *b = row + 1;
                }
            }
            // Join touching tiles horizontally before extending matching runs
            // vertically. Keep the original clipped tile bounds for accounting.
            let mut run: Option<Region> = None;
            for col in cols.clone() {
                let Some((l, t, r, b)) = self.columns[col].take() else {
                    continue;
                };
                let tx = col * tile;
                let tile_right = (tx + tile).min(width);
                tiles += 1;
                seed_bytes += overhead + (tile_right - tx) * (tile_bottom - ty) * 4;
                left = left.min(tx.max(x));
                top = top.min(y0);
                right = right.max(tile_right.min(end_x));
                bottom = bottom.max(y1);
                if let Some((rx, ry, rw, rh)) = run {
                    if rx + rw == l && ry == t && ry + rh == b {
                        run = Some((rx, ry, r - rx, rh));
                        continue;
                    }
                    self.push_run((rx, ry, rw, rh));
                }
                run = Some((l, t, r - l, b - t));
            }
            if let Some(rect) = run {
                self.push_run(rect);
            }
        }
        if self.count > MAX_REGIONS {
            self.count = 1;
            self.regions[0] = (left, top, right - left, bottom - top);
        }
        Ok((tiles != 0).then(|| LocalDamage {
            region: (left, top, right - left, bottom - top),
            tiles,
            seed_bytes,
        }))
    }
}

pub struct TiledEncoder {
    width: usize,
    height: usize,
    tile: usize,
    streams: Vec<LiveEncoder>,
}

impl TiledEncoder {
    /// Uses the live encoder's frame limits and at most 65,536 tiles.
    pub fn new(width: u32, height: u32, tile: u32, epoch: u64) -> Result<Self, LiveError> {
        let count = tile_count(width, height, tile)?;
        let (width, height, tile) = (width as usize, height as usize, tile as usize);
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
    fn local_clips_within_tiles_and_retains_only_declared_pixels() {
        let mut local = LocalTiles::new(5, 3, 3).unwrap();
        let mut pixels = [0; 15];
        let one = (4, 2, 1, 1);
        assert_eq!(
            local.update(&pixels, one).unwrap().unwrap().region,
            (0, 0, 5, 3)
        );
        pixels[14] = 1;
        pixels[8] = 2;
        assert_eq!(
            local.update(&pixels[..14], one),
            Err(LiveError::FrameLength)
        );
        for bad in [(1, 1, usize::MAX, 1), (0, 0, 0, 1), (4, 2, 1, 2)] {
            assert_eq!(local.update(&pixels, bad), Err(LiveError::Dimensions));
        }
        assert_eq!(
            local.update(&pixels, one).unwrap(),
            Some(LocalDamage {
                region: one,
                tiles: 1,
                seed_bytes: 45 + 2 * 3 * 4,
            })
        );
        assert_eq!(local.update(&pixels, one).unwrap(), None);
        assert_eq!(
            local.update(&pixels, (2, 1, 3, 2)).unwrap().unwrap().region,
            (3, 1, 2, 2)
        );
        assert_eq!(local.update(&pixels, (0, 0, 5, 3)).unwrap(), None);
    }

    #[test]
    fn fragmented_damage_falls_back_then_recovers() {
        let mut local = LocalTiles::new(32, 32, 1).unwrap();
        let mut pixels = [0; 32 * 32];
        let full = (0, 0, 32, 32);
        local.update(&pixels, full).unwrap();
        for (i, pixel) in pixels.iter_mut().enumerate() {
            *pixel = ((i + i / 32) % 2) as u32;
        }
        let batch = local.update(&pixels, full).unwrap().unwrap();
        assert_eq!(batch.tiles, 512);
        assert_eq!(local.regions(), &[full]);
        pixels[40] ^= 1;
        local.update(&pixels, full).unwrap().unwrap();
        assert_eq!(local.regions(), &[(8, 1, 1, 1)]);
    }

    #[test]
    fn randomized_local_damage_matches_packet_batches() {
        let mut state = 42u32;
        let mut pick = |limit: usize| {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            (state >> 8) as usize % limit
        };
        for (width, height, tile) in [(17, 9, 4), (5, 6, 1), (7, 3, 10)] {
            let mut local = LocalTiles::new(width, height, tile).unwrap();
            let mut wire = TiledEncoder::new(width, height, tile, 1).unwrap();
            let (width, height, tile) = (width as usize, height as usize, tile as usize);
            let mut pixels = vec![0u32; width * height];
            let mut texture = pixels.clone();
            for i in 0..500 {
                let (x, y) = if i == 0 {
                    (0, 0)
                } else {
                    (pick(width), pick(height))
                };
                let (w, h) = if i == 0 {
                    (width, height)
                } else {
                    (1 + pick(width - x), 1 + pick(height - y))
                };
                for _ in 0..pick(6) {
                    pixels[(y + pick(h)) * width + x + pick(w)] ^= 1 << pick(32);
                }
                let rgba: Vec<_> = pixels
                    .iter()
                    .flat_map(|p| p.rotate_left(8).to_be_bytes())
                    .collect();
                let damage = (x, y, w, h);
                let ops = wire
                    .local_update(&rgba, damage, usize::MAX)
                    .unwrap()
                    .unwrap();
                let actual = local.update(&pixels, damage).unwrap();
                assert!(local.regions().len() <= MAX_REGIONS);
                assert_eq!(local.regions().is_empty(), actual.is_none());
                let mut covered = vec![false; pixels.len()];
                for &(u, v, rw, rh) in local.regions() {
                    assert!(rw > 0 && rh > 0 && u >= x && v >= y);
                    assert!(u + rw <= x + w && v + rh <= y + h);
                    for row in v..v + rh {
                        for i in row * width + u..row * width + u + rw {
                            assert!(!covered[i]);
                            covered[i] = true;
                            texture[i] = pixels[i];
                        }
                    }
                }
                assert_eq!(texture, pixels);
                if ops.is_empty() {
                    assert_eq!(actual, None);
                    continue;
                }
                let (mut l, mut t, mut r, mut b) = (width, height, 0, 0);
                for (id, packet) in &ops {
                    let tx = *id as usize % width.div_ceil(tile) * tile;
                    let ty = *id as usize / width.div_ceil(tile) * tile;
                    let field = |n: usize| u16::from_be_bytes([packet[n], packet[n + 1]]) as usize;
                    l = l.min(tx).max(x);
                    t = t.min(ty).max(y);
                    r = r.max(tx + field(33)).min(x + w);
                    b = b.max(ty + field(35)).min(y + h);
                }
                assert_eq!(
                    actual,
                    Some(LocalDamage {
                        region: (l, t, r - l, b - t),
                        tiles: ops.len(),
                        seed_bytes: ops.iter().map(|(_, p)| p.len() + 4).sum(),
                    })
                );
            }
        }
    }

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
