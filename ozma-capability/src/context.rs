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

/// Context of a forwarded `http` request. Empty on an `auth: none` route;
/// otherwise the principal and the scopes granted to it (unexpanded).
/// `scopes` appears exactly when `principal` does, `session` only with a
/// principal.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<Principal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes: Option<Vec<Scope>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionId>,
}

impl HttpContext {
    /// An authenticated context.
    pub fn authenticated(principal: Principal, scopes: Vec<Scope>, session: Option<SessionId>) -> Self {
        Self {
            principal: Some(principal),
            scopes: Some(scopes),
            session,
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
}
