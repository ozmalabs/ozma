// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Reversible, bounded mute lease for render sessions in a process tree.
//!
//! Core Audio COM interfaces stay on the worker's MTA thread. Membership is
//! polled while the lease is active. Polling cannot close the interval between
//! a new process/session starting and the next mute operation, so this primitive
//! does not guarantee duplicate-free routing. It remains an internal primitive
//! used only by the explicitly experimental process relay.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows::core::{implement, Interface, PWSTR};
use windows::Win32::Foundation::{CloseHandle, BOOL, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Media::Audio::{
    eRender, AudioSessionStateExpired, IAudioSessionControl, IAudioSessionControl2,
    IAudioSessionManager2, IAudioSessionNotification, IAudioSessionNotification_Impl,
    IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{
    OpenProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
};

use crate::windows_process_loopback::{
    validate_process_application_identity, verify_process_application_identity_handle,
};
use crate::windows_process_session_targets::process_tree;

const MAX_ENDPOINTS: u32 = 256;
const MAX_PROCESS_TREE: usize = 4096;
const MAX_INSPECTED_SESSIONS: usize = 16_384;
const MAX_MATCHED_SESSIONS: usize = 256;
const MAX_TRACKED_SESSIONS: usize = MAX_MATCHED_SESSIONS * 2;
const MEMBERSHIP_POLL_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Clone, Debug)]
pub struct ProcessMuteLeaseInfo {
    pub target_pid: u32,
    /// Process tree observed at initial acquisition; refreshes may update it.
    pub process_ids: Vec<u32>,
    /// Sessions covered at initial acquisition.
    pub initial_session_count: usize,
}

enum Command {
    Restore(Sender<Result<(), String>>),
    Refresh,
}

/// A worker-owned lease that mutes current matching render sessions and polls
/// for new ones. Call `restore` to observe restore errors; dropping the lease
/// requests restore and waits best-effort.
pub struct WindowsProcessMuteLease {
    pub info: ProcessMuteLeaseInfo,
    tracked_session_count: Arc<AtomicUsize>,
    commands: Option<SyncSender<Command>>,
    worker: Option<JoinHandle<Result<(), String>>>,
}

impl WindowsProcessMuteLease {
    pub fn acquire(target_pid: u32) -> Result<Self, String> {
        Self::acquire_inner(target_pid, None)
    }

    /// Acquire a mute lease only when the current root process still matches
    /// its durable executable or packaged-app identity. The worker rechecks
    /// before its first mute operation after enumerating sessions.
    pub fn acquire_verified(
        target_pid: u32,
        expected_application_id: String,
    ) -> Result<Self, String> {
        validate_process_application_identity(&expected_application_id)?;
        Self::acquire_inner(target_pid, Some(expected_application_id))
    }

    fn acquire_inner(
        target_pid: u32,
        expected_application_identity: Option<String>,
    ) -> Result<Self, String> {
        let tracked_session_count = Arc::new(AtomicUsize::new(0));
        let worker_tracked_session_count = Arc::clone(&tracked_session_count);
        // A one-slot channel bounds callback work and coalesces session bursts.
        let (command_tx, command_rx) = mpsc::sync_channel(1);
        let notification_tx = command_tx.clone();
        let (startup_tx, startup_rx) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name(format!("ozma-process-mute-{target_pid}"))
            .spawn(move || {
                mute_worker(
                    target_pid,
                    expected_application_identity,
                    command_rx,
                    notification_tx,
                    worker_tracked_session_count,
                    startup_tx,
                )
            })
            .map_err(|error| format!("could not start session-mute worker: {error}"))?;
        match startup_rx.recv() {
            Ok(Ok(info)) => Ok(Self {
                info,
                tracked_session_count,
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

    /// Restore original mute states and release all COM interfaces. If a
    /// refresh failure already caused automatic restoration, return that cause.
    pub fn restore(mut self) -> Result<(), String> {
        let (response_tx, response_rx) = mpsc::channel();
        let command_sent = self
            .commands
            .take()
            .is_some_and(|commands| commands.send(Command::Restore(response_tx)).is_ok());
        let response = if command_sent {
            response_rx.recv().ok()
        } else {
            None
        };
        let worker_result = self
            .worker
            .take()
            .map(|worker| {
                worker
                    .join()
                    .map_err(|_| "session-mute worker panicked during restore".to_owned())?
            })
            .unwrap_or_else(|| Ok(()));
        self.tracked_session_count.store(0, Ordering::Release);
        response.unwrap_or(worker_result)
    }

    /// True when the poll/restore worker has terminated unexpectedly.
    pub fn worker_finished(&self) -> bool {
        self.worker.as_ref().is_some_and(JoinHandle::is_finished)
    }

    /// Number of sessions currently retained by this lease for mute upkeep
    /// and eventual restoration. This does not prove continuous mute coverage
    /// or that every source session was discovered.
    pub fn tracked_session_count(&self) -> usize {
        self.tracked_session_count.load(Ordering::Acquire)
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
        self.tracked_session_count.store(0, Ordering::Release);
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

struct ProcessGuard(HANDLE);

impl Drop for ProcessGuard {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0).ok() };
    }
}

#[derive(Clone, Debug, Eq)]
struct SessionKey {
    endpoint_id: String,
    session_id: String,
    process_id: u32,
}

impl PartialEq for SessionKey {
    fn eq(&self, other: &Self) -> bool {
        self.endpoint_id == other.endpoint_id
            && self.session_id == other.session_id
            && self.process_id == other.process_id
    }
}

impl Hash for SessionKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.endpoint_id.hash(state);
        self.session_id.hash(state);
        self.process_id.hash(state);
    }
}

struct SessionCandidate {
    key: SessionKey,
    volume: ISimpleAudioVolume,
    original_muted: bool,
}

struct SavedSession {
    volume: ISimpleAudioVolume,
    original_muted: bool,
}

struct WorkerLease {
    sessions: HashMap<SessionKey, SavedSession>,
    restored: bool,
}

impl WorkerLease {
    fn restore(&mut self) -> Result<(), String> {
        let result = restore_sessions(self.sessions.values());
        self.restored = result.is_ok();
        result
    }
}

impl Drop for WorkerLease {
    fn drop(&mut self) {
        if !self.restored {
            let _ = restore_sessions(self.sessions.values());
        }
    }
}

#[implement(IAudioSessionNotification)]
struct SessionNotificationClient {
    sender: SyncSender<Command>,
    refresh_queued: Arc<std::sync::atomic::AtomicBool>,
}

impl SessionNotificationClient {
    fn queue_refresh(&self) {
        if self
            .refresh_queued
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
            && self.sender.try_send(Command::Refresh).is_err()
        {
            self.refresh_queued.store(false, Ordering::Release);
        }
    }
}

impl IAudioSessionNotification_Impl for SessionNotificationClient_Impl {
    fn OnSessionCreated(
        &self,
        _newsession: Option<&IAudioSessionControl>,
    ) -> windows::core::Result<()> {
        // COM calls are deliberately deferred to the lease's MTA worker. This
        // callback runs on the session manager thread and only queues one
        // bounded refresh request for a burst of session creations.
        self.this.queue_refresh();
        Ok(())
    }
}

struct SessionNotificationRegistrations {
    managers: Vec<IAudioSessionManager2>,
    client: IAudioSessionNotification,
    refresh_queued: Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for SessionNotificationRegistrations {
    fn drop(&mut self) {
        for manager in &self.managers {
            let _ = unsafe { manager.UnregisterSessionNotification(&self.client) };
        }
    }
}

fn register_session_notifications(sender: SyncSender<Command>) -> SessionNotificationRegistrations {
    let refresh_queued = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let client: IAudioSessionNotification = SessionNotificationClient {
        sender,
        refresh_queued: Arc::clone(&refresh_queued),
    }
    .into();
    let mut registrations = SessionNotificationRegistrations {
        managers: Vec::new(),
        client,
        refresh_queued,
    };

    let setup = (|| -> Result<(), String> {
        let enumerator: IMMDeviceEnumerator =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER) }
                .map_err(|error| format!("could not create Core Audio enumerator: {error}"))?;
        let devices = unsafe { enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) }
            .map_err(|error| {
                format!("could not enumerate render endpoints for session events: {error}")
            })?;
        let endpoint_count = unsafe { devices.GetCount() }.map_err(|error| {
            format!("could not read render endpoint count for session events: {error}")
        })?;
        if endpoint_count > MAX_ENDPOINTS {
            return Err(format!(
                "render endpoint count {endpoint_count} exceeds safety cap {MAX_ENDPOINTS}"
            ));
        }
        for index in 0..endpoint_count {
            let device = unsafe { devices.Item(index) }.map_err(|error| {
                format!("could not read render endpoint {index} for session events: {error}")
            })?;
            let manager: IAudioSessionManager2 = unsafe { device.Activate(CLSCTX_ALL, None) }
                .map_err(|error| {
                    format!("could not activate session manager for endpoint {index}: {error}")
                })?;
            unsafe { manager.RegisterSessionNotification(&registrations.client) }.map_err(
                |error| {
                    format!("could not register session notification for endpoint {index}: {error}")
                },
            )?;
            registrations.managers.push(manager.clone());
            // Windows does not begin delivering callbacks until GetCount has
            // initialized session enumeration on the manager.
            let sessions = unsafe { manager.GetSessionEnumerator() }.map_err(|error| {
                format!("could not initialize sessions for endpoint {index}: {error}")
            })?;
            unsafe { sessions.GetCount() }.map_err(|error| {
                format!("could not initialize session notifications for endpoint {index}: {error}")
            })?;
        }
        Ok(())
    })();
    if let Err(error) = setup {
        tracing::warn!(%error, "Windows audio session notifications incomplete; mute lease will use periodic refresh");
    }
    registrations
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_created_refresh_signal_is_bounded_and_coalesced() {
        let (sender, receiver) = mpsc::sync_channel(1);
        let queued = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let client = SessionNotificationClient {
            sender,
            refresh_queued: Arc::clone(&queued),
        };

        client.queue_refresh();
        client.queue_refresh();
        assert!(matches!(receiver.try_recv(), Ok(Command::Refresh)));
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));

        queued.store(false, Ordering::Release);
        client.queue_refresh();
        assert!(matches!(receiver.try_recv(), Ok(Command::Refresh)));
    }
}

fn mute_worker(
    target_pid: u32,
    expected_application_identity: Option<String>,
    commands: Receiver<Command>,
    notification_sender: SyncSender<Command>,
    tracked_session_count: Arc<AtomicUsize>,
    startup: SyncSender<Result<ProcessMuteLeaseInfo, String>>,
) -> Result<(), String> {
    let _com = match ComGuard::initialize() {
        Ok(guard) => guard,
        Err(error) => {
            let _ = startup.send(Err(error.clone()));
            return Err(error);
        }
    };
    let session_notifications = register_session_notifications(notification_sender);
    let verified_process =
        if let Some(expected_application_identity) = expected_application_identity.as_deref() {
            let process = match unsafe {
                OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                    false,
                    target_pid,
                )
            } {
                Ok(process) => ProcessGuard(process),
                Err(error) => {
                    let error = format!(
                        "target PID {target_pid} is not accessible for mute verification: {error}"
                    );
                    let _ = startup.send(Err(error.clone()));
                    return Err(error);
                }
            };
            if let Err(error) =
                verify_process_application_identity_handle(process.0, expected_application_identity)
            {
                let error = format!("mute lease identity verification failed: {error}");
                let _ = startup.send(Err(error.clone()));
                return Err(error);
            }
            Some(process)
        } else {
            None
        };
    let (process_ids, candidates) = match enumerate_matching_sessions(target_pid) {
        Ok(value) => value,
        Err(error) => {
            let _ = startup.send(Err(error.clone()));
            return Err(error);
        }
    };
    let sessions = candidates
        .into_iter()
        .map(|candidate| {
            (
                candidate.key,
                SavedSession {
                    volume: candidate.volume,
                    original_muted: candidate.original_muted,
                },
            )
        })
        .collect::<HashMap<_, _>>();
    let mut lease = WorkerLease {
        sessions,
        restored: false,
    };
    let initial_keys = lease.sessions.keys().cloned().collect::<Vec<_>>();
    if let (Some(process), Some(expected_application_identity)) = (
        verified_process.as_ref(),
        expected_application_identity.as_deref(),
    ) {
        if let Err(error) =
            verify_process_application_identity_handle(process.0, expected_application_identity)
        {
            let error = format!("mute lease identity changed before first mute: {error}");
            let _ = startup.send(Err(error.clone()));
            return Err(error);
        }
    }
    if let Err(error) = mute_saved_transactionally(&lease.sessions, &initial_keys) {
        let _ = startup.send(Err(error.clone()));
        return Err(error);
    }
    let info = ProcessMuteLeaseInfo {
        target_pid,
        process_ids,
        initial_session_count: lease.sessions.len(),
    };
    tracked_session_count.store(lease.sessions.len(), Ordering::Release);
    if startup.send(Ok(info)).is_err() {
        let result = lease.restore();
        tracked_session_count.store(0, Ordering::Release);
        return result;
    }

    loop {
        let refresh_requested = match commands.recv_timeout(MEMBERSHIP_POLL_INTERVAL) {
            Ok(Command::Restore(response)) => {
                let result = lease.restore();
                let _ = response.send(result.clone());
                tracked_session_count.store(0, Ordering::Release);
                return result;
            }
            Err(RecvTimeoutError::Disconnected) => {
                let result = lease.restore();
                tracked_session_count.store(0, Ordering::Release);
                return result;
            }
            Ok(Command::Refresh) => {
                // Clear before enumeration so a session created during refresh
                // can queue another pass instead of being lost.
                session_notifications
                    .refresh_queued
                    .store(false, Ordering::Release);
                true
            }
            Err(RecvTimeoutError::Timeout) => true,
        };
        if refresh_requested {
            let refresh =
                ensure_verified_process_running(verified_process.as_ref()).and_then(|()| {
                    refresh_membership(target_pid, &mut lease, verified_process.as_ref())
                });
            if let Err(error) = refresh {
                let restore = lease.restore();
                tracked_session_count.store(0, Ordering::Release);
                return Err(match restore {
                    Ok(()) => format!(
                        "process/session refresh failed; all leased mute states were restored: {error}"
                    ),
                    Err(restore_error) => format!(
                        "process/session refresh failed ({error}); automatic restore also failed: {restore_error}"
                    ),
                });
            }
            tracked_session_count.store(lease.sessions.len(), Ordering::Release);
        }
    }
}

fn refresh_membership(
    target_pid: u32,
    lease: &mut WorkerLease,
    verified_process: Option<&ProcessGuard>,
) -> Result<(), String> {
    let (_process_ids, mut candidates) = enumerate_matching_sessions(target_pid)?;
    // The numeric PID may have been reused while process/session enumeration
    // ran. Check the retained handle before applying any refreshed mute state.
    ensure_verified_process_running(verified_process)?;
    let present = candidates
        .iter()
        .map(|candidate| candidate.key.clone())
        .collect::<HashSet<_>>();
    // Keep existing sessions muted if an application changes its mute state
    // while the lease is active. The original state remains the restore value.
    for candidate in candidates
        .iter()
        .filter(|candidate| lease.sessions.contains_key(&candidate.key))
    {
        if !candidate.original_muted {
            unsafe { candidate.volume.SetMute(BOOL(1), std::ptr::null()) }.map_err(|error| {
                format!("could not maintain mute on a matched session: {error}")
            })?;
        }
    }
    candidates.retain(|candidate| !lease.sessions.contains_key(&candidate.key));

    // Snapshot all original mute states before changing any newly discovered
    // session. Keep each in the worker's restore set before muting, so the
    // full-lease rollback can retry if a per-refresh rollback fails.
    let mut new_keys = Vec::with_capacity(candidates.len());
    if lease.sessions.len().saturating_add(candidates.len()) > MAX_TRACKED_SESSIONS {
        return Err(format!(
            "tracked session set would exceed safety cap {MAX_TRACKED_SESSIONS}"
        ));
    }
    for candidate in candidates {
        new_keys.push(candidate.key.clone());
        lease.sessions.insert(
            candidate.key,
            SavedSession {
                volume: candidate.volume,
                original_muted: candidate.original_muted,
            },
        );
    }
    mute_saved_transactionally(&lease.sessions, &new_keys)?;

    let removed = lease
        .sessions
        .keys()
        .filter(|key| !present.contains(*key))
        .cloned()
        .collect::<Vec<_>>();
    for key in removed {
        let session = lease.sessions.get(&key).expect("key came from session map");
        unsafe {
            session
                .volume
                .SetMute(BOOL(i32::from(session.original_muted)), std::ptr::null())
        }
        .map_err(|error| {
            format!("could not restore a session that left the process tree: {error}")
        })?;
        lease.sessions.remove(&key);
    }
    Ok(())
}

fn ensure_verified_process_running(process: Option<&ProcessGuard>) -> Result<(), String> {
    let Some(process) = process else {
        // Generic raw-PID leases intentionally retain their existing behavior.
        return Ok(());
    };
    match unsafe { WaitForSingleObject(process.0, 0) } {
        WAIT_TIMEOUT => Ok(()),
        WAIT_OBJECT_0 => Err("verified target process exited; stopping the mute lease".to_owned()),
        other => Err(format!(
            "could not monitor verified target process before mute refresh: {other:?}"
        )),
    }
}

fn enumerate_matching_sessions(
    target_pid: u32,
) -> Result<(Vec<u32>, Vec<SessionCandidate>), String> {
    if target_pid == 0 {
        return Err("target PID must be nonzero".to_owned());
    }
    let process_ids = process_tree(target_pid)?;
    if process_ids.len() > MAX_PROCESS_TREE {
        return Err(format!(
            "process tree exceeds safety cap {MAX_PROCESS_TREE}"
        ));
    }
    let process_set = process_ids.iter().copied().collect::<HashSet<_>>();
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

    let mut inspected = 0usize;
    let mut matched = Vec::new();
    for endpoint_index in 0..endpoint_count {
        let device = unsafe { devices.Item(endpoint_index) }
            .map_err(|error| format!("could not read render endpoint {endpoint_index}: {error}"))?;
        let raw_endpoint_id = unsafe { device.GetId() }
            .map_err(|error| format!("could not read render endpoint ID: {error}"))?;
        let endpoint_id = take_pwstr(raw_endpoint_id)?;
        let manager: IAudioSessionManager2 = unsafe { device.Activate(CLSCTX_ALL, None) }
            .map_err(|error| format!("could not activate session manager: {error}"))?;
        let sessions = unsafe { manager.GetSessionEnumerator() }
            .map_err(|error| format!("could not enumerate endpoint sessions: {error}"))?;
        let count = unsafe { sessions.GetCount() }
            .map_err(|error| format!("could not read endpoint session count: {error}"))?;
        for index in 0..count {
            inspected += 1;
            if inspected > MAX_INSPECTED_SESSIONS {
                return Err(format!(
                    "inspected session count exceeds safety cap {MAX_INSPECTED_SESSIONS}"
                ));
            }
            let session = unsafe { sessions.GetSession(index) }
                .map_err(|error| format!("could not read endpoint session {index}: {error}"))?;
            let session: IAudioSessionControl2 = session
                .cast()
                .map_err(|error| format!("session lacks IAudioSessionControl2: {error}"))?;
            if unsafe { session.GetState() }
                .map_err(|error| format!("could not read session state: {error}"))?
                == AudioSessionStateExpired
            {
                continue;
            }
            let process_id = unsafe { session.GetProcessId() }
                .map_err(|error| format!("could not read session process ID: {error}"))?;
            if !process_set.contains(&process_id) {
                continue;
            }
            if matched.len() >= MAX_MATCHED_SESSIONS {
                return Err(format!(
                    "matched session count exceeds safety cap {MAX_MATCHED_SESSIONS}"
                ));
            }
            let session_id = take_pwstr(
                unsafe { session.GetSessionInstanceIdentifier() }
                    .map_err(|error| format!("could not read session instance ID: {error}"))?,
            )?;
            let volume: ISimpleAudioVolume = session.cast().map_err(|error| {
                format!("matched session does not expose ISimpleAudioVolume: {error}")
            })?;
            let original_muted = unsafe { volume.GetMute() }
                .map_err(|error| format!("could not read original session mute state: {error}"))?
                .0
                != 0;
            matched.push(SessionCandidate {
                key: SessionKey {
                    endpoint_id: endpoint_id.clone(),
                    session_id,
                    process_id,
                },
                volume,
                original_muted,
            });
        }
    }
    Ok((process_ids, matched))
}

fn mute_saved_transactionally(
    sessions: &HashMap<SessionKey, SavedSession>,
    keys: &[SessionKey],
) -> Result<(), String> {
    let mut changed = Vec::new();
    for key in keys {
        let Some(session) = sessions.get(key) else {
            continue;
        };
        if session.original_muted {
            continue;
        }
        if let Err(error) = unsafe { session.volume.SetMute(BOOL(1), std::ptr::null()) } {
            changed.push(key.clone()); // Include a call that may have partially applied.
            let rollback = restore_saved_keys(sessions, &changed);
            return Err(match rollback {
                Ok(()) => format!("Windows rejected session mute; changes from this refresh were rolled back: {error}"),
                Err(rollback_error) => format!("Windows rejected session mute ({error}); refresh rollback also failed: {rollback_error}"),
            });
        }
        changed.push(key.clone());
    }
    Ok(())
}

fn restore_saved_keys(
    sessions: &HashMap<SessionKey, SavedSession>,
    keys: &[SessionKey],
) -> Result<(), String> {
    let mut errors = Vec::new();
    for key in keys.iter().rev() {
        let Some(session) = sessions.get(key) else {
            continue;
        };
        if let Err(error) = unsafe {
            session
                .volume
                .SetMute(BOOL(i32::from(session.original_muted)), std::ptr::null())
        } {
            errors.push(format!("refresh rollback for session failed: {error}"));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

fn restore_sessions<'a>(sessions: impl Iterator<Item = &'a SavedSession>) -> Result<(), String> {
    let mut errors = Vec::new();
    for session in sessions {
        // The lease never writes master volume, so preserve any volume change
        // made by the application or user while the lease was active.
        if let Err(error) = unsafe {
            session
                .volume
                .SetMute(BOOL(i32::from(session.original_muted)), std::ptr::null())
        } {
            errors.push(format!("mute restore failed: {error}"));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

fn take_pwstr(value: PWSTR) -> Result<String, String> {
    let converted = unsafe { value.to_string() };
    unsafe { CoTaskMemFree(Some(value.as_ptr().cast())) };
    converted.map_err(|error| format!("Core Audio returned invalid UTF-16: {error}"))
}
