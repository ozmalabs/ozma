// SPDX-License-Identifier: AGPL-3.0-only
//! The node registry: `AppState` node lifecycle, tokens and focus.
//!
//! All state sits behind one mutex. A mutation runs on a copy; the copy is
//! persisted (when a state file is configured) and only then installed, so
//! memory never runs ahead of disk. Events are published after the install,
//! still under the lock, so subscribers see them in state order.
//! Heartbeats only move `last_seen`; they mark the state dirty instead of
//! writing, and the next write or [`NodeRegistry::flush`] stores it.
//!
//! Focus lives in the same state and is written only by [`crate::focus`]
//! (through [`NodeRegistry::commit`]). After a commit that changes the input
//! route, the attached [`InputRouting`] hook gets the new route, still under
//! the lock, so deliveries follow commit order.

use std::io;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use serde_json::{json, Map, Value};

use super::auth::Principal;
use super::clock::{monotonic_seconds, wall_ms, wall_seconds};
use super::events::{self, CoreEvent, CoreEventSink};
use super::info::{int_set, str_set, NodeInfo, MACHINE_CLASSES};
use super::registration::{NodeRegistration, ValidationIssue};
use super::store::{NodeMeta, PersistedState, PythonLayout, StateFile, STATE_VERSION};
use super::tokens::{ct_eq, generate_token, TokenMetadata, TokenSource};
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

struct Inner {
    state: PersistedState,
    dirty: bool,
    /// Input-route deliveries so far.
    route_epoch: u64,
}

pub struct NodeRegistry {
    inner: Mutex<Inner>,
    config: RegistryConfig,
    sink: Arc<dyn CoreEventSink>,
    file: Option<StateFile>,
    routing: OnceLock<Arc<dyn InputRouting>>,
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
        Ok(NodeRegistry {
            inner: Mutex::new(Inner {
                state,
                dirty: false,
                route_epoch: 0,
            }),
            config,
            sink,
            file,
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
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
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

    /// Run `f` on a copy of the state; persist the copy, install it, publish
    /// the events `f` queued and deliver a changed input route. An error
    /// from `f` or from persisting leaves the state untouched and publishes
    /// nothing.
    pub(crate) fn commit<R, E>(
        &self,
        f: impl FnOnce(&mut PersistedState, &mut Vec<CoreEvent>) -> Result<R, E>,
        persist_error: impl FnOnce(io::Error) -> E,
    ) -> Result<R, E> {
        let mut g = self.lock();
        let mut next = g.state.clone();
        let mut out = Vec::new();
        let r = f(&mut next, &mut out)?;
        if next != g.state || g.dirty {
            if let Some(file) = &self.file {
                file.save(&next).map_err(persist_error)?;
            }
            g.dirty = false;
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

    /// Write a pending heartbeat-only change.
    pub fn flush(&self) -> io::Result<()> {
        let mut g = self.lock();
        if g.dirty {
            if let Some(file) = &self.file {
                file.save(&g.state)?;
            }
            g.dirty = false;
        }
        Ok(())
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

    // ── Registration ────────────────────────────────────────────────────────

    /// Direct registration (`POST /api/v1/nodes/register`).
    ///
    /// `bearer` is an `Authorization: Bearer` credential, accepted in
    /// addition to the body's `api_token` as proof of the node's current token.
    pub fn register(&self, reg: NodeRegistration, bearer: Option<&str>) -> Result<RegisterOutcome, NodeError> {
        let auth = self.config.auth_enabled;
        self.mutate(|st, out| {
            let NodeRegistration { mut node, api_token } = reg;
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

    /// Heartbeat from a directly registered node. `NotFound` tells the node
    /// to register again (the registry persists, so this happens only for a
    /// node the controller removed or never knew).
    pub fn heartbeat(&self, node_id: &str) -> Result<(), NodeError> {
        let mut g = self.lock();
        let Some(node) = g.state.nodes.iter_mut().find(|n| n.id == node_id) else {
            return Err(NodeError::not_found());
        };
        node.last_seen = monotonic_seconds();
        g.dirty = true;
        self.sink.publish(&event(
            events::NODE_HEARTBEAT,
            json!({"node_id": node_id, "at_ms": wall_ms()}),
        ));
        Ok(())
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
