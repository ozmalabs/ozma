// SPDX-License-Identifier: AGPL-3.0-only
//! Browser camera uplink: `getUserMedia` → WebCodecs H.264 → fragmented
//! datagrams on [`ChannelKind::Camera`].
//!
//! The node accepts Annex-B H.264 access units using the same
//! [`VideoFragmentHeader`] as the downstream video channels
//! (`ozma-node/src/client_capture.rs`). Frames are driven by a 30 Hz timer over
//! a hidden `<video>` element because `web-sys` 0.3.95 does not expose
//! `requestVideoFrameCallback`. `VideoEncoder.encode_queue_size()` bounds the
//! work: above two queued frames the capture drops the newest frame and counts
//! `cameraDropped` instead of growing memory.
//!
//! If no H.264 configuration is supported, or the encoder produces
//! length-prefixed (AVCC) output instead of Annex B, the pipeline reports a
//! typed `capture.unsupported` error rather than sending bytes the node cannot
//! decode.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use crate::transport::Sender as BrowserSender;
use bytes::Bytes;
use ozma_protocol::media::{VideoFragmentHeader, VIDEO_FRAGMENT_HEADER_LEN};
use ozma_protocol::ApiError;
use ozma_transport::ChannelId;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::{spawn_local, JsFuture};
use web_sys::{
    ConstrainDoubleRange, ConstrainLongRange, Document, HardwareAcceleration, HtmlVideoElement,
    LatencyMode, MediaStream, MediaStreamConstraints, MediaStreamTrack, MediaTrackConstraints,
    VideoEncoder, VideoEncoderConfig, VideoEncoderEncodeOptions, VideoEncoderInit, VideoFrame,
    VideoFrameInit,
};

use crate::capture::CaptureInfo;
use crate::error;
use crate::stats::Stats;

/// Maximum fragment payload. The node's channel `max_payload` is 1200 bytes and
/// the transport adds the channel byte plus this header, so 1100 leaves room
/// even on a small negotiated datagram.
const MAX_FRAGMENT: usize = 1100;
const MAX_PENDING_FRAMES: usize = 2;
// Match the native capture hub's maximum before copying a browser-owned chunk.
const MAX_ENCODED_FRAME_BYTES: usize = 2 * 1024 * 1024;

/// Capture cadence. The camera track is requested at 30 fps.
const FRAME_INTERVAL_MS: i32 = 33;
const FRAME_INTERVAL_MICROS: f64 = 33_333.0;

/// H.264 profiles to probe, in preference order.
const H264_CANDIDATES: [&str; 3] = ["avc1.42E01E", "avc1.4D401F", "avc1.640028"];

const REQUESTED_WIDTH: u32 = 1280;
const REQUESTED_HEIGHT: u32 = 720;
const BITRATE: u32 = 2_500_000;

#[wasm_bindgen::prelude::wasm_bindgen(module = "/src/camera_worker.js")]
extern "C" {
    type CameraWorker;

    type CameraCadence;

    #[wasm_bindgen(js_name = cameraCadence)]
    fn camera_cadence() -> CameraCadence;

    #[wasm_bindgen(method)]
    fn defer(this: &CameraCadence, backlog: u32, blocked: bool, key: bool) -> bool;

    #[wasm_bindgen(method, js_name = delayLevel)]
    fn delay_level(this: &CameraWorker) -> u32;

    #[wasm_bindgen(catch, js_name = startCameraWorker)]
    async fn start_worker(
        config: &VideoEncoderConfig,
        init: &VideoEncoderInit,
    ) -> Result<Option<CameraWorker>, JsValue>;

    #[wasm_bindgen(method)]
    fn full(this: &CameraWorker) -> bool;

    #[wasm_bindgen(method, catch)]
    fn submit(this: &CameraWorker, frame: &VideoFrame, key: bool) -> Result<(), JsValue>;

    #[wasm_bindgen(method, catch)]
    async fn reconfigure(this: &CameraWorker, config: &VideoEncoderConfig) -> Result<(), JsValue>;

    #[wasm_bindgen(method)]
    fn stop(this: &CameraWorker);
}

enum CameraEncoder {
    Local(VideoEncoder),
    Worker(CameraWorker),
}

impl CameraEncoder {
    fn backlog(&self) -> (bool, u32) {
        match self {
            Self::Local(encoder) => {
                let queued = encoder.encode_queue_size();
                (queued > 2, queued.min(2))
            }
            Self::Worker(worker) => (worker.full(), worker.delay_level()),
        }
    }

    fn submit(&self, frame: &VideoFrame, key: bool) -> Result<(), JsValue> {
        match self {
            Self::Worker(worker) => worker.submit(frame, key),
            Self::Local(encoder) if key => {
                let options = VideoEncoderEncodeOptions::new();
                options.set_key_frame(true);
                encoder.encode_with_options(frame, &options)
            }
            Self::Local(encoder) => encoder.encode(frame),
        }
    }
}

/// A running browser camera encoder.
pub struct CameraPipeline {
    stream: MediaStream,
    video: HtmlVideoElement,
    core: Rc<CameraLoop>,
    created_element: bool,
    // The encoder owns these JS functions; the closures must outlive it.
    _output: Closure<dyn FnMut(web_sys::EncodedVideoChunk)>,
    _error: Closure<dyn FnMut(JsValue)>,
}

impl CameraPipeline {
    /// Request the camera, probe H.264, and start pulling frames into the
    /// encoder. Must be called from a user gesture because it calls
    /// `getUserMedia`.
    pub async fn start(
        sender: BrowserSender,
        control: ChannelId,
        stats: Rc<Stats>,
        capture: Rc<CaptureInfo>,
        compact: bool,
    ) -> Result<Self, JsValue> {
        match Self::start_inner(&sender, control, &stats, &capture, compact).await {
            Ok(pipeline) => Ok(pipeline),
            Err(api) => {
                capture.set_video(false);
                capture.set_error(api.clone());
                capture.send_state(&sender, control);
                Err(error::from_api_error(&api))
            }
        }
    }

    async fn start_inner(
        sender: &BrowserSender,
        control: ChannelId,
        stats: &Rc<Stats>,
        capture: &Rc<CaptureInfo>,
        compact: bool,
    ) -> Result<Self, ApiError> {
        let window = web_sys::window().ok_or_else(|| {
            ApiError::new(
                error::CAPTURE_FAILED,
                "The camera pipeline needs a browser window.",
            )
        })?;
        let document = window.document().ok_or_else(|| {
            ApiError::new(
                error::CAPTURE_FAILED,
                "The camera pipeline needs a document.",
            )
        })?;

        let media = window.navigator().media_devices().map_err(|value| {
            error::api_from_js(&value, error::CAPTURE_FAILED, "opening media devices")
        })?;

        let constraints = MediaStreamConstraints::new();
        let video_constraints = MediaTrackConstraints::new();
        let width = ConstrainLongRange::new();
        width.set_ideal(if compact { 640 } else { REQUESTED_WIDTH as i32 });
        if compact {
            width.set_max(640);
        }
        video_constraints.set_width_constrain_long_range(&width);
        let height = ConstrainLongRange::new();
        height.set_ideal(if compact {
            360
        } else {
            REQUESTED_HEIGHT as i32
        });
        if compact {
            height.set_max(360);
        }
        video_constraints.set_height_constrain_long_range(&height);
        let frame_rate = ConstrainDoubleRange::new();
        frame_rate.set_ideal(30.0);
        video_constraints.set_frame_rate_constrain_double_range(&frame_rate);
        constraints.set_video_media_track_constraints(&video_constraints);
        constraints.set_audio_bool(false);

        let promise = media
            .get_user_media_with_constraints(&constraints)
            .map_err(|value| {
                error::api_from_js(&value, error::CAPTURE_FAILED, "requesting the camera")
            })?;
        let value = JsFuture::from(promise).await.map_err(|value| {
            error::api_from_js(&value, error::CAPTURE_FAILED, "requesting the camera")
        })?;
        let stream: MediaStream = value.dyn_into().map_err(|_| {
            ApiError::new(
                error::CAPTURE_FAILED,
                "getUserMedia did not return a MediaStream",
            )
        })?;

        let (video, created_element) = match prepare_video(&document, &stream) {
            Ok(element) => element,
            Err(value) => {
                stop_tracks(&stream);
                return Err(error::api_from_js(
                    &value,
                    error::CAPTURE_FAILED,
                    "preparing the camera element",
                ));
            }
        };
        // Any early return below releases the device and removes a temporary
        // preview element; the guard is disarmed only on success.
        let guard = CaptureGuard {
            stream: stream.clone(),
            video: video.clone(),
            created: created_element,
            armed: true,
        };

        let play = video.play().map_err(|value| {
            error::api_from_js(&value, error::CAPTURE_FAILED, "starting camera playback")
        })?;
        JsFuture::from(play).await.map_err(|value| {
            error::api_from_js(&value, error::CAPTURE_FAILED, "starting camera playback")
        })?;

        let (frame_width, frame_height) = layout_size(&video);
        let (codec, hardware) = match probe_h264(frame_width, frame_height).await? {
            Some(choice) => choice,
            None => {
                return Err(ApiError::new(
                    error::CAPTURE_UNSUPPORTED,
                    "This browser has no supported WebCodecs H.264 encoder (tried avc1.42E01E, avc1.4D401F, avc1.640028)",
                )
                .with_remediation(
                    "Use a browser/OS build with hardware H.264 encoding, or run the demo in Chromium.",
                ));
            }
        };
        capture.set_codec(&codec);

        let output_state = Rc::new(CameraOutput {
            sender: sender.clone(),
            control,
            channel: sender
                .channel_for_kind(ozma_protocol::ChannelKind::Camera)
                .ok_or_else(|| {
                    ApiError::new(
                        error::CAPTURE_UNSUPPORTED,
                        "The negotiated channel map has no camera channel",
                    )
                })?,
            stats: stats.clone(),
            capture: capture.clone(),
            sequence: Cell::new(0),
            queue: RefCell::new(VecDeque::new()),
            sending: Cell::new(false),
            force_keyframe: Cell::new(false),
            waiting_for_key: Cell::new(false),
            closed: Cell::new(false),
            annexb_checked: Cell::new(false),
            annexb_failed: Cell::new(false),
            fatal: Cell::new(false),
            max_datagram: sender.max_datagram_size(),
        });

        let output_closure = {
            let state = output_state.clone();
            Closure::<dyn FnMut(web_sys::EncodedVideoChunk)>::new(move |chunk| {
                state.on_chunk(chunk);
            })
        };
        let error_closure = {
            let state = output_state.clone();
            Closure::<dyn FnMut(JsValue)>::new(move |value| {
                state.on_encoder_error(value);
            })
        };

        let init = VideoEncoderInit::new(
            error_closure.as_ref().unchecked_ref(),
            output_closure.as_ref().unchecked_ref(),
        );
        let config = encoder_config_with(&codec, frame_width, frame_height, hardware);
        let encoder = match start_worker(&config, &init).await.map_err(|value| {
            error::api_from_js(&value, error::CAPTURE_UNSUPPORTED, "starting camera worker")
        })? {
            Some(worker) => CameraEncoder::Worker(worker),
            None => {
                let encoder = VideoEncoder::new(&init).map_err(|value| {
                    error::api_from_js(
                        &value,
                        error::CAPTURE_UNSUPPORTED,
                        "creating the H.264 encoder",
                    )
                })?;
                if let Err(value) = encoder.configure(&config) {
                    let _ = encoder.close();
                    return Err(error::api_from_js(
                        &value,
                        error::CAPTURE_UNSUPPORTED,
                        "configuring the H.264 encoder",
                    ));
                }
                CameraEncoder::Local(encoder)
            }
        };

        let core = Rc::new(CameraLoop {
            cadence: camera_cadence(),
            codec,
            hardware,
            adapting: Cell::new(false),
            compact_output: Cell::new(false),
            video: video.clone(),
            encoder,
            output: output_state,
            stats: stats.clone(),
            capture: capture.clone(),
            stopped: Cell::new(false),
            timer: Cell::new(None),
            tick: RefCell::new(None),
            timestamp: Cell::new(0.0),
            flushing: Rc::new(Cell::new(false)),
            submitted: Cell::new(0),
        });
        start_ticks(core.clone());
        let size = layout_size(&video);
        stats.camera_width.set(size.0);
        stats.camera_height.set(size.1);
        capture.set_size(size.0, size.1);

        guard.disarm();
        Ok(Self {
            stream,
            video,
            core,
            created_element,
            _output: output_closure,
            _error: error_closure,
        })
    }

    /// Force the next encoded frame to be an IDR.
    pub fn request_keyframe(&self) {
        self.core.output.request_keyframe();
    }

    /// Reuse the authorized camera track. Keep the frame sequence across the
    /// independent restart and never reopen a device during adaptation.
    pub fn compact(&self) -> Result<js_sys::Promise, JsValue> {
        let track = self
            .stream
            .get_video_tracks()
            .get(0)
            .dyn_into::<MediaStreamTrack>()?;
        let core = self.core.clone();
        if core.stopped.get() || core.adapting.replace(true) {
            return Err(JsValue::from_str("camera unavailable"));
        }
        Ok(wasm_bindgen_futures::future_to_promise(async move {
            let result = async {
                let constraints = MediaTrackConstraints::new();
                let w = ConstrainLongRange::new();
                w.set_max(640);
                w.set_ideal(640);
                let h = ConstrainLongRange::new();
                h.set_max(360);
                h.set_ideal(360);
                constraints.set_width_constrain_long_range(&w);
                constraints.set_height_constrain_long_range(&h);
                JsFuture::from(track.apply_constraints_with_constraints(&constraints)?).await?;
                if core.stopped.get() {
                    return Err(JsValue::from_str("camera stopped"));
                }
                let config = encoder_config_with(&core.codec, 640, 360, core.hardware);
                match &core.encoder {
                    CameraEncoder::Worker(worker) => worker.reconfigure(&config).await?,
                    CameraEncoder::Local(encoder) => {
                        JsFuture::from(encoder.flush()).await?;
                        if core.stopped.get() {
                            return Err(JsValue::from_str("camera stopped"));
                        }
                        encoder.configure(&config)?;
                    }
                }
                if core.stopped.get() {
                    return Err(JsValue::from_str("camera stopped"));
                }
                core.compact_output.set(true);
                core.output.request_keyframe();
                Ok(JsValue::UNDEFINED)
            }
            .await;
            core.adapting.set(false);
            result
        }))
    }

    /// Stop the timer, release the device, and close the encoder. Idempotent.
    pub fn close(&self) {
        if self.core.stopped.replace(true) {
            return;
        }
        if let Some(handle) = self.core.timer.take() {
            if let Some(window) = web_sys::window() {
                window.clear_timeout_with_handle(handle);
            }
        }
        self.core.tick.borrow_mut().take();
        self.core.output.closed.set(true);
        self.core.output.queue.borrow_mut().clear();
        match &self.core.encoder {
            CameraEncoder::Local(encoder) => {
                let _ = encoder.close();
            }
            CameraEncoder::Worker(worker) => worker.stop(),
        }
        stop_tracks(&self.stream);
        self.video.set_src_object(None);
        let _ = self.video.pause();
        remove_preview(&self.video, self.created_element);
    }
}

impl Drop for CameraPipeline {
    fn drop(&mut self) {
        self.close();
    }
}

/// Encoder output: copy each access unit, fragment it, and serialize sends so
/// two access units never interleave on the camera channel.
struct CameraOutput {
    sender: BrowserSender,
    control: ChannelId,
    channel: ChannelId,
    stats: Rc<Stats>,
    capture: Rc<CaptureInfo>,
    sequence: Cell<u64>,
    queue: RefCell<VecDeque<PendingFrame>>,
    sending: Cell<bool>,
    force_keyframe: Cell<bool>,
    waiting_for_key: Cell<bool>,
    closed: Cell<bool>,
    annexb_checked: Cell<bool>,
    annexb_failed: Cell<bool>,
    fatal: Cell<bool>,
    max_datagram: usize,
}

struct PendingFrame {
    keyframe: bool,
    sequence: u64,
    data: Vec<u8>,
}

impl CameraOutput {
    fn request_keyframe(&self) {
        // A subsequent frame may already be in the encoder queue; setting this
        // flag makes the next frame submitted carry `keyFrame: true`.
        self.force_keyframe.set(true);
    }

    /// Clear the pending keyframe request and report whether one was set.
    fn take_keyframe_request(&self) -> bool {
        self.force_keyframe.replace(false)
    }

    fn on_chunk(self: &Rc<Self>, chunk: web_sys::EncodedVideoChunk) {
        if self.closed.get() {
            return;
        }
        Stats::increment(&self.stats.camera_encoded);
        let keyframe = chunk.type_() == web_sys::EncodedVideoChunkType::Key;
        // A dropped encoded unit breaks the prediction chain. Keep only a
        // fresh independent picture after the queue drains.
        if self.queue.borrow().len() >= MAX_PENDING_FRAMES
            || (self.waiting_for_key.get() && !keyframe)
        {
            Stats::increment(&self.stats.camera_dropped);
            self.waiting_for_key.set(true);
            self.request_keyframe();
            return;
        }
        let length = chunk.byte_length() as usize;
        if !acceptable_encoded_frame_length(length) {
            self.waiting_for_key.set(true);
            self.request_keyframe();
            if length != 0 {
                self.record_error(
                    error::CAPTURE_FAILED,
                    "The encoded camera frame is too large to fragment",
                    None,
                );
            }
            return;
        }
        let mut data = vec![0u8; length];
        if chunk.copy_to_with_u8_slice(&mut data).is_err() {
            self.waiting_for_key.set(true);
            self.request_keyframe();
            self.record_error(
                error::CAPTURE_FAILED,
                "EncodedVideoChunk.copyTo failed",
                None,
            );
            return;
        }
        if !self.annexb_checked.replace(true) && !is_annexb(&data) {
            self.annexb_failed.set(true);
            self.fatal.set(true);
            self.record_error(
                error::CAPTURE_UNSUPPORTED,
                "The H.264 encoder produced length-prefixed (AVCC) output, but the node accepts Annex B only",
                Some("Use a browser build that honours VideoEncoderConfig.avc.format = \"annexb\"."),
            );
            return;
        }
        if self.annexb_failed.get() {
            return;
        }
        self.waiting_for_key.set(false);
        self.stats.add_camera_bytes(data.len());
        let sequence = self.sequence.get();
        self.sequence.set(sequence.wrapping_add(1));
        self.queue.borrow_mut().push_back(PendingFrame {
            keyframe,
            sequence,
            data,
        });
        let peak = &self.stats.camera_queue_high_water;
        peak.set(peak.get().max(self.queue.borrow().len() as u32));
        if !self.sending.replace(true) {
            drain(self.clone());
        }
    }

    fn on_encoder_error(&self, value: JsValue) {
        let api = error::api_from_js(&value, error::CAPTURE_FAILED, "H.264 encoder error");
        self.fatal.set(true);
        self.record_error(&api.code, &api.message, api.remediation.as_deref());
    }

    fn record_error(&self, code: &str, message: &str, remediation: Option<&str>) {
        Stats::increment(&self.stats.camera_errors);
        let mut api = ApiError::new(code, message);
        if let Some(remediation) = remediation {
            api = api.with_remediation(remediation);
        }
        self.capture.set_error(api);
        self.capture.send_state(&self.sender, self.control);
    }

    fn fragment_capacity(&self) -> Option<usize> {
        let capacity = self
            .max_datagram
            .saturating_sub(1 + VIDEO_FRAGMENT_HEADER_LEN)
            .min(MAX_FRAGMENT);
        (capacity > 0).then_some(capacity)
    }
}

fn acceptable_encoded_frame_length(length: usize) -> bool {
    (1..=MAX_ENCODED_FRAME_BYTES).contains(&length)
}

#[cfg(test)]
mod tests {
    use super::{acceptable_encoded_frame_length, MAX_ENCODED_FRAME_BYTES};

    #[test]
    fn encoded_frame_length_is_bounded_by_fragment_index_space() {
        assert!(!acceptable_encoded_frame_length(0));
        assert!(acceptable_encoded_frame_length(1));
        assert!(acceptable_encoded_frame_length(MAX_ENCODED_FRAME_BYTES));
        assert!(!acceptable_encoded_frame_length(
            MAX_ENCODED_FRAME_BYTES + 1
        ));
    }
}

fn drain(state: Rc<CameraOutput>) {
    spawn_local(async move {
        loop {
            let next = state.queue.borrow_mut().pop_front();
            let Some(frame) = next else {
                state.sending.set(false);
                if state.queue.borrow().is_empty() {
                    return;
                }
                if state.sending.replace(true) {
                    return;
                }
                continue;
            };
            let Some(capacity) = state.fragment_capacity() else {
                state.record_error(
                    error::CAPTURE_FAILED,
                    "The negotiated datagram size is too small for a camera fragment",
                    None,
                );
                continue;
            };
            let count = frame.data.len().div_ceil(capacity);
            if count == 0 || count > usize::from(u16::MAX) {
                state.record_error(
                    error::CAPTURE_FAILED,
                    "The encoded camera frame is too large to fragment",
                    None,
                );
                continue;
            }
            if state.closed.get() {
                return;
            }
            let fragments = (0..count).map(|index| {
                let start = index * capacity;
                let end = (start + capacity).min(frame.data.len());
                let fragment = VideoFragmentHeader::new(
                    frame.keyframe,
                    0,
                    frame.sequence,
                    index as u16,
                    count as u16,
                )
                .encode_into(&frame.data[start..end]);
                Bytes::from(fragment)
            });
            let result = if state.sender.batch_camera(state.channel) {
                state.sender.batch(state.channel, fragments, true).await
            } else {
                let mut result = Ok(());
                for fragment in fragments {
                    if state.closed.get() {
                        return;
                    }
                    result = state.sender.send(state.channel, fragment).await;
                    if result.is_err() {
                        break;
                    }
                }
                result
            };
            if state.closed.get() {
                return;
            }
            if let Err(value) = result {
                state.record_error(
                    error::CAPTURE_FAILED,
                    &format!("sending a camera fragment: {value}"),
                    None,
                );
                state.queue.borrow_mut().clear();
                state.waiting_for_key.set(true);
                state.request_keyframe();
                continue;
            }
            Stats::increment(&state.stats.camera_sent);
        }
    });
}

/// State for the 30 Hz capture timer.
struct CameraLoop {
    cadence: CameraCadence,
    compact_output: Cell<bool>,
    codec: String,
    hardware: HardwareAcceleration,
    adapting: Cell<bool>,
    video: HtmlVideoElement,
    encoder: CameraEncoder,
    output: Rc<CameraOutput>,
    stats: Rc<Stats>,
    capture: Rc<CaptureInfo>,
    stopped: Cell<bool>,
    timer: Cell<Option<i32>>,
    tick: RefCell<Option<Closure<dyn FnMut()>>>,
    timestamp: Cell<f64>,
    flushing: Rc<Cell<bool>>,
    submitted: Cell<u64>,
}

impl CameraLoop {
    fn tick(&self) {
        if self.stopped.get() || self.output.fatal.get() || self.adapting.get() {
            return;
        }
        let width = self.video.video_width();
        let height = self.video.video_height();
        if self.video.ready_state() < 2 || width == 0 || height == 0 {
            return;
        }
        let (width, height) = if self.compact_output.get() {
            (640, 360)
        } else {
            (width, height)
        };
        self.stats.camera_width.set(width);
        self.stats.camera_height.set(height);
        self.capture.set_size(width, height);
        let (full, backlog) = self.encoder.backlog();
        let queued = self.output.queue.borrow().len();
        if full || queued >= MAX_PENDING_FRAMES {
            self.cadence.defer(2, true, false);
            Stats::increment(&self.stats.camera_dropped);
            return;
        }

        // Avoid adding another access unit while the shared datagram writer
        // is still draining video. Preserve any pending IDR request.
        if crate::mic::defer_camera(&self.stats)
            || (self.stats.audio_priority.get() && self.output.sending.get())
        {
            Stats::increment(&self.stats.camera_audio_deferrals);
            self.timestamp
                .set(self.timestamp.get() + FRAME_INTERVAL_MICROS);
            return;
        }
        let timestamp = self.timestamp.get();
        self.timestamp.set(timestamp + FRAME_INTERVAL_MICROS);
        if self.cadence.defer(
            backlog.max(queued.min(2) as u32),
            false,
            self.output.force_keyframe.get(),
        ) {
            return;
        }
        let init = VideoFrameInit::new();
        init.set_timestamp_f64(timestamp);
        let frame = match VideoFrame::new_with_html_video_element_and_video_frame_init(
            &self.video,
            &init,
        ) {
            Ok(frame) => frame,
            Err(_) => {
                Stats::increment(&self.stats.camera_dropped);
                return;
            }
        };

        let result = self
            .encoder
            .submit(&frame, self.output.take_keyframe_request());
        frame.close();
        match result {
            Ok(()) => {
                Stats::increment(&self.stats.camera_frames);
                let CameraEncoder::Local(encoder) = &self.encoder else {
                    return; // The worker drains its own encoder.
                };
                // Some realtime AVC encoders consume input promptly yet retain
                // over a second of pictures internally. Drain the first picture
                // and again if the previous submission still lacks output.
                let submitted = self.submitted.get();
                self.submitted.set(submitted + 1);
                if (submitted == 0 || self.output.sequence.get() < submitted)
                    && !self.flushing.replace(true)
                {
                    let flush = encoder.flush();
                    let flushing = self.flushing.clone();
                    spawn_local(async move {
                        let _ = JsFuture::from(flush).await;
                        flushing.set(false);
                    });
                }
            }
            Err(value) => {
                let api =
                    error::api_from_js(&value, error::CAPTURE_FAILED, "submitting a camera frame");
                self.output.fatal.set(true);
                self.output
                    .record_error(&api.code, &api.message, api.remediation.as_deref());
            }
        }
    }

    fn schedule(self: &Rc<Self>) {
        if self.stopped.get() || self.timer.get().is_some() {
            return;
        }
        let Some(window) = web_sys::window() else {
            return;
        };
        let tick = self.tick.borrow();
        let Some(tick) = tick.as_ref() else {
            return;
        };
        if let Ok(handle) = window.set_timeout_with_callback_and_timeout_and_arguments_0(
            tick.as_ref().unchecked_ref(),
            FRAME_INTERVAL_MS,
        ) {
            self.timer.set(Some(handle));
        }
    }
}

fn start_ticks(core: Rc<CameraLoop>) {
    let weak = Rc::downgrade(&core);
    let closure = Closure::<dyn FnMut()>::new(move || {
        let Some(core) = weak.upgrade() else {
            return;
        };
        core.timer.set(None);
        if core.stopped.get() || core.output.fatal.get() {
            return;
        }
        core.tick();
        core.schedule();
    });
    *core.tick.borrow_mut() = Some(closure);
    core.schedule();
}

async fn probe_h264(
    width: u32,
    height: u32,
) -> Result<Option<(String, HardwareAcceleration)>, ApiError> {
    for codec in H264_CANDIDATES {
        for hardware in [
            HardwareAcceleration::PreferHardware,
            HardwareAcceleration::NoPreference,
        ] {
            let config = encoder_config_with(codec, width, height, hardware);
            let promise = VideoEncoder::is_config_supported(&config);
            let support = JsFuture::from(promise).await.map_err(|value| {
                error::api_from_js(
                    &value,
                    error::CAPTURE_UNSUPPORTED,
                    "probing WebCodecs H.264 encoding",
                )
            })?;
            let supported = js_sys::Reflect::get(&support, &JsValue::from_str("supported"))
                .ok()
                .and_then(|value| value.as_bool())
                .unwrap_or(false);
            if supported {
                return Ok(Some((codec.to_string(), hardware)));
            }
        }
    }
    Ok(None)
}

fn encoder_config_with(
    codec: &str,
    width: u32,
    height: u32,
    hardware: HardwareAcceleration,
) -> VideoEncoderConfig {
    let config = VideoEncoderConfig::new(codec, height.max(2), width.max(2));
    config.set_width(width.max(2));
    config.set_height(height.max(2));
    config.set_bitrate(BITRATE);
    config.set_framerate(30.0);
    config.set_latency_mode(LatencyMode::Realtime);
    config.set_hardware_acceleration(hardware);
    // `avc` is a codec registration extension without a typed web-sys field.
    // Annex B is what the node's H.264 decoder accepts.
    let avc = js_sys::Object::new();
    let _ = js_sys::Reflect::set(
        &avc,
        &JsValue::from_str("format"),
        &JsValue::from_str("annexb"),
    );
    let _ = js_sys::Reflect::set(config.as_ref(), &JsValue::from_str("avc"), &avc);
    config
}

fn layout_size(video: &HtmlVideoElement) -> (u32, u32) {
    let width = video.video_width();
    let height = video.video_height();
    if width == 0 || height == 0 {
        (REQUESTED_WIDTH, REQUESTED_HEIGHT)
    } else {
        (width, height)
    }
}

fn is_annexb(data: &[u8]) -> bool {
    data.starts_with(&[0, 0, 0, 1]) || data.starts_with(&[0, 0, 1])
}

fn prepare_video(
    document: &Document,
    stream: &MediaStream,
) -> Result<(HtmlVideoElement, bool), JsValue> {
    let (video, created) = match document
        .get_element_by_id("camera-preview")
        .and_then(|element| element.dyn_into::<HtmlVideoElement>().ok())
    {
        Some(video) => (video, false),
        None => {
            let element = document.create_element("video")?;
            let video = element.dyn_into::<HtmlVideoElement>()?;
            video.set_id("camera-preview");
            video.set_attribute("playsinline", "")?;
            video.set_attribute("aria-hidden", "true")?;
            let style = video.style();
            let _ = style.set_property("position", "absolute");
            let _ = style.set_property("left", "-10000px");
            let _ = style.set_property("top", "0");
            let _ = style.set_property("width", "1px");
            let _ = style.set_property("height", "1px");
            let _ = style.set_property("opacity", "0");
            let _ = style.set_property("pointer-events", "none");
            if let Some(body) = document.body() {
                body.append_child(&video)?;
            }
            (video, true)
        }
    };
    video.set_muted(true);
    video.set_autoplay(true);
    video.set_src_object(Some(stream));
    // A created element starts hidden; the demo's existing element keeps
    // whatever visibility the preview checkbox selected.
    if created {
        video.set_hidden(true);
    }
    Ok((video, created))
}

fn remove_preview(video: &HtmlVideoElement, created: bool) {
    if created {
        if let Some(parent) = video.parent_node() {
            let _ = parent.remove_child(video);
        }
    }
}

fn stop_tracks(stream: &MediaStream) {
    let tracks = stream.get_tracks();
    for index in 0..tracks.length() {
        if let Ok(track) = tracks.get(index).dyn_into::<MediaStreamTrack>() {
            track.stop();
        }
    }
}

/// Releases a camera stream and temporary preview element on any early return
/// from `CameraPipeline::start_inner`.
struct CaptureGuard {
    stream: MediaStream,
    video: HtmlVideoElement,
    created: bool,
    armed: bool,
}

impl CaptureGuard {
    fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for CaptureGuard {
    fn drop(&mut self) {
        if self.armed {
            stop_tracks(&self.stream);
            let _ = self.video.pause();
            self.video.set_src_object(None);
            remove_preview(&self.video, self.created);
        }
    }
}
