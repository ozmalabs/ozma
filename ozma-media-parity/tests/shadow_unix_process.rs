// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Real Unix process-boundary qualification for the offline shadow read
//! projection: a test-only Rust worker binary connects to the real
//! `ozma-capability` host with `CapabilityRuntime::connect_unix`, using a
//! signed test manifest and synthetic read-only snapshot written only in a
//! temporary directory. No production registration, controller, provider,
//! network, credential or live service is used.

#![cfg(unix)]

#[path = "shadow_unix/edge.rs"]
mod edge;

#[path = "shadow_unix/index.rs"]
mod index;

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command as ProcessCommand, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ozma_capability::context::{AuthMethod, Principal, PrincipalId, PrincipalKind};
use ozma_capability::fault::Fault;
use ozma_capability::host::{
    Authenticated, CallBody, Host, HostConfig, HttpCall, HttpOutcome, NoCoreService, ReplyBody,
    RouteLookup,
};
use ozma_capability::manifest::{ManifestDocument, Method};
use ozma_capability::scopes::Scope;
use ozma_capability::signing::{sign_with_seed, ManifestKey, ManifestVerifier};
use ozma_media_parity::fixture::{harness_path, parse_json_file};
use ozma_media_parity::shadow::{
    assert_projected_matches_observed, ShadowAuthDescriptor, ShadowObservationsFixture,
    ShadowObservedResponse, ShadowProjectedResponse, ShadowRequest, ShadowSnapshot,
    SHADOW_OBSERVATIONS_SCHEMA,
};
use ozma_media_parity::wire::strict_parse;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;

const CAPABILITY_ID: &str = "media-shadow-fixture";
const SIGNING_SEED: [u8; 32] = [0x5a; 32];
const SIGNING_KEY_ID: &str = "shadow-fixture-key";
const NEGATIVE_SCHEMA: &str = "org.ozma.media.shadow-read-negative-fixtures/1";
const REFERENCE_READ_SCHEMA: &str = "org.ozma.media.shadow-reference-read/1";

static WORKSPACE_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempWorkspace {
    path: PathBuf,
}

impl TempWorkspace {
    fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;
        let sequence = WORKSPACE_COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "ozma-shadow-unix-{}-{sequence}",
            std::process::id()
        ));
        fs::create_dir(&path).expect("create temporary shadow workspace");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700))
            .expect("restrict temporary shadow workspace");
        Self { path }
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn manifest_json(contract_minor: u32) -> Value {
    json!({
        "id": CAPABILITY_ID,
        "version": "0.1.0",
        "contract": {"major": 1, "minor": contract_minor},
        "implementation": "rust-process",
        "origin": {"kind": "in-tree"},
        "entrypoint": CAPABILITY_ID,
        "provides": [],
        "requires": [],
        "routes": [
            {
                "id": "media.shadow.browse",
                "path": "/api/v1/media/catalog/browse",
                "methods": ["GET"],
                "auth": "required",
                "scope": "read",
                "kind": "http"
            },
            {
                "id": "media.shadow.continue-watching",
                "path": "/api/v1/media/continue-watching",
                "methods": ["GET"],
                "auth": "required",
                "scope": "read",
                "kind": "http"
            },
            {
                "id": "media.shadow.playback",
                "path": "/api/v1/media/playback",
                "methods": ["GET"],
                "auth": "required",
                "scope": "read",
                "kind": "http"
            },
            {
                "id": "media.shadow.progress",
                "path": "/api/v1/media/progress",
                "methods": ["GET"],
                "auth": "required",
                "scope": "read",
                "kind": "http"
            }
        ],
        "events": {"publish": [], "subscribe": []},
        "resources": [],
        "dispatch": {
            "template": {"id": format!("controller.{CAPABILITY_ID}"), "revision": "1"},
            "instance_key": "singleton"
        },
        "lifecycle": {"health_timeout_ms": 2000, "drain_timeout_ms": 500}
    })
}

fn signed_manifest_bytes(contract_minor: u32) -> (Vec<u8>, Vec<u8>) {
    let mut doc = ManifestDocument::from_value(json!({
        "schema": "org.ozma.controller-capability/1",
        "manifest": manifest_json(contract_minor),
        "signatures": [{"algorithm": "ed25519", "key_id": "placeholder", "signature": "00"}]
    }))
    .unwrap();
    doc.signatures.clear();
    let public_key = sign_with_seed(&mut doc, "ml-dsa-65", SIGNING_KEY_ID, &SIGNING_SEED).unwrap();
    let verified = ManifestDocument::from_value(doc.to_value()).unwrap();
    (
        serde_json::to_vec(&verified.to_value()).unwrap(),
        public_key,
    )
}

struct UnixShadowProcess {
    workspace: TempWorkspace,
    manifest_path: PathBuf,
    snapshot_path: PathBuf,
    socket_path: PathBuf,
    work_log_path: PathBuf,
    host: Option<Host>,
    listener: Option<JoinHandle<()>>,
    child: Option<Child>,
    generation: u64,
    launch_handle: String,
    manifest_bytes: Vec<u8>,
    snapshot_bytes: Vec<u8>,
}

impl UnixShadowProcess {
    async fn spawn(snapshot: &ShadowSnapshot, public_key: Vec<u8>, delay_ms: Option<u64>) -> Self {
        Self::spawn_with_index(snapshot, public_key, delay_ms, None).await
    }

    async fn spawn_with_index(
        snapshot: &ShadowSnapshot,
        public_key: Vec<u8>,
        delay_ms: Option<u64>,
        index: Option<(&std::path::Path, &str, &str)>,
    ) -> Self {
        let workspace = TempWorkspace::new();
        let manifest_path = workspace.path.join("manifest.json");
        let snapshot_path = workspace.path.join("snapshot.json");
        let socket_path = workspace.path.join("capabilities.sock");
        let work_log_path = workspace.path.join("worker.log");
        let (manifest_bytes, _) = signed_manifest_bytes(6);
        let snapshot_bytes = serde_json::to_vec(snapshot).expect("snapshot serializes");
        fs::write(&manifest_path, &manifest_bytes).expect("write temporary signed manifest");
        fs::write(&snapshot_path, &snapshot_bytes).expect("write temporary snapshot");

        let loaded = ManifestDocument::from_slice(
            &fs::read(&manifest_path).expect("read temporary signed manifest"),
        )
        .expect("temporary signed manifest parses strictly");
        let verifier = ManifestVerifier::default_policy(&[ManifestKey {
            algorithm: "ml-dsa-65".to_string(),
            key_id: SIGNING_KEY_ID.to_string(),
            public_key,
        }])
        .unwrap();
        let mut config = HostConfig::new(ozma_controller::legacy::media_abi16_descriptor());
        config.connect_timeout = Duration::from_secs(5);
        let host = Host::new(config, verifier, Arc::new(NoCoreService));
        let listener = host
            .serve_unix(&socket_path)
            .expect("host listens on temporary Unix socket");
        let ticket = host
            .admit(&loaded)
            .expect("host admits temporary signed test manifest");

        let log_file = fs::File::create(&work_log_path).expect("create worker log");
        let mut command = Command::new(env!("CARGO_BIN_EXE_ozma-shadow-unix-worker"));
        command
            .env_clear()
            .kill_on_drop(true)
            .envs(host.launch_environment(&ticket))
            .env("OZMA_SHADOW_MANIFEST", &manifest_path)
            .env("OZMA_SHADOW_SNAPSHOT", &snapshot_path)
            .env_remove("OZMA_SHADOW_HTTP_DELAY_MS")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log_file));
        if let Some(delay_ms) = delay_ms {
            command.env("OZMA_SHADOW_HTTP_DELAY_MS", delay_ms.to_string());
        }
        if let Some((root, filename, kind)) = index {
            use std::os::unix::fs::MetadataExt;
            let db = fs::symlink_metadata(root.join(filename)).unwrap();
            assert!(db.is_file());
            command
                .current_dir(root)
                .env(format!("OZMA_SHADOW_{kind}_DEVICE"), db.dev().to_string())
                .env(format!("OZMA_SHADOW_{kind}_INODE"), db.ino().to_string());
            if kind == "PLAYBACK" {
                let media = fs::symlink_metadata(root.join("progress.sqlite")).unwrap();
                assert!(media.is_file());
                command
                    .env("OZMA_SHADOW_INDEX_DEVICE", media.dev().to_string())
                    .env("OZMA_SHADOW_INDEX_INODE", media.ino().to_string());
            }
        }
        let child = command.spawn().expect("spawn test-only shadow worker");
        host.activate(&ticket).await.unwrap_or_else(|error| {
            panic!(
                "worker failed to connect/activate over Unix socket: {error}; log={:?}",
                fs::read_to_string(&work_log_path).unwrap_or_default()
            )
        });
        assert_eq!(
            host.negotiated_minor(CAPABILITY_ID, ticket.generation),
            Some(6),
            "real Unix process worker negotiated ABI 1.6"
        );
        Self {
            workspace,
            manifest_path,
            snapshot_path,
            socket_path,
            work_log_path,
            host: Some(host),
            listener: Some(listener),
            child: Some(child),
            generation: ticket.generation,
            launch_handle: ticket.launch_handle,
            manifest_bytes,
            snapshot_bytes,
        }
    }

    fn host(&self) -> &Host {
        self.host.as_ref().expect("host present")
    }

    async fn wait_child(&mut self, timeout: Duration) -> std::process::ExitStatus {
        let child = self.child.as_mut().expect("worker child present");
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = child.try_wait().expect("poll worker child") {
                self.child = None;
                return status;
            }
            if Instant::now() >= deadline {
                let _ = child.start_kill();
                let status = child.wait().await.ok();
                self.child = None;
                panic!("worker did not exit within {timeout:?}: {status:?}");
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn abort_listener(&mut self) {
        if let Some(listener) = self.listener.take() {
            listener.abort();
            let _ = listener.await;
        }
        if self.socket_path.exists() {
            let _ = fs::remove_file(&self.socket_path);
        }
        assert!(
            !self.socket_path.exists(),
            "temporary Unix socket is removed on teardown"
        );
    }

    fn assert_files_unchanged(&self) {
        assert_eq!(
            fs::read(&self.manifest_path).expect("read temporary manifest"),
            self.manifest_bytes,
            "temporary signed manifest must be unchanged"
        );
        assert_eq!(
            fs::read(&self.snapshot_path).expect("read temporary snapshot"),
            self.snapshot_bytes,
            "read-only snapshot must be unchanged"
        );
    }

    async fn graceful_shutdown(mut self) {
        let host = self.host.take().expect("host present");
        host.unload(CAPABILITY_ID)
            .await
            .expect("host unload closes worker connection");
        let status = self.wait_child(Duration::from_secs(5)).await;
        assert!(
            status.success(),
            "worker exits cleanly after host unload: {status:?}; log={:?}",
            fs::read_to_string(&self.work_log_path).unwrap_or_default()
        );
        assert!(!host.handle_valid(&self.launch_handle));
        self.abort_listener().await;
        let path = self.workspace.path.clone();
        drop(self);
        assert!(!path.exists(), "temporary workspace is removed strictly");
    }

    async fn finish_after_worker_exit(mut self) {
        self.assert_files_unchanged();
        self.abort_listener().await;
        let path = self.workspace.path.clone();
        drop(self);
        assert!(!path.exists(), "temporary workspace is removed strictly");
    }
}

impl Drop for UnixShadowProcess {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.start_kill();
        }
        if let Some(listener) = self.listener.take() {
            listener.abort();
        }
    }
}

fn authenticated(auth: &ShadowAuthDescriptor) -> Authenticated {
    let kind = match auth.principal_kind.as_str() {
        "user" => PrincipalKind::User,
        "node" => PrincipalKind::Node,
        other => panic!("unsupported fixture principal kind {other}"),
    };
    let scopes = auth
        .scopes
        .iter()
        .map(|scope| match scope.as_str() {
            "read" => Scope::Read,
            "write" => Scope::Write,
            "admin" => Scope::Admin,
            other => panic!("unsupported fixture scope {other}"),
        })
        .collect();
    let method = match auth.auth_method.as_str() {
        "jwt" => AuthMethod::Jwt,
        "none" => AuthMethod::None,
        other => panic!("unsupported fixture auth method {other}"),
    };
    Authenticated {
        principal: Principal {
            kind,
            id: PrincipalId::new(auth.principal_id.clone()).unwrap(),
        },
        scopes,
        session: None,
        auth_method: Some(method),
    }
}

fn call_for(request: &ShadowRequest, request_id: Option<&str>) -> HttpCall {
    let method = Method::parse(&request.method)
        .unwrap_or_else(|| panic!("fixture method is invalid: {}", request.method));
    HttpCall {
        method,
        path: request.path.clone(),
        query: request.query.clone(),
        headers: Vec::new(),
        body: CallBody::Empty,
        content_length: None,
        auth: request.auth.as_ref().map(authenticated),
        request_id: request_id.map(str::to_string),
        upgrade: false,
        client_cert: None,
    }
}

fn outcome_to_projected(outcome: HttpOutcome) -> ShadowProjectedResponse {
    match outcome {
        HttpOutcome::Response {
            status,
            headers,
            body,
        } => {
            let bytes = match body {
                ReplyBody::Bytes(bytes) => bytes,
                other => panic!("unexpected streamed shadow answer: {other:?}"),
            };
            let body: Value = serde_json::from_slice(&bytes)
                .unwrap_or_else(|error| panic!("shadow response is not JSON: {error}"));
            let cache_control = headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("cache-control"))
                .map(|(_, value)| value.clone());
            ShadowProjectedResponse {
                status,
                cache_control,
                body,
            }
        }
        HttpOutcome::Unauthenticated => ShadowProjectedResponse::unauthenticated(),
        HttpOutcome::Fault(Fault::Denied) => ShadowProjectedResponse::insufficient_scope(),
        HttpOutcome::NotFound => ShadowProjectedResponse {
            status: 404,
            cache_control: None,
            body: json!({"detail": "Not Found"}),
        },
        HttpOutcome::MethodNotAllowed => ShadowProjectedResponse {
            status: 405,
            cache_control: None,
            body: json!({"detail": "Method Not Allowed"}),
        },
        other => panic!("unexpected host outcome for shadow read: {other:?}"),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PythonReferenceRead {
    schema: String,
    nonce: String,
    scenario: String,
    read_requests: u64,
    mutation_requests: u64,
    temporary_workspace_removed: bool,
    request: ShadowRequest,
    response: ShadowObservedResponse,
}

fn run_python_reference_read(
    nonce: &str,
    scenario: &str,
    changes: &[Value],
    request: &ShadowRequest,
) -> PythonReferenceRead {
    let spec = json!({
        "schema": REFERENCE_READ_SCHEMA,
        "nonce": nonce,
        "scenario": scenario,
        "changes": changes,
        "request": request,
    });
    let script = harness_path("scripts/shadow_controller_capture.py");
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_string());
    let mut child = ProcessCommand::new(&python)
        .arg(&script)
        .arg("--reference-read")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|error| {
            panic!("launch {python} disposable Python reference read: {error}")
        });
    child
        .stdin
        .as_mut()
        .expect("reference read stdin is piped")
        .write_all(spec.to_string().as_bytes())
        .expect("write disposable reference read spec");
    let output = child
        .wait_with_output()
        .expect("wait for disposable Python reference read");
    assert!(
        output.status.success(),
        "disposable Python reference read failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = std::str::from_utf8(&output.stdout).expect("reference read output is UTF-8");
    for forbidden in ["lease_token", "Bearer ", "token_digest", "jwt-key"] {
        assert!(
            !stdout.contains(forbidden),
            "disposable reference read leaked forbidden marker {forbidden}"
        );
    }
    let value = strict_parse(stdout).expect("disposable reference read emits strict JSON");
    let parsed: PythonReferenceRead =
        serde_json::from_value(value).expect("reference read output matches schema");
    assert_eq!(parsed.schema, REFERENCE_READ_SCHEMA);
    assert_eq!(parsed.nonce, nonce);
    assert_eq!(parsed.scenario, scenario);
    assert_eq!(parsed.read_requests, 1);
    assert_eq!(
        parsed.mutation_requests, 0,
        "disposable reference read is GET-only and never replays mutations"
    );
    assert!(
        parsed.temporary_workspace_removed,
        "disposable reference workspace is strictly removed"
    );
    assert_eq!(
        parsed.request, *request,
        "disposable reference read served exactly the requested GET"
    );
    parsed
}

enum QualifiedRead {
    HostProjection,
    PythonReferenceFallback(Box<PythonReferenceRead>),
}

async fn qualified_read_with_python_fallback(
    host: &Host,
    request: &ShadowRequest,
    expected_host_reference: &ShadowObservedResponse,
    request_id: &str,
    scenario: &str,
    changes: &[Value],
) -> QualifiedRead {
    match host.http(call_for(request, Some(request_id))).await {
        HttpOutcome::Fault(Fault::Unavailable) | HttpOutcome::Fault(Fault::Uncertain) => {
            QualifiedRead::PythonReferenceFallback(Box::new(run_python_reference_read(
                request_id, scenario, changes, request,
            )))
        }
        other => {
            let projected = outcome_to_projected(other);
            assert_projected_matches_observed(
                &projected,
                expected_host_reference,
                "Unix worker projection vs Python reference",
            );
            QualifiedRead::HostProjection
        }
    }
}

fn load_fixture() -> ShadowObservationsFixture {
    let fixture = parse_json_file::<ShadowObservationsFixture>(&harness_path(
        "fixtures/shadow-read-observations.json",
    ))
    .expect("checked-in shadow fixture parses strictly");
    assert_eq!(fixture.schema, SHADOW_OBSERVATIONS_SCHEMA);
    assert_eq!(fixture.scenarios.len(), 8);
    fixture
}

fn active_scenario(
    fixture: &ShadowObservationsFixture,
) -> &ozma_media_parity::shadow::ShadowScenario {
    fixture
        .scenarios
        .iter()
        .find(|scenario| scenario.id == "active-continue-watching-and-playback")
        .expect("active scenario present")
}

fn progress_scenario(
    fixture: &ShadowObservationsFixture,
) -> &ozma_media_parity::shadow::ShadowScenario {
    fixture
        .scenarios
        .iter()
        .find(|scenario| scenario.id == "provider-progress-and-viewer-scope")
        .expect("progress scenario present")
}

fn observation<'a>(
    scenario: &'a ozma_media_parity::shadow::ShadowScenario,
    id: &str,
) -> &'a ozma_media_parity::shadow::ShadowObservation {
    scenario
        .observations
        .iter()
        .find(|observation| observation.id == id)
        .unwrap_or_else(|| panic!("missing observation {}", id))
}

fn changed_watched_progress() -> Vec<Value> {
    vec![json!({
        "op": "save_progress",
        "work_id": "movie:tmdb:1002",
        "edition_id": "jellyfin:fx-b",
        "position_ms": 175_000,
        "duration_ms": 180_000,
        "at_offset_ms": -30_000,
    })]
}

fn changed_revoked_playback_grant() -> Vec<Value> {
    vec![json!({
        "op": "revoke_grant",
        "grant_id": "grant:fixture:fx-a",
        "at_offset_ms": -1_000,
    })]
}

fn reference_body_without_fresh_timestamps(path: &str, body: &Value) -> Value {
    let mut body = body.clone();
    if path == "/api/v1/media/continue-watching" {
        if let Some(items) = body.get_mut("items").and_then(Value::as_array_mut) {
            for item in items {
                if let Some(object) = item.as_object_mut() {
                    object.remove("updated_at");
                }
            }
        }
    } else if path == "/api/v1/media/progress" {
        if let Some(progress) = body.get_mut("progress").and_then(Value::as_object_mut) {
            progress.remove("updated_at");
        }
    }
    body
}

fn assert_reference_matches_captured(
    reference: &ShadowObservedResponse,
    captured: &ShadowObservedResponse,
    path: &str,
    label: &str,
) {
    assert_eq!(reference.status, captured.status, "{label}: status");
    assert_eq!(
        reference.cache_control, captured.cache_control,
        "{label}: cache-control"
    );
    assert_eq!(
        reference_body_without_fresh_timestamps(path, &reference.body),
        reference_body_without_fresh_timestamps(path, &captured.body),
        "{label}: body semantics"
    );
}

fn continue_watching_titles(response: &ShadowObservedResponse) -> Vec<&str> {
    response.body["items"]
        .as_array()
        .unwrap_or_else(|| panic!("continue-watching response missing items: {:?}", response))
        .iter()
        .map(|item| {
            item["title"]
                .as_str()
                .unwrap_or_else(|| panic!("continue-watching item missing title: {item}"))
        })
        .collect()
}

fn mutation_routes() -> Vec<Value> {
    let fixture = parse_json_file::<Value>(&harness_path("fixtures/shadow-negative-fixtures.json"))
        .expect("negative fixture parses");
    assert_eq!(fixture["schema"], NEGATIVE_SCHEMA);
    fixture["mutation_routes"].as_array().unwrap().clone()
}

async fn assert_mutation_routes_refused(host: &Host) {
    let admin = Authenticated {
        principal: Principal {
            kind: PrincipalKind::User,
            id: PrincipalId::new("fixture-user-1").unwrap(),
        },
        scopes: vec![Scope::Admin],
        session: None,
        auth_method: Some(AuthMethod::Jwt),
    };
    for case in mutation_routes() {
        let id = case["id"].as_str().unwrap();
        let method = Method::parse(case["method"].as_str().unwrap()).unwrap();
        let path = case["path"].as_str().unwrap();
        let lookup = host.route_owner(method, path);
        let actual_lookup = match lookup {
            RouteLookup::NotFound => "not_found",
            RouteLookup::MethodNotAllowed => "method_not_allowed",
            other => panic!("{id}: mutation route resolved: {other:?}"),
        };
        assert_eq!(
            actual_lookup,
            case["expected_route_lookup"].as_str().unwrap(),
            "{id}: route lookup"
        );
        let call = HttpCall {
            method,
            path: path.to_string(),
            query: String::new(),
            headers: Vec::new(),
            body: CallBody::Empty,
            content_length: None,
            auth: Some(admin.clone()),
            request_id: None,
            upgrade: false,
            client_cert: None,
        };
        let outcome = host.http(call).await;
        let status = match outcome {
            HttpOutcome::NotFound => 404,
            HttpOutcome::MethodNotAllowed => 405,
            other => panic!("{id}: mutation was dispatched or changed outcome: {other:?}"),
        };
        assert_eq!(
            status,
            case["expected_status"].as_u64().unwrap() as u16,
            "{id}: status"
        );
    }
}

#[tokio::test]
async fn unix_process_abi16_serves_paired_gets_and_refuses_mutations() {
    let fixture = load_fixture();
    let (_, public_key) = signed_manifest_bytes(6);
    let observation_total: usize = fixture
        .scenarios
        .iter()
        .map(|scenario| scenario.observations.len())
        .sum();
    assert_eq!(observation_total, 52);

    for scenario in &fixture.scenarios {
        let process = UnixShadowProcess::spawn(&scenario.snapshot, public_key.clone(), None).await;
        let host = process.host();
        let manifest = host
            .serving_manifest(CAPABILITY_ID, process.generation)
            .expect("serving manifest present");
        assert_eq!(manifest.contract.major, 1);
        assert_eq!(manifest.contract.minor, 6);
        assert_eq!(manifest.routes.len(), 4);
        for route in &manifest.routes {
            assert_eq!(route.methods, vec![Method::Get]);
            assert_eq!(route.scope, Some(Scope::Read));
            assert!(!route.is_unauthenticated());
            assert!(!route.is_write_route());
        }
        assert_eq!(
            host.negotiated_minor(CAPABILITY_ID, process.generation),
            Some(6),
            "{}: negotiated over real Unix socket",
            scenario.id
        );
        if scenario.id == "active-continue-watching-and-playback" {
            assert_mutation_routes_refused(host).await;
            process.assert_files_unchanged();
        }
        for observation in &scenario.observations {
            let projected = match host.http(call_for(&observation.request, None)).await {
                HttpOutcome::Fault(Fault::Unavailable) | HttpOutcome::Fault(Fault::Uncertain) => {
                    panic!(
                        "{}::{}: worker failed before serving read",
                        scenario.id, observation.id
                    )
                }
                other => outcome_to_projected(other),
            };
            assert_projected_matches_observed(
                &projected,
                &observation.response,
                &format!("unix::{}::{}", scenario.id, observation.id),
            );
        }
        process.assert_files_unchanged();
        process.graceful_shutdown().await;
    }
}

#[tokio::test]
async fn unix_worker_disconnect_falls_back_to_disposable_python_reference_reads() {
    let fixture = load_fixture();
    let scenario = active_scenario(&fixture);
    let scenario_id = scenario.id.as_str();
    let progress_fixture = progress_scenario(&fixture);
    let progress_obs = observation(progress_fixture, "progress-native-and-provider");
    let continue_obs = observation(scenario, "continue-watching-allowed");
    let playback_obs = observation(scenario, "playback-allowed");
    let (_, public_key) = signed_manifest_bytes(6);
    let mut process = UnixShadowProcess::spawn(&scenario.snapshot, public_key, None).await;

    // Both paired GETs work over the real process boundary before disconnect.
    match qualified_read_with_python_fallback(
        process.host(),
        &continue_obs.request,
        &continue_obs.response,
        "shadow-unix-before-disconnect-cw",
        scenario_id,
        &[],
    )
    .await
    {
        QualifiedRead::HostProjection => {}
        QualifiedRead::PythonReferenceFallback(_) => panic!("worker unexpectedly unavailable"),
    }
    match qualified_read_with_python_fallback(
        process.host(),
        &playback_obs.request,
        &playback_obs.response,
        "shadow-unix-before-disconnect-playback",
        scenario_id,
        &[],
    )
    .await
    {
        QualifiedRead::HostProjection => {}
        QualifiedRead::PythonReferenceFallback(_) => panic!("worker unexpectedly unavailable"),
    }
    process.assert_files_unchanged();

    // Abruptly lose the worker process. The host closes the generation's
    // routes with `unavailable`; it does not restart or replay work.
    let child = process.child.as_mut().expect("worker running");
    child.start_kill().expect("kill worker process");
    let status = process.wait_child(Duration::from_secs(5)).await;
    assert!(
        !status.success(),
        "abruptly killed worker did not exit cleanly"
    );
    let mut closed = process
        .host()
        .connection_closed(CAPABILITY_ID, process.generation)
        .expect("connection_closed watch present");
    tokio::time::timeout(Duration::from_secs(5), closed.wait_for(|closed| *closed))
        .await
        .expect("connection-closed signal within timeout")
        .expect("connection-closed watch still open");

    // Each unavailable read invokes a fresh disposable Python reference
    // process with its own temporary SQLite index, then tears it down.
    let mut fallback_count = 0;
    for (request_id, scenario_id, obs) in [
        ("shadow-unix-after-disconnect-cw", scenario_id, continue_obs),
        (
            "shadow-unix-after-disconnect-playback",
            scenario_id,
            playback_obs,
        ),
        (
            "shadow-unix-after-disconnect-cw-retry",
            scenario_id,
            continue_obs,
        ),
        (
            "shadow-unix-after-disconnect-progress",
            progress_fixture.id.as_str(),
            progress_obs,
        ),
    ] {
        let decision = qualified_read_with_python_fallback(
            process.host(),
            &obs.request,
            &obs.response,
            request_id,
            scenario_id,
            &[],
        )
        .await;
        match decision {
            QualifiedRead::PythonReferenceFallback(reference) => {
                assert_reference_matches_captured(
                    &reference.response,
                    &obs.response,
                    &obs.request.path,
                    request_id,
                );
                fallback_count += 1;
            }
            QualifiedRead::HostProjection => {
                panic!("{request_id}: dead worker must not serve or replay a projection")
            }
        }
        assert!(
            !process
                .host()
                .request_in_flight(CAPABILITY_ID, process.generation, request_id),
            "{request_id}: no request left in flight or replayed"
        );
    }
    assert_eq!(fallback_count, 4);

    // A changed reference state is respected by a fresh disposable Python
    // read rather than cloning the checked-in captured response.
    let changed_progress = changed_watched_progress();
    let changed_cw_id = "shadow-unix-after-disconnect-cw-changed-progress";
    match qualified_read_with_python_fallback(
        process.host(),
        &continue_obs.request,
        &continue_obs.response,
        changed_cw_id,
        scenario_id,
        &changed_progress,
    )
    .await
    {
        QualifiedRead::PythonReferenceFallback(reference) => {
            assert_eq!(reference.response.status, 200);
            assert_eq!(
                reference.response.cache_control.as_deref(),
                Some("no-store")
            );
            assert_eq!(
                continue_watching_titles(&reference.response),
                vec!["Fixture Feature C", "Fixture Feature A"],
                "changed watched progress is respected by the Python reference read"
            );
            assert_ne!(
                reference_body_without_fresh_timestamps(
                    &continue_obs.request.path,
                    &reference.response.body,
                ),
                reference_body_without_fresh_timestamps(
                    &continue_obs.request.path,
                    &continue_obs.response.body,
                ),
                "changed reference state must not clone the captured answer"
            );
        }
        QualifiedRead::HostProjection => {
            panic!("{changed_cw_id}: dead worker must not serve or replay a projection")
        }
    }
    assert!(!process
        .host()
        .request_in_flight(CAPABILITY_ID, process.generation, changed_cw_id));

    // Changed playback authorization state is also read from fresh Python
    // state: revoking the session grant turns the captured 200 into a 404.
    let changed_grant = changed_revoked_playback_grant();
    let changed_pb_id = "shadow-unix-after-disconnect-playback-changed-grant";
    match qualified_read_with_python_fallback(
        process.host(),
        &playback_obs.request,
        &playback_obs.response,
        changed_pb_id,
        scenario_id,
        &changed_grant,
    )
    .await
    {
        QualifiedRead::PythonReferenceFallback(reference) => {
            assert_eq!(
                reference.response.status, 404,
                "changed revoked grant is respected by the playback reference read"
            );
            assert_eq!(
                reference.response.body,
                json!({"detail": "Playback media offer is unavailable"})
            );
            assert_ne!(reference.response, playback_obs.response);
        }
        QualifiedRead::HostProjection => {
            panic!("{changed_pb_id}: dead worker must not serve or replay a projection")
        }
    }
    assert!(!process
        .host()
        .request_in_flight(CAPABILITY_ID, process.generation, changed_pb_id));

    // Progress reads also reflect changed disposable reference state rather
    // than cloning the captured progress observation.
    let changed_progress = vec![json!({
        "op": "save_progress",
        "work_id": "movie:tmdb:3001",
        "edition_id": "jellyfin:fx-pp-edge",
        "position_ms": 6_000,
        "duration_ms": 12_000,
        "at_offset_ms": -10_000,
    })];
    let changed_progress_id = "shadow-unix-after-disconnect-progress-changed-state";
    match qualified_read_with_python_fallback(
        process.host(),
        &progress_obs.request,
        &progress_obs.response,
        changed_progress_id,
        progress_fixture.id.as_str(),
        &changed_progress,
    )
    .await
    {
        QualifiedRead::PythonReferenceFallback(reference) => {
            assert_eq!(reference.response.status, 200);
            assert_eq!(reference.response.cache_control, None);
            assert_eq!(
                reference.response.body["progress"]["position_ms"], 6_000,
                "changed native progress is read from fresh disposable Python state"
            );
            assert_eq!(reference.response.body["progress"]["watched"], false);
            assert_eq!(
                reference.response.body["provider_progress"]["position_ms"],
                1_234
            );
            assert_ne!(
                reference.response.body["progress"]["position_ms"],
                progress_obs.response.body["progress"]["position_ms"]
            );
        }
        QualifiedRead::HostProjection => {
            panic!("{changed_progress_id}: dead worker must not serve or replay a projection")
        }
    }
    assert!(!process.host().request_in_flight(
        CAPABILITY_ID,
        process.generation,
        changed_progress_id
    ));

    // Mutation routes remain refused and are never forwarded to fallback or
    // replayed against the dead worker.
    assert_mutation_routes_refused(process.host()).await;
    process.assert_files_unchanged();
    process.finish_after_worker_exit().await;
}

#[tokio::test]
async fn unix_worker_fence_resolves_inflight_uncertain_and_does_not_replay() {
    let fixture = load_fixture();
    let scenario = active_scenario(&fixture);
    let scenario_id = scenario.id.as_str();
    let continue_obs = observation(scenario, "continue-watching-allowed");
    let (_, public_key) = signed_manifest_bytes(6);
    let mut process = UnixShadowProcess::spawn(&scenario.snapshot, public_key, Some(400)).await;
    let host = process.host().clone();
    let request_id = "shadow-unix-fence-1";
    let host_for_request = host.clone();
    let request = continue_obs.request.clone();
    let inflight = tokio::spawn(async move {
        host_for_request
            .http(call_for(&request, Some(request_id)))
            .await
    });

    let deadline = Instant::now() + Duration::from_secs(2);
    while !host.request_in_flight(CAPABILITY_ID, process.generation, request_id) {
        assert!(
            Instant::now() < deadline,
            "request never became in-flight before fence"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let fenced = host.fence_generation(CAPABILITY_ID, process.generation);
    assert_eq!(
        fenced,
        vec![request_id.to_string()],
        "fencing reports the outstanding request as uncertain"
    );
    let outcome = tokio::time::timeout(Duration::from_secs(5), inflight)
        .await
        .expect("in-flight request resolves promptly on fence")
        .expect("request task does not panic");
    match outcome {
        HttpOutcome::Fault(Fault::Uncertain) => {}
        other => panic!("fenced in-flight request must resolve uncertain, got {other:?}"),
    }
    let mut closed = host
        .connection_closed(CAPABILITY_ID, process.generation)
        .expect("connection_closed watch present");
    tokio::time::timeout(Duration::from_secs(5), closed.wait_for(|closed| *closed))
        .await
        .expect("fenced connection closed signal")
        .expect("connection-closed watch still open");
    let status = process.wait_child(Duration::from_secs(5)).await;
    assert!(
        status.success(),
        "fenced worker sees closed connection and exits cleanly: {status:?}; log={:?}",
        fs::read_to_string(&process.work_log_path).unwrap_or_default()
    );

    // A retry/read after fence must not resurrect the worker or replay the
    // swallowed request; each retry invokes a disposable Python reference
    // read with fresh synthetic state.
    let decision = qualified_read_with_python_fallback(
        &host,
        &continue_obs.request,
        &continue_obs.response,
        "shadow-unix-fence-1",
        scenario_id,
        &[],
    )
    .await;
    match decision {
        QualifiedRead::PythonReferenceFallback(reference) => {
            assert_reference_matches_captured(
                &reference.response,
                &continue_obs.response,
                &continue_obs.request.path,
                "shadow-unix-fence-1",
            );
        }
        QualifiedRead::HostProjection => {
            panic!("fenced generation must not serve or replay")
        }
    }
    assert!(!host.request_in_flight(CAPABILITY_ID, process.generation, "shadow-unix-fence-1"));

    let changed_progress = changed_watched_progress();
    let retry_id = "shadow-unix-fence-retry";
    match qualified_read_with_python_fallback(
        &host,
        &continue_obs.request,
        &continue_obs.response,
        retry_id,
        scenario_id,
        &changed_progress,
    )
    .await
    {
        QualifiedRead::PythonReferenceFallback(reference) => {
            assert_eq!(reference.response.status, 200);
            assert_eq!(
                reference.response.cache_control.as_deref(),
                Some("no-store")
            );
            assert_eq!(
                continue_watching_titles(&reference.response),
                vec!["Fixture Feature C", "Fixture Feature A"],
                "changed reference state is respected after fencing"
            );
            assert_ne!(
                reference_body_without_fresh_timestamps(
                    &continue_obs.request.path,
                    &reference.response.body,
                ),
                reference_body_without_fresh_timestamps(
                    &continue_obs.request.path,
                    &continue_obs.response.body,
                ),
                "post-fence changed state must not clone the captured answer"
            );
        }
        QualifiedRead::HostProjection => {
            panic!("{retry_id}: fenced generation must not serve or replay")
        }
    }
    assert!(!host.request_in_flight(CAPABILITY_ID, process.generation, retry_id));
    assert_mutation_routes_refused(&host).await;
    process.assert_files_unchanged();
    process.finish_after_worker_exit().await;
}
