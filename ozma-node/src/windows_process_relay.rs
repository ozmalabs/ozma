// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Experimental process-loopback → mute-lease → WASAPI render orchestration.
//!
//! This does not create a durable audio route or guarantee duplicate-free
//! playback. Source sessions are polled and muted every 500 ms, leaving a
//! creation-to-mute window. Whether muting affects process-loopback capture is
//! also unqualified and must be checked on Windows hardware.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::windows_audio_render::WindowsWasapiRenderConsumer;
use crate::windows_process_loopback::WindowsProcessLoopbackCapture;
use crate::windows_process_mute_lease::WindowsProcessMuteLease;

const MAX_ACTIVE_RELAYS: usize = 4;
const MAX_RETAINED_RELAYS: usize = 64;
const SUPERVISOR_INTERVAL: Duration = Duration::from_millis(100);
const SOURCE_AUDIO_STATUS_GRACE: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowsProcessRelayOrigin {
    Manual,
    Automatic,
}

#[derive(Clone, Debug, Serialize)]
pub struct WindowsProcessRelayStatus {
    /// Generated transient relay handle used by this manager's list/stop API.
    pub route_id: String,
    /// Durable saved intent ID associated with a route-scoped start, if any.
    /// Identifies the durable route; reconciliation still requires its
    /// separately persisted, default-off opt-in.
    pub saved_route_id: Option<String>,
    pub origin: WindowsProcessRelayOrigin,
    pub target_process_id: u32,
    pub endpoint_id: String,
    pub experimental: bool,
    pub applies_routes: bool,
    pub duplicate_prevention_guaranteed: bool,
    pub status: String,
    pub input_packets_received: u64,
    pub input_frames_received: u64,
    pub silent_packets_received: u64,
    pub source_sessions_initial: u64,
    pub source_sessions_tracked: u64,
    pub rendered_frames: u64,
    pub dropped_frames: u64,
    pub source_session_poll_interval_ms: u64,
    pub detail: Option<String>,
    pub error: Option<String>,
}

struct RelayRecord {
    status: Arc<Mutex<WindowsProcessRelayStatus>>,
    stop: Sender<()>,
    worker: Option<JoinHandle<()>>,
}

impl Drop for RelayRecord {
    fn drop(&mut self) {
        // Dropping the manager or pruning a terminal record must not detach an
        // active supervisor: it owns the renderer, capture worker, and mute
        // lease whose cleanup restores the source sessions.
        let _ = self.stop.send(());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct RelayWorkers {
    renderer: Option<WindowsWasapiRenderConsumer>,
    capture: Option<WindowsProcessLoopbackCapture>,
    mute_lease: Option<WindowsProcessMuteLease>,
}

impl RelayWorkers {
    fn stop(&mut self) -> Option<Result<(), String>> {
        if let Some(renderer) = self.renderer.take() {
            renderer.stop();
        }
        if let Some(capture) = self.capture.take() {
            capture.stop();
        }
        self.mute_lease.take().map(WindowsProcessMuteLease::restore)
    }
}

impl Drop for RelayWorkers {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

/// Bounded in-memory registry of experimental process relays. Process IDs are
/// transient selectors and are never persisted.
#[derive(Default)]
pub struct WindowsProcessRelayManager {
    routes: Mutex<HashMap<String, RelayRecord>>,
    start_gate: Mutex<()>,
    next_id: AtomicU64,
}

impl WindowsProcessRelayManager {
    pub fn start(
        &self,
        target_process_id: u32,
        endpoint_id: String,
    ) -> Result<WindowsProcessRelayStatus, String> {
        self.start_inner(
            target_process_id,
            endpoint_id,
            None,
            None,
            WindowsProcessRelayOrigin::Manual,
        )
    }

    /// Start the route-scoped experimental relay after checking that the
    /// process image still matches the durable application identity.
    pub fn start_verified(
        &self,
        target_process_id: u32,
        endpoint_id: String,
        application_id: String,
        saved_route_id: String,
    ) -> Result<WindowsProcessRelayStatus, String> {
        if !application_id
            .strip_prefix("exe:")
            .is_some_and(|path| !path.trim().is_empty())
        {
            return Err(
                "verified relay requires an exe:<full image path> application identity".to_owned(),
            );
        }
        if saved_route_id.trim().is_empty()
            || saved_route_id.len() > 128
            || saved_route_id.chars().any(char::is_control)
        {
            return Err("saved_route_id is invalid".to_owned());
        }
        self.start_inner(
            target_process_id,
            endpoint_id,
            Some(application_id),
            Some(saved_route_id),
            WindowsProcessRelayOrigin::Manual,
        )
    }

    /// Start a route-scoped relay owned by the default-off reconciler.
    pub fn start_verified_automatic(
        &self,
        target_process_id: u32,
        endpoint_id: String,
        application_id: String,
        saved_route_id: String,
    ) -> Result<WindowsProcessRelayStatus, String> {
        if !application_id
            .strip_prefix("exe:")
            .is_some_and(|path| !path.trim().is_empty())
        {
            return Err("verified relay requires an exe:<full image path> application identity".to_owned());
        }
        if saved_route_id.trim().is_empty()
            || saved_route_id.len() > 128
            || saved_route_id.chars().any(char::is_control)
        {
            return Err("saved_route_id is invalid".to_owned());
        }
        self.start_inner(
            target_process_id,
            endpoint_id,
            Some(application_id),
            Some(saved_route_id),
            WindowsProcessRelayOrigin::Automatic,
        )
    }

    fn start_inner(
        &self,
        target_process_id: u32,
        endpoint_id: String,
        expected_application_id: Option<String>,
        saved_route_id: Option<String>,
        origin: WindowsProcessRelayOrigin,
    ) -> Result<WindowsProcessRelayStatus, String> {
        if target_process_id == 0 {
            return Err("target_process_id must be nonzero".to_owned());
        }
        if endpoint_id.trim().is_empty()
            || endpoint_id.len() > 4096
            || endpoint_id.chars().any(char::is_control)
        {
            return Err("endpoint_id is invalid".to_owned());
        }

        // Starts are serialized independently from the registry, so slow OS
        // initialization never blocks list/stop. The reservation itself counts
        // toward PID and concurrency limits and is visible as starting.
        let _start = self
            .start_gate
            .lock()
            .map_err(|_| "process relay start lock poisoned".to_owned())?;
        let route_id = format!(
            "windows-process-relay-{}",
            self.next_id.fetch_add(1, Ordering::Relaxed) + 1
        );
        let initial_status = WindowsProcessRelayStatus {
            route_id: route_id.clone(),
            saved_route_id,
            origin,
            target_process_id,
            endpoint_id: endpoint_id.clone(),
            experimental: true,
            applies_routes: false,
            duplicate_prevention_guaranteed: false,
            status: "experimental_starting".to_owned(),
            input_packets_received: 0,
            input_frames_received: 0,
            silent_packets_received: 0,
            source_sessions_initial: 0,
            source_sessions_tracked: 0,
            rendered_frames: 0,
            dropped_frames: 0,
            source_session_poll_interval_ms: 500,
            detail: Some("Reserving process and initializing relay workers.".to_owned()),
            error: None,
        };
        let status = Arc::new(Mutex::new(initial_status));
        let (stop_tx, stop_rx) = mpsc::channel();
        let mut retired = Vec::new();
        {
            let mut routes = self
                .routes
                .lock()
                .map_err(|_| "process relay registry lock poisoned".to_owned())?;
            let terminal_ids = routes
                .iter()
                .filter_map(|(id, record)| {
                    record
                        .status
                        .lock()
                        .ok()
                        .filter(|status| {
                            status.status == "stopped" || status.status == "failed"
                        })
                        .map(|_| id.clone())
                })
                .collect::<Vec<_>>();
            for id in terminal_ids {
                if let Some(record) = routes.remove(&id) {
                    retired.push(record);
                }
            }
            if routes.len() >= MAX_RETAINED_RELAYS {
                return Err(format!(
                    "process relay registry is full (limit {MAX_RETAINED_RELAYS})"
                ));
            }
            if routes.values().any(|record| {
                record
                    .status
                    .lock()
                    .is_ok_and(|status| status.target_process_id == target_process_id)
            }) {
                return Err("a process relay for this PID is already active".to_owned());
            }
            if routes.len() >= MAX_ACTIVE_RELAYS {
                return Err(format!(
                    "active process relay limit reached ({MAX_ACTIVE_RELAYS})"
                ));
            }
            routes.insert(
                route_id.clone(),
                RelayRecord {
                    status: Arc::clone(&status),
                    stop: stop_tx.clone(),
                    worker: None,
                },
            );
        }
        // A terminal supervisor may still be joining after publishing status;
        // drop it outside the registry lock.
        drop(retired);

        let mut capture = match expected_application_id.as_ref() {
            Some(application_id) => WindowsProcessLoopbackCapture::start_verified(
                target_process_id,
                application_id.clone(),
            ),
            None => WindowsProcessLoopbackCapture::start(target_process_id),
        }
        .map_err(|error| {
            self.remove_starting_record(&route_id);
            format!("process-loopback capture startup failed: {error}")
        })?;
        if stop_was_requested(&stop_rx) {
            capture.stop();
            self.remove_starting_record(&route_id);
            return Err("process relay startup was cancelled".to_owned());
        }

        let mute_result = match expected_application_id {
            Some(application_id) => {
                WindowsProcessMuteLease::acquire_verified(target_process_id, application_id)
            }
            None => WindowsProcessMuteLease::acquire(target_process_id),
        };
        let mute_lease = match mute_result {
            Ok(lease) => lease,
            Err(error) => {
                capture.stop();
                self.remove_starting_record(&route_id);
                return Err(format!("source-session mute lease startup failed: {error}"));
            }
        };
        let source_sessions_initial = mute_lease.info.initial_session_count as u64;
        let source_sessions_tracked = mute_lease.tracked_session_count() as u64;
        if let Ok(mut current) = status.lock() {
            current.source_sessions_initial = source_sessions_initial;
            current.source_sessions_tracked = source_sessions_tracked;
            current.detail =
                Some("Capture and mute lease started; initializing renderer.".to_owned());
        }
        if stop_was_requested(&stop_rx) {
            capture.stop();
            let restore = mute_lease.restore();
            self.remove_starting_record(&route_id);
            return Err(match restore {
                Ok(()) => "process relay startup was cancelled".to_owned(),
                Err(error) => format!(
                    "process relay startup was cancelled; source restore failed: {error}"
                ),
            });
        }

        let chunks = match capture.take_chunks() {
            Ok(chunks) => chunks,
            Err(error) => {
                capture.stop();
                let restore = mute_lease.restore();
                self.remove_starting_record(&route_id);
                return Err(match restore {
                    Ok(()) => format!("could not connect capture chunks to render: {error}"),
                    Err(restore_error) => format!(
                        "could not connect capture chunks to render: {error}; source restore failed: {restore_error}"
                    ),
                });
            }
        };
        let renderer = match WindowsWasapiRenderConsumer::start(
            endpoint_id,
            capture.format.clone(),
            chunks,
        ) {
            Ok(renderer) => renderer,
            Err(error) => {
                capture.stop();
                let restore = mute_lease.restore();
                self.remove_starting_record(&route_id);
                return Err(match restore {
                    Ok(()) => format!("WASAPI render startup failed: {error}"),
                    Err(restore_error) => format!(
                        "WASAPI render startup failed: {error}; source restore failed: {restore_error}"
                    ),
                });
            }
        };
        if stop_was_requested(&stop_rx) {
            renderer.stop();
            capture.stop();
            let restore = mute_lease.restore();
            self.remove_starting_record(&route_id);
            return Err(match restore {
                Ok(()) => "process relay startup was cancelled".to_owned(),
                Err(error) => format!(
                    "process relay startup was cancelled; source restore failed: {error}"
                ),
            });
        }

        if let Ok(mut current) = status.lock() {
            current.detail = Some(
                "Workers started; waiting for rendered audio frames. Signal behavior is not qualified."
                    .to_owned(),
            );
        }
        let worker_status = Arc::clone(&status);
        let workers = RelayWorkers {
            renderer: Some(renderer),
            capture: Some(capture),
            mute_lease: Some(mute_lease),
        };
        let worker = thread::Builder::new()
            .name(format!("ozma-process-relay-{target_process_id}"))
            .spawn(move || supervise_relay(target_process_id, workers, stop_rx, worker_status));
        let worker = match worker {
            Ok(worker) => worker,
            Err(error) => {
                // The failed spawn drops its closure and RelayWorkers, whose
                // Drop stops renderer/capture and best-effort restores mute.
                self.remove_starting_record(&route_id);
                return Err(format!("could not start relay supervisor: {error}"));
            }
        };
        let mut worker = Some(worker);
        let attached = match self.routes.lock() {
            Ok(mut routes) => routes.get_mut(&route_id).is_some_and(|record| {
                record.worker = worker.take();
                true
            }),
            Err(_) => false,
        };
        if !attached {
            let _ = stop_tx.send(());
            // Never detach an already-running supervisor if the reservation
            // unexpectedly disappeared or the registry became poisoned.
            if let Some(worker) = worker {
                let _ = worker.join();
            }
            return Err("process relay reservation disappeared during startup".to_owned());
        }
        status
            .lock()
            .map(|current| current.clone())
            .map_err(|_| "process relay status lock poisoned".to_owned())
    }

    fn remove_starting_record(&self, route_id: &str) {
        let removed = self
            .routes
            .lock()
            .ok()
            .and_then(|mut routes| routes.remove(route_id));
        drop(removed);
    }

    pub fn list(&self) -> Result<Vec<WindowsProcessRelayStatus>, String> {
        let routes = self
            .routes
            .lock()
            .map_err(|_| "process relay registry lock poisoned".to_owned())?;
        let mut statuses = routes
            .values()
            .filter_map(|record| record.status.lock().ok().map(|status| status.clone()))
            .collect::<Vec<_>>();
        statuses.sort_by(|left, right| left.route_id.cmp(&right.route_id));
        Ok(statuses)
    }

    pub fn stop(&self, route_id: &str) -> Result<WindowsProcessRelayStatus, String> {
        let (status, worker) = {
            let mut routes = self
                .routes
                .lock()
                .map_err(|_| "process relay registry lock poisoned".to_owned())?;
            let record = routes
                .get_mut(route_id)
                .ok_or_else(|| "process relay was not found".to_owned())?;
            let _ = record.stop.send(());
            (Arc::clone(&record.status), record.worker.take())
        };
        if let Some(worker) = worker {
            worker
                .join()
                .map_err(|_| "process relay supervisor panicked during stop".to_owned())?;
        }
        status
            .lock()
            .map(|value| value.clone())
            .map_err(|_| "process relay status lock poisoned".to_owned())
    }
}

fn stop_was_requested(stop: &Receiver<()>) -> bool {
    matches!(stop.try_recv(), Ok(()) | Err(TryRecvError::Disconnected))
}

fn supervise_relay(
    target_process_id: u32,
    mut workers: RelayWorkers,
    stop: Receiver<()>,
    status: Arc<Mutex<WindowsProcessRelayStatus>>,
) {
    let mut terminal_error = None;
    let mut stopped_by_request = false;
    let initialized_at = Instant::now();

    loop {
        if stop.try_recv().is_ok() {
            stopped_by_request = true;
            break;
        }
        if let Some(render) = workers.renderer.as_ref() {
            match render.errors.try_recv() {
                Ok(error) => {
                    terminal_error = Some(format!("render worker failed: {error}"));
                    break;
                }
                Err(mpsc::TryRecvError::Disconnected) if render.worker_finished() => {
                    terminal_error = Some("render worker stopped unexpectedly".to_owned());
                    break;
                }
                Err(_) if render.worker_finished() => {
                    terminal_error = Some("render worker stopped unexpectedly".to_owned());
                    break;
                }
                Err(_) => {}
            }
            if render.worker_finished() {
                terminal_error = Some("render worker stopped unexpectedly".to_owned());
                break;
            }
        }
        if workers
            .mute_lease
            .as_ref()
            .is_some_and(WindowsProcessMuteLease::worker_finished)
        {
            let error = workers
                .mute_lease
                .take()
                .and_then(|lease| lease.restore().err());
            terminal_error = Some(
                error.unwrap_or_else(|| "source mute lease worker stopped unexpectedly".to_owned()),
            );
            break;
        }
        if let Some(render) = workers.renderer.as_ref() {
            if let Ok(mut snapshot) = status.lock() {
                snapshot.input_packets_received = render.input_packets_received();
                snapshot.input_frames_received = render.input_frames_received();
                snapshot.silent_packets_received = render.silent_packets_received();
                snapshot.rendered_frames = render.rendered_frames();
                snapshot.dropped_frames = render.dropped_frames();
                snapshot.source_sessions_tracked = workers
                    .mute_lease
                    .as_ref()
                    .map(|lease| lease.tracked_session_count() as u64)
                    .unwrap_or(0);
                if snapshot.rendered_frames > 0 {
                    snapshot.status = "experimental_rendering_unverified".to_owned();
                    snapshot.detail = Some("Frames were submitted to the WASAPI render client; this is not confirmation of acoustic output. Input packet/frame and Core Audio silent-flag counts are diagnostic only. Interaction with source-session mute has not been validated.".to_owned());
                } else if snapshot.input_packets_received > 0 {
                    snapshot.status = "experimental_waiting_for_render".to_owned();
                    snapshot.detail = Some("Source packets were received, but no frames have been submitted to WASAPI yet. Render output has not been confirmed.".to_owned());
                } else if initialized_at.elapsed() >= SOURCE_AUDIO_STATUS_GRACE {
                    snapshot.status = "experimental_waiting_for_source_audio".to_owned();
                    snapshot.detail = Some("Workers remain active, but no process-loopback source packets arrived during the initial 2 second observation window. This does not establish route or endpoint health.".to_owned());
                }
            }
        }
        match stop.recv_timeout(SUPERVISOR_INTERVAL) {
            Ok(()) => {
                stopped_by_request = true;
                break;
            }
            Err(RecvTimeoutError::Disconnected) => {
                stopped_by_request = true;
                break;
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
    }

    // Teardown order matters: stop output before capture, then restore source
    // sessions after both audio workers have stopped.
    let restore_result = workers.stop();
    if let Some(Err(error)) = restore_result {
        terminal_error = Some(match terminal_error {
            Some(previous) => format!("{previous}; source-session restoration failed: {error}"),
            None => format!("source-session restoration failed: {error}"),
        });
    }
    if let Ok(mut snapshot) = status.lock() {
        snapshot.source_sessions_tracked = 0;
        if let Some(error) = terminal_error {
            snapshot.status = "failed".to_owned();
            snapshot.error = Some(error.clone());
            snapshot.detail =
                Some("Relay workers stopped; source-session restoration was attempted.".to_owned());
        } else if stopped_by_request {
            snapshot.status = "stopped".to_owned();
            snapshot.detail =
                Some("Relay stopped and source mute states were restored.".to_owned());
        } else {
            snapshot.status = "failed".to_owned();
            snapshot.error = Some(format!(
                "relay supervisor for process {target_process_id} ended unexpectedly"
            ));
        }
    }
}
