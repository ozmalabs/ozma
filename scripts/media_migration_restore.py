#!/usr/bin/env python3
"""Restore a media index backup to a new path for rollback or clean-instance recovery."""

from __future__ import annotations

import argparse
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from controller.media_index import CatalogError, MediaIndex


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("backup", type=Path, help="private SQLite snapshot created before import")
    parser.add_argument("destination", type=Path, help="new index path; it must not already exist")
    parser.add_argument(
        "--root-map", nargs=3, action="append", metavar=("PRINCIPAL_SCOPE", "ROOT_ID", "NEW_DIRECTORY"),
        help="rebind one restored adopted-media root after verifying every file's size and SHA-256; repeat as needed",
    )
    args = parser.parse_args()
    restored = None
    try:
        restored = MediaIndex.restore_backup(args.backup, args.destination)
        index = MediaIndex(restored)
        rebound = []
        for principal_scope, root_id, directory in args.root_map or ():
            rebound.append(index.rebind_migration_root(
                principal_scope, root_id, Path(directory).expanduser(),
            ))
    except (CatalogError, ValueError) as exc:
        if restored is not None:
            for path in (restored, Path(f"{restored}-wal"), Path(f"{restored}-shm")):
                try:
                    path.unlink()
                except FileNotFoundError:
                    pass
        print(f"Restore failed: {exc}", file=sys.stderr)
        return 2
    print(f"Restored media index: {restored}")
    if rebound:
        print(f"Verified and rebound {len(rebound)} adopted-media root(s): {', '.join(map(str, rebound))}")
    print("Configure OZMA_MEDIA_INDEX_PATH to this file and restart the controller to use it.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
