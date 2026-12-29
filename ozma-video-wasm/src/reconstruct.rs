// SPDX-License-Identifier: AGPL-3.0-only
//! One packed, row-major RGBA8 reference per publication epoch.
use wasm_bindgen::prelude::*;

const MAX_SIDE: u32 = 8192;
const MAX_BYTES: usize = 64 * 1024 * 1024;

#[wasm_bindgen]
pub struct Reconstruction {
    width: u32,
    height: u32,
    sequence: Option<u64>,
    pixels: Vec<u8>,
}

#[wasm_bindgen]
impl Reconstruction {
    #[wasm_bindgen(constructor)]
    pub fn new(width: u32, height: u32) -> Result<Reconstruction, String> {
        if !(1..=MAX_SIDE).contains(&width)
            || !(1..=MAX_SIDE).contains(&height)
            || (width * height * 4) as usize > MAX_BYTES
        {
            return Err("invalid RGBA8 dimensions".into());
        }
        Ok(Self {
            width,
            height,
            sequence: None,
            pixels: Vec::new(),
        })
    }

    /// A complete refresh may skip lost sequences, but cannot roll back.
    pub fn seed(&mut self, sequence: u64, rgba: &[u8]) -> Result<(), String> {
        if self.sequence.is_some_and(|s| sequence <= s) {
            return Err("stale reference".into());
        }
        if rgba.len() != (self.width * self.height * 4) as usize {
            return Err("invalid reference length".into());
        }
        if self.pixels.is_empty() {
            self.pixels
                .try_reserve_exact(rgba.len())
                .map_err(|_| "reference allocation failed")?;
            self.pixels.extend_from_slice(rgba);
        } else {
            self.pixels.copy_from_slice(rgba);
        }
        self.sequence = Some(sequence);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn replace(
        &mut self,
        base: u64,
        next: u64,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<(), String> {
        let region = self.region(base, next, [x, y, width, height])?;
        if rgba.len() != region.len {
            return Err("invalid replacement length".into());
        }
        for (row, src) in rgba.chunks_exact(region.row).enumerate() {
            let start = region.offset(row * region.row);
            self.pixels[start..start + region.row].copy_from_slice(src);
        }
        self.sequence = Some(next);
        Ok(())
    }

    /// OVD1 offsets and base checksum cover only the tightly packed region.
    /// An empty sidecar explicitly advances an unchanged reference.
    #[allow(clippy::too_many_arguments)]
    pub fn residual(
        &mut self,
        base: u64,
        next: u64,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        packet: &[u8],
    ) -> Result<(), String> {
        let region = self.region(base, next, [x, y, width, height])?;
        if !packet.is_empty() {
            // The encoder emits at most two bytes per sample plus framing.
            if !(22..=20 + 2 * region.len).contains(&packet.len()) || &packet[..4] != b"OVD1" {
                return Err("invalid OVD1 header or size".into());
            }
            let (body, check) = packet.split_at(packet.len() - 8);
            if check != tag(body.iter().copied()) {
                return Err("invalid OVD1 checksum".into());
            }
            let rows = self.pixels[region.start..]
                .chunks(region.stride)
                .take(height as usize);
            if body[4..12] != tag(rows.flat_map(|r| r[..region.row].iter().copied())) {
                return Err("OVD1 reference mismatch".into());
            }
            // Validate before writing. Replay the immutable stream to avoid a scratch frame.
            let edits = &body[12..];
            visit(edits, region.len, |_, _| {})?;
            visit(edits, region.len, |index, delta| {
                let byte = &mut self.pixels[region.offset(index)];
                *byte = byte.wrapping_add(delta);
            })?;
        }
        self.sequence = Some(next);
        Ok(())
    }

    /// Returns an independent snapshot, empty until seeded.
    pub fn pixels(&self) -> Vec<u8> {
        self.pixels.clone()
    }
}

struct Region {
    start: usize,
    stride: usize,
    row: usize,
    len: usize,
}

impl Region {
    fn offset(&self, index: usize) -> usize {
        self.start + (index / self.row) * self.stride + index % self.row
    }
}

impl Reconstruction {
    fn region(&self, base: u64, next: u64, [x, y, w, h]: [u32; 4]) -> Result<Region, String> {
        if self.sequence != Some(base) || base.checked_add(1) != Some(next) {
            return Err("missing or out-of-order reference".into());
        }
        if w == 0
            || h == 0
            || x >= self.width
            || y >= self.height
            || w > self.width - x
            || h > self.height - y
        {
            return Err("invalid correction rectangle".into());
        }
        Ok(Region {
            start: ((y * self.width + x) * 4) as usize,
            stride: self.width as usize * 4,
            row: w as usize * 4,
            len: (w * h * 4) as usize,
        })
    }
}

// Wire-compatible with internal/integration/ozmavideo-delta/src/bin/sparse.rs.
// FNV-1a detects accidental mismatches only; transport must authenticate packets.
fn tag(bytes: impl Iterator<Item = u8>) -> [u8; 8] {
    bytes
        .fold(0xcbf29ce484222325u64, |hash, b| {
            (hash ^ u64::from(b)).wrapping_mul(0x100000001b3)
        })
        .to_le_bytes()
}

fn visit(edits: &[u8], len: usize, mut apply: impl FnMut(usize, u8)) -> Result<(), String> {
    let mut bytes = edits.iter().copied();
    let mut next = 0usize;
    while let Some(mut byte) = bytes.next() {
        let mut gap = 0u32;
        for shift in (0..=28).step_by(7) {
            if shift == 28 && byte > 15 {
                return Err("OVD1 gap overflow".into());
            }
            gap |= u32::from(byte & 127) << shift;
            if byte < 128 {
                break;
            }
            byte = bytes.next().ok_or("truncated OVD1 gap")?;
        }
        if gap as usize >= len - next {
            return Err("OVD1 offset outside region".into());
        }
        next += gap as usize;
        apply(next, bytes.next().ok_or("missing OVD1 delta")?);
        next += 1;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_and_sequence_fences() {
        for (w, h) in [(0, 1), (1, 0), (u32::MAX, 1), (8192, 2049)] {
            assert!(Reconstruction::new(w, h).is_err());
        }
        let mut r = Reconstruction::new(3, 2).unwrap();
        assert!(r.pixels().is_empty());
        assert!(r.replace(0, 1, 0, 0, 1, 1, &[1; 4]).is_err());
        assert!(r.seed(0, &[0; 23]).is_err());
        r.seed(0, &[0; 24]).unwrap();
        for (x, y, w, h) in [
            (0, 0, 0, 1),
            (2, 1, 2, 1),
            (0, 1, 1, 2),
            (u32::MAX, 0, 1, 1),
            (1, 0, u32::MAX, 1),
        ] {
            assert!(r.replace(0, 1, x, y, w, h, &[1; 4]).is_err());
        }
        assert!(r.replace(0, 1, 0, 0, 1, 1, &[1; 5]).is_err());
        assert!(r.replace(0, 2, 0, 0, 1, 1, &[1; 4]).is_err());
        r.replace(0, 1, 2, 0, 1, 2, &[1, 2, 3, 4, 5, 6, 7, 8])
            .unwrap();
        assert!(r.replace(0, 1, 0, 0, 1, 1, &[2; 4]).is_err());
        assert!(r.seed(1, &[9; 24]).is_err());
        assert_eq!(
            r.pixels(),
            [[0; 8].as_slice(), &[1, 2, 3, 4], &[0; 8], &[5, 6, 7, 8]].concat()
        );
        r.seed(u64::MAX, &[7; 24]).unwrap();
        assert!(r.residual(u64::MAX, 0, 0, 0, 1, 1, &[]).is_err());
        assert_eq!(r.pixels(), [7; 24]);
    }

    #[test]
    fn ovd1_fixture_and_empty_sidecar() {
        let packet = [
            79, 86, 68, 49, 119, 193, 191, 145, 100, 219, 82, 105, 0, 2, 1, 255, 97, 56, 16, 195,
            192, 182, 98, 8,
        ];
        let mut r = Reconstruction::new(1, 1).unwrap();
        r.seed(3, &[255, 0, 12, 255]).unwrap();
        r.residual(3, 4, 0, 0, 1, 1, &packet).unwrap();
        assert!(r.residual(4, 5, 0, 0, 1, 1, &packet).is_err());
        r.residual(4, 5, 0, 0, 1, 1, &[]).unwrap();
        assert_eq!(r.pixels(), [1, 0, 11, 255]);
        assert_eq!(r.sequence, Some(5));
    }

    #[test]
    fn malformed_edits_are_atomic_and_gaps_skip_row_padding() {
        let mut r = Reconstruction::new(34, 2).unwrap();
        r.seed(0, &[0; 272]).unwrap();
        let packet = |edits: &[u8]| {
            let mut p = b"OVD1".to_vec();
            p.extend(tag([0; 256].into_iter()));
            p.extend_from_slice(edits);
            p.extend(tag(p.iter().copied()));
            p
        };
        let mut bad = packet(&[0, 1]);
        bad[13] ^= 1;
        for p in [
            bad,
            packet(&[0, 1, 0]),
            packet(&[0, 1, 128]),
            packet(&[0, 1, 255, 1, 2]),
            packet(&[128, 128, 128, 128, 16, 1]),
        ] {
            assert!(r.residual(0, 1, 2, 0, 32, 2, &p).is_err());
            assert_eq!(r.pixels(), [0; 272]);
        }
        r.residual(0, 1, 2, 0, 32, 2, &packet(&[128, 1, 9, 126, 7]))
            .unwrap();
        let mut expected = [0; 272];
        expected[144] = 9;
        expected[271] = 7;
        assert_eq!(r.pixels(), expected);
    }
}
