// SPDX-License-Identifier: MIT
//! Provider pluggability: external signers, overrides and removal.
#![cfg(any(feature = "aws-lc-rs", feature = "rustcrypto"))]

use std::sync::Arc;

use ozma_crypto_suite::{
    default_registry, AlgorithmId, Availability, CryptoError, ExternalSigner,
    ExternalSignerAdapter, Providers, Signer, SignerLocation, Verifier,
};

/// Stands in for an HSM: holds a key the SDK never reads and signs on request.
struct FakeHsm {
    inner: Box<dyn Signer>,
    advertised_public_key: Vec<u8>,
}

impl ExternalSigner for FakeHsm {
    fn algorithm(&self) -> &AlgorithmId {
        self.inner.algorithm()
    }
    fn key_reference(&self) -> &str {
        "pkcs11:token=test;object=release-2027"
    }
    fn location(&self) -> SignerLocation {
        SignerLocation::Hsm
    }
    fn public_key(&self) -> &[u8] {
        &self.advertised_public_key
    }
    fn sign_external(&self, message: &[u8]) -> Result<Vec<u8>, String> {
        self.inner.sign(message).map_err(|e| e.to_string())
    }
}

fn providers() -> Providers {
    Providers::with_defaults(Arc::new(default_registry().clone()))
}

#[test]
fn external_signer_is_checked_before_release() {
    let p = providers();
    let inner = p
        .signer_from_seed(&AlgorithmId::ML_DSA_65, &[3; 32])
        .unwrap();
    let public_key = inner.public_key().to_vec();
    let hsm = ExternalSignerAdapter::new(
        FakeHsm {
            inner,
            advertised_public_key: public_key.clone(),
        },
        &p,
    )
    .unwrap();
    assert_eq!(hsm.location(), SignerLocation::Hsm);
    let signature = hsm.sign(b"release").unwrap();
    p.verify(&AlgorithmId::ML_DSA_65, &public_key, b"release", &signature)
        .unwrap();

    // A device configured with the wrong key is caught at signing time.
    let wrong = p
        .signer_from_seed(&AlgorithmId::ML_DSA_65, &[4; 32])
        .unwrap();
    let misconfigured = ExternalSignerAdapter::new(
        FakeHsm {
            inner: wrong,
            advertised_public_key: public_key,
        },
        &p,
    )
    .unwrap();
    assert!(matches!(
        misconfigured.sign(b"release"),
        Err(CryptoError::ExternalSigner { .. })
    ));
}

struct RejectAll;

impl Verifier for RejectAll {
    fn algorithm(&self) -> &AlgorithmId {
        static ID: AlgorithmId = AlgorithmId::ED25519;
        &ID
    }
    fn provider(&self) -> &str {
        "reject-all"
    }
    fn verify(&self, _: &[u8], _: &[u8], _: &[u8]) -> Result<(), CryptoError> {
        Err(CryptoError::VerificationFailed(AlgorithmId::ED25519))
    }
}

#[test]
fn overrides_propagate_to_composites_and_removal_makes_them_unavailable() {
    let mut p = providers();
    let composite = AlgorithmId::ML_DSA_65_ED25519;
    let signer = p.signer_from_seed(&composite, &[5; 64]).unwrap();
    let signature = signer.sign(b"m").unwrap();
    p.verify(&composite, signer.public_key(), b"m", &signature)
        .unwrap();

    p.register_verifier(Arc::new(RejectAll)).unwrap();
    assert_eq!(
        p.availability("ed25519").unwrap(),
        Availability::Implemented {
            provider: "reject-all".into()
        }
    );
    assert!(p
        .verify(&composite, signer.public_key(), b"m", &signature)
        .is_err());

    p.unregister(&AlgorithmId::ED25519);
    assert_eq!(
        p.availability("ml-dsa-65+ed25519").unwrap(),
        Availability::Unavailable
    );
    p.unregister(&AlgorithmId::X25519);
    assert_eq!(
        p.availability("x25519+ml-kem-768").unwrap(),
        Availability::Unavailable
    );

    // Registering for an unregistered ID or the wrong purpose is refused.
    struct Bogus;
    impl Verifier for Bogus {
        fn algorithm(&self) -> &AlgorithmId {
            static ID: AlgorithmId = AlgorithmId::AES_256_GCM;
            &ID
        }
        fn verify(&self, _: &[u8], _: &[u8], _: &[u8]) -> Result<(), CryptoError> {
            Ok(())
        }
    }
    assert!(matches!(
        p.register_verifier(Arc::new(Bogus)),
        Err(CryptoError::WrongPurpose { .. })
    ));
}
