// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Native terminal media client library for Ozma media.
//!
//! Layers:
//! - [`api`]: authenticated `/api/v1/media` controller client (no redirects,
//!   no credential-carrying media URLs, credential only in memory)
//! - [`intent`]: binding/sequence owner around `ozma-media-intent`
//! - [`lease`]: exclusive playback lease with 20s heartbeats and 60s TTL
//! - [`proxy`]: loopback-only authenticated media proxy for local players
//! - [`mpv`]: real mpv JSON IPC backend
//! - [`progress`]: controller + local progress persistence
//! - [`session`]: end-to-end playback orchestration
//! - [`cli`]: interactive terminal client

pub mod api;
pub mod cli;
pub mod intent;
pub mod lease;
pub mod mpv;
pub mod progress;
pub mod proxy;
pub mod session;
pub mod util;

pub use api::ApiClient;
pub use intent::IntentClient;
pub use lease::{LeaseConfig, LeaseManager, LeaseState};
pub use mpv::{MpvBackend, MpvConfig};
pub use progress::{LocalProgressStore, OwnedProgressTarget, ProgressIdentity};
pub use proxy::AuthProxy;
pub use session::{PlaybackSession, SessionConfig, SessionError, SessionStatus};
