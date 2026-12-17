// SPDX-License-Identifier: MIT
//! Real ML-DSA domain-separation checks for A6 SDK profiles with no matching
//! OzmaOS signed-byte codec in the reviewed A6 scope.
#![cfg(any(feature = "aws-lc-rs", feature = "rustcrypto"))]

use ozma_crypto_suite::{
    algorithm_id_message, default_providers, default_registry, suite_byte_message, AlgorithmId,
    CryptoPolicy, DomainTrust, SetRejection, SignatureEntry, TrustStore, TrustedKey,
};

const KEY_ID: &str = "a6-sdk-only-domain-test-key";
const SEED: [u8; 32] = [0x6a; 32];

#[test]
fn sdk_only_a6_domains_sign_and_reject_foreign_framing() {
    let registry = default_registry();
    let providers = default_providers();
    let algorithm = AlgorithmId::ML_DSA_65;
    let signer = providers.signer_from_seed(&algorithm, &SEED).unwrap();
    let public_key = signer.public_key().to_vec();
    let policy = CryptoPolicy::from_json(
        r#"{
            "schema":"org.ozma.crypto-policy/1",
            "policy_id":"a6-sdk-only-domain-test",
            "revision":1,
            "allowed":["ml-dsa-65"],
            "rule":{"kind":"any"}
        }"#,
        std::sync::Arc::new(registry.clone()),
    )
    .unwrap();
    let mut trust = TrustStore::new();
    trust
        .insert(
            registry,
            TrustedKey::new(algorithm.clone(), KEY_ID, public_key),
        )
        .unwrap();

    let payload = br#"{"schema":"org.ozma.a6-domain-test/1","revision":7}"#;
    let cases = [
        ("component-distribution", "ozma-component-release-v2", true),
        ("component-distribution", "ozma-component-catalog-v2", true),
        ("device-update-contract", "ozma-device-update-v2", true),
        (
            "controller-capability",
            "ozma-controller-capability-v1",
            false,
        ),
    ];

    let messages: Vec<(String, String, Vec<u8>, SignatureEntry)> = cases
        .iter()
        .map(|(domain, domain_string, suite_byte_framing)| {
            let message = if *suite_byte_framing {
                suite_byte_message(domain_string.as_bytes(), 2, KEY_ID, payload)
            } else {
                algorithm_id_message(domain_string.as_bytes(), &algorithm, KEY_ID, payload)
            };
            let signature = signer.sign(&message).unwrap();
            (
                (*domain).to_owned(),
                (*domain_string).to_owned(),
                message,
                SignatureEntry {
                    algorithm: algorithm.to_string(),
                    key_id: KEY_ID.to_owned(),
                    signature,
                },
            )
        })
        .collect();

    // Every SDK profile accepts its own real ML-DSA signature. Then the same
    // signature and key are presented under every other SDK profile; target
    // framing is constructed by DomainTrust and must reject the foreign bytes.
    for (source_domain, source_string, _, entry) in &messages {
        DomainTrust::new(source_domain, policy.clone(), trust.clone())
            .unwrap()
            .verify(
                providers,
                source_string,
                payload,
                std::slice::from_ref(entry),
                1,
            )
            .unwrap();

        for (target_domain, target_string, _, _) in &messages {
            if source_string == target_string {
                continue;
            }
            let result = DomainTrust::new(target_domain, policy.clone(), trust.clone())
                .unwrap()
                .verify(
                    providers,
                    target_string,
                    payload,
                    std::slice::from_ref(entry),
                    1,
                );
            assert!(matches!(
                result,
                Err(SetRejection::RuleNotMet { .. })
            ), "{source_domain}/{source_string} signature accepted by {target_domain}/{target_string}"
            );
        }
    }
}
