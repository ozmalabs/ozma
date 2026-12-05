// SPDX-License-Identifier: AGPL-3.0-only
//! Native STUN/TURN client for Ozma relay transports.
//!
//! This crate implements the subset of RFC 5389/5766/8656 needed for native
//! sessions: Allocate, Refresh, CreatePermission, ChannelBind, Send/Data
//! indications, ChannelData framing, XOR addresses, LIFETIME,
//! REQUESTED-TRANSPORT, and long-term credentials with MESSAGE-INTEGRITY.
//!
//! ```no_run
//! use ozma_turn::{TurnClient, TurnCredentials, TurnServer, TurnTransport};
//!
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! let server = TurnServer::parse("turn:relay.example:3478?transport=udp")?;
//! let credentials = TurnCredentials::new("session-1", "short-lived");
//! let allocation = TurnClient::allocate(&server, &credentials, TurnTransport::Udp).await?;
//! println!("relay at {}", allocation.relay_addr());
//! allocation.close().await?;
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]

pub mod client;
mod crypto;
pub mod error;
pub mod message;
#[cfg(feature = "relay-socket")]
pub mod relay_socket;
pub mod server;
pub mod stun;

#[cfg(any(test, feature = "test-server"))]
pub mod test_server;

pub use client::{
    TurnAllocation, TurnClient, TurnConfig, TurnDatagram, CHANNEL_LIFETIME, DEFAULT_LIFETIME,
    PERMISSION_LIFETIME,
};
pub use error::{Result, TurnError};
pub use message::IntegrityProfile;
#[cfg(feature = "relay-socket")]
pub use relay_socket::{
    RelaySocketConfig, RelaySocketError, TurnRelayConfig, TurnRelaySocket, TURN_RELAY_QUIC_MTU,
};
pub use server::{StunServer, TurnCredentials, TurnServer, TurnTransport};
pub use stun::{StunBinding, StunClient};
