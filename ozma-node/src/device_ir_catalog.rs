// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Durable publisher catalog for signed Device IR bundles.
//!
//! This catalog authenticates a publisher-signed release and records who
//! published it. Publication authorization is a separate caller grant. It does
//! not assign a release to a node or authorize activation.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use axum::{
    body::Bytes,
    extract::{Extension, Path as AxumPath, Query, State},
    http::{header, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use ozma_component::update_contract::{ArtifactType, SignedUpdate};
use ozma_component::SigningTrustStore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const CATALOG_VERSION: u32 = 1;
const MAX_BUNDLE_BYTES: usize = 128 * 1024 * 1024;
const MAX_INDEX_BYTES: usize = 16 * 1024 * 1024;
const MAX_RELEASES: usize = 10_000;
const MAX_AUDIT_EVENTS: usize = 100_000;
const MAX_ID_BYTES: usize = 128;
const INDEX_FILE: &str = "catalog-v1.json";
const MAX_AUDIT_PAGE: usize = 1000;
const MAX_EXPORT_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum CatalogError {
    #[error("catalog root is not a private directory")]
    UnsafeRoot,
    #[error("catalog contains a symlink or unsafe file")]
    UnsafeFile,
    #[error("catalog file is malformed")]
    Corrupt,
    #[error("catalog operation exceeds a configured limit")]
    Limit,
    #[error("release metadata or bundle is invalid")]
    InvalidRelease,
    #[error("publisher signature is invalid or release is expired")]
    Publisher,
    #[error("release ID already exists with different content")]
    Conflict,
    #[error("release does not exist")]
    NotFound,
    #[error("catalog filesystem operation failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("catalog serialization failed: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PublishReleaseV1 {
    pub contract_version: u32,
    pub release: SignedUpdate,
    /// Hex-encoded artifact bytes. The signed release binds size and digest.
    pub artifact_hex: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CatalogReleaseV1 {
    pub contract_version: u32,
    pub release: SignedUpdate,
    pub blob_sha256: String,
    pub published_at: u64,
    pub published_by: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct CatalogIndex {
    contract_version: u32,
    releases: BTreeMap<String, CatalogReleaseV1>,
    audit: Vec<CatalogAuditEvent>,
}

impl Default for CatalogIndex {
    fn default() -> Self {
        Self {
            contract_version: CATALOG_VERSION,
            releases: BTreeMap::new(),
            audit: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CatalogAuditEvent {
    pub contract_version: u32,
    pub sequence: u64,
    pub event: String,
    pub release_id: String,
    pub target_id: String,
    pub publisher_key_id: String,
    pub actor_id: String,
    pub bundle_sha256: String,
    pub occurred_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CatalogAuditPageV1 {
    pub contract_version: u32,
    pub events: Vec<CatalogAuditEvent>,
    pub next_after: u64,
    pub has_more: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct AuditExportCursorV1 {
    contract_version: u32,
    last_sequence: u64,
}

#[derive(Clone)]
pub struct DeviceIrReleaseCatalog {
    root: Arc<PathBuf>,
    publisher_keys: Arc<SigningTrustStore>,
    // Serializes operations through this process. The OS lock below also
    // protects separate node processes sharing the catalog directory.
    operation: Arc<Mutex<()>>,
}

impl DeviceIrReleaseCatalog {
    pub fn open(
        root: impl AsRef<Path>,
        publisher_keys: SigningTrustStore,
    ) -> Result<Self, CatalogError> {
        if publisher_keys.is_empty() {
            return Err(CatalogError::InvalidRelease);
        }
        Self::open_inner(root, publisher_keys)
    }

    /// Open an existing local catalog for read-only audit export. This does
    /// not establish publisher trust; the empty key set makes publication fail
    /// signature verification.
    pub fn open_read_only(root: impl AsRef<Path>) -> Result<Self, CatalogError> {
        Self::open_inner(root, SigningTrustStore::new())
    }

    fn open_inner(
        root: impl AsRef<Path>,
        publisher_keys: SigningTrustStore,
    ) -> Result<Self, CatalogError> {
        let root = root.as_ref();
        fs::create_dir_all(root)?;
        reject_symlink(root)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(root, fs::Permissions::from_mode(0o700))?;
        }
        let root = fs::canonicalize(root)?;
        let catalog = Self {
            root: Arc::new(root),
            publisher_keys: Arc::new(publisher_keys),
            operation: Arc::new(Mutex::new(())),
        };
        {
            let _guard = catalog
                .operation
                .lock()
                .map_err(|_| CatalogError::Corrupt)?;
            let _file_lock = catalog.lock_file()?;
            let index = catalog.read_index()?;
            for release in index.releases.values() {
                let blob = catalog.read_blob(&release.blob_sha256)?;
                if blob.len() as u64 != release.release.payload.artifact_size
                    || digest(&blob) != release.blob_sha256
                {
                    return Err(CatalogError::Corrupt);
                }
            }
        }
        Ok(catalog)
    }

    pub fn publish(
        &self,
        actor_id: &str,
        request: PublishReleaseV1,
        now: u64,
    ) -> Result<CatalogReleaseV1, CatalogError> {
        if request.contract_version != CATALOG_VERSION
            || !safe_id(actor_id)
            || request.artifact_hex.len() > MAX_BUNDLE_BYTES.saturating_mul(2)
        {
            return Err(CatalogError::InvalidRelease);
        }
        let bytes = decode_hex(&request.artifact_hex).ok_or(CatalogError::InvalidRelease)?;
        let payload = &request.release.payload;
        if payload.artifact_type != ArtifactType::DeviceIrBundle
            || !safe_id(&payload.release_id)
            || !safe_id(&payload.target_id)
            || payload.compatible_hardware.is_empty()
        {
            return Err(CatalogError::InvalidRelease);
        }
        // Validate publisher authenticity and expiry against the signed
        // metadata itself. The caller's device_ir.publish grant is checked by
        // the HTTP boundary and never substituted for publisher trust.
        let validation_grants = BTreeSet::from([payload.required_permission.clone()]);
        request
            .release
            .verify(
                &self.publisher_keys,
                now,
                &payload.target_id,
                &payload.compatible_hardware[0],
                payload.runtime_abi,
                &validation_grants,
                &BTreeSet::new(),
                &bytes,
            )
            .map_err(|_| CatalogError::Publisher)?;
        let blob_sha256 = digest(&bytes);
        let id = payload.release_id.clone();
        let record = CatalogReleaseV1 {
            contract_version: CATALOG_VERSION,
            release: request.release,
            blob_sha256: blob_sha256.clone(),
            published_at: now,
            published_by: actor_id.to_owned(),
        };

        let _guard = self.operation.lock().map_err(|_| CatalogError::Corrupt)?;
        let _file_lock = self.lock_file()?;
        let mut index = self.read_index()?;
        if let Some(existing) = index.releases.get(&id) {
            if existing.release == record.release && existing.blob_sha256 == record.blob_sha256 {
                return Ok(existing.clone());
            }
            return Err(CatalogError::Conflict);
        }
        if index.releases.len() >= MAX_RELEASES || index.audit.len() >= MAX_AUDIT_EVENTS {
            return Err(CatalogError::Limit);
        }
        self.write_blob(&blob_sha256, &bytes)?;
        index.releases.insert(id.clone(), record.clone());
        index.audit.push(CatalogAuditEvent {
            contract_version: CATALOG_VERSION,
            sequence: index.audit.len() as u64 + 1,
            event: "device_ir.release.published".into(),
            release_id: id,
            target_id: record.release.payload.target_id.clone(),
            publisher_key_id: record.release.key_id.clone(),
            actor_id: actor_id.to_owned(),
            bundle_sha256: blob_sha256,
            occurred_at: now,
        });
        self.write_index(&index)?;
        Ok(record)
    }

    pub fn get(&self, release_id: &str) -> Result<(CatalogReleaseV1, Vec<u8>), CatalogError> {
        if !safe_id(release_id) {
            return Err(CatalogError::NotFound);
        }
        let _guard = self.operation.lock().map_err(|_| CatalogError::Corrupt)?;
        let _file_lock = self.lock_file()?;
        let index = self.read_index()?;
        let record = index
            .releases
            .get(release_id)
            .cloned()
            .ok_or(CatalogError::NotFound)?;
        let bytes = self.read_blob(&record.blob_sha256)?;
        if bytes.len() as u64 != record.release.payload.artifact_size
            || digest(&bytes) != record.blob_sha256
        {
            return Err(CatalogError::Corrupt);
        }
        Ok((record, bytes))
    }

    pub fn list(&self) -> Result<Vec<CatalogReleaseV1>, CatalogError> {
        let _guard = self.operation.lock().map_err(|_| CatalogError::Corrupt)?;
        let _file_lock = self.lock_file()?;
        Ok(self.read_index()?.releases.into_values().collect())
    }

    pub fn audit_page(&self, after: u64, limit: usize) -> Result<CatalogAuditPageV1, CatalogError> {
        if limit == 0 || limit > MAX_AUDIT_PAGE {
            return Err(CatalogError::Limit);
        }
        let _guard = self.operation.lock().map_err(|_| CatalogError::Corrupt)?;
        let _file_lock = self.lock_file()?;
        let index = self.read_index()?;
        let mut events = index
            .audit
            .into_iter()
            .filter(|event| event.sequence > after)
            .take(limit + 1)
            .collect::<Vec<_>>();
        let has_more = events.len() > limit;
        if has_more {
            events.pop();
        }
        let next_after = events.last().map_or(after, |event| event.sequence);
        Ok(CatalogAuditPageV1 {
            contract_version: CATALOG_VERSION,
            events,
            next_after,
            has_more,
        })
    }

    fn read_index(&self) -> Result<CatalogIndex, CatalogError> {
        let path = self.root.join(INDEX_FILE);
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(CatalogIndex::default());
            }
            Err(error) => return Err(error.into()),
            Ok(_) => reject_file(&path)?,
        }
        let metadata = fs::metadata(&path)?;
        if metadata.len() > MAX_INDEX_BYTES as u64 {
            return Err(CatalogError::Limit);
        }
        let bytes = fs::read(path)?;
        if bytes.len() > MAX_INDEX_BYTES {
            return Err(CatalogError::Limit);
        }
        let index: CatalogIndex =
            serde_json::from_slice(&bytes).map_err(|_| CatalogError::Corrupt)?;
        if index.contract_version != CATALOG_VERSION
            || index.releases.len() > MAX_RELEASES
            || index.audit.len() > MAX_AUDIT_EVENTS
        {
            return Err(CatalogError::Corrupt);
        }
        for (id, release) in &index.releases {
            if !safe_id(id)
                || release.contract_version != CATALOG_VERSION
                || release.release.payload.release_id != *id
                || release.release.payload.artifact_type != ArtifactType::DeviceIrBundle
                || release.release.payload.artifact_size > MAX_BUNDLE_BYTES as u64
                || release.blob_sha256 != release.release.payload.sha256
                || !safe_id(&release.published_by)
                || !valid_digest(&release.blob_sha256)
            {
                return Err(CatalogError::Corrupt);
            }
        }
        if index.audit.iter().any(|event| {
            event.contract_version != CATALOG_VERSION
                || event.event != "device_ir.release.published"
                || !safe_id(&event.release_id)
                || !safe_id(&event.target_id)
                || !safe_id(&event.actor_id)
                || !safe_id(&event.publisher_key_id)
                || !valid_digest(&event.bundle_sha256)
        }) {
            return Err(CatalogError::Corrupt);
        }
        if index
            .audit
            .iter()
            .enumerate()
            .any(|(position, event)| event.sequence != position as u64 + 1)
        {
            return Err(CatalogError::Corrupt);
        }
        Ok(index)
    }

    fn write_index(&self, index: &CatalogIndex) -> Result<(), CatalogError> {
        let bytes = serde_json::to_vec(index)?;
        if bytes.len() > MAX_INDEX_BYTES {
            return Err(CatalogError::Limit);
        }
        self.atomic_write(&self.root.join(INDEX_FILE), &bytes)
    }

    fn read_blob(&self, sha256: &str) -> Result<Vec<u8>, CatalogError> {
        if !valid_digest(sha256) {
            return Err(CatalogError::Corrupt);
        }
        let path = self.root.join(format!("blob-{sha256}"));
        reject_file(&path)?;
        let metadata = fs::metadata(&path)?;
        if metadata.len() > MAX_BUNDLE_BYTES as u64 {
            return Err(CatalogError::Limit);
        }
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        File::open(path)?
            .take(MAX_BUNDLE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_BUNDLE_BYTES {
            return Err(CatalogError::Limit);
        }
        Ok(bytes)
    }

    fn write_blob(&self, sha256: &str, bytes: &[u8]) -> Result<(), CatalogError> {
        if bytes.len() > MAX_BUNDLE_BYTES || !valid_digest(sha256) || digest(bytes) != sha256 {
            return Err(CatalogError::Limit);
        }
        let path = self.root.join(format!("blob-{sha256}"));
        if path.exists() {
            reject_file(&path)?;
            let existing = self.read_blob(sha256)?;
            return if existing == bytes {
                Ok(())
            } else {
                Err(CatalogError::Corrupt)
            };
        }
        self.atomic_write(&path, bytes)
    }

    fn atomic_write(&self, path: &Path, bytes: &[u8]) -> Result<(), CatalogError> {
        static NEXT_TEMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let parent = path.parent().ok_or(CatalogError::UnsafeRoot)?;
        let mut temp = None;
        for _ in 0..32 {
            let serial = NEXT_TEMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let candidate = parent.join(format!(".catalog-{}-{serial}.tmp", std::process::id()));
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
            {
                Ok(mut file) => {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        file.set_permissions(fs::Permissions::from_mode(0o600))?;
                    }
                    file.write_all(bytes)?;
                    file.sync_all()?;
                    temp = Some(candidate);
                    break;
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.into()),
            }
        }
        let temp = temp.ok_or(CatalogError::UnsafeFile)?;
        fs::rename(&temp, path)?;
        File::open(parent)?.sync_all()?;
        Ok(())
    }

    fn lock_file(&self) -> Result<CatalogFileLock, CatalogError> {
        let path = self.root.join("catalog.lock");
        if !path.exists() {
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        file.set_permissions(fs::Permissions::from_mode(0o600))?;
                    }
                    file.sync_all()?;
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.into()),
            }
        }
        reject_file(&path)?;
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            // SAFETY: flock operates on this owned file descriptor; the lock is
            // released when CatalogFileLock drops and closes the file.
            let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
            if result != 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            Ok(CatalogFileLock { file })
        }
        #[cfg(not(unix))]
        {
            let _ = file;
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "Device IR release catalog requires an OS file-lock implementation",
            )
            .into())
        }
    }
}

/// Export one bounded page of publication events into a local JSONL sink.
/// Event sequence is the idempotency key. The sink is synced before the cursor
/// is atomically advanced; if the process stops between those writes, the next
/// run recovers its sequence from the sink and does not duplicate events.
pub fn export_audit_once(
    catalog: &DeviceIrReleaseCatalog,
    cursor_path: &Path,
    jsonl_path: &Path,
    limit: usize,
) -> Result<u64, CatalogError> {
    if limit == 0 || limit > MAX_AUDIT_PAGE {
        return Err(CatalogError::Limit);
    }
    let parent = jsonl_path.parent().ok_or(CatalogError::UnsafeRoot)?;
    fs::create_dir_all(parent)?;
    reject_symlink(parent)?;
    let cursor_parent = cursor_path.parent().ok_or(CatalogError::UnsafeRoot)?;
    fs::create_dir_all(cursor_parent)?;
    reject_symlink(cursor_parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
    }
    let lock_path = jsonl_path.with_extension("jsonl.lock");
    let _export_lock = lock_export_file(&lock_path)?;
    let mut output = read_export_events(jsonl_path)?;
    let cursor = read_export_cursor(cursor_path)?;
    if cursor > output {
        return Err(CatalogError::Corrupt);
    }
    if output > cursor {
        write_export_cursor(
            cursor_path,
            &AuditExportCursorV1 {
                contract_version: CATALOG_VERSION,
                last_sequence: output,
            },
        )?;
    }
    let page = catalog.audit_page(output, limit)?;
    if let Some(first) = page.events.first() {
        if first.sequence != output + 1 {
            return Err(CatalogError::Corrupt);
        }
        for pair in page.events.windows(2) {
            if pair[1].sequence != pair[0].sequence + 1 {
                return Err(CatalogError::Corrupt);
            }
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(jsonl_path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        for event in &page.events {
            serde_json::to_writer(&mut file, event)?;
            file.write_all(b"\n")?;
        }
        if file.metadata()?.len() > MAX_EXPORT_BYTES {
            return Err(CatalogError::Limit);
        }
        file.sync_all()?;
        output = page.next_after;
    }
    write_export_cursor(
        cursor_path,
        &AuditExportCursorV1 {
            contract_version: CATALOG_VERSION,
            last_sequence: output,
        },
    )?;
    Ok(output)
}

fn read_export_events(path: &Path) -> Result<u64, CatalogError> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error.into()),
        Ok(_) => reject_file(path)?,
    }
    let mut bytes = fs::read(path)?;
    if bytes.len() as u64 > MAX_EXPORT_BYTES {
        return Err(CatalogError::Limit);
    }
    if !bytes.is_empty() && !bytes.ends_with(b"\n") {
        let complete = bytes
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |i| i + 1);
        let file = OpenOptions::new().write(true).open(path)?;
        file.set_len(complete as u64)?;
        file.sync_all()?;
        bytes.truncate(complete);
    }
    let mut last = 0u64;
    for line in bytes
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        let event: CatalogAuditEvent =
            serde_json::from_slice(line).map_err(|_| CatalogError::Corrupt)?;
        if event.contract_version != CATALOG_VERSION
            || event.sequence != last + 1
            || event.event != "device_ir.release.published"
            || !valid_digest(&event.bundle_sha256)
        {
            return Err(CatalogError::Corrupt);
        }
        last = event.sequence;
    }
    Ok(last)
}

fn read_export_cursor(path: &Path) -> Result<u64, CatalogError> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error.into()),
        Ok(_) => reject_file(path)?,
    }
    let cursor: AuditExportCursorV1 =
        serde_json::from_slice(&fs::read(path)?).map_err(|_| CatalogError::Corrupt)?;
    if cursor.contract_version != CATALOG_VERSION {
        return Err(CatalogError::Corrupt);
    }
    Ok(cursor.last_sequence)
}

fn write_export_cursor(path: &Path, cursor: &AuditExportCursorV1) -> Result<(), CatalogError> {
    let bytes = serde_json::to_vec(cursor)?;
    let parent = path.parent().ok_or(CatalogError::UnsafeRoot)?;
    static TEMP_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let temp = parent.join(format!(
        ".audit-cursor-{}-{}.tmp",
        std::process::id(),
        TEMP_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(&bytes)?;
    file.sync_all()?;
    fs::rename(&temp, path)?;
    File::open(parent)?.sync_all()?;
    Ok(())
}

fn lock_export_file(path: &Path) -> Result<CatalogFileLock, CatalogError> {
    if !path.exists() {
        match OpenOptions::new().write(true).create_new(true).open(path) {
            Ok(file) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    file.set_permissions(fs::Permissions::from_mode(0o600))?;
                }
                file.sync_all()?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    }
    reject_file(path)?;
    let file = OpenOptions::new().read(true).write(true).open(path)?;
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: this owned descriptor remains open for the lock guard life.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(CatalogFileLock { file })
    }
    #[cfg(not(unix))]
    {
        let _ = file;
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "audit export requires an OS file-lock implementation",
        )
        .into())
    }
}

struct CatalogFileLock {
    file: File,
}

impl Drop for CatalogFileLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            // SAFETY: this descriptor remains open for the lifetime of the
            // guard and is the descriptor locked by `lock_file`.
            let _ = unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
        }
    }
}

#[derive(Clone)]
struct HttpState {
    catalog: DeviceIrReleaseCatalog,
}

pub fn router(catalog: DeviceIrReleaseCatalog) -> Router {
    Router::new()
        .route("/api/v1/device-ir/releases", post(publish).get(list))
        .route("/api/v1/device-ir/releases/:id", get(get_release))
        .route("/api/v1/device-ir/releases/:id/bundle", get(get_bundle))
        .route("/api/v1/device-ir/audit", get(audit_page))
        .layer(axum::extract::DefaultBodyLimit::max(
            MAX_BUNDLE_BYTES * 2 + 2 * 1024 * 1024,
        ))
        .with_state(HttpState { catalog })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AuditQuery {
    #[serde(default)]
    after: u64,
    #[serde(default = "default_audit_page_limit")]
    limit: usize,
}

fn default_audit_page_limit() -> usize {
    100
}

async fn audit_page(
    State(state): State<HttpState>,
    principal: Option<Extension<ozma_api::AuthenticatedPrincipal>>,
    Query(query): Query<AuditQuery>,
) -> Response {
    if !principal
        .as_ref()
        .is_some_and(|p| has_grant(&p.0.grants, "device_ir.audit.read"))
    {
        return forbidden();
    }
    match state.catalog.audit_page(query.after, query.limit) {
        Ok(page) => Json(page).into_response(),
        Err(CatalogError::Limit) => StatusCode::BAD_REQUEST.into_response(),
        Err(_) => server_error(),
    }
}

async fn publish(
    State(state): State<HttpState>,
    principal: Option<Extension<ozma_api::AuthenticatedPrincipal>>,
    Json(request): Json<PublishReleaseV1>,
) -> Response {
    let Some(principal) = principal else {
        return forbidden();
    };
    if !has_grant(&principal.0.grants, "device_ir.publish") {
        return forbidden();
    }
    let now = match now_unix() {
        Some(now) => now,
        None => return server_error(),
    };
    match state.catalog.publish(&principal.0.id, request, now) {
        Ok(release) => Json(release).into_response(),
        Err(CatalogError::Conflict) => StatusCode::CONFLICT.into_response(),
        Err(CatalogError::Publisher | CatalogError::InvalidRelease) => {
            StatusCode::UNPROCESSABLE_ENTITY.into_response()
        }
        Err(CatalogError::Limit) => StatusCode::PAYLOAD_TOO_LARGE.into_response(),
        Err(CatalogError::Io(_) | CatalogError::UnsafeRoot | CatalogError::UnsafeFile) => {
            server_error()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn list(
    State(state): State<HttpState>,
    principal: Option<Extension<ozma_api::AuthenticatedPrincipal>>,
) -> Response {
    if !principal
        .as_ref()
        .is_some_and(|p| has_grant(&p.0.grants, "device_ir.read"))
    {
        return forbidden();
    }
    match state.catalog.list() {
        Ok(releases) => Json(releases).into_response(),
        Err(_) => server_error(),
    }
}

async fn get_release(
    State(state): State<HttpState>,
    principal: Option<Extension<ozma_api::AuthenticatedPrincipal>>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if !principal
        .as_ref()
        .is_some_and(|p| has_grant(&p.0.grants, "device_ir.read"))
    {
        return forbidden();
    }
    match state.catalog.get(&id) {
        Ok((record, _)) => Json(record).into_response(),
        Err(CatalogError::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Err(_) => server_error(),
    }
}

async fn get_bundle(
    State(state): State<HttpState>,
    principal: Option<Extension<ozma_api::AuthenticatedPrincipal>>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if !principal
        .as_ref()
        .is_some_and(|p| has_grant(&p.0.grants, "device_ir.read"))
    {
        return forbidden();
    }
    match state.catalog.get(&id) {
        Ok((record, bytes)) => {
            let mut response = Bytes::from(bytes).into_response();
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            );
            if let Ok(value) = HeaderValue::from_str(&record.blob_sha256) {
                response.headers_mut().insert("x-ozma-sha256", value);
            }
            response
        }
        Err(CatalogError::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Err(_) => server_error(),
    }
}

fn has_grant(grants: &BTreeSet<String>, grant: &str) -> bool {
    grants.contains("*") || grants.contains(grant)
}

fn forbidden() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(serde_json::json!({"error":"device_ir grant required"})),
    )
        .into_response()
}

fn server_error() -> Response {
    StatusCode::INTERNAL_SERVER_ERROR.into_response()
}

fn now_unix() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

fn safe_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_ID_BYTES
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn decode_hex(value: &str) -> Option<Vec<u8>> {
    if !value.len().is_multiple_of(2) || value.len() > MAX_BUNDLE_BYTES.saturating_mul(2) {
        return None;
    }
    let mut out = Vec::with_capacity(value.len() / 2);
    for pair in value.as_bytes().as_chunks::<2>().0 {
        let n = |b: u8| match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        };
        out.push((n(pair[0])? << 4) | n(pair[1])?);
    }
    Some(out)
}

fn reject_symlink(path: &Path) -> Result<(), CatalogError> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(CatalogError::UnsafeRoot);
    }
    Ok(())
}

fn reject_file(path: &Path) -> Result<(), CatalogError> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(CatalogError::UnsafeFile);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err(CatalogError::UnsafeFile);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use ozma_component::update_contract::{UpdatePayload, CONTRACT_VERSION};
    use ozma_crypto::IdentityKeyPair;
    use std::sync::atomic::{AtomicU64, Ordering};
    use tower::ServiceExt;

    static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

    fn temp_dir() -> PathBuf {
        let n = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("ozma-device-ir-catalog-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn setup() -> (
        DeviceIrReleaseCatalog,
        IdentityKeyPair,
        Vec<u8>,
        SignedUpdate,
        u64,
    ) {
        let key = IdentityKeyPair::from_seed(&[0x42; 32]);
        let bytes = b"device ir release bytes".to_vec();
        let now = 1_800_000_000;
        let signed = SignedUpdate::sign(
            UpdatePayload {
                contract_version: CONTRACT_VERSION,
                release_id: "release-1".into(),
                operation: "device_ir_activate".into(),
                flash_method_id: None,
                artifact_type: ArtifactType::DeviceIrBundle,
                target_id: "node-family".into(),
                compatible_hardware: vec!["board-r1".into()],
                artifact_size: bytes.len() as u64,
                sha256: digest(&bytes),
                expires_at: now + 3600,
                required_permission: "device_ir.activate".into(),
                runtime_abi: Some(1),
                capabilities: BTreeSet::new(),
                resource_bindings: BTreeSet::new(),
                signature_algorithm: None,
            },
            "publisher-1".into(),
            &key,
        );
        let mut publisher_keys = SigningTrustStore::new();
        publisher_keys
            .insert_ed25519("publisher-1", key.public_key())
            .unwrap();
        let catalog = DeviceIrReleaseCatalog::open(temp_dir(), publisher_keys).unwrap();
        (catalog, key, bytes, signed, now)
    }

    fn request(signed: SignedUpdate, bytes: &[u8]) -> PublishReleaseV1 {
        PublishReleaseV1 {
            contract_version: CATALOG_VERSION,
            release: signed,
            artifact_hex: bytes.iter().map(|b| format!("{b:02x}")).collect(),
        }
    }

    #[test]
    fn publish_is_idempotent_durable_and_binds_audit_to_commit() {
        let (catalog, key, bytes, signed, now) = setup();
        let first = catalog
            .publish("publisher-operator", request(signed.clone(), &bytes), now)
            .unwrap();
        let again = catalog
            .publish("publisher-operator", request(signed, &bytes), now)
            .unwrap();
        assert_eq!(first, again);
        assert_eq!(catalog.list().unwrap(), vec![first.clone()]);
        let (root, keys) = ((*catalog.root).clone(), (*catalog.publisher_keys).clone());
        drop(catalog);
        let reopened = DeviceIrReleaseCatalog::open(root.clone(), keys).unwrap();
        assert_eq!(reopened.get("release-1").unwrap().1, bytes);
        let index: CatalogIndex =
            serde_json::from_slice(&fs::read(root.join(INDEX_FILE)).unwrap()).unwrap();
        assert_eq!(index.audit.len(), 1);
        assert_eq!(index.audit[0].event, "device_ir.release.published");
        let _ = key;
    }

    #[test]
    fn conflicting_release_id_and_corrupt_bundle_fail_closed() {
        let (catalog, key, bytes, signed, now) = setup();
        catalog
            .publish("publisher-operator", request(signed.clone(), &bytes), now)
            .unwrap();
        let altered = b"different release";
        let conflicting = SignedUpdate::sign(
            UpdatePayload {
                sha256: digest(altered),
                artifact_size: altered.len() as u64,
                ..signed.payload.clone()
            },
            "publisher-1".into(),
            &key,
        );
        assert!(matches!(
            catalog.publish("publisher-operator", request(conflicting, altered), now),
            Err(CatalogError::Conflict)
        ));
        let blob = catalog.root.join(format!("blob-{}", digest(&bytes)));
        fs::write(blob, b"tampered").unwrap();
        assert!(matches!(
            catalog.get("release-1"),
            Err(CatalogError::UnsafeFile) | Err(CatalogError::Corrupt)
        ));
    }

    #[tokio::test]
    async fn publish_route_requires_its_own_grant() {
        let (catalog, _, bytes, signed, _) = setup();
        let app = router(catalog);
        let body = serde_json::to_vec(&request(signed, &bytes)).unwrap();
        let denied = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/device-ir/releases")
                    .header("content-type", "application/json")
                    .extension(ozma_api::AuthenticatedPrincipal {
                        id: "reader".into(),
                        grants: BTreeSet::from(["device_ir.read".into()]),
                    })
                    .body(Body::from(body.clone()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);
        let allowed = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/device-ir/releases")
                    .header("content-type", "application/json")
                    .extension(ozma_api::AuthenticatedPrincipal {
                        id: "operator".into(),
                        grants: BTreeSet::from(["device_ir.publish".into()]),
                    })
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(allowed.status(), StatusCode::OK);
    }

    fn publish_numbered(catalog: &DeviceIrReleaseCatalog, n: u8) {
        let key = IdentityKeyPair::from_seed(&[0x42; 32]);
        let bytes = vec![b'a' + n];
        let now = 1_800_000_000;
        let signed = SignedUpdate::sign(
            UpdatePayload {
                contract_version: CONTRACT_VERSION,
                release_id: format!("release-{n}"),
                operation: "device_ir_activate".into(),
                flash_method_id: None,
                artifact_type: ArtifactType::DeviceIrBundle,
                target_id: "node-family".into(),
                compatible_hardware: vec!["board-r1".into()],
                artifact_size: bytes.len() as u64,
                sha256: digest(&bytes),
                expires_at: now + 3600,
                required_permission: "device_ir.activate".into(),
                runtime_abi: Some(1),
                capabilities: BTreeSet::new(),
                resource_bindings: BTreeSet::new(),
                signature_algorithm: None,
            },
            "publisher-1".into(),
            &key,
        );
        catalog
            .publish("publisher-operator", request(signed, &bytes), now)
            .unwrap();
    }

    #[test]
    fn audit_pages_are_stable_bounded_and_contiguous() {
        let (catalog, _, _, _, _) = setup();
        publish_numbered(&catalog, 1);
        publish_numbered(&catalog, 2);
        publish_numbered(&catalog, 3);

        let first = catalog.audit_page(0, 2).unwrap();
        assert_eq!(
            first.events.iter().map(|e| e.sequence).collect::<Vec<_>>(),
            [1, 2]
        );
        assert_eq!(first.next_after, 2);
        assert!(first.has_more);
        let second = catalog.audit_page(first.next_after, 2).unwrap();
        assert_eq!(
            second.events.iter().map(|e| e.sequence).collect::<Vec<_>>(),
            [3]
        );
        assert_eq!(second.next_after, 3);
        assert!(!second.has_more);
        assert_eq!(catalog.audit_page(2, 2).unwrap(), second);
        assert!(catalog.audit_page(0, 0).is_err());
        assert!(catalog.audit_page(0, MAX_AUDIT_PAGE + 1).is_err());
    }

    #[test]
    fn audit_export_recovers_after_append_before_cursor_and_never_duplicates() {
        let (catalog, _, _, _, _) = setup();
        publish_numbered(&catalog, 1);
        publish_numbered(&catalog, 2);
        publish_numbered(&catalog, 3);
        let temp = tempfile::tempdir().unwrap();
        let cursor = temp.path().join("cursor.json");
        let output = temp.path().join("audit.jsonl");

        assert_eq!(export_audit_once(&catalog, &cursor, &output, 2).unwrap(), 2);
        // Return value is the durable high-water sequence, even when no new
        // events are available on this invocation.
        assert_eq!(export_audit_once(&catalog, &cursor, &output, 2).unwrap(), 3);
        let mut cursor_state: AuditExportCursorV1 =
            serde_json::from_slice(&fs::read(&cursor).unwrap()).unwrap();
        // Simulate a crash after the JSONL fsync but before cursor replacement.
        cursor_state.last_sequence = 1;
        fs::write(&cursor, serde_json::to_vec(&cursor_state).unwrap()).unwrap();
        assert_eq!(export_audit_once(&catalog, &cursor, &output, 2).unwrap(), 3);

        let mut file = OpenOptions::new().append(true).open(&output).unwrap();
        file.write_all(b"{partial").unwrap();
        file.sync_all().unwrap();
        assert_eq!(export_audit_once(&catalog, &cursor, &output, 2).unwrap(), 3);
        let lines = fs::read_to_string(&output).unwrap();
        let events = lines
            .lines()
            .map(|line| serde_json::from_str::<CatalogAuditEvent>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            events
                .iter()
                .map(|event| event.sequence)
                .collect::<Vec<_>>(),
            [1, 2, 3]
        );
        assert_eq!(read_export_cursor(&cursor).unwrap(), 3);
    }

    #[tokio::test]
    async fn audit_route_requires_dedicated_grant_and_pages_events() {
        let (catalog, _, bytes, signed, now) = setup();
        catalog
            .publish("publisher-operator", request(signed, &bytes), now)
            .unwrap();
        let app = router(catalog);
        let denied = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/device-ir/audit?after=0&limit=10")
                    .extension(ozma_api::AuthenticatedPrincipal {
                        id: "release-reader".into(),
                        grants: BTreeSet::from(["device_ir.read".into()]),
                    })
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);
        let allowed = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/device-ir/audit?after=0&limit=10")
                    .extension(ozma_api::AuthenticatedPrincipal {
                        id: "audit-reader".into(),
                        grants: BTreeSet::from(["device_ir.audit.read".into()]),
                    })
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(allowed.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(allowed.into_body(), 64 * 1024)
            .await
            .unwrap();
        let page: CatalogAuditPageV1 = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(page.events.len(), 1);
        assert_eq!(page.events[0].sequence, 1);
        assert_eq!(page.events[0].release_id, "release-1");
    }

    #[test]
    fn rejects_bad_publisher_signature_and_expired_release() {
        let (catalog, _, bytes, signed, now) = setup();
        let mut forged = signed.clone();
        forged.signature_hex = "00".repeat(64);
        assert!(matches!(
            catalog.publish("operator", request(forged, &bytes), now),
            Err(CatalogError::Publisher)
        ));
        let expired = SignedUpdate::sign(
            UpdatePayload {
                expires_at: now,
                ..signed.payload
            },
            "publisher-1".into(),
            &IdentityKeyPair::from_seed(&[0x42; 32]),
        );
        assert!(matches!(
            catalog.publish("operator", request(expired, &bytes), now),
            Err(CatalogError::Publisher)
        ));
    }
}
