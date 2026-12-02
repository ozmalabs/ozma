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

use crate::windows_audio_render::{RenderGainControl, WindowsWasapiRenderConsumer};
use crate::windows_process_loopback::{
    ProcessLoopbackChunk, ProcessLoopbackFormat, WindowsProcessLoopbackCapture,
};
use crate::windows_process_mute_lease::WindowsProcessMuteLease;

pub(crate) const MAX_ACTIVE_RELAYS: usize = 4;
pub(crate) const MAX_RETAINED_RELAYS: usize = 64;
const MAX_ACTIVE_OUTPUT_OWNERS: usize = 16;
const SUPERVISOR_INTERVAL: Duration = Duration::from_millis(100);
const SOURCE_AUDIO_STATUS_GRACE: Duration = Duration::from_secs(2);
const MAX_FANOUT_OUTPUTS: usize = 4;
const FANOUT_OUTPUT_QUEUE_CAPACITY: usize = 4;
const FANOUT_COMMAND_CAPACITY: usize = 16;
const FANOUT_SOURCE_POLL_INTERVAL: Duration = Duration::from_millis(20);

fn create_mix_bus_processor(
    bus: &ozma_audio::AudioIntentMixBus,
    source_id: &str,
    format: &ProcessLoopbackFormat,
) -> Result<ozma_audio::mix_bus::MixBusPcmBlockProcessor, String> {
    let sample_format = match format.sample_encoding {
        Some(ozma_audio::gain::SampleEncoding::Signed16) => {
            Some(ozma_audio::AudioIntentBusSampleFormat::Pcm16)
        }
        Some(ozma_audio::gain::SampleEncoding::Signed24) => {
            Some(ozma_audio::AudioIntentBusSampleFormat::Pcm24)
        }
        Some(ozma_audio::gain::SampleEncoding::Signed32) => {
            Some(ozma_audio::AudioIntentBusSampleFormat::Pcm32)
        }
        Some(ozma_audio::gain::SampleEncoding::Float32) => {
            Some(ozma_audio::AudioIntentBusSampleFormat::Float32)
        }
        Some(ozma_audio::gain::SampleEncoding::Unsigned8) | None => None,
    }
    .ok_or_else(|| {
        "experimental mix-bus relay requires signed 16/24/32-bit or Float32 capture PCM".to_owned()
    })?;
    ozma_audio::mix_bus::MixBusPcmBlockProcessor::new(
        bus,
        source_id,
        format.sample_rate_hz,
        format.channels as u8,
        sample_format,
    )
}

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
    /// Transient process capture/mute group shared by verified outputs.
    pub capture_group_id: String,
    /// Present only for groups started through durable `exe:` verification.
    pub verified_application_id: Option<String>,
    /// Durable saved intent ID associated with a route-scoped start, if any.
    /// Identifies the durable route; reconciliation still requires its
    /// separately persisted, default-off opt-in.
    pub saved_route_id: Option<String>,
    pub saved_mix_bus_id: Option<String>,
    /// Hash of the serialized saved mix-bus graph used by this relay, when any.
    pub saved_mix_bus_fingerprint: Option<String>,
    pub origin: WindowsProcessRelayOrigin,
    pub gain_millidb: i32,
    pub muted: bool,
    pub channel_map: Option<Vec<u8>>,
    pub target_process_id: u32,
    pub endpoint_id: String,
    pub experimental: bool,
    pub applies_routes: bool,
    pub duplicate_prevention_guaranteed: bool,
    pub status: String,
    pub input_packets_received: u64,
    pub input_frames_received: u64,
    pub silent_packets_received: u64,
    /// Latest Core Audio capture QPC position in 100 ns units; not latency.
    pub latest_capture_qpc_position_100ns: Option<u64>,
    /// Capture timestamp to successful WASAPI submission interval, not output latency.
    pub last_capture_to_submit_us: Option<u64>,
    pub source_sessions_initial: u64,
    pub source_sessions_tracked: u64,
    pub rendered_frames: u64,
    /// Latest WASAPI padding sample, in frames, when available.
    pub queued_output_frames: Option<u32>,
    /// Estimated queued WASAPI duration only; excludes other pipeline/device latency.
    pub estimated_output_queue_ms: Option<f64>,
    /// Peak of mapped/gained relay PCM in the current hold window, before
    /// WASAPI conversion/submission; not an acoustic endpoint measurement.
    pub relay_pcm_peak_dbfs: Option<f32>,
    pub dropped_frames: u64,
    /// Source frames dropped before reaching this output's render worker.
    pub fanout_dropped_frames: u64,
    pub source_session_poll_interval_ms: u64,
    pub detail: Option<String>,
    pub error: Option<String>,
}

struct RelayRecord {
    status: Arc<Mutex<WindowsProcessRelayStatus>>,
    group_id: String,
    stop: Sender<()>,
}

struct GroupSupervisor {
    group_id: String,
    target_pid: u32,
    verified_application_id: Option<String>,
    group: Arc<Mutex<ProcessCaptureGroup>>,
    stop: Sender<()>,
    worker: Mutex<Option<JoinHandle<()>>>,
    terminal_error: Arc<Mutex<Option<String>>>,
    operation_gate: Mutex<()>,
}

impl GroupSupervisor {
    fn start(
        group_id: String,
        target_pid: u32,
        verified_application_id: Option<String>,
        group: ProcessCaptureGroup,
    ) -> Result<Arc<Self>, String> {
        let group = Arc::new(Mutex::new(group));
        let (stop_tx, stop_rx) = mpsc::channel();
        let terminal_error = Arc::new(Mutex::new(None));
        let worker_group = Arc::clone(&group);
        let worker_terminal_error = Arc::clone(&terminal_error);
        let worker = thread::Builder::new()
            .name(format!("ozma-process-capture-group-{target_pid}"))
            .spawn(move || {
                supervise_group(target_pid, worker_group, stop_rx, worker_terminal_error)
            })
            .map_err(|error| format!("could not start capture group supervisor: {error}"))?;
        Ok(Arc::new(Self {
            group_id,
            target_pid,
            verified_application_id,
            group,
            stop: stop_tx,
            worker: Mutex::new(Some(worker)),
            terminal_error,
            operation_gate: Mutex::new(()),
        }))
    }

    fn stop_and_join(&self) {
        let _ = self.stop.send(());
        if let Ok(mut worker) = self.worker.lock() {
            if let Some(worker) = worker.take() {
                let _ = worker.join();
            }
        }
    }

    fn terminal_error(&self) -> Option<String> {
        self.terminal_error
            .lock()
            .ok()
            .and_then(|error| error.clone())
    }
}

impl Drop for GroupSupervisor {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Ok(worker) = self.worker.get_mut() {
            if let Some(worker) = worker.take() {
                let _ = worker.join();
            }
        }
    }
}

struct ProcessCaptureOutput {
    endpoint_id: String,
    renderer: WindowsWasapiRenderConsumer,
    fanout_dropped_frames: Arc<AtomicU64>,
    gain_control: RenderGainControl,
    channel_map: Option<Vec<u8>>,
    owners: HashMap<String, Arc<Mutex<WindowsProcessRelayStatus>>>,
    mix_bus: Option<(ozma_audio::AudioIntentMixBus, String)>,
}

enum FanoutCommand {
    Attach {
        output_id: String,
        sender: mpsc::SyncSender<Result<ProcessLoopbackChunk, String>>,
        dropped_frames: Arc<AtomicU64>,
    },
    Detach(String),
    Stop,
}

struct ChunkDispatcher {
    commands: mpsc::SyncSender<FanoutCommand>,
    errors: Receiver<String>,
    worker: Option<JoinHandle<()>>,
}

impl ChunkDispatcher {
    fn start(source: Receiver<Result<ProcessLoopbackChunk, String>>) -> Result<Self, String> {
        let (command_tx, command_rx) = mpsc::sync_channel(FANOUT_COMMAND_CAPACITY);
        let (error_tx, error_rx) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("ozma-process-capture-fanout".to_owned())
            .spawn(move || dispatch_capture_chunks(source, command_rx, error_tx))
            .map_err(|error| format!("could not start process capture fan-out: {error}"))?;
        Ok(Self {
            commands: command_tx,
            errors: error_rx,
            worker: Some(worker),
        })
    }

    fn attach(
        &self,
        output_id: String,
        sender: mpsc::SyncSender<Result<ProcessLoopbackChunk, String>>,
        dropped_frames: Arc<AtomicU64>,
    ) -> Result<(), String> {
        self.commands
            .send(FanoutCommand::Attach {
                output_id,
                sender,
                dropped_frames,
            })
            .map_err(|_| "process capture fan-out has stopped".to_owned())
    }

    fn detach(&self, output_id: String) {
        let _ = self.commands.send(FanoutCommand::Detach(output_id));
    }

    fn stop(&mut self) {
        let _ = self.commands.send(FanoutCommand::Stop);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for ChunkDispatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

fn dispatch_capture_chunks(
    source: Receiver<Result<ProcessLoopbackChunk, String>>,
    commands: Receiver<FanoutCommand>,
    errors: Sender<String>,
) {
    let mut outputs: HashMap<
        String,
        (
            mpsc::SyncSender<Result<ProcessLoopbackChunk, String>>,
            Arc<AtomicU64>,
        ),
    > = HashMap::new();
    let mut stopping = false;
    while !stopping {
        loop {
            match commands.try_recv() {
                Ok(FanoutCommand::Attach {
                    output_id,
                    sender,
                    dropped_frames,
                }) => {
                    if outputs.len() < MAX_FANOUT_OUTPUTS {
                        outputs.insert(output_id, (sender, dropped_frames));
                    }
                }
                Ok(FanoutCommand::Detach(output_id)) => {
                    outputs.remove(&output_id);
                }
                Ok(FanoutCommand::Stop) => {
                    stopping = true;
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    stopping = true;
                    break;
                }
            }
        }
        if stopping {
            break;
        }
        match source.recv_timeout(FANOUT_SOURCE_POLL_INTERVAL) {
            Ok(Ok(chunk)) => {
                let mut disconnected = Vec::new();
                for (output_id, (sender, dropped_frames)) in &outputs {
                    match sender.try_send(Ok(chunk.clone())) {
                        Ok(()) => {}
                        Err(mpsc::TrySendError::Full(_)) => {
                            dropped_frames.fetch_add(chunk.frame_count as u64, Ordering::AcqRel);
                        }
                        Err(mpsc::TrySendError::Disconnected(_)) => {
                            disconnected.push(output_id.clone());
                        }
                    }
                }
                for output_id in disconnected {
                    outputs.remove(&output_id);
                }
            }
            Ok(Err(error)) => {
                let _ = errors.send(format!("process-loopback capture failed: {error}"));
                break;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                let _ =
                    errors.send("process-loopback capture channel closed unexpectedly".to_owned());
                break;
            }
        }
    }
}

pub(crate) struct ProcessCaptureGroup {
    target_pid: u32,
    /// `None` identifies an intentionally isolated generic PID start.
    verified_application_id: Option<String>,
    capture: Option<WindowsProcessLoopbackCapture>,
    format: ProcessLoopbackFormat,
    dispatcher: Option<ChunkDispatcher>,
    outputs: HashMap<String, ProcessCaptureOutput>,
    owner_endpoints: HashMap<String, String>,
    mute_lease: Option<WindowsProcessMuteLease>,
}

impl ProcessCaptureGroup {
    pub(crate) fn start(
        target_pid: u32,
        mut capture: WindowsProcessLoopbackCapture,
        mute_lease: WindowsProcessMuteLease,
        verified_application_id: Option<String>,
    ) -> Result<Self, String> {
        let format = capture.format.clone();
        let source = match capture.take_chunks() {
            Ok(source) => source,
            Err(error) => {
                capture.stop();
                let restore = mute_lease.restore();
                return Err(match restore {
                    Ok(()) => format!("could not transfer capture chunks: {error}"),
                    Err(restore_error) => format!(
                        "could not transfer capture chunks: {error}; source restore failed: {restore_error}"
                    ),
                });
            }
        };
        let dispatcher = match ChunkDispatcher::start(source) {
            Ok(dispatcher) => dispatcher,
            Err(error) => {
                capture.stop();
                let restore = mute_lease.restore();
                return Err(match restore {
                    Ok(()) => error,
                    Err(restore_error) => {
                        format!("{error}; source restore failed: {restore_error}")
                    }
                });
            }
        };
        Ok(Self {
            target_pid,
            verified_application_id,
            capture: Some(capture),
            format,
            dispatcher: Some(dispatcher),
            outputs: HashMap::new(),
            owner_endpoints: HashMap::new(),
            mute_lease: Some(mute_lease),
        })
    }

    pub(crate) fn attach_output(
        &mut self,
        output_id: String,
        endpoint_id: String,
        gain_millidb: i32,
        muted: bool,
        channel_map: Option<Vec<u8>>,
        mix_bus: Option<(ozma_audio::AudioIntentMixBus, String)>,
        status: Arc<Mutex<WindowsProcessRelayStatus>>,
    ) -> Result<(), String> {
        if self.target_pid == 0
            || self
                .capture
                .as_ref()
                .is_none_or(|capture| capture.target_pid != self.target_pid)
        {
            return Err("capture group process identity is no longer available".to_owned());
        }
        if self
            .verified_application_id
            .as_deref()
            .is_some_and(|application_id| {
                !application_id
                    .strip_prefix("exe:")
                    .is_some_and(|path| !path.trim().is_empty())
            })
        {
            return Err("verified capture group has an invalid application identity".to_owned());
        }
        if let Ok(mut status) = status.lock() {
            status.source_sessions_initial = self
                .mute_lease
                .as_ref()
                .map(|lease| lease.info.initial_session_count as u64)
                .unwrap_or(0);
            status.source_sessions_tracked = self
                .mute_lease
                .as_ref()
                .map(|lease| lease.tracked_session_count() as u64)
                .unwrap_or(0);
        }
        if self.owner_endpoints.contains_key(&output_id) {
            return Err("capture group route owner is already attached".to_owned());
        }
        if let Some(output) = self.outputs.get_mut(&endpoint_id) {
            if output.gain_control.values() != (gain_millidb, muted)
                || output.channel_map != channel_map
                || output.mix_bus != mix_bus
            {
                return Err(
                    "routes sharing an output endpoint must use identical gain, mute, channel map, and mix-bus processor configuration"
                        .to_owned(),
                );
            }
            output.owners.insert(output_id.clone(), status);
            self.owner_endpoints.insert(output_id, endpoint_id);
            return Ok(());
        }
        if self.outputs.len() >= MAX_FANOUT_OUTPUTS {
            return Err(format!(
                "capture group output limit reached ({MAX_FANOUT_OUTPUTS})"
            ));
        }
        let (sender, receiver) = mpsc::sync_channel(FANOUT_OUTPUT_QUEUE_CAPACITY);
        let fanout_dropped_frames = Arc::new(AtomicU64::new(0));
        let dispatcher = self
            .dispatcher
            .as_ref()
            .ok_or_else(|| "process capture fan-out is stopped".to_owned())?;
        let gain_control = RenderGainControl::new(gain_millidb, muted)?;
        let mix_processor = mix_bus
            .as_ref()
            .map(|(bus, source_id)| create_mix_bus_processor(bus, source_id, &self.format))
            .transpose()?;
        dispatcher.attach(
            endpoint_id.clone(),
            sender,
            Arc::clone(&fanout_dropped_frames),
        )?;
        let renderer = match WindowsWasapiRenderConsumer::start(
            endpoint_id.clone(),
            self.format.clone(),
            receiver,
            gain_control.clone(),
            channel_map.clone(),
            mix_processor,
        ) {
            Ok(renderer) => renderer,
            Err(error) => {
                dispatcher.detach(endpoint_id);
                return Err(error);
            }
        };
        let mut owners = HashMap::new();
        owners.insert(output_id.clone(), status);
        self.outputs.insert(
            endpoint_id.clone(),
            ProcessCaptureOutput {
                endpoint_id: endpoint_id.clone(),
                renderer,
                fanout_dropped_frames,
                gain_control,
                channel_map,
                owners,
                mix_bus,
            },
        );
        self.owner_endpoints.insert(output_id, endpoint_id);
        Ok(())
    }

    pub(crate) fn can_update_output_controls(
        &mut self,
        output_id: &str,
        saved_route_id: &str,
        gain_millidb: i32,
        muted: bool,
    ) -> Result<(), String> {
        let endpoint_id = self
            .owner_endpoints
            .get(output_id)
            .ok_or_else(|| "route owner is not attached to this capture group".to_owned())?;
        let output = self
            .outputs
            .get_mut(endpoint_id)
            .ok_or_else(|| "route output is no longer active".to_owned())?;
        if output.owners.iter().any(|(owner_id, owner_status)| {
            owner_id != output_id
                && owner_status
                    .lock()
                    .is_ok_and(|owner| owner.saved_route_id.as_deref() != Some(saved_route_id))
                && output.gain_control.values() != (gain_millidb, muted)
        }) {
            return Err("cannot change controls while another saved route owns the shared endpoint; align route settings or detach that owner first".to_owned());
        }
        Ok(())
    }

    pub(crate) fn update_output_controls(
        &mut self,
        output_id: &str,
        gain_millidb: i32,
        muted: bool,
    ) -> Result<(), String> {
        let endpoint_id = self
            .owner_endpoints
            .get(output_id)
            .ok_or_else(|| "route owner is not attached to this capture group".to_owned())?;
        let output = self
            .outputs
            .get_mut(endpoint_id)
            .ok_or_else(|| "route output is no longer active".to_owned())?;
        output.gain_control.update(gain_millidb, muted)?;
        for owner_status in output.owners.values() {
            if let Ok(mut owner_status) = owner_status.lock() {
                owner_status.gain_millidb = gain_millidb;
                owner_status.muted = muted;
            }
        }
        Ok(())
    }

    #[allow(dead_code)] // Used by the next manager fan-out integration cycle.
    pub(crate) fn detach_output(&mut self, output_id: &str) {
        if let Some(endpoint_id) = self.owner_endpoints.remove(output_id) {
            let mut remove_output = false;
            if let Some(output) = self.outputs.get_mut(&endpoint_id) {
                if let Some(status) = output.owners.remove(output_id) {
                    if let Ok(mut status) = status.lock() {
                        status.status = "stopped".to_owned();
                        status.detail = Some(
                            "This route owner detached; a shared output may remain active for another route.".to_owned(),
                        );
                    }
                }
                remove_output = output.owners.is_empty();
            }
            if remove_output {
                if let Some(output) = self.outputs.remove(&endpoint_id) {
                    output.renderer.stop();
                }
                if let Some(dispatcher) = self.dispatcher.as_ref() {
                    dispatcher.detach(endpoint_id);
                }
            }
        }
    }

    fn output_ids(&self) -> Vec<String> {
        self.outputs.keys().cloned().collect()
    }

    fn has_outputs(&self) -> bool {
        !self.outputs.is_empty()
    }

    fn fail_output(&mut self, endpoint_id: &str, error: String) {
        if let Some(output) = self.outputs.remove(endpoint_id) {
            if let Some(dispatcher) = self.dispatcher.as_ref() {
                dispatcher.detach(endpoint_id.to_owned());
            }
            for (owner_id, status) in output.owners {
                self.owner_endpoints.remove(&owner_id);
                if let Ok(mut status) = status.lock() {
                    status.status = "failed".to_owned();
                    status.error = Some(error.clone());
                    status.detail = Some(
                        "This output renderer failed; other group outputs are unaffected."
                            .to_owned(),
                    );
                }
            }
            output.renderer.stop();
        }
    }

    fn update_output_statuses(&self, initialized_for: Duration) {
        for output in self.outputs.values() {
            for status in output.owners.values() {
                if let Ok(mut snapshot) = status.lock() {
                    snapshot.input_packets_received = output.renderer.input_packets_received();
                    snapshot.input_frames_received = output.renderer.input_frames_received();
                    snapshot.silent_packets_received = output.renderer.silent_packets_received();
                    snapshot.latest_capture_qpc_position_100ns =
                        output.renderer.latest_capture_qpc_position_100ns();
                    snapshot.last_capture_to_submit_us =
                        output.renderer.last_capture_to_submit_us();
                    snapshot.queued_output_frames = output.renderer.queued_output_frames();
                    snapshot.estimated_output_queue_ms =
                        output.renderer.estimated_output_queue_ms();
                    snapshot.relay_pcm_peak_dbfs = output.renderer.relay_pcm_peak_dbfs();
                    snapshot.rendered_frames = output.renderer.rendered_frames();
                    snapshot.dropped_frames = output.renderer.dropped_frames();
                    snapshot.fanout_dropped_frames =
                        output.fanout_dropped_frames.load(Ordering::Acquire);
                    snapshot.source_sessions_tracked = self
                        .mute_lease
                        .as_ref()
                        .map(|lease| lease.tracked_session_count() as u64)
                        .unwrap_or(0);
                    if snapshot.rendered_frames > 0 {
                        snapshot.status = "experimental_rendering_unverified".to_owned();
                        snapshot.detail = Some("Frames were submitted to the WASAPI render client; this is not confirmation of acoustic output. Interaction with source-session mute has not been validated.".to_owned());
                    } else if snapshot.input_packets_received > 0 {
                        snapshot.status = "experimental_waiting_for_render".to_owned();
                        snapshot.detail = Some(
                            "Source packets reached this endpoint queue, but no frames have been submitted yet.".to_owned(),
                        );
                    } else if initialized_for >= SOURCE_AUDIO_STATUS_GRACE {
                        snapshot.status = "experimental_waiting_for_source_audio".to_owned();
                        snapshot.detail = Some("The process group remains active, but no source packets arrived during the initial observation window.".to_owned());
                    }
                }
            }
        }
    }

    fn fail_all(&mut self, error: String) {
        for (_, output) in self.outputs.drain() {
            if let Some(dispatcher) = self.dispatcher.as_ref() {
                dispatcher.detach(output.endpoint_id.clone());
            }
            for (owner_id, status) in output.owners {
                self.owner_endpoints.remove(&owner_id);
                if let Ok(mut status) = status.lock() {
                    status.status = "failed".to_owned();
                    status.error = Some(error.clone());
                    status.detail = Some("Capture group failed; all outputs were stopped and source restoration was attempted.".to_owned());
                }
            }
            output.renderer.stop();
        }
    }

    fn take_dispatcher_error(&self) -> Option<String> {
        self.dispatcher
            .as_ref()
            .and_then(|dispatcher| dispatcher.errors.try_recv().ok())
    }

    pub(crate) fn stop(&mut self) -> Option<Result<(), String>> {
        for (_, output) in self.outputs.drain() {
            output.renderer.stop();
            for status in output.owners.into_values() {
                if let Ok(mut status) = status.lock() {
                    status.source_sessions_tracked = 0;
                    if status.status == "experimental_starting"
                        || status.status.starts_with("experimental_waiting")
                        || status.status == "experimental_rendering_unverified"
                    {
                        status.status = "stopped".to_owned();
                        status.detail = Some(
                            "Capture group stopped; source mute restoration was attempted."
                                .to_owned(),
                        );
                    }
                }
            }
        }
        self.owner_endpoints.clear();
        if let Some(mut dispatcher) = self.dispatcher.take() {
            dispatcher.stop();
        }
        if let Some(capture) = self.capture.take() {
            capture.stop();
        }
        self.mute_lease.take().map(WindowsProcessMuteLease::restore)
    }
}

impl Drop for ProcessCaptureGroup {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

/// Bounded in-memory registry of experimental process relays. Process IDs are
/// transient selectors and are never persisted.
#[derive(Default)]
pub struct WindowsProcessRelayManager {
    routes: Mutex<HashMap<String, RelayRecord>>,
    groups: Mutex<HashMap<String, Arc<GroupSupervisor>>>,
    start_gate: Mutex<()>,
    next_id: AtomicU64,
    next_group_id: AtomicU64,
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
            0,
            false,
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
        gain_millidb: i32,
        muted: bool,
        channel_map: Option<Vec<u8>>,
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
            gain_millidb,
            muted,
            channel_map,
            None,
            WindowsProcessRelayOrigin::Manual,
        )
    }

    /// Start a manually requested one-source saved mix-bus relay.
    pub fn start_verified_mix_bus(
        &self,
        target_process_id: u32,
        endpoint_id: String,
        application_id: String,
        saved_route_id: String,
        bus: ozma_audio::AudioIntentMixBus,
        source_plumb_id: String,
        gain_millidb: i32,
        muted: bool,
        channel_map: Option<Vec<u8>>,
    ) -> Result<WindowsProcessRelayStatus, String> {
        self.start_verified_mix_bus_with_origin(
            target_process_id,
            endpoint_id,
            application_id,
            saved_route_id,
            bus,
            source_plumb_id,
            gain_millidb,
            muted,
            channel_map,
            WindowsProcessRelayOrigin::Manual,
        )
    }

    /// Start a one-source saved mix-bus relay owned by the default-off
    /// reconciler.
    pub fn start_verified_mix_bus_automatic(
        &self,
        target_process_id: u32,
        endpoint_id: String,
        application_id: String,
        saved_route_id: String,
        bus: ozma_audio::AudioIntentMixBus,
        source_plumb_id: String,
        gain_millidb: i32,
        muted: bool,
        channel_map: Option<Vec<u8>>,
    ) -> Result<WindowsProcessRelayStatus, String> {
        self.start_verified_mix_bus_with_origin(
            target_process_id,
            endpoint_id,
            application_id,
            saved_route_id,
            bus,
            source_plumb_id,
            gain_millidb,
            muted,
            channel_map,
            WindowsProcessRelayOrigin::Automatic,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn start_verified_mix_bus_with_origin(
        &self,
        target_process_id: u32,
        endpoint_id: String,
        application_id: String,
        saved_route_id: String,
        bus: ozma_audio::AudioIntentMixBus,
        source_plumb_id: String,
        gain_millidb: i32,
        muted: bool,
        channel_map: Option<Vec<u8>>,
        origin: WindowsProcessRelayOrigin,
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
        if bus.id.trim().is_empty()
            || source_plumb_id.trim().is_empty()
            || bus.inputs.len() != 1
            || bus.inputs[0].source_id != source_plumb_id
        {
            return Err("experimental live mix-bus relay supports exactly one source matching the saved application Plumb".to_owned());
        }
        self.start_inner(
            target_process_id,
            endpoint_id,
            Some(application_id),
            Some(saved_route_id),
            gain_millidb,
            muted,
            channel_map,
            Some((bus, source_plumb_id)),
            origin,
        )
    }

    /// Start a route-scoped relay owned by the default-off reconciler.
    pub fn start_verified_automatic(
        &self,
        target_process_id: u32,
        endpoint_id: String,
        application_id: String,
        saved_route_id: String,
        gain_millidb: i32,
        muted: bool,
        channel_map: Option<Vec<u8>>,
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
            gain_millidb,
            muted,
            channel_map,
            None,
            WindowsProcessRelayOrigin::Automatic,
        )
    }

    fn start_inner(
        &self,
        target_process_id: u32,
        endpoint_id: String,
        expected_application_id: Option<String>,
        saved_route_id: Option<String>,
        gain_millidb: i32,
        muted: bool,
        channel_map: Option<Vec<u8>>,
        mix_bus: Option<(ozma_audio::AudioIntentMixBus, String)>,
        origin: WindowsProcessRelayOrigin,
    ) -> Result<WindowsProcessRelayStatus, String> {
        if target_process_id == 0 {
            return Err("target_process_id must be nonzero".to_owned());
        }
        if !(-60_000..=12_000).contains(&gain_millidb) {
            return Err("gain must be between -60000 and 12000 millidecibels".to_owned());
        }
        if let Some(channel_map) = &channel_map {
            ozma_audio::validate_channel_map(channel_map)
                .map_err(|error| format!("invalid channel map: {error}"))?;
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
        let mut retired_routes = Vec::new();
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
                        .filter(|status| status.status == "stopped" || status.status == "failed")
                        .map(|_| id.clone())
                })
                .collect::<Vec<_>>();
            for id in terminal_ids {
                if let Some(record) = routes.remove(&id) {
                    retired_routes.push(record);
                }
            }
            if routes.len() >= MAX_RETAINED_RELAYS {
                return Err(format!(
                    "process relay registry is full (limit {MAX_RETAINED_RELAYS})"
                ));
            }
        }
        drop(retired_routes);

        let mut retired_groups = Vec::new();
        let existing_group = {
            let mut groups = self
                .groups
                .lock()
                .map_err(|_| "process relay group registry lock poisoned".to_owned())?;
            let terminal_ids = groups
                .iter()
                .filter_map(|(id, group)| {
                    group
                        .worker
                        .lock()
                        .ok()
                        .is_some_and(|worker| worker.as_ref().is_none_or(JoinHandle::is_finished))
                        .then(|| id.clone())
                })
                .collect::<Vec<_>>();
            for id in terminal_ids {
                if let Some(group) = groups.remove(&id) {
                    retired_groups.push(group);
                }
            }
            if let Some(application_id) = expected_application_id.as_deref() {
                groups
                    .values()
                    .find(|group| {
                        group.target_pid == target_process_id
                            && group.verified_application_id.as_deref() == Some(application_id)
                    })
                    .cloned()
            } else {
                None
            }
        };
        drop(retired_groups);

        let active_same_pid = self
            .routes
            .lock()
            .map_err(|_| "process relay registry lock poisoned".to_owned())?
            .values()
            .filter(|record| {
                record.status.lock().is_ok_and(|status| {
                    status.target_process_id == target_process_id
                        && status.status != "stopped"
                        && status.status != "failed"
                })
            })
            .map(|record| record.group_id.clone())
            .collect::<Vec<_>>();
        if active_same_pid.iter().any(|group_id| {
            existing_group
                .as_ref()
                .is_none_or(|group| group.group_id != *group_id)
        }) {
            return Err("an unrelated relay group already owns this PID".to_owned());
        }

        let group_id = existing_group.as_ref().map_or_else(
            || {
                format!(
                    "windows-process-group-{}",
                    self.next_group_id.fetch_add(1, Ordering::Relaxed) + 1
                )
            },
            |group| group.group_id.clone(),
        );
        if existing_group.is_none() {
            let active_groups = self
                .groups
                .lock()
                .map_err(|_| "process relay group registry lock poisoned".to_owned())?
                .values()
                .filter(|group| {
                    group.worker.lock().is_ok_and(|worker| {
                        worker.as_ref().is_some_and(|worker| !worker.is_finished())
                    })
                })
                .count();
            if active_groups >= MAX_ACTIVE_RELAYS {
                return Err(format!(
                    "active process capture group limit reached ({MAX_ACTIVE_RELAYS})"
                ));
            }
        }
        let route_id = format!(
            "windows-process-relay-{}",
            self.next_id.fetch_add(1, Ordering::Relaxed) + 1
        );
        let saved_mix_bus_fingerprint = mix_bus
            .as_ref()
            .map(|(bus, _)| {
                use sha2::Digest as _;
                serde_json::to_vec(bus)
                    .map(|bytes| format!("{:x}", sha2::Sha256::digest(bytes)))
                    .map_err(|error| format!("could not fingerprint saved mix bus: {error}"))
            })
            .transpose()?;
        let status = Arc::new(Mutex::new(WindowsProcessRelayStatus {
            route_id: route_id.clone(),
            capture_group_id: group_id.clone(),
            verified_application_id: expected_application_id.clone(),
            saved_route_id,
            saved_mix_bus_id: mix_bus.as_ref().map(|(bus, _)| bus.id.clone()),
            saved_mix_bus_fingerprint,
            origin,
            gain_millidb,
            muted,
            channel_map: channel_map.clone(),
            target_process_id,
            endpoint_id: endpoint_id.clone(),
            experimental: true,
            applies_routes: false,
            duplicate_prevention_guaranteed: false,
            status: "experimental_starting".to_owned(),
            input_packets_received: 0,
            input_frames_received: 0,
            silent_packets_received: 0,
            latest_capture_qpc_position_100ns: None,
            last_capture_to_submit_us: None,
            source_sessions_initial: 0,
            source_sessions_tracked: 0,
            rendered_frames: 0,
            queued_output_frames: None,
            estimated_output_queue_ms: None,
            relay_pcm_peak_dbfs: None,
            dropped_frames: 0,
            fanout_dropped_frames: 0,
            source_session_poll_interval_ms: 500,
            detail: Some(if let Some((bus, _)) = &mix_bus {
                format!("Validating and starting manual one-source mix bus `{}`; exact capture format required, no resampling. Virtual capture endpoint/driver remains unresolved; this is not an applied route and duplicate prevention is not guaranteed.", bus.id)
            } else {
                "Reserving a shared process capture group and output renderer.".to_owned()
            }),
            error: None,
        }));
        let (stop_tx, stop_rx) = mpsc::channel();
        {
            let mut routes = self
                .routes
                .lock()
                .map_err(|_| "process relay registry lock poisoned".to_owned())?;
            if routes.len() >= MAX_ACTIVE_OUTPUT_OWNERS {
                return Err(format!(
                    "active relay output owner limit reached ({MAX_ACTIVE_OUTPUT_OWNERS})"
                ));
            }
            routes.insert(
                route_id.clone(),
                RelayRecord {
                    status: Arc::clone(&status),
                    group_id: group_id.clone(),
                    stop: stop_tx.clone(),
                },
            );
        }

        if let Some(group) = existing_group {
            let application_id = expected_application_id.as_deref().ok_or_else(|| {
                "unverified starts cannot join a process capture group".to_owned()
            })?;
            WindowsProcessLoopbackCapture::verify_running_identity(
                target_process_id,
                application_id,
            )
            .map_err(|error| {
                self.remove_starting_record(&route_id);
                error
            })?;
            let _operation = match group.operation_gate.lock() {
                Ok(operation) => operation,
                Err(_) => {
                    self.remove_starting_record(&route_id);
                    return Err("process capture group operation lock poisoned".to_owned());
                }
            };
            let attach = match group.group.lock() {
                Ok(mut group_state) => group_state.attach_output(
                    route_id.clone(),
                    endpoint_id,
                    gain_millidb,
                    muted,
                    channel_map.clone(),
                    mix_bus.clone(),
                    Arc::clone(&status),
                ),
                Err(_) => Err("process capture group lock poisoned".to_owned()),
            };
            if let Err(error) = attach {
                self.remove_starting_record(&route_id);
                return Err(error);
            }
            if stop_was_requested(&stop_rx) {
                if let Ok(mut group_state) = group.group.lock() {
                    group_state.detach_output(&route_id);
                }
                self.remove_starting_record(&route_id);
                return Err("process relay startup was cancelled".to_owned());
            }
            return status
                .lock()
                .map(|current| current.clone())
                .map_err(|_| "process relay status lock poisoned".to_owned());
        }

        let capture = match expected_application_id.as_ref() {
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
        if let Some((bus, source_id)) = &mix_bus {
            if let Err(error) = create_mix_bus_processor(bus, source_id, &capture.format) {
                capture.stop();
                self.remove_starting_record(&route_id);
                return Err(error);
            }
        }
        if stop_was_requested(&stop_rx) {
            capture.stop();
            self.remove_starting_record(&route_id);
            return Err("process relay startup was cancelled".to_owned());
        }

        let mute_result = match expected_application_id.as_ref() {
            Some(application_id) => {
                WindowsProcessMuteLease::acquire_verified(target_process_id, application_id.clone())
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
            current.detail = Some(if let Some((bus, _)) = &mix_bus {
                format!("Capture format matched saved bus `{}` and the source mute lease started; initializing bus processing and renderer. This remains experimental, unapplied, and without duplicate prevention.", bus.id)
            } else {
                "Capture and mute lease started; initializing renderer.".to_owned()
            });
        }
        if stop_was_requested(&stop_rx) {
            capture.stop();
            let restore = mute_lease.restore();
            self.remove_starting_record(&route_id);
            return Err(match restore {
                Ok(()) => "process relay startup was cancelled".to_owned(),
                Err(error) => {
                    format!("process relay startup was cancelled; source restore failed: {error}")
                }
            });
        }

        let mut group = match ProcessCaptureGroup::start(
            target_process_id,
            capture,
            mute_lease,
            expected_application_id.clone(),
        ) {
            Ok(group) => group,
            Err(error) => {
                self.remove_starting_record(&route_id);
                return Err(format!(
                    "could not initialize process capture group: {error}"
                ));
            }
        };
        if let Err(error) = group.attach_output(
            route_id.clone(),
            endpoint_id,
            gain_millidb,
            muted,
            channel_map,
            mix_bus,
            Arc::clone(&status),
        ) {
            let restore = group.stop();
            self.remove_starting_record(&route_id);
            return Err(match restore {
                Some(Err(restore_error)) => format!(
                    "WASAPI output startup failed: {error}; source restore failed: {restore_error}"
                ),
                _ => format!("WASAPI output startup failed: {error}"),
            });
        }
        if stop_was_requested(&stop_rx) {
            let restore = group.stop();
            self.remove_starting_record(&route_id);
            return Err(match restore {
                Some(Ok(())) | None => "process relay startup was cancelled".to_owned(),
                Some(Err(error)) => {
                    format!("process relay startup was cancelled; source restore failed: {error}")
                }
            });
        }

        if let Ok(mut current) = status.lock() {
            current.detail = Some(
                "Workers started; waiting for rendered audio frames. Signal behavior is not qualified."
                    .to_owned(),
            );
        }
        if stop_was_requested(&stop_rx) {
            let _ = group.stop();
            self.remove_starting_record(&route_id);
            return Err("process relay startup was cancelled".to_owned());
        }
        let supervisor = match GroupSupervisor::start(
            group_id.clone(),
            target_process_id,
            expected_application_id,
            group,
        ) {
            Ok(supervisor) => supervisor,
            Err(error) => {
                self.remove_starting_record(&route_id);
                return Err(error);
            }
        };
        self.groups
            .lock()
            .map_err(|_| "process relay group registry lock poisoned".to_owned())?
            .insert(group_id, supervisor);
        if stop_was_requested(&stop_rx) {
            let _ = self.stop(&route_id);
            return Err("process relay startup was cancelled".to_owned());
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

    /// Apply persisted route controls to active owners. Owners sharing one
    /// endpoint renderer update together only when they belong to the same
    /// durable route; cross-route owners must keep identical controls.
    pub fn update_saved_route_controls(
        &self,
        saved_route_id: &str,
        gain_millidb: i32,
        muted: bool,
    ) -> Result<usize, String> {
        self.update_saved_route_controls_with_persist(
            saved_route_id,
            gain_millidb,
            muted,
            || Ok(()),
        )
    }

    pub fn update_saved_route_controls_with_persist<F>(
        &self,
        saved_route_id: &str,
        gain_millidb: i32,
        muted: bool,
        persist: F,
    ) -> Result<usize, String>
    where
        F: FnOnce() -> Result<(), String>,
    {
        if !(-60_000..=12_000).contains(&gain_millidb) {
            return Err("gain must be between -60000 and 12000 millidecibels".to_owned());
        }
        let _start = self
            .start_gate
            .lock()
            .map_err(|_| "process relay start lock poisoned".to_owned())?;
        let owners = self
            .routes
            .lock()
            .map_err(|_| "process relay registry lock poisoned".to_owned())?
            .iter()
            .filter_map(|(relay_id, record)| {
                record.status.lock().ok().and_then(|status| {
                    (status.saved_route_id.as_deref() == Some(saved_route_id)
                        && status.status != "stopped"
                        && status.status != "failed")
                        .then(|| (relay_id.clone(), record.group_id.clone()))
                })
            })
            .collect::<Vec<_>>();
        let groups_by_id = self
            .groups
            .lock()
            .map_err(|_| "process relay group registry lock poisoned".to_owned())?;
        let groups = owners
            .iter()
            .filter_map(|(_, group_id)| groups_by_id.get(group_id).cloned())
            .fold(Vec::<Arc<GroupSupervisor>>::new(), |mut groups, group| {
                if !groups
                    .iter()
                    .any(|existing| existing.group_id == group.group_id)
                {
                    groups.push(group);
                }
                groups
            });
        let mut groups = groups;
        groups.sort_by(|left, right| left.group_id.cmp(&right.group_id));
        if groups.len()
            != owners
                .iter()
                .map(|(_, id)| id)
                .collect::<std::collections::HashSet<_>>()
                .len()
        {
            return Err("active route relay has no capture group".to_owned());
        }
        drop(groups_by_id);
        let _operation_guards = groups
            .iter()
            .map(|group| group.operation_gate.lock())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| "process capture group operation lock poisoned".to_owned())?;
        for (relay_id, group_id) in &owners {
            let group = groups
                .iter()
                .find(|group| group.group_id == *group_id)
                .ok_or_else(|| "active route relay has no capture group".to_owned())?;
            group
                .group
                .lock()
                .map_err(|_| "process capture group lock poisoned".to_owned())?
                .can_update_output_controls(relay_id, saved_route_id, gain_millidb, muted)?;
        }
        persist()?;
        for (relay_id, group_id) in &owners {
            let group = groups
                .iter()
                .find(|group| group.group_id == *group_id)
                .ok_or_else(|| "active route relay has no capture group".to_owned())?;
            group
                .group
                .lock()
                .map_err(|_| "process capture group lock poisoned".to_owned())?
                .update_output_controls(relay_id, gain_millidb, muted)?;
        }
        Ok(owners.len())
    }

    /// Stop automatic owners before persisting a new channel map. Holding the
    /// start gate prevents reconciliation from racing in a relay with the old
    /// map between stop and persist. Manual owners are left untouched and make
    /// the update fail.
    pub fn update_saved_route_channel_map_with_persist<F>(
        &self,
        saved_route_id: &str,
        channel_map: Option<&[u8]>,
        persist: F,
    ) -> Result<usize, String>
    where
        F: FnOnce() -> Result<(), String>,
    {
        if let Some(channel_map) = channel_map {
            ozma_audio::validate_channel_map(channel_map)
                .map_err(|error| format!("invalid channel map: {error}"))?;
        }
        let _start = self
            .start_gate
            .lock()
            .map_err(|_| "process relay start lock poisoned".to_owned())?;
        let owners = self
            .routes
            .lock()
            .map_err(|_| "process relay registry lock poisoned".to_owned())?
            .iter()
            .filter_map(|(relay_id, record)| {
                record.status.lock().ok().and_then(|status| {
                    (status.saved_route_id.as_deref() == Some(saved_route_id)
                        && status.status != "stopped"
                        && status.status != "failed")
                        .then(|| (relay_id.clone(), status.origin))
                })
            })
            .collect::<Vec<_>>();
        if owners
            .iter()
            .any(|(_, origin)| *origin == WindowsProcessRelayOrigin::Manual)
        {
            return Err(
                "stop the manually started relay before changing its saved channel map".to_owned(),
            );
        }
        let mut stopped = 0;
        for (relay_id, _) in owners {
            self.stop(&relay_id)?;
            stopped += 1;
        }
        persist()?;
        Ok(stopped)
    }

    pub fn stop(&self, route_id: &str) -> Result<WindowsProcessRelayStatus, String> {
        let (status, group_id) = {
            let routes = self
                .routes
                .lock()
                .map_err(|_| "process relay registry lock poisoned".to_owned())?;
            let record = routes
                .get(route_id)
                .ok_or_else(|| "process relay was not found".to_owned())?;
            let _ = record.stop.send(());
            (Arc::clone(&record.status), record.group_id.clone())
        };
        let group = self
            .groups
            .lock()
            .map_err(|_| "process relay group registry lock poisoned".to_owned())?
            .get(&group_id)
            .cloned();
        if let Some(group) = group {
            let _operation = group
                .operation_gate
                .lock()
                .map_err(|_| "process capture group operation lock poisoned".to_owned())?;
            let no_outputs = {
                let mut group_state = group
                    .group
                    .lock()
                    .map_err(|_| "process capture group lock poisoned".to_owned())?;
                group_state.detach_output(route_id);
                !group_state.has_outputs()
            };
            if no_outputs {
                group.stop_and_join();
                if let Some(error) = group.terminal_error() {
                    if let Ok(mut status) = status.lock() {
                        status.status = "failed".to_owned();
                        status.error = Some(error.clone());
                        status.detail = Some(
                            "Last output stopped; capture group source restoration reported an error."
                                .to_owned(),
                        );
                    }
                }
            }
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

fn supervise_group(
    target_process_id: u32,
    group: Arc<Mutex<ProcessCaptureGroup>>,
    stop: Receiver<()>,
    terminal_error_slot: Arc<Mutex<Option<String>>>,
) {
    let mut terminal_error = None;
    let mut stopped_by_request = false;
    let initialized_at = Instant::now();

    loop {
        if stop.try_recv().is_ok() {
            stopped_by_request = true;
            break;
        }
        let mut group_state = match group.lock() {
            Ok(group_state) => group_state,
            Err(_) => {
                terminal_error = Some("process capture group lock was poisoned".to_owned());
                break;
            }
        };
        if let Some(error) = group_state.take_dispatcher_error() {
            terminal_error = Some(error.clone());
            group_state.fail_all(error);
            break;
        }
        if group_state
            .mute_lease
            .as_ref()
            .is_some_and(WindowsProcessMuteLease::worker_finished)
        {
            let restore_error = group_state
                .mute_lease
                .take()
                .and_then(|lease| lease.restore().err());
            let error = restore_error
                .unwrap_or_else(|| "source mute lease worker stopped unexpectedly".to_owned());
            terminal_error = Some(error.clone());
            group_state.fail_all(error);
            break;
        }

        for endpoint_id in group_state.output_ids() {
            let failure = group_state
                .outputs
                .get_mut(&endpoint_id)
                .and_then(|output| match output.renderer.errors.try_recv() {
                    Ok(error) => Some(format!("render worker failed: {error}")),
                    Err(TryRecvError::Disconnected) if output.renderer.worker_finished() => {
                        Some("render worker stopped unexpectedly".to_owned())
                    }
                    Err(_) if output.renderer.worker_finished() => {
                        Some("render worker stopped unexpectedly".to_owned())
                    }
                    Err(_) => None,
                });
            if let Some(error) = failure {
                group_state.fail_output(&endpoint_id, error);
            }
        }
        group_state.update_output_statuses(initialized_at.elapsed());
        let no_outputs = !group_state.has_outputs();
        drop(group_state);
        if no_outputs {
            stopped_by_request = true;
            break;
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

    // Teardown order matters: stop all outputs before the dispatcher/capture,
    // then restore the one shared source mute lease.
    let mut group_state = match group.lock() {
        Ok(group_state) => group_state,
        Err(_) => {
            terminal_error = Some("process capture group lock was poisoned during stop".to_owned());
            if let Ok(mut terminal) = terminal_error_slot.lock() {
                *terminal = terminal_error;
            }
            return;
        }
    };
    if let Some(error) = terminal_error.as_ref() {
        group_state.fail_all(error.clone());
    }
    let restore_result = group_state.stop();
    if let Some(Err(error)) = restore_result {
        terminal_error = Some(match terminal_error {
            Some(previous) => format!("{previous}; source-session restoration failed: {error}"),
            None => format!("source-session restoration failed: {error}"),
        });
    }
    if let Some(error) = terminal_error {
        if let Ok(mut terminal) = terminal_error_slot.lock() {
            *terminal = Some(error);
        }
    } else if !stopped_by_request {
        if let Ok(mut terminal) = terminal_error_slot.lock() {
            *terminal = Some(format!(
                "capture group supervisor for process {target_process_id} ended unexpectedly"
            ));
        }
    }
}
