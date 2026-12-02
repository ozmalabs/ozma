// SPDX-License-Identifier: AGPL-3.0-only
//! TURN-relayed QUIC mesh paths.
//!
//! The QUIC socket adapter itself lives in [`ozma_turn`] so sessions and mesh
//! share one implementation; this module re-exports it and keeps the mesh
//! credential injection point, path labels and direct-first director.
//!
//! [`MeshRelayConfig`] is for development through the environment, while the
//! controller/Connect can construct one directly. Credentials never appear in
//! `Debug`, logs, errors or mDNS TXT.

use std::fmt;

use ozma_turn::{
    RelaySocketConfig, RelaySocketError, TurnConfig, TurnCredentials, TurnError, TurnServer,
    TurnTransport,
};

pub use ozma_turn::{TurnRelaySocket, TURN_RELAY_QUIC_MTU};

use crate::error::{MeshError, Result};
use crate::node::MeshNode;
use crate::quic_tunnel::{QuicMeshLink, QuicTunnelConnector};
use crate::transport::TunnelDescriptor;

/// Environment variable selecting the mesh TURN relay
/// (`turn:host:port?transport=udp|tcp|tls`).
pub const MESH_RELAY_ENV: &str = "OZMA_MESH_RELAY";
/// Development-only TURN username paired with [`MESH_RELAY_PASSWORD_ENV`].
pub const MESH_RELAY_USERNAME_ENV: &str = "OZMA_MESH_RELAY_USERNAME";
/// Development-only TURN password paired with [`MESH_RELAY_USERNAME_ENV`].
pub const MESH_RELAY_PASSWORD_ENV: &str = "OZMA_MESH_RELAY_PASSWORD";

/// TURN server, credentials and tuning for a mesh relay.
///
/// The password is redacted from `Debug` by [`TurnCredentials`]. Never
/// serialize this value into an event, offer or log.
#[derive(Clone)]
pub struct MeshRelayConfig {
    /// TURN server endpoint and client transport.
    pub server: TurnServer,
    /// Long-term credentials, normally scoped to one node/session.
    pub credentials: TurnCredentials,
    /// Allocation and retry tuning.
    pub turn: TurnConfig,
}

impl fmt::Debug for MeshRelayConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MeshRelayConfig")
            .field("server", &self.server.authority())
            .field("transport", &self.server.transport)
            .field("credentials", &"<redacted>")
            .finish()
    }
}

impl MeshRelayConfig {
    /// Build a relay configuration from a TURN URL and credentials.
    pub fn from_parts(
        url: &str,
        username: impl Into<String>,
        password: impl Into<String>,
    ) -> Result<Self> {
        let server = TurnServer::parse(url).map_err(relay_config_error)?;
        let credentials = TurnCredentials::new(username, password);
        credentials.validate().map_err(relay_config_error)?;
        Ok(Self {
            server,
            credentials,
            turn: TurnConfig::default(),
        })
    }

    /// Read `OZMA_MESH_RELAY`, `OZMA_MESH_RELAY_USERNAME` and
    /// `OZMA_MESH_RELAY_PASSWORD`.
    ///
    /// `None` means no relay was requested. A relay URL without both
    /// credential variables is a typed configuration error rather than a
    /// silent direct-only fallback.
    pub fn from_env() -> Result<Option<Self>> {
        let url = match std::env::var(MESH_RELAY_ENV) {
            Ok(value) if !value.trim().is_empty() => value,
            Ok(_) | Err(std::env::VarError::NotPresent) => return Ok(None),
            Err(std::env::VarError::NotUnicode(_)) => {
                return Err(MeshError::TransportInvalid(format!(
                    "{MESH_RELAY_ENV} is not valid UTF-8"
                )))
            }
        };
        let username = required_env(MESH_RELAY_USERNAME_ENV)?;
        let password = required_env(MESH_RELAY_PASSWORD_ENV)?;
        Self::from_parts(&url, username, password).map(Some)
    }

    /// Client transport used to reach the TURN server.
    pub fn transport(&self) -> TurnTransport {
        self.server.transport
    }

    /// Credential-free server authority for diagnostics.
    pub fn server_authority(&self) -> String {
        self.server.authority()
    }
}

impl RelaySocketConfig for MeshRelayConfig {
    fn relay_server(&self) -> &TurnServer {
        &self.server
    }

    fn relay_credentials(&self) -> &TurnCredentials {
        &self.credentials
    }

    fn relay_turn_config(&self) -> &TurnConfig {
        &self.turn
    }
}

fn required_env(name: &str) -> Result<String> {
    match std::env::var(name) {
        Ok(value) if !value.is_empty() => Ok(value),
        Ok(_) | Err(std::env::VarError::NotPresent) => Err(MeshError::TransportInvalid(format!(
            "{name} must be set with {MESH_RELAY_ENV}"
        ))),
        Err(std::env::VarError::NotUnicode(_)) => Err(MeshError::TransportInvalid(format!(
            "{name} is not valid UTF-8"
        ))),
    }
}

fn relay_config_error(error: TurnError) -> MeshError {
    // TurnError display never contains the credential.
    MeshError::TransportInvalid(format!("mesh TURN relay configuration: {error}"))
}

impl From<RelaySocketError> for MeshError {
    fn from(error: RelaySocketError) -> Self {
        match error {
            RelaySocketError::Turn(TurnError::Expired) => MeshError::RelayExpired,
            RelaySocketError::Config(message) => {
                MeshError::TransportInvalid(format!("mesh TURN relay configuration: {message}"))
            }
            RelaySocketError::Turn(other) => {
                MeshError::RelayUnavailable(format!("mesh TURN relay: {other}"))
            }
        }
    }
}

/// QUIC path selected for a mesh peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeshQuicPath {
    /// Direct QUIC to the peer's advertised listener.
    Direct,
    /// QUIC carried over a TURN allocation.
    Relay,
}

impl MeshQuicPath {
    /// Stable diagnostic label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct-quic",
            Self::Relay => "turn-relayed-quic",
        }
    }
}

/// Direct-first, TURN-second QUIC path selection.
pub struct MeshQuicDirector<'a> {
    /// Connector carrying the local mesh identity.
    pub connector: &'a QuicTunnelConnector,
    /// Relay credentials, when a relay candidate is available.
    pub relay: Option<&'a MeshRelayConfig>,
}

impl<'a> MeshQuicDirector<'a> {
    /// Connect to `peer` directly when `direct` is present, then through the
    /// TURN relay when the direct attempt fails and `relay` is present.
    ///
    /// Returns the established link and the selected path. There is no
    /// WireGuard fallback here: an explicit QUIC request fails with a typed
    /// error when both paths fail.
    pub async fn connect(
        &self,
        peer: &MeshNode,
        direct: Option<&TunnelDescriptor>,
        relay: Option<&TunnelDescriptor>,
    ) -> Result<(QuicMeshLink, MeshQuicPath)> {
        let mut direct_error = None;
        if let Some(descriptor) = direct {
            match self.connector.connect(peer.clone(), descriptor).await {
                Ok(link) => return Ok((link, MeshQuicPath::Direct)),
                Err(error) if relay_fallback_eligible(&error) => direct_error = Some(error),
                Err(error) => return Err(error),
            }
        }

        let Some(relay_config) = self.relay else {
            return Err(direct_error.unwrap_or_else(|| {
                MeshError::TransportUnavailable(
                    "no direct QUIC path and no TURN relay configured".to_owned(),
                )
            }));
        };
        let Some(descriptor) = relay else {
            return Err(direct_error.unwrap_or_else(|| {
                MeshError::RelayUnavailable("peer advertises no QUIC relay endpoint".to_owned())
            }));
        };

        match self
            .connector
            .connect_via_relay(peer.clone(), descriptor, relay_config)
            .await
        {
            Ok(link) => Ok((link, MeshQuicPath::Relay)),
            Err(relay_error) => {
                let direct = direct_error
                    .map(|error| format!("; direct QUIC failed: {error}"))
                    .unwrap_or_default();
                Err(MeshError::RelayUnavailable(format!(
                    "TURN relayed QUIC failed: {relay_error}{direct}"
                )))
            }
        }
    }
}

fn relay_fallback_eligible(error: &MeshError) -> bool {
    !matches!(
        error,
        MeshError::TransportInvalid(_)
            | MeshError::TransportUnsupported(_)
            | MeshError::TunnelUnauthenticated(_)
    )
}

/// Allocation lifetime used by tests and diagnostics.
pub const DEFAULT_RELAY_LIFETIME: std::time::Duration = ozma_turn::DEFAULT_LIFETIME;
