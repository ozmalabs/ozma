// SPDX-License-Identifier: AGPL-3.0-only
//! The JWT signing key and its retired predecessors.
//!
//! The current key is `auth.load_jwt_keypair`'s file (`state/controller-jwt.key`
//! or `OZMA_JWT_KEY_FILE`): an AES-256-GCM envelope (purpose `jwt-signing`),
//! or a raw 32/64-byte operator key at mode 0600; generated and wrapped when
//! missing. The Python controller keeps reading that file unchanged.
//!
//! Rotation (new): the current public key moves to `<jwt key>.ring.json`
//! with `verify_until = now + overlap` (default the 24 h token lifetime plus
//! 5 min), then a new key replaces the key file. Retired entries hold public
//! keys only. JWKS lists the current and every unexpired retired key, so
//! tokens issued before a rotation verify until they expire. Tokens the core
//! issues carry `kid` in the header; tokens without one (Python-issued) are
//! tried against each unexpired key. A crash between the two writes leaves
//! the current key listed as retired too, which is harmless (it is ignored
//! while current).
//!
//! The ring re-reads both files when they change (checked at most once a
//! second), so `ozma-keystore jwt-rotate` takes effect in a running core.
//! The private key never leaves the ring: callers get [`JwtKeyRing::sign_token`],
//! which signs only a JWS with the ring's own header.

use std::path::PathBuf;
use std::sync::{Mutex, RwLock};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ozma_crypto::keys::IdentityKeyPair;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::at_rest::{decrypt_private_key, encrypt_private_key, envelope_file_text, is_envelope, KeyPaths, MAX_KEY_FILE_BYTES, JWT_KEY_PURPOSE};
use crate::error::{rng, KeyError};
use crate::fsio::{hex, read_private, stamp, write_private, Stamp};

/// Default overlap: the controller's 24 h JWT lifetime plus 5 min skew.
pub const DEFAULT_OVERLAP_SECS: i64 = 86_400 + 300;
const MAX_RETIRED: usize = 16;

/// How the current JWT key was obtained.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JwtKeyOrigin {
    /// Decrypted from an existing envelope.
    Envelope,
    /// A raw operator-provisioned seed or secret key (mode 0600).
    Raw,
    /// Generated on first use (tokens signed by any earlier key now fail).
    Generated,
}

/// JWKS `kid`: the first 16 hex digits of SHA-256(public key) (`idp.jwks`).
pub fn kid(public_key: &[u8; 32]) -> String {
    hex(&Sha256::digest(public_key))[..16].to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct Retired {
    kid: String,
    /// base64url, unpadded.
    public_key: String,
    retired_at: i64,
    verify_until: i64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct RingFile {
    version: u32,
    retired: Vec<Retired>,
}

/// A key the ring publishes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JwtKeyInfo {
    pub kid: String,
    pub public_key: [u8; 32],
    pub current: bool,
    /// For retired keys: last second tokens signed by it verify.
    pub verify_until: Option<i64>,
}

struct RingState {
    current: IdentityKeyPair,
    origin: JwtKeyOrigin,
    retired: Vec<(Retired, [u8; 32])>,
    stamps: (Option<Stamp>, Option<Stamp>),
}

pub struct JwtKeyRing {
    paths: KeyPaths,
    overlap_secs: i64,
    state: RwLock<RingState>,
    last_check: Mutex<Instant>,
}

impl std::fmt::Debug for JwtKeyRing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JwtKeyRing").field("jwt_key", &self.paths.jwt_key).finish_non_exhaustive()
    }
}

fn keypair_from_secret(secret: &[u8], path: &std::path::Path) -> Result<IdentityKeyPair, KeyError> {
    match secret.len() {
        32 => Ok(IdentityKeyPair::from_seed(secret.try_into().expect("32 bytes"))),
        64 => IdentityKeyPair::from_private_bytes(secret).map_err(|e| KeyError::Invalid(format!("{}: {e:?}", path.display()))),
        _ => Err(KeyError::Invalid(format!(
            "{} must contain a 32-byte Ed25519 seed or 64-byte secret key",
            path.display()
        ))),
    }
}

/// `auth.load_jwt_keypair`.
fn load_current(paths: &KeyPaths) -> Result<(IdentityKeyPair, JwtKeyOrigin), KeyError> {
    let path = &paths.jwt_key;
    if std::fs::symlink_metadata(path).is_ok() {
        let raw = read_private(path, MAX_KEY_FILE_BYTES)?;
        let parsed: Option<Value> = std::str::from_utf8(&raw).ok().and_then(|s| serde_json::from_str(s).ok());
        if let Some(v) = &parsed {
            if is_envelope(v) {
                let master = paths.load_master_key(false)?;
                let secret = decrypt_private_key(v, JWT_KEY_PURPOSE, &master)?;
                return Ok((keypair_from_secret(&secret, path)?, JwtKeyOrigin::Envelope));
            }
            if v.is_object() {
                return Err(KeyError::Invalid(format!("{} contains an unrecognised key envelope", path.display())));
            }
        }
        return Ok((keypair_from_secret(&raw, path)?, JwtKeyOrigin::Raw));
    }
    let pair = write_new_key(paths, true)?;
    tracing::warn!(path = %path.display(), "generated new controller JWT signing key; JWTs signed with any previous key are now invalid");
    Ok((pair, JwtKeyOrigin::Generated))
}

fn write_new_key(paths: &KeyPaths, create_master: bool) -> Result<IdentityKeyPair, KeyError> {
    let master = paths.load_master_key(create_master)?;
    let mut seed = Zeroizing::new([0u8; 32]);
    rng(&mut *seed)?;
    let envelope = encrypt_private_key(&*seed, JWT_KEY_PURPOSE, &master)?;
    write_private(&paths.jwt_key, envelope_file_text(&envelope)?.as_bytes())?;
    Ok(IdentityKeyPair::from_seed(&seed))
}

fn ring_path(paths: &KeyPaths) -> PathBuf {
    paths.jwt_ring()
}

fn load_ring(paths: &KeyPaths) -> Result<RingFile, KeyError> {
    match read_private(&ring_path(paths), 1 << 20) {
        Ok(raw) => serde_json::from_slice(&raw).map_err(|e| KeyError::Invalid(format!("{}: {e}", ring_path(paths).display()))),
        Err(KeyError::Missing(_)) => Ok(RingFile { version: 1, retired: Vec::new() }),
        Err(e) => Err(e),
    }
}

fn decode_pub(s: &str) -> Option<[u8; 32]> {
    URL_SAFE_NO_PAD.decode(s).ok()?.try_into().ok()
}

fn load_state(paths: &KeyPaths) -> Result<RingState, KeyError> {
    let stamps = (stamp(&paths.jwt_key), stamp(&ring_path(paths)));
    let (current, origin) = load_current(paths)?;
    let current_kid = kid(&current.public_key());
    let ring = load_ring(paths)?;
    let mut retired = Vec::new();
    for r in ring.retired {
        let Some(pk) = decode_pub(&r.public_key) else {
            return Err(KeyError::Invalid(format!("retired JWT key {} is not a 32-byte base64url key", r.kid)));
        };
        if kid(&pk) != r.kid {
            return Err(KeyError::Invalid(format!("retired JWT key {} does not match its kid", r.kid)));
        }
        if r.kid != current_kid {
            retired.push((r, pk));
        }
    }
    Ok(RingState {
        current,
        origin,
        retired,
        stamps,
    })
}

impl JwtKeyRing {
    /// Load (or, when the key file does not exist, generate) the JWT key.
    pub fn open(paths: &KeyPaths) -> Result<Self, KeyError> {
        Self::with_overlap(paths, DEFAULT_OVERLAP_SECS)
    }

    pub fn with_overlap(paths: &KeyPaths, overlap_secs: i64) -> Result<Self, KeyError> {
        Ok(Self {
            state: RwLock::new(load_state(paths)?),
            paths: paths.clone(),
            overlap_secs,
            last_check: Mutex::new(Instant::now()),
        })
    }

    pub fn origin(&self) -> JwtKeyOrigin {
        self.state.read().unwrap().origin
    }

    pub fn current_public_key(&self) -> [u8; 32] {
        self.state.read().unwrap().current.public_key()
    }

    pub fn current_kid(&self) -> String {
        kid(&self.current_public_key())
    }

    /// Re-read the key files if they changed since the last load (at most
    /// once a second unless `force`). A failed reload keeps the loaded keys.
    pub fn refresh(&self, force: bool) -> bool {
        {
            let mut last = self.last_check.lock().unwrap();
            if !force && last.elapsed() < Duration::from_secs(1) {
                return false;
            }
            *last = Instant::now();
        }
        let now_stamps = (stamp(&self.paths.jwt_key), stamp(&ring_path(&self.paths)));
        if self.state.read().unwrap().stamps == now_stamps {
            return false;
        }
        match load_state(&self.paths) {
            Ok(s) => {
                *self.state.write().unwrap() = s;
                true
            }
            Err(e) => {
                tracing::error!(%e, "JWT key files changed but do not load; keeping the loaded keys");
                false
            }
        }
    }

    /// Sign a JWT: `payload_b64` is the unpadded base64url of a JSON object;
    /// the header is the ring's (`{"alg":"EdDSA","typ":"JWT"}`, plus `kid`
    /// when asked). Nothing else can be signed with the JWT key.
    pub fn sign_token(&self, payload_b64: &str, include_kid: bool) -> Result<String, KeyError> {
        let payload = URL_SAFE_NO_PAD
            .decode(payload_b64)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .filter(Value::is_object);
        if payload.is_none() {
            return Err(KeyError::Invalid("JWT payload must be base64url JSON object".into()));
        }
        self.refresh(false);
        let st = self.state.read().unwrap();
        let header = if include_kid {
            format!(r#"{{"alg":"EdDSA","typ":"JWT","kid":"{}"}}"#, kid(&st.current.public_key()))
        } else {
            r#"{"alg":"EdDSA","typ":"JWT"}"#.to_string()
        };
        let input = format!("{}.{payload_b64}", URL_SAFE_NO_PAD.encode(header));
        let sig = st.current.sign(input.as_bytes());
        Ok(format!("{input}.{}", URL_SAFE_NO_PAD.encode(sig)))
    }

    /// Keys a token may be verified with: the one named by `kid`, or every
    /// unexpired key (current first) for a token without one.
    pub fn verification_keys(&self, token_kid: Option<&str>, now: i64) -> Vec<[u8; 32]> {
        self.refresh(false);
        self.keys(now)
            .into_iter()
            .filter(|k| token_kid.is_none_or(|t| t == k.kid))
            .map(|k| k.public_key)
            .collect()
    }

    /// Current key first, then unexpired retired keys, newest first.
    pub fn keys(&self, now: i64) -> Vec<JwtKeyInfo> {
        let st = self.state.read().unwrap();
        let pk = st.current.public_key();
        let mut out = vec![JwtKeyInfo {
            kid: kid(&pk),
            public_key: pk,
            current: true,
            verify_until: None,
        }];
        let mut retired: Vec<_> = st.retired.iter().filter(|(r, _)| r.verify_until >= now).collect();
        retired.sort_by_key(|a| std::cmp::Reverse(a.0.retired_at));
        out.extend(retired.into_iter().map(|(r, pk)| JwtKeyInfo {
            kid: r.kid.clone(),
            public_key: *pk,
            current: false,
            verify_until: Some(r.verify_until),
        }));
        out
    }

    /// `IdentityProvider.jwks()` with every published key.
    pub fn jwks(&self, now: i64) -> Value {
        self.refresh(false);
        let keys: Vec<Value> = self
            .keys(now)
            .iter()
            .map(|k| json!({"kty": "OKP", "crv": "Ed25519", "use": "sig", "kid": k.kid, "x": URL_SAFE_NO_PAD.encode(k.public_key)}))
            .collect();
        json!({ "keys": keys })
    }

    /// Rotate: retire the current key (verifiable for the overlap), then
    /// replace the key file with a new wrapped key. Returns (old, new) kid.
    /// An operator-provisioned raw key is not rotated here (replace it).
    pub fn rotate(&self, now: i64) -> Result<(String, String), KeyError> {
        self.refresh(true);
        let mut st = self.state.write().unwrap();
        if st.origin == JwtKeyOrigin::Raw {
            return Err(KeyError::Invalid(format!(
                "{} is an operator-provisioned raw key; replace the file to rotate it",
                self.paths.jwt_key.display()
            )));
        }
        let old_pk = st.current.public_key();
        let old_kid = kid(&old_pk);
        let mut ring = load_ring(&self.paths)?;
        ring.version = 1;
        ring.retired.retain(|r| r.verify_until >= now && r.kid != old_kid);
        ring.retired.push(Retired {
            kid: old_kid.clone(),
            public_key: URL_SAFE_NO_PAD.encode(old_pk),
            retired_at: now,
            verify_until: now + self.overlap_secs,
        });
        ring.retired.sort_by_key(|a| std::cmp::Reverse(a.retired_at));
        ring.retired.truncate(MAX_RETIRED);
        let text = serde_json::to_string_pretty(&ring).map_err(|e| KeyError::Invalid(e.to_string()))?;
        write_private(&ring_path(&self.paths), text.as_bytes())?;
        let new = write_new_key(&self.paths, false)?;
        let new_kid = kid(&new.public_key());
        *st = load_state(&self.paths)?;
        tracing::info!(%old_kid, %new_kid, "rotated the JWT signing key");
        Ok((old_kid, new_kid))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn verify(ring: &JwtKeyRing, token: &str, now: i64) -> bool {
        let mut parts = token.split('.');
        let (h, p, s) = (parts.next().unwrap(), parts.next().unwrap(), parts.next().unwrap());
        let header: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(h).unwrap()).unwrap();
        let sig: [u8; 64] = URL_SAFE_NO_PAD.decode(s).unwrap().try_into().unwrap();
        ring.verification_keys(header.get("kid").and_then(Value::as_str), now)
            .iter()
            .any(|k| IdentityKeyPair::verify(format!("{h}.{p}").as_bytes(), &sig, k))
    }

    #[test]
    fn rotation_overlaps_and_then_expires() {
        let d = tempfile::tempdir().unwrap();
        let paths = KeyPaths::in_dir(&d.path().join("state"));
        let ring = JwtKeyRing::with_overlap(&paths, 100).unwrap();
        assert_eq!(ring.origin(), JwtKeyOrigin::Generated);
        let payload = URL_SAFE_NO_PAD.encode(br#"{"sub":"u","scopes":[],"exp":1}"#);
        let old_kid_tok = ring.sign_token(&payload, true).unwrap();
        let old_legacy_tok = ring.sign_token(&payload, false).unwrap();
        let (old, new) = ring.rotate(1000).unwrap();
        assert_ne!(old, new);
        assert_eq!(ring.current_kid(), new);
        let new_tok = ring.sign_token(&payload, true).unwrap();
        let jwks = ring.jwks(1050);
        let kids: Vec<&str> = jwks["keys"].as_array().unwrap().iter().map(|k| k["kid"].as_str().unwrap()).collect();
        assert_eq!(kids, vec![new.as_str(), old.as_str()], "both kids published during the overlap");
        for t in [&old_kid_tok, &old_legacy_tok, &new_tok] {
            assert!(verify(&ring, t, 1050));
        }
        // After the overlap only the new key verifies and is published.
        assert!(!verify(&ring, &old_kid_tok, 1101));
        assert!(!verify(&ring, &old_legacy_tok, 1101));
        assert!(verify(&ring, &new_tok, 1101));
        assert_eq!(ring.jwks(1101)["keys"].as_array().unwrap().len(), 1);
        // A second ring (another process) sees the same state.
        let other = JwtKeyRing::with_overlap(&paths, 100).unwrap();
        assert_eq!(other.current_kid(), new);
        assert!(verify(&other, &old_kid_tok, 1050));
        // The running ring picks up a rotation made by another process.
        let (_, newer) = other.rotate(1060).unwrap();
        assert!(ring.refresh(true));
        assert_eq!(ring.current_kid(), newer);
        assert_eq!(ring.jwks(1070)["keys"].as_array().unwrap().len(), 3);
        assert!(ring.sign_token("not json", false).is_err());
    }

    #[test]
    fn python_envelope_loads_and_bad_masters_or_modes_fail_without_regenerating() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../ozma-controller-auth/tests/fixtures/python");
        let d = tempfile::tempdir().unwrap();
        for f in ["controller-jwt.key", "controller-master.key"] {
            let dst = d.path().join(f);
            std::fs::copy(base.join("state").join(f), &dst).unwrap();
            std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let fixture: Value = serde_json::from_str(&std::fs::read_to_string(base.join("jwt.json")).unwrap()).unwrap();
        let paths = KeyPaths::in_dir(d.path());
        let ring = JwtKeyRing::open(&paths).unwrap();
        assert_eq!(ring.origin(), JwtKeyOrigin::Envelope);
        assert_eq!(hex(&ring.current_public_key()), fixture["public_key_hex"].as_str().unwrap());
        let before = std::fs::read(&paths.jwt_key).unwrap();
        write_private(&paths.default_master_path(), &[9u8; 32]).unwrap();
        assert!(matches!(JwtKeyRing::open(&paths), Err(KeyError::Decrypt(_))));
        std::fs::remove_file(paths.default_master_path()).unwrap();
        assert!(matches!(JwtKeyRing::open(&paths), Err(KeyError::MasterUnavailable(_))));
        assert!(std::fs::symlink_metadata(paths.default_master_path()).is_err(), "no master generated");
        assert_eq!(std::fs::read(&paths.jwt_key).unwrap(), before, "the key file is untouched");
        std::fs::set_permissions(&paths.jwt_key, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(JwtKeyRing::open(&paths), Err(KeyError::Unsafe(_))));
    }

    #[test]
    fn raw_operator_key_is_not_rotated() {
        let d = tempfile::tempdir().unwrap();
        let paths = KeyPaths::in_dir(d.path());
        write_private(&paths.jwt_key, &[7u8; 32]).unwrap();
        let ring = JwtKeyRing::open(&paths).unwrap();
        assert_eq!(ring.origin(), JwtKeyOrigin::Raw);
        assert!(matches!(ring.rotate(1), Err(KeyError::Invalid(_))));
    }

    #[test]
    fn crash_between_ring_and_key_write_is_harmless() {
        let d = tempfile::tempdir().unwrap();
        let paths = KeyPaths::in_dir(&d.path().join("state"));
        let ring = JwtKeyRing::open(&paths).unwrap();
        let cur = ring.current_kid();
        // Simulate: ring file written (current listed as retired), key not replaced.
        let f = RingFile {
            version: 1,
            retired: vec![Retired {
                kid: cur.clone(),
                public_key: URL_SAFE_NO_PAD.encode(ring.current_public_key()),
                retired_at: 5,
                verify_until: 10,
            }],
        };
        write_private(&paths.jwt_ring(), serde_json::to_string(&f).unwrap().as_bytes()).unwrap();
        let again = JwtKeyRing::open(&paths).unwrap();
        assert_eq!(again.current_kid(), cur);
        assert_eq!(again.keys(0).len(), 1, "the current key is not listed twice");
        assert_eq!(again.keys(100).len(), 1, "and stays current after the entry expires");
    }
}
