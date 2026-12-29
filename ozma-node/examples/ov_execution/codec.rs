// SPDX-License-Identifier: AGPL-3.0-only
use anyhow::{ensure, Context, Result};
use ozma_decode::{DecodeMeta, H264Decoder, VideoDecoder};
use serde::{Deserialize, Serialize};
use std::{process::Stdio, time::Instant};
use tokio::{io::AsyncWriteExt, process::Command};

const PIXELS: usize = 256 * 144;

pub fn synthetic(seq: u8) -> Vec<u8> {
    let mut frame = vec![128; PIXELS * 3 / 2];
    for (i, y) in frame[..PIXELS].iter_mut().enumerate() {
        let (col, row) = (i % 256, i / 256);
        *y = if (col / 32 + row / 24 + seq as usize).is_multiple_of(2) {
            210
        } else {
            40
        };
    }
    frame[PIXELS..PIXELS + PIXELS / 4].fill(96 + seq * 48);
    frame[PIXELS + PIXELS / 4..].fill(160 - seq * 48);
    frame
}

#[derive(Serialize, Deserialize)]
pub struct Attempt {
    pub encoder: String,
    pub gpu: Option<u32>,
    pub elapsed_us: u128,
    pub error: Option<String>,
}

/// One independent access unit per invocation. Drain stdout/stderr while
/// feeding stdin: failed device initialization can close the pipe early.
pub async fn encode(input: &[u8], gpu: Option<u32>) -> Result<(Attempt, Vec<u8>)> {
    let encoder = if gpu.is_some() {
        "h264_nvenc"
    } else {
        "libx264"
    };
    let mut cmd = Command::new("ffmpeg");
    cmd.args([
        "-nostdin",
        "-v",
        "error",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "yuv420p",
        "-s",
        "256x144",
        "-i",
        "pipe:0",
        "-frames:v",
        "1",
        "-c:v",
        encoder,
        "-bf",
        "0",
    ]);
    if let Some(index) = gpu {
        cmd.arg("-gpu").arg(index.to_string());
    }
    let start = Instant::now();
    let mut child = cmd
        .args(["-f", "h264", "pipe:1"])
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut pipe = child.stdin.take().context("ffmpeg stdin")?;
    let (written, output) = tokio::join!(
        async move { pipe.write_all(input).await },
        child.wait_with_output()
    );
    let output = output?;
    let error = if output.status.success() {
        written?;
        ensure!(
            !output.stdout.is_empty() && output.stdout.len() <= super::LIMIT.storage_bytes as usize
        );
        None
    } else {
        ensure!(output.stdout.is_empty());
        Some(
            String::from_utf8_lossy(&output.stderr)
                .lines()
                .next()
                .unwrap_or("encoder failed")
                .to_owned(),
        )
    };
    Ok((
        Attempt {
            encoder: encoder.into(),
            gpu,
            elapsed_us: start.elapsed().as_micros(),
            error,
        },
        output.stdout,
    ))
}

pub async fn validate(data: &[u8], expected: &[u8]) -> Result<[f64; 3]> {
    let mut decoder = H264Decoder::new()?;
    let first = decoder.decode(data, DecodeMeta::new(0, 0, true)).await?;
    let mut frames = first.into_iter().chain(decoder.flush().await?);
    let frame = frames.next().context("missing decoded frame")?;
    ensure!(frames.next().is_none());
    ensure!((frame.width, frame.height) == (256, 144));
    let mut errors = [0.; 3];
    let mut offset = 0;
    for (i, plane) in [&frame.yuv.y, &frame.yuv.u, &frame.yuv.v]
        .into_iter()
        .enumerate()
    {
        ensure!(plane.len() == if i == 0 { PIXELS } else { PIXELS / 4 });
        let reference = &expected[offset..offset + plane.len()];
        errors[i] = plane
            .iter()
            .zip(reference)
            .map(|(a, b)| f64::from(a.abs_diff(*b)))
            .sum::<f64>()
            / plane.len() as f64;
        ensure!(errors[i] < 4., "plane {i} MAE {}", errors[i]);
        offset += plane.len();
    }
    Ok(errors)
}
