// SPDX-License-Identifier: AGPL-3.0-only
//! A local OzmaVideo producer and in-process presenter share the source pixels.
//! OVO1 operations select damage; no byte transport or second decode is needed.
use ozma_video::tiles::TiledEncoder;

const W: usize = 1280;
const H: usize = 720;
const TILE: usize = 128;
type Region = (usize, usize, usize, usize);

pub struct Video {
    encoder: TiledEncoder,
    rgba: Vec<u8>,
    pub bytes: usize,
    pub tiles: usize,
}

impl Video {
    pub fn new() -> Result<Self, String> {
        Ok(Self {
            encoder: TiledEncoder::new(W as u32, H as u32, TILE as u32, 1)
                .map_err(|e| format!("OzmaVideo: {e:?}"))?,
            rgba: vec![0; W * H * 4],
            bytes: 0,
            tiles: 0,
        })
    }

    pub fn update(&mut self, pixels: &[u32], damage: Region) -> Result<Option<Region>, String> {
        let (x, y, w, h) = if self.tiles == 0 {
            (0, 0, W, H)
        } else {
            damage
        };
        if pixels.len() != W * H || x.saturating_add(w) > W || y.saturating_add(h) > H {
            return Err("Unexpected OzmaVideo canvas size".into());
        }
        for row in y..y + h {
            let start = row * W + x;
            for (dst, src) in self.rgba[start * 4..(start + w) * 4]
                .chunks_exact_mut(4)
                .zip(&pixels[start..start + w])
            {
                dst.copy_from_slice(&src.rotate_left(8).to_be_bytes());
            }
        }
        let ops = self
            .encoder
            .local_update(&self.rgba, (x, y, w, h), 4 * 1024 * 1024)
            .map_err(|e| format!("OzmaVideo: {e:?}"))?
            .ok_or("OzmaVideo frame exceeded local budget")?;
        if ops.is_empty() {
            return Ok(None);
        }
        self.tiles = ops.len();
        self.bytes = ops.iter().map(|(_, packet)| packet.len() + 4).sum();
        let (mut left, mut top, mut right, mut bottom) = (W, H, 0, 0);
        for (id, packet) in ops {
            if packet.len() < 41 || &packet[..4] != b"OVO1" {
                return Err("Invalid local operation".into());
            }
            let field = |i| u16::from_be_bytes([packet[i], packet[i + 1]]) as usize;
            let x = id as usize % W.div_ceil(TILE) * TILE + field(29);
            let y = id as usize / W.div_ceil(TILE) * TILE + field(31);
            left = left.min(x);
            top = top.min(y);
            right = right.max(x + field(33));
            bottom = bottom.max(y + field(35));
        }
        left = left.max(x);
        top = top.max(y);
        right = right.min(x + w);
        bottom = bottom.min(y + h);
        if right > W || bottom > H || left >= right || top >= bottom {
            return Err("Invalid local damage".into());
        }
        Ok(Some((left, top, right - left, bottom - top)))
    }
}

#[test]
fn seed_reuse_and_sparse_corners() {
    let mut v = Video::new().unwrap();
    let mut pixels = vec![0xff123456; W * H];
    assert_eq!(v.update(&pixels, (0, 0, 1, 1)).unwrap(), Some((0, 0, W, H)));
    assert_eq!(&v.rgba[..4], &[0x12, 0x34, 0x56, 255]);
    assert_eq!(v.tiles, 60);
    assert_eq!(v.update(&pixels, (0, 0, W, H)).unwrap(), None);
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
