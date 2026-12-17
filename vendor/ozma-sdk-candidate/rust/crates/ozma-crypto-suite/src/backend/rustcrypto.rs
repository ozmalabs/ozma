// SPDX-License-Identifier: MIT
//! Pure-Rust backend from RustCrypto and dalek crates: Ed25519, ECDSA P-256,
//! ML-DSA-44/65/87, X25519, ML-KEM-768/1024, ChaCha20-Poly1305,
//! XChaCha20-Poly1305, AES-256-GCM, SHA-2, BLAKE3, HKDF and HMAC.
//!
//! ML-DSA signing here uses the deterministic FIPS 204 variant; aws-lc-rs
//! uses the hedged variant. Both produce standard signatures.

use std::sync::Arc;

use zeroize::Zeroizing;

use crate::backend::generic::RustCryptoAead;
use crate::error::CryptoError;
use crate::id::AlgorithmId;
use crate::providers::Providers;
use crate::traits::{
    Hash, Kdf, Kem, KemEncapsulation, KemKeyPair, Mac, Signer, SignerFactory, Verifier,
};

const PROVIDER: &str = "rustcrypto";

pub fn install(providers: &mut Providers) {
    let reg = |p: &mut Providers, v: Arc<dyn Verifier>, f: Arc<dyn SignerFactory>| {
        p.register_verifier(v).expect("registered signature id");
        p.register_signer_factory(f)
            .expect("registered signature id");
    };
    reg(providers, Arc::new(Ed25519), Arc::new(Ed25519));
    reg(providers, Arc::new(EcdsaP256), Arc::new(EcdsaP256));
    reg(
        providers,
        Arc::new(MlDsa::<ml_dsa::MlDsa44>::new(AlgorithmId::ML_DSA_44)),
        Arc::new(MlDsa::<ml_dsa::MlDsa44>::new(AlgorithmId::ML_DSA_44)),
    );
    reg(
        providers,
        Arc::new(MlDsa::<ml_dsa::MlDsa65>::new(AlgorithmId::ML_DSA_65)),
        Arc::new(MlDsa::<ml_dsa::MlDsa65>::new(AlgorithmId::ML_DSA_65)),
    );
    reg(
        providers,
        Arc::new(MlDsa::<ml_dsa::MlDsa87>::new(AlgorithmId::ML_DSA_87)),
        Arc::new(MlDsa::<ml_dsa::MlDsa87>::new(AlgorithmId::ML_DSA_87)),
    );
    providers.sha3_256 = Some(sha3_256);
    providers.register_kem(Arc::new(X25519)).expect("x25519");
    providers
        .register_kem(Arc::new(MlKem768))
        .expect("ml-kem-768");
    providers
        .register_kem(Arc::new(MlKem1024))
        .expect("ml-kem-1024");
    providers
        .register_aead(Arc::new(
            RustCryptoAead::<chacha20poly1305::ChaCha20Poly1305>::new(
                AlgorithmId::CHACHA20_POLY1305,
            ),
        ))
        .expect("chacha20-poly1305");
    providers
        .register_aead(Arc::new(RustCryptoAead::<
            chacha20poly1305::XChaCha20Poly1305,
        >::new(AlgorithmId::XCHACHA20_POLY1305)))
        .expect("xchacha20-poly1305");
    providers
        .register_aead(Arc::new(RustCryptoAead::<aes_gcm::Aes256Gcm>::new(
            AlgorithmId::AES_256_GCM,
        )))
        .expect("aes-256-gcm");
    providers
        .register_hash(Arc::new(Sha2::<sha2::Sha256>::new(AlgorithmId::SHA_256)))
        .expect("sha-256");
    providers
        .register_hash(Arc::new(Sha2::<sha2::Sha384>::new(AlgorithmId::SHA_384)))
        .expect("sha-384");
    providers
        .register_hash(Arc::new(Sha2::<sha2::Sha512>::new(AlgorithmId::SHA_512)))
        .expect("sha-512");
    providers
        .register_kdf(Arc::new(Hkdf {
            id: AlgorithmId::HKDF_SHA256,
            hash: HkdfHash::Sha256,
        }))
        .expect("hkdf-sha256");
    providers
        .register_kdf(Arc::new(Hkdf {
            id: AlgorithmId::HKDF_SHA384,
            hash: HkdfHash::Sha384,
        }))
        .expect("hkdf-sha384");
    providers
        .register_mac(Arc::new(HmacSha256))
        .expect("hmac-sha256");
}

fn random<const N: usize>() -> Result<Zeroizing<[u8; N]>, CryptoError> {
    let mut out = Zeroizing::new([0u8; N]);
    getrandom::getrandom(out.as_mut()).map_err(|_| CryptoError::Rng)?;
    Ok(out)
}

fn sha3_256(data: &[u8]) -> [u8; 32] {
    use sha3::Digest;
    sha3::Sha3_256::digest(data).into()
}

struct Ed25519;

impl Verifier for Ed25519 {
    fn algorithm(&self) -> &AlgorithmId {
        static ID: AlgorithmId = AlgorithmId::ED25519;
        &ID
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
        use ed25519_dalek::Verifier as _;
        let fail = || CryptoError::VerificationFailed(AlgorithmId::ED25519);
        let key = <[u8; 32]>::try_from(public_key).map_err(|_| fail())?;
        let key = ed25519_dalek::VerifyingKey::from_bytes(&key).map_err(|_| fail())?;
        let signature = ed25519_dalek::Signature::from_slice(signature).map_err(|_| fail())?;
        key.verify(message, &signature).map_err(|_| fail())
    }
}

impl SignerFactory for Ed25519 {
    fn algorithm(&self) -> &AlgorithmId {
        static ID: AlgorithmId = AlgorithmId::ED25519;
        &ID
    }
    fn provider(&self) -> &str {
        PROVIDER
    }
    fn signer_from_seed(&self, seed: &[u8]) -> Result<Box<dyn Signer>, CryptoError> {
        let seed = <[u8; 32]>::try_from(seed)
            .map_err(|_| CryptoError::InvalidKey(AlgorithmId::ED25519))?;
        let key = ed25519_dalek::SigningKey::from_bytes(&seed);
        Ok(Box::new(Ed25519Signer {
            public_key: key.verifying_key().to_bytes().to_vec(),
            key,
        }))
    }
}

struct Ed25519Signer {
    key: ed25519_dalek::SigningKey,
    public_key: Vec<u8>,
}

impl Signer for Ed25519Signer {
    fn algorithm(&self) -> &AlgorithmId {
        static ID: AlgorithmId = AlgorithmId::ED25519;
        &ID
    }
    fn public_key(&self) -> &[u8] {
        &self.public_key
    }
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, CryptoError> {
        use ed25519_dalek::Signer as _;
        Ok(self.key.sign(message).to_bytes().to_vec())
    }
}

struct EcdsaP256;

impl Verifier for EcdsaP256 {
    fn algorithm(&self) -> &AlgorithmId {
        static ID: AlgorithmId = AlgorithmId::ECDSA_P256_SHA256;
        &ID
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
        use p256::ecdsa::signature::Verifier as _;
        let fail = || CryptoError::VerificationFailed(AlgorithmId::ECDSA_P256_SHA256);
        if public_key.first() != Some(&4) {
            return Err(fail());
        }
        let key = p256::ecdsa::VerifyingKey::from_sec1_bytes(public_key).map_err(|_| fail())?;
        let signature = p256::ecdsa::Signature::from_slice(signature).map_err(|_| fail())?;
        key.verify(message, &signature).map_err(|_| fail())
    }
}

impl SignerFactory for EcdsaP256 {
    fn algorithm(&self) -> &AlgorithmId {
        static ID: AlgorithmId = AlgorithmId::ECDSA_P256_SHA256;
        &ID
    }
    fn provider(&self) -> &str {
        PROVIDER
    }
    fn signer_from_seed(&self, seed: &[u8]) -> Result<Box<dyn Signer>, CryptoError> {
        let key = p256::ecdsa::SigningKey::from_slice(seed)
            .map_err(|_| CryptoError::InvalidKey(AlgorithmId::ECDSA_P256_SHA256))?;
        let public_key = key
            .verifying_key()
            .to_encoded_point(false)
            .as_bytes()
            .to_vec();
        Ok(Box::new(EcdsaSigner { key, public_key }))
    }
}

struct EcdsaSigner {
    key: p256::ecdsa::SigningKey,
    public_key: Vec<u8>,
}

impl Signer for EcdsaSigner {
    fn algorithm(&self) -> &AlgorithmId {
        static ID: AlgorithmId = AlgorithmId::ECDSA_P256_SHA256;
        &ID
    }
    fn public_key(&self) -> &[u8] {
        &self.public_key
    }
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, CryptoError> {
        use p256::ecdsa::signature::Signer as _;
        let signature: p256::ecdsa::Signature = self.key.sign(message);
        Ok(signature.to_bytes().to_vec())
    }
}

struct MlDsa<P> {
    id: AlgorithmId,
    _params: std::marker::PhantomData<fn() -> P>,
}

impl<P> MlDsa<P> {
    fn new(id: AlgorithmId) -> Self {
        Self {
            id,
            _params: std::marker::PhantomData,
        }
    }
}

impl<P: ml_dsa::MlDsaParams + 'static> Verifier for MlDsa<P> {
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
        let fail = || CryptoError::VerificationFailed(self.id.clone());
        let encoded = ml_dsa::EncodedVerifyingKey::<P>::try_from(public_key).map_err(|_| fail())?;
        let key = ml_dsa::VerifyingKey::<P>::decode(&encoded);
        let signature = ml_dsa::Signature::<P>::try_from(signature).map_err(|_| fail())?;
        if key.verify_with_context(message, &[], &signature) {
            Ok(())
        } else {
            Err(fail())
        }
    }
}

impl<P: ml_dsa::MlDsaParams + 'static> SignerFactory for MlDsa<P> {
    fn algorithm(&self) -> &AlgorithmId {
        &self.id
    }
    fn provider(&self) -> &str {
        PROVIDER
    }
    fn signer_from_seed(&self, seed: &[u8]) -> Result<Box<dyn Signer>, CryptoError> {
        let seed =
            ml_dsa::Seed::try_from(seed).map_err(|_| CryptoError::InvalidKey(self.id.clone()))?;
        let key = ml_dsa::SigningKey::<P>::from_seed(&seed);
        use ml_dsa::Keypair as _;
        let public_key = key.verifying_key().encode().to_vec();
        Ok(Box::new(MlDsaSigner {
            id: self.id.clone(),
            key,
            public_key,
        }))
    }
}

struct MlDsaSigner<P: ml_dsa::MlDsaParams> {
    id: AlgorithmId,
    key: ml_dsa::SigningKey<P>,
    public_key: Vec<u8>,
}

impl<P: ml_dsa::MlDsaParams + 'static> Signer for MlDsaSigner<P> {
    fn algorithm(&self) -> &AlgorithmId {
        &self.id
    }
    fn public_key(&self) -> &[u8] {
        &self.public_key
    }
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, CryptoError> {
        use ml_dsa::Signer as _;
        let signature = self
            .key
            .try_sign(message)
            .map_err(|_| CryptoError::provider(&self.id, "signing failed"))?;
        Ok(signature.encode().to_vec())
    }
}

struct X25519;

fn x25519(secret: &[u8], public: &[u8]) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
    let secret =
        <[u8; 32]>::try_from(secret).map_err(|_| CryptoError::InvalidKey(AlgorithmId::X25519))?;
    let public =
        <[u8; 32]>::try_from(public).map_err(|_| CryptoError::InvalidKey(AlgorithmId::X25519))?;
    let shared = x25519_dalek::StaticSecret::from(secret)
        .diffie_hellman(&x25519_dalek::PublicKey::from(public));
    if !shared.was_contributory() {
        return Err(CryptoError::InvalidKey(AlgorithmId::X25519));
    }
    Ok(Zeroizing::new(shared.as_bytes().to_vec()))
}

fn x25519_public(secret: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let secret =
        <[u8; 32]>::try_from(secret).map_err(|_| CryptoError::InvalidKey(AlgorithmId::X25519))?;
    Ok(
        x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from(secret))
            .as_bytes()
            .to_vec(),
    )
}

impl Kem for X25519 {
    fn algorithm(&self) -> &AlgorithmId {
        static ID: AlgorithmId = AlgorithmId::X25519;
        &ID
    }
    fn provider(&self) -> &str {
        PROVIDER
    }
    fn generate(&self) -> Result<KemKeyPair, CryptoError> {
        let secret = random::<32>()?;
        Ok(KemKeyPair {
            encapsulation_key: x25519_public(secret.as_ref())?,
            decapsulation_key: Zeroizing::new(secret.to_vec()),
        })
    }
    fn encapsulate(&self, encapsulation_key: &[u8]) -> Result<KemEncapsulation, CryptoError> {
        let ephemeral = random::<32>()?;
        Ok(KemEncapsulation {
            shared_secret: x25519(ephemeral.as_ref(), encapsulation_key)?,
            ciphertext: x25519_public(ephemeral.as_ref())?,
        })
    }
    fn decapsulate(
        &self,
        decapsulation_key: &[u8],
        ciphertext: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
        x25519(decapsulation_key, ciphertext)
    }
    fn encapsulation_key(&self, decapsulation_key: &[u8]) -> Result<Vec<u8>, CryptoError> {
        x25519_public(decapsulation_key)
    }
}

macro_rules! ml_kem_impl {
    ($name:ident, $module:ident) => {
        struct $name;

        impl $name {
            #[allow(deprecated)]
            fn from_seed(seed: &[u8]) -> Result<(Vec<u8>, Zeroizing<Vec<u8>>), CryptoError> {
                use ml_kem::ExpandedKeyEncoding as _;
                use ml_kem::KeyExport as _;
                let seed = ml_kem::Seed::try_from(seed)
                    .map_err(|_| CryptoError::InvalidKey(Self::id()))?;
                let dk = ml_kem::$module::DecapsulationKey::from_seed(seed);
                Ok((
                    dk.encapsulation_key().to_bytes().to_vec(),
                    Zeroizing::new(dk.to_expanded_bytes().to_vec()),
                ))
            }

            fn encapsulate_derand(
                encapsulation_key: &[u8],
                m: &[u8],
            ) -> Result<KemEncapsulation, CryptoError> {
                let rejected = |_| CryptoError::InvalidKey(Self::id());
                let key = ml_kem::array::Array::try_from(encapsulation_key).map_err(rejected)?;
                let ek = ml_kem::$module::EncapsulationKey::new(&key)
                    .map_err(|_| CryptoError::InvalidKey(Self::id()))?;
                let m = ml_kem::B32::try_from(m).map_err(rejected)?;
                let (ciphertext, shared) = ek.encapsulate_deterministic(&m);
                Ok(KemEncapsulation {
                    ciphertext: ciphertext.to_vec(),
                    shared_secret: Zeroizing::new(shared.to_vec()),
                })
            }

            #[allow(deprecated)]
            fn expanded(
                decapsulation_key: &[u8],
            ) -> Result<ml_kem::$module::DecapsulationKey, CryptoError> {
                use ml_kem::ExpandedKeyEncoding as _;
                let expanded = ml_kem::array::Array::try_from(decapsulation_key)
                    .map_err(|_| CryptoError::InvalidKey(Self::id()))?;
                ml_kem::$module::DecapsulationKey::from_expanded_bytes(&expanded)
                    .map_err(|_| CryptoError::InvalidKey(Self::id()))
            }
        }

        impl Kem for $name {
            fn algorithm(&self) -> &AlgorithmId {
                static ID: AlgorithmId = $name::id();
                &ID
            }
            fn provider(&self) -> &str {
                PROVIDER
            }
            fn generate(&self) -> Result<KemKeyPair, CryptoError> {
                let seed = random::<64>()?;
                let (encapsulation_key, decapsulation_key) = Self::from_seed(seed.as_ref())?;
                Ok(KemKeyPair {
                    encapsulation_key,
                    decapsulation_key,
                })
            }
            fn encapsulate(
                &self,
                encapsulation_key: &[u8],
            ) -> Result<KemEncapsulation, CryptoError> {
                let m = random::<32>()?;
                Self::encapsulate_derand(encapsulation_key, m.as_ref())
            }
            fn decapsulate(
                &self,
                decapsulation_key: &[u8],
                ciphertext: &[u8],
            ) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
                use ml_kem::kem::Decapsulate as _;
                let shared = Self::expanded(decapsulation_key)?
                    .decapsulate_slice(ciphertext)
                    .map_err(|_| CryptoError::InvalidKey(Self::id()))?;
                Ok(Zeroizing::new(shared.to_vec()))
            }
            fn encapsulation_key(&self, decapsulation_key: &[u8]) -> Result<Vec<u8>, CryptoError> {
                use ml_kem::KeyExport as _;
                Ok(Self::expanded(decapsulation_key)?
                    .encapsulation_key()
                    .to_bytes()
                    .to_vec())
            }
        }
    };
}

ml_kem_impl!(MlKem768, ml_kem_768);
ml_kem_impl!(MlKem1024, ml_kem_1024);

impl MlKem768 {
    const fn id() -> AlgorithmId {
        AlgorithmId::ML_KEM_768
    }
}

impl MlKem1024 {
    const fn id() -> AlgorithmId {
        AlgorithmId::ML_KEM_1024
    }
}

/// FIPS 203 `ML-KEM.KeyGen_internal(d, z)` from the 64-byte seed `d || z`.
/// Returns `(encapsulation key, expanded decapsulation key)`.
pub fn ml_kem_from_seed(
    id: &AlgorithmId,
    seed: &[u8],
) -> Result<(Vec<u8>, Zeroizing<Vec<u8>>), CryptoError> {
    match id.as_str() {
        "ml-kem-768" => MlKem768::from_seed(seed),
        "ml-kem-1024" => MlKem1024::from_seed(seed),
        _ => Err(CryptoError::Unavailable(id.clone())),
    }
}

/// X-Wing `expandDecapsulationKey`: the 32-byte X-Wing seed to
/// `(encapsulation key, expanded decapsulation key dk_M || sk_X || pk_X)`.
pub fn xwing_expand_seed(seed: &[u8]) -> Result<(Vec<u8>, Zeroizing<Vec<u8>>), CryptoError> {
    use sha3::digest::{ExtendableOutput, Update, XofReader};
    if seed.len() != 32 {
        return Err(CryptoError::InvalidKey(AlgorithmId::X25519_ML_KEM_768));
    }
    let mut expanded = Zeroizing::new([0u8; 96]);
    let mut shake = sha3::Shake256::default();
    shake.update(seed);
    shake.finalize_xof().read(expanded.as_mut());
    let (pk_m, dk_m) = ml_kem_from_seed(&AlgorithmId::ML_KEM_768, &expanded[..64])?;
    let sk_x = &expanded[64..];
    let pk_x = x25519_public(sk_x)?;
    let mut ek = pk_m;
    ek.extend_from_slice(&pk_x);
    let mut dk = Zeroizing::new(dk_m.to_vec());
    dk.extend_from_slice(sk_x);
    dk.extend_from_slice(&pk_x);
    Ok((ek, dk))
}

/// X-Wing `EncapsulateDerand(pk, eseed)`, for known-answer tests only.
pub fn xwing_encapsulate_derand(
    encapsulation_key: &[u8],
    eseed: &[u8],
) -> Result<KemEncapsulation, CryptoError> {
    let id = AlgorithmId::X25519_ML_KEM_768;
    if encapsulation_key.len() != 1216 || eseed.len() != 64 {
        return Err(CryptoError::InvalidKey(id));
    }
    let (pk_m, pk_x) = encapsulation_key.split_at(1184);
    let m = MlKem768::encapsulate_derand(pk_m, &eseed[..32])?;
    let ek_x = &eseed[32..];
    let ct_x = x25519_public(ek_x)?;
    let ss_x = x25519(ek_x, pk_x)?;
    let shared_secret =
        crate::backend::generic::xwing_combiner(sha3_256, &m.shared_secret, &ss_x, &ct_x, pk_x);
    let mut ciphertext = m.ciphertext;
    ciphertext.extend_from_slice(&ct_x);
    Ok(KemEncapsulation {
        ciphertext,
        shared_secret,
    })
}

struct Sha2<D> {
    id: AlgorithmId,
    _digest: std::marker::PhantomData<fn() -> D>,
}

impl<D> Sha2<D> {
    fn new(id: AlgorithmId) -> Self {
        Self {
            id,
            _digest: std::marker::PhantomData,
        }
    }
}

impl<D: sha2::Digest + 'static> Hash for Sha2<D> {
    fn algorithm(&self) -> &AlgorithmId {
        &self.id
    }
    fn provider(&self) -> &str {
        PROVIDER
    }
    fn digest(&self, data: &[u8]) -> Vec<u8> {
        D::digest(data).to_vec()
    }
}

#[derive(Clone, Copy)]
enum HkdfHash {
    Sha256,
    Sha384,
}

struct Hkdf {
    id: AlgorithmId,
    hash: HkdfHash,
}

impl Kdf for Hkdf {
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
        let salt = (!salt.is_empty()).then_some(salt);
        let mut out = Zeroizing::new(vec![0u8; length]);
        let result = match self.hash {
            HkdfHash::Sha256 => hkdf::Hkdf::<sha2::Sha256>::new(salt, ikm).expand(info, &mut out),
            HkdfHash::Sha384 => hkdf::Hkdf::<sha2::Sha384>::new(salt, ikm).expand(info, &mut out),
        };
        result.map_err(|_| CryptoError::OutputTooLong(self.id.clone()))?;
        Ok(out)
    }
}

struct HmacSha256;

impl Mac for HmacSha256 {
    fn algorithm(&self) -> &AlgorithmId {
        static ID: AlgorithmId = AlgorithmId::HMAC_SHA256;
        &ID
    }
    fn provider(&self) -> &str {
        PROVIDER
    }
    fn compute(&self, key: &[u8], data: &[u8]) -> Result<Vec<u8>, CryptoError> {
        use hmac::Mac as _;
        let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(key)
            .map_err(|_| CryptoError::InvalidKey(AlgorithmId::HMAC_SHA256))?;
        mac.update(data);
        Ok(mac.finalize().into_bytes().to_vec())
    }
}
