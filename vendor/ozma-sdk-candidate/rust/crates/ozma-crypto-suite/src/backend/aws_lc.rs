// SPDX-License-Identifier: MIT
//! `aws-lc-rs` backend: Ed25519, ECDSA P-256, ML-DSA-44/65/87, X25519,
//! ML-KEM-768/1024, AES-256-GCM, ChaCha20-Poly1305, SHA-2, HKDF and HMAC.

use std::sync::Arc;

use aws_lc_rs::signature::KeyPair as _;
use aws_lc_rs::{aead, agreement, digest, hkdf, hmac, kem, rand, signature};
use zeroize::Zeroizing;

use crate::error::CryptoError;
use crate::id::AlgorithmId;
use crate::providers::Providers;
use crate::traits::{
    Aead, Hash, Kdf, Kem, KemEncapsulation, KemKeyPair, Mac, Signer, SignerFactory, Verifier,
};

const PROVIDER: &str = "aws-lc-rs";

/// Install every `aws-lc-rs` implementation into `providers`, replacing
/// existing ones for the same IDs.
pub fn install(providers: &mut Providers) {
    let verifiers: [(AlgorithmId, &'static dyn signature::VerificationAlgorithm); 5] = [
        (AlgorithmId::ED25519, &signature::ED25519),
        (
            AlgorithmId::ECDSA_P256_SHA256,
            &signature::ECDSA_P256_SHA256_FIXED,
        ),
        (AlgorithmId::ML_DSA_44, &signature::ML_DSA_44),
        (AlgorithmId::ML_DSA_65, &signature::ML_DSA_65),
        (AlgorithmId::ML_DSA_87, &signature::ML_DSA_87),
    ];
    for (id, algorithm) in verifiers {
        providers
            .register_verifier(Arc::new(AwsVerifier { id, algorithm }))
            .expect("registered signature id");
    }
    for (id, kind) in [
        (AlgorithmId::ED25519, SignerKind::Ed25519),
        (AlgorithmId::ECDSA_P256_SHA256, SignerKind::EcdsaP256),
        (
            AlgorithmId::ML_DSA_44,
            SignerKind::MlDsa(&signature::ML_DSA_44_SIGNING, 2420),
        ),
        (
            AlgorithmId::ML_DSA_65,
            SignerKind::MlDsa(&signature::ML_DSA_65_SIGNING, 3309),
        ),
        (
            AlgorithmId::ML_DSA_87,
            SignerKind::MlDsa(&signature::ML_DSA_87_SIGNING, 4627),
        ),
    ] {
        providers
            .register_signer_factory(Arc::new(AwsSignerFactory { id, kind }))
            .expect("registered signature id");
    }
    providers.sha3_256 = Some(sha3_256);
    providers.register_kem(Arc::new(AwsX25519)).expect("x25519");
    for (id, algorithm, ek_len) in [
        (AlgorithmId::ML_KEM_768, &kem::ML_KEM_768, 1184),
        (AlgorithmId::ML_KEM_1024, &kem::ML_KEM_1024, 1568),
    ] {
        providers
            .register_kem(Arc::new(AwsMlKem {
                id,
                algorithm,
                ek_len,
            }))
            .expect("registered kem id");
    }
    for (id, algorithm) in [
        (AlgorithmId::AES_256_GCM, &aead::AES_256_GCM),
        (AlgorithmId::CHACHA20_POLY1305, &aead::CHACHA20_POLY1305),
    ] {
        providers
            .register_aead(Arc::new(AwsAead { id, algorithm }))
            .expect("registered aead id");
    }
    for (id, algorithm) in [
        (AlgorithmId::SHA_256, &digest::SHA256),
        (AlgorithmId::SHA_384, &digest::SHA384),
        (AlgorithmId::SHA_512, &digest::SHA512),
    ] {
        providers
            .register_hash(Arc::new(AwsHash { id, algorithm }))
            .expect("registered hash id");
    }
    for (id, algorithm) in [
        (AlgorithmId::HKDF_SHA256, hkdf::HKDF_SHA256),
        (AlgorithmId::HKDF_SHA384, hkdf::HKDF_SHA384),
    ] {
        providers
            .register_kdf(Arc::new(AwsHkdf { id, algorithm }))
            .expect("registered kdf id");
    }
    providers
        .register_mac(Arc::new(AwsHmac))
        .expect("hmac-sha256");
}

fn sha3_256(data: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    out.copy_from_slice(digest::digest(&digest::SHA3_256, data).as_ref());
    out
}

struct AwsVerifier {
    id: AlgorithmId,
    algorithm: &'static dyn signature::VerificationAlgorithm,
}

impl Verifier for AwsVerifier {
    fn algorithm(&self) -> &AlgorithmId {
        &self.id
    }
    fn provider(&self) -> &str {
        PROVIDER
    }
    fn verify(
        &self,
        public_key: &[u8],
        message: &[u8],
        signature: &[u8],
    ) -> Result<(), CryptoError> {
        signature::UnparsedPublicKey::new(self.algorithm, public_key)
            .verify(message, signature)
            .map_err(|_| CryptoError::VerificationFailed(self.id.clone()))
    }
}

#[derive(Clone, Copy)]
enum SignerKind {
    Ed25519,
    EcdsaP256,
    MlDsa(&'static signature::PqdsaSigningAlgorithm, usize),
}

struct AwsSignerFactory {
    id: AlgorithmId,
    kind: SignerKind,
}

enum AwsKey {
    Ed25519(signature::Ed25519KeyPair),
    Ecdsa(signature::EcdsaKeyPair),
    MlDsa(signature::PqdsaKeyPair, usize),
}

struct AwsSigner {
    id: AlgorithmId,
    key: AwsKey,
    public_key: Vec<u8>,
}

impl SignerFactory for AwsSignerFactory {
    fn algorithm(&self) -> &AlgorithmId {
        &self.id
    }
    fn provider(&self) -> &str {
        PROVIDER
    }
    fn signer_from_seed(&self, seed: &[u8]) -> Result<Box<dyn Signer>, CryptoError> {
        let rejected = |_| CryptoError::InvalidKey(self.id.clone());
        let key = match self.kind {
            SignerKind::Ed25519 => AwsKey::Ed25519(
                signature::Ed25519KeyPair::from_seed_unchecked(seed).map_err(rejected)?,
            ),
            SignerKind::EcdsaP256 => {
                let private = agreement::PrivateKey::from_private_key(&agreement::ECDH_P256, seed)
                    .map_err(rejected)?;
                let public = private
                    .compute_public_key()
                    .map_err(|_| CryptoError::InvalidKey(self.id.clone()))?;
                AwsKey::Ecdsa(
                    signature::EcdsaKeyPair::from_private_key_and_public_key(
                        &signature::ECDSA_P256_SHA256_FIXED_SIGNING,
                        seed,
                        public.as_ref(),
                    )
                    .map_err(rejected)?,
                )
            }
            SignerKind::MlDsa(algorithm, len) => AwsKey::MlDsa(
                signature::PqdsaKeyPair::from_seed(algorithm, seed).map_err(rejected)?,
                len,
            ),
        };
        let public_key = match &key {
            AwsKey::Ed25519(k) => k.public_key().as_ref().to_vec(),
            AwsKey::Ecdsa(k) => k.public_key().as_ref().to_vec(),
            AwsKey::MlDsa(k, _) => k.public_key().as_ref().to_vec(),
        };
        Ok(Box::new(AwsSigner {
            id: self.id.clone(),
            key,
            public_key,
        }))
    }
}

impl Signer for AwsSigner {
    fn algorithm(&self) -> &AlgorithmId {
        &self.id
    }
    fn public_key(&self) -> &[u8] {
        &self.public_key
    }
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let failed = |_| CryptoError::provider(&self.id, "signing failed");
        match &self.key {
            AwsKey::Ed25519(k) => Ok(k.sign(message).as_ref().to_vec()),
            AwsKey::Ecdsa(k) => Ok(k
                .sign(&rand::SystemRandom::new(), message)
                .map_err(failed)?
                .as_ref()
                .to_vec()),
            AwsKey::MlDsa(k, len) => {
                let mut signature = vec![0u8; *len];
                let written = k.sign(message, &mut signature).map_err(failed)?;
                signature.truncate(written);
                Ok(signature)
            }
        }
    }
}

struct AwsX25519;

impl AwsX25519 {
    fn agree(
        private: &agreement::PrivateKey,
        peer: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
        let shared = agreement::agree(
            private,
            agreement::UnparsedPublicKey::new(&agreement::X25519, peer),
            CryptoError::InvalidKey(AlgorithmId::X25519),
            |ss| Ok(Zeroizing::new(ss.to_vec())),
        )?;
        if shared.iter().all(|b| *b == 0) {
            return Err(CryptoError::InvalidKey(AlgorithmId::X25519));
        }
        Ok(shared)
    }
}

impl Kem for AwsX25519 {
    fn algorithm(&self) -> &AlgorithmId {
        static ID: AlgorithmId = AlgorithmId::X25519;
        &ID
    }
    fn provider(&self) -> &str {
        PROVIDER
    }
    fn generate(&self) -> Result<KemKeyPair, CryptoError> {
        let mut secret = Zeroizing::new(vec![0u8; 32]);
        rand::fill(&mut secret).map_err(|_| CryptoError::Rng)?;
        Ok(KemKeyPair {
            encapsulation_key: self.encapsulation_key(&secret)?,
            decapsulation_key: secret,
        })
    }
    fn encapsulate(&self, encapsulation_key: &[u8]) -> Result<KemEncapsulation, CryptoError> {
        let ephemeral = self.generate()?;
        let private = agreement::PrivateKey::from_private_key(
            &agreement::X25519,
            &ephemeral.decapsulation_key,
        )
        .map_err(|_| CryptoError::InvalidKey(AlgorithmId::X25519))?;
        Ok(KemEncapsulation {
            shared_secret: Self::agree(&private, encapsulation_key)?,
            ciphertext: ephemeral.encapsulation_key,
        })
    }
    fn decapsulate(
        &self,
        decapsulation_key: &[u8],
        ciphertext: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
        let private =
            agreement::PrivateKey::from_private_key(&agreement::X25519, decapsulation_key)
                .map_err(|_| CryptoError::InvalidKey(AlgorithmId::X25519))?;
        Self::agree(&private, ciphertext)
    }
    fn encapsulation_key(&self, decapsulation_key: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let private =
            agreement::PrivateKey::from_private_key(&agreement::X25519, decapsulation_key)
                .map_err(|_| CryptoError::InvalidKey(AlgorithmId::X25519))?;
        Ok(private
            .compute_public_key()
            .map_err(|_| CryptoError::InvalidKey(AlgorithmId::X25519))?
            .as_ref()
            .to_vec())
    }
}

struct AwsMlKem {
    id: AlgorithmId,
    algorithm: &'static kem::Algorithm<kem::AlgorithmId>,
    ek_len: usize,
}

impl Kem for AwsMlKem {
    fn algorithm(&self) -> &AlgorithmId {
        &self.id
    }
    fn provider(&self) -> &str {
        PROVIDER
    }
    fn generate(&self) -> Result<KemKeyPair, CryptoError> {
        let failed = |_| CryptoError::provider(&self.id, "key generation failed");
        let dk = kem::DecapsulationKey::generate(self.algorithm).map_err(failed)?;
        let ek = dk.encapsulation_key().map_err(failed)?;
        Ok(KemKeyPair {
            encapsulation_key: ek.key_bytes().map_err(failed)?.as_ref().to_vec(),
            decapsulation_key: Zeroizing::new(dk.key_bytes().map_err(failed)?.as_ref().to_vec()),
        })
    }
    fn encapsulate(&self, encapsulation_key: &[u8]) -> Result<KemEncapsulation, CryptoError> {
        let ek = kem::EncapsulationKey::new(self.algorithm, encapsulation_key)
            .map_err(|_| CryptoError::InvalidKey(self.id.clone()))?;
        let (ciphertext, shared) = ek
            .encapsulate()
            .map_err(|_| CryptoError::provider(&self.id, "encapsulation failed"))?;
        Ok(KemEncapsulation {
            ciphertext: ciphertext.as_ref().to_vec(),
            shared_secret: Zeroizing::new(shared.as_ref().to_vec()),
        })
    }
    fn decapsulate(
        &self,
        decapsulation_key: &[u8],
        ciphertext: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
        let dk = kem::DecapsulationKey::new(self.algorithm, decapsulation_key)
            .map_err(|_| CryptoError::InvalidKey(self.id.clone()))?;
        let shared = dk
            .decapsulate(kem::Ciphertext::from(ciphertext))
            .map_err(|_| CryptoError::InvalidKey(self.id.clone()))?;
        Ok(Zeroizing::new(shared.as_ref().to_vec()))
    }
    /// The FIPS 203 decapsulation key is `dk_PKE || ek || H(ek) || z`;
    /// aws-lc-rs cannot export `ek` from an imported key, so it is sliced out
    /// and checked against `H(ek)` (the FIPS 203 section 7.3 hash check).
    fn encapsulation_key(&self, decapsulation_key: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let rejected = || CryptoError::InvalidKey(self.id.clone());
        let ek_len = self.ek_len;
        if decapsulation_key.len() != 2 * ek_len + 32 {
            return Err(rejected());
        }
        let start = ek_len - 32;
        let ek = &decapsulation_key[start..start + ek_len];
        let hash = &decapsulation_key[start + ek_len..start + ek_len + 32];
        if digest::digest(&digest::SHA3_256, ek).as_ref() != hash {
            return Err(rejected());
        }
        Ok(ek.to_vec())
    }
}

struct AwsAead {
    id: AlgorithmId,
    algorithm: &'static aead::Algorithm,
}

impl AwsAead {
    fn key(&self, key: &[u8]) -> Result<aead::LessSafeKey, CryptoError> {
        aead::UnboundKey::new(self.algorithm, key)
            .map(aead::LessSafeKey::new)
            .map_err(|_| CryptoError::InvalidKey(self.id.clone()))
    }
}

impl Aead for AwsAead {
    fn algorithm(&self) -> &AlgorithmId {
        &self.id
    }
    fn provider(&self) -> &str {
        PROVIDER
    }
    fn seal(
        &self,
        key: &[u8],
        nonce: &[u8],
        aad: &[u8],
        plaintext: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        let nonce = aead::Nonce::try_assume_unique_for_key(nonce)
            .map_err(|_| CryptoError::InvalidKey(self.id.clone()))?;
        let mut buffer = plaintext.to_vec();
        self.key(key)?
            .seal_in_place_append_tag(nonce, aead::Aad::from(aad), &mut buffer)
            .map_err(|_| CryptoError::provider(&self.id, "encryption failed"))?;
        Ok(buffer)
    }
    fn open(
        &self,
        key: &[u8],
        nonce: &[u8],
        aad: &[u8],
        ciphertext: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
        let nonce = aead::Nonce::try_assume_unique_for_key(nonce)
            .map_err(|_| CryptoError::DecryptionFailed)?;
        let mut buffer = Zeroizing::new(ciphertext.to_vec());
        let len = self
            .key(key)?
            .open_in_place(nonce, aead::Aad::from(aad), &mut buffer)
            .map_err(|_| CryptoError::DecryptionFailed)?
            .len();
        buffer.truncate(len);
        Ok(buffer)
    }
}

struct AwsHash {
    id: AlgorithmId,
    algorithm: &'static digest::Algorithm,
}

impl Hash for AwsHash {
    fn algorithm(&self) -> &AlgorithmId {
        &self.id
    }
    fn provider(&self) -> &str {
        PROVIDER
    }
    fn digest(&self, data: &[u8]) -> Vec<u8> {
        digest::digest(self.algorithm, data).as_ref().to_vec()
    }
}

struct AwsHkdf {
    id: AlgorithmId,
    algorithm: hkdf::Algorithm,
}

struct Len(usize);

impl hkdf::KeyType for Len {
    fn len(&self) -> usize {
        self.0
    }
}

impl Kdf for AwsHkdf {
    fn algorithm(&self) -> &AlgorithmId {
        &self.id
    }
    fn provider(&self) -> &str {
        PROVIDER
    }
    fn derive(
        &self,
        salt: &[u8],
        ikm: &[u8],
        info: &[u8],
        length: usize,
    ) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
        let prk = hkdf::Salt::new(self.algorithm, salt).extract(ikm);
        let info = [info];
        let okm = prk
            .expand(&info, Len(length))
            .map_err(|_| CryptoError::OutputTooLong(self.id.clone()))?;
        let mut out = Zeroizing::new(vec![0u8; length]);
        okm.fill(&mut out)
            .map_err(|_| CryptoError::OutputTooLong(self.id.clone()))?;
        Ok(out)
    }
}

struct AwsHmac;

impl Mac for AwsHmac {
    fn algorithm(&self) -> &AlgorithmId {
        static ID: AlgorithmId = AlgorithmId::HMAC_SHA256;
        &ID
    }
    fn provider(&self) -> &str {
        PROVIDER
    }
    fn compute(&self, key: &[u8], data: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let key = hmac::Key::new(hmac::HMAC_SHA256, key);
        Ok(hmac::sign(&key, data).as_ref().to_vec())
    }
    fn verify(&self, key: &[u8], data: &[u8], tag: &[u8]) -> Result<(), CryptoError> {
        let key = hmac::Key::new(hmac::HMAC_SHA256, key);
        hmac::verify(&key, data, tag).map_err(|_| CryptoError::MacMismatch)
    }
}
