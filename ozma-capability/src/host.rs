// SPDX-License-Identifier: AGPL-3.0-only
//! The capability host: admission, generations, lifecycle, hot update with
//! rollback, generation fencing, launch handles, routing of `http`, `rpc`
//! and `event` with scope, `requires` and `on_behalf_of` checks, receipts
//! for requests from capabilities, and the event bus.
//!
//! The host never calls a capability directly: every exchange goes through
//! a [`Conn`] (one generation's connection), whether the capability runs
//! in-process ([`Host::attach_in_process`]) or as a process over the Unix
//! socket ([`Host::serve_unix`]).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, oneshot, watch, Notify};
use tokio::time::Instant;
use tracing::{debug, info, warn};

use crate::capability::{Capability, WsMessage};
use crate::client::CapabilityRuntime;
use crate::context::{
    AuthMethod, Caller, ClientCert, CoreLiteral, Delegated, EventContext, HttpContext, Principal, Publisher,
    RpcContext, SessionId,
};
use crate::fault::{Fault, FaultError};
use crate::manifest::{Abi, Manifest, ManifestDocument, ManifestError, Method, Route, RouteKind, TopicRef};
use crate::protocol::{
    check_on_behalf_of, Binding, CoreConnection, HelloGate, InflightAuthority, ReceiveError, Received,
};
use crate::streams::StreamKind;
use crate::wire::{Assembled, ChunkKind, CoreReceipts, LeaseGrant, MessageAssembler};
use crate::receipts::{Begin, ReceiptScope, Receipts};
use crate::routes::{resolve, Resolution, RouteShape};
use crate::scopes::Scope;
use crate::session::{
    ack_value, lock, now_ms, secret_token, Ack, Chunk, ChunkStream, IdGen, Outstanding, StreamOut,
    StreamPort, Waiter, Writer,
};
use crate::set::{check_update, verify_set, CoreDescriptor, RoutePolicy, SetRules};
use crate::signing::ManifestVerifier;
use crate::streams::{CLOSE_ABORTED, CLOSE_TOO_BIG};
use crate::transport::Endpoint;
use crate::wire::{
    drain_frame_timeout_ms, EventPayload, HttpPayload, HttpResult, LifecyclePayload, Operation,
    Phase, Request, RequestEnvelope, RpcPayload, Sent, WireResult, EVENT_TIMEOUT_MS,
    INLINE_BODY_BYTES, MAX_TIMEOUT_MS,
};
use crate::Rules;

/// WebSocket close code when the principal's session or credential is revoked.
pub const CLOSE_POLICY: u16 = 1008;

/// Credential headers the core removes before forwarding, on every route
/// (a client-supplied `x-ozma-client-cert` included, so legacy code that
/// read it cannot be fooled).
pub const STRIPPED_HEADERS: [&str; 4] = ["authorization", "cookie", "proxy-authorization", "x-ozma-client-cert"];

/// Hop-by-hop headers, removed from requests and responses; body framing
/// is the wire's.
pub const HOP_BY_HOP: [&str; 7] = ["connection", "keep-alive", "proxy-connection", "te", "trailer", "transfer-encoding", "upgrade"];

/// Headers the edge forwards from a client request: credential and
/// hop-by-hop headers and every name starting with `ozma-` are removed on
/// every route; names are lowercased.
pub fn edge_request_headers(headers: impl IntoIterator<Item = (String, String)>) -> Vec<(String, String)> {
    let headers: Vec<(String, String)> = headers.into_iter().map(|(n, v)| (n.to_ascii_lowercase(), v)).collect();
    // Revision 5: every header the `connection` header names is hop-by-hop too.
    let listed = crate::edge_rules::connection_listed(&headers);
    headers
        .into_iter()
        .filter(|(n, _)| {
            !STRIPPED_HEADERS.contains(&n.as_str())
                && !HOP_BY_HOP.contains(&n.as_str())
                && !listed.contains(n)
                && !n.starts_with("ozma-")
        })
        .collect()
}

/// The forwarded query: on a WebSocket route the edge authenticates the
/// upgrade by a `token` query parameter and removes every one; on an `http`
/// route `token` is an ordinary parameter.
pub fn edge_query(query: &str, kind: RouteKind) -> String {
    if kind != RouteKind::Websocket {
        return query.to_string();
    }
    query
        .split('&')
        .filter(|p| !p.is_empty() && p.split('=').next() != Some("token"))
        .collect::<Vec<_>>()
        .join("&")
}

/// Whether the edge forwards one `set-cookie`: a name the capability may
/// set, `Secure`, `HttpOnly`, `SameSite` `Lax` or `Strict`, and no `Domain`.
pub fn set_cookie_allowed(value: &str, names: &[String]) -> bool {
    let mut parts = value.split(';').map(str::trim);
    let name = parts.next().unwrap_or("").split('=').next().unwrap_or("").trim();
    let mut secure = false;
    let mut http_only = false;
    let mut same_site_ok = false;
    let mut domain = false;
    for part in parts {
        let (k, v) = part.split_once('=').map_or((part, ""), |(k, v)| (k.trim(), v.trim()));
        match k.to_ascii_lowercase().as_str() {
            "secure" => secure = true,
            "httponly" => http_only = true,
            "samesite" => same_site_ok = v.eq_ignore_ascii_case("lax") || v.eq_ignore_ascii_case("strict"),
            "domain" => domain = true,
            _ => {}
        }
    }
    names.iter().any(|n| n == name) && secure && http_only && same_site_ok && !domain
}

/// Headers the edge forwards from a capability's `http` result: hop-by-hop
/// headers, `ozma-*` (instructions to the edge) and `content-length` (the
/// edge's own) are removed; `set-cookie` only on routes local policy lists
/// under `set_cookie` for the capability, for the names in
/// `set_cookie_names`.
pub fn edge_response_headers(
    capability: &str,
    route_id: &str,
    headers: Vec<(String, String)>,
    policy: &RoutePolicy,
) -> Vec<(String, String)> {
    edge_response_headers_at(capability, route_id, headers, policy, false, unix_now())
}

/// Seconds since the Unix epoch (cookie expiry).
pub fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// [`edge_response_headers`] for a request received over plain http or
/// TLS (revision 5): headers the `connection` header names are removed
/// too; a `set_cookie_insecure` route may set cookies without `Secure`
/// over plain http, and a deletion passes whatever its flags. Media
/// cookies require a request binding and are always dropped here.
pub fn edge_response_headers_at(
    capability: &str,
    route_id: &str,
    headers: Vec<(String, String)>,
    policy: &RoutePolicy,
    plain_http: bool,
    now_s: i64,
) -> Vec<(String, String)> {
    filter_response_headers(capability, route_id, None, headers, policy, plain_http, now_s)
}

/// Filter with the original request method and raw path (without query).
#[allow(clippy::too_many_arguments)]
pub fn edge_response_headers_for_request_at(
    capability: &str,
    route_id: &str,
    method: Method,
    path: &str,
    headers: Vec<(String, String)>,
    policy: &RoutePolicy,
    plain_http: bool,
    now_s: i64,
) -> Vec<(String, String)> {
    let scope = crate::edge_rules::media_cookie_path(capability, route_id, method, path);
    filter_response_headers(capability, route_id, scope, headers, policy, plain_http, now_s)
}

fn filter_response_headers(
    capability: &str,
    route_id: &str,
    media_path: Option<&str>,
    headers: Vec<(String, String)>,
    policy: &RoutePolicy,
    plain_http: bool,
    now_s: i64,
) -> Vec<(String, String)> {
    let listed = policy.set_cookie.get(capability).is_some_and(|r| r.iter().any(|r| r == route_id));
    let insecure = policy.set_cookie_insecure.get(capability).is_some_and(|r| r.iter().any(|r| r == route_id));
    let names = policy.set_cookie_names.get(capability).map(Vec::as_slice).unwrap_or(&[]);
    let hop = crate::edge_rules::connection_listed(&headers);
    // Multiple fields could replace the same ticket in a client-dependent order.
    let single_media_cookie = capability == "media"
        && headers.iter().filter(|(n, _)| n.eq_ignore_ascii_case("set-cookie")).count() == 1;
    headers
        .into_iter()
        .filter(|(n, v)| {
            let n = n.to_ascii_lowercase();
            if HOP_BY_HOP.contains(&n.as_str()) || hop.contains(&n) || n.starts_with("ozma-") || n == "content-length" {
                return false;
            }
            if n == "set-cookie" {
                let ok = listed && if capability == "media" {
                    single_media_cookie && media_path.is_some_and(|path| {
                        crate::edge_rules::media_cookie_allowed(v, names, path, plain_http && insecure)
                    })
                } else {
                    crate::edge_rules::set_cookie_allowed_at(v, names, plain_http, insecure, now_s)
                };
                if !ok {
                    debug!(capability, route = route_id, "set-cookie dropped at the edge");
                }
                return ok;
            }
            true
        })
        .collect()
}

/// The CSRF check on a `browser_session` route: `None` to go on, or 403. A
/// write method (not GET, HEAD, OPTIONS) needs an `Origin` equal to the
/// controller's origin, or without `Origin` a `Referer` under it.
pub fn browser_session_origin(method: Method, headers: &[(String, String)], origin: &str) -> Option<u16> {
    if method.is_safe() {
        return None;
    }
    let get = |name: &str| headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str());
    if let Some(o) = get("origin") {
        return (o != origin).then_some(403);
    }
    let referer = get("referer").unwrap_or("");
    let ok = referer == origin || referer.strip_prefix(origin).is_some_and(|r| r.starts_with('/'));
    (!ok).then_some(403)
}

/// What the core does with a connection whose `hello` it refused. Revision
/// 5: the connection stays open and unbound for another hello, up to four
/// refused hellos ([`HelloRefusal::Retry`], the default); `Close` is the
/// revision 4 behaviour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelloRefusal {
    Close,
    Retry { attempts: u32 },
}

/// The liveness probe (ABI 1.1 `ping`, `health` on 1.0): enabled by
/// default, every `ping_interval_ms` of the manifest with `ping_timeout_ms`;
/// the overrides replace both for every capability (tests).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LivenessConfig {
    pub enabled: bool,
    pub interval: Option<Duration>,
    pub timeout: Option<Duration>,
}

impl Default for LivenessConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval: None,
            timeout: None,
        }
    }
}

/// A generation whose leases are granted, as a [`LeaseProvider`] sees it.
#[derive(Debug, Clone)]
pub struct LeaseHolder<'a> {
    pub capability: &'a str,
    pub generation: u64,
    pub manifest: &'a Manifest,
    /// The contract minor the generation's connection negotiated: on 1.1
    /// the records travel in `register`; on 1.0 delivery is core-local.
    pub minor: u32,
}

/// Grants, releases and fences the leases of capability generations
/// (A4.4 Resources). The host calls [`LeaseProvider::grant`] right before
/// `register` (in a hand-off, after the previous generation released), and
/// delivers the records in `register` on a 1.1 connection; on a 1.0
/// connection delivery is core-local. Exclusive leases carry an epoch.
pub trait LeaseProvider: Send + Sync + 'static {
    /// Every lease of the manifest, granted to the generation: one record
    /// per lease request, none missing and none added. `overlap` says
    /// whether another generation of the capability may still hold the
    /// leases that allow overlap (a hot update without hand-off).
    fn grant(&self, holder: &LeaseHolder<'_>, overlap: bool) -> Result<Vec<LeaseGrant>, FaultError>;
    /// A generation readmitted after a core restart keeps its leases as
    /// granted (not delivered again). The default does nothing.
    fn restore(&self, _holder: &LeaseHolder<'_>) -> Result<(), FaultError> {
        Ok(())
    }
    /// Providers recovering persisted ownership may require readmission to
    /// fail before an existing active generation is retired for hand-off.
    fn requires_vacant_handoff_on_readmit(&self) -> bool {
        false
    }
    /// Last ownership check after health, including same-host reconnects.
    fn before_serve(&self, _holder: &LeaseHolder<'_>) -> Result<(), FaultError> {
        Ok(())
    }
    /// Fallible retirement for providers with durable ownership records.
    fn finish(&self, capability: &str, generation: u64, answered: bool) -> Result<(), FaultError> {
        if answered {
            self.release(capability, generation);
        } else {
            self.fence(capability, generation);
        }
        Ok(())
    }
    /// The generation unregistered: release what it holds.
    fn release(&self, capability: &str, generation: u64);
    /// The generation is hung or gone: revoke without its cooperation.
    fn fence(&self, capability: &str, generation: u64) {
        self.release(capability, generation)
    }
}

/// Maps a manifest lease to a host resource and the record field the
/// worker receives, for [`TableLeases`].
pub type LeaseResolver = dyn Fn(&Manifest, &crate::manifest::Lease) -> Result<(crate::leases::ResourceKey, LeaseGrant), FaultError> + Send + Sync;

/// Trusted recovery backend: load the complete persisted (manifest resource
/// ID, table grant) set for this generation. Verify its provenance, freshness
/// and binding to the recorded workload before returning it. A fresh table
/// cannot detect a replay on its own. Shared grants carry the table epoch
/// at the time of the grant (possibly zero), not a wire epoch.
pub type LeaseRestoreSource = dyn Fn(&LeaseHolder<'_>) -> Result<Vec<(String, crate::leases::Grant)>, FaultError> + Send + Sync;

/// A [`LeaseProvider`] over the host [`crate::leases::LeaseTable`]: each
/// generation is a holder `<capability>/g<generation>`; exclusive leases
/// get the table's epoch. The resolver picks the resource and the record
/// field; [`TableLeases::placeholder`] gives development values (storage
/// under a root directory, settings by name, a loopback port, opaque
/// handles, the manifest's own egress destination).
pub struct TableLeases {
    pub table: crate::leases::LeaseTable,
    resolver: Box<LeaseResolver>,
    restore_source: Option<Box<LeaseRestoreSource>>,
}

impl TableLeases {
    pub fn new(table: crate::leases::LeaseTable, resolver: Box<LeaseResolver>) -> Self {
        Self { table, resolver, restore_source: None }
    }

    /// Opt into verified recovery on `hello.readmit`. Without this source,
    /// restore retains the legacy no-op behavior. The resolver determines
    /// resource identity only; its delivery fields never supply an epoch.
    pub fn with_restore_source(mut self, source: Box<LeaseRestoreSource>) -> Self {
        self.restore_source = Some(source);
        self
    }

    /// Development values; storage paths under `root`.
    pub fn placeholder(table: crate::leases::LeaseTable, root: std::path::PathBuf) -> Self {
        Self::new(
            table,
            Box::new(move |m, l| {
                use crate::manifest::LeaseKind;
                let key = crate::leases::ResourceKey::new(l.kind, format!("{}/{}", m.id, l.id));
                let mut g = LeaseGrant::new(l.id.clone(), l.kind);
                match l.kind {
                    LeaseKind::Storage | LeaseKind::Device => {
                        g.path = Some(root.join(&m.id).join(&l.id).display().to_string());
                    }
                    LeaseKind::Setting => g.name = Some(l.name.clone()),
                    LeaseKind::Port => g.address = Some("127.0.0.1:0".into()),
                    LeaseKind::Secret | LeaseKind::HostNetwork | LeaseKind::HostService => {
                        g.handle = Some(format!("lease-{}", crate::session::random_token(12)));
                    }
                    LeaseKind::Network => {
                        g.egress = Some(l.egress.as_ref().and_then(crate::wire::EgressDestination::from_egress).into_iter().collect());
                    }
                }
                Ok((key, g))
            }),
        )
    }

    fn holder(capability: &str, generation: u64) -> crate::leases::Holder {
        crate::leases::Holder::new(capability, format!("g{generation}"))
    }
}

impl LeaseProvider for TableLeases {
    fn grant(&self, h: &LeaseHolder<'_>, overlap: bool) -> Result<Vec<LeaseGrant>, FaultError> {
        use crate::manifest::{LeaseUse, Overlap};
        let holder = Self::holder(h.capability, h.generation);
        let mut out = Vec::new();
        for lease in &h.manifest.resources {
            let (key, mut record) = (self.resolver)(h.manifest, lease)?;
            let conflict = |e: crate::leases::LeaseError| FaultError::new(Fault::Conflict, e.to_string());
            let grant = match lease.use_ {
                LeaseUse::Shared => self.table.grant(&key, LeaseUse::Shared, &holder).map_err(conflict)?,
                LeaseUse::Exclusive if overlap && lease.overlap() == Overlap::Allow => {
                    self.table.grant_overlapping(&key, &holder).map_err(conflict)?
                }
                LeaseUse::Exclusive => self.table.grant(&key, LeaseUse::Exclusive, &holder).map_err(conflict)?,
            };
            record.epoch = (lease.use_ == LeaseUse::Exclusive).then_some(grant.epoch.max(1));
            out.push(record);
        }
        Ok(out)
    }

    fn requires_vacant_handoff_on_readmit(&self) -> bool {
        self.restore_source.is_some()
    }

    fn restore(&self, h: &LeaseHolder<'_>) -> Result<(), FaultError> {
        use crate::manifest::LeaseUse;
        use crate::wire::MAX_GENERATION;
        let Some(source) = &self.restore_source else { return Ok(()) };
        let invalid = || FaultError::new(Fault::Conflict, "invalid persisted lease set for readmission");
        if h.capability != h.manifest.id || !(1..=MAX_GENERATION).contains(&h.generation) {
            return Err(invalid());
        }
        let holder = Self::holder(h.capability, h.generation);
        let mut records = BTreeMap::new();
        for (id, grant) in source(h)? {
            if records.insert(id, grant).is_some() {
                return Err(invalid());
            }
        }
        let mut keys = std::collections::BTreeSet::new();
        let mut grants = Vec::new();
        for lease in &h.manifest.resources {
            let grant = records.remove(&lease.id).ok_or_else(invalid)?;
            let (key, _) = (self.resolver)(h.manifest, lease)?;
            if grant.holder != holder || grant.use_ != lease.use_ || grant.key != key
                || key.kind != lease.kind.into() || !keys.insert(key)
                || grant.epoch > MAX_GENERATION || (lease.use_ == LeaseUse::Exclusive && grant.epoch == 0)
            {
                return Err(invalid());
            }
            grants.push(grant);
        }
        if !records.is_empty() {
            return Err(invalid());
        }
        self.table.restore_verified(&grants)
    }

    fn release(&self, capability: &str, generation: u64) {
        self.table.release_all(&Self::holder(capability, generation));
    }
}

/// Host configuration.
#[derive(Clone)]
pub struct HostConfig {
    pub core: CoreDescriptor,
    pub route_policy: RoutePolicy,
    pub rules: Rules,
    pub receipt_ttl_ms: u64,
    pub stream_window: u32,
    /// Bounded queue per event subscriber; overflow drops the oldest.
    pub event_queue: usize,
    /// How long `activate` waits for a process capability to connect.
    pub connect_timeout: Duration,
    /// Peer UIDs allowed on the Unix socket. `None`: the core's own UID.
    pub allowed_uids: Option<Vec<u32>>,
    /// What happens after a refused `hello` (default: retry, up to 4).
    pub hello_refusal: HelloRefusal,
    pub liveness: LivenessConfig,
    /// Lease grants and their delivery in `register` (ABI 1.1).
    pub leases: Arc<dyn LeaseProvider>,
    /// After a core restart, how long a `hello` with a launch handle the
    /// host does not know yet is held for the workload backend to readmit
    /// it ([`Host::readmit`]) before it is refused; ends early at
    /// [`Host::end_readmission`]. Zero: refused at once.
    pub readmission_window: Duration,
    /// Whether this core still holds the receipts of requests that
    /// readmitted generations sent before its restart (it does not persist
    /// them: `lost`).
    pub core_receipts: CoreReceipts,
    /// Capabilities that still authenticate their own requests (the legacy
    /// capability under the transitional `legacy_passthrough`, removed at
    /// C1): their `set-cookie` response headers are forwarded unfiltered and
    /// the WebSocket `token` query parameter is left in place, since the old
    /// controller's login and event socket read them. Core-local, not a
    /// contract feature.
    pub legacy_passthrough: std::collections::BTreeSet<String>,
    /// The edge receives requests over plain http (no TLS listener), so a
    /// `set_cookie_insecure` route may set cookies without `Secure`
    /// (revision 5). Core-local.
    pub plain_http: bool,
    /// The core's browser-session store, for `browser_session: optional`
    /// routes (ABI 1.4). Without one such a request that carries the
    /// cookie gets `auth_failed`.
    pub session_store: Option<Arc<dyn crate::edge_rules::SessionStore>>,
    /// Fetches node paths for `ozma-node-forward` answers (ABI 1.2 edge
    /// forward). Without one every such answer is 502 `Node unreachable`.
    pub node_forwarder: Option<Arc<dyn NodeForwarder>>,
    /// What the core reports in network grants' `enforcement` (ABI 1.2):
    /// `cooperative` on a conventional host.
    pub egress_enforcement: crate::wire::Enforcement,
}

/// A node fetch for an edge forward (the core's `nodes.credential.open`
/// handle, revision 5): the edge streams the node's response to the
/// client, so node bytes never cross the capability socket.
#[derive(Debug, Clone)]
pub struct NodeForwardRequest {
    /// The capability that answered with the handle; a handle is valid
    /// only for its owner.
    pub capability: String,
    pub generation: u64,
    /// The `http` request the answer is for (`for_request`).
    pub request_id: String,
    pub handle: String,
    /// `ozma-node-path`.
    pub path: String,
    pub method: Method,
    /// Client headers the edge passes to the node (`range`, validators).
    pub headers: Vec<(String, String)>,
    pub timeout_ms: u64,
}

/// The node's answer to an edge forward.
pub enum NodeFetch {
    Unreachable,
    Response {
        status: u16,
        headers: Vec<(String, String)>,
        body: mpsc::Receiver<Result<Bytes, ()>>,
    },
}

/// Performs edge-forward node fetches (wired to the core's node handles).
#[async_trait]
pub trait NodeForwarder: Send + Sync + 'static {
    async fn fetch(&self, request: NodeForwardRequest) -> NodeFetch;
}

impl HostConfig {
    pub fn new(core: CoreDescriptor) -> Self {
        Self {
            core,
            route_policy: RoutePolicy::default(),
            rules: Rules::default(),
            receipt_ttl_ms: 600_000,
            stream_window: 8,
            event_queue: 256,
            connect_timeout: Duration::from_secs(10),
            allowed_uids: None,
            hello_refusal: HelloRefusal::Retry { attempts: crate::protocol::MAX_HELLO_ATTEMPTS },
            liveness: LivenessConfig::default(),
            leases: Arc::new(TableLeases::placeholder(
                crate::leases::LeaseTable::new(),
                std::env::temp_dir().join("ozma-capability-leases"),
            )),
            readmission_window: Duration::ZERO,
            core_receipts: CoreReceipts::Lost,
            legacy_passthrough: Default::default(),
            plain_http: false,
            session_store: None,
            node_forwarder: None,
            egress_enforcement: crate::wire::Enforcement::Cooperative,
        }
    }

    pub fn abi(&self) -> Abi {
        self.core.contract
    }
}

/// A call to a contract the core provides.
#[derive(Debug, Clone)]
pub struct CoreCall {
    pub caller: Caller,
    pub contract: String,
    pub major: u32,
    pub method: String,
    pub args: Map<String, Value>,
    pub delegated: Option<Delegated>,
    /// The time the caller still waits, capped by an `on_behalf_of`
    /// request's remaining deadline (A4.5).
    pub timeout_ms: u64,
}

/// How long a core method's streamed result may run past the call's
/// deadline (as late work of a provider's stream).
const CORE_STREAM_GRACE_MS: u64 = 30_000;

/// A core method's answer when the call may stream (ABI 1.1 streamed rpc).
pub enum CoreReply {
    Value(Value),
    /// `result` (with `streamed: true`) goes first, then `body` as data
    /// frames under the call's stream, ended by its `close`.
    Streamed { result: Value, body: ChunkStream },
}

/// The core's own contracts (`org.ozma.controller.core` and similar).
#[async_trait]
pub trait CoreService: Send + Sync + 'static {
    async fn call(&self, call: CoreCall) -> Result<Value, FaultError>;

    /// A call with a streamed request body (`streamed: true`) or one that
    /// accepts a streamed result (`response_stream: true`). By default no
    /// core method takes a body and every answer is inline.
    async fn call_streamed(&self, call: CoreCall, body: Option<ChunkStream>, _response_stream: bool) -> Result<CoreReply, FaultError> {
        if body.is_some() {
            return Err(FaultError::new(Fault::Unsupported, format!("{}.{} takes no streamed body", call.contract, call.method)));
        }
        self.call(call).await.map(CoreReply::Value)
    }
}

/// A core with no contract methods: every call is `unsupported`.
#[derive(Debug, Default)]
pub struct NoCoreService;

#[async_trait]
impl CoreService for NoCoreService {
    async fn call(&self, call: CoreCall) -> Result<Value, FaultError> {
        Err(FaultError::new(
            Fault::Unsupported,
            format!("{}.{} is not implemented", call.contract, call.method),
        ))
    }
}

/// Host errors.
#[derive(Debug, Clone, thiserror::Error)]
pub enum HostError {
    #[error(transparent)]
    Manifest(#[from] ManifestError),
    #[error(transparent)]
    Fault(#[from] FaultError),
    #[error("{capability} is in use by {dependents:?}")]
    InUse {
        capability: String,
        dependents: Vec<String>,
    },
}

impl HostError {
    pub fn fault(&self) -> Fault {
        match self {
            HostError::Manifest(_) => Fault::InvalidRequest,
            HostError::Fault(f) => f.fault,
            HostError::InUse { .. } => Fault::Conflict,
        }
    }
}

/// An admitted generation, ready to be started.
#[derive(Debug, Clone)]
pub struct Ticket {
    pub capability: String,
    pub generation: u64,
    /// Secret. Deliver via `OZMA_CAPABILITY_LAUNCH_HANDLE`, never argv.
    pub launch_handle: String,
    pub manifest: Arc<Manifest>,
}

/// A call from the core to a capability's provided contract
/// ([`Host::call_provided`]).
#[derive(Debug, Clone)]
pub struct ProvidedCall<'a> {
    pub capability: &'a str,
    pub generation: u64,
    pub contract: &'a str,
    pub major: u32,
    pub method: &'a str,
    pub args: Map<String, Value>,
    pub timeout_ms: u64,
}

/// One capability of [`Host::registry`].
#[derive(Debug, Clone)]
pub struct RegistryEntry {
    pub id: String,
    pub generation: u64,
    pub phase: GenerationPhase,
    pub manifest: Arc<Manifest>,
}

/// Host-side phase of a generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenerationPhase {
    Admitted,
    Registered,
    Serving,
    Draining,
    Unregistered,
}

struct Generation {
    manifest: Arc<Manifest>,
    phase: GenerationPhase,
    conn: Option<Arc<Conn>>,
    handle: String,
    connected: Option<oneshot::Sender<()>>,
    connected_rx: Option<oneshot::Receiver<()>>,
    /// Fenced by the workload backend: no connection may bind any more.
    fenced: bool,
    /// The core holds a registration record: the generation reached
    /// `register` (in this process, or as the workload backend recorded it
    /// before a restart). A reconnect must then say `readmit`.
    registered_record: bool,
    /// Admitted from the backend's record after a core restart.
    recorded: bool,
    /// The current connection was readmitted (`hello.readmit`).
    readmitted: bool,
}

#[derive(Default)]
struct CapabilityEntry {
    active: Option<u64>,
    generations: BTreeMap<u64, Generation>,
}

impl CapabilityEntry {
    /// The manifest that counts for set checks: the active generation's,
    /// or the newest staged one before anything serves.
    fn loaded(&self) -> Option<&Arc<Manifest>> {
        if let Some(g) = self.active.and_then(|a| self.generations.get(&a)) {
            return Some(&g.manifest);
        }
        self.generations
            .values()
            .rev()
            .find(|g| g.phase != GenerationPhase::Unregistered)
            .map(|g| &g.manifest)
    }

    fn active_conn(&self) -> Option<(u64, Arc<Conn>, Arc<Manifest>)> {
        let a = self.active?;
        let g = self.generations.get(&a)?;
        if g.phase != GenerationPhase::Serving {
            return None;
        }
        Some((a, g.conn.clone()?, g.manifest.clone()))
    }
}

#[derive(Default)]
struct State {
    next_generation: u64,
    capabilities: BTreeMap<String, CapabilityEntry>,
    handles: HashMap<String, Binding>,
    /// Holds on `register` per capability ([`Host::hold_registration`]).
    holds: HashMap<String, watch::Sender<u32>>,
    /// Unavailability of the last hand-off per capability, in ms.
    handoff_ms: HashMap<String, u64>,
}

/// The capability host. Cheap to clone.
#[derive(Clone)]
pub struct Host {
    inner: Arc<HostInner>,
}

struct HostInner {
    config: HostConfig,
    verifier: ManifestVerifier,
    core_service: Arc<dyn CoreService>,
    state: Mutex<State>,
    ids: IdGen,
    receipts: Mutex<Receipts>,
    bus: Bus,
    socket: Mutex<Option<std::path::PathBuf>>,
    /// Signalled when a launch handle is issued or the readmission window
    /// ends.
    handles_changed: Notify,
    readmission_open: AtomicBool,
    /// Signalled when a generation starts serving.
    serving_changed: Notify,
    /// Lifecycle state changes of generations ([`Host::state_changes`]).
    state_changes: tokio::sync::broadcast::Sender<StateChange>,
}

/// A generation's lifecycle state changed (core topic
/// `capability.state_changed`, `lifecycleState`): `registered` after
/// `register`, `healthy` after `health`, `serving`, `draining`,
/// `unregistered`, and `failed` when an activation fails (before its
/// rollback unregisters it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateChange {
    pub capability: String,
    pub generation: u64,
    pub state: &'static str,
}

/// Authenticated caller, as the edge's auth layer established it.
#[derive(Debug, Clone)]
pub struct Authenticated {
    pub principal: Principal,
    /// Granted scopes, unexpanded.
    pub scopes: Vec<Scope>,
    pub session: Option<SessionId>,
    /// How the edge authenticated the principal (sent on 1.1 connections).
    pub auth_method: Option<AuthMethod>,
}

/// Request body handed to [`Host::http`].
#[derive(Debug)]
pub enum CallBody {
    Empty,
    Bytes(Bytes),
    /// Streamed (larger than 32 KiB or of unknown length). An `Err` aborts it.
    Stream(mpsc::Receiver<Result<Bytes, ()>>),
}

/// One request from the edge.
#[derive(Debug)]
pub struct HttpCall {
    pub method: Method,
    /// Raw, percent-encoded path as received.
    pub path: String,
    pub query: String,
    /// Lowercase names.
    pub headers: Vec<(String, String)>,
    pub body: CallBody,
    pub content_length: Option<u64>,
    pub auth: Option<Authenticated>,
    /// A client-chosen request ID for retries (receipt replay); otherwise
    /// the core assigns a fresh one.
    pub request_id: Option<String>,
    /// A WebSocket upgrade request (decides between an `http` and a
    /// `websocket` route on one template).
    pub upgrade: bool,
    /// The TLS client certificate the edge verified, if any.
    pub client_cert: Option<ClientCert>,
}

/// A WebSocket accepted by a capability.
pub struct WsPipe {
    pub to_capability: mpsc::Sender<WsMessage>,
    pub from_capability: ChunkStream,
    pub headers: Vec<(String, String)>,
    /// The largest client message the capability takes (the route's
    /// `max_message_bytes` on a 1.1 connection, 32 KiB on 1.0); a larger
    /// one closes the socket with 1009.
    pub max_message_bytes: u64,
}

impl std::fmt::Debug for WsPipe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WsPipe")
    }
}

/// Response body from a capability.
#[derive(Debug)]
pub enum ReplyBody {
    Bytes(Bytes),
    /// Chunks until `close`; `close` 1011 or the stream ending without close
    /// means the response was aborted.
    Stream(ChunkStream),
}

/// What the edge does with a request.
#[derive(Debug)]
pub enum HttpOutcome {
    Response {
        status: u16,
        headers: Vec<(String, String)>,
        body: ReplyBody,
    },
    WebSocket(WsPipe),
    /// A core route; the edge serves it itself.
    Core { route: Option<String>, params: crate::routes::Params },
    NotFound,
    MethodNotAllowed,
    Unauthenticated,
    PayloadTooLarge,
    /// Bad body framing (repeated or malformed `content-length`, or one
    /// with `transfer-encoding`): 400 before dispatch.
    BadRequest,
    Fault(Fault),
    /// A fault with its ABI 1.3 code, which the edge adds to the error
    /// body as `"code"` under either error profile.
    Coded(Fault, String),
}

impl HttpOutcome {
    /// The fault of a [`HttpOutcome::Fault`] or [`HttpOutcome::Coded`].
    pub fn fault(&self) -> Option<Fault> {
        match self {
            HttpOutcome::Fault(f) | HttpOutcome::Coded(f, _) => Some(*f),
            _ => None,
        }
    }
}

/// A core-local event subscription.
#[derive(Debug, Clone)]
pub struct LocalEvent {
    pub topic: String,
    pub major: u32,
    pub data: Map<String, Value>,
    pub context: EventContext,
}

#[derive(Debug, Clone)]
struct BusEvent {
    publisher: Publisher,
    topic: String,
    major: u32,
    data: Map<String, Value>,
}

struct Subscriber {
    queue: Mutex<SubscriberQueue>,
    notify: Notify,
}

/// One subscriber's queue. `dropped` counts every event the subscriber
/// lost since its last delivery: queue overflow, a failed delivery
/// (fault, timeout, lost connection) and events that could not wait for it.
#[derive(Default)]
struct SubscriberQueue {
    events: VecDeque<BusEvent>,
    dropped: u64,
    seq: u64,
}

struct LocalSubscriber {
    subscription: TopicRef,
    tx: mpsc::Sender<LocalEvent>,
    seq: u64,
    dropped: u64,
}

#[derive(Default)]
struct Bus {
    subscribers: Mutex<HashMap<String, Arc<Subscriber>>>,
    local: Mutex<Vec<LocalSubscriber>>,
}

/// Result of starting a generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Activation {
    /// Serving; `replaced` is the generation it took over from. After a
    /// hand-off, `unavailable_ms` is how long the capability answered
    /// `unavailable` (from stopping dispatch to N until N+1 served).
    Serving {
        generation: u64,
        replaced: Option<u64>,
        unavailable_ms: Option<u64>,
    },
}

/// A hold on `register` for a capability ([`Host::hold_registration`]);
/// dropping it releases the hold.
pub struct RegistrationHold {
    tx: watch::Sender<u32>,
}

impl Drop for RegistrationHold {
    fn drop(&mut self) {
        self.tx.send_modify(|n| *n = n.saturating_sub(1));
    }
}

/// No session store: every cookie names no valid session.
struct NoSessions;

impl crate::edge_rules::SessionStore for NoSessions {
    fn lookup(&self, _: &str) -> Option<crate::edge_rules::SessionRecord> {
        None
    }
}

/// The host's view of the reconnect rules (see [`HelloGate`]).
struct HostGate<'a> {
    inner: &'a HostInner,
}

impl HelloGate for HostGate<'_> {
    fn binding(&self, launch_handle: &str) -> Option<Binding> {
        lock(&self.inner.state).handles.get(launch_handle).cloned()
    }

    fn manifest(&self, b: &Binding) -> Option<Arc<Manifest>> {
        lock(&self.inner.state)
            .capabilities
            .get(&b.capability)
            .and_then(|c| c.generations.get(&b.generation))
            .map(|g| g.manifest.clone())
    }

    fn connected(&self, b: &Binding) -> bool {
        lock(&self.inner.state)
            .capabilities
            .get(&b.capability)
            .and_then(|c| c.generations.get(&b.generation))
            .and_then(|g| g.conn.as_ref())
            .is_some_and(|c| !c.closed.load(Ordering::SeqCst))
    }

    fn registered(&self, b: &Binding) -> Option<bool> {
        lock(&self.inner.state)
            .capabilities
            .get(&b.capability)
            .and_then(|c| c.generations.get(&b.generation))
            .map(|g| g.registered_record)
    }

    fn core_receipts(&self) -> CoreReceipts {
        self.inner.config.core_receipts
    }

    /// A generation this core process launched still has every receipt it
    /// kept for it (`kept`); one admitted from the backend's record after a
    /// restart has what the core persisted ([`HostConfig::core_receipts`]).
    fn plain_core_receipts(&self, b: &Binding) -> CoreReceipts {
        let recorded = lock(&self.inner.state)
            .capabilities
            .get(&b.capability)
            .and_then(|c| c.generations.get(&b.generation))
            .is_some_and(|g| g.recorded);
        if recorded {
            self.inner.config.core_receipts
        } else {
            CoreReceipts::Kept
        }
    }
}

impl Host {
    pub fn new(config: HostConfig, verifier: ManifestVerifier, core_service: Arc<dyn CoreService>) -> Self {
        let ttl = config.receipt_ttl_ms;
        Self {
            inner: Arc::new(HostInner {
                config,
                verifier,
                core_service,
                state: Mutex::new(State::default()),
                ids: IdGen::random("c"),
                receipts: Mutex::new(Receipts::new(ttl)),
                bus: Bus::default(),
                socket: Mutex::new(None),
                handles_changed: Notify::new(),
                readmission_open: AtomicBool::new(true),
                serving_changed: Notify::new(),
                state_changes: tokio::sync::broadcast::channel(256).0,
            }),
        }
    }

    /// End the readmission window early (every recorded generation was
    /// readmitted or fenced): `hello`s with unknown handles are refused.
    pub fn end_readmission(&self) {
        self.inner.readmission_open.store(false, Ordering::SeqCst);
        self.inner.handles_changed.notify_waiters();
    }

    /// Hold `register` for every generation of `capability` until the hold
    /// is dropped: a generation may connect and say `hello` (early hello),
    /// then waits. The controller uses it to start the next owner before it
    /// stops the current one, shortening the hand-off window.
    pub fn hold_registration(&self, capability: &str) -> RegistrationHold {
        let mut state = lock(&self.inner.state);
        let tx = state.holds.entry(capability.to_string()).or_insert_with(|| watch::channel(0).0).clone();
        tx.send_modify(|n| *n += 1);
        RegistrationHold { tx }
    }

    /// How long the last hand-off of `capability` answered `unavailable`.
    pub fn last_handoff_ms(&self, capability: &str) -> Option<u64> {
        lock(&self.inner.state).handoff_ms.get(capability).copied()
    }

    /// Whether a generation's connection is bound (its `hello` accepted).
    pub fn connected(&self, capability: &str, generation: u64) -> bool {
        HostGate { inner: &self.inner }.connected(&Binding {
            capability: capability.into(),
            generation,
        })
    }

    /// The negotiated contract minor of a generation's connection.
    pub fn negotiated_minor(&self, capability: &str, generation: u64) -> Option<u32> {
        self.conn_of(capability, generation).ok().map(|c| c.minor)
    }

    /// Admit a set of new capabilities at once: every signature is
    /// verified, then the loaded set plus all of them is checked as one
    /// set, so capabilities that subscribe exactly to each other's topics
    /// (or are listed in any order) are admitted together. Returns the
    /// tickets in dependency-first order. Nothing is admitted if any check
    /// fails. An update of a loaded capability goes through [`Host::admit`].
    pub fn admit_set(&self, docs: &[ManifestDocument]) -> Result<Vec<Ticket>, HostError> {
        for d in docs {
            self.inner.verifier.verify(d)?;
        }
        let rules = &self.inner.config.rules;
        let set_rules = SetRules {
            routes: &*rules.routes,
            topics: &*rules.topics,
            policy: &self.inner.config.route_policy,
        };
        let manifests: Vec<Arc<Manifest>> = docs.iter().map(|d| Arc::new(d.manifest.clone())).collect();
        let mut state = lock(&self.inner.state);
        if let Some(m) = manifests.iter().find(|m| state.capabilities.contains_key(&m.id)) {
            return Err(FaultError::new(Fault::Conflict, format!("{} is already loaded; admit an update instead", m.id)).into());
        }
        let loaded: Vec<Arc<Manifest>> = state.capabilities.values().filter_map(|c| c.loaded().cloned()).collect();
        let mut set: Vec<&Manifest> = loaded.iter().map(|m| &**m).collect();
        set.extend(manifests.iter().map(|m| &**m));
        let plan = verify_set(&set, &self.inner.config.core, &set_rules)?;
        let mut tickets = Vec::new();
        for id in &plan.order {
            let Some(manifest) = manifests.iter().find(|m| &m.id == id) else { continue };
            tickets.push(Self::insert_generation(&mut state, manifest.clone(), None)?);
        }
        drop(state);
        self.inner.handles_changed.notify_waiters();
        Ok(tickets)
    }

    pub fn config(&self) -> &HostConfig {
        &self.inner.config
    }

    /// Verify a manifest's signatures under the crypto policy, check the set
    /// with it added (or replacing its predecessor, for an update), assign a
    /// new generation and issue its launch handle.
    pub fn admit(&self, doc: &ManifestDocument) -> Result<Ticket, HostError> {
        self.admit_with(doc, None)
    }

    /// Admit a generation that a previous core process started and the
    /// workload backend still owns (re-adoption after a core restart): the
    /// same checks as [`Host::admit`], but with the generation number and
    /// launch handle the backend recorded, so the running worker can bind
    /// again with the handle it already holds. `registered` is the
    /// backend's record of whether the generation reached `register`: a
    /// registered generation reconnects only with `hello.readmit` (ABI 1.1)
    /// and continues in `registered` (health, then serve) without its
    /// leases being delivered again; one that had not registered connects
    /// with a plain `hello`. The generation must be unknown to this host;
    /// later generations are numbered above it.
    pub fn readmit(&self, doc: &ManifestDocument, generation: u64, launch_handle: &str, registered: bool) -> Result<Ticket, HostError> {
        if generation == 0 || !launch_handle.starts_with("lh-") || launch_handle.len() < 8 {
            return Err(FaultError::new(Fault::InvalidRequest, "invalid generation or launch handle").into());
        }
        let ticket = self.admit_with(doc, Some((generation, launch_handle.to_string())))?;
        if let Ok(g) = self.generation_mut(&mut lock(&self.inner.state), &ticket.capability, generation) {
            g.registered_record = registered;
            g.recorded = true;
        }
        self.inner.handles_changed.notify_waiters();
        Ok(ticket)
    }

    /// Number later generations above `at_least`. A core that restarts calls
    /// this with the highest generation its workload backend recorded, so
    /// generation numbers are never reused across core processes.
    pub fn reserve_generations(&self, at_least: u64) {
        let mut state = lock(&self.inner.state);
        state.next_generation = state.next_generation.max(at_least);
    }

    fn admit_with(&self, doc: &ManifestDocument, assigned: Option<(u64, String)>) -> Result<Ticket, HostError> {
        self.inner.verifier.verify(doc)?;
        let manifest = Arc::new(doc.manifest.clone());
        let rules = &self.inner.config.rules;
        let set_rules = SetRules {
            routes: &*rules.routes,
            topics: &*rules.topics,
            policy: &self.inner.config.route_policy,
        };
        let mut state = lock(&self.inner.state);
        let loaded: Vec<Arc<Manifest>> = state
            .capabilities
            .values()
            .filter_map(|c| c.loaded().cloned())
            .collect();
        let loaded_refs: Vec<&Manifest> = loaded.iter().map(|m| &**m).collect();
        let existing = state.capabilities.get(&manifest.id);
        if let Some(entry) = existing {
            let staged = entry.generations.iter().any(|(g, gen)| {
                Some(*g) != entry.active
                    && matches!(gen.phase, GenerationPhase::Admitted | GenerationPhase::Registered)
            });
            if staged && entry.active.is_some() {
                return Err(FaultError::new(Fault::Conflict, format!("{} has an update staged", manifest.id)).into());
            }
            check_update(&loaded_refs, &manifest, &self.inner.config.core, &set_rules)?;
        } else {
            let mut set = loaded_refs.clone();
            set.push(&manifest);
            verify_set(&set, &self.inner.config.core, &set_rules)?;
        }
        let ticket = Self::insert_generation(&mut state, manifest, assigned)?;
        drop(state);
        self.inner.handles_changed.notify_waiters();
        Ok(ticket)
    }

    fn insert_generation(state: &mut State, manifest: Arc<Manifest>, assigned: Option<(u64, String)>) -> Result<Ticket, HostError> {
        let (generation, launch_handle) = match assigned {
            Some((generation, handle)) => {
                let known = state
                    .capabilities
                    .values()
                    .any(|c| c.generations.contains_key(&generation));
                if known || state.handles.contains_key(&handle) {
                    return Err(FaultError::new(Fault::Conflict, format!("generation {generation} is already known")).into());
                }
                state.next_generation = state.next_generation.max(generation);
                (generation, handle)
            }
            None => {
                state.next_generation += 1;
                (state.next_generation, format!("lh-{}", secret_token(24)?))
            }
        };
        let (tx, rx) = oneshot::channel();
        state
            .capabilities
            .entry(manifest.id.clone())
            .or_default()
            .generations
            .insert(
                generation,
                Generation {
                    manifest: manifest.clone(),
                    phase: GenerationPhase::Admitted,
                    conn: None,
                    handle: launch_handle.clone(),
                    connected: Some(tx),
                    connected_rx: Some(rx),
                    fenced: false,
                    registered_record: false,
                    recorded: false,
                    readmitted: false,
                },
            );
        state.handles.insert(
            launch_handle.clone(),
            Binding {
                capability: manifest.id.clone(),
                generation,
            },
        );
        info!(capability = %manifest.id, generation, "capability admitted");
        Ok(Ticket {
            capability: manifest.id.clone(),
            generation,
            launch_handle,
            manifest,
        })
    }

    /// Environment for a conventional workload backend to start the worker.
    pub fn launch_environment(&self, ticket: &Ticket) -> Vec<(String, String)> {
        let socket = lock(&self.inner.socket)
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        vec![
            (crate::wire::ENV_SOCKET.to_string(), socket),
            (crate::wire::ENV_LAUNCH_HANDLE.to_string(), ticket.launch_handle.clone()),
        ]
    }

    /// Connect an in-process Rust capability to an admitted generation.
    pub fn attach_in_process(&self, ticket: &Ticket, capability: Arc<dyn Capability>) -> Arc<CapabilityRuntime> {
        self.attach_in_process_at(ticket, capability, self.inner.config.abi().minor)
    }

    /// [`Host::attach_in_process`] offering at most contract minor `minor`:
    /// 0 for a capability whose grants the core hands over in-process
    /// (Rust values, core-local delivery) rather than in `register`.
    pub fn attach_in_process_at(&self, ticket: &Ticket, capability: Arc<dyn Capability>, minor: u32) -> Arc<CapabilityRuntime> {
        let runtime = CapabilityRuntime::with_rules(ticket.manifest.clone(), capability, self.inner.config.rules.clone());
        runtime.set_offer_minor(minor.min(self.inner.config.abi().minor));
        self.attach_prepared(ticket, runtime.clone());
        runtime
    }

    /// Connect an in-process capability and return its bound connection
    /// (whose [`crate::client::CoreClient`] makes calls through the host).
    pub async fn connect_in_process(
        &self,
        ticket: &Ticket,
        capability: Arc<dyn Capability>,
    ) -> Result<crate::client::Connection, FaultError> {
        self.connect_in_process_at(ticket, capability, self.inner.config.abi().minor).await
    }

    /// [`Host::connect_in_process`] offering at most contract minor `minor`.
    pub async fn connect_in_process_at(
        &self,
        ticket: &Ticket,
        capability: Arc<dyn Capability>,
        minor: u32,
    ) -> Result<crate::client::Connection, FaultError> {
        let runtime = CapabilityRuntime::with_rules(ticket.manifest.clone(), capability, self.inner.config.rules.clone());
        runtime.set_offer_minor(minor.min(self.inner.config.abi().minor));
        let (core_end, cap_end) = crate::transport::in_process();
        let host = self.clone();
        crate::spawn_named(&format!("ozma-capability-host-{}", ticket.capability), async move {
            host.serve_connection(core_end, None).await;
        });
        runtime.connect_endpoint(cap_end, &ticket.launch_handle).await
    }

    /// Connect an existing runtime (for example one that keeps its instance
    /// receipts across generations) to an admitted generation.
    pub fn attach_runtime(&self, ticket: &Ticket, runtime: Arc<CapabilityRuntime>) {
        runtime.set_offer_minor(self.inner.config.abi().minor);
        self.attach_prepared(ticket, runtime);
    }

    fn attach_prepared(&self, ticket: &Ticket, runtime: Arc<CapabilityRuntime>) {
        let (core_end, cap_end) = crate::transport::in_process();
        let host = self.clone();
        crate::spawn_named(&format!("ozma-capability-host-{}", ticket.capability), async move {
            host.serve_connection(core_end, None).await;
        });
        let handle = ticket.launch_handle.clone();
        let name = ticket.capability.clone();
        crate::spawn_named(&format!("ozma-capability-inproc-{name}"), async move {
            match runtime.connect_endpoint(cap_end, &handle).await {
                Ok(mut c) => c.closed().await,
                Err(e) => warn!(capability = %name, %e, "in-process capability failed to connect"),
            }
        });
    }

    /// Listen on a Unix socket for process capabilities. The socket is made
    /// readable and writable by the owner only.
    #[cfg(unix)]
    pub fn serve_unix(&self, path: impl AsRef<std::path::Path>) -> std::io::Result<tokio::task::JoinHandle<()>> {
        use std::os::unix::fs::PermissionsExt;
        let path = path.as_ref().to_path_buf();
        let _ = std::fs::remove_file(&path);
        let listener = tokio::net::UnixListener::bind(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        *lock(&self.inner.socket) = Some(path.clone());
        let host = self.clone();
        // SAFETY: geteuid has no preconditions and cannot fail.
        let own_uid = unsafe { libc::geteuid() };
        let allowed = self.inner.config.allowed_uids.clone().unwrap_or_else(|| vec![own_uid]);
        Ok(crate::spawn_named("ozma-capability-listener", async move {
            loop {
                let (stream, _) = match listener.accept().await {
                    Ok(s) => s,
                    Err(e) => {
                        warn!(%e, "capability socket accept failed");
                        continue;
                    }
                };
                let peer = match crate::transport::unix::peer_credentials(&stream) {
                    Ok(p) => p,
                    Err(e) => {
                        warn!(%e, "no peer credentials; closing");
                        continue;
                    }
                };
                if !allowed.contains(&peer.uid) {
                    warn!(uid = peer.uid, pid = peer.pid, "peer uid not allowed; closing");
                    continue;
                }
                let endpoint = crate::transport::unix::framed(stream, &format!("pid{}", peer.pid));
                let host = host.clone();
                crate::spawn_named("ozma-capability-host-conn", async move {
                    host.serve_connection(endpoint, Some(peer)).await;
                });
            }
        }))
    }

    /// The launch handle of a frame that is a `hello`, if any.
    fn hello_handle(body: &[u8]) -> Option<String> {
        match crate::wire::parse_envelope(body).ok()? {
            crate::wire::Envelope::Request {
                operation: crate::wire::Operation::Hello,
                payload,
                ..
            } => payload.get("launch_handle")?.as_str().map(str::to_string),
            _ => None,
        }
    }

    /// While the readmission window is open, wait for the workload backend
    /// to readmit the generation a `hello`'s unknown handle belongs to.
    async fn await_handle(&self, body: &[u8]) {
        let window = self.inner.config.readmission_window;
        if window.is_zero() {
            return;
        }
        let Some(handle) = Self::hello_handle(body) else { return };
        let until = Instant::now() + window;
        loop {
            let changed = self.inner.handles_changed.notified();
            if lock(&self.inner.state).handles.contains_key(&handle) || !self.inner.readmission_open.load(Ordering::SeqCst) {
                return;
            }
            if tokio::time::timeout_at(until, changed).await.is_err() {
                return;
            }
        }
    }

    async fn serve_connection(&self, endpoint: Endpoint, peer: Option<ozma_broker_contracts::PeerCredentials>) {
        let Endpoint { tx, mut rx } = endpoint;
        let config = &self.inner.config;
        let writer = Writer::new(tx);
        let mut proto = CoreConnection::new(config.abi(), config.receipt_ttl_ms, config.stream_window);
        let mut refused = 0u32;
        // The hello deadline counts from the connection, not from each hello.
        let hello_deadline = tokio::time::Instant::now() + config.connect_timeout;
        // Hello (again after a refusal under `HelloRefusal::Retry`, revision 5).
        let accepted = loop {
            let first = match tokio::time::timeout_at(hello_deadline, rx.recv()).await {
                Ok(Some(Ok(body))) => body,
                _ => return,
            };
            self.await_handle(&first).await;
            let decided = proto.receive_body(&first, &HostGate { inner: &self.inner });
            match decided {
                Ok(Received::Hello(h)) => break h,
                Err(ReceiveError::Refuse(r)) => {
                    let _ = writer.respond(&r.request_id, &Err(r.fault.fault.into())).await;
                    debug!(fault = %r.fault, "hello refused");
                    refused += 1;
                    match config.hello_refusal {
                        HelloRefusal::Retry { attempts } if refused < attempts.min(crate::protocol::MAX_HELLO_ATTEMPTS) && !proto.closed => continue,
                        // A refused hello leaves the connection unbound; close it.
                        _ => {
                            writer.close();
                            return;
                        }
                    }
                }
                _ => {
                    writer.close();
                    return;
                }
            }
        };
        let binding = accepted.binding.clone();
        let readmitted = accepted.hello.readmit.is_some();
        let Some(manifest) = proto.manifest.clone() else {
            writer.close();
            return;
        };
        let minor = proto.minor;
        writer.set_minor(minor);
        let (closed_tx, _) = watch::channel(false);
        let conn = Arc::new(Conn {
            closed_tx,
            binding: binding.clone(),
            manifest,
            minor,
            writer,
            proto: Mutex::new(proto),
            waiters: Outstanding::default(),
            feeds: Mutex::new(HashMap::new()),
            assemblers: Mutex::new(HashMap::new()),
            authority: Mutex::new(HashMap::new()),
            websockets: Mutex::new(HashMap::new()),
            closed: AtomicBool::new(false),
            window: config.stream_window as usize,
        });
        let bound = {
            let mut state = lock(&self.inner.state);
            match state
                .capabilities
                .get_mut(&binding.capability)
                .and_then(|c| c.generations.get_mut(&binding.generation))
            {
                Some(g)
                    if g.conn.as_ref().is_none_or(|c| c.closed.load(Ordering::SeqCst))
                        && !g.fenced
                        && g.phase != GenerationPhase::Unregistered =>
                {
                    let resumed = g.connected.is_none() && readmitted;
                    g.conn = Some(conn.clone());
                    g.readmitted = readmitted;
                    Some((g.connected.take(), resumed))
                }
                _ => None,
            }
        };
        let Some((connected, resumed)) = bound else {
            // One connection per generation.
            let _ = conn.writer.respond(&accepted.request_id, &Err(Fault::Conflict.into())).await;
            conn.close();
            return;
        };
        let hello = serde_json::to_value(&accepted.result).unwrap_or(Value::Null);
        let _ = conn.writer.respond(&accepted.request_id, &Ok(hello)).await;
        // Only now may `activate` send `register`: the hello reply must be
        // on the wire first.
        if let Some(tx) = connected {
            let _ = tx.send(());
        }
        info!(capability = %binding.capability, generation = binding.generation, minor, readmitted, pid = peer.map(|p| p.pid), "capability connected");
        if resumed {
            // A worker that lost its connection to this core process and
            // reconnected: it continues in registered; health, then serve.
            let host = self.clone();
            let c = conn.clone();
            crate::spawn_named("ozma-capability-resume", async move {
                host.resume(c).await;
            });
        }
        self.start_liveness(&conn);
        let gate = HostGate { inner: &self.inner };
        while let Some(frame) = rx.recv().await {
            let Ok(body) = frame else { break };
            if conn.closed.load(Ordering::SeqCst) {
                break;
            }
            // Snapshot ownership at acceptance: the HTTP body may disappear
            // before feed() runs. A missing feed alone can also mean an RPC
            // body being deliberately drained for a receipt replay.
            let (received, http_data) = {
                let mut proto = lock(&conn.proto);
                let received = proto.receive_body(&body, &gate);
                let http_data = matches!(&received, Ok(Received::Request(env)) if matches!(&env.request,
                    Request::Stream(p) if p.chunk == ChunkKind::Data && proto.streams.kind(&p.stream) == Some(StreamKind::Http)));
                (received, http_data)
            };
            match received {
                Err(ReceiveError::Close(reason)) => {
                    warn!(capability = %binding.capability, %reason, "closing capability connection");
                    break;
                }
                Err(ReceiveError::Refuse(r)) => {
                    let _ = conn.writer.respond(&r.request_id, &Err(r.fault.fault.into())).await;
                }
                Ok(Received::Discard) | Ok(Received::Hello(_)) => {}
                Ok(Received::Response { request_id, result, .. }) => {
                    conn.waiters.resolve(&request_id, result);
                }
                Ok(Received::Request(env)) => self.on_capability_request(&conn, *env, http_data),
            }
        }
        let closed_by_core = conn.closed.load(Ordering::SeqCst);
        conn.lost();
        if closed_by_core {
            debug!(capability = %binding.capability, generation = binding.generation, "capability connection closed");
        } else {
            warn!(capability = %binding.capability, generation = binding.generation, "capability connection lost; its routes answer unavailable");
        }
    }

    /// A readmitted connection of a generation this host had serving:
    /// health, then serve again.
    async fn resume(&self, conn: Arc<Conn>) {
        let b = conn.binding.clone();
        let health_ms = conn.manifest.health_timeout_ms();
        let ok = self.lifecycle(&conn, Phase::Health, health_ms).await.is_ok()
            && self.serve_generation(&conn, health_ms).await.is_ok();
        if ok {
            self.set_phase(&b.capability, b.generation, GenerationPhase::Serving);
            self.state_changed(&b.capability, b.generation, "serving");
            self.inner.serving_changed.notify_waiters();
            info!(capability = %b.capability, generation = b.generation, "readmitted generation serving again");
        } else {
            warn!(capability = %b.capability, generation = b.generation, "readmitted generation failed health; closing");
            conn.lost();
        }
    }

    /// The liveness probe of one connection: every `ping_interval_ms` a
    /// `ping` (ABI 1.1) or `health` (1.0, once registered) with
    /// `ping_timeout_ms`. A reply clears the miss count; after two
    /// consecutive misses the connection is hung: the core stops
    /// dispatching to the generation, resolves its outstanding requests as
    /// `uncertain`, closes the connection (the workload backend, watching
    /// [`Host::connection_closed`], fences the worker before any
    /// replacement starts) and fences its leases.
    fn start_liveness(&self, conn: &Arc<Conn>) {
        let cfg = self.inner.config.liveness;
        if !cfg.enabled {
            return;
        }
        let interval = cfg.interval.unwrap_or(Duration::from_millis(conn.manifest.ping_interval_ms()));
        let timeout = cfg.timeout.unwrap_or(Duration::from_millis(conn.manifest.ping_timeout_ms()));
        let host = self.clone();
        let conn = conn.clone();
        crate::spawn_named("ozma-capability-liveness", async move {
            let mut misses = 0u32;
            let mut closed = conn.closed_tx.subscribe();
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(interval) => {}
                    _ = closed.wait_for(|c| *c) => return,
                }
                if conn.closed.load(Ordering::SeqCst) {
                    return;
                }
                let b = &conn.binding;
                let phase = if conn.minor >= 1 {
                    Phase::Ping
                } else {
                    match host.phase(&b.capability, b.generation) {
                        Some(GenerationPhase::Registered | GenerationPhase::Serving | GenerationPhase::Draining) => Phase::Health,
                        _ => continue,
                    }
                };
                let timeout_ms = (timeout.as_millis() as u64).clamp(1, MAX_TIMEOUT_MS);
                match host.lifecycle(&conn, phase, timeout_ms).await {
                    Err(e) if e.fault == Fault::Uncertain => {
                        if conn.closed.load(Ordering::SeqCst) {
                            return;
                        }
                        misses += 1;
                        warn!(capability = %b.capability, generation = b.generation, misses, "liveness probe missed");
                    }
                    _ => misses = 0,
                }
                if misses >= crate::wire::PING_MISSES {
                    warn!(capability = %b.capability, generation = b.generation, "capability connection is hung; fencing it");
                    host.hung(&conn);
                    return;
                }
            }
        });
    }

    /// A hung connection: stop dispatching, fence outstanding requests as
    /// `uncertain`, close, fence the generation's leases.
    fn hung(&self, conn: &Arc<Conn>) {
        let b = conn.binding.clone();
        if let Ok(g) = self.generation_mut(&mut lock(&self.inner.state), &b.capability, b.generation) {
            g.fenced = true;
            g.connected.take();
        }
        let lost = conn.lost();
        if !lost.is_empty() {
            warn!(capability = %b.capability, generation = b.generation, ?lost, "hung generation fenced; outstanding requests are uncertain");
        }
        self.inner.config.leases.fence(&b.capability, b.generation);
    }

    fn on_capability_request(&self, conn: &Arc<Conn>, env: RequestEnvelope, http_data: bool) {
        match &env.request {
            Request::Stream(p) => conn.feed(&env.request_id, p, http_data),
            // Delivery is ordered per publisher and topic: publish in the
            // order the frames arrived, not from a task per frame.
            Request::Event(_) => self.publish_in_order(conn, env),
            Request::Rpc(p) => {
                // A streamed call's body frames may follow at once: attach
                // its feed before reading the next frame.
                let body = p.is_streamed().then(|| conn.attach_feed(&env.request_id));
                let host = self.clone();
                let conn = conn.clone();
                crate::spawn_named("ozma-capability-host-request", async move {
                    host.serve_capability_request(conn, env, body).await;
                });
            }
            _ => {}
        }
    }

    /// Publish a capability's event from the connection's read loop, with
    /// the same receipt rules as other requests from capabilities.
    fn publish_in_order(&self, conn: &Arc<Conn>, env: RequestEnvelope) {
        let Request::Event(p) = &env.request else { return };
        let caller = Caller {
            capability: conn.binding.capability.clone(),
            generation: conn.binding.generation,
        };
        let scope = ReceiptScope::Instance(caller.capability.clone());
        let digest = env.digest();
        let begin = lock(&self.inner.receipts).begin(&scope, &env.request_id, digest, now_ms());
        match begin {
            Begin::Run => {
                self.inner
                    .bus_publish(Publisher::Capability(caller), &p.topic, p.major, p.data.clone());
                let result = ack_value();
                lock(&self.inner.receipts).commit(&scope, &env.request_id, digest, result.clone(), now_ms());
                conn.writer.respond_soon(&env.request_id, result);
            }
            Begin::Replay(r) => conn.writer.respond_soon(&env.request_id, r),
            Begin::Wait(w) => {
                let timeout_ms = env.request.timeout_ms().unwrap_or(EVENT_TIMEOUT_MS);
                let deadline = Instant::now() + Duration::from_millis(timeout_ms);
                let conn = conn.clone();
                crate::spawn_named("ozma-capability-host-request", async move {
                    if let Some(r) = crate::receipts::wait_result(w, deadline).await {
                        if Instant::now() < deadline {
                            let _ = conn.writer.respond(&env.request_id, &r).await;
                        }
                    }
                });
            }
        }
    }

    async fn serve_capability_request(&self, conn: Arc<Conn>, env: RequestEnvelope, body: Option<ChunkStream>) {
        let caller = Caller {
            capability: conn.binding.capability.clone(),
            generation: conn.binding.generation,
        };
        let timeout_ms = env.request.timeout_ms().unwrap_or(EVENT_TIMEOUT_MS);
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        // Checks with no receipt: routing (unavailable, denied, unsupported)
        // and on_behalf_of.
        let plan = match &env.request {
            Request::Rpc(p) => self.plan_rpc(&conn, p),
            Request::Event(_) => Ok(Plan::Publish),
            _ => Err(Fault::InvalidRequest.into()),
        };
        let plan = match plan {
            Ok(p) => p,
            Err(f) => {
                if body.is_some() {
                    conn.drop_feed(&env.request_id);
                }
                let _ = conn.writer.respond(&env.request_id, &Err(f.fault.into())).await;
                return;
            }
        };
        let scope = ReceiptScope::Instance(caller.capability.clone());
        let digest = env.digest();
        let begin = lock(&self.inner.receipts).begin(&scope, &env.request_id, digest, now_ms());
        let (result, relay) = match begin {
            Begin::Replay(r) => {
                if body.is_some() {
                    conn.drop_feed(&env.request_id);
                }
                (r, None)
            }
            Begin::Wait(w) => {
                if body.is_some() {
                    conn.drop_feed(&env.request_id);
                }
                match crate::receipts::wait_result(w, deadline).await {
                    Some(r) => (r, None),
                    None => return,
                }
            }
            Begin::Run => {
                let (result, relay) = self.execute(&caller, &env, plan, deadline, body).await;
                if result == Err(Fault::Uncertain.into()) {
                    // The forwarded outcome is unknown. Keep no receipt here,
                    // so a retry re-forwards with the same forwarded ID and
                    // the provider's receipt decides.
                    lock(&self.inner.receipts).cancel(&scope, &env.request_id, digest, false, now_ms());
                } else {
                    lock(&self.inner.receipts).commit(&scope, &env.request_id, digest, result.clone(), now_ms());
                }
                (result, relay)
            }
        };
        if Instant::now() < deadline && conn.writer.respond(&env.request_id, &result).await.is_ok() {
            if let Some(relay) = relay {
                // The streamed result is on the wire: relay its body.
                crate::spawn_named("ozma-capability-rpc-relay", relay.run(conn.clone(), env.request_id.clone()));
            }
        } else if let Some(relay) = relay {
            relay.abort();
        }
    }

    fn plan_rpc(&self, conn: &Arc<Conn>, p: &RpcPayload) -> Result<Plan, FaultError> {
        // `requires` and methods were checked when the frame was received.
        let delegated = match &p.on_behalf_of {
            Some(obo) => {
                let row = lock(&conn.authority).get(obo).cloned();
                Some(check_on_behalf_of(row.as_ref(), obo, conn.binding.generation)?)
            }
            None => None,
        };
        let obo_deadline = p
            .on_behalf_of
            .as_ref()
            .and_then(|obo| lock(&conn.authority).get(obo).and_then(|r| r.deadline_ms));
        if self
            .inner
            .config
            .core
            .contracts
            .iter()
            .any(|c| c.contract == p.contract && c.major == p.major)
        {
            // Whether a core method takes a streamed body is the core
            // service's to answer (`CoreService::call_streamed`).
            return Ok(Plan::Core(delegated, obo_deadline));
        }
        let state = lock(&self.inner.state);
        let provider = state.capabilities.iter().find_map(|(id, c)| {
            let (_, conn, m) = c.active_conn()?;
            m.provides_contract(&p.contract, p.major).then(|| (id.clone(), conn))
        });
        match provider {
            Some((_, provider)) => {
                // ABI gating toward the provider: unsupported before dispatch.
                crate::protocol::forwarded_rpc(p.clone(), provider.minor)?;
                Ok(Plan::Forward(provider, delegated, obo_deadline))
            }
            None => Err(FaultError::new(
                Fault::Unavailable,
                format!("no serving provider of {}/{}", p.contract, p.major),
            )),
        }
    }

    async fn execute(
        &self,
        caller: &Caller,
        env: &RequestEnvelope,
        plan: Plan,
        deadline: Instant,
        body: Option<ChunkStream>,
    ) -> (WireResult, Option<Relay>) {
        match (&env.request, plan) {
            (Request::Event(p), Plan::Publish) => {
                self.inner.bus_publish(
                    Publisher::Capability(caller.clone()),
                    &p.topic,
                    p.major,
                    p.data.clone(),
                );
                (ack_value(), None)
            }
            (Request::Rpc(p), Plan::Core(delegated, obo_deadline)) => {
                let mut until = deadline;
                if let Some(d) = obo_deadline {
                    let left = d.saturating_sub(now_ms());
                    until = until.min(Instant::now() + Duration::from_millis(left));
                }
                let call = CoreCall {
                    caller: caller.clone(),
                    contract: p.contract.clone(),
                    major: p.major,
                    method: p.method.clone(),
                    args: p.args.clone(),
                    delegated,
                    timeout_ms: until.saturating_duration_since(Instant::now()).as_millis().max(1) as u64,
                };
                let streams = body.is_some() || p.accepts_stream();
                if !streams {
                    let r = match tokio::time::timeout_at(until, self.inner.core_service.call(call)).await {
                        Ok(r) => r.map_err(Into::into),
                        Err(_) => Err(Fault::Uncertain.into()),
                    };
                    return (r, None);
                }
                let ack_timeout_ms = call.timeout_ms;
                let reply = self.inner.core_service.call_streamed(call, body, p.accepts_stream());
                match tokio::time::timeout_at(until, reply).await {
                    Ok(Ok(CoreReply::Value(v))) => (Ok(v), None),
                    Ok(Ok(CoreReply::Streamed { result, body })) => (
                        Ok(result),
                        Some(Relay {
                            provider: None,
                            stream: String::new(),
                            chunks: body,
                            until: until + Duration::from_millis(CORE_STREAM_GRACE_MS),
                            ack_timeout_ms,
                        }),
                    ),
                    Ok(Err(e)) => (Err(e.into()), None),
                    Err(_) => (Err(Fault::Uncertain.into()), None),
                }
            }
            (Request::Rpc(p), Plan::Forward(provider, delegated, obo_deadline)) => {
                // Revision 5: a call never outlives the request it acts for.
                let deadline = match obo_deadline {
                    Some(d) => deadline.min(Instant::now() + Duration::from_millis(d.saturating_sub(now_ms()))),
                    None => deadline,
                };
                let forwarded = forwarded_id(&caller.capability, &env.request_id);
                let context = RpcContext {
                    caller: caller.clone(),
                    principal: delegated.as_ref().map(|d| d.principal.clone()),
                    scopes: delegated.as_ref().map(|d| d.scopes.clone()),
                    session: delegated.as_ref().and_then(|d| d.session.clone()),
                    auth_method: delegated.as_ref().and_then(|d| d.auth_method),
                };
                let timeout_ms = deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis()
                    .clamp(1, u128::from(MAX_TIMEOUT_MS)) as u64;
                if let Some(d) = &delegated {
                    lock(&provider.authority).insert(
                        forwarded.clone(),
                        InflightAuthority {
                            operation: Operation::Rpc,
                            generation: provider.binding.generation,
                            websocket: None,
                            answered: false,
                            principal: Some(d.principal.clone()),
                            scopes: Some(d.scopes.clone()),
                            session: d.session.clone(),
                            auth_method: d.auth_method,
                            deadline_ms: Some(now_ms() + timeout_ms),
                        },
                    );
                }
                let payload = RpcPayload {
                    contract: p.contract.clone(),
                    major: p.major,
                    method: p.method.clone(),
                    args: p.args.clone(),
                    timeout_ms,
                    on_behalf_of: None,
                    context: Some(context),
                    streamed: p.streamed,
                    response_stream: p.response_stream,
                };
                let payload = match crate::protocol::forwarded_rpc(payload, provider.minor) {
                    Ok(p) => p,
                    Err(f) => return (Err(f.fault.into()), None),
                };
                let accepts_stream = payload.accepts_stream();
                let out = RequestEnvelope::new(forwarded.clone(), Request::Rpc(payload));
                // The provider's response stream may start with its answer.
                let response = accepts_stream.then(|| provider.open_feed(&forwarded, StreamKind::Rpc));
                let sent = if accepts_stream { Sent::RpcStream } else { Sent::Rpc };
                let r = match body {
                    None => provider.call(out, sent, timeout_ms).await,
                    Some(body) => {
                        // Relay the call's body per hop: the provider's own
                        // window and acknowledgements, the call's timeout
                        // as the acknowledgement deadline.
                        let (tx, rx) = oneshot::channel();
                        lock(&provider.proto).outstanding.insert(forwarded.clone(), sent.clone());
                        provider.waiters.insert(&forwarded, sent, Waiter::Result(tx));
                        if provider.writer.request(&out).await.is_err() {
                            provider.forget(&forwarded);
                            Err(Fault::Unavailable.into())
                        } else {
                            let pump_conn = provider.clone();
                            let stream = forwarded.clone();
                            let (answered_tx, answered_rx) = watch::channel(None::<u16>);
                            crate::spawn_named("ozma-capability-rpc-body", async move {
                                relay_body(pump_conn, stream, body, timeout_ms, answered_rx).await;
                            });
                            let r = match tokio::time::timeout(Duration::from_millis(timeout_ms), rx).await {
                                Ok(Ok(r)) => r,
                                Ok(Err(_)) => Err(Fault::Uncertain.into()),
                                Err(_) => {
                                    provider.forget(&forwarded);
                                    Err(Fault::Uncertain.into())
                                }
                            };
                            let _ = answered_tx.send(Some(crate::wire::answered_body_close(&r)));
                            r
                        }
                    }
                };
                lock(&provider.authority).remove(&forwarded);
                let streamed = matches!(&r, Ok(v) if v.get("streamed") == Some(&Value::Bool(true)));
                let relay = match (response, streamed) {
                    (Some(chunks), true) => Some(Relay {
                        provider: Some(provider.clone()),
                        stream: forwarded.clone(),
                        chunks,
                        until: deadline + Duration::from_millis(provider.manifest.drain_timeout_ms()),
                        ack_timeout_ms: timeout_ms,
                    }),
                    (Some(_), false) => {
                        provider.close_feed(&forwarded);
                        None
                    }
                    _ => None,
                };
                (r, relay)
            }
            _ => (Err(Fault::InvalidRequest.into()), None),
        }
    }

    /// Run register → health → serve on an admitted generation.
    ///
    /// For an update whose leases all allow overlap, the previous
    /// generation keeps serving until the new one is healthy; then the
    /// route table swaps in one step and the old one drains and
    /// unregisters. On failure the new generation is unregistered and the
    /// old one keeps serving (rollback).
    ///
    /// When any lease forbids overlap (A4.4; the default for exclusive
    /// storage, device, port and host leases, 1.0 manifests too), the update
    /// is a hand-off, so there is never a second holder: N+1 connects and
    /// says `hello` holding no leases (it may have been started early, while
    /// N serves); then the core stops dispatching to N (its routes,
    /// contracts and topics answer `unavailable`), drains and unregisters N
    /// and releases its leases (or fences them if N does not answer), and
    /// only then grants the leases to N+1 with increased epochs and sends it
    /// `register` with them, `health` and `serve`. If N+1 fails, it is
    /// unregistered and its leases released; the capability stays
    /// unavailable until the caller starts a new generation of the previous
    /// version, which gets the next epochs.
    pub async fn activate(&self, ticket: &Ticket) -> Result<Activation, HostError> {
        let result = self.start_generation(ticket).await;
        match result {
            Ok((replaced, unavailable_ms, retired)) => {
                if let (Some(old), false) = (replaced, retired) {
                    let host = self.clone();
                    let capability = ticket.capability.clone();
                    crate::spawn_named("ozma-capability-retire", async move {
                        if let Err(e) = host.retire(&capability, old).await {
                            warn!(%capability, old, %e, "lease retirement failed");
                        }
                    });
                }
                Ok(Activation::Serving {
                    generation: ticket.generation,
                    replaced,
                    unavailable_ms,
                })
            }
            Err(e) => {
                warn!(capability = %ticket.capability, generation = ticket.generation, %e, "activation failed; rolling back");
                self.state_changed(&ticket.capability, ticket.generation, "failed");
                let cleanup = self.unregister_generation(&ticket.capability, ticket.generation).await;
                self.forget_if_empty(&ticket.capability);
                cleanup?;
                Err(e)
            }
        }
    }

    async fn wait_registration_holds(&self, capability: &str) {
        let rx = lock(&self.inner.state).holds.get(capability).map(|tx| tx.subscribe());
        if let Some(mut rx) = rx {
            let _ = rx.wait_for(|n| *n == 0).await;
        }
    }

    /// `(replaced, unavailable_ms, replaced already retired)`.
    async fn start_generation(&self, ticket: &Ticket) -> Result<(Option<u64>, Option<u64>, bool), HostError> {
        let rx = {
            let mut state = lock(&self.inner.state);
            let g = self.generation_mut(&mut state, &ticket.capability, ticket.generation)?;
            g.connected_rx.take()
        };
        if let Some(rx) = rx {
            if tokio::time::timeout(self.inner.config.connect_timeout, rx).await.is_err() {
                return Err(FaultError::new(Fault::Unavailable, "capability did not connect").into());
            }
        }
        self.wait_registration_holds(&ticket.capability).await;
        let conn = self.conn_of(&ticket.capability, ticket.generation)?;
        let health_ms = ticket.manifest.health_timeout_ms();
        let (previous, readmitted) = {
            let state = lock(&self.inner.state);
            let entry = state.capabilities.get(&ticket.capability);
            let previous = entry.and_then(|e| e.active).filter(|a| *a != ticket.generation);
            let previous = previous.map(|a| (a, entry.and_then(|e| e.generations.get(&a)).map(|g| g.manifest.clone())));
            let readmitted = entry
                .and_then(|e| e.generations.get(&ticket.generation))
                .is_some_and(|g| g.readmitted);
            (previous, readmitted)
        };
        let handoff = previous.as_ref().is_some_and(|(_, m)| {
            ticket.manifest.needs_handoff() || m.as_ref().is_some_and(|m| m.needs_handoff())
        });
        let mut window_start = None;
        if handoff && readmitted && self.inner.config.leases.requires_vacant_handoff_on_readmit() {
            return Err(FaultError::new(Fault::Conflict, "readmission cannot displace an active lease owner").into());
        }
        if handoff {
            let (old, _) = previous.clone().unwrap_or_default();
            // Stop dispatching to N: the route table points at N+1, which
            // does not serve yet, so the capability's routes, contracts and
            // topics answer unavailable (events wait in their queues).
            {
                let mut state = lock(&self.inner.state);
                if let Some(entry) = state.capabilities.get_mut(&ticket.capability) {
                    entry.active = Some(ticket.generation);
                    if let Some(g) = entry.generations.get_mut(&old) {
                        g.phase = GenerationPhase::Draining;
                    }
                }
            }
            self.state_changed(&ticket.capability, old, "draining");
            window_start = Some(std::time::Instant::now());
            info!(capability = %ticket.capability, from = old, to = ticket.generation, "lease hand-off: N stopped");
            self.retire(&ticket.capability, old).await?;
        }
        if readmitted {
            // Readmitted after a core restart: it continues in registered,
            // its leases stay as granted.
            let holder = LeaseHolder {
                capability: &ticket.capability,
                generation: ticket.generation,
                manifest: &ticket.manifest,
                minor: conn.minor,
            };
            self.inner.config.leases.restore(&holder)?;
        } else {
            let holder = LeaseHolder {
                capability: &ticket.capability,
                generation: ticket.generation,
                manifest: &ticket.manifest,
                minor: conn.minor,
            };
            let grants = self.inner.config.leases.grant(&holder, previous.is_some() && !handoff)?;
            let grants = self.complete_grants(&ticket.manifest, grants, conn.minor);
            let leases = (conn.minor >= 1 && !ticket.manifest.resources.is_empty()).then_some(grants);
            self.lifecycle_with(&conn, Phase::Register, health_ms, leases).await?;
        }
        {
            let mut state = lock(&self.inner.state);
            if let Ok(g) = self.generation_mut(&mut state, &ticket.capability, ticket.generation) {
                g.phase = GenerationPhase::Registered;
                g.registered_record = true;
            }
        }
        self.state_changed(&ticket.capability, ticket.generation, "registered");
        self.lifecycle(&conn, Phase::Health, health_ms).await?;
        self.state_changed(&ticket.capability, ticket.generation, "healthy");
        self.serve_generation(&conn, health_ms).await?;
        // Atomic swap of the route table, providers and subscriptions.
        let replaced = {
            let mut state = lock(&self.inner.state);
            let entry = state
                .capabilities
                .get_mut(&ticket.capability)
                .ok_or_else(|| FaultError::new(Fault::NotFound, "capability removed"))?;
            let old = entry.active.replace(ticket.generation).filter(|o| *o != ticket.generation);
            if let Some(g) = entry.generations.get_mut(&ticket.generation) {
                g.phase = GenerationPhase::Serving;
            }
            let mut drained = None;
            if let Some(g) = old.and_then(|o| entry.generations.get_mut(&o)) {
                g.phase = GenerationPhase::Draining;
                drained = old;
            }
            self.state_changed(&ticket.capability, ticket.generation, "serving");
            if let Some(o) = drained {
                self.state_changed(&ticket.capability, o, "draining");
            }
            old.or(previous.as_ref().map(|(a, _)| *a))
        };
        let unavailable_ms = window_start.map(|t| t.elapsed().as_millis() as u64);
        if let Some(ms) = unavailable_ms {
            lock(&self.inner.state).handoff_ms.insert(ticket.capability.clone(), ms);
            info!(capability = %ticket.capability, generation = ticket.generation, unavailable_ms = ms, "lease hand-off complete");
        }
        self.inner.ensure_subscriber(&ticket.capability, self.clone());
        self.inner.serving_changed.notify_waiters();
        info!(capability = %ticket.capability, generation = ticket.generation, ?replaced, "capability serving");
        Ok((replaced, unavailable_ms, handoff))
    }

    async fn serve_generation(&self, conn: &Arc<Conn>, health_ms: u64) -> Result<(), FaultError> {
        let b = &conn.binding;
        self.inner.config.leases.before_serve(&LeaseHolder {
            capability: &b.capability, generation: b.generation, manifest: &conn.manifest, minor: conn.minor,
        })?;
        self.lifecycle(conn, Phase::Serve, health_ms).await?;
        Ok(())
    }

    async fn lifecycle(&self, conn: &Arc<Conn>, phase: Phase, timeout_ms: u64) -> Result<Value, FaultError> {
        self.lifecycle_with(conn, phase, timeout_ms, None).await
    }

    async fn lifecycle_with(
        &self,
        conn: &Arc<Conn>,
        phase: Phase,
        timeout_ms: u64,
        leases: Option<Vec<LeaseGrant>>,
    ) -> Result<Value, FaultError> {
        let mut payload = LifecyclePayload::new(phase, conn.binding.generation, timeout_ms.clamp(1, MAX_TIMEOUT_MS));
        payload.leases = leases;
        let env = RequestEnvelope::new(self.inner.ids.next(), Request::Lifecycle(payload));
        conn.call(env, Sent::Lifecycle(phase), timeout_ms)
            .await
            .map_err(|f| FaultError::new(f.fault, format!("lifecycle {phase:?} failed")))
    }

    /// Drain then unregister a generation that left the route table.
    async fn retire(&self, capability: &str, generation: u64) -> Result<(), FaultError> {
        if let Ok(conn) = self.conn_of(capability, generation) {
            let drain_ms = conn.manifest.drain_timeout_ms();
            let frame_ms = drain_frame_timeout_ms(drain_ms);
            let _ = self.lifecycle(&conn, Phase::Drain, frame_ms).await;
            // Drain answered or its deadline passed: whatever the core still
            // has outstanding on this generation is fenced.
            let lost = conn.fence();
            if !lost.is_empty() {
                debug!(capability, generation, ?lost, "fenced as uncertain");
            }
        }
        self.unregister_generation(capability, generation).await
    }

    async fn unregister_generation(&self, capability: &str, generation: u64) -> Result<(), FaultError> {
        let mut answered = false;
        if let Ok(conn) = self.conn_of(capability, generation) {
            answered = self.lifecycle(&conn, Phase::Unregister, 5_000).await.is_ok();
            conn.fence();
            conn.close();
        }
        let handle = {
            let mut state = lock(&self.inner.state);
            let handle = state
                .capabilities
                .get_mut(capability)
                .and_then(|c| {
                    if c.active == Some(generation) {
                        c.active = None;
                    }
                    c.generations.get_mut(&generation)
                })
                .map(|g| {
                    g.phase = GenerationPhase::Unregistered;
                    g.registered_record = false;
                    g.conn = None;
                    g.handle.clone()
                });
            if handle.is_some() {
                self.state_changed(capability, generation, "unregistered");
            }
            if let Some(h) = &handle {
                state.handles.remove(h);
            }
            handle
        };
        if handle.is_some() {
            // Release its leases; a generation that did not answer is fenced.
            self.inner.config.leases.finish(capability, generation, answered)?;
        }
        info!(capability, generation, "capability generation unregistered; launch handle revoked");
        Ok(())
    }

    /// Unload a capability. Refused while other loaded capabilities require
    /// a contract it provides.
    pub async fn unload(&self, capability: &str) -> Result<(), HostError> {
        let generations: Vec<u64> = {
            let state = lock(&self.inner.state);
            let entry = state
                .capabilities
                .get(capability)
                .ok_or_else(|| FaultError::new(Fault::NotFound, format!("{capability} is not loaded")))?;
            let dependents = Self::dependents_of(&state, capability);
            if !dependents.is_empty() {
                return Err(HostError::InUse {
                    capability: capability.into(),
                    dependents,
                });
            }
            let _ = entry;
            entry_generations(&state, capability)
        };
        {
            let mut state = lock(&self.inner.state);
            if let Some(entry) = state.capabilities.get_mut(capability) {
                if let Some(a) = entry.active.take() {
                    if let Some(g) = entry.generations.get_mut(&a) {
                        g.phase = GenerationPhase::Draining;
                        self.state_changed(capability, a, "draining");
                    }
                }
            }
        }
        for g in generations {
            self.retire(capability, g).await?;
        }
        lock(&self.inner.state).capabilities.remove(capability);
        lock(&self.inner.bus.subscribers).remove(capability);
        Ok(())
    }

    /// Reference counts: loaded capabilities that require a contract this
    /// one provides.
    pub fn dependents(&self, capability: &str) -> Vec<String> {
        Self::dependents_of(&lock(&self.inner.state), capability)
    }

    fn dependents_of(state: &State, capability: &str) -> Vec<String> {
        let Some(m) = state.capabilities.get(capability).and_then(|c| c.loaded()) else {
            return Vec::new();
        };
        state
            .capabilities
            .iter()
            .filter(|(id, _)| id.as_str() != capability)
            .filter_map(|(id, c)| {
                let other = c.loaded()?;
                other
                    .requires
                    .iter()
                    .any(|r| m.provides_contract(&r.contract, r.major))
                    .then(|| id.clone())
            })
            .collect()
    }

    fn forget_if_empty(&self, capability: &str) {
        let mut state = lock(&self.inner.state);
        let empty = state.capabilities.get(capability).is_some_and(|c| {
            c.active.is_none()
                && c.generations
                    .values()
                    .all(|g| g.phase == GenerationPhase::Unregistered)
        });
        if empty {
            state.capabilities.remove(capability);
        }
    }

    /// The serving generation of a capability.
    pub fn active_generation(&self, capability: &str) -> Option<u64> {
        lock(&self.inner.state).capabilities.get(capability)?.active
    }

    /// The manifest of `generation` while it is the capability's serving
    /// generation (the core's key store reads its secret leases).
    pub fn serving_manifest(&self, capability: &str, generation: u64) -> Option<Arc<Manifest>> {
        let state = lock(&self.inner.state);
        let (g, _, m) = state.capabilities.get(capability)?.active_conn()?;
        (g == generation).then_some(m)
    }

    /// The capability registry (core contract `capabilities.list`): every
    /// loaded capability with its current generation (the serving one, else
    /// the newest staged), lifecycle phase, implementation, provided
    /// contracts and route path templates.
    pub fn registry(&self) -> Vec<RegistryEntry> {
        let state = lock(&self.inner.state);
        state
            .capabilities
            .iter()
            .filter_map(|(id, c)| {
                let (generation, g) = match c.active.and_then(|a| c.generations.get(&a).map(|g| (a, g))) {
                    Some(x) => x,
                    None => c
                        .generations
                        .iter()
                        .rev()
                        .find(|(_, g)| g.phase != GenerationPhase::Unregistered)
                        .map(|(n, g)| (*n, g))?,
                };
                Some(RegistryEntry {
                    id: id.clone(),
                    generation,
                    phase: g.phase,
                    manifest: g.manifest.clone(),
                })
            })
            .collect()
    }

    /// Whether `request_id` is an `http` request the core has in flight to
    /// this generation and not yet answered (`nodes.credential.open`
    /// `for_request`).
    pub fn request_in_flight(&self, capability: &str, generation: u64, request_id: &str) -> bool {
        let state = lock(&self.inner.state);
        let Some((g, conn, _)) = state.capabilities.get(capability).and_then(|c| c.active_conn()) else {
            return false;
        };
        g == generation
            && lock(&conn.authority)
                .get(request_id)
                .is_some_and(|a| a.operation == Operation::Http && !a.answered && a.generation == generation)
    }

    /// The core calls a method of a contract a capability provides (core
    /// extension points: the core sends `rpc` to the registering
    /// capability's own contract). The caller in the context is the core
    /// (`{capability: "core", generation: 1}`); no principal. Bounded by
    /// `timeout_ms`; only the generation named may answer.
    pub async fn call_provided(&self, c: ProvidedCall<'_>) -> Result<Value, FaultError> {
        let ProvidedCall {
            capability,
            generation,
            contract,
            major,
            method,
            args,
            timeout_ms,
        } = c;
        let conn = {
            let state = lock(&self.inner.state);
            let Some((g, conn, m)) = state.capabilities.get(capability).and_then(|c| c.active_conn()) else {
                return Err(FaultError::new(Fault::Unavailable, format!("{capability} is not serving")));
            };
            if g != generation {
                return Err(FaultError::new(Fault::Unavailable, format!("{capability} generation {generation} is not serving")));
            }
            if !m.provides_contract(contract, major) {
                return Err(FaultError::new(Fault::Unsupported, format!("{capability} does not provide {contract}/{major}")));
            }
            conn
        };
        let timeout_ms = timeout_ms.clamp(1, MAX_TIMEOUT_MS);
        let payload = RpcPayload {
            contract: contract.into(),
            major,
            method: method.into(),
            args,
            timeout_ms,
            on_behalf_of: None,
            context: Some(RpcContext {
                caller: Caller {
                    capability: "core".into(),
                    generation: 1,
                },
                principal: None,
                scopes: None,
                session: None,
                auth_method: None,
            }),
            streamed: None,
            response_stream: None,
        };
        let payload = crate::protocol::forwarded_rpc(payload, conn.minor)?;
        let env = RequestEnvelope::new(self.inner.ids.next(), Request::Rpc(payload));
        conn.call(env, Sent::Rpc, timeout_ms)
            .await
            .map_err(|f| {
                let mut e = FaultError::new(f.fault, format!("{capability} {method}"));
                e.code = f.code;
                e
            })
    }

    /// Phase of a generation.
    pub fn phase(&self, capability: &str, generation: u64) -> Option<GenerationPhase> {
        Some(
            lock(&self.inner.state)
                .capabilities
                .get(capability)?
                .generations
                .get(&generation)?
                .phase,
        )
    }

    /// Whether a launch handle is currently valid.
    pub fn handle_valid(&self, handle: &str) -> bool {
        lock(&self.inner.state).handles.contains_key(handle)
    }

    /// A receiver that turns `true` when the generation's connection closes
    /// (worker gone, socket closed, fenced or unregistered). `None` while the
    /// generation is unknown or not yet connected.
    pub fn connection_closed(&self, capability: &str, generation: u64) -> Option<watch::Receiver<bool>> {
        let mut state = lock(&self.inner.state);
        let g = self.generation_mut(&mut state, capability, generation).ok()?;
        g.conn.as_ref().map(|c| c.closed_tx.subscribe())
    }

    /// Fence a generation whose worker the workload backend lost or is about
    /// to kill: every request outstanding on it resolves `uncertain`, later
    /// replies are discarded, its routes answer `unavailable` until a new
    /// generation serves, and no connection can bind to it any more (a
    /// pending [`Host::activate`] fails at once). Returns the fenced request
    /// IDs. Idempotent.
    pub fn fence_generation(&self, capability: &str, generation: u64) -> Vec<String> {
        let conn = {
            let mut state = lock(&self.inner.state);
            let Ok(g) = self.generation_mut(&mut state, capability, generation) else {
                return Vec::new();
            };
            g.fenced = true;
            g.connected.take();
            g.conn.clone()
        };
        self.inner.config.leases.fence(capability, generation);
        match conn {
            Some(c) => {
                let fenced = c.lost();
                if !fenced.is_empty() {
                    warn!(capability, generation, ?fenced, "generation fenced; outstanding requests are uncertain");
                }
                fenced
            }
            None => Vec::new(),
        }
    }

    fn generation_mut<'a>(&self, state: &'a mut State, capability: &str, generation: u64) -> Result<&'a mut Generation, FaultError> {
        state
            .capabilities
            .get_mut(capability)
            .and_then(|c| c.generations.get_mut(&generation))
            .ok_or_else(|| FaultError::new(Fault::NotFound, format!("{capability} generation {generation}")))
    }

    fn set_phase(&self, capability: &str, generation: u64, phase: GenerationPhase) {
        if let Ok(g) = self.generation_mut(&mut lock(&self.inner.state), capability, generation) {
            g.phase = phase;
        }
    }

    /// Lifecycle state changes from now on. A receiver that falls more
    /// than 256 changes behind loses the oldest (`Lagged`).
    pub fn state_changes(&self) -> tokio::sync::broadcast::Receiver<StateChange> {
        self.inner.state_changes.subscribe()
    }

    fn state_changed(&self, capability: &str, generation: u64, state: &'static str) {
        let _ = self.inner.state_changes.send(StateChange { capability: capability.to_string(), generation, state });
    }

    fn conn_of(&self, capability: &str, generation: u64) -> Result<Arc<Conn>, FaultError> {
        let mut state = lock(&self.inner.state);
        self.generation_mut(&mut state, capability, generation)?
            .conn
            .clone()
            .ok_or_else(|| FaultError::new(Fault::Unavailable, format!("{capability} generation {generation} is not connected")))
    }

    /// Publish a core event on a topic in the core's table.
    pub fn publish_core(&self, topic: &str, major: u32, data: Map<String, Value>) -> Result<(), FaultError> {
        let t = TopicRef {
            topic: topic.into(),
            major,
        };
        if !self.inner.config.core.topics.contains(&t) {
            return Err(FaultError::new(Fault::Denied, format!("{topic}/{major} is not a core topic")));
        }
        self.inner.bus_publish(Publisher::Core(CoreLiteral), topic, major, data);
        Ok(())
    }

    /// Subscribe a core component. Each local subscriber has its own bounded
    /// queue and receives every matching event.
    pub fn subscribe_local(&self, subscription: TopicRef, capacity: usize) -> mpsc::Receiver<LocalEvent> {
        let (tx, rx) = mpsc::channel(capacity.max(1));
        lock(&self.inner.bus.local).push(LocalSubscriber {
            subscription,
            tx,
            seq: 0,
            dropped: 0,
        });
        rx
    }

    /// The principal's session ended or its credential was revoked: close
    /// every WebSocket opened under it with 1008, which ends the authority
    /// `on_behalf_of` could copy from it. Returns how many were closed.
    pub fn revoke_session(&self, session: &SessionId) -> usize {
        let conns: Vec<Arc<Conn>> = lock(&self.inner.state)
            .capabilities
            .values()
            .flat_map(|c| c.generations.values().filter_map(|g| g.conn.clone()))
            .collect();
        conns.iter().map(|c| c.revoke_session(session)).sum()
    }

    /// Verify a stored manifest again (on reopen): the earlier result does
    /// not survive a policy, registry or trust change.
    pub fn reverify(&self, doc: &ManifestDocument) -> Result<(), HostError> {
        self.inner.verifier.verify(doc)?;
        Ok(())
    }

    /// Whether `method path` resolves to one of the core's reserved routes.
    pub fn is_core_route(&self, method: Method, path: &str) -> bool {
        let rules = &self.inner.config.rules;
        let state = lock(&self.inner.state);
        let mut candidates: Vec<(bool, RouteShape<'_>)> = self
            .inner
            .config
            .core
            .reserved_routes
            .iter()
            .map(|r| (true, r.shape()))
            .collect();
        let manifests: Vec<Arc<Manifest>> = state
            .capabilities
            .values()
            .filter_map(|c| c.active_conn().map(|(_, _, m)| m))
            .collect();
        drop(state);
        for m in &manifests {
            candidates.extend(m.routes.iter().map(|r| (false, r.shape())));
        }
        matches!(resolve(&*rules.routes, candidates, method, path), Resolution::Route(true, _))
    }

    /// Who serves `method path`, as [`Host::http`] would resolve it now:
    /// the core, a capability's route (with whether its generation is
    /// connected), or no route. The edge asks before dispatch, for example
    /// to choose how to treat credentials.
    pub fn route_owner(&self, method: Method, path: &str) -> RouteLookup {
        self.route_owner_for(method, path, false)
    }

    /// [`Host::route_owner`] for a request that is (`upgrade`) or is not a
    /// WebSocket upgrade (ABI 1.1: an `http` and a `websocket` route may
    /// share a template).
    pub fn route_owner_for(&self, method: Method, path: &str, upgrade: bool) -> RouteLookup {
        match self.resolve_route(method, path, upgrade) {
            Resolved::NotFound => RouteLookup::NotFound,
            Resolved::MethodNotAllowed => RouteLookup::MethodNotAllowed,
            Resolved::Core { route, .. } => RouteLookup::Core { route },
            Resolved::Capability { capability, generation, manifest, index, conn } => RouteLookup::Capability(RouteOwner {
                capability,
                generation,
                route: manifest.routes[index].clone(),
                connected: conn.is_some(),
            }),
        }
    }

    fn resolve_route(&self, method: Method, path: &str, upgrade: bool) -> Resolved {
        let rules = &self.inner.config.rules;
        #[derive(Clone)]
        enum Owner {
            Core(Option<String>),
            Capability(String, u64, usize),
        }
        // Routes of a serving generation stay in the table while its worker
        // is gone, so its requests get a typed `unavailable` (503), not 404.
        let snapshot: Vec<ServingEntry> = {
            let state = lock(&self.inner.state);
            state
                .capabilities
                .iter()
                .filter_map(|(id, c)| {
                    let a = c.active?;
                    let g = c.generations.get(&a)?;
                    // Not serving yet (a hand-off in progress) or gone:
                    // its routes answer unavailable.
                    let conn = g
                        .conn
                        .clone()
                        .filter(|conn| !conn.closed.load(Ordering::SeqCst) && g.phase == GenerationPhase::Serving);
                    Some((id.clone(), a, g.manifest.clone(), conn))
                })
                .collect()
        };
        let core_routes = &self.inner.config.core.reserved_routes;
        let mut candidates: Vec<(Owner, RouteShape<'_>)> = core_routes
            .iter()
            .map(|r| (Owner::Core(r.id.clone()), r.shape()))
            .collect();
        for (id, g, m, _) in &snapshot {
            for (i, r) in m.routes.iter().enumerate() {
                candidates.push((Owner::Capability(id.clone(), *g, i), r.shape()));
            }
        }
        let owner = match crate::routes::resolve_request(&*rules.routes, candidates, method, path, upgrade) {
            Resolution::NotFound => return Resolved::NotFound,
            Resolution::MethodNotAllowed => return Resolved::MethodNotAllowed,
            Resolution::Route(Owner::Core(route), params) => return Resolved::Core { route, params },
            Resolution::Route(Owner::Capability(id, g, i), _) => (id, g, i),
        };
        match snapshot.into_iter().find(|(id, g, _, _)| *id == owner.0 && *g == owner.1) {
            Some((capability, generation, manifest, conn)) => Resolved::Capability {
                capability,
                generation,
                manifest,
                index: owner.2,
                conn,
            },
            None => Resolved::NotFound,
        }
    }

    /// Dispatch one edge request.
    pub async fn http(&self, call: HttpCall) -> HttpOutcome {
        let rules = &self.inner.config.rules;
        let resolved = self.resolve_route(call.method, &call.path, call.upgrade);
        let (capability, generation, manifest, conn, index) = match resolved {
            Resolved::NotFound => return HttpOutcome::NotFound,
            Resolved::MethodNotAllowed => return HttpOutcome::MethodNotAllowed,
            Resolved::Core { route, params } => return HttpOutcome::Core { route, params },
            Resolved::Capability { conn: None, .. } => return HttpOutcome::Fault(Fault::Unavailable),
            Resolved::Capability {
                capability,
                generation,
                manifest,
                conn: Some(conn),
                index,
            } => (capability, generation, manifest, conn, index),
        };
        let _ = capability;
        let route = manifest.routes[index].clone();
        // Body framing (revision 4 item 4): 400 or 413 before dispatch.
        match crate::wire::edge_request_body(&call.headers, route.max_body_bytes) {
            Some(400) => return HttpOutcome::BadRequest,
            Some(_) => return HttpOutcome::PayloadTooLarge,
            None => {}
        }
        let client_cert = call.client_cert.clone().filter(|_| route.client_cert.is_some());
        if route.client_cert == Some(crate::manifest::ClientCertMode::Required) && client_cert.is_none() {
            return HttpOutcome::Unauthenticated;
        }
        let mut context = match (&call.auth, route.is_unauthenticated()) {
            // ABI 1.4: the optional browser session, never an edge status.
            (_, true) if route.optional_session() && conn.minor >= 4 => match &self.inner.config.session_store {
                Some(store) => crate::edge_rules::edge_optional_session(&route, &call.headers, &**store),
                None => crate::edge_rules::edge_optional_session(&route, &call.headers, &NoSessions),
            },
            (_, true) => HttpContext::anonymous(),
            (None, false) => return HttpOutcome::Unauthenticated,
            // A credential of a kind the route does not list is 401.
            (Some(auth), false) if !route.accepts(auth.principal.kind) => return HttpOutcome::Unauthenticated,
            (Some(auth), false) => {
                let mut c = HttpContext::authenticated(auth.principal.clone(), auth.scopes.clone(), auth.session.clone());
                c.auth_method = auth.auth_method;
                c
            }
        };
        context.client_cert = client_cert;
        // ABI 1.2 credential route: every declared source is removed from
        // the forwarded headers and query. Below 1.6 the first present one
        // becomes context.credential; on 1.6 every present source is also
        // in context.credentials in declaration order, with credential
        // equal to the first entry. Never logged.
        let mut call = call;
        if route.credential.is_some() {
            let (mut credentials, headers, query) =
                crate::edge_rules::edge_credentials(&route, &call.headers, &call.query);
            call.headers = headers;
            call.query = query;
            if conn.minor >= 6 {
                if !credentials.is_empty() {
                    context.credential = Some(credentials[0].clone());
                    context.credentials = Some(credentials);
                }
            } else {
                context.credential = credentials.drain(..).next();
            }
        }
        // A connection never carries a field of a newer minor.
        let context = context.for_minor(conn.minor);
        // The same check the capability end repeats (scope hierarchy,
        // credential list and its ABI).
        if let Err(f) = crate::protocol::check_context_at(&route, &context, rules.scopes, Some(conn.minor)) {
            return HttpOutcome::Fault(f.fault);
        }
        if let (Some(len), Some(max)) = (call.content_length, route.max_body_bytes) {
            if len > max {
                return HttpOutcome::PayloadTooLarge;
            }
        }
        let request_id = match &call.request_id {
            Some(r) if crate::naming::valid_request_id(r) => r.clone(),
            _ => self.inner.ids.next(),
        };
        self.forward_http(conn, generation, route, context, request_id, call).await
    }

    async fn forward_http(
        &self,
        conn: Arc<Conn>,
        generation: u64,
        route: Route,
        context: HttpContext,
        request_id: String,
        call: HttpCall,
    ) -> HttpOutcome {
        // Client headers an edge forward passes to the node.
        let node_headers: Vec<(String, String)> = call
            .headers
            .iter()
            .filter(|(n, _)| matches!(n.as_str(), "range" | "if-none-match" | "if-modified-since" | "if-range" | "accept"))
            .cloned()
            .collect();
        let mut headers = edge_request_headers(call.headers);
        let (body_b64, stream_body) = match call.body {
            CallBody::Empty => (None, None),
            CallBody::Bytes(b) if b.len() <= INLINE_BODY_BYTES => (Some(crate::wire::b64_encode(&b)), None),
            CallBody::Bytes(b) => {
                let (tx, rx) = mpsc::channel(1);
                let _ = tx.try_send(Ok(b));
                (None, Some(rx))
            }
            CallBody::Stream(rx) => (None, Some(rx)),
        };
        // A forwarded request carries at most one content-length, and one
        // that matches its inline body.
        if let Some(b) = &body_b64 {
            if headers.iter().any(|(n, _)| n == "content-length") {
                let len = crate::wire::b64_decode(b).map(|d| d.len()).unwrap_or(0);
                headers.retain(|(n, _)| n != "content-length");
                headers.push(("content-length".into(), len.to_string()));
            }
        } else if stream_body.is_none() {
            headers.retain(|(n, v)| n != "content-length" || v.trim_start_matches('0').is_empty());
        }
        let timeout_ms = route.timeout_ms();
        // Capture the scope before moving the raw request into the worker envelope.
        let media_path = crate::edge_rules::media_cookie_path(&conn.binding.capability, &route.id, call.method, &call.path)
            .map(str::to_owned);
        let env = RequestEnvelope::new(
            request_id.clone(),
            Request::Http(HttpPayload {
                route: route.id.clone(),
                method: call.method,
                path: call.path,
                query: Some(if self.inner.config.legacy_passthrough.contains(&conn.binding.capability) {
                    call.query
                } else {
                    edge_query(&call.query, route.kind)
                }),
                headers,
                body_b64,
                streamed: stream_body.as_ref().map(|_| true),
                timeout_ms,
                context: context.clone(),
            }),
        );
        lock(&conn.authority).insert(
            request_id.clone(),
            InflightAuthority {
                operation: Operation::Http,
                generation,
                websocket: None,
                answered: false,
                principal: context.principal.clone(),
                scopes: context.scopes.clone(),
                session: context.session.clone(),
                auth_method: context.auth_method,
                deadline_ms: Some(now_ms() + timeout_ms),
            },
        );
        // Open the response side before the capability can answer.
        let stream_kind = if route.kind == RouteKind::Websocket { StreamKind::Websocket } else { StreamKind::Http };
        let response_stream = conn.open_feed(&request_id, stream_kind);
        if route.kind == RouteKind::Websocket {
            let limit = if conn.minor >= 1 { route.max_message_bytes() } else { crate::wire::WEBSOCKET_MESSAGE_BYTES };
            lock(&conn.assemblers).insert(request_id.clone(), MessageAssembler::new(limit));
        }
        let sent = if call.method == Method::Head { Sent::HttpHead } else { Sent::Http(route.kind) };
        let (tx, rx) = oneshot::channel();
        lock(&conn.proto).outstanding.insert(request_id.clone(), sent.clone());
        conn.waiters.insert(&request_id, sent, Waiter::Result(tx));
        if conn.writer.request(&env).await.is_err() {
            conn.forget(&request_id);
            conn.close_feed(&request_id);
            return HttpOutcome::Fault(Fault::Unavailable);
        }
        let (answered_tx, answered_rx) = watch::channel(None::<u16>);
        if let Some(body) = stream_body {
            let conn = conn.clone();
            let stream = request_id.clone();
            let limit = route.max_body_bytes;
            crate::spawn_named("ozma-capability-request-body", async move {
                pump_request_body(conn, stream, body, limit, timeout_ms, answered_rx).await;
            });
        }
        let result = match tokio::time::timeout(Duration::from_millis(timeout_ms), rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err(Fault::Uncertain.into()),
            Err(_) => {
                conn.forget(&request_id);
                Err(Fault::Uncertain.into())
            }
        };
        // A body still being sent ends now (a finished pump ignores this).
        let _ = answered_tx.send(Some(crate::wire::answered_body_close(&result)));
        let upgraded = matches!(&result, Ok(v) if v.get("status") == Some(&Value::from(101)));
        if upgraded {
            // The socket's authority stays nameable until its first close.
            if let Some(a) = lock(&conn.authority).get_mut(&request_id) {
                a.websocket = Some(true);
            }
        } else {
            lock(&conn.authority).remove(&request_id);
        }
        let value = match result {
            Ok(v) => v,
            Err(f) => {
                conn.close_feed(&request_id);
                return match f.code {
                    Some(code) => HttpOutcome::Coded(f.fault, code),
                    None => HttpOutcome::Fault(f.fault),
                };
            }
        };
        let Ok(result) = serde_json::from_value::<HttpResult>(value) else {
            conn.close_feed(&request_id);
            return HttpOutcome::Fault(Fault::BackendUnavailable);
        };
        let mut result = result;
        // Revision 5: a result to a forwarded HEAD has no body; its one
        // content-length is the length a GET would return.
        let head_length = if call.method == Method::Head {
            if result.streamed == Some(true) || result.body_b64.as_deref().is_some_and(|b| !b.is_empty()) {
                conn.close_feed(&request_id);
                return HttpOutcome::Fault(Fault::BackendUnavailable);
            }
            match crate::wire::check_body_headers(&result.headers, None, false) {
                Ok(_) | Err(_) => result
                    .headers
                    .iter()
                    .filter(|(n, _)| n.eq_ignore_ascii_case("content-length"))
                    .map(|(_, v)| v.clone())
                    .next()
                    .filter(|v| crate::wire::parse_content_length(v).is_some()),
            }
        } else {
            None
        };
        // ABI 1.2 edge forward: the answer names a node handle and path.
        let forward = (result.status != 101)
            .then(|| {
                let get = |name: &str| result.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.clone());
                Some((get("ozma-node-forward")?, get("ozma-node-path")?))
            })
            .flatten();
        if let Some((handle, node_path)) = forward {
            conn.close_feed(&request_id);
            lock(&conn.assemblers).remove(&request_id);
            let request = NodeForwardRequest {
                capability: conn.binding.capability.clone(),
                generation,
                request_id: request_id.clone(),
                handle,
                path: node_path,
                method: call.method,
                headers: node_headers,
                timeout_ms,
            };
            return self.edge_forward(&route, request).await;
        }
        if result.status != 101 {
            // What the edge forwards to the client (revision 4 item 16).
            let capability = &conn.binding.capability;
            let raw = std::mem::take(&mut result.headers);
            // The edge sets its own content-length: from the body when it
            // is inline, from the (checked) declared length when streamed,
            // which the stream must then deliver exactly.
            let declared = (result.streamed == Some(true))
                .then(|| crate::wire::check_body_headers(&raw, None, true).ok().flatten())
                .flatten();
            let cookies: Vec<(String, String)> = if capability != "media" && self.inner.config.legacy_passthrough.contains(capability) {
                raw.iter().filter(|(n, _)| n.eq_ignore_ascii_case("set-cookie")).cloned().collect()
            } else {
                Vec::new()
            };
            result.headers = filter_response_headers(
                capability,
                &route.id,
                media_path.as_deref(),
                raw,
                &self.inner.config.route_policy,
                self.inner.config.plain_http,
                unix_now(),
            );
            if !cookies.is_empty() {
                result.headers.retain(|(n, _)| !n.eq_ignore_ascii_case("set-cookie"));
                result.headers.extend(cookies);
            }
            if let Some(n) = declared {
                result.headers.push(("content-length".into(), n.to_string()));
            }
            if let Some(n) = head_length {
                result.headers.push(("content-length".into(), n));
            }
        }
        if result.status == 101 {
            // Upgrades bypass HTTP response filtering and cannot issue tickets.
            if conn.binding.capability == "media" {
                result.headers.retain(|(n, _)| !n.eq_ignore_ascii_case("set-cookie"));
            }
            let (to_tx, to_rx) = mpsc::channel(conn.window);
            lock(&conn.websockets).insert(request_id.clone(), (context.session.clone(), to_tx.clone()));
            let pump_conn = conn.clone();
            let stream = request_id.clone();
            let max_message_bytes = route.max_message_bytes();
            crate::spawn_named("ozma-capability-ws-out", async move {
                pump_websocket(pump_conn, stream, to_rx, timeout_ms, max_message_bytes).await;
            });
            let max_message_bytes = if conn.minor >= 1 { route.max_message_bytes() } else { crate::wire::WEBSOCKET_MESSAGE_BYTES };
            return HttpOutcome::WebSocket(WsPipe {
                to_capability: to_tx,
                from_capability: response_stream,
                headers: result.headers,
                max_message_bytes,
            });
        }
        lock(&conn.assemblers).remove(&request_id);
        if result.streamed == Some(true) {
            return HttpOutcome::Response {
                status: result.status,
                headers: result.headers,
                body: ReplyBody::Stream(response_stream),
            };
        }
        conn.close_feed(&request_id);
        let body = match result.body_b64.as_deref().map(crate::wire::b64_decode) {
            Some(Ok(b)) => Bytes::from(b),
            Some(Err(_)) => return HttpOutcome::Fault(Fault::BackendUnavailable),
            None => Bytes::new(),
        };
        HttpOutcome::Response {
            status: result.status,
            headers: result.headers,
            body: ReplyBody::Bytes(body),
        }
    }
}

impl Host {
    /// Network grants as `register` carries them at `minor` (revision 5):
    /// a profile's destinations from local policy when the provider gave
    /// none, `enforcement` on every network grant at 1.2, and below 1.2
    /// neither `enforcement` nor a range.
    fn complete_grants(&self, manifest: &Manifest, grants: Vec<LeaseGrant>, minor: u32) -> Vec<LeaseGrant> {
        let policy = &self.inner.config.route_policy;
        grants
            .into_iter()
            .map(|mut g| {
                if g.kind == crate::manifest::LeaseKind::Network {
                    if g.egress.as_ref().is_none_or(Vec::is_empty) {
                        if let Some(lease) = manifest.resources.iter().find(|l| l.id == g.id) {
                            if let Ok(ds) = crate::set::resolve_egress(manifest, lease, policy) {
                                g.egress = Some(ds.iter().filter_map(crate::wire::EgressDestination::from_egress).collect());
                            }
                        }
                    }
                    g.enforcement = Some(self.inner.config.egress_enforcement);
                }
                g.for_minor(minor)
            })
            .collect()
    }

    /// Fetch and render an edge forward (ABI 1.2 `forward`, revision 6
    /// `pass_typed`): node errors are read up to 64 KiB to decide; the
    /// node's bytes otherwise stream to the client unchanged.
    async fn edge_forward(&self, route: &Route, request: NodeForwardRequest) -> HttpOutcome {
        use crate::edge_rules::{edge_forward, ForwardRendered, NodeAnswer, FORWARD_INSPECT_BYTES};
        let timeout_ms = request.timeout_ms;
        let fetched = match &self.inner.config.node_forwarder {
            Some(f) => match tokio::time::timeout(Duration::from_millis(timeout_ms), f.fetch(request)).await {
                Ok(r) => r,
                Err(_) => NodeFetch::Unreachable,
            },
            None => NodeFetch::Unreachable,
        };
        let (answer, prefix, rest) = match fetched {
            NodeFetch::Unreachable => (NodeAnswer::Unreachable, Vec::new(), None),
            NodeFetch::Response { status, headers, mut body } => {
                let mut prefix = Vec::new();
                let inspect = status >= 400 && status != 401 && status != 403;
                if inspect {
                    // Stop at the limit (one byte more tells an over-long body).
                    while prefix.len() <= FORWARD_INSPECT_BYTES {
                        match body.recv().await {
                            Some(Ok(b)) => prefix.extend_from_slice(&b),
                            Some(Err(())) => break,
                            None => break,
                        }
                    }
                }
                let answer = NodeAnswer::Response { status, headers, body: inspect.then(|| prefix.clone()) };
                (answer, prefix, Some(body))
            }
        };
        match edge_forward(route, &answer) {
            ForwardRendered::Edge { status, body } => HttpOutcome::Response {
                status,
                headers: crate::edge_rules::forward_edge_headers(route),
                body: ReplyBody::Bytes(Bytes::from(serde_json::to_vec(&body).unwrap_or_default())),
            },
            ForwardRendered::Node { status, headers } => {
                let Some(mut rest) = rest else { return HttpOutcome::Fault(Fault::BackendUnavailable) };
                let (tx, stream) = ChunkStream::channel(4);
                let ack = || crate::session::Ack::new(|| {});
                crate::spawn_named("ozma-capability-edge-forward", async move {
                    if !prefix.is_empty() && tx.send((Chunk::Data(Bytes::from(prefix)), ack())).await.is_err() {
                        return;
                    }
                    loop {
                        let chunk = match rest.recv().await {
                            Some(Ok(b)) => Chunk::Data(b),
                            Some(Err(())) => Chunk::Close(Some(CLOSE_ABORTED)),
                            None => Chunk::Close(None),
                        };
                        let last = matches!(chunk, Chunk::Close(_));
                        if tx.send((chunk, ack())).await.is_err() || last {
                            return;
                        }
                    }
                });
                HttpOutcome::Response { status, headers, body: ReplyBody::Stream(stream) }
            }
        }
    }
}

fn entry_generations(state: &State, capability: &str) -> Vec<u64> {
    state
        .capabilities
        .get(capability)
        .map(|c| {
            c.generations
                .iter()
                .filter(|(_, g)| g.phase != GenerationPhase::Unregistered)
                .map(|(g, _)| *g)
                .collect()
        })
        .unwrap_or_default()
}

/// The ID the core uses to forward a capability's call: stable for retries
/// of the same request, distinct from IDs the core generates.
fn forwarded_id(caller: &str, request_id: &str) -> String {
    let digest = Sha256::digest(format!("{caller}\0{request_id}").as_bytes());
    let hex: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
    format!("f-{hex}")
}

enum Plan {
    /// A core contract; the `on_behalf_of` request's deadline (now_ms clock).
    Core(Option<Delegated>, Option<u64>),
    /// A provider; the `on_behalf_of` request's deadline caps the call.
    Forward(Arc<Conn>, Option<Delegated>, Option<u64>),
    Publish,
}

/// A provider's streamed `rpc` result, relayed per hop to the caller once
/// the caller has the answer: the provider's chunks on the core's own
/// stream ID toward it, re-sent on the caller's request ID with the
/// caller's window and acknowledgements. Capped like late work: it must end
/// by the call's deadline plus the provider's `drain_timeout_ms`, then both
/// sides get `close` 1011.
struct Relay {
    /// The provider whose stream is relayed; `None` for a core method's
    /// own streamed result.
    provider: Option<Arc<Conn>>,
    stream: String,
    chunks: ChunkStream,
    until: Instant,
    ack_timeout_ms: u64,
}

impl Relay {
    async fn run(mut self, caller: Arc<Conn>, stream: String) {
        let out = StreamOut::new(&stream, caller.window, self.ack_timeout_ms);
        loop {
            let next = tokio::time::timeout_at(self.until, self.chunks.recv()).await;
            match next {
                Ok(Some(Chunk::Data(b))) => {
                    if out.send(&*caller, Chunk::Data(b)).await.is_err() {
                        // The caller abandoned: stop the provider's stream.
                        self.close_provider();
                        return;
                    }
                }
                Ok(Some(Chunk::Close(code))) => {
                    let _ = out.finish(&*caller, code).await;
                    return;
                }
                Ok(Some(_)) | Ok(None) => {
                    let _ = out.finish(&*caller, Some(CLOSE_ABORTED)).await;
                    return;
                }
                Err(_) => {
                    warn!(stream = %stream, "streamed rpc result passed its late-work limit; aborted");
                    self.close_provider();
                    let _ = out.finish(&*caller, Some(CLOSE_ABORTED)).await;
                    return;
                }
            }
        }
    }

    fn close_provider(&self) {
        if let Some(p) = &self.provider {
            p.close_feed(&self.stream);
        }
    }

    fn abort(self) {
        self.close_provider();
    }
}

/// Relay a streamed call's body from the caller to the provider, per hop.
async fn relay_body(
    provider: Arc<Conn>,
    stream: String,
    mut body: ChunkStream,
    ack_timeout_ms: u64,
    mut answered: watch::Receiver<Option<u16>>,
) {
    let out = StreamOut::new(&stream, provider.window, ack_timeout_ms);
    loop {
        let next = tokio::select! {
            next = body.recv() => next,
            _ = answered.changed() => {
                // Revision 5: answered early (resource_exhausted, an error):
                // close the provider's stream, then acknowledge and drop the
                // caller's frames until its close.
                let code = answered.borrow().unwrap_or(crate::streams::CLOSE_NORMAL);
                let _ = out.finish(&*provider, Some(code)).await;
                while let Some(chunk) = body.recv().await {
                    if matches!(chunk, Chunk::Close(_)) {
                        break;
                    }
                }
                return;
            }
        };
        match next {
            Some(Chunk::Data(b)) => {
                if out.send(&*provider, Chunk::Data(b)).await.is_err() {
                    return;
                }
            }
            Some(Chunk::Close(code)) => {
                let _ = out.finish(&*provider, code).await;
                return;
            }
            Some(_) | None => {
                let _ = out.finish(&*provider, Some(CLOSE_ABORTED)).await;
                return;
            }
        }
    }
}

async fn pump_request_body(
    conn: Arc<Conn>,
    stream: String,
    mut body: mpsc::Receiver<Result<Bytes, ()>>,
    limit: Option<u64>,
    ack_timeout_ms: u64,
    mut answered: watch::Receiver<Option<u16>>,
) {
    let out = StreamOut::new(&stream, conn.window, ack_timeout_ms);
    let mut sent: u64 = 0;
    loop {
        let next = tokio::select! {
            next = body.recv() => next,
            _ = answered.changed() => {
                // Revision 5: the request was answered while its body was
                // still being sent: stop, and close with 1000 (1009 after
                // the body-limit 413). The answer stands.
                let code = answered.borrow().unwrap_or(crate::streams::CLOSE_NORMAL);
                let _ = out.finish(&*conn, Some(code)).await;
                return;
            }
        };
        match next {
            Some(Ok(bytes)) => {
                for chunk in bytes.chunks(INLINE_BODY_BYTES) {
                    sent += chunk.len() as u64;
                    if out.send(&*conn, Chunk::Data(Bytes::copy_from_slice(chunk))).await.is_err() {
                        return;
                    }
                    if limit.is_some_and(|l| sent > l) {
                        // Forward no more body past max_body_bytes.
                        let _ = out.finish(&*conn, Some(CLOSE_TOO_BIG)).await;
                        return;
                    }
                }
            }
            Some(Err(())) => {
                let _ = out.finish(&*conn, Some(CLOSE_ABORTED)).await;
                return;
            }
            None => {
                let _ = out.finish(&*conn, None).await;
                return;
            }
        }
    }
}

async fn pump_websocket(conn: Arc<Conn>, stream: String, rx: mpsc::Receiver<WsMessage>, ack_timeout_ms: u64, max_message_bytes: u64) {
    pump_websocket_inner(&conn, &stream, rx, ack_timeout_ms, max_message_bytes).await;
    conn.websocket_closed(&stream);
}

/// Client messages toward the capability: one chunk up to 32 KiB, with ABI
/// 1.1 fragments up to the route's `max_message_bytes`; a larger message
/// closes the socket with 1009.
async fn pump_websocket_inner(
    conn: &Arc<Conn>,
    stream: &str,
    mut rx: mpsc::Receiver<WsMessage>,
    ack_timeout_ms: u64,
    max_message_bytes: u64,
) {
    let conn = conn.clone();
    let out = StreamOut::new(stream, conn.window, ack_timeout_ms);
    while let Some(message) = rx.recv().await {
        let chunk = match message {
            WsMessage::Text(t) => Chunk::Text(t),
            WsMessage::Binary(b) => Chunk::Binary(b),
            WsMessage::Close(code) => {
                // From the close's arrival at the core, the upgrade can no
                // longer be named.
                conn.websocket_closed(stream);
                let _ = out.finish(&*conn, Some(code.unwrap_or(1000))).await;
                return;
            }
        };
        match out.send_message(&*conn, chunk, max_message_bytes, conn.minor).await {
            Ok(true) => {}
            Ok(false) => {
                // Over max_message_bytes: the capability got close 1009;
                // the client gets it too.
                if let Some(tx) = lock(&conn.feeds).remove(stream) {
                    let _ = tx.try_send((Chunk::Close(Some(CLOSE_TOO_BIG)), Ack::new(|| {})));
                }
                lock(&conn.assemblers).remove(stream);
                return;
            }
            Err(_) => return,
        }
    }
    let _ = out.finish(&*conn, Some(1000)).await;
}

impl HostInner {
    fn bus_publish(&self, publisher: Publisher, topic: &str, major: u32, data: Map<String, Value>) {
        let t = TopicRef {
            topic: topic.into(),
            major,
        };
        let topics = &*self.config.rules.topics;
        let event = BusEvent {
            publisher: publisher.clone(),
            topic: topic.into(),
            major,
            data: data.clone(),
        };
        // Fan out: every subscribing capability gets its own copy. A
        // subscriber that is loaded but not serving right now (a hand-off,
        // a restart) keeps the event in its bounded queue.
        let targets: Vec<String> = lock(&self.state)
            .capabilities
            .iter()
            .filter_map(|(id, c)| {
                let m = c.loaded()?;
                m.events.subscribe.iter().any(|s| topics.matches(s, &t)).then(|| id.clone())
            })
            .collect();
        let subscribers = lock(&self.bus.subscribers);
        for id in targets {
            if let Some(sub) = subscribers.get(&id) {
                let mut q = lock(&sub.queue);
                if q.events.len() >= self.config.event_queue.max(1) {
                    q.events.pop_front();
                    q.dropped += 1;
                }
                q.events.push_back(event.clone());
                drop(q);
                sub.notify.notify_one();
            }
        }
        drop(subscribers);
        let mut local = lock(&self.bus.local);
        local.retain(|l| !l.tx.is_closed());
        for l in local.iter_mut() {
            if topics.matches(&l.subscription, &t) {
                let context = EventContext {
                    publisher: publisher.clone(),
                    seq: l.seq,
                    dropped: (l.dropped > 0).then_some(l.dropped),
                };
                if l.tx
                    .try_send(LocalEvent {
                        topic: topic.into(),
                        major,
                        data: data.clone(),
                        context,
                    })
                    .is_err()
                {
                    // Counted, and reported in `dropped` on the next delivery.
                    l.dropped += 1;
                    warn!(topic, "local event subscriber full; event dropped");
                } else {
                    l.seq += 1;
                    l.dropped = 0;
                }
            }
        }
    }

    fn ensure_subscriber(&self, capability: &str, host: Host) {
        let mut subs = lock(&self.bus.subscribers);
        if subs.contains_key(capability) {
            return;
        }
        let sub = Arc::new(Subscriber {
            queue: Mutex::new(SubscriberQueue::default()),
            notify: Notify::new(),
        });
        subs.insert(capability.to_string(), sub.clone());
        let capability = capability.to_string();
        crate::spawn_named(&format!("ozma-capability-events-{capability}"), async move {
            deliver_events(host, capability, sub).await;
        });
    }
}

/// One delivery task per subscribing capability: ordered, acknowledged,
/// with `seq` and `dropped` per subscriber. Every lost event counts in the
/// next delivery's `dropped`: queue overflow, a delivery that failed (a
/// fault, its deadline, a lost connection), or one the subscriber refused.
/// While the subscriber is loaded but not serving, events wait in the
/// queue (whose overflow counts).
async fn deliver_events(host: Host, capability: String, sub: Arc<Subscriber>) {
    loop {
        let serving = host.inner.serving_changed.notified();
        let conn = lock(&host.inner.state)
            .capabilities
            .get(&capability)
            .and_then(CapabilityEntry::active_conn);
        let Some((_, conn, _)) = conn else {
            if !lock(&host.inner.bus.subscribers).contains_key(&capability) {
                return;
            }
            // Not serving: wait until something serves (or poll, in case
            // the capability was unloaded).
            let _ = tokio::time::timeout(Duration::from_millis(250), serving).await;
            continue;
        };
        let next = {
            let mut q = lock(&sub.queue);
            q.events.pop_front().map(|e| {
                let seq = q.seq;
                q.seq += 1;
                let dropped = std::mem::take(&mut q.dropped);
                (e, seq, dropped)
            })
        };
        let Some((event, seq, dropped)) = next else {
            if !lock(&host.inner.bus.subscribers).contains_key(&capability) {
                return;
            }
            sub.notify.notified().await;
            continue;
        };
        let env = RequestEnvelope::new(
            host.inner.ids.next(),
            Request::Event(EventPayload {
                topic: event.topic.clone(),
                major: event.major,
                data: event.data,
                context: Some(EventContext {
                    publisher: event.publisher,
                    seq,
                    dropped: (dropped > 0).then_some(dropped),
                }),
                timeout_ms: Some(EVENT_TIMEOUT_MS),
            }),
        );
        if let Err(f) = conn.call(env, Sent::Event, EVENT_TIMEOUT_MS).await {
            debug!(%capability, topic = %event.topic, ?f, "event delivery failed; counted in dropped");
            let mut q = lock(&sub.queue);
            // The lost event, plus what its delivery would have reported.
            q.dropped += 1 + dropped;
        }
    }
}

/// A serving generation in the route snapshot: capability, generation,
/// manifest and its live connection, if any.
type ServingEntry = (String, u64, Arc<Manifest>, Option<Arc<Conn>>);

enum Resolved {
    NotFound,
    MethodNotAllowed,
    Core {
        route: Option<String>,
        params: crate::routes::Params,
    },
    Capability {
        capability: String,
        generation: u64,
        manifest: Arc<Manifest>,
        index: usize,
        conn: Option<Arc<Conn>>,
    },
}

/// The owner of a route ([`Host::route_owner`]).
#[derive(Debug, Clone)]
pub struct RouteOwner {
    pub capability: String,
    pub generation: u64,
    pub route: crate::manifest::Route,
    /// Whether the generation's connection is open (otherwise its routes
    /// answer `unavailable`).
    pub connected: bool,
}

/// [`Host::route_owner`]'s answer. (A route is large since ABI 1.2's
/// `forward`; the lookup is per request and short-lived, so it stays
/// unboxed and the API unchanged.)
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum RouteLookup {
    Core { route: Option<String> },
    Capability(RouteOwner),
    MethodNotAllowed,
    NotFound,
}

/// An open WebSocket: its session and the sender toward the capability.
type OpenWebSocket = (Option<SessionId>, mpsc::Sender<WsMessage>);

/// The core end of one generation's connection.
pub struct Conn {
    /// Set once when the connection closes (lost, fenced or unregistered).
    closed_tx: watch::Sender<bool>,
    binding: Binding,
    manifest: Arc<Manifest>,
    /// The negotiated contract minor.
    minor: u32,
    writer: Writer,
    proto: Mutex<CoreConnection>,
    waiters: Outstanding,
    feeds: Mutex<HashMap<String, mpsc::Sender<(Chunk, Ack)>>>,
    /// WebSocket messages from the capability being reassembled (ABI 1.1
    /// fragments), per stream.
    assemblers: Mutex<HashMap<String, MessageAssembler>>,
    /// Requests the core has in flight to this generation, for on_behalf_of.
    authority: Mutex<HashMap<String, InflightAuthority>>,
    /// Open WebSockets: session and the sender toward the capability.
    websockets: Mutex<HashMap<String, OpenWebSocket>>,
    closed: AtomicBool,
    window: usize,
}

impl StreamPort for Conn {
    fn next_id(&self) -> String {
        // Stream frames use the host's generator through the binding prefix.
        format!("s{}-{}", self.binding.generation, crate::session::random_token(8))
    }

    fn writer(&self) -> &Writer {
        &self.writer
    }

    fn register(&self, request_id: &str, waiter: Waiter) {
        lock(&self.proto).outstanding.insert(request_id.to_string(), Sent::Stream);
        self.waiters.insert(request_id, Sent::Stream, waiter);
    }

    fn unregister(&self, request_id: &str) {
        self.forget(request_id);
    }
}

impl Conn {
    fn forget(&self, request_id: &str) {
        lock(&self.proto).outstanding.remove(request_id);
        self.waiters.forget(request_id);
    }

    async fn call(&self, env: RequestEnvelope, sent: Sent, timeout_ms: u64) -> WireResult {
        let (tx, rx) = oneshot::channel();
        lock(&self.proto).outstanding.insert(env.request_id.clone(), sent.clone());
        self.waiters.insert(&env.request_id, sent, Waiter::Result(tx));
        if self.writer.request(&env).await.is_err() {
            self.forget(&env.request_id);
            return Err(Fault::Unavailable.into());
        }
        match tokio::time::timeout(Duration::from_millis(timeout_ms), rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err(Fault::Uncertain.into()),
            Err(_) => {
                self.forget(&env.request_id);
                Err(Fault::Uncertain.into())
            }
        }
    }

    fn open_feed(self: &Arc<Self>, stream: &str, kind: StreamKind) -> ChunkStream {
        let (tx, mut rx) = ChunkStream::channel(self.window);
        if kind == StreamKind::Http {
            let conn = Arc::downgrade(self);
            let sender = tx.downgrade();
            let id = stream.to_owned();
            rx.on_drop(move || {
                let (Some(conn), Some(sender)) = (conn.upgrade(), sender.upgrade()) else { return };
                // A completed response can outlive its ID. Only close this
                // channel's registration, never a later exchange or peer.
                let mut feeds = lock(&conn.feeds);
                if feeds.get(&id).is_some_and(|tx| tx.same_channel(&sender)) {
                    lock(&conn.proto).streams.close(&id);
                    feeds.remove(&id);
                }
            });
        }
        {
            let mut proto = lock(&self.proto);
            proto.streams.open(stream);
            proto.streams.set_kind(stream, kind);
        }
        lock(&self.feeds).insert(stream.to_string(), tx);
        rx
    }

    /// A feed for a stream the protocol state already opened (a streamed
    /// call's body).
    fn attach_feed(&self, stream: &str) -> ChunkStream {
        let (tx, rx) = ChunkStream::channel(self.window);
        lock(&self.feeds).insert(stream.to_string(), tx);
        rx
    }

    /// Acknowledge and drop the rest of a stream (a refused or replayed
    /// streamed call).
    fn drop_feed(&self, stream: &str) {
        lock(&self.feeds).remove(stream);
        lock(&self.proto).streams.drop_stream(stream);
    }

    fn close_feed(&self, stream: &str) {
        lock(&self.proto).streams.close(stream);
        lock(&self.feeds).remove(stream);
        lock(&self.assemblers).remove(stream);
    }

    fn feed(self: &Arc<Self>, request_id: &str, p: &crate::wire::StreamPayload, http_data: bool) {
        // WebSocket messages from the capability: reassemble fragments.
        let assembled = {
            let mut asm = lock(&self.assemblers);
            match asm.get_mut(&p.stream) {
                Some(a) => {
                    let data = match p.data_b64.as_deref().map(crate::wire::b64_decode).transpose() {
                        Ok(d) => d.unwrap_or_default(),
                        Err(f) => {
                            self.writer.respond_soon(request_id, Err(f.fault.into()));
                            return;
                        }
                    };
                    match a.feed(p.chunk, &data, p.continues()) {
                        Ok(r) => Some(r),
                        Err(f) => {
                            self.writer.respond_soon(request_id, Err(f.fault.into()));
                            return;
                        }
                    }
                }
                None => None,
            }
        };
        let chunk = match assembled {
            None => match Chunk::from_payload(p) {
                Ok(c) => c,
                Err(f) => {
                    self.writer.respond_soon(request_id, Err(f.fault.into()));
                    return;
                }
            },
            Some(Assembled::Fragment) => {
                // Consumed into the message being reassembled.
                lock(&self.proto).streams.consumed(&p.stream);
                self.writer.respond_soon(request_id, ack_value());
                return;
            }
            Some(Assembled::Message(ChunkKind::Text, bytes)) => match String::from_utf8(bytes.to_vec()) {
                Ok(t) => Chunk::Text(t),
                Err(_) => {
                    self.writer.respond_soon(request_id, Err(Fault::InvalidRequest.into()));
                    return;
                }
            },
            Some(Assembled::Message(_, bytes)) => Chunk::Binary(bytes),
            Some(Assembled::TooBig) => {
                // Past max_message_bytes: close the socket with 1009 both ways.
                lock(&self.assemblers).remove(&p.stream);
                if let Some((_, to_capability)) = lock(&self.websockets).get(&p.stream).cloned() {
                    let _ = to_capability.try_send(WsMessage::Close(Some(CLOSE_TOO_BIG)));
                }
                Chunk::Close(Some(CLOSE_TOO_BIG))
            }
            Some(Assembled::Discarded | Assembled::Closed) => Chunk::Close(p.close_code),
        };
        let me = self.clone();
        let stream = p.stream.clone();
        let rid = request_id.to_string();
        let closing = matches!(chunk, Chunk::Close(_));
        let mut feeds = lock(&self.feeds);
        let ack = Ack::on_release(move |consumed| {
            if http_data && !consumed {
                me.writer.respond_soon(&rid, Err(Fault::NotFound.into()));
            } else {
                lock(&me.proto).streams.consumed(&stream);
                me.writer.respond_soon(&rid, ack_value());
            }
        });
        if let Some(tx) = feeds.get(&p.stream) {
            if tx.try_send((chunk, ack)).is_err() {
                warn!(stream = %p.stream, "response stream overflow");
            }
        }
        if closing {
            feeds.remove(&p.stream);
            drop(feeds);
            lock(&self.assemblers).remove(&p.stream);
            self.websocket_closed(&p.stream);
        }
    }

    /// From the first close in either direction, a WebSocket upgrade can no
    /// longer be named by `on_behalf_of`.
    fn websocket_closed(&self, stream: &str) {
        if lock(&self.websockets).remove(stream).is_some() {
            lock(&self.authority).remove(stream);
        }
    }

    /// Close every WebSocket opened under `session` with 1008, both ways.
    fn revoke_session(&self, session: &SessionId) -> usize {
        let streams: Vec<(String, mpsc::Sender<WsMessage>)> = lock(&self.websockets)
            .iter()
            .filter(|(_, (s, _))| s.as_ref() == Some(session))
            .map(|(k, (_, tx))| (k.clone(), tx.clone()))
            .collect();
        for (stream, to_capability) in &streams {
            if let Some(tx) = lock(&self.feeds).remove(stream) {
                let _ = tx.try_send((Chunk::Close(Some(CLOSE_POLICY)), Ack::new(|| {})));
            }
            let _ = to_capability.try_send(WsMessage::Close(Some(CLOSE_POLICY)));
            self.websocket_closed(stream);
        }
        streams.len()
    }

    /// Resolve everything outstanding on this generation as `uncertain`;
    /// later replies are discarded. Returns the request IDs fenced.
    fn fence(&self) -> Vec<String> {
        lock(&self.proto).outstanding.clear();
        lock(&self.feeds).clear();
        lock(&self.assemblers).clear();
        self.waiters.fail_all(Fault::Uncertain)
    }

    /// Revoke: close the connection; any later frame closes it.
    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        lock(&self.proto).closed = true;
        self.writer.close();
        self.closed_tx.send_replace(true);
    }

    fn lost(&self) -> Vec<String> {
        let fenced = self.fence();
        self.close();
        fenced
    }
}
