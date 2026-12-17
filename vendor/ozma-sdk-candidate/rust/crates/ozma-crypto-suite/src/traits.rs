// SPDX-License-Identifier: MIT
//! One trait per purpose. Implementations are registered in
//! [`crate::Providers`]; callers hold `Arc<dyn Trait>` and never name a
//! concrete backend.

use std::fmt;
use std::sync::Arc;

use zeroize::Zeroizing;

use crate::error::CryptoError;
use crate::id::AlgorithmId;
use crate::providers::Providers;

/// Signature verification for one algorithm.
pub trait Verifier: Send + Sync {
    fn algorithm(&self) -> &AlgorithmId;
    /// Name of the implementation, for availability reports.
    fn provider(&self) -> &str {
        "custom"
    }
    /// Verify `signature` over `message`. Implementations must return an
    /// error, not panic, for malformed keys or signatures.
    fn verify(
        &self,
        public_key: &[u8],
        message: &[u8],
        signature: &[u8],
    ) -> Result<(), CryptoError>;
}

/// Where a signing key lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignerLocation {
    Software,
    Hsm,
    Kms,
    Tpm,
    Other(String),
}

/// A private signing key. Software keys come from a [`SignerFactory`];
/// hardware-held keys implement [`ExternalSigner`] and are wrapped in an
/// [`ExternalSignerAdapter`].
pub trait Signer: Send + Sync {
    fn algorithm(&self) -> &AlgorithmId;
    fn public_key(&self) -> &[u8];
    fn location(&self) -> SignerLocation {
        SignerLocation::Software
    }
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, CryptoError>;
}

/// Creates software signers from the registry's seed encoding.
pub trait SignerFactory: Send + Sync {
    fn algorithm(&self) -> &AlgorithmId;
    fn provider(&self) -> &str {
        "custom"
    }
    fn signer_from_seed(&self, seed: &[u8]) -> Result<Box<dyn Signer>, CryptoError>;
}

/// A signing key held outside the process (HSM, KMS, TPM). The SDK never
/// sees the private key; it asks the device to sign the exact message bytes.
pub trait ExternalSigner: Send + Sync {
    fn algorithm(&self) -> &AlgorithmId;
    /// Device-specific key reference, for example a PKCS #11 URI, a KMS key
    /// ARN or a TPM handle. Used in error messages only.
    fn key_reference(&self) -> &str;
    fn location(&self) -> SignerLocation;
    fn public_key(&self) -> &[u8];
    fn sign_external(&self, message: &[u8]) -> Result<Vec<u8>, String>;
}

/// Adapts an [`ExternalSigner`] to [`Signer`]. Every signature the device
/// returns is length-checked and verified against the configured public key
/// before it is released, so a misconfigured device or key cannot produce an
/// envelope that silently fails later.
pub struct ExternalSignerAdapter<S: ExternalSigner> {
    inner: S,
    verifier: Arc<dyn Verifier>,
    signature_len: usize,
}

impl<S: ExternalSigner> ExternalSignerAdapter<S> {
    pub fn new(inner: S, providers: &Providers) -> Result<Self, CryptoError> {
        let entry = providers
            .registry()
            .require(inner.algorithm().as_str(), crate::Purpose::Signature)?;
        let expected = entry.sizes.public_key.unwrap_or_default();
        if inner.public_key().len() != expected {
            return Err(CryptoError::InvalidLength {
                algorithm: entry.id.clone(),
                field: "public key",
                expected,
                actual: inner.public_key().len(),
            });
        }
        Ok(Self {
            signature_len: entry.sizes.signature.unwrap_or_default(),
            verifier: providers.verifier(&entry.id)?,
            inner,
        })
    }
}

impl<S: ExternalSigner> Signer for ExternalSignerAdapter<S> {
    fn algorithm(&self) -> &AlgorithmId {
        self.inner.algorithm()
    }

    fn public_key(&self) -> &[u8] {
        self.inner.public_key()
    }

    fn location(&self) -> SignerLocation {
        self.inner.location()
    }

    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let failed = |reason: String| CryptoError::ExternalSigner {
            key_reference: self.inner.key_reference().to_owned(),
            reason,
        };
        let signature = self.inner.sign_external(message).map_err(failed)?;
        if signature.len() != self.signature_len {
            return Err(failed(format!(
                "returned {} bytes, expected {}",
                signature.len(),
                self.signature_len
            )));
        }
        self.verifier
            .verify(self.inner.public_key(), message, &signature)
            .map_err(|_| {
                failed("signature does not verify under the configured public key".into())
            })?;
        Ok(signature)
    }
}

/// A generated KEM key pair in the registry's encodings.
pub struct KemKeyPair {
    pub encapsulation_key: Vec<u8>,
    pub decapsulation_key: Zeroizing<Vec<u8>>,
}

impl fmt::Debug for KemKeyPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KemKeyPair")
            .field("encapsulation_key_len", &self.encapsulation_key.len())
            .finish_non_exhaustive()
    }
}

/// Result of encapsulation.
pub struct KemEncapsulation {
    pub ciphertext: Vec<u8>,
    pub shared_secret: Zeroizing<Vec<u8>>,
}

impl fmt::Debug for KemEncapsulation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KemEncapsulation")
            .field("ciphertext_len", &self.ciphertext.len())
            .finish_non_exhaustive()
    }
}

pub trait Kem: Send + Sync {
    fn algorithm(&self) -> &AlgorithmId;
    fn provider(&self) -> &str {
        "custom"
    }
    fn generate(&self) -> Result<KemKeyPair, CryptoError>;
    fn encapsulate(&self, encapsulation_key: &[u8]) -> Result<KemEncapsulation, CryptoError>;
    fn decapsulate(
        &self,
        decapsulation_key: &[u8],
        ciphertext: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, CryptoError>;
    /// Derive the encapsulation key from a decapsulation key.
    fn encapsulation_key(&self, decapsulation_key: &[u8]) -> Result<Vec<u8>, CryptoError>;
}

/// Authenticated encryption with an explicit, caller-managed nonce. Output
/// of `seal` is `ciphertext || tag`.
pub trait Aead: Send + Sync {
    fn algorithm(&self) -> &AlgorithmId;
    fn provider(&self) -> &str {
        "custom"
    }
    fn seal(
        &self,
        key: &[u8],
        nonce: &[u8],
        aad: &[u8],
        plaintext: &[u8],
    ) -> Result<Vec<u8>, CryptoError>;
    fn open(
        &self,
        key: &[u8],
        nonce: &[u8],
        aad: &[u8],
        ciphertext: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, CryptoError>;
}

pub trait Hash: Send + Sync {
    fn algorithm(&self) -> &AlgorithmId;
    fn provider(&self) -> &str {
        "custom"
    }
    fn digest(&self, data: &[u8]) -> Vec<u8>;
}

/// Extract-then-expand key derivation.
pub trait Kdf: Send + Sync {
    fn algorithm(&self) -> &AlgorithmId;
    fn provider(&self) -> &str {
        "custom"
    }
    fn derive(
        &self,
        salt: &[u8],
        ikm: &[u8],
        info: &[u8],
        length: usize,
    ) -> Result<Zeroizing<Vec<u8>>, CryptoError>;
}

pub trait Mac: Send + Sync {
    fn algorithm(&self) -> &AlgorithmId;
    fn provider(&self) -> &str {
        "custom"
    }
    fn compute(&self, key: &[u8], data: &[u8]) -> Result<Vec<u8>, CryptoError>;
    /// Constant-time comparison against `tag`.
    fn verify(&self, key: &[u8], data: &[u8], tag: &[u8]) -> Result<(), CryptoError> {
        use subtle::ConstantTimeEq;
        let expected = self.compute(key, data)?;
        if expected.len() == tag.len() && bool::from(expected.ct_eq(tag)) {
            Ok(())
        } else {
            Err(CryptoError::MacMismatch)
        }
    }
}
