// SPDX-License-Identifier: AGPL-3.0-only
//! The node registry: `AppState` node lifecycle, tokens and focus.
//!
//! All state sits behind one mutex. A mutation runs on a copy and gets the
//! next [`PersistedState::generation`]. Events are published after the
//! install, still under the lock, so subscribers see them in state order.
//!
//! Persistence (when a state file is configured) has two rules (C3.1):
//!
//! * A change that touches anything besides focus (registration, upsert,
//!   tokens, removal, node fields) is persisted and only then installed, so
//!   for the registry memory never runs ahead of disk (C2). A change that
//!   touches focus *and* something else follows this rule too; removing the
//!   active node is one.
//! * A focus-only change (a switch, an unbound scenario) is installed, its
//!   `focus.changed` published and its input route delivered at once; the
//!   writer thread persists it afterwards. See [`crate::focus`] for the
//!   decision and its crash semantics.
//!
//! Heartbeats only move `last_seen`; they advance the generation without
//! waking the writer, and the next write or [`NodeRegistry::flush`] stores
//! them.
//!
//! Every write goes through one `Persister` (`nodes::writer`), which skips
//! a snapshot that is not newer than the file. That keeps a late focus write from
//! clobbering a newer registry commit; and since a registry commit is built
//! on the in-memory state, which holds the newest focus, it never writes an
//! older focus. Dropping the registry stops the writer and flushes.
//!
//! Focus lives in the same state and is written only by [`crate::focus`]
//! (through [`NodeRegistry::commit`]). After a commit that changes the input
//! route, the attached [`InputRouting`] hook gets the new route, still under
//! the lock, so deliveries follow commit order.

use std::io;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::{json, Map, Value};

use super::auth::Principal;
use super::clock::{monotonic_seconds, wall_ms, wall_seconds};
use super::events::{self, CoreEvent, CoreEventSink};
use super::info::{int_set, str_set, NodeInfo, MACHINE_CLASSES};
use super::registration::{NodeRegistration, ValidationIssue};
use super::store::{NodeMeta, PersistedState, PythonLayout, StateFile, STATE_VERSION};
use super::tokens::{ct_eq, generate_token, TokenMetadata, TokenSource};
use super::writer::Persister;
use crate::focus::routing::{route_of, InputRouting};

pub use super::store::Focus;

/// The controller-wide node token (`OZMA_NODE_API_TOKEN`). Off unless
/// explicitly enabled: it authenticates any node on the node-token routes
/// and is sent to every node without a per-node token.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum FallbackToken {
    #[default]
    Disabled,
    Enabled(String),
}

#[derive(Debug, Clone, Default)]
pub struct RegistryConfig {
    /// Controller auth enabled. Decides enrollment-token issue on
    /// registration and the D1/D2 rules; must match the router's
    /// [`super::Authenticator::enabled`].
    pub auth_enabled: bool,
    pub fallback: FallbackToken,
}

/// Who a node bearer token identifies (`_node_bearer_identity`).
#[derive(Debug, Clone, PartialEq)]
pub enum NodeBearer {
    Node(String),
    /// The controller-wide fallback token.
    Controller,
}

/// What a heartbeat's bearer says about the node's token (N3). Every
/// verdict still counts the heartbeat for liveness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeartbeatToken {
    /// No bearer, auth off, or the node has no active token to compare
    /// with. The token is neither confirmed nor rejected.
    NotChecked,
    /// The bearer is the node's active token.
    Valid,
    /// The node's token is revoked (a tombstone): no token the node holds
    /// is valid. HTTP: 401 `node_token_revoked`, `ozma-node-action: drop-token`.
    Revoked,
    /// The node has an active token and the bearer is not it (rotated, or
    /// a stale credential). HTTP: 401 `node_credential_required`,
    /// `ozma-node-action: drop-token`.
    Mismatch,
}

/// A typed failure with the HTTP status and the body Python returns.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeError {
    pub status: u16,
    pub body: Value,
}

impl NodeError {
    pub fn detail(status: u16, detail: impl Into<Value>) -> Self {
        NodeError {
            status,
            body: json!({"detail": detail.into()}),
        }
    }

    pub fn coded(status: u16, code: &str, message: &str) -> Self {
        Self::detail(status, json!({"code": code, "message": message}))
    }

    pub fn not_found() -> Self {
        Self::detail(404, "Node not found")
    }

    pub fn validation(issues: &[ValidationIssue]) -> Self {
        NodeError {
            status: 422,
            body: json!({"detail": issues.iter().map(ValidationIssue::to_json).collect::<Vec<_>>()}),
        }
    }

    pub(crate) fn persist(err: io::Error) -> Self {
        tracing::error!(error = %err, "node registry state not persisted");
        Self::coded(500, "state_not_persisted", "the node registry could not persist the change")
    }
}

#[derive(Debug, Clone)]
pub struct RegisterOutcome {
    pub node: NodeInfo,
    pub new: bool,
    /// A token minted for the node; returned to it exactly once.
    pub enrollment_token: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RotateOutcome {
    /// The generated token when the caller supplied none (returned once).
    pub generated: Option<String>,
    pub changed: bool,
    pub metadata: TokenMetadata,
}

/// Persistence counters ([`NodeRegistry::persist_stats`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PersistStats {
    /// Generation of the in-memory state.
    pub generation: u64,
    /// Generation of the state file (equal to `generation` once everything
    /// is written; always equal without a state file).
    pub durable_generation: u64,
    /// Completed file writes since open.
    pub writes: u64,
}

struct Inner {
    state: PersistedState,
    /// Input-route deliveries so far.
    route_epoch: u64,
    /// A focus-only change waits for the writer thread.
    pending: bool,
    shutdown: bool,
}

struct Shared {
    inner: Mutex<Inner>,
    /// Wakes the writer thread (`pending` or `shutdown` set).
    wake: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub struct NodeRegistry {
    shared: Arc<Shared>,
    config: RegistryConfig,
    sink: Arc<dyn CoreEventSink>,
    persister: Option<Arc<Persister>>,
    writer: Mutex<Option<JoinHandle<()>>>,
    routing: OnceLock<Arc<dyn InputRouting>>,
}

/// Whether `next` differs from `old` in focus only (the generation aside).
/// Destructured so a new persisted field has to be classified here.
fn focus_only(old: &PersistedState, next: &PersistedState) -> bool {
    let PersistedState {
        version,
        nodes,
        focus: _,
        tokens,
        meta,
        layout,
        generation: _,
    } = next;
    *version == old.version && *nodes == old.nodes && *tokens == old.tokens && *meta == old.meta && *layout == old.layout
}

const WRITE_RETRY_MIN: Duration = Duration::from_millis(100);
const WRITE_RETRY_MAX: Duration = Duration::from_secs(5);

/// The focus writer: one write in flight at most; after it, the next one
/// starts at once if focus changed meanwhile, with the latest state (a burst
/// of switches coalesces into a few writes). A failed write is retried with
/// backoff; [`NodeRegistry::flush`] reports the error.
fn run_writer(shared: Arc<Shared>, persister: Arc<Persister>) {
    let mut retry = WRITE_RETRY_MIN;
    loop {
        let snapshot = {
            let mut g = shared.lock();
            while !g.pending && !g.shutdown {
                g = shared.wake.wait(g).unwrap_or_else(|e| e.into_inner());
            }
            if g.shutdown {
                return;
            }
            g.pending = false;
            g.state.clone()
        };
        #[cfg(test)]
        persister.pause(super::writer::Stage::Snapshot, snapshot.generation);
        match persister.write(&snapshot) {
            Ok(_) => retry = WRITE_RETRY_MIN,
            Err(e) => {
                tracing::error!(error = %e, generation = snapshot.generation, "focus state not persisted; retrying");
                let mut g = shared.lock();
                g.pending = true;
                let (g, _) = shared
                    .wake
                    .wait_timeout_while(g, retry, |g| !g.shutdown)
                    .unwrap_or_else(|e| e.into_inner());
                drop(g);
                retry = (retry * 2).min(WRITE_RETRY_MAX);
            }
        }
    }
}

const PERMISSION_LEVELS: &[&str] = &["use", "manage", "admin", "owner"];

fn level(p: &str) -> Option<usize> {
    PERMISSION_LEVELS.iter().position(|l| *l == p)
}

/// `permissions.check_node_permission` with `allow_unowned=True`.
pub fn check_node_permission(node: &NodeInfo, user_id: &str, required: &str, nodes: &[NodeInfo]) -> bool {
    if node.owner_id.is_empty() {
        return true;
    }
    let Some(required_idx) = level(required) else {
        return false;
    };
    if user_id == node.owner_id {
        return true;
    }
    if !node.parent_node_id.is_empty() {
        if let Some(parent) = nodes.iter().find(|n| n.id == node.parent_node_id) {
            if parent.owner_id == user_id {
                return true;
            }
        }
    }
    match node.share_permissions.get(user_id).and_then(Value::as_str).and_then(level) {
        Some(l) => l >= required_idx,
        None => false,
    }
}

fn or_str(new: &mut Option<String>, old: &Option<String>) {
    if str_set(new).is_none() && str_set(old).is_some() {
        *new = old.clone();
    }
}

fn or_int(new: &mut Option<i64>, old: Option<i64>) {
    if int_set(*new).is_none() && int_set(old).is_some() {
        *new = old;
    }
}

/// `AppState.add_node` merge of an incoming node over the existing one.
fn merge(existing: &NodeInfo, node: &mut NodeInfo) {
    or_str(&mut node.capture_device, &existing.capture_device);
    or_str(&mut node.vnc_host, &existing.vnc_host);
    or_int(&mut node.vnc_port, existing.vnc_port);
    or_str(&mut node.audio_type, &existing.audio_type);
    or_str(&mut node.audio_sink, &existing.audio_sink);
    or_int(&mut node.audio_vban_port, existing.audio_vban_port);
    or_int(&mut node.mic_vban_port, existing.mic_vban_port);
    or_int(&mut node.stream_port, existing.stream_port);
    or_str(&mut node.stream_path, &existing.stream_path);
    or_int(&mut node.api_port, existing.api_port);
    if node.machine_class == "workstation" && existing.machine_class != "workstation" {
        node.machine_class = existing.machine_class.clone();
    }
    if node.owner_user_id.is_empty() {
        node.owner_user_id = existing.owner_user_id.clone();
    }
    if node.display_outputs.is_empty() {
        node.display_outputs = existing.display_outputs.clone();
    }
    if node.camera_streams.is_empty() {
        node.camera_streams = existing.camera_streams.clone();
    }
    or_str(&mut node.frigate_host, &existing.frigate_host);
    or_int(&mut node.frigate_port, existing.frigate_port);
    // Controller-owned fields survive re-registration.
    node.seat_count = existing.seat_count;
    if !existing.seat_config.is_empty() {
        node.seat_config = existing.seat_config.clone();
    }
    if !existing.owner_id.is_empty() {
        node.owner_id = existing.owner_id.clone();
    }
    if !existing.shared_with.is_empty() {
        node.shared_with = existing.shared_with.clone();
    }
    if !existing.share_permissions.is_empty() {
        node.share_permissions = existing.share_permissions.clone();
    }
    if !existing.parent_node_id.is_empty() {
        node.parent_node_id = existing.parent_node_id.clone();
    }
    if node.seat_id.is_empty() {
        node.seat_id = existing.seat_id.clone();
    }
    or_str(&mut node.vm_guest_ip, &existing.vm_guest_ip);
    // D10: Python unions capabilities through a set (hash-seed order). The
    // union here is stable: incoming order, then entries only the earlier
    // registration had.
    if node.capabilities.is_empty() {
        node.capabilities = existing.capabilities.clone();
    } else {
        for c in &existing.capabilities {
            if !node.capabilities.contains(c) {
                node.capabilities.push(c.clone());
            }
        }
    }
}

fn token_event(node_id: &str, action: &str, source: &str) -> CoreEvent {
    let mut data = Map::new();
    data.insert("node_id".into(), json!(node_id));
    data.insert("action".into(), json!(action));
    data.insert("source".into(), json!(source));
    CoreEvent {
        topic: events::NODE_TOKEN_CHANGED.into(),
        data,
    }
}

fn event(topic: &str, data: Value) -> CoreEvent {
    CoreEvent {
        topic: topic.into(),
        data: match data {
            Value::Object(m) => m,
            _ => Map::new(),
        },
    }
}

fn updated_event(node: &NodeInfo, fields: &[&str], active: Option<&str>) -> CoreEvent {
    event(
        events::NODE_UPDATED,
        json!({"node_id": node.id, "fields": fields, "node": node.view(active)}),
    )
}

/// A destructive-action warning (`permissions.DestructiveActionWarning`).
fn warning(action: &str, node: &NodeInfo, what: &str, suffix: &str) -> Value {
    let mut parts = Vec::new();
    if !node.owner_id.is_empty() {
        parts.push(format!("owned by {}", node.owner_id));
    }
    if !node.shared_with.is_empty() {
        parts.push(format!("shared with {} user(s)", node.shared_with.len()));
    }
    json!({
        "action": action,
        "seat": node.id,
        "owner": (!node.owner_id.is_empty()).then(|| node.owner_id.clone()),
        "shared_with": node.shared_with,
        "message": format!("{what} '{}' is {}{suffix}", node.id, parts.join(" and ")),
    })
}

/// `check_destructive_warnings(state, node_id, "reduce_seats", target)`.
fn reduce_seat_warnings(nodes: &[NodeInfo], node: &NodeInfo, target: i64) -> Vec<Value> {
    let mut out = Vec::new();
    let current = node.seat_count;
    if target >= current {
        return out;
    }
    let mut seats: Vec<&NodeInfo> = nodes.iter().filter(|n| n.parent_node_id == node.id).collect();
    seats.sort_by(|a, b| b.id.cmp(&a.id));
    let remove = usize::try_from(current - target).unwrap_or(0);
    for seat in seats.into_iter().take(remove) {
        if !seat.owner_id.is_empty() || !seat.shared_with.is_empty() {
            out.push(warning("destroy_seat", seat, "Seat", ""));
        }
    }
    if out.is_empty() && (!node.owner_id.is_empty() || !node.shared_with.is_empty()) {
        out.push(warning(
            "reduce_seats",
            node,
            "Machine",
            &format!(", reducing from {current} to {target} seats"),
        ));
    }
    out
}

impl NodeRegistry {
    /// Open the registry, loading `file` when it exists.
    pub fn open(config: RegistryConfig, sink: Arc<dyn CoreEventSink>, file: Option<StateFile>) -> io::Result<Self> {
        let state = match &file {
            Some(f) => f.load()?,
            None => None,
        }
        .unwrap_or(PersistedState {
            version: STATE_VERSION,
            ..Default::default()
        });
        let shared = Arc::new(Shared {
            inner: Mutex::new(Inner {
                route_epoch: 0,
                pending: false,
                shutdown: false,
                state,
            }),
            wake: Condvar::new(),
        });
        let (persister, writer) = match file {
            Some(file) => {
                let p = Arc::new(Persister::new(file, shared.lock().state.generation));
                let (s, w) = (shared.clone(), p.clone());
                let handle = std::thread::Builder::new()
                    .name("ozma-core-state-writer".into())
                    .spawn(move || run_writer(s, w))?;
                (Some(p), Some(handle))
            }
            None => (None, None),
        };
        Ok(NodeRegistry {
            shared,
            config,
            sink,
            persister,
            writer: Mutex::new(writer),
            routing: OnceLock::new(),
        })
    }

    /// An in-memory registry (tests, or a core without a state directory).
    pub fn in_memory(config: RegistryConfig, sink: Arc<dyn CoreEventSink>) -> Self {
        Self::open(config, sink, None).expect("no file to load")
    }

    pub fn config(&self) -> &RegistryConfig {
        &self.config
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.shared.lock()
    }

    /// Attach the input path (once, at startup). It receives the current
    /// route at once (the persisted focus, D4), then every change.
    pub fn set_input_routing(&self, routing: Arc<dyn InputRouting>) -> Result<(), Arc<dyn InputRouting>> {
        let mut g = self.lock();
        self.routing.set(routing)?;
        g.route_epoch += 1;
        if let Some(r) = self.routing.get() {
            r.route_changed(g.route_epoch, route_of(&g.state).as_ref());
        }
        Ok(())
    }

    /// Run `f` on a copy of the state; persist the copy (a focus-only
    /// change: hand it to the writer thread instead), install it, publish
    /// the events `f` queued and deliver a changed input route. An error
    /// from `f` or from a synchronous persist leaves the state untouched and
    /// publishes nothing.
    pub(crate) fn commit<R, E>(
        &self,
        f: impl FnOnce(&mut PersistedState, &mut Vec<CoreEvent>) -> Result<R, E>,
        persist_error: impl FnOnce(io::Error) -> E,
    ) -> Result<R, E> {
        let mut g = self.lock();
        let mut next = g.state.clone();
        let mut out = Vec::new();
        let r = f(&mut next, &mut out)?;
        if next != g.state {
            next.generation = g.state.generation + 1;
            if let Some(p) = &self.persister {
                if focus_only(&g.state, &next) {
                    g.pending = true;
                    self.shared.wake.notify_one();
                } else {
                    p.write(&next).map_err(persist_error)?;
                }
            }
        }
        let route = self.routing.get().map(|r| (r, route_of(&g.state), route_of(&next)));
        g.state = next;
        for e in &out {
            self.sink.publish(e);
        }
        if let Some((routing, old, new)) = route {
            if old != new {
                g.route_epoch += 1;
                routing.route_changed(g.route_epoch, new.as_ref());
            }
        }
        Ok(r)
    }

    fn mutate<R>(
        &self,
        f: impl FnOnce(&mut PersistedState, &mut Vec<CoreEvent>) -> Result<R, NodeError>,
    ) -> Result<R, NodeError> {
        self.commit(f, NodeError::persist)
    }

    /// Write everything not yet on disk: a pending focus change or
    /// heartbeats. Returns once the file holds at least the state as of the
    /// call. Shutdown calls this (dropping the registry does too).
    pub fn flush(&self) -> io::Result<()> {
        let Some(p) = &self.persister else {
            return Ok(());
        };
        let snapshot = {
            let g = self.lock();
            if g.state.generation <= p.stats().0 {
                return Ok(());
            }
            g.state.clone()
        };
        p.write(&snapshot).map(|_| ())
    }

    pub fn persist_stats(&self) -> PersistStats {
        let generation = self.lock().state.generation;
        let (durable_generation, writes) = match &self.persister {
            Some(p) => p.stats(),
            None => (generation, 0),
        };
        PersistStats {
            generation,
            durable_generation,
            writes,
        }
    }

    #[cfg(test)]
    pub(crate) fn set_write_hook(&self, hook: super::writer::Hook) {
        if let Some(p) = &self.persister {
            *p.hook.lock().unwrap() = Some(hook);
        }
    }

    // ── Queries ─────────────────────────────────────────────────────────────

    pub fn get(&self, node_id: &str) -> Option<NodeInfo> {
        self.lock().state.nodes.iter().find(|n| n.id == node_id).cloned()
    }

    /// Nodes in registration order and the active node.
    pub fn list(&self) -> (Vec<NodeInfo>, Option<String>) {
        let g = self.lock();
        (g.state.nodes.clone(), g.state.focus.active_node_id.clone())
    }

    pub fn focus(&self) -> Focus {
        self.lock().state.focus.clone()
    }

    /// `AppState.snapshot()`: the legacy event-stream snapshot and status base.
    pub fn snapshot(&self) -> Value {
        let g = self.lock();
        let nodes: Map<String, Value> = g
            .state
            .nodes
            .iter()
            .map(|n| (n.id.clone(), Value::Object(n.legacy_dict())))
            .collect();
        json!({"nodes": nodes, "active_node_id": g.state.focus.active_node_id})
    }

    /// The reverse export to the Python layout (C5, rollback).
    pub fn python_layout(&self) -> PythonLayout {
        PythonLayout::from_state(&self.lock().state)
    }

    /// A copy of everything the registry persists.
    pub fn persisted(&self) -> PersistedState {
        self.lock().state.clone()
    }

    pub fn fallback_configured(&self) -> bool {
        matches!(self.config.fallback, FallbackToken::Enabled(ref t) if !t.trim().is_empty())
    }

    /// Who a node bearer token identifies: a per-node token, or the fallback.
    pub fn node_bearer_identity(&self, token: &str) -> Option<NodeBearer> {
        let token = token.trim();
        if token.is_empty() {
            return None;
        }
        if let Some(id) = self.lock().state.tokens.find_by_token(token) {
            return Some(NodeBearer::Node(id.to_string()));
        }
        match &self.config.fallback {
            FallbackToken::Enabled(t) if !t.is_empty() && ct_eq(t.trim().as_bytes(), token.as_bytes()) => {
                Some(NodeBearer::Controller)
            }
            _ => None,
        }
    }

    /// The bearer the core sends to a node's HTTP API (`node_api_headers`):
    /// the per-node token, else the fallback. Core-internal: node tokens are
    /// never returned to capabilities (contract `nodes.http`).
    pub fn node_api_token(&self, node_id: &str) -> Option<String> {
        if let Some(t) = self.lock().state.tokens.get(node_id) {
            return Some(t.to_string());
        }
        match &self.config.fallback {
            FallbackToken::Enabled(t) if !t.trim().is_empty() => Some(t.trim().to_string()),
            _ => None,
        }
    }

    /// For opt-in desktop evidence, never use a controller-wide credential.
    pub fn desktop_api_token(&self, node_id: &str) -> Option<String> {
        let guard = self.lock();
        let token = guard.state.tokens.get(node_id)?.trim();
        if token.is_empty() || matches!(&self.config.fallback, FallbackToken::Enabled(t) if ct_eq(t.trim().as_bytes(), token.as_bytes())) {
            return None;
        }
        Some(token.to_owned())
    }

    // ── Registration ────────────────────────────────────────────────────────

    /// Direct registration (`POST /api/v1/nodes/register`).
    ///
    /// `bearer` is an `Authorization: Bearer` credential, accepted in
    /// addition to the body's `api_token` as proof of the node's current token.
    pub fn register(&self, reg: NodeRegistration, bearer: Option<&str>) -> Result<RegisterOutcome, NodeError> {
        let auth = self.config.auth_enabled;
        self.mutate(|st, out| {
            let NodeRegistration { mut node, api_token } = reg;
            if node.registration_source.is_empty() {
                node.registration_source = "direct".into();
            }
            let id = node.id.clone();
            let index = st.nodes.iter().position(|n| n.id == id);
            if let Some(i) = index {
                let existing = &st.nodes[i];
                // D2: moving a node to another host needs its current token.
                if auth && existing.host != node.host {
                    match st.tokens.get(&id) {
                        Some(current) => {
                            let ok = [Some(api_token.as_str()), bearer]
                                .into_iter()
                                .flatten()
                                .any(|c| !c.is_empty() && ct_eq(current.as_bytes(), c.trim().as_bytes()));
                            if !ok {
                                return Err(NodeError::coded(
                                    403,
                                    "node_credential_required",
                                    "changing a registered node's host requires the node's current token",
                                ));
                            }
                        }
                        None if st.tokens.is_revoked(&id) => {
                            return Err(NodeError::coded(
                                403,
                                "node_token_revoked",
                                "the node's token is revoked; an administrator must rotate it before the node can move",
                            ));
                        }
                        None => {}
                    }
                }
                let existing = existing.clone();
                merge(&existing, &mut node);
            }
            let now = wall_seconds();
            if st.tokens.get(&id).is_none() && !st.tokens.is_revoked(&id) && !auth && !api_token.is_empty() {
                // Auth disabled: adopt the node's own API token, as Python does.
                // With auth enabled tokens are issued by the core only (D2).
                if st.tokens.set(&id, &api_token, TokenSource::Registration, now) {
                    st.layout.node_tokens_written = true;
                    out.push(token_event(&id, "set", "registration"));
                }
            }
            if str_set(&node.vm_guest_ip).is_none() {
                node.vm_guest_ip = st.meta.get(&id).and_then(|m| m.vm_guest_ip.clone());
            }
            if let Some(ip) = str_set(&node.vm_guest_ip) {
                st.meta.insert(id.clone(), NodeMeta { vm_guest_ip: Some(ip.to_string()) });
                st.layout.nodes_meta_written = true;
            }
            match index {
                Some(i) => st.nodes[i] = node.clone(),
                None => st.nodes.push(node.clone()),
            }
            let active = st.focus.active_node_id.clone();
            out.push(event(
                events::NODE_REGISTERED,
                json!({"node": node.view(active.as_deref()), "new": index.is_none()}),
            ));
            // Auth enabled: mint an enrollment token for a node without one.
            // D1: a revocation tombstone holds; no token is minted until an
            // administrator rotates the token or discovery forgets the node.
            let mut enrollment_token = None;
            if auth && st.tokens.get(&id).is_none() && !st.tokens.is_revoked(&id) {
                let token = generate_token();
                st.tokens.set(&id, &token, TokenSource::Enrollment, now);
                st.layout.node_tokens_written = true;
                out.push(token_event(&id, "set", "enrollment"));
                enrollment_token = Some(token);
            }
            Ok(RegisterOutcome {
                node,
                new: index.is_none(),
                enrollment_token,
            })
        })
    }

    /// Discovery upsert (`nodes.upsert`, legacy `AppState.add_node` from mDNS).
    /// Never adopts or mints tokens.
    pub fn upsert(&self, reg: NodeRegistration) -> Result<(bool, NodeInfo), NodeError> {
        self.mutate(|st, out| {
            let mut node = reg.node;
            let id = node.id.clone();
            let index = st.nodes.iter().position(|n| n.id == id);
            if let Some(i) = index {
                let existing = st.nodes[i].clone();
                merge(&existing, &mut node);
            }
            if str_set(&node.vm_guest_ip).is_none() {
                node.vm_guest_ip = st.meta.get(&id).and_then(|m| m.vm_guest_ip.clone());
            }
            if let Some(ip) = str_set(&node.vm_guest_ip) {
                st.meta.insert(id.clone(), NodeMeta { vm_guest_ip: Some(ip.to_string()) });
                st.layout.nodes_meta_written = true;
            }
            match index {
                Some(i) => st.nodes[i] = node.clone(),
                None => st.nodes.push(node.clone()),
            }
            let active = st.focus.active_node_id.clone();
            out.push(event(
                events::NODE_REGISTERED,
                json!({"node": node.view(active.as_deref()), "new": index.is_none()}),
            ));
            Ok((index.is_none(), node))
        })
    }

    /// Heartbeat from a directly registered node, without a credential.
    /// `NotFound` tells the node to register again (the registry persists,
    /// so this happens only for a node the controller removed or never knew).
    pub fn heartbeat(&self, node_id: &str) -> Result<(), NodeError> {
        self.heartbeat_with_bearer(node_id, None).map(|_| ())
    }

    /// Heartbeat with the node's `Authorization: Bearer` credential, if any
    /// (N3). Liveness never depends on the credential: a known node's
    /// `last_seen` moves and `node.heartbeat` is published whatever the
    /// verdict, so a bearer can't make a heartbeat count less than none.
    ///
    /// The bearer is compared in constant time with this node's own active
    /// token only, never looked up among other nodes' tokens, so a
    /// heartbeat cannot tell which node a token belongs to. With auth off
    /// the bearer is ignored ([`HeartbeatToken::NotChecked`]).
    pub fn heartbeat_with_bearer(&self, node_id: &str, bearer: Option<&str>) -> Result<HeartbeatToken, NodeError> {
        let mut g = self.lock();
        let verdict = {
            let tokens = &g.state.tokens;
            match bearer.map(str::trim).filter(|b| !b.is_empty()) {
                _ if !self.config.auth_enabled => HeartbeatToken::NotChecked,
                None => HeartbeatToken::NotChecked,
                Some(_) if tokens.is_revoked(node_id) => HeartbeatToken::Revoked,
                Some(b) => match tokens.get(node_id) {
                    Some(current) if ct_eq(current.as_bytes(), b.as_bytes()) => HeartbeatToken::Valid,
                    Some(_) => HeartbeatToken::Mismatch,
                    None => HeartbeatToken::NotChecked,
                },
            }
        };
        let Some(node) = g.state.nodes.iter_mut().find(|n| n.id == node_id) else {
            return Err(NodeError::not_found());
        };
        node.last_seen = monotonic_seconds();
        g.state.generation += 1;
        self.sink.publish(&event(
            events::NODE_HEARTBEAT,
            json!({"node_id": node_id, "at_ms": wall_ms()}),
        ));
        Ok(verdict)
    }

    /// Remove a node (`nodes.remove`, discovery only). Clears focus when the
    /// node was active and publishes `focus.changed` (D9). `forget_token`
    /// also deletes its token and tombstone. Returns whether it was present.
    pub fn remove(&self, node_id: &str, forget_token: bool) -> Result<bool, NodeError> {
        self.mutate(|st, out| {
            let index = st.nodes.iter().position(|n| n.id == node_id);
            if let Some(i) = index {
                st.nodes.remove(i);
                out.push(event(events::NODE_REMOVED, json!({"node_id": node_id, "reason": "removed"})));
            }
            // D9: clearing focus publishes focus.changed.
            out.extend(crate::focus::state::node_removed(st, node_id));
            if forget_token && st.tokens.forget(node_id) {
                st.layout.node_tokens_written = true;
                out.push(token_event(node_id, "forgotten", "cleanup"));
            }
            Ok(index.is_some())
        })
    }

    /// `nodes.update_display_outputs` (core minor 3): replace the cached
    /// `display_outputs` of one node; nothing else changes. Publishes
    /// `node.updated` with `fields: ["display_outputs"]` when the value
    /// changed. Returns whether it changed and the node.
    pub fn update_display_outputs(&self, node_id: &str, outputs: Vec<Map<String, Value>>) -> Result<(bool, NodeInfo), NodeError> {
        self.mutate(|st, out| {
            let active = st.focus.active_node_id.clone();
            let node = st.nodes.iter_mut().find(|n| n.id == node_id).ok_or_else(NodeError::not_found)?;
            let changed = node.display_outputs != outputs;
            if changed {
                node.display_outputs = outputs;
                out.push(updated_event(node, &["display_outputs"], active.as_deref()));
            }
            Ok((changed, node.clone()))
        })
    }

    /// `nodes.update_audio_ports` (core minor 4): `Some(None)` clears a
    /// port, `None` keeps it. Publishes `node.updated` with the changed
    /// fields when a value changed.
    pub fn update_audio_ports(
        &self,
        node_id: &str,
        audio_vban_port: Option<Option<i64>>,
        mic_vban_port: Option<Option<i64>>,
    ) -> Result<(bool, NodeInfo), NodeError> {
        self.mutate(|st, out| {
            let active = st.focus.active_node_id.clone();
            let node = st.nodes.iter_mut().find(|n| n.id == node_id).ok_or_else(NodeError::not_found)?;
            let mut fields = Vec::new();
            if let Some(v) = audio_vban_port {
                if node.audio_vban_port != v {
                    node.audio_vban_port = v;
                    fields.push("audio_vban_port");
                }
            }
            if let Some(v) = mic_vban_port {
                if node.mic_vban_port != v {
                    node.mic_vban_port = v;
                    fields.push("mic_vban_port");
                }
            }
            if !fields.is_empty() {
                out.push(updated_event(node, &fields, active.as_deref()));
            }
            Ok((!fields.is_empty(), node.clone()))
        })
    }

    /// NODE-LIVENESS (core minor 3): evict nodes not refreshed in time, by
    /// `registration_source`: `mdns` and `auto_configure` after two requery
    /// intervals without `nodes.upsert`, `direct` and `phone` after six
    /// without a heartbeat or re-registration. Each eviction publishes
    /// `node.removed` with `reason: evicted` (and `focus.changed` when the
    /// node was active). Returns the evicted IDs.
    pub fn evict_stale(&self, requery_interval_s: f64) -> Result<Vec<String>, NodeError> {
        let now = monotonic_seconds();
        let stale = |n: &NodeInfo| {
            let factor = match n.source() {
                "mdns" | "auto_configure" => 2.0,
                _ => 6.0,
            };
            now - n.last_seen > factor * requery_interval_s
        };
        if !self.lock().state.nodes.iter().any(stale) {
            return Ok(Vec::new());
        }
        self.mutate(|st, out| {
            let gone: Vec<String> = st.nodes.iter().filter(|n| stale(n)).map(|n| n.id.clone()).collect();
            st.nodes.retain(|n| !gone.contains(&n.id));
            for id in &gone {
                out.push(event(events::NODE_REMOVED, json!({"node_id": id, "reason": "evicted"})));
                out.extend(crate::focus::state::node_removed(st, id));
            }
            Ok(gone)
        })
    }

    // ── Tokens ──────────────────────────────────────────────────────────────

    fn known(st: &PersistedState, node_id: &str) -> bool {
        st.nodes.iter().any(|n| n.id == node_id) || st.tokens.knows(node_id)
    }

    /// Token metadata. D8: works for a stored token or tombstone whose node
    /// is not registered; 404 only when neither the registry nor the store
    /// knows the node.
    pub fn token_metadata(&self, node_id: &str) -> Result<TokenMetadata, NodeError> {
        let g = self.lock();
        if !Self::known(&g.state, node_id) {
            return Err(NodeError::not_found());
        }
        Ok(g.state.tokens.metadata(node_id))
    }

    /// Set or rotate a node token (`PUT /nodes/{id}/token`). A blank or
    /// missing token is generated. D1: replacing a revocation tombstone
    /// needs an admin principal.
    pub fn rotate_token(&self, node_id: &str, supplied: Option<&str>, by: &Principal) -> Result<RotateOutcome, NodeError> {
        self.mutate(|st, out| {
            if !Self::known(st, node_id) {
                return Err(NodeError::not_found());
            }
            if st.tokens.is_revoked(node_id) && !by.has(super::auth::Scope::Admin) {
                return Err(NodeError::coded(
                    403,
                    "admin_required",
                    "replacing a revoked node token requires admin scope",
                ));
            }
            let supplied = supplied.map(str::trim).filter(|s| !s.is_empty());
            let generated = supplied.is_none().then(generate_token);
            let token = supplied.map(str::to_string).or_else(|| generated.clone()).unwrap_or_default();
            let changed = st.tokens.set(node_id, &token, TokenSource::Rotation, wall_seconds());
            if changed {
                st.layout.node_tokens_written = true;
                out.push(token_event(node_id, "set", "rotation"));
            }
            Ok(RotateOutcome {
                generated,
                changed,
                metadata: st.tokens.metadata(node_id),
            })
        })
    }

    /// Revoke a node token with a tombstone (`DELETE /nodes/{id}/token`).
    /// D8: works whether or not the node is registered.
    pub fn revoke_token(&self, node_id: &str) -> Result<(bool, TokenMetadata), NodeError> {
        self.mutate(|st, out| {
            if !Self::known(st, node_id) {
                return Err(NodeError::not_found());
            }
            let cleared = st.tokens.clear(node_id);
            if cleared {
                st.layout.node_tokens_written = true;
                out.push(token_event(node_id, "cleared", "operator"));
            }
            Ok((cleared, st.tokens.metadata(node_id)))
        })
    }

    // ── Controller-owned node fields ────────────────────────────────────────

    fn with_node<R>(
        &self,
        node_id: &str,
        f: impl FnOnce(&mut NodeInfo, &[NodeInfo], &mut Vec<CoreEvent>, Option<&str>) -> Result<R, NodeError>,
    ) -> Result<R, NodeError> {
        self.mutate(|st, out| {
            let i = st.nodes.iter().position(|n| n.id == node_id).ok_or_else(NodeError::not_found)?;
            let others = st.nodes.clone();
            let active = st.focus.active_node_id.clone();
            f(&mut st.nodes[i], &others, out, active.as_deref())
        })
    }

    pub fn set_machine_class(&self, node_id: &str, machine_class: &str) -> Result<(), NodeError> {
        self.with_node(node_id, |node, _, out, active| {
            if !MACHINE_CLASSES.contains(&machine_class) {
                return Err(NodeError::detail(
                    400,
                    "Invalid machine_class. Must be: workstation, server, kiosk, camera",
                ));
            }
            if node.machine_class != machine_class {
                node.machine_class = machine_class.to_string();
                out.push(updated_event(node, &["machine_class"], active));
            }
            Ok(())
        })
    }

    /// Set the owner. Python semantics (D11 is not fixed here): write scope,
    /// no user check, no per-node permission.
    pub fn set_owner(&self, node_id: &str, user_id: &str, changed_by: &str) -> Result<(), NodeError> {
        self.with_node(node_id, |node, _, out, active| {
            let old = std::mem::replace(&mut node.owner_id, user_id.to_string());
            out.push(event(
                events::SEAT_OWNER_CHANGED,
                json!({"node_id": node.id, "old_owner": old, "new_owner": user_id, "changed_by": changed_by, "timestamp": wall_seconds()}),
            ));
            if old != user_id {
                out.push(updated_event(node, &["owner_id"], active));
            }
            Ok(())
        })
    }

    fn require_share_admin(node: &NodeInfo, by: &Principal, nodes: &[NodeInfo], what: &str) -> Result<(), NodeError> {
        if !node.owner_id.is_empty() && !by.user_id.is_empty() && !check_node_permission(node, &by.user_id, "admin", nodes) {
            return Err(NodeError::detail(403, format!("Admin permission required to {what}")));
        }
        Ok(())
    }

    pub fn share(&self, node_id: &str, user_id: &str, permission: &str, by: &Principal) -> Result<(), NodeError> {
        self.with_node(node_id, |node, nodes, out, _| {
            if user_id.is_empty() {
                return Err(NodeError::detail(400, "user_id is required"));
            }
            if !["use", "manage", "admin"].contains(&permission) {
                return Err(NodeError::detail(400, "permission must be use, manage, or admin"));
            }
            Self::require_share_admin(node, by, nodes, "share")?;
            if !node.shared_with.iter().any(|u| u == user_id) {
                node.shared_with.push(user_id.to_string());
            }
            node.share_permissions.insert(user_id.into(), json!(permission));
            out.push(event(
                events::SEAT_SHARED,
                json!({"node_id": node.id, "user_id": user_id, "permission": permission, "shared_by": by.user_id_or_admin(), "timestamp": wall_seconds()}),
            ));
            Ok(())
        })
    }

    pub fn unshare(&self, node_id: &str, user_id: &str, by: &Principal) -> Result<(), NodeError> {
        self.with_node(node_id, |node, nodes, out, _| {
            if !node.shared_with.iter().any(|u| u == user_id) {
                return Err(NodeError::detail(404, "User not in share list"));
            }
            Self::require_share_admin(node, by, nodes, "revoke share")?;
            node.shared_with.retain(|u| u != user_id);
            node.share_permissions.remove(user_id);
            out.push(event(
                events::SEAT_UNSHARED,
                json!({"node_id": node.id, "user_id": user_id, "revoked_by": by.user_id_or_admin(), "timestamp": wall_seconds()}),
            ));
            Ok(())
        })
    }

    pub fn update_share(&self, node_id: &str, user_id: &str, permission: &Value, by: &Principal) -> Result<String, NodeError> {
        self.with_node(node_id, |node, nodes, _, _| {
            if !node.shared_with.iter().any(|u| u == user_id) {
                return Err(NodeError::detail(404, "User not in share list"));
            }
            let permission = permission.as_str().filter(|p| ["use", "manage", "admin"].contains(p));
            let Some(permission) = permission else {
                return Err(NodeError::detail(400, "permission must be use, manage, or admin"));
            };
            Self::require_share_admin(node, by, nodes, "update share")?;
            node.share_permissions.insert(user_id.into(), json!(permission));
            Ok(permission.to_string())
        })
    }

    /// `PUT /nodes/{id}/seats` (`update_seat_config_with_warnings`).
    /// `Err` with status 409 carries the warning document as the body.
    pub fn set_seats(&self, node_id: &str, body: &Map<String, Value>, by: &Principal) -> Result<(i64, Map<String, Value>), NodeError> {
        self.with_node(node_id, |node, nodes, out, active| {
            let seats = match body.get("seats") {
                Some(Value::Number(n)) => n.as_i64().filter(|s| (1..=8).contains(s)),
                _ => None,
            };
            let Some(seats) = seats else {
                return Err(NodeError::detail(400, "seats must be an integer 1-8"));
            };
            let confirm = body.get("confirm").map(truthy).unwrap_or(false);
            if seats < node.seat_count {
                let warnings = reduce_seat_warnings(nodes, node, seats);
                if !confirm && !warnings.is_empty() {
                    let affected: usize = warnings
                        .iter()
                        .map(|w| usize::from(!w["owner"].is_null()) + w["shared_with"].as_array().map_or(0, Vec::len))
                        .sum();
                    return Err(NodeError {
                        status: 409,
                        body: json!({
                            "warnings": warnings,
                            "confirm_required": true,
                            "confirm_message": format!(
                                "Reducing seats will remove {} seat(s) affecting {affected} user(s). Send confirm:true to proceed.",
                                node.seat_count - seats
                            ),
                        }),
                    });
                }
                if confirm && !warnings.is_empty() {
                    out.push(event(
                        events::SEAT_DESTROYING_WARNING,
                        json!({"node_id": node.id, "warnings": warnings, "confirmed_by": by.user_id_or_admin(), "timestamp": wall_seconds()}),
                    ));
                }
            }
            let profiles = match body.get("profiles") {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Array(p)) => p.clone(),
                Some(_) => return Err(NodeError::detail(400, "profiles must be a list")),
            };
            if !profiles.is_empty() && profiles.len() as i64 != seats {
                return Err(NodeError::detail(400, "profiles length must match seats count"));
            }
            node.seat_count = seats;
            let mut config = Map::new();
            config.insert("seats".into(), json!(seats));
            config.insert("profiles".into(), Value::Array(profiles));
            node.seat_config = config.clone();
            out.push(updated_event(node, &["seat_count", "seat_config"], active));
            Ok((seats, config))
        })
    }
}

impl Drop for NodeRegistry {
    /// Stop the writer thread and write what it had not written yet.
    fn drop(&mut self) {
        self.lock().shutdown = true;
        self.shared.wake.notify_all();
        let handle = self.writer.get_mut().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(h) = handle {
            let _ = h.join();
        }
        if let Err(e) = self.flush() {
            tracing::error!(error = %e, "node registry state not flushed on shutdown");
        }
    }
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

impl Principal {
    /// `ctx.user_id or "admin"` as Python records actors in events.
    pub fn user_id_or_admin(&self) -> String {
        if self.user_id.is_empty() {
            "admin".into()
        } else {
            self.user_id.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    //! Forced interleavings of the focus writer and registry commits (C3.1).
    use std::sync::mpsc;
    use std::time::Instant;

    use super::super::events::NullSink;
    use super::super::writer::Stage;
    use super::*;
    use crate::focus::{FocusOwner, NoRouting};

    const A: &str = "a";
    const B: &str = "b";

    fn open(dir: &std::path::Path) -> Arc<NodeRegistry> {
        Arc::new(NodeRegistry::open(RegistryConfig::default(), Arc::new(NullSink), Some(StateFile::in_state_dir(dir))).unwrap())
    }

    fn add(reg: &NodeRegistry, id: &str) {
        reg.upsert(NodeRegistration {
            node: NodeInfo::new(id, "192.0.2.1"),
            api_token: String::new(),
        })
        .unwrap();
    }

    fn on_disk(dir: &std::path::Path) -> PersistedState {
        StateFile::in_state_dir(dir).load().unwrap().unwrap()
    }

    fn ids(st: &PersistedState) -> Vec<&str> {
        st.nodes.iter().map(|n| n.id.as_str()).collect()
    }

    /// Pauses the first call at `stage` made by the writer thread until the
    /// returned sender is used; reports the pause on the returned receiver.
    fn pause_writer_once(reg: &NodeRegistry, stage: Stage) -> (mpsc::Receiver<u64>, mpsc::Sender<()>) {
        let (paused_tx, paused_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let once = Mutex::new(Some((paused_tx, release_rx)));
        reg.set_write_hook(Arc::new(move |s, generation| {
            if s != stage || std::thread::current().name() != Some("ozma-core-state-writer") {
                return;
            }
            let taken = once.lock().unwrap().take();
            if let Some((paused, release)) = taken {
                paused.send(generation).unwrap();
                release.recv().unwrap();
            }
        }));
        (paused_rx, release_tx)
    }

    fn settle(reg: &NodeRegistry) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while reg.persist_stats().durable_generation < reg.persist_stats().generation {
            assert!(Instant::now() < deadline, "writer did not catch up");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn a_stale_focus_snapshot_never_clobbers_a_newer_registry_commit() {
        let dir = tempfile::tempdir().unwrap();
        let reg = open(dir.path());
        add(&reg, A);
        add(&reg, B);
        let focus = FocusOwner::new(reg.clone(), Arc::new(NoRouting));
        let (paused, release) = pause_writer_once(&reg, Stage::Snapshot);

        focus.activate(A, Some("one")).unwrap();
        let stale = paused.recv().unwrap(); // the writer holds a snapshot of focus A
        focus.activate(B, Some("two")).unwrap();
        // Focus-only: memory moved, the file did not.
        assert_eq!(reg.focus().active_node_id.as_deref(), Some(B));
        assert_eq!(on_disk(dir.path()).focus.active_node_id, None);

        add(&reg, "c"); // registry commit: written before it returns
        let file = on_disk(dir.path());
        assert_eq!(ids(&file), [A, B, "c"]);
        assert_eq!(file.focus.active_node_id.as_deref(), Some(B), "the commit carries the newest focus");
        assert_eq!(file.focus.scenario_id.as_deref(), Some("two"));
        assert!(file.generation > stale);

        release.send(()).unwrap();
        settle(&reg);
        reg.flush().unwrap();
        let file = on_disk(dir.path());
        assert_eq!(ids(&file), [A, B, "c"], "the stale focus write was skipped");
        assert_eq!(file.focus.active_node_id.as_deref(), Some(B));
        assert_eq!(file.generation, reg.persist_stats().generation);
    }

    #[test]
    fn a_registry_commit_waits_for_an_in_flight_focus_write_and_lands_after_it() {
        let dir = tempfile::tempdir().unwrap();
        let reg = open(dir.path());
        add(&reg, A);
        add(&reg, B);
        let focus = FocusOwner::new(reg.clone(), Arc::new(NoRouting));
        let (paused, release) = pause_writer_once(&reg, Stage::Locked);

        focus.activate(A, None).unwrap();
        let in_flight = paused.recv().unwrap(); // the writer holds the file lock
        let r = reg.clone();
        let remove = std::thread::spawn(move || r.remove(B, false).unwrap());
        std::thread::sleep(Duration::from_millis(50));
        assert!(!remove.is_finished(), "the registry commit waits for the file");

        release.send(()).unwrap();
        assert!(remove.join().unwrap());
        let file = on_disk(dir.path());
        assert_eq!(ids(&file), [A], "the removal is on disk when it returns");
        assert_eq!(file.focus.active_node_id.as_deref(), Some(A));
        assert_eq!(file.generation, in_flight + 1);
    }

    #[test]
    fn removing_the_active_node_is_persisted_before_it_returns() {
        let dir = tempfile::tempdir().unwrap();
        let reg = open(dir.path());
        add(&reg, A);
        let focus = FocusOwner::new(reg.clone(), Arc::new(NoRouting));
        // Hold the writer so the focus switch is only in memory.
        let (paused, release) = pause_writer_once(&reg, Stage::Snapshot);
        focus.activate(A, Some("bound")).unwrap();
        paused.recv().unwrap();
        reg.remove(A, false).unwrap();
        let file = on_disk(dir.path());
        assert!(file.nodes.is_empty());
        assert_eq!(file.focus, Focus::default(), "focus and its bound scenario cleared on disk");
        assert_eq!(reg.persist_stats().durable_generation, reg.persist_stats().generation);
        release.send(()).unwrap();
    }

    #[test]
    fn heartbeats_wait_for_the_next_write() {
        let dir = tempfile::tempdir().unwrap();
        let reg = open(dir.path());
        add(&reg, A);
        let writes = reg.persist_stats().writes;
        reg.heartbeat(A).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        let s = reg.persist_stats();
        assert_eq!(s.writes, writes, "a heartbeat does not wake the writer");
        assert!(s.durable_generation < s.generation);
        reg.flush().unwrap();
        assert_eq!(reg.persist_stats().durable_generation, reg.persist_stats().generation);
    }

    #[test]
    fn focus_only_classification() {
        let mut old = PersistedState::default();
        old.nodes.push(NodeInfo::new(A, "192.0.2.1"));
        let mut next = old.clone();
        next.focus.active_node_id = Some(A.into());
        next.generation = 7;
        assert!(focus_only(&old, &next));
        next.nodes.clear();
        assert!(!focus_only(&old, &next), "focus and nodes together are a registry change");
    }
}
