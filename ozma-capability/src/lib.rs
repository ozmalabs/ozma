// SPDX-License-Identifier: AGPL-3.0-only
//! Controller capability contract (`org.ozma.controller-capability/1`,
//! `org.ozma.capability-wire/1`, draft 1 revision 2) for the Rust core and
//! for Rust capabilities.
//!
//! * Contract types: [`manifest`], [`wire`], [`context`], [`fault`].
//! * Rules, each in its own module so a contract revision swaps one of them:
//!   [`naming`], [`routes`], [`scopes`], [`topics`], [`set`], [`signing`].
//! * Protocol state without I/O: [`protocol`], [`lifecycle`], [`receipts`],
//!   [`streams`].
//! * Runtime: [`host`] (core side), [`client`] (capability side),
//!   [`capability`] (what an author implements), [`transport`], [`edge`]
//!   (axum adapter) and [`workload`] (process supervision trait).
//! * Host leases: [`leases`] (lease table with fencing epochs, storage
//!   marker), until the contract delivers lease records (A4.4).

use std::future::Future;
use std::sync::Arc;

pub mod canonical;
pub mod capability;
pub mod client;
pub mod context;
pub mod edge;
pub mod edge_rules;
pub mod fault;
pub mod host;
pub mod leases;
pub mod lifecycle;
pub mod manifest;
pub mod naming;
pub mod protocol;
pub mod receipts;
pub mod routes;
pub mod scopes;
pub mod session;
pub mod set;
pub mod signing;
pub mod streams;
pub mod topics;
pub mod transport;
pub mod wire;
pub mod workload;

pub use capability::{
    Body, BodyError, Capability, Cx, EventDelivery, HandlerError, HttpRequest, HttpResponse,
    ResponseBody, RpcRequest, WebSocket, WsMessage,
};
pub use client::{CapabilityRuntime, CoreClient};
pub use fault::{http_status, Fault, FaultError};
pub use host::{Host, HostConfig};
pub use manifest::{Manifest, ManifestDocument, ManifestError};
pub use wire::Phase;

/// The rules a host or capability end applies. The default is revision 2.
#[derive(Clone)]
pub struct Rules {
    pub scopes: scopes::ScopeRule,
    pub routes: Arc<dyn routes::RouteMatcher>,
    pub topics: Arc<dyn topics::TopicMatcher>,
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            scopes: scopes::ScopeRule::Hierarchy,
            routes: Arc::new(routes::TemplateMatcher),
            topics: Arc::new(topics::WildcardTopics),
        }
    }
}

impl std::fmt::Debug for Rules {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rules").field("scopes", &self.scopes).finish()
    }
}

/// Spawn a named task. The name is attached as a tracing span, so every
/// event the task logs carries it (tokio's own task names need
/// `--cfg tokio_unstable`, which the workspace does not set).
pub fn spawn_named<F>(name: &str, future: F) -> tokio::task::JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    use tracing::Instrument;
    tokio::spawn(future.instrument(tracing::debug_span!("task", name = %name)))
}
