// SPDX-License-Identifier: AGPL-3.0-only
//! The input-routing hook: how a focus switch reaches the HID path.
//!
//! In Python, `HIDForwarder._send_udp` reads `state.get_active_node()` for
//! every packet and sends the sealed report to `(node.host, node.port)`;
//! `_active_vnc_node_id` uses `vnc_host`/`vnc_port` for VNC-backed nodes.
//! Focus is therefore a routing decision only: which node the next input
//! report goes to. USB never moves. The controller's own gadget (when it has
//! one), the nodes' gadgets and every host's view of its USB devices stay as
//! they are across a switch.
//!
//! [`InputRouting`] carries exactly that decision. The input capability (or
//! the in-process HID path) implements it; the core calls it after every
//! committed change to the route: a focus switch, the active node leaving,
//! or the active node re-registering with another address. A switch to the
//! node that is already active does not change the route and is not
//! delivered. The hook receives an address and nothing else, so it has no
//! means to reach USB or gadget state through the core.

use serde::Serialize;

use crate::nodes::info::NodeInfo;
use crate::nodes::store::PersistedState;

/// Where input reports go: the active node's transport address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InputTarget {
    pub node_id: String,
    /// UDP destination of the sealed HID reports (`node.host`, `node.port`).
    pub host: String,
    pub port: i64,
    /// VNC endpoint for nodes driven over VNC (`node.vnc_host`, `vnc_port`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vnc: Option<(String, i64)>,
}

impl InputTarget {
    pub fn of(node: &NodeInfo) -> Self {
        let vnc = match (node.vnc_host.as_deref().filter(|h| !h.is_empty()), node.vnc_port.filter(|p| *p != 0)) {
            (Some(h), Some(p)) => Some((h.to_string(), p)),
            _ => None,
        };
        InputTarget {
            node_id: node.id.clone(),
            host: node.host.clone(),
            port: node.port,
            vnc,
        }
    }
}

/// The route derived from registry state: the active node's target, or none.
pub fn route_of(state: &PersistedState) -> Option<InputTarget> {
    let id = state.focus.active_node_id.as_deref()?;
    state.nodes.iter().find(|n| n.id == id).map(InputTarget::of)
}

/// Implemented by the input capability / HID path.
///
/// `route_changed` is called with the registry's lock held, in commit order,
/// after the change is installed and its events are published. For a
/// focus-only change that is before the state file is written (C3.1); for a
/// registry change (a removal, a re-registration) it is after. `epoch`
/// increases by one per delivery. The implementation must only record the
/// new route (swap a pointer, store an atomic); it must not block, perform
/// I/O or call back into the registry or the focus owner.
///
/// `None` means no active node: input is dropped (`no_active_node`), as in
/// Python.
pub trait InputRouting: Send + Sync {
    fn route_changed(&self, epoch: u64, target: Option<&InputTarget>);
}

/// No input path attached.
pub struct NoRouting;

impl InputRouting for NoRouting {
    fn route_changed(&self, _epoch: u64, _target: Option<&InputTarget>) {}
}

/// Keeps the latest route and every delivery (tests, the test server).
#[derive(Default)]
pub struct RecordingRouting {
    inner: std::sync::Mutex<RecordingInner>,
}

#[derive(Default)]
struct RecordingInner {
    current: Option<InputTarget>,
    epoch: u64,
    deliveries: Vec<(u64, Option<InputTarget>)>,
}

impl RecordingRouting {
    fn lock(&self) -> std::sync::MutexGuard<'_, RecordingInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn current(&self) -> (u64, Option<InputTarget>) {
        let g = self.lock();
        (g.epoch, g.current.clone())
    }

    pub fn deliveries(&self) -> Vec<(u64, Option<InputTarget>)> {
        self.lock().deliveries.clone()
    }
}

impl InputRouting for RecordingRouting {
    fn route_changed(&self, epoch: u64, target: Option<&InputTarget>) {
        let mut g = self.lock();
        g.current = target.cloned();
        g.epoch = epoch;
        // Bounded: the test server keeps the last 1024 deliveries.
        if g.deliveries.len() >= 1024 {
            g.deliveries.remove(0);
        }
        g.deliveries.push((epoch, target.cloned()));
    }
}
