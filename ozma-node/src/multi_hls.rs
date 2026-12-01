// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Bounded, true simultaneous per-console HLS.
//!
//! The default HLS path (`--hls`) owns one active capture source and serves it
//! at `/stream/*`. This module adds an opt-in manager (`--multi-console-hls`)
//! that runs an independent [`HlsController`] and ffmpeg generation for each
//! advertised, capturable console:
//!
//! ```text
//! <hls-root>/console-0/stream.m3u8  -> /stream/console-0/stream.m3u8
//! <hls-root>/console-1/stream.m3u8  -> /stream/console-1/stream.m3u8
//! <active console dir>              -> /stream/stream.m3u8 (backward compatible)
//! ```
//!
//! Honesty and bounds:
//!
//! * only D-Bus exposes independent console indexes today; QMP/VNC/Looking
//!   Glass are reported as a typed `unsupported` limitation and start nothing;
//! * at most [`MultiConsoleHlsConfig::max_pipelines`] ffmpeg processes run. The
//!   active console is always preferred; another console rotates in by stopping
//!   the least-recently-used non-active pipeline;
//! * a non-active pipeline is stopped after the configured idle timeout without
//!   a `/stream/console-N/...` request (zero disables idle eviction);
//! * selecting a console does not restart the independent pipelines: it only
//!   changes which directory `/stream/*` serves and which console `/display/info`
//!   and `/api/v1/connection` mark active;
//! * a console removed from `display_outputs` and every pipeline on shutdown are
//!   stopped with the existing bounded `HlsPipeline::stop` path.
//!
//! WebRTC remains active-console only. This module never claims simultaneous
//! WebRTC.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use axum::extract::{Path as AxumPath, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use ozma_display::vm::{VmConsoleBackend, MAX_VM_CONSOLES};
use serde::Serialize;
use tokio::io::AsyncReadExt;
use tokio::sync::Mutex;

use crate::display_control::{
    open_selected_source, ConsoleSelectionObserver, ConsoleSourceFactory,
};
use crate::display_outputs::{DisplayOutput, DisplayOutputSelection};
use crate::hls::{
    HlsAudioConfig, HlsConfig, HlsController, HlsEncoder, HlsError, HlsRestartOutcome,
    HlsSourceFactory, HlsStatus, DEFAULT_AUDIO_BITRATE_KBPS,
};

/// Default maximum number of simultaneous per-console HLS pipelines.
pub const DEFAULT_MAX_CONSOLE_HLS: usize = 2;
/// Default idle timeout for a non-active per-console pipeline.
pub const DEFAULT_CONSOLE_HLS_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// Largest status error retained (matches the HLS status bound).
const MAX_STATUS_ERROR_CHARS: usize = 512;
/// Largest playlist or media segment served by the per-console HLS router.
const MAX_CONSOLE_HLS_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// Bounds and output settings for per-console HLS.
#[derive(Clone, Debug)]
pub struct MultiConsoleHlsConfig {
    /// Maximum simultaneous pipelines/encoders, including the active console.
    /// Clamped to `1..=MAX_VM_CONSOLES`.
    pub max_pipelines: usize,
    /// Stop a non-active pipeline after this long without a stream request.
    /// Zero disables idle eviction (the `max_pipelines` bound still applies).
    pub idle_timeout: Duration,
    /// Root directory containing `console-<N>/stream.m3u8`.
    pub root: PathBuf,
    /// Base HLS configuration; `output_dir` is replaced per console.
    pub base: HlsConfig,
    /// Optional per-console audio monitor template.
    ///
    /// `{console}` and `{index}` expand to the console's zero-based index, for
    /// example `ozma-vm{console}.monitor`. Unset keeps the base configuration's
    /// shared monitor for every console (or video-only when the base has none).
    pub audio_source_template: Option<String>,
    /// AAC bitrate for template-expanded per-console audio, in kbps.
    ///
    /// A base [`HlsConfig::audio`] bitrate wins when one is configured.
    pub audio_bitrate_kbps: u32,
}

impl MultiConsoleHlsConfig {
    /// Build a config with the default per-console idle timeout.
    pub fn new(root: impl Into<PathBuf>, base: HlsConfig) -> Self {
        Self {
            max_pipelines: DEFAULT_MAX_CONSOLE_HLS,
            idle_timeout: DEFAULT_CONSOLE_HLS_IDLE_TIMEOUT,
            root: root.into(),
            base,
            audio_source_template: None,
            audio_bitrate_kbps: DEFAULT_AUDIO_BITRATE_KBPS,
        }
    }

    fn bounded_max(&self) -> usize {
        self.max_pipelines.max(1).min(MAX_VM_CONSOLES as usize)
    }
}

/// Why a per-console restart could not apply an encoder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsoleHlsRestartError {
    /// Bounded human-readable failure.
    pub message: String,
    /// True when the failure is an encoder/device availability problem rather
    /// than a generic spawn/restart failure.
    pub unavailable: bool,
}

impl ConsoleHlsRestartError {
    /// A too-long message is already bounded by the HLS status type; keep this
    /// constructor for fakes and embedders.
    pub fn new(message: impl Into<String>, unavailable: bool) -> Self {
        Self {
            message: bounded(message.into()),
            unavailable,
        }
    }
}

/// One owned per-console encoder generation.
#[async_trait]
pub trait ConsoleHlsPipeline: Send + Sync {
    /// Live status (running only while the manifest exists).
    fn status(&self) -> HlsStatus;
    /// True while this generation is starting or running.
    fn is_running(&self) -> bool;
    /// Encoder this generation currently runs.
    fn encoder(&self) -> HlsEncoder;
    /// Bitrate this generation currently targets, in kbps.
    fn bitrate_kbps(&self) -> u32;
    /// True when this generation was configured with HLS audio.
    fn audio_configured(&self) -> bool {
        false
    }
    /// Configured monitor source, when HLS audio was requested.
    fn audio_source(&self) -> Option<String> {
        None
    }
    /// Exact ffmpeg audio encoder, when HLS audio was requested.
    fn audio_encoder(&self) -> Option<String> {
        None
    }
    /// Stop the source and reap ffmpeg with the pipeline's bounded wait.
    async fn stop(&self) -> Result<(), String>;
    /// Restart this generation with an encoder and optional bitrate.
    ///
    /// The implementation must not claim success unless the new generation is
    /// actually running. A failed restart should restore the previous
    /// generation when possible (as [`HlsController`] does).
    async fn restart_with_encoder(
        &self,
        encoder: HlsEncoder,
        bitrate_kbps: Option<u32>,
        allow_software_fallback: bool,
    ) -> Result<HlsRestartOutcome, ConsoleHlsRestartError>;
    /// Playlist this generation writes.
    fn manifest_path(&self) -> PathBuf;
}

/// Injectable pipeline factory.
///
/// Production uses [`ControllerHlsFactory`] to open a fresh registry/source for
/// the console and start a real [`HlsController`]. Tests inject a recording fake
/// so no ffmpeg or capture device is needed.
#[async_trait]
pub trait ConsoleHlsFactory: Send + Sync {
    /// Configured capture transport.
    fn provider(&self) -> Option<VmConsoleBackend>;
    /// Start one independent pipeline for `console`.
    async fn start(
        &self,
        console: u32,
        config: HlsConfig,
    ) -> Result<Arc<dyn ConsoleHlsPipeline>, String>;
}

/// Adapter that exposes one [`HlsController`] generation as a per-console
/// pipeline. Used by the manager and by `POST /codec` when the active single
/// `--hls` path is also running.
pub struct ControllerHlsPipeline {
    controller: HlsController,
}

impl ControllerHlsPipeline {
    /// Wrap an existing controller (sharing its pipeline slot/status).
    pub fn new(controller: HlsController) -> Self {
        Self { controller }
    }
}

#[async_trait]
impl ConsoleHlsPipeline for ControllerHlsPipeline {
    fn status(&self) -> HlsStatus {
        self.controller.status()
    }

    fn is_running(&self) -> bool {
        self.controller.is_running()
    }

    fn encoder(&self) -> HlsEncoder {
        self.controller.config().video_encoder
    }

    fn bitrate_kbps(&self) -> u32 {
        self.controller.config().bitrate_kbps
    }

    fn audio_configured(&self) -> bool {
        self.controller.config().audio.is_some()
    }

    fn audio_source(&self) -> Option<String> {
        self.controller.config().audio.map(|audio| audio.source)
    }

    fn audio_encoder(&self) -> Option<String> {
        self.controller
            .config()
            .audio
            .map(|audio| audio.encoder().to_owned())
    }

    async fn stop(&self) -> Result<(), String> {
        self.controller
            .stop()
            .await
            .map_err(|error| error.to_string())
    }

    async fn restart_with_encoder(
        &self,
        encoder: HlsEncoder,
        bitrate_kbps: Option<u32>,
        allow_software_fallback: bool,
    ) -> Result<HlsRestartOutcome, ConsoleHlsRestartError> {
        self.controller
            .restart_with_encoder_fallback(encoder, bitrate_kbps, allow_software_fallback)
            .await
            .map_err(|error| ConsoleHlsRestartError {
                unavailable: matches!(
                    error,
                    HlsError::EncoderUnavailable { .. } | HlsError::VaapiDevice { .. }
                ),
                message: error.to_string(),
            })
    }

    fn manifest_path(&self) -> PathBuf {
        self.controller.config().manifest_path()
    }
}

struct ControllerHlsFactory {
    console_factory: Arc<dyn ConsoleSourceFactory>,
}

#[async_trait]
impl ConsoleHlsFactory for ControllerHlsFactory {
    fn provider(&self) -> Option<VmConsoleBackend> {
        self.console_factory.provider()
    }

    async fn start(
        &self,
        console: u32,
        config: HlsConfig,
    ) -> Result<Arc<dyn ConsoleHlsPipeline>, String> {
        let registry = self.console_factory.registry(console)?;
        let source_id = self.console_factory.source_id().map(str::to_owned);
        let source_factory: HlsSourceFactory = Arc::new(move || {
            open_selected_source(&registry, source_id.as_deref())
                .map_err(|message| HlsError::Source { message })
        });
        let controller = HlsController::new(source_factory, config);
        controller
            .start()
            .await
            .map_err(|error| error.to_string())?;
        Ok(Arc::new(ControllerHlsPipeline::new(controller)))
    }
}

struct Entry {
    pipeline: Option<Arc<dyn ConsoleHlsPipeline>>,
    error: Option<String>,
    last_used: Instant,
}

struct ManagerState {
    selection: DisplayOutputSelection,
    entries: HashMap<u32, Entry>,
    limitation: Option<String>,
}

struct Inner {
    factory: Arc<dyn ConsoleHlsFactory>,
    config: MultiConsoleHlsConfig,
    state: Mutex<ManagerState>,
}

/// Per-console status for one advertised console.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ConsoleHlsStreamStatus {
    /// Zero-based `Console_N` index.
    pub console: u32,
    /// True when this console is the active HLS/WebRTC console.
    pub active: bool,
    /// `running`, `starting`, `failed`, `not-started`, or `unsupported`.
    pub status: String,
    /// Why the pipeline is not running, when it is configured and failing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Encoder this console's pipeline currently runs, when one is running.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encoder: Option<String>,
    /// Bitrate this console's pipeline currently targets, when one is running.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bitrate_kbps: Option<u32>,
    /// True when this console's pipeline was configured with HLS audio.
    ///
    /// Configuration intent only; it never claims the monitor opened or
    /// produced samples.
    pub audio_configured: bool,
    /// Configured audio monitor source, when HLS audio was requested.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_source: Option<String>,
    /// Exact ffmpeg audio encoder, when HLS audio was requested.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_encoder: Option<String>,
    /// Controller-relative playlist path once a pipeline owns the console.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub playlist: Option<String>,
    /// Local playlist path (diagnostics; not fetched by browsers).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manifest_path: Option<String>,
    /// Local output directory (diagnostics; not fetched by browsers).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_dir: Option<String>,
}

/// Per-console HLS summary for `/api/v1/connection`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MultiConsoleHlsStatus {
    /// The manager is enabled on this node.
    pub enabled: bool,
    /// Capture transport, when one is configured.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Maximum simultaneous pipelines.
    pub max_pipelines: usize,
    /// Idle timeout applied to non-active consoles (zero = disabled).
    pub idle_timeout_seconds: u64,
    /// True when per-console HLS audio is configured (base monitor or template).
    ///
    /// Configuration intent only; no sample or monitor-open claim is made.
    pub audio_configured: bool,
    /// Per-console audio monitor template, when one was supplied.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_source_template: Option<String>,
    /// Exact ffmpeg audio encoder for configured consoles.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_encoder: Option<String>,
    /// Active HLS/WebRTC console.
    pub active_console: u32,
    /// Why some advertised consoles are not encoded (provider/bound/transport).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limitation: Option<String>,
    /// Per-console pipeline state.
    pub consoles: Vec<ConsoleHlsStreamStatus>,
}

/// One pipeline targeted by a codec fan-out, including the active single-HLS
/// path when it is also running.
pub struct CodecFanoutTarget {
    /// Stable label (`active` for the single path, `console-<N>` otherwise).
    pub id: String,
    /// `active-hls` or `per-console-hls`.
    pub kind: &'static str,
    /// Zero-based console index for a per-console pipeline.
    pub console: Option<u32>,
    /// True for the active console / active single stream.
    pub active: bool,
    /// The pipeline generation to restart.
    pub pipeline: Arc<dyn ConsoleHlsPipeline>,
}

/// Per-pipeline result of one codec fan-out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CodecFanoutPipelineResult {
    /// Stable pipeline label (`active`, `console-0`, ...).
    pub id: String,
    /// `active-hls` or `per-console-hls`.
    pub kind: String,
    /// Console index for a per-console pipeline.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub console: Option<u32>,
    /// True for the active console / active single stream.
    pub active: bool,
    /// `applied`, `failed`, `rolled-back`, `rollback-failed`, `not-attempted`,
    /// or `fallback`.
    pub status: String,
    /// Encoder the pipeline runs after this operation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encoder: Option<String>,
    /// Encoder the caller requested.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requested_encoder: Option<String>,
    /// True when this pipeline was restarted with an explicit software fallback.
    pub fallback: bool,
    /// Failure/rollback detail.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Result of applying one codec request to every running per-console pipeline
/// (plus an optional active single-HLS path).
#[derive(Clone, Debug, Default)]
pub struct MultiConsoleCodecOutcome {
    /// True only when every targeted pipeline restarted with the requested
    /// encoder and none needed a software fallback.
    pub applied: bool,
    /// True when every pipeline restarted before a failure was restored to its
    /// previous configuration. Vacuously true when nothing had to be restored.
    pub rolled_back: bool,
    /// Number of running pipelines targeted.
    pub targeted: usize,
    /// Per-pipeline results in fan-out order.
    pub pipelines: Vec<CodecFanoutPipelineResult>,
    /// Labels of pipelines that failed to apply.
    pub failed: Vec<String>,
    /// Labels of pipelines whose rollback failed.
    pub rollback_failed: Vec<String>,
    /// True when at least one pipeline needed a software fallback.
    pub fallback: bool,
    /// True when any failure was an encoder/device availability problem.
    pub unavailable: bool,
    /// Encoder common to every successfully restarted pipeline, when they
    /// agree. `None` when no pipeline was restarted or they differ.
    pub applied_encoder: Option<HlsEncoder>,
    /// First failure/rollback message, bounded.
    pub error: Option<String>,
}

impl MultiConsoleCodecOutcome {
    /// True when some pipeline was restarted but the whole request did not
    /// apply cleanly.
    pub fn partial(&self) -> bool {
        !self.applied
            && self
                .pipelines
                .iter()
                .any(|pipeline| pipeline.status == "applied")
    }
}

/// Bounded manager for independent per-console HLS pipelines.
#[derive(Clone)]
pub struct MultiConsoleHls {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for MultiConsoleHls {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MultiConsoleHls")
            .field("max_pipelines", &self.inner.config.max_pipelines)
            .field("root", &self.inner.config.root)
            .finish_non_exhaustive()
    }
}

impl MultiConsoleHls {
    /// Build a manager for an injectable pipeline factory (tests/embedding).
    pub fn new(factory: Arc<dyn ConsoleHlsFactory>, config: MultiConsoleHlsConfig) -> Self {
        Self {
            inner: Arc::new(Inner {
                factory,
                config: MultiConsoleHlsConfig {
                    max_pipelines: config.bounded_max(),
                    ..config
                },
                state: Mutex::new(ManagerState {
                    selection: DisplayOutputSelection::empty(),
                    entries: HashMap::new(),
                    limitation: None,
                }),
            }),
        }
    }

    /// Build a manager that starts real [`HlsController`] generations from the
    /// node's console source factory.
    pub fn from_console_factory(
        console_factory: Arc<dyn ConsoleSourceFactory>,
        config: MultiConsoleHlsConfig,
    ) -> Self {
        Self::new(Arc::new(ControllerHlsFactory { console_factory }), config)
    }

    /// Root directory containing per-console output directories.
    pub fn root(&self) -> &Path {
        &self.inner.config.root
    }

    /// Base HLS configuration (output directory is replaced per console).
    pub fn base_config(&self) -> HlsConfig {
        self.inner.config.base.clone()
    }

    /// True when per-console HLS audio is configured.
    ///
    /// This is intent from the base monitor or template, not a claim that any
    /// monitor opened or produced samples.
    pub fn audio_configured(&self) -> bool {
        self.inner.config.audio_source_template.is_some() || self.inner.config.base.audio.is_some()
    }

    /// Configured per-console audio monitor template, when one was supplied.
    pub fn audio_source_template(&self) -> Option<&str> {
        self.inner.config.audio_source_template.as_deref()
    }

    /// Exact ffmpeg audio encoder used by configured consoles.
    pub fn audio_encoder(&self) -> Option<&'static str> {
        self.audio_configured()
            .then_some(crate::hls::HLS_AUDIO_ENCODER)
    }

    fn console_audio(&self, console: u32) -> Option<HlsAudioConfig> {
        config_for_console(
            &self.inner.config.base,
            &self.inner.config.root,
            self.inner.config.audio_source_template.as_deref(),
            self.inner.config.audio_bitrate_kbps,
            console,
        )
        .ok()
        .and_then(|config| config.audio)
    }

    /// Directory for one console (`<root>/console-<N>`).
    pub fn console_dir(&self, console: u32) -> PathBuf {
        console_dir_for(&self.inner.config.root, console)
    }

    /// Playlist path for one console (`<root>/console-<N>/stream.m3u8`).
    pub fn manifest_path(&self, console: u32) -> PathBuf {
        console_manifest_path_for(&self.inner.config.root, console)
    }

    /// True when the configured provider can expose independent consoles.
    ///
    /// Today only D-Bus does. A single-head provider keeps the active single
    /// HLS/WebRTC path and reports an `unsupported` per-console limitation.
    pub fn supports_independent_consoles(&self) -> bool {
        matches!(self.inner.factory.provider(), Some(VmConsoleBackend::Dbus))
    }

    /// Active console, or `0` when no outputs are advertised.
    pub async fn active_console(&self) -> u32 {
        self.inner.state.lock().await.selection.active_console
    }

    /// True when `console` is advertised by the current selection.
    pub async fn is_advertised(&self, console: u32) -> bool {
        self.inner
            .state
            .lock()
            .await
            .selection
            .outputs
            .iter()
            .any(|output| output.index == console)
    }

    /// Number of per-console pipelines currently starting/running.
    pub async fn running_pipeline_count(&self) -> usize {
        self.inner
            .state
            .lock()
            .await
            .entries
            .values()
            .filter(|entry| {
                entry
                    .pipeline
                    .as_ref()
                    .is_some_and(|pipeline| pipeline.is_running())
            })
            .count()
    }

    /// True when at least one per-console pipeline is starting/running.
    pub async fn has_running_pipelines(&self) -> bool {
        self.running_pipeline_count().await > 0
    }

    /// Reconcile the advertised consoles with the running pipelines.
    ///
    /// Called at startup and after every committed `/display/select`. The
    /// active console is always considered first; consoles removed from the
    /// selection are stopped, and new consoles start while capacity remains.
    pub async fn sync(&self, selection: &DisplayOutputSelection) {
        let mut state = self.inner.state.lock().await;
        state.selection = selection.clone();

        let provider = self.inner.factory.provider();
        if !matches!(provider, Some(VmConsoleBackend::Dbus)) {
            let removed: Vec<Entry> = state.entries.drain().map(|(_, entry)| entry).collect();
            state.limitation = Some(unsupported_message(provider));
            drop(state);
            stop_entries(removed).await;
            return;
        }

        let capturable: Vec<u32> = selection
            .outputs
            .iter()
            .filter(|output| output_is_capturable(output, provider))
            .map(|output| output.index)
            .collect();
        let mut notes = Vec::new();
        if capturable.len() < selection.outputs.len() {
            notes.push(format!(
                "{} advertised console(s) are not advertised as {} and do not get a \
                 per-console HLS pipeline",
                selection.outputs.len() - capturable.len(),
                VmConsoleBackend::Dbus
            ));
        }

        let mut desired = capturable;
        if let Some(position) = desired
            .iter()
            .position(|index| *index == selection.active_console)
        {
            let active = desired.remove(position);
            desired.insert(0, active);
        }
        let max = self.inner.config.max_pipelines;
        if desired.len() > max {
            notes.push(format!(
                "{} advertised consoles have a live capture source, but per-console HLS is \
                 bounded to {max} pipeline(s); request /stream/console-<N>/... to rotate a \
                 console into the bound",
                desired.len()
            ));
            desired.truncate(max);
        }
        let desired_set: HashSet<u32> = desired.iter().copied().collect();

        let removed: Vec<Entry> = {
            let stale: Vec<u32> = state
                .entries
                .keys()
                .copied()
                .filter(|index| !desired_set.contains(index))
                .collect();
            stale
                .into_iter()
                .filter_map(|index| state.entries.remove(&index))
                .collect()
        };
        for entry in removed {
            stop_entry(entry).await;
        }

        state.limitation = (!notes.is_empty()).then(|| notes.join("; "));

        for console in desired {
            let needs_start = state
                .entries
                .get(&console)
                .map(|entry| entry.pipeline.is_none())
                .unwrap_or(true);
            if !needs_start {
                if console == selection.active_console {
                    touch_entry(&mut state, console);
                }
                continue;
            }

            if state.entries.len() >= max {
                if let Some(victim) =
                    least_recently_used_non_active(&state, selection.active_console)
                {
                    if let Some(entry) = state.entries.remove(&victim) {
                        stop_entry(entry).await;
                    }
                }
            }

            let config = config_for_console(
                &self.inner.config.base,
                &self.inner.config.root,
                self.inner.config.audio_source_template.as_deref(),
                self.inner.config.audio_bitrate_kbps,
                console,
            );
            let result = match config {
                Ok(config) => self.inner.factory.start(console, config).await,
                Err(error) => Err(error),
            };
            let now = Instant::now();
            match result {
                Ok(pipeline) => {
                    state.entries.insert(
                        console,
                        Entry {
                            pipeline: Some(pipeline),
                            error: None,
                            last_used: now,
                        },
                    );
                }
                Err(error) => {
                    state.entries.insert(
                        console,
                        Entry {
                            pipeline: None,
                            error: Some(bounded(error)),
                            last_used: now,
                        },
                    );
                }
            }
        }
        touch_entry(&mut state, selection.active_console);
    }

    /// Mark a console as recently used, starting it if it was evicted/omitted.
    ///
    /// Returns true when a pipeline currently owns the console. A console that
    /// is not advertised returns false without starting anything.
    pub async fn touch(&self, console: u32) -> bool {
        let mut state = self.inner.state.lock().await;
        if !state
            .selection
            .outputs
            .iter()
            .any(|output| output.index == console)
        {
            return false;
        }
        let provider = self.inner.factory.provider();
        if !matches!(provider, Some(VmConsoleBackend::Dbus)) {
            return false;
        }
        if let Some(entry) = state.entries.get_mut(&console) {
            entry.last_used = Instant::now();
            return entry.pipeline.is_some();
        }

        let max = self.inner.config.max_pipelines;
        if state.entries.len() >= max {
            let active = state.selection.active_console;
            if let Some(victim) = least_recently_used_non_active(&state, active) {
                if let Some(entry) = state.entries.remove(&victim) {
                    stop_entry(entry).await;
                }
            } else {
                return false;
            }
        }

        let config = config_for_console(
            &self.inner.config.base,
            &self.inner.config.root,
            self.inner.config.audio_source_template.as_deref(),
            self.inner.config.audio_bitrate_kbps,
            console,
        );
        let result = match config {
            Ok(config) => self.inner.factory.start(console, config).await,
            Err(error) => Err(error),
        };
        let now = Instant::now();
        match result {
            Ok(pipeline) => {
                state.entries.insert(
                    console,
                    Entry {
                        pipeline: Some(pipeline),
                        error: None,
                        last_used: now,
                    },
                );
                true
            }
            Err(error) => {
                state.entries.insert(
                    console,
                    Entry {
                        pipeline: None,
                        error: Some(bounded(error)),
                        last_used: now,
                    },
                );
                false
            }
        }
    }

    /// Stop non-active pipelines idle for at least the configured timeout.
    ///
    /// Returns how many pipelines were stopped. A zero timeout disables this.
    pub async fn evict_idle(&self, now: Instant) -> usize {
        let timeout = self.inner.config.idle_timeout;
        if timeout.is_zero() {
            return 0;
        }
        let mut state = self.inner.state.lock().await;
        let active = state.selection.active_console;
        let idle: Vec<u32> = state
            .entries
            .iter()
            .filter(|(index, entry)| {
                **index != active && now.saturating_duration_since(entry.last_used) >= timeout
            })
            .map(|(index, _)| *index)
            .collect();
        let entries: Vec<Entry> = idle
            .into_iter()
            .filter_map(|index| state.entries.remove(&index))
            .collect();
        let count = entries.len();
        drop(state);
        stop_entries(entries).await;
        count
    }

    /// Stop one console pipeline without removing the console from the
    /// advertised set. Used by tests and future add/remove control surfaces.
    pub async fn stop_console(&self, console: u32) -> bool {
        let removed = self.inner.state.lock().await.entries.remove(&console);
        match removed {
            Some(entry) => {
                stop_entry(entry).await;
                true
            }
            None => false,
        }
    }

    /// Stop every pipeline. Called during node shutdown.
    pub async fn shutdown(&self) {
        let entries: Vec<Entry> = self
            .inner
            .state
            .lock()
            .await
            .entries
            .drain()
            .map(|(_, entry)| entry)
            .collect();
        stop_entries(entries).await;
    }

    /// Active console status in the shape `/api/v1/connection.hls` uses.
    pub async fn active_status(&self) -> HlsStatus {
        let state = self.inner.state.lock().await;
        if state.selection.outputs.is_empty() {
            return HlsStatus::not_configured();
        }
        let provider = self.inner.factory.provider();
        if !matches!(provider, Some(VmConsoleBackend::Dbus)) {
            return HlsStatus::failed(unsupported_message(provider));
        }
        let active = state.selection.active_console;
        match state.entries.get(&active) {
            Some(entry) => match entry.pipeline.as_ref() {
                Some(pipeline) => pipeline.status(),
                None => HlsStatus::failed(entry.error.clone().unwrap_or_else(|| {
                    format!("per-console HLS for Console_{active} is not running")
                })),
            },
            None => HlsStatus::failed(format!(
                "per-console HLS for the active Console_{active} is not running"
            )),
        }
    }

    /// Status for every advertised console.
    pub async fn status(&self) -> MultiConsoleHlsStatus {
        let state = self.inner.state.lock().await;
        let provider = self.inner.factory.provider();
        let supported = matches!(provider, Some(VmConsoleBackend::Dbus));
        let active = state.selection.active_console;
        let mut consoles = Vec::with_capacity(state.selection.outputs.len());

        for output in &state.selection.outputs {
            let capturable = supported && output_is_capturable(output, provider);
            let entry = state.entries.get(&output.index);
            let intent = self.console_audio(output.index);
            let (status, error, manifest_path, encoder, bitrate_kbps) = if !capturable {
                (
                    "unsupported".to_owned(),
                    Some(unsupported_message(provider)),
                    None,
                    None,
                    None,
                )
            } else if let Some(entry) = entry {
                match entry.pipeline.as_ref() {
                    Some(pipeline) => {
                        let status = pipeline.status();
                        (
                            status.status_name().to_owned(),
                            status.error(),
                            Some(pipeline.manifest_path()),
                            Some(pipeline.encoder().ffmpeg_name().to_owned()),
                            Some(pipeline.bitrate_kbps()),
                        )
                    }
                    None => (
                        "failed".to_owned(),
                        entry.error.clone().or_else(|| {
                            Some(format!(
                                "per-console HLS for Console_{} is not running",
                                output.index
                            ))
                        }),
                        None,
                        None,
                        None,
                    ),
                }
            } else {
                (
                    "not-started".to_owned(),
                    Some(
                        "not started because the per-console HLS bound was reached; request \
                         /stream/console-<N>/... to rotate it in"
                            .to_owned(),
                    ),
                    None,
                    None,
                    None,
                )
            };
            let (audio_configured, audio_source, audio_encoder) =
                match entry.and_then(|entry| entry.pipeline.as_ref()) {
                    Some(pipeline) => (
                        pipeline.audio_configured(),
                        pipeline.audio_source(),
                        pipeline.audio_encoder(),
                    ),
                    None => match intent {
                        Some(audio) => {
                            let encoder = audio.encoder().to_owned();
                            (true, Some(audio.source), Some(encoder))
                        }
                        None => (false, None, None),
                    },
                };
            let output_dir = console_dir_for(&self.inner.config.root, output.index);
            consoles.push(ConsoleHlsStreamStatus {
                console: output.index,
                active: output.index == active,
                status,
                error,
                encoder,
                bitrate_kbps,
                audio_configured,
                audio_source,
                audio_encoder,
                playlist: manifest_path
                    .is_some()
                    .then(|| format!("/stream/console-{}/stream.m3u8", output.index)),
                manifest_path: manifest_path.map(|path| path.display().to_string()),
                output_dir: Some(output_dir.display().to_string()),
            });
        }

        MultiConsoleHlsStatus {
            enabled: true,
            provider: provider.map(|provider| provider.as_str().to_owned()),
            max_pipelines: self.inner.config.max_pipelines,
            idle_timeout_seconds: self.inner.config.idle_timeout.as_secs(),
            audio_configured: self.audio_configured(),
            audio_source_template: self.inner.config.audio_source_template.clone(),
            audio_encoder: self.audio_encoder().map(str::to_owned),
            active_console: active,
            limitation: state.limitation.clone(),
            consoles,
        }
    }

    /// Status for one console, when it is advertised.
    pub async fn status_for(&self, console: u32) -> Option<ConsoleHlsStreamStatus> {
        self.status()
            .await
            .consoles
            .into_iter()
            .find(|entry| entry.console == console)
    }

    /// Apply one encoder/bitrate to every running per-console pipeline, plus any
    /// extra pipeline supplied by the caller (the active single-HLS path).
    ///
    /// Fan-out is serialized under the manager lock and bounded by the running
    /// entry set (itself bounded by `max_pipelines`). If a pipeline fails, the
    /// already-restarted pipelines are rolled back to their previous encoder
    /// and bitrate; `applied` stays false even when some pipelines briefly
    /// accepted the new encoder.
    pub async fn apply_codec(
        &self,
        encoder: HlsEncoder,
        bitrate_kbps: Option<u32>,
        allow_software_fallback: bool,
        extras: Vec<CodecFanoutTarget>,
    ) -> MultiConsoleCodecOutcome {
        let state = self.inner.state.lock().await;
        let active = state.selection.active_console;

        let mut targets: Vec<CodecFanoutTarget> = extras
            .into_iter()
            .filter(|target| target.pipeline.is_running())
            .collect();
        let mut per_console: Vec<CodecFanoutTarget> = state
            .entries
            .iter()
            .filter_map(|(console, entry)| {
                let pipeline = entry.pipeline.as_ref()?;
                pipeline.is_running().then(|| CodecFanoutTarget {
                    id: format!("console-{console}"),
                    kind: "per-console-hls",
                    console: Some(*console),
                    active: *console == active,
                    pipeline: pipeline.clone(),
                })
            })
            .collect();
        per_console.sort_by_key(|target| (target.console != Some(active), target.console));
        targets.extend(per_console);

        let targeted = targets.len();
        if targeted == 0 {
            return MultiConsoleCodecOutcome {
                rolled_back: true,
                ..MultiConsoleCodecOutcome::default()
            };
        }

        // Snapshot the previous configuration before the first restart so a
        // mid-fan-out failure can restore every pipeline that moved.
        let previous: Vec<(HlsEncoder, u32)> = targets
            .iter()
            .map(|target| (target.pipeline.encoder(), target.pipeline.bitrate_kbps()))
            .collect();
        let requested = encoder.ffmpeg_name().to_owned();
        let mut results: Vec<Option<CodecFanoutPipelineResult>> = vec![None; targeted];
        let mut restarted: Vec<usize> = Vec::new();
        let mut applied_encoders: Vec<HlsEncoder> = Vec::new();
        let mut failure: Option<ConsoleHlsRestartError> = None;
        let mut unavailable = false;

        for (index, target) in targets.iter().enumerate() {
            match target
                .pipeline
                .restart_with_encoder(encoder, bitrate_kbps, allow_software_fallback)
                .await
            {
                Ok(restart) => {
                    let fallback = restart.fallback.is_some();
                    applied_encoders.push(restart.applied_encoder);
                    restarted.push(index);
                    results[index] = Some(CodecFanoutPipelineResult {
                        id: target.id.clone(),
                        kind: target.kind.to_owned(),
                        console: target.console,
                        active: target.active,
                        status: if fallback { "fallback" } else { "applied" }.to_owned(),
                        encoder: Some(restart.applied_encoder.ffmpeg_name().to_owned()),
                        requested_encoder: Some(requested.clone()),
                        fallback,
                        error: None,
                    });
                }
                Err(error) => {
                    unavailable = error.unavailable;
                    results[index] = Some(CodecFanoutPipelineResult {
                        id: target.id.clone(),
                        kind: target.kind.to_owned(),
                        console: target.console,
                        active: target.active,
                        status: "failed".to_owned(),
                        encoder: Some(target.pipeline.encoder().ffmpeg_name().to_owned()),
                        requested_encoder: Some(requested.clone()),
                        fallback: false,
                        error: Some(error.message.clone()),
                    });
                    failure = Some(error);
                    break;
                }
            }
        }

        for (index, target) in targets.iter().enumerate() {
            if results[index].is_some() {
                continue;
            }
            results[index] = Some(CodecFanoutPipelineResult {
                id: target.id.clone(),
                kind: target.kind.to_owned(),
                console: target.console,
                active: target.active,
                status: "not-attempted".to_owned(),
                encoder: Some(target.pipeline.encoder().ffmpeg_name().to_owned()),
                requested_encoder: Some(requested.clone()),
                fallback: false,
                error: None,
            });
        }

        let mut outcome = MultiConsoleCodecOutcome {
            targeted,
            unavailable,
            error: failure.as_ref().map(|error| bounded(error.message.clone())),
            ..MultiConsoleCodecOutcome::default()
        };
        if let Some(failure_error) = failure {
            outcome.failed = targets
                .iter()
                .zip(results.iter())
                .filter(|(_, result)| {
                    result
                        .as_ref()
                        .is_some_and(|result| result.status == "failed")
                })
                .map(|(target, _)| target.id.clone())
                .collect();
            // Restore already-restarted pipelines in reverse order. A failed
            // restore is reported, never hidden as success.
            for index in restarted.into_iter().rev() {
                let target = &targets[index];
                let (previous_encoder, previous_bitrate) = previous[index];
                match target
                    .pipeline
                    .restart_with_encoder(previous_encoder, Some(previous_bitrate), false)
                    .await
                {
                    Ok(restart) => {
                        if let Some(result) = results[index].as_mut() {
                            result.status = "rolled-back".to_owned();
                            result.encoder = Some(restart.applied_encoder.ffmpeg_name().to_owned());
                            result.fallback = false;
                        }
                    }
                    Err(error) => {
                        outcome.rollback_failed.push(target.id.clone());
                        if let Some(result) = results[index].as_mut() {
                            result.status = "rollback-failed".to_owned();
                            result.error = Some(bounded(format!(
                                "{}; rollback to `{}` failed: {}",
                                failure_error.message,
                                previous_encoder.ffmpeg_name(),
                                error.message
                            )));
                        }
                    }
                }
            }
            outcome.rolled_back = outcome.rollback_failed.is_empty();
        } else {
            outcome.fallback = results.iter().flatten().any(|result| result.fallback);
            outcome.applied = results
                .iter()
                .flatten()
                .all(|result| result.status == "applied");
            let common = applied_encoders.first().copied();
            if common.is_some()
                && applied_encoders
                    .iter()
                    .all(|encoder| Some(*encoder) == common)
            {
                outcome.applied_encoder = common;
            }
        }
        outcome.pipelines = results.into_iter().flatten().collect();
        outcome
    }
}

#[async_trait]
impl ConsoleSelectionObserver for MultiConsoleHls {
    async fn on_selection(&self, selection: &DisplayOutputSelection) {
        self.sync(selection).await;
    }
}

/// Build the unauthenticated per-console HLS file service.
///
/// `/stream/{file}` follows the active console; `/stream/console-{N}/{file}`
/// addresses one advertised console. Files are read from
/// `<root>/console-<N>/` only, and a path segment containing a separator or a
/// parent component is a typed 404.
pub fn stream_router(manager: MultiConsoleHls) -> Router {
    Router::new()
        .route("/stream/:file", get(active_stream))
        .route("/stream/:console/:file", get(console_stream))
        .with_state(manager)
}

async fn active_stream(
    State(manager): State<MultiConsoleHls>,
    AxumPath(file): AxumPath<String>,
) -> Response {
    if manager
        .inner
        .state
        .lock()
        .await
        .selection
        .outputs
        .is_empty()
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    let console = manager.active_console().await;
    serve_file(&manager, console, &file).await
}

async fn console_stream(
    State(manager): State<MultiConsoleHls>,
    AxumPath((console, file)): AxumPath<(String, String)>,
) -> Response {
    let Some(console) = console
        .strip_prefix("console-")
        .and_then(|index| index.parse::<u32>().ok())
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    serve_file(&manager, console, &file).await
}

async fn serve_file(manager: &MultiConsoleHls, console: u32, file: &str) -> Response {
    if !valid_file_name(file) {
        return StatusCode::NOT_FOUND.into_response();
    }
    if !manager.is_advertised(console).await {
        return StatusCode::NOT_FOUND.into_response();
    }
    let running = manager.touch(console).await;
    let path = manager.console_dir(console).join(file);
    match read_hls_file(&path).await {
        Ok(bytes) => (
            [
                (header::CONTENT_TYPE, content_type(file)),
                (header::CACHE_CONTROL, "no-store"),
            ],
            bytes,
        )
            .into_response(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if !running && file.ends_with(".m3u8") {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    [(header::RETRY_AFTER, "1")],
                    format!("per-console HLS for Console_{console} is not ready"),
                )
                    .into_response()
            } else {
                StatusCode::NOT_FOUND.into_response()
            }
        }
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "reading the per-console HLS file failed",
        )
            .into_response(),
    }
}

async fn read_hls_file(path: &Path) -> std::io::Result<Vec<u8>> {
    let file = tokio::fs::File::open(path).await?;
    let mut bytes = Vec::new();
    file.take(MAX_CONSOLE_HLS_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() as u64 > MAX_CONSOLE_HLS_FILE_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "per-console HLS file exceeds size limit",
        ));
    }
    Ok(bytes)
}

fn valid_file_name(file: &str) -> bool {
    // Keep the read below rooted in the console directory, including on
    // platforms where a backslash is a path separator.
    !file.is_empty()
        && file != "."
        && file != ".."
        && !file.contains('/')
        && !file.contains('\\')
        && !file.contains('\0')
        && !file.bytes().any(|byte| byte.is_ascii_control())
}

fn content_type(file: &str) -> &'static str {
    if file.ends_with(".m3u8") {
        "application/vnd.apple.mpegurl"
    } else if file.ends_with(".ts") {
        "video/mp2t"
    } else {
        "application/octet-stream"
    }
}

/// Largest accepted per-console audio source/template length.
const MAX_AUDIO_SOURCE_CHARS: usize = 256;

/// Validate a per-console HLS audio monitor template.
///
/// Expands console `0` and the largest possible console index so a template
/// that is valid early but over-long later is rejected at startup.
pub fn validate_audio_source_template(template: &str) -> Result<(), String> {
    expand_audio_source_template(template, 0)?;
    expand_audio_source_template(template, MAX_VM_CONSOLES - 1)?;
    Ok(())
}

/// Expand `{console}`/`{index}` in a per-console HLS audio monitor template.
pub fn expand_audio_source_template(template: &str, console: u32) -> Result<String, String> {
    if template.trim().is_empty() {
        return Err("the per-console HLS audio source template must not be empty".to_owned());
    }
    if template.chars().count() > MAX_AUDIO_SOURCE_CHARS {
        return Err(format!(
            "the per-console HLS audio source template must be at most \
             {MAX_AUDIO_SOURCE_CHARS} characters"
        ));
    }
    if template.chars().any(char::is_control) {
        return Err(
            "the per-console HLS audio source template must not contain control characters"
                .to_owned(),
        );
    }
    let index = console.to_string();
    let source = template
        .replace("{console}", &index)
        .replace("{index}", &index);
    if source.trim().is_empty() {
        return Err(format!(
            "the per-console HLS audio source for Console_{console} must not be empty or \
             whitespace"
        ));
    }
    if source.chars().count() > MAX_AUDIO_SOURCE_CHARS {
        return Err(format!(
            "the per-console HLS audio source for Console_{console} must be at most \
             {MAX_AUDIO_SOURCE_CHARS} characters"
        ));
    }
    if source.chars().any(char::is_control) {
        return Err(format!(
            "the per-console HLS audio source for Console_{console} must not contain control \
             characters"
        ));
    }
    if source.contains('{') || source.contains('}') {
        return Err(format!(
            "the per-console HLS audio source template for Console_{console} contains an \
             unknown placeholder; only {{console}} and {{index}} are supported"
        ));
    }
    Ok(source)
}

/// Build the base configuration for one console, applying the audio template.
fn config_for_console(
    base: &HlsConfig,
    root: &Path,
    template: Option<&str>,
    audio_bitrate_kbps: u32,
    console: u32,
) -> Result<HlsConfig, String> {
    let mut config = base.clone();
    config.output_dir = console_dir_for(root, console);
    if let Some(template) = template {
        let source = expand_audio_source_template(template, console)?;
        let bitrate_kbps = base
            .audio
            .as_ref()
            .map(|audio| audio.bitrate_kbps)
            .unwrap_or(audio_bitrate_kbps);
        config.audio = Some(HlsAudioConfig::new(source, bitrate_kbps));
    }
    Ok(config)
}

fn console_dir_for(root: &Path, console: u32) -> PathBuf {
    root.join(format!("console-{console}"))
}

fn console_manifest_path_for(root: &Path, console: u32) -> PathBuf {
    console_dir_for(root, console).join("stream.m3u8")
}

fn output_is_capturable(output: &DisplayOutput, provider: Option<VmConsoleBackend>) -> bool {
    match provider {
        Some(provider) => {
            output.source_type.is_empty()
                || output.source_type.eq_ignore_ascii_case(provider.as_str())
        }
        None => false,
    }
}

fn unsupported_message(provider: Option<VmConsoleBackend>) -> String {
    match provider {
        Some(provider) => format!(
            "the {} capture provider exposes one default console and cannot run independent \
             per-console HLS pipelines; use the single --hls stream and POST /display/select",
            provider.as_str()
        ),
        None => "no capture provider is configured, so per-console HLS cannot start".to_owned(),
    }
}

fn touch_entry(state: &mut ManagerState, console: u32) {
    if let Some(entry) = state.entries.get_mut(&console) {
        entry.last_used = Instant::now();
    }
}

fn least_recently_used_non_active(state: &ManagerState, active: u32) -> Option<u32> {
    state
        .entries
        .iter()
        .filter(|(index, _)| **index != active)
        .min_by_key(|(_, entry)| entry.last_used)
        .map(|(index, _)| *index)
}

async fn stop_entries(entries: Vec<Entry>) {
    for entry in entries {
        stop_entry(entry).await;
    }
}

async fn stop_entry(entry: Entry) {
    if let Some(pipeline) = entry.pipeline {
        let _ = pipeline.stop().await;
    }
}

fn bounded(message: String) -> String {
    if message.chars().count() <= MAX_STATUS_ERROR_CHARS {
        return message;
    }
    let mut truncated: String = message.chars().take(MAX_STATUS_ERROR_CHARS).collect();
    truncated.push('…');
    truncated
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex as StdMutex;

    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let serial = COUNTER.fetch_add(1, Ordering::Relaxed);
        let directory = std::env::temp_dir().join(format!(
            "ozma-multi-hls-{label}-{}-{serial}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).expect("create test directory");
        directory
    }

    fn output(index: u32, source: &str) -> DisplayOutput {
        DisplayOutput {
            index,
            name: format!("Console_{index}"),
            source_type: source.to_owned(),
            capture_source_id: String::new(),
            width: 640,
            height: 480,
            primary: index == 0,
        }
    }

    fn selection(active: u32, indexes: &[u32], source: &str) -> DisplayOutputSelection {
        DisplayOutputSelection {
            outputs: indexes.iter().map(|index| output(*index, source)).collect(),
            active_console: active,
            limitation: None,
        }
    }

    struct FakePipeline {
        console: u32,
        manifest: PathBuf,
        running: Arc<AtomicBool>,
        stopped: Arc<StdMutex<Vec<u32>>>,
        encoder: StdMutex<HlsEncoder>,
        bitrate_kbps: StdMutex<u32>,
        audio: Option<HlsAudioConfig>,
        fail_restart: Arc<StdMutex<HashSet<(u32, HlsEncoder)>>>,
        restarts: Arc<StdMutex<Vec<(u32, HlsEncoder, u32)>>>,
    }

    #[async_trait]
    impl ConsoleHlsPipeline for FakePipeline {
        fn status(&self) -> HlsStatus {
            if self.running.load(Ordering::SeqCst) {
                HlsStatus::running(self.manifest.clone())
            } else {
                HlsStatus::failed("fake pipeline stopped")
            }
        }

        fn is_running(&self) -> bool {
            self.running.load(Ordering::SeqCst)
        }

        fn encoder(&self) -> HlsEncoder {
            *self.encoder.lock().expect("encoder")
        }

        fn bitrate_kbps(&self) -> u32 {
            *self.bitrate_kbps.lock().expect("bitrate")
        }

        fn audio_configured(&self) -> bool {
            self.audio.is_some()
        }

        fn audio_source(&self) -> Option<String> {
            self.audio.as_ref().map(|audio| audio.source.clone())
        }

        fn audio_encoder(&self) -> Option<String> {
            self.audio.as_ref().map(|audio| audio.encoder().to_owned())
        }

        async fn stop(&self) -> Result<(), String> {
            self.running.store(false, Ordering::SeqCst);
            self.stopped.lock().expect("stops").push(self.console);
            Ok(())
        }

        async fn restart_with_encoder(
            &self,
            encoder: HlsEncoder,
            bitrate_kbps: Option<u32>,
            _allow_software_fallback: bool,
        ) -> Result<HlsRestartOutcome, ConsoleHlsRestartError> {
            if self
                .fail_restart
                .lock()
                .expect("fail restart")
                .contains(&(self.console, encoder))
            {
                return Err(ConsoleHlsRestartError::new(
                    format!(
                        "fake encoder `{}` for Console_{} failed",
                        encoder.ffmpeg_name(),
                        self.console
                    ),
                    encoder.is_hardware(),
                ));
            }
            *self.encoder.lock().expect("encoder") = encoder;
            let bitrate = bitrate_kbps.unwrap_or_else(|| self.bitrate_kbps());
            *self.bitrate_kbps.lock().expect("bitrate") = bitrate;
            self.restarts
                .lock()
                .expect("restarts")
                .push((self.console, encoder, bitrate));
            Ok(HlsRestartOutcome {
                status: HlsStatus::running(self.manifest.clone()),
                requested_encoder: encoder,
                applied_encoder: encoder,
                fallback: None,
            })
        }

        fn manifest_path(&self) -> PathBuf {
            self.manifest.clone()
        }
    }

    struct FakeFactory {
        provider: Option<VmConsoleBackend>,
        started: Arc<StdMutex<Vec<u32>>>,
        stopped: Arc<StdMutex<Vec<u32>>>,
        fail: Arc<StdMutex<HashSet<u32>>>,
        fail_restart: Arc<StdMutex<HashSet<(u32, HlsEncoder)>>>,
        restarts: Arc<StdMutex<Vec<(u32, HlsEncoder, u32)>>>,
    }

    impl FakeFactory {
        fn new(provider: Option<VmConsoleBackend>) -> Self {
            Self {
                provider,
                started: Arc::new(StdMutex::new(Vec::new())),
                stopped: Arc::new(StdMutex::new(Vec::new())),
                fail: Arc::new(StdMutex::new(HashSet::new())),
                fail_restart: Arc::new(StdMutex::new(HashSet::new())),
                restarts: Arc::new(StdMutex::new(Vec::new())),
            }
        }

        fn started(&self) -> Vec<u32> {
            self.started.lock().expect("started").clone()
        }

        fn stopped(&self) -> Vec<u32> {
            self.stopped.lock().expect("stopped").clone()
        }

        fn fail_restart(&self, console: u32, encoder: HlsEncoder) {
            self.fail_restart
                .lock()
                .expect("fail restart")
                .insert((console, encoder));
        }

        fn restarts(&self) -> Vec<(u32, HlsEncoder, u32)> {
            self.restarts.lock().expect("restarts").clone()
        }
    }

    #[async_trait]
    impl ConsoleHlsFactory for FakeFactory {
        fn provider(&self) -> Option<VmConsoleBackend> {
            self.provider
        }

        async fn start(
            &self,
            console: u32,
            config: HlsConfig,
        ) -> Result<Arc<dyn ConsoleHlsPipeline>, String> {
            if self.fail.lock().expect("fail").contains(&console) {
                return Err(format!("fake encoder for Console_{console} failed"));
            }
            std::fs::create_dir_all(&config.output_dir).expect("output dir");
            let manifest = config.manifest_path();
            std::fs::write(&manifest, "#EXTM3U\n#EXT-X-VERSION:3\n").expect("manifest");
            self.started.lock().expect("started").push(console);
            Ok(Arc::new(FakePipeline {
                console,
                manifest,
                running: Arc::new(AtomicBool::new(true)),
                stopped: self.stopped.clone(),
                encoder: StdMutex::new(config.video_encoder),
                bitrate_kbps: StdMutex::new(config.bitrate_kbps),
                audio: config.audio,
                fail_restart: self.fail_restart.clone(),
                restarts: self.restarts.clone(),
            }))
        }
    }

    fn manager(
        factory: Arc<FakeFactory>,
        root: &Path,
        max: usize,
        idle: Duration,
    ) -> MultiConsoleHls {
        MultiConsoleHls::new(
            factory,
            MultiConsoleHlsConfig {
                max_pipelines: max,
                idle_timeout: idle,
                root: root.to_path_buf(),
                base: HlsConfig {
                    output_dir: root.to_path_buf(),
                    ..HlsConfig::default()
                },
                audio_source_template: None,
                audio_bitrate_kbps: DEFAULT_AUDIO_BITRATE_KBPS,
            },
        )
    }

    #[tokio::test]
    async fn starts_two_independent_console_pipelines() {
        let root = temp_dir("two");
        let factory = Arc::new(FakeFactory::new(Some(VmConsoleBackend::Dbus)));
        let manager = manager(factory.clone(), &root, 2, Duration::ZERO);
        manager.sync(&selection(0, &[0, 1], "dbus")).await;

        assert_eq!(factory.started(), vec![0, 1]);
        let status = manager.status().await;
        assert_eq!(status.consoles.len(), 2);
        assert_eq!(status.active_console, 0);
        assert_eq!(status.consoles[0].status, "running");
        assert_eq!(status.consoles[1].status, "running");
        assert!(status.consoles[0].active);
        assert!(!status.consoles[1].active);
        assert_eq!(
            status.consoles[1].playlist.as_deref(),
            Some("/stream/console-1/stream.m3u8")
        );
        assert_ne!(
            status.consoles[0].output_dir, status.consoles[1].output_dir,
            "each console writes to its own directory"
        );
        assert!(manager.manifest_path(1).ends_with("console-1/stream.m3u8"));
    }

    #[tokio::test]
    async fn pipeline_bound_rotates_in_the_requested_console() {
        let root = temp_dir("bound");
        let factory = Arc::new(FakeFactory::new(Some(VmConsoleBackend::Dbus)));
        let manager = manager(factory.clone(), &root, 2, Duration::ZERO);
        manager.sync(&selection(0, &[0, 1, 2], "dbus")).await;

        assert_eq!(factory.started(), vec![0, 1]);
        let status = manager.status().await;
        assert!(status
            .limitation
            .as_deref()
            .is_some_and(|note| note.contains("bounded to 2")));
        assert_eq!(status.consoles[2].status, "not-started");

        assert!(manager.touch(2).await);
        assert_eq!(factory.started(), vec![0, 1, 2]);
        assert!(
            factory.stopped().contains(&1),
            "LRU non-active console is rotated out"
        );
        assert!(
            !factory.stopped().contains(&0),
            "active console is never evicted"
        );
        assert_eq!(manager.status().await.consoles[2].status, "running");
    }

    #[tokio::test]
    async fn single_head_provider_starts_nothing_and_reports_the_typed_limitation() {
        let root = temp_dir("single");
        let factory = Arc::new(FakeFactory::new(Some(VmConsoleBackend::Qmp)));
        let manager = manager(factory.clone(), &root, 2, Duration::ZERO);
        manager.sync(&selection(0, &[0, 1], "qmp")).await;

        assert!(factory.started().is_empty());
        let status = manager.status().await;
        assert!(status
            .limitation
            .as_deref()
            .is_some_and(|note| note.contains("one default console")));
        assert!(status
            .consoles
            .iter()
            .all(|console| console.status == "unsupported"));
        assert!(!manager.touch(1).await);
        assert!(factory.started().is_empty());
    }

    #[tokio::test]
    async fn console_removal_and_shutdown_stop_only_the_affected_pipelines() {
        let root = temp_dir("remove");
        let factory = Arc::new(FakeFactory::new(Some(VmConsoleBackend::Dbus)));
        let manager = manager(factory.clone(), &root, 2, Duration::ZERO);
        manager.sync(&selection(0, &[0, 1], "dbus")).await;
        assert_eq!(factory.started(), vec![0, 1]);

        manager.sync(&selection(0, &[0], "dbus")).await;
        assert_eq!(factory.stopped(), vec![1]);

        manager.shutdown().await;
        assert_eq!(factory.stopped(), vec![1, 0]);
    }

    #[tokio::test]
    async fn active_selection_does_not_restart_independent_pipelines() {
        let root = temp_dir("active");
        let factory = Arc::new(FakeFactory::new(Some(VmConsoleBackend::Dbus)));
        let manager = manager(factory.clone(), &root, 2, Duration::ZERO);
        manager.sync(&selection(0, &[0, 1], "dbus")).await;
        manager.sync(&selection(1, &[0, 1], "dbus")).await;

        assert_eq!(factory.started(), vec![0, 1], "no console was restarted");
        assert!(factory.stopped().is_empty());
        let status = manager.status().await;
        assert_eq!(status.active_console, 1);
        assert!(!status.consoles[0].active);
        assert!(status.consoles[1].active);
    }

    #[tokio::test]
    async fn idle_eviction_keeps_the_active_console() {
        let root = temp_dir("idle");
        let factory = Arc::new(FakeFactory::new(Some(VmConsoleBackend::Dbus)));
        let manager = manager(factory.clone(), &root, 2, Duration::from_secs(1));
        manager.sync(&selection(0, &[0, 1], "dbus")).await;

        let evicted = manager
            .evict_idle(Instant::now() + Duration::from_secs(2))
            .await;
        assert_eq!(evicted, 1);
        assert_eq!(factory.stopped(), vec![1]);
        let status = manager.status().await;
        assert_eq!(status.consoles[0].status, "running");
        assert_eq!(status.consoles[1].status, "not-started");
    }

    #[tokio::test]
    async fn start_failure_is_reported_per_console() {
        let root = temp_dir("failure");
        let factory = Arc::new(FakeFactory::new(Some(VmConsoleBackend::Dbus)));
        factory.fail.lock().expect("fail").insert(1);
        let manager = manager(factory.clone(), &root, 2, Duration::ZERO);
        manager.sync(&selection(0, &[0, 1], "dbus")).await;

        let status = manager.status().await;
        assert_eq!(status.consoles[0].status, "running");
        assert_eq!(status.consoles[1].status, "failed");
        assert!(status.consoles[1]
            .error
            .as_deref()
            .is_some_and(|error| error.contains("fake encoder")));
    }

    #[tokio::test]
    async fn stream_router_serves_active_and_per_console_playlists() {
        let root = temp_dir("router");
        let factory = Arc::new(FakeFactory::new(Some(VmConsoleBackend::Dbus)));
        let manager = manager(factory, &root, 2, Duration::ZERO);
        manager.sync(&selection(0, &[0, 1], "dbus")).await;
        std::fs::write(manager.console_dir(0).join("stream.m3u8"), "active").unwrap();
        std::fs::write(manager.console_dir(1).join("stream.m3u8"), "other").unwrap();

        let app = stream_router(manager.clone());
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/stream/stream.m3u8")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap(),
            "active"
        );

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/stream/console-1/stream.m3u8")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap(),
            "other"
        );

        for uri in [
            "/stream/console-9/stream.m3u8",
            "/stream/console-1/../console-0/stream.m3u8",
        ] {
            let response = app
                .clone()
                .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{uri}");
        }
    }

    #[tokio::test]
    async fn stream_router_rejects_oversized_hls_files() {
        let root = temp_dir("oversized-file");
        let factory = Arc::new(FakeFactory::new(Some(VmConsoleBackend::Dbus)));
        let manager = manager(factory, &root, 1, Duration::ZERO);
        manager.sync(&selection(0, &[0], "dbus")).await;
        let path = manager.console_dir(0).join("stream.m3u8");
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(MAX_CONSOLE_HLS_FILE_BYTES + 1).unwrap();

        let response = stream_router(manager)
            .oneshot(
                Request::builder()
                    .uri("/stream/stream.m3u8")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[test]
    fn hls_file_names_are_single_non_control_path_components() {
        for file in ["", ".", "..", "../secret", r"..\secret", "stream\n.m3u8"] {
            assert!(
                !valid_file_name(file),
                "unsafe HLS filename accepted: {file:?}"
            );
        }
        for file in ["stream.m3u8", "seg_00001.ts"] {
            assert!(
                valid_file_name(file),
                "valid HLS filename rejected: {file:?}"
            );
        }
    }

    #[tokio::test]
    async fn codec_fanout_applies_every_running_pipeline_and_reports_encoders() {
        let root = temp_dir("codec-all");
        let factory = Arc::new(FakeFactory::new(Some(VmConsoleBackend::Dbus)));
        let manager = manager(factory.clone(), &root, 2, Duration::ZERO);
        manager.sync(&selection(0, &[0, 1], "dbus")).await;

        let outcome = manager
            .apply_codec(HlsEncoder::Hevc, Some(2_000), false, Vec::new())
            .await;
        assert!(outcome.applied, "{outcome:?}");
        assert!(!outcome.partial());
        assert_eq!(outcome.targeted, 2);
        assert_eq!(outcome.applied_encoder, Some(HlsEncoder::Hevc));
        assert!(outcome.failed.is_empty());
        assert!(outcome.rollback_failed.is_empty());
        assert_eq!(
            outcome
                .pipelines
                .iter()
                .map(|pipeline| pipeline.status.as_str())
                .collect::<Vec<_>>(),
            vec!["applied", "applied"]
        );
        assert_eq!(
            factory.restarts(),
            vec![(0, HlsEncoder::Hevc, 2_000), (1, HlsEncoder::Hevc, 2_000)]
        );

        let status = manager.status().await;
        assert_eq!(status.consoles[0].encoder.as_deref(), Some("libx265"));
        assert_eq!(status.consoles[1].encoder.as_deref(), Some("libx265"));
        assert_eq!(status.consoles[1].bitrate_kbps, Some(2_000));
    }

    #[tokio::test]
    async fn codec_fanout_rolls_back_already_restarted_pipelines_on_one_failure() {
        let root = temp_dir("codec-rollback");
        let factory = Arc::new(FakeFactory::new(Some(VmConsoleBackend::Dbus)));
        let manager = manager(factory.clone(), &root, 2, Duration::ZERO);
        manager.sync(&selection(0, &[0, 1], "dbus")).await;
        factory.fail_restart(1, HlsEncoder::Hevc);

        let outcome = manager
            .apply_codec(HlsEncoder::Hevc, Some(2_000), false, Vec::new())
            .await;
        assert!(!outcome.applied, "{outcome:?}");
        assert!(outcome.rolled_back, "{outcome:?}");
        assert_eq!(outcome.failed, vec!["console-1"]);
        assert!(outcome.rollback_failed.is_empty());
        assert_eq!(outcome.pipelines[0].status, "rolled-back");
        assert_eq!(outcome.pipelines[1].status, "failed");
        assert_eq!(
            factory.restarts(),
            vec![(0, HlsEncoder::Hevc, 2_000), (0, HlsEncoder::H264, 4_000)]
        );
        let status = manager.status().await;
        assert_eq!(status.consoles[0].encoder.as_deref(), Some("libx264"));
        assert_eq!(status.consoles[1].encoder.as_deref(), Some("libx264"));
    }

    #[tokio::test]
    async fn codec_fanout_reports_a_failed_rollback_without_claiming_success() {
        let root = temp_dir("codec-rollback-failed");
        let factory = Arc::new(FakeFactory::new(Some(VmConsoleBackend::Dbus)));
        let manager = manager(factory.clone(), &root, 2, Duration::ZERO);
        manager.sync(&selection(0, &[0, 1], "dbus")).await;
        factory.fail_restart(1, HlsEncoder::Hevc);
        factory.fail_restart(0, HlsEncoder::H264);

        let outcome = manager
            .apply_codec(HlsEncoder::Hevc, Some(2_000), false, Vec::new())
            .await;
        assert!(!outcome.applied, "{outcome:?}");
        assert!(!outcome.rolled_back, "{outcome:?}");
        assert_eq!(outcome.failed, vec!["console-1"]);
        assert_eq!(outcome.rollback_failed, vec!["console-0"]);
        assert_eq!(outcome.pipelines[0].status, "rollback-failed");
        assert_eq!(outcome.pipelines[1].status, "failed");
        assert!(outcome.pipelines[0]
            .error
            .as_deref()
            .is_some_and(|error| error.contains("rollback")));
    }

    #[tokio::test]
    async fn codec_fanout_with_no_running_pipelines_targets_nothing() {
        let root = temp_dir("codec-empty");
        let factory = Arc::new(FakeFactory::new(Some(VmConsoleBackend::Dbus)));
        let manager = manager(factory.clone(), &root, 2, Duration::ZERO);

        let outcome = manager
            .apply_codec(HlsEncoder::Hevc, Some(2_000), false, Vec::new())
            .await;
        assert_eq!(outcome.targeted, 0);
        assert!(!outcome.applied);
        assert!(outcome.pipelines.is_empty());
        assert!(factory.restarts().is_empty());
    }

    #[tokio::test]
    async fn codec_fanout_applies_to_the_active_console_only() {
        let root = temp_dir("codec-active");
        let factory = Arc::new(FakeFactory::new(Some(VmConsoleBackend::Dbus)));
        let manager = manager(factory.clone(), &root, 2, Duration::ZERO);
        manager.sync(&selection(0, &[0], "dbus")).await;

        let outcome = manager
            .apply_codec(HlsEncoder::Hevc, Some(2_000), false, Vec::new())
            .await;
        assert!(outcome.applied, "{outcome:?}");
        assert_eq!(outcome.targeted, 1);
        assert!(outcome.pipelines[0].active);
        assert_eq!(outcome.pipelines[0].id, "console-0");
        assert_eq!(factory.restarts(), vec![(0, HlsEncoder::Hevc, 2_000)]);
    }

    #[tokio::test]
    async fn codec_fanout_hardware_rejection_is_typed_and_does_not_apply() {
        let root = temp_dir("codec-hardware");
        let factory = Arc::new(FakeFactory::new(Some(VmConsoleBackend::Dbus)));
        let manager = manager(factory.clone(), &root, 2, Duration::ZERO);
        manager.sync(&selection(0, &[0], "dbus")).await;
        factory.fail_restart(0, HlsEncoder::VaapiH264);

        let outcome = manager
            .apply_codec(HlsEncoder::VaapiH264, None, false, Vec::new())
            .await;
        assert!(!outcome.applied, "{outcome:?}");
        assert!(outcome.unavailable, "{outcome:?}");
        assert!(outcome.rolled_back);
        assert_eq!(outcome.failed, vec!["console-0"]);
        assert_eq!(outcome.pipelines[0].status, "failed");
        assert!(outcome.pipelines[0]
            .error
            .as_deref()
            .is_some_and(|error| error.contains("h264_vaapi")));
    }

    #[tokio::test]
    async fn codec_fanout_also_restarts_an_extra_active_single_hls_pipeline() {
        let root = temp_dir("codec-extra");
        let factory = Arc::new(FakeFactory::new(Some(VmConsoleBackend::Dbus)));
        let manager = manager(factory.clone(), &root, 2, Duration::ZERO);
        manager.sync(&selection(0, &[0], "dbus")).await;
        let extra_root = temp_dir("codec-extra-single");
        let extra = Arc::new(FakePipeline {
            console: 99,
            manifest: extra_root.join("stream.m3u8"),
            running: Arc::new(AtomicBool::new(true)),
            stopped: Arc::new(StdMutex::new(Vec::new())),
            encoder: StdMutex::new(HlsEncoder::H264),
            bitrate_kbps: StdMutex::new(4_000),
            audio: None,
            fail_restart: factory.fail_restart.clone(),
            restarts: factory.restarts.clone(),
        });
        let target = CodecFanoutTarget {
            id: "active".to_owned(),
            kind: "active-hls",
            console: None,
            active: true,
            pipeline: extra,
        };

        let outcome = manager
            .apply_codec(HlsEncoder::Hevc, Some(2_000), false, vec![target])
            .await;
        assert!(outcome.applied, "{outcome:?}");
        assert_eq!(outcome.targeted, 2);
        assert_eq!(outcome.pipelines[0].id, "active");
        assert_eq!(outcome.pipelines[0].kind, "active-hls");
        assert_eq!(outcome.pipelines[1].id, "console-0");
        assert_eq!(
            factory.restarts(),
            vec![(99, HlsEncoder::Hevc, 2_000), (0, HlsEncoder::Hevc, 2_000)]
        );
    }

    #[test]
    fn audio_template_expands_console_and_index_and_rejects_unknown_placeholders() {
        assert_eq!(
            expand_audio_source_template("ozma-vm{console}.monitor", 1).unwrap(),
            "ozma-vm1.monitor"
        );
        assert_eq!(
            expand_audio_source_template("ozma-vm{index}.monitor", 3).unwrap(),
            "ozma-vm3.monitor"
        );
        assert!(validate_audio_source_template("ozma-vm{console}.monitor").is_ok());
        assert!(validate_audio_source_template("   ").is_err());
        assert!(validate_audio_source_template("bad\u{7}monitor").is_err());
        let error = validate_audio_source_template("ozma-vm{consol}.monitor")
            .expect_err("unknown placeholder");
        assert!(error.contains("unknown placeholder"), "{error}");
    }

    #[test]
    fn console_audio_template_uses_the_configured_bitrate_without_base_audio() {
        let config = config_for_console(
            &HlsConfig::default(),
            Path::new("/tmp/ozma-console-audio"),
            Some("ozma-vm{console}.monitor"),
            96,
            1,
        )
        .expect("template config");
        let audio = config.audio.expect("template configures audio");
        assert_eq!(audio.source, "ozma-vm1.monitor");
        assert_eq!(audio.bitrate_kbps, 96);
    }

    #[tokio::test]
    async fn per_console_audio_template_scopes_each_pipeline_and_status() {
        let root = temp_dir("audio-template");
        let factory = Arc::new(FakeFactory::new(Some(VmConsoleBackend::Dbus)));
        let manager = MultiConsoleHls::new(
            factory,
            MultiConsoleHlsConfig {
                max_pipelines: 2,
                idle_timeout: Duration::ZERO,
                root: root.clone(),
                base: HlsConfig {
                    output_dir: root.clone(),
                    audio: Some(HlsAudioConfig::new("shared.monitor", 96)),
                    ..HlsConfig::default()
                },
                audio_source_template: Some("ozma-vm{console}.monitor".to_owned()),
                audio_bitrate_kbps: DEFAULT_AUDIO_BITRATE_KBPS,
            },
        );
        manager.sync(&selection(0, &[0, 1], "dbus")).await;

        let status = manager.status().await;
        assert!(status.audio_configured);
        assert_eq!(
            status.audio_source_template.as_deref(),
            Some("ozma-vm{console}.monitor")
        );
        assert_eq!(status.audio_encoder.as_deref(), Some("aac"));
        assert_eq!(status.consoles.len(), 2);
        assert!(status
            .consoles
            .iter()
            .all(|console| console.audio_configured));
        assert_eq!(
            status.consoles[0].audio_source.as_deref(),
            Some("ozma-vm0.monitor")
        );
        assert_eq!(
            status.consoles[1].audio_source.as_deref(),
            Some("ozma-vm1.monitor")
        );
        assert!(status
            .consoles
            .iter()
            .all(|console| console.audio_encoder.as_deref() == Some("aac")));
    }

    #[tokio::test]
    async fn per_console_audio_without_template_stays_video_only() {
        let root = temp_dir("audio-unset");
        let factory = Arc::new(FakeFactory::new(Some(VmConsoleBackend::Dbus)));
        let manager = manager(factory, &root, 2, Duration::ZERO);
        manager.sync(&selection(0, &[0, 1], "dbus")).await;
        let status = manager.status().await;
        assert!(!status.audio_configured);
        assert!(status.audio_source_template.is_none());
        assert!(status.audio_encoder.is_none());
        assert!(!status.consoles[0].audio_configured);
        assert!(status.consoles[0].audio_source.is_none());
    }
}
