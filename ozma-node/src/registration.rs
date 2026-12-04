//! Controller registration and heartbeat.
//!
//! Mirrors the `_direct_register` method and heartbeat loop in `node/node.py`.

use std::collections::HashMap;
use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use thiserror::Error;
use tracing::{debug, error, info, warn};

use ozma_mesh::{MeshQuicConfig, MeshRelayConfig};
use ozma_transport::CandidateConfig;
use ozma_turn::{TurnCredentials, TurnServer};

/// Environment variable set by `ozma-multiseat` for a supervised seat node.
///
/// The planner (`ozma-multiseat/src/planner.rs`) passes it to every child so the
/// node can register an explicit identity instead of relying only on the
/// `<machine>-seat-<n>` node-name convention.
pub const SEAT_ID_ENV: &str = "OZMA_SEAT_ID";
const MAX_REGISTRATION_ERROR_BYTES: usize = 16 * 1024;

/// Controller-issued, short-lived TURN credentials.
///
/// This is the `turn_credentials` object returned by
/// `POST /api/v1/nodes/register` (and `GET /api/v1/turn/credentials`). The
/// credential is a derived HMAC, not the controller's TURN secret, but it is
/// still redacted from `Debug` and must never be written to mDNS TXT, logs or
/// session events.
#[derive(Clone, Deserialize, PartialEq, Eq)]
pub struct TurnCredentialSet {
    /// TURN server URLs to try, in order.
    #[serde(default)]
    pub servers: Vec<String>,
    /// `<expiry_epoch>:<node_or_session_id>`.
    pub username: String,
    /// base64(HMAC-SHA1(secret, username)).
    pub credential: String,
    /// Absolute expiry as Unix epoch seconds.
    pub expires_at: i64,
}

impl fmt::Debug for TurnCredentialSet {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TurnCredentialSet")
            .field("servers", &self.servers)
            .field("username", &self.username)
            .field("credential", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// Typed reasons a controller credential set cannot be used.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum TurnCredentialError {
    /// A required field was empty.
    #[error("controller TURN credentials are missing {0}")]
    Missing(&'static str),
    /// The credential is past its embedded expiry.
    #[error("controller TURN credentials expired at {0}")]
    Expired(i64),
    /// The username expiry and `expires_at` disagree, or the username is
    /// malformed.
    #[error("controller TURN credential expiry is invalid: {0}")]
    InvalidExpiry(String),
    /// A server URL is not a valid TURN URL.
    #[error("controller TURN server URL is invalid: {0}")]
    InvalidServer(String),
}

impl TurnCredentialSet {
    /// Unix seconds for `now`; a clock before the epoch counts as zero.
    fn now_seconds(now: SystemTime) -> i64 {
        now.duration_since(UNIX_EPOCH)
            .map(|elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX))
            .unwrap_or(0)
    }

    /// True when the credential is at or past its expiry.
    pub fn is_expired_at(&self, now: SystemTime) -> bool {
        Self::now_seconds(now) >= self.expires_at
    }

    /// Validate shape, expiry and every server URL.
    ///
    /// Expired credentials are rejected so a stale controller response can
    /// never suppress a working environment-configured relay.
    pub fn validate_at(&self, now: SystemTime) -> Result<(), TurnCredentialError> {
        if self.servers.is_empty() {
            return Err(TurnCredentialError::Missing("servers"));
        }
        if self.username.trim().is_empty() {
            return Err(TurnCredentialError::Missing("username"));
        }
        if self.credential.trim().is_empty() {
            return Err(TurnCredentialError::Missing("credential"));
        }
        let (expiry, subject) = self
            .username
            .split_once(':')
            .ok_or_else(|| TurnCredentialError::InvalidExpiry("missing ':'".to_owned()))?;
        let expiry: i64 = expiry.parse().map_err(|_| {
            TurnCredentialError::InvalidExpiry("username prefix is not an epoch".to_owned())
        })?;
        if subject.trim().is_empty() {
            return Err(TurnCredentialError::Missing("username subject"));
        }
        if expiry != self.expires_at {
            return Err(TurnCredentialError::InvalidExpiry(format!(
                "username expiry {expiry} does not match expires_at {}",
                self.expires_at
            )));
        }
        if expiry <= Self::now_seconds(now) {
            return Err(TurnCredentialError::Expired(expiry));
        }
        self.turn_servers()?;
        Ok(())
    }

    /// Parse every advertised server URL.
    pub fn turn_servers(&self) -> Result<Vec<TurnServer>, TurnCredentialError> {
        self.servers
            .iter()
            .map(|server| {
                TurnServer::parse(server)
                    .map_err(|error| TurnCredentialError::InvalidServer(error.to_string()))
            })
            .collect()
    }

    /// Mesh relay configuration for the first advertised server.
    pub fn mesh_relay_config(
        &self,
        now: SystemTime,
    ) -> Result<MeshRelayConfig, TurnCredentialError> {
        self.validate_at(now)?;
        MeshRelayConfig::from_parts(
            self.servers.first().map(String::as_str).unwrap_or_default(),
            self.username.clone(),
            self.credential.clone(),
        )
        .map_err(|error| TurnCredentialError::InvalidServer(error.to_string()))
    }

    /// Controller credentials take precedence over the environment relay.
    ///
    /// The existing relay is left untouched when the controller set is
    /// expired or malformed; callers keep the development fallback.
    pub fn apply_to_mesh_config(
        &self,
        config: &mut MeshQuicConfig,
        now: SystemTime,
    ) -> Result<(), TurnCredentialError> {
        config.relay = Some(self.mesh_relay_config(now)?);
        Ok(())
    }

    /// Apply controller credentials to session candidate gathering.
    ///
    /// Overwrites `OZMA_TURN_SERVERS`/`OZMA_TURN_USERNAME`/`OZMA_TURN_PASSWORD`
    /// only after the controller set validates; expired credentials leave the
    /// development configuration in place.
    pub fn apply_to_candidate_config(
        &self,
        config: &mut CandidateConfig,
        now: SystemTime,
    ) -> Result<(), TurnCredentialError> {
        self.validate_at(now)?;
        config.turn_servers = self.turn_servers()?;
        config.turn_credentials = Some(TurnCredentials::new(
            self.username.clone(),
            self.credential.clone(),
        ));
        Ok(())
    }
}

/// Controller-issued mesh CA certificate set.
///
/// Returned by `POST /api/v1/nodes/register` (and
/// `POST /api/v1/mesh/ca/enroll`) when the controller has a mesh CA and the
/// node supplied a matching CSR. PEM strings are public certificates; the
/// private key never leaves the node. `expires_at` is the controller's RFC 3339
/// leaf expiry hint and is revalidated against the certificate before use.
#[derive(Clone, Deserialize, PartialEq, Eq)]
pub struct MeshCaCredentialSet {
    pub mesh_ca_certificate: String,
    pub mesh_ca_chain: String,
    pub mesh_ca_expires_at: String,
    #[serde(default)]
    pub mesh_ca_fingerprint: Option<String>,
    #[serde(default)]
    pub previous_ca_not_after: Option<String>,
}

impl fmt::Debug for MeshCaCredentialSet {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MeshCaCredentialSet")
            .field("certificate_len", &self.mesh_ca_certificate.len())
            .field("chain_len", &self.mesh_ca_chain.len())
            .field("expires_at", &self.mesh_ca_expires_at)
            .field("fingerprint", &self.mesh_ca_fingerprint)
            .finish()
    }
}

impl MeshCaCredentialSet {
    /// True when the PEM fields are non-empty and look like certificates.
    pub fn has_certificate_pem(&self) -> bool {
        self.mesh_ca_certificate
            .contains("-----BEGIN CERTIFICATE-----")
            && self.mesh_ca_chain.contains("-----BEGIN CERTIFICATE-----")
    }
}

/// Controller endpoints this node really serves.
///
/// `NotConfigured` is a typed absence, not an empty endpoint string: the fields
/// are omitted from mDNS and direct registration, and `/api/v1/connection`
/// reports the omission via [`RegistrationExtras::unsupported_controller_fields`].
///
/// The endpoint is either:
///
/// * the node's own opt-in RFB listener (`--vnc-server`), whose real bound
///   host/port is reported only while listening; or
/// * an external QEMU VNC endpoint selected with `--vnc-host`/`--vnc-port` when
///   no internal listener is running.
///
/// When both are configured the internal listener wins, so the controller
/// connects to the node rather than to a guest-local endpoint that may not be
/// reachable from the controller.
///
/// Registration describes only the endpoint. An internal listener started with
/// `--vnc-password-file` requires RFB security type 2, but the password value
/// is never placed in mDNS TXT data, direct registration, or
/// `/api/v1/connection`. The advertised transport is still plain TCP; VNC
/// authentication is not encryption.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum VncRegistration {
    /// No VNC endpoint is configured or served by this node.
    #[default]
    NotConfigured,
    /// A complete, configured external VNC endpoint.
    Configured { host: String, port: u16 },
}

impl VncRegistration {
    /// The configured endpoint, if any.
    pub fn endpoint(&self) -> Option<(&str, u16)> {
        match self {
            Self::NotConfigured => None,
            Self::Configured { host, port } => Some((host, *port)),
        }
    }

    /// Whether a complete endpoint is configured.
    pub fn is_configured(&self) -> bool {
        matches!(self, Self::Configured { .. })
    }
}

/// Controller-compatibility fields the node can honestly advertise.
///
/// Only fields backed by real configuration are present. Everything else is
/// omitted (mDNS/direct registration) instead of being sent as `""`, which the
/// controller would otherwise treat as a configured-but-empty endpoint.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistrationExtras {
    /// Explicit seat identity, when `OZMA_SEAT_ID` is set and non-empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seat_id: Option<String>,
    /// Guest IP for VM nodes. Mirrors Python's mDNS `vm_ip` key; the direct
    /// registration copy is also emitted as `vm_guest_ip` for old consumers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vm_ip: Option<String>,
    /// Optional camera stream metadata supplied by the operator.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub camera_streams: Option<String>,
    /// Optional Frigate API host and port for camera nodes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frigate_host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frigate_port: Option<u16>,
    /// Optional Sunshine streaming port.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sunshine_port: Option<u16>,
    /// Configured serial console endpoint and line rate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub serial_port: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub serial_baud: Option<u32>,
    /// Port of a running VBAN PCM receiver that accepts audio from the
    /// controller (only when bound to a non-loopback address).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_vban_port: Option<u16>,
    /// UDP port receiving controller microphone VBAN frames.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mic_vban_port: Option<u16>,
    /// External VNC endpoint, or a typed not-configured state.
    pub vnc: VncRegistration,
    /// Controller registration fields this node does not implement. The values
    /// are field names, never secret or fabricated endpoint data.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unsupported_controller_fields: Vec<String>,
}

impl RegistrationExtras {
    /// Resolve the optional compatibility fields from configuration.
    ///
    /// - `seat_id` is trimmed; empty means "not applicable" and is omitted.
    /// - VNC requires both a non-empty host and a non-zero port. A half
    ///   configured pair is never advertised (the config validator normally
    ///   rejects it before this runs).
    /// - `vm_ip` is trimmed; empty means no guest IP is known.
    pub fn resolve(
        seat_id: Option<&str>,
        vnc_host: Option<&str>,
        vnc_port: Option<u16>,
        vm_ip: Option<&str>,
    ) -> Self {
        Self::resolve_with_served_vnc(seat_id, None, vnc_host, vnc_port, vm_ip)
    }

    /// Resolve compatibility fields with an optional endpoint served by this
    /// node's own RFB listener.
    ///
    /// The served endpoint wins over an external QEMU VNC host/port when both
    /// exist: the internal listener is reachable wherever the node is, while
    /// `--vnc-host` may point at a guest-local address. `served` is supplied
    /// only after the listener has actually bound, so a configured-but-failed
    /// VNC server keeps the typed `not-configured` state (or falls back to the
    /// external endpoint).
    pub fn resolve_with_served_vnc(
        seat_id: Option<&str>,
        served: Option<(&str, u16)>,
        vnc_host: Option<&str>,
        vnc_port: Option<u16>,
        vm_ip: Option<&str>,
    ) -> Self {
        let seat_id = non_empty(seat_id).map(str::to_owned);
        let vm_ip = non_empty(vm_ip).map(str::to_owned);
        let served = served.and_then(|(host, port)| {
            some_endpoint(host, port).map(|(host, port)| VncRegistration::Configured {
                host: host.to_owned(),
                port,
            })
        });
        let vnc = served.unwrap_or_else(|| {
            match some_endpoint(vnc_host.unwrap_or(""), vnc_port.unwrap_or(0)) {
                Some((host, port)) => VncRegistration::Configured {
                    host: host.to_owned(),
                    port,
                },
                None => VncRegistration::NotConfigured,
            }
        });

        let mut unsupported_controller_fields = vec![
            "audio_vban_port".to_owned(),
            "mic_vban_port".to_owned(),
            "camera_streams".to_owned(),
            "frigate_host".to_owned(),
            "frigate_port".to_owned(),
            "sunshine_port".to_owned(),
            "serial_port".to_owned(),
            "serial_baud".to_owned(),
        ];
        if !vnc.is_configured() {
            unsupported_controller_fields.insert(0, "vnc_port".to_owned());
            unsupported_controller_fields.insert(0, "vnc_host".to_owned());
        }

        Self {
            seat_id,
            vm_ip,
            camera_streams: None,
            frigate_host: None,
            frigate_port: None,
            sunshine_port: None,
            serial_port: None,
            serial_baud: None,
            audio_vban_port: None,
            mic_vban_port: None,
            vnc,
            unsupported_controller_fields,
        }
    }

    /// Resolve registration fields including explicitly configured camera and
    /// game-stream metadata. Values are advertised only when non-empty/non-zero.
    #[allow(clippy::too_many_arguments)]
    pub fn resolve_with_metadata(
        seat_id: Option<&str>,
        served: Option<(&str, u16)>,
        vnc_host: Option<&str>,
        vnc_port: Option<u16>,
        vm_ip: Option<&str>,
        camera_streams: Option<&str>,
        frigate_host: Option<&str>,
        frigate_port: Option<u16>,
        sunshine_port: Option<u16>,
    ) -> Self {
        let mut result = Self::resolve_with_served_vnc(seat_id, served, vnc_host, vnc_port, vm_ip);
        result.camera_streams = camera_streams
            .filter(|value| !value.trim().is_empty())
            .filter(|value| value.len() <= 240)
            .filter(|value| {
                serde_json::from_str::<Value>(value)
                    .ok()
                    .is_some_and(|parsed| parsed.is_array())
            })
            .map(str::to_owned);
        result.frigate_host = non_empty(frigate_host).map(str::to_owned);
        result.frigate_port = frigate_port.filter(|port| *port != 0);
        result.sunshine_port = sunshine_port.filter(|port| *port != 0);
        if result.camera_streams.is_some() {
            result
                .unsupported_controller_fields
                .retain(|f| f != "camera_streams");
        }
        if result.frigate_host.is_some() {
            result
                .unsupported_controller_fields
                .retain(|f| f != "frigate_host");
        }
        if result.frigate_port.is_some() {
            result
                .unsupported_controller_fields
                .retain(|f| f != "frigate_port");
        }
        if result.sunshine_port.is_some() {
            result
                .unsupported_controller_fields
                .retain(|f| f != "sunshine_port");
        }
        result
    }

    /// Add the explicitly configured serial console metadata.
    ///
    /// The device path and baud rate are advertised only together, matching
    /// the legacy node's `serial_port`/`serial_baud` registration fields.
    /// An unconfigured or blank path remains omitted rather than implying a
    /// serial provider exists.
    pub fn with_serial(mut self, serial_port: Option<&str>, serial_baud: Option<u32>) -> Self {
        let path = non_empty(serial_port)
            .filter(|value| value.len() <= 255)
            .filter(|value| !value.chars().any(char::is_control))
            .map(str::to_owned);
        let (path, baud) = match (path, serial_baud.filter(|value| *value != 0)) {
            (Some(path), Some(baud)) => (Some(path), Some(baud)),
            _ => (None, None),
        };
        self.serial_port = path;
        self.serial_baud = baud;
        if self.serial_port.is_some() && self.serial_baud.is_some() {
            self.unsupported_controller_fields
                .retain(|field| field != "serial_port" && field != "serial_baud");
        }
        self
    }

    /// Advertise the VBAN receive port only after its listener has bound and
    /// only when it is reachable beyond this host.
    pub fn with_audio_vban_port(mut self, port: Option<u16>) -> Self {
        self.audio_vban_port = port.filter(|port| *port != 0);
        if self.audio_vban_port.is_some() {
            self.unsupported_controller_fields
                .retain(|field| field != "audio_vban_port");
        }
        self
    }

    /// Advertise the microphone input listener only after it is running.
    pub fn with_mic_vban_port(mut self, port: Option<u16>) -> Self {
        self.mic_vban_port = port.filter(|port| *port != 0);
        if self.mic_vban_port.is_some() {
            self.unsupported_controller_fields
                .retain(|field| field != "mic_vban_port");
        }
        self
    }

    /// Insert the resolved fields into the shared mDNS/direct-registration map.
    ///
    /// `vm_ip` and `vm_guest_ip` are both emitted: `controller/discovery.py`
    /// reads the former from mDNS TXT, while `DirectRegisterRequest` reads the
    /// latter from the JSON body. Older consumers keep working.
    pub fn apply_to_txt(&self, txt: &mut HashMap<String, String>) {
        if let Some(seat_id) = &self.seat_id {
            txt.insert("seat_id".to_owned(), seat_id.clone());
        }
        if let VncRegistration::Configured { host, port } = &self.vnc {
            txt.insert("vnc_host".to_owned(), host.clone());
            txt.insert("vnc_port".to_owned(), port.to_string());
        }
        if let Some(vm_ip) = &self.vm_ip {
            txt.insert("vm_ip".to_owned(), vm_ip.clone());
            txt.insert("vm_guest_ip".to_owned(), vm_ip.clone());
        }
        if let Some(camera_streams) = &self.camera_streams {
            txt.insert("camera_streams".to_owned(), camera_streams.clone());
        }
        if let Some(frigate_host) = &self.frigate_host {
            txt.insert("frigate_host".to_owned(), frigate_host.clone());
        }
        if let Some(frigate_port) = self.frigate_port {
            txt.insert("frigate_port".to_owned(), frigate_port.to_string());
        }
        if let Some(port) = self.audio_vban_port {
            txt.insert("audio_vban_port".to_owned(), port.to_string());
        }
        if let Some(port) = self.mic_vban_port {
            txt.insert("mic_vban_port".to_owned(), port.to_string());
        }
        if let Some(sunshine_port) = self.sunshine_port {
            txt.insert("sunshine_port".to_owned(), sunshine_port.to_string());
        }
        if let Some(serial_port) = &self.serial_port {
            txt.insert("serial_port".to_owned(), serial_port.clone());
        }
        if let Some(serial_baud) = self.serial_baud {
            txt.insert("serial_baud".to_owned(), serial_baud.to_string());
        }
    }
}

/// Read the explicit seat identity from the environment.
///
/// The node never invents a seat id: without `OZMA_SEAT_ID` (or with an empty
/// value) the field is omitted and controller grouping falls back to the node
/// name convention.
pub fn seat_id_from_env() -> Option<String> {
    std::env::var(SEAT_ID_ENV).ok().and_then(|value| {
        let trimmed = value.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    })
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

fn some_endpoint(host: &str, port: u16) -> Option<(&str, u16)> {
    let host = host.trim();
    (!host.is_empty() && port != 0).then_some((host, port))
}

/// Whether a TXT/registration key looks like a credential.
///
/// Secrets must never reach mDNS TXT records, registration payloads, or logs.
/// This is a defensive guard: the node has no configuration that inserts a
/// token into the TXT map today, and a future one must not leak it by accident.
pub fn is_secret_field(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    [
        "token",
        "secret",
        "password",
        "passwd",
        "credential",
        "api_key",
        "apikey",
        "private_key",
    ]
    .iter()
    .any(|marker| key.contains(marker))
}

/// Convert a `mesh_transports` TXT value into the registration array form.
///
/// Accepts the compact `wg,quic` advertisement and an already-encoded JSON
/// list, so either TXT form produces `["wg","quic"]`.
fn transport_list_value(value: &str) -> Value {
    if let Ok(list) = serde_json::from_str::<Vec<String>>(value) {
        return json!(list);
    }
    json!(value
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .collect::<Vec<_>>())
}

/// Build the direct-registration JSON body.
///
/// The required fields (`id`, `host`, `port`) come from the node itself. Every
/// TXT record field is merged afterwards so mDNS and direct registration carry
/// the same strings. The TXT `host` copy is deliberately ignored: `host` is the
/// resolved address the controller should use, while the TXT value may be the
/// `--register-host` override.
///
/// This is a pure function so registration parity can be tested without a
/// controller.
pub fn registration_payload(
    node_id: &str,
    host: &str,
    hid_udp_port: u16,
    txt: &HashMap<String, String>,
) -> Value {
    registration_payload_with_csr(node_id, host, hid_udp_port, txt, None, None, None)
}

/// Registration body with an optional mesh CA CSR and one-time enrollment
/// token.
///
/// The CSR is a public PKCS#10 request; it is placed directly in the JSON body
/// (never in mDNS TXT) and the matching private key stays in the node state
/// directory. The one-time token authorises the controller to sign it; the
/// persistent node bearer token does not. Both are removed from TXT by
/// [`is_secret_field`](fn.is_secret_field.html).
pub fn registration_payload_with_csr(
    node_id: &str,
    host: &str,
    hid_udp_port: u16,
    txt: &HashMap<String, String>,
    mesh_ca_csr: Option<&str>,
    mesh_node_id: Option<&str>,
    mesh_enrollment_token: Option<&str>,
) -> Value {
    let mut payload = json!({
        "id":   node_id,
        "host": host,
        "port": hid_udp_port,
        "protocol": {
            "major": ozma_protocol::CURRENT_PROTOCOL_VERSION.major,
            "minor": ozma_protocol::CURRENT_PROTOCOL_VERSION.minor,
        },
    });

    if let Some(object) = payload.as_object_mut() {
        for (key, value) in txt {
            // `host` is the resolved LAN address; a TXT copy may be the
            // `--register-host` override. Credential-shaped keys are dropped
            // defensively so a future TXT change cannot leak a token.
            if key != "host" && !is_secret_field(key) {
                // `mesh_transports` is the one capability list carried as a
                // JSON array in the registration body; mDNS TXT keeps the
                // compact `wg,quic` form.
                if key == "mesh_transports" {
                    object.insert(key.clone(), transport_list_value(value));
                } else {
                    object.insert(key.clone(), json!(value));
                }
            }
        }
    }

    if let Some(csr) = mesh_ca_csr.map(str::trim).filter(|csr| !csr.is_empty()) {
        if let Some(object) = payload.as_object_mut() {
            object.insert("mesh_ca_csr".to_owned(), json!(csr));
            if let Some(mesh_node_id) = mesh_node_id.map(str::trim).filter(|id| !id.is_empty()) {
                object.insert("mesh_node_id".to_owned(), json!(mesh_node_id));
            }
            if let Some(token) = mesh_enrollment_token
                .map(str::trim)
                .filter(|token| !token.is_empty())
            {
                object.insert("mesh_enrollment_token".to_owned(), json!(token));
            }
        }
    }

    payload
}

/// Response body from `POST /api/v1/nodes/register`.
///
/// Older controllers return only `{"ok": true, "node": {...}}`; a missing
/// `turn_credentials` field is the normal "TURN not configured" case.
#[derive(Deserialize)]
struct RegistrationResponse {
    #[serde(default)]
    turn_credentials: Option<TurnCredentialSet>,
    #[serde(default)]
    mesh_ca_certificate: Option<String>,
    #[serde(default)]
    mesh_ca_chain: Option<String>,
    #[serde(default)]
    mesh_ca_expires_at: Option<String>,
    #[serde(default)]
    mesh_ca_fingerprint: Option<String>,
    #[serde(default)]
    previous_ca_not_after: Option<String>,
    #[serde(default)]
    node_enrollment_token: Option<String>,
}

/// Everything a successful registration can return.
#[derive(Clone, Debug, Default)]
pub struct RegistrationReceipt {
    pub turn_credentials: Option<TurnCredentialSet>,
    pub mesh_ca: Option<MeshCaCredentialSet>,
    /// Persistent node bearer token minted when controller auth is enabled.
    /// Authenticates feed/TURN requests; never authorises issuance.
    pub node_enrollment_token: Option<String>,
}

/// POST `/api/v1/nodes/register` to the controller.
///
/// The JSON payload mirrors the `DirectRegisterRequest` Pydantic model in
/// `controller/api.py`. Unknown extra fields are ignored by the controller.
/// Returns the controller-issued TURN credential set when one was provided.
pub async fn register(
    base_url: &str,
    node_id: &str,
    host: &str,
    hid_udp_port: u16,
    txt: &HashMap<String, String>,
) -> Result<Option<TurnCredentialSet>, Box<dyn std::error::Error + Send + Sync>> {
    Ok(register_full(
        base_url,
        node_id,
        host,
        hid_udp_port,
        txt,
        None,
        None,
        None,
        None,
    )
    .await?
    .turn_credentials)
}

/// Register and return every controller-issued artifact (TURN and mesh CA).
///
/// `api_token` is sent in the body so the controller can persist/refresh the
/// per-node token. Registration itself stays auth-exempt; the controller may
/// return a one-time `node_enrollment_token` for subsequent mesh requests.
// The registration contract is a flat set of optional fields; a struct would
// only move the same arguments to the call site.
#[allow(clippy::too_many_arguments)]
pub async fn register_full(
    base_url: &str,
    node_id: &str,
    host: &str,
    hid_udp_port: u16,
    txt: &HashMap<String, String>,
    mesh_ca_csr: Option<&str>,
    mesh_node_id: Option<&str>,
    api_token: Option<&str>,
    mesh_enrollment_token: Option<&str>,
) -> Result<RegistrationReceipt, Box<dyn std::error::Error + Send + Sync>> {
    let url = format!("{}/api/v1/nodes/register", base_url.trim_end_matches('/'));

    let mut payload = registration_payload_with_csr(
        node_id,
        host,
        hid_udp_port,
        txt,
        mesh_ca_csr,
        mesh_node_id,
        mesh_enrollment_token,
    );
    if let Some(token) = api_token.map(str::trim).filter(|token| !token.is_empty()) {
        if let Some(object) = payload.as_object_mut() {
            object.insert("api_token".to_owned(), json!(token));
        }
    }

    let client = Client::builder().timeout(Duration::from_secs(5)).build()?;

    let resp = client.post(&url).json(&payload).send().await?;

    if resp.status().is_success() {
        let response: RegistrationResponse = resp.json().await?;
        let turn_credentials = response.turn_credentials;
        let mesh_ca = match (
            response.mesh_ca_certificate,
            response.mesh_ca_chain,
            response.mesh_ca_expires_at,
        ) {
            (Some(mesh_ca_certificate), Some(mesh_ca_chain), Some(mesh_ca_expires_at)) => {
                Some(MeshCaCredentialSet {
                    mesh_ca_certificate,
                    mesh_ca_chain,
                    mesh_ca_expires_at,
                    mesh_ca_fingerprint: response.mesh_ca_fingerprint,
                    previous_ca_not_after: response.previous_ca_not_after,
                })
            }
            _ => None,
        };
        info!(node_id, url = %url, "Registration accepted by controller");
        Ok(RegistrationReceipt {
            turn_credentials,
            mesh_ca,
            node_enrollment_token: response.node_enrollment_token,
        })
    } else {
        let status = resp.status();
        let body = bounded_error_body(resp).await;
        Err(format!("Controller returned {status}: {body}").into())
    }
}

/// Fetch controller-issued TURN credentials before mesh QUIC starts.
///
/// `POST /api/v1/nodes/register` also returns the same object, but the mesh
/// listener binds before direct registration. A node with auth-enabled
/// controllers falls back to the environment relay when this request is
/// rejected; registration still receives credentials for sessions.
pub async fn fetch_turn_credentials(
    base_url: &str,
    node_id: &str,
    token: Option<&str>,
) -> Option<TurnCredentialSet> {
    let url = format!("{}/api/v1/turn/credentials", base_url.trim_end_matches('/'));
    let client = Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .ok()?;
    let mut request = client.get(&url).query(&[("node_id", node_id)]);
    if let Some(token) = token.map(str::trim).filter(|token| !token.is_empty()) {
        request = request.bearer_auth(token);
    }
    let response = match request.send().await {
        Ok(response) => response,
        Err(error) => {
            debug!(node_id, error = %error, "TURN credential pre-fetch failed");
            return None;
        }
    };
    if !response.status().is_success() {
        if matches!(
            response.status(),
            reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN
        ) {
            warn!(
                node_id,
                code = "mesh_enrollment_token_rejected",
                status = %response.status(),
                "TURN credential pre-fetch was rejected; falling back to OZMA_MESH_RELAY. \
                 Provision the node token via registration or the controller \
                 enrollment-token endpoint"
            );
        } else {
            debug!(
                node_id,
                status = %response.status(),
                "Controller did not issue TURN credentials"
            );
        }
        return None;
    }
    match response.json::<TurnCredentialSet>().await {
        Ok(credentials) => Some(credentials),
        Err(error) => {
            warn!(node_id, error = %error, "Controller TURN credential response was malformed");
            None
        }
    }
}

async fn bounded_error_body(response: reqwest::Response) -> String {
    let mut bytes = Vec::with_capacity(MAX_REGISTRATION_ERROR_BYTES.min(4096));
    let mut truncated = response
        .content_length()
        .is_some_and(|length| length > MAX_REGISTRATION_ERROR_BYTES as u64);
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else {
            truncated = true;
            break;
        };
        let remaining = MAX_REGISTRATION_ERROR_BYTES.saturating_sub(bytes.len());
        if chunk.len() > remaining {
            bytes.extend_from_slice(&chunk[..remaining]);
            truncated = true;
            break;
        }
        bytes.extend_from_slice(&chunk);
    }
    render_bounded_error(&bytes, truncated)
}

fn render_bounded_error(bytes: &[u8], truncated: bool) -> String {
    let text = String::from_utf8_lossy(bytes);
    if truncated {
        format!("{text} [response body truncated at {MAX_REGISTRATION_ERROR_BYTES} bytes]")
    } else {
        text.into_owned()
    }
}

/// Heartbeat loop — POSTs to `/api/v1/nodes/heartbeat` every `interval_secs`.
///
/// Mirrors the implicit keep-alive behaviour in `node.py` (the controller
/// expires nodes that stop sending heartbeats).  Runs indefinitely; cancel by
/// aborting the spawned task.
pub async fn heartbeat_loop(base_url: &str, node_id: &str, interval_secs: u64) {
    let url = format!("{}/api/v1/nodes/heartbeat", base_url.trim_end_matches('/'));

    let client = match Client::builder().timeout(Duration::from_secs(5)).build() {
        Ok(c) => c,
        Err(e) => {
            error!("Failed to build HTTP client for heartbeat: {e}");
            return;
        }
    };

    let payload = json!({ "node_id": node_id });
    let mut ticker = tokio::time::interval(Duration::from_secs(interval_secs));
    // Consume the first (immediate) tick so we don't fire right after startup.
    ticker.tick().await;

    loop {
        ticker.tick().await;
        match client.post(&url).json(&payload).send().await {
            Ok(resp) if resp.status().is_success() => {
                info!(node_id, "Heartbeat OK");
            }
            Ok(resp) => {
                warn!(node_id, status = %resp.status(), "Heartbeat rejected by controller");
            }
            Err(e) => {
                warn!(node_id, error = %e, "Heartbeat request failed");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_error_limit_marker_is_bounded() {
        let body = vec![b'x'; MAX_REGISTRATION_ERROR_BYTES];
        let rendered = render_bounded_error(&body, true);
        assert!(rendered.contains("response body truncated"));
        assert!(rendered.len() < MAX_REGISTRATION_ERROR_BYTES + 128);
    }

    #[test]
    fn registration_payload_carries_controller_fields_as_strings() {
        let mut txt = HashMap::new();
        txt.insert("proto".into(), "1".into());
        txt.insert("role".into(), "compute".into());
        txt.insert("hw".into(), "rpi4".into());
        txt.insert("fw".into(), "0.1.0".into());
        txt.insert("cap".into(), "hid,video,audio".into());
        txt.insert("api_port".into(), "7382".into());
        txt.insert("quic_port".into(), "7384".into());
        txt.insert("machine_class".into(), "server".into());
        txt.insert("capture_device".into(), "/dev/video0".into());
        txt.insert("display_outputs".into(), "[]".into());
        txt.insert("pci_devices".into(), "[\"0000:01:00.0\"]".into());
        txt.insert("vm_guest_ip".into(), "10.0.0.42".into());
        txt.insert("audio_type".into(), "pipewire".into());
        txt.insert("audio_sink".into(), "ozma-node".into());
        txt.insert("stream_port".into(), "7382".into());
        txt.insert("stream_path".into(), "/stream/stream.m3u8".into());
        // The TXT copy must not overwrite the resolved host.
        txt.insert("host".into(), "txt-host-should-lose".into());

        let payload = registration_payload("node-a._ozma._udp.local.", "192.0.2.10", 7331, &txt);

        assert_eq!(payload["id"], "node-a._ozma._udp.local.");
        assert_eq!(payload["host"], "192.0.2.10");
        assert_eq!(payload["port"], 7331);
        for field in [
            "proto",
            "role",
            "hw",
            "fw",
            "cap",
            "api_port",
            "quic_port",
            "machine_class",
            "capture_device",
            "display_outputs",
            "pci_devices",
            "vm_guest_ip",
            "audio_type",
            "audio_sink",
            "stream_port",
            "stream_path",
        ] {
            assert!(
                payload[field].is_string(),
                "controller field {field} must be a string, got {}",
                payload[field]
            );
        }
        assert_eq!(payload["api_port"], "7382");
        assert_eq!(payload["quic_port"], "7384");
        assert_eq!(payload["machine_class"], "server");
        assert_eq!(payload["audio_type"], "pipewire");
        assert_eq!(payload["audio_sink"], "ozma-node");
        assert_eq!(payload["display_outputs"], "[]");
        assert_eq!(payload["pci_devices"], "[\"0000:01:00.0\"]");
        assert_eq!(payload["vm_guest_ip"], "10.0.0.42");
    }

    #[test]
    fn registration_payload_encodes_mesh_transports_as_an_array() {
        let mut txt = HashMap::new();
        txt.insert("proto".into(), "1".into());
        txt.insert("mesh_transports".into(), "wg,quic".into());
        txt.insert("mesh_quic_port".into(), "51821".into());
        txt.insert("mesh_quic_fingerprint".into(), "ab".repeat(32));

        let payload = registration_payload("node-a._ozma._udp.local.", "192.0.2.10", 7331, &txt);

        assert_eq!(payload["mesh_transports"], json!(["wg", "quic"]));
        assert!(payload["mesh_transports"].is_array());
        // The controller parses these string fields into NodeInfo.
        assert_eq!(payload["mesh_quic_port"], "51821");
        assert_eq!(payload["mesh_quic_fingerprint"], "ab".repeat(32));
    }

    fn desktop_txt() -> HashMap<String, String> {
        HashMap::from([
            ("proto".to_owned(), "1".to_owned()),
            ("role".to_owned(), "compute".to_owned()),
            ("hw".to_owned(), "desktop-linux".to_owned()),
            ("fw".to_owned(), "1.0.0".to_owned()),
            ("cap".to_owned(), "softnode,screen".to_owned()),
            ("api_port".to_owned(), "7382".to_owned()),
            ("stream_port".to_owned(), "7382".to_owned()),
            ("stream_path".to_owned(), "/stream/stream.m3u8".to_owned()),
        ])
    }

    #[test]
    fn registration_payload_carries_the_protocol_pair_as_an_object() {
        let mut txt = HashMap::new();
        txt.insert("proto".into(), "1".into());
        txt.insert("proto_major".into(), "1".into());
        txt.insert("proto_minor".into(), "0".into());

        let payload = registration_payload("node-a._ozma._udp.local.", "192.0.2.10", 7331, &txt);

        assert_eq!(payload["protocol"]["major"], 1);
        assert_eq!(payload["protocol"]["minor"], 0);
        // The deprecated integer and the TXT pair are kept for old controllers.
        assert_eq!(payload["proto"], "1");
        assert_eq!(payload["proto_major"], "1");
        assert_eq!(payload["proto_minor"], "0");
    }

    #[test]
    fn desktop_payload_is_exact_and_omits_unavailable_endpoints() {
        let extras = RegistrationExtras::resolve(None, None, None, None);
        let mut txt = desktop_txt();
        extras.apply_to_txt(&mut txt);

        // No seat, VNC, or VM guest identity is invented for a desktop node.
        assert!(!txt.contains_key("seat_id"));
        assert!(!txt.contains_key("vnc_host"));
        assert!(!txt.contains_key("vnc_port"));
        assert!(!txt.contains_key("vm_ip"));
        assert!(!txt.contains_key("vm_guest_ip"));

        let payload = registration_payload("desk-1._ozma._udp.local.", "192.0.2.10", 7331, &txt);
        assert_eq!(
            payload,
            json!({
                "id": "desk-1._ozma._udp.local.",
                "host": "192.0.2.10",
                "port": 7331,
                "protocol": {"major": 1, "minor": 0},
                "proto": "1",
                "role": "compute",
                "hw": "desktop-linux",
                "fw": "1.0.0",
                "cap": "softnode,screen",
                "api_port": "7382",
                "stream_port": "7382",
                "stream_path": "/stream/stream.m3u8",
            })
        );
    }

    #[test]
    fn vm_payload_carries_vm_ip_alias_and_configured_vnc_endpoint() {
        let extras =
            RegistrationExtras::resolve(None, Some("127.0.0.1"), Some(5901), Some("10.0.0.42"));
        let mut txt = HashMap::from([
            ("proto".to_owned(), "1".to_owned()),
            ("role".to_owned(), "compute".to_owned()),
            ("hw".to_owned(), "soft".to_owned()),
            ("fw".to_owned(), "0.1.0".to_owned()),
            ("cap".to_owned(), "qmp,power".to_owned()),
            ("api_port".to_owned(), "7382".to_owned()),
        ]);
        extras.apply_to_txt(&mut txt);

        assert_eq!(txt["vm_ip"], "10.0.0.42");
        assert_eq!(txt["vm_guest_ip"], "10.0.0.42");
        assert_eq!(txt["vnc_host"], "127.0.0.1");
        assert_eq!(txt["vnc_port"], "5901");

        let payload = registration_payload("vm1._ozma._udp.local.", "192.0.2.20", 7331, &txt);
        assert_eq!(
            payload,
            json!({
                "id": "vm1._ozma._udp.local.",
                "host": "192.0.2.20",
                "port": 7331,
                "protocol": {"major": 1, "minor": 0},
                "proto": "1",
                "role": "compute",
                "hw": "soft",
                "fw": "0.1.0",
                "cap": "qmp,power",
                "api_port": "7382",
                "vnc_host": "127.0.0.1",
                "vnc_port": "5901",
                "vm_ip": "10.0.0.42",
                "vm_guest_ip": "10.0.0.42",
            })
        );
    }

    #[test]
    fn served_vnc_endpoint_precedes_the_external_qemu_endpoint() {
        let extras = RegistrationExtras::resolve_with_served_vnc(
            None,
            Some(("192.0.2.44", 49152)),
            Some("127.0.0.1"),
            Some(5901),
            None,
        );
        assert_eq!(
            extras.vnc,
            VncRegistration::Configured {
                host: "192.0.2.44".to_owned(),
                port: 49152,
            }
        );

        // Without a running listener the external endpoint is still honest.
        let external = RegistrationExtras::resolve_with_served_vnc(
            None,
            None,
            Some("127.0.0.1"),
            Some(5901),
            None,
        );
        assert_eq!(
            external.vnc,
            VncRegistration::Configured {
                host: "127.0.0.1".to_owned(),
                port: 5901,
            }
        );

        // A zero/incomplete served or external pair is never advertised.
        let none = RegistrationExtras::resolve_with_served_vnc(
            None,
            Some(("192.0.2.44", 0)),
            Some(""),
            Some(5901),
            None,
        );
        assert_eq!(none.vnc, VncRegistration::NotConfigured);
    }

    #[test]
    fn multiseat_payload_carries_the_explicit_seat_id() {
        let extras = RegistrationExtras::resolve(Some(" rig-1-seat-0 "), None, None, None);
        let mut txt = desktop_txt();
        extras.apply_to_txt(&mut txt);

        assert_eq!(txt["seat_id"], "rig-1-seat-0");

        let payload =
            registration_payload("rig-1-seat-0._ozma._udp.local.", "192.0.2.30", 7351, &txt);
        assert_eq!(payload["seat_id"], "rig-1-seat-0");
        assert!(payload.get("vnc_host").is_none());
        assert!(payload.get("vm_ip").is_none());
    }

    #[test]
    fn empty_or_partial_values_are_omitted_not_sent_as_empty_strings() {
        let extras =
            RegistrationExtras::resolve(Some("   "), Some("127.0.0.1"), Some(0), Some(" "));
        let mut txt = desktop_txt();
        let before = txt.clone();
        extras.apply_to_txt(&mut txt);

        assert_eq!(txt, before);
        assert_eq!(extras.seat_id, None);
        assert_eq!(extras.vm_ip, None);
        assert_eq!(extras.vnc, VncRegistration::NotConfigured);
        assert!(extras
            .unsupported_controller_fields
            .contains(&"vnc_host".to_owned()));
        assert!(extras
            .unsupported_controller_fields
            .contains(&"audio_vban_port".to_owned()));
    }

    #[test]
    fn registration_status_is_typed_for_controller_consumers() {
        let missing = RegistrationExtras::resolve(None, None, None, None);
        assert_eq!(
            serde_json::to_value(&missing).unwrap(),
            json!({
                "vnc": {"state": "not-configured"},
                "unsupported_controller_fields": [
                    "vnc_host",
                    "vnc_port",
                    "audio_vban_port",
                    "mic_vban_port",
                    "camera_streams",
                    "frigate_host",
                    "frigate_port",
                    "sunshine_port",
                    "serial_port",
                    "serial_baud",
                ],
            })
        );

        let configured = RegistrationExtras::resolve(
            Some("rig-1-seat-0"),
            Some("127.0.0.1"),
            Some(5901),
            Some("10.0.0.42"),
        );
        assert_eq!(
            serde_json::to_value(&configured).unwrap(),
            json!({
                "seat_id": "rig-1-seat-0",
                "vm_ip": "10.0.0.42",
                "vnc": {"state": "configured", "host": "127.0.0.1", "port": 5901},
                "unsupported_controller_fields": [
                    "audio_vban_port",
                    "mic_vban_port",
                    "camera_streams",
                    "frigate_host",
                    "frigate_port",
                    "sunshine_port",
                    "serial_port",
                    "serial_baud",
                ],
            })
        );
    }

    #[test]
    fn configured_serial_metadata_is_bounded_and_advertised_as_a_pair() {
        let extras = RegistrationExtras::resolve(None, None, None, None)
            .with_serial(Some(" /dev/ttyUSB0 "), Some(115_200));
        let mut txt = desktop_txt();
        extras.apply_to_txt(&mut txt);
        assert_eq!(extras.serial_port.as_deref(), Some("/dev/ttyUSB0"));
        assert_eq!(extras.serial_baud, Some(115_200));
        assert_eq!(txt["serial_port"], "/dev/ttyUSB0");
        assert_eq!(txt["serial_baud"], "115200");
        assert!(!extras
            .unsupported_controller_fields
            .contains(&"serial_port".to_owned()));
        assert!(!extras
            .unsupported_controller_fields
            .contains(&"serial_baud".to_owned()));

        let partial = RegistrationExtras::resolve(None, None, None, None)
            .with_serial(Some("/dev/ttyUSB0"), Some(0));
        assert_eq!(partial.serial_port, None);
        assert_eq!(partial.serial_baud, None);

        let oversized = "x".repeat(256);
        let invalid = RegistrationExtras::resolve(None, None, None, None)
            .with_serial(Some(&oversized), Some(115_200));
        assert_eq!(invalid.serial_port, None);
        assert_eq!(invalid.serial_baud, None);
        let control = RegistrationExtras::resolve(None, None, None, None)
            .with_serial(Some("/dev/tty\nUSB0"), Some(115_200));
        assert_eq!(control.serial_port, None);
    }

    #[test]
    fn vban_port_is_advertised_only_for_a_running_listener() {
        let missing =
            RegistrationExtras::resolve(None, None, None, None).with_audio_vban_port(None);
        assert!(missing
            .unsupported_controller_fields
            .contains(&"audio_vban_port".to_owned()));

        let configured =
            RegistrationExtras::resolve(None, None, None, None).with_audio_vban_port(Some(6980));
        assert_eq!(configured.audio_vban_port, Some(6980));
        assert!(!configured
            .unsupported_controller_fields
            .contains(&"audio_vban_port".to_owned()));
        let mut txt = desktop_txt();
        configured.apply_to_txt(&mut txt);
        assert_eq!(txt["audio_vban_port"], "6980");
        let payload = registration_payload("node._ozma._udp.local.", "192.0.2.1", 7331, &txt);
        assert_eq!(payload["audio_vban_port"], "6980");

        let mic =
            RegistrationExtras::resolve(None, None, None, None).with_mic_vban_port(Some(6982));
        assert_eq!(mic.mic_vban_port, Some(6982));
        assert_eq!(serde_json::to_value(&mic).unwrap()["mic_vban_port"], 6982);
        assert!(!mic
            .unsupported_controller_fields
            .contains(&"mic_vban_port".to_owned()));
        let mut txt = desktop_txt();
        mic.apply_to_txt(&mut txt);
        assert_eq!(txt["mic_vban_port"], "6982");
        assert!(!txt.contains_key("audio_vban_port"));
    }

    #[test]
    fn secrets_never_reach_mdns_txt_or_registration_payloads() {
        assert!(is_secret_field("api_token"));
        assert!(is_secret_field("turn_password"));
        assert!(is_secret_field("vnc_password"));
        assert!(is_secret_field("private_key"));
        assert!(!is_secret_field("machine_class"));
        assert!(!is_secret_field("stream_path"));

        let mut txt = desktop_txt();
        txt.insert("api_token".to_owned(), "s3cret".to_owned());
        txt.insert("turn_password".to_owned(), "hunter2".to_owned());
        let payload = registration_payload("desk-1._ozma._udp.local.", "192.0.2.10", 7331, &txt);

        let object = payload.as_object().expect("payload object");
        assert!(!object.contains_key("api_token"));
        assert!(!object.contains_key("turn_password"));
        assert!(!payload.to_string().contains("s3cret"));
        assert!(!payload.to_string().contains("hunter2"));
    }

    fn credential_set(expires_at: i64) -> TurnCredentialSet {
        TurnCredentialSet {
            servers: vec![
                "turn:relay.example:3478?transport=udp".to_owned(),
                "turns:relay.example:5349".to_owned(),
            ],
            username: format!("{expires_at}:node-a"),
            credential: "Y3JlZGVudGlhbC12YWx1ZQ==".to_owned(),
            expires_at,
        }
    }

    fn at(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(seconds)
    }

    #[test]
    fn turn_credentials_parse_from_the_registration_response() {
        let body = json!({
            "ok": true,
            "node": {"id": "node-a._ozma._udp.local."},
            "turn_credentials": {
                "servers": ["turn:relay.example:3478?transport=udp"],
                "username": "1700003600:node-a._ozma._udp.local.",
                "credential": "Y3JlZGVudGlhbC12YWx1ZQ==",
                "expires_at": 1_700_003_600i64,
            },
        });
        let parsed: RegistrationResponse = serde_json::from_value(body).unwrap();
        let credentials = parsed.turn_credentials.expect("credentials");
        assert_eq!(credentials.servers.len(), 1);
        assert_eq!(credentials.expires_at, 1_700_003_600);
        credentials.validate_at(at(1_700_000_000)).unwrap();
    }

    #[test]
    fn a_registration_response_without_turn_credentials_is_valid() {
        let parsed: RegistrationResponse =
            serde_json::from_value(json!({"ok": true, "node": {}})).unwrap();
        assert!(parsed.turn_credentials.is_none());
    }

    #[test]
    fn registration_carries_the_mesh_ca_csr_and_parses_the_issued_set() {
        let txt = desktop_txt();
        let csr = "-----BEGIN CERTIFICATE REQUEST-----\nMIIB\n-----END CERTIFICATE REQUEST-----";
        let payload = registration_payload_with_csr(
            "node-a._ozma._udp.local.",
            "192.0.2.10",
            7331,
            &txt,
            Some(csr),
            Some("node-a"),
            Some("one-time-token"),
        );
        assert_eq!(payload["mesh_ca_csr"], csr);
        assert_eq!(payload["mesh_node_id"], "node-a");
        assert_eq!(payload["mesh_enrollment_token"], "one-time-token");
        assert!(
            !registration_payload("node-a._ozma._udp.local.", "192.0.2.10", 7331, &txt,)
                .as_object()
                .unwrap()
                .contains_key("mesh_ca_csr")
        );

        let body = json!({
            "ok": true,
            "node": {"id": "node-a._ozma._udp.local."},
            "mesh_ca_certificate": "-----BEGIN CERTIFICATE-----\nleaf\n-----END CERTIFICATE-----",
            "mesh_ca_chain": "-----BEGIN CERTIFICATE-----\nca\n-----END CERTIFICATE-----",
            "mesh_ca_expires_at": "2027-03-03T00:00:00Z",
            "mesh_ca_fingerprint": "ab".repeat(32),
        });
        let parsed: RegistrationResponse = serde_json::from_value(body).unwrap();
        let issued = MeshCaCredentialSet {
            mesh_ca_certificate: parsed.mesh_ca_certificate.unwrap(),
            mesh_ca_chain: parsed.mesh_ca_chain.unwrap(),
            mesh_ca_expires_at: parsed.mesh_ca_expires_at.unwrap(),
            mesh_ca_fingerprint: parsed.mesh_ca_fingerprint,
            previous_ca_not_after: parsed.previous_ca_not_after,
        };
        assert!(issued.has_certificate_pem());
        assert_eq!(issued.mesh_ca_expires_at, "2027-03-03T00:00:00Z");
        assert!(!format!("{issued:?}").contains("PRIVATE KEY"));
    }

    #[test]
    fn registration_parses_the_one_time_enrollment_token() {
        let parsed: RegistrationResponse = serde_json::from_value(json!({
            "ok": true,
            "node": {"id": "node-a"},
            "node_enrollment_token": "one-time-token",
            "node_enrollment_token_required": true,
        }))
        .unwrap();
        assert_eq!(
            parsed.node_enrollment_token.as_deref(),
            Some("one-time-token")
        );
        let receipt = RegistrationReceipt {
            node_enrollment_token: parsed.node_enrollment_token,
            ..RegistrationReceipt::default()
        };
        assert_eq!(
            receipt.node_enrollment_token.as_deref(),
            Some("one-time-token")
        );
    }

    #[test]
    fn expired_and_mismatched_controller_credentials_are_typed_errors() {
        let expired = credential_set(100);
        assert!(expired.is_expired_at(at(100)));
        assert_eq!(
            expired.validate_at(at(100)).unwrap_err(),
            TurnCredentialError::Expired(100)
        );

        let mut mismatched = credential_set(1_700_003_600);
        mismatched.username = "1700009999:node-a".to_owned();
        assert!(matches!(
            mismatched.validate_at(at(1_700_000_000)).unwrap_err(),
            TurnCredentialError::InvalidExpiry(_)
        ));

        let mut incomplete = credential_set(1_700_003_600);
        incomplete.credential.clear();
        assert_eq!(
            incomplete.validate_at(at(1_700_000_000)).unwrap_err(),
            TurnCredentialError::Missing("credential")
        );
    }

    #[test]
    fn controller_credentials_take_precedence_over_environment_session_config() {
        let mut config = CandidateConfig::parse(
            Some("turn:dev.example:3478"),
            None,
            Some("dev-user"),
            Some("dev-password"),
        )
        .unwrap();
        assert_eq!(config.turn_servers[0].host, "dev.example");

        credential_set(1_700_003_600)
            .apply_to_candidate_config(&mut config, at(1_700_000_000))
            .unwrap();

        assert_eq!(config.turn_servers[0].host, "relay.example");
        assert_eq!(config.turn_servers.len(), 2);
        let credentials = config.turn_credentials.expect("credentials");
        assert_eq!(credentials.username, "1700003600:node-a");
        assert_eq!(credentials.password, "Y3JlZGVudGlhbC12YWx1ZQ==");
    }

    #[test]
    fn expired_controller_credentials_do_not_replace_the_environment_relay() {
        let directory = tempfile::tempdir().unwrap();
        let identity =
            ozma_mesh::MeshTlsIdentity::load_or_create(directory.path(), "node-a").unwrap();
        let dev_relay =
            MeshRelayConfig::from_parts("turn:dev.example:3478", "dev", "dev-password").unwrap();
        let mut config = MeshQuicConfig::new(
            identity,
            "127.0.0.1:0".parse().unwrap(),
            Default::default(),
            Some(dev_relay),
        );

        assert!(credential_set(100)
            .apply_to_mesh_config(&mut config, at(200))
            .is_err());
        assert_eq!(
            config
                .relay
                .as_ref()
                .expect("environment relay")
                .server_authority(),
            "dev.example:3478"
        );

        credential_set(1_700_003_600)
            .apply_to_mesh_config(&mut config, at(1_700_000_000))
            .unwrap();
        assert_eq!(
            config
                .relay
                .as_ref()
                .expect("controller relay")
                .server_authority(),
            "relay.example:3478"
        );
    }

    #[test]
    fn controller_credentials_are_redacted_from_debug() {
        let debug = format!("{:?}", credential_set(1_700_003_600));
        assert!(debug.contains("node-a"));
        assert!(debug.contains("<redacted>"));
        assert!(!debug.contains("Y3JlZGVudGlhbC12YWx1ZQ=="));
    }
}
