// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use crate::formats::{evidence_map, field_map};
use crate::{AudioFormat, MediaPresentationFormat, ProbeError, SubtitleFormat, VideoFormat};
use chrono::{DateTime, Duration, SecondsFormat, Timelike, Utc};
use regex::Regex;
use serde_json::{Map, Value};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration as StdDuration, Instant};

const MAX_PROBE_OUTPUT_BYTES: usize = 2 * 1024 * 1024;

/// Run a child process without a shell, enforcing a wall-clock and output cap.
pub fn run_bounded_output(
    args: &[String],
    timeout: StdDuration,
    max_output_bytes: usize,
    merge_stderr: bool,
) -> Result<Vec<u8>, ProbeError> {
    let (program, rest) = args.split_first().ok_or_else(|| {
        ProbeError::Spawn(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "empty command",
        ))
    })?;
    let mut command = Command::new(program);
    command.args(rest).stdin(Stdio::null());
    let reader: Box<dyn Read + Send> = if merge_stderr {
        let (reader, writer) = os_pipe::pipe().map_err(ProbeError::Spawn)?;
        let stderr_writer = writer.try_clone().map_err(ProbeError::Spawn)?;
        command
            .stdout(Stdio::from(writer))
            .stderr(Stdio::from(stderr_writer));
        Box::new(reader)
    } else {
        command.stdout(Stdio::piped()).stderr(Stdio::null());
        // The child handle owns this pipe until spawn; read it immediately
        // after obtaining the child below.
        Box::new(std::io::empty())
    };
    let mut child = command.spawn().map_err(ProbeError::Spawn)?;
    // Close the parent's write ends so the merged output reader observes EOF
    // when the child closes its streams.
    drop(command);
    let reader: Box<dyn Read + Send> = if merge_stderr {
        reader
    } else {
        Box::new(child.stdout.take().expect("piped stdout"))
    };
    let (tx, rx) = mpsc::channel();
    let cap = max_output_bytes.saturating_add(1);
    thread::spawn(move || {
        let mut reader = reader.take(cap as u64);
        let mut buf = Vec::new();
        let r = reader.read_to_end(&mut buf);
        let _ = tx.send((buf, r));
    });
    let deadline = Instant::now() + timeout;
    let remaining = deadline.saturating_duration_since(Instant::now());
    let (output, result) = match rx.recv_timeout(remaining) {
        Ok(result) => result,
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(ProbeError::Timeout);
        }
    };
    if let Err(error) = result {
        let _ = child.kill();
        let _ = child.wait();
        return Err(ProbeError::Spawn(error));
    }
    if output.len() > max_output_bytes {
        let _ = child.kill();
        let _ = child.wait();
        return Err(ProbeError::OutputLimit);
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    let status = match child.wait_timeout(remaining) {
        Ok(status) => status,
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(ProbeError::Spawn(error));
        }
    };
    match status {
        Some(s) if s.success() => Ok(output),
        Some(_) => Err(ProbeError::NonzeroExit),
        None => {
            let _ = child.kill();
            let _ = child.wait();
            Err(ProbeError::Timeout)
        }
    }
}

trait ChildWaitTimeout {
    fn wait_timeout(
        &mut self,
        timeout: StdDuration,
    ) -> std::io::Result<Option<std::process::ExitStatus>>;
}
impl ChildWaitTimeout for std::process::Child {
    fn wait_timeout(
        &mut self,
        timeout: StdDuration,
    ) -> std::io::Result<Option<std::process::ExitStatus>> {
        let until = Instant::now() + timeout;
        loop {
            if let Some(s) = self.try_wait()? {
                return Ok(Some(s));
            }
            if Instant::now() >= until {
                return Ok(None);
            }
            thread::sleep(StdDuration::from_millis(3));
        }
    }
}

/// Return an exact RFC 6381 AV1 codec string when FFmpeg exposes a valid sequence header.
pub fn probe_av1_rfc6381_codec(path: impl AsRef<Path>, timeout: StdDuration) -> Option<String> {
    let ffmpeg = std::env::var("OZMA_FFMPEG").unwrap_or_else(|_| "ffmpeg".into());
    let args = vec![
        ffmpeg,
        "-hide_banner".into(),
        "-loglevel".into(),
        "verbose".into(),
        "-i".into(),
        path.as_ref().to_string_lossy().into_owned(),
        "-map".into(),
        "0:v:0".into(),
        "-c:v".into(),
        "copy".into(),
        "-bsf:v".into(),
        "trace_headers".into(),
        "-frames:v".into(),
        "1".into(),
        "-f".into(),
        "null".into(),
        "-".into(),
    ];
    let output = run_bounded_output(&args, timeout, 256 * 1024, true).ok()?;
    let text = String::from_utf8_lossy(&output);
    let value = |field: &str| field_value(&text, field);
    let profile = value("seq_profile")?;
    let level = value("seq_level_idx[0]")?;
    let mut tier = value("seq_tier[0]");
    let high = value("high_bitdepth")?;
    let mut twelve = value("twelve_bit");
    if tier.is_none() && level <= 7 {
        tier = Some(0);
    }
    if twelve.is_none() && high == 0 {
        twelve = Some(0);
    }
    let tier = tier?;
    if ![0, 1, 2].contains(&profile) || level > 23 || tier > 1 || high > 1 {
        return None;
    }
    let depth = if high == 1 && twelve == Some(1) {
        12
    } else if high == 1 {
        10
    } else {
        8
    };
    Some(format!(
        "av01.{profile}.{level:02}{}.{depth:02}",
        if tier == 1 { 'H' } else { 'M' },
    ))
}
fn field_value(text: &str, field: &str) -> Option<u32> {
    let escaped = regex::escape(field);
    let patterns = [
        format!(r"\b{escaped}\s+[^\n=]*=\s*(\d+)\s*="),
        format!(r"\b{escaped}\s+[01]+\s*=\s*(\d+)\b"),
        format!(r"\b{escaped}\s+[^\n=]*=\s*(\d+)\b"),
    ];
    for p in patterns {
        if let Ok(re) = Regex::new(&p) {
            if let Some(m) = re.captures(text).and_then(|x| x.get(1)) {
                return m.as_str().parse().ok();
            }
        }
    }
    None
}

pub(crate) fn parse_ffprobe_document(
    document: &Value,
    source_revision: &str,
    observed_at: DateTime<Utc>,
    evidence_ttl: Duration,
) -> Result<MediaPresentationFormat, ProbeError> {
    if evidence_ttl <= Duration::zero() {
        return Err(ProbeError::InvalidDuration);
    }
    let streams = document
        .get("streams")
        .and_then(Value::as_array)
        .ok_or(ProbeError::MissingStreams)?;
    // Python's datetime ISO serialization is microsecond-based. Normalize
    // chrono's nanosecond clock to the same precision for parity fixtures.
    let observed_at = observed_at
        .with_nanosecond(observed_at.timestamp_subsec_micros() * 1_000)
        .unwrap_or(observed_at);
    let observed = observed_at.to_rfc3339_opts(SecondsFormat::AutoSi, true);
    let expiry = observed_at + evidence_ttl;
    let expiry = expiry
        .with_nanosecond(expiry.timestamp_subsec_micros() * 1_000)
        .unwrap_or(expiry);
    let expires = expiry.to_rfc3339_opts(SecondsFormat::AutoSi, true);
    let mut stream_values: Vec<Value> = streams.to_vec();
    let mut idx = std::collections::HashMap::<i64, usize>::new();
    for (i, s) in stream_values.iter().enumerate() {
        if let Some(n) = get_i64(s, "index") {
            idx.insert(n, i);
        }
    }
    if let Some(frames) = document.get("frames").and_then(Value::as_array) {
        for frame in frames {
            let Some(si) = get_i64(frame, "stream_index") else {
                continue;
            };
            let Some(i) = idx.get(&si).copied() else {
                continue;
            };
            let Some(frame_sd) = frame.get("side_data_list").and_then(Value::as_array) else {
                continue;
            };
            let st = stream_values[i].as_object_mut().unwrap();
            let side = st
                .entry("side_data_list")
                .or_insert_with(|| Value::Array(vec![]))
                .as_array_mut()
                .unwrap();
            for item in frame_sd {
                let kind = item
                    .get("side_data_type")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if let Some(existing) = side
                    .iter_mut()
                    .find(|v| v.get("side_data_type").and_then(Value::as_str) == Some(kind))
                {
                    merge_json(existing, item);
                } else {
                    side.push(item.clone());
                }
            }
        }
    }
    let is_video = |s: &Value| {
        s.get("codec_type").and_then(Value::as_str) == Some("video")
            && get_i64(s.get("disposition").unwrap_or(&Value::Null), "attached_pic") != Some(1)
    };
    let videos: Vec<&Value> = stream_values.iter().filter(|s| is_video(s)).collect();
    let selected = videos
        .iter()
        .find(|s| get_i64(s.get("disposition").unwrap_or(&Value::Null), "default") == Some(1))
        .copied()
        .or_else(|| videos.first().copied());
    let video = selected.map(|s| parse_video(s, &observed, &expires));
    let mut audio_tracks = Vec::new();
    let mut subtitle_tracks = Vec::new();
    for s in &stream_values {
        let kind = s.get("codec_type").and_then(Value::as_str).unwrap_or("");
        let tags = s.get("tags").unwrap_or(&Value::Null);
        let d = s.get("disposition").unwrap_or(&Value::Null);
        if kind == "audio" {
            audio_tracks.push(parse_audio(s, tags, d, &observed, &expires));
        } else if kind == "subtitle" {
            subtitle_tracks.push(parse_subtitle(s, tags, d, &observed, &expires));
        }
    }
    let format = document.get("format").unwrap_or(&Value::Null);
    let container = format
        .get("format_name")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let duration_ms = format
        .get("duration")
        .and_then(as_ratio)
        .filter(|v| *v >= 0.0)
        .map(|v| (v * 1000.0) as u64);
    let values = field_map([
        (
            "container".into(),
            container.clone().map(Value::String).unwrap_or(Value::Null),
        ),
        (
            "duration_ms".into(),
            duration_ms.map(Value::from).unwrap_or(Value::Null),
        ),
    ]);
    Ok(MediaPresentationFormat {
        container,
        video,
        audio_tracks,
        subtitle_tracks,
        duration_ms,
        schema_version: 1,
        source_revision: Some(source_revision.into()),
        evidence: evidence_map(&values, &[], &observed, &expires),
    })
}

fn parse_video(s: &Value, observed: &str, expires: &str) -> VideoFormat {
    let side = s
        .get("side_data_list")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let find = |needle: &str| {
        side.iter().find(|v| {
            v.get("side_data_type")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_lowercase()
                .contains(needle)
        })
    };
    let mastering = find("mastering display").cloned();
    let light = find("content light").cloned();
    let dv = find("dovi");
    let pix = get_str(s, "pix_fmt");
    let width = get_u32(s, "width");
    let height = get_u32(s, "height");
    let fps = as_ratio(s.get("avg_frame_rate").unwrap_or(&Value::Null))
        .filter(|x| *x != 0.0)
        .or_else(|| as_ratio(s.get("r_frame_rate").unwrap_or(&Value::Null)));
    let explicit_depth = get_u32(s, "bits_per_raw_sample").filter(|v| *v > 0);
    let probed_depth = explicit_depth.or_else(|| pixel_depth(pix.as_deref()));
    let bit_depth = probed_depth.unwrap_or(8);
    let chroma = pixel_chroma(pix.as_deref());
    let raw_codec = get_str(s, "codec_name");
    let codec = raw_codec.clone().unwrap_or_else(|| "unknown".into());
    let transfer = get_str(s, "color_transfer");
    let dv_profile = get_num_opt(dv, "dv_profile").or_else(|| get_num_opt(dv, "profile"));
    let dv_level = get_num_opt(dv, "dv_level").or_else(|| get_num(s, "dv_level"));
    let dv_compat = get_num_opt(dv, "dv_bl_signal_compatibility_id")
        .or_else(|| get_num(s, "dv_bl_signal_compatibility_id"));
    let rpu = get_bool_opt(dv, "rpu_present").or_else(|| get_bool(s, "rpu_present"));
    let base = get_bool_opt(dv, "bl_present").or_else(|| get_bool(s, "bl_present"));
    let enhancement = get_bool_opt(dv, "el_present").or_else(|| get_bool(s, "el_present"));
    let hdr_format = if dv.is_some() && dv_profile.is_some() {
        Some("dolby_vision".into())
    } else if transfer.as_deref() == Some("smpte2084") && mastering.is_some() {
        Some("hdr10".into())
    } else {
        None
    };
    let sdr = hdr_format.is_none()
        && dv_profile.is_none()
        && mastering.is_none()
        && light.is_none()
        && transfer.as_deref().is_some_and(|v| {
            [
                "bt709",
                "gamma22",
                "gamma28",
                "smpte170m",
                "smpte240m",
                "iec61966-2-1",
            ]
            .contains(&v)
        });
    let hdr = if hdr_format.is_some() {
        Some(true)
    } else if sdr {
        Some(false)
    } else {
        None
    };
    let mut raw = Map::new();
    put(&mut raw, "codec", raw_codec.map(Value::String));
    put(&mut raw, "width", width.map(Value::from));
    put(&mut raw, "height", height.map(Value::from));
    put(&mut raw, "framerate", fps.map(Value::from));
    put(&mut raw, "bit_depth", probed_depth.map(Value::from));
    put(
        &mut raw,
        "chroma_subsampling",
        chroma.clone().map(Value::String),
    );
    put(
        &mut raw,
        "bitrate_bps",
        get_u64(s, "bit_rate").map(Value::from),
    );
    put(
        &mut raw,
        "profile",
        get_str(s, "profile").map(Value::String),
    );
    put(&mut raw, "level", get_num(s, "level").map(Value::from));
    put(&mut raw, "pixel_format", pix.clone().map(Value::String));
    put(
        &mut raw,
        "color_primaries",
        get_str(s, "color_primaries").map(Value::String),
    );
    put(
        &mut raw,
        "transfer_characteristics",
        transfer.clone().map(Value::String),
    );
    put(
        &mut raw,
        "matrix_coefficients",
        get_str(s, "color_space").map(Value::String),
    );
    put(
        &mut raw,
        "color_range",
        get_str(s, "color_range").map(Value::String),
    );
    put(
        &mut raw,
        "hdr_format",
        hdr_format.clone().map(Value::String),
    );
    put(&mut raw, "hdr", hdr.map(Value::Bool));
    put(
        &mut raw,
        "dolby_vision_profile",
        dv_profile.map(Value::from),
    );
    put(&mut raw, "dolby_vision_level", dv_level.map(Value::from));
    put(
        &mut raw,
        "dolby_vision_compatibility_id",
        dv_compat.map(Value::from),
    );
    put(&mut raw, "dolby_vision_rpu_present", rpu.map(Value::Bool));
    put(
        &mut raw,
        "dolby_vision_base_layer_present",
        base.map(Value::Bool),
    );
    put(
        &mut raw,
        "dolby_vision_enhancement_layer_present",
        enhancement.map(Value::Bool),
    );
    put(&mut raw, "mastering_display", mastering.clone());
    put(&mut raw, "content_light", light.clone());
    let inferred = if explicit_depth.is_none() && probed_depth.is_some() {
        vec!["hdr", "hdr_format", "chroma_subsampling", "bit_depth"]
    } else {
        vec!["hdr", "hdr_format", "chroma_subsampling"]
    };
    let evidence = evidence_map(&raw, &inferred, observed, expires);
    VideoFormat {
        codec,
        container: None,
        width: width.unwrap_or(0),
        height: height.unwrap_or(0),
        framerate: fps.unwrap_or(0.0),
        color_space: None,
        bit_depth,
        hdr,
        chroma_subsampling: chroma,
        bitrate_bps: get_u64(s, "bit_rate"),
        profile: get_str(s, "profile"),
        level: get_num(s, "level"),
        keyframe_interval: None,
        lossy: false,
        pixel_format: pix,
        color_primaries: get_str(s, "color_primaries"),
        transfer_characteristics: transfer,
        matrix_coefficients: get_str(s, "color_space"),
        color_range: get_str(s, "color_range"),
        hdr_format,
        dolby_vision_profile: dv_profile,
        dolby_vision_level: dv_level,
        dolby_vision_compatibility_id: dv_compat,
        dolby_vision_rpu_present: rpu,
        dolby_vision_base_layer_present: base,
        dolby_vision_enhancement_layer_present: enhancement,
        mastering_display: mastering,
        content_light: light,
        interlaced: None,
        frame_rate_mode: None,
        schema_version: 3,
        evidence,
    }
}

fn parse_audio(s: &Value, tags: &Value, d: &Value, observed: &str, expires: &str) -> AudioFormat {
    let sample_fmt = get_str(s, "sample_fmt");
    let depth = get_u32(s, "bits_per_raw_sample")
        .filter(|v| *v > 0)
        .or_else(|| sample_fmt.as_deref().and_then(sample_depth))
        .unwrap_or(16);
    let sample_type = sample_fmt.as_deref().and_then(sample_type);
    let default = get_i64(d, "default").map(|v| v != 0);
    let role = if get_i64(d, "comment").unwrap_or(0) != 0 {
        Some("commentary".into())
    } else {
        None
    };
    let idx = get_u64(s, "index");
    let raw_depth = get_u32(s, "bits_per_raw_sample")
        .filter(|v| *v > 0)
        .or_else(|| sample_fmt.as_deref().and_then(sample_depth));
    let mut raw = Map::new();
    for (name, val) in [
        ("codec", get_str(s, "codec_name").map(Value::String)),
        ("profile", get_str(s, "profile").map(Value::String)),
        ("sample_rate", get_u32(s, "sample_rate").map(Value::from)),
        ("channels", get_u32(s, "channels").map(Value::from)),
        ("bit_depth", raw_depth.map(Value::from)),
        ("sample_format", sample_type.clone().map(Value::String)),
        (
            "channel_layout",
            get_str(s, "channel_layout").map(Value::String),
        ),
        ("bitrate_bps", get_u64(s, "bit_rate").map(Value::from)),
        ("language", get_str(tags, "language").map(Value::String)),
        ("role", role.clone().map(Value::String)),
        ("default", default.map(Value::Bool)),
        ("stream_index", idx.map(Value::from)),
    ] {
        put(&mut raw, name, val)
    }
    let mut inf = vec!["sample_format", "bit_depth"];
    if role.is_some() {
        inf.push("role");
    }
    AudioFormat {
        codec: get_str(s, "codec_name").unwrap_or_else(|| "unknown".into()),
        container: None,
        sample_rate: get_u32(s, "sample_rate").unwrap_or(0),
        channels: get_u32(s, "channels").unwrap_or(0),
        bit_depth: depth,
        sample_format: sample_type,
        bitrate_bps: get_u64(s, "bit_rate"),
        frame_size: None,
        lossy: false,
        channel_layout: get_str(s, "channel_layout"),
        channel_map: vec![],
        profile: get_str(s, "profile"),
        language: get_str(tags, "language"),
        role,
        loudness_lufs: None,
        default,
        stream_index: idx,
        schema_version: 2,
        evidence: evidence_map(&raw, &inf, observed, expires),
    }
}
fn parse_subtitle(
    s: &Value,
    tags: &Value,
    d: &Value,
    observed: &str,
    expires: &str,
) -> SubtitleFormat {
    let codec = get_str(s, "codec_name");
    let kind = codec.as_deref().and_then(|c| {
        if ["dvd_subtitle", "dvb_subtitle", "hdmv_pgs_subtitle", "xsub"].contains(&c) {
            Some("image")
        } else if ["subrip", "srt", "ass", "ssa", "webvtt", "mov_text", "text"].contains(&c) {
            Some("text")
        } else {
            None
        }
    });
    let forced = get_i64(d, "forced").map(|v| v != 0);
    let hearing = get_i64(d, "hearing_impaired").map(|v| v != 0);
    let role = if forced == Some(true) {
        Some("forced".into())
    } else if hearing == Some(true) {
        Some("SDH".into())
    } else {
        None
    };
    let default = get_i64(d, "default").map(|v| v != 0);
    let idx = get_u64(s, "index");
    let mut raw = Map::new();
    for (n, v) in [
        ("codec", codec.clone().map(Value::String)),
        ("kind", kind.map(|v| Value::String(v.into()))),
        ("language", get_str(tags, "language").map(Value::String)),
        ("forced", forced.map(Value::Bool)),
        ("hearing_impaired", hearing.map(Value::Bool)),
        ("default", default.map(Value::Bool)),
        ("stream_index", idx.map(Value::from)),
        ("role", role.clone().map(Value::String)),
    ] {
        put(&mut raw, n, v)
    }
    SubtitleFormat {
        codec,
        kind: kind.map(str::to_owned),
        language: get_str(tags, "language"),
        role,
        forced,
        hearing_impaired: hearing,
        default,
        requires_burn_in: None,
        stream_index: idx,
        schema_version: 1,
        evidence: evidence_map(&raw, &["kind", "role"], observed, expires),
    }
}

pub fn probe_local_file(
    path: impl AsRef<Path>,
    ffprobe: Option<&Path>,
    timeout: StdDuration,
    evidence_ttl: Duration,
    now: Option<DateTime<Utc>>,
) -> Result<MediaPresentationFormat, ProbeError> {
    if timeout.is_zero() || evidence_ttl <= Duration::zero() {
        return Err(ProbeError::InvalidDuration);
    }
    let observed = now.unwrap_or_else(Utc::now);
    let path = path.as_ref();
    let before = fs::metadata(path).map_err(|_| ProbeError::SourceUnavailable)?;
    if !before.is_file() {
        return Err(ProbeError::NotRegularFile);
    }
    let ffprobe = ffprobe
        .map(Path::to_path_buf)
        .or_else(|| std::env::var_os("OZMA_FFPROBE").map(PathBuf::from))
        .unwrap_or_else(|| "ffprobe".into());
    let output = run_bounded_output(
        &[
            ffprobe.to_string_lossy().into_owned(),
            "-v".into(),
            "error".into(),
            "-show_streams".into(),
            "-show_format".into(),
            "-of".into(),
            "json".into(),
            path.to_string_lossy().into_owned(),
        ],
        timeout,
        MAX_PROBE_OUTPUT_BYTES,
        false,
    )?;
    let document: Value = serde_json::from_slice(&output).map_err(ProbeError::InvalidJson)?;
    if !document.is_object() {
        return Err(ProbeError::InvalidDocument);
    }
    let mut doc = document;
    if let Some(streams) = doc.get("streams").and_then(Value::as_array) {
        let video_i = streams
            .iter()
            .filter(|s| {
                s.get("codec_type").and_then(Value::as_str) == Some("video")
                    && get_i64(s.get("disposition").unwrap_or(&Value::Null), "attached_pic")
                        != Some(1)
            })
            .enumerate()
            .find(|(_, s)| {
                get_i64(s.get("disposition").unwrap_or(&Value::Null), "default") == Some(1)
            })
            .map(|(n, _)| n)
            .or_else(|| {
                streams
                    .iter()
                    .filter(|s| {
                        s.get("codec_type").and_then(Value::as_str) == Some("video")
                            && get_i64(s.get("disposition").unwrap_or(&Value::Null), "attached_pic")
                                != Some(1)
                    })
                    .enumerate()
                    .next()
                    .map(|(n, _)| n)
            });
        if let Some(index) = video_i {
            let frame = run_bounded_output(
                &[
                    ffprobe.to_string_lossy().into_owned(),
                    "-v".into(),
                    "error".into(),
                    "-select_streams".into(),
                    format!("v:{index}"),
                    "-show_frames".into(),
                    "-read_intervals".into(),
                    "%+#1".into(),
                    "-show_entries".into(),
                    "frame=stream_index,side_data_list".into(),
                    "-of".into(),
                    "json".into(),
                    path.to_string_lossy().into_owned(),
                ],
                timeout,
                MAX_PROBE_OUTPUT_BYTES,
                false,
            )?;
            let f: Value = serde_json::from_slice(&frame).map_err(ProbeError::InvalidJson)?;
            doc["frames"] = f.get("frames").cloned().unwrap_or(Value::Array(vec![]));
        }
    }
    let after = fs::metadata(path).map_err(|_| ProbeError::SourceUnavailable)?;
    if before.len() != after.len() || before.modified().ok() != after.modified().ok() {
        return Err(ProbeError::SourceChanged);
    }
    let modified = after
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let revision = format!("size:{}:mtime_ns:{}", after.len(), modified);
    parse_ffprobe_document(&doc, &revision, observed, evidence_ttl)
}

fn merge_json(dst: &mut Value, src: &Value) {
    if let (Some(d), Some(s)) = (dst.as_object_mut(), src.as_object()) {
        for (k, v) in s {
            d.insert(k.clone(), v.clone());
        }
    }
}
fn put(m: &mut Map<String, Value>, k: &str, v: Option<Value>) {
    if let Some(v) = v {
        m.insert(k.into(), v);
    }
}
fn get_str(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(str::to_owned)
}
fn get_i64(v: &Value, k: &str) -> Option<i64> {
    v.get(k).and_then(|x| {
        x.as_i64()
            .or_else(|| x.as_f64().map(|v| v as i64))
            .or_else(|| x.as_bool().map(i64::from))
            .or_else(|| x.as_str()?.parse().ok())
    })
}
fn get_u64(v: &Value, k: &str) -> Option<u64> {
    v.get(k)
        .and_then(|x| x.as_u64().or_else(|| x.as_str()?.parse().ok()))
}
fn get_u32(v: &Value, k: &str) -> Option<u32> {
    get_u64(v, k).and_then(|x| u32::try_from(x).ok())
}
fn get_num(v: &Value, k: &str) -> Option<i64> {
    get_i64(v, k)
}
fn get_num_opt(v: Option<&Value>, k: &str) -> Option<i64> {
    get_i64(v?, k)
}
fn get_bool(v: &Value, k: &str) -> Option<bool> {
    let x = v.get(k)?;
    if let Some(b) = x.as_bool() {
        Some(b)
    } else if let Some(i) = x.as_i64() {
        if i == 0 || i == 1 {
            Some(i == 1)
        } else {
            None
        }
    } else if let Some(s) = x.as_str() {
        match s.trim().to_ascii_lowercase().as_str() {
            "true" | "yes" | "1" => Some(true),
            "false" | "no" | "0" => Some(false),
            _ => None,
        }
    } else {
        None
    }
}
fn get_bool_opt(v: Option<&Value>, k: &str) -> Option<bool> {
    get_bool(v?, k)
}
fn as_ratio(v: &Value) -> Option<f64> {
    let s = if let Some(x) = v.as_str() {
        x.to_owned()
    } else {
        v.as_f64()?.to_string()
    };
    if let Some((a, b)) = s.split_once('/') {
        let x: f64 = a.parse().ok()?;
        let y: f64 = b.parse().ok()?;
        if y == 0.0 {
            None
        } else {
            Some(x / y)
        }
    } else {
        s.parse().ok()
    }
}
fn pixel_depth(s: Option<&str>) -> Option<u32> {
    let s = s?;
    let re = Regex::new(r"p(\d+)(?:le|be)?$").ok()?;
    if let Some(c) = re.captures(s) {
        return c[1].parse().ok();
    }
    if s.ends_with("24le") || s.ends_with("24be") {
        return Some(8);
    }
    if s.ends_with("48le") || s.ends_with("48be") || s.ends_with("64le") || s.ends_with("64be") {
        return Some(16);
    }
    if ["yuv420p", "yuv422p", "yuv444p", "yuvj"]
        .iter()
        .any(|p| s.starts_with(p))
    {
        return Some(8);
    }
    None
}
fn pixel_chroma(s: Option<&str>) -> Option<String> {
    let s = s?;
    for (p, c) in [
        ("yuv420", "4:2:0"),
        ("yuvj420", "4:2:0"),
        ("yuv422", "4:2:2"),
        ("yuvj422", "4:2:2"),
        ("yuv444", "4:4:4"),
        ("yuvj444", "4:4:4"),
    ] {
        if s.starts_with(p) {
            return Some(c.into());
        }
    }
    None
}
fn sample_depth(s: &str) -> Option<u32> {
    let re = Regex::new(r"(\d+)").ok()?;
    if let Some(c) = re.captures(s) {
        return c[1].parse().ok();
    }
    if s.starts_with("u8") {
        Some(8)
    } else if s.starts_with("flt") {
        Some(32)
    } else if s.starts_with("dbl") {
        Some(64)
    } else {
        None
    }
}
fn sample_type(s: &str) -> Option<String> {
    if s.starts_with("flt") || s.starts_with("dbl") {
        Some("float".into())
    } else if s.starts_with('s') || s.starts_with('u') {
        Some("int".into())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::parse_ffprobe_document;
    use super::{field_value, run_bounded_output};
    use chrono::{Duration, TimeZone, Utc};
    use serde_json::Value;
    use std::time::Duration as StdDuration;

    #[test]
    fn accepts_both_ffmpeg_trace_header_layouts() {
        let text="seq_profile 000 = 0\nseq_level_idx[0] 01010 = 10\nseq_tier[0] 0 = 0\nhigh_bitdepth 0 = 0\ntwelve_bit 0 = 0";
        assert_eq!(field_value(text, "seq_profile"), Some(0));
        assert_eq!(field_value(text, "seq_level_idx[0]"), Some(10));
        assert_eq!(field_value(text, "seq_tier[0]"), Some(0));
        assert_eq!(field_value(text, "high_bitdepth"), Some(0));
        let newer="seq_profile = 0 = 000\nseq_level_idx[0] = 10 = 01010\nseq_tier[0] = 0 = 0\nhigh_bitdepth = 0 = 0\ntwelve_bit = 0 = 0";
        assert_eq!(field_value(newer, "seq_level_idx[0]"), Some(10));
    }

    #[test]
    fn ffprobe_presentation_matches_the_python_golden_fixture() {
        let doc: Value =
            serde_json::from_str(include_str!("../tests/fixtures/hdr_tracks.json")).unwrap();
        let expected: Value =
            serde_json::from_str(include_str!("../tests/fixtures/hdr_tracks.expected.json"))
                .unwrap();
        let observed = Utc.with_ymd_and_hms(2026, 12, 12, 10, 0, 0).unwrap();
        let actual = parse_ffprobe_document(&doc, "rev-1", observed, Duration::hours(1))
            .unwrap()
            .to_dict();
        assert_eq!(actual, expected);
    }

    #[test]
    fn frame_hdr_side_data_merges_and_dolby_vision_flags_remain_explicit() {
        let doc:Value=serde_json::from_str(r#"{
          "streams":[{"index":0,"codec_type":"video","codec_name":"hevc","color_transfer":"smpte2084",
            "side_data_list":[{"side_data_type":"Mastering display metadata","red_x":"34000/50000"}]}],
          "frames":[{"stream_index":0,"side_data_list":[
            {"side_data_type":"Mastering display metadata","max_luminance":"10000000/10000"},
            {"side_data_type":"Content light level metadata","max_content":1000,"max_average":400}]}]
        }"#).unwrap();
        let now = Utc.with_ymd_and_hms(2026, 12, 12, 10, 0, 0).unwrap();
        let video = parse_ffprobe_document(&doc, "hdr-frame", now, Duration::hours(24))
            .unwrap()
            .video
            .unwrap();
        assert_eq!(video.hdr_format.as_deref(), Some("hdr10"));
        assert_eq!(
            video.mastering_display.as_ref().unwrap()["red_x"],
            "34000/50000"
        );
        assert_eq!(
            video.mastering_display.as_ref().unwrap()["max_luminance"],
            "10000000/10000"
        );
        assert_eq!(video.content_light.unwrap()["max_average"], 400);

        let dv:Value=serde_json::from_str(r#"{"streams":[{"codec_type":"video","codec_name":"hevc",
          "side_data_list":[{"side_data_type":"DOVI configuration record","dv_profile":5,"dv_level":4,
            "dv_bl_signal_compatibility_id":0,"rpu_present":"1","bl_present":true,"el_present":"0"}]}]}"#).unwrap();
        let video = parse_ffprobe_document(&dv, "dv", now, Duration::hours(24))
            .unwrap()
            .video
            .unwrap();
        assert_eq!(video.hdr_format.as_deref(), Some("dolby_vision"));
        assert_eq!(video.dolby_vision_rpu_present, Some(true));
        assert_eq!(video.dolby_vision_base_layer_present, Some(true));
        assert_eq!(video.dolby_vision_enhancement_layer_present, Some(false));
    }

    #[test]
    fn hdr_is_unknown_without_evidence_and_known_sdr_is_inferred() {
        let now = Utc.with_ymd_and_hms(2026, 12, 12, 10, 0, 0).unwrap();
        let unknown:Value=serde_json::from_str(r#"{"streams":[{"codec_type":"video","codec_name":"hevc","color_transfer":"smpte2084"}]}"#).unwrap();
        let video = parse_ffprobe_document(&unknown, "unknown", now, Duration::hours(24))
            .unwrap()
            .video
            .unwrap();
        assert_eq!(video.hdr, None);
        let sdr: Value = serde_json::from_str(
            r#"{"streams":[{"codec_type":"video","codec_name":"h264","color_transfer":"bt709"}]}"#,
        )
        .unwrap();
        let video = parse_ffprobe_document(&sdr, "sdr", now, Duration::hours(24))
            .unwrap()
            .video
            .unwrap();
        assert_eq!(video.hdr, Some(false));
    }

    #[cfg(unix)]
    fn executable(dir: &std::path::Path, name: &str, script: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/usr/bin/python3\n{script}\n")).unwrap();
        let mut permissions = std::fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&path, permissions).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn bounded_process_enforces_exit_deadline_and_output_limit() {
        let dir = tempfile::tempdir().unwrap();
        let ok = executable(
            dir.path(),
            "ok.py",
            "import sys; sys.stdout.write('bounded-ok\\n')",
        );
        let args = vec![ok.to_string_lossy().into_owned()];
        assert_eq!(
            run_bounded_output(&args, StdDuration::from_secs(2), 64, false).unwrap(),
            b"bounded-ok\n"
        );
        let merged = executable(
            dir.path(),
            "merged.py",
            "import sys; sys.stdout.write('out'); sys.stdout.flush(); sys.stderr.write('err')",
        );
        assert_eq!(
            run_bounded_output(
                &[merged.to_string_lossy().into_owned()],
                StdDuration::from_secs(2),
                64,
                true
            )
            .unwrap(),
            b"outerr"
        );
        let failed = executable(dir.path(), "failed.py", "raise SystemExit(7)");
        let failure = run_bounded_output(
            &[failed.to_string_lossy().into_owned()],
            StdDuration::from_secs(2),
            64,
            false,
        )
        .unwrap_err();
        assert!(matches!(&failure, crate::ProbeError::NonzeroExit));
        assert_eq!(
            failure.to_string(),
            "ffprobe could not inspect the media source."
        );
        let slow = executable(dir.path(), "slow.py", "import time; time.sleep(2)");
        let timeout = run_bounded_output(
            &[slow.to_string_lossy().into_owned()],
            StdDuration::from_millis(40),
            64,
            false,
        )
        .unwrap_err();
        assert!(matches!(&timeout, crate::ProbeError::Timeout));
        assert_eq!(timeout.to_string(), "Subprocess exceeded its time limit.");
        let large = executable(
            dir.path(),
            "large.py",
            "import sys; sys.stdout.buffer.write(b'x'*65)",
        );
        let limit = run_bounded_output(
            &[large.to_string_lossy().into_owned()],
            StdDuration::from_secs(2),
            64,
            false,
        )
        .unwrap_err();
        assert!(matches!(&limit, crate::ProbeError::OutputLimit));
        assert_eq!(
            limit.to_string(),
            "Subprocess response exceeded the size limit."
        );
    }
}
