//! Semantic file classification, Git/Git-LFS inspection, and public-hash CAS registry.
//!
//! Classifies workspace files by path, extension, size threshold, Git/LFS metadata,
//! and known-hash public mirror registries so `ozma-sync` can apply smart hydration
//! policies (eagerly syncing hot workspace files while keeping large references and
//! public-hash assets virtualized until read).

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Default size threshold (64 MiB) at or above which files are treated as [`FileClass::LargeReference`].
pub const DEFAULT_LARGE_REF_THRESHOLD: u64 = 64 * 1024 * 1024;

/// Semantic category assigned to an indexed file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum FileClass {
    /// Active source, config, and user workspace files (materialized eagerly).
    #[default]
    HotWorkspace,
    /// Git repository metadata under `.git/`.
    GitRepoMetadata,
    /// Git LFS pointer file (`version https://git-lfs.github.com/spec/v1`).
    GitLfsPointer,
    /// Content-addressed asset whose digest is registered in a [`PublicHashRegistry`].
    PublicHashAsset,
    /// Large binary/reference file (model weights, VM images, archives, datasets).
    LargeReference,
    /// Ephemeral build output or dependency cache.
    BuildArtifact,
}

/// Basic Git repository metadata discovered from `.git/HEAD` and `.git/config`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GitRepoInfo {
    /// Primary remote URL (preferring `origin`, falling back to the first configured remote).
    pub remote_url: Option<String>,
    /// Current `HEAD` target (branch ref such as `refs/heads/main`, or detached commit SHA).
    pub head: Option<String>,
}

impl GitRepoInfo {
    /// Inspects `<root>/.git/HEAD` and `<root>/.git/config` if a `.git` directory exists.
    pub fn from_repo_root(root: &Path) -> Option<Self> {
        let git_dir = root.join(".git");
        if !git_dir.is_dir() {
            return None;
        }

        let head = fs::read_to_string(git_dir.join("HEAD"))
            .ok()
            .and_then(|raw| parse_git_head(&raw));
        let remote_url = fs::read_to_string(git_dir.join("config"))
            .ok()
            .and_then(|raw| parse_git_config_remote(&raw));

        Some(Self { remote_url, head })
    }
}

fn parse_git_head(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = trimmed.strip_prefix("ref: ").unwrap_or(trimmed).trim();
    if normalized.is_empty() {
        None
    } else {
        Some(normalized.to_string())
    }
}

/// Extracts the `origin` remote URL (or first `[remote "..."]` URL) from a `.git/config` file.
pub fn parse_git_config_remote(config: &str) -> Option<String> {
    let mut current_remote: Option<String> = None;
    let mut origin_url: Option<String> = None;
    let mut fallback_url: Option<String> = None;

    for line in config.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }

        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let inner = trimmed[1..trimmed.len() - 1].trim();
            if let Some(rest) = inner.strip_prefix("remote ") {
                let name = rest.trim().trim_matches('"').to_string();
                current_remote = Some(name);
            } else {
                current_remote = None;
            }
            continue;
        }

        if let Some(remote_name) = current_remote.as_deref() {
            if let Some((key, value)) = trimmed.split_once('=') {
                if key.trim().eq_ignore_ascii_case("url") {
                    let url = value.trim().to_string();
                    if !url.is_empty() {
                        if remote_name == "origin" {
                            origin_url = Some(url);
                            break;
                        } else if fallback_url.is_none() {
                            fallback_url = Some(url);
                        }
                    }
                }
            }
        }
    }

    origin_url.or(fallback_url)
}

/// Parsed Git LFS pointer metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitLfsPointer {
    /// Lowercase SHA-256 hex digest of the LFS target object.
    pub oid_sha256: String,
    /// Uncompressed target object size in bytes.
    pub size: u64,
}

/// Parses a Git LFS v1 pointer specification from raw file bytes.
pub fn parse_git_lfs_pointer(bytes: &[u8]) -> Option<GitLfsPointer> {
    if bytes.is_empty() || bytes.len() > 4096 {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;

    let mut has_version = false;
    let mut oid_sha256: Option<String> = None;
    let mut size: Option<u64> = None;

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed == "version https://git-lfs.github.com/spec/v1" {
            has_version = true;
        } else if let Some(rest) = trimmed.strip_prefix("oid sha256:") {
            let hex = rest.trim();
            if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                oid_sha256 = Some(hex.to_ascii_lowercase());
            } else {
                return None;
            }
        } else if let Some(rest) = trimmed.strip_prefix("size ") {
            size = rest.trim().parse::<u64>().ok();
            size?;
        }
    }

    if has_version {
        Some(GitLfsPointer {
            oid_sha256: oid_sha256?,
            size: size?,
        })
    } else {
        None
    }
}

/// Registry mapping BLAKE3 or SHA-256 hex digests to public mirror URLs
/// (e.g., HuggingFace Hub, Nix binary caches, or public CAS endpoints).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicHashRegistry {
    entries: HashMap<String, Vec<String>>,
}

impl PublicHashRegistry {
    /// Creates an empty [`PublicHashRegistry`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers one or more public mirror URLs for `digest_hex` (BLAKE3 or SHA-256).
    pub fn register<I, S>(&mut self, digest_hex: impl AsRef<str>, urls: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let key = digest_hex.as_ref().trim().to_ascii_lowercase();
        let list = self.entries.entry(key).or_default();
        for url in urls {
            let u = url.into();
            if !u.is_empty() && !list.contains(&u) {
                list.push(u);
            }
        }
    }

    /// Looks up public mirror URLs for a BLAKE3 or SHA-256 hex digest.
    pub fn lookup(&self, digest_hex: &str) -> Option<&[String]> {
        let key = digest_hex.trim().to_ascii_lowercase();
        self.entries.get(&key).map(Vec::as_slice)
    }

    /// Returns the number of registered digests.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if the registry contains no digests.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Semantic classification result for a file.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SemanticMetadata {
    /// Semantic file class.
    pub file_class: FileClass,
    /// Known public mirror URLs (populated for [`FileClass::PublicHashAsset`] or matching LFS pointers).
    pub public_urls: Vec<String>,
    /// Git LFS SHA-256 object ID if the file is a Git LFS pointer.
    pub lfs_oid: Option<String>,
    /// Git remote URL if the file resides within a Git repository.
    pub git_remote: Option<String>,
}

/// Classifies a file using its relative POSIX path, size, raw content bytes,
/// optional BLAKE3 digest, size threshold, [`PublicHashRegistry`], and [`GitRepoInfo`].
pub fn classify_file(
    rel_path: &str,
    size: u64,
    content: &[u8],
    blake3_hex: Option<&str>,
    large_ref_threshold: u64,
    registry: &PublicHashRegistry,
    git_repo: Option<&GitRepoInfo>,
) -> SemanticMetadata {
    let git_remote = git_repo.and_then(|r| r.remote_url.clone());

    if is_git_metadata_path(rel_path) {
        return SemanticMetadata {
            file_class: FileClass::GitRepoMetadata,
            public_urls: Vec::new(),
            lfs_oid: None,
            git_remote,
        };
    }

    if let Some(ptr) = parse_git_lfs_pointer(content) {
        let public_urls = registry
            .lookup(&ptr.oid_sha256)
            .map(|u| u.to_vec())
            .unwrap_or_default();
        return SemanticMetadata {
            file_class: FileClass::GitLfsPointer,
            public_urls,
            lfs_oid: Some(ptr.oid_sha256),
            git_remote,
        };
    }

    if let Some(hex) = blake3_hex {
        if let Some(urls) = registry.lookup(hex) {
            return SemanticMetadata {
                file_class: FileClass::PublicHashAsset,
                public_urls: urls.to_vec(),
                lfs_oid: None,
                git_remote,
            };
        }
    }

    if is_build_artifact_path(rel_path) {
        return SemanticMetadata {
            file_class: FileClass::BuildArtifact,
            public_urls: Vec::new(),
            lfs_oid: None,
            git_remote,
        };
    }

    if has_large_ref_extension(rel_path) || (large_ref_threshold > 0 && size >= large_ref_threshold)
    {
        return SemanticMetadata {
            file_class: FileClass::LargeReference,
            public_urls: Vec::new(),
            lfs_oid: None,
            git_remote,
        };
    }

    SemanticMetadata {
        file_class: FileClass::HotWorkspace,
        public_urls: Vec::new(),
        lfs_oid: None,
        git_remote,
    }
}

fn is_git_metadata_path(rel_path: &str) -> bool {
    let normalized = rel_path.replace('\\', "/");
    normalized == ".git"
        || normalized.starts_with(".git/")
        || normalized.contains("/.git/")
        || normalized.ends_with("/.git")
}

fn is_build_artifact_path(rel_path: &str) -> bool {
    let normalized = rel_path.replace('\\', "/");
    for seg in normalized.split('/') {
        if matches!(
            seg,
            "target"
                | "node_modules"
                | "__pycache__"
                | ".pytest_cache"
                | ".mypy_cache"
                | "dist"
                | "build"
                | ".next"
                | ".turbo"
                | "cmake-build-debug"
                | "cmake-build-release"
        ) {
            return true;
        }
    }

    let lower = normalized.to_ascii_lowercase();
    const ARTIFACT_EXTS: &[&str] = &[
        ".o", ".a", ".so", ".dylib", ".dll", ".exe", ".pyc", ".pyo", ".class", ".rlib", ".rmeta",
    ];
    ARTIFACT_EXTS.iter().any(|ext| lower.ends_with(ext))
}

fn has_large_ref_extension(rel_path: &str) -> bool {
    let lower = rel_path.to_ascii_lowercase();
    const LARGE_EXTS: &[&str] = &[
        ".safetensors",
        ".gguf",
        ".iso",
        ".qcow2",
        ".img",
        ".parquet",
        ".tar.zst",
        ".tar.gz",
        ".tar.xz",
        ".onnx",
        ".pt",
        ".pth",
        ".ckpt",
        ".vmdk",
        ".ova",
        ".dmg",
        ".vhdx",
        ".vdi",
    ];
    LARGE_EXTS.iter().any(|ext| lower.ends_with(ext))
}
