// SPDX-License-Identifier: AGPL-3.0-only
//! The capability manifest, `org.ozma.controller-capability/1`.
//!
//! Types mirror `spec/schemas/core/controller-capability-v1.schema.json`
//! (serde with `deny_unknown_fields`); [`validate_schema`] adds the patterns,
//! ranges and conditionals serde cannot express, and [`validate_rules`] the
//! single-manifest rules of the reference checker. Signature checks live in
//! [`crate::signing`]; set rules in [`crate::set`].

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::naming;
use crate::routes::RouteMatcher;
use crate::scopes::Scope;
use crate::wire::strict_parse;

pub const MANIFEST_SCHEMA: &str = "org.ozma.controller-capability/1";
pub const DEFAULT_HEALTH_TIMEOUT_MS: u64 = 5_000;
pub const DEFAULT_DRAIN_TIMEOUT_MS: u64 = 30_000;
pub const DEFAULT_ROUTE_TIMEOUT_MS: u64 = 30_000;

/// Why a manifest or manifest set was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ManifestError {
    /// Not strict JSON.
    #[error("manifest is not strict JSON: {0}")]
    Json(String),
    /// The schema rejects it.
    #[error("schema: {0}")]
    Schema(String),
    /// The signature set's shape, or the verifier's crypto policy, rejects it.
    #[error("{0}")]
    Signature(String),
    /// A rule beyond the schema rejects it.
    #[error("{0}")]
    Rule(String),
}

impl ManifestError {
    pub fn is_schema(&self) -> bool {
        matches!(self, ManifestError::Schema(_) | ManifestError::Json(_))
    }
}

fn schema(msg: impl Into<String>) -> ManifestError {
    ManifestError::Schema(msg.into())
}

fn rule(msg: impl Into<String>) -> ManifestError {
    ManifestError::Rule(msg.into())
}

/// Contract ABI `{major, minor}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Abi {
    pub major: u32,
    pub minor: u32,
}

impl Abi {
    /// Draft 1 defines contract ABI 1.0.
    pub const DRAFT_1: Abi = Abi { major: 1, minor: 0 };
}

impl std::fmt::Display for Abi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Implementation {
    RustInproc,
    RustProcess,
    PythonProcess,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OriginKind {
    InTree,
    ThirdParty,
}

/// `{"kind": "in-tree"}` or `{"kind": "third-party", "publisher": ...}`.
/// Whether a publisher is verified is local policy, not manifest data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Origin {
    pub kind: OriginKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provided {
    pub contract: String,
    pub major: u32,
    pub minor: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Required {
    pub contract: String,
    pub major: u32,
    pub min_minor: u32,
    /// Methods the capability calls; when present the core denies others.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub methods: Option<Vec<String>>,
}

impl Required {
    pub fn allows_method(&self, method: &str) -> bool {
        self.methods
            .as_ref()
            .is_none_or(|ms| ms.iter().any(|m| m == method))
    }
}

/// A topic major, `{topic, major}`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TopicRef {
    pub topic: String,
    pub major: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Method {
    Get,
    Head,
    Post,
    Put,
    Patch,
    Delete,
    Options,
}

/// Every method, in schema order.
pub const ALL_METHODS: [Method; 7] = [
    Method::Get,
    Method::Head,
    Method::Post,
    Method::Put,
    Method::Patch,
    Method::Delete,
    Method::Options,
];

impl Method {
    /// GET, HEAD and OPTIONS.
    pub fn is_safe(self) -> bool {
        matches!(self, Method::Get | Method::Head | Method::Options)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Head => "HEAD",
            Method::Post => "POST",
            Method::Put => "PUT",
            Method::Patch => "PATCH",
            Method::Delete => "DELETE",
            Method::Options => "OPTIONS",
        }
    }

    pub fn parse(s: &str) -> Option<Method> {
        Some(match s {
            "GET" => Method::Get,
            "HEAD" => Method::Head,
            "POST" => Method::Post,
            "PUT" => Method::Put,
            "PATCH" => Method::Patch,
            "DELETE" => Method::Delete,
            "OPTIONS" => Method::Options,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteKind {
    Http,
    Websocket,
}

/// Whether a route needs an authenticated caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Auth {
    Required,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    pub id: String,
    /// Path template (revision 2).
    pub path: String,
    pub methods: Vec<Method>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<Auth>,
    /// Lowest scope required; absent exactly when `auth` is `none`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<Scope>,
    pub kind: RouteKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_body_bytes: Option<u64>,
    /// ABI 1.1: principal kinds the edge authenticates (default `["user"]`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principals: Option<Vec<RoutePrincipal>>,
    /// ABI 1.1: whether the edge forwards the verified TLS client certificate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_cert: Option<ClientCertMode>,
    /// ABI 1.1, WebSocket routes: largest message in either direction
    /// (default 32768).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_message_bytes: Option<u64>,
    /// ABI 1.2: a credential the handler verifies itself, which the edge
    /// forwards only as `context.credential`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<RouteCredential>,
    /// ABI 1.2: how the edge renders an `ozma-node-forward` answer
    /// (`pass_typed` is ABI 1.3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forward: Option<Forward>,
    /// ABI 1.4: the optional browser session on an `auth: none` route.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_session: Option<BrowserSession>,
}

/// `browser_session` on a route (ABI 1.4); `optional` is the one value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserSession {
    Optional,
}

/// Where the edge looks for a route credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialIn {
    Header,
    Query,
}

impl CredentialIn {
    pub fn as_str(self) -> &'static str {
        match self {
            CredentialIn::Header => "header",
            CredentialIn::Query => "query",
        }
    }
}

/// `scheme` of a header credential source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialScheme {
    Bearer,
}

/// One source of a route credential (ABI 1.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CredentialSource {
    #[serde(rename = "in")]
    pub in_: CredentialIn,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheme: Option<CredentialScheme>,
}

/// Route `credential` (ABI 1.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteCredential {
    pub kind: String,
    pub sources: Vec<CredentialSource>,
}

/// `forward.errors`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForwardErrors {
    #[default]
    Map,
    Relay,
}

/// `forward.headers`: node headers kept and headers added, in order.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForwardHeaders {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub add: Option<serde_json::Map<String, Value>>,
}

/// A status or an inclusive range `{from, to}` of a typed-error matcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StatusSpec {
    One(u32),
    Range(StatusRange),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatusRange {
    pub from: u32,
    pub to: u32,
}

impl StatusSpec {
    pub fn contains(&self, status: u16) -> bool {
        let s = u32::from(status);
        match *self {
            StatusSpec::One(v) => v == s,
            StatusSpec::Range(r) => r.from <= s && s <= r.to,
        }
    }
}

/// JSON types of the typed-error predicate subset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JsonType {
    String,
    Integer,
    Number,
    Boolean,
    Null,
    Object,
    Array,
}

impl JsonType {
    pub fn as_str(self) -> &'static str {
        match self {
            JsonType::String => "string",
            JsonType::Integer => "integer",
            JsonType::Number => "number",
            JsonType::Boolean => "boolean",
            JsonType::Null => "null",
            JsonType::Object => "object",
            JsonType::Array => "array",
        }
    }
}

fn present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(d).map(Some)
}

/// A property schema of a typed-error body predicate (ABI 1.3).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TypedProperty {
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub type_: Option<JsonType>,
    /// Present even when its value is `null`.
    #[serde(rename = "const", default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub const_: Option<Value>,
    #[serde(rename = "enum", default, skip_serializing_if = "Option::is_none")]
    pub enum_: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
}

/// A typed-error body predicate: `{"type": "object", "required", "properties"}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TypedBody {
    #[serde(rename = "type")]
    pub type_: String,
    pub required: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub properties: Option<std::collections::BTreeMap<String, TypedProperty>>,
}

/// One matcher of `forward.pass_typed` (ABI 1.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TypedMatcher {
    pub status: Vec<StatusSpec>,
    pub body: TypedBody,
}

/// Route `forward` (ABI 1.2; `pass_typed` ABI 1.3; `content_types` ABI 1.5).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Forward {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub errors: Option<ForwardErrors>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<ForwardHeaders>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pass_typed: Option<Vec<TypedMatcher>>,
    /// ABI 1.5: media types a node body the edge passes may carry, sent as
    /// listed. Typed documents are exempt and always application/json.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_types: Option<Vec<String>>,
}

/// A principal kind a route accepts (`service` never reaches an `http` route).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutePrincipal {
    User,
    Node,
}

/// `client_cert` on a route (ABI 1.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientCertMode {
    Optional,
    Required,
}

impl Route {
    pub fn timeout_ms(&self) -> u64 {
        self.timeout_ms.unwrap_or(DEFAULT_ROUTE_TIMEOUT_MS)
    }

    /// Principal kinds the route accepts (default `user`).
    pub fn accepts(&self, kind: crate::context::PrincipalKind) -> bool {
        use crate::context::PrincipalKind;
        let listed = |p: RoutePrincipal| self.principals.as_ref().map_or(p == RoutePrincipal::User, |ps| ps.contains(&p));
        match kind {
            PrincipalKind::User => listed(RoutePrincipal::User),
            PrincipalKind::Node => listed(RoutePrincipal::Node),
            PrincipalKind::Service => false,
        }
    }

    /// Largest WebSocket message on this route (default 32 KiB).
    pub fn max_message_bytes(&self) -> u64 {
        self.max_message_bytes.unwrap_or(crate::wire::WEBSOCKET_MESSAGE_BYTES)
    }

    pub fn allows(&self, method: Method) -> bool {
        self.methods.contains(&method)
    }

    pub fn is_unauthenticated(&self) -> bool {
        self.auth == Some(Auth::None)
    }

    /// Whether the edge takes an optional browser session here (ABI 1.4).
    pub fn optional_session(&self) -> bool {
        self.browser_session == Some(BrowserSession::Optional)
    }

    /// A WebSocket route, or one listing a method other than GET, HEAD and
    /// OPTIONS. Decides the receipt class of `auth: none` routes and the
    /// local policy for them.
    pub fn is_write_route(&self) -> bool {
        self.kind == RouteKind::Websocket || self.methods.iter().any(|m| !m.is_safe())
    }

    /// Receipt class: the scope, or for an `auth: none` route the class its
    /// methods give.
    pub fn class(&self) -> Scope {
        match self.scope {
            Some(s) => s,
            None if self.is_write_route() => Scope::Write,
            None => Scope::Read,
        }
    }

    pub fn shape(&self) -> crate::routes::RouteShape<'_> {
        crate::routes::RouteShape {
            path: &self.path,
            methods: Some(&self.methods),
            kind: Some(self.kind),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Events {
    pub publish: Vec<TopicRef>,
    pub subscribe: Vec<TopicRef>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseKind {
    Device,
    Port,
    Storage,
    Secret,
    Setting,
    Network,
    /// ABI 1.1 host-provider placeholder (admitted by local policy `host_leases`).
    #[serde(rename = "host-network")]
    HostNetwork,
    #[serde(rename = "host-service")]
    HostService,
}

impl LeaseKind {
    pub fn is_host_provider(self) -> bool {
        matches!(self, LeaseKind::HostNetwork | LeaseKind::HostService)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            LeaseKind::Device => "device",
            LeaseKind::Port => "port",
            LeaseKind::Storage => "storage",
            LeaseKind::Secret => "secret",
            LeaseKind::Setting => "setting",
            LeaseKind::Network => "network",
            LeaseKind::HostNetwork => "host-network",
            LeaseKind::HostService => "host-service",
        }
    }
}

/// Whether two generations may hold a lease at once (ABI 1.1 `overlap`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Overlap {
    Forbid,
    Allow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseUse {
    Exclusive,
    Shared,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShareWithin {
    Session,
    Principal,
    Mesh,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LeaseAccess {
    Read,
    ReadWrite,
}

/// A lease request in service-dispatch terms.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lease {
    pub id: String,
    pub kind: LeaseKind,
    pub name: String,
    #[serde(rename = "use")]
    pub use_: LeaseUse,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share_within: Option<ShareWithin>,
    pub access: LeaseAccess,
    /// Outbound destination; exactly on `network` leases.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub egress: Option<Egress>,
    /// ABI 1.1: see [`Lease::overlap`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlap: Option<Overlap>,
}

impl Lease {
    /// Whether two generations may hold the lease during a hot update.
    /// Exclusive storage, device, port and host-provider leases forbid
    /// overlap unless the manifest says `allow`; the default applies to 1.0
    /// manifests too.
    pub fn overlap(&self) -> Overlap {
        if let Some(o) = self.overlap {
            return o;
        }
        let kind_forbids = matches!(
            self.kind,
            LeaseKind::Storage | LeaseKind::Device | LeaseKind::Port | LeaseKind::HostNetwork | LeaseKind::HostService
        );
        if self.use_ == LeaseUse::Exclusive && kind_forbids {
            Overlap::Forbid
        } else {
            Overlap::Allow
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EgressProtocol {
    Tcp,
    Udp,
    Http,
    Https,
}

/// `{protocol, host, port}`, `{protocol, cidr, ports}` (ABI 1.2) or `{profile}`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Egress {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<EgressProtocol>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u32>,
    /// ABI 1.2 range: a network in CIDR notation, host bits zero.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cidr: Option<String>,
    /// ABI 1.2 range: ports or inclusive ranges.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ports: Option<Vec<PortSpec>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
}

impl Egress {
    /// Whether this is an ABI 1.2 range destination.
    pub fn is_range(&self) -> bool {
        self.cidr.is_some()
    }
}

/// A port or an inclusive range `{from, to}` of an egress range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PortSpec {
    One(u32),
    Range(PortRange),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortRange {
    pub from: u32,
    pub to: u32,
}

impl PortSpec {
    pub fn contains(&self, port: u32) -> bool {
        match *self {
            PortSpec::One(p) => p == port,
            PortSpec::Range(r) => r.from <= port && port <= r.to,
        }
    }
}

/// A parsed CIDR network: address and prefix length, host bits zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cidr {
    pub addr: std::net::IpAddr,
    pub prefix: u8,
}

impl Cidr {
    /// Parse `a.b.c.d/n` or `v6/n`; `Err` names why (prefix too long, host bits set).
    pub fn parse(s: &str) -> Result<Cidr, String> {
        let (a, p) = s.split_once('/').ok_or_else(|| format!("cidr {s:?}: no prefix length"))?;
        let addr: std::net::IpAddr = a.parse().map_err(|_| format!("cidr {s:?}: {a} is not an IP address"))?;
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) || (p.len() > 1 && p.starts_with('0')) {
            return Err(format!("cidr {s:?}: {p} is not a valid netmask"));
        }
        let prefix: u32 = p.parse().map_err(|_| format!("cidr {s:?}: {p} is not a valid netmask"))?;
        let bits = if addr.is_ipv4() { 32 } else { 128 };
        if prefix > bits {
            return Err(format!("cidr {s:?}: {p} is not a valid netmask"));
        }
        let value = Self::bits(addr);
        let mask = if prefix == 0 { 0 } else { u128::MAX << (128 - prefix) };
        let value_aligned = value << (128 - bits);
        if value_aligned & !mask != 0 {
            return Err(format!("cidr {s:?}: {s} has host bits set"));
        }
        Ok(Cidr { addr, prefix: prefix as u8 })
    }

    fn bits(addr: std::net::IpAddr) -> u128 {
        match addr {
            std::net::IpAddr::V4(a) => u128::from(u32::from(a)),
            std::net::IpAddr::V6(a) => u128::from(a),
        }
    }

    /// Whether `addr` (same family) is in the network.
    pub fn contains(&self, addr: std::net::IpAddr) -> bool {
        if addr.is_ipv4() != self.addr.is_ipv4() {
            return false;
        }
        let bits = if addr.is_ipv4() { 32 } else { 128 };
        let shift = 128 - bits;
        let mask = if self.prefix == 0 { 0 } else { u128::MAX << (128 - u32::from(self.prefix)) };
        ((Self::bits(addr) << shift) & mask) == ((Self::bits(self.addr) << shift) & mask)
    }
}

/// The revision 5 range checks beyond the schema: a parseable network with
/// host bits zero, port ranges that ascend.
pub fn check_egress_range(where_: &str, e: &Egress) -> Result<(), ManifestError> {
    if let Some(c) = &e.cidr {
        Cidr::parse(c).map_err(|m| rule(format!("{where_}: {m}")))?;
    }
    for p in e.ports.iter().flatten() {
        if let PortSpec::Range(r) = p {
            if r.from > r.to {
                return Err(rule(format!("{where_}: port range {}-{} is empty", r.from, r.to)));
            }
        }
    }
    Ok(())
}

/// The schema shape of one egress destination (host form, range or profile).
pub fn valid_egress_shape(e: &Egress) -> bool {
    match (e.protocol, &e.host, e.port, &e.cidr, &e.ports, &e.profile) {
        (Some(_), Some(host), Some(port), None, None, None) => naming::valid_egress_host(host) && (1..=65535).contains(&port),
        (Some(_), None, None, Some(cidr), Some(ports), None) => valid_cidr_text(cidr) && valid_ports(ports),
        (None, None, None, None, None, Some(profile)) => naming::valid_id(profile),
        _ => false,
    }
}

/// The schema's `cidr` pattern and length.
fn valid_cidr_text(c: &str) -> bool {
    if c.len() > 49 {
        return false;
    }
    let Some((a, p)) = c.split_once('/') else { return false };
    let v4 = {
        let parts: Vec<&str> = a.split('.').collect();
        parts.len() == 4
            && parts.iter().all(|x| (1..=3).contains(&x.len()) && x.bytes().all(|b| b.is_ascii_digit()))
            && (1..=2).contains(&p.len())
    };
    let v6 = !a.is_empty() && a.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b) || b == b':' || b == b'.') && (1..=3).contains(&p.len());
    p.bytes().all(|b| b.is_ascii_digit()) && (v4 || v6)
}

fn valid_ports(ports: &[PortSpec]) -> bool {
    (1..=16).contains(&ports.len())
        && ports.iter().all(|p| match *p {
            PortSpec::One(v) => (1..=65535).contains(&v),
            PortSpec::Range(r) => (1..=65535).contains(&r.from) && (1..=65535).contains(&r.to),
        })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TemplateRef {
    pub id: String,
    pub revision: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InstanceKey {
    Singleton,
    PerSession,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dispatch {
    pub template: TemplateRef,
    pub instance_key: InstanceKey,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LifecycleTimeouts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health_timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drain_timeout_ms: Option<u64>,
    /// ABI 1.1 liveness probe interval (default 10000).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ping_interval_ms: Option<u64>,
    /// ABI 1.1 deadline of one probe (default 5000, below the interval).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ping_timeout_ms: Option<u64>,
}

/// How the edge serves a Host claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostRouteMode {
    Redirect,
    Forward,
}

/// A Host name the capability claims at the edge (ABI 1.1 `host_routes`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostRoute {
    pub id: String,
    /// Lowercase DNS name, or `*.` and a name.
    pub host: String,
    /// ID of one of the manifest's `port` leases.
    pub listener: String,
    pub mode: HostRouteMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_session: Option<bool>,
}

/// An object type this capability provides (ABI 1.5, revision 8):
/// `{type, actions, description?}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObjectType {
    #[serde(rename = "type")]
    pub type_: String,
    pub actions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// The `manifest` object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub id: String,
    pub version: String,
    pub contract: Abi,
    pub implementation: Implementation,
    pub origin: Origin,
    pub entrypoint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_group: Option<String>,
    pub provides: Vec<Provided>,
    pub requires: Vec<Required>,
    pub routes: Vec<Route>,
    /// ABI 1.5: object types whose per-object permissions the core keeps,
    /// one provider per type in a set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub objects: Option<Vec<ObjectType>>,
    pub events: Events,
    pub resources: Vec<Lease>,
    pub dispatch: Dispatch,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lifecycle: Option<LifecycleTimeouts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_routes: Option<Vec<HostRoute>>,
}

impl Manifest {
    /// Liveness probe interval (ABI 1.1 default 10000 ms).
    pub fn ping_interval_ms(&self) -> u64 {
        self.lifecycle
            .as_ref()
            .and_then(|l| l.ping_interval_ms)
            .unwrap_or(crate::wire::PING_INTERVAL_MS)
    }

    /// Deadline of one probe (ABI 1.1 default 5000 ms).
    pub fn ping_timeout_ms(&self) -> u64 {
        self.lifecycle
            .as_ref()
            .and_then(|l| l.ping_timeout_ms)
            .unwrap_or(crate::wire::PING_TIMEOUT_MS)
    }

    pub fn host_routes(&self) -> &[HostRoute] {
        self.host_routes.as_deref().unwrap_or(&[])
    }

    /// Whether any lease forbids overlap, making a hot update a hand-off.
    pub fn needs_handoff(&self) -> bool {
        self.resources.iter().any(|l| l.overlap() == Overlap::Forbid)
    }
    pub fn health_timeout_ms(&self) -> u64 {
        self.lifecycle
            .as_ref()
            .and_then(|l| l.health_timeout_ms)
            .unwrap_or(DEFAULT_HEALTH_TIMEOUT_MS)
    }

    pub fn drain_timeout_ms(&self) -> u64 {
        self.lifecycle
            .as_ref()
            .and_then(|l| l.drain_timeout_ms)
            .unwrap_or(DEFAULT_DRAIN_TIMEOUT_MS)
    }

    pub fn route(&self, id: &str) -> Option<&Route> {
        self.routes.iter().find(|r| r.id == id)
    }

    pub fn requirement(&self, contract: &str, major: u32) -> Option<&Required> {
        self.requires
            .iter()
            .find(|r| r.contract == contract && r.major == major)
    }

    pub fn requires_contract(&self, contract: &str, major: u32) -> bool {
        self.requirement(contract, major).is_some()
    }

    /// Whether a concrete topic matches a subscription, exactly or through a
    /// trailing wildcard.
    pub fn subscribes(&self, matcher: &dyn crate::topics::TopicMatcher, topic: &str, major: u32) -> bool {
        let t = TopicRef {
            topic: topic.to_string(),
            major,
        };
        self.events.subscribe.iter().any(|s| matcher.matches(s, &t))
    }

    pub fn provides_contract(&self, contract: &str, major: u32) -> bool {
        self.provides
            .iter()
            .any(|p| p.contract == contract && p.major == major)
    }

    pub fn publishes(&self, topic: &str, major: u32) -> bool {
        self.events
            .publish
            .iter()
            .any(|t| t.topic == topic && t.major == major)
    }
}

/// One signature as it appears in the document (hex string).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignatureDoc {
    pub algorithm: String,
    pub key_id: String,
    pub signature: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DocumentWire {
    schema: String,
    manifest: Value,
    signatures: Vec<SignatureDoc>,
}

/// A parsed, schema-checked manifest document. The `manifest` object is kept
/// as received so that the signed bytes are exactly the canonical form of
/// what the publisher signed.
#[derive(Debug, Clone, PartialEq)]
pub struct ManifestDocument {
    pub manifest: Manifest,
    pub raw_manifest: Value,
    pub signatures: Vec<SignatureDoc>,
}

impl ManifestDocument {
    /// Parse strict JSON bytes and check the schema and single-manifest rules
    /// that do not need a matcher. Signatures are not verified here.
    pub fn from_slice(bytes: &[u8]) -> Result<Self, ManifestError> {
        let value = strict_parse(bytes).map_err(|e| ManifestError::Json(e.to_string()))?;
        Self::from_value(value)
    }

    /// Parse and schema-check an already strict-parsed value.
    pub fn from_value(value: Value) -> Result<Self, ManifestError> {
        let wire: DocumentWire =
            serde_json::from_value(value).map_err(|e| schema(e.to_string()))?;
        if wire.schema != MANIFEST_SCHEMA {
            return Err(schema(format!("schema must be {MANIFEST_SCHEMA}")));
        }
        let manifest: Manifest =
            serde_json::from_value(wire.manifest.clone()).map_err(|e| schema(e.to_string()))?;
        validate_schema(&manifest, &wire.signatures)?;
        Ok(Self {
            manifest,
            raw_manifest: wire.manifest,
            signatures: wire.signatures,
        })
    }

    pub fn to_value(&self) -> Value {
        serde_json::json!({
            "schema": MANIFEST_SCHEMA,
            "manifest": self.raw_manifest,
            "signatures": self.signatures,
        })
    }

    pub fn id(&self) -> &str {
        &self.manifest.id
    }
}

fn text(s: &str, what: &str) -> Result<(), ManifestError> {
    if s.is_empty() || s.chars().count() > 256 {
        return Err(schema(format!("{what} must be 1 to 256 characters")));
    }
    Ok(())
}

fn major(v: u32, what: &str) -> Result<(), ManifestError> {
    if !(1..=65535).contains(&v) {
        return Err(schema(format!("{what} major out of range")));
    }
    Ok(())
}

fn count(v: u32, what: &str) -> Result<(), ManifestError> {
    if v > 65535 {
        return Err(schema(format!("{what} out of range")));
    }
    Ok(())
}

fn max_items<T>(v: &[T], max: usize, what: &str) -> Result<(), ManifestError> {
    if v.len() > max {
        return Err(schema(format!("too many {what}")));
    }
    Ok(())
}

fn credential_schema(r: &Route, c: &RouteCredential) -> Result<(), ManifestError> {
    let kind = c.kind.as_bytes();
    let kind_ok = !kind.is_empty()
        && kind.len() <= 64
        && (kind[0].is_ascii_lowercase() || kind[0].is_ascii_digit())
        && kind.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-');
    if !kind_ok {
        return Err(schema(format!("route {}: credential kind", r.id)));
    }
    if c.sources.is_empty() || c.sources.len() > 4 {
        return Err(schema(format!("route {}: credential sources must hold 1 to 4 entries", r.id)));
    }
    for src in &c.sources {
        let n = src.name.as_bytes();
        if n.is_empty() || n.len() > 64 || !n.iter().all(|b| b.is_ascii_alphanumeric() || b"._~-".contains(b)) {
            return Err(schema(format!("route {}: credential source name", r.id)));
        }
        if src.in_ == CredentialIn::Query && src.scheme.is_some() {
            return Err(schema(format!("route {}: scheme is for header sources", r.id)));
        }
    }
    Ok(())
}

fn forward_header_name(n: &str) -> bool {
    let b = n.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// A `const` or `enum` value of the predicate subset: a string of at most
/// 256 characters, an integer within ±(2^53 − 1), a boolean or null.
fn typed_scalar(v: &Value) -> bool {
    const MAX: f64 = 9_007_199_254_740_991.0;
    match v {
        Value::String(s) => s.chars().count() <= 256,
        Value::Bool(_) | Value::Null => true,
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.unsigned_abs() <= MAX as u64
            } else if n.as_u64().is_some() {
                false
            } else {
                n.as_f64().is_some_and(|f| f.is_finite() && f.fract() == 0.0 && f.abs() <= MAX)
            }
        }
        _ => false,
    }
}

/// The schema's `pattern` grammar: `^lit` or `^(lit|lit...)` with up to
/// eight literals of `[A-Za-z0-9_-]` and `\.`, each 1 to 64 units.
pub fn valid_typed_pattern(p: &str) -> bool {
    fn literal(s: &str) -> bool {
        let b = s.as_bytes();
        let (mut i, mut units) = (0, 0);
        while i < b.len() {
            if b[i] == b'\\' {
                if b.get(i + 1) != Some(&b'.') {
                    return false;
                }
                i += 2;
            } else if b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'-' {
                i += 1;
            } else {
                return false;
            }
            units += 1;
        }
        (1..=64).contains(&units)
    }
    let Some(body) = p.strip_prefix('^') else { return false };
    match body.strip_prefix('(').and_then(|r| r.strip_suffix(')')) {
        Some(inner) => {
            let alts: Vec<&str> = inner.split('|').collect();
            alts.len() <= 8 && alts.iter().all(|a| literal(a))
        }
        None => literal(body),
    }
}

/// A `forward.content_types` media type (revision 8): lowercase
/// `type/subtype` in RFC 9110 token characters, no parameters or wildcards.
pub fn valid_media_type(s: &str) -> bool {
    fn token(part: &str) -> bool {
        let b = part.as_bytes();
        !b.is_empty()
            && b.len() <= 64
            && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
            && b.iter().all(|c| {
                c.is_ascii_lowercase() || c.is_ascii_digit() || b"!#$&^_.+-".contains(c)
            })
    }
    let Some((kind, subtype)) = s.split_once('/') else { return false };
    token(kind) && token(subtype)
}

/// An `objects[].actions` name (revision 8): `[a-z][a-z0-9_]{0,31}`.
pub fn valid_object_action(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 32
        && b[0].is_ascii_lowercase()
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

fn forward_schema(r: &Route, f: &Forward) -> Result<(), ManifestError> {
    let bad = |what: &str| schema(format!("route {}: forward {what}", r.id));
    if let Some(types) = &f.content_types {
        if types.is_empty() || types.len() > 16 {
            return Err(bad("content_types must hold 1 to 16 media types"));
        }
        let unique: BTreeSet<_> = types.iter().collect();
        if unique.len() != types.len() {
            return Err(bad("content_types must hold distinct media types"));
        }
        for media_type in types {
            if !valid_media_type(media_type) {
                return Err(bad("content_types is not a lowercase type/subtype without parameters"));
            }
        }
    }
    if let Some(h) = &f.headers {
        if let Some(keep) = &h.keep {
            let unique: BTreeSet<_> = keep.iter().collect();
            if keep.len() > 32 || unique.len() != keep.len() || !keep.iter().all(|n| forward_header_name(n)) {
                return Err(bad("headers keep"));
            }
        }
        if let Some(add) = &h.add {
            if add.len() > 16
                || !add.iter().all(|(n, v)| forward_header_name(n) && v.as_str().is_some_and(|s| s.chars().count() <= 1024))
            {
                return Err(bad("headers add"));
            }
        }
    }
    if let Some(pt) = &f.pass_typed {
        if pt.is_empty() || pt.len() > 8 {
            return Err(bad("pass_typed must hold 1 to 8 matchers"));
        }
        for m in pt {
            if m.status.is_empty() || m.status.len() > 16 {
                return Err(bad("pass_typed status must hold 1 to 16 entries"));
            }
            for st in &m.status {
                let ok = match *st {
                    StatusSpec::One(v) => (400..=599).contains(&v) && v != 401 && v != 403,
                    StatusSpec::Range(x) => (400..=599).contains(&x.from) && (400..=599).contains(&x.to),
                };
                if !ok {
                    return Err(bad("pass_typed status"));
                }
            }
            let b = &m.body;
            let unique: BTreeSet<_> = b.required.iter().collect();
            if b.type_ != "object"
                || b.required.is_empty()
                || b.required.len() > 16
                || unique.len() != b.required.len()
                || !b.required.iter().all(|n| (1..=64).contains(&n.chars().count()))
            {
                return Err(bad("pass_typed body"));
            }
            for (name, prop) in b.properties.iter().flatten() {
                if !(1..=64).contains(&name.chars().count()) {
                    return Err(bad("pass_typed property name"));
                }
                if prop.type_.is_none() && prop.const_.is_none() && prop.enum_.is_none() && prop.pattern.is_none() {
                    return Err(bad("pass_typed property schema is empty"));
                }
                if prop.const_.as_ref().is_some_and(|v| !typed_scalar(v)) {
                    return Err(bad("pass_typed const"));
                }
                if let Some(e) = &prop.enum_ {
                    if e.is_empty() || e.len() > 16 || !e.iter().all(typed_scalar) {
                        return Err(bad("pass_typed enum"));
                    }
                }
                if prop.pattern.as_deref().is_some_and(|p| !valid_typed_pattern(p)) {
                    return Err(bad("pass_typed pattern"));
                }
            }
            if b.properties.as_ref().is_some_and(|p| p.len() > 16) {
                return Err(bad("pass_typed properties"));
            }
        }
    }
    Ok(())
}

/// What the JSON schema checks beyond the serde shape.
pub fn validate_schema(m: &Manifest, signatures: &[SignatureDoc]) -> Result<(), ManifestError> {
    if !naming::valid_id(&m.id) {
        return Err(schema("id"));
    }
    if !naming::valid_semver(&m.version) {
        return Err(schema("version"));
    }
    major(m.contract.major, "contract")?;
    count(m.contract.minor, "contract minor")?;
    match (m.origin.kind, &m.origin.publisher) {
        (OriginKind::InTree, None) => {}
        (OriginKind::ThirdParty, Some(p)) => text(p, "publisher")?,
        _ => return Err(schema("origin")),
    }
    text(&m.entrypoint, "entrypoint")?;
    if let Some(d) = &m.artifact_sha256 {
        if d.len() != 64 || !d.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(schema("artifact_sha256"));
        }
    }
    if m.origin.kind == OriginKind::ThirdParty && m.artifact_sha256.is_none() {
        return Err(schema("third-party capability needs artifact_sha256"));
    }
    match &m.worker_group {
        Some(g) if m.implementation != Implementation::PythonProcess => {
            let _ = g;
            return Err(schema("worker_group is only for python-process"));
        }
        Some(g) if !naming::valid_id(g) => return Err(schema("worker_group")),
        _ => {}
    }
    max_items(&m.provides, 128, "provides")?;
    max_items(&m.requires, 128, "requires")?;
    max_items(&m.routes, 1024, "routes")?;
    max_items(&m.events.publish, 256, "published topics")?;
    max_items(&m.events.subscribe, 256, "subscribed topics")?;
    max_items(&m.resources, 128, "resources")?;
    for p in &m.provides {
        if !naming::valid_contract_name(&p.contract) {
            return Err(schema("provided contract name"));
        }
        major(p.major, "provided")?;
        count(p.minor, "provided minor")?;
    }
    for r in &m.requires {
        if !naming::valid_contract_name(&r.contract) {
            return Err(schema("required contract name"));
        }
        major(r.major, "required")?;
        count(r.min_minor, "required min_minor")?;
        if let Some(methods) = &r.methods {
            let unique: BTreeSet<_> = methods.iter().collect();
            if methods.is_empty()
                || methods.len() > 256
                || unique.len() != methods.len()
                || !methods.iter().all(|m| naming::valid_method(m))
            {
                return Err(schema("requires methods"));
            }
        }
    }
    for t in &m.events.publish {
        if !naming::valid_topic_name(&t.topic) {
            return Err(schema("published topic name"));
        }
        major(t.major, "topic")?;
    }
    for t in &m.events.subscribe {
        if !naming::valid_subscription(&t.topic) {
            return Err(schema("subscribed topic"));
        }
        major(t.major, "topic")?;
    }
    if let Some(objects) = &m.objects {
        if objects.is_empty() || objects.len() > 32 {
            return Err(schema("objects must declare 1 to 32 object types"));
        }
        for o in objects {
            if !naming::valid_id(&o.type_) {
                return Err(schema("object type"));
            }
            if o.actions.is_empty() || o.actions.len() > 16 {
                return Err(schema("object type actions must hold 1 to 16 entries"));
            }
            let unique: BTreeSet<_> = o.actions.iter().collect();
            if unique.len() != o.actions.len() {
                return Err(schema("object type actions must be unique"));
            }
            if !o.actions.iter().all(|a| valid_object_action(a)) {
                return Err(schema("object type action name"));
            }
            if !o.actions.iter().any(|a| a == "read") {
                return Err(schema("object type needs the read action"));
            }
            if let Some(d) = &o.description {
                text(d, "object type description")?;
            }
        }
    }
    for r in &m.routes {
        if !naming::valid_id(&r.id) {
            return Err(schema("route id"));
        }
        if !naming::valid_path_template(&r.path) {
            return Err(schema(format!("route path {}", r.path)));
        }
        if r.is_unauthenticated() == r.scope.is_some() {
            return Err(schema(format!(
                "route {}: scope is required unless auth is none, and absent then",
                r.id
            )));
        }
        if r.methods.is_empty() {
            return Err(schema("route methods"));
        }
        let unique: BTreeSet<_> = r.methods.iter().collect();
        if unique.len() != r.methods.len() {
            return Err(schema("route methods must be unique"));
        }
        if r.timeout_ms.is_some_and(|t| !(1..=300_000).contains(&t)) {
            return Err(schema("route timeout_ms"));
        }
        if r.max_body_bytes.is_some_and(|b| b > 1 << 30) {
            return Err(schema("route max_body_bytes"));
        }
        if let Some(p) = &r.principals {
            let unique: BTreeSet<_> = p.iter().collect();
            if p.is_empty() || unique.len() != p.len() {
                return Err(schema(format!("route {}: principals", r.id)));
            }
            if r.is_unauthenticated() {
                return Err(schema(format!("route {}: principals with auth none", r.id)));
            }
        }
        if let Some(b) = r.max_message_bytes {
            if !(1..=crate::wire::MAX_MESSAGE_BYTES).contains(&b) {
                return Err(schema(format!("route {}: max_message_bytes", r.id)));
            }
            if r.kind != RouteKind::Websocket {
                return Err(schema(format!("route {}: max_message_bytes is for websocket routes", r.id)));
            }
        }
        if let Some(c) = &r.credential {
            credential_schema(r, c)?;
        }
        if let Some(f) = &r.forward {
            forward_schema(r, f)?;
        }
        if r.browser_session.is_some()
            && (r.auth != Some(Auth::None) || r.kind != RouteKind::Http || r.methods.iter().any(|m| !m.is_safe()))
        {
            return Err(schema(format!(
                "route {}: browser_session needs auth none, kind http and only GET, HEAD and OPTIONS",
                r.id
            )));
        }
    }
    if let Some(claims) = &m.host_routes {
        max_items(claims, 64, "host routes")?;
        for c in claims {
            if !naming::valid_id(&c.id) || !naming::valid_id(&c.listener) {
                return Err(schema("host route id"));
            }
            if !naming::valid_host_pattern(&c.host) {
                return Err(schema(format!("host route {} host {}", c.id, c.host)));
            }
        }
    }
    for l in &m.resources {
        if !naming::valid_id(&l.id) {
            return Err(schema("resource id"));
        }
        text(&l.name, "resource name")?;
        if (l.use_ == LeaseUse::Shared) != l.share_within.is_some() {
            return Err(schema("share_within is required exactly for shared leases"));
        }
        if l.kind.is_host_provider() && l.egress.is_some() {
            return Err(schema("host-provider leases carry no egress"));
        }
        if (l.kind == LeaseKind::Network) != l.egress.is_some() {
            return Err(schema("egress is required exactly on network leases"));
        }
        if l.kind == LeaseKind::Network && l.access != LeaseAccess::ReadWrite {
            return Err(schema("network leases are read-write"));
        }
        if let Some(e) = &l.egress {
            if !valid_egress_shape(e) {
                return Err(schema("egress must be {protocol, host, port}, {protocol, cidr, ports} or {profile}"));
            }
        }
    }
    text(&m.dispatch.template.id, "dispatch template id")?;
    text(&m.dispatch.template.revision, "dispatch template revision")?;
    if let Some(l) = &m.lifecycle {
        if l.health_timeout_ms.is_some_and(|t| !(1..=60_000).contains(&t)) {
            return Err(schema("health_timeout_ms"));
        }
        if l.drain_timeout_ms.is_some_and(|t| t > 600_000) {
            return Err(schema("drain_timeout_ms"));
        }
        if l.ping_interval_ms.is_some_and(|t| !(1_000..=600_000).contains(&t)) {
            return Err(schema("ping_interval_ms"));
        }
        if l.ping_timeout_ms.is_some_and(|t| !(100..=60_000).contains(&t)) {
            return Err(schema("ping_timeout_ms"));
        }
    }
    if signatures.is_empty() || signatures.len() > 8 {
        return Err(schema("signatures must hold 1 to 8 entries"));
    }
    for s in signatures {
        if !naming::valid_algorithm_id(&s.algorithm) {
            return Err(schema("signature algorithm"));
        }
        if !naming::valid_key_id(&s.key_id) {
            return Err(schema("signature key_id"));
        }
        let hex = s.signature.as_bytes();
        if hex.len() < 2
            || !hex.len().is_multiple_of(2)
            || !hex
                .iter()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
        {
            return Err(schema("signature must be lowercase hexadecimal"));
        }
    }
    Ok(())
}

/// Single-manifest rules beyond the schema: unique IDs, no duplicate
/// contracts or topics, no self-requirement, GET-only WebSocket routes and
/// unambiguous routes (as decided by the route matcher).
pub fn validate_rules(m: &Manifest, matcher: &dyn RouteMatcher) -> Result<(), ManifestError> {
    fn unique<T: Ord>(items: impl Iterator<Item = T>) -> bool {
        let mut seen = BTreeSet::new();
        items.into_iter().all(|i| seen.insert(i))
    }
    if !unique(m.routes.iter().map(|r| &r.id)) {
        return Err(rule(format!("{}: duplicate route id", m.id)));
    }
    if !unique(m.resources.iter().map(|r| &r.id)) {
        return Err(rule(format!("{}: duplicate resource id", m.id)));
    }
    if !unique(m.provides.iter().map(|p| (&p.contract, p.major))) {
        return Err(rule(format!("{}: duplicate provided contract", m.id)));
    }
    if !unique(m.requires.iter().map(|r| (&r.contract, r.major))) {
        return Err(rule(format!("{}: duplicate required contract", m.id)));
    }
    if !unique(m.events.publish.iter()) {
        return Err(rule(format!("{}: duplicate published topic", m.id)));
    }
    if !unique(m.events.subscribe.iter()) {
        return Err(rule(format!("{}: duplicate subscribed topic", m.id)));
    }
    for r in &m.requires {
        if m.provides_contract(&r.contract, r.major) {
            return Err(rule(format!("{}: requires a contract it provides", m.id)));
        }
    }
    for (i, route) in m.routes.iter().enumerate() {
        if route.kind == RouteKind::Websocket && route.methods != [Method::Get] {
            return Err(rule(format!(
                "{}: websocket route {} must be GET only",
                m.id, route.id
            )));
        }
        let names: Vec<&str> = crate::routes::template(&route.path)
            .into_iter()
            .filter_map(|s| match s {
                crate::routes::Segment::Param(n) | crate::routes::Segment::Tail(n) => Some(n),
                crate::routes::Segment::Static(_) => None,
            })
            .collect();
        if !unique(names.iter()) {
            return Err(rule(format!(
                "{}: route {} repeats a parameter name",
                m.id, route.id
            )));
        }
        for other in &m.routes[i + 1..] {
            if matcher.conflict(route.shape(), other.shape()) {
                return Err(rule(format!(
                    "{}: routes {} and {} conflict",
                    m.id, route.id, other.id
                )));
            }
        }
    }
    if m.contract.minor < 1 {
        let used = abi_manifest_features(m);
        if !used.is_empty() {
            return Err(rule(format!(
                "{}: uses ABI 1.1 ({}) but declares contract {}",
                m.id,
                used.join("; "),
                m.contract
            )));
        }
    }
    for (minor, used) in [
        (2, abi12_manifest_features(m)),
        (3, abi13_manifest_features(m)),
        (4, abi14_manifest_features(m)),
        (5, abi15_manifest_features(m)),
    ] {
        if m.contract.minor < minor && !used.is_empty() {
            return Err(rule(format!(
                "{}: uses ABI 1.{minor} ({}) but declares contract {}",
                m.id,
                used.join("; "),
                m.contract
            )));
        }
    }
    if let Some(objects) = &m.objects {
        let mut seen = BTreeSet::new();
        for o in objects {
            if !seen.insert(o.type_.as_str()) {
                return Err(rule(format!("{}: objects type {} is declared twice", m.id, o.type_)));
            }
        }
    }
    for r in &m.routes {
        if r.browser_session.is_some() {
            check_optional_session(&m.id, r)?;
        }
        if r.credential.is_some() {
            check_credential_route(&m.id, r)?;
        }
        if r.forward.is_some() {
            check_forward_policy(&m.id, r)?;
        }
    }
    for l in &m.resources {
        if let Some(e) = l.egress.as_ref().filter(|e| e.is_range()) {
            check_egress_range(&format!("{}: lease {}", m.id, l.id), e)?;
        }
    }
    if m.ping_timeout_ms() >= m.ping_interval_ms() {
        return Err(rule(format!("{}: ping_timeout_ms must be less than ping_interval_ms", m.id)));
    }
    let claims = m.host_routes();
    if !unique(claims.iter().map(|c| &c.id)) || !unique(claims.iter().map(|c| &c.host)) {
        return Err(rule(format!("{}: duplicate host route id or host", m.id)));
    }
    for c in claims {
        if !m.resources.iter().any(|r| r.kind == LeaseKind::Port && r.id == c.listener) {
            return Err(rule(format!(
                "{}: host route {} listener {} is not a port lease",
                m.id, c.id, c.listener
            )));
        }
    }
    Ok(())
}

/// The ABI 1.1 fields a manifest uses. A 1.0 manifest may use none.
pub fn abi_manifest_features(m: &Manifest) -> Vec<String> {
    let mut used = Vec::new();
    for r in &m.routes {
        if r.principals.is_some() {
            used.push(format!("route {} principals", r.id));
        }
        if r.client_cert.is_some() {
            used.push(format!("route {} client_cert", r.id));
        }
        if r.max_message_bytes.is_some() {
            used.push(format!("route {} max_message_bytes", r.id));
        }
        if r.path.ends_with('/') {
            used.push(format!("route {} trailing-slash template", r.id));
        }
    }
    for (i, a) in m.routes.iter().enumerate() {
        for b in &m.routes[i + 1..] {
            if a.kind != b.kind
                && crate::routes::same_shape(&a.path, &b.path)
                && a.methods.iter().any(|x| b.methods.contains(x))
            {
                used.push(format!("routes {} and {} share a template as http and websocket", a.id, b.id));
            }
        }
    }
    for l in &m.resources {
        if l.kind.is_host_provider() {
            used.push(format!("{} lease {}", l.kind.as_str(), l.id));
        }
        if l.overlap.is_some() {
            used.push(format!("lease {} overlap", l.id));
        }
    }
    if m.host_routes.as_ref().is_some_and(|h| !h.is_empty()) {
        used.push("host_routes".into());
    }
    if let Some(l) = &m.lifecycle {
        if l.ping_interval_ms.is_some() {
            used.push("lifecycle ping_interval_ms".into());
        }
        if l.ping_timeout_ms.is_some() {
            used.push("lifecycle ping_timeout_ms".into());
        }
    }
    used
}

/// The ABI 1.2 fields a manifest uses: route `credential` and `forward`,
/// egress ranges.
pub fn abi12_manifest_features(m: &Manifest) -> Vec<String> {
    let mut used = Vec::new();
    for r in &m.routes {
        if r.credential.is_some() {
            used.push(format!("route {} credential", r.id));
        }
        if r.forward.is_some() {
            used.push(format!("route {} forward", r.id));
        }
    }
    for l in &m.resources {
        if l.egress.as_ref().is_some_and(Egress::is_range) {
            used.push(format!("lease {} egress range", l.id));
        }
    }
    used
}

/// The ABI 1.3 fields a manifest uses: route `forward.pass_typed`.
pub fn abi13_manifest_features(m: &Manifest) -> Vec<String> {
    m.routes
        .iter()
        .filter(|r| r.forward.as_ref().is_some_and(|f| f.pass_typed.is_some()))
        .map(|r| format!("route {} forward pass_typed", r.id))
        .collect()
}

/// The ABI 1.4 fields a manifest uses: route `browser_session`.
pub fn abi14_manifest_features(m: &Manifest) -> Vec<String> {
    m.routes.iter().filter(|r| r.browser_session.is_some()).map(|r| format!("route {} browser_session", r.id)).collect()
}

/// The ABI 1.5 fields a manifest uses: route `forward.content_types` and
/// `objects`.
pub fn abi15_manifest_features(m: &Manifest) -> Vec<String> {
    let mut used = Vec::new();
    for r in &m.routes {
        if r.forward.as_ref().is_some_and(|f| f.content_types.is_some()) {
            used.push(format!("route {} forward content_types", r.id));
        }
    }
    if m.objects.is_some() {
        used.push("objects".into());
    }
    used
}

/// Route `browser_session` (ABI 1.4): only on `auth: none` `http` routes
/// whose methods are all safe, since a browser sends the cookie cross-site.
pub fn check_optional_session(capability: &str, r: &Route) -> Result<(), ManifestError> {
    let at = format!("{capability}: route {} browser_session", r.id);
    if r.auth != Some(Auth::None) {
        return Err(rule(format!("{at} needs auth none; an authenticated route uses local policy browser_session")));
    }
    if r.kind != RouteKind::Http {
        return Err(rule(format!("{at} is for http routes")));
    }
    if r.methods.iter().any(|m| !m.is_safe()) {
        return Err(rule(format!("{at} allows only GET, HEAD and OPTIONS")));
    }
    Ok(())
}

/// Header names that are never a credential source.
pub const CREDENTIAL_SOURCE_FORBIDDEN: [&str; 13] = [
    "cookie",
    "proxy-authorization",
    "x-ozma-client-cert",
    "host",
    "content-length",
    "content-type",
    "connection",
    "keep-alive",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// Route `credential` (ABI 1.2): never a credential the edge consumes
/// itself; sources unique, header names lowercase.
pub fn check_credential_route(capability: &str, r: &Route) -> Result<(), ManifestError> {
    let Some(c) = &r.credential else { return Ok(()) };
    let kind = c.kind.as_bytes();
    if kind.is_empty()
        || kind.len() > 64
        || !(kind[0].is_ascii_lowercase() || kind[0].is_ascii_digit())
        || !kind.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
    {
        return Err(rule(format!("{capability}: route {} credential kind", r.id)));
    }
    if c.sources.is_empty() || c.sources.len() > 4 {
        return Err(rule(format!(
            "{capability}: route {} credential sources must hold 1 to 4 entries",
            r.id
        )));
    }
    let mut seen = BTreeSet::new();
    for src in &c.sources {
        let name = src.name.as_str();
        let at = format!("{capability}: route {} credential source {} {name}", r.id, src.in_.as_str());
        let n = src.name.as_bytes();
        if n.is_empty() || n.len() > 64 || !n.iter().all(|b| b.is_ascii_alphanumeric() || b"._~-".contains(b)) {
            return Err(rule(format!("{capability}: route {} credential source name", r.id)));
        }
        if src.in_ == CredentialIn::Query && src.scheme.is_some() {
            return Err(rule(format!("{at}: scheme is for header sources")));
        }
        if !seen.insert((src.in_, name)) {
            return Err(rule(format!("{at} is repeated")));
        }
        match src.in_ {
            CredentialIn::Header => {
                if name != name.to_ascii_lowercase() {
                    return Err(rule(format!("{at} must be lowercase")));
                }
                if CREDENTIAL_SOURCE_FORBIDDEN.contains(&name) || name.starts_with("ozma-") {
                    return Err(rule(format!("{at} is not a credential source")));
                }
                if name == "authorization" && !r.is_unauthenticated() {
                    return Err(rule(format!(
                        "{at}: the edge authenticates the principal with authorization; only an auth none route may take it as a credential"
                    )));
                }
            }
            CredentialIn::Query => {
                if name == "token" && r.kind == RouteKind::Websocket && !r.is_unauthenticated() {
                    return Err(rule(format!("{at}: the edge authenticates the upgrade with ?token=")));
                }
            }
        }
    }
    Ok(())
}

/// Node response headers `forward` may keep by default.
pub const FORWARD_HEADERS_DEFAULT: [&str; 7] =
    ["content-type", "cache-control", "etag", "last-modified", "content-range", "accept-ranges", "content-disposition"];

/// Header names `forward.headers` may never keep or add.
pub fn forward_header_forbidden(name: &str) -> bool {
    const FORBIDDEN: [&str; 14] = [
        "set-cookie",
        "www-authenticate",
        "proxy-authenticate",
        "content-length",
        "authorization",
        "cookie",
        "proxy-authorization",
        "connection",
        "keep-alive",
        "proxy-connection",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
    ];
    FORBIDDEN.contains(&name) || name.starts_with("ozma-") || name.starts_with("access-control-")
}

/// JSON Schema's type test for one of the subset's types: `integer` is any
/// number with a zero fractional part (`1.0` included).
pub fn json_type_is(v: &Value, t: JsonType) -> bool {
    match (t, v) {
        (JsonType::String, Value::String(_))
        | (JsonType::Boolean, Value::Bool(_))
        | (JsonType::Null, Value::Null)
        | (JsonType::Object, Value::Object(_))
        | (JsonType::Array, Value::Array(_))
        | (JsonType::Number, Value::Number(_)) => true,
        (JsonType::Integer, Value::Number(n)) => crate::canonical::number_is_integral(n),
        _ => false,
    }
}

/// Route `forward` (ABI 1.2): http routes only; `keep` and `add` never
/// name a credential, cookie, challenge, hop-by-hop, `ozma-` or CORS
/// header. `pass_typed` (ABI 1.3) only with `errors: map`, never 401 or
/// 403, ranges ascending, `pattern` only on a string property.
pub fn check_forward_policy(capability: &str, r: &Route) -> Result<(), ManifestError> {
    let Some(f) = &r.forward else { return Ok(()) };
    let at = format!("{capability}: route {} forward", r.id);
    if r.kind != RouteKind::Http {
        return Err(rule(format!("{at} is for http routes")));
    }
    if let Some(h) = &f.headers {
        let names = h.keep.iter().flatten().map(String::as_str).chain(h.add.iter().flat_map(|a| a.keys().map(String::as_str)));
        for name in names {
            if forward_header_forbidden(name) {
                return Err(rule(format!("{at} header {name} is not allowed")));
            }
        }
    }
    if let Some(types) = &f.content_types {
        if types.is_empty() || types.len() > 16 {
            return Err(rule(format!("{at} content_types must hold 1 to 16 distinct media types")));
        }
        let unique: BTreeSet<_> = types.iter().collect();
        if unique.len() != types.len() {
            return Err(rule(format!("{at} content_types must hold 1 to 16 distinct media types")));
        }
        for media_type in types {
            if !valid_media_type(media_type) {
                return Err(rule(format!(
                    "{at} content_types {media_type:?} is not a lowercase type/subtype without parameters"
                )));
            }
        }
        for name in ["content-type", "x-content-type-options"] {
            if f.headers.as_ref().and_then(|h| h.add.as_ref()).is_some_and(|a| a.contains_key(name)) {
                return Err(rule(format!("{at} content_types sets {name}; headers.add may not")));
            }
        }
    }
    let Some(pt) = &f.pass_typed else { return Ok(()) };
    if f.errors.unwrap_or_default() != ForwardErrors::Map {
        return Err(rule(format!("{at} pass_typed needs errors map; relay passes every node error")));
    }
    for (i, m) in pt.iter().enumerate() {
        for st in &m.status {
            match *st {
                StatusSpec::One(v) if v == 401 || v == 403 => {
                    return Err(rule(format!("{at} pass_typed {i} lists {v}: a node 401 or 403 is never passed")))
                }
                StatusSpec::Range(x) if x.from > x.to => {
                    return Err(rule(format!("{at} pass_typed {i} range {}-{} is empty", x.from, x.to)))
                }
                _ => {}
            }
        }
        for (name, prop) in m.body.properties.iter().flatten() {
            if prop.pattern.is_some() && prop.type_ != Some(JsonType::String) {
                return Err(rule(format!("{at} pass_typed {i} property {name}: pattern needs type string")));
            }
            if let Some(t) = prop.type_ {
                for v in prop.const_.iter().chain(prop.enum_.iter().flatten()) {
                    if !json_type_is(v, t) {
                        return Err(rule(format!("{at} pass_typed {i} property {name}: {v} is not of type {}", t.as_str())));
                    }
                }
            }
        }
    }
    Ok(())
}
