// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Typed capability-wire records, strict JSON fidelity, ABI 1.6 edge
//! credential extraction, context validation and redaction.
//!
//! The strict JSON parser and the edge extraction semantics follow the
//! repository's `ozma-capability/src/wire.rs` / `edge_rules.rs` and the SDK
//! A4.9 revision-9 draft (`edge_credentials`, `check_context`, `log_view`).
//! Raw transport headers/query are represented as ordered, duplicate-capable
//! lists/strings: repetition is preserved there and collapsed by the
//! declared-source walk. `context.credentials` itself must be unique and in
//! declaration order.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};
use std::collections::HashSet;

use crate::abi::{check_abi_features, supports_ordered_credentials, Abi};
use crate::error::{HarnessError, ProtocolError};

/// What logged frames and redacted typed records show instead of a secret.
pub const REDACTED: &str = "<redacted>";

/// Maximum number of credential sources declared on a route, and entries in
/// `context.credentials`, per the revision-9 draft and wire schema.
pub const MAX_CREDENTIAL_SOURCES: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CredentialLocation {
    Header,
    Query,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CredentialScheme {
    Bearer,
}

/// One `{kind, in, name, value}` credential record.
///
/// `Debug` redacts the value; serialization keeps it for wire evidence only.
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CredentialRecord {
    pub kind: String,
    #[serde(rename = "in")]
    pub location: CredentialLocation,
    pub name: String,
    pub value: String,
}

impl std::fmt::Debug for CredentialRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CredentialRecord")
            .field("kind", &self.kind)
            .field("in", &self.location)
            .field("name", &self.name)
            .field("value", &REDACTED)
            .finish()
    }
}

impl CredentialRecord {
    pub fn new(
        kind: impl Into<String>,
        location: CredentialLocation,
        name: impl Into<String>,
        value: impl Into<String>,
    ) -> Self {
        Self {
            kind: kind.into(),
            location,
            name: name.into(),
            value: value.into(),
        }
    }

    pub fn redacted(&self) -> Self {
        Self {
            value: REDACTED.to_string(),
            ..self.clone()
        }
    }

    /// Wire schema checks: kind `[a-z0-9][a-z0-9_-]{0,63}`, name
    /// `[A-Za-z0-9._~-]{1,64}`, value 1..=4096 characters.
    pub fn well_formed(&self) -> bool {
        let kind = self.kind.as_bytes();
        let name = self.name.as_bytes();
        !kind.is_empty()
            && kind.len() <= 64
            && (kind[0].is_ascii_lowercase() || kind[0].is_ascii_digit())
            && kind
                .iter()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
            && !name.is_empty()
            && name.len() <= 64
            && name
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || b"._~-".contains(b))
            && (1..=4096).contains(&self.value.chars().count())
    }
}

/// One declared credential source on a route.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeclaredSource {
    #[serde(rename = "in")]
    pub location: CredentialLocation,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheme: Option<CredentialScheme>,
}

impl DeclaredSource {
    pub fn new(location: CredentialLocation, name: impl Into<String>) -> Self {
        Self {
            location,
            name: name.into(),
            scheme: None,
        }
    }

    pub fn well_formed(&self) -> bool {
        let name = self.name.as_bytes();
        !name.is_empty()
            && name.len() <= 64
            && name
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || b"._~-".contains(b))
            && (self.scheme.is_none() || self.location == CredentialLocation::Header)
    }
}

/// A route's declared credential kind and ordered source list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteCredentialDeclaration {
    pub kind: String,
    pub sources: Vec<DeclaredSource>,
}

impl RouteCredentialDeclaration {
    /// Schema and revision-9 declaration checks: 1..=4 unique sources and a
    /// valid kind.
    pub fn validate(&self) -> Result<(), String> {
        let kind = self.kind.as_bytes();
        if kind.is_empty()
            || kind.len() > 64
            || !(kind[0].is_ascii_lowercase() || kind[0].is_ascii_digit())
            || !kind
                .iter()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
        {
            return Err(format!("invalid credential kind {:?}", self.kind));
        }
        if self.sources.is_empty() || self.sources.len() > MAX_CREDENTIAL_SOURCES {
            return Err(format!(
                "credential sources must contain 1..={MAX_CREDENTIAL_SOURCES} entries"
            ));
        }
        let mut seen = HashSet::new();
        for source in &self.sources {
            if !source.well_formed() {
                return Err(format!("invalid credential source {:?}", source.name));
            }
            if !seen.insert((source.location, source.name.clone())) {
                return Err(format!(
                    "duplicate declared credential source {:?} {:?}",
                    source.location, source.name
                ));
            }
        }
        Ok(())
    }
}

/// The subset of a manifest route needed by the parity harness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteDeclaration {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub methods: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<RouteCredentialDeclaration>,
}

impl RouteDeclaration {
    pub fn new(id: impl Into<String>, credential: RouteCredentialDeclaration) -> Self {
        Self {
            id: id.into(),
            path: None,
            methods: None,
            auth: None,
            credential: Some(credential),
        }
    }
}

/// `http.context`: only the singular/plural credential fields relevant to
/// revision 9 are modeled here.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpContextRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<CredentialRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credentials: Option<Vec<CredentialRecord>>,
}

impl HttpContextRecord {
    pub fn redacted(&self) -> Self {
        Self {
            credential: self.credential.as_ref().map(CredentialRecord::redacted),
            credentials: self.credentials.as_ref().map(|items| {
                items
                    .iter()
                    .map(CredentialRecord::redacted)
                    .collect::<Vec<_>>()
            }),
        }
    }
}

/// Raw request transport input. Header names/values and the query string are
/// kept in arrival order and may repeat: repetition here is valid only where
/// the HTTP/edge semantics permit it (the declared-source walk keeps the
/// first matching value and strips every declared source occurrence).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RawHttpRequest {
    pub headers: Vec<(String, String)>,
    pub query: String,
}

impl RawHttpRequest {
    pub fn new(headers: Vec<(String, String)>, query: impl Into<String>) -> Self {
        Self {
            headers,
            query: query.into(),
        }
    }
}

/// The edge result for a credential route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EdgeCredentialsResult {
    pub credentials: Vec<CredentialRecord>,
    pub context: HttpContextRecord,
    pub forwarded_headers: Vec<(String, String)>,
    pub forwarded_query: String,
}

impl EdgeCredentialsResult {
    /// Build context at a negotiated ABI: below 1.6 the additive
    /// `credentials` list is not sent; the first present source remains in
    /// `credential` (ABI 1.2 compatibility).
    pub fn context_at(&self, abi: Abi) -> HttpContextRecord {
        if supports_ordered_credentials(abi) {
            self.context.clone()
        } else {
            HttpContextRecord {
                credential: self.credentials.first().cloned(),
                credentials: None,
            }
        }
    }
}

/// The edge's ABI 1.6 credential walk (SDK `edge_credentials`).
///
/// Declared sources are walked in declaration order. For each source the
/// first matching value is appended when present and non-empty; every
/// declared source is removed from forwarded headers/query even when absent,
/// malformed or unused. Repeated raw inputs are preserved in place and only
/// the first matching value for a source contributes one context entry.
pub fn edge_credentials(
    route: &RouteDeclaration,
    raw: &RawHttpRequest,
) -> Result<EdgeCredentialsResult, ProtocolError> {
    if let Some(declared) = &route.credential {
        declared
            .validate()
            .map_err(ProtocolError::invalid_request)?;
    }
    let lowered: Vec<(String, String)> = raw
        .headers
        .iter()
        .map(|(name, value)| (name.to_ascii_lowercase(), value.clone()))
        .collect();
    let pairs: Vec<&str> = raw
        .query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .collect();

    let mut found = Vec::new();
    let Some(declared) = &route.credential else {
        return Ok(EdgeCredentialsResult {
            credentials: Vec::new(),
            context: HttpContextRecord::default(),
            forwarded_headers: lowered,
            forwarded_query: raw.query.clone(),
        });
    };

    for source in &declared.sources {
        match source.location {
            CredentialLocation::Header => {
                // Repeated headers for one source: the first matching header
                // decides presence/validity (matching the Python edge).
                if let Some((_, value)) = lowered
                    .iter()
                    .find(|(name, _)| *name == source.name.to_ascii_lowercase())
                {
                    let mut value = value.trim().to_string();
                    if source.scheme == Some(CredentialScheme::Bearer) {
                        value = match value.split_once(' ') {
                            Some((scheme, token)) if scheme.eq_ignore_ascii_case("bearer") => {
                                token.trim().to_string()
                            }
                            _ => String::new(),
                        };
                    }
                    if !value.is_empty() {
                        found.push(CredentialRecord::new(
                            declared.kind.clone(),
                            CredentialLocation::Header,
                            source.name.to_ascii_lowercase(),
                            value,
                        ));
                    }
                }
            }
            CredentialLocation::Query => {
                // Repeated query parameters for one source: the first matching
                // non-empty value contributes; all occurrences are stripped.
                for pair in &pairs {
                    let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
                    if key == source.name && !value.is_empty() {
                        found.push(CredentialRecord::new(
                            declared.kind.clone(),
                            CredentialLocation::Query,
                            key.to_string(),
                            percent_decode(value),
                        ));
                        break;
                    }
                }
            }
        }
    }

    let header_names: HashSet<String> = declared
        .sources
        .iter()
        .filter(|source| source.location == CredentialLocation::Header)
        .map(|source| source.name.to_ascii_lowercase())
        .collect();
    let query_names: HashSet<&str> = declared
        .sources
        .iter()
        .filter(|source| source.location == CredentialLocation::Query)
        .map(|source| source.name.as_str())
        .collect();

    let forwarded_headers = lowered
        .into_iter()
        .filter(|(name, _)| !header_names.contains(name))
        .collect();
    let forwarded_query = pairs
        .iter()
        .filter(|pair| !query_names.contains(pair.split_once('=').map_or(**pair, |(k, _)| k)))
        .copied()
        .collect::<Vec<_>>()
        .join("&");

    let context = if found.is_empty() {
        HttpContextRecord::default()
    } else {
        HttpContextRecord {
            credential: found.first().cloned(),
            credentials: Some(found.clone()),
        }
    };
    Ok(EdgeCredentialsResult {
        credentials: found,
        context,
        forwarded_headers,
        forwarded_query,
    })
}

/// `%XX` decoding matching the repository edge: `+` is not a space, invalid
/// escapes and invalid UTF-8 are kept verbatim.
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = |c: u8| (c as char).to_digit(16);
            if let (Some(high), Some(low)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((high * 16 + low) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

/// Validate a forwarded request against declared credential sources: none of
/// the declared source names may remain in the forwarded headers/query.
pub fn assert_no_credential_leak(
    route: &RouteDeclaration,
    forwarded_headers: &[(String, String)],
    forwarded_query: &str,
) -> Result<(), ProtocolError> {
    let Some(declared) = &route.credential else {
        return Ok(());
    };
    let header_names: HashSet<String> = declared
        .sources
        .iter()
        .filter(|source| source.location == CredentialLocation::Header)
        .map(|source| source.name.to_ascii_lowercase())
        .collect();
    let query_names: HashSet<&str> = declared
        .sources
        .iter()
        .filter(|source| source.location == CredentialLocation::Query)
        .map(|source| source.name.as_str())
        .collect();
    for (name, _) in forwarded_headers {
        if header_names.contains(&name.to_ascii_lowercase()) {
            return Err(ProtocolError::invalid_request(format!(
                "forwarded request still contains credential source header {name:?}"
            )));
        }
    }
    for pair in forwarded_query.split('&').filter(|pair| !pair.is_empty()) {
        let key = pair.split_once('=').map_or(pair, |(k, _)| k);
        if query_names.contains(key) {
            return Err(ProtocolError::invalid_request(format!(
                "forwarded request still contains credential source query parameter {key:?}"
            )));
        }
    }
    Ok(())
}

/// Check an `http.context` against a route declaration at an optional
/// negotiated minor, following SDK draft revision 9 `check_context`.
pub fn validate_context(
    route: &RouteDeclaration,
    context: &HttpContextRecord,
    minor: Option<u16>,
) -> Result<(), ProtocolError> {
    if let Some(declared) = &route.credential {
        declared.validate().map_err(|reason| {
            ProtocolError::invalid_request(format!("route {} {reason}", route.id))
        })?;
    }
    if let Some(record) = &context.credential {
        if !record.well_formed() {
            return Err(ProtocolError::invalid_request(format!(
                "route {} credential is malformed",
                route.id
            )));
        }
    }
    if let Some(items) = &context.credentials {
        let Some(declared) = &route.credential else {
            return Err(ProtocolError::invalid_request(format!(
                "route {} does not take credential lists",
                route.id
            )));
        };
        if minor.is_some_and(|m| m < 6) {
            return Err(ProtocolError::invalid_request(format!(
                "route {} does not take credential lists",
                route.id
            )));
        }
        if items.is_empty() || items.len() > MAX_CREDENTIAL_SOURCES {
            return Err(ProtocolError::invalid_request(format!(
                "route {} credential list has invalid length",
                route.id
            )));
        }
        let sources: Vec<(CredentialLocation, &str)> = declared
            .sources
            .iter()
            .map(|source| (source.location, source.name.as_str()))
            .collect();
        let mut positions = Vec::with_capacity(items.len());
        for item in items {
            if !item.well_formed() {
                return Err(ProtocolError::invalid_request(format!(
                    "route {} credential list entry is malformed",
                    route.id
                )));
            }
            let source = (item.location, item.name.as_str());
            let Some(position) = sources.iter().position(|declared| *declared == source) else {
                return Err(ProtocolError::invalid_request(format!(
                    "route {} credential list has an undeclared source",
                    route.id
                )));
            };
            if item.kind != declared.kind {
                return Err(ProtocolError::invalid_request(format!(
                    "route {} credential list has an undeclared source",
                    route.id
                )));
            }
            positions.push(position);
        }
        let mut unique = positions.clone();
        unique.sort_unstable();
        unique.dedup();
        if positions.is_empty() || positions != unique {
            return Err(ProtocolError::invalid_request(format!(
                "route {} credential list is not uniquely ordered",
                route.id
            )));
        }
        if context.credential.as_ref() != items.first() {
            return Err(ProtocolError::invalid_request(format!(
                "route {} credential is not the first list entry",
                route.id
            )));
        }
    } else if context.credential.is_some()
        && minor.is_some_and(|m| m >= 6)
        && route
            .credential
            .as_ref()
            .is_some_and(|declared| declared.sources.len() > 1)
    {
        return Err(ProtocolError::invalid_request(format!(
            "route {} ABI 1.6 multi-source credential needs a credentials list",
            route.id
        )));
    }

    if let Some(record) = &context.credential {
        let Some(declared) = &route.credential else {
            return Err(ProtocolError::invalid_request(format!(
                "route {} takes no credential",
                route.id
            )));
        };
        if record.kind != declared.kind
            || !declared
                .sources
                .iter()
                .any(|source| source.location == record.location && source.name == record.name)
        {
            return Err(ProtocolError::invalid_request(format!(
                "route {} credential does not match its declaration",
                route.id
            )));
        }
    }
    Ok(())
}

/// Validate both the ABI feature gate and the route context.
pub fn validate_request_context(
    route: &RouteDeclaration,
    context: &HttpContextRecord,
    abi: Abi,
) -> Result<(), ProtocolError> {
    check_abi_features(abi, context)?;
    validate_context(route, context, Some(abi.minor))
}

/// Validate the direct-stream handler's legacy decision from an ordered
/// credential list, returning the expected HTTP outcome. This models the
/// sanitized M0 canonical/`/emby` cases only; it is not a production handler.
pub fn legacy_direct_stream_status(credentials: &[CredentialRecord]) -> u16 {
    let ticket = credentials
        .iter()
        .find(|item| item.location == CredentialLocation::Query && item.name == "api_key");
    if ticket.is_some_and(|item| item.value == "<ticket>") {
        return 206;
    }
    for item in credentials
        .iter()
        .filter(|item| item.location == CredentialLocation::Header)
    {
        match item.name.as_str() {
            "x-emby-token" => {
                return if item.value == "<media-browser-token>" {
                    206
                } else {
                    401
                };
            }
            "authorization" => {
                return if item.value.contains("Token=\"<media-browser-token>\"") {
                    206
                } else {
                    401
                };
            }
            _ => {}
        }
    }
    401
}

/// Redact every credential value from a serialized frame as logs may see it.
pub fn log_view_value(frame: &Value) -> Value {
    let mut view = frame.clone();
    if let Some(credential) = view
        .pointer_mut("/payload/context/credential")
        .and_then(Value::as_object_mut)
    {
        if credential.contains_key("value") {
            credential.insert("value".to_string(), Value::String(REDACTED.to_string()));
        }
    }
    if let Some(items) = view
        .pointer_mut("/payload/context/credentials")
        .and_then(Value::as_array_mut)
    {
        for item in items {
            if let Some(object) = item.as_object_mut() {
                if object.contains_key("value") {
                    object.insert("value".to_string(), Value::String(REDACTED.to_string()));
                }
            }
        }
    }
    view
}

/// Deserializes any JSON, refusing duplicate object keys at every depth.
struct NoDuplicates;

impl<'de> Deserialize<'de> for NoDuplicates {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = NoDuplicates;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("JSON")
            }
            fn visit_bool<E>(self, _: bool) -> Result<NoDuplicates, E> {
                Ok(NoDuplicates)
            }
            fn visit_i64<E>(self, _: i64) -> Result<NoDuplicates, E> {
                Ok(NoDuplicates)
            }
            fn visit_u64<E>(self, _: u64) -> Result<NoDuplicates, E> {
                Ok(NoDuplicates)
            }
            fn visit_f64<E: serde::de::Error>(self, value: f64) -> Result<NoDuplicates, E> {
                if value.is_finite() {
                    Ok(NoDuplicates)
                } else {
                    Err(E::custom("non-finite number"))
                }
            }
            fn visit_str<E>(self, _: &str) -> Result<NoDuplicates, E> {
                Ok(NoDuplicates)
            }
            fn visit_unit<E>(self) -> Result<NoDuplicates, E> {
                Ok(NoDuplicates)
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<NoDuplicates, A::Error> {
                while seq.next_element::<NoDuplicates>()?.is_some() {}
                Ok(NoDuplicates)
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<NoDuplicates, A::Error> {
                let mut seen = HashSet::new();
                while let Some(key) = map.next_key::<String>()? {
                    if !seen.insert(key) {
                        return Err(serde::de::Error::custom("duplicate JSON object key"));
                    }
                    map.next_value::<NoDuplicates>()?;
                }
                Ok(NoDuplicates)
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

const MAX_NUMBER_CHARS: usize = 1024;

fn numbers_within_limit(value: &Value) -> bool {
    match value {
        Value::Number(number) => number.to_string().chars().count() <= MAX_NUMBER_CHARS,
        Value::Array(items) => items.iter().all(numbers_within_limit),
        Value::Object(map) => map.values().all(numbers_within_limit),
        _ => true,
    }
}

/// Strict JSON at the capability boundary: valid JSON only, no duplicate
/// object keys at any depth, no non-finite numbers, no trailing bytes and no
/// number token over 1024 characters. Member order and exact number tokens
/// are preserved by the enabled `serde_json` features.
pub fn strict_parse(text: &str) -> Result<Value, String> {
    serde_json::from_str::<NoDuplicates>(text)
        .map_err(|error| format!("not strict JSON: {error}"))?;
    let value =
        serde_json::from_str::<Value>(text).map_err(|error| format!("not strict JSON: {error}"))?;
    if !numbers_within_limit(&value) {
        return Err(format!(
            "a number token exceeds {MAX_NUMBER_CHARS} characters"
        ));
    }
    Ok(value)
}

/// Parse strict JSON and deserialize a typed wire record.
pub fn parse_strict<T: DeserializeOwned>(text: &str) -> Result<T, HarnessError> {
    let value = strict_parse(text).map_err(HarnessError::new)?;
    serde_json::from_value(value).map_err(HarnessError::from)
}

/// Compact, order-preserving serialization of a parsed wire value.
pub fn encode_wire(value: &Value) -> Result<String, HarnessError> {
    serde_json::to_string(value).map_err(HarnessError::from)
}

/// Build an ordered object from a JSON object while preserving entry order.
pub fn object_entries(map: &Map<String, Value>) -> Vec<(String, Value)> {
    map.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
}
