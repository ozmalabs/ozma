// SPDX-License-Identifier: MIT
//! Verify the signed controller-capability manifest vector under its own
//! `algorithm-id-v1` signing domain.
#![cfg(any(feature = "aws-lc-rs", feature = "rustcrypto"))]

use ozma_crypto_suite::{
    algorithm_id_message, canonical_json_rfc8785, default_providers, default_registry, AlgorithmId,
    CryptoPolicy, DomainTrust, SignatureEntry, TrustStore, TrustedKey,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::sync::Arc;

#[derive(Deserialize)]
struct Vector {
    vector: String,
    contract: String,
    signing_domain: String,
    framing: String,
    algorithm: String,
    registry_id: String,
    key_id: String,
    public_key_hex: String,
    manifest: serde_json::Value,
    canonical_manifest_utf8: String,
    canonical_manifest_hex: String,
    signed_message_hex: String,
    signed_message_sha256: String,
    signature_hex: String,
    source_controller_contract_commit: String,
    source_controller_golden_sha256: String,
}

fn unhex(value: &str) -> Vec<u8> {
    let (pairs, remainder) = value.as_bytes().as_chunks::<2>();
    assert!(remainder.is_empty());
    pairs
        .iter()
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

#[test]
fn controller_capability_a6_signed_vector_verifies_in_its_domain() {
    let vector: Vector = serde_json::from_str(include_str!(
        "../../../../conformance/golden/controller-capability-ml-dsa-65-a6-v1.json"
    ))
    .unwrap();

    assert_eq!(vector.vector, "controller-capability-ml-dsa-65-a6-v1");
    assert_eq!(vector.contract, "org.ozma.controller-capability/1");
    assert_eq!(vector.source_controller_contract_commit, "89695df");
    assert_eq!(
        vector.source_controller_golden_sha256,
        "3a797c028a5155bba6f6e8612d883811be8d23677571954e93db8c7cf93a92d3"
    );
    assert_eq!(vector.signing_domain, "ozma-controller-capability-v1");
    assert_eq!(vector.framing, "algorithm-id-v1");
    assert_eq!(vector.algorithm, "ml-dsa-65");
    assert_eq!(vector.registry_id, "ml-dsa-65");

    let registry = default_registry();
    let algorithm = registry.resolve(&vector.algorithm).unwrap();
    assert_eq!(algorithm.id, AlgorithmId::ML_DSA_65);
    let canonical_manifest = canonical_json_rfc8785(&vector.manifest).unwrap();
    assert_eq!(
        canonical_manifest,
        vector.canonical_manifest_utf8.as_bytes()
    );
    assert_eq!(canonical_manifest, unhex(&vector.canonical_manifest_hex));

    let signing_message = algorithm_id_message(
        vector.signing_domain.as_bytes(),
        &algorithm.id,
        &vector.key_id,
        &canonical_manifest,
    );
    assert_eq!(signing_message, unhex(&vector.signed_message_hex));
    assert_eq!(
        format!("{:x}", Sha256::digest(&signing_message)),
        vector.signed_message_sha256
    );

    let signature = SignatureEntry {
        algorithm: vector.algorithm.clone(),
        key_id: vector.key_id.clone(),
        signature: unhex(&vector.signature_hex),
    };
    let mut trust = TrustStore::new();
    trust
        .insert(
            registry,
            TrustedKey::new(
                AlgorithmId::ML_DSA_65,
                &vector.key_id,
                unhex(&vector.public_key_hex),
            ),
        )
        .unwrap();
    let policy = CryptoPolicy::from_json(
        r#"{
            "schema":"org.ozma.crypto-policy/1",
            "policy_id":"controller-capability-a6-vector",
            "revision":1,
            "domain":"controller-capability",
            "allowed":["ml-dsa-65"],
            "rule":{"kind":"any"}
        }"#,
        Arc::new(registry.clone()),
    )
    .unwrap();
    DomainTrust::new("controller-capability", policy, trust)
        .unwrap()
        .verify(
            default_providers(),
            &vector.signing_domain,
            &canonical_manifest,
            &[signature],
            1,
        )
        .unwrap();
}
