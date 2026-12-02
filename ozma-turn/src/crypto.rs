// SPDX-License-Identifier: AGPL-3.0-only
//! TURN long-term credential keying and MESSAGE-INTEGRITY.
//!
//! RFC 5766 long-term credentials use
//! `MD5(username ":" realm ":" password)` as the HMAC-SHA1 key. RFC 8489
//! prefers SHA-256, but the deployed TURN ecosystem still requires MD5; this is
//! an interoperability requirement, not a password hash.

use hmac::{Hmac, Mac};
use md5::{Digest, Md5};
use sha1::Sha1;

type HmacSha1 = Hmac<Sha1>;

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
