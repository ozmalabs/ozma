# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Ozma Mesh Sync: zero-cloud, block-delta peer-to-peer file & home-dir sync.

Designed as an Ozma-native replacement for Syncthing:
* Zero cloud required — peers sync directly over Ozma Mesh / LAN HTTP(S).
* Content-addressed chunking (SHA-256 blocks) so edits only transfer changed blocks.
* Versioned file state + deletion tombstones (deletes propagate cleanly).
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

from fastapi import APIRouter, Body, HTTPException, Response
from pydantic import BaseModel, Field

FOLDER_ID_RE = re.compile(r"^[a-z0-9][a-z0-9._-]{0,63}$")
BLOCK_HASH_RE = re.compile(r"^[0-9a-f]{64}$")

DEFAULT_CHUNK_SIZE = 256 * 1024  # 256 KiB
MAX_CHUNK_SIZE = 4 * 1024 * 1024
MAX_FILE_SIZE_BYTES = 128 * 1024 * 1024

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
    mode: int = 0o644
    sha256: str = ""
    blocks: list[str] = field(default_factory=list)

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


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
    enabled: bool = True
    created_at: float = field(default_factory=time.time)
    last_sync_at: float | None = None
    files_count: int = 0
    blocks_transferred: int = 0
    bytes_transferred: int = 0

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


PeerFetchJsonFn = Callable[[str, str], Awaitable[dict[str, Any]]]
PeerFetchBlockFn = Callable[[str, str, str], Awaitable[bytes]]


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


def _chunk_file(path: Path, chunk_size: int) -> tuple[str, list[str], dict[str, bytes]]:
    full_hash = hashlib.sha256()
    blocks: list[str] = []
    block_bytes: dict[str, bytes] = {}
    with path.open("rb") as fh:
        while True:
            chunk = fh.read(chunk_size)
            if not chunk:
                break
            full_hash.update(chunk)
            bhash = hashlib.sha256(chunk).hexdigest()
            blocks.append(bhash)
            block_bytes[bhash] = chunk
    return full_hash.hexdigest(), blocks, block_bytes


class MeshSyncManager:
    """Zero-cloud block-delta peer-to-peer folder & home-directory sync engine."""

    def __init__(
        self,
        *,
        node_id: str = "local-node",
        state_path: str | Path | None = None,
        peer_fetch_json: PeerFetchJsonFn | None = None,
        peer_fetch_block: PeerFetchBlockFn | None = None,
        now_fn: Callable[[], float] = time.time,
    ) -> None:
        self.node_id = node_id
        self._state_path = Path(state_path) if state_path is not None else None
        self._peer_fetch_json = peer_fetch_json
        self._peer_fetch_block = peer_fetch_block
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
            sha256, file_blocks, chunk_map = _chunk_file(path, folder.chunk_size)
            blocks_store.update(chunk_map)
            mode = stat.st_mode & 0o777
            prev = index.get(rel)
            if prev is None:
                index[rel] = FileEntryState(
                    rel_path=rel,
                    deleted=False,
                    version=1,
                    origin_node=self.node_id,
                    size=stat.st_size,
                    mtime=stat.st_mtime,
                    mode=mode,
                    sha256=sha256,
                    blocks=file_blocks,
                )
            elif prev.deleted or prev.sha256 != sha256 or prev.mode != mode:
                index[rel] = FileEntryState(
                    rel_path=rel,
                    deleted=False,
                    version=prev.version + 1,
                    origin_node=self.node_id,
                    size=stat.st_size,
                    mtime=stat.st_mtime,
                    mode=mode,
                    sha256=sha256,
                    blocks=file_blocks,
                )

        # Record deletion tombstones for files previously tracked and now absent
        for rel, prev in list(index.items()):
            if rel not in seen and not prev.deleted:
                index[rel] = FileEntryState(
                    rel_path=rel,
                    deleted=True,
                    version=prev.version + 1,
                    origin_node=self.node_id,
                    size=0,
                    mtime=now,
                    mode=prev.mode,
                    sha256="",
                    blocks=[],
                )

        folder.files_count = sum(1 for e in index.values() if not e.deleted)
        self._save_state()
        return index

    def get_index(self, folder_id: str) -> dict[str, Any]:
        self.get_folder(folder_id)
        index = self.scan_folder(folder_id)
        return {
            "folder_id": folder_id,
            "node_id": self.node_id,
            "entries": {rp: e.to_dict() for rp, e in index.items()},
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

    async def sync_with_peer(self, folder_id: str, peer: str) -> dict[str, Any]:
        if self._peer_fetch_json is None or self._peer_fetch_block is None:
            raise MeshSyncError(
                "peer transport is not configured",
                status_code=501,
                code="mesh_sync.peer_transport_unavailable",
            )
        folder = self.get_folder(folder_id)
        local_index = self.scan_folder(folder_id)
        remote_payload = await self._peer_fetch_json(peer, folder_id)
        remote_node = str(remote_payload.get("node_id") or peer)
        raw_entries = remote_payload.get("entries", {})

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
            remote = FileEntryState(**remote_raw)
            local = local_index.get(clean_rel)

            if remote.deleted:
                if local is not None and not local.deleted and remote.version > local.version:
                    target = root / clean_rel
                    if target.exists() and target.is_file():
                        target.unlink()
                    local_index[clean_rel] = remote
                    deleted_files += 1
                elif local is None:
                    local_index[clean_rel] = remote
                continue

            if local is not None and not local.deleted and local.sha256 == remote.sha256:
                continue

            # Concurrent modification conflict: same version from different origin or unmerged edit
            is_conflict = (
                local is not None
                and not local.deleted
                and local.origin_node != remote.origin_node
                and local.version >= remote.version
                and local.sha256 != remote.sha256
            )

            assembled = bytearray()
            for bhash in remote.blocks:
                chunk = blocks_store.get(bhash)
                if chunk is None:
                    chunk = await self._peer_fetch_block(peer, folder_id, bhash)
                    if hashlib.sha256(chunk).hexdigest() != bhash:
                        raise MeshSyncError(
                            f"block hash mismatch for {bhash}",
                            status_code=502,
                            code="mesh_sync.block_corrupt",
                        )
                    blocks_store[bhash] = chunk
                    blocks_fetched += 1
                    bytes_fetched += len(chunk)
                assembled.extend(chunk)

            if is_conflict:
                stem = Path(clean_rel).stem
                suffix = Path(clean_rel).suffix
                conflict_name = f"{stem}.ozma-conflict-{remote_node}-{int(self._now())}{suffix}"
                conflict_rel = str(Path(clean_rel).with_name(conflict_name)).replace("\\", "/")
                conflict_target = root / conflict_rel
                conflict_target.parent.mkdir(parents=True, exist_ok=True)
                conflict_target.write_bytes(bytes(assembled))
                self._conflicts.setdefault(folder_id, []).append(
                    MeshSyncConflict(
                        conflict_id=f"cfl_{secrets.token_hex(6)}",
                        folder_id=folder_id,
                        rel_path=clean_rel,
                        conflict_copy_path=conflict_rel,
                        local_origin=local.origin_node,
                        remote_origin=remote_node,
                        detected_at=self._now(),
                    )
                )
                conflicts_detected += 1
                continue

            if local is None or local.deleted or remote.version > local.version:
                target = root / clean_rel
                target.parent.mkdir(parents=True, exist_ok=True)
                tmp = target.with_name(f".{target.name}.{secrets.token_hex(4)}.tmp")
                tmp.write_bytes(bytes(assembled))
                if folder.preserve_permissions and remote.mode:
                    os.chmod(tmp, remote.mode)
                tmp.replace(target)
                local_index[clean_rel] = remote
                applied_files += 1

        folder.last_sync_at = self._now()
        folder.files_count = sum(1 for e in local_index.values() if not e.deleted)
        folder.blocks_transferred += blocks_fetched
        folder.bytes_transferred += bytes_fetched
        self._save_state()
        return {
            "ok": True,
            "folder_id": folder_id,
            "peer": peer,
            "applied_files": applied_files,
            "deleted_files": deleted_files,
            "blocks_fetched": blocks_fetched,
            "bytes_fetched": bytes_fetched,
            "conflicts_detected": conflicts_detected,
            "files_count": folder.files_count,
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


class _CreateHomeSyncRequest(BaseModel):
    folder_id: str = Field("home", min_length=1, max_length=64)
    home_path: str | None = Field(None, max_length=4096)
    peers: list[str] = Field(default_factory=list)
    extra_excludes: list[str] = Field(default_factory=list)


class _SyncPeerRequest(BaseModel):
    peer: str = Field(..., min_length=1, max_length=256)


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

    @router.get("/folders/{folder_id}/index")
    def get_index(folder_id: str) -> dict[str, Any]:
        try:
            return manager.get_index(folder_id)
        except MeshSyncError as err:
            raise _http_err(err) from err

    @router.get("/folders/{folder_id}/blocks/{block_hash}")
    def get_block(folder_id: str, block_hash: str) -> Response:
        try:
            data = manager.get_block(folder_id, block_hash)
            return Response(content=data, media_type="application/octet-stream")
        except MeshSyncError as err:
            raise _http_err(err) from err

    @router.post("/folders/{folder_id}/sync")
    async def sync_with_peer(folder_id: str, payload: _SyncPeerRequest = Body(...)) -> dict[str, Any]:
        try:
            return await manager.sync_with_peer(folder_id, payload.peer)
        except MeshSyncError as err:
            raise _http_err(err) from err

    @router.get("/folders/{folder_id}/conflicts")
    def list_conflicts(folder_id: str) -> dict[str, Any]:
        try:
            return {"folder_id": folder_id, "conflicts": manager.list_conflicts(folder_id)}
        except MeshSyncError as err:
            raise _http_err(err) from err

    return router
