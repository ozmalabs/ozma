//! Self-maintained storage index, system-index probing, and WizTree-style
//! disk space analyzer for `ozma-sync`.
//!
//! Provides:
//! - [`detect_system_indexes`]: Pure `PATH`/binary probe for native and OS-level
//!   file indexes (`OzmaNative`, `Plocate`, `Mlocate`, `Spotlight`,
//!   `EverythingNtfs`, `WindowsSearch`) without spawning a shell.
//! - [`StorageIndex`]: Self-maintained directory index tracking both
//!   `logical_bytes` and physical `allocated_bytes` (with `0` allocated bytes
//!   for non-materialized virtual entries), supporting:
//!   - WizTree-style recursive [`StorageIndex::treemap`],
//!   - [`StorageIndex::top_largest_files`],
//!   - [`StorageIndex::extension_breakdown`],
//!   - [`StorageIndex::duplicate_groups`], and
//!   - [`StorageIndex::search`] (case-insensitive substring and glob matching).

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

use crate::engine::FileEntry;
use crate::SyncError;

/// Kind of file/storage index available on the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SystemIndexKind {
    /// Ozma's built-in self-maintained storage index (always available).
    OzmaNative,
    /// Linux `plocate` fast filesystem index.
    Plocate,
    /// Linux/Unix `mlocate` (`locate`) filesystem index.
    Mlocate,
    /// macOS Spotlight (`mdfind`) metadata index.
    Spotlight,
    /// Windows Voidtools Everything NTFS USN-journal index (`es.exe` / `Everything.exe`).
    EverythingNtfs,
    /// Windows Search (`SearchIndexer.exe`).
    WindowsSearch,
}

/// Availability and discovered binary path for a [`SystemIndexKind`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemIndexInfo {
    /// Index backend kind.
    pub kind: SystemIndexKind,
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

/// Probes `PATH` and standard OS binary locations (without spawning any shell)
/// to detect available local storage/search indexes.
pub fn detect_system_indexes() -> Vec<SystemIndexInfo> {
    let plocate_path = find_binary_in_path(&["plocate"], &["/usr/bin/plocate", "/bin/plocate"]);
    let mlocate_path = find_binary_in_path(
        &["mlocate", "locate"],
        &["/usr/bin/mlocate", "/usr/bin/locate"],
    );
    let spotlight_path = find_binary_in_path(&["mdfind"], &["/usr/bin/mdfind"]);
    let everything_path = find_binary_in_path(&["es.exe", "Everything.exe", "es"], &[]);
    let windows_search_path = find_binary_in_path(
        &["SearchIndexer.exe"],
        &[r"C:\Windows\System32\SearchIndexer.exe"],
    );

    vec![
        SystemIndexInfo {
            kind: SystemIndexKind::OzmaNative,
            available: true,
            binary_path: None,
        },
        SystemIndexInfo {
            kind: SystemIndexKind::Plocate,
            available: plocate_path.is_some(),
            binary_path: plocate_path,
        },
        SystemIndexInfo {
            kind: SystemIndexKind::Mlocate,
            available: mlocate_path.is_some(),
            binary_path: mlocate_path,
        },
        SystemIndexInfo {
            kind: SystemIndexKind::Spotlight,
            available: spotlight_path.is_some(),
            binary_path: spotlight_path,
        },
        SystemIndexInfo {
            kind: SystemIndexKind::EverythingNtfs,
            available: everything_path.is_some(),
            binary_path: everything_path,
        },
        SystemIndexInfo {
            kind: SystemIndexKind::WindowsSearch,
            available: windows_search_path.is_some(),
            binary_path: windows_search_path,
        },
    ]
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

fn physical_allocated_bytes(meta: &fs::Metadata, logical_bytes: u64) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = logical_bytes;
        meta.blocks().saturating_mul(512)
    }
    #[cfg(not(unix))]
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
