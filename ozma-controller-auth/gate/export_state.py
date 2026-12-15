#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""state_export_cmd for the C1 gate: the target's state in the C0 layout.

The legacy controller and the core keep their files in the controller
directory in the Python formats already (users.json is written by the core in
UserManager's format); only the two key files sit in ``state/`` instead of
the C0 harness's flat directory. This flattens that one difference and
prints what ``core_replay._read_state_dir`` would record.

Since INT-1 the core's key store also keeps its own root key in ``state/``
(``controller-keystore.{key,json}``, for the node-token seal, C4): files the
Python controller never writes, with no Python-layout counterpart (A3: the
Rust store layout is C5's concern), so they are left out.
"""
import json
import os
import shutil
import sys
import tempfile
from pathlib import Path

c0 = Path(os.environ.get("OZMA_GATE_C0_REPO", "/applications/data/projects/ozma"))
sys.path.insert(0, str(c0 / "tools" / "controller_migration"))
sys.dont_write_bytecode = True
import core_replay  # noqa: E402

# Core-only key store files (ozma_controller_keystore::at_rest).
CORE_ONLY = {"controller-keystore.key", "controller-keystore.json", "controller-keystore-rewrap.json"}

run = Path(os.environ["GATE_DIR"]) / f"run-{os.environ['GATE_MODE']}-{os.environ.get('OZMA_REPLAY_PROFILE', 'auth')}" / "ctl"
with tempfile.TemporaryDirectory() as tmp:
    for p in run.rglob("*"):
        if p.is_file() and p.name not in CORE_ONLY:
            shutil.copy2(p, Path(tmp) / p.name)
    print(json.dumps(core_replay._read_state_dir(Path(tmp))))
