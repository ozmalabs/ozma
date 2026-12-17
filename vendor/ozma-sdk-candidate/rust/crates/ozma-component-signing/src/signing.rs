// SPDX-License-Identifier: MIT
//! Signature profiles and algorithm-tagged trust stores on top of
//! `ozma-crypto-suite`.
//!
//! Component, update and firmware-manifest envelopes bind the signature
//! algorithm and signing key ID into the authenticated bytes. Which
//! algorithms count is decided by the trust store's [`CryptoPolicy`], not by
//! this crate. Legacy v1 Ed25519 envelopes are only accepted when a trust
//! store explicitly enables them during a migration window.

use std::collections::BTreeMap;
use std::sync::Arc;

use ozma_crypto_suite::{
    default_providers, default_registry, AlgorithmId, CryptoError, CryptoPolicy, DomainTrust,
    Providers, Purpose, SetRejection, SetVerdict, SignatureEntry, TrustStore, TrustedKey, Unusable,
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

pub const ED25519_PUBLIC_KEY_BYTES: usize = 32;
pub const ED25519_SIGNATURE_BYTES: usize = 64;
pub const ML_DSA_65_PUBLIC_KEY_BYTES: usize = 1952;
pub const ML_DSA_65_SIGNATURE_BYTES: usize = 3309;
pub const MAX_KEY_ID_BYTES: usize = 128;
/// Signing domain that owns component release and catalog envelopes.
pub const COMPONENT_DISTRIBUTION_DOMAIN: &str = "component-distribution";

/// A registered signature algorithm, as carried by v2 envelopes.
///
/// The value is the algorithm's suite byte (its `org.ozma.crypto-suite/1`
/// code). The wire spelling is the registry ID, except ML-DSA-65, which keeps
/// the `ml-dsa-65-v1` spelling existing envelopes sign over. No other
/// spelling is accepted, and an algorithm is never inferred from key or
/// signature length.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SignatureAlgorithm {
    code: u8,
}

#[allow(non_upper_case_globals)]
impl SignatureAlgorithm {
    pub const Ed25519: Self = Self { code: 1 };
    pub const MlDsa65V1: Self = Self { code: 2 };
    pub const MlDsa44: Self = Self { code: 3 };
    pub const MlDsa87: Self = Self { code: 4 };
    pub const EcdsaP256Sha256: Self = Self { code: 5 };
    pub const SlhDsaSha2_128s: Self = Self { code: 6 };
    pub const MlDsa65Ed25519: Self = Self { code: 7 };

    /// From a canonical registry ID of a signature algorithm.
    pub fn from_id(id: &str) -> Option<Self> {
        let entry = default_registry().get(id)?;
        let code = entry.suite_byte()?;
        Some(Self { code })
    }

    /// From the envelope spelling.
    pub fn from_wire(name: &str) -> Option<Self> {
        if name == "ml-dsa-65-v1" {
            return Some(Self::MlDsa65V1);
        }
        if name == "ml-dsa-65" {
            return None;
        }
        Self::from_id(name)
    }

    fn entry(self) -> &'static ozma_crypto_suite::AlgorithmEntry {
        default_registry()
            .by_code(u16::from(self.code))
            .expect("SignatureAlgorithm values are registered signature codes")
    }

    /// Canonical registry ID.
    pub fn id(self) -> AlgorithmId {
        self.entry().id.clone()
    }

    /// Envelope spelling, bound into v2 signed payloads.
    pub fn as_str(self) -> &'static str {
        if self == Self::MlDsa65V1 {
            "ml-dsa-65-v1"
        } else {
            self.entry().id.as_str()
        }
    }

    /// Stable suite byte bound into every v2 signature message.
    pub const fn suite_byte(self) -> u8 {
        self.code
    }

    pub fn public_key_len(self) -> usize {
        self.entry().sizes.public_key.unwrap_or_default()
    }

    pub fn signature_len(self) -> usize {
        self.entry().sizes.signature.unwrap_or_default()
    }
}

impl std::fmt::Display for SignatureAlgorithm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for SignatureAlgorithm {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for SignatureAlgorithm {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        Self::from_wire(&name).ok_or_else(|| {
            serde::de::Error::custom(format!("unknown signature algorithm '{name}'"))
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SigningError {
    #[error("invalid signing key id")]
    InvalidKeyId,
    #[error("duplicate signing key id '{0}'")]
    DuplicateKey(String),
    #[error("public key for '{key_id}' must be {expected} bytes for {algorithm}, got {actual}")]
    InvalidPublicKeyLength {
        key_id: String,
        algorithm: SignatureAlgorithm,
        expected: usize,
        actual: usize,
    },
    #[error("ML-DSA-65 signing failed")]
    MlDsaSigningFailed,
    #[error("signing domain '{0}' is not registered or does not match the policy")]
    InvalidDomain(String),
    #[error(transparent)]
    Crypto(#[from] CryptoError),
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TrustLookupError {
    #[error("unknown signing key '{0}'")]
    UnknownKey(String),
    #[error("signing key '{key_id}' uses {actual}, expected {expected}")]
    AlgorithmMismatch {
        key_id: String,
        expected: SignatureAlgorithm,
        actual: SignatureAlgorithm,
    },
    #[error("signature verification failed for key '{0}'")]
    BadSignature(String),
    #[error("{algorithm} is not acceptable under the trust policy: {reason}")]
    AlgorithmRejected {
        algorithm: SignatureAlgorithm,
        reason: String,
    },
    #[error("signing key '{0}' is outside its validity window")]
    KeyNotValid(String),
}

/// One trusted public key with its algorithm, key id and optional validity
/// window (Unix seconds, `not_before <= now < not_after`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedSigningKey {
    key_id: String,
    algorithm: SignatureAlgorithm,
    public_key: Vec<u8>,
    not_before: Option<u64>,
    not_after: Option<u64>,
}

impl TrustedSigningKey {
    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    pub fn algorithm(&self) -> SignatureAlgorithm {
        self.algorithm
    }

    pub fn public_key(&self) -> &[u8] {
        &self.public_key
    }

    pub fn not_before(&self) -> Option<u64> {
        self.not_before
    }

    pub fn not_after(&self) -> Option<u64> {
        self.not_after
    }

    fn valid_at(&self, now: u64) -> bool {
        self.not_before.is_none_or(|t| t <= now) && self.not_after.is_none_or(|t| now < t)
    }
}

/// Algorithm-tagged trust roots for one signing domain, with the policy that
/// decides which signatures count.
///
/// * Key IDs are unique within a store, and each names exactly one
///   `(algorithm, public key)`.
/// * The store belongs to one signing domain (default
///   `component-distribution`). Component envelopes refuse a store for any
///   other domain, so a key trusted for device updates or capabilities is
///   never accepted for component releases.
/// * The policy defaults to the SDK default policy
///   ([`CryptoPolicy::sdk_default`]).
/// * `allow_legacy_v1` is off by default. An operator must opt in for the
///   bounded migration window; v1 envelopes never carry an algorithm and are
///   always Ed25519.
#[derive(Debug, Clone)]
pub struct SigningTrustStore {
    keys: BTreeMap<String, TrustedSigningKey>,
    allow_legacy_v1: bool,
    domain: String,
    policy: Option<CryptoPolicy>,
    providers: Option<Arc<Providers>>,
}

impl Default for SigningTrustStore {
    fn default() -> Self {
        Self {
            keys: BTreeMap::new(),
            allow_legacy_v1: false,
            domain: COMPONENT_DISTRIBUTION_DOMAIN.to_owned(),
            policy: None,
            providers: None,
        }
    }
}

impl SigningTrustStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_legacy_v1(allow: bool) -> Self {
        Self {
            allow_legacy_v1: allow,
            ..Self::default()
        }
    }

    /// An empty store for another registered signing domain.
    pub fn for_domain(domain: &str) -> Result<Self, SigningError> {
        if default_registry().signing_domain(domain).is_none() {
            return Err(SigningError::InvalidDomain(domain.to_owned()));
        }
        Ok(Self {
            domain: domain.to_owned(),
            ..Self::default()
        })
    }

    /// Replace the policy. A policy scoped to another domain is refused.
    pub fn with_policy(mut self, policy: CryptoPolicy) -> Result<Self, SigningError> {
        self.set_policy(policy)?;
        Ok(self)
    }

    pub fn set_policy(&mut self, policy: CryptoPolicy) -> Result<(), SigningError> {
        if policy.domain().is_some_and(|d| d != self.domain) {
            return Err(SigningError::InvalidDomain(
                policy.domain().unwrap_or_default().to_owned(),
            ));
        }
        self.policy = Some(policy);
        Ok(())
    }

    /// Use these providers instead of the process defaults, for example to
    /// route verification through a different backend.
    pub fn with_providers(mut self, providers: Arc<Providers>) -> Self {
        self.providers = Some(providers);
        self
    }

    pub fn domain(&self) -> &str {
        &self.domain
    }

    pub fn policy(&self) -> &CryptoPolicy {
        self.policy
            .as_ref()
            .unwrap_or_else(|| CryptoPolicy::sdk_default())
    }

    pub fn providers(&self) -> &Providers {
        self.providers
            .as_deref()
            .unwrap_or_else(|| default_providers())
    }

    pub fn allow_legacy_v1(&self) -> bool {
        self.allow_legacy_v1
    }

    pub fn set_allow_legacy_v1(&mut self, allow: bool) {
        self.allow_legacy_v1 = allow;
    }

    pub fn insert(
        &mut self,
        key_id: impl Into<String>,
        algorithm: SignatureAlgorithm,
        public_key: Vec<u8>,
    ) -> Result<(), SigningError> {
        self.insert_with_validity(key_id, algorithm, public_key, None, None)
    }

    /// Insert a key that is only trusted inside `[not_before, not_after)`,
    /// for planned key rotation. An existing key ID is never replaced.
    pub fn insert_with_validity(
        &mut self,
        key_id: impl Into<String>,
        algorithm: SignatureAlgorithm,
        public_key: Vec<u8>,
        not_before: Option<u64>,
        not_after: Option<u64>,
    ) -> Result<(), SigningError> {
        let key_id = key_id.into();
        if !valid_key_id(&key_id) {
            return Err(SigningError::InvalidKeyId);
        }
        let expected = algorithm.public_key_len();
        if public_key.len() != expected {
            return Err(SigningError::InvalidPublicKeyLength {
                key_id,
                algorithm,
                expected,
                actual: public_key.len(),
            });
        }
        if self.keys.contains_key(&key_id) {
            return Err(SigningError::DuplicateKey(key_id));
        }
        self.keys.insert(
            key_id.clone(),
            TrustedSigningKey {
                key_id,
                algorithm,
                public_key,
                not_before,
                not_after,
            },
        );
        Ok(())
    }

    pub fn insert_ed25519(
        &mut self,
        key_id: impl Into<String>,
        public_key: [u8; ED25519_PUBLIC_KEY_BYTES],
    ) -> Result<(), SigningError> {
        self.insert(key_id, SignatureAlgorithm::Ed25519, public_key.to_vec())
    }

    pub fn from_ed25519_keys(
        keys: &std::collections::HashMap<String, [u8; ED25519_PUBLIC_KEY_BYTES]>,
    ) -> Result<Self, SigningError> {
        let mut store = Self::new();
        for (key_id, public_key) in keys {
            store.insert_ed25519(key_id.clone(), *public_key)?;
        }
        Ok(store)
    }

    pub fn get(&self, key_id: &str) -> Option<&TrustedSigningKey> {
        self.keys.get(key_id)
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    pub fn len(&self) -> usize {
        self.keys.len()
    }

    /// Resolve a key and require the caller's expected algorithm.
    pub fn require(
        &self,
        key_id: &str,
        expected: SignatureAlgorithm,
    ) -> Result<&TrustedSigningKey, TrustLookupError> {
        let key = self
            .keys
            .get(key_id)
            .ok_or_else(|| TrustLookupError::UnknownKey(key_id.to_owned()))?;
        if key.algorithm != expected {
            return Err(TrustLookupError::AlgorithmMismatch {
                key_id: key_id.to_owned(),
                expected,
                actual: key.algorithm,
            });
        }
        Ok(key)
    }

    /// Verify one signature under the store's policy at the current time.
    pub fn verify(
        &self,
        key_id: &str,
        algorithm: SignatureAlgorithm,
        message: &[u8],
        signature: &[u8],
    ) -> Result<(), TrustLookupError> {
        self.verify_at(key_id, algorithm, message, signature, unix_now())
    }

    /// Verify one signature under the store's policy at `now`.
    pub fn verify_at(
        &self,
        key_id: &str,
        algorithm: SignatureAlgorithm,
        message: &[u8],
        signature: &[u8],
        now: u64,
    ) -> Result<(), TrustLookupError> {
        let key = self.require(key_id, algorithm)?;
        self.check_algorithm(algorithm, now)
            .map_err(|reason| TrustLookupError::AlgorithmRejected { algorithm, reason })?;
        if !key.valid_at(now) {
            return Err(TrustLookupError::KeyNotValid(key_id.to_owned()));
        }
        if self
            .providers()
            .verify(&algorithm.id(), key.public_key(), message, signature)
            .is_ok()
        {
            Ok(())
        } else {
            Err(TrustLookupError::BadSignature(key_id.to_owned()))
        }
    }

    pub(crate) fn check_algorithm(
        &self,
        algorithm: SignatureAlgorithm,
        now: u64,
    ) -> Result<(), String> {
        self.policy()
            .check(algorithm.id().as_str(), Purpose::Signature, now)
            .map(|_| ())
            .map_err(|unusable| unusable_reason(&unusable).to_owned())
    }

    /// This store as a `DomainTrust` for signature-set evaluation.
    pub fn domain_trust(&self) -> Result<DomainTrust, SetRejection> {
        let mut trust = TrustStore::new();
        for key in self.keys.values() {
            trust
                .insert(
                    default_registry(),
                    TrustedKey::new(
                        key.algorithm.id(),
                        key.key_id.clone(),
                        key.public_key.clone(),
                    )
                    .valid_between(key.not_before, key.not_after),
                )
                .expect("keys were validated on insert");
        }
        DomainTrust::new(self.domain.clone(), self.policy().clone(), trust)
    }

    /// Evaluate a signature set over `payload` framed for `domain_string`.
    pub fn verify_set(
        &self,
        domain_string: &str,
        payload: &[u8],
        entries: &[SignatureEntry],
        now: u64,
    ) -> Result<SetVerdict, SetRejection> {
        self.domain_trust()?
            .verify(self.providers(), domain_string, payload, entries, now)
    }
}

pub(crate) fn unusable_reason(unusable: &Unusable) -> &'static str {
    match unusable {
        Unusable::Unknown => "not registered",
        Unusable::WrongPurpose => "not a signature algorithm",
        Unusable::Forbidden => "forbidden",
        Unusable::NotAllowed => "not allowed",
        Unusable::OutsideWindow => "outside its policy window",
        Unusable::Deprecated => "deprecated without a legacy opt-in",
    }
}

pub(crate) fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

pub fn valid_key_id(key_id: &str) -> bool {
    ozma_crypto_suite::valid_key_id(key_id)
}

/// Compact JSON used by every JSON-based Ozma release/update contract.
/// Field order is the struct declaration order (serde_json), not RFC 8785.
pub fn canonical_json<T: Serialize>(value: &T) -> Result<Vec<u8>, serde_json::Error> {
    serde_json::to_vec(value)
}

/// Length-prefixed v2 signature message. The domain must not include the
/// trailing separator; this helper appends it.
pub fn v2_signing_message(
    domain: &[u8],
    algorithm: SignatureAlgorithm,
    key_id: &str,
    payload: &[u8],
) -> Vec<u8> {
    ozma_crypto_suite::suite_byte_message(domain, algorithm.suite_byte(), key_id, payload)
}

/// Verify with the default providers, without policy. Returns `false` for
/// wrong lengths and for algorithms no provider implements.
pub fn verify_signature(
    algorithm: SignatureAlgorithm,
    public_key: &[u8],
    message: &[u8],
    signature: &[u8],
) -> bool {
    default_providers()
        .verify(&algorithm.id(), public_key, message, signature)
        .is_ok()
}

/// Ed25519 signing key used to produce Ed25519 release envelopes.
///
/// Implemented for [`ed25519_dalek::SigningKey`]. Runtime key types (for
/// example `ozma_crypto::IdentityKeyPair`) implement it in their own crate so
/// this crate does not depend on the runtime. Keys held in an HSM, KMS or
/// TPM implement [`ozma_crypto_suite::ExternalSigner`] instead.
pub trait Ed25519Signer {
    /// Return a 64-byte Ed25519 signature over `message`.
    fn sign_ed25519(&self, message: &[u8]) -> [u8; ED25519_SIGNATURE_BYTES];
}

impl Ed25519Signer for ed25519_dalek::SigningKey {
    fn sign_ed25519(&self, message: &[u8]) -> [u8; ED25519_SIGNATURE_BYTES] {
        use ed25519_dalek::Signer as _;
        self.sign(message).to_bytes()
    }
}

/// Sign with a 32-byte ML-DSA-65 key-generation seed that is never serialized.
pub fn sign_ml_dsa_65(seed: &[u8; 32], message: &[u8]) -> Result<Vec<u8>, SigningError> {
    default_providers()
        .signer_from_seed(&AlgorithmId::ML_DSA_65, seed)
        .and_then(|signer| signer.sign(message))
        .map_err(|_| SigningError::MlDsaSigningFailed)
}

/// Derive the raw ML-DSA-65 public key for a 32-byte seed.
pub fn ml_dsa_65_public_key(seed: &[u8; 32]) -> Result<Vec<u8>, SigningError> {
    default_providers()
        .signer_from_seed(&AlgorithmId::ML_DSA_65, seed)
        .map(|signer| signer.public_key().to_vec())
        .map_err(|_| SigningError::MlDsaSigningFailed)
}

pub fn encode_hex(bytes: &[u8]) -> String {
    ozma_crypto_suite::hex::encode(bytes)
}

/// Decode lowercase hexadecimal. Uppercase input is rejected so one signature
/// has exactly one canonical wire representation.
pub fn decode_hex(value: &str) -> Option<Vec<u8>> {
    ozma_crypto_suite::hex::decode(value)
}

pub fn decode_signature_hex(value: &str, expected: usize) -> Option<Vec<u8>> {
    if value.len() != expected.saturating_mul(2) {
        return None;
    }
    decode_hex(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trust_store_rejects_wrong_algorithm_lengths_and_duplicates() {
        let mut store = SigningTrustStore::new();
        store.insert_ed25519("release", [7; 32]).unwrap();
        assert!(matches!(
            store.insert_ed25519("release", [8; 32]),
            Err(SigningError::DuplicateKey(id)) if id == "release"
        ));
        assert!(matches!(
            store.insert("short", SignatureAlgorithm::Ed25519, vec![0; 31]),
            Err(SigningError::InvalidPublicKeyLength { .. })
        ));
        assert!(matches!(
            store.require("release", SignatureAlgorithm::MlDsa65V1),
            Err(TrustLookupError::AlgorithmMismatch { .. })
        ));
        assert!(matches!(
            store.require("missing", SignatureAlgorithm::Ed25519),
            Err(TrustLookupError::UnknownKey(_))
        ));
        assert!(!store.allow_legacy_v1());
        assert!(SigningTrustStore::with_legacy_v1(true).allow_legacy_v1());
    }

    #[test]
    fn v2_message_binds_domain_suite_and_key_id() {
        let base = v2_signing_message(
            b"ozma-test-v2",
            SignatureAlgorithm::Ed25519,
            "release-2026",
            b"{}",
        );
        let other_key = v2_signing_message(
            b"ozma-test-v2",
            SignatureAlgorithm::Ed25519,
            "release-2027",
            b"{}",
        );
        let other_alg = v2_signing_message(
            b"ozma-test-v2",
            SignatureAlgorithm::MlDsa65V1,
            "release-2026",
            b"{}",
        );
        assert_ne!(base, other_key);
        assert_ne!(base, other_alg);
        assert!(base.starts_with(b"ozma-test-v2\0\x01"));
    }

    #[test]
    fn duplicate_insert_keeps_the_original_key() {
        let mut store = SigningTrustStore::new();
        store.insert_ed25519("release", [7; 32]).unwrap();
        let _ = store.insert_ed25519("release", [8; 32]);
        assert_eq!(store.get("release").unwrap().public_key(), &[7; 32]);
    }

    #[test]
    fn wire_names_map_explicitly_to_registry_ids() {
        assert_eq!(SignatureAlgorithm::MlDsa65V1.as_str(), "ml-dsa-65-v1");
        assert_eq!(SignatureAlgorithm::MlDsa65V1.id(), AlgorithmId::ML_DSA_65);
        assert_eq!(
            SignatureAlgorithm::from_wire("ml-dsa-65-v1"),
            Some(SignatureAlgorithm::MlDsa65V1)
        );
        assert_eq!(SignatureAlgorithm::from_wire("ml-dsa-65"), None);
        assert_eq!(
            SignatureAlgorithm::from_wire("ml-dsa-87"),
            Some(SignatureAlgorithm::MlDsa87)
        );
        assert_eq!(SignatureAlgorithm::from_wire("aes-256-gcm"), None);
        assert_eq!(SignatureAlgorithm::from_wire("rsa"), None);
        assert_eq!(SignatureAlgorithm::Ed25519.suite_byte(), 1);
        assert_eq!(SignatureAlgorithm::MlDsa65V1.suite_byte(), 2);
        assert_eq!(
            SignatureAlgorithm::MlDsa65V1.signature_len(),
            ML_DSA_65_SIGNATURE_BYTES
        );
        assert_eq!(
            SignatureAlgorithm::Ed25519.public_key_len(),
            ED25519_PUBLIC_KEY_BYTES
        );
        assert!(serde_json::from_str::<SignatureAlgorithm>("\"ml-dsa-65\"").is_err());
        assert_eq!(
            serde_json::to_string(&SignatureAlgorithm::MlDsa65V1).unwrap(),
            "\"ml-dsa-65-v1\""
        );
    }

    #[test]
    fn stores_belong_to_one_registered_domain() {
        assert_eq!(
            SigningTrustStore::new().domain(),
            COMPONENT_DISTRIBUTION_DOMAIN
        );
        assert!(SigningTrustStore::for_domain("device-update-contract").is_ok());
        assert!(matches!(
            SigningTrustStore::for_domain("somewhere"),
            Err(SigningError::InvalidDomain(_))
        ));
        let scoped = CryptoPolicy::from_json(
            r#"{"allowed":["ml-dsa-65"],"domain":"controller-capability"}"#,
            Arc::new(default_registry().clone()),
        )
        .unwrap();
        assert!(SigningTrustStore::new().with_policy(scoped).is_err());
    }
}
