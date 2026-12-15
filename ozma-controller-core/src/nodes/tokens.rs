// SPDX-License-Identifier: AGPL-3.0-only
//! Per-node bearer tokens with revocation tombstones (`controller/node_tokens.py`).
//!
//! The store is part of the registry state and is persisted with it
//! ([`super::store`]). Tokens never appear in metadata, views or events.

use std::collections::{BTreeMap, BTreeSet};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Where a stored token came from. `manual` exists only in files written by
/// hand or imported from Python.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TokenSource {
    Enrollment,
    Registration,
    Rotation,
    Manual,
}

impl TokenSource {
    pub fn as_str(self) -> &'static str {
        match self {
            TokenSource::Enrollment => "enrollment",
            TokenSource::Registration => "registration",
            TokenSource::Rotation => "rotation",
            TokenSource::Manual => "manual",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TokenEntry {
    pub token: String,
    pub source: TokenSource,
    /// `time.time()` of the last change.
    pub updated_at: f64,
}

/// Token-free metadata for API responses (`NodeTokenStore.metadata`).
#[derive(Debug, Clone, PartialEq)]
pub struct TokenMetadata {
    pub node_id: String,
    pub configured: bool,
    pub revoked: bool,
    pub source: Option<TokenSource>,
    pub updated_at: Option<f64>,
}

impl TokenMetadata {
    pub fn to_json(&self) -> serde_json::Map<String, Value> {
        let mut m = serde_json::Map::new();
        m.insert("node_id".into(), json!(self.node_id));
        m.insert("configured".into(), json!(self.configured));
        m.insert("revoked".into(), json!(self.revoked));
        m.insert("source".into(), json!(self.source.map(TokenSource::as_str)));
        m.insert("updated_at".into(), json!(self.updated_at));
        m
    }
}

/// Node ID → token, plus the set of revoked node IDs.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TokenStore {
    #[serde(default)]
    pub nodes: BTreeMap<String, TokenEntry>,
    #[serde(default)]
    pub revoked: BTreeSet<String>,
}

/// Constant-time byte comparison (length leaks, content does not).
pub(crate) fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// `secrets.token_urlsafe(32)`: 32 random bytes, URL-safe base64 without padding.
pub fn generate_token() -> String {
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes).expect("OS random source");
    URL_SAFE_NO_PAD.encode(bytes)
}

impl TokenStore {
    /// The active token, or `None` when none is stored or it is revoked.
    pub fn get(&self, node_id: &str) -> Option<&str> {
        if self.revoked.contains(node_id) {
            return None;
        }
        self.nodes.get(node_id).map(|e| e.token.as_str()).filter(|t| !t.is_empty())
    }

    pub fn is_revoked(&self, node_id: &str) -> bool {
        self.revoked.contains(node_id)
    }

    /// Whether the store knows the node at all (a token or a tombstone).
    pub fn knows(&self, node_id: &str) -> bool {
        self.nodes.contains_key(node_id) || self.revoked.contains(node_id)
    }

    /// The node whose active token matches, compared in constant time per entry.
    pub fn find_by_token(&self, token: &str) -> Option<&str> {
        let candidate = token.trim();
        if candidate.is_empty() {
            return None;
        }
        let mut found = None;
        for (node_id, entry) in &self.nodes {
            if self.revoked.contains(node_id) {
                continue;
            }
            if ct_eq(entry.token.as_bytes(), candidate.as_bytes()) && found.is_none() {
                found = Some(node_id.as_str());
            }
        }
        found
    }

    pub fn metadata(&self, node_id: &str) -> TokenMetadata {
        if self.revoked.contains(node_id) {
            return TokenMetadata {
                node_id: node_id.into(),
                configured: false,
                revoked: true,
                source: None,
                updated_at: None,
            };
        }
        match self.nodes.get(node_id) {
            None => TokenMetadata {
                node_id: node_id.into(),
                configured: false,
                revoked: false,
                source: None,
                updated_at: None,
            },
            Some(e) => TokenMetadata {
                node_id: node_id.into(),
                configured: true,
                revoked: false,
                source: Some(e.source),
                updated_at: Some(e.updated_at).filter(|t| *t != 0.0),
            },
        }
    }

    /// Store or rotate a token; clears a tombstone. `true` when the store changed.
    pub fn set(&mut self, node_id: &str, token: &str, source: TokenSource, now: f64) -> bool {
        let token = token.trim();
        if node_id.is_empty() || token.is_empty() {
            return false;
        }
        if let Some(current) = self.nodes.get(node_id) {
            if current.token == token && current.source == source && !self.revoked.contains(node_id) {
                return false;
            }
        }
        self.revoked.remove(node_id);
        self.nodes.insert(
            node_id.into(),
            TokenEntry {
                token: token.into(),
                source,
                updated_at: now,
            },
        );
        true
    }

    /// Revoke with a tombstone. `true` when state changed.
    pub fn clear(&mut self, node_id: &str) -> bool {
        let had_token = self.nodes.contains_key(node_id);
        if !had_token && self.revoked.contains(node_id) {
            return false;
        }
        self.nodes.remove(node_id);
        self.revoked.insert(node_id.into());
        true
    }

    /// Delete the token and the tombstone (node cleanup). `true` when state changed.
    pub fn forget(&mut self, node_id: &str) -> bool {
        let had = self.nodes.remove(node_id).is_some();
        let was_revoked = self.revoked.remove(node_id);
        had || was_revoked
    }

    /// `node_tokens.json` content in the Python layout (version 1).
    pub fn python_json(&self) -> Value {
        let nodes: serde_json::Map<String, Value> = self
            .nodes
            .iter()
            .map(|(id, e)| {
                (
                    id.clone(),
                    json!({"token": e.token, "source": e.source.as_str(), "updated_at": e.updated_at}),
                )
            })
            .collect();
        json!({"version": 1, "nodes": nodes, "revoked": self.revoked.iter().collect::<Vec<_>>()})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tombstone_hides_token_until_set_or_forget() {
        let mut s = TokenStore::default();
        assert!(s.set("n", "t1", TokenSource::Registration, 1.0));
        assert!(!s.set("n", "t1", TokenSource::Registration, 2.0));
        assert!(s.set("n", "t1", TokenSource::Rotation, 2.0));
        assert_eq!(s.find_by_token("t1"), Some("n"));
        assert!(s.clear("n"));
        assert!(!s.clear("n"));
        assert_eq!(s.get("n"), None);
        assert_eq!(s.find_by_token("t1"), None);
        assert!(s.metadata("n").revoked);
        assert!(s.set("n", "t2", TokenSource::Rotation, 3.0));
        assert!(!s.is_revoked("n"));
        assert!(s.clear("n"));
        assert!(s.forget("n"));
        assert!(!s.forget("n"));
        assert!(!s.knows("n"));
    }

    #[test]
    fn blank_tokens_are_not_stored() {
        let mut s = TokenStore::default();
        assert!(!s.set("n", "   ", TokenSource::Rotation, 1.0));
        assert!(s.find_by_token(" ").is_none());
    }

    #[test]
    fn generated_tokens_are_43_urlsafe_chars() {
        let t = generate_token();
        assert_eq!(t.len(), 43);
        assert!(t.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
        assert_ne!(t, generate_token());
    }
}
