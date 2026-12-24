// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Typed reader for the authoritative sanitized M0 `rust-wire-parity.json`.
//!
//! The vector array stays a `Vec` and every ordered credential array stays a
//! `Vec`: ordering and repeated raw transport inputs are never collapsed into
//! maps/sets. Validation rejects duplicate credential *sources* in
//! `context.credentials` as required by SDK draft revision 9.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::HarnessError;
use crate::fixture::m0_source_path;
use crate::wire::{
    CredentialLocation, CredentialRecord, DeclaredSource, HttpContextRecord, RawHttpRequest,
    RouteCredentialDeclaration, RouteDeclaration,
};

pub const M0_SCHEMA: &str = "org.ozma.media.rust-wire-parity/1";

pub const CREDENTIAL_VECTOR_IDS: [&str; 12] = [
    "compat.direct-stream-invalid-ticket-header-fallback",
    "compat.authorization.direct-stream-invalid-ticket-header-fallback",
    "compat.emby.direct-stream-invalid-ticket-header-fallback",
    "compat.emby.authorization.direct-stream-invalid-ticket-header-fallback",
    "compat.direct-stream-invalid-ticket-denied",
    "compat.authorization.direct-stream-invalid-ticket-denied",
    "compat.emby.direct-stream-invalid-ticket-denied",
    "compat.emby.authorization.direct-stream-invalid-ticket-denied",
    "compat.direct-stream-valid-ticket-priority",
    "compat.emby.direct-stream-valid-ticket-priority",
    "compat.direct-stream-header-source-order",
    "compat.emby.direct-stream-header-source-order",
];

/// The direct-stream route's declared credential source order.
pub fn expected_stream_source_order() -> Vec<DeclaredSource> {
    vec![
        DeclaredSource::new(CredentialLocation::Query, "api_key"),
        DeclaredSource::new(CredentialLocation::Header, "x-emby-token"),
        DeclaredSource::new(CredentialLocation::Header, "authorization"),
    ]
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct M0Source {
    pub gate: String,
    pub purpose: String,
    pub report: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct P1WireVector {
    pub id: String,
    pub wire_json: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_wire_json: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected: Option<String>,
    pub requirement: String,
    pub p1_observation: String,
    #[serde(default)]
    pub serde_json_features: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectedForwardedRequest {
    pub headers: Map<String, Value>,
    pub query: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct M0CredentialVector {
    pub id: String,
    pub source_case: String,
    pub alias: String,
    pub ordered_context_credentials: Vec<CredentialRecord>,
    pub expected_forwarded_request: ExpectedForwardedRequest,
    pub expected_log_behavior: String,
    pub expected_status: u16,
    pub expected_legacy_decision: String,
    pub requirement: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CredentialContextDoc {
    pub target: String,
    pub status: String,
    pub source_order: Vec<DeclaredSource>,
    pub context_field: String,
    pub vectors: Vec<M0CredentialVector>,
    pub wire_requirements: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct M0WireFixture {
    pub schema: String,
    pub status: String,
    pub source: M0Source,
    pub implementation_notes: Vec<String>,
    pub vectors: Vec<P1WireVector>,
    pub credential_context: CredentialContextDoc,
}

impl M0WireFixture {
    pub fn load_authoritative() -> Result<Self, HarnessError> {
        crate::fixture::parse_json_file(&m0_source_path())
    }
}

impl ExpectedForwardedRequest {
    pub fn header_pairs(&self) -> Result<Vec<(String, String)>, HarnessError> {
        self.headers
            .iter()
            .map(|(name, value)| {
                value
                    .as_str()
                    .map(|text| (name.clone(), text.to_string()))
                    .ok_or_else(|| HarnessError::new(format!("header {name} is not a string")))
            })
            .collect()
    }

    pub fn query_pairs(&self) -> Result<Vec<(String, String)>, HarnessError> {
        self.query
            .iter()
            .map(|(name, value)| {
                value
                    .as_str()
                    .map(|text| (name.clone(), text.to_string()))
                    .ok_or_else(|| HarnessError::new(format!("query {name} is not a string")))
            })
            .collect()
    }

    pub fn query_string(&self) -> Result<String, HarnessError> {
        Ok(self
            .query_pairs()?
            .into_iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect::<Vec<_>>()
            .join("&"))
    }
}

impl M0CredentialVector {
    pub fn route(&self, source_order: &[DeclaredSource]) -> RouteDeclaration {
        let path = if self.alias == "emby" {
            "/emby/Videos/{item_id}/stream"
        } else {
            "/Videos/{item_id}/stream"
        };
        RouteDeclaration {
            id: if self.alias == "emby" {
                "emby.videos.item_id.stream.public".to_string()
            } else {
                "videos.item_id.stream.public".to_string()
            },
            path: Some(path.to_string()),
            methods: Some(vec!["GET".to_string()]),
            auth: Some("none".to_string()),
            credential: Some(RouteCredentialDeclaration {
                kind: "jellyfin_stream".to_string(),
                sources: source_order.to_vec(),
            }),
        }
    }

    pub fn expected_context(&self) -> HttpContextRecord {
        HttpContextRecord {
            credential: self.ordered_context_credentials.first().cloned(),
            credentials: Some(self.ordered_context_credentials.clone()),
        }
    }

    /// Reconstruct a raw transport request from the sanitized M0 expectation
    /// (ordered credentials + stripped forwarded request). The raw form keeps
    /// duplicate-capable header tuples and a raw query string; credential
    /// query values are percent-encoded so the edge decodes them back to the
    /// exact sanitized test value.
    pub fn reconstruct_raw_request(&self) -> Result<RawHttpRequest, HarnessError> {
        let mut headers = Vec::new();
        let mut query_pairs = Vec::new();
        for credential in &self.ordered_context_credentials {
            match credential.location {
                CredentialLocation::Header => {
                    headers.push((credential.name.clone(), credential.value.clone()));
                }
                CredentialLocation::Query => {
                    query_pairs.push(format!(
                        "{}={}",
                        credential.name,
                        percent_encode_query_value(&credential.value)
                    ));
                }
            }
        }
        for (name, value) in self.expected_forwarded_request.header_pairs()? {
            headers.push((name, value));
        }
        for (name, value) in self.expected_forwarded_request.query_pairs()? {
            query_pairs.push(format!("{name}={value}"));
        }
        Ok(RawHttpRequest {
            headers,
            query: query_pairs.join("&"),
        })
    }

    /// Validate this vector's preserved order, unique sources, declared kind,
    /// non-leaking forward expectation and redaction marker.
    pub fn validate_shape(&self, source_order: &[DeclaredSource]) -> Result<(), String> {
        if self.ordered_context_credentials.is_empty() {
            return Err(format!("{}: empty ordered_context_credentials", self.id));
        }
        let declared: Vec<(CredentialLocation, &str)> = source_order
            .iter()
            .map(|source| (source.location, source.name.as_str()))
            .collect();
        let mut positions = Vec::new();
        for item in &self.ordered_context_credentials {
            if !item.well_formed() {
                return Err(format!("{}: malformed credential record", self.id));
            }
            if item.kind != "jellyfin_stream" {
                return Err(format!(
                    "{}: credential kind is not jellyfin_stream",
                    self.id
                ));
            }
            let Some(position) = declared
                .iter()
                .position(|source| *source == (item.location, item.name.as_str()))
            else {
                return Err(format!(
                    "{}: undeclared credential source {:?} {:?}",
                    self.id, item.location, item.name
                ));
            };
            positions.push(position);
        }
        let mut unique = positions.clone();
        unique.sort_unstable();
        unique.dedup();
        if positions != unique {
            return Err(format!(
                "{}: credentials are not uniquely in declared source order",
                self.id
            ));
        }
        if self.expected_log_behavior != "credential-values-omitted" {
            return Err(format!("{}: unexpected log behavior", self.id));
        }
        let route = self.route(source_order);
        let headers = self
            .expected_forwarded_request
            .header_pairs()
            .map_err(|e| e.to_string())?;
        let query = self
            .expected_forwarded_request
            .query_string()
            .map_err(|e| e.to_string())?;
        crate::wire::assert_no_credential_leak(&route, &headers, &query)
            .map_err(|e| format!("{}: {}", self.id, e.message))?;
        Ok(())
    }
}

fn percent_encode_query_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'.' | b'_' | b'~') {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}
