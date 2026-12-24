// SPDX-License-Identifier: AGPL-3.0-only
//! The authority the core attaches to forwarded requests.
//!
//! `principal.id` and `session` are unqualified text in draft 1. They are
//! opaque newtypes here so that the pending move to qualified `{mesh, id}`
//! references changes their representation, not every call site. Code must
//! not parse them or compare them across meshes.

use serde::{Deserialize, Serialize};

use crate::scopes::Scope;

fn text_ok(s: &str) -> bool {
    !s.is_empty() && s.chars().count() <= 256
}

/// Opaque principal identifier (pending qualified `{mesh, id}`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PrincipalId(String);

impl PrincipalId {
    /// `None` unless 1 to 256 characters.
    pub fn new(id: impl Into<String>) -> Option<Self> {
        let id = id.into();
        text_ok(&id).then_some(Self(id))
    }

    /// The draft-1 wire text. Do not parse it.
    pub fn as_wire(&self) -> &str {
        &self.0
    }
}

/// Opaque session identifier (pending qualified `{mesh, id}`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionId(String);

impl SessionId {
    pub fn new(id: impl Into<String>) -> Option<Self> {
        let id = id.into();
        text_ok(&id).then_some(Self(id))
    }

    pub fn as_wire(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrincipalKind {
    User,
    Node,
    Service,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Principal {
    pub kind: PrincipalKind,
    pub id: PrincipalId,
}

/// `{capability, generation}` naming a caller or publisher.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Caller {
    pub capability: String,
    pub generation: u64,
}

/// How the edge authenticated a principal (ABI 1.1 `auth_method`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMethod {
    Password,
    Jwt,
    BrowserSession,
    NodeCredential,
    ClientCert,
    Wireguard,
    ShareGrant,
    None,
}

impl AuthMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            AuthMethod::Password => "password",
            AuthMethod::Jwt => "jwt",
            AuthMethod::BrowserSession => "browser_session",
            AuthMethod::NodeCredential => "node_credential",
            AuthMethod::ClientCert => "client_cert",
            AuthMethod::Wireguard => "wireguard",
            AuthMethod::ShareGrant => "share_grant",
            AuthMethod::None => "none",
        }
    }
}

/// The TLS client certificate the edge verified (ABI 1.1 `client_cert`):
/// the DER leaf in base64 and its SHA-256 in lowercase hex.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientCert {
    pub der_b64: String,
    pub sha256: String,
}

impl ClientCert {
    /// From the DER bytes.
    pub fn from_der(der: &[u8]) -> Self {
        use sha2::Digest;
        let digest = sha2::Sha256::digest(der);
        Self {
            der_b64: crate::wire::b64_encode(der),
            sha256: digest.iter().map(|b| format!("{b:02x}")).collect(),
        }
    }

    /// The schema: `sha256` is 64 lowercase hex digits.
    pub fn well_formed(&self) -> bool {
        self.sha256.len() == 64 && self.sha256.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }
}

/// Context of a forwarded `http` request. Empty on an `auth: none` route
/// (except `client_cert` on a `client_cert` route); otherwise the principal
/// and the scopes granted to it (unexpanded). `scopes` appears exactly when
/// `principal` does, `session` and `auth_method` only with a principal.
/// `auth_method` and `client_cert` are ABI 1.1 and never travel on a 1.0
/// connection.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<Principal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes: Option<Vec<Scope>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_method: Option<AuthMethod>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_cert: Option<ClientCert>,
    /// ABI 1.2: the credential of a credential route, from the first
    /// present source the route declares. Its value is a secret
    /// ([`Credential`] never shows it). On ABI 1.6 this equals the first
    /// entry of `credentials`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<Credential>,
    /// ABI 1.6: every present value from a credential route's declared
    /// sources, in declaration order. Omitted when no source is present.
    /// Never travels on a connection below 1.6.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credentials: Option<Vec<Credential>>,
    /// ABI 1.4, only on a `browser_session: optional` route: the request
    /// carried an `ozma_session` naming no valid session. Always `true`
    /// when present, never beside a principal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_failed: Option<bool>,
    /// ABI 1.5, supplied only from core-owned session metadata. Unix
    /// milliseconds of verified end-user authentication; never synthesized
    /// from session creation or token issuance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authenticated_at_ms: Option<u64>,
}

/// `context.credential` (ABI 1.2): `{kind, in, name, value}`. The value is
/// a secret: `Debug` shows it redacted, and nothing logs it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Credential {
    pub kind: String,
    #[serde(rename = "in")]
    pub in_: crate::manifest::CredentialIn,
    pub name: String,
    pub value: String,
}

/// What logs show instead of a credential value.
pub const REDACTED: &str = "<redacted>";

impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credential")
            .field("kind", &self.kind)
            .field("in", &self.in_)
            .field("name", &self.name)
            .field("value", &REDACTED)
            .finish()
    }
}

impl Credential {
    /// The schema: kind `[a-z0-9][a-z0-9_-]{0,63}`, name
    /// `[A-Za-z0-9._~-]{1,64}`, value 1 to 4096 characters.
    pub fn well_formed(&self) -> bool {
        let k = self.kind.as_bytes();
        let n = self.name.as_bytes();
        !k.is_empty()
            && k.len() <= 64
            && (k[0].is_ascii_lowercase() || k[0].is_ascii_digit())
            && k.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
            && !n.is_empty()
            && n.len() <= 64
            && n.iter().all(|b| b.is_ascii_alphanumeric() || b"._~-".contains(b))
            && (1..=4096).contains(&self.value.chars().count())
    }
}

/// A frame as a log may show it: every `payload.context.credential` and
/// `payload.context.credentials` entry has its `value` replaced by
/// [`REDACTED`]; `kind`, `in` and `name` stay. Malformed shapes are
/// redacted as a whole rather than trusted or allowed to panic.
pub fn log_view(frame: &serde_json::Value) -> serde_json::Value {
    fn redact_credential(c: &mut serde_json::Value) {
        match c {
            serde_json::Value::Object(m) => {
                for (key, value) in m.iter_mut() {
                    let keep = matches!(key.as_str(), "kind" | "in" | "name")
                        && matches!(value, serde_json::Value::String(_));
                    if !keep {
                        *value = serde_json::Value::String(REDACTED.into());
                    }
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    redact_credential(item);
                }
            }
            other => *other = serde_json::Value::String(REDACTED.into()),
        }
    }
    let mut v = frame.clone();
    let Some(context) = v.pointer_mut("/payload/context").and_then(serde_json::Value::as_object_mut) else {
        return v;
    };
    if let Some(c) = context.get_mut("credential") {
        redact_credential(c);
    }
    if let Some(list) = context.get_mut("credentials") {
        match list {
            serde_json::Value::Array(items) => {
                for item in items {
                    redact_credential(item);
                }
            }
            other => redact_credential(other),
        }
    }
    v
}

impl HttpContext {
    /// An authenticated context.
    pub fn authenticated(principal: Principal, scopes: Vec<Scope>, session: Option<SessionId>) -> Self {
        Self {
            principal: Some(principal),
            scopes: Some(scopes),
            session,
            ..Self::default()
        }
    }

    /// The empty context of an `auth: none` route.
    pub fn anonymous() -> Self {
        Self::default()
    }

    /// The schema's dependentRequired rule.
    pub fn well_formed(&self) -> bool {
        self.principal.is_some() == self.scopes.is_some()
            && (self.session.is_none() || self.principal.is_some())
            && (self.auth_method.is_none() || self.principal.is_some())
            && (self.authenticated_at_ms.is_none_or(|_| {
                self.principal.is_some()
                    && self.session.is_some()
                    && self.auth_method == Some(AuthMethod::BrowserSession)
            }))
            && self.client_cert.as_ref().is_none_or(ClientCert::well_formed)
            && self.credential.as_ref().is_none_or(Credential::well_formed)
            && self.credentials.as_ref().is_none_or(|cs| {
                (1..=4).contains(&cs.len()) && cs.iter().all(Credential::well_formed)
            })
            && self.auth_failed.is_none_or(|f| {
                f && self.principal.is_none() && self.scopes.is_none() && self.session.is_none() && self.auth_method.is_none()
            })
    }

    /// The same context without the fields of a newer minor: the ABI 1.1
    /// fields on a 1.0 connection, `credential` below 1.2, `auth_failed`
    /// below 1.4, `authenticated_at_ms` below 1.5, `credentials` below 1.6.
    pub fn for_minor(mut self, minor: u32) -> Self {
        if minor < 1 {
            self.auth_method = None;
            self.client_cert = None;
        }
        if minor < 2 {
            self.credential = None;
        }
        if minor < 4 {
            self.auth_failed = None;
        }
        if minor < 5 {
            self.authenticated_at_ms = None;
        }
        if minor < 6 {
            if minor >= 2 && self.credential.is_none() {
                self.credential = self.credentials.as_ref().and_then(|cs| cs.first().cloned());
            }
            self.credentials = None;
        }
        self
    }
}

#[cfg(test)]
mod authenticated_at_tests {
    use super::*;

    fn authenticated_context() -> HttpContext {
        HttpContext {
            principal: Some(Principal { kind: PrincipalKind::User, id: PrincipalId::new("alice").unwrap() }),
            scopes: Some(vec![Scope::Read]),
            session: Some(SessionId::new("session-1").unwrap()),
            auth_method: Some(AuthMethod::BrowserSession),
            authenticated_at_ms: Some(1_700_000_000_123),
            ..HttpContext::default()
        }
    }

    #[test]
    fn auth_time_requires_session_and_browser_authentication() {
        let mut context = authenticated_context();
        assert!(context.well_formed());
        context.session = None;
        assert!(!context.well_formed());
        context = authenticated_context();
        context.auth_method = Some(AuthMethod::Jwt);
        assert!(!context.well_formed());
    }

    #[test]
    fn auth_time_is_optional_and_removed_for_old_abi() {
        let context = authenticated_context();
        assert_eq!(context.clone().for_minor(4).authenticated_at_ms, None);
        assert_eq!(context.for_minor(5).authenticated_at_ms, Some(1_700_000_000_123));
        let legacy: HttpContext = serde_json::from_value(serde_json::json!({
            "principal": {"kind":"user", "id":"alice"},
            "scopes":["read"], "session":"session-1", "auth_method":"browser_session"
        })).unwrap();
        assert_eq!(legacy.authenticated_at_ms, None);
    }
}

/// Context of a routed `rpc`. `principal` and `scopes` appear only for a
/// verified `on_behalf_of`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RpcContext {
    pub caller: Caller,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<Principal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes: Option<Vec<Scope>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionId>,
    /// ABI 1.1: copied with the principal of a verified `on_behalf_of`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_method: Option<AuthMethod>,
}

impl RpcContext {
    /// The schema's dependentRequired rule.
    pub fn well_formed(&self) -> bool {
        self.principal.is_some() == self.scopes.is_some()
            && (self.session.is_none() || self.principal.is_some())
            && (self.auth_method.is_none() || self.principal.is_some())
    }
}

/// Publisher of an event: the core or a capability generation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Publisher {
    Core(CoreLiteral),
    Capability(Caller),
}

/// The literal string `"core"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoreLiteral;

impl Serialize for CoreLiteral {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str("core")
    }
}

impl<'de> Deserialize<'de> for CoreLiteral {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        if s == "core" {
            Ok(CoreLiteral)
        } else {
            Err(serde::de::Error::custom("publisher must be \"core\" or a caller"))
        }
    }
}

/// Context of an event delivery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventContext {
    pub publisher: Publisher,
    pub seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dropped: Option<u64>,
}

/// The authority copied by a verified `on_behalf_of`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delegated {
    pub principal: Principal,
    pub scopes: Vec<Scope>,
    pub session: Option<SessionId>,
    pub auth_method: Option<AuthMethod>,
}
