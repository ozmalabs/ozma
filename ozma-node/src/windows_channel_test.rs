// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Explicit, bounded WASAPI speaker-channel test for one active endpoint.
//!
//! Channel ordering follows the WAVEFORMATEXTENSIBLE channel mask. This path is
//! experimental until that ordering and acoustic output are qualified on a
//! Windows host.

use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde::Serialize;
use uuid::Uuid;
use windows::core::{Interface, GUID, PCWSTR};
use windows::Win32::Media::Audio::{
    eRender, IAudioClient, IAudioRenderClient, IMMDeviceEnumerator, IMMEndpoint,
    MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, WAVEFORMATEX,
    WAVEFORMATEXTENSIBLE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};

const TEST_LEVEL: f32 = 0.015_848_932; // -36 dBFS
const TONE_HZ: f64 = 440.0;
const LEADING_SILENCE_MS: u32 = 500;
const TONE_MS: u32 = 200;
const GAP_MS: u32 = 400;
const TRAILING_SILENCE_MS: u32 = 500;
const MAX_CHANNELS: usize = 8;
const MAX_CHANNEL_MASK: u32 = (1 << 18) - 1;
const MIN_SAMPLE_RATE: u32 = 8_000;
const MAX_SAMPLE_RATE: u32 = 192_000;
const RENDER_WAIT: Duration = Duration::from_millis(100);

#[derive(Clone, Debug, Serialize)]
pub struct ChannelTestStatus {
    pub test_id: String,
    pub endpoint_id: String,
    pub state: String,
    pub channel_index: Option<usize>,
    pub channel_count: usize,
    pub channel_name: Option<String>,
    pub channels: Vec<String>,
    pub channel_order_qualified: bool,
    pub detail: String,
}

#[derive(Clone, Debug)]
pub enum ChannelTestError {
    Busy,
    StaleEndpoint,
    Unsupported(String),
    Failed(String),
    NotFound,
}

struct TestEntry {
    status: Arc<Mutex<ChannelTestStatus>>,
    cancel: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct MixFormatInfo {
    channels: u16,
    sample_rate: u32,
    average_bytes_per_second: u32,
    bits_per_sample: u16,
    block_align: u16,
    channel_mask: u32,
    is_float: bool,
    channel_names: Vec<String>,
}

/// Owns at most one test worker and joins it before replacement or cancellation.
#[derive(Default)]
pub struct WindowsChannelTestManager {
    current: Mutex<Option<TestEntry>>,
}

impl WindowsChannelTestManager {
    pub fn start(&self, endpoint_id: String) -> Result<ChannelTestStatus, ChannelTestError> {
        let mut current = self.current.lock().map_err(|_| {
            ChannelTestError::Failed("channel-test manager lock is poisoned".to_owned())
        })?;
        if let Some(existing) = current.as_mut() {
            let state = existing
                .status
                .lock()
                .map(|status| status.state.clone())
                .unwrap_or_else(|_| "failed".to_owned());
            if state == "running" || state == "starting" {
                return Err(ChannelTestError::Busy);
            }
            if let Some(worker) = existing.worker.take() {
                let _ = worker.join();
            }
        }

        let test_id = Uuid::new_v4().to_string();
        let mix_format = match inspect_active_endpoint(&endpoint_id) {
            Ok(layout) => layout,
            Err(error) => return Err(error),
        };
        let channels = mix_format.channel_names.clone();
        let status = Arc::new(Mutex::new(ChannelTestStatus {
            test_id,
            endpoint_id,
            state: "starting".to_owned(),
            channel_index: None,
            channel_count: channels.len(),
            channel_name: None,
            channels,
            channel_order_qualified: false,
            detail: "Experimental channel-order test; Windows host validation is required."
                .to_owned(),
        }));
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_status = Arc::clone(&status);
        let worker_cancel = Arc::clone(&cancel);
        let endpoint_id = status
            .lock()
            .map_err(|_| {
                ChannelTestError::Failed("channel-test status lock is poisoned".to_owned())
            })?
            .endpoint_id
            .clone();
        let (startup_tx, startup_rx) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("ozma-wasapi-channel-test".to_owned())
            .spawn(move || {
                let result = run_test(
                    &endpoint_id,
                    mix_format,
                    worker_status.clone(),
                    worker_cancel.clone(),
                    startup_tx.clone(),
                );
                if let Err(error) = result {
                    if let Ok(mut status) = worker_status.lock() {
                        status.state = "failed".to_owned();
                        status.detail = error.clone();
                    }
                    let _ = startup_tx.send(Err(error));
                } else if let Ok(mut status) = worker_status.lock() {
                    status.state = if worker_cancel.load(Ordering::Acquire) {
                        "cancelled"
                    } else {
                        "completed"
                    }
                    .to_owned();
                    status.channel_index = None;
                    status.channel_name = None;
                    status.detail = if worker_cancel.load(Ordering::Acquire) {
                        "Channel test stopped by request.".to_owned()
                    } else {
                        "Channel sequence completed; acoustic output was not verified.".to_owned()
                    };
                }
            })
            .map_err(|error| {
                ChannelTestError::Failed(format!("could not start channel-test worker: {error}"))
            })?;
        *current = Some(TestEntry {
            status: Arc::clone(&status),
            cancel: Arc::clone(&cancel),
            worker: Some(worker),
        });
        drop(current);

        match startup_rx.recv_timeout(Duration::from_secs(8)) {
            Ok(Ok(())) => status.lock().map(|status| status.clone()).map_err(|_| {
                ChannelTestError::Failed("channel-test status lock is poisoned".to_owned())
            }),
            Ok(Err(error)) => Err(classify_start_error(error)),
            Err(error) => {
                let _ = self.cancel(&status.lock().map(|s| s.test_id.clone()).unwrap_or_default());
                Err(ChannelTestError::Failed(format!(
                    "channel-test startup timed out: {error}"
                )))
            }
        }
    }

    pub fn status(&self) -> Result<Option<ChannelTestStatus>, ChannelTestError> {
        let current = self.current.lock().map_err(|_| {
            ChannelTestError::Failed("channel-test manager lock is poisoned".to_owned())
        })?;
        current
            .as_ref()
            .map(|entry| {
                entry
                    .status
                    .lock()
                    .map(|status| status.clone())
                    .map_err(|_| {
                        ChannelTestError::Failed("channel-test status lock is poisoned".to_owned())
                    })
            })
            .transpose()
    }

    pub fn cancel(&self, test_id: &str) -> Result<ChannelTestStatus, ChannelTestError> {
        let mut current = self.current.lock().map_err(|_| {
            ChannelTestError::Failed("channel-test manager lock is poisoned".to_owned())
        })?;
        let Some(entry) = current.as_mut() else {
            return Err(ChannelTestError::NotFound);
        };
        let actual_id = entry
            .status
            .lock()
            .map_err(|_| {
                ChannelTestError::Failed("channel-test status lock is poisoned".to_owned())
            })?
            .test_id
            .clone();
        if actual_id != test_id {
            return Err(ChannelTestError::NotFound);
        }
        entry.cancel.store(true, Ordering::Release);
        if let Some(worker) = entry.worker.take() {
            let _ = worker.join();
        }
        entry
            .status
            .lock()
            .map(|status| status.clone())
            .map_err(|_| {
                ChannelTestError::Failed("channel-test status lock is poisoned".to_owned())
            })
    }
}

fn classify_start_error(error: String) -> ChannelTestError {
    if error.contains("not present") || error.contains("not active") {
        ChannelTestError::StaleEndpoint
    } else if error.starts_with("unsupported:") {
        ChannelTestError::Unsupported(error.trim_start_matches("unsupported:").trim().to_owned())
    } else {
        ChannelTestError::Failed(error)
    }
}

impl Drop for WindowsChannelTestManager {
    fn drop(&mut self) {
        if let Ok(current) = self.current.get_mut() {
            if let Some(entry) = current.as_mut() {
                entry.cancel.store(true, Ordering::Release);
                if let Some(worker) = entry.worker.take() {
                    let _ = worker.join();
                }
            }
        }
    }
}

struct ComGuard;

impl ComGuard {
    fn initialize() -> Result<Self, String> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .map(|_| Self)
            .map_err(|error| format!("could not initialize COM MTA for channel test: {error}"))
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn inspect_active_endpoint(endpoint_id: &str) -> Result<MixFormatInfo, ChannelTestError> {
    let _com = ComGuard::initialize().map_err(ChannelTestError::Failed)?;
    let raw_id = endpoint_id
        .strip_prefix("windows.wasapi:")
        .unwrap_or(endpoint_id);
    if raw_id.is_empty() || raw_id.len() > 2048 || raw_id.chars().any(char::is_control) {
        return Err(ChannelTestError::StaleEndpoint);
    }
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER) }.map_err(
            |error| ChannelTestError::Failed(format!("Core Audio initialization failed: {error}")),
        )?;
    let mut wide_id: Vec<u16> = raw_id.encode_utf16().collect();
    wide_id.push(0);
    let device = unsafe { enumerator.GetDevice(PCWSTR(wide_id.as_ptr())) }
        .map_err(|_| ChannelTestError::StaleEndpoint)?;
    let endpoint: IMMEndpoint = device.cast().map_err(|error| {
        ChannelTestError::Unsupported(format!("endpoint flow cannot be verified: {error}"))
    })?;
    if unsafe { endpoint.GetDataFlow() }.map_err(|error| {
        ChannelTestError::Failed(format!("could not read endpoint flow: {error}"))
    })? != eRender
    {
        return Err(ChannelTestError::Unsupported(
            "speaker test requires a render endpoint".to_owned(),
        ));
    }
    if unsafe { device.GetState() }.map_err(|error| ChannelTestError::Failed(error.to_string()))?
        != windows::Win32::Media::Audio::DEVICE_STATE_ACTIVE
    {
        return Err(ChannelTestError::StaleEndpoint);
    }
    let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }.map_err(|error| {
        ChannelTestError::Unsupported(format!("endpoint audio client unavailable: {error}"))
    })?;
    let mix_ptr = unsafe { client.GetMixFormat() }.map_err(|error| {
        ChannelTestError::Unsupported(format!("endpoint mix format unavailable: {error}"))
    })?;
    if mix_ptr.is_null() {
        return Err(ChannelTestError::Unsupported(
            "endpoint returned a null mix format".to_owned(),
        ));
    }
    let _mix_allocation = MixFormatAllocation(mix_ptr);
    parse_mix_format(mix_ptr).map_err(ChannelTestError::Unsupported)
}

struct MixFormatAllocation(*mut WAVEFORMATEX);

impl Drop for MixFormatAllocation {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(Some(self.0.cast())) };
    }
}

fn parse_mix_format(mix_ptr: *const WAVEFORMATEX) -> Result<MixFormatInfo, String> {
    let format = unsafe { ptr::read_unaligned(mix_ptr) };
    if format.wFormatTag != 0xfffe || format.cbSize < 22 {
        return Err("mix format is not WAVEFORMATEXTENSIBLE".to_owned());
    }
    let ext = unsafe { ptr::read_unaligned(mix_ptr.cast::<WAVEFORMATEXTENSIBLE>()) };
    let channel_mask = unsafe { ptr::addr_of!(ext.dwChannelMask).read_unaligned() };
    let sub_format = unsafe { ptr::addr_of!(ext.SubFormat).read_unaligned() };
    let valid_bits = unsafe { ptr::addr_of!(ext.Samples.wValidBitsPerSample).read_unaligned() };
    let channels = format.nChannels;
    let block_align = format.nBlockAlign;
    let sample_rate = format.nSamplesPerSec;
    let average_bytes_per_second = format.nAvgBytesPerSec;
    let bits = format.wBitsPerSample;
    if channels == 0
        || channels as usize > MAX_CHANNELS
        || channel_mask == 0
        || channel_mask & !MAX_CHANNEL_MASK != 0
    {
        return Err(
            "mix format channel mask is empty or contains unknown speaker positions".to_owned(),
        );
    }
    if channel_mask.count_ones() as u16 != channels {
        return Err("channel mask population does not exactly match channel count".to_owned());
    }
    let pcm = sub_format == GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71)
        && bits == 16
        && valid_bits == 16;
    let float = sub_format == GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71)
        && bits == 32
        && valid_bits == 32;
    let bytes_per_sample = if pcm {
        2
    } else if float {
        4
    } else {
        return Err("only PCM16 and IEEE float32 mix formats are supported".to_owned());
    };
    if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&sample_rate)
        || block_align != channels * bytes_per_sample
        || sample_rate.checked_mul(block_align as u32) != Some(average_bytes_per_second)
    {
        return Err(
            "mix format sample rate, average byte rate, or block alignment is inconsistent"
                .to_owned(),
        );
    }
    let channel_names = channel_labels(channel_mask)
        .ok_or_else(|| "channel mask contains an unrecognized speaker position".to_owned())?;
    Ok(MixFormatInfo {
        channels,
        sample_rate,
        average_bytes_per_second,
        bits_per_sample: bits,
        block_align,
        channel_mask,
        is_float: float,
        channel_names,
    })
}

fn channel_labels(mask: u32) -> Option<Vec<String>> {
    const BITS: &[(u32, &str)] = &[
        (0x00001, "Front left"),
        (0x00002, "Front right"),
        (0x00004, "Front center"),
        (0x00008, "Low frequency"),
        (0x00010, "Back left"),
        (0x00020, "Back right"),
        (0x00040, "Front left of center"),
        (0x00080, "Front right of center"),
        (0x00100, "Back center"),
        (0x00200, "Side left"),
        (0x00400, "Side right"),
        (0x00800, "Top center"),
        (0x01000, "Top front left"),
        (0x02000, "Top front center"),
        (0x04000, "Top front right"),
        (0x08000, "Top back left"),
        (0x10000, "Top back center"),
        (0x20000, "Top back right"),
    ];
    let mut known = 0;
    let names: Vec<String> = BITS
        .iter()
        .filter_map(|(bit, name)| {
            if mask & bit != 0 {
                known |= bit;
                Some((*name).to_owned())
            } else {
                None
            }
        })
        .collect();
    (known == mask && names.len() <= MAX_CHANNELS).then_some(names)
}

fn run_test(
    endpoint_id: &str,
    expected_format: MixFormatInfo,
    status: Arc<Mutex<ChannelTestStatus>>,
    cancel: Arc<AtomicBool>,
    startup: mpsc::SyncSender<Result<(), String>>,
) -> Result<(), String> {
    let _com = ComGuard::initialize()?;
    let raw_id = endpoint_id
        .strip_prefix("windows.wasapi:")
        .unwrap_or(endpoint_id);
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER) }
            .map_err(|error| format!("Core Audio initialization failed: {error}"))?;
    let mut wide_id: Vec<u16> = raw_id.encode_utf16().collect();
    wide_id.push(0);
    let device = unsafe { enumerator.GetDevice(PCWSTR(wide_id.as_ptr())) }
        .map_err(|_| "endpoint is not present".to_owned())?;
    let endpoint: IMMEndpoint = device
        .cast()
        .map_err(|error| format!("unsupported: endpoint flow cannot be verified: {error}"))?;
    if unsafe { endpoint.GetDataFlow() }.map_err(|error| error.to_string())? != eRender {
        return Err("unsupported: speaker test requires a render endpoint".to_owned());
    }
    if unsafe { device.GetState() }.map_err(|error| error.to_string())?
        != windows::Win32::Media::Audio::DEVICE_STATE_ACTIVE
    {
        return Err("endpoint is not active".to_owned());
    }
    let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
        .map_err(|error| format!("unsupported: endpoint audio client unavailable: {error}"))?;
    let mix_ptr = unsafe { client.GetMixFormat() }
        .map_err(|error| format!("unsupported: endpoint mix format unavailable: {error}"))?;
    if mix_ptr.is_null() {
        return Err("unsupported: null endpoint mix format".to_owned());
    }
    let _mix_allocation = MixFormatAllocation(mix_ptr);
    let actual_format =
        parse_mix_format(mix_ptr).map_err(|error| format!("unsupported: {error}"))?;
    if actual_format != expected_format {
        return Err(
            "unsupported: endpoint mix format changed after validation; retry with fresh inventory"
                .to_owned(),
        );
    }
    let bytes_per_sample = expected_format.bits_per_sample as usize / 8;
    unsafe { client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 2_000_000, 0, mix_ptr, None) }
        .map_err(|error| {
            format!("unsupported: endpoint rejected the exact shared-mode mix format: {error}")
        })?;
    let buffer_frames = unsafe { client.GetBufferSize() }.map_err(|error| error.to_string())?;
    if buffer_frames == 0 {
        return Err("WASAPI reported an empty render buffer".to_owned());
    }
    if buffer_frames < (expected_format.sample_rate / 100).max(1) {
        return Err(
            "unsupported: render buffer is smaller than the bounded 10 ms test packet".to_owned(),
        );
    }
    let render: IAudioRenderClient = unsafe { client.GetService() }
        .map_err(|error| format!("could not acquire WASAPI render client: {error}"))?;
    unsafe { client.Start() }
        .map_err(|error| format!("could not start channel-test stream: {error}"))?;
    let _stop_client = AudioClientStopGuard(&client);
    {
        let mut state = status
            .lock()
            .map_err(|_| "channel-test status lock is poisoned".to_owned())?;
        state.state = "running".to_owned();
    }
    startup
        .send(Ok(()))
        .map_err(|_| "channel-test start request closed".to_owned())?;
    let sample_rate = expected_format.sample_rate;
    let block_align = expected_format.block_align as usize;
    let pcm16 = !expected_format.is_float;
    let float32 = expected_format.is_float;
    let result = (|| {
        write_silence(
            &render,
            &client,
            buffer_frames,
            sample_rate,
            LEADING_SILENCE_MS,
            &cancel,
        )?;
        for (index, name) in expected_format.channel_names.iter().enumerate() {
            if cancel.load(Ordering::Acquire) {
                return Ok(());
            }
            if let Ok(mut state) = status.lock() {
                state.channel_index = Some(index);
                state.channel_name = Some(name.clone());
            }
            write_tone(
                &render,
                &client,
                buffer_frames,
                sample_rate,
                block_align,
                bytes_per_sample,
                index,
                pcm16,
                float32,
                TONE_MS,
                &cancel,
            )?;
            write_silence(
                &render,
                &client,
                buffer_frames,
                sample_rate,
                GAP_MS,
                &cancel,
            )?;
        }
        write_silence(
            &render,
            &client,
            buffer_frames,
            sample_rate,
            TRAILING_SILENCE_MS,
            &cancel,
        )
    })();
    result
}

struct AudioClientStopGuard<'a>(&'a IAudioClient);

impl Drop for AudioClientStopGuard<'_> {
    fn drop(&mut self) {
        let _ = unsafe { self.0.Stop() };
    }
}

fn write_silence(
    render: &IAudioRenderClient,
    client: &IAudioClient,
    buffer_frames: u32,
    sample_rate: u32,
    duration_ms: u32,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let mut frames = ((sample_rate as u64 * duration_ms as u64) / 1000) as u32;
    let packet = (sample_rate / 100).max(1).min(buffer_frames);
    while frames > 0 && !cancel.load(Ordering::Acquire) {
        let count = frames.min(packet);
        submit_silence(render, client, buffer_frames, count, cancel)?;
        frames -= count;
    }
    Ok(())
}

fn submit_silence(
    render: &IAudioRenderClient,
    client: &IAudioClient,
    buffer_frames: u32,
    frames: u32,
    cancel: &AtomicBool,
) -> Result<(), String> {
    wait_for_space(client, buffer_frames, frames, cancel)?;
    if cancel.load(Ordering::Acquire) {
        return Ok(());
    }
    let _buffer = unsafe { render.GetBuffer(frames) }.map_err(|error| error.to_string())?;
    if _buffer.is_null() {
        let _ = unsafe { render.ReleaseBuffer(frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) };
        return Err("WASAPI returned a null silence buffer".to_owned());
    }
    unsafe { render.ReleaseBuffer(frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) }
        .map_err(|error| format!("could not submit test silence: {error}"))
}

#[allow(clippy::too_many_arguments)]
fn write_tone(
    render: &IAudioRenderClient,
    client: &IAudioClient,
    buffer_frames: u32,
    sample_rate: u32,
    block_align: usize,
    bytes_per_sample: usize,
    active_channel: usize,
    pcm16: bool,
    float32: bool,
    duration_ms: u32,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let mut frames_left = ((sample_rate as u64 * duration_ms as u64) / 1000) as u32;
    let packet_limit = (sample_rate / 100).max(1).min(buffer_frames);
    let mut phase = 0.0_f64;
    while frames_left > 0 && !cancel.load(Ordering::Acquire) {
        let frames = frames_left.min(packet_limit);
        wait_for_space(client, buffer_frames, frames, cancel)?;
        if cancel.load(Ordering::Acquire) {
            break;
        }
        let output = unsafe { render.GetBuffer(frames) }.map_err(|error| error.to_string())?;
        if output.is_null() {
            let _ = unsafe { render.ReleaseBuffer(frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) };
            return Err("WASAPI returned a null channel-test buffer".to_owned());
        }
        let byte_len = frames as usize * block_align;
        let data = unsafe { std::slice::from_raw_parts_mut(output, byte_len) };
        data.fill(0);
        for frame in 0..frames as usize {
            let sample = (phase.sin() * TEST_LEVEL as f64) as f32;
            phase += std::f64::consts::TAU * TONE_HZ / sample_rate as f64;
            if phase >= std::f64::consts::TAU {
                phase %= std::f64::consts::TAU;
            }
            let offset = frame * block_align + active_channel * bytes_per_sample;
            if pcm16 {
                let encoded = (sample * i16::MAX as f32).round() as i16;
                data[offset..offset + 2].copy_from_slice(&encoded.to_le_bytes());
            } else if float32 {
                data[offset..offset + 4].copy_from_slice(&sample.to_le_bytes());
            }
        }
        unsafe { render.ReleaseBuffer(frames, 0) }
            .map_err(|error| format!("could not submit channel-test tone: {error}"))?;
        frames_left -= frames;
    }
    Ok(())
}

fn wait_for_space(
    client: &IAudioClient,
    buffer_frames: u32,
    frames: u32,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let deadline = std::time::Instant::now() + RENDER_WAIT;
    loop {
        if cancel.load(Ordering::Acquire) {
            return Ok(());
        }
        let padding = unsafe { client.GetCurrentPadding() }
            .map_err(|error| format!("could not read channel-test render padding: {error}"))?;
        if buffer_frames.saturating_sub(padding) >= frames {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            return Err("WASAPI render buffer remained full during channel test".to_owned());
        }
        thread::sleep(Duration::from_millis(2));
    }
}
