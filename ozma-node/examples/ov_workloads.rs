// SPDX-License-Identifier: AGPL-3.0-only
//! Offline fixtures and native timings for ozma-video/interop/workloads.
use ozma_video::{
    temporal::{self, Authority, Reference},
    tiles::TiledEncoder,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Read},
    path::Path,
    time::Instant,
};

const W: usize = 1920;
const H: usize = 1080;
const SIZE: usize = W * H * 4;
const TILE: usize = 128;

fn frame(scene: &str, t: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(SIZE);
    for y in 0..H {
        for x in 0..W {
            let rgb = match scene {
                "desktop" => {
                    let dx = x.wrapping_sub(205 + t * 23);
                    let dy = y.wrapping_sub(270 + t * 9);
                    if dy < 32 && dx <= dy / 2 {
                        [244, 98, 40]
                    } else if x < 320 || y < 64 {
                        [29, 41, 65]
                    } else if y % 28 < 13 && x % 10 < 7 && x < 700 + y / 28 * 137 % 1100 {
                        [54, 70, 80]
                    } else {
                        [245, 248, 250]
                    }
                }
                "conference" => {
                    let k = x / 960 + 2 * (y / 540);
                    let u = x % 960;
                    let v = y % 540;
                    let dx = u.abs_diff(420 + k * 30 + (k + 1) * t);
                    let dy = v.abs_diff(212);
                    if u < 5 || v < 5 {
                        [22, 26, 30]
                    } else if dx * dx * 2 + dy * dy < 23500 {
                        if (dx.abs_diff(40) < 10 && v.abs_diff(190) < 6)
                            || (dx < 33 && v.abs_diff(279) < 3 + (t + k) % 6)
                        {
                            [50, 33, 28]
                        } else {
                            [226 - dx / 4, 162 - dy / 6, 110 + k * 10]
                        }
                    } else if dx * dx + (540 - v).pow(2) < 47000 {
                        [45 + k * 30, 85, 164]
                    } else {
                        [75 + u / 12, 96 + v / 8, 122 + k * 20]
                    }
                }
                "broadcast" => {
                    let u = x + 11 * t;
                    if y > 948 && (x + 7 * t) % 140 < 105 {
                        [210, 51, 44]
                    } else if u.abs_diff(660 + 37 * t).pow(2) + y.abs_diff(480 + 14 * t).pow(2)
                        < 3600
                    {
                        [245, 235, 215]
                    } else if u % 460 < 6 || y % 330 < 6 {
                        [221, 232, 219]
                    } else {
                        let grain = ((u * 73) ^ (y * 103) ^ (u * y)) % 24;
                        [25 + grain, 103 + grain + (u / 100 % 2) * 24, 55 + grain]
                    }
                }
                _ => unreachable!(),
            };
            out.extend([rgb[0] as u8, rgb[1] as u8, rgb[2] as u8, 255]);
        }
    }
    out
}

fn tag(bytes: &[u8]) -> [u8; 8] {
    bytes
        .iter()
        .fold(0xcbf29ce484222325u64, |h, b| {
            (h ^ u64::from(*b)).wrapping_mul(0x100000001b3)
        })
        .to_le_bytes()
}

// Trusted local OVO1 output only. Apply each packed region to a persistent canvas.
fn apply(id: usize, p: &[u8], canvas: &mut [u8], seq: &mut u64) {
    assert_eq!(&p[..4], b"OVO1");
    let base = u64::from_be_bytes(p[13..21].try_into().unwrap());
    assert_eq!(base, if p[4] == 0 { 0 } else { *seq });
    *seq += 1;
    assert_eq!(u64::from_be_bytes(p[21..29].try_into().unwrap()), *seq);
    let [x, y, w, h] = [29, 31, 33, 35].map(|i| u16::from_be_bytes([p[i], p[i + 1]]) as usize);
    let cols = W.div_ceil(TILE);
    let start = ((id / cols * TILE + y) * W + id % cols * TILE + x) * 4;
    let row = |i| start + i * W * 4;
    let data = &p[41..];
    assert_eq!(
        data.len(),
        u32::from_be_bytes(p[37..41].try_into().unwrap()) as usize
    );
    match p[4] {
        0 | 1 => {
            assert_eq!(data.len(), w * h * 4);
            for (i, s) in data.chunks_exact(w * 4).enumerate() {
                canvas[row(i)..row(i) + s.len()].copy_from_slice(s);
            }
        }
        2 if data.is_empty() => (),
        2 => {
            let (body, sum) = data.split_at(data.len() - 8);
            assert_eq!(&body[..4], b"OVD1");
            assert_eq!(tag(body), sum);
            let mut region = Vec::with_capacity(w * h * 4);
            for i in 0..h {
                region.extend_from_slice(&canvas[row(i)..row(i) + w * 4]);
            }
            assert_eq!(tag(&region), body[4..12]);
            let mut edits = body[12..].iter().copied();
            let mut pos = 0;
            while edits.len() > 0 {
                for shift in (0..usize::BITS).step_by(7) {
                    let byte = edits.next().unwrap();
                    pos += usize::from(byte & 127) << shift;
                    if byte < 128 {
                        break;
                    }
                }
                region[pos] = region[pos].wrapping_add(edits.next().unwrap());
                pos += 1;
            }
            for (i, s) in region.chunks_exact(w * 4).enumerate() {
                canvas[row(i)..row(i) + s.len()].copy_from_slice(s);
            }
        }
        _ => unreachable!(),
    }
}

fn quality(a: &[u8], b: &[u8]) {
    let mut wrong = 0;
    let mut sum = 0u64;
    let mut squared = 0u64;
    let mut max = 0;
    for (a, b) in a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0) {
        assert_eq!(a[3], b[3]);
        wrong += usize::from(a != b);
        for i in 0..3 {
            let d = u64::from(a[i].abs_diff(b[i]));
            sum += d;
            squared += d * d;
            max = max.max(d);
        }
    }
    let samples = (W * H * 3) as f64;
    let psnr = (squared > 0).then(|| 10.0 * (65025.0 * samples / squared as f64).log10());
    println!(
        "{}",
        json!({"wrong_pixels":wrong,"rgb_mae":sum as f64/samples,"max_abs":max,"rgb_psnr_db":psnr,"exact":a==b})
    );
}

fn ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}

fn main() -> io::Result<()> {
    let dir = std::env::args().nth(1).unwrap();
    let check = std::env::args().nth(2);
    for scene in ["desktop", "conference", "broadcast"] {
        if check.as_deref().is_some_and(|s| s != scene) {
            continue;
        }
        let mut tiled = None;
        let mut canvas = Vec::new();
        let mut sequences = Vec::new();
        let mut previous = Vec::new();
        let mut decoded = Vec::new();
        for t in 0..8 {
            let path = Path::new(&dir).join(format!("{scene}-{t}.rgba"));
            if check.is_some() {
                let mut data = vec![0; SIZE];
                io::stdin().read_exact(&mut data)?;
                quality(&fs::read(path)?, &data);
                continue;
            }
            let rgba = frame(scene, t);
            fs::write(path, &rgba)?;
            let hash = format!("{:x}", Sha256::digest(&rgba));
            let emit = |codec: &str, bytes: usize, enc: f64, dec: f64| {
                println!(
                    "{}",
                    json!({"scene":scene,"frame":t,"codec":codec,"sha256":hash,"payload_bytes":bytes,"encode_ms":enc,"decode_ms":dec,"exact":true,"wrong_pixels":0,"rgb_mae":0,"max_abs":0,"rgb_psnr_db":null})
                )
            };
            let start = Instant::now();
            let encoder = tiled.get_or_insert_with(|| {
                TiledEncoder::new(W as u32, H as u32, TILE as u32, 1).unwrap()
            });
            let packets = encoder.encode(&rgba, t == 0, usize::MAX).unwrap().unwrap();
            let enc = ms(start);
            let start = Instant::now();
            if t == 0 {
                canvas.resize(SIZE, 0);
                sequences.resize(W.div_ceil(TILE) * H.div_ceil(TILE), 0);
            }
            for (id, p) in &packets {
                apply(*id as usize, p, &mut canvas, &mut sequences[*id as usize]);
            }
            let result = canvas.clone();
            let dec = ms(start);
            assert!(result == rgba);
            emit(
                "tiled",
                packets.iter().map(|(_, p)| p.len() + 4).sum(),
                enc,
                dec,
            );

            let reference = Reference {
                epoch: 1,
                revision: 1,
                sequence: t as u64,
                width: W as u16,
                height: H as u16,
                rgba: &previous,
            };
            let auth = Authority {
                epoch: 1,
                revision: 1,
                allowed: true,
                confirmed: Some(t as u64),
                next: t as u64 + 1,
            };
            let start = Instant::now();
            let packet = if t == 0 {
                rgba.clone()
            } else {
                temporal::encode(reference, auth, &rgba, usize::MAX)
                    .unwrap()
                    .unwrap()
            };
            let enc = ms(start);
            let start = Instant::now();
            decoded = if t == 0 {
                packet.clone()
            } else {
                temporal::decode(
                    Reference {
                        rgba: &decoded,
                        ..reference
                    },
                    auth,
                    &packet,
                )
                .unwrap()
            };
            let result = decoded.clone();
            let dec = ms(start);
            assert!(result == rgba);
            emit("temporal", packet.len(), enc, dec);
            previous = rgba;
        }
    }
    Ok(())
}
