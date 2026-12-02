# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Ozma Storage Index: maintained disk index, system index linking, and WizTree analytics.

Provides:
* ``SystemIndexDetector`` / ``detect_system_indexes()``: detects native OS indexers
  (``plocate``, ``locate``, ``mdfind``, ``es``) and executes bounded, shell-free
  queries via ``asyncio.create_subprocess_exec``.
* ``StorageIndexManager``: maintains a persistent JSON index of registered storage
  roots (rejecting protected OS roots and ``..`` traversal), scans filesystems for
  logical/allocated sizes, extensions, and SHA-256 hashes, supports non-materialized
  virtual entries (``allocated_bytes == 0``), and computes WizTree-style treemaps,
  top-N largest files, extension breakdowns, duplicate reclaimable bytes, and
  unified Ozma + system-index search.
* ``build_storage_index_router(manager)``: FastAPI ``APIRouter`` mounted at
  ``/api/v1/storage/index``.
"""

from __future__ import annotations

import asyncio
import hashlib
import json
import os
import re
import secrets
import shutil
import sys
import time
from dataclasses import asdict, dataclass, field
from pathlib import Path, PurePosixPath
from typing import Any, Awaitable, Callable

from fastapi import APIRouter, Body, HTTPException, Query
from pydantic import BaseModel, Field

ROOT_ID_RE = re.compile(r"^[a-zA-Z0-9][a-zA-Z0-9._-]{0,63}$")

DEFAULT_MAX_HASH_BYTES = 32 * 1024 * 1024  # 32 MiB
DEFAULT_SYSTEM_QUERY_TIMEOUT_SEC = 5.0
DEFAULT_SYSTEM_MAX_STDOUT_BYTES = 512 * 1024  # 512 KiB

SYSTEM_INDEX_TOOLS: tuple[str, ...] = ("plocate", "locate", "mdfind", "es")

# Protected OS system roots that must never be registered or scanned.
# Note: /tmp is intentionally excluded so ephemeral test/scratch directories work.
PROTECTED_SYSTEM_ROOTS: frozenset[str] = frozenset(
    {
        "/",
        "/bin",
        "/boot",
        "/dev",
        "/etc",
        "/lib",
        "/lib64",
        "/opt",
        "/proc",
        "/root",
        "/run",
        "/sbin",
        "/srv",
        "/sys",
        "/usr",
        "/var",
    }
)

SubprocessExecutor = Callable[[list[str], float, int], Awaitable[tuple[int, bytes, bytes]]]


class StorageIndexError(ValueError):
    """Typed storage index error with HTTP status code."""

    def __init__(
        self,
        message: str,
        *,
        status_code: int = 400,
        code: str = "storage_index.invalid",
    ) -> None:
        super().__init__(message)
        self.message = message
        self.status_code = status_code
        self.code = code


@dataclass
class SystemIndexInfo:
    """Availability metadata for a native OS file index tool."""

    name: str
    available: bool
    executable: str | None = None
    platform: str = sys.platform

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


async def _default_subprocess_executor(
    argv: list[str],
    timeout: float,
    max_stdout_bytes: int,
) -> tuple[int, bytes, bytes]:
    """Execute a command without a shell, enforcing timeout and bounded stdout."""
    proc = await asyncio.create_subprocess_exec(
        *argv,
        stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.PIPE,
    )

    async def _communicate_bounded() -> tuple[int, bytes, bytes]:
        assert proc.stdout is not None
        assert proc.stderr is not None
        chunks: list[bytes] = []
        total = 0
        while True:
            chunk = await proc.stdout.read(65536)
            if not chunk:
                break
            remaining = max_stdout_bytes - total
            if remaining > 0:
                chunks.append(chunk[:remaining])
                total += min(len(chunk), remaining)
            if total >= max_stdout_bytes:
                proc.kill()
                break
        stderr_data = await proc.stderr.read(16384)
        returncode = await proc.wait()
        return returncode, b"".join(chunks), stderr_data

    try:
        return await asyncio.wait_for(_communicate_bounded(), timeout=timeout)
    except asyncio.TimeoutError:
        proc.kill()
        await proc.wait()
        raise


class SystemIndexDetector:
    """Detects and queries native OS file indexes (plocate, locate, mdfind, es)."""

    def __init__(
        self,
        *,
        which_fn: Callable[[str], str | None] | None = None,
        executor: SubprocessExecutor | None = None,
        timeout_sec: float = DEFAULT_SYSTEM_QUERY_TIMEOUT_SEC,
        max_stdout_bytes: int = DEFAULT_SYSTEM_MAX_STDOUT_BYTES,
    ) -> None:
        self._which = which_fn or shutil.which
        self._executor = executor or _default_subprocess_executor
        self._timeout_sec = timeout_sec
        self._max_stdout_bytes = max_stdout_bytes

    def detect(self) -> list[dict[str, Any]]:
        """Return availability records for all supported system index tools."""
        results: list[dict[str, Any]] = []
        for tool in SYSTEM_INDEX_TOOLS:
            exe = self._which(tool)
            results.append(
                SystemIndexInfo(
                    name=tool,
                    available=exe is not None,
                    executable=exe,
                    platform=sys.platform,
                ).to_dict()
            )
        return results

    def _build_argv(self, tool: str, executable: str, query: str, limit: int) -> list[str]:
        if tool in ("plocate", "locate"):
            return [executable, "-l", str(limit), "--", query]
        if tool == "mdfind":
            return [executable, query]
        if tool == "es":
            return [executable, "-n", str(limit), query]
        raise StorageIndexError(f"Unsupported system index tool: {tool}", status_code=400)

    def _select_tool(self, preferred_tool: str | None) -> tuple[str, str] | None:
        detected = {item["name"]: item for item in self.detect()}
        if preferred_tool is not None:
            info = detected.get(preferred_tool)
            if info is None:
                raise StorageIndexError(
                    f"Unsupported system index tool: {preferred_tool}",
                    status_code=400,
                )
            if not info["available"] or not info["executable"]:
                return None
            return preferred_tool, str(info["executable"])

        for tool in SYSTEM_INDEX_TOOLS:
            info = detected[tool]
            if info["available"] and info["executable"]:
                return tool, str(info["executable"])
        return None

    async def query(
        self,
        query: str,
        *,
        tool: str | None = None,
        limit: int = 50,
    ) -> list[dict[str, Any]]:
        """Query an available system index with bounded stdout and timeout."""
        clean_query = query.replace("\x00", "").strip()
        if not clean_query or limit <= 0:
            return []

        selected = self._select_tool(tool)
        if selected is None:
            return []
        tool_name, executable = selected
        bounded_limit = max(1, min(limit, 500))
        argv = self._build_argv(tool_name, executable, clean_query, bounded_limit)

        try:
            returncode, stdout_bytes, _stderr = await self._executor(
                argv,
                self._timeout_sec,
                self._max_stdout_bytes,
            )
        except (asyncio.TimeoutError, OSError):
            return []

        if returncode not in (0, 1):  # plocate/locate may return 1 when 0 matches
            return []

        text = stdout_bytes.decode("utf-8", errors="replace")
        hits: list[dict[str, Any]] = []
        for raw_line in text.splitlines():
            path_str = raw_line.strip()
            if not path_str:
                continue
            hits.append(
                {
                    "path": path_str,
                    "name": Path(path_str).name or path_str,
                    "source": f"system:{tool_name}",
                    "tool": tool_name,
                }
            )
            if len(hits) >= bounded_limit:
                break
        return hits


def detect_system_indexes(
    which_fn: Callable[[str], str | None] | None = None,
) -> list[dict[str, Any]]:
    """Convenience function returning availability of native OS indexers."""
    return SystemIndexDetector(which_fn=which_fn).detect()


@dataclass
class IndexedFileEntry:
    """Indexed file metadata stored per registered root."""

    rel_path: str
    name: str
    logical_bytes: int
    allocated_bytes: int
    extension: str
    sha256: str = ""
    materialized: bool = True

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


@dataclass
class IndexedRootState:
    """Persistent state for a single registered storage root."""

    root_id: str
    label: str
    local_path: str
    created_at: float
    last_scanned_at: float | None = None
    file_count: int = 0
    dir_count: int = 0
    logical_bytes: int = 0
    allocated_bytes: int = 0
    virtual_count: int = 0
    files: list[dict[str, Any]] = field(default_factory=list)
    directories: list[str] = field(default_factory=list)

    def summary(self) -> dict[str, Any]:
        return {
            "root_id": self.root_id,
            "label": self.label,
            "local_path": self.local_path,
            "created_at": self.created_at,
            "last_scanned_at": self.last_scanned_at,
            "file_count": self.file_count,
            "dir_count": self.dir_count,
            "logical_bytes": self.logical_bytes,
            "allocated_bytes": self.allocated_bytes,
            "virtual_count": self.virtual_count,
        }


def _validate_local_root_path(raw_path: str) -> Path:
    """Validate that a local root path has no traversal and is not a protected OS root."""
    if not raw_path or not raw_path.strip():
        raise StorageIndexError("local_path is required", code="storage_index.invalid_path")
    if "\x00" in raw_path:
        raise StorageIndexError("local_path contains NUL byte", code="storage_index.invalid_path")

    candidate = Path(raw_path)
    if ".." in candidate.parts:
        raise StorageIndexError(
            "Path traversal ('..') is not allowed in local_path",
            code="storage_index.traversal_denied",
        )

    resolved = candidate.resolve()
    resolved_str = str(resolved)
    if resolved_str in PROTECTED_SYSTEM_ROOTS:
        raise StorageIndexError(
            f"Protected system root cannot be indexed: {resolved_str}",
            status_code=400,
            code="storage_index.protected_root",
        )
    for protected in PROTECTED_SYSTEM_ROOTS:
        if protected == "/":
            continue
        protected_path = Path(protected)
        if resolved == protected_path or resolved.is_relative_to(protected_path):
            raise StorageIndexError(
                f"Path under protected system root cannot be indexed: {resolved_str}",
                status_code=400,
                code="storage_index.protected_root",
            )
    return resolved


def _normalize_rel_path(raw_rel: str) -> str:
    """Normalize a relative POSIX path and reject traversal or absolute paths."""
    if not raw_rel or "\x00" in raw_rel:
        raise StorageIndexError("Invalid relative path", code="storage_index.invalid_path")
    cleaned = raw_rel.replace("\\", "/").lstrip("/")
    posix = PurePosixPath(cleaned)
    if not posix.parts or any(part in ("..", "") for part in posix.parts):
        raise StorageIndexError(
            f"Invalid relative path: {raw_rel}",
            code="storage_index.traversal_denied",
        )
    return posix.as_posix()


def _compute_sha256(file_path: Path) -> str:
    """Compute SHA-256 hex digest for a file."""
    digest = hashlib.sha256()
    with file_path.open("rb") as handle:
        while True:
            chunk = handle.read(65536)
            if not chunk:
                break
            digest.update(chunk)
    return digest.hexdigest()


class StorageIndexManager:
    """Maintains Ozma's persistent storage index and WizTree-style disk analytics."""

    def __init__(
        self,
        *,
        state_path: Path | str | None = None,
        system_detector: SystemIndexDetector | None = None,
        max_hash_bytes: int = DEFAULT_MAX_HASH_BYTES,
    ) -> None:
        self._state_path = Path(state_path) if state_path is not None else None
        self._system_detector = system_detector or SystemIndexDetector()
        self._max_hash_bytes = max_hash_bytes
        self._roots: dict[str, IndexedRootState] = {}
        self._load_state()

    @property
    def system_detector(self) -> SystemIndexDetector:
        return self._system_detector

    def detect_system_indexes(self) -> list[dict[str, Any]]:
        """Return availability metadata for native OS indexers."""
        return self._system_detector.detect()

    def _load_state(self) -> None:
        if self._state_path is None or not self._state_path.exists():
            return
        try:
            raw = json.loads(self._state_path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError):
            return
        roots_raw = raw.get("roots", {})
        if not isinstance(roots_raw, dict):
            return
        for rid, item in roots_raw.items():
            if not isinstance(item, dict):
                continue
            self._roots[rid] = IndexedRootState(
                root_id=str(item.get("root_id", rid)),
                label=str(item.get("label", "")),
                local_path=str(item.get("local_path", "")),
                created_at=float(item.get("created_at", 0.0)),
                last_scanned_at=item.get("last_scanned_at"),
                file_count=int(item.get("file_count", 0)),
                dir_count=int(item.get("dir_count", 0)),
                logical_bytes=int(item.get("logical_bytes", 0)),
                allocated_bytes=int(item.get("allocated_bytes", 0)),
                virtual_count=int(item.get("virtual_count", 0)),
                files=list(item.get("files", [])),
                directories=list(item.get("directories", [])),
            )

    def _save_state(self) -> None:
        if self._state_path is None:
            return
        self._state_path.parent.mkdir(parents=True, exist_ok=True)
        payload = {
            "version": 1,
            "roots": {rid: asdict(root) for rid, root in self._roots.items()},
        }
        tmp_path = self._state_path.with_suffix(f"{self._state_path.suffix}.tmp.{os.getpid()}")
        tmp_path.write_text(json.dumps(payload, indent=2), encoding="utf-8")
        os.replace(tmp_path, self._state_path)

    def _require_root(self, root_id: str) -> IndexedRootState:
        root = self._roots.get(root_id)
        if root is None:
            raise StorageIndexError(
                f"Unknown storage root: {root_id}",
                status_code=404,
                code="storage_index.root_not_found",
            )
        return root

    def register_root(
        self,
        local_path: str,
        *,
        label: str = "",
        root_id: str | None = None,
    ) -> dict[str, Any]:
        """Register a local directory root for indexing."""
        resolved = _validate_local_root_path(local_path)
        if not resolved.exists() or not resolved.is_dir():
            raise StorageIndexError(
                f"Root directory does not exist: {resolved}",
                status_code=400,
                code="storage_index.path_not_dir",
            )

        rid = root_id or f"root-{secrets.token_hex(4)}"
        if not ROOT_ID_RE.match(rid):
            raise StorageIndexError(
                f"Invalid root_id: {rid}",
                status_code=400,
                code="storage_index.invalid_root_id",
            )
        if rid in self._roots:
            raise StorageIndexError(
                f"Root already registered: {rid}",
                status_code=409,
                code="storage_index.root_exists",
            )

        state = IndexedRootState(
            root_id=rid,
            label=label or resolved.name or str(resolved),
            local_path=str(resolved),
            created_at=time.time(),
        )
        self._roots[rid] = state
        self._save_state()
        return state.summary()

    def list_roots(self) -> list[dict[str, Any]]:
        """List all registered storage roots."""
        return [root.summary() for root in self._roots.values()]

    def get_root(self, root_id: str) -> dict[str, Any]:
        """Return summary metadata for a single root."""
        return self._require_root(root_id).summary()

    def remove_root(self, root_id: str) -> dict[str, Any]:
        """Unregister a storage root and delete its index entries."""
        self._require_root(root_id)
        self._roots.pop(root_id)
        self._save_state()
        return {"deleted": True, "root_id": root_id}

    def scan_root(
        self,
        root_id: str,
        *,
        virtual_entries: list[dict[str, Any]] | None = None,
    ) -> dict[str, Any]:
        """Scan a registered root on disk and optionally merge non-materialized virtual entries."""
        root = self._require_root(root_id)
        root_path = Path(root.local_path)
        if not root_path.exists() or not root_path.is_dir():
            raise StorageIndexError(
                f"Root directory missing on disk: {root_path}",
                status_code=400,
                code="storage_index.path_not_dir",
            )

        entries_by_rel: dict[str, IndexedFileEntry] = {}
        dir_set: set[str] = set()

        for current_dir, dirnames, filenames in os.walk(root_path, followlinks=False):
            dirnames.sort()
            filenames.sort()
            current_path = Path(current_dir)
            rel_dir = current_path.relative_to(root_path)
            if rel_dir != Path("."):
                dir_set.add(rel_dir.as_posix())

            for filename in filenames:
                file_path = current_path / filename
                try:
                    st = file_path.stat(follow_symlinks=False)
                except OSError:
                    continue
                if not os.path.isfile(file_path) or file_path.is_symlink():
                    continue
                logical_bytes = int(st.st_size)
                blocks = getattr(st, "st_blocks", None)
                allocated_bytes = int(blocks) * 512 if blocks is not None else logical_bytes

                sha256 = ""
                if 0 < logical_bytes <= self._max_hash_bytes:
                    try:
                        sha256 = _compute_sha256(file_path)
                    except OSError:
                        sha256 = ""

                rel_posix = (rel_dir / filename).as_posix() if rel_dir != Path(".") else filename
                entries_by_rel[rel_posix] = IndexedFileEntry(
                    rel_path=rel_posix,
                    name=filename,
                    logical_bytes=logical_bytes,
                    allocated_bytes=allocated_bytes,
                    extension=Path(filename).suffix.lower(),
                    sha256=sha256,
                    materialized=True,
                )

        virtual_count = 0
        if virtual_entries:
            for item in virtual_entries:
                raw_rel = str(item.get("rel_path") or item.get("path") or "")
                rel_posix = _normalize_rel_path(raw_rel)
                logical_bytes = max(0, int(item.get("logical_bytes", item.get("size", 0))))
                materialized = bool(item.get("materialized", False))
                allocated_bytes = (
                    0
                    if not materialized
                    else max(0, int(item.get("allocated_bytes", logical_bytes)))
                )
                name = PurePosixPath(rel_posix).name
                ext = str(item.get("extension") or PurePosixPath(rel_posix).suffix.lower())
                sha256 = str(item.get("sha256", ""))

                # Register parent directories of virtual entries.
                parent = PurePosixPath(rel_posix).parent
                while parent != PurePosixPath("."):
                    dir_set.add(parent.as_posix())
                    parent = parent.parent

                entries_by_rel[rel_posix] = IndexedFileEntry(
                    rel_path=rel_posix,
                    name=name,
                    logical_bytes=logical_bytes,
                    allocated_bytes=allocated_bytes,
                    extension=ext,
                    sha256=sha256,
                    materialized=materialized,
                )
                if not materialized:
                    virtual_count += 1

        all_entries = sorted(entries_by_rel.values(), key=lambda e: e.rel_path)
        root.files = [e.to_dict() for e in all_entries]
        root.directories = sorted(dir_set)
        root.file_count = len(all_entries)
        root.dir_count = len(root.directories)
        root.logical_bytes = sum(e.logical_bytes for e in all_entries)
        root.allocated_bytes = sum(e.allocated_bytes for e in all_entries)
        root.virtual_count = virtual_count
        root.last_scanned_at = time.time()

        self._save_state()
        return {
            "root_id": root.root_id,
            "local_path": root.local_path,
            "scanned_at": root.last_scanned_at,
            "file_count": root.file_count,
            "dir_count": root.dir_count,
            "logical_bytes": root.logical_bytes,
            "allocated_bytes": root.allocated_bytes,
            "virtual_count": root.virtual_count,
        }

    def get_treemap(self, root_id: str, *, depth: int = 3) -> dict[str, Any]:
        """Return a recursive WizTree-style directory tree sorted descending by logical_bytes."""
        root = self._require_root(root_id)
        max_depth = max(0, depth)

        # Accumulate subtree metrics for every directory path ("" represents root).
        stats: dict[str, dict[str, int]] = {
            "": {"logical_bytes": 0, "allocated_bytes": 0, "file_count": 0, "dir_count": 0}
        }
        children_map: dict[str, set[str]] = {"": set()}

        def _ensure_dir(dir_path: str) -> None:
            if dir_path in stats:
                return
            stats[dir_path] = {
                "logical_bytes": 0,
                "allocated_bytes": 0,
                "file_count": 0,
                "dir_count": 0,
            }
            children_map.setdefault(dir_path, set())
            parent = PurePosixPath(dir_path).parent
            parent_str = "" if parent == PurePosixPath(".") else parent.as_posix()
            _ensure_dir(parent_str)
            children_map[parent_str].add(dir_path)

        for d in root.directories:
            _ensure_dir(d)

        # Count descendant directories for each ancestor directory.
        for d in list(stats.keys()):
            if d == "":
                continue
            parent = PurePosixPath(d).parent
            while True:
                p_str = "" if parent == PurePosixPath(".") else parent.as_posix()
                stats[p_str]["dir_count"] += 1
                if p_str == "":
                    break
                parent = parent.parent

        for entry in root.files:
            logical = int(entry.get("logical_bytes", 0))
            allocated = int(entry.get("allocated_bytes", 0))
            rel = str(entry["rel_path"])
            parent = PurePosixPath(rel).parent
            while True:
                p_str = "" if parent == PurePosixPath(".") else parent.as_posix()
                _ensure_dir(p_str)
                stats[p_str]["logical_bytes"] += logical
                stats[p_str]["allocated_bytes"] += allocated
                stats[p_str]["file_count"] += 1
                if p_str == "":
                    break
                parent = parent.parent

        root_logical = stats[""]["logical_bytes"]

        def _build_node(dir_path: str, current_depth: int) -> dict[str, Any]:
            s = stats[dir_path]
            pct = round((s["logical_bytes"] / root_logical) * 100.0, 2) if root_logical > 0 else 0.0
            child_nodes: list[dict[str, Any]] = []
            if current_depth < max_depth:
                for child_path in children_map.get(dir_path, set()):
                    child_nodes.append(_build_node(child_path, current_depth + 1))
                child_nodes.sort(key=lambda n: (-n["logical_bytes"], n["path"]))

            name = root.label if dir_path == "" else PurePosixPath(dir_path).name
            return {
                "name": name,
                "path": dir_path,
                "logical_bytes": s["logical_bytes"],
                "allocated_bytes": s["allocated_bytes"],
                "file_count": s["file_count"],
                "dir_count": s["dir_count"],
                "percent_of_root": pct,
                "children": child_nodes,
            }

        return _build_node("", 0)

    def get_top_files(self, root_id: str, *, limit: int = 50) -> list[dict[str, Any]]:
        """Return the largest files in the root sorted descending by logical_bytes."""
        root = self._require_root(root_id)
        bounded = max(1, min(limit, 500))
        root_logical = root.logical_bytes

        sorted_files = sorted(
            root.files,
            key=lambda f: (-int(f.get("logical_bytes", 0)), str(f.get("rel_path", ""))),
        )[:bounded]

        result: list[dict[str, Any]] = []
        for f in sorted_files:
            logical = int(f.get("logical_bytes", 0))
            pct = round((logical / root_logical) * 100.0, 2) if root_logical > 0 else 0.0
            result.append(
                {
                    "rel_path": f["rel_path"],
                    "name": f["name"],
                    "logical_bytes": logical,
                    "allocated_bytes": int(f.get("allocated_bytes", 0)),
                    "extension": f.get("extension", ""),
                    "materialized": bool(f.get("materialized", True)),
                    "sha256": f.get("sha256", ""),
                    "percent_of_root": pct,
                }
            )
        return result

    def get_extensions(self, root_id: str) -> list[dict[str, Any]]:
        """Return per-extension byte and file-count breakdown sorted descending by logical_bytes."""
        root = self._require_root(root_id)
        buckets: dict[str, dict[str, int]] = {}
        total_logical = root.logical_bytes

        for f in root.files:
            ext = str(f.get("extension", ""))
            bucket = buckets.setdefault(
                ext,
                {"file_count": 0, "logical_bytes": 0, "allocated_bytes": 0},
            )
            bucket["file_count"] += 1
            bucket["logical_bytes"] += int(f.get("logical_bytes", 0))
            bucket["allocated_bytes"] += int(f.get("allocated_bytes", 0))

        items: list[dict[str, Any]] = []
        for ext, b in buckets.items():
            pct = round((b["logical_bytes"] / total_logical) * 100.0, 2) if total_logical > 0 else 0.0
            items.append(
                {
                    "extension": ext,
                    "file_count": b["file_count"],
                    "logical_bytes": b["logical_bytes"],
                    "allocated_bytes": b["allocated_bytes"],
                    "percent": pct,
                }
            )
        items.sort(key=lambda x: (-x["logical_bytes"], x["extension"]))
        return items

    def get_duplicates(self, root_id: str) -> list[dict[str, Any]]:
        """Return duplicate file groups sharing SHA-256 and size with reclaimable_bytes."""
        root = self._require_root(root_id)
        groups: dict[tuple[str, int], list[str]] = {}

        for f in root.files:
            sha = str(f.get("sha256", ""))
            size = int(f.get("logical_bytes", 0))
            if not sha or size <= 0:
                continue
            groups.setdefault((sha, size), []).append(str(f["rel_path"]))

        duplicates: list[dict[str, Any]] = []
        for (sha, size), paths in groups.items():
            if len(paths) < 2:
                continue
            sorted_paths = sorted(paths)
            reclaimable = size * (len(sorted_paths) - 1)
            duplicates.append(
                {
                    "sha256": sha,
                    "size": size,
                    "count": len(sorted_paths),
                    "paths": sorted_paths,
                    "reclaimable_bytes": reclaimable,
                }
            )
        duplicates.sort(key=lambda d: (-d["reclaimable_bytes"], d["sha256"]))
        return duplicates

    async def search(
        self,
        query: str,
        *,
        root_id: str | None = None,
        include_system: bool = False,
        limit: int = 50,
    ) -> dict[str, Any]:
        """Search Ozma's maintained index and optionally merge linked system index hits."""
        clean_query = query.strip()
        if not clean_query:
            raise StorageIndexError("Search query must not be empty", code="storage_index.empty_query")
        if root_id is not None:
            self._require_root(root_id)

        bounded = max(1, min(limit, 500))
        needle = clean_query.lower()

        target_roots = (
            [self._roots[root_id]] if root_id is not None else list(self._roots.values())
        )

        ozma_hits: list[dict[str, Any]] = []
        seen_paths: set[str] = set()
        for root in target_roots:
            for f in root.files:
                rel = str(f["rel_path"])
                name = str(f["name"])
                if needle in rel.lower() or needle in name.lower():
                    full_path = str(Path(root.local_path) / rel)
                    seen_paths.add(full_path)
                    ozma_hits.append(
                        {
                            "root_id": root.root_id,
                            "rel_path": rel,
                            "path": full_path,
                            "name": name,
                            "logical_bytes": int(f.get("logical_bytes", 0)),
                            "allocated_bytes": int(f.get("allocated_bytes", 0)),
                            "extension": f.get("extension", ""),
                            "materialized": bool(f.get("materialized", True)),
                            "source": "ozma",
                        }
                    )
                    if len(ozma_hits) >= bounded:
                        break
            if len(ozma_hits) >= bounded:
                break

        system_hits: list[dict[str, Any]] = []
        if include_system:
            raw_sys = await self._system_detector.query(clean_query, limit=bounded)
            for hit in raw_sys:
                hit_path = str(hit.get("path", ""))
                if hit_path in seen_paths:
                    continue
                seen_paths.add(hit_path)
                system_hits.append(hit)

        combined = (ozma_hits + system_hits)[:bounded]
        return {
            "query": clean_query,
            "ozma_count": len(ozma_hits),
            "system_count": len(system_hits),
            "total": len(combined),
            "results": combined,
        }


class RegisterRootRequest(BaseModel):
    local_path: str
    label: str = ""
    root_id: str | None = None


class ScanRootRequest(BaseModel):
    virtual_entries: list[dict[str, Any]] = Field(default_factory=list)


def _raise_http(exc: StorageIndexError) -> None:
    raise HTTPException(
        status_code=exc.status_code,
        detail={"code": exc.code, "message": exc.message},
    ) from exc


def build_storage_index_router(manager: StorageIndexManager) -> APIRouter:
    """Build FastAPI router for ``/api/v1/storage/index/*`` endpoints."""
    router = APIRouter(prefix="/api/v1/storage/index", tags=["storage-index"])

    @router.get("/system-indexes")
    async def get_system_indexes() -> dict[str, Any]:
        return {"indexes": manager.detect_system_indexes()}

    @router.get("/roots")
    async def list_roots() -> dict[str, Any]:
        return {"roots": manager.list_roots()}

    @router.post("/roots", status_code=201)
    async def register_root(req: RegisterRootRequest) -> dict[str, Any]:
        try:
            return manager.register_root(
                req.local_path,
                label=req.label,
                root_id=req.root_id,
            )
        except StorageIndexError as exc:
            _raise_http(exc)

    @router.delete("/roots/{root_id}")
    async def delete_root(root_id: str) -> dict[str, Any]:
        try:
            return manager.remove_root(root_id)
        except StorageIndexError as exc:
            _raise_http(exc)

    @router.post("/roots/{root_id}/scan")
    async def scan_root(
        root_id: str,
        req: ScanRootRequest | None = Body(default=None),
    ) -> dict[str, Any]:
        try:
            virtual = req.virtual_entries if req is not None else None
            return manager.scan_root(root_id, virtual_entries=virtual or None)
        except StorageIndexError as exc:
            _raise_http(exc)

    @router.get("/roots/{root_id}/treemap")
    async def get_treemap(
        root_id: str,
        depth: int = Query(default=3, ge=0, le=20),
    ) -> dict[str, Any]:
        try:
            return manager.get_treemap(root_id, depth=depth)
        except StorageIndexError as exc:
            _raise_http(exc)

    @router.get("/roots/{root_id}/top-files")
    async def get_top_files(
        root_id: str,
        limit: int = Query(default=50, ge=1, le=500),
    ) -> dict[str, Any]:
        try:
            files = manager.get_top_files(root_id, limit=limit)
            return {"root_id": root_id, "files": files}
        except StorageIndexError as exc:
            _raise_http(exc)

    @router.get("/roots/{root_id}/extensions")
    async def get_extensions(root_id: str) -> dict[str, Any]:
        try:
            extensions = manager.get_extensions(root_id)
            return {"root_id": root_id, "extensions": extensions}
        except StorageIndexError as exc:
            _raise_http(exc)

    @router.get("/roots/{root_id}/duplicates")
    async def get_duplicates(root_id: str) -> dict[str, Any]:
        try:
            duplicates = manager.get_duplicates(root_id)
            return {"root_id": root_id, "duplicates": duplicates}
        except StorageIndexError as exc:
            _raise_http(exc)

    @router.get("/search")
    async def search_index(
        q: str | None = Query(default=None),
        query: str | None = Query(default=None),
        root_id: str | None = Query(default=None),
        include_system: bool = Query(default=False),
        limit: int = Query(default=50, ge=1, le=500),
    ) -> dict[str, Any]:
        term = q if q is not None else (query or "")
        try:
            return await manager.search(
                term,
                root_id=root_id,
                include_system=include_system,
                limit=limit,
            )
        except StorageIndexError as exc:
            _raise_http(exc)

    return router
