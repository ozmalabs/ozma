// SPDX-License-Identifier: AGPL-3.0-only
//! `ozma-controller state export` (C5): the core state as a Python
//! controller directory main.py loads unchanged.
//!
//! | Written | From | Python reader |
//! |---|---|---|
//! | `users.json` | the core's copy, byte for byte | `UserManager` |
//! | `node_tokens.json` (0600) | registry tokens and tombstones, rendered as `NodeTokenStore._save` writes | `NodeTokenStore` |
//! | `nodes_meta.json` (0644) | registry `vm_guest_ip`s, as `AppState._save_meta` writes | `AppState` (relative to its working directory) |
//! | `state/controller-master.key`, `state/controller-jwt.key` | byte for byte | `key_at_rest`, `auth.load_jwt_keypair` |
//! | `mesh_registry.json`, `key_data/*` | byte for byte | `pairing.MeshCA`, `key_store.KeyStore` |
//! | `mesh_ca/` | C4.1's reverse export | `mesh_ca.MeshCaIssuer` (`OZMA_MESH_CA_DIR`, default `<controller>/mesh_ca`) |
//! | `state/controller-jwt.key.{ring,revoked}.json`, `state/controller-keystore.{key,json}` | byte for byte (core only; Python never reads them) | — |
//! | `ozma-core-export.json` (0600) | node records, focus, settings (core only) | — |

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{bail, Context};
use ozma_controller_core::nodes::store::{PersistedState, StateFile, STATE_FILE, STATE_VERSION};
use ozma_controller_keystore::at_rest::{JWT_KEY_FILENAME, MASTER_KEY_FILENAME, REGISTRY_FILENAME, ROOT_KEY_FILENAME, ROOT_META_FILENAME};
use ozma_controller_keystore::mesh_x509::ca;
use serde_json::{json, Value};

use super::import::key_store;
use super::legacy::{read_file, KEY_DATA_FILES};
use super::{absent_or_empty, core_key_paths, fsync_tree, private_dir, pyformat, rename_noreplace, sha256_hex, stamp, write_new, CORE_DIR, SIDECAR, SIDECAR_FORMAT};
use crate::core_nodes::KeystoreSeal;

pub struct ExportOptions {
    pub state: PathBuf,
    pub to: PathBuf,
}

pub fn export(o: &ExportOptions) -> anyhow::Result<Value> {
    let core = o.state.join(CORE_DIR);
    if !core.is_dir() {
        bail!("{} holds no core state", core.display());
    }
    if !absent_or_empty(&o.to)? {
        bail!("{} exists and is not empty; export into a new directory", o.to.display());
    }
    let paths = core_key_paths(&core);
    if std::fs::symlink_metadata(&paths.jwt_key).is_err() {
        // Opening the key store would generate one.
        bail!("{} has no JWT signing key; not an imported core state", core.display());
    }
    let x509 = ca::exists(&ca::dir(&paths.state_dir));
    let keys = key_store(&core, x509)?;
    let nodes_path = core.join(STATE_FILE);
    let state = if nodes_path.exists() {
        let mut file = StateFile::at(&nodes_path);
        if paths.root_key().exists() {
            let sealer = keys.node_tokens().map_err(|e| anyhow::anyhow!("key store node-token key: {e}"))?;
            file = file.with_seal(Arc::new(KeystoreSeal(sealer)));
        }
        file.load()?.unwrap_or_default()
    } else {
        PersistedState {
            version: STATE_VERSION,
            ..Default::default()
        }
    };
    let settings: Option<Value> = match read_file(&core.join("settings.json"))? {
        Some(b) => Some(serde_json::from_slice(&b).context("settings.json")?),
        None => None,
    };

    let parent = o.to.parent().filter(|p| !p.as_os_str().is_empty()).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    let name = o.to.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "export".into());
    let staging = parent.join(format!(".{name}.export-{}", stamp()));
    private_dir(&staging)?;
    let result = (|| -> anyhow::Result<Value> {
        let mut copied = Vec::new();
        let mut rels: Vec<String> = vec!["users.json".into(), REGISTRY_FILENAME.into()];
        for n in [MASTER_KEY_FILENAME, JWT_KEY_FILENAME, ROOT_KEY_FILENAME, ROOT_META_FILENAME] {
            rels.push(format!("state/{n}"));
        }
        rels.push(format!("state/{JWT_KEY_FILENAME}.ring.json"));
        rels.push(format!("state/{JWT_KEY_FILENAME}.revoked.json"));
        rels.extend(KEY_DATA_FILES.iter().map(|n| format!("key_data/{n}")));
        let mut python_files = serde_json::Map::new();
        for rel in rels {
            if let Some(bytes) = read_file(&core.join(&rel))? {
                write_new(&staging.join(&rel), &bytes, 0o600)?;
                if rel == "users.json" {
                    python_files.insert(rel.clone(), json!(sha256_hex(&bytes)));
                }
                copied.push(rel);
            }
        }
        if state.layout.node_tokens_written || !state.tokens.nodes.is_empty() || !state.tokens.revoked.is_empty() {
            let text = pyformat::node_tokens(&state.tokens)?;
            write_new(&staging.join("node_tokens.json"), text.as_bytes(), 0o600)?;
            python_files.insert("node_tokens.json".into(), json!(sha256_hex(text.as_bytes())));
        }
        if state.layout.nodes_meta_written || !state.meta.is_empty() {
            let text = pyformat::nodes_meta(&state.meta)?;
            write_new(&staging.join("nodes_meta.json"), text.as_bytes(), 0o644)?;
            python_files.insert("nodes_meta.json".into(), json!(sha256_hex(text.as_bytes())));
        }
        let mut mesh_ca = Value::Null;
        if x509 {
            let written = keys
                .mesh_ca_x509_export(&staging.join("mesh_ca"), false)
                .map_err(|e| anyhow::anyhow!("mesh CA export (C4.1): {e}"))?;
            let s = keys.mesh_ca_x509().map_err(|e| anyhow::anyhow!("X.509 mesh CA: {e}"))?;
            mesh_ca = json!({
                "files": written.len(),
                "key_id": s.as_ref().map(|s| s.current.key_id()),
                "previous_key_id": s.as_ref().and_then(|s| s.previous.as_ref().map(|p| p.ca.key_id())),
            });
        }
        let mut sidecar = json!({
            "format": SIDECAR_FORMAT,
            "version": 1,
            "registry": {"nodes": state.nodes, "focus": state.focus, "generation": state.generation},
            "python_files": python_files,
        });
        if let Some(s) = &settings {
            sidecar["settings"] = s.clone();
        }
        let mut bytes = serde_json::to_vec_pretty(&sidecar)?;
        bytes.push(b'\n');
        write_new(&staging.join(SIDECAR), &bytes, 0o600)?;
        fsync_tree(&staging)?;
        Ok(json!({
            "copied": copied,
            "node_tokens": {"tokens": state.tokens.nodes.len(), "revoked": state.tokens.revoked.len()},
            "nodes_meta": state.meta.len(),
            "registry_nodes_in_sidecar": state.nodes.len(),
            "focus_in_sidecar": state.focus.active_node_id.is_some(),
            "settings_keys_in_sidecar": settings.as_ref().and_then(|s| s.get("keys")).and_then(Value::as_object).map_or(0, |k| k.len()),
            "mesh_ca": mesh_ca,
        }))
    })();
    let counts = match result {
        Ok(c) => c,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e);
        }
    };
    if o.to.exists() {
        std::fs::remove_dir(&o.to).with_context(|| format!("remove the empty {}", o.to.display()))?;
    }
    rename_noreplace(&staging, &o.to)?;
    std::fs::File::open(&parent)?.sync_all()?;
    Ok(json!({
        "result": "exported",
        "to": o.to,
        "counts": counts,
        "not_representable_in_python": [
            "node records, owners, shares, seat configuration (Python keeps no registry across restarts, D4): in ozma-core-export.json",
            "focus and the active scenario (D4): in ozma-core-export.json",
            "settings written through settings.set (Python reads its environment): in ozma-core-export.json",
            "JWT rotation ring and deny-list (D3: Python verifies only the current key and revokes nothing): kept beside the key, ignored by Python",
        ],
    }))
}
