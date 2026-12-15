// SPDX-License-Identifier: AGPL-3.0-only
//! The X.509 mesh CA (ECDSA P-256) at rest: `state/mesh-ca-x509/`.
//!
//! | File | Content |
//! |---|---|
//! | `current.json` | `{version: 1, certificate_pem, private_key_enc}` |
//! | `previous.json` | `{version: 1, certificate_pem, private_key_enc \| null, overlap_until \| null}` |
//! | `next.json` | a staged `current.json` (rotation or creation in progress) |
//!
//! `private_key_enc` is a `key_at_rest` envelope (purpose `mesh-ca-x509`)
//! of the PKCS#8 DER key, under the controller master, so `rewrap` covers it
//! and Python's `key_at_rest.decrypt_private_key` opens it. Certificates are
//! PEM as `cryptography` writes them; `overlap_until` is the string
//! `mesh_ca._format_timestamp` writes (kept verbatim from an import). Files
//! are 0600 in a 0700 directory, written through a temp file, fsync, rename
//! and a directory fsync.
//!
//! Rotation (`mesh_ca.MeshCaIssuer.rotate`, crypto-inventory: "CA rotation
//! stages/fsyncs the new pair before archive and install"):
//!
//! 1. stage: write `next.json` (the new pair) and fsync;
//! 2. archive: write `previous.json` (the current certificate, its key only
//!    when the overlap is above zero, the overlap deadline). Once
//!    `previous.json` names the current certificate, the rotation is
//!    committed;
//! 3. install: rename `next.json` over `current.json`, fsync the directory.
//!
//! [`recover`] runs before every load: no `next.json` is clean; with one, a
//! missing `current.json` (creation) or a `previous.json` naming the current
//! certificate rolls forward (install), anything else rolls back (the staged
//! pair is deleted and the current CA stays). A staged pair that does not
//! validate is never installed. Leftover temp files are removed.
//!
//! The previous key is kept only during the overlap: `set_overlap(0)` drops
//! it, and loading drops it once the deadline has passed (Python deletes
//! `mesh-ca.previous.key.pem` the same way).

use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use zeroize::Zeroizing;

use super::x509::{self, Cert, EcKey};
use crate::at_rest::{decrypt_private_key, encrypt_private_key, MasterKey};
use crate::error::KeyError;
use crate::fsio::{ensure_private_dir, fsync_dir, read_private, sibling, write_private};
use crate::util::{parse_rfc3339_frac, rfc3339, rfc3339_micros};

pub const DIR_NAME: &str = "mesh-ca-x509";
pub const CURRENT: &str = "current.json";
pub const PREVIOUS: &str = "previous.json";
pub const NEXT: &str = "next.json";
pub const KEY_PURPOSE: &str = "mesh-ca-x509";
pub const ALGORITHM: &str = "ecdsa-p256-sha256";
/// `mesh_ca.DEFAULT_CA_VALIDITY_DAYS`.
pub const CA_VALIDITY_DAYS: i64 = 3650;
pub const MAX_OVERLAP_SECONDS: i64 = 365 * 24 * 3600;
pub const DEFAULT_OVERLAP_SECONDS: i64 = 7 * 24 * 3600;
const MAX_SLOT_BYTES: u64 = 64 * 1024;

/// One CA: its certificate and, when the store holds it, its key.
pub struct Ca {
    pub cert: Cert,
    key: Option<EcKey>,
    /// The envelope as stored (re-used when the pair is archived).
    key_env: Option<Value>,
    /// The PKCS#8 DER (for the legacy export only).
    pkcs8: Option<Zeroizing<Vec<u8>>>,
}

impl std::fmt::Debug for Ca {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ca").field("fingerprint", &self.cert.fingerprint()).field("has_key", &self.key.is_some()).finish()
    }
}

impl Ca {
    pub fn key_id(&self) -> String {
        self.cert.fingerprint()
    }

    pub fn has_key(&self) -> bool {
        self.key.is_some()
    }

    #[cfg(test)]
    pub(crate) fn pkcs8_for_tests(&self) -> Option<&[u8]> {
        self.pkcs8.as_deref().map(|v| v.as_slice())
    }

    /// ECDSA P-256/SHA-256 (DER) over `message`, checked against the
    /// certificate's key before it is returned.
    pub(crate) fn sign(&self, message: &[u8]) -> Result<Vec<u8>, KeyError> {
        let key = self.key.as_ref().ok_or_else(|| KeyError::Policy("the CA key was retired".into()))?;
        let sig = key.sign(message);
        if !self.cert.spki.verify(message, &sig) {
            return Err(KeyError::Invalid("mesh CA signature does not verify under its certificate".into()));
        }
        Ok(sig)
    }
}

#[derive(Debug)]
pub struct Previous {
    pub ca: Ca,
    /// `overlap_until` as written.
    pub overlap_until: Option<String>,
}

impl Previous {
    pub fn overlap_until_secs(&self) -> Option<f64> {
        self.overlap_until.as_deref().and_then(parse_rfc3339_frac)
    }

    /// `MeshCaIssuer._overlap_active`.
    pub fn overlap_active(&self, now: f64) -> bool {
        self.overlap_until_secs().is_some_and(|u| u > now)
    }

    /// The previous key may sign feeds: kept and the overlap is active.
    pub fn can_sign(&self, now: f64) -> bool {
        self.ca.has_key() && self.overlap_active(now)
    }
}

#[derive(Debug)]
pub struct CaState {
    pub current: Ca,
    pub previous: Option<Previous>,
}

impl CaState {
    /// The CA with certificate fingerprint `key_id`, and whether it is the previous one.
    pub fn find(&self, key_id: &str) -> Option<(&Ca, bool)> {
        if self.current.key_id() == key_id {
            return Some((&self.current, false));
        }
        self.previous.as_ref().filter(|p| p.ca.key_id() == key_id).map(|p| (&p.ca, true))
    }
}

/// How [`recover`] left the directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recovery {
    Clean,
    RolledBack,
    RolledForward,
}

pub fn dir(state_dir: &Path) -> PathBuf {
    state_dir.join(DIR_NAME)
}

fn slot(d: &Path, name: &str) -> PathBuf {
    d.join(name)
}

pub fn exists(d: &Path) -> bool {
    std::fs::symlink_metadata(slot(d, CURRENT)).is_ok()
}

/// The slot files (rewrap targets), for those that exist.
pub fn slot_files(d: &Path) -> Vec<PathBuf> {
    [CURRENT, PREVIOUS, NEXT].iter().map(|n| slot(d, n)).filter(|p| std::fs::symlink_metadata(p).is_ok()).collect()
}

fn read_json(path: &Path) -> Result<Option<Value>, KeyError> {
    match read_private(path, MAX_SLOT_BYTES) {
        Ok(raw) => serde_json::from_slice(&raw).map(Some).map_err(|e| KeyError::Invalid(format!("{}: {e}", path.display()))),
        Err(KeyError::Missing(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

fn cert_of(v: &Value, path: &Path) -> Result<Cert, KeyError> {
    if v.get("version").and_then(Value::as_u64) != Some(1) {
        return Err(KeyError::Invalid(format!("{}: unsupported version", path.display())));
    }
    v.get("certificate_pem")
        .and_then(Value::as_str)
        .and_then(Cert::from_pem)
        .ok_or_else(|| KeyError::Invalid(format!("{}: certificate_pem is not a certificate", path.display())))
}

/// A CA from its certificate and PKCS#8 key, checked as `mesh_ca._read_pair` does.
pub(crate) fn pair(cert: Cert, pkcs8: Option<Zeroizing<Vec<u8>>>, key_env: Option<Value>, what: &str) -> Result<Ca, KeyError> {
    if !cert.spki.p256 {
        return Err(KeyError::Invalid(format!("{what}: the CA key must be EC P-256")));
    }
    if cert.is_ca != Some(true) {
        return Err(KeyError::Invalid(format!("{what}: the certificate is not a CA")));
    }
    let key = match &pkcs8 {
        None => None,
        Some(der) => {
            let k = EcKey::from_pkcs8(der).ok_or_else(|| KeyError::Invalid(format!("{what}: the private key is not a P-256 PKCS#8 key")))?;
            if k.spki().point != cert.spki.point {
                return Err(KeyError::Invalid(format!("{what}: the private key does not match the certificate")));
            }
            Some(k)
        }
    };
    Ok(Ca { cert, key, key_env, pkcs8 })
}

fn read_slot(path: &Path, master: &MasterKey) -> Result<Option<(Ca, Value)>, KeyError> {
    let Some(v) = read_json(path)? else { return Ok(None) };
    let cert = cert_of(&v, path)?;
    let env = v.get("private_key_enc").filter(|e| !e.is_null()).cloned();
    let pkcs8 = match &env {
        Some(e) => Some(decrypt_private_key(e, KEY_PURPOSE, master)?),
        None => None,
    };
    let ca = pair(cert, pkcs8, env, &path.display().to_string())?;
    Ok(Some((ca, v)))
}

fn slot_text(cert: &Cert, key_env: Option<&Value>, overlap_until: Option<Option<&str>>) -> String {
    let mut v = json!({"version": 1, "certificate_pem": cert.pem(), "private_key_enc": key_env.cloned().unwrap_or(Value::Null)});
    if let Some(u) = overlap_until {
        v["overlap_until"] = u.map_or(Value::Null, |s| json!(s));
    }
    serde_json::to_string_pretty(&v).expect("json")
}

fn fingerprint_in(path: &Path) -> Result<Option<String>, KeyError> {
    Ok(match read_json(path)? {
        Some(v) => Some(cert_of(&v, path)?.fingerprint()),
        None => None,
    })
}

fn remove_tmp(d: &Path) {
    for n in [CURRENT, PREVIOUS, NEXT] {
        let _ = std::fs::remove_file(sibling(&slot(d, n), ".tmp"));
    }
}

/// Finish or undo an interrupted rotation or creation (module documentation).
pub fn recover(d: &Path, master: &MasterKey) -> Result<Recovery, KeyError> {
    remove_tmp(d);
    let next = slot(d, NEXT);
    if std::fs::symlink_metadata(&next).is_err() {
        return Ok(Recovery::Clean);
    }
    let staged = read_slot(&next, master)?.ok_or_else(|| KeyError::Invalid(format!("{} vanished", next.display())))?;
    if staged.0.key.is_none() {
        return Err(KeyError::Invalid(format!("{} has no private key; leaving it for the operator", next.display())));
    }
    let commit = match fingerprint_in(&slot(d, CURRENT))? {
        None => true,
        Some(current) => fingerprint_in(&slot(d, PREVIOUS))?.as_deref() == Some(current.as_str()),
    };
    if commit {
        install(d)?;
        tracing::info!(key_id = %staged.0.key_id(), "mesh CA: completed a staged install");
        Ok(Recovery::RolledForward)
    } else {
        std::fs::remove_file(&next)?;
        fsync_dir(d);
        tracing::warn!("mesh CA: discarded a staged pair from an interrupted rotation; the current CA is unchanged");
        Ok(Recovery::RolledBack)
    }
}

fn install(d: &Path) -> Result<(), KeyError> {
    std::fs::rename(slot(d, NEXT), slot(d, CURRENT))?;
    fsync_dir(d);
    Ok(())
}

/// Load the CA (after [`recover`]); `None` when there is none. Drops the
/// previous key once its overlap has ended.
pub fn load(d: &Path, master: &MasterKey, now: f64) -> Result<Option<CaState>, KeyError> {
    recover(d, master)?;
    let Some((current, _)) = read_slot(&slot(d, CURRENT), master)? else { return Ok(None) };
    if current.key.is_none() {
        return Err(KeyError::Invalid(format!("{} has no private key", slot(d, CURRENT).display())));
    }
    let previous = match read_slot(&slot(d, PREVIOUS), master)? {
        None => None,
        Some((ca, v)) => {
            let p = Previous { ca, overlap_until: v.get("overlap_until").and_then(Value::as_str).map(str::to_string) };
            if p.ca.key_id() == current.key_id() {
                return Err(KeyError::Invalid("mesh CA previous and current certificates are the same".into()));
            }
            if p.ca.has_key() && !p.overlap_active(now) {
                write_private(&slot(d, PREVIOUS), slot_text(&p.ca.cert, None, Some(p.overlap_until.as_deref())).as_bytes())?;
                tracing::info!("mesh CA: overlap ended; removed the previous CA key");
                Some(Previous { ca: Ca { key: None, key_env: None, pkcs8: None, ..p.ca }, overlap_until: p.overlap_until })
            } else {
                Some(p)
            }
        }
    };
    Ok(Some(CaState { current, previous }))
}

/// Test hook for the crash test (`--test-pause-after`): stop after step `n`.
fn checkpoint(step: &mut u32, pause_after: Option<u32>) {
    *step += 1;
    if pause_after == Some(*step) {
        eprintln!("PAUSE {step}");
        loop {
            std::thread::sleep(std::time::Duration::from_secs(3600));
        }
    }
}

/// `mesh_ca._generate_ca_pair`: a 10-year self-signed P-256 CA with the
/// legacy subject (O=Ozma, CN=Ozma Mesh CA) and extensions, as an envelope.
fn generate(master: &MasterKey, now: i64) -> Result<(Cert, Value), KeyError> {
    let (key, pkcs8) = EcKey::generate();
    let pkcs8 = Zeroizing::new(pkcs8);
    let spki = key.spki();
    let tbs = x509::mesh_ca_tbs(&spki, &x509::random_serial(), now - super::policy::CLOCK_SKEW_SECONDS, now + CA_VALIDITY_DAYS * 86_400);
    let der = x509::assemble(&tbs, &key.sign(&tbs));
    let cert = Cert::parse(&der).ok_or_else(|| KeyError::Invalid("generated mesh CA certificate does not parse".into()))?;
    if !cert.signed_by(&spki) {
        return Err(KeyError::Invalid("generated mesh CA certificate does not verify".into()));
    }
    Ok((cert, encrypt_private_key(&pkcs8, KEY_PURPOSE, master)?))
}

/// Create a CA when there is none (stage, then install).
pub fn create(d: &Path, master: &MasterKey, now: i64) -> Result<String, KeyError> {
    ensure_private_dir(d, true)?;
    recover(d, master)?;
    if exists(d) {
        return Err(KeyError::Conflict("the mesh CA exists".into()));
    }
    let (cert, env) = generate(master, now)?;
    write_private(&slot(d, NEXT), slot_text(&cert, Some(&env), None).as_bytes())?;
    install(d)?;
    tracing::info!(key_id = %cert.fingerprint(), "created the X.509 mesh CA");
    Ok(cert.fingerprint())
}

fn overlap_deadline(now: f64, overlap_seconds: i64) -> String {
    rfc3339_micros(if overlap_seconds > 0 { now + overlap_seconds as f64 } else { now })
}

fn check_overlap(overlap_seconds: i64) -> Result<(), KeyError> {
    if !(0..=MAX_OVERLAP_SECONDS).contains(&overlap_seconds) {
        return Err(KeyError::Invalid("mesh CA overlap must be between 0 and 365 days".into()));
    }
    Ok(())
}

/// What a rotation or overlap change left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RotationResult {
    pub key_id: String,
    pub previous_key_id: String,
    pub overlap_until: String,
}

/// `MeshCaIssuer.rotate`, crash-safe (module documentation).
pub fn rotate(d: &Path, master: &MasterKey, overlap_seconds: i64, now: f64, pause_after: Option<u32>) -> Result<RotationResult, KeyError> {
    check_overlap(overlap_seconds)?;
    recover(d, master)?;
    let (current, _) = read_slot(&slot(d, CURRENT), master)?.ok_or_else(|| KeyError::Missing("there is no mesh CA to rotate".into()))?;
    let (new_cert, new_env) = generate(master, now.floor() as i64)?;
    let overlap_until = overlap_deadline(now, overlap_seconds);
    let mut step = 0;
    write_private(&slot(d, NEXT), slot_text(&new_cert, Some(&new_env), None).as_bytes())?;
    checkpoint(&mut step, pause_after);
    let keep = if overlap_seconds > 0 { current.key_env.as_ref() } else { None };
    write_private(&slot(d, PREVIOUS), slot_text(&current.cert, keep, Some(Some(&overlap_until))).as_bytes())?;
    checkpoint(&mut step, pause_after);
    install(d)?;
    checkpoint(&mut step, pause_after);
    tracing::info!(key_id = %new_cert.fingerprint(), previous = %current.key_id(), "rotated the X.509 mesh CA");
    Ok(RotationResult { key_id: new_cert.fingerprint(), previous_key_id: current.key_id(), overlap_until })
}

/// `MeshCaIssuer.set_overlap`: `Conflict` without a previous CA; `0` ends
/// the overlap now and drops the previous key.
pub fn set_overlap(d: &Path, master: &MasterKey, overlap_seconds: i64, now: f64) -> Result<RotationResult, KeyError> {
    check_overlap(overlap_seconds)?;
    recover(d, master)?;
    let current = fingerprint_in(&slot(d, CURRENT))?.ok_or_else(|| KeyError::Missing("there is no mesh CA".into()))?;
    let (prev, _) = read_slot(&slot(d, PREVIOUS), master)?.ok_or_else(|| KeyError::Conflict("mesh CA has no previous certificate to keep during an overlap".into()))?;
    let overlap_until = overlap_deadline(now, overlap_seconds);
    let keep = if overlap_seconds > 0 { prev.key_env.as_ref() } else { None };
    write_private(&slot(d, PREVIOUS), slot_text(&prev.cert, keep, Some(Some(&overlap_until))).as_bytes())?;
    Ok(RotationResult { key_id: current, previous_key_id: prev.key_id(), overlap_until })
}

/// Re-encrypt the envelope of one slot file under `new` (for `rewrap`).
pub(crate) fn rewrap_slot(path: &Path, old: &MasterKey, new: &MasterKey) -> Result<Option<String>, KeyError> {
    let Some(mut v) = read_json(path)? else { return Ok(None) };
    let Some(env) = v.get("private_key_enc").filter(|e| !e.is_null()) else { return Ok(None) };
    let secret = decrypt_private_key(env, KEY_PURPOSE, old)?;
    v["private_key_enc"] = encrypt_private_key(&secret, KEY_PURPOSE, new)?;
    Ok(Some(serde_json::to_string_pretty(&v).expect("json")))
}

/// Check a staged slot file decrypts under `master` and its key matches.
pub(crate) fn verify_slot_bytes(data: &[u8], master: &MasterKey, what: &str) -> Result<(), KeyError> {
    let v: Value = serde_json::from_slice(data).map_err(|e| KeyError::Invalid(format!("{what}: {e}")))?;
    let cert = cert_of(&v, Path::new(what))?;
    let env = v.get("private_key_enc").filter(|e| !e.is_null());
    let pkcs8 = env.map(|e| decrypt_private_key(e, KEY_PURPOSE, master)).transpose()?;
    pair(cert, pkcs8, None, what).map(|_| ())
}

// ------------------------------------------------------------------ legacy OZMA_MESH_CA_DIR

pub mod legacy {
    //! `mesh_ca.py`'s directory: `mesh-ca.cert.pem`, `mesh-ca.key.pem`
    //! (PKCS#8 PEM, unencrypted, 0600), the staged pair
    //! `mesh-ca.next.{cert,key}.pem`, the previous CA
    //! `mesh-ca.previous.{cert,key}.pem` and `mesh-ca.rotation.json`
    //! (`json.dumps(state, sort_keys=True)`: `previous_fingerprint`,
    //! `previous_not_after`, `overlap_until`, `previous_key_present`).
    pub const CERT: &str = "mesh-ca.cert.pem";
    pub const KEY: &str = "mesh-ca.key.pem";
    pub const NEXT_CERT: &str = "mesh-ca.next.cert.pem";
    pub const NEXT_KEY: &str = "mesh-ca.next.key.pem";
    pub const PREVIOUS_CERT: &str = "mesh-ca.previous.cert.pem";
    pub const PREVIOUS_KEY: &str = "mesh-ca.previous.key.pem";
    pub const ROTATION: &str = "mesh-ca.rotation.json";
}

fn read_legacy(path: &Path) -> Result<Option<Zeroizing<Vec<u8>>>, KeyError> {
    let md = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if !md.is_file() {
        return Err(KeyError::Unsafe(format!("{} is not a regular file", path.display())));
    }
    if md.len() > MAX_SLOT_BYTES {
        return Err(KeyError::Unsafe(format!("{} exceeds {MAX_SLOT_BYTES} bytes", path.display())));
    }
    Ok(Some(Zeroizing::new(std::fs::read(path)?)))
}

/// A certificate and its PKCS#8 DER key.
type LegacyPair = (Cert, Zeroizing<Vec<u8>>);

/// What a legacy directory holds: current, previous, whether current came from the staged pair.
pub type LegacyCa = (Ca, Option<Previous>, bool);

fn legacy_pair(cert_path: &Path, key_path: &Path) -> Result<Option<LegacyPair>, KeyError> {
    let (c, k) = (read_legacy(cert_path)?, read_legacy(key_path)?);
    let (c, k) = match (c, k) {
        (None, None) => return Ok(None),
        (Some(c), Some(k)) => (c, k),
        _ => {
            return Err(KeyError::Invalid(format!(
                "mesh CA in {} must contain both {} and {}",
                cert_path.parent().unwrap_or(Path::new(".")).display(),
                cert_path.file_name().unwrap_or_default().to_string_lossy(),
                key_path.file_name().unwrap_or_default().to_string_lossy()
            )))
        }
    };
    let cert = Cert::from_pem(&String::from_utf8_lossy(&c)).ok_or_else(|| KeyError::Invalid(format!("{} is not valid PEM", cert_path.display())))?;
    let text = String::from_utf8_lossy(&k);
    if text.contains("-----BEGIN EC PRIVATE KEY-----") || text.contains("ENCRYPTED PRIVATE KEY") {
        return Err(KeyError::Invalid(format!("{}: only unencrypted PKCS#8 (BEGIN PRIVATE KEY) keys are imported, as mesh_ca.py writes them", key_path.display())));
    }
    let der = x509::pem_block(&text, "PRIVATE KEY").ok_or_else(|| KeyError::Invalid(format!("{} is not valid PEM", key_path.display())))?;
    Ok(Some((cert, Zeroizing::new(der))))
}

/// What an import found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Imported {
    pub key_id: String,
    pub previous_key_id: Option<String>,
    pub previous_key: bool,
    pub overlap_until: Option<String>,
    pub from_staged: bool,
}

/// Read a legacy directory as `MeshCaIssuer.initialise` would load it,
/// without changing it: a complete staged pair is what Python installs on
/// its next start (a lone staged file it discards); the previous CA needs
/// both `mesh-ca.rotation.json` and `mesh-ca.previous.cert.pem`; its key
/// must match and is kept only while the overlap is active.
pub fn read_legacy_dir(legacy_dir: &Path, now: f64) -> Result<Option<LegacyCa>, KeyError> {
    use legacy::*;
    let j = |n: &str| legacy_dir.join(n);
    let staged = match (read_legacy(&j(NEXT_CERT))?.is_some(), read_legacy(&j(NEXT_KEY))?.is_some()) {
        (true, true) => legacy_pair(&j(NEXT_CERT), &j(NEXT_KEY))?,
        _ => None,
    };
    let from_staged = staged.is_some();
    let Some((cert, der)) = staged.map(Ok).or_else(|| legacy_pair(&j(CERT), &j(KEY)).transpose()).transpose()? else {
        return Ok(None);
    };
    let current = pair(cert, Some(der), None, &j(CERT).display().to_string())?;
    let mut previous = None;
    if let (Some(state), Some(pc)) = (read_legacy(&j(ROTATION))?, read_legacy(&j(PREVIOUS_CERT))?) {
        let state: Value = serde_json::from_slice(&state).map_err(|_| KeyError::Invalid("mesh CA rotation state is not valid".into()))?;
        let Value::Object(state) = state else {
            return Err(KeyError::Invalid("mesh CA rotation state is not an object".into()));
        };
        let pcert = Cert::from_pem(&String::from_utf8_lossy(&pc)).ok_or_else(|| KeyError::Invalid("mesh CA rotation state is not valid".into()))?;
        let overlap_until = match state.get("overlap_until") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s.is_empty() => None,
            Some(Value::String(s)) => {
                parse_rfc3339_frac(s).ok_or_else(|| KeyError::Invalid("feed timestamp is not RFC 3339".into()))?;
                Some(s.clone())
            }
            Some(_) => return Err(KeyError::Invalid("mesh CA rotation state overlap_until is not a timestamp".into())),
        };
        let mut pkey = None;
        if let Some(k) = read_legacy(&j(PREVIOUS_KEY))? {
            let text = String::from_utf8_lossy(&k);
            let der = x509::pem_block(&text, "PRIVATE KEY").ok_or_else(|| KeyError::Invalid("mesh CA previous private key is not valid PEM".into()))?;
            let k = EcKey::from_pkcs8(&der).ok_or_else(|| KeyError::Invalid("mesh CA previous private key is not valid PEM".into()))?;
            if k.spki().point != pcert.spki.point {
                return Err(KeyError::Invalid("mesh CA previous private key does not match the previous certificate".into()));
            }
            pkey = Some(Zeroizing::new(der));
        }
        let mut p = Previous { ca: Ca { cert: pcert, key: None, key_env: None, pkcs8: None }, overlap_until };
        if let Some(der) = pkey {
            if p.overlap_active(now) {
                let cert = p.ca.cert.clone();
                p.ca = Ca { key: EcKey::from_pkcs8(&der), cert, key_env: None, pkcs8: Some(der) };
            }
        }
        previous = Some(p);
    }
    Ok(Some((current, previous, from_staged)))
}

/// Import `OZMA_MESH_CA_DIR` into the store. The legacy directory is only
/// read (it stays for rollback). Refuses when the store has a CA unless
/// `replace`.
pub fn import_legacy(d: &Path, master: &MasterKey, legacy_dir: &Path, replace: bool, now: f64) -> Result<Imported, KeyError> {
    let (current, previous, from_staged) =
        read_legacy_dir(legacy_dir, now)?.ok_or_else(|| KeyError::Missing(format!("{} holds no mesh CA pair", legacy_dir.display())))?;
    ensure_private_dir(d, true)?;
    recover(d, master)?;
    if exists(d) && !replace {
        return Err(KeyError::Conflict(format!("the key store already has a mesh CA ({}); pass replace to overwrite it", d.display())));
    }
    let env = encrypt_private_key(current.pkcs8.as_ref().expect("current has a key"), KEY_PURPOSE, master)?;
    // Stage the current pair, write (or clear) the previous CA, install.
    write_private(&slot(d, NEXT), slot_text(&current.cert, Some(&env), None).as_bytes())?;
    match &previous {
        Some(p) => {
            let penv = p.ca.pkcs8.as_ref().map(|k| encrypt_private_key(k, KEY_PURPOSE, master)).transpose()?;
            write_private(&slot(d, PREVIOUS), slot_text(&p.ca.cert, penv.as_ref(), Some(p.overlap_until.as_deref())).as_bytes())?;
        }
        None => {
            let _ = std::fs::remove_file(slot(d, PREVIOUS));
        }
    }
    install(d)?;
    let r = Imported {
        key_id: current.key_id(),
        previous_key_id: previous.as_ref().map(|p| p.ca.key_id()),
        previous_key: previous.as_ref().is_some_and(|p| p.ca.pkcs8.is_some()),
        overlap_until: previous.as_ref().and_then(|p| p.overlap_until.clone()),
        from_staged,
    };
    tracing::info!(key_id = %r.key_id, from = %legacy_dir.display(), "imported the legacy mesh CA");
    Ok(r)
}

/// `json.dumps(state, sort_keys=True)` of `_write_rotation_state`.
fn rotation_json(p: &Previous) -> String {
    let s = |v: Option<String>| v.map_or("null".to_string(), |s| serde_json::to_string(&s).expect("json"));
    format!(
        "{{\"overlap_until\": {}, \"previous_fingerprint\": {}, \"previous_key_present\": {}, \"previous_not_after\": {}}}",
        s(p.overlap_until.clone()),
        s(Some(p.ca.key_id())),
        if p.ca.pkcs8.is_some() { "true" } else { "false" },
        s(Some(rfc3339(p.ca.cert.not_after)))
    )
}

/// Write the store's CA back as an `OZMA_MESH_CA_DIR` `mesh_ca.py` loads
/// (rollback). Plaintext keys leave the store here, to the operator's
/// directory, as the legacy format requires. Refuses to replace an existing
/// pair unless `overwrite`; with it, stale staged and previous files go.
pub fn export_legacy(d: &Path, master: &MasterKey, out: &Path, overwrite: bool, now: f64) -> Result<Vec<PathBuf>, KeyError> {
    use legacy::*;
    let state = load(d, master, now)?.ok_or_else(|| KeyError::Missing("the key store has no mesh CA".into()))?;
    ensure_private_dir(out, true)?;
    let j = |n: &str| out.join(n);
    if !overwrite && (std::fs::symlink_metadata(j(CERT)).is_ok() || std::fs::symlink_metadata(j(KEY)).is_ok()) {
        return Err(KeyError::Conflict(format!("{} already holds a mesh CA; pass overwrite to replace it", out.display())));
    }
    for n in [NEXT_CERT, NEXT_KEY] {
        let _ = std::fs::remove_file(j(n));
    }
    let key_pem = |ca: &Ca| ca.pkcs8.as_ref().map(|k| Zeroizing::new(x509::pem("PRIVATE KEY", k)));
    let mut written = Vec::new();
    match &state.previous {
        Some(p) => {
            write_private(&j(PREVIOUS_CERT), p.ca.cert.pem().as_bytes())?;
            match key_pem(&p.ca) {
                Some(k) => write_private(&j(PREVIOUS_KEY), k.as_bytes())?,
                None => {
                    let _ = std::fs::remove_file(j(PREVIOUS_KEY));
                }
            }
            write_private(&j(ROTATION), rotation_json(p).as_bytes())?;
            written.extend([j(PREVIOUS_CERT), j(ROTATION)]);
            if p.ca.pkcs8.is_some() {
                written.push(j(PREVIOUS_KEY));
            }
        }
        None => {
            for n in [PREVIOUS_CERT, PREVIOUS_KEY, ROTATION] {
                let _ = std::fs::remove_file(j(n));
            }
        }
    }
    write_private(&j(CERT), state.current.cert.pem().as_bytes())?;
    write_private(&j(KEY), key_pem(&state.current).expect("current has a key").as_bytes())?;
    written.extend([j(CERT), j(KEY)]);
    fsync_dir(out);
    Ok(written)
}
