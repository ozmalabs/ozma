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
//! Private files are opened with `O_NOFOLLOW`, must be regular files without
//! group or other permission bits, and are written atomically (0600 temp
//! file, fsync, rename, directory fsync).
//!
//! This module holds the two keys C1 needs, the JWT signing key
//! (`controller-jwt.key`, purpose `jwt-signing`) and, read-only, the
//! controller identity key (`mesh_registry.json`, purpose
//! `mesh-controller-id`, owned by `pairing.MeshCA` until C4 moves it into the
//! key store). Raw key bytes never leave the crate: callers get
//! [`IdentityKeyPair`].

use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use ozma_crypto::keys::IdentityKeyPair;
use serde_json::{json, Value};
use zeroize::Zeroizing;

pub const ENV_MASTER_KEY_FILE: &str = "OZMA_CONTROLLER_MASTER_KEY_FILE";
pub const ENV_PASSPHRASE_FILE: &str = "OZMA_CONTROLLER_KEY_PASSPHRASE_FILE";
pub const ENV_JWT_KEY_FILE: &str = "OZMA_JWT_KEY_FILE";
pub const MASTER_KEY_FILENAME: &str = "controller-master.key";
pub const JWT_KEY_FILENAME: &str = "controller-jwt.key";
pub const JWT_KEY_PURPOSE: &str = "jwt-signing";
pub const CONTROLLER_IDENTITY_KEY_PURPOSE: &str = "mesh-controller-id";

const ENVELOPE_VERSION: u64 = 1;
const ENVELOPE_ALG: &str = "AES-256-GCM";
const KDF_RAW: &str = "raw";
const KDF_SCRYPT: &str = "scrypt";
const MASTER_KEY_BYTES: usize = 32;
const MIN_PASSPHRASE_BYTES: usize = 16;
pub const MAX_KEY_FILE_BYTES: u64 = 8192;
const MAX_ENVELOPE_BYTES: usize = 16 * 1024;
const MAX_REGISTRY_BYTES: u64 = 16 * 1024 * 1024;
const AAD_DOMAIN: &[u8] = b"ozma:controller-key-at-rest:v1\x00";

/// Typed failures, mirroring `key_at_rest`'s error classes.
#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    #[error("master key configuration invalid: {0}")]
    MasterConfig(String),
    #[error("master key unavailable: {0}")]
    MasterUnavailable(String),
    #[error("key file missing: {0}")]
    Missing(String),
    #[error("unsafe key file: {0}")]
    Unsafe(String),
    #[error("key envelope decryption failed: {0}")]
    Decrypt(String),
    #[error("key file invalid: {0}")]
    Invalid(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

/// Where the master key material came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MasterSource {
    File,
    Passphrase,
    Generated,
}

/// Master key material: the 32-byte file key, or passphrase bytes.
pub struct MasterKey {
    material: Zeroizing<Vec<u8>>,
    pub source: MasterSource,
}

impl std::fmt::Debug for MasterKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MasterKey").field("source", &self.source).finish_non_exhaustive()
    }
}

/// Paths and environment for the key files, resolved like the Python
/// controller resolves them (its `DEFAULT_STATE_DIR` is
/// `<controller dir>/state`).
#[derive(Debug, Clone)]
pub struct KeyPaths {
    pub state_dir: PathBuf,
    pub jwt_key: PathBuf,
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
        let state_dir = controller_dir.join("state");
        Self {
            jwt_key: env_path(ENV_JWT_KEY_FILE).unwrap_or_else(|| state_dir.join(JWT_KEY_FILENAME)),
            master_key_file: env_path(ENV_MASTER_KEY_FILE),
            passphrase_file: env_path(ENV_PASSPHRASE_FILE),
            state_dir,
        }
    }

    /// Fixed paths, no environment (tests, fixtures).
    pub fn in_dir(state_dir: &Path) -> Self {
        Self {
            jwt_key: state_dir.join(JWT_KEY_FILENAME),
            master_key_file: None,
            passphrase_file: None,
            state_dir: state_dir.to_path_buf(),
        }
    }

    pub fn default_master_path(&self) -> PathBuf {
        self.state_dir.join(MASTER_KEY_FILENAME)
    }

    /// `load_master_key`.
    pub fn load_master_key(&self, create_if_missing: bool) -> Result<MasterKey, KeyError> {
        if self.passphrase_file.is_some() && self.master_key_file.is_some() {
            return Err(KeyError::MasterConfig(format!(
                "{ENV_MASTER_KEY_FILE} and {ENV_PASSPHRASE_FILE} are both set; configure exactly one master-key source"
            )));
        }
        if let Some(p) = &self.passphrase_file {
            let raw = read_private(p, MAX_KEY_FILE_BYTES).map_err(|e| match e {
                KeyError::Missing(m) => KeyError::MasterUnavailable(m),
                other => other,
            })?;
            let trimmed = trim_ascii_whitespace(&raw);
            if trimmed.len() < MIN_PASSPHRASE_BYTES {
                return Err(KeyError::MasterConfig(format!(
                    "passphrase file must contain at least {MIN_PASSPHRASE_BYTES} bytes"
                )));
            }
            return Ok(MasterKey {
                material: Zeroizing::new(trimmed.to_vec()),
                source: MasterSource::Passphrase,
            });
        }
        let path = self.master_key_file.clone().unwrap_or_else(|| self.default_master_path());
        if std::fs::symlink_metadata(&path).is_err() {
            if self.master_key_file.is_some() {
                return Err(KeyError::MasterUnavailable(format!(
                    "master key file {} does not exist (set by {ENV_MASTER_KEY_FILE})",
                    path.display()
                )));
            }
            if !create_if_missing {
                return Err(KeyError::MasterUnavailable(format!(
                    "master key file {} does not exist; refusing to generate a replacement key for existing ciphertext",
                    path.display()
                )));
            }
            let mut key = Zeroizing::new(vec![0u8; MASTER_KEY_BYTES]);
            getrandom::getrandom(&mut key).map_err(|e| KeyError::Io(std::io::Error::other(e)))?;
            if let Some(parent) = path.parent() {
                ensure_private_dir(parent, true)?;
            }
            write_private(&path, &key)?;
            return Ok(MasterKey {
                material: key,
                source: MasterSource::Generated,
            });
        }
        let raw = read_private(&path, MAX_KEY_FILE_BYTES).map_err(|e| match e {
            KeyError::Missing(m) => KeyError::MasterUnavailable(m),
            other => other,
        })?;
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
        Ok(MasterKey {
            material,
            source: MasterSource::File,
        })
    }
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
pub fn encrypt_private_key(private_key: &[u8], purpose: &str, master: &MasterKey) -> Result<Value, KeyError> {
    if private_key.is_empty() || purpose.is_empty() {
        return Err(KeyError::Invalid("private key and purpose must not be empty".into()));
    }
    let (kdf, salt, key) = if master.source == MasterSource::Passphrase {
        let mut salt = vec![0u8; 16];
        getrandom::getrandom(&mut salt).map_err(|e| KeyError::Io(std::io::Error::other(e)))?;
        let key = scrypt_key(&master.material, &salt)?;
        (KDF_SCRYPT, salt, key)
    } else {
        (KDF_RAW, Vec::new(), master.material.clone())
    };
    let mut nonce = [0u8; 12];
    getrandom::getrandom(&mut nonce).map_err(|e| KeyError::Io(std::io::Error::other(e)))?;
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
pub fn decrypt_private_key(env: &Value, purpose: &str, master: &MasterKey) -> Result<Zeroizing<Vec<u8>>, KeyError> {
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
    let expected = if master.source == MasterSource::Passphrase { KDF_SCRYPT } else { KDF_RAW };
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
        scrypt_key(&master.material, &salt)?
    } else {
        if !salt.is_empty() {
            return Err(KeyError::Decrypt("raw key envelope must not carry a salt".into()));
        }
        master.material.clone()
    };
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|e| KeyError::Decrypt(e.to_string()))?;
    cipher
        .decrypt(Nonce::from_slice(&nonce), Payload { msg: &ct, aad: &aad(purpose, kdf, &salt) })
        .map(Zeroizing::new)
        .map_err(|_| {
            KeyError::Decrypt("key envelope authentication failed (wrong master key, wrong purpose or tampered ciphertext)".into())
        })
}

/// Create `dir` 0700, refusing symlinks; tighten an existing one if asked.
pub fn ensure_private_dir(dir: &Path, tighten: bool) -> Result<(), KeyError> {
    if std::fs::symlink_metadata(dir).is_err() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    let md = std::fs::symlink_metadata(dir)?;
    if md.file_type().is_symlink() {
        return Err(KeyError::Unsafe(format!("{} is a symlink", dir.display())));
    }
    if !md.is_dir() {
        return Err(KeyError::Unsafe(format!("{} is not a directory", dir.display())));
    }
    if md.mode() & 0o077 != 0 && tighten {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| KeyError::Unsafe(format!("cannot tighten {} to 0700: {e}", dir.display())))?;
    }
    Ok(())
}

/// `read_private_file`.
pub fn read_private(path: &Path, max_bytes: u64) -> Result<Zeroizing<Vec<u8>>, KeyError> {
    let mut f = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(KeyError::Missing(format!("{} does not exist", path.display())))
        }
        Err(e) => return Err(KeyError::Unsafe(format!("cannot open {}: {e}", path.display()))),
    };
    let md = f.metadata()?;
    if !md.is_file() {
        return Err(KeyError::Unsafe(format!("{} is not a regular file", path.display())));
    }
    if md.mode() & 0o077 != 0 {
        return Err(KeyError::Unsafe(format!(
            "{} is accessible by group/other (mode {:04o}); require 0600",
            path.display(),
            md.mode() & 0o7777
        )));
    }
    if md.len() > max_bytes {
        return Err(KeyError::Unsafe(format!("{} exceeds {max_bytes} bytes", path.display())));
    }
    let mut data = Zeroizing::new(Vec::new());
    Read::by_ref(&mut f).take(max_bytes + 1).read_to_end(&mut data)?;
    if data.len() as u64 > max_bytes {
        return Err(KeyError::Unsafe(format!("{} exceeds {max_bytes} bytes", path.display())));
    }
    Ok(data)
}

/// `write_private_file`: 0600 temp file, fsync, rename, directory fsync.
pub fn write_private(path: &Path, data: &[u8]) -> Result<(), KeyError> {
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(KeyError::Unsafe(format!("{} is a symlink; refusing to replace it", path.display())));
    }
    let dir = path.parent().unwrap_or(Path::new("."));
    ensure_private_dir(dir, false)?;
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".tmp");
    let tmp = dir.join(name);
    let result = (|| -> Result<(), KeyError> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&tmp)
            .map_err(|e| KeyError::Unsafe(format!("cannot create {}: {e}", tmp.display())))?;
        f.write_all(data)?;
        f.sync_all()?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        std::fs::rename(&tmp, path)?;
        if let Ok(d) = std::fs::File::open(dir) {
            let _ = d.sync_all();
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn keypair_from_secret(secret: &[u8], path: &Path) -> Result<IdentityKeyPair, KeyError> {
    match secret.len() {
        32 => Ok(IdentityKeyPair::from_seed(secret.try_into().expect("32 bytes"))),
        64 => IdentityKeyPair::from_private_bytes(secret)
            .map_err(|e| KeyError::Invalid(format!("{}: {e:?}", path.display()))),
        _ => Err(KeyError::Invalid(format!(
            "{} must contain a 32-byte Ed25519 seed or 64-byte secret key",
            path.display()
        ))),
    }
}

/// How the JWT key was obtained.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JwtKeyOrigin {
    /// Decrypted from an existing envelope.
    Envelope,
    /// A raw operator-provisioned seed or secret key (mode 0600).
    Raw,
    /// Generated on first use (tokens signed by any earlier key now fail).
    Generated,
}

/// `auth.load_jwt_keypair`: load the JWT signing key, or generate and wrap
/// it under the master key when the file does not exist.
pub fn load_jwt_keypair(paths: &KeyPaths) -> Result<(IdentityKeyPair, JwtKeyOrigin), KeyError> {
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
    let master = paths.load_master_key(true)?;
    let mut seed = Zeroizing::new([0u8; 32]);
    getrandom::getrandom(&mut *seed).map_err(|e| KeyError::Io(std::io::Error::other(e)))?;
    let envelope = encrypt_private_key(&*seed, JWT_KEY_PURPOSE, &master)?;
    // json.dumps(envelope, sort_keys=True): default separators.
    let text = crate::pyjson::legacy_v1(&envelope).map_err(|e| KeyError::Invalid(e.to_string()))?;
    write_private(path, text.as_bytes())?;
    tracing::warn!(path = %path.display(), "generated new controller JWT signing key; JWTs signed with any previous key are now invalid");
    Ok((IdentityKeyPair::from_seed(&seed), JwtKeyOrigin::Generated))
}

/// The controller identity key from `pairing.MeshCA`'s `mesh_registry.json`
/// (read-only; plaintext and legacy formats are refused, as MeshCA refuses
/// them without the operator's one-time migration). `Ok(None)` when the
/// registry or its controller entry does not exist.
pub fn load_controller_identity(registry: &Path, paths: &KeyPaths) -> Result<Option<IdentityKeyPair>, KeyError> {
    let raw = match read_private(registry, MAX_REGISTRY_BYTES) {
        Ok(r) => r,
        Err(KeyError::Missing(_)) => return Ok(None),
        Err(e) => return Err(e),
    };
    let data: Value = serde_json::from_slice(&raw).map_err(|e| KeyError::Invalid(format!("mesh registry: {e}")))?;
    let ctrl = data.get("controller").cloned().unwrap_or(Value::Null);
    let Some(public_hex) = ctrl.get("public_key").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let Some(envelope) = ctrl.get("private_key_enc") else {
        if ctrl.get("private_key").is_some() {
            return Err(KeyError::Invalid(
                "mesh registry holds a plaintext controller identity key; migrate it with the Python controller first".into(),
            ));
        }
        return Ok(None);
    };
    if !is_envelope(envelope) {
        return Err(KeyError::Invalid("controller identity key envelope is unrecognised or corrupt".into()));
    }
    let master = paths.load_master_key(false)?;
    let secret = decrypt_private_key(envelope, CONTROLLER_IDENTITY_KEY_PURPOSE, &master)?;
    let pair = keypair_from_secret(&secret, registry)?;
    if hex(&pair.public_key()) != public_hex.to_ascii_lowercase() {
        return Err(KeyError::Invalid("controller identity public key does not match its private key".into()));
    }
    Ok(Some(pair))
}

pub(crate) fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/python")
    }

    fn copy_state() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for f in [JWT_KEY_FILENAME, MASTER_KEY_FILENAME] {
            let dst = dir.path().join(f);
            std::fs::copy(fixture_dir().join("state").join(f), &dst).unwrap();
            std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        dir
    }

    #[test]
    fn loads_python_wrapped_jwt_key() {
        let dir = copy_state();
        let (pair, origin) = load_jwt_keypair(&KeyPaths::in_dir(dir.path())).unwrap();
        assert_eq!(origin, JwtKeyOrigin::Envelope);
        let fixture: Value = serde_json::from_str(&std::fs::read_to_string(fixture_dir().join("jwt.json")).unwrap()).unwrap();
        assert_eq!(hex(&pair.public_key()), fixture["public_key_hex"].as_str().unwrap());
    }

    #[test]
    fn wrong_master_or_purpose_fails_and_never_regenerates() {
        let dir = copy_state();
        let paths = KeyPaths::in_dir(dir.path());
        let master = paths.load_master_key(false).unwrap();
        let env: Value = serde_json::from_slice(&std::fs::read(&paths.jwt_key).unwrap()).unwrap();
        assert!(matches!(decrypt_private_key(&env, "mesh-ca", &master), Err(KeyError::Decrypt(_))));
        write_private(&paths.default_master_path(), &[9u8; 32]).unwrap();
        assert!(matches!(load_jwt_keypair(&paths), Err(KeyError::Decrypt(_))));
        std::fs::remove_file(paths.default_master_path()).unwrap();
        assert!(matches!(load_jwt_keypair(&paths), Err(KeyError::MasterUnavailable(_))));
    }

    #[test]
    fn generated_key_round_trips_and_loose_modes_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let paths = KeyPaths::in_dir(&dir.path().join("state"));
        let (a, origin) = load_jwt_keypair(&paths).unwrap();
        assert_eq!(origin, JwtKeyOrigin::Generated);
        let (b, origin) = load_jwt_keypair(&paths).unwrap();
        assert_eq!(origin, JwtKeyOrigin::Envelope);
        assert_eq!(a.public_key(), b.public_key());
        std::fs::set_permissions(&paths.jwt_key, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(load_jwt_keypair(&paths), Err(KeyError::Unsafe(_))));
    }

    #[test]
    fn passphrase_envelopes_use_scrypt() {
        let dir = tempfile::tempdir().unwrap();
        let pass = dir.path().join("pass");
        write_private(&pass, b"a passphrase of enough length\n").unwrap();
        let mut paths = KeyPaths::in_dir(dir.path());
        paths.passphrase_file = Some(pass);
        let master = paths.load_master_key(false).unwrap();
        let env = encrypt_private_key(b"secret", JWT_KEY_PURPOSE, &master).unwrap();
        assert_eq!(env["kdf"], "scrypt");
        assert_eq!(&*decrypt_private_key(&env, JWT_KEY_PURPOSE, &master).unwrap(), b"secret");
        paths.master_key_file = Some(dir.path().join("m"));
        assert!(matches!(paths.load_master_key(false), Err(KeyError::MasterConfig(_))));
    }
}
