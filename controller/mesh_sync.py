# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Ozma Mesh Sync: zero-cloud, block-delta peer-to-peer file & home-dir sync.

Designed as an Ozma-native replacement for Syncthing:
* Zero cloud required — peers sync directly over Ozma Mesh / LAN HTTP(S).
* FastCDC content-defined chunking (Gear rolling hash + SHA-256 blocks) so
  edits and prepends reuse downstream blocks.
* Vector Clock causality (`vclock`) + deletion tombstones for 3+ node sync.
* Merkle Bucket Index for O(changed buckets) metadata diffing.
* Stat-cache fast-path (`mtime_ns`, `inode`) to skip unchanged files on scan.
* Multi-peer block swarming across multiple peers.
* Non-materialized (on-demand) virtual files with 0 local blocks until read/hydrated.
* Concurrent-edit conflict detection preserving a `.ozma-conflict-*` copy.
* Built-in Home Directory preset with sensible exclusions (`.cache/`, Trash, tmp)
  and POSIX mode/executable bit preservation.
"""

from __future__ import annotations

import fnmatch
import hashlib
import json
import os
import re
import secrets
import time
from dataclasses import asdict, dataclass, field
from pathlib import Path, PurePosixPath
from typing import Any, Awaitable, Callable

from fastapi import APIRouter, Body, HTTPException, Query, Response
from pydantic import BaseModel, Field

FOLDER_ID_RE = re.compile(r"^[a-z0-9][a-z0-9._-]{0,63}$")
BLOCK_HASH_RE = re.compile(r"^[0-9a-f]{64}$")

DEFAULT_CHUNK_SIZE = 256 * 1024  # 256 KiB
MAX_CHUNK_SIZE = 4 * 1024 * 1024
MAX_FILE_SIZE_BYTES = 128 * 1024 * 1024
MERKLE_BUCKET_COUNT = 16
DEFAULT_LARGE_REF_THRESHOLD = 1024 * 1024  # 1 MiB

LARGE_REF_EXTENSIONS = frozenset(
    {".safetensors", ".gguf", ".iso", ".qcow2", ".img", ".parquet", ".tar.zst"}
)
BUILD_ARTIFACT_DIRS = frozenset({"target", "node_modules", "__pycache__"})
BUILD_ARTIFACT_EXTS = frozenset({".pyc", ".o"})

_GIT_LFS_SPEC = "version https://git-lfs.github.com/spec/v1"
_GIT_LFS_OID_RE = re.compile(r"^oid\s+(sha256:[0-9a-f]{64})\s*$", re.MULTILINE)
_GIT_LFS_SIZE_RE = re.compile(r"^size\s+(\d+)\s*$", re.MULTILINE)

DEFAULT_HOME_EXCLUDES = [
    ".cache/**",
    ".local/share/Trash/**",
    ".thumbnails/**",
    "**/node_modules/**",
    "**/__pycache__/**",
    "*.tmp",
    "*.swp",
    ".DS_Store",
]

SYSTEM_DENIED_ROOTS = frozenset(
    {
        "/",
        "/root",
        "/etc",
        "/usr",
        "/var",
        "/boot",
        "/dev",
        "/proc",
        "/sys",
        "/run",
        "/bin",
        "/sbin",
        "/lib",
        "/lib64",
        "/opt",
        "/srv",
        "/tmp",
    }
)

# Deterministic 256-entry 64-bit Gear table for FastCDC rolling hash.
_FASTCDC_GEAR_TABLE: tuple[int, ...] = tuple(
    int.from_bytes(hashlib.sha256(f"ozma-fastcdc-gear-{i}".encode("ascii")).digest()[:8], "big")
    for i in range(256)
)


class MeshSyncError(ValueError):
    """Typed Mesh Sync error with HTTP status."""

    def __init__(self, message: str, *, status_code: int = 400, code: str = "mesh_sync.invalid"):
        super().__init__(message)
        self.message = message
        self.status_code = status_code
        self.code = code


@dataclass
class FileEntryState:
    rel_path: str
    deleted: bool = False
    version: int = 1
    origin_node: str = ""
    size: int = 0
    mtime: float = 0.0
    mtime_ns: int = 0
    inode: int = 0
    mode: int = 0o644
    sha256: str = ""
    blocks: list[str] = field(default_factory=list)
    vclock: dict[str, int] = field(default_factory=dict)
    materialized: bool = True
    source_peers: list[str] = field(default_factory=list)
    file_class: str = "hot_workspace"
    public_urls: list[str] = field(default_factory=list)
    lfs_oid: str = ""
    git_remote: str = ""
    git_head: str = ""

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


@dataclass
class SemanticClassification:
    file_class: str
    public_urls: list[str] = field(default_factory=list)
    lfs_oid: str = ""
    git_remote: str = ""
    git_head: str = ""

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


class PublicHashRegistry:
    """Registry mapping known content SHA-256 hashes to public mirror URLs."""

    def __init__(self) -> None:
        self._entries: dict[str, dict[str, Any]] = {}

    @staticmethod
    def _normalize_sha256(sha256: str) -> str:
        clean = (sha256 or "").strip().lower()
        if not BLOCK_HASH_RE.fullmatch(clean):
            raise MeshSyncError("invalid sha256 hash", code="mesh_sync.invalid_hash")
        return clean

    def register(
        self,
        sha256: str,
        urls: list[str],
        *,
        label: str = "",
        size: int = 0,
    ) -> dict[str, Any]:
        clean_hash = self._normalize_sha256(sha256)
        clean_urls = [u.strip() for u in urls if isinstance(u, str) and u.strip()]
        if not clean_urls:
            raise MeshSyncError("at least one public URL is required", code="mesh_sync.invalid_urls")
        existing = self._entries.get(clean_hash)
        merged_urls = list(
            dict.fromkeys([*(existing["urls"] if existing else []), *clean_urls])
        )
        record = {
            "sha256": clean_hash,
            "urls": merged_urls,
            "label": (label or (existing["label"] if existing else "")).strip(),
            "size": int(size) if size else (int(existing["size"]) if existing else 0),
        }
        self._entries[clean_hash] = record
        return dict(record)

    def lookup(self, sha256: str) -> list[str]:
        clean = (sha256 or "").strip().lower()
        rec = self._entries.get(clean)
        return list(rec["urls"]) if rec else []

    def get(self, sha256: str) -> dict[str, Any] | None:
        clean = (sha256 or "").strip().lower()
        rec = self._entries.get(clean)
        return dict(rec) if rec else None

    def list_entries(self) -> list[dict[str, Any]]:
        return [dict(rec) for rec in self._entries.values()]

    def remove(self, sha256: str) -> bool:
        clean = (sha256 or "").strip().lower()
        return self._entries.pop(clean, None) is not None

    def to_dict(self) -> dict[str, dict[str, Any]]:
        return {k: dict(v) for k, v in self._entries.items()}

    def load_dict(self, data: dict[str, Any]) -> None:
        self._entries.clear()
        for sha, rec in data.items():
            if isinstance(rec, dict) and rec.get("urls"):
                self.register(
                    sha,
                    list(rec.get("urls", [])),
                    label=str(rec.get("label", "")),
                    size=int(rec.get("size", 0)),
                )


@dataclass
class MeshSyncConflict:
    conflict_id: str
    folder_id: str
    rel_path: str
    conflict_copy_path: str
    local_origin: str
    remote_origin: str
    detected_at: float
    resolved: bool = False

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


@dataclass
class SyncFolderConfig:
    folder_id: str
    label: str
    local_path: str
    peers: list[str] = field(default_factory=list)
    excludes: list[str] = field(default_factory=list)
    chunk_size: int = DEFAULT_CHUNK_SIZE
    preserve_permissions: bool = True
    is_home_sync: bool = False
    materialize_on_sync: bool = True
    semantic_auto_policy: bool = False
    large_ref_threshold: int = DEFAULT_LARGE_REF_THRESHOLD
    enabled: bool = True
    created_at: float = field(default_factory=time.time)
    last_sync_at: float | None = None
    files_count: int = 0
    blocks_transferred: int = 0
    bytes_transferred: int = 0

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


PeerFetchJsonFn = Callable[[str, str], Awaitable[dict[str, Any]]]
PeerFetchIndexFn = Callable[[str, str, list[str] | None], Awaitable[dict[str, Any]]]
PeerFetchBlockFn = Callable[[str, str, str], Awaitable[bytes]]
PublicFetchBytesFn = Callable[[list[str], str], Awaitable[bytes]]


def _validate_folder_root(raw_path: str) -> Path:
    text = (raw_path or "").strip()
    if not text or "\x00" in text:
        raise MeshSyncError("local_path must be non-empty", code="mesh_sync.invalid_path")
    p = Path(text).expanduser()
    if not p.is_absolute():
        raise MeshSyncError("local_path must be absolute", code="mesh_sync.invalid_path")
    if any(part == ".." for part in p.parts):
        raise MeshSyncError("local_path must not contain '..'", code="mesh_sync.invalid_path")
    resolved = p.resolve()
    if str(resolved) in SYSTEM_DENIED_ROOTS or str(resolved) == "/home":
        raise MeshSyncError(
            f"local_path '{resolved}' is a protected system root",
            code="mesh_sync.denied_root",
        )
    return resolved


def _validate_rel_path(rel_path: str) -> str:
    raw = (rel_path or "").strip().lstrip("/")
    if not raw or "\x00" in raw or "\\" in raw:
        raise MeshSyncError("invalid relative path", code="mesh_sync.invalid_path")
    posix = PurePosixPath(raw)
    if posix.is_absolute() or any(part in ("..", "") for part in posix.parts):
        raise MeshSyncError("path traversal is not allowed", code="mesh_sync.invalid_path")
    return str(posix)


def _is_excluded(rel_path: str, excludes: list[str]) -> bool:
    name = PurePosixPath(rel_path).name
    for pat in excludes:
        clean = pat.strip()
        if not clean:
            continue
        if clean.endswith("/**"):
            prefix = clean[:-3].lstrip("**/")
            if prefix and (
                rel_path == prefix
                or rel_path.startswith(prefix + "/")
                or f"/{prefix}/" in f"/{rel_path}"
            ):
                return True
        if fnmatch.fnmatch(rel_path, clean) or fnmatch.fnmatch(name, clean):
            return True
    return False


def _parse_git_config_remote(text: str) -> str:
    """Extract remote URL (preferring 'origin') from a .git/config file."""
    current_remote: str | None = None
    remotes: dict[str, str] = {}
    for raw_line in text.splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#") or line.startswith(";"):
            continue
        if line.startswith("[") and line.endswith("]"):
            header = line[1:-1].strip()
            m = re.match(r'^remote\s+"([^"]+)"$', header)
            current_remote = m.group(1) if m else None
            continue
        if current_remote is not None and "=" in line:
            key, val = line.split("=", 1)
            if key.strip().lower() == "url" and current_remote not in remotes:
                remotes[current_remote] = val.strip()
    if "origin" in remotes:
        return remotes["origin"]
    return next(iter(remotes.values()), "")


def _parse_git_dir_metadata(git_dir: Path) -> tuple[str, str]:
    """Read (git_remote, git_head) from a .git directory if present."""
    git_remote = ""
    git_head = ""
    head_file = git_dir / "HEAD"
    if head_file.is_file():
        try:
            git_head = head_file.read_text(encoding="utf-8", errors="replace").strip()
        except OSError:
            pass
    cfg_file = git_dir / "config"
    if cfg_file.is_file():
        try:
            git_remote = _parse_git_config_remote(
                cfg_file.read_text(encoding="utf-8", errors="replace")
            )
        except OSError:
            pass
    return git_remote, git_head


def _parse_git_lfs_pointer(raw: bytes) -> str | None:
    """Return 'sha256:...' OID if `raw` is a valid Git LFS pointer, else None."""
    if len(raw) > 4096:
        return None
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError:
        return None
    if _GIT_LFS_SPEC not in text.splitlines():
        return None
    oid_match = _GIT_LFS_OID_RE.search(text)
    size_match = _GIT_LFS_SIZE_RE.search(text)
    if oid_match and size_match:
        return oid_match.group(1)
    return None


def classify_file(
    rel_path: str,
    *,
    size: int = 0,
    sha256: str = "",
    content: bytes | None = None,
    path: Path | None = None,
    root: Path | None = None,
    public_registry: PublicHashRegistry | None = None,
    large_ref_threshold: int = DEFAULT_LARGE_REF_THRESHOLD,
) -> SemanticClassification:
    """Classify a file into a semantic sync category."""
    posix = PurePosixPath(rel_path)
    parts = posix.parts

    # 1. Git repository metadata (.git/HEAD, .git/config, .git/...)
    if ".git" in parts:
        git_remote = ""
        git_head = ""
        git_idx = parts.index(".git")
        if root is not None:
            git_dir = root.joinpath(*parts[: git_idx + 1])
            git_remote, git_head = _parse_git_dir_metadata(git_dir)
        elif path is not None:
            # Fallback if root wasn't passed: walk up to .git
            for parent in [path, *path.parents]:
                if parent.name == ".git" and parent.is_dir():
                    git_remote, git_head = _parse_git_dir_metadata(parent)
                    break
        if not git_head and posix.name == "HEAD" and content is not None:
            git_head = content.decode("utf-8", errors="replace").strip()
        if not git_remote and posix.name == "config" and content is not None:
            git_remote = _parse_git_config_remote(content.decode("utf-8", errors="replace"))
        return SemanticClassification(
            file_class="git_repo",
            git_remote=git_remote,
            git_head=git_head,
        )

    # 2. Git LFS pointer
    probe = content
    if probe is None and path is not None and size <= 4096:
        try:
            probe = path.read_bytes()
        except OSError:
            probe = None
    if probe is not None:
        lfs_oid = _parse_git_lfs_pointer(probe)
        if lfs_oid is not None:
            return SemanticClassification(file_class="git_lfs_pointer", lfs_oid=lfs_oid)

    # 3. Public known-hash asset
    if public_registry is not None and sha256:
        urls = public_registry.lookup(sha256)
        if urls:
            return SemanticClassification(file_class="public_hash_asset", public_urls=urls)

    # 4. Build artifacts
    name_lower = posix.name.lower()
    if any(part in BUILD_ARTIFACT_DIRS for part in parts[:-1]) or any(
        name_lower.endswith(ext) for ext in BUILD_ARTIFACT_EXTS
    ):
        return SemanticClassification(file_class="build_artifact")

    # 5. Large binary reference files
    rel_lower = rel_path.lower()
    if any(rel_lower.endswith(ext) for ext in LARGE_REF_EXTENSIONS) or size >= large_ref_threshold:
        return SemanticClassification(file_class="large_reference")

    # 6. Default: hot workspace
    return SemanticClassification(file_class="hot_workspace")


def _should_materialize_entry(folder: SyncFolderConfig, entry: FileEntryState) -> bool:
    if not folder.materialize_on_sync:
        return False
    if folder.semantic_auto_policy and entry.file_class in ("large_reference", "public_hash_asset"):
        return False
    return True


def _fastcdc_cut(
    data: memoryview,
    start: int,
    end: int,
    min_size: int,
    avg_size: int,
    max_size: int,
    mask_s: int,
    mask_l: int,
) -> int:
    """Find the next FastCDC chunk boundary starting at `start`."""
    remaining = end - start
    if remaining <= min_size:
        return end
    limit = min(end, start + max_size)
    normal = min(limit, start + avg_size)
    fp = 0
    pos = start + min_size
    gear = _FASTCDC_GEAR_TABLE
    while pos < normal:
        fp = ((fp << 1) + gear[data[pos]]) & 0xFFFFFFFFFFFFFFFF
        if (fp & mask_s) == 0:
            return pos + 1
        pos += 1
    while pos < limit:
        fp = ((fp << 1) + gear[data[pos]]) & 0xFFFFFFFFFFFFFFFF
        if (fp & mask_l) == 0:
            return pos + 1
        pos += 1
    return limit


def _chunk_file(path: Path, chunk_size: int) -> tuple[str, list[str], dict[str, bytes]]:
    """Split `path` into content-defined chunks using FastCDC."""
    raw = path.read_bytes()
    full_hash = hashlib.sha256(raw).hexdigest()
    total = len(raw)
    if total == 0:
        return full_hash, [], {}

    avg_size = max(1024, int(chunk_size))
    min_size = max(1024, avg_size // 4)
    max_size = max(avg_size + 1, avg_size * 2)
    bits = max(2, avg_size.bit_length() - 1)
    mask_s = (1 << (bits + 1)) - 1
    mask_l = (1 << max(1, bits - 1)) - 1

    view = memoryview(raw)
    blocks: list[str] = []
    block_bytes: dict[str, bytes] = {}
    offset = 0
    while offset < total:
        cut = _fastcdc_cut(view, offset, total, min_size, avg_size, max_size, mask_s, mask_l)
        chunk = raw[offset:cut]
        bhash = hashlib.sha256(chunk).hexdigest()
        blocks.append(bhash)
        block_bytes[bhash] = chunk
        offset = cut
    return full_hash, blocks, block_bytes


def _entry_vclock(entry: FileEntryState) -> dict[str, int]:
    if entry.vclock:
        return {k: int(v) for k, v in entry.vclock.items() if int(v) > 0}
    if entry.origin_node:
        return {entry.origin_node: max(1, int(entry.version))}
    return {}


def _compare_vclock(a: dict[str, int], b: dict[str, int]) -> str:
    """Compare two vector clocks: returns 'equal', 'before', 'after', or 'concurrent'."""
    keys = set(a.keys()) | set(b.keys())
    a_lt_b = any(a.get(k, 0) < b.get(k, 0) for k in keys)
    a_gt_b = any(a.get(k, 0) > b.get(k, 0) for k in keys)
    if not a_lt_b and not a_gt_b:
        return "equal"
    if a_lt_b and not a_gt_b:
        return "before"
    if a_gt_b and not a_lt_b:
        return "after"
    return "concurrent"


def _merge_vclock(a: dict[str, int], b: dict[str, int]) -> dict[str, int]:
    keys = set(a.keys()) | set(b.keys())
    return {k: max(a.get(k, 0), b.get(k, 0)) for k in keys if max(a.get(k, 0), b.get(k, 0)) > 0}


def _bucket_for_path(rel_path: str) -> str:
    digest = hashlib.sha256(rel_path.encode("utf-8")).digest()
    return f"{digest[0] % MERKLE_BUCKET_COUNT:x}"


def _compute_merkle(index: dict[str, FileEntryState]) -> tuple[str, dict[str, str]]:
    """Compute Merkle bucket hashes and root hash for a folder index."""
    grouped: dict[str, list[tuple[str, FileEntryState]]] = {}
    for rel_path, entry in index.items():
        grouped.setdefault(_bucket_for_path(rel_path), []).append((rel_path, entry))

    buckets: dict[str, str] = {}
    for bucket_id, items in sorted(grouped.items()):
        items.sort(key=lambda pair: pair[0])
        canonical = [
            [
                rp,
                e.deleted,
                e.sha256,
                e.mode,
                sorted(_entry_vclock(e).items()),
                e.version,
                e.origin_node,
            ]
            for rp, e in items
        ]
        buckets[bucket_id] = hashlib.sha256(
            json.dumps(canonical, separators=(",", ":")).encode("utf-8")
        ).hexdigest()

    root_hash = hashlib.sha256(
        json.dumps(sorted(buckets.items()), separators=(",", ":")).encode("utf-8")
    ).hexdigest()
    return root_hash, buckets


class MeshSyncManager:
    """Zero-cloud block-delta peer-to-peer folder & home-directory sync engine."""

    def __init__(
        self,
        *,
        node_id: str = "local-node",
        state_path: str | Path | None = None,
        peer_fetch_json: PeerFetchJsonFn | None = None,
        peer_fetch_merkle: PeerFetchJsonFn | None = None,
        peer_fetch_index: PeerFetchIndexFn | None = None,
        peer_fetch_block: PeerFetchBlockFn | None = None,
        public_fetch_bytes: PublicFetchBytesFn | None = None,
        public_hash_registry: PublicHashRegistry | None = None,
        now_fn: Callable[[], float] = time.time,
    ) -> None:
        self.node_id = node_id
        self._state_path = Path(state_path) if state_path is not None else None
        self._peer_fetch_json = peer_fetch_json
        self._peer_fetch_merkle = peer_fetch_merkle
        self._peer_fetch_index = peer_fetch_index
        self._peer_fetch_block = peer_fetch_block
        self._public_fetch_bytes = public_fetch_bytes
        self.public_hashes = (
            public_hash_registry if public_hash_registry is not None else PublicHashRegistry()
        )
        self._now = now_fn
        self._folders: dict[str, SyncFolderConfig] = {}
        self._indices: dict[str, dict[str, FileEntryState]] = {}
        self._blocks: dict[str, dict[str, bytes]] = {}
        self._conflicts: dict[str, list[MeshSyncConflict]] = {}
        if self._state_path is not None and self._state_path.exists():
            self._load_state()

    def _save_state(self) -> None:
        if self._state_path is None:
            return
        self._state_path.parent.mkdir(parents=True, exist_ok=True)
        payload = {
            "folders": {k: v.to_dict() for k, v in self._folders.items()},
            "indices": {
                fid: {rp: entry.to_dict() for rp, entry in entries.items()}
                for fid, entries in self._indices.items()
            },
            "conflicts": {
                fid: [c.to_dict() for c in items] for fid, items in self._conflicts.items()
            },
            "public_hashes": self.public_hashes.to_dict(),
        }
        tmp = self._state_path.with_suffix(".tmp")
        tmp.write_text(json.dumps(payload, indent=2), encoding="utf-8")
        tmp.replace(self._state_path)

    def _load_state(self) -> None:
        assert self._state_path is not None
        raw = json.loads(self._state_path.read_text(encoding="utf-8"))
        for fid, f in raw.get("folders", {}).items():
            self._folders[fid] = SyncFolderConfig(**f)
        for fid, entries in raw.get("indices", {}).items():
            self._indices[fid] = {rp: FileEntryState(**e) for rp, e in entries.items()}
        for fid, items in raw.get("conflicts", {}).items():
            self._conflicts[fid] = [MeshSyncConflict(**c) for c in items]
        if isinstance(raw.get("public_hashes"), dict):
            self.public_hashes.load_dict(raw["public_hashes"])

    def register_public_hash(
        self,
        sha256: str,
        urls: list[str],
        *,
        label: str = "",
        size: int = 0,
    ) -> dict[str, Any]:
        record = self.public_hashes.register(sha256, urls, label=label, size=size)
        clean_hash = record["sha256"]
        for entries in self._indices.values():
            for entry in entries.values():
                if not entry.deleted and entry.sha256 == clean_hash:
                    entry.file_class = "public_hash_asset"
                    entry.public_urls = list(record["urls"])
        self._save_state()
        return record

    def list_public_hashes(self) -> list[dict[str, Any]]:
        return self.public_hashes.list_entries()

    def list_folders(self) -> list[dict[str, Any]]:
        return [f.to_dict() for f in self._folders.values()]

    def get_folder(self, folder_id: str) -> SyncFolderConfig:
        folder = self._folders.get(folder_id)
        if folder is None:
            raise MeshSyncError(
                f"sync folder '{folder_id}' not found",
                status_code=404,
                code="mesh_sync.not_found",
            )
        return folder

    def create_folder(
        self,
        *,
        folder_id: str,
        label: str,
        local_path: str,
        peers: list[str] | None = None,
        excludes: list[str] | None = None,
        chunk_size: int = DEFAULT_CHUNK_SIZE,
        preserve_permissions: bool = True,
        is_home_sync: bool = False,
        materialize_on_sync: bool = True,
        semantic_auto_policy: bool = False,
        large_ref_threshold: int = DEFAULT_LARGE_REF_THRESHOLD,
    ) -> SyncFolderConfig:
        if not FOLDER_ID_RE.fullmatch(folder_id or ""):
            raise MeshSyncError("invalid folder_id", code="mesh_sync.invalid_id")
        if folder_id in self._folders:
            raise MeshSyncError(
                f"sync folder '{folder_id}' already exists",
                status_code=409,
                code="mesh_sync.already_exists",
            )
        root = _validate_folder_root(local_path)
        root.mkdir(parents=True, exist_ok=True)
        resolved_excludes = (
            list(excludes)
            if excludes is not None
            else (list(DEFAULT_HOME_EXCLUDES) if is_home_sync else [])
        )
        cfg = SyncFolderConfig(
            folder_id=folder_id,
            label=(label or folder_id).strip(),
            local_path=str(root),
            peers=list(peers or []),
            excludes=resolved_excludes,
            chunk_size=max(4096, min(int(chunk_size), MAX_CHUNK_SIZE)),
            preserve_permissions=preserve_permissions,
            is_home_sync=is_home_sync,
            materialize_on_sync=materialize_on_sync,
            semantic_auto_policy=semantic_auto_policy,
            large_ref_threshold=max(1, int(large_ref_threshold)),
            created_at=self._now(),
        )
        self._folders[folder_id] = cfg
        self._indices.setdefault(folder_id, {})
        self._blocks.setdefault(folder_id, {})
        self._conflicts.setdefault(folder_id, [])
        self.scan_folder(folder_id)
        return cfg

    def create_home_sync(
        self,
        *,
        folder_id: str = "home",
        home_path: str | None = None,
        peers: list[str] | None = None,
        extra_excludes: list[str] | None = None,
        materialize_on_sync: bool = True,
        semantic_auto_policy: bool = False,
        large_ref_threshold: int = DEFAULT_LARGE_REF_THRESHOLD,
    ) -> SyncFolderConfig:
        target = home_path or str(Path.home())
        excludes = list(DEFAULT_HOME_EXCLUDES) + list(extra_excludes or [])
        return self.create_folder(
            folder_id=folder_id,
            label="Synchronized Home Directory",
            local_path=target,
            peers=peers,
            excludes=excludes,
            preserve_permissions=True,
            is_home_sync=True,
            materialize_on_sync=materialize_on_sync,
            semantic_auto_policy=semantic_auto_policy,
            large_ref_threshold=large_ref_threshold,
        )

    def delete_folder(self, folder_id: str) -> dict[str, Any]:
        self.get_folder(folder_id)
        self._folders.pop(folder_id, None)
        self._indices.pop(folder_id, None)
        self._blocks.pop(folder_id, None)
        self._conflicts.pop(folder_id, None)
        self._save_state()
        return {"ok": True, "deleted": folder_id}

    def scan_folder(self, folder_id: str) -> dict[str, FileEntryState]:
        folder = self.get_folder(folder_id)
        root = Path(folder.local_path).resolve()
        index = self._indices.setdefault(folder_id, {})
        blocks_store = self._blocks.setdefault(folder_id, {})
        seen: set[str] = set()
        now = self._now()

        for path in sorted(root.rglob("*")):
            if path.is_symlink() or not path.is_file():
                continue
            rel = str(path.relative_to(root)).replace("\\", "/")
            if _is_excluded(rel, folder.excludes):
                continue
            stat = path.stat()
            if stat.st_size > MAX_FILE_SIZE_BYTES:
                continue
            seen.add(rel)
            mode = stat.st_mode & 0o777
            mtime_ns = stat.st_mtime_ns
            inode = stat.st_ino
            prev = index.get(rel)

            # Stat-cache fast-path: skip re-reading/re-hashing unchanged files on disk
            if (
                prev is not None
                and not prev.deleted
                and prev.materialized
                and prev.size == stat.st_size
                and prev.mtime_ns == mtime_ns
                and prev.inode == inode
                and prev.mtime_ns != 0
                and prev.sha256 != ""
                and all(b in blocks_store for b in prev.blocks)
            ):
                reg_urls = self.public_hashes.lookup(prev.sha256)
                if reg_urls:
                    prev.file_class = "public_hash_asset"
                    prev.public_urls = reg_urls
                if prev.mode != mode:
                    new_vc = _entry_vclock(prev)
                    new_vc[self.node_id] = new_vc.get(self.node_id, 0) + 1
                    index[rel] = FileEntryState(
                        rel_path=rel,
                        deleted=False,
                        version=sum(new_vc.values()),
                        origin_node=self.node_id,
                        size=stat.st_size,
                        mtime=stat.st_mtime,
                        mtime_ns=mtime_ns,
                        inode=inode,
                        mode=mode,
                        sha256=prev.sha256,
                        blocks=list(prev.blocks),
                        vclock=new_vc,
                        materialized=True,
                        source_peers=[],
                        file_class=prev.file_class,
                        public_urls=list(prev.public_urls),
                        lfs_oid=prev.lfs_oid,
                        git_remote=prev.git_remote,
                        git_head=prev.git_head,
                    )
                continue

            sha256, file_blocks, chunk_map = _chunk_file(path, folder.chunk_size)
            blocks_store.update(chunk_map)
            sem = classify_file(
                rel,
                size=stat.st_size,
                sha256=sha256,
                path=path,
                root=root,
                public_registry=self.public_hashes,
                large_ref_threshold=folder.large_ref_threshold,
            )
            if prev is None:
                vclock = {self.node_id: 1}
                index[rel] = FileEntryState(
                    rel_path=rel,
                    deleted=False,
                    version=1,
                    origin_node=self.node_id,
                    size=stat.st_size,
                    mtime=stat.st_mtime,
                    mtime_ns=mtime_ns,
                    inode=inode,
                    mode=mode,
                    sha256=sha256,
                    blocks=file_blocks,
                    vclock=vclock,
                    materialized=True,
                    source_peers=[],
                    file_class=sem.file_class,
                    public_urls=list(sem.public_urls),
                    lfs_oid=sem.lfs_oid,
                    git_remote=sem.git_remote,
                    git_head=sem.git_head,
                )
            elif prev.deleted or not prev.materialized or prev.sha256 != sha256 or prev.mode != mode:
                new_vc = _entry_vclock(prev)
                new_vc[self.node_id] = new_vc.get(self.node_id, 0) + 1
                index[rel] = FileEntryState(
                    rel_path=rel,
                    deleted=False,
                    version=sum(new_vc.values()),
                    origin_node=self.node_id,
                    size=stat.st_size,
                    mtime=stat.st_mtime,
                    mtime_ns=mtime_ns,
                    inode=inode,
                    mode=mode,
                    sha256=sha256,
                    blocks=file_blocks,
                    vclock=new_vc,
                    materialized=True,
                    source_peers=[],
                    file_class=sem.file_class,
                    public_urls=list(sem.public_urls),
                    lfs_oid=sem.lfs_oid,
                    git_remote=sem.git_remote,
                    git_head=sem.git_head,
                )
            else:
                # File content/mode identical, refresh stat-cache & semantic metadata
                prev.mtime = stat.st_mtime
                prev.mtime_ns = mtime_ns
                prev.inode = inode
                prev.size = stat.st_size
                prev.file_class = sem.file_class
                prev.public_urls = list(sem.public_urls)
                prev.lfs_oid = sem.lfs_oid
                prev.git_remote = sem.git_remote
                prev.git_head = sem.git_head

        # Record deletion tombstones for materialized files previously tracked and now absent.
        # Non-materialized placeholder entries have 0 local blocks on disk and are preserved.
        for rel, prev in list(index.items()):
            if rel not in seen and not prev.deleted:
                if not prev.materialized:
                    continue
                new_vc = _entry_vclock(prev)
                new_vc[self.node_id] = new_vc.get(self.node_id, 0) + 1
                index[rel] = FileEntryState(
                    rel_path=rel,
                    deleted=True,
                    version=sum(new_vc.values()),
                    origin_node=self.node_id,
                    size=0,
                    mtime=now,
                    mtime_ns=0,
                    inode=0,
                    mode=prev.mode,
                    sha256="",
                    blocks=[],
                    vclock=new_vc,
                    materialized=True,
                    source_peers=[],
                )

        folder.files_count = sum(1 for e in index.values() if not e.deleted)
        self._save_state()
        return index

    def get_merkle_summary(self, folder_id: str) -> dict[str, Any]:
        self.get_folder(folder_id)
        index = self.scan_folder(folder_id)
        root_hash, buckets = _compute_merkle(index)
        return {
            "folder_id": folder_id,
            "node_id": self.node_id,
            "root_hash": root_hash,
            "buckets": buckets,
        }

    def get_index(self, folder_id: str, buckets: list[str] | None = None) -> dict[str, Any]:
        self.get_folder(folder_id)
        index = self.scan_folder(folder_id)
        if buckets is not None:
            bucket_set = set(buckets)
            entries = {
                rp: e.to_dict() for rp, e in index.items() if _bucket_for_path(rp) in bucket_set
            }
        else:
            entries = {rp: e.to_dict() for rp, e in index.items()}
        return {
            "folder_id": folder_id,
            "node_id": self.node_id,
            "entries": entries,
        }

    def get_block(self, folder_id: str, block_hash: str) -> bytes:
        self.get_folder(folder_id)
        if not BLOCK_HASH_RE.fullmatch(block_hash or ""):
            raise MeshSyncError("invalid block hash", code="mesh_sync.invalid_block")
        data = self._blocks.get(folder_id, {}).get(block_hash)
        if data is None:
            raise MeshSyncError("block not found", status_code=404, code="mesh_sync.block_not_found")
        return data

    def list_conflicts(self, folder_id: str) -> list[dict[str, Any]]:
        self.get_folder(folder_id)
        return [c.to_dict() for c in self._conflicts.get(folder_id, [])]

    async def _fetch_peer_entries(
        self,
        peer: str,
        folder_id: str,
        local_index: dict[str, FileEntryState],
    ) -> tuple[str, dict[str, Any]]:
        """Fetch remote entries from `peer`, using Merkle diff when available."""
        if self._peer_fetch_merkle is not None:
            remote_merkle = await self._peer_fetch_merkle(peer, folder_id)
            local_root, local_buckets = _compute_merkle(local_index)
            if remote_merkle.get("root_hash") == local_root:
                return str(remote_merkle.get("node_id") or peer), {}
            remote_buckets = remote_merkle.get("buckets", {})
            diff_buckets = [
                b for b, h in remote_buckets.items() if local_buckets.get(b) != h
            ]
            if not diff_buckets:
                return str(remote_merkle.get("node_id") or peer), {}
            if self._peer_fetch_index is not None:
                payload = await self._peer_fetch_index(peer, folder_id, diff_buckets)
                return str(payload.get("node_id") or peer), payload.get("entries", {})

        if self._peer_fetch_json is None:
            raise MeshSyncError(
                "peer transport is not configured",
                status_code=501,
                code="mesh_sync.peer_transport_unavailable",
            )
        payload = await self._peer_fetch_json(peer, folder_id)
        return str(payload.get("node_id") or peer), payload.get("entries", {})

    async def _fetch_blocks_for_entry(
        self,
        folder_id: str,
        blocks_store: dict[str, bytes],
        block_hashes: list[str],
        candidate_peers_fn: Callable[[int, str], list[str]],
        blocks_per_peer: dict[str, int] | None = None,
    ) -> tuple[bytes, int, int]:
        """Assemble file bytes for `block_hashes`, fetching missing blocks across peers."""
        assert self._peer_fetch_block is not None
        assembled = bytearray()
        blocks_fetched = 0
        bytes_fetched = 0
        for idx, bhash in enumerate(block_hashes):
            chunk = blocks_store.get(bhash)
            if chunk is None:
                candidates = candidate_peers_fn(idx, bhash)
                last_err: Exception | None = None
                for peer in candidates:
                    try:
                        fetched = await self._peer_fetch_block(peer, folder_id, bhash)
                    except Exception as exc:  # noqa: BLE001
                        last_err = exc
                        continue
                    if hashlib.sha256(fetched).hexdigest() != bhash:
                        raise MeshSyncError(
                            f"block hash mismatch for {bhash}",
                            status_code=502,
                            code="mesh_sync.block_corrupt",
                        )
                    chunk = fetched
                    blocks_store[bhash] = chunk
                    blocks_fetched += 1
                    bytes_fetched += len(chunk)
                    if blocks_per_peer is not None:
                        blocks_per_peer[peer] = blocks_per_peer.get(peer, 0) + 1
                    break
                if chunk is None:
                    if isinstance(last_err, MeshSyncError):
                        raise last_err
                    raise MeshSyncError(
                        f"failed to fetch block {bhash}",
                        status_code=502,
                        code="mesh_sync.block_fetch_failed",
                    )
            assembled.extend(chunk)
        return bytes(assembled), blocks_fetched, bytes_fetched

    def _write_materialized_file(
        self,
        folder: SyncFolderConfig,
        target: Path,
        content: bytes,
        entry: FileEntryState,
    ) -> FileEntryState:
        target.parent.mkdir(parents=True, exist_ok=True)
        tmp = target.with_name(f".{target.name}.{secrets.token_hex(4)}.tmp")
        tmp.write_bytes(content)
        if folder.preserve_permissions and entry.mode:
            os.chmod(tmp, entry.mode)
        tmp.replace(target)
        st = target.stat()
        vc = _entry_vclock(entry)
        return FileEntryState(
            rel_path=entry.rel_path,
            deleted=False,
            version=sum(vc.values()) if vc else entry.version,
            origin_node=entry.origin_node,
            size=st.st_size,
            mtime=st.st_mtime,
            mtime_ns=st.st_mtime_ns,
            inode=st.st_ino,
            mode=st.st_mode & 0o777,
            sha256=entry.sha256,
            blocks=list(entry.blocks),
            vclock=vc,
            materialized=True,
            source_peers=[],
            file_class=entry.file_class,
            public_urls=list(entry.public_urls),
            lfs_oid=entry.lfs_oid,
            git_remote=entry.git_remote,
            git_head=entry.git_head,
        )

    def _enrich_remote_entry(self, remote: FileEntryState) -> FileEntryState:
        if not remote.deleted and remote.sha256:
            reg_urls = self.public_hashes.lookup(remote.sha256)
            if reg_urls:
                remote.file_class = "public_hash_asset"
                remote.public_urls = list(dict.fromkeys([*remote.public_urls, *reg_urls]))
        return remote

    def _apply_remote_entry(
        self,
        *,
        folder: SyncFolderConfig,
        root: Path,
        local_index: dict[str, FileEntryState],
        clean_rel: str,
        remote: FileEntryState,
        remote_node: str,
        source_peers: list[str],
        assembled: bytes | None,
    ) -> tuple[int, int, int]:
        """Apply a single remote entry (or conflict copy). Returns (applied, deleted, conflicts)."""
        local = local_index.get(clean_rel)
        local_vc = _entry_vclock(local) if local is not None else {}
        remote_vc = _entry_vclock(remote)

        if remote.deleted:
            if local is None:
                local_index[clean_rel] = remote
                return 0, 0, 0
            cmp = _compare_vclock(local_vc, remote_vc)
            if cmp == "before":
                target = root / clean_rel
                if target.exists() and target.is_file():
                    target.unlink()
                local_index[clean_rel] = remote
                return 0, (1 if not local.deleted else 0), 0
            if cmp == "concurrent" and local.deleted:
                merged_vc = _merge_vclock(local_vc, remote_vc)
                local.vclock = merged_vc
                local.version = sum(merged_vc.values())
            return 0, 0, 0

        if local is not None:
            cmp = _compare_vclock(local_vc, remote_vc)
            if cmp in ("equal", "after"):
                return 0, 0, 0
            if cmp == "concurrent":
                if not local.deleted and local.sha256 == remote.sha256:
                    merged_vc = _merge_vclock(local_vc, remote_vc)
                    local.vclock = merged_vc
                    local.version = sum(merged_vc.values())
                    return 0, 0, 0
                if not local.deleted and assembled is not None:
                    stem = Path(clean_rel).stem
                    suffix = Path(clean_rel).suffix
                    conflict_name = f"{stem}.ozma-conflict-{remote_node}-{int(self._now())}{suffix}"
                    conflict_rel = str(Path(clean_rel).with_name(conflict_name)).replace("\\", "/")
                    conflict_target = root / conflict_rel
                    conflict_target.parent.mkdir(parents=True, exist_ok=True)
                    conflict_target.write_bytes(assembled)
                    self._conflicts.setdefault(folder.folder_id, []).append(
                        MeshSyncConflict(
                            conflict_id=f"cfl_{secrets.token_hex(6)}",
                            folder_id=folder.folder_id,
                            rel_path=clean_rel,
                            conflict_copy_path=conflict_rel,
                            local_origin=local.origin_node,
                            remote_origin=remote_node,
                            detected_at=self._now(),
                        )
                    )
                    return 0, 0, 1
                if not local.deleted and not _should_materialize_entry(folder, remote):
                    # Even in non-materialized mode, record concurrent conflict metadata
                    conflict_rel = f"{clean_rel}.ozma-conflict-{remote_node}-{int(self._now())}"
                    self._conflicts.setdefault(folder.folder_id, []).append(
                        MeshSyncConflict(
                            conflict_id=f"cfl_{secrets.token_hex(6)}",
                            folder_id=folder.folder_id,
                            rel_path=clean_rel,
                            conflict_copy_path=conflict_rel,
                            local_origin=local.origin_node,
                            remote_origin=remote_node,
                            detected_at=self._now(),
                        )
                    )
                    return 0, 0, 1

        # Either local is None, local.deleted, or cmp == "before"
        if not _should_materialize_entry(folder, remote):
            target = root / clean_rel
            if target.exists() and target.is_file():
                target.unlink()
            merged_sources = list(
                dict.fromkeys(
                    p
                    for p in [*source_peers, *remote.source_peers]
                    if p and p != self.node_id
                )
            )
            local_index[clean_rel] = FileEntryState(
                rel_path=clean_rel,
                deleted=False,
                version=sum(remote_vc.values()) if remote_vc else remote.version,
                origin_node=remote.origin_node,
                size=remote.size,
                mtime=remote.mtime,
                mtime_ns=0,
                inode=0,
                mode=remote.mode,
                sha256=remote.sha256,
                blocks=list(remote.blocks),
                vclock=remote_vc,
                materialized=False,
                source_peers=merged_sources,
                file_class=remote.file_class,
                public_urls=list(remote.public_urls),
                lfs_oid=remote.lfs_oid,
                git_remote=remote.git_remote,
                git_head=remote.git_head,
            )
            return 1, 0, 0

        assert assembled is not None
        target = root / clean_rel
        local_index[clean_rel] = self._write_materialized_file(folder, target, assembled, remote)
        return 1, 0, 0

    async def sync_with_peer(self, folder_id: str, peer: str) -> dict[str, Any]:
        if (
            self._peer_fetch_json is None and self._peer_fetch_merkle is None
        ) or self._peer_fetch_block is None:
            raise MeshSyncError(
                "peer transport is not configured",
                status_code=501,
                code="mesh_sync.peer_transport_unavailable",
            )
        folder = self.get_folder(folder_id)
        local_index = self.scan_folder(folder_id)
        remote_node, raw_entries = await self._fetch_peer_entries(peer, folder_id, local_index)

        root = Path(folder.local_path).resolve()
        blocks_store = self._blocks.setdefault(folder_id, {})
        applied_files = 0
        deleted_files = 0
        blocks_fetched = 0
        bytes_fetched = 0
        conflicts_detected = 0

        for rel, remote_raw in raw_entries.items():
            clean_rel = _validate_rel_path(rel)
            if _is_excluded(clean_rel, folder.excludes):
                continue
            remote = self._enrich_remote_entry(FileEntryState(**remote_raw))
            local = local_index.get(clean_rel)

            assembled: bytes | None = None
            needs_bytes = (
                not remote.deleted
                and _should_materialize_entry(folder, remote)
                and self._should_fetch_content(local, remote)
            )
            if needs_bytes:
                assembled, fetched_cnt, fetched_bytes = await self._fetch_blocks_for_entry(
                    folder_id,
                    blocks_store,
                    remote.blocks,
                    lambda _idx, _bh, p=peer: [p],
                )
                blocks_fetched += fetched_cnt
                bytes_fetched += fetched_bytes

            app, dlt, cfl = self._apply_remote_entry(
                folder=folder,
                root=root,
                local_index=local_index,
                clean_rel=clean_rel,
                remote=remote,
                remote_node=remote_node,
                source_peers=[peer],
                assembled=assembled,
            )
            applied_files += app
            deleted_files += dlt
            conflicts_detected += cfl

        folder.last_sync_at = self._now()
        folder.files_count = sum(1 for e in local_index.values() if not e.deleted)
        folder.blocks_transferred += blocks_fetched
        folder.bytes_transferred += bytes_fetched
        self._save_state()
        return {
            "ok": True,
            "folder_id": folder_id,
            "peer": peer,
            "entries_fetched": len(raw_entries),
            "applied_files": applied_files,
            "deleted_files": deleted_files,
            "blocks_fetched": blocks_fetched,
            "bytes_fetched": bytes_fetched,
            "conflicts_detected": conflicts_detected,
            "files_count": folder.files_count,
        }

    @staticmethod
    def _should_fetch_content(local: FileEntryState | None, remote: FileEntryState) -> bool:
        if local is None:
            return True
        cmp = _compare_vclock(_entry_vclock(local), _entry_vclock(remote))
        if cmp in ("equal", "after"):
            return False
        if cmp == "concurrent":
            return not local.deleted and local.sha256 != remote.sha256
        # cmp == "before"
        return local.deleted or not local.materialized or local.sha256 != remote.sha256 or local.mode != remote.mode

    async def sync_with_peers(
        self, folder_id: str, peers: list[str] | None = None
    ) -> dict[str, Any]:
        """Swarm-sync across multiple peers, distributing block fetches across block owners."""
        if (
            self._peer_fetch_json is None and self._peer_fetch_merkle is None
        ) or self._peer_fetch_block is None:
            raise MeshSyncError(
                "peer transport is not configured",
                status_code=501,
                code="mesh_sync.peer_transport_unavailable",
            )
        folder = self.get_folder(folder_id)
        active_peers = [
            p for p in dict.fromkeys(peers if peers else folder.peers) if p and p != self.node_id
        ]
        if not active_peers:
            raise MeshSyncError("no peers specified for swarm sync", code="mesh_sync.no_peers")

        local_index = self.scan_folder(folder_id)
        root = Path(folder.local_path).resolve()
        blocks_store = self._blocks.setdefault(folder_id, {})

        # Collect entries and block ownership across all peers
        block_owners: dict[str, list[str]] = {}
        candidates_by_path: dict[str, list[tuple[str, str, FileEntryState]]] = {}
        entries_fetched = 0

        for peer in active_peers:
            remote_node, raw_entries = await self._fetch_peer_entries(peer, folder_id, local_index)
            entries_fetched += len(raw_entries)
            for rel, remote_raw in raw_entries.items():
                clean_rel = _validate_rel_path(rel)
                if _is_excluded(clean_rel, folder.excludes):
                    continue
                remote = self._enrich_remote_entry(FileEntryState(**remote_raw))
                if not remote.deleted:
                    for bhash in remote.blocks:
                        owners = block_owners.setdefault(bhash, [])
                        if peer not in owners:
                            owners.append(peer)
                candidates_by_path.setdefault(clean_rel, []).append((peer, remote_node, remote))

        applied_files = 0
        deleted_files = 0
        blocks_fetched = 0
        bytes_fetched = 0
        conflicts_detected = 0
        blocks_per_peer: dict[str, int] = {p: 0 for p in active_peers}

        for clean_rel, peer_entries in candidates_by_path.items():
            # Filter out entries strictly superseded by another peer's entry for the same path
            non_dominated: list[tuple[str, str, FileEntryState]] = []
            for i, item_i in enumerate(peer_entries):
                vc_i = _entry_vclock(item_i[2])
                dominated = False
                for j, item_j in enumerate(peer_entries):
                    if i == j:
                        continue
                    vc_j = _entry_vclock(item_j[2])
                    cmp = _compare_vclock(vc_i, vc_j)
                    if cmp == "before" or (cmp == "equal" and j < i):
                        dominated = True
                        break
                if not dominated:
                    non_dominated.append(item_i)

            for peer, remote_node, remote in non_dominated:
                local = local_index.get(clean_rel)
                assembled: bytes | None = None
                needs_bytes = (
                    not remote.deleted
                    and _should_materialize_entry(folder, remote)
                    and self._should_fetch_content(local, remote)
                )
                if needs_bytes:
                    def _swarm_candidates(idx: int, bhash: str, fallback: str = peer) -> list[str]:
                        owners = list(block_owners.get(bhash) or [fallback])
                        if len(owners) > 1:
                            shift = idx % len(owners)
                            owners = owners[shift:] + owners[:shift]
                        return owners

                    assembled, fetched_cnt, fetched_bytes = await self._fetch_blocks_for_entry(
                        folder_id,
                        blocks_store,
                        remote.blocks,
                        _swarm_candidates,
                        blocks_per_peer=blocks_per_peer,
                    )
                    blocks_fetched += fetched_cnt
                    bytes_fetched += fetched_bytes

                owners_for_entry = list(
                    dict.fromkeys(
                        [p for b in remote.blocks for p in block_owners.get(b, [])] or [peer]
                    )
                )
                app, dlt, cfl = self._apply_remote_entry(
                    folder=folder,
                    root=root,
                    local_index=local_index,
                    clean_rel=clean_rel,
                    remote=remote,
                    remote_node=remote_node,
                    source_peers=owners_for_entry,
                    assembled=assembled,
                )
                applied_files += app
                deleted_files += dlt
                conflicts_detected += cfl

        folder.last_sync_at = self._now()
        folder.files_count = sum(1 for e in local_index.values() if not e.deleted)
        folder.blocks_transferred += blocks_fetched
        folder.bytes_transferred += bytes_fetched
        self._save_state()
        return {
            "ok": True,
            "folder_id": folder_id,
            "peers": active_peers,
            "entries_fetched": entries_fetched,
            "applied_files": applied_files,
            "deleted_files": deleted_files,
            "blocks_fetched": blocks_fetched,
            "bytes_fetched": bytes_fetched,
            "blocks_per_peer": blocks_per_peer,
            "conflicts_detected": conflicts_detected,
            "files_count": folder.files_count,
        }

    async def read_file(self, folder_id: str, rel_path: str, *, hydrate: bool = False) -> bytes:
        """Read a synced file. Non-materialized files stream blocks on demand without local allocation."""
        clean_rel = _validate_rel_path(rel_path)
        folder = self.get_folder(folder_id)
        index = self._indices.setdefault(folder_id, {})
        entry = index.get(clean_rel)
        if entry is None or entry.deleted:
            raise MeshSyncError(
                f"file '{clean_rel}' not found",
                status_code=404,
                code="mesh_sync.file_not_found",
            )

        root = Path(folder.local_path).resolve()
        target = root / clean_rel
        if entry.materialized and target.exists() and target.is_file():
            return target.read_bytes()

        # Public known-hash asset resolution: fetch from public mirrors first with 0 peer block fetches
        public_urls = list(
            dict.fromkeys([*entry.public_urls, *self.public_hashes.lookup(entry.sha256)])
        )
        if (
            self._public_fetch_bytes is not None
            and public_urls
            and (entry.file_class == "public_hash_asset" or bool(self.public_hashes.lookup(entry.sha256)))
        ):
            try:
                public_bytes = await self._public_fetch_bytes(public_urls, entry.sha256)
            except MeshSyncError:
                raise
            except Exception:  # noqa: BLE001
                # Mirror unavailable/transient error -> fall back to mesh peers
                public_bytes = None
            if public_bytes is not None:
                if entry.sha256 and hashlib.sha256(public_bytes).hexdigest() != entry.sha256:
                    raise MeshSyncError(
                        f"public mirror hash mismatch for '{clean_rel}'",
                        status_code=502,
                        code="mesh_sync.public_hash_mismatch",
                    )
                if hydrate:
                    index[clean_rel] = self._write_materialized_file(
                        folder, target, public_bytes, entry
                    )
                    _, _, chunk_map = _chunk_file(target, folder.chunk_size)
                    self._blocks.setdefault(folder_id, {}).update(chunk_map)
                    self._save_state()
                return public_bytes

        if self._peer_fetch_block is None:
            raise MeshSyncError(
                "peer transport is not configured",
                status_code=501,
                code="mesh_sync.peer_transport_unavailable",
            )

        candidates = [
            p
            for p in dict.fromkeys([*entry.source_peers, *folder.peers])
            if p and p != self.node_id
        ]
        if not candidates:
            raise MeshSyncError(
                f"no source peers available for '{clean_rel}'",
                status_code=404,
                code="mesh_sync.no_source_peers",
            )

        blocks_store = self._blocks.setdefault(folder_id, {})
        assembled = bytearray()
        fetched_cnt = 0
        fetched_bytes = 0

        for idx, bhash in enumerate(entry.blocks):
            chunk = blocks_store.get(bhash)
            if chunk is None:
                shift = idx % len(candidates)
                ordered = candidates[shift:] + candidates[:shift]
                last_err: Exception | None = None
                for peer in ordered:
                    try:
                        fetched = await self._peer_fetch_block(peer, folder_id, bhash)
                    except Exception as exc:  # noqa: BLE001
                        last_err = exc
                        continue
                    if hashlib.sha256(fetched).hexdigest() != bhash:
                        raise MeshSyncError(
                            f"block hash mismatch for {bhash}",
                            status_code=502,
                            code="mesh_sync.block_corrupt",
                        )
                    chunk = fetched
                    if hydrate:
                        blocks_store[bhash] = chunk
                        fetched_cnt += 1
                        fetched_bytes += len(chunk)
                    break
                if chunk is None:
                    if isinstance(last_err, MeshSyncError):
                        raise last_err
                    raise MeshSyncError(
                        f"failed to fetch block {bhash}",
                        status_code=502,
                        code="mesh_sync.block_fetch_failed",
                    )
            assembled.extend(chunk)

        content = bytes(assembled)
        if entry.sha256 and hashlib.sha256(content).hexdigest() != entry.sha256:
            raise MeshSyncError(
                f"file hash mismatch for '{clean_rel}'",
                status_code=502,
                code="mesh_sync.file_corrupt",
            )

        if hydrate:
            index[clean_rel] = self._write_materialized_file(folder, target, content, entry)
            folder.blocks_transferred += fetched_cnt
            folder.bytes_transferred += fetched_bytes
            self._save_state()

        return content

    def dehydrate_file(self, folder_id: str, rel_path: str) -> dict[str, Any]:
        """Evict local file bytes and unshared blocks, reverting to a non-materialized placeholder."""
        clean_rel = _validate_rel_path(rel_path)
        folder = self.get_folder(folder_id)
        index = self._indices.setdefault(folder_id, {})
        entry = index.get(clean_rel)
        if entry is None or entry.deleted:
            raise MeshSyncError(
                f"file '{clean_rel}' not found",
                status_code=404,
                code="mesh_sync.file_not_found",
            )

        root = Path(folder.local_path).resolve()
        target = root / clean_rel
        if target.exists() and target.is_file():
            target.unlink()

        referenced: set[str] = set()
        for rp, other in index.items():
            if rp != clean_rel and not other.deleted and other.materialized:
                referenced.update(other.blocks)

        blocks_store = self._blocks.setdefault(folder_id, {})
        evicted_blocks = 0
        for bhash in entry.blocks:
            if bhash not in referenced and bhash in blocks_store:
                blocks_store.pop(bhash, None)
                evicted_blocks += 1

        entry.materialized = False
        entry.mtime_ns = 0
        entry.inode = 0
        if not entry.source_peers:
            entry.source_peers = [
                p
                for p in dict.fromkeys(
                    [
                        *( [entry.origin_node] if entry.origin_node and entry.origin_node != self.node_id else [] ),
                        *folder.peers,
                    ]
                )
                if p and p != self.node_id
            ]
        self._save_state()
        return {
            "ok": True,
            "folder_id": folder_id,
            "rel_path": clean_rel,
            "materialized": False,
            "evicted_blocks": evicted_blocks,
        }


class _CreateSyncFolderRequest(BaseModel):
    folder_id: str = Field(..., min_length=1, max_length=64)
    label: str = Field("", max_length=128)
    local_path: str = Field(..., min_length=1, max_length=4096)
    peers: list[str] = Field(default_factory=list)
    excludes: list[str] | None = None
    chunk_size: int = Field(DEFAULT_CHUNK_SIZE, ge=4096, le=MAX_CHUNK_SIZE)
    preserve_permissions: bool = True
    is_home_sync: bool = False
    materialize_on_sync: bool = True
    semantic_auto_policy: bool = False
    large_ref_threshold: int = Field(DEFAULT_LARGE_REF_THRESHOLD, ge=1)


class _CreateHomeSyncRequest(BaseModel):
    folder_id: str = Field("home", min_length=1, max_length=64)
    home_path: str | None = Field(None, max_length=4096)
    peers: list[str] = Field(default_factory=list)
    extra_excludes: list[str] = Field(default_factory=list)
    materialize_on_sync: bool = True
    semantic_auto_policy: bool = False
    large_ref_threshold: int = Field(DEFAULT_LARGE_REF_THRESHOLD, ge=1)


class _RegisterPublicHashRequest(BaseModel):
    sha256: str = Field(..., min_length=64, max_length=64)
    urls: list[str] = Field(..., min_length=1)
    label: str = Field("", max_length=256)
    size: int = Field(0, ge=0)


class _SyncPeerRequest(BaseModel):
    peer: str = Field(..., min_length=1, max_length=256)


class _SwarmSyncRequest(BaseModel):
    peers: list[str] = Field(default_factory=list)


class _DehydrateRequest(BaseModel):
    path: str = Field(..., min_length=1, max_length=4096)


def _http_err(err: MeshSyncError) -> HTTPException:
    return HTTPException(
        status_code=err.status_code,
        detail={"code": err.code, "message": err.message},
    )


def build_mesh_sync_router(manager: MeshSyncManager) -> APIRouter:
    """Build FastAPI router for zero-cloud P2P Mesh Sync (`/api/v1/mesh-sync/*`)."""
    router = APIRouter(prefix="/api/v1/mesh-sync", tags=["mesh-sync"])

    @router.get("/folders")
    def list_folders() -> dict[str, Any]:
        return {"node_id": manager.node_id, "folders": manager.list_folders()}

    @router.post("/folders", status_code=201)
    def create_folder(payload: _CreateSyncFolderRequest = Body(...)) -> dict[str, Any]:
        try:
            return manager.create_folder(
                folder_id=payload.folder_id,
                label=payload.label,
                local_path=payload.local_path,
                peers=payload.peers,
                excludes=payload.excludes,
                chunk_size=payload.chunk_size,
                preserve_permissions=payload.preserve_permissions,
                is_home_sync=payload.is_home_sync,
                materialize_on_sync=payload.materialize_on_sync,
                semantic_auto_policy=payload.semantic_auto_policy,
                large_ref_threshold=payload.large_ref_threshold,
            ).to_dict()
        except MeshSyncError as err:
            raise _http_err(err) from err

    @router.post("/home", status_code=201)
    def create_home_sync(payload: _CreateHomeSyncRequest = Body(...)) -> dict[str, Any]:
        try:
            return manager.create_home_sync(
                folder_id=payload.folder_id,
                home_path=payload.home_path,
                peers=payload.peers,
                extra_excludes=payload.extra_excludes,
                materialize_on_sync=payload.materialize_on_sync,
                semantic_auto_policy=payload.semantic_auto_policy,
                large_ref_threshold=payload.large_ref_threshold,
            ).to_dict()
        except MeshSyncError as err:
            raise _http_err(err) from err

    @router.delete("/folders/{folder_id}")
    def delete_folder(folder_id: str) -> dict[str, Any]:
        try:
            return manager.delete_folder(folder_id)
        except MeshSyncError as err:
            raise _http_err(err) from err

    @router.post("/folders/{folder_id}/scan")
    def scan_folder(folder_id: str) -> dict[str, Any]:
        try:
            return manager.get_index(folder_id)
        except MeshSyncError as err:
            raise _http_err(err) from err

    @router.get("/folders/{folder_id}/merkle")
    def get_merkle_summary(folder_id: str) -> dict[str, Any]:
        try:
            return manager.get_merkle_summary(folder_id)
        except MeshSyncError as err:
            raise _http_err(err) from err

    @router.get("/folders/{folder_id}/index")
    def get_index(folder_id: str, buckets: list[str] | None = Query(None)) -> dict[str, Any]:
        parsed_buckets: list[str] | None = None
        if buckets is not None:
            parsed_buckets = []
            for item in buckets:
                for part in item.split(","):
                    clean = part.strip()
                    if clean:
                        parsed_buckets.append(clean)
        try:
            return manager.get_index(folder_id, buckets=parsed_buckets)
        except MeshSyncError as err:
            raise _http_err(err) from err

    @router.get("/folders/{folder_id}/blocks/{block_hash}")
    def get_block(folder_id: str, block_hash: str) -> Response:
        try:
            data = manager.get_block(folder_id, block_hash)
            return Response(content=data, media_type="application/octet-stream")
        except MeshSyncError as err:
            raise _http_err(err) from err

    @router.get("/folders/{folder_id}/files")
    async def read_file(
        folder_id: str,
        path: str = Query(..., min_length=1),
        hydrate: bool = Query(False),
    ) -> Response:
        try:
            data = await manager.read_file(folder_id, path, hydrate=hydrate)
            return Response(content=data, media_type="application/octet-stream")
        except MeshSyncError as err:
            raise _http_err(err) from err

    @router.post("/folders/{folder_id}/dehydrate")
    def dehydrate_file(folder_id: str, payload: _DehydrateRequest = Body(...)) -> dict[str, Any]:
        try:
            return manager.dehydrate_file(folder_id, payload.path)
        except MeshSyncError as err:
            raise _http_err(err) from err

    @router.post("/folders/{folder_id}/sync")
    async def sync_with_peer(folder_id: str, payload: _SyncPeerRequest = Body(...)) -> dict[str, Any]:
        try:
            return await manager.sync_with_peer(folder_id, payload.peer)
        except MeshSyncError as err:
            raise _http_err(err) from err

    @router.post("/folders/{folder_id}/swarm")
    async def sync_with_peers(
        folder_id: str,
        payload: _SwarmSyncRequest = Body(default_factory=_SwarmSyncRequest),
    ) -> dict[str, Any]:
        try:
            return await manager.sync_with_peers(folder_id, payload.peers or None)
        except MeshSyncError as err:
            raise _http_err(err) from err

    @router.get("/folders/{folder_id}/conflicts")
    def list_conflicts(folder_id: str) -> dict[str, Any]:
        try:
            return {"folder_id": folder_id, "conflicts": manager.list_conflicts(folder_id)}
        except MeshSyncError as err:
            raise _http_err(err) from err

    @router.post("/public-hashes", status_code=201)
    def register_public_hash(payload: _RegisterPublicHashRequest = Body(...)) -> dict[str, Any]:
        try:
            record = manager.register_public_hash(
                payload.sha256,
                payload.urls,
                label=payload.label,
                size=payload.size,
            )
            return {"ok": True, **record}
        except MeshSyncError as err:
            raise _http_err(err) from err

    @router.get("/public-hashes")
    def list_public_hashes() -> dict[str, Any]:
        entries = manager.list_public_hashes()
        return {"entries": entries, "count": len(entries)}

    return router
