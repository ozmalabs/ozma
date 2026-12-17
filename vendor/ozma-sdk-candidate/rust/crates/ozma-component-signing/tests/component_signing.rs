// SPDX-License-Identifier: MIT
//! Signing and verification of component manifests through the public API.
//!
//! The manifest fixtures come from `ozma-component/tests/component_lifecycle.rs`.
//! The registry and dynamic-loading parts of that suite stay in the runtime.

use ozma_component_signing::{
    ml_dsa_65_public_key, sha256_hex, CatalogPayload, ComponentDependency, ComponentManifest,
    ComponentOrigin, ComponentReleasePayload, DistributionError, SignatureAlgorithm,
    SignedComponentCatalog, SignedComponentRelease, SigningTrustStore, DISTRIBUTION_SCHEMA_VERSION,
};

const CORE_ABI_VERSION: u32 = 1;
const SEED: [u8; 32] = [42; 32];
const KEY_ID: &str = "acme-release-2026";
const ARTIFACT: &[u8] = b"compiled-third-party-plugin-binary";

fn third_party_manifest() -> ComponentManifest {
    ComponentManifest {
        id: "vendor.codec".to_string(),
        version: semver::Version::new(1, 0, 0),
        core_abi: CORE_ABI_VERSION,
        core_version_req: semver::VersionReq::parse("^0.1.0").unwrap(),
        origin: ComponentOrigin::ThirdParty {
            publisher: "Acme Media".to_string(),
            verified: true,
        },
        capabilities: vec!["codec.decode".to_string()],
        requires: vec![ComponentDependency {
            id: "audio.dsp".to_string(),
            version_req: semver::VersionReq::parse("^1.0").unwrap(),
        }],
        sha256: Some(sha256_hex(ARTIFACT)),
        entrypoint: "ozma_component_v1".to_string(),
    }
}

fn release_payload(release_id: &str) -> ComponentReleasePayload {
    ComponentReleasePayload {
        schema_version: DISTRIBUTION_SCHEMA_VERSION,
        release_id: release_id.to_string(),
        manifest: third_party_manifest(),
        target_triple: "x86_64-unknown-linux-gnu".to_string(),
        artifact_size: ARTIFACT.len() as u64,
        artifact_sha256: sha256_hex(ARTIFACT),
        created_at: 1_700_000_000,
        signature_algorithm: None,
    }
}

fn ml_dsa_trust() -> SigningTrustStore {
    let mut store = SigningTrustStore::new();
    store
        .insert(
            KEY_ID,
            SignatureAlgorithm::MlDsa65V1,
            ml_dsa_65_public_key(&SEED).unwrap(),
        )
        .unwrap();
    store
}

#[test]
fn ml_dsa_signed_manifest_survives_json_transport_and_verifies() {
    let signed =
        SignedComponentRelease::sign_ml_dsa65(release_payload("codec-1.0.0"), KEY_ID.into(), &SEED)
            .unwrap();
    assert_eq!(
        signed.payload.signature_algorithm,
        Some(SignatureAlgorithm::MlDsa65V1)
    );

    let wire = serde_json::to_string(&signed).unwrap();
    let received: SignedComponentRelease = serde_json::from_str(&wire).unwrap();
    let verified = received.verify(&ml_dsa_trust()).unwrap();
    assert_eq!(verified.payload().manifest, third_party_manifest());
    assert_eq!(verified.signed_record(), &signed);
    verified.verify_artifact(ARTIFACT).unwrap();
    assert_eq!(
        verified.payload().manifest.sha256.as_deref(),
        Some(sha256_hex(ARTIFACT).as_str())
    );
    assert_eq!(
        verified.verify_artifact(b"tampered-bytes"),
        Err(DistributionError::ArtifactSizeMismatch {
            expected: ARTIFACT.len() as u64,
            actual: 14,
        })
    );
}

#[test]
fn manifest_tampering_and_unknown_fields_are_rejected() {
    let signed =
        SignedComponentRelease::sign_ml_dsa65(release_payload("codec-1.0.0"), KEY_ID.into(), &SEED)
            .unwrap();
    let trust = ml_dsa_trust();

    let mut extra_capability = signed.clone();
    extra_capability
        .payload
        .manifest
        .capabilities
        .push("kernel.raw_io".to_string());
    assert_eq!(
        extra_capability.verify(&trust),
        Err(DistributionError::SignatureVerificationFailed)
    );

    let mut publisher = signed.clone();
    publisher.payload.manifest.origin = ComponentOrigin::ThirdParty {
        publisher: "Mallory".to_string(),
        verified: true,
    };
    assert_eq!(
        publisher.verify(&trust),
        Err(DistributionError::SignatureVerificationFailed)
    );

    let mut value = serde_json::to_value(&signed).unwrap();
    value["payload"]["unexpected"] = serde_json::json!(true);
    assert!(serde_json::from_value::<SignedComponentRelease>(value).is_err());

    let mut other_seed = SigningTrustStore::new();
    other_seed
        .insert(
            KEY_ID,
            SignatureAlgorithm::MlDsa65V1,
            ml_dsa_65_public_key(&[43; 32]).unwrap(),
        )
        .unwrap();
    assert_eq!(
        signed.verify(&other_seed),
        Err(DistributionError::SignatureVerificationFailed)
    );
}

#[test]
fn signed_catalog_drops_revoked_releases() {
    let current =
        SignedComponentRelease::sign_ml_dsa65(release_payload("codec-1.0.1"), KEY_ID.into(), &SEED)
            .unwrap();
    let revoked =
        SignedComponentRelease::sign_ml_dsa65(release_payload("codec-1.0.0"), KEY_ID.into(), &SEED)
            .unwrap();
    let catalog = SignedComponentCatalog::sign_ml_dsa65(
        CatalogPayload {
            schema_version: DISTRIBUTION_SCHEMA_VERSION,
            generation: 7,
            generated_at: 1_700_000_000,
            expires_at: 1_700_000_100,
            releases: vec![current, revoked],
            revoked_release_ids: vec!["codec-1.0.0".to_string()],
            signature_algorithm: None,
        },
        KEY_ID.into(),
        &SEED,
    )
    .unwrap();

    let verified = catalog.verify(&ml_dsa_trust(), 1_700_000_050).unwrap();
    assert_eq!(verified.generation, 7);
    assert_eq!(verified.releases.len(), 1);
    assert_eq!(verified.releases[0].payload().release_id, "codec-1.0.1");
    assert_eq!(
        verified.revoked_release_ids,
        vec!["codec-1.0.0".to_string()]
    );

    assert_eq!(
        catalog.verify(&ml_dsa_trust(), 1_700_000_100),
        Err(DistributionError::InvalidCatalogTime)
    );
}
