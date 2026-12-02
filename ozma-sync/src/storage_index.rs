//! Self-maintained storage index, system-index probing, and WizTree-style
//! disk space analyzer for `ozma-sync`.
//!
//! Provides:
//! - [`detect_system_indexes`]: Pure `PATH`/binary probe for native and OS-level
//!   file indexes (`OzmaNative`, `Plocate`, `Mlocate`, `Baloo`, `LocalSearch`,
//!   `Spotlight`, `EverythingNtfs`, `WindowsSearch`) without spawning a shell.
//! - [`normalize_system_hit`]: Cross-platform hit normalizer mapping Linux,
//!   macOS, and Windows index results into [`UnifiedIndexHit`].
//! - [`StorageIndex`]: Self-maintained directory index tracking both
//!   `logical_bytes` and physical `allocated_bytes` (with `0` allocated bytes
//!   for non-materialized virtual entries), supporting:
//!   - WizTree-style recursive [`StorageIndex::treemap`],
//!   - [`StorageIndex::top_largest_files`],
//!   - [`StorageIndex::extension_breakdown`],
//!   - [`StorageIndex::duplicate_groups`],
//!   - [`StorageIndex::search`] (case-insensitive substring and glob matching), and
//!   - [`StorageIndex::build_storage_display_ir`] (platform-neutral Display IR).

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::engine::FileEntry;
use crate::SyncError;

/// Selectable visualization style for WizTree-style storage analysis Display IR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum StorageVisualizationKind {
    #[default]
    Treemap,
    RadialTreemap,
    Sunburst,
    Icicle,
    Sankey,
    Flamegraph,
    BarBreakdown,
}

impl StorageVisualizationKind {
    /// Canonical widget role string used in Ozma Display IR.
    #[must_use]
    pub const fn widget_role(self) -> &'static str {
        match self {
            Self::Treemap => "treemap",
            Self::RadialTreemap => "radial_treemap",
            Self::Sunburst => "sunburst",
            Self::Icicle => "icicle",
            Self::Sankey => "sankey",
            Self::Flamegraph => "flamegraph",
            Self::BarBreakdown => "bar",
        }
    }
}

/// Kind of file/storage index available on the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SystemIndexKind {
    /// Ozma's built-in self-maintained storage index (always available).
    OzmaNative,
    /// Linux `plocate` fast filesystem index.
    Plocate,
    /// Linux/Unix `mlocate` (`locate`) filesystem index.
    Mlocate,
    /// Linux KDE Baloo file search (`baloosearch`).
    Baloo,
    /// Linux GNOME LocalSearch / Tracker3 (`localsearch` / `tracker3`).
    LocalSearch,
    /// macOS Spotlight (`mdfind`) metadata index.
    Spotlight,
    /// Windows Voidtools Everything NTFS USN-journal index (`es.exe` / `Everything.exe`).
    EverythingNtfs,
    /// Windows Search (`SearchIndexer.exe`).
    WindowsSearch,
}

impl SystemIndexKind {
    /// Canonical target platform identifier (`"all"`, `"linux"`, `"macos"`, or `"windows"`).
    pub const fn platform(self) -> &'static str {
        match self {
            Self::OzmaNative => "all",
            Self::Plocate | Self::Mlocate | Self::Baloo | Self::LocalSearch => "linux",
            Self::Spotlight => "macos",
            Self::EverythingNtfs | Self::WindowsSearch => "windows",
        }
    }

    /// Canonical lowercase identifier for Display IR badges and diagnostics.
    pub const fn label(self) -> &'static str {
        match self {
            Self::OzmaNative => "ozma_native",
            Self::Plocate => "plocate",
            Self::Mlocate => "mlocate",
            Self::Baloo => "baloo",
            Self::LocalSearch => "localsearch",
            Self::Spotlight => "spotlight",
            Self::EverythingNtfs => "everything_ntfs",
            Self::WindowsSearch => "windows_search",
        }
    }
}

/// Availability and discovered binary path for a [`SystemIndexKind`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemIndexInfo {
    /// Index backend kind.
    pub kind: SystemIndexKind,
    /// Target platform (`"linux"`, `"windows"`, `"macos"`, or `"all"`).
    pub platform: String,
    /// Whether this index backend is available on the current host.
    pub available: bool,
    /// Path to the discovered CLI/service binary, if applicable.
    pub binary_path: Option<PathBuf>,
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn find_binary_in_path(candidates: &[&str], fallback_paths: &[&str]) -> Option<PathBuf> {
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for name in candidates {
                let candidate = dir.join(name);
                if is_executable_file(&candidate) {
                    return Some(candidate);
                }
            }
        }
    }

    for fallback in fallback_paths {
        let candidate = Path::new(fallback);
        if is_executable_file(candidate) {
            return Some(candidate.to_path_buf());
        }
    }

    None
}

fn probe_platform_binary(
    target_os_match: bool,
    candidates: &[&str],
    fallback_paths: &[&str],
) -> Option<PathBuf> {
    if !target_os_match {
        return None;
    }
    find_binary_in_path(candidates, fallback_paths)
}

/// Probes `PATH` and standard OS binary locations (without spawning any shell)
/// to detect available local storage/search indexes for the current platform.
pub fn detect_system_indexes() -> Vec<SystemIndexInfo> {
    let is_linux = cfg!(target_os = "linux");
    let is_macos = cfg!(target_os = "macos");
    let is_windows = cfg!(target_os = "windows");

    let plocate_path = probe_platform_binary(
        is_linux,
        &["plocate"],
        &["/usr/bin/plocate", "/bin/plocate"],
    );
    let mlocate_path = probe_platform_binary(
        is_linux,
        &["mlocate", "locate"],
        &["/usr/bin/mlocate", "/usr/bin/locate"],
    );
    let baloo_path = probe_platform_binary(
        is_linux,
        &["baloosearch", "baloosearch6"],
        &["/usr/bin/baloosearch", "/usr/bin/baloosearch6"],
    );
    let localsearch_path = probe_platform_binary(
        is_linux,
        &["localsearch", "tracker3"],
        &["/usr/bin/localsearch", "/usr/bin/tracker3"],
    );
    let spotlight_path = probe_platform_binary(is_macos, &["mdfind"], &["/usr/bin/mdfind"]);
    let everything_path = probe_platform_binary(
        is_windows,
        &["es.exe", "Everything.exe", "es"],
        &[r"C:\Program Files\Everything\Everything.exe"],
    );
    let windows_search_path = probe_platform_binary(
        is_windows,
        &["SearchIndexer.exe"],
        &[r"C:\Windows\System32\SearchIndexer.exe"],
    );

    let entries = [
        (SystemIndexKind::OzmaNative, true, None),
        (
            SystemIndexKind::Plocate,
            plocate_path.is_some(),
            plocate_path,
        ),
        (
            SystemIndexKind::Mlocate,
            mlocate_path.is_some(),
            mlocate_path,
        ),
        (SystemIndexKind::Baloo, baloo_path.is_some(), baloo_path),
        (
            SystemIndexKind::LocalSearch,
            localsearch_path.is_some(),
            localsearch_path,
        ),
        (
            SystemIndexKind::Spotlight,
            spotlight_path.is_some(),
            spotlight_path,
        ),
        (
            SystemIndexKind::EverythingNtfs,
            everything_path.is_some(),
            everything_path,
        ),
        (
            SystemIndexKind::WindowsSearch,
            windows_search_path.is_some(),
            windows_search_path,
        ),
    ];

    entries
        .into_iter()
        .map(|(kind, available, binary_path)| SystemIndexInfo {
            kind,
            platform: kind.platform().to_string(),
            available,
            binary_path,
        })
        .collect()
}

/// Indexed file or directory node tracked by [`StorageIndex`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageNodeEntry {
    /// Relative POSIX path from the indexed root.
    pub rel_path: String,
    /// `true` for directories, `false` for files.
    pub is_dir: bool,
    /// Logical size in bytes (for directories, recursive sum of descendant files).
    pub logical_bytes: u64,
    /// Physical allocated bytes on disk (`0` for non-materialized virtual entries).
    pub allocated_bytes: u64,
    /// Lowercase file extension without leading dot (`""` for directories or extensionless files).
    pub extension: String,
    /// Number of files (`1` for a file, recursive file count for a directory).
    pub file_count: u64,
    /// Number of subdirectories (`0` for a file, recursive subdirectory count for a directory).
    pub dir_count: u64,
    /// Modification timestamp in nanoseconds since Unix epoch.
    pub mtime_ns: u128,
    /// BLAKE3 hex digest for files, if available.
    pub blake3: Option<String>,
    /// Whether the file payload is materialized on local disk.
    pub materialized: bool,
}

/// Recursive WizTree-style treemap node sorted descending by `total_logical_bytes`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TreemapNode {
    /// Relative POSIX path from the indexed root.
    pub rel_path: String,
    /// Basename of this file or directory.
    pub name: String,
    /// `true` for directories, `false` for files.
    pub is_dir: bool,
    /// Total logical bytes in this subtree.
    pub total_logical_bytes: u64,
    /// Total physical allocated bytes in this subtree.
    pub total_allocated_bytes: u64,
    /// Total number of files in this subtree.
    pub file_count: u64,
    /// Total number of subdirectories in this subtree.
    pub dir_count: u64,
    /// Percentage of the root directory's `total_logical_bytes` (`0.0..=100.0`).
    pub percent_of_root: f64,
    /// Whether this node (or at least one descendant for directories) is materialized.
    pub materialized: bool,
    /// Child nodes sorted descending by `total_logical_bytes`.
    pub children: Vec<TreemapNode>,
}

/// Aggregated file-type/extension statistics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtensionStat {
    /// Lowercase extension without leading dot (`""` for extensionless files).
    pub extension: String,
    /// Number of files with this extension.
    pub file_count: u64,
    /// Sum of logical bytes for this extension.
    pub logical_bytes: u64,
    /// Sum of physical allocated bytes for this extension.
    pub allocated_bytes: u64,
    /// Percentage of total indexed logical bytes (`0.0..=100.0`).
    pub percent: f64,
}

/// Group of duplicate files sharing identical `(logical_bytes, blake3)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DuplicateGroup {
    /// Logical byte size of each file in the group.
    pub logical_bytes: u64,
    /// Shared BLAKE3 hex digest.
    pub blake3: String,
    /// Number of duplicate copies (`>= 2`).
    pub count: usize,
    /// Bytes reclaimable by deduplicating (`(count - 1) * logical_bytes`).
    pub reclaimable_bytes: u64,
    /// Sorted relative POSIX paths of all copies.
    pub paths: Vec<String>,
}

/// Canonical cross-platform search hit normalized from any OS or Ozma index backend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnifiedIndexHit {
    /// Originating index backend.
    pub source: SystemIndexKind,
    /// Platform identifier (`"linux"`, `"windows"`, `"macos"`, or `"all"`).
    pub platform: String,
    /// Normalized path with forward slashes.
    pub path: String,
    /// Basename of the file or directory.
    pub name: String,
    /// Lowercase file extension without leading dot (`""` for directories or extensionless files).
    pub extension: String,
    /// Logical byte size (`0` when not provided by the backend).
    pub logical_bytes: u64,
    /// Physical allocated bytes on disk (`0` for non-materialized placeholders).
    pub allocated_bytes: u64,
    /// `true` for directories, `false` for files.
    pub is_dir: bool,
    /// Whether the file payload is materialized on local disk.
    pub materialized: bool,
}

/// Normalizes a raw line from a system index (`plocate`, `mlocate`, `baloosearch`,
/// `localsearch`/`tracker3`, `mdfind`, `es`, `windows_search`, or `ozma_native`)
/// into a canonical [`UnifiedIndexHit`].
///
/// Supported raw line shapes:
/// - Plain path: `/home/matt/clip.mp4`, `C:\Users\matt\clip.mp4`, `file:///home/matt/clip.mp4`
/// - Quoted CSV (`es.exe`): `"C:\Users\matt\clip.mp4",12000`
/// - Tab-delimited: `path\tlogical_bytes[\tallocated_bytes[\tkind_or_flag[\tmaterialized]]]`
pub fn normalize_system_hit(
    kind: SystemIndexKind,
    platform: &str,
    raw_line: &str,
) -> Option<UnifiedIndexHit> {
    let trimmed = raw_line.trim_matches(|c| c == '\r' || c == '\n' || c == ' ');
    if trimmed.is_empty() {
        return None;
    }

    let mut parsed_logical: Option<u64> = None;
    let mut parsed_allocated: Option<u64> = None;
    let mut explicit_is_dir: Option<bool> = None;
    let mut explicit_materialized: Option<bool> = None;

    let raw_path = if trimmed.contains('\t') {
        let cols: Vec<&str> = trimmed.split('\t').collect();
        if let Some(val) = cols.get(1).and_then(|s| s.trim().parse::<u64>().ok()) {
            parsed_logical = Some(val);
        }
        if let Some(val) = cols.get(2).and_then(|s| s.trim().parse::<u64>().ok()) {
            parsed_allocated = Some(val);
        }
        if let Some(flag) = cols.get(3).map(|s| s.trim().to_ascii_lowercase()) {
            match flag.as_str() {
                "dir" | "directory" | "folder" => explicit_is_dir = Some(true),
                "file" => explicit_is_dir = Some(false),
                "offline" | "cloud" | "placeholder" => explicit_materialized = Some(false),
                _ => {}
            }
        }
        if let Some(mat) = cols.get(4).map(|s| s.trim().to_ascii_lowercase()) {
            match mat.as_str() {
                "true" | "1" | "yes" | "materialized" => explicit_materialized = Some(true),
                "false" | "0" | "no" | "offline" | "cloud" | "placeholder" => {
                    explicit_materialized = Some(false)
                }
                _ => {}
            }
        }
        cols[0].trim()
    } else if let Some(rest) = trimmed.strip_prefix('"') {
        if let Some((quoted_path, size_part)) = rest.rsplit_once("\",") {
            if let Ok(val) = size_part.trim().parse::<u64>() {
                parsed_logical = Some(val);
            }
            quoted_path.trim()
        } else {
            trimmed.trim_matches('"')
        }
    } else {
        trimmed
    };

    let unescaped_uri = strip_file_uri_prefix(raw_path);
    if unescaped_uri.is_empty() {
        return None;
    }

    let is_windows_drive_root = unescaped_uri.len() == 3
        && unescaped_uri.as_bytes()[0].is_ascii_alphabetic()
        && unescaped_uri.as_bytes()[1] == b':'
        && (unescaped_uri.as_bytes()[2] == b'\\' || unescaped_uri.as_bytes()[2] == b'/');

    let has_trailing_sep = (unescaped_uri.ends_with('/') || unescaped_uri.ends_with('\\'))
        && unescaped_uri != "/"
        && !is_windows_drive_root;

    let mut path = unescaped_uri.replace('\\', "/");
    if has_trailing_sep {
        path = path.trim_end_matches('/').to_string();
    }

    let is_dir = explicit_is_dir.unwrap_or(has_trailing_sep);
    let name = if path == "/" {
        "/".to_string()
    } else {
        path.rsplit_once('/')
            .map(|(_, n)| if n.is_empty() { path.as_str() } else { n })
            .unwrap_or(path.as_str())
            .to_string()
    };

    let extension = if is_dir {
        String::new()
    } else {
        extract_extension(&name)
    };

    let logical_bytes = parsed_logical.unwrap_or(0);
    let materialized =
        explicit_materialized.unwrap_or(!matches!(parsed_allocated, Some(0) if logical_bytes > 0));
    let allocated_bytes = if !materialized {
        0
    } else {
        parsed_allocated.unwrap_or(logical_bytes)
    };

    let normalized_platform = platform.trim().to_ascii_lowercase();
    let final_platform = if normalized_platform.is_empty() {
        kind.platform().to_string()
    } else {
        normalized_platform
    };

    let _ = kind;

    Some(UnifiedIndexHit {
        source: kind,
        platform: final_platform,
        path,
        name,
        extension,
        logical_bytes,
        allocated_bytes,
        is_dir,
        materialized,
    })
}

fn strip_file_uri_prefix(raw: &str) -> &str {
    if let Some(rest) = raw.strip_prefix("file:///") {
        // Windows URI: `file:///C:/Users/...` -> `C:/Users/...`
        let bytes = rest.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return rest;
        }
        // Unix URI: `file:///home/...` -> `/home/...`
        return &raw["file://".len()..];
    }
    if let Some(rest) = raw.strip_prefix("file://") {
        return rest;
    }
    if let Some(rest) = raw.strip_prefix("file:") {
        let bytes = rest.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return rest;
        }
    }
    raw
}

/// Self-maintained storage index and WizTree-style disk analyzer.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StorageIndex {
    entries: BTreeMap<String, StorageNodeEntry>,
    total_logical_bytes: u64,
    total_allocated_bytes: u64,
    total_file_count: u64,
    total_dir_count: u64,
}

impl StorageIndex {
    /// Creates an empty [`StorageIndex`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Scans `root` on disk and overlays `virtual_entries` (e.g. non-materialized
    /// files from [`crate::SyncEngine`]), updating Ozma's maintained storage index.
    ///
    /// Physical `allocated_bytes` are measured via `MetadataExt::blocks() * 512` on
    /// Unix (falling back to `logical_bytes` on non-Unix platforms), while
    /// non-materialized `virtual_entries` always record `allocated_bytes == 0`.
    pub fn scan_dir(
        &mut self,
        root: &Path,
        virtual_entries: &[FileEntry],
    ) -> Result<(), SyncError> {
        let prev_entries = std::mem::take(&mut self.entries);
        let mut files: BTreeMap<String, StorageNodeEntry> = BTreeMap::new();
        let mut dir_mtimes: BTreeMap<String, u128> = BTreeMap::new();

        if root.exists() {
            self.walk_disk(root, "", &prev_entries, &mut files, &mut dir_mtimes)?;
        }

        for v in virtual_entries {
            if v.deleted {
                continue;
            }
            let rel_path = normalize_rel_path(&v.path);
            if rel_path.is_empty() {
                continue;
            }
            if !v.materialized {
                let mtime_ns = v.stat.map(|s| s.mtime_ns).unwrap_or(0);
                let blake3 = if v.blake3.is_empty() {
                    None
                } else {
                    Some(v.blake3.clone())
                };
                files.insert(
                    rel_path.clone(),
                    StorageNodeEntry {
                        rel_path: rel_path.clone(),
                        is_dir: false,
                        logical_bytes: v.size,
                        allocated_bytes: 0,
                        extension: extract_extension(&rel_path),
                        file_count: 1,
                        dir_count: 0,
                        mtime_ns,
                        blake3,
                        materialized: false,
                    },
                );
            } else if !files.contains_key(&rel_path) {
                let mtime_ns = v.stat.map(|s| s.mtime_ns).unwrap_or(0);
                let blake3 = if v.blake3.is_empty() {
                    None
                } else {
                    Some(v.blake3.clone())
                };
                files.insert(
                    rel_path.clone(),
                    StorageNodeEntry {
                        rel_path: rel_path.clone(),
                        is_dir: false,
                        logical_bytes: v.size,
                        allocated_bytes: 0,
                        extension: extract_extension(&rel_path),
                        file_count: 1,
                        dir_count: 0,
                        mtime_ns,
                        blake3,
                        materialized: true,
                    },
                );
            }
        }

        // Ensure every ancestor directory of every file exists in `dir_mtimes`.
        for rel_path in files.keys() {
            let mut cur = rel_path.as_str();
            while let Some((parent, _)) = cur.rsplit_once('/') {
                if !parent.is_empty() {
                    dir_mtimes.entry(parent.to_string()).or_insert(0);
                }
                cur = parent;
            }
        }

        // Build aggregated directory entries bottom-up / via parent walk.
        let mut dirs: BTreeMap<String, StorageNodeEntry> = dir_mtimes
            .into_iter()
            .map(|(dir_path, mtime_ns)| {
                (
                    dir_path.clone(),
                    StorageNodeEntry {
                        rel_path: dir_path,
                        is_dir: true,
                        logical_bytes: 0,
                        allocated_bytes: 0,
                        extension: String::new(),
                        file_count: 0,
                        dir_count: 0,
                        mtime_ns,
                        blake3: None,
                        materialized: false,
                    },
                )
            })
            .collect();

        // Count subdirectories in each ancestor directory.
        let dir_paths: Vec<String> = dirs.keys().cloned().collect();
        for dp in &dir_paths {
            let mut cur = dp.as_str();
            while let Some((parent, _)) = cur.rsplit_once('/') {
                if let Some(parent_entry) = dirs.get_mut(parent) {
                    parent_entry.dir_count += 1;
                }
                cur = parent;
            }
        }

        // Aggregate file totals into ancestor directories and root totals.
        let mut total_logical = 0u64;
        let mut total_allocated = 0u64;
        let mut total_files = 0u64;

        for (rel_path, file_entry) in &files {
            total_logical = total_logical.saturating_add(file_entry.logical_bytes);
            total_allocated = total_allocated.saturating_add(file_entry.allocated_bytes);
            total_files += 1;

            let mut cur = rel_path.as_str();
            while let Some((parent, _)) = cur.rsplit_once('/') {
                if let Some(dir_entry) = dirs.get_mut(parent) {
                    dir_entry.logical_bytes = dir_entry
                        .logical_bytes
                        .saturating_add(file_entry.logical_bytes);
                    dir_entry.allocated_bytes = dir_entry
                        .allocated_bytes
                        .saturating_add(file_entry.allocated_bytes);
                    dir_entry.file_count += 1;
                    if file_entry.materialized {
                        dir_entry.materialized = true;
                    }
                }
                cur = parent;
            }
        }

        self.total_logical_bytes = total_logical;
        self.total_allocated_bytes = total_allocated;
        self.total_file_count = total_files;
        self.total_dir_count = dirs.len() as u64;

        self.entries.extend(dirs);
        self.entries.extend(files);

        Ok(())
    }

    fn walk_disk(
        &self,
        dir: &Path,
        prefix: &str,
        prev_entries: &BTreeMap<String, StorageNodeEntry>,
        files: &mut BTreeMap<String, StorageNodeEntry>,
        dir_mtimes: &mut BTreeMap<String, u128>,
    ) -> Result<(), SyncError> {
        let read_dir = fs::read_dir(dir)?;
        for entry_res in read_dir {
            let entry = entry_res?;
            let file_type = entry.file_type()?;
            if file_type.is_symlink() {
                continue;
            }

            let name = entry.file_name().to_string_lossy().into_owned();
            let rel_path = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };

            let meta = fs::symlink_metadata(entry.path())?;
            let mtime_ns = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);

            if file_type.is_dir() {
                dir_mtimes.insert(rel_path.clone(), mtime_ns);
                self.walk_disk(&entry.path(), &rel_path, prev_entries, files, dir_mtimes)?;
            } else if file_type.is_file() {
                let logical_bytes = meta.len();
                let allocated_bytes = physical_allocated_bytes(&meta, logical_bytes);
                let blake3 = match prev_entries.get(&rel_path) {
                    Some(prev)
                        if !prev.is_dir
                            && prev.materialized
                            && prev.mtime_ns == mtime_ns
                            && prev.logical_bytes == logical_bytes =>
                    {
                        prev.blake3.clone()
                    }
                    _ => Some(hash_file_blake3(&entry.path())?),
                };

                files.insert(
                    rel_path.clone(),
                    StorageNodeEntry {
                        rel_path: rel_path.clone(),
                        is_dir: false,
                        logical_bytes,
                        allocated_bytes,
                        extension: extract_extension(&rel_path),
                        file_count: 1,
                        dir_count: 0,
                        mtime_ns,
                        blake3,
                        materialized: true,
                    },
                );
            }
        }
        Ok(())
    }

    /// Returns all maintained entries keyed by relative POSIX path.
    pub fn entries(&self) -> &BTreeMap<String, StorageNodeEntry> {
        &self.entries
    }

    /// Looks up a single entry by relative POSIX path.
    pub fn get(&self, rel_path: &str) -> Option<&StorageNodeEntry> {
        self.entries.get(&normalize_rel_path(rel_path))
    }

    /// Total logical bytes across all indexed files.
    pub fn total_logical_bytes(&self) -> u64 {
        self.total_logical_bytes
    }

    /// Total physical allocated bytes across all indexed files.
    pub fn total_allocated_bytes(&self) -> u64 {
        self.total_allocated_bytes
    }

    /// Total number of indexed files.
    pub fn file_count(&self) -> u64 {
        self.total_file_count
    }

    /// Total number of indexed directories.
    pub fn dir_count(&self) -> u64 {
        self.total_dir_count
    }

    /// Builds a WizTree-style recursive directory tree sorted descending by
    /// `total_logical_bytes`, up to `max_depth` levels below root.
    pub fn treemap(&self, max_depth: usize) -> Vec<TreemapNode> {
        let mut children_by_parent: HashMap<&str, Vec<&StorageNodeEntry>> = HashMap::new();
        for entry in self.entries.values() {
            let parent = parent_path(&entry.rel_path);
            children_by_parent.entry(parent).or_default().push(entry);
        }

        let root_logical = self.total_logical_bytes;
        build_treemap_level("", 1, max_depth, root_logical, &children_by_parent)
    }

    /// Returns the top `limit` largest files sorted descending by `logical_bytes`.
    pub fn top_largest_files(&self, limit: usize) -> Vec<StorageNodeEntry> {
        if limit == 0 {
            return Vec::new();
        }
        let mut files: Vec<StorageNodeEntry> = self
            .entries
            .values()
            .filter(|e| !e.is_dir)
            .cloned()
            .collect();
        files.sort_by(|a, b| {
            b.logical_bytes
                .cmp(&a.logical_bytes)
                .then_with(|| a.rel_path.cmp(&b.rel_path))
        });
        files.truncate(limit);
        files
    }

    /// Returns a WizTree-style file-type/extension summary sorted descending by
    /// `logical_bytes`.
    pub fn extension_breakdown(&self) -> Vec<ExtensionStat> {
        let mut by_ext: HashMap<String, (u64, u64, u64)> = HashMap::new();
        for entry in self.entries.values() {
            if entry.is_dir {
                continue;
            }
            let slot = by_ext.entry(entry.extension.clone()).or_insert((0, 0, 0));
            slot.0 += 1;
            slot.1 = slot.1.saturating_add(entry.logical_bytes);
            slot.2 = slot.2.saturating_add(entry.allocated_bytes);
        }

        let total_logical = self.total_logical_bytes;
        let mut out: Vec<ExtensionStat> = by_ext
            .into_iter()
            .map(
                |(extension, (file_count, logical_bytes, allocated_bytes))| {
                    let percent = if total_logical == 0 {
                        0.0
                    } else {
                        (logical_bytes as f64 / total_logical as f64) * 100.0
                    };
                    ExtensionStat {
                        extension,
                        file_count,
                        logical_bytes,
                        allocated_bytes,
                        percent,
                    }
                },
            )
            .collect();

        out.sort_by(|a, b| {
            b.logical_bytes
                .cmp(&a.logical_bytes)
                .then_with(|| a.extension.cmp(&b.extension))
        });
        out
    }

    /// Groups files with identical `(logical_bytes, blake3)` (`count >= 2`) and
    /// computes `reclaimable_bytes`, sorted descending by `reclaimable_bytes`.
    pub fn duplicate_groups(&self) -> Vec<DuplicateGroup> {
        let mut groups: HashMap<(u64, String), Vec<String>> = HashMap::new();
        for entry in self.entries.values() {
            if entry.is_dir || entry.logical_bytes == 0 {
                continue;
            }
            if let Some(hash) = &entry.blake3 {
                if !hash.is_empty() {
                    groups
                        .entry((entry.logical_bytes, hash.clone()))
                        .or_default()
                        .push(entry.rel_path.clone());
                }
            }
        }

        let mut out: Vec<DuplicateGroup> = groups
            .into_iter()
            .filter_map(|((logical_bytes, blake3), mut paths)| {
                if paths.len() < 2 {
                    return None;
                }
                paths.sort();
                let count = paths.len();
                let reclaimable_bytes = (count as u64 - 1).saturating_mul(logical_bytes);
                Some(DuplicateGroup {
                    logical_bytes,
                    blake3,
                    count,
                    reclaimable_bytes,
                    paths,
                })
            })
            .collect();

        out.sort_by(|a, b| {
            b.reclaimable_bytes
                .cmp(&a.reclaimable_bytes)
                .then_with(|| a.blake3.cmp(&b.blake3))
        });
        out
    }

    /// Performs a fast case-insensitive substring or glob (`*`, `?`) search
    /// over the maintained index, sorted descending by `logical_bytes`.
    pub fn search(&self, query: &str, limit: usize) -> Vec<StorageNodeEntry> {
        if limit == 0 {
            return Vec::new();
        }
        let q = query.trim().to_ascii_lowercase();
        let is_glob = q.contains('*') || q.contains('?');

        let mut matches: Vec<StorageNodeEntry> = self
            .entries
            .values()
            .filter(|entry| {
                if q.is_empty() {
                    return true;
                }
                let path_lower = entry.rel_path.to_ascii_lowercase();
                if is_glob {
                    glob_match(&q, &path_lower)
                } else {
                    path_lower.contains(&q)
                }
            })
            .cloned()
            .collect();

        matches.sort_by(|a, b| {
            b.logical_bytes
                .cmp(&a.logical_bytes)
                .then_with(|| a.rel_path.cmp(&b.rel_path))
        });
        matches.truncate(limit);
        matches
    }

    /// Emits a platform-neutral Ozma Display IR scene (`viewport: 1080x1920`)
    /// containing the `storage-wiztree-card` widget, active index badge,
    /// logical vs allocated savings metric, treemap top directories, top
    /// largest files, extension summary, duplicate reclaimable bytes, and
    /// `storage-scan` / `storage-dedupe` / `storage-dehydrate-cold` action buttons.
    /// Build a platform-neutral Display IR document with a selectable visualization.
    pub fn build_storage_display_ir(
        &self,
        root_label: &str,
        active_index: SystemIndexKind,
    ) -> Value {
        self.build_storage_display_ir_with_viz(
            root_label,
            active_index,
            StorageVisualizationKind::Treemap,
        )
    }

    /// Build a platform-neutral Display IR document using the selected [`StorageVisualizationKind`].
    pub fn build_storage_display_ir_with_viz(
        &self,
        root_label: &str,
        active_index: SystemIndexKind,
        viz: StorageVisualizationKind,
    ) -> Value {
        let logical = self.total_logical_bytes;
        let allocated = self.total_allocated_bytes;
        let saved = logical.saturating_sub(allocated);

        let top_dirs: Vec<Value> = self
            .treemap(1)
            .into_iter()
            .filter(|node| node.is_dir)
            .take(5)
            .enumerate()
            .map(|(i, node)| {
                ir_node(
                    &format!("storage-treemap-dir-{i}"),
                    "row",
                    &node.name,
                    Some(format!(
                        "{}B ({:.1}%)",
                        node.total_logical_bytes, node.percent_of_root
                    )),
                    false,
                    rect(48, 260 + (i as i32) * 44, 984, 40),
                    2,
                    Vec::new(),
                )
            })
            .collect();

        let largest_files: Vec<Value> = self
            .top_largest_files(5)
            .into_iter()
            .enumerate()
            .map(|(i, entry)| {
                let name = entry
                    .rel_path
                    .rsplit_once('/')
                    .map(|(_, n)| n)
                    .unwrap_or(&entry.rel_path);
                ir_node(
                    &format!("storage-largest-file-{i}"),
                    "row",
                    name,
                    Some(format!(
                        "{}B (alloc {}B)",
                        entry.logical_bytes, entry.allocated_bytes
                    )),
                    false,
                    rect(48, 560 + (i as i32) * 44, 984, 40),
                    2,
                    Vec::new(),
                )
            })
            .collect();

        let ext_summary: Vec<Value> = self
            .extension_breakdown()
            .into_iter()
            .take(5)
            .enumerate()
            .map(|(i, ext)| {
                let ext_label = if ext.extension.is_empty() {
                    "(none)"
                } else {
                    ext.extension.as_str()
                };
                ir_node(
                    &format!("storage-ext-{i}"),
                    "row",
                    ext_label,
                    Some(format!(
                        "{} files, {}B ({:.1}%)",
                        ext.file_count, ext.logical_bytes, ext.percent
                    )),
                    false,
                    rect(48, 860 + (i as i32) * 44, 984, 40),
                    2,
                    Vec::new(),
                )
            })
            .collect();

        let dup_groups = self.duplicate_groups();
        let total_reclaimable: u64 = dup_groups.iter().map(|g| g.reclaimable_bytes).sum();

        let card_children = vec![
            ir_node(
                "storage-active-index-badge",
                "text",
                "Active Index",
                Some(active_index.label().to_string()),
                false,
                rect(48, 96, 984, 44),
                1,
                Vec::new(),
            ),
            ir_node(
                "storage-savings-metric",
                "row",
                "Logical vs Allocated",
                Some(format!(
                    "logical={logical}B allocated={allocated}B saved={saved}B"
                )),
                false,
                rect(48, 152, 984, 56),
                1,
                Vec::new(),
            ),
            ir_node(
                "storage-primary-viz",
                viz.widget_role(),
                "Storage Visualization",
                Some(viz.widget_role().to_string()),
                true,
                rect(48, 220, 984, 260),
                1,
                top_dirs.clone(),
            ),
            ir_node(
                "storage-treemap-dirs",
                "table",
                "Top Directories",
                None,
                false,
                rect(48, 220, 984, 260),
                1,
                top_dirs,
            ),
            ir_node(
                "storage-largest-files",
                "table",
                "Largest Files",
                None,
                false,
                rect(48, 520, 984, 260),
                1,
                largest_files,
            ),
            ir_node(
                "storage-extension-summary",
                "table",
                "Extensions",
                None,
                false,
                rect(48, 820, 984, 260),
                1,
                ext_summary,
            ),
            ir_node(
                "storage-duplicates-metric",
                "row",
                "Duplicate Reclaimable",
                Some(format!(
                    "{total_reclaimable}B ({} groups)",
                    dup_groups.len()
                )),
                false,
                rect(48, 1120, 984, 56),
                1,
                Vec::new(),
            ),
            ir_node(
                "storage-actions",
                "toolbar",
                "Storage Actions",
                None,
                false,
                rect(48, 1780, 984, 72),
                1,
                vec![
                    ir_node(
                        "storage-scan",
                        "button",
                        "Scan Storage",
                        None,
                        true,
                        rect(48, 1788, 312, 56),
                        2,
                        Vec::new(),
                    ),
                    ir_node(
                        "storage-dedupe",
                        "button",
                        "Deduplicate",
                        None,
                        true,
                        rect(384, 1788, 312, 56),
                        2,
                        Vec::new(),
                    ),
                    ir_node(
                        "storage-dehydrate-cold",
                        "button",
                        "Dehydrate Cold",
                        None,
                        true,
                        rect(720, 1788, 312, 56),
                        2,
                        Vec::new(),
                    ),
                ],
            ),
        ];

        let card = ir_node(
            "storage-wiztree-card",
            "card",
            root_label,
            None,
            false,
            rect(24, 24, 1032, 1872),
            0,
            card_children,
        );

        json!({
            "viewport": {
                "x": 0,
                "y": 0,
                "width": 1080,
                "height": 1920
            },
            "selected_visualization": viz.widget_role(),
            "available_visualizations": [
                "treemap",
                "radial_treemap",
                "sunburst",
                "icicle",
                "sankey",
                "flamegraph",
                "bar"
            ],
            "nodes": [card]
        })
    }
}

fn rect(x: i32, y: i32, width: u32, height: u32) -> Value {
    json!({
        "x": x,
        "y": y,
        "width": width,
        "height": height
    })
}

#[allow(clippy::too_many_arguments)]
fn ir_node(
    id: &str,
    role: &str,
    label: &str,
    value: Option<String>,
    interactive: bool,
    bounds: Value,
    z_order: i32,
    children: Vec<Value>,
) -> Value {
    let mut obj = json!({
        "id": id,
        "bounds": bounds,
        "z_order": z_order,
        "role": role,
        "label": label,
        "interactive": interactive,
        "source": "composite"
    });
    if let Some(v) = value {
        obj["value"] = Value::String(v);
    }
    if !children.is_empty() {
        obj["children"] = Value::Array(children);
    }
    obj
}

fn build_treemap_level(
    parent: &str,
    depth: usize,
    max_depth: usize,
    root_logical: u64,
    children_by_parent: &HashMap<&str, Vec<&StorageNodeEntry>>,
) -> Vec<TreemapNode> {
    let Some(entries) = children_by_parent.get(parent) else {
        return Vec::new();
    };

    let mut nodes: Vec<TreemapNode> = entries
        .iter()
        .map(|entry| {
            let children = if entry.is_dir && depth < max_depth {
                build_treemap_level(
                    &entry.rel_path,
                    depth + 1,
                    max_depth,
                    root_logical,
                    children_by_parent,
                )
            } else {
                Vec::new()
            };

            let percent_of_root = if root_logical == 0 {
                0.0
            } else {
                (entry.logical_bytes as f64 / root_logical as f64) * 100.0
            };

            let name = entry
                .rel_path
                .rsplit_once('/')
                .map(|(_, n)| n.to_string())
                .unwrap_or_else(|| entry.rel_path.clone());

            TreemapNode {
                rel_path: entry.rel_path.clone(),
                name,
                is_dir: entry.is_dir,
                total_logical_bytes: entry.logical_bytes,
                total_allocated_bytes: entry.allocated_bytes,
                file_count: entry.file_count,
                dir_count: entry.dir_count,
                percent_of_root,
                materialized: entry.materialized,
                children,
            }
        })
        .collect();

    nodes.sort_by(|a, b| {
        b.total_logical_bytes
            .cmp(&a.total_logical_bytes)
            .then_with(|| a.rel_path.cmp(&b.rel_path))
    });
    nodes
}

/// Computes physical allocated bytes for a filesystem path.
///
/// - On Unix, uses `MetadataExt::blocks() * 512`.
/// - On Windows, checks `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS` (`0x0040_0000`) and
///   `FILE_ATTRIBUTE_OFFLINE` (`0x0000_1000`); non-materialized cloud/virtual
///   placeholders report `0` allocated bytes.
pub fn allocated_bytes_for_path(path: &Path) -> Result<u64, SyncError> {
    let meta = fs::symlink_metadata(path)?;
    Ok(physical_allocated_bytes(&meta, meta.len()))
}

fn physical_allocated_bytes(meta: &fs::Metadata, logical_bytes: u64) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = logical_bytes;
        meta.blocks().saturating_mul(512)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_OFFLINE: u32 = 0x0000_1000;
        const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
        let attrs = meta.file_attributes();
        if attrs & (FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS | FILE_ATTRIBUTE_OFFLINE) != 0 {
            0
        } else {
            logical_bytes
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = meta;
        logical_bytes
    }
}

fn hash_file_blake3(path: &Path) -> Result<String, SyncError> {
    let mut file = File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

fn normalize_rel_path(path: &str) -> String {
    path.trim_start_matches("./")
        .trim_start_matches('/')
        .replace('\\', "/")
}

fn parent_path(rel_path: &str) -> &str {
    rel_path.rsplit_once('/').map(|(p, _)| p).unwrap_or("")
}

fn extract_extension(rel_path: &str) -> String {
    let file_name = rel_path
        .rsplit_once('/')
        .map(|(_, name)| name)
        .unwrap_or(rel_path);
    match file_name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => ext.to_ascii_lowercase(),
        _ => String::new(),
    }
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_pi, mut star_ti) = (None, 0usize);

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }

    pi == p.len()
}
