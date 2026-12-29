// SPDX-License-Identifier: AGPL-3.0-only
//! Real software H.264 encoding via the bundled OpenH264 library.
//!
//! [`H264SoftwareEncoder`] is the software fallback for the M1 media path. It
//! implements [`ozma_media::Encoder`], accepts the raw layouts a V4L2 capture
//! device can actually produce (`MJPEG`, `NV12`, `YUYV`, `RGB24`, `BGRA`),
//! converts them to tightly packed I420, and emits Annex-B H.264 access units.
//!
//! # Low latency and rate control
//!
//! The encoder is configured for interactive use: OpenH264's screen-content
//! real-time usage, a baseline profile (no B-frames), a single encoder thread,
//! frame skipping enabled so the requested bitrate can be met, and no internal
//! periodic-IDR timer. Keyframe cadence is owned by this type so
//! [`ozma_media::Encoder::request_keyframe`] and the configured GOP behave
//! predictably.
//!
//! # H.264 input
//!
//! When the capture device already produces H.264, this type switches to
//! **pass-through** mode. Annex-B access units are forwarded byte-for-byte and
//! keyframes are identified by scanning for an IDR NAL unit (type 5), because
//! driver flags are not always reliable. Pass-through cannot synthesize a
//! keyframe, so [`ozma_media::Encoder::request_keyframe`] returns a structured
//! error in that mode.
//!
//! # Deliberate limits
//!
//! * SDR only: HDR requests are rejected with [`ozma_protocol::codes::ENCODER_UNAVAILABLE`].
//! * I420 4:2:0 output; P010/HEVC/AV1 inputs are not converted.
//! * Color is limited-range BT.601 for SD and BT.709 for HD, signalled in the
//!   SPS VUI. Raw `NV12`/`YUYV` frames are assumed to match that matrix and are
//!   copied through rather than re-matrixed.
//! * Input payloads must be tightly packed (no stride padding). V4L2 sources in
//!   this workspace copy only `bytesused` bytes and expose no stride, so a
//!   padded buffer is rejected rather than silently misread.
//! * Odd `RGB24`/`BGRA`/`MJPEG` dimensions are cropped down to an even size,
//!   which is what OpenH264 requires. `NV12`/`YUYV` require even dimensions.
//! * No hardware encoder is claimed or used. See the crate docs for the
//!   hardware backend status.
//!
//! # Build requirement
//!
//! `openh264-sys2` compiles OpenH264's bundled sources. On a target where that
//! cannot build, this crate cannot construct a software encoder and reports a
//! structured `encoder.unavailable` error at runtime; it never pretends to
//! compress. A platform that needs a different codec backend should implement
//! [`ozma_media::Encoder`] behind an FFmpeg (or similar) sidecar, not a fake
//! encoder.

use std::fmt;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex, OnceLock,
};

use async_trait::async_trait;
use bytes::Bytes;
use openh264::encoder::{
    BitRate, Encoder, EncoderConfig, FrameRate, FrameType, IntraFramePeriod, Profile,
    RateControlMode, SpsPpsStrategy, UsageType, VuiConfig,
};
use openh264::formats::{YUVSlices, YUVSource};
use openh264::OpenH264API;
use ozma_media::{EncodedFrame, Frame, FrameFormat, MediaError, PixelFormat};
use ozma_protocol::{
    codes, ApiError, Codec, ColorFormat, EncodeCapability, EncoderBackend, MediaFormat,
};

/// Namespaced code for a frame that the encoder rejected at runtime.
///
/// The shared protocol guarantees `encoder.unavailable` and
/// `encoder.probe_failed`; this crate adds `encoder.encode_failed` for
/// per-frame payload failures (malformed JPEG, non-Annex-B H.264, and similar)
/// so callers can distinguish "this frame is bad" from "this encoder is gone".
pub const ENCODE_FAILED: &str = "encoder.encode_failed";

/// Largest width advertised by the software fallback.
pub const MAX_WIDTH: u32 = 1920;
/// Largest height advertised by the software fallback.
pub const MAX_HEIGHT: u32 = 1080;
/// Highest frame rate advertised by the software fallback.
pub const MAX_FPS: u32 = 60;

/// Default GOP when the requested frame rate is unknown.
const DEFAULT_GOP: u32 = 30;

/// Limited-range color matrix used when converting RGB-like input to I420.
///
/// H.264's conventional choice is BT.601 for SD and BT.709 for HD. Raw
/// NV12/YUYV frames are copied through unchanged, so this only selects the VUI
/// advertised in the SPS; it is still the caller's responsibility to capture a
/// stream whose matrix matches the mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ColorMatrix {
    Bt601,
    Bt709,
}

impl ColorMatrix {
    pub(crate) fn for_frame(width: usize, height: usize) -> Self {
        if height >= 720 || width >= 1280 {
            Self::Bt709
        } else {
            Self::Bt601
        }
    }

    fn vui(self) -> VuiConfig {
        match self {
            Self::Bt601 => VuiConfig::bt601(),
            Self::Bt709 => VuiConfig::bt709(),
        }
    }
}

/// Counters contain no frame data and may outlive a capture.
#[derive(Default)]
pub struct ConversionCounts {
    conversions: AtomicU64,
    reused: AtomicU64,
}

impl ConversionCounts {
    pub fn snapshot(&self) -> (u64, u64) {
        (
            self.conversions.load(Ordering::Relaxed),
            self.reused.load(Ordering::Relaxed),
        )
    }
}

struct Conversion {
    source: Frame,
    output: OnceLock<Result<Arc<I420Frame>, String>>,
}

/// Per-acquisition host-memory cache. The conversion policy (limited-range,
/// geometry-selected BT.601/709 and even crop) is fixed by convert_to_i420.
/// Keep the original Bytes alive so pointer identity cannot be recycled.
pub struct SharedI420 {
    recent: Mutex<std::collections::VecDeque<Arc<Conversion>>>,
    counts: Arc<ConversionCounts>,
}

impl SharedI420 {
    pub fn new(counts: Arc<ConversionCounts>) -> Self {
        Self {
            recent: Mutex::default(),
            counts,
        }
    }
    pub(crate) fn get(&self, frame: &Frame) -> Result<Arc<I420Frame>, String> {
        let entry = {
            let mut recent = self.recent.lock().expect("I420 cache lock");
            if let Some(hit) = recent.iter().find(|e| {
                e.source.sequence() == frame.sequence()
                    && e.source.pts_micros() == frame.pts_micros()
                    && e.source.format() == frame.format()
                    && std::ptr::eq(e.source.data(), frame.data())
            }) {
                hit.clone()
            } else {
                let entry = Arc::new(Conversion {
                    source: frame.clone(),
                    output: OnceLock::new(),
                });
                if recent.len() == 2 {
                    recent.pop_front();
                }
                recent.push_back(entry.clone());
                entry
            }
        };
        // Distinct pictures convert independently; never hold the registry
        // lock during conversion or while encoding either representation.
        let mut computed = false;
        let result = entry
            .output
            .get_or_init(|| {
                computed = true;
                convert_to_i420(frame.format(), frame.data()).map(Arc::new)
            })
            .clone()?;
        let counter = if computed {
            &self.counts.conversions
        } else {
            &self.counts.reused
        };
        counter.fetch_add(1, Ordering::Relaxed);
        Ok(result)
    }
}

/// A real software H.264 encoder.
///
/// Construct one with [`H264SoftwareEncoder::new`], then drive it through the
/// [`ozma_media::Encoder`] trait. The type is `Send` and can be moved to a
/// pipeline worker; encoding is synchronous CPU work with no internal delay.
pub struct H264SoftwareEncoder {
    incremental: Option<Incremental>,
    early: Option<Box<EarlyRgb>>,
    parallel_start: bool,
    conversions: Option<Arc<SharedI420>>,
    id: String,
    input: FrameFormat,
    output: MediaFormat,
    coded_width: usize,
    coded_height: usize,
    keyframe_interval: u32,
    frames_since_keyframe: u64,
    force_keyframe: bool,
    last_pts: Option<u64>,
    last_sequence: Option<u64>,
    encoded: u64,
    mode: Option<Mode>,
}

enum Mode {
    Software(Box<Encoder>),
    Passthrough,
}

impl fmt::Debug for H264SoftwareEncoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("H264SoftwareEncoder")
            .field("id", &self.id)
            .field("input", &self.input)
            .field("output", &self.output)
            .field(
                "mode",
                &if self.is_passthrough() {
                    "passthrough"
                } else {
                    "software"
                },
            )
            .field("keyframe_interval", &self.keyframe_interval)
            .field("encoded", &self.encoded)
            .finish()
    }
}

impl H264SoftwareEncoder {
    /// Build a software H.264 encoder for `input` honouring `request`.
    ///
    /// The encoded dimensions are the input dimensions rounded down to an even
    /// size (except for pass-through, which keeps the source dimensions).
    /// `request` supplies the frame rate and bitrate; a zero frame rate or
    /// bitrate is replaced with a conservative default instead of failing.
    ///
    /// # Errors
    ///
    /// Returns a structured [`ApiError`] when the requested codec is not H.264,
    /// the request asks for HDR, the input layout is not one this backend can
    /// convert, the dimensions are unusable, or OpenH264 cannot initialise.
    pub fn new(input: FrameFormat, request: MediaFormat) -> Result<Self, ApiError> {
        if request.codec != Codec::H264 {
            return Err(ApiError::new(
                codes::ENCODER_UNAVAILABLE,
                format!(
                    "The software encoder produces H.264 only; `{}` was requested.",
                    request.codec.as_str()
                ),
            )
            .with_details(request.codec.as_str().to_owned())
            .with_remediation(
                "Request H.264, or use a backend that supports the requested codec.",
            ));
        }

        if request.hdr || request.color.is_hdr() {
            return Err(ApiError::new(
                codes::ENCODER_UNAVAILABLE,
                "The software H.264 encoder supports SDR (8-bit 4:2:0) only.",
            )
            .with_details("hdr".to_owned())
            .with_remediation(
                "Request an SDR format, or use a hardware encoder for HDR capture.",
            ));
        }

        if input.width == 0 || input.height == 0 {
            return Err(ApiError::invalid(format!(
                "The encoder input format must have non-zero dimensions, got {}x{}.",
                input.width, input.height
            )));
        }

        let passthrough = input.pixel_format == PixelFormat::H264;
        if !passthrough
            && !matches!(
                input.pixel_format,
                PixelFormat::Mjpeg
                    | PixelFormat::Nv12
                    | PixelFormat::Yuyv
                    | PixelFormat::Rgb24
                    | PixelFormat::Bgra
            )
        {
            return Err(ApiError::new(
                codes::ENCODER_UNAVAILABLE,
                format!(
                    "The software H.264 encoder cannot convert `{}` input.",
                    input.pixel_format
                ),
            )
            .with_details(input.pixel_format.as_str().to_owned())
            .with_remediation(
                "Capture MJPEG, NV12, YUYV, RGB24, or BGRA, or pass H.264 through directly.",
            ));
        }

        let (coded_width, coded_height) = if passthrough {
            (
                usize::try_from(input.width).map_err(|_| dimension_error(input))?,
                usize::try_from(input.height).map_err(|_| dimension_error(input))?,
            )
        } else {
            coded_dimensions(input)?
        };

        let fps = if request.fps == 0 { 30 } else { request.fps };
        let bitrate_kbps = if request.bitrate_kbps == 0 {
            2_000
        } else {
            request.bitrate_kbps
        };
        let keyframe_interval = if request.fps == 0 {
            DEFAULT_GOP
        } else {
            request.fps.clamp(1, 600)
        };

        let mut output = MediaFormat::new(
            Codec::H264,
            u32::try_from(coded_width).unwrap_or(u32::MAX),
            u32::try_from(coded_height).unwrap_or(u32::MAX),
            fps,
            bitrate_kbps,
        );
        output.color = ColorFormat::Sdr;

        let (id, mode) = if passthrough {
            ("h264-passthrough".to_owned(), Mode::Passthrough)
        } else {
            let matrix = ColorMatrix::for_frame(coded_width, coded_height);
            let config = EncoderConfig::new()
                .bitrate(BitRate::from_bps(bitrate_kbps.saturating_mul(1_000)))
                .max_frame_rate(FrameRate::from_hz(fps as f32))
                .rate_control_mode(RateControlMode::Bitrate)
                .usage_type(UsageType::ScreenContentRealTime)
                .profile(Profile::Baseline)
                .vui(matrix.vui())
                .sps_pps_strategy(SpsPpsStrategy::ConstantId)
                // Keyframe cadence is driven by this type; disabling the
                // internal timer keeps forced keyframes and GOP accounting in
                // one place.
                .intra_frame_period(IntraFramePeriod::from_num_frames(0))
                // Frame skipping is what lets OpenH264 honour the requested
                // bitrate in real-time mode instead of merely warning about it.
                .skip_frames(true)
                .adaptive_quantization(false)
                .background_detection(false)
                .num_threads(1);
            let encoder = Encoder::with_api_config(OpenH264API::from_source(), config).map_err(
                |error| {
                    ApiError::new(
                        codes::ENCODER_UNAVAILABLE,
                        format!("Failed to initialise the OpenH264 software encoder: {error}"),
                    )
                    .with_details("openh264".to_owned())
                    .with_remediation(
                        "Check that the bundled OpenH264 library is available for this target and that the frame dimensions are usable.",
                    )
                },
            )?;
            (
                "openh264-software-h264".to_owned(),
                Mode::Software(Box::new(encoder)),
            )
        };

        Ok(Self {
            early: None,
            incremental: None,
            parallel_start: false,
            conversions: None,
            id,
            input,
            output,
            coded_width,
            coded_height,
            keyframe_interval,
            frames_since_keyframe: 0,
            force_keyframe: false,
            last_pts: None,
            last_sequence: None,
            encoded: 0,
            mode: Some(mode),
        })
    }

    /// Allow one bounded RGB conversion worker during the first real encode.
    pub fn enable_parallel_start(&mut self) {
        self.parallel_start = true;
    }

    /// Enable one private I420 baseline. Must be used only for trusted BGRA
    /// capture metadata. Shared conversion caching takes precedence.
    pub fn enable_incremental(
        &mut self,
        bytes: u64,
        events: tokio::sync::mpsc::Sender<ConversionEvent>,
    ) -> bool {
        if self.input != FrameFormat::new(PixelFormat::Bgra, 1920, 1080)
            || self.conversions.is_some()
            || bytes < 3_110_400
            || self.encoded != 0
        {
            return false;
        }
        self.incremental = Some(Incremental {
            events,
            previous: None,
        });
        true
    }

    /// Overlap native dimension initialization with authorized acquisition.
    /// The original, unused encoder remains available if preparation fails.
    pub fn overlap_first_capture(&mut self, completed: Arc<std::sync::atomic::AtomicU64>) -> bool {
        if self.encoded != 0
            || self.early.is_some()
            || self.conversions.is_some()
            || (self.input.width, self.input.height) != (1920, 1080)
            || !matches!(
                self.input.pixel_format,
                PixelFormat::Rgb24 | PixelFormat::Bgra
            )
            || self.output.fps != 60
            || self.output.bitrate_kbps != 2000
        {
            return false;
        }
        self.early = EarlyRgb::start(self.input, self.output.clone(), completed).map(Box::new);
        self.parallel_start = true;
        self.early.is_some()
    }

    /// Use only for encoders reading the same authorized acquisition.
    pub fn share_i420(&mut self, cache: Arc<SharedI420>) {
        self.incremental = None;
        self.conversions = Some(cache);
    }

    /// Set the periodic keyframe interval in frames.
    ///
    /// `0` disables periodic keyframes; the first frame is still an IDR and
    /// [`ozma_media::Encoder::request_keyframe`] still works. This can be
    /// changed after construction because the cadence is tracked here rather
    /// than inside OpenH264.
    pub fn with_keyframe_interval(mut self, frames: u32) -> Self {
        self.keyframe_interval = frames;
        self
    }

    /// The capability this backend can truthfully advertise.
    pub fn capability() -> EncodeCapability {
        EncodeCapability {
            codec: Codec::H264,
            backend: EncoderBackend::Software,
            hardware: false,
            max_width: MAX_WIDTH,
            max_height: MAX_HEIGHT,
            max_fps: MAX_FPS,
            hdr: false,
            profiles: vec!["baseline".to_owned(), "constrained baseline".to_owned()],
        }
    }

    /// True when the encoder forwards H.264 instead of compressing raw frames.
    pub fn is_passthrough(&self) -> bool {
        matches!(self.mode, Some(Mode::Passthrough))
    }

    /// Number of frames encoded so far.
    pub fn encoded_count(&self) -> u64 {
        self.encoded
    }

    /// The exact number of frames between periodic keyframes, or `0` when the
    /// cadence is disabled.
    pub fn keyframe_interval(&self) -> u32 {
        self.keyframe_interval
    }

    fn closed(&self) -> MediaError {
        MediaError::encode(self.id.as_str(), "encoder is closed")
    }
}

impl Drop for H264SoftwareEncoder {
    fn drop(&mut self) {
        // OpenH264 has no delayed frames in this configuration, so stopping is
        // just releasing the encoder. Dropping `Mode::Software` runs the C
        // cleanup in `openh264`; taking the option keeps this explicit.
        self.mode = None;
    }
}

#[async_trait]
impl ozma_media::Encoder for H264SoftwareEncoder {
    fn id(&self) -> &str {
        &self.id
    }

    fn input_format(&self) -> FrameFormat {
        self.input
    }

    fn output_format(&self) -> MediaFormat {
        self.output.clone()
    }

    async fn encode(&mut self, frame: Frame) -> Result<EncodedFrame, MediaError> {
        if !frame.format().feeds(&self.input) {
            return Err(MediaError::FormatMismatch {
                expected: self.input.to_string(),
                actual: frame.format().to_string(),
            });
        }

        let pts = frame.pts_micros();
        let sequence = frame.sequence();
        if self.last_pts.is_some_and(|last| pts < last) {
            return Err(encode_failed(
                format!(
                    "Encoder `{}` received PTS {pts} after {last}; timestamps must not go backwards.",
                    self.id,
                    last = self.last_pts.unwrap_or_default()
                ),
                "non-monotonic PTS".to_owned(),
            ));
        }
        if self.last_sequence.is_some_and(|last| sequence < last) {
            return Err(encode_failed(
                format!(
                    "Encoder `{}` received sequence {sequence} after {last}; sequence numbers must not go backwards.",
                    self.id,
                    last = self.last_sequence.unwrap_or_default()
                ),
                "non-monotonic sequence".to_owned(),
            ));
        }

        if self.mode.is_none() {
            return Err(self.closed());
        }
        let mode = self.mode.as_mut().expect("mode checked above");
        let encoded = match mode {
            Mode::Passthrough => {
                let types = annex_b_nal_types(frame.data());
                if types.is_empty() {
                    return Err(encode_failed(
                        format!(
                            "H.264 pass-through input for `{}` is not an Annex-B access unit.",
                            self.input
                        ),
                        "h264".to_owned(),
                    ));
                }
                // The IDR scan is the source of truth: some capture drivers
                // fail to set their KEYFRAME buffer flag.
                let keyframe = types.contains(&5);
                EncodedFrame::new(
                    self.output.clone(),
                    pts,
                    sequence,
                    keyframe,
                    frame.into_data(),
                )?
            }
            Mode::Software(encoder) => {
                let timing = (sequence == 0).then(std::time::Instant::now);
                let periodic = self.keyframe_interval > 0
                    && self.frames_since_keyframe.saturating_add(1)
                        >= u64::from(self.keyframe_interval);
                let force = self.force_keyframe || periodic;
                let parallel = self.parallel_start
                    && self.encoded == 0
                    && self.conversions.is_none()
                    && matches!(
                        frame.format().pixel_format,
                        PixelFormat::Rgb24 | PixelFormat::Bgra
                    )
                    && frame.format() == self.input
                    && self.coded_width <= MAX_WIDTH as usize
                    && self.coded_height <= MAX_HEIGHT as usize;
                let conversion_start = self.incremental.as_ref().map(|_| std::time::Instant::now());
                let early = self
                    .early
                    .take()
                    .filter(|_| parallel)
                    .and_then(|job| job.finish(&frame, encoder));
                let prepared = if early.is_some() {
                    early
                } else if parallel {
                    first_rgb(encoder, &frame, force)?
                } else {
                    None
                };
                let mut changed = self.coded_width * self.coded_height;
                let patch = self
                    .incremental
                    .as_mut()
                    .and_then(|state| state.patch(&frame));
                let (i420, first) = if let Some((planes, output)) = prepared {
                    (Arc::new(planes), Some(output))
                } else if let Some((planes, pixels)) = patch {
                    changed = pixels;
                    (planes, None)
                } else {
                    let planes = match &self.conversions {
                        Some(cache) => cache.get(&frame),
                        None => convert_to_i420(frame.format(), frame.data()).map(Arc::new),
                    }
                    .map_err(|message| {
                        encode_failed(
                            format!(
                                "Encoder `{}` rejected a {} frame: {message}",
                                self.id, self.input
                            ),
                            self.input.pixel_format.as_str().to_owned(),
                        )
                    })?;
                    (planes, None)
                };
                if i420.width != self.coded_width || i420.height != self.coded_height {
                    return Err(encode_failed(
                        format!(
                            "Encoder `{}` converted a frame to {}x{} but was configured for {}x{}.",
                            self.id, i420.width, i420.height, self.coded_width, self.coded_height
                        ),
                        self.input.to_string(),
                    ));
                }

                let converted = timing
                    .filter(|_| first.is_none())
                    .map(|start| start.elapsed());
                if let (Some(state), Some(start)) = (&mut self.incremental, conversion_start) {
                    state.previous = frame
                        .damage()
                        .map(|d| (d.history.clone(), sequence, i420.clone()));
                    let mode = if changed == 0 {
                        "reuse"
                    } else if changed == self.coded_width * self.coded_height {
                        "full"
                    } else {
                        "patch"
                    };
                    let _ = state.events.try_send((
                        sequence,
                        mode,
                        changed as u64,
                        start.elapsed().as_micros() as u64,
                    ));
                }
                let (w, h) = (i420.width, i420.height);
                let (y, uv) = i420.data.split_at(w * h);
                let (u, v) = uv.split_at(w * h / 4);
                let yuv = YUVSlices::new((y, u, v), (w, h), (w, w / 2, w / 2));
                if force && first.is_none() {
                    encoder.force_intra_frame();
                }
                self.force_keyframe = false;

                let (mut data, mut frame_type) = if let Some(output) = first {
                    output
                } else {
                    let bitstream = encoder.encode(&yuv).map_err(|error| {
                        encode_failed(
                            format!("OpenH264 failed to encode a frame: {error}"),
                            "openh264".to_owned(),
                        )
                    })?;
                    (bitstream.to_vec(), bitstream.frame_type())
                };

                if data.is_empty() || frame_type == FrameType::Skip {
                    // Rate control may decide to skip a frame. The trait
                    // contract is one access unit per input, so ask for an IDR
                    // and encode the same frame again rather than returning an
                    // empty payload, which `EncodedFrame` forbids anyway.
                    encoder.force_intra_frame();
                    (data, frame_type) = {
                        let bitstream = encoder.encode(&yuv).map_err(|error| {
                            encode_failed(
                                format!("OpenH264 failed to encode a forced keyframe: {error}"),
                                "openh264".to_owned(),
                            )
                        })?;
                        (bitstream.to_vec(), bitstream.frame_type())
                    };
                }

                if let (Some(start), Some(convert)) = (timing, converted) {
                    tracing::debug!(target: "ozma_video::startup", convert_us = convert.as_micros() as u64, encode_us = start.elapsed().saturating_sub(convert).as_micros() as u64, "first software encode");
                }
                if data.is_empty() {
                    return Err(encode_failed(
                        format!("Encoder `{}` produced an empty access unit.", self.id),
                        "openh264".to_owned(),
                    ));
                }
                if frame_type == FrameType::Invalid {
                    return Err(encode_failed(
                        format!(
                            "Encoder `{}` reported an invalid frame type for a non-empty access unit.",
                            self.id
                        ),
                        "openh264".to_owned(),
                    ));
                }

                let types = annex_b_nal_types(&data);
                if types.is_empty() {
                    return Err(encode_failed(
                        format!(
                            "Encoder `{}` produced output without an Annex-B start code.",
                            self.id
                        ),
                        "openh264".to_owned(),
                    ));
                }
                let keyframe = types.contains(&5);
                EncodedFrame::new(
                    self.output.clone(),
                    pts,
                    sequence,
                    keyframe,
                    Bytes::from(data),
                )?
            }
        };

        self.encoded = self.encoded.saturating_add(1);
        if encoded.is_keyframe() {
            self.frames_since_keyframe = 0;
        } else {
            self.frames_since_keyframe = self.frames_since_keyframe.saturating_add(1);
        }
        self.last_pts = Some(pts);
        self.last_sequence = Some(sequence);
        Ok(encoded)
    }

    async fn request_keyframe(&mut self) -> Result<(), MediaError> {
        if self.mode.is_none() {
            return Err(self.closed());
        }
        match self.mode.as_ref() {
            Some(Mode::Software(_)) => {
                self.force_keyframe = true;
                Ok(())
            }
            Some(Mode::Passthrough) => Err(encode_failed(
                "H.264 pass-through cannot synthesize a keyframe; only the capture device can produce one.",
                "h264".to_owned(),
            )),
            None => unreachable!("mode checked above"),
        }
    }

    async fn flush(&mut self) -> Result<Vec<EncodedFrame>, MediaError> {
        if self.mode.is_none() {
            return Err(self.closed());
        }
        // This encoder is synchronous and emits exactly one access unit per
        // input frame, so there is nothing buffered to drain.
        Ok(Vec::new())
    }
}

fn dimension_error(input: FrameFormat) -> ApiError {
    ApiError::invalid(format!(
        "The encoder input dimensions {}x{} cannot be represented on this platform.",
        input.width, input.height
    ))
}

pub(crate) fn encode_failed(message: impl Into<String>, details: impl Into<String>) -> MediaError {
    let message = message.into();
    MediaError::Api(
        ApiError::new(ENCODE_FAILED, message)
            .with_details(details.into())
            .with_remediation(
                "Check the capture format and frame payload; the encoder rejected this frame.",
            ),
    )
}

/// Even dimensions an H.264 encoder can encode for `input`.
///
/// Shared with the VAAPI backend so both backends crop and reject the same
/// layouts instead of drifting apart.
pub(crate) fn coded_dimensions(input: FrameFormat) -> Result<(usize, usize), ApiError> {
    let width = usize::try_from(input.width).map_err(|_| dimension_error(input))?;
    let height = usize::try_from(input.height).map_err(|_| dimension_error(input))?;

    let (width, height) = match input.pixel_format {
        // Subsampled layouts address chroma using the full frame geometry, so
        // cropping an odd row or column would make the layout invalid.
        PixelFormat::Nv12 | PixelFormat::Yuyv => {
            if width % 2 != 0 || height % 2 != 0 {
                return Err(ApiError::new(
                    codes::ENCODER_UNAVAILABLE,
                    format!(
                        "The software H.264 encoder needs even dimensions for {} input, got {}x{}.",
                        input.pixel_format, input.width, input.height
                    ),
                )
                .with_details(input.to_string())
                .with_remediation(
                    "Negotiate an even capture mode such as 1280x720 or 1920x1080.",
                ));
            }
            (width, height)
        }
        _ => (width & !1, height & !1),
    };

    if width < 2 || height < 2 {
        return Err(ApiError::new(
            codes::ENCODER_UNAVAILABLE,
            format!(
                "The software H.264 encoder cannot encode a {}x{} frame.",
                input.width, input.height
            ),
        )
        .with_details(input.to_string())
        .with_remediation("Capture at least 2x2 pixels."));
    }

    Ok((width, height))
}

/// Source sequence, conversion mode, number of luma pixels covered, microseconds.
pub type ConversionEvent = (u64, &'static str, u64, u64);

struct Incremental {
    events: tokio::sync::mpsc::Sender<ConversionEvent>,
    previous: Option<(ozma_media::CaptureHistory, u64, Arc<I420Frame>)>,
}

impl Incremental {
    fn patch(&mut self, frame: &Frame) -> Option<(Arc<I420Frame>, usize)> {
        let (history, seq, mut planes) = self.previous.take()?;
        let damage = frame.damage()?;
        let (w, h) = (planes.width, planes.height);
        if history != damage.history
            || seq.checked_add(1) != Some(frame.sequence())
            || frame.format() != FrameFormat::new(PixelFormat::Bgra, w as u32, h as u32)
            || frame.len() != w * h * 4
        {
            return None;
        }
        let output = Arc::get_mut(&mut planes)?;
        let matrix = ColorMatrix::for_frame(w, h);
        let data = frame.data();
        let mut regions = Vec::with_capacity(3);
        for &[x, y, r, b] in damage.regions.iter().flatten() {
            if x >= r || y >= b || r as usize > w || b as usize > h {
                return None;
            }
            let mut rect = [
                x as usize & !1,
                y as usize & !1,
                (r as usize + 1) & !1,
                (b as usize + 1) & !1,
            ];
            // Merge intersecting chroma cells, including old and new cursor
            // bounds. A union may conservatively cover extra source pixels.
            while let Some(i) = regions.iter().position(|p: &[usize; 4]| {
                p[0] < rect[2] && rect[0] < p[2] && p[1] < rect[3] && rect[1] < p[3]
            }) {
                let p = regions.swap_remove(i);
                rect = [
                    rect[0].min(p[0]),
                    rect[1].min(p[1]),
                    rect[2].max(p[2]),
                    rect[3].max(p[3]),
                ];
            }
            regions.push(rect);
        }
        let mut changed = 0;
        for [x, y, r, b] in regions {
            changed += (r - x) * (b - y);
            for top in (y..b).step_by(2) {
                let start = (top * w + x) * 4;
                let end = (top * w + r) * 4;
                let repeats = top >= y + 2
                    && (0..2).all(|dy| {
                        let a = start + dy * w * 4;
                        let z = end + dy * w * 4;
                        data[a..z] == data[a - w * 8..z - w * 8]
                    });
                if repeats {
                    for row in [top, top + 1] {
                        let pos = row * w + x;
                        output
                            .data
                            .copy_within(pos - 2 * w..pos - 2 * w + r - x, pos);
                    }
                    for pos in [output.u_index(x, top), output.v_index(x, top)] {
                        output
                            .data
                            .copy_within(pos - w / 2..pos - w / 2 + (r - x) / 2, pos);
                    }
                    continue;
                }
                for left in (x..r).step_by(2) {
                    let (mut u, mut v) = (0u32, 0u32);
                    for row in [top, top + 1] {
                        for col in [left, left + 1] {
                            let p = (row * w + col) * 4;
                            let (l, a, b) = yuv_from_rgb(data[p + 2], data[p + 1], data[p], matrix);
                            output.set_luma(col, row, l);
                            u += u32::from(a);
                            v += u32::from(b);
                        }
                    }
                    output.set_chroma(left, top, ((u + 2) / 4) as u8, ((v + 2) / 4) as u8);
                }
            }
        }
        Some((planes, changed))
    }
}

/// I420 planes with tightly packed rows.
#[derive(Debug)]
pub(crate) struct I420Frame {
    pub(crate) data: Vec<u8>,
    pub(crate) width: usize,
    pub(crate) height: usize,
}

impl I420Frame {
    fn new(width: usize, height: usize) -> Result<Self, String> {
        debug_assert!(width.is_multiple_of(2) && height.is_multiple_of(2));
        let data_len = checked_len(&[width, height, 3])?
            .checked_div(2)
            .ok_or_else(|| "I420 frame size is not divisible by two".to_owned())?;
        Ok(Self {
            data: vec![0u8; data_len],
            width,
            height,
        })
    }

    fn y_index(&self, x: usize, y: usize) -> usize {
        y * self.width + x
    }

    fn u_index(&self, x: usize, y: usize) -> usize {
        let chroma_width = self.width / 2;
        self.width * self.height + (y / 2) * chroma_width + x / 2
    }

    fn v_index(&self, x: usize, y: usize) -> usize {
        let chroma_width = self.width / 2;
        let chroma_height = self.height / 2;
        self.width * self.height + chroma_width * chroma_height + (y / 2) * chroma_width + x / 2
    }

    fn set_luma(&mut self, x: usize, y: usize, value: u8) {
        let index = self.y_index(x, y);
        self.data[index] = value;
    }

    fn set_chroma(&mut self, x: usize, y: usize, u: u8, v: u8) {
        let u_index = self.u_index(x, y);
        let v_index = self.v_index(x, y);
        self.data[u_index] = u;
        self.data[v_index] = v;
    }
}

/// Convert one captured payload to tightly packed I420.
///
/// Kept crate-private so the public contract stays the
/// [`ozma_media::Encoder`] trait, and shared with the VAAPI backend so both
/// backends accept exactly the same capture layouts. Unit tests exercise the
/// individual layouts directly.
pub(crate) fn convert_to_i420(format: FrameFormat, data: &[u8]) -> Result<I420Frame, String> {
    let width = usize::try_from(format.width).map_err(|_| "width is too large".to_owned())?;
    let height = usize::try_from(format.height).map_err(|_| "height is too large".to_owned())?;
    let matrix = ColorMatrix::for_frame(width, height);

    match format.pixel_format {
        PixelFormat::Rgb24 => {
            let (coded_width, coded_height) = even_crop(width, height);
            rgb24_to_i420(data, width, height, coded_width, coded_height, matrix)
        }
        PixelFormat::Bgra => {
            let (coded_width, coded_height) = even_crop(width, height);
            bgra_to_i420(data, width, height, coded_width, coded_height, matrix)
        }
        PixelFormat::Nv12 => nv12_to_i420(data, width, height),
        PixelFormat::Yuyv => yuyv_to_i420(data, width, height),
        PixelFormat::Mjpeg => {
            let (rgb, decoded_width) = decode_mjpeg(data, width, height)?;
            let (coded_width, coded_height) = even_crop(width, height);
            rgb24_to_i420(
                &rgb,
                decoded_width,
                height,
                coded_width,
                coded_height,
                matrix,
            )
        }
        other => Err(format!("unsupported pixel format `{other}`")),
    }
}

fn even_crop(width: usize, height: usize) -> (usize, usize) {
    (width & !1, height & !1)
}

fn checked_len(parts: &[usize]) -> Result<usize, String> {
    parts.iter().try_fold(1usize, |total, value| {
        total
            .checked_mul(*value)
            .ok_or_else(|| "frame size overflows usize".to_owned())
    })
}

fn require_len(data: &[u8], expected: usize, layout: &str) -> Result<(), String> {
    if data.len() < expected {
        return Err(format!(
            "{} payload is {} bytes but the format needs at least {expected}",
            layout,
            data.len()
        ));
    }
    Ok(())
}

// OpenH264 0.9 initializes for the dimensions before requesting plane slices.
// Every slice accessor waits for publication, even if that call order changes.
struct PendingRgb {
    bounded: bool,
    size: (usize, usize),
    planes: OnceLock<I420Frame>,
    ready: std::sync::mpsc::Receiver<I420Frame>,
    cancelled: std::cell::Cell<bool>,
}
impl PendingRgb {
    fn data(&self) -> &[u8] {
        &self
            .planes
            .get_or_init(|| {
                if !self.bounded {
                    self.ready.recv().expect("RGB worker terminated")
                } else {
                    self.ready
                        .recv_timeout(std::time::Duration::from_millis(250))
                        .unwrap_or_else(|_| {
                            // YUVSource cannot signal cancellation. Supply private scratch
                            // planes to finish the native call, then discard the context.
                            self.cancelled.set(true);
                            I420Frame::new(self.size.0, self.size.1)
                                .expect("bounded RGB dimensions")
                        })
                }
            })
            .data
    }
}

impl YUVSource for PendingRgb {
    fn dimensions(&self) -> (usize, usize) {
        self.size
    }
    fn strides(&self) -> (usize, usize, usize) {
        (self.size.0, self.size.0 / 2, self.size.0 / 2)
    }
    fn y(&self) -> &[u8] {
        &self.data()[..self.size.0 * self.size.1]
    }
    fn u(&self) -> &[u8] {
        let n = self.size.0 * self.size.1;
        &self.data()[n..n + n / 4]
    }
    fn v(&self) -> &[u8] {
        let n = self.size.0 * self.size.1;
        &self.data()[n + n / 4..]
    }
}

type FirstOutput = (I420Frame, (Vec<u8>, FrameType));

struct EarlyRgb {
    completed: Arc<std::sync::atomic::AtomicU64>,
    input: std::sync::mpsc::SyncSender<I420Frame>,
    result: std::sync::mpsc::Receiver<(Box<Encoder>, FirstOutput)>,
}

impl EarlyRgb {
    fn start(
        input: FrameFormat,
        format: MediaFormat,
        completed: Arc<std::sync::atomic::AtomicU64>,
    ) -> Option<Self> {
        static SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
        let permit = SLOT.try_acquire().ok()?;
        let (send, ready) = std::sync::mpsc::sync_channel(1);
        let (done, result) = std::sync::mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("avc-first".into())
            .spawn(move || {
                let _permit = permit;
                let Ok(mut fresh) = H264SoftwareEncoder::new(input, format) else {
                    return;
                };
                let Some(Mode::Software(mut encoder)) = fresh.mode.take() else {
                    return;
                };
                let pending = PendingRgb {
                    bounded: true,
                    size: (1920, 1080),
                    planes: OnceLock::new(),
                    ready,
                    cancelled: std::cell::Cell::new(false),
                };
                let Ok(stream) = encoder.encode(&pending) else {
                    return;
                };
                if pending.cancelled.get() {
                    return;
                }
                let output = (stream.to_vec(), stream.frame_type());
                let types = annex_b_nal_types(&output.0);
                if ![7, 8, 5].iter().all(|t| types.contains(t)) {
                    return;
                }
                if let Some(planes) = pending.planes.into_inner() {
                    let _ = done.send((encoder, (planes, output)));
                }
            })
            .ok()?;
        Some(Self {
            input: send,
            result,
            completed,
        })
    }

    fn finish(self, frame: &Frame, encoder: &mut Box<Encoder>) -> Option<FirstOutput> {
        let planes = convert_to_i420(frame.format(), frame.data()).ok()?;
        self.input.try_send(planes).ok()?;
        let (ready, output) = self
            .result
            .recv_timeout(std::time::Duration::from_millis(45))
            .ok()?;
        *encoder = ready;
        self.completed
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Some(output)
    }
}

fn first_rgb(
    encoder: &mut Encoder,
    frame: &Frame,
    force: bool,
) -> Result<Option<FirstOutput>, MediaError> {
    static SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let Ok(_permit) = SLOT.try_acquire() else {
        return Ok(None);
    };
    let format = frame.format();
    if format.pixel_format.nominal_len(format.width, format.height) != Some(frame.data().len()) {
        return Ok(None);
    }
    let size = even_crop(format.width as usize, format.height as usize);
    let (tx, ready) = std::sync::mpsc::sync_channel(1);
    let pending = PendingRgb {
        bounded: false,
        size,
        cancelled: std::cell::Cell::new(false),
        planes: OnceLock::new(),
        ready,
    };
    let started = std::time::Instant::now();
    let result = std::thread::scope(|scope| {
        let Ok(worker) = std::thread::Builder::new().spawn_scoped(scope, move || {
            let planes = convert_to_i420(format, frame.data()).expect("validated bounded RGB");
            let elapsed = started.elapsed();
            let _ = tx.send(planes);
            elapsed
        }) else {
            return Ok(None);
        };
        if force {
            encoder.force_intra_frame();
        }
        let stream = encoder
            .encode(&pending)
            .map_err(|e| encode_failed(format!("OpenH264 first encode: {e}"), "openh264"))?;
        let output = (stream.to_vec(), stream.frame_type());
        let elapsed = worker.join().expect("RGB worker");
        tracing::debug!(target:"ozma_video::startup",convert_us=elapsed.as_micros() as u64,encode_us=started.elapsed().saturating_sub(elapsed).as_micros() as u64,parallel_start=1u64);
        Ok::<_, MediaError>(Some(output))
    })?;
    Ok(result.map(|output| (pending.planes.into_inner().unwrap(), output)))
}

fn rgb24_to_i420(
    data: &[u8],
    stride: usize,
    source_height: usize,
    width: usize,
    height: usize,
    matrix: ColorMatrix,
) -> Result<I420Frame, String> {
    packed_rgb_to_i420::<false, true>(data, stride, source_height, width, height, matrix)
}

fn bgra_to_i420(
    data: &[u8],
    stride: usize,
    source_height: usize,
    width: usize,
    height: usize,
    matrix: ColorMatrix,
) -> Result<I420Frame, String> {
    packed_rgb_to_i420::<true, true>(data, stride, source_height, width, height, matrix)
}

fn packed_rgb_to_i420<const BGRA: bool, const REUSE: bool>(
    data: &[u8],
    stride: usize,
    source_height: usize,
    width: usize,
    height: usize,
    matrix: ColorMatrix,
) -> Result<I420Frame, String> {
    let (bytes, red, blue, layout) = if BGRA {
        (4, 2, 0, "BGRA")
    } else {
        (3, 0, 2, "RGB24")
    };
    let needed = checked_len(&[stride, source_height, bytes])?;
    require_len(data, needed, layout)?;
    let mut frame = I420Frame::new(width, height)?;
    let pixel = |x: usize, y: usize| {
        let i = (y * stride + x) * bytes;
        yuv_from_rgb(data[i + red], data[i + 1], data[i + blue], matrix)
    };

    // Desktop fills and window borders often repeat across adjacent rows.
    // Compare only within this picture, including both rows for 4:2:0.
    let row_bytes = stride * bytes;
    let repeats = |y: usize, rows: usize| {
        let pos = y * row_bytes;
        let len = rows * row_bytes;
        REUSE && width >= 128 && y >= rows && data[pos - len..pos] == data[pos..pos + len]
    };
    for y in 0..height {
        if repeats(y, 1) {
            frame
                .data
                .copy_within((y - 1) * width..y * width, y * width);
            continue;
        }
        for x in 0..width {
            let (luma, _, _) = pixel(x, y);
            frame.set_luma(x, y, luma);
        }
    }
    for y in (0..height).step_by(2) {
        if repeats(y, 2) {
            for pos in [frame.u_index(0, y), frame.v_index(0, y)] {
                frame.data.copy_within(pos - width / 2..pos, pos);
            }
            continue;
        }
        for x in (0..width).step_by(2) {
            let mut u_sum = 0u32;
            let mut v_sum = 0u32;
            for dy in 0..2 {
                for dx in 0..2 {
                    let (_, u, v) = pixel(x + dx, y + dy);
                    u_sum += u32::from(u);
                    v_sum += u32::from(v);
                }
            }
            frame.set_chroma(x, y, ((u_sum + 2) / 4) as u8, ((v_sum + 2) / 4) as u8);
        }
    }
    Ok(frame)
}

fn nv12_to_i420(data: &[u8], width: usize, height: usize) -> Result<I420Frame, String> {
    if !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return Err(format!(
            "NV12 requires even dimensions, got {width}x{height}"
        ));
    }
    let pixels = checked_len(&[width, height])?;
    let expected = pixels
        .checked_add(pixels / 2)
        .ok_or_else(|| "NV12 frame size overflows usize".to_owned())?;
    require_len(data, expected, "NV12")?;
    let mut frame = I420Frame::new(width, height)?;

    frame.data[..pixels].copy_from_slice(&data[..pixels]);
    let chroma = pixels / 4;
    for index in 0..chroma {
        let uv = pixels + index * 2;
        let u_index = pixels + index;
        let v_index = pixels + chroma + index;
        frame.data[u_index] = data[uv];
        frame.data[v_index] = data[uv + 1];
    }
    Ok(frame)
}

fn yuyv_to_i420(data: &[u8], width: usize, height: usize) -> Result<I420Frame, String> {
    if !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return Err(format!(
            "YUYV requires even dimensions, got {width}x{height}"
        ));
    }
    let needed = checked_len(&[width, height, 2])?;
    require_len(data, needed, "YUYV")?;
    let mut frame = I420Frame::new(width, height)?;

    for y in 0..height {
        for x in 0..width {
            let index = (y * width + x) * 2;
            frame.set_luma(x, y, data[index]);
        }
    }
    for y in (0..height).step_by(2) {
        for x in (0..width).step_by(2) {
            let top_u = (y * width + x) * 2 + 1;
            let bottom_u = ((y + 1) * width + x) * 2 + 1;
            let u = (u32::from(data[top_u]) + u32::from(data[bottom_u])).div_ceil(2);
            let v = (u32::from(data[top_u + 2]) + u32::from(data[bottom_u + 2])).div_ceil(2);
            frame.set_chroma(x, y, u as u8, v as u8);
        }
    }
    Ok(frame)
}

/// Limited-range RGB -> YUV for the selected BT.601 (SD) or BT.709 (HD)
/// matrix. The same matrix is signalled in the SPS VUI.
#[inline]
fn yuv_from_rgb(r: u8, g: u8, b: u8, matrix: ColorMatrix) -> (u8, u8, u8) {
    let r = i32::from(r);
    let g = i32::from(g);
    let b = i32::from(b);
    let (y, u, v) = match matrix {
        // BT.601 limited range (SD).
        ColorMatrix::Bt601 => (
            ((66 * r + 129 * g + 25 * b + 128) >> 8) + 16,
            ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128,
            ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128,
        ),
        // BT.709 limited range (HD).
        ColorMatrix::Bt709 => (
            ((47 * r + 157 * g + 16 * b + 128) >> 8) + 16,
            ((-26 * r - 87 * g + 112 * b + 128) >> 8) + 128,
            ((112 * r - 102 * g - 10 * b + 128) >> 8) + 128,
        ),
    };
    (clamp_u8(y), clamp_u8(u), clamp_u8(v))
}

#[inline]
fn clamp_u8(value: i32) -> u8 {
    value.clamp(0, 255) as u8
}

/// Decode a complete MJPEG frame and return tightly packed RGB24.
///
/// The decoded geometry must match the negotiated capture format; a mismatch
/// is a capture bug, not something to silently rescale in the encoder. The
/// returned width is the decoded width so callers can use it as the stride.
fn decode_mjpeg(data: &[u8], width: usize, height: usize) -> Result<(Vec<u8>, usize), String> {
    use jpeg_decoder::{Decoder, PixelFormat as JpegPixelFormat};

    let mut decoder = Decoder::new(std::io::Cursor::new(data));
    let pixel_limit = checked_len(&[width, height, 4])?.max(1 << 20);
    decoder.set_max_decoding_buffer_size(pixel_limit);
    let pixels = decoder
        .decode()
        .map_err(|error| format!("malformed MJPEG frame: {error}"))?;
    let info = decoder
        .info()
        .ok_or_else(|| "malformed MJPEG frame: no image information".to_owned())?;

    let decoded_width = usize::from(info.width);
    let decoded_height = usize::from(info.height);
    if decoded_width != width || decoded_height != height {
        return Err(format!(
            "decoded MJPEG image is {}x{} but capture negotiated {}x{}",
            decoded_width, decoded_height, width, height
        ));
    }

    match info.pixel_format {
        JpegPixelFormat::RGB24 => {
            require_len(&pixels, checked_len(&[width, height, 3])?, "decoded MJPEG")?;
            Ok((pixels, decoded_width))
        }
        JpegPixelFormat::L8 => {
            require_len(&pixels, checked_len(&[width, height])?, "decoded MJPEG")?;
            let mut rgb = Vec::with_capacity(checked_len(&[width, height, 3])?);
            for value in pixels {
                rgb.extend_from_slice(&[value, value, value]);
            }
            Ok((rgb, decoded_width))
        }
        other => Err(format!(
            "unsupported MJPEG pixel format {other:?}; only 8-bit RGB and grayscale are converted"
        )),
    }
}

/// NAL unit types found in an Annex-B buffer, in order.
///
/// This is a conservative start-code scan, like the capture path's IDR check:
/// it does not parse SPS/PPS payloads. Valid Annex-B streams escape emulation
/// patterns, so a `00 00 01` sequence is a start code.
pub fn annex_b_nal_types(data: &[u8]) -> Vec<u8> {
    let mut types = Vec::new();
    let mut index = 0;
    while index + 3 <= data.len() {
        let start_len = if data[index..].starts_with(&[0, 0, 0, 1]) {
            4
        } else if data[index..].starts_with(&[0, 0, 1]) {
            3
        } else {
            index += 1;
            continue;
        };
        let header = index + start_len;
        if header < data.len() {
            types.push(data[header] & 0x1f);
        }
        index = header;
    }
    types
}

/// Whether an Annex-B access unit contains an IDR picture (NAL type 5).
pub fn annex_b_is_keyframe(data: &[u8]) -> bool {
    annex_b_nal_types(data).contains(&5)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incremental_matches_full_at_edges_cursor_moves_and_resets() {
        use ozma_media::{CaptureHistory, FrameDamage};
        let format = FrameFormat::new(PixelFormat::Bgra, 128, 64);
        let mut rgb = vec![0u8; 128 * 64 * 4];
        let mut history = CaptureHistory::default();
        let (events, _) = tokio::sync::mpsc::channel(1);
        let mut state = Incremental {
            events,
            previous: None,
        };
        let mut last_cursor = None;
        for seq in (0..90u64).filter(|s| *s != 28) {
            if seq == 47 {
                history = CaptureHistory::default();
                rgb.fill(37);
            }
            let x = (seq * 13 % 128) as u32;
            let y = (seq * 17 % 64) as u32;
            let region = [x, y, (x + 19).min(128), (y + 13).min(64)];
            let cursor = [(127 - x), 63 - y, 128 - x, 64 - y];
            let paint = |data: &mut [u8], rect: [u32; 4], color: u8| {
                for row in rect[1]..rect[3] {
                    for col in rect[0]..rect[2] {
                        let pos = ((row * 128 + col) * 4) as usize;
                        data[pos..pos + 4].copy_from_slice(&[col as u8, color, 255 - color, 255]);
                    }
                }
            };
            paint(&mut rgb, region, seq as u8);
            let mut pixels = rgb.clone();
            paint(&mut pixels, cursor, 244);
            let expected = convert_to_i420(format, &pixels).unwrap();
            let frame = Frame::with_data(format, seq, seq, false, pixels)
                .unwrap()
                .with_damage(FrameDamage {
                    history: history.clone(),
                    regions: [Some(region), last_cursor, Some(cursor)],
                });
            let actual = state.patch(&frame);
            assert_eq!(actual.is_none(), matches!(seq, 0 | 29 | 47));
            let planes = if let Some((p, _)) = actual {
                assert_eq!(p.data, expected.data);
                p
            } else {
                Arc::new(expected)
            };
            state.previous = Some((history.clone(), seq, planes));
            last_cursor = Some(cursor);
        }
        let frame = Frame::with_data(format, 90, 90, false, rgb)
            .unwrap()
            .with_damage(FrameDamage {
                history,
                regions: [Some([2, 0, 129, 5]), None, None],
            });
        assert!(state.patch(&frame).is_none());
    }

    #[tokio::test]
    async fn incremental_bitstream_matches_full_with_a_skipped_input() {
        use ozma_media::{CaptureHistory, Encoder as _, FrameDamage};
        let format = FrameFormat::new(PixelFormat::Bgra, 1920, 1080);
        let make = || {
            H264SoftwareEncoder::new(format, MediaFormat::new(Codec::H264, 1920, 1080, 60, 2000))
                .unwrap()
        };
        let (mut reference, mut candidate) = (make(), make());
        let (events, mut rx) = tokio::sync::mpsc::channel(8);
        assert!(!candidate.enable_incremental(3_110_399, events.clone()));
        assert!(candidate.enable_incremental(3_110_400, events));
        let mut history = CaptureHistory::default();
        let mut pixels = vec![0; 1920 * 1080 * 4];
        for (seq, mode) in [
            (0, "full"),
            (1, "patch"),
            (2, "reuse"),
            (4, "full"),
            (5, "full"),
            (6, "patch"),
        ] {
            if seq == 5 {
                history = CaptureHistory::default();
                pixels.fill(45);
            }
            let rect = if seq == 2 {
                None
            } else {
                Some([3, 1, 100, 1079])
            };
            if rect.is_some() {
                for row in pixels.chunks_exact_mut(1920 * 4).skip(1).take(1078) {
                    row[12..400].fill(seq as u8 * 35);
                }
            }
            let input = Frame::with_data(format, seq * 16667, seq, false, pixels.clone())
                .unwrap()
                .with_damage(FrameDamage {
                    history: history.clone(),
                    regions: [rect, None, None],
                });
            let a = reference.encode(input.clone()).await.unwrap();
            let b = candidate.encode(input).await.unwrap();
            assert_eq!(a.data(), b.data());
            assert_eq!(rx.try_recv().unwrap().1, mode);
        }
    }

    #[tokio::test]
    async fn overlap_preserves_real_first_idr_and_prediction() {
        use ozma_media::Encoder as _;
        let rgb_format = FrameFormat::rgb24(1920, 1080);
        let make = |input, fps| {
            H264SoftwareEncoder::new(input, MediaFormat::new(Codec::H264, 1920, 1080, fps, 2000))
                .unwrap()
        };
        for input in [rgb_format, FrameFormat::new(PixelFormat::Bgra, 1920, 1080)] {
            let count = Arc::new(std::sync::atomic::AtomicU64::new(0));
            let mut baseline = make(rgb_format, 60);
            let mut candidate = make(input, 60);
            let mut parallel = make(input, 60);
            parallel.enable_parallel_start();
            assert!(!make(input, 30).overlap_first_capture(count.clone()));
            for seq in 17..20 {
                let mut row = vec![0; 1920 * 3];
                let x = seq as usize * 30;
                for pixel in row[x..x + 384].chunks_exact_mut(3) {
                    pixel.copy_from_slice(&[255, 91, 7]);
                }
                let reference =
                    Frame::with_data(rgb_format, seq * 16667, seq, false, row.repeat(1080))
                        .unwrap();
                let frame = if input == rgb_format {
                    reference.clone()
                } else {
                    let bgra: Vec<_> = row
                        .chunks_exact(3)
                        .enumerate()
                        .flat_map(|(i, p)| [p[2], p[1], p[0], i as u8])
                        .collect();
                    Frame::with_data(input, seq * 16667, seq, false, bgra.repeat(1080)).unwrap()
                };
                if seq == 17 {
                    assert!(candidate.overlap_first_capture(count.clone()));
                    assert!(!make(input, 60).overlap_first_capture(count.clone()));
                }
                if seq == 19 {
                    candidate.request_keyframe().await.unwrap();
                    parallel.request_keyframe().await.unwrap();
                    baseline.request_keyframe().await.unwrap();
                }
                let actual = candidate.encode(frame.clone()).await.unwrap();
                let concurrent = parallel.encode(frame).await.unwrap();
                let expected = baseline.encode(reference).await.unwrap();
                assert_eq!(concurrent.data(), expected.data());
                assert_eq!(actual.data(), expected.data());
                assert_eq!(actual.sequence(), seq);
                assert_eq!(actual.pts_micros(), seq * 16667);
                if seq != 18 {
                    assert!(actual.is_keyframe());
                }
            }
            assert_eq!(count.load(std::sync::atomic::Ordering::Relaxed), 1);
            assert_eq!(candidate.encoded_count(), 3);
        }
    }

    #[test]
    fn disconnected_first_capture_marks_scratch_planes_for_discard() {
        let (send, ready) = std::sync::mpsc::sync_channel(1);
        drop(send);
        let pending = PendingRgb {
            bounded: true,
            size: (16, 16),
            planes: OnceLock::new(),
            ready,
            cancelled: std::cell::Cell::new(false),
        };
        assert_eq!(pending.y().len(), 256);
        assert!(pending.cancelled.get());
    }

    #[test]
    fn repeated_rgb_rows_preserve_independent_chroma_pairs() {
        for (stride, h) in [(128, 12), (129, 13), (1920, 12)] {
            let w = stride & !1;
            let rows = [1, 2, 1, 2, 2, 2, 2, 3, 2, 3, 4, 4, 4];
            let rgb: Vec<u8> = rows[..h]
                .iter()
                .flat_map(|&n| {
                    (0..stride).flat_map(move |x| [x as u8, (n * 51) as u8, (x * n) as u8])
                })
                .collect();
            let bgra: Vec<u8> = rgb
                .as_chunks::<3>()
                .0
                .iter()
                .enumerate()
                .flat_map(|(i, p)| [p[2], p[1], p[0], (i % stride) as u8])
                .collect();
            let mut changed_alpha = bgra.clone();
            for (i, pixel) in changed_alpha.chunks_exact_mut(4).enumerate() {
                pixel[3] ^= (i / stride) as u8;
            }
            for matrix in [ColorMatrix::Bt601, ColorMatrix::Bt709] {
                let expected =
                    packed_rgb_to_i420::<false, false>(&rgb, stride, h, w, h & !1, matrix).unwrap();
                let actual = rgb24_to_i420(&rgb, stride, h, w, h & !1, matrix).unwrap();
                assert_eq!(actual.data, expected.data);
                for data in [&bgra, &changed_alpha] {
                    let actual = bgra_to_i420(data, stride, h, w, h & !1, matrix).unwrap();
                    assert_eq!(actual.data, expected.data);
                }
            }
        }
    }

    #[test]
    #[ignore = "release-mode synthetic 1080p conversion comparison"]
    fn desktop_row_cost() {
        let (w, h) = (1920, 1080);
        let mut data = vec![0u8; w * h * 3];
        let mut seed = 17u32;
        for v in &mut data {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            *v = (seed >> 24) as u8;
        }
        let matrix = ColorMatrix::for_frame(w, h);
        for pattern in ["noise", "bands", "solid"] {
            if pattern == "bands" {
                for y in 0..h {
                    let start = y * w * 3;
                    if y % 16 != 0 {
                        data.copy_within(start - w * 3..start, start);
                    }
                }
            } else if pattern == "solid" {
                data.fill(233);
            }
            let mut samples = [Vec::new(), Vec::new()];
            for i in 0..100 {
                let mut results = Vec::new();
                for k in [i % 2, 1 - i % 2] {
                    let now = std::time::Instant::now();
                    let frame = if k == 0 {
                        packed_rgb_to_i420::<false, false>(&data, w, h, w, h, matrix)
                    } else {
                        rgb24_to_i420(&data, w, h, w, h, matrix)
                    }
                    .unwrap();
                    samples[k].push(now.elapsed().as_micros());
                    results.push(frame.data);
                }
                assert_eq!(results[0], results[1]);
            }
            println!("{pattern} {}", serde_json::to_string(&samples).unwrap());
        }
    }

    #[test]
    fn i420_frame_rejects_size_overflow() {
        let error = I420Frame::new(usize::MAX - 1, 2).unwrap_err();
        assert!(error.contains("frame size overflows"));
    }

    #[test]
    fn nv12_frame_rejects_total_size_overflow() {
        let width = usize::try_from(u32::MAX - 1).unwrap();
        let error = nv12_to_i420(&[], width, width).unwrap_err();
        assert!(error.contains("frame size overflows"));
    }

    fn i420_pixel(frame: &I420Frame, x: usize, y: usize) -> (u8, u8, u8) {
        (
            frame.data[frame.y_index(x, y)],
            frame.data[frame.u_index(x, y)],
            frame.data[frame.v_index(x, y)],
        )
    }

    #[test]
    fn shared_conversion_coalesces_only_identical_input_and_evicts() {
        let counts = Arc::new(ConversionCounts::default());
        let cache = SharedI420::new(counts.clone());
        let make = |value| {
            Frame::with_data(
                FrameFormat::rgb24(64, 48),
                0,
                0,
                false,
                vec![value; 64 * 48 * 3],
            )
            .unwrap()
        };
        let white = make(255);
        std::thread::scope(|scope| {
            let jobs: Vec<_> = (0..8)
                .map(|_| scope.spawn(|| cache.get(&white).unwrap()))
                .collect();
            for job in jobs {
                assert_eq!(job.join().unwrap().data[0], 235);
            }
        });
        assert_eq!(counts.snapshot(), (1, 7));
        assert_eq!(cache.get(&make(0)).unwrap().data[0], 16);
        cache.get(&make(120)).unwrap();
        cache.get(&white).unwrap();
        assert_eq!(counts.snapshot(), (4, 7));
    }

    #[test]
    fn packed_matches_scalar_on_odd_and_even_sources() {
        for matrix in [ColorMatrix::Bt601, ColorMatrix::Bt709] {
            for (w, h) in [(2, 2), (19, 15), (128, 72)] {
                let rgb: Vec<u8> = (0..w * h * 3)
                    .map(|i| ((i * 73 + i / 13) % 256) as u8)
                    .collect();
                let bgra: Vec<_> = rgb
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .flat_map(|&[r, g, b]| [b, g, r, r])
                    .collect();
                let (cw, ch) = (w & !1, h & !1);
                let mut reference = I420Frame::new(cw, ch).unwrap();
                for y in (0..ch).step_by(2) {
                    for x in (0..cw).step_by(2) {
                        let (mut u, mut v) = (2u32, 2u32);
                        for (i, j) in [(x, y), (x + 1, y), (x, y + 1), (x + 1, y + 1)] {
                            let [r, g, b] = rgb.as_chunks::<3>().0[j * w + i];
                            let (l, a, b) = yuv_from_rgb(r, g, b, matrix);
                            reference.set_luma(i, j, l);
                            u += u32::from(a);
                            v += u32::from(b);
                        }
                        reference.set_chroma(x, y, (u / 4) as u8, (v / 4) as u8);
                    }
                }
                assert_eq!(
                    rgb24_to_i420(&rgb, w, h, cw, ch, matrix).unwrap().data,
                    reference.data
                );
                assert_eq!(
                    bgra_to_i420(&bgra, w, h, cw, ch, matrix).unwrap().data,
                    reference.data
                );
            }
        }
    }

    #[test]
    fn rgb_white_is_limited_range() {
        let frame = rgb24_to_i420(
            &[255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
            2,
            2,
            2,
            2,
            ColorMatrix::Bt601,
        )
        .unwrap();
        let (y, u, v) = i420_pixel(&frame, 0, 0);
        assert_eq!((y, u, v), (235, 128, 128));
    }

    #[test]
    fn rgb_black_is_limited_range() {
        let frame = rgb24_to_i420(
            &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            2,
            2,
            2,
            2,
            ColorMatrix::Bt601,
        )
        .unwrap();
        assert_eq!(i420_pixel(&frame, 1, 1), (16, 128, 128));
    }

    #[test]
    fn bgra_red_is_converted() {
        // B=0, G=0, R=255, A=255 for each pixel.
        let pixel = [0u8, 0, 255, 255];
        let frame = bgra_to_i420(
            &[pixel, pixel, pixel, pixel].concat(),
            2,
            2,
            2,
            2,
            ColorMatrix::Bt601,
        )
        .unwrap();
        let (y, u, v) = i420_pixel(&frame, 0, 0);
        assert!((80..=84).contains(&y), "Y was {y}");
        assert!((88..=92).contains(&u), "U was {u}");
        assert!(v >= 238, "V was {v}");
    }

    #[test]
    fn hd_uses_bt709_and_sd_uses_bt601() {
        assert_eq!(ColorMatrix::for_frame(1920, 1080), ColorMatrix::Bt709);
        assert_eq!(ColorMatrix::for_frame(1280, 720), ColorMatrix::Bt709);
        assert_eq!(ColorMatrix::for_frame(640, 480), ColorMatrix::Bt601);
        assert_eq!(ColorMatrix::for_frame(320, 240), ColorMatrix::Bt601);
    }

    #[test]
    fn bt709_red_is_converted_with_hd_coefficients() {
        let (y, u, v) = yuv_from_rgb(255, 0, 0, ColorMatrix::Bt709);
        assert_eq!((y, u, v), (63, 102, 240));
    }

    #[test]
    fn nv12_planes_are_deinterleaved() {
        // 2x2 NV12: Y = 10,20 / 30,40; UV = (100, 200).
        let data = [10, 20, 30, 40, 100, 200];
        let frame = nv12_to_i420(&data, 2, 2).unwrap();
        assert_eq!(&frame.data[..4], &[10, 20, 30, 40]);
        assert_eq!(frame.data[4], 100);
        assert_eq!(frame.data[5], 200);
    }

    #[test]
    fn yuyv_pairs_are_averaged_vertically() {
        // Each row: Y0 U Y1 V.
        let data = [10, 100, 20, 200, 30, 110, 40, 210];
        let frame = yuyv_to_i420(&data, 2, 2).unwrap();
        assert_eq!(&frame.data[..4], &[10, 20, 30, 40]);
        assert_eq!(frame.data[4], 105);
        assert_eq!(frame.data[5], 205);
    }

    #[test]
    fn conversion_rejects_truncated_payloads() {
        let format = FrameFormat::new(PixelFormat::Nv12, 16, 16);
        let error = convert_to_i420(format, &[0; 10]).unwrap_err();
        assert!(error.contains("at least"), "{error}");
    }

    #[test]
    fn odd_rgb_dimensions_are_cropped_to_even() {
        let (width, height) = even_crop(65, 33);
        assert_eq!((width, height), (64, 32));
    }

    #[test]
    fn nal_scan_finds_sps_pps_and_idr() {
        let data = [
            0, 0, 0, 1, 0x67, 1, 2, // SPS
            0, 0, 1, 0x68, 3, // PPS
            0, 0, 1, 0x65, 4, // IDR
        ];
        assert_eq!(annex_b_nal_types(&data), vec![7, 8, 5]);
        assert!(annex_b_is_keyframe(&data));
        assert!(!annex_b_is_keyframe(&[0, 0, 1, 0x41, 0x00]));
    }

    #[test]
    fn nal_scan_ignores_data_without_start_codes() {
        assert!(annex_b_nal_types(b"not h264").is_empty());
    }
}
