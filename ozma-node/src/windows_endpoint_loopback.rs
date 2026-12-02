// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Bounded WASAPI loopback capture from one selected render endpoint.
//!
//! Endpoint loopback includes every render stream on the chosen endpoint; it
//! does not identify or isolate applications. This is capture-only and is not
//! connected to route APIs or reported as route realization.

use std::mem::size_of;
use std::ptr;
use std::slice;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows::core::{GUID, PCWSTR, PWSTR};
use windows::Win32::Media::Audio::{
    eRender, IAudioCaptureClient, IAudioClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_LOOPBACK, DEVICE_STATE_ACTIVE, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
    WAVE_FORMAT_PCM,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};

const CHANNEL_CAPACITY: usize = 8;
const MAX_FORMAT_BYTES: usize = 256;
const MAX_PACKET_FRAMES: u32 = 8192;
const MAX_PACKET_BYTES: usize = 1024 * 1024;
const MAX_CHANNEL_MASK: u32 = (1 << 18) - 1;
const STARTUP_TIMEOUT: Duration = Duration::from_secs(10);
const POLL_INTERVAL: Duration = Duration::from_millis(5);

/// Supported shared-mode format returned by the selected render endpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndpointLoopbackFormat {
    pub format_tag: u16,
    pub sub_format_guid: Option<String>,
    pub channels: u16,
    pub sample_rate_hz: u32,
    pub bits_per_sample: u16,
    pub block_align: u16,
    pub channel_mask: Option<u32>,
    /// Exact WAVEFORMATEX/WAVEFORMATEXTENSIBLE bytes returned by Windows.
    pub wave_format_bytes: Vec<u8>,
}

/// A captured packet in the endpoint's native mix format.
#[derive(Clone, Debug)]
pub struct EndpointLoopbackChunk {
    pub frame_count: u32,
    /// Core Audio's capture-clock position for the first frame, in 100 ns units.
    pub qpc_position_100ns: Option<u64>,
    pub data: Vec<u8>,
    pub silent: bool,
}

/// Owns one bounded endpoint-loopback capture worker.
pub struct WindowsEndpointLoopbackCapture {
    /// Stable Ozma endpoint ID (or the raw Core Audio endpoint ID) supplied at
    /// startup. The worker resolves it again through MMDevice APIs.
    pub endpoint_id: String,
    pub format: EndpointLoopbackFormat,
    chunks: Option<mpsc::Receiver<Result<EndpointLoopbackChunk, String>>>,
    errors: mpsc::Receiver<String>,
    cancel: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl WindowsEndpointLoopbackCapture {
    /// Start shared-mode loopback capture from one active render endpoint.
    ///
    /// The endpoint ID may be the namespaced `windows.wasapi:<id>` returned by
    /// Ozma's Windows graph or a raw MMDevice endpoint ID. The queue has a fixed
    /// capacity and full-queue packets are dropped rather than accumulating.
    pub fn start(endpoint_id: String) -> Result<Self, String> {
        let raw_id = raw_endpoint_id(&endpoint_id)?;
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let (chunk_tx, chunk_rx) = mpsc::sync_channel(CHANNEL_CAPACITY);
        let (startup_tx, startup_rx) = mpsc::sync_channel(1);
        let (error_tx, error_rx) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("ozma-wasapi-endpoint-loopback".to_owned())
            .spawn(move || {
                let result = capture_loop(raw_id, worker_cancel, chunk_tx, startup_tx.clone());
                if let Err(error) = result {
                    let _ = startup_tx.try_send(Err(error.clone()));
                    let _ = error_tx.send(error);
                }
            })
            .map_err(|error| format!("could not start endpoint-loopback worker: {error}"))?;
        let format = match startup_rx.recv_timeout(STARTUP_TIMEOUT) {
            Ok(Ok(format)) => format,
            Ok(Err(error)) => {
                cancel.store(true, Ordering::Release);
                let _ = worker.join();
                return Err(error);
            }
            Err(error) => {
                cancel.store(true, Ordering::Release);
                let _ = worker.join();
                return Err(format!("endpoint-loopback startup timed out: {error}"));
            }
        };
        Ok(Self {
            endpoint_id,
            format,
            chunks: Some(chunk_rx),
            errors: error_rx,
            cancel,
            worker: Some(worker),
        })
    }

    /// Transfer the bounded packet receiver to one consumer.
    pub fn take_chunks(
        &mut self,
    ) -> Result<mpsc::Receiver<Result<EndpointLoopbackChunk, String>>, String> {
        self.chunks
            .take()
            .ok_or_else(|| "endpoint-loopback chunks were already transferred".to_owned())
    }

    /// Receive a terminal capture error, if the worker has stopped on one.
    pub fn try_error(&self) -> Option<String> {
        self.errors.try_recv().ok()
    }

    /// Request cancellation and wait for Core Audio resources to be released.
    pub fn stop(mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for WindowsEndpointLoopbackCapture {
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
            .map_err(|error| format!("could not initialize COM MTA: {error}"))
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn raw_endpoint_id(endpoint_id: &str) -> Result<String, String> {
    let id = endpoint_id
        .strip_prefix("windows.wasapi:")
        .unwrap_or(endpoint_id);
    if id.is_empty() || id.len() > 32_767 || id.contains('\0') {
        return Err("endpoint ID is empty or exceeds the supported bound".to_owned());
    }
    Ok(id.to_owned())
}

fn capture_loop(
    endpoint_id: String,
    cancel: Arc<AtomicBool>,
    chunks: mpsc::SyncSender<Result<EndpointLoopbackChunk, String>>,
    startup: mpsc::SyncSender<Result<EndpointLoopbackFormat, String>>,
) -> Result<(), String> {
    let _com = ComGuard::initialize()?;
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER) }
            .map_err(|error| format!("could not create Core Audio enumerator: {error}"))?;
    let mut wide_id = endpoint_id.encode_utf16().collect::<Vec<_>>();
    wide_id.push(0);
    let device: IMMDevice = unsafe { enumerator.GetDevice(PCWSTR(wide_id.as_ptr())) }
        .map_err(|error| format!("could not resolve render endpoint: {error}"))?;
    let actual_id = take_pwstr(
        unsafe { device.GetId() }
            .map_err(|error| format!("could not read resolved endpoint ID: {error}"))?,
    )?;
    if actual_id != endpoint_id {
        return Err("MMDevice returned an endpoint ID different from the requested ID".to_owned());
    }
    let state = unsafe { device.GetState() }
        .map_err(|error| format!("could not read render endpoint state: {error}"))?;
    if state != DEVICE_STATE_ACTIVE {
        return Err("selected render endpoint is not active".to_owned());
    }
    let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
        .map_err(|error| format!("could not activate render endpoint: {error}"))?;
    let format_ptr = unsafe { client.GetMixFormat() }
        .map_err(|error| format!("could not read endpoint mix format: {error}"))?;
    if format_ptr.is_null() {
        return Err("endpoint returned a null mix format".to_owned());
    }
    let format = match unsafe { copy_supported_format(format_ptr) } {
        Ok(format) => format,
        Err(error) => {
            unsafe { CoTaskMemFree(Some(format_ptr.cast())) };
            return Err(error);
        }
    };
    let initialization = unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK,
            10_000_000,
            0,
            format_ptr,
            None,
        )
    };
    unsafe { CoTaskMemFree(Some(format_ptr.cast())) };
    initialization.map_err(|error| format!("could not initialize endpoint loopback: {error}"))?;
    let capture: IAudioCaptureClient = unsafe { client.GetService() }
        .map_err(|error| format!("could not acquire endpoint capture client: {error}"))?;
    unsafe { client.Start() }
        .map_err(|error| format!("could not start endpoint loopback: {error}"))?;
    startup
        .send(Ok(format.clone()))
        .map_err(|_| "endpoint-loopback startup receiver closed".to_owned())?;

    let error_tx = chunks.clone();
    let result = capture_packets(&capture, &format, cancel, chunks);
    unsafe { client.Stop() }.ok();
    if let Err(error) = &result {
        let _ = error_tx.try_send(Err(error.clone()));
    }
    result
}

fn capture_packets(
    capture: &IAudioCaptureClient,
    format: &EndpointLoopbackFormat,
    cancel: Arc<AtomicBool>,
    chunks: mpsc::SyncSender<Result<EndpointLoopbackChunk, String>>,
) -> Result<(), String> {
    while !cancel.load(Ordering::Acquire) {
        let mut packet_frames = unsafe { capture.GetNextPacketSize() }
            .map_err(|error| format!("could not read endpoint packet size: {error}"))?;
        while packet_frames > 0 {
            if cancel.load(Ordering::Acquire) {
                break;
            }
            let mut data = ptr::null_mut();
            let mut frames = 0;
            let mut flags = 0;
            let mut qpc_position_100ns = 0_u64;
            unsafe {
                capture.GetBuffer(
                    &mut data,
                    &mut frames,
                    &mut flags,
                    None,
                    Some(&mut qpc_position_100ns),
                )
            }
            .map_err(|error| format!("could not acquire endpoint packet: {error}"))?;
            let byte_count = (frames as usize)
                .checked_mul(format.block_align as usize)
                .ok_or_else(|| "endpoint packet byte count overflowed".to_owned())?;
            let silent = flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0;
            let qpc_position = (flags & (AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32) == 0)
                .then_some(qpc_position_100ns);
            let packet = if !packet_within_bounds(frames, byte_count) {
                unsafe { capture.ReleaseBuffer(frames) }
                    .map_err(|error| format!("could not release oversized packet: {error}"))?;
                return Err("endpoint packet exceeds the configured size bound".to_owned());
            } else if silent {
                EndpointLoopbackChunk {
                    frame_count: frames,
                    qpc_position_100ns: qpc_position,
                    data: vec![0; byte_count],
                    silent: true,
                }
            } else if data.is_null() && byte_count > 0 {
                unsafe { capture.ReleaseBuffer(frames) }
                    .map_err(|error| format!("could not release invalid packet: {error}"))?;
                return Err("Core Audio returned a null non-silent endpoint packet".to_owned());
            } else {
                EndpointLoopbackChunk {
                    frame_count: frames,
                    qpc_position_100ns: qpc_position,
                    data: unsafe { slice::from_raw_parts(data, byte_count) }.to_vec(),
                    silent: false,
                }
            };
            unsafe { capture.ReleaseBuffer(frames) }
                .map_err(|error| format!("could not release endpoint packet: {error}"))?;
            match chunks.try_send(Ok(packet)) {
                Ok(()) => {}
                Err(mpsc::TrySendError::Full(_)) => {} // Drop under backpressure.
                Err(mpsc::TrySendError::Disconnected(_)) => return Ok(()),
            }
            packet_frames = unsafe { capture.GetNextPacketSize() }
                .map_err(|error| format!("could not read next endpoint packet size: {error}"))?;
        }
        thread::sleep(POLL_INTERVAL);
    }
    Ok(())
}

unsafe fn copy_supported_format(
    format: *const WAVEFORMATEX,
) -> Result<EndpointLoopbackFormat, String> {
    if format.is_null() {
        return Err("endpoint format pointer is null".to_owned());
    }
    let value = ptr::read_unaligned(format);
    let format_tag = value.wFormatTag;
    let channels = value.nChannels;
    let sample_rate_hz = value.nSamplesPerSec;
    let bits_per_sample = value.wBitsPerSample;
    let block_align = value.nBlockAlign;
    let extension_size = value.cbSize;
    let format_size = size_of::<WAVEFORMATEX>()
        .checked_add(extension_size as usize)
        .ok_or_else(|| "endpoint format size overflowed".to_owned())?;
    if format_size > MAX_FORMAT_BYTES {
        return Err("endpoint format description exceeds the configured bound".to_owned());
    }
    let (sub_format, channel_mask, valid_bits) = if format_tag == 0xfffe {
        if extension_size < 22 {
            return Err("extensible endpoint format is missing required fields".to_owned());
        }
        let extensible_ptr = format.cast::<WAVEFORMATEXTENSIBLE>();
        let sub_format = ptr::addr_of!((*extensible_ptr).SubFormat).read_unaligned();
        let channel_mask = ptr::addr_of!((*extensible_ptr).dwChannelMask).read_unaligned();
        let valid_bits =
            ptr::addr_of!((*extensible_ptr).Samples.wValidBitsPerSample).read_unaligned();
        if channel_mask == 0 || channel_mask.count_ones() != u32::from(channels) {
            return Err("extensible endpoint format has an ambiguous channel mask".to_owned());
        }
        if valid_bits != bits_per_sample {
            return Err("endpoint mix format has a non-container valid-bit width".to_owned());
        }
        (Some(sub_format), Some(channel_mask), valid_bits)
    } else {
        (None, None, bits_per_sample)
    };
    validate_format_description(
        format_tag,
        channels,
        sample_rate_hz,
        bits_per_sample,
        block_align,
        value.nAvgBytesPerSec,
        extension_size,
        sub_format,
        valid_bits,
        channel_mask,
    )?;
    let wave_format_bytes = slice::from_raw_parts(format.cast::<u8>(), format_size).to_vec();
    let sub_format_guid = sub_format.map(|guid| format!("{guid:?}"));
    Ok(EndpointLoopbackFormat {
        format_tag,
        sub_format_guid,
        channels,
        sample_rate_hz,
        bits_per_sample,
        block_align,
        channel_mask,
        wave_format_bytes,
    })
}

#[allow(clippy::too_many_arguments)]
fn validate_format_description(
    format_tag: u16,
    channels: u16,
    sample_rate_hz: u32,
    bits_per_sample: u16,
    block_align: u16,
    average_bytes_per_sec: u32,
    extension_size: u16,
    sub_format: Option<GUID>,
    valid_bits: u16,
    channel_mask: Option<u32>,
) -> Result<(), String> {
    if channels == 0 || channels > 8 || !(8_000..=192_000).contains(&sample_rate_hz) {
        return Err(
            "endpoint mix format has an unsupported channel count or sample rate".to_owned(),
        );
    }
    if block_align == 0 || block_align > 64 || bits_per_sample == 0 || bits_per_sample > 64 {
        return Err("endpoint mix format has an unsupported sample layout".to_owned());
    }
    if !matches!(format_tag as u32, WAVE_FORMAT_PCM | 3 | 0xfffe) {
        return Err(format!(
            "unsupported endpoint mix format tag {format_tag:#x}"
        ));
    }
    let extensible = format_tag == 0xfffe;
    if extensible {
        if extension_size < 22 || valid_bits != bits_per_sample {
            return Err("endpoint mix format has invalid extensible fields".to_owned());
        }
        if !channel_mask.is_some_and(|mask| {
            mask != 0 && mask & !MAX_CHANNEL_MASK == 0 && mask.count_ones() == u32::from(channels)
        }) {
            return Err("extensible endpoint format has an ambiguous channel mask".to_owned());
        }
    } else {
        if channels > 2 {
            return Err(
                "multichannel non-extensible endpoint format has ambiguous channel order"
                    .to_owned(),
            );
        }
        if extension_size != 0
            || sub_format.is_some()
            || channel_mask.is_some()
            || valid_bits != bits_per_sample
        {
            return Err(
                "non-extensible endpoint format has unexpected extension fields".to_owned(),
            );
        }
    }
    let pcm_guid = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
    let float_guid = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
    let encoding_is_supported = match format_tag as u32 {
        WAVE_FORMAT_PCM => sub_format.is_none() && matches!(bits_per_sample, 8 | 16 | 24 | 32),
        3 => sub_format.is_none() && bits_per_sample == 32,
        0xfffe => match sub_format {
            Some(guid) if guid == pcm_guid => matches!(bits_per_sample, 8 | 16 | 24 | 32),
            Some(guid) if guid == float_guid => bits_per_sample == 32,
            _ => false,
        },
        _ => false,
    };
    if !encoding_is_supported {
        return Err("endpoint mix format is not recognized PCM or IEEE float".to_owned());
    }
    let expected_align = u32::from(channels)
        .checked_mul(u32::from(bits_per_sample).div_ceil(8))
        .ok_or_else(|| "endpoint block alignment overflowed".to_owned())?;
    if expected_align != u32::from(block_align)
        || u64::from(average_bytes_per_sec) != u64::from(sample_rate_hz) * u64::from(block_align)
    {
        return Err("endpoint mix format has inconsistent frame alignment".to_owned());
    }
    Ok(())
}

fn take_pwstr(value: PWSTR) -> Result<String, String> {
    if value.is_null() {
        return Err("Windows returned a null endpoint ID".to_owned());
    }
    let result = unsafe { value.to_string() }
        .map_err(|error| format!("endpoint ID is not valid UTF-16: {error}"));
    unsafe { CoTaskMemFree(Some(value.0.cast())) };
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pcm_format(
        channels: u16,
        sample_rate_hz: u32,
        bits_per_sample: u16,
    ) -> EndpointLoopbackFormat {
        let block_align = channels * (bits_per_sample / 8);
        EndpointLoopbackFormat {
            format_tag: WAVE_FORMAT_PCM as u16,
            sub_format_guid: None,
            channels,
            sample_rate_hz,
            bits_per_sample,
            block_align,
            channel_mask: None,
            wave_format_bytes: vec![0; size_of::<WAVEFORMATEX>()],
        }
    }

    #[test]
    fn endpoint_id_accepts_namespaced_and_raw_ids_but_rejects_invalid_input() {
        assert_eq!(
            raw_endpoint_id("windows.wasapi:device-id").unwrap(),
            "device-id"
        );
        assert_eq!(raw_endpoint_id("device-id").unwrap(), "device-id");
        assert!(raw_endpoint_id("").is_err());
        assert!(raw_endpoint_id("bad\0id").is_err());
    }

    #[test]
    fn endpoint_packet_limits_are_bounded_by_frames_and_bytes() {
        let format = pcm_format(8, 48_000, 32);
        let byte_count = (MAX_PACKET_FRAMES as usize) * format.block_align as usize;
        assert!(packet_within_bounds(MAX_PACKET_FRAMES, byte_count));
        assert!(!packet_within_bounds(MAX_PACKET_FRAMES + 1, byte_count));
        assert!(!packet_within_bounds(1, MAX_PACKET_BYTES + 1));
    }

    #[test]
    fn format_validation_accepts_stereo_pcm_and_rejects_ambiguous_multichannel() {
        assert!(validate_format_description(
            WAVE_FORMAT_PCM as u16,
            2,
            48_000,
            16,
            4,
            192_000,
            0,
            None,
            16,
            None,
        )
        .is_ok());
        assert!(validate_format_description(
            WAVE_FORMAT_PCM as u16,
            6,
            48_000,
            16,
            12,
            576_000,
            0,
            None,
            16,
            None,
        )
        .is_err());

        let pcm_guid = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
        assert!(validate_format_description(
            0xfffe,
            6,
            48_000,
            32,
            24,
            1_152_000,
            22,
            Some(pcm_guid),
            32,
            Some(0x3f),
        )
        .is_ok());
        assert!(validate_format_description(
            0xfffe,
            6,
            48_000,
            32,
            24,
            1_152_000,
            22,
            Some(pcm_guid),
            32,
            None,
        )
        .is_err());
        assert!(validate_format_description(
            0xfffe,
            6,
            48_000,
            32,
            24,
            1_152_000,
            22,
            Some(pcm_guid),
            32,
            Some((1 << 18) | 0x3f),
        )
        .is_err());
    }
}

fn packet_within_bounds(frames: u32, bytes: usize) -> bool {
    frames > 0 && frames <= MAX_PACKET_FRAMES && bytes > 0 && bytes <= MAX_PACKET_BYTES
}
