// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Opt-in Connect registration, heartbeat, metrics push, and WireGuard relay
//! client ported from `ozma-agent` (`client.rs`, `relay.rs`, `mesh.rs`).
//!
//! All network I/O is strictly opt-in via [`ConnectRelayConfig`]: when `token`
//! or `api_base` is empty, [`ConnectRelayConfig::is_enabled`] returns `false`
//! and no socket or HTTP client activity is performed.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt;
use ozma_mesh::{MeshNode, WgPublicKey};
use reqwest::{Certificate, Client, Identity};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::task::JoinHandle;
use tokio::time::sleep;
use tracing::{debug, info, warn};

const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(60);
const DEFAULT_WG_CONFIG_PATH: &str = "/etc/wireguard/ozma-relay.conf";
const MAX_MESH_PEERS: usize = 4096;
const MAX_MESH_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

fn mesh_response_capacity_hint(content_length: Option<u64>) -> usize {
    content_length
        .and_then(|length| usize::try_from(length).ok())
        .unwrap_or(0)
        .min(MAX_MESH_RESPONSE_BYTES)
}
const MAX_CONNECT_RESPONSE_BYTES: usize = 1024 * 1024;
const MAX_CONNECT_CERT_BYTES: u64 = 4 * 1024 * 1024;
const MAX_WG_COMMAND_STDOUT: usize = 64 * 1024;
const MAX_WG_COMMAND_STDERR: usize = 64 * 1024;

async fn run_wg_command(
    args: &[&str],
) -> std::io::Result<(std::process::ExitStatus, Vec<u8>, Vec<u8>)> {
    let mut child = Command::new("wg-quick")
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let stdout_read = async { read_bounded(&mut stdout, MAX_WG_COMMAND_STDOUT).await };
    let stderr_read = async { read_bounded(&mut stderr, MAX_WG_COMMAND_STDERR).await };
    let (stdout, stderr) = tokio::join!(stdout_read, stderr_read);
    let status = child.wait().await?;
    Ok((status, stdout?, stderr?))
}

async fn read_bounded<R: AsyncRead + Unpin>(
    reader: &mut R,
    limit: usize,
) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader
        .take((limit + 1) as u64)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() > limit {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("command output exceeds {limit} bytes"),
        ));
    }
    Ok(bytes)
}

fn read_connect_pem(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut file = fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.by_ref()
        .take(MAX_CONNECT_CERT_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_CONNECT_CERT_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("file exceeds {MAX_CONNECT_CERT_BYTES} bytes"),
        ));
    }
    Ok(bytes)
}

/// The controller's mesh peer view contains runtime state in addition to the
/// identity fields needed to configure a local tunnel. Keep this wire type
/// deliberately narrow so malformed or incomplete peers cannot reach the
/// mesh manager.
#[derive(Debug, Deserialize)]
struct ControllerMeshPeer {
    id: String,
    mesh_ip: String,
    wg_port: u16,
    wg_pubkey: String,
}

fn parse_mesh_peer(value: &Value) -> Result<MeshNode, String> {
    let peer: ControllerMeshPeer = serde_json::from_value(value.clone())
        .map_err(|error| format!("peer record is missing required fields: {error}"))?;
    let id = peer.id.trim();
    if id.is_empty() {
        return Err("peer id must not be empty".to_owned());
    }
    let mesh_ip = peer.mesh_ip.trim();
    let address = mesh_ip
        .parse::<std::net::Ipv4Addr>()
        .map_err(|_| format!("peer {id:?} has invalid mesh_ip {mesh_ip:?}"))?;
    if address.is_unspecified() || address.is_multicast() {
        return Err(format!("peer {id:?} has unusable mesh_ip {mesh_ip:?}"));
    }
    if peer.wg_port == 0 {
        return Err(format!("peer {id:?} has an invalid WireGuard port"));
    }
    let public_key = WgPublicKey(peer.wg_pubkey.trim().to_owned());
    public_key
        .to_bytes()
        .map_err(|error| format!("peer {id:?} has invalid WireGuard key: {error}"))?;
    Ok(MeshNode {
        id: id.to_owned(),
        mesh_ip: address.to_string(),
        wg_port: peer.wg_port,
        wg_pubkey: public_key,
        mesh_transports: ozma_mesh::compiled_transports(),
        mesh_quic_port: 0,
        mesh_quic_fingerprint: None,
        mesh_quic_relay_endpoint: None,
    })
}

// ── Errors ───────────────────────────────────────────────────────────────────

/// Typed errors returned by [`ConnectRelayClient`].
#[derive(Debug, Error)]
pub enum ConnectRelayError {
    /// Connect relay is disabled because `token` or `api_base` is empty.
    #[error("connect relay is not configured (empty token or api_base)")]
    NotConfigured,

    /// Transport or connection failure (DNS, TCP connect refused, timeout).
    #[error("connect endpoint {url} unreachable: {source}")]
    Unreachable {
        url: String,
        #[source]
        source: reqwest::Error,
    },

    /// The Connect server returned a non-2xx HTTP status.
    #[error("connect {endpoint} returned HTTP {status}: {body}")]
    HttpStatus {
        endpoint: String,
        status: u16,
        body: String,
    },

    /// The Connect server returned a malformed or unsuccessful payload.
    #[error("invalid connect response from {endpoint}: {reason}")]
    InvalidResponse { endpoint: String, reason: String },

    /// Failed to construct the HTTP/mTLS client.
    #[error("failed to build connect HTTP client: {0}")]
    ClientBuild(String),

    /// Failed to write or bring up the WireGuard relay tunnel.
    #[error("wireguard relay setup failed: {0}")]
    RelaySetup(String),
}

impl ConnectRelayError {
    /// Stable machine-readable error code for controller diagnostics.
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotConfigured => "connect.not-configured",
            Self::Unreachable { .. } => "connect.unreachable",
            Self::HttpStatus { .. } => "connect.http-status",
            Self::InvalidResponse { .. } => "connect.invalid-response",
            Self::ClientBuild(_) => "connect.client-build",
            Self::RelaySetup(_) => "connect.relay-setup",
        }
    }

    /// Whether the failure indicates the remote Connect/controller endpoint
    /// could not be reached.
    pub fn is_unreachable(&self) -> bool {
        matches!(self, Self::Unreachable { .. })
    }
}

// ── Config ───────────────────────────────────────────────────────────────────

/// Opt-in configuration for the Connect / mesh relay client.
#[derive(Debug, Clone)]
pub struct ConnectRelayConfig {
    /// Connect API base URL (e.g. `https://connect.ozma.dev/api/v1`).
    /// Empty disables Connect registration/heartbeat.
    pub api_base: String,
    /// Bearer token for the Connect API. Empty disables Connect I/O.
    pub token: String,
    /// Unique machine/node identifier.
    pub machine_id: String,
    /// Capabilities advertised to Connect.
    pub capabilities: Vec<String>,
    /// Node version string.
    pub version: String,
    /// Optional path to PEM-encoded client certificate (mTLS).
    pub client_cert_pem: Option<PathBuf>,
    /// Optional path to PEM-encoded client private key (mTLS).
    pub client_key_pem: Option<PathBuf>,
    /// Optional path to a custom CA certificate to trust.
    pub ca_cert_pem: Option<PathBuf>,
    /// WireGuard private key (base64) for the relay tunnel. Empty skips relay setup.
    pub wg_private_key: String,
    /// WireGuard public key (base64) advertised to the relay.
    pub wg_public_key: String,
    /// Per-request HTTP timeout.
    pub request_timeout: Duration,
    /// TCP/TLS connect timeout.
    pub connect_timeout: Duration,
    /// Interval between background heartbeats.
    pub heartbeat_interval: Duration,
}

impl Default for ConnectRelayConfig {
    fn default() -> Self {
        Self {
            api_base: String::new(),
            token: String::new(),
            machine_id: String::new(),
            capabilities: Vec::new(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            client_cert_pem: None,
            client_key_pem: None,
            ca_cert_pem: None,
            wg_private_key: String::new(),
            wg_public_key: String::new(),
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            heartbeat_interval: DEFAULT_HEARTBEAT_INTERVAL,
        }
    }
}

impl ConnectRelayConfig {
    /// Returns `true` only when both `api_base` and `token` are non-empty.
    pub fn is_enabled(&self) -> bool {
        !self.api_base.trim().is_empty() && !self.token.trim().is_empty()
    }
}

// ── Wire types ───────────────────────────────────────────────────────────────

/// Relay parameters returned by the Connect `/agents/register` endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayParams {
    /// WireGuard IP assigned to this node on the mesh overlay.
    pub assigned_ip: String,
    /// Relay server endpoint, e.g. `relay.ozma.dev:51820`.
    pub relay_endpoint: String,
    /// Relay server WireGuard public key (base64).
    pub relay_public_key: String,
    /// Allowed IP ranges to route through the tunnel, e.g. `10.100.0.0/16`.
    pub allowed_ips: String,
}

#[derive(Debug, Serialize)]
struct RegisterRequest<'a> {
    machine_id: &'a str,
    pubkey: &'a str,
    capabilities: &'a [String],
    version: &'a str,
    hostname: String,
    platform: &'static str,
    arch: &'static str,
}

#[derive(Debug, Deserialize)]
struct RegisterResponse {
    ok: bool,
    relay: Option<RelayParams>,
}

#[derive(Debug, Serialize)]
struct HeartbeatRequest<'a> {
    machine_id: &'a str,
    status: &'a str,
    relay_ip: &'a str,
}

#[derive(Debug, Serialize)]
struct MetricsPushRequest<'a> {
    machine_id: &'a str,
    metrics: &'a Value,
}

async fn bounded_response_bytes(
    response: reqwest::Response,
    endpoint: &str,
) -> Result<Vec<u8>, ConnectRelayError> {
    if response
        .content_length()
        .is_some_and(|length| length > MAX_CONNECT_RESPONSE_BYTES as u64)
    {
        return Err(ConnectRelayError::InvalidResponse {
            endpoint: endpoint.to_owned(),
            reason: format!("response exceeds the {MAX_CONNECT_RESPONSE_BYTES}-byte limit"),
        });
    }

    let mut bytes = Vec::with_capacity(
        response
            .content_length()
            .and_then(|length| usize::try_from(length).ok())
            .unwrap_or(0)
            .min(MAX_CONNECT_RESPONSE_BYTES),
    );
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| ConnectRelayError::InvalidResponse {
            endpoint: endpoint.to_owned(),
            reason: format!("could not read response body: {error}"),
        })?;
        if bytes.len().saturating_add(chunk.len()) > MAX_CONNECT_RESPONSE_BYTES {
            return Err(ConnectRelayError::InvalidResponse {
                endpoint: endpoint.to_owned(),
                reason: format!("response exceeds the {MAX_CONNECT_RESPONSE_BYTES}-byte limit"),
            });
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// Read an error body without allowing a remote endpoint to force an
/// unbounded allocation. Error responses are retained for diagnostics, so
/// mark the returned text when the body had to be clipped.
async fn bounded_error_body(response: reqwest::Response) -> String {
    let mut bytes = Vec::with_capacity(MAX_CONNECT_RESPONSE_BYTES.min(4096));
    let mut truncated = response
        .content_length()
        .is_some_and(|length| length > MAX_CONNECT_RESPONSE_BYTES as u64);
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else {
            truncated = true;
            break;
        };
        let remaining = MAX_CONNECT_RESPONSE_BYTES.saturating_sub(bytes.len());
        if chunk.len() > remaining {
            bytes.extend_from_slice(&chunk[..remaining]);
            truncated = true;
            break;
        }
        bytes.extend_from_slice(&chunk);
    }
    let text = String::from_utf8_lossy(&bytes);
    if truncated {
        format!("{text} [response body truncated at {MAX_CONNECT_RESPONSE_BYTES} bytes]")
    } else {
        text.into_owned()
    }
}

// ── Relay config rendering & setup ───────────────────────────────────────────

/// Render a `wg-quick` INI configuration for the given [`RelayParams`].
pub fn render_wg_quick_config(params: &RelayParams, private_key_b64: &str) -> String {
    format!(
        "[Interface]\nPrivateKey = {}\nAddress = {}\n\n[Peer]\nPublicKey = {}\nEndpoint = {}\nAllowedIPs = {}\nPersistentKeepalive = 25\n",
        private_key_b64,
        params.assigned_ip,
        params.relay_public_key,
        params.relay_endpoint,
        params.allowed_ips,
    )
}

/// Write a `wg-quick` config file and bring up the `ozma-relay` interface.
pub async fn setup_relay(
    params: &RelayParams,
    private_key_b64: &str,
    config_path: Option<&Path>,
) -> Result<String, ConnectRelayError> {
    if private_key_b64.trim().is_empty() {
        return Err(ConnectRelayError::RelaySetup(
            "wireguard private key is empty".to_owned(),
        ));
    }

    let path = config_path.unwrap_or_else(|| Path::new(DEFAULT_WG_CONFIG_PATH));
    let config = render_wg_quick_config(params, private_key_b64);

    tokio::fs::write(path, config)
        .await
        .map_err(|e| ConnectRelayError::RelaySetup(format!("write {path:?}: {e}")))?;

    let _ = run_wg_command(&["down", "ozma-relay"]).await;

    let (status, _stdout, stderr) = run_wg_command(&["up", "ozma-relay"])
        .await
        .map_err(|e| ConnectRelayError::RelaySetup(format!("wg-quick up: {e}")))?;

    if !status.success() {
        let stderr = String::from_utf8_lossy(&stderr);
        return Err(ConnectRelayError::RelaySetup(format!(
            "wg-quick up failed: {stderr}"
        )));
    }

    info!(assigned_ip = %params.assigned_ip, "Relay tunnel up");
    Ok(params.assigned_ip.clone())
}

/// Tear down the `ozma-relay` tunnel interface and remove its config file.
pub async fn teardown_relay(config_path: Option<&Path>) {
    let path = config_path.unwrap_or_else(|| Path::new(DEFAULT_WG_CONFIG_PATH));
    match run_wg_command(&["down", "ozma-relay"]).await {
        Ok((status, _stdout, stderr)) if !status.success() => {
            warn!(
                "wg-quick down ozma-relay: {}",
                String::from_utf8_lossy(&stderr)
            );
        }
        Err(e) => warn!("Failed to run wg-quick: {e}"),
        _ => {}
    }
    let _ = tokio::fs::remove_file(path).await;
}

// ── Client ───────────────────────────────────────────────────────────────────

/// Opt-in Connect registration, heartbeat, metrics, and mesh relay client.
pub struct ConnectRelayClient {
    cfg: Arc<ConnectRelayConfig>,
    http: Client,
    relay_ip: Arc<Mutex<String>>,
    running: Arc<AtomicBool>,
}

impl ConnectRelayClient {
    /// Construct a new [`ConnectRelayClient`] from `cfg`.
    ///
    /// Does not perform any network I/O until methods like
    /// [`ConnectRelayClient::register_once`] or [`ConnectRelayClient::send_heartbeat`]
    /// are called.
    pub fn new(cfg: ConnectRelayConfig) -> Result<Self, ConnectRelayError> {
        let http = build_http_client(&cfg)?;
        Ok(Self {
            cfg: Arc::new(cfg),
            http,
            relay_ip: Arc::new(Mutex::new(String::new())),
            running: Arc::new(AtomicBool::new(false)),
        })
    }

    /// Access the client's configuration.
    pub fn config(&self) -> &ConnectRelayConfig {
        &self.cfg
    }

    /// Return the currently recorded relay overlay IP (empty if none).
    pub fn relay_ip(&self) -> String {
        self.relay_ip
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// Update the recorded relay overlay IP sent on subsequent heartbeats.
    pub fn set_relay_ip(&self, ip: impl Into<String>) {
        if let Ok(mut guard) = self.relay_ip.lock() {
            *guard = ip.into();
        }
    }

    /// Perform a single `POST /agents/register` call against the Connect API.
    pub async fn register_once(&self) -> Result<Option<RelayParams>, ConnectRelayError> {
        if !self.cfg.is_enabled() {
            return Err(ConnectRelayError::NotConfigured);
        }

        let endpoint = "/agents/register";
        let url = format!("{}{}", self.cfg.api_base.trim_end_matches('/'), endpoint);
        let hostname = hostname::get()
            .map(|h| h.to_string_lossy().into_owned())
            .unwrap_or_else(|_| "unknown".into());

        let body = RegisterRequest {
            machine_id: &self.cfg.machine_id,
            pubkey: &self.cfg.wg_public_key,
            capabilities: &self.cfg.capabilities,
            version: &self.cfg.version,
            hostname,
            platform: std::env::consts::OS,
            arch: std::env::consts::ARCH,
        };

        let resp = self
            .http
            .post(&url)
            .bearer_auth(&self.cfg.token)
            .json(&body)
            .send()
            .await
            .map_err(|source| ConnectRelayError::Unreachable {
                url: url.clone(),
                source,
            })?;

        let status = resp.status();
        if !status.is_success() {
            let text = bounded_error_body(resp).await;
            return Err(ConnectRelayError::HttpStatus {
                endpoint: endpoint.to_owned(),
                status: status.as_u16(),
                body: text,
            });
        }

        let body = bounded_response_bytes(resp, endpoint).await?;
        let reg: RegisterResponse =
            serde_json::from_slice(&body).map_err(|e| ConnectRelayError::InvalidResponse {
                endpoint: endpoint.to_owned(),
                reason: e.to_string(),
            })?;

        if !reg.ok {
            return Err(ConnectRelayError::InvalidResponse {
                endpoint: endpoint.to_owned(),
                reason: "register response ok=false".to_owned(),
            });
        }

        info!(machine_id = %self.cfg.machine_id, "Registered with Connect");
        Ok(reg.relay)
    }

    /// Send a single `POST /agents/heartbeat` call (`status` is typically
    /// `"online"` or `"offline"`).
    pub async fn send_heartbeat(&self, status: &str) -> Result<(), ConnectRelayError> {
        if !self.cfg.is_enabled() {
            return Err(ConnectRelayError::NotConfigured);
        }

        let endpoint = "/agents/heartbeat";
        let url = format!("{}{}", self.cfg.api_base.trim_end_matches('/'), endpoint);
        let relay_ip = self.relay_ip();

        let resp = self
            .http
            .post(&url)
            .bearer_auth(&self.cfg.token)
            .json(&HeartbeatRequest {
                machine_id: &self.cfg.machine_id,
                status,
                relay_ip: &relay_ip,
            })
            .send()
            .await
            .map_err(|source| ConnectRelayError::Unreachable {
                url: url.clone(),
                source,
            })?;

        let http_status = resp.status();
        if !http_status.is_success() {
            let text = bounded_error_body(resp).await;
            return Err(ConnectRelayError::HttpStatus {
                endpoint: endpoint.to_owned(),
                status: http_status.as_u16(),
                body: text,
            });
        }

        debug!(machine_id = %self.cfg.machine_id, status, "Connect heartbeat OK");
        Ok(())
    }

    /// Push a metrics snapshot via `POST /agents/metrics`.
    pub async fn push_metrics(&self, metrics: &Value) -> Result<(), ConnectRelayError> {
        if !self.cfg.is_enabled() {
            return Err(ConnectRelayError::NotConfigured);
        }

        let endpoint = "/agents/metrics";
        let url = format!("{}{}", self.cfg.api_base.trim_end_matches('/'), endpoint);

        let resp = self
            .http
            .post(&url)
            .bearer_auth(&self.cfg.token)
            .json(&MetricsPushRequest {
                machine_id: &self.cfg.machine_id,
                metrics,
            })
            .send()
            .await
            .map_err(|source| ConnectRelayError::Unreachable {
                url: url.clone(),
                source,
            })?;

        let http_status = resp.status();
        if !http_status.is_success() {
            let text = bounded_error_body(resp).await;
            return Err(ConnectRelayError::HttpStatus {
                endpoint: endpoint.to_owned(),
                status: http_status.as_u16(),
                body: text,
            });
        }

        Ok(())
    }

    /// Fetch the mesh peer list from `{controller_url}/api/v1/mesh/peers`.
    pub async fn fetch_mesh_peers(
        &self,
        controller_url: &str,
    ) -> Result<Vec<Value>, ConnectRelayError> {
        if !self.cfg.is_enabled() {
            return Err(ConnectRelayError::NotConfigured);
        }

        let configured_origin = reqwest::Url::parse(&self.cfg.api_base).map_err(|error| {
            ConnectRelayError::InvalidResponse {
                endpoint: "/api/v1/mesh/peers".to_owned(),
                reason: format!("configured Connect URL is invalid: {error}"),
            }
        })?;
        let requested_origin = reqwest::Url::parse(controller_url).map_err(|error| {
            ConnectRelayError::InvalidResponse {
                endpoint: "/api/v1/mesh/peers".to_owned(),
                reason: format!("controller URL is invalid: {error}"),
            }
        })?;
        let same_origin = configured_origin.scheme() == requested_origin.scheme()
            && configured_origin.host() == requested_origin.host()
            && configured_origin.port_or_known_default()
                == requested_origin.port_or_known_default();
        if !same_origin {
            return Err(ConnectRelayError::InvalidResponse {
                endpoint: "/api/v1/mesh/peers".to_owned(),
                reason: "controller URL origin does not match configured Connect origin".to_owned(),
            });
        }

        let endpoint = "/api/v1/mesh/peers";
        let url = format!("{}{}", controller_url.trim_end_matches('/'), endpoint);

        let mut req = self.http.get(&url);
        if !self.cfg.token.trim().is_empty() {
            req = req.bearer_auth(&self.cfg.token);
        }

        let resp = req
            .send()
            .await
            .map_err(|source| ConnectRelayError::Unreachable {
                url: url.clone(),
                source,
            })?;

        let http_status = resp.status();
        if !http_status.is_success() {
            let text = bounded_error_body(resp).await;
            return Err(ConnectRelayError::HttpStatus {
                endpoint: endpoint.to_owned(),
                status: http_status.as_u16(),
                body: text,
            });
        }

        if resp
            .content_length()
            .is_some_and(|length| length > MAX_MESH_RESPONSE_BYTES as u64)
        {
            return Err(ConnectRelayError::InvalidResponse {
                endpoint: endpoint.to_owned(),
                reason: format!("response exceeds {MAX_MESH_RESPONSE_BYTES}-byte limit"),
            });
        }

        let mut body = Vec::with_capacity(mesh_response_capacity_hint(resp.content_length()));
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| ConnectRelayError::InvalidResponse {
                endpoint: endpoint.to_owned(),
                reason: e.to_string(),
            })?;
            if body.len().saturating_add(chunk.len()) > MAX_MESH_RESPONSE_BYTES {
                return Err(ConnectRelayError::InvalidResponse {
                    endpoint: endpoint.to_owned(),
                    reason: format!("response exceeds {MAX_MESH_RESPONSE_BYTES}-byte limit"),
                });
            }
            body.extend_from_slice(&chunk);
        }

        let body: Value =
            serde_json::from_slice(&body).map_err(|e| ConnectRelayError::InvalidResponse {
                endpoint: endpoint.to_owned(),
                reason: e.to_string(),
            })?;

        let peers = body.get("peers").and_then(Value::as_array).ok_or_else(|| {
            ConnectRelayError::InvalidResponse {
                endpoint: endpoint.to_owned(),
                reason: "response must contain a `peers` array".to_owned(),
            }
        })?;

        if peers.len() > MAX_MESH_PEERS {
            return Err(ConnectRelayError::InvalidResponse {
                endpoint: endpoint.to_owned(),
                reason: format!(
                    "`peers` contains {} entries; maximum is {MAX_MESH_PEERS}",
                    peers.len()
                ),
            });
        }

        let mut seen_ids = std::collections::HashSet::with_capacity(peers.len());
        for (index, peer) in peers.iter().enumerate() {
            let node =
                parse_mesh_peer(peer).map_err(|reason| ConnectRelayError::InvalidResponse {
                    endpoint: endpoint.to_owned(),
                    reason: format!("peer {index}: {reason}"),
                })?;
            if !seen_ids.insert(node.id.clone()) {
                return Err(ConnectRelayError::InvalidResponse {
                    endpoint: endpoint.to_owned(),
                    reason: format!("peer {index}: duplicate id {:?}", node.id),
                });
            }
        }

        Ok(peers.clone())
    }

    /// Spawn the background heartbeat loop if configured.
    ///
    /// Returns `Ok(None)` when [`ConnectRelayConfig::is_enabled`] is `false` so
    /// unconfigured nodes never start background network tasks.
    pub fn spawn_heartbeat_loop(&self) -> Option<JoinHandle<()>> {
        if !self.cfg.is_enabled() {
            info!("No Connect token/api_base configured — skipping Connect heartbeat loop");
            return None;
        }

        self.running.store(true, Ordering::SeqCst);
        let cfg = Arc::clone(&self.cfg);
        let http = self.http.clone();
        let relay_ip = Arc::clone(&self.relay_ip);
        let running = Arc::clone(&self.running);

        Some(tokio::spawn(async move {
            heartbeat_loop(cfg, http, relay_ip, running).await;
        }))
    }

    /// Signal the background heartbeat loop to stop and send a best-effort
    /// `"offline"` heartbeat.
    pub async fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
        if self.cfg.is_enabled() {
            let _ = self.send_heartbeat("offline").await;
        }
    }
}

async fn heartbeat_loop(
    cfg: Arc<ConnectRelayConfig>,
    http: Client,
    relay_ip: Arc<Mutex<String>>,
    running: Arc<AtomicBool>,
) {
    let url = format!("{}/agents/heartbeat", cfg.api_base.trim_end_matches('/'));
    while running.load(Ordering::SeqCst) {
        sleep(cfg.heartbeat_interval).await;
        if !running.load(Ordering::SeqCst) {
            break;
        }

        let ip = relay_ip.lock().map(|g| g.clone()).unwrap_or_default();
        let result = http
            .post(&url)
            .bearer_auth(&cfg.token)
            .json(&HeartbeatRequest {
                machine_id: &cfg.machine_id,
                status: "online",
                relay_ip: &ip,
            })
            .send()
            .await;

        match result {
            Ok(r) if r.status().is_success() => {
                debug!(machine_id = %cfg.machine_id, "Connect heartbeat OK");
            }
            Ok(r) => warn!("Connect heartbeat non-2xx: {}", r.status()),
            Err(e) => warn!("Connect heartbeat error: {e}"),
        }
    }
}

fn build_http_client(cfg: &ConnectRelayConfig) -> Result<Client, ConnectRelayError> {
    let mut builder = Client::builder()
        .use_rustls_tls()
        .timeout(cfg.request_timeout)
        .connect_timeout(cfg.connect_timeout);

    if let (Some(cert_path), Some(key_path)) = (&cfg.client_cert_pem, &cfg.client_key_pem) {
        if cert_path.exists() && key_path.exists() {
            let mut pem = read_connect_pem(cert_path).map_err(|e| {
                ConnectRelayError::ClientBuild(format!("read client cert {cert_path:?}: {e}"))
            })?;
            let key_pem = read_connect_pem(key_path).map_err(|e| {
                ConnectRelayError::ClientBuild(format!("read client key {key_path:?}: {e}"))
            })?;
            pem.extend_from_slice(&key_pem);
            let identity = Identity::from_pem(&pem)
                .map_err(|e| ConnectRelayError::ClientBuild(format!("parse mTLS identity: {e}")))?;
            builder = builder.identity(identity);
        } else {
            warn!(
                cert = ?cert_path,
                "mTLS cert not found — connecting without client certificate"
            );
        }
    }

    if let Some(ca_path) = &cfg.ca_cert_pem {
        let ca_pem = read_connect_pem(ca_path).map_err(|e| {
            ConnectRelayError::ClientBuild(format!("read CA cert {ca_path:?}: {e}"))
        })?;
        let ca_cert = Certificate::from_pem(&ca_pem)
            .map_err(|e| ConnectRelayError::ClientBuild(format!("parse CA cert: {e}")))?;
        builder = builder.add_root_certificate(ca_cert);
    }

    builder
        .build()
        .map_err(|e| ConnectRelayError::ClientBuild(e.to_string()))
}

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn mesh_response_capacity_hint_is_bounded_without_u64_truncation() {
        assert_eq!(mesh_response_capacity_hint(None), 0);
        assert_eq!(mesh_response_capacity_hint(Some(1024)), 1024);
        assert_eq!(
            mesh_response_capacity_hint(Some(MAX_MESH_RESPONSE_BYTES as u64 + 1)),
            MAX_MESH_RESPONSE_BYTES
        );
        assert_eq!(
            mesh_response_capacity_hint(Some(u64::MAX)),
            MAX_MESH_RESPONSE_BYTES
        );
    }

    #[test]
    fn connect_pem_reader_rejects_oversized_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("oversized.pem");
        std::fs::write(&path, vec![b'x'; MAX_CONNECT_CERT_BYTES as usize + 1]).unwrap();
        let error = read_connect_pem(&path).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    }

    #[tokio::test]
    async fn wg_command_output_rejects_oversized_output() {
        let mut input = std::io::Cursor::new(vec![b'x'; MAX_WG_COMMAND_STDOUT + 1]);
        let error = read_bounded(&mut input, MAX_WG_COMMAND_STDOUT)
            .await
            .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    }

    /// Minimal HTTP/1.1 mock Connect server over `tokio::net::TcpListener`.
    async fn spawn_mock_connect_server(
        responses: Vec<(&'static str, &'static str)>,
    ) -> (String, tokio::sync::mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::mpsc::channel(16);

        tokio::spawn(async move {
            for (status_line, body) in responses {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 8192];
                let n = socket.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                let _ = tx.send(req).await;

                let reply = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(reply.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });

        (format!("http://{addr}"), rx)
    }

    #[tokio::test]
    async fn disabled_config_returns_not_configured_without_network_io() {
        let client = ConnectRelayClient::new(ConnectRelayConfig::default()).unwrap();
        assert!(!client.config().is_enabled());
        assert!(client.spawn_heartbeat_loop().is_none());

        let err = client.register_once().await.unwrap_err();
        assert!(matches!(err, ConnectRelayError::NotConfigured));
        assert_eq!(err.code(), "connect.not-configured");

        let hb_err = client.send_heartbeat("online").await.unwrap_err();
        assert!(matches!(hb_err, ConnectRelayError::NotConfigured));
    }

    #[tokio::test]
    async fn register_and_heartbeat_against_mock_connect_server() {
        let register_body = r#"{"ok":true,"relay":{"assigned_ip":"10.100.0.42","relay_endpoint":"relay.ozma.dev:51820","relay_public_key":"pubKeyBase64==","allowed_ips":"10.100.0.0/16"}}"#;
        let heartbeat_body = r#"{"ok":true}"#;

        let (base_url, mut requests) =
            spawn_mock_connect_server(vec![("200 OK", register_body), ("200 OK", heartbeat_body)])
                .await;

        let cfg = ConnectRelayConfig {
            api_base: base_url,
            token: "test-connect-token".to_owned(),
            machine_id: "node-test-01".to_owned(),
            capabilities: vec!["hid".to_owned(), "display".to_owned()],
            wg_public_key: "nodeWgPubKey==".to_owned(),
            ..Default::default()
        };
        let client = ConnectRelayClient::new(cfg).unwrap();

        let relay = client
            .register_once()
            .await
            .expect("register should succeed")
            .expect("relay params should be present");
        assert_eq!(relay.assigned_ip, "10.100.0.42");
        assert_eq!(relay.relay_endpoint, "relay.ozma.dev:51820");
        assert_eq!(relay.allowed_ips, "10.100.0.0/16");

        let reg_req = requests.recv().await.unwrap();
        assert!(reg_req.starts_with("POST /agents/register HTTP/1.1"));
        assert!(
            reg_req.contains("authorization: Bearer test-connect-token")
                || reg_req.contains("Authorization: Bearer test-connect-token")
        );
        assert!(reg_req.contains("\"machine_id\":\"node-test-01\""));
        assert!(reg_req.contains("\"pubkey\":\"nodeWgPubKey==\""));

        client.set_relay_ip(&relay.assigned_ip);
        client
            .send_heartbeat("online")
            .await
            .expect("heartbeat should succeed");

        let hb_req = requests.recv().await.unwrap();
        assert!(hb_req.starts_with("POST /agents/heartbeat HTTP/1.1"));
        assert!(hb_req.contains("\"status\":\"online\""));
        assert!(hb_req.contains("\"relay_ip\":\"10.100.0.42\""));
    }

    #[tokio::test]
    async fn unreachable_connect_server_returns_typed_error() {
        // Bind and immediately drop a TcpListener so the port is guaranteed unused.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let unused_addr = listener.local_addr().unwrap();
        drop(listener);

        let cfg = ConnectRelayConfig {
            api_base: format!("http://{unused_addr}"),
            token: "test-connect-token".to_owned(),
            machine_id: "node-test-02".to_owned(),
            connect_timeout: Duration::from_secs(2),
            request_timeout: Duration::from_secs(2),
            ..Default::default()
        };
        let client = ConnectRelayClient::new(cfg).unwrap();

        let reg_err = client.register_once().await.unwrap_err();
        assert!(
            reg_err.is_unreachable(),
            "expected unreachable, got {reg_err:?}"
        );
        assert_eq!(reg_err.code(), "connect.unreachable");

        let hb_err = client.send_heartbeat("online").await.unwrap_err();
        assert!(
            hb_err.is_unreachable(),
            "expected unreachable, got {hb_err:?}"
        );
        assert_eq!(hb_err.code(), "connect.unreachable");
    }

    #[tokio::test]
    async fn register_rejects_oversized_response_body() {
        let body = Box::leak(
            format!(
                "{{\"ok\":true,\"relay\":null,\"padding\":\"{}\"}}",
                "x".repeat(MAX_CONNECT_RESPONSE_BYTES)
            )
            .into_boxed_str(),
        );
        let (base_url, _requests) = spawn_mock_connect_server(vec![("200 OK", body)]).await;
        let cfg = ConnectRelayConfig {
            api_base: base_url,
            token: "test-connect-token".to_owned(),
            machine_id: "node-test-large-response".to_owned(),
            ..Default::default()
        };
        let client = ConnectRelayClient::new(cfg).unwrap();

        let error = client.register_once().await.unwrap_err();
        assert!(matches!(error, ConnectRelayError::InvalidResponse { .. }));
        assert!(error.to_string().contains("limit"));
    }

    #[tokio::test]
    async fn register_error_body_is_bounded_and_marked_truncated() {
        let body = Box::leak(
            format!("error:{}", "x".repeat(MAX_CONNECT_RESPONSE_BYTES + 1024)).into_boxed_str(),
        );
        let (base_url, _requests) =
            spawn_mock_connect_server(vec![("500 Internal Server Error", body)]).await;
        let cfg = ConnectRelayConfig {
            api_base: base_url,
            token: "test-connect-token".to_owned(),
            machine_id: "node-test-large-error".to_owned(),
            ..Default::default()
        };
        let client = ConnectRelayClient::new(cfg).unwrap();

        let error = client.register_once().await.unwrap_err();
        let rendered = error.to_string();
        assert!(rendered.contains("response body truncated"));
        assert!(rendered.len() < MAX_CONNECT_RESPONSE_BYTES + 256);
    }

    #[tokio::test]
    async fn non_2xx_and_ok_false_return_typed_errors() {
        let (base_url, _requests) = spawn_mock_connect_server(vec![
            ("503 Service Unavailable", r#"{"error":"maintenance"}"#),
            ("200 OK", r#"{"ok":false}"#),
        ])
        .await;

        let cfg = ConnectRelayConfig {
            api_base: base_url,
            token: "test-connect-token".to_owned(),
            machine_id: "node-test-03".to_owned(),
            ..Default::default()
        };
        let client = ConnectRelayClient::new(cfg).unwrap();

        let err1 = client.register_once().await.unwrap_err();
        assert!(matches!(
            err1,
            ConnectRelayError::HttpStatus { status: 503, .. }
        ));
        assert_eq!(err1.code(), "connect.http-status");

        let err2 = client.register_once().await.unwrap_err();
        assert!(matches!(err2, ConnectRelayError::InvalidResponse { .. }));
        assert_eq!(err2.code(), "connect.invalid-response");
    }

    #[tokio::test]
    async fn mesh_peer_response_requires_bounded_array() {
        let oversized = format!("{{\"peers\":[{}null]}}", "null,".repeat(MAX_MESH_PEERS - 1));
        let oversized: &'static str = Box::leak(oversized.into_boxed_str());
        let byte_oversized: &'static str = Box::leak(
            format!(
                "{{\"padding\":\"{}\"}}",
                "x".repeat(MAX_MESH_RESPONSE_BYTES)
            )
            .into_boxed_str(),
        );
        let (base_url, _requests) = spawn_mock_connect_server(vec![
            (
                "200 OK",
                r#"{"peers":[{"id":"node-a","mesh_ip":"10.200.1.2","wg_port":51820,"wg_pubkey":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="}]}"#,
            ),
            ("200 OK", r#"{"ok":true}"#),
            ("200 OK", oversized),
            ("200 OK", byte_oversized),
        ])
        .await;
        let client = ConnectRelayClient::new(ConnectRelayConfig {
            api_base: base_url.clone(),
            token: "mesh-token".to_owned(),
            ..Default::default()
        })
        .unwrap();

        assert_eq!(client.fetch_mesh_peers(&base_url).await.unwrap().len(), 1);
        let missing = client.fetch_mesh_peers(&base_url).await.unwrap_err();
        assert!(matches!(missing, ConnectRelayError::InvalidResponse { .. }));
        let oversized = client.fetch_mesh_peers(&base_url).await.unwrap_err();
        assert!(matches!(
            oversized,
            ConnectRelayError::InvalidResponse { .. }
        ));
        let byte_oversized = client.fetch_mesh_peers(&base_url).await.unwrap_err();
        assert!(matches!(
            byte_oversized,
            ConnectRelayError::InvalidResponse { .. }
        ));
    }

    #[tokio::test]
    async fn mesh_peer_response_requires_valid_unique_identities() {
        let (base_url, _requests) = spawn_mock_connect_server(vec![
            (
                "200 OK",
                r#"{"peers":[{"id":"node-a","mesh_ip":"10.200.1.2","wg_port":0,"wg_pubkey":"bad"}]}"#,
            ),
            (
                "200 OK",
                r#"{"peers":[{"id":"node-a","mesh_ip":"10.200.1.2","wg_port":51820,"wg_pubkey":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="},{"id":"node-a","mesh_ip":"10.200.1.3","wg_port":51821,"wg_pubkey":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="}]}"#,
            ),
        ])
        .await;
        let client = ConnectRelayClient::new(ConnectRelayConfig {
            api_base: base_url.clone(),
            token: "mesh-token".to_owned(),
            ..Default::default()
        })
        .unwrap();

        let malformed = client.fetch_mesh_peers(&base_url).await.unwrap_err();
        assert!(matches!(
            malformed,
            ConnectRelayError::InvalidResponse { .. }
        ));
        let duplicate = client.fetch_mesh_peers(&base_url).await.unwrap_err();
        assert!(matches!(
            duplicate,
            ConnectRelayError::InvalidResponse { .. }
        ));
    }

    #[tokio::test]
    async fn mesh_peer_fetch_does_not_leak_token_to_another_origin_or_run_disabled() {
        let disabled = ConnectRelayClient::new(ConnectRelayConfig::default()).unwrap();
        assert!(matches!(
            disabled
                .fetch_mesh_peers("https://connect.example.test")
                .await,
            Err(ConnectRelayError::NotConfigured)
        ));

        let client = ConnectRelayClient::new(ConnectRelayConfig {
            api_base: "https://connect.example.test/api/v1".to_owned(),
            token: "mesh-token".to_owned(),
            ..Default::default()
        })
        .unwrap();
        let error = client
            .fetch_mesh_peers("https://attacker.example.test/api/v1")
            .await
            .unwrap_err();
        assert!(matches!(error, ConnectRelayError::InvalidResponse { .. }));
    }

    #[test]
    fn mesh_peer_identity_validation_rejects_incomplete_and_duplicate_records() {
        let key = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
        let valid = serde_json::json!({
            "id": "node-a",
            "mesh_ip": "10.200.1.2",
            "wg_port": 51820,
            "wg_pubkey": key,
            "tunnel": "idle"
        });
        let node = parse_mesh_peer(&valid).expect("valid identity fields");
        assert_eq!(node.id, "node-a");
        assert_eq!(node.mesh_ip, "10.200.1.2");
        assert_eq!(node.wg_port, 51820);

        for invalid in [
            serde_json::json!({"id":"node-a","mesh_ip":"10.200.1.2","wg_port":0,"wg_pubkey":key}),
            serde_json::json!({"id":"node-a","mesh_ip":"224.0.0.1","wg_port":51820,"wg_pubkey":key}),
            serde_json::json!({"id":"node-a","mesh_ip":"10.200.1.2","wg_port":51820,"wg_pubkey":"bad"}),
        ] {
            assert!(
                parse_mesh_peer(&invalid).is_err(),
                "accepted invalid peer {invalid}"
            );
        }
    }

    #[test]
    fn wg_quick_config_renders_expected_sections() {
        let params = RelayParams {
            assigned_ip: "10.100.0.7/32".to_owned(),
            relay_endpoint: "relay.ozma.dev:51820".to_owned(),
            relay_public_key: "relayPub==".to_owned(),
            allowed_ips: "10.100.0.0/16".to_owned(),
        };
        let rendered = render_wg_quick_config(&params, "privKey==");
        assert!(rendered.contains("PrivateKey = privKey=="));
        assert!(rendered.contains("Address = 10.100.0.7/32"));
        assert!(rendered.contains("PublicKey = relayPub=="));
        assert!(rendered.contains("Endpoint = relay.ozma.dev:51820"));
        assert!(rendered.contains("AllowedIPs = 10.100.0.0/16"));
        assert!(rendered.contains("PersistentKeepalive = 25"));
    }
}
