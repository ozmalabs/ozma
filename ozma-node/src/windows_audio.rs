// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Windows Core Audio endpoint inventory.
//!
//! This module only observes MMDevice endpoints. It does not open streams or
//! change the system default, endpoint configuration, or routing graph.

use ozma_audio::{
    AudioCapabilities, AudioDeviceRole, AudioDirection, AudioEndpoint, AudioEndpointKind,
    AudioRuntime, AudioRuntimeStatus,
};
use windows::core::{GUID, PWSTR};
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::Media::Audio::{
    eCapture, eCommunications, eConsole, eMultimedia, eRender, IMMDevice, IMMDeviceEnumerator,
    MMDeviceEnumerator, DEVICE_STATE, DEVICE_STATEMASK_ALL, DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_MULTITHREADED, STGM_READ,
};
use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;

const DEVICE_FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
    pid: 14,
};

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
        capabilities: AudioCapabilities {
            capture: direction == AudioDirection::Source,
            playback: direction == AudioDirection::Sink,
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

unsafe fn pwstr_to_string_and_free(value: PWSTR) -> Result<String, std::string::FromUtf16Error> {
    let converted = value.to_string();
    CoTaskMemFree(Some(value.as_ptr().cast()));
    converted
}
