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
    if plan["version"] != 1
        || content["dynamic_range"] != "sdr"
        || output["owner"] != "receiver"
        || output["effect"] != "sdr_gain"
    {
        return Err("expected v1 receiver SDR gain plan".into());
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
        "stream=color_transfer,color_space,color_primaries:stream_side_data=side_data_type",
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
