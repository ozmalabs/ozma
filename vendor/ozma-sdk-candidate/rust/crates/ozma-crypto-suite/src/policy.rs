// SPDX-License-Identifier: MIT
//! `org.ozma.crypto-policy/1`: which registered algorithms are acceptable,
//! in what order, and what a signature set must contain.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::id::{valid_algorithm_id, AlgorithmId, Class, Purpose, Status};
use crate::message::push_len_prefixed;
use crate::registry::{default_registry, AlgorithmEntry, Registry};

pub const POLICY_SCHEMA: &str = "org.ozma.crypto-policy/1";
const EMBEDDED_DEFAULT_POLICY: &str = include_str!("../data/policy-default-v1.json");
/// Most algorithm IDs accepted in one negotiation offer.
pub const MAX_OFFERS: usize = 64;
const NEGOTIATION_DOMAIN: &[u8] = b"ozma-crypto-negotiation-v1";

/// What a signature set must contain to be accepted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Rule {
    /// At least one signature counts.
    Any,
    /// At least one signature counts and no signature is ignored.
    All,
    /// Signatures from at least `count` distinct trusted keys count.
    Threshold { count: u32 },
    /// For every listed algorithm, a signature with that algorithm counts.
    AllOf { algorithms: Vec<AlgorithmId> },
    /// A hybrid (composite) signature counts, or both a post-quantum and a
    /// classical signature count.
    HybridRequired,
}

/// Planned validity of one algorithm under this policy, in Unix seconds:
/// usable when `not_before <= now < not_after`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Window {
    pub algorithm: AlgorithmId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_before: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_after: Option<u64>,
}

impl Window {
    fn contains(&self, now: u64) -> bool {
        self.not_before.is_none_or(|t| t <= now) && self.not_after.is_none_or(|t| now < t)
    }
}

/// Explicit, bounded permission to keep using a deprecated algorithm.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LegacyOptIn {
    pub algorithm: AlgorithmId,
    pub not_after: u64,
    pub reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyDocument {
    #[serde(default)]
    schema: Option<String>,
    #[serde(default)]
    policy_id: Option<String>,
    #[serde(default)]
    revision: Option<u64>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    domain: Option<String>,
    allowed: Vec<String>,
    #[serde(default)]
    rule: Option<Rule>,
    #[serde(default)]
    forbidden: Vec<String>,
    #[serde(default)]
    windows: Vec<Window>,
    #[serde(default)]
    legacy: Vec<LegacyOptIn>,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PolicyError {
    #[error("policy JSON is malformed: {0}")]
    Json(String),
    #[error("policy schema must be {POLICY_SCHEMA}, got '{0}'")]
    Schema(String),
    #[error("policy names unregistered algorithm '{0}'")]
    UnknownAlgorithm(String),
    #[error("policy must use the canonical id '{canonical}' instead of alias '{alias}'")]
    NonCanonical { alias: String, canonical: String },
    #[error("algorithm '{0}' is listed twice")]
    Duplicate(String),
    #[error("algorithm '{0}' is forbidden by the registry and cannot be allowed")]
    ForbiddenInAllowed(String),
    #[error("algorithm '{0}' is both allowed and forbidden")]
    AllowedAndForbidden(String),
    #[error("invalid rule: {0}")]
    BadRule(String),
    #[error("invalid window for '{0}'")]
    BadWindow(String),
    #[error("invalid legacy opt-in for '{0}'")]
    BadLegacy(String),
    #[error("policy domain '{0}' is not a registered signing domain")]
    UnknownDomain(String),
}

/// Why an algorithm cannot be used under a policy at a given time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unusable {
    /// Not in the registry.
    Unknown,
    WrongPurpose,
    /// Forbidden by the registry (now) or by the policy.
    Forbidden,
    NotAllowed,
    OutsideWindow,
    /// Deprecated, with no current legacy opt-in.
    Deprecated,
}

/// A validated policy bound to the registry it was checked against.
#[derive(Debug, Clone)]
pub struct CryptoPolicy {
    registry: Arc<Registry>,
    policy_id: Option<String>,
    revision: Option<u64>,
    domain: Option<String>,
    allowed: Vec<AlgorithmId>,
    rule: Rule,
    forbidden: BTreeSet<AlgorithmId>,
    windows: BTreeMap<AlgorithmId, Window>,
    legacy: BTreeMap<AlgorithmId, LegacyOptIn>,
}

impl CryptoPolicy {
    /// The SDK default policy over the embedded registry.
    pub fn sdk_default() -> &'static CryptoPolicy {
        static POLICY: OnceLock<CryptoPolicy> = OnceLock::new();
        POLICY.get_or_init(|| {
            CryptoPolicy::from_json(
                EMBEDDED_DEFAULT_POLICY,
                Arc::new(default_registry().clone()),
            )
            .expect("embedded default policy is valid")
        })
    }

    pub fn embedded_default_json() -> &'static str {
        EMBEDDED_DEFAULT_POLICY
    }

    pub fn from_json(json: &str, registry: Arc<Registry>) -> Result<Self, PolicyError> {
        let doc: PolicyDocument =
            serde_json::from_str(json).map_err(|e| PolicyError::Json(e.to_string()))?;
        let _ = doc.description;
        if let Some(schema) = doc.schema {
            if schema != POLICY_SCHEMA {
                return Err(PolicyError::Schema(schema));
            }
        }
        if let Some(domain) = &doc.domain {
            if registry.signing_domain(domain).is_none() {
                return Err(PolicyError::UnknownDomain(domain.clone()));
            }
        }
        let canonical = |id: &str| -> Result<AlgorithmId, PolicyError> {
            if let Some(entry) = registry.get(id) {
                return Ok(entry.id.clone());
            }
            match registry.resolve(id) {
                Some(entry) => Err(PolicyError::NonCanonical {
                    alias: id.to_owned(),
                    canonical: entry.id.to_string(),
                }),
                None => Err(PolicyError::UnknownAlgorithm(id.to_owned())),
            }
        };
        let mut allowed = Vec::new();
        let mut seen = BTreeSet::new();
        for id in &doc.allowed {
            let id = canonical(id)?;
            if !seen.insert(id.clone()) {
                return Err(PolicyError::Duplicate(id.to_string()));
            }
            if registry.get(id.as_str()).map(|e| e.status) == Some(Status::Forbidden) {
                return Err(PolicyError::ForbiddenInAllowed(id.to_string()));
            }
            allowed.push(id);
        }
        let mut forbidden = BTreeSet::new();
        for id in &doc.forbidden {
            let id = canonical(id)?;
            if seen.contains(&id) {
                return Err(PolicyError::AllowedAndForbidden(id.to_string()));
            }
            if !forbidden.insert(id.clone()) {
                return Err(PolicyError::Duplicate(id.to_string()));
            }
        }
        let mut windows = BTreeMap::new();
        for window in doc.windows {
            let id = canonical(window.algorithm.as_str())?;
            let ordered = match (window.not_before, window.not_after) {
                (Some(a), Some(b)) => a < b,
                (None, None) => false,
                _ => true,
            };
            if !ordered || windows.insert(id.clone(), window).is_some() {
                return Err(PolicyError::BadWindow(id.to_string()));
            }
        }
        let mut legacy = BTreeMap::new();
        for opt_in in doc.legacy {
            let id = canonical(opt_in.algorithm.as_str())?;
            let entry = registry.get(id.as_str()).expect("canonical id");
            let can_deprecate = entry.status == Status::Deprecated
                || entry
                    .transitions
                    .iter()
                    .any(|t| t.status == Status::Deprecated);
            if !seen.contains(&id)
                || !can_deprecate
                || opt_in.reason.trim().is_empty()
                || legacy.insert(id.clone(), opt_in).is_some()
            {
                return Err(PolicyError::BadLegacy(id.to_string()));
            }
        }
        let rule = doc.rule.unwrap_or(Rule::Any);
        let signatures: Vec<&AlgorithmEntry> = allowed
            .iter()
            .filter_map(|id| registry.get(id.as_str()))
            .filter(|e| e.purpose == Purpose::Signature)
            .collect();
        match &rule {
            Rule::Threshold { count } if *count == 0 => {
                return Err(PolicyError::BadRule(
                    "threshold count must be at least 1".into(),
                ))
            }
            Rule::AllOf { algorithms } => {
                if algorithms.is_empty() {
                    return Err(PolicyError::BadRule(
                        "all-of needs at least one algorithm".into(),
                    ));
                }
                let mut listed = BTreeSet::new();
                for id in algorithms {
                    let id = canonical(id.as_str())?;
                    if !listed.insert(id.clone()) || !signatures.iter().any(|e| e.id == id) {
                        return Err(PolicyError::BadRule(format!(
                            "all-of algorithm '{id}' must be an allowed signature algorithm, listed once"
                        )));
                    }
                }
            }
            Rule::HybridRequired => {
                let has = |class| signatures.iter().any(|e| e.class == class);
                if !(has(Class::Hybrid) || (has(Class::PostQuantum) && has(Class::Classical))) {
                    return Err(PolicyError::BadRule(
                        "hybrid-required needs an allowed hybrid, or allowed post-quantum and classical signatures".into(),
                    ));
                }
            }
            _ => {}
        }
        Ok(Self {
            registry,
            policy_id: doc.policy_id,
            revision: doc.revision,
            domain: doc.domain,
            allowed,
            rule,
            forbidden,
            windows,
            legacy,
        })
    }

    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    pub fn registry_arc(&self) -> Arc<Registry> {
        self.registry.clone()
    }

    pub fn policy_id(&self) -> Option<&str> {
        self.policy_id.as_deref()
    }

    pub fn revision(&self) -> Option<u64> {
        self.revision
    }

    /// The signing domain this policy is scoped to, if any.
    pub fn domain(&self) -> Option<&str> {
        self.domain.as_deref()
    }

    pub fn rule(&self) -> &Rule {
        &self.rule
    }

    /// Allowed IDs for `purpose`, most preferred first.
    pub fn preference(&self, purpose: Purpose) -> Vec<AlgorithmId> {
        self.allowed
            .iter()
            .filter(|id| {
                self.registry
                    .get(id.as_str())
                    .is_some_and(|e| e.purpose == purpose)
            })
            .cloned()
            .collect()
    }

    /// Check that `id` may be used for `purpose` at `now`.
    pub fn check(&self, id: &str, purpose: Purpose, now: u64) -> Result<&AlgorithmEntry, Unusable> {
        let entry = self.registry.get(id).ok_or(Unusable::Unknown)?;
        if entry.purpose != purpose {
            return Err(Unusable::WrongPurpose);
        }
        let status = entry.status_at(now);
        if status == Status::Forbidden || self.forbidden.contains(&entry.id) {
            return Err(Unusable::Forbidden);
        }
        if !self.allowed.contains(&entry.id) {
            return Err(Unusable::NotAllowed);
        }
        if self
            .windows
            .get(&entry.id)
            .is_some_and(|w| !w.contains(now))
        {
            return Err(Unusable::OutsideWindow);
        }
        if status == Status::Deprecated
            && !self
                .legacy
                .get(&entry.id)
                .is_some_and(|l| now < l.not_after)
        {
            return Err(Unusable::Deprecated);
        }
        Ok(entry)
    }

    /// IDs to advertise for `purpose`: allowed, usable now and available.
    pub fn offers(
        &self,
        purpose: Purpose,
        available: &dyn Fn(&AlgorithmId) -> bool,
        now: u64,
    ) -> Vec<AlgorithmId> {
        self.preference(purpose)
            .into_iter()
            .filter(|id| self.check(id.as_str(), purpose, now).is_ok() && available(id))
            .collect()
    }

    /// Responder side: pick the first locally preferred algorithm the peer
    /// offered. Refuses rather than fall below policy. Unknown peer IDs are
    /// ignored; malformed, duplicate or excessive offers are refused.
    pub fn select(
        &self,
        purpose: Purpose,
        peer_offers: &[String],
        available: &dyn Fn(&AlgorithmId) -> bool,
        now: u64,
    ) -> Result<AlgorithmId, NegotiationError> {
        check_offers(peer_offers)?;
        self.offers(purpose, available, now)
            .into_iter()
            .find(|id| peer_offers.iter().any(|offer| offer == id.as_str()))
            .ok_or(NegotiationError::NoCommonAlgorithm)
    }

    /// Initiator side: accept the responder's choice only if this side
    /// offered it and it is still usable under local policy.
    pub fn accept_selection(
        &self,
        purpose: Purpose,
        my_offers: &[AlgorithmId],
        selected: &str,
        now: u64,
    ) -> Result<AlgorithmId, NegotiationError> {
        let id = my_offers
            .iter()
            .find(|id| id.as_str() == selected)
            .ok_or_else(|| NegotiationError::NotOffered(selected.to_owned()))?;
        self.check(id.as_str(), purpose, now)
            .map_err(|_| NegotiationError::BelowPolicy(selected.to_owned()))?;
        Ok(id.clone())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum NegotiationError {
    #[error("no algorithm acceptable to both sides; refusing rather than falling below policy")]
    NoCommonAlgorithm,
    #[error("offer list is malformed: {0}")]
    MalformedOffers(String),
    #[error("selected algorithm '{0}' was not offered")]
    NotOffered(String),
    #[error("selected algorithm '{0}' is below local policy")]
    BelowPolicy(String),
}

fn check_offers(offers: &[String]) -> Result<(), NegotiationError> {
    if offers.is_empty() || offers.len() > MAX_OFFERS {
        return Err(NegotiationError::MalformedOffers(format!(
            "{} offers",
            offers.len()
        )));
    }
    let mut seen = BTreeSet::new();
    for offer in offers {
        if !valid_algorithm_id(offer) || !seen.insert(offer.as_str()) {
            return Err(NegotiationError::MalformedOffers(offer.clone()));
        }
    }
    Ok(())
}

/// Bytes both parties bind into their handshake transcript (or signed
/// handshake message) after negotiation:
/// `"ozma-crypto-negotiation-v1" || 0x00 || lp(purpose) || u32be(n) || lp(offer)* ||
/// lp(selected)`, where `lp(x) = u32be(len(x)) || x` and the offers are the
/// initiator's list exactly as sent. A stripped or reordered offer changes the
/// transcript, so a downgrade is detected when the transcript is authenticated.
pub fn negotiation_transcript(
    purpose: Purpose,
    initiator_offers: &[&str],
    selected: &str,
) -> Vec<u8> {
    let mut out = NEGOTIATION_DOMAIN.to_vec();
    out.push(0);
    push_len_prefixed(&mut out, purpose.as_str().as_bytes());
    out.extend_from_slice(&(initiator_offers.len() as u32).to_be_bytes());
    for offer in initiator_offers {
        push_len_prefixed(&mut out, offer.as_bytes());
    }
    push_len_prefixed(&mut out, selected.as_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(json: serde_json::Value) -> Result<CryptoPolicy, PolicyError> {
        CryptoPolicy::from_json(&json.to_string(), Arc::new(default_registry().clone()))
    }

    #[test]
    fn a4_default_policy_is_valid() {
        let p =
            policy(serde_json::json!({"allowed": ["ml-dsa-65"], "rule": {"kind": "any"}})).unwrap();
        assert_eq!(p.rule(), &Rule::Any);
        policy(serde_json::json!({"allowed": ["ml-dsa-65"], "rule": {"kind": "threshold", "count": 2}})).unwrap();
        policy(serde_json::json!({"allowed": ["ml-dsa-65", "ed25519"], "rule": {"kind": "all-of", "algorithms": ["ml-dsa-65", "ed25519"]}})).unwrap();
        assert_eq!(
            CryptoPolicy::sdk_default().policy_id(),
            Some("ozma-sdk-default")
        );
    }

    #[test]
    fn invalid_policies_are_typed_errors() {
        use serde_json::json;
        assert!(matches!(
            policy(json!({"allowed": ["rsa"]})),
            Err(PolicyError::UnknownAlgorithm(_))
        ));
        assert!(matches!(
            policy(json!({"allowed": ["ml-dsa-65-v1"]})),
            Err(PolicyError::NonCanonical { .. })
        ));
        assert!(matches!(
            policy(json!({"allowed": ["ed25519", "ed25519"]})),
            Err(PolicyError::Duplicate(_))
        ));
        assert!(matches!(
            policy(json!({"allowed": ["ed25519"], "forbidden": ["ed25519"]})),
            Err(PolicyError::AllowedAndForbidden(_))
        ));
        assert!(matches!(
            policy(json!({"allowed": ["ml-dsa-65"], "rule": {"kind": "hybrid-required"}})),
            Err(PolicyError::BadRule(_))
        ));
        assert!(matches!(
            policy(
                json!({"allowed": ["ml-dsa-65"], "rule": {"kind": "all-of", "algorithms": ["ed25519"]}})
            ),
            Err(PolicyError::BadRule(_))
        ));
        assert!(matches!(
            policy(json!({"allowed": ["ml-dsa-65"], "rule": {"kind": "threshold", "count": 0}})),
            Err(PolicyError::BadRule(_))
        ));
        assert!(matches!(
            policy(
                json!({"allowed": ["ml-dsa-65"], "legacy": [{"algorithm": "ml-dsa-65", "not_after": 1, "reason": "x"}]})
            ),
            Err(PolicyError::BadLegacy(_))
        ));
        assert!(matches!(
            policy(json!({"allowed": ["ml-dsa-65"], "rule": {"kind": "sometimes"}})),
            Err(PolicyError::Json(_))
        ));
        assert!(matches!(
            policy(json!({"allowed": ["ml-dsa-65"], "unexpected": 1})),
            Err(PolicyError::Json(_))
        ));
        assert!(matches!(
            policy(json!({"allowed": ["ml-dsa-65"], "domain": "nowhere"})),
            Err(PolicyError::UnknownDomain(_))
        ));
    }

    #[test]
    fn deprecation_needs_bounded_opt_in() {
        use serde_json::json;
        let after_2030 = 1_900_000_000;
        let strict = policy(json!({"allowed": ["ed25519"]})).unwrap();
        assert_eq!(
            strict
                .check("ed25519", Purpose::Signature, 1_700_000_000)
                .map(|e| e.code),
            Ok(1)
        );
        assert_eq!(
            strict
                .check("ed25519", Purpose::Signature, after_2030)
                .unwrap_err(),
            Unusable::Deprecated
        );
        let legacy = policy(json!({"allowed": ["ed25519"], "legacy": [{"algorithm": "ed25519", "not_after": 1_950_000_000u64, "reason": "fleet overlap"}]})).unwrap();
        assert!(legacy
            .check("ed25519", Purpose::Signature, after_2030)
            .is_ok());
        assert_eq!(
            legacy
                .check("ed25519", Purpose::Signature, 1_950_000_000)
                .unwrap_err(),
            Unusable::Deprecated
        );
        assert_eq!(
            legacy
                .check("ed25519", Purpose::Signature, 2_082_758_400)
                .unwrap_err(),
            Unusable::Forbidden
        );
    }

    #[test]
    fn negotiation_prefers_local_order_and_refuses_downgrade() {
        let p = CryptoPolicy::sdk_default();
        let all = |_: &AlgorithmId| true;
        let offers = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            p.select(
                Purpose::Kem,
                &offers(&["ml-kem-768", "x25519+ml-kem-768", "future-kem"]),
                &all,
                0
            )
            .unwrap(),
            AlgorithmId::X25519_ML_KEM_768
        );
        assert_eq!(
            p.select(Purpose::Kem, &offers(&["x25519"]), &all, 0),
            Err(NegotiationError::NoCommonAlgorithm)
        );
        assert!(matches!(
            p.select(Purpose::Kem, &offers(&["X25519"]), &all, 0),
            Err(NegotiationError::MalformedOffers(_))
        ));
        let mine = p.offers(Purpose::Kem, &all, 0);
        assert!(matches!(
            p.accept_selection(Purpose::Kem, &mine, "x25519", 0),
            Err(NegotiationError::NotOffered(_))
        ));
        let t1 = negotiation_transcript(
            Purpose::Kem,
            &["x25519+ml-kem-768", "ml-kem-768"],
            "x25519+ml-kem-768",
        );
        let t2 = negotiation_transcript(Purpose::Kem, &["ml-kem-768"], "x25519+ml-kem-768");
        assert_ne!(t1, t2);
    }
}
