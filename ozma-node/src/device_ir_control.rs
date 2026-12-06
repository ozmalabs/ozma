// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Guarded HTTP controls for one externally loaded device-IR artifact.
//!
//! The service deliberately accepts only control names declared by the
//! artifact.  Physical access remains owned by `DeviceIrRuntime` and its
//! allowlisted `BusState`; this module adds no device discovery or raw bus
//! operation endpoint.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::{DefaultBodyLimit, Extension, Json as AxumJson, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use ozma_device_ir::CompiledArtifact;
use serde::Serialize;
use serde_json::json;

use crate::device_ir_runtime::{DeviceIrRuntime, DeviceIrValues};

const MAX_REQUEST_RECORDS: usize = 1024;
const REQUEST_RECORD_TTL: Duration = Duration::from_secs(24 * 60 * 60);

fn request_ledger_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("OZMA_DEVICE_IR_LEDGER_PATH") {
        return Some(PathBuf::from(path));
    }
    if let Some(path) = std::env::var_os("XDG_STATE_HOME") {
        return Some(PathBuf::from(path).join("ozma/device-ir-requests.json"));
    }
    std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join(".local/state/ozma/device-ir-requests.json"))
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct RequestResult {
    params: String,
    status: u16,
    body: serde_json::Value,
    inserted_unix: u64,
    pending: bool,
}

#[derive(Clone)]
pub struct DeviceIrControlService {
    device_id: Arc<str>,
    controls: Arc<BTreeSet<String>>,
    runtime: Arc<DeviceIrRuntime>,
    requests: Arc<Mutex<HashMap<String, RequestResult>>>,
    ledger_path: Option<Arc<PathBuf>>,
    #[cfg(test)]
    action_count: Arc<std::sync::atomic::AtomicUsize>,
}

impl DeviceIrControlService {
    pub fn new(artifact: &CompiledArtifact, runtime: DeviceIrRuntime) -> Self {
        Self::new_with_ledger_path(artifact, runtime, request_ledger_path())
    }

    fn new_with_ledger_path(
        artifact: &CompiledArtifact,
        runtime: DeviceIrRuntime,
        ledger_path: Option<PathBuf>,
    ) -> Self {
        let requests = ledger_path.as_ref().map(load_ledger).unwrap_or_default();
        Self {
            device_id: Arc::from(artifact.device_id.clone()),
            controls: Arc::new(artifact.spec.program.controls.keys().cloned().collect()),
            runtime: Arc::new(runtime),
            requests: Arc::new(Mutex::new(requests)),
            ledger_path: ledger_path.map(Arc::new),
            #[cfg(test)]
            action_count: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }

    pub fn device_id(&self) -> &str {
        &self.device_id
    }
    pub fn runtime(&self) -> &DeviceIrRuntime {
        &self.runtime
    }

    pub fn router(service: Option<Self>) -> Router {
        Router::new()
            .route("/device-ir/:device/control/:control", post(control_handler))
            .route(
                "/api/v1/device-ir/:device/control/:control",
                post(control_handler),
            )
            .route("/device-ir/:device", get(status_handler))
            .route("/api/v1/device-ir/:device", get(status_handler))
            .layer(DefaultBodyLimit::max(16 * 1024))
            .with_state(service)
    }
}

fn load_ledger(path: &PathBuf) -> HashMap<String, RequestResult> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice::<Vec<(String, RequestResult)>>(&bytes)
            .expect("Device IR request ledger is corrupt; refusing unsafe retries")
            .into_iter()
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => HashMap::new(),
        Err(error) => panic!("cannot read Device IR request ledger: {error}"),
    }
}

#[derive(Serialize)]
struct StatusBody<'a> {
    device_id: &'a str,
    controls: &'a BTreeSet<String>,
}

async fn status_handler(
    State(service): State<Option<DeviceIrControlService>>,
    principal: Option<Extension<ozma_api::AuthenticatedPrincipal>>,
    Path(device): Path<String>,
) -> Response {
    let Some(service) = service else {
        return unavailable();
    };
    if device != service.device_id() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"ok": false, "error": "unknown device"})),
        )
            .into_response();
    }
    if !grant_allows(principal.as_ref(), "device-ir.read", &device, "") {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"ok": false, "error": "read grant required"})),
        )
            .into_response();
    }
    Json(StatusBody {
        device_id: service.device_id(),
        controls: &service.controls,
    })
    .into_response()
}

async fn control_handler(
    State(service): State<Option<DeviceIrControlService>>,
    principal: Option<Extension<ozma_api::AuthenticatedPrincipal>>,
    headers: HeaderMap,
    Path((device, control)): Path<(String, String)>,
    body: Option<AxumJson<serde_json::Value>>,
) -> Response {
    let Some(service) = service else {
        return unavailable();
    };
    if device != service.device_id() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"ok": false, "error": "unknown device"})),
        )
            .into_response();
    }
    if !service.controls.contains(&control) {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"ok": false, "error": "unknown control"})),
        )
            .into_response();
    }
    if !grant_allows(principal.as_ref(), "device-ir.action", &device, &control) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"ok": false, "error": "action grant required"})),
        )
            .into_response();
    }
    let params = match parse_params(body.map(|body| body.0).unwrap_or(serde_json::Value::Null)) {
        Ok(params) => params,
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"ok": false, "error": error})),
            )
                .into_response()
        }
    };
    let Some(Extension(principal)) = principal else {
        unreachable!("authorization checked above")
    };
    let request_id = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if request_id.is_empty()
        || request_id.len() > 128
        || !request_id.bytes().all(|b| b.is_ascii_graphic())
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"ok": false, "error": "valid Idempotency-Key required"})),
        )
            .into_response();
    }
    let params_key =
        serde_json::to_string(&values_json(params.clone())).expect("typed params serialize");
    let key = serde_json::to_string(&(
        principal.id.clone(),
        device.clone(),
        control.clone(),
        request_id.to_owned(),
    ))
    .expect("request key serializes");
    let Ok(mut records) = service.requests.lock() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"ok": false, "error": "request ledger unavailable"})),
        )
            .into_response();
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    records.retain(|_, result| {
        result.pending || now.saturating_sub(result.inserted_unix) <= REQUEST_RECORD_TTL.as_secs()
    });
    if let Some(previous) = records.get(&key) {
        if previous.params != params_key {
            return (StatusCode::CONFLICT, Json(json!({"ok": false, "error": "Idempotency-Key reused with different parameters"}))).into_response();
        }
        if previous.pending {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"ok": false, "code": "device-ir.reconciliation-required"})),
            )
                .into_response();
        }
        let status =
            StatusCode::from_u16(previous.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        return (status, Json(previous.body.clone())).into_response();
    }
    if records.len() >= MAX_REQUEST_RECORDS {
        let oldest_completed = records
            .iter()
            .filter(|(_, record)| !record.pending)
            .min_by_key(|(_, record)| record.inserted_unix)
            .map(|(key, _)| key.clone());
        if let Some(oldest) = oldest_completed {
            records.remove(&oldest);
        } else {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"ok": false, "error": "request ledger full; reconciliation required"})),
            )
                .into_response();
        }
    }
    records.insert(
        key.clone(),
        RequestResult {
            params: params_key.clone(),
            status: StatusCode::SERVICE_UNAVAILABLE.as_u16(),
            body: json!({"ok": false, "code": "device-ir.reconciliation-required"}),
            inserted_unix: now,
            pending: true,
        },
    );
    if persist_ledger(service.ledger_path.as_deref(), &records).is_err() {
        records.remove(&key);
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"ok": false, "error": "request ledger persistence failed"})),
        )
            .into_response();
    }
    #[cfg(test)]
    service
        .action_count
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let (status, body) = match service.runtime.control_with_params(&control, params) {
        Ok(values) => (
            StatusCode::OK,
            json!({"ok": true, "device_id": device, "control": control, "outputs": values_json(values)}),
        ),
        Err(error) => (
            StatusCode::BAD_GATEWAY,
            json!({"ok": false, "error": error.to_string()}),
        ),
    };
    records.insert(
        key,
        RequestResult {
            params: params_key,
            status: status.as_u16(),
            body: body.clone(),
            inserted_unix: now,
            pending: false,
        },
    );
    if persist_ledger(service.ledger_path.as_deref(), &records).is_err() {
        // The durable entry remains pending on disk, so retries fail closed.
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"ok": false, "code": "device-ir.reconciliation-required"})),
        )
            .into_response();
    }
    tracing::info!(caller = %principal.id, device = %device, action = %control, request_id = %request_id, result = %status, "Device IR action");
    (status, Json(body)).into_response()
}

fn persist_ledger(
    path: Option<&PathBuf>,
    records: &HashMap<String, RequestResult>,
) -> std::io::Result<()> {
    let Some(path) = path else {
        return Err(std::io::Error::other(
            "no durable state directory configured",
        ));
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut entries: Vec<_> = records
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let bytes = serde_json::to_vec(&entries).map_err(std::io::Error::other)?;
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let mut temp = path.as_os_str().to_owned();
    temp.push(format!(".tmp-{}-{nonce}", std::process::id()));
    let temp = PathBuf::from(temp);
    let mut options = std::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    use std::io::Write;
    let mut file = options.open(&temp)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    drop(file);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(temp, path)?;
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        std::fs::File::open(parent)?.sync_all()?;
    }
    Ok(())
}

fn grant_allows(
    principal: Option<&Extension<ozma_api::AuthenticatedPrincipal>>,
    grant: &str,
    device: &str,
    action: &str,
) -> bool {
    let Some(Extension(principal)) = principal else {
        return false;
    };
    principal.grants.contains("*")
        || if action.is_empty() {
            principal.grants.contains(&format!("{grant}:{device}"))
        } else {
            principal
                .grants
                .contains(&format!("{grant}:{device}:{action}"))
        }
}

fn parse_params(
    body: serde_json::Value,
) -> Result<BTreeMap<String, ozma_device_ir::Value>, String> {
    let object = match body {
        serde_json::Value::Null => return Ok(BTreeMap::new()),
        serde_json::Value::Object(object) => object,
        _ => return Err("control body must be a JSON object".into()),
    };
    object
        .into_iter()
        .map(|(key, value)| {
            let value = match value {
                serde_json::Value::Bool(value) => ozma_device_ir::Value::Boolean(value),
                serde_json::Value::Number(value) => ozma_device_ir::Value::Integer(
                    value
                        .as_i64()
                        .ok_or_else(|| format!("parameter `{key}` must be an integer"))?,
                ),
                serde_json::Value::String(value) => ozma_device_ir::Value::Bytes(
                    decode_hex(&value)
                        .ok_or_else(|| format!("parameter `{key}` must be hex bytes"))?,
                ),
                _ => {
                    return Err(format!(
                        "parameter `{key}` must be boolean, integer, or hex bytes"
                    ))
                }
            };
            Ok((key, value))
        })
        .collect()
}

fn decode_hex(value: &str) -> Option<Vec<u8>> {
    if !value.len().is_multiple_of(2) {
        return None;
    }
    (0..value.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&value[index..index + 2], 16).ok())
        .collect()
}

fn unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"ok": false, "code": "device-ir.not-configured"})),
    )
        .into_response()
}

fn values_json(values: DeviceIrValues) -> serde_json::Value {
    let mut out = serde_json::Map::new();
    for (id, value) in values {
        let value = match value {
            ozma_device_ir::Value::Integer(v) => json!(v),
            ozma_device_ir::Value::Boolean(v) => json!(v),
            ozma_device_ir::Value::Bytes(v) => json!(v),
        };
        out.insert(id, value);
    }
    serde_json::Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    #[derive(Clone)]
    struct FakeSpi {
        calls: Arc<std::sync::Mutex<Vec<(std::path::PathBuf, crate::buses::spi::SpiTransferOp)>>>,
        response: Vec<u8>,
    }

    impl crate::buses::spi::SpiBackend for FakeSpi {
        fn transfer(
            &self,
            device: &std::path::Path,
            op: &crate::buses::spi::SpiTransferOp,
        ) -> Result<Vec<u8>, crate::buses::BusError> {
            self.calls
                .lock()
                .unwrap()
                .push((device.to_path_buf(), op.clone()));
            Ok(self.response.clone())
        }
    }

    #[tokio::test]
    async fn disabled_service_has_typed_response() {
        let response = DeviceIrControlService::router(None)
            .oneshot(
                Request::builder()
                    .uri("/device-ir/pca9685")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[test]
    fn parses_typed_parameters_and_empty_body_defaults() {
        let params =
            parse_params(serde_json::json!({"level": 7, "enabled": true, "payload": "aabb"}))
                .unwrap();
        assert_eq!(params["level"], ozma_device_ir::Value::Integer(7));
        assert_eq!(params["enabled"], ozma_device_ir::Value::Boolean(true));
        assert_eq!(
            params["payload"],
            ozma_device_ir::Value::Bytes(vec![0xaa, 0xbb])
        );
        assert!(parse_params(serde_json::Value::Null).unwrap().is_empty());
    }

    #[test]
    fn durable_pending_request_survives_restart_as_reconciliation_required() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("device-ir-ledger.json");
        let records = HashMap::from([
            (
                "[\"operator\",\"lamp\",\"power\",\"request-1\"]".to_owned(),
                RequestResult {
                    params: "{}".into(),
                    status: StatusCode::SERVICE_UNAVAILABLE.as_u16(),
                    body: json!({"ok": false, "code": "device-ir.reconciliation-required"}),
                    inserted_unix: 1,
                    pending: true,
                },
            ),
            (
                "[\"operator\",\"lamp\",\"power\",\"request-2\"]".to_owned(),
                RequestResult {
                    params: "{}".into(),
                    status: StatusCode::OK.as_u16(),
                    body: json!({"ok": true, "state": "on"}),
                    inserted_unix: 2,
                    pending: false,
                },
            ),
        ]);
        persist_ledger(Some(&path), &records).unwrap();
        let recovered = load_ledger(&path);
        let replay = recovered.values().find(|entry| entry.pending).unwrap();
        assert!(replay.pending);
        assert_eq!(replay.body["code"], "device-ir.reconciliation-required");
        let completed = recovered.values().find(|entry| !entry.pending).unwrap();
        assert_eq!(completed.body["state"], "on");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
    #[tokio::test]
    async fn parameterized_control_route_executes_and_returns_outputs() {
        use crate::buses::{BusConfig, BusState};
        use crate::device_ir_runtime::DeviceIrRuntime;
        use ozma_device_ir::{compile, decode_artifact, DeviceSpec};
        use std::collections::BTreeMap;

        let spec: DeviceSpec = serde_json::from_value(json!({
            "ir_version": 1,
            "id": "control-api-test",
            "name": "control API test",
            "provenance": {"source": "test"},
            "buses": [],
            "program": {
                "init": [],
                "sample": [],
                "controls": {
                    "noop": [],
                    "set_level": {
                        "parameters": {
                            "level": {"type": "integer", "required": true, "min": 0, "max": 100}
                        },
                        "steps": [
                            {"op": "emit", "output": "level", "value": {"fn": "var", "name": "level"}}
                        ]
                    }
                }
            },
            "outputs": [{
                "id": "level",
                "kind": "sensor",
                "unit": "count",
                "provenance": {"source": "test", "references": [{"locator": "test", "confidence": "inferred"}]}
            }]
        })).unwrap();
        let artifact_bytes = compile(&spec).unwrap();
        let artifact = decode_artifact(&artifact_bytes).unwrap();
        let bus_state = BusState::new(BusConfig::default()).unwrap();
        let runtime =
            DeviceIrRuntime::new(&artifact, bus_state, BTreeMap::new(), BTreeMap::new()).unwrap();
        runtime.initialize().unwrap();
        let ledger_dir = tempfile::tempdir().unwrap();
        let service = DeviceIrControlService::new_with_ledger_path(
            &artifact,
            runtime,
            Some(ledger_dir.path().join("ledger.json")),
        );
        let router = DeviceIrControlService::router(Some(service.clone()));
        let denied = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/device-ir/control-api-test/control/set_level")
                    .header("idempotency-key", "denied-1")
                    .body(Body::from(r#"{"level":42}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);
        let reader = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/device-ir/control-api-test/control/set_level")
                    .header("idempotency-key", "denied-2")
                    .extension(ozma_api::AuthenticatedPrincipal {
                        id: "reader".into(),
                        grants: BTreeSet::from(["device-ir.read:control-api-test".into()]),
                    })
                    .body(Body::from(r#"{"level":42}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(reader.status(), StatusCode::FORBIDDEN);
        let other_action = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/device-ir/control-api-test/control/set_level")
                    .header("idempotency-key", "denied-3")
                    .extension(ozma_api::AuthenticatedPrincipal {
                        id: "reader".into(),
                        grants: BTreeSet::from(["device-ir.action:control-api-test:noop".into()]),
                    })
                    .body(Body::from(r#"{"level":42}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(other_action.status(), StatusCode::FORBIDDEN);
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/device-ir/control-api-test/control/set_level")
                    .header("content-type", "application/json")
                    .header("idempotency-key", "request-1")
                    .extension(ozma_api::AuthenticatedPrincipal {
                        id: "operator".into(),
                        grants: BTreeSet::from([
                            "device-ir.action:control-api-test:set_level".into()
                        ]),
                    })
                    .body(Body::from(r#"{"level":42}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 16 * 1024)
            .await
            .unwrap();
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["outputs"]["level"], 42);

        let duplicate = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/device-ir/control-api-test/control/set_level")
                    .header("content-type", "application/json")
                    .header("idempotency-key", "request-1")
                    .extension(ozma_api::AuthenticatedPrincipal {
                        id: "operator".into(),
                        grants: BTreeSet::from([
                            "device-ir.action:control-api-test:set_level".into()
                        ]),
                    })
                    .body(Body::from(r#"{"level":42}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(duplicate.status(), StatusCode::OK);

        let changed_retry = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/device-ir/control-api-test/control/set_level")
                    .header("content-type", "application/json")
                    .header("idempotency-key", "request-1")
                    .extension(ozma_api::AuthenticatedPrincipal {
                        id: "operator".into(),
                        grants: BTreeSet::from([
                            "device-ir.action:control-api-test:set_level".into()
                        ]),
                    })
                    .body(Body::from(r#"{"level":43}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(changed_retry.status(), StatusCode::CONFLICT);

        let make_duplicate = || {
            router.clone().oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/device-ir/control-api-test/control/set_level")
                    .header("content-type", "application/json")
                    .header("idempotency-key", "request-concurrent")
                    .extension(ozma_api::AuthenticatedPrincipal {
                        id: "operator".into(),
                        grants: BTreeSet::from([
                            "device-ir.action:control-api-test:set_level".into()
                        ]),
                    })
                    .body(Body::from(r#"{"level":44}"#))
                    .unwrap(),
            )
        };
        let (first, second) = tokio::join!(make_duplicate(), make_duplicate());
        assert_eq!(first.unwrap().status(), StatusCode::OK);
        assert_eq!(second.unwrap().status(), StatusCode::OK);
        assert_eq!(
            service
                .action_count
                .load(std::sync::atomic::Ordering::SeqCst),
            2
        );

        let empty_body = router
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/device-ir/control-api-test/control/noop")
                    .header("idempotency-key", "request-2")
                    .extension(ozma_api::AuthenticatedPrincipal {
                        id: "operator".into(),
                        grants: BTreeSet::from(["device-ir.action:control-api-test:noop".into()]),
                    })
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(empty_body.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn spi_control_artifact_runs_through_guarded_service_and_fake_backend() {
        use crate::buses::{BusConfig, BusState};
        use crate::device_ir_runtime::DeviceIrRuntime;
        use ozma_device_ir::{decode_artifact, DeviceSpec};
        use std::collections::BTreeMap;

        let spec: DeviceSpec = serde_json::from_str(include_str!(
            "../../examples/device/spi-control-test.device.json"
        ))
        .unwrap();
        let artifact = decode_artifact(&ozma_device_ir::compile(&spec).unwrap()).unwrap();
        let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
        let fake = FakeSpi {
            calls: Arc::clone(&calls),
            response: vec![0x9f, 0x20, 0x20, 0x17],
        };
        let config = BusConfig::new()
            .with_spi_allow(&["/dev/spidev0.0".to_owned()])
            .unwrap();
        let bus_state = BusState::with_backends(
            config,
            Arc::new(crate::buses::i2c::RealI2cBackend),
            Arc::new(fake),
        )
        .unwrap();
        let runtime = DeviceIrRuntime::new(
            &artifact,
            bus_state,
            BTreeMap::new(),
            BTreeMap::from([("flash".to_owned(), "/dev/spidev0.0".to_owned())]),
        )
        .unwrap();
        runtime.initialize().unwrap();
        let ledger = tempfile::tempdir().unwrap();
        let service = DeviceIrControlService::new_with_ledger_path(
            &artifact,
            runtime,
            Some(ledger.path().join("requests.json")),
        );
        let router = DeviceIrControlService::router(Some(service));
        let response = router
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/device-ir/spi-control-test/control/read_id")
                    .header("content-type", "application/json")
                    .header(
                        "idempotency-key",
                        format!("test-spi-control-test-read_id-{}", std::process::id()),
                    )
                    .extension(ozma_api::AuthenticatedPrincipal {
                        id: "operator".into(),
                        grants: BTreeSet::from(
                            ["device-ir.action:spi-control-test:read_id".into()],
                        ),
                    })
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 16 * 1024)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["outputs"]["manufacturer_id"], 0x20);
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, std::path::Path::new("/dev/spidev0.0"));
        assert_eq!(calls[0].1.tx, [0x9f, 0, 0, 0]);
        assert_eq!(calls[0].1.mode, 3);
        assert_eq!(calls[0].1.speed_hz, 2_000_000);
    }

    #[tokio::test]
    async fn uart_control_artifact_uses_shared_serial_service_for_write_and_framed_read() {
        use crate::buses::{BusConfig, BusState};
        use crate::device_ir_runtime::{validate_uart_service_bindings, DeviceIrRuntime};
        use crate::serial::{SerialConfig, SerialParity, SerialService};
        use ozma_device_ir::{decode_artifact, DeviceSpec};
        use std::collections::BTreeMap;
        use std::time::Duration;

        let spec: DeviceSpec = serde_json::from_str(include_str!(
            "../../examples/device/uart-control-test.device.json"
        ))
        .unwrap();
        let artifact = decode_artifact(&ozma_device_ir::compile(&spec).unwrap()).unwrap();
        let serial_config = SerialConfig::new(
            "/dev/ozma-uart-control-test",
            115_200,
            8,
            SerialParity::None,
            1,
            Duration::from_millis(250),
        )
        .unwrap();
        let serial = SerialService::fake_with_writer(serial_config, &[]);
        let serial_map = BTreeMap::from([("serial0".to_owned(), serial.clone())]);
        validate_uart_service_bindings(&artifact, &serial_map).unwrap();
        let runtime = DeviceIrRuntime::new(
            &artifact,
            BusState::new(BusConfig::default()).unwrap(),
            BTreeMap::new(),
            BTreeMap::new(),
        )
        .unwrap()
        .with_serial_services(serial_map);
        runtime.initialize().unwrap();
        let ledger = tempfile::tempdir().unwrap();
        let service = DeviceIrControlService::new_with_ledger_path(
            &artifact,
            runtime,
            Some(ledger.path().join("requests.json")),
        );
        let router = DeviceIrControlService::router(Some(service));
        let injector = serial.clone();
        std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(1);
            while injector.status().bytes_out < 2 && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(
                injector.status().bytes_out >= 2,
                "UART command was not written"
            );
            // Inject as soon as the write completes to cover the response
            // arriving before the next interpreter read action starts.
            injector.push_rx_for_test(&[0, 0x42, 0x4d, 0x01, 0x02]);
        });
        let response = router
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/device-ir/uart-control-test/control/identify")
                    .header("content-type", "application/json")
                    .header(
                        "idempotency-key",
                        format!("test-uart-control-test-identify-{}", std::process::id()),
                    )
                    .extension(ozma_api::AuthenticatedPrincipal {
                        id: "operator".into(),
                        grants: BTreeSet::from([
                            "device-ir.action:uart-control-test:identify".into()
                        ]),
                    })
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 16 * 1024)
            .await
            .unwrap();
        assert_eq!(
            status,
            StatusCode::OK,
            "{}; serial={:?}",
            String::from_utf8_lossy(&body),
            serial.status()
        );
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["outputs"]["product_id"], 0x0102);
        assert_eq!(serial.status().bytes_out, 2);
    }

    #[tokio::test]
    async fn adc_control_artifact_reads_allowlisted_raw_iio_through_route() {
        use crate::buses::{BusConfig, BusState};
        use crate::device_ir_runtime::DeviceIrRuntime;
        use ozma_device_ir::{decode_artifact, DeviceSpec};
        use std::collections::BTreeMap;

        let spec: DeviceSpec = serde_json::from_str(include_str!(
            "../../examples/device/adc-control-test.device.json"
        ))
        .unwrap();
        let artifact = decode_artifact(&ozma_device_ir::compile(&spec).unwrap()).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let device = temp.path().join("iio:device0");
        std::fs::create_dir(&device).unwrap();
        std::fs::write(device.join("in_voltage0_raw"), "1234\n").unwrap();
        std::fs::write(device.join("in_voltage0_input"), "9999\n").unwrap();
        let config = BusConfig::new()
            .with_iio_root(temp.path())
            .unwrap()
            .with_iio_allow(&["iio:device0:voltage0".into()])
            .unwrap();
        let runtime = DeviceIrRuntime::new(
            &artifact,
            BusState::new(config).unwrap(),
            BTreeMap::new(),
            BTreeMap::new(),
        )
        .unwrap()
        .with_adc_channels(BTreeMap::from([(
            "adc".into(),
            ("iio:device0".into(), "voltage0".into()),
        )]));
        runtime.initialize().unwrap();
        let service = DeviceIrControlService::new_with_ledger_path(
            &artifact,
            runtime,
            Some(temp.path().join("requests.json")),
        );
        let router = DeviceIrControlService::router(Some(service));
        let response = router
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/device-ir/adc-control-test/control/read_raw")
                    .header("content-type", "application/json")
                    .header(
                        "idempotency-key",
                        format!("test-adc-control-test-read_raw-{}", std::process::id()),
                    )
                    .extension(ozma_api::AuthenticatedPrincipal {
                        id: "operator".into(),
                        grants: BTreeSet::from([
                            "device-ir.action:adc-control-test:read_raw".into()
                        ]),
                    })
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 16 * 1024)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["outputs"]["raw"], 1234);
    }
}
