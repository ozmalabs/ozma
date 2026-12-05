// SPDX-License-Identifier: AGPL-3.0-only
//! Native client for Ozma Connect account sessions and remote-access devices.
//!
//! Connect access and refresh credentials are distinct from local controller
//! API tokens: they are held only in [`ConnectSession`] and are sent only to
//! this client's configured Connect service. This module does not persist
//! credentials, generate or store WireGuard keys, or apply the returned tunnel
//! configuration.

use std::fmt;
use std::time::Duration;

use base64::engine::general_purpose::{STANDARD as BASE64, URL_SAFE_NO_PAD};
use base64::Engine;
use ozma_protocol::ApiError;
use reqwest::{Client, Method, RequestBuilder, Response};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

use crate::error;
use crate::http::{self, DEFAULT_HTTP_TIMEOUT};

/// Create a fresh UUID v4 registration identity for one pending Connect device.
///
/// Call this before generating/storing the private key, persist the returned
/// string with that key, and reuse the same value when retrying enrollment.
/// Never create a new registration ID for a retry of an existing registration.
pub fn new_connect_registration_id() -> String {
    Uuid::new_v4().to_string()
}

/// User identity returned by Connect auth endpoints.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectUser {
    pub id: String,
    pub email: String,
    pub plan: String,
}

/// Connect access credential. Its contents are deliberately not serializable
/// and its `Debug` output is redacted.
struct ConnectAccessToken(String);

/// Rotating Connect refresh credential. Its contents are deliberately not
/// serializable and its `Debug` output is redacted.
struct ConnectRefreshToken(String);

/// An in-memory Connect session, separate from any local ControllerClient
/// token. The caller must keep refresh calls serialized and replace the token
/// pair returned by each successful refresh.
pub struct ConnectSession {
    pub user: ConnectUser,
    access_token: ConnectAccessToken,
    refresh_token: ConnectRefreshToken,
    pub expires_in: u64,
}

impl fmt::Debug for ConnectSession {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ConnectSession")
            .field("user", &self.user)
            .field("access_token", &"[REDACTED]")
            .field("refresh_token", &"[REDACTED]")
            .field("expires_in", &self.expires_in)
            .finish()
    }
}

impl ConnectSession {
    /// Clone the opaque credentials for an OS credential-store write.
    /// Callers should promptly zeroize the returned values after storing them.
    pub(crate) fn persistence_parts(&self) -> (ConnectUser, String, String, u64) {
        (
            self.user.clone(),
            self.access_token.0.clone(),
            self.refresh_token.0.clone(),
            self.expires_in,
        )
    }

    /// Reconstitute a session after a credential-store read.
    pub(crate) fn from_persistence_parts(
        user: ConnectUser,
        mut access_token: String,
        mut refresh_token: String,
        expires_in: u64,
    ) -> Option<Self> {
        if user.id.trim().is_empty() || access_token.is_empty() || refresh_token.is_empty() {
            access_token.zeroize();
            refresh_token.zeroize();
            return None;
        }
        Some(Self {
            user,
            access_token: ConnectAccessToken(access_token),
            refresh_token: ConnectRefreshToken(refresh_token),
            expires_in,
        })
    }
}

impl fmt::Debug for ConnectAccessToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("[REDACTED]")
    }
}

impl Drop for ConnectAccessToken {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Debug for ConnectRefreshToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("[REDACTED]")
    }
}

impl Drop for ConnectRefreshToken {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// Login credentials accepted by `POST /api/v1/auth/login`.
#[derive(Serialize)]
pub struct ConnectLoginRequest {
    pub email: String,
    pub password: String,
}

impl Drop for ConnectLoginRequest {
    fn drop(&mut self) {
        self.password.zeroize();
    }
}

/// Invitation redemption accepted by `POST /api/v1/auth/invitations/redeem`.
///
/// The private Connect schema requires a non-empty invitation code (maximum
/// 1024 characters), a valid email, and a password between 12 and 1024
/// characters. Passwords are not included in `Debug` output because this
/// request intentionally does not implement `Debug`.
#[derive(Serialize)]
pub struct ConnectInvitationRedeemRequest {
    pub invitation_code: String,
    pub email: String,
    pub password: String,
}

impl Drop for ConnectInvitationRedeemRequest {
    fn drop(&mut self) {
        self.invitation_code.zeroize();
        self.password.zeroize();
    }
}

/// A WireGuard public key and client metadata for device enrollment.
///
/// `controller_id` must be the UUID of an active controller owned by the
/// authenticated Connect account. This client accepts the public key as input;
/// private-key generation/storage is deliberately outside this API slice.
#[derive(Clone, Debug, Serialize)]
pub struct ConnectDeviceEnrollmentRequest {
    pub controller_id: String,
    /// Stable UUID created before key persistence and enrollment. The server
    /// uses it as the idempotency identity for retry-safe device creation.
    pub registration_id: String,
    pub name: String,
    pub public_key: String,
    /// Optional standard-base64 raw 32-byte Ed25519 service-proof public key.
    /// This is separate from the WireGuard X25519 `public_key`; omitting it
    /// leaves the device usable for WireGuard but ineligible for service grants.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_proof_public_key: Option<String>,
    pub platform: String,
    pub client_version: String,
}

/// Device lifecycle states returned by the Connect remote-access API.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectDeviceStatus {
    Pending,
    Active,
    Revoked,
    RevocationPending,
    Failed,
}

impl fmt::Display for ConnectDeviceStatus {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = match self {
            Self::Pending => "pending",
            Self::Active => "active",
            Self::Revoked => "revoked",
            Self::RevocationPending => "revocation_pending",
            Self::Failed => "failed",
        };
        formatter.write_str(state)
    }
}

/// A Connect client-device record.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ConnectDevice {
    pub id: String,
    pub controller_id: String,
    pub name: String,
    pub status: ConnectDeviceStatus,
    pub provisioning_state: ConnectDeviceStatus,
    pub created_at: String,
    pub last_seen_at: Option<String>,
}

/// Controller provisioning states returned by the owner-scoped inventory API.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectControllerProvisioningState {
    Pending,
    Active,
    Failed,
    RevocationPending,
}

impl fmt::Display for ConnectControllerProvisioningState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = match self {
            Self::Pending => "pending",
            Self::Active => "active",
            Self::Failed => "failed",
            Self::RevocationPending => "revocation_pending",
        };
        formatter.write_str(state)
    }
}

/// A controller owned by the authenticated Connect account.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ConnectController {
    pub id: String,
    pub name: String,
    /// Online/degraded/offline or another service-reported runtime state.
    pub status: String,
    pub provisioning_state: ConnectControllerProvisioningState,
    pub version: Option<String>,
    pub last_seen_at: Option<String>,
}

/// Remote-access configuration returned by enrollment or config read.
///
/// These values describe the relay peer only. They are not applied to a local
/// tunnel by this client.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectRemoteConfigStatus {
    Pending,
    Ready,
    Revoked,
}

/// Remote-access configuration returned by enrollment or config read.
///
/// These values describe the relay peer only. They are not applied to a local
/// tunnel by this client.
///
/// # QUIC tunnel fields (Connect contract extension)
///
/// Current Connect responses omit the QUIC fields; all three use
/// `#[serde(default)]` so older JSON still parses. The Connect service must
/// populate them for clients without a WireGuard kernel module:
///
/// * `quic_endpoint` — underlay `host:port` of the QUIC mesh relay.
/// * `quic_fingerprint` — SHA-256 pin of the relay's QUIC certificate. A
///   missing or invalid pin is rejected; there is no insecure fallback.
/// * `transport` — `auto`, `wg`, or `quic`; an explicit value constrains the
///   client so it never silently selects a transport the relay cannot serve.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ConnectRemoteAccessConfig {
    pub device_id: String,
    pub status: ConnectRemoteConfigStatus,
    pub endpoint: Option<String>,
    pub relay_pubkey: Option<String>,
    pub assigned_address: Option<String>,
    #[serde(default)]
    pub allowed_routes: Vec<String>,
    pub config_revision: Option<String>,
    /// Optional QUIC mesh relay underlay endpoint (`host:port`).
    #[serde(default)]
    pub quic_endpoint: Option<String>,
    /// Required pin for the QUIC relay certificate (lowercase/uppercase hex,
    /// colon-separated hex, or a `sha256:` prefix).
    #[serde(default)]
    pub quic_fingerprint: Option<String>,
    /// QUIC TLS application protocol. Connect QUIC mesh grants require
    /// `ozma-mesh/1`; clients reject other values.
    #[serde(default)]
    pub quic_alpn: Option<String>,
    /// Short-lived owner/device/controller authorization for the QUIC tunnel.
    /// Absent grants preserve legacy WireGuard-only behavior.
    #[serde(default)]
    pub quic_grant: Option<ConnectQuicTunnelGrant>,
    /// Relay transport advertisement: `auto`, `wg`, or `quic`.
    #[serde(default)]
    pub transport: Option<String>,
}

/// Short-lived account/device/controller authorization returned only by the
/// explicit QUIC grant endpoint. Its expiry and route are validated again by
/// the tunnel client before activation.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ConnectQuicTunnelGrant {
    pub contract_version: u8,
    pub grant_id: String,
    pub audience: String,
    pub account_id: String,
    pub controller_id: String,
    pub device_id: String,
    pub client_fingerprint: String,
    pub identity_generation: u64,
    pub allowed_routes: Vec<String>,
    pub issued_at: String,
    pub expires_at: String,
}

/// Versioned request for `POST /api/v1/devices/{id}/quic-tunnel/grant`.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct ConnectQuicTunnelGrantRequest {
    pub contract_version: u8,
}

impl Default for ConnectQuicTunnelGrantRequest {
    fn default() -> Self {
        Self {
            contract_version: 1,
        }
    }
}

/// One-time Connect challenge for binding the locally held QUIC identity to a
/// device. The challenge is canonical base64url without padding and contains
/// exactly 32 random bytes.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ConnectQuicIdentityChallenge {
    pub contract_version: u8,
    pub challenge: String,
    pub expires_at: String,
}

/// Client proof submitted to Connect after signing a server challenge with
/// the existing persistent local QUIC identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ConnectQuicIdentityProof {
    pub contract_version: u8,
    pub certificate_der_base64: String,
    pub challenge: String,
    pub signature_base64: String,
}

/// Result of owner-authorized QUIC identity registration or rotation.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ConnectQuicIdentityRegistration {
    pub contract_version: u8,
    pub device_id: String,
    pub fingerprint: String,
    pub generation: u64,
    pub registered_at: String,
}

/// Owner-scoped QUIC identity state returned by Connect.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ConnectQuicIdentityStatus {
    pub contract_version: u8,
    pub device_id: String,
    pub fingerprint: Option<String>,
    pub generation: u64,
    pub registered_at: Option<String>,
}

/// Response returned by `POST /api/v1/devices`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ConnectDeviceEnrollmentResponse {
    pub device: ConnectDevice,
    pub config: ConnectRemoteAccessConfig,
}

/// The sole service enabled by Connect's v1 authorization-offer contract.
/// This identifies an application service; it is not a host or network route.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectServiceId {
    #[serde(rename = "ozma.controller.ui-api")]
    ControllerUiApi,
}

/// Request for a short-lived authorization offer from
/// `POST /api/v1/service-sessions`. The nonce must be fresh for every request.
#[derive(Serialize)]
pub struct ConnectServiceSessionRequest {
    contract_version: u8,
    device_id: String,
    controller_id: String,
    service_id: ConnectServiceId,
    client_nonce: String,
    #[serde(skip)]
    client_nonce_bytes: [u8; 32],
    /// Local expectation only; the v2 request body does not include this key.
    #[serde(skip)]
    expected_service_proof_public_key: String,
}

impl fmt::Debug for ConnectServiceSessionRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ConnectServiceSessionRequest")
            .field("contract_version", &self.contract_version)
            .field("device_id", &self.device_id)
            .field("controller_id", &self.controller_id)
            .field("service_id", &self.service_id)
            .field("client_nonce", &"[REDACTED]")
            .field(
                "expected_service_proof_public_key",
                &self.expected_service_proof_public_key,
            )
            .finish()
    }
}

impl ConnectServiceSessionRequest {
    /// Construct a v2 request from a fresh 32-byte nonce.
    pub fn new(
        device_id: Uuid,
        controller_id: Uuid,
        expected_service_proof_public_key: impl Into<String>,
        client_nonce: [u8; 32],
    ) -> Self {
        let client_nonce_bytes = client_nonce;
        let client_nonce = client_nonce_bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Self {
            contract_version: 2,
            device_id: device_id.to_string(),
            controller_id: controller_id.to_string(),
            service_id: ConnectServiceId::ControllerUiApi,
            client_nonce,
            client_nonce_bytes,
            expected_service_proof_public_key: expected_service_proof_public_key.into(),
        }
    }

    /// Nonce bytes bound to the Connect grant request. Reuse these exact bytes
    /// in the service-channel v2 handshake; generating another nonce would
    /// sever the cryptographic binding to this one-time grant.
    pub fn client_nonce_bytes(&self) -> &[u8; 32] {
        &self.client_nonce_bytes
    }
}

/// Opaque short-lived ticket returned by Connect. It is redacted from Debug
/// output and zeroized when dropped. No data channel is established by it.
pub struct ConnectServiceSessionTicket(String);

impl ConnectServiceSessionTicket {
    /// Borrow the opaque ticket for a future gateway protocol.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ConnectServiceSessionTicket {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("[REDACTED]")
    }
}

impl Drop for ConnectServiceSessionTicket {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl<'de> Deserialize<'de> for ConnectServiceSessionTicket {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let ticket = String::deserialize(deserializer)?;
        if ticket.is_empty() {
            return Err(serde::de::Error::custom("ticket must not be empty"));
        }
        Ok(Self(ticket))
    }
}

/// Authorization offer returned by Connect. It records an offer only: the
/// gateway does not yet consume the ticket and this response does not mean a
/// service channel is connected.
#[derive(Debug, Deserialize)]
pub struct ConnectServiceSessionOffer {
    pub contract_version: u8,
    pub session_id: String,
    pub device_id: String,
    pub controller_id: String,
    pub service_id: ConnectServiceId,
    pub service_proof_public_key: String,
    pub adapter_id: String,
    pub adapter_channel_signing_public_key: String,
    pub audience: ConnectServiceSessionAudience,
    pub ticket: ConnectServiceSessionTicket,
    /// RFC 3339 timestamp returned by Connect.
    pub issued_at: String,
    /// RFC 3339 expiry timestamp returned by Connect (five minutes after issue).
    pub expires_at: String,
}

/// One SDP/ICE message exchanged through the bounded Connect rendezvous.
/// Answer messages are received from the paired controller adapter; clients
/// may submit only offers, ICE candidates, or end-of-candidates markers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ConnectServiceSignalPayload {
    Offer {
        sdp: String,
    },
    Answer {
        sdp: String,
    },
    IceCandidate {
        candidate: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sdp_mid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sdp_mline_index: Option<u16>,
    },
    EndOfCandidates,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectServiceSignalSender {
    Client,
    Adapter,
}

/// Signal returned to this client by the paired controller adapter.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ConnectServiceSignalEvent {
    pub sequence: u64,
    pub sender: ConnectServiceSignalSender,
    #[serde(flatten)]
    pub payload: ConnectServiceSignalPayload,
    /// RFC 3339 timestamp assigned by Connect.
    pub created_at: String,
}

/// Ordered batch of adapter messages returned by Connect.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ConnectServiceSignalBatch {
    pub items: Vec<ConnectServiceSignalEvent>,
    pub next_cursor: u64,
}

const MAX_CONNECT_SIGNAL_REQUEST_BYTES: usize = 64 * 1024;
const MAX_CONNECT_SIGNAL_SDP_BYTES: usize = 32 * 1024;
const MAX_CONNECT_SIGNAL_CANDIDATE_BYTES: usize = 2 * 1024;
const MAX_CONNECT_SIGNAL_EVENTS: u8 = 64;
const MAX_CONNECT_SIGNAL_WAIT_SECONDS: u8 = 15;

pub(crate) fn canonical_device_id(value: &str) -> Result<String, ApiError> {
    Uuid::parse_str(value)
        .map(|id| id.to_string())
        .map_err(|_| error::connect("Connect device ID must be a UUID"))
}

pub(crate) fn is_canonical_quic_challenge(value: &str) -> bool {
    URL_SAFE_NO_PAD
        .decode(value)
        .is_ok_and(|bytes| bytes.len() == 32 && URL_SAFE_NO_PAD.encode(bytes) == value)
}

fn is_canonical_base64(value: &str, min_decoded_len: usize, max_decoded_len: usize) -> bool {
    BASE64.decode(value).is_ok_and(|bytes| {
        (min_decoded_len..=max_decoded_len).contains(&bytes.len()) && BASE64.encode(bytes) == value
    })
}

/// Fixed audience for a ticket presented to the controller-side service adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub enum ConnectServiceSessionAudience {
    #[serde(rename = "ozma-controller-service-v2")]
    ControllerServiceV2,
}

/// Builder for [`ConnectClient`].
#[derive(Clone, Debug)]
pub struct ConnectClientBuilder {
    base_url: String,
    insecure: bool,
    timeout: Duration,
    no_proxy: bool,
}

impl ConnectClientBuilder {
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            insecure: false,
            timeout: DEFAULT_HTTP_TIMEOUT,
            no_proxy: false,
        }
    }

    /// Accept invalid TLS certificates. Use only for local development.
    pub fn insecure(mut self, insecure: bool) -> Self {
        self.insecure = insecure;
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn no_proxy(mut self, no_proxy: bool) -> Self {
        self.no_proxy = no_proxy;
        self
    }

    pub fn build(self) -> Result<ConnectClient, ApiError> {
        let base_url = http::normalize_base_url(&self.base_url)?;
        // No default Authorization header is installed here. Connect tokens
        // are added only by the explicitly authenticated methods below.
        let client = http::build_client(None, self.insecure, self.timeout, self.no_proxy)?;
        Ok(ConnectClient {
            base_url,
            http: client,
        })
    }
}

/// Typed client for Connect auth and client-device endpoints.
#[derive(Clone, Debug)]
pub struct ConnectClient {
    base_url: String,
    http: Client,
}

impl ConnectClient {
    pub fn new(base_url: impl Into<String>) -> Result<Self, ApiError> {
        Self::builder(base_url).build()
    }

    pub fn builder(base_url: impl Into<String>) -> ConnectClientBuilder {
        ConnectClientBuilder::new(base_url)
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Authenticate using `POST /api/v1/auth/login`.
    pub async fn login(&self, request: &ConnectLoginRequest) -> Result<ConnectSession, ApiError> {
        let url = http::join_url(&self.base_url, "/api/v1/auth/login")?;
        let payload: AuthSessionPayload = self
            .send_json(
                self.http.request(Method::POST, url).json(request),
                "Connect login",
            )
            .await?;
        payload.into_session()
    }

    /// Redeem an invite and create an authenticated session using
    /// `POST /api/v1/auth/invitations/redeem`.
    pub async fn redeem_invitation(
        &self,
        request: &ConnectInvitationRedeemRequest,
    ) -> Result<ConnectSession, ApiError> {
        let url = http::join_url(&self.base_url, "/api/v1/auth/invitations/redeem")?;
        let payload: AuthSessionPayload = self
            .send_json(
                self.http.request(Method::POST, url).json(request),
                "Connect invitation redemption",
            )
            .await?;
        payload.into_session()
    }

    /// Validate the access token using `GET /api/v1/auth/session`.
    pub async fn session(&self, session: &ConnectSession) -> Result<ConnectUser, ApiError> {
        let url = http::join_url(&self.base_url, "/api/v1/auth/session")?;
        let payload: AuthUserPayload = self
            .send_json(
                self.authorized(Method::GET, url, session),
                "Connect session",
            )
            .await?;
        Ok(payload.user)
    }

    /// Rotate the Connect refresh token using `POST /api/v1/auth/refresh`.
    ///
    /// The supplied session is replaced only after the server returns the new
    /// token pair. Callers must serialize concurrent refresh operations: the
    /// previous refresh token is consumed exactly once by the server.
    pub async fn refresh(&self, session: &mut ConnectSession) -> Result<(), ApiError> {
        let url = http::join_url(&self.base_url, "/api/v1/auth/refresh")?;
        let request = self.http.request(Method::POST, url).json(&RefreshRequest {
            refresh_token: &session.refresh_token.0,
        });
        let payload: AuthSessionPayload = self.send_json(request, "Connect refresh").await?;
        *session = payload.into_session()?;
        Ok(())
    }

    /// Revoke the current Connect session using `POST /api/v1/auth/logout`.
    /// This consumes the in-memory session so callers cannot reuse its tokens.
    pub async fn logout(&self, session: ConnectSession) -> Result<(), ApiError> {
        let url = http::join_url(&self.base_url, "/api/v1/auth/logout")?;
        self.send_empty(
            self.authorized(Method::POST, url, &session),
            "Connect logout",
        )
        .await
    }

    /// List controllers owned by this account from `GET /api/v1/controllers`.
    pub async fn controllers(
        &self,
        session: &ConnectSession,
    ) -> Result<Vec<ConnectController>, ApiError> {
        let url = http::join_url(&self.base_url, "/api/v1/controllers")?;
        let payload: ItemsPayload<ConnectController> = self
            .send_json(
                self.authorized(Method::GET, url, session),
                "Connect controller inventory",
            )
            .await?;
        Ok(payload.items)
    }

    /// List all client devices owned by this account from `GET /api/v1/devices`.
    /// The response includes pending and recovery states, not only active devices.
    pub async fn devices(&self, session: &ConnectSession) -> Result<Vec<ConnectDevice>, ApiError> {
        let url = http::join_url(&self.base_url, "/api/v1/devices")?;
        let payload: ItemsPayload<ConnectDevice> = self
            .send_json(
                self.authorized(Method::GET, url, session),
                "Connect device inventory",
            )
            .await?;
        Ok(payload.items)
    }

    /// Enroll a client public key through `POST /api/v1/devices`.
    pub async fn enroll_device(
        &self,
        session: &ConnectSession,
        request: &ConnectDeviceEnrollmentRequest,
    ) -> Result<ConnectDeviceEnrollmentResponse, ApiError> {
        let url = http::join_url(&self.base_url, "/api/v1/devices")?;
        self.send_json(
            self.authorized(Method::POST, url, session).json(request),
            "Connect device enrollment",
        )
        .await
    }

    /// Revoke an owner-scoped device with `DELETE /api/v1/devices/{id}`.
    pub async fn revoke_device(
        &self,
        session: &ConnectSession,
        device_id: &str,
    ) -> Result<(), ApiError> {
        let url = http::join_url(
            &self.base_url,
            &format!("/api/v1/devices/{}", urlencoding::encode(device_id)),
        )?;
        self.send_empty(
            self.authorized(Method::DELETE, url, session),
            "Connect device revocation",
        )
        .await
    }

    /// Read the owner-scoped relay configuration at
    /// `GET /api/v1/devices/{id}/config`.
    pub async fn device_config(
        &self,
        session: &ConnectSession,
        device_id: &str,
    ) -> Result<ConnectRemoteAccessConfig, ApiError> {
        let url = http::join_url(
            &self.base_url,
            &format!("/api/v1/devices/{}/config", urlencoding::encode(device_id)),
        )?;
        self.send_json(
            self.authorized(Method::GET, url, session),
            "Connect device config",
        )
        .await
    }

    /// Explicitly request a short-lived QUIC tunnel grant for an owned device.
    /// Ordinary device config reads never request or create a QUIC grant.
    pub async fn quic_tunnel_grant(
        &self,
        session: &ConnectSession,
        device_id: &str,
    ) -> Result<ConnectRemoteAccessConfig, ApiError> {
        let device_id = canonical_device_id(device_id)?;
        let url = http::join_url(
            &self.base_url,
            &format!("/api/v1/devices/{device_id}/quic-tunnel/grant"),
        )?;
        let config: ConnectRemoteAccessConfig = self
            .send_json(
                self.authorized(Method::POST, url, session)
                    .json(&ConnectQuicTunnelGrantRequest {
                        contract_version: 1,
                    }),
                "Connect QUIC tunnel grant",
            )
            .await?;
        let Some(grant) = config.quic_grant.as_ref() else {
            return Err(error::connect("Connect returned no QUIC tunnel grant"));
        };
        if config.status != ConnectRemoteConfigStatus::Ready
            || config.device_id != device_id
            || grant.contract_version != 1
            || grant.device_id != device_id
        {
            return Err(error::connect(
                "Connect returned an invalid QUIC tunnel grant response",
            ));
        }
        Ok(config)
    }

    /// Request a one-time, 32-byte proof-of-possession challenge for this
    /// owner's device using `POST /api/v1/devices/{id}/quic-identity/challenge`.
    pub async fn quic_identity_challenge(
        &self,
        session: &ConnectSession,
        device_id: &str,
    ) -> Result<ConnectQuicIdentityChallenge, ApiError> {
        let device_id = canonical_device_id(device_id)?;
        let url = http::join_url(
            &self.base_url,
            &format!("/api/v1/devices/{device_id}/quic-identity/challenge"),
        )?;
        let challenge: ConnectQuicIdentityChallenge = self
            .send_json(
                self.authorized(Method::POST, url, session)
                    .json(&json!({"contract_version": 1})),
                "Connect QUIC identity challenge",
            )
            .await?;
        if challenge.contract_version != 1 || !is_canonical_quic_challenge(&challenge.challenge) {
            return Err(error::connect(
                "Connect returned an invalid QUIC identity challenge",
            ));
        }
        Ok(challenge)
    }

    /// Register or rotate the persistent QUIC client identity after signing a
    /// fresh server challenge. The private key is never sent to Connect.
    pub async fn register_quic_identity(
        &self,
        session: &ConnectSession,
        device_id: &str,
        proof: &ConnectQuicIdentityProof,
    ) -> Result<ConnectQuicIdentityRegistration, ApiError> {
        let device_id = canonical_device_id(device_id)?;
        if proof.contract_version != 1
            || !is_canonical_quic_challenge(&proof.challenge)
            || !is_canonical_base64(&proof.certificate_der_base64, 1, 16 * 1024)
            || !is_canonical_base64(&proof.signature_base64, 1, 4096)
        {
            return Err(error::connect("Connect QUIC identity proof is malformed"));
        }
        let url = http::join_url(
            &self.base_url,
            &format!("/api/v1/devices/{device_id}/quic-identity"),
        )?;
        let registered: ConnectQuicIdentityRegistration = self
            .send_json(
                self.authorized(Method::POST, url, session).json(proof),
                "Connect QUIC identity registration",
            )
            .await?;
        if registered.contract_version != 1
            || registered.device_id != device_id
            || registered.generation == 0
            || registered.fingerprint.len() != 64
            || !registered
                .fingerprint
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        {
            return Err(error::connect(
                "Connect returned an invalid QUIC identity registration",
            ));
        }
        Ok(registered)
    }

    /// Read the current owner-scoped QUIC identity state for a device.
    pub async fn quic_identity_status(
        &self,
        session: &ConnectSession,
        device_id: &str,
    ) -> Result<ConnectQuicIdentityStatus, ApiError> {
        let device_id = canonical_device_id(device_id)?;
        let url = http::join_url(
            &self.base_url,
            &format!("/api/v1/devices/{device_id}/quic-identity"),
        )?;
        let state: ConnectQuicIdentityStatus = self
            .send_json(
                self.authorized(Method::GET, url, session),
                "Connect QUIC identity status",
            )
            .await?;
        if state.contract_version != 1
            || state.device_id != device_id
            || state
                .fingerprint
                .as_deref()
                .is_some_and(|fingerprint| !is_valid_quic_fingerprint(fingerprint))
            || state.fingerprint.is_some() != state.registered_at.is_some()
        {
            return Err(error::connect(
                "Connect returned invalid QUIC identity state",
            ));
        }
        Ok(state)
    }

    /// Revoke the device's QUIC identity without revoking the device itself.
    pub async fn revoke_quic_identity(
        &self,
        session: &ConnectSession,
        device_id: &str,
    ) -> Result<(), ApiError> {
        let device_id = canonical_device_id(device_id)?;
        let url = http::join_url(
            &self.base_url,
            &format!("/api/v1/devices/{device_id}/quic-identity"),
        )?;
        self.send_empty(
            self.authorized(Method::DELETE, url, session),
            "Connect QUIC identity revocation",
        )
        .await
    }

    /// Request a short-lived authorization offer for the fixed v1 controller
    /// UI API service. This endpoint does not establish a channel or prove that
    /// a gateway consumed the returned ticket.
    pub async fn create_service_session_offer(
        &self,
        session: &ConnectSession,
        request: &ConnectServiceSessionRequest,
    ) -> Result<ConnectServiceSessionOffer, ApiError> {
        let url = http::join_url(&self.base_url, "/api/v1/service-sessions")?;
        let offer: ConnectServiceSessionOffer = self
            .send_json(
                self.authorized(Method::POST, url, session).json(request),
                "Connect service-session authorization offer",
            )
            .await?;
        if offer.contract_version != 2 {
            return Err(error::connect(
                "Connect returned an unsupported service-session contract version",
            )
            .with_details(json!({"contract_version": offer.contract_version})));
        }
        let response_ids_are_uuids = Uuid::parse_str(&offer.session_id).is_ok()
            && Uuid::parse_str(&offer.device_id).is_ok()
            && Uuid::parse_str(&offer.controller_id).is_ok()
            && Uuid::parse_str(&offer.adapter_id).is_ok();
        let adapter_key_valid = base64::engine::general_purpose::STANDARD
            .decode(&offer.adapter_channel_signing_public_key)
            .is_ok_and(|key| key.len() == 32);
        if !response_ids_are_uuids
            || !adapter_key_valid
            || offer.device_id != request.device_id
            || offer.controller_id != request.controller_id
            || offer.service_id != ConnectServiceId::ControllerUiApi
            || offer.service_proof_public_key != request.expected_service_proof_public_key
        {
            return Err(error::connect(
                "Connect returned a service-session offer that does not match the request",
            ));
        }
        Ok(offer)
    }

    /// Submit one client-direction SDP/ICE event using the Connect user bearer.
    /// The endpoint never accepts an adapter identity or a destination from
    /// this client. A successful write is rendezvous only and does not imply
    /// that the controller adapter has answered or admitted a channel.
    pub async fn write_service_session_signal(
        &self,
        session: &ConnectSession,
        service_session_id: &str,
        payload: &ConnectServiceSignalPayload,
    ) -> Result<u64, ApiError> {
        let session_id = Uuid::parse_str(service_session_id)
            .map_err(|_| error::connect("Connect service-session ID must be a UUID"))?;
        validate_client_signal(payload)?;
        let encoded = serde_json::to_vec(payload)
            .map_err(|_| error::connect("Connect service-session signal could not be encoded"))?;
        if encoded.len() > MAX_CONNECT_SIGNAL_REQUEST_BYTES {
            return Err(error::connect(
                "Connect service-session signal is too large",
            ));
        }
        let url = http::join_url(
            &self.base_url,
            &format!("/api/v1/service-sessions/{session_id}/signals"),
        )?;
        let result: ServiceSignalWriteResult = self
            .send_json(
                self.authorized(Method::POST, url, session).json(payload),
                "Connect service-session signal write",
            )
            .await?;
        if result.sequence == 0 {
            return Err(error::connect(
                "Connect returned an invalid service-session signal cursor",
            ));
        }
        Ok(result.sequence)
    }

    /// Read the paired adapter's SDP/ICE events after the supplied sequence.
    /// `wait_seconds` is bounded to the server's maximum 15-second long poll.
    pub async fn read_service_session_signals(
        &self,
        session: &ConnectSession,
        service_session_id: &str,
        after: u64,
        limit: u8,
        wait_seconds: u8,
    ) -> Result<ConnectServiceSignalBatch, ApiError> {
        let session_id = Uuid::parse_str(service_session_id)
            .map_err(|_| error::connect("Connect service-session ID must be a UUID"))?;
        if !(1..=MAX_CONNECT_SIGNAL_EVENTS).contains(&limit)
            || wait_seconds > MAX_CONNECT_SIGNAL_WAIT_SECONDS
        {
            return Err(error::connect(
                "Connect service-session signal read bounds are invalid",
            ));
        }
        let mut url = http::join_url(
            &self.base_url,
            &format!("/api/v1/service-sessions/{session_id}/signals"),
        )?;
        url.query_pairs_mut()
            .append_pair("after", &after.to_string())
            .append_pair("limit", &limit.to_string())
            .append_pair("wait_seconds", &wait_seconds.to_string());
        self.send_json(
            self.authorized(Method::GET, url, session),
            "Connect service-session signal read",
        )
        .await
    }

    fn authorized(
        &self,
        method: Method,
        url: reqwest::Url,
        session: &ConnectSession,
    ) -> RequestBuilder {
        self.http
            .request(method, url)
            .bearer_auth(&session.access_token.0)
    }

    async fn send_json<T: serde::de::DeserializeOwned>(
        &self,
        request: RequestBuilder,
        surface: &str,
    ) -> Result<T, ApiError> {
        let response = request.send().await.map_err(error::transport_error)?;
        let status = response.status();
        let bytes = Zeroizing::new(
            response
                .bytes()
                .await
                .map_err(error::transport_error)?
                .to_vec(),
        );
        if !status.is_success() {
            return Err(connect_http_error(status));
        }
        serde_json::from_slice(&bytes).map_err(|_| {
            error::connect(format!("The {surface} returned invalid JSON"))
                .with_details(json!({"status": status.as_u16()}))
        })
    }

    async fn send_empty(&self, request: RequestBuilder, surface: &str) -> Result<(), ApiError> {
        let response: Response = request.send().await.map_err(error::transport_error)?;
        let status = response.status();
        let bytes = Zeroizing::new(
            response
                .bytes()
                .await
                .map_err(error::transport_error)?
                .to_vec(),
        );
        if !status.is_success() {
            return Err(connect_http_error(status));
        }
        // The API intentionally returns 204 for logout and device revoke.
        // Accept a JSON response too for forward-compatible controller proxies.
        if !bytes.is_empty() && serde_json::from_slice::<serde_json::Value>(&bytes).is_err() {
            return Err(
                error::connect(format!("The {surface} returned invalid JSON"))
                    .with_details(json!({ "status": status.as_u16() })),
            );
        }
        Ok(())
    }
}

fn is_valid_quic_fingerprint(fingerprint: &str) -> bool {
    fingerprint.len() == 64
        && fingerprint
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn validate_client_signal(payload: &ConnectServiceSignalPayload) -> Result<(), ApiError> {
    let invalid = match payload {
        ConnectServiceSignalPayload::Offer { sdp } => {
            sdp.is_empty() || sdp.len() > MAX_CONNECT_SIGNAL_SDP_BYTES
        }
        ConnectServiceSignalPayload::IceCandidate {
            candidate, sdp_mid, ..
        } => {
            candidate.is_empty()
                || candidate.len() > MAX_CONNECT_SIGNAL_CANDIDATE_BYTES
                || sdp_mid.as_ref().is_some_and(|value| value.len() > 256)
        }
        ConnectServiceSignalPayload::EndOfCandidates => false,
        ConnectServiceSignalPayload::Answer { .. } => true,
    };
    if invalid {
        return Err(error::connect(
            "Connect service-session signal payload is invalid for a client",
        ));
    }
    Ok(())
}

#[derive(Deserialize)]
struct ServiceSignalWriteResult {
    sequence: u64,
}

fn connect_http_error(status: reqwest::StatusCode) -> ApiError {
    error::connect(format!("Connect returned HTTP {status}"))
        .with_details(json!({ "status": status.as_u16() }))
}

#[derive(Deserialize)]
struct AuthSessionPayload {
    user: ConnectUser,
    access_token: String,
    refresh_token: String,
    expires_in: u64,
}

impl AuthSessionPayload {
    fn into_session(mut self) -> Result<ConnectSession, ApiError> {
        if self.user.id.trim().is_empty()
            || self.access_token.is_empty()
            || self.refresh_token.is_empty()
        {
            self.access_token.zeroize();
            self.refresh_token.zeroize();
            return Err(error::connect(
                "Connect returned an invalid authentication response",
            ));
        }
        Ok(ConnectSession {
            user: self.user,
            access_token: ConnectAccessToken(std::mem::take(&mut self.access_token)),
            refresh_token: ConnectRefreshToken(std::mem::take(&mut self.refresh_token)),
            expires_in: self.expires_in,
        })
    }
}

#[derive(Deserialize)]
struct AuthUserPayload {
    user: ConnectUser,
}

#[derive(Deserialize)]
struct ItemsPayload<T> {
    items: Vec<T>,
}

#[derive(Serialize)]
struct RefreshRequest<'a> {
    refresh_token: &'a str,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_remote_config_json_still_parses() {
        let config: ConnectRemoteAccessConfig = serde_json::from_str(
            r#"{
                "device_id": "device-1",
                "status": "ready",
                "endpoint": "relay.example:51820",
                "relay_pubkey": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
                "assigned_address": "10.200.0.2",
                "allowed_routes": ["10.200.0.254/32"],
                "config_revision": "rev-1"
            }"#,
        )
        .expect("legacy Connect config must parse");
        assert_eq!(config.quic_endpoint, None);
        assert_eq!(config.quic_fingerprint, None);
        assert_eq!(config.quic_alpn, None);
        assert_eq!(config.quic_grant, None);
        assert_eq!(config.transport, None);
    }

    #[test]
    fn remote_config_quic_fields_round_trip() {
        let config = ConnectRemoteAccessConfig {
            device_id: "device-1".to_owned(),
            status: ConnectRemoteConfigStatus::Ready,
            endpoint: None,
            relay_pubkey: None,
            assigned_address: Some("10.200.0.2".to_owned()),
            allowed_routes: vec!["10.200.0.254/32".to_owned()],
            config_revision: Some("rev-2".to_owned()),
            quic_endpoint: Some("relay.example:51821".to_owned()),
            quic_fingerprint: Some("ab".repeat(32)),
            quic_alpn: Some("ozma-mesh/1".to_owned()),
            quic_grant: Some(ConnectQuicTunnelGrant {
                contract_version: 1,
                grant_id: "grant-1".to_owned(),
                audience: "ozma.quic.mesh-tunnel".to_owned(),
                account_id: Uuid::new_v4().to_string(),
                controller_id: Uuid::new_v4().to_string(),
                device_id: Uuid::new_v4().to_string(),
                client_fingerprint: "cd".repeat(32),
                identity_generation: 1,
                allowed_routes: vec!["10.200.0.254/32".to_owned()],
                issued_at: "2026-12-03T00:00:00Z".to_owned(),
                expires_at: "2026-12-03T00:05:00Z".to_owned(),
            }),
            transport: Some("quic".to_owned()),
        };
        let json = serde_json::to_string(&config).expect("serialize Connect config");
        let decoded: ConnectRemoteAccessConfig =
            serde_json::from_str(&json).expect("round-trip Connect config");
        assert_eq!(decoded, config);
        assert_eq!(decoded.transport.as_deref(), Some("quic"));
    }
}

#[cfg(test)]
mod quic_tunnel_grant_tests {
    use std::sync::Arc;

    use axum::{
        extract::{Path, State},
        http::HeaderMap,
        routing::post,
        Json, Router,
    };
    use serde_json::{json, Value};
    use tokio::sync::Mutex;
    use uuid::Uuid;

    use super::{ConnectClient, ConnectLoginRequest};

    async fn login() -> Json<Value> {
        Json(json!({
            "user": {"id": Uuid::new_v4().to_string(), "email": "test@example.com", "plan": "free"},
            "access_token": "test-access",
            "refresh_token": "test-refresh",
            "expires_in": 900
        }))
    }

    async fn issue_grant(
        Path(device_id): Path<String>,
        headers: HeaderMap,
        State(writes): State<Arc<Mutex<Vec<Value>>>>,
        Json(body): Json<Value>,
    ) -> Json<Value> {
        assert_eq!(headers.get("authorization").unwrap(), "Bearer test-access");
        writes.lock().await.push(body);
        Json(json!({
            "device_id": device_id,
            "status": "ready",
            "assigned_address": "10.200.0.2",
            "allowed_routes": ["10.200.0.254/32"],
            "quic_endpoint": "relay.example:7452",
            "quic_fingerprint": "ab".repeat(32),
            "quic_alpn": "ozma-mesh/1",
            "transport": "quic",
            "quic_grant": {
                "contract_version": 1,
                "grant_id": "test-grant",
                "audience": "ozma.quic.mesh-tunnel",
                "account_id": Uuid::nil().to_string(),
                "controller_id": Uuid::new_v4().to_string(),
                "device_id": device_id,
                "client_fingerprint": "cd".repeat(32),
                "identity_generation": 1,
                "allowed_routes": ["10.200.0.254/32"],
                "issued_at": "2026-12-03T00:00:00Z",
                "expires_at": "2026-12-03T00:05:00Z"
            }
        }))
    }

    #[tokio::test]
    async fn quic_grant_method_posts_versioned_owner_authenticated_request() {
        let writes = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new()
            .route("/api/v1/auth/login", post(login))
            .route(
                "/api/v1/devices/:device_id/quic-tunnel/grant",
                post(issue_grant),
            )
            .with_state(writes.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock Connect API");
        let address = listener.local_addr().expect("mock address");
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve mock API");
        });
        let client = ConnectClient::new(format!("http://{address}")).expect("build Connect client");
        let session = client
            .login(&ConnectLoginRequest {
                email: "test@example.com".to_owned(),
                password: "disposable-password".to_owned(),
            })
            .await
            .expect("login to mock Connect API");
        let device_id = Uuid::new_v4().to_string();
        let config = client
            .quic_tunnel_grant(&session, &device_id)
            .await
            .expect("request explicit QUIC grant");
        assert_eq!(config.quic_grant.unwrap().device_id, device_id);
        assert_eq!(
            writes.lock().await.as_slice(),
            &[json!({"contract_version": 1})]
        );
        server.abort();
    }

    #[tokio::test]
    async fn quic_grant_method_rejects_response_for_another_device() {
        let app = Router::new()
            .route("/api/v1/auth/login", post(login))
            .route(
                "/api/v1/devices/:device_id/quic-tunnel/grant",
                post(
                    |Path(_device_id): Path<String>, headers: HeaderMap| async move {
                        assert_eq!(headers.get("authorization").unwrap(), "Bearer test-access");
                        Json(json!({
                            "device_id": Uuid::new_v4().to_string(),
                            "status": "ready",
                            "quic_grant": {
                                "contract_version": 1,
                                "device_id": Uuid::new_v4().to_string()
                            }
                        }))
                    },
                ),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock Connect API");
        let address = listener.local_addr().expect("mock address");
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve mock API");
        });
        let client = ConnectClient::new(format!("http://{address}")).expect("build Connect client");
        let session = client
            .login(&ConnectLoginRequest {
                email: "test@example.com".to_owned(),
                password: "disposable-password".to_owned(),
            })
            .await
            .expect("login to mock Connect API");
        assert!(client
            .quic_tunnel_grant(&session, &Uuid::new_v4().to_string())
            .await
            .is_err());
        server.abort();
    }
}

#[cfg(test)]
mod service_signal_tests {
    use std::sync::Arc;

    use axum::{
        extract::{Path, Query, State},
        http::HeaderMap,
        routing::post,
        Json, Router,
    };
    use base64::Engine as _;
    use serde_json::{json, Value};
    use tokio::sync::Mutex;
    use uuid::Uuid;

    use super::{
        ConnectClient, ConnectLoginRequest, ConnectQuicIdentityProof, ConnectServiceSessionRequest,
        ConnectServiceSignalPayload, ConnectServiceSignalSender,
    };

    async fn login() -> Json<Value> {
        Json(json!({
            "user": {"id": Uuid::new_v4().to_string(), "email": "test@example.com", "plan": "free"},
            "access_token": "test-access",
            "refresh_token": "test-refresh",
            "expires_in": 900
        }))
    }

    async fn write_signal(
        Path(session_id): Path<String>,
        State(writes): State<Arc<Mutex<Vec<Value>>>>,
        headers: HeaderMap,
        Json(payload): Json<Value>,
    ) -> Json<Value> {
        assert!(Uuid::parse_str(&session_id).is_ok());
        assert_eq!(headers.get("authorization").unwrap(), "Bearer test-access");
        writes.lock().await.push(payload);
        Json(json!({"sequence": 1}))
    }

    async fn read_signals(
        Path(session_id): Path<String>,
        Query(query): Query<std::collections::HashMap<String, String>>,
        headers: HeaderMap,
    ) -> Json<Value> {
        assert!(Uuid::parse_str(&session_id).is_ok());
        assert_eq!(headers.get("authorization").unwrap(), "Bearer test-access");
        assert_eq!(query.get("after").map(String::as_str), Some("1"));
        assert_eq!(query.get("limit").map(String::as_str), Some("16"));
        assert_eq!(query.get("wait_seconds").map(String::as_str), Some("2"));
        Json(json!({
            "items": [{
                "sequence": 2,
                "sender": "adapter",
                "type": "answer",
                "sdp": "v=0\r\n",
                "created_at": "2026-12-02T00:00:00Z"
            }],
            "next_cursor": 2
        }))
    }

    async fn quic_identity_challenge(
        Path(device_id): Path<String>,
        State(writes): State<Arc<Mutex<Vec<Value>>>>,
        headers: HeaderMap,
        Json(payload): Json<Value>,
    ) -> Json<Value> {
        assert!(Uuid::parse_str(&device_id).is_ok());
        assert_eq!(headers.get("authorization").unwrap(), "Bearer test-access");
        assert_eq!(payload["contract_version"], 1);
        let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([0x31; 32]);
        writes.lock().await.push(json!({"challenge": true}));
        Json(json!({
            "contract_version": 1,
            "challenge": challenge,
            "expires_at": "2026-12-03T00:00:30Z"
        }))
    }

    async fn register_quic_identity(
        Path(device_id): Path<String>,
        State(writes): State<Arc<Mutex<Vec<Value>>>>,
        headers: HeaderMap,
        Json(payload): Json<Value>,
    ) -> Json<Value> {
        assert!(Uuid::parse_str(&device_id).is_ok());
        assert_eq!(headers.get("authorization").unwrap(), "Bearer test-access");
        assert_eq!(payload["contract_version"], 1);
        writes.lock().await.push(payload);
        Json(json!({
            "contract_version": 1,
            "device_id": device_id,
            "fingerprint": "ab".repeat(32),
            "generation": 1,
            "registered_at": "2026-12-03T00:00:01Z"
        }))
    }

    async fn read_quic_identity(Path(device_id): Path<String>, headers: HeaderMap) -> Json<Value> {
        assert!(Uuid::parse_str(&device_id).is_ok());
        assert_eq!(headers.get("authorization").unwrap(), "Bearer test-access");
        Json(json!({
            "contract_version": 1,
            "device_id": device_id,
            "fingerprint": "ab".repeat(32),
            "generation": 1,
            "registered_at": "2026-12-03T00:00:01Z"
        }))
    }

    async fn revoke_quic_identity(
        Path(device_id): Path<String>,
        headers: HeaderMap,
    ) -> axum::http::StatusCode {
        assert!(Uuid::parse_str(&device_id).is_ok());
        assert_eq!(headers.get("authorization").unwrap(), "Bearer test-access");
        axum::http::StatusCode::NO_CONTENT
    }

    #[test]
    fn connect_offer_request_exposes_the_same_nonce_for_channel_binding() {
        let nonce = [0xab; 32];
        let request = ConnectServiceSessionRequest::new(
            Uuid::new_v4(),
            Uuid::new_v4(),
            "service-proof-key",
            nonce,
        );
        assert_eq!(request.client_nonce_bytes(), &nonce);
        let json = serde_json::to_value(request).expect("serialize offer request");
        assert_eq!(json["client_nonce"], "ab".repeat(32));
    }

    #[tokio::test]
    async fn client_signal_methods_use_bearer_and_decode_adapter_events() {
        let writes = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new()
            .route("/api/v1/auth/login", post(login))
            .route(
                "/api/v1/service-sessions/:session_id/signals",
                post(write_signal).get(read_signals),
            )
            .with_state(writes.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock Connect API");
        let address = listener.local_addr().expect("mock address");
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve mock API");
        });

        let client = ConnectClient::new(format!("http://{address}")).expect("build Connect client");
        let session = client
            .login(&ConnectLoginRequest {
                email: "test@example.com".to_owned(),
                password: "disposable-password".to_owned(),
            })
            .await
            .expect("login to mock Connect API");
        let session_id = Uuid::new_v4().to_string();
        let sequence = client
            .write_service_session_signal(
                &session,
                &session_id,
                &ConnectServiceSignalPayload::Offer {
                    sdp: "v=0\r\n".to_owned(),
                },
            )
            .await
            .expect("write client offer");
        assert_eq!(sequence, 1);
        assert_eq!(
            writes.lock().await.as_slice(),
            &[json!({"type": "offer", "sdp": "v=0\r\n"})]
        );

        let batch = client
            .read_service_session_signals(&session, &session_id, 1, 16, 2)
            .await
            .expect("read adapter answer");
        assert_eq!(batch.next_cursor, 2);
        assert_eq!(batch.items.len(), 1);
        assert_eq!(batch.items[0].sender, ConnectServiceSignalSender::Adapter);
        assert_eq!(
            batch.items[0].payload,
            ConnectServiceSignalPayload::Answer {
                sdp: "v=0\r\n".to_owned()
            }
        );
        assert!(client
            .write_service_session_signal(
                &session,
                &session_id,
                &ConnectServiceSignalPayload::Answer {
                    sdp: "v=0".to_owned()
                },
            )
            .await
            .is_err());
        server.abort();
    }

    #[test]
    fn quic_identity_challenges_require_canonical_base64url_32_byte_values() {
        let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([7; 32]);
        assert!(super::is_canonical_quic_challenge(&challenge));
        assert!(!super::is_canonical_quic_challenge(&format!(
            "{challenge}="
        )));
        assert!(!super::is_canonical_quic_challenge("not-base64"));
    }

    #[tokio::test]
    async fn client_quic_identity_methods_use_owner_bearer_and_versioned_contract() {
        let writes = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new()
            .route("/api/v1/auth/login", post(login))
            .route(
                "/api/v1/devices/:device_id/quic-identity/challenge",
                post(quic_identity_challenge),
            )
            .route(
                "/api/v1/devices/:device_id/quic-identity",
                post(register_quic_identity)
                    .get(read_quic_identity)
                    .delete(revoke_quic_identity),
            )
            .with_state(writes.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock Connect API");
        let address = listener.local_addr().expect("mock address");
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve mock API");
        });
        let client = ConnectClient::new(format!("http://{address}")).expect("build Connect client");
        let session = client
            .login(&ConnectLoginRequest {
                email: "test@example.com".to_owned(),
                password: "disposable-password".to_owned(),
            })
            .await
            .expect("login to mock Connect API");
        let device_id = Uuid::new_v4().to_string();
        let challenge = client
            .quic_identity_challenge(&session, &device_id)
            .await
            .expect("fetch one-time identity challenge");
        let proof = ConnectQuicIdentityProof {
            contract_version: 1,
            certificate_der_base64: base64::engine::general_purpose::STANDARD.encode([0x30]),
            challenge: challenge.challenge,
            signature_base64: base64::engine::general_purpose::STANDARD.encode([0x77]),
        };
        let result = client
            .register_quic_identity(&session, &device_id, &proof)
            .await
            .expect("register signed identity");
        assert_eq!(result.device_id, device_id);
        assert_eq!(result.generation, 1);
        let state = client
            .quic_identity_status(&session, &device_id)
            .await
            .expect("read registered identity");
        let fingerprint = "ab".repeat(32);
        assert_eq!(state.fingerprint.as_deref(), Some(fingerprint.as_str()));
        assert_eq!(state.generation, 1);
        client
            .revoke_quic_identity(&session, &device_id)
            .await
            .expect("revoke registered identity");
        assert_eq!(writes.lock().await.len(), 2);
        server.abort();
    }
}
