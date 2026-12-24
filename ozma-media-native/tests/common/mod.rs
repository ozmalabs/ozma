// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Shared test support: synthetic media and a local fake controller that
//! implements the `/api/v1/media` catalog, offer, tracks, HLS, content,
//! progress, and service-owner playback lease contracts.

#![allow(dead_code)]

use ozma_media_native::util::random_hex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tiny_http::{Header, Method, Request, Response, Server};

pub const TOKEN: &str = "controller-secret-token-7c1f9a2e";
pub const WORK_ID: &str = "movie:tmdb:123";
pub const EDITION_ID: &str = "ozma-local:clip1";
pub const OFFER_ID: &str = "offer:synthetic-clip";
pub const PROVIDER_ITEM_ID: &str = "clip1";

pub struct TempDir {
    pub path: PathBuf,
}

impl TempDir {
    pub fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("{prefix}-{}", random_hex(6)));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

pub fn token_file(dir: &Path, token: &str) -> PathBuf {
    let path = dir.join("token");
    fs::write(&path, format!("{token}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    path
}

pub fn generate_clip(dir: &Path) -> PathBuf {
    let clip = dir.join("clip.mp4");
    let status = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=320x180:rate=25",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000",
            "-t",
            "8",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-shortest",
            "-movflags",
            "+faststart",
        ])
        .arg(&clip)
        .status()
        .expect("run ffmpeg to generate synthetic clip");
    assert!(status.success(), "ffmpeg synthetic clip generation failed");
    assert!(clip.is_file());
    clip
}

pub fn generate_hls(dir: &Path, clip: &Path) -> PathBuf {
    let root = dir.join("hls");
    let variant = root.join("v0");
    fs::create_dir_all(&variant).unwrap();
    let status = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-i",
        ])
        .arg(clip)
        .args([
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p",
            "-g",
            "25",
            "-keyint_min",
            "25",
            "-sc_threshold",
            "0",
            "-c:a",
            "aac",
            "-f",
            "hls",
            "-hls_time",
            "2",
            "-hls_playlist_type",
            "vod",
            "-hls_segment_filename",
            variant.join("segment_%05d.ts").to_str().unwrap(),
            variant.join("index.m3u8").to_str().unwrap(),
        ])
        .status()
        .expect("run ffmpeg to generate synthetic HLS");
    assert!(status.success(), "ffmpeg synthetic HLS generation failed");
    fs::write(
        root.join("master.m3u8"),
        "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-STREAM-INF:BANDWIDTH=600000,RESOLUTION=320x180\nv0/index.m3u8\n",
    )
    .unwrap();
    root
}

#[derive(Debug, Clone)]
pub struct RequestLog {
    pub method: String,
    pub path: String,
    pub authorization: Option<String>,
    pub range: Option<String>,
    pub prefer: Option<String>,
}

#[derive(Debug, Clone)]
pub struct LeaseView {
    pub session_id: String,
    pub offer_id: String,
    pub owner_id: String,
    pub encoder_id: String,
    pub destination_id: String,
    pub generation: u64,
    pub lease_token: String,
    pub last_sequence: u64,
    pub state: String,
    pub events: Vec<(String, u64)>,
}

#[derive(Debug, Clone)]
pub struct HlsView {
    pub session_id: String,
    pub offer_id: String,
    pub body: Value,
    pub closed: bool,
}

#[derive(Debug, Clone)]
struct FakeLease {
    session_id: String,
    offer_id: String,
    owner_id: String,
    encoder_id: String,
    destination_id: String,
    generation: u64,
    lease_token: String,
    last_sequence: u64,
    state: String,
    active: bool,
    events: Vec<(String, u64)>,
    last_renewed: Instant,
}

struct FakeHls {
    offer_id: String,
    body: Value,
    closed: bool,
}

struct FakeHlsJob {
    session_id: String,
    response_body: Value,
    pending_polls: usize,
    always_pending: bool,
}

struct FakeState {
    token: String,
    clip_bytes: Vec<u8>,
    hls_root: PathBuf,
    leases: HashMap<String, FakeLease>,
    owner_generations: HashMap<String, u64>,
    progress: HashMap<String, (u64, u64)>,
    requests: Vec<RequestLog>,
    hls_sessions: HashMap<String, FakeHls>,
    hls_jobs: HashMap<String, FakeHlsJob>,
    hls_deleted: Vec<String>,
    hls_async_pending: usize,
    hls_async_always_pending: bool,
    hls_async_status_url_override: Option<String>,
    hls_legacy_status: u16,
    lease_ttl: Duration,
    snapshot_revision: u64,
    offered_edition_override: Option<String>,
    open_response_delay: Duration,
    event_response_delay: Duration,
    heartbeat_response_delay: Option<Duration>,
    mismatch_next_generation: bool,
    mismatch_next_sequence: bool,
    progress_save_failure: Option<u16>,
    transient_close_failure: Option<u16>,
}

pub struct FakeController {
    addr: SocketAddr,
    token: String,
    state: Arc<Mutex<FakeState>>,
    stop: Arc<AtomicBool>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl FakeController {
    pub fn start(clip: &Path, hls_root: &Path) -> Self {
        let clip_bytes = fs::read(clip).expect("read synthetic clip");
        let state = Arc::new(Mutex::new(FakeState {
            token: TOKEN.to_string(),
            clip_bytes,
            hls_root: hls_root.to_path_buf(),
            leases: HashMap::new(),
            owner_generations: HashMap::new(),
            progress: HashMap::new(),
            requests: Vec::new(),
            hls_sessions: HashMap::new(),
            hls_jobs: HashMap::new(),
            hls_deleted: Vec::new(),
            hls_async_pending: 0,
            hls_async_always_pending: false,
            hls_async_status_url_override: None,
            hls_legacy_status: 201,
            lease_ttl: Duration::from_secs(60),
            snapshot_revision: 1,
            offered_edition_override: None,
            open_response_delay: Duration::ZERO,
            event_response_delay: Duration::ZERO,
            heartbeat_response_delay: None,
            mismatch_next_generation: false,
            mismatch_next_sequence: false,
            progress_save_failure: None,
            transient_close_failure: None,
        }));
        let server = Server::http(("127.0.0.1", 0)).expect("bind fake controller");
        let addr = server.server_addr().to_ip().expect("fake controller IP");
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = stop.clone();
        let state_thread = state.clone();
        let thread = thread::Builder::new()
            .name("fake-media-controller".into())
            .spawn(move || {
                let server = Arc::new(server);
                while !stop_thread.load(Ordering::SeqCst) {
                    match server.recv_timeout(Duration::from_millis(50)) {
                        Ok(Some(request)) => {
                            let state = state_thread.clone();
                            let _ = thread::Builder::new()
                                .name("fake-media-request".into())
                                .spawn(move || handle_request(request, state));
                        }
                        Ok(None) => {}
                        Err(_) => break,
                    }
                }
            })
            .expect("spawn fake controller");
        Self {
            addr,
            token: TOKEN.to_string(),
            state,
            stop,
            thread: Mutex::new(Some(thread)),
        }
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn set_lease_ttl(&self, ttl: Duration) {
        self.state.lock().unwrap().lease_ttl = ttl;
    }

    pub fn set_offered_edition_override(&self, edition: Option<&str>) {
        self.state.lock().unwrap().offered_edition_override = edition.map(|s| s.to_string());
    }

    pub fn set_open_response_delay(&self, delay: Duration) {
        self.state.lock().unwrap().open_response_delay = delay;
    }

    pub fn set_event_response_delay(&self, delay: Duration) {
        self.state.lock().unwrap().event_response_delay = delay;
    }

    pub fn set_heartbeat_response_delay(&self, delay: Option<Duration>) {
        self.state.lock().unwrap().heartbeat_response_delay = delay;
    }

    pub fn mismatch_next_event_receipt(&self, generation: bool, sequence: bool) {
        let mut state = self.state.lock().unwrap();
        state.mismatch_next_generation = generation;
        state.mismatch_next_sequence = sequence;
    }

    pub fn fail_next_progress_save(&self, status: u16) {
        self.state.lock().unwrap().progress_save_failure = Some(status);
    }

    pub fn fail_next_close_event(&self, status: u16) {
        self.state.lock().unwrap().transient_close_failure = Some(status);
    }

    pub fn set_progress(&self, position_ms: u64, duration_ms: u64) {
        let mut state = self.state.lock().unwrap();
        state
            .progress
            .insert(progress_key(WORK_ID, EDITION_ID), (position_ms, duration_ms));
    }

    pub fn progress(&self) -> Option<(u64, u64)> {
        self.state
            .lock()
            .unwrap()
            .progress
            .get(&progress_key(WORK_ID, EDITION_ID))
            .copied()
    }

    pub fn leases(&self) -> Vec<LeaseView> {
        self.state
            .lock()
            .unwrap()
            .leases
            .values()
            .map(lease_view)
            .collect()
    }

    pub fn lease(&self, session_id: &str) -> Option<LeaseView> {
        self.state
            .lock()
            .unwrap()
            .leases
            .get(session_id)
            .map(lease_view)
    }

    pub fn active_lease(&self) -> Option<LeaseView> {
        self.state
            .lock()
            .unwrap()
            .leases
            .values()
            .find(|lease| lease.active)
            .map(lease_view)
    }

    pub fn revoke_active_lease(&self) -> bool {
        let mut state = self.state.lock().unwrap();
        let mut revoked = false;
        for lease in state.leases.values_mut() {
            if lease.active {
                lease.active = false;
                lease.state = "lost".into();
                revoked = true;
            }
        }
        revoked
    }

    pub fn set_hls_async_pending(&self, polls: usize) {
        self.state.lock().unwrap().hls_async_pending = polls;
    }

    pub fn set_hls_async_always_pending(&self, pending: bool) {
        self.state.lock().unwrap().hls_async_always_pending = pending;
    }

    pub fn set_hls_async_status_url_override(&self, url: Option<&str>) {
        self.state
            .lock()
            .unwrap()
            .hls_async_status_url_override = url.map(|value| value.to_string());
    }

    pub fn set_hls_legacy_status(&self, status: u16) {
        self.state.lock().unwrap().hls_legacy_status = status;
    }

    pub fn hls_sessions(&self) -> Vec<HlsView> {
        self.state
            .lock()
            .unwrap()
            .hls_sessions
            .iter()
            .map(|(id, hls)| HlsView {
                session_id: id.clone(),
                offer_id: hls.offer_id.clone(),
                body: hls.body.clone(),
                closed: hls.closed,
            })
            .collect()
    }

    pub fn hls_deleted(&self) -> Vec<String> {
        self.state.lock().unwrap().hls_deleted.clone()
    }

    pub fn requests(&self) -> Vec<RequestLog> {
        self.state.lock().unwrap().requests.clone()
    }

    pub fn authorizations_for(&self, path_contains: &str) -> Vec<Option<String>> {
        self.state
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|r| r.path.contains(path_contains))
            .map(|r| r.authorization.clone())
            .collect()
    }
}

impl Drop for FakeController {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.thread.lock().unwrap().take() {
            let _ = handle.join();
        }
    }
}

fn lease_view(lease: &FakeLease) -> LeaseView {
    LeaseView {
        session_id: lease.session_id.clone(),
        offer_id: lease.offer_id.clone(),
        owner_id: lease.owner_id.clone(),
        encoder_id: lease.encoder_id.clone(),
        destination_id: lease.destination_id.clone(),
        generation: lease.generation,
        lease_token: lease.lease_token.clone(),
        last_sequence: lease.last_sequence,
        state: lease.state.clone(),
        events: lease.events.clone(),
    }
}

fn progress_key(work_id: &str, edition_id: &str) -> String {
    format!("{work_id}\u{1f}{edition_id}")
}

fn header(name: &str, value: &str) -> Header {
    Header::from_bytes(name.as_bytes().to_vec(), value.as_bytes().to_vec()).expect("valid header")
}

fn json_response(request: Request, status: u16, value: Value) {
    let body = serde_json::to_vec(&value).unwrap();
    let response = Response::from_data(body)
        .with_status_code(status)
        .with_header(header("Content-Type", "application/json"));
    let _ = request.respond(response);
}

fn error_response(request: Request, status: u16, detail: impl Into<String>) {
    json_response(request, status, json!({ "detail": detail.into() }));
}

fn typed_error(request: Request, status: u16, code: &str, message: &str) {
    json_response(
        request,
        status,
        json!({ "detail": { "code": code, "message": message } }),
    );
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push(hi * 16 + lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn parse_query(query: &str) -> HashMap<String, String> {
    url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect()
}

fn header_value(request: &Request, name: &str) -> Option<String> {
    request
        .headers()
        .iter()
        .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
        .map(|h| h.value.as_str().to_string())
}

fn read_body(request: &mut Request) -> Vec<u8> {
    let mut body = Vec::new();
    let _ = request.as_reader().read_to_end(&mut body);
    body
}

#[derive(Debug)]
enum HandlerError {
    Status(u16, String),
    Typed(u16, &'static str, &'static str),
}

fn require_auth(request: &Request, state: &FakeState) -> Result<(), HandlerError> {
    let expected = format!("Bearer {}", state.token);
    match header_value(request, "authorization") {
        Some(value) if value == expected => Ok(()),
        _ => Err(HandlerError::Status(401, "Authentication required".into())),
    }
}

fn handle_request(mut request: Request, state: Arc<Mutex<FakeState>>) {
    let method = request.method().as_str().to_string();
    let raw_url = request.url().to_string();
    let (raw_path, raw_query) = match raw_url.split_once('?') {
        Some((path, query)) => (path, query),
        None => (raw_url.as_str(), ""),
    };
    let path = percent_decode(raw_path);
    let query = parse_query(raw_query);
    let authorization = header_value(&request, "authorization");
    let range = header_value(&request, "range");
    let if_range = header_value(&request, "if-range");
    let prefer = header_value(&request, "prefer");
    {
        let mut guard = state.lock().unwrap();
        guard.requests.push(RequestLog {
            method: method.clone(),
            path: path.clone(),
            authorization: authorization.clone(),
            range: range.clone(),
            prefer: prefer.clone(),
        });
    }
    let body = if method == "POST" {
        read_body(&mut request)
    } else {
        Vec::new()
    };
    let result = dispatch(
        &request,
        &state,
        &method,
        &path,
        &query,
        range.as_deref(),
        if_range.as_deref(),
        &body,
    );
    match result {
        Ok(response) => {
            let _ = request.respond(response);
        }
        Err(HandlerError::Status(status, detail)) => {
            error_response(request, status, detail);
        }
        Err(HandlerError::Typed(status, code, message)) => {
            typed_error(request, status, code, message);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn dispatch(
    request: &Request,
    state: &Arc<Mutex<FakeState>>,
    method: &str,
    path: &str,
    query: &HashMap<String, String>,
    range: Option<&str>,
    if_range: Option<&str>,
    body: &[u8],
) -> Result<Response<std::io::Cursor<Vec<u8>>>, HandlerError> {
    // Auth is checked against a snapshot; all handlers below re-lock state.
    {
        let guard = state.lock().unwrap();
        require_auth(request, &guard)?;
    }

    match (method, path) {
        ("GET", "/api/v1/media/catalog/search") => {
            let q = query.get("q").cloned().unwrap_or_default();
            if q.is_empty() || q.chars().count() > 200 {
                return Err(HandlerError::Status(
                    422,
                    "q must contain 1 to 200 characters".into(),
                ));
            }
            let mode = query.get("mode").cloned().unwrap_or_else(|| "prefix".into());
            if !matches!(mode.as_str(), "prefix" | "substring") {
                return Err(HandlerError::Status(422, "mode is invalid".into()));
            }
            let limit: usize = query
                .get("limit")
                .and_then(|v| v.parse().ok())
                .unwrap_or(50);
            if !(1..=100).contains(&limit) {
                return Err(HandlerError::Status(
                    422,
                    "limit must be between 1 and 100".into(),
                ));
            }
            let needle = q.to_lowercase();
            let item = catalog_item();
            let title = item["title"].as_str().unwrap().to_lowercase();
            let matches = if mode == "prefix" {
                title.starts_with(&needle)
            } else {
                title.contains(&needle)
            };
            let provider_ok = query
                .get("provider")
                .map(|p| p == "ozma-local")
                .unwrap_or(true);
            let items = if matches && provider_ok {
                vec![item]
            } else {
                Vec::new()
            };
            let revision = state.lock().unwrap().snapshot_revision;
            Ok(json_ok(json!({
                "items": items,
                "next_cursor": null,
                "snapshot_revision": revision,
                "principal_scope": "viewer:test"
            })))
        }
        ("GET", "/api/v1/media/catalog/browse") => {
            let item = catalog_item();
            let provider_ok = query
                .get("provider")
                .map(|p| p == "ozma-local")
                .unwrap_or(true);
            let type_ok = query
                .get("media_type")
                .map(|t| t == "movie")
                .unwrap_or(true);
            let items = if provider_ok && type_ok {
                vec![item]
            } else {
                Vec::new()
            };
            let revision = state.lock().unwrap().snapshot_revision;
            Ok(json_ok(json!({
                "items": items,
                "next_cursor": null,
                "snapshot_revision": revision,
                "principal_scope": "viewer:test"
            })))
        }
        ("GET", "/api/v1/media/offers/select") => {
            let work_id = query.get("work_id").cloned().unwrap_or_default();
            if work_id.is_empty() {
                return Err(HandlerError::Status(
                    422,
                    "work_id must contain 1 to 256 characters".into(),
                ));
            }
            if let Some(edition) = query.get("edition_id") {
                if edition != EDITION_ID {
                    return Err(HandlerError::Status(
                        404,
                        "No ready authorized media offer matches this request".into(),
                    ));
                }
            }
            if work_id != WORK_ID {
                return Err(HandlerError::Status(
                    404,
                    "No ready authorized media offer matches this request".into(),
                ));
            }
            let edition_override = state.lock().unwrap().offered_edition_override.clone();
            Ok(json_ok(json!({
                "offer": offer_json(edition_override.as_deref()),
                "content_url": format!("/api/v1/media/offers/{}/content", OFFER_ID.replace(':', "%3A")),
                "readiness": "ready",
                "expected_wait_ms": 0
            })))
        }
        ("GET", "/api/v1/media/offers/offer:synthetic-clip/tracks") => Ok(json_ok(json!({
            "offer_id": OFFER_ID,
            "source_revision": "r1",
            "container": "mov,mp4",
            "video_codec": "h264",
            "video_codec_string": null,
            "audio_tracks": [
                {"stream_index": 1, "codec": "aac", "codec_string": "mp4a.40.2", "language": "eng", "channels": 2, "channel_layout": "stereo", "default": true},
                {"stream_index": 2, "codec": "aac", "codec_string": "mp4a.40.2", "language": "jpn", "channels": 2, "channel_layout": "stereo", "default": false}
            ],
            "subtitle_tracks": [
                {"stream_index": 3, "codec": "subrip", "kind": "text", "language": "eng", "role": null, "forced": false, "hearing_impaired": false, "hls_burn_in_supported": true, "hls_burn_in_reason": null}
            ]
        }))),
        ("POST", "/api/v1/media/offers/offer:synthetic-clip/hls") => {
            let parsed: Value = if body.is_empty() {
                json!({})
            } else {
                serde_json::from_slice(body).map_err(|_| {
                    HandlerError::Status(422, "HLS session options are invalid".into())
                })?
            };
            let object = parsed
                .as_object()
                .ok_or_else(|| HandlerError::Status(422, "HLS session options are invalid".into()))?;
            if object.keys().any(|k| {
                !matches!(k.as_str(), "audio_stream_index" | "subtitle_stream_index")
            }) {
                return Err(HandlerError::Status(
                    422,
                    "HLS session options are invalid".into(),
                ));
            }
            for key in ["audio_stream_index", "subtitle_stream_index"] {
                if let Some(value) = object.get(key) {
                    if !value.is_null() && value.as_i64().is_none() {
                        return Err(HandlerError::Status(
                            422,
                            "HLS session options are invalid".into(),
                        ));
                    }
                }
            }
            let session_id = random_hex(16);
            let audio = object.get("audio_stream_index").and_then(|v| v.as_i64());
            let subtitle = object.get("subtitle_stream_index").and_then(|v| v.as_i64());
            let response_body = json!({
                "session_id": session_id,
                "master_url": format!("/api/v1/media/hls/{session_id}/master.m3u8"),
                "expires_at": "2026-12-24T12:00:00+00:00",
                "source_revision": "r1",
                "audio_stream_index": audio,
                "audio_language": match audio { Some(2) => Some("jpn"), _ => Some("eng") },
                "subtitle_stream_index": subtitle,
                "subtitle_language": subtitle.map(|_| "eng"),
                "subtitle_kind": subtitle.map(|_| "text"),
                "variants": [{
                    "name": "v0",
                    "height": 180,
                    "video_bitrate": 500000,
                    "audio_bitrate": 64000,
                    "playlist_url": format!("/api/v1/media/hls/{session_id}/v0/index.m3u8"),
                    "segment_count": 4
                }]
            });
            let prefer_async = header_value(request, "prefer")
                .as_deref()
                .map(|value| {
                    value
                        .split(',')
                        .any(|part| part.trim().eq_ignore_ascii_case("respond-async"))
                })
                .unwrap_or(false);
            let (async_pending, always_pending, override_url, legacy_status) = {
                let guard = state.lock().unwrap();
                (
                    guard.hls_async_pending,
                    guard.hls_async_always_pending,
                    guard.hls_async_status_url_override.clone(),
                    guard.hls_legacy_status,
                )
            };
            let mut guard = state.lock().unwrap();
            guard.hls_sessions.insert(
                session_id.clone(),
                FakeHls {
                    offer_id: OFFER_ID.into(),
                    body: parsed,
                    closed: false,
                },
            );
            if prefer_async
                && (async_pending > 0 || always_pending || override_url.is_some())
            {
                let job_id = random_hex(12);
                let status_url = override_url
                    .unwrap_or_else(|| format!("/api/v1/media/hls-jobs/{job_id}"));
                guard.hls_jobs.insert(
                    job_id.clone(),
                    FakeHlsJob {
                        session_id,
                        response_body,
                        pending_polls: async_pending,
                        always_pending,
                    },
                );
                return Ok(json_status(
                    202,
                    json!({"job_id": job_id, "status_url": status_url}),
                ));
            }
            Ok(json_status(legacy_status, response_body))
        }
        ("GET", path) if path.starts_with("/api/v1/media/hls-jobs/") => {
            let job_id = &path["/api/v1/media/hls-jobs/".len()..];
            if job_id.is_empty() || job_id.contains('/') {
                return Err(HandlerError::Status(404, "HLS job is unavailable".into()));
            }
            let mut guard = state.lock().unwrap();
            let response = {
                let Some(job) = guard.hls_jobs.get_mut(job_id) else {
                    return Err(HandlerError::Status(404, "HLS job is unavailable".into()));
                };
                if job.always_pending || job.pending_polls > 0 {
                    if job.pending_polls > 0 {
                        job.pending_polls -= 1;
                    }
                    None
                } else {
                    Some((job.session_id.clone(), job.response_body.clone()))
                }
            };
            let Some((session_id, response_body)) = response else {
                return Ok(json_status(
                    202,
                    json!({"job_id": job_id, "status": "pending"}),
                ));
            };
            if let Some(hls) = guard.hls_sessions.get(&session_id) {
                if hls.closed {
                    return Err(HandlerError::Status(404, "HLS job is unavailable".into()));
                }
            }
            Ok(json_status(200, response_body))
        }
        ("DELETE", path) if path.starts_with("/api/v1/media/hls/") => {
            let session_id = &path["/api/v1/media/hls/".len()..];
            let mut guard = state.lock().unwrap();
            let Some(hls) = guard.hls_sessions.get_mut(session_id) else {
                return Err(HandlerError::Status(404, "HLS session is unavailable".into()));
            };
            hls.closed = true;
            guard.hls_deleted.push(session_id.to_string());
            Ok(json_status(204, json!(null)))
        }
        ("GET", "/api/v1/media/offers/offer:synthetic-clip/content") => {
            let guard = state.lock().unwrap();
            let data = guard.clip_bytes.clone();
            drop(guard);
            Ok(serve_bytes(
                "video/mp4",
                &data,
                true,
                Some("\"clip-etag\""),
                range,
                if_range,
            ))
        }
        ("GET", path) | ("HEAD", path)
            if path.starts_with("/api/v1/media/hls/") =>
        {
            let rest = &path["/api/v1/media/hls/".len()..];
            let (session_id, asset) = rest.split_once('/').ok_or_else(|| {
                HandlerError::Status(404, "HLS asset is unavailable".into())
            })?;
            if asset.is_empty()
                || asset.split('/').any(|s| s.is_empty() || s == "." || s == "..")
            {
                return Err(HandlerError::Status(
                    404,
                    "HLS asset is outside its session package".into(),
                ));
            }
            let (root, exists) = {
                let guard = state.lock().unwrap();
                let exists = guard
                    .hls_sessions
                    .get(session_id)
                    .map(|hls| !hls.closed)
                    .unwrap_or(false);
                (guard.hls_root.clone(), exists)
            };
            if !exists {
                return Err(HandlerError::Status(404, "HLS session is unavailable".into()));
            }
            let file = root.join(asset);
            let Ok(data) = fs::read(&file) else {
                return Err(HandlerError::Status(404, "HLS asset is unavailable".into()));
            };
            let content_type = match file.extension().and_then(|e| e.to_str()) {
                Some("m3u8") => "application/vnd.apple.mpegurl",
                Some("ts") => "video/mp2t",
                _ => "application/octet-stream",
            };
            let allow_range = content_type == "video/mp2t";
            Ok(serve_bytes(
                content_type,
                &data,
                allow_range,
                Some("\"hls-etag\""),
                range,
                if_range,
            ))
        }
        ("GET", "/api/v1/media/progress") => {
            let work_id = query.get("work_id").cloned().unwrap_or_default();
            let edition_id = query.get("edition_id").cloned().unwrap_or_default();
            if work_id.is_empty()
                || edition_id.is_empty()
                || work_id.len() > 256
                || edition_id.len() > 256
            {
                return Err(HandlerError::Status(
                    422,
                    "work_id and edition_id must contain 1 to 256 characters".into(),
                ));
            }
            let guard = state.lock().unwrap();
            let progress = guard
                .progress
                .get(&progress_key(&work_id, &edition_id))
                .map(|(position, duration)| progress_json(&work_id, &edition_id, *position, *duration));
            Ok(json_ok(json!({
                "progress": progress,
                "provider_progress": null
            })))
        }
        ("POST", "/api/v1/media/progress") => {
            let parsed: Value = serde_json::from_slice(body)
                .map_err(|_| HandlerError::Status(422, "Playback progress is invalid".into()))?;
            let object = parsed
                .as_object()
                .ok_or_else(|| HandlerError::Status(422, "Playback progress is invalid".into()))?;
            let mut guard = state.lock().unwrap();
            if let Some(status) = guard.progress_save_failure.take() {
                return Err(HandlerError::Status(
                    status,
                    "transient progress save failure".into(),
                ));
            }
            let (offer_id, expected_key) = if let Some(session_id) = object.get("session_id") {
                if object.len() != 3 || object.contains_key("offer_id") {
                    return Err(HandlerError::Status(
                        422,
                        "Playback progress fields are invalid".into(),
                    ));
                }
                let sid = session_id.as_str().ok_or_else(|| {
                    HandlerError::Status(422, "Playback progress is invalid".into())
                })?;
                if sid.len() != 32 || !sid.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Err(HandlerError::Status(
                        422,
                        "Playback progress is invalid".into(),
                    ));
                }
                let hls = guard.hls_sessions.get(sid).ok_or_else(|| {
                    HandlerError::Status(404, "Active HLS session is unavailable".into())
                })?;
                if hls.closed {
                    return Err(HandlerError::Status(
                        404,
                        "Active HLS session is unavailable".into(),
                    ));
                }
                (hls.offer_id.clone(), None)
            } else if let Some(offer_id) = object.get("offer_id") {
                if object.len() != 3 || object.contains_key("session_id") {
                    return Err(HandlerError::Status(
                        422,
                        "Playback progress fields are invalid".into(),
                    ));
                }
                let oid = offer_id.as_str().ok_or_else(|| {
                    HandlerError::Status(422, "Playback progress is invalid".into())
                })?;
                if oid != OFFER_ID {
                    return Err(HandlerError::Status(
                        404,
                        "Active media offer is unavailable".into(),
                    ));
                }
                (oid.to_string(), Some(progress_key(WORK_ID, EDITION_ID)))
            } else {
                return Err(HandlerError::Status(
                    422,
                    "Playback progress fields are invalid".into(),
                ));
            };
            let _ = offer_id;
            let position_ms = object
                .get("position_ms")
                .and_then(|v| v.as_u64())
                .ok_or_else(|| HandlerError::Status(422, "Playback progress is invalid".into()))?;
            let duration_ms = object
                .get("duration_ms")
                .and_then(|v| v.as_u64())
                .ok_or_else(|| HandlerError::Status(422, "Playback progress is invalid".into()))?;
            let key = expected_key.unwrap_or_else(|| progress_key(WORK_ID, EDITION_ID));
            guard.progress.insert(key, (position_ms, duration_ms));
            let record = progress_json(WORK_ID, EDITION_ID, position_ms, duration_ms);
            Ok(json_ok(json!({ "progress": record })))
        }
        ("POST", "/api/v1/media/playback/open") => {
            let parsed: Value = serde_json::from_slice(body).map_err(|_| {
                HandlerError::Typed(422, "playback_request_invalid", "Request body must be valid JSON")
            })?;
            let object = parsed.as_object().ok_or_else(|| {
                HandlerError::Typed(422, "playback_request_invalid", "Request body must be an object")
            })?;
            let expected_fields = ["offer_id", "owner_id", "encoder_id", "destination_id"];
            if object.len() != expected_fields.len()
                || !expected_fields.iter().all(|f| object.contains_key(*f))
            {
                return Err(HandlerError::Typed(
                    422,
                    "playback_request_invalid",
                    "Playback open requires offer_id, owner_id, encoder_id, and destination_id",
                ));
            }
            let field = |name: &str| -> Result<String, HandlerError> {
                let value = object
                    .get(name)
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if value.is_empty() || value.len() > 256 {
                    return Err(HandlerError::Typed(
                        422,
                        "playback_request_invalid",
                        "Playback open identifiers must be non-empty",
                    ));
                }
                Ok(value)
            };
            let offer_id = field("offer_id")?;
            let owner_id = field("owner_id")?;
            let encoder_id = field("encoder_id")?;
            let destination_id = field("destination_id")?;
            if offer_id != OFFER_ID {
                return Err(HandlerError::Typed(
                    404,
                    "offer_unavailable",
                    "Ready media offer is unavailable",
                ));
            }
            let mut guard = state.lock().unwrap();
            if guard
                .leases
                .values()
                .any(|lease| lease.active && lease.owner_id == owner_id)
            {
                return Err(HandlerError::Typed(
                    409,
                    "playback_lease_conflict",
                    "An active playback lease already exists for this owner",
                ));
            }
            if encoder_id != "direct" {
                let valid_hls = guard
                    .hls_sessions
                    .get(&encoder_id)
                    .map(|hls| !hls.closed && hls.offer_id == offer_id)
                    .unwrap_or(false);
                if !valid_hls {
                    return Err(HandlerError::Typed(
                        404,
                        "encoder_unavailable",
                        "Selected encoder session is unavailable",
                    ));
                }
            }
            let generation = {
                let entry = guard.owner_generations.entry(owner_id.clone()).or_insert(0);
                *entry += 1;
                *entry
            };
            let session_id = random_hex(16);
            let lease_token = random_hex(24);
            guard.leases.insert(
                session_id.clone(),
                FakeLease {
                    session_id: session_id.clone(),
                    offer_id,
                    owner_id,
                    encoder_id,
                    destination_id,
                    generation,
                    lease_token: lease_token.clone(),
                    last_sequence: 0,
                    state: "opening".into(),
                    active: true,
                    events: Vec::new(),
                    last_renewed: Instant::now(),
                },
            );
            let delay = guard.open_response_delay;
            let response = json_status(
                200,
                json!({
                    "session_id": session_id,
                    "generation": generation,
                    "lease_token": lease_token
                }),
            );
            drop(guard);
            if !delay.is_zero() {
                thread::sleep(delay);
            }
            Ok(response)
        }
        ("POST", "/api/v1/media/playback/event") => {
            let parsed: Value = serde_json::from_slice(body).map_err(|_| {
                HandlerError::Typed(422, "playback_event_invalid", "Request body must be valid JSON")
            })?;
            let object = parsed.as_object().ok_or_else(|| {
                HandlerError::Typed(422, "playback_event_invalid", "Request body must be an object")
            })?;
            let expected_fields = [
                "session_id",
                "generation",
                "lease_token",
                "sequence",
                "event",
                "position_ms",
            ];
            if object.len() != expected_fields.len()
                || !expected_fields.iter().all(|f| object.contains_key(*f))
            {
                return Err(HandlerError::Typed(
                    422,
                    "playback_event_invalid",
                    "Playback event fields are invalid",
                ));
            }
            let session_id = object
                .get("session_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let generation = object
                .get("generation")
                .and_then(|v| v.as_u64())
                .ok_or_else(|| {
                    HandlerError::Typed(422, "playback_event_invalid", "generation is invalid")
                })?;
            let lease_token = object
                .get("lease_token")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let sequence = object.get("sequence").and_then(|v| v.as_u64()).ok_or_else(|| {
                HandlerError::Typed(422, "playback_event_invalid", "sequence is invalid")
            })?;
            let event = object
                .get("event")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if !matches!(
                event.as_str(),
                "playing" | "paused" | "seeked" | "ended" | "failed" | "heartbeat" | "closed" | "lost"
            ) {
                return Err(HandlerError::Typed(
                    422,
                    "playback_event_invalid",
                    "event is invalid",
                ));
            }
            let position_ms = object
                .get("position_ms")
                .and_then(|v| v.as_u64())
                .ok_or_else(|| {
                    HandlerError::Typed(422, "playback_event_invalid", "position_ms is invalid")
                })?;
            let mut guard = state.lock().unwrap();
            if event == "closed" {
                if let Some(status) = guard.transient_close_failure.take() {
                    return Err(HandlerError::Status(
                        status,
                        "transient close failure".into(),
                    ));
                }
            }
            let ttl = guard.lease_ttl;
            let Some(lease) = guard.leases.get_mut(&session_id) else {
                return Err(HandlerError::Typed(
                    404,
                    "lease_unavailable",
                    "Playback lease is unavailable",
                ));
            };
            if lease.lease_token != lease_token || lease.generation != generation {
                return Err(HandlerError::Typed(
                    409,
                    "lease_stale",
                    "Playback lease token or generation is stale",
                ));
            }
            if lease.active && lease.last_renewed.elapsed() > ttl {
                lease.active = false;
                lease.state = "lost".into();
            }
            if !lease.active {
                // Matches the controller: ended, failed, closed, and lost are
                // terminal release events and no later event is accepted.
                return Err(HandlerError::Typed(
                    409,
                    "lease_lost",
                    "Playback session is no longer active",
                ));
            }
            if sequence == 0 || sequence <= lease.last_sequence {
                return Err(HandlerError::Typed(
                    409,
                    "lease_sequence_stale",
                    "Playback event sequence must be strictly increasing from 1",
                ));
            }
            lease.last_sequence = sequence;
            lease.events.push((event.clone(), position_ms));
            if event == "heartbeat" {
                lease.last_renewed = Instant::now();
            } else if event != "seeked" {
                // playing/paused/ended/failed/closed/lost become the observed
                // lease state; ended/failed/closed/lost are terminal.
                lease.state = event.clone();
                if matches!(event.as_str(), "ended" | "failed" | "closed" | "lost") {
                    lease.active = false;
                }
            }
            let state_value = lease.state.clone();
            let mut response_generation = lease.generation;
            let mut response_sequence = sequence;
            let delay = if event == "heartbeat" {
                guard.heartbeat_response_delay.unwrap_or(guard.event_response_delay)
            } else {
                guard.event_response_delay
            };
            if guard.mismatch_next_generation {
                guard.mismatch_next_generation = false;
                response_generation = response_generation.wrapping_add(1);
            }
            if guard.mismatch_next_sequence {
                guard.mismatch_next_sequence = false;
                response_sequence = response_sequence.wrapping_add(1);
            }
            drop(guard);
            if !delay.is_zero() {
                thread::sleep(delay);
            }
            Ok(json_status(
                200,
                json!({
                    "state": state_value,
                    "generation": response_generation,
                    "sequence": response_sequence
                }),
            ))
        }
        _ => Err(HandlerError::Status(
            404,
            format!("fake controller does not implement {method} {path}"),
        )),
    }
}

fn json_ok(value: Value) -> Response<std::io::Cursor<Vec<u8>>> {
    json_status(200, value)
}

fn json_status(status: u16, value: Value) -> Response<std::io::Cursor<Vec<u8>>> {
    let body = serde_json::to_vec(&value).unwrap();
    Response::from_data(body)
        .with_status_code(status)
        .with_header(header("Content-Type", "application/json"))
}

fn serve_bytes(
    content_type: &str,
    data: &[u8],
    allow_range: bool,
    etag: Option<&str>,
    range: Option<&str>,
    if_range: Option<&str>,
) -> Response<std::io::Cursor<Vec<u8>>> {
    let total = data.len();
    let mut status = 200u16;
    let mut body: Vec<u8> = data.to_vec();
    let mut content_range: Option<String> = None;
    let mut range_value = if allow_range { range } else { None };
    if let Some(if_range) = if_range {
        if Some(if_range) != etag {
            range_value = None;
        }
    }
    if let Some(range_value) = range_value {
        if let Some(spec) = range_value.strip_prefix("bytes=") {
            if !spec.contains(',') {
                if let Some((start, end)) = spec.split_once('-') {
                    let parsed = match (start.is_empty(), end.is_empty()) {
                        (false, false) => match (start.parse::<usize>(), end.parse::<usize>()) {
                            (Ok(s), Ok(e)) if s <= e && s < total => Some((s, e.min(total - 1))),
                            _ => None,
                        },
                        (true, false) => match end.parse::<usize>() {
                            Ok(suffix) if suffix > 0 => {
                                let s = total.saturating_sub(suffix);
                                Some((s, total - 1))
                            }
                            _ => None,
                        },
                        (false, true) => match start.parse::<usize>() {
                            Ok(s) if s < total => Some((s, total - 1)),
                            _ => None,
                        },
                        _ => None,
                    };
                    if let Some((s, e)) = parsed {
                        status = 206;
                        body = data[s..=e].to_vec();
                        content_range = Some(format!("bytes {s}-{e}/{total}"));
                    } else {
                        let mut response = Response::from_data(Vec::new())
                            .with_status_code(416)
                            .with_header(header("Content-Range", &format!("bytes */{total}")));
                        if let Some(etag) = etag {
                            response = response.with_header(header("ETag", etag));
                        }
                        return response;
                    }
                }
            }
        }
        if status == 200 {
            // Invalid multi-range or unit: treat as unsatisfiable like the controller.
            let mut response = Response::from_data(Vec::new())
                .with_status_code(416)
                .with_header(header("Content-Range", &format!("bytes */{total}")));
            if let Some(etag) = etag {
                response = response.with_header(header("ETag", etag));
            }
            return response;
        }
    }
    let mut response = Response::from_data(body)
        .with_status_code(status)
        .with_header(header("Content-Type", content_type))
        .with_header(header("Accept-Ranges", "bytes"))
        .with_header(header("Cache-Control", "private, no-store"));
    if let Some(etag) = etag {
        response = response.with_header(header("ETag", etag));
    }
    if let Some(content_range) = content_range {
        response = response.with_header(header("Content-Range", &content_range));
    }
    response
}

fn catalog_item() -> Value {
    json!({
        "provider": "ozma-local",
        "provider_item_id": PROVIDER_ITEM_ID,
        "principal_scope": "viewer:test",
        "title": "Synthetic Clip",
        "media_type": "movie",
        "release_year": 2026,
        "provider_ids": {},
        "raw_reference": {},
        "source_revision": "r1",
        "observed_at": "2026-12-24T00:00:00+00:00",
        "freshness": "fresh",
        "media_identity": {
            "work_id": WORK_ID,
            "edition_id": EDITION_ID,
            "identity_namespace": "ozma-asset",
            "identity_value": PROVIDER_ITEM_ID
        }
    })
}

fn offer_json(edition_override: Option<&str>) -> Value {
    json!({
        "offer_id": OFFER_ID,
        "work_id": WORK_ID,
        "edition_id": edition_override.unwrap_or(EDITION_ID),
        "rendition_id": "h264-180p",
        "provider": "ozma-local",
        "provider_item_id": PROVIDER_ITEM_ID,
        "principal_scope": "viewer:test",
        "source_revision": "r1",
        "readiness": "ready",
        "observed_at": "2026-12-24T00:00:00+00:00",
        "width": 320,
        "height": 180,
        "video_codec": "h264",
        "audio_track_ids": ["1", "2"],
        "subtitle_track_ids": ["3"],
        "verified_readiness_evidence": null,
        "activation_time_ms": null,
        "activation_estimate_evidence": null
    })
}

fn progress_json(work_id: &str, edition_id: &str, position_ms: u64, duration_ms: u64) -> Value {
    json!({
        "principal_scope": "viewer:test",
        "work_id": work_id,
        "edition_id": edition_id,
        "position_ms": position_ms,
        "duration_ms": duration_ms,
        "watched": false,
        "updated_at": "2026-12-24T00:00:00+00:00"
    })
}

/// Process-level argv inspection used to prove no credential reaches mv
/// command lines. Returns matching command lines.
pub fn process_cmdlines_containing(needle: &str) -> Vec<String> {
    let mut hits = Vec::new();
    let Ok(entries) = fs::read_dir("/proc") else {
        return hits;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let path = entry.path().join("cmdline");
        let Ok(bytes) = fs::read(path) else { continue };
        if bytes.is_empty() {
            continue;
        }
        let text = String::from_utf8_lossy(&bytes).replace('\0', " ");
        if text.contains(needle) {
            hits.push(format!("pid {name}: {text}"));
        }
    }
    hits
}

/// Query a headless mpv instance for a real non-default audio-device name.
pub fn first_non_default_mpv_audio_device() -> String {
    let mpv = ozma_media_native::mpv::MpvBackend::start(&ozma_media_native::mpv::MpvConfig {
        binary: "mpv".into(),
        headless: true,
        extra_args: Vec::new(),
        startup_timeout: Duration::from_secs(5),
    })
    .expect("start mpv to list audio devices");
    let names = mpv.audio_device_names().expect("list mpv audio devices");
    let _ = mpv.shutdown();
    names
        .into_iter()
        .find(|name| name != "auto")
        .expect("at least one non-default mpv audio device")
}

pub fn wait_until<F: FnMut() -> bool>(mut predicate: F, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if predicate() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// Recursively assert a sentinel never appears in files under a directory.
pub fn directory_contains(dir: &Path, needle: &str) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if directory_contains(&path, needle) {
                return true;
            }
        } else if let Ok(bytes) = fs::read(&path) {
            if String::from_utf8_lossy(&bytes).contains(needle) {
                return true;
            }
        }
    }
    false
}

#[allow(dead_code)]
fn unused_method_guard(method: &Method) -> bool {
    matches!(method, Method::Get)
}
