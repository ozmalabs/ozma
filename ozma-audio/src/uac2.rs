// SPDX-License-Identifier: AGPL-3.0-only
//! Real ALSA and PipeWire adapters for the UAC2 isochronous bridge.
//!
//! The bridge core in `ozma-usb` deliberately knows nothing about sound
//! servers. This module supplies the two traits it needs:
//!
//! * [`AlsaUac2Sink`] consumes host→device (USB OUT) playback PCM into an ALSA
//!   playback PCM, or a [`PipeWireUac2Sink`] when the graph is the better
//!   target.
//! * [`AlsaUac2Source`] pulls device→host (USB IN) capture PCM from an ALSA
//!   capture PCM, or a [`PipeWireUac2Source`] when a graph source is already
//!   open.
//!
//! Both directions use the bridge's [`Uac2PcmFormat`] verbatim. The ALSA
//! device is asked for that exact rate, channel count, and packed sample width;
//! a nearest-match negotiation is rejected as [`UsbError::Uac2Format`] instead
//! of silently resampling or reinterpreting samples. PipeWire only delivers
//! interleaved `i16`, so the PipeWire adapters accept `S16` formats and reject
//! anything wider.
//!
//! # Non-blocking and bounded
//!
//! ALSA PCMs are opened in non-blocking mode. `EAGAIN` is reported as a zero
//! byte transfer, which the bridge already treats as backpressure (sink) or an
//! underrun (source). Short writes and reads are returned as-is and counted in
//! the adapter statistics handle. Errors never turn into a silent success.
//!
//! The [`Uac2PcmWriter`]/[`Uac2PcmReader`] traits and their factories are
//! public so default tests can exercise every adapter path with deterministic
//! fake devices. Real ALSA access is confined to `AlsaPcmFactory` and the
//! env-gated integration test.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};

#[cfg(target_os = "linux")]
use alsa::{
    pcm::{Access, Format, Frames, HwParams, PCM},
    Direction, ValueOr,
};
use async_trait::async_trait;
use ozma_protocol::Codec;
use ozma_usb::{
    Uac2AudioSink, Uac2AudioSource, Uac2PcmFormat, Uac2SampleSize, UsbError, UAC2_CAPTURE_ENDPOINT,
    UAC2_PLAYBACK_ENDPOINT,
};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use crate::error::AudioError;
use crate::frame::{AudioFormat, AudioFrame};
use crate::traits::AudioSource;

/// Default ALSA period in frames (about 21 ms at 48 kHz).
#[cfg(target_os = "linux")]
pub const UAC2_DEFAULT_PERIOD_FRAMES: u32 = 1_024;
/// Default ALSA ring length in periods.
#[cfg(target_os = "linux")]
pub const UAC2_DEFAULT_BUFFER_PERIODS: u32 = 4;

/// Configuration for an ALSA-backed UAC2 sink or source.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg(target_os = "linux")]
pub struct AlsaUac2Config {
    /// ALSA PCM name, for example `default`, `hw:1,0`, or `plug:default`.
    pub device: String,
    /// Exact interleaved PCM format the bridge requires.
    pub format: Uac2PcmFormat,
    /// ALSA period size in frames.
    pub period_frames: u32,
    /// ALSA ring buffer length in periods.
    pub buffer_periods: u32,
}

#[cfg(target_os = "linux")]
impl AlsaUac2Config {
    /// Config for an exact format.
    pub fn new(device: impl Into<String>, format: Uac2PcmFormat) -> Self {
        Self {
            device: device.into(),
            format,
            period_frames: UAC2_DEFAULT_PERIOD_FRAMES,
            buffer_periods: UAC2_DEFAULT_BUFFER_PERIODS,
        }
    }

    /// Config for a device at the canonical 48 kHz stereo S16 format.
    pub fn for_device(device: impl Into<String>) -> Self {
        Self::new(
            device,
            Uac2PcmFormat {
                sample_rate: 48_000,
                channels: 2,
                sample_size: Uac2SampleSize::S16,
            },
        )
    }

    /// Validate the device name, format, and period sizes.
    pub fn validate(&self) -> Result<(), UsbError> {
        self.format.validate()?;
        if self.device.trim().is_empty() {
            return Err(UsbError::Uac2Endpoint {
                address: UAC2_PLAYBACK_ENDPOINT,
                operation: "open",
                reason: "ALSA device name must not be empty".to_owned(),
            });
        }
        if self.period_frames == 0 || self.buffer_periods == 0 {
            return Err(UsbError::Uac2Format {
                reason: "ALSA period and buffer periods must be non-zero".to_owned(),
            });
        }
        if self
            .period_frames
            .checked_mul(self.buffer_periods)
            .is_none()
        {
            return Err(UsbError::Uac2Format {
                reason: "ALSA period and buffer sizes overflow".to_owned(),
            });
        }
        Ok(())
    }
}

/// Counters maintained by a UAC2 playback sink adapter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Uac2SinkStats {
    /// Calls into the underlying writer.
    pub write_calls: u64,
    /// PCM bytes accepted by the device.
    pub bytes_written: u64,
    /// Whole interleaved frames accepted by the device.
    pub frames_written: u64,
    /// Writes where the device accepted fewer bytes than offered.
    pub short_writes: u64,
    /// Writes that made no progress (`EAGAIN`, full queue).
    pub backpressure: u64,
    /// Device/format errors observed by the adapter.
    pub device_errors: u64,
    /// Successful flushes.
    pub flushes: u64,
}

/// Counters maintained by a UAC2 capture source adapter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Uac2SourceStats {
    /// Calls into the underlying reader.
    pub read_calls: u64,
    /// PCM bytes produced by the device.
    pub bytes_read: u64,
    /// Whole interleaved frames produced by the device.
    pub frames_read: u64,
    /// Reads where the device produced fewer bytes than requested.
    pub short_reads: u64,
    /// Reads that made no progress (`EAGAIN`, no PipeWire frame).
    pub underruns: u64,
    /// Device/format errors observed by the adapter.
    pub device_errors: u64,
    /// Successful flushes.
    pub flushes: u64,
}

/// Shared snapshot handle for a [`AlsaUac2Sink`].
#[derive(Clone, Debug, Default)]
pub struct Uac2SinkHandle {
    stats: Arc<Mutex<Uac2SinkStats>>,
}

impl Uac2SinkHandle {
    /// Current counters.
    pub fn stats(&self) -> Uac2SinkStats {
        *lock(&self.stats)
    }
}

/// Shared snapshot handle for a [`AlsaUac2Source`].
#[derive(Clone, Debug, Default)]
pub struct Uac2SourceHandle {
    stats: Arc<Mutex<Uac2SourceStats>>,
}

impl Uac2SourceHandle {
    /// Current counters.
    pub fn stats(&self) -> Uac2SourceStats {
        *lock(&self.stats)
    }
}

/// Byte-oriented playback device used by [`AlsaUac2Sink`].
///
/// A returned length must be a whole number of interleaved frames. Returning
/// `Ok(0)` is backpressure, not success.
#[cfg(target_os = "linux")]
pub trait Uac2PcmWriter: Send {
    /// Write interleaved PCM, returning the accepted byte count.
    fn write(&mut self, pcm: &[u8]) -> Result<usize, UsbError>;
    /// Flush/reset the device. Must be idempotent.
    fn flush(&mut self) -> Result<(), UsbError>;
    /// Human-readable device label for errors and logs.
    fn label(&self) -> &str;
}

/// Byte-oriented capture device used by [`AlsaUac2Source`].
#[cfg(target_os = "linux")]
pub trait Uac2PcmReader: Send {
    /// Read up to `pcm.len()` bytes, returning the produced count.
    fn read(&mut self, pcm: &mut [u8]) -> Result<usize, UsbError>;
    /// Flush/reset the device. Must be idempotent.
    fn flush(&mut self) -> Result<(), UsbError>;
    /// Human-readable device label for errors and logs.
    fn label(&self) -> &str;
}

/// Factory for ALSA playback PCMs.
#[cfg(target_os = "linux")]
pub trait Uac2PcmWriterFactory: Send + Sync {
    /// Open a playback device.
    fn open(&self, config: &AlsaUac2Config) -> Result<Box<dyn Uac2PcmWriter>, UsbError>;
}

/// Factory for ALSA capture PCMs.
#[cfg(target_os = "linux")]
pub trait Uac2PcmReaderFactory: Send + Sync {
    /// Open a capture device.
    fn open(&self, config: &AlsaUac2Config) -> Result<Box<dyn Uac2PcmReader>, UsbError>;
}

/// The production ALSA factory.
#[derive(Clone, Copy, Debug, Default)]
#[cfg(target_os = "linux")]
pub struct AlsaPcmFactory;

#[cfg(target_os = "linux")]
impl Uac2PcmWriterFactory for AlsaPcmFactory {
    fn open(&self, config: &AlsaUac2Config) -> Result<Box<dyn Uac2PcmWriter>, UsbError> {
        AlsaPcmWriter::open(config).map(|writer| Box::new(writer) as Box<dyn Uac2PcmWriter>)
    }
}

#[cfg(target_os = "linux")]
impl Uac2PcmReaderFactory for AlsaPcmFactory {
    fn open(&self, config: &AlsaUac2Config) -> Result<Box<dyn Uac2PcmReader>, UsbError> {
        AlsaPcmReader::open(config).map(|reader| Box::new(reader) as Box<dyn Uac2PcmReader>)
    }
}

/// ALSA playback adapter implementing [`Uac2AudioSink`].
#[cfg(target_os = "linux")]
pub struct AlsaUac2Sink {
    format: Uac2PcmFormat,
    io: Box<dyn Uac2PcmWriter>,
    stats: Arc<Mutex<Uac2SinkStats>>,
}

#[cfg(target_os = "linux")]
impl std::fmt::Debug for AlsaUac2Sink {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AlsaUac2Sink")
            .field("format", &self.format)
            .field("device", &self.io.label())
            .field("stats", &self.handle().stats())
            .finish()
    }
}

#[cfg(target_os = "linux")]
impl AlsaUac2Sink {
    /// Open a real ALSA playback device with [`AlsaPcmFactory`].
    pub fn open(config: AlsaUac2Config) -> Result<Self, UsbError> {
        Self::open_with(config, &AlsaPcmFactory)
    }

    /// Open with an injected factory. Default tests use a fake factory so no
    /// ALSA device is touched.
    pub fn open_with(
        config: AlsaUac2Config,
        factory: &dyn Uac2PcmWriterFactory,
    ) -> Result<Self, UsbError> {
        config.validate()?;
        let io = factory.open(&config)?;
        Ok(Self::with_io(config.format, io))
    }

    /// Wrap an already-open writer. Used by tests and by embedders that own
    /// their own PCM handle.
    pub fn with_io(format: Uac2PcmFormat, io: Box<dyn Uac2PcmWriter>) -> Self {
        Self {
            format,
            io,
            stats: Arc::new(Mutex::new(Uac2SinkStats::default())),
        }
    }

    /// Shared counters.
    pub fn handle(&self) -> Uac2SinkHandle {
        Uac2SinkHandle {
            stats: Arc::clone(&self.stats),
        }
    }

    /// Device label behind this sink.
    pub fn device(&self) -> &str {
        self.io.label()
    }
}

#[cfg(target_os = "linux")]
impl Uac2AudioSink for AlsaUac2Sink {
    fn format(&self) -> Uac2PcmFormat {
        self.format
    }

    fn write(&mut self, pcm: &[u8]) -> Result<usize, UsbError> {
        if pcm.is_empty() {
            return Ok(0);
        }
        let frame_bytes = self.format.frame_bytes();
        if !pcm.len().is_multiple_of(frame_bytes) {
            let error = UsbError::Uac2Format {
                reason: format!(
                    "playback buffer of {} bytes is not frame-aligned ({frame_bytes} bytes/frame)",
                    pcm.len()
                ),
            };
            lock(&self.stats).device_errors += 1;
            return Err(error);
        }

        let result = {
            let mut stats = lock(&self.stats);
            stats.write_calls += 1;
            self.io.write(pcm)
        };
        match result {
            Ok(written) => {
                let mut stats = lock(&self.stats);
                if written > pcm.len() || written % frame_bytes != 0 {
                    stats.device_errors += 1;
                    return Err(UsbError::Uac2Format {
                        reason: format!(
                            "playback device accepted {written} bytes, not whole {frame_bytes}-byte frames"
                        ),
                    });
                }
                if written == 0 {
                    stats.backpressure += 1;
                } else {
                    stats.bytes_written += written as u64;
                    stats.frames_written += (written / frame_bytes) as u64;
                    if written < pcm.len() {
                        stats.short_writes += 1;
                    }
                }
                Ok(written)
            }
            Err(error) => {
                lock(&self.stats).device_errors += 1;
                Err(error)
            }
        }
    }

    fn flush(&mut self) -> Result<(), UsbError> {
        match self.io.flush() {
            Ok(()) => {
                lock(&self.stats).flushes += 1;
                Ok(())
            }
            Err(error) => {
                lock(&self.stats).device_errors += 1;
                Err(error)
            }
        }
    }
}

/// ALSA capture adapter implementing [`Uac2AudioSource`].
#[cfg(target_os = "linux")]
pub struct AlsaUac2Source {
    format: Uac2PcmFormat,
    io: Box<dyn Uac2PcmReader>,
    stats: Arc<Mutex<Uac2SourceStats>>,
}

#[cfg(target_os = "linux")]
impl std::fmt::Debug for AlsaUac2Source {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AlsaUac2Source")
            .field("format", &self.format)
            .field("device", &self.io.label())
            .field("stats", &self.handle().stats())
            .finish()
    }
}

#[cfg(target_os = "linux")]
impl AlsaUac2Source {
    /// Open a real ALSA capture device with [`AlsaPcmFactory`].
    pub fn open(config: AlsaUac2Config) -> Result<Self, UsbError> {
        Self::open_with(config, &AlsaPcmFactory)
    }

    /// Open with an injected factory.
    pub fn open_with(
        config: AlsaUac2Config,
        factory: &dyn Uac2PcmReaderFactory,
    ) -> Result<Self, UsbError> {
        config.validate()?;
        let io = factory.open(&config)?;
        Ok(Self::with_io(config.format, io))
    }

    /// Wrap an already-open reader.
    pub fn with_io(format: Uac2PcmFormat, io: Box<dyn Uac2PcmReader>) -> Self {
        Self {
            format,
            io,
            stats: Arc::new(Mutex::new(Uac2SourceStats::default())),
        }
    }

    /// Shared counters.
    pub fn handle(&self) -> Uac2SourceHandle {
        Uac2SourceHandle {
            stats: Arc::clone(&self.stats),
        }
    }

    /// Device label behind this source.
    pub fn device(&self) -> &str {
        self.io.label()
    }
}

#[cfg(target_os = "linux")]
impl Uac2AudioSource for AlsaUac2Source {
    fn format(&self) -> Uac2PcmFormat {
        self.format
    }

    fn read(&mut self, pcm: &mut [u8]) -> Result<usize, UsbError> {
        if pcm.is_empty() {
            return Ok(0);
        }
        let frame_bytes = self.format.frame_bytes();
        if !pcm.len().is_multiple_of(frame_bytes) {
            let error = UsbError::Uac2Format {
                reason: format!(
                    "capture request of {} bytes is not frame-aligned ({frame_bytes} bytes/frame)",
                    pcm.len()
                ),
            };
            lock(&self.stats).device_errors += 1;
            return Err(error);
        }

        let result = {
            let mut stats = lock(&self.stats);
            stats.read_calls += 1;
            self.io.read(pcm)
        };
        match result {
            Ok(read) => {
                let mut stats = lock(&self.stats);
                if read > pcm.len() || read % frame_bytes != 0 {
                    stats.device_errors += 1;
                    return Err(UsbError::Uac2Format {
                        reason: format!(
                            "capture device produced {read} bytes, not whole {frame_bytes}-byte frames"
                        ),
                    });
                }
                if read == 0 {
                    stats.underruns += 1;
                } else {
                    stats.bytes_read += read as u64;
                    stats.frames_read += (read / frame_bytes) as u64;
                    if read < pcm.len() {
                        stats.short_reads += 1;
                    }
                }
                Ok(read)
            }
            Err(error) => {
                lock(&self.stats).device_errors += 1;
                Err(error)
            }
        }
    }

    fn flush(&mut self) -> Result<(), UsbError> {
        match self.io.flush() {
            Ok(()) => {
                lock(&self.stats).flushes += 1;
                Ok(())
            }
            Err(error) => {
                lock(&self.stats).device_errors += 1;
                Err(error)
            }
        }
    }
}

/// Native PipeWire playback adapter implementing [`Uac2AudioSink`].
#[cfg(target_os = "linux")]
pub struct PipeWireUac2Sink {
    format: Uac2PcmFormat,
    sink: ozma_pipewire::PipeWireAudioSink,
    stats: Arc<Mutex<Uac2SinkStats>>,
}

#[cfg(target_os = "linux")]
impl std::fmt::Debug for PipeWireUac2Sink {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PipeWireUac2Sink")
            .field("format", &self.format)
            .field("stats", &self.handle().stats())
            .finish()
    }
}

#[cfg(target_os = "linux")]
impl PipeWireUac2Sink {
    /// Open a PipeWire playback stream for an `S16` UAC2 format.
    pub async fn open(
        format: Uac2PcmFormat,
        config: ozma_pipewire::SinkConfig,
    ) -> Result<Self, UsbError> {
        let sink = ozma_pipewire::PipeWireAudioSink::new(config)
            .await
            .map_err(|error| pipewire_error(UAC2_PLAYBACK_ENDPOINT, "open", error))?;
        Self::from_sink(format, sink)
    }

    /// Wrap an already-open PipeWire sink.
    pub fn from_sink(
        format: Uac2PcmFormat,
        sink: ozma_pipewire::PipeWireAudioSink,
    ) -> Result<Self, UsbError> {
        validate_pipewire_format(format)?;
        let negotiated = sink.negotiated_format();
        if negotiated.sample_rate != format.sample_rate
            || negotiated.channels != u16::from(format.channels)
        {
            return Err(UsbError::Uac2Format {
                reason: format!(
                    "PipeWire negotiated {} Hz / {} ch, but the bridge requires {} Hz / {} ch",
                    negotiated.sample_rate,
                    negotiated.channels,
                    format.sample_rate,
                    format.channels
                ),
            });
        }
        Ok(Self {
            format,
            sink,
            stats: Arc::new(Mutex::new(Uac2SinkStats::default())),
        })
    }

    /// Shared counters.
    pub fn handle(&self) -> Uac2SinkHandle {
        Uac2SinkHandle {
            stats: Arc::clone(&self.stats),
        }
    }
}

#[cfg(target_os = "linux")]
impl Uac2AudioSink for PipeWireUac2Sink {
    fn format(&self) -> Uac2PcmFormat {
        self.format
    }

    fn write(&mut self, pcm: &[u8]) -> Result<usize, UsbError> {
        if pcm.is_empty() {
            return Ok(0);
        }
        let frame_bytes = self.format.frame_bytes();
        if !pcm.len().is_multiple_of(frame_bytes) {
            lock(&self.stats).device_errors += 1;
            return Err(UsbError::Uac2Format {
                reason: format!(
                    "playback buffer of {} bytes is not frame-aligned ({frame_bytes} bytes/frame)",
                    pcm.len()
                ),
            });
        }
        if let Some(error) = self.sink.take_error() {
            lock(&self.stats).device_errors += 1;
            return Err(pipewire_error(UAC2_PLAYBACK_ENDPOINT, "write", error));
        }

        let channels = usize::from(self.format.channels);
        let available_samples = self
            .sink
            .queue_capacity()
            .saturating_sub(self.sink.queued_samples());
        let available_frames = available_samples / channels;
        let offered_frames = pcm.len() / frame_bytes;
        let frames = available_frames.min(offered_frames);
        let mut stats = lock(&self.stats);
        stats.write_calls += 1;
        if frames == 0 {
            stats.backpressure += 1;
            return Ok(0);
        }

        let bytes = frames * frame_bytes;
        let samples: Vec<i16> = (0..(bytes / 2))
            .map(|idx| i16::from_le_bytes([pcm[idx * 2], pcm[idx * 2 + 1]]))
            .collect();
        match self.sink.write_all(&samples) {
            Ok(()) => {
                stats.bytes_written += bytes as u64;
                stats.frames_written += frames as u64;
                if bytes < pcm.len() {
                    stats.short_writes += 1;
                }
                Ok(bytes)
            }
            Err(ozma_pipewire::PipeWireError::QueueFull { .. }) => {
                stats.backpressure += 1;
                Ok(0)
            }
            Err(error) => {
                stats.device_errors += 1;
                Err(pipewire_error(UAC2_PLAYBACK_ENDPOINT, "write", error))
            }
        }
    }

    fn flush(&mut self) -> Result<(), UsbError> {
        match self.sink.flush() {
            Ok(()) => {
                lock(&self.stats).flushes += 1;
                Ok(())
            }
            Err(error) => {
                lock(&self.stats).device_errors += 1;
                Err(pipewire_error(UAC2_PLAYBACK_ENDPOINT, "flush", error))
            }
        }
    }
}

/// Native PipeWire capture adapter implementing [`Uac2AudioSource`].
#[cfg(target_os = "linux")]
pub struct PipeWireUac2Source {
    format: Uac2PcmFormat,
    source: ozma_pipewire::PipeWireAudioSource,
    pending: Vec<u8>,
    stats: Arc<Mutex<Uac2SourceStats>>,
}

#[cfg(target_os = "linux")]
impl std::fmt::Debug for PipeWireUac2Source {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PipeWireUac2Source")
            .field("format", &self.format)
            .field("pending_bytes", &self.pending.len())
            .field("stats", &self.handle().stats())
            .finish()
    }
}

#[cfg(target_os = "linux")]
impl PipeWireUac2Source {
    /// Wrap an already-open PipeWire capture stream.
    ///
    /// `PipeWireAudioSource::new` is async; construct it in the async caller and
    /// hand it here. Reads are then non-blocking via `try_next_frame`.
    pub fn from_source(
        format: Uac2PcmFormat,
        source: ozma_pipewire::PipeWireAudioSource,
    ) -> Result<Self, UsbError> {
        validate_pipewire_format(format)?;
        let negotiated = source.negotiated_format();
        if negotiated.sample_rate != format.sample_rate
            || negotiated.channels != u16::from(format.channels)
        {
            return Err(UsbError::Uac2Format {
                reason: format!(
                    "PipeWire negotiated {} Hz / {} ch, but the bridge requires {} Hz / {} ch",
                    negotiated.sample_rate,
                    negotiated.channels,
                    format.sample_rate,
                    format.channels
                ),
            });
        }
        Ok(Self {
            format,
            source,
            pending: Vec::new(),
            stats: Arc::new(Mutex::new(Uac2SourceStats::default())),
        })
    }

    /// Shared counters.
    pub fn handle(&self) -> Uac2SourceHandle {
        Uac2SourceHandle {
            stats: Arc::clone(&self.stats),
        }
    }

    /// Native PipeWire capture counters, including frames dropped by its own
    /// bounded queue.
    pub fn pipewire_stats(&self) -> ozma_pipewire::CaptureStats {
        self.source.stats()
    }
}

#[cfg(target_os = "linux")]
impl Uac2AudioSource for PipeWireUac2Source {
    fn format(&self) -> Uac2PcmFormat {
        self.format
    }

    fn read(&mut self, pcm: &mut [u8]) -> Result<usize, UsbError> {
        if pcm.is_empty() {
            return Ok(0);
        }
        let frame_bytes = self.format.frame_bytes();
        if !pcm.len().is_multiple_of(frame_bytes) {
            lock(&self.stats).device_errors += 1;
            return Err(UsbError::Uac2Format {
                reason: format!(
                    "capture request of {} bytes is not frame-aligned ({frame_bytes} bytes/frame)",
                    pcm.len()
                ),
            });
        }

        if self.pending.is_empty() {
            match self.source.try_next_frame() {
                Ok(Some(frame)) => {
                    if frame.sample_rate != self.format.sample_rate
                        || frame.channels != u16::from(self.format.channels)
                    {
                        lock(&self.stats).device_errors += 1;
                        return Err(UsbError::Uac2Format {
                            reason: format!(
                                "PipeWire frame is {} Hz / {} ch, but the bridge requires {} Hz / {} ch",
                                frame.sample_rate,
                                frame.channels,
                                self.format.sample_rate,
                                self.format.channels
                            ),
                        });
                    }
                    self.pending.reserve(frame.samples.len() * 2);
                    for sample in frame.samples {
                        self.pending.extend_from_slice(&sample.to_le_bytes());
                    }
                }
                Ok(None) => {
                    let mut stats = lock(&self.stats);
                    stats.read_calls += 1;
                    stats.underruns += 1;
                    return Ok(0);
                }
                Err(error) => {
                    lock(&self.stats).device_errors += 1;
                    return Err(pipewire_error(UAC2_CAPTURE_ENDPOINT, "read", error));
                }
            }
        }

        let frames = (pcm.len().min(self.pending.len())) / frame_bytes;
        let mut stats = lock(&self.stats);
        stats.read_calls += 1;
        if frames == 0 {
            stats.underruns += 1;
            return Ok(0);
        }
        let read = frames * frame_bytes;
        pcm[..read].copy_from_slice(&self.pending[..read]);
        self.pending.drain(..read);
        stats.bytes_read += read as u64;
        stats.frames_read += frames as u64;
        if read < pcm.len() {
            stats.short_reads += 1;
        }
        Ok(read)
    }

    fn flush(&mut self) -> Result<(), UsbError> {
        self.pending.clear();
        lock(&self.stats).flushes += 1;
        Ok(())
    }
}

/// How [`Uac2AudioRing`] handles writes when the bounded ring is full.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Uac2RingOverflowPolicy {
    /// Evict the oldest buffered frames so the newest audio is kept.
    #[default]
    DropOldest,
    /// Refuse or short-write when full so the caller applies backpressure.
    Backpressure,
}

/// Cumulative counters for a [`Uac2AudioRing`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Uac2RingStats {
    /// PCM bytes pushed into the ring.
    pub bytes_pushed: u64,
    /// Whole interleaved frames pushed into the ring.
    pub frames_pushed: u64,
    /// PCM bytes popped from the ring.
    pub bytes_popped: u64,
    /// Whole interleaved frames popped from the ring.
    pub frames_popped: u64,
    /// PCM bytes dropped due to ring overflow.
    pub dropped_bytes: u64,
    /// Whole interleaved frames dropped due to ring overflow.
    pub dropped_frames: u64,
    /// Ring full / overflow events observed.
    pub overrun_events: u64,
    /// Empty-ring read attempts observed.
    pub underrun_events: u64,
    /// Reads that returned fewer bytes than requested.
    pub short_reads: u64,
    /// Flush calls observed.
    pub flushes: u64,
}

#[derive(Debug)]
struct Uac2RingState {
    buffer: VecDeque<u8>,
    stats: Uac2RingStats,
    closed: bool,
}

/// Bounded, frame-aligned PCM ring bridging `ozma-usb` [`Uac2Bridge`]
/// endpoints and `ozma-audio` [`AudioFrame`] / [`AudioSource`] pipelines.
#[derive(Clone, Debug)]
pub struct Uac2AudioRing {
    format: Uac2PcmFormat,
    capacity_bytes: usize,
    overflow_policy: Uac2RingOverflowPolicy,
    state: Arc<Mutex<Uac2RingState>>,
    notify: Arc<Notify>,
}

impl Uac2AudioRing {
    /// Build a bounded, frame-aligned PCM ring.
    pub fn new(
        format: Uac2PcmFormat,
        capacity_bytes: usize,
        overflow_policy: Uac2RingOverflowPolicy,
    ) -> Result<Self, UsbError> {
        format.validate()?;
        let frame_bytes = format.frame_bytes();
        let aligned_capacity = (capacity_bytes / frame_bytes) * frame_bytes;
        if aligned_capacity < frame_bytes {
            return Err(UsbError::Uac2Overflow {
                buffer: "ozma-audio uac2 ring",
                limit: capacity_bytes,
                requested: frame_bytes,
            });
        }
        Ok(Self {
            format,
            capacity_bytes: aligned_capacity,
            overflow_policy,
            state: Arc::new(Mutex::new(Uac2RingState {
                buffer: VecDeque::with_capacity(aligned_capacity),
                stats: Uac2RingStats::default(),
                closed: false,
            })),
            notify: Arc::new(Notify::new()),
        })
    }

    /// Native interleaved PCM format of this ring.
    pub fn format(&self) -> Uac2PcmFormat {
        self.format
    }

    /// Frame-aligned capacity in bytes.
    pub fn capacity_bytes(&self) -> usize {
        self.capacity_bytes
    }

    /// Overflow policy configured for this ring.
    pub fn overflow_policy(&self) -> Uac2RingOverflowPolicy {
        self.overflow_policy
    }

    /// Buffered bytes currently available to read.
    pub fn available_bytes(&self) -> usize {
        lock(&self.state).buffer.len()
    }

    /// Buffered whole interleaved frames currently available to read.
    pub fn available_frames(&self) -> usize {
        self.available_bytes() / self.format.frame_bytes()
    }

    /// Cumulative ring statistics.
    pub fn stats(&self) -> Uac2RingStats {
        lock(&self.state).stats
    }

    /// Whether the ring has been closed.
    pub fn is_closed(&self) -> bool {
        lock(&self.state).closed
    }

    /// Push frame-aligned interleaved PCM bytes into the ring.
    pub fn push_pcm(&self, pcm: &[u8]) -> Result<usize, UsbError> {
        let frame_bytes = self.format.frame_bytes();
        if !pcm.len().is_multiple_of(frame_bytes) {
            return Err(UsbError::Uac2Format {
                reason: format!(
                    "PCM buffer of {} bytes is not frame-aligned ({frame_bytes} bytes/frame)",
                    pcm.len()
                ),
            });
        }
        if pcm.is_empty() {
            return Ok(0);
        }

        let mut guard = lock(&self.state);
        if guard.closed {
            return Err(UsbError::Uac2Endpoint {
                address: UAC2_PLAYBACK_ENDPOINT,
                operation: "write",
                reason: "audio ring is closed".to_owned(),
            });
        }

        let accepted = match self.overflow_policy {
            Uac2RingOverflowPolicy::DropOldest => {
                let mut incoming = pcm;
                let mut dropped = 0usize;
                if incoming.len() > self.capacity_bytes {
                    let excess = incoming.len() - self.capacity_bytes;
                    let excess_aligned = excess.div_ceil(frame_bytes) * frame_bytes;
                    let drop_prefix = excess_aligned.min(incoming.len());
                    dropped += drop_prefix;
                    incoming = &incoming[drop_prefix..];
                }
                let free = self.capacity_bytes.saturating_sub(guard.buffer.len());
                if incoming.len() > free {
                    let discard = (incoming.len() - free).min(guard.buffer.len());
                    let discard_aligned = discard.div_ceil(frame_bytes) * frame_bytes;
                    let drain_len = discard_aligned.min(guard.buffer.len());
                    guard.buffer.drain(..drain_len);
                    dropped += drain_len;
                }
                guard.buffer.extend(incoming);
                if dropped > 0 {
                    guard.stats.overrun_events += 1;
                    guard.stats.dropped_bytes += dropped as u64;
                    guard.stats.dropped_frames += (dropped / frame_bytes) as u64;
                }
                guard.stats.bytes_pushed += incoming.len() as u64;
                guard.stats.frames_pushed += (incoming.len() / frame_bytes) as u64;
                incoming.len()
            }
            Uac2RingOverflowPolicy::Backpressure => {
                let free = self.capacity_bytes.saturating_sub(guard.buffer.len());
                let writable = (free / frame_bytes) * frame_bytes;
                let written = pcm.len().min(writable);
                if written < pcm.len() {
                    guard.stats.overrun_events += 1;
                }
                if written > 0 {
                    guard.buffer.extend(&pcm[..written]);
                    guard.stats.bytes_pushed += written as u64;
                    guard.stats.frames_pushed += (written / frame_bytes) as u64;
                }
                written
            }
        };

        drop(guard);
        if accepted > 0 {
            self.notify.notify_waiters();
        }
        Ok(accepted)
    }

    /// Pop up to `dst.len()` frame-aligned interleaved PCM bytes from the ring.
    pub fn pop_pcm(&self, dst: &mut [u8]) -> Result<usize, UsbError> {
        let frame_bytes = self.format.frame_bytes();
        if !dst.len().is_multiple_of(frame_bytes) {
            return Err(UsbError::Uac2Format {
                reason: format!(
                    "PCM read buffer of {} bytes is not frame-aligned ({frame_bytes} bytes/frame)",
                    dst.len()
                ),
            });
        }
        if dst.is_empty() {
            return Ok(0);
        }

        let mut guard = lock(&self.state);
        if guard.buffer.is_empty() {
            guard.stats.underrun_events += 1;
            return Ok(0);
        }

        let available = (guard.buffer.len() / frame_bytes) * frame_bytes;
        let to_read = dst.len().min(available);
        for slot in &mut dst[..to_read] {
            *slot = guard
                .buffer
                .pop_front()
                .expect("available length was checked against buffer");
        }
        guard.stats.bytes_popped += to_read as u64;
        guard.stats.frames_popped += (to_read / frame_bytes) as u64;
        if to_read < dst.len() {
            guard.stats.short_reads += 1;
        }
        Ok(to_read)
    }

    /// Encode and push an [`AudioFrame`] into the ring, validating sample rate
    /// and channel count without implicit resampling or downmixing.
    pub fn push_frame(&self, frame: &AudioFrame) -> Result<usize, AudioError> {
        if frame.sample_rate != self.format.sample_rate || frame.channels != self.format.channels {
            return Err(AudioError::FormatMismatch {
                expected: format!("{} Hz {} ch", self.format.sample_rate, self.format.channels),
                actual: format!("{} Hz {} ch", frame.sample_rate, frame.channels),
            });
        }
        if frame.samples.is_empty()
            || !frame
                .samples
                .len()
                .is_multiple_of(usize::from(frame.channels))
        {
            return Err(AudioError::InvalidFrame(
                "audio frame must contain a non-zero whole number of interleaved frames".to_owned(),
            ));
        }

        let pcm_capacity =
            checked_pcm_capacity(frame.samples.len(), self.format.sample_size.bytes())?;
        let mut pcm = Vec::with_capacity(pcm_capacity);
        for &sample in &frame.samples {
            match self.format.sample_size {
                Uac2SampleSize::S16 => pcm.extend_from_slice(&sample.to_le_bytes()),
                Uac2SampleSize::S24 => {
                    let bytes = (i32::from(sample) << 8).to_le_bytes();
                    pcm.extend_from_slice(&bytes[..3]);
                }
                Uac2SampleSize::S32 => {
                    let bytes = (i32::from(sample) << 16).to_le_bytes();
                    pcm.extend_from_slice(&bytes);
                }
            }
        }

        self.push_pcm(&pcm).map_err(|error| AudioError::Capture {
            device: "uac2-ring".to_owned(),
            message: error.to_string(),
        })
    }

    /// Pop up to `frames_per_channel` frames as an [`AudioFrame`], returning
    /// `Ok(None)` when the ring is currently empty.
    pub fn pop_frame(
        &self,
        frames_per_channel: usize,
        sequence: u64,
        pts_micros: u64,
    ) -> Result<Option<AudioFrame>, AudioError> {
        if frames_per_channel == 0 {
            return Err(AudioError::InvalidFrame(
                "frames_per_channel must be non-zero".to_owned(),
            ));
        }
        let max_bytes = frames_per_channel
            .checked_mul(self.format.frame_bytes())
            .ok_or_else(|| AudioError::InvalidFrame("requested frame size overflows".to_owned()))?;
        let mut raw = vec![0u8; max_bytes];
        let read = self
            .pop_pcm(&mut raw)
            .map_err(|error| AudioError::Capture {
                device: "uac2-ring".to_owned(),
                message: error.to_string(),
            })?;
        if read == 0 {
            return Ok(None);
        }
        let sample_bytes = self.format.sample_size.bytes();
        let mut samples = Vec::with_capacity(read / sample_bytes);
        for chunk in raw[..read].chunks_exact(sample_bytes) {
            let sample = match self.format.sample_size {
                Uac2SampleSize::S16 => i16::from_le_bytes([chunk[0], chunk[1]]),
                Uac2SampleSize::S24 => i16::from_le_bytes([chunk[1], chunk[2]]),
                Uac2SampleSize::S32 => i16::from_le_bytes([chunk[2], chunk[3]]),
            };
            samples.push(sample);
        }
        AudioFrame::new(
            pts_micros,
            sequence,
            self.format.sample_rate,
            self.format.channels,
            samples,
        )
        .map(Some)
    }

    /// Clear buffered PCM while retaining cumulative counters.
    pub fn flush(&self) {
        let mut guard = lock(&self.state);
        guard.buffer.clear();
        guard.stats.flushes += 1;
    }

    /// Mark the ring closed and wake any async [`Uac2RingAudioSource`] waiters.
    pub fn close(&self) {
        let mut guard = lock(&self.state);
        guard.closed = true;
        drop(guard);
        self.notify.notify_waiters();
    }

    /// Wrap this ring as a [`Uac2AudioSink`] for `ozma-usb`'s [`Uac2Bridge`](ozma_usb::Uac2Bridge).
    pub fn into_sink(self) -> Uac2RingSink {
        Uac2RingSink::new(self)
    }

    /// Wrap this ring as a [`Uac2AudioSource`] for `ozma-usb`'s [`Uac2Bridge`](ozma_usb::Uac2Bridge).
    pub fn into_source(self) -> Uac2RingSource {
        Uac2RingSource::new(self)
    }

    /// Wrap this ring as an async `ozma-audio` [`AudioSource`].
    pub fn into_audio_source(
        self,
        id: impl Into<String>,
        frames_per_channel: usize,
    ) -> Result<Uac2RingAudioSource, AudioError> {
        Uac2RingAudioSource::new(self, id, frames_per_channel)
    }
}

fn checked_pcm_capacity(samples: usize, sample_bytes: usize) -> Result<usize, AudioError> {
    samples
        .checked_mul(sample_bytes)
        .ok_or_else(|| AudioError::InvalidFrame("audio frame byte size overflows usize".to_owned()))
}

/// [`Uac2AudioSink`] adapter writing host→device playback PCM into a [`Uac2AudioRing`].
#[derive(Clone, Debug)]
pub struct Uac2RingSink {
    ring: Uac2AudioRing,
}

impl Uac2RingSink {
    /// Attach a sink adapter to a ring.
    pub fn new(ring: Uac2AudioRing) -> Self {
        Self { ring }
    }

    /// Borrow the underlying ring.
    pub fn ring(&self) -> &Uac2AudioRing {
        &self.ring
    }
}

impl Uac2AudioSink for Uac2RingSink {
    fn format(&self) -> Uac2PcmFormat {
        self.ring.format()
    }

    fn write(&mut self, pcm: &[u8]) -> Result<usize, UsbError> {
        self.ring.push_pcm(pcm)
    }

    fn flush(&mut self) -> Result<(), UsbError> {
        self.ring.flush();
        Ok(())
    }
}

/// [`Uac2AudioSource`] adapter reading device→host capture PCM from a [`Uac2AudioRing`].
#[derive(Clone, Debug)]
pub struct Uac2RingSource {
    ring: Uac2AudioRing,
}

impl Uac2RingSource {
    /// Attach a source adapter to a ring.
    pub fn new(ring: Uac2AudioRing) -> Self {
        Self { ring }
    }

    /// Borrow the underlying ring.
    pub fn ring(&self) -> &Uac2AudioRing {
        &self.ring
    }
}

impl Uac2AudioSource for Uac2RingSource {
    fn format(&self) -> Uac2PcmFormat {
        self.ring.format()
    }

    fn read(&mut self, pcm: &mut [u8]) -> Result<usize, UsbError> {
        self.ring.pop_pcm(pcm)
    }

    fn flush(&mut self) -> Result<(), UsbError> {
        self.ring.flush();
        Ok(())
    }
}

/// Asynchronous `ozma-audio` [`AudioSource`] draining frames from a [`Uac2AudioRing`].
#[derive(Debug)]
pub struct Uac2RingAudioSource {
    ring: Uac2AudioRing,
    id: String,
    frames_per_channel: usize,
    sequence: u64,
    total_frames: u64,
    stopped: bool,
}

impl Uac2RingAudioSource {
    /// Create an async [`AudioSource`] over a [`Uac2AudioRing`].
    pub fn new(
        ring: Uac2AudioRing,
        id: impl Into<String>,
        frames_per_channel: usize,
    ) -> Result<Self, AudioError> {
        let id = id.into();
        if id.trim().is_empty() {
            return Err(AudioError::InvalidSpec {
                field: "uac2 ring audio source id".to_owned(),
                reason: "id must not be empty".to_owned(),
            });
        }
        if frames_per_channel == 0 {
            return Err(AudioError::InvalidFrame(
                "frames_per_channel must be non-zero".to_owned(),
            ));
        }
        Ok(Self {
            ring,
            id,
            frames_per_channel,
            sequence: 0,
            total_frames: 0,
            stopped: false,
        })
    }

    /// Borrow the underlying ring.
    pub fn ring(&self) -> &Uac2AudioRing {
        &self.ring
    }
}

#[async_trait]
impl AudioSource for Uac2RingAudioSource {
    fn id(&self) -> &str {
        &self.id
    }

    fn format(&self) -> AudioFormat {
        let format = self.ring.format();
        AudioFormat {
            codec: Codec::Opus,
            sample_rate: format.sample_rate,
            channels: format.channels,
            bitrate_kbps: 128,
        }
    }

    async fn next_frame(&mut self) -> Result<AudioFrame, AudioError> {
        loop {
            if self.stopped {
                return Err(AudioError::EndOfStream);
            }
            let notified = self.ring.notify.notified();
            let pts_micros = self.total_frames.saturating_mul(1_000_000)
                / u64::from(self.ring.format().sample_rate);
            if let Some(frame) =
                self.ring
                    .pop_frame(self.frames_per_channel, self.sequence, pts_micros)?
            {
                let frames = frame.frames_per_channel() as u64;
                self.sequence = self.sequence.saturating_add(1);
                self.total_frames = self.total_frames.saturating_add(frames);
                return Ok(frame);
            }
            if self.ring.is_closed() {
                return Err(AudioError::EndOfStream);
            }
            notified.await;
        }
    }

    async fn stop(&mut self) -> Result<(), AudioError> {
        self.stopped = true;
        self.ring.close();
        Ok(())
    }
}

/// ALSA non-blocking playback handle.
#[cfg(target_os = "linux")]
struct AlsaPcmWriter {
    pcm: PCM,
    device: String,
    frame_bytes: usize,
}

#[cfg(target_os = "linux")]
impl AlsaPcmWriter {
    fn open(config: &AlsaUac2Config) -> Result<Self, UsbError> {
        let pcm = open_alsa_pcm(config, Direction::Playback)?;
        Ok(Self {
            pcm,
            device: config.device.clone(),
            frame_bytes: config.format.frame_bytes(),
        })
    }
}

#[cfg(target_os = "linux")]
impl Uac2PcmWriter for AlsaPcmWriter {
    fn write(&mut self, pcm: &[u8]) -> Result<usize, UsbError> {
        if pcm.is_empty() {
            return Ok(0);
        }
        if !pcm.len().is_multiple_of(self.frame_bytes) {
            return Err(UsbError::Uac2Format {
                reason: format!(
                    "playback buffer of {} bytes is not frame-aligned ({} bytes/frame)",
                    pcm.len(),
                    self.frame_bytes
                ),
            });
        }
        let io = self.pcm.io_bytes();
        match io.writei(pcm) {
            Ok(frames) => Ok(frames * self.frame_bytes),
            Err(error) if is_would_block(&error) => Ok(0),
            Err(error) => {
                let message = error.to_string();
                if self.pcm.try_recover(error, true).is_ok() {
                    Ok(0)
                } else {
                    Err(UsbError::Uac2Endpoint {
                        address: UAC2_PLAYBACK_ENDPOINT,
                        operation: "write",
                        reason: format!("ALSA device {:?}: {message}", self.device),
                    })
                }
            }
        }
    }

    fn flush(&mut self) -> Result<(), UsbError> {
        self.pcm.prepare().map_err(|error| UsbError::Uac2Endpoint {
            address: UAC2_PLAYBACK_ENDPOINT,
            operation: "flush",
            reason: format!("ALSA device {:?}: {error}", self.device),
        })
    }

    fn label(&self) -> &str {
        &self.device
    }
}

/// ALSA non-blocking capture handle.
#[cfg(target_os = "linux")]
struct AlsaPcmReader {
    pcm: PCM,
    device: String,
    frame_bytes: usize,
}

#[cfg(target_os = "linux")]
impl AlsaPcmReader {
    fn open(config: &AlsaUac2Config) -> Result<Self, UsbError> {
        let pcm = open_alsa_pcm(config, Direction::Capture)?;
        Ok(Self {
            pcm,
            device: config.device.clone(),
            frame_bytes: config.format.frame_bytes(),
        })
    }
}

#[cfg(target_os = "linux")]
impl Uac2PcmReader for AlsaPcmReader {
    fn read(&mut self, pcm: &mut [u8]) -> Result<usize, UsbError> {
        if pcm.is_empty() {
            return Ok(0);
        }
        if !pcm.len().is_multiple_of(self.frame_bytes) {
            return Err(UsbError::Uac2Format {
                reason: format!(
                    "capture request of {} bytes is not frame-aligned ({} bytes/frame)",
                    pcm.len(),
                    self.frame_bytes
                ),
            });
        }
        let io = self.pcm.io_bytes();
        match io.readi(pcm) {
            Ok(frames) => Ok(frames * self.frame_bytes),
            Err(error) if is_would_block(&error) => Ok(0),
            Err(error) => {
                let message = error.to_string();
                if self.pcm.try_recover(error, true).is_ok() {
                    Ok(0)
                } else {
                    Err(UsbError::Uac2Endpoint {
                        address: UAC2_CAPTURE_ENDPOINT,
                        operation: "read",
                        reason: format!("ALSA device {:?}: {message}", self.device),
                    })
                }
            }
        }
    }

    fn flush(&mut self) -> Result<(), UsbError> {
        self.pcm.prepare().map_err(|error| UsbError::Uac2Endpoint {
            address: UAC2_CAPTURE_ENDPOINT,
            operation: "flush",
            reason: format!("ALSA device {:?}: {error}", self.device),
        })
    }

    fn label(&self) -> &str {
        &self.device
    }
}

/// Open and configure an ALSA PCM at exactly the requested format.
#[cfg(target_os = "linux")]
fn open_alsa_pcm(config: &AlsaUac2Config, direction: Direction) -> Result<PCM, UsbError> {
    config.validate()?;
    let address = match direction {
        Direction::Playback => UAC2_PLAYBACK_ENDPOINT,
        Direction::Capture => UAC2_CAPTURE_ENDPOINT,
    };
    let device = &config.device;
    let format = config.format;
    let pcm = PCM::new(device, direction, true).map_err(|error| UsbError::Uac2Endpoint {
        address,
        operation: "open",
        reason: format!("cannot open ALSA device {device:?}: {error}"),
    })?;

    let configure = || -> Result<(), UsbError> {
        let hwp = HwParams::any(&pcm).map_err(|error| UsbError::Uac2Endpoint {
            address,
            operation: "configure",
            reason: format!("ALSA device {device:?} has no hardware parameters: {error}"),
        })?;
        hwp.set_channels(u32::from(format.channels))
            .map_err(|error| parameter_error(address, device, "channels", error))?;
        hwp.set_rate(format.sample_rate, ValueOr::Nearest)
            .map_err(|error| parameter_error(address, device, "sample rate", error))?;
        hwp.set_format(alsa_format(format.sample_size))
            .map_err(|error| parameter_error(address, device, "sample format", error))?;
        hwp.set_access(Access::RWInterleaved)
            .map_err(|error| parameter_error(address, device, "interleaved access", error))?;
        hwp.set_period_size(config.period_frames as Frames, ValueOr::Nearest)
            .map_err(|error| parameter_error(address, device, "period size", error))?;
        hwp.set_buffer_size((config.period_frames * config.buffer_periods) as Frames)
            .map_err(|error| parameter_error(address, device, "buffer size", error))?;
        pcm.hw_params(&hwp)
            .map_err(|error| parameter_error(address, device, "hardware parameters", error))?;
        // Let the first read/write start the stream. Starting an empty
        // playback buffer is rejected with EPIPE by some drivers (snd-aloop),
        // and the bridge is a steady 1 ms pump rather than a one-shot player.
        let swp = pcm
            .sw_params_current()
            .map_err(|error| parameter_error(address, device, "software parameters", error))?;
        swp.set_start_threshold(1)
            .map_err(|error| parameter_error(address, device, "start threshold", error))?;
        pcm.sw_params(&swp)
            .map_err(|error| parameter_error(address, device, "software parameters", error))?;
        pcm.prepare()
            .map_err(|error| parameter_error(address, device, "prepare", error))?;
        Ok(())
    };
    configure()?;

    let current = pcm
        .hw_params_current()
        .map_err(|error| UsbError::Uac2Endpoint {
            address,
            operation: "configure",
            reason: format!("cannot read negotiated parameters for {device:?}: {error}"),
        })?;
    let rate = current
        .get_rate()
        .map_err(|error| parameter_error(address, device, "negotiated sample rate", error))?;
    let channels = current
        .get_channels()
        .map_err(|error| parameter_error(address, device, "negotiated channels", error))?;
    let sample_format = current
        .get_format()
        .map_err(|error| parameter_error(address, device, "negotiated sample format", error))?;
    if rate != format.sample_rate
        || channels != u32::from(format.channels)
        || sample_format != alsa_format(format.sample_size)
    {
        return Err(UsbError::Uac2Format {
            reason: format!(
                "ALSA device {device:?} negotiated {rate} Hz / {channels} ch / {sample_format:?}, \
                 but the bridge requires {} Hz / {} ch / {:?}; resampling is not implicit",
                format.sample_rate,
                format.channels,
                alsa_format(format.sample_size)
            ),
        });
    }
    drop(current);

    Ok(pcm)
}

#[cfg(target_os = "linux")]
fn alsa_format(size: Uac2SampleSize) -> Format {
    match size {
        Uac2SampleSize::S16 => Format::S16LE,
        // UAC2 S24 is packed in three bytes, matching ALSA's S24_3LE.
        Uac2SampleSize::S24 => Format::S243LE,
        Uac2SampleSize::S32 => Format::S32LE,
    }
}

#[cfg(target_os = "linux")]
fn parameter_error(address: u8, device: &str, parameter: &str, error: alsa::Error) -> UsbError {
    UsbError::Uac2Endpoint {
        address,
        operation: "configure",
        reason: format!("ALSA device {device:?} cannot provide {parameter}: {error}"),
    }
}

#[cfg(target_os = "linux")]
fn is_would_block(error: &alsa::Error) -> bool {
    std::io::Error::from_raw_os_error(error.errno()).kind() == std::io::ErrorKind::WouldBlock
}

#[cfg(target_os = "linux")]
fn validate_pipewire_format(format: Uac2PcmFormat) -> Result<(), UsbError> {
    format.validate()?;
    if format.sample_size != Uac2SampleSize::S16 {
        return Err(UsbError::Uac2Format {
            reason: format!(
                "PipeWire streams carry interleaved S16; {} is not available for this adapter",
                format.sample_size.bits()
            ),
        });
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn pipewire_error(
    address: u8,
    operation: &'static str,
    error: ozma_pipewire::PipeWireError,
) -> UsbError {
    UsbError::Uac2Endpoint {
        address,
        operation,
        reason: format!("PipeWire {operation} failed: {error}"),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use ozma_usb::{Uac2AudioSink, Uac2AudioSource};

    #[derive(Debug)]
    struct FakeWriter {
        label: String,
        max_bytes: Option<usize>,
        fail_after: Option<usize>,
        writes: Vec<u8>,
        flushes: usize,
    }

    impl FakeWriter {
        fn new(max_bytes: Option<usize>) -> Self {
            Self {
                label: "fake-playback".to_owned(),
                max_bytes,
                fail_after: None,
                writes: Vec::new(),
                flushes: 0,
            }
        }
    }

    impl Uac2PcmWriter for FakeWriter {
        fn write(&mut self, pcm: &[u8]) -> Result<usize, UsbError> {
            if let Some(limit) = self.fail_after {
                if self.writes.len() >= limit {
                    return Err(UsbError::Uac2Endpoint {
                        address: UAC2_PLAYBACK_ENDPOINT,
                        operation: "write",
                        reason: "fake device disappeared".to_owned(),
                    });
                }
            }
            let accepted = self
                .max_bytes
                .map(|max| max.min(pcm.len()))
                .unwrap_or(pcm.len());
            self.writes.extend_from_slice(&pcm[..accepted]);
            Ok(accepted)
        }

        fn flush(&mut self) -> Result<(), UsbError> {
            self.flushes += 1;
            Ok(())
        }

        fn label(&self) -> &str {
            &self.label
        }
    }

    #[derive(Debug)]
    struct FakeReader {
        label: String,
        data: Vec<u8>,
        offset: usize,
        max_bytes: Option<usize>,
        flushes: usize,
    }

    impl FakeReader {
        fn new(data: Vec<u8>, max_bytes: Option<usize>) -> Self {
            Self {
                label: "fake-capture".to_owned(),
                data,
                offset: 0,
                max_bytes,
                flushes: 0,
            }
        }

        fn remaining(&self) -> usize {
            self.data.len().saturating_sub(self.offset)
        }
    }

    impl Uac2PcmReader for FakeReader {
        fn read(&mut self, pcm: &mut [u8]) -> Result<usize, UsbError> {
            let available = self.remaining().min(pcm.len());
            let read = self
                .max_bytes
                .map(|max| max.min(available))
                .unwrap_or(available);
            pcm[..read].copy_from_slice(&self.data[self.offset..self.offset + read]);
            self.offset += read;
            Ok(read)
        }

        fn flush(&mut self) -> Result<(), UsbError> {
            self.flushes += 1;
            Ok(())
        }

        fn label(&self) -> &str {
            &self.label
        }
    }

    fn format() -> Uac2PcmFormat {
        Uac2PcmFormat {
            sample_rate: 48_000,
            channels: 2,
            sample_size: Uac2SampleSize::S16,
        }
    }

    #[test]
    fn pcm_capacity_rejects_sample_byte_overflow() {
        assert_eq!(checked_pcm_capacity(128, 2).unwrap(), 256);
        assert!(matches!(
            checked_pcm_capacity(usize::MAX, 2),
            Err(AudioError::InvalidFrame(message))
                if message == "audio frame byte size overflows usize"
        ));
    }

    #[test]
    fn sink_counts_short_writes_and_reports_backpressure() {
        let format = format();
        let mut sink = AlsaUac2Sink::with_io(
            format,
            Box::new(FakeWriter::new(Some(format.frame_bytes() * 2))),
        );
        let pcm = vec![0x11u8; format.frame_bytes() * 5];
        assert_eq!(sink.write(&pcm).unwrap(), format.frame_bytes() * 2);
        assert_eq!(sink.write(&pcm).unwrap(), format.frame_bytes() * 2);
        let stats = sink.handle().stats();
        assert_eq!(stats.write_calls, 2);
        assert_eq!(stats.short_writes, 2);
        assert_eq!(stats.frames_written, 4);
        assert_eq!(stats.backpressure, 0);
    }

    #[test]
    fn sink_zero_progress_is_backpressure_not_success() {
        let format = format();
        let mut sink = AlsaUac2Sink::with_io(format, Box::new(FakeWriter::new(Some(0))));
        assert_eq!(sink.write(&vec![0u8; format.frame_bytes()]).unwrap(), 0);
        assert_eq!(sink.handle().stats().backpressure, 1);
        assert_eq!(sink.handle().stats().bytes_written, 0);
    }

    #[test]
    fn sink_device_error_is_typed_and_counted() {
        let format = format();
        let mut writer = FakeWriter::new(None);
        writer.fail_after = Some(0);
        let mut sink = AlsaUac2Sink::with_io(format, Box::new(writer));
        let error = sink.write(&vec![0u8; format.frame_bytes()]).unwrap_err();
        assert!(matches!(error, UsbError::Uac2Endpoint { .. }));
        assert_eq!(sink.handle().stats().device_errors, 1);
    }

    #[test]
    fn sink_rejects_ragged_frames() {
        let format = format();
        let mut sink = AlsaUac2Sink::with_io(format, Box::new(FakeWriter::new(None)));
        let error = sink.write(&[0u8; 3]).unwrap_err();
        assert!(matches!(error, UsbError::Uac2Format { .. }));
        assert_eq!(sink.handle().stats().device_errors, 1);
    }

    #[test]
    fn source_returns_partial_reads_and_flushes() {
        let format = format();
        let data = vec![0x5Au8; format.frame_bytes() * 4];
        let mut source = AlsaUac2Source::with_io(
            format,
            Box::new(FakeReader::new(
                data.clone(),
                Some(format.frame_bytes() * 2),
            )),
        );
        let mut buffer = vec![0u8; format.frame_bytes() * 4];
        assert_eq!(source.read(&mut buffer).unwrap(), format.frame_bytes() * 2);
        assert_eq!(source.read(&mut buffer).unwrap(), format.frame_bytes() * 2);
        assert_eq!(source.read(&mut buffer).unwrap(), 0);
        let stats = source.handle().stats();
        assert_eq!(stats.read_calls, 3);
        assert_eq!(stats.short_reads, 2);
        assert_eq!(stats.underruns, 1);
        assert_eq!(stats.frames_read, 4);
        source.flush().unwrap();
        assert_eq!(source.handle().stats().flushes, 1);
    }

    #[test]
    fn default_config_is_48k_stereo_s16() {
        let config = AlsaUac2Config::for_device("default");
        assert_eq!(config.format, format());
        config.validate().unwrap();
        assert!(AlsaUac2Config::new(
            "x",
            Uac2PcmFormat {
                sample_rate: 0,
                channels: 2,
                sample_size: Uac2SampleSize::S16,
            }
        )
        .validate()
        .is_err());

        let mut oversized = AlsaUac2Config::for_device("default");
        oversized.period_frames = u32::MAX;
        oversized.buffer_periods = 2;
        assert!(matches!(
            oversized.validate(),
            Err(UsbError::Uac2Format { reason })
                if reason.contains("period and buffer sizes overflow")
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pipewire_adapters_reject_wide_samples() {
        let mut wide = format();
        wide.sample_size = Uac2SampleSize::S24;
        assert!(matches!(
            validate_pipewire_format(wide),
            Err(UsbError::Uac2Format { .. })
        ));
        assert!(validate_pipewire_format(format()).is_ok());
    }

    #[test]
    fn factory_missing_device_is_a_typed_open_error() {
        struct MissingFactory;
        impl Uac2PcmWriterFactory for MissingFactory {
            fn open(&self, config: &AlsaUac2Config) -> Result<Box<dyn Uac2PcmWriter>, UsbError> {
                Err(UsbError::Uac2Endpoint {
                    address: UAC2_PLAYBACK_ENDPOINT,
                    operation: "open",
                    reason: format!("missing {}", config.device),
                })
            }
        }
        let error = AlsaUac2Sink::open_with(
            AlsaUac2Config::for_device("ozma-no-such-device"),
            &MissingFactory,
        )
        .unwrap_err();
        assert!(matches!(error, UsbError::Uac2Endpoint { .. }));
    }
}
