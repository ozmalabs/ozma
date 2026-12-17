#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""C5 gate: the state the C0 scenarios leave behind, as import fixtures.

    capture_c0.py C0_REPO CONTROLLER_SRC OUT

Runs every C0 scenario (``docs/controller-migration/core-replay``) with the
C0 harness (``tools/controller_migration/core_replay.py``) from C0_REPO
against the Python controller in CONTROLLER_SRC, in process (no socket),
and keeps each scenario's final state directory as OUT/<scenario>/ in the
controller layout (the harness keeps the two key files flat; they move to
``state/``, where key_at_rest looks). The harness and scenarios are copied
into a temporary tree whose ``controller`` points at CONTROLLER_SRC, so the
code under test is this branch's controller, and nothing is written to
C0_REPO. Run it in a network namespace (the gate uses unshare -rn).
"""
import shutil
import sys
import tempfile
from pathlib import Path

c0, controller, out = Path(sys.argv[1]), Path(sys.argv[2]).resolve(), Path(sys.argv[3])
out.mkdir(parents=True)
tree = Path(tempfile.mkdtemp(prefix="ozma-c5-c0-"))
shutil.copytree(c0 / "tools" / "controller_migration", tree / "tools" / "controller_migration",
                ignore=shutil.ignore_patterns("__pycache__"))
shutil.copytree(c0 / "docs" / "controller-migration" / "core-replay", tree / "docs" / "controller-migration" / "core-replay")
(tree / "capabilities" / "core").mkdir(parents=True)
shutil.copy2(c0 / "capabilities" / "core" / "core.json", tree / "capabilities" / "core" / "core.json")
(tree / "controller").symlink_to(controller)
sys.path.insert(0, str(tree / "tools" / "controller_migration"))
sys.dont_write_bytecode = True

import core_replay  # noqa: E402

current = {"name": None}
original_stop = core_replay.PythonTarget.stop


def keep_then_stop(self):
    if self.state_dir is not None and current["name"]:
        dest = out / current["name"]
        shutil.copytree(self.state_dir, dest, symlinks=True)
        (dest / "state").mkdir(mode=0o700, exist_ok=True)
        for key in ("controller-jwt.key", "controller-master.key"):
            if (dest / key).exists():
                (dest / key).rename(dest / "state" / key)
    original_stop(self)


core_replay.PythonTarget.stop = keep_then_stop
n = 0
for scenario in core_replay.load_scenarios():
    current["name"] = scenario["name"]
    target = core_replay.PythonTarget()
    try:
        core_replay.run_scenario(target, scenario)
    finally:
        target.stop()
    n += 1
shutil.rmtree(tree, ignore_errors=True)
print(f"captured {n} scenario state(s) in {out}")
