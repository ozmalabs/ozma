// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::{active, input, run, File, Read, Window};
use serde_json::Value;
use std::{path::Path, time::UNIX_EPOCH};

struct Segment {
    start: f64,
    end: f64,
    gain: f64,
}

pub(super) struct Picture {
    pub(super) pq: bool,
    base: f64,
    timeline: std::vec::IntoIter<Segment>,
    current: f64,
}

fn number(value: &Value) -> Result<f64, String> {
    value
        .as_f64()
        .filter(|n| n.is_finite())
        .ok_or_else(|| "expected finite picture number".into())
}

fn gain(value: &Value) -> Result<f64, String> {
    let g = number(&value["gain"])?;
    if !(0.6..=1.0).contains(&g) {
        return Err("picture gain outside 0.6..=1.0".into());
    }
    Ok(g)
}

fn parse(plan: &Value, file: &File) -> Result<Picture, String> {
    let content = &plan["content"];
    let output = &plan["output"];
    let pq = content["dynamic_range"] == "hdr10" && output["effect"] == "pq_to_sdr";
    let sdr = content["dynamic_range"] == "sdr" && output["effect"] == "sdr_gain";
    if plan["version"] != 1 || output["owner"] != "receiver" || !(sdr || pq) {
        return Err("expected v1 receiver picture plan".into());
    }
    if pq
        && (output["composition"]["tone_map"] != "shoulder"
            || output["composition"]["output"] != "sdr"
            || number(&output["composition"]["sdr_white_nits"])? != 203.0
            || gain(output)? != 1.0
            || plan["timeline"] != serde_json::json!([])
            || plan["context"]["dynamic_range"] != "sdr")
    {
        return Err("expected SDR shoulder preview without gain".into());
    }
    let meta = file.metadata().map_err(|e| e.to_string())?;
    let modified = meta
        .modified()
        .map_err(|e| e.to_string())?
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos();
    if content["size_bytes"].as_u64() != Some(meta.len())
        || content["mtime_ns"].as_u64().map(u128::from) != Some(modified)
    {
        return Err("picture plan does not match media size and mtime".into());
    }
    let base = gain(output)?;
    let mut timeline = Vec::new();
    let mut previous_end = 0.0;
    for item in plan["timeline"]
        .as_array()
        .ok_or("expected picture timeline array")?
    {
        let start = number(&item["start_s"])?;
        let end = number(&item["end_s"])?;
        if start < previous_end || end <= start {
            return Err("picture intervals must be positive, ordered and non-overlapping".into());
        }
        timeline.push(Segment {
            start,
            end,
            gain: gain(item)?,
        });
        previous_end = end;
    }
    Ok(Picture {
        pq,
        base,
        timeline: timeline.into_iter(),
        current: base,
    })
}

pub(super) fn load(
    path: &str,
    file: &File,
    window: &mut Window,
) -> Result<Option<Picture>, String> {
    if path.contains("://") || !Path::new(path).is_file() {
        return Err("picture requires a local plan file".into());
    }
    let mut bytes = Vec::new();
    const LIMIT: u64 = 4 * 1024 * 1024;
    File::open(path)
        .and_then(|f| f.take(LIMIT + 1).read_to_end(&mut bytes))
        .map_err(|e| format!("open picture plan: {e}"))?;
    if bytes.len() as u64 > LIMIT {
        return Err("picture plan exceeds 4 MiB".into());
    }
    let plan = serde_json::from_slice(&bytes).map_err(|e| format!("picture JSON: {e}"))?;
    let picture = parse(&plan, file)?;
    // Match FFmpeg's exact video selection, excluding attached pictures.
    let mut probe = input("ffprobe", file)?;
    probe.args([
        "-select_streams",
        "V:0",
        "-show_entries",
        "stream=color_transfer,color_space,color_primaries,color_range,pix_fmt:stream_side_data=side_data_type",
        "-of",
        "json",
        "fd:",
    ]);
    let Some(info) = run(
        &mut probe,
        |out| {
            serde_json::from_reader::<_, Value>(out.take(65536))
                .map_err(|e| format!("picture probe: {e}"))
        },
        || active(window),
    )?
    else {
        return Ok(None);
    };
    let stream = &info["streams"][0];
    if picture.pq {
        let unsupported = stream["side_data_list"].as_array().is_some_and(|items| {
            items.iter().any(|item| {
                !matches!(
                    item["side_data_type"].as_str(),
                    Some("Mastering display metadata" | "Content light level metadata")
                )
            })
        });
        if unsupported
            || stream["color_transfer"] != "smpte2084"
            || stream["color_space"] != "bt2020nc"
            || stream["color_primaries"] != "bt2020"
            || stream["color_range"] != "tv"
            || stream["pix_fmt"] != "yuv420p10le"
        {
            return Err("preview requires limited-range BT.2020 PQ yuv420p10le".into());
        }
        return Ok(Some(picture));
    }
    let sdr = matches!(
        stream["color_transfer"].as_str(),
        Some("bt709" | "smpte170m" | "bt470bg" | "bt470m" | "iec61966-2-1")
    );
    let conflicting = ["color_space", "color_primaries"].iter().any(|key| {
        matches!(
            stream[*key].as_str(),
            Some("bt2020" | "bt2020nc" | "bt2020c" | "ictcp")
        )
    });
    let side_data = stream["side_data_list"].as_array().is_some_and(|items| {
        items
            .iter()
            .any(|item| item["side_data_type"] != "Display Matrix")
    });
    if !sdr || conflicting || side_data {
        return Err("picture requires explicitly tagged SDR video without HDR metadata".into());
    }
    Ok(Some(picture))
}

impl Picture {
    // One step per fps=30 output frame, even when the display drops frames.
    pub(super) fn advance(&mut self, frame: u64) -> f64 {
        let t = frame as f64 / 30.0;
        while self.timeline.as_slice().first().is_some_and(|s| t >= s.end) {
            self.timeline.next();
        }
        let target = self
            .timeline
            .as_slice()
            .first()
            .filter(|s| t >= s.start)
            .map_or(self.base, |s| s.gain);
        self.current = if frame == 0 {
            target
        } else {
            self.current + (target - self.current).clamp(-0.02, 0.02)
        };
        self.current
    }
}

pub(super) fn convert(bytes: &[u8], pixels: &mut [u32], gain: f64) {
    let lut: [u8; 256] = std::array::from_fn(|i| (i as f64 * gain).round() as u8);
    for (p, c) in pixels.iter_mut().zip(bytes.as_chunks::<4>().0) {
        *p = u32::from_be_bytes([
            255,
            lut[c[0] as usize],
            lut[c[1] as usize],
            lut[c[2] as usize],
        ]);
    }
}

// Full-range planar G,B,R PQ from zscale. Match the controller's SDR shoulder.
pub(super) fn preview(bytes: &[u8], pixels: &mut [u32]) {
    use std::sync::LazyLock;
    static PQ: LazyLock<[f32; 1024]> = LazyLock::new(|| {
        std::array::from_fn(|i| {
            let p = (i as f64 / 1023.0).powf(32.0 / 2523.0);
            let q = (p - 3424.0 / 4096.0).max(0.0) / (2413.0 / 128.0 - 2392.0 / 128.0 * p);
            (10000.0 / 203.0 * q.powf(16384.0 / 2610.0)) as f32
        })
    });
    static SRGB: LazyLock<[u8; 8193]> = LazyLock::new(|| {
        std::array::from_fn(|i| {
            let x = i as f64 / 8192.0;
            let code = if x <= 0.0031308 {
                12.92 * x
            } else {
                1.055 * x.powf(1.0 / 2.4) - 0.055
            };
            (255.0 * code).round() as u8
        })
    });
    let (pq, srgb) = (&*PQ, &*SRGB);
    let n = pixels.len() * 2;
    let sample = |i: usize| pq[(u16::from_le_bytes([bytes[i], bytes[i + 1]]) & 1023) as usize];
    for (i, pixel) in pixels.iter_mut().enumerate() {
        let (g, b, r) = (sample(i * 2), sample(i * 2 + n), sample(i * 2 + 2 * n));
        let red = 1.660491 * r - 0.5876411 * g - 0.07284986 * b;
        let green = -0.12455048 * r + 1.1328999 * g - 0.00834942 * b;
        let blue = -0.01815076 * r - 0.1005789 * g + 1.1187297 * b;
        let peak = red.max(green).max(blue);
        let gain = if peak > 0.5 {
            (1.0 - 0.25 / peak) / peak
        } else {
            1.0
        };
        let encode = |v: f32| srgb[((v * gain).clamp(0.0, 1.0) * 8192.0 + 0.5) as usize];
        *pixel = u32::from_be_bytes([255, encode(red), encode(green), encode(blue)]);
    }
}

#[test]
fn preview_highlights() {
    let codes = [0u16, 594, 668, 712, 769];
    let bytes: Vec<_> = codes
        .repeat(3)
        .into_iter()
        .flat_map(u16::to_le_bytes)
        .collect();
    let mut pixels = [0; 5];
    preview(&bytes, &mut pixels);
    assert_eq!(pixels.map(|p| p as u8), [0, 225, 240, 245, 249]);
}
