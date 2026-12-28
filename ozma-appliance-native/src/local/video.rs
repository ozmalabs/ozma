// SPDX-License-Identifier: AGPL-3.0-only
//! A local OzmaVideo producer and in-process presenter share the source pixels.
//! Retained tiles select damage without serializing OVO1 packets.
use ozma_video::tiles::LocalTiles;

const W: usize = 1280;
const H: usize = 720;
const TILE: usize = 128;
type Region = (usize, usize, usize, usize);

pub struct Video {
    encoder: LocalTiles,
    /// Equivalent OVO1 seed bytes (including tile IDs) for the last nonempty
    /// update. The in-process presenter sends no packets.
    pub bytes: usize,
    /// Changed tiles in the last nonempty update, retained across no-ops.
    pub tiles: usize,
}

impl Video {
    pub fn new() -> Result<Self, String> {
        Ok(Self {
            encoder: LocalTiles::new(W as u32, H as u32, TILE as u32)
                .map_err(|e| format!("OzmaVideo: {e:?}"))?,
            bytes: 0,
            tiles: 0,
        })
    }

    pub fn update(&mut self, pixels: &[u32], damage: Region) -> Result<Option<Region>, String> {
        let Some(batch) = self
            .encoder
            .update(pixels, damage)
            .map_err(|e| format!("OzmaVideo: {e:?}"))?
        else {
            return Ok(None);
        };
        self.tiles = batch.tiles;
        self.bytes = batch.seed_bytes;
        Ok(Some(batch.region))
    }
}

#[test]
fn seed_reuse_and_sparse_corners() {
    let mut v = Video::new().unwrap();
    let mut pixels = vec![0xff123456; W * H];
    assert_eq!(v.update(&pixels, (0, 0, 1, 1)).unwrap(), Some((0, 0, W, H)));
    assert_eq!(v.tiles, 60);
    assert_eq!(v.update(&pixels, (0, 0, W, H)).unwrap(), None);
    assert_eq!((v.tiles, v.bytes), (60, W * H * 4 + 60 * 45));
    pixels[W * H - 1] ^= 1;
    assert_eq!(
        v.update(&pixels, (W - 1, H - 1, 1, 1)).unwrap(),
        Some((W - 1, H - 1, 1, 1))
    );
    assert_eq!(v.bytes, 128 * 80 * 4 + 45);
    pixels[W * H - 1] ^= 1;
    pixels[3 * W + 5] ^= 1;
    assert_eq!(
        v.update(&pixels, (5, 3, W - 5, H - 3)).unwrap(),
        Some((5, 3, W - 5, H - 3))
    );
    assert_eq!(v.tiles, 2);
}
