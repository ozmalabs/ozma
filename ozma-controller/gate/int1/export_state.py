#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""state_export_cmd for the INT-1 replay: the target's state in the C0 layout.

    export_state.py [--core-users PATH] CONTROLLER_DIR

The controller directory holds the Python-layout files: ``node_tokens.json``
and ``nodes_meta.json`` (written by the core's registry with
``--legacy-node-tokens``, C2/INT-1), ``scenarios.json`` (main.py) and
``mesh_network.json``. The key files sit in ``state/`` instead of the C0
harness's flat directory, as in C1's export. Files only the Rust core has (its
key store's own root key under ``state/``, for the node-token seal) have no
Python counterpart and are left out, as in C1's export; every other file is
recorded, so a file the integration writes where Python would not shows as a
difference. The core's registry state is under the core's ``--state-dir``, not
here (A3: the Rust store layout is C5's concern; this is the reverse export).

C6 moved the authoritative user store to ``<core-state>/core/users.json`` (the
legacy worker reads that file through ``OZMA_CORE_USERS_FILE`` and no longer
writes ``CONTROLLER_DIR/users.json``). In explicit core mode
(``--core-users PATH``) this command exports that core-owned file as
``users.json`` (and its ``users.json.lock`` sibling when present), overriding
any legacy copy in ``CONTROLLER_DIR``. It fails closed, printing no state, if
the selected core users file is missing or malformed. Without
``--core-users`` it retains the legacy observation of ``CONTROLLER_DIR`` for
the Python baseline.
"""
import argparse
import json
import os
import shutil
import sys
import tempfile
from pathlib import Path
from typing import NoReturn

# Core-only key store files (ozma_controller_keystore::at_rest).
CORE_ONLY = {"controller-keystore.key", "controller-keystore.json", "controller-keystore-rewrap.json"}


def fail(message: str) -> NoReturn:
    print(f"export_state: {message}", file=sys.stderr)
    raise SystemExit(2)


def read_core_users(path: Path) -> bytes:
    """Load and validate the C6 authoritative core users store, fail closed."""
    if not path.exists():
        fail(f"core users file is missing: {path}")
    if not path.is_file():
        fail(f"core users path is not a regular file: {path}")
    try:
        contents = path.read_bytes()
        raw = contents.decode("utf-8")
    except (OSError, UnicodeDecodeError) as exc:
        fail(f"cannot read core users file {path}: {exc}")
    try:
        data = json.loads(raw)
    except json.JSONDecodeError as exc:
        fail(f"core users file is malformed JSON: {path}: {exc}")
    if not isinstance(data, dict):
        fail(f"core users file must be a JSON object: {path}")
    users = data.get("users")
    if not isinstance(users, list):
        fail(f"core users file must contain a 'users' list: {path}")
    for index, user in enumerate(users):
        if not isinstance(user, dict):
            fail(f"core users file entry {index} must be a JSON object: {path}")
        for field in ("id", "username"):
            value = user.get(field)
            if not isinstance(value, str) or not value:
                fail(f"core users file entry {index} is missing non-empty string {field!r}: {path}")
    zone = data.get("zone")
    if zone is not None and not isinstance(zone, dict):
        fail(f"core users file 'zone' must be a JSON object when present: {path}")
    return contents


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("controller_dir", type=Path)
    ap.add_argument("--core-users", type=Path,
                    help="authoritative C6 core-owned users.json (explicit core mode)")
    args = ap.parse_args(argv)

    # Validate before creating the export: fail closed without stdout state.
    core_users = read_core_users(args.core_users) if args.core_users is not None else None

    c0 = Path(os.environ["OZMA_GATE_C0_REPO"])  # set by run_replay.sh
    sys.path.insert(0, str(c0 / "tools" / "controller_migration"))
    sys.dont_write_bytecode = True
    import core_replay  # noqa: E402

    ctl = args.controller_dir
    with tempfile.TemporaryDirectory() as tmp_name:
        tmp = Path(tmp_name)
        for p in ctl.rglob("*"):
            if p.is_file() and p.name not in CORE_ONLY and "__pycache__" not in p.parts:
                shutil.copy2(p, tmp / p.name)
        if core_users is not None:
            # Export the exact bytes checked above even if the owner rotates the file.
            exported_users = tmp / "users.json"
            exported_users.write_bytes(core_users)
            os.chmod(exported_users, 0o600)
            core_lock = args.core_users.with_name(args.core_users.name + ".lock")
            exported_lock = tmp / "users.json.lock"
            if core_lock.is_file():
                shutil.copy2(core_lock, exported_lock)
                os.chmod(exported_lock, 0o600)
            elif exported_lock.exists():
                exported_lock.unlink()
        print(json.dumps(core_replay._read_state_dir(tmp)))
    return 0


if __name__ == "__main__":
    sys.exit(main())
