// SPDX-License-Identifier: AGPL-3.0-only
//! Opus audio decode and playback with WebCodecs + Web Audio.
//!
//! Opus packets on the audio channel are complete, self-delimiting packets. The
//! decoder runs at 48 kHz stereo (the protocol's [`AudioFormat::opus`]); decoded
//! `AudioData` planes are copied into an `AudioBuffer` and scheduled with a
//! small lead time. Packets that fall more than a quarter second behind the
//! audio clock are dropped and counted so a stalled tab does not replay stale
//! audio.
//!
//! [`AudioFormat::opus`]: ozma_protocol::media::AudioFormat::opus

use std::cell::Cell;
use std::rc::Rc;

use wasm_bindgen::closure::Closure;
use wasm_bindgen::JsCast;
use web_sys::{
    AnalyserNode, AudioBufferSourceNode, AudioContext, AudioContextState, AudioData,
    AudioDataCopyToOptions, AudioDecoder, AudioDecoderConfig, AudioDecoderInit, AudioSampleFormat,
    EncodedAudioChunk, EncodedAudioChunkInit, EncodedAudioChunkType,
};

use crate::error;
use crate::stats::Stats;

/// Scheduling lead: start slightly in the future so the audio clock can serve
/// the first samples rather than underrunning immediately.
const LEAD_SECONDS: f64 = 0.060;

/// Drop audio that is further behind than this.
const MAX_BEHIND_SECONDS: f64 = 0.250;

/// Opus packets are commonly 20 ms. The protocol does not carry packet
/// duration, so the decoder timestamp is derived from a 20 ms increment; only
/// monotonicity matters to WebCodecs.
const OPUS_PACKET_MICROS: f64 = 20_000.0;

/// Refuse unexpectedly large decoder outputs before allocating plane buffers.
/// Normal Opus packets are 20 ms, so this leaves ample room for jitter while
/// bounding memory use if a browser decoder returns malformed metadata.
const MAX_AUDIO_FRAMES: u32 = 48_000;
/// Refuse malformed decoder metadata that would otherwise cause an
/// unbounded per-channel allocation/copy loop.
const MAX_AUDIO_CHANNELS: u32 = 32;

fn acceptable_audio_frames(frames: u32, channels: u32) -> bool {
    frames > 0 && channels > 0 && frames <= MAX_AUDIO_FRAMES && channels <= MAX_AUDIO_CHANNELS
}

fn audio_plane_bytes(frames: u32) -> Option<usize> {
    usize::try_from(frames)
        .ok()?
        .checked_mul(std::mem::size_of::<f32>())
}

pub struct AudioPipeline {
    context: AudioContext,
    analyser: AnalyserNode,
    decoder: AudioDecoder,
    config: AudioDecoderConfig,
    needs_configure: bool,
    error_flag: Rc<Cell<bool>>,
    stats: Rc<Stats>,
    timestamp_micros: f64,
    _output: Closure<dyn FnMut(AudioData)>,
    _error: Closure<dyn FnMut(wasm_bindgen::JsValue)>,
}

impl AudioPipeline {
    /// Create the decoder and audio graph.
    ///
    /// The `AudioContext` may start suspended because no user gesture has
    /// happened yet; [`AudioPipeline::resume`] is safe to call repeatedly and
    /// is also attempted on the first decoded packet.
    pub fn new(stats: Rc<Stats>) -> Result<Self, wasm_bindgen::JsValue> {
        let context = AudioContext::new().map_err(|value| {
            error::from_js(value, error::UNSUPPORTED, "creating the audio context")
        })?;
        let config = AudioDecoderConfig::new("opus", 2, 48_000);

        // The analyser sits between the scheduled playback sources and the
        // destination. It is only a measurement tap: it changes no samples and
        // its output is the same audio the destination receives.
        let analyser = context.create_analyser().map_err(|value| {
            error::from_js(value, error::UNSUPPORTED, "creating the audio analyser")
        })?;
        analyser.set_fft_size(1024);
        analyser.set_smoothing_time_constant(0.0);
        analyser
            .connect_with_audio_node(&context.destination())
            .map_err(|value| {
                error::from_js(value, error::UNSUPPORTED, "connecting the audio analyser")
            })?;

        let playback = Rc::new(Playback {
            context: context.clone(),
            stats: stats.clone(),
            analyser: analyser.clone(),
            next_start: Cell::new(0.0),
        });

        let output_context = playback.clone();
        let output = Closure::<dyn FnMut(AudioData)>::new(move |data: AudioData| {
            output_context.play(data);
        });

        let error_flag = Rc::new(Cell::new(false));
        let failure_flag = error_flag.clone();
        let on_error = Closure::<dyn FnMut(wasm_bindgen::JsValue)>::new(
            move |_error: wasm_bindgen::JsValue| {
                failure_flag.set(true);
            },
        );

        let init = AudioDecoderInit::new(
            on_error.as_ref().unchecked_ref(),
            output.as_ref().unchecked_ref(),
        );
        let decoder = AudioDecoder::new(&init).map_err(|value| {
            error::from_js(value, error::UNSUPPORTED, "creating the Opus decoder")
        })?;
        decoder.configure(&config).map_err(|value| {
            error::from_js(value, error::UNSUPPORTED, "configuring the Opus decoder")
        })?;

        Ok(Self {
            context,
            analyser,
            decoder,
            config,
            needs_configure: false,
            error_flag,
            stats,
            timestamp_micros: 0.0,
            _output: output,
            _error: on_error,
        })
    }

    /// Current playback RMS in the range 0..1.
    ///
    /// The analyser is after the scheduled decoded buffers, so this reports the
    /// node's audio as it is being played, not microphone input. A suspended or
    /// silent context reads as 0.
    pub fn level(&self) -> f64 {
        let mut samples = [0.0f32; 1024];
        self.analyser.get_float_time_domain_data(&mut samples);
        let sum: f64 = samples
            .iter()
            .map(|sample| f64::from(*sample) * f64::from(*sample))
            .sum();
        (sum / samples.len() as f64).sqrt().clamp(0.0, 1.0)
    }

    /// Resume a suspended audio context. Browsers require a user gesture, so
    /// call this from a pointer or key handler.
    pub fn resume(&self) -> Result<(), wasm_bindgen::JsValue> {
        if self.context.state() == AudioContextState::Suspended {
            let _ = self.context.resume().map_err(|value| {
                error::from_js(value, error::UNSUPPORTED, "resuming the audio context")
            })?;
        }
        Ok(())
    }

    pub fn is_suspended(&self) -> bool {
        self.context.state() == AudioContextState::Suspended
    }

    /// Close the audio context when the session ends.
    pub fn close(&self) {
        let _ = self.context.close();
    }

    /// Decode one complete Opus packet.
    pub fn push(&mut self, data: &[u8]) -> Result<(), wasm_bindgen::JsValue> {
        if data.is_empty() {
            return Ok(());
        }
        // A user gesture may already have happened; if not this is a no-op
        // until the demo calls resume() from a handler.
        if self.is_suspended() {
            let _ = self.context.resume();
        }
        if self.error_flag.replace(false) {
            self.stats
                .audio_errors
                .set(self.stats.audio_errors.get() + 1);
            let _ = self.decoder.reset();
            self.needs_configure = true;
        }
        if self.needs_configure {
            self.decoder.configure(&self.config).map_err(|value| {
                error::from_js(value, error::UNSUPPORTED, "reconfiguring the Opus decoder")
            })?;
            self.needs_configure = false;
        }

        let bytes = js_sys::Uint8Array::from(data);
        let init = EncodedAudioChunkInit::new(
            bytes.unchecked_ref::<js_sys::Object>(),
            0,
            EncodedAudioChunkType::Key,
        );
        init.set_timestamp_f64(self.timestamp_micros);
        self.timestamp_micros += OPUS_PACKET_MICROS;
        let chunk = EncodedAudioChunk::new(&init).map_err(|value| {
            error::from_js(value, error::UNSUPPORTED, "building an encoded audio chunk")
        })?;
        if let Err(value) = self.decoder.decode(&chunk) {
            self.stats
                .audio_errors
                .set(self.stats.audio_errors.get() + 1);
            let _ = self.decoder.reset();
            self.needs_configure = true;
            return Err(error::from_js(
                value,
                error::UNSUPPORTED,
                "decoding an Opus packet",
            ));
        }
        Ok(())
    }
}

/// Shared audio-clock state used by the output callback.
struct Playback {
    context: AudioContext,
    stats: Rc<Stats>,
    analyser: AnalyserNode,
    next_start: Cell<f64>,
}

impl Playback {
    fn play(&self, data: AudioData) {
        let frames = data.number_of_frames();
        let channels = data.number_of_channels().min(2);
        if !acceptable_audio_frames(frames, channels) {
            data.close();
            return;
        }
        let sample_rate = if data.sample_rate() > 0.0 {
            data.sample_rate()
        } else {
            48_000.0
        };
        let now = self.context.current_time();
        let lead = LEAD_SECONDS;
        let mut next_start = self.next_start.get();
        if next_start <= 0.0 {
            next_start = now + lead;
        }
        if now - next_start > MAX_BEHIND_SECONDS {
            // The tab was throttled or the decoder fell behind; discard rather
            // than burst stale packets.
            self.stats
                .audio_dropped
                .set(self.stats.audio_dropped.get() + 1);
            self.next_start.set(now + lead);
            data.close();
            return;
        }

        let buffer = match self.context.create_buffer(channels, frames, sample_rate) {
            Ok(buffer) => buffer,
            Err(_) => {
                self.stats
                    .audio_dropped
                    .set(self.stats.audio_dropped.get() + 1);
                data.close();
                return;
            }
        };

        for channel in 0..channels {
            let options = AudioDataCopyToOptions::new(channel);
            options.set_format(AudioSampleFormat::F32Planar);
            let Some(plane_bytes) = audio_plane_bytes(frames) else {
                self.stats
                    .audio_dropped
                    .set(self.stats.audio_dropped.get() + 1);
                data.close();
                return;
            };
            let mut raw = vec![0u8; plane_bytes];
            if data.copy_to_with_u8_slice(&mut raw, &options).is_err() {
                self.stats
                    .audio_dropped
                    .set(self.stats.audio_dropped.get() + 1);
                data.close();
                return;
            }
            let samples: Vec<f32> = (0..(raw.len() / 4))
                .map(|idx| {
                    let bytes = &raw[idx * 4..(idx + 1) * 4];
                    f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
                })
                .collect();
            let samples = js_sys::Float32Array::from(samples.as_slice());
            if buffer
                .copy_to_channel_with_f32_array(&samples, channel as i32)
                .is_err()
            {
                self.stats
                    .audio_dropped
                    .set(self.stats.audio_dropped.get() + 1);
                data.close();
                return;
            }
        }
        data.close();

        let source = match self.context.create_buffer_source() {
            Ok(source) => source,
            Err(_) => {
                self.stats
                    .audio_dropped
                    .set(self.stats.audio_dropped.get() + 1);
                return;
            }
        };
        if self
            .schedule(&source, &buffer, next_start, now, frames, sample_rate)
            .is_err()
        {
            self.stats
                .audio_dropped
                .set(self.stats.audio_dropped.get() + 1);
        }
    }

    fn schedule(
        &self,
        source: &AudioBufferSourceNode,
        buffer: &web_sys::AudioBuffer,
        next_start: f64,
        now: f64,
        frames: u32,
        sample_rate: f32,
    ) -> Result<(), wasm_bindgen::JsValue> {
        source.set_buffer(Some(buffer));
        source
            .connect_with_audio_node(&self.analyser)
            .map_err(|value| {
                error::from_js(value, error::UNSUPPORTED, "connecting the audio source")
            })?;
        let start = next_start.max(now + LEAD_SECONDS);
        source.start_with_when(start).map_err(|value| {
            error::from_js(value, error::UNSUPPORTED, "scheduling an audio buffer")
        })?;
        let end = start + f64::from(frames) / f64::from(sample_rate);
        self.next_start.set(end);
        // Report the scheduled playout end on the same `performance.now()`
        // clock the canvas uses. This is an observation, not a lip-sync
        // guarantee.
        let wall_now = performance_seconds();
        if wall_now > 0.0 {
            self.stats.audio_clock.set(wall_now + (end - now));
        }
        self.stats
            .audio_frames
            .set(self.stats.audio_frames.get() + 1);
        Ok(())
    }
}

/// `performance.now()` in seconds, or 0 when no window is available.
pub(crate) fn performance_seconds() -> f64 {
    web_sys::window()
        .and_then(|window| window.performance())
        .map(|performance| performance.now() / 1000.0)
        .unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::{acceptable_audio_frames, MAX_AUDIO_CHANNELS, MAX_AUDIO_FRAMES};

    #[test]
    fn decoder_frame_limit_rejects_empty_and_oversized_output() {
        assert!(!acceptable_audio_frames(0, 2));
        assert!(!acceptable_audio_frames(1, 0));
        assert!(acceptable_audio_frames(MAX_AUDIO_FRAMES, 2));
        assert!(!acceptable_audio_frames(MAX_AUDIO_FRAMES + 1, 2));
        assert!(acceptable_audio_frames(1, MAX_AUDIO_CHANNELS));
        assert!(!acceptable_audio_frames(1, MAX_AUDIO_CHANNELS + 1));
    }

    #[test]
    fn audio_plane_bytes_checks_conversion_and_multiplication() {
        assert_eq!(super::audio_plane_bytes(48_000), Some(48_000 * 4));
        if usize::BITS < u32::BITS {
            assert!(super::audio_plane_bytes(u32::MAX).is_none());
        }
    }
}
