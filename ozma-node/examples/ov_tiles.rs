// SPDX-License-Identifier: AGPL-3.0-only
//! Synthetic 1080p tile fixture: binary records on stdout, frame manifests on stderr.
use ozma_video::regions::{Compiler, Limits};
use ozma_video::tiles::TiledEncoder;
use sha2::{Digest, Sha256};
use std::io::{self, Write};

fn main() -> anyhow::Result<()> {
    const WIDTH: usize = 1920;
    const HEIGHT: usize = 1080;
    let mut encoder = TiledEncoder::new(WIDTH as u32, HEIGHT as u32, 128, 1).unwrap();
    let mixed = std::env::var_os("OV_MIXED").is_some();
    let repair = std::env::var_os("OV_TILE_REPAIR").is_some();
    anyhow::ensure!(!repair || mixed);
    let mut compiler = Compiler::new(WIDTH as u32, HEIGHT as u32, 128, 1, 1).unwrap();
    let mut confirmed = vec![None; compiler.region_count()];
    let mut output = io::BufWriter::new(io::stdout().lock());
    let mut bg = vec![0u8; WIDTH * HEIGHT * 4];
    for (i, p) in bg.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (i % WIDTH, i / WIDTH);
        *p = [(x / 8) as u8, (y / 5) as u8, ((x ^ y) / 8) as u8, 255];
    }
    let frames = std::env::var("OV_TILE_FRAMES")
        .unwrap_or_else(|_| "24".into())
        .parse::<usize>()?;
    anyhow::ensure!((24..=240).contains(&frames));
    for n in 0..frames {
        let mut frame = bg.clone();
        let x = n * 73 % (WIDTH - 149);
        for y in 989..1053 {
            for px in x..x + 150 {
                let i = (y * WIDTH + px) * 4;
                frame[i..i + 4].copy_from_slice(&[189, 71, 71, 255]);
            }
        }
        // Two widely separated pixels in the same tile favour a sparse residual.
        frame[0] = n as u8;
        frame[(WIDTH * 117 + 118) * 4] = n as u8;
        let refresh = n % 12 == 0;
        if mixed || std::env::var_os("OV_SCROLL").is_some() {
            for y in 0..128 {
                for x in 128..512 {
                    let i = (y * WIDTH + x) * 4;
                    let row = y + 4 * n;
                    frame[i..i + 4].copy_from_slice(&[
                        (x ^ row) as u8,
                        (row * 3) as u8,
                        (x * 7 + row) as u8,
                        255,
                    ]);
                }
            }
        }
        if !mixed && n == 5 {
            anyhow::ensure!(encoder.encode(&frame, false, 1).unwrap().is_none());
        }
        let started = std::time::Instant::now();
        let packets = if mixed {
            if refresh {
                confirmed.fill(None);
            }
            if repair && n == 6 {
                confirmed[1] = None;
            }
            let limits = Limits {
                bytes: frame.len() + 65536,
                updates: confirmed.len(),
                temporal_pixels: WIDTH * HEIGHT,
            };
            if n == 5 {
                anyhow::ensure!(compiler
                    .encode(&frame, &confirmed, Limits { bytes: 1, ..limits })
                    .unwrap()
                    .is_none());
            }
            let batch = compiler
                .encode(&frame, &confirmed, limits)
                .unwrap()
                .unwrap();
            batch
                .updates
                .into_iter()
                .map(|u| {
                    confirmed[u.id as usize] = Some(u.sequence);
                    (u.id, u.packet)
                })
                .collect()
        } else {
            encoder
                .encode(&frame, refresh, frame.len() + 65536)
                .unwrap()
                .unwrap()
        };
        let encode_us = started.elapsed().as_micros();
        let mut counts = [0usize; 4];
        let mut bytes = 0;
        for (id, packet) in &packets {
            counts[if packet.starts_with(b"OVT1") {
                3
            } else {
                packet[4] as usize
            }] += 1;
            let size = (4 + packet.len()) as u32;
            output.write_all(&size.to_be_bytes())?;
            output.write_all(&id.to_be_bytes())?;
            output.write_all(packet)?;
            bytes += size + 4;
        }
        eprintln!(
            "{}",
            serde_json::json!({"frame":n+1,"refresh":refresh,"count":packets.len(),"kinds":counts,"bytes":bytes,"encode_us":encode_us,"sha256":format!("{:x}",Sha256::digest(&frame))})
        );
    }
    output.flush()?;
    Ok(())
}
