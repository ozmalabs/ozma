use crate::error::{OzflowError, Result};
use crate::host::SsrfGuard;
use crate::model::{Items, NodeResult};
use crate::node::{NodeContext, NodeType, ParamField, ParamSchema, ParamType};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

pub const PINNED_OZMA_CONTRACT_VERSION: &str = "1.0";
pub const PINNED_OZAGIA_CONTRACT_VERSION: &str = "1.0";

/// Configuration for probing and calling an `ozma` controller peer (R5).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerOzmaConfig {
    pub base_url: String,
    pub auth_token: Option<String>,
    pub expected_version: String,
}

impl PeerOzmaConfig {
    pub fn new(base_url: impl Into<String>, auth_token: Option<String>) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            auth_token,
            expected_version: PINNED_OZMA_CONTRACT_VERSION.to_string(),
        }
    }
}

/// Configuration for probing and calling an `ozagia` daemon peer (R5).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerOzagiaConfig {
    pub base_url: String,
    pub expected_version: String,
    pub pinned_operations: Vec<String>,
}

impl PeerOzagiaConfig {
    pub fn new(base_url: impl Into<String>, pinned_operations: Vec<String>) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            expected_version: PINNED_OZAGIA_CONTRACT_VERSION.to_string(),
            pinned_operations,
        }
    }
}

/// Probe `ozma` at `GET /api/v1/capabilities?scope=self` (R5).
pub async fn probe_ozma(config: &PeerOzmaConfig, ssrf_guard: &dyn SsrfGuard) -> Result<String> {
    let url = format!("{}/api/v1/capabilities?scope=self", config.base_url);
    ssrf_guard.check_url(&url)?;

    let client = reqwest::Client::new();
    let mut req = client.get(&url);
    if let Some(tok) = &config.auth_token {
        req = req.bearer_auth(tok);
    }

    let resp = req.send().await.map_err(|e| OzflowError::PeerUnavailable {
        peer: "ozma".to_string(),
        reason: e.to_string(),
    })?;

    if !resp.status().is_success() {
        return Err(OzflowError::PeerUnavailable {
            peer: "ozma".to_string(),
            reason: format!("probe returned HTTP {}", resp.status()),
        });
    }

    let body: Value = resp.json().await.map_err(|e| OzflowError::PeerUnavailable {
        peer: "ozma".to_string(),
        reason: format!("invalid probe JSON: {e}"),
    })?;

    let version = body
        .get("version")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_string();

    if version != config.expected_version {
        return Err(OzflowError::PeerVersionMismatch {
            peer: "ozma".to_string(),
            expected: config.expected_version.clone(),
            found: version,
        });
    }

    Ok(version)
}

/// Probe `ozagia` at `GET /api/v1/capabilities` (R5).
pub async fn probe_ozagia(config: &PeerOzagiaConfig, ssrf_guard: &dyn SsrfGuard) -> Result<String> {
    let url = format!("{}/api/v1/capabilities", config.base_url);
    ssrf_guard.check_url(&url)?;

    let client = reqwest::Client::new();
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| OzflowError::PeerUnavailable {
            peer: "ozagia".to_string(),
            reason: e.to_string(),
        })?;

    if !resp.status().is_success() {
        return Err(OzflowError::PeerUnavailable {
            peer: "ozagia".to_string(),
            reason: format!("probe returned HTTP {}", resp.status()),
        });
    }

    let body: Value = resp.json().await.map_err(|e| OzflowError::PeerUnavailable {
        peer: "ozagia".to_string(),
        reason: format!("invalid probe JSON: {e}"),
    })?;

    let version = body
        .get("version")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_string();

    if version != config.expected_version {
        return Err(OzflowError::PeerVersionMismatch {
            peer: "ozagia".to_string(),
            expected: config.expected_version.clone(),
            found: version,
        });
    }

    Ok(version)
}

/// Optional `peer.ozma` node for use inside `ozagia` workflows (R5).
pub struct PeerOzmaNode {
    config: PeerOzmaConfig,
    peer_version: String,
    client: reqwest::Client,
}

impl PeerOzmaNode {
    pub fn new(config: PeerOzmaConfig, peer_version: String) -> Self {
        Self {
            config,
            peer_version,
            client: reqwest::Client::new(),
        }
    }
}

#[async_trait]
impl NodeType for PeerOzmaNode {
    fn name(&self) -> &str {
        "peer.ozma"
    }

    fn params_schema(&self) -> ParamSchema {
        ParamSchema::new(vec![
            ParamField::required("action", ParamType::String),
            ParamField::required("target", ParamType::String),
            ParamField::optional("value", ParamType::Any),
        ])
    }

    async fn run(&self, items: Items, ctx: &NodeContext) -> Result<NodeResult> {
        let action_tmpl = ctx
            .params
            .get("action")
            .and_then(|v| v.as_str())
            .ok_or_else(|| OzflowError::SchemaMismatch {
                node_id: ctx.node_id.clone(),
                message: "missing 'action'".to_string(),
            })?;
        let target_tmpl = ctx
            .params
            .get("target")
            .and_then(|v| v.as_str())
            .ok_or_else(|| OzflowError::SchemaMismatch {
                node_id: ctx.node_id.clone(),
                message: "missing 'target'".to_string(),
            })?;
        let val_tmpl = ctx.params.get("value").cloned().unwrap_or(Value::Null);

        let input_items = if items.is_empty() {
            vec![json!({})]
        } else {
            items
        };

        let mut out = Vec::with_capacity(input_items.len());
        for item in &input_items {
            let action = ctx.interpolate_str(action_tmpl, item).await;
            let target = ctx.interpolate_str(target_tmpl, item).await;
            let value = ctx.interpolate_value(&val_tmpl, item).await;

            // If target is a capability selector (`cap:<name>`), verify capability first (R5).
            if let Some(cap) = target.strip_prefix("cap:") {
                let cap_url = format!("{}/api/v1/capabilities/has/{cap}", self.config.base_url);
                ctx.ssrf_guard.check_url(&cap_url)?;
                let mut req = self.client.get(&cap_url);
                if let Some(tok) = &self.config.auth_token {
                    req = req.bearer_auth(tok);
                }
                let resp = req.send().await.map_err(|e| OzflowError::PeerUnavailable {
                    peer: "ozma".to_string(),
                    reason: e.to_string(),
                })?;
                if !resp.status().is_success() {
                    return Err(OzflowError::NodeExecution {
                        node_id: ctx.node_id.clone(),
                        message: format!("ozma capability '{cap}' not available (HTTP {})", resp.status()),
                    });
                }
            }

            let dispatch_url = format!("{}/api/v1/actions", self.config.base_url);
            ctx.ssrf_guard.check_url(&dispatch_url)?;
            let mut req = self.client.post(&dispatch_url).json(&json!({
                "action": action,
                "target": target,
                "value": value,
            }));
            if let Some(tok) = &self.config.auth_token {
                req = req.bearer_auth(tok);
            }

            let resp = req.send().await.map_err(|e| OzflowError::PeerUnavailable {
                peer: "ozma".to_string(),
                reason: e.to_string(),
            })?;
            if !resp.status().is_success() {
                return Err(OzflowError::NodeExecution {
                    node_id: ctx.node_id.clone(),
                    message: format!("ozma action dispatch failed (HTTP {})", resp.status()),
                });
            }

            let resp_body: Value = resp.json().await.unwrap_or(Value::Null);
            let mut obj = item.as_object().cloned().unwrap_or_default();
            obj.insert("peer_response".to_string(), resp_body);
            obj.insert("_peer_version".to_string(), json!(self.peer_version));
            out.push(Value::Object(obj));
        }

        Ok(NodeResult::new(out))
    }
}

/// Optional `peer.ozagia` node for use inside `ozma` workflows (R5).
pub struct PeerOzagiaNode {
    config: PeerOzagiaConfig,
    peer_version: String,
    client: reqwest::Client,
}

impl PeerOzagiaNode {
    pub fn new(config: PeerOzagiaConfig, peer_version: String) -> Self {
        Self {
            config,
            peer_version,
            client: reqwest::Client::new(),
        }
    }
}

#[async_trait]
impl NodeType for PeerOzagiaNode {
    fn name(&self) -> &str {
        "peer.ozagia"
    }

    fn params_schema(&self) -> ParamSchema {
        ParamSchema::new(vec![
            ParamField::required("operation", ParamType::String),
            ParamField::optional("args", ParamType::Object),
        ])
    }

    async fn run(&self, items: Items, ctx: &NodeContext) -> Result<NodeResult> {
        let op_tmpl = ctx
            .params
            .get("operation")
            .and_then(|v| v.as_str())
            .ok_or_else(|| OzflowError::SchemaMismatch {
                node_id: ctx.node_id.clone(),
                message: "missing 'operation'".to_string(),
            })?;
        let args_tmpl = ctx.params.get("args").cloned().unwrap_or_else(|| json!({}));

        let input_items = if items.is_empty() {
            vec![json!({})]
        } else {
            items
        };

        let mut out = Vec::with_capacity(input_items.len());
        for item in &input_items {
            let operation = ctx.interpolate_str(op_tmpl, item).await;
            if !self.config.pinned_operations.is_empty()
                && !self.config.pinned_operations.contains(&operation)
            {
                return Err(OzflowError::NodeExecution {
                    node_id: ctx.node_id.clone(),
                    message: format!(
                        "operation '{operation}' is not defined in pinned ozagia contract v{}",
                        self.peer_version
                    ),
                });
            }

            let args = ctx.interpolate_value(&args_tmpl, item).await;
            let url = format!("{}/api/v1/operations/{operation}", self.config.base_url);
            ctx.ssrf_guard.check_url(&url)?;

            let resp = self
                .client
                .post(&url)
                .json(&args)
                .send()
                .await
                .map_err(|e| OzflowError::PeerUnavailable {
                    peer: "ozagia".to_string(),
                    reason: e.to_string(),
                })?;

            if !resp.status().is_success() {
                return Err(OzflowError::NodeExecution {
                    node_id: ctx.node_id.clone(),
                    message: format!("ozagia operation failed (HTTP {})", resp.status()),
                });
            }

            let resp_body: Value = resp.json().await.unwrap_or(Value::Null);
            let mut obj = item.as_object().cloned().unwrap_or_default();
            obj.insert("peer_response".to_string(), resp_body);
            obj.insert("_peer_version".to_string(), json!(self.peer_version));
            out.push(Value::Object(obj));
        }

        Ok(NodeResult::new(out))
    }
}

/// Probe configured peers and register live peer nodes into `registry` (R5, R6).
/// Returns the names of live peers (e.g. `["ozma"]`) for capability advertising (R7).
pub async fn register_peer_nodes(
    registry: &mut HashMap<String, Arc<dyn NodeType>>,
    ozma: Option<&PeerOzmaConfig>,
    ozagia: Option<&PeerOzagiaConfig>,
    ssrf_guard: &dyn SsrfGuard,
) -> Vec<String> {
    let mut live_peers = Vec::new();
    if let Some(cfg) = ozma {
        if let Ok(version) = probe_ozma(cfg, ssrf_guard).await {
            let node = Arc::new(PeerOzmaNode::new(cfg.clone(), version));
            registry.insert(node.name().to_string(), node);
            live_peers.push("ozma".to_string());
        }
    }
    if let Some(cfg) = ozagia {
        if let Ok(version) = probe_ozagia(cfg, ssrf_guard).await {
            let node = Arc::new(PeerOzagiaNode::new(cfg.clone(), version));
            registry.insert(node.name().to_string(), node);
            live_peers.push("ozagia".to_string());
        }
    }
    live_peers
}
