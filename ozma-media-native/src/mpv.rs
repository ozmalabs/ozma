// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Real mpv backend over its JSON IPC Unix socket.
//!
//! mpv is launched without credentials or media URLs in argv. It receives the
//! local loopback proxy URL over the private IPC socket and its stderr/stdout
//! are discarded so no player log can capture a URL or token.

use crate::util::{ensure_private_dir, random_hex, truncate_for_display};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct MpvConfig {
    pub binary: PathBuf,
    pub headless: bool,
    pub extra_args: Vec<String>,
    pub startup_timeout: Duration,
}

impl Default for MpvConfig {
    fn default() -> Self {
        let binary = std::env::var_os("OZMA_MPV")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("mpv"));
        Self {
            binary,
            headless: false,
            extra_args: Vec::new(),
            startup_timeout: Duration::from_secs(5),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct MpvSnapshot {
    pub pause: bool,
    pub time_pos: Option<f64>,
    pub duration: Option<f64>,
    pub idle_active: Option<bool>,
    pub eof_reached: Option<bool>,
    pub core_idle: Option<bool>,
    pub path: Option<String>,
    pub loaded: bool,
    pub ended: bool,
    pub failed: bool,
    pub end_file_reason: Option<String>,
    pub last_error: Option<String>,
    pub restart_count: u64,
    /// Last audio-device property value reported by mpv.
    pub audio_device: Option<String>,
    /// True once the mpv IPC reader lost its connection without an intentional
    /// shutdown. Playback must be invalidated rather than trusting stale state.
    pub feedback_lost: bool,
    /// True once actual mpv status events/properties have been observed over
    /// IPC (for terminal presentation; no physical perception claim).
    pub status_observed: bool,
}

impl MpvSnapshot {
    pub fn is_playing(&self) -> bool {
        self.loaded
            && !self.pause
            && !self.ended
            && !self.failed
            && self.idle_active != Some(true)
            && self.eof_reached != Some(true)
            && self.time_pos.is_some()
    }

    pub fn position_ms(&self) -> u64 {
        if self.ended {
            if let Some(duration) = self.duration {
                if duration.is_finite() && duration > 0.0 {
                    return (duration * 1000.0).round() as u64;
                }
            }
        }
        self.time_pos
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|v| (v * 1000.0).round() as u64)
            .unwrap_or(0)
    }

    pub fn duration_ms(&self) -> u64 {
        self.duration
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|v| (v * 1000.0).round() as u64)
            .unwrap_or(0)
    }
}

struct Inner {
    state: Mutex<MpvSnapshot>,
    cv: Condvar,
    pending: Mutex<HashMap<u64, Sender<Result<Value, String>>>>,
    next_id: AtomicU64,
    shutting_down: AtomicBool,
    /// True while the command writer is connected and has not observed a
    /// write/reader failure. Distinct from status observation and lease health.
    writer_connected: AtomicBool,
}

pub struct MpvBackend {
    pid: u32,
    socket_dir: PathBuf,
    child: Mutex<Option<Child>>,
    writer: Mutex<UnixStream>,
    inner: Arc<Inner>,
    reader: Mutex<Option<JoinHandle<()>>>,
    stopped: AtomicBool,
    #[cfg(debug_assertions)]
    stop_path_disabled_for_test: AtomicBool,
}

impl std::fmt::Debug for MpvBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let snap = self.snapshot();
        f.debug_struct("MpvBackend")
            .field("pid", &self.pid)
            .field("playing", &snap.is_playing())
            .field("paused", &snap.pause)
            .field("position_ms", &snap.position_ms())
            .field("duration_ms", &snap.duration_ms())
            .field("ended", &snap.ended)
            .finish()
    }
}

impl MpvBackend {
    pub fn start(config: &MpvConfig) -> Result<Arc<Self>, String> {
        let base = std::env::temp_dir();
        let socket_dir = base.join(format!("ozma-mpv-{}", random_hex(8)));
        ensure_private_dir(&socket_dir)
            .map_err(|e| format!("cannot create private mpv socket directory: {e}"))?;
        let socket_path = socket_dir.join("sock");

        let mut cmd = Command::new(&config.binary);
        cmd.arg("--no-config")
            .arg("--idle=yes")
            .arg("--no-terminal")
            .arg("--really-quiet")
            .arg("--osd-level=0")
            .arg("--keep-open=no")
            .arg(format!("--input-ipc-server={}", socket_path.display()))
            // No direct mpv key/media bindings: transport effects must pass
            // through the gated session controls rather than bypassing them.
            .arg("--input-default-bindings=no")
            .arg("--input-builtin-bindings=no")
            .arg("--input-vo-keyboard=no")
            .arg("--input-media-keys=no")
            .arg("--input-terminal=no");
        if config.headless {
            cmd.arg("--vo=null").arg("--ao=null").arg("--force-window=no");
        }
        for extra in &config.extra_args {
            cmd.arg(extra);
        }
        // Never hand controller credentials or credential paths to the player.
        for name in [
            "OZMA_MEDIA_TOKEN",
            "OZMA_MEDIA_TOKEN_FILE",
            "OZMA_TOKEN",
            "OZMA_API_TOKEN",
            "OZMA_MEDIA_LEASE_TOKEN",
            "OZMA_LEASE_TOKEN",
        ] {
            cmd.env_remove(name);
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("cannot start mpv ({}): {e}", config.binary.display()))?;
        let pid = child.id();

        let deadline = Instant::now() + config.startup_timeout;
        let stream = loop {
            if let Ok(Some(status)) = child.try_wait() {
                let _ = fs::remove_dir_all(&socket_dir);
                return Err(format!("mpv exited before its IPC socket was ready ({status})"));
            }
            match UnixStream::connect(&socket_path) {
                Ok(stream) => break stream,
                Err(_) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        let _ = fs::remove_dir_all(&socket_dir);
                        return Err("timed out waiting for mpv IPC socket".into());
                    }
                    thread::sleep(Duration::from_millis(40));
                }
            }
        };
        let read_stream = stream
            .try_clone()
            .map_err(|e| format!("cannot clone mpv IPC socket: {e}"))?;

        let inner = Arc::new(Inner {
            state: Mutex::new(MpvSnapshot {
                pause: false,
                time_pos: None,
                duration: None,
                idle_active: Some(true),
                eof_reached: None,
                core_idle: None,
                path: None,
                loaded: false,
                ended: false,
                failed: false,
                end_file_reason: None,
                last_error: None,
                restart_count: 0,
                audio_device: None,
                feedback_lost: false,
                status_observed: false,
            }),
            cv: Condvar::new(),
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            shutting_down: AtomicBool::new(false),
            writer_connected: AtomicBool::new(true),
        });

        let backend = Arc::new(Self {
            pid,
            socket_dir,
            child: Mutex::new(Some(child)),
            writer: Mutex::new(stream),
            inner: inner.clone(),
            reader: Mutex::new(None),
            stopped: AtomicBool::new(false),
            #[cfg(debug_assertions)]
            stop_path_disabled_for_test: AtomicBool::new(false),
        });

        let reader_handle = {
            let inner = inner.clone();
            thread::Builder::new()
                .name("ozma-mpv-reader".into())
                .spawn(move || reader_loop(read_stream, inner))
                .map_err(|e| format!("cannot start mpv reader: {e}"))?
        };
        *backend.reader.lock().unwrap_or_else(|e| e.into_inner()) = Some(reader_handle);

        for (index, property) in [
            "pause",
            "time-pos",
            "duration",
            "idle-active",
            "eof-reached",
            "path",
            "core-idle",
            "audio-device",
        ]
        .iter()
        .enumerate()
        {
            // Observation ids are separate from request ids.
            let _ = backend.send_command(
                vec![json!("observe_property"), json!(index + 1), json!(property)],
                Duration::from_secs(2),
                "observe_property",
            );
        }
        // Wait briefly for at least one actual status observation so terminal
        // presentation availability is derived from mpv IPC feedback rather
        // than optimistic static defaults.
        let _ = backend.wait_until(|state| state.status_observed, Duration::from_secs(2));
        Ok(backend)
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn socket_dir(&self) -> &Path {
        &self.socket_dir
    }

    pub fn snapshot(&self) -> MpvSnapshot {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Real safety-stop path readiness: the command writer must still be
    /// connected and the mpv child must still be live. This is deliberately
    /// independent of observed status feedback and lease health.
    pub fn stop_path_available(&self) -> bool {
        #[cfg(debug_assertions)]
        if self.stop_path_disabled_for_test.load(Ordering::SeqCst) {
            return false;
        }
        if self.inner.shutting_down.load(Ordering::SeqCst)
            || self.stopped.load(Ordering::SeqCst)
        {
            return false;
        }
        if !self.inner.writer_connected.load(Ordering::SeqCst) {
            return false;
        }
        if let Ok(writer) = self.writer.try_lock() {
            if !matches!(writer.take_error(), Ok(None)) {
                return false;
            }
        }
        let Ok(mut child) = self.child.try_lock() else {
            return false;
        };
        match child.as_mut() {
            Some(child) => matches!(child.try_wait(), Ok(None)),
            None => false,
        }
    }

    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn disable_stop_path_for_test(&self, disabled: bool) {
        self.stop_path_disabled_for_test
            .store(disabled, Ordering::SeqCst);
    }

    fn notify(&self) {
        self.inner.cv.notify_all();
    }

    fn update<F: FnOnce(&mut MpvSnapshot)>(&self, f: F) {
        {
            let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            f(&mut state);
        }
        self.notify();
    }

    pub fn wait_until<F: Fn(&MpvSnapshot) -> bool>(&self, predicate: F, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if predicate(&state) {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let remaining = deadline.saturating_duration_since(now);
            let (guard, _timeout) = self
                .inner
                .cv
                .wait_timeout(state, remaining.min(Duration::from_millis(100)))
                .unwrap_or_else(|e| e.into_inner());
            state = guard;
        }
    }

    fn send_command_value(
        &self,
        args: Vec<Value>,
        timeout: Duration,
        label: &str,
    ) -> Result<Value, String> {
        if self.inner.shutting_down.load(Ordering::SeqCst) {
            return Err("mpv is shutting down".into());
        }
        let id = self.inner.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = mpsc::channel();
        self.inner
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, tx);
        let line = json!({ "command": args, "request_id": id }).to_string() + "\n";
        {
            let mut writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
            if let Err(err) = writer
                .write_all(line.as_bytes())
                .and_then(|_| writer.flush())
            {
                self.inner.writer_connected.store(false, Ordering::SeqCst);
                self.inner
                    .pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&id);
                return Err(format!("mpv IPC write failed during {label}: {err}"));
            }
        }
        match rx.recv_timeout(timeout) {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(message)) => Err(format!(
                "mpv rejected {label}: {}",
                truncate_for_display(&message, 120)
            )),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.inner
                    .pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&id);
                Err(format!("mpv command timed out: {label}"))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(format!("mpv IPC closed during {label}"))
            }
        }
    }

    fn send_command(
        &self,
        args: Vec<Value>,
        timeout: Duration,
        label: &str,
    ) -> Result<(), String> {
        self.send_command_value(args, timeout, label).map(|_| ())
    }

    pub fn get_property(&self, name: &str) -> Result<Value, String> {
        let response = self.send_command_value(
            vec![json!("get_property"), json!(name)],
            Duration::from_secs(3),
            "get_property",
        )?;
        Ok(response.get("data").cloned().unwrap_or(Value::Null))
    }

    /// Names currently advertised by mpv's `audio-device-list` property.
    pub fn audio_device_names(&self) -> Result<Vec<String>, String> {
        let value = self.get_property("audio-device-list")?;
        let items = value
            .as_array()
            .ok_or_else(|| "mpv audio-device-list was not an array".to_string())?;
        let mut names = Vec::with_capacity(items.len());
        for item in items {
            if let Some(name) = item.get("name").and_then(|v| v.as_str()) {
                names.push(name.to_string());
            }
        }
        Ok(names)
    }

    pub fn current_audio_device(&self) -> Result<String, String> {
        let value = self.get_property("audio-device")?;
        let name = value
            .as_str()
            .map(|s| s.to_string())
            .ok_or_else(|| "mpv audio-device property was not a string".to_string())?;
        self.update(|state| {
            state.audio_device = Some(name.clone());
            state.status_observed = true;
        });
        Ok(name)
    }

    /// Select and confirm the mpv audio device for a non-default destination.
    /// Default labels (`local`, `default`, `auto`) leave mpv's autoselect
    /// device untouched. Any other destination must name a real entry from
    /// mpv's `audio-device-list`, and both selection and readback must confirm
    /// it; otherwise the destination is rejected.
    pub fn select_audio_device(&self, destination: &str) -> Result<Option<String>, String> {
        let requested = destination.trim();
        if requested.is_empty() {
            return Err("destination must be non-empty".into());
        }
        if matches!(
            requested.to_ascii_lowercase().as_str(),
            "local" | "default" | "auto"
        ) {
            return Ok(None);
        }
        let devices = self.audio_device_names()?;
        if !devices.iter().any(|name| name == requested) {
            return Err(format!(
                "destination '{requested}' is not an available mpv audio device"
            ));
        }
        self.send_command(
            vec![json!("set_property"), json!("audio-device"), json!(requested)],
            Duration::from_secs(3),
            "set_audio_device",
        )?;
        self.confirm_audio_device(requested)?;
        Ok(Some(requested.to_string()))
    }

    pub fn confirm_audio_device(&self, expected: &str) -> Result<(), String> {
        let devices = self.audio_device_names()?;
        if !devices.iter().any(|name| name == expected) {
            return Err(format!(
                "mpv audio-device '{expected}' is not in audio-device-list"
            ));
        }
        let current = self.current_audio_device()?;
        if current != expected {
            return Err(format!(
                "mpv did not confirm audio-device '{expected}' (reported '{current}')"
            ));
        }
        Ok(())
    }

    /// Load a media URL (normally the loopback proxy capability URL). The URL
    /// travels only over the private IPC socket, never in argv.
    pub fn loadfile(&self, url: &str) -> Result<(), String> {
        self.update(|state| {
            state.loaded = false;
            state.ended = false;
            state.failed = false;
            state.end_file_reason = None;
            state.last_error = None;
            state.time_pos = Some(0.0);
            state.duration = None;
            state.eof_reached = None;
            state.path = None;
            state.idle_active = Some(false);
        });
        match self.send_command(
            vec![json!("loadfile"), json!(url), json!("replace")],
            Duration::from_secs(5),
            "loadfile",
        ) {
            Ok(()) => Ok(()),
            Err(err) => {
                self.update(|state| {
                    state.failed = true;
                    state.last_error = Some(err.clone());
                });
                Err(err)
            }
        }
    }

    pub fn set_pause(&self, paused: bool) -> Result<(), String> {
        self.send_command(
            vec![json!("set_property"), json!("pause"), json!(paused)],
            Duration::from_secs(3),
            "set_pause",
        )?;
        if !self.wait_until(
            |state| state.pause == paused || state.failed,
            Duration::from_secs(2),
        ) {
            return Err("mpv did not confirm pause state".into());
        }
        Ok(())
    }

    pub fn seek_absolute(&self, seconds: f64) -> Result<(), String> {
        if !seconds.is_finite() || seconds < 0.0 {
            return Err("invalid seek position".into());
        }
        let restart_before = self.snapshot().restart_count;
        self.send_command(
            vec![json!("seek"), json!(seconds), json!("absolute")],
            Duration::from_secs(3),
            "seek",
        )?;
        let arrived = self.wait_until(
            |state| {
                state.failed
                    || state.ended
                    || state.restart_count > restart_before
                    || state
                        .time_pos
                        .map(|pos| (pos - seconds).abs() <= 0.75)
                        .unwrap_or(false)
            },
            Duration::from_secs(4),
        );
        if !arrived {
            return Err("mpv did not confirm seek".into());
        }
        Ok(())
    }

    pub fn stop(&self) -> Result<(), String> {
        let result = self.send_command(vec![json!("stop")], Duration::from_secs(2), "stop");
        let _ = self.wait_until(
            |state| {
                state.ended
                    || state.failed
                    || state.idle_active == Some(true)
                    || state.eof_reached == Some(true)
            },
            Duration::from_secs(2),
        );
        result
    }

    pub fn wait_playing(&self, timeout: Duration) -> bool {
        self.wait_until(|state| state.is_playing(), timeout)
    }

    pub fn wait_paused(&self, timeout: Duration) -> bool {
        self.wait_until(|state| state.pause && state.loaded && !state.ended, timeout)
    }

    pub fn wait_ended(&self, timeout: Duration) -> bool {
        self.wait_until(|state| state.ended || state.failed, timeout)
    }

    /// Terminate mpv, reap the child, and remove the private socket directory.
    /// Idempotent and safe to call from any thread.
    pub fn shutdown(&self) {
        if self.inner.shutting_down.swap(true, Ordering::SeqCst) {
            return;
        }
        self.inner.writer_connected.store(false, Ordering::SeqCst);
        {
            let mut writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
            let _ = writer.write_all(b"{\"command\":[\"quit\"]}\n");
            let _ = writer.flush();
        }
        if let Some(mut child) = self
            .child
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) => {
                        if Instant::now() >= deadline {
                            let _ = child.kill();
                            let _ = child.wait();
                            break;
                        }
                        thread::sleep(Duration::from_millis(30));
                    }
                    Err(_) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
        }
        // Fail any pending command waiters promptly.
        let mut pending = self.inner.pending.lock().unwrap_or_else(|e| e.into_inner());
        for (_, sender) in pending.drain() {
            let _ = sender.send(Err("mpv stopped".into()));
        }
        drop(pending);
        if let Some(handle) = self.reader.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = handle.join();
        }
        self.stopped.store(true, Ordering::SeqCst);
        let _ = fs::remove_dir_all(&self.socket_dir);
    }

    pub fn is_shutdown(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }
}

impl Drop for MpvBackend {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn reader_loop(stream: UnixStream, inner: Arc<Inner>) {
    let reader = BufReader::new(stream);
    for line in reader.lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if let Some(request_id) = value.get("request_id").and_then(|v| v.as_u64()) {
            let error = value
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("error")
                .to_string();
            let sender = inner
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&request_id);
            if let Some(sender) = sender {
                let _ = if error == "success" {
                    sender.send(Ok(value.clone()))
                } else {
                    sender.send(Err(error))
                };
            }
            continue;
        }
        let Some(event) = value.get("event").and_then(|v| v.as_str()) else {
            continue;
        };
        match event {
            "property-change" => {
                let name = value.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let data = value.get("data").cloned().unwrap_or(Value::Null);
                let mut state = inner.state.lock().unwrap_or_else(|e| e.into_inner());
                state.status_observed = true;
                match name {
                    "pause" => {
                        if let Some(paused) = data.as_bool() {
                            state.pause = paused;
                        }
                    }
                    "time-pos" => {
                        state.time_pos = data.as_f64().filter(|v| v.is_finite());
                    }
                    "duration" => {
                        state.duration = data.as_f64().filter(|v| v.is_finite());
                    }
                    "idle-active" => {
                        if let Some(idle) = data.as_bool() {
                            state.idle_active = Some(idle);
                        }
                    }
                    "eof-reached" => {
                        if let Some(eof) = data.as_bool() {
                            state.eof_reached = Some(eof);
                        }
                    }
                    "core-idle" => {
                        if let Some(idle) = data.as_bool() {
                            state.core_idle = Some(idle);
                        }
                    }
                    "audio-device" => {
                        state.audio_device = data.as_str().map(|s| s.to_string());
                    }
                    "path" => {
                        state.path = data.as_str().map(|s| s.to_string());
                    }
                    _ => {}
                }
                drop(state);
                inner.cv.notify_all();
            }
            "start-file" => {
                let mut state = inner.state.lock().unwrap_or_else(|e| e.into_inner());
                state.status_observed = true;
                state.loaded = false;
                state.ended = false;
                state.failed = false;
                state.end_file_reason = None;
                state.last_error = None;
                state.time_pos = Some(0.0);
                state.duration = None;
                state.eof_reached = None;
                // mpv's `pause` property persists across loadfile; do not
                // fabricate a playing state for a paused resume startup.
                state.idle_active = Some(false);
                drop(state);
                inner.cv.notify_all();
            }
            "file-loaded" => {
                let mut state = inner.state.lock().unwrap_or_else(|e| e.into_inner());
                state.status_observed = true;
                state.loaded = true;
                state.failed = false;
                state.ended = false;
                state.last_error = None;
                state.end_file_reason = None;
                drop(state);
                inner.cv.notify_all();
            }
            "playback-restart" => {
                let mut state = inner.state.lock().unwrap_or_else(|e| e.into_inner());
                state.status_observed = true;
                state.restart_count = state.restart_count.saturating_add(1);
                drop(state);
                inner.cv.notify_all();
            }
            "end-file" => {
                let reason = value
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let error = value
                    .get("error")
                    .and_then(|v| v.as_str())
                    .map(|s| truncate_for_display(s, 120));
                let mut state = inner.state.lock().unwrap_or_else(|e| e.into_inner());
                state.status_observed = true;
                state.loaded = false;
                state.end_file_reason = Some(reason.clone());
                match reason.as_str() {
                    "eof" => {
                        state.ended = true;
                    }
                    "error" => {
                        state.failed = true;
                        state.last_error = Some(
                            error.unwrap_or_else(|| "mpv reported a playback error".into()),
                        );
                    }
                    _ => {}
                }
                drop(state);
                inner.cv.notify_all();
            }
            _ => {}
        }
    }
    // IPC socket closed: the command writer is no longer usable for Stop.
    inner.writer_connected.store(false, Ordering::SeqCst);
    // Wake every waiter and mark feedback lost unless this was an intentional
    // backend shutdown. A dead mpv must never leave a stale "playing" snapshot behind.
    if !inner.shutting_down.load(Ordering::SeqCst) {
        let mut state = inner.state.lock().unwrap_or_else(|e| e.into_inner());
        state.feedback_lost = true;
        state.failed = true;
        state.loaded = false;
        state.last_error = Some("mpv IPC feedback was lost".into());
        drop(state);
    }
    for (_, sender) in inner
        .pending
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .drain()
    {
        let _ = sender.send(Err("mpv IPC closed".into()));
    }
    inner.cv.notify_all();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_position_and_playing_helpers() {
        let mut snap = MpvSnapshot {
            loaded: true,
            time_pos: Some(2.5),
            duration: Some(10.0),
            ..Default::default()
        };
        assert!(snap.is_playing());
        assert_eq!(snap.position_ms(), 2500);
        assert_eq!(snap.duration_ms(), 10000);
        snap.pause = true;
        assert!(!snap.is_playing());
        snap.pause = false;
        snap.ended = true;
        assert!(!snap.is_playing());
        assert_eq!(snap.position_ms(), 10000);
    }
}
