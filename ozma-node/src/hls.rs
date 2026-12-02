// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Local HLS pipeline: a [`CaptureSource`] → ffmpeg `rawvideo` → HLS.
//!
//! This is the controller-compatibility stream path. The Python controller
//! proxies `GET /stream/{file}` from a node's API port without credentials
//! (`controller/api.py::stream_hls_proxy`), so the node serves the HLS output
//! directory verbatim and unauthenticated. That is media, not control: input,
//! power, and the native API stay behind the bearer guard and the controller's
//! own authorization.
//!
//! The pipeline is deliberately small and honest:
//!
//! * ffmpeg reads packed RGB24 frames from stdin and writes a rolling HLS
//!   playlist (`stream.m3u8`) plus `seg_%05d.ts` segments.
//! * [`HlsConfig::validate`] rejects values ffmpeg would misinterpret.
//! * `rgb24`, `bgra`, `mjpeg`, `yuyv`, and `nv12` sources are accepted. BGRA,
//!   MJPEG, YUYV, and NV12 are converted to packed RGB24 before they are fed to
//!   ffmpeg, so a V4L2 device that negotiates any of those layouts can drive
//!   HLS. P010 is passed through byte-for-byte as `p010le`.
//! * Compressed H.264/HEVC/AV1 capture streams are copied into HLS when the
//!   configured encoder targets the same codec family. A mismatched target
//!   decodes and re-encodes through the same bitstream input. AV1 copy uses
//!   fragmented-MP4 segments because mpegts treats AV1 as private data.
//!   Timestamps for HEVC copy are assigned from the access-unit index at the
//!   configured `fps`; H.264/AV1 keep the parser's timestamps. Segment
//!   boundaries follow the source's real keyframes, and a source with no
//!   keyframes writes no playlist rather than a fabricated one. Other layouts
//!   remain a typed refusal rather than being mislabelled as raw pixels.
//! * Audio is opt-in (`HlsConfig::audio`): a PulseAudio/PipeWire monitor is a
//!   second ffmpeg input muxed as AAC alongside the video. Video-only remains
//!   the default, and no silence is ever synthesized.
//! * A source whose frame size changes (a guest reset or display mode switch)
//!   restarts ffmpeg with the new `-s WxH` instead of failing. The new
//!   generation appends to the existing playlist with
//!   `-hls_flags delete_segments+append_list+discont_start`, so old segments
//!   stay playable and the switch is marked as an HLS discontinuity. This is
//!   only automatic when [`HlsConfig::width`]/[`HlsConfig::height`] are unset;
//!   explicitly pinned dimensions are a contract, and a mismatched frame is a
//!   typed [`HlsError::FrameDimensions`] failure (no silent scaling).
//! * [`HlsStatus`] reports `running` only after the manifest exists. A spawned
//!   ffmpeg whose playlist has not been written yet is `failed`, not a success.
//!
//! This is not WebRTC and it is not the native session plane. It is the
//! temporary compatibility surface described in
//! `docs/rust-reconciliation-plan.md` §3 Phase 2.

use std::collections::BTreeSet;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use axum::Router;
use bytes::Bytes;
use ozma_media::{CaptureSource, Frame, FrameFormat, MediaError, PixelFormat};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, oneshot, Notify};
use tokio::task::JoinHandle;
use tower_http::services::ServeDir;
use tracing::warn;

/// Default HLS segment duration in seconds.
pub const DEFAULT_SEGMENT_SECONDS: f32 = 1.0;
/// Default number of playlist entries.
pub const DEFAULT_PLAYLIST_SIZE: u32 = 4;
/// Default capture/encode frame rate.
pub const DEFAULT_FPS: u32 = 30;
/// Default video bitrate in kbps (4 Mbps).
pub const DEFAULT_BITRATE_KBPS: u32 = 4_000;
/// Default AAC bitrate for opt-in HLS audio, in kbps.
pub const DEFAULT_AUDIO_BITRATE_KBPS: u32 = 128;
/// Smallest accepted HLS audio bitrate, in kbps.
pub const MIN_AUDIO_BITRATE_KBPS: u32 = 8;
/// Largest accepted HLS audio bitrate, in kbps.
pub const MAX_AUDIO_BITRATE_KBPS: u32 = 512;
/// Exact ffmpeg audio encoder used for HLS audio.
pub const HLS_AUDIO_ENCODER: &str = "aac";
/// Largest error string retained for `/api/v1/connection`.
const MAX_STATUS_ERROR_CHARS: usize = 512;

/// Upper bound on reaping a killed ffmpeg generation.
const CHILD_EXIT_TIMEOUT: Duration = Duration::from_secs(2);

/// Largest GOP value ffmpeg accepts for `-g`/`-keyint_min`.
///
/// Both are signed 32-bit `AVCodecContext` options, so a larger value would
/// make ffmpeg reject the whole argv.
const MAX_GOP_FRAMES: u32 = i32::MAX as u32;

/// Encoded HLS bit depth / chroma layout.
///
/// The default is the historical SDR 8-bit 4:2:0 path. `P010` is the optional
/// 10-bit path: software HEVC/AV1 emit `yuv420p10le`, NVENC HEVC emits
/// `p010le`, and VAAPI HEVC uploads `p010` surfaces. H.264, MJPEG, QSV, and
/// V4L2M2M are rejected for `P010` with [`HlsError::UnsupportedPixelFormat`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum HlsPixelFormat {
    /// SDR 8-bit 4:2:0 (`yuv420p` / VAAPI `nv12`).
    #[default]
    Yuv420p,
    /// 10-bit 4:2:0 (`yuv420p10le` / VAAPI `p010` / NVENC `p010le`).
    P010,
}

impl HlsPixelFormat {
    /// Stable CLI/config name (`yuv420p` or `p010`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Yuv420p => "yuv420p",
            Self::P010 => "p010",
        }
    }

    /// True for the 10-bit target.
    pub fn is_10bit(self) -> bool {
        matches!(self, Self::P010)
    }

    /// Parse an operator/CLI pixel format.
    pub fn parse(value: &str) -> Result<Self, HlsError> {
        match value.trim().to_ascii_lowercase().as_str() {
            "yuv420p" | "8bit" | "8-bit" | "sdr" => Ok(Self::Yuv420p),
            "p010" | "p010le" | "10bit" | "10-bit" | "hdr" => Ok(Self::P010),
            other => Err(HlsError::InvalidConfig(format!(
                "unsupported HLS pixel format `{other}`; expected yuv420p or p010"
            ))),
        }
    }
}

impl std::fmt::Display for HlsPixelFormat {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Effective ffmpeg color metadata for one HLS generation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HlsColorMetadata {
    /// `-color_primaries` value.
    pub primaries: Option<String>,
    /// `-color_trc` value.
    pub transfer: Option<String>,
    /// `-colorspace` value.
    pub matrix: Option<String>,
}

/// ffmpeg color-primary names accepted on the HLS path.
const COLOR_PRIMARIES: &[&str] = &[
    "bt709",
    "bt470m",
    "bt470bg",
    "smpte170m",
    "smpte240m",
    "film",
    "bt2020",
    "smpte428",
    "smpte431",
    "smpte432",
    "jedec-p22",
    "ebu3213",
];

/// ffmpeg transfer-characteristic names accepted on the HLS path.
const COLOR_TRANSFERS: &[&str] = &[
    "bt709",
    "gamma22",
    "gamma28",
    "smpte170m",
    "smpte240m",
    "linear",
    "log",
    "log-sqrt",
    "iec61966-2-1",
    "bt1361",
    "iec61966-2-4",
    "bt2020-10",
    "bt2020-12",
    "smpte2084",
    "smpte428",
    "arib-std-b67",
];

/// ffmpeg color-matrix names accepted on the HLS path.
const COLOR_MATRICES: &[&str] = &[
    "rgb",
    "bt709",
    "fcc",
    "bt470bg",
    "smpte170m",
    "smpte240m",
    "ycgco",
    "bt2020nc",
    "bt2020c",
    "smpte2085",
    "chroma-derived-nc",
    "chroma-derived-c",
    "ictcp",
];

fn validate_color_option(
    flag: &str,
    value: Option<&str>,
    allowed: &[&str],
) -> Result<(), HlsError> {
    let Some(value) = value else {
        return Ok(());
    };
    let normalized = value.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return Err(HlsError::InvalidConfig(format!("{flag} must not be empty")));
    }
    if allowed.contains(&normalized.as_str()) {
        Ok(())
    } else {
        Err(HlsError::InvalidConfig(format!(
            "{flag} `{value}` is not a recognized ffmpeg color value; expected one of {}",
            allowed.join(", ")
        )))
    }
}

/// H.273 / AV1 numeric code for a validated primaries name.
fn color_primaries_code(value: &str) -> Option<u8> {
    Some(match value {
        "bt709" => 1,
        "bt470m" => 4,
        "bt470bg" => 5,
        "smpte170m" => 6,
        "smpte240m" => 7,
        "film" => 8,
        "bt2020" => 9,
        "smpte428" => 10,
        "smpte431" => 11,
        "smpte432" => 12,
        "jedec-p22" | "ebu3213" => 22,
        _ => return None,
    })
}

/// H.273 / AV1 numeric code for a validated transfer name.
fn color_transfer_code(value: &str) -> Option<u8> {
    Some(match value {
        "bt709" => 1,
        "gamma22" => 4,
        "gamma28" => 5,
        "smpte170m" => 6,
        "smpte240m" => 7,
        "linear" => 8,
        "log" => 9,
        "log-sqrt" => 10,
        "iec61966-2-1" => 11,
        "bt1361" => 12,
        "iec61966-2-4" => 13,
        "bt2020-10" => 14,
        "bt2020-12" => 15,
        "smpte2084" => 16,
        "smpte428" => 17,
        "arib-std-b67" => 18,
        _ => return None,
    })
}

/// H.273 / AV1 numeric code for a validated matrix name.
fn color_matrix_code(value: &str) -> Option<u8> {
    Some(match value {
        "rgb" => 0,
        "bt709" => 1,
        "fcc" => 4,
        "bt470bg" => 5,
        "smpte170m" => 6,
        "smpte240m" => 7,
        "ycgco" => 8,
        "bt2020nc" => 9,
        "bt2020c" => 10,
        "smpte2085" => 11,
        "chroma-derived-nc" => 12,
        "chroma-derived-c" => 13,
        "ictcp" => 14,
        _ => return None,
    })
}

/// Bitstream filter that makes color metadata survive MPEG-TS HLS muxing.
///
/// ffmpeg's `hls` muxer/MPEG-TS path does not reliably carry the encoder VUI
/// for HEVC/AV1, so `ffprobe` reported `unknown` primaries/transfer even though
/// `-color_primaries`/`-color_trc` were set. Rewriting the sequence header with
/// `hevc_metadata`/`av1_metadata` preserves the same validated values.
fn color_bitstream_filter(config: &HlsConfig) -> Option<String> {
    let color = config.color_metadata();
    let (filter, primaries_key) = match config.video_encoder {
        HlsEncoder::Hevc | HlsEncoder::VaapiHevc | HlsEncoder::NvencHevc => {
            ("hevc_metadata", "colour_primaries")
        }
        HlsEncoder::Av1Svt | HlsEncoder::Av1Aom | HlsEncoder::Av1Rav1e => {
            ("av1_metadata", "color_primaries")
        }
        _ => return None,
    };
    let mut options = Vec::new();
    if let Some(code) = color.primaries.as_deref().and_then(color_primaries_code) {
        options.push(format!("{primaries_key}={code}"));
    }
    if let Some(code) = color.transfer.as_deref().and_then(color_transfer_code) {
        options.push(format!("transfer_characteristics={code}"));
    }
    if let Some(code) = color.matrix.as_deref().and_then(color_matrix_code) {
        options.push(format!("matrix_coefficients={code}"));
    }
    (!options.is_empty()).then(|| format!("{filter}={}", options.join(":")))
}

/// Video encoder used by the HLS ffmpeg pipeline.
///
/// The software variants are the historical path. The hardware variants name
/// the exact ffmpeg encoder and carry the honest upload/device options the raw
/// RGB24 stdin path needs. They are never assumed to work: a hardware request
/// is only started after an injected [`EncoderProbe`] confirms that ffmpeg
/// advertises the encoder (see [`HlsController`] and [`HlsPipeline`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum HlsEncoder {
    /// Software H.264 through `libx264` (the historical default).
    #[default]
    H264,
    /// Software HEVC through `libx265`.
    Hevc,
    /// Software AV1 through `libsvtav1`.
    Av1Svt,
    /// Software AV1 through `libaom-av1`.
    Av1Aom,
    /// Software AV1 through `librav1e`.
    Av1Rav1e,
    /// Motion JPEG through `mjpeg`.
    Mjpeg,
    /// VAAPI H.264 through `h264_vaapi` (uploads nv12 frames).
    VaapiH264,
    /// VAAPI HEVC through `hevc_vaapi` (uploads nv12 frames).
    VaapiHevc,
    /// NVENC H.264 through `h264_nvenc`.
    NvencH264,
    /// NVENC HEVC through `hevc_nvenc`.
    NvencHevc,
    /// Intel QSV H.264 through `h264_qsv`.
    QsvH264,
    /// Intel QSV HEVC through `hevc_qsv`.
    QsvHevc,
    /// V4L2 memory-to-memory H.264 through `h264_v4l2m2m`.
    V4l2m2mH264,
    /// V4L2 memory-to-memory HEVC through `hevc_v4l2m2m`.
    V4l2m2mHevc,
}

/// Video codec family a hardware `hw_accel` alias can be paired with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HwCodec {
    H264,
    Hevc,
}

/// Public encoded video codec family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HlsCodec {
    /// H.264/AVC.
    H264,
    /// HEVC/H.265.
    Hevc,
    /// AV1.
    Av1,
}

/// A compressed capture stream that can be copied into HLS without decoding.
///
/// V4L2 devices can deliver H.264/HEVC access units (and some pipelines deliver
/// AV1 OBUs) as the captured payload. When the configured encoder targets the
/// same codec family, the feeder writes those bytes to ffmpeg unchanged and
/// ffmpeg only muxes them (`-c:v copy`). A different target is decoded and
/// re-encoded by ffmpeg through the same raw bitstream input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CompressedCodec {
    H264,
    Hevc,
    Av1,
}

impl CompressedCodec {
    fn from_pixel_format(format: PixelFormat) -> Option<Self> {
        match format {
            PixelFormat::H264 => Some(Self::H264),
            PixelFormat::Hevc => Some(Self::Hevc),
            PixelFormat::Av1 => Some(Self::Av1),
            _ => None,
        }
    }

    /// ffmpeg input demuxer for this byte stream.
    ///
    /// V4L2 AV1 is the low-overhead OBU format, which ffmpeg names `obu`.
    fn demuxer(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::Hevc => "hevc",
            Self::Av1 => "obu",
        }
    }

    /// True when `encoder` produces this codec, so a copy needs no transcode.
    fn matches_encoder(self, encoder: HlsEncoder) -> bool {
        match self {
            Self::H264 => matches!(
                encoder,
                HlsEncoder::H264
                    | HlsEncoder::VaapiH264
                    | HlsEncoder::NvencH264
                    | HlsEncoder::QsvH264
                    | HlsEncoder::V4l2m2mH264
            ),
            Self::Hevc => matches!(
                encoder,
                HlsEncoder::Hevc
                    | HlsEncoder::VaapiHevc
                    | HlsEncoder::NvencHevc
                    | HlsEncoder::QsvHevc
                    | HlsEncoder::V4l2m2mHevc
            ),
            Self::Av1 => matches!(
                encoder,
                HlsEncoder::Av1Svt | HlsEncoder::Av1Aom | HlsEncoder::Av1Rav1e
            ),
        }
    }

    /// AV1 is carried in fragmented MP4 segments; mpegts muxes it as opaque
    /// private data that players and `ffprobe` cannot decode.
    fn uses_fmp4(self) -> bool {
        matches!(self, Self::Av1)
    }
}

impl HlsEncoder {
    /// Every encoder this pipeline supports, in preference order.
    pub const ALL: [Self; 14] = [
        Self::H264,
        Self::Hevc,
        Self::Av1Svt,
        Self::Av1Aom,
        Self::Av1Rav1e,
        Self::Mjpeg,
        Self::VaapiH264,
        Self::VaapiHevc,
        Self::NvencH264,
        Self::NvencHevc,
        Self::QsvH264,
        Self::QsvHevc,
        Self::V4l2m2mH264,
        Self::V4l2m2mHevc,
    ];

    /// The exact `ffmpeg -c:v` value.
    pub fn ffmpeg_name(self) -> &'static str {
        match self {
            Self::H264 => "libx264",
            Self::Hevc => "libx265",
            Self::Av1Svt => "libsvtav1",
            Self::Av1Aom => "libaom-av1",
            Self::Av1Rav1e => "librav1e",
            Self::Mjpeg => "mjpeg",
            Self::VaapiH264 => "h264_vaapi",
            Self::VaapiHevc => "hevc_vaapi",
            Self::NvencH264 => "h264_nvenc",
            Self::NvencHevc => "hevc_nvenc",
            Self::QsvH264 => "h264_qsv",
            Self::QsvHevc => "hevc_qsv",
            Self::V4l2m2mH264 => "h264_v4l2m2m",
            Self::V4l2m2mHevc => "hevc_v4l2m2m",
        }
    }

    /// True for every backend that needs a GPU/V4L2 encoder device.
    pub fn is_hardware(self) -> bool {
        !matches!(
            self,
            Self::H264 | Self::Hevc | Self::Av1Svt | Self::Av1Aom | Self::Av1Rav1e | Self::Mjpeg
        )
    }

    /// Encoded video codec family this encoder produces.
    ///
    /// The live `/video` path uses this to keep the requested codec while
    /// inheriting the configured hardware/software backend.
    pub fn codec_family(self) -> Option<HlsCodec> {
        match self {
            Self::H264 | Self::VaapiH264 | Self::NvencH264 | Self::QsvH264 | Self::V4l2m2mH264 => {
                Some(HlsCodec::H264)
            }
            Self::Hevc | Self::VaapiHevc | Self::NvencHevc | Self::QsvHevc | Self::V4l2m2mHevc => {
                Some(HlsCodec::Hevc)
            }
            Self::Av1Svt | Self::Av1Aom | Self::Av1Rav1e => Some(HlsCodec::Av1),
            Self::Mjpeg => None,
        }
    }

    /// Software encoder for a codec family.
    ///
    /// AV1 has three software implementations. [`Self::Av1Svt`] is the
    /// preferred name; callers that must prove availability should try
    /// [`Self::Av1Svt`], [`Self::Av1Aom`], then [`Self::Av1Rav1e`].
    pub fn software_for_codec(codec: HlsCodec) -> Self {
        match codec {
            HlsCodec::H264 => Self::H264,
            HlsCodec::Hevc => Self::Hevc,
            HlsCodec::Av1 => Self::Av1Svt,
        }
    }

    /// True when this encoder requires a VAAPI render node.
    pub fn is_vaapi(self) -> bool {
        matches!(self, Self::VaapiH264 | Self::VaapiHevc)
    }

    /// True when this encoder is an NVIDIA NVENC wrapper (`-gpu` capable).
    pub fn is_nvenc(self) -> bool {
        matches!(self, Self::NvencH264 | Self::NvencHevc)
    }

    /// Stable hardware-backend label (`vaapi`, `nvenc`, `qsv`, `v4l2m2m`).
    pub fn backend_label(self) -> &'static str {
        match self {
            Self::VaapiH264 | Self::VaapiHevc => "vaapi",
            Self::NvencH264 | Self::NvencHevc => "nvenc",
            Self::QsvH264 | Self::QsvHevc => "qsv",
            Self::V4l2m2mH264 | Self::V4l2m2mHevc => "v4l2m2m",
            _ => "software",
        }
    }

    /// The software encoder with the same codec family, when this is hardware.
    ///
    /// Only H.264/HEVC have a matching software encoder in this pipeline. A
    /// caller must opt in explicitly (see
    /// [`HlsController::restart_with_encoder_fallback`]); this method never
    /// changes a selection on its own.
    pub fn software_fallback(self) -> Option<Self> {
        match self {
            Self::VaapiH264 | Self::NvencH264 | Self::QsvH264 | Self::V4l2m2mH264 => {
                Some(Self::H264)
            }
            Self::VaapiHevc | Self::NvencHevc | Self::QsvHevc | Self::V4l2m2mHevc => {
                Some(Self::Hevc)
            }
            _ => None,
        }
    }

    /// Pixel format the HLS muxer should receive for this encoder.
    ///
    /// The capture source is RGB24. Without an explicit target, ffmpeg may
    /// negotiate a 4:4:4 format (`libx264` → `yuv444p`, NVENC → `gbrp`) that
    /// most HLS/browser decoders cannot play. VAAPI already uploads NV12 via
    /// its filter; QSV wants NV12; every other video encoder gets 4:2:0.
    /// MJPEG keeps ffmpeg's default (`yuvj420p`/`yuvj444p`).
    pub fn hls_pixel_format(self) -> Option<&'static str> {
        self.hls_pixel_format_for(HlsPixelFormat::Yuv420p)
    }

    /// True when this encoder has a real ffmpeg mapping for `target`.
    ///
    /// 10-bit is only offered where the backend has a documented Main10 path:
    /// libx265, libsvtav1/libaom-av1, `hevc_vaapi`, and `hevc_nvenc`. H.264
    /// (software or hardware), MJPEG, QSV, and V4L2M2M have no honest 10-bit
    /// argv in this pipeline and are rejected instead of silently staying 8-bit.
    pub fn supports_hls_pixel_format(self, target: HlsPixelFormat) -> bool {
        match target {
            HlsPixelFormat::Yuv420p => true,
            HlsPixelFormat::P010 => matches!(
                self,
                Self::Hevc
                    | Self::Av1Svt
                    | Self::Av1Aom
                    | Self::Av1Rav1e
                    | Self::VaapiHevc
                    | Self::NvencHevc
            ),
        }
    }

    /// Output `-pix_fmt` for the encoder and target bit depth.
    ///
    /// VAAPI has no output pin: its filter uploads `nv12`/`p010` and the
    /// encoder surface decides the coded format. MJPEG keeps ffmpeg's default.
    pub fn hls_pixel_format_for(self, target: HlsPixelFormat) -> Option<&'static str> {
        match (self, target) {
            (_, HlsPixelFormat::Yuv420p) => match self {
                Self::H264 | Self::Hevc | Self::Av1Svt | Self::Av1Aom | Self::Av1Rav1e => {
                    Some("yuv420p")
                }
                Self::VaapiH264 | Self::VaapiHevc => None,
                Self::NvencH264 | Self::NvencHevc | Self::V4l2m2mH264 | Self::V4l2m2mHevc => {
                    Some("yuv420p")
                }
                Self::QsvH264 | Self::QsvHevc => Some("nv12"),
                Self::Mjpeg => None,
            },
            (Self::Hevc | Self::Av1Svt | Self::Av1Aom | Self::Av1Rav1e, HlsPixelFormat::P010) => {
                Some("yuv420p10le")
            }
            (Self::NvencHevc, HlsPixelFormat::P010) => Some("p010le"),
            (Self::VaapiHevc, HlsPixelFormat::P010) => None,
            (_, HlsPixelFormat::P010) => None,
        }
    }

    /// Codec profile argument for the target bit depth, when one is required.
    pub fn hls_profile_for(self, target: HlsPixelFormat) -> Option<&'static str> {
        match (self, target) {
            (Self::Hevc | Self::VaapiHevc | Self::NvencHevc, HlsPixelFormat::P010) => {
                Some("main10")
            }
            // AV1 Main covers both 8-bit and 10-bit; naming it is harmless and
            // makes the requested profile explicit.
            (Self::Av1Svt | Self::Av1Aom | Self::Av1Rav1e, HlsPixelFormat::P010) => Some("main"),
            _ => None,
        }
    }

    /// VAAPI upload filter for the target bit depth.
    pub fn vaapi_upload_filter(self, target: HlsPixelFormat) -> Option<&'static str> {
        match (self, target) {
            (Self::VaapiH264 | Self::VaapiHevc, HlsPixelFormat::Yuv420p) => {
                Some("format=nv12,hwupload")
            }
            (Self::VaapiHevc, HlsPixelFormat::P010) => Some("format=p010,hwupload"),
            _ => None,
        }
    }

    /// Parse a controller/CLI encoder name.
    ///
    /// This accepts software names, the explicit hardware ffmpeg names
    /// (`h264_vaapi`, `hevc_nvenc`, `h264_qsv`, `hevc_v4l2m2m`, ...), and a
    /// bare `hw_accel` alias only when [`Self::parse_with_codec`] supplies the
    /// codec. A bare alias is a typed error rather than a guess.
    pub fn parse(value: &str) -> Result<Self, HlsError> {
        Self::parse_with_codec(value, None)
    }

    /// Resolve a controller `hw_accel` alias plus its codec in one call.
    ///
    /// Equivalent to [`Self::parse_with_codec`] with a required codec.
    pub fn parse_hw_accel(alias: &str, codec: &str) -> Result<Self, HlsError> {
        Self::parse_with_codec(alias, Some(codec))
    }

    /// Parse an encoder name with an optional codec hint.
    ///
    /// `hw_accel` aliases (`vaapi`, `nvenc`, `qsv`, `v4l2m2m`) are resolved
    /// against `codec` (`h264`/`hevc`, including the usual aliases). An invalid
    /// hardware/codec combination, a bare alias without a codec, and unknown
    /// values all return [`HlsError::UnsupportedEncoder`].
    pub fn parse_with_codec(value: &str, codec: Option<&str>) -> Result<Self, HlsError> {
        let normalized = value.trim().to_ascii_lowercase();
        if let Some(alias) = hw_alias(&normalized) {
            let codec = codec
                .map(str::trim)
                .filter(|codec| !codec.is_empty())
                .ok_or_else(|| HlsError::UnsupportedEncoder {
                    encoder: value.trim().to_owned(),
                    message: format!(
                        "hw_accel `{normalized}` needs a codec; pass h264 or hevc (for example \
                         `--hls-encoder h264_{}` or a `/codec` request with `codec` set)",
                        alias.ffmpeg_suffix()
                    ),
                })?;
            return Self::from_hw_accel(alias, codec, value);
        }

        match normalized.as_str() {
            "libx264" | "x264" | "h264" | "avc" | "h.264" => Ok(Self::H264),
            "libx265" | "x265" | "h265" | "hevc" | "h.265" => Ok(Self::Hevc),
            "libsvtav1" | "svtav1" | "av1" => Ok(Self::Av1Svt),
            "libaom-av1" | "aom-av1" | "libaom" => Ok(Self::Av1Aom),
            "librav1e" | "rav1e" => Ok(Self::Av1Rav1e),
            "mjpeg" | "mjpg" | "jpeg" => Ok(Self::Mjpeg),
            "h264_vaapi" | "vaapi_h264" => Ok(Self::VaapiH264),
            "hevc_vaapi" | "h265_vaapi" | "vaapi_hevc" => Ok(Self::VaapiHevc),
            "h264_nvenc" | "nvenc_h264" => Ok(Self::NvencH264),
            "hevc_nvenc" | "h265_nvenc" | "nvenc_hevc" => Ok(Self::NvencHevc),
            "h264_qsv" | "qsv_h264" => Ok(Self::QsvH264),
            "hevc_qsv" | "h265_qsv" | "qsv_hevc" => Ok(Self::QsvHevc),
            "h264_v4l2m2m" | "v4l2m2m_h264" => Ok(Self::V4l2m2mH264),
            "hevc_v4l2m2m" | "h265_v4l2m2m" | "v4l2m2m_hevc" => Ok(Self::V4l2m2mHevc),
            _ => Err(HlsError::UnsupportedEncoder {
                encoder: value.trim().to_owned(),
                message: format!(
                    "expected one of {}, or a hw_accel alias (vaapi, nvenc, qsv, v4l2m2m) with \
                     h264/hevc",
                    Self::ALL
                        .iter()
                        .map(|encoder| encoder.ffmpeg_name())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            }),
        }
    }

    /// Resolve a `hw_accel` alias plus a codec name.
    pub fn from_hw_accel(alias: HwAccel, codec: &str, supplied: &str) -> Result<Self, HlsError> {
        let codec = match codec.trim().to_ascii_lowercase().as_str() {
            "h264" | "avc" | "h.264" => HwCodec::H264,
            "h265" | "hevc" | "h.265" => HwCodec::Hevc,
            other => {
                return Err(HlsError::UnsupportedEncoder {
                    encoder: supplied.trim().to_owned(),
                    message: format!(
                        "hw_accel `{alias}` only supports h264 or hevc in the HLS pipeline, not \
                         `{other}`"
                    ),
                })
            }
        };
        Ok(match (alias, codec) {
            (HwAccel::Vaapi, HwCodec::H264) => Self::VaapiH264,
            (HwAccel::Vaapi, HwCodec::Hevc) => Self::VaapiHevc,
            (HwAccel::Nvenc, HwCodec::H264) => Self::NvencH264,
            (HwAccel::Nvenc, HwCodec::Hevc) => Self::NvencHevc,
            (HwAccel::Qsv, HwCodec::H264) => Self::QsvH264,
            (HwAccel::Qsv, HwCodec::Hevc) => Self::QsvHevc,
            (HwAccel::V4l2m2m, HwCodec::H264) => Self::V4l2m2mH264,
            (HwAccel::V4l2m2m, HwCodec::Hevc) => Self::V4l2m2mHevc,
        })
    }
}

/// A controller/CLI hardware acceleration alias.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HwAccel {
    /// VAAPI (`vaapi`).
    Vaapi,
    /// NVIDIA NVENC (`nvenc`).
    Nvenc,
    /// Intel Quick Sync (`qsv`).
    Qsv,
    /// V4L2 memory-to-memory (`v4l2m2m`).
    V4l2m2m,
}

impl HwAccel {
    fn ffmpeg_suffix(self) -> &'static str {
        match self {
            Self::Vaapi => "vaapi",
            Self::Nvenc => "nvenc",
            Self::Qsv => "qsv",
            Self::V4l2m2m => "v4l2m2m",
        }
    }
}

impl std::fmt::Display for HwAccel {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.ffmpeg_suffix())
    }
}

fn hw_alias(value: &str) -> Option<HwAccel> {
    match value {
        "vaapi" => Some(HwAccel::Vaapi),
        "nvenc" => Some(HwAccel::Nvenc),
        "qsv" => Some(HwAccel::Qsv),
        "v4l2m2m" | "v4l2-m2m" => Some(HwAccel::V4l2m2m),
        _ => None,
    }
}

/// Opt-in AAC audio for the HLS pipeline.
///
/// `source` is a PulseAudio/PipeWire source name, normally a sink monitor such
/// as `ozma-vm1.monitor`. This is configuration intent, not proof that the
/// monitor exists or produced samples: ffmpeg opens it as a second input and a
/// missing/undecodable source fails the generation instead of synthesizing
/// audio.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HlsAudioConfig {
    /// PulseAudio/PipeWire monitor source name (for example
    /// `ozma-vm1.monitor`).
    pub source: String,
    /// AAC bitrate in kbps, bounded to
    /// [`MIN_AUDIO_BITRATE_KBPS`]..=[`MAX_AUDIO_BITRATE_KBPS`].
    pub bitrate_kbps: u32,
}

impl HlsAudioConfig {
    /// Build an audio configuration with an explicit AAC bitrate.
    pub fn new(source: impl Into<String>, bitrate_kbps: u32) -> Self {
        Self {
            source: source.into().trim().to_owned(),
            bitrate_kbps,
        }
    }

    /// Exact ffmpeg audio encoder.
    pub fn encoder(&self) -> &'static str {
        HLS_AUDIO_ENCODER
    }

    /// Reject an empty source or a bitrate ffmpeg cannot use.
    pub fn validate(&self) -> Result<(), HlsError> {
        if self.source.trim().is_empty() {
            return Err(HlsError::AudioSource {
                message: "the source must not be empty or whitespace".to_owned(),
            });
        }
        if self.source.chars().any(char::is_control) {
            return Err(HlsError::AudioSource {
                message: "the source must not contain control characters".to_owned(),
            });
        }
        if !(MIN_AUDIO_BITRATE_KBPS..=MAX_AUDIO_BITRATE_KBPS).contains(&self.bitrate_kbps) {
            return Err(HlsError::InvalidConfig(format!(
                "HLS audio bitrate must be between {MIN_AUDIO_BITRATE_KBPS} and \
                 {MAX_AUDIO_BITRATE_KBPS} kbps, got {}",
                self.bitrate_kbps
            )));
        }
        Ok(())
    }
}

/// Configuration for the ffmpeg-backed HLS pipeline.
///
/// `width`/`height` optionally pin the input size advertised to ffmpeg. When
/// they are unset the source's declared format is used, or — for sources such
/// as the QMP display, which reports `0x0` until the first screendump — the
/// size of the first frame is learned lazily. In that dynamic mode a later
/// frame of another size restarts ffmpeg at the new size ([`HlsPipeline`]).
/// When both are set they are authoritative and a different frame size is a
/// typed [`HlsError::FrameDimensions`] failure; the pipeline does not scale.
#[derive(Clone, Debug, PartialEq)]
pub struct HlsConfig {
    /// Directory receiving `stream.m3u8` and `seg_%05d.ts`.
    pub output_dir: PathBuf,
    /// Target segment duration in seconds.
    pub segment_seconds: f32,
    /// Number of segments retained in the playlist.
    pub playlist_size: u32,
    /// Input frame rate advertised to ffmpeg.
    pub fps: u32,
    /// Video bitrate in kbps (ignored by the constant-quality MJPEG path).
    pub bitrate_kbps: u32,
    /// Opt-in AAC audio from a PulseAudio/PipeWire monitor.
    ///
    /// `None` keeps the historical video-only pipeline (`-an`). When set,
    /// ffmpeg opens `source` as a second input and muxes AAC into the same HLS
    /// segments as the selected H.264/HEVC/AV1 video.
    pub audio: Option<HlsAudioConfig>,
    /// Video encoder selected for this pipeline generation.
    pub video_encoder: HlsEncoder,
    /// Encoded bit depth / chroma layout (SDR 8-bit by default).
    pub pixel_format: HlsPixelFormat,
    /// Optional HDR color primaries passed as ffmpeg `-color_primaries`.
    ///
    /// `--hls-hdr` supplies `bt2020` when this is unset.
    pub color_primaries: Option<String>,
    /// Optional color transfer passed as ffmpeg `-color_trc`.
    ///
    /// `--hls-hdr` supplies `smpte2084` (PQ) when this is unset.
    pub color_transfer: Option<String>,
    /// Optional color matrix passed as ffmpeg `-colorspace`.
    ///
    /// `--hls-hdr` supplies `bt2020nc` when this is unset.
    pub color_matrix: Option<String>,
    /// Signal HDR color metadata on the encoded stream.
    ///
    /// This requires a 10-bit target and an encoder with a Main10 mapping; it
    /// defaults the three color fields above to BT.2020/PQ when they are unset.
    pub hdr: bool,
    /// Byte layout of the raw frames fed on stdin.
    ///
    /// [`HlsPipeline`] sets this from the opened source before spawning ffmpeg.
    /// The default is RGB24 so a directly constructed config produces the
    /// historical argv. P010 is fed as `p010le`; BGRA, MJPEG, YUYV, and NV12 are
    /// converted to RGB24 by the feeder. H.264, HEVC, and AV1 select a
    /// compressed bitstream input instead of rawvideo.
    pub input_pixel_format: PixelFormat,
    /// Optional input width override.
    pub width: Option<u32>,
    /// Optional input height override.
    pub height: Option<u32>,
    /// ffmpeg executable to spawn (a bare `ffmpeg` uses `PATH`).
    pub ffmpeg_bin: PathBuf,
    /// VAAPI render node used by the VAAPI encoder variants.
    ///
    /// Only checked for existence when a pipeline starts/restarts, never while
    /// building argv, so tests can construct argv without a real GPU node.
    pub vaapi_device: PathBuf,
    /// CUDA ordinal passed as ffmpeg `-gpu <n>` for NVENC H.264/HEVC.
    ///
    /// `None` means no `-gpu` is emitted and ffmpeg/driver pick the device.
    /// The preference is independent of the current encoder: a `/codec`
    /// restart onto software or VAAPI keeps it but deliberately does not pass
    /// `-gpu` to an encoder that does not support that option.
    pub nvenc_gpu: Option<u32>,
}

impl Default for HlsConfig {
    fn default() -> Self {
        Self {
            output_dir: std::env::temp_dir().join("ozma-stream"),
            segment_seconds: DEFAULT_SEGMENT_SECONDS,
            playlist_size: DEFAULT_PLAYLIST_SIZE,
            fps: DEFAULT_FPS,
            bitrate_kbps: DEFAULT_BITRATE_KBPS,
            audio: None,
            video_encoder: HlsEncoder::default(),
            pixel_format: HlsPixelFormat::default(),
            color_primaries: None,
            color_transfer: None,
            color_matrix: None,
            hdr: false,
            input_pixel_format: PixelFormat::Rgb24,
            width: None,
            height: None,
            ffmpeg_bin: PathBuf::from("ffmpeg"),
            vaapi_device: PathBuf::from("/dev/dri/renderD128"),
            nvenc_gpu: None,
        }
    }
}

impl HlsConfig {
    /// Reject values that ffmpeg cannot use or that make no sense.
    pub fn validate(&self) -> Result<(), HlsError> {
        if self.output_dir.as_os_str().is_empty()
            || self.output_dir.to_string_lossy().trim().is_empty()
        {
            return Err(HlsError::InvalidConfig(
                "--hls-dir must not be empty".to_owned(),
            ));
        }
        if self.ffmpeg_bin.as_os_str().is_empty()
            || self.ffmpeg_bin.to_string_lossy().trim().is_empty()
        {
            return Err(HlsError::InvalidConfig(
                "--ffmpeg-bin must not be empty".to_owned(),
            ));
        }
        if !self.segment_seconds.is_finite() || self.segment_seconds <= 0.0 {
            return Err(HlsError::InvalidConfig(
                "--hls-segment-seconds must be a finite value greater than zero".to_owned(),
            ));
        }
        if self.playlist_size == 0 {
            return Err(HlsError::InvalidConfig(
                "--hls-playlist-size must be at least 1".to_owned(),
            ));
        }
        if self.fps == 0 {
            return Err(HlsError::InvalidConfig(
                "--hls-fps must be at least 1".to_owned(),
            ));
        }
        if self.bitrate_kbps == 0 {
            return Err(HlsError::InvalidConfig(
                "--hls-bitrate-kbps must be at least 1".to_owned(),
            ));
        }
        if let Some(audio) = &self.audio {
            audio.validate()?;
        }
        if !matches!(
            self.input_pixel_format,
            PixelFormat::Rgb24
                | PixelFormat::Bgra
                | PixelFormat::P010
                | PixelFormat::H264
                | PixelFormat::Hevc
                | PixelFormat::Av1
        ) {
            return Err(HlsError::UnsupportedFormat(self.input_pixel_format));
        }
        if let Some(gpu) = self.nvenc_gpu {
            if gpu > i32::MAX as u32 {
                return Err(HlsError::InvalidConfig(format!(
                    "--nvenc-gpu must be a CUDA ordinal between 0 and {}, got {gpu}",
                    i32::MAX
                )));
            }
        }
        match (self.width, self.height) {
            (Some(0), _) | (_, Some(0)) => {
                return Err(HlsError::InvalidConfig(
                    "HLS width and height must be greater than zero".to_owned(),
                ));
            }
            (Some(_), None) | (None, Some(_)) => {
                return Err(HlsError::InvalidConfig(
                    "HLS width and height must be configured together".to_owned(),
                ));
            }
            _ => {}
        }
        if !self
            .video_encoder
            .supports_hls_pixel_format(self.pixel_format)
        {
            return Err(HlsError::UnsupportedPixelFormat {
                encoder: self.video_encoder.ffmpeg_name().to_owned(),
                pixel_format: self.pixel_format.as_str().to_owned(),
                message: "this encoder has no 10-bit/Main10 mapping in the HLS pipeline; use \
                          libx265, libsvtav1, libaom-av1, hevc_vaapi, or hevc_nvenc"
                    .to_owned(),
            });
        }
        if self.hdr && !self.pixel_format.is_10bit() {
            return Err(HlsError::InvalidConfig(
                "--hls-hdr requires a 10-bit target; pass --hls-10bit or \
                 --hls-pixel-format p010"
                    .to_owned(),
            ));
        }
        validate_color_option(
            "--hls-color-primaries",
            self.color_primaries.as_deref(),
            COLOR_PRIMARIES,
        )?;
        validate_color_option(
            "--hls-color-transfer",
            self.color_transfer.as_deref(),
            COLOR_TRANSFERS,
        )?;
        validate_color_option(
            "--hls-color-matrix",
            self.color_matrix.as_deref(),
            COLOR_MATRICES,
        )?;
        Ok(())
    }

    /// Effective color metadata, applying the HDR preset to unset fields.
    pub fn color_metadata(&self) -> HlsColorMetadata {
        let preset = |configured: &Option<String>, hdr_default: &str| {
            configured
                .clone()
                .or_else(|| self.hdr.then(|| hdr_default.to_owned()))
        };
        HlsColorMetadata {
            primaries: preset(&self.color_primaries, "bt2020"),
            transfer: preset(&self.color_transfer, "smpte2084"),
            matrix: preset(&self.color_matrix, "bt2020nc"),
        }
    }

    fn validated(self) -> Result<Self, HlsError> {
        self.validate()?;
        Ok(self)
    }

    /// Reject a startup selection that pairs `--nvenc-gpu` with a non-NVENC
    /// encoder.
    ///
    /// This is the CLI/startup contract, not a runtime invariant. A
    /// `/codec` restart may switch a running pipeline to software or VAAPI;
    /// that keeps [`HlsConfig::nvenc_gpu`] (so a later NVENC restart still
    /// targets the same GPU) but omits `-gpu` from the argv because the flag is
    /// not an option of the other encoders.
    pub fn validate_encoder_options(&self) -> Result<(), HlsError> {
        if self.nvenc_gpu.is_some() && !self.video_encoder.is_nvenc() {
            return Err(HlsError::InvalidConfig(format!(
                "--nvenc-gpu selects an NVIDIA device and is only used by h264_nvenc/hevc_nvenc; \
                 the selected encoder `{}` is {}",
                self.video_encoder.ffmpeg_name(),
                self.video_encoder.backend_label()
            )));
        }
        Ok(())
    }

    /// Keyframe interval in frames that keeps GOPs aligned with segments.
    ///
    /// `-hls_time` is only a target: libavformat can split a segment only at a
    /// keyframe, so the encoder's default GOP decides the real segment length
    /// (libx264 defaults to 250 frames, which is 50 seconds at 5 fps). This is
    /// `round(fps × segment_seconds)`, clamped to at least one frame and to
    /// [`MAX_GOP_FRAMES`] so extreme but valid configurations cannot overflow
    /// or produce an argv ffmpeg rejects.
    pub fn gop_frames(&self) -> u32 {
        let frames = f64::from(self.fps) * f64::from(self.segment_seconds);
        if !frames.is_finite() {
            return MAX_GOP_FRAMES;
        }
        let rounded = frames.round();
        if rounded < 1.0 {
            1
        } else if rounded > f64::from(MAX_GOP_FRAMES) {
            MAX_GOP_FRAMES
        } else {
            rounded as u32
        }
    }

    /// `-force_key_frames` expression that closes a segment on time even when
    /// `fps × segment_seconds` is fractional.
    pub fn force_key_frames_expr(&self) -> String {
        format!(
            "expr:gte(t,n_forced*{})",
            format_seconds(self.segment_seconds)
        )
    }

    /// Path of the HLS playlist that the controller proxies.
    pub fn manifest_path(&self) -> PathBuf {
        self.output_dir.join("stream.m3u8")
    }

    /// Path pattern of the HLS segments.
    pub fn segment_pattern(&self) -> PathBuf {
        self.output_dir.join("seg_%05d.ts")
    }
}

/// Errors from configuration validation, frame conversion, or ffmpeg I/O.
#[derive(Debug, thiserror::Error)]
pub enum HlsError {
    /// The configuration cannot be used.
    #[error("invalid HLS configuration: {0}")]
    InvalidConfig(String),
    /// The selected ffmpeg encoder is not supported by this pipeline.
    #[error("HLS encoder `{encoder}` is not supported: {message}")]
    UnsupportedEncoder {
        /// Encoder name as supplied.
        encoder: String,
        /// Why it cannot be used.
        message: String,
    },
    /// The encoder has no honest mapping for the requested output bit depth.
    #[error("HLS encoder `{encoder}` cannot produce {pixel_format}: {message}")]
    UnsupportedPixelFormat {
        /// Exact ffmpeg encoder name.
        encoder: String,
        /// Requested HLS pixel format (`yuv420p` or `p010`).
        pixel_format: String,
        /// Why the combination is unsupported.
        message: String,
    },
    /// A hardware encoder was requested but ffmpeg does not advertise it.
    #[error("HLS hardware encoder `{encoder}` ({backend}) is unavailable: {message}")]
    EncoderUnavailable {
        /// Exact ffmpeg encoder name.
        encoder: String,
        /// Hardware backend label (`vaapi`, `nvenc`, `qsv`, `v4l2m2m`).
        backend: String,
        /// What the probe found.
        message: String,
        /// What the operator can do about it.
        remediation: String,
        /// Encoder names ffmpeg actually advertised, when known.
        available: Vec<String>,
    },
    /// A VAAPI encoder was requested but its render node does not exist.
    #[error("VAAPI device `{path}` is unavailable: {message}")]
    VaapiDevice {
        /// Missing or unreadable device path.
        path: PathBuf,
        /// What the check found.
        message: String,
        /// What the operator can do about it.
        remediation: String,
    },
    /// A fresh capture source could not be opened for a pipeline generation.
    #[error("could not open an HLS capture source: {message}")]
    Source {
        /// Underlying failure.
        message: String,
    },
    /// There is no running pipeline to restart.
    #[error("the HLS pipeline is not running")]
    NotRunning,
    /// A restart failed and the previous pipeline was not restored.
    #[error("HLS restart failed: {message}")]
    Restart {
        /// What failed, including the restoration outcome.
        message: String,
    },
    /// HLS audio was requested without a usable monitor source.
    #[error("HLS audio source is not available: {message}")]
    AudioSource {
        /// Why the source cannot be used.
        message: String,
    },
    /// A capture format cannot be fed to ffmpeg.
    #[error(
        "HLS cannot feed `{0}` frames to ffmpeg; rgb24, bgra, mjpeg, yuyv, nv12, p010, h264, \
         hevc, and av1 are supported"
    )]
    UnsupportedFormat(PixelFormat),
    /// A supported capture layout could not be converted to RGB24.
    #[error("HLS could not convert `{format}` frames to rgb24: {message}")]
    Convert {
        /// Source layout.
        format: PixelFormat,
        /// Conversion failure.
        message: String,
    },
    /// A frame's pixel layout differs from the source's declared format.
    #[error("frame format `{actual}` does not match the source's declared `{expected}` format")]
    FormatMismatch {
        /// Format the source declared.
        expected: PixelFormat,
        /// Format the frame actually carried.
        actual: PixelFormat,
    },
    /// A frame's byte length does not match its geometry.
    #[error(
        "frame buffer is {actual} bytes, expected {expected} for {format} at {width}x{height}"
    )]
    FrameSize {
        /// Frame layout.
        format: PixelFormat,
        /// Frame width.
        width: u32,
        /// Frame height.
        height: u32,
        /// Required byte length.
        expected: usize,
        /// Actual byte length.
        actual: usize,
    },
    /// A frame's dimensions differ from the size advertised to ffmpeg.
    ///
    /// With dynamic dimensions the pipeline restarts ffmpeg instead. This
    /// error is returned when [`HlsConfig::width`]/[`HlsConfig::height`] pinned
    /// the input size: the frame is rejected rather than silently scaled.
    #[error(
        "frame dimensions {width}x{height} do not match the HLS input {expected_width}x{expected_height}"
    )]
    FrameDimensions {
        /// Frame width.
        width: u32,
        /// Frame height.
        height: u32,
        /// Size advertised to ffmpeg.
        expected_width: u32,
        /// Size advertised to ffmpeg.
        expected_height: u32,
    },
    /// The output directory could not be created.
    #[error("could not create HLS output directory `{path}`: {message}")]
    OutputDirectory {
        /// Directory that failed.
        path: PathBuf,
        /// Underlying failure.
        message: String,
    },
    /// ffmpeg could not be spawned.
    #[error("could not start ffmpeg `{bin}`: {message}")]
    Spawn {
        /// Executable that failed to start.
        bin: PathBuf,
        /// Underlying failure.
        message: String,
    },
    /// The child process did not expose stdin.
    #[error("ffmpeg did not expose a writable stdin")]
    StdinUnavailable,
    /// The frame task panicked or was aborted unexpectedly.
    #[error("the HLS frame task failed: {message}")]
    Task {
        /// Underlying failure.
        message: String,
    },
    /// A live MPEG-TS stream could not be started or ended before its first
    /// keyframe.
    #[error("live MPEG-TS stream failed: {message}")]
    Stream {
        /// What failed.
        message: String,
    },
    /// No keyframe arrived within the live-stream setup bound.
    #[error("live MPEG-TS stream produced no keyframe within {timeout:?}")]
    KeyframeTimeout {
        /// Setup bound that elapsed.
        timeout: Duration,
    },
    /// The selected encoder cannot produce a live MPEG-TS video codec.
    #[error("live MPEG-TS streaming requires H.264 or HEVC, not `{encoder}`")]
    UnsupportedStreamCodec {
        /// Encoder that was selected.
        encoder: String,
    },
}

/// Status retained for `/api/v1/connection`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HlsState {
    /// `--hls` was not requested.
    #[default]
    NotConfigured,
    /// The pipeline is starting or waiting for its first frame.
    Starting,
    /// Frames are reaching ffmpeg.
    Running,
    /// The pipeline could not start or stopped on an error.
    Failed,
    /// The pipeline stopped, including a clean source end-of-stream.
    Stopped,
}

/// Audio configuration retained for status.
///
/// This is intent only: it never claims the monitor opened, decoded, or
/// produced samples.
#[derive(Clone, Debug, PartialEq, Eq)]
struct HlsAudioIntent {
    source: String,
    encoder: String,
}

#[derive(Debug, Default)]
struct HlsStatusInner {
    state: HlsState,
    error: Option<String>,
    manifest: Option<PathBuf>,
    audio: Option<HlsAudioIntent>,
}

/// Cloneable, bounded status of the HLS pipeline.
///
/// The connection endpoint reads this without touching the frame task.
#[derive(Clone, Debug, Default)]
pub struct HlsStatus {
    inner: Arc<Mutex<HlsStatusInner>>,
}

impl HlsStatus {
    /// No pipeline was requested.
    pub fn not_configured() -> Self {
        Self::default()
    }

    /// A pipeline could not be started.
    pub fn failed(message: impl Into<String>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(HlsStatusInner {
                state: HlsState::Failed,
                error: Some(bounded(message.into())),
                manifest: None,
                audio: None,
            })),
        }
    }

    /// A running pipeline status for an existing manifest.
    ///
    /// The per-console HLS manager owns independent [`HlsController`] instances
    /// and uses this constructor to describe a fake/embedded pipeline through
    /// the same status shape. As with a real pipeline, [`Self::status_name`]
    /// still reports `failed` until the manifest file exists.
    pub fn running(manifest: impl Into<PathBuf>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(HlsStatusInner {
                state: HlsState::Running,
                error: None,
                manifest: Some(manifest.into()),
                audio: None,
            })),
        }
    }

    fn starting(manifest: PathBuf) -> Self {
        Self {
            inner: Arc::new(Mutex::new(HlsStatusInner {
                state: HlsState::Starting,
                error: None,
                manifest: Some(manifest),
                audio: None,
            })),
        }
    }

    fn lock(&self) -> MutexGuard<'_, HlsStatusInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn set_running(&self) {
        let mut inner = self.lock();
        if matches!(inner.state, HlsState::Starting | HlsState::Running) {
            inner.state = HlsState::Running;
            inner.error = None;
        }
    }

    fn set_failed(&self, message: impl Into<String>) {
        let mut inner = self.lock();
        inner.state = HlsState::Failed;
        inner.error = Some(bounded(message.into()));
    }

    fn set_stopped(&self, message: impl Into<String>) {
        let mut inner = self.lock();
        if inner.state != HlsState::Failed {
            inner.state = HlsState::Stopped;
            inner.error = Some(bounded(message.into()));
        }
    }

    /// Record the audio configuration for this generation.
    ///
    /// This is configuration intent only. It does not claim that ffmpeg opened
    /// the monitor or decoded any samples.
    fn set_audio_intent(&self, audio: Option<&HlsAudioConfig>) {
        let mut inner = self.lock();
        inner.audio = audio.map(|audio| HlsAudioIntent {
            source: audio.source.clone(),
            encoder: audio.encoder().to_owned(),
        });
    }

    /// True when this generation was configured with HLS audio.
    pub fn audio_configured(&self) -> bool {
        self.lock().audio.is_some()
    }

    /// Configured monitor source, when HLS audio was requested.
    pub fn audio_source(&self) -> Option<String> {
        self.lock().audio.as_ref().map(|audio| audio.source.clone())
    }

    /// Exact ffmpeg audio encoder name, when HLS audio was requested.
    pub fn audio_encoder(&self) -> Option<String> {
        self.lock()
            .audio
            .as_ref()
            .map(|audio| audio.encoder.clone())
    }

    /// Current lifecycle state.
    pub fn state(&self) -> HlsState {
        self.lock().state
    }

    /// Controller-facing status token.
    ///
    /// `running` is only returned while the playlist actually exists. A
    /// configured pipeline that has not written its manifest is reported as
    /// `failed` with an explanatory error, which keeps the endpoint honest.
    pub fn status_name(&self) -> &'static str {
        let inner = self.lock();
        match inner.state {
            HlsState::NotConfigured => "not-configured",
            HlsState::Starting | HlsState::Running => {
                if manifest_exists(&inner) {
                    "running"
                } else {
                    "failed"
                }
            }
            HlsState::Failed | HlsState::Stopped => "failed",
        }
    }

    /// Bounded error/status string for `/api/v1/connection`.
    pub fn error(&self) -> Option<String> {
        let inner = self.lock();
        match inner.state {
            HlsState::NotConfigured => None,
            HlsState::Starting | HlsState::Running => {
                if manifest_exists(&inner) {
                    inner.error.clone()
                } else {
                    Some(
                        inner
                            .manifest
                            .as_deref()
                            .map(|path| {
                                bounded(format!(
                                    "HLS manifest `{}` has not been written yet",
                                    path.display()
                                ))
                            })
                            .unwrap_or_else(|| {
                                bounded("HLS manifest has not been written yet".to_owned())
                            }),
                    )
                }
            }
            HlsState::Failed | HlsState::Stopped => Some(
                inner
                    .error
                    .clone()
                    .unwrap_or_else(|| "HLS pipeline is not running".to_owned()),
            ),
        }
    }

    /// Manifest this status tracks, when the pipeline was configured.
    pub fn manifest_path(&self) -> Option<PathBuf> {
        self.lock().manifest.clone()
    }
}

fn manifest_exists(inner: &HlsStatusInner) -> bool {
    inner
        .manifest
        .as_deref()
        .is_some_and(|manifest| manifest.is_file())
}

fn bounded(message: String) -> String {
    if message.chars().count() <= MAX_STATUS_ERROR_CHARS {
        return message;
    }
    let mut truncated: String = message.chars().take(MAX_STATUS_ERROR_CHARS).collect();
    truncated.push('…');
    truncated
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Monotonic clock used by [`FramePacer`].
///
/// Production uses [`SystemClock`]. Tests inject a manual clock so pacing is
/// asserted from synthetic timestamps without sleeping.
pub trait HlsClock: Send + Sync {
    /// Current monotonic time.
    fn now(&self) -> Instant;
}

/// The real monotonic clock.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl HlsClock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// Wall-clock pacer for the raw-frame feeder.
///
/// ffmpeg is told the input is `-r fps`, so every frame written to its stdin
/// advances media time by exactly `1 / fps`. A capture source can produce
/// frames much faster than that (the QMP display polls its own ceiling and can
/// run roughly six times faster than a 5 fps HLS timebase), which makes the
/// playlist's media time run ahead of wall time. This pacer drops frames that
/// arrive before their slot and admits at most `fps` frames per wall-clock
/// second.
///
/// The first frame is admitted immediately: `start` is the initial deadline.
/// After a written frame the deadline advances by one interval. A late frame
/// is still written, but a schedule that fell more than one interval behind is
/// reset to `now + interval` instead of banking a burst of catch-up frames.
#[derive(Clone, Debug)]
pub struct FramePacer {
    interval: Duration,
    next_deadline: Instant,
    emitted: u64,
    dropped: u64,
}

impl FramePacer {
    /// Create a pacer for `fps` whose first frame is due at `start`.
    ///
    /// `fps` is clamped to at least one. [`HlsConfig::validate`] already
    /// rejects zero before a pipeline starts; the clamp protects direct
    /// callers of the pacer.
    pub fn new(fps: u32, start: Instant) -> Self {
        Self {
            interval: Self::interval_for(fps),
            next_deadline: start,
            emitted: 0,
            dropped: 0,
        }
    }

    /// One frame interval for `fps`, at least one nanosecond.
    pub fn interval_for(fps: u32) -> Duration {
        let nanos = 1_000_000_000u64 / u64::from(fps.max(1));
        Duration::from_nanos(nanos.max(1))
    }

    /// Decide whether a frame observed at `now` should be written.
    ///
    /// Early frames are dropped without being written. A late frame is
    /// admitted; the following slot is one interval after `now` when the
    /// schedule fell further behind than that, so a stall cannot accumulate
    /// unbounded catch-up debt.
    pub fn should_emit(&mut self, now: Instant) -> bool {
        if now < self.next_deadline {
            self.dropped += 1;
            return false;
        }
        self.emitted += 1;
        self.next_deadline += self.interval;
        if self.next_deadline <= now {
            // The source or an ffmpeg write stalled. Do not bank a burst of
            // catch-up frames: the next slot is one interval from the frame
            // that was just written.
            self.next_deadline = now + self.interval;
        }
        true
    }

    /// Frames admitted by this pacer.
    pub fn emitted(&self) -> u64 {
        self.emitted
    }

    /// Frames dropped by this pacer.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Next scheduled slot.
    pub fn next_deadline(&self) -> Instant {
        self.next_deadline
    }

    /// Restart the pacing schedule after an encoder restart.
    ///
    /// The frame that triggered the restart has already been admitted, so the
    /// next slot is one interval after `now`. Any accumulated catch-up debt is
    /// discarded: a restart that took longer than an interval cannot make the
    /// feeder burst frames into the new ffmpeg child. Counters are preserved
    /// so status/evidence still describe the whole pipeline generation.
    pub fn rebase(&mut self, now: Instant) {
        self.next_deadline = now + self.interval;
    }
}

/// Destination for converted raw frames.
///
/// The ffmpeg child's stdin implements this; tests inject a recording sink so
/// the default suite never needs ffmpeg.
#[async_trait]
pub trait FrameSink: Send {
    /// Write one complete frame.
    async fn write(&mut self, bytes: &[u8]) -> io::Result<()>;

    /// Flush and close the sink. Called after end-of-stream or a failure.
    async fn close(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A spawned ffmpeg process plus the sink that writes to its stdin.
pub struct SpawnedFfmpeg {
    /// Raw-frame destination.
    pub sink: Box<dyn FrameSink>,
    /// Child process, when the spawner created one.
    pub child: Option<Child>,
}

/// Injectable ffmpeg process factory.
///
/// The default implementation runs ffmpeg; tests substitute a recording
/// spawner so argv construction, conversion, ordering, and shutdown are
/// asserted without the binary.
pub trait FfmpegSpawner: Send + Sync {
    /// Spawn ffmpeg for `width`×`height` raw RGB24 input.
    fn spawn(&self, config: &HlsConfig, width: u32, height: u32)
        -> Result<SpawnedFfmpeg, HlsError>;

    /// Spawn a ffmpeg generation that may be a restart after a frame-size
    /// change.
    ///
    /// `restart` is false for the first generation. A new generation must
    /// append to the existing playlist (`append_list`) and mark the switch as
    /// a discontinuity (`discont_start`) while still pruning old segments
    /// (`delete_segments`). The default delegates to [`Self::spawn`], so
    /// injected test/embedding spawners keep working unchanged; the system
    /// spawner overrides it to build the restart-aware argv.
    fn spawn_generation(
        &self,
        config: &HlsConfig,
        width: u32,
        height: u32,
        restart: bool,
    ) -> Result<SpawnedFfmpeg, HlsError> {
        let _ = restart;
        self.spawn(config, width, height)
    }
}

struct SystemFfmpegSpawner;

impl FfmpegSpawner for SystemFfmpegSpawner {
    fn spawn(
        &self,
        config: &HlsConfig,
        width: u32,
        height: u32,
    ) -> Result<SpawnedFfmpeg, HlsError> {
        self.spawn_generation(config, width, height, false)
    }

    fn spawn_generation(
        &self,
        config: &HlsConfig,
        width: u32,
        height: u32,
        restart: bool,
    ) -> Result<SpawnedFfmpeg, HlsError> {
        create_output_dir(config)?;
        let argv = ffmpeg_argv_for(config, width, height, restart);
        let mut command = Command::new(&argv[0]);
        command
            .args(&argv[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut child = command.spawn().map_err(|error| HlsError::Spawn {
            bin: config.ffmpeg_bin.clone(),
            message: error.to_string(),
        })?;
        let stdin = child.stdin.take().ok_or(HlsError::StdinUnavailable)?;
        Ok(SpawnedFfmpeg {
            sink: Box::new(ChildStdinSink { stdin: Some(stdin) }),
            child: Some(child),
        })
    }
}

/// A spawned ffmpeg process whose encoded stdout is a live stream.
pub struct SpawnedMpegTs {
    /// Encoded stdout (`-f mpegts pipe:1` or `-f mp4 pipe:1`).
    pub stdout: Box<dyn AsyncRead + Send + Unpin>,
    /// Raw frame destination.
    pub sink: Box<dyn FrameSink>,
    /// Child process, when the spawner created one.
    pub child: Option<Child>,
}

/// Injectable factory for a live encoded ffmpeg process.
///
/// The production implementation runs [`ffmpeg_mpegts_argv`] or
/// [`ffmpeg_fmp4_argv`]. Tests substitute a recording spawner plus a
/// canned/duplex stdout so no ffmpeg is needed.
pub trait MpegTsSpawner: Send + Sync {
    /// Spawn ffmpeg for `width`×`height` input and capture its MPEG-TS stdout.
    fn spawn_ts(
        &self,
        config: &HlsConfig,
        width: u32,
        height: u32,
    ) -> Result<SpawnedMpegTs, HlsError>;

    /// Spawn ffmpeg for fragmented-MP4 stdout.
    ///
    /// The default delegates to [`Self::spawn_ts`] so existing injected
    /// spawners keep compiling. A caller that requests fMP4 with such a
    /// spawner receives whatever that spawner produces, which is why the
    /// production spawner and the recording test spawner override this.
    fn spawn_fmp4(
        &self,
        config: &HlsConfig,
        width: u32,
        height: u32,
    ) -> Result<SpawnedMpegTs, HlsError> {
        self.spawn_ts(config, width, height)
    }
}

/// Production live-stream spawner.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemMpegTsSpawner;

impl SystemMpegTsSpawner {
    fn spawn_argv(&self, config: &HlsConfig, argv: Vec<String>) -> Result<SpawnedMpegTs, HlsError> {
        let mut command = Command::new(&argv[0]);
        command
            .args(&argv[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut child = command.spawn().map_err(|error| HlsError::Spawn {
            bin: config.ffmpeg_bin.clone(),
            message: error.to_string(),
        })?;
        let stdin = child.stdin.take().ok_or(HlsError::StdinUnavailable)?;
        let stdout = child.stdout.take().ok_or_else(|| HlsError::Stream {
            message: "ffmpeg did not expose a readable stdout".to_owned(),
        })?;
        Ok(SpawnedMpegTs {
            stdout: Box::new(stdout),
            sink: Box::new(ChildStdinSink { stdin: Some(stdin) }),
            child: Some(child),
        })
    }
}

impl MpegTsSpawner for SystemMpegTsSpawner {
    fn spawn_ts(
        &self,
        config: &HlsConfig,
        width: u32,
        height: u32,
    ) -> Result<SpawnedMpegTs, HlsError> {
        self.spawn_argv(config, ffmpeg_mpegts_argv(config, width, height))
    }

    fn spawn_fmp4(
        &self,
        config: &HlsConfig,
        width: u32,
        height: u32,
    ) -> Result<SpawnedMpegTs, HlsError> {
        self.spawn_argv(config, ffmpeg_fmp4_argv(config, width, height))
    }
}

/// Setup bound for a live stream's first real keyframe.
pub const MPEGTS_KEYFRAME_TIMEOUT: Duration = Duration::from_secs(10);
/// Encoded chunks queued for an HTTP body before ffmpeg is back-pressured.
const MPEGTS_QUEUE_DEPTH: usize = 4;
/// Refuse to buffer an unbounded amount while waiting for a first keyframe.
const MAX_PRE_KEYFRAME_BYTES: usize = 4 * 1024 * 1024;
/// fMP4 needs one complete `moof`/`mdat` (init + keyframe) before it can
/// commit. At the maximum 50 Mbps and a 1-second GOP that fragment is larger
/// than the MPEG-TS slack, so the fMP4 bound is still finite but larger.
const MAX_PRE_KEYFRAME_BYTES_FMP4: usize = 16 * 1024 * 1024;
/// Encoded stdout read size; also the largest chunk sent to the body.
const MPEGTS_READ_BUF: usize = 64 * 1024;

/// A started live encoded response.
///
/// `first` is the real encoded prefix through the first decodable keyframe, so
/// the HTTP layer can commit `200` only after a decoder-visible frame exists.
/// Dropping `receiver` closes the stream and stops ffmpeg/source.
pub struct EncodedLiveStream {
    /// Encoded bytes through the first keyframe (and the fMP4 init segment for
    /// AV1).
    pub first: Bytes,
    /// Subsequent encoded chunks.
    pub receiver: mpsc::Receiver<Bytes>,
    /// Feeder/reader task; ends when the receiver is dropped or the source
    /// ends.
    pub task: JoinHandle<()>,
}

/// MPEG-TS live stream returned by [`start_mpegts_stream`].
pub type MpegTsStream = EncodedLiveStream;
/// Fragmented-MP4 live stream returned by [`start_fmp4_stream`].
pub type Fmp4Stream = EncodedLiveStream;

impl std::fmt::Debug for EncodedLiveStream {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("EncodedLiveStream")
            .field("first_bytes", &self.first.len())
            .finish_non_exhaustive()
    }
}

/// Live output container.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LiveContainer {
    /// MPEG-TS for H.264/HEVC.
    MpegTs,
    /// Fragmented MP4 for AV1.
    Fmp4,
}

impl LiveContainer {
    fn name(self) -> &'static str {
        match self {
            Self::MpegTs => "MPEG-TS",
            Self::Fmp4 => "fragmented MP4",
        }
    }

    fn supports(self, codec: CompressedCodec) -> bool {
        match self {
            Self::MpegTs => !codec.uses_fmp4(),
            Self::Fmp4 => codec.uses_fmp4(),
        }
    }

    fn spawn(
        self,
        spawner: &dyn MpegTsSpawner,
        config: &HlsConfig,
        width: u32,
        height: u32,
    ) -> Result<SpawnedMpegTs, HlsError> {
        match self {
            Self::MpegTs => spawner.spawn_ts(config, width, height),
            Self::Fmp4 => spawner.spawn_fmp4(config, width, height),
        }
    }
}

/// Start a live MPEG-TS stream from `source`.
///
/// The ffmpeg argv is the HLS codec/format/hardware path plus a `mpegts`
/// stdout muxer. A same-family compressed H.264/HEVC source is stream-copied;
/// a mismatched compressed source is decoded and re-encoded. No response is
/// returned until ffmpeg emits a real keyframe. Setup failures and a missing
/// keyframe are typed [`HlsError`] values and stop the source.
pub async fn start_mpegts_stream(
    source: Box<dyn CaptureSource>,
    config: HlsConfig,
    spawner: Arc<dyn MpegTsSpawner>,
    probe: Arc<dyn EncoderProbe>,
) -> Result<MpegTsStream, HlsError> {
    start_live_stream(source, config, spawner, probe, LiveContainer::MpegTs).await
}

/// Start a live fragmented-MP4 stream from `source`.
///
/// AV1 is carried in fMP4: mpegts muxes it as opaque private data. The first
/// bytes returned are the `ftyp`/`moov` init segment plus a fragment whose
/// first sample is a sync sample. A same-family AV1 source is stream-copied as
/// `-f obu`; any other source is decoded and re-encoded with the selected AV1
/// encoder.
pub async fn start_fmp4_stream(
    source: Box<dyn CaptureSource>,
    config: HlsConfig,
    spawner: Arc<dyn MpegTsSpawner>,
    probe: Arc<dyn EncoderProbe>,
) -> Result<Fmp4Stream, HlsError> {
    start_live_stream(source, config, spawner, probe, LiveContainer::Fmp4).await
}

async fn start_live_stream(
    source: Box<dyn CaptureSource>,
    config: HlsConfig,
    spawner: Arc<dyn MpegTsSpawner>,
    probe: Arc<dyn EncoderProbe>,
    container: LiveContainer,
) -> Result<EncodedLiveStream, HlsError> {
    let mut source = source;
    let mut config = match config.validated() {
        Ok(config) => config,
        Err(error) => {
            let _ = source.stop().await;
            return Err(error);
        }
    };
    let declared = source.format();
    let Some(codec) = stream_codec(&config) else {
        let error = HlsError::UnsupportedStreamCodec {
            encoder: config.video_encoder.ffmpeg_name().to_owned(),
        };
        let _ = source.stop().await;
        return Err(error);
    };
    if !container.supports(codec) {
        let error = HlsError::UnsupportedStreamCodec {
            encoder: config.video_encoder.ffmpeg_name().to_owned(),
        };
        let _ = source.stop().await;
        return Err(error);
    }
    if let Err(error) = ensure_supported(declared.pixel_format) {
        let _ = source.stop().await;
        return Err(error);
    }
    config.input_pixel_format = normalized_input_format(declared.pixel_format);
    let compressed = compressed_input(&config);
    let stream_copy = compressed.is_some_and(|codec| codec.matches_encoder(config.video_encoder));
    if !stream_copy {
        if let Err(error) = validate_stream_encoder(&config, probe.as_ref()) {
            let _ = source.stop().await;
            return Err(error);
        }
    }
    let expected = initial_dimensions(&config, declared);

    let (first_tx, first_rx) = oneshot::channel();
    let (sender, receiver) = mpsc::channel(MPEGTS_QUEUE_DEPTH);
    let cancel = Arc::new(Notify::new());
    let task = tokio::spawn(run_live_stream(
        source,
        config,
        declared,
        expected,
        spawner,
        cancel.clone(),
        first_tx,
        sender,
        codec,
        container,
    ));

    let label = container.name();
    match tokio::time::timeout(MPEGTS_KEYFRAME_TIMEOUT, first_rx).await {
        Ok(Ok(Ok(first))) => Ok(EncodedLiveStream {
            first,
            receiver,
            task,
        }),
        Ok(Ok(Err(error))) => {
            cancel.notify_waiters();
            let _ = tokio::time::timeout(CHILD_EXIT_TIMEOUT, task).await;
            Err(error)
        }
        Ok(Err(_)) => {
            cancel.notify_waiters();
            let _ = tokio::time::timeout(CHILD_EXIT_TIMEOUT, task).await;
            Err(HlsError::Stream {
                message: format!("the {label} stream task ended before producing a keyframe"),
            })
        }
        Err(_) => {
            cancel.notify_waiters();
            let _ = tokio::time::timeout(CHILD_EXIT_TIMEOUT, task).await;
            Err(HlsError::KeyframeTimeout {
                timeout: MPEGTS_KEYFRAME_TIMEOUT,
            })
        }
    }
}

/// How the capture feeder ended.
enum MpegTsFeedEvent {
    /// The source reached a clean end of stream. ffmpeg's remaining stdout
    /// should still be drained and flushed.
    Ended,
    /// The source or frame conversion failed; end the response.
    Failed(HlsError),
}

#[allow(clippy::too_many_arguments)]
async fn run_live_stream(
    source: Box<dyn CaptureSource>,
    config: HlsConfig,
    declared: FrameFormat,
    expected: Option<(u32, u32)>,
    spawner: Arc<dyn MpegTsSpawner>,
    cancel: Arc<Notify>,
    first_tx: oneshot::Sender<Result<Bytes, HlsError>>,
    sender: mpsc::Sender<Bytes>,
    codec: CompressedCodec,
    container: LiveContainer,
) {
    let (spawn_tx, spawn_rx) = oneshot::channel();
    let (error_tx, mut error_rx) = mpsc::channel::<MpegTsFeedEvent>(1);
    let mut feeder = tokio::spawn(feed_live_frames(
        source,
        config,
        declared,
        expected,
        spawner,
        cancel.clone(),
        spawn_tx,
        error_tx,
        container,
    ));

    let (mut stdout, mut child) = match spawn_rx.await {
        Ok(Ok(spawned)) => spawned,
        Ok(Err(error)) => {
            let _ = first_tx.send(Err(error));
            if tokio::time::timeout(CHILD_EXIT_TIMEOUT, &mut feeder)
                .await
                .is_err()
            {
                feeder.abort();
            }
            return;
        }
        Err(_) => {
            let _ = first_tx.send(Err(HlsError::Stream {
                message: "the capture feeder stopped before starting ffmpeg".to_owned(),
            }));
            if tokio::time::timeout(CHILD_EXIT_TIMEOUT, &mut feeder)
                .await
                .is_err()
            {
                feeder.abort();
            }
            return;
        }
    };

    let mut first_tx = Some(first_tx);
    let mut committed = false;
    let mut feeder_ended = false;
    let mut pending = Vec::new();
    let mut buffer = vec![0u8; MPEGTS_READ_BUF];
    loop {
        tokio::select! {
            biased;
            _ = sender.closed() => break,
            _ = cancel.notified() => break,
            event = error_rx.recv(), if !feeder_ended => {
                match event {
                    Some(MpegTsFeedEvent::Ended) => {
                        // The source ended, but ffmpeg may still hold encoded
                        // packets (including the final PES). Keep draining
                        // stdout until EOF so the response is not truncated.
                        feeder_ended = true;
                    }
                    Some(MpegTsFeedEvent::Failed(error)) => {
                        if !committed {
                            if let Some(tx) = first_tx.take() {
                                let _ = tx.send(Err(error));
                            }
                        }
                        break;
                    }
                    None => {
                        feeder_ended = true;
                    }
                }
            }
            read = stdout.read(&mut buffer) => {
                match read {
                    Ok(0) => {
                        if !committed {
                            if let Some(tx) = first_tx.take() {
                                let _ = tx.send(Err(HlsError::Stream {
                                    message: format!(
                                        "ffmpeg ended before producing a {}",
                                        match container {
                                            LiveContainer::MpegTs => "keyframe",
                                            LiveContainer::Fmp4 => "sync fMP4 fragment",
                                        }
                                    ),
                                }));
                            }
                        }
                        break;
                    }
                    Ok(count) => {
                        if !committed {
                            pending.extend_from_slice(&buffer[..count]);
                            let first = match container {
                                LiveContainer::MpegTs => {
                                    mpegts_has_keyframe(codec, &pending)
                                        .then(|| Bytes::from(std::mem::take(&mut pending)))
                                }
                                LiveContainer::Fmp4 => {
                                    fmp4_init_and_keyframe(&pending).map(Bytes::from)
                                }
                            };
                            if let Some(first) = first {
                                committed = true;
                                if let Some(tx) = first_tx.take() {
                                    if tx.send(Ok(first)).is_err() {
                                        break;
                                    }
                                }
                            } else if pending.len()
                                > match container {
                                    LiveContainer::MpegTs => MAX_PRE_KEYFRAME_BYTES,
                                    LiveContainer::Fmp4 => MAX_PRE_KEYFRAME_BYTES_FMP4,
                                }
                            {
                                if let Some(tx) = first_tx.take() {
                                    let _ = tx.send(Err(HlsError::Stream {
                                        message: format!(
                                            "ffmpeg produced {} bytes of {} without a keyframe",
                                            pending.len(),
                                            container.name()
                                        ),
                                    }));
                                }
                                break;
                            }
                        } else if sender
                            .send(Bytes::copy_from_slice(&buffer[..count]))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(error) => {
                        if !committed {
                            if let Some(tx) = first_tx.take() {
                                let _ = tx.send(Err(HlsError::Stream {
                                    message: format!("reading ffmpeg stdout failed: {error}"),
                                }));
                            }
                        }
                        break;
                    }
                }
            }
        }
    }

    cancel.notify_waiters();
    kill_owned_child(&mut child).await;
    drop(sender);
    if let Some(tx) = first_tx.take() {
        let _ = tx.send(Err(HlsError::Stream {
            message: format!("the {} stream ended before a keyframe", container.name()),
        }));
    }
    if tokio::time::timeout(CHILD_EXIT_TIMEOUT, &mut feeder)
        .await
        .is_err()
    {
        // The feeder owns the source. A cooperative cancel should have stopped
        // it; the timeout only records a source that ignored cancellation.
        warn!(
            container = container.name(),
            "encoded frame feeder did not stop within its bound"
        );
        feeder.abort();
    }
}

type LiveFeedSpawnResult = Result<(Box<dyn AsyncRead + Send + Unpin>, Option<Child>), HlsError>;

#[allow(clippy::too_many_arguments)]
async fn feed_live_frames(
    mut source: Box<dyn CaptureSource>,
    config: HlsConfig,
    declared: FrameFormat,
    mut expected: Option<(u32, u32)>,
    spawner: Arc<dyn MpegTsSpawner>,
    cancel: Arc<Notify>,
    spawn_tx: oneshot::Sender<LiveFeedSpawnResult>,
    error_tx: mpsc::Sender<MpegTsFeedEvent>,
    container: LiveContainer,
) {
    let compressed = CompressedCodec::from_pixel_format(config.input_pixel_format);
    let mut first_frame: Option<Frame> = None;

    if expected.is_none() && compressed.is_none() {
        let frame = tokio::select! {
            _ = cancel.notified() => {
                let _ = source.stop().await;
                return;
            }
            frame = source.next_frame() => frame,
        };
        match frame {
            Ok(frame) => {
                if frame.format().width == 0 || frame.format().height == 0 {
                    let _ = spawn_tx.send(Err(HlsError::Stream {
                        message: "capture frame has zero dimensions".to_owned(),
                    }));
                    let _ = source.stop().await;
                    return;
                }
                expected = Some((frame.format().width, frame.format().height));
                first_frame = Some(frame);
            }
            Err(error) => {
                let _ = spawn_tx.send(Err(HlsError::Stream {
                    message: format!("capture source `{}` failed: {error}", source.id()),
                }));
                let _ = source.stop().await;
                return;
            }
        }
    }

    let (width, height) = expected.unwrap_or((0, 0));
    let spawned = match container.spawn(spawner.as_ref(), &config, width, height) {
        Ok(spawned) => spawned,
        Err(error) => {
            let _ = spawn_tx.send(Err(error));
            let _ = source.stop().await;
            return;
        }
    };
    let mut sink = spawned.sink;
    if spawn_tx.send(Ok((spawned.stdout, spawned.child))).is_err() {
        let _ = sink.close().await;
        let _ = source.stop().await;
        return;
    }

    let period = Duration::from_secs_f64(1.0 / f64::from(config.fps.max(1)));
    let mut deadline = tokio::time::Instant::now();
    let mut frame = first_frame.take();

    loop {
        if frame.is_none() {
            if compressed.is_none() {
                let now = tokio::time::Instant::now();
                if deadline > now {
                    tokio::select! {
                        _ = cancel.notified() => break,
                        _ = tokio::time::sleep_until(deadline) => {}
                    }
                }
            }
            let next = tokio::select! {
                _ = cancel.notified() => break,
                frame = source.next_frame() => frame,
            };
            match next {
                Ok(next) => frame = Some(next),
                Err(MediaError::EndOfStream) => {
                    let _ = error_tx.send(MpegTsFeedEvent::Ended).await;
                    break;
                }
                Err(error) => {
                    let _ = error_tx
                        .send(MpegTsFeedEvent::Failed(HlsError::Stream {
                            message: format!("capture source `{}` stopped: {error}", source.id()),
                        }))
                        .await;
                    break;
                }
            }
        }

        let Some(current) = frame.take() else {
            continue;
        };
        if current.format().pixel_format != declared.pixel_format {
            let _ = error_tx
                .send(MpegTsFeedEvent::Failed(HlsError::FormatMismatch {
                    expected: declared.pixel_format,
                    actual: current.format().pixel_format,
                }))
                .await;
            break;
        }
        let frame_width = current.format().width;
        let frame_height = current.format().height;
        if compressed.is_none() && (frame_width != width || frame_height != height) {
            let _ = error_tx
                .send(MpegTsFeedEvent::Failed(HlsError::FrameDimensions {
                    width: frame_width,
                    height: frame_height,
                    expected_width: width,
                    expected_height: height,
                }))
                .await;
            break;
        }
        let bytes = match convert_frame(&current, declared.pixel_format, frame_width, frame_height)
        {
            Ok(bytes) => bytes,
            Err(error) => {
                let _ = error_tx.send(MpegTsFeedEvent::Failed(error)).await;
                break;
            }
        };
        if let Err(error) = sink.write(&bytes).await {
            let _ = error_tx
                .send(MpegTsFeedEvent::Failed(HlsError::Stream {
                    message: format!("writing a frame to ffmpeg failed: {error}"),
                }))
                .await;
            break;
        }

        if compressed.is_none() {
            let now = tokio::time::Instant::now();
            deadline += period;
            if deadline <= now {
                deadline = now + period;
            }
        }
    }

    let _ = sink.close().await;
    let _ = source.stop().await;
}

async fn kill_owned_child(child: &mut Option<Child>) {
    if let Some(mut child) = child.take() {
        let pid = child.id();
        let _ = child.start_kill();
        if tokio::time::timeout(CHILD_EXIT_TIMEOUT, child.wait())
            .await
            .is_err()
        {
            warn!(pid = ?pid, "MPEG-TS ffmpeg did not exit after SIGKILL");
        }
    }
}

/// True when `bytes` contains a decodable keyframe for `codec`.
///
/// Only MPEG-TS packets are inspected. PES payloads with a video stream id
/// (`0xE0..=0xEF`) are scanned for Annex-B NAL units; H.264 IDR (type 5) and
/// HEVC IRAP (types 16..=21) count. Bytes before the first complete packet are
/// ignored, and the caller retains the whole prefix so a keyframe split across
/// reads is found on the next append.
fn mpegts_has_keyframe(codec: CompressedCodec, bytes: &[u8]) -> bool {
    const TS_PACKET: usize = 188;
    for idx in 0..(bytes.len() / TS_PACKET) {
        let packet = &bytes[idx * TS_PACKET..(idx + 1) * TS_PACKET];
        if packet[0] != 0x47 {
            continue;
        }
        let payload_start = packet[1] & 0x40 != 0;
        let adaptation = (packet[3] >> 4) & 0x03;
        if adaptation == 0 || adaptation == 2 {
            continue;
        }
        let mut offset = 4;
        if adaptation == 3 {
            offset += 1 + usize::from(packet[4]);
        }
        if offset >= TS_PACKET {
            continue;
        }
        let payload = &packet[offset..];
        let data = if payload_start && payload.len() >= 9 && payload[..3] == [0, 0, 1] {
            let stream_id = payload[3];
            if !(0xE0..=0xEF).contains(&stream_id) {
                continue;
            }
            let header_len = usize::from(payload[8]);
            let start = 9 + header_len;
            if start >= payload.len() {
                continue;
            }
            &payload[start..]
        } else {
            payload
        };
        if has_nal_keyframe(codec, data) {
            return true;
        }
    }
    false
}

fn has_nal_keyframe(codec: CompressedCodec, data: &[u8]) -> bool {
    let mut index = 0;
    while index + 3 < data.len() {
        if data[index] == 0 && data[index + 1] == 0 && data[index + 2] == 1 {
            let header = data[index + 3];
            let keyframe = match codec {
                CompressedCodec::H264 => header & 0x1F == 5,
                // HEVC nal_unit_type occupies bits 1..6; IRAP is 16..=21.
                CompressedCodec::Hevc => {
                    let nal_type = (header >> 1) & 0x3F;
                    (16..=21).contains(&nal_type)
                }
                CompressedCodec::Av1 => false,
            };
            if keyframe {
                return true;
            }
            index += 4;
        } else {
            index += 1;
        }
    }
    false
}

/// Top-level/child ISO-BMFF box header.
struct Mp4Box<'a> {
    kind: [u8; 4],
    payload: &'a [u8],
    size: usize,
}

/// Parse one complete box at `offset`, or `None` when it is truncated.
fn mp4_box_at(bytes: &[u8], offset: usize) -> Option<Mp4Box<'_>> {
    let head_end = offset.checked_add(8)?;
    let head = bytes.get(offset..head_end)?;
    let size32 = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
    let kind = [head[4], head[5], head[6], head[7]];
    let (size, header) = if size32 == 1 {
        let extended_start = head_end;
        let extended_end = extended_start.checked_add(8)?;
        let extended = bytes.get(extended_start..extended_end)?;
        let size = u64::from_be_bytes([
            extended[0],
            extended[1],
            extended[2],
            extended[3],
            extended[4],
            extended[5],
            extended[6],
            extended[7],
        ]);
        (usize::try_from(size).ok()?, 16)
    } else if size32 == 0 {
        // "To end of file" is meaningless for a live pipe and would let a
        // malformed stream claim a complete box. Require a bounded size.
        return None;
    } else {
        (size32 as usize, 8)
    };
    if size < header || offset.checked_add(size)? > bytes.len() {
        return None;
    }
    let payload_start = offset.checked_add(header)?;
    let payload_end = offset.checked_add(size)?;
    Some(Mp4Box {
        kind,
        payload: &bytes[payload_start..payload_end],
        size,
    })
}

/// Iterate complete child boxes in `payload`.
fn mp4_children<'a>(payload: &'a [u8]) -> impl Iterator<Item = Mp4Box<'a>> + 'a {
    let mut offset = 0usize;
    std::iter::from_fn(move || {
        let child = mp4_box_at(payload, offset)?;
        offset += child.size;
        Some(child)
    })
}

/// Read `default_sample_flags` from a `tfhd` payload, when present.
fn tfhd_default_sample_flags(payload: &[u8]) -> Option<u32> {
    let flags = u32::from_be_bytes(payload.get(0..4)?.try_into().ok()?) & 0x00FF_FFFF;
    // version/flags + track_ID.
    let mut offset = 8usize;
    if flags & 0x000001 != 0 {
        offset += 8; // base_data_offset
    }
    if flags & 0x000002 != 0 {
        offset += 4; // sample_description_index
    }
    if flags & 0x000008 != 0 {
        offset += 4; // default_sample_duration
    }
    if flags & 0x000010 != 0 {
        offset += 4; // default_sample_size
    }
    if flags & 0x000020 != 0 {
        let bytes = payload.get(offset..offset + 4)?;
        return Some(u32::from_be_bytes(bytes.try_into().ok()?));
    }
    None
}

/// First sample's flags from a `trun`, when present.
fn trun_first_sample_flags(payload: &[u8]) -> Option<u32> {
    let flags = u32::from_be_bytes(payload.get(0..4)?.try_into().ok()?) & 0x00FF_FFFF;
    // version/flags + sample_count.
    let mut offset = 8usize;
    if flags & 0x000001 != 0 {
        offset += 4; // data_offset
    }
    if flags & 0x000004 != 0 {
        let bytes = payload.get(offset..offset + 4)?;
        return Some(u32::from_be_bytes(bytes.try_into().ok()?));
    }
    if flags & 0x000100 != 0 {
        offset += 4; // sample_duration
    }
    if flags & 0x000200 != 0 {
        offset += 4; // sample_size
    }
    if flags & 0x000400 != 0 {
        let bytes = payload.get(offset..offset + 4)?;
        return Some(u32::from_be_bytes(bytes.try_into().ok()?));
    }
    None
}

/// True when a `moof` payload starts with a sync sample.
///
/// ffmpeg's mov muxer writes `first_sample_flags` in `trun` (sometimes
/// `default_sample_flags` in `tfhd`). `sample_is_non_sync_sample` is bit
/// `0x0001_0000`; a clear bit is the evidence that the fragment begins with a
/// keyframe. No flags at all is unknown, not a keyframe.
fn fmp4_moof_has_keyframe(moof: &[u8]) -> Option<bool> {
    for traf in mp4_children(moof).filter(|child| &child.kind == b"traf") {
        let default_flags = mp4_children(traf.payload)
            .find(|child| &child.kind == b"tfhd")
            .and_then(|child| tfhd_default_sample_flags(child.payload));
        for trun in mp4_children(traf.payload).filter(|child| &child.kind == b"trun") {
            if let Some(flags) = trun_first_sample_flags(trun.payload).or(default_flags) {
                return Some(flags & 0x0001_0000 == 0);
            }
        }
    }
    None
}

/// Return the committable fMP4 prefix: init segment + a keyframe fragment.
///
/// The init segment is the complete `ftyp`/`moov` prefix. Any fragment before
/// the first sync-sample fragment is dropped rather than sent as a decodable
/// start, so a copied AV1 source that begins mid-GOP still yields a real
/// keyframe. Trailing bytes after that fragment are retained so the next
/// fragment is not truncated.
fn fmp4_init_and_keyframe(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut offset = 0usize;
    let mut saw_ftyp = false;
    let mut init_end = None;
    while let Some(container) = mp4_box_at(bytes, offset) {
        if &container.kind == b"ftyp" {
            saw_ftyp = true;
        }
        if saw_ftyp && &container.kind == b"moov" {
            init_end = Some(offset + container.size);
        }
        offset += container.size;
    }
    let init_end = init_end?;

    let mut position = init_end;
    let mut fragment_start = None;
    while let Some(container) = mp4_box_at(bytes, position) {
        match &container.kind {
            b"styp" => {
                fragment_start.get_or_insert(position);
            }
            b"moof" => {
                let start = fragment_start.take().unwrap_or(position);
                let moof_end = position + container.size;
                let mdat = mp4_box_at(bytes, moof_end)?;
                if &mdat.kind != b"mdat" {
                    return None;
                }
                if fmp4_moof_has_keyframe(container.payload) == Some(true) {
                    let mut prefix =
                        Vec::with_capacity(init_end + (bytes.len().saturating_sub(start)));
                    prefix.extend_from_slice(&bytes[..init_end]);
                    prefix.extend_from_slice(&bytes[start..]);
                    return Some(prefix);
                }
                // Skip the whole non-keyframe fragment (and any styp before
                // it) and keep looking for a sync sample.
                position = moof_end + mdat.size;
                continue;
            }
            _ => {}
        }
        position += container.size;
    }
    None
}

///
/// This is evidence, not a guess: the HLS path never starts a hardware encoder
/// just because its name was requested. Tests inject a static list through
/// [`StaticEncoderProbe`]; production runs [`SystemEncoderProbe`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EncoderAvailability {
    encoders: BTreeSet<String>,
}

impl EncoderAvailability {
    /// Build availability from exact ffmpeg encoder names.
    pub fn from_names(names: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            encoders: names.into_iter().map(Into::into).collect(),
        }
    }

    /// The software encoders this pipeline knows how to run.
    pub fn software() -> Self {
        Self::from_names(
            [
                HlsEncoder::H264,
                HlsEncoder::Hevc,
                HlsEncoder::Av1Svt,
                HlsEncoder::Av1Aom,
                HlsEncoder::Av1Rav1e,
                HlsEncoder::Mjpeg,
            ]
            .map(HlsEncoder::ffmpeg_name),
        )
    }

    /// True when ffmpeg advertised this encoder name.
    pub fn contains(&self, encoder: HlsEncoder) -> bool {
        self.encoders.contains(encoder.ffmpeg_name())
    }

    /// True when ffmpeg advertised `name`.
    pub fn contains_name(&self, name: &str) -> bool {
        self.encoders.contains(name)
    }

    /// Encoder names known to this pipeline that ffmpeg advertised.
    pub fn known_encoders(&self) -> Vec<String> {
        HlsEncoder::ALL
            .iter()
            .filter(|encoder| self.contains(**encoder))
            .map(|encoder| encoder.ffmpeg_name().to_owned())
            .collect()
    }

    /// Parse `ffmpeg -hide_banner -encoders` output.
    ///
    /// The table starts after a dashed separator; each row is
    /// `<flags> <name> <description>`. Lines outside the table are ignored, so
    /// a partial or unexpected stderr/stdout cannot invent an encoder.
    pub fn parse_ffmpeg_encoders(output: &str) -> Self {
        let mut encoders = BTreeSet::new();
        let mut in_table = false;
        for line in output.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.starts_with("------") {
                in_table = true;
                continue;
            }
            if !in_table {
                continue;
            }
            let mut fields = trimmed.split_whitespace();
            let flags = fields.next().unwrap_or_default();
            if flags.len() < 5 {
                continue;
            }
            if let Some(name) = fields.next() {
                encoders.insert(name.to_owned());
            }
        }
        Self { encoders }
    }
}

impl FromIterator<String> for EncoderAvailability {
    fn from_iter<T: IntoIterator<Item = String>>(iter: T) -> Self {
        Self {
            encoders: iter.into_iter().collect(),
        }
    }
}

/// Injectable encoder availability check.
///
/// A probe returns evidence; it never starts an encoder. The default
/// implementation runs `ffmpeg -encoders` once (bounded and cached), while
/// tests use [`StaticEncoderProbe`] so no real ffmpeg or GPU is needed.
pub trait EncoderProbe: Send + Sync {
    /// ffmpeg encoders available to `ffmpeg_bin`.
    fn availability(&self, ffmpeg_bin: &Path) -> Result<EncoderAvailability, String>;

    /// Optional runtime evidence for a hardware encoder.
    ///
    /// `ffmpeg -encoders` proves only that a wrapper was compiled in; it does
    /// not prove that a device, driver, or rate-control combination works on
    /// this host. Production probes override this to run the exact HLS argv on
    /// a short synthetic frame and require a non-empty segment. The default
    /// succeeds so deterministic test probes do not need a GPU.
    fn runtime_check(&self, _config: &HlsConfig) -> Result<(), String> {
        Ok(())
    }
}

/// A deterministic probe over a fixed set of encoder names.
#[derive(Clone, Debug, Default)]
pub struct StaticEncoderProbe {
    availability: EncoderAvailability,
}

impl StaticEncoderProbe {
    /// A probe backed by an explicit availability set.
    pub fn new(availability: EncoderAvailability) -> Self {
        Self { availability }
    }

    /// A probe that knows only the software encoders (the conservative test
    /// default).
    pub fn software() -> Self {
        Self::new(EncoderAvailability::software())
    }

    /// A probe that advertises exactly these encoders.
    pub fn with_encoders(encoders: impl IntoIterator<Item = HlsEncoder>) -> Self {
        Self::new(EncoderAvailability::from_names(
            encoders.into_iter().map(HlsEncoder::ffmpeg_name),
        ))
    }
}

impl EncoderProbe for StaticEncoderProbe {
    fn availability(&self, _ffmpeg_bin: &Path) -> Result<EncoderAvailability, String> {
        Ok(self.availability.clone())
    }
}

const ENCODER_PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_ENCODER_PROBE_BYTES: u64 = 1024 * 1024;

fn read_encoder_probe(mut reader: impl Read) -> Result<String, String> {
    let mut bytes = Vec::new();
    reader
        .by_ref()
        .take(MAX_ENCODER_PROBE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("could not read ffmpeg encoder listing: {error}"))?;
    if bytes.len() as u64 > MAX_ENCODER_PROBE_BYTES {
        return Err(format!(
            "ffmpeg encoder listing exceeds {} byte limit",
            MAX_ENCODER_PROBE_BYTES
        ));
    }
    String::from_utf8(bytes)
        .map_err(|error| format!("ffmpeg encoder listing is not UTF-8: {error}"))
}

/// The production probe: run `ffmpeg -hide_banner -loglevel error -encoders`
/// with a bounded wait and parse the table once.
#[derive(Debug, Default)]
pub struct SystemEncoderProbe {
    cached: Mutex<Option<EncoderAvailability>>,
}

impl SystemEncoderProbe {
    /// A fresh uncached probe.
    pub fn new() -> Self {
        Self::default()
    }
}

impl EncoderProbe for SystemEncoderProbe {
    fn availability(&self, ffmpeg_bin: &Path) -> Result<EncoderAvailability, String> {
        if let Some(cached) = self
            .cached
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
        {
            return Ok(cached);
        }

        let mut child = std::process::Command::new(ffmpeg_bin)
            .args(["-hide_banner", "-loglevel", "error", "-encoders"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("could not execute `{}`: {error}", ffmpeg_bin.display()))?;
        let Some(mut stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "`{}` did not expose stdout for -encoders",
                ffmpeg_bin.display()
            ));
        };

        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(read_encoder_probe(&mut stdout));
        });

        let text = match receiver.recv_timeout(ENCODER_PROBE_TIMEOUT) {
            Ok(Ok(text)) => text,
            Ok(Err(error)) => {
                let _ = child.wait();
                return Err(error);
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "`{} -encoders` did not finish within {}s",
                    ffmpeg_bin.display(),
                    ENCODER_PROBE_TIMEOUT.as_secs()
                ));
            }
        };
        let _ = child.wait();

        let availability = EncoderAvailability::parse_ffmpeg_encoders(&text);
        *self
            .cached
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(availability.clone());
        Ok(availability)
    }

    fn runtime_check(&self, config: &HlsConfig) -> Result<(), String> {
        if !config.video_encoder.is_hardware() {
            return Ok(());
        }
        probe_hardware_encode(config)
    }
}

/// Upper bound on a real hardware encoder probe.
const HARDWARE_PROBE_TIMEOUT: Duration = Duration::from_secs(10);
/// Stderr retained from a failed probe (the tail carries the real cause).
const HARDWARE_PROBE_STDERR_BYTES: usize = 4096;
/// Upper bound on stderr read before keeping its tail.
const HARDWARE_PROBE_STDERR_READ: u64 = 64 * 1024;

/// Encode three synthetic RGB24 frames with the exact HLS argv and require a
/// non-empty segment.
///
/// This is deliberately narrower than a full pipeline: it proves that ffmpeg
/// can initialise the encoder on the configured device and write a segment.
/// It runs in a throwaway directory and kills the child on timeout.
fn probe_hardware_encode(config: &HlsConfig) -> Result<(), String> {
    static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let sequence = SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let directory = std::env::temp_dir().join(format!(
        "ozma-hls-encoder-probe-{}-{sequence}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).map_err(|error| {
        format!(
            "could not create probe directory `{}`: {error}",
            directory.display()
        )
    })?;

    let (width, height) = (320, 240);
    let probe_config = HlsConfig {
        output_dir: directory.clone(),
        fps: config.fps.clamp(1, 30),
        segment_seconds: 1.0,
        playlist_size: 4,
        width: None,
        height: None,
        // The probe writes real RGB24 frames regardless of the live source
        // layout; ffmpeg still performs the selected P010/Main10 conversion.
        input_pixel_format: PixelFormat::Rgb24,
        ..config.clone()
    };
    let mut argv = ffmpeg_argv(&probe_config, width, height);
    // Use a real rawvideo file rather than a stdin pipe. A pipe write can block
    // indefinitely if the encoder never starts reading; the file keeps the
    // whole probe bounded by the process timeout.
    let raw_path = directory.join("probe.rgb");
    let mut frames = Vec::with_capacity(3 * (width as usize) * (height as usize) * 3);
    for index in 0..3 {
        frames.extend_from_slice(&probe_rgb24_frame(width, height, index));
    }
    std::fs::write(&raw_path, &frames)
        .map_err(|error| format!("could not write probe frames: {error}"))?;
    let input_index = argv
        .iter()
        .position(|argument| argument == "-i")
        .ok_or_else(|| "the HLS argv has no `-i` input".to_owned())?;
    if argv.get(input_index + 1).map(String::as_str) == Some("-") {
        argv[input_index + 1] = raw_path.display().to_string();
    }

    let stderr_path = directory.join("ffmpeg.stderr");
    let stderr_file = std::fs::File::create(&stderr_path)
        .map_err(|error| format!("could not create probe stderr file: {error}"))?;

    let mut child = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(stderr_file))
        .spawn()
        .map_err(|error| format!("could not execute `{}`: {error}", argv[0]))?;

    let deadline = Instant::now() + HARDWARE_PROBE_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                let stderr = read_probe_stderr(&stderr_path);
                let _ = std::fs::remove_dir_all(&directory);
                return Err(format!(
                    "waiting for the probe encode failed: {error}; ffmpeg stderr: {stderr}"
                ));
            }
        }
    };

    let segment_written = std::fs::read_dir(&directory)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            let path = entry.path();
            path.extension() == Some(std::ffi::OsStr::new("ts"))
                && entry
                    .metadata()
                    .map(|metadata| metadata.len() > 0)
                    .unwrap_or(false)
        });
    let stderr = read_probe_stderr(&stderr_path);
    let _ = std::fs::remove_dir_all(&directory);

    match status {
        None => Err(format!(
            "the encoder probe did not finish within {}s; ffmpeg stderr: {stderr}",
            HARDWARE_PROBE_TIMEOUT.as_secs()
        )),
        Some(status) if !status.success() => {
            Err(format!("ffmpeg exited with {status}; stderr: {stderr}"))
        }
        Some(_) if !segment_written => Err(
            "ffmpeg exited cleanly but wrote no non-empty HLS segment; the encoder did not \
             produce output"
                .to_owned(),
        ),
        Some(_) => Ok(()),
    }
}

fn read_probe_stderr(path: &Path) -> String {
    let Ok(file) = std::fs::File::open(path) else {
        return String::new();
    };
    let mut bytes = Vec::new();
    let _ = file
        .take(HARDWARE_PROBE_STDERR_READ)
        .read_to_end(&mut bytes);
    if bytes.len() > HARDWARE_PROBE_STDERR_BYTES {
        bytes.drain(..bytes.len() - HARDWARE_PROBE_STDERR_BYTES);
    }
    String::from_utf8_lossy(&bytes).trim().to_owned()
}

fn probe_rgb24_frame(width: u32, height: u32, index: u32) -> Vec<u8> {
    let mut pixels = Vec::with_capacity((width as usize) * (height as usize) * 3);
    for y in 0..height {
        for x in 0..width {
            pixels.push(((x * 4 + index) & 0xFF) as u8);
            pixels.push(((y * 4) & 0xFF) as u8);
            pixels.push((((x + y) * 2 + index) & 0xFF) as u8);
        }
    }
    pixels
}

/// Check runtime-only requirements for the configured encoder.
///
/// VAAPI device existence is checked here, at start/restart, not in
/// [`ffmpeg_argv`]. Hardware availability comes from the injected probe; a
/// software encoder is not probed because its failure already surfaces as a
/// typed spawn error.
fn validate_encoder_runtime(config: &HlsConfig, probe: &dyn EncoderProbe) -> Result<(), HlsError> {
    let encoder = config.video_encoder;
    if encoder.is_vaapi() && !config.vaapi_device.exists() {
        return Err(HlsError::VaapiDevice {
            path: config.vaapi_device.clone(),
            message: "the path does not exist".to_owned(),
            remediation: "Pass --vaapi-device with an existing render node (default \
                 /dev/dri/renderD128), or choose a software encoder."
                .to_owned(),
        });
    }
    if !encoder.is_hardware() {
        return Ok(());
    }

    let availability =
        probe
            .availability(&config.ffmpeg_bin)
            .map_err(|message| HlsError::EncoderUnavailable {
                encoder: encoder.ffmpeg_name().to_owned(),
                backend: encoder.backend_label().to_owned(),
                message: format!("could not probe ffmpeg encoders: {message}"),
                remediation: format!(
                    "Check that `{}` can run and lists encoders, or choose a software encoder.",
                    config.ffmpeg_bin.display()
                ),
                available: Vec::new(),
            })?;
    if !availability.contains(encoder) {
        return Err(HlsError::EncoderUnavailable {
            encoder: encoder.ffmpeg_name().to_owned(),
            backend: encoder.backend_label().to_owned(),
            message: format!("ffmpeg does not advertise `{}`", encoder.ffmpeg_name()),
            remediation: format!(
                "Install or enable the {} encoder for ffmpeg and the matching driver, choose \
                 another hardware backend, or explicitly allow a software fallback.",
                encoder.backend_label()
            ),
            available: availability.known_encoders(),
        });
    }

    // A compiled-in wrapper is not proof that this host can encode. Run the
    // exact argv on a short synthetic frame; a missing or unusable device must
    // fail here, before a pipeline is reported as started/applied.
    probe
        .runtime_check(config)
        .map_err(|message| HlsError::EncoderUnavailable {
            encoder: encoder.ffmpeg_name().to_owned(),
            backend: encoder.backend_label().to_owned(),
            message: format!(
                "the {} encoder failed a real encode probe: {message}",
                encoder.ffmpeg_name()
            ),
            remediation: format!(
            "Fix the {} device or driver (for example the VAAPI render node, NVENC/QSV device, \
             or V4L2M2M node), choose another hardware backend, or explicitly allow a software \
             fallback.",
            encoder.backend_label()
        ),
            // Other hardware wrappers were only advertised, not runtime-proven.
            // Listing them as "available" would repeat the misleading claim
            // this probe exists to prevent, so report only software encoders.
            available: availability
                .known_encoders()
                .into_iter()
                .filter(|name| {
                    HlsEncoder::parse(name)
                        .map(|candidate| !candidate.is_hardware())
                        .unwrap_or(false)
                })
                .collect(),
        })?;
    Ok(())
}

/// Confirm that ffmpeg advertises `config.video_encoder` and, for hardware,
/// that it works on this host.
///
/// HLS only probes hardware because a missing software encoder surfaces as a
/// typed spawn error. A live `/video` response must give the caller a typed
/// 503 before a 200 is committed, so this variant checks the software name
/// too.
pub fn validate_stream_encoder(
    config: &HlsConfig,
    probe: &dyn EncoderProbe,
) -> Result<(), HlsError> {
    let encoder = config.video_encoder;
    let availability =
        probe
            .availability(&config.ffmpeg_bin)
            .map_err(|message| HlsError::EncoderUnavailable {
                encoder: encoder.ffmpeg_name().to_owned(),
                backend: encoder.backend_label().to_owned(),
                message: format!("could not probe ffmpeg encoders: {message}"),
                remediation: format!(
                    "Check that `{}` can run and lists encoders, or install the selected encoder.",
                    config.ffmpeg_bin.display()
                ),
                available: Vec::new(),
            })?;
    if !availability.contains(encoder) {
        return Err(HlsError::EncoderUnavailable {
            encoder: encoder.ffmpeg_name().to_owned(),
            backend: encoder.backend_label().to_owned(),
            message: format!("ffmpeg does not advertise `{}`", encoder.ffmpeg_name()),
            remediation: format!(
                "Install or enable the `{}` encoder for ffmpeg, choose another codec, or use \
                 /stream/* HLS with a configured software encoder.",
                encoder.ffmpeg_name()
            ),
            available: availability.known_encoders(),
        });
    }
    validate_encoder_runtime(config, probe)
}

struct ChildStdinSink {
    stdin: Option<ChildStdin>,
}

#[async_trait]
impl FrameSink for ChildStdinSink {
    async fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        let stdin = self.stdin.as_mut().ok_or_else(|| {
            io::Error::new(io::ErrorKind::BrokenPipe, "ffmpeg stdin is already closed")
        })?;
        stdin.write_all(bytes).await
    }

    async fn close(&mut self) -> io::Result<()> {
        // Dropping stdin sends EOF, letting ffmpeg flush the final segment and
        // playlist entry.
        self.stdin.take();
        Ok(())
    }
}

/// A running HLS pipeline.
pub struct HlsPipeline {
    config: HlsConfig,
    manifest: PathBuf,
    status: HlsStatus,
    task: Option<JoinHandle<()>>,
    child: Arc<Mutex<Option<Child>>>,
    cancel: Arc<Notify>,
    stopped: bool,
}

impl HlsPipeline {
    /// Spawn ffmpeg and start consuming `source`.
    ///
    /// When both the source's declared dimensions and the config override are
    /// absent (QMP display reports `0x0`), ffmpeg is spawned on the first frame
    /// once its real size is known.
    pub fn start(source: Box<dyn CaptureSource>, config: HlsConfig) -> Result<Self, HlsError> {
        Self::start_with_spawner(source, config, Arc::new(SystemFfmpegSpawner))
    }

    /// Start with an injected process factory, for tests and embedding.
    ///
    /// The conservative probe knows only the software encoders, so a hardware
    /// request on this constructor fails with a typed
    /// [`HlsError::EncoderUnavailable`] instead of assuming the name works.
    pub fn start_with_spawner(
        source: Box<dyn CaptureSource>,
        config: HlsConfig,
        spawner: Arc<dyn FfmpegSpawner>,
    ) -> Result<Self, HlsError> {
        Self::start_with_spawner_and_probe(
            source,
            config,
            spawner,
            Arc::new(StaticEncoderProbe::software()),
        )
    }

    /// Start with an injected process factory and encoder probe.
    ///
    /// Production uses [`SystemEncoderProbe`]; tests inject a static list so
    /// no real ffmpeg or GPU is required. Pacing uses [`SystemClock`]; use the
    /// crate-internal clock-aware constructor for deterministic tests.
    pub fn start_with_spawner_and_probe(
        source: Box<dyn CaptureSource>,
        config: HlsConfig,
        spawner: Arc<dyn FfmpegSpawner>,
        probe: Arc<dyn EncoderProbe>,
    ) -> Result<Self, HlsError> {
        Self::start_with_clock(source, config, spawner, probe, Arc::new(SystemClock))
    }

    /// Start a generation that must append to an existing playlist.
    ///
    /// This is the console-switch path: the previous pipeline has stopped but
    /// its playlist and segments are still on disk. The first ffmpeg argv uses
    /// `append_list+discont_start`, so controllers and players keep the media
    /// sequence increasing and see an explicit discontinuity instead of a
    /// truncated playlist.
    pub fn start_restarted_with_spawner_and_probe(
        source: Box<dyn CaptureSource>,
        config: HlsConfig,
        spawner: Arc<dyn FfmpegSpawner>,
        probe: Arc<dyn EncoderProbe>,
    ) -> Result<Self, HlsError> {
        Self::start_with_clock_restart(source, config, spawner, probe, Arc::new(SystemClock), true)
    }

    /// Start with an injected process factory, encoder probe, and clock.
    fn start_with_clock(
        source: Box<dyn CaptureSource>,
        config: HlsConfig,
        spawner: Arc<dyn FfmpegSpawner>,
        probe: Arc<dyn EncoderProbe>,
        clock: Arc<dyn HlsClock>,
    ) -> Result<Self, HlsError> {
        Self::start_with_clock_restart(source, config, spawner, probe, clock, false)
    }

    /// Start with an injected process factory, encoder probe, clock, and
    /// initial-generation semantics.
    fn start_with_clock_restart(
        source: Box<dyn CaptureSource>,
        config: HlsConfig,
        spawner: Arc<dyn FfmpegSpawner>,
        probe: Arc<dyn EncoderProbe>,
        clock: Arc<dyn HlsClock>,
        restart: bool,
    ) -> Result<Self, HlsError> {
        let mut config = config.validated()?;
        let declared = source.format();
        let compressed = CompressedCodec::from_pixel_format(declared.pixel_format);
        let stream_copy =
            compressed.is_some_and(|codec| codec.matches_encoder(config.video_encoder));
        // A stream copy muxes the source bitstream and never invokes the
        // configured encoder, so a hardware encoder that ffmpeg cannot start is
        // irrelevant. Only a real (re-)encode requires the availability probe.
        if !stream_copy {
            validate_encoder_runtime(&config, probe.as_ref())?;
        }
        ensure_supported(declared.pixel_format)?;
        create_output_dir(&config)?;

        let manifest = config.manifest_path();
        let status = HlsStatus::starting(manifest.clone());
        status.set_audio_intent(config.audio.as_ref());
        // The feeder converts BGRA/MJPEG/YUYV/NV12 to packed RGB24 in Rust;
        // P010 is passed through byte-for-byte, and compressed H.264/HEVC/AV1
        // access units are written to a compressed ffmpeg input. Store the exact
        // layout so argv and the feeder cannot disagree after a `/codec` restart
        // or size change.
        config.input_pixel_format = normalized_input_format(declared.pixel_format);
        let expected = initial_dimensions(&config, declared);

        let child_slot: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
        let sink = match expected {
            Some((width, height)) => {
                match spawner.spawn_generation(&config, width, height, restart) {
                    Ok(spawned) => {
                        *child_slot
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner()) = spawned.child;
                        Some(spawned.sink)
                    }
                    Err(error) => {
                        status.set_failed(error.to_string());
                        return Err(error);
                    }
                }
            }
            None => None,
        };

        let cancel = Arc::new(Notify::new());
        let task = tokio::spawn(run_pipeline(
            source,
            config.clone(),
            declared,
            expected,
            spawner,
            status.clone(),
            child_slot.clone(),
            cancel.clone(),
            sink,
            clock,
            restart,
        ));

        Ok(Self {
            config,
            manifest,
            status,
            task: Some(task),
            child: child_slot,
            cancel,
            stopped: false,
        })
    }

    /// True while the frame task is alive and has not been stopped.
    pub fn is_running(&self) -> bool {
        !self.stopped && matches!(self.status.state(), HlsState::Starting | HlsState::Running)
    }

    /// Playlist the controller proxies.
    pub fn manifest_path(&self) -> &Path {
        &self.manifest
    }

    /// Directory containing the playlist and segments.
    pub fn output_dir(&self) -> &Path {
        &self.config.output_dir
    }

    /// Configuration this pipeline runs with.
    pub fn config(&self) -> &HlsConfig {
        &self.config
    }

    /// Cloneable status for `/api/v1/connection`.
    pub fn status(&self) -> HlsStatus {
        self.status.clone()
    }

    /// Kill ffmpeg, abort and await the frame task, and stop the source.
    ///
    /// Idempotent: later calls are no-ops.
    pub async fn stop(&mut self) -> Result<(), HlsError> {
        if self.stopped {
            return Ok(());
        }
        self.stopped = true;

        kill_child(&self.child).await;
        // Ask the task to leave its frame wait so the source's `stop()` runs
        // and the device/socket is released. `notify_one` stores a permit, so a
        // stop that races the loop cannot be lost.
        self.cancel.notify_one();

        let mut task_error = None;
        if let Some(mut task) = self.task.take() {
            match tokio::time::timeout(std::time::Duration::from_secs(2), &mut task).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) if error.is_cancelled() => {}
                Ok(Err(error)) => task_error = Some(error.to_string()),
                Err(_) => {
                    // A source that ignores cancellation cannot hold shutdown.
                    task.abort();
                    if tokio::time::timeout(CHILD_EXIT_TIMEOUT, &mut task)
                        .await
                        .is_err()
                    {
                        warn!("HLS frame task did not stop after abort; abandoning it");
                    }
                }
            }
        }
        // A lazily spawned child may have been stored between the first kill
        // and the task abort.
        kill_child(&self.child).await;

        if let Some(message) = task_error {
            self.status
                .set_failed(format!("HLS frame task failed: {message}"));
            return Err(HlsError::Task { message });
        }
        self.status.set_stopped("HLS pipeline stopped");
        Ok(())
    }
}

impl Drop for HlsPipeline {
    fn drop(&mut self) {
        self.cancel.notify_one();
        if let Some(task) = self.task.take() {
            task.abort();
        }
        // The child was spawned with `kill_on_drop`, so dropping the handle is
        // enough; this also covers a lazily spawned child.
        if let Ok(mut slot) = self.child.lock() {
            slot.take();
        }
    }
}

/// Factory that opens a fresh capture source for a new pipeline generation.
///
/// A restart must not reuse a source that the old frame task owned: capture
/// backends release their device/socket in `stop()`, so a new source is opened
/// from the same registry after the old pipeline has stopped.
pub type HlsSourceFactory = Arc<dyn Fn() -> Result<Box<dyn CaptureSource>, HlsError> + Send + Sync>;

/// A hardware restart that was explicitly allowed to use software instead.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HlsEncoderFallback {
    /// Hardware encoder the caller asked for.
    pub requested: HlsEncoder,
    /// Software encoder actually applied.
    pub applied: HlsEncoder,
    /// Why the hardware encoder could not start.
    pub reason: String,
}

/// Result of a successful HLS restart.
#[derive(Clone, Debug)]
pub struct HlsRestartOutcome {
    /// Live pipeline status.
    pub status: HlsStatus,
    /// Encoder the caller requested.
    pub requested_encoder: HlsEncoder,
    /// Encoder the new pipeline actually runs.
    pub applied_encoder: HlsEncoder,
    /// Present only when an explicit software fallback was used.
    pub fallback: Option<HlsEncoderFallback>,
}

/// Owns the current [`HlsPipeline`] so it can be stopped and restarted.
///
/// `POST /codec` uses [`HlsController::restart_with_encoder`] to apply a codec
/// override to the running HLS stream. The controller is cloneable; every
/// clone shares the same pipeline slot, configuration, and status.
#[derive(Clone)]
pub struct HlsController {
    pipeline: Arc<tokio::sync::Mutex<Option<HlsPipeline>>>,
    config: Arc<Mutex<HlsConfig>>,
    status: Arc<Mutex<HlsStatus>>,
    source_factory: HlsSourceFactory,
    spawner: Arc<dyn FfmpegSpawner>,
    probe: Arc<dyn EncoderProbe>,
}

impl HlsController {
    /// Build a controller that spawns the system ffmpeg for each generation.
    ///
    /// Hardware encoder requests are checked against `ffmpeg -encoders` before
    /// any pipeline starts; nothing is assumed from the encoder name.
    pub fn new(source_factory: HlsSourceFactory, config: HlsConfig) -> Self {
        Self::with_spawner_and_probe(
            source_factory,
            config,
            Arc::new(SystemFfmpegSpawner),
            Arc::new(SystemEncoderProbe::new()),
        )
    }

    /// Build a controller with an injected process factory, for tests.
    ///
    /// The default probe knows only software encoders; tests that exercise a
    /// hardware restart must inject an explicit probe with
    /// [`Self::with_spawner_and_probe`].
    pub fn with_spawner(
        source_factory: HlsSourceFactory,
        config: HlsConfig,
        spawner: Arc<dyn FfmpegSpawner>,
    ) -> Self {
        Self::with_spawner_and_probe(
            source_factory,
            config,
            spawner,
            Arc::new(StaticEncoderProbe::software()),
        )
    }

    /// Build a controller with an injected process factory and encoder probe.
    pub fn with_spawner_and_probe(
        source_factory: HlsSourceFactory,
        config: HlsConfig,
        spawner: Arc<dyn FfmpegSpawner>,
        probe: Arc<dyn EncoderProbe>,
    ) -> Self {
        Self {
            pipeline: Arc::new(tokio::sync::Mutex::new(None)),
            config: Arc::new(Mutex::new(config)),
            status: Arc::new(Mutex::new(HlsStatus::not_configured())),
            source_factory,
            spawner,
            probe,
        }
    }

    /// Configuration of the current (or next) pipeline generation.
    pub fn config(&self) -> HlsConfig {
        lock(&self.config).clone()
    }

    /// Cloneable status of the current pipeline generation.
    pub fn status(&self) -> HlsStatus {
        lock(&self.status).clone()
    }

    /// True while the current pipeline is starting or running.
    pub fn is_running(&self) -> bool {
        matches!(
            self.status().state(),
            HlsState::Starting | HlsState::Running
        )
    }

    /// Open a source and start a pipeline without touching controller state.
    fn open_and_start(&self, config: HlsConfig) -> Result<HlsPipeline, HlsError> {
        let source = (self.source_factory)()?;
        HlsPipeline::start_with_spawner_and_probe(
            source,
            config,
            self.spawner.clone(),
            self.probe.clone(),
        )
    }

    /// Start the pipeline if it is not already running.
    ///
    /// A source or spawn failure returns a typed error and stores `failed`
    /// status; no success is claimed.
    pub async fn start(&self) -> Result<HlsStatus, HlsError> {
        let mut pipeline = self.pipeline.lock().await;
        if pipeline.is_some() {
            return Ok(self.status());
        }
        let config = self.config();
        match self.open_and_start(config) {
            Ok(started) => {
                let status = started.status();
                *lock(&self.status) = status.clone();
                *pipeline = Some(started);
                Ok(status)
            }
            Err(error) => {
                *lock(&self.status) = HlsStatus::failed(error.to_string());
                Err(error)
            }
        }
    }

    /// Start the pipeline from an already-open source as a fresh generation.
    ///
    /// The caller has opened the source itself, so no source factory is
    /// consulted. A failure leaves the controller stopped with `failed` status;
    /// the caller is responsible for restoring the old source (and should not
    /// report success). Console switches should use
    /// [`Self::start_restarted_with_source`] so an existing playlist is
    /// appended to rather than truncated.
    pub async fn start_with_source(
        &self,
        source: Box<dyn CaptureSource>,
    ) -> Result<HlsStatus, HlsError> {
        let mut pipeline = self.pipeline.lock().await;
        self.start_with_source_locked_restart(&mut pipeline, source, false)
            .await
    }

    /// Start a console-switch generation from an already-open source.
    ///
    /// The previous pipeline must already be stopped. Its playlist and segments
    /// stay on disk; the new generation uses `append_list+discont_start` so the
    /// media sequence keeps increasing and players see an explicit
    /// discontinuity at the console boundary.
    pub async fn start_restarted_with_source(
        &self,
        source: Box<dyn CaptureSource>,
    ) -> Result<HlsStatus, HlsError> {
        let mut pipeline = self.pipeline.lock().await;
        self.start_with_source_locked_restart(&mut pipeline, source, true)
            .await
    }

    async fn start_with_source_locked_restart(
        &self,
        pipeline: &mut Option<HlsPipeline>,
        source: Box<dyn CaptureSource>,
        restart: bool,
    ) -> Result<HlsStatus, HlsError> {
        if pipeline.is_some() {
            return Ok(self.status());
        }
        let config = self.config();
        let started = if restart {
            HlsPipeline::start_restarted_with_spawner_and_probe(
                source,
                config,
                self.spawner.clone(),
                self.probe.clone(),
            )
        } else {
            HlsPipeline::start_with_spawner_and_probe(
                source,
                config,
                self.spawner.clone(),
                self.probe.clone(),
            )
        };
        match started {
            Ok(started) => {
                let status = started.status();
                *lock(&self.status) = status.clone();
                *pipeline = Some(started);
                Ok(status)
            }
            Err(error) => {
                *lock(&self.status) = HlsStatus::failed(error.to_string());
                Err(error)
            }
        }
    }

    /// Replace the running generation with a new source, or start it when the
    /// previous generation was already stopped.
    ///
    /// The old pipeline is stopped before the new source is used so capture
    /// backends release their device/socket. A failed start leaves this
    /// controller stopped; [`Self::start_with_source`] can restore a previous
    /// source supplied by the caller.
    pub async fn restart_or_start_with_source(
        &self,
        source: Box<dyn CaptureSource>,
    ) -> Result<HlsStatus, HlsError> {
        let mut pipeline = self.pipeline.lock().await;
        let restarted = if let Some(mut previous) = pipeline.take() {
            let _ = previous.stop().await;
            true
        } else {
            false
        };
        self.start_with_source_locked_restart(&mut pipeline, source, restarted)
            .await
    }

    /// Stop and drop the current pipeline.
    ///
    /// Idempotent when no pipeline is running. The status is updated from the
    /// pipeline's final state (normally `stopped`/`failed`).
    pub async fn stop(&self) -> Result<(), HlsError> {
        let mut pipeline = self.pipeline.lock().await;
        let Some(mut current) = pipeline.take() else {
            return Ok(());
        };
        let result = current.stop().await;
        *lock(&self.status) = current.status();
        result
    }

    /// Restart HLS with a different ffmpeg encoder.
    ///
    /// Hardware encoders are probed first. No software substitution happens on
    /// this method; use [`Self::restart_with_encoder_fallback`] when a caller
    /// has explicitly allowed a fallback.
    ///
    /// The old pipeline is stopped before the new source is opened. If the new
    /// generation cannot start, the previous configuration is restored with a
    /// fresh source. When restoration also fails, HLS is left stopped and the
    /// status/error reports both failures rather than claiming success.
    pub async fn restart_with_encoder(
        &self,
        encoder: HlsEncoder,
        bitrate_kbps: Option<u32>,
    ) -> Result<HlsStatus, HlsError> {
        self.restart_with_encoder_fallback(encoder, bitrate_kbps, false)
            .await
            .map(|outcome| outcome.status)
    }

    /// Restart HLS with an optional explicit software fallback.
    ///
    /// When `allow_software_fallback` is true and the requested hardware
    /// encoder is unavailable (or its VAAPI device is missing), the matching
    /// software encoder is started and the returned
    /// [`HlsRestartOutcome::fallback`] records exactly what happened. Without
    /// that opt-in the typed availability error is returned and the previous
    /// pipeline is restored when possible.
    pub async fn restart_with_encoder_fallback(
        &self,
        encoder: HlsEncoder,
        bitrate_kbps: Option<u32>,
        allow_software_fallback: bool,
    ) -> Result<HlsRestartOutcome, HlsError> {
        let mut pipeline = self.pipeline.lock().await;
        let Some(mut previous) = pipeline.take() else {
            return Err(HlsError::NotRunning);
        };

        let previous_config = self.config();
        // Stop before opening a second source: capture devices are exclusive and
        // the old frame task owns the current one.
        let _ = previous.stop().await;

        let mut next_config = previous_config.clone();
        next_config.video_encoder = encoder;
        if let Some(bitrate) = bitrate_kbps {
            next_config.bitrate_kbps = bitrate;
        }

        match self.open_and_start(next_config.clone()) {
            Ok(started) => {
                *lock(&self.config) = next_config;
                let status = started.status();
                *lock(&self.status) = status.clone();
                *pipeline = Some(started);
                Ok(HlsRestartOutcome {
                    status,
                    requested_encoder: encoder,
                    applied_encoder: encoder,
                    fallback: None,
                })
            }
            Err(start_error) => {
                let start_message = start_error.to_string();
                if allow_software_fallback && is_encoder_availability_error(&start_error) {
                    if let Some(fallback) = encoder.software_fallback() {
                        let mut fallback_config = next_config.clone();
                        fallback_config.video_encoder = fallback;
                        match self.open_and_start(fallback_config.clone()) {
                            Ok(started) => {
                                *lock(&self.config) = fallback_config;
                                let status = started.status();
                                *lock(&self.status) = status.clone();
                                *pipeline = Some(started);
                                return Ok(HlsRestartOutcome {
                                    status,
                                    requested_encoder: encoder,
                                    applied_encoder: fallback,
                                    fallback: Some(HlsEncoderFallback {
                                        requested: encoder,
                                        applied: fallback,
                                        reason: start_message,
                                    }),
                                });
                            }
                            Err(fallback_error) => {
                                let fallback_message = format!(
                                    "{start_message}; software fallback `{}` also failed: \
                                     {fallback_error}",
                                    fallback.ffmpeg_name()
                                );
                                return self
                                    .restore_previous(
                                        &mut pipeline,
                                        previous_config,
                                        HlsError::Restart {
                                            message: fallback_message,
                                        },
                                    )
                                    .await;
                            }
                        }
                    }
                }

                self.restore_previous(&mut pipeline, previous_config, start_error)
                    .await
            }
        }
    }

    /// Restore the previous generation after a failed restart.
    async fn restore_previous(
        &self,
        pipeline: &mut Option<HlsPipeline>,
        previous_config: HlsConfig,
        start_error: HlsError,
    ) -> Result<HlsRestartOutcome, HlsError> {
        let start_message = start_error.to_string();
        match self.open_and_start(previous_config.clone()) {
            Ok(restored) => {
                let status = restored.status();
                *lock(&self.status) = status.clone();
                *pipeline = Some(restored);
                Err(augment_restored_error(
                    start_error,
                    format!(
                        "; restored the previous pipeline with encoder `{}`",
                        previous_config.video_encoder.ffmpeg_name()
                    ),
                ))
            }
            Err(restore_error) => {
                let message = format!(
                    "{start_message}; restoring the previous pipeline with encoder `{}` also \
                     failed: {restore_error}",
                    previous_config.video_encoder.ffmpeg_name()
                );
                *lock(&self.status) = HlsStatus::failed(message.clone());
                Err(HlsError::Restart { message })
            }
        }
    }
}

fn is_encoder_availability_error(error: &HlsError) -> bool {
    matches!(
        error,
        HlsError::EncoderUnavailable { .. } | HlsError::VaapiDevice { .. }
    )
}

/// Keep the typed availability error while noting that the old pipeline was
/// restored, instead of flattening it into a generic restart error.
fn augment_restored_error(error: HlsError, suffix: String) -> HlsError {
    match error {
        HlsError::EncoderUnavailable {
            encoder,
            backend,
            message,
            remediation,
            available,
        } => HlsError::EncoderUnavailable {
            encoder,
            backend,
            message: format!("{message}{suffix}"),
            remediation,
            available,
        },
        HlsError::VaapiDevice {
            path,
            message,
            remediation,
        } => HlsError::VaapiDevice {
            path,
            message: format!("{message}{suffix}"),
            remediation,
        },
        other => HlsError::Restart {
            message: format!("{other}{suffix}"),
        },
    }
}

async fn kill_child(child: &Arc<Mutex<Option<Child>>>) {
    let child = child
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    if let Some(mut child) = child {
        let pid = child.id();
        // `start_kill` is SIGKILL on Unix. Wait for the reap, but never let a
        // child stuck in uninterruptible sleep hold node shutdown open.
        let _ = child.start_kill();
        if tokio::time::timeout(CHILD_EXIT_TIMEOUT, child.wait())
            .await
            .is_err()
        {
            warn!(
                pid = ?pid,
                timeout_ms = CHILD_EXIT_TIMEOUT.as_millis() as u64,
                "ffmpeg did not exit after SIGKILL; abandoning the child handle"
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_pipeline(
    mut source: Box<dyn CaptureSource>,
    config: HlsConfig,
    declared: FrameFormat,
    mut expected: Option<(u32, u32)>,
    spawner: Arc<dyn FfmpegSpawner>,
    status: HlsStatus,
    child: Arc<Mutex<Option<Child>>>,
    cancel: Arc<Notify>,
    mut sink: Option<Box<dyn FrameSink>>,
    clock: Arc<dyn HlsClock>,
    restart: bool,
) {
    let mut pacer = FramePacer::new(config.fps, clock.now());
    let compressed = CompressedCodec::from_pixel_format(config.input_pixel_format);
    let mut wrote_frame = false;
    loop {
        let frame = match tokio::select! {
            biased;
            _ = cancel.notified() => {
                status.set_stopped("HLS pipeline stopped");
                break;
            }
            frame = source.next_frame() => frame,
        } {
            Ok(frame) => frame,
            Err(MediaError::EndOfStream) => {
                status.set_stopped("capture source reached the end of its stream");
                break;
            }
            Err(error) => {
                status.set_failed(format!("capture source `{}` failed: {error}", source.id()));
                break;
            }
        };

        // ffmpeg's input timebase is `-r fps`, so only write frames that are
        // due. Dropping here keeps playlist media time close to wall time and
        // avoids converting a frame ffmpeg will never see. Compressed streams
        // are never paced away: dropping a non-keyframe would break the
        // reference chain, so every access unit must reach the muxer.
        if compressed.is_none() && !pacer.should_emit(clock.now()) {
            continue;
        }

        if frame.format().pixel_format != declared.pixel_format {
            status.set_failed(format!(
                "frame format `{}` does not match the source's declared `{}` format",
                frame.format().pixel_format,
                declared.pixel_format
            ));
            break;
        }

        let (width, height) = match expected {
            Some((expected_width, expected_height)) => {
                let frame_width = frame.format().width;
                let frame_height = frame.format().height;
                if compressed.is_some() {
                    // A compressed bitstream carries its own sequence-header
                    // geometry. ffmpeg handles an in-band change; there is no
                    // `-s` to restart, so a different frame size is not a
                    // configuration error here.
                } else if frame_width != expected_width || frame_height != expected_height {
                    if !dimensions_are_dynamic(&config) {
                        // Pinned dimensions are an explicit contract. Scaling is
                        // deliberately not silent: a frame of another size is a
                        // visible configuration failure, not a blurry stream.
                        let error = HlsError::FrameDimensions {
                            width: frame_width,
                            height: frame_height,
                            expected_width,
                            expected_height,
                        };
                        status.set_failed(error.to_string());
                        break;
                    }
                    if frame_width == 0 || frame_height == 0 {
                        status.set_failed("capture frame has zero dimensions");
                        break;
                    }

                    // The old child was started with the old `-s WxH`. Close
                    // its stdin so a partial segment can be flushed, then reap
                    // it before spawning the new generation. A dead child is
                    // never fed again: if the restart fails the pipeline ends
                    // as `failed`.
                    if let Some(mut writer) = sink.take() {
                        let _ = writer.close().await;
                    }
                    kill_child(&child).await;
                    match spawner.spawn_generation(&config, frame_width, frame_height, true) {
                        Ok(spawned) => {
                            *child
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner()) = spawned.child;
                            sink = Some(spawned.sink);
                        }
                        Err(error) => {
                            let error = HlsError::Restart {
                                message: format!(
                                    "ffmpeg could not restart for a frame-size change \
                                     {expected_width}x{expected_height} -> \
                                     {frame_width}x{frame_height}: {error}"
                                ),
                            };
                            status.set_failed(error.to_string());
                            break;
                        }
                    }
                    expected = Some((frame_width, frame_height));
                    // The frame that triggered the restart is already admitted.
                    // Rebase so a slow restart cannot make the feeder burst a
                    // backlog of frames into the new ffmpeg child.
                    pacer.rebase(clock.now());
                }
                (frame_width, frame_height)
            }
            None => {
                let width = frame.format().width;
                let height = frame.format().height;
                if width == 0 || height == 0 {
                    status.set_failed("capture frame has zero dimensions");
                    break;
                }
                match spawner.spawn_generation(&config, width, height, restart) {
                    Ok(spawned) => {
                        *child
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner()) = spawned.child;
                        sink = Some(spawned.sink);
                    }
                    Err(error) => {
                        status.set_failed(error.to_string());
                        break;
                    }
                }
                expected = Some((width, height));
                // Starting ffmpeg can take longer than one frame interval.
                // Rebase from the completed spawn rather than the frame's
                // arrival time so the first second is not a catch-up burst.
                pacer.rebase(clock.now());
                (width, height)
            }
        };

        let bytes = match convert_frame(&frame, declared.pixel_format, width, height) {
            Ok(bytes) => bytes,
            Err(error) => {
                status.set_failed(error.to_string());
                break;
            }
        };

        let Some(writer) = sink.as_mut() else {
            status.set_failed("ffmpeg input is not available");
            break;
        };
        if let Err(error) = writer.write(&bytes).await {
            status.set_failed(format!("writing a frame to ffmpeg failed: {error}"));
            break;
        }
        if !wrote_frame {
            wrote_frame = true;
            status.set_running();
        }
    }

    if let Some(writer) = sink.as_mut() {
        let _ = writer.close().await;
    }
    let _ = source.stop().await;
    if !wrote_frame && status.state() == HlsState::Starting {
        status.set_failed("HLS pipeline ended before writing a frame");
    }
}

/// Convert one frame into the packed RGB24 bytes ffmpeg expects.
fn convert_frame(
    frame: &Frame,
    expected_format: PixelFormat,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, HlsError> {
    let actual_format = frame.format().pixel_format;
    if actual_format != expected_format {
        return Err(HlsError::FormatMismatch {
            expected: expected_format,
            actual: actual_format,
        });
    }
    if frame.format().width != width || frame.format().height != height {
        return Err(HlsError::FrameDimensions {
            width: frame.format().width,
            height: frame.format().height,
            expected_width: width,
            expected_height: height,
        });
    }

    let data = frame.data();
    match expected_format {
        PixelFormat::Rgb24 => {
            let expected = byte_len(PixelFormat::Rgb24, width, height)?;
            if data.len() != expected {
                return Err(HlsError::FrameSize {
                    format: PixelFormat::Rgb24,
                    width,
                    height,
                    expected,
                    actual: data.len(),
                });
            }
            Ok(data.to_vec())
        }
        PixelFormat::Bgra | PixelFormat::Mjpeg | PixelFormat::Yuyv | PixelFormat::Nv12 => {
            ozma_encode::to_rgb24(frame.format(), data).map_err(|error| HlsError::Convert {
                format: expected_format,
                message: error.to_string(),
            })
        }
        PixelFormat::P010 => {
            let expected = byte_len(PixelFormat::P010, width, height)?;
            if data.len() != expected {
                return Err(HlsError::FrameSize {
                    format: PixelFormat::P010,
                    width,
                    height,
                    expected,
                    actual: data.len(),
                });
            }
            // P010 and ffmpeg `p010le` share the same semi-planar layout:
            // 16-bit little-endian luma followed by interleaved 16-bit UV.
            Ok(data.to_vec())
        }
        // A compressed access unit is written verbatim. ffmpeg owns the
        // bitstream parser, keyframe detection, and muxing; the feeder must not
        // reinterpret it as pixels.
        PixelFormat::H264 | PixelFormat::Hevc | PixelFormat::Av1 => Ok(data.to_vec()),
    }
}

fn byte_len(format: PixelFormat, width: u32, height: u32) -> Result<usize, HlsError> {
    let pixels = u64::from(width) * u64::from(height);
    let bytes = match format {
        PixelFormat::Rgb24 | PixelFormat::P010 => pixels.checked_mul(3),
        PixelFormat::Bgra => pixels.checked_mul(4),
        other => return Err(HlsError::UnsupportedFormat(other)),
    }
    .ok_or_else(|| {
        HlsError::InvalidConfig(format!(
            "frame dimensions {width}x{height} overflow a host buffer"
        ))
    })?;
    usize::try_from(bytes).map_err(|_| {
        HlsError::InvalidConfig(format!(
            "frame dimensions {width}x{height} overflow a host buffer"
        ))
    })
}

fn ensure_supported(format: PixelFormat) -> Result<(), HlsError> {
    match format {
        PixelFormat::Rgb24
        | PixelFormat::Bgra
        | PixelFormat::Mjpeg
        | PixelFormat::Yuyv
        | PixelFormat::Nv12
        | PixelFormat::P010
        | PixelFormat::H264
        | PixelFormat::Hevc
        | PixelFormat::Av1 => Ok(()),
    }
}

/// ffmpeg rawvideo input name for a captured pixel layout.
fn rawvideo_input_pixel_format(format: PixelFormat) -> Result<&'static str, HlsError> {
    match format {
        PixelFormat::Rgb24 | PixelFormat::Bgra => Ok("rgb24"),
        PixelFormat::P010 => Ok("p010le"),
        other => Err(HlsError::UnsupportedFormat(other)),
    }
}

/// Compressed codec carried by the configured input, if any.
fn compressed_input(config: &HlsConfig) -> Option<CompressedCodec> {
    CompressedCodec::from_pixel_format(config.input_pixel_format)
}

/// Capture layout that is actually fed to ffmpeg.
///
/// BGRA/MJPEG/YUYV/NV12 are converted to packed RGB24 in Rust; P010 passes
/// through byte-for-byte, and compressed H.264/HEVC/AV1 access units are
/// written to a compressed ffmpeg input.
fn normalized_input_format(format: PixelFormat) -> PixelFormat {
    match format {
        PixelFormat::Bgra | PixelFormat::Mjpeg | PixelFormat::Yuyv | PixelFormat::Nv12 => {
            PixelFormat::Rgb24
        }
        other => other,
    }
}

/// Codec family produced by the selected encoder, when it is an H.264/HEVC
/// encoder. MJPEG and AV1 have no live MPEG-TS keyframe detector here.
fn stream_codec(config: &HlsConfig) -> Option<CompressedCodec> {
    match config.video_encoder {
        HlsEncoder::H264
        | HlsEncoder::VaapiH264
        | HlsEncoder::NvencH264
        | HlsEncoder::QsvH264
        | HlsEncoder::V4l2m2mH264 => Some(CompressedCodec::H264),
        HlsEncoder::Hevc
        | HlsEncoder::VaapiHevc
        | HlsEncoder::NvencHevc
        | HlsEncoder::QsvHevc
        | HlsEncoder::V4l2m2mHevc => Some(CompressedCodec::Hevc),
        HlsEncoder::Av1Svt | HlsEncoder::Av1Aom | HlsEncoder::Av1Rav1e => {
            Some(CompressedCodec::Av1)
        }
        _ => None,
    }
}

/// True when the source bitstream can be muxed without invoking an encoder.
fn input_is_stream_copy(config: &HlsConfig) -> bool {
    compressed_input(config).is_some_and(|codec| codec.matches_encoder(config.video_encoder))
}

fn initial_dimensions(config: &HlsConfig, declared: FrameFormat) -> Option<(u32, u32)> {
    match (config.width, config.height) {
        (Some(width), Some(height)) => Some((width, height)),
        (None, None) if declared.width > 0 && declared.height > 0 => {
            Some((declared.width, declared.height))
        }
        (None, None) => None,
        _ => None, // rejected by HlsConfig::validate
    }
}

/// True when a later frame size may restart ffmpeg instead of failing.
///
/// Only a fully dynamic configuration may change size. Explicit
/// [`HlsConfig::width`]/[`HlsConfig::height`] pin the input contract;
/// [`HlsConfig::validate`] already rejects setting only one of them.
fn dimensions_are_dynamic(config: &HlsConfig) -> bool {
    config.width.is_none() && config.height.is_none()
}

fn create_output_dir(config: &HlsConfig) -> Result<(), HlsError> {
    std::fs::create_dir_all(&config.output_dir).map_err(|error| HlsError::OutputDirectory {
        path: config.output_dir.clone(),
        message: error.to_string(),
    })
}

/// Build the exact ffmpeg argument vector for `width`×`height` RGB24 input.
///
/// The binary itself is the first element. Tests assert this list directly; the
/// system spawner uses the same function, so argv and behavior cannot drift.
/// This is the first-generation argv; a restart generation additionally uses
/// [`ffmpeg_argv_for`] to append to the existing playlist.
pub fn ffmpeg_argv(config: &HlsConfig, width: u32, height: u32) -> Vec<String> {
    ffmpeg_argv_for(config, width, height, false)
}

/// Build the argv for a first run or for a restart after a frame-size change.
///
/// A restart keeps the same encoder, bitrate, segment duration, playlist size,
/// and output paths, but adds `append_list` (keep the existing playlist),
/// `discont_start` (mark the size change as an HLS discontinuity), and leaves
/// `delete_segments` on so the rolling window still prunes old segments. With
/// the default `-start_number 0`, ffmpeg continues segment file numbering from
/// the last filename in the appended playlist instead of overwriting it; that
/// was verified against ffmpeg n9.1 (`seg_00009.ts` was retained and followed
/// by `seg_00010.ts`/`seg_00011.ts`, media sequence 6 -> 9).
///
/// ffmpeg owns the encoded media timeline: each generation restarts it at zero,
/// and `discont_start` tells players not to interpolate across the boundary.
/// The feeder writes raw bytes only, so frame sequence/PTS order is unchanged.
fn ffmpeg_argv_for(config: &HlsConfig, width: u32, height: u32, restart: bool) -> Vec<String> {
    let mut argv = ffmpeg_stream_argv(config, width, height, config.audio.is_some());
    append_hls_output(
        &mut argv,
        config,
        restart,
        input_is_stream_copy(config)
            && compressed_input(config).is_some_and(CompressedCodec::uses_fmp4),
    );
    argv
}

/// Build the exact ffmpeg argv for a live MPEG-TS response.
///
/// This is the same input conversion, codec selection, hardware upload, GOP,
/// and color-signalling path as HLS ([`ffmpeg_argv_for`]); only the output
/// differs. A compressed H.264/HEVC source whose family matches
/// [`HlsConfig::video_encoder`] is muxed with `-c:v copy` instead of being
/// decoded and re-encoded.
pub fn ffmpeg_mpegts_argv(config: &HlsConfig, width: u32, height: u32) -> Vec<String> {
    // `/video` is a video-only MPEG-TS response; HLS audio is not muxed into it.
    let mut argv = ffmpeg_stream_argv(config, width, height, false);
    argv.extend([
        // Emit one packet per flush so the HTTP response carries a real
        // keyframe promptly instead of waiting for an internal buffer.
        "-flush_packets".to_owned(),
        "1".to_owned(),
        "-f".to_owned(),
        "mpegts".to_owned(),
        "pipe:1".to_owned(),
    ]);
    argv
}

/// Build the exact ffmpeg argv for a live fragmented-MP4 (fMP4) response.
///
/// AV1 is carried in fMP4 because mpegts muxes it as private data. The
/// `empty_moov` + `frag_keyframe` flags write a standalone `ftyp`/`moov` init
/// segment first and start a new fragment at each keyframe; the HTTP layer
/// commits only after it has both the init segment and a fragment whose first
/// sample is a sync sample.
pub fn ffmpeg_fmp4_argv(config: &HlsConfig, width: u32, height: u32) -> Vec<String> {
    // `/video` is a video-only fMP4 response; HLS audio is not muxed into it.
    let mut argv = ffmpeg_stream_argv(config, width, height, false);
    argv.extend([
        "-flush_packets".to_owned(),
        "1".to_owned(),
        "-movflags".to_owned(),
        "+frag_keyframe+empty_moov+default_base_moof".to_owned(),
        "-f".to_owned(),
        "mp4".to_owned(),
        "pipe:1".to_owned(),
    ]);
    argv
}

/// Format/encoder half of the argv, before the muxer/output arguments.
///
/// `include_audio` is true only for the HLS path. `/video` stays video-only so
/// it does not change its historical MPEG-TS/fMP4 contract when an operator
/// enables HLS audio.
fn ffmpeg_stream_argv(
    config: &HlsConfig,
    width: u32,
    height: u32,
    include_audio: bool,
) -> Vec<String> {
    let bitrate = format!("{}k", config.bitrate_kbps);
    let target = config.pixel_format;
    let compressed = compressed_input(config);
    let stream_copy = input_is_stream_copy(config);
    let audio = if include_audio {
        config.audio.as_ref()
    } else {
        None
    };
    let mut argv = vec![
        config.ffmpeg_bin.display().to_string(),
        "-hide_banner".to_owned(),
        "-loglevel".to_owned(),
        "warning".to_owned(),
    ];

    match compressed {
        Some(codec) => {
            // A compressed bitstream has no rawvideo geometry: ffmpeg parses
            // the sequence header. `-r` is the fallback timestamp base for
            // demuxers (notably raw HEVC) that do not synthesize PTS/DTS.
            argv.extend([
                "-f".to_owned(),
                codec.demuxer().to_owned(),
                "-r".to_owned(),
                config.fps.to_string(),
                "-i".to_owned(),
                "-".to_owned(),
            ]);
        }
        None => {
            let input_format =
                rawvideo_input_pixel_format(config.input_pixel_format).unwrap_or("rgb24");
            argv.extend([
                "-f".to_owned(),
                "rawvideo".to_owned(),
                "-pix_fmt".to_owned(),
                input_format.to_owned(),
                "-s".to_owned(),
                format!("{width}x{height}"),
                "-r".to_owned(),
                config.fps.to_string(),
                "-i".to_owned(),
                "-".to_owned(),
            ]);
        }
    }

    if let Some(audio) = audio {
        // PulseAudio input also works through PipeWire's pulse compatibility
        // server, which is how the node's monitor sources are exposed. The
        // monitor is a second, real input, never a synthesized silence source.
        //
        // `wallclock=0` makes the demuxer start at PTS 0 rather than the
        // current wall clock, so audio and the zero-based raw-video timeline
        // share an epoch. `fragment_size` bounds the monitor buffering (about
        // 21 ms at 48 kHz stereo s16) instead of leaving it to the server
        // default. The Rust feeder's bounded stdin writes provide the video
        // backpressure; ffmpeg's own packet queues remain bounded.
        argv.extend([
            "-f".to_owned(),
            "pulse".to_owned(),
            "-wallclock".to_owned(),
            "0".to_owned(),
            "-fragment_size".to_owned(),
            "4096".to_owned(),
            "-i".to_owned(),
            audio.source.clone(),
        ]);
        // Select exactly the video and monitor streams. Without explicit maps
        // ffmpeg could pick an unexpected audio stream or fail on a monitor
        // that exposes more than one channel layout.
        argv.extend([
            "-map".to_owned(),
            "0:v:0".to_owned(),
            "-map".to_owned(),
            "1:a:0".to_owned(),
        ]);
    } else {
        // Video-only is the historical behavior and is never silently replaced
        // by generated audio.
        argv.push("-an".to_owned());
    }

    if stream_copy {
        // The configured encoder already matches the source codec. ffmpeg must
        // only mux the access units; no encoder, filter, or profile option is
        // emitted because they would force a transcode.
        argv.extend(["-c:v".to_owned(), "copy".to_owned()]);
        if compressed == Some(CompressedCodec::Hevc) {
            // Raw HEVC demuxing leaves packet timestamps unset, which the
            // mpegts muxer refuses. Assign PTS/DTS from the packet index at
            // `-r fps` and tag the stream so players accept it as HEVC.
            argv.extend([
                "-bsf:v".to_owned(),
                "setts=pts=N:dts=N".to_owned(),
                "-tag:v".to_owned(),
                "hvc1".to_owned(),
            ]);
        }
        append_audio_output(&mut argv, audio);
        return argv;
    }

    // Convert the raw input to the requested 10-bit swscale format before a
    // software encoder. Hardware encoders either upload a P010 surface (VAAPI)
    // or accept `p010le` directly (NVENC). An 8-bit target keeps the historical
    // argv with no extra filter.
    let software_10bit_filter = target.is_10bit()
        && matches!(
            config.video_encoder,
            HlsEncoder::Hevc | HlsEncoder::Av1Svt | HlsEncoder::Av1Aom | HlsEncoder::Av1Rav1e
        );
    if software_10bit_filter {
        argv.extend(["-vf".to_owned(), "format=yuv420p10le".to_owned()]);
    }

    match config.video_encoder {
        HlsEncoder::H264 => argv.extend([
            "-c:v".to_owned(),
            "libx264".to_owned(),
            "-preset".to_owned(),
            "veryfast".to_owned(),
            "-tune".to_owned(),
            "zerolatency".to_owned(),
            "-b:v".to_owned(),
            bitrate,
        ]),
        HlsEncoder::Hevc => argv.extend([
            "-c:v".to_owned(),
            "libx265".to_owned(),
            "-preset".to_owned(),
            "ultrafast".to_owned(),
            "-tune".to_owned(),
            "zerolatency".to_owned(),
            "-b:v".to_owned(),
            bitrate,
        ]),
        HlsEncoder::Av1Svt => argv.extend([
            "-c:v".to_owned(),
            "libsvtav1".to_owned(),
            "-preset".to_owned(),
            "10".to_owned(),
            "-b:v".to_owned(),
            bitrate,
        ]),
        HlsEncoder::Av1Aom => argv.extend([
            "-c:v".to_owned(),
            "libaom-av1".to_owned(),
            "-cpu-used".to_owned(),
            "8".to_owned(),
            "-row-mt".to_owned(),
            "1".to_owned(),
            "-b:v".to_owned(),
            bitrate,
        ]),
        HlsEncoder::Av1Rav1e => argv.extend([
            "-c:v".to_owned(),
            "librav1e".to_owned(),
            "-speed".to_owned(),
            "10".to_owned(),
            "-b:v".to_owned(),
            bitrate,
        ]),
        HlsEncoder::Mjpeg => argv.extend([
            "-c:v".to_owned(),
            "mjpeg".to_owned(),
            "-q:v".to_owned(),
            "5".to_owned(),
        ]),
        HlsEncoder::VaapiH264 | HlsEncoder::VaapiHevc => {
            let upload = config
                .video_encoder
                .vaapi_upload_filter(target)
                .unwrap_or("format=nv12,hwupload");
            argv.extend([
                "-vaapi_device".to_owned(),
                config.vaapi_device.display().to_string(),
                "-vf".to_owned(),
                upload.to_owned(),
                "-c:v".to_owned(),
                config.video_encoder.ffmpeg_name().to_owned(),
                // VAAPI's `auto` rate-control mode is not a CBR contract: on
                // Intel iHD it overshot a `-b:v` target by 22-25% on moderate
                // content. Naming CBR selects the driver's constant-bitrate
                // mode instead of leaving it to a VBR-ish auto choice. Both iHD
                // and Mesa expose it.
                "-rc_mode".to_owned(),
                "CBR".to_owned(),
                "-b:v".to_owned(),
                bitrate,
            ]);
        }
        HlsEncoder::NvencH264 | HlsEncoder::NvencHevc => {
            argv.extend([
                "-c:v".to_owned(),
                config.video_encoder.ffmpeg_name().to_owned(),
            ]);
            // `-gpu` is an NVENC AVOption only. Emitting it for any other
            // encoder would make ffmpeg reject the whole argv, so this stays
            // inside the NVENC arm.
            if let Some(gpu) = config.nvenc_gpu {
                argv.extend(["-gpu".to_owned(), gpu.to_string()]);
            }
            argv.extend([
                "-preset".to_owned(),
                "p4".to_owned(),
                "-tune".to_owned(),
                "ll".to_owned(),
                "-rc".to_owned(),
                "cbr".to_owned(),
                "-b:v".to_owned(),
                bitrate,
            ]);
        }
        HlsEncoder::QsvH264 | HlsEncoder::QsvHevc => argv.extend([
            "-c:v".to_owned(),
            config.video_encoder.ffmpeg_name().to_owned(),
            "-preset".to_owned(),
            "veryfast".to_owned(),
            "-b:v".to_owned(),
            bitrate,
        ]),
        HlsEncoder::V4l2m2mH264 | HlsEncoder::V4l2m2mHevc => argv.extend([
            "-c:v".to_owned(),
            config.video_encoder.ffmpeg_name().to_owned(),
            "-b:v".to_owned(),
            bitrate,
        ]),
    }

    // Pin the encoded profile/bit depth. Without an explicit 4:2:0 target
    // ffmpeg may choose 4:4:4 (libx264 yuv444p, NVENC gbrp), which HLS/browser
    // decoders commonly reject. VAAPI's uploaded surface determines its format;
    // its filter above is the only bit-depth control.
    if let Some(profile) = config.video_encoder.hls_profile_for(target) {
        argv.extend(["-profile:v".to_owned(), profile.to_owned()]);
    }
    if let Some(pixel_format) = config.video_encoder.hls_pixel_format_for(target) {
        argv.extend(["-pix_fmt".to_owned(), pixel_format.to_owned()]);
    }

    // Propagate color signaling. ffmpeg's muxer/encoder carries these into the
    // HEVC/AV1 sequence headers, which `ffprobe` reports as color_primaries,
    // color_transfer, and color_space. `--hls-hdr` supplies the BT.2020/PQ
    // defaults for any field the operator did not set.
    let color = config.color_metadata();
    for (flag, value) in [
        ("-color_primaries", color.primaries),
        ("-color_trc", color.transfer),
        ("-colorspace", color.matrix),
    ] {
        if let Some(value) = value {
            argv.extend([flag.to_owned(), value]);
        }
    }
    if let Some(filter) = color_bitstream_filter(config) {
        argv.extend(["-bsf:v".to_owned(), filter]);
    }

    // Keep GOPs aligned with segment boundaries. `-hls_time` can only cut a
    // segment at a keyframe, so without this libx264's default 250-frame GOP
    // made `-hls_time 1` produce 50-second segments at 5 fps (see
    // docs/gate2-live-qmp-report.md, Finding 2). `-g` sets the fixed interval;
    // `-keyint_min`/`-sc_threshold 0` stop scene changes from drifting it on
    // software encoders; `-force_key_frames` closes a segment on time even
    // when fps × segment_seconds is fractional. Hardware wrappers do not all
    // honour the software-only flags, so they receive only `-g` and the force
    // expression.
    let gop = config.gop_frames();
    argv.extend(["-g".to_owned(), gop.to_string()]);
    if !config.video_encoder.is_hardware() {
        argv.extend([
            "-keyint_min".to_owned(),
            gop.to_string(),
            "-sc_threshold".to_owned(),
            "0".to_owned(),
        ]);
    }
    argv.extend([
        "-force_key_frames".to_owned(),
        config.force_key_frames_expr(),
    ]);

    append_audio_output(&mut argv, audio);
    argv
}

/// Append the AAC encoder arguments for an audio-enabled generation.
///
/// `aresample=async=1:first_pts=0` aligns the monitor to the same zero-based
/// media timeline as the raw video input and lets ffmpeg insert/drop samples
/// when the monitor clock drifts. The bitrate is a real bounded `-b:a` target,
/// not a claim about the produced sample rate.
fn append_audio_output(argv: &mut Vec<String>, audio: Option<&HlsAudioConfig>) {
    let Some(audio) = audio else {
        return;
    };
    argv.extend([
        "-af".to_owned(),
        "aresample=async=1:first_pts=0".to_owned(),
        "-c:a".to_owned(),
        audio.encoder().to_owned(),
        "-b:a".to_owned(),
        format!("{}k", audio.bitrate_kbps),
        "-ar".to_owned(),
        "48000".to_owned(),
        "-ac".to_owned(),
        "2".to_owned(),
    ]);
}

/// Append the shared HLS muxer arguments.
///
/// `fmp4` is used for an AV1 stream copy: mpegts muxes AV1 as opaque private
/// data, while fragmented MP4 gives players a real AV1 track and an init
/// segment. All other HLS output keeps the historical MPEG-TS segments.
fn append_hls_output(argv: &mut Vec<String>, config: &HlsConfig, restart: bool, fmp4: bool) {
    if fmp4 {
        argv.extend([
            "-hls_segment_type".to_owned(),
            "fmp4".to_owned(),
            "-hls_fmp4_init_filename".to_owned(),
            "init.mp4".to_owned(),
        ]);
    }
    let segment_pattern = if fmp4 {
        config.output_dir.join("seg_%05d.m4s")
    } else {
        config.segment_pattern()
    };
    argv.extend([
        // Bound the muxer's packet queue. This is a muxer option in n9.1 (it
        // is not accepted on an input URL), so it is applied to the HLS output.
        "-thread_queue_size".to_owned(),
        "512".to_owned(),
        "-f".to_owned(),
        "hls".to_owned(),
        "-hls_time".to_owned(),
        format_seconds(config.segment_seconds),
        "-hls_list_size".to_owned(),
        config.playlist_size.to_string(),
        // Remove segments that fall out of the rolling playlist. Without this
        // flag the output directory grows without bound. A restart keeps the
        // old entries and appends new ones instead of truncating the playlist;
        // `discont_start` marks the dimensions/timebase switch so players do
        // not decode across it as if it were continuous.
        "-hls_flags".to_owned(),
        if restart {
            "delete_segments+append_list+discont_start".to_owned()
        } else {
            "delete_segments".to_owned()
        },
        "-hls_segment_filename".to_owned(),
        segment_pattern.display().to_string(),
        config.manifest_path().display().to_string(),
    ]);
}

fn format_seconds(value: f32) -> String {
    let mut text = format!("{value:.3}");
    while text.contains('.') && text.ends_with('0') {
        text.pop();
    }
    if text.ends_with('.') {
        text.pop();
    }
    text
}

/// Unauthenticated HLS file service, mounted at `/stream`.
///
/// `ServeDir` rejects `..` components, so a request cannot escape `output_dir`.
pub fn stream_router(output_dir: impl Into<PathBuf>) -> Router {
    Router::new().nest_service("/stream", ServeDir::new(output_dir.into()))
}

/// Deterministic MPEG-TS fixtures and fakes shared by the HLS unit tests and
/// the `/video` route tests. Test-only: production never uses these bytes.
#[cfg(test)]
pub mod mpegts_test_support {
    use std::collections::VecDeque;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Poll};

    use super::*;

    /// One 188-byte MPEG-TS packet carrying `payload` (PES header included
    /// when `pusi` is set).
    pub fn ts_packet(pid: u16, pusi: bool, counter: u8, payload: &[u8]) -> Vec<u8> {
        let mut packet = vec![0u8; 188];
        packet[0] = 0x47;
        packet[1] = (if pusi { 0x40 } else { 0 }) | ((pid >> 8) as u8 & 0x1F);
        packet[2] = pid as u8;
        packet[3] = 0x10 | (counter & 0x0F);
        let length = payload.len().min(184);
        packet[4..4 + length].copy_from_slice(&payload[..length]);
        packet[4 + length..].fill(0xFF);
        packet
    }

    /// A PES video packet with one Annex-B access unit.
    pub fn ts_video_packet(codec: HlsEncoder, keyframe: bool, counter: u8) -> Vec<u8> {
        let nal = match (codec, keyframe) {
            (HlsEncoder::Hevc, true) => vec![0x00, 0x00, 0x00, 0x01, 0x26, 0x01, 0xAA],
            (HlsEncoder::Hevc, false) => vec![0x00, 0x00, 0x00, 0x01, 0x02, 0x01, 0xAA],
            (_, true) => vec![0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84],
            (_, false) => vec![0x00, 0x00, 0x00, 0x01, 0x41, 0x9A, 0x02],
        };
        let mut payload = vec![0x00, 0x00, 0x01, 0xE0, 0x00, 0x00, 0x80, 0x00, 0x00];
        payload.extend_from_slice(&nal);
        ts_packet(0x100, true, counter, &payload)
    }

    /// A single-packet fixture.
    pub fn mpegts_fixture(codec: HlsEncoder, keyframe: bool) -> Vec<u8> {
        ts_video_packet(codec, keyframe, 0)
    }

    /// `count` repeated packets, useful for exercising back-pressure and
    /// disconnect cleanup.
    pub fn mpegts_repeated(codec: HlsEncoder, keyframe: bool, count: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(count * 188);
        for index in 0..count {
            out.extend_from_slice(&ts_video_packet(codec, keyframe, (index & 0x0F) as u8));
        }
        out
    }

    /// One ISO-BMFF box with a 32-bit size and no extended header.
    pub fn mp4_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + payload.len());
        out.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    /// A `moof`/`mdat` fragment whose first sample is (non-)sync.
    fn fmp4_fragment(keyframe: bool) -> Vec<u8> {
        let mut trun = Vec::new();
        trun.extend_from_slice(&0x0000_0205u32.to_be_bytes()); // data offset + first flags + size
        trun.extend_from_slice(&1u32.to_be_bytes()); // sample_count
        trun.extend_from_slice(&0i32.to_be_bytes()); // data_offset
        let sample_flags = if keyframe {
            0x0200_0000u32
        } else {
            0x0101_0000
        };
        trun.extend_from_slice(&sample_flags.to_be_bytes());
        trun.extend_from_slice(&4u32.to_be_bytes()); // sample_size
        let traf = mp4_box(b"traf", &mp4_box(b"trun", &trun));
        let mut out = mp4_box(b"moof", &traf);
        out.extend_from_slice(&mp4_box(b"mdat", &[0x0A, 0x0B, 0x0C, 0x0D]));
        out
    }

    /// A minimal fMP4 init segment + one (non-)keyframe fragment.
    pub fn fmp4_fixture(keyframe: bool) -> Vec<u8> {
        let ftyp = mp4_box(b"ftyp", b"av01\0\0\0\0");
        let moov = mp4_box(b"moov", b"ozma-test-init");
        let mut out = Vec::new();
        out.extend_from_slice(&ftyp);
        out.extend_from_slice(&moov);
        out.extend_from_slice(&fmp4_fragment(keyframe));
        out
    }

    /// An init segment followed by a non-keyframe fragment and then a keyframe
    /// fragment, so a live fMP4 reader must not commit mid-GOP.
    pub fn fmp4_with_leading_non_keyframe() -> Vec<u8> {
        let ftyp = mp4_box(b"ftyp", b"av01\0\0\0\0");
        let moov = mp4_box(b"moov", b"ozma-test-init");
        let mut out = Vec::new();
        out.extend_from_slice(&ftyp);
        out.extend_from_slice(&moov);
        out.extend_from_slice(&fmp4_fragment(false));
        out.extend_from_slice(&fmp4_fragment(true));
        out
    }

    /// A bounded-read async reader over canned bytes.
    pub struct CannedReader {
        data: Vec<u8>,
        position: usize,
        chunk: usize,
    }

    impl CannedReader {
        pub fn new(data: Vec<u8>, chunk: usize) -> Self {
            Self {
                data,
                position: 0,
                chunk: chunk.max(1),
            }
        }
    }

    impl AsyncRead for CannedReader {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buffer: &mut tokio::io::ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            let remaining = &self.data[self.position..];
            let length = remaining.len().min(buffer.remaining()).min(self.chunk);
            if length == 0 {
                return Poll::Ready(Ok(()));
            }
            buffer.put_slice(&remaining[..length]);
            self.position += length;
            Poll::Ready(Ok(()))
        }
    }

    /// Sink that records writes and close for assertions.
    pub struct TestFrameSink {
        pub writes: Arc<Mutex<Vec<Vec<u8>>>>,
        pub closed: Arc<AtomicBool>,
    }

    #[async_trait]
    impl FrameSink for TestFrameSink {
        async fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
            self.writes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(bytes.to_vec());
            Ok(())
        }

        async fn close(&mut self) -> io::Result<()> {
            self.closed.store(true, Ordering::SeqCst);
            Ok(())
        }
    }

    /// Recording MPEG-TS spawner with canned output.
    pub struct RecordingMpegTsSpawner {
        pub argv: Arc<Mutex<Vec<Vec<String>>>>,
        pub writes: Arc<Mutex<Vec<Vec<u8>>>>,
        pub closed: Arc<AtomicBool>,
        pub spawns: Arc<AtomicUsize>,
        pub fail: Option<String>,
        data: Vec<u8>,
        chunk: usize,
    }

    impl RecordingMpegTsSpawner {
        pub fn new(codec: HlsEncoder, keyframe: bool) -> Self {
            Self::with_data(mpegts_fixture(codec, keyframe))
        }

        /// A spawner that returns a minimal fMP4 stream.
        pub fn fmp4(keyframe: bool) -> Self {
            Self::with_data(fmp4_fixture(keyframe))
        }

        pub fn with_data(data: Vec<u8>) -> Self {
            Self {
                argv: Arc::new(Mutex::new(Vec::new())),
                writes: Arc::new(Mutex::new(Vec::new())),
                closed: Arc::new(AtomicBool::new(false)),
                spawns: Arc::new(AtomicUsize::new(0)),
                fail: None,
                data,
                chunk: 188,
            }
        }

        pub fn with_chunk(mut self, chunk: usize) -> Self {
            self.chunk = chunk.max(1);
            self
        }

        pub fn failing(message: impl Into<String>) -> Self {
            Self {
                argv: Arc::new(Mutex::new(Vec::new())),
                writes: Arc::new(Mutex::new(Vec::new())),
                closed: Arc::new(AtomicBool::new(false)),
                spawns: Arc::new(AtomicUsize::new(0)),
                fail: Some(message.into()),
                data: Vec::new(),
                chunk: 188,
            }
        }

        pub fn argv(&self) -> Vec<String> {
            self.argv
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .first()
                .cloned()
                .unwrap_or_default()
        }
    }

    impl MpegTsSpawner for RecordingMpegTsSpawner {
        fn spawn_ts(
            &self,
            config: &HlsConfig,
            width: u32,
            height: u32,
        ) -> Result<SpawnedMpegTs, HlsError> {
            self.spawn_argv(config, ffmpeg_mpegts_argv(config, width, height))
        }

        fn spawn_fmp4(
            &self,
            config: &HlsConfig,
            width: u32,
            height: u32,
        ) -> Result<SpawnedMpegTs, HlsError> {
            self.spawn_argv(config, ffmpeg_fmp4_argv(config, width, height))
        }
    }

    impl RecordingMpegTsSpawner {
        fn spawn_argv(
            &self,
            config: &HlsConfig,
            argv: Vec<String>,
        ) -> Result<SpawnedMpegTs, HlsError> {
            self.spawns.fetch_add(1, Ordering::SeqCst);
            if let Some(message) = &self.fail {
                return Err(HlsError::Spawn {
                    bin: config.ffmpeg_bin.clone(),
                    message: message.clone(),
                });
            }
            self.argv
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(argv);
            Ok(SpawnedMpegTs {
                stdout: Box::new(CannedReader::new(self.data.clone(), self.chunk)),
                sink: Box::new(TestFrameSink {
                    writes: self.writes.clone(),
                    closed: self.closed.clone(),
                }),
                child: None,
            })
        }
    }

    /// Finite fake source that can optionally hang after its queue empties.
    pub struct TestTsSource {
        pub format: FrameFormat,
        frames: VecDeque<Result<Frame, MediaError>>,
        pub hang_when_empty: bool,
        pub stopped: Arc<AtomicBool>,
    }

    impl TestTsSource {
        pub fn new(
            format: FrameFormat,
            frames: Vec<Result<Frame, MediaError>>,
            hang_when_empty: bool,
        ) -> (Self, Arc<AtomicBool>) {
            let stopped = Arc::new(AtomicBool::new(false));
            (
                Self {
                    format,
                    frames: frames.into(),
                    hang_when_empty,
                    stopped: stopped.clone(),
                },
                stopped,
            )
        }

        pub fn rgb(
            width: u32,
            height: u32,
            count: usize,
            hang_when_empty: bool,
        ) -> (Self, Arc<AtomicBool>) {
            let frames = (0..count)
                .map(|index| {
                    Ok(Frame::with_data(
                        FrameFormat::rgb24(width, height),
                        index as u64,
                        0,
                        true,
                        vec![(index.wrapping_mul(37)) as u8; (width * height * 3) as usize],
                    )
                    .expect("valid RGB frame"))
                })
                .collect();
            Self::new(FrameFormat::rgb24(width, height), frames, hang_when_empty)
        }

        pub fn compressed(
            format: FrameFormat,
            count: usize,
            hang_when_empty: bool,
        ) -> (Self, Arc<AtomicBool>) {
            let frames = (0..count)
                .map(|index| {
                    Ok(
                        Frame::with_data(format, index as u64, 0, true, vec![index as u8; 64])
                            .expect("valid compressed frame"),
                    )
                })
                .collect();
            Self::new(format, frames, hang_when_empty)
        }
    }

    #[async_trait]
    impl CaptureSource for TestTsSource {
        fn id(&self) -> &str {
            "fake-mpegts"
        }

        fn format(&self) -> FrameFormat {
            self.format
        }

        async fn next_frame(&mut self) -> Result<Frame, MediaError> {
            if let Some(frame) = self.frames.pop_front() {
                return frame;
            }
            if self.hang_when_empty {
                std::future::pending::<()>().await;
            }
            Err(MediaError::EndOfStream)
        }

        async fn stop(&mut self) -> Result<(), MediaError> {
            self.stopped.store(true, Ordering::SeqCst);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
    use std::time::Duration;

    use super::*;
    use ozma_media::Frame;

    #[test]
    fn byte_len_rejects_u64_byte_count_overflow() {
        let error = byte_len(PixelFormat::Bgra, u32::MAX, u32::MAX).unwrap_err();
        assert!(matches!(error, HlsError::InvalidConfig(message) if message.contains("overflow")));
    }

    #[test]
    fn encoder_probe_rejects_oversized_listing_before_parsing() {
        let bytes = vec![b'x'; MAX_ENCODER_PROBE_BYTES as usize + 1];
        let error = read_encoder_probe(std::io::Cursor::new(bytes)).unwrap_err();
        assert!(error.contains("exceeds"));
    }

    #[test]
    fn encoder_probe_accepts_valid_listing() {
        let text = read_encoder_probe(std::io::Cursor::new(b" V..... h264\n".to_vec())).unwrap();
        assert!(text.contains("h264"));
    }

    fn temp_dir(label: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let serial = COUNTER.fetch_add(1, Ordering::Relaxed);
        let directory =
            std::env::temp_dir().join(format!("ozma-hls-{label}-{}-{serial}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).expect("create test directory");
        directory
    }

    #[tokio::test]
    async fn kill_child_reaps_a_real_generation_process() {
        let child = Command::new("sleep")
            .arg("60")
            .spawn()
            .expect("spawn a real child process");
        let pid = child.id();
        let slot = Arc::new(Mutex::new(Some(child)));

        tokio::time::timeout(Duration::from_secs(5), kill_child(&slot))
            .await
            .expect("kill_child must not wait forever");
        assert!(
            slot.lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .is_none(),
            "the child handle must be taken and reaped"
        );
        #[cfg(target_os = "linux")]
        if let Some(pid) = pid {
            assert!(
                !Path::new(&format!("/proc/{pid}")).exists(),
                "child {pid} was not reaped"
            );
        }
    }

    fn frame(format: FrameFormat, sequence: u64, data: Vec<u8>) -> Frame {
        Frame::with_data(format, sequence * 1_000, sequence, true, data).expect("valid frame")
    }

    fn rgb_frame(width: u32, height: u32, sequence: u64, fill: u8) -> Frame {
        let format = FrameFormat::rgb24(width, height);
        frame(format, sequence, vec![fill; (width * height * 3) as usize])
    }

    struct FakeSource {
        format: FrameFormat,
        frames: VecDeque<Result<Frame, MediaError>>,
        hang_when_empty: bool,
        stopped: Arc<AtomicBool>,
        clock: Option<(Arc<ManualClock>, Duration)>,
        seen_frame: bool,
    }

    impl FakeSource {
        fn new(
            format: FrameFormat,
            frames: Vec<Result<Frame, MediaError>>,
            hang_when_empty: bool,
        ) -> (Self, Arc<AtomicBool>) {
            let stopped = Arc::new(AtomicBool::new(false));
            (
                Self {
                    format,
                    frames: frames.into(),
                    hang_when_empty,
                    stopped: stopped.clone(),
                    clock: None,
                    seen_frame: false,
                },
                stopped,
            )
        }

        /// Timestamp frame `n` at `clock + n * step`, so the first frame is
        /// due exactly when the pipeline starts and tests drive the pacer
        /// without sleeping.
        fn with_clock(mut self, clock: Arc<ManualClock>, step: Duration) -> Self {
            self.clock = Some((clock, step));
            self
        }
    }

    #[async_trait]
    impl CaptureSource for FakeSource {
        fn id(&self) -> &str {
            "fake-hls"
        }

        fn format(&self) -> FrameFormat {
            self.format
        }

        async fn next_frame(&mut self) -> Result<Frame, MediaError> {
            if let Some(frame) = self.frames.pop_front() {
                if let Some((clock, step)) = self.clock.as_ref() {
                    if self.seen_frame {
                        clock.advance(*step);
                    }
                    self.seen_frame = true;
                }
                return frame;
            }
            if self.hang_when_empty {
                std::future::pending::<()>().await;
            }
            Err(MediaError::EndOfStream)
        }

        async fn stop(&mut self) -> Result<(), MediaError> {
            self.stopped.store(true, Ordering::SeqCst);
            Ok(())
        }
    }

    /// Real-time source used by the opt-in audio muxing test.
    struct PacedSource {
        format: FrameFormat,
        total: usize,
        remaining: usize,
        period: Duration,
        stopped: Arc<AtomicBool>,
    }

    impl PacedSource {
        fn new(format: FrameFormat, frames: usize, period: Duration) -> (Self, Arc<AtomicBool>) {
            let stopped = Arc::new(AtomicBool::new(false));
            (
                Self {
                    format,
                    total: frames,
                    remaining: frames,
                    period,
                    stopped: stopped.clone(),
                },
                stopped,
            )
        }
    }

    #[async_trait]
    impl CaptureSource for PacedSource {
        fn id(&self) -> &str {
            "paced-hls"
        }

        fn format(&self) -> FrameFormat {
            self.format
        }

        async fn next_frame(&mut self) -> Result<Frame, MediaError> {
            if self.remaining == 0 {
                return Err(MediaError::EndOfStream);
            }
            tokio::time::sleep(self.period).await;
            self.remaining -= 1;
            let sequence = (self.total - self.remaining) as u64;
            Ok(rgb_frame(
                self.format.width,
                self.format.height,
                sequence,
                sequence as u8,
            ))
        }

        async fn stop(&mut self) -> Result<(), MediaError> {
            self.stopped.store(true, Ordering::SeqCst);
            Ok(())
        }
    }

    /// Manually advanced monotonic clock for deterministic pacing tests.
    struct ManualClock {
        now: Mutex<Instant>,
    }

    impl ManualClock {
        fn new(start: Instant) -> Arc<Self> {
            Arc::new(Self {
                now: Mutex::new(start),
            })
        }

        fn advance(&self, step: Duration) {
            let mut now = self
                .now
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *now += step;
        }
    }

    impl HlsClock for ManualClock {
        fn now(&self) -> Instant {
            *self
                .now
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        }
    }

    struct RecordingSink {
        writes: Arc<Mutex<Vec<Vec<u8>>>>,
        fail_write: bool,
        closed: Arc<AtomicBool>,
        closed_token: Option<Arc<AtomicBool>>,
    }

    #[async_trait]
    impl FrameSink for RecordingSink {
        async fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
            if self.fail_write {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "ffmpeg closed the pipe",
                ));
            }
            self.writes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(bytes.to_vec());
            Ok(())
        }

        async fn close(&mut self) -> io::Result<()> {
            self.closed.store(true, Ordering::SeqCst);
            if let Some(token) = self.closed_token.as_ref() {
                token.store(true, Ordering::SeqCst);
            }
            Ok(())
        }
    }

    type RecordedSpawn = (u32, u32, Vec<String>);

    #[derive(Default)]
    struct RecordingSpawner {
        writes: Arc<Mutex<Vec<Vec<u8>>>>,
        spawns: Arc<Mutex<Vec<RecordedSpawn>>>,
        closed: Arc<AtomicBool>,
        closed_sinks: Arc<Mutex<Vec<Arc<AtomicBool>>>>,
        fail_spawn: Option<String>,
        /// 1-based spawn call that should fail, for restart-failure tests.
        fail_spawn_on: Option<usize>,
        fail_write: bool,
    }

    impl RecordingSpawner {
        fn record_spawn(
            &self,
            config: &HlsConfig,
            width: u32,
            height: u32,
            restart: bool,
        ) -> Result<SpawnedFfmpeg, HlsError> {
            let call = self
                .spawns
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .len()
                + 1;
            if let Some(message) = &self.fail_spawn {
                return Err(HlsError::Spawn {
                    bin: config.ffmpeg_bin.clone(),
                    message: message.clone(),
                });
            }
            if self.fail_spawn_on == Some(call) {
                return Err(HlsError::Spawn {
                    bin: config.ffmpeg_bin.clone(),
                    message: format!("fake restart spawn failure #{call}"),
                });
            }
            self.spawns
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push((
                    width,
                    height,
                    ffmpeg_argv_for(config, width, height, restart),
                ));
            let closed_token = Arc::new(AtomicBool::new(false));
            self.closed_sinks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(closed_token.clone());
            Ok(SpawnedFfmpeg {
                sink: Box::new(RecordingSink {
                    writes: self.writes.clone(),
                    fail_write: self.fail_write,
                    closed: self.closed.clone(),
                    closed_token: Some(closed_token),
                }),
                child: None,
            })
        }
    }

    impl FfmpegSpawner for RecordingSpawner {
        fn spawn(
            &self,
            config: &HlsConfig,
            width: u32,
            height: u32,
        ) -> Result<SpawnedFfmpeg, HlsError> {
            self.record_spawn(config, width, height, false)
        }

        fn spawn_generation(
            &self,
            config: &HlsConfig,
            width: u32,
            height: u32,
            restart: bool,
        ) -> Result<SpawnedFfmpeg, HlsError> {
            self.record_spawn(config, width, height, restart)
        }
    }

    fn spawner(recording: RecordingSpawner) -> Arc<dyn FfmpegSpawner> {
        Arc::new(recording)
    }

    async fn wait_until(mut condition: impl FnMut() -> bool) {
        for _ in 0..400 {
            if condition() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(condition(), "condition was not met before the timeout");
    }

    fn controller_factory(
        calls: Arc<AtomicUsize>,
        fail_on: Arc<Mutex<Vec<usize>>>,
        stopped: Arc<Mutex<Vec<Arc<AtomicBool>>>>,
    ) -> HlsSourceFactory {
        Arc::new(move || {
            let call = calls.fetch_add(1, Ordering::SeqCst) + 1;
            if fail_on
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .contains(&call)
            {
                return Err(HlsError::Source {
                    message: format!("fake source open failure #{call}"),
                });
            }
            let (source, flag) = FakeSource::new(
                FrameFormat::rgb24(2, 2),
                vec![Ok(rgb_frame(2, 2, 0, 0x55))],
                true,
            );
            stopped
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(flag);
            Ok(Box::new(source))
        })
    }

    #[test]
    fn defaults_are_the_documented_pipeline() {
        let config = HlsConfig::default();
        assert_eq!(config.segment_seconds, 1.0);
        assert_eq!(config.playlist_size, 4);
        assert_eq!(config.fps, 30);
        assert_eq!(config.bitrate_kbps, 4_000);
        assert_eq!(config.video_encoder, HlsEncoder::H264);
        assert_eq!(config.ffmpeg_bin, PathBuf::from("ffmpeg"));
        assert_eq!(config.nvenc_gpu, None);
        assert_eq!(config.width, None);
        assert_eq!(config.height, None);
        assert_eq!(config.gop_frames(), 30);
        assert_eq!(config.force_key_frames_expr(), "expr:gte(t,n_forced*1)");
        config.validate().expect("defaults are valid");
    }

    #[test]
    fn pacer_emits_at_most_the_configured_frames_per_second() {
        let start = Instant::now();

        // 30 frames presented at a 30 fps cadence all fit the 30 fps budget.
        let mut pacer = FramePacer::new(30, start);
        let mut emitted = 0;
        for index in 0..30 {
            let now = start + Duration::from_secs_f64(f64::from(index) / 30.0);
            if pacer.should_emit(now) {
                emitted += 1;
            }
        }
        assert_eq!(emitted, 30, "30 fps input fits the 30 fps budget");
        assert_eq!(pacer.emitted(), 30);
        assert_eq!(pacer.dropped(), 0);

        // The same 30 frames against a 5 fps budget fit five slots in one
        // second: 0.0, 0.2, 0.4, 0.6, and 0.8 s.
        let mut pacer = FramePacer::new(5, start);
        let mut emitted = 0;
        for index in 0..30 {
            let now = start + Duration::from_secs_f64(f64::from(index) / 30.0);
            if pacer.should_emit(now) {
                emitted += 1;
            }
        }
        assert_eq!(emitted, 5, "5 fps budget emits five of thirty frames");
        assert_eq!(pacer.emitted(), 5);
        assert_eq!(pacer.dropped(), 25);
    }

    #[test]
    fn pacer_drops_early_frames_and_admits_late_ones() {
        let start = Instant::now();
        let mut pacer = FramePacer::new(5, start);

        // The first frame is due immediately.
        assert!(pacer.should_emit(start), "first frame is emitted at once");
        assert!(!pacer.should_emit(start + Duration::from_millis(199)));
        assert!(pacer.should_emit(start + Duration::from_millis(200)));

        // A late frame is still written.
        assert!(pacer.should_emit(start + Duration::from_millis(650)));
        // 650 ms is more than one 200 ms interval after the schedule, so the
        // next slot is 850 ms, not a banked 400 ms catch-up slot.
        assert_eq!(
            pacer.next_deadline(),
            start + Duration::from_millis(850),
            "catch-up debt is clamped to one interval"
        );
        assert!(!pacer.should_emit(start + Duration::from_millis(849)));
        assert!(pacer.should_emit(start + Duration::from_millis(850)));

        // A slightly late frame (< one interval) keeps the original phase.
        let mut pacer = FramePacer::new(10, start);
        assert!(pacer.should_emit(start));
        assert!(pacer.should_emit(start + Duration::from_millis(120)));
        assert_eq!(
            pacer.next_deadline(),
            start + Duration::from_millis(200),
            "small lateness does not rebase the schedule"
        );
        assert!(!pacer.should_emit(start + Duration::from_millis(199)));
        assert!(pacer.should_emit(start + Duration::from_millis(200)));
    }

    #[test]
    fn pacer_rebase_discards_catch_up_debt_after_a_restart() {
        let start = Instant::now();
        let mut pacer = FramePacer::new(5, start);

        assert!(pacer.should_emit(start));
        assert_eq!(pacer.emitted(), 1);
        // Simulate an encoder restart that finished much later than the old
        // schedule. Rebase from the completion time: the next slot is one
        // interval later, not a banked burst of catch-up frames.
        let restarted_at = start + Duration::from_secs(3);
        pacer.rebase(restarted_at);
        assert_eq!(
            pacer.next_deadline(),
            restarted_at + Duration::from_millis(200)
        );
        assert!(!pacer.should_emit(restarted_at));
        assert!(!pacer.should_emit(restarted_at + Duration::from_millis(199)));
        assert!(pacer.should_emit(restarted_at + Duration::from_millis(200)));
        assert_eq!(pacer.emitted(), 2, "rebase preserves emitted counters");
        assert_eq!(pacer.dropped(), 2);
    }

    #[test]
    fn pacer_interval_is_a_positive_duration_for_every_valid_fps() {
        for fps in [1, 5, 24, 30, 60, u32::MAX] {
            assert!(
                FramePacer::interval_for(fps) >= Duration::from_nanos(1),
                "fps {fps} must have a positive interval"
            );
        }
        assert_eq!(FramePacer::interval_for(5), Duration::from_millis(200));
        assert_eq!(
            FramePacer::interval_for(30),
            Duration::from_nanos(33_333_333)
        );
    }

    #[test]
    fn invalid_configuration_is_rejected() {
        let base = HlsConfig::default();

        for mutate in [
            |config: &mut HlsConfig| config.segment_seconds = 0.0,
            |config: &mut HlsConfig| config.segment_seconds = -1.0,
            |config: &mut HlsConfig| config.segment_seconds = f32::NAN,
            |config: &mut HlsConfig| config.segment_seconds = f32::INFINITY,
            |config: &mut HlsConfig| config.playlist_size = 0,
            |config: &mut HlsConfig| config.fps = 0,
            |config: &mut HlsConfig| config.bitrate_kbps = 0,
            |config: &mut HlsConfig| config.output_dir = PathBuf::new(),
            |config: &mut HlsConfig| config.ffmpeg_bin = PathBuf::new(),
            |config: &mut HlsConfig| config.width = Some(640),
            |config: &mut HlsConfig| {
                config.width = Some(0);
                config.height = Some(480);
            },
        ] {
            let mut config = base.clone();
            mutate(&mut config);
            assert!(
                matches!(config.validate(), Err(HlsError::InvalidConfig(_))),
                "{config:?} should be rejected"
            );
        }
    }

    #[test]
    fn ffmpeg_argv_adds_a_pulse_monitor_and_aac_when_audio_is_configured() {
        let config = HlsConfig {
            output_dir: PathBuf::from("/tmp/ozma-stream-audio"),
            audio: Some(HlsAudioConfig::new("ozma-vm1.monitor", 96)),
            ..HlsConfig::default()
        };
        let argv = ffmpeg_argv(&config, 640, 480);

        assert!(
            argv.windows(2).any(|window| window == ["-f", "pulse"]),
            "{argv:?}"
        );
        assert!(
            argv.windows(2).any(|window| window == ["-wallclock", "0"]),
            "audio must share the zero-based video timeline: {argv:?}"
        );
        assert!(
            argv.windows(2)
                .any(|window| window == ["-fragment_size", "4096"]),
            "monitor buffering must be bounded: {argv:?}"
        );
        assert!(
            argv.windows(2)
                .any(|window| window == ["-i", "ozma-vm1.monitor"]),
            "{argv:?}"
        );
        assert!(
            argv.windows(2).any(|window| window == ["-map", "0:v:0"]),
            "{argv:?}"
        );
        assert!(
            argv.windows(2).any(|window| window == ["-map", "1:a:0"]),
            "{argv:?}"
        );
        assert!(
            argv.windows(2).any(|window| window == ["-c:a", "aac"]),
            "{argv:?}"
        );
        assert!(
            argv.windows(2).any(|window| window == ["-b:a", "96k"]),
            "{argv:?}"
        );
        assert!(
            argv.windows(2)
                .any(|window| window == ["-af", "aresample=async=1:first_pts=0"]),
            "{argv:?}"
        );
        assert!(
            !argv.contains(&"-an".to_owned()),
            "audio-enabled argv must not disable audio: {argv:?}"
        );
    }

    #[test]
    fn video_only_argv_has_no_audio_input_even_when_audio_is_configured() {
        let config = HlsConfig {
            output_dir: PathBuf::from("/tmp/ozma-stream-video-only"),
            audio: Some(HlsAudioConfig::new("ozma-vm1.monitor", 128)),
            ..HlsConfig::default()
        };
        // The `/video` MPEG-TS/fMP4 live responses stay video-only: enabling
        // HLS audio must not silently add a monitor input to them.
        for argv in [
            ffmpeg_mpegts_argv(&config, 320, 240),
            ffmpeg_fmp4_argv(&config, 320, 240),
        ] {
            assert!(
                !argv.windows(2).any(|window| window == ["-f", "pulse"]),
                "{argv:?}"
            );
            assert!(!argv.contains(&"ozma-vm1.monitor".to_owned()), "{argv:?}");
            assert!(argv.contains(&"-an".to_owned()), "{argv:?}");
        }

        let video_only = HlsConfig {
            audio: None,
            ..config
        };
        let argv = ffmpeg_argv(&video_only, 320, 240);
        assert!(argv.contains(&"-an".to_owned()), "{argv:?}");
        assert!(!argv.windows(2).any(|window| window == ["-f", "pulse"]));
    }

    #[test]
    fn audio_configuration_rejects_blank_sources_and_unbounded_bitrates() {
        assert!(matches!(
            HlsAudioConfig::new("   ", 128).validate(),
            Err(HlsError::AudioSource { .. })
        ));
        assert!(matches!(
            HlsAudioConfig::new("bad\nmonitor", 128).validate(),
            Err(HlsError::AudioSource { .. })
        ));
        assert!(matches!(
            HlsAudioConfig::new("test.monitor", MIN_AUDIO_BITRATE_KBPS - 1).validate(),
            Err(HlsError::InvalidConfig(_))
        ));
        assert!(matches!(
            HlsAudioConfig::new("test.monitor", MAX_AUDIO_BITRATE_KBPS + 1).validate(),
            Err(HlsError::InvalidConfig(_))
        ));
        HlsAudioConfig::new("test.monitor", DEFAULT_AUDIO_BITRATE_KBPS)
            .validate()
            .expect("valid audio config");

        let config = HlsConfig {
            audio: Some(HlsAudioConfig::new("", 128)),
            ..HlsConfig::default()
        };
        assert!(matches!(
            config.validate(),
            Err(HlsError::AudioSource { .. })
        ));
    }

    #[tokio::test]
    async fn status_reports_audio_intent_without_claiming_samples() {
        let directory = temp_dir("audio-status");
        let (source, _) = FakeSource::new(
            FrameFormat::rgb24(2, 2),
            vec![Ok(rgb_frame(2, 2, 0, 0x22))],
            false,
        );
        let config = HlsConfig {
            output_dir: directory.clone(),
            audio: Some(HlsAudioConfig::new(
                "test.monitor",
                DEFAULT_AUDIO_BITRATE_KBPS,
            )),
            ..HlsConfig::default()
        };
        let mut pipeline = HlsPipeline::start_with_spawner_and_probe(
            Box::new(source),
            config,
            spawner(RecordingSpawner::default()),
            Arc::new(StaticEncoderProbe::software()),
        )
        .expect("start pipeline");
        let status = pipeline.status();
        assert!(status.audio_configured());
        assert_eq!(status.audio_source().as_deref(), Some("test.monitor"));
        assert_eq!(status.audio_encoder().as_deref(), Some("aac"));
        pipeline.stop().await.expect("stop");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn ffmpeg_argv_matches_the_compatibility_pipeline() {
        let config = HlsConfig {
            output_dir: PathBuf::from("/tmp/ozma-stream-node"),
            ..HlsConfig::default()
        };
        let argv = ffmpeg_argv(&config, 640, 480);
        assert_eq!(
            argv,
            vec![
                "ffmpeg",
                "-hide_banner",
                "-loglevel",
                "warning",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgb24",
                "-s",
                "640x480",
                "-r",
                "30",
                "-i",
                "-",
                "-an",
                "-c:v",
                "libx264",
                "-preset",
                "veryfast",
                "-tune",
                "zerolatency",
                "-b:v",
                "4000k",
                "-pix_fmt",
                "yuv420p",
                "-g",
                "30",
                "-keyint_min",
                "30",
                "-sc_threshold",
                "0",
                "-force_key_frames",
                "expr:gte(t,n_forced*1)",
                "-thread_queue_size",
                "512",
                "-f",
                "hls",
                "-hls_time",
                "1",
                "-hls_list_size",
                "4",
                "-hls_flags",
                "delete_segments",
                "-hls_segment_filename",
                "/tmp/ozma-stream-node/seg_%05d.ts",
                "/tmp/ozma-stream-node/stream.m3u8",
            ]
        );

        let fractional = ffmpeg_argv(
            &HlsConfig {
                segment_seconds: 0.5,
                fps: 15,
                bitrate_kbps: 1_500,
                ..config
            },
            1280,
            720,
        );
        assert!(fractional.contains(&"0.5".to_owned()));
        assert!(fractional.contains(&"15".to_owned()));
        assert!(fractional.contains(&"1500k".to_owned()));
        assert!(fractional.contains(&"1280x720".to_owned()));
    }

    #[test]
    fn gop_frames_follow_fps_and_segment_duration() {
        for (fps, segment_seconds, expected) in [
            (30, 1.0, 30),
            (5, 1.0, 5),
            (24, 2.5, 60),
            (15, 0.5, 8),
            (1, 0.4, 1), // rounds to zero, so the minimum is one frame
            (30, 0.001, 1),
            (u32::MAX, 1.0, MAX_GOP_FRAMES),
            (u32::MAX, f32::MAX, MAX_GOP_FRAMES), // saturates instead of overflowing
            (30, 1.0e30, MAX_GOP_FRAMES),
        ] {
            let config = HlsConfig {
                fps,
                segment_seconds,
                ..HlsConfig::default()
            };
            assert_eq!(
                config.gop_frames(),
                expected,
                "fps {fps} x {segment_seconds}s"
            );
            assert!(config.gop_frames() >= 1);
        }
    }

    #[test]
    fn fractional_segment_duration_forces_keyframes_on_time() {
        let config = HlsConfig {
            segment_seconds: 2.5,
            fps: 24,
            ..HlsConfig::default()
        };
        assert_eq!(config.force_key_frames_expr(), "expr:gte(t,n_forced*2.5)");

        let argv = ffmpeg_argv(&config, 640, 480);
        assert!(
            argv.windows(2).any(|window| window == ["-g", "60"]),
            "{argv:?}"
        );
        assert!(
            argv.windows(2)
                .any(|window| window == ["-force_key_frames", "expr:gte(t,n_forced*2.5)"]),
            "{argv:?}"
        );
        assert!(
            argv.windows(2).any(|window| window == ["-hls_time", "2.5"]),
            "{argv:?}"
        );
    }

    #[test]
    fn ffmpeg_argv_selects_each_supported_encoder_and_prunes_segments() {
        let base = HlsConfig {
            output_dir: PathBuf::from("/tmp/ozma-stream-encoders"),
            ..HlsConfig::default()
        };

        for (encoder, expected_name, expected_codec_args) in [
            (
                HlsEncoder::H264,
                "libx264",
                vec!["-preset", "veryfast", "-tune", "zerolatency"],
            ),
            (
                HlsEncoder::Hevc,
                "libx265",
                vec!["-preset", "ultrafast", "-tune", "zerolatency"],
            ),
            (HlsEncoder::Av1Svt, "libsvtav1", vec!["-preset", "10"]),
            (
                HlsEncoder::Av1Aom,
                "libaom-av1",
                vec!["-cpu-used", "8", "-row-mt", "1"],
            ),
            (HlsEncoder::Mjpeg, "mjpeg", vec!["-q:v", "5"]),
        ] {
            let argv = ffmpeg_argv(
                &HlsConfig {
                    video_encoder: encoder,
                    ..base.clone()
                },
                320,
                240,
            );
            let codec_index = argv
                .iter()
                .position(|argument| argument == "-c:v")
                .unwrap_or_else(|| panic!("{encoder:?} argv has no -c:v"));
            assert_eq!(argv[codec_index + 1], expected_name, "{encoder:?}");
            for pair in expected_codec_args.chunks(2) {
                let index = argv
                    .iter()
                    .position(|argument| argument == pair[0])
                    .unwrap_or_else(|| panic!("{encoder:?} argv is missing {}", pair[0]));
                assert_eq!(argv[index + 1], pair[1], "{encoder:?}");
            }
            assert!(
                argv.windows(2)
                    .any(|window| window == ["-hls_flags", "delete_segments"]),
                "{encoder:?} argv must prune segments"
            );
            assert!(
                argv.windows(2).any(|window| window == ["-g", "30"]),
                "{encoder:?} argv must pin the GOP to the segment duration"
            );
            assert!(
                argv.windows(2)
                    .any(|window| window == ["-keyint_min", "30"]),
                "{encoder:?} argv must keep scene changes from shortening the GOP"
            );
            assert!(
                argv.windows(2)
                    .any(|window| window == ["-sc_threshold", "0"]),
                "{encoder:?} argv must disable scene-cut keyframes"
            );
            assert!(
                argv.windows(2)
                    .any(|window| window == ["-force_key_frames", "expr:gte(t,n_forced*1)"]),
                "{encoder:?} argv must force a keyframe on each segment boundary"
            );
        }
    }

    #[test]
    fn ffmpeg_argv_carries_each_hardware_encoder_upload_and_rate_control() {
        let base = HlsConfig {
            output_dir: PathBuf::from("/tmp/ozma-stream-hw"),
            vaapi_device: PathBuf::from("/dev/dri/renderD129"),
            ..HlsConfig::default()
        };

        for (encoder, expected_name, expected_pairs, expected_vf) in [
            (
                HlsEncoder::VaapiH264,
                "h264_vaapi",
                vec![
                    ("-vaapi_device", "/dev/dri/renderD129"),
                    ("-rc_mode", "CBR"),
                ],
                Some("format=nv12,hwupload"),
            ),
            (
                HlsEncoder::VaapiHevc,
                "hevc_vaapi",
                vec![
                    ("-vaapi_device", "/dev/dri/renderD129"),
                    ("-rc_mode", "CBR"),
                ],
                Some("format=nv12,hwupload"),
            ),
            (
                HlsEncoder::NvencH264,
                "h264_nvenc",
                vec![("-preset", "p4"), ("-tune", "ll"), ("-rc", "cbr")],
                None,
            ),
            (
                HlsEncoder::NvencHevc,
                "hevc_nvenc",
                vec![("-preset", "p4"), ("-tune", "ll"), ("-rc", "cbr")],
                None,
            ),
            (
                HlsEncoder::QsvH264,
                "h264_qsv",
                vec![("-preset", "veryfast")],
                None,
            ),
            (
                HlsEncoder::QsvHevc,
                "hevc_qsv",
                vec![("-preset", "veryfast")],
                None,
            ),
            (HlsEncoder::V4l2m2mH264, "h264_v4l2m2m", vec![], None),
            (HlsEncoder::V4l2m2mHevc, "hevc_v4l2m2m", vec![], None),
        ] {
            let argv = ffmpeg_argv(
                &HlsConfig {
                    video_encoder: encoder,
                    ..base.clone()
                },
                320,
                240,
            );
            let codec_index = argv
                .iter()
                .position(|argument| argument == "-c:v")
                .unwrap_or_else(|| panic!("{encoder:?} argv has no -c:v"));
            assert_eq!(argv[codec_index + 1], expected_name, "{encoder:?}");
            for (flag, value) in expected_pairs {
                let index = argv
                    .iter()
                    .position(|argument| argument == flag)
                    .unwrap_or_else(|| panic!("{encoder:?} argv is missing {flag}"));
                assert_eq!(argv[index + 1], value, "{encoder:?}");
            }
            if let Some(vf) = expected_vf {
                assert!(
                    argv.windows(2).any(|window| window == ["-vf", vf]),
                    "{encoder:?} argv must upload frames: {argv:?}"
                );
            }
            assert!(argv.contains(&"4000k".to_owned()), "{encoder:?}");
            assert!(
                argv.windows(2).any(|window| window == ["-g", "30"]),
                "{encoder:?} argv must pin the GOP to the segment duration"
            );
            assert!(
                argv.windows(2)
                    .any(|window| window == ["-force_key_frames", "expr:gte(t,n_forced*1)"]),
                "{encoder:?} argv must force a keyframe on each segment boundary"
            );
            // These are software-encoder controls; hardware wrappers do not
            // all honour them, so they must stay out of the hardware argv.
            assert!(
                !argv.iter().any(|argument| argument == "-keyint_min"),
                "{encoder:?} argv must not carry software-only -keyint_min"
            );
            assert!(
                !argv.iter().any(|argument| argument == "-sc_threshold"),
                "{encoder:?} argv must not carry software-only -sc_threshold"
            );
            assert!(
                argv.windows(2)
                    .any(|window| window == ["-hls_flags", "delete_segments"]),
                "{encoder:?} argv must prune segments"
            );
        }
    }

    #[test]
    fn ffmpeg_argv_keeps_4k_geometry_and_requested_cbr_bitrate() {
        let base = HlsConfig {
            output_dir: PathBuf::from("/tmp/ozma-stream-4k"),
            fps: 30,
            bitrate_kbps: 20_000,
            ..HlsConfig::default()
        };

        for (encoder, gpu) in [
            (HlsEncoder::VaapiH264, None),
            (HlsEncoder::VaapiHevc, None),
            (HlsEncoder::NvencH264, Some(1)),
            (HlsEncoder::NvencHevc, Some(0)),
        ] {
            let argv = ffmpeg_argv(
                &HlsConfig {
                    video_encoder: encoder,
                    nvenc_gpu: gpu,
                    ..base.clone()
                },
                3_840,
                2_160,
            );
            assert!(
                argv.windows(2).any(|window| window == ["-s", "3840x2160"]),
                "{encoder:?} must carry the 4K input geometry: {argv:?}"
            );
            assert!(argv.contains(&"20000k".to_owned()), "{encoder:?}");
            assert!(
                argv.windows(2).any(|window| window == ["-hls_time", "1"]),
                "{encoder:?} must keep 1-second segments"
            );
            if encoder.is_nvenc() {
                let gpu = gpu.unwrap().to_string();
                assert!(
                    argv.windows(2)
                        .any(|window| window == ["-gpu", gpu.as_str()]),
                    "{encoder:?} must select CUDA ordinal {gpu}: {argv:?}"
                );
                assert!(
                    argv.windows(2).any(|window| window == ["-rc", "cbr"]),
                    "{encoder:?} must keep NVENC CBR"
                );
            } else {
                assert!(
                    !argv.iter().any(|argument| argument == "-gpu"),
                    "{encoder:?} must not receive the NVENC-only -gpu option"
                );
            }
            if encoder == HlsEncoder::VaapiH264 || encoder == HlsEncoder::VaapiHevc {
                assert_eq!(
                    encoder.hls_pixel_format(),
                    None,
                    "VAAPI uploads nv12 via -vf and does not pin an output pix_fmt"
                );
                assert!(
                    argv.windows(2)
                        .any(|window| window == ["-vf", "format=nv12,hwupload"]),
                    "{encoder:?} must upload nv12"
                );
                assert!(
                    argv.windows(2).any(|window| window == ["-rc_mode", "CBR"]),
                    "{encoder:?} must request CBR, not the driver's auto mode: {argv:?}"
                );
            } else {
                // The default is still explicit SDR 8-bit 4:2:0; a 4K size must
                // not imply 10-bit or HDR.
                assert!(
                    argv.windows(2)
                        .any(|window| window == ["-pix_fmt", "yuv420p"]),
                    "{encoder:?} must pin 8-bit 4:2:0: {argv:?}"
                );
            }
        }
    }

    #[test]
    fn ffmpeg_argv_maps_ten_bit_encoders_to_main10() {
        let base = HlsConfig {
            output_dir: PathBuf::from("/tmp/ozma-stream-10bit"),
            pixel_format: HlsPixelFormat::P010,
            color_primaries: Some("bt2020".to_owned()),
            color_transfer: Some("smpte2084".to_owned()),
            color_matrix: Some("bt2020nc".to_owned()),
            ..HlsConfig::default()
        };

        let software = ffmpeg_argv(
            &HlsConfig {
                video_encoder: HlsEncoder::Hevc,
                ..base.clone()
            },
            320,
            240,
        );
        assert!(
            software
                .windows(2)
                .any(|window| window == ["-c:v", "libx265"]),
            "{software:?}"
        );
        assert!(
            software
                .windows(2)
                .any(|window| window == ["-vf", "format=yuv420p10le"]),
            "software HEVC must convert RGB to 10-bit before libx265: {software:?}"
        );
        assert!(
            software
                .windows(2)
                .any(|window| window == ["-pix_fmt", "yuv420p10le"]),
            "{software:?}"
        );
        assert!(
            software
                .windows(2)
                .any(|window| window == ["-profile:v", "main10"]),
            "{software:?}"
        );

        let vaapi = ffmpeg_argv(
            &HlsConfig {
                video_encoder: HlsEncoder::VaapiHevc,
                ..base.clone()
            },
            320,
            240,
        );
        assert!(
            vaapi
                .windows(2)
                .any(|window| window == ["-vf", "format=p010,hwupload"]),
            "VAAPI 10-bit must upload a P010 surface: {vaapi:?}"
        );
        assert!(
            vaapi
                .windows(2)
                .any(|window| window == ["-profile:v", "main10"]),
            "{vaapi:?}"
        );
        assert!(
            !vaapi
                .windows(2)
                .any(|window| window == ["-pix_fmt", "yuv420p10le"]),
            "VAAPI must not pin a software output format: {vaapi:?}"
        );

        let nvenc = ffmpeg_argv(
            &HlsConfig {
                video_encoder: HlsEncoder::NvencHevc,
                ..base.clone()
            },
            320,
            240,
        );
        assert!(
            nvenc
                .windows(2)
                .any(|window| window == ["-pix_fmt", "p010le"]),
            "NVENC 10-bit must request p010le: {nvenc:?}"
        );
        assert!(
            nvenc
                .windows(2)
                .any(|window| window == ["-profile:v", "main10"]),
            "{nvenc:?}"
        );
        assert!(
            !nvenc.iter().any(|argument| argument == "-vf"),
            "NVENC does not need a software upload filter: {nvenc:?}"
        );

        let av1 = ffmpeg_argv(
            &HlsConfig {
                video_encoder: HlsEncoder::Av1Svt,
                ..base.clone()
            },
            320,
            240,
        );
        assert!(
            av1.windows(2)
                .any(|window| window == ["-pix_fmt", "yuv420p10le"]),
            "{av1:?}"
        );
        assert!(
            av1.windows(2)
                .any(|window| window == ["-profile:v", "main"]),
            "{av1:?}"
        );

        for argv in [&software, &vaapi, &nvenc] {
            for pair in [
                ["-color_primaries", "bt2020"],
                ["-color_trc", "smpte2084"],
                ["-colorspace", "bt2020nc"],
            ] {
                assert!(
                    argv.windows(2).any(|window| window == pair),
                    "missing HDR metadata {pair:?}: {argv:?}"
                );
            }
            assert!(
                argv.windows(2).any(|window| {
                    window[0] == "-bsf:v"
                        && window[1]
                            == "hevc_metadata=colour_primaries=9:transfer_characteristics=16:matrix_coefficients=9"
                }),
                "HEVC HDR must rewrite the sequence-header color metadata: {argv:?}"
            );
        }
        assert!(
            av1.windows(2).any(|window| {
                window[0] == "-bsf:v"
                    && window[1]
                        == "av1_metadata=color_primaries=9:transfer_characteristics=16:matrix_coefficients=9"
            }),
            "AV1 HDR must rewrite the sequence-header color metadata: {av1:?}"
        );
    }

    #[test]
    fn ten_bit_rejects_encoders_without_a_main10_mapping() {
        for encoder in [
            HlsEncoder::H264,
            HlsEncoder::Mjpeg,
            HlsEncoder::VaapiH264,
            HlsEncoder::NvencH264,
            HlsEncoder::QsvH264,
            HlsEncoder::QsvHevc,
            HlsEncoder::V4l2m2mH264,
            HlsEncoder::V4l2m2mHevc,
        ] {
            assert!(
                !encoder.supports_hls_pixel_format(HlsPixelFormat::P010),
                "{encoder:?} must not claim a 10-bit mapping"
            );
            let config = HlsConfig {
                video_encoder: encoder,
                pixel_format: HlsPixelFormat::P010,
                ..HlsConfig::default()
            };
            assert!(
                matches!(
                    config.validate(),
                    Err(HlsError::UnsupportedPixelFormat { .. })
                ),
                "{encoder:?} must be rejected with a typed error"
            );
        }
        for encoder in [
            HlsEncoder::Hevc,
            HlsEncoder::Av1Svt,
            HlsEncoder::Av1Aom,
            HlsEncoder::VaapiHevc,
            HlsEncoder::NvencHevc,
        ] {
            assert!(encoder.supports_hls_pixel_format(HlsPixelFormat::P010));
            HlsConfig {
                video_encoder: encoder,
                pixel_format: HlsPixelFormat::P010,
                ..HlsConfig::default()
            }
            .validate()
            .unwrap_or_else(|error| panic!("{encoder:?} should be valid: {error}"));
        }
    }

    #[test]
    fn hdr_requires_ten_bit_and_valid_color_metadata() {
        let sdr_hdr = HlsConfig {
            hdr: true,
            ..HlsConfig::default()
        };
        assert!(matches!(
            sdr_hdr.validate(),
            Err(HlsError::InvalidConfig(message)) if message.contains("--hls-hdr")
        ));

        let invalid_color = HlsConfig {
            video_encoder: HlsEncoder::Hevc,
            pixel_format: HlsPixelFormat::P010,
            color_transfer: Some("not-a-transfer".to_owned()),
            ..HlsConfig::default()
        };
        assert!(matches!(
            invalid_color.validate(),
            Err(HlsError::InvalidConfig(message)) if message.contains("--hls-color-transfer")
        ));

        let hdr_defaults = HlsConfig {
            video_encoder: HlsEncoder::Hevc,
            pixel_format: HlsPixelFormat::P010,
            hdr: true,
            ..HlsConfig::default()
        };
        let argv = ffmpeg_argv(&hdr_defaults, 320, 240);
        for pair in [
            ["-color_primaries", "bt2020"],
            ["-color_trc", "smpte2084"],
            ["-colorspace", "bt2020nc"],
        ] {
            assert!(
                argv.windows(2).any(|window| window == pair),
                "--hls-hdr must supply {pair:?}: {argv:?}"
            );
        }
    }

    #[test]
    fn p010_source_is_fed_as_raw_p010le() {
        let config = HlsConfig {
            video_encoder: HlsEncoder::Hevc,
            pixel_format: HlsPixelFormat::P010,
            input_pixel_format: PixelFormat::P010,
            ..HlsConfig::default()
        };
        let argv = ffmpeg_argv(&config, 320, 240);
        let input_index = argv
            .iter()
            .position(|argument| argument == "-i")
            .expect("argv has an input");
        assert!(
            argv[..input_index]
                .windows(2)
                .any(|window| window == ["-pix_fmt", "p010le"]),
            "P010 source must be declared as raw p010le: {argv:?}"
        );
        assert!(
            argv[input_index..]
                .windows(2)
                .any(|window| window == ["-pix_fmt", "yuv420p10le"]),
            "encoded output must stay yuv420p10le: {argv:?}"
        );

        let format = FrameFormat::new(PixelFormat::P010, 2, 2);
        let p010_frame = frame(
            format,
            0,
            vec![0x40; PixelFormat::P010.nominal_len(2, 2).unwrap()],
        );
        let bytes = convert_frame(&p010_frame, PixelFormat::P010, 2, 2).expect("P010 pass-through");
        assert_eq!(bytes, p010_frame.data());
    }

    #[test]
    fn nvenc_gpu_validation_is_bounded_and_nvenc_only() {
        // A configured ordinal with NVENC is valid, including the largest value
        // ffmpeg's integer AVOption accepts.
        let nvenc = HlsConfig {
            video_encoder: HlsEncoder::NvencH264,
            nvenc_gpu: Some(i32::MAX as u32),
            ..HlsConfig::default()
        };
        nvenc.validate().expect("i32::MAX is a valid -gpu value");
        nvenc
            .validate_encoder_options()
            .expect("NVENC accepts --nvenc-gpu");

        // Anything larger would be misparsed by ffmpeg's int option.
        let too_large = HlsConfig {
            nvenc_gpu: Some(i32::MAX as u32 + 1),
            ..nvenc.clone()
        };
        let error = too_large
            .validate()
            .expect_err("out-of-range ordinals are rejected");
        assert!(error.to_string().contains("--nvenc-gpu"), "{error}");

        // A `/codec` restart may leave the preference on a software/VAAPI
        // config; only the startup selection check rejects that pairing.
        for encoder in [
            HlsEncoder::H264,
            HlsEncoder::Hevc,
            HlsEncoder::VaapiH264,
            HlsEncoder::QsvH264,
            HlsEncoder::V4l2m2mH264,
        ] {
            let config = HlsConfig {
                video_encoder: encoder,
                nvenc_gpu: Some(1),
                ..HlsConfig::default()
            };
            config
                .validate()
                .expect("a stored GPU preference does not invalidate a runtime config");
            let error = config
                .validate_encoder_options()
                .expect_err("the CLI must not pair --nvenc-gpu with a non-NVENC encoder");
            assert!(
                error.to_string().contains("--nvenc-gpu")
                    && error.to_string().contains(encoder.ffmpeg_name()),
                "{error}"
            );
        }
        // No preference is always accepted.
        HlsConfig::default()
            .validate_encoder_options()
            .expect("no GPU configured");
    }

    #[test]
    fn ffmpeg_argv_emits_gpu_only_for_nvenc() {
        let base = HlsConfig {
            output_dir: PathBuf::from("/tmp/ozma-stream-nvenc-gpu"),
            nvenc_gpu: Some(1),
            ..HlsConfig::default()
        };

        for encoder in HlsEncoder::ALL {
            let argv = ffmpeg_argv(
                &HlsConfig {
                    video_encoder: encoder,
                    ..base.clone()
                },
                320,
                240,
            );
            let gpu_arguments: Vec<usize> = argv
                .iter()
                .enumerate()
                .filter(|(_, argument)| argument.as_str() == "-gpu")
                .map(|(index, _)| index)
                .collect();
            if encoder.is_nvenc() {
                assert_eq!(gpu_arguments.len(), 1, "{encoder:?} argv: {argv:?}");
                let index = gpu_arguments[0];
                assert_eq!(argv[index + 1], "1", "{encoder:?}");
                let codec_index = argv
                    .iter()
                    .position(|argument| argument == "-c:v")
                    .unwrap_or_else(|| panic!("{encoder:?} argv has no -c:v"));
                assert!(
                    index > codec_index,
                    "{encoder:?} -gpu must be an output/encoder option after -c:v"
                );
            } else {
                assert!(
                    gpu_arguments.is_empty(),
                    "{encoder:?} must not receive the NVENC-only -gpu flag: {argv:?}"
                );
            }
        }

        // No configured GPU means no invented ordinal, even for NVENC.
        for encoder in [HlsEncoder::NvencH264, HlsEncoder::NvencHevc] {
            let argv = ffmpeg_argv(
                &HlsConfig {
                    video_encoder: encoder,
                    nvenc_gpu: None,
                    ..base.clone()
                },
                320,
                240,
            );
            assert!(
                !argv.iter().any(|argument| argument == "-gpu"),
                "{encoder:?} must not invent a GPU: {argv:?}"
            );
        }
    }

    #[tokio::test]
    async fn codec_restart_preserves_the_configured_nvenc_gpu() {
        let directory = temp_dir("nvenc-gpu-restart");
        let calls = Arc::new(AtomicUsize::new(0));
        let fail_on = Arc::new(Mutex::new(Vec::new()));
        let stopped = Arc::new(Mutex::new(Vec::new()));
        let recording = RecordingSpawner::default();
        let spawns = recording.spawns.clone();
        let controller = HlsController::with_spawner_and_probe(
            controller_factory(calls, fail_on, stopped),
            HlsConfig {
                output_dir: directory.clone(),
                video_encoder: HlsEncoder::NvencH264,
                nvenc_gpu: Some(1),
                ..HlsConfig::default()
            },
            spawner(recording),
            Arc::new(StaticEncoderProbe::with_encoders([
                HlsEncoder::H264,
                HlsEncoder::NvencH264,
                HlsEncoder::NvencHevc,
            ])),
        );

        controller.start().await.expect("start NVENC controller");
        assert_eq!(controller.config().video_encoder, HlsEncoder::NvencH264);
        assert_eq!(controller.config().nvenc_gpu, Some(1));
        {
            let recorded = spawns.lock().unwrap();
            let argv = &recorded.last().expect("initial spawn").2;
            assert!(argv.windows(2).any(|window| window == ["-gpu", "1"]));
        }

        // Software restart: the preference stays stored, but `-gpu` is not
        // passed to libx264.
        controller
            .restart_with_encoder(HlsEncoder::H264, None)
            .await
            .expect("software restart");
        assert_eq!(controller.config().video_encoder, HlsEncoder::H264);
        assert_eq!(
            controller.config().nvenc_gpu,
            Some(1),
            "a codec switch must not forget the configured GPU"
        );
        {
            let recorded = spawns.lock().unwrap();
            let argv = &recorded.last().expect("software spawn").2;
            assert!(
                !argv.iter().any(|argument| argument == "-gpu"),
                "libx264 must not receive -gpu: {argv:?}"
            );
        }

        // Switching back targets the same GPU again.
        controller
            .restart_with_encoder(HlsEncoder::NvencHevc, None)
            .await
            .expect("NVENC HEVC restart");
        assert_eq!(controller.config().video_encoder, HlsEncoder::NvencHevc);
        assert_eq!(controller.config().nvenc_gpu, Some(1));
        {
            let recorded = spawns.lock().unwrap();
            let argv = &recorded.last().expect("NVENC HEVC spawn").2;
            assert!(argv.windows(2).any(|window| window == ["-gpu", "1"]));
        }

        controller.stop().await.expect("stop");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn ffmpeg_argv_pins_a_decodable_chroma_format() {
        let base = HlsConfig {
            output_dir: PathBuf::from("/tmp/ozma-stream-chroma"),
            ..HlsConfig::default()
        };

        for (encoder, expected) in [
            (HlsEncoder::H264, Some("yuv420p")),
            (HlsEncoder::Hevc, Some("yuv420p")),
            (HlsEncoder::Av1Svt, Some("yuv420p")),
            (HlsEncoder::Av1Aom, Some("yuv420p")),
            (HlsEncoder::Mjpeg, None),
            (HlsEncoder::VaapiH264, None),
            (HlsEncoder::VaapiHevc, None),
            (HlsEncoder::NvencH264, Some("yuv420p")),
            (HlsEncoder::NvencHevc, Some("yuv420p")),
            (HlsEncoder::QsvH264, Some("nv12")),
            (HlsEncoder::QsvHevc, Some("nv12")),
            (HlsEncoder::V4l2m2mH264, Some("yuv420p")),
            (HlsEncoder::V4l2m2mHevc, Some("yuv420p")),
        ] {
            let argv = ffmpeg_argv(
                &HlsConfig {
                    video_encoder: encoder,
                    ..base.clone()
                },
                320,
                240,
            );
            let formats: Vec<&str> = argv
                .windows(2)
                .filter(|window| window[0] == "-pix_fmt")
                .map(|window| window[1].as_str())
                .collect();
            // The first value is always the rawvideo input format.
            let expected: Vec<&str> = match expected {
                Some(format) => vec!["rgb24", format],
                None => vec!["rgb24"],
            };
            assert_eq!(formats, expected, "{encoder:?} chroma target");
        }
    }

    #[test]
    fn encoder_names_and_hw_accel_aliases_are_parsed_honestly() {
        assert_eq!(HlsEncoder::parse("libx264").unwrap(), HlsEncoder::H264);
        assert_eq!(HlsEncoder::parse("hevc").unwrap(), HlsEncoder::Hevc);
        assert_eq!(HlsEncoder::parse("libsvtav1").unwrap(), HlsEncoder::Av1Svt);
        assert_eq!(HlsEncoder::parse("libaom-av1").unwrap(), HlsEncoder::Av1Aom);
        assert_eq!(HlsEncoder::parse("mjpeg").unwrap(), HlsEncoder::Mjpeg);

        for (name, expected) in [
            ("h264_vaapi", HlsEncoder::VaapiH264),
            ("hevc_vaapi", HlsEncoder::VaapiHevc),
            ("h264_nvenc", HlsEncoder::NvencH264),
            ("hevc_nvenc", HlsEncoder::NvencHevc),
            ("h264_qsv", HlsEncoder::QsvH264),
            ("hevc_qsv", HlsEncoder::QsvHevc),
            ("h264_v4l2m2m", HlsEncoder::V4l2m2mH264),
            ("hevc_v4l2m2m", HlsEncoder::V4l2m2mHevc),
        ] {
            assert_eq!(HlsEncoder::parse(name).unwrap(), expected, "{name}");
        }

        for (alias, codec, expected) in [
            ("vaapi", "h264", HlsEncoder::VaapiH264),
            ("vaapi", "h265", HlsEncoder::VaapiHevc),
            ("nvenc", "h264", HlsEncoder::NvencH264),
            ("nvenc", "hevc", HlsEncoder::NvencHevc),
            ("qsv", "h264", HlsEncoder::QsvH264),
            ("qsv", "hevc", HlsEncoder::QsvHevc),
            ("v4l2m2m", "h264", HlsEncoder::V4l2m2mH264),
            ("v4l2m2m", "hevc", HlsEncoder::V4l2m2mHevc),
        ] {
            assert_eq!(
                HlsEncoder::parse_hw_accel(alias, codec).unwrap(),
                expected,
                "{alias}/{codec}"
            );
        }

        // A bare backend alias has no codec and is not guessed.
        for alias in ["vaapi", "nvenc", "qsv", "v4l2m2m"] {
            let error = HlsEncoder::parse(alias).expect_err("alias needs a codec");
            assert!(
                matches!(error, HlsError::UnsupportedEncoder { .. }),
                "{alias}: {error}"
            );
        }

        // Unsupported hardware codec combinations and foreign encoders are
        // typed errors, never a silent software substitution.
        for (alias, codec) in [("vaapi", "av1"), ("nvenc", "mjpeg"), ("qsv", "vp9")] {
            let error = HlsEncoder::parse_with_codec(alias, Some(codec))
                .expect_err("unsupported hardware codec");
            assert!(
                matches!(error, HlsError::UnsupportedEncoder { .. }),
                "{alias}/{codec}: {error}"
            );
        }
        for hardware in ["hevc_videotoolbox", "av1_nvenc", "vp9_vaapi"] {
            let error = HlsEncoder::parse(hardware).expect_err("unsupported hardware");
            assert!(
                matches!(error, HlsError::UnsupportedEncoder { .. }),
                "{hardware}: {error}"
            );
        }
        assert!(matches!(
            HlsEncoder::parse("vp9"),
            Err(HlsError::UnsupportedEncoder { .. })
        ));
    }

    #[tokio::test]
    async fn controller_restart_stops_the_old_source_and_applies_the_selected_encoder() {
        let directory = temp_dir("controller-restart");
        let calls = Arc::new(AtomicUsize::new(0));
        let fail_on = Arc::new(Mutex::new(Vec::new()));
        let stopped = Arc::new(Mutex::new(Vec::new()));
        let recording = RecordingSpawner::default();
        let writes = recording.writes.clone();
        let spawns = recording.spawns.clone();
        let controller = HlsController::with_spawner(
            controller_factory(calls, fail_on, stopped.clone()),
            HlsConfig {
                output_dir: directory.clone(),
                ..HlsConfig::default()
            },
            spawner(recording),
        );

        let status = controller.start().await.expect("start controller");
        assert!(matches!(
            status.state(),
            HlsState::Starting | HlsState::Running
        ));
        assert!(controller.is_running());
        wait_until(|| writes.lock().unwrap().len() == 1).await;

        let status = controller
            .restart_with_encoder(HlsEncoder::Hevc, Some(1_500))
            .await
            .expect("restart");
        assert!(matches!(
            status.state(),
            HlsState::Starting | HlsState::Running
        ));
        assert_eq!(controller.config().video_encoder, HlsEncoder::Hevc);
        assert_eq!(controller.config().bitrate_kbps, 1_500);

        let spawns = spawns.lock().unwrap().clone();
        assert_eq!(spawns.len(), 2, "one spawn per generation");
        let argv = &spawns[1].2;
        assert!(argv.windows(2).any(|window| window == ["-c:v", "libx265"]));
        assert!(argv.contains(&"1500k".to_owned()));
        assert!(argv
            .windows(2)
            .any(|window| window == ["-hls_flags", "delete_segments"]));
        assert!(
            stopped.lock().unwrap()[0].load(Ordering::SeqCst),
            "the old pipeline source must stop before the restart completes"
        );

        wait_until(|| writes.lock().unwrap().len() == 2).await;
        controller.stop().await.expect("stop");
        assert_eq!(controller.status().state(), HlsState::Stopped);
        assert!(!controller.is_running());
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn controller_console_switch_generation_appends_the_existing_playlist() {
        let directory = temp_dir("controller-console-switch");
        let calls = Arc::new(AtomicUsize::new(0));
        let fail_on = Arc::new(Mutex::new(Vec::new()));
        let stopped = Arc::new(Mutex::new(Vec::new()));
        let recording = RecordingSpawner::default();
        let writes = recording.writes.clone();
        let spawns = recording.spawns.clone();
        let controller = HlsController::with_spawner(
            controller_factory(calls, fail_on, stopped),
            HlsConfig {
                output_dir: directory.clone(),
                ..HlsConfig::default()
            },
            spawner(recording),
        );

        controller.start().await.expect("start controller");
        wait_until(|| writes.lock().unwrap().len() == 1).await;
        controller.stop().await.expect("stop first console");

        let (source, _) = FakeSource::new(
            FrameFormat::rgb24(2, 2),
            vec![Ok(rgb_frame(2, 2, 0, 0x66))],
            true,
        );
        controller
            .start_restarted_with_source(Box::new(source))
            .await
            .expect("start switched console");
        wait_until(|| writes.lock().unwrap().len() == 2).await;

        let spawns = spawns.lock().unwrap().clone();
        assert_eq!(spawns.len(), 2, "one spawn per console generation");
        assert!(
            spawns[0].2.contains(&"delete_segments".to_owned())
                && !spawns[0]
                    .2
                    .contains(&"delete_segments+append_list+discont_start".to_owned()),
            "the startup generation starts a fresh playlist"
        );
        assert!(
            spawns[1]
                .2
                .contains(&"delete_segments+append_list+discont_start".to_owned()),
            "the console-switch generation appends and marks a discontinuity"
        );

        controller.stop().await.expect("stop");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn controller_restart_failure_restores_the_previous_encoder() {
        let directory = temp_dir("controller-restore");
        let calls = Arc::new(AtomicUsize::new(0));
        let fail_on = Arc::new(Mutex::new(vec![2]));
        let stopped = Arc::new(Mutex::new(Vec::new()));
        let recording = RecordingSpawner::default();
        let spawns = recording.spawns.clone();
        let controller = HlsController::with_spawner(
            controller_factory(calls, fail_on, stopped.clone()),
            HlsConfig {
                output_dir: directory.clone(),
                ..HlsConfig::default()
            },
            spawner(recording),
        );
        controller.start().await.expect("start controller");

        let error = controller
            .restart_with_encoder(HlsEncoder::Hevc, None)
            .await
            .expect_err("new source cannot open");
        assert!(matches!(error, HlsError::Restart { .. }), "{error}");
        assert!(error.to_string().contains("restored the previous pipeline"));
        assert!(controller.is_running(), "the old encoder must be restored");
        assert_eq!(controller.config().video_encoder, HlsEncoder::H264);

        let spawns = spawns.lock().unwrap().clone();
        assert_eq!(spawns.len(), 2, "initial generation plus restored one");
        assert!(spawns[1]
            .2
            .windows(2)
            .any(|window| window == ["-c:v", "libx264"]));
        assert!(stopped.lock().unwrap()[0].load(Ordering::SeqCst));
        controller.stop().await.expect("stop");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn controller_restart_failure_without_restoration_leaves_hls_stopped() {
        let directory = temp_dir("controller-stopped");
        let calls = Arc::new(AtomicUsize::new(0));
        let fail_on = Arc::new(Mutex::new(vec![2, 3]));
        let stopped = Arc::new(Mutex::new(Vec::new()));
        let controller = HlsController::with_spawner(
            controller_factory(calls, fail_on, stopped),
            HlsConfig {
                output_dir: directory.clone(),
                ..HlsConfig::default()
            },
            spawner(RecordingSpawner::default()),
        );
        controller.start().await.expect("start controller");

        let error = controller
            .restart_with_encoder(HlsEncoder::Hevc, None)
            .await
            .expect_err("both generations fail");
        assert!(matches!(error, HlsError::Restart { .. }), "{error}");
        assert!(error.to_string().contains("also failed"));
        assert!(!controller.is_running());
        assert_eq!(controller.status().state(), HlsState::Failed);
        assert!(controller
            .status()
            .error()
            .unwrap_or_default()
            .contains("restoring the previous pipeline"));

        controller.stop().await.expect("stop is a no-op");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn controller_start_reports_a_typed_source_error_and_restart_requires_a_pipeline() {
        let directory = temp_dir("controller-source-error");
        let calls = Arc::new(AtomicUsize::new(0));
        let fail_on = Arc::new(Mutex::new(vec![1]));
        let stopped = Arc::new(Mutex::new(Vec::new()));
        let controller = HlsController::with_spawner(
            controller_factory(calls, fail_on, stopped),
            HlsConfig {
                output_dir: directory.clone(),
                ..HlsConfig::default()
            },
            spawner(RecordingSpawner::default()),
        );

        let error = controller.start().await.expect_err("no source");
        assert!(matches!(error, HlsError::Source { .. }), "{error}");
        assert_eq!(controller.status().state(), HlsState::Failed);
        assert!(!controller.is_running());

        let error = controller
            .restart_with_encoder(HlsEncoder::Hevc, None)
            .await
            .expect_err("nothing to restart");
        assert!(matches!(error, HlsError::NotRunning), "{error}");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn rgb24_frames_are_written_unchanged_and_in_order() {
        let directory = temp_dir("rgb24");
        let format = FrameFormat::rgb24(2, 2);
        let first = rgb_frame(2, 2, 0, 0x10);
        let second = rgb_frame(2, 2, 1, 0x20);
        let (source, stopped) = FakeSource::new(format, vec![Ok(first), Ok(second)], false);
        let clock = ManualClock::new(Instant::now());
        let source = source.with_clock(clock.clone(), Duration::from_millis(50));

        let recording = RecordingSpawner::default();
        let writes = recording.writes.clone();
        let mut pipeline = HlsPipeline::start_with_clock(
            Box::new(source),
            HlsConfig {
                output_dir: directory.clone(),
                ..HlsConfig::default()
            },
            spawner(recording),
            Arc::new(StaticEncoderProbe::software()),
            clock,
        )
        .expect("start pipeline");

        wait_until(|| writes.lock().unwrap().len() == 2).await;
        wait_until(|| stopped.load(Ordering::SeqCst)).await;

        let writes = writes.lock().unwrap().clone();
        assert_eq!(writes[0], vec![0x10; 2 * 2 * 3]);
        assert_eq!(writes[1], vec![0x20; 2 * 2 * 3]);
        assert!(!pipeline.is_running());
        assert_eq!(pipeline.status().state(), HlsState::Stopped);
        pipeline.stop().await.expect("stop");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn pipeline_pacer_forwards_at_most_the_configured_rate_and_stops_on_eos() {
        let directory = temp_dir("pacer-rate");
        let format = FrameFormat::rgb24(1, 1);
        let frames = (0..10)
            .map(|sequence| Ok(rgb_frame(1, 1, sequence, sequence as u8)))
            .collect();
        let clock = ManualClock::new(Instant::now());
        let (source, stopped) = FakeSource::new(format, frames, false);
        // Ten frames arrive every 100 ms (10 fps of input) against a 2 fps
        // HLS timebase. Slots are 500 ms, so only two frames are written.
        let source = source.with_clock(clock.clone(), Duration::from_millis(100));

        let recording = RecordingSpawner::default();
        let writes = recording.writes.clone();
        let closed = recording.closed.clone();
        let mut pipeline = HlsPipeline::start_with_clock(
            Box::new(source),
            HlsConfig {
                output_dir: directory.clone(),
                fps: 2,
                ..HlsConfig::default()
            },
            spawner(recording),
            Arc::new(StaticEncoderProbe::software()),
            clock,
        )
        .expect("start pipeline");

        wait_until(|| stopped.load(Ordering::SeqCst) && writes.lock().unwrap().len() == 2).await;
        // EOS is clean: the sink is closed, the source stops, and the status
        // is `stopped`, not `failed`.
        assert!(closed.load(Ordering::SeqCst));
        assert_eq!(pipeline.status().state(), HlsState::Stopped);
        assert!(!pipeline.is_running());
        assert_eq!(writes.lock().unwrap().len(), 2);
        pipeline.stop().await.expect("stop");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn bgra_frames_are_converted_to_rgb24() {
        let directory = temp_dir("bgra");
        let format = FrameFormat::new(PixelFormat::Bgra, 2, 1);
        let bgra = vec![
            1, 2, 3, 255, // B G R A -> R G B
            4, 5, 6, 128, // B G R A -> R G B
        ];
        let (source, _) = FakeSource::new(format, vec![Ok(frame(format, 0, bgra))], false);
        let recording = RecordingSpawner::default();
        let writes = recording.writes.clone();
        let mut pipeline = HlsPipeline::start_with_spawner(
            Box::new(source),
            HlsConfig {
                output_dir: directory.clone(),
                ..HlsConfig::default()
            },
            spawner(recording),
        )
        .expect("start pipeline");

        wait_until(|| writes.lock().unwrap().len() == 1).await;
        assert_eq!(writes.lock().unwrap()[0], vec![3, 2, 1, 6, 5, 4]);
        pipeline.stop().await.expect("stop");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn yuyv_frames_are_converted_to_rgb24() {
        let directory = temp_dir("yuyv");
        let format = FrameFormat::new(PixelFormat::Yuyv, 2, 2);
        let yuyv = vec![
            16, 128, 235, 128, // row 0: limited-range black, then white
            16, 128, 235, 128, // row 1
        ];
        let (source, _) = FakeSource::new(format, vec![Ok(frame(format, 0, yuyv))], false);
        let recording = RecordingSpawner::default();
        let writes = recording.writes.clone();
        let spawns = recording.spawns.clone();
        let mut pipeline = HlsPipeline::start_with_spawner(
            Box::new(source),
            HlsConfig {
                output_dir: directory.clone(),
                ..HlsConfig::default()
            },
            spawner(recording),
        )
        .expect("YUYV source starts");

        wait_until(|| writes.lock().unwrap().len() == 1).await;
        assert_eq!(
            writes.lock().unwrap()[0],
            vec![0, 0, 0, 255, 255, 255, 0, 0, 0, 255, 255, 255]
        );
        assert_eq!(pipeline.config().input_pixel_format, PixelFormat::Rgb24);
        assert_eq!(spawns.lock().unwrap().len(), 1);
        pipeline.stop().await.expect("stop");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn nv12_frames_are_converted_to_rgb24() {
        let directory = temp_dir("nv12");
        let format = FrameFormat::new(PixelFormat::Nv12, 2, 2);
        let nv12 = vec![16, 235, 16, 235, 128, 128];
        let (source, _) = FakeSource::new(format, vec![Ok(frame(format, 0, nv12))], false);
        let recording = RecordingSpawner::default();
        let writes = recording.writes.clone();
        let mut pipeline = HlsPipeline::start_with_spawner(
            Box::new(source),
            HlsConfig {
                output_dir: directory.clone(),
                ..HlsConfig::default()
            },
            spawner(recording),
        )
        .expect("NV12 source starts");

        wait_until(|| writes.lock().unwrap().len() == 1).await;
        assert_eq!(
            writes.lock().unwrap()[0],
            vec![0, 0, 0, 255, 255, 255, 0, 0, 0, 255, 255, 255]
        );
        assert_eq!(pipeline.config().input_pixel_format, PixelFormat::Rgb24);
        pipeline.stop().await.expect("stop");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn mjpeg_frames_are_decoded_to_rgb24() {
        let directory = temp_dir("mjpeg");
        let format = FrameFormat::new(PixelFormat::Mjpeg, 2, 2);
        let source_jpeg = ozma_encode::encode_jpeg_rgb(
            &[200, 30, 40, 200, 30, 40, 10, 220, 90, 10, 220, 90],
            2,
            2,
            95,
        )
        .expect("JPEG");
        let (source, _) = FakeSource::new(format, vec![Ok(frame(format, 0, source_jpeg))], false);
        let recording = RecordingSpawner::default();
        let writes = recording.writes.clone();
        let mut pipeline = HlsPipeline::start_with_spawner(
            Box::new(source),
            HlsConfig {
                output_dir: directory.clone(),
                ..HlsConfig::default()
            },
            spawner(recording),
        )
        .expect("MJPEG source starts");

        wait_until(|| writes.lock().unwrap().len() == 1).await;
        let rgb = writes.lock().unwrap()[0].clone();
        assert_eq!(rgb.len(), 2 * 2 * 3);
        assert!(rgb[0] > 170 && rgb[1] < 70, "decoded first pixel: {rgb:?}");
        assert!(rgb[6] < 70 && rgb[7] > 180, "decoded third pixel: {rgb:?}");
        assert_eq!(pipeline.config().input_pixel_format, PixelFormat::Rgb24);
        pipeline.stop().await.expect("stop");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn h264_source_is_copied_into_hls_without_reencoding() {
        let directory = temp_dir("h264-copy");
        let format = FrameFormat::new(PixelFormat::H264, 320, 240);
        let access_units = vec![
            0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1e, 0x88, // SPS
            0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80, // PPS
            0, 0, 0, 1, 0x65, 0x88, 0x84, 0x00, // IDR
        ];
        let (source, _) = FakeSource::new(
            format,
            vec![Ok(frame(format, 0, access_units.clone()))],
            false,
        );
        let recording = RecordingSpawner::default();
        let writes = recording.writes.clone();
        let spawns = recording.spawns.clone();
        let mut pipeline = HlsPipeline::start_with_spawner(
            Box::new(source),
            HlsConfig {
                output_dir: directory.clone(),
                ..HlsConfig::default()
            },
            spawner(recording),
        )
        .expect("H.264 copy source starts");

        wait_until(|| writes.lock().unwrap().len() == 1).await;
        assert_eq!(writes.lock().unwrap()[0], access_units);
        assert_eq!(pipeline.config().input_pixel_format, PixelFormat::H264);

        {
            let spawns = spawns.lock().unwrap();
            assert_eq!(spawns.len(), 1);
            let argv = &spawns[0].2;
            assert!(
                argv.windows(2).any(|window| window == ["-f", "h264"]),
                "compressed H.264 input must use the h264 demuxer: {argv:?}"
            );
            assert!(
                argv.windows(2).any(|window| window == ["-c:v", "copy"]),
                "matching encoder must stream-copy: {argv:?}"
            );
            assert!(
                !argv.iter().any(|argument| argument == "rawvideo"),
                "compressed input must not be fed as rawvideo: {argv:?}"
            );
            assert!(
                !argv
                    .iter()
                    .any(|argument| argument == "libx264" || argument == "-force_key_frames"),
                "copy mode must not emit encoder/GOP options: {argv:?}"
            );
        }
        pipeline.stop().await.expect("stop");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn compressed_copy_does_not_require_the_selected_hardware_encoder() {
        let directory = temp_dir("h264-copy-no-vaapi");
        let format = FrameFormat::new(PixelFormat::H264, 320, 240);
        let (source, _) = FakeSource::new(
            format,
            vec![Ok(frame(format, 0, vec![0, 0, 0, 1, 0x65, 0x88]))],
            false,
        );
        let recording = RecordingSpawner::default();
        let spawns = recording.spawns.clone();
        // The conservative probe knows no hardware encoder and the configured
        // render node does not exist. A stream copy must still start: it never
        // invokes the encoder.
        let mut pipeline = HlsPipeline::start_with_spawner_and_probe(
            Box::new(source),
            HlsConfig {
                output_dir: directory.clone(),
                video_encoder: HlsEncoder::VaapiH264,
                vaapi_device: directory.join("missing-renderD128"),
                ..HlsConfig::default()
            },
            spawner(recording),
            Arc::new(StaticEncoderProbe::software()),
        )
        .expect("H.264 copy starts without a VAAPI device");

        {
            let spawns = spawns.lock().unwrap();
            let argv = &spawns[0].2;
            assert!(argv.windows(2).any(|window| window == ["-c:v", "copy"]));
            assert!(!argv
                .windows(2)
                .any(|window| window == ["-c:v", "h264_vaapi"]));
        }
        pipeline.stop().await.expect("stop");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn hevc_source_is_copied_with_index_timestamps_and_hvc1_tag() {
        let directory = temp_dir("hevc-copy");
        let format = FrameFormat::new(PixelFormat::Hevc, 320, 240);
        let access_units = vec![0, 0, 0, 1, 0x40, 0x01, 0x0c, 0x01, 0xff];
        let (source, _) = FakeSource::new(
            format,
            vec![Ok(frame(format, 0, access_units.clone()))],
            false,
        );
        let recording = RecordingSpawner::default();
        let writes = recording.writes.clone();
        let spawns = recording.spawns.clone();
        let mut pipeline = HlsPipeline::start_with_spawner(
            Box::new(source),
            HlsConfig {
                output_dir: directory.clone(),
                video_encoder: HlsEncoder::Hevc,
                ..HlsConfig::default()
            },
            spawner(recording),
        )
        .expect("HEVC copy source starts");

        wait_until(|| writes.lock().unwrap().len() == 1).await;
        assert_eq!(writes.lock().unwrap()[0], access_units);
        {
            let spawns = spawns.lock().unwrap();
            let argv = &spawns[0].2;
            assert!(argv.windows(2).any(|window| window == ["-f", "hevc"]));
            assert!(argv.windows(2).any(|window| window == ["-c:v", "copy"]));
            assert!(argv
                .windows(2)
                .any(|window| window == ["-bsf:v", "setts=pts=N:dts=N"]));
            assert!(argv.windows(2).any(|window| window == ["-tag:v", "hvc1"]));
        }
        pipeline.stop().await.expect("stop");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn av1_source_copy_uses_fragmented_mp4_segments() {
        let directory = temp_dir("av1-copy");
        let format = FrameFormat::new(PixelFormat::Av1, 320, 240);
        let access_units = vec![0x0a, 0x0b, 0x00, 0x00, 0x00, 0x04, 0x00];
        let (source, _) = FakeSource::new(
            format,
            vec![Ok(frame(format, 0, access_units.clone()))],
            false,
        );
        let recording = RecordingSpawner::default();
        let writes = recording.writes.clone();
        let spawns = recording.spawns.clone();
        let mut pipeline = HlsPipeline::start_with_spawner(
            Box::new(source),
            HlsConfig {
                output_dir: directory.clone(),
                video_encoder: HlsEncoder::Av1Svt,
                ..HlsConfig::default()
            },
            spawner(recording),
        )
        .expect("AV1 copy source starts");

        wait_until(|| writes.lock().unwrap().len() == 1).await;
        assert_eq!(writes.lock().unwrap()[0], access_units);
        {
            let spawns = spawns.lock().unwrap();
            let argv = &spawns[0].2;
            assert!(argv.windows(2).any(|window| window == ["-f", "obu"]));
            assert!(argv.windows(2).any(|window| window == ["-c:v", "copy"]));
            assert!(argv
                .windows(2)
                .any(|window| window == ["-hls_segment_type", "fmp4"]));
            assert!(argv.windows(2).any(|window| {
                window[0] == "-hls_fmp4_init_filename" && window[1] == "init.mp4"
            }));
            assert!(
                argv.iter()
                    .any(|argument| argument.ends_with("seg_%05d.m4s")),
                "AV1 copy must not write mpegts segments: {argv:?}"
            );
        }
        pipeline.stop().await.expect("stop");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn compressed_source_with_a_different_encoder_is_reencoded() {
        let directory = temp_dir("h264-to-hevc");
        let format = FrameFormat::new(PixelFormat::H264, 320, 240);
        let access_units = vec![0, 0, 0, 1, 0x65, 0x88, 0x84, 0x00];
        let (source, _) = FakeSource::new(
            format,
            vec![Ok(frame(format, 0, access_units.clone()))],
            false,
        );
        let recording = RecordingSpawner::default();
        let writes = recording.writes.clone();
        let spawns = recording.spawns.clone();
        let mut pipeline = HlsPipeline::start_with_spawner(
            Box::new(source),
            HlsConfig {
                output_dir: directory.clone(),
                video_encoder: HlsEncoder::Hevc,
                ..HlsConfig::default()
            },
            spawner(recording),
        )
        .expect("H.264 to HEVC re-encode starts");

        wait_until(|| writes.lock().unwrap().len() == 1).await;
        // The feeder still passes the compressed access unit through; ffmpeg
        // decodes and re-encodes it because the target codec differs.
        assert_eq!(writes.lock().unwrap()[0], access_units);
        {
            let spawns = spawns.lock().unwrap();
            let argv = &spawns[0].2;
            assert!(argv.windows(2).any(|window| window == ["-f", "h264"]));
            assert!(argv.windows(2).any(|window| window == ["-c:v", "libx265"]));
            assert!(
                !argv.windows(2).any(|window| window == ["-c:v", "copy"]),
                "mismatched encoder must not copy: {argv:?}"
            );
        }
        pipeline.stop().await.expect("stop");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn compressed_frames_are_never_paced_away() {
        let directory = temp_dir("h264-pacing");
        let format = FrameFormat::new(PixelFormat::H264, 320, 240);
        let frames: Vec<_> = (0..5)
            .map(|sequence| {
                Ok(frame(
                    format,
                    sequence,
                    vec![0, 0, 0, 1, 0x41, sequence as u8],
                ))
            })
            .collect();
        let (source, stopped) = FakeSource::new(format, frames, false);
        let recording = RecordingSpawner::default();
        let writes = recording.writes.clone();
        let mut pipeline = HlsPipeline::start_with_spawner(
            Box::new(source),
            HlsConfig {
                output_dir: directory.clone(),
                // A 1 fps pacer would drop four of five immediately arriving
                // access units; copy mode must still write every one.
                fps: 1,
                ..HlsConfig::default()
            },
            spawner(recording),
        )
        .expect("H.264 copy source starts");

        wait_until(|| writes.lock().unwrap().len() == 5).await;
        wait_until(|| stopped.load(Ordering::SeqCst)).await;
        assert_eq!(writes.lock().unwrap().len(), 5);
        pipeline.stop().await.expect("stop");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn compressed_input_layouts_are_valid_configuration() {
        for input in [PixelFormat::H264, PixelFormat::Hevc, PixelFormat::Av1] {
            HlsConfig {
                input_pixel_format: input,
                ..HlsConfig::default()
            }
            .validate()
            .unwrap_or_else(|error| panic!("{input} should be valid: {error}"));
        }
        assert!(matches!(
            HlsConfig {
                input_pixel_format: PixelFormat::Yuyv,
                ..HlsConfig::default()
            }
            .validate(),
            Err(HlsError::UnsupportedFormat(PixelFormat::Yuyv))
        ));
    }

    #[tokio::test]
    async fn write_failure_stops_the_pipeline_and_is_reported() {
        let directory = temp_dir("write-failure");
        let format = FrameFormat::rgb24(1, 1);
        let (source, stopped) = FakeSource::new(format, vec![Ok(rgb_frame(1, 1, 0, 0x7f))], false);
        let recording = RecordingSpawner {
            fail_write: true,
            ..RecordingSpawner::default()
        };
        let mut pipeline = HlsPipeline::start_with_spawner(
            Box::new(source),
            HlsConfig {
                output_dir: directory.clone(),
                ..HlsConfig::default()
            },
            spawner(recording),
        )
        .expect("start pipeline");

        wait_until(|| pipeline.status().state() == HlsState::Failed).await;
        wait_until(|| stopped.load(Ordering::SeqCst)).await;
        let status = pipeline.status();
        assert_eq!(status.status_name(), "failed");
        assert!(status
            .error()
            .unwrap_or_default()
            .contains("writing a frame to ffmpeg failed"));
        assert!(!pipeline.is_running());
        pipeline.stop().await.expect("stop");
        assert_eq!(pipeline.status().state(), HlsState::Failed);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn stop_is_idempotent_and_ends_the_frame_task() {
        let directory = temp_dir("stop");
        let format = FrameFormat::rgb24(1, 1);
        let (source, stopped) = FakeSource::new(format, vec![Ok(rgb_frame(1, 1, 0, 0xaa))], true);
        let recording = RecordingSpawner::default();
        let writes = recording.writes.clone();
        let closed = recording.closed.clone();
        let mut pipeline = HlsPipeline::start_with_spawner(
            Box::new(source),
            HlsConfig {
                output_dir: directory.clone(),
                ..HlsConfig::default()
            },
            spawner(recording),
        )
        .expect("start pipeline");

        wait_until(|| writes.lock().unwrap().len() == 1).await;
        assert!(pipeline.is_running());

        pipeline.stop().await.expect("first stop");
        pipeline.stop().await.expect("second stop is a no-op");

        assert!(!pipeline.is_running());
        assert!(stopped.load(Ordering::SeqCst));
        assert!(closed.load(Ordering::SeqCst));
        assert_eq!(writes.lock().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn unknown_dimensions_are_learned_from_the_first_frame() {
        let directory = temp_dir("lazy");
        let format = FrameFormat::rgb24(0, 0);
        let frame = Frame::with_data(FrameFormat::rgb24(4, 2), 0, 0, true, vec![0x33; 4 * 2 * 3])
            .expect("valid frame");
        let (source, _) = FakeSource::new(format, vec![Ok(frame)], false);
        let recording = RecordingSpawner::default();
        let writes = recording.writes.clone();
        let spawns = recording.spawns.clone();

        let mut pipeline = HlsPipeline::start_with_spawner(
            Box::new(source),
            HlsConfig {
                output_dir: directory.clone(),
                ..HlsConfig::default()
            },
            spawner(recording),
        )
        .expect("start pipeline");

        wait_until(|| writes.lock().unwrap().len() == 1).await;
        let spawns = spawns.lock().unwrap().clone();
        assert_eq!(spawns.len(), 1);
        assert_eq!(spawns[0].0, 4);
        assert_eq!(spawns[0].1, 2);
        assert!(spawns[0].2.contains(&"4x2".to_owned()));
        pipeline.stop().await.expect("stop");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn frame_size_change_restarts_ffmpeg_at_the_new_size_and_appends_the_playlist() {
        let directory = temp_dir("resolution-change");
        let format = FrameFormat::rgb24(0, 0);
        let first = rgb_frame(640, 480, 0, 0x11);
        let second = rgb_frame(1280, 800, 1, 0x22);
        let clock = ManualClock::new(Instant::now());
        let (source, stopped) = FakeSource::new(format, vec![Ok(first), Ok(second)], false);
        let source = source.with_clock(clock.clone(), Duration::from_millis(200));

        let recording = RecordingSpawner::default();
        let writes = recording.writes.clone();
        let spawns = recording.spawns.clone();
        let closed_sinks = recording.closed_sinks.clone();
        let mut pipeline = HlsPipeline::start_with_clock(
            Box::new(source),
            HlsConfig {
                output_dir: directory.clone(),
                fps: 5,
                ..HlsConfig::default()
            },
            spawner(recording),
            Arc::new(StaticEncoderProbe::software()),
            clock,
        )
        .expect("start pipeline");

        wait_until(|| writes.lock().unwrap().len() == 2 && stopped.load(Ordering::SeqCst)).await;
        let spawns = spawns.lock().unwrap().clone();
        assert_eq!(spawns.len(), 2, "a size change spawns one new generation");
        assert_eq!((spawns[0].0, spawns[0].1), (640, 480));
        assert_eq!((spawns[1].0, spawns[1].1), (1280, 800));
        assert!(spawns[0].2.contains(&"640x480".to_owned()));
        assert!(spawns[1].2.contains(&"1280x800".to_owned()));
        assert!(
            spawns[0].2.contains(&"delete_segments".to_owned())
                && !spawns[0]
                    .2
                    .contains(&"delete_segments+append_list+discont_start".to_owned()),
            "the first generation starts a fresh playlist"
        );
        assert!(
            spawns[1]
                .2
                .contains(&"delete_segments+append_list+discont_start".to_owned()),
            "a restart appends to the playlist and marks a discontinuity"
        );
        for expected in ["libx264", "4000k", "-hls_time", "1", "-hls_list_size", "4"] {
            assert!(
                spawns[1].2.contains(&expected.to_owned()),
                "restart generation keeps `{expected}`: {:?}",
                spawns[1].2
            );
        }
        assert_eq!(
            spawns[1].2.last().map(|argument| argument.as_str()),
            Some(directory.join("stream.m3u8").to_str().unwrap()),
            "a restart writes the same playlist path"
        );

        {
            let sinks = closed_sinks.lock().unwrap();
            assert_eq!(sinks.len(), 2);
            // The fake spawner has no OS child, so the observable stop signal is
            // its sink close; `run_pipeline` calls `kill_child` on the real child
            // immediately after closing that sink.
            assert!(
                sinks[0].load(Ordering::SeqCst),
                "the old ffmpeg generation's stdin/child must be stopped first"
            );
        }

        {
            let writes = writes.lock().unwrap();
            assert_eq!(writes[0].len(), 640 * 480 * 3);
            assert_eq!(writes[1].len(), 1280 * 800 * 3);
            assert_eq!(writes[0][0], 0x11);
            assert_eq!(writes[1][0], 0x22);
        }

        assert_eq!(pipeline.status().state(), HlsState::Stopped);
        pipeline.stop().await.expect("stop");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn pinned_dimensions_reject_a_frame_size_change_instead_of_scaling() {
        let directory = temp_dir("pinned-resolution");
        let format = FrameFormat::rgb24(640, 480);
        let clock = ManualClock::new(Instant::now());
        let (source, stopped) = FakeSource::new(
            format,
            vec![
                Ok(rgb_frame(640, 480, 0, 0x33)),
                Ok(rgb_frame(1280, 800, 1, 0x44)),
            ],
            false,
        );
        let source = source.with_clock(clock.clone(), Duration::from_millis(200));

        let recording = RecordingSpawner::default();
        let spawns = recording.spawns.clone();
        let writes = recording.writes.clone();
        let mut pipeline = HlsPipeline::start_with_clock(
            Box::new(source),
            HlsConfig {
                output_dir: directory.clone(),
                fps: 5,
                width: Some(640),
                height: Some(480),
                ..HlsConfig::default()
            },
            spawner(recording),
            Arc::new(StaticEncoderProbe::software()),
            clock,
        )
        .expect("start pipeline");

        wait_until(|| {
            stopped.load(Ordering::SeqCst) && pipeline.status().state() == HlsState::Failed
        })
        .await;
        assert_eq!(
            spawns.lock().unwrap().len(),
            1,
            "pinned dimensions never restart"
        );
        assert_eq!(
            writes.lock().unwrap().len(),
            1,
            "the bad frame is not written"
        );
        let error = pipeline.status().error().unwrap_or_default();
        assert!(
            error.contains("frame dimensions 1280x800 do not match the HLS input 640x480"),
            "unexpected error: {error}"
        );
        assert!(!pipeline.is_running());
        pipeline.stop().await.expect("stop");
        assert_eq!(pipeline.status().state(), HlsState::Failed);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn failed_restart_marks_the_pipeline_failed_and_does_not_feed_the_dead_child() {
        let directory = temp_dir("resolution-restart-failure");
        let format = FrameFormat::rgb24(640, 480);
        let clock = ManualClock::new(Instant::now());
        let (source, stopped) = FakeSource::new(
            format,
            vec![
                Ok(rgb_frame(640, 480, 0, 0x55)),
                Ok(rgb_frame(1280, 800, 1, 0x66)),
            ],
            false,
        );
        let source = source.with_clock(clock.clone(), Duration::from_millis(200));

        let recording = RecordingSpawner {
            fail_spawn_on: Some(2),
            ..RecordingSpawner::default()
        };
        let spawns = recording.spawns.clone();
        let writes = recording.writes.clone();
        let closed_sinks = recording.closed_sinks.clone();
        let mut pipeline = HlsPipeline::start_with_clock(
            Box::new(source),
            HlsConfig {
                output_dir: directory.clone(),
                fps: 5,
                ..HlsConfig::default()
            },
            spawner(recording),
            Arc::new(StaticEncoderProbe::software()),
            clock,
        )
        .expect("start pipeline");

        wait_until(|| {
            stopped.load(Ordering::SeqCst) && pipeline.status().state() == HlsState::Failed
        })
        .await;
        assert_eq!(spawns.lock().unwrap().len(), 1);
        assert_eq!(
            writes.lock().unwrap().len(),
            1,
            "the new-size frame is never written to the dead child"
        );
        let error = pipeline.status().error().unwrap_or_default();
        assert!(
            error.contains("HLS restart failed"),
            "unexpected error: {error}"
        );
        assert!(error.contains("1280x800"), "unexpected error: {error}");
        assert!(
            closed_sinks.lock().unwrap()[0].load(Ordering::SeqCst),
            "the old child is stopped even when the restart fails"
        );
        assert!(!pipeline.is_running());
        pipeline.stop().await.expect("stop");
        assert_eq!(pipeline.status().state(), HlsState::Failed);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn hls_status_never_claims_running_before_the_manifest_exists() {
        let directory = temp_dir("status");
        let manifest = directory.join("stream.m3u8");
        let status = HlsStatus::starting(manifest.clone());

        assert_eq!(status.state(), HlsState::Starting);
        assert_eq!(status.status_name(), "failed");
        assert!(status
            .error()
            .unwrap_or_default()
            .contains("has not been written yet"));

        std::fs::write(&manifest, "#EXTM3U\n").expect("write manifest");
        assert_eq!(status.status_name(), "running");
        assert_eq!(status.error(), None);

        status.set_failed("ffmpeg exited");
        assert_eq!(status.status_name(), "failed");
        assert_eq!(status.error().as_deref(), Some("ffmpeg exited"));

        assert_eq!(HlsStatus::not_configured().status_name(), "not-configured");
        assert_eq!(
            HlsStatus::failed("no capture source").status_name(),
            "failed"
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn spawn_failure_is_a_typed_error() {
        let directory = temp_dir("spawn-failure");
        let (source, _) = FakeSource::new(
            FrameFormat::rgb24(2, 2),
            vec![Ok(rgb_frame(2, 2, 0, 0))],
            false,
        );
        let error = HlsPipeline::start(
            Box::new(source),
            HlsConfig {
                output_dir: directory.clone(),
                ffmpeg_bin: PathBuf::from("/nonexistent/ozma-test-ffmpeg"),
                ..HlsConfig::default()
            },
        )
        .err()
        .expect("spawn must fail");
        assert!(matches!(error, HlsError::Spawn { .. }));
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn hardware_start_reports_missing_vaapi_device_and_unavailable_encoder() {
        let directory = temp_dir("hardware-availability");
        let missing_device = directory.join("missing-renderD128");

        let hardware_probe = Arc::new(StaticEncoderProbe::with_encoders([
            HlsEncoder::H264,
            HlsEncoder::VaapiH264,
        ]));
        let (source, _) = FakeSource::new(
            FrameFormat::rgb24(2, 2),
            vec![Ok(rgb_frame(2, 2, 0, 0))],
            false,
        );
        let error = HlsPipeline::start_with_spawner_and_probe(
            Box::new(source),
            HlsConfig {
                output_dir: directory.clone(),
                video_encoder: HlsEncoder::VaapiH264,
                vaapi_device: missing_device.clone(),
                ..HlsConfig::default()
            },
            spawner(RecordingSpawner::default()),
            hardware_probe.clone(),
        )
        .err()
        .expect("missing VAAPI device must fail");
        assert!(matches!(error, HlsError::VaapiDevice { .. }), "{error}");
        assert!(error.to_string().contains("missing-renderD128"));

        // With a device path present but no matching ffmpeg encoder, the probe
        // evidence decides: no fallback, no spawn.
        let device = directory.join("renderD128");
        std::fs::write(&device, b"").expect("fake device file");
        let recording = RecordingSpawner::default();
        let spawns = recording.spawns.clone();
        let (source, _) = FakeSource::new(
            FrameFormat::rgb24(2, 2),
            vec![Ok(rgb_frame(2, 2, 0, 0))],
            false,
        );
        let error = HlsPipeline::start_with_spawner_and_probe(
            Box::new(source),
            HlsConfig {
                output_dir: directory.clone(),
                video_encoder: HlsEncoder::VaapiH264,
                vaapi_device: device.clone(),
                ..HlsConfig::default()
            },
            spawner(recording),
            Arc::new(StaticEncoderProbe::software()),
        )
        .err()
        .expect("unproven hardware must fail");
        assert!(
            matches!(error, HlsError::EncoderUnavailable { .. }),
            "{error}"
        );
        assert!(spawns.lock().unwrap().is_empty(), "no ffmpeg spawn");
        let _ = std::fs::remove_dir_all(directory);
    }

    struct RejectingRuntimeProbe;

    impl EncoderProbe for RejectingRuntimeProbe {
        fn availability(&self, _ffmpeg_bin: &Path) -> Result<EncoderAvailability, String> {
            Ok(EncoderAvailability::from_names([
                HlsEncoder::H264.ffmpeg_name(),
                HlsEncoder::VaapiH264.ffmpeg_name(),
            ]))
        }

        fn runtime_check(&self, _config: &HlsConfig) -> Result<(), String> {
            Err("the fake device rejected the probe encode".to_owned())
        }
    }

    #[tokio::test]
    async fn hardware_start_rejects_a_failed_runtime_probe_before_spawning() {
        let directory = temp_dir("hardware-runtime-probe");
        let device = directory.join("renderD128");
        std::fs::write(&device, b"").expect("fake device file");
        let recording = RecordingSpawner::default();
        let spawns = recording.spawns.clone();
        let (source, _) = FakeSource::new(
            FrameFormat::rgb24(2, 2),
            vec![Ok(rgb_frame(2, 2, 0, 0))],
            false,
        );

        let error = HlsPipeline::start_with_spawner_and_probe(
            Box::new(source),
            HlsConfig {
                output_dir: directory.clone(),
                video_encoder: HlsEncoder::VaapiH264,
                vaapi_device: device,
                ..HlsConfig::default()
            },
            spawner(recording),
            Arc::new(RejectingRuntimeProbe),
        )
        .err()
        .expect("a failed runtime probe must fail the start");

        assert!(
            matches!(error, HlsError::EncoderUnavailable { .. }),
            "{error}"
        );
        assert!(
            error.to_string().contains("real encode probe"),
            "the error must name the probe: {error}"
        );
        assert!(
            spawns.lock().unwrap().is_empty(),
            "no ffmpeg pipeline may start after a failed probe"
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn hardware_start_uses_vaapi_argv_when_probe_confirms_the_encoder() {
        let directory = temp_dir("hardware-start");
        let device = directory.join("renderD128");
        std::fs::write(&device, b"").expect("fake device file");
        let recording = RecordingSpawner::default();
        let spawns = recording.spawns.clone();
        let (source, _) = FakeSource::new(
            FrameFormat::rgb24(2, 2),
            vec![Ok(rgb_frame(2, 2, 0, 0x33))],
            false,
        );
        let mut pipeline = HlsPipeline::start_with_spawner_and_probe(
            Box::new(source),
            HlsConfig {
                output_dir: directory.clone(),
                video_encoder: HlsEncoder::VaapiH264,
                vaapi_device: device.clone(),
                ..HlsConfig::default()
            },
            spawner(recording),
            Arc::new(StaticEncoderProbe::with_encoders([
                HlsEncoder::H264,
                HlsEncoder::VaapiH264,
            ])),
        )
        .expect("proven hardware starts");

        let spawns = spawns.lock().unwrap().clone();
        assert_eq!(spawns.len(), 1);
        let argv = &spawns[0].2;
        assert!(argv
            .windows(2)
            .any(|window| window == ["-c:v", "h264_vaapi"]));
        assert!(argv.windows(2).any(
            |window| window[0] == "-vaapi_device" && window[1] == device.display().to_string()
        ));
        assert!(argv
            .windows(2)
            .any(|window| window == ["-vf", "format=nv12,hwupload"]));
        pipeline.stop().await.expect("stop");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn hardware_restart_never_falls_back_without_explicit_permission() {
        let directory = temp_dir("hardware-no-fallback");
        let calls = Arc::new(AtomicUsize::new(0));
        let fail_on = Arc::new(Mutex::new(Vec::new()));
        let stopped = Arc::new(Mutex::new(Vec::new()));
        let recording = RecordingSpawner::default();
        let spawns = recording.spawns.clone();
        let controller = HlsController::with_spawner(
            controller_factory(calls, fail_on, stopped),
            HlsConfig {
                output_dir: directory.clone(),
                ..HlsConfig::default()
            },
            spawner(recording),
        );
        controller.start().await.expect("start controller");

        let error = controller
            .restart_with_encoder_fallback(HlsEncoder::NvencH264, None, false)
            .await
            .expect_err("unproven NVENC must not be assumed");
        assert!(
            matches!(error, HlsError::EncoderUnavailable { .. }),
            "{error}"
        );
        assert!(controller.is_running(), "previous pipeline restored");
        assert_eq!(controller.config().video_encoder, HlsEncoder::H264);
        assert_eq!(
            spawns.lock().unwrap().len(),
            2,
            "initial generation plus the restoration"
        );

        let outcome = controller
            .restart_with_encoder_fallback(HlsEncoder::NvencH264, None, true)
            .await
            .expect("explicit fallback is allowed");
        assert_eq!(outcome.requested_encoder, HlsEncoder::NvencH264);
        assert_eq!(outcome.applied_encoder, HlsEncoder::H264);
        assert!(outcome.fallback.is_some());
        assert_eq!(controller.config().video_encoder, HlsEncoder::H264);
        controller.stop().await.expect("stop");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn controller_hardware_restart_applies_the_verified_encoder() {
        let directory = temp_dir("hardware-restart");
        let device = directory.join("renderD128");
        std::fs::write(&device, b"").expect("fake device file");
        let calls = Arc::new(AtomicUsize::new(0));
        let fail_on = Arc::new(Mutex::new(Vec::new()));
        let stopped = Arc::new(Mutex::new(Vec::new()));
        let recording = RecordingSpawner::default();
        let spawns = recording.spawns.clone();
        let controller = HlsController::with_spawner_and_probe(
            controller_factory(calls, fail_on, stopped),
            HlsConfig {
                output_dir: directory.clone(),
                vaapi_device: device.clone(),
                ..HlsConfig::default()
            },
            spawner(recording),
            Arc::new(StaticEncoderProbe::with_encoders([
                HlsEncoder::H264,
                HlsEncoder::VaapiH264,
            ])),
        );
        controller.start().await.expect("start controller");

        let outcome = controller
            .restart_with_encoder_fallback(HlsEncoder::VaapiH264, Some(3_000), false)
            .await
            .expect("verified hardware restarts");
        assert_eq!(outcome.requested_encoder, HlsEncoder::VaapiH264);
        assert_eq!(outcome.applied_encoder, HlsEncoder::VaapiH264);
        assert!(outcome.fallback.is_none());
        assert_eq!(controller.config().video_encoder, HlsEncoder::VaapiH264);
        assert_eq!(controller.config().bitrate_kbps, 3_000);

        let spawns = spawns.lock().unwrap().clone();
        assert_eq!(spawns.len(), 2);
        let argv = &spawns[1].2;
        assert!(argv
            .windows(2)
            .any(|window| window == ["-c:v", "h264_vaapi"]));
        assert!(argv.contains(&"3000k".to_owned()));
        controller.stop().await.expect("stop");
        let _ = std::fs::remove_dir_all(directory);
    }

    /// Opt-in live audio test: create a disposable null sink, play a generated
    /// tone into it, feed a real-time fake video source, and require ffprobe to
    /// see both the video codec and AAC with plausible durations in a segment.
    ///
    /// This intentionally uses a disposable sink named after the test process
    /// and unloads it in a guard; it never reads or writes the default sink.
    #[tokio::test]
    #[ignore = "requires ffmpeg/ffprobe/pactl; set OZMA_FFMPEG_AUDIO_TEST=1 and run with --ignored"]
    async fn real_ffmpeg_muxes_a_monitor_tone_into_hls_audio_and_video() {
        if std::env::var("OZMA_FFMPEG_AUDIO_TEST").as_deref() != Ok("1") {
            return;
        }
        if std::process::Command::new("pactl")
            .arg("info")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_err()
        {
            return;
        }

        struct Guard {
            module: Option<String>,
            tone: Option<std::process::Child>,
            sink: String,
        }
        impl Drop for Guard {
            fn drop(&mut self) {
                if let Some(mut tone) = self.tone.take() {
                    let _ = tone.kill();
                    let _ = tone.wait();
                }
                if let Some(module) = self.module.take() {
                    let _ = std::process::Command::new("pactl")
                        .args(["unload-module", &module])
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .status();
                }
                let _ = self.sink;
            }
        }

        let sink = format!("ozma-hls-audio-{}", std::process::id());
        let loaded = std::process::Command::new("pactl")
            .args([
                "load-module",
                "module-null-sink",
                &format!("sink_name={sink}"),
                "rate=48000",
                "channels=2",
            ])
            .output()
            .expect("run pactl load-module");
        assert!(
            loaded.status.success(),
            "pactl load-module failed: {}",
            String::from_utf8_lossy(&loaded.stderr)
        );
        let module = String::from_utf8_lossy(&loaded.stdout).trim().to_owned();
        let mut guard = Guard {
            module: Some(module),
            tone: None,
            sink: sink.clone(),
        };

        // Give the monitor a deterministic tone. `-re` keeps it paced.
        guard.tone = Some(
            std::process::Command::new("ffmpeg")
                .args([
                    "-hide_banner",
                    "-loglevel",
                    "error",
                    "-re",
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=frequency=440:sample_rate=48000:duration=12",
                    "-f",
                    "pulse",
                    &sink,
                ])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("spawn tone"),
        );

        // Wait for the monitor source to appear.
        let monitor = format!("{sink}.monitor");
        for _ in 0..100 {
            let sources = std::process::Command::new("pactl")
                .args(["list", "short", "sources"])
                .output()
                .expect("list sources");
            if String::from_utf8_lossy(&sources.stdout).contains(&monitor) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        for (label, encoder) in [("h264", HlsEncoder::H264), ("hevc", HlsEncoder::Hevc)] {
            let directory = temp_dir(&format!("real-audio-{label}"));
            let config = HlsConfig {
                output_dir: directory.clone(),
                fps: 10,
                segment_seconds: 0.5,
                playlist_size: 4,
                video_encoder: encoder,
                audio: Some(HlsAudioConfig::new(monitor.clone(), 128)),
                ..HlsConfig::default()
            };
            let (source, _) =
                PacedSource::new(FrameFormat::rgb24(64, 48), 25, Duration::from_millis(100));
            let mut pipeline = HlsPipeline::start_with_spawner_and_probe(
                Box::new(source),
                config,
                Arc::new(SystemFfmpegSpawner),
                Arc::new(StaticEncoderProbe::software()),
            )
            .unwrap_or_else(|error| panic!("{label}: start audio pipeline: {error}"));

            // Probe an already-closed segment (the second newest), not the file
            // ffmpeg may still be appending to.
            let latest = loop {
                if pipeline.manifest_path().is_file() {
                    if let Ok(entries) = std::fs::read_dir(pipeline.output_dir()) {
                        let mut segments: Vec<PathBuf> = entries
                            .filter_map(Result::ok)
                            .map(|entry| entry.path())
                            .filter(|path| {
                                path.extension().and_then(|ext| ext.to_str()) == Some("ts")
                            })
                            .collect();
                        segments.sort();
                        if segments.len() >= 2 {
                            break segments[segments.len() - 2].clone();
                        }
                    }
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            };

            // Let the chosen segment finalise before probing it.
            tokio::time::sleep(Duration::from_millis(300)).await;
            let probe = std::process::Command::new("ffprobe")
                .args([
                    "-v",
                    "error",
                    "-show_entries",
                    "stream=codec_name,codec_type,duration",
                    "-of",
                    "default=nw=1",
                ])
                .arg(&latest)
                .output()
                .expect("run ffprobe");
            assert!(
                probe.status.success(),
                "{label}: ffprobe failed: {}",
                String::from_utf8_lossy(&probe.stderr)
            );
            let report = String::from_utf8_lossy(&probe.stdout);
            eprintln!("{label} segment {}:\n{report}", latest.display());
            assert!(
                report.contains(&format!("codec_name={label}")),
                "{label}: video codec missing:\n{report}"
            );
            assert!(
                report.contains("codec_name=aac"),
                "{label}: AAC audio missing:\n{report}"
            );
            assert!(
                report.contains("codec_type=video") && report.contains("codec_type=audio"),
                "{label}: both stream types missing:\n{report}"
            );
            let durations: Vec<f64> = report
                .lines()
                .filter_map(|line| line.strip_prefix("duration="))
                .filter_map(|value| value.parse::<f64>().ok())
                .collect();
            assert!(
                !durations.is_empty() && durations.iter().all(|duration| *duration > 0.2),
                "{label}: segment streams have no plausible duration:\n{report}"
            );

            pipeline.stop().await.expect("stop audio pipeline");
            let _ = std::fs::remove_dir_all(directory);
        }
        drop(guard);
    }

    /// Opt-in real-ffmpeg pass-through test: generate genuine H.264, HEVC, and
    /// AV1 access units, feed them as a fake compressed capture source, and
    /// require `ffprobe` to see the matching codec and geometry in the produced
    /// HLS playlist. Default CI must not need ffmpeg.
    #[tokio::test]
    #[ignore = "requires ffmpeg/ffprobe; set OZMA_FFMPEG_TEST=1 and run with --ignored"]
    async fn real_ffmpeg_copies_compressed_access_units_with_probeable_segments() {
        if std::env::var("OZMA_FFMPEG_TEST").as_deref() != Ok("1") {
            return;
        }
        if std::process::Command::new("ffmpeg")
            .arg("-version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_err()
        {
            return;
        }

        for (label, pixel_format, encoder, source_args) in [
            (
                "h264",
                PixelFormat::H264,
                HlsEncoder::H264,
                vec!["-c:v", "libx264", "-preset", "ultrafast", "-g", "15"],
            ),
            (
                "hevc",
                PixelFormat::Hevc,
                HlsEncoder::Hevc,
                vec![
                    "-c:v",
                    "libx265",
                    "-preset",
                    "ultrafast",
                    "-x265-params",
                    "log-level=error:keyint=15:min-keyint=15:scenecut=0",
                ],
            ),
            (
                "av1",
                PixelFormat::Av1,
                HlsEncoder::Av1Svt,
                vec!["-c:v", "libsvtav1", "-preset", "10", "-g", "15"],
            ),
        ] {
            let directory = temp_dir(&format!("compressed-{label}"));
            let source_path = directory.join(format!("source.{label}"));
            let mut command = std::process::Command::new("ffmpeg");
            command.args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=64x48:rate=30:duration=2",
            ]);
            command.args(&source_args);
            command.args([
                "-pix_fmt",
                "yuv420p",
                "-f",
                if label == "av1" { "obu" } else { label },
                source_path.to_str().expect("utf-8 path"),
            ]);
            let status = command.status().expect("run source ffmpeg");
            assert!(status.success(), "could not generate {label} source");

            let bytes = std::fs::read(&source_path).expect("read source bitstream");
            let format = FrameFormat::new(pixel_format, 64, 48);
            let frame = Frame::with_data(format, 0, 0, true, bytes).expect("compressed frame");
            let (source, _) = FakeSource::new(format, vec![Ok(frame)], false);
            let config = HlsConfig {
                output_dir: directory.clone(),
                fps: 30,
                segment_seconds: 0.5,
                playlist_size: 4,
                video_encoder: encoder,
                ..HlsConfig::default()
            };
            let mut pipeline = HlsPipeline::start_with_spawner_and_probe(
                Box::new(source),
                config,
                Arc::new(SystemFfmpegSpawner),
                Arc::new(StaticEncoderProbe::software()),
            )
            .unwrap_or_else(|error| panic!("{label} copy pipeline did not start: {error}"));

            for _ in 0..200 {
                if pipeline.manifest_path().is_file()
                    && std::fs::read_dir(pipeline.output_dir())
                        .map(|entries| {
                            entries.filter_map(Result::ok).any(|entry| {
                                matches!(
                                    entry.path().extension().and_then(|ext| ext.to_str()),
                                    Some("ts" | "m4s")
                                )
                            })
                        })
                        .unwrap_or(false)
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            assert!(
                pipeline.manifest_path().is_file(),
                "{label}: ffmpeg did not write {}",
                pipeline.manifest_path().display()
            );

            let probe = std::process::Command::new("ffprobe")
                .args([
                    "-v",
                    "error",
                    "-count_frames",
                    "-show_entries",
                    "stream=codec_name,width,height,nb_read_frames",
                    "-of",
                    "default=nw=1",
                ])
                .arg(pipeline.manifest_path())
                .output()
                .expect("run ffprobe");
            assert!(
                probe.status.success(),
                "{label}: ffprobe failed: {}",
                String::from_utf8_lossy(&probe.stderr)
            );
            let report = String::from_utf8_lossy(&probe.stdout);
            assert!(
                report.contains(&format!("codec_name={label}")),
                "{label}: ffprobe did not see the copied codec:\n{report}"
            );
            assert!(
                report.contains("width=64") && report.contains("height=48"),
                "{label}: ffprobe geometry mismatch:\n{report}"
            );
            assert!(
                !report.contains("nb_read_frames=0"),
                "{label}: ffprobe decoded no frames:\n{report}"
            );

            pipeline.stop().await.expect("stop");
            let _ = std::fs::remove_dir_all(directory);
        }
    }

    /// Opt-in real-ffmpeg smoke test. Default CI must not need ffmpeg.
    #[tokio::test]
    #[ignore = "requires ffmpeg; set OZMA_FFMPEG_TEST=1 and run with --ignored"]
    async fn real_ffmpeg_writes_a_playlist() {
        if std::env::var("OZMA_FFMPEG_TEST").as_deref() != Ok("1") {
            return;
        }
        let directory = temp_dir("real-ffmpeg");
        let format = FrameFormat::rgb24(64, 48);
        let frames: Vec<_> = (0..40)
            .map(|sequence| Ok(rgb_frame(64, 48, sequence, sequence as u8)))
            .collect();
        let (source, _) = FakeSource::new(format, frames, false);
        let clock = ManualClock::new(Instant::now());
        let source = source.with_clock(clock.clone(), Duration::from_millis(100));
        let config = HlsConfig {
            output_dir: directory.clone(),
            segment_seconds: 0.5,
            playlist_size: 2,
            fps: 10,
            bitrate_kbps: 500,
            ..HlsConfig::default()
        };
        let mut pipeline = HlsPipeline::start_with_clock(
            Box::new(source),
            config,
            Arc::new(SystemFfmpegSpawner),
            Arc::new(StaticEncoderProbe::software()),
            clock,
        )
        .expect("start ffmpeg");

        for _ in 0..200 {
            if pipeline.manifest_path().is_file() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(
            pipeline.manifest_path().is_file(),
            "ffmpeg did not write {}",
            pipeline.manifest_path().display()
        );
        let manifest = std::fs::read_to_string(pipeline.manifest_path()).unwrap();
        assert!(manifest.contains("#EXTM3U"));
        assert!(
            std::fs::read_dir(pipeline.output_dir())
                .unwrap()
                .filter_map(Result::ok)
                .any(|entry| entry.path().extension().is_some_and(|ext| ext == "ts")),
            "ffmpeg did not write a segment"
        );

        pipeline.stop().await.expect("stop");
        assert!(pipeline.manifest_path().is_file());
        let _ = std::fs::remove_dir_all(directory);
    }

    fn mpegts_config(encoder: HlsEncoder) -> HlsConfig {
        HlsConfig {
            fps: 30,
            bitrate_kbps: 2_000,
            video_encoder: encoder,
            ..HlsConfig::default()
        }
    }

    #[test]
    fn mpegts_argv_reuses_the_hls_codec_path_and_muxes_to_stdout() {
        let h264 = ffmpeg_mpegts_argv(&mpegts_config(HlsEncoder::H264), 320, 240);
        assert!(h264.contains(&"-f".to_owned()));
        assert!(h264.contains(&"mpegts".to_owned()));
        assert_eq!(h264.last(), Some(&"pipe:1".to_owned()));
        assert!(h264.windows(2).any(|pair| pair == ["-c:v", "libx264"]));
        assert!(!h264.contains(&"hls".to_owned()));
        assert!(!h264.windows(2).any(|pair| pair == ["-c:v", "copy"]));

        let hevc = ffmpeg_mpegts_argv(&mpegts_config(HlsEncoder::Hevc), 320, 240);
        assert!(hevc.windows(2).any(|pair| pair == ["-c:v", "libx265"]));
        assert!(hevc.windows(2).any(|pair| pair == ["-pix_fmt", "yuv420p"]));
    }

    #[test]
    fn mpegts_argv_stream_copies_matching_compressed_sources_and_reencodes_mismatches() {
        let mut copy = mpegts_config(HlsEncoder::H264);
        copy.input_pixel_format = PixelFormat::H264;
        let argv = ffmpeg_mpegts_argv(&copy, 320, 240);
        assert!(argv.windows(2).any(|pair| pair == ["-c:v", "copy"]));
        assert!(!argv.windows(2).any(|pair| pair == ["-c:v", "libx264"]));
        assert!(argv.windows(2).any(|pair| pair == ["-f", "h264"]));

        let mut reencode = mpegts_config(HlsEncoder::Hevc);
        reencode.input_pixel_format = PixelFormat::H264;
        let argv = ffmpeg_mpegts_argv(&reencode, 320, 240);
        assert!(argv.windows(2).any(|pair| pair == ["-c:v", "libx265"]));
        assert!(!argv.windows(2).any(|pair| pair == ["-c:v", "copy"]));
        assert!(argv.windows(2).any(|pair| pair == ["-f", "h264"]));
    }

    #[test]
    fn mpegts_keyframe_detector_recognizes_h264_idr_and_hevc_irap() {
        use mpegts_test_support::{mpegts_fixture, ts_packet};

        assert!(mpegts_has_keyframe(
            CompressedCodec::H264,
            &mpegts_fixture(HlsEncoder::H264, true)
        ));
        assert!(!mpegts_has_keyframe(
            CompressedCodec::H264,
            &mpegts_fixture(HlsEncoder::H264, false)
        ));
        assert!(mpegts_has_keyframe(
            CompressedCodec::Hevc,
            &mpegts_fixture(HlsEncoder::Hevc, true)
        ));
        assert!(!mpegts_has_keyframe(
            CompressedCodec::Hevc,
            &mpegts_fixture(HlsEncoder::Hevc, false)
        ));
        // Non-TS bytes never claim a keyframe.
        assert!(!mpegts_has_keyframe(CompressedCodec::H264, &[0u8; 500]));
        // A packet without the sync byte is ignored.
        let mut broken = ts_packet(0x100, true, 0, &[0, 0, 1, 0xE0, 0, 0, 0x80, 0, 0, 0x65]);
        broken[0] = 0;
        assert!(!mpegts_has_keyframe(CompressedCodec::H264, &broken));
    }

    #[tokio::test]
    async fn mpegts_stream_returns_a_real_keyframe_and_stops_on_disconnect() {
        use mpegts_test_support::{mpegts_repeated, RecordingMpegTsSpawner, TestTsSource};

        let (source, stopped) = TestTsSource::rgb(16, 16, 200, true);
        let spawner = Arc::new(
            RecordingMpegTsSpawner::with_data(mpegts_repeated(HlsEncoder::H264, true, 80))
                .with_chunk(188),
        );
        let stream = start_mpegts_stream(
            Box::new(source),
            mpegts_config(HlsEncoder::H264),
            spawner.clone(),
            Arc::new(StaticEncoderProbe::software()),
        )
        .await
        .expect("H.264 stream");
        assert_eq!(stream.first[0], 0x47, "MPEG-TS sync byte");
        assert!(
            mpegts_has_keyframe(CompressedCodec::H264, &stream.first),
            "committed prefix contains the first IDR"
        );
        assert_eq!(
            spawner.argv()[..2],
            [
                PathBuf::from("ffmpeg").display().to_string(),
                "-hide_banner".to_owned()
            ]
        );
        assert!(spawner
            .argv()
            .windows(2)
            .any(|pair| pair == ["-c:v", "libx264"]));

        let MpegTsStream {
            first: _,
            mut receiver,
            task,
        } = stream;
        let _ = tokio::time::timeout(Duration::from_secs(2), receiver.recv()).await;
        drop(receiver);
        tokio::time::timeout(Duration::from_secs(3), task)
            .await
            .expect("stream task stops after disconnect")
            .expect("stream task joins");
        assert!(stopped.load(Ordering::SeqCst), "source stop() was called");
        assert!(spawner.closed.load(Ordering::SeqCst), "ffmpeg stdin closed");
    }

    #[tokio::test]
    async fn mpegts_stream_fails_before_commit_without_a_keyframe() {
        use mpegts_test_support::{mpegts_repeated, RecordingMpegTsSpawner, TestTsSource};

        let (source, stopped) = TestTsSource::rgb(16, 16, 20, false);
        let spawner = Arc::new(RecordingMpegTsSpawner::with_data(mpegts_repeated(
            HlsEncoder::H264,
            false,
            3,
        )));
        let error = start_mpegts_stream(
            Box::new(source),
            mpegts_config(HlsEncoder::H264),
            spawner,
            Arc::new(StaticEncoderProbe::software()),
        )
        .await
        .expect_err("no keyframe is a setup error");
        assert!(matches!(error, HlsError::Stream { .. }), "{error}");
        assert!(stopped.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn mpegts_stream_rejects_mjpeg_and_unavailable_encoders() {
        use mpegts_test_support::{RecordingMpegTsSpawner, TestTsSource};

        let (source, stopped) = TestTsSource::rgb(16, 16, 4, false);
        let error = start_mpegts_stream(
            Box::new(source),
            mpegts_config(HlsEncoder::Mjpeg),
            Arc::new(RecordingMpegTsSpawner::new(HlsEncoder::H264, true)),
            Arc::new(StaticEncoderProbe::software()),
        )
        .await
        .expect_err("MJPEG has no MPEG-TS keyframe detector");
        assert!(matches!(error, HlsError::UnsupportedStreamCodec { .. }));
        assert!(stopped.load(Ordering::SeqCst));

        let (source, stopped) = TestTsSource::rgb(16, 16, 4, false);
        let spawner = Arc::new(RecordingMpegTsSpawner::new(HlsEncoder::H264, true));
        let error = start_mpegts_stream(
            Box::new(source),
            mpegts_config(HlsEncoder::H264),
            spawner.clone(),
            Arc::new(StaticEncoderProbe::new(EncoderAvailability::default())),
        )
        .await
        .expect_err("ffmpeg advertised no H.264 encoder");
        assert!(matches!(error, HlsError::EncoderUnavailable { .. }));
        assert_eq!(spawner.spawns.load(Ordering::SeqCst), 0);
        assert!(stopped.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn mpegts_stream_stream_copies_a_compressed_h264_source() {
        use mpegts_test_support::{RecordingMpegTsSpawner, TestTsSource};

        let format = FrameFormat::new(PixelFormat::H264, 16, 16);
        let (source, stopped) = TestTsSource::compressed(format, 50, true);
        let spawner = Arc::new(RecordingMpegTsSpawner::new(HlsEncoder::H264, true));
        let stream = start_mpegts_stream(
            Box::new(source),
            mpegts_config(HlsEncoder::H264),
            spawner.clone(),
            Arc::new(StaticEncoderProbe::new(EncoderAvailability::default())),
        )
        .await
        .expect("compressed passthrough needs no encoder");
        let argv = spawner.argv();
        assert!(argv.windows(2).any(|pair| pair == ["-c:v", "copy"]));
        assert!(argv.windows(2).any(|pair| pair == ["-f", "h264"]));
        drop(stream.receiver);
        tokio::time::timeout(Duration::from_secs(3), stream.task)
            .await
            .expect("passthrough task stops")
            .expect("passthrough task joins");
        assert!(stopped.load(Ordering::SeqCst));
    }

    fn fmp4_config(encoder: HlsEncoder) -> HlsConfig {
        HlsConfig {
            fps: 10,
            bitrate_kbps: 2_000,
            video_encoder: encoder,
            ..HlsConfig::default()
        }
    }

    fn top_level_box_types(bytes: &[u8]) -> Vec<[u8; 4]> {
        let mut types = Vec::new();
        let mut offset = 0;
        while let Some(container) = mp4_box_at(bytes, offset) {
            types.push(container.kind);
            offset += container.size;
        }
        types
    }

    #[test]
    fn fmp4_argv_muxes_av1_or_copies_an_av1_obu_source() {
        let encode = ffmpeg_fmp4_argv(&fmp4_config(HlsEncoder::Av1Svt), 320, 240);
        assert_eq!(encode.last(), Some(&"pipe:1".to_owned()));
        assert!(encode.windows(2).any(|pair| pair == ["-f", "mp4"]));
        assert!(!encode.windows(2).any(|pair| pair == ["-f", "mpegts"]));
        assert!(encode.windows(2).any(|pair| pair == ["-c:v", "libsvtav1"]));
        assert!(encode
            .windows(2)
            .any(|pair| pair == ["-pix_fmt", "yuv420p"]));
        assert!(encode.windows(2).any(|pair| {
            pair[0] == "-movflags"
                && pair[1].contains("frag_keyframe")
                && pair[1].contains("empty_moov")
        }));

        let rav1e = ffmpeg_fmp4_argv(&fmp4_config(HlsEncoder::Av1Rav1e), 320, 240);
        assert!(rav1e.windows(2).any(|pair| pair == ["-c:v", "librav1e"]));
        assert!(rav1e.windows(2).any(|pair| pair == ["-speed", "10"]));

        let mut copy = fmp4_config(HlsEncoder::Av1Aom);
        copy.input_pixel_format = PixelFormat::Av1;
        let argv = ffmpeg_fmp4_argv(&copy, 320, 240);
        assert!(argv.windows(2).any(|pair| pair == ["-f", "obu"]));
        assert!(argv.windows(2).any(|pair| pair == ["-c:v", "copy"]));
        assert!(!argv.windows(2).any(|pair| pair == ["-c:v", "libaom-av1"]));

        let mut reencode = fmp4_config(HlsEncoder::Av1Svt);
        reencode.input_pixel_format = PixelFormat::H264;
        let argv = ffmpeg_fmp4_argv(&reencode, 320, 240);
        assert!(argv.windows(2).any(|pair| pair == ["-f", "h264"]));
        assert!(argv.windows(2).any(|pair| pair == ["-c:v", "libsvtav1"]));
        assert!(!argv.windows(2).any(|pair| pair == ["-c:v", "copy"]));
    }

    #[test]
    fn fmp4_keyframe_detector_requires_init_and_a_sync_sample() {
        use mpegts_test_support::{fmp4_fixture, fmp4_with_leading_non_keyframe};

        let keyframe = fmp4_fixture(true);
        let prefix = fmp4_init_and_keyframe(&keyframe).expect("init + sync fragment");
        assert_eq!(
            top_level_box_types(&prefix),
            vec![*b"ftyp", *b"moov", *b"moof", *b"mdat"]
        );

        // A non-sync fragment alone never commits.
        assert!(fmp4_init_and_keyframe(&fmp4_fixture(false)).is_none());
        // A truncated init segment never commits.
        assert!(fmp4_init_and_keyframe(&keyframe[..16]).is_none());

        // A mid-GOP source is trimmed to the init segment + first sync
        // fragment; the leading non-keyframe fragment is not sent.
        let leading = fmp4_with_leading_non_keyframe();
        let prefix = fmp4_init_and_keyframe(&leading).expect("later sync fragment");
        assert_eq!(
            top_level_box_types(&prefix),
            vec![*b"ftyp", *b"moov", *b"moof", *b"mdat"]
        );
        assert!(prefix.len() < leading.len());
    }

    #[test]
    fn mp4_box_parser_rejects_unrepresentable_offsets() {
        assert!(mp4_box_at(&[], usize::MAX).is_none());
    }

    #[tokio::test]
    async fn fmp4_stream_commits_init_and_keyframe_and_stops_on_disconnect() {
        use mpegts_test_support::{RecordingMpegTsSpawner, TestTsSource};

        let (source, stopped) = TestTsSource::rgb(16, 16, 200, true);
        let spawner = Arc::new(RecordingMpegTsSpawner::fmp4(true).with_chunk(64));
        let stream = start_fmp4_stream(
            Box::new(source),
            fmp4_config(HlsEncoder::Av1Svt),
            spawner.clone(),
            Arc::new(StaticEncoderProbe::software()),
        )
        .await
        .expect("AV1 fMP4 stream");
        assert_eq!(
            top_level_box_types(&stream.first),
            vec![*b"ftyp", *b"moov", *b"moof", *b"mdat"]
        );
        let argv = spawner.argv();
        assert!(argv.windows(2).any(|pair| pair == ["-f", "mp4"]));
        assert!(argv.windows(2).any(|pair| pair == ["-c:v", "libsvtav1"]));

        drop(stream.receiver);
        tokio::time::timeout(Duration::from_secs(3), stream.task)
            .await
            .expect("stream task stops after disconnect")
            .expect("stream task joins");
        assert!(stopped.load(Ordering::SeqCst), "source stop() was called");
        assert!(spawner.closed.load(Ordering::SeqCst), "ffmpeg stdin closed");
    }

    #[tokio::test]
    async fn fmp4_stream_fails_before_commit_without_a_sync_fragment() {
        use mpegts_test_support::{RecordingMpegTsSpawner, TestTsSource};

        let (source, stopped) = TestTsSource::rgb(16, 16, 20, false);
        let error = start_fmp4_stream(
            Box::new(source),
            fmp4_config(HlsEncoder::Av1Svt),
            Arc::new(RecordingMpegTsSpawner::fmp4(false)),
            Arc::new(StaticEncoderProbe::software()),
        )
        .await
        .expect_err("no sync fragment is a setup error");
        assert!(matches!(error, HlsError::Stream { .. }), "{error}");
        assert!(stopped.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn fmp4_stream_rejects_wrong_containers_and_unavailable_av1_encoders() {
        use mpegts_test_support::{RecordingMpegTsSpawner, TestTsSource};

        let (source, stopped) = TestTsSource::rgb(16, 16, 4, false);
        let error = start_fmp4_stream(
            Box::new(source),
            fmp4_config(HlsEncoder::H264),
            Arc::new(RecordingMpegTsSpawner::fmp4(true)),
            Arc::new(StaticEncoderProbe::software()),
        )
        .await
        .expect_err("H.264 belongs in MPEG-TS");
        assert!(matches!(error, HlsError::UnsupportedStreamCodec { .. }));
        assert!(stopped.load(Ordering::SeqCst));

        let (source, stopped) = TestTsSource::rgb(16, 16, 4, false);
        let error = start_mpegts_stream(
            Box::new(source),
            fmp4_config(HlsEncoder::Av1Svt),
            Arc::new(RecordingMpegTsSpawner::fmp4(true)),
            Arc::new(StaticEncoderProbe::software()),
        )
        .await
        .expect_err("AV1 belongs in fMP4");
        assert!(matches!(error, HlsError::UnsupportedStreamCodec { .. }));
        assert!(stopped.load(Ordering::SeqCst));

        let (source, stopped) = TestTsSource::rgb(16, 16, 4, false);
        let spawner = Arc::new(RecordingMpegTsSpawner::fmp4(true));
        let error = start_fmp4_stream(
            Box::new(source),
            fmp4_config(HlsEncoder::Av1Svt),
            spawner.clone(),
            Arc::new(StaticEncoderProbe::new(EncoderAvailability::default())),
        )
        .await
        .expect_err("ffmpeg advertised no AV1 encoder");
        assert!(matches!(error, HlsError::EncoderUnavailable { .. }));
        assert_eq!(spawner.spawns.load(Ordering::SeqCst), 0);
        assert!(stopped.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn fmp4_stream_copies_an_av1_source_without_an_encoder() {
        use mpegts_test_support::{RecordingMpegTsSpawner, TestTsSource};

        let format = FrameFormat::new(PixelFormat::Av1, 16, 16);
        let (source, stopped) = TestTsSource::compressed(format, 50, true);
        let spawner = Arc::new(RecordingMpegTsSpawner::fmp4(true));
        let stream = start_fmp4_stream(
            Box::new(source),
            fmp4_config(HlsEncoder::Av1Svt),
            spawner.clone(),
            Arc::new(StaticEncoderProbe::new(EncoderAvailability::default())),
        )
        .await
        .expect("AV1 passthrough needs no encoder");
        let argv = spawner.argv();
        assert!(argv.windows(2).any(|pair| pair == ["-f", "obu"]));
        assert!(argv.windows(2).any(|pair| pair == ["-c:v", "copy"]));
        assert!(argv.windows(2).any(|pair| pair == ["-f", "mp4"]));
        drop(stream.receiver);
        tokio::time::timeout(Duration::from_secs(3), stream.task)
            .await
            .expect("passthrough task stops")
            .expect("passthrough task joins");
        assert!(stopped.load(Ordering::SeqCst));
    }

    /// Live end-to-end check: a fake RGB capture source → real ffmpeg →
    /// MPEG-TS → `ffprobe`/decode. Requires `ffmpeg` and `ffprobe` on `PATH`.
    #[tokio::test]
    #[ignore = "requires ffmpeg/ffprobe and working software H.264/HEVC encoders"]
    async fn live_mpegts_stream_is_ffprobe_decodable_h264_and_hevc() {
        use mpegts_test_support::TestTsSource;
        use std::io::Write as _;

        for (encoder, expected_codec) in [(HlsEncoder::H264, "h264"), (HlsEncoder::Hevc, "hevc")] {
            let directory = temp_dir(&format!("live-mpegts-{expected_codec}"));
            let path = directory.join("stream.ts");
            let (source, stopped) = TestTsSource::rgb(160, 120, 60, false);
            let config = HlsConfig {
                fps: 30,
                bitrate_kbps: 900,
                video_encoder: encoder,
                ..HlsConfig::default()
            };
            let stream = start_mpegts_stream(
                Box::new(source),
                config,
                Arc::new(SystemMpegTsSpawner),
                Arc::new(SystemEncoderProbe::new()),
            )
            .await
            .unwrap_or_else(|error| panic!("{expected_codec} stream: {error}"));
            let MpegTsStream {
                first,
                mut receiver,
                task,
            } = stream;
            let mut file = std::fs::File::create(&path).expect("stream file");
            file.write_all(&first).expect("write first keyframe");
            while let Ok(Some(chunk)) =
                tokio::time::timeout(Duration::from_millis(500), receiver.recv()).await
            {
                file.write_all(&chunk).expect("write chunk");
            }
            drop(receiver);
            let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
            file.flush().expect("flush stream");
            assert!(
                stopped.load(Ordering::SeqCst),
                "{expected_codec} source stopped"
            );
            assert!(
                std::fs::metadata(&path).expect("stream file").len() > 188 * 10,
                "{expected_codec} stream is too small"
            );

            let probe = std::process::Command::new("ffprobe")
                .args([
                    "-v",
                    "error",
                    "-select_streams",
                    "v:0",
                    "-show_entries",
                    "stream=codec_name,width,height",
                    "-of",
                    "json",
                ])
                .arg(&path)
                .output()
                .expect("run ffprobe");
            assert!(
                probe.status.success(),
                "{expected_codec} ffprobe failed: {}",
                String::from_utf8_lossy(&probe.stderr)
            );
            let info: serde_json::Value =
                serde_json::from_slice(&probe.stdout).expect("ffprobe JSON");
            assert_eq!(info["streams"][0]["codec_name"], expected_codec);
            assert_eq!(info["streams"][0]["width"], 160);
            assert_eq!(info["streams"][0]["height"], 120);

            let decoded = std::process::Command::new("ffmpeg")
                .args(["-v", "error", "-i"])
                .arg(&path)
                .args(["-map", "0:v:0", "-f", "null", "-"])
                .output()
                .expect("run ffmpeg decode");
            assert!(
                decoded.status.success(),
                "{expected_codec} decode failed: {}",
                String::from_utf8_lossy(&decoded.stderr)
            );

            let frames = std::process::Command::new("ffprobe")
                .args([
                    "-v",
                    "error",
                    "-select_streams",
                    "v:0",
                    "-count_frames",
                    "-show_entries",
                    "stream=nb_read_frames",
                    "-of",
                    "default=nokey=1:noprint_wrappers=1",
                ])
                .arg(&path)
                .output()
                .expect("run ffprobe frame count");
            let frames = String::from_utf8_lossy(&frames.stdout);
            let frames: u64 = frames.trim().parse().expect("decoded frame count");
            assert!(
                frames >= 10,
                "{expected_codec} decoded only {frames} frames"
            );
            let _ = std::fs::remove_dir_all(directory);
        }
    }

    /// Live end-to-end AV1 check: a fake RGB capture source → real ffmpeg →
    /// fragmented MP4 → `ffprobe`/decode. Requires an AV1 encoder in ffmpeg.
    #[tokio::test]
    #[ignore = "requires ffmpeg/ffprobe and a working software AV1 encoder"]
    async fn live_fmp4_stream_is_ffprobe_decodable_av1() {
        use mpegts_test_support::TestTsSource;
        use std::io::Write as _;

        let directory = temp_dir("live-fmp4-av1");
        let path = directory.join("stream.mp4");
        let (source, stopped) = TestTsSource::rgb(160, 120, 60, false);
        let config = HlsConfig {
            fps: 30,
            bitrate_kbps: 900,
            video_encoder: HlsEncoder::Av1Svt,
            ..HlsConfig::default()
        };
        let stream = start_fmp4_stream(
            Box::new(source),
            config,
            Arc::new(SystemMpegTsSpawner),
            Arc::new(SystemEncoderProbe::new()),
        )
        .await
        .expect("AV1 fMP4 stream");
        let Fmp4Stream {
            first,
            mut receiver,
            task,
        } = stream;
        assert_eq!(&first[4..8], b"ftyp");
        let mut file = std::fs::File::create(&path).expect("stream file");
        file.write_all(&first).expect("write init + keyframe");
        while let Ok(Some(chunk)) =
            tokio::time::timeout(Duration::from_millis(500), receiver.recv()).await
        {
            file.write_all(&chunk).expect("write chunk");
        }
        drop(receiver);
        let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
        file.flush().expect("flush stream");
        assert!(stopped.load(Ordering::SeqCst), "AV1 source stopped");

        let probe = std::process::Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=codec_name,width,height",
                "-of",
                "json",
            ])
            .arg(&path)
            .output()
            .expect("run ffprobe");
        assert!(
            probe.status.success(),
            "ffprobe failed: {}",
            String::from_utf8_lossy(&probe.stderr)
        );
        let info: serde_json::Value = serde_json::from_slice(&probe.stdout).expect("ffprobe JSON");
        assert_eq!(info["streams"][0]["codec_name"], "av1");
        assert_eq!(info["streams"][0]["width"], 160);
        assert_eq!(info["streams"][0]["height"], 120);

        let decoded = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(&path)
            .args(["-map", "0:v:0", "-f", "null", "-"])
            .output()
            .expect("run ffmpeg decode");
        assert!(
            decoded.status.success(),
            "AV1 decode failed: {}",
            String::from_utf8_lossy(&decoded.stderr)
        );

        let frames = std::process::Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-count_frames",
                "-show_entries",
                "stream=nb_read_frames",
                "-of",
                "default=nokey=1:noprint_wrappers=1",
            ])
            .arg(&path)
            .output()
            .expect("run ffprobe frame count");
        let frames = String::from_utf8_lossy(&frames.stdout);
        let frames: u64 = frames.trim().parse().expect("decoded frame count");
        assert!(frames >= 10, "AV1 decoded only {frames} frames");
        let _ = std::fs::remove_dir_all(directory);
    }
}
