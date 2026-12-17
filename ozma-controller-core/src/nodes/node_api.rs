// SPDX-License-Identifier: AGPL-3.0-only
//! Core → node HTTP calls (`_node_api_url`, `_proxy_node_response`).
//!
//! The core builds node URLs only from the registered host and API port and
//! adds the node bearer itself, so tokens never leave the core.

use std::net::IpAddr;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;

use super::registry::NodeError;

#[derive(Debug, Clone)]
pub struct NodeHttpRequest {
    pub url: String,
    pub method: String,
    pub bearer: Option<String>,
    pub json: Option<Value>,
    pub timeout: Duration,
}

/// Status and decoded body (JSON, else text as a JSON string).
#[derive(Debug, Clone, PartialEq)]
pub struct NodeHttpResponse {
    pub status: u16,
    pub body: Value,
}

#[derive(Debug, thiserror::Error)]
#[error("Node unreachable: {0}")]
pub struct NodeHttpError(pub String);

#[async_trait]
pub trait NodeHttp: Send + Sync {
    async fn send(&self, req: NodeHttpRequest) -> Result<NodeHttpResponse, NodeHttpError>;
}

/// [`NodeHttp`] over reqwest. No redirects, no proxy from the environment.
pub struct ReqwestNodeHttp {
    client: reqwest::Client,
}

impl ReqwestNodeHttp {
    pub fn new() -> Result<Self, NodeHttpError> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .map_err(|e| NodeHttpError(e.to_string()))?;
        Ok(ReqwestNodeHttp { client })
    }
}

#[async_trait]
impl NodeHttp for ReqwestNodeHttp {
    async fn send(&self, req: NodeHttpRequest) -> Result<NodeHttpResponse, NodeHttpError> {
        let method = reqwest::Method::from_bytes(req.method.as_bytes()).map_err(|e| NodeHttpError(e.to_string()))?;
        let mut b = self.client.request(method, &req.url).timeout(req.timeout);
        if let Some(t) = &req.bearer {
            b = b.bearer_auth(t);
        }
        if let Some(j) = &req.json {
            b = b.json(j);
        }
        let resp = b.send().await.map_err(|e| NodeHttpError(e.to_string()))?;
        let status = resp.status().as_u16();
        let bytes = resp.bytes().await.map_err(|e| NodeHttpError(e.to_string()))?;
        let body = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
        Ok(NodeHttpResponse { status, body })
    }
}

fn unavailable(detail: &str) -> NodeError {
    NodeError::detail(503, detail)
}

/// `_node_api_url`: `http://host:port/path` from a node authority, or a
/// typed 503. IPv6 literals are bracketed; scoped IPv6 and malformed hosts
/// fail closed; host data is never parsed as a URL.
pub fn node_api_url(host: &str, port: Option<i64>, path: &str) -> Result<String, NodeError> {
    let port = port.filter(|p| (1..=65535).contains(p)).ok_or_else(|| unavailable("Node has no valid HTTP API port"))?;
    if host.is_empty() || host != host.trim() || host.chars().any(|c| "/\\?#@%\r\n\t ".contains(c)) {
        return Err(unavailable("Node has an invalid HTTP API host"));
    }
    let authority = match host.parse::<IpAddr>() {
        Ok(IpAddr::V6(_)) => format!("[{host}]"),
        Ok(IpAddr::V4(_)) => host.to_string(),
        Err(_) => {
            if host.chars().all(|c| c.is_ascii_digit() || c == '.') {
                return Err(unavailable("Node has an invalid HTTP API host"));
            }
            let labels: Vec<&str> = host.trim_end_matches('.').split('.').collect();
            let label_ok = |l: &&str| {
                let b = l.as_bytes();
                !b.is_empty()
                    && b.len() <= 63
                    && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'-')
                    && b[0] != b'-'
                    && b[b.len() - 1] != b'-'
            };
            if host.len() > 253 || !labels.iter().all(label_ok) {
                return Err(unavailable("Node has an invalid HTTP API host"));
            }
            host.to_string()
        }
    };
    if !path.starts_with('/') || path.contains('\r') || path.contains('\n') {
        return Err(NodeError::detail(500, "Invalid internal node API path"));
    }
    Ok(format!("http://{authority}:{port}{path}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_are_built_from_validated_authorities() {
        assert_eq!(node_api_url("192.0.2.1", Some(7382), "/x").unwrap(), "http://192.0.2.1:7382/x");
        assert_eq!(node_api_url("::1", Some(80), "/x").unwrap(), "http://[::1]:80/x");
        assert_eq!(node_api_url("node.local", Some(80), "/x").unwrap(), "http://node.local:80/x");
        assert_eq!(node_api_url("h", None, "/x").unwrap_err().status, 503);
        assert_eq!(node_api_url("h", Some(70000), "/x").unwrap_err().status, 503);
        for bad in ["a/b", "fe80::1%eth0", "1.2.3", "", " h", "-bad", "user@h"] {
            assert_eq!(node_api_url(bad, Some(80), "/x").unwrap_err().status, 503, "{bad}");
        }
    }
}
