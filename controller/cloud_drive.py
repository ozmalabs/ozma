# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Ozma Cloud Drive: mesh, local, and rclone-backed file sync and drive API.

Replaces Syncthing / OneDrive / Dropbox / Google Drive workflows with:
* Versioned drive configurations (`mesh`, `rclone`, `local`) persisted in JSON.
* Safe path resolution (denies system roots, `..` traversal, and symlink escapes).
* Bounded `rclone` subprocess execution (`create_subprocess_exec`, no shell)
  for OneDrive, Google Drive, Dropbox, S3, B2, and WebDAV remotes.
* Mesh manifest reconciliation & conflict tracking/resolution.
* File upload, download, directory listing, deletion, and scoped share links.
"""

from __future__ import annotations

import asyncio
import hashlib
import json
import re
import secrets
import time
from dataclasses import asdict, dataclass, field
from pathlib import Path, PurePosixPath
from typing import Any, Awaitable, Callable

from fastapi import APIRouter, Body, HTTPException, Query, Request, Response
from pydantic import BaseModel, Field

DRIVE_ID_RE = re.compile(r"^[a-z0-9][a-z0-9._-]{0,63}$")
REMOTE_SPEC_RE = re.compile(r"^[a-zA-Z0-9._-]+:[a-zA-Z0-9._/@ -]*$")
VALID_DRIVE_KINDS = frozenset({"mesh", "rclone", "local", "ozma_connect"})
VALID_SYNC_MODES = frozenset({"bidirectional", "upload", "download", "mount"})
VALID_CONFLICT_POLICIES = frozenset({"keep_both", "prefer_local", "prefer_remote"})

MAX_FILE_UPLOAD_BYTES = 32 * 1024 * 1024
MAX_RCLONE_OUTPUT_BYTES = 256 * 1024
MAX_LIST_ENTRIES = 1000
DEFAULT_SHARE_TTL_SECONDS = 3600
MAX_SHARE_TTL_SECONDS = 7 * 24 * 3600

DENIED_ROOTS = frozenset(
    {
        "/",
        "/home",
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


class CloudDriveError(ValueError):
    """Typed Cloud Drive error with HTTP status code."""

    def __init__(self, message: str, *, status_code: int = 400, code: str = "cloud_drive.invalid"):
        super().__init__(message)
        self.message = message
        self.status_code = status_code
        self.code = code


@dataclass
class CloudDriveConfig:
    drive_id: str
    name: str
    kind: str  # "mesh" | "rclone" | "local"
    local_path: str
    remote: str = ""
    sync_mode: str = "bidirectional"
    conflict_policy: str = "keep_both"
    interval_seconds: int = 300
    peers: list[str] = field(default_factory=list)
    ignore_patterns: list[str] = field(default_factory=lambda: [".git/**", "*.tmp"])
    enabled: bool = True
    created_at: float = field(default_factory=time.time)
    last_sync_at: float | None = None
    last_status: str = "idle"
    last_error: str | None = None
    files_synced: int = 0
    bytes_transferred: int = 0

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


@dataclass
class DriveConflict:
    conflict_id: str
    drive_id: str
    rel_path: str
    reason: str
    detected_at: float
    resolved: bool = False
    resolution: str | None = None

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


@dataclass
class DriveShareToken:
    token: str
    drive_id: str
    rel_path: str
    created_at: float
    expires_at: float

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


def _sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def _validate_local_root(raw_path: str) -> Path:
    text = (raw_path or "").strip()
    if not text or "\x00" in text:
        raise CloudDriveError("local_path must be a non-empty path", code="cloud_drive.invalid_path")
    p = Path(text).expanduser()
    if not p.is_absolute():
        raise CloudDriveError("local_path must be absolute", code="cloud_drive.invalid_path")
    if any(part == ".." for part in p.parts):
        raise CloudDriveError("local_path must not contain '..'", code="cloud_drive.invalid_path")
    resolved = p.resolve()
    if str(resolved) in DENIED_ROOTS:
        raise CloudDriveError(
            f"local_path '{resolved}' is a protected system root",
            code="cloud_drive.denied_root",
        )
    return resolved


def _validate_rel_path(rel_path: str, *, allow_empty: bool = False) -> str:
    raw = (rel_path or "").strip().lstrip("/")
    if not raw:
        if allow_empty:
            return ""
        raise CloudDriveError("path must not be empty", code="cloud_drive.invalid_path")
    if "\x00" in raw or "\\" in raw:
        raise CloudDriveError("invalid characters in path", code="cloud_drive.invalid_path")
    posix = PurePosixPath(raw)
    if posix.is_absolute() or any(part in ("..", "") for part in posix.parts):
        raise CloudDriveError("path traversal is not allowed", code="cloud_drive.invalid_path")
    return str(posix)


def _resolve_within_drive(drive_root: Path, rel_path: str, *, allow_empty: bool = False) -> Path:
    clean = _validate_rel_path(rel_path, allow_empty=allow_empty)
    root_resolved = drive_root.resolve()
    target = (root_resolved / clean) if clean else root_resolved
    for parent in [target, *target.parents]:
        if parent == root_resolved:
            break
        if parent.exists() and parent.is_symlink():
            raise CloudDriveError(
                "symlink traversal outside drive root is forbidden",
                status_code=403,
                code="cloud_drive.symlink_forbidden",
            )
    resolved_target = target.resolve() if target.exists() else target.parent.resolve() / target.name
    try:
        resolved_target.relative_to(root_resolved)
    except ValueError as exc:
        raise CloudDriveError(
            "resolved path escapes drive root",
            status_code=403,
            code="cloud_drive.path_escape",
        ) from exc
    return target


async def _default_exec_rclone(args: list[str], timeout_s: float = 120.0) -> tuple[int, str, str]:
    proc = await asyncio.create_subprocess_exec(
        "rclone",
        *args,
        stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.PIPE,
    )
    try:
        stdout_b, stderr_b = await asyncio.wait_for(proc.communicate(), timeout=timeout_s)
    except asyncio.TimeoutError:
        proc.kill()
        await proc.wait()
        return 124, "", "rclone timed out"
    stdout = stdout_b[:MAX_RCLONE_OUTPUT_BYTES].decode("utf-8", errors="replace")
    stderr = stderr_b[:MAX_RCLONE_OUTPUT_BYTES].decode("utf-8", errors="replace")
    return proc.returncode or 0, stdout, stderr


ExecRcloneFn = Callable[[list[str]], Awaitable[tuple[int, str, str]]]


class CloudDriveManager:
    """Manages Ozma Cloud Drive shares, sync execution, conflicts, and share links."""

    def __init__(
        self,
        *,
        state_path: str | Path | None = None,
        exec_rclone: ExecRcloneFn | None = None,
        connect_client: Any | None = None,
        now_fn: Callable[[], float] = time.time,
    ) -> None:
        self._state_path = Path(state_path) if state_path is not None else None
        self._exec_rclone: ExecRcloneFn = exec_rclone or _default_exec_rclone
        self._connect_client = connect_client
        self._now = now_fn
        self._drives: dict[str, CloudDriveConfig] = {}
        self._conflicts: dict[str, list[DriveConflict]] = {}
        self._shares: dict[str, DriveShareToken] = {}
        self._mesh_manifests: dict[str, dict[str, str]] = {}
        if self._state_path is not None and self._state_path.exists():
            self._load_state()

    def _save_state(self) -> None:
        if self._state_path is None:
            return
        self._state_path.parent.mkdir(parents=True, exist_ok=True)
        payload = {
            "drives": {k: v.to_dict() for k, v in self._drives.items()},
            "conflicts": {k: [c.to_dict() for c in items] for k, items in self._conflicts.items()},
            "shares": {k: s.to_dict() for k, s in self._shares.items()},
        }
        tmp = self._state_path.with_suffix(".tmp")
        tmp.write_text(json.dumps(payload, indent=2), encoding="utf-8")
        tmp.replace(self._state_path)

    def _load_state(self) -> None:
        assert self._state_path is not None
        raw = json.loads(self._state_path.read_text(encoding="utf-8"))
        for drive_id, d in raw.get("drives", {}).items():
            self._drives[drive_id] = CloudDriveConfig(**d)
        for drive_id, items in raw.get("conflicts", {}).items():
            self._conflicts[drive_id] = [DriveConflict(**c) for c in items]
        for token, s in raw.get("shares", {}).items():
            self._shares[token] = DriveShareToken(**s)

    def list_drives(self) -> list[dict[str, Any]]:
        return [drive.to_dict() for drive in self._drives.values()]

    def get_drive(self, drive_id: str) -> CloudDriveConfig:
        drive = self._drives.get(drive_id)
        if drive is None:
            raise CloudDriveError(
                f"drive '{drive_id}' not found",
                status_code=404,
                code="cloud_drive.not_found",
            )
        return drive

    def create_drive(
        self,
        *,
        drive_id: str,
        name: str,
        kind: str,
        local_path: str,
        remote: str = "",
        sync_mode: str = "bidirectional",
        conflict_policy: str = "keep_both",
        interval_seconds: int = 300,
        peers: list[str] | None = None,
        ignore_patterns: list[str] | None = None,
    ) -> CloudDriveConfig:
        if not DRIVE_ID_RE.fullmatch(drive_id or ""):
            raise CloudDriveError("invalid drive_id", code="cloud_drive.invalid_id")
        if drive_id in self._drives:
            raise CloudDriveError(
                f"drive '{drive_id}' already exists",
                status_code=409,
                code="cloud_drive.already_exists",
            )
        if kind not in VALID_DRIVE_KINDS:
            raise CloudDriveError(f"unsupported drive kind '{kind}'", code="cloud_drive.invalid_kind")
        if sync_mode not in VALID_SYNC_MODES:
            raise CloudDriveError(
                f"unsupported sync_mode '{sync_mode}'",
                code="cloud_drive.invalid_sync_mode",
            )
        if conflict_policy not in VALID_CONFLICT_POLICIES:
            raise CloudDriveError(
                f"unsupported conflict_policy '{conflict_policy}'",
                code="cloud_drive.invalid_conflict_policy",
            )
        root = _validate_local_root(local_path)
        remote_clean = (remote or "").strip()
        if kind == "rclone":
            if not remote_clean or not REMOTE_SPEC_RE.fullmatch(remote_clean):
                raise CloudDriveError(
                    "rclone drives require a valid remote like 'onedrive:OzmaSync'",
                    code="cloud_drive.invalid_remote",
                )
        root.mkdir(parents=True, exist_ok=True)
        cfg = CloudDriveConfig(
            drive_id=drive_id,
            name=(name or drive_id).strip(),
            kind=kind,
            local_path=str(root),
            remote=remote_clean,
            sync_mode=sync_mode,
            conflict_policy=conflict_policy,
            interval_seconds=max(10, int(interval_seconds)),
            peers=list(peers or []),
            ignore_patterns=list(ignore_patterns) if ignore_patterns is not None else [".git/**", "*.tmp"],
            created_at=self._now(),
        )
        self._drives[drive_id] = cfg
        self._conflicts.setdefault(drive_id, [])
        self._save_state()
        return cfg

    def delete_drive(self, drive_id: str) -> dict[str, Any]:
        drive = self.get_drive(drive_id)
        self._drives.pop(drive_id, None)
        self._conflicts.pop(drive_id, None)
        self._mesh_manifests.pop(drive_id, None)
        for token in [t for t, s in self._shares.items() if s.drive_id == drive_id]:
            self._shares.pop(token, None)
        self._save_state()
        return {"ok": True, "deleted": drive.drive_id}

    def list_files(self, drive_id: str, rel_path: str = "") -> dict[str, Any]:
        drive = self.get_drive(drive_id)
        target = _resolve_within_drive(Path(drive.local_path), rel_path, allow_empty=True)
        if not target.exists():
            raise CloudDriveError("directory not found", status_code=404, code="cloud_drive.path_not_found")
        if not target.is_dir():
            raise CloudDriveError("target path is not a directory", code="cloud_drive.not_a_directory")
        entries: list[dict[str, Any]] = []
        root_resolved = Path(drive.local_path).resolve()
        for child in sorted(target.iterdir(), key=lambda p: (not p.is_dir(), p.name))[:MAX_LIST_ENTRIES]:
            if child.is_symlink():
                continue
            stat = child.stat()
            rel = str(child.resolve().relative_to(root_resolved)).replace("\\", "/")
            item: dict[str, Any] = {
                "name": child.name,
                "path": rel,
                "is_dir": child.is_dir(),
                "size": 0 if child.is_dir() else stat.st_size,
                "mtime": stat.st_mtime,
            }
            if child.is_file() and stat.st_size <= MAX_FILE_UPLOAD_BYTES:
                item["sha256"] = _sha256_file(child)
            entries.append(item)
        return {"drive_id": drive_id, "path": rel_path, "entries": entries}

    def write_file(self, drive_id: str, rel_path: str, data: bytes) -> dict[str, Any]:
        if len(data) > MAX_FILE_UPLOAD_BYTES:
            raise CloudDriveError(
                f"file exceeds maximum size ({MAX_FILE_UPLOAD_BYTES} bytes)",
                status_code=413,
                code="cloud_drive.file_too_large",
            )
        drive = self.get_drive(drive_id)
        target = _resolve_within_drive(Path(drive.local_path), rel_path)
        target.parent.mkdir(parents=True, exist_ok=True)
        tmp = target.with_name(f".{target.name}.{secrets.token_hex(4)}.tmp")
        tmp.write_bytes(data)
        tmp.replace(target)
        digest = _sha256_bytes(data)
        return {
            "ok": True,
            "drive_id": drive_id,
            "path": _validate_rel_path(rel_path),
            "size": len(data),
            "sha256": digest,
        }

    def read_file(self, drive_id: str, rel_path: str) -> tuple[bytes, str]:
        drive = self.get_drive(drive_id)
        target = _resolve_within_drive(Path(drive.local_path), rel_path)
        if not target.exists() or not target.is_file():
            raise CloudDriveError("file not found", status_code=404, code="cloud_drive.file_not_found")
        return target.read_bytes(), target.name

    def delete_file(self, drive_id: str, rel_path: str) -> dict[str, Any]:
        drive = self.get_drive(drive_id)
        target = _resolve_within_drive(Path(drive.local_path), rel_path)
        if not target.exists():
            raise CloudDriveError("file not found", status_code=404, code="cloud_drive.file_not_found")
        if target.is_dir():
            raise CloudDriveError("cannot delete a directory via file delete", code="cloud_drive.is_directory")
        target.unlink()
        return {"ok": True, "drive_id": drive_id, "deleted": _validate_rel_path(rel_path)}

    def create_share(
        self,
        drive_id: str,
        rel_path: str,
        *,
        ttl_seconds: int = DEFAULT_SHARE_TTL_SECONDS,
    ) -> DriveShareToken:
        drive = self.get_drive(drive_id)
        target = _resolve_within_drive(Path(drive.local_path), rel_path)
        if not target.exists() or not target.is_file():
            raise CloudDriveError("shared file not found", status_code=404, code="cloud_drive.file_not_found")
        ttl = max(1, min(int(ttl_seconds), MAX_SHARE_TTL_SECONDS))
        now = self._now()
        token = f"ozma_drv_{secrets.token_urlsafe(24)}"
        share = DriveShareToken(
            token=token,
            drive_id=drive_id,
            rel_path=_validate_rel_path(rel_path),
            created_at=now,
            expires_at=now + ttl,
        )
        self._shares[token] = share
        self._save_state()
        return share

    def resolve_share(self, token: str) -> tuple[bytes, str]:
        share = self._shares.get(token)
        if share is None:
            raise CloudDriveError("share link not found", status_code=404, code="cloud_drive.share_not_found")
        if self._now() > share.expires_at:
            self._shares.pop(token, None)
            self._save_state()
            raise CloudDriveError("share link expired", status_code=410, code="cloud_drive.share_expired")
        return self.read_file(share.drive_id, share.rel_path)

    def list_conflicts(self, drive_id: str) -> list[dict[str, Any]]:
        self.get_drive(drive_id)
        return [c.to_dict() for c in self._conflicts.get(drive_id, [])]

    def resolve_conflict(self, drive_id: str, conflict_id: str, resolution: str) -> dict[str, Any]:
        self.get_drive(drive_id)
        if resolution not in VALID_CONFLICT_POLICIES:
            raise CloudDriveError(
                f"invalid resolution '{resolution}'",
                code="cloud_drive.invalid_conflict_policy",
            )
        for item in self._conflicts.get(drive_id, []):
            if item.conflict_id == conflict_id:
                item.resolved = True
                item.resolution = resolution
                self._save_state()
                return item.to_dict()
        raise CloudDriveError("conflict not found", status_code=404, code="cloud_drive.conflict_not_found")

    def _scan_local_manifest(self, drive_root: Path) -> tuple[dict[str, str], int]:
        manifest: dict[str, str] = {}
        total_bytes = 0
        root_resolved = drive_root.resolve()
        for path in sorted(root_resolved.rglob("*")):
            if path.is_symlink() or not path.is_file():
                continue
            rel = str(path.relative_to(root_resolved)).replace("\\", "/")
            manifest[rel] = _sha256_file(path)
            total_bytes += path.stat().st_size
        return manifest, total_bytes

    async def sync_drive(self, drive_id: str) -> dict[str, Any]:
        drive = self.get_drive(drive_id)
        if not drive.enabled:
            raise CloudDriveError("drive is disabled", status_code=409, code="cloud_drive.disabled")

        if drive.kind == "rclone":
            args = self._build_rclone_sync_args(drive)
            rc, stdout, stderr = await self._exec_rclone(args)
            drive.last_sync_at = self._now()
            if rc != 0:
                drive.last_status = "error"
                drive.last_error = (stderr or stdout or f"rclone exited {rc}")[:500]
                self._save_state()
                raise CloudDriveError(
                    f"rclone sync failed: {drive.last_error}",
                    status_code=502,
                    code="cloud_drive.rclone_failed",
                )
            manifest, total_bytes = self._scan_local_manifest(Path(drive.local_path))
            drive.last_status = "ok"
            drive.last_error = None
            drive.files_synced = len(manifest)
            drive.bytes_transferred += total_bytes
            self._save_state()
            return {
                "ok": True,
                "drive_id": drive_id,
                "kind": drive.kind,
                "sync_mode": drive.sync_mode,
                "files_synced": drive.files_synced,
                "bytes_scanned": total_bytes,
                "last_sync_at": drive.last_sync_at,
            }

        if drive.kind == "ozma_connect":
            return await self._sync_ozma_connect(drive)

        # Mesh / local manifest reconciliation
        manifest, total_bytes = self._scan_local_manifest(Path(drive.local_path))
        self._mesh_manifests[drive_id] = manifest
        drive.last_sync_at = self._now()
        drive.last_status = "ok"
        drive.last_error = None
        drive.files_synced = len(manifest)
        drive.bytes_transferred += total_bytes
        self._save_state()
        return {
            "ok": True,
            "drive_id": drive_id,
            "kind": drive.kind,
            "sync_mode": drive.sync_mode,
            "files_synced": drive.files_synced,
            "bytes_scanned": total_bytes,
            "peers": list(drive.peers),
            "last_sync_at": drive.last_sync_at,
        }

    async def _sync_ozma_connect(self, drive: CloudDriveConfig) -> dict[str, Any]:
        if self._connect_client is None or not getattr(self._connect_client, "authenticated", False):
            raise CloudDriveError(
                "Ozma Connect account is not authenticated",
                status_code=401,
                code="cloud_drive.connect_unauthenticated",
            )
        prefix = (drive.remote or f"drives/{drive.drive_id}").strip("/")
        local_root = Path(drive.local_path).resolve()
        local_manifest, local_bytes = self._scan_local_manifest(local_root)

        remote_objs = await self._connect_client.list_storage_objects(prefix=f"{prefix}/")
        remote_by_rel: dict[str, dict[str, Any]] = {}
        for obj in remote_objs:
            key = str(obj.get("key") or "")
            if key.startswith(f"{prefix}/"):
                rel = key[len(prefix) + 1 :]
                if rel:
                    remote_by_rel[rel] = obj

        uploaded = 0
        downloaded = 0
        transferred_bytes = 0

        if drive.sync_mode in ("bidirectional", "upload"):
            for rel, local_sha in local_manifest.items():
                remote_meta = remote_by_rel.get(rel)
                if remote_meta is None or remote_meta.get("sha256") != local_sha:
                    data = (local_root / rel).read_bytes()
                    res = await self._connect_client.upload_storage_object(
                        f"{prefix}/{rel}",
                        data,
                    )
                    if not res or not res.get("ok"):
                        drive.last_status = "error"
                        drive.last_error = f"failed uploading {rel} to Ozma Connect"
                        self._save_state()
                        raise CloudDriveError(
                            drive.last_error,
                            status_code=502,
                            code="cloud_drive.connect_upload_failed",
                        )
                    uploaded += 1
                    transferred_bytes += len(data)

        if drive.sync_mode in ("bidirectional", "download"):
            for rel, remote_meta in remote_by_rel.items():
                if rel not in local_manifest or (
                    drive.sync_mode == "download" and local_manifest[rel] != remote_meta.get("sha256")
                ):
                    data = await self._connect_client.download_storage_object(f"{prefix}/{rel}")
                    if data is None:
                        drive.last_status = "error"
                        drive.last_error = f"failed downloading {rel} from Ozma Connect"
                        self._save_state()
                        raise CloudDriveError(
                            drive.last_error,
                            status_code=502,
                            code="cloud_drive.connect_download_failed",
                        )
                    self.write_file(drive.drive_id, rel, data)
                    downloaded += 1
                    transferred_bytes += len(data)

        final_manifest, final_bytes = self._scan_local_manifest(local_root)
        drive.last_sync_at = self._now()
        drive.last_status = "ok"
        drive.last_error = None
        drive.files_synced = len(final_manifest)
        drive.bytes_transferred += transferred_bytes
        self._save_state()
        return {
            "ok": True,
            "drive_id": drive.drive_id,
            "kind": drive.kind,
            "sync_mode": drive.sync_mode,
            "prefix": prefix,
            "uploaded": uploaded,
            "downloaded": downloaded,
            "files_synced": drive.files_synced,
            "bytes_scanned": final_bytes,
            "last_sync_at": drive.last_sync_at,
        }

    async def get_connect_quota(self) -> dict[str, Any]:
        if self._connect_client is None or not getattr(self._connect_client, "authenticated", False):
            raise CloudDriveError(
                "Ozma Connect account is not authenticated",
                status_code=401,
                code="cloud_drive.connect_unauthenticated",
            )
        quota = await self._connect_client.get_storage_quota()
        if quota is None:
            raise CloudDriveError(
                "failed to fetch Ozma Connect storage quota",
                status_code=502,
                code="cloud_drive.connect_unavailable",
            )
        return quota

    async def list_connect_objects(self, prefix: str = "") -> list[dict[str, Any]]:
        if self._connect_client is None or not getattr(self._connect_client, "authenticated", False):
            raise CloudDriveError(
                "Ozma Connect account is not authenticated",
                status_code=401,
                code="cloud_drive.connect_unauthenticated",
            )
        return await self._connect_client.list_storage_objects(prefix=prefix)

    @staticmethod
    def _build_rclone_sync_args(drive: CloudDriveConfig) -> list[str]:
        if drive.sync_mode == "upload":
            args = ["sync", drive.local_path, drive.remote]
        elif drive.sync_mode == "download":
            args = ["sync", drive.remote, drive.local_path]
        else:
            args = ["bisync", drive.local_path, drive.remote, "--resync"]
        for pattern in drive.ignore_patterns:
            clean = pattern.strip()
            if clean and "\x00" not in clean:
                args.extend(["--exclude", clean])
        return args


class _CreateDriveRequest(BaseModel):
    drive_id: str = Field(..., min_length=1, max_length=64)
    name: str = Field("", max_length=128)
    kind: str = Field(..., min_length=1, max_length=32)
    local_path: str = Field(..., min_length=1, max_length=4096)
    remote: str = Field("", max_length=512)
    sync_mode: str = Field("bidirectional", max_length=32)
    conflict_policy: str = Field("keep_both", max_length=32)
    interval_seconds: int = Field(300, ge=10, le=86400)
    peers: list[str] = Field(default_factory=list)
    ignore_patterns: list[str] | None = None


class _ResolveConflictRequest(BaseModel):
    resolution: str = Field(..., min_length=1, max_length=32)


class _ShareRequest(BaseModel):
    path: str = Field(..., min_length=1, max_length=4096)
    ttl_seconds: int = Field(DEFAULT_SHARE_TTL_SECONDS, ge=1, le=MAX_SHARE_TTL_SECONDS)


def _http_err(err: CloudDriveError) -> HTTPException:
    return HTTPException(
        status_code=err.status_code,
        detail={"code": err.code, "message": err.message},
    )


def build_cloud_drive_router(manager: CloudDriveManager) -> APIRouter:
    """Build the FastAPI router for Ozma Cloud Drive (`/api/v1/cloud-drive/*`)."""
    router = APIRouter(prefix="/api/v1/cloud-drive", tags=["cloud-drive"])

    @router.get("/drives")
    def list_drives() -> dict[str, Any]:
        return {"drives": manager.list_drives()}

    @router.post("/drives", status_code=201)
    def create_drive(payload: _CreateDriveRequest = Body(...)) -> dict[str, Any]:
        try:
            cfg = manager.create_drive(
                drive_id=payload.drive_id,
                name=payload.name,
                kind=payload.kind,
                local_path=payload.local_path,
                remote=payload.remote,
                sync_mode=payload.sync_mode,
                conflict_policy=payload.conflict_policy,
                interval_seconds=payload.interval_seconds,
                peers=payload.peers,
                ignore_patterns=payload.ignore_patterns,
            )
            return cfg.to_dict()
        except CloudDriveError as err:
            raise _http_err(err) from err

    @router.get("/drives/{drive_id}")
    def get_drive(drive_id: str) -> dict[str, Any]:
        try:
            return manager.get_drive(drive_id).to_dict()
        except CloudDriveError as err:
            raise _http_err(err) from err

    @router.delete("/drives/{drive_id}")
    def delete_drive(drive_id: str) -> dict[str, Any]:
        try:
            return manager.delete_drive(drive_id)
        except CloudDriveError as err:
            raise _http_err(err) from err

    @router.post("/drives/{drive_id}/sync")
    async def sync_drive(drive_id: str) -> dict[str, Any]:
        try:
            return await manager.sync_drive(drive_id)
        except CloudDriveError as err:
            raise _http_err(err) from err

    @router.get("/drives/{drive_id}/files")
    def list_files(drive_id: str, path: str = Query("")) -> dict[str, Any]:
        try:
            return manager.list_files(drive_id, path)
        except CloudDriveError as err:
            raise _http_err(err) from err

    @router.put("/drives/{drive_id}/files")
    async def upload_file(drive_id: str, request: Request, path: str = Query(...)) -> dict[str, Any]:
        try:
            data = await request.body()
            return manager.write_file(drive_id, path, data)
        except CloudDriveError as err:
            raise _http_err(err) from err

    @router.get("/drives/{drive_id}/download")
    def download_file(drive_id: str, path: str = Query(...)) -> Response:
        try:
            data, filename = manager.read_file(drive_id, path)
            return Response(
                content=data,
                media_type="application/octet-stream",
                headers={"Content-Disposition": f'attachment; filename="{filename}"'},
            )
        except CloudDriveError as err:
            raise _http_err(err) from err

    @router.delete("/drives/{drive_id}/files")
    def delete_file(drive_id: str, path: str = Query(...)) -> dict[str, Any]:
        try:
            return manager.delete_file(drive_id, path)
        except CloudDriveError as err:
            raise _http_err(err) from err

    @router.get("/drives/{drive_id}/conflicts")
    def list_conflicts(drive_id: str) -> dict[str, Any]:
        try:
            return {"drive_id": drive_id, "conflicts": manager.list_conflicts(drive_id)}
        except CloudDriveError as err:
            raise _http_err(err) from err

    @router.post("/drives/{drive_id}/conflicts/{conflict_id}/resolve")
    def resolve_conflict(
        drive_id: str,
        conflict_id: str,
        payload: _ResolveConflictRequest = Body(...),
    ) -> dict[str, Any]:
        try:
            return manager.resolve_conflict(drive_id, conflict_id, payload.resolution)
        except CloudDriveError as err:
            raise _http_err(err) from err

    @router.post("/drives/{drive_id}/share", status_code=201)
    def create_share(drive_id: str, payload: _ShareRequest = Body(...)) -> dict[str, Any]:
        try:
            share = manager.create_share(drive_id, payload.path, ttl_seconds=payload.ttl_seconds)
            return share.to_dict()
        except CloudDriveError as err:
            raise _http_err(err) from err

    @router.get("/shares/{token}")
    def download_share(token: str) -> Response:
        try:
            data, filename = manager.resolve_share(token)
            return Response(
                content=data,
                media_type="application/octet-stream",
                headers={"Content-Disposition": f'attachment; filename="{filename}"'},
            )
        except CloudDriveError as err:
            raise _http_err(err) from err

    @router.get("/connect/quota")
    async def connect_storage_quota() -> dict[str, Any]:
        try:
            return await manager.get_connect_quota()
        except CloudDriveError as err:
            raise _http_err(err) from err

    @router.get("/connect/objects")
    async def connect_storage_objects(prefix: str = Query("")) -> dict[str, Any]:
        try:
            return {"prefix": prefix, "objects": await manager.list_connect_objects(prefix)}
        except CloudDriveError as err:
            raise _http_err(err) from err

    return router
