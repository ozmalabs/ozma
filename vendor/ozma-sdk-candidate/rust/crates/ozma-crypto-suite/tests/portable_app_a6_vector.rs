// SPDX-License-Identifier: MIT
//! Verify the OzmaOS-owned `ozmaos-profile` framing with the SDK crypto
//! provider. `SigningDomain::verify` intentionally does not implement this
//! profile codec; this test reconstructs the exact framed message separately.
#![cfg(any(feature = "aws-lc-rs", feature = "rustcrypto"))]

use ozma_crypto_suite::{
    default_providers, default_registry, AlgorithmId, CryptoPolicy, DomainTrust, EntryOutcome,
    Framing, IgnoredReason, Purpose, SetRejection, SignatureEntry, TrustStore, TrustedKey,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};

#[derive(Deserialize)]
struct VectorEnvelope {
    envelope_version: u32,
    app_id: String,
    executable_sha256_hex: String,
    signer_fingerprint_hex: String,
    manifest_bytes_hex: String,
    signer_key_id: String,
    signature_hex: String,
}

#[derive(Deserialize)]
struct Vector {
    algorithm: String,
    registry_id: String,
    suite_byte: u8,
    signing_domain: String,
    profile: String,
    public_key_hex: String,
    envelope: VectorEnvelope,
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

fn append_lp(message: &mut Vec<u8>, value: &[u8]) {
    message.extend_from_slice(&(value.len() as u64).to_le_bytes());
    message.extend_from_slice(value);
}

#[test]
fn ozmaos_portable_app_a6_vector_verifies_with_sdk_provider() {
    let vector: Vector = serde_json::from_str(include_str!(
        "../../../../conformance/golden/portable-app-publisher-ml-dsa-65-v3.json"
    ))
    .unwrap();

    let registry = default_registry();
    let algorithm = registry.resolve(&vector.algorithm).unwrap();
    assert_eq!(vector.algorithm, "ml-dsa-65-v1");
    assert_eq!(vector.registry_id, "ml-dsa-65");
    assert_eq!(algorithm.id, AlgorithmId::ML_DSA_65);
    assert_eq!(algorithm.code, u16::from(vector.suite_byte));
    assert_eq!(algorithm.purpose, Purpose::Signature);
    assert_eq!(algorithm.sizes.public_key, Some(1952));
    assert_eq!(algorithm.sizes.signature, Some(3309));
    assert_eq!(
        registry.by_code(u16::from(vector.suite_byte)),
        Some(algorithm)
    );

    let domain = registry.signing_domain("portable-app-publisher").unwrap();
    let format = domain
        .formats
        .iter()
        .find(|format| format.version == 3)
        .unwrap();
    assert_eq!(format.framing, Framing::OzmaosProfile);
    assert_eq!(format.profile.as_deref(), Some(vector.profile.as_str()));
    assert_eq!(format.algorithms, [AlgorithmId::ML_DSA_65]);
    assert_eq!(format.domains.len(), 1);
    let domain_bytes = format.domains[0].as_bytes();
    let vector_domain = vector.signing_domain.replace("\\0", "\0");
    assert_eq!(format.domains[0], vector_domain);
    assert_eq!(vector.profile, "portable-app-manifest-v3");

    let executable_sha256 = unhex(&vector.envelope.executable_sha256_hex);
    let signer_fingerprint = unhex(&vector.envelope.signer_fingerprint_hex);
    let manifest_bytes = unhex(&vector.envelope.manifest_bytes_hex);
    assert_eq!(executable_sha256.len(), 32);
    assert_eq!(signer_fingerprint.len(), 32);

    // `ozmaos-profile` binds domain, suite, algorithm, key ID, profile, version,
    // app identity, executable digest, signer fingerprint and canonical manifest.
    let mut message = Vec::new();
    message.extend_from_slice(domain_bytes);
    message.push(vector.suite_byte);
    append_lp(&mut message, vector.algorithm.as_bytes());
    append_lp(&mut message, vector.envelope.signer_key_id.as_bytes());
    append_lp(&mut message, vector.profile.as_bytes());
    message.extend_from_slice(&vector.envelope.envelope_version.to_le_bytes());
    append_lp(&mut message, vector.envelope.app_id.as_bytes());
    message.extend_from_slice(&executable_sha256);
    message.extend_from_slice(&signer_fingerprint);
    append_lp(&mut message, &manifest_bytes);

    assert_eq!(
        Sha256::digest(&message).as_slice(),
        unhex(&vector.expected_signed_message_sha256).as_slice()
    );
    let public_key = unhex(&vector.public_key_hex);
    let signature = unhex(&vector.envelope.signature_hex);
    let policy = CryptoPolicy::from_json(
        r#"{
            "schema":"org.ozma.crypto-policy/1",
            "policy_id":"portable-app-a6-vector",
            "revision":1,
            "allowed":["ml-dsa-65","ml-dsa-44"],
            "windows":[{"algorithm":"ml-dsa-65","not_before":1899999999,"not_after":1900000002}],
            "rule":{"kind":"any"}
        }"#,
        std::sync::Arc::new(registry.clone()),
    )
    .unwrap();
    let mut trust = TrustStore::new();
    trust
        .insert(
            registry,
            TrustedKey::new(
                AlgorithmId::ML_DSA_65,
                &vector.envelope.signer_key_id,
                public_key.clone(),
            )
            .valid_between(Some(1_899_999_999), Some(1_900_000_001)),
        )
        .unwrap();
    let domain_trust =
        DomainTrust::new("portable-app-publisher", policy.clone(), trust.clone()).unwrap();
    let entry = SignatureEntry {
        algorithm: vector.registry_id.clone(),
        key_id: vector.envelope.signer_key_id.clone(),
        signature: signature.clone(),
    };
    let message_builder = |algorithm: &ozma_crypto_suite::AlgorithmEntry, key_id: &str| {
        assert_eq!(algorithm.id, AlgorithmId::ML_DSA_65);
        assert_eq!(key_id, vector.envelope.signer_key_id);
        let mut signed = Vec::new();
        signed.extend_from_slice(domain_bytes);
        signed.push(vector.suite_byte);
        append_lp(&mut signed, vector.algorithm.as_bytes());
        append_lp(&mut signed, key_id.as_bytes());
        append_lp(&mut signed, vector.profile.as_bytes());
        signed.extend_from_slice(&vector.envelope.envelope_version.to_le_bytes());
        append_lp(&mut signed, vector.envelope.app_id.as_bytes());
        signed.extend_from_slice(&executable_sha256);
        signed.extend_from_slice(&signer_fingerprint);
        append_lp(&mut signed, &manifest_bytes);
        signed
    };
    domain_trust
        .verify_profile(
            default_providers(),
            3,
            &vector.profile,
            std::slice::from_ref(&entry),
            1_900_000_000,
            message_builder,
        )
        .unwrap();

    // The shared OzmaOS profile verifies in the publisher domain, but its
    // actual ML-DSA signature is bound to that domain's canonical prefix.
    for foreign_domain in [
        b"OZMAOS-CORE-GENERATION\0v2\0".as_slice(),
        b"OZMAOS-TRIAL-OUTCOME\0v2\0".as_slice(),
    ] {
        let mut foreign_message = foreign_domain.to_vec();
        foreign_message.extend_from_slice(&message[domain_bytes.len()..]);
        assert!(default_providers()
            .verify(
                &AlgorithmId::ML_DSA_65,
                &public_key,
                &foreign_message,
                &signature,
            )
            .is_err());
    }

    assert!(matches!(
        domain_trust.verify_profile(
            default_providers(),
            3,
            "wrong-profile",
            std::slice::from_ref(&entry),
            1_900_000_000,
            message_builder,
        ),
        Err(SetRejection::WrongProfile { .. })
    ));
    let controller_domain = DomainTrust::new("controller-capability", policy, trust).unwrap();
    assert!(matches!(
        controller_domain.verify_profile(
            default_providers(),
            3,
            &vector.profile,
            std::slice::from_ref(&entry),
            1_900_000_000,
            message_builder,
        ),
        Err(SetRejection::WrongProfile { .. })
    ));

    let mut tampered = entry.clone();
    tampered.signature[0] ^= 1;
    assert!(matches!(
        domain_trust.verify_profile(
            default_providers(),
            3,
            &vector.profile,
            std::slice::from_ref(&tampered),
            1_900_000_000,
            message_builder,
        ),
        Err(SetRejection::RuleNotMet { verdict, .. })
            if verdict.outcomes[0].2 == EntryOutcome::Ignored(IgnoredReason::InvalidSignature)
    ));

    let wrong_algorithm = SignatureEntry {
        algorithm: "ml-dsa-44".into(),
        key_id: vector.envelope.signer_key_id.clone(),
        signature: vec![0; 2420],
    };
    assert!(matches!(
        domain_trust.verify_profile(
            default_providers(),
            3,
            &vector.profile,
            &[wrong_algorithm],
            1_900_000_000,
            message_builder,
        ),
        Err(SetRejection::RuleNotMet { verdict, .. })
            if verdict.outcomes[0].2 == EntryOutcome::Ignored(IgnoredReason::FormatAlgorithm)
    ));

    assert!(matches!(
        domain_trust.verify_profile(
            default_providers(),
            3,
            &vector.profile,
            std::slice::from_ref(&entry),
            1_900_000_001,
            message_builder,
        ),
        Err(SetRejection::RuleNotMet { verdict, .. })
            if verdict.outcomes[0].2 == EntryOutcome::Ignored(IgnoredReason::KeyNotValid)
    ));
    assert!(matches!(
        domain_trust.verify_profile(
            default_providers(),
            3,
            &vector.profile,
            std::slice::from_ref(&entry),
            1_900_000_002,
            message_builder,
        ),
        Err(SetRejection::RuleNotMet { verdict, .. })
            if verdict.outcomes[0].2 == EntryOutcome::Ignored(IgnoredReason::OutsideWindow)
    ));
}
