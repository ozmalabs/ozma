#!/usr/bin/env python3
"""Run the read-only Jellyfin media migration preflight."""

from __future__ import annotations

from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from controller.media_migration_runtime import main


if __name__ == "__main__":
    raise SystemExit(main())
