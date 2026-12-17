// SPDX-License-Identifier: AGPL-3.0-only
//! Node registry (C2): `controller/state.py`, `node_auth.py`, `node_tokens.py`,
//! `node_names.py` and the node, heartbeat and token routes of `api.py`.
//!
//! Behaviour follows the Python controller except for the defects the plan
//! fixes in the core (plan table "Python defects the Rust core fixes rather
//! than ports"):
//!
//! | ID | Python | Here |
//! |---|---|---|
//! | D1 | unauthenticated re-registration after revoke mints a new enrollment token and clears the tombstone | the tombstone holds until an admin rotates the token or discovery forgets the node ([`NodeRegistry::register`], [`NodeRegistry::rotate_token`]) |
//! | D2 | registration adopts a caller-chosen `api_token` and can move a node to another host | with auth enabled, tokens are issued by the core only and a host change needs the node's current token |
//! | D4 | registry and focus lost on restart | registry, focus (with the scenario that set it) and tokens live in one fsync'd state file ([`store`]) |
//! | D7 | 500 on malformed `display_outputs`, `camera_streams`, `pci_devices`, non-string heartbeat `node_id` | 400 / 422 ([`registration`]) |
//! | D8 | token routes 404 for a stored token whose node is absent | token routes act on stored tokens and tombstones regardless of presence |
//! | D9 | removing the active node publishes no focus event | `focus.changed` is published ([`crate::focus`]) |
//! | D10 | merged capabilities in hash-seed order | stable order: incoming order, then earlier-only entries |
//!
//! With auth disabled there is no credential to protect, so registration
//! keeps the Python token adoption (D2 applies to auth-enabled controllers).
//!
//! N3 (core-only, Python never sees a heartbeat bearer): with auth enabled a
//! heartbeat's `Authorization: Bearer` is checked against that node's own
//! token, and a revoked or superseded one is answered with 401 and
//! `ozma-node-action: drop-token` so the node stops accepting it within one
//! heartbeat interval. A heartbeat without a bearer is accepted as before
//! and confirms nothing ([`http`], [`NodeRegistry::heartbeat_with_bearer`]).

pub mod auth;
pub mod clock;
pub mod events;
pub mod http;
pub mod info;
pub mod names;
pub mod node_api;
pub mod protocol;
pub mod registration;
pub mod registry;
pub mod store;
pub(crate) mod writer;
pub mod tokens;

pub use auth::{AuthDisabled, Authenticator, Principal, Scope, StaticTokens};
pub use events::{BroadcastSink, CoreEvent, CoreEventSink, FanoutSink, NullSink, RecordingSink};
pub use http::{router, NodesHttp, RegistrationContext, RegistrationContributor};
pub use info::NodeInfo;
pub use node_api::{NodeHttp, NodeHttpError, NodeHttpRequest, NodeHttpResponse, ReqwestNodeHttp};
pub use protocol::{negotiate_protocol, PROTOCOL_MAJOR, PROTOCOL_MINOR};
pub use registration::{NodeRegistration, RegisterRequest};
pub use registry::{
    FallbackToken, Focus, HeartbeatToken, NodeBearer, NodeError, NodeRegistry, RegisterOutcome, RegistryConfig,
    PersistStats, RotateOutcome,
};
pub use store::{PythonLayout, StateFile};
pub use tokens::{TokenMetadata, TokenSource, TokenStore};
