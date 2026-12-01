// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Bridge client for integrating external network KVM/USB appliances
//! (`PiKVM`, `NanoKVM`, `TinyPilot`, and `uStreamer`).

use std::time::Duration;

use reqwest::{header, Client, RequestBuilder, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use thiserror::Error;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

// ── Errors ───────────────────────────────────────────────────────────────────

/// Typed errors returned by [`ExternalKvmClient`].
#[derive(Debug, Error)]
pub enum KvmBridgeError {
    /// Configuration failed validation (for example empty or non-HTTP(S) `base_url`).
    #[error("invalid KVM bridge configuration: {0}")]
    InvalidConfig(String),

    /// Failed to construct the underlying `reqwest` HTTP client.
    #[error("failed to build KVM bridge HTTP client: {0}")]
    ClientBuild(String),

    /// The requested operation is not supported by the configured KVM appliance.
    #[error("operation '{operation}' is not supported by {kind:?}")]
    Unsupported {
        kind: ExternalKvmKind,
        operation: &'static str,
    },

    /// Transport or connection failure (DNS, TCP connect refused, timeout).
    #[error("KVM endpoint {url} unreachable: {source}")]
    Unreachable {
        url: String,
        #[source]
        source: reqwest::Error,
    },

    /// The KVM appliance returned a non-2xx HTTP status.
    #[error("KVM endpoint {endpoint} returned HTTP {status}: {body}")]
    HttpStatus {
        endpoint: String,
        status: u16,
        body: String,
    },

    /// The KVM appliance returned a malformed or unreadable response body.
    #[error("invalid KVM response from {endpoint}: {reason}")]
    InvalidResponse { endpoint: String, reason: String },
}

impl KvmBridgeError {
    /// Stable machine-readable error code for controller diagnostics.
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidConfig(_) => "kvm-bridge.invalid-config",
            Self::ClientBuild(_) => "kvm-bridge.client-build",
            Self::Unsupported { .. } => "kvm-bridge.unsupported",
            Self::Unreachable { .. } => "kvm-bridge.unreachable",
            Self::HttpStatus { .. } => "kvm-bridge.http-status",
            Self::InvalidResponse { .. } => "kvm-bridge.invalid-response",
        }
    }

    /// Whether the failure indicates the remote KVM appliance could not be reached.
    pub fn is_unreachable(&self) -> bool {
        matches!(self, Self::Unreachable { .. })
    }
}

// ── Types ────────────────────────────────────────────────────────────────────

/// Supported external network KVM / video-capture appliances.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalKvmKind {
    /// PiKVM (`kvmd`) HTTP API.
    PiKvm,
    /// Sipeed NanoKVM HTTP API.
    NanoKvm,
    /// TinyPilot HTTP API.
    TinyPilot,
    /// Standalone uStreamer MJPEG/snapshot HTTP server (video-only).
    UStreamer,
}

/// ATX power button action for appliances with power control.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AtxAction {
    /// Short power button press.
    Power,
    /// Long power button press (force off).
    PowerLong,
    /// Reset button press.
    Reset,
}

impl AtxAction {
    fn as_str(self) -> &'static str {
        match self {
            Self::Power => "power",
            Self::PowerLong => "power_long",
            Self::Reset => "reset",
        }
    }
}

/// Captured framebuffer snapshot from an external KVM appliance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KvmSnapshot {
    /// Raw image payload bytes (typically JPEG or PNG).
    pub bytes: Vec<u8>,
    /// MIME content type reported by the appliance.
    pub content_type: String,
}

/// Configuration for [`ExternalKvmClient`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KvmBridgeConfig {
    /// Appliance kind determining endpoint paths and payload formats.
    pub kind: ExternalKvmKind,
    /// Base HTTP(S) URL of the appliance (e.g. `https://pikvm.local`).
    pub base_url: String,
    /// Optional username for HTTP Basic authentication.
    pub username: Option<String>,
    /// Optional password for HTTP Basic authentication.
    pub password: Option<String>,
    /// Optional bearer token for token-based authentication.
    pub token: Option<String>,
    /// Per-request timeout.
    pub timeout: Duration,
}

impl Default for KvmBridgeConfig {
    fn default() -> Self {
        Self {
            kind: ExternalKvmKind::PiKvm,
            base_url: String::new(),
            username: None,
            password: None,
            token: None,
            timeout: DEFAULT_TIMEOUT,
        }
    }
}

impl KvmBridgeConfig {
    /// Validate configuration fields without performing network I/O.
    pub fn validate(&self) -> Result<(), KvmBridgeError> {
        let trimmed = self.base_url.trim();
        if trimmed.is_empty() {
            return Err(KvmBridgeError::InvalidConfig(
                "base_url must not be empty".to_owned(),
            ));
        }

        let lower = trimmed.to_ascii_lowercase();
        let rest = if let Some(after) = lower.strip_prefix("https://") {
            after
        } else if let Some(after) = lower.strip_prefix("http://") {
            after
        } else {
            return Err(KvmBridgeError::InvalidConfig(format!(
                "base_url must use http:// or https:// scheme: {trimmed}"
            )));
        };

        if rest.trim_start_matches('/').is_empty() {
            return Err(KvmBridgeError::InvalidConfig(format!(
                "base_url is missing a host: {trimmed}"
            )));
        }

        if self.timeout.is_zero() {
            return Err(KvmBridgeError::InvalidConfig(
                "timeout must be greater than zero".to_owned(),
            ));
        }

        Ok(())
    }
}

// ── Client ───────────────────────────────────────────────────────────────────

/// Async HTTP client for controlling an external `PiKVM`, `NanoKVM`,
/// `TinyPilot`, or `uStreamer` appliance.
#[derive(Debug, Clone)]
pub struct ExternalKvmClient {
    cfg: KvmBridgeConfig,
    base_url: String,
    http: Client,
}

impl ExternalKvmClient {
    /// Validate `cfg` and construct a new [`ExternalKvmClient`].
    pub fn new(cfg: KvmBridgeConfig) -> Result<Self, KvmBridgeError> {
        cfg.validate()?;
        let base_url = cfg.base_url.trim().trim_end_matches('/').to_owned();
        let http = Client::builder()
            .timeout(cfg.timeout)
            .build()
            .map_err(|e| KvmBridgeError::ClientBuild(e.to_string()))?;

        Ok(Self {
            cfg,
            base_url,
            http,
        })
    }

    /// Return the client's configuration.
    pub fn config(&self) -> &KvmBridgeConfig {
        &self.cfg
    }

    /// Fetch a single video snapshot frame from the KVM appliance.
    pub async fn fetch_snapshot(&self) -> Result<KvmSnapshot, KvmBridgeError> {
        let path = match self.cfg.kind {
            ExternalKvmKind::PiKvm => "/api/streamer/snapshot",
            ExternalKvmKind::NanoKvm => "/api/vm/screen",
            ExternalKvmKind::TinyPilot | ExternalKvmKind::UStreamer => "/snapshot",
        };
        let url = format!("{}{path}", self.base_url);
        let resp = self
            .send_checked(self.apply_auth(self.http.get(&url)), path, &url)
            .await?;

        let content_type = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_owned();

        let bytes = resp
            .bytes()
            .await
            .map_err(|e| KvmBridgeError::InvalidResponse {
                endpoint: path.to_owned(),
                reason: e.to_string(),
            })?
            .to_vec();

        Ok(KvmSnapshot {
            bytes,
            content_type,
        })
    }

    /// Send a keyboard press (`state = true`) or release (`state = false`) event.
    pub async fn send_key(&self, key: &str, state: bool) -> Result<(), KvmBridgeError> {
        match self.cfg.kind {
            ExternalKvmKind::PiKvm => {
                let path = "/api/hid/events/send_key";
                let url = format!("{}{path}", self.base_url);
                let state_str = if state { "true" } else { "false" };
                let req = self
                    .apply_auth(self.http.post(&url))
                    .query(&[("key", key), ("state", state_str)]);
                self.send_checked(req, path, &url).await?;
                Ok(())
            }
            ExternalKvmKind::NanoKvm | ExternalKvmKind::TinyPilot => {
                let path = "/api/hid/key";
                let url = format!("{}{path}", self.base_url);
                let req = self
                    .apply_auth(self.http.post(&url))
                    .json(&json!({ "key": key, "state": state }));
                self.send_checked(req, path, &url).await?;
                Ok(())
            }
            ExternalKvmKind::UStreamer => Err(KvmBridgeError::Unsupported {
                kind: ExternalKvmKind::UStreamer,
                operation: "send_key",
            }),
        }
    }

    /// Send an absolute or relative pointer move event to `(x, y)`.
    pub async fn send_mouse_move(&self, x: i32, y: i32) -> Result<(), KvmBridgeError> {
        match self.cfg.kind {
            ExternalKvmKind::PiKvm => {
                let path = "/api/hid/events/send_mouse_move";
                let url = format!("{}{path}", self.base_url);
                let req = self
                    .apply_auth(self.http.post(&url))
                    .query(&[("to_x", x), ("to_y", y)]);
                self.send_checked(req, path, &url).await?;
                Ok(())
            }
            ExternalKvmKind::NanoKvm | ExternalKvmKind::TinyPilot => {
                let path = "/api/hid/mouse";
                let url = format!("{}{path}", self.base_url);
                let req = self
                    .apply_auth(self.http.post(&url))
                    .json(&json!({ "x": x, "y": y }));
                self.send_checked(req, path, &url).await?;
                Ok(())
            }
            ExternalKvmKind::UStreamer => Err(KvmBridgeError::Unsupported {
                kind: ExternalKvmKind::UStreamer,
                operation: "send_mouse_move",
            }),
        }
    }

    /// Trigger an ATX power or reset button click on the target host.
    pub async fn atx_click(&self, action: AtxAction) -> Result<(), KvmBridgeError> {
        match self.cfg.kind {
            ExternalKvmKind::PiKvm => {
                let path = "/api/atx/click";
                let url = format!("{}{path}", self.base_url);
                let req = self
                    .apply_auth(self.http.post(&url))
                    .query(&[("button", action.as_str())]);
                self.send_checked(req, path, &url).await?;
                Ok(())
            }
            ExternalKvmKind::NanoKvm => {
                let path = "/api/vm/power";
                let url = format!("{}{path}", self.base_url);
                let req = self
                    .apply_auth(self.http.post(&url))
                    .json(&json!({ "action": action.as_str() }));
                self.send_checked(req, path, &url).await?;
                Ok(())
            }
            kind @ (ExternalKvmKind::TinyPilot | ExternalKvmKind::UStreamer) => {
                Err(KvmBridgeError::Unsupported {
                    kind,
                    operation: "atx_click",
                })
            }
        }
    }

    fn apply_auth(&self, req: RequestBuilder) -> RequestBuilder {
        if let Some(token) = self.cfg.token.as_deref().filter(|t| !t.is_empty()) {
            req.bearer_auth(token)
        } else if let Some(user) = self.cfg.username.as_deref().filter(|u| !u.is_empty()) {
            req.basic_auth(user, self.cfg.password.as_deref())
        } else {
            req
        }
    }

    async fn send_checked(
        &self,
        req: RequestBuilder,
        endpoint: &str,
        url: &str,
    ) -> Result<reqwest::Response, KvmBridgeError> {
        let resp = req.send().await.map_err(|e| KvmBridgeError::Unreachable {
            url: url.to_owned(),
            source: e,
        })?;

        let status: StatusCode = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(KvmBridgeError::HttpStatus {
                endpoint: endpoint.to_owned(),
                status: status.as_u16(),
                body,
            });
        }

        Ok(resp)
    }
}

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;

    struct MockResponse {
        status_line: &'static str,
        content_type: &'static str,
        body: Vec<u8>,
    }

    async fn spawn_mock_kvm_server(
        responses: Vec<MockResponse>,
    ) -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::channel(16);

        tokio::spawn(async move {
            for resp in responses {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = vec![0u8; 8192];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                let _ = tx.send(req).await;

                let header = format!(
                    "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    resp.status_line,
                    resp.content_type,
                    resp.body.len()
                );
                let _ = socket.write_all(header.as_bytes()).await;
                let _ = socket.write_all(&resp.body).await;
                let _ = socket.shutdown().await;
            }
        });

        (format!("http://{addr}"), rx)
    }

    fn ok_json(body: &[u8]) -> MockResponse {
        MockResponse {
            status_line: "200 OK",
            content_type: "application/json",
            body: body.to_vec(),
        }
    }

    #[test]
    fn invalid_config_urls_are_rejected() {
        for bad in ["", "   ", "ftp://kvm.local", "kvm.local", "https://"] {
            let cfg = KvmBridgeConfig {
                base_url: bad.to_owned(),
                ..Default::default()
            };
            let err = ExternalKvmClient::new(cfg).unwrap_err();
            assert!(
                matches!(err, KvmBridgeError::InvalidConfig(_)),
                "expected InvalidConfig for {bad:?}, got {err:?}"
            );
            assert_eq!(err.code(), "kvm-bridge.invalid-config");
        }
    }

    #[tokio::test]
    async fn pikvm_snapshot_hid_and_atx() {
        let fake_jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
        let (base_url, mut requests) = spawn_mock_kvm_server(vec![
            MockResponse {
                status_line: "200 OK",
                content_type: "image/jpeg",
                body: fake_jpeg.clone(),
            },
            ok_json(br#"{"ok":true}"#),
            ok_json(br#"{"ok":true}"#),
            ok_json(br#"{"ok":true}"#),
        ])
        .await;

        let client = ExternalKvmClient::new(KvmBridgeConfig {
            kind: ExternalKvmKind::PiKvm,
            base_url,
            token: Some("pikvm-secret".to_owned()),
            ..Default::default()
        })
        .unwrap();

        let snap = client.fetch_snapshot().await.unwrap();
        assert_eq!(snap.bytes, fake_jpeg);
        assert_eq!(snap.content_type, "image/jpeg");
        let req1 = requests.recv().await.unwrap();
        assert!(req1.starts_with("GET /api/streamer/snapshot HTTP/1.1"));
        assert!(
            req1.contains("authorization: Bearer pikvm-secret")
                || req1.contains("Authorization: Bearer pikvm-secret")
        );

        client.send_key("KeyA", true).await.unwrap();
        let req2 = requests.recv().await.unwrap();
        assert!(req2.starts_with("POST /api/hid/events/send_key?key=KeyA&state=true HTTP/1.1"));

        client.send_mouse_move(120, -45).await.unwrap();
        let req3 = requests.recv().await.unwrap();
        assert!(req3.starts_with("POST /api/hid/events/send_mouse_move?to_x=120&to_y=-45 HTTP/1.1"));

        client.atx_click(AtxAction::PowerLong).await.unwrap();
        let req4 = requests.recv().await.unwrap();
        assert!(req4.starts_with("POST /api/atx/click?button=power_long HTTP/1.1"));
    }

    #[tokio::test]
    async fn nanokvm_snapshot_and_hid() {
        let fake_png = vec![0x89, 0x50, 0x4E, 0x47];
        let (base_url, mut requests) = spawn_mock_kvm_server(vec![
            MockResponse {
                status_line: "200 OK",
                content_type: "image/png",
                body: fake_png.clone(),
            },
            ok_json(br#"{"code":0}"#),
            ok_json(br#"{"code":0}"#),
            ok_json(br#"{"code":0}"#),
        ])
        .await;

        let client = ExternalKvmClient::new(KvmBridgeConfig {
            kind: ExternalKvmKind::NanoKvm,
            base_url,
            username: Some("admin".to_owned()),
            password: Some("admin".to_owned()),
            ..Default::default()
        })
        .unwrap();

        let snap = client.fetch_snapshot().await.unwrap();
        assert_eq!(snap.bytes, fake_png);
        assert_eq!(snap.content_type, "image/png");
        let req1 = requests.recv().await.unwrap();
        assert!(req1.starts_with("GET /api/vm/screen HTTP/1.1"));

        client.send_key("Enter", false).await.unwrap();
        let req2 = requests.recv().await.unwrap();
        assert!(req2.starts_with("POST /api/hid/key HTTP/1.1"));
        assert!(req2.contains(r#""key":"Enter""#));
        assert!(req2.contains(r#""state":false"#));

        client.send_mouse_move(640, 360).await.unwrap();
        let req3 = requests.recv().await.unwrap();
        assert!(req3.starts_with("POST /api/hid/mouse HTTP/1.1"));
        assert!(req3.contains(r#""x":640"#));
        assert!(req3.contains(r#""y":360"#));

        client.atx_click(AtxAction::Reset).await.unwrap();
        let req4 = requests.recv().await.unwrap();
        assert!(req4.starts_with("POST /api/vm/power HTTP/1.1"));
        assert!(req4.contains(r#""action":"reset""#));
    }

    #[tokio::test]
    async fn ustreamer_snapshot_succeeds_and_hid_is_unsupported() {
        let frame = vec![0xFF, 0xD8, 0xFF, 0xD9];
        let (base_url, mut requests) = spawn_mock_kvm_server(vec![MockResponse {
            status_line: "200 OK",
            content_type: "image/jpeg",
            body: frame.clone(),
        }])
        .await;

        let client = ExternalKvmClient::new(KvmBridgeConfig {
            kind: ExternalKvmKind::UStreamer,
            base_url,
            ..Default::default()
        })
        .unwrap();

        let snap = client.fetch_snapshot().await.unwrap();
        assert_eq!(snap.bytes, frame);
        let req = requests.recv().await.unwrap();
        assert!(req.starts_with("GET /snapshot HTTP/1.1"));

        let key_err = client.send_key("Space", true).await.unwrap_err();
        assert!(matches!(
            key_err,
            KvmBridgeError::Unsupported {
                kind: ExternalKvmKind::UStreamer,
                operation: "send_key"
            }
        ));
        assert_eq!(key_err.code(), "kvm-bridge.unsupported");

        let mouse_err = client.send_mouse_move(10, 20).await.unwrap_err();
        assert!(matches!(
            mouse_err,
            KvmBridgeError::Unsupported {
                kind: ExternalKvmKind::UStreamer,
                operation: "send_mouse_move"
            }
        ));

        let atx_err = client.atx_click(AtxAction::Power).await.unwrap_err();
        assert!(matches!(
            atx_err,
            KvmBridgeError::Unsupported {
                kind: ExternalKvmKind::UStreamer,
                operation: "atx_click"
            }
        ));
    }

    #[tokio::test]
    async fn non_2xx_and_unreachable_return_typed_errors() {
        let (base_url, _requests) = spawn_mock_kvm_server(vec![MockResponse {
            status_line: "502 Bad Gateway",
            content_type: "text/plain",
            body: b"upstream down".to_vec(),
        }])
        .await;

        let client = ExternalKvmClient::new(KvmBridgeConfig {
            kind: ExternalKvmKind::TinyPilot,
            base_url,
            ..Default::default()
        })
        .unwrap();

        let status_err = client.fetch_snapshot().await.unwrap_err();
        assert!(matches!(
            status_err,
            KvmBridgeError::HttpStatus { status: 502, .. }
        ));
        assert_eq!(status_err.code(), "kvm-bridge.http-status");

        // Bind and immediately drop a TcpListener so the port is guaranteed unused.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let unused_addr = listener.local_addr().unwrap();
        drop(listener);

        let unreachable_client = ExternalKvmClient::new(KvmBridgeConfig {
            kind: ExternalKvmKind::PiKvm,
            base_url: format!("http://{unused_addr}"),
            timeout: Duration::from_secs(2),
            ..Default::default()
        })
        .unwrap();

        let err = unreachable_client.fetch_snapshot().await.unwrap_err();
        assert!(err.is_unreachable(), "expected unreachable, got {err:?}");
        assert_eq!(err.code(), "kvm-bridge.unreachable");
    }
}
