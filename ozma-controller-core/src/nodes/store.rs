// SPDX-License-Identifier: AGPL-3.0-only
//! Registry persistence (D4).
//!
//! One JSON file, `<state dir>/core/nodes.json`, mode `0600` (it holds node
//! tokens; at-rest encryption is C4's key store). Every write goes to a
//! temporary file in the same directory, is fsync'd, renamed over the target,
//! and the directory is fsync'd, so a crash leaves either the old or the new
//! state and never a partial file.
//!
//! Focus-only changes are written asynchronously by the registry's writer
//! thread; everything else is written before it is installed
//! ([`super::registry`], C3.1). The file always holds one complete state
//! snapshot, tagged with its [`PersistedState::generation`].
//!
//! A file that exists but cannot be parsed is an error, not an empty
//! registry: silently starting empty would drop revocation tombstones.
//!
//! [`PythonLayout`] is the reverse export to the Python controller layout
//! (`node_tokens.json`, `nodes_meta.json`) for C5 and for rollback.
//!
//! Node tokens at rest (INT-1, C4's node-token API): with a [`TokenSeal`]
//! ([`StateFile::with_seal`]) every token entry is written as
//! `{"sealed", "lookup", "source", "updated_at"}` and never as plain
//! `token`; a plain entry from an older file is accepted on load and sealed
//! on the next write. While the Python controller still reads
//! `node_tokens.json` (until C6), [`StateFile::with_legacy_tokens`] also
//! writes the plain Python-layout file after every save (a compatibility
//! flag: off once Python is a client of the core for tokens), and
//! [`StateFile::with_legacy_meta`] `nodes_meta.json` (rollback data).

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::info::NodeInfo;
use super::tokens::TokenStore;

pub const STATE_VERSION: u32 = 1;
pub const STATE_FILE: &str = "nodes.json";

/// Focus as the core owns it (`focus.active`): the active node and the
/// active scenario. Written only by [`crate::focus`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Focus {
    pub active_node_id: Option<String>,
    /// The scenario automation activated last, by ID only (definitions stay
    /// in automation). Cleared by a direct node activation (D5).
    #[serde(default)]
    pub scenario_id: Option<String>,
    /// The scenario was bound to the active node (it set focus), so it is
    /// cleared with focus when that node leaves. False for a scenario with
    /// no bound node.
    #[serde(default, skip_serializing_if = "is_false")]
    pub scenario_bound: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Per-node metadata that outlives the node (`nodes_meta.json`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NodeMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vm_guest_ip: Option<String>,
}

/// Which Python-layout files the Python controller would have written by
/// now. Python writes `node_tokens.json` on the first token change and
/// `nodes_meta.json` on the first `vm_guest_ip`; both stay afterwards.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LayoutFlags {
    #[serde(default)]
    pub node_tokens_written: bool,
    #[serde(default)]
    pub nodes_meta_written: bool,
}

/// Everything the registry persists.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PersistedState {
    pub version: u32,
    /// Nodes in registration order (the order `GET /api/v1/nodes` lists them).
    #[serde(default)]
    pub nodes: Vec<NodeInfo>,
    #[serde(default)]
    pub focus: Focus,
    #[serde(default)]
    pub tokens: TokenStore,
    #[serde(default)]
    pub meta: BTreeMap<String, NodeMeta>,
    #[serde(default)]
    pub layout: LayoutFlags,
    /// Change counter (C3.1): increases by one with every state change, so
    /// a snapshot of a later generation contains every earlier change. The
    /// file's writers use it to never replace a newer file with an older
    /// snapshot (`nodes::writer`). 0 in files written before C3.1.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub generation: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// Python-layout files, as JSON values.
#[derive(Debug, Clone, PartialEq)]
pub struct PythonLayout {
    /// `node_tokens.json` (mode 0600), when Python would have written it.
    pub node_tokens: Option<Value>,
    /// `nodes_meta.json` (mode 0644), when Python would have written it.
    pub nodes_meta: Option<Value>,
}

impl PythonLayout {
    pub fn from_state(state: &PersistedState) -> Self {
        let node_tokens = state.layout.node_tokens_written.then(|| state.tokens.python_json());
        let nodes_meta = state.layout.nodes_meta_written.then(|| {
            let m: serde_json::Map<String, Value> = state
                .meta
                .iter()
                .filter_map(|(id, meta)| meta.vm_guest_ip.as_ref().map(|ip| (id.clone(), json!({"vm_guest_ip": ip}))))
                .collect();
            Value::Object(m)
        });
        PythonLayout { node_tokens, nodes_meta }
    }

    /// Write the files into `dir` (atomically, Python's modes).
    pub fn write_to(&self, dir: &Path) -> io::Result<()> {
        fs::create_dir_all(dir)?;
        if let Some(v) = &self.node_tokens {
            let mut bytes = serde_json::to_vec_pretty(v)?;
            bytes.push(b'\n');
            atomic_write(&dir.join("node_tokens.json"), &bytes, 0o600)?;
        }
        if let Some(v) = &self.nodes_meta {
            atomic_write(&dir.join("nodes_meta.json"), &serde_json::to_vec_pretty(v)?, 0o644)?;
        }
        Ok(())
    }
}

/// Write `bytes` to `path` atomically with `mode`, fsync'ing file and directory.
pub fn atomic_write(path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("state");
    let mut suffix = [0u8; 8];
    getrandom::getrandom(&mut suffix).map_err(io::Error::other)?;
    let tmp = dir.join(format!(
        ".{name}.{}.tmp",
        suffix.iter().map(|b| format!("{b:02x}")).collect::<String>()
    ));
    let result = (|| {
        let mut f = OpenOptions::new().write(true).create_new(true).mode(mode).open(&tmp)?;
        f.set_permissions(fs::Permissions::from_mode(mode))?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)?;
        File::open(dir)?.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Seals node tokens at rest (the core key store's node-token API, C4).
/// The sealed form is bound to the node ID.
pub trait TokenSeal: Send + Sync {
    /// `(sealed, lookup)`: the sealed token and a keyed lookup digest.
    fn seal(&self, node_id: &str, token: &str) -> io::Result<(String, String)>;
    fn unseal(&self, node_id: &str, sealed: &str) -> io::Result<String>;
}

/// The registry state file under a controller state directory.
#[derive(Clone)]
pub struct StateFile {
    path: PathBuf,
    seal: Option<Arc<dyn TokenSeal>>,
    /// Also write the plain Python-layout `node_tokens.json` here.
    legacy_tokens: Option<PathBuf>,
    /// Also write the Python-layout `nodes_meta.json` here.
    legacy_meta: Option<PathBuf>,
}

impl std::fmt::Debug for StateFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StateFile")
            .field("path", &self.path)
            .field("sealed", &self.seal.is_some())
            .field("legacy_tokens", &self.legacy_tokens)
            .field("legacy_meta", &self.legacy_meta)
            .finish()
    }
}

impl StateFile {
    /// `<state_dir>/core/nodes.json`.
    pub fn in_state_dir(state_dir: &Path) -> Self {
        Self::at(state_dir.join("core").join(STATE_FILE))
    }

    pub fn at(path: impl Into<PathBuf>) -> Self {
        StateFile {
            path: path.into(),
            seal: None,
            legacy_tokens: None,
            legacy_meta: None,
        }
    }

    /// Store node tokens sealed (see the module docs).
    pub fn with_seal(mut self, seal: Arc<dyn TokenSeal>) -> Self {
        self.seal = Some(seal);
        self
    }

    /// Also write the plain Python-layout token file at `path` after every
    /// save, once Python would have written it (compatibility flag).
    pub fn with_legacy_tokens(mut self, path: impl Into<PathBuf>) -> Self {
        self.legacy_tokens = Some(path.into());
        self
    }

    /// Also write the Python-layout `nodes_meta.json` at `path` after every
    /// save, once Python would have written it (same flag as the tokens).
    pub fn with_legacy_meta(mut self, path: impl Into<PathBuf>) -> Self {
        self.legacy_meta = Some(path.into());
        self
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The stored state, `None` when no file exists yet.
    pub fn load(&self) -> io::Result<Option<PersistedState>> {
        let raw = match fs::read(&self.path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let invalid = |e: String| io::Error::new(io::ErrorKind::InvalidData, format!("{}: {e}", self.path.display()));
        let mut value: Value = serde_json::from_slice(&raw).map_err(|e| invalid(e.to_string()))?;
        if let Some(nodes) = value.pointer_mut("/tokens/nodes").and_then(Value::as_object_mut) {
            for (id, entry) in nodes.iter_mut() {
                let Some(e) = entry.as_object_mut() else { continue };
                let Some(sealed) = e.remove("sealed") else { continue };
                e.remove("lookup");
                let seal = self.seal.as_ref().ok_or_else(|| invalid(format!("token of {id} is sealed and no key store is configured")))?;
                let sealed = sealed.as_str().ok_or_else(|| invalid(format!("token of {id}: sealed is not a string")))?;
                e.insert("token".into(), Value::String(seal.unseal(id, sealed)?));
            }
        }
        let state: PersistedState = serde_json::from_value(value).map_err(|e| invalid(e.to_string()))?;
        if state.version != STATE_VERSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}: unsupported state version {}", self.path.display(), state.version),
            ));
        }
        // Tighten a file someone loosened by hand.
        let mode = fs::metadata(&self.path)?.permissions().mode() & 0o777;
        if mode != 0o600 {
            fs::set_permissions(&self.path, fs::Permissions::from_mode(0o600))?;
        }
        Ok(Some(state))
    }

    pub fn save(&self, state: &PersistedState) -> io::Result<()> {
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
        let mut value = serde_json::to_value(state)?;
        if let Some(seal) = &self.seal {
            if let Some(nodes) = value.pointer_mut("/tokens/nodes").and_then(Value::as_object_mut) {
                for (id, entry) in nodes.iter_mut() {
                    let Some(e) = entry.as_object_mut() else { continue };
                    let Some(Value::String(token)) = e.remove("token") else { continue };
                    let (sealed, lookup) = seal.seal(id, &token)?;
                    e.insert("sealed".into(), Value::String(sealed));
                    e.insert("lookup".into(), Value::String(lookup));
                }
            }
        }
        let mut bytes = serde_json::to_vec_pretty(&value)?;
        bytes.push(b'\n');
        atomic_write(&self.path, &bytes, 0o600)?;
        if self.legacy_tokens.is_some() || self.legacy_meta.is_some() {
            let layout = PythonLayout::from_state(state);
            if let (Some(path), Some(v)) = (&self.legacy_tokens, &layout.node_tokens) {
                let mut bytes = serde_json::to_vec_pretty(v)?;
                bytes.push(b'\n');
                atomic_write(path, &bytes, 0o600)?;
            }
            if let (Some(path), Some(v)) = (&self.legacy_meta, &layout.nodes_meta) {
                atomic_write(path, &serde_json::to_vec_pretty(v)?, 0o644)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nodes::tokens::TokenSource;

    #[test]
    fn round_trip_is_lossless_and_private() {
        let dir = tempfile::tempdir().unwrap();
        let file = StateFile::in_state_dir(dir.path());
        assert!(file.load().unwrap().is_none());
        let mut state = PersistedState {
            version: STATE_VERSION,
            ..Default::default()
        };
        state.nodes.push(NodeInfo::new("n", "192.0.2.1"));
        state.focus.active_node_id = Some("n".into());
        state.tokens.set("n", "t", TokenSource::Registration, 1.5);
        file.save(&state).unwrap();
        assert_eq!(file.load().unwrap().unwrap(), state);
        let mode = fs::metadata(file.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let leftovers: Vec<_> = fs::read_dir(file.path().parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
    }

    /// A reversible stand-in for the key store's sealer.
    struct Rot;

    impl TokenSeal for Rot {
        fn seal(&self, node_id: &str, token: &str) -> io::Result<(String, String)> {
            Ok((format!("{node_id}|{}", token.chars().rev().collect::<String>()), format!("lookup-{}", token.len())))
        }
        fn unseal(&self, node_id: &str, sealed: &str) -> io::Result<String> {
            let (n, t) = sealed.split_once('|').ok_or_else(|| io::Error::other("bad"))?;
            if n != node_id {
                return Err(io::Error::other("bound to another node"));
            }
            Ok(t.chars().rev().collect())
        }
    }

    #[test]
    fn sealed_tokens_and_the_legacy_plain_file() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("node_tokens.json");
        let file = StateFile::in_state_dir(dir.path()).with_seal(Arc::new(Rot)).with_legacy_tokens(&legacy);
        let mut state = PersistedState {
            version: STATE_VERSION,
            ..Default::default()
        };
        state.tokens.set("n", "secret-token", TokenSource::Rotation, 1.5);
        file.save(&state).unwrap();
        // Not written before Python would have written it.
        assert!(!legacy.exists());
        let raw = fs::read_to_string(file.path()).unwrap();
        assert!(!raw.contains("secret-token"), "token at rest in plain text: {raw}");
        assert!(raw.contains("\"sealed\"") && raw.contains("\"lookup\""));
        assert_eq!(file.load().unwrap().unwrap(), state);
        // Without the key store a sealed file is an error, not an empty store.
        assert!(StateFile::in_state_dir(dir.path()).load().is_err());
        state.layout.node_tokens_written = true;
        file.save(&state).unwrap();
        let plain: Value = serde_json::from_slice(&fs::read(&legacy).unwrap()).unwrap();
        assert_eq!(plain["nodes"]["n"]["token"], "secret-token");
        assert_eq!(fs::metadata(&legacy).unwrap().permissions().mode() & 0o777, 0o600);
        // A plain entry from an older file loads and is sealed on the next write.
        StateFile::in_state_dir(dir.path()).save(&state).unwrap();
        assert_eq!(file.load().unwrap().unwrap(), state);
        file.save(&state).unwrap();
        assert!(!fs::read_to_string(file.path()).unwrap().contains("secret-token"));
    }

    #[test]
    fn corrupt_file_is_an_error_not_an_empty_registry() {
        let dir = tempfile::tempdir().unwrap();
        let file = StateFile::in_state_dir(dir.path());
        fs::create_dir_all(file.path().parent().unwrap()).unwrap();
        fs::write(file.path(), b"{not json").unwrap();
        assert!(file.load().is_err());
    }

    #[test]
    fn python_layout_export() {
        let mut state = PersistedState {
            version: STATE_VERSION,
            ..Default::default()
        };
        assert_eq!(PythonLayout::from_state(&state).node_tokens, None);
        state.tokens.set("n", "t", TokenSource::Enrollment, 2.0);
        state.tokens.clear("m");
        state.layout.node_tokens_written = true;
        state.meta.insert("vm".into(), NodeMeta { vm_guest_ip: Some("10.0.0.42".into()) });
        state.layout.nodes_meta_written = true;
        let layout = PythonLayout::from_state(&state);
        assert_eq!(
            layout.node_tokens.unwrap(),
            json!({"version": 1, "nodes": {"n": {"token": "t", "source": "enrollment", "updated_at": 2.0}}, "revoked": ["m"]})
        );
        assert_eq!(layout.nodes_meta.unwrap(), json!({"vm": {"vm_guest_ip": "10.0.0.42"}}));
    }
}
