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

/// `{protocol, host, port}` or `{profile}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Egress {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<EgressProtocol>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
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
            let destination = match (e.protocol, &e.host, e.port, &e.profile) {
                (Some(_), Some(host), Some(port), None) => {
                    naming::valid_egress_host(host) && (1..=65535).contains(&port)
                }
                (None, None, None, Some(profile)) => naming::valid_id(profile),
                _ => false,
            };
            if !destination {
                return Err(schema("egress must be {protocol, host, port} or {profile}"));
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
