//! Controller-signed mesh revocation feed.
//!
//! The controller publishes a short-lived JSON document signed with the mesh
//! CA key (ECDSA P-256/SHA-256). Nodes verify the signature against the CA
//! certificate they already trust, then merge the revoked leaf fingerprints
//! and serial numbers into [`MeshQuicConfig`].
//!
//! Trust rules:
//!
//! * a feed whose `expires_at` is in the past is rejected; it is never used to
//!   clear or replace the revocations already in effect;
//! * applying a feed only *adds* revocations. Un-revoking is an explicit
//!   controller action that still arrives as a fresh signed feed (the node
//!   replaces its set only when the controller feed says so); to keep stale
//!   data safe, callers pass the previous set when the feed is unavailable;
//! * the signing key id is the CA certificate SHA-256, and the canonical body
//!   hash is checked before the signature so a truncated document fails
//!   closed.

use std::collections::BTreeMap;
use std::path::Path;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use ring::signature::{UnparsedPublicKey, ECDSA_P256_SHA256_ASN1};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;
use x509_parser::prelude::FromDer;

use crate::error::{MeshError, Result};
use crate::quic_tunnel::{write_private_file, MeshQuicConfig};
use crate::transport::{format_certificate_fingerprint, parse_certificate_fingerprint};

/// Feed format version accepted by this crate.
pub const REVOCATION_FEED_VERSION: u32 = 1;
/// Signature algorithm advertised by the controller.
pub const REVOCATION_SIGNATURE_ALGORITHM: &str = "ecdsa-p256-sha256";
/// Maximum tolerated clock skew for a feed issued in the future.
pub const MAX_FEED_FUTURE_SKEW: i64 = 5 * 60;
/// Maximum accepted validity window for one feed.
pub const MAX_FEED_VALIDITY: i64 = 2 * 60 * 60;
/// Node-state file persisting the last applied `issued_at` per CA key id.
pub const REVOCATION_STATE_FILE: &str = "mesh-revocation-state.json";

/// One revoked leaf in the signed body.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevokedLeaf {
    /// Lowercase hex certificate serial (no `0x` prefix).
    #[serde(default)]
    pub serial: String,
    /// Lowercase hex SHA-256 of the DER leaf certificate.
    #[serde(default)]
    pub fingerprint: String,
    #[serde(default)]
    pub reason: String,
}

#[derive(Clone, Debug, Deserialize)]
struct WireFeed {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    issued_at: String,
    #[serde(default)]
    expires_at: String,
    #[serde(default)]
    key_id: String,
    #[serde(default)]
    content_hash: String,
    #[serde(default)]
    signed_payload: String,
    #[serde(default)]
    signature: String,
    #[serde(default)]
    signature_algorithm: String,
    /// Additional signatures over the same revocation set, each over its own
    /// canonical payload because ``key_id`` is part of the signed body. During
    /// a CA rotation overlap the controller includes both current and previous
    /// CA signatures so nodes trusting either anchor can verify the feed.
    #[serde(default)]
    signatures: Vec<WireSignature>,
}

#[derive(Clone, Debug, Deserialize)]
struct WireSignature {
    #[serde(default)]
    key_id: String,
    #[serde(default)]
    content_hash: String,
    #[serde(default)]
    signed_payload: String,
    #[serde(default)]
    signature: String,
    #[serde(default)]
    signature_algorithm: String,
}

#[derive(Clone, Debug, Deserialize)]
struct WireBody {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    issued_at: String,
    #[serde(default)]
    expires_at: String,
    #[serde(default)]
    key_id: String,
    #[serde(default)]
    revoked: Vec<RevokedLeaf>,
}

/// A verified revocation feed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RevocationFeed {
    pub issued_at: i64,
    pub expires_at: i64,
    pub key_id: String,
    pub content_hash: String,
    pub revoked: Vec<RevokedLeaf>,
}

impl RevocationFeed {
    /// Parse and fully verify a feed against a trusted DER CA certificate.
    ///
    /// This does not check freshness; use [`RevocationFeed::ensure_fresh`] or
    /// [`RevocationFeed::apply_to_config`] before merging.
    pub fn verify(json: &[u8], ca_certificate_der: &[u8]) -> Result<Self> {
        let wire: WireFeed = serde_json::from_slice(json).map_err(|error| {
            MeshError::RevocationFeedInvalid(format!("parse feed JSON: {error}"))
        })?;
        if wire.version != REVOCATION_FEED_VERSION {
            return Err(MeshError::RevocationFeedInvalid(format!(
                "unsupported feed version {}",
                wire.version
            )));
        }
        let ca_fingerprint = sha256_hex(ca_certificate_der);
        // The legacy top-level signature is the primary candidate; the
        // optional ``signatures`` array carries one entry per CA key during a
        // rotation overlap. Any candidate that verifies against the trusted CA
        // and describes the same feed is accepted.
        let mut candidates = Vec::with_capacity(1 + wire.signatures.len());
        candidates.push(WireSignature {
            key_id: wire.key_id.clone(),
            content_hash: wire.content_hash.clone(),
            signed_payload: wire.signed_payload.clone(),
            signature: wire.signature.clone(),
            signature_algorithm: wire.signature_algorithm.clone(),
        });
        candidates.extend(wire.signatures.iter().cloned());

        let mut last_error = None;
        for candidate in &candidates {
            match verify_candidate(&wire, candidate, &ca_fingerprint, ca_certificate_der) {
                Ok(feed) => return Ok(feed),
                Err(error) => last_error = Some(error),
            }
        }
        Err(last_error.unwrap_or_else(|| {
            MeshError::RevocationFeedInvalid("feed has no signature".to_owned())
        }))
    }

    /// Verify a feed against every trusted CA in a rotation chain.
    ///
    /// The wire feed may carry one signature entry per CA (current and
    /// previous during an overlap). Every trusted anchor that has a valid
    /// signature contributes its own verified view; the caller merges the
    /// views so one CA's feed can never erase another CA's revocations.
    pub fn verify_all(json: &[u8], ca_certificates_der: &[Vec<u8>]) -> Result<RevocationFeedSet> {
        let mut feeds: Vec<RevocationFeed> = Vec::new();
        let mut last_error = None;
        for ca in ca_certificates_der {
            if ca.is_empty() {
                continue;
            }
            match Self::verify(json, ca) {
                Ok(feed) => {
                    if !feeds.iter().any(|seen| seen.key_id == feed.key_id) {
                        feeds.push(feed);
                    }
                }
                Err(error) => last_error = Some(error),
            }
        }
        if feeds.is_empty() {
            return Err(last_error.unwrap_or_else(|| {
                MeshError::RevocationFeedInvalid(
                    "no trusted CA verified the revocation feed".to_owned(),
                )
            }));
        }
        let issued_at = feeds[0].issued_at;
        let expires_at = feeds[0].expires_at;
        if feeds
            .iter()
            .any(|feed| feed.issued_at != issued_at || feed.expires_at != expires_at)
        {
            return Err(MeshError::RevocationFeedInvalid(
                "trusted CA signatures describe different feed windows".to_owned(),
            ));
        }
        Ok(RevocationFeedSet {
            issued_at,
            expires_at,
            feeds,
        })
    }

    /// Reject a feed whose validity window has passed.
    pub fn ensure_fresh(&self, now_epoch: i64) -> Result<()> {
        if now_epoch >= self.expires_at {
            return Err(MeshError::RevocationFeedStale(format!(
                "feed expired at {} (now {})",
                self.expires_at, now_epoch
            )));
        }
        Ok(())
    }

    pub fn is_fresh(&self, now_epoch: i64) -> bool {
        now_epoch < self.expires_at
    }

    /// Check freshness, future skew and the maximum validity window.
    pub fn ensure_current(&self, now_epoch: i64) -> Result<()> {
        self.ensure_fresh(now_epoch)?;
        if self.issued_at > now_epoch.saturating_add(MAX_FEED_FUTURE_SKEW) {
            return Err(MeshError::RevocationFeedFuture(format!(
                "feed issued_at {} is more than {} s in the future (now {})",
                self.issued_at, MAX_FEED_FUTURE_SKEW, now_epoch
            )));
        }
        if self.expires_at.saturating_sub(self.issued_at) > MAX_FEED_VALIDITY {
            return Err(MeshError::RevocationFeedInvalid(format!(
                "feed validity window is {} s, above the {} s maximum",
                self.expires_at.saturating_sub(self.issued_at),
                MAX_FEED_VALIDITY
            )));
        }
        Ok(())
    }

    /// Merge the feed into a QUIC config without erasing revocations that came
    /// from another CA. A stale or replayed feed is a typed error and leaves
    /// `config` untouched.
    ///
    /// Fingerprints are globally unique and are unioned. Serial revocations
    /// are scoped to the signing CA key id so a serial from one issuer cannot
    /// revoke a leaf from another issuer.
    pub fn apply_to_config(&self, config: &mut MeshQuicConfig, now_epoch: i64) -> Result<bool> {
        self.ensure_current(now_epoch)?;
        merge_feeds_into_config(std::slice::from_ref(self), config)
    }

    /// Merge without dropping existing entries (alias for [`Self::apply_to_config`]).
    pub fn merge_into_config(&self, config: &mut MeshQuicConfig, now_epoch: i64) -> Result<bool> {
        self.apply_to_config(config, now_epoch)
    }
}

/// A revocation feed verified by one or more trusted CA anchors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RevocationFeedSet {
    pub issued_at: i64,
    pub expires_at: i64,
    /// One verified view per trusted CA key id.
    pub feeds: Vec<RevocationFeed>,
}

impl RevocationFeedSet {
    /// Verify the feed against every trusted CA and merge the views.
    pub fn verify(json: &[u8], ca_certificates_der: &[Vec<u8>]) -> Result<Self> {
        RevocationFeed::verify_all(json, ca_certificates_der)
    }

    pub fn key_ids(&self) -> Vec<String> {
        self.feeds.iter().map(|feed| feed.key_id.clone()).collect()
    }

    /// Union of revoked leaf fingerprints across every verified view.
    pub fn revoked_fingerprints(&self) -> Vec<String> {
        let mut fingerprints = self
            .feeds
            .iter()
            .flat_map(|feed| feed.revoked.iter())
            .map(|entry| entry.fingerprint.clone())
            .collect::<Vec<_>>();
        fingerprints.sort();
        fingerprints.dedup();
        fingerprints
    }

    /// Revoked serials scoped to the signing CA key id.
    pub fn revoked_serial_issuers(&self) -> BTreeMap<String, Vec<String>> {
        let mut scoped: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for feed in &self.feeds {
            let serials = scoped.entry(feed.key_id.clone()).or_default();
            serials.extend(feed.revoked.iter().map(|entry| entry.serial.clone()));
            serials.sort();
            serials.dedup();
        }
        scoped
    }

    /// Number of unique revoked fingerprints across all views.
    pub fn revoked_count(&self) -> usize {
        self.revoked_fingerprints().len()
    }

    pub fn ensure_current(&self, now_epoch: i64) -> Result<()> {
        if now_epoch >= self.expires_at {
            return Err(MeshError::RevocationFeedStale(format!(
                "feed expired at {} (now {})",
                self.expires_at, now_epoch
            )));
        }
        if self.issued_at > now_epoch.saturating_add(MAX_FEED_FUTURE_SKEW) {
            return Err(MeshError::RevocationFeedFuture(format!(
                "feed issued_at {} is more than {} s in the future (now {})",
                self.issued_at, MAX_FEED_FUTURE_SKEW, now_epoch
            )));
        }
        if self.expires_at.saturating_sub(self.issued_at) > MAX_FEED_VALIDITY {
            return Err(MeshError::RevocationFeedInvalid(format!(
                "feed validity window is {} s, above the {} s maximum",
                self.expires_at.saturating_sub(self.issued_at),
                MAX_FEED_VALIDITY
            )));
        }
        Ok(())
    }

    /// Union every verified view into the config.
    pub fn merge_into_config(&self, config: &mut MeshQuicConfig, now_epoch: i64) -> Result<bool> {
        self.ensure_current(now_epoch)?;
        merge_feeds_into_config(&self.feeds, config)
    }

    /// Alias for [`Self::merge_into_config`]; feeds are always additive.
    pub fn apply_to_config(&self, config: &mut MeshQuicConfig, now_epoch: i64) -> Result<bool> {
        self.merge_into_config(config, now_epoch)
    }
}

fn merge_feeds_into_config(feeds: &[RevocationFeed], config: &mut MeshQuicConfig) -> Result<bool> {
    let mut changed = false;
    for feed in feeds {
        for entry in &feed.revoked {
            if !config
                .revoked_fingerprints
                .iter()
                .any(|value| value.eq_ignore_ascii_case(&entry.fingerprint))
            {
                config.revoked_fingerprints.push(entry.fingerprint.clone());
                changed = true;
            }
        }
        let serials = config
            .revoked_serial_issuers
            .entry(feed.key_id.clone())
            .or_default();
        for entry in &feed.revoked {
            if !serials
                .iter()
                .any(|value| value.eq_ignore_ascii_case(&entry.serial))
            {
                serials.push(entry.serial.clone());
                changed = true;
            }
        }
        serials.sort();
        serials.dedup();
    }
    config.revoked_fingerprints.sort();
    config.revoked_fingerprints.dedup();
    Ok(changed)
}

/// Persisted anti-rollback state for signed revocation feeds.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RevocationState {
    #[serde(default = "state_version")]
    version: u32,
    /// Last applied `issued_at` per CA certificate SHA-256 key id.
    #[serde(default)]
    issued_at: BTreeMap<String, i64>,
}

fn state_version() -> u32 {
    1
}

impl Default for RevocationState {
    fn default() -> Self {
        Self {
            version: state_version(),
            issued_at: BTreeMap::new(),
        }
    }
}

impl RevocationState {
    /// Load the `0600` node-state file, or an empty state when absent.
    pub fn load(path: &Path) -> Result<Self> {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default())
            }
            Err(error) => {
                return Err(MeshError::TransportUnavailable(format!(
                    "read mesh revocation state {}: {error}",
                    path.display()
                )))
            }
        };
        let state: Self = serde_json::from_slice(&bytes).map_err(|error| {
            MeshError::RevocationFeedInvalid(format!(
                "parse mesh revocation state {}: {error}",
                path.display()
            ))
        })?;
        if state.version != state_version() {
            return Err(MeshError::RevocationFeedInvalid(format!(
                "unsupported mesh revocation state version {}",
                state.version
            )));
        }
        Ok(state)
    }

    /// Reject a feed whose `issued_at` is not newer than the last applied
    /// value for every signing CA, or one outside the freshness window.
    pub fn validate(&self, feed: &RevocationFeedSet, now_epoch: i64) -> Result<()> {
        feed.ensure_current(now_epoch)?;
        for key_id in feed.key_ids() {
            if let Some(last) = self.issued_at.get(&key_id) {
                if feed.issued_at <= *last {
                    return Err(MeshError::RevocationFeedReplayed(format!(
                        "feed issued_at {} for CA {} is not newer than {}",
                        feed.issued_at, key_id, last
                    )));
                }
            }
        }
        Ok(())
    }

    /// Record the applied feed after it has been merged into the live config.
    pub fn record(&mut self, feed: &RevocationFeedSet) {
        for key_id in feed.key_ids() {
            self.issued_at.insert(key_id, feed.issued_at);
        }
    }

    /// Write the state atomically with mode `0600`.
    pub fn save(&self, path: &Path) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(self).map_err(|error| {
            MeshError::RevocationFeedInvalid(format!("serialise mesh revocation state: {error}"))
        })?;
        write_private_file(path, &bytes)
    }
}

/// Verify one signature candidate against the trusted CA.
fn verify_candidate(
    wire: &WireFeed,
    candidate: &WireSignature,
    ca_fingerprint: &str,
    ca_certificate_der: &[u8],
) -> Result<RevocationFeed> {
    if candidate.signature_algorithm != REVOCATION_SIGNATURE_ALGORITHM {
        return Err(MeshError::RevocationFeedInvalid(format!(
            "unsupported signature algorithm {:?}",
            candidate.signature_algorithm
        )));
    }
    let payload = B64
        .decode(candidate.signed_payload.trim())
        .map_err(|error| {
            MeshError::RevocationFeedInvalid(format!("decode signed payload: {error}"))
        })?;
    let signature = B64.decode(candidate.signature.trim()).map_err(|error| {
        MeshError::RevocationFeedInvalid(format!("decode feed signature: {error}"))
    })?;
    let expected_hash = sha256_hex(&payload);
    if !expected_hash.eq_ignore_ascii_case(candidate.content_hash.trim()) {
        return Err(MeshError::RevocationFeedInvalid(
            "content_hash does not match the signed payload".to_owned(),
        ));
    }
    if !ca_fingerprint.eq_ignore_ascii_case(candidate.key_id.trim()) {
        return Err(MeshError::RevocationFeedInvalid(format!(
            "feed key_id {} does not match the trusted CA {}",
            candidate.key_id.trim(),
            ca_fingerprint
        )));
    }
    verify_ecdsa_p256(ca_certificate_der, &payload, &signature)?;

    let body: WireBody = serde_json::from_slice(&payload)
        .map_err(|error| MeshError::RevocationFeedInvalid(format!("parse signed body: {error}")))?;
    if body.version != REVOCATION_FEED_VERSION
        || body.issued_at != wire.issued_at
        || body.expires_at != wire.expires_at
        || !body.key_id.eq_ignore_ascii_case(candidate.key_id.trim())
    {
        return Err(MeshError::RevocationFeedInvalid(
            "outer feed fields do not match the signed body".to_owned(),
        ));
    }
    let issued_at = parse_epoch(&body.issued_at)?;
    let expires_at = parse_epoch(&body.expires_at)?;
    if expires_at <= issued_at {
        return Err(MeshError::RevocationFeedInvalid(
            "feed expires_at must be after issued_at".to_owned(),
        ));
    }
    let mut revoked = Vec::with_capacity(body.revoked.len());
    for entry in body.revoked {
        let fingerprint =
            format_certificate_fingerprint(&parse_certificate_fingerprint(&entry.fingerprint)?);
        let serial = normalise_serial(&entry.serial)?;
        revoked.push(RevokedLeaf {
            fingerprint,
            serial,
            reason: entry.reason.chars().take(512).collect(),
        });
    }
    revoked.sort_by(|left, right| {
        (left.serial.as_str(), left.fingerprint.as_str())
            .cmp(&(right.serial.as_str(), right.fingerprint.as_str()))
    });
    Ok(RevocationFeed {
        issued_at,
        expires_at,
        key_id: ca_fingerprint.to_owned(),
        content_hash: expected_hash,
        revoked,
    })
}

/// Check whether a DER leaf is revoked by fingerprint or serial.
pub fn leaf_is_revoked(
    certificate_der: &[u8],
    revoked_fingerprints: &[String],
    revoked_serials: &[String],
) -> bool {
    let fingerprint = sha256_hex(certificate_der);
    if revoked_fingerprints
        .iter()
        .any(|value| value.eq_ignore_ascii_case(&fingerprint))
    {
        return true;
    }
    let Ok((_, certificate)) = x509_parser::certificate::X509Certificate::from_der(certificate_der)
    else {
        return false;
    };
    let serial = format_serial(certificate.raw_serial());
    revoked_serials
        .iter()
        .any(|value| value.eq_ignore_ascii_case(&serial))
}

/// Lowercase hex serial without leading zeros (the feed convention).
pub fn format_serial(bytes: &[u8]) -> String {
    let hex = bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let trimmed = hex.trim_start_matches('0');
    if trimmed.is_empty() {
        "0".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest: [u8; 32] = Sha256::digest(bytes).into();
    format_certificate_fingerprint(&digest)
}

fn normalise_serial(value: &str) -> Result<String> {
    let text = value.trim().trim_start_matches("0x").to_ascii_lowercase();
    if text.is_empty() || !text.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return Err(MeshError::RevocationFeedInvalid(format!(
            "invalid certificate serial {value:?}"
        )));
    }
    let trimmed = text.trim_start_matches('0');
    Ok(if trimmed.is_empty() {
        "0".to_owned()
    } else {
        trimmed.to_owned()
    })
}

fn parse_epoch(value: &str) -> Result<i64> {
    OffsetDateTime::parse(value.trim(), &Rfc3339)
        .map(|timestamp| timestamp.unix_timestamp())
        .map_err(|error| {
            MeshError::RevocationFeedInvalid(format!(
                "invalid RFC 3339 feed timestamp {value:?}: {error}"
            ))
        })
}

fn verify_ecdsa_p256(ca_certificate_der: &[u8], payload: &[u8], signature: &[u8]) -> Result<()> {
    let (_, certificate) = x509_parser::certificate::X509Certificate::from_der(ca_certificate_der)
        .map_err(|error| {
            MeshError::RevocationFeedInvalid(format!("parse trusted CA certificate: {error}"))
        })?;
    let key = certificate.public_key();
    UnparsedPublicKey::new(
        &ECDSA_P256_SHA256_ASN1,
        key.subject_public_key.data.as_ref(),
    )
    .verify(payload, signature)
    .map_err(|_| {
        MeshError::RevocationFeedSignatureInvalid(
            "feed signature does not verify against the trusted CA".to_owned(),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quic_tunnel::{MeshTlsIdentity, QuicTunnelConfig};

    fn test_config() -> MeshQuicConfig {
        let identity = MeshTlsIdentity::generate("node-a").expect("identity");
        MeshQuicConfig::new(
            identity,
            "127.0.0.1:0".parse().expect("bind"),
            QuicTunnelConfig::default(),
            None,
        )
    }

    fn test_ca() -> (Vec<u8>, Vec<u8>) {
        let key = rcgen::KeyPair::generate().expect("key");
        let params = rcgen::CertificateParams::new(Vec::<String>::new()).expect("params");
        let certificate = params.self_signed(&key).expect("self signed");
        (certificate.der().to_vec(), key.serialize_der())
    }

    fn signature_entry(
        ca_der: &[u8],
        ca_key_der: &[u8],
        issued_at: &str,
        expires_at: &str,
        revoked: &[RevokedLeaf],
    ) -> serde_json::Value {
        let key_id = sha256_hex(ca_der);
        let body = serde_json::json!({
            "version": 1,
            "issued_at": issued_at,
            "expires_at": expires_at,
            "key_id": key_id,
            "revoked": revoked,
        });
        let payload = serde_json::to_vec(&body).expect("payload");
        let rng = ring::rand::SystemRandom::new();
        let rng_for_key = ring::rand::SystemRandom::new();
        let key = ring::signature::EcdsaKeyPair::from_pkcs8(
            &ring::signature::ECDSA_P256_SHA256_ASN1_SIGNING,
            ca_key_der,
            &rng_for_key,
        )
        .expect("key pair");
        let signature = key.sign(&rng, &payload).expect("sign");
        serde_json::json!({
            "key_id": key_id,
            "content_hash": sha256_hex(&payload),
            "signed_payload": B64.encode(&payload),
            "signature": B64.encode(signature.as_ref()),
            "signature_algorithm": "ecdsa-p256-sha256",
        })
    }

    fn signed_feed(
        ca_der: &[u8],
        ca_key_der: &[u8],
        issued_at: &str,
        expires_at: &str,
        revoked: &[RevokedLeaf],
    ) -> Vec<u8> {
        let entry = signature_entry(ca_der, ca_key_der, issued_at, expires_at, revoked);
        serde_json::to_vec(&serde_json::json!({
            "version": 1,
            "issued_at": issued_at,
            "expires_at": expires_at,
            "key_id": entry["key_id"],
            "revoked": revoked,
            "content_hash": entry["content_hash"],
            "signed_payload": entry["signed_payload"],
            "signature": entry["signature"],
            "signature_algorithm": entry["signature_algorithm"],
        }))
        .expect("feed")
    }

    fn dual_signed_feed(
        primary_der: &[u8],
        primary_key_der: &[u8],
        previous_der: &[u8],
        previous_key_der: &[u8],
        issued_at: &str,
        expires_at: &str,
        revoked: &[RevokedLeaf],
    ) -> Vec<u8> {
        let primary = signature_entry(primary_der, primary_key_der, issued_at, expires_at, revoked);
        let previous = signature_entry(
            previous_der,
            previous_key_der,
            issued_at,
            expires_at,
            revoked,
        );
        serde_json::to_vec(&serde_json::json!({
            "version": 1,
            "issued_at": issued_at,
            "expires_at": expires_at,
            "key_id": primary["key_id"],
            "revoked": revoked,
            "content_hash": primary["content_hash"],
            "signed_payload": primary["signed_payload"],
            "signature": primary["signature"],
            "signature_algorithm": primary["signature_algorithm"],
            "signatures": [primary, previous],
        }))
        .expect("feed")
    }

    #[test]
    fn feed_verifies_and_applies_fingerprint_and_serial() {
        let (ca, key) = test_ca();
        let leaf = RevokedLeaf {
            serial: "0x0a".to_owned(),
            fingerprint: "AB".repeat(32),
            reason: "test".to_owned(),
        };
        let json = signed_feed(
            &ca,
            &key,
            "2026-01-01T00:00:00Z",
            "2026-01-01T00:05:00Z",
            std::slice::from_ref(&leaf),
        );
        let feed = RevocationFeed::verify(&json, &ca).expect("verified");
        assert_eq!(feed.revoked[0].fingerprint, "ab".repeat(32));
        assert_eq!(feed.revoked[0].serial, "a");

        let mut config = test_config();
        assert!(feed
            .apply_to_config(&mut config, 1_767_225_700)
            .expect("fresh"));
        assert_eq!(config.revoked_fingerprints, vec!["ab".repeat(32)]);
        assert_eq!(
            config.revoked_serial_issuers.get(&sha256_hex(&ca)),
            Some(&vec!["a".to_owned()])
        );
        assert!(config.revoked_serials.is_empty());
    }

    #[test]
    fn tampered_payload_fails_the_content_hash() {
        let (ca, key) = test_ca();
        let json = signed_feed(
            &ca,
            &key,
            "2026-01-01T00:00:00Z",
            "2026-01-01T00:05:00Z",
            &[],
        );
        let mut value: serde_json::Value = serde_json::from_slice(&json).unwrap();
        value["signed_payload"] = serde_json::json!(B64.encode(b"{\"version\":1}"));
        let tampered = serde_json::to_vec(&value).unwrap();
        let error = RevocationFeed::verify(&tampered, &ca).expect_err("tamper");
        assert!(matches!(error, MeshError::RevocationFeedInvalid(_)));
    }

    #[test]
    fn stale_feed_is_rejected_and_does_not_clear_revocations() {
        let (ca, key) = test_ca();
        let json = signed_feed(
            &ca,
            &key,
            "2026-01-01T00:00:00Z",
            "2026-01-01T00:05:00Z",
            &[],
        );
        let feed = RevocationFeed::verify(&json, &ca).expect("verified");
        let mut config = test_config();
        config.revoked_fingerprints = vec!["ff".repeat(32)];
        let error = feed
            .apply_to_config(&mut config, 1_767_226_000)
            .expect_err("stale");
        assert!(matches!(error, MeshError::RevocationFeedStale(_)));
        assert_eq!(config.revoked_fingerprints, vec!["ff".repeat(32)]);
        assert!(feed.merge_into_config(&mut config, 1_767_226_000).is_err());
    }

    #[test]
    fn feed_signed_by_a_different_ca_is_rejected() {
        let (ca, key) = test_ca();
        let (other, _) = test_ca();
        let json = signed_feed(
            &ca,
            &key,
            "2026-01-01T00:00:00Z",
            "2026-01-01T00:05:00Z",
            &[],
        );
        let error = RevocationFeed::verify(&json, &other).expect_err("wrong CA");
        assert!(matches!(error, MeshError::RevocationFeedInvalid(_)));
    }

    #[test]
    fn dual_signed_overlap_feed_verifies_with_old_or_new_ca() {
        let (new_ca, new_key) = test_ca();
        let (old_ca, old_key) = test_ca();
        let leaf = RevokedLeaf {
            serial: "0b".to_owned(),
            fingerprint: "CD".repeat(32),
            reason: "overlap".to_owned(),
        };
        let json = dual_signed_feed(
            &new_ca,
            &new_key,
            &old_ca,
            &old_key,
            "2026-01-01T00:00:00Z",
            "2026-01-01T00:05:00Z",
            std::slice::from_ref(&leaf),
        );

        let new_feed = RevocationFeed::verify(&json, &new_ca).expect("new CA");
        let old_feed = RevocationFeed::verify(&json, &old_ca).expect("old CA");
        assert_eq!(new_feed.revoked, old_feed.revoked);
        assert_eq!(new_feed.key_id, sha256_hex(&new_ca));
        assert_eq!(old_feed.key_id, sha256_hex(&old_ca));
        assert_eq!(new_feed.revoked[0].fingerprint, "cd".repeat(32));

        // Break the new-CA signature: a node trusting the previous CA still
        // accepts the feed through the remaining valid signature, while a node
        // trusting only the new CA fails closed.
        let mut value: serde_json::Value = serde_json::from_slice(&json).unwrap();
        let bad_signature = serde_json::json!(B64.encode(b"not-a-signature"));
        value["signature"] = bad_signature.clone();
        value["signatures"][0]["signature"] = bad_signature;
        let tampered = serde_json::to_vec(&value).unwrap();
        assert!(RevocationFeed::verify(&tampered, &old_ca).is_ok());
        assert!(RevocationFeed::verify(&tampered, &new_ca).is_err());

        let (other, _) = test_ca();
        assert!(RevocationFeed::verify(&json, &other).is_err());
    }

    #[test]
    fn feeds_from_different_cas_are_merged_not_replaced() {
        let (ca_one, key_one) = test_ca();
        let (ca_two, key_two) = test_ca();
        let one = RevokedLeaf {
            serial: "0a".to_owned(),
            fingerprint: "11".repeat(32),
            reason: "ca-one".to_owned(),
        };
        let two = RevokedLeaf {
            serial: "0b".to_owned(),
            fingerprint: "22".repeat(32),
            reason: "ca-two".to_owned(),
        };
        let json_one = signed_feed(
            &ca_one,
            &key_one,
            "2026-01-01T00:00:00Z",
            "2026-01-01T00:05:00Z",
            std::slice::from_ref(&one),
        );
        let json_two = signed_feed(
            &ca_two,
            &key_two,
            "2026-01-01T00:05:00Z",
            "2026-01-01T00:10:00Z",
            std::slice::from_ref(&two),
        );
        let feed_one = RevocationFeed::verify(&json_one, &ca_one).expect("one");
        let feed_two = RevocationFeed::verify(&json_two, &ca_two).expect("two");
        let mut config = test_config();
        feed_one
            .apply_to_config(&mut config, 1_767_225_700)
            .expect("one fresh");
        feed_two
            .apply_to_config(&mut config, 1_767_226_000)
            .expect("two fresh");

        assert!(config.revoked_fingerprints.contains(&"11".repeat(32)));
        assert!(config.revoked_fingerprints.contains(&"22".repeat(32)));
        assert_eq!(
            config.revoked_serial_issuers.get(&sha256_hex(&ca_one)),
            Some(&vec!["a".to_owned()])
        );
        assert_eq!(
            config.revoked_serial_issuers.get(&sha256_hex(&ca_two)),
            Some(&vec!["b".to_owned()])
        );
    }

    #[test]
    fn dual_signed_feed_merges_both_trusted_cas() {
        let (new_ca, new_key) = test_ca();
        let (old_ca, old_key) = test_ca();
        let leaf = RevokedLeaf {
            serial: "0c".to_owned(),
            fingerprint: "33".repeat(32),
            reason: "overlap".to_owned(),
        };
        let json = dual_signed_feed(
            &new_ca,
            &new_key,
            &old_ca,
            &old_key,
            "2026-01-01T00:00:00Z",
            "2026-01-01T00:05:00Z",
            std::slice::from_ref(&leaf),
        );
        let set = RevocationFeedSet::verify(&json, &[new_ca.clone(), old_ca.clone()])
            .expect("both CA signatures verify");
        assert_eq!(set.feeds.len(), 2);
        let mut config = test_config();
        set.merge_into_config(&mut config, 1_767_225_700)
            .expect("fresh");
        assert!(config
            .revoked_serial_issuers
            .contains_key(&sha256_hex(&new_ca)));
        assert!(config
            .revoked_serial_issuers
            .contains_key(&sha256_hex(&old_ca)));
        assert_eq!(config.revoked_fingerprints, vec!["33".repeat(32)]);

        // Trusting neither CA fails closed.
        let (other, _) = test_ca();
        assert!(RevocationFeedSet::verify(&json, &[other]).is_err());
    }

    #[test]
    fn replayed_and_older_feeds_are_rejected() {
        let (ca, key) = test_ca();
        let feed = |issued_at: &str, expires_at: &str| {
            let json = signed_feed(&ca, &key, issued_at, expires_at, &[]);
            RevocationFeedSet::verify(&json, std::slice::from_ref(&ca)).expect("verified")
        };
        let first = feed("2026-01-01T00:01:00Z", "2026-01-01T00:06:00Z");
        let same = feed("2026-01-01T00:01:00Z", "2026-01-01T00:06:00Z");
        let older = feed("2026-01-01T00:00:00Z", "2026-01-01T00:05:00Z");
        let mut state = RevocationState::default();
        state
            .validate(&first, 1_767_225_700)
            .expect("first feed applies");
        state.record(&first);
        assert!(matches!(
            state.validate(&same, 1_767_225_730),
            Err(MeshError::RevocationFeedReplayed(_))
        ));
        assert!(matches!(
            state.validate(&older, 1_767_225_730),
            Err(MeshError::RevocationFeedReplayed(_))
        ));
    }

    #[test]
    fn future_and_stale_feeds_are_rejected() {
        let (ca, key) = test_ca();
        let future_json = signed_feed(
            &ca,
            &key,
            "2026-01-01T00:10:00Z",
            "2026-01-01T00:15:00Z",
            &[],
        );
        let future =
            RevocationFeedSet::verify(&future_json, std::slice::from_ref(&ca)).expect("verified");
        assert!(matches!(
            future.ensure_current(1_767_225_000),
            Err(MeshError::RevocationFeedFuture(_))
        ));

        let stale_json = signed_feed(
            &ca,
            &key,
            "2026-01-01T00:00:00Z",
            "2026-01-01T00:05:00Z",
            &[],
        );
        let stale = RevocationFeedSet::verify(&stale_json, &[ca]).expect("verified");
        assert!(matches!(
            stale.ensure_current(1_767_226_000),
            Err(MeshError::RevocationFeedStale(_))
        ));
    }

    #[test]
    fn revocation_state_is_private_and_round_trips() {
        let (ca, key) = test_ca();
        let json = signed_feed(
            &ca,
            &key,
            "2026-01-01T00:00:00Z",
            "2026-01-01T00:05:00Z",
            &[],
        );
        let feed = RevocationFeedSet::verify(&json, std::slice::from_ref(&ca)).expect("verified");
        let directory = std::env::temp_dir().join(format!(
            "ozma-revocation-state-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join(REVOCATION_STATE_FILE);
        let mut state = RevocationState::default();
        state.record(&feed);
        state.save(&path).expect("save");
        let loaded = RevocationState::load(&path).expect("load");
        assert_eq!(
            loaded.issued_at.get(&sha256_hex(&ca)).copied(),
            Some(feed.issued_at)
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let _ = std::fs::remove_dir_all(directory);
    }

    fn revocation_fixture() -> serde_json::Value {
        serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../tests/fixtures/crypto/revocation-feed-v1.json"
        )))
        .expect("parse revocation fixture")
    }

    fn fixture_der(fixture: &serde_json::Value, field: &str) -> Vec<u8> {
        B64.decode(fixture[field].as_str().unwrap())
            .expect("decode fixture certificate")
    }

    fn fixture_feed(fixture: &serde_json::Value) -> Vec<u8> {
        serde_json::to_vec(&fixture["feed"]).expect("serialize fixture feed")
    }

    #[test]
    fn controller_signed_revocation_fixture_verifies_and_applies() {
        let fixture = revocation_fixture();
        let current_ca = fixture_der(&fixture, "current_ca_der_b64");
        let previous_ca = fixture_der(&fixture, "previous_ca_der_b64");
        let json = fixture_feed(&fixture);
        let now = fixture["now_epoch"].as_i64().unwrap();
        let expected = &fixture["expected"];

        let current = RevocationFeed::verify(&json, &current_ca).expect("current CA signature");
        assert_eq!(current.key_id, expected["current_key_id"].as_str().unwrap());
        assert_eq!(current.issued_at, expected["issued_at"].as_i64().unwrap());
        assert_eq!(current.expires_at, expected["expires_at"].as_i64().unwrap());
        assert_eq!(current.revoked.len(), 1);
        assert_eq!(
            current.revoked[0].fingerprint,
            expected["revoked"][0]["fingerprint"].as_str().unwrap()
        );
        assert_eq!(
            current.revoked[0].serial,
            expected["revoked"][0]["serial"].as_str().unwrap()
        );

        // The previous CA signs its own canonical body (key_id is bound), so
        // either trusted anchor verifies the same revocation set.
        let previous = RevocationFeed::verify(&json, &previous_ca).expect("previous CA signature");
        assert_eq!(
            previous.key_id,
            expected["previous_key_id"].as_str().unwrap()
        );
        assert_eq!(previous.revoked, current.revoked);

        let set = RevocationFeedSet::verify(&json, &[current_ca.clone(), previous_ca.clone()])
            .expect("both trusted CAs");
        assert_eq!(set.feeds.len(), 2);
        assert_eq!(set.revoked_count(), 1);

        let mut config = test_config();
        set.merge_into_config(&mut config, now)
            .expect("fixture feed is fresh");
        assert_eq!(
            config.revoked_fingerprints,
            vec![expected["revoked"][0]["fingerprint"].as_str().unwrap()]
        );
        assert_eq!(
            config.revoked_serial_issuers.get(&current.key_id),
            Some(&vec![expected["revoked"][0]["serial"]
                .as_str()
                .unwrap()
                .to_owned()])
        );
        assert_eq!(
            config.revoked_serial_issuers.get(&previous.key_id),
            Some(&vec![expected["revoked"][0]["serial"]
                .as_str()
                .unwrap()
                .to_owned()])
        );
    }

    #[test]
    fn revocation_fixture_rejects_tampering_staleness_and_replay() {
        let fixture = revocation_fixture();
        let current_ca = fixture_der(&fixture, "current_ca_der_b64");
        let json = fixture_feed(&fixture);
        let now = fixture["now_epoch"].as_i64().unwrap();
        let expires_at = fixture["expected"]["expires_at"].as_i64().unwrap();
        let issued_at = fixture["expected"]["issued_at"].as_i64().unwrap();

        let mut value: serde_json::Value = serde_json::from_slice(&json).unwrap();
        value.as_object_mut().unwrap().remove("signatures");
        value["signed_payload"] = serde_json::json!(B64.encode(b"{\"version\":1}"));
        assert!(matches!(
            RevocationFeed::verify(&serde_json::to_vec(&value).unwrap(), &current_ca),
            Err(MeshError::RevocationFeedInvalid(_))
        ));

        let mut value: serde_json::Value = serde_json::from_slice(&json).unwrap();
        value.as_object_mut().unwrap().remove("signatures");
        value["content_hash"] = serde_json::json!("00".repeat(32));
        assert!(matches!(
            RevocationFeed::verify(&serde_json::to_vec(&value).unwrap(), &current_ca),
            Err(MeshError::RevocationFeedInvalid(_))
        ));

        let mut value: serde_json::Value = serde_json::from_slice(&json).unwrap();
        value.as_object_mut().unwrap().remove("signatures");
        value["signature"] = serde_json::json!(B64.encode(b"not-a-signature"));
        assert!(matches!(
            RevocationFeed::verify(&serde_json::to_vec(&value).unwrap(), &current_ca),
            Err(MeshError::RevocationFeedInvalid(_))
                | Err(MeshError::RevocationFeedSignatureInvalid(_))
        ));

        let mut value: serde_json::Value = serde_json::from_slice(&json).unwrap();
        value.as_object_mut().unwrap().remove("signatures");
        value["issued_at"] = serde_json::json!("2026-01-01T00:01:00Z");
        assert!(matches!(
            RevocationFeed::verify(&serde_json::to_vec(&value).unwrap(), &current_ca),
            Err(MeshError::RevocationFeedInvalid(_))
        ));

        let (other_ca, _) = test_ca();
        assert!(matches!(
            RevocationFeed::verify(&json, &other_ca),
            Err(MeshError::RevocationFeedInvalid(_))
        ));

        let feed = RevocationFeed::verify(&json, &current_ca).expect("verified");
        assert!(matches!(
            feed.ensure_current(expires_at),
            Err(MeshError::RevocationFeedStale(_))
        ));
        assert!(matches!(
            feed.ensure_current(issued_at - 360),
            Err(MeshError::RevocationFeedFuture(_))
        ));

        let set = RevocationFeedSet::verify(&json, std::slice::from_ref(&current_ca))
            .expect("verified set");
        let mut state = RevocationState::default();
        state.validate(&set, now).expect("first feed");
        state.record(&set);
        assert!(matches!(
            state.validate(&set, now + 1),
            Err(MeshError::RevocationFeedReplayed(_))
        ));
    }

    #[test]
    fn leaf_revocation_matches_serial_bytes() {
        let (ca, key) = test_ca();
        let _ = key;
        let (_, certificate) = x509_parser::certificate::X509Certificate::from_der(&ca).unwrap();
        let serial = format_serial(certificate.raw_serial());
        assert!(leaf_is_revoked(&ca, &[], std::slice::from_ref(&serial)));
        assert!(leaf_is_revoked(&ca, &[sha256_hex(&ca)], &[]));
        assert!(!leaf_is_revoked(&ca, &[], &[]));
    }
}
