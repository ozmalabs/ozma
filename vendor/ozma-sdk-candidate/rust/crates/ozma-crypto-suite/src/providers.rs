// SPDX-License-Identifier: MIT
//! Pluggable provider registry.
//!
//! [`Providers`] maps registered algorithm IDs to implementations. The
//! checked helpers ([`Providers::verify`], [`Providers::seal`], ...) validate
//! every length against the registry before calling an implementation, so a
//! provider never sees a key or signature of the wrong size.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

use zeroize::Zeroizing;

use crate::backend::generic;
use crate::error::CryptoError;
use crate::id::{AlgorithmId, Purpose};
use crate::registry::{default_registry, AlgorithmEntry, Registry};
use crate::traits::{
    Aead, Hash, Kdf, Kem, KemEncapsulation, KemKeyPair, Mac, Signer, SignerFactory, Verifier,
};

/// Whether an algorithm can be used here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Availability {
    Implemented {
        provider: String,
    },
    /// Registered, but no implementation is installed.
    Unavailable,
}

pub(crate) type Sha3_256 = fn(&[u8]) -> [u8; 32];

/// Installed implementations, keyed by registry ID.
#[derive(Clone)]
pub struct Providers {
    registry: Arc<Registry>,
    verifiers: BTreeMap<AlgorithmId, Arc<dyn Verifier>>,
    signers: BTreeMap<AlgorithmId, Arc<dyn SignerFactory>>,
    kems: BTreeMap<AlgorithmId, Arc<dyn Kem>>,
    aeads: BTreeMap<AlgorithmId, Arc<dyn Aead>>,
    hashes: BTreeMap<AlgorithmId, Arc<dyn Hash>>,
    kdfs: BTreeMap<AlgorithmId, Arc<dyn Kdf>>,
    macs: BTreeMap<AlgorithmId, Arc<dyn Mac>>,
    /// Hybrids registered explicitly; they are not rebuilt from components.
    explicit: BTreeSet<AlgorithmId>,
    pub(crate) sha3_256: Option<Sha3_256>,
}

/// Default providers over the embedded registry, built once.
pub fn default_providers() -> &'static Providers {
    static PROVIDERS: OnceLock<Providers> = OnceLock::new();
    PROVIDERS.get_or_init(|| Providers::with_defaults(Arc::new(default_registry().clone())))
}

macro_rules! register_fn {
    ($name:ident, $field:ident, $trait:ident, $purpose:expr) => {
        /// Install or replace the implementation for its algorithm. The ID
        /// must be registered with the matching purpose.
        pub fn $name(&mut self, implementation: Arc<dyn $trait>) -> Result<(), CryptoError> {
            let id = implementation.algorithm().clone();
            self.registry.require(id.as_str(), $purpose)?;
            self.$field.insert(id.clone(), implementation);
            if self.is_hybrid(&id) {
                self.explicit.insert(id);
            }
            self.rebuild_hybrids();
            Ok(())
        }
    };
}

impl Providers {
    /// No implementations: every algorithm is [`Availability::Unavailable`].
    pub fn empty(registry: Arc<Registry>) -> Self {
        Self {
            registry,
            verifiers: BTreeMap::new(),
            signers: BTreeMap::new(),
            kems: BTreeMap::new(),
            aeads: BTreeMap::new(),
            hashes: BTreeMap::new(),
            kdfs: BTreeMap::new(),
            macs: BTreeMap::new(),
            explicit: BTreeSet::new(),
            sha3_256: None,
        }
    }

    /// All backends enabled at build time. When several implement one
    /// algorithm, `aws-lc-rs` wins over `rustcrypto`.
    pub fn with_defaults(registry: Arc<Registry>) -> Self {
        #[allow(unused_mut)]
        let mut providers = Self::empty(registry);
        #[cfg(feature = "blake3")]
        generic::install_blake3(&mut providers);
        #[cfg(feature = "xchacha20poly1305")]
        generic::install_xchacha(&mut providers);
        #[cfg(feature = "rustcrypto")]
        crate::backend::rustcrypto::install(&mut providers);
        #[cfg(feature = "aws-lc-rs")]
        crate::backend::aws_lc::install(&mut providers);
        providers
    }

    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    fn is_hybrid(&self, id: &AlgorithmId) -> bool {
        self.registry
            .get(id.as_str())
            .is_some_and(|e| !e.components.is_empty())
    }

    register_fn!(register_verifier, verifiers, Verifier, Purpose::Signature);
    register_fn!(
        register_signer_factory,
        signers,
        SignerFactory,
        Purpose::Signature
    );
    register_fn!(register_kem, kems, Kem, Purpose::Kem);
    register_fn!(register_aead, aeads, Aead, Purpose::Aead);
    register_fn!(register_hash, hashes, Hash, Purpose::Hash);
    register_fn!(register_kdf, kdfs, Kdf, Purpose::Kdf);
    register_fn!(register_mac, macs, Mac, Purpose::Mac);

    /// Remove every implementation of `id`, for example to disable a
    /// backend's algorithm in one deployment.
    pub fn unregister(&mut self, id: &AlgorithmId) {
        self.verifiers.remove(id);
        self.signers.remove(id);
        self.kems.remove(id);
        self.aeads.remove(id);
        self.hashes.remove(id);
        self.kdfs.remove(id);
        self.macs.remove(id);
        self.explicit.remove(id);
        self.rebuild_hybrids();
    }

    /// Rebuild composite signatures and hybrid KEMs from their components,
    /// unless a hybrid was registered explicitly.
    pub(crate) fn rebuild_hybrids(&mut self) {
        let hybrids: Vec<AlgorithmEntry> = self
            .registry
            .entries()
            .filter(|e| !e.components.is_empty() && !self.explicit.contains(&e.id))
            .cloned()
            .collect();
        for entry in hybrids {
            match entry.construction.as_deref() {
                Some("ozma-composite-v1") => {
                    let verifiers: Option<Vec<_>> = entry
                        .components
                        .iter()
                        .map(|c| self.verifiers.get(c).cloned().map(|v| (v, self.sizes(c))))
                        .collect();
                    match verifiers {
                        Some(parts) => {
                            self.verifiers.insert(
                                entry.id.clone(),
                                Arc::new(generic::CompositeVerifier::new(entry.id.clone(), parts)),
                            );
                        }
                        None => {
                            self.verifiers.remove(&entry.id);
                        }
                    }
                    let factories: Option<Vec<_>> = entry
                        .components
                        .iter()
                        .map(|c| self.signers.get(c).cloned().map(|f| (f, self.sizes(c))))
                        .collect();
                    match factories {
                        Some(parts) => {
                            self.signers.insert(
                                entry.id.clone(),
                                Arc::new(generic::CompositeFactory::new(entry.id.clone(), parts)),
                            );
                        }
                        None => {
                            self.signers.remove(&entry.id);
                        }
                    }
                }
                Some("x-wing") => {
                    let parts = (
                        self.kems.get(&AlgorithmId::ML_KEM_768).cloned(),
                        self.kems.get(&AlgorithmId::X25519).cloned(),
                        self.sha3_256,
                    );
                    if let (Some(ml_kem), Some(x25519), Some(sha3)) = parts {
                        self.kems.insert(
                            entry.id.clone(),
                            Arc::new(generic::XWing::new(entry.id.clone(), ml_kem, x25519, sha3)),
                        );
                    } else {
                        self.kems.remove(&entry.id);
                    }
                }
                _ => {}
            }
        }
    }

    fn sizes(&self, id: &AlgorithmId) -> generic::SignatureSizes {
        let s = &self
            .registry
            .get(id.as_str())
            .expect("component registered")
            .sizes;
        generic::SignatureSizes {
            public_key: s.public_key.unwrap_or_default(),
            signature: s.signature.unwrap_or_default(),
            seed: s.seed.unwrap_or_default(),
        }
    }

    /// Whether `id` is registered and implemented here.
    pub fn availability(&self, id: &str) -> Result<Availability, CryptoError> {
        let entry = self
            .registry
            .get(id)
            .ok_or_else(|| CryptoError::UnknownAlgorithm(id.to_owned()))?;
        let provider = match entry.purpose {
            Purpose::Signature => self
                .verifiers
                .get(&entry.id)
                .map(|v| v.provider().to_owned()),
            Purpose::Kem => self.kems.get(&entry.id).map(|v| v.provider().to_owned()),
            Purpose::Aead => self.aeads.get(&entry.id).map(|v| v.provider().to_owned()),
            Purpose::Hash => self.hashes.get(&entry.id).map(|v| v.provider().to_owned()),
            Purpose::Kdf => self.kdfs.get(&entry.id).map(|v| v.provider().to_owned()),
            Purpose::Mac => self.macs.get(&entry.id).map(|v| v.provider().to_owned()),
            Purpose::PasswordHash => None,
        };
        Ok(match provider {
            Some(provider) => Availability::Implemented { provider },
            None => Availability::Unavailable,
        })
    }

    pub fn is_available(&self, id: &str) -> bool {
        matches!(self.availability(id), Ok(Availability::Implemented { .. }))
    }

    fn lookup<T: ?Sized>(
        &self,
        map: &BTreeMap<AlgorithmId, Arc<T>>,
        id: &AlgorithmId,
        purpose: Purpose,
    ) -> Result<Arc<T>, CryptoError> {
        let entry = self.registry.require(id.as_str(), purpose)?;
        map.get(&entry.id)
            .cloned()
            .ok_or_else(|| CryptoError::Unavailable(entry.id.clone()))
    }

    pub fn verifier(&self, id: &AlgorithmId) -> Result<Arc<dyn Verifier>, CryptoError> {
        self.lookup(&self.verifiers, id, Purpose::Signature)
    }
    pub fn signer_factory(&self, id: &AlgorithmId) -> Result<Arc<dyn SignerFactory>, CryptoError> {
        self.lookup(&self.signers, id, Purpose::Signature)
    }
    pub fn kem(&self, id: &AlgorithmId) -> Result<Arc<dyn Kem>, CryptoError> {
        self.lookup(&self.kems, id, Purpose::Kem)
    }
    pub fn aead(&self, id: &AlgorithmId) -> Result<Arc<dyn Aead>, CryptoError> {
        self.lookup(&self.aeads, id, Purpose::Aead)
    }
    pub fn hash(&self, id: &AlgorithmId) -> Result<Arc<dyn Hash>, CryptoError> {
        self.lookup(&self.hashes, id, Purpose::Hash)
    }
    pub fn kdf(&self, id: &AlgorithmId) -> Result<Arc<dyn Kdf>, CryptoError> {
        self.lookup(&self.kdfs, id, Purpose::Kdf)
    }
    pub fn mac(&self, id: &AlgorithmId) -> Result<Arc<dyn Mac>, CryptoError> {
        self.lookup(&self.macs, id, Purpose::Mac)
    }

    fn check(
        entry: &AlgorithmEntry,
        field: &'static str,
        expected: Option<usize>,
        actual: usize,
    ) -> Result<(), CryptoError> {
        let expected = expected.unwrap_or_default();
        if expected == actual {
            Ok(())
        } else {
            Err(CryptoError::InvalidLength {
                algorithm: entry.id.clone(),
                field,
                expected,
                actual,
            })
        }
    }

    /// Verify with registry length checks.
    pub fn verify(
        &self,
        id: &AlgorithmId,
        public_key: &[u8],
        message: &[u8],
        signature: &[u8],
    ) -> Result<(), CryptoError> {
        let entry = self.registry.require(id.as_str(), Purpose::Signature)?;
        Self::check(
            entry,
            "public key",
            entry.sizes.public_key,
            public_key.len(),
        )?;
        Self::check(entry, "signature", entry.sizes.signature, signature.len())?;
        self.verifier(id)?.verify(public_key, message, signature)
    }

    /// Software signer from the registry seed encoding.
    pub fn signer_from_seed(
        &self,
        id: &AlgorithmId,
        seed: &[u8],
    ) -> Result<Box<dyn Signer>, CryptoError> {
        let entry = self.registry.require(id.as_str(), Purpose::Signature)?;
        Self::check(entry, "seed", entry.sizes.seed, seed.len())?;
        self.signer_factory(id)?.signer_from_seed(seed)
    }

    pub fn kem_generate(&self, id: &AlgorithmId) -> Result<KemKeyPair, CryptoError> {
        self.kem(id)?.generate()
    }

    pub fn encapsulate(
        &self,
        id: &AlgorithmId,
        encapsulation_key: &[u8],
    ) -> Result<KemEncapsulation, CryptoError> {
        let entry = self.registry.require(id.as_str(), Purpose::Kem)?;
        Self::check(
            entry,
            "encapsulation key",
            entry.sizes.encapsulation_key,
            encapsulation_key.len(),
        )?;
        self.kem(id)?.encapsulate(encapsulation_key)
    }

    pub fn decapsulate(
        &self,
        id: &AlgorithmId,
        decapsulation_key: &[u8],
        ciphertext: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
        let entry = self.registry.require(id.as_str(), Purpose::Kem)?;
        Self::check(
            entry,
            "decapsulation key",
            entry.sizes.decapsulation_key,
            decapsulation_key.len(),
        )?;
        Self::check(
            entry,
            "ciphertext",
            entry.sizes.ciphertext,
            ciphertext.len(),
        )?;
        self.kem(id)?.decapsulate(decapsulation_key, ciphertext)
    }

    pub fn seal(
        &self,
        id: &AlgorithmId,
        key: &[u8],
        nonce: &[u8],
        aad: &[u8],
        plaintext: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        let entry = self.registry.require(id.as_str(), Purpose::Aead)?;
        Self::check(entry, "key", entry.sizes.key, key.len())?;
        Self::check(entry, "nonce", entry.sizes.nonce, nonce.len())?;
        self.aead(id)?.seal(key, nonce, aad, plaintext)
    }

    pub fn open(
        &self,
        id: &AlgorithmId,
        key: &[u8],
        nonce: &[u8],
        aad: &[u8],
        ciphertext: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
        let entry = self.registry.require(id.as_str(), Purpose::Aead)?;
        Self::check(entry, "key", entry.sizes.key, key.len())?;
        Self::check(entry, "nonce", entry.sizes.nonce, nonce.len())?;
        if ciphertext.len() < entry.sizes.tag.unwrap_or_default() {
            return Err(CryptoError::DecryptionFailed);
        }
        self.aead(id)?.open(key, nonce, aad, ciphertext)
    }

    pub fn digest(&self, id: &AlgorithmId, data: &[u8]) -> Result<Vec<u8>, CryptoError> {
        Ok(self.hash(id)?.digest(data))
    }

    pub fn derive(
        &self,
        id: &AlgorithmId,
        salt: &[u8],
        ikm: &[u8],
        info: &[u8],
        length: usize,
    ) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
        let entry = self.registry.require(id.as_str(), Purpose::Kdf)?;
        if length == 0 || length > entry.sizes.output_max.unwrap_or_default() {
            return Err(CryptoError::OutputTooLong(entry.id.clone()));
        }
        self.kdf(id)?.derive(salt, ikm, info, length)
    }

    pub fn mac_compute(
        &self,
        id: &AlgorithmId,
        key: &[u8],
        data: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        self.mac(id)?.compute(key, data)
    }

    pub fn mac_verify(
        &self,
        id: &AlgorithmId,
        key: &[u8],
        data: &[u8],
        tag: &[u8],
    ) -> Result<(), CryptoError> {
        self.mac(id)?.verify(key, data, tag)
    }
}

impl std::fmt::Debug for Providers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Providers")
            .field("verifiers", &self.verifiers.keys().collect::<Vec<_>>())
            .field("kems", &self.kems.keys().collect::<Vec<_>>())
            .field("aeads", &self.aeads.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}
