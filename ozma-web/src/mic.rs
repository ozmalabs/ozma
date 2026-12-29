// SPDX-License-Identifier: AGPL-3.0-only
//! Browser microphone uplink: `getUserMedia` → Web Audio → WebCodecs Opus →
//! one raw Opus packet per datagram on [`ChannelKind::Mic`].
//!
//! The graph is `MediaStreamAudioSourceNode → ScriptProcessorNode →
//! destination`. The source node is forced to `channelCount = 2` with
//! `channelCountMode = "explicit"`, so a mono fake microphone is upmixed and
//! the processor always sees two channels. The processor only reads its input
//! buffer; its output stays silent, so capturing does not echo into the
//! speakers. 960-frame (20 ms) f32-planar stereo blocks are handed to an Opus
//! encoder at 64 kbps. Set `globalThis.ozmaIsolatedMic = true` before
//! starting capture to try a dedicated Worker for AudioData and Opus.
//! Independently, `globalThis.ozmaAudioPriority = true` at mic start lets
//! camera ticks yield to Opus bursts on any of the three encoding paths.
//! `globalThis.ozmaAudioDeadlines = true` requests the Worker with independent
//! PCM and packet credits and a 100 ms delivery deadline on the worklet path.
//! `globalThis.ozmaDirectMic = true` gives the Worker a session-scoped sink
//! in preference to the host hook. WebTransport's datagram stream is locked
//! by the shared sender; transferring it would disrupt other channels. Only
//! one raw packet crosses to main at a time. Main checks expiry and revocation
//! and awaits the usual framed send. Main stalls can therefore cause drops;
//! writes already submitted to WebTransport cannot be withdrawn.
//! With `globalThis.ozmaWorkerTransport = true` before connect, the session
//! Worker owns WebTransport. A 48 kHz AudioWorklet and the Opus Worker can
//! then send directly to it via a revocable, mic-only MessagePort.
//! `globalThis.ozmaCaptureDeadline = true` on either direct session path
//! starts the 100 ms budget at the first worklet sample. micLatency* includes
//! packetization, encoding and queueing up to write admission or expiry.
//! `globalThis.ozmaAudioIsolation = true` before connect selects Worker
//! transport, capture deadlines and camera priority together. Worklet and
//! codec pressure can defer camera ticks before the first delivery report.
//! Optional host hook `globalThis.ozmaMicWritable(channelId)` synchronously
//! returns a fresh transferable WritableStream for this authorized session's
//! raw Opus packets, or null to decline. The host owns framing, authorization,
//! transport limits and revocation; never supply the shared session writer.
//! Transfer can proxy writes through the creating realm. Completion measures
//! stream acceptance, not network delivery. Only queued writes can expire.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::transport::Sender as BrowserSender;
use bytes::Bytes;
use ozma_protocol::ApiError;
use ozma_transport::ChannelId;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::{spawn_local, JsFuture};
use web_sys::{
    AudioContext, AudioContextOptions, AudioContextState, AudioData, AudioDataInit, AudioEncoder,
    AudioEncoderConfig, AudioEncoderInit, AudioProcessingEvent, AudioSampleFormat,
    ChannelCountMode, ConstrainLongRange, MediaStream, MediaStreamAudioSourceNode,
    MediaStreamAudioSourceOptions, MediaStreamConstraints, MediaStreamTrack, MediaTrackConstraints,
    ScriptProcessorNode,
};

use crate::capture::CaptureInfo;
use crate::error;
use crate::stats::Stats;

const SAMPLE_RATE: f32 = 48_000.0;
const CHANNELS: u32 = 2;
const FRAMES_PER_PACKET: usize = 960;
const PACKET_MICROS: f64 = 20_000.0;
const BITRATE: u32 = 64_000;
const PROCESSOR_BUFFER: u32 = 4096;
const MAX_PENDING: u32 = 8;
// A ScriptProcessor callback can deliver ceil(4096 / 960) packets at once.
const BURST: u32 = PROCESSOR_BUFFER.div_ceil(FRAMES_PER_PACKET as u32);

pub(crate) fn defer_camera(stats: &Stats) -> bool {
    if !stats.audio_priority.get() {
        return false;
    }
    if stats.mic_sending.get() + BURST > MAX_PENDING {
        return true;
    }
    // Repeated pressure samples select a stride of 2–5 ticks. Never let
    // telemetry alone starve video when the writer has enough headroom.
    let skipped = stats.camera_skipped_ticks.get();
    if skipped < stats.camera_backoff_ticks.get() {
        stats.camera_skipped_ticks.set(skipped + 1);
        return true;
    }
    stats.camera_skipped_ticks.set(0);
    stats.camera_backoff_ticks.set(0);
    false
}

fn observe_encoder(stats: &Stats, depth: u32, direct: bool) {
    stats
        .mic_encode_high_water
        .set(stats.mic_encode_high_water.get().max(depth));
    // Worklet input is paced one packet at a time, unlike ScriptProcessor.
    let expected = if direct { 1 } else { BURST };
    if depth > expected {
        backoff(stats, depth - expected);
    }
}

fn backoff(stats: &Stats, ticks: u32) {
    if stats.audio_priority.get() {
        stats
            .camera_backoff_ticks
            .set(stats.camera_backoff_ticks.get().max(ticks.min(4)));
    }
}

#[wasm_bindgen::prelude::wasm_bindgen(module = "/src/mic_worker.js")]
extern "C" {
    type MicWorker;

    #[wasm_bindgen(catch, js_name = startMicWorker)]
    async fn start_worker(
        config: &AudioEncoderConfig,
        packets: &js_sys::Function,
        report: &js_sys::Function,
        limit: u32,
        source: &MediaStreamAudioSourceNode,
        processor: &ScriptProcessorNode,
        channel: u8,
        delivery: &js_sys::Function,
        send: &js_sys::Function,
        transport: JsValue,
        timing: &js_sys::Function,
        pressure: &js_sys::Function,
    ) -> Result<Option<MicWorker>, JsValue>;

    #[wasm_bindgen(method)]
    fn submit(this: &MicWorker, samples: &js_sys::Float32Array, timestamp: f64) -> i32;

    #[wasm_bindgen(method)]
    fn stop(this: &MicWorker);

    #[wasm_bindgen(method, getter)]
    fn direct(this: &MicWorker) -> bool;
}

type WorkerReport = dyn FnMut(u32, u32, u32, u32, f64, bool, bool, u32);
type DeliveryReport = dyn FnMut(u32, u32, u32, u32, bool, u32);

/// A running microphone encoder.
pub struct MicPipeline {
    stream: MediaStream,
    context: AudioContext,
    source: MediaStreamAudioSourceNode,
    processor: ScriptProcessorNode,
    state: Rc<RefCell<MicState>>,
    // The encoder and processor own these JS functions; keep the Rust closures
    // alive for as long as the pipeline.
    _process: Closure<dyn FnMut(AudioProcessingEvent)>,
    _output: Closure<dyn FnMut(web_sys::EncodedAudioChunk)>,
    _error: Closure<dyn FnMut(JsValue)>,
    _worker_packet: Closure<dyn FnMut(js_sys::Uint8Array, bool)>,
    _worker_report: Closure<WorkerReport>,
    _delivery: Closure<DeliveryReport>,
    _timing: Closure<dyn FnMut(u32, f64, f64, JsValue)>,
    _pressure: Closure<dyn FnMut(bool, u32, f64)>,
    _send: Closure<dyn FnMut(js_sys::Uint8Array) -> js_sys::Promise>,
}

impl MicPipeline {
    /// Request the microphone and start encoding. Must be called from a user
    /// gesture so the `AudioContext` may resume.
    pub async fn start(
        sender: BrowserSender,
        control: ChannelId,
        stats: Rc<Stats>,
        capture: Rc<CaptureInfo>,
        revoked: Rc<Cell<bool>>,
    ) -> Result<Self, JsValue> {
        match Self::start_inner(&sender, control, &stats, &capture, revoked.clone()).await {
            Ok(pipeline) => Ok(pipeline),
            Err(api) if revoked.get() => Err(error::from_api_error(&api)),
            Err(api) => {
                capture.set_audio(false);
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
        revoked: Rc<Cell<bool>>,
    ) -> Result<Self, ApiError> {
        let window = web_sys::window().ok_or_else(|| {
            ApiError::new(
                error::CAPTURE_FAILED,
                "The microphone pipeline needs a browser window.",
            )
        })?;
        let media = window.navigator().media_devices().map_err(|value| {
            error::api_from_js(&value, error::CAPTURE_FAILED, "opening media devices")
        })?;

        let constraints = MediaStreamConstraints::new();
        let audio_constraints = MediaTrackConstraints::new();
        let channels = ConstrainLongRange::new();
        channels.set_ideal(CHANNELS as i32);
        audio_constraints.set_channel_count_constrain_long_range(&channels);
        audio_constraints.set_echo_cancellation_bool(true);
        audio_constraints.set_noise_suppression_bool(true);
        audio_constraints.set_auto_gain_control_bool(true);
        // `MediaTrackConstraints` has no typed `sampleRate` member in
        // web-sys 0.3.95; the constraint is still valid as a dictionary field.
        let sample_rate = ConstrainLongRange::new();
        sample_rate.set_ideal(SAMPLE_RATE as i32);
        let _ = js_sys::Reflect::set(
            audio_constraints.as_ref(),
            &JsValue::from_str("sampleRate"),
            sample_rate.as_ref(),
        );
        constraints.set_audio_media_track_constraints(&audio_constraints);
        constraints.set_video_bool(false);

        let promise = media
            .get_user_media_with_constraints(&constraints)
            .map_err(|value| {
                error::api_from_js(&value, error::CAPTURE_FAILED, "requesting the microphone")
            })?;
        let value = JsFuture::from(promise).await.map_err(|value| {
            error::api_from_js(&value, error::CAPTURE_FAILED, "requesting the microphone")
        })?;
        let stream: MediaStream = value.dyn_into().map_err(|_| {
            ApiError::new(
                error::CAPTURE_FAILED,
                "getUserMedia did not return a MediaStream",
            )
        })?;
        // Release the microphone and context if setup fails after this point.
        let guard = MicGuard {
            stream: stream.clone(),
            context: RefCell::new(None),
            armed: true,
        };
        if revoked.get() {
            return Err(ApiError::new(error::CAPTURE_FAILED, "Microphone stopped"));
        }

        let options = AudioContextOptions::new();
        options.set_sample_rate(SAMPLE_RATE);
        let context = AudioContext::new_with_context_options(&options).map_err(|value| {
            error::api_from_js(
                &value,
                error::CAPTURE_FAILED,
                "creating the microphone context",
            )
        })?;
        *guard.context.borrow_mut() = Some(context.clone());
        match context.resume() {
            Ok(promise) => {
                if let Err(value) = JsFuture::from(promise).await {
                    if context.state() == AudioContextState::Suspended {
                        stop_tracks(&stream);
                        let _ = context.close();
                        return Err(error::api_from_js(
                            &value,
                            error::CAPTURE_FAILED,
                            "resuming the microphone context",
                        ));
                    }
                }
            }
            Err(value) => {
                if context.state() == AudioContextState::Suspended {
                    stop_tracks(&stream);
                    let _ = context.close();
                    return Err(error::api_from_js(
                        &value,
                        error::CAPTURE_FAILED,
                        "resuming the microphone context",
                    ));
                }
            }
        }

        let source =
            MediaStreamAudioSourceNode::new(&context, &MediaStreamAudioSourceOptions::new(&stream))
                .map_err(|value| {
                    error::api_from_js(
                        &value,
                        error::CAPTURE_FAILED,
                        "creating the microphone source",
                    )
                })?;
        source.set_channel_count(CHANNELS);
        source.set_channel_count_mode(ChannelCountMode::Explicit);

        let processor = context
            .create_script_processor_with_buffer_size_and_number_of_input_channels_and_number_of_output_channels(
                PROCESSOR_BUFFER,
                CHANNELS,
                CHANNELS,
            )
            .map_err(|value| {
                error::api_from_js(
                    &value,
                    error::CAPTURE_FAILED,
                    "creating the microphone processor",
                )
            })?;

        let config = AudioEncoderConfig::new("opus", CHANNELS, SAMPLE_RATE as u32);
        config.set_bitrate(BITRATE);
        let promise = AudioEncoder::is_config_supported(&config);
        let support = JsFuture::from(promise).await.map_err(|value| {
            error::api_from_js(
                &value,
                error::CAPTURE_UNSUPPORTED,
                "probing WebCodecs Opus encoding",
            )
        })?;
        let supported = js_sys::Reflect::get(&support, &JsValue::from_str("supported"))
            .ok()
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        if !supported {
            let _ = context.close();
            stop_tracks(&stream);
            return Err(ApiError::new(
                error::CAPTURE_UNSUPPORTED,
                "This browser has no supported WebCodecs Opus encoder",
            )
            .with_remediation(
                "Use a browser build with WebCodecs audio encoding enabled, or share the camera only.",
            ));
        }

        let output_state = Rc::new(MicOutput {
            revoked,
            stopped: Rc::new(Cell::new(false)),
            sender: sender.clone(),
            control,
            channel: sender
                .channel_for_kind(ozma_protocol::ChannelKind::Mic)
                .ok_or_else(|| {
                    ApiError::new(
                        error::CAPTURE_UNSUPPORTED,
                        "The negotiated channel map has no microphone channel; set audio.mic = true in the session spec",
                    )
                })?,
            stats: stats.clone(),
            capture: capture.clone(),
            fatal: Cell::new(false),
            sending: Rc::new(Cell::new(0)),
        });
        let output_closure = {
            let state = output_state.clone();
            Closure::<dyn FnMut(web_sys::EncodedAudioChunk)>::new(move |chunk| {
                state.on_chunk(chunk);
            })
        };
        let error_closure = {
            let state = output_state.clone();
            Closure::<dyn FnMut(JsValue)>::new(move |value| {
                state.on_encoder_error(value);
            })
        };
        let init = AudioEncoderInit::new(
            error_closure.as_ref().unchecked_ref(),
            output_closure.as_ref().unchecked_ref(),
        );
        let worker_packet = {
            let state = output_state.clone();
            Closure::<dyn FnMut(js_sys::Uint8Array, bool)>::new(
                move |bytes: js_sys::Uint8Array, direct: bool| {
                    if direct {
                        observe_encoder(&state.stats, 1, true);
                        Stats::increment(&state.stats.mic_worklet_packets);
                    }
                    Stats::increment(&state.stats.mic_worker_packets);
                    state.send_packet(bytes.to_vec());
                },
            )
        };
        let worker_report = {
            let stats = stats.clone();
            Closure::<WorkerReport>::new(
                move |pcm, depth, packets, outstanding, age: f64, late, failed, lost| {
                    observe_encoder(&stats, depth, true);
                    stats
                        .mic_packet_high_water
                        .set(stats.mic_packet_high_water.get().max(outstanding));
                    stats.observe_mic_latency(1, age, age);
                    queue_drops(&stats, &stats.mic_pcm_drops, pcm);
                    queue_drops(&stats, &stats.mic_packet_drops, packets);
                    queue_drops(&stats, &stats.mic_deadline_drops, u32::from(late));
                    queue_drops(&stats, &stats.mic_worker_drops, lost);
                    if failed {
                        worker_error(&stats);
                    }
                },
            )
        };
        let timing = {
            let stats = stats.clone();
            Closure::<dyn FnMut(u32, f64, f64, JsValue)>::new(move |count, total, max, stages| {
                stats.observe_mic_latency(count, total, max);
                stats.observe_mic_stages(stages);
            })
        };
        let pressure = {
            let stats = stats.clone();
            Closure::<dyn FnMut(bool, u32, f64)>::new(move |worklet, depth: u32, age: f64| {
                Stats::increment(if worklet {
                    &stats.mic_worklet_pressure
                } else {
                    &stats.mic_worker_pressure
                });
                stats
                    .mic_pressure_max_ms
                    .set(stats.mic_pressure_max_ms.get().max(age));
                backoff(&stats, depth.max(if age >= 60.0 { 4 } else { 2 }));
            })
        };
        let delivery = {
            let stats = stats.clone();
            Closure::<DeliveryReport>::new(
                move |sent: u32, bytes: u32, expired, peak, failed, lost| {
                    for counter in [
                        &stats.mic_direct_packets,
                        &stats.mic_worker_packets,
                        &stats.mic_worklet_packets,
                        &stats.mic_packets,
                    ] {
                        counter.set(counter.get().saturating_add(u64::from(sent)));
                    }
                    stats.add_mic_bytes(bytes as usize);
                    stats
                        .mic_send_high_water
                        .set(stats.mic_send_high_water.get().max(peak));
                    queue_drops(&stats, &stats.mic_deadline_drops, expired);
                    queue_drops(&stats, &stats.mic_send_drops, lost);
                    if failed {
                        Stats::increment(&stats.mic_send_errors);
                        Stats::increment(&stats.mic_errors);
                    }
                },
            )
        };
        let send = {
            let state = output_state.clone();
            Closure::<dyn FnMut(js_sys::Uint8Array) -> js_sys::Promise>::new(
                move |bytes: js_sys::Uint8Array| {
                    let state = state.clone();
                    wasm_bindgen_futures::future_to_promise(async move {
                        if state.revoked.get()
                            || state.stopped.get()
                            || state.sender.is_closed()
                            || bytes.length() == 0
                        {
                            return Err(JsValue::from_str("Microphone send unavailable"));
                        }
                        state
                            .sender
                            .send(state.channel, Bytes::from(bytes.to_vec()))
                            .await
                            .map_err(|err| JsValue::from_str(&err.to_string()))?;
                        Ok(JsValue::UNDEFINED)
                    })
                },
            )
        };
        if output_state.revoked.get() || sender.is_closed() {
            return Err(ApiError::new(error::CAPTURE_FAILED, "Microphone stopped"));
        }
        let worker = start_worker(
            &config,
            worker_packet.as_ref().unchecked_ref(),
            worker_report.as_ref().unchecked_ref(),
            MAX_PENDING,
            &source,
            &processor,
            output_state.channel.raw(),
            delivery.as_ref().unchecked_ref(),
            send.as_ref().unchecked_ref(),
            sender.microphone(output_state.channel),
            timing.as_ref().unchecked_ref(),
            pressure.as_ref().unchecked_ref(),
        )
        .await
        .unwrap_or_else(|err| {
            worker_error(stats);
            web_sys::console::warn_2(&"Mic Worker unavailable; using main thread".into(), &err);
            None
        });
        if output_state.revoked.get() || sender.is_closed() {
            if let Some(worker) = worker {
                worker.stop();
            }
            return Err(ApiError::new(error::CAPTURE_FAILED, "Microphone stopped"));
        }
        // Connect only the selected graph. Pending ScriptProcessor events from
        // Worker startup would otherwise compete with live worklet capture.
        if worker.as_ref().is_none_or(|w| !w.direct()) {
            source
                .connect_with_audio_node(&processor)
                .and_then(|_| processor.connect_with_audio_node(&context.destination()))
                .map_err(|value| {
                    error::api_from_js(&value, error::CAPTURE_FAILED, "connecting the microphone")
                })?;
        }
        let encoder = if worker.is_none() {
            Some(local_encoder(&init, &config)?)
        } else {
            None
        };

        let state = Rc::new(RefCell::new(MicState {
            encoder,
            worker,
            init,
            config,
            output: output_state,
            left: Vec::new(),
            right: Vec::new(),
            timestamp: 0.0,
            stopped: false,
        }));

        let process_state = state.clone();
        let process = Closure::<dyn FnMut(AudioProcessingEvent)>::new(move |event| {
            if let Ok(mut state) = process_state.try_borrow_mut() {
                state.on_audio(event);
            }
        });
        processor.set_onaudioprocess(Some(process.as_ref().unchecked_ref()));
        stats.audio_priority.set(
            ["ozmaAudioPriority", "ozmaAudioIsolation"]
                .iter()
                .any(|key| {
                    js_sys::Reflect::get(&js_sys::global(), &(*key).into())
                        .ok()
                        .and_then(|v| v.as_bool())
                        == Some(true)
                }),
        );
        capture.set_audio(true);

        guard.disarm();
        Ok(Self {
            stream,
            context,
            source,
            processor,
            state,
            _process: process,
            _output: output_closure,
            _error: error_closure,
            _worker_packet: worker_packet,
            _worker_report: worker_report,
            _delivery: delivery,
            _timing: timing,
            _pressure: pressure,
            _send: send,
        })
    }

    /// Stop processing, release the device, and close the encoder. Idempotent.
    pub fn close(&self) {
        self.processor.set_onaudioprocess(None);
        if let Ok(mut state) = self.state.try_borrow_mut() {
            if state.stopped {
                return;
            }
            state.stopped = true;
            state.output.stopped.set(true);
            state.output.stats.audio_priority.set(false);
            state.output.stats.camera_backoff_ticks.set(0);
            state.output.stats.camera_skipped_ticks.set(0);
            if let Some(worker) = state.worker.take() {
                worker.stop();
            }
            if let Some(encoder) = state.encoder.take() {
                let _ = encoder.close();
            }
        }
        let _ = self.source.disconnect();
        let _ = self.processor.disconnect();
        stop_tracks(&self.stream);
        let _ = self.context.close();
    }
}

impl Drop for MicPipeline {
    fn drop(&mut self) {
        self.close();
    }
}

/// The encoder output callback state.
struct MicOutput {
    revoked: Rc<Cell<bool>>,
    stopped: Rc<Cell<bool>>,
    sender: BrowserSender,
    control: ChannelId,
    channel: ChannelId,
    stats: Rc<Stats>,
    capture: Rc<CaptureInfo>,
    fatal: Cell<bool>,
    sending: Rc<Cell<u32>>,
}

impl MicOutput {
    fn on_chunk(&self, chunk: web_sys::EncodedAudioChunk) {
        let length = chunk.byte_length() as usize;
        if length == 0 {
            self.on_error("Empty Opus packet");
            return;
        }
        let mut data = vec![0u8; length];
        if chunk.copy_to_with_u8_slice(&mut data).is_err() {
            self.on_error("EncodedAudioChunk.copyTo failed");
            return;
        }
        self.send_packet(data);
    }

    fn send_packet(&self, data: Vec<u8>) {
        if data.is_empty() {
            self.on_error("Empty Opus packet");
            return;
        }
        Stats::increment(&self.stats.mic_packets);
        self.stats.add_mic_bytes(data.len());
        let sending = self.sending.clone();
        if sending.get() >= MAX_PENDING {
            queue_drops(&self.stats, &self.stats.mic_send_drops, 1);
            return;
        }
        sending.set(sending.get() + 1);
        let depth = self.stats.mic_sending.get() + 1;
        self.stats.mic_sending.set(depth);
        self.stats
            .mic_send_high_water
            .set(self.stats.mic_send_high_water.get().max(depth));
        if depth + BURST > MAX_PENDING {
            backoff(&self.stats, depth + BURST - MAX_PENDING);
        }
        let sender = self.sender.clone();
        let channel = self.channel;
        let revoked = self.revoked.clone();
        let stopped = self.stopped.clone();
        let stats = self.stats.clone();
        spawn_local(async move {
            let failed = !revoked.get()
                && !stopped.get()
                && sender.send(channel, Bytes::from(data)).await.is_err();
            sending.set(sending.get() - 1);
            stats.mic_sending.set(stats.mic_sending.get() - 1);
            if failed {
                backoff(&stats, 4);
                Stats::increment(&stats.mic_send_errors);
                Stats::increment(&stats.mic_errors);
            }
        });
    }

    fn on_encoder_error(&self, value: JsValue) {
        let api = error::api_from_js(&value, error::CAPTURE_FAILED, "Opus encoder error");
        self.fatal.set(true);
        self.record(&api);
    }

    fn on_error(&self, message: &str) {
        self.record(&ApiError::new(error::CAPTURE_FAILED, message));
    }

    fn record(&self, api: &ApiError) {
        Stats::increment(&self.stats.mic_encode_errors);
        Stats::increment(&self.stats.mic_errors);
        self.capture.set_error(api.clone());
        self.capture.send_state(&self.sender, self.control);
    }
}

fn local_encoder(
    init: &AudioEncoderInit,
    config: &AudioEncoderConfig,
) -> Result<AudioEncoder, ApiError> {
    let encoder = AudioEncoder::new(init).map_err(|value| {
        error::api_from_js(
            &value,
            error::CAPTURE_UNSUPPORTED,
            "creating the Opus encoder",
        )
    })?;
    if let Err(value) = encoder.configure(config) {
        let _ = encoder.close();
        return Err(error::api_from_js(
            &value,
            error::CAPTURE_UNSUPPORTED,
            "configuring the Opus encoder",
        ));
    }
    Ok(encoder)
}

fn worker_error(stats: &Stats) {
    Stats::increment(&stats.mic_worker_errors);
    Stats::increment(&stats.mic_errors);
}

fn queue_drops(stats: &Stats, category: &Cell<u64>, count: u32) {
    if count == 0 {
        return;
    }
    backoff(stats, 4);
    for counter in [category, &stats.mic_queue_drops, &stats.mic_errors] {
        counter.set(counter.get().saturating_add(u64::from(count)));
    }
}

/// PCM accumulation and encoder submission.
struct MicState {
    encoder: Option<AudioEncoder>,
    worker: Option<MicWorker>,
    init: AudioEncoderInit,
    config: AudioEncoderConfig,
    output: Rc<MicOutput>,
    left: Vec<f32>,
    right: Vec<f32>,
    timestamp: f64,
    stopped: bool,
}

impl MicState {
    fn on_audio(&mut self, event: AudioProcessingEvent) {
        if self.stopped || self.output.fatal.get() {
            return;
        }
        let Ok(buffer) = event.input_buffer() else {
            Stats::increment(&self.output.stats.mic_input_errors);
            Stats::increment(&self.output.stats.mic_errors);
            return;
        };
        let Ok(left) = buffer.get_channel_data(0) else {
            Stats::increment(&self.output.stats.mic_input_errors);
            Stats::increment(&self.output.stats.mic_errors);
            return;
        };
        let right = if buffer.number_of_channels() > 1 {
            buffer.get_channel_data(1).unwrap_or_else(|_| left.clone())
        } else {
            left.clone()
        };
        self.left.extend_from_slice(&left);
        self.right.extend_from_slice(&right);

        while self.left.len() >= FRAMES_PER_PACKET && self.right.len() >= FRAMES_PER_PACKET {
            if self
                .encoder
                .as_ref()
                .is_some_and(|encoder| encoder.encode_queue_size() >= MAX_PENDING)
            {
                // The encoder is behind; drop this block rather than growing
                // the PCM accumulator without bound.
                self.left.drain(..FRAMES_PER_PACKET);
                self.right.drain(..FRAMES_PER_PACKET);
                queue_drops(&self.output.stats, &self.output.stats.mic_pcm_drops, 1);
                continue;
            }
            let mut planar = Vec::with_capacity(FRAMES_PER_PACKET * CHANNELS as usize);
            planar.extend_from_slice(&self.left[..FRAMES_PER_PACKET]);
            planar.extend_from_slice(&self.right[..FRAMES_PER_PACKET]);
            self.left.drain(..FRAMES_PER_PACKET);
            self.right.drain(..FRAMES_PER_PACKET);

            let samples = js_sys::Float32Array::from(planar.as_slice());
            if let Some(worker) = &self.worker {
                match worker.submit(&samples, self.timestamp) {
                    depth if depth > 0 => {
                        observe_encoder(&self.output.stats, depth as u32, false);
                        self.timestamp += PACKET_MICROS;
                        continue;
                    }
                    0 => {
                        queue_drops(&self.output.stats, &self.output.stats.mic_pcm_drops, 1);
                        continue;
                    }
                    _ => {
                        // Worker stopped before taking ownership of this block.
                        self.worker = None;
                        match local_encoder(&self.init, &self.config) {
                            Ok(encoder) => self.encoder = Some(encoder),
                            Err(api) => {
                                self.output.fatal.set(true);
                                self.output.record(&api);
                                return;
                            }
                        }
                    }
                }
            }
            let init = AudioDataInit::new(
                samples.unchecked_ref::<js_sys::Object>(),
                AudioSampleFormat::F32Planar,
                CHANNELS,
                FRAMES_PER_PACKET as u32,
                SAMPLE_RATE,
                0,
            );
            init.set_timestamp_f64(self.timestamp);
            self.timestamp += PACKET_MICROS;
            let data = match AudioData::new(&init) {
                Ok(data) => data,
                Err(value) => {
                    Stats::increment(&self.output.stats.mic_encode_errors);
                    Stats::increment(&self.output.stats.mic_errors);
                    let api = error::api_from_js(
                        &value,
                        error::CAPTURE_FAILED,
                        "building microphone AudioData",
                    );
                    self.output.capture.set_error(api);
                    continue;
                }
            };
            let encoder = self.encoder.as_ref().expect("local encoder active");
            let result = encoder.encode(&data);
            observe_encoder(&self.output.stats, encoder.encode_queue_size(), false);
            data.close();
            if result.is_err() {
                Stats::increment(&self.output.stats.mic_encode_errors);
                Stats::increment(&self.output.stats.mic_errors);
                self.output.fatal.set(true);
                return;
            }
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

/// Releases a microphone stream and audio context on any early return from
/// `MicPipeline::start_inner`.
struct MicGuard {
    stream: MediaStream,
    context: RefCell<Option<AudioContext>>,
    armed: bool,
}

impl MicGuard {
    fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for MicGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        stop_tracks(&self.stream);
        if let Some(context) = self.context.borrow_mut().take() {
            let _ = context.close();
        }
    }
}
