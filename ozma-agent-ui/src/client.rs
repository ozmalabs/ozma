//! HTTP client for the local `ozma-agent` API.

use std::time::Duration;

use futures_util::StreamExt;
use reqwest::{Client, RequestBuilder, StatusCode};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Errors returned by [`OzmaClient`].
#[derive(Debug, Error)]
pub enum ClientError {
    /// Transport or connection failure.
    #[error("http request failed: {0}")]
    Transport(#[from] reqwest::Error),

    /// Agent returned a non-success HTTP status code.
    #[error("agent returned HTTP {status}: {body}")]
    HttpStatus {
        /// HTTP status code.
        status: StatusCode,
        /// Response body text (if any).
        body: String,
    },

    /// Failed to decode JSON response.
    #[error("failed to decode response JSON: {0}")]
    Decode(#[from] serde_json::Error),
}

const MAX_RESPONSE_BODY_BYTES: usize = 1024 * 1024;
const RESPONSE_TRUNCATION_MARKER: &str = " [response body truncated]";

/// Status response from `GET /api/v1/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentStatus {
    /// Status string reported by the agent (e.g. `"running"`, `"paused"`).
    pub status: String,
    /// Agent version string.
    pub version: String,
    /// Whether the agent is currently paused.
    #[serde(default)]
    pub paused: bool,
    /// Optional node identifier.
    #[serde(default)]
    pub node_id: Option<String>,
    /// Optional count of pending approvals reported in status.
    #[serde(default)]
    pub pending_approvals: usize,
}

impl AgentStatus {
    /// Returns `true` if the agent reports itself as paused.
    pub fn is_paused(&self) -> bool {
        self.paused || self.status.eq_ignore_ascii_case("paused")
    }
}

/// A pending approval request from `GET /api/v1/approvals/pending`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    /// Unique approval request identifier.
    pub id: String,
    /// Peer or user requesting access.
    #[serde(default)]
    pub requester: String,
    /// Requested action (e.g. `"remote_input"`, `"clipboard"`, `"session"`).
    #[serde(default)]
    pub action: String,
    /// Human-readable summary or scope of the request.
    #[serde(default)]
    pub description: String,
    /// Optional requested duration in seconds.
    #[serde(default)]
    pub duration_secs: Option<u64>,
    /// Optional ISO-8601 creation timestamp.
    #[serde(default)]
    pub created_at: Option<String>,
}

/// Wrapper supporting either a bare JSON array or `{"approvals": [...]}`.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum ApprovalsPayload {
    List(Vec<ApprovalRequest>),
    Wrapped { approvals: Vec<ApprovalRequest> },
}

/// Request body sent for approval decisions.
#[derive(Debug, Serialize, Deserialize)]
pub struct ApprovalDecisionBody {
    /// Decision kind: `"approve"`, `"deny"`, or `"always_allow"`.
    pub decision: String,
    /// Optional reason (primarily for `"deny"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Response returned by approval and pause/resume endpoints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionAck {
    /// Whether the operation succeeded.
    #[serde(default = "default_true")]
    pub ok: bool,
    /// Optional updated status string.
    #[serde(default)]
    pub status: Option<String>,
    /// Optional human-readable message.
    #[serde(default)]
    pub message: Option<String>,
}

fn default_true() -> bool {
    true
}

/// Async HTTP client for communicating with the local `ozma-agent` API.
#[derive(Debug, Clone)]
pub struct OzmaClient {
    base_url: String,
    bearer_token: Option<String>,
    http: Client,
}

impl OzmaClient {
    /// Create a new client targeting `base_url` with an optional bearer token.
    pub fn new(base_url: impl Into<String>, bearer_token: Option<String>) -> Self {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        let bearer_token = bearer_token.filter(|t| !t.trim().is_empty());
        let http = Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap_or_else(|_| Client::new());

        Self {
            base_url,
            bearer_token,
            http,
        }
    }

    /// Base URL of the target agent API (without trailing slash).
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Configured bearer token, if any.
    pub fn bearer_token(&self) -> Option<&str> {
        self.bearer_token.as_deref()
    }

    fn endpoint(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    fn with_auth(&self, req: RequestBuilder) -> RequestBuilder {
        match &self.bearer_token {
            Some(token) => req.bearer_auth(token),
            None => req,
        }
    }

    async fn send_json<T: for<'de> Deserialize<'de>>(
        &self,
        req: RequestBuilder,
    ) -> Result<T, ClientError> {
        let resp = self.with_auth(req).send().await?;
        let status = resp.status();
        let text = bounded_response_text(resp).await?;
        if !status.is_success() {
            return Err(ClientError::HttpStatus { status, body: text });
        }
        if text.trim().is_empty() {
            return Ok(serde_json::from_str("{}")?);
        }
        Ok(serde_json::from_str(&text)?)
    }

    /// Check `GET /healthz`.
    pub async fn healthz(&self) -> Result<(), ClientError> {
        let resp = self
            .with_auth(self.http.get(self.endpoint("/healthz")))
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            let body = bounded_response_text(resp).await.unwrap_or_default();
            return Err(ClientError::HttpStatus { status, body });
        }
        Ok(())
    }

    /// Fetch agent status from `GET /api/v1/status`.
    pub async fn get_status(&self) -> Result<AgentStatus, ClientError> {
        let req = self.http.get(self.endpoint("/api/v1/status"));
        self.send_json(req).await
    }

    /// Fetch pending approval requests from `GET /api/v1/approvals/pending`.
    pub async fn pending_approvals(&self) -> Result<Vec<ApprovalRequest>, ClientError> {
        let req = self.http.get(self.endpoint("/api/v1/approvals/pending"));
        let payload: ApprovalsPayload = self.send_json(req).await?;
        Ok(match payload {
            ApprovalsPayload::List(items) => items,
            ApprovalsPayload::Wrapped { approvals } => approvals,
        })
    }

    /// Approve a pending request via `POST /api/v1/approvals/{id}/approve`.
    pub async fn approve(&self, id: &str) -> Result<ActionAck, ClientError> {
        let path = format!("/api/v1/approvals/{id}/approve");
        let body = ApprovalDecisionBody {
            decision: "approve".to_string(),
            reason: None,
        };
        let req = self.http.post(self.endpoint(&path)).json(&body);
        self.send_json(req).await
    }

    /// Deny a pending request via `POST /api/v1/approvals/{id}/deny`.
    pub async fn deny(&self, id: &str, reason: Option<&str>) -> Result<ActionAck, ClientError> {
        let path = format!("/api/v1/approvals/{id}/deny");
        let body = ApprovalDecisionBody {
            decision: "deny".to_string(),
            reason: reason.map(ToOwned::to_owned),
        };
        let req = self.http.post(self.endpoint(&path)).json(&body);
        self.send_json(req).await
    }

    /// Always-allow a pending request via `POST /api/v1/approvals/{id}/always-allow`.
    pub async fn always_allow(&self, id: &str) -> Result<ActionAck, ClientError> {
        let path = format!("/api/v1/approvals/{id}/always-allow");
        let body = ApprovalDecisionBody {
            decision: "always_allow".to_string(),
            reason: None,
        };
        let req = self.http.post(self.endpoint(&path)).json(&body);
        self.send_json(req).await
    }

    /// Pause the agent via `POST /api/v1/pause`.
    pub async fn pause(&self) -> Result<ActionAck, ClientError> {
        let req = self.http.post(self.endpoint("/api/v1/pause"));
        self.send_json(req).await
    }

    /// Resume the agent via `POST /api/v1/resume`.
    pub async fn resume(&self) -> Result<ActionAck, ClientError> {
        let req = self.http.post(self.endpoint("/api/v1/resume"));
        self.send_json(req).await
    }
}

async fn bounded_response_text(response: reqwest::Response) -> Result<String, ClientError> {
    let mut bytes = Vec::with_capacity(MAX_RESPONSE_BODY_BYTES.min(4096));
    let mut truncated = response
        .content_length()
        .is_some_and(|length| length > MAX_RESPONSE_BODY_BYTES as u64);
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        let remaining = MAX_RESPONSE_BODY_BYTES.saturating_sub(bytes.len());
        if chunk.len() > remaining {
            bytes.extend_from_slice(&chunk[..remaining]);
            truncated = true;
            break;
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(render_bounded_response(&bytes, truncated))
}

fn render_bounded_response(bytes: &[u8], truncated: bool) -> String {
    let mut text = String::from_utf8_lossy(bytes).into_owned();
    if truncated {
        text.push_str(RESPONSE_TRUNCATION_MARKER);
    }
    text
}

#[cfg(test)]
mod bounded_response_tests {
    use super::{render_bounded_response, MAX_RESPONSE_BODY_BYTES, RESPONSE_TRUNCATION_MARKER};

    #[test]
    fn bounded_response_marker_is_added_without_exceeding_cap() {
        let rendered = render_bounded_response(&vec![b'x'; MAX_RESPONSE_BODY_BYTES], true);
        assert!(rendered.ends_with(RESPONSE_TRUNCATION_MARKER));
        assert_eq!(
            rendered.len(),
            MAX_RESPONSE_BODY_BYTES + RESPONSE_TRUNCATION_MARKER.len()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims_trailing_slash_and_blank_token() {
        let client = OzmaClient::new("http://127.0.0.1:7381///", Some("  ".to_string()));
        assert_eq!(client.base_url(), "http://127.0.0.1:7381");
        assert_eq!(client.bearer_token(), None);
        assert_eq!(
            client.endpoint("/api/v1/status"),
            "http://127.0.0.1:7381/api/v1/status"
        );
    }

    #[test]
    fn status_paused_detection() {
        let running = AgentStatus {
            status: "running".to_string(),
            version: "0.1.0".to_string(),
            paused: false,
            node_id: None,
            pending_approvals: 0,
        };
        assert!(!running.is_paused());

        let paused_by_flag = AgentStatus {
            paused: true,
            ..running.clone()
        };
        assert!(paused_by_flag.is_paused());

        let paused_by_str = AgentStatus {
            status: "Paused".to_string(),
            ..running
        };
        assert!(paused_by_str.is_paused());
    }

    #[test]
    fn approvals_payload_deserializes_both_shapes() {
        let array_json = r#"[{"id":"a1","requester":"peer-1","action":"remote_input"}]"#;
        let wrapped_json = r#"{"approvals":[{"id":"a2","requester":"peer-2","action":"session"}]}"#;

        let p1: ApprovalsPayload = serde_json::from_str(array_json).unwrap();
        let p2: ApprovalsPayload = serde_json::from_str(wrapped_json).unwrap();

        match p1 {
            ApprovalsPayload::List(v) => assert_eq!(v[0].id, "a1"),
            _ => panic!("expected list"),
        }
        match p2 {
            ApprovalsPayload::Wrapped { approvals } => assert_eq!(approvals[0].id, "a2"),
            _ => panic!("expected wrapped"),
        }
    }
}
