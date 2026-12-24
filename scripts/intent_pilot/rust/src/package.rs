use serde::Deserialize;
use serde_json::Value;

use crate::error::{err, Result};
use crate::state::{CacheLimits, MAX_CACHE_BYTES, MAX_CHANNELS, MAX_ROWS_PER_CHANNEL};
use crate::transport::{RequestTarget, MAX_BODY_BYTES};

/// Declarative site package compiled into the package-driven client.
pub const PACKAGE_JSON: &str = include_str!("../package.json");

pub const OP_HISTORY_OPEN: &str = "history.open";
pub const OP_HISTORY_OLDER: &str = "history.older";
pub const OP_EVENTS_POLL: &str = "events.poll";

const ALLOWED_CHANNELS: [&str; 2] = ["a", "b"];
const HISTORY_FIELDS: [&str; 5] = ["tenant", "channel", "seq", "rows", "next"];
const ROW_FIELDS: [&str; 4] = ["id", "revision", "author", "text"];
const EVENTS_FIELDS: [&str; 3] = ["tenant", "channel", "events"];
const EVENT_KINDS: [&str; 3] = ["edit", "delete", "add"];

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SitePackage {
    pub schema_version: u32,
    pub identity: PackageIdentity,
    pub binding: PackageBinding,
    pub operations: Vec<OperationBinding>,
    pub guards: PackageGuards,
    pub lifecycle: PackageLifecycle,
    pub requirements: PackageRequirements,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageIdentity {
    pub service: String,
    pub origin: String,
    pub route_scope: String,
    pub schema: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageBinding {
    pub kind: String,
    pub contract: String,
    pub revision: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationBinding {
    pub id: String,
    pub method: String,
    pub path: String,
    pub query: Vec<QueryBinding>,
    pub response: ResponseShape,
    pub preconditions: Vec<String>,
    pub read_only: bool,
    pub provenance: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueryBinding {
    pub name: String,
    pub source: String,
    pub required: bool,
    #[serde(rename = "const", default)]
    pub constant: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResponseShape {
    pub shape: String,
    pub required_fields: Vec<String>,
    #[serde(default)]
    pub row_fields: Option<Vec<String>>,
    #[serde(default)]
    pub event_kinds: Option<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageGuards {
    pub allowed_hosts: Vec<String>,
    pub allowed_channels: Vec<String>,
    pub read_only: bool,
    pub reject_redirects: bool,
    pub max_response_bytes: usize,
    pub max_channels: usize,
    pub max_rows_per_channel: usize,
    pub cache_bytes: usize,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageLifecycle {
    pub revision: String,
    pub expires: String,
    pub suspend_on_mismatch: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageRequirements {
    pub semantics: String,
    pub fields: Vec<String>,
    pub scopes: Vec<String>,
}

#[derive(Debug, Clone, Copy)]
pub struct RequestParams<'a> {
    pub channel: &'a str,
    pub cursor: Option<&'a str>,
    pub after: Option<u64>,
}

pub fn load_package() -> Result<SitePackage> {
    let package: SitePackage = serde_json::from_str(PACKAGE_JSON)
        .map_err(|e| err(format!("invalid site package: {e}")))?;
    validate_package(&package)?;
    Ok(package)
}

fn same_strings(actual: &[String], expected: &[&str]) -> bool {
    if actual.len() != expected.len() {
        return false;
    }
    expected
        .iter()
        .all(|item| actual.iter().any(|value| value == item))
}

fn validate_query(
    op: &OperationBinding,
    expected: &[(&str, &str, bool, Option<&str>)],
) -> Result<()> {
    if op.query.len() != expected.len() {
        return Err(err(format!(
            "operation {} has wrong query binding count",
            op.id
        )));
    }
    let mut names = Vec::new();
    for (binding, (name, source, required, constant)) in op.query.iter().zip(expected) {
        if binding.name != *name
            || binding.source != *source
            || binding.required != *required
            || binding.constant.as_deref() != *constant
        {
            return Err(err(format!(
                "operation {} query binding is not the declared shape",
                op.id
            )));
        }
        if names.contains(&binding.name)
            || !matches!(binding.source.as_str(), "channel" | "cursor" | "after")
        {
            return Err(err(format!(
                "operation {} has an invalid query binding",
                op.id
            )));
        }
        names.push(binding.name.clone());
    }
    Ok(())
}

pub fn validate_package(package: &SitePackage) -> Result<()> {
    if package.schema_version != 1 {
        return Err(err("unsupported site package schema version"));
    }
    if package.identity.schema != "ozma.site.intent-package.v0" {
        return Err(err("unsupported site package identity schema"));
    }
    if package.identity.service.is_empty()
        || package.identity.origin != "http://127.0.0.1"
        || package.identity.route_scope != "/"
    {
        return Err(err(
            "site package identity must target the loopback read route",
        ));
    }
    if package.binding.kind != "declared"
        || package.binding.contract.is_empty()
        || package.binding.revision.is_empty()
    {
        return Err(err("site package binding must be a declared contract"));
    }
    if package.lifecycle.revision.is_empty()
        || package.lifecycle.expires.is_empty()
        || !package.lifecycle.suspend_on_mismatch
    {
        return Err(err("site package lifecycle is incomplete"));
    }
    if package.requirements.semantics != "read-only"
        || package.requirements.fields.is_empty()
        || package
            .requirements
            .fields
            .iter()
            .any(|field| !HISTORY_FIELDS.contains(&field.as_str()) && field != "events")
    {
        return Err(err("site package requires unsupported semantics or fields"));
    }

    let guards = &package.guards;
    if !guards.read_only || !guards.reject_redirects {
        return Err(err("site package must be read-only and reject redirects"));
    }
    if guards.allowed_hosts != ["127.0.0.1"] {
        return Err(err("site package may only target loopback"));
    }
    if guards.allowed_channels.len() != ALLOWED_CHANNELS.len()
        || !same_strings(&guards.allowed_channels, &ALLOWED_CHANNELS)
    {
        return Err(err("site package channel scope is invalid"));
    }
    if guards.max_response_bytes == 0
        || guards.max_response_bytes > MAX_BODY_BYTES
        || guards.max_channels == 0
        || guards.max_channels > MAX_CHANNELS
        || guards.max_rows_per_channel == 0
        || guards.max_rows_per_channel > MAX_ROWS_PER_CHANNEL
        || guards.cache_bytes == 0
        || guards.cache_bytes > MAX_CACHE_BYTES
    {
        return Err(err("site package guard exceeds host bounds"));
    }

    if package.operations.is_empty() || package.operations.len() > 16 {
        return Err(err("site package operation count is invalid"));
    }
    let mut seen_ids = Vec::new();
    for op in &package.operations {
        if op.id.is_empty() || seen_ids.contains(&op.id) {
            return Err(err("site package operation ids must be unique"));
        }
        seen_ids.push(op.id.clone());
        if op.method != "GET" || !op.read_only || op.provenance != "declared" {
            return Err(err(
                "site package may only declare read-only GET operations",
            ));
        }
        if op.preconditions.is_empty() || op.preconditions.iter().any(|item| item.is_empty()) {
            return Err(err("site package operation is missing preconditions"));
        }
        if op.path.starts_with("//") || op.path.contains("://") || op.path.contains("..") {
            return Err(err("site package operation path is not route-local"));
        }
        match op.id.as_str() {
            OP_HISTORY_OPEN => {
                if op.path != "/history" {
                    return Err(err("history.open binding path is invalid"));
                }
                validate_query(op, &[("channel", "channel", true, None)])?;
                validate_history_shape(op)?;
            }
            OP_HISTORY_OLDER => {
                if op.path != "/history" {
                    return Err(err("history.older binding path is invalid"));
                }
                validate_query(
                    op,
                    &[
                        ("channel", "channel", true, None),
                        ("cursor", "cursor", true, Some("older")),
                    ],
                )?;
                validate_history_shape(op)?;
            }
            OP_EVENTS_POLL => {
                if op.path != "/events" {
                    return Err(err("events.poll binding path is invalid"));
                }
                validate_query(
                    op,
                    &[
                        ("channel", "channel", true, None),
                        ("after", "after", true, None),
                    ],
                )?;
                let response = &op.response;
                if response.shape != "events"
                    || !same_strings(&response.required_fields, &EVENTS_FIELDS)
                    || response.row_fields.is_some()
                    || !response
                        .event_kinds
                        .as_deref()
                        .is_some_and(|kinds| same_strings(kinds, &EVENT_KINDS))
                {
                    return Err(err("events.poll response binding is invalid"));
                }
            }
            _ => return Err(err("site package declares an unknown operation")),
        }
    }
    if !seen_ids.iter().any(|id| id == OP_HISTORY_OPEN)
        || !seen_ids.iter().any(|id| id == OP_HISTORY_OLDER)
        || !seen_ids.iter().any(|id| id == OP_EVENTS_POLL)
    {
        return Err(err("site package is missing a required workflow operation"));
    }
    Ok(())
}

fn validate_history_shape(op: &OperationBinding) -> Result<()> {
    let response = &op.response;
    if response.shape != "history"
        || !same_strings(&response.required_fields, &HISTORY_FIELDS)
        || !response
            .row_fields
            .as_deref()
            .is_some_and(|fields| same_strings(fields, &ROW_FIELDS))
        || response.event_kinds.is_some()
    {
        return Err(err("history response binding is invalid"));
    }
    Ok(())
}

impl SitePackage {
    pub fn limits(&self) -> CacheLimits {
        CacheLimits {
            max_channels: self.guards.max_channels,
            max_rows: self.guards.max_rows_per_channel,
            max_cache_bytes: self.guards.cache_bytes,
        }
    }

    pub fn operation(&self, id: &str) -> Result<&OperationBinding> {
        self.operations
            .iter()
            .find(|op| op.id == id)
            .ok_or_else(|| err(format!("operation {id} is not declared")))
    }

    /// Build a request target exclusively from a validated declaration.
    pub fn target(&self, id: &str, params: RequestParams<'_>) -> Result<RequestTarget> {
        let operation = self.operation(id)?;
        if !self
            .guards
            .allowed_channels
            .iter()
            .any(|channel| channel == params.channel)
        {
            return Err(err("requested channel is outside the package scope"));
        }
        let mut query = Vec::with_capacity(operation.query.len());
        for binding in &operation.query {
            let mut value = match binding.source.as_str() {
                "channel" => params.channel.to_owned(),
                "cursor" => params
                    .cursor
                    .ok_or_else(|| err("binding requires a cursor argument"))?
                    .to_owned(),
                "after" => params
                    .after
                    .ok_or_else(|| err("binding requires an after argument"))?
                    .to_string(),
                _ => return Err(err("undeclared binding argument source")),
            };
            if let Some(constant) = &binding.constant {
                if &value != constant {
                    return Err(err("binding argument does not match its constant"));
                }
                value = constant.clone();
            }
            if binding.required && value.is_empty() {
                return Err(err("required binding argument is empty"));
            }
            query.push((binding.name.clone(), value));
        }
        Ok(RequestTarget {
            path: operation.path.clone(),
            query,
        })
    }

    /// Check a decoded body against the operation's declared response shape
    /// before typed decoding and state checks run.
    pub fn check_response(&self, id: &str, value: &Value) -> Result<()> {
        let operation = self.operation(id)?;
        let object = value
            .as_object()
            .ok_or_else(|| err("response body does not match package shape"))?;
        let response = &operation.response;
        if object.len() != response.required_fields.len()
            || response
                .required_fields
                .iter()
                .any(|field| !object.contains_key(field))
        {
            return Err(err("response fields do not match package shape"));
        }
        match response.shape.as_str() {
            "history" => {
                let row_fields = response
                    .row_fields
                    .as_ref()
                    .ok_or_else(|| err("package history shape lacks row fields"))?;
                let rows = object
                    .get("rows")
                    .and_then(Value::as_array)
                    .ok_or_else(|| err("history rows must be an array"))?;
                for row in rows {
                    let row = row
                        .as_object()
                        .ok_or_else(|| err("history row must be an object"))?;
                    if row.len() != row_fields.len()
                        || row_fields.iter().any(|field| !row.contains_key(field))
                    {
                        return Err(err("history row fields do not match package shape"));
                    }
                }
            }
            "events" => {
                let allowed_kinds = response
                    .event_kinds
                    .as_ref()
                    .ok_or_else(|| err("package events shape lacks kinds"))?;
                let events = object
                    .get("events")
                    .and_then(Value::as_array)
                    .ok_or_else(|| err("events must be an array"))?;
                for event in events {
                    let event = event
                        .as_object()
                        .ok_or_else(|| err("event must be an object"))?;
                    let kind = event
                        .get("kind")
                        .and_then(Value::as_str)
                        .ok_or_else(|| err("event lacks a kind"))?;
                    if !allowed_kinds.iter().any(|allowed| allowed == kind) {
                        return Err(err("event kind is not declared by the package"));
                    }
                }
            }
            _ => return Err(err("package response shape is unsupported")),
        }
        Ok(())
    }
}
