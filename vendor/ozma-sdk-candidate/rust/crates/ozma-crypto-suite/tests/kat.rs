// SPDX-License-Identifier: MIT
//! Known-answer tests from `conformance/golden/crypto-kat-v1.json`, run
//! against every backend enabled in this build.

use std::sync::Arc;

use ozma_crypto_suite::{default_registry, hex, AlgorithmId, Availability, CryptoError, Providers};
use serde_json::Value;

fn kat() -> Value {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../conformance/golden/crypto-kat-v1.json"
    );
    serde_json::from_str(&std::fs::read_to_string(path).expect("KAT file")).expect("KAT JSON")
}

fn h(value: &Value) -> Vec<u8> {
    hex::decode(value.as_str().expect("hex string")).expect("lowercase hex")
}

fn id(value: &Value) -> AlgorithmId {
    AlgorithmId::new(value.as_str().unwrap()).unwrap()
}

#[allow(unused_mut)]
fn backends() -> Vec<(&'static str, Providers)> {
    let registry = Arc::new(default_registry().clone());
    let mut out = vec![("default", Providers::with_defaults(registry.clone()))];
    #[cfg(feature = "aws-lc-rs")]
    {
        let mut p = Providers::empty(registry.clone());
        ozma_crypto_suite::backends::install_aws_lc_rs(&mut p);
        out.push(("aws-lc-rs", p));
    }
    #[cfg(feature = "rustcrypto")]
    {
        let mut p = Providers::empty(registry.clone());
        ozma_crypto_suite::backends::install_rustcrypto(&mut p);
        out.push(("rustcrypto", p));
    }
    out
}

/// Runs `check` for every backend implementing `algorithm`; returns how many ran.
fn each(algorithm: &AlgorithmId, mut check: impl FnMut(&str, &Providers)) -> usize {
    let mut ran = 0;
    for (name, providers) in backends() {
        if providers.is_available(algorithm.as_str()) {
            check(name, &providers);
            ran += 1;
        }
    }
    ran
}

#[test]
fn signature_keygen_from_seed() {
    for v in kat()["signature_keygen"].as_array().unwrap() {
        let alg = id(&v["algorithm"]);
        each(&alg, |name, p| {
            let signer = p.signer_from_seed(&alg, &h(&v["seed"])).unwrap();
            assert_eq!(
                signer.public_key(),
                h(&v["public_key"]).as_slice(),
                "{name} {}",
                v["source"]
            );
            let message = b"ozma kat round trip";
            let signature = signer.sign(message).unwrap();
            p.verify(&alg, signer.public_key(), message, &signature)
                .unwrap();
            // Cross-implementation: every other backend verifies it too.
            for (other, q) in backends() {
                if q.is_available(alg.as_str()) {
                    q.verify(&alg, signer.public_key(), message, &signature)
                        .unwrap_or_else(|e| panic!("{other} rejects {name} {alg}: {e}"));
                }
            }
        });
    }
}

#[test]
fn signature_verify_vectors() {
    let mut ran = 0;
    for v in kat()["signature_verify"].as_array().unwrap() {
        let alg = id(&v["algorithm"]);
        let valid = v["valid"].as_bool().unwrap();
        ran += each(&alg, |name, p| {
            let (pk, msg, sig) = (h(&v["public_key"]), h(&v["message"]), h(&v["signature"]));
            let result = p.verify(&alg, &pk, &msg, &sig);
            assert_eq!(result.is_ok(), valid, "{name} {}: {result:?}", v["source"]);
            if valid {
                let mut tampered = msg.clone();
                tampered.push(0);
                assert!(p.verify(&alg, &pk, &tampered, &sig).is_err());
            }
        });
    }
    assert!(ran >= 9 || cfg!(not(any(feature = "aws-lc-rs", feature = "rustcrypto"))));
}

#[cfg(feature = "rustcrypto")]
#[test]
fn rustcrypto_signing_is_deterministic_where_the_standard_is() {
    let mut p = Providers::empty(Arc::new(default_registry().clone()));
    ozma_crypto_suite::backends::install_rustcrypto(&mut p);
    let kat = kat();
    // RFC 8032 Ed25519 and RFC 6979 ECDSA signatures are reproduced exactly.
    let keys = kat["signature_keygen"].as_array().unwrap();
    for v in kat["signature_verify"].as_array().unwrap() {
        let alg = id(&v["algorithm"]);
        if alg != AlgorithmId::ED25519 && alg != AlgorithmId::ECDSA_P256_SHA256 {
            continue;
        }
        let key = keys
            .iter()
            .find(|k| k["algorithm"] == v["algorithm"] && k["public_key"] == v["public_key"])
            .unwrap();
        let signer = p.signer_from_seed(&alg, &h(&key["seed"])).unwrap();
        assert_eq!(
            signer.sign(&h(&v["message"])).unwrap(),
            h(&v["signature"]),
            "{}",
            v["source"]
        );
    }
}

#[test]
fn kem_vectors() {
    let kat = kat();
    for v in kat["kem_decapsulate"].as_array().unwrap() {
        let alg = id(&v["algorithm"]);
        each(&alg, |name, p| {
            let dk = h(&v["decapsulation_key"]);
            let ss = p.decapsulate(&alg, &dk, &h(&v["ciphertext"])).unwrap();
            assert_eq!(
                ss.as_slice(),
                h(&v["shared_secret"]).as_slice(),
                "{name} {}",
                v["source"]
            );
            let ek = p.kem(&alg).unwrap().encapsulation_key(&dk).unwrap();
            assert_eq!(ek, h(&v["encapsulation_key"]), "{name} {}", v["source"]);
        });
    }
    for v in kat["kem_keygen"].as_array().unwrap() {
        let alg = id(&v["algorithm"]);
        each(&alg, |name, p| {
            let ek = p
                .kem(&alg)
                .unwrap()
                .encapsulation_key(&h(&v["decapsulation_key"]))
                .unwrap();
            assert_eq!(ek, h(&v["encapsulation_key"]), "{name} {}", v["source"]);
        });
        #[cfg(feature = "rustcrypto")]
        {
            let (ek, dk) =
                ozma_crypto_suite::backends::ml_kem_from_seed(&alg, &h(&v["seed"])).unwrap();
            assert_eq!(ek, h(&v["encapsulation_key"]));
            assert_eq!(dk.as_slice(), h(&v["decapsulation_key"]).as_slice());
        }
    }
    for v in kat["kem_xwing_seed"].as_array().unwrap() {
        let alg = AlgorithmId::X25519_ML_KEM_768;
        #[cfg(feature = "rustcrypto")]
        {
            let (ek, dk) = ozma_crypto_suite::backends::xwing_expand_seed(&h(&v["seed"])).unwrap();
            assert_eq!(ek, h(&v["encapsulation_key"]), "{}", v["source"]);
            assert_eq!(
                dk.as_slice(),
                h(&v["decapsulation_key_expanded"]).as_slice()
            );
            let enc = ozma_crypto_suite::backends::xwing_encapsulate_derand(
                &ek,
                &h(&v["encapsulation_seed"]),
            )
            .unwrap();
            assert_eq!(enc.ciphertext, h(&v["ciphertext"]), "{}", v["source"]);
            assert_eq!(
                enc.shared_secret.as_slice(),
                h(&v["shared_secret"]).as_slice()
            );
        }
        each(&alg, |name, p| {
            let dk = h(&v["decapsulation_key_expanded"]);
            let ss = p.decapsulate(&alg, &dk, &h(&v["ciphertext"])).unwrap();
            assert_eq!(
                ss.as_slice(),
                h(&v["shared_secret"]).as_slice(),
                "{name} {}",
                v["source"]
            );
            assert_eq!(
                p.kem(&alg).unwrap().encapsulation_key(&dk).unwrap(),
                h(&v["encapsulation_key"])
            );
        });
    }
}

#[test]
fn kem_round_trips_and_cross_backend() {
    for alg in [
        AlgorithmId::X25519,
        AlgorithmId::ML_KEM_768,
        AlgorithmId::ML_KEM_1024,
        AlgorithmId::X25519_ML_KEM_768,
    ] {
        each(&alg, |name, p| {
            let pair = p.kem_generate(&alg).unwrap();
            for (other, q) in backends() {
                if !q.is_available(alg.as_str()) {
                    continue;
                }
                let enc = q.encapsulate(&alg, &pair.encapsulation_key).unwrap();
                let ss = p
                    .decapsulate(&alg, &pair.decapsulation_key, &enc.ciphertext)
                    .unwrap();
                assert_eq!(ss, enc.shared_secret, "{other} -> {name} {alg}");
            }
        });
    }
}

#[test]
fn aead_hash_kdf_mac_vectors() {
    let kat = kat();
    for v in kat["aead"].as_array().unwrap() {
        let alg = id(&v["algorithm"]);
        let valid = v["valid"].as_bool().unwrap_or(true);
        each(&alg, |name, p| {
            let (key, nonce, aad, pt, ct) = (
                h(&v["key"]),
                h(&v["nonce"]),
                h(&v["aad"]),
                h(&v["plaintext"]),
                h(&v["ciphertext"]),
            );
            let opened = p.open(&alg, &key, &nonce, &aad, &ct);
            if valid {
                assert_eq!(
                    p.seal(&alg, &key, &nonce, &aad, &pt).unwrap(),
                    ct,
                    "{name} {}",
                    v["source"]
                );
                assert_eq!(opened.unwrap().as_slice(), pt.as_slice());
                let mut bad_aad = aad.clone();
                bad_aad.push(1);
                assert_eq!(
                    p.open(&alg, &key, &nonce, &bad_aad, &ct),
                    Err(CryptoError::DecryptionFailed)
                );
            } else {
                assert_eq!(
                    opened,
                    Err(CryptoError::DecryptionFailed),
                    "{name} {}",
                    v["source"]
                );
            }
        });
    }
    for v in kat["hash"].as_array().unwrap() {
        let alg = id(&v["algorithm"]);
        each(&alg, |name, p| {
            assert_eq!(
                p.digest(&alg, &h(&v["message"])).unwrap(),
                h(&v["digest"]),
                "{name} {}",
                v["source"]
            );
        });
    }
    for v in kat["kdf"].as_array().unwrap() {
        let alg = id(&v["algorithm"]);
        each(&alg, |name, p| {
            let okm = p
                .derive(
                    &alg,
                    &h(&v["salt"]),
                    &h(&v["ikm"]),
                    &h(&v["info"]),
                    v["length"].as_u64().unwrap() as usize,
                )
                .unwrap();
            assert_eq!(
                okm.as_slice(),
                h(&v["okm"]).as_slice(),
                "{name} {}",
                v["source"]
            );
        });
    }
    for v in kat["mac"].as_array().unwrap() {
        let alg = id(&v["algorithm"]);
        each(&alg, |name, p| {
            let (key, msg, tag) = (h(&v["key"]), h(&v["message"]), h(&v["tag"]));
            assert_eq!(
                p.mac_compute(&alg, &key, &msg).unwrap(),
                tag,
                "{name} {}",
                v["source"]
            );
            p.mac_verify(&alg, &key, &msg, &tag).unwrap();
            let mut bad = tag.clone();
            bad[0] ^= 1;
            assert_eq!(
                p.mac_verify(&alg, &key, &msg, &bad),
                Err(CryptoError::MacMismatch)
            );
        });
    }
}

#[test]
fn composite_signature_vectors_and_separability() {
    let kat = kat();
    let alg = AlgorithmId::ML_DSA_65_ED25519;
    for v in kat["ozma_composite"].as_array().unwrap() {
        each(&alg, |name, p| {
            let signer = p.signer_from_seed(&alg, &h(&v["seed"])).unwrap();
            assert_eq!(signer.public_key(), h(&v["public_key"]).as_slice());
            let (msg, sig) = (h(&v["message"]), h(&v["signature"]));
            p.verify(&alg, signer.public_key(), &msg, &sig)
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            // Either half alone, or a stripped half, does not verify.
            let mut stripped = sig.clone();
            for byte in &mut stripped[3309..] {
                *byte = 0;
            }
            assert!(p
                .verify(&alg, signer.public_key(), &msg, &stripped)
                .is_err());
            let ml = &sig[..3309];
            assert!(p
                .verify(
                    &AlgorithmId::ML_DSA_65,
                    &signer.public_key()[..1952],
                    &msg,
                    ml
                )
                .is_err());
            let ed = &sig[3309..];
            assert!(p
                .verify(
                    &AlgorithmId::ED25519,
                    &signer.public_key()[1952..],
                    &msg,
                    ed
                )
                .is_err());
        });
    }
}

#[cfg(feature = "rustcrypto")]
#[test]
fn composite_vector_is_reproducible_with_deterministic_signing() {
    let mut p = Providers::empty(Arc::new(default_registry().clone()));
    ozma_crypto_suite::backends::install_rustcrypto(&mut p);
    for v in kat()["ozma_composite"].as_array().unwrap() {
        let signer = p
            .signer_from_seed(&AlgorithmId::ML_DSA_65_ED25519, &h(&v["seed"]))
            .unwrap();
        assert_eq!(signer.sign(&h(&v["message"])).unwrap(), h(&v["signature"]));
    }
}

#[test]
fn registered_only_algorithms_are_unavailable_not_faked() {
    for (_, p) in backends() {
        assert_eq!(
            p.availability("slh-dsa-sha2-128s").unwrap(),
            Availability::Unavailable
        );
        assert_eq!(
            p.availability("argon2id").unwrap(),
            Availability::Unavailable
        );
        assert_eq!(
            p.verify(&AlgorithmId::SLH_DSA_SHA2_128S, &[0; 32], b"m", &[0; 7856]),
            Err(CryptoError::Unavailable(AlgorithmId::SLH_DSA_SHA2_128S))
        );
        assert!(matches!(
            p.availability("rsa-pss"),
            Err(CryptoError::UnknownAlgorithm(_))
        ));
        assert!(matches!(
            p.verify(&AlgorithmId::ED25519, &[0; 31], b"m", &[0; 64]),
            Err(CryptoError::InvalidLength { .. })
        ));
    }
    let empty = Providers::empty(Arc::new(default_registry().clone()));
    assert_eq!(
        empty.digest(&AlgorithmId::SHA_256, b""),
        Err(CryptoError::Unavailable(AlgorithmId::SHA_256))
    );
}

#[cfg(all(
    any(feature = "aws-lc-rs", feature = "rustcrypto"),
    feature = "blake3",
    feature = "xchacha20poly1305"
))]
#[test]
fn defaults_implement_every_required_algorithm() {
    let p = ozma_crypto_suite::default_providers();
    for alg in [
        "ed25519",
        "ml-dsa-44",
        "ml-dsa-65",
        "ml-dsa-87",
        "ecdsa-p256-sha256",
        "ml-dsa-65+ed25519",
        "x25519",
        "ml-kem-768",
        "ml-kem-1024",
        "x25519+ml-kem-768",
        "xchacha20-poly1305",
        "aes-256-gcm",
        "chacha20-poly1305",
        "sha-256",
        "sha-384",
        "sha-512",
        "blake3",
        "hkdf-sha256",
        "hkdf-sha384",
        "hmac-sha256",
    ] {
        assert!(
            p.is_available(alg),
            "{alg} unavailable: {:?}",
            p.availability(alg)
        );
    }
}

/// Prints derived values that are stored in the KAT file. Run with
/// `cargo test --features rustcrypto -- --ignored print_derived --nocapture`.
#[cfg(feature = "rustcrypto")]
#[test]
#[ignore]
fn print_derived() {
    let mut p = Providers::empty(Arc::new(default_registry().clone()));
    ozma_crypto_suite::backends::install_rustcrypto(&mut p);
    for v in kat()["kem_xwing_seed"].as_array().unwrap() {
        let (_, dk) = ozma_crypto_suite::backends::xwing_expand_seed(&h(&v["seed"])).unwrap();
        println!("XWING {}", hex::encode(&dk));
    }
    let kat = kat();
    let ml_seed = h(&kat["signature_keygen"][1]["seed"]);
    let ed_seed = h(&kat["signature_keygen"][4]["seed"]);
    let seed = [ml_seed, ed_seed].concat();
    let signer = p
        .signer_from_seed(&AlgorithmId::ML_DSA_65_ED25519, &seed)
        .unwrap();
    let message = b"ozma composite signature vector 1";
    println!(
        "COMPOSITE {} {} {} {}",
        hex::encode(&seed),
        hex::encode(signer.public_key()),
        hex::encode(message),
        hex::encode(&signer.sign(message).unwrap())
    );
}
