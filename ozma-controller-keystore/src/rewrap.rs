// SPDX-License-Identifier: AGPL-3.0-only
//! Master key rotation: re-wrap every envelope under a new master, with a
//! crash-safe staged rewrite (`ozma-keystore rewrap`; run it with the
//! controller and the core stopped).
//!
//! Envelopes: the JWT key file (when it is an envelope; a raw operator key
//! is reported and left alone), the key store root, the mesh CA and
//! controller identity keys in `mesh_registry.json`, and the X.509 mesh CA
//! keys in `state/mesh-ca-x509/` (`current.json`, `previous.json` while it
//! keeps a key; an interrupted CA rotation is recovered first). Retired JWT keys hold
//! public keys only. The `key_store.py` blob and the audit key are not
//! under this master.
//!
//! Steps:
//!
//! 1. Decrypt every envelope with the current master; any failure aborts
//!    before anything is written.
//! 2. Write the journal (`state/controller-keystore-rewrap.json`, phase
//!    `prepare`) listing each target, its staged file (`<target>.rewrap`)
//!    and the staged file's SHA-256.
//! 3. Write and fsync each staged file (and, for a generated master, the
//!    new `controller-master.key.rewrap`); decrypt each staged envelope with
//!    the new master.
//! 4. Set the journal phase to `commit`. This is the commit point.
//! 5. Rename each staged file over its target (the master last), fsync the
//!    directories, delete the journal.
//!
//! Recovery (`rewrap --recover`, refused by [`crate::KeyStore::open`] until
//! done): a `prepare` journal rolls back (staged files deleted, the old
//! state is untouched); a `commit` journal rolls forward (remaining staged
//! files renamed after their SHA-256 is checked). Leftover `.rewrap` and
//! `.tmp` files without a journal are removed. Either way every envelope
//! ends under one master.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::at_rest::{
    decrypt_private_key, encrypt_private_key, envelope_file_text, generate_master_material, is_envelope, KeyPaths, MasterKey, MasterSource,
    MasterSpec, JWT_KEY_PURPOSE, MAX_KEY_FILE_BYTES, ROOT_KEY_PURPOSE,
};
use crate::error::KeyError;
use crate::fsio::{fsync_dir, hex, read_private, sibling, write_private};
use crate::registry;

/// The master the envelopes move to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewMaster {
    /// A new random key at the default path (`state/controller-master.key`).
    Generate,
    /// An operator key or passphrase file (set the matching environment
    /// variable before starting the controller again).
    Spec(MasterSpec),
    /// The current master (fresh nonces and salts only).
    Same,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct JournalEntry {
    target: PathBuf,
    staged: PathBuf,
    sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Journal {
    version: u32,
    phase: String,
    entries: Vec<JournalEntry>,
}

#[derive(Debug, Default)]
pub struct RewrapReport {
    pub rewrapped: Vec<PathBuf>,
    pub skipped: Vec<(PathBuf, String)>,
    pub new_master: Option<PathBuf>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recovery {
    Clean,
    RolledBack(usize),
    RolledForward(usize),
}

const STAGED: &str = ".rewrap";

/// Test hook: stop at step `n` (1 = journal written, then one step per
/// staged file, the commit, and each rename) and wait to be killed.
fn checkpoint(step: &mut u32, pause_after: Option<u32>) {
    *step += 1;
    if pause_after == Some(*step) {
        eprintln!("PAUSE {step}");
        loop {
            std::thread::sleep(std::time::Duration::from_secs(3600));
        }
    }
}

fn digest(b: &[u8]) -> String {
    hex(&Sha256::digest(b))
}

fn write_journal(paths: &KeyPaths, j: &Journal) -> Result<(), KeyError> {
    write_private(&paths.rewrap_journal(), serde_json::to_string_pretty(j).expect("json").as_bytes())
}

fn read_json(path: &Path, max: u64) -> Result<Value, KeyError> {
    let raw = read_private(path, max)?;
    serde_json::from_slice(&raw).map_err(|e| KeyError::Invalid(format!("{}: {e}", path.display())))
}

/// Re-wrap every envelope under `new`. See the module documentation.
pub fn rewrap(paths: &KeyPaths, new: NewMaster, pause_after: Option<u32>) -> Result<RewrapReport, KeyError> {
    if std::fs::symlink_metadata(paths.rewrap_journal()).is_ok() {
        return Err(KeyError::RewrapPending("a previous re-wrap did not finish; run rewrap --recover first".into()));
    }
    let mut report = RewrapReport::default();
    let old = paths.load_master_key(false)?;
    let mut new_master_file: Option<(PathBuf, Zeroizing<Vec<u8>>)> = None;
    let new_key = match &new {
        NewMaster::Same => paths.load_master_key(false)?,
        NewMaster::Spec(spec) => spec.load()?,
        NewMaster::Generate => {
            let target = paths.default_master_path();
            if paths.master_key_file.is_some() || paths.passphrase_file.is_some() {
                if std::fs::symlink_metadata(&target).is_ok() {
                    return Err(KeyError::MasterConfig(format!(
                        "{} exists but an operator master is configured; refusing to overwrite it",
                        target.display()
                    )));
                }
                report.notes.push("unset OZMA_CONTROLLER_MASTER_KEY_FILE / OZMA_CONTROLLER_KEY_PASSPHRASE_FILE before restarting".into());
            }
            let m = generate_master_material()?;
            new_master_file = Some((target, Zeroizing::new(m.to_vec())));
            MasterKey::from_raw(m, MasterSource::File)
        }
    };
    if let NewMaster::Spec(spec) = &new {
        report.notes.push(match spec {
            MasterSpec::File(p) => format!("set OZMA_CONTROLLER_MASTER_KEY_FILE={} before restarting", p.display()),
            MasterSpec::Passphrase(p) => format!("set OZMA_CONTROLLER_KEY_PASSPHRASE_FILE={} before restarting", p.display()),
        });
    }

    // 1. Decrypt and re-encrypt in memory.
    let mut staged: Vec<(PathBuf, Zeroizing<Vec<u8>>)> = Vec::new();
    for (path, purpose) in [(&paths.jwt_key, JWT_KEY_PURPOSE), (&paths.root_key(), ROOT_KEY_PURPOSE)] {
        let v = match read_private(path, MAX_KEY_FILE_BYTES) {
            Ok(raw) => serde_json::from_slice::<Value>(&raw).ok(),
            Err(KeyError::Missing(_)) => {
                report.skipped.push((path.clone(), "does not exist".into()));
                continue;
            }
            Err(e) => return Err(e),
        };
        match v.filter(is_envelope) {
            Some(env) => {
                let secret = decrypt_private_key(&env, purpose, &old)?;
                let text = envelope_file_text(&encrypt_private_key(&secret, purpose, &new_key)?)?;
                staged.push((path.clone(), Zeroizing::new(text.into_bytes())));
            }
            None => report.skipped.push((path.clone(), "not an envelope (operator raw key)".into())),
        }
    }
    let x509_dir = crate::mesh_x509::ca::dir(&paths.state_dir);
    if !crate::mesh_x509::ca::slot_files(&x509_dir).is_empty() {
        crate::mesh_x509::ca::recover(&x509_dir, &old)?;
        for path in crate::mesh_x509::ca::slot_files(&x509_dir) {
            match crate::mesh_x509::ca::rewrap_slot(&path, &old, &new_key)? {
                Some(text) => staged.push((path, Zeroizing::new(text.into_bytes()))),
                None => report.skipped.push((path, "holds no private key".into())),
            }
        }
    }
    match registry::read(&paths.registry)? {
        Some(data) if registry::needs_master(&data) => {
            let out = registry::rewrap(&data, &old, &new_key)?;
            staged.push((paths.registry.clone(), Zeroizing::new(registry::to_text(&out)?.into_bytes())));
        }
        Some(_) => report.skipped.push((paths.registry.clone(), "holds no envelopes".into())),
        None => report.skipped.push((paths.registry.clone(), "does not exist".into())),
    }
    if let Some((target, m)) = &new_master_file {
        staged.push((target.clone(), m.clone()));
    }

    // 2. Journal (prepare).
    let mut step = 0;
    let mut journal = Journal {
        version: 1,
        phase: "prepare".into(),
        entries: staged
            .iter()
            .map(|(t, data)| JournalEntry {
                target: t.clone(),
                staged: sibling(t, STAGED),
                sha256: digest(data),
            })
            .collect(),
    };
    write_journal(paths, &journal)?;
    checkpoint(&mut step, pause_after);

    // 3. Staged files, verified under the new master. A failure here rolls back.
    let staging = (|| -> Result<(), KeyError> {
        for ((target, data), e) in staged.iter().zip(&journal.entries) {
            write_private(&e.staged, data)?;
            let back = read_private(&e.staged, registry::MAX_REGISTRY_BYTES)?;
            if digest(&back) != e.sha256 {
                return Err(KeyError::Invalid(format!("{} did not read back as written", e.staged.display())));
            }
            verify_staged(paths, target, &back, &new_key)?;
            checkpoint(&mut step, pause_after);
        }
        Ok(())
    })();
    if let Err(e) = staging {
        recover(paths)?;
        return Err(e);
    }

    // 4. Commit point.
    journal.phase = "commit".into();
    write_journal(paths, &journal)?;
    checkpoint(&mut step, pause_after);

    // 5. Install.
    for e in &journal.entries {
        install(e)?;
        checkpoint(&mut step, pause_after);
    }
    finish(paths)?;
    report.rewrapped = journal.entries.iter().map(|e| e.target.clone()).collect();
    report.new_master = new_master_file.map(|(p, _)| p);
    Ok(report)
}

fn verify_staged(paths: &KeyPaths, target: &Path, data: &[u8], new_key: &MasterKey) -> Result<(), KeyError> {
    let parse = || serde_json::from_slice::<Value>(data).map_err(|e| KeyError::Invalid(format!("staged {}: {e}", target.display())));
    if target == paths.jwt_key {
        decrypt_private_key(&parse()?, JWT_KEY_PURPOSE, new_key)?;
    } else if target == paths.root_key() {
        decrypt_private_key(&parse()?, ROOT_KEY_PURPOSE, new_key)?;
    } else if target == paths.registry {
        registry::load_keys(&parse()?, Some(new_key))?;
    } else if target.parent() == Some(crate::mesh_x509::ca::dir(&paths.state_dir).as_path()) {
        crate::mesh_x509::ca::verify_slot_bytes(data, new_key, &target.display().to_string())?;
    }
    Ok(())
}

fn install(e: &JournalEntry) -> Result<(), KeyError> {
    std::fs::rename(&e.staged, &e.target)?;
    if let Some(d) = e.target.parent() {
        fsync_dir(d);
    }
    Ok(())
}

fn finish(paths: &KeyPaths) -> Result<(), KeyError> {
    std::fs::remove_file(paths.rewrap_journal())?;
    fsync_dir(&paths.state_dir);
    Ok(())
}

fn remove_if_exists(p: &Path) -> bool {
    std::fs::remove_file(p).is_ok()
}

/// Finish or undo an interrupted re-wrap.
pub fn recover(paths: &KeyPaths) -> Result<Recovery, KeyError> {
    let journal_path = paths.rewrap_journal();
    remove_if_exists(&sibling(&journal_path, ".tmp"));
    let journal: Journal = match read_json(&journal_path, 1 << 20) {
        Ok(v) => serde_json::from_value(v).map_err(|e| KeyError::Invalid(format!("{}: {e}", journal_path.display())))?,
        Err(KeyError::Missing(_)) => {
            // No journal: nothing was committed; drop any staging leftovers.
            let x509 = crate::mesh_x509::ca::dir(&paths.state_dir);
            let targets = [
                paths.jwt_key.clone(),
                paths.root_key(),
                paths.registry.clone(),
                paths.default_master_path(),
                x509.join(crate::mesh_x509::ca::CURRENT),
                x509.join(crate::mesh_x509::ca::PREVIOUS),
            ];
            let mut n = 0;
            for t in &targets {
                let s = sibling(t, STAGED);
                n += remove_if_exists(&s) as usize + remove_if_exists(&sibling(&s, ".tmp")) as usize;
            }
            return Ok(if n == 0 { Recovery::Clean } else { Recovery::RolledBack(n) });
        }
        Err(e) => return Err(e),
    };
    match journal.phase.as_str() {
        "prepare" => {
            let mut n = 0;
            for e in &journal.entries {
                n += remove_if_exists(&e.staged) as usize;
                remove_if_exists(&sibling(&e.staged, ".tmp"));
            }
            finish(paths)?;
            Ok(Recovery::RolledBack(n))
        }
        "commit" => {
            let mut n = 0;
            for e in &journal.entries {
                match std::fs::read(&e.staged) {
                    Ok(data) => {
                        if digest(&data) != e.sha256 {
                            return Err(KeyError::Invalid(format!(
                                "{} does not match the journal; leaving everything as is",
                                e.staged.display()
                            )));
                        }
                        install(e)?;
                        n += 1;
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                        // Already installed: the target must hold the staged bytes.
                        let data = std::fs::read(&e.target)?;
                        if digest(&data) != e.sha256 {
                            return Err(KeyError::Invalid(format!(
                                "{} is neither staged nor installed; leaving everything as is",
                                e.target.display()
                            )));
                        }
                    }
                    Err(err) => return Err(err.into()),
                }
            }
            finish(paths)?;
            Ok(Recovery::RolledForward(n))
        }
        other => Err(KeyError::Invalid(format!("unknown re-wrap journal phase {other}"))),
    }
}
