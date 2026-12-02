// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Reversible, bounded mute lease for current render sessions in a process tree.
//!
//! Core Audio COM interfaces stay on the worker's MTA thread. This lease only
//! covers processes and active sessions observed at acquisition; it does not
//! monitor later process/session creation and cannot guarantee duplicate-free
//! routing. It is an internal primitive and is not wired to a route API.

use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};

use windows::core::Interface;
use windows::Win32::Foundation::BOOL;
use windows::Win32::Media::Audio::{
    eRender, AudioSessionStateActive, IAudioSessionControl2, IAudioSessionManager2,
    IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, CLSCTX_INPROC_SERVER,
    COINIT_MULTITHREADED,
};

use crate::windows_process_session_targets::process_tree;

const MAX_ENDPOINTS: u32 = 256;
const MAX_MATCHED_SESSIONS: usize = 256;

#[derive(Clone, Debug)]
pub struct ProcessMuteLeaseInfo {
    pub target_pid: u32,
    pub process_ids: Vec<u32>,
    pub muted_session_count: usize,
}

enum Command {
    Restore(Sender<Result<(), String>>),
}

/// A worker-owned lease that mutes current active render sessions belonging to
/// a target PID and its current descendants. Call `restore` to observe restore
/// errors; dropping the lease requests restore and waits best-effort.
pub struct WindowsProcessMuteLease {
    pub info: ProcessMuteLeaseInfo,
    commands: Option<Sender<Command>>,
    worker: Option<JoinHandle<()>>,
}

impl WindowsProcessMuteLease {
    pub fn acquire(target_pid: u32) -> Result<Self, String> {
        let (command_tx, command_rx) = mpsc::channel();
        let (startup_tx, startup_rx) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name(format!("ozma-process-mute-{target_pid}"))
            .spawn(move || mute_worker(target_pid, command_rx, startup_tx))
            .map_err(|error| format!("could not start session-mute worker: {error}"))?;
        match startup_rx.recv() {
            Ok(Ok(info)) => Ok(Self {
                info,
                commands: Some(command_tx),
                worker: Some(worker),
            }),
            Ok(Err(error)) => {
                let _ = worker.join();
                Err(error)
            }
            Err(error) => {
                let _ = worker.join();
                Err(format!(
                    "session-mute worker stopped during startup: {error}"
                ))
            }
        }
    }

    /// Restore captured volume/mute values and wait for the worker to release
    /// all COM interfaces. Errors report any setting Windows refused to restore.
    pub fn restore(mut self) -> Result<(), String> {
        let (response_tx, response_rx) = mpsc::channel();
        if let Some(commands) = self.commands.take() {
            commands
                .send(Command::Restore(response_tx))
                .map_err(|_| "session-mute worker stopped before restore".to_owned())?;
        }
        let result = response_rx
            .recv()
            .map_err(|error| format!("could not receive restore result: {error}"))?;
        if let Some(worker) = self.worker.take() {
            worker
                .join()
                .map_err(|_| "session-mute worker panicked during restore".to_owned())?;
        }
        result
    }
}

impl Drop for WindowsProcessMuteLease {
    fn drop(&mut self) {
        if let Some(commands) = self.commands.take() {
            let (response_tx, _response_rx) = mpsc::channel();
            let _ = commands.send(Command::Restore(response_tx));
        }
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

struct SavedSession {
    volume: ISimpleAudioVolume,
    muted: bool,
}

struct WorkerLease {
    sessions: Vec<SavedSession>,
    restored: bool,
}

impl WorkerLease {
    fn restore(&mut self) -> Result<(), String> {
        let indexes = (0..self.sessions.len()).collect::<Vec<_>>();
        let result = restore_sessions(&self.sessions, &indexes);
        self.restored = result.is_ok();
        result
    }
}

impl Drop for WorkerLease {
    fn drop(&mut self) {
        if !self.restored {
            let indexes = (0..self.sessions.len()).collect::<Vec<_>>();
            let _ = restore_sessions(&self.sessions, &indexes);
        }
    }
}

fn mute_worker(
    target_pid: u32,
    commands: Receiver<Command>,
    startup: Sender<Result<ProcessMuteLeaseInfo, String>>,
) {
    let _com = match ComGuard::initialize() {
        Ok(guard) => guard,
        Err(error) => {
            let _ = startup.send(Err(error));
            return;
        }
    };
    let result = acquire_on_worker(target_pid);
    let (info, saved) = match result {
        Ok(pair) => pair,
        Err(error) => {
            let _ = startup.send(Err(error));
            return;
        }
    };
    let mut lease = WorkerLease {
        sessions: saved,
        restored: false,
    };
    if startup.send(Ok(info)).is_err() {
        return;
    }

    match commands.recv() {
        Ok(Command::Restore(response)) => {
            let _ = response.send(lease.restore());
        }
        Err(_) => {}
    }
}

fn acquire_on_worker(target_pid: u32) -> Result<(ProcessMuteLeaseInfo, Vec<SavedSession>), String> {
    if target_pid == 0 {
        return Err("target PID must be nonzero".to_owned());
    }
    let process_ids = process_tree(target_pid)?;
    let process_set: std::collections::HashSet<u32> = process_ids.iter().copied().collect();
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

    let mut matched = Vec::<(ISimpleAudioVolume, bool)>::new();
    for endpoint_index in 0..endpoint_count {
        let device = unsafe { devices.Item(endpoint_index) }
            .map_err(|error| format!("could not read render endpoint {endpoint_index}: {error}"))?;
        let manager: IAudioSessionManager2 = unsafe { device.Activate(CLSCTX_ALL, None) }
            .map_err(|error| format!("could not activate session manager: {error}"))?;
        let sessions = unsafe { manager.GetSessionEnumerator() }
            .map_err(|error| format!("could not enumerate endpoint sessions: {error}"))?;
        let count = unsafe { sessions.GetCount() }
            .map_err(|error| format!("could not read endpoint session count: {error}"))?;
        for index in 0..count {
            let session = unsafe { sessions.GetSession(index) }
                .map_err(|error| format!("could not read endpoint session {index}: {error}"))?;
            let session: IAudioSessionControl2 = session
                .cast()
                .map_err(|error| format!("session lacks IAudioSessionControl2: {error}"))?;
            if unsafe { session.GetState() }.ok() != Some(AudioSessionStateActive) {
                continue;
            }
            let pid = unsafe { session.GetProcessId() }
                .map_err(|error| format!("could not read session process ID: {error}"))?;
            if !process_set.contains(&pid) {
                continue;
            }
            if matched.len() >= MAX_MATCHED_SESSIONS {
                return Err(format!(
                    "matched session count exceeds safety cap {MAX_MATCHED_SESSIONS}"
                ));
            }
            let volume: ISimpleAudioVolume = session.cast().map_err(|error| {
                format!("matched session does not expose ISimpleAudioVolume: {error}")
            })?;
            let muted = unsafe { volume.GetMute() }
                .map_err(|error| format!("could not read original session mute state: {error}"))?
                .0
                != 0;
            matched.push((volume, muted));
        }
    }

    let mut saved = Vec::with_capacity(matched.len());
    for (volume, muted) in matched {
        saved.push(SavedSession { volume, muted });
    }
    let mut changed = Vec::new();
    for (index, session) in saved.iter().enumerate() {
        if session.muted {
            continue;
        }
        if let Err(error) = unsafe { session.volume.SetMute(BOOL(1), std::ptr::null()) } {
            changed.push(index); // Include possibly partially applied failing call.
            let rollback = restore_sessions(&saved, &changed);
            return Err(match rollback {
                Ok(()) => format!("Windows rejected session mute; prior changes were rolled back: {error}"),
                Err(rollback_error) => format!("Windows rejected session mute ({error}); rollback also failed: {rollback_error}"),
            });
        }
        changed.push(index);
    }
    Ok((
        ProcessMuteLeaseInfo {
            target_pid,
            process_ids,
            muted_session_count: saved.len(),
        },
        saved,
    ))
}

fn restore_sessions(sessions: &[SavedSession], indexes: &[usize]) -> Result<(), String> {
    let mut errors = Vec::new();
    for &index in indexes.iter().rev() {
        let Some(session) = sessions.get(index) else {
            continue;
        };
        // The lease never writes master volume, so preserve any volume change
        // made by the application or user while the lease was active.
        if let Err(error) = unsafe {
            session
                .volume
                .SetMute(BOOL(i32::from(session.muted)), std::ptr::null())
        } {
            errors.push(format!("mute restore for session {index} failed: {error}"));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}
