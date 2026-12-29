// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Bounded synthetic H.264 qualification. The requested fps sets PTS and rate
//! control; the loop runs unpaced so timings include provider stalls.
use anyhow::{ensure, Context, Result};
use ozma_decode::{DecodeMeta, DecodedVideoFrame, H264Decoder, VideoDecoder};
use ozma_encode::VaapiH264Encoder;
use ozma_media::{Encoder, Frame, FrameFormat, PixelFormat};
use ozma_protocol::{Codec, MediaFormat};
use serde_json::{json, Value};
use std::{process::ExitCode, time::Instant};

const W: usize = 1920;
const H: usize = 1080;
const COUNT: usize = 30;
const REFRESH: usize = 15;
const FPS: u32 = 60;
const KBPS: u32 = 2000;

fn picture(input: FrameFormat, i: usize) -> Result<Frame> {
    let mut data = vec![128; W * H * 3 / 2];
    data[..W * H].fill(32);
    for y in 512..576 {
        let x = y * W + i * 64;
        data[x..x + 64].fill(224);
    }
    let pts = i as u64 * 1_000_000 / u64::from(FPS);
    Ok(Frame::with_data(input, pts, i as u64, i == 0, data)?)
}

fn validate(frame: DecodedVideoFrame, expected: usize) -> Result<()> {
    ensure!(
        (frame.width, frame.height) == (W as u32, H as u32),
        "decoded {}x{} at {expected}",
        frame.width,
        frame.height
    );
    ensure!(
        expected < COUNT && frame.sequence == expected as u64,
        "unexpected sequence {} at {expected}",
        frame.sequence
    );
    frame.yuv.validate(frame.width, frame.height)?;
    for slot in 0..COUNT {
        let luma = frame.yuv.y[544 * W + slot * 64 + 32];
        let valid = if slot == expected {
            luma >= 160
        } else {
            luma <= 96
        };
        ensure!(
            valid,
            "picture {expected}: marker slot {slot} has luma {luma}"
        );
    }
    Ok(())
}

async fn independent(data: &[u8], meta: DecodeMeta) -> Result<()> {
    let mut decoder = H264Decoder::new()?;
    let mut pictures: Vec<_> = decoder.decode(data, meta).await?.into_iter().collect();
    pictures.extend(decoder.flush().await?);
    ensure!(
        pictures.len() == 1,
        "isolated key produced {} pictures",
        pictures.len()
    );
    validate(pictures.remove(0), meta.sequence as usize)
}

async fn qualify(device: &str, report: &mut Value) -> Result<()> {
    let input = FrameFormat::new(PixelFormat::Nv12, W as u32, H as u32);
    let format = MediaFormat::new(Codec::H264, W as u32, H as u32, FPS, KBPS);
    let mut decoder = H264Decoder::new()?;
    let mut encoder = VaapiH264Encoder::new_on(device, input, format)?;
    let mut decoded = 0;
    let run: Result<()> = async {
        for i in 0..COUNT {
            let rows = report["pictures"]
                .as_array_mut()
                .context("missing pictures")?;
            rows.push(json!({"sequence":i}));
            let row = &mut rows[i];
            let frame = picture(input, i)?;
            let start = Instant::now();
            if i == REFRESH {
                encoder.request_keyframe().await?;
            }
            let encoded = encoder.encode(frame).await;
            row["encode_us"] = json!(start.elapsed().as_micros());
            let unit = encoded.context("encode")?;
            let key = unit.is_keyframe();
            row["key"] = json!(key);
            row["bytes"] = json!(unit.data().len());
            ensure!(unit.sequence() == i as u64, "wrong encoded sequence");
            ensure!(
                key || (i != 0 && i != REFRESH),
                "missing required key at {i}"
            );
            let meta = DecodeMeta::new(unit.pts_micros(), unit.sequence(), key);
            if key {
                let start = Instant::now();
                let result = independent(unit.data(), meta).await;
                row["independent_us"] = json!(start.elapsed().as_micros());
                row["independent_ok"] = json!(result.is_ok());
                result.context("independent key decode")?;
            }
            let start = Instant::now();
            let output = decoder.decode(unit.data(), meta).await;
            row["decode_us"] = json!(start.elapsed().as_micros());
            if let Some(frame) = output.context("decode")? {
                validate(frame, decoded)?;
                decoded += 1;
            }
        }
        Ok(())
    }
    .await;
    let tail = encoder.flush().await;
    let drained = decoder.flush().await;
    let stopped = encoder.stop().await;
    report["decoded"] = json!(decoded);
    run?;
    ensure!(tail?.is_empty(), "unexpected delayed encoder output");
    stopped?;
    let drained = drained?;
    report["decoder_flush_count"] = json!(drained.len());
    for frame in drained {
        validate(frame, decoded)?;
        decoded += 1;
    }
    report["decoded"] = json!(decoded);
    ensure!(decoded == COUNT, "only decoded {decoded} pictures");
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let device = args.next().unwrap_or_default();
    let Some(device @ ("/dev/dri/renderD128" | "/dev/dri/renderD129")) =
        device.to_str().filter(|_| args.next().is_none())
    else {
        println!(
            "{}",
            json!({"ok":false,"errors":["expected one /dev/dri/renderD128 or /dev/dri/renderD129"]})
        );
        return ExitCode::from(2);
    };
    let mut report = json!({"device":device,"width":W,"height":H,"fps":FPS,"kbps":KBPS,
        "requested":COUNT,"refresh":REFRESH,"pictures":[],"errors":[],"ok":false});
    let result = qualify(device, &mut report).await;
    report["ok"] = json!(result.is_ok());
    if let Err(error) = &result {
        report["errors"] = json!([format!("{error:#}")]);
    }
    println!("{report}");
    if result.is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
