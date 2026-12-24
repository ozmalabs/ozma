//! Persistent content-addressed artifact packs with resident JSONL catalog.
//!
//! Every installed pack pins the exact SHA-256 of its declared source closure
//! and the artifact bytes.  The cache directory is portable across roots:
//! snapshots with identical app/entry/recipe/file pins share a pack.  Old
//! packs are never deleted or rewritten in place, so an older snapshot remains
//! reusable after a newer snapshot is installed.  Lookup verifies every
//! current input and re-hashes the cached artifact; any missing input, changed
//! leaf or drifted pack is a miss, never a false hit.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const SCHEMA: u64 = 1;
const LOCK_TIMEOUT: Duration = Duration::from_secs(20);
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilePin {
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub schema: u64,
    pub key: String,
    pub app: String,
    pub entry: String,
    pub recipe: String,
    pub files: Vec<FilePin>,
    pub artifact_sha256: String,
    pub artifact_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CatalogFingerprint {
    len: u64,
    modified_ns: i128,
    inode: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Install,
    Lookup,
}

#[derive(Clone, Debug)]
struct RequestSpec {
    op: Op,
    app: String,
    root: PathBuf,
    entry: String,
    files: BTreeSet<String>,
    recipe: String,
    artifact: Option<PathBuf>,
}

#[derive(Serialize)]
struct Descriptor<'a> {
    v: u8,
    app: &'a str,
    entry: &'a str,
    recipe: &'a str,
    files: &'a [FilePin],
}

struct CatalogLock {
    path: PathBuf,
}

impl Drop for CatalogLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

pub struct Store {
    cache: PathBuf,
    packs: PathBuf,
    catalog: PathBuf,
    records: BTreeMap<String, Record>,
    catalog_fp: Option<CatalogFingerprint>,
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

fn valid_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn normalize_relative(raw: &str) -> Result<String, String> {
    if raw.is_empty() {
        return Err("path must not be empty".into());
    }
    if raw.contains('\0') {
        return Err("path contains NUL".into());
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        return Err(format!("path must be relative: {raw}"));
    }
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(value) => {
                let text = value
                    .to_str()
                    .ok_or_else(|| format!("path is not UTF-8: {raw}"))?;
                if text.is_empty() {
                    return Err(format!("empty path component: {raw}"));
                }
                parts.push(text.to_string());
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("unsafe relative path: {raw}"));
            }
        }
    }
    if parts.is_empty() {
        return Err(format!("path has no file component: {raw}"));
    }
    Ok(parts.join("/"))
}

fn descriptor_key(app: &str, entry: &str, recipe: &str, files: &[FilePin]) -> String {
    let descriptor = Descriptor {
        v: 1,
        app,
        entry,
        recipe,
        files,
    };
    // The descriptor contains only strings, byte counts and fixed-size hashes.
    let bytes = serde_json::to_vec(&descriptor).unwrap_or_default();
    sha256_hex(&bytes)
}

fn parse_request(value: &Value) -> Result<RequestSpec, String> {
    let object = value
        .as_object()
        .ok_or_else(|| "request must be a JSON object".to_string())?;
    let op_text = object
        .get("op")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing string field: op".to_string())?;
    let op = match op_text {
        "install" => Op::Install,
        "lookup" => Op::Lookup,
        other => return Err(format!("unsupported op: {other}")),
    };
    let app = object
        .get("app")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing string field: app".to_string())?;
    if app.is_empty() {
        return Err("app must not be empty".into());
    }
    let root_text = object
        .get("root")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing string field: root".to_string())?;
    let root = PathBuf::from(root_text);
    if !root.is_absolute() {
        return Err("root must be an absolute path".into());
    }
    let entry_text = object
        .get("entry")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing string field: entry".to_string())?;
    let entry = normalize_relative(entry_text).map_err(|error| format!("entry: {error}"))?;
    let files_value = object
        .get("files")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing array field: files".to_string())?;
    let mut files = BTreeSet::new();
    for (index, item) in files_value.iter().enumerate() {
        let text = item
            .as_str()
            .ok_or_else(|| format!("files[{index}] must be a string"))?;
        let path = normalize_relative(text).map_err(|error| format!("files[{index}]: {error}"))?;
        files.insert(path);
    }
    // The entry is always part of the verified closure, even if omitted from
    // the supplied file list.
    files.insert(entry.clone());
    let recipe = object
        .get("recipe")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing string field: recipe".to_string())?
        .to_string();
    let artifact = match op {
        Op::Install => {
            let text = object
                .get("artifact")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing string field: artifact".to_string())?;
            let path = PathBuf::from(text);
            if !path.is_absolute() {
                return Err("artifact must be an absolute path".into());
            }
            Some(path)
        }
        Op::Lookup => None,
    };
    Ok(RequestSpec {
        op,
        app: app.to_string(),
        root,
        entry,
        files,
        recipe,
        artifact,
    })
}

fn snapshot_inputs(root: &Path, files: &BTreeSet<String>) -> Result<Vec<FilePin>, String> {
    let canonical_root =
        fs::canonicalize(root).map_err(|error| format!("root unavailable: {error}"))?;
    if !canonical_root.is_dir() {
        return Err("root is not a directory".into());
    }
    let mut pins = Vec::with_capacity(files.len());
    for relative in files {
        let joined = canonical_root.join(relative);
        let canonical =
            fs::canonicalize(&joined).map_err(|error| format!("input {relative}: {error}"))?;
        if !canonical.starts_with(&canonical_root) {
            return Err(format!("input escapes root: {relative}"));
        }
        let metadata =
            fs::metadata(&canonical).map_err(|error| format!("input {relative}: {error}"))?;
        if !metadata.is_file() {
            return Err(format!("input is not a file: {relative}"));
        }
        let bytes = fs::read(&canonical).map_err(|error| format!("input {relative}: {error}"))?;
        pins.push(FilePin {
            path: relative.clone(),
            sha256: sha256_hex(&bytes),
            bytes: bytes.len() as u64,
        });
    }
    Ok(pins)
}

fn fingerprint(metadata: &fs::Metadata) -> CatalogFingerprint {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        CatalogFingerprint {
            len: metadata.len(),
            modified_ns: metadata.mtime() as i128 * 1_000_000_000 + metadata.mtime_nsec() as i128,
            inode: metadata.ino(),
        }
    }
    #[cfg(not(unix))]
    {
        let modified_ns = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_nanos() as i128)
            .unwrap_or(0);
        CatalogFingerprint {
            len: metadata.len(),
            modified_ns,
            inode: 0,
        }
    }
}

fn catalog_fingerprint(path: &Path) -> Result<Option<CatalogFingerprint>, String> {
    match fs::metadata(path) {
        Ok(metadata) => Ok(Some(fingerprint(&metadata))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("catalog metadata: {error}")),
    }
}

fn rename_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "destination has no parent directory".to_string())?;
    fs::create_dir_all(parent).map_err(|error| format!("create {}: {error}", parent.display()))?;
    let temp = parent.join(format!(
        ".tmp-{}-{}",
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)?;
        if let Ok(directory) = File::open(parent) {
            let _ = directory.sync_all();
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result.map_err(|error| format!("atomic write {}: {error}", path.display()))
}

fn validate_record(record: &Record) -> bool {
    if record.schema != SCHEMA || record.app.is_empty() {
        return false;
    }
    if !valid_hex(&record.key) || !valid_hex(&record.artifact_sha256) {
        return false;
    }
    if normalize_relative(&record.entry).ok().as_deref() != Some(record.entry.as_str()) {
        return false;
    }
    if record.files.is_empty() {
        return false;
    }
    let mut previous: Option<&str> = None;
    for pin in &record.files {
        if normalize_relative(&pin.path).ok().as_deref() != Some(pin.path.as_str()) {
            return false;
        }
        if !valid_hex(&pin.sha256) {
            return false;
        }
        if let Some(last) = previous {
            if last >= pin.path.as_str() {
                return false;
            }
        }
        previous = Some(&pin.path);
    }
    descriptor_key(&record.app, &record.entry, &record.recipe, &record.files) == record.key
}

fn load_catalog(path: &Path) -> BTreeMap<String, Record> {
    let mut records = BTreeMap::new();
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(_) => return records,
    };
    let text = String::from_utf8_lossy(&bytes);
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let record: Record = match serde_json::from_str(line) {
            Ok(record) => record,
            Err(_) => continue,
        };
        if validate_record(&record) {
            records.insert(record.key.clone(), record);
        }
    }
    records
}

impl Store {
    pub fn open(cache: impl AsRef<Path>) -> Result<Self, String> {
        let requested = cache.as_ref();
        let absolute = if requested.is_absolute() {
            requested.to_path_buf()
        } else {
            std::env::current_dir()
                .map_err(|error| format!("current directory: {error}"))?
                .join(requested)
        };
        fs::create_dir_all(&absolute)
            .map_err(|error| format!("create cache {}: {error}", absolute.display()))?;
        let cache = fs::canonicalize(&absolute)
            .map_err(|error| format!("canonicalize cache {}: {error}", absolute.display()))?;
        if !cache.is_dir() {
            return Err("cache path is not a directory".into());
        }
        let packs = cache.join("packs");
        fs::create_dir_all(&packs)
            .map_err(|error| format!("create packs {}: {error}", packs.display()))?;
        let catalog = cache.join("catalog.jsonl");
        let fingerprint = catalog_fingerprint(&catalog)?;
        let records = if fingerprint.is_some() {
            load_catalog(&catalog)
        } else {
            BTreeMap::new()
        };
        Ok(Self {
            cache,
            packs,
            catalog,
            records,
            catalog_fp: fingerprint,
        })
    }

    pub fn cache_path(&self) -> &Path {
        &self.cache
    }

    fn pack_path(&self, sha256: &str) -> PathBuf {
        self.packs.join(sha256)
    }

    fn refresh_catalog(&mut self) -> Result<(), String> {
        for _ in 0..4 {
            let current = catalog_fingerprint(&self.catalog)?;
            if current == self.catalog_fp {
                return Ok(());
            }
            match current {
                None => {
                    self.records.clear();
                    self.catalog_fp = None;
                    return Ok(());
                }
                Some(before) => {
                    let records = load_catalog(&self.catalog);
                    let after = catalog_fingerprint(&self.catalog)?;
                    if after == Some(before) {
                        self.records = records;
                        self.catalog_fp = after;
                        return Ok(());
                    }
                }
            }
        }
        // A writer kept replacing the file during four attempts; retry on the
        // next request rather than caching a mismatched fingerprint.
        Err("catalog changed repeatedly during refresh".into())
    }

    fn lock_catalog(&self) -> Result<CatalogLock, String> {
        let path = self.cache.join(".catalog.lock");
        let start = Instant::now();
        loop {
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut file) => {
                    let _ = writeln!(file, "{}", std::process::id());
                    let _ = file.sync_all();
                    return Ok(CatalogLock { path });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    if start.elapsed() >= LOCK_TIMEOUT {
                        return Err("timed out waiting for catalog lock".into());
                    }
                    thread::sleep(Duration::from_millis(2));
                }
                Err(error) => return Err(format!("catalog lock: {error}")),
            }
        }
    }

    fn write_catalog(&mut self) -> Result<(), String> {
        let mut bytes = Vec::new();
        for record in self.records.values() {
            let line = serde_json::to_string(record)
                .map_err(|error| format!("serialize catalog record: {error}"))?;
            bytes.extend_from_slice(line.as_bytes());
            bytes.push(b'\n');
        }
        rename_atomic(&self.catalog, &bytes)?;
        self.catalog_fp = catalog_fingerprint(&self.catalog)?;
        Ok(())
    }

    fn pack_valid(&self, sha256: &str, bytes: u64) -> bool {
        if !valid_hex(sha256) {
            return false;
        }
        let path = self.pack_path(sha256);
        match fs::read(&path) {
            Ok(content) => content.len() as u64 == bytes && sha256_hex(&content) == sha256,
            Err(_) => false,
        }
    }

    fn store_pack(&self, sha256: &str, bytes: u64, content: &[u8]) -> Result<(), String> {
        if self.pack_valid(sha256, bytes) {
            return Ok(());
        }
        rename_atomic(&self.pack_path(sha256), content)
    }

    fn miss(&self, reason: &str, detail: Option<String>) -> Value {
        let mut response = json!({
            "ok": true,
            "hit": false,
            "path": null,
            "reason": reason,
        });
        if let Some(detail) = detail {
            response["detail"] = Value::String(detail);
        }
        response
    }

    fn hit_response(&self, record: &Record) -> Value {
        json!({
            "ok": true,
            "hit": true,
            "path": self.pack_path(&record.artifact_sha256).to_string_lossy(),
            "sha256": record.artifact_sha256,
            "bytes": record.artifact_bytes,
            "key": record.key,
            "app": record.app,
            "entry": record.entry,
            "files": record.files.len(),
            "verified": true,
        })
    }

    fn lookup(&mut self, spec: &RequestSpec) -> Result<Value, String> {
        self.refresh_catalog()?;
        let pins = match snapshot_inputs(&spec.root, &spec.files) {
            Ok(pins) => pins,
            Err(detail) => return Ok(self.miss("input_unavailable", Some(detail))),
        };
        let key = descriptor_key(&spec.app, &spec.entry, &spec.recipe, &pins);
        let record = match self.records.get(&key) {
            Some(record) => record.clone(),
            None => return Ok(self.miss("no_pack", None)),
        };
        if record.app != spec.app
            || record.entry != spec.entry
            || record.recipe != spec.recipe
            || record.files != pins
        {
            return Ok(self.miss("catalog_mismatch", None));
        }
        if !self.pack_valid(&record.artifact_sha256, record.artifact_bytes) {
            return Ok(self.miss("artifact_drift", None));
        }
        Ok(self.hit_response(&record))
    }

    fn install(&mut self, spec: &RequestSpec) -> Result<Value, String> {
        let artifact_path = spec
            .artifact
            .as_ref()
            .ok_or_else(|| "missing artifact path".to_string())?;
        let pins = snapshot_inputs(&spec.root, &spec.files)?;
        let metadata = fs::metadata(artifact_path)
            .map_err(|error| format!("artifact {}: {error}", artifact_path.display()))?;
        if !metadata.is_file() {
            return Err("artifact is not a regular file".into());
        }
        let content = fs::read(artifact_path)
            .map_err(|error| format!("artifact {}: {error}", artifact_path.display()))?;
        let artifact_sha256 = sha256_hex(&content);
        let artifact_bytes = content.len() as u64;
        let key = descriptor_key(&spec.app, &spec.entry, &spec.recipe, &pins);
        let record = Record {
            schema: SCHEMA,
            key: key.clone(),
            app: spec.app.clone(),
            entry: spec.entry.clone(),
            recipe: spec.recipe.clone(),
            files: pins,
            artifact_sha256: artifact_sha256.clone(),
            artifact_bytes,
        };
        if !validate_record(&record) {
            return Err("internal descriptor validation failed".into());
        }

        self.refresh_catalog()?;
        if let Some(existing) = self.records.get(&key) {
            if existing == &record
                && self.pack_valid(&record.artifact_sha256, record.artifact_bytes)
            {
                let mut response = self.hit_response(&record);
                response["installed"] = Value::Bool(false);
                response["reused"] = Value::Bool(true);
                return Ok(response);
            }
        }

        let _lock = self.lock_catalog()?;
        self.refresh_catalog()?;
        if let Some(existing) = self.records.get(&key) {
            if existing == &record
                && self.pack_valid(&record.artifact_sha256, record.artifact_bytes)
            {
                let mut response = self.hit_response(&record);
                response["installed"] = Value::Bool(false);
                response["reused"] = Value::Bool(true);
                return Ok(response);
            }
        }

        self.store_pack(&artifact_sha256, artifact_bytes, &content)?;
        let previous = self.records.insert(key.clone(), record.clone());
        if let Err(error) = self.write_catalog() {
            if let Some(previous) = previous {
                self.records.insert(key, previous);
            } else {
                self.records.remove(&key);
            }
            return Err(error);
        }
        let mut response = self.hit_response(&record);
        response["installed"] = Value::Bool(true);
        response["reused"] = Value::Bool(false);
        // install reports hit=true only when the exact pack was already pinned
        // and verified; a newly pinned pack (including a repaired one) reports
        // hit=false while still returning the cached artifact path.
        response["hit"] = Value::Bool(false);
        Ok(response)
    }

    pub fn request(&mut self, value: &Value) -> Value {
        let spec = match parse_request(value) {
            Ok(spec) => spec,
            Err(error) => {
                return json!({"ok": false, "hit": false, "error": error});
            }
        };
        let result = match spec.op {
            Op::Install => self.install(&spec),
            Op::Lookup => self.lookup(&spec),
        };
        match result {
            Ok(response) => response,
            Err(error) => json!({"ok": false, "hit": false, "error": error}),
        }
    }

    pub fn request_json_line(&mut self, line: &str) -> String {
        let response = match serde_json::from_str::<Value>(line) {
            Ok(value) => self.request(&value),
            Err(error) => {
                json!({"ok": false, "hit": false, "error": format!("invalid JSON: {error}")})
            }
        };
        serde_json::to_string(&response).unwrap_or_else(|_| {
            "{\"ok\":false,\"hit\":false,\"error\":\"serialize response\"}".to_string()
        })
    }

    #[cfg(test)]
    fn record_count(&self) -> usize {
        self.records.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_paths_reject_escape_and_absolute() {
        assert_eq!(normalize_relative("a/./b.ts").unwrap(), "a/b.ts");
        assert!(normalize_relative("../b.ts").is_err());
        assert!(normalize_relative("a/../b.ts").is_err());
        assert!(normalize_relative("/a/b.ts").is_err());
        assert!(normalize_relative("").is_err());
        assert!(normalize_relative(".").is_err());
    }

    #[test]
    fn descriptor_depends_on_recipe_and_pins_not_root_or_file_order() {
        let pins_a = vec![FilePin {
            path: "entry.ts".into(),
            sha256: sha256_hex(b"entry"),
            bytes: 5,
        }];
        let pins_b = pins_a.clone();
        let key = descriptor_key("diff", "entry.ts", "recipe", &pins_a);
        assert_eq!(key, descriptor_key("diff", "entry.ts", "recipe", &pins_b));
        assert_ne!(key, descriptor_key("diff", "entry.ts", "other", &pins_a));
        assert_ne!(key, descriptor_key("easel", "entry.ts", "recipe", &pins_a));
    }

    #[test]
    fn record_validation_rejects_tampered_key_and_unsorted_files() {
        let files = vec![
            FilePin {
                path: "a.ts".into(),
                sha256: sha256_hex(b"a"),
                bytes: 1,
            },
            FilePin {
                path: "b.ts".into(),
                sha256: sha256_hex(b"b"),
                bytes: 1,
            },
        ];
        let key = descriptor_key("diff", "a.ts", "recipe", &files);
        let mut record = Record {
            schema: 1,
            key: key.clone(),
            app: "diff".into(),
            entry: "a.ts".into(),
            recipe: "recipe".into(),
            files: files.clone(),
            artifact_sha256: sha256_hex(b"artifact"),
            artifact_bytes: 8,
        };
        assert!(validate_record(&record));
        record.key = sha256_hex(b"wrong");
        assert!(!validate_record(&record));
        record.key = key;
        record.files.reverse();
        assert!(!validate_record(&record));
    }

    #[test]
    fn open_creates_absolute_cache_and_empty_catalog() {
        let unique = format!(
            "pack-store-unit-{}-{}",
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let dir = std::env::temp_dir().join(unique);
        let store = Store::open(&dir).unwrap();
        assert!(store.cache_path().is_absolute());
        assert!(store.cache_path().join("packs").is_dir());
        assert_eq!(store.record_count(), 0);
        let _ = fs::remove_dir_all(&dir);
    }
}
