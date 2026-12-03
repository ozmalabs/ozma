// SPDX-License-Identifier: AGPL-3.0-only
//! Linux-only user-device tunnel lifecycle for Ozma Connect.
//!
//! This alpha slice accepts the current Connect contract's single controller
//! route (`10.200.0.254/32`) and carries it over either the Linux kernel
//! WireGuard backend or the `ozma-mesh` QUIC tunnel. The QUIC path exists so a
//! client without a WireGuard kernel module can still reach the controller
//! mesh: it uses TLS 1.3 with the Connect-provided certificate pin, ALPN
//! `ozma-mesh/1`, and the same `/32` route through a TUN device. Both paths
//! require root and `ip`; the QUIC path additionally needs `/dev/net/tun` but
//! not `wg` or the `wireguard` module.
//!
//! Configuration alone never reports a connection: a recent WireGuard
//! handshake (or an established QUIC mesh link) and an HTTP 200 from the
//! caller-supplied controller `/health` URL are both required.

use std::collections::BTreeMap;
use std::fmt;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use chrono::DateTime;
use ozma_mesh::dataplane::{DataplaneConfig, MeshDataplane, Sysfs, SystemSysfs};
use ozma_mesh::tun_bridge::start_tun_bridge;
use ozma_mesh::FileOpener;
use ozma_mesh::{
    compiled_transports, format_certificate_fingerprint, parse_certificate_fingerprint,
    DataplaneError, KernelWgSettings, KernelWireguard, MeshLink, MeshNode, MeshTlsIdentity,
    MeshTransport, PacketPump, PumpConfig, PumpError, PumpState, QuicMeshLink, QuicTunnelConfig,
    QuicTunnelConnector, TunnelDescriptor, WgPrivateKey, WgPublicKey, DEFAULT_KERNEL_MTU,
    DEFAULT_MESH_ALPN, MAX_QUIC_TUNNEL_MTU, MIN_QUIC_TUNNEL_MTU, WIREGUARD_MODULE_PATH,
};
use ozma_protocol::ApiError;
use reqwest::{redirect::Policy, Client as HttpClient, Url};
use serde::{Deserialize, Serialize};
use tokio::net::lookup_host;
use tokio::task::JoinHandle;
use tokio::time::sleep;
use uuid::Uuid;

use crate::connect::{
    canonical_device_id, is_canonical_quic_challenge, new_connect_registration_id, ConnectClient,
    ConnectControllerProvisioningState, ConnectDeviceEnrollmentRequest, ConnectDeviceStatus,
    ConnectQuicIdentityChallenge, ConnectQuicIdentityProof, ConnectQuicTunnelGrant,
    ConnectRemoteAccessConfig, ConnectRemoteConfigStatus, ConnectSession,
};
use crate::connect_key_store::{ConnectDeviceKeyStore, ConnectServiceProofKey};

const CONTROLLER_MESH_ADDRESS: Ipv4Addr = Ipv4Addr::new(10, 200, 0, 254);
const QUIC_TUNNEL_GRANT_AUDIENCE: &str = "ozma.quic.mesh-tunnel";
const QUIC_TUNNEL_GRANT_MAX_LIFETIME: Duration = Duration::from_secs(15 * 60);
const QUIC_TUNNEL_GRANT_CLOCK_SKEW: Duration = Duration::from_secs(30);
const QUIC_TUNNEL_ROUTE: &str = "10.200.0.254/32";
const CLIENT_MESH_NETWORK: Ipv4Addr = Ipv4Addr::new(10, 200, 0, 0);
const TUNNEL_MTU: u16 = DEFAULT_KERNEL_MTU;
const QUIC_TUNNEL_MTU: u16 = MAX_QUIC_TUNNEL_MTU;
const STATUS_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);
const POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Environment variable selecting the Connect tunnel transport.
pub const CONNECT_TRANSPORT_ENV: &str = "OZMA_CONNECT_TRANSPORT";
/// Environment variable overriding the Connect QUIC identity state directory.
pub const CONNECT_STATE_DIR_ENV: &str = "OZMA_CONNECT_STATE_DIR";

/// Selected transport for a Connect device tunnel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConnectTunnelTransport {
    /// Linux kernel WireGuard.
    #[default]
    WireGuard,
    /// IP-over-QUIC mesh tunnel with a pinned TLS certificate.
    Quic,
}

impl ConnectTunnelTransport {
    /// Canonical status/serde name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WireGuard => "wireguard",
            Self::Quic => "quic",
        }
    }

    /// Command-line/Connect advertisement name (`wg`/`quic`).
    pub const fn advertisement_name(self) -> &'static str {
        match self {
            Self::WireGuard => "wg",
            Self::Quic => "quic",
        }
    }
}

impl fmt::Display for ConnectTunnelTransport {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for ConnectTunnelTransport {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "wg" | "wireguard" => Ok(Self::WireGuard),
            "quic" => Ok(Self::Quic),
            other => Err(format!(
                "invalid Connect tunnel transport {other:?}; expected wg or quic"
            )),
        }
    }
}

/// Local transport selection before the peer/Connect advertisement is applied.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ConnectTunnelTransportPreference {
    /// WireGuard when this host and the Connect config can use it, else QUIC.
    #[default]
    Auto,
    /// Require kernel WireGuard.
    WireGuard,
    /// Require the QUIC mesh tunnel.
    Quic,
}

impl ConnectTunnelTransportPreference {
    /// Read `OZMA_CONNECT_TRANSPORT`, defaulting to `auto` when unset or empty.
    pub fn from_env() -> Result<Self, ApiError> {
        match std::env::var(CONNECT_TRANSPORT_ENV) {
            Ok(value) => Self::from_str(&value).map_err(|message| {
                tunnel_error(message).with_details(serde_json::json!({
                    "env": CONNECT_TRANSPORT_ENV,
                }))
            }),
            Err(std::env::VarError::NotPresent) => Ok(Self::Auto),
            Err(std::env::VarError::NotUnicode(_)) => Err(tunnel_error(format!(
                "{CONNECT_TRANSPORT_ENV} is not valid UTF-8"
            ))),
        }
    }
}

impl FromStr for ConnectTunnelTransportPreference {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Ok(Self::Auto),
            "wg" | "wireguard" => Ok(Self::WireGuard),
            "quic" => Ok(Self::Quic),
            other => Err(format!(
                "invalid Connect tunnel transport {other:?}; expected auto, wg or quic"
            )),
        }
    }
}

impl From<ConnectTunnelTransportPreference> for Option<ConnectTunnelTransport> {
    fn from(preference: ConnectTunnelTransportPreference) -> Self {
        match preference {
            ConnectTunnelTransportPreference::Auto => None,
            ConnectTunnelTransportPreference::WireGuard => Some(ConnectTunnelTransport::WireGuard),
            ConnectTunnelTransportPreference::Quic => Some(ConnectTunnelTransport::Quic),
        }
    }
}

/// Typed Connect tunnel transport selection failure.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ConnectTunnelTransportError {
    /// Connect advertised a transport this client does not understand.
    #[error("Connect advertised an unknown tunnel transport {advertised:?}")]
    InvalidAdvertisement { advertised: String },
    /// The local explicit selection conflicts with Connect's advertisement.
    #[error("Connect requires the {advertised} tunnel but this client selected {requested}")]
    Unsupported {
        requested: ConnectTunnelTransport,
        advertised: ConnectTunnelTransport,
    },
    /// The selected transport has no usable Connect configuration.
    #[error("Connect did not provide the required {transport} tunnel configuration")]
    MissingConfiguration { transport: ConnectTunnelTransport },
    /// A QUIC selection has no pinned certificate fingerprint.
    #[error("Connect's QUIC tunnel configuration has no certificate fingerprint")]
    MissingQuicFingerprint,
    /// A QUIC pin is present but not a SHA-256 certificate fingerprint.
    #[error("Connect's QUIC tunnel certificate fingerprint is invalid: {reason}")]
    InvalidFingerprint { reason: String },
    /// The selected transport cannot run on this host.
    #[error("the {transport} tunnel is not available on this host: {reason}")]
    Unavailable {
        transport: ConnectTunnelTransport,
        reason: String,
    },
    /// Neither transport has both a local backend and Connect configuration.
    #[error("no Connect tunnel transport is usable: {reason}")]
    NoSupportedTransport { reason: String },
}

impl ConnectTunnelTransportError {
    /// User-facing stable code. The details carry the machine-readable reason.
    pub fn into_api_error(self) -> ApiError {
        let details = match &self {
            Self::InvalidAdvertisement { advertised } => {
                serde_json::json!({"reason": "invalid_advertisement", "advertised": advertised})
            }
            Self::Unsupported {
                requested,
                advertised,
            } => serde_json::json!({
                "reason": "unsupported",
                "requested": requested.advertisement_name(),
                "advertised": advertised.advertisement_name(),
            }),
            Self::MissingConfiguration { transport } => serde_json::json!({
                "reason": "missing_configuration",
                "transport": transport.advertisement_name(),
            }),
            Self::MissingQuicFingerprint => {
                serde_json::json!({"reason": "missing_quic_fingerprint", "transport": "quic"})
            }
            Self::InvalidFingerprint { .. } => {
                serde_json::json!({"reason": "invalid_quic_fingerprint", "transport": "quic"})
            }
            Self::Unavailable { transport, .. } => serde_json::json!({
                "reason": "unavailable",
                "transport": transport.advertisement_name(),
            }),
            Self::NoSupportedTransport { .. } => {
                serde_json::json!({"reason": "no_supported_transport"})
            }
        };
        ApiError::new("client.connect-tunnel", self.to_string())
            .with_details(details)
            .with_remediation(
                "Install the WireGuard kernel module and tools, or ask Connect for QUIC tunnel fields (`quic_endpoint` and `quic_fingerprint`).",
            )
    }
}

/// Enrollment inputs that are safe to keep separate from the generated key.
#[derive(Clone, Debug)]
pub struct LinuxConnectDeviceInfo {
    pub controller_id: String,
    pub name: String,
    pub platform: String,
    pub client_version: String,
}

/// Observable tunnel state. `connected` is true only when the selected
/// transport link is established and the configured controller health URL
/// returned HTTP 200 through the tunnel route.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinuxConnectTunnelStatus {
    pub device_id: String,
    pub interface: String,
    /// Transport selected for this tunnel.
    #[serde(default)]
    pub transport: ConnectTunnelTransport,
    /// Resolved underlay endpoint used by the selected transport.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// True when the kernel reports a recent WireGuard handshake. Always false
    /// for the QUIC transport.
    pub wireguard_handshake: bool,
    /// True when the selected mesh transport is established and its packet
    /// pump is running. For WireGuard this mirrors `wireguard_handshake`.
    #[serde(default)]
    pub mesh_link: bool,
    pub controller_reachable: bool,
    pub connected: bool,
}

/// Active Linux Connect device tunnel. Dropping this object attempts to stop
/// the interface; callers should use `disconnect` to observe teardown errors.
pub struct LinuxConnectTunnel {
    client: ConnectClient,
    key_store: Arc<dyn ConnectDeviceKeyStore>,
    account_id: String,
    device_id: String,
    interface: String,
    controller_address: Ipv4Addr,
    health_url: Url,
    health_client: HttpClient,
    transport: ConnectTunnelTransport,
    endpoint: String,
    active: Option<ActiveTunnel>,
}

enum ActiveTunnel {
    WireGuard {
        kernel: Box<KernelWireguard>,
        peer_public_key: String,
    },
    Quic(Box<QuicConnectTunnel>),
}

struct QuicConnectTunnel {
    link: Arc<QuicMeshLink>,
    pump: PacketPump,
    dataplane: Arc<MeshDataplane>,
    client_fingerprint: String,
    interface: String,
    expiry_task: Option<JoinHandle<()>>,
}

impl QuicConnectTunnel {
    fn established(&self) -> bool {
        self.link.is_established() && self.pump.state() == PumpState::Running
    }

    fn interface(&self) -> &str {
        &self.interface
    }
}

impl Drop for QuicConnectTunnel {
    fn drop(&mut self) {
        if let Some(task) = self.expiry_task.take() {
            task.abort();
        }
        self.pump.stop();
        let _ = self.dataplane.stop();
    }
}

impl fmt::Debug for LinuxConnectTunnel {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LinuxConnectTunnel")
            .field("account_id", &self.account_id)
            .field("device_id", &self.device_id)
            .field("interface", &self.interface)
            .field("controller_address", &self.controller_address)
            .field("health_url", &self.health_url)
            .field("transport", &self.transport)
            .field("endpoint", &self.endpoint)
            .field("active", &self.active.is_some())
            .finish()
    }
}

impl LinuxConnectTunnel {
    /// Enroll or retry the same pending device registration, then apply the
    /// selected tunnel transport. `registration_id` is caller-generated so a
    /// timeout can be retried with the same protected key and server-side
    /// identity. The transport preference comes from
    /// `OZMA_CONNECT_TRANSPORT`, defaulting to `auto`.
    pub async fn enroll_and_connect(
        client: ConnectClient,
        session: &ConnectSession,
        key_store: Arc<dyn ConnectDeviceKeyStore>,
        info: LinuxConnectDeviceInfo,
        registration_id: Option<String>,
        controller_health_url: &str,
    ) -> Result<Self, ApiError> {
        Self::enroll_and_connect_with_transport(
            client,
            session,
            key_store,
            info,
            registration_id,
            controller_health_url,
            ConnectTunnelTransportPreference::from_env()?,
        )
        .await
    }

    /// Enroll and connect with an explicit transport preference.
    pub async fn enroll_and_connect_with_transport(
        client: ConnectClient,
        session: &ConnectSession,
        key_store: Arc<dyn ConnectDeviceKeyStore>,
        info: LinuxConnectDeviceInfo,
        registration_id: Option<String>,
        controller_health_url: &str,
        preference: ConnectTunnelTransportPreference,
    ) -> Result<Self, ApiError> {
        let registration_id = registration_id.unwrap_or_else(new_connect_registration_id);
        validate_registration_id(&registration_id)?;
        let health_url = parse_health_url(controller_health_url, None)?;
        let account_id = session.user.id.clone();

        let private_key = match key_store.load_registration_key(&account_id, &registration_id)? {
            Some(key) => key,
            None => {
                let key = WgPrivateKey::generate();
                key_store.store_registration_key(&account_id, &registration_id, &key)?;
                key
            }
        };
        let service_proof_public_key =
            match key_store.load_registration_service_proof_key(&account_id, &registration_id)? {
                Some(key) => Some(key.public_key_base64()?),
                None => match ConnectServiceProofKey::generate() {
                    Ok(key) => {
                        if key_store.store_registration_service_proof_key(
                            &account_id,
                            &registration_id,
                            &key,
                        )? {
                            Some(key.public_key_base64()?)
                        } else {
                            None
                        }
                    }
                    Err(_) => None,
                },
            };

        let request = ConnectDeviceEnrollmentRequest {
            controller_id: info.controller_id,
            registration_id: registration_id.clone(),
            name: info.name,
            public_key: private_key.public_key().0,
            service_proof_public_key,
            platform: info.platform,
            client_version: info.client_version,
        };
        // On any ambiguous HTTP failure, preserve the pending local key and
        // registration ID. Retrying the same request is idempotent server-side.
        let response = client.enroll_device(session, &request).await?;
        let device_id = response.device.id.clone();
        if response.device.controller_id != request.controller_id {
            return Self::compensate_enrollment(
                &client,
                session,
                &key_store,
                &account_id,
                &registration_id,
                &device_id,
                tunnel_error("Connect returned a device for a different controller."),
            )
            .await;
        }

        if response.device.provisioning_state != crate::connect::ConnectDeviceStatus::Active
            || response.config.status != ConnectRemoteConfigStatus::Ready
        {
            return Err(tunnel_error("Connect device provisioning is still pending.")
                .with_details(serde_json::json!({"device_id": device_id, "registration_id": registration_id}))
                .retryable());
        }

        // Keep the key under the pending registration ID until a ready
        // response is available. If provisioning is pending, a retry must
        // reuse the same private key and registration ID.
        if let Err(bind_error) =
            key_store.bind_registration(&account_id, &registration_id, &device_id)
        {
            return Self::compensate_enrollment(
                &client,
                session,
                &key_store,
                &account_id,
                &registration_id,
                &device_id,
                bind_error,
            )
            .await;
        }

        let config = if preference == ConnectTunnelTransportPreference::Quic {
            match request_quic_tunnel_grant(&client, session, &device_id, &request.controller_id)
                .await
            {
                Ok(config) => config,
                Err(error) => {
                    return Self::compensate_enrollment(
                        &client,
                        session,
                        &key_store,
                        &account_id,
                        &registration_id,
                        &device_id,
                        error,
                    )
                    .await
                }
            }
        } else {
            response.config
        };
        let validated = match validate_remote_config(&config, &device_id) {
            Ok(config) => config,
            Err(error) => {
                return Self::compensate_enrollment(
                    &client,
                    session,
                    &key_store,
                    &account_id,
                    &registration_id,
                    &device_id,
                    error,
                )
                .await;
            }
        };
        let health_address = health_url
            .host_str()
            .and_then(|host| host.parse::<Ipv4Addr>().ok());
        if health_address != Some(validated.controller_address) {
            return Self::compensate_enrollment(
                &client,
                session,
                &key_store,
                &account_id,
                &registration_id,
                &device_id,
                tunnel_error("Controller health URL does not target the allowed /32 route."),
            )
            .await;
        }

        let health_client = match health_client() {
            Ok(client) => client,
            Err(error) => {
                return Self::compensate_enrollment(
                    &client,
                    session,
                    &key_store,
                    &account_id,
                    &registration_id,
                    &device_id,
                    error,
                )
                .await;
            }
        };
        let transport = match select_transport_for_config(preference, &validated) {
            Ok(transport) => transport,
            Err(error) => {
                return Self::compensate_enrollment(
                    &client,
                    session,
                    &key_store,
                    &account_id,
                    &registration_id,
                    &device_id,
                    error.into_api_error(),
                )
                .await;
            }
        };
        let activated =
            match activate_transport(&device_id, Some(private_key), &validated, transport).await {
                Ok(activated) => activated,
                Err(error) => {
                    return Self::compensate_enrollment(
                        &client,
                        session,
                        &key_store,
                        &account_id,
                        &registration_id,
                        &device_id,
                        error,
                    )
                    .await;
                }
            };

        let mut tunnel = Self {
            client,
            key_store,
            account_id,
            device_id,
            interface: activated.interface,
            controller_address: validated.controller_address,
            health_url,
            health_client,
            transport,
            endpoint: activated.endpoint,
            active: Some(activated.active),
        };
        if let Err(error) = tunnel.wait_until_connected(DEFAULT_HANDSHAKE_TIMEOUT).await {
            let cleanup = tunnel.disconnect().err().map(|e| e.message);
            let device_id = tunnel.device_id.clone();
            return Self::compensate_enrollment(
                &tunnel.client,
                session,
                &tunnel.key_store,
                &tunnel.account_id,
                &registration_id,
                &device_id,
                match cleanup {
                    Some(cleanup) => {
                        error.with_details(serde_json::json!({"cleanup_error": cleanup}))
                    }
                    None => error,
                },
            )
            .await;
        }
        Ok(tunnel)
    }

    /// Re-establish a previously enrolled device using its stored OS key.
    /// The transport preference comes from `OZMA_CONNECT_TRANSPORT`,
    /// defaulting to `auto`.
    pub async fn connect_existing(
        client: ConnectClient,
        session: &ConnectSession,
        key_store: Arc<dyn ConnectDeviceKeyStore>,
        device_id: &str,
        controller_health_url: &str,
        timeout: Duration,
    ) -> Result<Self, ApiError> {
        Self::connect_existing_with_transport(
            client,
            session,
            key_store,
            device_id,
            controller_health_url,
            timeout,
            ConnectTunnelTransportPreference::from_env()?,
        )
        .await
    }

    /// Re-establish a previously enrolled device with an explicit transport
    /// preference.
    pub async fn connect_existing_with_transport(
        client: ConnectClient,
        session: &ConnectSession,
        key_store: Arc<dyn ConnectDeviceKeyStore>,
        device_id: &str,
        controller_health_url: &str,
        timeout: Duration,
        preference: ConnectTunnelTransportPreference,
    ) -> Result<Self, ApiError> {
        let account_id = session.user.id.clone();
        let config = if preference == ConnectTunnelTransportPreference::Quic {
            let owned = client
                .devices(session)
                .await?
                .into_iter()
                .find(|d| d.id == device_id)
                .ok_or_else(|| tunnel_error("Device is not owned by this Connect account."))?;
            request_quic_tunnel_grant(&client, session, device_id, &owned.controller_id).await?
        } else {
            client.device_config(session, device_id).await?
        };
        let validated = validate_remote_config(&config, device_id)?;
        let transport = select_transport_for_config(preference, &validated)
            .map_err(ConnectTunnelTransportError::into_api_error)?;
        let health_url =
            parse_health_url(controller_health_url, Some(validated.controller_address))?;
        let health_client = health_client()?;
        let private_key = if transport == ConnectTunnelTransport::WireGuard {
            Some(key_store.load(&account_id, device_id)?.ok_or_else(|| {
                tunnel_error("No protected WireGuard key exists for this device.")
            })?)
        } else {
            None
        };
        let activated = activate_transport(device_id, private_key, &validated, transport).await?;
        let mut tunnel = Self {
            client,
            key_store,
            account_id,
            device_id: device_id.to_owned(),
            interface: activated.interface,
            controller_address: validated.controller_address,
            health_url,
            health_client,
            transport,
            endpoint: activated.endpoint,
            active: Some(activated.active),
        };
        if let Err(error) = tunnel.wait_until_connected(timeout).await {
            let _ = tunnel.disconnect();
            return Err(error);
        }
        Ok(tunnel)
    }

    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    pub fn interface(&self) -> &str {
        &self.interface
    }

    /// Selected transport for this tunnel.
    pub fn transport(&self) -> ConnectTunnelTransport {
        self.transport
    }

    /// Persistent QUIC client certificate fingerprint, when the QUIC tunnel is
    /// active. Connect's relay must trust this fingerprint for the mutual
    /// TLS 1.3 handshake to succeed.
    pub fn quic_client_fingerprint(&self) -> Option<&str> {
        match self.active.as_ref() {
            Some(ActiveTunnel::Quic(quic)) => Some(&quic.client_fingerprint),
            _ => None,
        }
    }

    /// Create a proof for a fresh Connect challenge using the device's
    /// persistent local QUIC identity. This does not activate QUIC or change
    /// the current tunnel transport.
    pub fn quic_identity_proof(
        &self,
        challenge: &ConnectQuicIdentityChallenge,
    ) -> Result<ConnectQuicIdentityProof, ApiError> {
        create_connect_quic_identity_proof(&self.device_id, challenge)
    }

    /// Check both the live transport link and the configured controller
    /// health endpoint. This performs a new HTTP probe on every call.
    pub async fn status(&self) -> Result<LinuxConnectTunnelStatus, ApiError> {
        let (wireguard_handshake, mesh_link) = match self.active.as_ref() {
            Some(ActiveTunnel::WireGuard {
                kernel,
                peer_public_key,
            }) => {
                let handshake = kernel
                    .peer_statuses()
                    .iter()
                    .any(|peer| peer.node.wg_pubkey.0 == *peer_public_key && peer.established);
                (handshake, handshake)
            }
            Some(ActiveTunnel::Quic(quic)) => (false, quic.established()),
            None => (false, false),
        };
        let controller_reachable = self.health_probe().await;
        Ok(LinuxConnectTunnelStatus {
            device_id: self.device_id.clone(),
            interface: self.interface.clone(),
            transport: self.transport,
            endpoint: Some(self.endpoint.clone()),
            wireguard_handshake,
            mesh_link,
            controller_reachable,
            connected: mesh_link && controller_reachable,
        })
    }

    /// Stop the local interface and its routes without revoking the server
    /// device. The protected key remains for a later reconnect.
    pub fn disconnect(&mut self) -> Result<(), ApiError> {
        let Some(active) = self.active.take() else {
            return Ok(());
        };
        match active {
            ActiveTunnel::WireGuard { kernel, .. } => kernel.stop().map_err(dataplane_error),
            ActiveTunnel::Quic(quic) => {
                quic.pump.stop();
                quic.dataplane.stop().map_err(dataplane_error)
            }
        }
    }

    /// Stop the tunnel, revoke its Connect peer, then remove its local key.
    pub async fn revoke(&mut self, session: &ConnectSession) -> Result<(), ApiError> {
        let stop_result = self.disconnect();
        self.client.revoke_device(session, &self.device_id).await?;
        // A failed stop leaves the kernel interface and its protected key
        // available for a later teardown retry. The server peer has still
        // been revoked, but do not delete the local key while cleanup remains.
        stop_result?;
        self.key_store.remove(&self.account_id, &self.device_id)?;
        Ok(())
    }

    async fn wait_until_connected(&self, timeout: Duration) -> Result<(), ApiError> {
        let deadline = Instant::now() + timeout;
        loop {
            let status = self.status().await?;
            if status.connected {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(tunnel_error(
                    "The tunnel link and controller health check did not both succeed before timeout.",
                )
                .with_details(serde_json::json!({
                    "device_id": self.device_id,
                    "interface": self.interface,
                    "transport": status.transport.advertisement_name(),
                    "endpoint": status.endpoint,
                    "wireguard_handshake": status.wireguard_handshake,
                    "mesh_link": status.mesh_link,
                    "controller_reachable": status.controller_reachable,
                }))
                .retryable());
            }
            sleep(POLL_INTERVAL).await;
        }
    }

    async fn health_probe(&self) -> bool {
        self.health_client
            .get(self.health_url.clone())
            .send()
            .await
            .is_ok_and(|response| response.status().as_u16() == 200)
    }

    async fn compensate_enrollment(
        client: &ConnectClient,
        session: &ConnectSession,
        key_store: &Arc<dyn ConnectDeviceKeyStore>,
        account_id: &str,
        registration_id: &str,
        device_id: &str,
        original_error: ApiError,
    ) -> Result<Self, ApiError> {
        match client.revoke_device(session, device_id).await {
            Ok(()) => {
                // Either entry may exist if the Secret Service bind was
                // interrupted between writing and deleting its pending item.
                let remove_device = key_store.remove(account_id, device_id);
                let remove_registration =
                    key_store.remove_registration(account_id, registration_id);
                remove_device?;
                remove_registration?;
                Err(original_error)
            }
            Err(revoke_error) => Err(original_error.with_details(serde_json::json!({
                "device_id": device_id,
                "cleanup": "server_revoke_pending",
                "revoke_error": revoke_error.code,
            }))),
        }
    }
}

/// Sign a fresh Connect challenge using the persistent identity used by the
/// optional Linux QUIC tunnel. This helper does not create a TUN, configure
/// routes, or require administrator privileges; it is also used by the
/// `connect-account quic-identity` command before any tunnel grant exists.
pub fn create_connect_quic_identity_proof(
    device_id: &str,
    challenge: &ConnectQuicIdentityChallenge,
) -> Result<ConnectQuicIdentityProof, ApiError> {
    let device_id = canonical_device_id(device_id)?;
    let identity = load_quic_identity(&device_id)?;
    build_quic_identity_proof(&identity, &device_id, challenge)
}

/// Register the persistent client QUIC identity for an already enrolled
/// device. This only proves key ownership to Connect; it does not authorize or
/// establish a routed tunnel.
pub async fn register_connect_quic_identity(
    client: &ConnectClient,
    session: &ConnectSession,
    device_id: &str,
) -> Result<crate::connect::ConnectQuicIdentityRegistration, ApiError> {
    let device_id = canonical_device_id(device_id)?;
    let challenge = client.quic_identity_challenge(session, &device_id).await?;
    let proof = create_connect_quic_identity_proof(&device_id, &challenge)?;
    client
        .register_quic_identity(session, &device_id, &proof)
        .await
}

fn build_quic_identity_proof(
    identity: &MeshTlsIdentity,
    device_id: &str,
    challenge: &ConnectQuicIdentityChallenge,
) -> Result<ConnectQuicIdentityProof, ApiError> {
    if challenge.contract_version != 1 || !is_canonical_quic_challenge(&challenge.challenge) {
        return Err(tunnel_error(
            "Connect QUIC identity challenge is malformed.",
        ));
    }
    let device_id = canonical_device_id(device_id)?;
    let message = format!(
        "ozmaconnect-quic-identity-v1\n{device_id}\n{}",
        challenge.challenge
    );
    let (_, signature) = identity
        .sign_message(message.as_bytes())
        .map_err(|error| quic_error(error, "sign the Connect QUIC identity challenge"))?;
    Ok(ConnectQuicIdentityProof {
        contract_version: 1,
        certificate_der_base64: BASE64.encode(identity.certificate_der()),
        challenge: challenge.challenge.clone(),
        signature_base64: BASE64.encode(signature),
    })
}

impl Drop for LinuxConnectTunnel {
    fn drop(&mut self) {
        if let Some(active) = self.active.take() {
            match active {
                ActiveTunnel::WireGuard { kernel, .. } => {
                    let _ = kernel.stop();
                }
                ActiveTunnel::Quic(quic) => {
                    quic.pump.stop();
                    let _ = quic.dataplane.stop();
                }
            }
        }
    }
}

struct ValidatedRemoteConfig {
    assigned_address: Ipv4Addr,
    controller_address: Ipv4Addr,
    /// Connect's optional `transport` advertisement (`auto`, `wg` or `quic`).
    transport: Option<String>,
    endpoint: Option<String>,
    relay_public_key: Option<String>,
    quic_endpoint: Option<String>,
    quic_fingerprint: Option<String>,
    quic_alpn: Option<String>,
    quic_grant: Option<ConnectQuicTunnelGrant>,
}

struct ValidatedWireGuardConfig {
    kernel: KernelWireguard,
    peer_public_key: String,
    endpoint: SocketAddr,
}

struct ValidatedQuicConfig {
    endpoint: SocketAddr,
    fingerprint: String,
    descriptor: TunnelDescriptor,
    expires_at_unix: i64,
}

struct ActivatedTunnel {
    interface: String,
    endpoint: String,
    active: ActiveTunnel,
}

fn validate_registration_id(registration_id: &str) -> Result<(), ApiError> {
    Uuid::parse_str(registration_id)
        .ok()
        .filter(|id| id.get_version_num() == 4)
        .map(|_| ())
        .ok_or_else(|| tunnel_error("registration_id must be a UUID v4 string."))
}

async fn request_quic_tunnel_grant(
    client: &ConnectClient,
    session: &ConnectSession,
    device_id: &str,
    expected_controller_id: &str,
) -> Result<ConnectRemoteAccessConfig, ApiError> {
    let device = client
        .devices(session)
        .await?
        .into_iter()
        .find(|d| d.id == device_id)
        .ok_or_else(|| tunnel_error("Device is not owned by this Connect account."))?;
    if device.controller_id != expected_controller_id
        || device.status != ConnectDeviceStatus::Active
        || device.provisioning_state != ConnectDeviceStatus::Active
    {
        return Err(tunnel_error(
            "Device is not active under the requested controller.",
        ));
    }
    let controller = client
        .controllers(session)
        .await?
        .into_iter()
        .find(|c| c.id == expected_controller_id)
        .ok_or_else(|| tunnel_error("Controller is not owned by this Connect account."))?;
    if controller.provisioning_state != ConnectControllerProvisioningState::Active {
        return Err(tunnel_error("Controller is not active."));
    }
    let identity = load_quic_identity(device_id)?;
    let local_fingerprint = identity.fingerprint().to_ascii_lowercase();
    let status = client.quic_identity_status(session, device_id).await?;
    if let Some(fingerprint) = status.fingerprint.as_deref() {
        if fingerprint != local_fingerprint {
            return Err(tunnel_error(
                "Registered QUIC identity does not match the local identity.",
            ));
        }
    } else {
        let registration = register_connect_quic_identity(client, session, device_id).await?;
        if registration.fingerprint != local_fingerprint || registration.generation == 0 {
            return Err(tunnel_error(
                "Connect registered a different QUIC identity.",
            ));
        }
    }
    let status = client.quic_identity_status(session, device_id).await?;
    if status.fingerprint.as_deref() != Some(local_fingerprint.as_str()) || status.generation == 0 {
        return Err(tunnel_error(
            "Connect QUIC identity status is stale or mismatched.",
        ));
    }
    let config = client.quic_tunnel_grant(session, device_id).await?;
    let grant = config
        .quic_grant
        .as_ref()
        .ok_or_else(|| tunnel_error("Connect omitted the QUIC tunnel grant."))?;
    if grant.account_id != session.user.id
        || grant.controller_id != expected_controller_id
        || grant.device_id != device_id
        || grant.client_fingerprint != local_fingerprint
        || grant.identity_generation != status.generation
        || grant.audience != QUIC_TUNNEL_GRANT_AUDIENCE
        || grant.allowed_routes.as_slice() != [QUIC_TUNNEL_ROUTE]
        || config.quic_alpn.as_deref() != Some(DEFAULT_MESH_ALPN)
    {
        return Err(tunnel_error("Connect returned a QUIC grant with invalid account, device, identity, route, or ALPN binding."));
    }
    Ok(config)
}

fn validate_remote_config(
    config: &ConnectRemoteAccessConfig,
    expected_device_id: &str,
) -> Result<ValidatedRemoteConfig, ApiError> {
    if config.status != ConnectRemoteConfigStatus::Ready {
        return Err(
            tunnel_error("Connect has not returned a ready device configuration.").retryable(),
        );
    }
    if config.device_id != expected_device_id {
        return Err(tunnel_error(
            "Connect returned a config for a different device.",
        ));
    }
    if config.allowed_routes.len() != 1 {
        return Err(tunnel_error(
            "Linux alpha accepts exactly one IPv4 /32 controller route.",
        ));
    }
    let route = config.allowed_routes[0].split_once('/');
    let Some((route_ip, prefix)) = route else {
        return Err(tunnel_error("The controller route is not a CIDR."));
    };
    let controller_address = route_ip
        .parse::<Ipv4Addr>()
        .map_err(|_| tunnel_error("The controller route must be IPv4."))?;
    if prefix != "32" || controller_address != CONTROLLER_MESH_ADDRESS {
        return Err(tunnel_error(
            "Linux alpha accepts only the current Connect controller route 10.200.0.254/32.",
        ));
    }

    let assigned_address = config
        .assigned_address
        .as_deref()
        .ok_or_else(|| tunnel_error("Connect config omitted the assigned device address."))?
        .parse::<Ipv4Addr>()
        .map_err(|_| tunnel_error("The assigned device address must be IPv4."))?;
    let address_octets = assigned_address.octets();
    if address_octets[..3] != CLIENT_MESH_NETWORK.octets()[..3]
        || !(2..=253).contains(&address_octets[3])
    {
        return Err(tunnel_error(
            "The assigned address is outside the supported Connect client mesh range.",
        ));
    }

    Ok(ValidatedRemoteConfig {
        assigned_address,
        controller_address,
        transport: config.transport.clone(),
        endpoint: config.endpoint.clone(),
        relay_public_key: config.relay_pubkey.clone(),
        quic_endpoint: config.quic_endpoint.clone(),
        quic_fingerprint: config.quic_fingerprint.clone(),
        quic_alpn: config.quic_alpn.clone(),
        quic_grant: config.quic_grant.clone(),
    })
}

fn system_wireguard_available() -> bool {
    let sysfs = SystemSysfs::new();
    sysfs.is_root()
        && sysfs.exists(Path::new(WIREGUARD_MODULE_PATH))
        && sysfs.command_available("ip")
        && sysfs.command_available("wg")
}

fn select_transport_for_config(
    preference: ConnectTunnelTransportPreference,
    config: &ValidatedRemoteConfig,
) -> Result<ConnectTunnelTransport, ConnectTunnelTransportError> {
    let wireguard_configured = config.relay_public_key.is_some() && config.endpoint.is_some();
    let quic_configured = config.quic_endpoint.is_some() && config.quic_grant.is_some();
    let quic_available = compiled_transports().contains(&MeshTransport::Quic);
    select_connect_transport(
        preference,
        config.transport.as_deref(),
        system_wireguard_available(),
        wireguard_configured,
        quic_available,
        quic_configured,
    )
}

fn select_connect_transport(
    preference: ConnectTunnelTransportPreference,
    advertised: Option<&str>,
    wireguard_available: bool,
    wireguard_configured: bool,
    quic_available: bool,
    quic_configured: bool,
) -> Result<ConnectTunnelTransport, ConnectTunnelTransportError> {
    let advertised = match advertised.map(str::trim).filter(|value| !value.is_empty()) {
        None => None,
        Some(value) if value.eq_ignore_ascii_case("auto") => None,
        Some(value) => Some(ConnectTunnelTransport::from_str(value).map_err(|_| {
            ConnectTunnelTransportError::InvalidAdvertisement {
                advertised: value.to_owned(),
            }
        })?),
    };

    let selected = match Option::<ConnectTunnelTransport>::from(preference) {
        Some(requested) => {
            if advertised.is_some_and(|advertised| advertised != requested) {
                return Err(ConnectTunnelTransportError::Unsupported {
                    requested,
                    advertised: advertised.expect("checked is_some_and"),
                });
            }
            requested
        }
        None => match advertised {
            Some(advertised) => advertised,
            None if wireguard_available && wireguard_configured => {
                ConnectTunnelTransport::WireGuard
            }
            None if quic_configured => ConnectTunnelTransport::Quic,
            None if wireguard_configured => {
                return Err(ConnectTunnelTransportError::Unavailable {
                    transport: ConnectTunnelTransport::WireGuard,
                    reason: "the WireGuard kernel backend is not available".to_owned(),
                });
            }
            None => {
                return Err(ConnectTunnelTransportError::NoSupportedTransport {
                    reason: "Connect returned neither WireGuard keys nor QUIC tunnel fields"
                        .to_owned(),
                });
            }
        },
    };

    match selected {
        ConnectTunnelTransport::WireGuard => {
            if !wireguard_configured {
                return Err(ConnectTunnelTransportError::MissingConfiguration {
                    transport: ConnectTunnelTransport::WireGuard,
                });
            }
            if !wireguard_available {
                return Err(ConnectTunnelTransportError::Unavailable {
                    transport: ConnectTunnelTransport::WireGuard,
                    reason: "root, the wireguard kernel module, and the ip/wg tools are required"
                        .to_owned(),
                });
            }
        }
        ConnectTunnelTransport::Quic => {
            if !quic_configured {
                return Err(ConnectTunnelTransportError::MissingConfiguration {
                    transport: ConnectTunnelTransport::Quic,
                });
            }
            if !quic_available {
                return Err(ConnectTunnelTransportError::Unavailable {
                    transport: ConnectTunnelTransport::Quic,
                    reason: "this build does not include the QUIC mesh tunnel".to_owned(),
                });
            }
        }
    }
    Ok(selected)
}

async fn activate_transport(
    device_id: &str,
    private_key: Option<WgPrivateKey>,
    config: &ValidatedRemoteConfig,
    transport: ConnectTunnelTransport,
) -> Result<ActivatedTunnel, ApiError> {
    let interface = interface_name(device_id)?;
    match transport {
        ConnectTunnelTransport::WireGuard => {
            let private_key = private_key.ok_or_else(|| {
                tunnel_error("No protected WireGuard key exists for this device.")
            })?;
            let wireguard = build_wireguard(device_id, private_key, config).await?;
            if let Err(error) = wireguard.kernel.start() {
                let cleanup = wireguard.kernel.stop().err().map(|e| e.reason);
                return Err(match cleanup {
                    Some(cleanup) => dataplane_error(error)
                        .with_details(serde_json::json!({"cleanup_error": cleanup})),
                    None => dataplane_error(error),
                });
            }
            Ok(ActivatedTunnel {
                interface: wireguard.kernel.settings().interface.clone(),
                endpoint: wireguard.endpoint.to_string(),
                active: ActiveTunnel::WireGuard {
                    kernel: Box::new(wireguard.kernel),
                    peer_public_key: wireguard.peer_public_key,
                },
            })
        }
        ConnectTunnelTransport::Quic => {
            let quic = build_quic_config(config).await?;
            let expires_at_unix = quic.expires_at_unix;
            let identity = load_quic_identity(device_id)?;
            let (link, client_fingerprint) =
                establish_quic_link(device_id, identity, &quic, config.controller_address).await?;
            let runtime = start_quic_tunnel(
                interface,
                config.assigned_address,
                config.controller_address,
                link,
                client_fingerprint,
                expires_at_unix,
            )
            .await?;
            Ok(ActivatedTunnel {
                interface: runtime.interface().to_owned(),
                endpoint: quic.endpoint.to_string(),
                active: ActiveTunnel::Quic(Box::new(runtime)),
            })
        }
    }
}

async fn build_wireguard(
    device_id: &str,
    private_key: WgPrivateKey,
    config: &ValidatedRemoteConfig,
) -> Result<ValidatedWireGuardConfig, ApiError> {
    let relay_public_key = config
        .relay_public_key
        .as_deref()
        .ok_or_else(|| tunnel_error("Connect config omitted the relay public key."))?;
    let key_bytes = BASE64
        .decode(relay_public_key)
        .map_err(|_| tunnel_error("The relay public key is not valid base64."))?;
    if key_bytes.len() != 32 || BASE64.encode(&key_bytes) != relay_public_key {
        return Err(tunnel_error(
            "The relay public key is not a canonical 32-byte key.",
        ));
    }

    let endpoint = config
        .endpoint
        .as_deref()
        .ok_or_else(|| tunnel_error("Connect config omitted the relay endpoint."))?;
    if endpoint.len() > 512 || endpoint.bytes().any(|byte| byte.is_ascii_whitespace()) {
        return Err(tunnel_error("The relay endpoint is malformed."));
    }

    // DNS is resolved before installing the mesh route, and the resulting
    // underlay endpoint is passed explicitly to KernelWireguard.
    let endpoint = resolve_endpoint(endpoint, config.controller_address).await?;
    if endpoint.port() == 0 {
        return Err(tunnel_error("The relay endpoint port must be nonzero."));
    }

    let interface = interface_name(device_id)?;
    let peer_id = format!("relay-{device_id}");
    let peer = MeshNode {
        id: peer_id.clone(),
        wg_pubkey: WgPublicKey(relay_public_key.to_owned()),
        mesh_ip: config.controller_address.to_string(),
        wg_port: endpoint.port(),
        mesh_transports: compiled_transports(),
        mesh_quic_port: 0,
        mesh_quic_fingerprint: None,
        mesh_quic_relay_endpoint: None,
    };
    let mut peer_endpoints = BTreeMap::new();
    peer_endpoints.insert(peer_id, endpoint);
    let listen_port = ephemeral_udp_port()?;
    let settings = KernelWgSettings::new(
        interface,
        config.assigned_address,
        32,
        TUNNEL_MTU,
        listen_port,
    )
    .with_persistent_keepalive(25);
    let kernel = KernelWireguard::new_with_peer_endpoints(
        settings,
        private_key,
        vec![peer],
        peer_endpoints,
        Arc::new(ozma_mesh::dataplane::SystemCommandRunner::new()),
        Arc::new(SystemSysfs::new()),
    );
    Ok(ValidatedWireGuardConfig {
        kernel,
        peer_public_key: relay_public_key.to_owned(),
        endpoint,
    })
}

async fn build_quic_config(
    config: &ValidatedRemoteConfig,
) -> Result<ValidatedQuicConfig, ApiError> {
    let endpoint = config
        .quic_endpoint
        .as_deref()
        .ok_or_else(|| tunnel_error("Connect config omitted the QUIC tunnel endpoint."))?;
    if endpoint.len() > 512 || endpoint.bytes().any(|byte| byte.is_ascii_whitespace()) {
        return Err(tunnel_error("The QUIC tunnel endpoint is malformed."));
    }
    let fingerprint = parse_quic_pin(config.quic_fingerprint.as_deref())
        .map_err(ConnectTunnelTransportError::into_api_error)?;
    if config.quic_alpn.as_deref() != Some(DEFAULT_MESH_ALPN) {
        return Err(tunnel_error("Connect returned an unsupported QUIC ALPN."));
    }
    let grant = config.quic_grant.as_ref().ok_or_else(|| {
        tunnel_error("Connect omitted the required short-lived QUIC tunnel grant.")
    })?;
    if grant.contract_version != 1
        || grant.grant_id.is_empty()
        || grant.grant_id.len() > 128
        || grant.audience != QUIC_TUNNEL_GRANT_AUDIENCE
        || grant.allowed_routes.as_slice() != [QUIC_TUNNEL_ROUTE]
        || grant.controller_id.is_empty()
        || grant.device_id.is_empty()
        || grant.account_id.is_empty()
        || grant.identity_generation == 0
    {
        return Err(tunnel_error(
            "Connect returned an invalid QUIC tunnel grant.",
        ));
    }
    let issued = DateTime::parse_from_rfc3339(&grant.issued_at)
        .map_err(|_| tunnel_error("QUIC grant issued_at is invalid."))?;
    let expires = DateTime::parse_from_rfc3339(&grant.expires_at)
        .map_err(|_| tunnel_error("QUIC grant expires_at is invalid."))?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    if issued.timestamp() > now + QUIC_TUNNEL_GRANT_CLOCK_SKEW.as_secs() as i64
        || expires.timestamp() <= now
        || expires.timestamp() <= issued.timestamp()
        || expires.timestamp() - issued.timestamp()
            > QUIC_TUNNEL_GRANT_MAX_LIFETIME.as_secs() as i64
        || expires.timestamp() - now
            > QUIC_TUNNEL_GRANT_MAX_LIFETIME.as_secs() as i64
                + QUIC_TUNNEL_GRANT_CLOCK_SKEW.as_secs() as i64
    {
        return Err(tunnel_error(
            "QUIC tunnel grant is expired or outside its allowed lifetime.",
        ));
    }

    // QUIC descriptors carry `IP:PORT`, so hostname underlay endpoints are
    // resolved before the mesh route is installed. This keeps the tunnel from
    // recursing through itself.
    let endpoint = resolve_endpoint(endpoint, config.controller_address).await?;
    if endpoint.port() == 0 {
        return Err(tunnel_error(
            "The QUIC tunnel endpoint port must be nonzero.",
        ));
    }
    let descriptor = TunnelDescriptor::quic(
        endpoint.to_string(),
        fingerprint.clone(),
        Some(DEFAULT_MESH_ALPN.to_owned()),
        QUIC_TUNNEL_MTU,
    );
    descriptor.validate().map_err(|error| {
        ApiError::new("client.connect-tunnel", error.to_string())
            .with_details(serde_json::json!({"mesh_error": "invalid_quic_descriptor"}))
    })?;
    Ok(ValidatedQuicConfig {
        endpoint,
        fingerprint,
        descriptor,
        expires_at_unix: expires.timestamp(),
    })
}

fn parse_quic_pin(fingerprint: Option<&str>) -> Result<String, ConnectTunnelTransportError> {
    let fingerprint = fingerprint
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or(ConnectTunnelTransportError::MissingQuicFingerprint)?;
    parse_certificate_fingerprint(fingerprint)
        .map(|bytes| format_certificate_fingerprint(&bytes))
        .map_err(|error| ConnectTunnelTransportError::InvalidFingerprint {
            reason: error.to_string(),
        })
}

fn load_quic_identity(device_id: &str) -> Result<MeshTlsIdentity, ApiError> {
    let directory = connect_quic_state_directory(device_id)?;
    MeshTlsIdentity::load_or_create(&directory, &format!("connect-{device_id}")).map_err(
        |error| {
            ApiError::new("client.connect-tunnel", error.to_string())
                .with_details(serde_json::json!({
                    "mesh_error": "quic_identity",
                    "state_directory": directory.display().to_string(),
                }))
                .with_remediation(
                    "Ensure the per-user state directory is writable; the QUIC identity is reused across reconnects.",
                )
        },
    )
}

fn connect_quic_state_directory(device_id: &str) -> Result<PathBuf, ApiError> {
    Uuid::parse_str(device_id)
        .map_err(|_| tunnel_error("Connect returned a non-UUID device ID."))?;
    let base = if let Some(path) = std::env::var_os(CONNECT_STATE_DIR_ENV) {
        PathBuf::from(path)
    } else if let Some(path) = std::env::var_os("XDG_STATE_HOME") {
        PathBuf::from(path).join("ozma").join("connect")
    } else if let Some(home) = std::env::var_os("HOME") {
        PathBuf::from(home)
            .join(".local")
            .join("state")
            .join("ozma")
            .join("connect")
    } else {
        return Err(tunnel_error(
            "No per-user state directory is available for the QUIC client identity.",
        )
        .with_remediation(format!(
            "Set {CONNECT_STATE_DIR_ENV}, XDG_STATE_HOME, or HOME."
        )));
    };
    Ok(base.join("quic").join(device_id))
}

async fn establish_quic_link(
    device_id: &str,
    identity: MeshTlsIdentity,
    config: &ValidatedQuicConfig,
    controller_address: Ipv4Addr,
) -> Result<(Arc<QuicMeshLink>, String), ApiError> {
    let client_fingerprint = identity.fingerprint();
    let connector = QuicTunnelConnector::new(
        identity,
        QuicTunnelConfig {
            alpn: DEFAULT_MESH_ALPN.to_owned(),
            mtu: QUIC_TUNNEL_MTU,
            ..QuicTunnelConfig::default()
        },
    )
    .map_err(|error| quic_error(error, "create the QUIC connector"))?;
    let peer = MeshNode {
        id: format!("connect-relay-{device_id}"),
        wg_pubkey: WgPublicKey(String::new()),
        mesh_ip: controller_address.to_string(),
        wg_port: 0,
        mesh_transports: vec![MeshTransport::Quic],
        mesh_quic_port: config.endpoint.port(),
        mesh_quic_fingerprint: Some(config.fingerprint.clone()),
        mesh_quic_relay_endpoint: None,
    };
    let link = connector
        .connect(peer, &config.descriptor)
        .await
        .map_err(|error| quic_error(error, "establish the QUIC tunnel"))?;
    Ok((Arc::new(link), client_fingerprint))
}

async fn start_quic_tunnel(
    interface: String,
    assigned_address: Ipv4Addr,
    controller_address: Ipv4Addr,
    link: Arc<QuicMeshLink>,
    client_fingerprint: String,
    expires_at_unix: i64,
) -> Result<QuicConnectTunnel, ApiError> {
    let negotiated_mtu = u16::try_from(link.mtu())
        .unwrap_or(QUIC_TUNNEL_MTU)
        .clamp(MIN_QUIC_TUNNEL_MTU, QUIC_TUNNEL_MTU);
    let dataplane = Arc::new(MeshDataplane::system(
        DataplaneConfig::new(interface.clone(), assigned_address, 32, negotiated_mtu)
            .with_peer_routes(vec![controller_address])
            .with_forwarding(false),
    ));
    if let Err(error) = dataplane.start() {
        return Err(dataplane_error(error));
    }
    let pump = match start_tun_bridge(&interface, link.clone(), PumpConfig::default()).await {
        Ok(pump) => pump,
        Err(error) => {
            let _ = dataplane.stop();
            return Err(pump_error(error));
        }
    };
    let expiry_pump = pump.clone();
    let expiry_dataplane = dataplane.clone();
    let expiry_link = link.clone();
    let expiry_task = tokio::spawn(async move {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        sleep(Duration::from_secs(
            expires_at_unix.saturating_sub(now).max(0) as u64,
        ))
        .await;
        expiry_pump.stop();
        let _ = expiry_dataplane.stop();
        let _ = expiry_link.close().await;
    });
    Ok(QuicConnectTunnel {
        link,
        pump,
        dataplane,
        client_fingerprint,
        interface,
        expiry_task: Some(expiry_task),
    })
}

async fn resolve_endpoint(
    endpoint: &str,
    controller_address: Ipv4Addr,
) -> Result<SocketAddr, ApiError> {
    let mut addresses = lookup_host(endpoint)
        .await
        .map_err(|_| tunnel_error("Could not resolve the Connect tunnel endpoint."))?;
    let resolved = addresses.find(|address| {
        !address.ip().is_unspecified()
            && !address.ip().is_multicast()
            && address.ip() != std::net::IpAddr::V4(controller_address)
    });
    resolved.ok_or_else(|| tunnel_error("The tunnel endpoint has no usable underlay address."))
}

fn interface_name(device_id: &str) -> Result<String, ApiError> {
    let id = Uuid::parse_str(device_id)
        .map_err(|_| tunnel_error("Connect returned a non-UUID device ID."))?;
    Ok(format!("ozc{}", &id.simple().to_string()[..8]))
}

fn ephemeral_udp_port() -> Result<u16, ApiError> {
    UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .and_then(|socket| socket.local_addr())
        .map(|address| address.port())
        .map_err(|_| tunnel_error("Could not select a local WireGuard UDP port."))
}

fn parse_health_url(raw: &str, controller: Option<Ipv4Addr>) -> Result<Url, ApiError> {
    let url = Url::parse(raw).map_err(|_| tunnel_error("Controller health URL is invalid."))?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/health"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(tunnel_error(
            "Controller health URL must be an http(s) /health URL without credentials, query, or fragment.",
        ));
    }
    let host = url
        .host_str()
        .ok_or_else(|| tunnel_error("Controller health URL has no host."))?;
    let address = host.parse::<Ipv4Addr>().map_err(|_| {
        tunnel_error("Controller health URL host must be the controller IPv4 address.")
    })?;
    if controller.is_some_and(|expected| expected != address) {
        return Err(tunnel_error(
            "Controller health URL does not target the allowed /32 route.",
        ));
    }
    Ok(url)
}

fn health_client() -> Result<HttpClient, ApiError> {
    HttpClient::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(STATUS_PROBE_TIMEOUT)
        .build()
        .map_err(|_| tunnel_error("Could not create the controller health client."))
}

fn tunnel_error(message: impl Into<String>) -> ApiError {
    ApiError::new("client.connect-tunnel", message).with_remediation(
        "Check Connect configuration, the Linux network requirements for the selected transport, and the controller health URL.",
    )
}

fn dataplane_error(error: DataplaneError) -> ApiError {
    ApiError::new("client.connect-tunnel", error.reason)
        .with_details(serde_json::json!({"dataplane_code": error.code}))
        .with_remediation("The Linux tunnel interface could not be configured or removed.")
}

fn pump_error(error: PumpError) -> ApiError {
    ApiError::new("client.connect-tunnel", error.reason)
        .with_details(serde_json::json!({"pump_code": error.code}))
        .with_remediation("The QUIC tunnel could not attach to its TUN interface.")
}

fn quic_error(error: ozma_mesh::MeshError, operation: &str) -> ApiError {
    let mesh_error = match &error {
        ozma_mesh::MeshError::TunnelUnauthenticated(_) => "unauthenticated",
        ozma_mesh::MeshError::TunnelMtu(_) => "mtu",
        ozma_mesh::MeshError::TransportInvalid(_) => "invalid",
        ozma_mesh::MeshError::TransportUnavailable(_) => "unavailable",
        ozma_mesh::MeshError::TransportUnsupported(_) => "unsupported",
        _ => "other",
    };
    ApiError::new(
        "client.connect-tunnel",
        format!("Could not {operation}: {error}"),
    )
    .with_details(serde_json::json!({"mesh_error": mesh_error}))
    .with_remediation(
        "Verify the Connect QUIC endpoint and pinned certificate fingerprint, and that the relay trusts this client's QUIC certificate.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use ozma_mesh::{QuicTunnelListener, TrustedMeshPeer, TunIo};
    use tokio::sync::{mpsc, Mutex};
    use tokio::time::timeout;

    fn identity(name: &str) -> MeshTlsIdentity {
        MeshTlsIdentity::generate(name).expect("generate mesh identity")
    }

    fn relay_config(endpoint: SocketAddr, fingerprint: String) -> ValidatedQuicConfig {
        ValidatedQuicConfig {
            endpoint,
            fingerprint: fingerprint.clone(),
            descriptor: TunnelDescriptor::quic(
                endpoint.to_string(),
                fingerprint,
                Some(DEFAULT_MESH_ALPN.to_owned()),
                QUIC_TUNNEL_MTU,
            ),
            expires_at_unix: 60,
        }
    }

    fn ipv4_packet(length: usize) -> Vec<u8> {
        assert!(length >= 20);
        let mut packet = vec![0u8; length];
        packet[0] = 0x45;
        packet[2..4].copy_from_slice(&(length as u16).to_be_bytes());
        packet[8] = 64;
        packet[9] = 17;
        packet[12..16].copy_from_slice(&[10, 200, 0, 2]);
        packet[16..20].copy_from_slice(&[10, 200, 0, 254]);
        packet
    }

    struct FakeTun {
        inbound: Mutex<mpsc::UnboundedReceiver<Vec<u8>>>,
        outbound: mpsc::UnboundedSender<Vec<u8>>,
    }

    #[async_trait]
    impl TunIo for FakeTun {
        async fn read_packet(&self, buffer: &mut [u8]) -> Result<usize, PumpError> {
            let packet = self
                .inbound
                .lock()
                .await
                .recv()
                .await
                .ok_or_else(|| PumpError::tun_read("fake TUN input closed"))?;
            if packet.len() > buffer.len() {
                return Err(PumpError::packet_too_large(packet.len(), buffer.len()));
            }
            buffer[..packet.len()].copy_from_slice(&packet);
            Ok(packet.len())
        }

        async fn write_packet(&self, packet: &[u8]) -> Result<usize, PumpError> {
            self.outbound
                .send(packet.to_vec())
                .map(|_| packet.len())
                .map_err(|_| PumpError::tun_write("fake TUN output closed"))
        }
    }

    #[test]
    fn selection_prefers_wireguard_only_when_backend_and_config_exist() {
        assert_eq!(
            select_connect_transport(
                ConnectTunnelTransportPreference::Auto,
                None,
                true,
                true,
                true,
                true
            )
            .unwrap(),
            ConnectTunnelTransport::WireGuard
        );
        assert_eq!(
            select_connect_transport(
                ConnectTunnelTransportPreference::Auto,
                None,
                false,
                true,
                true,
                true
            )
            .unwrap(),
            ConnectTunnelTransport::Quic
        );
        assert_eq!(
            select_connect_transport(
                ConnectTunnelTransportPreference::Auto,
                None,
                true,
                false,
                true,
                true
            )
            .unwrap(),
            ConnectTunnelTransport::Quic
        );
    }

    #[test]
    fn explicit_transports_never_fall_back() {
        assert_eq!(
            select_connect_transport(
                ConnectTunnelTransportPreference::WireGuard,
                None,
                false,
                true,
                true,
                true
            )
            .unwrap_err(),
            ConnectTunnelTransportError::Unavailable {
                transport: ConnectTunnelTransport::WireGuard,
                reason: "root, the wireguard kernel module, and the ip/wg tools are required"
                    .to_owned(),
            }
        );
        assert_eq!(
            select_connect_transport(
                ConnectTunnelTransportPreference::Quic,
                Some("wg"),
                true,
                true,
                true,
                true
            )
            .unwrap_err(),
            ConnectTunnelTransportError::Unsupported {
                requested: ConnectTunnelTransport::Quic,
                advertised: ConnectTunnelTransport::WireGuard,
            }
        );
    }

    #[test]
    fn connect_advertisement_restricts_auto_selection() {
        assert_eq!(
            select_connect_transport(
                ConnectTunnelTransportPreference::Auto,
                Some("quic"),
                true,
                true,
                true,
                true
            )
            .unwrap(),
            ConnectTunnelTransport::Quic
        );
        assert_eq!(
            select_connect_transport(
                ConnectTunnelTransportPreference::Auto,
                Some("quic"),
                true,
                true,
                true,
                false
            )
            .unwrap_err(),
            ConnectTunnelTransportError::MissingConfiguration {
                transport: ConnectTunnelTransport::Quic,
            }
        );
        assert_eq!(
            select_connect_transport(
                ConnectTunnelTransportPreference::Auto,
                Some("nonsense"),
                true,
                true,
                true,
                true
            )
            .unwrap_err(),
            ConnectTunnelTransportError::InvalidAdvertisement {
                advertised: "nonsense".to_owned(),
            }
        );
    }

    #[test]
    fn auto_without_any_config_is_a_typed_error() {
        assert!(matches!(
            select_connect_transport(
                ConnectTunnelTransportPreference::Auto,
                None,
                true,
                false,
                true,
                false
            )
            .unwrap_err(),
            ConnectTunnelTransportError::NoSupportedTransport { .. }
        ));
        assert!(matches!(
            select_connect_transport(
                ConnectTunnelTransportPreference::Auto,
                None,
                false,
                true,
                true,
                false
            )
            .unwrap_err(),
            ConnectTunnelTransportError::Unavailable {
                transport: ConnectTunnelTransport::WireGuard,
                ..
            }
        ));
    }

    #[test]
    fn missing_or_invalid_quic_pin_is_typed() {
        assert_eq!(
            parse_quic_pin(None).unwrap_err(),
            ConnectTunnelTransportError::MissingQuicFingerprint
        );
        assert!(matches!(
            parse_quic_pin(Some("not-a-fingerprint")).unwrap_err(),
            ConnectTunnelTransportError::InvalidFingerprint { .. }
        ));
        let good = "ab".repeat(32);
        assert_eq!(parse_quic_pin(Some(&good)).unwrap(), good);
        assert_eq!(
            parse_quic_pin(Some(&format!("sha256:{}", good.to_uppercase()))).unwrap(),
            good
        );
    }

    #[test]
    fn status_serde_accepts_old_json_and_round_trips_transport_fields() {
        let old: LinuxConnectTunnelStatus = serde_json::from_str(
            r#"{"device_id":"d","interface":"ozc1","wireguard_handshake":true,"controller_reachable":true,"connected":true}"#,
        )
        .expect("old status parses");
        assert_eq!(old.transport, ConnectTunnelTransport::WireGuard);
        assert_eq!(old.endpoint, None);
        assert!(!old.mesh_link);

        let status = LinuxConnectTunnelStatus {
            device_id: "d".to_owned(),
            interface: "ozc1".to_owned(),
            transport: ConnectTunnelTransport::Quic,
            endpoint: Some("192.0.2.1:51821".to_owned()),
            wireguard_handshake: false,
            mesh_link: true,
            controller_reachable: true,
            connected: true,
        };
        let json = serde_json::to_string(&status).expect("serialize status");
        let decoded: LinuxConnectTunnelStatus =
            serde_json::from_str(&json).expect("round-trip status");
        assert_eq!(decoded, status);
    }

    #[tokio::test]
    async fn quic_link_rejects_a_wrong_fingerprint() {
        let listener_identity = identity("relay");
        let client_identity = identity("client");
        let client_peer = MeshNode {
            id: "client".to_owned(),
            wg_pubkey: WgPublicKey(String::new()),
            mesh_ip: "10.200.0.2".to_owned(),
            wg_port: 0,
            mesh_transports: vec![MeshTransport::Quic],
            mesh_quic_port: 0,
            mesh_quic_fingerprint: Some(client_identity.fingerprint()),
            mesh_quic_relay_endpoint: None,
        };
        let listener = QuicTunnelListener::bind(
            "127.0.0.1:0".parse().expect("loopback bind"),
            listener_identity.clone(),
            vec![
                TrustedMeshPeer::new(client_peer, client_identity.fingerprint())
                    .expect("trust client"),
            ],
            QuicTunnelConfig::default(),
        )
        .expect("bind listener");
        let endpoint = listener.local_addr().expect("listener address");
        let mut config = relay_config(endpoint, listener_identity.fingerprint());
        // A well-formed pin that is not the listener's certificate.
        let wrong = if listener_identity.fingerprint() == "00".repeat(32) {
            "11".repeat(32)
        } else {
            "00".repeat(32)
        };
        config.fingerprint = wrong.clone();
        config.descriptor.certificate_fingerprint = Some(wrong);
        let accept = tokio::spawn(async move { listener.accept().await });
        let error = establish_quic_link(
            "00000000-0000-4000-8000-000000000001",
            client_identity,
            &config,
            CONTROLLER_MESH_ADDRESS,
        )
        .await
        .expect_err("wrong pin must be rejected");
        assert_eq!(error.code, "client.connect-tunnel");
        assert_eq!(error.details["mesh_error"], "unauthenticated");
        let _ = timeout(Duration::from_secs(2), accept).await;
    }

    #[tokio::test]
    async fn quic_link_and_fake_tun_forward_packets_over_loopback() {
        let listener_identity = identity("relay");
        let client_identity = identity("client");
        let client_peer = MeshNode {
            id: "client".to_owned(),
            wg_pubkey: WgPublicKey(String::new()),
            mesh_ip: "10.200.0.2".to_owned(),
            wg_port: 0,
            mesh_transports: vec![MeshTransport::Quic],
            mesh_quic_port: 0,
            mesh_quic_fingerprint: Some(client_identity.fingerprint()),
            mesh_quic_relay_endpoint: None,
        };
        let listener = QuicTunnelListener::bind(
            "127.0.0.1:0".parse().expect("loopback bind"),
            listener_identity.clone(),
            vec![
                TrustedMeshPeer::new(client_peer, client_identity.fingerprint())
                    .expect("trust client"),
            ],
            QuicTunnelConfig::default(),
        )
        .expect("bind listener");
        let endpoint = listener.local_addr().expect("listener address");
        let config = relay_config(endpoint, listener_identity.fingerprint());

        let accept = tokio::spawn(async move { listener.accept().await.expect("accept") });
        let (client_link, _fingerprint) = establish_quic_link(
            "00000000-0000-4000-8000-000000000001",
            client_identity,
            &config,
            CONTROLLER_MESH_ADDRESS,
        )
        .await
        .expect("connect");
        let server_link = accept.await.expect("accept task");

        let (tun_in_tx, tun_in_rx) = mpsc::unbounded_channel();
        let (tun_out_tx, mut tun_out_rx) = mpsc::unbounded_channel();
        let tun = Arc::new(FakeTun {
            inbound: Mutex::new(tun_in_rx),
            outbound: tun_out_tx,
        });
        let pump = PacketPump::new(
            tun,
            Arc::new(ozma_mesh::tun_bridge::LinkTunnelIo::new(
                client_link.clone() as Arc<dyn MeshLink>,
            )),
            PumpConfig::default(),
        );
        pump.start().expect("start pump");

        // TUN -> client QUIC link -> listener link.
        tun_in_tx
            .send(ipv4_packet(64))
            .expect("inject into fake TUN");
        let received = timeout(Duration::from_secs(3), server_link.recv_packet())
            .await
            .expect("tunnel receive timed out")
            .expect("tunnel receive");
        assert_eq!(received, ipv4_packet(64));

        // Listener link -> client QUIC link -> fake TUN.
        server_link
            .send_packet(&ipv4_packet(48))
            .await
            .expect("server send");
        let written = timeout(Duration::from_secs(3), tun_out_rx.recv())
            .await
            .expect("TUN write timed out")
            .expect("TUN write");
        assert_eq!(written, ipv4_packet(48));

        pump.stop();
        assert_eq!(pump.state(), PumpState::Stopped);
        let _ = client_link.close().await;
    }

    #[test]
    fn connect_quic_state_directory_is_per_device() {
        let device = "00000000-0000-4000-8000-000000000001";
        let directory = connect_quic_state_directory(device).expect("state directory");
        assert!(directory.ends_with(Path::new("quic").join(device)));
        assert!(connect_quic_state_directory("not-a-uuid").is_err());
    }
}
