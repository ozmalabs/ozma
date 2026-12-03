// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Bounded discovery of current Core Audio sessions belonging to a process tree.
//!
//! This is discovery only. It does not mute sessions, track future sessions, or
//! guarantee that a later loopback render will not duplicate source audio.

use std::collections::{HashSet, VecDeque};

use windows::core::Interface;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Media::Audio::{
    eRender, AudioSessionStateActive, IAudioSessionControl2, IAudioSessionManager2,
    IMMDeviceEnumerator, MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, CLSCTX_INPROC_SERVER,
    COINIT_MULTITHREADED,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};

const MAX_PROCESS_SNAPSHOT: usize = 16_384;
const MAX_TREE_PROCESSES: usize = 4_096;
const MAX_ENDPOINTS: u32 = 256;
const MAX_SESSIONS: usize = 4_096;

#[derive(Clone, Debug)]
pub struct ProcessSessionTarget {
    pub process_id: u32,
    pub endpoint_id: String,
    /// Session instance identifier is runtime-scoped and must not be persisted.
    pub session_instance_id: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ProcessSessionTargets {
    pub target_pid: u32,
    pub process_ids: Vec<u32>,
    pub sessions: Vec<ProcessSessionTarget>,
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

/// Enumerate the target PID and its currently running descendants, then match
/// active render sessions. The snapshot is bounded and can race process/session
/// creation or exit; callers must refresh before any later control operation.
pub fn discover_active_render_sessions(target_pid: u32) -> Result<ProcessSessionTargets, String> {
    if target_pid == 0 {
        return Err("target PID must be nonzero".to_owned());
    }
    let process_ids = process_tree(target_pid)?;
    let process_set: HashSet<u32> = process_ids.iter().copied().collect();
    let _com = ComGuard::initialize()?;
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER) }
            .map_err(|error| format!("could not create Core Audio enumerator: {error}"))?;
    let devices = unsafe { enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) }
        .map_err(|error| format!("could not enumerate render endpoints: {error}"))?;
    let endpoint_count = unsafe { devices.GetCount() }
        .map_err(|error| format!("could not read render endpoint count: {error}"))?;
    if endpoint_count > MAX_ENDPOINTS {
        return Err(format!(
            "render endpoint count {endpoint_count} exceeds safety cap {MAX_ENDPOINTS}"
        ));
    }

    let mut sessions = Vec::new();
    for endpoint_index in 0..endpoint_count {
        let device = unsafe { devices.Item(endpoint_index) }
            .map_err(|error| format!("could not read render endpoint {endpoint_index}: {error}"))?;
        let raw_id = unsafe { device.GetId() }
            .map_err(|error| format!("could not read render endpoint ID: {error}"))?;
        let endpoint_id = unsafe {
            let value = raw_id.to_string().unwrap_or_default();
            windows::Win32::System::Com::CoTaskMemFree(Some(raw_id.as_ptr().cast()));
            value
        };
        let manager: IAudioSessionManager2 = unsafe { device.Activate(CLSCTX_ALL, None) }
            .map_err(|error| format!("could not activate session manager: {error}"))?;
        let session_enumerator = unsafe { manager.GetSessionEnumerator() }
            .map_err(|error| format!("could not enumerate endpoint sessions: {error}"))?;
        let count = unsafe { session_enumerator.GetCount() }
            .map_err(|error| format!("could not read endpoint session count: {error}"))?;
        for index in 0..count {
            let session = unsafe { session_enumerator.GetSession(index) }
                .map_err(|error| format!("could not read endpoint session {index}: {error}"))?;
            let session: IAudioSessionControl2 = session.cast().map_err(|error| {
                format!("session does not expose IAudioSessionControl2: {error}")
            })?;
            if unsafe { session.GetState() }.ok() != Some(AudioSessionStateActive) {
                continue;
            }
            let process_id = unsafe { session.GetProcessId() }
                .map_err(|error| format!("could not read session process ID: {error}"))?;
            if !process_set.contains(&process_id) {
                continue;
            }
            if sessions.len() >= MAX_SESSIONS {
                return Err(format!(
                    "matched session count exceeds safety cap {MAX_SESSIONS}"
                ));
            }
            let session_instance_id =
                unsafe { session.GetSessionInstanceIdentifier() }
                    .ok()
                    .map(|value| unsafe {
                        let text = value.to_string().unwrap_or_default();
                        windows::Win32::System::Com::CoTaskMemFree(Some(value.as_ptr().cast()));
                        text
                    });
            sessions.push(ProcessSessionTarget {
                process_id,
                endpoint_id: endpoint_id.clone(),
                session_instance_id,
            });
        }
    }
    Ok(ProcessSessionTargets {
        target_pid,
        process_ids,
        sessions,
    })
}

pub(crate) fn process_tree(target_pid: u32) -> Result<Vec<u32>, String> {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }
        .map_err(|error| format!("could not snapshot processes: {error}"))?;
    let mut processes = Vec::new();
    let mut entry = PROCESSENTRY32W::default();
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    let first = unsafe { Process32FirstW(snapshot, &mut entry) };
    if first.is_err() {
        unsafe { CloseHandle(snapshot).ok() };
        return Err("process snapshot was empty or unreadable".to_owned());
    }
    loop {
        processes.push((entry.th32ProcessID, entry.th32ParentProcessID));
        if processes.len() > MAX_PROCESS_SNAPSHOT {
            unsafe { CloseHandle(snapshot).ok() };
            return Err(format!(
                "process snapshot exceeds safety cap {MAX_PROCESS_SNAPSHOT}"
            ));
        }
        entry = PROCESSENTRY32W::default();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        if unsafe { Process32NextW(snapshot, &mut entry) }.is_err() {
            break;
        }
    }
    unsafe { CloseHandle(snapshot).ok() };
    if !processes.iter().any(|(pid, _)| *pid == target_pid) {
        return Err("target process is no longer present in the process snapshot".to_owned());
    }
    let parents: std::collections::HashMap<u32, Vec<u32>> = processes.into_iter().fold(
        std::collections::HashMap::new(),
        |mut map, (pid, parent)| {
            map.entry(parent).or_default().push(pid);
            map
        },
    );
    let mut tree = Vec::new();
    let mut seen = HashSet::new();
    let mut pending = VecDeque::from([target_pid]);
    while let Some(pid) = pending.pop_front() {
        if !seen.insert(pid) {
            continue;
        }
        tree.push(pid);
        if tree.len() > MAX_TREE_PROCESSES {
            return Err(format!(
                "process tree exceeds safety cap {MAX_TREE_PROCESSES}"
            ));
        }
        if let Some(children) = parents.get(&pid) {
            pending.extend(children.iter().copied());
        }
    }
    Ok(tree)
}
