#!/usr/bin/env python3
"""Negative controls for the pinned 1.0.63 Ozagia extraction and builder.

Run with Ozagia's virtual-environment interpreter from any directory:

    ozagia/.venv/bin/python \
      ozma/scripts/intent_pilot/js_runner/conversation/profile/tests/negative_extract.py

All source reads are read-only.  Temporary altered fixture directories live
under a private temporary directory and are removed before exit.
"""

from __future__ import annotations

import hashlib
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent.parent
EXTRACT = HERE / "extract.py"
GRAPH = HERE / "graph.json"
BUILDER = HERE / "target" / "release" / "ozma-chat-graph"
PACKAGE_DIR = Path(
    "/tmp/opencode/ozma-js-newer/node_modules/@github/copilot"
)
ENTRY = PACKAGE_DIR / "index.js"
APP = PACKAGE_DIR / "app.js"
LOADER = PACKAGE_DIR / "npm-loader.js"
PACKAGE_JSON = PACKAGE_DIR / "package.json"
RUNTIME = PACKAGE_DIR / "prebuilds/linux-x64/runtime.node"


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


def linked_fixture(root: Path, *, copy_index: bool = False, copy_app: bool = False) -> Path:
    root.mkdir(parents=True)
    if copy_index:
        entry = root / "index.js"
        entry.write_bytes(ENTRY.read_bytes())
    else:
        entry = root / "index.js"
        os.symlink(ENTRY, entry)
    if copy_app:
        (root / "app.js").write_bytes(APP.read_bytes())
    else:
        os.symlink(APP, root / "app.js")
    os.symlink(LOADER, root / "npm-loader.js")
    return entry


def main() -> int:
    if not BUILDER.is_file():
        raise SystemExit(f"build ozma-chat-graph first: {BUILDER}")
    for required in (ENTRY, APP, LOADER, PACKAGE_JSON, RUNTIME):
        if not required.is_file():
            raise SystemExit(f"pinned source fixture missing: {required}")

    checks: dict[str, object] = {}

    checked = run_extract("--check", "--output", str(GRAPH))
    if checked.returncode != 0:
        raise SystemExit(f"graph check failed: {checked.stderr.strip()}")
    summary = json.loads(checked.stdout)
    expected_sha = hashlib.sha256(GRAPH.read_bytes()).hexdigest()
    if summary.get("sha256") != expected_sha:
        raise SystemExit("extraction --check digest disagrees with checked-in graph")
    checks["graph_check"] = expected_sha

    with tempfile.TemporaryDirectory(prefix="ozma-chat-profile-negative-") as raw:
        temp = Path(raw)

        # Altered index.js bytes must never produce a graph for a new pin.
        tampered_dir = temp / "tampered-index"
        tampered = linked_fixture(tampered_dir, copy_index=True)
        os.symlink(PACKAGE_JSON, tampered_dir / "package.json")
        (tampered_dir / "prebuilds/linux-x64").mkdir(parents=True)
        os.symlink(RUNTIME, tampered_dir / "prebuilds/linux-x64/runtime.node")
        with tampered.open("r+b") as stream:
            stream.seek(-1, os.SEEK_END)
            last = stream.read(1)
            stream.seek(-1, os.SEEK_END)
            stream.write(bytes([last[0] ^ 0x01]))
        tampered_out = tampered_dir / "graph.json"
        rejected = run_extract("--entry", str(tampered), "--output", str(tampered_out))
        if rejected.returncode == 0 or tampered_out.exists():
            raise SystemExit("altered index.js unexpectedly produced a graph")
        if "index.js SHA-256" not in rejected.stderr:
            raise SystemExit(f"unexpected altered-index rejection: {rejected.stderr.strip()}")
        checks["altered_index_rejected"] = True

        # Altered npm-loader.js payload pin must be rejected independently.
        altered_loader_dir = temp / "altered-npm-loader"
        altered_loader_entry = linked_fixture(altered_loader_dir)
        os.symlink(PACKAGE_JSON, altered_loader_dir / "package.json")
        (altered_loader_dir / "prebuilds/linux-x64").mkdir(parents=True)
        os.symlink(RUNTIME, altered_loader_dir / "prebuilds/linux-x64/runtime.node")
        (altered_loader_dir / "npm-loader.js").unlink()
        (altered_loader_dir / "npm-loader.js").write_bytes(
            b"altered npm-loader payload\n"
        )
        altered_loader_out = altered_loader_dir / "graph.json"
        rejected = run_extract(
            "--entry", str(altered_loader_entry), "--output", str(altered_loader_out)
        )
        if rejected.returncode == 0 or altered_loader_out.exists():
            raise SystemExit("altered npm-loader.js unexpectedly produced a graph")
        if "npm-loader.js SHA-256" not in rejected.stderr:
            raise SystemExit(
                f"unexpected altered-loader rejection: {rejected.stderr.strip()}"
            )
        checks["altered_npm_loader_rejected"] = True

        # Missing npm-loader.js must also be rejected.
        missing_loader_dir = temp / "missing-npm-loader"
        missing_loader_entry = linked_fixture(missing_loader_dir)
        os.symlink(PACKAGE_JSON, missing_loader_dir / "package.json")
        (missing_loader_dir / "prebuilds/linux-x64").mkdir(parents=True)
        os.symlink(RUNTIME, missing_loader_dir / "prebuilds/linux-x64/runtime.node")
        (missing_loader_dir / "npm-loader.js").unlink()
        missing_loader_out = missing_loader_dir / "graph.json"
        rejected = run_extract(
            "--entry", str(missing_loader_entry), "--output", str(missing_loader_out)
        )
        if rejected.returncode == 0 or missing_loader_out.exists():
            raise SystemExit("missing npm-loader.js unexpectedly produced a graph")
        if "alternate entry not found" not in rejected.stderr:
            raise SystemExit(
                f"unexpected missing-loader rejection: {rejected.stderr.strip()}"
            )
        checks["missing_npm_loader_rejected"] = True

        # Altered app.js payload must be rejected independently.
        altered_app_dir = temp / "altered-app"
        altered_app = linked_fixture(altered_app_dir)
        os.symlink(PACKAGE_JSON, altered_app_dir / "package.json")
        (altered_app_dir / "prebuilds/linux-x64").mkdir(parents=True)
        os.symlink(RUNTIME, altered_app_dir / "prebuilds/linux-x64/runtime.node")
        (altered_app_dir / "app.js").unlink()
        (altered_app_dir / "app.js").write_bytes(b"altered app payload\n")
        altered_app_out = altered_app_dir / "graph.json"
        rejected = run_extract(
            "--entry", str(altered_app), "--output", str(altered_app_out)
        )
        if rejected.returncode == 0 or altered_app_out.exists():
            raise SystemExit("altered app.js unexpectedly produced a graph")
        if "app.js SHA-256" not in rejected.stderr:
            raise SystemExit(f"unexpected altered-app rejection: {rejected.stderr.strip()}")
        checks["altered_app_rejected"] = True

        # Altered package.json/version must be rejected.
        other_dir = temp / "other-package"
        other_entry = linked_fixture(other_dir)
        package = json.loads(PACKAGE_JSON.read_text(encoding="utf-8"))
        package["version"] = "1.0.64"
        (other_dir / "package.json").write_text(
            json.dumps(package) + "\n", encoding="utf-8"
        )
        (other_dir / "prebuilds/linux-x64").mkdir(parents=True)
        os.symlink(RUNTIME, other_dir / "prebuilds/linux-x64/runtime.node")
        other_out = other_dir / "graph.json"
        rejected = run_extract("--entry", str(other_entry), "--output", str(other_out))
        if rejected.returncode == 0 or other_out.exists():
            raise SystemExit("altered package.json unexpectedly produced a graph")
        if "package.json SHA-256" not in rejected.stderr:
            raise SystemExit(f"unexpected package rejection: {rejected.stderr.strip()}")
        checks["altered_package_rejected"] = True

        # Altered loaded runtime.node asset must be rejected.
        runtime_dir = temp / "altered-runtime"
        runtime_entry = linked_fixture(runtime_dir)
        os.symlink(PACKAGE_JSON, runtime_dir / "package.json")
        (runtime_dir / "prebuilds/linux-x64").mkdir(parents=True)
        (runtime_dir / "prebuilds/linux-x64/runtime.node").write_bytes(
            b"altered runtime.node asset\n"
        )
        runtime_out = runtime_dir / "graph.json"
        rejected = run_extract(
            "--entry", str(runtime_entry), "--output", str(runtime_out)
        )
        if rejected.returncode == 0 or runtime_out.exists():
            raise SystemExit("altered runtime.node unexpectedly produced a graph")
        if "runtime.node SHA-256" not in rejected.stderr:
            raise SystemExit(f"unexpected runtime rejection: {rejected.stderr.strip()}")
        checks["altered_runtime_rejected"] = True

        # Missing runtime.node must also be rejected.
        missing_dir = temp / "missing-runtime"
        missing_entry = linked_fixture(missing_dir)
        os.symlink(PACKAGE_JSON, missing_dir / "package.json")
        missing_out = missing_dir / "graph.json"
        rejected = run_extract(
            "--entry", str(missing_entry), "--output", str(missing_out)
        )
        if rejected.returncode == 0 or missing_out.exists():
            raise SystemExit("missing runtime.node unexpectedly produced a graph")
        if "runtime.node asset not found" not in rejected.stderr:
            raise SystemExit(f"unexpected missing-runtime rejection: {rejected.stderr.strip()}")
        checks["missing_runtime_rejected"] = True

    print(json.dumps(checks, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
