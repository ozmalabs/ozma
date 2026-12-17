#!/usr/bin/env python3
"""Dry-run or apply an in-place Jellyfin media catalog and file import."""

from __future__ import annotations

from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from controller.media_migration_runtime import import_main


if __name__ == "__main__":
    raise SystemExit(import_main())
