// SPDX-License-Identifier: MIT
//! Constructions built from other providers (composite signatures, X-Wing)
//! and small pure-Rust primitives that `aws-lc-rs` does not offer.

use std::sync::Arc;

use zeroize::Zeroizing;

use crate::error::CryptoError;
use crate::id::AlgorithmId;
use crate::message::composite_component_message;
use crate::providers::Sha3_256;
use crate::traits::{Kem, KemEncapsulation, KemKeyPair, Signer, SignerFactory, Verifier};

#[derive(Debug, Clone, Copy)]
pub(crate) struct SignatureSizes {
    pub public_key: usize,
    pub signature: usize,
    pub seed: usize,
}

fn split(bytes: &[u8], lens: impl Iterator<Item = usize>) -> Option<Vec<&[u8]>> {
    let mut out = Vec::new();
    let mut rest = bytes;
    for len in lens {
        if rest.len() < len {
            return None;
        }
        let (head, tail) = rest.split_at(len);
        out.push(head);
        rest = tail;
    }
    rest.is_empty().then_some(out)
}

/// `ozma-composite-v1`: concatenated keys and signatures, every component
/// verified over the composite-bound message.
pub(crate) struct CompositeVerifier {
    id: AlgorithmId,
    parts: Vec<(Arc<dyn Verifier>, SignatureSizes)>,
}

impl CompositeVerifier {
    pub(crate) fn new(id: AlgorithmId, parts: Vec<(Arc<dyn Verifier>, SignatureSizes)>) -> Self {
        Self { id, parts }
    }
}

impl Verifier for CompositeVerifier {
    fn algorithm(&self) -> &AlgorithmId {
        &self.id
    }

    fn provider(&self) -> &str {
        "ozma-composite-v1"
    }

    fn verify(
        &self,
        public_key: &[u8],
        message: &[u8],
        signature: &[u8],
    ) -> Result<(), CryptoError> {
        let fail = || CryptoError::VerificationFailed(self.id.clone());
        let keys = split(public_key, self.parts.iter().map(|p| p.1.public_key)).ok_or_else(fail)?;
        let sigs = split(signature, self.parts.iter().map(|p| p.1.signature)).ok_or_else(fail)?;
        let inner = composite_component_message(&self.id, message);
        let mut ok = true;
        // Verify every component even after a failure, so timing does not
        // reveal which component failed.
        for ((verifier, _), (key, sig)) in self.parts.iter().zip(keys.into_iter().zip(sigs)) {
            ok &= verifier.verify(key, &inner, sig).is_ok();
        }
        if ok {
            Ok(())
        } else {
            Err(fail())
        }
    }
}

pub(crate) struct CompositeFactory {
    id: AlgorithmId,
    parts: Vec<(Arc<dyn SignerFactory>, SignatureSizes)>,
}

impl CompositeFactory {
    pub(crate) fn new(
        id: AlgorithmId,
        parts: Vec<(Arc<dyn SignerFactory>, SignatureSizes)>,
    ) -> Self {
        Self { id, parts }
    }
}

impl SignerFactory for CompositeFactory {
    fn algorithm(&self) -> &AlgorithmId {
        &self.id
    }

    fn provider(&self) -> &str {
        "ozma-composite-v1"
    }

    fn signer_from_seed(&self, seed: &[u8]) -> Result<Box<dyn Signer>, CryptoError> {
        let seeds = split(seed, self.parts.iter().map(|p| p.1.seed))
            .ok_or_else(|| CryptoError::InvalidKey(self.id.clone()))?;
        let mut signers = Vec::new();
        let mut public_key = Vec::new();
        for ((factory, _), part_seed) in self.parts.iter().zip(seeds) {
            let signer = factory.signer_from_seed(part_seed)?;
            public_key.extend_from_slice(signer.public_key());
            signers.push(signer);
        }
        Ok(Box::new(CompositeSigner {
            id: self.id.clone(),
            signers,
            public_key,
        }))
    }
}

struct CompositeSigner {
    id: AlgorithmId,
    signers: Vec<Box<dyn Signer>>,
    public_key: Vec<u8>,
}

impl Signer for CompositeSigner {
    fn algorithm(&self) -> &AlgorithmId {
        &self.id
    }

    fn public_key(&self) -> &[u8] {
        &self.public_key
    }

    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let inner = composite_component_message(&self.id, message);
        let mut signature = Vec::new();
        for signer in &self.signers {
            signature.extend_from_slice(&signer.sign(&inner)?);
        }
        Ok(signature)
    }
}

const XWING_LABEL: &[u8; 6] = b"\\.//^\\";
const ML_KEM_768_EK: usize = 1184;
const ML_KEM_768_DK: usize = 2400;
const ML_KEM_768_CT: usize = 1088;

/// X-Wing (draft-connolly-cfrg-xwing-kem-11) over the installed ML-KEM-768
/// and X25519 providers, with the expanded decapsulation key
/// `dk_M || sk_X || pk_X`.
pub(crate) struct XWing {
    id: AlgorithmId,
    ml_kem: Arc<dyn Kem>,
    x25519: Arc<dyn Kem>,
    sha3: Sha3_256,
}

impl XWing {
    pub(crate) fn new(
        id: AlgorithmId,
        ml_kem: Arc<dyn Kem>,
        x25519: Arc<dyn Kem>,
        sha3: Sha3_256,
    ) -> Self {
        Self {
            id,
            ml_kem,
            x25519,
            sha3,
        }
    }
}

pub(crate) fn xwing_combiner(
    sha3: Sha3_256,
    ss_m: &[u8],
    ss_x: &[u8],
    ct_x: &[u8],
    pk_x: &[u8],
) -> Zeroizing<Vec<u8>> {
    let mut input = Zeroizing::new(Vec::with_capacity(32 * 4 + XWING_LABEL.len()));
    input.extend_from_slice(ss_m);
    input.extend_from_slice(ss_x);
    input.extend_from_slice(ct_x);
    input.extend_from_slice(pk_x);
    input.extend_from_slice(XWING_LABEL);
    Zeroizing::new(sha3(&input).to_vec())
}

impl Kem for XWing {
    fn algorithm(&self) -> &AlgorithmId {
        &self.id
    }

    fn provider(&self) -> &str {
        "x-wing"
    }

    fn generate(&self) -> Result<KemKeyPair, CryptoError> {
        let m = self.ml_kem.generate()?;
        let x = self.x25519.generate()?;
        let mut encapsulation_key = m.encapsulation_key;
        encapsulation_key.extend_from_slice(&x.encapsulation_key);
        let mut decapsulation_key = Zeroizing::new(m.decapsulation_key.to_vec());
        decapsulation_key.extend_from_slice(&x.decapsulation_key);
        decapsulation_key.extend_from_slice(&x.encapsulation_key);
        Ok(KemKeyPair {
            encapsulation_key,
            decapsulation_key,
        })
    }

    fn encapsulate(&self, encapsulation_key: &[u8]) -> Result<KemEncapsulation, CryptoError> {
        if encapsulation_key.len() != ML_KEM_768_EK + 32 {
            return Err(CryptoError::InvalidKey(self.id.clone()));
        }
        let (pk_m, pk_x) = encapsulation_key.split_at(ML_KEM_768_EK);
        let m = self.ml_kem.encapsulate(pk_m)?;
        let x = self.x25519.encapsulate(pk_x)?;
        let shared_secret = xwing_combiner(
            self.sha3,
            &m.shared_secret,
            &x.shared_secret,
            &x.ciphertext,
            pk_x,
        );
        let mut ciphertext = m.ciphertext;
        ciphertext.extend_from_slice(&x.ciphertext);
        Ok(KemEncapsulation {
            ciphertext,
            shared_secret,
        })
    }

    fn decapsulate(
        &self,
        decapsulation_key: &[u8],
        ciphertext: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
        if decapsulation_key.len() != ML_KEM_768_DK + 64 || ciphertext.len() != ML_KEM_768_CT + 32 {
            return Err(CryptoError::InvalidKey(self.id.clone()));
        }
        let (dk_m, rest) = decapsulation_key.split_at(ML_KEM_768_DK);
        let (sk_x, pk_x) = rest.split_at(32);
        if self.x25519.encapsulation_key(sk_x)? != pk_x {
            return Err(CryptoError::InvalidKey(self.id.clone()));
        }
        let (ct_m, ct_x) = ciphertext.split_at(ML_KEM_768_CT);
        let ss_m = self.ml_kem.decapsulate(dk_m, ct_m)?;
        let ss_x = self.x25519.decapsulate(sk_x, ct_x)?;
        Ok(xwing_combiner(self.sha3, &ss_m, &ss_x, ct_x, pk_x))
    }

    fn encapsulation_key(&self, decapsulation_key: &[u8]) -> Result<Vec<u8>, CryptoError> {
        if decapsulation_key.len() != ML_KEM_768_DK + 64 {
            return Err(CryptoError::InvalidKey(self.id.clone()));
        }
        let mut ek = self
            .ml_kem
            .encapsulation_key(&decapsulation_key[..ML_KEM_768_DK])?;
        ek.extend_from_slice(&decapsulation_key[ML_KEM_768_DK + 32..]);
        Ok(ek)
    }
}

#[cfg(feature = "blake3")]
pub(crate) fn install_blake3(providers: &mut crate::Providers) {
    struct Blake3;
    impl crate::traits::Hash for Blake3 {
        fn algorithm(&self) -> &AlgorithmId {
            static ID: AlgorithmId = AlgorithmId::BLAKE3;
            &ID
        }
        fn provider(&self) -> &str {
            "blake3"
        }
        fn digest(&self, data: &[u8]) -> Vec<u8> {
            blake3::hash(data).as_bytes().to_vec()
        }
    }
    providers
        .register_hash(Arc::new(Blake3))
        .expect("blake3 is registered");
}

#[cfg(feature = "xchacha20poly1305")]
pub(crate) fn install_xchacha(providers: &mut crate::Providers) {
    providers
        .register_aead(Arc::new(RustCryptoAead::<
            chacha20poly1305::XChaCha20Poly1305,
        >::new(AlgorithmId::XCHACHA20_POLY1305)))
        .expect("xchacha20-poly1305 is registered");
}

/// Any RustCrypto `aead` cipher with a 32-byte key.
#[cfg(feature = "xchacha20poly1305")]
pub(crate) struct RustCryptoAead<C> {
    id: AlgorithmId,
    _cipher: std::marker::PhantomData<fn() -> C>,
}

#[cfg(feature = "xchacha20poly1305")]
impl<C> RustCryptoAead<C> {
    pub(crate) fn new(id: AlgorithmId) -> Self {
        Self {
            id,
            _cipher: std::marker::PhantomData,
        }
    }
}

#[cfg(feature = "xchacha20poly1305")]
impl<C> crate::traits::Aead for RustCryptoAead<C>
where
    C: chacha20poly1305::aead::Aead + chacha20poly1305::KeyInit,
{
    fn algorithm(&self) -> &AlgorithmId {
        &self.id
    }

    fn provider(&self) -> &str {
        "rustcrypto"
    }

    fn seal(
        &self,
        key: &[u8],
        nonce: &[u8],
        aad: &[u8],
        plaintext: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        use chacha20poly1305::aead::{generic_array::GenericArray, Payload};
        let cipher =
            C::new_from_slice(key).map_err(|_| CryptoError::InvalidKey(self.id.clone()))?;
        if nonce.len() != <C as chacha20poly1305::AeadCore>::NonceSize::to_usize() {
            return Err(CryptoError::InvalidKey(self.id.clone()));
        }
        cipher
            .encrypt(
                GenericArray::from_slice(nonce),
                Payload {
                    msg: plaintext,
                    aad,
                },
            )
            .map_err(|_| CryptoError::provider(&self.id, "encryption failed"))
    }

    fn open(
        &self,
        key: &[u8],
        nonce: &[u8],
        aad: &[u8],
        ciphertext: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
        use chacha20poly1305::aead::{generic_array::GenericArray, Payload};
        let cipher =
            C::new_from_slice(key).map_err(|_| CryptoError::InvalidKey(self.id.clone()))?;
        if nonce.len() != <C as chacha20poly1305::AeadCore>::NonceSize::to_usize() {
            return Err(CryptoError::DecryptionFailed);
        }
        cipher
            .decrypt(
                GenericArray::from_slice(nonce),
                Payload {
                    msg: ciphertext,
                    aad,
                },
            )
            .map(Zeroizing::new)
            .map_err(|_| CryptoError::DecryptionFailed)
    }
}

#[cfg(feature = "xchacha20poly1305")]
use chacha20poly1305::aead::generic_array::typenum::Unsigned;
