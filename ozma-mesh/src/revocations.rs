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

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use ring::signature::{UnparsedPublicKey, ECDSA_P256_SHA256_ASN1};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;
use x509_parser::prelude::FromDer;

use crate::error::{MeshError, Result};
use crate::quic_tunnel::MeshQuicConfig;
use crate::transport::{format_certificate_fingerprint, parse_certificate_fingerprint};

/// Feed format version accepted by this crate.
pub const REVOCATION_FEED_VERSION: u32 = 1;
/// Signature algorithm advertised by the controller.
pub const REVOCATION_SIGNATURE_ALGORITHM: &str = "ecdsa-p256-sha256";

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

    /// Merge the feed into a QUIC config, replacing the revoked set.
    ///
    /// A stale feed is a typed error and leaves `config` untouched, so a
    /// controller outage never silently clears revocations. The replacement
    /// is intentional: the signed feed is authoritative, including lifting a
    /// revocation when the operator unrevokes a leaf.
    pub fn apply_to_config(&self, config: &mut MeshQuicConfig, now_epoch: i64) -> Result<bool> {
        self.ensure_fresh(now_epoch)?;
        let mut fingerprints = self
            .revoked
            .iter()
            .map(|entry| entry.fingerprint.clone())
            .collect::<Vec<_>>();
        let mut serials = self
            .revoked
            .iter()
            .map(|entry| entry.serial.clone())
            .collect::<Vec<_>>();
        fingerprints.sort();
        fingerprints.dedup();
        serials.sort();
        serials.dedup();
        let changed =
            fingerprints != config.revoked_fingerprints || serials != config.revoked_serials;
        config.revoked_fingerprints = fingerprints;
        config.revoked_serials = serials;
        Ok(changed)
    }

    /// Merge without dropping existing entries (safe additive helper).
    ///
    /// Used when a caller cannot prove the feed is the complete authoritative
    /// set. A stale feed is still rejected.
    pub fn merge_into_config(&self, config: &mut MeshQuicConfig, now_epoch: i64) -> Result<bool> {
        self.ensure_fresh(now_epoch)?;
        let before = (
            config.revoked_fingerprints.len(),
            config.revoked_serials.len(),
        );
        for entry in &self.revoked {
            if !config
                .revoked_fingerprints
                .iter()
                .any(|value| value.eq_ignore_ascii_case(&entry.fingerprint))
            {
                config.revoked_fingerprints.push(entry.fingerprint.clone());
            }
            if !config
                .revoked_serials
                .iter()
                .any(|value| value.eq_ignore_ascii_case(&entry.serial))
            {
                config.revoked_serials.push(entry.serial.clone());
            }
        }
        Ok(before
            != (
                config.revoked_fingerprints.len(),
                config.revoked_serials.len(),
            ))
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
            .apply_to_config(&mut config, 1_767_225_000)
            .expect("fresh"));
        assert_eq!(config.revoked_fingerprints, vec!["ab".repeat(32)]);
        assert_eq!(config.revoked_serials, vec!["a"]);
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
