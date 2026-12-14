// SPDX-License-Identifier: AGPL-3.0-only
//! Manifest signature sets, verified with `ozma-crypto-suite` under a crypto
//! policy in the `controller-capability` signing domain.
//!
//! Each signature covers `ozma-controller-capability-v1 || 0 ||
//! u32be(len alg) || alg || u32be(len key) || key || JCS(manifest)` (the
//! crypto suite's `algorithm-id-v1` framing).
//!
//! Revision 3 (A4.3) rules, all from the crypto suite: an unknown algorithm
//! ID is ignored; a malformed entry, a duplicate `(algorithm, key_id)`, an
//! alias spelling, a non-signature algorithm, a wrong length or a forbidden
//! algorithm rejects the whole set; composite parts sign
//! `"ozma-composite-signature-v1" || 0 || lp(id) || M`; trust is per
//! `(algorithm, key_id)`; the policy is evaluated at a given time.
//!
//! The draft-1/revision-2 behaviours ([`UnknownAlgorithms::Reject`],
//! [`CompositeEncoding::ConcatenatedParts`]) remain available only to read
//! old fixtures; revision-3 verifiers must ship before publishers add
//! signatures older verifiers do not know.

use std::collections::BTreeSet;
use std::sync::Arc;

use ozma_crypto_suite::{
    algorithm_id_message, canonical_json_rfc8785, AlgorithmId, CryptoError, CryptoPolicy,
    DomainTrust, Providers, Purpose, Registry, Rule, SetRejection, SignatureEntry, TrustStore,
    TrustedKey, Verifier,
};
use serde_json::Value;

use crate::manifest::{ManifestDocument, ManifestError, SignatureDoc};

/// The contract's default crypto policy.
pub const DEFAULT_POLICY: &str = r#"{"allowed": ["ml-dsa-65"], "rule": {"kind": "any"}}"#;

/// The crypto-suite signing domain of controller capability manifests.
pub const SIGNING_DOMAIN_ID: &str = "controller-capability";
/// The domain string inside the signed bytes.
pub const SIGNING_DOMAIN: &str = "ozma-controller-capability-v1";

/// How unknown algorithm IDs in a signature set are treated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UnknownAlgorithms {
    /// Draft 1 / revision 2: reject the manifest.
    Reject,
    /// Revision 3 / crypto suite: ignore the entry (it does not count).
    #[default]
    Ignore,
}

/// How composite (hybrid) signatures are encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CompositeEncoding {
    /// Draft 1 / revision 2: each part signs the manifest message itself.
    ConcatenatedParts,
    /// Revision 3: crypto suite `ozma-composite-v1` (domain-separated parts).
    #[default]
    CryptoSuite,
}

fn sig_err(msg: impl Into<String>) -> ManifestError {
    ManifestError::Signature(msg.into())
}

/// The canonical bytes of the `manifest` object.
pub fn canonical_manifest(raw_manifest: &Value) -> Result<Vec<u8>, ManifestError> {
    canonical_json_rfc8785(raw_manifest).map_err(|e| ManifestError::Schema(e.to_string()))
}

/// The bytes one signature covers.
pub fn signing_message(
    raw_manifest: &Value,
    algorithm: &str,
    key_id: &str,
) -> Result<Vec<u8>, ManifestError> {
    let id = AlgorithmId::new(algorithm).map_err(|e| ManifestError::Schema(e.to_string()))?;
    Ok(algorithm_id_message(
        SIGNING_DOMAIN.as_bytes(),
        &id,
        key_id,
        &canonical_manifest(raw_manifest)?,
    ))
}

fn decode_hex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

fn encode_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Set rules that reject whatever the policy: a repeated `(algorithm,
/// key_id)`, an alias spelling, a registered algorithm that is not a
/// signature algorithm, a length other than the registered size. An unknown
/// algorithm ID is ignored (revision 3) unless `unknown` says otherwise.
pub fn check_signature_shape(
    signatures: &[SignatureDoc],
    registry: &Registry,
    unknown: UnknownAlgorithms,
) -> Result<(), ManifestError> {
    let mut seen = BTreeSet::new();
    for s in signatures {
        if !seen.insert((s.algorithm.as_str(), s.key_id.as_str())) {
            return Err(sig_err(format!(
                "duplicate signature {} {}",
                s.algorithm, s.key_id
            )));
        }
        match registry.get(&s.algorithm) {
            Some(entry) if entry.purpose == Purpose::Signature => {
                let bytes = entry.sizes.signature.unwrap_or_default();
                if s.signature.len() != 2 * bytes {
                    return Err(sig_err(format!(
                        "{} signature must be {bytes} bytes",
                        s.algorithm
                    )));
                }
            }
            Some(_) => return Err(sig_err(format!("{} is not a signature algorithm", s.algorithm))),
            None => {
                if let Some(canonical) = registry.resolve(&s.algorithm) {
                    return Err(sig_err(format!(
                        "signature algorithm {} is an alias of {}; signature sets use canonical IDs",
                        s.algorithm, canonical.id
                    )));
                }
                if unknown == UnknownAlgorithms::Reject {
                    return Err(sig_err(format!("unknown signature algorithm {}", s.algorithm)));
                }
            }
        }
    }
    Ok(())
}

/// Verifies an A4.1 composite: public key and signature are the components'
/// concatenated in ID order, each verified over the same message.
struct ConcatenatedComposite {
    id: AlgorithmId,
    parts: Vec<(Arc<dyn Verifier>, usize, usize)>,
}

impl Verifier for ConcatenatedComposite {
    fn algorithm(&self) -> &AlgorithmId {
        &self.id
    }

    fn provider(&self) -> &str {
        "ozma-capability-a41-concatenated"
    }

    fn verify(&self, public_key: &[u8], message: &[u8], signature: &[u8]) -> Result<(), CryptoError> {
        let (mut key, mut sig) = (public_key, signature);
        for (verifier, key_len, sig_len) in &self.parts {
            if key.len() < *key_len || sig.len() < *sig_len {
                return Err(CryptoError::VerificationFailed(self.id.clone()));
            }
            verifier.verify(&key[..*key_len], message, &sig[..*sig_len])?;
            key = &key[*key_len..];
            sig = &sig[*sig_len..];
        }
        if key.is_empty() && sig.is_empty() {
            Ok(())
        } else {
            Err(CryptoError::VerificationFailed(self.id.clone()))
        }
    }
}

/// Install A4.1 composite verifiers for every registered hybrid signature.
fn install_concatenated_composites(providers: &mut Providers) -> Result<(), CryptoError> {
    let registry = providers.registry().clone();
    for entry in registry.entries() {
        if entry.purpose != Purpose::Signature || entry.components.is_empty() {
            continue;
        }
        let mut parts = Vec::new();
        for component in &entry.components {
            let c = registry.require(component.as_str(), Purpose::Signature)?;
            parts.push((
                providers.verifier(component)?,
                c.sizes.public_key.unwrap_or_default(),
                c.sizes.signature.unwrap_or_default(),
            ));
        }
        providers.register_verifier(Arc::new(ConcatenatedComposite {
            id: entry.id.clone(),
            parts,
        }))?;
    }
    Ok(())
}

/// A trusted manifest-signing key, as configured by local policy.
#[derive(Debug, Clone)]
pub struct ManifestKey {
    pub algorithm: String,
    pub key_id: String,
    pub public_key: Vec<u8>,
}

/// Verifies manifest signature sets under one crypto policy and trust store
/// for the `controller-capability` signing domain. Keys configured here are
/// never consulted for any other signing domain.
#[derive(Clone)]
pub struct ManifestVerifier {
    domain: DomainTrust,
    providers: Providers,
    unknown: UnknownAlgorithms,
}

impl std::fmt::Debug for ManifestVerifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ManifestVerifier")
            .field("domain", &self.domain.domain())
            .field("unknown", &self.unknown)
            .finish()
    }
}

/// Errors building a verifier.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VerifierError {
    #[error("crypto policy: {0}")]
    Policy(String),
    #[error("trust store: {0}")]
    Trust(String),
    #[error("crypto providers: {0}")]
    Providers(String),
}

impl ManifestVerifier {
    /// Build a verifier from an `org.ozma.crypto-policy/1` document and keys.
    pub fn new(
        policy_json: &str,
        keys: &[ManifestKey],
        unknown: UnknownAlgorithms,
        composite: CompositeEncoding,
    ) -> Result<Self, VerifierError> {
        let registry = Arc::new(ozma_crypto_suite::default_registry().clone());
        let policy = CryptoPolicy::from_json(policy_json, registry.clone())
            .map_err(|e| VerifierError::Policy(e.to_string()))?;
        let mut trust = TrustStore::new();
        for key in keys {
            let algorithm = AlgorithmId::new(key.algorithm.clone())
                .map_err(|e| VerifierError::Trust(e.to_string()))?;
            trust
                .insert(
                    &registry,
                    TrustedKey::new(algorithm, key.key_id.clone(), key.public_key.clone()),
                )
                .map_err(|e| VerifierError::Trust(e.to_string()))?;
        }
        let domain = DomainTrust::new(SIGNING_DOMAIN_ID, policy, trust)
            .map_err(|e| VerifierError::Policy(e.to_string()))?;
        let mut providers = Providers::with_defaults(registry);
        if composite == CompositeEncoding::ConcatenatedParts {
            install_concatenated_composites(&mut providers)
                .map_err(|e| VerifierError::Providers(e.to_string()))?;
        }
        Ok(Self {
            domain,
            providers,
            unknown,
        })
    }

    /// The contract's default policy (only `ml-dsa-65`, rule `any`) with
    /// revision-3 rules.
    pub fn default_policy(keys: &[ManifestKey]) -> Result<Self, VerifierError> {
        Self::new(
            DEFAULT_POLICY,
            keys,
            UnknownAlgorithms::Ignore,
            CompositeEncoding::CryptoSuite,
        )
    }

    pub fn registry(&self) -> &Registry {
        self.providers.registry()
    }

    /// Verify a document's signatures now. Returns the counted
    /// `(algorithm, key_id)` pairs. Runs before the host acts on any other
    /// field, and again whenever a stored manifest is reopened: the result
    /// does not survive a policy, registry or trust change.
    pub fn verify(&self, doc: &ManifestDocument) -> Result<Vec<(String, String)>, ManifestError> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or_default();
        self.verify_at(doc, now)
    }

    /// Verify at Unix time `now` (seconds).
    pub fn verify_at(&self, doc: &ManifestDocument, now: u64) -> Result<Vec<(String, String)>, ManifestError> {
        check_signature_shape(&doc.signatures, self.registry(), self.unknown)?;
        let payload = canonical_manifest(&doc.raw_manifest)?;
        let entries: Vec<SignatureEntry> = doc
            .signatures
            .iter()
            .map(|s| {
                Ok(SignatureEntry {
                    algorithm: s.algorithm.clone(),
                    key_id: s.key_id.clone(),
                    signature: decode_hex(&s.signature)
                        .ok_or_else(|| ManifestError::Schema("signature hex".into()))?,
                })
            })
            .collect::<Result<_, ManifestError>>()?;
        let verdict = self
            .domain
            .verify(&self.providers, SIGNING_DOMAIN, &payload, &entries, now)
            .map_err(|rejection| match rejection {
                SetRejection::RuleNotMet { rule, verdict } => {
                    not_met(&rule, verdict.counted.iter().map(|(a, _)| a.as_str()))
                }
                SetRejection::Duplicate { algorithm, key_id } => {
                    sig_err(format!("duplicate signature {algorithm} {key_id}"))
                }
                SetRejection::Forbidden(id) => sig_err(format!("forbidden signature algorithm {id}")),
                other => sig_err(other.to_string()),
            })?;
        Ok(verdict
            .counted
            .iter()
            .map(|(a, k)| (a.to_string(), k.clone()))
            .collect())
    }
}

fn not_met<'a>(rule: &Rule, algorithms: impl Iterator<Item = &'a str>) -> ManifestError {
    let kind = match rule {
        Rule::Any => "any",
        Rule::All => "all",
        Rule::Threshold { .. } => "threshold",
        Rule::AllOf { .. } => "all-of",
        Rule::HybridRequired => "hybrid-required",
    };
    let have: BTreeSet<&str> = algorithms.collect();
    let have = if have.is_empty() {
        "none".to_string()
    } else {
        have.into_iter().collect::<Vec<_>>().join(", ")
    };
    sig_err(format!("signature policy {kind} not met by {have}"))
}

/// Sign a document's manifest with a software key from its registry seed
/// (tests and development tooling). A composite takes its parts' seeds
/// concatenated in ID order and uses the crypto suite's construction.
/// Returns the public key.
pub fn sign_with_seed(
    doc: &mut ManifestDocument,
    algorithm: &str,
    key_id: &str,
    seed: &[u8],
) -> Result<Vec<u8>, ManifestError> {
    let providers = ozma_crypto_suite::default_providers();
    let message = signing_message(&doc.raw_manifest, algorithm, key_id)?;
    let id = AlgorithmId::new(algorithm).map_err(|e| sig_err(e.to_string()))?;
    let signer = providers
        .signer_from_seed(&id, seed)
        .map_err(|e| sig_err(e.to_string()))?;
    let signature = signer.sign(&message).map_err(|e| sig_err(e.to_string()))?;
    doc.signatures.push(SignatureDoc {
        algorithm: algorithm.into(),
        key_id: key_id.into(),
        signature: encode_hex(&signature),
    });
    Ok(signer.public_key().to_vec())
}
