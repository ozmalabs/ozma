// SPDX-License-Identifier: MIT
//! Signature sets, algorithm-tagged trust stores and per-domain trust.
//!
//! A signature set is a list of `{algorithm, key_id, signature}` entries over
//! one payload. Each entry signs its own framed message, which binds the
//! domain, its algorithm and its key ID. The verifier's policy, not the set,
//! decides what is enough.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

use crate::error::CryptoError;
use crate::hex;
use crate::id::{valid_algorithm_id, AlgorithmId, Class, Purpose};
use crate::message::{algorithm_id_message, suite_byte_message};
use crate::policy::{CryptoPolicy, Rule, Unusable};
use crate::providers::Providers;
use crate::registry::{AlgorithmEntry, Framing, Registry};

/// Most entries accepted in one signature set. Formats may set a lower bound.
pub const MAX_SIGNATURE_SET_ENTRIES: usize = 16;
pub const MAX_KEY_ID_BYTES: usize = 128;

/// Key IDs are 1 to 128 bytes of ASCII letters, digits, `-`, `_` and `.`.
pub fn valid_key_id(key_id: &str) -> bool {
    !key_id.is_empty()
        && key_id.len() <= MAX_KEY_ID_BYTES
        && key_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// One signature. `algorithm` is kept as the string received so that IDs
/// unknown to this verifier can be reported and ignored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignatureEntry {
    pub algorithm: String,
    pub key_id: String,
    pub signature: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SignatureEntryWire {
    algorithm: String,
    key_id: String,
    signature: String,
}

impl Serialize for SignatureEntry {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        SignatureEntryWire {
            algorithm: self.algorithm.clone(),
            key_id: self.key_id.clone(),
            signature: hex::encode(&self.signature),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for SignatureEntry {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = SignatureEntryWire::deserialize(deserializer)?;
        let signature = hex::decode(&wire.signature)
            .ok_or_else(|| serde::de::Error::custom("signature must be lowercase hexadecimal"))?;
        Ok(Self {
            algorithm: wire.algorithm,
            key_id: wire.key_id,
            signature,
        })
    }
}

/// One trusted public key: an `(algorithm, key_id)` pair, optionally bounded
/// in time (Unix seconds, `not_before <= now < not_after`) for rotation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedKey {
    pub algorithm: AlgorithmId,
    pub key_id: String,
    pub public_key: Vec<u8>,
    pub not_before: Option<u64>,
    pub not_after: Option<u64>,
}

impl TrustedKey {
    pub fn new(algorithm: AlgorithmId, key_id: impl Into<String>, public_key: Vec<u8>) -> Self {
        Self {
            algorithm,
            key_id: key_id.into(),
            public_key,
            not_before: None,
            not_after: None,
        }
    }

    pub fn valid_between(mut self, not_before: Option<u64>, not_after: Option<u64>) -> Self {
        self.not_before = not_before;
        self.not_after = not_after;
        self
    }

    fn valid_at(&self, now: u64) -> bool {
        self.not_before.is_none_or(|t| t <= now) && self.not_after.is_none_or(|t| now < t)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TrustError {
    #[error("invalid key id '{0}'")]
    InvalidKeyId(String),
    #[error("key '{key_id}' for '{algorithm}' is already trusted")]
    Duplicate {
        algorithm: AlgorithmId,
        key_id: String,
    },
    #[error(transparent)]
    Crypto(#[from] CryptoError),
}

/// Trusted keys indexed by `(algorithm, key_id)`. A key trusted for one
/// algorithm is never used for another, including the components of a
/// composite.
#[derive(Debug, Clone, Default)]
pub struct TrustStore {
    keys: BTreeMap<(AlgorithmId, String), TrustedKey>,
}

impl TrustStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a key after checking its key ID and its length against the
    /// registry. An existing `(algorithm, key_id)` pair is not replaced.
    pub fn insert(&mut self, registry: &Registry, key: TrustedKey) -> Result<(), TrustError> {
        if !valid_key_id(&key.key_id) {
            return Err(TrustError::InvalidKeyId(key.key_id));
        }
        let entry = registry.require(key.algorithm.as_str(), Purpose::Signature)?;
        let expected = entry.sizes.public_key.unwrap_or_default();
        if key.public_key.len() != expected {
            return Err(CryptoError::InvalidLength {
                algorithm: entry.id.clone(),
                field: "public key",
                expected,
                actual: key.public_key.len(),
            }
            .into());
        }
        let index = (entry.id.clone(), key.key_id.clone());
        if self.keys.contains_key(&index) {
            return Err(TrustError::Duplicate {
                algorithm: index.0,
                key_id: index.1,
            });
        }
        self.keys.insert(index, key);
        Ok(())
    }

    pub fn get(&self, algorithm: &AlgorithmId, key_id: &str) -> Option<&TrustedKey> {
        self.keys.get(&(algorithm.clone(), key_id.to_owned()))
    }

    /// Whether any algorithm has a key with this ID.
    pub fn has_key_id(&self, key_id: &str) -> bool {
        self.keys.keys().any(|(_, id)| id == key_id)
    }

    pub fn keys(&self) -> impl Iterator<Item = &TrustedKey> {
        self.keys.values()
    }

    pub fn len(&self) -> usize {
        self.keys.len()
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }
}

/// Why an entry did not count. Ignored entries never cause rejection by
/// themselves; under rule `all` any ignored entry fails the rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IgnoredReason {
    UnknownAlgorithm,
    NotAllowed,
    Deprecated,
    OutsideWindow,
    /// The signing-domain format does not carry this algorithm.
    FormatAlgorithm,
    Unavailable,
    UnknownKey,
    KeyNotValid,
    InvalidSignature,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryOutcome {
    Counted,
    Ignored(IgnoredReason),
}

/// Per-entry result of evaluating a signature set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetVerdict {
    pub outcomes: Vec<(String, String, EntryOutcome)>,
    /// Counted `(algorithm, key_id)` pairs, in entry order.
    pub counted: Vec<(AlgorithmId, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SetRejection {
    #[error("signature set is empty")]
    Empty,
    #[error("signature set has {0} entries, more than allowed")]
    TooMany(usize),
    #[error("entry {index} is malformed: {reason}")]
    Malformed { index: usize, reason: String },
    #[error("({algorithm}, {key_id}) appears more than once")]
    Duplicate { algorithm: String, key_id: String },
    #[error("entry uses forbidden algorithm '{0}'")]
    Forbidden(AlgorithmId),
    #[error("domain string {0:?} does not belong to this signing domain")]
    WrongDomain(String),
    #[error(
        "profile '{profile}' version {version} is not registered for signing domain '{domain}'"
    )]
    WrongProfile {
        domain: String,
        version: u32,
        profile: String,
    },
    #[error("framing {0:?} is implemented by the owning format, not this crate")]
    UnsupportedFraming(Framing),
    #[error("policy rule {rule:?} not met")]
    RuleNotMet { rule: Rule, verdict: SetVerdict },
}

/// Evaluate `entries` under `policy` and `trust`. `message(entry, key_id)`
/// returns the exact bytes the entry must have signed.
pub fn evaluate(
    policy: &CryptoPolicy,
    trust: &TrustStore,
    providers: &Providers,
    entries: &[SignatureEntry],
    format_algorithms: &[AlgorithmId],
    now: u64,
    message: &dyn Fn(&AlgorithmEntry, &str) -> Vec<u8>,
) -> Result<SetVerdict, SetRejection> {
    if entries.is_empty() {
        return Err(SetRejection::Empty);
    }
    if entries.len() > MAX_SIGNATURE_SET_ENTRIES {
        return Err(SetRejection::TooMany(entries.len()));
    }
    let registry = policy.registry();
    let mut seen = BTreeSet::new();
    // Structural pass first: a malformed or forbidden entry rejects the set
    // before any signature is verified.
    for (index, entry) in entries.iter().enumerate() {
        let malformed = |reason: &str| SetRejection::Malformed {
            index,
            reason: reason.to_owned(),
        };
        if !valid_algorithm_id(&entry.algorithm) {
            return Err(malformed("invalid algorithm id"));
        }
        if !valid_key_id(&entry.key_id) {
            return Err(malformed("invalid key id"));
        }
        if !seen.insert((entry.algorithm.as_str(), entry.key_id.as_str())) {
            return Err(SetRejection::Duplicate {
                algorithm: entry.algorithm.clone(),
                key_id: entry.key_id.clone(),
            });
        }
        if let Some(known) = registry.get(&entry.algorithm) {
            if known.purpose != Purpose::Signature {
                return Err(malformed("not a signature algorithm"));
            }
            if known.sizes.signature != Some(entry.signature.len()) {
                return Err(malformed("signature length does not match the algorithm"));
            }
            if policy.check(&entry.algorithm, Purpose::Signature, now) == Err(Unusable::Forbidden) {
                return Err(SetRejection::Forbidden(known.id.clone()));
            }
        } else if registry.resolve(&entry.algorithm).is_some() {
            return Err(malformed(
                "alias spelling; signature sets use canonical ids",
            ));
        }
    }

    let mut verdict = SetVerdict {
        outcomes: Vec::with_capacity(entries.len()),
        counted: Vec::new(),
    };
    for entry in entries {
        let outcome = match evaluate_entry(
            policy,
            trust,
            providers,
            entry,
            format_algorithms,
            now,
            message,
        ) {
            Ok(id) => {
                verdict.counted.push((id, entry.key_id.clone()));
                EntryOutcome::Counted
            }
            Err(reason) => EntryOutcome::Ignored(reason),
        };
        verdict
            .outcomes
            .push((entry.algorithm.clone(), entry.key_id.clone(), outcome));
    }

    let class = |id: &AlgorithmId| registry.get(id.as_str()).map(|e| e.class);
    let met = match policy.rule() {
        Rule::Any => !verdict.counted.is_empty(),
        Rule::All => !verdict.counted.is_empty() && verdict.counted.len() == verdict.outcomes.len(),
        Rule::Threshold { count } => verdict.counted.len() >= *count as usize,
        Rule::AllOf { algorithms } => algorithms
            .iter()
            .all(|a| verdict.counted.iter().any(|(id, _)| id == a)),
        Rule::HybridRequired => {
            let has = |c| verdict.counted.iter().any(|(id, _)| class(id) == Some(c));
            has(Class::Hybrid) || (has(Class::PostQuantum) && has(Class::Classical))
        }
    };
    if met {
        Ok(verdict)
    } else {
        Err(SetRejection::RuleNotMet {
            rule: policy.rule().clone(),
            verdict,
        })
    }
}

fn evaluate_entry(
    policy: &CryptoPolicy,
    trust: &TrustStore,
    providers: &Providers,
    entry: &SignatureEntry,
    format_algorithms: &[AlgorithmId],
    now: u64,
    message: &dyn Fn(&AlgorithmEntry, &str) -> Vec<u8>,
) -> Result<AlgorithmId, IgnoredReason> {
    let known = policy
        .check(&entry.algorithm, Purpose::Signature, now)
        .map_err(|unusable| match unusable {
            Unusable::Unknown => IgnoredReason::UnknownAlgorithm,
            Unusable::Deprecated => IgnoredReason::Deprecated,
            Unusable::OutsideWindow => IgnoredReason::OutsideWindow,
            _ => IgnoredReason::NotAllowed,
        })?;
    if !format_algorithms.is_empty() && !format_algorithms.contains(&known.id) {
        return Err(IgnoredReason::FormatAlgorithm);
    }
    let key = trust
        .get(&known.id, &entry.key_id)
        .ok_or(IgnoredReason::UnknownKey)?;
    if !key.valid_at(now) {
        return Err(IgnoredReason::KeyNotValid);
    }
    let bytes = message(known, &entry.key_id);
    match providers.verify(&known.id, &key.public_key, &bytes, &entry.signature) {
        Ok(()) => Ok(known.id.clone()),
        Err(CryptoError::Unavailable(_)) => Err(IgnoredReason::Unavailable),
        Err(_) => Err(IgnoredReason::InvalidSignature),
    }
}

/// Keys and policy for one signing domain. Keys configured here are never
/// consulted for any other domain.
#[derive(Debug, Clone)]
pub struct DomainTrust {
    domain: String,
    policy: CryptoPolicy,
    trust: TrustStore,
}

impl DomainTrust {
    /// `domain` must be a registered signing domain; a policy scoped to a
    /// different domain is refused.
    pub fn new(
        domain: impl Into<String>,
        policy: CryptoPolicy,
        trust: TrustStore,
    ) -> Result<Self, SetRejection> {
        let domain = domain.into();
        if policy.registry().signing_domain(&domain).is_none()
            || policy.domain().is_some_and(|d| d != domain)
        {
            return Err(SetRejection::WrongDomain(domain));
        }
        Ok(Self {
            domain,
            policy,
            trust,
        })
    }

    pub fn domain(&self) -> &str {
        &self.domain
    }

    pub fn policy(&self) -> &CryptoPolicy {
        &self.policy
    }

    pub fn trust(&self) -> &TrustStore {
        &self.trust
    }

    pub fn trust_mut(&mut self) -> &mut TrustStore {
        &mut self.trust
    }

    /// Verify a signature set over `payload` framed with `domain_string`,
    /// which must be one of this signing domain's registered strings.
    /// Supports the `suite-byte-v2` and `algorithm-id-v1` framings.
    pub fn verify(
        &self,
        providers: &Providers,
        domain_string: &str,
        payload: &[u8],
        entries: &[SignatureEntry],
        now: u64,
    ) -> Result<SetVerdict, SetRejection> {
        let domain = self
            .policy
            .registry()
            .signing_domain(&self.domain)
            .expect("checked in new");
        let format = domain
            .formats
            .iter()
            .find(|f| f.domains.iter().any(|d| d == domain_string))
            .ok_or_else(|| SetRejection::WrongDomain(domain_string.to_owned()))?;
        let framing = format.framing;
        let bytes = domain_string.as_bytes();
        let message = |entry: &AlgorithmEntry, key_id: &str| match framing {
            Framing::SuiteByteV2 => suite_byte_message(
                bytes,
                entry.suite_byte().expect("signature codes fit a byte"),
                key_id,
                payload,
            ),
            _ => algorithm_id_message(bytes, &entry.id, key_id, payload),
        };
        if !matches!(framing, Framing::SuiteByteV2 | Framing::AlgorithmIdV1) {
            return Err(SetRejection::UnsupportedFraming(framing));
        }
        evaluate(
            &self.policy,
            &self.trust,
            providers,
            entries,
            &format.algorithms,
            now,
            &message,
        )
    }

    /// Verify a signature set for an owner-defined profile-specific format.
    ///
    /// The `version` and `profile` must select a registered
    /// [`Framing::OzmaosProfile`] format in this [`DomainTrust`]'s domain.
    /// The owner supplies the exact signed-message builder; this crate still
    /// enforces the format's algorithm set, the configured policy, trusted
    /// keys, key validity windows, provider verification, and policy rule.
    /// The callback MUST implement the selected profile's canonical framing
    /// and bind every field required by that profile.
    pub fn verify_profile<F>(
        &self,
        providers: &Providers,
        version: u32,
        profile: &str,
        entries: &[SignatureEntry],
        now: u64,
        message: F,
    ) -> Result<SetVerdict, SetRejection>
    where
        F: Fn(&AlgorithmEntry, &str) -> Vec<u8>,
    {
        let domain = self
            .policy
            .registry()
            .signing_domain(&self.domain)
            .expect("checked in new");
        let format = domain
            .formats
            .iter()
            .find(|format| format.version == version && format.profile.as_deref() == Some(profile))
            .ok_or_else(|| SetRejection::WrongProfile {
                domain: self.domain.clone(),
                version,
                profile: profile.to_owned(),
            })?;
        if format.framing != Framing::OzmaosProfile {
            return Err(SetRejection::UnsupportedFraming(format.framing));
        }
        evaluate(
            &self.policy,
            &self.trust,
            providers,
            entries,
            &format.algorithms,
            now,
            &message,
        )
    }
}
