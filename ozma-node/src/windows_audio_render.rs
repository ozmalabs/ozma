// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Bounded shared-mode WASAPI render consumer for process-loopback PCM chunks.
//!
//! This is a standalone transport component. It does not capture audio, mute
//! source sessions, create routes, or report routing state. Shared-mode
//! `AUTOCONVERTPCM` negotiates conversion from the supplied capture format to
//! the selected endpoint's current mix format.

use std::mem::size_of;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Media::Audio::{
    IAudioClient, IAudioRenderClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

use crate::windows_process_loopback::{ProcessLoopbackChunk, ProcessLoopbackFormat};
use ozma_audio::gain::{
    map_interleaved_channels_into, mapped_wave_format, peak_interleaved_samples,
    scale_interleaved_samples, SampleEncoding,
};

const MAX_FORMAT_BYTES: usize = 256;
const MAX_RENDER_PACKET_FRAMES: u32 = 8192;
const MAX_RENDER_PACKET_BYTES: usize = 1024 * 1024;
const BUFFER_SPACE_TIMEOUT: Duration = Duration::from_millis(100);
const INPUT_WAIT: Duration = Duration::from_millis(20);
const STARTUP_TIMEOUT: Duration = Duration::from_secs(10);
const PEAK_METER_WINDOW_MS: u128 = 2_000;

/// Atomically updated controls consumed once per render packet.
#[derive(Clone)]
pub struct RenderGainControl {
    packed: Arc<std::sync::atomic::AtomicU64>,
}

impl RenderGainControl {
    pub fn new(gain_millidb: i32, muted: bool) -> Result<Self, String> {
        if !(-60_000..=12_000).contains(&gain_millidb) {
            return Err("gain must be between -60000 and 12000 millidecibels".to_owned());
        }
        Ok(Self {
            packed: Arc::new(std::sync::atomic::AtomicU64::new(pack_controls(
                gain_millidb,
                muted,
            ))),
        })
    }

    pub fn update(&self, gain_millidb: i32, muted: bool) -> Result<(), String> {
        if !(-60_000..=12_000).contains(&gain_millidb) {
            return Err("gain must be between -60000 and 12000 millidecibels".to_owned());
        }
        self.packed
            .store(pack_controls(gain_millidb, muted), Ordering::Release);
        Ok(())
    }

    pub fn values(&self) -> (i32, bool) {
        unpack_controls(self.packed.load(Ordering::Acquire))
    }
}

fn pack_controls(gain_millidb: i32, muted: bool) -> u64 {
    u64::from(gain_millidb as u32) | (u64::from(muted) << 32)
}

fn unpack_controls(packed: u64) -> (i32, bool) {
    (packed as u32 as i32, ((packed >> 32) & 1) != 0)
}

/// WASAPI mix format currently reported by the explicitly selected endpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WasapiMixFormat {
    pub format_tag: u16,
    pub channels: u16,
    pub sample_rate_hz: u32,
    pub bits_per_sample: u16,
    pub sample_encoding: Option<SampleEncoding>,
    pub block_align: u16,
    pub channel_mask: Option<u32>,
}

impl WasapiMixFormat {
    pub fn exactly_matches(&self, format: &ProcessLoopbackFormat) -> bool {
        self.channels == format.channels
            && self.sample_rate_hz == format.sample_rate_hz
            && self.bits_per_sample == format.bits_per_sample
            && self.block_align == format.block_align
            && self.sample_encoding == format.sample_encoding
            && self.channel_mask == format.channel_mask
    }
}

/// Input-to-endpoint format negotiation performed for the shared-mode stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WasapiRenderNegotiation {
    pub endpoint_id: String,
    pub input: ProcessLoopbackFormat,
    pub endpoint_mix: WasapiMixFormat,
    pub render_buffer_frames: u32,
    /// The input and engine formats are known PCM and have the same speaker
    /// layout, so WASAPI shared-mode AUTOCONVERTPCM may bridge rate/encoding.
    pub shared_mode_autoconvert_compatible: bool,
}

/// Consumer that writes bounded PCM chunks to one selected render endpoint.
pub struct WindowsWasapiRenderConsumer {
    cancel: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    dropped_frames: Arc<AtomicU64>,
    rendered_frames: Arc<AtomicU64>,
    input_packets_received: Arc<AtomicU64>,
    input_frames_received: Arc<AtomicU64>,
    silent_packets_received: Arc<AtomicU64>,
    latest_capture_qpc_100ns: Arc<AtomicU64>,
    last_capture_to_submit_us: Arc<AtomicU64>,
    queued_output_frames: Arc<AtomicU32>,
    queued_output_valid: Arc<AtomicBool>,
    relay_pcm_peak_window: Arc<AtomicU64>,
    meter_started_at: Instant,
    /// Source-to-endpoint format information returned by WASAPI at startup.
    pub negotiation: WasapiRenderNegotiation,
    /// A terminal render error, if the worker stopped because of one.
    pub errors: mpsc::Receiver<String>,
}

impl WindowsWasapiRenderConsumer {
    /// Start rendering to an explicitly selected endpoint.
    ///
    /// The receiver is already bounded by the process-loopback capture queue.
    /// Render packets that cannot fit within the endpoint buffer before the
    /// bounded wait expires are dropped and counted instead of accumulating.
    pub fn start(
        endpoint_id: String,
        input_format: ProcessLoopbackFormat,
        chunks: mpsc::Receiver<Result<ProcessLoopbackChunk, String>>,
        controls: RenderGainControl,
        channel_map: Option<Vec<u8>>,
        mix_bus: Option<ozma_audio::mix_bus::MixBusPcmBlockProcessor>,
    ) -> Result<Self, String> {
        let cancel = Arc::new(AtomicBool::new(false));
        let dropped_frames = Arc::new(AtomicU64::new(0));
        let rendered_frames = Arc::new(AtomicU64::new(0));
        let input_packets_received = Arc::new(AtomicU64::new(0));
        let input_frames_received = Arc::new(AtomicU64::new(0));
        let silent_packets_received = Arc::new(AtomicU64::new(0));
        let latest_capture_qpc_100ns = Arc::new(AtomicU64::new(0));
        let last_capture_to_submit_us = Arc::new(AtomicU64::new(u64::MAX));
        let queued_output_frames = Arc::new(AtomicU32::new(0));
        let queued_output_valid = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let worker_dropped_frames = Arc::clone(&dropped_frames);
        let worker_rendered_frames = Arc::clone(&rendered_frames);
        let worker_input_packets_received = Arc::clone(&input_packets_received);
        let worker_input_frames_received = Arc::clone(&input_frames_received);
        let worker_silent_packets_received = Arc::clone(&silent_packets_received);
        let worker_latest_capture_qpc_100ns = Arc::clone(&latest_capture_qpc_100ns);
        let worker_last_capture_to_submit_us = Arc::clone(&last_capture_to_submit_us);
        let worker_queued_output_frames = Arc::clone(&queued_output_frames);
        let worker_queued_output_valid = Arc::clone(&queued_output_valid);
        let relay_pcm_peak_window = Arc::new(AtomicU64::new(0));
        let worker_relay_pcm_peak_window = Arc::clone(&relay_pcm_peak_window);
        let meter_started_at = Instant::now();
        let worker_meter_started_at = meter_started_at.clone();
        let (startup_tx, startup_rx) = mpsc::sync_channel(1);
        let (error_tx, error_rx) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("ozma-wasapi-render".to_owned())
            .spawn(move || {
                render_worker(
                    endpoint_id,
                    input_format,
                    chunks,
                    controls,
                    worker_cancel,
                    worker_dropped_frames,
                    worker_rendered_frames,
                    worker_input_packets_received,
                    worker_input_frames_received,
                    worker_silent_packets_received,
                    worker_latest_capture_qpc_100ns,
                    worker_last_capture_to_submit_us,
                    worker_queued_output_frames,
                    worker_queued_output_valid,
                    worker_relay_pcm_peak_window,
                    worker_meter_started_at,
                    channel_map,
                    mix_bus,
                    startup_tx,
                    error_tx,
                );
            })
            .map_err(|error| format!("could not start WASAPI render worker: {error}"))?;
        let negotiation = match startup_rx.recv_timeout(STARTUP_TIMEOUT) {
            Ok(Ok(negotiation)) => negotiation,
            Ok(Err(error)) => {
                cancel.store(true, Ordering::Release);
                let _ = worker.join();
                return Err(error);
            }
            Err(error) => {
                cancel.store(true, Ordering::Release);
                let _ = worker.join();
                return Err(format!("WASAPI render startup timed out: {error}"));
            }
        };
        Ok(Self {
            cancel,
            worker: Some(worker),
            dropped_frames,
            rendered_frames,
            input_packets_received,
            input_frames_received,
            silent_packets_received,
            latest_capture_qpc_100ns,
            last_capture_to_submit_us,
            queued_output_frames,
            queued_output_valid,
            relay_pcm_peak_window,
            meter_started_at,
            negotiation,
            errors: error_rx,
        })
    }

    /// Total source frames dropped because the WASAPI render buffer stayed full.
    pub fn dropped_frames(&self) -> u64 {
        self.dropped_frames.load(Ordering::Acquire)
    }

    /// Total frames submitted to the WASAPI render client.
    pub fn rendered_frames(&self) -> u64 {
        self.rendered_frames.load(Ordering::Acquire)
    }

    /// Process-loopback packets received by the render worker.
    pub fn input_packets_received(&self) -> u64 {
        self.input_packets_received.load(Ordering::Acquire)
    }

    /// Process-loopback frames received, including packets flagged silent.
    pub fn input_frames_received(&self) -> u64 {
        self.input_frames_received.load(Ordering::Acquire)
    }

    /// Input packets flagged silent by Core Audio.
    pub fn silent_packets_received(&self) -> u64 {
        self.silent_packets_received.load(Ordering::Acquire)
    }

    /// Latest capture packet timestamp reported by Core Audio (100 ns units).
    /// It cannot be compared to wall time here and is not an end-to-end delay.
    pub fn latest_capture_qpc_position_100ns(&self) -> Option<u64> {
        match self.latest_capture_qpc_100ns.load(Ordering::Acquire) {
            0 => None,
            value => Some(value),
        }
    }

    /// Latest capture-QPC to successful WASAPI submission interval, in us.
    /// It excludes playback from WASAPI, driver, and acoustic-device latency.
    pub fn last_capture_to_submit_us(&self) -> Option<u64> {
        match self.last_capture_to_submit_us.load(Ordering::Acquire) {
            u64::MAX => None,
            value => Some(value),
        }
    }

    /// Most recent WASAPI queued-frame count, if a padding query succeeded.
    pub fn queued_output_frames(&self) -> Option<u32> {
        self.queued_output_valid
            .load(Ordering::Acquire)
            .then(|| self.queued_output_frames.load(Ordering::Acquire))
    }

    /// Estimated duration of frames currently queued inside WASAPI, in ms.
    /// This excludes capture, app, driver, and acoustic-device latency.
    pub fn estimated_output_queue_ms(&self) -> Option<f64> {
        let frames = self.queued_output_frames()?;
        let rate = self.negotiation.endpoint_mix.sample_rate_hz;
        queued_frames_duration_ms(frames, rate)
    }

    /// Peak level of mapped/gained relay PCM in the current two-second hold
    /// window, before WASAPI conversion or submission. This is not an endpoint
    /// or acoustic measurement.
    pub fn relay_pcm_peak_dbfs(&self) -> Option<f32> {
        peak_window_dbfs(
            &self.relay_pcm_peak_window,
            elapsed_peak_bucket(self.meter_started_at.elapsed()),
        )
    }

    /// Whether the render worker has terminated without an explicit stop.
    pub fn worker_finished(&self) -> bool {
        self.worker.as_ref().is_some_and(JoinHandle::is_finished)
    }

    /// Stop rendering and wait for COM/Core Audio resources to be released.
    pub fn stop(mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for WindowsWasapiRenderConsumer {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct ComGuard;

impl ComGuard {
    fn initialize() -> Result<Self, String> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .map(|_| Self)
            .map_err(|error| format!("could not initialize COM MTA for render: {error}"))
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

#[allow(clippy::too_many_arguments)]
fn render_worker(
    endpoint_id: String,
    input_format: ProcessLoopbackFormat,
    chunks: mpsc::Receiver<Result<ProcessLoopbackChunk, String>>,
    controls: RenderGainControl,
    cancel: Arc<AtomicBool>,
    dropped_frames: Arc<AtomicU64>,
    rendered_frames: Arc<AtomicU64>,
    input_packets_received: Arc<AtomicU64>,
    input_frames_received: Arc<AtomicU64>,
    silent_packets_received: Arc<AtomicU64>,
    latest_capture_qpc_100ns: Arc<AtomicU64>,
    last_capture_to_submit_us: Arc<AtomicU64>,
    queued_output_frames: Arc<AtomicU32>,
    queued_output_valid: Arc<AtomicBool>,
    relay_pcm_peak_window: Arc<AtomicU64>,
    meter_started_at: Instant,
    channel_map: Option<Vec<u8>>,
    mix_bus: Option<ozma_audio::mix_bus::MixBusPcmBlockProcessor>,
    startup: mpsc::SyncSender<Result<WasapiRenderNegotiation, String>>,
    errors: mpsc::Sender<String>,
) {
    let result = render_loop(
        &endpoint_id,
        &input_format,
        chunks,
        controls,
        cancel,
        &dropped_frames,
        &rendered_frames,
        &input_packets_received,
        &input_frames_received,
        &silent_packets_received,
        &latest_capture_qpc_100ns,
        &last_capture_to_submit_us,
        &queued_output_frames,
        &queued_output_valid,
        &relay_pcm_peak_window,
        meter_started_at,
        channel_map,
        mix_bus,
        &startup,
    );
    if let Err(error) = result {
        let _ = startup.send(Err(error.clone()));
        let _ = errors.send(error);
    }
}

fn render_loop(
    endpoint_id: &str,
    input_format: &ProcessLoopbackFormat,
    chunks: mpsc::Receiver<Result<ProcessLoopbackChunk, String>>,
    controls: RenderGainControl,
    cancel: Arc<AtomicBool>,
    dropped_frames: &AtomicU64,
    rendered_frames: &AtomicU64,
    input_packets_received: &AtomicU64,
    input_frames_received: &AtomicU64,
    silent_packets_received: &AtomicU64,
    latest_capture_qpc_100ns: &AtomicU64,
    last_capture_to_submit_us: &AtomicU64,
    queued_output_frames: &AtomicU32,
    queued_output_valid: &AtomicBool,
    relay_pcm_peak_window: &AtomicU64,
    meter_started_at: Instant,
    channel_map: Option<Vec<u8>>,
    mut mix_bus: Option<ozma_audio::mix_bus::MixBusPcmBlockProcessor>,
    startup: &mpsc::SyncSender<Result<WasapiRenderNegotiation, String>>,
) -> Result<(), String> {
    let sample_encoding = identify_sample_encoding(input_format)?;
    validate_pcm_layout(input_format, sample_encoding)?;
    let _com = ComGuard::initialize()?;
    let qpc_frequency = query_qpc_frequency();
    let raw_id = endpoint_id
        .strip_prefix("windows.wasapi:")
        .unwrap_or(endpoint_id);
    if raw_id.is_empty() || raw_id.len() > 2048 || raw_id.chars().any(char::is_control) {
        return Err("Core Audio render endpoint ID is invalid".to_owned());
    }
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER) }
            .map_err(|error| format!("could not create Core Audio device enumerator: {error}"))?;
    let mut wide_id: Vec<u16> = raw_id.encode_utf16().collect();
    wide_id.push(0);
    let device: IMMDevice = unsafe { enumerator.GetDevice(PCWSTR(wide_id.as_ptr())) }
        .map_err(|error| format!("render endpoint `{raw_id}` is unavailable: {error}"))?;
    let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
        .map_err(|error| format!("could not activate the render endpoint: {error}"))?;

    let mix_ptr = unsafe { client.GetMixFormat() }
        .map_err(|error| format!("could not read endpoint mix format: {error}"))?;
    if mix_ptr.is_null() {
        return Err("Core Audio returned a null endpoint mix format".to_owned());
    }
    let mix = unsafe { ptr::read_unaligned(mix_ptr) };
    let (channel_mask, endpoint_sample_encoding) = if mix.wFormatTag == 0xfffe && mix.cbSize >= 22 {
        let extensible = unsafe { ptr::read_unaligned(mix_ptr.cast::<WAVEFORMATEXTENSIBLE>()) };
        let sub_format = extensible.SubFormat;
        let valid_subformat = sub_format.data2 == 0
            && sub_format.data3 == 0x0010
            && sub_format.data4 == [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71];
        let valid_bits = unsafe { extensible.Samples.wValidBitsPerSample } == mix.wBitsPerSample;
        let encoding = if valid_subformat && valid_bits {
            match (sub_format.data1, mix.wBitsPerSample) {
                (1, 16) => Some(SampleEncoding::Signed16),
                (1, 24) => Some(SampleEncoding::Signed24),
                (1, 32) => Some(SampleEncoding::Signed32),
                (3, 32) => Some(SampleEncoding::Float32),
                _ => None,
            }
        } else {
            None
        };
        (Some(extensible.dwChannelMask), encoding)
    } else {
        let encoding = match (mix.wFormatTag, mix.wBitsPerSample) {
            (1, 16) => Some(SampleEncoding::Signed16),
            (1, 24) => Some(SampleEncoding::Signed24),
            (1, 32) => Some(SampleEncoding::Signed32),
            (3, 32) => Some(SampleEncoding::Float32),
            _ => None,
        };
        (None, encoding)
    };
    let endpoint_mix = WasapiMixFormat {
        format_tag: mix.wFormatTag,
        channels: mix.nChannels,
        sample_rate_hz: mix.nSamplesPerSec,
        bits_per_sample: mix.wBitsPerSample,
        sample_encoding: endpoint_sample_encoding,
        block_align: mix.nBlockAlign,
        channel_mask,
    };
    let endpoint_format_bytes = size_of::<WAVEFORMATEX>()
        .checked_add(mix.cbSize as usize)
        .filter(|size| *size <= MAX_FORMAT_BYTES);
    let endpoint_audio_format = endpoint_format_bytes.and_then(|size| {
        let endpoint_bytes = unsafe { std::slice::from_raw_parts(mix_ptr.cast::<u8>(), size) };
        ozma_audio::AudioEndpointMixFormat::from_wave_format_bytes(endpoint_bytes)
    });
    unsafe { CoTaskMemFree(Some(mix_ptr.cast())) };

    let mut mapped_block_align = None;
    let mapped_format_bytes = if let Some(channel_map) = &channel_map {
        if !(1..=8).contains(&channel_map.len())
            || channel_map
                .iter()
                .any(|&source_channel| source_channel >= input_format.channels as u8)
        {
            return Err(
                "saved channel map does not select valid active source channels".to_owned(),
            );
        }
        let mask = endpoint_mix.channel_mask.ok_or_else(|| {
            "saved channel map requires a concrete extensible endpoint channel mask".to_owned()
        })?;
        let bytes = mapped_wave_format(
            input_format.sample_rate_hz,
            sample_encoding,
            channel_map.len() as u16,
            endpoint_mix.channels,
            mask,
        )?;
        mapped_block_align = Some((channel_map.len() * sample_encoding.bytes_per_sample()) as u16);
        Some(bytes)
    } else {
        None
    };

    let input_bytes = mapped_format_bytes
        .as_deref()
        .unwrap_or(&input_format.wave_format_bytes);
    if input_bytes.len() < size_of::<WAVEFORMATEX>() || input_bytes.len() > MAX_FORMAT_BYTES {
        return Err("capture WAVEFORMATEX description is invalid or exceeds its bound".to_owned());
    }
    // Validate the actual client format passed to Initialize. When a channel
    // map is active this is the explicitly mapped endpoint layout, not the
    // original capture layout.
    let shared_mode_autoconvert_compatible = endpoint_audio_format
        .as_ref()
        .zip(ozma_audio::AudioEndpointMixFormat::from_wave_format_bytes(
            input_bytes,
        ))
        .is_some_and(|(endpoint, input)| endpoint.supports_shared_mode_autoconvert_from(&input));
    let word_count = input_bytes.len().div_ceil(size_of::<u128>());
    let mut aligned_format = vec![0_u128; word_count];
    unsafe {
        ptr::copy_nonoverlapping(
            input_bytes.as_ptr(),
            aligned_format.as_mut_ptr().cast::<u8>(),
            input_bytes.len(),
        );
    }
    let format_ptr = aligned_format.as_ptr().cast::<WAVEFORMATEX>();
    let stream_flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            stream_flags,
            2_000_000,
            0,
            format_ptr,
            None,
        )
    }
    .map_err(|error| {
        format!("endpoint could not negotiate shared-mode conversion from capture format: {error}")
    })?;
    let buffer_frames = unsafe { client.GetBufferSize() }
        .map_err(|error| format!("could not read render buffer size: {error}"))?;
    if buffer_frames == 0 {
        return Err("Core Audio returned an empty render buffer".to_owned());
    }
    let render: IAudioRenderClient = unsafe { client.GetService() }
        .map_err(|error| format!("could not acquire WASAPI render client: {error}"))?;
    unsafe { client.Start() }.map_err(|error| format!("could not start WASAPI render: {error}"))?;
    let negotiation = WasapiRenderNegotiation {
        endpoint_id: endpoint_id.to_owned(),
        input: input_format.clone(),
        endpoint_mix,
        render_buffer_frames: buffer_frames,
        shared_mode_autoconvert_compatible,
    };
    startup
        .send(Ok(negotiation))
        .map_err(|_| "WASAPI render startup receiver closed".to_owned())?;

    let mut mapped_audio = Vec::new();
    let mut processed_audio = Vec::new();
    let result = loop {
        if cancel.load(Ordering::Acquire) {
            break Ok(());
        }
        match chunks.recv_timeout(INPUT_WAIT) {
            Ok(Ok(chunk)) => {
                input_packets_received.fetch_add(1, Ordering::AcqRel);
                input_frames_received.fetch_add(chunk.frame_count as u64, Ordering::AcqRel);
                if chunk.silent {
                    silent_packets_received.fetch_add(1, Ordering::AcqRel);
                }
                let capture_qpc_position = chunk.qpc_position_100ns;
                if let Some(qpc_position) = capture_qpc_position {
                    latest_capture_qpc_100ns.store(qpc_position, Ordering::Release);
                }
                let frame_count = chunk.frame_count;
                if frame_count > MAX_RENDER_PACKET_FRAMES {
                    break Err("capture packet exceeds the bounded render frame limit".to_owned());
                }
                let expected_input_bytes = (frame_count as usize)
                    .checked_mul(input_format.block_align as usize)
                    .ok_or_else(|| "capture packet byte count overflowed".to_owned())?;
                if expected_input_bytes > MAX_RENDER_PACKET_BYTES
                    || chunk.data.len() != expected_input_bytes
                {
                    break Err(
                        "capture packet does not match the bounded input PCM format".to_owned()
                    );
                }
                let (gain_millidb, muted) = controls.values();
                let mut chunk = chunk;
                if let Some(processor) = mix_bus.as_mut() {
                    if !chunk.silent {
                        processor.process_pcm(
                            &chunk.data,
                            frame_count as usize,
                            &mut processed_audio,
                        )?;
                        std::mem::swap(&mut chunk.data, &mut processed_audio);
                    }
                }
                let (audio_data, output_channels, output_block_align): (&mut [u8], u16, u16) =
                    if let Some(channel_map) = &channel_map {
                        if chunk.silent {
                            mapped_audio.clear();
                        } else {
                            map_interleaved_channels_into(
                                &chunk.data,
                                input_format.channels,
                                input_format.block_align,
                                sample_encoding,
                                channel_map,
                                &mut mapped_audio,
                            )?;
                        }
                        (
                            &mut mapped_audio,
                            channel_map.len() as u16,
                            mapped_block_align.unwrap_or(input_format.block_align),
                        )
                    } else {
                        (
                            &mut chunk.data,
                            input_format.channels,
                            input_format.block_align,
                        )
                    };
                if !chunk.silent {
                    scale_interleaved_samples(
                        audio_data,
                        output_channels,
                        output_block_align,
                        sample_encoding,
                        gain_millidb,
                        muted,
                    )?;
                }
                let peak = if chunk.silent {
                    0.0
                } else {
                    peak_interleaved_samples(
                        audio_data,
                        output_channels,
                        output_block_align,
                        sample_encoding,
                    )?
                };
                record_peak_window(
                    relay_pcm_peak_window,
                    elapsed_peak_bucket(meter_started_at.elapsed()),
                    peak,
                );
                match render_chunk(
                    &render,
                    &client,
                    buffer_frames,
                    output_block_align,
                    frame_count,
                    audio_data,
                    chunk.silent,
                    &cancel,
                    dropped_frames,
                    queued_output_frames,
                    queued_output_valid,
                ) {
                    Ok(true) => {
                        rendered_frames.fetch_add(frame_count as u64, Ordering::AcqRel);
                        if let (Some(capture_qpc), Some(now_qpc)) =
                            (capture_qpc_position, query_qpc_100ns(qpc_frequency))
                        {
                            last_capture_to_submit_us
                                .store(qpc_delta_us(capture_qpc, now_qpc), Ordering::Release);
                        }
                    }
                    Ok(false) => {}
                    Err(error) => break Err(error),
                }
            }
            Ok(Err(error)) => break Err(format!("capture source failed: {error}")),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                update_queued_output(&client, queued_output_frames, queued_output_valid)?;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break Ok(()),
        }
    };
    unsafe { client.Stop() }.ok();
    result
}

fn identify_sample_encoding(format: &ProcessLoopbackFormat) -> Result<SampleEncoding, String> {
    format.sample_encoding.ok_or_else(|| {
        format!(
            "unsupported or ambiguous capture PCM representation (tag {:#x}, SubFormat {:?}, {} bits)",
            format.format_tag, format.sub_format_guid, format.bits_per_sample
        )
    })
}

fn validate_pcm_layout(
    format: &ProcessLoopbackFormat,
    encoding: SampleEncoding,
) -> Result<(), String> {
    let expected_align = usize::from(format.channels)
        .checked_mul(encoding.bytes_per_sample())
        .ok_or_else(|| "PCM block alignment overflowed".to_owned())?;
    if format.channels == 0 || usize::from(format.block_align) != expected_align {
        return Err("capture format has a malformed PCM block alignment".to_owned());
    }
    Ok(())
}

fn render_chunk(
    render: &IAudioRenderClient,
    client: &IAudioClient,
    buffer_frames: u32,
    block_align: u16,
    frame_count: u32,
    data: &[u8],
    silent: bool,
    cancel: &AtomicBool,
    dropped_frames: &AtomicU64,
    queued_output_frames: &AtomicU32,
    queued_output_valid: &AtomicBool,
) -> Result<bool, String> {
    if frame_count == 0 {
        return Ok(false);
    }
    let byte_count = (frame_count as usize)
        .checked_mul(block_align as usize)
        .ok_or_else(|| "render packet byte count overflowed".to_owned())?;
    if frame_count > MAX_RENDER_PACKET_FRAMES
        || byte_count > MAX_RENDER_PACKET_BYTES
        || (!silent && data.len() != byte_count)
    {
        return Err("capture packet does not match the bounded negotiated PCM format".to_owned());
    }
    if frame_count > buffer_frames {
        dropped_frames.fetch_add(frame_count as u64, Ordering::AcqRel);
        return Ok(false);
    }

    let deadline = Instant::now() + BUFFER_SPACE_TIMEOUT;
    loop {
        if cancel.load(Ordering::Acquire) {
            return Ok(false);
        }
        let padding = unsafe { client.GetCurrentPadding() }
            .map_err(|error| format!("could not read render buffer padding: {error}"))?;
        queued_output_frames.store(padding, Ordering::Release);
        queued_output_valid.store(true, Ordering::Release);
        if buffer_frames.saturating_sub(padding) >= frame_count {
            break;
        }
        if Instant::now() >= deadline {
            dropped_frames.fetch_add(frame_count as u64, Ordering::AcqRel);
            return Ok(false);
        }
        thread::sleep(Duration::from_millis(2));
    }

    let output = unsafe { render.GetBuffer(frame_count) }
        .map_err(|error| format!("could not acquire render buffer: {error}"))?;
    if output.is_null() && byte_count > 0 {
        let _ = unsafe { render.ReleaseBuffer(frame_count, 0) };
        return Err("Core Audio returned a null render buffer".to_owned());
    }
    let flags = if silent {
        unsafe { std::slice::from_raw_parts_mut(output, byte_count) }.fill(0);
        AUDCLNT_BUFFERFLAGS_SILENT.0 as u32
    } else {
        unsafe {
            ptr::copy_nonoverlapping(data.as_ptr(), output, byte_count);
        }
        0
    };
    unsafe { render.ReleaseBuffer(frame_count, flags) }
        .map_err(|error| format!("could not submit render buffer: {error}"))?;
    update_queued_output(client, queued_output_frames, queued_output_valid)?;
    Ok(true)
}

fn update_queued_output(
    client: &IAudioClient,
    queued_output_frames: &AtomicU32,
    queued_output_valid: &AtomicBool,
) -> Result<(), String> {
    let padding = unsafe { client.GetCurrentPadding() }
        .map_err(|error| format!("could not read render buffer padding: {error}"))?;
    queued_output_frames.store(padding, Ordering::Release);
    queued_output_valid.store(true, Ordering::Release);
    Ok(())
}

fn queued_frames_duration_ms(frames: u32, sample_rate_hz: u32) -> Option<f64> {
    (sample_rate_hz > 0).then(|| f64::from(frames) * 1000.0 / f64::from(sample_rate_hz))
}

fn query_qpc_frequency() -> i64 {
    let mut frequency = 0_i64;
    if unsafe { QueryPerformanceFrequency(&mut frequency) }.is_ok() && frequency > 0 {
        frequency
    } else {
        0
    }
}

fn query_qpc_100ns(frequency: i64) -> Option<u64> {
    if frequency <= 0 {
        return None;
    }
    let mut counter = 0_i64;
    unsafe { QueryPerformanceCounter(&mut counter) }.ok()?;
    (counter >= 0).then(|| (i128::from(counter) * 10_000_000 / i128::from(frequency)) as u64)
}

fn qpc_delta_us(capture_100ns: u64, submit_100ns: u64) -> u64 {
    submit_100ns.saturating_sub(capture_100ns).saturating_add(5) / 10
}

fn elapsed_peak_bucket(elapsed: Duration) -> u32 {
    (elapsed.as_millis() / PEAK_METER_WINDOW_MS).min(u128::from(u32::MAX - 1)) as u32
}

fn record_peak_window(meter: &AtomicU64, bucket: u32, peak_linear: f32) {
    if !peak_linear.is_finite() || !(0.0..=1.0).contains(&peak_linear) {
        return;
    }
    // Upper word is bucket + 1 (zero means no sample yet); lower word is a
    // non-negative f32 whose bit representation is ordered by magnitude.
    let tag = u64::from(bucket.saturating_add(1));
    let mut current = meter.load(Ordering::Acquire);
    loop {
        let current_tag = current >> 32;
        let current_peak = f32::from_bits(current as u32);
        if current_tag > tag || (current_tag == tag && current_peak >= peak_linear) {
            return;
        }
        let next = (tag << 32) | u64::from(peak_linear.to_bits());
        match meter.compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return,
            Err(observed) => current = observed,
        }
    }
}

fn peak_window_dbfs(meter: &AtomicU64, bucket: u32) -> Option<f32> {
    let value = meter.load(Ordering::Acquire);
    if value >> 32 != u64::from(bucket.saturating_add(1)) {
        return None;
    }
    let peak = f32::from_bits(value as u32);
    Some(if peak > 0.0 {
        (20.0 * peak.log10()).max(-120.0)
    } else {
        -120.0
    })
}

#[cfg(test)]
mod tests {
    use super::{
        peak_window_dbfs, qpc_delta_us, queued_frames_duration_ms, record_peak_window,
        WasapiMixFormat,
    };
    use crate::windows_process_loopback::ProcessLoopbackFormat;
    use ozma_audio::gain::SampleEncoding;
    use std::sync::atomic::AtomicU64;

    #[test]
    fn queued_duration_uses_endpoint_frame_rate_and_rejects_unknown_rate() {
        assert_eq!(queued_frames_duration_ms(480, 48_000), Some(10.0));
        assert_eq!(queued_frames_duration_ms(0, 48_000), Some(0.0));
        assert_eq!(queued_frames_duration_ms(1, 0), None);
        assert_eq!(qpc_delta_us(100_000, 112_345), 1_235);
        assert_eq!(qpc_delta_us(200, 100), 0);
    }

    #[test]
    fn peak_meter_holds_window_max_and_expires_into_next_window() {
        let meter = AtomicU64::new(0);
        record_peak_window(&meter, 7, 0.25);
        record_peak_window(&meter, 7, 0.75);
        record_peak_window(&meter, 7, 0.5);
        assert!((peak_window_dbfs(&meter, 7).unwrap() - -2.498_775).abs() < 0.001);
        assert_eq!(peak_window_dbfs(&meter, 8), None);
        record_peak_window(&meter, 8, 0.5);
        assert!((peak_window_dbfs(&meter, 8).unwrap() - -6.020_6).abs() < 0.001);
    }

    #[test]
    fn peak_meter_reports_silence_as_finite_floor_and_rejects_invalid_peaks() {
        let meter = AtomicU64::new(0);
        record_peak_window(&meter, 0, 0.0);
        record_peak_window(&meter, 0, f32::NAN);
        assert_eq!(peak_window_dbfs(&meter, 0), Some(-120.0));
        let status_json = serde_json::to_value(peak_window_dbfs(&meter, 0)).unwrap();
        assert_eq!(status_json.as_f64(), Some(-120.0));
        let expired_json = serde_json::to_value(peak_window_dbfs(&meter, 1)).unwrap();
        assert!(expired_json.is_null());
    }

    #[test]
    fn endpoint_mix_format_must_exactly_match_bus_pcm_format() {
        let input = ProcessLoopbackFormat {
            format_tag: 0xfffe,
            sub_format_guid: None,
            sample_encoding: Some(SampleEncoding::Float32),
            channels: 2,
            channel_mask: Some(3),
            sample_rate_hz: 48_000,
            bits_per_sample: 32,
            block_align: 8,
            wave_format_bytes: Vec::new(),
        };
        let endpoint = WasapiMixFormat {
            format_tag: 0xfffe,
            channels: 2,
            sample_rate_hz: 48_000,
            bits_per_sample: 32,
            sample_encoding: Some(SampleEncoding::Float32),
            block_align: 8,
            channel_mask: Some(3),
        };
        assert!(endpoint.exactly_matches(&input));
        let mut incompatible = endpoint.clone();
        incompatible.sample_rate_hz = 44_100;
        assert!(!incompatible.exactly_matches(&input));
        incompatible = endpoint.clone();
        incompatible.channel_mask = None;
        assert!(!incompatible.exactly_matches(&input));
        incompatible = endpoint;
        incompatible.sample_encoding = Some(SampleEncoding::Signed32);
        assert!(!incompatible.exactly_matches(&input));
    }
}
