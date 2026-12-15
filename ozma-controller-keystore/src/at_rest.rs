// SPDX-License-Identifier: AGPL-3.0-only
//! Controller private keys at rest, compatible with `controller/key_at_rest.py`.
//!
//! Every private key is stored as its own AES-256-GCM envelope:
//!
//! ```json
//! {"version": 1, "alg": "AES-256-GCM", "kdf": "raw" | "scrypt", "purpose": "...",
//!  "salt": "<base64>", "nonce": "<base64>", "ct": "<base64>"}
//! ```
//!
//! with associated data `"ozma:controller-key-at-rest:v1\0" || purpose || "\0"
//! || kdf || "\0" || salt`, so an envelope cannot be moved between purposes.
//! The master key comes from `OZMA_CONTROLLER_KEY_PASSPHRASE_FILE` (scrypt
//! per envelope, N=2^14, r=8, p=1), `OZMA_CONTROLLER_MASTER_KEY_FILE` (raw,
//! HKDF-SHA-256 when longer than 32 bytes) or `<state>/controller-master.key`
//! (generated only when asked). Both variables set is an error.
//!
//! Master key material and decrypted envelopes stay inside this crate
//! (`pub(crate)`); see the crate documentation for the list of exposures.

use std::path::{Path, PathBuf};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use serde_json::{json, Value};
use zeroize::Zeroizing;

use crate::error::{rng, KeyError};
use crate::fsio::{ensure_private_dir, read_private, write_private};

pub const ENV_MASTER_KEY_FILE: &str = "OZMA_CONTROLLER_MASTER_KEY_FILE";
pub const ENV_PASSPHRASE_FILE: &str = "OZMA_CONTROLLER_KEY_PASSPHRASE_FILE";
pub const ENV_JWT_KEY_FILE: &str = "OZMA_JWT_KEY_FILE";
pub const MASTER_KEY_FILENAME: &str = "controller-master.key";
pub const JWT_KEY_FILENAME: &str = "controller-jwt.key";
pub const REGISTRY_FILENAME: &str = "mesh_registry.json";
/// Root of the key store's own subkeys (new; a key_at_rest envelope).
pub const ROOT_KEY_FILENAME: &str = "controller-keystore.key";
pub const ROOT_META_FILENAME: &str = "controller-keystore.json";
pub const REWRAP_JOURNAL_FILENAME: &str = "controller-keystore-rewrap.json";

pub const JWT_KEY_PURPOSE: &str = "jwt-signing";
pub const MESH_CA_KEY_PURPOSE: &str = "mesh-ca";
pub const CONTROLLER_IDENTITY_KEY_PURPOSE: &str = "mesh-controller-id";
pub const ROOT_KEY_PURPOSE: &str = "controller-keystore-root";

const ENVELOPE_VERSION: u64 = 1;
const ENVELOPE_ALG: &str = "AES-256-GCM";
const KDF_RAW: &str = "raw";
const KDF_SCRYPT: &str = "scrypt";
pub(crate) const MASTER_KEY_BYTES: usize = 32;
const MIN_PASSPHRASE_BYTES: usize = 16;
pub const MAX_KEY_FILE_BYTES: u64 = 8192;
const MAX_ENVELOPE_BYTES: usize = 16 * 1024;
const AAD_DOMAIN: &[u8] = b"ozma:controller-key-at-rest:v1\x00";

/// Where the master key material came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MasterSource {
    File,
    Passphrase,
    Generated,
}

/// Master key material: the 32-byte file key, or passphrase bytes. The
/// material never leaves the crate.
pub struct MasterKey {
    material: Zeroizing<Vec<u8>>,
    pub source: MasterSource,
}

impl std::fmt::Debug for MasterKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MasterKey").field("source", &self.source).finish_non_exhaustive()
    }
}

impl MasterKey {
    pub(crate) fn from_raw(material: Zeroizing<Vec<u8>>, source: MasterSource) -> Self {
        Self { material, source }
    }

    pub(crate) fn material(&self) -> &[u8] {
        &self.material
    }

    /// Envelopes written under this master use the passphrase KDF.
    pub fn is_passphrase(&self) -> bool {
        self.source == MasterSource::Passphrase
    }
}

/// A master key source named explicitly (re-wrap targets, tests).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MasterSpec {
    /// An operator key file (raw, HKDF when longer than 32 bytes).
    File(PathBuf),
    /// An operator passphrase file (scrypt per envelope).
    Passphrase(PathBuf),
}

impl MasterSpec {
    pub fn load(&self) -> Result<MasterKey, KeyError> {
        match self {
            MasterSpec::Passphrase(p) => load_passphrase(p),
            MasterSpec::File(p) => load_key_file(p, MasterSource::File),
        }
    }
}

/// Paths and environment for the key files, resolved like the Python
/// controller resolves them (its `DEFAULT_STATE_DIR` is
/// `<controller dir>/state`).
#[derive(Debug, Clone)]
pub struct KeyPaths {
    pub state_dir: PathBuf,
    pub jwt_key: PathBuf,
    /// `pairing.REGISTRY_PATH`: `<controller dir>/mesh_registry.json`.
    pub registry: PathBuf,
    /// `key_store.DATA_DIR`: `<controller dir>/key_data`.
    pub zk_dir: PathBuf,
    /// `OZMA_CONTROLLER_MASTER_KEY_FILE`, when set.
    pub master_key_file: Option<PathBuf>,
    /// `OZMA_CONTROLLER_KEY_PASSPHRASE_FILE`, when set.
    pub passphrase_file: Option<PathBuf>,
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty()).map(PathBuf::from)
}

impl KeyPaths {
    /// The Python controller's paths for a controller directory, with the
    /// `OZMA_*` overrides from the process environment.
    pub fn from_env(controller_dir: &Path) -> Self {
        let mut p = Self::for_controller(controller_dir);
        if let Some(j) = env_path(ENV_JWT_KEY_FILE) {
            p.jwt_key = j;
        }
        p.master_key_file = env_path(ENV_MASTER_KEY_FILE);
        p.passphrase_file = env_path(ENV_PASSPHRASE_FILE);
        p
    }

    /// The controller directory's default paths, no environment.
    pub fn for_controller(controller_dir: &Path) -> Self {
        let state_dir = controller_dir.join("state");
        Self {
            jwt_key: state_dir.join(JWT_KEY_FILENAME),
            registry: controller_dir.join(REGISTRY_FILENAME),
            zk_dir: controller_dir.join("key_data"),
            master_key_file: None,
            passphrase_file: None,
            state_dir,
        }
    }

    /// Fixed paths in one state directory, no environment (tools, fixtures);
    /// the registry and `key_data` are looked up beside it.
    pub fn in_dir(state_dir: &Path) -> Self {
        let parent = state_dir.parent().unwrap_or(Path::new("."));
        Self {
            jwt_key: state_dir.join(JWT_KEY_FILENAME),
            registry: parent.join(REGISTRY_FILENAME),
            zk_dir: parent.join("key_data"),
            master_key_file: None,
            passphrase_file: None,
            state_dir: state_dir.to_path_buf(),
        }
    }

    pub fn default_master_path(&self) -> PathBuf {
        self.state_dir.join(MASTER_KEY_FILENAME)
    }

    /// The configured master key file, or the default path.
    pub fn master_path(&self) -> PathBuf {
        self.master_key_file.clone().unwrap_or_else(|| self.default_master_path())
    }

    pub fn root_key(&self) -> PathBuf {
        self.state_dir.join(ROOT_KEY_FILENAME)
    }

    pub fn root_meta(&self) -> PathBuf {
        self.state_dir.join(ROOT_META_FILENAME)
    }

    pub fn rewrap_journal(&self) -> PathBuf {
        self.state_dir.join(REWRAP_JOURNAL_FILENAME)
    }

    /// Retired JWT verification keys, beside the JWT key file.
    pub fn jwt_ring(&self) -> PathBuf {
        crate::fsio::sibling(&self.jwt_key, ".ring.json")
    }

    /// The JWT deny-list, beside the JWT key file.
    pub fn jwt_revocations(&self) -> PathBuf {
        crate::fsio::sibling(&self.jwt_key, ".revoked.json")
    }

    /// The master spec this configuration names, if not the default path.
    pub fn configured_spec(&self) -> Result<Option<MasterSpec>, KeyError> {
        match (&self.passphrase_file, &self.master_key_file) {
            (Some(_), Some(_)) => Err(KeyError::MasterConfig(format!(
                "{ENV_MASTER_KEY_FILE} and {ENV_PASSPHRASE_FILE} are both set; configure exactly one master-key source"
            ))),
            (Some(p), None) => Ok(Some(MasterSpec::Passphrase(p.clone()))),
            (None, Some(f)) => Ok(Some(MasterSpec::File(f.clone()))),
            (None, None) => Ok(None),
        }
    }

    /// `load_master_key`: never generates a key unless `create_if_missing`
    /// and the default path is in use.
    pub fn load_master_key(&self, create_if_missing: bool) -> Result<MasterKey, KeyError> {
        match self.configured_spec()? {
            Some(MasterSpec::Passphrase(p)) => load_passphrase(&p),
            Some(MasterSpec::File(path)) => {
                if std::fs::symlink_metadata(&path).is_err() {
                    return Err(KeyError::MasterUnavailable(format!(
                        "master key file {} does not exist (set by {ENV_MASTER_KEY_FILE})",
                        path.display()
                    )));
                }
                load_key_file(&path, MasterSource::File)
            }
            None => {
                let path = self.default_master_path();
                if std::fs::symlink_metadata(&path).is_err() {
                    if !create_if_missing {
                        return Err(KeyError::MasterUnavailable(format!(
                            "master key file {} does not exist; refusing to generate a replacement key for existing ciphertext",
                            path.display()
                        )));
                    }
                    let key = generate_master_material()?;
                    if let Some(parent) = path.parent() {
                        ensure_private_dir(parent, true)?;
                    }
                    write_private(&path, &key)?;
                    tracing::info!(path = %path.display(), "generated controller master key");
                    return Ok(MasterKey::from_raw(key, MasterSource::Generated));
                }
                load_key_file(&path, MasterSource::File)
            }
        }
    }
}

pub(crate) fn generate_master_material() -> Result<Zeroizing<Vec<u8>>, KeyError> {
    let mut key = Zeroizing::new(vec![0u8; MASTER_KEY_BYTES]);
    rng(&mut key)?;
    Ok(key)
}

fn unavailable(e: KeyError) -> KeyError {
    match e {
        KeyError::Missing(m) => KeyError::MasterUnavailable(m),
        other => other,
    }
}

fn load_passphrase(p: &Path) -> Result<MasterKey, KeyError> {
    let raw = read_private(p, MAX_KEY_FILE_BYTES).map_err(unavailable)?;
    let trimmed = trim_ascii_whitespace(&raw);
    if trimmed.len() < MIN_PASSPHRASE_BYTES {
        return Err(KeyError::MasterConfig(format!(
            "passphrase file must contain at least {MIN_PASSPHRASE_BYTES} bytes"
        )));
    }
    Ok(MasterKey::from_raw(Zeroizing::new(trimmed.to_vec()), MasterSource::Passphrase))
}

fn load_key_file(path: &Path, source: MasterSource) -> Result<MasterKey, KeyError> {
    let raw = read_private(path, MAX_KEY_FILE_BYTES).map_err(unavailable)?;
    if raw.len() < MASTER_KEY_BYTES {
        return Err(KeyError::MasterConfig(format!(
            "master key file {} must contain at least {MASTER_KEY_BYTES} bytes",
            path.display()
        )));
    }
    let material = if raw.len() == MASTER_KEY_BYTES {
        raw
    } else {
        let hk = hkdf::Hkdf::<sha2::Sha256>::new(None, &raw);
        let mut out = Zeroizing::new(vec![0u8; MASTER_KEY_BYTES]);
        hk.expand(b"ozma:controller-master-key:v1", &mut out).expect("32-byte HKDF output");
        out
    };
    Ok(MasterKey::from_raw(material, source))
}

fn trim_ascii_whitespace(b: &[u8]) -> &[u8] {
    // bytes.strip(): ASCII whitespace including vertical tab.
    let ws = |c: &u8| c.is_ascii_whitespace() || *c == 0x0b;
    let start = b.iter().position(|c| !ws(c)).unwrap_or(b.len());
    let end = b.iter().rposition(|c| !ws(c)).map_or(start, |e| e + 1);
    &b[start..end]
}

fn aad(purpose: &str, kdf: &str, salt: &[u8]) -> Vec<u8> {
    let mut a = AAD_DOMAIN.to_vec();
    a.extend_from_slice(purpose.as_bytes());
    a.push(0);
    a.extend_from_slice(kdf.as_bytes());
    a.push(0);
    a.extend_from_slice(salt);
    a
}

fn scrypt_key(passphrase: &[u8], salt: &[u8]) -> Result<Zeroizing<Vec<u8>>, KeyError> {
    let params = scrypt::Params::new(14, 8, 1, 32).map_err(|e| KeyError::Decrypt(e.to_string()))?;
    let mut out = Zeroizing::new(vec![0u8; 32]);
    scrypt::scrypt(passphrase, salt, &params, &mut out).map_err(|e| KeyError::Decrypt(e.to_string()))?;
    Ok(out)
}

/// `is_envelope`.
pub fn is_envelope(v: &Value) -> bool {
    v.get("alg").and_then(Value::as_str) == Some(ENVELOPE_ALG) && v.get("version").and_then(Value::as_u64) == Some(ENVELOPE_VERSION)
}

/// `encrypt_private_key`.
pub(crate) fn encrypt_private_key(private_key: &[u8], purpose: &str, master: &MasterKey) -> Result<Value, KeyError> {
    if private_key.is_empty() || purpose.is_empty() {
        return Err(KeyError::Invalid("private key and purpose must not be empty".into()));
    }
    let (kdf, salt, key) = if master.is_passphrase() {
        let mut salt = vec![0u8; 16];
        rng(&mut salt)?;
        let key = scrypt_key(master.material(), &salt)?;
        (KDF_SCRYPT, salt, key)
    } else {
        (KDF_RAW, Vec::new(), Zeroizing::new(master.material().to_vec()))
    };
    let mut nonce = [0u8; 12];
    rng(&mut nonce)?;
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|e| KeyError::Invalid(e.to_string()))?;
    let ct = cipher
        .encrypt(Nonce::from_slice(&nonce), Payload { msg: private_key, aad: &aad(purpose, kdf, &salt) })
        .map_err(|_| KeyError::Invalid("AES-GCM encryption failed".into()))?;
    Ok(json!({
        "version": ENVELOPE_VERSION, "alg": ENVELOPE_ALG, "kdf": kdf, "purpose": purpose,
        "salt": B64.encode(&salt), "nonce": B64.encode(nonce), "ct": B64.encode(ct),
    }))
}

fn b64_field(env: &Value, name: &str) -> Result<Vec<u8>, KeyError> {
    let s = env
        .get(name)
        .and_then(Value::as_str)
        .filter(|s| s.len() as u64 <= MAX_KEY_FILE_BYTES)
        .ok_or_else(|| KeyError::Decrypt(format!("key envelope {name} is missing or oversized")))?;
    B64.decode(s).map_err(|_| KeyError::Decrypt(format!("key envelope {name} is not valid base64")))
}

/// `decrypt_private_key`: binds the envelope to `purpose`; never regenerates.
pub(crate) fn decrypt_private_key(env: &Value, purpose: &str, master: &MasterKey) -> Result<Zeroizing<Vec<u8>>, KeyError> {
    if !env.is_object() {
        return Err(KeyError::Decrypt("encrypted key envelope is not an object".into()));
    }
    // Python requires type(version) is int; JSON 1.0 is a float there.
    if !env.get("version").is_some_and(|v| v.is_u64() && v.as_u64() == Some(ENVELOPE_VERSION)) {
        return Err(KeyError::Decrypt(format!("unsupported key envelope version: {:?}", env.get("version"))));
    }
    if env.get("alg").and_then(Value::as_str) != Some(ENVELOPE_ALG) {
        return Err(KeyError::Decrypt("unsupported key envelope algorithm".into()));
    }
    if env.get("purpose").and_then(Value::as_str) != Some(purpose) {
        return Err(KeyError::Decrypt("key envelope purpose mismatch".into()));
    }
    let kdf = match env.get("kdf").and_then(Value::as_str) {
        Some(k @ (KDF_RAW | KDF_SCRYPT)) => k,
        other => return Err(KeyError::Decrypt(format!("unsupported key envelope KDF: {other:?}"))),
    };
    let expected = if master.is_passphrase() { KDF_SCRYPT } else { KDF_RAW };
    if kdf != expected {
        return Err(KeyError::Decrypt(format!(
            "key envelope requires a {} but a different master-key source is configured",
            if kdf == KDF_SCRYPT { "passphrase" } else { "master key file" }
        )));
    }
    let salt = b64_field(env, "salt")?;
    let nonce = b64_field(env, "nonce")?;
    let ct = b64_field(env, "ct")?;
    if nonce.len() != 12 {
        return Err(KeyError::Decrypt("key envelope nonce must be 12 bytes".into()));
    }
    if ct.len() < 16 || ct.len() > MAX_ENVELOPE_BYTES {
        return Err(KeyError::Decrypt("key envelope ciphertext length is invalid".into()));
    }
    let key = if kdf == KDF_SCRYPT {
        if salt.len() != 16 {
            return Err(KeyError::Decrypt("key envelope scrypt salt must be 16 bytes".into()));
        }
        scrypt_key(master.material(), &salt)?
    } else {
        if !salt.is_empty() {
            return Err(KeyError::Decrypt("raw key envelope must not carry a salt".into()));
        }
        Zeroizing::new(master.material().to_vec())
    };
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|e| KeyError::Decrypt(e.to_string()))?;
    cipher
        .decrypt(Nonce::from_slice(&nonce), Payload { msg: &ct, aad: &aad(purpose, kdf, &salt) })
        .map(Zeroizing::new)
        .map_err(|_| {
            KeyError::Decrypt("key envelope authentication failed (wrong master key, wrong purpose or tampered ciphertext)".into())
        })
}

/// A JSON file holding one envelope, as `load_jwt_keypair` writes it
/// (`json.dumps(envelope, sort_keys=True)`).
pub(crate) fn envelope_file_text(envelope: &Value) -> Result<String, KeyError> {
    crate::pyjson::legacy_v1(envelope).map_err(|e| KeyError::Invalid(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passphrase_envelopes_use_scrypt_and_sources_are_exclusive() {
        let dir = tempfile::tempdir().unwrap();
        let pass = dir.path().join("pass");
        write_private(&pass, b"a passphrase of enough length\n").unwrap();
        let mut paths = KeyPaths::in_dir(dir.path());
        paths.passphrase_file = Some(pass);
        let master = paths.load_master_key(false).unwrap();
        let env = encrypt_private_key(b"secret", JWT_KEY_PURPOSE, &master).unwrap();
        assert_eq!(env["kdf"], "scrypt");
        assert_eq!(&*decrypt_private_key(&env, JWT_KEY_PURPOSE, &master).unwrap(), b"secret");
        assert!(matches!(decrypt_private_key(&env, MESH_CA_KEY_PURPOSE, &master), Err(KeyError::Decrypt(_))));
        paths.master_key_file = Some(dir.path().join("m"));
        assert!(matches!(paths.load_master_key(false), Err(KeyError::MasterConfig(_))));
    }

    #[test]
    fn missing_master_never_regenerates_unless_asked() {
        let dir = tempfile::tempdir().unwrap();
        let paths = KeyPaths::in_dir(&dir.path().join("state"));
        assert!(matches!(paths.load_master_key(false), Err(KeyError::MasterUnavailable(_))));
        assert_eq!(paths.load_master_key(true).unwrap().source, MasterSource::Generated);
        assert_eq!(paths.load_master_key(false).unwrap().source, MasterSource::File);
        let mut op = paths.clone();
        op.master_key_file = Some(dir.path().join("operator.key"));
        assert!(matches!(op.load_master_key(true), Err(KeyError::MasterUnavailable(_))));
        write_private(&dir.path().join("operator.key"), &[1u8; 20]).unwrap();
        assert!(matches!(op.load_master_key(true), Err(KeyError::MasterConfig(_))));
    }
}
