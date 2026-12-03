// SPDX-License-Identifier: AGPL-3.0-only
//! Channel-oriented transport adapters for Ozma sessions.
//!
//! An Ozma session is not a socket. It is a set of typed, prioritised
//! [`ChannelId`]s carried by one [`SessionTransport`]. This crate provides the
//! transport contract, the channel map that both peers enforce, a deterministic
//! in-process [`loopback`] pair, the path-selection [`director`], and (behind
//! the default-on `quic` feature) a native QUIC adapter.
//!
//! The protocol vocabulary — [`ozma_protocol::ChannelDescriptor`],
//! [`ozma_protocol::TransportDescriptor`], [`ozma_protocol::SessionOffer`] and
//! [`ozma_protocol::ApiError`] — is owned by `ozma-protocol`; this crate only
//! adapts it to bytes and connections.

// The kernel QUIC adapter needs raw `setsockopt`/`getsockopt` and libquic FFI.
// It is the only module allowed to opt out of the crate-wide unsafe ban.
#![deny(unsafe_code)]

#[cfg(feature = "turn")]
pub mod candidate;
pub mod channel;
pub mod director;
pub mod error;
pub mod event;
pub mod loopback;
pub mod metrics;
pub mod offer;
#[cfg(feature = "quic")]
pub mod quic;
pub mod transport;
#[cfg(feature = "webtransport")]
pub mod webtransport;

#[cfg(feature = "turn")]
pub use candidate::{
    active_candidates, host_candidates, session_needs_relay, CandidateChoice, CandidateConfig,
    CandidateDirector, CandidateError, CandidateGatherer, CandidateSet, RelayLease, RelayPolicy,
    HOST_PRIORITY, RELAY_PRIORITY, SERVER_REFLEXIVE_PRIORITY,
};
pub use channel::{ChannelId, ChannelMap};
pub use director::{
    mode_rank, LinkQuality, PathRejection, PathSelection, RejectionReason, SelectionStrategy,
    TransportCandidate, TransportDirector, TransportPolicy,
};
pub use error::{
    channel_closed, channel_unknown, payload_too_large, protocol_error, transport_unavailable,
};
pub use event::{CloseReason, TransportEvent};
pub use loopback::{LoopbackConfig, LoopbackTransport};
pub use metrics::TransportMetrics;
pub use offer::{session_offer, SessionOfferBuilder, TransportDescriptorBuilder};
#[cfg(feature = "turn")]
pub use ozma_turn::TURN_RELAY_QUIC_MTU;
#[cfg(feature = "turn")]
pub use ozma_turn::{RelaySocketConfig, RelaySocketError, TurnRelayConfig, TurnRelaySocket};
#[cfg(all(feature = "quic", feature = "turn"))]
pub use quic::relay_config_from_protocol;
#[cfg(feature = "kernel-quic")]
pub use quic::KernelQuicBackend;
#[cfg(feature = "quic")]
pub use quic::{
    backend_status, select_backend, selected_backend, BackendSelection, KernelQuicProbe,
    KernelQuicProbeResult, QuicBackend, QuicBackendError, QuicBackendKind, QuicBackendStatus,
    QuicClient, QuicConfig, QuicConnection, QuicListener, QuicRecvStream, QuicSendStream,
    QuicSender, QuicServer, QuicTransport, SelfSignedCertificate, UserspaceQuicBackend, ALPN,
    QUIC_BACKEND_ENV,
};
pub use transport::SessionTransport;
#[cfg(feature = "webtransport")]
pub use webtransport::{
    WebTransportClient, WebTransportConfig, WebTransportServer, WebTransportSession,
};

/// The protocol ALPN used by native Ozma sessions.
pub const DEFAULT_ALPN: &str = "ozma/1";
