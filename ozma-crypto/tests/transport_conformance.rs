// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Tests for identity key pairs and AEAD packet encryption.
//!
//! Migrated from Python test_transport.py to ensure parity with controller-side
//! transport layer.

use ozma_crypto::keys::IdentityKeyPair;
use ozma_crypto::packet::{decrypt_packet, encrypt_packet, PKT_KEYBOARD};
use rand::rngs::OsRng;

#[test]
fn test_identity_keypair_generate_produces_32_byte_pubkey() {
    let mut rng = OsRng;
    let kp = IdentityKeyPair::generate(&mut rng);
    assert_eq!(kp.public_key().len(), 32);
}

#[test]
fn test_identity_keypair_two_generates_are_distinct() {
    let mut rng = OsRng;
    let kp1 = IdentityKeyPair::generate(&mut rng);
    let kp2 = IdentityKeyPair::generate(&mut rng);
    assert_ne!(kp1.public_key(), kp2.public_key());
}

#[test]
fn test_identity_keypair_sign_and_verify() {
    let mut rng = OsRng;
    let kp = IdentityKeyPair::generate(&mut rng);
    let msg = b"hello ozma";
    let sig = kp.sign(msg);
    assert!(IdentityKeyPair::verify(msg, &sig, &kp.public_key()));
}

#[test]
fn test_identity_keypair_verify_wrong_key_fails() {
    let mut rng = OsRng;
    let kp1 = IdentityKeyPair::generate(&mut rng);
    let kp2 = IdentityKeyPair::generate(&mut rng);
    let sig = kp1.sign(b"data");
    assert!(!IdentityKeyPair::verify(b"data", &sig, &kp2.public_key()));
}

#[test]
fn test_identity_keypair_verify_tampered_message_fails() {
    let mut rng = OsRng;
    let kp = IdentityKeyPair::generate(&mut rng);
    let sig = kp.sign(b"original");
    assert!(!IdentityKeyPair::verify(
        b"tampered",
        &sig,
        &kp.public_key()
    ));
}

#[test]
fn test_identity_keypair_verify_truncated_sig_fails() {
    let mut rng = OsRng;
    let kp = IdentityKeyPair::generate(&mut rng);
    let sig = kp.sign(b"msg");
    let truncated: [u8; 64] = {
        let mut arr = [0u8; 64];
        arr[..16].copy_from_slice(&sig[..16]);
        arr
    };
    // Truncated signature should fail verification
    assert!(!IdentityKeyPair::verify(
        b"msg",
        &truncated,
        &kp.public_key()
    ));
}

#[test]
fn test_identity_keypair_fingerprint_is_string() {
    let mut rng = OsRng;
    let kp = IdentityKeyPair::generate(&mut rng);
    let fp = kp.fingerprint();
    assert!(!fp.is_empty());
}

#[test]
fn test_encrypt_decrypt_roundtrip() {
    let key = [0x42; 32];
    let nonce_seed = [0x13; 16];
    let payload = b"KVM switch HID packet";

    let ciphertext = encrypt_packet(&key, &nonce_seed, 0, PKT_KEYBOARD, payload);
    let result = decrypt_packet(&key, &nonce_seed, &ciphertext);

    assert!(result.is_some());
    let (pkt_type, decrypted) = result.unwrap();
    assert_eq!(pkt_type, PKT_KEYBOARD);
    assert_eq!(decrypted, payload);
}

#[test]
fn test_wrong_key_fails_to_decrypt() {
    let key1 = [0x42; 32];
    let key2 = [0x99; 32];
    let nonce_seed = [0x13; 16];

    let ciphertext = encrypt_packet(&key1, &nonce_seed, 0, PKT_KEYBOARD, b"secret data");
    let result = decrypt_packet(&key2, &nonce_seed, &ciphertext);

    // AEAD should return None or garbage (not the original payload)
    if let Some((_, decrypted)) = result {
        assert_ne!(decrypted, b"secret data");
    }
}

#[test]
fn test_counter_in_header_changes_ciphertext() {
    let key = [0x42; 32];
    let nonce_seed = [0x13; 16];
    let payload = b"test payload";

    let ct0 = encrypt_packet(&key, &nonce_seed, 0, PKT_KEYBOARD, payload);
    let ct1 = encrypt_packet(&key, &nonce_seed, 1, PKT_KEYBOARD, payload);

    // Different counters should produce different ciphertexts
    assert_ne!(ct0, ct1);
}

#[test]
fn test_tampered_ciphertext_fails() {
    let key = [0x42; 32];
    let nonce_seed = [0x13; 16];
    let payload = b"secret message";

    let mut ciphertext = encrypt_packet(&key, &nonce_seed, 0, PKT_KEYBOARD, payload);

    // Tamper with the ciphertext
    if let Some(last) = ciphertext.last_mut() {
        *last ^= 0xFF;
    }

    let result = decrypt_packet(&key, &nonce_seed, &ciphertext);
    assert!(result.is_none());
}

#[test]
fn test_too_short_ciphertext_returns_none() {
    let key = [0x42; 32];
    let nonce_seed = [0x13; 16];

    // Too short to contain header + overhead
    let short = vec![0x00; 4];
    let result = decrypt_packet(&key, &nonce_seed, &short);
    assert!(result.is_none());
}

#[test]
fn test_empty_payload_roundtrip() {
    let key = [0x42; 32];
    let nonce_seed = [0x13; 16];
    let payload = b"";

    let ciphertext = encrypt_packet(&key, &nonce_seed, 0, PKT_KEYBOARD, payload);
    let result = decrypt_packet(&key, &nonce_seed, &ciphertext);

    assert!(result.is_some());
    let (pkt_type, decrypted) = result.unwrap();
    assert_eq!(pkt_type, PKT_KEYBOARD);
    assert_eq!(decrypted, payload);
}

#[test]
fn test_large_payload_roundtrip() {
    let key = [0x42; 32];
    let nonce_seed = [0x13; 16];
    let payload = vec![0xAB; 64 * 1024]; // 64 KiB

    let ciphertext = encrypt_packet(&key, &nonce_seed, 0, PKT_KEYBOARD, &payload);
    let result = decrypt_packet(&key, &nonce_seed, &ciphertext);

    assert!(result.is_some());
    let (pkt_type, decrypted) = result.unwrap();
    assert_eq!(pkt_type, PKT_KEYBOARD);
    assert_eq!(decrypted, payload);
}
