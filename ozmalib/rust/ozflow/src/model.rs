use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::HashMap;

/// Maximum serialized byte size for a single node's output capture (64 KB).
pub const MAX_NODE_OUTPUT_BYTES: usize = 64 * 1024;
/// Default max execution duration in seconds.
pub const DEFAULT_MAX_DURATION_SECS: u64 = 300;
/// Default max nodes executed per workflow run.
pub const DEFAULT_MAX_NODES: usize = 1000;
/// Default per-workflow concurrency limit.
pub const DEFAULT_CONCURRENCY: usize = 1;
/// Default per-workflow queue capacity before dropping.
pub const DEFAULT_QUEUE_SIZE: usize = 10;

/// A single data item flowing between workflow nodes (JSON object).
pub type Item = Value;
/// Array of data items flowing between workflow nodes.
pub type Items = Vec<Item>;

fn default_true() -> bool {
    true
}

fn default_object() -> Value {
    Value::Object(Map::new())
}

/// Top-level workflow definition.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Workflow {
    pub id: String,
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub nodes: Vec<NodeDef>,
    #[serde(default)]
    pub edges: Vec<EdgeDef>,
}

/// A single node instance in a workflow DAG.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NodeDef {
    pub id: String,
    #[serde(rename = "type")]
    pub node_type: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default = "default_object")]
    pub params: Value,
}

/// Directed edge between two nodes, optionally scoped to a named branch.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EdgeDef {
    pub from: String,
    pub to: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

/// Output produced by executing a single node.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct NodeResult {
    pub items: Items,
    #[serde(default)]
    pub outputs: HashMap<String, Items>,
}

impl NodeResult {
    /// Construct a single-output `NodeResult`.
    pub fn new(items: Items) -> Self {
        Self {
            items,
            outputs: HashMap::new(),
        }
    }

    /// Construct a multi-branch `NodeResult` where `items` is the union of branch items.
    pub fn with_outputs(outputs: HashMap<String, Items>) -> Self {
        let mut all_items = Vec::new();
        let mut keys: Vec<&String> = outputs.keys().collect();
        keys.sort();
        for k in keys {
            if let Some(branch_items) = outputs.get(k) {
                all_items.extend(branch_items.iter().cloned());
            }
        }
        Self {
            items: all_items,
            outputs,
        }
    }
}

/// Overall execution status.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ExecutionStatus {
    Success,
    Error,
    Cancelled,
    Timeout,
}

/// Per-node execution status.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum NodeStatus {
    Success,
    Error,
    Skipped,
}

/// Captured execution record for a single node invocation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NodeExecutionRecord {
    pub node_id: String,
    pub node_type: String,
    pub status: NodeStatus,
    pub duration_ms: u64,
    pub input_items: Items,
    pub output_items: Items,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub outputs: HashMap<String, Items>,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_version: Option<String>,
}

/// Full execution record for a workflow run.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExecutionRecord {
    pub id: String,
    pub workflow_id: String,
    pub workflow_name: String,
    pub trigger: String,
    pub started_at: String,
    pub finished_at: String,
    pub status: ExecutionStatus,
    pub nodes: Vec<NodeExecutionRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Truncate `items` so its serialized JSON size does not exceed `max_bytes`.
/// Returns `(truncated_items, was_truncated)`.
pub fn truncate_items(items: &Items, max_bytes: usize) -> (Items, bool) {
    let total_len = serde_json::to_vec(items).map(|v| v.len()).unwrap_or(0);
    if total_len <= max_bytes {
        return (items.clone(), false);
    }

    let mut kept = Vec::new();
    for item in items {
        let mut candidate = kept.clone();
        candidate.push(item.clone());
        let cand_len = serde_json::to_vec(&candidate).map(|v| v.len()).unwrap_or(usize::MAX);
        if cand_len <= max_bytes {
            kept.push(item.clone());
        } else {
            break;
        }
    }

    if kept.is_empty() && !items.is_empty() {
        let marker = json!({
            "_truncated": true,
            "_original_bytes": total_len,
        });
        kept.push(marker);
    }

    (kept, true)
}

/// Truncate branch outputs map so combined serialized JSON size stays within `max_bytes`.
pub fn truncate_outputs(
    outputs: &HashMap<String, Items>,
    max_bytes: usize,
) -> (HashMap<String, Items>, bool) {
    if outputs.is_empty() {
        return (HashMap::new(), false);
    }
    let total_len = serde_json::to_vec(outputs).map(|v| v.len()).unwrap_or(0);
    if total_len <= max_bytes {
        return (outputs.clone(), false);
    }

    let per_branch = (max_bytes / outputs.len().max(1)).max(128);
    let mut result = HashMap::new();
    let mut keys: Vec<&String> = outputs.keys().collect();
    keys.sort();
    for k in keys {
        if let Some(items) = outputs.get(k) {
            let (t_items, _) = truncate_items(items, per_branch);
            result.insert(k.clone(), t_items);
        }
    }
    (result, true)
}
