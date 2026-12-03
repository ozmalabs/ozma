//! Userspace storage for signed node component packages.
//!
//! This module deliberately does not load native code. Network delivery and
//! signature verification are separate gates; only verified bytes should be
//! passed to the runtime loader once native execution is explicitly enabled.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use ozma_component::{ComponentManifest, SignedComponentRelease, VerifiedComponentRelease};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

/// Maximum artifact size accepted by local staging (128 MiB).
pub const MAX_COMPONENT_ARTIFACT_BYTES: usize = 128 * 1024 * 1024;
/// Maximum retained artifacts, including the active and rollback version.
pub const MAX_COMPONENT_STORE_BYTES: u64 = 512 * 1024 * 1024;
const STATE_FILE: &str = "state-v1.json";

#[derive(Debug, Error)]
pub enum ComponentStoreError {
    #[error("invalid component id: {0}")]
    InvalidId(String),
    #[error("invalid component version: {0}")]
    InvalidVersion(String),
    #[error("component artifact exceeds the {limit}-byte size limit")]
    TooLarge { limit: usize },
    #[error("component artifact digest mismatch: expected {expected}, got {actual}")]
    DigestMismatch { expected: String, actual: String },
    #[error("component store I/O: {0}")]
    Io(#[from] io::Error),
    #[error("component state JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unsupported component state schema version {0}")]
    UnsupportedSchema(u32),
    #[error("verified component release rejected: {0}")]
    ReleaseVerification(String),
    #[error("stale signed catalog generation {received}; current is {current}")]
    StaleCatalog { received: u64, current: u64 },
    #[error("component store would exceed its {limit}-byte retained artifact limit")]
    StoreTooLarge { limit: u64 },
}

/// Persistent summary for a component package managed by this node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredComponent {
    pub version: String,
    pub sha256: String,
    pub state: String,
    pub artifact: String,
    pub release_id: Option<String>,
    #[serde(default)]
    pub signed_release: Option<SignedComponentRelease>,
    pub manifest: Option<ComponentManifest>,
    pub target_triple: Option<String>,
    #[serde(default)]
    pub previous_good: Option<Box<StoredComponent>>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub last_attempt: Option<ComponentAttempt>,
}

/// Bounded summary of the most recent failed or rolled-back update.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentAttempt {
    pub release_id: Option<String>,
    pub version: String,
    pub sha256: String,
    pub result: String,
    pub failure: String,
}

/// Versioned local state. Paths are relative to the store root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentStoreState {
    pub schema_version: u32,
    pub components: BTreeMap<String, StoredComponent>,
    #[serde(default)]
    pub catalog_generation: u64,
    #[serde(default)]
    pub revoked_release_ids: Vec<String>,
}

impl Default for ComponentStoreState {
    fn default() -> Self {
        Self {
            schema_version: 1,
            components: BTreeMap::new(),
            catalog_generation: 0,
            revoked_release_ids: Vec::new(),
        }
    }
}

/// Local userspace artifact cache and persistent lifecycle state.
#[derive(Debug, Clone)]
pub struct ComponentStore {
    root: PathBuf,
}

impl ComponentStore {
    /// Open a store at an operator-selected userspace path.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, ComponentStoreError> {
        let root = root.into();
        fs::create_dir_all(&root)?;
        Ok(Self { root })
    }

    /// Default per-user data directory; never selects a system-wide path.
    pub fn default_user_dir() -> PathBuf {
        #[cfg(windows)]
        if let Some(path) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(path).join("Ozma").join("components");
        }

        #[cfg(not(windows))]
        if let Some(path) = std::env::var_os("XDG_STATE_HOME") {
            return PathBuf::from(path).join("ozma").join("components");
        }

        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home)
                .join(".local")
                .join("state")
                .join("ozma")
                .join("components");
        }
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(".ozma-state")
            .join("components")
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn state(&self) -> Result<ComponentStoreState, ComponentStoreError> {
        let path = self.root.join(STATE_FILE);
        if !path.exists() {
            return Ok(ComponentStoreState::default());
        }
        let state: ComponentStoreState = serde_json::from_slice(&fs::read(path)?)?;
        if state.schema_version != 1 {
            return Err(ComponentStoreError::UnsupportedSchema(state.schema_version));
        }
        Ok(state)
    }

    /// Stage an artifact under an ID/version/digest-derived path.
    ///
    /// The method validates identifiers, version syntax, size, and an optional
    /// expected digest. It does not assert publisher authenticity; callers must
    /// verify a signed release record before staging network-provided bytes.
    fn stage_artifact(
        &self,
        id: &str,
        version: &str,
        bytes: &[u8],
        expected_sha256: Option<&str>,
    ) -> Result<StoredComponent, ComponentStoreError> {
        if !valid_component_id(id) {
            return Err(ComponentStoreError::InvalidId(id.to_owned()));
        }
        let parsed_version = semver::Version::parse(version)
            .map_err(|_| ComponentStoreError::InvalidVersion(version.to_owned()))?;
        if bytes.len() > MAX_COMPONENT_ARTIFACT_BYTES {
            return Err(ComponentStoreError::TooLarge {
                limit: MAX_COMPONENT_ARTIFACT_BYTES,
            });
        }

        let digest = hex_sha256(bytes);
        if let Some(expected) = expected_sha256 {
            if !is_sha256(expected) || !expected.eq_ignore_ascii_case(&digest) {
                return Err(ComponentStoreError::DigestMismatch {
                    expected: expected.to_owned(),
                    actual: digest,
                });
            }
        }

        let relative = PathBuf::from("artifacts")
            .join(id)
            .join(parsed_version.to_string())
            .join(format!("{digest}.ozmc"));
        let destination = self.root.join(&relative);
        let parent = destination.parent().expect("artifact path has parent");
        fs::create_dir_all(parent)?;

        if !destination.exists() {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let temporary = parent.join(format!(".stage-{}-{nanos}.tmp", std::process::id()));
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&temporary)?;
            if let Err(error) = file.write_all(bytes).and_then(|_| file.sync_all()) {
                let _ = fs::remove_file(&temporary);
                return Err(ComponentStoreError::Io(error));
            }
            drop(file);
            if let Err(error) = fs::rename(&temporary, &destination) {
                let _ = fs::remove_file(&temporary);
                if !destination.exists() {
                    return Err(ComponentStoreError::Io(error));
                }
            }
        }

        let stored = StoredComponent {
            version: parsed_version.to_string(),
            sha256: digest,
            state: "staged".to_owned(),
            artifact: relative.to_string_lossy().into_owned(),
            release_id: None,
            signed_release: None,
            manifest: None,
            target_triple: None,
            previous_good: None,
            last_error: None,
            last_attempt: None,
        };
        Ok(stored)
    }

    /// Stage only after the signed release was verified by `ozma-component`.
    /// The release ID and manifest are persisted for status and recovery work.
    pub fn stage_verified_release(
        &self,
        release: &VerifiedComponentRelease,
        bytes: &[u8],
    ) -> Result<StoredComponent, ComponentStoreError> {
        release
            .verify_artifact(bytes)
            .map_err(|error| ComponentStoreError::ReleaseVerification(error.to_string()))?;
        let payload = release.payload();
        let state = self.state()?;
        self.prune_artifacts(&state)?;
        if state.revoked_release_ids.contains(&payload.release_id) {
            return Err(ComponentStoreError::ReleaseVerification(
                "release was revoked by a signed catalog".to_owned(),
            ));
        }
        let prior_state = state.clone();
        let prior = state.components.get(&payload.manifest.id).cloned();
        let mut stored = self.stage_artifact(
            &payload.manifest.id,
            &payload.manifest.version.to_string(),
            bytes,
            Some(&payload.artifact_sha256),
        )?;
        stored.release_id = Some(payload.release_id.clone());
        stored.signed_release = Some(release.signed_record().clone());
        stored.manifest = Some(payload.manifest.clone());
        stored.target_triple = Some(payload.target_triple.clone());
        let mut state = state;
        if let Some(previous) = prior {
            stored.previous_good = if matches!(previous.state.as_str(), "active" | "rolled_back") {
                let mut previous = previous;
                previous.previous_good = None;
                Some(Box::new(previous))
            } else {
                previous.previous_good.clone()
            };
        }
        state
            .components
            .insert(payload.manifest.id.clone(), stored.clone());
        if self.retained_artifact_bytes(&state)? > MAX_COMPONENT_STORE_BYTES {
            self.prune_artifacts(&prior_state)?;
            return Err(ComponentStoreError::StoreTooLarge {
                limit: MAX_COMPONENT_STORE_BYTES,
            });
        }
        self.write_state(&state)?;
        self.prune_artifacts(&state)?;
        Ok(stored)
    }

    /// Read the artifact from a path derived from its validated manifest and
    /// digest. Canonicalization prevents state edits/symlinks escaping the store.
    pub fn read_artifact(
        &self,
        component: &StoredComponent,
    ) -> Result<Vec<u8>, ComponentStoreError> {
        let path = self.artifact_path(component)?;
        let bytes = fs::read(path)?;
        let actual = hex_sha256(&bytes);
        if !component.sha256.eq_ignore_ascii_case(&actual) {
            return Err(ComponentStoreError::DigestMismatch {
                expected: component.sha256.clone(),
                actual,
            });
        }
        Ok(bytes)
    }

    pub fn artifact_path(
        &self,
        component: &StoredComponent,
    ) -> Result<PathBuf, ComponentStoreError> {
        let manifest = component.manifest.as_ref().ok_or_else(|| {
            ComponentStoreError::ReleaseVerification("stored manifest is missing".into())
        })?;
        if !valid_component_id(&manifest.id) || !is_sha256(&component.sha256) {
            return Err(ComponentStoreError::ReleaseVerification(
                "invalid stored artifact metadata".into(),
            ));
        }
        let version = semver::Version::parse(&component.version)
            .map_err(|_| ComponentStoreError::InvalidVersion(component.version.clone()))?;
        let path = self
            .root
            .join("artifacts")
            .join(&manifest.id)
            .join(version.to_string())
            .join(format!("{}.ozmc", component.sha256));
        let root = fs::canonicalize(&self.root)?;
        let path = fs::canonicalize(path)?;
        if !path.starts_with(&root) {
            return Err(ComponentStoreError::ReleaseVerification(
                "artifact path escapes component store".into(),
            ));
        }
        let metadata = fs::metadata(&path)?;
        if metadata.len() > MAX_COMPONENT_ARTIFACT_BYTES as u64 {
            return Err(ComponentStoreError::TooLarge {
                limit: MAX_COMPONENT_ARTIFACT_BYTES,
            });
        }
        Ok(path)
    }

    pub fn mark_active(&self, id: &str) -> Result<(), ComponentStoreError> {
        let mut state = self.state()?;
        let component = state
            .components
            .get_mut(id)
            .ok_or_else(|| ComponentStoreError::InvalidId(id.to_owned()))?;
        if component.state != "rolled_back" {
            component.state = "active".to_owned();
            component.last_error = None;
        }
        self.write_state(&state)
    }

    /// Restore the last known-good version after a startup activation failure.
    pub fn rollback_failed(
        &self,
        id: &str,
        reason: &str,
    ) -> Result<Option<StoredComponent>, ComponentStoreError> {
        let mut state = self.state()?;
        let Some(current) = state.components.get(id).cloned() else {
            return Ok(None);
        };
        let failed_attempt = ComponentAttempt {
            release_id: current.release_id.clone(),
            version: current.version.clone(),
            sha256: current.sha256.clone(),
            result: if current.previous_good.is_some() {
                "rolled_back".to_owned()
            } else {
                "failed".to_owned()
            },
            failure: reason.chars().take(128).collect(),
        };
        let previous = current.previous_good.map(|mut previous| {
            previous.state = "rolled_back".to_owned();
            previous.last_error = Some(reason.chars().take(512).collect());
            previous.last_attempt = Some(failed_attempt.clone());
            *previous
        });
        if let Some(previous) = previous {
            state.components.insert(id.to_owned(), previous.clone());
            self.write_state(&state)?;
            self.prune_artifacts(&state)?;
            Ok(Some(previous))
        } else {
            let component = state
                .components
                .get_mut(id)
                .expect("current component remains present");
            component.state = "failed".to_owned();
            component.last_error = Some(reason.chars().take(512).collect());
            component.last_attempt = Some(failed_attempt);
            self.write_state(&state)?;
            self.prune_artifacts(&state)?;
            Ok(None)
        }
    }

    /// Persist signed catalog freshness and revocations before accepting
    /// releases. Older generations cannot restore a previously revoked build.
    pub fn record_catalog_generation(
        &self,
        generation: u64,
        revoked_release_ids: &[String],
    ) -> Result<(), ComponentStoreError> {
        let mut state = self.state()?;
        if generation < state.catalog_generation {
            return Err(ComponentStoreError::StaleCatalog {
                received: generation,
                current: state.catalog_generation,
            });
        }
        state.catalog_generation = generation;
        // Keep a bounded history so removing a revoked release from a later
        // assignment/catalog cannot make an old signed package loadable again.
        for release_id in revoked_release_ids {
            if !state.revoked_release_ids.contains(release_id) {
                state.revoked_release_ids.push(release_id.clone());
            }
        }
        if state.revoked_release_ids.len() > 512 {
            return Err(ComponentStoreError::ReleaseVerification(
                "revocation history exceeds the 512-release limit".to_owned(),
            ));
        }
        let revoked = state.revoked_release_ids.clone();
        for component in state.components.values_mut() {
            if component
                .release_id
                .as_ref()
                .is_some_and(|id| revoked.contains(id))
            {
                component.state = if matches!(
                    component.state.as_str(),
                    "active" | "rolled_back" | "revoked_pending_restart"
                ) {
                    "revoked_pending_restart".to_owned()
                } else {
                    "revoked".to_owned()
                };
            }
            if component
                .previous_good
                .as_ref()
                .and_then(|previous| previous.release_id.as_ref())
                .is_some_and(|id| revoked.contains(id))
            {
                component.previous_good = None;
            }
        }
        self.write_state(&state)?;
        self.prune_artifacts(&state)
    }

    fn retained_artifact_bytes(
        &self,
        state: &ComponentStoreState,
    ) -> Result<u64, ComponentStoreError> {
        let mut paths = BTreeMap::<PathBuf, u64>::new();
        for component in state.components.values() {
            self.add_retained_component(component, &mut paths)?;
        }
        Ok(paths.values().copied().sum())
    }

    fn add_retained_component(
        &self,
        component: &StoredComponent,
        paths: &mut BTreeMap<PathBuf, u64>,
    ) -> Result<(), ComponentStoreError> {
        let path = self.artifact_path(component)?;
        let size = fs::metadata(&path)?.len();
        paths.insert(path, size);
        if let Some(previous) = &component.previous_good {
            self.add_retained_component(previous, paths)?;
        }
        Ok(())
    }

    /// Remove orphaned artifact versions and crash-left staging files while
    /// preserving every current and last-known-good artifact in `state`.
    fn prune_artifacts(&self, state: &ComponentStoreState) -> Result<(), ComponentStoreError> {
        let root = self.root.join("artifacts");
        if !root.exists() {
            return Ok(());
        }
        let root_metadata = fs::symlink_metadata(&root)?;
        if root_metadata.file_type().is_symlink() || !root_metadata.is_dir() {
            return Err(ComponentStoreError::ReleaseVerification(
                "artifact root must be a real directory, not a symlink".to_owned(),
            ));
        }
        let mut keep = BTreeMap::<PathBuf, ()>::new();
        for component in state.components.values() {
            self.add_retained_path(component, &mut keep)?;
        }
        prune_artifact_dir(&root, &keep)
    }

    fn add_retained_path(
        &self,
        component: &StoredComponent,
        paths: &mut BTreeMap<PathBuf, ()>,
    ) -> Result<(), ComponentStoreError> {
        paths.insert(self.artifact_path(component)?, ());
        if let Some(previous) = &component.previous_good {
            self.add_retained_path(previous, paths)?;
        }
        Ok(())
    }

    fn write_state(&self, state: &ComponentStoreState) -> Result<(), ComponentStoreError> {
        let bytes = serde_json::to_vec_pretty(state)?;
        let temporary = self
            .root
            .join(format!(".{STATE_FILE}.tmp-{}", std::process::id()));
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(temporary, self.root.join(STATE_FILE))?;
        Ok(())
    }
}

fn valid_component_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn hex_sha256(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        use std::fmt::Write as _;
        let _ = write!(output, "{byte:02x}");
    }
    output
}

fn prune_artifact_dir(
    directory: &Path,
    keep: &BTreeMap<PathBuf, ()>,
) -> Result<(), ComponentStoreError> {
    if !directory.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            prune_artifact_dir(&path, keep)?;
            if fs::read_dir(&path)?.next().is_none() {
                fs::remove_dir(&path)?;
            }
        } else if file_type.is_file() {
            let is_artifact = path.extension().is_some_and(|ext| ext == "ozmc");
            let is_stage_temp = path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with(".stage-"));
            let retained = is_artifact
                && fs::canonicalize(&path)
                    .ok()
                    .is_some_and(|canonical| keep.contains_key(&canonical));
            if is_stage_temp || (is_artifact && !retained) {
                fs::remove_file(path)?;
            }
        } else if file_type.is_symlink() {
            // Never follow symlinks while cleaning the userspace artifact tree.
            fs::remove_file(path)?;
        }
    }
    Ok(())
}
