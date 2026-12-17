// SPDX-License-Identifier: MIT
//! Policy-driven verification, signature sets, rotation, downgrade,
//! domain separation and byte compatibility with pre-refactor envelopes.

use std::sync::Arc;

use ed25519_dalek::SigningKey;
use ozma_component_signing::ozma_crypto_suite::{
    algorithm_id_message, default_providers, default_registry, AlgorithmId, CryptoPolicy,
    SignatureEntry, Signer,
};
use ozma_component_signing::{
    decode_hex, ml_dsa_65_public_key, sha256_hex, CatalogPayload, ComponentManifest,
    ComponentOrigin, ComponentReleasePayload, DistributionError, SignatureAlgorithm,
    SignedComponentCatalog, SignedComponentRelease, SigningTrustStore,
};
use serde_json::Value;

const NOW: u64 = 1_700_000_050;
const ARTIFACT: &[u8] = b"compiled-third-party-plugin-binary";
const ML_SEED: [u8; 32] = [42; 32];
const ED_SEED: [u8; 32] = [7; 32];

fn payload(id: &str) -> ComponentReleasePayload {
    ComponentReleasePayload {
        schema_version: 2,
        release_id: id.into(),
        manifest: ComponentManifest {
            id: "vendor.codec".into(),
            version: semver::Version::new(1, 0, 0),
            core_abi: 1,
            core_version_req: semver::VersionReq::parse("^0.1.0").unwrap(),
            origin: ComponentOrigin::ThirdParty {
                publisher: "Acme Media".into(),
                verified: true,
            },
            capabilities: vec!["codec.decode".into()],
            requires: vec![],
            sha256: Some(sha256_hex(ARTIFACT)),
            entrypoint: "ozma_component_v1".into(),
        },
        target_triple: "x86_64-unknown-linux-gnu".into(),
        artifact_size: ARTIFACT.len() as u64,
        artifact_sha256: sha256_hex(ARTIFACT),
        created_at: 1_700_000_000,
        signature_algorithm: None,
    }
}

fn catalog_payload(releases: Vec<SignedComponentRelease>) -> CatalogPayload {
    CatalogPayload {
        schema_version: 2,
        generation: 3,
        generated_at: 1_700_000_000,
        expires_at: 1_700_086_400,
        releases,
        revoked_release_ids: vec![],
        signature_algorithm: None,
    }
}

fn signer(algorithm: AlgorithmId, seed: &[u8]) -> Box<dyn Signer> {
    default_providers()
        .signer_from_seed(&algorithm, seed)
        .unwrap()
}

fn policy(json: &str) -> CryptoPolicy {
    CryptoPolicy::from_json(json, Arc::new(default_registry().clone())).unwrap()
}

fn ed_public() -> [u8; 32] {
    SigningKey::from_bytes(&ED_SEED).verifying_key().to_bytes()
}

fn store(
    policy_json: Option<&str>,
    keys: &[(&str, SignatureAlgorithm, Vec<u8>)],
) -> SigningTrustStore {
    let mut store = SigningTrustStore::new();
    if let Some(json) = policy_json {
        store = store.with_policy(policy(json)).unwrap();
    }
    for (key_id, algorithm, public_key) in keys {
        store
            .insert(*key_id, *algorithm, public_key.clone())
            .unwrap();
    }
    store
}

fn both_keys() -> Vec<(&'static str, SignatureAlgorithm, Vec<u8>)> {
    vec![
        (
            "publisher-ml",
            SignatureAlgorithm::MlDsa65V1,
            ml_dsa_65_public_key(&ML_SEED).unwrap(),
        ),
        (
            "publisher-ed",
            SignatureAlgorithm::Ed25519,
            ed_public().to_vec(),
        ),
    ]
}

const HYBRID: &str =
    r#"{"allowed":["ml-dsa-65","ml-dsa-65+ed25519","ed25519"],"rule":{"kind":"hybrid-required"}}"#;

fn hybrid_release() -> SignedComponentRelease {
    let mut release =
        SignedComponentRelease::sign_ml_dsa65(payload("codec-1"), "publisher-ml".into(), &ML_SEED)
            .unwrap();
    release
        .add_signature(
            "publisher-ed".into(),
            signer(AlgorithmId::ED25519, &ED_SEED).as_ref(),
        )
        .unwrap();
    release
}

#[test]
fn pre_refactor_envelopes_still_verify_and_reproduce_byte_for_byte() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/pre-refactor-envelopes.json"
    );
    let fixture: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let hex = |k: &str| decode_hex(fixture[k].as_str().unwrap()).unwrap();
    let mut trust = SigningTrustStore::with_legacy_v1(true);
    trust
        .insert(
            "publisher-ml",
            SignatureAlgorithm::MlDsa65V1,
            hex("ml_dsa_65_public_key_hex"),
        )
        .unwrap();
    trust
        .insert(
            "publisher-ed",
            SignatureAlgorithm::Ed25519,
            hex("ed25519_public_key_hex"),
        )
        .unwrap();
    assert_eq!(
        ml_dsa_65_public_key(&ML_SEED).unwrap(),
        hex("ml_dsa_65_public_key_hex")
    );
    let now = fixture["verify_at"].as_u64().unwrap();

    for key in ["ed25519_release", "ml_dsa_65_release", "legacy_v1_release"] {
        let wire = fixture[key].as_str().unwrap();
        let release: SignedComponentRelease = serde_json::from_str(wire).unwrap();
        release
            .verify_at(&trust, now)
            .unwrap_or_else(|e| panic!("{key}: {e}"));
        assert_eq!(
            serde_json::to_string(&release).unwrap(),
            wire,
            "{key} re-serializes identically"
        );
    }
    for key in ["ed25519_catalog", "ml_dsa_65_catalog"] {
        let wire = fixture[key].as_str().unwrap();
        let catalog: SignedComponentCatalog = serde_json::from_str(wire).unwrap();
        assert_eq!(
            catalog.verify(&trust, now).unwrap().releases.len(),
            1,
            "{key}"
        );
        assert_eq!(
            serde_json::to_string(&catalog).unwrap(),
            wire,
            "{key} re-serializes identically"
        );
    }
    // Ed25519 is deterministic, so the refactored signer reproduces the bytes.
    let key = SigningKey::from_bytes(&ED_SEED);
    let release = SignedComponentRelease::sign(payload("codec-ed"), "publisher-ed".into(), &key);
    assert_eq!(
        serde_json::to_string(&release).unwrap(),
        fixture["ed25519_release"].as_str().unwrap()
    );
    let via_suite = SignedComponentRelease::sign_with(
        payload("codec-ed"),
        "publisher-ed".into(),
        signer(AlgorithmId::ED25519, &ED_SEED).as_ref(),
    )
    .unwrap();
    assert_eq!(via_suite, release);
    let catalog =
        SignedComponentCatalog::sign(catalog_payload(vec![release]), "publisher-ed".into(), &key);
    assert_eq!(
        serde_json::to_string(&catalog).unwrap(),
        fixture["ed25519_catalog"].as_str().unwrap()
    );
    let legacy =
        SignedComponentRelease::sign_legacy_v1(payload("codec-v1"), "publisher-ed".into(), &key);
    assert_eq!(
        serde_json::to_string(&legacy).unwrap(),
        fixture["legacy_v1_release"].as_str().unwrap()
    );
}

#[test]
fn ml_dsa_65_plus_ed25519_signature_set_satisfies_hybrid_policy() {
    let release = hybrid_release();
    let wire = serde_json::to_value(&release).unwrap();
    assert_eq!(wire["additional_signatures"][0]["algorithm"], "ed25519");
    assert_eq!(wire["payload"]["signature_algorithm"], "ml-dsa-65-v1");
    let received: SignedComponentRelease = serde_json::from_value(wire).unwrap();
    received
        .verify_at(&store(Some(HYBRID), &both_keys()), NOW)
        .unwrap();
    // The default policy (rule any) also accepts it, and a verifier that
    // only knows one of the two keys still accepts under rule any.
    received.verify_at(&store(None, &both_keys()), NOW).unwrap();
    received
        .verify_at(&store(None, &both_keys()[1..]), NOW)
        .unwrap();
    received
        .verify_at(&store(None, &both_keys()[..1]), NOW)
        .unwrap();
    // all-of names both algorithms explicitly.
    let all_of = r#"{"allowed":["ml-dsa-65","ed25519"],"rule":{"kind":"all-of","algorithms":["ml-dsa-65","ed25519"]}}"#;
    received
        .verify_at(&store(Some(all_of), &both_keys()), NOW)
        .unwrap();
}

#[test]
fn hybrid_required_rejects_downgrade() {
    let trust = store(Some(HYBRID), &both_keys());
    // ML-DSA-65 primary with the Ed25519 signature stripped.
    let mut stripped = hybrid_release();
    stripped.additional_signatures.clear();
    assert!(matches!(
        stripped.verify_at(&trust, NOW),
        Err(DistributionError::PolicyRejected(_))
    ));

    // Ed25519 primary whose ML-DSA-65 co-signature was stripped in transit.
    let key = SigningKey::from_bytes(&ED_SEED);
    let mut release = SignedComponentRelease::sign(payload("codec-2"), "publisher-ed".into(), &key);
    release
        .add_signature(
            "publisher-ml".into(),
            signer(AlgorithmId::ML_DSA_65, &ML_SEED).as_ref(),
        )
        .unwrap();
    release.verify_at(&trust, NOW).unwrap();
    release.additional_signatures.clear();
    assert!(matches!(
        release.verify_at(&trust, NOW),
        Err(DistributionError::PolicyRejected(_))
    ));

    // A bad ML-DSA signature does not count, so it cannot satisfy the rule.
    let mut forged = hybrid_release();
    forged.signature_hex.replace_range(
        0..2,
        if &forged.signature_hex[0..2] == "00" {
            "01"
        } else {
            "00"
        },
    );
    assert!(matches!(
        forged.verify_at(&trust, NOW),
        Err(DistributionError::PolicyRejected(_))
    ));

    // A composite signature satisfies hybrid-required on its own.
    let composite_seed = [ML_SEED, ED_SEED].concat();
    let composite = signer(AlgorithmId::ML_DSA_65_ED25519, &composite_seed);
    let release = SignedComponentRelease::sign_with(
        payload("codec-3"),
        "publisher-hyb".into(),
        composite.as_ref(),
    )
    .unwrap();
    assert_eq!(
        release.payload.signature_algorithm,
        Some(SignatureAlgorithm::MlDsa65Ed25519)
    );
    let trust = store(
        Some(HYBRID),
        &[(
            "publisher-hyb",
            SignatureAlgorithm::MlDsa65Ed25519,
            composite.public_key().to_vec(),
        )],
    );
    release.verify_at(&trust, NOW).unwrap();
}

#[test]
fn key_rotation_with_overlapping_signatures() {
    let old = [11u8; 32];
    let new = [12u8; 32];
    let old_pk = ml_dsa_65_public_key(&old).unwrap();
    let new_pk = ml_dsa_65_public_key(&new).unwrap();
    let mut release =
        SignedComponentRelease::sign_ml_dsa65(payload("codec-r"), "release-2026".into(), &old)
            .unwrap();
    release
        .add_signature(
            "release-2027".into(),
            signer(AlgorithmId::ML_DSA_65, &new).as_ref(),
        )
        .unwrap();
    let ml = SignatureAlgorithm::MlDsa65V1;
    // Old verifiers, new verifiers and verifiers mid-rotation all accept.
    release
        .verify_at(&store(None, &[("release-2026", ml, old_pk.clone())]), NOW)
        .unwrap();
    release
        .verify_at(&store(None, &[("release-2027", ml, new_pk.clone())]), NOW)
        .unwrap();
    let both = store(
        Some(r#"{"allowed":["ml-dsa-65"],"rule":{"kind":"threshold","count":2}}"#),
        &[
            ("release-2026", ml, old_pk.clone()),
            ("release-2027", ml, new_pk.clone()),
        ],
    );
    release.verify_at(&both, NOW).unwrap();

    // After the old key's validity ends, only the new signature counts.
    let mut retired = SigningTrustStore::new();
    retired
        .insert_with_validity("release-2026", ml, old_pk.clone(), None, Some(NOW))
        .unwrap();
    retired.insert("release-2027", ml, new_pk).unwrap();
    release.verify_at(&retired, NOW).unwrap();
    let mut only_retired = SigningTrustStore::new();
    only_retired
        .insert_with_validity("release-2026", ml, old_pk, None, Some(NOW))
        .unwrap();
    assert!(matches!(
        release.verify_at(&only_retired, NOW),
        Err(DistributionError::PolicyRejected(_))
    ));
    let mut single = release.clone();
    single.additional_signatures.clear();
    assert_eq!(
        single.verify_at(&only_retired, NOW),
        Err(DistributionError::KeyNotValid("release-2026".into()))
    );
}

#[test]
fn forbidden_and_deprecated_algorithms_are_rejected() {
    let key = SigningKey::from_bytes(&ED_SEED);
    let release = SignedComponentRelease::sign(payload("codec-e"), "publisher-ed".into(), &key);
    let keys = &both_keys()[1..];
    release.verify_at(&store(None, keys), NOW).unwrap();

    let forbidden = store(
        Some(r#"{"allowed":["ml-dsa-65"],"forbidden":["ed25519"]}"#),
        keys,
    );
    assert!(matches!(
        release.verify_at(&forbidden, NOW),
        Err(DistributionError::AlgorithmRejected { reason, .. }) if reason == "forbidden"
    ));
    // Even as a co-signature, a forbidden algorithm rejects the whole set.
    let mut hybrid = hybrid_release();
    let trust = store(
        Some(r#"{"allowed":["ml-dsa-65"],"forbidden":["ed25519"]}"#),
        &both_keys(),
    );
    assert!(matches!(
        hybrid.verify_at(&trust, NOW),
        Err(DistributionError::AlgorithmRejected { .. })
    ));
    hybrid.additional_signatures.clear();
    hybrid.verify_at(&trust, NOW).unwrap();

    // Not allowed by an ML-DSA-only policy (the A4 default).
    let a4 = store(
        Some(r#"{"allowed":["ml-dsa-65"],"rule":{"kind":"any"}}"#),
        keys,
    );
    assert!(matches!(
        release.verify_at(&a4, NOW),
        Err(DistributionError::AlgorithmRejected { .. })
    ));

    // Registry schedule: deprecated from 2030 (needs a bounded opt-in),
    // forbidden from 2036.
    let default = store(None, keys);
    assert!(matches!(
        release.verify_at(&default, 1_900_000_000),
        Err(DistributionError::AlgorithmRejected { .. })
    ));
    let opt_in = store(
        Some(
            r#"{"allowed":["ml-dsa-65","ed25519"],"legacy":[{"algorithm":"ed25519","not_after":1950000000,"reason":"fleet overlap"}]}"#,
        ),
        keys,
    );
    release.verify_at(&opt_in, 1_900_000_000).unwrap();
    assert!(matches!(
        release.verify_at(&opt_in, 2_082_758_400),
        Err(DistributionError::AlgorithmRejected { reason, .. }) if reason == "forbidden"
    ));

    // Legacy v1 needs both its format opt-in and an acceptable algorithm.
    let legacy =
        SignedComponentRelease::sign_legacy_v1(payload("codec-v1"), "publisher-ed".into(), &key);
    let mut v1 = store(None, keys);
    v1.set_allow_legacy_v1(true);
    legacy.verify_at(&v1, NOW).unwrap();
    assert!(matches!(
        legacy.verify_at(&v1, 1_900_000_000),
        Err(DistributionError::AlgorithmRejected { .. })
    ));
}

#[test]
fn new_algorithms_need_no_wire_change() {
    let ml87 = signer(AlgorithmId::ML_DSA_87, &[5; 32]);
    let release = SignedComponentRelease::sign_with(
        payload("codec-87"),
        "publisher-87".into(),
        ml87.as_ref(),
    )
    .unwrap();
    let wire = serde_json::to_value(&release).unwrap();
    assert_eq!(wire["payload"]["signature_algorithm"], "ml-dsa-87");
    let keys = [(
        "publisher-87",
        SignatureAlgorithm::MlDsa87,
        ml87.public_key().to_vec(),
    )];
    release.verify_at(&store(None, &keys), NOW).unwrap();
    assert!(matches!(
        release.verify_at(&store(Some(r#"{"allowed":["ml-dsa-65"]}"#), &keys), NOW),
        Err(DistributionError::AlgorithmRejected { .. })
    ));

    // An algorithm this verifier does not know, or cannot run, is ignored.
    let mut release = hybrid_release();
    release.additional_signatures.push(SignatureEntry {
        algorithm: "future-signature-v9".into(),
        key_id: "publisher-future".into(),
        signature: vec![0; 40],
    });
    release.additional_signatures.push(SignatureEntry {
        algorithm: "slh-dsa-sha2-128s".into(),
        key_id: "publisher-slh".into(),
        signature: vec![0; 7856],
    });
    let mut trust = store(
        Some(r#"{"allowed":["ml-dsa-65","ed25519","slh-dsa-sha2-128s"]}"#),
        &both_keys(),
    );
    trust
        .insert(
            "publisher-slh",
            SignatureAlgorithm::SlhDsaSha2_128s,
            vec![0; 32],
        )
        .unwrap();
    release.verify_at(&trust, NOW).unwrap();
    let all = store(
        Some(r#"{"allowed":["ml-dsa-65","ed25519"],"rule":{"kind":"all"}}"#),
        &both_keys(),
    );
    assert!(matches!(
        release.verify_at(&all, NOW),
        Err(DistributionError::PolicyRejected(_))
    ));
}

#[test]
fn signatures_and_keys_do_not_cross_domains() {
    let release =
        SignedComponentRelease::sign_ml_dsa65(payload("codec-d"), "publisher-ml".into(), &ML_SEED)
            .unwrap();
    // A store for device updates is refused even if it holds the same key.
    let mut updates = SigningTrustStore::for_domain("device-update-contract").unwrap();
    updates
        .insert(
            "publisher-ml",
            SignatureAlgorithm::MlDsa65V1,
            ml_dsa_65_public_key(&ML_SEED).unwrap(),
        )
        .unwrap();
    assert!(matches!(
        release.verify_at(&updates, NOW),
        Err(DistributionError::WrongTrustDomain { .. })
    ));
    let mut capabilities = SigningTrustStore::for_domain("controller-capability").unwrap();
    capabilities
        .insert(
            "publisher-ml",
            SignatureAlgorithm::MlDsa65V1,
            ml_dsa_65_public_key(&ML_SEED).unwrap(),
        )
        .unwrap();
    assert!(matches!(
        release.verify_at(&capabilities, NOW),
        Err(DistributionError::WrongTrustDomain { .. })
    ));

    let trust = store(None, &both_keys()[..1]);
    let ml = signer(AlgorithmId::ML_DSA_65, &ML_SEED);
    let payload_bytes = serde_json::to_vec(&release.payload).unwrap();
    // A capability-manifest signature by the same key over the same bytes.
    let mut capability_signed = release.clone();
    capability_signed.signature_hex = ozma_component_signing::encode_hex(
        &ml.sign(&algorithm_id_message(
            b"ozma-controller-capability-v1",
            &AlgorithmId::ML_DSA_65,
            "publisher-ml",
            &payload_bytes,
        ))
        .unwrap(),
    );
    assert_eq!(
        capability_signed.verify_at(&trust, NOW),
        Err(DistributionError::SignatureVerificationFailed)
    );
    // A catalog-domain signature presented as a release signature.
    let mut catalog_signed = release.clone();
    catalog_signed.signature_hex = ozma_component_signing::encode_hex(
        &ml.sign(&ozma_component_signing::v2_signing_message(
            b"ozma-component-catalog-v2",
            SignatureAlgorithm::MlDsa65V1,
            "publisher-ml",
            &payload_bytes,
        ))
        .unwrap(),
    );
    assert_eq!(
        catalog_signed.verify_at(&trust, NOW),
        Err(DistributionError::SignatureVerificationFailed)
    );
}

#[test]
fn tampering_wrong_key_and_malformed_sets() {
    let trust = store(None, &both_keys());
    let mut tampered = hybrid_release();
    tampered.payload.target_triple = "aarch64-unknown-linux-gnu".into();
    assert!(matches!(
        tampered.verify_at(&trust, NOW),
        Err(DistributionError::PolicyRejected(_))
    ));

    let mut wrong_key = hybrid_release();
    wrong_key.additional_signatures[0].key_id = "publisher-ml".into();
    // ed25519 entry claiming the ML-DSA key's ID: the key is not trusted for
    // ed25519, so the entry is ignored and the primary still counts.
    wrong_key.verify_at(&trust, NOW).unwrap();

    let mut duplicate = hybrid_release();
    let entry = duplicate.additional_signatures[0].clone();
    duplicate.additional_signatures.push(entry);
    assert_eq!(
        duplicate.verify_at(&trust, NOW),
        Err(DistributionError::InvalidField("duplicate signature"))
    );

    let mut short = hybrid_release();
    short.additional_signatures[0].signature.pop();
    assert_eq!(
        short.verify_at(&trust, NOW),
        Err(DistributionError::InvalidSignatureEncoding)
    );

    let mut alias = hybrid_release();
    alias.additional_signatures[0].algorithm = "ml-dsa-65-v1".into();
    alias.additional_signatures[0].signature = vec![0; 3309];
    assert_eq!(
        alias.verify_at(&trust, NOW),
        Err(DistributionError::InvalidSignatureEncoding)
    );

    let mut value = serde_json::to_value(hybrid_release()).unwrap();
    value["additional_signatures"][0]["signature"] = Value::String("AB".into());
    assert!(serde_json::from_value::<SignedComponentRelease>(value).is_err());
}

#[test]
fn reopened_journal_and_catalog_are_reverified_under_current_policy() {
    let trust = store(Some(HYBRID), &both_keys());
    let verified = hybrid_release().verify_at(&trust, NOW).unwrap();
    // Persist the signed record, as a node journal does, and reopen it.
    let journal = serde_json::to_string(verified.signed_record()).unwrap();
    let reopened: SignedComponentRelease = serde_json::from_str(&journal).unwrap();
    reopened
        .verify_at(&trust, NOW)
        .unwrap()
        .verify_artifact(ARTIFACT)
        .unwrap();
    // Policy or trust changes after the journal was written take effect.
    let ml_only = store(
        Some(r#"{"allowed":["ml-dsa-65"],"rule":{"kind":"all"}}"#),
        &both_keys(),
    );
    assert!(matches!(
        reopened.verify_at(&ml_only, NOW),
        Err(DistributionError::PolicyRejected(_))
    ));
    assert!(matches!(
        reopened.verify_at(&store(Some(HYBRID), &both_keys()[..1]), NOW),
        Err(DistributionError::PolicyRejected(_))
    ));

    let mut catalog = SignedComponentCatalog::sign_ml_dsa65(
        CatalogPayload {
            revoked_release_ids: vec!["codec-0".into()],
            ..catalog_payload(vec![hybrid_release()])
        },
        "publisher-ml".into(),
        &ML_SEED,
    )
    .unwrap();
    catalog
        .add_signature(
            "publisher-ed".into(),
            signer(AlgorithmId::ED25519, &ED_SEED).as_ref(),
        )
        .unwrap();
    let stored = serde_json::to_string(&catalog).unwrap();
    let reopened: SignedComponentCatalog = serde_json::from_str(&stored).unwrap();
    let view = reopened.verify(&trust, NOW).unwrap();
    assert_eq!(view.releases.len(), 1);
    assert_eq!(view.revoked_release_ids, vec!["codec-0".to_string()]);
    let mut downgraded = reopened.clone();
    downgraded.additional_signatures.clear();
    assert!(matches!(
        downgraded.verify(&trust, NOW),
        Err(DistributionError::PolicyRejected(_))
    ));
    let mut wrong_domain = SigningTrustStore::for_domain("portable-app-publisher").unwrap();
    for (key_id, algorithm, public_key) in both_keys() {
        wrong_domain.insert(key_id, algorithm, public_key).unwrap();
    }
    assert!(matches!(
        reopened.verify(&wrong_domain, NOW),
        Err(DistributionError::WrongTrustDomain { .. })
    ));
}
