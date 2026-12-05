// SPDX-License-Identifier: AGPL-3.0-only
//! TURN long-term credential keying and MESSAGE-INTEGRITY.
//!
//! RFC 5766/8489 long-term credentials use
//! `MD5(username ":" realm ":" password)` as the HMAC key. RFC 8489 also
//! defines a SHA-256 message-integrity profile (`MESSAGE-INTEGRITY-SHA256`);
//! the deployed coturn ecosystem still defaults to HMAC-SHA1, so SHA-1 remains
//! the default and SHA-256 is explicit. The MD5 step is an interoperability
//! requirement, not a password hash.

use hmac::{Hmac, Mac};
use md5::{Digest, Md5};
use sha1::Sha1;
use sha2::Sha256;

type HmacSha1 = Hmac<Sha1>;
type HmacSha256 = Hmac<Sha256>;

/// Derive the 16-byte long-term credential key.
pub fn long_term_key(username: &str, realm: &str, password: &str) -> [u8; 16] {
    let mut hasher = Md5::new();
    hasher.update(username.as_bytes());
    hasher.update(b":");
    hasher.update(realm.as_bytes());
    hasher.update(b":");
    hasher.update(password.as_bytes());
    hasher.finalize().into()
}

/// Compute HMAC-SHA1.
pub fn hmac_sha1(key: &[u8], data: &[u8]) -> [u8; 20] {
    let mut mac = HmacSha1::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().into()
}

/// Constant-time HMAC-SHA1 verification.
pub fn verify_hmac_sha1(key: &[u8], data: &[u8], expected: &[u8]) -> bool {
    let mut mac = HmacSha1::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data);
    mac.verify_slice(expected).is_ok()
}

/// Compute HMAC-SHA256.
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().into()
}

/// Constant-time HMAC-SHA256 verification.
pub fn verify_hmac_sha256(key: &[u8], data: &[u8], expected: &[u8]) -> bool {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data);
    mac.verify_slice(expected).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc2202_hmac_sha1_vector() {
        let key = [0x0bu8; 20];
        let digest = hmac_sha1(&key, b"Hi There");
        assert_eq!(
            digest,
            [
                0xb6, 0x17, 0x31, 0x86, 0x55, 0x05, 0x72, 0x64, 0xe2, 0x8b, 0xc0, 0xb6, 0xfb, 0x37,
                0x8c, 0x8e, 0xf1, 0x46, 0xbe, 0x00,
            ]
        );
        assert!(verify_hmac_sha1(&key, b"Hi There", &digest));
        assert!(!verify_hmac_sha1(&key, b"Hi There", &[0u8; 20]));
    }

    #[test]
    fn rfc4231_hmac_sha256_vector() {
        let key = [0x0bu8; 20];
        let digest = hmac_sha256(&key, b"Hi There");
        assert_eq!(
            digest,
            [
                0xb0, 0x34, 0x4c, 0x61, 0xd8, 0xdb, 0x38, 0x53, 0x5c, 0xa8, 0xaf, 0xce, 0xaf, 0x0b,
                0xf1, 0x2b, 0x88, 0x1d, 0xc2, 0x00, 0xc9, 0x83, 0x3d, 0xa7, 0x26, 0xe9, 0x37, 0x6c,
                0x2e, 0x32, 0xcf, 0xf7,
            ]
        );
        assert!(verify_hmac_sha256(&key, b"Hi There", &digest));
        assert!(!verify_hmac_sha256(&key, b"Hi There", &[0u8; 32]));
    }

    #[test]
    fn long_term_key_is_md5_of_the_credential_triplet() {
        let key = long_term_key("user", "realm", "pass");
        assert_eq!(
            key,
            [
                0x84, 0x93, 0xfb, 0xc5, 0x3b, 0xa5, 0x82, 0xfb, 0x4c, 0x04, 0x4c, 0x45, 0x6b, 0xdc,
                0x40, 0xeb,
            ]
        );
        assert_ne!(key, long_term_key("user", "realm", "other"));
    }
}
