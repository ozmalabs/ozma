#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Verify pinned SDK/media/I5 inputs and provenance in the qualification crate."""
from __future__ import annotations

import hashlib
import json
import os
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]          # .../ozma-media-intent/qualification
PARENT = ROOT.parent                                 # .../ozma-media-intent
REPO = PARENT.parent                                 # .../ozma-integration-20261218
DEFAULT_SDK = REPO.parent / "ozma-sdk-coherence"
SDK_ENV = "OZMA_SDK_COHERENCE"

SDK_COMMIT = "ac4f7cd7e59e2b2618de3bbd8f42f87f1bab5144"
SDK_BLOB = "72226f07e7bf1b7bdb32393dd481de8127b452bc"
SDK_PATH = "rust/ozma-interaction/src/interface_intent.rs"
SDK_LOCAL_COPY = ROOT / "sdk/interface_intent.rs"

EXPECTED = {
    SDK_LOCAL_COPY: "93009c1484eaaac9c541c220691d8c0738b0e4e9c193038c0e0c3acfc74f7b63",
    ROOT / "sdk/LICENSE-MIT": "ced3c8d4e041ca3920abb09d692d804f4ed7cd3cb6dd3bf8f21e5409c093f7b8",
    REPO / "docs/media-migration/i5-readiness-vectors.json": "741fafa02588be6f79161df77ce0923e4d8ae8a27426756ba6db60fc1afe014a",
    PARENT / "spec/media-interface-intent.json": "e2f91805e6a8a4f4365376fd8b4dcb2f023af954387ea4eb4f4c431af62cc9e8",
    PARENT / "spec/media-predicate-vocabulary.json": "984665ec4b705307eda8029bfc21f7287bc8bb262dcc3dc6a509e7040eae0974",
    PARENT / "spec/media-application-ir.json": "2ba9064dad00feeddcd1ba91ae5bfeef12ca5ec07063f19085a939f041b80cc2",
    PARENT / "spec/schemas/interface-intent-draft-1.schema.json": "fe002dbf9c4422eed9541f9123bcf3738dca47e2364264107853f1e40b78342f",
    PARENT / "spec/schemas/interface-predicate-v1.schema.json": "c9f7ae931c40d8f8cb412bc6715c21028239e3ab3e53701ecc7ef3ee829060d4",
    PARENT / "spec/schemas/application-draft-1.schema.json": "9ba9863732e9dbac3eb610251425da44763473249d80417992fae6a47cda33a4",
}


class ProvenanceError(RuntimeError):
    """Provenance verification failed closed."""


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ProvenanceError(message)


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def run_command(args: list[str]) -> bytes:
    try:
        return subprocess.run(
            args, check=True, capture_output=True
        ).stdout
    except FileNotFoundError as error:
        raise ProvenanceError(f"required executable not found: {args[0]}") from error
    except subprocess.CalledProcessError as error:
        stderr = error.stderr.decode("utf-8", "replace").strip()
        stdout = error.stdout.decode("utf-8", "replace").strip()
        detail = stderr or stdout or f"exit status {error.returncode}"
        raise ProvenanceError(f"command failed: {' '.join(args)}: {detail}") from error


def git(checkout: Path, *args: str) -> bytes:
    return run_command(["git", "-C", str(checkout), *args])


def git_blob_id(path: Path) -> str:
    blob = run_command(
        ["git", "hash-object", "--no-filters", "--", str(path)]
    ).decode("utf-8", "replace").strip()
    require(
        len(blob) == 40 and all(ch in "0123456789abcdef" for ch in blob),
        f"unexpected git hash-object output for {path}: {blob!r}",
    )
    return blob


def select_checkout() -> tuple[Path | None, str]:
    if SDK_ENV in os.environ:
        raw = os.environ[SDK_ENV]
        require(
            bool(raw.strip()),
            f"{SDK_ENV} is set but empty; an explicit SDK checkout is required",
        )
        checkout = Path(raw).expanduser()
        require(
            checkout.exists(),
            f"{SDK_ENV}={raw} does not exist; explicit SDK checkout verification failed",
        )
        return checkout, f"{SDK_ENV}={raw}"
    if DEFAULT_SDK.exists():
        return DEFAULT_SDK, "auto-detected sibling"
    return None, "absent"


def verify_checkout(checkout: Path, origin: str) -> str:
    require(
        checkout.is_dir(),
        f"{origin} SDK checkout is not a directory: {checkout}",
    )
    try:
        work_tree = git(checkout, "rev-parse", "--is-inside-work-tree").decode(
            "utf-8", "replace"
        ).strip()
    except ProvenanceError as error:
        raise ProvenanceError(
            f"{origin} path is not a git checkout work tree: {checkout}: {error}"
        ) from error
    require(
        work_tree == "true",
        f"{origin} path is not a git checkout work tree: {checkout}",
    )

    # Require the pinned commit object, not a particular branch or HEAD.
    # Detached HEAD checkouts are supported and `main` is never required.
    try:
        commit_type = git(checkout, "cat-file", "-t", SDK_COMMIT).decode(
            "utf-8", "replace"
        ).strip()
    except ProvenanceError as error:
        raise ProvenanceError(
            f"{origin} checkout {checkout} lacks pinned SDK commit {SDK_COMMIT}: {error}"
        ) from error
    require(
        commit_type == "commit",
        f"{origin} checkout {checkout} pinned object {SDK_COMMIT} is {commit_type!r}, not a commit",
    )

    pinned_blob = git(
        checkout, "rev-parse", f"{SDK_COMMIT}:{SDK_PATH}"
    ).decode("utf-8", "replace").strip()
    require(
        pinned_blob == SDK_BLOB,
        f"{origin} checkout {checkout} pinned blob {pinned_blob} != {SDK_BLOB}",
    )
    pinned_bytes = git(checkout, "show", f"{SDK_COMMIT}:{SDK_PATH}")
    local_bytes = SDK_LOCAL_COPY.read_bytes()
    require(
        pinned_bytes == local_bytes,
        f"{origin} checkout {checkout} git show {SDK_COMMIT}:{SDK_PATH} "
        "differs from qualification/sdk/interface_intent.rs",
    )
    return pinned_blob


def verify_local_inputs() -> None:
    for path, expected in EXPECTED.items():
        require(path.is_file(), f"missing pinned input: {path}")
        actual = sha256(path)
        require(
            actual == expected,
            f"provenance mismatch: {path} {actual} != {expected}",
        )

    # The pinned SDK copy in the repository always carries the pinned git blob
    # ID, even when no external SDK checkout is available offline.
    local_blob = git_blob_id(SDK_LOCAL_COPY)
    require(
        local_blob == SDK_BLOB,
        f"local SDK copy git blob {local_blob} != pinned {SDK_BLOB}",
    )

    # The authoritative I5 corpus lives in docs/ and is embedded directly;
    # this crate must not keep a second copy that could drift.
    require(
        not (ROOT / "fixtures/i5-readiness-vectors.json").exists(),
        "unexpected duplicate I5 corpus at qualification/fixtures/i5-readiness-vectors.json",
    )
    vectors_path = REPO / "docs/media-migration/i5-readiness-vectors.json"
    vectors = json.loads(vectors_path.read_text(encoding="utf-8"))
    require(
        len(vectors["cases"]) == 13,
        f"expected 13 I5 readiness cases, found {len(vectors['cases'])}",
    )
    require(
        vectors["status"] == "reference-only",
        f"unexpected I5 readiness corpus status: {vectors['status']!r}",
    )
    lib_rs = (ROOT / "src/lib.rs").read_text(encoding="utf-8")
    require(
        "../../../docs/media-migration/i5-readiness-vectors.json" in lib_rs,
        "src/lib.rs does not embed the authoritative docs I5 readiness corpus",
    )
    require(
        "fixtures/i5-readiness-vectors.json" not in lib_rs,
        "src/lib.rs references a duplicate local I5 readiness fixture",
    )

    # Parent locks are intentionally untouched by this nested crate.
    parent_lock = PARENT / "Cargo.lock"
    require(parent_lock.is_file(), f"missing parent Cargo.lock: {parent_lock}")
    require(
        "[dependencies]\nserde_json"
        in (ROOT / "Cargo.toml").read_text(encoding="utf-8"),
        "qualification Cargo.toml no longer pins serde_json in [dependencies]",
    )


def main() -> int:
    try:
        verify_local_inputs()
        checkout, origin = select_checkout()
        if checkout is None:
            print(
                "provenance ok: pinned SHA-256 digests, git blob ID and I5 inputs "
                "verified offline; SDK checkout absent"
            )
        else:
            blob = verify_checkout(checkout, origin)
            print(
                f"provenance ok: {origin} checkout {checkout} pinned {SDK_COMMIT} "
                f"blob {blob}; git show matches local copy"
            )
        print("provenance ok: all pinned media declarations, schemas and I5 vectors match")
        return 0
    except ProvenanceError as error:
        print(f"provenance error: {error}", file=sys.stderr)
        return 1
    except Exception as error:  # fail closed on malformed or missing inputs
        print(f"provenance error: {type(error).__name__}: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
