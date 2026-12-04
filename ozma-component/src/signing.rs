//! Shared signature profiles and algorithm-tagged trust stores.
//!
//! Component, update and firmware-manifest envelopes all bind the signature
//! algorithm and signing key id into the authenticated bytes. Legacy v1
//! Ed25519 envelopes are only accepted when a trust store explicitly enables
//! them during a migration window.

use std::collections::{BTreeMap, HashMap};

use aws_lc_rs::signature::{
    KeyPair, PqdsaKeyPair, UnparsedPublicKey, ML_DSA_65, ML_DSA_65_SIGNING,
};
use ozma_crypto::IdentityKeyPair;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const ED25519_PUBLIC_KEY_BYTES: usize = 32;
pub const ED25519_SIGNATURE_BYTES: usize = 64;
pub const ML_DSA_65_PUBLIC_KEY_BYTES: usize = 1952;
pub const ML_DSA_65_SIGNATURE_BYTES: usize = 3309;
pub const MAX_KEY_ID_BYTES: usize = 128;

/// Signature profiles used by signed release and update envelopes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SignatureAlgorithm {
    #[serde(rename = "ed25519")]
    Ed25519,
    #[serde(rename = "ml-dsa-65-v1")]
    MlDsa65V1,
}

impl SignatureAlgorithm {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ed25519 => "ed25519",
            Self::MlDsa65V1 => "ml-dsa-65-v1",
        }
    }

    /// Stable suite byte bound into every v2 signature message.
    pub const fn suite_byte(self) -> u8 {
        match self {
            Self::Ed25519 => 1,
            Self::MlDsa65V1 => 2,
        }
    }

    pub const fn public_key_len(self) -> usize {
        match self {
            Self::Ed25519 => ED25519_PUBLIC_KEY_BYTES,
            Self::MlDsa65V1 => ML_DSA_65_PUBLIC_KEY_BYTES,
        }
    }

    pub const fn signature_len(self) -> usize {
        match self {
            Self::Ed25519 => ED25519_SIGNATURE_BYTES,
            Self::MlDsa65V1 => ML_DSA_65_SIGNATURE_BYTES,
        }
    }
}

impl std::fmt::Display for SignatureAlgorithm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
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
}

/// One trusted public key with its algorithm and key id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedSigningKey {
    key_id: String,
    algorithm: SignatureAlgorithm,
    public_key: Vec<u8>,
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

    fn verify(&self, message: &[u8], signature: &[u8]) -> bool {
        verify_signature(self.algorithm, &self.public_key, message, signature)
    }
}

/// Algorithm-tagged trust roots for signed release/update envelopes.
///
/// `allow_legacy_v1` is deliberately off by default. An operator must opt in
/// for the bounded migration window; v1 envelopes never carry an algorithm and
/// are always Ed25519.
#[derive(Debug, Clone, Default)]
pub struct SigningTrustStore {
    keys: BTreeMap<String, TrustedSigningKey>,
    allow_legacy_v1: bool,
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
        if self
            .keys
            .insert(
                key_id.clone(),
                TrustedSigningKey {
                    key_id: key_id.clone(),
                    algorithm,
                    public_key,
                },
            )
            .is_some()
        {
            return Err(SigningError::DuplicateKey(key_id));
        }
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
        keys: &HashMap<String, [u8; ED25519_PUBLIC_KEY_BYTES]>,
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

    pub fn verify(
        &self,
        key_id: &str,
        algorithm: SignatureAlgorithm,
        message: &[u8],
        signature: &[u8],
    ) -> Result<(), TrustLookupError> {
        let key = self.require(key_id, algorithm)?;
        if key.verify(message, signature) {
            Ok(())
        } else {
            Err(TrustLookupError::BadSignature(key_id.to_owned()))
        }
    }
}

pub fn valid_key_id(key_id: &str) -> bool {
    !key_id.is_empty()
        && key_id.len() <= MAX_KEY_ID_BYTES
        && key_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

/// Compact JSON used by every JSON-based Ozma release/update contract.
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
    let mut message = Vec::with_capacity(domain.len() + 1 + 1 + 4 + key_id.len() + payload.len());
    message.extend_from_slice(domain);
    message.push(0);
    message.push(algorithm.suite_byte());
    message.extend_from_slice(&(key_id.len() as u32).to_be_bytes());
    message.extend_from_slice(key_id.as_bytes());
    message.extend_from_slice(payload);
    message
}

pub fn verify_signature(
    algorithm: SignatureAlgorithm,
    public_key: &[u8],
    message: &[u8],
    signature: &[u8],
) -> bool {
    if public_key.len() != algorithm.public_key_len()
        || signature.len() != algorithm.signature_len()
    {
        return false;
    }
    match algorithm {
        SignatureAlgorithm::Ed25519 => {
            let Ok(public_key) = <&[u8; ED25519_PUBLIC_KEY_BYTES]>::try_from(public_key) else {
                return false;
            };
            let Ok(signature) = <&[u8; ED25519_SIGNATURE_BYTES]>::try_from(signature) else {
                return false;
            };
            IdentityKeyPair::verify(message, signature, public_key)
        }
        SignatureAlgorithm::MlDsa65V1 => UnparsedPublicKey::new(&ML_DSA_65, public_key)
            .verify(message, signature)
            .is_ok(),
    }
}

/// Sign with a 32-byte ML-DSA-65 key-generation seed that is never serialized.
pub fn sign_ml_dsa_65(seed: &[u8; 32], message: &[u8]) -> Result<Vec<u8>, SigningError> {
    let key = PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, seed)
        .map_err(|_| SigningError::MlDsaSigningFailed)?;
    let mut signature = vec![0u8; ML_DSA_65_SIGNATURE_BYTES];
    key.sign(message, &mut signature)
        .map_err(|_| SigningError::MlDsaSigningFailed)?;
    Ok(signature)
}

/// Derive the raw ML-DSA-65 public key for a 32-byte seed.
pub fn ml_dsa_65_public_key(seed: &[u8; 32]) -> Result<Vec<u8>, SigningError> {
    let key = PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, seed)
        .map_err(|_| SigningError::MlDsaSigningFailed)?;
    Ok(key.public_key().as_ref().to_vec())
}

pub fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        encoded.push(HEX[(byte >> 4) as usize] as char);
        encoded.push(HEX[(byte & 0x0f) as usize] as char);
    }
    encoded
}

/// Decode lowercase hexadecimal. Uppercase input is rejected so one signature
/// has exactly one canonical wire representation.
pub fn decode_hex(value: &str) -> Option<Vec<u8>> {
    if !value.len().is_multiple_of(2) {
        return None;
    }
    let mut output = Vec::with_capacity(value.len() / 2);
    for pair in value.as_bytes().as_chunks::<2>().0 {
        output.push((from_hex(pair[0])? << 4) | from_hex(pair[1])?);
    }
    Some(output)
}

pub fn decode_signature_hex(value: &str, expected: usize) -> Option<Vec<u8>> {
    if value.len() != expected.saturating_mul(2) {
        return None;
    }
    decode_hex(value)
}

fn from_hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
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
}
