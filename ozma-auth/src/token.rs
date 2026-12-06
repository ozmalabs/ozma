// SPDX-License-Identifier: AGPL-3.0-only
//! Scoped, signed session tokens.
//!
//! A token is `st3-hs256.<base64url claims>.<base64url MAC>`. The MAC covers
//! the domain separator and the exact profile and claims segments, including
//! the dot between them. The profile identifies both the format and MAC suite.
//! The payload is a JSON [`TokenClaims`]. Tokens are short-lived, bound to one
//! issuer, audience, purpose, key id, session, client, and (optionally) node,
//! and carry the permissions granted for that session.
//!
//! Verification is constant-time with respect to the MAC (`hmac` uses
//! `subtle` internally). Malformed, tampered, mis-bound, or wrong-policy
//! tokens return `token.invalid`; an otherwise valid token past its expiry
//! returns `token.expired`.
//!
//! # Profile cutover
//!
//! `st2-hs256` and the older profile-less envelope are rejected explicitly.
//! There is no dual-read window: a client or controller that still holds an
//! `st2` token must request a fresh `st3` token. This is the one-release
//! rollback boundary — the previous release can still verify tokens it issued,
//! but this release never accepts them.
//!
//! # Key rotation
//!
//! [`TokenIssuer`] signs with one active key id. [`TokenVerifier`] accepts a
//! set of `{kid -> secret}` entries so a new key can be introduced before the
//! issuer switches to it, then the old key is removed after the longest token
//! TTL. A key id that is not in the verifier set (including a retired one) is
//! rejected as `token.invalid`.
//!
//! Neither [`TokenIssuer`] nor [`TokenVerifier`] exposes its secret through
//! `Debug`, and no method logs a token.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use hmac::{Hmac, Mac};
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use ozma_protocol::codes;
use ozma_protocol::{ApiError, ClientId, NodeId, PermissionSet, Result, SessionId};

type HmacSha256 = Hmac<Sha256>;

/// Domain separator so these MACs cannot be confused with another protocol.
const MAC_DOMAIN: &[u8] = b"ozma-session-token\0";
/// Current token profile. The profile string is authenticated as part of the
/// signed prefix, so it cannot be downgraded without breaking the MAC.
const TOKEN_PROFILE: &str = "st3-hs256";
/// Recognized profiles that are no longer accepted. They are kept explicit so
/// the verifier reports a cutover error rather than a generic parse failure.
const RETIRED_TOKEN_PROFILES: &[&str] = &["st2-hs256"];
/// Default issuer claim written by [`TokenIssuer`].
pub const DEFAULT_TOKEN_ISSUER: &str = "ozma";
/// Default audience claim. Nodes expect session media tokens addressed to them.
pub const DEFAULT_TOKEN_AUDIENCE: &str = "ozma-node";
/// Default purpose claim for session media tokens.
pub const DEFAULT_TOKEN_PURPOSE: &str = "session.media";
/// Default key id for a single-key deployment.
pub const DEFAULT_TOKEN_KID: &str = "k1";
/// Default replay-cache retention. Set this to at least the longest session
/// token TTL if strict single-use is required.
pub const DEFAULT_REPLAY_CACHE_TTL_SECONDS: u64 = 3_600;
/// Default maximum number of nonces retained by the replay cache.
pub const DEFAULT_REPLAY_CACHE_MAX_ENTRIES: usize = 4_096;
/// Maximum encoded token size accepted from an untrusted caller.
///
/// Session claims are intentionally small; bounding the complete token keeps
/// verification from spending unbounded CPU and memory on malformed input.
pub const MAX_TOKEN_BYTES: usize = 64 * 1024;

const MAX_POLICY_FIELD_BYTES: usize = 128;
const MAX_NONCE_BYTES: usize = 128;

/// The exact issuer/audience/purpose policy a token must carry.
///
/// Issuers stamp these values into every token and verifiers require an exact
/// match. They are not secrets, but a mismatch means the token was minted for
/// a different deployment or token class.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenPolicy {
    /// Issuer (`iss`) claim.
    pub issuer: String,
    /// Audience (`aud`) claim.
    pub audience: String,
    /// Purpose claim. Session media tokens use [`DEFAULT_TOKEN_PURPOSE`].
    pub purpose: String,
}

impl TokenPolicy {
    /// Build a policy from explicit values.
    pub fn new(
        issuer: impl Into<String>,
        audience: impl Into<String>,
        purpose: impl Into<String>,
    ) -> Self {
        Self {
            issuer: issuer.into(),
            audience: audience.into(),
            purpose: purpose.into(),
        }
    }
}

impl Default for TokenPolicy {
    fn default() -> Self {
        Self {
            issuer: DEFAULT_TOKEN_ISSUER.to_owned(),
            audience: DEFAULT_TOKEN_AUDIENCE.to_owned(),
            purpose: DEFAULT_TOKEN_PURPOSE.to_owned(),
        }
    }
}

/// The signed payload of a session token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenClaims {
    /// The session this token authorizes.
    pub session_id: SessionId,
    /// The paired client that presented the token.
    pub client_id: ClientId,
    /// Token issuer. The issuer overwrites this with its configured policy.
    pub iss: String,
    /// Intended audience. The issuer overwrites this with its configured policy.
    pub aud: String,
    /// Identifier of the HMAC key that signed the token.
    pub kid: String,
    /// Token purpose. The issuer overwrites this with its configured policy.
    pub purpose: String,
    /// Optional node binding. A token issued for one node must not verify on
    /// another.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<NodeId>,
    /// Permissions granted for the session. This is a subset of the client's
    /// long-lived grant.
    pub permissions: PermissionSet,
    /// Issue time, seconds since the Unix epoch.
    pub issued_at: u64,
    /// Expiry time, seconds since the Unix epoch. Tokens expire at
    /// `now >= expires_at`.
    pub expires_at: u64,
    /// Single-use random value. Lets a verifier with replay state detect reuse;
    /// every issued token gets a fresh nonce.
    pub nonce: String,
}

impl TokenClaims {
    /// Build claims with a fresh random nonce.
    ///
    /// The issuer/audience/key-id/purpose fields start empty and are stamped by
    /// [`TokenIssuer::issue`] or [`TokenIssuer::issue_new`].
    pub fn new(
        session_id: impl Into<SessionId>,
        client_id: impl Into<ClientId>,
        permissions: PermissionSet,
        issued_at: u64,
        expires_at: u64,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            client_id: client_id.into(),
            iss: String::new(),
            aud: String::new(),
            kid: String::new(),
            purpose: String::new(),
            node_id: None,
            permissions,
            issued_at,
            expires_at,
            nonce: generate_nonce(),
        }
    }

    /// Bind the claims to a node.
    pub fn with_node_id(mut self, node_id: impl Into<NodeId>) -> Self {
        self.node_id = Some(node_id.into());
        self
    }

    /// Replace the generated nonce, primarily for deterministic tests.
    pub fn with_nonce(mut self, nonce: impl Into<String>) -> Self {
        self.nonce = nonce.into();
        self
    }

    /// Require this token to be bound to the given session and client.
    ///
    /// Node binding is checked by [`TokenVerifier::verify_for_node`]. This
    /// method is the call-site check that the token presented in a `Hello`
    /// belongs to the session and client the node is about to serve.
    pub fn ensure_session_binding(
        &self,
        session_id: &SessionId,
        client_id: &ClientId,
    ) -> Result<()> {
        if &self.session_id != session_id {
            return Err(invalid(format!(
                "Session token is bound to session {}, not {session_id}",
                self.session_id
            )));
        }
        if &self.client_id != client_id {
            return Err(invalid(format!(
                "Session token is bound to client {}, not {client_id}",
                self.client_id
            )));
        }
        Ok(())
    }
}

/// Issues tokens with a shared secret.
#[derive(Clone)]
pub struct TokenIssuer {
    key_id: String,
    policy: TokenPolicy,
    secret: Vec<u8>,
}

impl fmt::Debug for TokenIssuer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenIssuer")
            .field("key_id", &self.key_id)
            .field("policy", &self.policy)
            .field("secret", &"[redacted]")
            .finish()
    }
}

impl TokenIssuer {
    /// Create an issuer using the default policy and key id.
    ///
    /// Production callers should use at least 32 random bytes per node or
    /// controller; tests may use a short literal.
    pub fn new(secret: impl AsRef<[u8]>) -> Self {
        Self {
            key_id: DEFAULT_TOKEN_KID.to_owned(),
            policy: TokenPolicy::default(),
            secret: secret.as_ref().to_vec(),
        }
    }

    /// Replace the issuer/audience/purpose this issuer stamps into tokens.
    pub fn with_policy(mut self, policy: TokenPolicy) -> Self {
        self.policy = policy;
        self
    }

    /// Select the key id this issuer signs with.
    ///
    /// During rotation, point this at the new key while the verifier still
    /// accepts both key ids.
    pub fn with_key_id(mut self, key_id: impl Into<String>) -> Self {
        self.key_id = key_id.into();
        self
    }

    /// The key id this issuer signs with.
    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    /// The issuer/audience/purpose this issuer stamps into tokens.
    pub fn policy(&self) -> &TokenPolicy {
        &self.policy
    }

    /// Sign an exact set of claims. This is deterministic apart from the nonce
    /// the caller supplies.
    ///
    /// The issuer/audience/key-id/purpose fields are overwritten with this
    /// issuer's policy before signing; they are never taken from the caller.
    pub fn issue(&self, claims: &TokenClaims) -> Result<String> {
        let claims = self.apply_policy(claims);
        self.sign_claims(&claims)
    }

    /// Build claims for a fresh session token with a generated nonce, sign
    /// them, and return both the token and the stamped claims.
    ///
    /// `node_id` binds the token to one node; pass `None` only for deployments
    /// that verify with [`TokenVerifier::verify`] instead of
    /// [`TokenVerifier::verify_for_node`].
    pub fn issue_new(
        &self,
        session_id: impl Into<SessionId>,
        client_id: impl Into<ClientId>,
        node_id: Option<NodeId>,
        permissions: PermissionSet,
        ttl_seconds: u64,
        now: u64,
    ) -> Result<(String, TokenClaims)> {
        let mut claims = TokenClaims::new(
            session_id,
            client_id,
            permissions,
            now,
            now.saturating_add(ttl_seconds),
        );
        claims.node_id = node_id;
        let claims = self.apply_policy(&claims);
        let token = self.sign_claims(&claims)?;
        Ok((token, claims))
    }

    fn apply_policy(&self, claims: &TokenClaims) -> TokenClaims {
        let mut claims = claims.clone();
        claims.iss = self.policy.issuer.clone();
        claims.aud = self.policy.audience.clone();
        claims.kid = self.key_id.clone();
        claims.purpose = self.policy.purpose.clone();
        claims
    }

    fn sign_claims(&self, claims: &TokenClaims) -> Result<String> {
        if let Some(problem) = claims_problem(claims) {
            return Err(ApiError::invalid(format!(
                "cannot issue session token: {problem}"
            )));
        }

        let json = serde_json::to_vec(claims)
            .map_err(|error| ApiError::internal(format!("cannot encode token claims: {error}")))?;
        let payload = URL_SAFE_NO_PAD.encode(json);
        let signed = format!("{TOKEN_PROFILE}.{payload}");
        let signature = self.sign(signed.as_bytes())?;

        Ok(format!(
            "{signed}.{}",
            URL_SAFE_NO_PAD.encode(signature.as_slice())
        ))
    }

    fn sign(&self, payload: &[u8]) -> Result<Vec<u8>> {
        let mut mac = HmacSha256::new_from_slice(&self.secret).map_err(|_| {
            ApiError::internal("the configured token secret cannot be used for HMAC-SHA256")
        })?;
        mac.update(MAC_DOMAIN);
        mac.update(payload);
        Ok(mac.finalize().into_bytes().to_vec())
    }
}

/// Verifies tokens with one or more trusted keys and an exact policy.
#[derive(Clone)]
pub struct TokenVerifier {
    keys: BTreeMap<String, Vec<u8>>,
    policy: TokenPolicy,
    clock_skew_seconds: u64,
    /// Optional bounded nonce cache. Disabled by default because a stateless
    /// verifier cannot detect replay; deployments that can keep state should
    /// enable it and keep token TTLs short.
    replay: Option<Arc<Mutex<NonceReplayCache>>>,
}

impl fmt::Debug for TokenVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenVerifier")
            .field("keys", &self.keys.keys().collect::<Vec<_>>())
            .field("policy", &self.policy)
            .field("clock_skew_seconds", &self.clock_skew_seconds)
            .field("replay_cache", &self.replay.is_some())
            .finish()
    }
}

impl TokenVerifier {
    /// Create a verifier with one key under [`DEFAULT_TOKEN_KID`] and the
    /// default policy. `clock_skew_seconds` defaults to 60.
    pub fn new(secret: impl AsRef<[u8]>) -> Self {
        Self::from_keys([(DEFAULT_TOKEN_KID, secret)])
    }

    /// Create a verifier from an explicit `{kid -> secret}` set.
    ///
    /// Include the outgoing key during a rotation overlap and drop it once all
    /// tokens it signed have expired.
    pub fn from_keys<I, K, S>(keys: I) -> Self
    where
        I: IntoIterator<Item = (K, S)>,
        K: Into<String>,
        S: AsRef<[u8]>,
    {
        let keys = keys
            .into_iter()
            .map(|(kid, secret)| (kid.into(), secret.as_ref().to_vec()))
            .collect();
        Self {
            keys,
            policy: TokenPolicy::default(),
            clock_skew_seconds: 60,
            replay: None,
        }
    }

    /// Require an exact issuer/audience/purpose match.
    pub fn with_policy(mut self, policy: TokenPolicy) -> Self {
        self.policy = policy;
        self
    }

    /// Add another trusted key id, for rotation overlaps.
    pub fn with_key(mut self, key_id: impl Into<String>, secret: impl AsRef<[u8]>) -> Self {
        self.keys.insert(key_id.into(), secret.as_ref().to_vec());
        self
    }

    /// Tolerate a small amount of clock difference for `issued_at`.
    pub fn with_clock_skew(mut self, seconds: u64) -> Self {
        self.clock_skew_seconds = seconds;
        self
    }

    /// Enable a bounded nonce replay cache.
    ///
    /// Entries are retained until the token expires or `ttl_seconds` passes,
    /// whichever is sooner. When `max_entries` is reached the entry closest to
    /// expiry is evicted, so the cache is best-effort under extreme load; it is
    /// not a substitute for short token TTLs or durable single-use state.
    pub fn with_replay_cache(mut self, ttl_seconds: u64, max_entries: usize) -> Self {
        self.replay = Some(Arc::new(Mutex::new(NonceReplayCache::new(
            ttl_seconds,
            max_entries,
        ))));
        self
    }

    /// Verify the profile, key id, signature, claims shape, policy, and expiry.
    pub fn verify(&self, token: &str, now: u64) -> Result<TokenClaims> {
        self.verify_with_node(token, now, None)
    }

    /// Verify and require that the token is bound to `node_id`.
    pub fn verify_for_node(&self, token: &str, now: u64, node_id: &NodeId) -> Result<TokenClaims> {
        self.verify_with_node(token, now, Some(node_id))
    }

    fn verify_with_node(
        &self,
        token: &str,
        now: u64,
        expected_node: Option<&NodeId>,
    ) -> Result<TokenClaims> {
        if token.len() > MAX_TOKEN_BYTES {
            return Err(invalid("Session token exceeds the size limit"));
        }
        let (signed, signature_b64) = token
            .rsplit_once('.')
            .ok_or_else(|| invalid("Session token is missing its signature segment"))?;
        let (profile, payload) = signed
            .split_once('.')
            .ok_or_else(|| invalid("Session token is missing its crypto profile"))?;
        if RETIRED_TOKEN_PROFILES.contains(&profile) {
            return Err(invalid(format!(
                "Session token profile {profile} is retired; re-issue it as {TOKEN_PROFILE}"
            )));
        }
        if profile != TOKEN_PROFILE {
            return Err(invalid("Unsupported session token crypto profile"));
        }
        if payload.is_empty() || payload.contains('.') || signature_b64.is_empty() {
            return Err(invalid("Session token has an invalid encoding"));
        }

        let claims_bytes = URL_SAFE_NO_PAD
            .decode(payload)
            .map_err(|_| invalid("Session token payload is not valid base64url"))?;
        let claims: TokenClaims = serde_json::from_slice(&claims_bytes)
            .map_err(|_| invalid("Session token payload is not valid JSON claims"))?;

        if let Some(problem) = claims_problem(&claims) {
            return Err(invalid(problem));
        }

        let secret = self.keys.get(&claims.kid).ok_or_else(|| {
            invalid(format!(
                "Session token key id {} is not accepted",
                claims.kid
            ))
        })?;
        let signature = URL_SAFE_NO_PAD
            .decode(signature_b64)
            .map_err(|_| invalid("Session token signature is not valid base64url"))?;

        let mut mac = HmacSha256::new_from_slice(secret)
            .map_err(|_| ApiError::internal("the configured token secret cannot be used"))?;
        mac.update(MAC_DOMAIN);
        mac.update(signed.as_bytes());
        // `verify_slice` is constant-time; no byte-by-byte comparison here.
        mac.verify_slice(&signature)
            .map_err(|_| invalid("Session token signature does not match"))?;

        if claims.iss != self.policy.issuer {
            return Err(invalid("Session token issuer is not accepted"));
        }
        if claims.aud != self.policy.audience {
            return Err(invalid("Session token audience is not accepted"));
        }
        if claims.purpose != self.policy.purpose {
            return Err(invalid("Session token purpose is not accepted"));
        }

        if claims.issued_at > now.saturating_add(self.clock_skew_seconds) {
            return Err(invalid("Session token was issued in the future"));
        }

        if now >= claims.expires_at {
            return Err(
                ApiError::new(codes::TOKEN_EXPIRED, "The session token has expired")
                    .with_details(serde_json::json!({
                        "expires_at": claims.expires_at,
                        "now": now,
                    }))
                    .retryable(),
            );
        }

        if let Some(expected) = expected_node {
            match &claims.node_id {
                Some(bound) if bound == expected => {}
                Some(bound) => {
                    return Err(invalid(format!(
                        "Session token is bound to node {bound}, not {expected}"
                    )))
                }
                None => {
                    return Err(invalid(
                        "Session token is not bound to a node but node binding is required",
                    ))
                }
            }
        }

        if let Some(cache) = &self.replay {
            let mut cache = cache.lock().expect("token replay cache lock");
            if !cache.check_and_record(&claims.nonce, claims.expires_at, now) {
                return Err(invalid("Session token has already been used"));
            }
        }

        Ok(claims)
    }
}

fn claims_problem(claims: &TokenClaims) -> Option<&'static str> {
    if claims.session_id.is_empty() {
        return Some("token claims have an empty session_id");
    }
    if claims.client_id.is_empty() {
        return Some("token claims have an empty client_id");
    }
    if !bounded_nonempty(&claims.iss, MAX_POLICY_FIELD_BYTES) {
        return Some("token claims have an invalid issuer");
    }
    if !bounded_nonempty(&claims.aud, MAX_POLICY_FIELD_BYTES) {
        return Some("token claims have an invalid audience");
    }
    if !bounded_nonempty(&claims.kid, MAX_POLICY_FIELD_BYTES) {
        return Some("token claims have an invalid key id");
    }
    if !bounded_nonempty(&claims.purpose, MAX_POLICY_FIELD_BYTES) {
        return Some("token claims have an invalid purpose");
    }
    if !bounded_nonempty(&claims.nonce, MAX_NONCE_BYTES) {
        return Some("token claims have an invalid nonce");
    }
    if claims.expires_at <= claims.issued_at {
        return Some("token claims expire at or before their issue time");
    }
    None
}

fn bounded_nonempty(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max
}

fn invalid(message: impl Into<String>) -> ApiError {
    ApiError::new(codes::TOKEN_INVALID, message)
}

/// Bounded, TTL-scoped nonce memory used by [`TokenVerifier`].
#[derive(Debug)]
struct NonceReplayCache {
    ttl_seconds: u64,
    max_entries: usize,
    seen: HashMap<String, u64>,
}

impl NonceReplayCache {
    fn new(ttl_seconds: u64, max_entries: usize) -> Self {
        Self {
            ttl_seconds: ttl_seconds.max(1),
            max_entries: max_entries.max(1),
            seen: HashMap::new(),
        }
    }

    /// Record `nonce` and return `false` when it was already present.
    fn check_and_record(&mut self, nonce: &str, expires_at: u64, now: u64) -> bool {
        self.seen.retain(|_, forget_at| *forget_at > now);
        if self.seen.contains_key(nonce) {
            return false;
        }
        if self.seen.len() >= self.max_entries {
            if let Some(oldest) = self
                .seen
                .iter()
                .min_by_key(|(_, forget_at)| **forget_at)
                .map(|(nonce, _)| nonce.clone())
            {
                self.seen.remove(&oldest);
            }
        }
        let forget_at = expires_at.min(now.saturating_add(self.ttl_seconds));
        self.seen.insert(nonce.to_owned(), forget_at);
        true
    }
}

/// A random 128-bit nonce, encoded as URL-safe base64 without padding.
pub fn generate_nonce() -> String {
    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ozma_protocol::Permission;

    const SECRET: &[u8] = b"test-secret-for-ozma-session-tokens";
    const OTHER_SECRET: &[u8] = b"rotated-secret-for-ozma-session-tokens";

    fn permissions() -> PermissionSet {
        [Permission::View, Permission::Control]
            .into_iter()
            .collect()
    }

    fn claims() -> TokenClaims {
        TokenClaims::new("session-1", "client-1", permissions(), 1_000, 1_600)
            .with_nonce("fixed-nonce")
            .with_node_id("node-a")
    }

    fn issuer() -> TokenIssuer {
        TokenIssuer::new(SECRET)
    }

    fn verifier() -> TokenVerifier {
        TokenVerifier::new(SECRET)
    }

    /// Sign arbitrary claims, including claims the issuer API would reject.
    fn sign_raw(profile: &str, claims: &TokenClaims) -> String {
        let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims).unwrap());
        let signed = format!("{profile}.{payload}");
        let mut mac = HmacSha256::new_from_slice(SECRET).unwrap();
        mac.update(MAC_DOMAIN);
        mac.update(signed.as_bytes());
        format!(
            "{signed}.{}",
            URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
        )
    }

    #[test]
    fn issues_and_verifies_claims_with_the_new_profile() {
        let token = issuer().issue(&claims()).unwrap();
        assert!(token.starts_with("st3-hs256."));
        let decoded = verifier().verify(&token, 1_100).unwrap();

        assert_eq!(decoded, issuer().apply_policy(&claims()));
        assert_eq!(decoded.iss, DEFAULT_TOKEN_ISSUER);
        assert_eq!(decoded.aud, DEFAULT_TOKEN_AUDIENCE);
        assert_eq!(decoded.kid, DEFAULT_TOKEN_KID);
        assert_eq!(decoded.purpose, DEFAULT_TOKEN_PURPOSE);
    }

    #[test]
    fn tokens_are_url_safe_and_deterministic_for_fixed_claims() {
        let first = issuer().issue(&claims()).unwrap();
        let second = issuer().issue(&claims()).unwrap();

        assert_eq!(first, second);
        assert!(!first.contains('='));
        assert!(!first.contains('+'));
        assert!(!first.contains('/'));
    }

    #[test]
    fn a_different_nonce_produces_a_different_token() {
        let first = issuer().issue(&claims()).unwrap();
        let second = issuer()
            .issue(&claims().with_nonce("another-nonce"))
            .unwrap();
        assert_ne!(first, second);
    }

    #[test]
    fn rejects_a_tampered_payload() {
        let token = issuer().issue(&claims()).unwrap();
        let (signed, signature) = token.rsplit_once('.').unwrap();
        let (_, payload) = signed.split_once('.').unwrap();

        // Decode, change the client id, and re-encode without re-signing.
        let bytes = URL_SAFE_NO_PAD.decode(payload).unwrap();
        let mut value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        value["client_id"] = serde_json::json!("attacker");
        let forged_payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&value).unwrap());
        let forged = format!("{TOKEN_PROFILE}.{forged_payload}.{signature}");

        let error = verifier().verify(&forged, 1_100).unwrap_err();
        assert_eq!(error.code, codes::TOKEN_INVALID);
    }

    #[test]
    fn rejects_a_tampered_signature() {
        let token = issuer().issue(&claims()).unwrap();
        let (signed, signature) = token.rsplit_once('.').unwrap();
        let mut bytes = URL_SAFE_NO_PAD.decode(signature).unwrap();
        bytes[0] ^= 0x01;
        let forged = format!("{signed}.{}", URL_SAFE_NO_PAD.encode(bytes));

        let error = verifier().verify(&forged, 1_100).unwrap_err();
        assert_eq!(error.code, codes::TOKEN_INVALID);
    }

    #[test]
    fn rejects_a_different_secret() {
        let token = issuer().issue(&claims()).unwrap();
        let error = TokenVerifier::new(b"a-completely-different-secret")
            .verify(&token, 1_100)
            .unwrap_err();
        assert_eq!(error.code, codes::TOKEN_INVALID);
    }

    #[test]
    fn rejects_retired_st2_tokens_explicitly() {
        let token = issuer().issue(&claims()).unwrap();
        let st2 = token.replacen(TOKEN_PROFILE, "st2-hs256", 1);
        let error = verifier().verify(&st2, 1_100).unwrap_err();
        assert_eq!(error.code, codes::TOKEN_INVALID);
        assert!(error.message.contains("retired"));
        assert!(error.message.contains("st3-hs256"));
    }

    #[test]
    fn rejects_unknown_profile_and_legacy_envelope() {
        let token = issuer().issue(&claims()).unwrap();
        let unsupported = token.replacen(TOKEN_PROFILE, "st4-hs256", 1);
        assert_eq!(
            verifier().verify(&unsupported, 1_100).unwrap_err().code,
            codes::TOKEN_INVALID
        );

        let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims()).unwrap());
        let mut legacy_mac = HmacSha256::new_from_slice(SECRET).unwrap();
        legacy_mac.update(b"ozma-session-token-v1");
        legacy_mac.update(payload.as_bytes());
        let legacy = format!(
            "{payload}.{}",
            URL_SAFE_NO_PAD.encode(legacy_mac.finalize().into_bytes())
        );
        assert_eq!(
            verifier().verify(&legacy, 1_100).unwrap_err().code,
            codes::TOKEN_INVALID
        );
    }

    #[test]
    fn rejects_wrong_issuer_audience_and_purpose() {
        let default_policy = TokenPolicy::default();
        let cases = [
            TokenPolicy::new("other", &default_policy.audience, &default_policy.purpose),
            TokenPolicy::new(
                &default_policy.issuer,
                "other-node",
                &default_policy.purpose,
            ),
            TokenPolicy::new(
                &default_policy.issuer,
                &default_policy.audience,
                "other.purpose",
            ),
        ];
        for policy in cases {
            let token = issuer().with_policy(policy).issue(&claims()).unwrap();
            let error = verifier().verify(&token, 1_100).unwrap_err();
            assert_eq!(error.code, codes::TOKEN_INVALID);
        }
    }

    #[test]
    fn rejects_blank_and_missing_policy_claims() {
        let mut blank = claims();
        blank.iss.clear();
        let token = sign_raw(TOKEN_PROFILE, &blank);
        assert_eq!(
            verifier().verify(&token, 1_100).unwrap_err().code,
            codes::TOKEN_INVALID
        );

        let mut value = serde_json::to_value(issuer().apply_policy(&claims())).unwrap();
        value.as_object_mut().unwrap().remove("aud");
        let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&value).unwrap());
        let signed = format!("{TOKEN_PROFILE}.{payload}");
        let mut mac = HmacSha256::new_from_slice(SECRET).unwrap();
        mac.update(MAC_DOMAIN);
        mac.update(signed.as_bytes());
        let token = format!(
            "{signed}.{}",
            URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
        );
        assert_eq!(
            verifier().verify(&token, 1_100).unwrap_err().code,
            codes::TOKEN_INVALID
        );
    }

    #[test]
    fn rejects_unknown_and_retired_key_ids() {
        let unknown = issuer().with_key_id("k9").issue(&claims()).unwrap();
        let error = verifier().verify(&unknown, 1_100).unwrap_err();
        assert_eq!(error.code, codes::TOKEN_INVALID);
        assert!(error.message.contains("key id"));
    }

    #[test]
    fn rotation_accepts_overlap_then_rejects_retired_key() {
        let old = issuer().issue(&claims()).unwrap();
        let new_issuer = TokenIssuer::new(OTHER_SECRET).with_key_id("k2");
        let new = new_issuer.issue(&claims()).unwrap();

        // Overlap: both keys trusted, so both tokens verify.
        let overlap = TokenVerifier::new(SECRET).with_key("k2", OTHER_SECRET);
        assert_eq!(overlap.verify(&old, 1_100).unwrap().kid, "k1");
        assert_eq!(overlap.verify(&new, 1_100).unwrap().kid, "k2");

        // After retirement, only k2 is trusted.
        let rotated = TokenVerifier::from_keys([("k2", OTHER_SECRET)]);
        assert!(rotated.verify(&old, 1_100).is_err());
        assert!(rotated.verify(&new, 1_100).is_ok());
    }

    #[test]
    fn replay_cache_rejects_reuse() {
        let verifier = verifier().with_replay_cache(60, 8);
        let token = issuer().issue(&claims()).unwrap();

        assert!(verifier.verify(&token, 1_100).is_ok());
        let error = verifier.verify(&token, 1_101).unwrap_err();
        assert_eq!(error.code, codes::TOKEN_INVALID);
        assert!(error.message.contains("already been used"));
    }

    #[test]
    fn replay_cache_forgets_nonces_after_its_ttl() {
        let verifier = verifier().with_replay_cache(60, 8);
        let token = issuer().issue(&claims()).unwrap();

        assert!(verifier.verify(&token, 1_100).is_ok());
        assert!(verifier.verify(&token, 1_161).is_ok());
    }

    #[test]
    fn replay_cache_stays_bounded() {
        let mut cache = NonceReplayCache::new(60, 2);
        assert!(cache.check_and_record("one", 10_000, 1_000));
        assert!(cache.check_and_record("two", 10_000, 1_000));
        assert!(cache.check_and_record("three", 10_000, 1_000));

        assert_eq!(cache.seen.len(), 2);
    }

    #[test]
    fn rejects_malformed_tokens() {
        for token in ["", "one-segment", "two..segments", ".", "a.b.c"] {
            let error = verifier().verify(token, 1_100).unwrap_err();
            assert_eq!(error.code, codes::TOKEN_INVALID, "token: {token:?}");
        }
    }

    #[test]
    fn rejects_oversized_tokens_before_decoding() {
        let oversized = "x".repeat(MAX_TOKEN_BYTES + 1);
        let error = verifier().verify(&oversized, 1_100).unwrap_err();
        assert_eq!(error.code, codes::TOKEN_INVALID);
    }

    #[test]
    fn rejects_oversized_claims_fields() {
        let mut oversized = claims();
        oversized.purpose = "p".repeat(MAX_POLICY_FIELD_BYTES + 1);
        let token = sign_raw(TOKEN_PROFILE, &oversized);
        assert_eq!(
            verifier().verify(&token, 1_100).unwrap_err().code,
            codes::TOKEN_INVALID
        );
    }

    #[test]
    fn expired_tokens_are_reported_separately() {
        let token = issuer().issue(&claims()).unwrap();
        let error = verifier().verify(&token, 1_600).unwrap_err();
        assert_eq!(error.code, codes::TOKEN_EXPIRED);
        assert!(error.retryable);
    }

    #[test]
    fn expiry_is_exclusive_at_the_boundary() {
        let token = issuer().issue(&claims()).unwrap();
        assert!(verifier().verify(&token, 1_599).is_ok());
        assert!(verifier().verify(&token, 1_600).is_err());
    }

    #[test]
    fn node_binding_is_enforced() {
        let token = issuer().issue(&claims()).unwrap();

        assert_eq!(
            verifier()
                .verify_for_node(&token, 1_100, &NodeId::new("node-a"))
                .unwrap()
                .client_id,
            ClientId::new("client-1")
        );

        let error = verifier()
            .verify_for_node(&token, 1_100, &NodeId::new("node-b"))
            .unwrap_err();
        assert_eq!(error.code, codes::TOKEN_INVALID);
    }

    #[test]
    fn session_and_client_bindings_are_enforced() {
        let token = issuer().issue(&claims()).unwrap();
        let decoded = verifier().verify(&token, 1_100).unwrap();

        assert!(decoded
            .ensure_session_binding(&SessionId::new("session-1"), &ClientId::new("client-1"))
            .is_ok());

        let wrong_session = decoded
            .ensure_session_binding(&SessionId::new("session-2"), &ClientId::new("client-1"))
            .unwrap_err();
        assert_eq!(wrong_session.code, codes::TOKEN_INVALID);

        let wrong_client = decoded
            .ensure_session_binding(&SessionId::new("session-1"), &ClientId::new("client-2"))
            .unwrap_err();
        assert_eq!(wrong_client.code, codes::TOKEN_INVALID);
    }

    #[test]
    fn issue_new_sets_expiry_a_fresh_nonce_and_node_binding() {
        let (first, first_claims) = issuer()
            .issue_new(
                "session-1",
                "client-1",
                Some(NodeId::new("node-a")),
                permissions(),
                300,
                1_000,
            )
            .unwrap();
        let (second, second_claims) = issuer()
            .issue_new(
                "session-1",
                "client-1",
                Some(NodeId::new("node-a")),
                permissions(),
                300,
                1_000,
            )
            .unwrap();

        assert_eq!(first_claims.expires_at, 1_300);
        assert_eq!(first_claims.issued_at, 1_000);
        assert_eq!(first_claims.node_id, Some(NodeId::new("node-a")));
        assert_ne!(first_claims.nonce, second_claims.nonce);
        assert_ne!(first, second);
    }

    #[test]
    fn refuses_to_issue_empty_claims() {
        let mut empty = claims();
        empty.session_id = SessionId::new("");
        assert_eq!(
            issuer().issue(&empty).unwrap_err().code,
            codes::INVALID_REQUEST
        );

        let mut expired = claims();
        expired.expires_at = expired.issued_at;
        assert_eq!(
            issuer().issue(&expired).unwrap_err().code,
            codes::INVALID_REQUEST
        );

        let blank_kid = issuer().with_key_id("");
        assert_eq!(
            blank_kid.issue(&claims()).unwrap_err().code,
            codes::INVALID_REQUEST
        );
    }

    #[allow(clippy::chunks_exact_to_as_chunks)]
    fn decode_hex(value: &str) -> Vec<u8> {
        assert!(
            value.len().is_multiple_of(2),
            "hex fixture has an odd length"
        );
        value
            .as_bytes()
            .chunks_exact(2)
            .map(|pair| {
                let text = std::str::from_utf8(pair).expect("hex fixture is ASCII");
                u8::from_str_radix(text, 16).expect("hex fixture is valid")
            })
            .collect()
    }

    #[test]
    fn fixed_st3_hs256_vector_matches_cross_language_fixture() {
        // `tests/fixtures/crypto/session-token-st3-hs256-v1.json` is consumed by
        // `tests/unit/test_crypto_vectors.py`, which independently rebuilds the
        // HMAC over the same claims bytes. Pin the complete token, not just the
        // profile prefix: the authenticated prefix, JSON serialization order,
        // MAC domain and base64url encoding are all part of the contract.
        let fixture: serde_json::Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../tests/fixtures/crypto/session-token-st3-hs256-v1.json"
        )))
        .expect("parse token fixture");
        let secret = decode_hex(fixture["secret_hex"].as_str().unwrap());
        let claims_json = fixture["claims_json_utf8"].as_str().unwrap();
        let expected_token = fixture["expected_token"].as_str().unwrap();
        let expected_mac = fixture["expected_mac_b64url"].as_str().unwrap();
        let now = fixture["verify_now"].as_u64().unwrap();
        let raw = &fixture["claims"];

        let claims = TokenClaims::new(
            raw["session_id"].as_str().unwrap(),
            raw["client_id"].as_str().unwrap(),
            permissions(),
            raw["issued_at"].as_u64().unwrap(),
            raw["expires_at"].as_u64().unwrap(),
        )
        .with_nonce(raw["nonce"].as_str().unwrap())
        .with_node_id(raw["node_id"].as_str().unwrap());

        let issuer = TokenIssuer::new(&secret);
        let stamped = issuer.apply_policy(&claims);
        assert_eq!(
            serde_json::to_vec(&stamped).unwrap(),
            claims_json.as_bytes(),
            "claims JSON must match the canonical bytes consumed by other languages"
        );

        let token = issuer.issue(&claims).unwrap();
        assert_eq!(token, expected_token);
        assert_eq!(token.rsplit_once('.').unwrap().1, expected_mac);

        let decoded = TokenVerifier::new(&secret).verify(&token, now).unwrap();
        assert_eq!(decoded, stamped);
        assert_eq!(decoded.node_id, Some(NodeId::new("node-vector-1")));
    }

    #[test]
    fn debug_does_not_contain_the_secret() {
        let issuer = issuer();
        let verifier = verifier().with_replay_cache(60, 8);
        let issuer_debug = format!("{issuer:?}");
        let verifier_debug = format!("{verifier:?}");
        assert!(!issuer_debug.contains("test-secret"));
        assert!(!verifier_debug.contains("test-secret"));
        assert!(issuer_debug.contains("redacted"));
        assert!(verifier_debug.contains("replay_cache: true"));
    }
}
