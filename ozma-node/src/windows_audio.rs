// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Windows Core Audio endpoint inventory.
//!
//! This module only observes MMDevice endpoints. It does not open streams or
//! change the system default, endpoint configuration, or routing graph.

use ozma_audio::{
    AudioCapabilities, AudioDeviceRole, AudioDirection, AudioEndpoint, AudioEndpointKind,
    AudioEndpointMeter, AudioEndpointMixFormat, AudioEndpointNotificationAvailability,
    AudioEndpointNotificationEvent, AudioEndpointNotificationKind, AudioEndpointNotificationStatus,
    AudioNativeChannelConfiguration, AudioRuntime, AudioRuntimeStatus, AudioSpeakerPosition,
    AudioStream,
};
use std::collections::VecDeque;
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use windows::core::{implement, Interface, GUID, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, BOOL, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, RPC_E_CHANGED_MODE, S_OK,
};
use windows::Win32::Media::Audio::Endpoints::{IAudioEndpointVolume, IAudioMeterInformation};
use windows::Win32::Media::Audio::{
    eCapture, eCommunications, eConsole, eMultimedia, eRender, AudioSessionStateActive,
    AudioSessionStateExpired, EDataFlow, ERole, IAudioChannelConfig, IAudioClient,
    IAudioSessionControl2, IAudioSessionManager2, IDeviceTopology, IMMDevice, IMMDeviceEnumerator,
    IMMNotificationClient, IMMNotificationClient_Impl, IPart, ISimpleAudioVolume,
    MMDeviceEnumerator, DEVICE_STATE, DEVICE_STATEMASK_ALL, DEVICE_STATE_ACTIVE,
    ENDPOINT_HARDWARE_SUPPORT_METER, WAVEFORMATEX,
};
use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, STGM_READ,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;

const DEVICE_FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
    pid: 14,
};
const MAX_AUDIO_SESSION_STREAMS: usize = 4096;
const MAX_MIX_FORMAT_BYTES: usize = 256;
const KNOWN_SPEAKER_MASK: u32 = 0x0003_ffff;
const MAX_ENDPOINT_NOTIFICATION_EVENTS: usize = 128;

#[derive(Clone, Copy, Debug)]
pub struct StreamControlState {
    pub volume: f32,
    pub muted: bool,
}

#[derive(Debug)]
pub enum StreamControlError {
    StaleStream,
    Unsupported,
    Failed(String),
}

#[derive(Debug)]
pub enum EndpointControlError {
    StaleEndpoint,
    Unsupported,
    Failed(String),
}

#[derive(Debug)]
pub enum NativeChannelConfigurationError {
    InvalidMask,
    StaleEndpoint,
    Unsupported,
    Failed(String),
}

struct ComGuard {
    should_uninitialize: bool,
}

impl ComGuard {
    fn initialize() -> Result<Self, String> {
        let result = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if result.is_ok() {
            Ok(Self {
                should_uninitialize: true,
            })
        } else if result == RPC_E_CHANGED_MODE {
            // COM is already initialized on this thread with another apartment.
            Ok(Self {
                should_uninitialize: false,
            })
        } else {
            Err(format!("CoInitializeEx failed: {result:?}"))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninitialize {
            unsafe { CoUninitialize() };
        }
    }
}

#[derive(Default)]
struct NotificationAccumulator {
    status: AudioEndpointNotificationAvailability,
    detail: Option<String>,
    dropped_events: u64,
    events: VecDeque<AudioEndpointNotificationEvent>,
}

/// Owns the MTA worker and exposes recent native endpoint notifications.
/// The callback journal is capped; graph reads drain only the recent events.
#[derive(Default)]
pub struct EndpointNotificationService {
    accumulator: Arc<Mutex<NotificationAccumulator>>,
    changed: Arc<tokio::sync::Notify>,
    worker: Mutex<Option<EndpointNotificationWorker>>,
}

struct EndpointNotificationWorker {
    stop: mpsc::Sender<()>,
    thread: Option<JoinHandle<()>>,
}

impl EndpointNotificationService {
    /// Start registration once. Failure is recorded for graph/API reporting;
    /// endpoint discovery continues independently.
    pub fn ensure_started(&self) {
        let Ok(mut worker_slot) = self.worker.lock() else {
            self.record_startup_error("endpoint notification worker state lock is poisoned");
            return;
        };
        if worker_slot.is_some() {
            return;
        }

        let accumulator = Arc::clone(&self.accumulator);
        let changed = Arc::clone(&self.changed);
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        if let Ok(mut accumulator) = accumulator.lock() {
            accumulator.status = AudioEndpointNotificationAvailability::Starting;
            accumulator.detail = Some("MMDevice notification registration is starting".to_owned());
        }
        let worker_accumulator = Arc::clone(&accumulator);
        let thread = match thread::Builder::new()
            .name("ozma-mmdevice-notifications".to_owned())
            .spawn(move || {
                if let Err(error) = run_notification_worker(accumulator, changed, stop_rx) {
                    if let Ok(mut accumulator) = worker_accumulator.lock() {
                        accumulator.status = AudioEndpointNotificationAvailability::Unavailable;
                        accumulator.detail = Some(error);
                    }
                }
            }) {
            Ok(thread) => thread,
            Err(error) => {
                self.record_startup_error(&format!("could not start notification worker: {error}"));
                *worker_slot = Some(EndpointNotificationWorker {
                    stop: stop_tx,
                    thread: None,
                });
                return;
            }
        };
        *worker_slot = Some(EndpointNotificationWorker {
            stop: stop_tx,
            thread: Some(thread),
        });
    }

    fn record_startup_error(&self, detail: &str) {
        if let Ok(mut accumulator) = self.accumulator.lock() {
            accumulator.status = AudioEndpointNotificationAvailability::Unavailable;
            accumulator.detail = Some(detail.to_owned());
        }
    }

    /// Return notification availability and drain the bounded event delta.
    pub fn take_status(&self) -> AudioEndpointNotificationStatus {
        let Ok(mut accumulator) = self.accumulator.lock() else {
            return AudioEndpointNotificationStatus {
                status: AudioEndpointNotificationAvailability::Unavailable,
                detail: Some("endpoint notification state lock is poisoned".to_owned()),
                ..AudioEndpointNotificationStatus::default()
            };
        };
        AudioEndpointNotificationStatus {
            status: accumulator.status,
            detail: accumulator.detail.clone(),
            dropped_events: accumulator.dropped_events,
            events: accumulator.events.drain(..).collect(),
        }
    }

    /// Wait for a native endpoint callback. `notify_one` retains one pending
    /// permit, so callbacks between reconcile cycles are not lost.
    pub async fn notified(&self) {
        self.changed.notified().await;
    }
}

impl Drop for EndpointNotificationWorker {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run_notification_worker(
    accumulator: Arc<Mutex<NotificationAccumulator>>,
    changed: Arc<tokio::sync::Notify>,
    stop: mpsc::Receiver<()>,
) -> Result<(), String> {
    let _com = ComGuard::initialize()?;
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER) }
            .map_err(|error| format!("could not create notification enumerator: {error}"))?;
    let sink = EndpointNotificationClient(Arc::clone(&accumulator), changed);
    let client: IMMNotificationClient = sink.into();
    unsafe { enumerator.RegisterEndpointNotificationCallback(&client) }
        .map_err(|error| format!("could not register MMDevice notifications: {error}"))?;
    if let Ok(mut accumulator) = accumulator.lock() {
        accumulator.status = AudioEndpointNotificationAvailability::Available;
        accumulator.detail = Some(
            "MMDevice callbacks registered; event deltas are separate from graph polling"
                .to_owned(),
        );
    }
    let _ = stop.recv();
    let unregister = unsafe { enumerator.UnregisterEndpointNotificationCallback(&client) };
    if let Err(error) = unregister {
        if let Ok(mut accumulator) = accumulator.lock() {
            accumulator.status = AudioEndpointNotificationAvailability::Unavailable;
            accumulator.detail = Some(format!("MMDevice callback unregister failed: {error}"));
        }
    }
    Ok(())
}

#[implement(IMMNotificationClient)]
struct EndpointNotificationClient(
    Arc<Mutex<NotificationAccumulator>>,
    Arc<tokio::sync::Notify>,
);

impl EndpointNotificationClient {
    fn push(&self, event: AudioEndpointNotificationEvent) {
        let Ok(mut accumulator) = self.0.lock() else {
            return;
        };
        if accumulator.events.len() == MAX_ENDPOINT_NOTIFICATION_EVENTS {
            accumulator.events.pop_front();
            accumulator.dropped_events = accumulator.dropped_events.saturating_add(1);
        }
        accumulator.events.push_back(event);
        drop(accumulator);
        self.1.notify_one();
    }
}

impl IMMNotificationClient_Impl for EndpointNotificationClient_Impl {
    fn OnDeviceStateChanged(
        &self,
        device_id: &PCWSTR,
        new_state: DEVICE_STATE,
    ) -> windows::core::Result<()> {
        self.this.push(AudioEndpointNotificationEvent {
            kind: AudioEndpointNotificationKind::StateChanged,
            endpoint_id: notification_endpoint_id(device_id),
            direction: None,
            role: None,
            active: Some(new_state.0 & DEVICE_STATE_ACTIVE.0 != 0),
        });
        Ok(())
    }

    fn OnDeviceAdded(&self, device_id: &PCWSTR) -> windows::core::Result<()> {
        self.this.push(AudioEndpointNotificationEvent {
            kind: AudioEndpointNotificationKind::DeviceAdded,
            endpoint_id: notification_endpoint_id(device_id),
            direction: None,
            role: None,
            active: None,
        });
        Ok(())
    }

    fn OnDeviceRemoved(&self, device_id: &PCWSTR) -> windows::core::Result<()> {
        self.this.push(AudioEndpointNotificationEvent {
            kind: AudioEndpointNotificationKind::DeviceRemoved,
            endpoint_id: notification_endpoint_id(device_id),
            direction: None,
            role: None,
            active: None,
        });
        Ok(())
    }

    fn OnDefaultDeviceChanged(
        &self,
        flow: EDataFlow,
        role: ERole,
        device_id: &PCWSTR,
    ) -> windows::core::Result<()> {
        self.this.push(AudioEndpointNotificationEvent {
            kind: AudioEndpointNotificationKind::DefaultChanged,
            endpoint_id: notification_endpoint_id(device_id),
            direction: match flow {
                value if value == eRender => Some(AudioDirection::Sink),
                value if value == eCapture => Some(AudioDirection::Source),
                _ => None,
            },
            role: match role {
                value if value == eConsole => Some(AudioDeviceRole::Console),
                value if value == eMultimedia => Some(AudioDeviceRole::Multimedia),
                value if value == eCommunications => Some(AudioDeviceRole::Communications),
                _ => None,
            },
            active: None,
        });
        Ok(())
    }

    fn OnPropertyValueChanged(
        &self,
        _device_id: &PCWSTR,
        _key: &windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY,
    ) -> windows::core::Result<()> {
        Ok(())
    }
}

fn notification_endpoint_id(device_id: &PCWSTR) -> Option<String> {
    if device_id.is_null() {
        return None;
    }
    let id = unsafe { device_id.to_string().ok()? };
    (!id.is_empty()).then(|| format!("windows.wasapi:{id}"))
}

/// Enumerate active and inactive render/capture endpoints and their default roles.
///
/// Endpoint `id` values are namespaced durable IDs derived from the opaque
/// Core Audio endpoint ID. The original ID is also retained as the runtime
/// backend object ID for later backend work.
pub fn discover_endpoints() -> Result<Vec<AudioEndpoint>, String> {
    let _com = ComGuard::initialize()?;
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER) }
            .map_err(|error| format!("could not create Core Audio device enumerator: {error}"))?;

    let mut endpoints = Vec::new();
    for (flow, direction) in [
        (eRender, AudioDirection::Sink),
        (eCapture, AudioDirection::Source),
    ] {
        let defaults = default_roles(&enumerator, flow);
        let collection =
            unsafe { enumerator.EnumAudioEndpoints(flow, DEVICE_STATE(DEVICE_STATEMASK_ALL)) }
                .map_err(|error| format!("could not enumerate Core Audio endpoints: {error}"))?;
        let count = unsafe { collection.GetCount() }
            .map_err(|error| format!("could not read Core Audio endpoint count: {error}"))?;
        for index in 0..count {
            let device = unsafe { collection.Item(index) }
                .map_err(|error| format!("could not read Core Audio endpoint {index}: {error}"))?;
            endpoints.push(endpoint_from_device(&device, direction, &defaults)?);
        }
    }
    endpoints.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(endpoints)
}

/// Enumerate Core Audio application sessions on active render and capture
/// endpoints. Session volume/mute capability is reported separately from
/// graph routing; this inventory does not capture audio or route streams.
pub fn discover_streams() -> Result<Vec<AudioStream>, String> {
    let _com = ComGuard::initialize()?;
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER) }
            .map_err(|error| format!("could not create Core Audio device enumerator: {error}"))?;

    let mut streams = Vec::new();
    'flows: for (flow, direction) in [
        (eRender, AudioDirection::Source),
        (eCapture, AudioDirection::Sink),
    ] {
        let Ok(devices) = (unsafe { enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) })
        else {
            continue;
        };
        let Ok(count) = (unsafe { devices.GetCount() }) else {
            continue;
        };
        for index in 0..count {
            let Ok(device) = (unsafe { devices.Item(index) }) else {
                continue;
            };
            let Ok(endpoint_id) = (unsafe { device.GetId() }) else {
                continue;
            };
            let Ok(endpoint_id) = (unsafe { pwstr_to_string_and_free(endpoint_id) }) else {
                continue;
            };
            let Ok(manager): Result<IAudioSessionManager2, _> =
                (unsafe { device.Activate(CLSCTX_ALL, None) })
            else {
                continue;
            };
            let Ok(sessions) = (unsafe { manager.GetSessionEnumerator() }) else {
                continue;
            };
            let Ok(session_count) = (unsafe { sessions.GetCount() }) else {
                continue;
            };
            for session_index in 0..session_count {
                let Ok(control) = (unsafe { sessions.GetSession(session_index) }) else {
                    continue;
                };
                let Ok(control): Result<IAudioSessionControl2, _> = control.cast() else {
                    continue;
                };
                let Ok(state) = (unsafe { control.GetState() }) else {
                    continue;
                };
                if state == AudioSessionStateExpired {
                    continue;
                }
                streams.push(stream_from_session(
                    &control,
                    &endpoint_id,
                    direction,
                    state,
                    session_index,
                ));
                if streams.len() >= MAX_AUDIO_SESSION_STREAMS {
                    break 'flows;
                }
            }
        }
    }
    streams.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(streams)
}

/// Read session volume/mute for a current stream ID. The ID is resolved again
/// against the live Core Audio inventory before accessing the session.
pub fn read_stream_controls(stream_id: &str) -> Result<StreamControlState, StreamControlError> {
    let _com = ComGuard::initialize().map_err(StreamControlError::Failed)?;
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER) }.map_err(
            |error| {
                StreamControlError::Failed(format!("Core Audio initialization failed: {error}"))
            },
        )?;
    let volume = find_session_volume(&enumerator, stream_id)?;
    read_volume_state(&volume)
}

/// Set one or both session volume/mute values after refreshing the live
/// inventory and resolving the exact current stream ID.
pub fn set_stream_controls(
    stream_id: &str,
    volume: Option<f32>,
    muted: Option<bool>,
) -> Result<StreamControlState, StreamControlError> {
    if volume.is_none() && muted.is_none() {
        return Err(StreamControlError::Failed(
            "at least one of volume or muted must be provided".to_owned(),
        ));
    }
    if volume.is_some_and(|value| !value.is_finite() || !(0.0..=1.0).contains(&value)) {
        return Err(StreamControlError::Failed(
            "volume must be a finite number from 0.0 through 1.0".to_owned(),
        ));
    }
    let _com = ComGuard::initialize().map_err(StreamControlError::Failed)?;
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER) }.map_err(
            |error| {
                StreamControlError::Failed(format!("Core Audio initialization failed: {error}"))
            },
        )?;
    let control = find_session_volume(&enumerator, stream_id)?;
    if let Some(volume) = volume {
        unsafe { control.SetMasterVolume(volume, std::ptr::null()) }.map_err(|error| {
            StreamControlError::Failed(format!("OS rejected session volume change: {error}"))
        })?;
    }
    if let Some(muted) = muted {
        unsafe { control.SetMute(BOOL(i32::from(muted)), std::ptr::null()) }.map_err(|error| {
            StreamControlError::Failed(format!("OS rejected session mute change: {error}"))
        })?;
    }
    read_volume_state(&control)
}

fn find_session_volume(
    enumerator: &IMMDeviceEnumerator,
    wanted_stream_id: &str,
) -> Result<ISimpleAudioVolume, StreamControlError> {
    if wanted_stream_id.len() > 8192 || wanted_stream_id.chars().any(char::is_control) {
        return Err(StreamControlError::StaleStream);
    }
    for (flow, direction) in [
        (eRender, AudioDirection::Source),
        (eCapture, AudioDirection::Sink),
    ] {
        let Ok(devices) = (unsafe { enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) })
        else {
            continue;
        };
        let Ok(count) = (unsafe { devices.GetCount() }) else {
            continue;
        };
        for index in 0..count {
            let Ok(device) = (unsafe { devices.Item(index) }) else {
                continue;
            };
            let Ok(raw_endpoint_id) = (unsafe { device.GetId() }) else {
                continue;
            };
            let Ok(endpoint_id) = (unsafe { pwstr_to_string_and_free(raw_endpoint_id) }) else {
                continue;
            };
            let Ok(manager): Result<IAudioSessionManager2, _> =
                (unsafe { device.Activate(CLSCTX_ALL, None) })
            else {
                continue;
            };
            let Ok(sessions) = (unsafe { manager.GetSessionEnumerator() }) else {
                continue;
            };
            let Ok(session_count) = (unsafe { sessions.GetCount() }) else {
                continue;
            };
            for session_index in 0..session_count {
                let Ok(session) = (unsafe { sessions.GetSession(session_index) }) else {
                    continue;
                };
                let Ok(session): Result<IAudioSessionControl2, _> = session.cast() else {
                    continue;
                };
                let Ok(state) = (unsafe { session.GetState() }) else {
                    continue;
                };
                if state == AudioSessionStateExpired {
                    continue;
                }
                let stream =
                    stream_from_session(&session, &endpoint_id, direction, state, session_index);
                if stream.id == wanted_stream_id {
                    let volume = session
                        .cast::<ISimpleAudioVolume>()
                        .map_err(|_| StreamControlError::Unsupported)?;
                    read_volume_state(&volume).map_err(|_| StreamControlError::Unsupported)?;
                    return Ok(volume);
                }
            }
        }
    }
    Err(StreamControlError::StaleStream)
}

fn read_volume_state(
    volume: &ISimpleAudioVolume,
) -> Result<StreamControlState, StreamControlError> {
    let volume_level = unsafe { volume.GetMasterVolume() }.map_err(|error| {
        StreamControlError::Failed(format!("could not read session volume: {error}"))
    })?;
    let muted = unsafe { volume.GetMute() }.map_err(|error| {
        StreamControlError::Failed(format!("could not read session mute: {error}"))
    })?;
    Ok(StreamControlState {
        volume: volume_level,
        muted: muted.0 != 0,
    })
}

fn stream_from_session(
    session: &IAudioSessionControl2,
    endpoint_id: &str,
    direction: AudioDirection,
    state: windows::Win32::Media::Audio::AudioSessionState,
    session_index: i32,
) -> AudioStream {
    let process_id = unsafe { session.GetProcessId() }.unwrap_or(0);
    let raw_session_id = unsafe { session.GetSessionInstanceIdentifier() }
        .ok()
        .and_then(|value| unsafe { pwstr_to_string_and_free(value).ok() });
    let session_discriminator = raw_session_id
        .as_deref()
        .map(str::to_owned)
        .unwrap_or_else(|| format!("process-{process_id}-session-index-{session_index}"));
    let is_system_sounds = unsafe { session.IsSystemSoundsSession() } == S_OK;
    let (executable_path, application_user_model_id) = if is_system_sounds {
        (None, None)
    } else {
        process_identity(process_id)
    };
    let identity_unavailable = !is_system_sounds && executable_path.is_none();
    let application_id = if is_system_sounds {
        "windows.system-sounds".to_owned()
    } else if let Some(path) = executable_path.as_deref() {
        format!("exe:{}", path.to_lowercase())
    } else {
        // The fallback is unique to this live session and cannot accidentally
        // match a rule targeting every process without an accessible path.
        format!("windows.session.unknown:{endpoint_id}:{session_discriminator}")
    };
    let raw_name = unsafe { session.GetDisplayName() }
        .ok()
        .and_then(|value| unsafe { pwstr_to_string_and_free(value).ok() })
        .filter(|name| !name.trim().is_empty());
    let name = raw_name.unwrap_or_else(|| {
        application_id
            .strip_prefix("exe:")
            .and_then(|path| path.rsplit(['\\', '/']).next())
            .filter(|name| !name.is_empty())
            .unwrap_or("Application audio session")
            .to_owned()
    });
    let volume_available = session
        .cast::<ISimpleAudioVolume>()
        .ok()
        .is_some_and(|volume| unsafe {
            volume.GetMasterVolume().is_ok() && volume.GetMute().is_ok()
        });
    let active = state == AudioSessionStateActive;
    let stable_identity = format!("{endpoint_id}:{application_id}:{session_discriminator}");
    AudioStream {
        id: format!("windows.wasapi.stream:{stable_identity}"),
        application_id,
        application_user_model_id,
        process_id: (process_id != 0).then_some(process_id),
        name,
        direction,
        endpoint_id: Some(format!("windows.wasapi:{endpoint_id}")),
        capabilities: AudioCapabilities {
            // The session inventory exposes control metadata only. It does
            // not provide PCM capture or a stream to which Ozma can render.
            capture: false,
            playback: false,
            routing: false,
            volume: volume_available,
            mute: volume_available,
            ..AudioCapabilities::default()
        },
        runtime: AudioRuntime {
            status: if active { AudioRuntimeStatus::Active } else { AudioRuntimeStatus::Idle },
            backend: Some("windows.wasapi".to_owned()),
            backend_object_id: raw_session_id,
            detail: Some(format!(
                "Core Audio session; process_id={process_id}; application identity {}; volume and mute are session controls only; routing and audio capture are not provided",
                if identity_unavailable { "unavailable" } else { "resolved" }
            )),
        },
    }
}

fn process_identity(process_id: u32) -> (Option<String>, Option<String>) {
    if process_id == 0 {
        return (None, None);
    }
    let Ok(process) =
        (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id) })
    else {
        return (None, None);
    };
    let mut buffer = vec![0u16; 32768];
    let mut length = buffer.len() as u32;
    let result = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_FORMAT(0),
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        )
    };
    let application_user_model_id = application_user_model_id_for_process(process);
    unsafe {
        CloseHandle(process).ok();
    }
    let executable_path = result
        .ok()
        .map(|()| String::from_utf16_lossy(&buffer[..length as usize]));
    (executable_path, application_user_model_id)
}

pub(crate) fn application_user_model_id_for_process(
    process: windows::Win32::Foundation::HANDLE,
) -> Option<String> {
    let mut length = 0;
    let size_result = unsafe { GetApplicationUserModelId(process, &mut length, PWSTR::null()) };
    if size_result != ERROR_INSUFFICIENT_BUFFER || length == 0 || length > 2048 {
        return None;
    }
    let mut buffer = vec![0u16; length as usize];
    let result =
        unsafe { GetApplicationUserModelId(process, &mut length, PWSTR(buffer.as_mut_ptr())) };
    if result != ERROR_SUCCESS || length == 0 || length as usize > buffer.len() {
        return None;
    }
    let content_length =
        (length as usize).saturating_sub(usize::from(buffer[length as usize - 1] == 0));
    let value = String::from_utf16(&buffer[..content_length]).ok()?;
    // A package family/application pair is the identity exposed by GSMTC.
    // Reject other strings instead of treating any process metadata as an AUMID.
    value.contains('!').then_some(value)
}

/// Read an endpoint's native speaker configuration through DeviceTopology.
///
/// `endpoint_id` is the Ozma ID returned by [`discover_endpoints`] or the raw
/// Core Audio endpoint ID. `Ok(None)` means the driver did not expose an
/// `IAudioChannelConfig` control.
pub fn read_native_channel_configuration(
    endpoint_id: &str,
) -> Result<Option<AudioNativeChannelConfiguration>, String> {
    let _com = ComGuard::initialize()?;
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER) }
            .map_err(|error| format!("could not create Core Audio device enumerator: {error}"))?;
    let raw_id = endpoint_id
        .strip_prefix("windows.wasapi:")
        .unwrap_or(endpoint_id);
    if raw_id.is_empty() || raw_id.chars().any(char::is_control) {
        return Err(
            "Core Audio endpoint ID must be non-empty and contain no control characters".to_owned(),
        );
    }
    let mut wide_id: Vec<u16> = raw_id.encode_utf16().collect();
    wide_id.push(0);
    let device = unsafe { enumerator.GetDevice(PCWSTR(wide_id.as_ptr())) }
        .map_err(|error| format!("Core Audio endpoint `{raw_id}` is unavailable: {error}"))?;
    native_channel_configuration_for_device(&device)
}

/// Set and read back an endpoint's native speaker mask through
/// `IAudioChannelConfig`. This mutates the driver-native endpoint setting.
pub fn set_native_channel_configuration(
    endpoint_id: &str,
    channel_mask: u32,
) -> Result<AudioNativeChannelConfiguration, NativeChannelConfigurationError> {
    if channel_mask == 0 || channel_mask & !KNOWN_SPEAKER_MASK != 0 {
        return Err(NativeChannelConfigurationError::InvalidMask);
    }
    let (device, _com) = resolve_endpoint(endpoint_id).map_err(|error| match error {
        EndpointControlError::StaleEndpoint => NativeChannelConfigurationError::StaleEndpoint,
        EndpointControlError::Unsupported => NativeChannelConfigurationError::Unsupported,
        EndpointControlError::Failed(error) => NativeChannelConfigurationError::Failed(error),
    })?;
    let channel_config = native_channel_configuration_control_for_device(&device)
        .map_err(NativeChannelConfigurationError::Failed)?
        .ok_or(NativeChannelConfigurationError::Unsupported)?;
    unsafe { channel_config.SetChannelConfig(channel_mask, None) }.map_err(|error| {
        NativeChannelConfigurationError::Failed(format!(
            "Windows rejected the native speaker layout: {error}"
        ))
    })?;
    let applied_mask = unsafe { channel_config.GetChannelConfig() }.map_err(|error| {
        NativeChannelConfigurationError::Failed(format!(
            "native speaker layout was set but readback failed: {error}"
        ))
    })?;
    Ok(channel_layout_from_mask(applied_mask))
}

/// Read endpoint master volume/mute through the native endpoint control.
pub fn read_endpoint_controls(
    endpoint_id: &str,
) -> Result<StreamControlState, EndpointControlError> {
    let (device, _com) = resolve_endpoint(endpoint_id)?;
    let volume = activate_endpoint_volume(&device)?;
    read_endpoint_volume_state(&volume)
}

/// Set endpoint master volume/mute after resolving the current endpoint ID.
pub fn set_endpoint_controls(
    endpoint_id: &str,
    volume: Option<f32>,
    muted: Option<bool>,
) -> Result<StreamControlState, EndpointControlError> {
    if volume.is_none() && muted.is_none() {
        return Err(EndpointControlError::Failed(
            "at least one of volume or muted must be provided".to_owned(),
        ));
    }
    if volume.is_some_and(|value| !value.is_finite() || !(0.0..=1.0).contains(&value)) {
        return Err(EndpointControlError::Failed(
            "volume must be a finite number from 0.0 through 1.0".to_owned(),
        ));
    }
    let (device, _com) = resolve_endpoint(endpoint_id)?;
    let control = activate_endpoint_volume(&device)?;
    if let Some(volume) = volume {
        unsafe { control.SetMasterVolumeLevelScalar(volume, std::ptr::null()) }.map_err(
            |error| {
                EndpointControlError::Failed(format!("OS rejected endpoint volume change: {error}"))
            },
        )?;
    }
    if let Some(muted) = muted {
        unsafe { control.SetMute(BOOL(i32::from(muted)), std::ptr::null()) }.map_err(|error| {
            EndpointControlError::Failed(format!("OS rejected endpoint mute change: {error}"))
        })?;
    }
    read_endpoint_volume_state(&control)
}

fn resolve_endpoint(endpoint_id: &str) -> Result<(IMMDevice, ComGuard), EndpointControlError> {
    let com = ComGuard::initialize().map_err(EndpointControlError::Failed)?;
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER) }.map_err(
            |error| {
                EndpointControlError::Failed(format!("Core Audio initialization failed: {error}"))
            },
        )?;
    let raw_id = endpoint_id
        .strip_prefix("windows.wasapi:")
        .unwrap_or(endpoint_id);
    if raw_id.is_empty() || raw_id.len() > 2048 || raw_id.chars().any(char::is_control) {
        return Err(EndpointControlError::StaleEndpoint);
    }
    let mut wide_id: Vec<u16> = raw_id.encode_utf16().collect();
    wide_id.push(0);
    let device = unsafe { enumerator.GetDevice(PCWSTR(wide_id.as_ptr())) }
        .map_err(|_| EndpointControlError::StaleEndpoint)?;
    Ok((device, com))
}

fn activate_endpoint_volume(
    device: &IMMDevice,
) -> Result<IAudioEndpointVolume, EndpointControlError> {
    unsafe { device.Activate(CLSCTX_ALL, None) }.map_err(|_| EndpointControlError::Unsupported)
}

fn read_endpoint_volume_state(
    control: &IAudioEndpointVolume,
) -> Result<StreamControlState, EndpointControlError> {
    let volume = unsafe { control.GetMasterVolumeLevelScalar() }.map_err(|error| {
        EndpointControlError::Failed(format!("could not read endpoint volume: {error}"))
    })?;
    let muted = unsafe { control.GetMute() }.map_err(|error| {
        EndpointControlError::Failed(format!("could not read endpoint mute: {error}"))
    })?;
    Ok(StreamControlState {
        volume,
        muted: muted.0 != 0,
    })
}

fn default_roles(
    enumerator: &IMMDeviceEnumerator,
    flow: windows::Win32::Media::Audio::EDataFlow,
) -> Vec<(String, AudioDeviceRole)> {
    [
        (eConsole, AudioDeviceRole::Console),
        (eMultimedia, AudioDeviceRole::Multimedia),
        (eCommunications, AudioDeviceRole::Communications),
    ]
    .into_iter()
    .filter_map(|(role, mapped_role)| {
        let device = unsafe { enumerator.GetDefaultAudioEndpoint(flow, role) }.ok()?;
        let raw_id = unsafe { device.GetId() }.ok()?;
        let id = unsafe { pwstr_to_string_and_free(raw_id) }.ok()?;
        Some((id, mapped_role))
    })
    .collect()
}

fn endpoint_from_device(
    device: &IMMDevice,
    direction: AudioDirection,
    defaults: &[(String, AudioDeviceRole)],
) -> Result<AudioEndpoint, String> {
    let raw_id = unsafe { device.GetId() }
        .map_err(|error| format!("could not read Core Audio endpoint ID: {error}"))?;
    let backend_id = unsafe { pwstr_to_string_and_free(raw_id) }
        .map_err(|error| format!("Core Audio endpoint ID was not valid UTF-16: {error}"))?;
    let friendly_name = unsafe { device.OpenPropertyStore(STGM_READ) }
        .and_then(|properties| unsafe { properties.GetValue(&DEVICE_FRIENDLY_NAME) })
        .map(|value| value.to_string().trim().to_owned())
        .unwrap_or_default();
    let state = unsafe { device.GetState() }
        .map_err(|error| format!("could not read state for Core Audio endpoint: {error}"))?;
    let active = state == DEVICE_STATE_ACTIVE;
    // Channel configuration is optional and some driver topologies fail to
    // initialize even though endpoint inventory remains available. Callers
    // that need the specific probe error can use the explicit read API.
    let native_channel_configuration =
        native_channel_configuration_for_device(device).unwrap_or(None);
    let shared_mode_mix_format = shared_mode_mix_format_for_device(device).ok().flatten();
    let meter = Some(endpoint_meter_for_device(device));
    let endpoint_controls_available = activate_endpoint_volume(device)
        .ok()
        .is_some_and(|control| read_endpoint_volume_state(&control).is_ok());
    let default_roles = defaults
        .iter()
        .filter_map(|(default_id, role)| (default_id == &backend_id).then_some(*role))
        .collect();
    let name = if friendly_name.is_empty() {
        backend_id.clone()
    } else {
        friendly_name
    };

    Ok(AudioEndpoint {
        id: format!("windows.wasapi:{backend_id}"),
        name,
        kind: AudioEndpointKind::Unknown,
        direction,
        active,
        default_roles,
        native_channel_configuration: native_channel_configuration.clone(),
        shared_mode_mix_format,
        meter,
        capabilities: AudioCapabilities {
            capture: direction == AudioDirection::Source,
            playback: direction == AudioDirection::Sink,
            volume: endpoint_controls_available,
            mute: endpoint_controls_available,
            channel_configuration: native_channel_configuration.is_some(),
            ..AudioCapabilities::default()
        },
        runtime: AudioRuntime {
            status: if active {
                AudioRuntimeStatus::Active
            } else {
                AudioRuntimeStatus::Discovered
            },
            backend: Some("windows.wasapi".to_owned()),
            backend_object_id: Some(backend_id),
            detail: (!active).then(|| format!("Core Audio device state flags: {:#x}", state.0)),
        },
    })
}

/// Read only the endpoint's current shared-mode mix format. A format probe is
/// optional inventory data and must not prevent discovery when an inactive or
/// vendor-specific endpoint rejects IAudioClient activation.
fn shared_mode_mix_format_for_device(
    device: &IMMDevice,
) -> Result<Option<AudioEndpointMixFormat>, String> {
    let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
        .map_err(|error| format!("endpoint audio client unavailable: {error}"))?;
    let format = unsafe { client.GetMixFormat() }
        .map_err(|error| format!("endpoint mix format unavailable: {error}"))?;
    if format.is_null() {
        return Err("endpoint returned a null mix format".to_owned());
    }
    let _format_allocation = MixFormatAllocation(format);
    let base = unsafe { std::ptr::read_unaligned(format) };
    let bytes_to_copy = if base.wFormatTag == 0xfffe && base.cbSize >= 22 {
        40
    } else {
        std::mem::size_of::<WAVEFORMATEX>()
    };
    if bytes_to_copy > MAX_MIX_FORMAT_BYTES {
        return Err("endpoint mix format exceeds the supported metadata bound".to_owned());
    }
    let bytes = unsafe { std::slice::from_raw_parts(format.cast::<u8>(), bytes_to_copy) };
    Ok(AudioEndpointMixFormat::from_wave_format_bytes(bytes))
}

struct MixFormatAllocation(*mut WAVEFORMATEX);

impl Drop for MixFormatAllocation {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(Some(self.0.cast())) };
    }
}

/// Read one fresh Core Audio meter snapshot. A missing interface is reported
/// as unsupported; a transient activation/read failure is unavailable. Neither
/// case is encoded as a zero peak.
fn endpoint_meter_for_device(device: &IMMDevice) -> AudioEndpointMeter {
    let meter: IAudioMeterInformation = match unsafe { device.Activate(CLSCTX_ALL, None) } {
        Ok(meter) => meter,
        Err(error) if error.code() == HRESULT(0x8000_4002_u32 as i32) => {
            return AudioEndpointMeter::unsupported(
                "Core Audio peak meter interface is unsupported",
            )
        }
        Err(_) => {
            return AudioEndpointMeter::unavailable("Core Audio peak meter could not be activated")
        }
    };

    let channel_count = match unsafe { meter.GetMeteringChannelCount() } {
        Ok(count) if (1..=AudioEndpointMeter::MAX_CHANNELS as u32).contains(&count) => count,
        Ok(_) => {
            return AudioEndpointMeter::unavailable(
                "Core Audio returned an unsupported meter channel count",
            )
        }
        Err(_) => {
            return AudioEndpointMeter::unavailable(
                "Core Audio meter channel count could not be read",
            )
        }
    };

    let overall_peak = match unsafe { meter.GetPeakValue() } {
        Ok(peak) => peak,
        Err(_) => {
            return AudioEndpointMeter::unavailable("Core Audio overall peak could not be read")
        }
    };
    let mut channel_peaks = vec![0.0_f32; channel_count as usize];
    if unsafe { meter.GetChannelsPeakValues(&mut channel_peaks) }.is_err() {
        return AudioEndpointMeter::unavailable("Core Audio channel peaks could not be read");
    }
    let hardware_meter_supported = unsafe { meter.QueryHardwareSupport() }
        .ok()
        .map(|support| support & ENDPOINT_HARDWARE_SUPPORT_METER != 0);
    AudioEndpointMeter::available(overall_peak, channel_peaks, hardware_meter_supported)
        .unwrap_or_else(|detail| {
            let detail = match detail {
                "overall peak must be finite and within 0.0..=1.0" => {
                    "Core Audio returned an invalid overall peak"
                }
                "channel peaks must be finite and within 0.0..=1.0" => {
                    "Core Audio returned invalid channel peaks"
                }
                _ => "Core Audio returned invalid peak meter data",
            };
            AudioEndpointMeter::unavailable(detail)
        })
}

fn native_channel_configuration_for_device(
    device: &IMMDevice,
) -> Result<Option<AudioNativeChannelConfiguration>, String> {
    let Some(channel_config) = native_channel_configuration_control_for_device(device)? else {
        return Ok(None);
    };
    let mask = unsafe { channel_config.GetChannelConfig() }
        .map_err(|error| format!("native channel configuration read failed: {error}"))?;
    Ok(Some(channel_layout_from_mask(mask)))
}

fn native_channel_configuration_control_for_device(
    device: &IMMDevice,
) -> Result<Option<IAudioChannelConfig>, String> {
    let topology: IDeviceTopology = match unsafe { device.Activate(CLSCTX_ALL, None) } {
        Ok(topology) => topology,
        // Some endpoint drivers do not expose a DeviceTopology object.
        Err(_) => return Ok(None),
    };
    let count = unsafe { topology.GetSubunitCount() }
        .map_err(|error| format!("could not enumerate endpoint topology subunits: {error}"))?;
    for index in 0..count {
        let subunit = unsafe { topology.GetSubunit(index) }.map_err(|error| {
            format!("could not read endpoint topology subunit {index}: {error}")
        })?;
        let part: IPart = match subunit.cast() {
            Ok(part) => part,
            Err(_) => continue,
        };
        let mut interface = std::ptr::null_mut();
        if unsafe {
            part.Activate(
                CLSCTX_ALL.0,
                &IAudioChannelConfig::IID,
                Some(&mut interface),
            )
        }
        .is_err()
        {
            continue;
        }
        if interface.is_null() {
            continue;
        }
        let channel_config = unsafe { IAudioChannelConfig::from_raw(interface) };
        return Ok(Some(channel_config));
    }
    Ok(None)
}

fn channel_layout_from_mask(mask: u32) -> AudioNativeChannelConfiguration {
    use AudioSpeakerPosition as Speaker;
    let positions = [
        (0x0000_0001, Speaker::FrontLeft),
        (0x0000_0002, Speaker::FrontRight),
        (0x0000_0004, Speaker::FrontCenter),
        (0x0000_0008, Speaker::LowFrequency),
        (0x0000_0010, Speaker::BackLeft),
        (0x0000_0020, Speaker::BackRight),
        (0x0000_0040, Speaker::FrontLeftOfCenter),
        (0x0000_0080, Speaker::FrontRightOfCenter),
        (0x0000_0100, Speaker::BackCenter),
        (0x0000_0200, Speaker::SideLeft),
        (0x0000_0400, Speaker::SideRight),
        (0x0000_0800, Speaker::TopCenter),
        (0x0000_1000, Speaker::TopFrontLeft),
        (0x0000_2000, Speaker::TopFrontCenter),
        (0x0000_4000, Speaker::TopFrontRight),
        (0x0000_8000, Speaker::TopBackLeft),
        (0x0001_0000, Speaker::TopBackCenter),
        (0x0002_0000, Speaker::TopBackRight),
    ];
    let known_mask = positions.iter().fold(0, |known, (bit, _)| known | bit);
    AudioNativeChannelConfiguration {
        channel_mask: mask,
        speakers: positions
            .iter()
            .filter_map(|(bit, speaker)| (mask & bit != 0).then_some(*speaker))
            .collect(),
        unknown_bits: mask & !known_mask,
    }
}

unsafe fn pwstr_to_string_and_free(value: PWSTR) -> Result<String, std::string::FromUtf16Error> {
    let converted = value.to_string();
    CoTaskMemFree(Some(value.as_ptr().cast()));
    converted
}
