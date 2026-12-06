// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Bounded Modbus RTU framing core. Hardware serial/RS-485 ownership is
//! deliberately abstract: this module must not share the console port.

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{DefaultBodyLimit, Extension, Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;

pub const MAX_REGISTERS: u16 = 125;
pub const MAX_WRITE_REGISTERS: u16 = 123;
pub const MAX_ADU_BYTES: usize = 256;

/// An explicitly configured, dedicated serial port for RTU. The device must
/// be listed in `allowlist` and must differ from the interactive console port.
#[derive(Clone, Debug)]
pub struct RtuSerialConfig {
    pub device: PathBuf,
    pub baud_rate: u32,
    pub parity: serialport::Parity,
    pub stop_bits: serialport::StopBits,
    pub response_timeout: Duration,
    pub rts: RtsTurnaround,
    pub pre_transmit: Duration,
    pub post_transmit: Duration,
    pub slave_ids: BTreeSet<u8>,
}

/// RTS direction policy. Manual mode assumes an adapter wired for active-high
/// driver enable; hardware-specific inversion remains an integration concern.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RtsTurnaround {
    /// Leave RTS untouched (for auto-direction adapters).
    Automatic,
    /// Set RTS high for transmit and low before receiving.
    Manual,
}

impl RtuSerialConfig {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        device: impl Into<PathBuf>,
        allowlist: &[PathBuf],
        console_device: Option<&Path>,
        baud_rate: u32,
        parity: serialport::Parity,
        stop_bits: serialport::StopBits,
        response_timeout: Duration,
        rts: RtsTurnaround,
        pre_transmit: Duration,
        post_transmit: Duration,
        slave_ids: &[u8],
    ) -> Result<Self, RtuError> {
        let device = normalize_serial_device(device.into())?;
        let allowed = allowlist
            .iter()
            .any(|entry| normalize_serial_device(entry.clone()).ok().as_ref() == Some(&device));
        if !allowed {
            return Err(RtuError::InvalidRequest("serial device is not allowlisted"));
        }
        if let Some(console) = console_device {
            if normalize_serial_device(console.to_path_buf()).ok().as_ref() == Some(&device) {
                return Err(RtuError::InvalidRequest(
                    "RTU device must not share the interactive console port",
                ));
            }
        }
        if baud_rate == 0 || baud_rate > 4_000_000 {
            return Err(RtuError::InvalidRequest("baud rate out of range"));
        }
        if response_timeout.is_zero() || response_timeout > Duration::from_secs(30) {
            return Err(RtuError::InvalidRequest(
                "response timeout must be 1ns..=30s",
            ));
        }
        if pre_transmit > Duration::from_millis(100) || post_transmit > Duration::from_millis(100) {
            return Err(RtuError::InvalidRequest(
                "RTS turnaround delay exceeds 100ms",
            ));
        }
        if slave_ids.is_empty() || slave_ids.iter().any(|id| !(1..=247).contains(id)) {
            return Err(RtuError::InvalidRequest(
                "slave allowlist must contain IDs 1..=247",
            ));
        }
        Ok(Self {
            device,
            baud_rate,
            parity,
            stop_bits,
            response_timeout,
            rts,
            pre_transmit,
            post_transmit,
            slave_ids: slave_ids.iter().copied().collect(),
        })
    }
}

fn normalize_serial_device(path: PathBuf) -> Result<PathBuf, RtuError> {
    let path = std::fs::canonicalize(&path).unwrap_or(path);
    if !path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, Component::ParentDir))
        || !path.to_string_lossy().starts_with("/dev/")
    {
        return Err(RtuError::InvalidRequest(
            "serial device must be an absolute /dev path",
        ));
    }
    Ok(path)
}

/// Minimal port operations make the framing/RTS state machine deterministic in
/// tests and keep the production serial handle private to this transport.
pub trait RtuSerialIo: Send {
    fn write_all(&mut self, bytes: &[u8]) -> std::io::Result<()>;
    fn flush(&mut self) -> std::io::Result<()>;
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize>;
    fn set_read_timeout(&mut self, timeout: Duration) -> std::io::Result<()>;
    fn set_rts(&mut self, high: bool) -> std::io::Result<()>;
    fn clear(&mut self) -> std::io::Result<()>;
}

impl RtuSerialIo for Box<dyn serialport::SerialPort> {
    fn write_all(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        Write::write_all(self, bytes)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Write::flush(self)
    }
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        Read::read(self, bytes)
    }
    fn set_read_timeout(&mut self, timeout: Duration) -> std::io::Result<()> {
        serialport::SerialPort::set_timeout(self.as_mut(), timeout)
            .map_err(|e| std::io::Error::other(e.to_string()))
    }
    fn set_rts(&mut self, high: bool) -> std::io::Result<()> {
        serialport::SerialPort::write_request_to_send(self.as_mut(), high)
            .map_err(|e| std::io::Error::other(e.to_string()))
    }
    fn clear(&mut self) -> std::io::Result<()> {
        serialport::SerialPort::clear(self.as_mut(), serialport::ClearBuffer::All)
            .map_err(|e| std::io::Error::other(e.to_string()))
    }
}

/// Dedicated single-owner serial transport. It holds the port for the whole
/// exchange, bounds every ADU, and clears stale/partial input after failures.
pub struct RtuSerialTransport {
    config: RtuSerialConfig,
    port: Mutex<Box<dyn RtuSerialIo>>,
}

impl RtuSerialTransport {
    pub fn open(config: RtuSerialConfig) -> Result<Self, RtuError> {
        let port = serialport::new(config.device.to_string_lossy(), config.baud_rate)
            .data_bits(serialport::DataBits::Eight)
            .parity(config.parity)
            .stop_bits(config.stop_bits)
            .flow_control(serialport::FlowControl::None)
            .timeout(config.response_timeout.min(Duration::from_millis(100)))
            .open()
            .map_err(|e| RtuError::Io(e.to_string()))?;
        Ok(Self::from_io(config, Box::new(port)))
    }

    fn from_io(config: RtuSerialConfig, port: Box<dyn RtuSerialIo>) -> Self {
        Self {
            config,
            port: Mutex::new(port),
        }
    }
}

impl RtuTransport for RtuSerialTransport {
    fn exchange(&self, request: &[u8], timeout: Duration) -> Result<Vec<u8>, RtuError> {
        if request.len() < 4 || request.len() > MAX_ADU_BYTES {
            return Err(RtuError::InvalidRequest("request ADU length out of range"));
        }
        let mut port = self
            .port
            .lock()
            .map_err(|_| RtuError::Io("serial lock poisoned".into()))?;
        let deadline = Instant::now() + timeout.min(self.config.response_timeout);
        let result = (|| {
            port.clear().map_err(io_error)?;
            if self.config.rts == RtsTurnaround::Manual {
                port.set_rts(true).map_err(io_error)?;
                std::thread::sleep(self.config.pre_transmit);
            }
            port.write_all(request).map_err(io_error)?;
            port.flush().map_err(io_error)?;
            if self.config.rts == RtsTurnaround::Manual {
                std::thread::sleep(self.config.post_transmit);
                port.set_rts(false).map_err(io_error)?;
            }
            read_response_frame(&mut **port, request[1], deadline)
        })();
        if result.is_err() {
            // A partial frame cannot be allowed to prefix the next response.
            let _ = port.clear();
            if self.config.rts == RtsTurnaround::Manual {
                let _ = port.set_rts(false);
            }
        }
        result
    }
}

/// Typed RTU service over one dedicated serial owner. Callers cannot submit
/// arbitrary frames, and every operation is checked against the configured
/// slave-ID allowlist before it enters the per-bus FIFO scheduler.
pub struct RtuSerialService {
    bus: RtuBus<RtuSerialTransport>,
    slaves: BTreeSet<u8>,
    timeout: Duration,
}

/// Narrow operations exposed by the authenticated HTTP adapter. Keeping this
/// trait separate from the serial implementation lets authorization be tested
/// without opening a hardware port.
pub trait ModbusRtuOperations: Send + Sync {
    fn read_registers(
        &self,
        slave: u8,
        kind: RegisterKind,
        address: u16,
        quantity: u16,
    ) -> Result<Vec<u16>, RtuError>;
    fn write_register(&self, slave: u8, address: u16, value: u16) -> Result<(), RtuError>;
    fn write_registers(&self, slave: u8, address: u16, values: &[u16]) -> Result<(), RtuError>;
}

impl ModbusRtuOperations for RtuSerialService {
    fn read_registers(
        &self,
        slave: u8,
        kind: RegisterKind,
        address: u16,
        quantity: u16,
    ) -> Result<Vec<u16>, RtuError> {
        RtuSerialService::read_registers(self, slave, kind, address, quantity)
    }

    fn write_register(&self, slave: u8, address: u16, value: u16) -> Result<(), RtuError> {
        RtuSerialService::write_register(self, slave, address, value)
    }

    fn write_registers(&self, slave: u8, address: u16, values: &[u16]) -> Result<(), RtuError> {
        RtuSerialService::write_registers(self, slave, address, values)
    }
}

/// One explicitly configured RTU bus exposed through the node API.
#[derive(Clone)]
pub struct HttpService {
    pub bus_id: String,
    pub operations: Arc<dyn ModbusRtuOperations>,
}

#[derive(Deserialize)]
struct ReadQuery {
    kind: String,
    address: u16,
    quantity: u16,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteRegisterRequest {
    address: u16,
    value: u16,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteRegistersRequest {
    address: u16,
    values: Vec<u16>,
}

#[derive(Serialize)]
struct ReadResponse {
    bus: String,
    slave: u8,
    kind: String,
    address: u16,
    values: Vec<u16>,
}

/// Authenticated RTU API. Global bearer middleware is mounted outside this
/// router; this layer additionally requires exact per-bus/per-slave grants.
/// Read grant: `modbus.read:<bus-id>:<slave>`. Write grant:
/// `modbus.write:<bus-id>:<slave>`.
pub fn router(service: Option<HttpService>) -> Router {
    Router::new()
        .route("/buses/modbus-rtu/:bus/:slave/registers", get(read_handler))
        .route(
            "/buses/modbus-rtu/:bus/:slave/register",
            post(write_register_handler),
        )
        .route(
            "/buses/modbus-rtu/:bus/:slave/registers",
            post(write_registers_handler),
        )
        .layer(DefaultBodyLimit::max(1024))
        .with_state(service)
}

#[cfg(test)]
mod http_tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tower::ServiceExt;

    struct FakeOperations(AtomicUsize);
    impl ModbusRtuOperations for FakeOperations {
        fn read_registers(
            &self,
            _: u8,
            _: RegisterKind,
            _: u16,
            _: u16,
        ) -> Result<Vec<u16>, RtuError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(vec![42])
        }
        fn write_register(&self, _: u8, _: u16, _: u16) -> Result<(), RtuError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn write_registers(&self, _: u8, _: u16, _: &[u16]) -> Result<(), RtuError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    fn principal(grants: &[&str]) -> ozma_api::AuthenticatedPrincipal {
        ozma_api::AuthenticatedPrincipal {
            id: "test".into(),
            grants: grants.iter().map(|g| (*g).to_owned()).collect(),
        }
    }

    #[tokio::test]
    async fn caller_grants_are_exact_and_checked_before_operations() {
        let ops = Arc::new(FakeOperations(AtomicUsize::new(0)));
        let app = crate::buses::router(crate::buses::BusState::default().with_modbus_rtu(
            HttpService {
                bus_id: "plant-a".into(),
                operations: ops.clone(),
            },
        ));
        let mut denied = Request::builder()
            .uri("/buses/modbus-rtu/plant-a/7/register?address=10&value=99")
            .method("POST")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"address":10,"value":99}"#))
            .unwrap();
        denied
            .extensions_mut()
            .insert(principal(&["modbus.read:plant-a:7"]));
        let response = app.clone().oneshot(denied).await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(ops.0.load(Ordering::SeqCst), 0);

        let mut allowed = Request::builder()
            .uri("/buses/modbus-rtu/plant-a/7/register?address=10&value=99")
            .method("POST")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"address":10,"value":99}"#))
            .unwrap();
        allowed
            .extensions_mut()
            .insert(principal(&["modbus.write:plant-a:7"]));
        let response = app.oneshot(allowed).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(ops.0.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn read_grant_is_per_bus_and_slave() {
        let ops = Arc::new(FakeOperations(AtomicUsize::new(0)));
        let app = router(Some(HttpService {
            bus_id: "plant-a".into(),
            operations: ops.clone(),
        }));
        let mut request = Request::builder()
            .uri("/buses/modbus-rtu/plant-a/7/registers?kind=holding&address=10&quantity=1")
            .body(Body::empty())
            .unwrap();
        request
            .extensions_mut()
            .insert(principal(&["modbus.read:plant-a:8"]));
        assert_eq!(
            app.oneshot(request).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(ops.0.load(Ordering::SeqCst), 0);
    }
}

fn authorized(
    principal: Option<&Extension<ozma_api::AuthenticatedPrincipal>>,
    operation: &str,
    bus: &str,
    slave: u8,
) -> bool {
    let scope = format!("modbus.{operation}:{bus}:{slave}");
    principal.is_some_and(|p| p.0.grants.contains("*") || p.0.grants.contains(&scope))
}

async fn read_handler(
    State(service): State<Option<HttpService>>,
    principal: Option<Extension<ozma_api::AuthenticatedPrincipal>>,
    AxumPath((bus, slave)): AxumPath<(String, u8)>,
    Query(query): Query<ReadQuery>,
) -> axum::response::Response {
    let Some(service) = service else {
        return not_configured();
    };
    if bus != service.bus_id || !(1..=247).contains(&slave) {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"ok": false, "error": "unknown Modbus target"})),
        )
            .into_response();
    }
    if !authorized(principal.as_ref(), "read", &bus, slave) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"ok": false, "error": "Modbus read grant required"})),
        )
            .into_response();
    }
    let kind = match query.kind.as_str() {
        "holding" => RegisterKind::Holding,
        "input" => RegisterKind::Input,
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"ok": false, "error": "kind must be holding or input"})),
            )
                .into_response()
        }
    };
    match service
        .operations
        .read_registers(slave, kind, query.address, query.quantity)
    {
        Ok(values) => Json(ReadResponse {
            bus,
            slave,
            kind: query.kind,
            address: query.address,
            values,
        })
        .into_response(),
        Err(error) => error_response(error),
    }
}

async fn write_register_handler(
    State(service): State<Option<HttpService>>,
    principal: Option<Extension<ozma_api::AuthenticatedPrincipal>>,
    AxumPath((bus, slave)): AxumPath<(String, u8)>,
    Json(request): Json<WriteRegisterRequest>,
) -> axum::response::Response {
    if let Some(response) = authorize_write(&service, principal.as_ref(), &bus, slave) {
        return response;
    }
    let service = service.expect("authorize_write checked service presence");
    match service.operations.write_register(slave, request.address, request.value) {
        Ok(()) => Json(json!({"ok": true, "bus": bus, "slave": slave, "address": request.address, "sent": true})).into_response(),
        Err(error) => error_response(error),
    }
}

async fn write_registers_handler(
    State(service): State<Option<HttpService>>,
    principal: Option<Extension<ozma_api::AuthenticatedPrincipal>>,
    AxumPath((bus, slave)): AxumPath<(String, u8)>,
    Json(request): Json<WriteRegistersRequest>,
) -> axum::response::Response {
    if let Some(response) = authorize_write(&service, principal.as_ref(), &bus, slave) {
        return response;
    }
    let service = service.expect("authorize_write checked service presence");
    match service.operations.write_registers(slave, request.address, &request.values) {
        Ok(()) => Json(json!({"ok": true, "bus": bus, "slave": slave, "address": request.address, "quantity": request.values.len(), "sent": true})).into_response(),
        Err(error) => error_response(error),
    }
}

fn authorize_write(
    service: &Option<HttpService>,
    principal: Option<&Extension<ozma_api::AuthenticatedPrincipal>>,
    bus: &str,
    slave: u8,
) -> Option<axum::response::Response> {
    let Some(service) = service else {
        return Some(not_configured());
    };
    if bus != service.bus_id || !(1..=247).contains(&slave) {
        return Some(
            (
                StatusCode::NOT_FOUND,
                Json(json!({"ok": false, "error": "unknown Modbus target"})),
            )
                .into_response(),
        );
    }
    if !authorized(principal, "write", bus, slave) {
        return Some(
            (
                StatusCode::FORBIDDEN,
                Json(json!({"ok": false, "error": "Modbus write grant required"})),
            )
                .into_response(),
        );
    }
    None
}

fn not_configured() -> axum::response::Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"ok": false, "configured": false, "code": "modbus.not-configured"})),
    )
        .into_response()
}

fn error_response(error: RtuError) -> axum::response::Response {
    let (status, code) = match error {
        RtuError::InvalidRequest(_) => (StatusCode::BAD_REQUEST, "modbus.invalid-request"),
        RtuError::UnauthorizedWrite => (StatusCode::FORBIDDEN, "modbus.write-disabled"),
        RtuError::Timeout => (StatusCode::GATEWAY_TIMEOUT, "modbus.timeout"),
        RtuError::Io(_) => (StatusCode::BAD_GATEWAY, "modbus.io-error"),
        RtuError::InvalidFrame(_) | RtuError::CrcMismatch | RtuError::Exception { .. } => {
            (StatusCode::BAD_GATEWAY, "modbus.protocol-error")
        }
    };
    (
        status,
        Json(json!({"ok": false, "code": code, "error": error.to_string()})),
    )
        .into_response()
}

impl RtuSerialService {
    pub fn open(config: RtuSerialConfig, policy: FunctionPolicy) -> Result<Self, RtuError> {
        let transport = Arc::new(RtuSerialTransport::open(config.clone())?);
        Ok(Self {
            bus: RtuBus::new(transport, policy),
            slaves: config.slave_ids,
            timeout: config.response_timeout,
        })
    }

    fn target(&self, slave: u8) -> Result<RtuConfig, RtuError> {
        if !self.slaves.contains(&slave) {
            return Err(RtuError::InvalidRequest("slave is not allowlisted"));
        }
        RtuConfig::new(slave, self.timeout)
    }

    pub fn read_registers(
        &self,
        slave: u8,
        kind: RegisterKind,
        address: u16,
        quantity: u16,
    ) -> Result<Vec<u16>, RtuError> {
        let read_kind = match kind {
            RegisterKind::Holding => ReadKind::HoldingRegisters,
            RegisterKind::Input => ReadKind::InputRegisters,
        };
        self.bus
            .read(self.target(slave)?, read_kind, address, quantity)
    }

    pub fn write_register(&self, slave: u8, address: u16, value: u16) -> Result<(), RtuError> {
        self.bus.write_register(self.target(slave)?, address, value)
    }

    pub fn write_registers(&self, slave: u8, address: u16, values: &[u16]) -> Result<(), RtuError> {
        self.bus
            .write_registers(self.target(slave)?, address, values)
    }
}

fn io_error(error: std::io::Error) -> RtuError {
    if error.kind() == std::io::ErrorKind::TimedOut
        || error.kind() == std::io::ErrorKind::WouldBlock
    {
        RtuError::Timeout
    } else {
        RtuError::Io(error.to_string())
    }
}

fn read_response_frame(
    port: &mut dyn RtuSerialIo,
    request_function: u8,
    deadline: Instant,
) -> Result<Vec<u8>, RtuError> {
    let mut frame = Vec::with_capacity(8);
    read_exact_deadline(port, &mut frame, 2, deadline)?;
    let function = frame[1];
    let rest = if function == (request_function | 0x80) {
        3 // exception code and CRC
    } else if matches!(request_function, 1..=4) {
        let with_byte_count = frame.len() + 1;
        read_exact_deadline(port, &mut frame, with_byte_count, deadline)?;
        let count = frame[2] as usize;
        if count > MAX_ADU_BYTES - 5 {
            return Err(RtuError::InvalidFrame("response exceeds ADU bound"));
        }
        count + 2
    } else if matches!(request_function, 5 | 6 | 15 | 16) {
        6 // address, value/quantity, and CRC
    } else {
        return Err(RtuError::InvalidRequest("unsupported RTU function"));
    };
    let total = frame.len() + rest;
    read_exact_deadline(port, &mut frame, total, deadline)?;
    if frame.len() > MAX_ADU_BYTES {
        return Err(RtuError::InvalidFrame("response exceeds ADU bound"));
    }
    Ok(frame)
}

fn read_exact_deadline(
    port: &mut dyn RtuSerialIo,
    out: &mut Vec<u8>,
    total: usize,
    deadline: Instant,
) -> Result<(), RtuError> {
    while out.len() < total {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(RtuError::Timeout);
        }
        port.set_read_timeout(remaining.min(Duration::from_millis(100)))
            .map_err(io_error)?;
        let mut byte = [0u8; 1];
        match port.read(&mut byte) {
            Ok(0) => continue,
            Ok(_) => out.push(byte[0]),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                ) =>
            {
                continue
            }
            Err(error) => return Err(io_error(error)),
        }
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RtuError {
    InvalidRequest(&'static str),
    InvalidFrame(&'static str),
    CrcMismatch,
    Exception { function: u8, code: u8 },
    Timeout,
    Io(String),
    UnauthorizedWrite,
}

impl std::fmt::Display for RtuError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for RtuError {}

/// Validated target and response deadline. Slave IDs 1..=247 avoid broadcast
/// writes, which have no response and cannot be reconciled.
#[derive(Clone, Copy, Debug)]
pub struct RtuConfig {
    pub slave: u8,
    pub timeout: Duration,
}
impl RtuConfig {
    pub fn new(slave: u8, timeout: Duration) -> Result<Self, RtuError> {
        if !(1..=247).contains(&slave) {
            return Err(RtuError::InvalidRequest("slave must be 1..=247"));
        }
        if timeout.is_zero() || timeout > Duration::from_secs(30) {
            return Err(RtuError::InvalidRequest("timeout must be 1ns..=30s"));
        }
        Ok(Self { slave, timeout })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadKind {
    Coils,
    DiscreteInputs,
    HoldingRegisters,
    InputRegisters,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegisterKind {
    Holding,
    Input,
}

pub fn read_request(
    slave: u8,
    kind: ReadKind,
    address: u16,
    quantity: u16,
) -> Result<Vec<u8>, RtuError> {
    validate_slave(slave)?;
    let max = match kind {
        ReadKind::Coils | ReadKind::DiscreteInputs => 2000,
        _ => MAX_REGISTERS,
    };
    if quantity == 0 || quantity > max {
        return Err(RtuError::InvalidRequest("read quantity out of range"));
    }
    let function = match kind {
        ReadKind::Coils => 1,
        ReadKind::DiscreteInputs => 2,
        ReadKind::HoldingRegisters => 3,
        ReadKind::InputRegisters => 4,
    };
    frame(
        slave,
        &[
            function,
            hi(address),
            lo(address),
            hi(quantity),
            lo(quantity),
        ],
    )
}

pub fn write_single_register(slave: u8, address: u16, value: u16) -> Result<Vec<u8>, RtuError> {
    validate_slave(slave)?;
    frame(slave, &[6, hi(address), lo(address), hi(value), lo(value)])
}

pub fn write_registers(slave: u8, address: u16, values: &[u16]) -> Result<Vec<u8>, RtuError> {
    validate_slave(slave)?;
    if values.is_empty() || values.len() > MAX_WRITE_REGISTERS as usize {
        return Err(RtuError::InvalidRequest("write quantity out of range"));
    }
    let q = values.len() as u16;
    let mut p = vec![
        16,
        hi(address),
        lo(address),
        hi(q),
        lo(q),
        (values.len() * 2) as u8,
    ];
    for v in values {
        p.extend([hi(*v), lo(*v)]);
    }
    frame(slave, &p)
}

/// Parse read response bytes to booleans or big-endian 16-bit registers.
pub fn parse_read_response(
    adu: &[u8],
    slave: u8,
    kind: ReadKind,
    quantity: u16,
) -> Result<Vec<u16>, RtuError> {
    let function = match kind {
        ReadKind::Coils => 1,
        ReadKind::DiscreteInputs => 2,
        ReadKind::HoldingRegisters => 3,
        ReadKind::InputRegisters => 4,
    };
    let p = response_payload(adu, slave, function)?;
    let expected = if function <= 2 {
        (quantity as usize).div_ceil(8)
    } else {
        quantity as usize * 2
    };
    // response_payload includes the function byte at p[0], followed by the
    // byte-count field and exactly the indicated amount of data.
    if p.len() != expected + 2 || p[0] != function || p[1] as usize != expected {
        return Err(RtuError::InvalidFrame("read byte count mismatch"));
    }
    if function <= 2 {
        Ok((0..quantity as usize)
            .map(|bit| ((p[2 + bit / 8] >> (bit % 8)) & 1) as u16)
            .collect())
    } else {
        Ok(p[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| u16::from_be_bytes([b[0], b[1]]))
            .collect())
    }
}

pub fn validate_write_echo(
    adu: &[u8],
    slave: u8,
    function: u8,
    address: u16,
    value_or_quantity: u16,
) -> Result<(), RtuError> {
    let p = response_payload(adu, slave, function)?;
    if p != [
        function,
        hi(address),
        lo(address),
        hi(value_or_quantity),
        lo(value_or_quantity),
    ] {
        return Err(RtuError::InvalidFrame("write echo mismatch"));
    }
    Ok(())
}

/// A port owner implements one complete request/response exchange. On timeout
/// or malformed partial frame it must flush/re-synchronize before returning;
/// callers must not automatically replay writes.
pub trait RtuTransport: Send + Sync {
    fn exchange(&self, request: &[u8], timeout: Duration) -> Result<Vec<u8>, RtuError>;
}

#[derive(Clone, Copy, Debug)]
pub struct FunctionPolicy {
    pub read_coils: bool,
    pub read_discrete_inputs: bool,
    pub read_holding_registers: bool,
    pub read_input_registers: bool,
    pub write_single_register: bool,
    pub write_multiple_registers: bool,
}

#[derive(Default)]
struct Schedule {
    next: u64,
    serving: u64,
}
struct Scheduler {
    state: Mutex<Schedule>,
    ready: Condvar,
}
struct Turn<'a> {
    scheduler: &'a Scheduler,
}
impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let mut state = self.scheduler.state.lock().unwrap();
        state.serving = state.serving.wrapping_add(1);
        self.scheduler.ready.notify_all();
    }
}

/// Serializes whole RTU request/response exchanges in FIFO ticket order so
/// concurrent callers cannot interleave frames on a shared half-duplex bus.
pub struct RtuBus<T> {
    transport: Arc<T>,
    scheduler: Scheduler,
    policy: FunctionPolicy,
}
impl<T: RtuTransport> RtuBus<T> {
    pub fn new(transport: Arc<T>, policy: FunctionPolicy) -> Self {
        Self {
            transport,
            scheduler: Scheduler {
                state: Mutex::new(Schedule::default()),
                ready: Condvar::new(),
            },
            policy,
        }
    }
    fn turn(&self) -> Turn<'_> {
        let mut s = self.scheduler.state.lock().unwrap();
        let ticket = s.next;
        s.next = s.next.wrapping_add(1);
        while s.serving != ticket {
            s = self.scheduler.ready.wait(s).unwrap();
        }
        Turn {
            scheduler: &self.scheduler,
        }
    }
    pub fn read(
        &self,
        cfg: RtuConfig,
        kind: ReadKind,
        address: u16,
        quantity: u16,
    ) -> Result<Vec<u16>, RtuError> {
        let enabled = match kind {
            ReadKind::Coils => self.policy.read_coils,
            ReadKind::DiscreteInputs => self.policy.read_discrete_inputs,
            ReadKind::HoldingRegisters => self.policy.read_holding_registers,
            ReadKind::InputRegisters => self.policy.read_input_registers,
        };
        if !enabled {
            return Err(RtuError::InvalidRequest(
                "read function is disabled by policy",
            ));
        }
        let request = read_request(cfg.slave, kind, address, quantity)?;
        let _turn = self.turn();
        let reply = transact(self.transport.as_ref(), cfg, &request)?;
        parse_read_response(&reply, cfg.slave, kind, quantity)
    }
    pub fn write_register(&self, cfg: RtuConfig, address: u16, value: u16) -> Result<(), RtuError> {
        if !self.policy.write_single_register {
            return Err(RtuError::UnauthorizedWrite);
        }
        let request = write_single_register(cfg.slave, address, value)?;
        let _turn = self.turn();
        let reply = transact(self.transport.as_ref(), cfg, &request)?;
        validate_write_echo(&reply, cfg.slave, 6, address, value)
    }
    pub fn write_registers(
        &self,
        cfg: RtuConfig,
        address: u16,
        values: &[u16],
    ) -> Result<(), RtuError> {
        if !self.policy.write_multiple_registers {
            return Err(RtuError::UnauthorizedWrite);
        }
        let request = write_registers(cfg.slave, address, values)?;
        let _turn = self.turn();
        let reply = transact(self.transport.as_ref(), cfg, &request)?;
        validate_write_echo(&reply, cfg.slave, 16, address, values.len() as u16)
    }
}

pub fn transact<T: RtuTransport>(
    transport: &T,
    config: RtuConfig,
    request: &[u8],
) -> Result<Vec<u8>, RtuError> {
    if request.len() < 4 || request.len() > MAX_ADU_BYTES || request[0] != config.slave {
        return Err(RtuError::InvalidRequest(
            "request does not match configured target or frame bound",
        ));
    }
    transport.exchange(request, config.timeout)
}

fn response_payload(adu: &[u8], slave: u8, function: u8) -> Result<&[u8], RtuError> {
    if adu.len() < 5 || adu.len() > MAX_ADU_BYTES {
        return Err(RtuError::InvalidFrame("ADU length out of range"));
    }
    if crc16(&adu[..adu.len() - 2]) != u16::from_le_bytes([adu[adu.len() - 2], adu[adu.len() - 1]])
    {
        return Err(RtuError::CrcMismatch);
    }
    if adu[0] != slave {
        return Err(RtuError::InvalidFrame("wrong slave"));
    }
    if adu[1] == (function | 0x80) {
        if adu.len() != 5 {
            return Err(RtuError::InvalidFrame("exception frame length"));
        }
        return Err(RtuError::Exception {
            function,
            code: adu[2],
        });
    }
    if adu[1] != function {
        return Err(RtuError::InvalidFrame("wrong function"));
    }
    Ok(&adu[1..adu.len() - 2])
}
fn validate_slave(slave: u8) -> Result<(), RtuError> {
    if (1..=247).contains(&slave) {
        Ok(())
    } else {
        Err(RtuError::InvalidRequest("slave must be 1..=247"))
    }
}
fn hi(v: u16) -> u8 {
    (v >> 8) as u8
}
fn lo(v: u16) -> u8 {
    v as u8
}
fn frame(slave: u8, pdu: &[u8]) -> Result<Vec<u8>, RtuError> {
    let mut out = vec![slave];
    out.extend_from_slice(pdu);
    if out.len() + 2 > MAX_ADU_BYTES {
        return Err(RtuError::InvalidRequest("ADU too large"));
    }
    out.extend(crc16(&out).to_le_bytes());
    Ok(out)
}
pub fn crc16(bytes: &[u8]) -> u16 {
    let mut crc = 0xffff;
    for byte in bytes {
        crc ^= *byte as u16;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xa001
            } else {
                crc >> 1
            };
        }
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tower::ServiceExt;
    fn with_crc(mut b: Vec<u8>) -> Vec<u8> {
        let c = crc16(&b);
        b.extend(c.to_le_bytes());
        b
    }
    #[test]
    fn crc_and_typed_frames() {
        assert_eq!(crc16(b"123456789"), 0x4b37);
        assert_eq!(
            read_request(1, ReadKind::HoldingRegisters, 0x1234, 2).unwrap(),
            with_crc(vec![1, 3, 0x12, 0x34, 0, 2])
        );
        assert_eq!(
            write_single_register(1, 0x10, 0xabcd).unwrap(),
            with_crc(vec![1, 6, 0, 0x10, 0xab, 0xcd])
        );
        assert_eq!(
            write_registers(1, 4, &[0x1234, 0xabcd]).unwrap(),
            with_crc(vec![1, 16, 0, 4, 0, 2, 4, 0x12, 0x34, 0xab, 0xcd])
        );
    }
    #[test]
    fn response_types_exceptions_and_invalid_frames() {
        let response = with_crc(vec![1, 3, 4, 0x12, 0x34, 0xab, 0xcd]);
        assert_eq!(
            parse_read_response(&response, 1, ReadKind::HoldingRegisters, 2).unwrap(),
            vec![0x1234, 0xabcd]
        );
        assert_eq!(
            parse_read_response(
                &with_crc(vec![1, 0x83, 2]),
                1,
                ReadKind::HoldingRegisters,
                1
            ),
            Err(RtuError::Exception {
                function: 3,
                code: 2
            })
        );
        assert_eq!(
            parse_read_response(
                &with_crc(vec![2, 3, 2, 0, 1]),
                1,
                ReadKind::HoldingRegisters,
                1
            ),
            Err(RtuError::InvalidFrame("wrong slave"))
        );
        let mut bad = response.clone();
        bad[2] = 0;
        assert_eq!(
            parse_read_response(&bad, 1, ReadKind::HoldingRegisters, 2),
            Err(RtuError::CrcMismatch)
        );
        assert_eq!(
            parse_read_response(
                &with_crc(vec![1, 3, 2, 0, 1]),
                1,
                ReadKind::HoldingRegisters,
                2
            ),
            Err(RtuError::InvalidFrame("read byte count mismatch"))
        );
    }
    struct Peer {
        replies: Mutex<Vec<Result<Vec<u8>, RtuError>>>,
        calls: Mutex<usize>,
    }
    impl RtuTransport for Peer {
        fn exchange(&self, _: &[u8], _: Duration) -> Result<Vec<u8>, RtuError> {
            *self.calls.lock().unwrap() += 1;
            self.replies.lock().unwrap().remove(0)
        }
    }
    #[test]
    fn timeout_is_returned_without_automatic_retry_then_recovers() {
        let peer = Peer {
            replies: Mutex::new(vec![
                Err(RtuError::Timeout),
                Ok(with_crc(vec![1, 3, 2, 0, 7])),
            ]),
            calls: Mutex::new(0),
        };
        let cfg = RtuConfig::new(1, Duration::from_millis(100)).unwrap();
        let req = read_request(1, ReadKind::HoldingRegisters, 0, 1).unwrap();
        assert_eq!(transact(&peer, cfg, &req), Err(RtuError::Timeout));
        let reply = transact(&peer, cfg, &req).unwrap();
        assert_eq!(
            parse_read_response(&reply, 1, ReadKind::HoldingRegisters, 1).unwrap(),
            vec![7]
        );
        assert_eq!(*peer.calls.lock().unwrap(), 2);
    }

    #[test]
    fn write_policy_denies_before_touching_transport() {
        let peer = Peer {
            replies: Mutex::new(vec![]),
            calls: Mutex::new(0),
        };
        let bus = RtuBus::new(
            Arc::new(peer),
            FunctionPolicy {
                read_coils: false,
                read_discrete_inputs: false,
                read_holding_registers: true,
                read_input_registers: true,
                write_single_register: false,
                write_multiple_registers: false,
            },
        );
        let cfg = RtuConfig::new(1, Duration::from_millis(50)).unwrap();
        assert_eq!(
            bus.write_register(cfg, 0, 1),
            Err(RtuError::UnauthorizedWrite)
        );
        assert_eq!(*bus.transport.calls.lock().unwrap(), 0);
    }

    #[test]
    fn concurrent_transactions_never_overlap_on_shared_bus() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::thread;
        struct SlowPeer {
            active: AtomicUsize,
            max_active: AtomicUsize,
        }
        impl RtuTransport for SlowPeer {
            fn exchange(&self, req: &[u8], _: Duration) -> Result<Vec<u8>, RtuError> {
                let n = self.active.fetch_add(1, Ordering::SeqCst) + 1;
                self.max_active.fetch_max(n, Ordering::SeqCst);
                thread::sleep(Duration::from_millis(10));
                self.active.fetch_sub(1, Ordering::SeqCst);
                Ok(with_crc(vec![req[0], 3, 2, 0, 42]))
            }
        }
        let peer = Arc::new(SlowPeer {
            active: AtomicUsize::new(0),
            max_active: AtomicUsize::new(0),
        });
        let bus = Arc::new(RtuBus::new(
            peer.clone(),
            FunctionPolicy {
                read_coils: false,
                read_discrete_inputs: false,
                read_holding_registers: true,
                read_input_registers: false,
                write_single_register: false,
                write_multiple_registers: false,
            },
        ));
        let cfg = RtuConfig::new(1, Duration::from_secs(1)).unwrap();
        let workers: Vec<_> = (0..8)
            .map(|_| {
                let bus = bus.clone();
                thread::spawn(move || {
                    assert_eq!(
                        bus.read(cfg, ReadKind::HoldingRegisters, 0, 1).unwrap(),
                        vec![42]
                    )
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
        assert_eq!(peer.max_active.load(Ordering::SeqCst), 1);
    }

    struct FakeSerial {
        response: std::collections::VecDeque<u8>,
        events: Arc<Mutex<Vec<String>>>,
    }
    impl RtuSerialIo for FakeSerial {
        fn write_all(&mut self, bytes: &[u8]) -> std::io::Result<()> {
            self.events
                .lock()
                .unwrap()
                .push(format!("write:{}", bytes.len()));
            Ok(())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.events.lock().unwrap().push("flush".into());
            Ok(())
        }
        fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
            self.events.lock().unwrap().push("read".into());
            match self.response.pop_front() {
                Some(value) => {
                    bytes[0] = value;
                    Ok(1)
                }
                None => Err(std::io::ErrorKind::TimedOut.into()),
            }
        }
        fn set_read_timeout(&mut self, _: Duration) -> std::io::Result<()> {
            Ok(())
        }
        fn set_rts(&mut self, high: bool) -> std::io::Result<()> {
            self.events.lock().unwrap().push(format!("rts:{high}"));
            Ok(())
        }
        fn clear(&mut self) -> std::io::Result<()> {
            self.events.lock().unwrap().push("clear".into());
            Ok(())
        }
    }

    fn serial_config() -> RtuSerialConfig {
        RtuSerialConfig::new(
            "/dev/ttyUSB2",
            &[PathBuf::from("/dev/ttyUSB2")],
            Some(Path::new("/dev/ttyS0")),
            19_200,
            serialport::Parity::Even,
            serialport::StopBits::One,
            Duration::from_millis(100),
            RtsTurnaround::Manual,
            Duration::ZERO,
            Duration::ZERO,
            &[7],
        )
        .unwrap()
    }

    #[test]
    fn serial_config_requires_allowlisted_dedicated_port_and_valid_slaves() {
        let args = (
            19_200,
            serialport::Parity::None,
            serialport::StopBits::One,
            Duration::from_millis(50),
            RtsTurnaround::Automatic,
            Duration::ZERO,
            Duration::ZERO,
            &[1][..],
        );
        assert!(RtuSerialConfig::new(
            "/dev/ttyUSB2",
            &[],
            None,
            args.0,
            args.1,
            args.2,
            args.3,
            args.4,
            args.5,
            args.6,
            args.7
        )
        .is_err());
        assert!(RtuSerialConfig::new(
            "/dev/ttyUSB2",
            &[PathBuf::from("/dev/ttyUSB2")],
            Some(Path::new("/dev/ttyUSB2")),
            args.0,
            args.1,
            args.2,
            args.3,
            args.4,
            args.5,
            args.6,
            args.7
        )
        .is_err());
        assert!(RtuSerialConfig::new(
            "/dev/../dev/ttyUSB2",
            &[PathBuf::from("/dev/../dev/ttyUSB2")],
            None,
            args.0,
            args.1,
            args.2,
            args.3,
            args.4,
            args.5,
            args.6,
            args.7
        )
        .is_err());
        assert!(RtuSerialConfig::new(
            "/dev/ttyUSB2",
            &[PathBuf::from("/dev/ttyUSB2")],
            None,
            args.0,
            args.1,
            args.2,
            args.3,
            args.4,
            args.5,
            args.6,
            &[]
        )
        .is_err());
    }

    #[test]
    fn serial_exchange_frames_response_and_applies_manual_rts_turnaround() {
        let events = Arc::new(Mutex::new(Vec::new()));
        // FC6 echo frame: slave, function, address, value, CRC.
        let response = with_crc(vec![7, 6, 0, 9, 0x12, 0x34]);
        let io = FakeSerial {
            response: response.into(),
            events: events.clone(),
        };
        let transport = RtuSerialTransport::from_io(serial_config(), Box::new(io));
        let req = write_single_register(7, 9, 0x1234).unwrap();
        assert_eq!(
            transport
                .exchange(&req, Duration::from_secs(1))
                .unwrap()
                .len(),
            8
        );
        let events = events.lock().unwrap();
        assert_eq!(
            &events[..5],
            ["clear", "rts:true", "write:8", "flush", "rts:false"]
        );
        assert_eq!(events.last().unwrap(), "read");
    }

    #[test]
    fn serial_exchange_frames_exception_response() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let response = with_crc(vec![7, 0x83, 2]);
        let io = FakeSerial {
            response: response.clone().into(),
            events,
        };
        let transport = RtuSerialTransport::from_io(serial_config(), Box::new(io));
        let req = read_request(7, ReadKind::HoldingRegisters, 0, 1).unwrap();
        assert_eq!(
            transport.exchange(&req, Duration::from_secs(1)).unwrap(),
            response
        );
    }

    #[cfg(target_os = "linux")]
    fn open_pty_fixture() -> Option<(PathBuf, std::fs::File)> {
        use std::os::fd::FromRawFd;
        let fd = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC) };
        if fd < 0 {
            return None;
        }
        let master = unsafe { std::fs::File::from_raw_fd(fd) };
        if unsafe { libc::grantpt(fd) } != 0 || unsafe { libc::unlockpt(fd) } != 0 {
            return None;
        }
        let mut name = vec![0i8; 256];
        if unsafe { libc::ptsname_r(fd, name.as_mut_ptr(), name.len()) } != 0 {
            return None;
        }
        let path = unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        Some((PathBuf::from(path), master))
    }

    #[cfg(target_os = "linux")]
    fn peer_read_exact(
        master: &mut std::fs::File,
        bytes: &mut [u8],
        timeout: Duration,
    ) -> std::io::Result<()> {
        use std::os::fd::AsRawFd;
        let deadline = Instant::now() + timeout;
        let mut offset = 0;
        while offset < bytes.len() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            let mut descriptor = libc::pollfd {
                fd: master.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let wait_ms = remaining.as_millis().min(i32::MAX as u128).max(1) as i32;
            let ready = unsafe { libc::poll(&mut descriptor, 1, wait_ms) };
            if ready == 0 {
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            if ready < 0 {
                let error = std::io::Error::last_os_error();
                if error.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            let count = master.read(&mut bytes[offset..])?;
            if count == 0 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            offset += count;
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn pty_offline_peer_checks_authorized_io_exception_and_recovery() {
        let Some((device, mut master)) = open_pty_fixture() else {
            // Linux systems without a usable devpts mount cannot run this
            // integration fixture; the in-memory serial tests still run.
            return;
        };
        let config = RtuSerialConfig::new(
            device.clone(),
            &[device],
            None,
            9_600,
            serialport::Parity::Even,
            serialport::StopBits::One,
            Duration::from_millis(150),
            RtsTurnaround::Automatic,
            Duration::ZERO,
            Duration::ZERO,
            &[7, 8],
        )
        .expect("valid PTY RTU config");
        let service = Arc::new(
            RtuSerialService::open(
                config,
                FunctionPolicy {
                    read_coils: false,
                    read_discrete_inputs: false,
                    read_holding_registers: true,
                    read_input_registers: true,
                    write_single_register: true,
                    write_multiple_registers: true,
                },
            )
            .expect("open PTY as serial transport"),
        );
        let (response_consumed, wait_for_consumed) = std::sync::mpsc::channel();
        let peer = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for index in 0..5 {
                // The test peer independently parses fixed-size read/single
                // write RTU requests and computes its own response ADUs.
                let mut request = [0u8; 8];
                peer_read_exact(&mut master, &mut request, Duration::from_secs(3))
                    .expect("receive RTU request on PTY master");
                requests.push(request);
                let response = match index {
                    0 => with_crc(vec![7, 3, 2, 0x12, 0x34]),
                    1 => request.to_vec(),
                    2 => with_crc(vec![7, 0x83, 2]),
                    3 => vec![7, 3, 2], // truncate before data+CRC
                    4 => with_crc(vec![8, 3, 2, 0x00, 0x2a]),
                    _ => unreachable!(),
                };
                master.write_all(&response).unwrap_or_else(|error| {
                    panic!(
                        "offline peer response {index} after {} requests failed: {error}",
                        requests.len()
                    )
                });
            }
            wait_for_consumed
                .recv_timeout(Duration::from_secs(2))
                .expect("client consumed final PTY response");
            requests
        });

        assert_eq!(
            service
                .read_registers(7, RegisterKind::Holding, 0x10, 1)
                .unwrap(),
            vec![0x1234]
        );

        // The write traverses the exact-grant HTTP handler and the real serial
        // transport. A read-only principal was separately denied by the
        // injected-operation route test above.
        let mut request = axum::http::Request::builder()
            .method("POST")
            .uri("/buses/modbus-rtu/plant-a/7/register")
            .header("content-type", "application/json")
            .body(axum::body::Body::from(r#"{"address":16,"value":51966}"#))
            .unwrap();
        request
            .extensions_mut()
            .insert(ozma_api::AuthenticatedPrincipal {
                id: "plant-writer".into(),
                grants: BTreeSet::from(["modbus.write:plant-a:7".into()]),
            });
        let response = router(Some(HttpService {
            bus_id: "plant-a".into(),
            operations: service.clone(),
        }))
        .oneshot(request)
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        assert_eq!(
            service.read_registers(7, RegisterKind::Holding, 0x20, 1),
            Err(RtuError::Exception {
                function: 3,
                code: 2
            })
        );
        assert_eq!(
            service.read_registers(7, RegisterKind::Holding, 0x30, 1),
            Err(RtuError::Timeout)
        );
        let other_slave = service.read_registers(8, RegisterKind::Holding, 0x40, 1);
        response_consumed
            .send(())
            .expect("peer is waiting for final response consumption");
        let requests = peer.join().expect("offline peer thread");
        assert_eq!(other_slave, Ok(vec![42]));
        assert_eq!(requests.len(), 5);
        assert_eq!(&requests[0][..6], &[7, 3, 0, 0x10, 0, 1]);
        assert_eq!(&requests[1][..6], &[7, 6, 0, 0x10, 0xca, 0xfe]);
        assert_eq!(&requests[2][..2], &[7, 3]);
        assert_eq!(&requests[3][..2], &[7, 3]);
        assert_eq!(&requests[4][..2], &[8, 3]);
    }
}
