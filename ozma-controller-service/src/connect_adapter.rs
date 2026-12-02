//! Bounded mTLS client for the private Ozma Connect controller-adapter API.
//!
//! This module carries only grants and signaling metadata. It never accepts
//! service payloads, and callers must keep the client certificate separate
//! from the application-layer channel-signing key.

use std::{fmt, time::Duration};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use reqwest::{Certificate, Client, Identity, Method, StatusCode, Url};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use uuid::Uuid;

const MAX_PENDING: usize = 32;
const MAX_SIGNAL_EVENTS: usize = 64;
const MAX_SDP_BYTES: usize = 32 * 1024;
const MAX_CANDIDATE_BYTES: usize = 2 * 1024;
const MAX_RESPONSE_BYTES: usize = 256 * 1024;
const MAX_LEASE_RESPONSE_BYTES: usize = 4 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug)]
pub enum ConnectAdapterError {
    InvalidConfiguration,
    InvalidResponse,
    HttpStatus(StatusCode),
    Transport,
}

impl fmt::Display for ConnectAdapterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidConfiguration => "Connect adapter configuration is invalid",
            Self::InvalidResponse => "Connect adapter response is invalid",
            Self::HttpStatus(_) => "Connect adapter request was rejected",
            Self::Transport => "Connect adapter request failed",
        })
    }
}

impl std::error::Error for ConnectAdapterError {}

/// A grant-bound session that may be signaled by this registered adapter.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PendingServiceSession {
    pub session_id: Uuid,
    pub device_id: Uuid,
    pub controller_id: Uuid,
    pub adapter_id: Uuid,
    pub service_id: String,
    pub adapter_channel_signing_public_key: String,
    pub expires_at: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PendingBatch {
    items: Vec<PendingServiceSession>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SignalEvent {
    pub sequence: u64,
    pub sender: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub sdp: Option<String>,
    pub candidate: Option<String>,
    pub sdp_mid: Option<String>,
    pub sdp_mline_index: Option<u16>,
    pub created_at: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SignalBatch {
    items: Vec<SignalEvent>,
    next_cursor: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum AdapterSignal<'a> {
    Answer {
        sdp: &'a str,
    },
    IceCandidate {
        candidate: &'a str,
        sdp_mid: Option<&'a str>,
        sdp_mline_index: Option<u16>,
    },
    EndOfCandidates,
}

#[derive(Clone, Debug, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ConsumeServiceSession {
    pub session_id: Uuid,
    pub client_nonce: String,
    pub adapter_challenge: String,
    pub client_ephemeral_key: String,
    pub adapter_ephemeral_key: String,
    pub signature: String,
    pub adapter_signature: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ServiceSessionLease {
    pub session_id: Uuid,
    pub lease_expires_at: String,
}

/// mTLS-authenticated access to the private adapter endpoints.
#[derive(Clone)]
pub struct ConnectAdapterClient {
    base_url: Url,
    http: Client,
}

impl ConnectAdapterClient {
    /// Construct from PEM material. The certificate and private key are
    /// passed directly to rustls and are never included in diagnostics.
    pub fn new(
        base_url: &str,
        client_certificate_and_key_pem: &[u8],
        trusted_server_ca_pem: Option<&[u8]>,
    ) -> Result<Self, ConnectAdapterError> {
        let mut base_url =
            Url::parse(base_url).map_err(|_| ConnectAdapterError::InvalidConfiguration)?;
        if base_url.scheme() != "https"
            || base_url.host_str().is_none()
            || base_url.query().is_some()
            || base_url.fragment().is_some()
            || !base_url.username().is_empty()
            || base_url.password().is_some()
        {
            return Err(ConnectAdapterError::InvalidConfiguration);
        }
        let path = base_url.path().trim_end_matches('/').to_owned();
        base_url.set_path(&path);
        let identity = Identity::from_pem(client_certificate_and_key_pem)
            .map_err(|_| ConnectAdapterError::InvalidConfiguration)?;
        let mut builder = Client::builder()
            .identity(identity)
            .timeout(REQUEST_TIMEOUT)
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none());
        if let Some(ca_pem) = trusted_server_ca_pem {
            builder = builder.add_root_certificate(
                Certificate::from_pem(ca_pem)
                    .map_err(|_| ConnectAdapterError::InvalidConfiguration)?,
            );
        }
        let http = builder
            .build()
            .map_err(|_| ConnectAdapterError::InvalidConfiguration)?;
        Ok(Self { base_url, http })
    }

    /// Read a small bounded page of unconsumed grants assigned to this adapter.
    pub async fn pending_sessions(
        &self,
        limit: usize,
    ) -> Result<Vec<PendingServiceSession>, ConnectAdapterError> {
        if !(1..=MAX_PENDING).contains(&limit) {
            return Err(ConnectAdapterError::InvalidConfiguration);
        }
        let mut url = self.endpoint("/internal/service-sessions/pending")?;
        url.query_pairs_mut()
            .append_pair("limit", &limit.to_string());
        let batch: PendingBatch = self.get_json(url).await?;
        if batch.items.len() > limit
            || batch.items.iter().any(|session| {
                session.service_id != "ozma.controller.ui-api"
                    || session.adapter_channel_signing_public_key.len() != 44
            })
        {
            return Err(ConnectAdapterError::InvalidResponse);
        }
        Ok(batch.items)
    }

    /// Poll client SDP/ICE after the supplied event cursor.
    pub async fn read_client_signals(
        &self,
        session_id: Uuid,
        after: u64,
        wait_seconds: u8,
    ) -> Result<(Vec<SignalEvent>, u64), ConnectAdapterError> {
        if wait_seconds > 15 {
            return Err(ConnectAdapterError::InvalidConfiguration);
        }
        let mut url = self.session_signals_endpoint(session_id)?;
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("after", &after.to_string());
            query.append_pair("limit", &MAX_SIGNAL_EVENTS.to_string());
            query.append_pair("wait_seconds", &wait_seconds.to_string());
        }
        let batch: SignalBatch = self.get_json(url).await?;
        if batch.items.len() > MAX_SIGNAL_EVENTS
            || batch.items.iter().any(|event| {
                event.sender != "client"
                    || event
                        .sdp
                        .as_ref()
                        .is_some_and(|sdp| sdp.len() > MAX_SDP_BYTES)
                    || event
                        .candidate
                        .as_ref()
                        .is_some_and(|c| c.len() > MAX_CANDIDATE_BYTES)
            })
        {
            return Err(ConnectAdapterError::InvalidResponse);
        }
        Ok((batch.items, batch.next_cursor))
    }

    /// Publish a bounded adapter answer or ICE event.
    pub async fn write_signal(
        &self,
        session_id: Uuid,
        signal: &AdapterSignal<'_>,
    ) -> Result<(), ConnectAdapterError> {
        match signal {
            AdapterSignal::Answer { sdp } if sdp.is_empty() || sdp.len() > MAX_SDP_BYTES => {
                return Err(ConnectAdapterError::InvalidConfiguration)
            }
            AdapterSignal::IceCandidate { candidate, .. }
                if candidate.is_empty() || candidate.len() > MAX_CANDIDATE_BYTES =>
            {
                return Err(ConnectAdapterError::InvalidConfiguration)
            }
            _ => {}
        }
        self.http
            .post(self.session_signals_endpoint(session_id)?)
            .json(signal)
            .send()
            .await
            .map_err(|_| ConnectAdapterError::Transport)?
            .error_for_status()
            .map_err(status_error)?;
        Ok(())
    }

    /// Consume a grant after the app-layer proof and both Finished checks pass.
    pub async fn consume(
        &self,
        proof: &ConsumeServiceSession,
    ) -> Result<ServiceSessionLease, ConnectAdapterError> {
        self.post_json(
            self.endpoint("/internal/service-sessions/consume")?,
            proof,
            MAX_LEASE_RESPONSE_BYTES,
        )
        .await
    }

    /// Renew the short lease. Any error must close the DataChannel immediately.
    pub async fn renew(
        &self,
        session_id: Uuid,
    ) -> Result<ServiceSessionLease, ConnectAdapterError> {
        let url = self.endpoint(&format!("/internal/service-sessions/{session_id}/renew"))?;
        let response = self
            .http
            .request(Method::POST, url)
            .header(reqwest::header::CONTENT_LENGTH, "0")
            .send()
            .await
            .map_err(|_| ConnectAdapterError::Transport)
            .and_then(|response| response.error_for_status().map_err(status_error))?;
        read_bounded_json(response, MAX_LEASE_RESPONSE_BYTES).await
    }

    fn session_signals_endpoint(&self, session_id: Uuid) -> Result<Url, ConnectAdapterError> {
        self.endpoint(&format!("/internal/service-sessions/{session_id}/signals"))
    }

    fn endpoint(&self, path: &str) -> Result<Url, ConnectAdapterError> {
        let mut url = self.base_url.clone();
        let prefix = self.base_url.path().trim_end_matches('/');
        let full_path = format!("{prefix}{path}");
        url.set_path(&full_path);
        Ok(url)
    }

    async fn get_json<T: DeserializeOwned>(&self, url: Url) -> Result<T, ConnectAdapterError> {
        let response = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|_| ConnectAdapterError::Transport)
            .and_then(|response| response.error_for_status().map_err(status_error))?;
        read_bounded_json(response, MAX_RESPONSE_BYTES).await
    }

    async fn post_json<T: Serialize, R: DeserializeOwned>(
        &self,
        url: Url,
        body: &T,
        maximum_response_bytes: usize,
    ) -> Result<R, ConnectAdapterError> {
        let response = self
            .http
            .post(url)
            .json(body)
            .send()
            .await
            .map_err(|_| ConnectAdapterError::Transport)
            .and_then(|response| response.error_for_status().map_err(status_error))?;
        read_bounded_json(response, maximum_response_bytes).await
    }
}

async fn read_bounded_json<T: DeserializeOwned>(
    mut response: reqwest::Response,
    maximum_bytes: usize,
) -> Result<T, ConnectAdapterError> {
    if response
        .content_length()
        .is_some_and(|length| length > maximum_bytes as u64)
    {
        return Err(ConnectAdapterError::InvalidResponse);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| ConnectAdapterError::Transport)?
    {
        if body.len().saturating_add(chunk.len()) > maximum_bytes {
            return Err(ConnectAdapterError::InvalidResponse);
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| ConnectAdapterError::InvalidResponse)
}

fn status_error(error: reqwest::Error) -> ConnectAdapterError {
    error
        .status()
        .map(ConnectAdapterError::HttpStatus)
        .unwrap_or(ConnectAdapterError::Transport)
}

/// Canonical standard-base64 encoding used by Connect's transcript API.
pub fn encode_transcript_field(value: &[u8]) -> String {
    STANDARD.encode(value)
}
