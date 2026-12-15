#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Dump the working-tree controller OpenAPI to docs/controller-migration/.

Reuses ``scripts/gen-controller-openapi.py`` unchanged (same ``build_app(state,
scenarios)`` call, operation-id stabilisation and de-duplication, same JSON
formatting) but writes ``docs/controller-migration/openapi-working-tree.json``.
The pinned ``docs/openapi-controller.json`` is never touched.

The controller is imported from the working tree, including uncommitted
files. Bytecode writing is disabled so no ``__pycache__`` is added under
``controller/``; the generator runs build_app in a temporary cwd.

Usage::

    python3 tools/controller_migration/openapi_working_tree.py           # write
    python3 tools/controller_migration/openapi_working_tree.py --check   # exit 1 if stale
"""

from __future__ import annotations

import argparse
import importlib.util
import json
import sys
import warnings
from pathlib import Path

sys.dont_write_bytecode = True

REPO = Path(__file__).resolve().parents[2]
GEN = REPO / "scripts" / "gen-controller-openapi.py"
OUTPUT = REPO / "docs" / "controller-migration" / "openapi-working-tree.json"


def _load_generator():
    spec = importlib.util.spec_from_file_location("gen_controller_openapi", GEN)
    mod = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(mod)
    return mod


def render() -> str:
    warnings.filterwarnings("ignore", message="Duplicate Operation ID.*")
    gen = _load_generator()
    spec = gen._build_spec()
    return json.dumps(spec, indent=2, sort_keys=True, ensure_ascii=False) + "\n"


def main() -> int:
    ap = argparse.ArgumentParser(description=(__doc__ or "").split("\n")[0])
    ap.add_argument("--check", action="store_true", help="exit 1 if the output is stale")
    args = ap.parse_args()
    text = render()
    if args.check:
        ok = OUTPUT.exists() and OUTPUT.read_text(encoding="utf-8") == text
        print("up to date" if ok else "stale")
        return 0 if ok else 1
    OUTPUT.parent.mkdir(parents=True, exist_ok=True)
    OUTPUT.write_text(text, encoding="utf-8")
    paths = json.loads(text)["paths"]
    ops = sum(1 for v in paths.values() for m in v if m in {"get", "post", "put", "patch", "delete"})
    print(f"wrote {OUTPUT.relative_to(REPO)}: {len(paths)} paths, {ops} operations")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
