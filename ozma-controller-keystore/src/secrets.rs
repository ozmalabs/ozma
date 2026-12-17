// SPDX-License-Identifier: AGPL-3.0-only
//! Secret keys behind handles, and the sealed-data format (new).
//!
//! **Root.** `state/controller-keystore.key` is a key_at_rest envelope
//! (purpose `controller-keystore-root`) of 32 random bytes;
//! `state/controller-keystore.json` records its key ID. The root is
//! created once, with its metadata; when the metadata exists and the root
//! does not decrypt or is missing, opening fails (it is never replaced,
//! since data sealed under it would be lost). Re-wrap rewraps the root like
//! every other envelope; the root itself does not change.
//!
//! **Secret keys.** A secret named `n` (a capability's `secret` lease name,
//! or a core name such as `core.node-tokens`) has the key
//! `HKDF-SHA-256(salt = "ozma:controller-keystore:v1", ikm = root,
//! info = "secret\0" || n || "\0" || purpose)` with an empty purpose for
//! `secrets.open` and the caller's purpose for `secrets.derive`. The KDF and
//! AEAD come from the A6 crypto suite (`ozma-crypto-suite` providers and the
//! SDK default policy).
//!
//! **Sealed data** (`Profile::Policy`), a compact JSON string:
//!
//! ```json
//! {"v":1,"alg":"xchacha20-poly1305","kid":"<16 hex>","nonce":"<b64>","ct":"<b64>"}
//! ```
//!
//! `alg` is the policy's most preferred available AEAD when sealing; any
//! AEAD the policy allows opens. The associated data is
//! `"ozma:controller-keystore:seal:v1\0" || secret || "\0" || alg || "\0" ||
//! kid || "\0" || caller aad`, so a ciphertext cannot move between secrets,
//! algorithms or keys, and the caller can bind its own context.
//!
//! **Legacy profile** (`Profile::CameraSegmentV2`): `cameras.footage` with
//! purpose `footage` is `key_store.py`'s `derive_subkey("footage")`
//! (available only while that store is unlocked) and seals as
//! `camera_recording.py` does: ChaCha20-Poly1305, 12-byte nonce, the caller's
//! segment header as associated data, output `nonce || ct`; `key_id` is
//! `camera_recording._key_id`.

use std::sync::OnceLock;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use ozma_crypto_suite::{AlgorithmId, CryptoPolicy, Providers, Purpose};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::at_rest::{decrypt_private_key, encrypt_private_key, envelope_file_text, KeyPaths, MasterKey, MAX_KEY_FILE_BYTES, ROOT_KEY_PURPOSE};
use crate::error::{rng, KeyError};
use crate::fsio::{hex, read_private, write_private};

const KDF_SALT: &[u8] = b"ozma:controller-keystore:v1";
const SEAL_DOMAIN: &[u8] = b"ozma:controller-keystore:seal:v1\x00";
/// Largest plaintext one seal takes (the capability rpc frame is 32 KiB).
pub const MAX_SEAL_BYTES: usize = 16 * 1024;
pub const NODE_TOKEN_SECRET: &str = "core.node-tokens";
const NODE_TOKEN_LOOKUP_SECRET: &str = "core.node-token-lookup";

pub(crate) fn providers() -> &'static Providers {
    ozma_crypto_suite::default_providers()
}

pub(crate) fn policy() -> &'static CryptoPolicy {
    CryptoPolicy::sdk_default()
}

fn alg(id: &str) -> AlgorithmId {
    AlgorithmId::new(id).expect("registered id")
}

/// The policy's preferred AEAD that is implemented here.
pub fn seal_algorithm() -> &'static AlgorithmId {
    static A: OnceLock<AlgorithmId> = OnceLock::new();
    A.get_or_init(|| {
        policy()
            .preference(Purpose::Aead)
            .into_iter()
            .find(|a| providers().is_available(a.as_str()))
            .expect("the SDK default policy allows an implemented AEAD")
    })
}

/// How a secret seals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    Policy,
    CameraSegmentV2,
}

/// A secret's key. Bytes stay in this module.
pub(crate) struct SecretKey {
    pub(crate) name: String,
    key: Zeroizing<Vec<u8>>,
    pub(crate) profile: Profile,
    pub(crate) key_id: String,
}

impl SecretKey {
    pub(crate) fn camera(name: &str, key: Zeroizing<[u8; 32]>) -> Self {
        Self {
            name: name.to_string(),
            key_id: hex(&Sha256::digest(*key))[..16].to_string(),
            key: Zeroizing::new(key.to_vec()),
            profile: Profile::CameraSegmentV2,
        }
    }

    pub(crate) fn aad(&self, alg: &str, caller: &[u8]) -> Vec<u8> {
        let mut a = SEAL_DOMAIN.to_vec();
        for part in [self.name.as_bytes(), alg.as_bytes(), self.key_id.as_bytes()] {
            a.extend_from_slice(part);
            a.push(0);
        }
        a.extend_from_slice(caller);
        a
    }

    pub(crate) fn algorithm(&self) -> &str {
        match self.profile {
            Profile::Policy => seal_algorithm().as_str(),
            Profile::CameraSegmentV2 => "chacha20-poly1305",
        }
    }

    pub(crate) fn seal(&self, plaintext: &[u8], caller_aad: &[u8]) -> Result<String, KeyError> {
        if plaintext.len() > MAX_SEAL_BYTES {
            return Err(KeyError::Invalid(format!("plaintext exceeds {MAX_SEAL_BYTES} bytes")));
        }
        match self.profile {
            Profile::Policy => {
                let a = seal_algorithm();
                let n = providers().registry().get(a.as_str()).and_then(|e| e.sizes.nonce).unwrap_or(24);
                let mut nonce = vec![0u8; n];
                rng(&mut nonce)?;
                let ct = providers()
                    .seal(a, &self.key, &nonce, &self.aad(a.as_str(), caller_aad), plaintext)
                    .map_err(|e| KeyError::Invalid(e.to_string()))?;
                Ok(json!({"v": 1, "alg": a.as_str(), "kid": self.key_id, "nonce": B64.encode(&nonce), "ct": B64.encode(ct)})
                    .to_string())
            }
            Profile::CameraSegmentV2 => {
                let a = alg("chacha20-poly1305");
                let mut nonce = [0u8; 12];
                rng(&mut nonce)?;
                let ct = providers()
                    .seal(&a, &self.key, &nonce, caller_aad, plaintext)
                    .map_err(|e| KeyError::Invalid(e.to_string()))?;
                let mut out = nonce.to_vec();
                out.extend_from_slice(&ct);
                Ok(B64.encode(out))
            }
        }
    }

    pub(crate) fn unseal(&self, sealed: &str, caller_aad: &[u8]) -> Result<Zeroizing<Vec<u8>>, KeyError> {
        let fail = || KeyError::Decrypt("sealed data does not open under this secret (wrong secret, aad or tampered)".into());
        match self.profile {
            Profile::Policy => {
                let v: Value = serde_json::from_str(sealed).map_err(|_| fail())?;
                if v.get("v").and_then(Value::as_u64) != Some(1) {
                    return Err(fail());
                }
                let a = v.get("alg").and_then(Value::as_str).ok_or_else(fail)?;
                if policy().check(a, Purpose::Aead, now_secs()).is_err() {
                    return Err(KeyError::Decrypt(format!("sealed data uses {a}, which the crypto policy does not allow")));
                }
                if v.get("kid").and_then(Value::as_str) != Some(self.key_id.as_str()) {
                    return Err(fail());
                }
                let nonce = B64.decode(v.get("nonce").and_then(Value::as_str).ok_or_else(fail)?).map_err(|_| fail())?;
                let ct = B64.decode(v.get("ct").and_then(Value::as_str).ok_or_else(fail)?).map_err(|_| fail())?;
                providers().open(&alg(a), &self.key, &nonce, &self.aad(a, caller_aad), &ct).map_err(|_| fail())
            }
            Profile::CameraSegmentV2 => {
                let raw = B64.decode(sealed).map_err(|_| fail())?;
                if raw.len() < 12 + 16 {
                    return Err(fail());
                }
                providers().open(&alg("chacha20-poly1305"), &self.key, &raw[..12], caller_aad, &raw[12..]).map_err(|_| fail())
            }
        }
    }

    /// The streamed form of this key's seal (C4.2): the algorithm and the
    /// layout of the sealed bytes on the stream. `Err` for a policy
    /// algorithm with no incremental implementation here.
    pub(crate) fn stream_alg(&self) -> Result<crate::stream::StreamAlg, KeyError> {
        crate::stream::StreamAlg::parse(self.algorithm())
            .ok_or_else(|| KeyError::Invalid(format!("{} has no streamed form", self.algorithm())))
    }

    /// A fresh random nonce for [`Self::stream_aead`].
    pub(crate) fn stream_nonce(&self) -> Result<Vec<u8>, KeyError> {
        let mut nonce = vec![0u8; self.stream_alg()?.nonce_len()];
        rng(&mut nonce)?;
        Ok(nonce)
    }

    /// The incremental AEAD for one streamed message, with the same
    /// associated data as [`Self::seal`] / [`Self::unseal`]: the caller's
    /// AAD for the camera profile, the bound `aad(alg, caller)` for the
    /// policy profile. The key bytes are copied into the cipher state only.
    pub(crate) fn stream_aead(&self, alg: &str, nonce: &[u8], caller_aad: &[u8]) -> Result<crate::stream::StreamAead, KeyError> {
        let a = crate::stream::StreamAlg::parse(alg).ok_or_else(|| KeyError::Invalid(format!("{alg} has no streamed form")))?;
        match self.profile {
            Profile::Policy => crate::stream::StreamAead::new(a, &self.key, nonce, &self.aad(alg, caller_aad)),
            Profile::CameraSegmentV2 => crate::stream::StreamAead::new(a, &self.key, nonce, caller_aad),
        }
    }

    /// The layout of the sealed bytes on a stream for `nonce`: the camera
    /// profile's raw `nonce ‖ ct ‖ tag`, or the policy profile's JSON text
    /// split around the `ct` value, built by the same serializer as
    /// [`Self::seal`] so the streamed text is byte-identical to it.
    pub(crate) fn stream_format(&self, nonce: &[u8]) -> crate::stream::SealedFormat {
        match self.profile {
            Profile::CameraSegmentV2 => crate::stream::SealedFormat::NonceCt,
            Profile::Policy => {
                const MARK: &str = "@@C42-CT@@";
                let text = json!({"v": 1, "alg": self.algorithm(), "kid": self.key_id, "nonce": B64.encode(nonce), "ct": MARK}).to_string();
                let (prefix, suffix) = text.split_once(MARK).expect("marker present");
                crate::stream::SealedFormat::JsonV1 { prefix: prefix.to_string(), suffix: suffix.to_string() }
            }
        }
    }

    /// Check a streamed policy envelope's members (the text around `ct`,
    /// with `ct` empty) as [`Self::unseal`] does; returns the algorithm and
    /// the nonce.
    pub(crate) fn stream_envelope(&self, members: &str) -> Result<(String, Vec<u8>), KeyError> {
        let fail = || KeyError::Decrypt("sealed data does not open under this secret (wrong secret, aad or tampered)".into());
        let v: Value = serde_json::from_str(members).map_err(|_| fail())?;
        if v.get("v").and_then(Value::as_u64) != Some(1) || v.get("ct").and_then(Value::as_str) != Some("") {
            return Err(fail());
        }
        let a = v.get("alg").and_then(Value::as_str).ok_or_else(fail)?;
        if policy().check(a, Purpose::Aead, now_secs()).is_err() {
            return Err(KeyError::Decrypt(format!("sealed data uses {a}, which the crypto policy does not allow")));
        }
        let alg = crate::stream::StreamAlg::parse(a).ok_or_else(|| KeyError::Invalid(format!("{a} has no streamed form")))?;
        if v.get("kid").and_then(Value::as_str) != Some(self.key_id.as_str()) {
            return Err(fail());
        }
        let nonce = B64.decode(v.get("nonce").and_then(Value::as_str).ok_or_else(fail)?).map_err(|_| fail())?;
        if nonce.len() != alg.nonce_len() {
            return Err(fail());
        }
        Ok((a.to_string(), nonce))
    }

    #[cfg(test)]
    pub(crate) fn key_bytes(&self) -> &[u8] {
        &self.key
    }

    pub(crate) fn mac_hex(&self, data: &[u8]) -> Result<String, KeyError> {
        providers().mac_compute(&alg("hmac-sha256"), &self.key, data).map(|t| hex(&t)).map_err(|e| KeyError::Invalid(e.to_string()))
    }
}

pub(crate) fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// The key store root.
pub(crate) struct Root {
    key: Zeroizing<Vec<u8>>,
    pub(crate) key_id: String,
}

fn root_id(key: &[u8]) -> String {
    let mut d = b"ozma-keystore-root-id\x00".to_vec();
    d.extend_from_slice(key);
    hex(&Sha256::digest(&d))[..16].to_string()
}

impl Root {
    /// Load the root, or create it (with its metadata) when neither exists.
    pub(crate) fn open(paths: &KeyPaths, master: &MasterKey) -> Result<Self, KeyError> {
        let meta_path = paths.root_meta();
        let key_path = paths.root_key();
        let meta = match read_private(&meta_path, 4096) {
            Ok(raw) => Some(serde_json::from_slice::<Value>(&raw).map_err(|e| KeyError::Invalid(format!("{}: {e}", meta_path.display())))?),
            Err(KeyError::Missing(_)) => None,
            Err(e) => return Err(e),
        };
        let env = match read_private(&key_path, MAX_KEY_FILE_BYTES) {
            Ok(raw) => Some(serde_json::from_slice::<Value>(&raw).map_err(|e| KeyError::Invalid(format!("{}: {e}", key_path.display())))?),
            Err(KeyError::Missing(m)) if meta.is_some() => {
                return Err(KeyError::Missing(format!(
                    "{m}; the key store root was created before ({}) and is not replaced, since data sealed under it would be lost",
                    meta_path.display()
                )))
            }
            Err(KeyError::Missing(_)) => None,
            Err(e) => return Err(e),
        };
        match env {
            Some(env) => {
                let key = decrypt_private_key(&env, ROOT_KEY_PURPOSE, master)?;
                if key.len() != 32 {
                    return Err(KeyError::Invalid("key store root must be 32 bytes".into()));
                }
                let key_id = root_id(&key);
                if let Some(m) = &meta {
                    if m.get("root_key_id").and_then(Value::as_str) != Some(key_id.as_str()) {
                        return Err(KeyError::Invalid(format!("{} names a different root key", meta_path.display())));
                    }
                }
                Ok(Self { key, key_id })
            }
            None => {
                let mut key = Zeroizing::new(vec![0u8; 32]);
                rng(&mut key)?;
                let env = encrypt_private_key(&key, ROOT_KEY_PURPOSE, master)?;
                let key_id = root_id(&key);
                write_private(&key_path, envelope_file_text(&env)?.as_bytes())?;
                let meta = json!({"version": 1, "root_key_id": key_id, "created_at": now_secs()});
                write_private(&meta_path, serde_json::to_string_pretty(&meta).expect("json").as_bytes())?;
                tracing::info!(path = %key_path.display(), "created the key store root");
                Ok(Self { key, key_id })
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn key_bytes(&self) -> &[u8] {
        &self.key
    }

    pub(crate) fn secret(&self, name: &str, purpose: &str) -> Result<SecretKey, KeyError> {
        let mut info = b"secret\x00".to_vec();
        info.extend_from_slice(name.as_bytes());
        info.push(0);
        info.extend_from_slice(purpose.as_bytes());
        let key = providers()
            .derive(&alg("hkdf-sha256"), KDF_SALT, &self.key, &info, 32)
            .map_err(|e| KeyError::Invalid(e.to_string()))?;
        let mut d = b"ozma-keystore-key-id\x00".to_vec();
        d.extend_from_slice(&key);
        Ok(SecretKey {
            name: if purpose.is_empty() { name.to_string() } else { format!("{name}#{purpose}") },
            key_id: hex(&Sha256::digest(&d))[..16].to_string(),
            key,
            profile: Profile::Policy,
        })
    }
}

/// Node tokens at rest, for C2's node registry: each token sealed under
/// `core.node-tokens` with the node ID as associated data, plus a keyed
/// lookup digest so a bearer token can be found without unsealing every
/// entry. Tokens leave only through [`NodeTokenSealer::unseal`], inside the
/// core.
pub struct NodeTokenSealer {
    seal: SecretKey,
    lookup: SecretKey,
}

impl NodeTokenSealer {
    pub(crate) fn new(root: &Root) -> Result<Self, KeyError> {
        Ok(Self {
            seal: root.secret(NODE_TOKEN_SECRET, "")?,
            lookup: root.secret(NODE_TOKEN_LOOKUP_SECRET, "")?,
        })
    }

    /// Seal `token` for `node_id` (the sealed-data format above).
    pub fn seal(&self, node_id: &str, token: &str) -> Result<String, KeyError> {
        self.seal.seal(token.as_bytes(), node_id.as_bytes())
    }

    /// The token sealed for `node_id`; fails for another node's entry.
    pub fn unseal(&self, node_id: &str, sealed: &str) -> Result<Zeroizing<String>, KeyError> {
        let raw = self.seal.unseal(sealed, node_id.as_bytes())?;
        String::from_utf8(raw.to_vec()).map(Zeroizing::new).map_err(|_| KeyError::Decrypt("sealed node token is not UTF-8".into()))
    }

    /// HMAC-SHA-256 lookup digest of a token (hex); store it beside the
    /// sealed token and compare in constant time.
    pub fn lookup_digest(&self, token: &str) -> Result<String, KeyError> {
        self.lookup.mac_hex(token.as_bytes())
    }

    /// Key ID of the sealing key (changes only with the root).
    pub fn key_id(&self) -> &str {
        &self.seal.key_id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> (tempfile::TempDir, KeyPaths, Root) {
        let d = tempfile::tempdir().unwrap();
        let paths = KeyPaths::in_dir(&d.path().join("state"));
        let master = paths.load_master_key(true).unwrap();
        let r = Root::open(&paths, &master).unwrap();
        (d, paths, r)
    }

    #[test]
    fn root_is_stable_and_never_replaced() {
        let (_d, paths, r) = root();
        let master = paths.load_master_key(false).unwrap();
        assert_eq!(Root::open(&paths, &master).unwrap().key_id, r.key_id);
        std::fs::remove_file(paths.root_key()).unwrap();
        assert!(matches!(Root::open(&paths, &master), Err(KeyError::Missing(_))));
    }

    #[test]
    fn seal_binds_secret_purpose_and_aad() {
        let (_d, _p, r) = root();
        let a = r.secret("cameras.recording-backends", "").unwrap();
        let s = a.seal(b"hunter2", b"ctx").unwrap();
        assert!(s.contains(seal_algorithm().as_str()));
        assert_eq!(&*a.unseal(&s, b"ctx").unwrap(), b"hunter2");
        assert!(a.unseal(&s, b"other").is_err());
        assert!(r.secret("cameras.recording-backends", "p").unwrap().unseal(&s, b"ctx").is_err());
        assert!(r.secret("mesh-connect/wg-keys", "").unwrap().unseal(&s, b"ctx").is_err());
        let mut v: Value = serde_json::from_str(&s).unwrap();
        v["alg"] = json!("aes-256-gcm");
        assert!(a.unseal(&v.to_string(), b"ctx").is_err(), "relabelled algorithm");
        v["alg"] = json!("md5");
        assert!(a.unseal(&v.to_string(), b"ctx").is_err());
        assert!(a.seal(&vec![0u8; MAX_SEAL_BYTES + 1], b"").is_err());
    }

    #[test]
    fn node_tokens_are_bound_to_their_node() {
        let (_d, _p, r) = root();
        let n = NodeTokenSealer::new(&r).unwrap();
        let s = n.seal("node-1", "tok-abc").unwrap();
        assert_eq!(n.unseal("node-1", &s).unwrap().as_str(), "tok-abc");
        assert!(n.unseal("node-2", &s).is_err());
        assert_eq!(n.lookup_digest("tok-abc").unwrap(), n.lookup_digest("tok-abc").unwrap());
        assert_ne!(n.lookup_digest("tok-abc").unwrap(), n.lookup_digest("tok-abd").unwrap());
        assert!(!s.contains("tok-abc"));
    }

    #[test]
    fn camera_profile_matches_camera_recording() {
        let s = SecretKey::camera("cameras.footage#footage", Zeroizing::new([5u8; 32]));
        assert_eq!(s.key_id, hex(&Sha256::digest([5u8; 32]))[..16]);
        let sealed = s.seal(b"segment", b"header").unwrap();
        let raw = B64.decode(&sealed).unwrap();
        // Python: ChaCha20Poly1305(key).decrypt(nonce, ct, header)
        use chacha20poly1305::aead::{Aead, KeyInit, Payload};
        let pt = chacha20poly1305::ChaCha20Poly1305::new_from_slice(&[5u8; 32])
            .unwrap()
            .decrypt(chacha20poly1305::Nonce::from_slice(&raw[..12]), Payload { msg: &raw[12..], aad: b"header" })
            .unwrap();
        assert_eq!(pt, b"segment");
    }
}
