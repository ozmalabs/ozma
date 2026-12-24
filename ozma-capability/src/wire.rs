// SPDX-License-Identifier: AGPL-3.0-only
//! The capability wire, `org.ozma.capability-wire/1`: frames, the broker
//! envelope, typed payloads and the classification rules both ends apply.
//!
//! A frame is a 4-byte big-endian length (1 to 65536) and that many bytes of
//! strict JSON (duplicate keys, `NaN`, `Infinity`, invalid UTF-8 and number
//! tokens over 1024 characters refused). Values keep their member order and
//! exact numbers (serde_json `preserve_order`, `arbitrary_precision`).

use base64::Engine;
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
/// The contract ABI this crate implements (revision 4).
pub const ABI_1_1: Abi = Abi { major: 1, minor: 1 };
/// The contract ABI this crate implements (revision 9).
pub const ABI: Abi = Abi { major: 1, minor: 6 };
/// Liveness probe defaults (ABI 1.1, `lifecycle.ping_interval_ms` and
/// `ping_timeout_ms`), and how many consecutive misses make a connection hung.
pub const PING_INTERVAL_MS: u64 = 10_000;
pub const PING_TIMEOUT_MS: u64 = 5_000;
pub const PING_MISSES: u32 = 2;
/// Default and largest WebSocket message (ABI 1.1 `max_message_bytes`). On a
/// 1.0 connection a message is one chunk of at most [`INLINE_BODY_BYTES`].
pub const WEBSOCKET_MESSAGE_BYTES: u64 = 32 * 1024;
pub const MAX_MESSAGE_BYTES: u64 = 16 * 1024 * 1024;
/// A `content-length` value is 1 to 16 ASCII digits (2^53 - 1 fits).
pub const CONTENT_LENGTH_DIGITS: usize = 16;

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
    // Two passes: the first refuses duplicate keys at any depth without
    // building a value; the second builds the value with serde_json, which
    // keeps member order and exact number tokens. (The broker crate's
    // `StrictJson` visitor builds numbers from `u64`/`f64`, which under
    // `arbitrary_precision` would turn every number into an object.)
    serde_json::from_str::<NoDuplicates>(text).map_err(|e| close(format!("not strict JSON: {e}")))?;
    let value = serde_json::from_str::<Value>(text).map_err(|e| close(format!("not strict JSON: {e}")))?;
    if !crate::canonical::numbers_within_limit(&value) {
        return Err(close(format!(
            "a number token exceeds {} characters",
            crate::canonical::MAX_NUMBER_CHARS
        )));
    }
    Ok(value)
}

/// Deserializes any JSON, refusing duplicate object keys at every depth.
struct NoDuplicates;

impl<'de> Deserialize<'de> for NoDuplicates {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = NoDuplicates;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("JSON")
            }
            fn visit_bool<E>(self, _: bool) -> Result<NoDuplicates, E> {
                Ok(NoDuplicates)
            }
            fn visit_i64<E>(self, _: i64) -> Result<NoDuplicates, E> {
                Ok(NoDuplicates)
            }
            fn visit_u64<E>(self, _: u64) -> Result<NoDuplicates, E> {
                Ok(NoDuplicates)
            }
            fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<NoDuplicates, E> {
                if v.is_finite() {
                    Ok(NoDuplicates)
                } else {
                    Err(E::custom("non-finite number"))
                }
            }
            fn visit_str<E>(self, _: &str) -> Result<NoDuplicates, E> {
                Ok(NoDuplicates)
            }
            fn visit_unit<E>(self) -> Result<NoDuplicates, E> {
                Ok(NoDuplicates)
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<NoDuplicates, A::Error> {
                while seq.next_element::<NoDuplicates>()?.is_some() {}
                Ok(NoDuplicates)
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<NoDuplicates, A::Error> {
                let mut seen = std::collections::HashSet::new();
                while let Some(key) = map.next_key::<String>()? {
                    if !seen.insert(key) {
                        return Err(serde::de::Error::custom("duplicate JSON object key"));
                    }
                    map.next_value::<NoDuplicates>()?;
                }
                Ok(NoDuplicates)
            }
        }
        d.deserialize_any(V)
    }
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
    if !crate::canonical::numbers_within_limit(value) {
        return Err(invalid(format!(
            "a number token exceeds {} characters",
            crate::canonical::MAX_NUMBER_CHARS
        )));
    }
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
    /// ABI 1.1: reconnect of a running generation after a controller restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readmit: Option<Readmit>,
}

/// The state a reconnecting worker was in (ABI 1.1 `hello.readmit.phase`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadmitPhase {
    Registered,
    Serving,
    Draining,
}

/// `hello.readmit` (ABI 1.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Readmit {
    pub generation: u64,
    pub phase: ReadmitPhase,
}

/// Whether the core still holds the receipts of requests a readmitted
/// generation sent before the reconnect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoreReceipts {
    Kept,
    Lost,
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
    /// ABI 1.1: a WebSocket message fragment; the message continues.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continues: Option<bool>,
}

impl StreamPayload {
    pub fn continues(&self) -> bool {
        self.continues == Some(true)
    }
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
    /// ABI 1.1: the call's body follows as `data` stream frames.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub streamed: Option<bool>,
    /// ABI 1.1: the caller accepts a streamed result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_stream: Option<bool>,
}

impl RpcPayload {
    pub fn is_streamed(&self) -> bool {
        self.streamed == Some(true)
    }

    pub fn accepts_stream(&self) -> bool {
        self.response_stream == Some(true)
    }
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
    /// ABI 1.1 liveness probe: every state after hello, no state change,
    /// no receipt.
    Ping,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LifecyclePayload {
    pub phase: Phase,
    pub generation: u64,
    pub timeout_ms: u64,
    /// ABI 1.1, `register` only: every lease of the manifest, granted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leases: Option<Vec<LeaseGrant>>,
}

impl LifecyclePayload {
    pub fn new(phase: Phase, generation: u64, timeout_ms: u64) -> Self {
        Self {
            phase,
            generation,
            timeout_ms,
            leases: None,
        }
    }
}

/// One resolved egress destination of a `network` lease grant: a host
/// `{protocol, host, port}` or (ABI 1.2) a range `{protocol, cidr, ports}`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EgressDestination {
    pub protocol: crate::manifest::EgressProtocol,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cidr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ports: Option<Vec<crate::manifest::PortSpec>>,
}

impl EgressDestination {
    /// A host destination.
    pub fn host(protocol: crate::manifest::EgressProtocol, host: impl Into<String>, port: u32) -> Self {
        Self { protocol, host: Some(host.into()), port: Some(port), cidr: None, ports: None }
    }

    /// The destination of a manifest or policy egress (not a profile).
    pub fn from_egress(e: &crate::manifest::Egress) -> Option<Self> {
        Some(Self { protocol: e.protocol?, host: e.host.clone(), port: e.port, cidr: e.cidr.clone(), ports: e.ports.clone() })
    }

    pub fn is_range(&self) -> bool {
        self.cidr.is_some()
    }

    fn well_formed(&self) -> bool {
        match (&self.host, self.port, &self.cidr, &self.ports) {
            (Some(h), Some(p), None, None) => !h.is_empty() && h.len() <= 253 && (1..=65535).contains(&p),
            (None, None, Some(c), Some(ports)) => {
                (4..=49).contains(&c.len())
                    && (1..=16).contains(&ports.len())
                    && ports.iter().all(|p| match *p {
                        crate::manifest::PortSpec::One(v) => (1..=65535).contains(&v),
                        crate::manifest::PortSpec::Range(r) => (1..=65535).contains(&r.from) && (1..=65535).contains(&r.to),
                    })
            }
            _ => false,
        }
    }
}

/// Whether a granted `network` lease allows a connection: a host
/// destination by exact name or address and port, a range when `host` is
/// an IP address in the network and the port is listed. For a DNS name the
/// range applies to each address it resolves to at connect time.
pub fn egress_allows(grant: &LeaseGrant, protocol: crate::manifest::EgressProtocol, host: &str, port: u32) -> bool {
    let address: Option<std::net::IpAddr> = host.trim_start_matches('[').trim_end_matches(']').parse().ok();
    grant.egress.iter().flatten().any(|d| {
        if d.protocol != protocol {
            return false;
        }
        if d.host.as_deref() == Some(host) && d.port == Some(port) {
            return true;
        }
        match (&d.cidr, address) {
            (Some(c), Some(a)) => {
                crate::manifest::Cidr::parse(c).is_ok_and(|n| n.contains(a))
                    && d.ports.iter().flatten().any(|p| p.contains(port))
            }
            _ => false,
        }
    })
}

/// How a network grant's egress is enforced (ABI 1.2 `enforcement`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Enforcement {
    /// A provider blocks every other destination (`ozmad` on OzmaOS).
    Enforced,
    /// Nothing does: the capability checks each connection itself.
    Cooperative,
}

/// The enforcement a provider reports: `enforced` for `ozmad`,
/// `cooperative` on a conventional host.
pub fn network_enforcement(provider: &str) -> Enforcement {
    if provider == "ozmad" {
        Enforcement::Enforced
    } else {
        Enforcement::Cooperative
    }
}

/// A granted lease (ABI 1.1 `leaseGrant`): `{id, kind}` with the field of
/// its kind and, on an exclusive lease, `epoch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeaseGrant {
    pub id: String,
    pub kind: crate::manifest::LeaseKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub egress: Option<Vec<EgressDestination>>,
    /// ABI 1.2, network grants: how egress is enforced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enforcement: Option<Enforcement>,
}

impl LeaseGrant {
    /// A grant of `id` of `kind` with no fields yet.
    pub fn new(id: impl Into<String>, kind: crate::manifest::LeaseKind) -> Self {
        Self {
            id: id.into(),
            kind,
            epoch: None,
            path: None,
            name: None,
            handle: None,
            address: None,
            egress: None,
            enforcement: None,
        }
    }

    /// The one field a grant of each kind carries.
    pub fn field_of(kind: crate::manifest::LeaseKind) -> &'static str {
        use crate::manifest::LeaseKind::*;
        match kind {
            Storage | Device => "path",
            Setting => "name",
            Secret | HostNetwork | HostService => "handle",
            Port => "address",
            Network => "egress",
        }
    }

    fn fields(&self) -> Vec<&'static str> {
        let mut f = Vec::new();
        if self.path.is_some() {
            f.push("path");
        }
        if self.name.is_some() {
            f.push("name");
        }
        if self.handle.is_some() {
            f.push("handle");
        }
        if self.address.is_some() {
            f.push("address");
        }
        if self.egress.is_some() {
            f.push("egress");
        }
        f
    }

    fn well_formed(&self) -> bool {
        naming::valid_id(&self.id)
            && self.epoch.is_none_or(|e| (1..=MAX_GENERATION).contains(&e))
            && self.path.as_ref().is_none_or(|p| !p.is_empty() && p.len() <= 4096)
            && self.name.as_deref().is_none_or(valid_text)
            && self.handle.as_deref().is_none_or(naming::valid_launch_handle)
            && self.address.as_ref().is_none_or(|a| !a.is_empty() && a.chars().count() <= 256)
            && self.egress.as_ref().is_none_or(|e| e.len() <= 256 && e.iter().all(EgressDestination::well_formed))
    }

    /// The grant as sent on a connection at `minor`: below 1.2 no
    /// `enforcement` and no range destination.
    pub fn for_minor(mut self, minor: u32) -> Self {
        if minor < 2 {
            self.enforcement = None;
            if let Some(e) = &mut self.egress {
                e.retain(|d| !d.is_range());
            }
        }
        self
    }
}

/// The capability's check of `register` `leases` (ABI 1.1): one grant per
/// lease request of the manifest and nothing else, of the requested kind,
/// with that kind's field and no other, and an epoch exactly on exclusive
/// leases. `invalid_request` otherwise, before the register handler runs.
pub fn check_lease_grants(manifest: &crate::manifest::Manifest, leases: &[LeaseGrant]) -> Result<(), FaultError> {
    check_lease_grants_at(manifest, Some(leases), 1)
}

/// [`check_lease_grants`] at the negotiated minor (revision 5): a 1.1+
/// `register` without `leases` for a manifest with resources is
/// `invalid_request`; at 1.2 every network grant reports `enforcement`,
/// and below 1.2 neither `enforcement` nor an egress range appears.
pub fn check_lease_grants_at(
    manifest: &crate::manifest::Manifest,
    leases: Option<&[LeaseGrant]>,
    minor: u32,
) -> Result<(), FaultError> {
    let Some(leases) = leases else {
        if manifest.resources.is_empty() {
            return Ok(());
        }
        let want: Vec<&str> = manifest.resources.iter().map(|r| r.id.as_str()).collect();
        return Err(invalid(format!("register without leases; the manifest requests {want:?}")));
    };
    check_grant_set(manifest, leases)?;
    for grant in leases {
        let network = grant.kind == crate::manifest::LeaseKind::Network;
        if network && minor >= 2 && grant.enforcement.is_none() {
            return Err(invalid(format!("lease {}: an ABI 1.2 network grant reports enforcement", grant.id)));
        }
        if grant.enforcement.is_some() && (!network || minor < 2) {
            return Err(invalid(format!("lease {}: enforcement is for ABI 1.2 network grants", grant.id)));
        }
        for d in grant.egress.iter().flatten().filter(|d| d.is_range()) {
            if minor < 2 {
                return Err(invalid(format!("lease {}: an egress range needs ABI 1.2", grant.id)));
            }
            let e = crate::manifest::Egress { cidr: d.cidr.clone(), ports: d.ports.clone(), ..Default::default() };
            crate::manifest::check_egress_range(&format!("lease {}", grant.id), &e).map_err(|m| invalid(m.to_string()))?;
        }
    }
    Ok(())
}

fn check_grant_set(manifest: &crate::manifest::Manifest, leases: &[LeaseGrant]) -> Result<(), FaultError> {
    let mut want: Vec<&str> = manifest.resources.iter().map(|r| r.id.as_str()).collect();
    let mut have: Vec<&str> = leases.iter().map(|g| g.id.as_str()).collect();
    want.sort_unstable();
    have.sort_unstable();
    let unique = {
        let mut h = have.clone();
        h.dedup();
        h.len() == have.len()
    };
    if want != have || !unique {
        return Err(invalid(format!("register grants {have:?}, the manifest requests {want:?}")));
    }
    for grant in leases {
        let Some(request) = manifest.resources.iter().find(|r| r.id == grant.id) else {
            return Err(invalid(format!("lease {} is not requested", grant.id)));
        };
        if grant.kind != request.kind {
            return Err(invalid(format!("lease {} granted as another kind than requested", grant.id)));
        }
        if grant.fields() != [LeaseGrant::field_of(grant.kind)] {
            return Err(invalid(format!(
                "lease {} carries {} and nothing else",
                grant.id,
                LeaseGrant::field_of(grant.kind)
            )));
        }
        if grant.epoch.is_some() != (request.use_ == crate::manifest::LeaseUse::Exclusive) {
            return Err(invalid(format!("lease {}: an epoch exactly on exclusive leases", grant.id)));
        }
    }
    Ok(())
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
    /// ABI 1.1: the generation was readmitted; the connection starts in
    /// `registered` (`phase`), and `core_receipts` says whether the core
    /// still holds the receipts of requests it sent before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readmitted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<ReadmitPhase>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core_receipts: Option<CoreReceipts>,
}

impl HelloResult {
    /// The schema: `readmitted` (true), `phase` (`registered`) and
    /// `core_receipts` appear together or not at all.
    pub fn well_formed(&self) -> bool {
        matches!(
            (self.readmitted, self.phase, self.core_receipts),
            (None, None, _) | (Some(true), Some(ReadmitPhase::Registered), Some(_))
        )
    }

    /// The capability's check at the negotiated minor (revision 5): from
    /// ABI 1.2 every result carries `core_receipts`; below it only with
    /// `readmitted`. A violation is an invalid response.
    pub fn check_at(&self, minor: u32) -> bool {
        self.well_formed()
            && if minor >= 2 { self.core_receipts.is_some() } else { self.core_receipts.is_none() || self.readmitted.is_some() }
    }

    /// What a reconnected worker assumes about the core's receipts: the
    /// result's `core_receipts`, or `lost` without one (a 1.1 plain hello).
    pub fn reconnect_core_receipts(&self) -> CoreReceipts {
        self.core_receipts.unwrap_or(CoreReceipts::Lost)
    }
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

    pub fn digest(&self) -> crate::canonical::Digest {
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

/// The fault side of a result: the fault and, from ABI 1.3, an optional
/// code (`{"Err": "conflict", "code": "scenario_node_offline"}`). serde's
/// own `Result` encoding is externally tagged with exactly one member, so
/// it cannot carry `code`; this type and [`result_value`] do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireFault {
    pub fault: Fault,
    /// `[a-z0-9_.]{1,64}`, never user text. Kept in receipts; removed on a
    /// connection below 1.3 ([`result_at`]).
    pub code: Option<String>,
}

impl WireFault {
    /// A fault with a code; a code that breaks the grammar is dropped.
    pub fn coded(fault: Fault, code: impl Into<String>) -> Self {
        let code = code.into();
        Self { fault, code: valid_fault_code(&code).then_some(code) }
    }
}

impl From<Fault> for WireFault {
    fn from(fault: Fault) -> Self {
        Self { fault, code: None }
    }
}

impl PartialEq<Fault> for WireFault {
    fn eq(&self, other: &Fault) -> bool {
        self.fault == *other
    }
}

/// A result as it travels: `Ok(value)` or `Err(fault and code)`.
pub type WireResult = Result<Value, WireFault>;

/// The ABI 1.3 fault code grammar, `[a-z0-9_.]{1,64}` and nothing else.
pub fn valid_fault_code(code: &str) -> bool {
    (1..=64).contains(&code.len()) && code.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'.')
}

/// The minor from which a fault may carry a code.
pub const FAULT_CODE_MINOR: u32 = 3;

pub fn result_value(result: &WireResult) -> Value {
    match result {
        Ok(v) => json!({ "Ok": v }),
        Err(WireFault { fault, code: Some(c) }) => json!({ "Err": fault_name(*fault), "code": c }),
        Err(WireFault { fault, code: None }) => json!({ "Err": fault_name(*fault) }),
    }
}

/// A result as it is sent on a connection that negotiated `minor`: the
/// code stays at 1.3 and is removed below it; the fault never changes.
pub fn result_at(result: &WireResult, minor: u32) -> WireResult {
    match result {
        Err(f) if minor < FAULT_CODE_MINOR && f.code.is_some() => Err(f.fault.into()),
        other => other.clone(),
    }
}

/// The result a sender writes for a fault and a code: the code only at
/// 1.3 and only when it fits the grammar (an SDK logs a dropped code's
/// length, never its value).
pub fn fault_result(fault: Fault, code: Option<&str>, minor: u32) -> WireResult {
    match code {
        Some(c) if minor >= FAULT_CODE_MINOR && valid_fault_code(c) => Err(WireFault { fault, code: Some(c.into()) }),
        Some(c) => {
            if minor >= FAULT_CODE_MINOR {
                tracing::debug!(length = c.len(), "dropped a fault code that breaks the grammar");
            }
            Err(fault.into())
        }
        None => Err(fault.into()),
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
    /// `code` beside `Err` (ABI 1.3), unchecked. Below 1.3 a result with a
    /// code is not an envelope ([`ResponseEnvelope::check_minor`]).
    pub code: Option<Value>,
}

impl ResponseEnvelope {
    /// Below ABI 1.3 a result with `code` is not an envelope and closes
    /// the connection, like any other extra member.
    pub fn check_minor(&self, minor: u32) -> Result<(), FrameError> {
        if self.code.is_some() && minor < FAULT_CODE_MINOR {
            return Err(close("result is not Ok or Err"));
        }
        Ok(())
    }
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
    // `{"Ok": v}`, `{"Err": f}` or (ABI 1.3, checked against the
    // connection's minor by the receiver) `{"Err": f, "code": c}`.
    let code = if result.len() == 2 && result.contains_key("Err") { result.remove("code") } else { None };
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
        code,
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
            check(
                p.readmit.is_none_or(|r| (1..=MAX_GENERATION).contains(&r.generation)),
                "readmit generation",
            )?;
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
            check(p.continues.is_none_or(|c| c), "continues")?;
            check(
                !p.continues() || matches!(p.chunk, ChunkKind::Text | ChunkKind::Binary),
                "continues only on text and binary chunks",
            )?;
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
            check(p.streamed.is_none_or(|s| s), "streamed")?;
            check(p.response_stream.is_none_or(|s| s), "response_stream")?;
            if let Some(c) = &p.context {
                check(c.well_formed(), "context")?;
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
            check(p.leases.is_none() || p.phase == Phase::Register, "leases only in register")?;
            check(
                p.leases.as_ref().is_none_or(|l| l.len() <= 128 && l.iter().all(LeaseGrant::well_formed)),
                "leases",
            )?;
            check(valid_timeout(p.timeout_ms), "timeout_ms")
        }
    }
}

/// What a request was, as the sender remembers it, to check its response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sent {
    Hello,
    Http(crate::manifest::RouteKind),
    /// A forwarded `HEAD` (revision 5): its result has no body and its
    /// `content-length` is not compared with one.
    HttpHead,
    Stream,
    Rpc,
    /// An `rpc` sent with `response_stream` (ABI 1.1): its result may be streamed.
    RpcStream,
    Event,
    Lifecycle(Phase),
}

/// Check a response against the request it answers. Returns the outcome:
/// a typed fault, or the `Ok` value after its schema check. An invalid
/// response fails the request with `backend_unavailable`; use
/// [`checked_response`] to tell it from a typed `backend_unavailable`.
pub fn check_response(response: &ResponseEnvelope, sent: &Sent) -> WireResult {
    checked_response(response, sent).unwrap_or(Err(Fault::BackendUnavailable.into()))
}

/// `None` for a response that is invalid for the request it answers.
pub fn checked_response(response: &ResponseEnvelope, sent: &Sent) -> Option<WireResult> {
    if !naming::valid_request_id(&response.request_id) || check_version(&response.protocol_version).is_err() {
        return None;
    }
    match &response.result {
        RawResult::Err(v) => {
            let fault = v.as_str().and_then(parse_fault)?;
            match &response.code {
                None => Some(Err(fault.into())),
                // A code that breaks the grammar makes the response invalid.
                Some(Value::String(c)) if valid_fault_code(c) => Some(Err(WireFault { fault, code: Some(c.clone()) })),
                Some(_) => None,
            }
        }
        RawResult::Ok(v) => {
            let ok = match sent {
                Sent::Hello => de::<HelloResult>(v).is_ok_and(|h| {
                    h.well_formed()
                        && h.max_frame_bytes == MAX_FRAME_BYTES as u64
                        && h.receipt_ttl_ms >= 1
                        && (1..=64).contains(&h.stream_window)
                        && naming::valid_id(&h.capability)
                }),
                Sent::Http(kind) => de::<HttpResult>(v).is_ok_and(|r| check_http_result(&r, *kind)),
                Sent::HttpHead => de::<HttpResult>(v).is_ok_and(|r| {
                    check_http_result_shape(&r, crate::manifest::RouteKind::Http)
                        && check_result_headers("HEAD", &r.headers, r.body_b64.as_deref(), r.streamed == Some(true)).is_ok()
                }),
                Sent::Lifecycle(Phase::Health) => de::<HealthResult>(v)
                    .is_ok_and(|h| h.healthy && h.detail.as_ref().is_none_or(|d| d.chars().count() <= 512)),
                Sent::Stream | Sent::Event | Sent::Lifecycle(_) => de::<Ack>(v).is_ok(),
                // A streamed result (top-level `streamed`) answers only a
                // call that accepts one, and then `streamed` is true.
                Sent::Rpc => v.get("streamed").is_none(),
                Sent::RpcStream => v.get("streamed").is_none_or(|s| s == &Value::Bool(true)),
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
    check_http_result_shape(r, kind) && check_body_headers(&r.headers, r.body_b64.as_deref(), r.streamed == Some(true)).is_ok()
}

/// [`check_http_result`] without the content-length rule.
fn check_http_result_shape(r: &HttpResult, kind: crate::manifest::RouteKind) -> bool {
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

/// The ABI 1.1 fields a request uses. A connection that negotiated 1.0
/// never carries one: the sender leaves them out and the receiver answers
/// one with `invalid_request` ([`check_abi`]).
pub fn abi_features(request: &Request) -> Vec<&'static str> {
    let mut used = Vec::new();
    match request {
        Request::Hello(p) if p.readmit.is_some() => used.push("hello readmit"),
        Request::Http(p) => {
            if p.context.auth_method.is_some() {
                used.push("http context auth_method");
            }
            if p.context.client_cert.is_some() {
                used.push("http context client_cert");
            }
        }
        Request::Rpc(p) => {
            if p.context.as_ref().is_some_and(|c| c.auth_method.is_some()) {
                used.push("rpc context auth_method");
            }
            if p.streamed.is_some() {
                used.push("rpc streamed");
            }
            if p.response_stream.is_some() {
                used.push("rpc response_stream");
            }
        }
        Request::Stream(p) if p.continues.is_some() => used.push("stream continues"),
        Request::Lifecycle(p) => {
            if p.phase == Phase::Ping {
                used.push("lifecycle ping");
            }
            if p.leases.is_some() {
                used.push("lifecycle leases");
            }
        }
        _ => {}
    }
    used
}

/// `invalid_request` for an ABI 1.1 field on a connection that negotiated
/// minor 0.
pub fn check_abi(request: &Request, minor: u32) -> Result<(), FaultError> {
    let as_strings = |v: Vec<&'static str>| v.into_iter().map(String::from).collect::<Vec<_>>();
    for (needs, used) in [
        (1, as_strings(abi_features(request))),
        (2, abi12_features(request)),
        (4, as_strings(abi14_features(request))),
        (5, as_strings(abi15_features(request))),
        (6, as_strings(abi16_features(request))),
    ] {
        if minor < needs && !used.is_empty() {
            return Err(invalid(format!("{} needs contract ABI 1.{needs}", used.join(", "))));
        }
    }
    Ok(())
}

/// The ABI 1.2 fields a request uses: an `http` context `credential`, and
/// in `register` leases an egress range or an `enforcement` report.
pub fn abi12_features(request: &Request) -> Vec<String> {
    let mut used = Vec::new();
    match request {
        Request::Http(p) if p.context.credential.is_some() => used.push("http context credential".to_string()),
        Request::Lifecycle(p) => {
            for g in p.leases.iter().flatten() {
                if g.enforcement.is_some() {
                    used.push(format!("lease {} enforcement", g.id));
                }
                if g.egress.iter().flatten().any(EgressDestination::is_range) {
                    used.push(format!("lease {} egress range", g.id));
                }
            }
        }
        _ => {}
    }
    used
}

/// The ABI 1.5 fields a request uses: authenticated-at browser session context.
pub fn abi15_features(request: &Request) -> Vec<&'static str> {
    match request {
        Request::Http(p) if p.context.authenticated_at_ms.is_some() => vec!["http context authenticated_at_ms"],
        _ => Vec::new(),
    }
}

/// The ABI 1.6 wire field: all present HTTP credential sources.
pub fn abi16_features(request: &Request) -> Vec<&'static str> {
    match request {
        Request::Http(p) if p.context.credentials.is_some() => vec!["http context credentials"],
        _ => Vec::new(),
    }
}

/// The ABI 1.4 fields a request uses: an `http` context `auth_failed`.
/// (The 1.3 field, a fault code, is in responses: [`ResponseEnvelope::check_minor`].)
pub fn abi14_features(request: &Request) -> Vec<&'static str> {
    match request {
        Request::Http(p) if p.context.auth_failed.is_some() => vec!["http context auth_failed"],
        _ => Vec::new(),
    }
}
#[cfg(test)]
mod authenticated_at_abi_tests {
    use super::*;

    fn request(authenticated_at_ms: Option<u64>) -> Request {
        Request::Http(HttpPayload {
            route: "auth.userinfo.public".into(),
            method: crate::manifest::Method::Get,
            path: "/auth/userinfo".into(),
            query: None,
            headers: Vec::new(),
            body_b64: None,
            streamed: None,
            timeout_ms: 1_000,
            context: HttpContext {
                principal: Some(crate::context::Principal {
                    kind: crate::context::PrincipalKind::User,
                    id: crate::context::PrincipalId::new("alice").unwrap(),
                }),
                scopes: Some(vec![crate::scopes::Scope::Read]),
                session: Some(crate::context::SessionId::new("s1").unwrap()),
                auth_method: Some(crate::context::AuthMethod::BrowserSession),
                authenticated_at_ms,
                ..HttpContext::default()
            },
        })
    }

    #[test]
    fn authenticated_at_requires_abi_1_5() {
        let with_time = request(Some(1_700_000_000_123));
        assert_eq!(check_abi(&with_time, 4).unwrap_err().fault, Fault::InvalidRequest);
        assert!(check_abi(&with_time, 5).is_ok());
        assert!(check_abi(&request(None), 4).is_ok());
    }
}

/// `content-length` against the body of a forwarded request or an `http`
/// result (revision 4, item 4; applies on 1.0 connections too):
/// `transfer-encoding` is never forwarded; `content-length` repeated (two
/// fields or a list) or not 1 to 16 ASCII digits is refused; an inline
/// body must have exactly the declared length; a non-zero length needs an
/// inline or a streamed body. Returns the declared length.
/// [`check_body_headers`] for a result to a request of `method`
/// (revision 5): a `HEAD` result has no body (an empty inline body counts
/// as none) and its one well-formed `content-length` is the length a `GET`
/// would return, not compared with a body.
pub fn check_result_headers(
    method: &str,
    headers: &[(String, String)],
    body_b64: Option<&str>,
    streamed: bool,
) -> Result<Option<u64>, FaultError> {
    if method != "HEAD" {
        return check_body_headers(headers, body_b64, streamed);
    }
    if streamed || body_b64.is_some_and(|b| !b.is_empty()) {
        return Err(invalid("a HEAD result has no body"));
    }
    check_body_headers(headers, None, true)
}

pub fn check_body_headers(
    headers: &[(String, String)],
    body_b64: Option<&str>,
    streamed: bool,
) -> Result<Option<u64>, FaultError> {
    if headers.iter().any(|(n, _)| n == "transfer-encoding") {
        return Err(invalid("transfer-encoding is not forwarded"));
    }
    let mut values = headers.iter().filter(|(n, _)| n == "content-length").map(|(_, v)| v.as_str());
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(invalid("repeated content-length"));
    }
    let declared = parse_content_length(value).ok_or_else(|| invalid(format!("malformed content-length {value:?}")))?;
    match body_b64 {
        Some(b) => {
            let actual = b64_decode(b)?.len() as u64;
            if actual != declared {
                return Err(invalid(format!("content-length {declared} but the inline body has {actual} bytes")));
            }
        }
        None if !streamed && declared != 0 => {
            return Err(invalid(format!("content-length {declared} without a body")));
        }
        None => {}
    }
    Ok(Some(declared))
}

/// A `content-length` value: 1 to 16 ASCII digits (leading zeros allowed).
pub fn parse_content_length(value: &str) -> Option<u64> {
    if value.is_empty() || value.len() > CONTENT_LENGTH_DIGITS || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

/// What the edge answers before dispatch for a client request's body
/// framing, or `None` to forward: 400 for a repeated or malformed
/// `content-length` or one sent with `transfer-encoding`; 413 for a
/// declared length over the route's `max_body_bytes`. `headers` are the
/// client's, any case.
pub fn edge_request_body(headers: &[(String, String)], max_body_bytes: Option<u64>) -> Option<u16> {
    let lengths: Vec<&str> = headers
        .iter()
        .filter(|(n, _)| n.eq_ignore_ascii_case("content-length"))
        .map(|(_, v)| v.trim())
        .collect();
    let chunked = headers.iter().any(|(n, _)| n.eq_ignore_ascii_case("transfer-encoding"));
    if (!lengths.is_empty() && chunked) || lengths.len() > 1 {
        return Some(400);
    }
    if let Some(v) = lengths.first() {
        let Some(declared) = parse_content_length(v) else {
            return Some(400);
        };
        if max_body_bytes.is_some_and(|m| declared > m) {
            return Some(413);
        }
    }
    None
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
/// the socket with 1009 (ABI 1.0; see [`websocket_message`] for 1.1).
pub fn websocket_message_fits(size: usize) -> bool {
    size <= INLINE_BODY_BYTES
}

/// How a side forwards a WebSocket message of `size` bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessagePlan {
    /// One chunk.
    Send,
    /// ABI 1.1: this many chunks of the same kind, all but the last with
    /// `continues`, each at most 32 KiB.
    Fragments(usize),
    /// Over the limit: close the socket with 1009.
    TooBig,
}

/// [`MessagePlan`] for a message on a route with `max_message_bytes` on a
/// connection that negotiated `minor` (1.0 keeps the 32 KiB limit).
pub fn websocket_message(size: usize, max_message_bytes: u64, minor: u32) -> MessagePlan {
    let limit = if minor >= 1 { max_message_bytes } else { WEBSOCKET_MESSAGE_BYTES };
    if size as u64 > limit {
        MessagePlan::TooBig
    } else if size <= INLINE_BODY_BYTES {
        MessagePlan::Send
    } else {
        MessagePlan::Fragments(size.div_ceil(INLINE_BODY_BYTES))
    }
}

/// What a [`MessageAssembler`] makes of one chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Assembled {
    /// The message continues.
    Fragment,
    /// A whole message: its kind and bytes.
    Message(ChunkKind, bytes::Bytes),
    /// The message passed `max_message_bytes`: close with 1009.
    TooBig,
    /// A close ended a partial message, which is discarded.
    Discarded,
    /// A close with no message in progress.
    Closed,
}

/// The receiver of WebSocket messages on one stream direction (ABI 1.1
/// fragments): reassembles `continues` chunks up to `max_message_bytes`.
#[derive(Debug, Clone)]
pub struct MessageAssembler {
    limit: u64,
    kind: Option<ChunkKind>,
    buf: Vec<u8>,
}

impl MessageAssembler {
    pub fn new(max_message_bytes: u64) -> Self {
        Self {
            limit: max_message_bytes,
            kind: None,
            buf: Vec::new(),
        }
    }

    /// Feed one chunk. A chunk of the other kind before a message ends is
    /// `invalid_request`.
    pub fn feed(&mut self, kind: ChunkKind, data: &[u8], continues: bool) -> Result<Assembled, FaultError> {
        if kind == ChunkKind::Close {
            let partial = self.kind.take().is_some();
            self.buf.clear();
            return Ok(if partial { Assembled::Discarded } else { Assembled::Closed });
        }
        if let Some(k) = self.kind {
            if k != kind {
                return Err(invalid("a chunk of another kind inside a WebSocket message"));
            }
        }
        if (self.buf.len() + data.len()) as u64 > self.limit {
            self.kind = None;
            self.buf.clear();
            return Ok(Assembled::TooBig);
        }
        self.buf.extend_from_slice(data);
        if continues {
            self.kind = Some(kind);
            return Ok(Assembled::Fragment);
        }
        self.kind = None;
        Ok(Assembled::Message(kind, bytes::Bytes::from(std::mem::take(&mut self.buf))))
    }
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
        Operation::Lifecycle => Err(Fault::Unavailable.into()),
        _ => Err(Fault::BackendUnavailable.into()),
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

/// A streamed response (an `http` body or, ABI 1.1, an `rpc` result) still
/// running after its answer: it may stream until the request's late-work
/// limit (deadline + `drain_timeout_ms`), then the sender ends it with
/// `close` 1011 and its receipt is `uncertain`. A WebSocket is not capped.
pub fn response_stream_running(
    request: &Request,
    received_ms: u64,
    now_ms: u64,
    drain_timeout_ms: u64,
    websocket: bool,
) -> bool {
    if websocket {
        return true;
    }
    late_work(request, received_ms, now_ms, drain_timeout_ms) != LateWork::Cancel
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

/// Default `timeout_ms` of a call made outside a request (revision 5).
pub const RPC_TIMEOUT_MS: u64 = 30_000;

/// The `timeout_ms` an SDK sends on an `rpc` (revision 5): the caller's own
/// bound (default 30000 ms), and for a call made while handling a request
/// (`handling`: received at, timeout) no more than that request's remaining
/// time less the reply margin. With no time left the call is refused with
/// `uncertain` before it is sent.
pub fn call_timeout_ms(requested_ms: Option<u64>, handling: Option<(u64, u64)>, now_ms: u64) -> Result<u64, FaultError> {
    let bound = requested_ms.unwrap_or(RPC_TIMEOUT_MS);
    match handling {
        None => Ok(bound),
        Some((received_at, timeout_ms)) => {
            let end = received_at + timeout_ms;
            let remaining = end.saturating_sub(REPLY_MARGIN_MS).saturating_sub(now_ms);
            if remaining == 0 || end < REPLY_MARGIN_MS + now_ms {
                return Err(FaultError::new(Fault::Uncertain, "the request being handled has no time left for a call"));
            }
            Ok(bound.min(remaining))
        }
    }
}

/// The deadline the core applies to an `rpc` from a capability, to its own
/// handler or the forwarded call: the frame's `timeout_ms`, and with
/// `on_behalf_of` (dispatched at, timeout) no later than that request's own
/// deadline.
pub fn core_call_deadline_ms(timeout_ms: u64, received_at_ms: u64, on_behalf_of: Option<(u64, u64)>) -> u64 {
    let end = received_at_ms + timeout_ms;
    match on_behalf_of {
        Some((dispatched_at, t)) => end.min(dispatched_at + t),
        None => end,
    }
}

/// A provider's limit on a streamed `rpc` request body (its own, not a
/// manifest field): past it the answer is `resource_exhausted` at once, no
/// receipt, and the frames that still arrive are acknowledged and dropped.
pub fn rpc_body_limit(received_bytes: u64, limit: Option<u64>) -> Option<WireResult> {
    match limit {
        Some(l) if received_bytes > l => Some(Err(Fault::ResourceExhausted.into())),
        _ => None,
    }
}

/// The close the sender of a request body sends once the request was
/// answered before the body ended: 1009 after the body-limit 413, else
/// 1000. The answer stands.
pub fn answered_body_close(answer: &WireResult) -> u16 {
    match answer {
        Ok(v) if v.get("status").and_then(Value::as_u64) == Some(413) => crate::streams::CLOSE_TOO_BIG,
        _ => crate::streams::CLOSE_NORMAL,
    }
}

/// Reconnect delays (revision 5): doubling from `initial_ms`, at most
/// `max_ms` each, while the next attempt starts before `give_up_ms`.
pub fn reconnect_delays(initial_ms: u64, max_ms: u64, give_up_ms: u64) -> Vec<u64> {
    let (mut out, mut spent, mut delay) = (Vec::new(), 0, initial_ms);
    while spent + delay < give_up_ms {
        out.push(delay);
        spent += delay;
        delay = (delay * 2).min(max_ms);
    }
    out
}

pub const RECONNECT_INITIAL_MS: u64 = 50;
pub const RECONNECT_MAX_DELAY_MS: u64 = 2_000;
pub const RECONNECT_GIVE_UP_MS: u64 = 60_000;
