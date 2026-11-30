// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Direct Chrome DevTools Protocol (CDP) WebSocket [`SceneProvider`].
//!
//! Connects directly to a Chromium/Chrome remote debugging endpoint (either an
//! HTTP debugging URL such as `http://127.0.0.1:9222` or a direct `ws://`
//! target URL), issues `DOMSnapshot.captureSnapshot`, and converts the
//! resulting layout tree into a [`PhysicalScene`].

use std::time::Duration;

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use ozma_display_ir::scene::{PhysicalScene, Rect};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::{protocol::WebSocketConfig, Message};

use crate::ui_scene::SceneProvider;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(3);
const CDP_REQUEST_ID: u64 = 1;
const MAX_CDP_TARGET_LIST_BYTES: usize = 256 * 1024;
const MAX_CDP_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

/// [`SceneProvider`] backed by a live Chrome DevTools Protocol endpoint.
#[derive(Clone)]
pub struct CdpSceneProvider {
    endpoint: String,
    viewport: Rect,
    client: reqwest::Client,
    timeout: Duration,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CdpTargetInfo {
    #[serde(rename = "type")]
    target_type: Option<String>,
    web_socket_debugger_url: Option<String>,
}

impl CdpSceneProvider {
    /// Creates a new CDP provider targeting `endpoint` (either an HTTP
    /// debugging base URL like `http://127.0.0.1:9222` or a direct `ws://`
    /// target URL) with the given `viewport` bounds.
    pub fn new(endpoint: impl Into<String>, viewport: Rect) -> Self {
        let client = reqwest::Client::builder()
            .timeout(DEFAULT_TIMEOUT)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            endpoint: endpoint.into(),
            viewport,
            client,
            timeout: DEFAULT_TIMEOUT,
        }
    }

    /// Overrides the request/WebSocket timeout used when talking to Chrome.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        if let Ok(client) = reqwest::Client::builder().timeout(timeout).build() {
            self.client = client;
        }
        self
    }

    /// Resolves the WebSocket debugger URL from `self.endpoint`.
    async fn resolve_ws_url(&self) -> Option<String> {
        let trimmed = self.endpoint.trim();
        if trimmed.starts_with("ws://") || trimmed.starts_with("wss://") {
            return Some(trimmed.to_string());
        }

        let list_url = format!("{}/json/list", trimmed.trim_end_matches('/'));
        let resp = match self.client.get(&list_url).send().await {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                tracing::debug!(status = %r.status(), "CDP /json/list returned non-success");
                return None;
            }
            Err(_) => {
                tracing::debug!("CDP /json/list unreachable");
                return None;
            }
        };

        if resp
            .content_length()
            .and_then(|len| usize::try_from(len).ok())
            .is_some_and(|len| len > MAX_CDP_TARGET_LIST_BYTES)
        {
            tracing::debug!(
                limit_bytes = MAX_CDP_TARGET_LIST_BYTES,
                "CDP target list exceeded the response size limit"
            );
            return None;
        }

        let mut body = Vec::new();
        let mut chunks = resp.bytes_stream();
        while let Some(chunk) = chunks.next().await {
            let Ok(chunk) = chunk else {
                tracing::debug!("CDP target list read failed");
                return None;
            };
            if body.len().saturating_add(chunk.len()) > MAX_CDP_TARGET_LIST_BYTES {
                tracing::debug!(
                    limit_bytes = MAX_CDP_TARGET_LIST_BYTES,
                    "CDP target list exceeded the response size limit"
                );
                return None;
            }
            body.extend_from_slice(&chunk);
        }

        let targets: Vec<CdpTargetInfo> = match serde_json::from_slice(&body) {
            Ok(t) => t,
            Err(_) => {
                tracing::debug!("CDP /json/list invalid JSON");
                return None;
            }
        };

        select_ws_target_url(&targets)
    }

    /// Connects to `ws_url`, sends `DOMSnapshot.captureSnapshot`, and awaits
    /// the matching JSON-RPC response.
    async fn capture_via_ws(&self, ws_url: &str) -> Option<PhysicalScene> {
        let (mut ws, _) = match tokio::time::timeout(
            self.timeout,
            tokio_tungstenite::connect_async_with_config(
                ws_url,
                Some(WebSocketConfig {
                    max_message_size: Some(MAX_CDP_RESPONSE_BYTES),
                    max_frame_size: Some(MAX_CDP_RESPONSE_BYTES),
                    ..WebSocketConfig::default()
                }),
                false,
            ),
        )
        .await
        {
            Ok(Ok(conn)) => conn,
            Ok(Err(_)) => {
                tracing::debug!("CDP WebSocket connect failed");
                return None;
            }
            Err(_) => {
                tracing::debug!("CDP WebSocket connect timed out");
                return None;
            }
        };

        let request = json!({
            "id": CDP_REQUEST_ID,
            "method": "DOMSnapshot.captureSnapshot",
            "params": {
                "computedStyles": [],
                "includePaintOrder": true,
                "includeDOMRects": true
            }
        });

        if tokio::time::timeout(
            self.timeout,
            ws.send(Message::Text(request.to_string().into())),
        )
        .await
        .unwrap_or_else(|_| Err(tokio_tungstenite::tungstenite::Error::AlreadyClosed))
        .is_err()
        {
            tracing::debug!("CDP WebSocket send failed");
            return None;
        }

        let result_val = tokio::time::timeout(self.timeout, async {
            while let Some(msg) = ws.next().await {
                let msg = match msg {
                    Ok(m) => m,
                    Err(_) => {
                        tracing::debug!("CDP WebSocket read error");
                        return None;
                    }
                };

                let text = match msg {
                    Message::Text(t) => t,
                    Message::Close(_) => return None,
                    _ => continue,
                };
                if text.len() > MAX_CDP_RESPONSE_BYTES {
                    tracing::debug!(
                        limit_bytes = MAX_CDP_RESPONSE_BYTES,
                        "CDP response exceeded the snapshot size limit"
                    );
                    return None;
                }

                let Ok(val) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                if val.get("id").and_then(|v| v.as_u64()) != Some(CDP_REQUEST_ID) {
                    continue;
                }
                if val.get("error").is_some() {
                    tracing::debug!("CDP DOMSnapshot.captureSnapshot returned an error");
                    return None;
                }
                return val.get("result").cloned();
            }
            None
        })
        .await
        .ok()
        .flatten()?;

        let _ = ws.close(None).await;
        PhysicalScene::from_cdp_dom_snapshot(&result_val, self.viewport)
    }
}

fn select_ws_target_url(targets: &[CdpTargetInfo]) -> Option<String> {
    targets
        .iter()
        .find(|t| {
            t.target_type.as_deref() == Some("page")
                && t.web_socket_debugger_url
                    .as_deref()
                    .is_some_and(|u| !u.is_empty())
        })
        .or_else(|| {
            targets.iter().find(|t| {
                t.web_socket_debugger_url
                    .as_deref()
                    .is_some_and(|u| !u.is_empty())
            })
        })
        .and_then(|t| t.web_socket_debugger_url.clone())
}

#[async_trait]
impl SceneProvider for CdpSceneProvider {
    async fn capture_scene(&self, _console: Option<&str>) -> Option<PhysicalScene> {
        let ws_url = self.resolve_ws_url().await?;
        self.capture_via_ws(&ws_url).await
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use ozma_display_ir::scene::{NodeRole, NodeSource};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn sample_dom_snapshot() -> Value {
        json!({
            "strings": [
                "DIV", "BUTTON", "INPUT",
                "aria-label", "Submit", "placeholder", "Search..."
            ],
            "documents": [{
                "nodes": {
                    "nodeName": [0, 1, 2],
                    "attributes": [
                        [],
                        [3, 4],
                        [5, 6]
                    ]
                },
                "layout": {
                    "nodeIndex": [0, 1, 2],
                    "bounds": [
                        [0.0, 0.0, 1280.0, 720.0],
                        [200.0, 200.0, 100.0, 40.0],
                        [20.0, 20.0, 240.0, 32.0]
                    ],
                    "paintOrders": [1, 2, 3],
                    "text": [-1, -1, -1]
                }
            }]
        })
    }

    async fn spawn_mock_cdp_ws_server(response_payload: Value, send_event_first: bool) -> String {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock CDP ws listener");
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept ws");
            let mut ws = tokio_tungstenite::accept_async(stream)
                .await
                .expect("ws handshake");

            if let Some(Ok(Message::Text(req_text))) = ws.next().await {
                let req: Value = serde_json::from_str(&req_text).expect("valid CDP request JSON");
                assert_eq!(req["method"], "DOMSnapshot.captureSnapshot");
                assert_eq!(req["params"]["computedStyles"], json!([]));
                assert_eq!(req["params"]["includePaintOrder"], json!(true));
                assert_eq!(req["params"]["includeDOMRects"], json!(true));

                if send_event_first {
                    let event = json!({
                        "method": "Page.loadEventFired",
                        "params": { "timestamp": 123.45 }
                    });
                    ws.send(Message::Text(event.to_string().into()))
                        .await
                        .expect("send event");
                }

                let mut resp = response_payload;
                resp["id"] = req["id"].clone();
                ws.send(Message::Text(resp.to_string().into()))
                    .await
                    .expect("send response");
            }
            let _ = ws.close(None).await;
        });

        format!("ws://{addr}/devtools/page/TEST1")
    }

    #[tokio::test]
    async fn capture_scene_via_direct_ws_parses_dom_snapshot() {
        let ws_url =
            spawn_mock_cdp_ws_server(json!({ "result": sample_dom_snapshot() }), true).await;

        let provider = CdpSceneProvider::new(ws_url, Rect::new(0, 0, 1280, 720));
        let scene = provider
            .capture_scene(None)
            .await
            .expect("expected PhysicalScene from mock CDP server");

        assert_eq!(scene.viewport, Rect::new(0, 0, 1280, 720));
        assert_eq!(scene.nodes.len(), 2);
        assert!(scene
            .nodes
            .iter()
            .all(|n| n.source == NodeSource::DomSnapshot));
        assert_eq!(scene.nodes[0].role, NodeRole::Button);
        assert_eq!(scene.nodes[0].label.as_deref(), Some("Submit"));
        assert_eq!(scene.nodes[1].role, NodeRole::Input);
        assert_eq!(scene.nodes[1].label.as_deref(), Some("Search..."));
    }

    #[tokio::test]
    async fn capture_scene_discovers_page_target_via_json_list() {
        let ws_url =
            spawn_mock_cdp_ws_server(json!({ "result": sample_dom_snapshot() }), false).await;

        let http_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock HTTP /json/list");
        let http_addr = http_listener.local_addr().unwrap();

        let targets_json = json!([
            {
                "type": "service_worker",
                "webSocketDebuggerUrl": "ws://127.0.0.1:1/ignored"
            },
            {
                "type": "page",
                "title": "Ozma Test",
                "webSocketDebuggerUrl": ws_url
            }
        ])
        .to_string();

        tokio::spawn(async move {
            if let Ok((mut sock, _)) = http_listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    targets_json.len(),
                    targets_json
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let provider =
            CdpSceneProvider::new(format!("http://{http_addr}"), Rect::new(0, 0, 1280, 720));
        let scene = provider
            .capture_scene(None)
            .await
            .expect("expected PhysicalScene via /json/list discovery");

        assert_eq!(scene.nodes.len(), 2);
        assert_eq!(scene.nodes[0].source, NodeSource::DomSnapshot);
    }

    #[tokio::test]
    async fn capture_scene_returns_none_when_cdp_error_returned() {
        let ws_url = spawn_mock_cdp_ws_server(
            json!({ "error": { "code": -32000, "message": "snapshot failed" } }),
            false,
        )
        .await;

        let provider = CdpSceneProvider::new(ws_url, Rect::new(0, 0, 1280, 720));
        assert!(provider.capture_scene(None).await.is_none());
    }

    #[tokio::test]
    async fn capture_scene_returns_none_when_chrome_unreachable() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let unused_addr = listener.local_addr().unwrap();
        drop(listener);

        let http_provider =
            CdpSceneProvider::new(format!("http://{unused_addr}"), Rect::new(0, 0, 1280, 720))
                .with_timeout(Duration::from_millis(250));
        assert!(http_provider.capture_scene(None).await.is_none());

        let ws_provider = CdpSceneProvider::new(
            format!("ws://{unused_addr}/devtools/page/NONE"),
            Rect::new(0, 0, 1280, 720),
        )
        .with_timeout(Duration::from_millis(250));
        assert!(ws_provider.capture_scene(None).await.is_none());
    }
}
