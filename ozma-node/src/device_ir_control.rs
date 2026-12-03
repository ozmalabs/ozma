// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Guarded HTTP controls for one externally loaded device-IR artifact.
//!
//! The service deliberately accepts only control names declared by the
//! artifact.  Physical access remains owned by `DeviceIrRuntime` and its
//! allowlisted `BusState`; this module adds no device discovery or raw bus
//! operation endpoint.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Json as AxumJson, Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use ozma_device_ir::CompiledArtifact;
use serde::Serialize;
use serde_json::json;

use crate::device_ir_runtime::{DeviceIrRuntime, DeviceIrValues};

#[derive(Clone)]
pub struct DeviceIrControlService {
    device_id: Arc<str>,
    controls: Arc<BTreeSet<String>>,
    runtime: Arc<DeviceIrRuntime>,
}

impl DeviceIrControlService {
    pub fn new(artifact: &CompiledArtifact, runtime: DeviceIrRuntime) -> Self {
        Self {
            device_id: Arc::from(artifact.device_id.clone()),
            controls: Arc::new(artifact.spec.program.controls.keys().cloned().collect()),
            runtime: Arc::new(runtime),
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

#[derive(Serialize)]
struct StatusBody<'a> {
    device_id: &'a str,
    controls: &'a BTreeSet<String>,
}

async fn status_handler(
    State(service): State<Option<DeviceIrControlService>>,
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
    Json(StatusBody {
        device_id: service.device_id(),
        controls: &service.controls,
    })
    .into_response()
}

async fn control_handler(
    State(service): State<Option<DeviceIrControlService>>,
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
    match service.runtime.control_with_params(&control, params) {
        Ok(values) => Json(json!({"ok": true, "device_id": device, "control": control, "outputs": values_json(values)})).into_response(),
        Err(error) => (StatusCode::BAD_GATEWAY, Json(json!({"ok": false, "error": error.to_string()}))).into_response(),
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
    if value.len() % 2 != 0 {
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
        let service = DeviceIrControlService::new(&artifact, runtime);
        let router = DeviceIrControlService::router(Some(service));
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/device-ir/control-api-test/control/set_level")
                    .header("content-type", "application/json")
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

        let empty_body = router
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/device-ir/control-api-test/control/noop")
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
        let router = DeviceIrControlService::router(Some(DeviceIrControlService::new(
            &artifact, runtime,
        )));
        let response = router
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/device-ir/spi-control-test/control/read_id")
                    .header("content-type", "application/json")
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
        let router = DeviceIrControlService::router(Some(DeviceIrControlService::new(
            &artifact, runtime,
        )));
        let injector = serial.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            injector.push_rx_for_test(&[0, 0x42, 0x4d, 0x01, 0x02]);
        });
        let response = router
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/device-ir/uart-control-test/control/identify")
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 16 * 1024)
            .await
            .unwrap();
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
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
        let router = DeviceIrControlService::router(Some(DeviceIrControlService::new(
            &artifact, runtime,
        )));
        let response = router
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/device-ir/adc-control-test/control/read_raw")
                    .header("content-type", "application/json")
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
