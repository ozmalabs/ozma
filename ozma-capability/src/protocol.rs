// SPDX-License-Identifier: AGPL-3.0-only
//! Frame classification at each end of one connection, without I/O.
//!
//! [`CoreConnection`] is what the core applies to frames from a capability
//! process: `hello` first, launch-handle binding, ABI negotiation, sender
//! rules, refusal of capability-supplied context, `requires` and
//! `events.publish` checks, stream order and window, and response checking
//! against what the core sent. [`check_core_request`] is what a capability
//! end applies to frames from the core. Both async transports and the
//! conformance vectors run through these functions.

use std::collections::HashMap;
use std::sync::Arc;

use crate::fault::{Fault, FaultError};
use crate::context::HttpContext;
use crate::manifest::{Abi, Manifest, Method, Route};
use crate::routes::RouteMatcher;
use crate::scopes::ScopeRule;
use crate::topics::TopicMatcher;
use crate::streams::{Disposition, StreamKind, StreamReceiver};
use crate::wire::{
    check_abi, checked_response, parse_request, split_frame, CoreReceipts, Envelope, FrameError,
    HelloPayload, HelloResult, Operation, ReadmitPhase, Request, RequestEnvelope, Sender, Sent,
    WireResult, MAX_FRAME_BYTES,
};

/// A launch handle's binding: one capability and generation.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Binding {
    pub capability: String,
    pub generation: u64,
}

/// ABI negotiation: same major, and a minor no newer than the core's.
pub fn negotiate(core: Abi, offered: Abi) -> Result<Abi, FaultError> {
    if offered.major != core.major {
        return Err(FaultError::new(
            Fault::Unsupported,
            format!("contract major {} is not {}", offered.major, core.major),
        ));
    }
    if offered.minor > core.minor {
        return Err(FaultError::new(
            Fault::Unsupported,
            format!("contract minor {} is newer than {}", offered.minor, core.minor),
        ));
    }
    Ok(offered)
}

/// A capability's `rpc` must name a contract in its `requires` and, if the
/// requirement lists methods, one of them.
pub fn check_call(manifest: &Manifest, contract: &str, major: u32, method: &str) -> Result<(), FaultError> {
    let Some(r) = manifest.requirement(contract, major) else {
        return Err(FaultError::new(
            Fault::Denied,
            format!("{} does not require {contract}/{major}", manifest.id),
        ));
    };
    if !r.allows_method(method) {
        return Err(FaultError::new(
            Fault::Denied,
            format!("{method} is not in requires methods of {contract}"),
        ));
    }
    Ok(())
}

/// Sender and authority rules for a request from `sender`.
pub fn check_sender(env: &RequestEnvelope, sender: Sender) -> Result<(), FaultError> {
    let op = env.operation();
    if !op.sent_by(sender) {
        return Err(FaultError::new(
            Fault::InvalidRequest,
            format!("{sender:?} may not send {}", op.as_str()),
        ));
    }
    let has_context = env.payload.get("context").is_some();
    if sender == Sender::Capability && has_context {
        return Err(FaultError::new(
            Fault::Denied,
            "authority comes from the core, not from capability payloads",
        ));
    }
    if sender == Sender::Core && matches!(op, Operation::Rpc | Operation::Event) && !has_context {
        return Err(FaultError::new(
            Fault::InvalidRequest,
            format!("core {} must carry its context", op.as_str()),
        ));
    }
    Ok(())
}

/// What the core received on a connection.
#[derive(Debug, Clone, PartialEq)]
pub enum Received {
    /// `hello` accepted: reply with `result`; the connection is bound.
    Hello(Box<HelloAccepted>),
    /// A request from the bound capability, checked.
    Request(Box<RequestEnvelope>),
    /// A response to a request the core sent, checked against it.
    Response {
        request_id: String,
        sent: Sent,
        result: WireResult,
        /// The response was invalid; `result` is `backend_unavailable`.
        invalid: bool,
    },
    /// Drop without a reply.
    Discard,
}

/// An accepted `hello`.
#[derive(Debug, Clone, PartialEq)]
pub struct HelloAccepted {
    pub request_id: String,
    pub result: HelloResult,
    pub binding: Binding,
    pub hello: HelloPayload,
}

/// What the core knows when it decides a `hello`: launch handles, the
/// manifests they are bound to and, for the reconnect rules of ABI 1.1,
/// which generations have an open connection and which reached `register`
/// (the workload backend's durable record).
pub trait HelloGate {
    fn binding(&self, launch_handle: &str) -> Option<Binding>;
    fn manifest(&self, binding: &Binding) -> Option<Arc<Manifest>>;
    /// Whether the generation already has an open connection.
    fn connected(&self, _binding: &Binding) -> bool {
        false
    }
    /// Whether the core holds a registration record for the generation.
    /// `None`: this gate keeps no records (no reconnect rules; a `readmit`
    /// is `conflict`).
    fn registered(&self, _binding: &Binding) -> Option<bool> {
        None
    }
    /// Whether the core still holds the receipts of requests the generation
    /// sent before a reconnect.
    fn core_receipts(&self) -> CoreReceipts {
        CoreReceipts::Lost
    }
    /// What a plain ABI 1.2 hello reports: `kept` for a first connection
    /// of a generation unless the core restarted with its receipts lost
    /// (revision 5). By default the core's receipt state for a generation
    /// it knows of, else `kept`.
    fn plain_core_receipts(&self, binding: &Binding) -> CoreReceipts {
        match self.registered(binding) {
            Some(_) => self.core_receipts(),
            None => CoreReceipts::Kept,
        }
    }
}

/// A [`HelloGate`] over two closures (handles and manifests), without
/// reconnect records.
pub struct HandleGate<'a> {
    pub handles: &'a dyn Fn(&str) -> Option<Binding>,
    pub manifests: &'a dyn Fn(&Binding) -> Option<Arc<Manifest>>,
}

impl HelloGate for HandleGate<'_> {
    fn binding(&self, launch_handle: &str) -> Option<Binding> {
        (self.handles)(launch_handle)
    }

    fn manifest(&self, binding: &Binding) -> Option<Arc<Manifest>> {
        (self.manifests)(binding)
    }
}

/// The `hello` decision (revision 4), in order: an unknown handle is
/// `denied`; `readmit` offering minor 0 is `invalid_request`; another major
/// or a newer minor is `unsupported`, and so is a minor below the
/// manifest's; a `readmit` generation other than the handle's is `denied`;
/// then, where the gate keeps records, a generation with an open connection
/// is `conflict`, a plain hello for a registered generation is `conflict`
/// (a reconnect must say so) and a `readmit` without a registration record
/// is `conflict`. Returns the binding, the negotiated ABI and, for an
/// accepted readmit, the receipt state to report.
pub fn decide_hello(
    core_abi: Abi,
    hello: &HelloPayload,
    gate: &dyn HelloGate,
) -> Result<(Binding, Abi, Option<CoreReceipts>), FaultError> {
    let Some(binding) = gate.binding(&hello.launch_handle) else {
        return Err(FaultError::new(Fault::Denied, "unknown launch handle"));
    };
    if hello.readmit.is_some() && hello.contract.minor < 1 {
        return Err(FaultError::new(Fault::InvalidRequest, "hello readmit needs contract ABI 1.1"));
    }
    let contract = negotiate(core_abi, hello.contract)?;
    if let Some(m) = gate.manifest(&binding) {
        if contract.minor < m.contract.minor {
            return Err(FaultError::new(
                Fault::Unsupported,
                format!("the manifest declares contract minor {}", m.contract.minor),
            ));
        }
    }
    if let Some(r) = &hello.readmit {
        if r.generation != binding.generation {
            return Err(FaultError::new(
                Fault::Denied,
                format!("launch handle is bound to generation {}", binding.generation),
            ));
        }
    }
    match gate.registered(&binding) {
        Some(registered) => {
            if gate.connected(&binding) {
                return Err(FaultError::new(
                    Fault::Conflict,
                    format!("generation {} already has an open connection", binding.generation),
                ));
            }
            if hello.readmit.is_none() && registered {
                return Err(FaultError::new(
                    Fault::Conflict,
                    format!("generation {} is registered; reconnect with readmit", binding.generation),
                ));
            }
            if hello.readmit.is_some() && !registered {
                return Err(FaultError::new(
                    Fault::Conflict,
                    format!("generation {} has no registration to readmit", binding.generation),
                ));
            }
        }
        None if hello.readmit.is_some() => {
            return Err(FaultError::new(Fault::Conflict, "no registration record to readmit"));
        }
        None => {}
    }
    let receipts = hello.readmit.is_some().then(|| gate.core_receipts());
    Ok((binding, contract, receipts))
}

/// The fault to answer a request with (not for responses).
#[derive(Debug, Clone, PartialEq)]
pub struct Refusal {
    pub request_id: String,
    pub fault: FaultError,
}

/// Errors from [`CoreConnection::receive`].
#[derive(Debug, Clone, PartialEq)]
pub enum ReceiveError {
    /// Close the connection.
    Close(String),
    /// Reply to the request with this fault.
    Refuse(Refusal),
}

/// Core side of one capability connection.
#[derive(Debug)]
pub struct CoreConnection {
    pub core_abi: Abi,
    pub receipt_ttl_ms: u64,
    pub stream_window: u32,
    pub manifest: Option<Arc<Manifest>>,
    pub bound: Option<Binding>,
    /// The negotiated contract minor (0 until bound).
    pub minor: u32,
    pub closed: bool,
    /// Request IDs the core sent and awaits, with what they were.
    pub outstanding: HashMap<String, Sent>,
    /// Streams from the capability (response bodies, WebSocket messages).
    pub streams: StreamReceiver,
    /// Refused hellos on this unbound connection (revision 5: at most
    /// [`MAX_HELLO_ATTEMPTS`], then the connection closes).
    pub refused_hellos: u32,
}

/// Refused hellos the core answers on one connection; it closes the
/// connection after replying to the last one (revision 5).
pub const MAX_HELLO_ATTEMPTS: u32 = 4;

impl CoreConnection {
    pub fn new(core_abi: Abi, receipt_ttl_ms: u64, stream_window: u32) -> Self {
        Self {
            core_abi,
            receipt_ttl_ms,
            stream_window,
            manifest: None,
            bound: None,
            minor: 0,
            closed: false,
            outstanding: HashMap::new(),
            streams: StreamReceiver::new(stream_window as usize),
            refused_hellos: 0,
        }
    }

    /// Classify one frame (length prefix included).
    pub fn receive(&mut self, frame: &[u8], gate: &dyn HelloGate) -> Result<Received, ReceiveError> {
        let (body, rest) = split_frame(frame).map_err(to_close)?;
        if !rest.is_empty() {
            return Err(ReceiveError::Close("bytes after frame".into()));
        }
        self.receive_body(body, gate)
    }

    /// Bind the connection after an accepted hello (see [`decide_hello`]).
    pub fn bind(&mut self, binding: Binding, contract: Abi, manifest: Option<Arc<Manifest>>) {
        self.manifest = manifest;
        self.minor = contract.minor;
        self.bound = Some(binding);
    }

    /// The `hello` result for a binding. `readmitted` is the receipt state
    /// of an accepted readmit; `receipts` the core's receipt state, which
    /// every ABI 1.2 result carries (revision 5).
    pub fn hello_result(&self, binding: &Binding, contract: Abi, readmitted: Option<CoreReceipts>) -> HelloResult {
        self.hello_result_with(binding, contract, readmitted, CoreReceipts::Kept)
    }

    /// [`Self::hello_result`] with the receipt state a plain 1.2 hello reports.
    pub fn hello_result_with(
        &self,
        binding: &Binding,
        contract: Abi,
        readmitted: Option<CoreReceipts>,
        receipts: CoreReceipts,
    ) -> HelloResult {
        HelloResult {
            contract,
            capability: binding.capability.clone(),
            generation: binding.generation,
            max_frame_bytes: MAX_FRAME_BYTES as u64,
            receipt_ttl_ms: self.receipt_ttl_ms,
            stream_window: self.stream_window,
            readmitted: readmitted.map(|_| true),
            phase: readmitted.map(|_| ReadmitPhase::Registered),
            core_receipts: readmitted.or((contract.minor >= 2).then_some(receipts)),
        }
    }

    /// Whether `id` names a stream open on this connection in either
    /// direction: one the capability sends, or an `http` or `rpc` exchange
    /// the core started and still awaits (revision 5, one ID space).
    pub fn stream_id_open(&self, id: &str) -> bool {
        self.streams.is_open(id)
            || self.streams.kind(id).is_some()
            || matches!(self.outstanding.get(id), Some(Sent::Http(_) | Sent::HttpHead | Sent::Rpc | Sent::RpcStream))
    }

    /// Classify one frame body.
    pub fn receive_body(&mut self, body: &[u8], gate: &dyn HelloGate) -> Result<Received, ReceiveError> {
        if self.closed {
            return Err(ReceiveError::Close("connection revoked".into()));
        }
        if body.is_empty() || body.len() > MAX_FRAME_BYTES {
            return Err(ReceiveError::Close("frame length".into()));
        }
        let envelope = crate::wire::parse_envelope(body).map_err(to_close)?;
        match envelope {
            Envelope::Response(response) => {
                if self.bound.is_none() {
                    return Err(ReceiveError::Close("first frame must be hello".into()));
                }
                // Below 1.3 a result with a code is not an envelope.
                response.check_minor(self.minor).map_err(to_close)?;
                let Some(sent) = self.outstanding.remove(&response.request_id) else {
                    return Ok(Received::Discard);
                };
                let checked = checked_response(&response, &sent);
                if let Some(Ok(v)) = &checked {
                    // A streamed answer opens the stream of its kind.
                    let streamed = v.get("streamed") == Some(&serde_json::Value::Bool(true));
                    match &sent {
                        Sent::Http(crate::manifest::RouteKind::Websocket) if v.get("status") == Some(&101.into()) => {
                            self.streams.set_kind(&response.request_id, StreamKind::Websocket);
                        }
                        Sent::Http(_) if streamed => self.streams.set_kind(&response.request_id, StreamKind::Http),
                        Sent::RpcStream if streamed => {
                            if !self.streams.is_open(&response.request_id) {
                                self.streams.open(&response.request_id);
                            }
                            self.streams.set_kind(&response.request_id, StreamKind::Rpc);
                        }
                        _ => {}
                    }
                }
                Ok(Received::Response {
                    request_id: response.request_id,
                    sent,
                    invalid: checked.is_none(),
                    result: checked.unwrap_or(Err(Fault::BackendUnavailable.into())),
                })
            }
            Envelope::Request {
                protocol_version,
                request_id,
                operation,
                payload,
            } => {
                let rid = request_id.clone();
                let refuse = |fault: FaultError| {
                    ReceiveError::Refuse(Refusal {
                        request_id: rid.clone(),
                        fault,
                    })
                };
                let env = match parse_request(&protocol_version, request_id, operation, payload) {
                    Ok(env) => env,
                    Err(FrameError::Discard(_)) if self.bound.is_some() => {
                        return Ok(Received::Discard)
                    }
                    Err(FrameError::Discard(_)) | Err(FrameError::Close(_)) => {
                        return Err(ReceiveError::Close("first frame must be hello".into()))
                    }
                    Err(FrameError::Fault(f)) => {
                        if self.bound.is_none() {
                            return Err(ReceiveError::Close("first frame must be hello".into()));
                        }
                        return Err(refuse(f));
                    }
                };
                let Some(binding) = self.bound.clone() else {
                    let Request::Hello(hello) = &env.request else {
                        return Err(ReceiveError::Close("first frame must be hello".into()));
                    };
                    let (binding, contract, readmitted) = match decide_hello(self.core_abi, hello, gate) {
                        Ok(d) => d,
                        Err(f) => {
                            // A refused hello leaves the connection open and
                            // unbound, up to MAX_HELLO_ATTEMPTS refusals.
                            self.refused_hellos += 1;
                            if self.refused_hellos >= MAX_HELLO_ATTEMPTS {
                                self.closed = true;
                            }
                            return Err(refuse(f));
                        }
                    };
                    let manifest = gate.manifest(&binding);
                    let result = self.hello_result_with(&binding, contract, readmitted, gate.plain_core_receipts(&binding));
                    self.bind(binding.clone(), contract, manifest);
                    return Ok(Received::Hello(Box::new(HelloAccepted {
                        request_id: env.request_id,
                        result,
                        binding,
                        hello: hello.clone(),
                    })));
                };
                let _ = binding;
                if env.operation() == Operation::Hello {
                    return Err(refuse(FaultError::new(
                        Fault::InvalidRequest,
                        "hello after negotiation",
                    )));
                }
                check_sender(&env, Sender::Capability).map_err(refuse)?;
                check_abi(&env.request, self.minor).map_err(refuse)?;
                if matches!(env.operation(), Operation::Http | Operation::Rpc) && self.stream_id_open(&env.request_id) {
                    return Err(refuse(FaultError::new(
                        Fault::Conflict,
                        format!("{} names an open stream on this connection", env.request_id),
                    )));
                }
                if let Some(m) = &self.manifest {
                    match &env.request {
                        Request::Rpc(p) => check_call(m, &p.contract, p.major, &p.method).map_err(refuse)?,
                        Request::Event(p) if !m.publishes(&p.topic, p.major) => {
                            return Err(refuse(FaultError::new(
                                Fault::Denied,
                                format!("{}/{} is not in events.publish", p.topic, p.major),
                            )))
                        }
                        _ => {}
                    }
                }
                if let Request::Rpc(p) = &env.request {
                    if p.is_streamed() {
                        self.streams.open(&env.request_id);
                        self.streams.set_kind(&env.request_id, StreamKind::Rpc);
                    }
                }
                if let Request::Stream(p) = &env.request {
                    match self.streams.receive(p).map_err(refuse)? {
                        Disposition::Consume | Disposition::Drop => {}
                    }
                }
                Ok(Received::Request(Box::new(env)))
            }
        }
    }
}

fn to_close(e: FrameError) -> ReceiveError {
    match e {
        FrameError::Close(m) | FrameError::Discard(m) => ReceiveError::Close(m),
        FrameError::Fault(f) => ReceiveError::Close(f.to_string()),
    }
}

/// What the capability end checks on a core request before it runs it:
/// envelope, sender rules, then inbound checks against its manifest (route
/// served, method listed, scope held; contract provided; topic subscribed).
pub fn check_core_request(
    body: &[u8],
    manifest: &Manifest,
    rules: &crate::Rules,
    minor: u32,
) -> Result<Option<RequestEnvelope>, CapabilityFrameError> {
    let envelope = crate::wire::parse_envelope(body).map_err(|e| match e {
        FrameError::Fault(f) => CapabilityFrameError::Close(f.to_string()),
        FrameError::Close(m) | FrameError::Discard(m) => CapabilityFrameError::Close(m),
    })?;
    let Envelope::Request {
        protocol_version,
        request_id,
        operation,
        payload,
    } = envelope
    else {
        return Err(CapabilityFrameError::NotARequest);
    };
    let rid = request_id.clone();
    let env = match parse_request(&protocol_version, request_id, operation, payload) {
        Ok(env) => env,
        Err(FrameError::Discard(_)) => return Ok(None),
        Err(FrameError::Close(m)) => return Err(CapabilityFrameError::Close(m)),
        Err(FrameError::Fault(f)) => return Err(CapabilityFrameError::Refuse(rid, f)),
    };
    check_sender(&env, Sender::Core).map_err(|f| CapabilityFrameError::Refuse(rid.clone(), f))?;
    check_abi(&env.request, minor).map_err(|f| CapabilityFrameError::Refuse(rid.clone(), f))?;
    check_inbound_at(manifest, &env, rules.scopes, &*rules.routes, &*rules.topics, Some(minor))
        .map_err(|f| CapabilityFrameError::Refuse(rid, f))?;
    Ok(Some(env))
}

/// Errors from [`check_core_request`].
#[derive(Debug, Clone, PartialEq)]
pub enum CapabilityFrameError {
    Close(String),
    /// The frame is a response, not a request.
    NotARequest,
    Refuse(String, FaultError),
}

/// The core's context against a route's auth: an `auth: none` route gets
/// no principal (`invalid_request` otherwise); any other route needs a
/// principal (`denied`) granted the route's scope or a higher one (`denied`).
pub fn check_context(route: &Route, context: &HttpContext, scopes: ScopeRule) -> Result<(), FaultError> {
    check_context_at(route, context, scopes, None)
}

/// [`check_context`] at a negotiated minor: on ABI 1.6 a credential route
/// rechecks the entire ordered credential list and requires it when the
/// route declares more than one source; a list on a connection below 1.6
/// (or a route with no credential declaration) is `invalid_request`.
pub fn check_context_at(
    route: &Route,
    context: &HttpContext,
    scopes: ScopeRule,
    minor: Option<u32>,
) -> Result<(), FaultError> {
    use crate::manifest::ClientCertMode;
    if context.client_cert.is_some() && route.client_cert.is_none() {
        return Err(FaultError::new(
            Fault::InvalidRequest,
            format!("route {} does not take a client certificate", route.id),
        ));
    }
    let cert_missing = route.client_cert == Some(ClientCertMode::Required) && context.client_cert.is_none();
    if context.authenticated_at_ms.is_some() && !route.optional_session() {
        return Err(FaultError::new(Fault::InvalidRequest, "authenticated_at_ms is only valid on an optional browser-session route"));
    }
    if let Some(got) = &context.credentials {
        let Some(declared) = &route.credential else {
            return Err(FaultError::new(
                Fault::InvalidRequest,
                format!("route {} does not take credential lists", route.id),
            ));
        };
        if minor.is_some_and(|m| m < 6) {
            return Err(FaultError::new(
                Fault::InvalidRequest,
                format!("route {} credential lists need contract ABI 1.6", route.id),
            ));
        }
        let mut positions = Vec::with_capacity(got.len());
        for item in got {
            if !item.well_formed() || item.kind != declared.kind {
                return Err(FaultError::new(
                    Fault::InvalidRequest,
                    format!("route {} credential list has an undeclared source", route.id),
                ));
            }
            let Some(pos) = declared.sources.iter().position(|s| s.in_ == item.in_ && s.name == item.name) else {
                return Err(FaultError::new(
                    Fault::InvalidRequest,
                    format!("route {} credential list has an undeclared source", route.id),
                ));
            };
            positions.push(pos);
        }
        let mut unique = positions.clone();
        unique.sort_unstable();
        unique.dedup();
        if positions.is_empty() || positions != unique {
            return Err(FaultError::new(
                Fault::InvalidRequest,
                format!("route {} credential list is not uniquely ordered", route.id),
            ));
        }
        if context.credential.as_ref() != got.first() {
            return Err(FaultError::new(
                Fault::InvalidRequest,
                format!("route {} credential is not the first list entry", route.id),
            ));
        }
    } else if context.credential.is_some()
        && minor.is_some_and(|m| m >= 6)
        && route.credential.as_ref().is_some_and(|c| c.sources.len() > 1)
    {
        return Err(FaultError::new(
            Fault::InvalidRequest,
            format!("route {} ABI 1.6 multi-source credential needs a credentials list", route.id),
        ));
    }
    if let Some(got) = &context.credential {
        let Some(declared) = &route.credential else {
            return Err(FaultError::new(Fault::InvalidRequest, format!("route {} takes no credential", route.id)));
        };
        if !got.well_formed()
            || got.kind != declared.kind
            || !declared.sources.iter().any(|s| s.in_ == got.in_ && s.name == got.name)
        {
            return Err(FaultError::new(
                Fault::InvalidRequest,
                format!("route {} credential does not match its declaration", route.id),
            ));
        }
    }
    if let Some(flag) = context.auth_failed {
        if !route.optional_session() {
            return Err(FaultError::new(
                Fault::InvalidRequest,
                format!("route {} takes no optional browser session", route.id),
            ));
        }
        if !flag || context.principal.is_some() {
            return Err(FaultError::new(Fault::InvalidRequest, "auth_failed is true and only without a principal"));
        }
    }
    if route.is_unauthenticated() && route.optional_session() && context.principal.is_some() {
        // Revision 7: exactly a browser-session user principal, with its
        // session and current scopes; no scope check (the route has none).
        let ok = context.principal.as_ref().is_some_and(|p| p.kind == crate::context::PrincipalKind::User)
            && context.auth_method == Some(crate::context::AuthMethod::BrowserSession)
            && context.session.is_some()
            && context.scopes.as_ref().is_some_and(|s| !s.is_empty());
        if !ok {
            return Err(FaultError::new(
                Fault::InvalidRequest,
                format!("route {} admits only a browser-session user principal", route.id),
            ));
        }
        if cert_missing {
            return Err(FaultError::new(Fault::Denied, format!("route {} needs a client certificate", route.id)));
        }
        return Ok(());
    }
    if route.is_unauthenticated() {
        if context.principal.is_some() || context.scopes.is_some() {
            return Err(FaultError::new(
                Fault::InvalidRequest,
                format!("route {} is unauthenticated but the context has a principal", route.id),
            ));
        }
        if cert_missing {
            return Err(FaultError::new(Fault::Denied, format!("route {} needs a client certificate", route.id)));
        }
        return Ok(());
    }
    let (Some(principal), Some(granted)) = (&context.principal, &context.scopes) else {
        return Err(FaultError::new(
            Fault::Denied,
            format!("route {} needs an authenticated principal", route.id),
        ));
    };
    if context.auth_method == Some(crate::context::AuthMethod::NodeCredential)
        && principal.kind != crate::context::PrincipalKind::Node
    {
        return Err(FaultError::new(
            Fault::InvalidRequest,
            "node_credential authenticates only a node principal",
        ));
    }
    if !route.accepts(principal.kind) {
        return Err(FaultError::new(
            Fault::Denied,
            format!("route {} does not accept a {:?} principal", route.id, principal.kind),
        ));
    }
    if cert_missing {
        return Err(FaultError::new(Fault::Denied, format!("route {} needs a client certificate", route.id)));
    }
    let required = route.scope.unwrap_or(crate::scopes::Scope::Admin);
    if !scopes.satisfies(granted, required) {
        return Err(FaultError::new(
            Fault::Denied,
            format!("route {} needs scope {}", route.id, required.as_str()),
        ));
    }
    Ok(())
}

/// Capability-side inbound checks, in the revision-2 order: unknown route
/// (`not_found`), method not listed (`invalid_request`), path not matching
/// the template (`not_found`), then the context against the route's auth.
pub fn check_inbound(
    manifest: &Manifest,
    env: &RequestEnvelope,
    scopes: ScopeRule,
    routes: &dyn RouteMatcher,
    topics: &dyn TopicMatcher,
) -> Result<(), FaultError> {
    check_inbound_at(manifest, env, scopes, routes, topics, None)
}

/// [`check_inbound`] at a negotiated minor.
pub fn check_inbound_at(
    manifest: &Manifest,
    env: &RequestEnvelope,
    scopes: ScopeRule,
    routes: &dyn RouteMatcher,
    topics: &dyn TopicMatcher,
    minor: Option<u32>,
) -> Result<(), FaultError> {
    match &env.request {
        Request::Http(p) => {
            let Some(route) = manifest.route(&p.route) else {
                return Err(FaultError::new(Fault::NotFound, format!("no route {}", p.route)));
            };
            if !route.allows(p.method) {
                return Err(FaultError::new(
                    Fault::InvalidRequest,
                    format!("route {} does not list {}", route.id, p.method.as_str()),
                ));
            }
            if routes.matches(&route.path, &p.path).is_none() {
                return Err(FaultError::new(
                    Fault::NotFound,
                    format!("{} does not match route {}", p.path, route.id),
                ));
            }
            // Precedence among this capability's own routes (an upgrade
            // takes the websocket route of a shared template).
            let own = manifest.routes.iter().map(|r| (r.id.as_str(), r.shape()));
            let upgrade = route.kind == crate::manifest::RouteKind::Websocket;
            match crate::routes::resolve_request(routes, own, p.method, &p.path, upgrade) {
                crate::routes::Resolution::Route(id, _) if id == route.id => {}
                _ => {
                    return Err(FaultError::new(
                        Fault::NotFound,
                        format!("{} resolves to another route than {}", p.path, route.id),
                    ))
                }
            }
            crate::wire::check_body_headers(&p.headers, p.body_b64.as_deref(), p.is_streamed())?;
            check_context_at(route, &p.context, scopes, minor)?;
        }
        Request::Rpc(p) if !manifest.provides_contract(&p.contract, p.major) => {
            return Err(FaultError::new(
                Fault::Unsupported,
                format!("{}/{} is not provided", p.contract, p.major),
            ))
        }
        Request::Event(p) if !manifest.subscribes(topics, &p.topic, p.major) => {
            return Err(FaultError::new(
                Fault::NotFound,
                format!("not subscribed to {}/{}", p.topic, p.major),
            ))
        }
        _ => {}
    }
    Ok(())
}

/// The core's check of `rpc.on_behalf_of`. `inflight` maps request IDs the
/// core has in flight to the caller to what they carry.
#[derive(Debug, Clone, PartialEq)]
pub struct InflightAuthority {
    pub operation: Operation,
    pub generation: u64,
    /// For a WebSocket upgrade answered with 101: `Some(true)` while its
    /// socket is open, `Some(false)` from the first close.
    pub websocket: Option<bool>,
    /// An ordinary request already answered.
    pub answered: bool,
    pub principal: Option<crate::context::Principal>,
    pub scopes: Option<Vec<crate::scopes::Scope>>,
    pub session: Option<crate::context::SessionId>,
    pub auth_method: Option<crate::context::AuthMethod>,
    /// The request's deadline on the core's millisecond clock, which caps
    /// calls made on its behalf.
    pub deadline_ms: Option<u64>,
}

/// Allowed for an `http` or `rpc` request that carries a principal (an
/// `auth: none` request has none), in flight to the caller on the caller's
/// current generation and not yet answered, or a WebSocket upgrade whose
/// socket is still open. Returns the authority to copy.
pub fn check_on_behalf_of(
    inflight: Option<&InflightAuthority>,
    request_id: &str,
    generation: u64,
) -> Result<crate::context::Delegated, FaultError> {
    let deny = |m: String| FaultError::new(Fault::Denied, m);
    let Some(row) = inflight.filter(|r| r.generation == generation) else {
        return Err(deny(format!("{request_id} is not in flight on generation {generation}")));
    };
    match row.websocket {
        Some(false) => return Err(deny(format!("the socket of {request_id} is closed"))),
        Some(true) => {}
        None if row.answered => return Err(deny(format!("{request_id} is already answered"))),
        None => {}
    }
    if !matches!(row.operation, Operation::Http | Operation::Rpc) {
        return Err(deny(format!("{} carries no principal", row.operation.as_str())));
    }
    match (&row.principal, &row.scopes) {
        (Some(principal), Some(scopes)) => Ok(crate::context::Delegated {
            principal: principal.clone(),
            scopes: scopes.clone(),
            session: row.session.clone(),
            auth_method: row.auth_method,
        }),
        _ => Err(deny(format!("{request_id} carries no principal"))),
    }
}

/// State of a provider as the core's routing table sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderState {
    Registered,
    Serving,
    Draining,
}

/// Looks up the provider of `(contract, major)` and its state.
pub type ProviderLookup<'a> = dyn Fn(&str, u32) -> Option<(String, ProviderState)> + 'a;

/// Provider the core forwards a capability's `rpc` to. The caller must
/// require the contract (`denied`); a provider that is not serving answers
/// `unavailable` before dispatch, without a receipt.
pub fn route_rpc(
    caller: &Manifest,
    contract: &str,
    major: u32,
    method: &str,
    providers: &ProviderLookup<'_>,
) -> Result<String, FaultError> {
    check_call(caller, contract, major, method)?;
    match providers(contract, major) {
        Some((capability, ProviderState::Serving)) => Ok(capability),
        _ => Err(FaultError::new(
            Fault::Unavailable,
            format!("no serving provider of {contract}/{major}"),
        )),
    }
}

/// ABI 1.1 gating of a call toward a provider that negotiated
/// `provider_minor`: a streamed call to a 1.0 provider is `unsupported`
/// before dispatch, and `response_stream` is removed toward it (it answers
/// inline). Returns the payload to forward.
pub fn forwarded_rpc(mut payload: crate::wire::RpcPayload, provider_minor: u32) -> Result<crate::wire::RpcPayload, FaultError> {
    if provider_minor < 1 {
        if payload.is_streamed() {
            return Err(FaultError::new(
                Fault::Unsupported,
                "the provider negotiated ABI 1.0 and takes no streamed rpc",
            ));
        }
        payload.response_stream = None;
        if let Some(c) = &mut payload.context {
            c.auth_method = None;
        }
    }
    Ok(payload)
}

/// Method parse helper for edge adapters.
pub fn method_from_http(m: &str) -> Option<Method> {
    Method::parse(m)
}

/// The state of a WebSocket upgrade a call may name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SocketState {
    Open,
    Closed,
    Abandoned,
}

/// An exchange a capability handles, as `exchange.call()` sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exchange {
    pub request_id: String,
    pub operation: Operation,
    pub has_principal: bool,
    pub answered: bool,
    pub fenced: bool,
    pub websocket: Option<SocketState>,
}

/// What a capability SDK sends for a call made through a request it handles
/// (revision 4 item 1): `Some(request_id)` to call on its behalf, `None`
/// for the capability's own authority. A request with a principal calls on
/// its behalf while it can be named and is refused with `denied` after
/// (answered, fenced, its socket closed or abandoned); it never falls back
/// to the capability's own authority. A request without a principal (an
/// event, an `auth: none` request, an rpc without one) calls with the
/// capability's own authority.
pub fn exchange_call(x: &Exchange) -> Result<Option<String>, FaultError> {
    if !matches!(x.operation, Operation::Http | Operation::Rpc) || !x.has_principal {
        return Ok(None);
    }
    let deny = |m: &str| Err(FaultError::new(Fault::Denied, format!("{}: {m}", x.request_id)));
    if x.fenced {
        return deny("fenced");
    }
    match x.websocket {
        Some(SocketState::Open) => {}
        Some(_) => return deny("the socket is closed"),
        None if x.answered => return deny("already answered"),
        None => {}
    }
    Ok(Some(x.request_id.clone()))
}

/// One stream ID space per connection (revision 5): an `http` or `rpc`
/// request whose ID names a stream open on the connection, in either
/// direction, is answered `conflict` as an inbound check (no receipt).
pub fn check_stream_id(operation: &str, request_id: &str, open: &dyn Fn(&str) -> bool) -> Result<(), FaultError> {
    if matches!(operation, "http" | "rpc") && open(request_id) {
        return Err(FaultError::new(Fault::Conflict, format!("{request_id} names an open stream on this connection")));
    }
    Ok(())
}
