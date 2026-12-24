// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Playback progress persistence: controller progress API plus a local
//! atomic fallback store keyed by work/edition identity.

use crate::api::{ApiClient, ApiError, ProgressRecord};
use crate::util::{ensure_private_dir, now_unix, random_hex, write_private_file};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgressIdentity {
    pub work_id: String,
    pub edition_id: String,
    pub provider_item_id: Option<String>,
    /// Exact controller origin that owns this progress.
    #[serde(default)]
    pub controller: String,
    /// Authenticated viewer/principal scope reported by the controller.
    #[serde(default)]
    pub principal_scope: String,
}

impl ProgressIdentity {
    pub fn new(
        work_id: impl Into<String>,
        edition_id: impl Into<String>,
        provider_item_id: Option<String>,
    ) -> Self {
        Self::scoped(work_id, edition_id, provider_item_id, "", "")
    }

    /// Scope local fallback storage to one controller origin and one
    /// authenticated viewer principal so progress never crosses viewers or
    /// controllers that share a state directory.
    pub fn scoped(
        work_id: impl Into<String>,
        edition_id: impl Into<String>,
        provider_item_id: Option<String>,
        controller: impl Into<String>,
        principal_scope: impl Into<String>,
    ) -> Self {
        Self {
            work_id: work_id.into(),
            edition_id: edition_id.into(),
            provider_item_id: provider_item_id.filter(|s| !s.trim().is_empty()),
            controller: controller.into(),
            principal_scope: principal_scope.into(),
        }
    }

    pub fn is_scoped(&self) -> bool {
        !self.controller.trim().is_empty() && !self.principal_scope.trim().is_empty()
    }

    fn key(&self) -> String {
        format!(
            "{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}",
            self.controller,
            self.principal_scope,
            self.work_id,
            self.edition_id,
            self.provider_item_id.as_deref().unwrap_or("")
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnedProgressTarget {
    Direct { offer_id: String },
    Hls { session_id: String },
}

impl OwnedProgressTarget {
    pub fn encoder_label(&self) -> &'static str {
        match self {
            OwnedProgressTarget::Direct { .. } => "direct",
            OwnedProgressTarget::Hls { .. } => "hls",
        }
    }

    pub fn offer_id(&self) -> Option<&str> {
        match self {
            OwnedProgressTarget::Direct { offer_id } => Some(offer_id),
            OwnedProgressTarget::Hls { .. } => None,
        }
    }

    pub fn session_id(&self) -> Option<&str> {
        match self {
            OwnedProgressTarget::Direct { .. } => None,
            OwnedProgressTarget::Hls { session_id } => Some(session_id),
        }
    }

    pub fn save(
        &self,
        api: &ApiClient,
        position_ms: u64,
        duration_ms: u64,
    ) -> Result<ProgressRecord, ApiError> {
        match self {
            OwnedProgressTarget::Direct { offer_id } => {
                api.save_progress_direct(offer_id, position_ms, duration_ms)
            }
            OwnedProgressTarget::Hls { session_id } => {
                api.save_progress_hls(session_id, position_ms, duration_ms)
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalProgressEntry {
    pub position_ms: u64,
    pub duration_ms: u64,
    pub updated_at: u64,
}

pub struct LocalProgressStore {
    path: PathBuf,
    entries: Mutex<BTreeMap<String, LocalProgressEntry>>,
}

impl std::fmt::Debug for LocalProgressStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalProgressStore")
            .field("path", &self.path)
            .finish()
    }
}

impl LocalProgressStore {
    pub fn open(state_dir: &Path) -> Result<Self, std::io::Error> {
        ensure_private_dir(state_dir)?;
        let path = state_dir.join("progress.json");
        let entries = if path.exists() {
            match fs::read(&path) {
                Ok(bytes) => serde_json::from_slice::<BTreeMap<String, LocalProgressEntry>>(&bytes)
                    .unwrap_or_default(),
                Err(_) => BTreeMap::new(),
            }
        } else {
            BTreeMap::new()
        };
        Ok(Self {
            path,
            entries: Mutex::new(entries),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn get(&self, identity: &ProgressIdentity) -> Option<LocalProgressEntry> {
        if !identity.is_scoped() {
            return None;
        }
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&identity.key())
            .cloned()
    }

    pub fn put(
        &self,
        identity: &ProgressIdentity,
        position_ms: u64,
        duration_ms: u64,
    ) -> Result<(), std::io::Error> {
        if !identity.is_scoped() {
            // Unscoped identities never touch the shared local fallback file.
            return Ok(());
        }
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.insert(
            identity.key(),
            LocalProgressEntry {
                position_ms,
                duration_ms,
                updated_at: now_unix(),
            },
        );
        let serialized = serde_json::to_vec_pretty(&*entries)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
        write_private_file(&self.path, &serialized)
    }
}

/// Stable owner identifier for this player installation. It is not a secret,
/// but it is stored privately and reused for every lease open.
pub fn stable_owner_id(state_dir: &Path) -> Result<String, std::io::Error> {
    ensure_private_dir(state_dir)?;
    let path = state_dir.join("owner-id");
    if let Ok(existing) = fs::read_to_string(&path) {
        let trimmed = existing.trim();
        if trimmed.len() >= 16
            && trimmed
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Ok(trimmed.to_string());
        }
    }
    let owner = format!("native-{}", random_hex(16));
    write_private_file(&path, owner.as_bytes())?;
    Ok(owner)
}

pub struct ResumeLookup {
    pub position_ms: Option<u64>,
    pub source: &'static str,
    pub warning: Option<String>,
}

/// Fetch persisted progress for an offer identity. The controller's
/// Ozma-owned progress wins; provider progress is used when Ozma progress is
/// absent; the local fallback store is used when the controller has no record
/// or cannot be reached.
pub fn lookup_resume_progress(
    api: &ApiClient,
    store: &LocalProgressStore,
    identity: &ProgressIdentity,
) -> ResumeLookup {
    // Local fallback is legitimate only when the identity is bound to both
    // the exact controller origin and the authenticated viewer scope.
    let local = if identity.is_scoped() && identity.controller == api.origin() {
        store.get(identity)
    } else {
        None
    };
    match api.fetch_progress(
        &identity.work_id,
        &identity.edition_id,
        identity.provider_item_id.as_deref(),
    ) {
        Ok(response) => {
            if let Some(record) = response.progress {
                return finish_lookup(Some(record), "controller", local.as_ref());
            }
            if let Some(record) = response.provider_progress {
                return finish_lookup(Some(record), "provider", local.as_ref());
            }
            if let Some(local) = local {
                return finish_lookup(
                    Some(ProgressRecord {
                        position_ms: local.position_ms,
                        duration_ms: local.duration_ms,
                        watched: None,
                        updated_at: None,
                        source: Some("local".into()),
                        work_id: None,
                        edition_id: None,
                        principal_scope: None,
                    }),
                    "local",
                    None,
                );
            }
            ResumeLookup {
                position_ms: None,
                source: "none",
                warning: None,
            }
        }
        Err(error) => {
            match local {
                Some(local) => {
                    let warning = Some(format!(
                        "controller progress unavailable ({}); using scoped local progress",
                        error
                    ));
                    finish_lookup(
                        Some(ProgressRecord {
                            position_ms: local.position_ms,
                            duration_ms: local.duration_ms,
                            watched: None,
                            updated_at: None,
                            source: Some("local".into()),
                            work_id: None,
                            edition_id: None,
                            principal_scope: None,
                        }),
                        "local",
                        None,
                    )
                    .with_warning(warning)
                }
                None => ResumeLookup {
                    position_ms: None,
                    source: "none",
                    warning: Some(format!(
                        "controller progress unavailable ({}); no scoped local fallback for this viewer/controller",
                        error
                    )),
                },
            }
        }
    }
}

impl ResumeLookup {
    fn with_warning(mut self, warning: Option<String>) -> Self {
        self.warning = warning;
        self
    }
}

fn finish_lookup(
    record: Option<ProgressRecord>,
    source: &'static str,
    local: Option<&LocalProgressEntry>,
) -> ResumeLookup {
    let Some(record) = record else {
        return ResumeLookup {
            position_ms: None,
            source,
            warning: None,
        };
    };
    let mut position = record.position_ms;
    let duration = record.duration_ms;
    let watched = record.watched.unwrap_or(false);
    if duration > 0 && position >= duration {
        position = 0;
    }
    if watched && local.map(|l| l.position_ms).unwrap_or(0) < position {
        // Completed items resume from the beginning rather than at the end.
        if duration > 0 && position + 500 >= duration {
            position = 0;
        }
    }
    ResumeLookup {
        position_ms: if position > 0 { Some(position) } else { None },
        source,
        warning: None,
    }
}

/// Persist progress remotely (best effort) and always in the local fallback
/// store. Positions are clamped to a known non-zero duration.
pub fn persist_progress(
    api: &ApiClient,
    store: &LocalProgressStore,
    identity: &ProgressIdentity,
    target: &OwnedProgressTarget,
    position_ms: u64,
    duration_ms: u64,
) -> Result<ProgressRecord, ApiError> {
    let clamped_position = if duration_ms > 0 {
        position_ms.min(duration_ms)
    } else {
        position_ms
    };
    let result = target.save(api, clamped_position, duration_ms);
    match &result {
        Ok(record) => {
            let _ = store.put(identity, record.position_ms, record.duration_ms);
        }
        Err(_) => {
            let _ = store.put(identity, clamped_position, duration_ms);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_store_round_trips_privately() {
        let dir = std::env::temp_dir().join(format!("ozma-media-progress-test-{}", random_hex(6)));
        let store = LocalProgressStore::open(&dir).unwrap();
        let identity = ProgressIdentity::scoped(
            "movie:tmdb:1", "ozma-local:item", Some("item".into()),
            "https://controller-a.example", "viewer:alice",
        );
        assert!(store.get(&identity).is_none());
        store.put(&identity, 1500, 6000).unwrap();
        let reopened = LocalProgressStore::open(&dir).unwrap();
        let entry = reopened.get(&identity).unwrap();
        assert_eq!(entry.position_ms, 1500);
        assert_eq!(entry.duration_ms, 6000);
        let owner_a = stable_owner_id(&dir).unwrap();
        let owner_b = stable_owner_id(&dir).unwrap();
        assert_eq!(owner_a, owner_b);
        assert!(owner_a.starts_with("native-"));
        let content = fs::read_to_string(store.path()).unwrap();
        assert!(content.contains("1500"));
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(store.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_fallback_is_scoped_by_controller_and_viewer() {
        let dir = std::env::temp_dir().join(format!("ozma-media-progress-scope-{}", random_hex(6)));
        let store = LocalProgressStore::open(&dir).unwrap();
        let alice_a = ProgressIdentity::scoped(
            "movie:1", "edition:1", Some("item".into()),
            "https://controller-a.example", "viewer:alice",
        );
        let bob_a = ProgressIdentity::scoped(
            "movie:1", "edition:1", Some("item".into()),
            "https://controller-a.example", "viewer:bob",
        );
        let alice_b = ProgressIdentity::scoped(
            "movie:1", "edition:1", Some("item".into()),
            "https://controller-b.example", "viewer:alice",
        );
        let unscoped = ProgressIdentity::new("movie:1", "edition:1", Some("item".into()));
        store.put(&alice_a, 2500, 9000).unwrap();
        assert_eq!(store.get(&alice_a).unwrap().position_ms, 2500);
        assert!(store.get(&bob_a).is_none());
        assert!(store.get(&alice_b).is_none());
        // Unscoped identities neither read nor write the shared fallback.
        store.put(&unscoped, 100, 9000).unwrap();
        assert!(store.get(&unscoped).is_none());
        assert!(store.get(&alice_a).is_some());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn finished_position_resumes_from_start() {
        let lookup = finish_lookup(
            Some(ProgressRecord {
                position_ms: 6000,
                duration_ms: 6000,
                watched: Some(true),
                updated_at: None,
                source: None,
                work_id: None,
                edition_id: None,
                principal_scope: None,
            }),
            "controller",
            None,
        );
        assert_eq!(lookup.position_ms, None);
        assert_eq!(lookup.source, "controller");
    }
}
