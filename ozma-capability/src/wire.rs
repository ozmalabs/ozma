// SPDX-License-Identifier: AGPL-3.0-only
//! The capability wire, `org.ozma.capability-wire/1`: frames, the broker
//! envelope, typed payloads and the classification rules both ends apply.
//!
//! A frame is a 4-byte big-endian length (1 to 65536) and that many bytes of
//! strict JSON (duplicate keys, `NaN`, `Infinity` and invalid UTF-8 refused,
//! via `ozma-broker-contracts`' [`StrictJson`]).

use base64::Engine;
use ozma_broker_contracts::StrictJson;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::context::{EventContext, HttpContext, RpcContext};
use crate::fault::{fault_name, parse_fault, Fault, FaultError};
use crate::manifest::{Abi, Method};
use crate::naming;

pub const PROTOCOL_VERSION: u64 = 1;
pub const MAX_FRAME_BYTES: usize = 64 * 1024;
/// Largest inline body or stream chunk (decoded bytes).
pub const INLINE_BODY_BYTES: usize = 32 * 1024;
/// `base64` maxLength in the wire schema.
pub const MAX_BASE64_CHARS: usize = 43_692;
/// Deadline of an event without `timeout_ms`.
pub const EVENT_TIMEOUT_MS: u64 = 5_000;
/// Time a receiver keeps back from a deadline so its reply still arrives.
pub const REPLY_MARGIN_MS: u64 = 50;
pub const MAX_TIMEOUT_MS: u64 = 300_000;
pub const MAX_GENERATION: u64 = (1 << 53) - 1;
pub const ENV_SOCKET: &str = "OZMA_CAPABILITY_SOCKET";
pub const ENV_LAUNCH_HANDLE: &str = "OZMA_CAPABILITY_LAUNCH_HANDLE";

/// Why a frame was not accepted.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FrameError {
    /// Close the connection without a reply.
    #[error("close: {0}")]
    Close(String),
    /// Drop the request without a reply and without running it.
    #[error("discard: {0}")]
    Discard(String),
    /// Answer the request with this fault (or, for a response, fail the
    /// request it answers with it).
    #[error(transparent)]
    Fault(#[from] FaultError),
}

fn close(msg: impl Into<String>) -> FrameError {
    FrameError::Close(msg.into())
}

fn invalid(msg: impl Into<String>) -> FaultError {
    FaultError::new(Fault::InvalidRequest, msg)
}

/// Strict JSON: valid UTF-8, no duplicate keys at any depth, no non-finite
/// numbers, no trailing bytes.
pub fn strict_parse(body: &[u8]) -> Result<Value, FrameError> {
    let text = std::str::from_utf8(body).map_err(|e| close(format!("not UTF-8: {e}")))?;
    serde_json::from_str::<StrictJson>(text)
        .map(|s| s.0)
        .map_err(|e| close(format!("not strict JSON: {e}")))
}

/// Split one length-prefixed frame from `data`: `(body, rest)`.
pub fn split_frame(data: &[u8]) -> Result<(&[u8], &[u8]), FrameError> {
    if data.len() < 4 {
        return Err(close("short length prefix"));
    }
    let length = u32::from_be_bytes([data[0], data[1], data[2], data[3]]) as usize;
    check_length(length)?;
    if data.len() - 4 < length {
        return Err(close("truncated frame"));
    }
    Ok((&data[4..4 + length], &data[4 + length..]))
}

/// Length prefix bounds.
pub fn check_length(length: usize) -> Result<(), FrameError> {
    if length == 0 || length > MAX_FRAME_BYTES {
        return Err(close(format!("frame length {length} outside 1..{MAX_FRAME_BYTES}")));
    }
    Ok(())
}

/// Encode a value as one frame. A sender never writes a frame over 64 KiB.
pub fn encode_frame(value: &Value) -> Result<Vec<u8>, FaultError> {
    let body = serde_json::to_vec(value).map_err(|e| invalid(e.to_string()))?;
    if body.is_empty() || body.len() > MAX_FRAME_BYTES {
        return Err(FaultError::new(
            Fault::ResourceExhausted,
            format!("frame of {} bytes exceeds {MAX_FRAME_BYTES}", body.len()),
        ));
    }
    let mut out = Vec::with_capacity(body.len() + 4);
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Hello,
    Http,
    Stream,
    Rpc,
    Event,
    Lifecycle,
}

impl Operation {
    pub fn as_str(self) -> &'static str {
        match self {
            Operation::Hello => "hello",
            Operation::Http => "http",
            Operation::Stream => "stream",
            Operation::Rpc => "rpc",
            Operation::Event => "event",
            Operation::Lifecycle => "lifecycle",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "hello" => Operation::Hello,
            "http" => Operation::Http,
            "stream" => Operation::Stream,
            "rpc" => Operation::Rpc,
            "event" => Operation::Event,
            "lifecycle" => Operation::Lifecycle,
            _ => return None,
        })
    }
}

/// Which end sent a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sender {
    Core,
    Capability,
}

impl Operation {
    /// Who may send this operation.
    pub fn sent_by(self, sender: Sender) -> bool {
        match self {
            Operation::Hello => sender == Sender::Capability,
            Operation::Http | Operation::Lifecycle => sender == Sender::Core,
            Operation::Stream | Operation::Rpc | Operation::Event => true,
        }
    }
}

// ---------------------------------------------------------------------------
// Payloads

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HelloPayload {
    pub contract: Abi,
    pub launch_handle: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpPayload {
    pub route: String,
    pub method: Method,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    pub headers: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub streamed: Option<bool>,
    pub timeout_ms: u64,
    pub context: HttpContext,
}

impl HttpPayload {
    pub fn is_streamed(&self) -> bool {
        self.streamed == Some(true)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChunkKind {
    Data,
    Text,
    Binary,
    Close,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StreamPayload {
    pub stream: String,
    pub seq: u64,
    pub chunk: ChunkKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub close_code: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RpcPayload {
    pub contract: String,
    pub major: u32,
    pub method: String,
    pub args: Map<String, Value>,
    pub timeout_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_behalf_of: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<RpcContext>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventPayload {
    pub topic: String,
    pub major: u32,
    pub data: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<EventContext>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Register,
    Health,
    Serve,
    Drain,
    Unregister,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LifecyclePayload {
    pub phase: Phase,
    pub generation: u64,
    pub timeout_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HelloResult {
    pub contract: Abi,
    pub capability: String,
    pub generation: u64,
    pub max_frame_bytes: u64,
    pub receipt_ttl_ms: u64,
    pub stream_window: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpResult {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub streamed: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HealthResult {
    pub healthy: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ack {}

/// A typed request.
#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    Hello(HelloPayload),
    Http(HttpPayload),
    Stream(StreamPayload),
    Rpc(RpcPayload),
    Event(EventPayload),
    Lifecycle(LifecyclePayload),
}

impl Request {
    pub fn operation(&self) -> Operation {
        match self {
            Request::Hello(_) => Operation::Hello,
            Request::Http(_) => Operation::Http,
            Request::Stream(_) => Operation::Stream,
            Request::Rpc(_) => Operation::Rpc,
            Request::Event(_) => Operation::Event,
            Request::Lifecycle(_) => Operation::Lifecycle,
        }
    }

    pub fn payload_value(&self) -> Value {
        let v = match self {
            Request::Hello(p) => serde_json::to_value(p),
            Request::Http(p) => serde_json::to_value(p),
            Request::Stream(p) => serde_json::to_value(p),
            Request::Rpc(p) => serde_json::to_value(p),
            Request::Event(p) => serde_json::to_value(p),
            Request::Lifecycle(p) => serde_json::to_value(p),
        };
        v.unwrap_or(Value::Null)
    }

    /// Whether the payload carries a `context`.
    pub fn has_context(&self) -> bool {
        match self {
            Request::Rpc(p) => p.context.is_some(),
            Request::Event(p) => p.context.is_some(),
            Request::Http(_) => true,
            _ => false,
        }
    }

    /// The deadline the sender declared, or the event default.
    pub fn timeout_ms(&self) -> Option<u64> {
        match self {
            Request::Http(p) => Some(p.timeout_ms),
            Request::Rpc(p) => Some(p.timeout_ms),
            Request::Lifecycle(p) => Some(p.timeout_ms),
            Request::Event(p) => Some(p.timeout_ms.unwrap_or(EVENT_TIMEOUT_MS)),
            _ => None,
        }
    }
}

/// A request with its ID and the payload as received (for the digest).
#[derive(Debug, Clone, PartialEq)]
pub struct RequestEnvelope {
    pub request_id: String,
    pub request: Request,
    pub payload: Value,
}

impl RequestEnvelope {
    pub fn new(request_id: impl Into<String>, request: Request) -> Self {
        let payload = request.payload_value();
        Self {
            request_id: request_id.into(),
            request,
            payload,
        }
    }

    pub fn operation(&self) -> Operation {
        self.request.operation()
    }

    pub fn digest(&self) -> [u8; 32] {
        crate::canonical::request_digest(self.operation().as_str(), &self.payload)
    }

    pub fn to_value(&self) -> Value {
        json!({
            "protocol_version": PROTOCOL_VERSION,
            "request_id": self.request_id,
            "operation": self.operation().as_str(),
            "payload": self.payload,
        })
    }

    pub fn encode(&self) -> Result<Vec<u8>, FaultError> {
        encode_frame(&self.to_value())
    }
}

/// A result as it travels: `Ok(value)` or `Err(fault)`.
pub type WireResult = Result<Value, Fault>;

pub fn result_value(result: &WireResult) -> Value {
    match result {
        Ok(v) => json!({ "Ok": v }),
        Err(f) => json!({ "Err": fault_name(*f) }),
    }
}

pub fn encode_response(request_id: &str, result: &WireResult) -> Result<Vec<u8>, FaultError> {
    encode_frame(&json!({
        "protocol_version": PROTOCOL_VERSION,
        "request_id": request_id,
        "result": result_value(result),
    }))
}

/// A parsed response: `result` is still raw until checked against the
/// request it answers.
#[derive(Debug, Clone, PartialEq)]
pub struct ResponseEnvelope {
    pub protocol_version: Value,
    pub request_id: String,
    pub result: RawResult,
}

#[derive(Debug, Clone, PartialEq)]
pub enum RawResult {
    Ok(Value),
    Err(Value),
}

/// A frame that is an envelope.
#[derive(Debug, Clone, PartialEq)]
pub enum Envelope {
    Request {
        protocol_version: Value,
        request_id: String,
        operation: Operation,
        payload: Value,
    },
    Response(ResponseEnvelope),
}

/// Whether a value is an envelope at all. Anything else closes the
/// connection: unknown or missing envelope fields, an unknown operation, a
/// payload that is not an object, or a `result` that is not exactly one of
/// `Ok` and `Err`.
pub fn envelope_kind(value: Value) -> Result<Envelope, FrameError> {
    let Value::Object(mut map) = value else {
        return Err(close("not a broker envelope"));
    };
    let keys: Vec<&str> = map.keys().map(String::as_str).collect();
    let is_request = {
        let mut k = keys.clone();
        k.sort_unstable();
        k == ["operation", "payload", "protocol_version", "request_id"]
    };
    let is_response = {
        let mut k = keys.clone();
        k.sort_unstable();
        k == ["protocol_version", "request_id", "result"]
    };
    if !is_request && !is_response {
        return Err(close("not a broker envelope"));
    }
    let version = map.remove("protocol_version").unwrap_or(Value::Null);
    if !(version.is_i64() || version.is_u64()) {
        return Err(close("envelope field types"));
    }
    let Some(Value::String(request_id)) = map.remove("request_id") else {
        return Err(close("envelope field types"));
    };
    if is_request {
        let operation = map
            .remove("operation")
            .and_then(|o| o.as_str().and_then(Operation::parse))
            .ok_or_else(|| close("unknown operation"))?;
        let payload = map.remove("payload").unwrap_or(Value::Null);
        if !payload.is_object() {
            return Err(close("unknown operation"));
        }
        return Ok(Envelope::Request {
            protocol_version: version,
            request_id,
            operation,
            payload,
        });
    }
    let Some(Value::Object(mut result)) = map.remove("result") else {
        return Err(close("result is not Ok or Err"));
    };
    if result.len() != 1 {
        return Err(close("result is not Ok or Err"));
    }
    let result = if let Some(ok) = result.remove("Ok") {
        RawResult::Ok(ok)
    } else if let Some(err) = result.remove("Err") {
        RawResult::Err(err)
    } else {
        return Err(close("result is not Ok or Err"));
    };
    Ok(Envelope::Response(ResponseEnvelope {
        protocol_version: version,
        request_id,
        result,
    }))
}

fn check_version(version: &Value) -> Result<(), FaultError> {
    if version.as_u64() != Some(PROTOCOL_VERSION) {
        return Err(invalid(format!("protocol_version {version}")));
    }
    Ok(())
}

/// Classify a request envelope: discard for a bad request ID, then version
/// and payload schema (`invalid_request`).
pub fn parse_request(
    protocol_version: &Value,
    request_id: String,
    operation: Operation,
    payload: Value,
) -> Result<RequestEnvelope, FrameError> {
    if !naming::valid_request_id(&request_id) {
        return Err(FrameError::Discard(
            "request_id must be 1..128 of [A-Za-z0-9._-]".into(),
        ));
    }
    check_version(protocol_version)?;
    let request = typed_payload(operation, &payload)?;
    Ok(RequestEnvelope {
        request_id,
        request,
        payload,
    })
}

fn de<T: serde::de::DeserializeOwned>(payload: &Value) -> Result<T, FaultError> {
    serde_json::from_value(payload.clone()).map_err(|e| invalid(e.to_string()))
}

/// Parse and validate an operation's payload as the wire schema does.
pub fn typed_payload(operation: Operation, payload: &Value) -> Result<Request, FaultError> {
    let request = match operation {
        Operation::Hello => Request::Hello(de(payload)?),
        Operation::Http => Request::Http(de(payload)?),
        Operation::Stream => Request::Stream(de(payload)?),
        Operation::Rpc => Request::Rpc(de(payload)?),
        Operation::Event => Request::Event(de(payload)?),
        Operation::Lifecycle => Request::Lifecycle(de(payload)?),
    };
    validate_request(&request)?;
    Ok(request)
}

fn check(cond: bool, what: &str) -> Result<(), FaultError> {
    if cond {
        Ok(())
    } else {
        Err(invalid(what.to_string()))
    }
}

fn valid_base64(s: &str) -> bool {
    if s.len() > MAX_BASE64_CHARS {
        return false;
    }
    let body = s.trim_end_matches('=');
    s.len() - body.len() <= 2
        && body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
}

fn valid_headers(headers: &[(String, String)]) -> bool {
    headers.len() <= 128
        && headers
            .iter()
            .all(|(n, v)| naming::valid_header_name(n) && v.chars().count() <= 8192)
}

fn valid_major(m: u32) -> bool {
    (1..=65535).contains(&m)
}

fn valid_timeout(t: u64) -> bool {
    (1..=MAX_TIMEOUT_MS).contains(&t)
}

fn valid_text(s: &str) -> bool {
    !s.is_empty() && s.chars().count() <= 256
}

fn valid_scopes(scopes: &[crate::scopes::Scope]) -> bool {
    let mut s = scopes.to_vec();
    s.sort();
    s.dedup();
    !scopes.is_empty() && s.len() == scopes.len()
}

fn valid_caller(c: &crate::context::Caller) -> bool {
    naming::valid_id(&c.capability) && (1..=MAX_GENERATION).contains(&c.generation)
}

fn validate_request(request: &Request) -> Result<(), FaultError> {
    match request {
        Request::Hello(p) => {
            check(valid_major(p.contract.major) && p.contract.minor <= 65535, "hello contract")?;
            check(naming::valid_launch_handle(&p.launch_handle), "launch_handle")
        }
        Request::Http(p) => {
            check(naming::valid_id(&p.route), "route")?;
            check(naming::valid_raw_path(&p.path), "path")?;
            check(p.query.as_ref().is_none_or(|q| q.chars().count() <= 8192), "query")?;
            check(valid_headers(&p.headers), "headers")?;
            check(p.body_b64.as_deref().is_none_or(valid_base64), "body_b64")?;
            check(p.streamed.is_none_or(|s| s), "streamed")?;
            check(!(p.body_b64.is_some() && p.streamed.is_some()), "inline and streamed body")?;
            check(valid_timeout(p.timeout_ms), "timeout_ms")?;
            check(p.context.well_formed(), "context")?;
            check(p.context.scopes.as_deref().is_none_or(valid_scopes), "scopes")?;
            check(
                p.context.principal.as_ref().is_none_or(|pr| valid_text(pr.id.as_wire())),
                "principal",
            )?;
            check(
                p.context.session.as_ref().is_none_or(|s| valid_text(s.as_wire())),
                "session",
            )
        }
        Request::Stream(p) => {
            check(naming::valid_request_id(&p.stream), "stream")?;
            check(p.seq <= MAX_GENERATION, "seq")?;
            check(p.close_code.is_none_or(|c| (1000..=4999).contains(&c)), "close_code")?;
            if p.chunk == ChunkKind::Close {
                check(p.data_b64.is_none(), "close carries no data")
            } else {
                check(
                    p.data_b64.as_deref().is_some_and(valid_base64),
                    "chunk data_b64",
                )?;
                check(p.close_code.is_none(), "close_code only on close")
            }
        }
        Request::Rpc(p) => {
            check(naming::valid_contract_name(&p.contract), "contract")?;
            check(valid_major(p.major), "major")?;
            check(naming::valid_method(&p.method), "method")?;
            check(valid_timeout(p.timeout_ms), "timeout_ms")?;
            check(
                p.on_behalf_of.as_deref().is_none_or(naming::valid_request_id),
                "on_behalf_of",
            )?;
            if let Some(c) = &p.context {
                check(valid_caller(&c.caller), "caller")?;
                check(c.scopes.as_deref().is_none_or(valid_scopes), "scopes")?;
                check(
                    c.principal.as_ref().is_none_or(|p| valid_text(p.id.as_wire())),
                    "principal",
                )?;
            }
            Ok(())
        }
        Request::Event(p) => {
            check(naming::valid_topic_name(&p.topic), "topic")?;
            check(valid_major(p.major), "major")?;
            check(p.timeout_ms.is_none_or(valid_timeout), "timeout_ms")?;
            if let Some(c) = &p.context {
                if let crate::context::Publisher::Capability(caller) = &c.publisher {
                    check(valid_caller(caller), "publisher")?;
                }
                check(c.dropped.is_none_or(|d| d >= 1), "dropped")?;
            }
            Ok(())
        }
        Request::Lifecycle(p) => {
            check((1..=MAX_GENERATION).contains(&p.generation), "generation")?;
            check(valid_timeout(p.timeout_ms), "timeout_ms")
        }
    }
}

/// What a request was, as the sender remembers it, to check its response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sent {
    Hello,
    Http(crate::manifest::RouteKind),
    Stream,
    Rpc,
    Event,
    Lifecycle(Phase),
}

/// Check a response against the request it answers. Returns the outcome:
/// a typed fault, or the `Ok` value after its schema check. An invalid
/// response fails the request with `backend_unavailable`; use
/// [`checked_response`] to tell it from a typed `backend_unavailable`.
pub fn check_response(response: &ResponseEnvelope, sent: &Sent) -> WireResult {
    checked_response(response, sent).unwrap_or(Err(Fault::BackendUnavailable))
}

/// `None` for a response that is invalid for the request it answers.
pub fn checked_response(response: &ResponseEnvelope, sent: &Sent) -> Option<WireResult> {
    if !naming::valid_request_id(&response.request_id) || check_version(&response.protocol_version).is_err() {
        return None;
    }
    match &response.result {
        RawResult::Err(v) => v.as_str().and_then(parse_fault).map(Err),
        RawResult::Ok(v) => {
            let ok = match sent {
                Sent::Hello => de::<HelloResult>(v).is_ok_and(|h| {
                    h.max_frame_bytes == MAX_FRAME_BYTES as u64
                        && h.receipt_ttl_ms >= 1
                        && (1..=64).contains(&h.stream_window)
                        && naming::valid_id(&h.capability)
                }),
                Sent::Http(kind) => de::<HttpResult>(v).is_ok_and(|r| check_http_result(&r, *kind)),
                Sent::Lifecycle(Phase::Health) => de::<HealthResult>(v)
                    .is_ok_and(|h| h.healthy && h.detail.as_ref().is_none_or(|d| d.chars().count() <= 512)),
                Sent::Stream | Sent::Event | Sent::Lifecycle(_) => de::<Ack>(v).is_ok(),
                Sent::Rpc => true,
            };
            ok.then(|| Ok(v.clone()))
        }
    }
}

/// Whether `now_ms` is at or past the deadline of a request received at
/// `received_ms` (after which the receiver sends no reply).
pub fn is_late(request: &Request, received_ms: u64, now_ms: u64) -> bool {
    request
        .timeout_ms()
        .is_some_and(|t| now_ms >= received_ms + t)
}

/// An `http` result: status 101 or 200..=599; 101 only on a WebSocket route
/// and without a body; not both inline and streamed.
pub fn check_http_result(r: &HttpResult, kind: crate::manifest::RouteKind) -> bool {
    let status_ok = r.status == 101 || (200..=599).contains(&r.status);
    let body_ok = !(r.body_b64.is_some() && r.streamed.is_some())
        && r.streamed.is_none_or(|s| s)
        && r.body_b64.as_deref().is_none_or(valid_base64)
        && valid_headers(&r.headers);
    let upgrade_ok = r.status != 101
        || (kind == crate::manifest::RouteKind::Websocket
            && r.body_b64.is_none()
            && r.streamed.is_none());
    status_ok && body_ok && upgrade_ok
}

/// Parse one frame body into an envelope.
pub fn parse_envelope(body: &[u8]) -> Result<Envelope, FrameError> {
    envelope_kind(strict_parse(body)?)
}

pub fn b64_encode(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

pub fn b64_decode(s: &str) -> Result<Vec<u8>, FaultError> {
    base64::engine::general_purpose::STANDARD
        .decode(s)
        .map_err(|e| invalid(format!("base64: {e}")))
}

/// Read and remove the launch variables a conventional workload backend
/// sets, so that child processes do not inherit them.
///
/// Removing variables mutates process-global state; call this once at
/// worker start-up, before spawning threads that read the environment.
pub fn take_launch_environment() -> Result<(String, String), FaultError> {
    let socket = std::env::var(ENV_SOCKET);
    let handle = std::env::var(ENV_LAUNCH_HANDLE);
    std::env::remove_var(ENV_SOCKET);
    std::env::remove_var(ENV_LAUNCH_HANDLE);
    match (socket, handle) {
        (Ok(s), Ok(h)) => Ok((s, h)),
        (Err(_), _) => Err(FaultError::new(Fault::Unavailable, format!("{ENV_SOCKET} is not set"))),
        (_, Err(_)) => Err(FaultError::new(
            Fault::Unavailable,
            format!("{ENV_LAUNCH_HANDLE} is not set"),
        )),
    }
}

/// [`take_launch_environment`] over an explicit map (for tests and for
/// backends that build the environment themselves).
pub fn take_launch_variables(
    environ: &mut std::collections::BTreeMap<String, String>,
) -> Result<(String, String), FaultError> {
    let socket = environ.remove(ENV_SOCKET);
    let handle = environ.remove(ENV_LAUNCH_HANDLE);
    match (socket, handle) {
        (Some(s), Some(h)) => Ok((s, h)),
        (None, _) => Err(FaultError::new(Fault::Unavailable, format!("{ENV_SOCKET} is not set"))),
        (_, None) => Err(FaultError::new(
            Fault::Unavailable,
            format!("{ENV_LAUNCH_HANDLE} is not set"),
        )),
    }
}

/// Drain budget: how long a capability waits for in-flight work before it
/// answers `drain`.
pub fn drain_budget_ms(drain_timeout_ms: u64, timeout_ms: u64, margin_ms: u64) -> u64 {
    drain_timeout_ms.min(timeout_ms).saturating_sub(margin_ms)
}

/// The `timeout_ms` the core puts on a `drain` frame: at least
/// `drain_timeout_ms` plus the reply margin, within the wire bound.
pub fn drain_frame_timeout_ms(drain_timeout_ms: u64) -> u64 {
    (drain_timeout_ms + REPLY_MARGIN_MS).clamp(1, MAX_TIMEOUT_MS)
}

/// One WebSocket message is one chunk of at most 32 KiB; a larger one closes
/// the socket with 1009.
pub fn websocket_message_fits(size: usize) -> bool {
    size <= INLINE_BODY_BYTES
}

/// The 413 result a capability returns once a streamed body passes
/// `max_body_bytes`. An HTTP status in an `Ok` result, not a fault.
pub fn body_limit_result(received_bytes: u64, max_body_bytes: Option<u64>) -> Option<HttpResult> {
    let limit = max_body_bytes?;
    (received_bytes > limit).then(|| HttpResult {
        status: 413,
        headers: vec![("content-type".into(), "application/json".into())],
        body_b64: Some(b64_encode(br#"{"detail":"request body too large"}"#)),
        streamed: None,
    })
}

/// The result a capability sends when its handler fails with an error that
/// is not a fault.
pub fn handler_error_result(operation: Operation) -> WireResult {
    match operation {
        Operation::Http => Ok(json!({"status": 500, "headers": []})),
        Operation::Lifecycle => Err(Fault::Unavailable),
        _ => Err(Fault::BackendUnavailable),
    }
}

/// How a `close` chunk ends a streamed HTTP request body (revision 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyEnd {
    /// No code, and the declared `content-length` received (or none declared).
    Complete,
    /// 1009: stopped at `max_body_bytes`; answered with HTTP 413.
    TooLarge,
    /// Any other code, or no code before the declared length. An unanswered
    /// aborted request is answered `uncertain`, which is its receipt.
    Aborted,
}

pub fn request_body_end(close_code: Option<u16>, received_bytes: u64, declared_bytes: Option<u64>) -> BodyEnd {
    match close_code {
        Some(1009) => BodyEnd::TooLarge,
        Some(_) => BodyEnd::Aborted,
        None if declared_bytes.is_some_and(|d| d != received_bytes) => BodyEnd::Aborted,
        None => BodyEnd::Complete,
    }
}

/// What a receiver does with work at `now_ms` (revision 3 late-work limit).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LateWork {
    /// Before the deadline: a reply may be sent.
    Reply,
    /// Past the deadline: finish without a reply; the result is the receipt.
    Finish,
    /// At deadline + `drain_timeout_ms`: cancel; the receipt follows the
    /// cancellation rules.
    Cancel,
}

pub fn late_work(request: &Request, received_ms: u64, now_ms: u64, drain_timeout_ms: u64) -> LateWork {
    let Some(timeout) = request.timeout_ms() else {
        return LateWork::Reply;
    };
    let deadline = received_ms + timeout;
    if now_ms < deadline {
        LateWork::Reply
    } else if now_ms < deadline + drain_timeout_ms {
        LateWork::Finish
    } else {
        LateWork::Cancel
    }
}
