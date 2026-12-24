#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Verify pinned SDK/media/I5 inputs and provenance in the qualification crate."""
from __future__ import annotations

import hashlib
import json
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]          # .../ozma-media-intent/qualification
PARENT = ROOT.parent                                 # .../ozma-media-intent
REPO = PARENT.parent                                 # .../ozma-integration-20261218
SDK = REPO.parent / "ozma-sdk-coherence"

SDK_COMMIT = "ac4f7cd7e59e2b2618de3bbd8f42f87f1bab5144"
SDK_BLOB = "72226f07e7bf1b7bdb32393dd481de8127b452bc"
SDK_PATH = "rust/ozma-interaction/src/interface_intent.rs"

EXPECTED = {
    ROOT / "sdk/interface_intent.rs": "93009c1484eaaac9c541c220691d8c0738b0e4e9c193038c0e0c3acfc74f7b63",
    ROOT / "sdk/LICENSE-MIT": "ced3c8d4e041ca3920abb09d692d804f4ed7cd3cb6dd3bf8f21e5409c093f7b8",
    REPO / "docs/media-migration/i5-readiness-vectors.json": "741fafa02588be6f79161df77ce0923e4d8ae8a27426756ba6db60fc1afe014a",
    PARENT / "spec/media-interface-intent.json": "e2f91805e6a8a4f4365376fd8b4dcb2f023af954387ea4eb4f4c431af62cc9e8",
    PARENT / "spec/media-predicate-vocabulary.json": "984665ec4b705307eda8029bfc21f7287bc8bb262dcc3dc6a509e7040eae0974",
    PARENT / "spec/media-application-ir.json": "2ba9064dad00feeddcd1ba91ae5bfeef12ca5ec07063f19085a939f041b80cc2",
    PARENT / "spec/schemas/interface-intent-draft-1.schema.json": "fe002dbf9c4422eed9541f9123bcf3738dca47e2364264107853f1e40b78342f",
    PARENT / "spec/schemas/interface-predicate-v1.schema.json": "c9f7ae931c40d8f8cb412bc6715c21028239e3ab3e53701ecc7ef3ee829060d4",
    PARENT / "spec/schemas/application-draft-1.schema.json": "9ba9863732e9dbac3eb610251425da44763473249d80417992fae6a47cda33a4",
}


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def git(*args: str) -> bytes:
    return subprocess.run(
        ["git", "-C", str(SDK), *args], check=True, capture_output=True
    ).stdout


def main() -> int:
    for path, expected in EXPECTED.items():
        actual = sha256(path)
        if actual != expected:
            print(f"provenance mismatch: {path} {actual} != {expected}", file=sys.stderr)
            return 1
    assert (ROOT / "sdk/interface_intent.rs").read_bytes() == git("show", f"{SDK_COMMIT}:{SDK_PATH}")
    # The authoritative I5 corpus lives in docs/ and is embedded directly;
    # this crate must not keep a second copy that could drift.
    assert not (ROOT / "fixtures/i5-readiness-vectors.json").exists()
    vectors_path = REPO / "docs/media-migration/i5-readiness-vectors.json"
    vectors = json.loads(vectors_path.read_text(encoding="utf-8"))
    assert len(vectors["cases"]) == 13
    assert vectors["status"] == "reference-only"
    lib_rs = (ROOT / "src/lib.rs").read_text(encoding="utf-8")
    assert '../../../docs/media-migration/i5-readiness-vectors.json' in lib_rs
    assert "fixtures/i5-readiness-vectors.json" not in lib_rs
    if (SDK / ".git").exists():
        main_ref = git("rev-parse", "main").decode().strip()
        blob = git("rev-parse", f"{SDK_COMMIT}:{SDK_PATH}").decode().strip()
        assert blob == SDK_BLOB, (blob, SDK_BLOB)
        if main_ref == SDK_COMMIT:
            # Confirm the pinned file has not drifted on main from the copy.
            assert (ROOT / "sdk/interface_intent.rs").read_bytes() == git("show", f"main:{SDK_PATH}")
        print(f"provenance ok: sdk main {main_ref} pinned {SDK_COMMIT} blob {blob}")
    else:
        print("provenance ok: pinned hashes verified; SDK git checkout unavailable")
    # Parent locks are intentionally untouched by this nested crate.
    parent_lock = PARENT / "Cargo.lock"
    assert parent_lock.is_file()
    assert "[dependencies]\nserde_json" in (ROOT / "Cargo.toml").read_text(encoding="utf-8")
    print("provenance ok: all pinned media declarations, schemas and I5 vectors match")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
