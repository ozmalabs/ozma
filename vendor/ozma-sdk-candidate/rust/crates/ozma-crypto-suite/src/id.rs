// SPDX-License-Identifier: MIT
//! Algorithm identifiers and the closed vocabularies of the registry.

use std::borrow::Cow;
use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::CryptoError;

/// Longest accepted algorithm ID, in bytes.
pub const MAX_ALGORITHM_ID_BYTES: usize = 64;

/// A syntactically valid algorithm ID: 1 to 64 bytes of lowercase ASCII
/// letters, digits, `-`, `.` and `+`, starting with a letter or digit.
///
/// A valid ID need not be registered: forward compatibility requires that a
/// verifier can name, and then ignore, an ID it does not know.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AlgorithmId(Cow<'static, str>);

impl AlgorithmId {
    pub const ED25519: Self = Self::from_static("ed25519");
    pub const ML_DSA_44: Self = Self::from_static("ml-dsa-44");
    pub const ML_DSA_65: Self = Self::from_static("ml-dsa-65");
    pub const ML_DSA_87: Self = Self::from_static("ml-dsa-87");
    pub const ECDSA_P256_SHA256: Self = Self::from_static("ecdsa-p256-sha256");
    pub const SLH_DSA_SHA2_128S: Self = Self::from_static("slh-dsa-sha2-128s");
    pub const ML_DSA_65_ED25519: Self = Self::from_static("ml-dsa-65+ed25519");
    pub const X25519: Self = Self::from_static("x25519");
    pub const ML_KEM_768: Self = Self::from_static("ml-kem-768");
    pub const ML_KEM_1024: Self = Self::from_static("ml-kem-1024");
    pub const X25519_ML_KEM_768: Self = Self::from_static("x25519+ml-kem-768");
    pub const XCHACHA20_POLY1305: Self = Self::from_static("xchacha20-poly1305");
    pub const CHACHA20_POLY1305: Self = Self::from_static("chacha20-poly1305");
    pub const AES_256_GCM: Self = Self::from_static("aes-256-gcm");
    pub const SHA_256: Self = Self::from_static("sha-256");
    pub const SHA_384: Self = Self::from_static("sha-384");
    pub const SHA_512: Self = Self::from_static("sha-512");
    pub const BLAKE3: Self = Self::from_static("blake3");
    pub const HKDF_SHA256: Self = Self::from_static("hkdf-sha256");
    pub const HKDF_SHA384: Self = Self::from_static("hkdf-sha384");
    pub const HMAC_SHA256: Self = Self::from_static("hmac-sha256");
    pub const ARGON2ID: Self = Self::from_static("argon2id");

    /// Wrap a compile-time constant. Callers are responsible for passing a
    /// valid ID; [`AlgorithmId::new`] validates runtime input.
    pub const fn from_static(id: &'static str) -> Self {
        Self(Cow::Borrowed(id))
    }

    pub fn new(id: impl Into<String>) -> Result<Self, CryptoError> {
        let id = id.into();
        if valid_algorithm_id(&id) {
            Ok(Self(Cow::Owned(id)))
        } else {
            Err(CryptoError::InvalidAlgorithmId(id))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

pub fn valid_algorithm_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_ALGORITHM_ID_BYTES
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes.iter().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'.' | b'+')
        })
}

impl fmt::Display for AlgorithmId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for AlgorithmId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl Serialize for AlgorithmId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for AlgorithmId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Self::new(value).map_err(serde::de::Error::custom)
    }
}

/// What an algorithm is for. A registry ID has exactly one purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Purpose {
    Signature,
    Kem,
    Aead,
    Hash,
    Kdf,
    Mac,
    PasswordHash,
}

impl Purpose {
    pub const ALL: [Purpose; 7] = [
        Self::Signature,
        Self::Kem,
        Self::Aead,
        Self::Hash,
        Self::Kdf,
        Self::Mac,
        Self::PasswordHash,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Signature => "signature",
            Self::Kem => "kem",
            Self::Aead => "aead",
            Self::Hash => "hash",
            Self::Kdf => "kdf",
            Self::Mac => "mac",
            Self::PasswordHash => "password-hash",
        }
    }

    /// Numeric codes are allocated in one block of 256 per purpose; the high
    /// byte of a code identifies its purpose.
    pub const fn code_block(self) -> u16 {
        match self {
            Self::Signature => 0x0000,
            Self::Kem => 0x0100,
            Self::Aead => 0x0200,
            Self::Hash => 0x0300,
            Self::Kdf => 0x0400,
            Self::Mac => 0x0500,
            Self::PasswordHash => 0x0600,
        }
    }
}

impl fmt::Display for Purpose {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Security class. `symmetric` covers hashes, AEADs, KDFs, MACs and password
/// hashes, which are not broken by a quantum computer at the registered sizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Class {
    Classical,
    PostQuantum,
    Hybrid,
    Symmetric,
}

/// Registry status, ordered from most to least acceptable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    Recommended,
    Allowed,
    Deprecated,
    Forbidden,
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Recommended => "recommended",
            Self::Allowed => "allowed",
            Self::Deprecated => "deprecated",
            Self::Forbidden => "forbidden",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_syntax() {
        for good in [
            "ed25519",
            "ml-dsa-65+ed25519",
            "ml-dsa-65-v1",
            "x25519+ml-kem-768",
        ] {
            assert!(AlgorithmId::new(good).is_ok(), "{good}");
        }
        for bad in ["", "Ed25519", "-x", "a b", "ml_dsa", &"a".repeat(65)] {
            assert!(
                matches!(
                    AlgorithmId::new(bad),
                    Err(CryptoError::InvalidAlgorithmId(_))
                ),
                "{bad}"
            );
        }
        assert_eq!(AlgorithmId::ED25519, AlgorithmId::new("ed25519").unwrap());
    }
}
