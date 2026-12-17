// SPDX-License-Identifier: MIT
//! Cross-language policy vectors from `conformance/golden/crypto-policy-v1.json`.
//! The Python suite `conformance/suites/core/test_crypto_suite.py` checks the
//! same expectations with an independent evaluator.
//!
//! Signature-set cases run on a mock signature scheme registered as a custom
//! provider, which also exercises provider pluggability. They work without
//! any crypto backend feature.

use std::collections::BTreeMap;
use std::sync::Arc;

use ozma_crypto_suite::{
    algorithm_id_message, canonical_json_rfc8785, composite_component_message, default_registry,
    hex, negotiation_transcript, suite_byte_message, AlgorithmId, CanonicalJsonError, CryptoError,
    CryptoPolicy, DomainTrust, EntryOutcome, Framing, IgnoredReason, NegotiationError, PolicyError,
    Providers, Purpose, Registry, SetRejection, SignatureEntry, TrustStore, TrustedKey, Verifier,
};
use serde_json::Value;
use sha2::{Digest, Sha256};

fn vectors() -> Value {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../conformance/golden/crypto-policy-v1.json"
    );
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn registry() -> Arc<Registry> {
    Arc::new(default_registry().clone())
}

fn expand(seed: &[u8], len: usize) -> Vec<u8> {
    seed.iter().copied().cycle().take(len).collect()
}

fn mock_public_key(algorithm: &str, key_id: &str) -> Vec<u8> {
    let len = default_registry()
        .get(algorithm)
        .unwrap()
        .sizes
        .public_key
        .unwrap();
    let mut h = Sha256::new();
    h.update(b"ozma-mock-key\0");
    h.update(algorithm.as_bytes());
    h.update([0]);
    h.update(key_id.as_bytes());
    expand(&h.finalize(), len)
}

fn mock_signature(algorithm: &str, public_key: &[u8], message: &[u8]) -> Vec<u8> {
    let len = default_registry()
        .get(algorithm)
        .unwrap()
        .sizes
        .signature
        .unwrap();
    let mut h = Sha256::new();
    h.update(public_key);
    h.update(message);
    expand(&h.finalize(), len)
}

struct MockVerifier(AlgorithmId);

impl Verifier for MockVerifier {
    fn algorithm(&self) -> &AlgorithmId {
        &self.0
    }
    fn provider(&self) -> &str {
        "mock"
    }
    fn verify(
        &self,
        public_key: &[u8],
        message: &[u8],
        signature: &[u8],
    ) -> Result<(), CryptoError> {
        if mock_signature(self.0.as_str(), public_key, message) == signature {
            Ok(())
        } else {
            Err(CryptoError::VerificationFailed(self.0.clone()))
        }
    }
}

fn mock_providers() -> Providers {
    let mut providers = Providers::empty(registry());
    let ids: Vec<AlgorithmId> = default_registry()
        .entries()
        .filter(|e| e.purpose == Purpose::Signature)
        .map(|e| e.id.clone())
        .collect();
    for id in ids {
        providers
            .register_verifier(Arc::new(MockVerifier(id)))
            .unwrap();
    }
    providers
}

/// The framed message for `domain_string`, wherever it is registered.
fn framed(domain_string: &str, algorithm: &str, key_id: &str, payload: &[u8]) -> Vec<u8> {
    let registry = default_registry();
    let framing = registry
        .signing_domains()
        .flat_map(|d| d.formats.iter())
        .find(|f| f.domains.iter().any(|d| d == domain_string))
        .map(|f| f.framing)
        .unwrap();
    let entry = registry.get(algorithm).unwrap();
    match framing {
        Framing::SuiteByteV2 => suite_byte_message(
            domain_string.as_bytes(),
            entry.suite_byte().unwrap(),
            key_id,
            payload,
        ),
        _ => algorithm_id_message(domain_string.as_bytes(), &entry.id, key_id, payload),
    }
}

fn reason(r: IgnoredReason) -> &'static str {
    match r {
        IgnoredReason::UnknownAlgorithm => "unknown-algorithm",
        IgnoredReason::NotAllowed => "not-allowed",
        IgnoredReason::Deprecated => "deprecated",
        IgnoredReason::OutsideWindow => "outside-window",
        IgnoredReason::FormatAlgorithm => "format-algorithm",
        IgnoredReason::Unavailable => "unavailable",
        IgnoredReason::UnknownKey => "unknown-key",
        IgnoredReason::KeyNotValid => "key-not-valid",
        IgnoredReason::InvalidSignature => "invalid-signature",
    }
}

fn rejection(r: &SetRejection) -> &'static str {
    match r {
        SetRejection::Empty => "empty",
        SetRejection::TooMany(_) => "too-many",
        SetRejection::Malformed { .. } => "malformed",
        SetRejection::Duplicate { .. } => "duplicate",
        SetRejection::Forbidden(_) => "forbidden",
        SetRejection::WrongDomain(_) => "wrong-domain",
        SetRejection::WrongProfile { .. } => "wrong-profile",
        SetRejection::UnsupportedFraming(_) => "unsupported-framing",
        SetRejection::RuleNotMet { .. } => "rule-not-met",
    }
}

fn ignored_map(outcomes: &[(String, String, EntryOutcome)]) -> BTreeMap<String, String> {
    outcomes
        .iter()
        .enumerate()
        .filter_map(|(i, (_, _, o))| match o {
            EntryOutcome::Ignored(r) => Some((i.to_string(), reason(*r).to_owned())),
            EntryOutcome::Counted => None,
        })
        .collect()
}

#[test]
fn signature_set_cases() {
    let providers = mock_providers();
    let vectors = vectors();
    let cases = vectors["set_cases"].as_array().unwrap();
    assert!(cases.len() >= 30);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let domain = case["domain"].as_str().unwrap();
        let domain_string = case["domain_string"].as_str().unwrap();
        let now = case["now"].as_u64().unwrap();
        let payload = case["payload"].as_str().unwrap().as_bytes();
        let policy = CryptoPolicy::from_json(&case["policy"].to_string(), registry()).unwrap();
        let mut trust = TrustStore::new();
        for t in case["trust"].as_array().unwrap() {
            if t.get("domain").and_then(Value::as_str).unwrap_or(domain) != domain {
                continue;
            }
            let algorithm = t["algorithm"].as_str().unwrap();
            let key_id = t["key_id"].as_str().unwrap();
            let key = TrustedKey::new(
                AlgorithmId::new(algorithm).unwrap(),
                key_id,
                mock_public_key(algorithm, key_id),
            )
            .valid_between(t["not_before"].as_u64(), t["not_after"].as_u64());
            trust.insert(default_registry(), key).unwrap();
        }
        let entries: Vec<SignatureEntry> = case["signatures"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                let algorithm = s["algorithm"].as_str().unwrap();
                let key_id = s["key_id"].as_str().unwrap();
                let signature = match s["form"].as_str().unwrap() {
                    "raw" => vec![0; s["length"].as_u64().unwrap() as usize],
                    form => {
                        let signed = s
                            .get("signed_domain_string")
                            .and_then(Value::as_str)
                            .unwrap_or(domain_string);
                        let pk = mock_public_key(algorithm, key_id);
                        let mut sig = mock_signature(
                            algorithm,
                            &pk,
                            &framed(signed, algorithm, key_id, payload),
                        );
                        match form {
                            "valid" => {}
                            "invalid" => sig[0] ^= 1,
                            "wrong-length" => {
                                sig.pop();
                            }
                            other => panic!("unknown form {other}"),
                        }
                        sig
                    }
                };
                SignatureEntry {
                    algorithm: algorithm.to_owned(),
                    key_id: key_id.to_owned(),
                    signature,
                }
            })
            .collect();
        let domain_trust = DomainTrust::new(domain, policy, trust).unwrap();
        let result = domain_trust.verify(&providers, domain_string, payload, &entries, now);
        let expect = &case["expect"];
        let expected_ignored: BTreeMap<String, String> = expect
            .get("ignored")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
                    .collect()
            })
            .unwrap_or_default();
        if expect["accepted"].as_bool().unwrap() {
            let verdict = result.unwrap_or_else(|e| panic!("{name}: {e:?}"));
            let counted: Vec<Value> = verdict
                .counted
                .iter()
                .map(|(a, k)| serde_json::json!([a.as_str(), k]))
                .collect();
            assert_eq!(Value::Array(counted), expect["counted"], "{name}");
            assert_eq!(ignored_map(&verdict.outcomes), expected_ignored, "{name}");
        } else {
            let error = result.expect_err(name);
            assert_eq!(
                rejection(&error),
                expect["rejection"].as_str().unwrap(),
                "{name}: {error:?}"
            );
            if let SetRejection::RuleNotMet { verdict, .. } = &error {
                if expect.get("ignored").is_some() {
                    assert_eq!(ignored_map(&verdict.outcomes), expected_ignored, "{name}");
                }
            }
        }
    }
}

#[test]
fn negotiation_cases() {
    for case in vectors()["negotiation_cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let policy = CryptoPolicy::from_json(&case["policy"].to_string(), registry()).unwrap();
        let purpose: Purpose = serde_json::from_value(case["purpose"].clone()).unwrap();
        let offers: Vec<String> = serde_json::from_value(case["peer_offers"].clone()).unwrap();
        let unavailable: Vec<String> = serde_json::from_value(case["unavailable"].clone()).unwrap();
        let available = |id: &AlgorithmId| !unavailable.iter().any(|u| u == id.as_str());
        let result = policy.select(purpose, &offers, &available, case["now"].as_u64().unwrap());
        let expect = &case["expect"];
        match expect.get("selected").and_then(Value::as_str) {
            Some(selected) => {
                assert_eq!(
                    result.as_ref().map(AlgorithmId::as_str),
                    Ok(selected),
                    "{name}"
                );
                let refs: Vec<&str> = offers.iter().map(String::as_str).collect();
                assert_eq!(
                    hex::encode(&negotiation_transcript(purpose, &refs, selected)),
                    expect["transcript"].as_str().unwrap(),
                    "{name}"
                );
            }
            None => {
                let kind = match result {
                    Err(NegotiationError::NoCommonAlgorithm) => "no-common-algorithm",
                    Err(NegotiationError::MalformedOffers(_)) => "malformed-offers",
                    other => panic!("{name}: {other:?}"),
                };
                assert_eq!(kind, expect["error"].as_str().unwrap(), "{name}");
            }
        }
    }
}

#[test]
fn framing_and_jcs_cases() {
    let vectors = vectors();
    for case in vectors["framing_cases"].as_array().unwrap() {
        let domain = case["domain"].as_str().unwrap().as_bytes();
        let algorithm = AlgorithmId::new(case["algorithm"].as_str().unwrap()).unwrap();
        let key_id = case["key_id"].as_str().unwrap();
        let payload = case["payload"].as_str().unwrap().as_bytes();
        let message = match case["framing"].as_str().unwrap() {
            "suite-byte-v2" => suite_byte_message(
                domain,
                default_registry()
                    .get(algorithm.as_str())
                    .unwrap()
                    .suite_byte()
                    .unwrap(),
                key_id,
                payload,
            ),
            "algorithm-id-v1" => algorithm_id_message(domain, &algorithm, key_id, payload),
            "composite-v1" => composite_component_message(&algorithm, payload),
            other => panic!("{other}"),
        };
        assert_eq!(
            hex::encode(&message),
            case["message"].as_str().unwrap(),
            "{}",
            case["name"]
        );
    }
    for case in vectors["jcs_cases"].as_array().unwrap() {
        let result = canonical_json_rfc8785(&case["input"]);
        match case.get("canonical").and_then(Value::as_str) {
            Some(expected) => assert_eq!(String::from_utf8(result.unwrap()).unwrap(), expected),
            None => {
                let kind = match result {
                    Err(CanonicalJsonError::NonInteger) => "non-integer",
                    Err(CanonicalJsonError::IntegerOutOfRange(_)) => "integer-out-of-range",
                    other => panic!("{other:?}"),
                };
                assert_eq!(kind, case["error"].as_str().unwrap());
            }
        }
    }
}

#[test]
fn policy_documents() {
    for case in vectors()["policy_documents"].as_array().unwrap() {
        let result = CryptoPolicy::from_json(&case["policy"].to_string(), registry());
        let name = case["name"].as_str().unwrap();
        if case["valid"].as_bool().unwrap() {
            result.unwrap_or_else(|e| panic!("{name}: {e}"));
        } else {
            let kind = match result {
                Err(PolicyError::UnknownAlgorithm(_)) => "unknown-algorithm",
                Err(PolicyError::NonCanonical { .. }) => "non-canonical",
                Err(PolicyError::AllowedAndForbidden(_)) => "allowed-and-forbidden",
                Err(PolicyError::BadRule(_)) => "bad-rule",
                Err(PolicyError::BadLegacy(_)) => "bad-legacy",
                Err(PolicyError::Json(_)) => "json",
                other => panic!("{name}: {other:?}"),
            };
            assert_eq!(kind, case["error"].as_str().unwrap(), "{name}");
        }
    }
}

#[test]
fn embedded_data_matches_spec_documents() {
    let spec = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../spec/crypto/");
    assert_eq!(
        std::fs::read_to_string(format!("{spec}algorithms-v1.json")).unwrap(),
        ozma_crypto_suite::registry::embedded_registry_json()
    );
    assert_eq!(
        std::fs::read_to_string(format!("{spec}policy-default-v1.json")).unwrap(),
        CryptoPolicy::embedded_default_json()
    );
}

#[test]
fn trust_store_is_keyed_by_algorithm_and_key_id() {
    let registry = default_registry();
    let mut store = TrustStore::new();
    store
        .insert(
            registry,
            TrustedKey::new(AlgorithmId::ED25519, "k", vec![1; 32]),
        )
        .unwrap();
    // The same key ID for a different algorithm is a different key.
    store
        .insert(
            registry,
            TrustedKey::new(AlgorithmId::ML_DSA_65, "k", vec![1; 1952]),
        )
        .unwrap();
    assert!(store
        .insert(
            registry,
            TrustedKey::new(AlgorithmId::ED25519, "k", vec![2; 32])
        )
        .is_err());
    assert_eq!(
        store.get(&AlgorithmId::ED25519, "k").unwrap().public_key,
        vec![1; 32]
    );
    assert!(store
        .insert(
            registry,
            TrustedKey::new(AlgorithmId::ED25519, "bad id", vec![1; 32])
        )
        .is_err());
    assert!(store
        .insert(
            registry,
            TrustedKey::new(AlgorithmId::AES_256_GCM, "k2", vec![1; 32])
        )
        .is_err());
}
