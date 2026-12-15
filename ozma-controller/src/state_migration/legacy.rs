// SPDX-License-Identifier: AGPL-3.0-only
//! Reading and validating the Python controller's core state (C5).
//!
//! Every file is read once; validation and the copy use the same bytes.
//! The rules are stricter than the Python loaders, which skip what they do
//! not understand (`UserManager._load` drops entries without `id`,
//! `NodeTokenStore._load` drops entries without a token, `AppState` treats
//! a corrupt `nodes_meta.json` as empty): an import that silently dropped
//! a user, a token or a tombstone would not be lossless, so each of those
//! is an error naming the file and the field. Error messages never quote a
//! value.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context};
use ozma_controller_core::nodes::info::NodeInfo;
use ozma_controller_core::nodes::store::{Focus, NodeMeta};
use ozma_controller_core::nodes::tokens::{TokenEntry, TokenSource, TokenStore};
use ozma_controller_keystore::at_rest::{
    JWT_KEY_FILENAME, MASTER_KEY_FILENAME, REGISTRY_FILENAME, REWRAP_JOURNAL_FILENAME, ROOT_KEY_FILENAME, ROOT_META_FILENAME,
};
use ozma_controller_keystore::mesh_x509::ca;
use serde_json::{Map, Value};
use zeroize::Zeroizing;

use super::SIDECAR_FORMAT;

/// Largest source file read.
const MAX_FILE: u64 = 16 * 1024 * 1024;

pub const USER_FIELDS: [&str; 9] = [
    "id",
    "username",
    "display_name",
    "email",
    "connect_account_id",
    "role",
    "created_at",
    "last_seen",
    "password_hash",
];
pub const ZONE_FIELDS: [&str; 4] = ["id", "owner_user_id", "name", "subdomain"];
pub const ROLES: [&str; 3] = ["owner", "member", "guest"];
pub const KEY_DATA_FILES: [&str; 3] = ["key.json", "unlock_state.json", "blob_auth.key"];
/// `mesh_ca.py`'s files.
pub const MESH_CA_FILES: [&str; 7] = [
    ca::legacy::CERT,
    ca::legacy::KEY,
    ca::legacy::NEXT_CERT,
    ca::legacy::NEXT_KEY,
    ca::legacy::PREVIOUS_CERT,
    ca::legacy::PREVIOUS_KEY,
    ca::legacy::ROTATION,
];
/// Files in a controller directory that are not core state (their owner
/// migrates them at its own cut); reported, never read.
pub const NOT_CORE: [(&str, &str); 6] = [
    ("scenarios.json", "automation (scenario definitions)"),
    ("mesh_network.json", "mesh-connect (WireGuard mesh)"),
    ("idp_config.json", "identity-services (operator configuration, read through by the core in place)"),
    ("audit_logs", "audit log (the core appends in place, C7)"),
    ("controller.json", "controller configuration"),
    ("controls.yaml", "control-surfaces"),
];

/// One source file as read.
pub struct SourceFile {
    /// Name in the backup and the manifest (`/`-separated, relative to the
    /// controller directory, or `mesh_ca/<file>`, `node_tokens.json`).
    pub name: String,
    pub path: PathBuf,
    pub bytes: Zeroizing<Vec<u8>>,
    /// Copied byte for byte to this path under the core directory.
    pub core_rel: Option<String>,
}

#[derive(Debug, Default, Clone, serde::Serialize)]
pub struct UsersSummary {
    pub users: usize,
    pub by_role: BTreeMap<String, usize>,
    /// With a password record in the pinned Argon2id form.
    pub with_password: usize,
    /// With a non-empty record in another form (refused at login by both
    /// controllers; carried unchanged).
    pub unusable_password_records: usize,
    pub with_email: usize,
    pub with_connect_account: usize,
    pub zone: bool,
}

/// The export's sidecar, parsed.
pub struct Sidecar {
    pub nodes: Vec<NodeInfo>,
    pub focus: Focus,
    pub generation: u64,
    /// `{version, keys}` of the settings store, when it held keys.
    pub settings: Option<Value>,
    pub python_files: BTreeMap<String, String>,
}

/// What a legacy mesh CA directory holds.
pub struct MeshCaSource {
    pub key_id: String,
    pub previous_key_id: Option<String>,
    pub previous_key: bool,
    pub from_staged: bool,
}

/// Everything read from the source.
pub struct Snapshot {
    pub files: Vec<SourceFile>,
    pub users: Option<UsersSummary>,
    pub tokens: TokenStore,
    pub node_tokens_present: bool,
    /// Normalisations applied to `node_tokens.json`.
    pub tokens_normalised: Vec<String>,
    pub meta: BTreeMap<String, NodeMeta>,
    pub nodes_meta_present: bool,
    pub sidecar: Option<Sidecar>,
    pub mesh_ca: Option<MeshCaSource>,
    /// The source has the core's X.509 store (`state/mesh-ca-x509/`).
    pub core_x509: bool,
    pub mesh_registry_nodes: Option<usize>,
    /// Node IDs that fail NODE-ID-SEGMENT (reported, as core.json asks).
    pub node_ids_not_one_segment: usize,
    pub not_core: Vec<String>,
}

impl Snapshot {
    pub fn file(&self, name: &str) -> Option<&SourceFile> {
        self.files.iter().find(|f| f.name == name)
    }
}

/// Where the source lives.
pub struct SourcePaths<'a> {
    pub from: &'a Path,
    pub node_tokens: &'a Path,
    pub mesh_ca_dir: &'a Path,
}

/// Read a regular file (no symlinks), `None` when missing.
pub fn read_file(path: &Path) -> anyhow::Result<Option<Zeroizing<Vec<u8>>>> {
    let md = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("stat {}", path.display())),
    };
    if md.file_type().is_symlink() {
        bail!("{} is a symlink; import the file it points to instead", path.display());
    }
    if !md.is_file() {
        bail!("{} is not a regular file", path.display());
    }
    if md.len() > MAX_FILE {
        bail!("{} is larger than {MAX_FILE} bytes", path.display());
    }
    Ok(Some(Zeroizing::new(std::fs::read(path).with_context(|| format!("read {}", path.display()))?)))
}

fn parse_json(name: &str, bytes: &[u8]) -> anyhow::Result<Value> {
    // serde_json's message names the line and column, never the content.
    serde_json::from_slice(bytes).map_err(|e| anyhow::anyhow!("{name} is not valid JSON ({e})"))
}

fn unknown_fields(name: &str, what: &str, obj: &Map<String, Value>, known: &[&str]) -> anyhow::Result<()> {
    let unknown: Vec<&str> = obj.keys().map(String::as_str).filter(|k| !known.contains(k)).collect();
    if !unknown.is_empty() {
        bail!("{name}: {what} has unknown field(s) {unknown:?}; refusing to import what the core would drop");
    }
    Ok(())
}

/// `users.json` as `UserManager` writes it.
pub fn validate_users(bytes: &[u8]) -> anyhow::Result<UsersSummary> {
    const N: &str = "users.json";
    let v = parse_json(N, bytes)?;
    let Value::Object(top) = v else { bail!("{N}: not a JSON object") };
    unknown_fields(N, "the top level", &top, &["users", "zone"])?;
    let Some(users) = top.get("users") else { bail!("{N}: no \"users\" list (partial file?)") };
    let Value::Array(users) = users else { bail!("{N}: \"users\" is not a list") };
    let mut s = UsersSummary::default();
    let mut ids = BTreeSet::new();
    let mut names = BTreeSet::new();
    for (i, u) in users.iter().enumerate() {
        let what = format!("user #{i}");
        let Value::Object(u) = u else { bail!("{N}: {what} is not an object") };
        unknown_fields(N, &what, u, &USER_FIELDS)?;
        for f in ["id", "username", "display_name", "email", "connect_account_id", "role", "password_hash"] {
            if u.get(f).is_some_and(|x| !x.is_string()) {
                bail!("{N}: {what}: {f} is not a string");
            }
        }
        for f in ["created_at", "last_seen"] {
            if u.get(f).is_some_and(|x| !x.is_number()) {
                bail!("{N}: {what}: {f} is not a number");
            }
        }
        let text = |f: &str| u.get(f).and_then(Value::as_str).unwrap_or("");
        if text("id").is_empty() || text("username").is_empty() {
            bail!("{N}: {what} has no id or username (the Python controller skips it; fix or remove the entry)");
        }
        if !ids.insert(text("id").to_string()) {
            bail!("{N}: {what} repeats an earlier user's id");
        }
        if !names.insert(text("username").to_string()) {
            bail!("{N}: {what} repeats an earlier user's username");
        }
        let role = u.get("role").and_then(Value::as_str).unwrap_or("owner");
        if !ROLES.contains(&role) {
            bail!("{N}: {what}: role is not one of {ROLES:?} (scopes would differ between the controllers)");
        }
        if ozma_controller_auth::users::User::from_value(&Value::Object(u.clone())).is_none() {
            bail!("{N}: {what} is not a user the core loads");
        }
        *s.by_role.entry(role.to_string()).or_default() += 1;
        let hash = text("password_hash");
        if ozma_controller_auth::password::is_current_record(hash) {
            s.with_password += 1;
        } else if !hash.is_empty() {
            s.unusable_password_records += 1;
        }
        if !text("email").is_empty() {
            s.with_email += 1;
        }
        if !text("connect_account_id").is_empty() {
            s.with_connect_account += 1;
        }
        s.users += 1;
    }
    match top.get("zone") {
        None | Some(Value::Null) => {}
        Some(Value::Object(z)) if z.is_empty() => {}
        Some(Value::Object(z)) => {
            unknown_fields(N, "zone", z, &ZONE_FIELDS)?;
            for f in ZONE_FIELDS {
                if z.get(f).is_some_and(|x| !x.is_string()) {
                    bail!("{N}: zone: {f} is not a string");
                }
            }
            for f in ["id", "owner_user_id"] {
                if !z.get(f).is_some_and(Value::is_string) {
                    bail!("{N}: zone has no {f} (Zone.from_dict would fail)");
                }
            }
            s.zone = true;
        }
        Some(_) => bail!("{N}: zone is not an object"),
    }
    Ok(s)
}

fn token_source(s: &str) -> Option<TokenSource> {
    Some(match s {
        "enrollment" => TokenSource::Enrollment,
        "registration" => TokenSource::Registration,
        "rotation" => TokenSource::Rotation,
        "manual" => TokenSource::Manual,
        _ => return None,
    })
}

/// `node_tokens.json` (`NodeTokenStore`): the store and the
/// normalisations a re-render applies.
pub fn validate_node_tokens(bytes: &[u8]) -> anyhow::Result<(TokenStore, Vec<String>)> {
    const N: &str = "node_tokens.json";
    let v = parse_json(N, bytes)?;
    let Value::Object(top) = v else { bail!("{N}: not a JSON object") };
    let mut notes = Vec::new();
    let entries: Vec<(&String, &Value)> = match top.get("nodes") {
        Some(Value::Object(nodes)) => {
            unknown_fields(N, "the top level", &top, &["version", "nodes", "revoked"])?;
            if top.get("version").is_some_and(|v| v.as_u64() != Some(1)) {
                bail!("{N}: unsupported version (expected 1)");
            }
            nodes.iter().collect()
        }
        Some(_) => bail!("{N}: \"nodes\" is not an object"),
        None => {
            // NodeTokenStore tolerates a bare {node_id: entry} map.
            notes.push("node_tokens.json: bare node map rewritten in the versioned layout".into());
            top.iter().filter(|(k, _)| k.as_str() != "version" && k.as_str() != "revoked").collect()
        }
    };
    let mut store = TokenStore::default();
    for (i, (id, e)) in entries.into_iter().enumerate() {
        let what = format!("token entry #{i}");
        let Value::Object(e) = e else { bail!("{N}: {what} is not an object") };
        unknown_fields(N, &what, e, &["token", "source", "updated_at"])?;
        let Some(Value::String(token)) = e.get("token") else { bail!("{N}: {what} has no token string") };
        let trimmed = token.trim();
        if trimmed.is_empty() {
            bail!("{N}: {what} has an empty token (the Python controller ignores it; remove it or revoke the node)");
        }
        if trimmed.len() != token.len() {
            notes.push(format!("node_tokens.json: {what}: surrounding whitespace trimmed, as NodeTokenStore does"));
        }
        let source = match e.get("source") {
            None => TokenSource::Manual,
            Some(Value::String(s)) => token_source(s).ok_or_else(|| anyhow::anyhow!("{N}: {what}: source is not enrollment, registration, rotation or manual"))?,
            Some(_) => bail!("{N}: {what}: source is not a string"),
        };
        let updated_at = match e.get("updated_at") {
            None | Some(Value::Null) => 0.0,
            Some(Value::Number(n)) => {
                if n.as_f64().is_none_or(|f| !f.is_finite()) {
                    bail!("{N}: {what}: updated_at is not a finite number");
                }
                n.as_f64().unwrap_or(0.0)
            }
            Some(_) => bail!("{N}: {what}: updated_at is not a number"),
        };
        store.nodes.insert(
            id.clone(),
            TokenEntry {
                token: trimmed.to_string(),
                source,
                updated_at,
            },
        );
    }
    match top.get("revoked") {
        None => {}
        Some(Value::Array(a)) => {
            for (i, r) in a.iter().enumerate() {
                let Value::String(id) = r else { bail!("{N}: revoked #{i} is not a string") };
                if store.nodes.contains_key(id) {
                    bail!("{N}: revoked #{i} names a node that also has a token (inconsistent store)");
                }
                store.revoked.insert(id.clone());
            }
        }
        Some(_) => bail!("{N}: \"revoked\" is not a list"),
    }
    Ok((store, notes))
}

/// `nodes_meta.json` (`AppState._nodes_meta`): only `vm_guest_ip`.
pub fn validate_nodes_meta(bytes: &[u8]) -> anyhow::Result<BTreeMap<String, NodeMeta>> {
    const N: &str = "nodes_meta.json";
    let v = parse_json(N, bytes)?;
    let Value::Object(top) = v else { bail!("{N}: not a JSON object") };
    let mut out = BTreeMap::new();
    for (i, (id, m)) in top.iter().enumerate() {
        let what = format!("entry #{i}");
        let Value::Object(m) = m else { bail!("{N}: {what} is not an object") };
        unknown_fields(N, &what, m, &["vm_guest_ip"])?;
        match m.get("vm_guest_ip") {
            Some(Value::String(ip)) if !ip.is_empty() => {
                out.insert(id.clone(), NodeMeta { vm_guest_ip: Some(ip.clone()) });
            }
            _ => bail!("{N}: {what} has no vm_guest_ip string"),
        }
    }
    Ok(out)
}

/// NODE-ID-SEGMENT: one path segment.
pub fn one_segment(id: &str) -> bool {
    !(id.is_empty() || id == "." || id == ".." || id.contains('/') || id.chars().any(char::is_control))
}

fn node_keys() -> Vec<String> {
    let mut keys: Vec<String> = match serde_json::to_value(NodeInfo::new("n", "h")) {
        Ok(Value::Object(m)) => m.keys().cloned().collect(),
        _ => Vec::new(),
    };
    keys.push("registration_source".into());
    keys
}

/// The export's sidecar (`ozma-core-export.json`).
pub fn validate_sidecar(bytes: &[u8]) -> anyhow::Result<Sidecar> {
    const N: &str = super::SIDECAR;
    let v = parse_json(N, bytes)?;
    let Value::Object(top) = v else { bail!("{N}: not a JSON object") };
    unknown_fields(N, "the top level", &top, &["format", "version", "registry", "settings", "python_files"])?;
    if top.get("format").and_then(Value::as_str) != Some(SIDECAR_FORMAT) || top.get("version").and_then(Value::as_u64) != Some(1) {
        bail!("{N}: not an {SIDECAR_FORMAT} version 1 file");
    }
    let Some(Value::Object(reg)) = top.get("registry") else { bail!("{N}: no registry object") };
    unknown_fields(N, "registry", reg, &["nodes", "focus", "generation"])?;
    let known = node_keys();
    let known: Vec<&str> = known.iter().map(String::as_str).collect();
    let mut nodes = Vec::new();
    let mut ids = BTreeSet::new();
    for (i, n) in reg.get("nodes").and_then(Value::as_array).ok_or_else(|| anyhow::anyhow!("{N}: registry.nodes is not a list"))?.iter().enumerate() {
        let what = format!("registry node #{i}");
        let Value::Object(m) = n else { bail!("{N}: {what} is not an object") };
        unknown_fields(N, &what, m, &known)?;
        let node: NodeInfo = serde_json::from_value(n.clone()).map_err(|e| anyhow::anyhow!("{N}: {what}: {e}"))?;
        if !ids.insert(node.id.clone()) {
            bail!("{N}: {what} repeats an earlier node's id");
        }
        nodes.push(node);
    }
    let focus = match reg.get("focus") {
        None => Focus::default(),
        Some(f @ Value::Object(m)) => {
            unknown_fields(N, "registry.focus", m, &["active_node_id", "scenario_id", "scenario_bound"])?;
            serde_json::from_value(f.clone()).map_err(|e| anyhow::anyhow!("{N}: registry.focus: {e}"))?
        }
        Some(_) => bail!("{N}: registry.focus is not an object"),
    };
    let generation = match reg.get("generation") {
        None => 0,
        Some(g) => g.as_u64().ok_or_else(|| anyhow::anyhow!("{N}: registry.generation is not a count"))?,
    };
    let settings = match top.get("settings") {
        None | Some(Value::Null) => None,
        Some(s @ Value::Object(m)) => {
            unknown_fields(N, "settings", m, &["version", "keys"])?;
            if m.get("version").and_then(Value::as_u64) != Some(1) {
                bail!("{N}: settings: unsupported version (expected 1)");
            }
            let Some(Value::Object(keys)) = m.get("keys") else { bail!("{N}: settings.keys is not an object") };
            for (i, (_, e)) in keys.iter().enumerate() {
                let what = format!("settings key #{i}");
                let Value::Object(e) = e else { bail!("{N}: {what} is not an object") };
                unknown_fields(N, &what, e, &["value", "revision", "writer"])?;
                if !e.contains_key("value") || e.get("revision").and_then(Value::as_u64).is_none_or(|r| r == 0) || !e.get("writer").is_some_and(Value::is_string) {
                    bail!("{N}: {what} needs value, revision ≥ 1 and writer");
                }
            }
            Some(s.clone())
        }
        Some(_) => bail!("{N}: settings is not an object"),
    };
    let mut python_files = BTreeMap::new();
    if let Some(p) = top.get("python_files") {
        let Value::Object(p) = p else { bail!("{N}: python_files is not an object") };
        for (k, v) in p {
            python_files.insert(k.clone(), v.as_str().ok_or_else(|| anyhow::anyhow!("{N}: python_files values are digests"))?.to_string());
        }
    }
    Ok(Sidecar {
        nodes,
        focus,
        generation,
        settings,
        python_files,
    })
}

fn push(files: &mut Vec<SourceFile>, name: &str, path: PathBuf, core_rel: Option<&str>) -> anyhow::Result<bool> {
    match read_file(&path)? {
        Some(bytes) => {
            files.push(SourceFile {
                name: name.to_string(),
                path,
                bytes,
                core_rel: core_rel.map(str::to_string),
            });
            Ok(true)
        }
        None => Ok(false),
    }
}

/// Read and validate everything. Writes nothing.
pub fn read(p: &SourcePaths<'_>) -> anyhow::Result<Snapshot> {
    let from = p.from;
    let md = std::fs::metadata(from).with_context(|| format!("source {}", from.display()))?;
    if !md.is_dir() {
        bail!("source {} is not a directory", from.display());
    }
    let mut files = Vec::new();
    let st = |n: &str| from.join("state").join(n);
    if std::fs::symlink_metadata(st(REWRAP_JOURNAL_FILENAME)).is_ok() {
        bail!("{} exists: a master-key re-wrap was interrupted; run `ozma-keystore rewrap --recover` on the source first", st(REWRAP_JOURNAL_FILENAME).display());
    }
    let users = if push(&mut files, "users.json", from.join("users.json"), Some("users.json"))? {
        Some(validate_users(&files.last().expect("pushed").bytes)?)
    } else {
        None
    };
    // Key files (C4 formats; checked by opening the key store on the copy).
    for n in [MASTER_KEY_FILENAME, JWT_KEY_FILENAME, ROOT_KEY_FILENAME, ROOT_META_FILENAME] {
        let rel = format!("state/{n}");
        push(&mut files, &rel, st(n), Some(&rel))?;
    }
    for suffix in [".ring.json", ".revoked.json"] {
        let rel = format!("state/{JWT_KEY_FILENAME}{suffix}");
        if push(&mut files, &rel, st(&format!("{JWT_KEY_FILENAME}{suffix}")), Some(&rel))? {
            parse_json(&rel, &files.last().expect("pushed").bytes)?;
        }
    }
    if files.iter().all(|f| f.name != format!("state/{JWT_KEY_FILENAME}")) {
        bail!(
            "{} has no state/{JWT_KEY_FILENAME}: not a controller directory the Python controller has started in (it creates the JWT key at boot)",
            from.display()
        );
    }
    if files.iter().any(|f| f.name == format!("state/{ROOT_META_FILENAME}")) != files.iter().any(|f| f.name == format!("state/{ROOT_KEY_FILENAME}")) {
        bail!("state/{ROOT_KEY_FILENAME} and state/{ROOT_META_FILENAME} must both exist or both be absent");
    }
    let mut mesh_registry_nodes = None;
    if push(&mut files, REGISTRY_FILENAME, from.join(REGISTRY_FILENAME), Some(REGISTRY_FILENAME))? {
        let v = parse_json(REGISTRY_FILENAME, &files.last().expect("pushed").bytes)?;
        let Value::Object(m) = &v else { bail!("{REGISTRY_FILENAME}: not a JSON object") };
        unknown_fields(REGISTRY_FILENAME, "the top level", m, &["version", "mesh_ca", "controller", "nodes", "revocations"])?;
        mesh_registry_nodes = Some(m.get("nodes").and_then(Value::as_object).map_or(0, Map::len));
    }
    for n in KEY_DATA_FILES {
        let rel = format!("key_data/{n}");
        if push(&mut files, &rel, from.join("key_data").join(n), Some(&rel))? && n.ends_with(".json") {
            let v = parse_json(&rel, &files.last().expect("pushed").bytes)?;
            if n == "key.json" {
                ozma_controller_keystore::zk_store::validate_blob(&v).map_err(|e| anyhow::anyhow!("{rel}: {e}"))?;
            }
        }
    }
    // Node tokens and metadata (transformed into the registry state).
    let (tokens, tokens_normalised, node_tokens_present) = if push(&mut files, "node_tokens.json", p.node_tokens.to_path_buf(), None)? {
        let (t, n) = validate_node_tokens(&files.last().expect("pushed").bytes)?;
        (t, n, true)
    } else {
        (TokenStore::default(), Vec::new(), false)
    };
    let (meta, nodes_meta_present) = if push(&mut files, "nodes_meta.json", from.join("nodes_meta.json"), None)? {
        (validate_nodes_meta(&files.last().expect("pushed").bytes)?, true)
    } else {
        (BTreeMap::new(), false)
    };
    let sidecar = if push(&mut files, super::SIDECAR, from.join(super::SIDECAR), None)? {
        Some(validate_sidecar(&files.last().expect("pushed").bytes)?)
    } else {
        None
    };
    // The X.509 mesh CA: the legacy PEM directory, and the core's own store
    // when the integrated binary already imported it.
    let x509 = from.join("state").join(ca::DIR_NAME);
    let core_x509 = std::fs::symlink_metadata(&x509).is_ok();
    if core_x509 {
        if std::fs::symlink_metadata(x509.join(ca::NEXT)).is_ok() {
            bail!("{} holds a staged rotation (next.json): recover it with the core before importing", x509.display());
        }
        for n in [ca::CURRENT, ca::PREVIOUS] {
            let rel = format!("state/{}/{n}", ca::DIR_NAME);
            push(&mut files, &rel, x509.join(n), Some(&rel))?;
        }
    }
    let mut mesh_ca = None;
    let mut pem = 0;
    for n in MESH_CA_FILES {
        if push(&mut files, &format!("mesh_ca/{n}"), p.mesh_ca_dir.join(n), None)? {
            pem += 1;
        }
    }
    if pem > 0 {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
        match ca::read_legacy_dir(p.mesh_ca_dir, now).map_err(|e| anyhow::anyhow!("mesh CA directory {}: {e}", p.mesh_ca_dir.display()))? {
            Some((current, previous, from_staged)) => {
                mesh_ca = Some(MeshCaSource {
                    key_id: current.key_id(),
                    previous_key_id: previous.as_ref().map(|p| p.ca.key_id()),
                    previous_key: previous.as_ref().is_some_and(|p| p.ca.has_key()),
                    from_staged,
                })
            }
            None => bail!("mesh CA directory {} has mesh CA files but no complete certificate and key pair", p.mesh_ca_dir.display()),
        }
    }
    let mut not_core = Vec::new();
    for (n, owner) in NOT_CORE {
        if std::fs::symlink_metadata(from.join(n)).is_ok() {
            not_core.push(format!("{n}: {owner}"));
        }
    }
    let mut ids: BTreeSet<&str> = tokens.nodes.keys().map(String::as_str).collect();
    ids.extend(tokens.revoked.iter().map(String::as_str));
    ids.extend(meta.keys().map(String::as_str));
    if let Some(s) = &sidecar {
        ids.extend(s.nodes.iter().map(|n| n.id.as_str()));
    }
    let node_ids_not_one_segment = ids.iter().filter(|id| !one_segment(id)).count();
    Ok(Snapshot {
        files,
        users,
        tokens,
        node_tokens_present,
        tokens_normalised,
        meta,
        nodes_meta_present,
        sidecar,
        mesh_ca,
        core_x509,
        mesh_registry_nodes,
        node_ids_not_one_segment,
        not_core,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn users_refuse_what_python_would_skip() {
        assert!(validate_users(br#"{"users": []}"#).is_ok());
        for bad in [
            &br#"{"users": [{"id": "", "username": "a"}]}"#[..],
            br#"{"users": [{"id": "1", "username": "a", "colour": "x"}]}"#,
            br#"{"users": [{"id": "1", "username": "a", "role": "root"}]}"#,
            br#"{"users": [{"id": "1", "username": "a"}, {"id": "1", "username": "b"}]}"#,
            br#"{"users": [{"id": "1", "username": "a", "created_at": "today"}]}"#,
            br#"{"zone": {}}"#,
            br#"{"users": [], "zone": {"name": "x"}}"#,
            br#"{"users": [], "extra": 1}"#,
            b"{\"users\": [",
        ] {
            assert!(validate_users(bad).is_err(), "{}", String::from_utf8_lossy(bad));
        }
    }

    #[test]
    fn errors_never_quote_values() {
        let e = validate_users(br#"{"users": [{"id": "1", "username": "a", "password_hash": 7}]}"#).unwrap_err().to_string();
        assert!(!e.contains('7'), "{e}");
        let e = validate_node_tokens(br#"{"nodes": {"n": {"token": "s3cret", "source": "s3cret"}}}"#).unwrap_err().to_string();
        assert!(!e.contains("s3cret"), "{e}");
    }

    #[test]
    fn node_tokens_forms() {
        let (s, notes) = validate_node_tokens(br#"{"version": 1, "nodes": {"n": {"token": "t", "source": "rotation", "updated_at": 2}}, "revoked": ["m"]}"#).unwrap();
        assert_eq!(s.get("n"), Some("t"));
        assert!(s.is_revoked("m"));
        assert!(notes.is_empty());
        let (s, notes) = validate_node_tokens(br#"{"n": {"token": "t"}}"#).unwrap();
        assert_eq!(s.nodes["n"].source, TokenSource::Manual);
        assert_eq!(notes.len(), 1);
        for bad in [
            &br#"{"nodes": {"n": {"token": ""}}}"#[..],
            br#"{"nodes": {"n": {"token": "t", "source": "phone"}}}"#,
            br#"{"nodes": {"n": {"token": "t", "x": 1}}}"#,
            br#"{"nodes": {"n": {"token": "t"}}, "revoked": ["n"]}"#,
            br#"{"nodes": {"n": {"token": "t"}}, "revoked": [1]}"#,
            br#"{"version": 2, "nodes": {}}"#,
            br#"{"nodes": {"n": {"token": "t", "updated_at": "1"}}}"#,
        ] {
            assert!(validate_node_tokens(bad).is_err(), "{}", String::from_utf8_lossy(bad));
        }
    }

    #[test]
    fn nodes_meta_only_vm_guest_ip() {
        assert_eq!(validate_nodes_meta(br#"{"a": {"vm_guest_ip": "10.0.0.2"}}"#).unwrap().len(), 1);
        assert!(validate_nodes_meta(br#"{"a": {}}"#).is_err());
        assert!(validate_nodes_meta(br#"{"a": {"vm_guest_ip": "x", "mac": "y"}}"#).is_err());
        assert!(validate_nodes_meta(b"[]").is_err());
    }

    #[test]
    fn segment_rule() {
        assert!(one_segment("desk._ozma._udp.local."));
        assert!(!one_segment("a/b"));
        assert!(!one_segment(".."));
    }
}
