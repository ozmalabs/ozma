// SPDX-License-Identifier: AGPL-3.0-only
//! Core node events (contract.md "Topics published by the core").
//!
//! The registry publishes through [`CoreEventSink`]. The production sink is
//! the `ozma_capability` [`Host`] bus (`Host::publish_core`, major 1), which
//! fans out to every capability and core subscriber. [`BroadcastSink`] serves
//! in-process consumers such as the legacy `/api/v1/events` stream.

use std::sync::{Arc, Mutex};

use ozma_capability::Host;
use serde_json::{Map, Value};
use tokio::sync::broadcast;

pub const TOPIC_PREFIX: &str = "org.ozma.controller.core.";
pub const NODE_REGISTERED: &str = "org.ozma.controller.core.node.registered";
pub const NODE_UPDATED: &str = "org.ozma.controller.core.node.updated";
pub const NODE_REMOVED: &str = "org.ozma.controller.core.node.removed";
pub const NODE_TOKEN_CHANGED: &str = "org.ozma.controller.core.node.token_changed";
pub const NODE_HEARTBEAT: &str = "org.ozma.controller.core.node.heartbeat";
pub const FOCUS_CHANGED: &str = "org.ozma.controller.core.focus.changed";
pub const SEAT_OWNER_CHANGED: &str = "org.ozma.controller.core.seat.owner_changed";
pub const SEAT_SHARED: &str = "org.ozma.controller.core.seat.shared";
pub const SEAT_UNSHARED: &str = "org.ozma.controller.core.seat.unshared";
pub const SEAT_DESTROYING_WARNING: &str = "org.ozma.controller.core.seat.destroying_warning";

/// Every topic this module publishes, all major 1.
pub const PUBLISHED_TOPICS: &[&str] = &[
    NODE_REGISTERED,
    NODE_UPDATED,
    NODE_REMOVED,
    NODE_TOKEN_CHANGED,
    NODE_HEARTBEAT,
    FOCUS_CHANGED,
    SEAT_OWNER_CHANGED,
    SEAT_SHARED,
    SEAT_UNSHARED,
    SEAT_DESTROYING_WARNING,
];

/// Core topic major for every event above.
pub const TOPIC_MAJOR: u32 = 1;

#[derive(Debug, Clone, PartialEq)]
pub struct CoreEvent {
    pub topic: String,
    pub data: Map<String, Value>,
}

impl CoreEvent {
    /// The legacy event-stream frame: `{"type": topic, ...data}`.
    pub fn frame(&self) -> Value {
        let mut m = self.data.clone();
        m.insert("type".into(), Value::String(self.topic.clone()));
        Value::Object(m)
    }
}

/// Where the registry publishes. Implementations must not block: the
/// registry publishes while it holds its state lock so events keep the order
/// of the state changes.
pub trait CoreEventSink: Send + Sync {
    fn publish(&self, event: &CoreEvent);
}

impl CoreEventSink for Host {
    fn publish(&self, event: &CoreEvent) {
        if let Err(err) = self.publish_core(&event.topic, TOPIC_MAJOR, event.data.clone()) {
            tracing::warn!(topic = %event.topic, error = %err, "core event not published");
        }
    }
}

impl<T: CoreEventSink + ?Sized> CoreEventSink for Arc<T> {
    fn publish(&self, event: &CoreEvent) {
        (**self).publish(event)
    }
}

/// Drops every event.
pub struct NullSink;

impl CoreEventSink for NullSink {
    fn publish(&self, _event: &CoreEvent) {}
}

/// Fan-out over a tokio broadcast channel; slow receivers lag, publishers
/// never wait.
#[derive(Clone)]
pub struct BroadcastSink {
    tx: broadcast::Sender<CoreEvent>,
}

impl BroadcastSink {
    pub fn new(capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(capacity.max(1));
        BroadcastSink { tx }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<CoreEvent> {
        self.tx.subscribe()
    }
}

impl CoreEventSink for BroadcastSink {
    fn publish(&self, event: &CoreEvent) {
        let _ = self.tx.send(event.clone());
    }
}

/// Publishes to several sinks in order.
#[derive(Default)]
pub struct FanoutSink {
    sinks: Vec<Arc<dyn CoreEventSink>>,
}

impl FanoutSink {
    pub fn new(sinks: Vec<Arc<dyn CoreEventSink>>) -> Self {
        FanoutSink { sinks }
    }
}

impl CoreEventSink for FanoutSink {
    fn publish(&self, event: &CoreEvent) {
        for s in &self.sinks {
            s.publish(event);
        }
    }
}

/// Keeps every event (tests).
#[derive(Default)]
pub struct RecordingSink {
    events: Mutex<Vec<CoreEvent>>,
}

impl RecordingSink {
    pub fn take(&self) -> Vec<CoreEvent> {
        std::mem::take(&mut *self.events.lock().unwrap_or_else(|e| e.into_inner()))
    }

    pub fn topics(&self) -> Vec<String> {
        self.take().into_iter().map(|e| e.topic).collect()
    }
}

impl CoreEventSink for RecordingSink {
    fn publish(&self, event: &CoreEvent) {
        self.events.lock().unwrap_or_else(|e| e.into_inner()).push(event.clone());
    }
}
