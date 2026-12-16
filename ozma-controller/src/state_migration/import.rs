// SPDX-License-Identifier: AGPL-3.0-only
//! `ozma-controller state import` (C5): see the module docs in `mod.rs`.

use std::collections::BTreeMap;
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{bail, Context};
use ozma_controller_core::nodes::store::{LayoutFlags, PersistedState, StateFile, STATE_VERSION};
use ozma_controller_keystore::mesh_x509::MeshCaX509Options;
use ozma_controller_keystore::signing::CoreKey;
use ozma_controller_keystore::{KeyStore, KeyStoreOptions};
use serde_json::{json, Value};

use super::legacy::{self, Snapshot, SourcePaths};
use super::{
    absent_or_empty, core_key_paths, exchange, fsync_tree, pause, private_dir, rename_noreplace, sha256_hex, stamp, tree_digest,
    walk, write_new, BACKUPS_DIR, CORE_DIR, MANIFEST,
};
use crate::core_nodes::KeystoreSeal;

pub const MANIFEST_FORMAT: &str = "ozma-core-import";
const STAGING_PREFIX: &str = ".import-";

pub struct ImportOptions {
    pub from: PathBuf,
    pub state: PathBuf,
    pub node_token_store: PathBuf,
    pub mesh_ca_dir: PathBuf,
    pub force: bool,
}

/// SHA-256 over every source file (name and bytes, by name).
fn source_digest(snap: &Snapshot) -> String {
    let mut files: Vec<_> = snap.files.iter().collect();
    files.sort_by(|a, b| a.name.cmp(&b.name));
    let mut buf = Vec::new();
    for f in files {
        buf.extend((f.name.len() as u64).to_be_bytes());
        buf.extend(f.name.as_bytes());
        buf.extend((f.bytes.len() as u64).to_be_bytes());
        buf.extend(f.bytes.iter());
    }
    sha256_hex(&buf)
}

/// An exclusive lock on the state directory (`flock` on the directory
/// itself, so no lock file is created).
struct DirLock(#[allow(dead_code)] std::fs::File);

fn lock_dir(dir: &Path) -> anyhow::Result<DirLock> {
    let f = std::fs::File::open(dir).with_context(|| format!("open {}", dir.display()))?;
    // SAFETY: flock on a descriptor we own.
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        bail!("{} is locked by another state import or export", dir.display());
    }
    Ok(DirLock(f))
}

/// Move staging directories a killed run left behind into the backups.
fn recover_interrupted(state: &Path) -> anyhow::Result<Vec<String>> {
    let mut moved = Vec::new();
    for e in std::fs::read_dir(state)? {
        let e = e?;
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with(STAGING_PREFIX) && e.file_type()?.is_dir() {
            let dest = state.join(BACKUPS_DIR).join(format!("interrupted{name}"));
            private_dir(&state.join(BACKUPS_DIR))?;
            rename_noreplace(&e.path(), &dest)?;
            moved.push(dest.display().to_string());
        }
    }
    Ok(moved)
}

fn read_manifest(core: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(core.join(MANIFEST)).ok()?).ok()
}

/// Chmod every file 0600 and every directory 0700 under `root`.
fn tighten(root: &Path) -> anyhow::Result<()> {
    for (p, is_dir) in walk(root)? {
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(if is_dir { 0o700 } else { 0o600 }))?;
    }
    std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

pub(super) fn key_store(core: &Path, x509: bool) -> anyhow::Result<KeyStore> {
    KeyStore::open(
        core_key_paths(core),
        KeyStoreOptions {
            mesh_ca_x509: MeshCaX509Options {
                enabled: x509,
                legacy_dir: None,
                create_if_missing: false,
            },
            ..KeyStoreOptions::default()
        },
    )
    .map_err(|e| anyhow::anyhow!("the key store does not open on the imported keys: {e}"))
}

pub(super) fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

pub fn import(o: &ImportOptions) -> anyhow::Result<Value> {
    // 1. Read and validate everything; nothing is written before this passes.
    let snap = legacy::read(&SourcePaths {
        from: &o.from,
        node_tokens: &o.node_token_store,
        mesh_ca_dir: &o.mesh_ca_dir,
    })?;
    let digest = source_digest(&snap);
    let core = o.state.join(CORE_DIR);

    // 2. Idempotence and the overwrite rule.
    if !absent_or_empty(&core)? {
        if let Some(m) = read_manifest(&core) {
            let (now, _) = tree_digest(&core, &[MANIFEST])?;
            if m.get("source_sha256").and_then(Value::as_str) == Some(digest.as_str()) && m.get("core_sha256").and_then(Value::as_str) == Some(now.as_str()) {
                // A run killed after its swap leaves its staging directory.
                let _lock = lock_dir(&o.state)?;
                let interrupted = recover_interrupted(&o.state)?;
                return Ok(json!({
                    "result": "unchanged",
                    "detail": "this source was imported already and the core state is unchanged since",
                    "state": core,
                    "imported_at": m.get("imported_at"),
                    "interrupted_runs_moved": interrupted,
                }));
            }
        }
        if !o.force {
            bail!(
                "{} already holds core state (a different source, or the core changed it since the import); pass --force to replace it (the current state moves to the backup)",
                core.display()
            );
        }
    }

    let state_existed = o.state.exists();
    let backups_existed = o.state.join(BACKUPS_DIR).exists();
    private_dir(&o.state)?;
    let _lock = lock_dir(&o.state)?;
    let interrupted = recover_interrupted(&o.state)?;
    let ts = stamp();
    let backup = o.state.join(BACKUPS_DIR).join(format!("import-{ts}"));
    let staging_root = o.state.join(format!("{STAGING_PREFIX}{ts}"));
    let staging = staging_root.join(CORE_DIR);
    let built = build(o, &snap, &digest, &backup, &staging_root);
    let (manifest, created, notes) = match built {
        Ok(b) => b,
        Err(e) => {
            // Nothing of this run stays: the staging directory, its backup
            // and the directories it created.
            let _ = std::fs::remove_dir_all(&staging_root);
            let _ = std::fs::remove_dir_all(&backup);
            if !backups_existed {
                let _ = std::fs::remove_dir(o.state.join(BACKUPS_DIR));
            }
            if !state_existed {
                let _ = std::fs::remove_dir(&o.state);
            }
            return Err(e);
        }
    };

    // 6. Swap it in.
    let replaced = if absent_or_empty(&core)? {
        if core.exists() {
            std::fs::remove_dir(&core).with_context(|| format!("remove the empty {}", core.display()))?;
        }
        rename_noreplace(&staging, &core)?;
        None
    } else {
        exchange(&staging, &core)?;
        Some(staging.clone())
    };
    std::fs::File::open(&o.state)?.sync_all()?;
    pause("swapped");
    let mut replaced_to = Value::Null;
    if let Some(old) = replaced {
        let dest = backup.join("core-replaced");
        rename_noreplace(&old, &dest)?;
        replaced_to = json!(dest);
    }
    std::fs::remove_dir(&staging_root).with_context(|| format!("remove {}", staging_root.display()))?;
    std::fs::File::open(&o.state)?.sync_all()?;
    std::fs::File::open(&backup)?.sync_all()?;

    Ok(json!({
        "result": "imported",
        "state": core,
        "backup": backup,
        "replaced_state_moved_to": replaced_to,
        "interrupted_runs_moved": interrupted,
        "counts": manifest["counts"],
        "created": created,
        "normalised": notes,
        "not_core_state_left_in_place": snap.not_core,
    }))
}

/// Steps 3 to 5: the backup, the staged state and its checks. Returns the
/// manifest, the files the core created and the normalisations.
fn build(o: &ImportOptions, snap: &Snapshot, digest: &str, backup: &Path, staging_root: &Path) -> anyhow::Result<(Value, Vec<String>, Vec<String>)> {
    // 3. Backup of exactly the bytes validated above.
    let legacy_copy = backup.join("legacy");
    let mut files_manifest = BTreeMap::new();
    for f in &snap.files {
        write_new(&legacy_copy.join(&f.name), &f.bytes, 0o600)?;
        files_manifest.insert(f.name.clone(), json!({"sha256": sha256_hex(&f.bytes), "source": f.path, "bytes": f.bytes.len()}));
    }
    write_new(
        &backup.join("manifest.json"),
        &serde_json::to_vec_pretty(&json!({"from": o.from, "source_sha256": digest, "files": files_manifest}))?,
        0o600,
    )?;
    fsync_tree(backup)?;
    pause("backup");

    // 4. Build the new state in a staging directory.
    let staging = staging_root.join(CORE_DIR);
    private_dir(&staging)?;
    let mut copied = 0;
    for f in snap.files.iter() {
        if let Some(rel) = &f.core_rel {
            write_new(&staging.join(rel), &f.bytes, 0o600)?;
            copied += 1;
            if copied == 1 {
                pause("staging");
            }
        }
    }
    let x509 = snap.mesh_ca.is_some() || snap.core_x509;
    let keys = key_store(&staging, x509)?;
    let mut notes: Vec<String> = snap.tokens_normalised.clone();
    let mut x509_source = Value::Null;
    match (&snap.mesh_ca, snap.core_x509) {
        (Some(src), true) => {
            let core_ca = keys.mesh_ca_x509().map_err(|e| anyhow::anyhow!("state/mesh-ca-x509: {e}"))?;
            let core_id = core_ca.as_ref().map(|s| s.current.key_id());
            if core_id.as_deref() != Some(src.key_id.as_str()) {
                bail!(
                    "the core's X.509 mesh CA (state/mesh-ca-x509) and the legacy mesh CA directory hold different current CAs (Python's MeshCaIssuer rotated after the core imported it); resolve which is current before importing"
                );
            }
            x509_source = json!("core store (matches the legacy directory)");
        }
        (Some(src), false) => {
            let imp = keys
                .mesh_ca_x509_import(&legacy_copy.join("mesh_ca"), false)
                .map_err(|e| anyhow::anyhow!("mesh CA import (C4.1): {e}"))?;
            if imp.key_id != src.key_id || imp.previous_key_id != src.previous_key_id {
                bail!("the mesh CA imported from the backup differs from the one validated (the source changed during the import)");
            }
            if imp.from_staged {
                notes.push("mesh_ca: the staged pair (mesh-ca.next.*) is current, as MeshCaIssuer installs it on start".into());
            }
            x509_source = json!("legacy directory (C4.1 import)");
        }
        (None, true) => x509_source = json!("core store"),
        (None, false) => {}
    }

    let mut state = PersistedState {
        version: STATE_VERSION,
        tokens: snap.tokens.clone(),
        meta: snap.meta.clone(),
        layout: LayoutFlags {
            node_tokens_written: snap.node_tokens_present,
            nodes_meta_written: snap.nodes_meta_present,
        },
        ..Default::default()
    };
    if let Some(sc) = &snap.sidecar {
        state.nodes = sc.nodes.clone();
        state.focus = sc.focus.clone();
        state.generation = sc.generation;
        if let Some(active) = &state.focus.active_node_id {
            if !state.nodes.iter().any(|n| &n.id == active) {
                notes.push("focus: the active node is not in the registry; focus cleared".into());
                state.focus = Default::default();
            }
        }
        for (name, want) in &sc.python_files {
            let now = snap.file(name).map(|f| sha256_hex(&f.bytes));
            if now.as_deref() != Some(want.as_str()) {
                notes.push(format!("{name} changed since the export (the Python controller ran); its current content is imported"));
            }
        }
    }
    let sealer = keys.node_tokens().map_err(|e| anyhow::anyhow!("key store node-token key: {e}"))?;
    let nodes_file = StateFile::at(staging.join(ozma_controller_core::nodes::store::STATE_FILE)).with_seal(Arc::new(KeystoreSeal(sealer)));
    nodes_file.save(&state).context("write the core node registry state")?;
    let settings_keys = match snap.sidecar.as_ref().and_then(|s| s.settings.as_ref()) {
        Some(s) => {
            write_new(&staging.join("settings.json"), &serde_json::to_vec_pretty(s)?, 0o600)?;
            s.get("keys").and_then(Value::as_object).map_or(0, |k| k.len())
        }
        None => 0,
    };
    drop(keys);

    // 5. Open the staged state as the core does and compare with the source.
    let keys = key_store(&staging, x509)?;
    if let Some(u) = &snap.users {
        let n = ozma_controller_auth::users::UserStore::open(staging.join("users.json")).list().len();
        if n != u.users {
            bail!("users.json: the core loads {n} users of {}", u.users);
        }
    }
    let sealer = keys.node_tokens().map_err(|e| anyhow::anyhow!("key store node-token key: {e}"))?;
    let loaded = StateFile::at(nodes_file.path()).with_seal(Arc::new(KeystoreSeal(sealer))).load()?;
    if loaded.as_ref() != Some(&state) {
        bail!("the staged node registry state does not read back as written");
    }
    crate::core_settings::SettingsStore::open(staging_root, BTreeMap::new()).context("staged settings store")?;
    let zk = keys.zk().status();
    if zk.get("has_blob") == Some(&json!(true)) && zk.get("blob_valid") != Some(&json!(true)) {
        bail!("key_data/key.json is not a key store blob the core accepts");
    }
    let x509_now = keys.mesh_ca_x509().map_err(|e| anyhow::anyhow!("staged X.509 mesh CA: {e}"))?;
    if snap.mesh_ca.as_ref().map(|m| m.key_id.clone()) != x509_now.as_ref().map(|s| s.current.key_id()) && snap.mesh_ca.is_some() {
        bail!("the staged X.509 mesh CA is not the source's");
    }
    for f in &snap.files {
        if let Some(rel) = &f.core_rel {
            let now = std::fs::read(staging.join(rel)).with_context(|| format!("staged {rel}"))?;
            if now[..] != f.bytes[..] {
                bail!("opening the key store changed the staged copy of {rel}");
            }
        }
    }
    let jwt_keys = keys.jwt().keys(now_secs()).len();
    let jwt_kid = keys.jwt().current_kid();
    let report_keys = json!({
        "jwt_kid": jwt_kid,
        "jwt_keys": jwt_keys,
        "jwt_revocation_list": snap.file("state/controller-jwt.key.revoked.json").is_some(),
        "controller_identity": keys.has_key(CoreKey::ControllerIdentity),
        "mesh_ca_ed25519": keys.has_key(CoreKey::MeshCa),
        "mesh_registry_paired_nodes": snap.mesh_registry_nodes,
        "key_store": {"method": zk.get("method"), "state": zk.get("state"), "has_blob": zk.get("has_blob")},
        "master": if snap.file("state/controller-master.key").is_some() { "state/controller-master.key (copied)" } else { "external (OZMA_CONTROLLER_MASTER_KEY_FILE / OZMA_CONTROLLER_KEY_PASSPHRASE_FILE) or created" },
    });
    let mesh_ca_report = match (&snap.mesh_ca, &x509_now) {
        (_, Some(s)) => json!({
            "key_id": s.current.key_id(),
            "previous_key_id": s.previous.as_ref().map(|p| p.ca.key_id()),
            "previous_key": s.previous.as_ref().is_some_and(|p| p.ca.has_key()),
            "from": x509_source,
            "legacy_previous_key": snap.mesh_ca.as_ref().map(|m| m.previous_key),
            "legacy_from_staged": snap.mesh_ca.as_ref().map(|m| m.from_staged),
        }),
        _ => Value::Null,
    };
    drop(keys);
    tighten(&staging)?;
    let sources: Vec<&str> = snap.files.iter().filter_map(|f| f.core_rel.as_deref()).collect();
    let (core_sha256, names) = tree_digest(&staging, &[MANIFEST])?;
    let created: Vec<&String> = names.iter().filter(|n| !sources.contains(&n.as_str())).collect();
    let mut by_source: BTreeMap<&str, usize> = BTreeMap::new();
    for e in state.tokens.nodes.values() {
        *by_source.entry(e.source.as_str()).or_default() += 1;
    }
    let counts = json!({
        "users": snap.users,
        "node_tokens": {"tokens": state.tokens.nodes.len(), "revoked": state.tokens.revoked.len(), "by_source": by_source},
        "nodes_meta": state.meta.len(),
        "registry": {"nodes": state.nodes.len(), "focus": state.focus.active_node_id.is_some(), "scenario": state.focus.scenario_id.is_some(), "from_export": snap.sidecar.is_some()},
        "settings": {"keys": settings_keys, "read_through_in_place": crate::core_settings::legacy_values(&o.from).len()},
        "keys": report_keys,
        "mesh_ca_x509": mesh_ca_report,
        "sessions": "none: neither controller persists login sessions",
        "resource_owners": "none: entries belong to a capability generation and are re-registered when capabilities start (RES-10)",
        "extension_registrations": "none: registrations belong to a capability generation (extensions.register)",
        "node_ids_not_one_segment": snap.node_ids_not_one_segment,
    });
    let manifest = json!({
        "format": MANIFEST_FORMAT,
        "version": 1,
        "imported_at": ozma_controller_keystore::mesh_x509::format_timestamp(now_secs()),
        "from": o.from,
        "source_sha256": digest,
        "core_sha256": core_sha256,
        "backup": backup,
        "counts": counts,
    });
    write_new(&staging.join(MANIFEST), &serde_json::to_vec_pretty(&manifest)?, 0o600)?;
    fsync_tree(staging_root)?;
    pause("staged");
    Ok((manifest, created.into_iter().cloned().collect(), notes))
}
