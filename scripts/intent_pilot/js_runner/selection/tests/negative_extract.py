#!/usr/bin/env python3
"""Negative controls for the pinned Ozagia extraction and graph builder.

Run with Ozagia's virtual-environment interpreter from any directory:

    ozagia/.venv/bin/python \
      ozma/scripts/intent_pilot/js_runner/selection/tests/negative_extract.py

All source reads are read-only. Temporary altered copies live under a private
temporary directory and are removed before exit.
"""

from __future__ import annotations

import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent.parent
EXTRACT = HERE / "extract.py"
GRAPH = HERE / "graph.json"
BUILDER = HERE / "target" / "release" / "ozma-graph"
ENTRY = Path(
    "/tmp/opencode/ozma-js-feasibility/node_modules/@github/copilot/index.js"
)
PACKAGE_JSON = ENTRY.parent / "package.json"


def run_extract(*args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [
            sys.executable,
            str(EXTRACT),
            "--builder",
            str(BUILDER),
            *args,
        ],
        capture_output=True,
        text=True,
        check=False,
    )


def main() -> int:
    if not BUILDER.is_file():
        raise SystemExit(f"build ozma-graph first: {BUILDER}")
    if not ENTRY.is_file() or not PACKAGE_JSON.is_file():
        raise SystemExit(f"pinned source fixture missing: {ENTRY}")

    checks: dict[str, object] = {}

    checked = run_extract("--check", "--output", str(GRAPH))
    if checked.returncode != 0:
        raise SystemExit(f"graph check failed: {checked.stderr.strip()}")
    summary = json.loads(checked.stdout)
    expected_sha = hashlib.sha256(GRAPH.read_bytes()).hexdigest()
    if summary.get("sha256") != expected_sha:
        raise SystemExit("extraction --check digest disagrees with checked-in graph")
    checks["graph_check"] = expected_sha

    with tempfile.TemporaryDirectory(prefix="ozma-selection-negative-") as raw:
        temp = Path(raw)

        # Altered entry bytes must never silently produce a graph for a new pin.
        tampered_dir = temp / "tampered"
        tampered_dir.mkdir()
        shutil.copyfile(PACKAGE_JSON, tampered_dir / "package.json")
        tampered = tampered_dir / "index.js"
        shutil.copyfile(ENTRY, tampered)
        with tampered.open("r+b") as stream:
            stream.seek(-1, os.SEEK_END)
            last = stream.read(1)
            stream.seek(-1, os.SEEK_END)
            stream.write(bytes([last[0] ^ 0x01]))
        tampered_out = tampered_dir / "graph.json"
        rejected = run_extract("--entry", str(tampered), "--output", str(tampered_out))
        if rejected.returncode == 0:
            raise SystemExit("altered entry unexpectedly produced a graph")
        if tampered_out.exists():
            raise SystemExit("altered entry wrote a graph output")
        if "entry SHA-256" not in rejected.stderr:
            raise SystemExit(f"unexpected altered-entry rejection: {rejected.stderr.strip()}")
        checks["altered_entry_rejected"] = True

        # Unsupported package version must be rejected even with pinned entry bytes.
        other_dir = temp / "other-version"
        other_dir.mkdir()
        package = json.loads(PACKAGE_JSON.read_text(encoding="utf-8"))
        package["version"] = "0.0.370"
        (other_dir / "package.json").write_text(
            json.dumps(package) + "\n", encoding="utf-8"
        )
        os.symlink(ENTRY, other_dir / "index.js")
        other_out = other_dir / "graph.json"
        rejected = run_extract(
            "--entry", str(other_dir / "index.js"), "--output", str(other_out)
        )
        if rejected.returncode == 0 or other_out.exists():
            raise SystemExit("unsupported package version unexpectedly produced a graph")
        if "reviewed pin" not in rejected.stderr:
            raise SystemExit(f"unexpected version rejection: {rejected.stderr.strip()}")
        checks["unsupported_package_rejected"] = True

    print(json.dumps(checks, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
