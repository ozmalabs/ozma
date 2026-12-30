// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Local monochrome delivery comparison. No session, network or desktop input.
use anyhow::{ensure, Result};
use flate2::{read::ZlibDecoder, write::ZlibEncoder, Compression};
use ozma_decode::{DecodeMeta, H264Decoder};
use ozma_encode::registry::AvcProvider;
use ozma_media::{Encoder, Frame, FrameFormat};
use ozma_protocol::{Codec, MediaFormat};
use ozma_video::hybrid::{
    DeliveryCandidate as Candidate, DeliveryHistory as History, DeliveryKind as Kind, Limits,
    Measurement,
};
use serde_json::json;
use std::{
    io::{Read, Write},
    time::Instant,
};

const W: usize = 1920;
const H: usize = 1080;
const N: usize = W * H;

fn us(t: Instant) -> u64 {
    t.elapsed().as_micros() as u64
}

fn candidate(
    kind: Kind,
    base: Option<u64>,
    len: usize,
    encode_us: u64,
    decode_us: u64,
    max_error: u8,
) -> Candidate {
    Candidate {
        kind,
        base,
        measurement: Measurement {
            bytes: len as u64,
            encode_us,
            decode_us,
            max_error,
            compatible: true,
            reference_confirmed: true,
        },
    }
}

/// This fixture uses a fixed 1080p canvas. Bounds are little-endian u16s,
/// followed by compressed replacement luma. Sequence is supplied separately.
fn replacement(now: &[u8], before: Option<&[u8]>) -> Result<Vec<u8>> {
    ensure!(now.len() == N);
    let (mut x, mut y, mut r, mut b) = (0, 0, W, H);
    if let Some(old) = before {
        ensure!(old.len() == N);
        if old == now {
            return Ok(Vec::new());
        }
        (x, y, r, b) = (W, H, 0, 0);
        for (row, (a, z)) in now
            .as_chunks::<W>()
            .0
            .iter()
            .zip(old.as_chunks::<W>().0)
            .enumerate()
        {
            if a == z {
                continue;
            }
            y = y.min(row);
            b = row + 1;
            let mut diff = a.iter().zip(z);
            x = x.min(diff.position(|(a, z)| a != z).unwrap());
            r = r.max(a.iter().zip(z).rposition(|(a, z)| a != z).unwrap() + 1);
        }
    }
    let header = [x, y, r, b]
        .into_iter()
        .flat_map(|v| (v as u16).to_le_bytes())
        .collect::<Vec<_>>();
    let mut compressed = ZlibEncoder::new(header, Compression::fast());
    for row in y..b {
        compressed.write_all(&now[row * W + x..row * W + r])?;
    }
    Ok(compressed.finish()?)
}

fn apply(packet: &[u8], before: Option<&[u8]>) -> Result<Vec<u8>> {
    ensure!(before.is_none_or(|v| v.len() == N));
    if packet.is_empty() {
        return Ok(before
            .ok_or_else(|| anyhow::anyhow!("missing reuse base"))?
            .to_vec());
    }
    ensure!(packet.len() > 8);
    let [x, y, r, b] =
        [0, 2, 4, 6].map(|i| u16::from_le_bytes([packet[i], packet[i + 1]]) as usize);
    ensure!(x < r && y < b && r <= W && b <= H);
    ensure!(before.is_some() || [x, y, r, b] == [0, 0, W, H]);
    let mut out = before.map_or_else(|| vec![0; N], |v| v.to_vec());
    let mut decoder = ZlibDecoder::new(&packet[8..]);
    for row in y..b {
        decoder.read_exact(&mut out[row * W + x..row * W + r])?;
    }
    ensure!(decoder.read(&mut [0])? == 0);
    Ok(out)
}

fn picture(seq: u64) -> (Vec<u8>, Vec<u8>) {
    let mut line = vec![0u8; W];
    let x = (seq as usize / 2 * 27) % (W - 128);
    line[x..x + 128].fill(255);
    let mut y = line
        .iter()
        .map(|&v| if v == 0 { 16 } else { 235 })
        .collect::<Vec<_>>()
        .repeat(H);
    let mut rgb = line
        .into_iter()
        .flat_map(|v| [v; 3])
        .collect::<Vec<_>>()
        .repeat(H);
    // Small moving mark between held pictures.
    if seq % 6 == 3 {
        for row in 75..91 {
            let start = row * W + 1600;
            rgb[start * 3..(start + 16) * 3].fill(128);
            y[start..start + 16].fill(126);
        }
    }
    (rgb, y)
}

// Sorted constant-value runs, applied to presentation only. Never alter
// OpenH264's reference pictures, even for an exact reconstruction.
fn corrections(target: &[u8], decoded: &[u8], limit: u8) -> Result<Vec<u8>> {
    ensure!(target.len() == N && decoded.len() == N);
    let mut bytes = Vec::new();
    let mut i = 0;
    while i < N {
        if target[i].abs_diff(decoded[i]) <= limit {
            i += 1;
            continue;
        }
        let first = i;
        let value = target[i];
        while i < N
            && i - first < usize::from(u16::MAX)
            && target[i] == value
            && value.abs_diff(decoded[i]) > limit
        {
            i += 1;
        }
        bytes.extend_from_slice(&(first as u32).to_le_bytes());
        bytes.extend_from_slice(&((i - first) as u16).to_le_bytes());
        bytes.push(value);
    }
    Ok(bytes)
}

fn correct(out: &mut [u8], bytes: &[u8]) -> Result<()> {
    let (runs, tail) = bytes.as_chunks::<7>();
    ensure!(out.len() == N && tail.is_empty());
    let mut end = 0;
    for &[a, b, c, d, e, f, value] in runs {
        let start = u32::from_le_bytes([a, b, c, d]) as usize;
        let len = u16::from_le_bytes([e, f]) as usize;
        ensure!(start >= end && start < N && len > 0 && len <= N - start);
        end = start + len;
        out[start..end].fill(value);
    }
    Ok(())
}

struct Viewer {
    compact: bool,
    decoder: Option<H264Decoder>,
    history: History,
    pixels: Option<Vec<u8>>,
    limits: Limits,
    events: Vec<serde_json::Value>,
}

impl Viewer {
    fn new(max_error: u8) -> Self {
        Self {
            compact: false,
            decoder: None,
            history: History::default(),
            pixels: None,
            limits: Limits {
                max_error,
                bytes: 65536,
                latency_us: 150_000,
                link_bps: 10_000_000,
            },
            events: Vec::new(),
        }
    }

    async fn deliver(
        &mut self,
        seq: u64,
        target: &[u8],
        mut avc: Candidate,
        unit: &[u8],
        continuous: bool,
        reference: Option<&[u8]>,
    ) -> Result<()> {
        // A new grant cannot inherit either reconstruction or prediction.
        if seq == 37 {
            self.history = History::default();
            self.pixels = None;
            self.decoder = None;
        }
        let start = Instant::now();
        let packet = replacement(target, self.pixels.as_deref())?;
        let encode = us(start);
        let start = Instant::now();
        let exact = apply(&packet, self.pixels.as_deref())?;
        let decode = us(start);
        ensure!(exact == target);
        let kind = if self.pixels.is_none() {
            Kind::Replace
        } else if packet.is_empty() {
            Kind::Reuse
        } else {
            Kind::Region
        };
        let regional = candidate(
            kind,
            self.history.reconstructed,
            packet.len(),
            encode,
            decode,
            0,
        );
        let mut repair = Vec::new();
        if let Some(reference) =
            reference.filter(|_| avc.measurement.max_error > self.limits.max_error)
        {
            let start = Instant::now();
            if self.compact {
                repair = ozma_video::correction::encode(
                    target,
                    reference,
                    W,
                    self.limits.max_error,
                    self.limits.bytes.saturating_sub(avc.measurement.bytes) as usize,
                )
                .map_err(|e| anyhow::anyhow!("{e:?}"))?
                .unwrap_or_default();
            } else {
                repair = corrections(target, reference, self.limits.max_error)?;
            }
            // Sender needs a local AVC decode to compute the residual.
            avc.measurement.encode_us += avc.measurement.decode_us + us(start);
            let start = Instant::now();
            let mut display = reference.to_vec();
            self.apply_repair(&mut display, &repair)?;
            avc.measurement.decode_us += us(start);
            avc.measurement.bytes += repair.len() as u64;
            avc.measurement.max_error = target
                .iter()
                .zip(display)
                .map(|(a, b)| a.abs_diff(b))
                .max()
                .unwrap();
        }
        let choices = [avc, regional];
        let chosen = if continuous {
            self.history.choose_continuous(seq, &choices, &self.limits)
        } else {
            self.history.choose(seq, &choices, &self.limits)
        }
        .ok_or_else(|| anyhow::anyhow!("no eligible delivery at {seq}"))?;
        let selected = choices[chosen];
        let lost = seq == 18 || seq == 49;
        if !lost {
            let result = if chosen == 0 {
                let key = selected.kind == Kind::AvcKey;
                if key {
                    self.decoder = Some(H264Decoder::new()?);
                }
                let picture = self
                    .decoder
                    .as_mut()
                    .ok_or_else(|| anyhow::anyhow!("missing AVC reference"))?
                    .decode_low_delay(unit, DecodeMeta::new(0, seq, key))
                    .await?;
                let mut display = picture.yuv.y.to_vec();
                self.apply_repair(&mut display, &repair)?;
                display
            } else {
                self.decoder = None;
                exact
            };
            ensure!(result.len() == N);
            let error = result
                .iter()
                .zip(target)
                .map(|(a, b)| a.abs_diff(*b))
                .max()
                .unwrap();
            ensure!(
                error == selected.measurement.max_error
                    && error <= self.limits.max_error
                    && self.history.confirm(seq, &selected)
            );
            self.pixels = Some(result);
        }
        self.events.push(json!({"seq":seq,"kind":format!("{:?}",selected.kind),"base":selected.base,"lost":lost,"bytes":selected.measurement.bytes,"error":selected.measurement.max_error,"exact_bytes":packet.len(),"exact_encode_us":encode,"exact_decode_us":decode}));
        self.events.last_mut().unwrap()["repair_bytes"] =
            json!(if chosen == 0 { repair.len() } else { 0 });
        if self.compact && chosen == 0 && !repair.is_empty() {
            self.events.last_mut().unwrap()["repair_tag"] = json!(repair[0]);
        }
        Ok(())
    }

    fn apply_repair(&self, display: &mut [u8], repair: &[u8]) -> Result<()> {
        if self.compact {
            ozma_video::correction::apply(display, W, repair).map_err(|e| anyhow::anyhow!("{e:?}"))
        } else {
            correct(display, repair)
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let format = FrameFormat::rgb24(W as u32, H as u32);
    let mut encoder = AvcProvider::Software.build(
        format,
        MediaFormat::new(Codec::H264, W as u32, H as u32, 60, 2000),
    )?;
    let mut decoder = H264Decoder::new()?;
    let mut viewers = [
        Viewer::new(0),
        Viewer::new(12),
        Viewer::new(12),
        Viewer::new(12),
        Viewer::new(0),
        Viewer {
            compact: true,
            ..Viewer::new(12)
        },
        Viewer {
            compact: true,
            ..Viewer::new(0)
        },
    ];
    let mut avc = Vec::new();
    for seq in 0..72u64 {
        let (rgb, target) = picture(seq);
        let frame = Frame::with_data(format, seq * 16667, seq, false, rgb)?;
        let start = Instant::now();
        if seq % 12 == 0 && seq > 0 {
            encoder.request_keyframe().await?;
        }
        let unit = encoder.encode(frame).await?;
        let encode = us(start);
        let key = unit.is_keyframe();
        let start = Instant::now();
        if key {
            decoder = H264Decoder::new()?;
        }
        let pic = decoder
            .decode_low_delay(unit.data(), DecodeMeta::new(0, seq, key))
            .await?;
        let decode = us(start);
        ensure!(pic.yuv.y.len() == N);
        let error = target
            .iter()
            .zip(&pic.yuv.y)
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap();
        let option = candidate(
            if key { Kind::AvcKey } else { Kind::AvcDelta },
            if key { None } else { seq.checked_sub(1) },
            unit.data().len(),
            encode,
            decode,
            error,
        );
        avc.push(json!([seq, key, unit.data().len(), encode, decode, error]));
        for (i, viewer) in viewers.iter_mut().enumerate() {
            viewer
                .deliver(
                    seq,
                    &target,
                    option,
                    unit.data(),
                    i >= 2,
                    (i >= 3).then_some(&pic.yuv.y),
                )
                .await?;
        }
    }
    println!(
        "{}",
        json!({"scope":"offline monochrome luma, candidate payload only","avc":avc,"exact":viewers[0].events,"bounded":viewers[1].events,"continuous":viewers[2].events,"corrected":viewers[3].events,"lossless":viewers[4].events,"compact":viewers[5].events,"compact_exact":viewers[6].events})
    );
    Ok(())
}

#[test]
fn correction_bounds_and_runs() -> Result<()> {
    let mut target = vec![20; N];
    target[0] = 12;
    target[N - 1] = 11;
    let mut decoded = vec![0; N];
    let bytes = corrections(&target, &decoded, 12)?;
    correct(&mut decoded, &bytes)?;
    ensure!(decoded[0] == 0 && decoded[N - 1] == 0 && decoded[1..N - 1] == target[1..N - 1]);
    for bad in [
        &bytes[..6],
        &[0; 7],
        &[255; 7],
        &[0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 1, 0, 0][..],
    ] {
        ensure!(correct(&mut decoded, bad).is_err());
    }
    Ok(())
}

#[tokio::test]
async fn independent_colour_planes_keep_prediction_intact() -> Result<()> {
    use ozma_media::PixelFormat;
    use ozma_video::correction;
    let format = FrameFormat::new(PixelFormat::Nv12, 320, 180);
    let mut encoder =
        AvcProvider::Software.build(format, MediaFormat::new(Codec::H264, 320, 180, 60, 1000))?;
    let mut sender = H264Decoder::new()?;
    let mut receiver = H264Decoder::new()?;
    let mut predicted = 0;
    for seq in 0..8u64 {
        let mut nv12 = Vec::new();
        let mut planes = [Vec::new(), Vec::new(), Vec::new()];
        for i in 0..320 * 180 {
            let shift = if i % 320 < 32 { seq as usize * 13 } else { 0 };
            planes[0].push((16 + (i % 320 / 3 + i / 320 / 3 + shift) % 220) as u8);
        }
        nv12.extend_from_slice(&planes[0]);
        for i in 0..160 * 90 {
            let shift = if i % 160 < 16 { seq as usize } else { 0 };
            let u = (16 + (i % 160 + shift * 5) % 225) as u8;
            let v = (240 - (i / 160 + shift * 9) % 225) as u8;
            planes[1].push(u);
            planes[2].push(v);
            nv12.extend_from_slice(&[u, v]);
        }
        let unit = encoder
            .encode(Frame::with_data(format, seq * 16667, seq, false, nv12)?)
            .await?;
        let key = unit.is_keyframe();
        if !key {
            predicted += 1;
        }
        let a = sender
            .decode_low_delay(unit.data(), DecodeMeta::new(0, seq, key))
            .await?
            .yuv;
        let b = receiver
            .decode_low_delay(unit.data(), DecodeMeta::new(0, seq, key))
            .await?
            .yuv;
        for (index, (src, dst)) in [(a.y, b.y), (a.u, b.u), (a.v, b.v)].into_iter().enumerate() {
            ensure!(src == dst);
            let width = if index == 0 { 320 } else { 160 };
            for limit in [0, 12] {
                let packet =
                    correction::encode(&planes[index], &src, width, limit, src.len() * 7 + 1)
                        .unwrap()
                        .unwrap();
                let mut display = dst.clone();
                correction::apply(&mut display, width, &packet).unwrap();
                ensure!(display
                    .iter()
                    .zip(&planes[index])
                    .all(|(a, b)| a.abs_diff(*b) <= limit));
            }
        }
    }
    ensure!(predicted > 0);
    Ok(())
}
