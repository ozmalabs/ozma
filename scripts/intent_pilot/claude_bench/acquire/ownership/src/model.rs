//! Strict input schemas, JSON parsing and canonical graph digesting.

use crate::error::OwnershipError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub const GRAPH_SCHEMA: &str = "ozma.claude_bench.acquire.ownership.graph/1";
pub const MEASUREMENTS_SCHEMA: &str = "ozma.claude_bench.acquire.ownership.measurements/1";
pub const PLAN_REQUEST_SCHEMA: &str = "ozma.claude_bench.acquire.ownership.plan_request/1";
pub const CLASSIFICATION_SCHEMA: &str = "ozma.claude_bench.acquire.ownership.classification/1";
pub const PLAN_SCHEMA: &str = "ozma.claude_bench.acquire.ownership.plan/1";

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SessionInfo {
    pub id: String,
    pub host: String,
    pub turns: u32,
    pub response_lines: u32,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AliasEdge {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Lifetime {
    Persistent,
    Session,
    Turn,
    Request,
    Operation,
    Process,
}

impl Lifetime {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Persistent => "persistent",
            Self::Session => "session",
            Self::Turn => "turn",
            Self::Request => "request",
            Self::Operation => "operation",
            Self::Process => "process",
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Mutability {
    Immutable,
    Mutable,
    AppendOnly,
}

impl Mutability {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Immutable => "immutable",
            Self::Mutable => "mutable",
            Self::AppendOnly => "append_only",
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NodeInput {
    pub id: String,
    pub kind: String,
    /// `None` (missing or null) is rejected as ambiguous ownership.
    pub owner: Option<String>,
    pub lifetime: Lifetime,
    pub mutability: Mutability,
    pub visible_current: bool,
    pub credential: bool,
    pub pending_side_effect: bool,
    pub evictable: bool,
    #[serde(default)]
    pub reconstructible_from: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GraphInput {
    pub schema: String,
    pub session: SessionInfo,
    pub nodes: Vec<NodeInput>,
    #[serde(default)]
    pub alias_edges: Vec<AliasEdge>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AlternativeInput {
    pub kind: String,
    pub resident_bytes: u64,
    pub pss_bytes: u64,
    pub latency_ms: f64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeMeasurementInput {
    pub id: String,
    pub resident_bytes: u64,
    pub pss_bytes: u64,
    pub latency_ms: f64,
    #[serde(default)]
    pub alternatives: Vec<AlternativeInput>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MeasurementSetInput {
    pub schema: String,
    pub graph_sha256: String,
    pub measured_turn: u32,
    #[serde(default)]
    pub stale: bool,
    pub nodes: Vec<NodeMeasurementInput>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanRequestInput {
    pub schema: String,
    pub sessions: u64,
    pub budget_bytes: u64,
    #[serde(default)]
    pub pss_budget_bytes: Option<u64>,
    pub graph: serde_json::Value,
    pub measurements: serde_json::Value,
}

pub fn parse_json_value(bytes: &[u8]) -> Result<serde_json::Value, OwnershipError> {
    serde_json::from_slice(bytes)
        .map_err(|error| OwnershipError::new("invalid_json", format!("invalid JSON: {error}")))
}

fn map_deserialize_error(error: serde_json::Error, default_code: &str) -> OwnershipError {
    let message = error.to_string();
    if message.contains("unknown field") {
        OwnershipError::new("unknown_field", message)
    } else {
        OwnershipError::new(default_code, message)
    }
}

pub fn parse_graph_value(value: &serde_json::Value) -> Result<GraphInput, OwnershipError> {
    let Some(object) = value.as_object() else {
        return Err(OwnershipError::new(
            "unknown_schema",
            "graph input must be a JSON object with a known schema",
        ));
    };
    match object.get("schema").and_then(serde_json::Value::as_str) {
        Some(schema) if schema == GRAPH_SCHEMA => {}
        Some(schema) => {
            return Err(OwnershipError::new(
                "unknown_schema",
                format!("unsupported graph schema: {schema}"),
            ))
        }
        None => {
            return Err(OwnershipError::new(
                "unknown_schema",
                "graph input is missing a string schema field",
            ))
        }
    }
    serde_json::from_value(value.clone())
        .map_err(|error| map_deserialize_error(error, "invalid_graph"))
}

pub fn parse_measurements_value(
    value: &serde_json::Value,
) -> Result<MeasurementSetInput, OwnershipError> {
    let Some(object) = value.as_object() else {
        return Err(OwnershipError::new(
            "unknown_schema",
            "measurements input must be a JSON object with a known schema",
        ));
    };
    match object.get("schema").and_then(serde_json::Value::as_str) {
        Some(schema) if schema == MEASUREMENTS_SCHEMA => {}
        Some(schema) => {
            return Err(OwnershipError::new(
                "unknown_schema",
                format!("unsupported measurements schema: {schema}"),
            ))
        }
        None => {
            return Err(OwnershipError::new(
                "unknown_schema",
                "measurements input is missing a string schema field",
            ))
        }
    }
    serde_json::from_value(value.clone())
        .map_err(|error| map_deserialize_error(error, "invalid_measurements"))
}

pub fn parse_plan_request_value(
    value: &serde_json::Value,
) -> Result<PlanRequestInput, OwnershipError> {
    let Some(object) = value.as_object() else {
        return Err(OwnershipError::new(
            "unknown_schema",
            "plan request must be a JSON object with a known schema",
        ));
    };
    match object.get("schema").and_then(serde_json::Value::as_str) {
        Some(schema) if schema == PLAN_REQUEST_SCHEMA => {}
        Some(schema) => {
            return Err(OwnershipError::new(
                "unknown_schema",
                format!("unsupported plan request schema: {schema}"),
            ))
        }
        None => {
            return Err(OwnershipError::new(
                "unknown_schema",
                "plan request is missing a string schema field",
            ))
        }
    }
    serde_json::from_value(value.clone())
        .map_err(|error| map_deserialize_error(error, "invalid_plan_request"))
}

/// SHA-256 of the compact, sorted-key JSON representation of the parsed graph.
/// serde_json's default map is ordered by key, so this digest is stable across
/// formatting changes but changes when graph semantics or array order change.
pub fn canonical_digest(value: &serde_json::Value) -> Result<String, OwnershipError> {
    let bytes = serde_json::to_vec(value).map_err(|error| {
        OwnershipError::new(
            "invalid_json",
            format!("failed to canonicalize JSON: {error}"),
        )
    })?;
    Ok(sha256_hex(&bytes))
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

pub fn object_map(
    pairs: impl IntoIterator<Item = (&'static str, serde_json::Value)>,
) -> serde_json::Value {
    let mut map = BTreeMap::new();
    for (key, value) in pairs {
        map.insert(key.to_string(), value);
    }
    serde_json::Value::Object(map.into_iter().collect())
}
