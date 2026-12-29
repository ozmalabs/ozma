// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Offline qualification of explicit native AVC providers, no capture devices.
use anyhow::ensure;
use ozma_decode::{DecodeMeta, H264Decoder};
use ozma_encode::registry::AvcProvider;
use ozma_media::{Encoder, Frame, FrameFormat};
use ozma_protocol::{Codec, MediaFormat};
use serde_json::json;
use std::time::Instant;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut reports = Vec::new();
    for name in std::env::args().skip(1) {
        let provider = match name.as_str() {
            "cpu" => AvcProvider::Software,
            "cuda:0" => AvcProvider::Nvenc(0),
            "cuda:1" => AvcProvider::Nvenc(1),
            #[cfg(feature = "resident-nvenc")]
            "resident:0" => AvcProvider::ResidentNvenc(0),
            #[cfg(feature = "resident-nvenc")]
            "resident:1" => AvcProvider::ResidentNvenc(1),
            "/dev/dri/renderD128" | "/dev/dri/renderD129" => {
                AvcProvider::Vaapi(name.clone().into())
            }
            _ => anyhow::bail!("unsupported provider"),
        };
        let mut row = json!({"provider":name,"frames":[],"verified":false});
        match measure(provider, &mut row).await {
            Ok(()) => row["verified"] = json!(true),
            Err(e) => row["error"] = json!(e.to_string().chars().take(480).collect::<String>()),
        }
        reports.push(row);
    }
    ensure!(!reports.is_empty());
    println!(
        "{}",
        json!({"width":1920,"height":1080,"fps":60,"kbps":2000,"routes":reports})
    );
    Ok(())
}

async fn measure(provider: AvcProvider, row: &mut serde_json::Value) -> anyhow::Result<()> {
    let format = FrameFormat::rgb24(1920, 1080);
    let start = Instant::now();
    let mut encoder =
        provider.build(format, MediaFormat::new(Codec::H264, 1920, 1080, 60, 2000))?;
    row["construct_us"] = json!(start.elapsed().as_micros());
    row["id"] = json!(encoder.id());
    let mut decoder = H264Decoder::new()?;
    for seq in 0..60u64 {
        let mut rgb = vec![0u8; 1920 * 1080 * 3];
        let x = seq as usize * 27;
        for line in rgb.as_chunks_mut::<{ 1920 * 3 }>().0 {
            line[x * 3..(x + 128) * 3].fill(255);
        }
        let raw = Frame::with_data(format, seq * 1_000_000 / 60, seq, false, rgb)?;
        let refresh = seq == 15 || seq == 45;
        let start = Instant::now();
        if refresh {
            encoder.request_keyframe().await?;
        }
        let frame = encoder.encode(raw).await?;
        let elapsed = start.elapsed().as_micros();
        ensure!(frame.sequence() == seq && frame.pts_micros() == seq * 1_000_000 / 60);
        ensure!(!(seq == 0 || refresh) || frame.is_keyframe());
        if frame.is_keyframe() {
            decoder = H264Decoder::new()?;
        }
        let before = Instant::now();
        let picture = decoder
            .decode_low_delay(frame.data(), DecodeMeta::new(0, seq, frame.is_keyframe()))
            .await?;
        let decode = before.elapsed().as_micros();
        ensure!((picture.width, picture.height) == (1920, 1080));
        let line = &picture.yuv.y[..1920];
        ensure!(
            line[x + 64] > 180
                && line[1919] < 80
                && line
                    .iter()
                    .position(|v| *v > 180)
                    .is_some_and(|m| m.abs_diff(x) <= 2),
            "marker mismatch"
        );
        row["frames"].as_array_mut().unwrap().push(json!([
            seq,
            elapsed,
            decode,
            frame.data().len(),
            frame.is_keyframe(),
            refresh
        ]));
    }
    ensure!(encoder.flush().await?.is_empty());
    if let ozma_encode::SelectedEncoder::Vaapi(pipe) | ozma_encode::SelectedEncoder::Nvenc(pipe) =
        &mut encoder
    {
        pipe.stop().await?;
    }
    Ok(())
}
