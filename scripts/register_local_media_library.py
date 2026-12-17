#!/usr/bin/env python3
"""Scan explicitly configured media roots into Ozma's local media catalog."""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import sys

REPO_ROOT = Path(__file__).resolve().parents[1]
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from controller.media_delivery import configured_source_roots
from controller.media_index import MediaIndex
from controller.media_library import register_local_library


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--index", required=True, help="absolute private media index SQLite path")
    parser.add_argument("--principal-scope", required=True, help="viewer scope to register the library for")
    args = parser.parse_args()
    index_path = Path(args.index).expanduser()
    if not index_path.is_absolute():
        parser.error("--index must be absolute")
    if not args.principal_scope.strip() or len(args.principal_scope) > 256:
        parser.error("--principal-scope must be 1 to 256 characters")
    try:
        result = register_local_library(
            MediaIndex(index_path), args.principal_scope,
            roots=configured_source_roots(os.environ),
        )
    except (OSError, RuntimeError, ValueError) as exc:
        parser.error(str(exc))
    print(json.dumps(result, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
