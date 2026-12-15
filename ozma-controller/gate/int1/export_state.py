#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""state_export_cmd for the INT-1 replay: the target's state in the C0 layout.

    export_state.py CONTROLLER_DIR

The controller directory holds the Python-layout files: ``users.json``
(written by the core, C1), ``node_tokens.json`` and ``nodes_meta.json``
(written by the core's registry with ``--legacy-node-tokens``, C2/INT-1),
``scenarios.json`` (main.py) and ``mesh_network.json``. The key files sit in
``state/`` instead of the C0 harness's flat directory, as in C1's export.
Files only the Rust core has (its key store's own root key under
``state/``, for the node-token seal) have no Python counterpart and are left
out, as in C1's export; every other file is recorded, so a file the
integration writes where Python would not shows as a difference. The core's
registry state is under the core's ``--state-dir``, not here (A3: the Rust
store layout is C5's concern; this is the reverse export).
"""
import json
import os
import shutil
import sys
import tempfile
from pathlib import Path

c0 = Path(os.environ["OZMA_GATE_C0_REPO"])  # set by run_replay.sh
sys.path.insert(0, str(c0 / "tools" / "controller_migration"))
sys.dont_write_bytecode = True
import core_replay  # noqa: E402

# Core-only key store files (ozma_controller_keystore::at_rest).
CORE_ONLY = {"controller-keystore.key", "controller-keystore.json", "controller-keystore-rewrap.json"}

ctl = Path(sys.argv[1])
with tempfile.TemporaryDirectory() as tmp:
    for p in ctl.rglob("*"):
        if p.is_file() and p.name not in CORE_ONLY and "__pycache__" not in p.parts:
            shutil.copy2(p, Path(tmp) / p.name)
    print(json.dumps(core_replay._read_state_dir(Path(tmp))))
