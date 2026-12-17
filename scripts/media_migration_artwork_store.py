#!/usr/bin/env python3
"""Back up or restore only indexed, hash-verified migration artwork."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import stat
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from controller.media_index import CatalogError, MediaIndex


def _real_directory(path: Path, *, must_exist: bool) -> Path:
    try:
        info = path.lstat()
        if not stat.S_ISDIR(info.st_mode) or stat.S_ISLNK(info.st_mode):
            raise CatalogError("Artwork roots must be real directories, not symbolic links.")
        if info.st_mode & 0o077:
            raise CatalogError("Artwork roots must be private to the local operator.")
        return path.resolve(strict=True)
    except FileNotFoundError:
        if must_exist:
            raise CatalogError(f"Artwork root is unavailable: {path}")
        return path


def _relative_path(value: object) -> Path:
    if not isinstance(value, str) or not value or "\\" in value:
        raise CatalogError("Indexed artwork path is invalid.")
    relative = Path(value)
    if relative.is_absolute() or ".." in relative.parts or not relative.parts:
        raise CatalogError("Indexed artwork path is invalid.")
    return relative


def _walk_file(root: Path, relative: Path) -> Path:
    current = root
    for part in relative.parts:
        current = current / part
        try:
            info = current.lstat()
        except OSError as exc:
            raise CatalogError("Indexed artwork file is missing.") from exc
        if stat.S_ISLNK(info.st_mode):
            raise CatalogError("Artwork store contains a symbolic link.")
    try:
        resolved = current.resolve(strict=True)
    except OSError as exc:
        raise CatalogError("Indexed artwork file is missing.") from exc
    if not resolved.is_relative_to(root) or not stat.S_ISREG(resolved.stat().st_mode):
        raise CatalogError("Indexed artwork path is not a contained regular file.")
    return resolved


def _copy_verified(source_root: Path, destination_root: Path, row: dict) -> None:
    relative = _relative_path(row["relative_path"])
    source = _walk_file(source_root, relative)
    destination = destination_root / relative
    parent = destination.parent
    missing: list[Path] = []
    cursor = parent
    while cursor != destination_root and not cursor.exists():
        missing.append(cursor)
        cursor = cursor.parent
    for directory in reversed(missing):
        directory.mkdir(mode=0o700)
    if cursor != destination_root:
        raise CatalogError("Artwork destination path escapes its root.")
    for directory in (parent, *parent.parents):
        if directory == destination_root.parent:
            break
        if directory == destination_root:
            break
        info = directory.lstat()
        if not stat.S_ISDIR(info.st_mode) or stat.S_ISLNK(info.st_mode):
            raise CatalogError("Artwork destination contains an unsafe directory.")

    source_fd = os.open(source, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0))
    destination_fd: int | None = None
    digest = hashlib.sha256()
    size = 0
    try:
        before = os.fstat(source_fd)
        if not stat.S_ISREG(before.st_mode) or before.st_size != row["size_bytes"]:
            raise CatalogError("Artwork size differs from its indexed evidence.")
        destination_fd = os.open(
            destination, os.O_CREAT | os.O_EXCL | os.O_WRONLY | getattr(os, "O_NOFOLLOW", 0), 0o600,
        )
        while True:
            chunk = os.read(source_fd, 1024 * 1024)
            if not chunk:
                break
            digest.update(chunk)
            size += len(chunk)
            view = memoryview(chunk)
            while view:
                written = os.write(destination_fd, view)
                view = view[written:]
        after = os.fstat(source_fd)
        if (
            (before.st_dev, before.st_ino, before.st_size, before.st_mtime_ns)
            != (after.st_dev, after.st_ino, after.st_size, after.st_mtime_ns)
            or size != row["size_bytes"] or digest.hexdigest() != row["sha256"]
        ):
            raise CatalogError("Artwork bytes differ from their indexed SHA-256 evidence.")
        os.fsync(destination_fd)
    except BaseException:
        if destination_fd is not None:
            os.close(destination_fd)
            destination_fd = None
        try:
            destination.unlink()
        except FileNotFoundError:
            pass
        raise
    finally:
        os.close(source_fd)
        if destination_fd is not None:
            os.close(destination_fd)


def _unique_files(rows: list[dict]) -> list[dict]:
    files: dict[str, dict] = {}
    for row in rows:
        relative = row["relative_path"]
        prior = files.get(relative)
        current = {"relative_path": relative, "size_bytes": row["size_bytes"], "sha256": row["sha256"]}
        if prior is not None and prior != current:
            raise CatalogError("Indexed artwork path has conflicting content evidence.")
        files[relative] = current
    return [files[key] for key in sorted(files)]


def _create_root(path: Path) -> Path:
    parent = _real_directory(path.parent, must_exist=True)
    target = parent / path.name
    target.mkdir(mode=0o700)
    return target


def _remove_created_root(path: Path | None) -> None:
    if path is not None:
        shutil.rmtree(path)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    backup = commands.add_parser("backup", help="export referenced artwork to a new private directory")
    backup.add_argument("index", type=Path)
    backup.add_argument("artwork_root", type=Path)
    backup.add_argument("destination", type=Path)
    restore = commands.add_parser("restore", help="restore referenced artwork against a restored index")
    restore.add_argument("index", type=Path)
    restore.add_argument("artwork_backup", type=Path)
    restore.add_argument("destination", type=Path)
    args = parser.parse_args()
    created_root: Path | None = None
    try:
        index = MediaIndex(args.index)
        rows = index.list_migration_artwork()
        files = _unique_files(rows)
        if args.action == "backup":
            source_root = _real_directory(args.artwork_root, must_exist=True)
            created_root = _create_root(args.destination)
            for row in files:
                _copy_verified(source_root, created_root, row)
            manifest = {
                "version": 1, "artwork": rows, "files": files,
            }
            manifest_path = created_root / "manifest.json"
            fd = os.open(
                manifest_path, os.O_CREAT | os.O_EXCL | os.O_WRONLY | getattr(os, "O_NOFOLLOW", 0), 0o600,
            )
            with os.fdopen(fd, "w", encoding="utf-8") as output:
                json.dump(manifest, output, sort_keys=True, separators=(",", ":"))
                output.write("\n")
                output.flush()
                os.fsync(output.fileno())
            print(f"Backed up {len(files)} verified artwork file(s) for {len(rows)} indexed reference(s).")
        else:
            backup_root = _real_directory(args.artwork_backup, must_exist=True)
            manifest_path = _walk_file(backup_root, Path("manifest.json"))
            info = manifest_path.stat()
            if info.st_mode & 0o077:
                raise CatalogError("Artwork backup manifest must be private to the operator.")
            manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
            if manifest.get("version") != 1:
                raise CatalogError("Artwork backup manifest version is unsupported.")
            if manifest.get("artwork") != rows:
                raise CatalogError("Artwork backup references do not match the restored index.")
            if manifest.get("files") != files:
                raise CatalogError("Artwork backup file inventory does not match the restored index.")
            created_root = _create_root(args.destination)
            for row in files:
                _copy_verified(backup_root, created_root, row)
            print(f"Restored {len(files)} verified artwork file(s) for {len(rows)} indexed reference(s).")
        return 0
    except (CatalogError, OSError, ValueError, json.JSONDecodeError) as exc:
        try:
            _remove_created_root(created_root)
        except OSError as cleanup_exc:
            print(f"Artwork recovery cleanup failed: {cleanup_exc}", file=sys.stderr)
        print(f"Artwork store operation failed: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
