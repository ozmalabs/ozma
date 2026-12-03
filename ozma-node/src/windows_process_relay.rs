// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Experimental mute-lease → process-loopback → WASAPI render orchestration.
//!
//! This does not create a durable audio route or guarantee duplicate-free
//! playback. Acquiring the lease before capture reduces the relay startup
//! overlap, but source sessions are still discovered and muted asynchronously,
//! leaving a creation-to-mute window. Whether muting affects process-loopback
//! capture is also unqualified and must be checked on Windows hardware.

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
const MAX_MULTI_SOURCE_RELAY_SOURCES: usize = 16;
const MULTI_SOURCE_QUEUE_FRAMES: usize = 8192;
const MULTI_SOURCE_QUEUE_SEGMENTS: usize = 128;
const MULTI_SOURCE_PREROLL: Duration = Duration::from_millis(40);
const MULTI_SOURCE_STARTUP_TIMEOUT: Duration = Duration::from_secs(5);
const MULTI_SOURCE_QPC_FREQUENCY: u64 = 10_000_000;
const MULTI_SOURCE_DRIFT_WINDOW_QPC: u64 = MULTI_SOURCE_QPC_FREQUENCY;
const MULTI_SOURCE_OUTPUT_QUEUE_CAPACITY: usize = 4;

/// Mute the source before process-loopback capture can start. This closes the
/// relay's own capture-before-mute startup overlap, while leaving the separate
/// process/session creation race handled by the lease's callback and polling.
fn start_muted_process_capture<L, C>(
    acquire_mute: impl FnOnce() -> Result<L, String>,
    start_capture: impl FnOnce() -> Result<C, String>,
    prepare_capture: impl FnOnce(&C) -> Result<(), String>,
    stop_capture: impl FnOnce(C),
    restore_mute: impl FnOnce(L) -> Result<(), String>,
) -> Result<(L, C), String> {
    let mute_lease = acquire_mute()
        .map_err(|error| format!("source-session mute lease startup failed: {error}"))?;
    let capture = match start_capture() {
        Ok(capture) => capture,
        Err(error) => {
            let error = format!("process-loopback capture startup failed: {error}");
            return Err(match restore_mute(mute_lease) {
                Ok(()) => error,
                Err(restore_error) => {
                    format!("{error}; source restore failed: {restore_error}")
                }
            });
        }
    };
    if let Err(error) = prepare_capture(&capture) {
        stop_capture(capture);
        return Err(match restore_mute(mute_lease) {
            Ok(()) => error,
            Err(restore_error) => format!("{error}; source restore failed: {restore_error}"),
        });
    }
    Ok((mute_lease, capture))
}

#[cfg(test)]
mod muted_capture_startup_tests {
    use super::start_muted_process_capture;

    #[test]
    fn acquires_mute_before_capture_and_restores_when_startup_times_out() {
        let events = std::cell::RefCell::new(Vec::new());
        let error = start_muted_process_capture(
            || {
                events.borrow_mut().push("mute");
                Ok::<_, String>(())
            },
            || {
                events.borrow_mut().push("capture");
                Err::<(), _>(
                    "process-loopback startup timed out; cancellation requested".to_owned(),
                )
            },
            |_| Ok(()),
            |_| events.borrow_mut().push("stop capture"),
            |_| {
                events.borrow_mut().push("restore");
                Ok(())
            },
        )
        .unwrap_err();

        assert_eq!(*events.borrow(), vec!["mute", "capture", "restore"]);
        assert!(error.contains(
            "process-loopback capture startup failed: process-loopback startup timed out"
        ));
    }

    #[test]
    fn prepare_failure_stops_capture_then_restores_source() {
        let events = std::cell::RefCell::new(Vec::new());
        let error = start_muted_process_capture(
            || {
                events.borrow_mut().push("mute");
                Ok::<_, String>(())
            },
            || {
                events.borrow_mut().push("capture");
                Ok::<_, String>(())
            },
            |_| {
                events.borrow_mut().push("prepare");
                Err("relay cancelled".to_owned())
            },
            |_| events.borrow_mut().push("stop capture"),
            |_| {
                events.borrow_mut().push("restore");
                Ok(())
            },
        )
        .unwrap_err();

        assert_eq!(
            *events.borrow(),
            vec!["mute", "capture", "prepare", "stop capture", "restore"]
        );
        assert_eq!(error, "relay cancelled");
    }

    #[test]
    fn reports_restore_failure_after_capture_start_failure() {
        let events = std::cell::RefCell::new(Vec::new());
        let error = start_muted_process_capture(
            || {
                events.borrow_mut().push("mute");
                Ok::<_, String>(())
            },
            || {
                events.borrow_mut().push("capture");
                Err::<(), _>("capture unavailable".to_owned())
            },
            |_| Ok(()),
            |_| events.borrow_mut().push("stop capture"),
            |_| Err("mute state could not be restored".to_owned()),
        )
        .unwrap_err();

        assert_eq!(*events.borrow(), vec!["mute", "capture"]);
        assert!(error.contains("source restore failed: mute state could not be restored"));
    }
}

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

fn create_multi_source_mix_bus_processor(
    buses: &[ozma_audio::AudioIntentMixBus],
    target_bus_id: &str,
    source_formats: &[(String, ProcessLoopbackFormat)],
    output_format: &ProcessLoopbackFormat,
) -> Result<ozma_audio::mix_bus::MultiSourceMixBusPcmBlockProcessor, String> {
    if source_formats.is_empty() || source_formats.len() > MAX_MULTI_SOURCE_RELAY_SOURCES {
        return Err(format!(
            "experimental multi-source relay requires 1..={MAX_MULTI_SOURCE_RELAY_SOURCES} sources"
        ));
    }
    let first = &source_formats[0].1;
    for (source_id, format) in source_formats {
        if format.channels != first.channels || format.channel_mask != first.channel_mask {
            return Err(format!(
                "source {source_id} capture format does not share the group's channel count and speaker-position mask"
            ));
        }
        if format.channels > 2
            && format
                .channel_mask
                .is_none_or(|mask| mask == 0 || mask.count_ones() != u32::from(format.channels))
        {
            return Err(format!(
                "source {source_id} does not expose a valid speaker-position mask for {} channels",
                format.channels
            ));
        }
    }
    let to_bus_format = |format: &ProcessLoopbackFormat| match format.sample_encoding {
        Some(ozma_audio::gain::SampleEncoding::Signed16) => {
            Ok(ozma_audio::AudioIntentBusSampleFormat::Pcm16)
        }
        Some(ozma_audio::gain::SampleEncoding::Signed24) => {
            Ok(ozma_audio::AudioIntentBusSampleFormat::Pcm24)
        }
        Some(ozma_audio::gain::SampleEncoding::Signed32) => {
            Ok(ozma_audio::AudioIntentBusSampleFormat::Pcm32)
        }
        Some(ozma_audio::gain::SampleEncoding::Float32) => {
            Ok(ozma_audio::AudioIntentBusSampleFormat::Float32)
        }
        Some(ozma_audio::gain::SampleEncoding::Unsigned8) | None => Err(
            "experimental multi-source relay requires signed 16/24/32-bit or Float32 capture PCM"
                .to_owned(),
        ),
    };
    let target = buses
        .iter()
        .find(|bus| bus.id == target_bus_id)
        .ok_or_else(|| "target mix bus is absent from the saved graph".to_owned())?;
    if target.output_format.sample_rate_hz != output_format.sample_rate_hz
        || target.output_format.channels != output_format.channels as u8
        || Some(target.output_format.sample_format) != to_bus_format(output_format).ok()
    {
        return Err(
            "saved mix-bus output must match the first source group's sample rate, channel count, and PCM encoding; other source rates convert to the bus only within the bounded 1:2..2:1 ratio"
                .to_owned(),
        );
    }
    let source_formats = source_formats
        .iter()
        .map(|(source_id, format)| {
            Ok(ozma_audio::mix_bus::MultiSourcePcmFormat {
                source_id: source_id.clone(),
                sample_rate_hz: format.sample_rate_hz,
                channels: format.channels as u8,
                sample_format: to_bus_format(format)?,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    ozma_audio::mix_bus::MultiSourceMixBusPcmBlockProcessor::new(
        buses,
        target_bus_id,
        &source_formats,
        10_000_000,
        ozma_audio::mix_bus::MAX_MIX_BLOCK_FRAMES,
        MULTI_SOURCE_QUEUE_FRAMES,
        MULTI_SOURCE_QUEUE_SEGMENTS,
    )
}

fn restore_multi_source_start(
    mut captures: Vec<WindowsProcessLoopbackCapture>,
    mut leases: Vec<WindowsProcessMuteLease>,
) -> Vec<String> {
    while let Some(capture) = captures.pop() {
        capture.stop();
    }
    let mut errors = Vec::new();
    while let Some(lease) = leases.pop() {
        if let Err(error) = lease.restore() {
            errors.push(error);
        }
    }
    errors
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
    /// Per-source state for a multi-application saved mix-bus relay.
    #[serde(default)]
    pub sources: Vec<WindowsProcessRelaySourceStatus>,
    pub detail: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct WindowsProcessRelaySourceStatus {
    pub source_plumb_id: String,
    pub application_id: String,
    pub process_id: u32,
    pub sample_rate_hz: u32,
    pub channels: u16,
    pub channel_mask: Option<u32>,
    pub capture_packets: u64,
    pub capture_frames: u64,
    pub capture_dropped_frames: u64,
    /// Latest measured capture-clock error relative to nominal sample rate.
    /// Positive values mean the source produces frames faster than nominal.
    pub estimated_clock_drift_ppm: Option<i32>,
    /// Estimator discontinuities/out-of-range readings reset to zero correction.
    pub drift_estimator_resets: u64,
    pub underrun_frames: u64,
    pub late_frames: u64,
    pub mute_sessions_initial: u64,
    pub mute_sessions_tracked: u64,
    pub error: Option<String>,
}

/// Verified saved-application process selected by the controller from a fresh
/// complete Windows graph snapshot.
#[derive(Clone, Debug)]
pub struct VerifiedProcessLoopbackSource {
    pub source_plumb_id: String,
    pub application_id: String,
    pub process_id: u32,
}

#[derive(Clone, Debug)]
pub struct VerifiedMultiSourceRelayOutput {
    pub saved_route_id: String,
    pub endpoint_id: String,
    pub gain_millidb: i32,
    pub muted: bool,
    pub channel_map: Option<Vec<u8>>,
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

struct MultiSourceRelayOutput {
    saved_route_id: String,
    status: Arc<Mutex<WindowsProcessRelayStatus>>,
    renderer: Option<WindowsWasapiRenderConsumer>,
    gain_control: RenderGainControl,
}

struct MultiSourceFanoutOutput {
    sender: mpsc::SyncSender<Result<ProcessLoopbackChunk, String>>,
    buffers: Receiver<Vec<u8>>,
    return_buffer: mpsc::SyncSender<Vec<u8>>,
}

#[derive(Default)]
struct MultiSourceOutputRegistry<T> {
    outputs: HashMap<String, T>,
}

impl<T> MultiSourceOutputRegistry<T> {
    fn insert(&mut self, route_id: String, output: T) -> Option<T> {
        self.outputs.insert(route_id, output)
    }

    fn get(&self, route_id: &str) -> Option<&T> {
        self.outputs.get(route_id)
    }
    fn get_mut(&mut self, route_id: &str) -> Option<&mut T> {
        self.outputs.get_mut(route_id)
    }
    fn values(&self) -> impl Iterator<Item = &T> {
        self.outputs.values()
    }
    fn values_mut(&mut self) -> impl Iterator<Item = &mut T> {
        self.outputs.values_mut()
    }
    fn route_ids(&self) -> Vec<String> {
        self.outputs.keys().cloned().collect()
    }

    fn detach(&mut self, route_id: &str) -> (Option<T>, bool) {
        let removed = self.outputs.remove(route_id);
        (removed, self.outputs.is_empty())
    }
}

fn cleanup_shared_group_if_last(
    final_output: bool,
    cleanup: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    if final_output {
        cleanup()
    } else {
        Ok(())
    }
}

fn active_multi_source_group_for_bus<'a>(
    active_groups: impl IntoIterator<Item = (&'a str, &'a str, bool)>,
    target_bus_id: &str,
) -> Option<String> {
    active_groups
        .into_iter()
        .find_map(|(group_id, bus_id, active)| {
            (active && bus_id == target_bus_id).then(|| group_id.to_owned())
        })
}

#[cfg(test)]
mod multi_source_output_registry_tests {
    use super::{
        active_multi_source_group_for_bus, cleanup_shared_group_if_last,
        update_multi_source_drift_estimate, MultiSourceOutputRegistry,
    };

    #[test]
    fn drift_estimator_falls_back_to_zero_and_reports_discontinuities() {
        let mut estimator =
            ozma_audio::multi_source_sync::QpcDriftEstimator::new(1_000, 1_000_000, 900_000)
                .unwrap();
        let mut estimate = None;
        assert_eq!(
            update_multi_source_drift_estimate(&mut estimator, &mut estimate, 0, 1_000),
            (0, false)
        );
        assert_eq!(
            update_multi_source_drift_estimate(&mut estimator, &mut estimate, 999_000, 1_000),
            (1_001, false)
        );
        assert_eq!(estimate, Some(1_001));

        assert_eq!(
            update_multi_source_drift_estimate(&mut estimator, &mut estimate, 500_000, 1_000),
            (0, true)
        );
        assert_eq!(estimate, None);

        let mut partial_window =
            ozma_audio::multi_source_sync::QpcDriftEstimator::new(1_000, 1_000_000, 100_000)
                .unwrap();
        let mut estimate = None;
        assert_eq!(
            update_multi_source_drift_estimate(&mut partial_window, &mut estimate, 0, 100),
            (0, false)
        );
        assert_eq!(
            update_multi_source_drift_estimate(&mut partial_window, &mut estimate, 50_000, 100),
            (0, false)
        );
        // A gap beyond four measurement windows resets even before the first
        // valid estimate; reset telemetry must still record that event.
        assert_eq!(
            update_multi_source_drift_estimate(&mut partial_window, &mut estimate, 500_001, 100),
            (0, true)
        );
    }

    #[test]
    fn detaching_one_route_keeps_shared_group_until_final_route() {
        let mut outputs = MultiSourceOutputRegistry::default();
        outputs.insert("route-a".to_owned(), 1_u8);
        outputs.insert("route-b".to_owned(), 2_u8);

        let (detached, final_output) = outputs.detach("route-a");
        assert_eq!(detached, Some(1));
        assert!(!final_output);
        assert_eq!(outputs.get("route-b"), Some(&2));

        let (detached, final_output) = outputs.detach("route-b");
        assert_eq!(detached, Some(2));
        assert!(final_output);
        assert!(outputs.route_ids().is_empty());
    }

    #[test]
    fn detaching_unknown_route_does_not_report_final_owner() {
        let mut outputs = MultiSourceOutputRegistry::default();
        outputs.insert("route-a".to_owned(), 1_u8);
        let (detached, final_output) = outputs.detach("unknown");
        assert_eq!(detached, None);
        assert!(!final_output);
        assert_eq!(outputs.get("route-a"), Some(&1));
    }

    #[test]
    fn shared_cleanup_and_lease_restore_run_only_for_final_detach() {
        let mut outputs = MultiSourceOutputRegistry::default();
        outputs.insert("route-a".to_owned(), 1_u8);
        outputs.insert("route-b".to_owned(), 2_u8);
        let restored = std::cell::Cell::new(0);

        let (_, last) = outputs.detach("route-a");
        cleanup_shared_group_if_last(last, || {
            restored.set(restored.get() + 1);
            Ok(())
        })
        .unwrap();
        assert_eq!(restored.get(), 0);
        assert_eq!(outputs.get("route-b"), Some(&2));

        let (_, last) = outputs.detach("route-b");
        cleanup_shared_group_if_last(last, || {
            restored.set(restored.get() + 1);
            Ok(())
        })
        .unwrap();
        assert_eq!(restored.get(), 1);
        assert!(outputs.route_ids().is_empty());
    }

    #[test]
    fn active_saved_bus_group_is_detected_before_starting_another_group() {
        let groups = [("group-a", "bus-a", true), ("group-b", "bus-b", false)];
        assert_eq!(
            active_multi_source_group_for_bus(groups, "bus-a").as_deref(),
            Some("group-a")
        );
        assert_eq!(active_multi_source_group_for_bus(groups, "bus-b"), None);
    }
}

#[cfg(test)]
mod saved_route_destination_tests {
    use super::{
        RelayRecord, WindowsProcessRelayManager, WindowsProcessRelayOrigin,
        WindowsProcessRelayStatus,
    };
    use std::sync::mpsc::{self, TryRecvError};
    use std::sync::{Arc, Mutex};

    #[test]
    fn destination_change_rejects_manual_relay_without_stop_or_persist() {
        let manager = WindowsProcessRelayManager::default();
        let (stop_tx, stop_rx) = mpsc::channel();
        let status = Arc::new(Mutex::new(WindowsProcessRelayStatus {
            route_id: "relay-1".to_owned(),
            capture_group_id: "group-1".to_owned(),
            verified_application_id: Some("exe:C:\\app.exe".to_owned()),
            saved_route_id: Some("saved-route-1".to_owned()),
            saved_mix_bus_id: None,
            saved_mix_bus_fingerprint: None,
            origin: WindowsProcessRelayOrigin::Manual,
            gain_millidb: 0,
            muted: false,
            channel_map: None,
            target_process_id: 100,
            endpoint_id: "endpoint-1".to_owned(),
            experimental: true,
            applies_routes: false,
            duplicate_prevention_guaranteed: false,
            status: "experimental_rendering_unverified".to_owned(),
            input_packets_received: 1,
            input_frames_received: 128,
            silent_packets_received: 0,
            latest_capture_qpc_position_100ns: None,
            last_capture_to_submit_us: None,
            source_sessions_initial: 1,
            source_sessions_tracked: 1,
            rendered_frames: 128,
            queued_output_frames: None,
            estimated_output_queue_ms: None,
            relay_pcm_peak_dbfs: None,
            dropped_frames: 0,
            fanout_dropped_frames: 0,
            source_session_poll_interval_ms: 500,
            sources: Vec::new(),
            detail: None,
            error: None,
        }));
        manager.routes.lock().unwrap().insert(
            "relay-1".to_owned(),
            RelayRecord {
                status: Arc::clone(&status),
                group_id: "group-1".to_owned(),
                stop: stop_tx,
            },
        );
        let persisted = std::cell::Cell::new(false);

        let error = manager
            .update_saved_route_destination_with_persist("saved-route-1", || {
                persisted.set(true);
                Ok(())
            })
            .unwrap_err();

        assert!(error.contains("manually started relay"));
        assert!(!persisted.get());
        assert_eq!(
            status.lock().unwrap().status,
            "experimental_rendering_unverified"
        );
        assert!(matches!(stop_rx.try_recv(), Err(TryRecvError::Empty)));
    }

    #[test]
    fn channel_map_change_rejects_manual_relay_without_stop_or_persist() {
        let manager = WindowsProcessRelayManager::default();
        let (stop_tx, stop_rx) = mpsc::channel();
        let status = Arc::new(Mutex::new(WindowsProcessRelayStatus {
            route_id: "relay-1".to_owned(),
            capture_group_id: "group-1".to_owned(),
            verified_application_id: Some("exe:C:\\app.exe".to_owned()),
            saved_route_id: Some("saved-route-1".to_owned()),
            saved_mix_bus_id: None,
            saved_mix_bus_fingerprint: None,
            origin: WindowsProcessRelayOrigin::Manual,
            gain_millidb: 0,
            muted: false,
            channel_map: None,
            target_process_id: 100,
            endpoint_id: "endpoint-1".to_owned(),
            experimental: true,
            applies_routes: false,
            duplicate_prevention_guaranteed: false,
            status: "experimental_rendering_unverified".to_owned(),
            input_packets_received: 1,
            input_frames_received: 128,
            silent_packets_received: 0,
            latest_capture_qpc_position_100ns: None,
            last_capture_to_submit_us: None,
            source_sessions_initial: 1,
            source_sessions_tracked: 1,
            rendered_frames: 128,
            queued_output_frames: None,
            estimated_output_queue_ms: None,
            relay_pcm_peak_dbfs: None,
            dropped_frames: 0,
            fanout_dropped_frames: 0,
            source_session_poll_interval_ms: 500,
            sources: Vec::new(),
            detail: None,
            error: None,
        }));
        manager.routes.lock().unwrap().insert(
            "relay-1".to_owned(),
            RelayRecord {
                status: Arc::clone(&status),
                group_id: "group-1".to_owned(),
                stop: stop_tx,
            },
        );
        let persisted = std::cell::Cell::new(false);

        let error = manager
            .update_saved_route_channel_map_with_persist("saved-route-1", Some(&[1, 0]), || {
                persisted.set(true);
                Ok(())
            })
            .unwrap_err();

        assert!(error.contains("manually started relay"));
        assert!(!persisted.get());
        assert_eq!(
            status.lock().unwrap().status,
            "experimental_rendering_unverified"
        );
        assert!(matches!(stop_rx.try_recv(), Err(TryRecvError::Empty)));
    }
}

struct MultiSourceGroupSupervisor {
    group_id: String,
    outputs: Mutex<MultiSourceOutputRegistry<MultiSourceRelayOutput>>,
    coordinator_status: Arc<Mutex<WindowsProcessRelayStatus>>,
    stop: Sender<()>,
    worker: Mutex<Option<JoinHandle<()>>>,
    captures: Mutex<Option<Vec<WindowsProcessLoopbackCapture>>>,
    mute_leases: Mutex<Option<Vec<WindowsProcessMuteLease>>>,
    operation_gate: Mutex<()>,
}

impl MultiSourceGroupSupervisor {
    fn new(
        group_id: String,
        outputs: Vec<(
            String,
            String,
            Arc<Mutex<WindowsProcessRelayStatus>>,
            WindowsWasapiRenderConsumer,
            RenderGainControl,
        )>,
        coordinator_status: Arc<Mutex<WindowsProcessRelayStatus>>,
        worker: JoinHandle<()>,
        captures: Vec<WindowsProcessLoopbackCapture>,
        mute_leases: Vec<WindowsProcessMuteLease>,
        stop: Sender<()>,
    ) -> Arc<Self> {
        let outputs = outputs
            .into_iter()
            .map(
                |(route_id, saved_route_id, status, renderer, gain_control)| {
                    (
                        route_id,
                        MultiSourceRelayOutput {
                            saved_route_id,
                            status,
                            renderer: Some(renderer),
                            gain_control,
                        },
                    )
                },
            )
            .collect();
        Arc::new(Self {
            group_id,
            outputs: Mutex::new(MultiSourceOutputRegistry { outputs }),
            coordinator_status,
            stop,
            worker: Mutex::new(Some(worker)),
            captures: Mutex::new(Some(captures)),
            mute_leases: Mutex::new(Some(mute_leases)),
            operation_gate: Mutex::new(()),
        })
    }

    fn status_for(&self, route_id: &str) -> Option<Arc<Mutex<WindowsProcessRelayStatus>>> {
        self.outputs
            .lock()
            .ok()?
            .get(route_id)
            .map(|output| Arc::clone(&output.status))
    }

    fn route_ids(&self) -> Vec<String> {
        self.outputs
            .lock()
            .map(|outputs| outputs.route_ids())
            .unwrap_or_default()
    }

    fn detach_output(
        &self,
        route_id: &str,
    ) -> Result<(Arc<Mutex<WindowsProcessRelayStatus>>, bool), String> {
        let mut outputs = self
            .outputs
            .lock()
            .map_err(|_| "multi-source output lock poisoned".to_owned())?;
        let (output, final_output) = outputs.detach(route_id);
        let mut output =
            output.ok_or_else(|| "multi-source relay output was not found".to_owned())?;
        if let Some(renderer) = output.renderer.take() {
            renderer.stop();
        }
        if let Ok(mut status) = output.status.lock() {
            status.status = "stopped".to_owned();
            status.detail = Some(
                "This output was detached; shared source capture continues for the remaining outputs."
                    .to_owned(),
            );
        }
        Ok((output.status, final_output))
    }

    fn update_controls(
        &self,
        route_id: &str,
        saved_route_id: &str,
        gain: i32,
        muted: bool,
    ) -> Result<(), String> {
        let mut outputs = self
            .outputs
            .lock()
            .map_err(|_| "multi-source output lock poisoned".to_owned())?;
        let output = outputs
            .get_mut(route_id)
            .ok_or_else(|| "multi-source relay route owner does not match".to_owned())?;
        let current = output
            .status
            .lock()
            .map_err(|_| "relay status lock poisoned".to_owned())?;
        if output.saved_route_id != saved_route_id
            || current.status == "stopped"
            || current.status == "failed"
        {
            return Err("saved route does not own an active multi-source relay".to_owned());
        }
        drop(current);
        output.gain_control.update(gain, muted)?;
        if let Ok(mut status) = output.status.lock() {
            status.gain_millidb = gain;
            status.muted = muted;
        }
        Ok(())
    }

    fn refresh_status(&self) {
        let mut failed_error = None;
        if let Ok(mut outputs) = self.outputs.lock() {
            for output in outputs.values_mut() {
                if let Some(renderer) = output.renderer.as_mut() {
                    if let Ok(error) = renderer.errors.try_recv() {
                        failed_error = Some(error);
                    }
                    if let Ok(mut status) = output.status.lock() {
                        status.input_packets_received = renderer.input_packets_received();
                        status.input_frames_received = renderer.input_frames_received();
                        status.silent_packets_received = renderer.silent_packets_received();
                        status.latest_capture_qpc_position_100ns =
                            renderer.latest_capture_qpc_position_100ns();
                        status.last_capture_to_submit_us = renderer.last_capture_to_submit_us();
                        status.queued_output_frames = renderer.queued_output_frames();
                        status.estimated_output_queue_ms = renderer.estimated_output_queue_ms();
                        status.relay_pcm_peak_dbfs = renderer.relay_pcm_peak_dbfs();
                        status.rendered_frames = renderer.rendered_frames();
                        status.dropped_frames = renderer.dropped_frames();
                    }
                }
            }
        }
        if let Ok(leases) = self.mute_leases.lock() {
            if let Some(leases) = leases.as_ref() {
                if let Ok(outputs) = self.outputs.lock() {
                    for output in outputs.values() {
                        if let Ok(mut status) = output.status.lock() {
                            for (source, lease) in status.sources.iter_mut().zip(leases) {
                                source.mute_sessions_tracked = lease.tracked_session_count() as u64;
                            }
                            status.source_sessions_tracked = status
                                .sources
                                .iter()
                                .map(|source| source.mute_sessions_tracked)
                                .sum();
                        }
                    }
                }
            }
        }
        if let Ok(shared) = self.coordinator_status.lock().map(|status| status.clone()) {
            if let Ok(outputs) = self.outputs.lock() {
                for output in outputs.values() {
                    if let Ok(mut status) = output.status.lock() {
                        status.sources.clone_from(&shared.sources);
                        status.source_sessions_initial = shared.source_sessions_initial;
                        status.source_sessions_tracked = shared.source_sessions_tracked;
                        status.input_packets_received = shared.input_packets_received;
                        status.input_frames_received = shared.input_frames_received;
                        status.silent_packets_received = shared.silent_packets_received;
                        status.latest_capture_qpc_position_100ns =
                            shared.latest_capture_qpc_position_100ns;
                    }
                }
            }
        }
        let renderer_failed = failed_error.is_some();
        if let Some(error) = failed_error {
            if let Ok(outputs) = self.outputs.lock() {
                for output in outputs.values() {
                    if let Ok(mut status) = output.status.lock() {
                        status.status = "failed".to_owned();
                        status.error = Some(error.clone());
                        status.detail =
                            Some("The shared multi-source WASAPI renderer stopped.".to_owned());
                    }
                }
            }
        }
        let worker_finished = self
            .worker
            .lock()
            .ok()
            .and_then(|worker| worker.as_ref().map(JoinHandle::is_finished))
            .unwrap_or(false);
        let statuses = self
            .outputs
            .lock()
            .map(|outputs| {
                outputs
                    .values()
                    .map(|output| Arc::clone(&output.status))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let needs_cleanup = statuses
            .iter()
            .any(|status| status.lock().is_ok_and(|status| status.status != "stopped"));
        if needs_cleanup && (worker_finished || renderer_failed) {
            for status in &statuses {
                if let Ok(mut status) = status.lock() {
                    if status.status != "failed" {
                        status.status = "failed".to_owned();
                        status.error = Some(if renderer_failed {
                            "one multi-source output renderer failed".to_owned()
                        } else {
                            "multi-source coordinator exited unexpectedly".to_owned()
                        });
                    }
                    status.detail = Some(if renderer_failed {
                        "An output renderer failed; all outputs are stopping and shared source mute leases are being restored.".to_owned()
                    } else {
                        "The coordinator exited; captures and mute leases are being torn down."
                            .to_owned()
                    });
                }
            }
            if let Err(error) = self.stop_and_join() {
                for status in &statuses {
                    if let Ok(mut status) = status.lock() {
                        status.error = Some(match status.error.take() {
                            Some(previous) => format!("{previous}; cleanup failed: {error}"),
                            None => format!("multi-source cleanup failed: {error}"),
                        });
                        status.status = "failed".to_owned();
                    }
                }
            }
        }
    }

    fn stop_and_join(&self) -> Result<(), String> {
        let _ = self.stop.send(());
        if let Ok(mut worker) = self.worker.lock() {
            if let Some(worker) = worker.take() {
                worker
                    .join()
                    .map_err(|_| "multi-source coordinator panicked".to_owned())?;
            }
        }
        if let Ok(mut outputs) = self.outputs.lock() {
            for output in outputs.values_mut() {
                if let Some(renderer) = output.renderer.take() {
                    renderer.stop();
                }
            }
        }
        if let Ok(mut captures) = self.captures.lock() {
            if let Some(mut captures) = captures.take() {
                while let Some(capture) = captures.pop() {
                    capture.stop();
                }
            }
        }
        let mut restore_errors = Vec::new();
        if let Ok(mut leases) = self.mute_leases.lock() {
            if let Some(mut leases) = leases.take() {
                while let Some(lease) = leases.pop() {
                    if let Err(error) = lease.restore() {
                        restore_errors.push(error);
                    }
                }
            }
        }
        let statuses = self
            .outputs
            .lock()
            .map(|outputs| {
                outputs
                    .values()
                    .map(|output| Arc::clone(&output.status))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for status in statuses {
            if let Ok(mut status) = status.lock() {
                status.source_sessions_tracked = 0;
                for source in &mut status.sources {
                    source.mute_sessions_tracked = 0;
                }
                if !restore_errors.is_empty() {
                    let error = restore_errors.join("; ");
                    status.status = "failed".to_owned();
                    status.error = Some(format!("multi-source mute restore failed: {error}"));
                    status.detail = Some("The relay stopped, but at least one original source mute state could not be restored.".to_owned());
                } else if status.status != "failed" {
                    status.status = "stopped".to_owned();
                    status.detail = Some("Multi-source relay stopped; original source mute states were restored in reverse acquisition order.".to_owned());
                }
            }
        }
        if !restore_errors.is_empty() {
            return Err(restore_errors.join("; "));
        }
        Ok(())
    }
}

impl Drop for MultiSourceGroupSupervisor {
    fn drop(&mut self) {
        let _ = self.stop_and_join();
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
    multi_source_groups: Mutex<HashMap<String, Arc<MultiSourceGroupSupervisor>>>,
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

    /// Start a manually requested multi-application saved mix-bus route.
    /// Every root is verified by its stable executable identity. Process-tree
    /// mute leases are acquired transactionally and overlapping trees fail
    /// closed before a renderer is started.
    #[allow(clippy::too_many_arguments)]
    pub fn start_verified_multi_source_mix_bus(
        &self,
        sources: Vec<VerifiedProcessLoopbackSource>,
        endpoint_id: String,
        saved_route_id: String,
        buses: Vec<ozma_audio::AudioIntentMixBus>,
        target_bus_id: String,
        gain_millidb: i32,
        muted: bool,
        channel_map: Option<Vec<u8>>,
    ) -> Result<WindowsProcessRelayStatus, String> {
        self.start_verified_multi_source_mix_bus_outputs(
            sources,
            vec![VerifiedMultiSourceRelayOutput {
                saved_route_id,
                endpoint_id,
                gain_millidb,
                muted,
                channel_map,
            }],
            buses,
            target_bus_id,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start_verified_multi_source_mix_bus_outputs(
        &self,
        sources: Vec<VerifiedProcessLoopbackSource>,
        outputs: Vec<VerifiedMultiSourceRelayOutput>,
        buses: Vec<ozma_audio::AudioIntentMixBus>,
        target_bus_id: String,
    ) -> Result<WindowsProcessRelayStatus, String> {
        if outputs.is_empty() || outputs.len() > MAX_FANOUT_OUTPUTS {
            return Err(format!(
                "multi-source bus supports 1..={MAX_FANOUT_OUTPUTS} outputs"
            ));
        }
        let mut route_ids = std::collections::HashSet::new();
        let mut endpoint_ids = std::collections::HashSet::new();
        for output in &outputs {
            if output.saved_route_id.trim().is_empty()
                || output.saved_route_id.len() > 128
                || output.saved_route_id.chars().any(char::is_control)
                || !route_ids.insert(output.saved_route_id.as_str())
                || output.endpoint_id.trim().is_empty()
                || output.endpoint_id.len() > 4096
                || output.endpoint_id.chars().any(char::is_control)
                || !endpoint_ids.insert(output.endpoint_id.as_str())
            {
                return Err("each output requires a unique saved route and endpoint ID".to_owned());
            }
            if !(-60_000..=12_000).contains(&output.gain_millidb) {
                return Err("gain must be between -60000 and 12000 millidecibels".to_owned());
            }
            if let Some(channel_map) = &output.channel_map {
                ozma_audio::validate_channel_map(channel_map)
                    .map_err(|error| format!("invalid channel map: {error}"))?;
            }
        }
        let primary_output = outputs[0].clone();
        let endpoint_id = primary_output.endpoint_id.clone();
        let saved_route_id = primary_output.saved_route_id.clone();
        let gain_millidb = primary_output.gain_millidb;
        let muted = primary_output.muted;
        let channel_map = primary_output.channel_map.clone();
        if sources.len() < 2 || sources.len() > MAX_MULTI_SOURCE_RELAY_SOURCES {
            return Err(format!(
                "experimental multi-source bus relay requires 2..={MAX_MULTI_SOURCE_RELAY_SOURCES} application sources"
            ));
        }
        if !(-60_000..=12_000).contains(&gain_millidb) {
            return Err("gain must be between -60000 and 12000 millidecibels".to_owned());
        }
        if saved_route_id.trim().is_empty()
            || saved_route_id.len() > 128
            || saved_route_id.chars().any(char::is_control)
        {
            return Err("saved_route_id is invalid".to_owned());
        }
        if endpoint_id.trim().is_empty()
            || endpoint_id.len() > 4096
            || endpoint_id.chars().any(char::is_control)
        {
            return Err("endpoint_id is invalid".to_owned());
        }
        if let Some(channel_map) = &channel_map {
            ozma_audio::validate_channel_map(channel_map)
                .map_err(|error| format!("invalid channel map: {error}"))?;
        }
        let ids = sources
            .iter()
            .map(|source| source.source_plumb_id.clone())
            .collect::<Vec<_>>();
        let workspace =
            ozma_audio::MixGraphWorkspace::new(&buses, ozma_audio::mix_bus::MAX_MIX_BLOCK_FRAMES)?;
        if workspace.source_ids() != ids {
            return Err(
                "verified application Plumbs do not exactly match the saved mix-bus graph's external source IDs and order"
                    .to_owned(),
            );
        }
        let mut source_ids = std::collections::HashSet::new();
        let mut applications = std::collections::HashSet::new();
        let mut pids = std::collections::HashSet::new();
        for source in &sources {
            if source.source_plumb_id.trim().is_empty()
                || source.process_id == 0
                || !source_ids.insert(source.source_plumb_id.as_str())
                || !applications.insert(source.application_id.as_str())
                || !pids.insert(source.process_id)
                || !source
                    .application_id
                    .strip_prefix("exe:")
                    .is_some_and(|path| !path.trim().is_empty())
            {
                return Err(
                    "each source requires a unique stable Plumb, executable identity, and active PID"
                        .to_owned(),
                );
            }
        }

        let _start = self
            .start_gate
            .lock()
            .map_err(|_| "process relay start lock poisoned".to_owned())?;
        let mut routes = self
            .routes
            .lock()
            .map_err(|_| "process relay registry lock poisoned".to_owned())?;
        routes.retain(|_, record| {
            record
                .status
                .lock()
                .is_ok_and(|status| status.status != "stopped" && status.status != "failed")
        });
        let active_bus_groups = self
            .multi_source_groups
            .lock()
            .map_err(|_| "multi-source relay group registry lock poisoned".to_owned())?
            .values()
            .flat_map(|group| {
                group
                    .route_ids()
                    .into_iter()
                    .filter_map(|route_id| {
                        group.status_for(&route_id).and_then(|status| {
                            status.lock().ok().map(|status| {
                                (
                                    group.group_id.clone(),
                                    status.saved_mix_bus_id.clone().unwrap_or_default(),
                                    status.status != "stopped" && status.status != "failed",
                                )
                            })
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        if let Some(group_id) = active_multi_source_group_for_bus(
            active_bus_groups
                .iter()
                .map(|(group, bus, active)| (group.as_str(), bus.as_str(), *active)),
            &target_bus_id,
        ) {
            return Err(format!("saved multi-source bus `{target_bus_id}` is already active in relay group `{group_id}`; stop that group before starting it again"));
        }
        if routes.len().saturating_add(outputs.len()) > MAX_RETAINED_RELAYS
            || routes.len().saturating_add(outputs.len()) > MAX_ACTIVE_OUTPUT_OWNERS
        {
            return Err("process relay owner registry is full".to_owned());
        }
        let active_groups = self
            .groups
            .lock()
            .map_err(|_| "process relay group registry lock poisoned".to_owned())?
            .values()
            .filter(|group| {
                group
                    .worker
                    .lock()
                    .is_ok_and(|worker| worker.as_ref().is_some_and(|w| !w.is_finished()))
            })
            .count()
            + self
                .multi_source_groups
                .lock()
                .map_err(|_| "multi-source relay group registry lock poisoned".to_owned())?
                .values()
                .filter(|group| {
                    group
                        .worker
                        .lock()
                        .is_ok_and(|worker| worker.as_ref().is_some_and(|w| !w.is_finished()))
                })
                .count();
        if active_groups >= MAX_ACTIVE_RELAYS {
            return Err(format!(
                "active process capture group limit reached ({MAX_ACTIVE_RELAYS})"
            ));
        }
        let route_id = format!(
            "windows-process-relay-{}",
            self.next_id.fetch_add(1, Ordering::Relaxed) + 1
        );
        let group_id = format!(
            "windows-multi-source-group-{}",
            self.next_group_id.fetch_add(1, Ordering::Relaxed) + 1
        );
        let fingerprint = {
            use sha2::Digest as _;
            let bytes = serde_json::to_vec(&buses)
                .map_err(|error| format!("could not fingerprint saved mix-bus graph: {error}"))?;
            format!("{:x}", sha2::Sha256::digest(bytes))
        };
        let representative = &sources[0];
        let status = Arc::new(Mutex::new(WindowsProcessRelayStatus {
            route_id: route_id.clone(),
            capture_group_id: group_id.clone(),
            verified_application_id: None,
            saved_route_id: Some(saved_route_id.clone()),
            saved_mix_bus_id: Some(target_bus_id.clone()),
            saved_mix_bus_fingerprint: Some(fingerprint),
            origin: WindowsProcessRelayOrigin::Manual,
            gain_millidb,
            muted,
            channel_map: channel_map.clone(),
            target_process_id: representative.process_id,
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
            sources: sources
                .iter()
                .map(|source| WindowsProcessRelaySourceStatus {
                    source_plumb_id: source.source_plumb_id.clone(),
                    application_id: source.application_id.clone(),
                    process_id: source.process_id,
                    sample_rate_hz: 0,
                    channels: 0,
                    channel_mask: None,
                    capture_packets: 0,
                    capture_frames: 0,
                    capture_dropped_frames: 0,
                    estimated_clock_drift_ppm: None,
                    drift_estimator_resets: 0,
                    underrun_frames: 0,
                    late_frames: 0,
                    mute_sessions_initial: 0,
                    mute_sessions_tracked: 0,
                    error: None,
                })
                .collect(),
            detail: Some(format!(
                "Starting {} verified process-loopback sources for saved mix bus `{target_bus_id}`. A fixed 40 ms preroll precedes 10 ms windows; source muting is reversible and no-duplicate behavior is not guaranteed.",
                sources.len()
            )),
            error: None,
        }));
        drop(routes);

        let mut captures = Vec::with_capacity(sources.len());
        let mut formats = Vec::with_capacity(sources.len());
        for source in &sources {
            match WindowsProcessLoopbackCapture::start_verified(
                source.process_id,
                source.application_id.clone(),
            ) {
                Ok(capture) => {
                    formats.push(capture.format.clone());
                    captures.push(capture);
                }
                Err(error) => {
                    let _ = restore_multi_source_start(captures, Vec::new());
                    return Err(format!(
                        "source {} process-loopback startup failed: {error}",
                        source.source_plumb_id
                    ));
                }
            }
        }
        if let Err(error) = create_multi_source_mix_bus_processor(
            &buses,
            &target_bus_id,
            &sources
                .iter()
                .zip(&formats)
                .map(|(source, format)| (source.source_plumb_id.clone(), format.clone()))
                .collect::<Vec<_>>(),
            &formats[0],
        ) {
            let _ = restore_multi_source_start(captures, Vec::new());
            return Err(error);
        }
        let mut leases = Vec::with_capacity(sources.len());
        for (source_index, source) in sources.iter().enumerate() {
            let lease = match WindowsProcessMuteLease::acquire_verified(
                source.process_id,
                source.application_id.clone(),
            ) {
                Ok(lease) => lease,
                Err(error) => {
                    let restore_errors = restore_multi_source_start(captures, leases);
                    return Err(if restore_errors.is_empty() {
                        format!(
                            "source {} mute lease startup failed: {error}",
                            source.source_plumb_id
                        )
                    } else {
                        format!(
                            "source {} mute lease startup failed: {error}; rollback restore errors: {}",
                            source.source_plumb_id,
                            restore_errors.join("; ")
                        )
                    });
                }
            };
            if leases.iter().any(|existing: &WindowsProcessMuteLease| {
                process_trees_overlap(&existing.info.process_ids, &lease.info.process_ids)
            }) {
                let mut restore_errors = Vec::new();
                if let Err(error) = lease.restore() {
                    restore_errors.push(format!("new overlapping lease: {error}"));
                }
                restore_errors.extend(restore_multi_source_start(captures, leases));
                return Err(if restore_errors.is_empty() {
                    format!(
                        "source {} process tree overlaps another source's verified mute tree; multi-source relay failed closed",
                        source.source_plumb_id
                    )
                } else {
                    format!(
                        "source {} process tree overlaps another source; rollback restore errors: {}",
                        source.source_plumb_id,
                        restore_errors.join("; ")
                    )
                });
            }
            if let Ok(mut status) = status.lock() {
                let initial = lease.info.initial_session_count as u64;
                let tracked = lease.tracked_session_count() as u64;
                {
                    let source_status = &mut status.sources[source_index];
                    source_status.sample_rate_hz = formats[source_index].sample_rate_hz;
                    source_status.channels = formats[source_index].channels;
                    source_status.channel_mask = formats[source_index].channel_mask;
                    source_status.mute_sessions_initial = initial;
                    source_status.mute_sessions_tracked = tracked;
                }
                status.source_sessions_initial =
                    status.source_sessions_initial.saturating_add(initial);
                status.source_sessions_tracked =
                    status.source_sessions_tracked.saturating_add(tracked);
            }
            leases.push(lease);
        }

        let mut receivers = Vec::with_capacity(captures.len());
        for (source_index, capture) in captures.iter_mut().enumerate() {
            match capture.take_chunks() {
                Ok(receiver) => receivers.push(receiver),
                Err(error) => {
                    let restore_errors = restore_multi_source_start(captures, leases);
                    return Err(if restore_errors.is_empty() {
                        format!(
                            "source {} capture queue setup failed: {error}",
                            sources[source_index].source_plumb_id
                        )
                    } else {
                        format!(
                            "source {} capture queue setup failed: {error}; rollback restore errors: {}",
                            sources[source_index].source_plumb_id,
                            restore_errors.join("; ")
                        )
                    });
                }
            }
        }
        let processor = match create_multi_source_mix_bus_processor(
            &buses,
            &target_bus_id,
            &sources
                .iter()
                .zip(&formats)
                .map(|(source, format)| (source.source_plumb_id.clone(), format.clone()))
                .collect::<Vec<_>>(),
            &formats[0],
        ) {
            Ok(processor) => processor,
            Err(error) => {
                let restore_errors = restore_multi_source_start(captures, leases);
                return Err(if restore_errors.is_empty() {
                    error
                } else {
                    format!(
                        "{error}; rollback restore errors: {}",
                        restore_errors.join("; ")
                    )
                });
            }
        };
        let controls = match RenderGainControl::new(gain_millidb, muted) {
            Ok(controls) => controls,
            Err(error) => {
                let restore_errors = restore_multi_source_start(captures, leases);
                return Err(if restore_errors.is_empty() {
                    error
                } else {
                    format!(
                        "{error}; rollback restore errors: {}",
                        restore_errors.join("; ")
                    )
                });
            }
        };
        let output_buffer_capacity = (formats[0].sample_rate_hz as usize / 100)
            .max(1)
            .saturating_mul(formats[0].channels as usize)
            .saturating_mul(4);
        let mut relay_outputs: Vec<(
            String,
            String,
            Arc<Mutex<WindowsProcessRelayStatus>>,
            WindowsWasapiRenderConsumer,
            RenderGainControl,
        )> = Vec::with_capacity(outputs.len());
        let mut fanout_outputs = Vec::with_capacity(outputs.len());
        for (index, output) in outputs.iter().enumerate() {
            let output_route_id = if index == 0 {
                route_id.clone()
            } else {
                format!(
                    "windows-process-relay-{}",
                    self.next_id.fetch_add(1, Ordering::Relaxed) + 1
                )
            };
            let output_status = if index == 0 {
                Arc::clone(&status)
            } else {
                let mut cloned = status
                    .lock()
                    .map_err(|_| "process relay status lock poisoned".to_owned())?
                    .clone();
                cloned.route_id = output_route_id.clone();
                cloned.saved_route_id = Some(output.saved_route_id.clone());
                cloned.gain_millidb = output.gain_millidb;
                cloned.muted = output.muted;
                cloned.endpoint_id = output.endpoint_id.clone();
                cloned.channel_map = output.channel_map.clone();
                Arc::new(Mutex::new(cloned))
            };
            let output_controls = if index == 0 {
                controls.clone()
            } else {
                match RenderGainControl::new(output.gain_millidb, output.muted) {
                    Ok(controls) => controls,
                    Err(error) => {
                        let restore_errors = restore_multi_source_start(captures, leases);
                        return Err(if restore_errors.is_empty() {
                            error
                        } else {
                            format!(
                                "{error}; rollback restore errors: {}",
                                restore_errors.join("; ")
                            )
                        });
                    }
                }
            };
            let (output_tx, output_rx) = mpsc::sync_channel(MULTI_SOURCE_OUTPUT_QUEUE_CAPACITY);
            let (return_buffer, output_buffers) =
                mpsc::sync_channel(MULTI_SOURCE_OUTPUT_QUEUE_CAPACITY + 1);
            for _ in 0..(MULTI_SOURCE_OUTPUT_QUEUE_CAPACITY + 1) {
                let _ = return_buffer.try_send(Vec::with_capacity(output_buffer_capacity));
            }
            let renderer = match WindowsWasapiRenderConsumer::start(
                output.endpoint_id.clone(),
                formats[0].clone(),
                output_rx,
                output_controls.clone(),
                output.channel_map.clone(),
                None,
            ) {
                Ok(renderer) => renderer,
                Err(error) => {
                    for (_, _, _, renderer, _) in relay_outputs.drain(..) {
                        renderer.stop();
                    }
                    let restore_errors = restore_multi_source_start(captures, leases);
                    return Err(if restore_errors.is_empty() {
                        format!("multi-source WASAPI renderer startup failed: {error}")
                    } else {
                        format!("multi-source WASAPI renderer startup failed: {error}; rollback restore errors: {}", restore_errors.join("; "))
                    });
                }
            };
            if !renderer.negotiation.shared_mode_autoconvert_compatible {
                renderer.stop();
                for (_, _, _, renderer, _) in relay_outputs.drain(..) {
                    renderer.stop();
                }
                let restore_errors = restore_multi_source_start(captures, leases);
                let error = format!(
                    "output route {} has an endpoint format that cannot use shared-mode rate/encoding conversion without changing the speaker layout",
                    output.saved_route_id
                );
                return Err(if restore_errors.is_empty() {
                    error
                } else {
                    format!(
                        "{error}; rollback restore errors: {}",
                        restore_errors.join("; ")
                    )
                });
            }
            relay_outputs.push((
                output_route_id,
                output.saved_route_id.clone(),
                output_status,
                renderer,
                output_controls,
            ));
            fanout_outputs.push(MultiSourceFanoutOutput {
                sender: output_tx,
                buffers: output_buffers,
                return_buffer,
            });
        }
        let (stop_tx, stop_rx) = mpsc::channel();
        let source_ids = sources
            .iter()
            .map(|source| source.source_plumb_id.clone())
            .collect::<Vec<_>>();
        let worker_status = Arc::clone(&status);
        let worker_output_statuses = relay_outputs
            .iter()
            .map(|output| Arc::clone(&output.2))
            .collect::<Vec<_>>();
        let worker = match thread::Builder::new()
            .name(format!("ozma-multisource-audio-{}", route_id))
            .spawn(move || {
                coordinate_multi_source_bus(
                    source_ids,
                    formats,
                    receivers,
                    processor,
                    fanout_outputs,
                    worker_output_statuses,
                    stop_rx,
                    worker_status,
                )
            }) {
            Ok(worker) => worker,
            Err(error) => {
                for (_, _, _, renderer, _) in relay_outputs {
                    renderer.stop();
                }
                let restore_errors = restore_multi_source_start(captures, leases);
                return Err(if restore_errors.is_empty() {
                    format!("could not start multi-source coordinator: {error}")
                } else {
                    format!(
                        "could not start multi-source coordinator: {error}; rollback restore errors: {}",
                        restore_errors.join("; ")
                    )
                });
            }
        };
        let supervisor = MultiSourceGroupSupervisor::new(
            group_id.clone(),
            relay_outputs,
            Arc::clone(&status),
            worker,
            captures,
            leases,
            stop_tx,
        );
        {
            let mut route_records = self
                .routes
                .lock()
                .map_err(|_| "process relay registry lock poisoned".to_owned())?;
            for route_id in supervisor.route_ids() {
                let output_status = supervisor
                    .status_for(&route_id)
                    .ok_or_else(|| "multi-source output status is missing".to_owned())?;
                route_records.insert(
                    route_id,
                    RelayRecord {
                        status: output_status,
                        group_id: group_id.clone(),
                        stop: supervisor.stop.clone(),
                    },
                );
            }
        }
        self.multi_source_groups
            .lock()
            .map_err(|_| "multi-source relay group registry lock poisoned".to_owned())?
            .insert(group_id, supervisor);
        status
            .lock()
            .map(|current| current.clone())
            .map_err(|_| "process relay status lock poisoned".to_owned())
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
            sources: Vec::new(),
            detail: Some(if let Some((bus, _)) = &mix_bus {
                format!(
                    "Validating and starting manual one-source mix bus `{}`; exact capture format required, no resampling. Virtual capture endpoint/driver remains unresolved; this is not an applied route and duplicate prevention is not guaranteed.",
                    bus.id
                )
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

        let startup = start_muted_process_capture(
            || match expected_application_id.as_ref() {
                Some(application_id) => WindowsProcessMuteLease::acquire_verified(
                    target_process_id,
                    application_id.clone(),
                ),
                None => WindowsProcessMuteLease::acquire(target_process_id),
            },
            || match expected_application_id.as_ref() {
                Some(application_id) => WindowsProcessLoopbackCapture::start_verified(
                    target_process_id,
                    application_id.clone(),
                ),
                None => WindowsProcessLoopbackCapture::start(target_process_id),
            },
            |capture| {
                if let Some((bus, source_id)) = &mix_bus {
                    create_mix_bus_processor(bus, source_id, &capture.format)?;
                }
                if stop_was_requested(&stop_rx) {
                    return Err("process relay startup was cancelled".to_owned());
                }
                Ok(())
            },
            WindowsProcessLoopbackCapture::stop,
            WindowsProcessMuteLease::restore,
        );
        let (mute_lease, capture) = match startup {
            Ok(startup) => startup,
            Err(error) => {
                self.remove_starting_record(&route_id);
                return Err(error);
            }
        };
        let source_sessions_initial = mute_lease.info.initial_session_count as u64;
        let source_sessions_tracked = mute_lease.tracked_session_count() as u64;
        if let Ok(mut current) = status.lock() {
            current.source_sessions_initial = source_sessions_initial;
            current.source_sessions_tracked = source_sessions_tracked;
            current.detail = Some(if let Some((bus, _)) = &mix_bus {
                format!(
                    "Capture format matched saved bus `{}` and the source mute lease started; initializing bus processing and renderer. This remains experimental, unapplied, and without duplicate prevention.",
                    bus.id
                )
            } else {
                "Source mute lease acquired before capture; initializing renderer.".to_owned()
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
        let multi_groups = self
            .multi_source_groups
            .lock()
            .map_err(|_| "multi-source relay group registry lock poisoned".to_owned())?
            .values()
            .cloned()
            .collect::<Vec<_>>();
        for group in multi_groups {
            group.refresh_status();
        }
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
        let multi_groups = self
            .multi_source_groups
            .lock()
            .map_err(|_| "multi-source relay group registry lock poisoned".to_owned())?
            .values()
            .flat_map(|group| {
                group
                    .route_ids()
                    .into_iter()
                    .filter_map(|route_id| {
                        group.status_for(&route_id).and_then(|status| {
                            status.lock().ok().and_then(|status| {
                                (status.saved_route_id.as_deref() == Some(saved_route_id)
                                    && status.status != "stopped"
                                    && status.status != "failed")
                                    .then(|| (Arc::clone(group), route_id))
                            })
                        })
                    })
                    .collect::<Vec<_>>()
                    .into_iter()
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
        for (group, route_id) in &multi_groups {
            let status_arc = group.status_for(route_id).ok_or_else(|| {
                "active multi-source route is missing its output record".to_owned()
            })?;
            let status = status_arc
                .lock()
                .map_err(|_| "relay status lock poisoned".to_owned())?;
            if status.route_id != *route_id
                || status.saved_route_id.as_deref() != Some(saved_route_id)
            {
                return Err("saved route does not own an active multi-source relay".to_owned());
            }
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
        for (group, route_id) in &multi_groups {
            group.update_controls(route_id, saved_route_id, gain_millidb, muted)?;
        }
        Ok(owners.len() + multi_groups.len())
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
        let multi_routes = self
            .multi_source_groups
            .lock()
            .map_err(|_| "multi-source relay group registry lock poisoned".to_owned())?
            .values()
            .flat_map(|group| {
                group
                    .route_ids()
                    .into_iter()
                    .filter_map(|route_id| {
                        group.status_for(&route_id).and_then(|status| {
                            status.lock().ok().and_then(|status| {
                                (status.saved_route_id.as_deref() == Some(saved_route_id)
                                    && status.status != "stopped"
                                    && status.status != "failed")
                                    .then_some(route_id)
                            })
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        if owners.iter().any(|(relay_id, origin)| {
            *origin == WindowsProcessRelayOrigin::Manual
                && !multi_routes.iter().any(|multi| multi == relay_id)
        }) {
            return Err(
                "stop the manually started relay before changing its saved channel map".to_owned(),
            );
        }
        let mut stopped = 0;
        for (relay_id, _) in owners {
            if !multi_routes.iter().any(|multi| multi == &relay_id) {
                self.stop(&relay_id)?;
                stopped += 1;
            }
        }
        for relay_id in multi_routes {
            self.stop(&relay_id)?;
            stopped += 1;
        }
        persist()?;
        Ok(stopped)
    }

    /// Stop automatic relay owners before persisting a different destination.
    /// Manual relays are left running and make the update fail so a control
    /// surface cannot silently move a user-started output behind their back.
    /// The reconciler may start the opted-in route again on its next fresh
    /// graph cycle, using the new destination.
    pub fn update_saved_route_destination_with_persist<F>(
        &self,
        saved_route_id: &str,
        persist: F,
    ) -> Result<usize, String>
    where
        F: FnOnce() -> Result<(), String>,
    {
        let _start = self
            .start_gate
            .lock()
            .map_err(|_| "process relay start lock poisoned".to_owned())?;
        let mut active = self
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

        let multi_outputs = self
            .multi_source_groups
            .lock()
            .map_err(|_| "multi-source relay group registry lock poisoned".to_owned())?
            .values()
            .flat_map(|group| {
                group
                    .route_ids()
                    .into_iter()
                    .filter_map(|relay_id| {
                        group.status_for(&relay_id).and_then(|status| {
                            status.lock().ok().and_then(|status| {
                                (status.saved_route_id.as_deref() == Some(saved_route_id)
                                    && status.status != "stopped"
                                    && status.status != "failed")
                                    .then(|| (relay_id, status.origin))
                            })
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        active.extend(multi_outputs);
        active.sort_by(|left, right| left.0.cmp(&right.0));
        active.dedup_by(|left, right| left.0 == right.0);

        if active
            .iter()
            .any(|(_, origin)| *origin == WindowsProcessRelayOrigin::Manual)
        {
            return Err(
                "stop the manually started relay before changing its saved output destination"
                    .to_owned(),
            );
        }

        let mut stopped = 0;
        for (relay_id, _) in active {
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
            (Arc::clone(&record.status), record.group_id.clone())
        };
        if let Ok(status) = status.lock() {
            if status.status == "stopped" {
                return Ok(status.clone());
            }
        }
        let group = self
            .groups
            .lock()
            .map_err(|_| "process relay group registry lock poisoned".to_owned())?
            .get(&group_id)
            .cloned();
        let multi_group = self
            .multi_source_groups
            .lock()
            .map_err(|_| "multi-source relay group registry lock poisoned".to_owned())?
            .get(&group_id)
            .cloned();
        if let Some(group) = multi_group {
            let _operation = group
                .operation_gate
                .lock()
                .map_err(|_| "multi-source relay operation lock poisoned".to_owned())?;
            let (detached_status, final_output) = group.detach_output(route_id)?;
            let cleanup = cleanup_shared_group_if_last(final_output, || {
                let _ = group.stop.send(());
                group.stop_and_join()
            });
            if final_output {
                if let Err(error) = cleanup {
                    if let Ok(mut status) = detached_status.lock() {
                        status.status = "failed".to_owned();
                        status.error = Some(error.clone());
                        status.source_sessions_tracked = 0;
                        for source in &mut status.sources {
                            source.mute_sessions_tracked = 0;
                        }
                        status.detail = Some(
                            "Final output stopped; shared source cleanup reported a failure."
                                .to_owned(),
                        );
                    }
                    return Err(error);
                }
                if let Ok(mut status) = detached_status.lock() {
                    status.source_sessions_tracked = 0;
                    for source in &mut status.sources {
                        source.mute_sessions_tracked = 0;
                    }
                    if status.status != "failed" {
                        status.status = "stopped".to_owned();
                        status.detail = Some("Final output stopped; shared process captures ended and original source mute states were restored in reverse acquisition order.".to_owned());
                    }
                }
                self.multi_source_groups
                    .lock()
                    .map_err(|_| "multi-source relay group registry lock poisoned".to_owned())?
                    .remove(&group_id);
            }
            return detached_status
                .lock()
                .map(|value| value.clone())
                .map_err(|_| "process relay status lock poisoned".to_owned());
        }
        let _ = self
            .routes
            .lock()
            .ok()
            .and_then(|routes| routes.get(route_id).map(|record| record.stop.send(())));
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

fn process_trees_overlap(left: &[u32], right: &[u32]) -> bool {
    left.iter().any(|pid| right.contains(pid))
}

fn qpc_100ns_to_frame(qpc: u64, sample_rate_hz: u32) -> Result<u64, String> {
    let frame = u128::from(qpc)
        .checked_mul(u128::from(sample_rate_hz))
        .ok_or_else(|| "capture QPC-to-frame conversion overflowed".to_owned())?
        / 10_000_000;
    u64::try_from(frame)
        .map_err(|_| "capture QPC frame position exceeds the supported range".to_owned())
}

fn frame_to_qpc_100ns(frame: u64, sample_rate_hz: u32) -> Result<u64, String> {
    let qpc = u128::from(frame)
        .checked_mul(10_000_000)
        .ok_or_else(|| "render frame-to-QPC conversion overflowed".to_owned())?
        / u128::from(sample_rate_hz);
    u64::try_from(qpc).map_err(|_| "render QPC position exceeds the supported range".to_owned())
}

fn update_multi_source_drift_estimate(
    estimator: &mut ozma_audio::multi_source_sync::QpcDriftEstimator,
    estimate_ppm: &mut Option<i32>,
    packet_start_qpc: u64,
    packet_frames: usize,
) -> (i32, bool) {
    let reset_count = estimator.reset_count();
    let reset = match estimator.observe(packet_start_qpc, packet_frames) {
        Ok(Some(ppm)) => {
            *estimate_ppm = Some(ppm);
            false
        }
        Ok(None) => {
            *estimate_ppm = None;
            estimator.reset_count() != reset_count
        }
        Err(_) => {
            *estimate_ppm = None;
            estimator.reset_count() != reset_count
        }
    };
    (estimate_ppm.unwrap_or(0), reset)
}

fn coordinate_multi_source_bus(
    source_ids: Vec<String>,
    formats: Vec<ProcessLoopbackFormat>,
    receivers: Vec<Receiver<Result<ProcessLoopbackChunk, String>>>,
    mut processor: ozma_audio::mix_bus::MultiSourceMixBusPcmBlockProcessor,
    outputs: Vec<MultiSourceFanoutOutput>,
    output_statuses: Vec<Arc<Mutex<WindowsProcessRelayStatus>>>,
    stop: Receiver<()>,
    status: Arc<Mutex<WindowsProcessRelayStatus>>,
) {
    let source_count = source_ids.len();
    let sample_rate_hz = formats.first().map_or(0, |format| format.sample_rate_hz);
    let window_frames = (sample_rate_hz as usize / 100).max(1);
    let preroll_frames = (u64::from(sample_rate_hz) * MULTI_SOURCE_PREROLL.as_millis() as u64
        / 1000)
        .max(window_frames as u64);
    let mut first_frames = vec![None; source_count];
    let mut latest_end_frames = vec![None; source_count];
    let mut drift_estimators = formats
        .iter()
        .map(|format| {
            ozma_audio::multi_source_sync::QpcDriftEstimator::new(
                format.sample_rate_hz,
                MULTI_SOURCE_QPC_FREQUENCY,
                MULTI_SOURCE_DRIFT_WINDOW_QPC,
            )
            .ok()
        })
        .collect::<Vec<_>>();
    let mut drift_estimates_ppm = vec![None; source_count];
    let mut drift_estimator_resets = vec![0_u64; source_count];
    let startup_at = Instant::now();
    let mut origin_frame = None;

    loop {
        if stop.try_recv().is_ok() {
            return;
        }
        for source_index in 0..source_count {
            for _ in 0..8 {
                match receivers[source_index].try_recv() {
                    Ok(Ok(chunk)) => {
                        let Some(qpc) = chunk.qpc_position_100ns else {
                            if let Ok(mut status) = status.lock() {
                                status.sources[source_index].capture_dropped_frames +=
                                    u64::from(chunk.frame_count);
                                status.sources[source_index].error =
                                    Some("capture packet timestamp was not valid".to_owned());
                            }
                            continue;
                        };
                        let start_frame = match qpc_100ns_to_frame(qpc, sample_rate_hz) {
                            Ok(frame) => frame,
                            Err(error) => {
                                if let Ok(mut status) = status.lock() {
                                    status.sources[source_index].error = Some(error.clone());
                                    status.sources[source_index].capture_dropped_frames +=
                                        u64::from(chunk.frame_count);
                                }
                                continue;
                            }
                        };
                        let source_id = &source_ids[source_index];
                        let sample_format = formats[source_index].sample_encoding.and_then(
                            |encoding| match encoding {
                                ozma_audio::gain::SampleEncoding::Signed16 => {
                                    Some(ozma_audio::AudioIntentBusSampleFormat::Pcm16)
                                }
                                ozma_audio::gain::SampleEncoding::Signed24 => {
                                    Some(ozma_audio::AudioIntentBusSampleFormat::Pcm24)
                                }
                                ozma_audio::gain::SampleEncoding::Signed32 => {
                                    Some(ozma_audio::AudioIntentBusSampleFormat::Pcm32)
                                }
                                ozma_audio::gain::SampleEncoding::Float32 => {
                                    Some(ozma_audio::AudioIntentBusSampleFormat::Float32)
                                }
                                ozma_audio::gain::SampleEncoding::Unsigned8 => None,
                            },
                        );
                        let Some(sample_format) = sample_format else {
                            if let Ok(mut status) = status.lock() {
                                status.sources[source_index].error = Some(
                                    "capture sample representation is unsupported for mixing"
                                        .to_owned(),
                                );
                                status.sources[source_index].capture_dropped_frames +=
                                    u64::from(chunk.frame_count);
                            }
                            continue;
                        };
                        let (drift_ppm, estimator_reset) = match drift_estimators
                            .get_mut(source_index)
                            .and_then(Option::as_mut)
                        {
                            Some(estimator) => update_multi_source_drift_estimate(
                                estimator,
                                &mut drift_estimates_ppm[source_index],
                                qpc,
                                chunk.frame_count as usize,
                            ),
                            None => (0, false),
                        };
                        if estimator_reset {
                            drift_estimator_resets[source_index] =
                                drift_estimator_resets[source_index].saturating_add(1);
                            if let Ok(mut status) = status.lock() {
                                let source = &mut status.sources[source_index];
                                source.estimated_clock_drift_ppm = None;
                                source.drift_estimator_resets =
                                    drift_estimator_resets[source_index];
                            }
                        }
                        let queued = processor.queue_source_pcm_with_drift_ppm(
                            source_id,
                            qpc,
                            formats[source_index].sample_rate_hz,
                            formats[source_index].channels as u8,
                            sample_format,
                            &chunk.data,
                            drift_ppm,
                        );
                        match queued {
                            Ok(()) => {
                                first_frames[source_index].get_or_insert(start_frame);
                                let end_frame =
                                    start_frame.saturating_add(u64::from(chunk.frame_count));
                                latest_end_frames[source_index] = Some(
                                    latest_end_frames[source_index]
                                        .map_or(end_frame, |previous: u64| previous.max(end_frame)),
                                );
                                if let Ok(mut status) = status.lock() {
                                    let source = &mut status.sources[source_index];
                                    source.capture_packets =
                                        source.capture_packets.saturating_add(1);
                                    source.capture_frames = source
                                        .capture_frames
                                        .saturating_add(u64::from(chunk.frame_count));
                                    source.estimated_clock_drift_ppm =
                                        drift_estimates_ppm[source_index];
                                    source.drift_estimator_resets =
                                        drift_estimator_resets[source_index];
                                    status.latest_capture_qpc_position_100ns = Some(
                                        status
                                            .latest_capture_qpc_position_100ns
                                            .map_or(qpc, |previous| previous.max(qpc)),
                                    );
                                    status.input_packets_received =
                                        status.input_packets_received.saturating_add(1);
                                    status.input_frames_received = status
                                        .input_frames_received
                                        .saturating_add(u64::from(chunk.frame_count));
                                    if chunk.silent {
                                        status.silent_packets_received =
                                            status.silent_packets_received.saturating_add(1);
                                    }
                                }
                            }
                            Err(error) => {
                                if let Ok(mut status) = status.lock() {
                                    let source = &mut status.sources[source_index];
                                    source.capture_dropped_frames = source
                                        .capture_dropped_frames
                                        .saturating_add(u64::from(chunk.frame_count));
                                    source.error = Some(error.to_string());
                                }
                            }
                        }
                    }
                    Ok(Err(error)) => {
                        if let Ok(mut status) = status.lock() {
                            status.status = "failed".to_owned();
                            status.error = Some(format!(
                                "source {} process-loopback capture failed: {error}",
                                source_ids[source_index]
                            ));
                            status.detail = Some("The multi-source coordinator stopped after a source capture failure.".to_owned());
                        }
                        return;
                    }
                    Err(TryRecvError::Disconnected) => {
                        if let Ok(mut status) = status.lock() {
                            status.status = "failed".to_owned();
                            status.error = Some(format!(
                                "source {} process-loopback capture channel closed",
                                source_ids[source_index]
                            ));
                        }
                        return;
                    }
                    Err(TryRecvError::Empty) => break,
                }
            }
        }

        if origin_frame.is_none() && first_frames.iter().all(Option::is_some) {
            origin_frame = first_frames.iter().flatten().copied().max();
        }
        if let Some(origin) = origin_frame {
            let preroll_end = origin.saturating_add(preroll_frames);
            if latest_end_frames
                .iter()
                .all(|end| end.is_some_and(|end| end >= preroll_end))
            {
                break;
            }
        }
        if startup_at.elapsed() >= MULTI_SOURCE_STARTUP_TIMEOUT {
            if let Ok(mut status) = status.lock() {
                status.status = "failed".to_owned();
                status.error = Some("multi-source preroll timed out before every source supplied a bounded capture window".to_owned());
                status.detail = Some("No rendered output was submitted; source mute restoration will run during teardown.".to_owned());
            }
            return;
        }
        match stop.recv_timeout(Duration::from_millis(2)) {
            Ok(()) | Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }

    let Some(origin_frame) = origin_frame else {
        return;
    };
    let schedule_start = Instant::now();
    let mut window_index = 0_u64;
    let mut fanout_data: Vec<Option<Vec<u8>>> = Vec::with_capacity(outputs.len());
    let mut output_scratch = Vec::with_capacity(window_frames * formats[0].channels as usize * 4);
    let mut output_active = vec![true; outputs.len()];
    if let Ok(mut status) = status.lock() {
        status.status = "experimental_preroll_complete".to_owned();
        status.detail = Some(format!(
            "All {} sources supplied the fixed {} ms preroll; rendering {}-frame QPC-aligned windows. Underruns remain visible per source.",
            source_count,
            MULTI_SOURCE_PREROLL.as_millis(),
            window_frames
        ));
    }
    loop {
        let elapsed_ns = (u128::from(window_index) * window_frames as u128 * 1_000_000_000)
            / u128::from(sample_rate_hz.max(1));
        let deadline =
            schedule_start + Duration::from_nanos(elapsed_ns.min(u128::from(u64::MAX)) as u64);
        let now = Instant::now();
        if deadline > now {
            match stop.recv_timeout((deadline - now).min(Duration::from_millis(2))) {
                Ok(()) | Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => continue,
            }
        }
        if stop_was_requested(&stop) {
            return;
        }
        for source_index in 0..source_count {
            for _ in 0..8 {
                match receivers[source_index].try_recv() {
                    Ok(Ok(chunk)) => {
                        let Some(qpc) = chunk.qpc_position_100ns else {
                            if let Ok(mut status) = status.lock() {
                                status.sources[source_index].capture_dropped_frames +=
                                    u64::from(chunk.frame_count);
                                status.sources[source_index].error =
                                    Some("capture packet timestamp was not valid".to_owned());
                            }
                            continue;
                        };
                        let sample_format = match formats[source_index].sample_encoding {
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
                        };
                        let Some(sample_format) = sample_format else {
                            continue;
                        };
                        let (drift_ppm, estimator_reset) = match drift_estimators
                            .get_mut(source_index)
                            .and_then(Option::as_mut)
                        {
                            Some(estimator) => update_multi_source_drift_estimate(
                                estimator,
                                &mut drift_estimates_ppm[source_index],
                                qpc,
                                chunk.frame_count as usize,
                            ),
                            None => (0, false),
                        };
                        if estimator_reset {
                            drift_estimator_resets[source_index] =
                                drift_estimator_resets[source_index].saturating_add(1);
                            if let Ok(mut status) = status.lock() {
                                let source = &mut status.sources[source_index];
                                source.estimated_clock_drift_ppm = None;
                                source.drift_estimator_resets =
                                    drift_estimator_resets[source_index];
                            }
                        }
                        match processor.queue_source_pcm_with_drift_ppm(
                            &source_ids[source_index],
                            qpc,
                            formats[source_index].sample_rate_hz,
                            formats[source_index].channels as u8,
                            sample_format,
                            &chunk.data,
                            drift_ppm,
                        ) {
                            Ok(()) => {
                                let start_frame = match qpc_100ns_to_frame(qpc, sample_rate_hz) {
                                    Ok(frame) => frame,
                                    Err(error) => {
                                        if let Ok(mut status) = status.lock() {
                                            status.sources[source_index].error = Some(error);
                                        }
                                        continue;
                                    }
                                };
                                latest_end_frames[source_index] =
                                    Some(start_frame.saturating_add(u64::from(chunk.frame_count)));
                                if let Ok(mut status) = status.lock() {
                                    let source = &mut status.sources[source_index];
                                    source.capture_packets =
                                        source.capture_packets.saturating_add(1);
                                    source.capture_frames = source
                                        .capture_frames
                                        .saturating_add(u64::from(chunk.frame_count));
                                    source.estimated_clock_drift_ppm =
                                        drift_estimates_ppm[source_index];
                                    source.drift_estimator_resets =
                                        drift_estimator_resets[source_index];
                                    status.latest_capture_qpc_position_100ns = Some(
                                        status
                                            .latest_capture_qpc_position_100ns
                                            .map_or(qpc, |previous| previous.max(qpc)),
                                    );
                                    status.input_packets_received =
                                        status.input_packets_received.saturating_add(1);
                                    status.input_frames_received = status
                                        .input_frames_received
                                        .saturating_add(u64::from(chunk.frame_count));
                                    if chunk.silent {
                                        status.silent_packets_received =
                                            status.silent_packets_received.saturating_add(1);
                                    }
                                }
                            }
                            Err(error) => {
                                if let Ok(mut status) = status.lock() {
                                    let source = &mut status.sources[source_index];
                                    source.capture_dropped_frames = source
                                        .capture_dropped_frames
                                        .saturating_add(u64::from(chunk.frame_count));
                                    source.error = Some(error.to_string());
                                }
                            }
                        }
                    }
                    Ok(Err(error)) => {
                        if let Ok(mut status) = status.lock() {
                            status.status = "failed".to_owned();
                            status.error = Some(format!(
                                "source {} process-loopback capture failed: {error}",
                                source_ids[source_index]
                            ));
                        }
                        return;
                    }
                    Err(TryRecvError::Disconnected) => {
                        if let Ok(mut status) = status.lock() {
                            status.status = "failed".to_owned();
                            status.error = Some(format!(
                                "source {} process-loopback capture channel closed",
                                source_ids[source_index]
                            ));
                        }
                        return;
                    }
                    Err(TryRecvError::Empty) => break,
                }
            }
        }

        let window_start_frame =
            origin_frame.saturating_add(window_index.saturating_mul(window_frames as u64));
        let window_start_qpc = match frame_to_qpc_100ns(window_start_frame, sample_rate_hz) {
            Ok(qpc) => qpc,
            Err(error) => {
                if let Ok(mut status) = status.lock() {
                    status.status = "failed".to_owned();
                    status.error = Some(error);
                }
                return;
            }
        };
        output_scratch.clear();
        if let Err(error) =
            processor.render_window_into(window_start_qpc, window_frames, &mut output_scratch)
        {
            {
                if let Ok(mut status) = status.lock() {
                    status.status = "failed".to_owned();
                    status.error = Some(format!("saved multi-source bus render failed: {error}"));
                }
            }
            return;
        }
        let silent = output_scratch.iter().all(|sample| *sample == 0);
        for (source_index, source_id) in source_ids.iter().enumerate() {
            if let Some(stats) = processor.source_stats(source_id) {
                if let Ok(mut status) = status.lock() {
                    status.sources[source_index].underrun_frames = status.sources[source_index]
                        .underrun_frames
                        .saturating_add(stats.underrun_frames as u64);
                    status.sources[source_index].late_frames = status.sources[source_index]
                        .late_frames
                        .saturating_add(stats.late_frames as u64);
                }
            }
        }
        fanout_data.clear();
        for (index, output) in outputs.iter().enumerate() {
            if !output_active[index] {
                fanout_data.push(None);
                continue;
            }
            match output.buffers.try_recv() {
                Ok(mut buffer) => {
                    buffer.clear();
                    buffer.extend_from_slice(&output_scratch);
                    fanout_data.push(Some(buffer));
                }
                Err(mpsc::TryRecvError::Empty) => {
                    if let Ok(mut status) = output_statuses[index].lock() {
                        status.fanout_dropped_frames = status
                            .fanout_dropped_frames
                            .saturating_add(window_frames as u64);
                    }
                    fanout_data.push(None);
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    output_active[index] = false;
                    fanout_data.push(None);
                }
            }
        }
        if output_active.iter().all(|active| !active) {
            return;
        }
        for (output_index, (output, data)) in outputs.iter().zip(fanout_data.drain(..)).enumerate()
        {
            let Some(data) = data else {
                continue;
            };
            let packet = ProcessLoopbackChunk {
                frame_count: window_frames as u32,
                qpc_position_100ns: Some(window_start_qpc),
                data,
                silent,
                return_buffer: Some(output.return_buffer.clone()),
            };
            match output.sender.try_send(Ok(packet)) {
                Ok(()) => {
                    if output_index == 0 {
                        if let Ok(mut status) = status.lock() {
                            status.rendered_frames =
                                status.rendered_frames.saturating_add(window_frames as u64);
                            status.status = "experimental_rendering_unverified".to_owned();
                            status.detail = Some("QPC-aligned source PCM was mixed and submitted to the WASAPI queue. Acoustic output and no-duplicate behavior are unverified.".to_owned());
                        }
                    }
                }
                Err(mpsc::TrySendError::Full(_)) => {
                    if let Ok(mut status) = output_statuses[output_index].lock() {
                        status.fanout_dropped_frames = status
                            .fanout_dropped_frames
                            .saturating_add(window_frames as u64);
                    }
                }
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    output_active[output_index] = false;
                }
            }
        }
        window_index = window_index.saturating_add(1);
    }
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
