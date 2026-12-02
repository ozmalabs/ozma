// SPDX-License-Identifier: AGPL-3.0-only
//! Linux-only user-device tunnel lifecycle for Ozma Connect.
//!
//! This first alpha slice accepts the current Connect contract's single
//! controller route (`10.200.0.254/32`) and uses the Linux kernel WireGuard
//! backend. It requires root, a loaded WireGuard module, `ip`, `wg`, and an
//! unlocked Secret Service. Configuration alone never reports a connection:
//! a recent kernel handshake and an HTTP 200 from the caller-supplied
//! controller `/health` URL are both required.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use ozma_mesh::dataplane::{SystemCommandRunner, SystemSysfs};
use ozma_mesh::{
    KernelWgSettings, KernelWireguard, MeshNode, WgPrivateKey, WgPublicKey, DEFAULT_KERNEL_MTU,
};
use ozma_protocol::ApiError;
use reqwest::{redirect::Policy, Client as HttpClient, Url};
use tokio::net::lookup_host;
use tokio::time::sleep;
use uuid::Uuid;

use crate::connect::{
    new_connect_registration_id, ConnectClient, ConnectDeviceEnrollmentRequest,
    ConnectRemoteAccessConfig, ConnectRemoteConfigStatus, ConnectSession,
};
use crate::connect_key_store::{ConnectDeviceKeyStore, ConnectServiceProofKey};

const CONTROLLER_MESH_ADDRESS: Ipv4Addr = Ipv4Addr::new(10, 200, 0, 254);
const CLIENT_MESH_NETWORK: Ipv4Addr = Ipv4Addr::new(10, 200, 0, 0);
const TUNNEL_MTU: u16 = DEFAULT_KERNEL_MTU;
const STATUS_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);
const POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Enrollment inputs that are safe to keep separate from the generated key.
#[derive(Clone, Debug)]
pub struct LinuxConnectDeviceInfo {
    pub controller_id: String,
    pub name: String,
    pub platform: String,
    pub client_version: String,
}

/// Observable tunnel state. `connected` is true only when both the kernel has
/// a recent WireGuard handshake and the configured controller health URL
/// returned HTTP 200 through the tunnel route.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinuxConnectTunnelStatus {
    pub device_id: String,
    pub interface: String,
    pub wireguard_handshake: bool,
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
    peer_public_key: String,
    kernel: Option<KernelWireguard>,
}

impl std::fmt::Debug for LinuxConnectTunnel {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LinuxConnectTunnel")
            .field("account_id", &self.account_id)
            .field("device_id", &self.device_id)
            .field("interface", &self.interface)
            .field("controller_address", &self.controller_address)
            .field("health_url", &self.health_url)
            .field("kernel_active", &self.kernel.is_some())
            .finish()
    }
}

impl LinuxConnectTunnel {
    /// Enroll or retry the same pending device registration, then apply its
    /// WireGuard settings. `registration_id` is caller-generated so a timeout
    /// can be retried with the same protected key and server-side identity.
    pub async fn enroll_and_connect(
        client: ConnectClient,
        session: &ConnectSession,
        key_store: Arc<dyn ConnectDeviceKeyStore>,
        info: LinuxConnectDeviceInfo,
        registration_id: Option<String>,
        controller_health_url: &str,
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

        let config = response.config;
        let validated = match validate_remote_config(&config, &device_id).await {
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
        let kernel = match build_kernel(&device_id, private_key, &validated).await {
            Ok(kernel) => kernel,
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
        if let Err(error) = kernel.start() {
            let cleanup = kernel.stop().err().map(|e| e.reason);
            return Self::compensate_enrollment(
                &client,
                session,
                &key_store,
                &account_id,
                &registration_id,
                &device_id,
                match cleanup {
                    Some(cleanup) => dataplane_error(error)
                        .with_details(serde_json::json!({"cleanup_error": cleanup})),
                    None => dataplane_error(error),
                },
            )
            .await;
        }

        let peer_public_key = validated.relay_public_key.clone();
        let mut tunnel = Self {
            client,
            key_store,
            account_id,
            device_id,
            interface: kernel.settings().interface.clone(),
            controller_address: validated.controller_address,
            health_url,
            health_client,
            peer_public_key,
            kernel: Some(kernel),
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
    pub async fn connect_existing(
        client: ConnectClient,
        session: &ConnectSession,
        key_store: Arc<dyn ConnectDeviceKeyStore>,
        device_id: &str,
        controller_health_url: &str,
        timeout: Duration,
    ) -> Result<Self, ApiError> {
        let account_id = session.user.id.clone();
        let private_key = key_store
            .load(&account_id, device_id)?
            .ok_or_else(|| tunnel_error("No protected WireGuard key exists for this device."))?;
        let config = client.device_config(session, device_id).await?;
        let validated = validate_remote_config(&config, device_id).await?;
        let health_url =
            parse_health_url(controller_health_url, Some(validated.controller_address))?;
        let health_client = health_client()?;
        let kernel = build_kernel(device_id, private_key, &validated).await?;
        if let Err(error) = kernel.start() {
            let _ = kernel.stop();
            return Err(dataplane_error(error));
        }
        let mut tunnel = Self {
            client,
            key_store,
            account_id,
            device_id: device_id.to_owned(),
            interface: kernel.settings().interface.clone(),
            controller_address: validated.controller_address,
            health_url,
            health_client,
            peer_public_key: validated.relay_public_key,
            kernel: Some(kernel),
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

    /// Check both the live WireGuard handshake and the configured controller
    /// health endpoint. This performs a new HTTP probe on every call.
    pub async fn status(&self) -> Result<LinuxConnectTunnelStatus, ApiError> {
        let handshake = self.kernel.as_ref().is_some_and(|kernel| {
            kernel
                .peer_statuses()
                .iter()
                .any(|peer| peer.node.wg_pubkey.0 == self.peer_public_key && peer.established)
        });
        let controller_reachable = self.health_probe().await;
        Ok(LinuxConnectTunnelStatus {
            device_id: self.device_id.clone(),
            interface: self.interface.clone(),
            wireguard_handshake: handshake,
            controller_reachable,
            connected: handshake && controller_reachable,
        })
    }

    /// Stop the local interface and its routes without revoking the server
    /// device. The protected key remains for a later reconnect.
    pub fn disconnect(&mut self) -> Result<(), ApiError> {
        if let Some(kernel) = self.kernel.as_ref() {
            kernel.stop().map_err(dataplane_error)?;
        }
        self.kernel = None;
        Ok(())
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
                    "The WireGuard handshake and controller health check did not both succeed before timeout.",
                )
                .with_details(serde_json::json!({
                    "device_id": self.device_id,
                    "interface": self.interface,
                    "wireguard_handshake": status.wireguard_handshake,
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

impl Drop for LinuxConnectTunnel {
    fn drop(&mut self) {
        if let Some(kernel) = self.kernel.take() {
            let _ = kernel.stop();
        }
    }
}

struct ValidatedRemoteConfig {
    assigned_address: Ipv4Addr,
    controller_address: Ipv4Addr,
    relay_public_key: String,
    endpoint: SocketAddr,
}

fn validate_registration_id(registration_id: &str) -> Result<(), ApiError> {
    Uuid::parse_str(registration_id)
        .ok()
        .filter(|id| id.get_version_num() == 4)
        .map(|_| ())
        .ok_or_else(|| tunnel_error("registration_id must be a UUID v4 string."))
}

async fn validate_remote_config(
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

    let relay_public_key = config
        .relay_pubkey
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
    let endpoint = resolve_endpoint(endpoint, controller_address).await?;
    if endpoint.port() == 0 {
        return Err(tunnel_error("The relay endpoint port must be nonzero."));
    }
    Ok(ValidatedRemoteConfig {
        assigned_address,
        controller_address,
        relay_public_key: relay_public_key.to_owned(),
        endpoint,
    })
}

async fn build_kernel(
    device_id: &str,
    private_key: WgPrivateKey,
    config: &ValidatedRemoteConfig,
) -> Result<KernelWireguard, ApiError> {
    let interface = interface_name(device_id)?;
    let peer_id = format!("relay-{device_id}");
    let peer = MeshNode {
        id: peer_id.clone(),
        wg_pubkey: WgPublicKey(config.relay_public_key.clone()),
        mesh_ip: config.controller_address.to_string(),
        wg_port: config.endpoint.port(),
        mesh_transports: ozma_mesh::compiled_transports(),
        mesh_quic_port: 0,
        mesh_quic_fingerprint: None,
    };
    let endpoint = config.endpoint;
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
    Ok(KernelWireguard::new_with_peer_endpoints(
        settings,
        private_key,
        vec![peer],
        peer_endpoints,
        Arc::new(SystemCommandRunner::new()),
        Arc::new(SystemSysfs::new()),
    ))
}

async fn resolve_endpoint(
    endpoint: &str,
    controller_address: Ipv4Addr,
) -> Result<SocketAddr, ApiError> {
    let mut addresses = lookup_host(endpoint)
        .await
        .map_err(|_| tunnel_error("Could not resolve the Connect relay endpoint."))?;
    let resolved = addresses.find(|address| {
        !address.ip().is_unspecified()
            && !address.ip().is_multicast()
            && address.ip() != std::net::IpAddr::V4(controller_address)
    });
    resolved.ok_or_else(|| tunnel_error("The relay endpoint has no usable underlay address."))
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
        "Check Connect configuration, Linux WireGuard requirements, and the controller health URL.",
    )
}

fn dataplane_error(error: ozma_mesh::DataplaneError) -> ApiError {
    ApiError::new("client.connect-tunnel", error.reason)
        .with_details(serde_json::json!({"dataplane_code": error.code}))
        .with_remediation("The Linux WireGuard interface could not be configured or removed.")
}
