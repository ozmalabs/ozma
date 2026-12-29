// SPDX-License-Identifier: AGPL-3.0-only
//! FB/FD: compare a resident forced IDR with a newly constructed encoder.
use openh264::{decoder::Decoder, formats::YUVSource};
use ozma_encode::{annex_b_nal_types, H264SoftwareEncoder};
use ozma_media::{Encoder, Frame, FrameFormat};
use ozma_protocol::{Codec, MediaFormat};
use serde_json::{json, Value};
use std::time::Instant;

const W: usize = 1920;
const H: usize = 1080;
const N: usize = 100;
const KBPS: u32 = 2000;

fn format() -> FrameFormat {
    FrameFormat::rgb24(W as u32, H as u32)
}

fn build() -> H264SoftwareEncoder {
    let request = MediaFormat::new(Codec::H264, W as u32, H as u32, 30, KBPS);
    H264SoftwareEncoder::new(format(), request).unwrap()
}

fn desktop(i: usize) -> Frame {
    let mut rgb = vec![0; W * H * 3];
    let mut rect = |x: usize, y: usize, w: usize, h: usize, color: [u8; 3]| {
        for row in y..y + h {
            let start = (row * W + x) * 3;
            for pixel in rgb[start..start + w * 3].as_chunks_mut::<3>().0 {
                pixel.copy_from_slice(&color);
            }
        }
    };
    // Light spreadsheet, selected row and a dragged terminal with scrolling text.
    rect(0, 0, W, H, [245, 247, 249]);
    rect(0, 0, W, 64, [25, 93, 77]);
    rect(0, 64 + (i / 4) * 32, W, 32, [185, 220, 245]);
    for row in 0..31 {
        let y = 64 + row * 32;
        rect(0, y, W, 1, [195; 3]);
        for col in 0..12 {
            let x = col * 160;
            rect(x, y, 1, 32, [195; 3]);
            for k in 0..4 + (row * 7 + col * 3) % 12 {
                let left = x + 10 + k * 9;
                let top = y + 9 + (row + k * 3 + col) % 5;
                rect(left, top, 2, y + 23 - top, [52; 3]);
                rect(left, top + 3, 6, 2, [52; 3]);
                rect(left + 5, top + 3, 1, 7, [52; 3]);
            }
        }
    }
    let x = 80 + i * 8;
    let y = 150 + i * 2;
    rect(x, y, 900, 620, [22, 29, 39]);
    rect(x, y, 900, 44, [65, 77, 95]);
    for line in 0..23 {
        let n = line + i / 3;
        for k in 0..15 + (n * 19) % 65 {
            if (k + n).is_multiple_of(8) {
                continue;
            }
            let left = x + 16 + k * 10;
            let top = y + 56 + line * 24;
            let ink = if k < 12 { [98, 221, 172] } else { [222; 3] };
            rect(left, top, 2, 13, ink);
            rect(left, top + (n + k) % 9, 7, 2, ink);
            rect(left + 6, top + 4, 2, 9, ink);
        }
    }
    for dy in 0..22 {
        rect(x + 405, y + 16 + dy, 1 + dy / 2, 1, [255; 3]);
    }
    // Fixed toolbar cells encode a unique frame ID, including the warm-up.
    for bit in 0..7 {
        rect(
            16 + bit * 40,
            16,
            32,
            32,
            if i & (1 << bit) == 0 {
                [8; 3]
            } else {
                [248; 3]
            },
        );
    }
    Frame::with_data(format(), i as u64 * 33_333, i as u64, i == 0, rgb).unwrap()
}

fn verify(data: &[u8], frame: &Frame) -> f64 {
    let types = annex_b_nal_types(data);
    assert!([7, 8, 5].iter().all(|t| types.contains(t)), "{types:?}");
    let mut decoder = Decoder::new().unwrap();
    let picture = decoder.decode(data).unwrap().expect("independent IDR");
    assert_eq!(picture.dimensions(), (W, H));
    let stride = picture.strides().0;
    let luma = picture.y();
    let mut id = 0u64;
    for bit in 0..7 {
        let sum: u32 = (24..40)
            .map(|y| {
                let start = y * stride + 24 + bit * 40;
                luma[start..start + 16]
                    .iter()
                    .map(|&v| u32::from(v))
                    .sum::<u32>()
            })
            .sum();
        assert!(!(64 * 256..=192 * 256).contains(&sum), "unclear frame ID");
        id |= u64::from(sum > 128 * 256) << bit;
    }
    assert_eq!(id, frame.sequence(), "stale decoded picture");
    let mut error = 0u64;
    for (row, rgb) in luma
        .chunks(stride)
        .zip(frame.data().as_chunks::<{ W * 3 }>().0)
    {
        for (&actual, p) in row.iter().zip(rgb.as_chunks::<3>().0) {
            let expected =
                16 + ((66 * p[0] as i32 + 129 * p[1] as i32 + 25 * p[2] as i32 + 128) >> 8);
            error += (expected - actual as i32).unsigned_abs() as u64;
        }
    }
    let mae = error as f64 / (W * H) as f64;
    assert!(mae < 15.0, "luma MAE {mae}");
    mae
}

fn stats(mut values: Vec<u64>) -> Value {
    assert_eq!(values.len(), N);
    values.sort_unstable();
    json!({"p50":values[49], "p95":values[94]})
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let mut resident = build();
    let warm = desktop(0);
    verify(resident.encode(warm.clone()).await.unwrap().data(), &warm);
    let mut rows = Vec::new();
    let mut summary = json!({});
    let modes = ["resident", "new"];
    for i in 1..=N {
        let frame = desktop(i);
        for j in 0..2 {
            let mode = (i + j) % 2;
            let input = frame.clone();
            let mut fresh;
            let start = Instant::now();
            let encoder = if mode == 0 {
                resident.request_keyframe().await.unwrap();
                &mut resident
            } else {
                fresh = build();
                &mut fresh
            };
            let packet = encoder.encode(input).await.unwrap();
            let us = start.elapsed().as_micros() as u64;
            assert!(packet.is_keyframe());
            assert_eq!(packet.sequence(), frame.sequence());
            assert_eq!(packet.pts_micros(), frame.pts_micros());
            let mae = verify(packet.data(), &frame);
            rows.push(json!({"mode":modes[mode], "sequence":i, "totalUs":us,
                "bytes":packet.data().len(), "lumaMae":mae}));
        }
    }
    for mode in modes {
        let samples: Vec<_> = rows.iter().filter(|r| r["mode"] == mode).collect();
        let metric = |key: &str| stats(samples.iter().map(|r| r[key].as_u64().unwrap()).collect());
        summary[mode] = json!({"verified":samples.len(), "stale":0,
            "totalUs":metric("totalUs"), "bytes":metric("bytes")});
    }
    println!(
        "{}",
        json!({"input":"1920x1080 RGB24", "fps":30, "kbps":KBPS,
        "timing":"request_keyframe or construction through encode; excludes warmup, teardown and verification",
        "summary":summary, "samples":rows})
    );
}
