// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Bounded Windows process-loopback capture spike.
//!
//! This is deliberately separate from `ozma-audio`: it returns raw shared-mode
//! capture packets and does not route or render audio. Windows process loopback
//! targets a process tree, so descendants of the requested PID are included.

use std::mem::{size_of, ManuallyDrop};
use std::ptr;
use std::slice;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows::core::{implement, Error, IUnknown, Interface, GUID, HRESULT, PROPVARIANT, PWSTR};
use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Media::Audio::{
    ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IAudioCaptureClient, IAudioClient,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_LOOPBACK, AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
    AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
    WAVEFORMATEX, WAVE_FORMAT_PCM,
};
use windows::Win32::System::Com::{
    CoInitializeEx, CoTaskMemAlloc, CoTaskMemFree, CoUninitialize, COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, WaitForSingleObject, PROCESS_NAME_FORMAT,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
};

const CHANNEL_CAPACITY: usize = 8;
const MAX_PACKET_FRAMES: u32 = 8192;
const MAX_PACKET_BYTES: usize = 1024 * 1024;
const ACTIVATION_TIMEOUT: Duration = Duration::from_secs(8);
const STARTUP_TIMEOUT: Duration = Duration::from_secs(12);
/// Minimum Windows build with process-loopback activation support.
pub const MINIMUM_SUPPORTED_BUILD: u32 = 20_348;

/// Verify the runtime supports Windows process-loopback activation without
/// opening or muting any audio session.
pub fn check_runtime_support() -> Result<(), String> {
    check_minimum_windows_build()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessLoopbackFormat {
    pub format_tag: u16,
    pub sub_format_guid: Option<String>,
    /// Exact supported sample representation; `None` means relay gain/mute
    /// must fail closed for this format.
    pub sample_encoding: Option<ozma_audio::gain::SampleEncoding>,
    pub channels: u16,
    /// Exact speaker-position mask when Windows supplies a WAVEFORMATEXTENSIBLE
    /// format. `None` means channel ordering is not established by the capture
    /// format and multi-source synchronization must fail closed for wide layouts.
    pub channel_mask: Option<u32>,
    pub sample_rate_hz: u32,
    pub bits_per_sample: u16,
    pub block_align: u16,
    /// Exact WAVEFORMATEX/WAVEFORMATEXTENSIBLE bytes for shared-mode rendering.
    pub wave_format_bytes: Vec<u8>,
}

#[derive(Debug)]
pub struct ProcessLoopbackChunk {
    pub frame_count: u32,
    /// Core Audio's QPC position for the first frame, in 100 ns units.
    /// This is a capture-clock timestamp, not an end-to-end latency value.
    pub qpc_position_100ns: Option<u64>,
    /// Interleaved bytes in the exact format reported by `ProcessLoopbackFormat`.
    pub data: Vec<u8>,
    pub silent: bool,
    /// Optional return path for bounded render-buffer pools. Cloned capture
    /// fan-out packets intentionally drop this handle so cloned bytes are not
    /// incorrectly returned to a producer-owned pool.
    pub(crate) return_buffer: Option<mpsc::SyncSender<Vec<u8>>>,
}

impl Clone for ProcessLoopbackChunk {
    fn clone(&self) -> Self {
        Self {
            frame_count: self.frame_count,
            qpc_position_100ns: self.qpc_position_100ns,
            data: self.data.clone(),
            silent: self.silent,
            return_buffer: None,
        }
    }
}

impl Drop for ProcessLoopbackChunk {
    fn drop(&mut self) {
        if let Some(return_buffer) = self.return_buffer.take() {
            let bytes = std::mem::take(&mut self.data);
            let _ = return_buffer.try_send(bytes);
        }
    }
}

pub struct WindowsProcessLoopbackCapture {
    pub target_pid: u32,
    /// Windows captures the selected process and its descendants as one tree.
    pub includes_process_tree: bool,
    pub format: ProcessLoopbackFormat,
    chunks: Option<mpsc::Receiver<Result<ProcessLoopbackChunk, String>>>,
    cancel: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl WindowsProcessLoopbackCapture {
    /// Confirm that a route joining an existing capture group still resolves
    /// to the same verified executable or packaged-app identity and a live process.
    pub fn verify_running_identity(
        target_pid: u32,
        expected_application_id: &str,
    ) -> Result<(), String> {
        if target_pid == 0 {
            return Err("target PID must be nonzero".to_owned());
        }
        let process = ProcessGuard(
            unsafe {
                OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                    false,
                    target_pid,
                )
            }
            .map_err(|error| format!("target PID {target_pid} is not accessible: {error}"))?,
        );
        verify_process_application_identity_handle(process.0, expected_application_id)
    }

    /// Start capture for a currently running process. Queue capacity is fixed
    /// and packets are dropped when the consumer cannot keep up.
    pub fn start(target_pid: u32) -> Result<Self, String> {
        Self::start_inner(target_pid, None)
    }

    /// Start capture only if the opened process handle exactly matches the
    /// durable executable path or packaged-app AUMID selector.
    pub fn start_verified(
        target_pid: u32,
        expected_application_id: String,
    ) -> Result<Self, String> {
        validate_process_application_identity(&expected_application_id)?;
        Self::start_inner(target_pid, Some(expected_application_id))
    }

    fn start_inner(
        target_pid: u32,
        expected_application_identity: Option<String>,
    ) -> Result<Self, String> {
        if target_pid == 0 {
            return Err("target PID must be nonzero".to_owned());
        }
        check_minimum_windows_build()?;
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let (chunk_tx, chunk_rx) = mpsc::sync_channel(CHANNEL_CAPACITY);
        let (startup_tx, startup_rx) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name(format!("ozma-process-loopback-{target_pid}"))
            .spawn(move || {
                capture_worker(
                    target_pid,
                    expected_application_identity,
                    worker_cancel,
                    chunk_tx,
                    startup_tx,
                );
            })
            .map_err(|error| format!("could not start process-loopback worker: {error}"))?;
        let format = match startup_rx.recv_timeout(STARTUP_TIMEOUT) {
            Ok(Ok(format)) => format,
            Ok(Err(error)) => {
                cancel.store(true, Ordering::Release);
                let _ = worker.join();
                return Err(error);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                cancel.store(true, Ordering::Release);
                // A synchronous Core Audio call may stall the worker past the
                // startup deadline. Do not keep the caller (and its already
                // acquired source mute lease) waiting on an unbounded join.
                // The worker owns the startup sender, so a later successful
                // activation sees the closed receiver and stops the client.
                drop(worker);
                return Err("process-loopback startup timed out; cancellation requested".to_owned());
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                cancel.store(true, Ordering::Release);
                let _ = worker.join();
                return Err("process-loopback worker stopped during startup".to_owned());
            }
        };
        Ok(Self {
            target_pid,
            includes_process_tree: true,
            format,
            chunks: Some(chunk_rx),
            cancel,
            worker: Some(worker),
        })
    }

    /// Request cancellation and wait for the capture worker to release COM and
    /// Core Audio resources.
    pub fn stop(mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }

    /// Transfer the bounded chunk receiver to the render consumer while
    /// retaining this capture owner for cancellation and worker join.
    pub fn take_chunks(
        &mut self,
    ) -> Result<mpsc::Receiver<Result<ProcessLoopbackChunk, String>>, String> {
        self.chunks
            .take()
            .ok_or_else(|| "process-loopback chunks were already transferred".to_owned())
    }
}

impl Drop for WindowsProcessLoopbackCapture {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct ComGuard(bool);

struct ProcessGuard(windows::Win32::Foundation::HANDLE);

impl Drop for ProcessGuard {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0).ok() };
    }
}

impl ComGuard {
    fn initialize() -> Result<Self, String> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .map(|_| Self(true))
            .map_err(|error| format!("could not initialize COM MTA: {error}"))
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

#[derive(Default)]
struct ActivationState {
    result: Mutex<Option<Result<IAudioClient, String>>>,
    ready: Condvar,
    activation_blob: usize,
}

impl Drop for ActivationState {
    fn drop(&mut self) {
        if self.activation_blob != 0 {
            unsafe { CoTaskMemFree(Some(self.activation_blob as *const _)) };
        }
    }
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct ActivationHandler(Arc<ActivationState>);

impl ActivationHandler {
    fn activate_completed(
        &self,
        operation: Option<&IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        let result = (|| {
            let operation = operation.ok_or_else(|| {
                Error::new(
                    HRESULT(0x80004003u32 as i32),
                    "activation operation was null",
                )
            })?;
            let mut activation_status = HRESULT(0);
            let mut activated: Option<IUnknown> = None;
            unsafe { operation.GetActivateResult(&mut activation_status, &mut activated) }?;
            activation_status.ok()?;
            activated
                .ok_or_else(|| {
                    Error::new(
                        HRESULT(0x80004003u32 as i32),
                        "activation returned no interface",
                    )
                })?
                .cast::<IAudioClient>()
        })()
        .map_err(|error| error.to_string());
        let mut slot = self.0.result.lock().map_err(|_| {
            Error::new(
                HRESULT(0x80004005u32 as i32),
                "activation result lock poisoned",
            )
        })?;
        *slot = Some(result);
        self.0.ready.notify_all();
        Ok(())
    }
}

impl windows::Win32::Media::Audio::IActivateAudioInterfaceCompletionHandler_Impl
    for ActivationHandler_Impl
{
    fn ActivateCompleted(
        &self,
        operation: Option<&IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        self.this.activate_completed(operation)
    }
}

fn activate_process_loopback(target_pid: u32) -> Result<IAudioClient, String> {
    let process_params = AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
        TargetProcessId: target_pid,
        ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
    };
    let mut activation_params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: process_params,
        },
    };
    let allocation =
        unsafe { CoTaskMemAlloc(size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>()) }.cast::<u8>();
    if allocation.is_null() {
        return Err("could not allocate process-loopback activation parameters".to_owned());
    }
    unsafe {
        ptr::copy_nonoverlapping(
            (&mut activation_params as *mut AUDIOCLIENT_ACTIVATION_PARAMS).cast::<u8>(),
            allocation,
            size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>(),
        );
    }
    let state = Arc::new(ActivationState {
        result: Mutex::new(None),
        ready: Condvar::new(),
        activation_blob: allocation as usize,
    });
    let raw_variant = windows::core::imp::PROPVARIANT {
        Anonymous: windows::core::imp::PROPVARIANT_0 {
            Anonymous: windows::core::imp::PROPVARIANT_0_0 {
                vt: 65, // VT_BLOB
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: windows::core::imp::PROPVARIANT_0_0_0 {
                    blob: windows::core::imp::BLOB {
                        cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                        pBlobData: allocation,
                    },
                },
            },
        },
    };
    // The activation state owns the BLOB allocation through callback
    // completion. ManuallyDrop prevents PROPVARIANT from freeing it on the
    // caller's timeout path while an async activation may still reference it.
    let activation_variant = ManuallyDrop::new(unsafe { PROPVARIANT::from_raw(raw_variant) });
    let handler: IActivateAudioInterfaceCompletionHandler =
        ActivationHandler(Arc::clone(&state)).into();
    let _operation = unsafe {
        ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*activation_variant),
            &handler,
        )
    }
    .map_err(|error| format!("process-loopback activation is unsupported or failed: {error}"))?;
    wait_for_activation(&state)
}

#[repr(C)]
struct OsVersionInfoW {
    size: u32,
    major: u32,
    minor: u32,
    build: u32,
    platform: u32,
    service_pack: [u16; 128],
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn RtlGetVersion(version: *mut OsVersionInfoW) -> i32;
}

fn check_minimum_windows_build() -> Result<(), String> {
    let mut version = OsVersionInfoW {
        size: size_of::<OsVersionInfoW>() as u32,
        major: 0,
        minor: 0,
        build: 0,
        platform: 0,
        service_pack: [0; 128],
    };
    let status = unsafe { RtlGetVersion(&mut version) };
    if status != 0 {
        return Err(format!(
            "could not query Windows version (NTSTATUS {status:#x})"
        ));
    }
    if version.major < 10 || version.build < MINIMUM_SUPPORTED_BUILD {
        return Err(format!(
            "process-loopback capture requires Windows build {MINIMUM_SUPPORTED_BUILD} or later; detected {}.{}.{}",
            version.major, version.minor, version.build
        ));
    }
    Ok(())
}

fn wait_for_activation(state: &ActivationState) -> Result<IAudioClient, String> {
    let result = state
        .result
        .lock()
        .map_err(|_| "activation result lock poisoned".to_owned())?;
    let (mut result, timeout) = state
        .ready
        .wait_timeout_while(result, ACTIVATION_TIMEOUT, |slot| slot.is_none())
        .map_err(|_| "activation wait lock poisoned".to_owned())?;
    if timeout.timed_out() && result.is_none() {
        return Err("process-loopback activation timed out".to_owned());
    }
    result
        .take()
        .unwrap_or_else(|| Err("activation completed without a result".to_owned()))
}

fn capture_worker(
    target_pid: u32,
    expected_application_identity: Option<String>,
    cancel: Arc<AtomicBool>,
    chunks: mpsc::SyncSender<Result<ProcessLoopbackChunk, String>>,
    startup: mpsc::SyncSender<Result<ProcessLoopbackFormat, String>>,
) {
    let result = capture_loop(
        target_pid,
        expected_application_identity.as_deref(),
        cancel,
        chunks,
        startup.clone(),
    );
    if let Err(error) = result {
        let _ = startup.try_send(Err(error));
    }
}

fn capture_loop(
    target_pid: u32,
    expected_application_identity: Option<&str>,
    cancel: Arc<AtomicBool>,
    chunks: mpsc::SyncSender<Result<ProcessLoopbackChunk, String>>,
    startup: mpsc::SyncSender<Result<ProcessLoopbackFormat, String>>,
) -> Result<(), String> {
    let _com = ComGuard::initialize()?;
    if cancel.load(Ordering::Acquire) {
        return Err("process-loopback capture startup was cancelled".to_owned());
    }
    let process = ProcessGuard(
        unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                false,
                target_pid,
            )
        }
        .map_err(|error| format!("target PID {target_pid} is not accessible: {error}"))?,
    );
    if let Some(expected_application_identity) = expected_application_identity {
        verify_process_application_identity_handle(process.0, expected_application_identity)?;
    }
    if cancel.load(Ordering::Acquire) {
        return Err("process-loopback capture startup was cancelled".to_owned());
    }
    let client = activate_process_loopback(target_pid)?;
    if cancel.load(Ordering::Acquire) {
        return Err("process-loopback capture startup was cancelled".to_owned());
    }
    let format_ptr = unsafe { client.GetMixFormat() }
        .map_err(|error| format!("could not read process-loopback mix format: {error}"))?;
    if format_ptr.is_null() {
        return Err("process-loopback returned a null mix format".to_owned());
    }
    let format = match unsafe { copy_supported_format(format_ptr) } {
        Ok(format) => format,
        Err(error) => {
            unsafe { CoTaskMemFree(Some(format_ptr.cast())) };
            return Err(error);
        }
    };
    if cancel.load(Ordering::Acquire) {
        unsafe { CoTaskMemFree(Some(format_ptr.cast())) };
        return Err("process-loopback capture startup was cancelled".to_owned());
    }
    let initialization = unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK,
            10_000_000,
            0,
            // Retain the complete native format, including any extensible
            // format payload, until Initialize has consumed it.
            format_ptr,
            None,
        )
    };
    unsafe { CoTaskMemFree(Some(format_ptr.cast())) };
    initialization
        .map_err(|error| format!("could not initialize process-loopback capture: {error}"))?;
    let capture: IAudioCaptureClient = unsafe { client.GetService() }
        .map_err(|error| format!("could not acquire process-loopback capture client: {error}"))?;
    if cancel.load(Ordering::Acquire) {
        return Err("process-loopback capture startup was cancelled".to_owned());
    }
    unsafe { client.Start() }
        .map_err(|error| format!("could not start process-loopback capture: {error}"))?;
    if cancel.load(Ordering::Acquire) {
        unsafe { client.Stop() }.ok();
        return Err("process-loopback capture startup was cancelled".to_owned());
    }
    if startup.send(Ok(format.clone())).is_err() {
        unsafe { client.Stop() }.ok();
        return Err("process-loopback startup receiver closed".to_owned());
    }

    let error_tx = chunks.clone();
    let result = capture_packets(target_pid, process.0, &capture, &format, cancel, chunks);
    unsafe { client.Stop() }.ok();
    if let Err(error) = &result {
        let _ = error_tx.try_send(Err(error.clone()));
    }
    result
}

fn capture_packets(
    target_pid: u32,
    process: windows::Win32::Foundation::HANDLE,
    capture: &IAudioCaptureClient,
    format: &ProcessLoopbackFormat,
    cancel: Arc<AtomicBool>,
    chunks: mpsc::SyncSender<Result<ProcessLoopbackChunk, String>>,
) -> Result<(), String> {
    while !cancel.load(Ordering::Acquire) {
        match unsafe { WaitForSingleObject(process, 0) } {
            WAIT_OBJECT_0 => return Err(format!("target process {target_pid} exited")),
            WAIT_TIMEOUT => {}
            other => return Err(format!("could not monitor target process: {other:?}")),
        }
        let mut packet_frames = unsafe { capture.GetNextPacketSize() }
            .map_err(|error| format!("could not read capture packet size: {error}"))?;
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
            .map_err(|error| format!("could not acquire capture packet: {error}"))?;
            let byte_count = (frames as usize)
                .checked_mul(format.block_align as usize)
                .ok_or_else(|| "capture packet byte count overflowed".to_owned())?;
            let silent = flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0;
            let qpc_position = (flags & (AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32) == 0)
                .then_some(qpc_position_100ns);
            let packet = if frames > MAX_PACKET_FRAMES || byte_count > MAX_PACKET_BYTES {
                let _ = unsafe { capture.ReleaseBuffer(frames) };
                return Err("capture packet exceeds the configured size bound".to_owned());
            } else if silent {
                ProcessLoopbackChunk {
                    frame_count: frames,
                    qpc_position_100ns: qpc_position,
                    data: vec![0; byte_count],
                    silent: true,
                    return_buffer: None,
                }
            } else if data.is_null() && byte_count > 0 {
                let _ = unsafe { capture.ReleaseBuffer(frames) };
                return Err("Core Audio returned a null non-silent packet".to_owned());
            } else {
                ProcessLoopbackChunk {
                    frame_count: frames,
                    qpc_position_100ns: qpc_position,
                    data: unsafe { slice::from_raw_parts(data, byte_count) }.to_vec(),
                    silent: false,
                    return_buffer: None,
                }
            };
            unsafe { capture.ReleaseBuffer(frames) }
                .map_err(|error| format!("could not release capture packet: {error}"))?;
            match chunks.try_send(Ok(packet)) {
                Ok(()) => {}
                Err(mpsc::TrySendError::Full(_)) => {} // Drop under backpressure; memory stays bounded.
                Err(mpsc::TrySendError::Disconnected(_)) => return Ok(()),
            }
            packet_frames = unsafe { capture.GetNextPacketSize() }
                .map_err(|error| format!("could not read next capture packet size: {error}"))?;
        }
        thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}

fn is_full_windows_image_path(path: &str) -> bool {
    let path = path.trim();
    let bytes = path.as_bytes();
    (bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/'))
        || path.starts_with("\\\\")
        || path.starts_with("//")
}

pub(crate) fn expected_image_path(application_id: &str) -> Result<String, String> {
    application_id
        .strip_prefix("exe:")
        .filter(|path| is_full_windows_image_path(path))
        .map(str::to_owned)
        .ok_or_else(|| "expected an exe:<full Windows image path> application identity".to_owned())
}

pub(crate) fn validate_process_application_identity(application_id: &str) -> Result<(), String> {
    if expected_image_path(application_id).is_ok()
        || ozma_audio::is_valid_package_application_user_model_id(application_id)
    {
        Ok(())
    } else {
        Err(
            "expected an exe:<full Windows image path> or exact package AUMID application identity"
                .to_owned(),
        )
    }
}

pub(crate) fn verify_process_application_identity_handle(
    process: windows::Win32::Foundation::HANDLE,
    expected_application_id: &str,
) -> Result<(), String> {
    if let Ok(expected_path) = expected_image_path(expected_application_id) {
        return verify_process_image_handle(process, &expected_path);
    }
    if !ozma_audio::is_valid_package_application_user_model_id(expected_application_id) {
        return Err(
            "expected an exe:<full Windows image path> or exact package AUMID application identity"
                .to_owned(),
        );
    }
    let actual = crate::windows_audio::application_user_model_id_for_process(process)
        .ok_or_else(|| "could not read target process package AUMID".to_owned())?;
    if actual != expected_application_id {
        return Err(format!(
            "target PID package AUMID mismatch (expected {expected_application_id}, found {actual})"
        ));
    }
    ensure_process_running(process)
}

pub(crate) fn verify_process_image_handle(
    process: windows::Win32::Foundation::HANDLE,
    expected_image_path: &str,
) -> Result<(), String> {
    let mut buffer = vec![0u16; 32768];
    let mut length = buffer.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_FORMAT(0),
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        )
    }
    .map_err(|error| format!("could not verify target process image identity: {error}"))?;
    let actual = String::from_utf16(&buffer[..length as usize])
        .map_err(|_| "target process image path is not valid UTF-16".to_owned())?;
    if normalize_image_path(&actual) != normalize_image_path(expected_image_path) {
        return Err(format!(
            "target PID image identity mismatch (expected exe:{}, found exe:{})",
            normalize_image_path(expected_image_path),
            normalize_image_path(&actual)
        ));
    }
    ensure_process_running(process)
}

fn ensure_process_running(process: windows::Win32::Foundation::HANDLE) -> Result<(), String> {
    match unsafe { WaitForSingleObject(process, 0) } {
        WAIT_TIMEOUT => {}
        WAIT_OBJECT_0 => return Err("verified target process has exited".to_owned()),
        other => {
            return Err(format!(
                "could not confirm verified process is running: {other:?}"
            ));
        }
    }
    Ok(())
}

fn normalize_image_path(path: &str) -> String {
    let mut normalized = path.trim().replace('/', "\\").to_lowercase();
    if let Some(rest) = normalized.strip_prefix("\\\\?\\") {
        normalized = rest.to_owned();
    }
    normalized
}

unsafe fn copy_supported_format(
    format: *const WAVEFORMATEX,
) -> Result<ProcessLoopbackFormat, String> {
    let value = ptr::read_unaligned(format);
    let format_tag = value.wFormatTag;
    let channels = value.nChannels;
    let sample_rate_hz = value.nSamplesPerSec;
    let bits_per_sample = value.wBitsPerSample;
    let block_align = value.nBlockAlign;
    let extension_size = value.cbSize;
    if channels == 0 || channels > 8 || sample_rate_hz < 8_000 || sample_rate_hz > 192_000 {
        return Err(
            "process-loopback returned an unsupported channel count or sample rate".to_owned(),
        );
    }
    if block_align == 0 || block_align > 64 || bits_per_sample == 0 || bits_per_sample > 64 {
        return Err("process-loopback returned an unsupported sample layout".to_owned());
    }
    if !matches!(format_tag as u32, WAVE_FORMAT_PCM | 3 | 0xfffe) {
        return Err(format!(
            "unsupported process-loopback format tag {format_tag:#x}"
        ));
    }
    let sub_format = if format_tag == 0xfffe && extension_size >= 22 {
        let sub_format = ptr::addr_of!(
            (*format.cast::<windows::Win32::Media::Audio::WAVEFORMATEXTENSIBLE>()).SubFormat
        )
        .read_unaligned();
        Some(sub_format)
    } else {
        None
    };
    let sub_format_guid = sub_format.map(|guid| format!("{guid:?}"));
    let channel_mask = if format_tag == 0xfffe && extension_size >= 22 {
        Some(
            ptr::addr_of!(
                (*format.cast::<windows::Win32::Media::Audio::WAVEFORMATEXTENSIBLE>())
                    .dwChannelMask
            )
            .read_unaligned(),
        )
    } else {
        None
    };
    let pcm_guid = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
    let float_guid = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
    let valid_bits = if format_tag == 0xfffe && extension_size >= 22 {
        ptr::read_unaligned(
            format
                .cast::<u8>()
                .add(size_of::<WAVEFORMATEX>())
                .cast::<u16>(),
        )
    } else {
        bits_per_sample
    };
    let exact_subformat = format_tag != 0xfffe || valid_bits == bits_per_sample;
    let sample_encoding = match format_tag as u32 {
        WAVE_FORMAT_PCM => match bits_per_sample {
            8 => Some(ozma_audio::gain::SampleEncoding::Unsigned8),
            16 => Some(ozma_audio::gain::SampleEncoding::Signed16),
            24 => Some(ozma_audio::gain::SampleEncoding::Signed24),
            32 => Some(ozma_audio::gain::SampleEncoding::Signed32),
            _ => None,
        },
        3 if bits_per_sample == 32 => Some(ozma_audio::gain::SampleEncoding::Float32),
        0xfffe if exact_subformat && sub_format == Some(pcm_guid) => match bits_per_sample {
            8 => Some(ozma_audio::gain::SampleEncoding::Unsigned8),
            16 => Some(ozma_audio::gain::SampleEncoding::Signed16),
            24 => Some(ozma_audio::gain::SampleEncoding::Signed24),
            32 => Some(ozma_audio::gain::SampleEncoding::Signed32),
            _ => None,
        },
        0xfffe if exact_subformat && sub_format == Some(float_guid) && bits_per_sample == 32 => {
            Some(ozma_audio::gain::SampleEncoding::Float32)
        }
        _ => None,
    };
    let format_size = size_of::<WAVEFORMATEX>()
        .checked_add(extension_size as usize)
        .ok_or_else(|| "process-loopback format size overflowed".to_owned())?;
    if format_size > 256 {
        return Err("process-loopback format description exceeds the configured bound".to_owned());
    }
    let wave_format_bytes = slice::from_raw_parts(format.cast::<u8>(), format_size).to_vec();
    Ok(ProcessLoopbackFormat {
        format_tag,
        sub_format_guid,
        sample_encoding,
        channels,
        channel_mask,
        sample_rate_hz,
        bits_per_sample,
        block_align,
        wave_format_bytes,
    })
}

#[cfg(test)]
mod application_identity_selector_tests {
    use super::validate_process_application_identity;

    #[test]
    fn accepts_exact_executable_and_package_selectors() {
        assert!(validate_process_application_identity("exe:C:\\Apps\\Player.exe").is_ok());
        assert!(validate_process_application_identity("Vendor.Player_123!Player").is_ok());
    }

    #[test]
    fn rejects_incomplete_executable_and_package_selectors() {
        assert!(validate_process_application_identity("exe:Player.exe").is_err());
        assert!(validate_process_application_identity("Vendor.Player_123").is_err());
        assert!(validate_process_application_identity("Vendor.Player_123!Play!").is_err());
        assert!(validate_process_application_identity("Vendor.Player_123!Player ").is_err());
    }
}
