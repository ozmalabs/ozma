// SPDX-License-Identifier: MIT
//! Verify the OzmaOS core-generation v2 profile through the SDK crypto policy.
#![cfg(any(feature = "aws-lc-rs", feature = "rustcrypto"))]

use ozma_crypto_suite::{
    default_providers, default_registry, AlgorithmEntry, AlgorithmId, CryptoPolicy, DomainTrust,
    EntryOutcome, Framing, IgnoredReason, Purpose, SetRejection, SignatureEntry, TrustStore,
    TrustedKey,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};

#[derive(Deserialize)]
struct Intent {
    version: u32,
    signature_algorithm: String,
    signer_key_id: String,
    generation_id: String,
    artifact_sha256: String,
    signature_hex: String,
}

#[derive(Deserialize)]
struct Vector {
    format: u32,
    signing_domain: String,
    profile: String,
    algorithm: String,
    registry_id: String,
    suite_byte: u8,
    artifact_hex: String,
    artifact_sha256: String,
    public_key_hex: String,
    intent: Intent,
    expected_signed_message_sha256: String,
}

fn unhex(value: &str) -> Vec<u8> {
    let (pairs, remainder) = value.as_bytes().as_chunks::<2>();
    assert!(remainder.is_empty());
    pairs
        .iter()
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

fn append_field(message: &mut Vec<u8>, value: &[u8]) {
    message.extend_from_slice(&(value.len() as u32).to_be_bytes());
    message.extend_from_slice(value);
}

fn canonical_message(vector: &Vector, domain: &[u8], generation_id: &str) -> Vec<u8> {
    let intent = &vector.intent;
    let mut message = domain.to_vec();
    message.push(vector.suite_byte);
    append_field(&mut message, intent.signer_key_id.as_bytes());
    append_field(&mut message, vector.profile.as_bytes());
    message.extend_from_slice(&intent.version.to_be_bytes());
    append_field(&mut message, generation_id.as_bytes());
    message.extend_from_slice(&unhex(&vector.artifact_sha256));
    message
}

fn policy(registry: &ozma_crypto_suite::Registry) -> CryptoPolicy {
    CryptoPolicy::from_json(
        r#"{
            "schema":"org.ozma.crypto-policy/1",
            "policy_id":"core-generation-a6-vector",
            "revision":1,
            "allowed":["ml-dsa-65"],
            "windows":[{"algorithm":"ml-dsa-65","not_before":1899999999,"not_after":1900000001}],
            "rule":{"kind":"any"}
        }"#,
        std::sync::Arc::new(registry.clone()),
    )
    .unwrap()
}

#[test]
fn ozmaos_core_generation_a6_vector_verifies_with_separate_domain_trust() {
    let vector: Vector = serde_json::from_str(include_str!(
        "../../../../conformance/golden/core-generation-ml-dsa-65-v2.json"
    ))
    .unwrap();
    assert_eq!(vector.format, 1);
    assert_eq!(vector.signing_domain, "core-generation");
    assert_eq!(vector.profile, "core-generation-v2");
    assert_eq!(vector.algorithm, "ml-dsa-65-v1");
    assert_eq!(vector.registry_id, "ml-dsa-65");
    assert_eq!(vector.intent.version, 2);
    assert_eq!(vector.intent.signature_algorithm, vector.algorithm);

    let artifact = unhex(&vector.artifact_hex);
    let artifact_digest = Sha256::digest(&artifact);
    assert_eq!(
        artifact_digest.as_slice(),
        unhex(&vector.artifact_sha256).as_slice()
    );
    assert_eq!(vector.intent.artifact_sha256, vector.artifact_sha256);
    assert_eq!(
        vector.intent.signer_key_id,
        format!(
            "core-gen-{:x}",
            Sha256::digest(unhex(&vector.public_key_hex))
        )
    );

    let registry = default_registry();
    let algorithm = registry.resolve(&vector.algorithm).unwrap();
    assert_eq!(algorithm.id, AlgorithmId::ML_DSA_65);
    assert_eq!(algorithm.code, u16::from(vector.suite_byte));
    assert_eq!(algorithm.purpose, Purpose::Signature);
    assert_eq!(algorithm.sizes.public_key, Some(1952));
    assert_eq!(algorithm.sizes.signature, Some(3309));

    let domain = registry.signing_domain("core-generation").unwrap();
    let format = domain
        .formats
        .iter()
        .find(|format| format.version == vector.intent.version)
        .unwrap();
    assert_eq!(format.framing, Framing::OzmaosProfile);
    assert_eq!(format.profile.as_deref(), Some(vector.profile.as_str()));
    assert_eq!(format.algorithms, [AlgorithmId::ML_DSA_65]);
    assert_eq!(format.domains, ["OZMAOS-CORE-GENERATION\0v2\0"]);
    let domain_bytes = format.domains[0].as_bytes();

    let message = canonical_message(&vector, domain_bytes, &vector.intent.generation_id);
    assert_eq!(
        Sha256::digest(&message).as_slice(),
        unhex(&vector.expected_signed_message_sha256).as_slice()
    );
    let entry = SignatureEntry {
        algorithm: vector.registry_id.clone(),
        key_id: vector.intent.signer_key_id.clone(),
        signature: unhex(&vector.intent.signature_hex),
    };
    let public_key = unhex(&vector.public_key_hex);
    let mut trust = TrustStore::new();
    trust
        .insert(
            registry,
            TrustedKey::new(
                AlgorithmId::ML_DSA_65,
                &vector.intent.signer_key_id,
                public_key.clone(),
            )
            .valid_between(Some(1_899_999_999), Some(1_900_000_001)),
        )
        .unwrap();
    let generation_policy = policy(registry);
    let generation_trust =
        DomainTrust::new("core-generation", generation_policy.clone(), trust).unwrap();
    let builder = |algorithm: &AlgorithmEntry, key_id: &str| {
        assert_eq!(algorithm.id, AlgorithmId::ML_DSA_65);
        assert_eq!(key_id, vector.intent.signer_key_id);
        canonical_message(&vector, domain_bytes, &vector.intent.generation_id)
    };
    generation_trust
        .verify_profile(
            default_providers(),
            2,
            &vector.profile,
            std::slice::from_ref(&entry),
            1_900_000_000,
            builder,
        )
        .unwrap();

    // The same real OzmaOS signature must fail if only its profile domain is
    // changed to either of the other OzmaOS profiles that align with SDK A6.
    let providers = default_providers();
    for foreign_domain in [
        b"OZMAOS-TRIAL-OUTCOME\0v2\0".as_slice(),
        b"OZMAOS-PORTABLE-APP-MANIFEST\0v3\0".as_slice(),
    ] {
        let mut foreign_message = foreign_domain.to_vec();
        foreign_message.extend_from_slice(&message[domain_bytes.len()..]);
        assert!(providers
            .verify(
                &AlgorithmId::ML_DSA_65,
                &public_key,
                &foreign_message,
                &entry.signature,
            )
            .is_err());
    }

    let tampered_builder = |algorithm: &AlgorithmEntry, key_id: &str| {
        assert_eq!(algorithm.id, AlgorithmId::ML_DSA_65);
        assert_eq!(key_id, vector.intent.signer_key_id);
        canonical_message(&vector, domain_bytes, "core-generation-a6-vector-tampered")
    };
    assert!(matches!(
        generation_trust.verify_profile(
            default_providers(),
            2,
            &vector.profile,
            std::slice::from_ref(&entry),
            1_900_000_000,
            tampered_builder,
        ),
        Err(SetRejection::RuleNotMet { verdict, .. })
            if verdict.outcomes[0].2 == EntryOutcome::Ignored(IgnoredReason::InvalidSignature)
    ));
    assert!(matches!(
        generation_trust.verify_profile(
            default_providers(),
            2,
            "wrong-profile",
            std::slice::from_ref(&entry),
            1_900_000_000,
            builder,
        ),
        Err(SetRejection::WrongProfile { .. })
    ));

    let controller_trust = DomainTrust::new(
        "controller-capability",
        generation_policy,
        TrustStore::new(),
    )
    .unwrap();
    assert!(matches!(
        controller_trust.verify_profile(
            default_providers(),
            2,
            &vector.profile,
            std::slice::from_ref(&entry),
            1_900_000_000,
            builder,
        ),
        Err(SetRejection::WrongProfile { domain, .. }) if domain == "controller-capability"
    ));
}
