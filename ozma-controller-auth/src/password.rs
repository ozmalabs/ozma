// SPDX-License-Identifier: AGPL-3.0-only
//! Password records: Argon2id PHC strings with one pinned cost profile.
//!
//! Same policy as `controller/auth.py` (`docs/crypto-inventory.md`):
//! Argon2id version 19, 64 MiB, three passes, one lane, 16-byte salt and
//! 32-byte tag, in the PHC form libsodium's `crypto_pwhash_str` writes:
//!
//! `$argon2id$v=19$m=65536,t=3,p=1$<22 base64 chars>$<43 base64 chars>`
//!
//! A record in any other form (older PBKDF2 records, other Argon2 variants
//! or cost profiles, padded base64) is rejected without running the KDF, so
//! a stored record cannot select an unbounded verifier cost.

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};

pub const MEMORY_KIB: u32 = 65_536;
pub const PASSES: u32 = 3;
pub const LANES: u32 = 1;
const PREFIX: &str = "$argon2id$v=19$m=65536,t=3,p=1$";

fn hasher() -> Argon2<'static> {
    let params = Params::new(MEMORY_KIB, PASSES, LANES, Some(32)).expect("static Argon2 parameters");
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
}

fn b64_run(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
}

/// Whether `record` has exactly the pinned PHC form (`_PASSWORD_RECORD`).
pub fn is_current_record(record: &str) -> bool {
    let Some(rest) = record.strip_prefix(PREFIX) else {
        return false;
    };
    match rest.split_once('$') {
        Some((salt, tag)) => b64_run(salt, 22) && b64_run(tag, 43),
        None => false,
    }
}

/// Hash a password into a new record.
pub fn hash_password(password: &str) -> String {
    let mut salt = [0u8; 16];
    getrandom::getrandom(&mut salt).expect("OS random source");
    let salt = SaltString::encode_b64(&salt).expect("16-byte salt");
    hasher()
        .hash_password(password.as_bytes(), &salt)
        .expect("Argon2id with static parameters")
        .to_string()
}

/// Verify a password against a stored record. Old and out-of-policy
/// records never verify.
pub fn verify_password(password: &str, record: &str) -> bool {
    if !is_current_record(record) {
        return false;
    }
    let Ok(parsed) = PasswordHash::new(record) else {
        return false;
    };
    hasher().verify_password(password.as_bytes(), &parsed).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_form() {
        let record = hash_password("correct horse");
        assert!(is_current_record(&record), "{record}");
        assert!(verify_password("correct horse", &record));
        assert!(!verify_password("wrong", &record));
    }

    #[test]
    fn rejects_old_and_out_of_policy_records() {
        // A valid tag computed with t=2 is refused before the KDF runs.
        let params = Params::new(MEMORY_KIB, 2, 1, Some(32)).unwrap();
        let weak = Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
            .hash_password(b"pw", &SaltString::encode_b64(&[7u8; 16]).unwrap())
            .unwrap()
            .to_string();
        assert!(!verify_password("pw", &weak));
        for old in [
            "pbkdf2_sha256$600000$salt$hash",
            "$argon2i$v=19$m=65536,t=3,p=1$AAAAAAAAAAAAAAAAAAAAAA$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            "$argon2id$v=19$m=65536,t=3,p=1$AAAAAAAAAAAAAAAAAAAAAA==$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            "",
        ] {
            assert!(!verify_password("pw", old), "{old}");
        }
    }

    /// A record PyNaCl wrote (`auth.hash_password("replay-admin-password-0")`).
    #[test]
    fn verifies_libsodium_record() {
        let record = include_str!("../tests/fixtures/python/password_record.txt").trim();
        assert!(is_current_record(record));
        assert!(verify_password("replay-admin-password-0", record));
        assert!(!verify_password("replay-admin-password-1", record));
    }
}
