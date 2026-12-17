#!/usr/bin/env python3
"""Export post-migration playback state for explicit Jellyfin reconciliation."""

from __future__ import annotations
import argparse
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import stat
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from controller.media_index import CatalogError, MediaIndex


def _write_private_new_file(path: Path, payload: bytes) -> None:
    if not path.is_absolute():
        raise ValueError("Export destination must be absolute.")
    parent_info = path.parent.lstat()
    if not stat.S_ISDIR(parent_info.st_mode) or stat.S_ISLNK(parent_info.st_mode):
        raise ValueError("Export destination directory must be a real directory.")
    parent = path.parent.resolve(strict=True)
    target = parent / path.name
    if target.exists() or target.is_symlink():
        raise ValueError("Export destination already exists.")
    fd, temporary_name = tempfile.mkstemp(prefix=".ozma-media-progress-", dir=parent)
    temporary = Path(temporary_name)
    try:
        os.fchmod(fd, 0o600)
        with os.fdopen(fd, "wb") as stream:
            stream.write(payload)
            stream.flush()
            os.fsync(stream.fileno())
        os.link(temporary, target, follow_symlinks=False)
        temporary.unlink()
        directory_fd = os.open(
            parent, os.O_RDONLY | getattr(os, "O_DIRECTORY", 0) | getattr(os, "O_NOFOLLOW", 0),
        )
        try:
            os.fsync(directory_fd)
        finally:
            os.close(directory_fd)
    finally:
        try:
            temporary.unlink()
        except FileNotFoundError:
            pass


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("index", type=Path, help="current private Ozma media index")
    parser.add_argument("destination", type=Path, help="new private JSON export path")
    args = parser.parse_args()
    try:
        if not args.index.is_absolute():
            raise ValueError("Index path must be absolute.")
        index_info = args.index.lstat()
        if not stat.S_ISREG(index_info.st_mode) or stat.S_ISLNK(index_info.st_mode):
            raise ValueError("Index must be a real regular file.")
        if index_info.st_mode & 0o077:
            raise ValueError("Index permissions must be private to the operator.")
        rows = MediaIndex(args.index).list_migration_progress_for_export()
        document = {
            "version": 1,
            "exported_at": datetime.now(timezone.utc).isoformat(),
            "provider_writeback_performed": False,
            "progress": list(rows),
        }
        _write_private_new_file(
            args.destination,
            (json.dumps(document, sort_keys=True, indent=2) + "\n").encode("utf-8"),
        )
    except (CatalogError, OSError, ValueError) as exc:
        print(f"Progress export failed: {exc}", file=sys.stderr)
        return 2
    print(f"Exported {len(rows)} progress record(s) for manual provider reconciliation.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
