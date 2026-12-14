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
use crate::streams::{Disposition, StreamReceiver};
use crate::wire::{
    checked_response, parse_request, split_frame, Envelope, FrameError, HelloResult, Operation,
    Request, RequestEnvelope, Sender, Sent, WireResult, MAX_FRAME_BYTES,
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
    Hello {
        request_id: String,
        result: HelloResult,
        binding: Binding,
    },
    /// A request from the bound capability, checked.
    Request(RequestEnvelope),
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
    pub closed: bool,
    /// Request IDs the core sent and awaits, with what they were.
    pub outstanding: HashMap<String, Sent>,
    /// Streams from the capability (response bodies, WebSocket messages).
    pub streams: StreamReceiver,
}

impl CoreConnection {
    pub fn new(core_abi: Abi, receipt_ttl_ms: u64, stream_window: u32) -> Self {
        Self {
            core_abi,
            receipt_ttl_ms,
            stream_window,
            manifest: None,
            bound: None,
            closed: false,
            outstanding: HashMap::new(),
            streams: StreamReceiver::new(stream_window as usize),
        }
    }

    /// Classify one frame (length prefix included).
    pub fn receive(
        &mut self,
        frame: &[u8],
        handles: &dyn Fn(&str) -> Option<Binding>,
        manifest_of: &dyn Fn(&Binding) -> Option<Arc<Manifest>>,
    ) -> Result<Received, ReceiveError> {
        let (body, rest) = split_frame(frame).map_err(to_close)?;
        if !rest.is_empty() {
            return Err(ReceiveError::Close("bytes after frame".into()));
        }
        self.receive_body(body, handles, manifest_of)
    }

    /// Classify one frame body.
    pub fn receive_body(
        &mut self,
        body: &[u8],
        handles: &dyn Fn(&str) -> Option<Binding>,
        manifest_of: &dyn Fn(&Binding) -> Option<Arc<Manifest>>,
    ) -> Result<Received, ReceiveError> {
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
                let Some(sent) = self.outstanding.remove(&response.request_id) else {
                    return Ok(Received::Discard);
                };
                let checked = checked_response(&response, &sent);
                Ok(Received::Response {
                    request_id: response.request_id,
                    sent,
                    invalid: checked.is_none(),
                    result: checked.unwrap_or(Err(Fault::BackendUnavailable)),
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
                    let Some(binding) = handles(&hello.launch_handle) else {
                        return Err(refuse(FaultError::new(Fault::Denied, "unknown launch handle")));
                    };
                    let contract = negotiate(self.core_abi, hello.contract).map_err(refuse)?;
                    self.manifest = manifest_of(&binding);
                    self.bound = Some(binding.clone());
                    return Ok(Received::Hello {
                        request_id: env.request_id,
                        result: HelloResult {
                            contract,
                            capability: binding.capability.clone(),
                            generation: binding.generation,
                            max_frame_bytes: MAX_FRAME_BYTES as u64,
                            receipt_ttl_ms: self.receipt_ttl_ms,
                            stream_window: self.stream_window,
                        },
                        binding,
                    });
                };
                let _ = binding;
                if env.operation() == Operation::Hello {
                    return Err(refuse(FaultError::new(
                        Fault::InvalidRequest,
                        "hello after negotiation",
                    )));
                }
                check_sender(&env, Sender::Capability).map_err(refuse)?;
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
                if let Request::Stream(p) = &env.request {
                    match self.streams.receive(p).map_err(refuse)? {
                        Disposition::Consume | Disposition::Drop => {}
                    }
                }
                Ok(Received::Request(env))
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
    check_inbound(manifest, &env, rules.scopes, &*rules.routes, &*rules.topics)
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
    if route.is_unauthenticated() {
        if context.principal.is_some() || context.scopes.is_some() {
            return Err(FaultError::new(
                Fault::InvalidRequest,
                format!("route {} is unauthenticated but the context has a principal", route.id),
            ));
        }
        return Ok(());
    }
    let (Some(_), Some(granted)) = (&context.principal, &context.scopes) else {
        return Err(FaultError::new(
            Fault::Denied,
            format!("route {} needs an authenticated principal", route.id),
        ));
    };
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
            // Precedence among this capability's own routes.
            let own = manifest.routes.iter().map(|r| (r.id.as_str(), r.shape()));
            match crate::routes::resolve(routes, own, p.method, &p.path) {
                crate::routes::Resolution::Route(id, _) if id == route.id => {}
                _ => {
                    return Err(FaultError::new(
                        Fault::NotFound,
                        format!("{} resolves to another route than {}", p.path, route.id),
                    ))
                }
            }
            check_context(route, &p.context, scopes)?;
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

/// Method parse helper for edge adapters.
pub fn method_from_http(m: &str) -> Option<Method> {
    Method::parse(m)
}
