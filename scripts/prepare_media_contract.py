#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Prepare an isolated, reviewable media-contract candidate from the live tree.

This script never modifies the checkout.  It snapshots the current integrated
controller sources, M0 fixtures, generator scripts and media contract inputs
into a temporary copy, runs the real A3 generators and ``manifest_gen.py`` in
that copy, and writes only below ``--out``.

The candidate is deliberately not a release action: it does not sign anything,
does not promote ABI 1.6 features the generator does not implement, does not
overwrite ``capabilities/`` or ``docs/controller-migration/``, and makes no
network or live-provider calls.

Reproducible command (from the repository root)::

    python3 scripts/prepare_media_contract.py \
        --out /tmp/opencode/media-contract-candidate

Optional conditional receiver, candidate core+media ABI 1.6, and M0 recapture
evidence::

    python3 scripts/prepare_media_contract.py \
        --out /tmp/opencode/media-contract-candidate \
        --recapture-m0 \
        --media-abi16-candidate \
        --receiver-device-id ozma-candidate-kodi-receiver

When ``controller/media_playback_config.py`` and
``controller/media_receiver_api.py`` are present, a separate opt-in workdir is
generated with the synthetic ``OZMA_MEDIA_KODI_DEVICE_ID`` in an otherwise
stripped provider environment; default and opt-in scopes remain separate.
``--recapture-m0`` additionally runs ``capture.py`` and ``capture.py --check``
inside isolated candidate copies (never in the checkout) and writes verified
recaptured fixtures below ``candidate/recaptured-m0/``.
``--media-abi16-candidate`` runs the generator's candidate-only ABI 1.6 mode
into a temporary empty output and captures candidate core+media artifacts
together without changing repository defaults.

Outputs below ``--out``:

  report.json                  machine-readable hashes, diagnostics and gaps
  report.md                    human-readable summary
  candidate/                   isolated default candidate artifacts/inputs
  candidate/opt-in/            isolated receiver opt-in candidate (when modules exist)
  candidate/recaptured-m0/     isolated M0 recapture per variant (when requested)
  logs/                        stdout/stderr from every generator command
  logs/opt-in/                 opt-in generator command output (when run)
  logs/recapture-<variant>/    capture.py and --check output (when requested)

The report pins the observed controller inventory hash, git HEAD and per-file
hashes from the snapshot, so evidence stays tied to one observed tree even when
other agents continue editing ``controller/``.
"""

from __future__ import annotations

import argparse
import ast
import difflib
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

REPORT_SCHEMA = "ozma.media-contract-candidate/1"
PROVENANCE_SCHEMA = "ozma.controller-migration.fixture-provenance/1"
SKIP_CONTROLLER_PARTS = {"tests", "__pycache__", "node_modules"}
DEFAULT_REQUIRED_ABI_MINOR = 6
# Bounded isolated retries after exact line-only dropped_edges repairs; the
# first attempt is not a retry, so at most this many repair/retry cycles run.
MAX_GENERIC_ALL_REPAIR_RETRIES = 4

# Candidate reviewed ownership rows for controller modules currently absent
# from the A3 module table.  Each addition is isolated in the temporary copy
# and recorded in candidate/patches/ for human review; the real A3 table is
# never edited by this script.
CANDIDATE_MODULE_ROWS: dict[str, tuple[str, str]] = {
    "core_node_http": (
        "core",
        "candidate reviewed input: bounded controller core registered-node HTTP gateway client",
    ),
    "media_owner_trace": (
        "media",
        "candidate reviewed input: media owner-trace reference model (I5 fixture, not a runtime adapter)",
    ),
    "media_playback": (
        "media",
        "candidate reviewed input: process-local playback owner session registry",
    ),
    "media_playback_sqlite": (
        "media",
        "candidate reviewed input: opt-in SQLite playback owner session registry",
    ),
    "media_receiver_owner": (
        "media",
        "candidate reviewed input: remote Kodi playback owner adapter over media_playback/media_router",
    ),
    "media_playback_config": (
        "media",
        "candidate reviewed input: playback/owner configuration shared by receiver and API routes",
    ),
    "media_receiver_api": (
        "media",
        "candidate reviewed input: conditional configured-receiver playback/control router",
    ),
    "media_discovery_config": (
        "media",
        "candidate reviewed input: media-owned Seerr discovery settings and principal binding",
    ),
    "media_hls_jobs": (
        "media",
        "candidate reviewed input: media-owned asynchronous HLS preparation job queue",
    ),
}

RECEIVER_MODULES = ("media_playback_config.py", "media_receiver_api.py")
DEFAULT_RECEIVER_DEVICE_ID = "ozma-candidate-kodi-receiver"
ISOLATED_ENV_PREFIXES = (
    "OZMA_MEDIA_", "OZMA_KODI_", "OZMA_JELLYFIN_", "OZMA_SEERR_", "OZMA_RADARR_",
    "OZMA_HA_", "OZMA_TV_",
)

# Opt-in receiver routes and their default/opt-in expectations.  The routes are
# registered only when OZMA_MEDIA_KODI_DEVICE_ID is configured, so the default
# candidate must not contain them and the isolated opt-in candidate must
# derive the scopes below from the real generator.
EXPECTED_RECEIVER_ROUTES: dict[tuple[str, str], dict[str, str]] = {
    ("GET", "/api/v1/media/receiver"): {"scope": "read"},
    ("POST", "/api/v1/media/receiver/play"): {"scope": "write"},
    ("POST", "/api/v1/media/receiver/control"): {"scope": "write"},
}

# New viewer-bound routes and the scopes recorded in
# docs/media-migration/playback-inventory.md.  The candidate derives the real
# values from the generator; these are only the comparison expectations.
EXPECTED_NEW_ROUTES: dict[tuple[str, str], dict[str, str]] = {
    ("GET", "/api/v1/media/continue-watching"): {
        "handler": "list_media_continue_watching",
        "scope": "read",
    },
    ("GET", "/api/v1/media/playback"): {
        "handler": "read_media_playback_session",
        "scope": "read",
    },
    ("POST", "/api/v1/media/playback/open"): {
        "handler": "open_media_playback_session",
        "scope": "write",
    },
    ("POST", "/api/v1/media/playback/event"): {
        "handler": "record_media_playback_event",
        "scope": "write",
    },
    ("GET", "/api/v1/media/hls-jobs/{job_id}"): {
        "handler": "get_media_hls_job",
        "scope": "read",
    },
}

OPTIONAL_DOC_FILES = (
    "docs/controller-capability-migration-plan.md",
    "docs/media-fulfilment-plan.md",
    "docs/media-migration-operations.md",
    "docs/media-migration/i5-readiness-vectors.json",
    "docs/controller-migration/core-replay/baseline/provenance.json",
)


class CandidateError(RuntimeError):
    """Fatal preparation error (bad arguments or unusable snapshot)."""


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str | None:
    try:
        return sha256_bytes(path.read_bytes())
    except OSError:
        return None


def dump_json(value: Any) -> str:
    return json.dumps(value, indent=2, ensure_ascii=False) + "\n"


def _read_text(path: Path) -> str | None:
    try:
        return path.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError):
        return None


def _write_file(path: Path, data: bytes) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)


def _copy_bytes(src: Path, dst: Path) -> bytes | None:
    try:
        data = src.read_bytes()
    except OSError:
        return None
    _write_file(dst, data)
    return data


def _controller_relative_files(root: Path) -> list[Path]:
    controller = root / "controller"
    if not controller.is_dir():
        raise CandidateError(f"controller directory is missing below {root}")
    files = []
    for path in sorted(controller.rglob("*.py")):
        rel = path.relative_to(controller)
        if any(part in SKIP_CONTROLLER_PARTS for part in rel.parts):
            continue
        files.append(rel)
    return files


def controller_inventory_from_snapshot(workdir: Path) -> tuple[str, int, list[dict[str, str]]]:
    """Compute capability_map.inventory()'s hash over copied controller files."""
    controller = workdir / "controller"
    rows: list[tuple[str, str]] = []
    for rel in _controller_relative_files(workdir):
        path = controller / rel
        digest = sha256_bytes(path.read_bytes())
        rows.append((path.relative_to(workdir).as_posix(), digest))
    blob = "".join(f"{name}\t{digest}\n" for name, digest in sorted(rows)).encode()
    files = [{"path": name, "sha256": digest} for name, digest in sorted(rows)]
    return sha256_bytes(blob), len(rows), files


def _git_info(repo: Path) -> dict[str, Any]:
    info: dict[str, Any] = {"head": None, "git_dir": None}
    try:
        head = subprocess.run(
            ["git", "-C", str(repo), "rev-parse", "HEAD"],
            check=True, capture_output=True, text=True, timeout=10,
        ).stdout.strip()
        if re.fullmatch(r"[0-9a-f]{40}", head):
            info["head"] = head
        git_dir = subprocess.run(
            ["git", "-C", str(repo), "rev-parse", "--absolute-git-dir"],
            check=True, capture_output=True, text=True, timeout=10,
        ).stdout.strip()
        if git_dir and Path(git_dir).is_dir():
            info["git_dir"] = git_dir
    except (OSError, subprocess.SubprocessError):
        pass
    return info


def _snapshot_copy_tree(src: Path, dst: Path, *, exclude_dirs: set[str] = frozenset(),
                        exclude_names: set[str] = frozenset()) -> None:
    if not src.exists():
        return
    for path in sorted(src.rglob("*")):
        rel = path.relative_to(src)
        if any(part in exclude_dirs for part in rel.parts):
            continue
        if path.is_dir():
            continue
        if path.name in exclude_names and len(rel.parts) == 1:
            continue
        data = _copy_bytes(path, dst / rel)
        if data is None:
            raise CandidateError(f"cannot read snapshot input {path}")


def snapshot_repo(repo: Path, workdir: Path) -> dict[str, Any]:
    """Copy the inputs needed by A3/manifest_gen/check into an isolated tree.

    Every file is read once; its digest and copied bytes are the same snapshot.
    """
    rel_controller = _controller_relative_files(repo)
    controller_hashes: dict[str, str] = {}
    for rel in rel_controller:
        src = repo / "controller" / rel
        data = src.read_bytes()
        dst = workdir / "controller" / rel
        _write_file(dst, data)
        controller_hashes[f"controller/{rel.as_posix()}"] = sha256_bytes(data)

    inventory_lines = []
    for rel in rel_controller:
        name = f"controller/{rel.as_posix()}"
        inventory_lines.append(f"{name}\t{controller_hashes[name]}\n")
    observed_inventory = sha256_bytes("".join(sorted(inventory_lines)).encode())

    copied_hashes: dict[str, str] = {}
    for rel in (
        "docs/openapi-controller.json",
        "scripts/gen-controller-openapi.py",
        "scripts/check_media_cutover.py",
    ):
        src = repo / rel
        if not src.exists():
            continue
        data = _copy_bytes(src, workdir / rel)
        assert data is not None
        copied_hashes[rel] = sha256_bytes(data)

    _snapshot_copy_tree(repo / "docs" / "controller-migration", workdir / "docs" / "controller-migration")
    _snapshot_copy_tree(repo / "docs" / "media-migration" / "m0", workdir / "docs" / "media-migration" / "m0")
    _snapshot_copy_tree(
        repo / "tools" / "controller_migration",
        workdir / "tools" / "controller_migration",
        exclude_dirs={"__pycache__"},
    )
    _snapshot_copy_tree(
        repo / "capabilities",
        workdir / "capabilities",
        exclude_dirs={"__pycache__"},
    )
    for rel in OPTIONAL_DOC_FILES:
        src = repo / rel
        if src.exists():
            data = _copy_bytes(src, workdir / rel)
            assert data is not None
            copied_hashes[rel] = sha256_bytes(data)
    _snapshot_copy_tree(
        repo / "ozma-media-probe",
        workdir / "ozma-media-probe",
        exclude_dirs={"target", "__pycache__"},
    )
    for rel in (
        "tools/controller_migration/capability_map.py",
        "tools/controller_migration/ownership_map.py",
        "tools/controller_migration/callback_graph.py",
        "tools/controller_migration/openapi_working_tree.py",
        "tools/controller_migration/manifest_gen.py",
        "docs/media-migration/m0/capture.py",
        "docs/media-migration/m0/README.md",
        "capabilities/media/overrides.json",
        "capabilities/core/overrides.json",
        "capabilities/core/core.json",
        "capabilities/media/fixtures/PROVENANCE.json",
        "capabilities/media/manifest.json",
        "capabilities/media/contract.md",
        "capabilities/media/contract.schema.json",
        "capabilities/media/inventory.json",
        "capabilities/media/SIGNOFF.md",
        "capabilities/index.json",
        "capabilities/local-policy.json",
        "capabilities/BLOCKERS.md",
    ):
        path = workdir / rel
        if path.is_file():
            copied_hashes[rel] = sha256_bytes(path.read_bytes())
    for base, pattern in (
        ("docs/controller-migration", "*.json"),
        ("docs/controller-migration", "*.md"),
        ("docs/media-migration/m0/fixtures", "*.json"),
        ("capabilities/media/fixtures/m0", "*.json"),
    ):
        directory = workdir / base
        if not directory.is_dir():
            continue
        for path in sorted(directory.glob(pattern)):
            rel = path.relative_to(workdir).as_posix()
            copied_hashes[rel] = sha256_bytes(path.read_bytes())

    # Remove stale index/local-policy from the candidate copy so manifest_gen
    # produces an index containing only this isolated candidate capability.
    # Their source hashes stay pinned in input_hashes above.
    for rel in ("capabilities/index.json", "capabilities/local-policy.json"):
        try:
            (workdir / rel).unlink()
        except FileNotFoundError:
            pass

    git = _git_info(repo)
    return {
        "observed_controller_inventory_sha256": observed_inventory,
        "observed_controller_file_count": len(rel_controller),
        "controller_file_hashes": controller_hashes,
        "input_hashes": copied_hashes,
        "git": git,
    }


def _run(cmd: list[str], cwd: Path, env: dict[str, str] | None, timeout: int = 180) -> dict[str, Any]:
    started = datetime.now(timezone.utc).isoformat()
    try:
        proc = subprocess.run(
            cmd, cwd=str(cwd), env=env, text=True, capture_output=True, timeout=timeout,
        )
        return {
            "cmd": cmd,
            "started_utc": started,
            "returncode": proc.returncode,
            "stdout": proc.stdout,
            "stderr": proc.stderr,
        }
    except subprocess.TimeoutExpired as exc:
        return {
            "cmd": cmd,
            "started_utc": started,
            "returncode": None,
            "stdout": exc.stdout or "",
            "stderr": (exc.stderr or "") + f"\ntimeout after {timeout}s",
        }
    except OSError as exc:
        return {
            "cmd": cmd,
            "started_utc": started,
            "returncode": None,
            "stdout": "",
            "stderr": f"{type(exc).__name__}: {exc}",
        }


def _run_env(
    git_dir: str | None, *, receiver_device_id: str | None = None,
) -> dict[str, str]:
    """Isolated subprocess environment: no ambient provider credentials/paths.

    The only media receiver setting injected is the synthetic
    OZMA_MEDIA_KODI_DEVICE_ID for opt-in receiver route generation/capture.
    """
    env = dict(os.environ)
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    env.pop("PYTHONPATH", None)
    for key in tuple(env):
        if key.startswith(ISOLATED_ENV_PREFIXES):
            env.pop(key, None)
    if git_dir:
        env["GIT_DIR"] = git_dir
    if receiver_device_id:
        env["OZMA_MEDIA_KODI_DEVICE_ID"] = receiver_device_id
    return env


def parse_module_table_keys(text: str) -> set[str]:
    """Top-level keys of the literal MODULE_TABLE dict in capability_map.py."""
    tree = ast.parse(text)
    for node in tree.body:
        if isinstance(node, ast.AnnAssign):
            target, value = node.target, node.value
        elif isinstance(node, ast.Assign) and len(node.targets) == 1:
            target, value = node.targets[0], node.value
        else:
            continue
        if isinstance(target, ast.Name) and target.id == "MODULE_TABLE" and isinstance(value, ast.Dict):
            return {
                key.value for key in value.keys
                if isinstance(key, ast.Constant) and isinstance(key.value, str)
            }
    raise CandidateError("capability_map.py: MODULE_TABLE literal not found")


def controller_module_heads(workdir: Path) -> set[str]:
    heads: set[str] = set()
    controller = workdir / "controller"
    for path in sorted(controller.rglob("*.py")):
        rel = path.relative_to(controller)
        if any(part in SKIP_CONTROLLER_PARTS for part in rel.parts):
            continue
        heads.add(rel.parts[0].removesuffix(".py") if len(rel.parts) == 1 else rel.parts[0])
    return heads


def derive_module_rows(workdir: Path, existing_keys: set[str]) -> tuple[dict[str, dict[str, str]], list[str]]:
    missing = sorted(controller_module_heads(workdir) - existing_keys)
    rows: dict[str, dict[str, str]] = {}
    unresolved: list[str] = []
    for module in missing:
        if module in CANDIDATE_MODULE_ROWS:
            owner, reason = CANDIDATE_MODULE_ROWS[module]
            source = "explicit-reviewed-candidate"
        elif module.startswith("media_"):
            owner, reason = "media", "inferred candidate prefix rule media_* -> media (needs review)"
            source = "inferred-prefix"
        elif module.startswith("core_"):
            owner, reason = "core", "inferred candidate prefix rule core_* -> core (needs review)"
            source = "inferred-prefix"
        else:
            unresolved.append(module)
            continue
        rows[module] = {"owner": owner, "reason": reason, "source": source}
    return rows, unresolved


def patch_capability_map(workdir: Path, rows: dict[str, dict[str, str]]) -> dict[str, Any]:
    path = workdir / "tools" / "controller_migration" / "capability_map.py"
    original = _read_text(path)
    if original is None:
        raise CandidateError("snapshot capability_map.py missing")
    needle = "MODULE_TABLE: dict[str, tuple[str, str]] = {\n"
    if needle not in original:
        raise CandidateError("capability_map.py: MODULE_TABLE header not found")
    lines = []
    for module in sorted(rows):
        owner = rows[module]["owner"]
        reason = rows[module]["reason"].replace('"', '\\"')
        lines.append(f'    "{module}": ("{owner}", "{reason}"),\n')
    patched = original.replace(needle, needle + "".join(lines), 1)
    # Do not write when there are no rows: candidate equals input.
    if rows:
        path.write_text(patched, encoding="utf-8")
    diff = "".join(difflib.unified_diff(
        original.splitlines(keepends=True),
        patched.splitlines(keepends=True),
        fromfile="a/tools/controller_migration/capability_map.py",
        tofile="b/tools/controller_migration/capability_map.py",
    ))
    return {
        "rows": rows,
        "added": bool(rows),
        "original_sha256": sha256_bytes(original.encode()),
        "candidate_sha256": sha256_bytes(patched.encode()),
        "diff": diff,
    }


def patch_conditional_receiver_scanning(workdir: Path) -> dict[str, Any]:
    """Isolated candidate patch: do not scan media_receiver_api.py routes in the
    default service when OZMA_MEDIA_KODI_DEVICE_ID is unset.

    The real generator may already handle this conditional module; then this
    is a no-op.  The repository generator is never modified.
    """
    path = workdir / "tools" / "controller_migration" / "ownership_map.py"
    original = _read_text(path)
    if original is None:
        return {"applied": False, "reason": "ownership_map.py missing", "diff": ""}
    if "media_receiver_api.py" in original and "OZMA_MEDIA_KODI_DEVICE_ID" in original:
        return {"applied": False, "reason": "ownership_map.py already handles conditional receiver routes", "diff": ""}
    if not (workdir / "controller" / "media_receiver_api.py").is_file():
        return {"applied": False, "reason": "media_receiver_api.py not present", "diff": ""}
    target = (
        '    for f in files:\n'
        '        if "__pycache__" in f.parts:\n'
        '            continue\n'
    )
    if target not in original:
        return {"applied": False, "reason": "ownership_map.py route loop not found", "diff": ""}
    patched = original
    if "\nimport os\n" not in patched:
        patched = patched.replace("\nimport json\n", "\nimport json\nimport os\n", 1)
    replacement = (
        '    receiver_enabled = bool(os.environ.get("OZMA_MEDIA_KODI_DEVICE_ID", "").strip())\n'
        '    for f in files:\n'
        '        if f.name == "media_receiver_api.py" and not receiver_enabled:\n'
        '            continue\n'
        '        if "__pycache__" in f.parts:\n'
        '            continue\n'
    )
    patched = patched.replace(target, replacement, 1)
    path.write_text(patched, encoding="utf-8")
    diff = "".join(difflib.unified_diff(
        original.splitlines(keepends=True),
        patched.splitlines(keepends=True),
        fromfile="a/tools/controller_migration/ownership_map.py",
        tofile="b/tools/controller_migration/ownership_map.py",
    ))
    return {"applied": True, "reason": "default service omits conditional receiver router when env is unset", "diff": diff}


def _fixture_inventory_hashes(fixture_paths: list[Path]) -> dict[str, list[str]]:
    result: dict[str, list[str]] = {}
    for path in fixture_paths:
        try:
            doc = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, UnicodeDecodeError, json.JSONDecodeError):
            continue
        if not isinstance(doc, dict):
            continue
        value = doc.get("controller_inventory_sha256")
        if isinstance(value, str):
            result.setdefault(value, []).append(path.name)
    return result


def prepare_fixture_candidate(workdir: Path, as_of: str) -> dict[str, Any]:
    """Copy current M0 fixtures into the candidate media fixtures and refresh
    candidate provenance hashes.  Never writes to the real checkout."""
    source_dir = workdir / "docs" / "media-migration" / "m0" / "fixtures"
    copy_dir = workdir / "capabilities" / "media" / "fixtures" / "m0"
    prov_path = workdir / "capabilities" / "media" / "fixtures" / "PROVENANCE.json"

    old_prov = None
    try:
        old_prov = json.loads(prov_path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, json.JSONDecodeError):
        pass

    source_files = sorted(source_dir.glob("*.json")) if source_dir.is_dir() else []
    if not source_files:
        raise CandidateError("M0 source fixtures are missing")

    existing_copies: dict[str, Any] = {}
    drift: list[dict[str, Any]] = []
    missing: list[str] = []
    for path in source_files:
        rel = f"m0/{path.name}"
        old_copy = copy_dir / path.name
        src_data = path.read_bytes()
        src_sha = sha256_bytes(src_data)
        old_sha = sha256_file(old_copy)
        if old_sha is None:
            missing.append(rel)
        existing_copies[rel] = {
            "source_sha256": src_sha,
            "source_bytes": len(src_data),
            "existing_copy_sha256": old_sha,
            "same": old_sha == src_sha,
        }
        if old_sha is not None and old_sha != src_sha:
            drift.append({"copy": rel, "existing_sha256": old_sha, "source_sha256": src_sha})

    # Candidate copy replaces stale/missing copies in the isolated tree.
    copy_dir.mkdir(parents=True, exist_ok=True)
    expected_names = {path.name for path in source_files}
    for old in sorted(copy_dir.glob("*.json")):
        if old.name not in expected_names:
            old.unlink()
    entries = []
    for path in source_files:
        data = path.read_bytes()
        _write_file(copy_dir / path.name, data)
        entries.append({
            "copy": f"m0/{path.name}",
            "source": f"docs/media-migration/m0/fixtures/{path.name}",
            "sha256": sha256_bytes(data),
            "bytes": len(data),
        })

    capture_path = workdir / "docs" / "media-migration" / "m0" / "capture.py"
    readme_path = workdir / "docs" / "media-migration" / "m0" / "README.md"
    capture_sha = sha256_file(capture_path)
    readme_sha = sha256_file(readme_path)
    if capture_sha is None or readme_sha is None:
        raise CandidateError("M0 capture.py or README.md missing from snapshot")

    old_capture = old_prov.get("capture") if isinstance(old_prov, dict) else None
    old_recorded_inventory = old_prov.get("controller_inventory_sha256") if isinstance(old_prov, dict) else None

    inventory_hashes = _fixture_inventory_hashes(source_files)
    captured_inventory = None
    if len(inventory_hashes) == 1:
        captured_inventory = next(iter(inventory_hashes))
    elif len(inventory_hashes) > 1:
        # Mixed fixture provenance is a reviewable gap, not something to paper
        # over with an arbitrary choice.
        captured_inventory = None

    provenance = {
        "schema": PROVENANCE_SCHEMA,
        "description": (
            old_prov.get("description")
            if isinstance(old_prov, dict) and isinstance(old_prov.get("description"), str)
            else "Isolated candidate copies of the sanitized M0 Python parity capture; "
                 "source fixtures remain authoritative."
        ),
        "source": "docs/media-migration/m0/fixtures",
        "capture": {
            "path": "docs/media-migration/m0/capture.py",
            "sha256": capture_sha,
            "readme": "docs/media-migration/m0/README.md",
            "readme_sha256": readme_sha,
            "check": "python3 docs/media-migration/m0/capture.py --check",
        },
        # Truthfully record the inventory embedded in the copied fixtures.  If
        # the candidate A3 inventory differs, recapture/sign-off remains open.
        "controller_inventory_sha256": captured_inventory or "",
        "copied_utc_date": as_of,
        "files": entries,
    }
    prov_text = json.dumps(provenance, indent=2, ensure_ascii=False) + "\n"
    prov_path.write_text(prov_text, encoding="utf-8")

    return {
        "source_fixture_count": len(source_files),
        "existing_missing_copies": missing,
        "existing_source_drift": drift,
        "existing_capture": old_capture,
        "existing_controller_inventory_sha256": old_recorded_inventory,
        "source_capture_sha256": capture_sha,
        "source_readme_sha256": readme_sha,
        "source_fixture_inventory_hashes": inventory_hashes,
        "captured_fixture_inventory_sha256": captured_inventory,
        "candidate_provenance_sha256": sha256_bytes(prov_text.encode()),
        "candidate_provenance": provenance,
    }


def _openapi_paths(doc: Any) -> dict[str, list[str]]:
    if not isinstance(doc, dict) or not isinstance(doc.get("paths"), dict):
        return {}
    result: dict[str, list[str]] = {}
    for path, entry in doc["paths"].items():
        if not isinstance(entry, dict):
            continue
        result[path] = sorted(
            method for method in entry
            if method in {"get", "post", "put", "patch", "delete", "head", "options"}
        )
    return result


def diff_openapi(old_doc: Any, new_doc: Any) -> dict[str, Any]:
    old = _openapi_paths(old_doc)
    new = _openapi_paths(new_doc)
    added = sorted(set(new) - set(old))
    removed = sorted(set(old) - set(new))
    changed = {
        path: {"old_methods": old[path], "new_methods": new[path]}
        for path in sorted(set(old) & set(new))
        if old[path] != new[path]
    }
    old_ops = sum(len(methods) for methods in old.values())
    new_ops = sum(len(methods) for methods in new.values())
    return {
        "old_path_count": len(old),
        "old_operation_count": old_ops,
        "new_path_count": len(new),
        "new_operation_count": new_ops,
        "added_paths": added,
        "added_path_methods": {path: new[path] for path in added},
        "removed_paths": removed,
        "changed_paths": changed,
    }


def _parse_manifest_gen_issues(stdout: str) -> list[str]:
    issues: list[str] = []
    in_issues = False
    for line in stdout.splitlines():
        if line.startswith("media: routes="):
            in_issues = True
            continue
        if in_issues and line.startswith("  - "):
            issues.append(line[4:].strip())
        elif in_issues and line and not line.startswith("  - "):
            if "route scope changes" in line or "route overrides equal" in line:
                break
    return issues


def _parse_int_from_text(text: str | None, pattern: str) -> int | None:
    if not text:
        return None
    match = re.search(pattern, text, re.MULTILINE)
    return int(match.group(1)) if match else None


def _route_classes(manifest: dict[str, Any] | None) -> dict[tuple[str, str], str]:
    if not isinstance(manifest, dict):
        return {}
    routes = manifest.get("routes")
    if not isinstance(routes, list):
        return {}
    out: dict[tuple[str, str], str] = {}
    for route in routes:
        if not isinstance(route, dict) or not isinstance(route.get("path"), str):
            continue
        cls = "auth none" if route.get("auth") == "none" else route.get("scope")
        for method in route.get("methods") or []:
            out[(route["path"], str(method).upper())] = str(cls)
    return out


def _load_json_optional(path: Path) -> Any:
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, json.JSONDecodeError):
        return None


def analyze_candidate(
    workdir: Path,
    snapshot: dict[str, Any],
    as_of: str,
    *,
    expected_routes: dict[tuple[str, str], dict[str, str]] | None = None,
    include_core_outputs: bool = False,
) -> dict[str, Any]:
    """Read isolated generated outputs and derive scopes, provenance and gaps."""
    ownership = _load_json_optional(workdir / "docs/controller-migration/ownership-map.json") or {}
    capmap = _load_json_optional(workdir / "docs/controller-migration/capability-map.json") or {}
    graph = _load_json_optional(workdir / "docs/controller-migration/callback-graph.json") or {}
    openapi_new = _load_json_optional(workdir / "docs/controller-migration/openapi-working-tree.json") or {}
    manifest_doc = _load_json_optional(workdir / "capabilities/media/manifest.json") or {}
    manifest = manifest_doc.get("manifest") if isinstance(manifest_doc, dict) else None
    if not isinstance(manifest, dict):
        manifest = {}
    index = _load_json_optional(workdir / "capabilities/index.json") or {}
    media_index = (index.get("capabilities") or {}).get("media") if isinstance(index, dict) else {}
    if not isinstance(media_index, dict):
        media_index = {}
    inventory_doc = _load_json_optional(workdir / "capabilities/media/inventory.json") or {}
    contract_md = _read_text(workdir / "capabilities/media/contract.md") or ""
    core_doc = _load_json_optional(workdir / "capabilities/core/core.json") or {}

    a3_hash = capmap.get("inventory", {}).get("controller_inventory_sha256")
    candidate_inventory_hash = inventory_doc.get("a3_controller_inventory_sha256")
    provenance = _load_json_optional(workdir / "capabilities/media/fixtures/PROVENANCE.json") or {}
    provenance_inventory = provenance.get("controller_inventory_sha256") if isinstance(provenance, dict) else None

    route_map: dict[tuple[str, str], dict[str, Any]] = {}
    for route in manifest.get("routes") or []:
        if not isinstance(route, dict):
            continue
        for method in route.get("methods") or []:
            route_map[(str(method).upper(), str(route.get("path")))] = route

    new_routes: dict[str, Any] = {}
    expected_map = expected_routes or EXPECTED_NEW_ROUTES
    for (method, path), expected in expected_map.items():
        route = route_map.get((method, path))
        ops = (ownership.get("paths", {}).get(path) or {}).get("operations", [])
        matching_ops = [op for op in ops if str(op.get("method", "")).upper() == method]
        handler_info = matching_ops[0] if matching_ops else {}
        derived_scope = None
        if isinstance(route, dict):
            derived_scope = "auth none" if route.get("auth") == "none" else route.get("scope")
        expected_handler = expected.get("handler")
        new_routes[f"{method} {path}"] = {
            "present_in_candidate_manifest": route is not None,
            "route_id": route.get("id") if isinstance(route, dict) else None,
            "derived_scope": derived_scope,
            "auth": route.get("auth") if isinstance(route, dict) else None,
            "expected_scope": expected["scope"],
            "scope_matches": derived_scope == expected["scope"],
            "handler": handler_info.get("handler"),
            "expected_handler": expected_handler,
            "handler_matches": (
                handler_info.get("handler") == expected_handler if expected_handler is not None else None
            ),
            "location": handler_info.get("location"),
            "owner": (ownership.get("paths", {}).get(path) or {}).get("owner"),
            "modules": handler_info.get("modules", []),
        }

    route_changes = []
    old_manifest = _load_json_optional(workdir / "candidate-previous-manifest.json")
    old_classes = _route_classes(old_manifest.get("manifest") if isinstance(old_manifest, dict) else None)
    new_classes = _route_classes(manifest)
    for pair in sorted(set(old_classes) | set(new_classes), key=lambda p: (p[0], p[1])):
        if old_classes.get(pair) != new_classes.get(pair):
            route_changes.append({
                "method": pair[1],
                "path": pair[0],
                "old": old_classes.get(pair),
                "new": new_classes.get(pair),
            })

    requires = manifest.get("requires") if isinstance(manifest.get("requires"), list) else []
    required_contracts = sorted(
        str(item.get("contract")) for item in requires if isinstance(item, dict) and item.get("contract")
    )
    video_streams_required = any(
        contract == "org.ozma.controller.video-streams" or contract.endswith(".video-streams")
        for contract in required_contracts
    )
    library_edges = media_index.get("library_edges") if isinstance(media_index, dict) else None
    library_edge_dropped = None
    if isinstance(library_edges, list):
        for edge in library_edges:
            if (
                isinstance(edge, dict)
                and edge.get("library") == "ozma-media-probe"
                and edge.get("replaces_requirement") == "video-streams"
            ):
                library_edge_dropped = edge.get("contract_requirement_dropped")
    graph_media_vs_edges = [
        {
            "kind": edge.get("kind"),
            "symbol": edge.get("symbol"),
            "producer_module": edge.get("producer_module"),
            "source": edge.get("source"),
        }
        for edge in (graph.get("edges") if isinstance(graph.get("edges"), list) else [])
        if isinstance(edge, dict)
        and edge.get("consumer") == "media"
        and edge.get("producer") == "video-streams"
    ]
    dependency_gaps = {
        "required_contracts": required_contracts,
        "video_streams_contract_required": video_streams_required,
        "library_edge_contract_requirement_dropped": library_edge_dropped,
        "contract_md_still_requires_video_streams": "Still required: `org.ozma.controller.video-streams`" in contract_md,
        "contract_md_has_gpu_order_library_row": bool(
            re.search(r"(?m)^\|\s*`gpu_order`\s*\|\s*`nvenc_child_environment`\s*\|", contract_md)
        ),
        "callback_graph_media_video_streams_edges": graph_media_vs_edges,
        "candidate_manifest_issues": _parse_manifest_gen_issues(
            _read_text(workdir / "logs" / "manifest_gen.stdout") or ""
        ),
    }

    checker_text = _read_text(workdir / "scripts/check_media_cutover.py")
    required_abi_minor = _parse_int_from_text(
        checker_text, r"^REQUIRED_ABI_MINOR\s*=\s*(\d+)\b"
    ) or DEFAULT_REQUIRED_ABI_MINOR
    manifest_contract = manifest.get("contract") if isinstance(manifest.get("contract"), dict) else {}
    core_contract = core_doc.get("contract") if isinstance(core_doc, dict) and isinstance(core_doc.get("contract"), dict) else {}
    manifest_gen_text = _read_text(workdir / "tools/controller_migration/manifest_gen.py")
    abi_served_minor = None
    if manifest_gen_text:
        match = re.search(r"ABI_SERVED\s*=\s*\{\"major\":\s*\d+,\s*\"minor\":\s*(\d+)\}", manifest_gen_text)
        if match:
            abi_served_minor = int(match.group(1))
    source_wire = _load_json_optional(workdir / "docs/media-migration/m0/fixtures/rust-wire-parity.json") or {}
    candidate_wire = _load_json_optional(workdir / "capabilities/media/fixtures/m0/rust-wire-parity.json") or {}
    source_context = source_wire.get("credential_context") if isinstance(source_wire, dict) else None
    candidate_context = candidate_wire.get("credential_context") if isinstance(candidate_wire, dict) else None
    expected_order = [
        {"in": "query", "name": "api_key"},
        {"in": "header", "name": "x-emby-token"},
        {"in": "header", "name": "authorization"},
    ]
    stream_order_ok: dict[str, Any] = {}
    for path in ("/Videos/{item_id}/stream", "/emby/Videos/{item_id}/stream"):
        route = route_map.get(("GET", path))
        credential = route.get("credential") if isinstance(route, dict) else None
        sources = credential.get("sources") if isinstance(credential, dict) else None
        stream_order_ok[path] = {
            "present": route is not None,
            "credential_kind": credential.get("kind") if isinstance(credential, dict) else None,
            "sources": sources,
            "ordered_sources_match": sources == expected_order,
        }
    abi_gaps = {
        "required_abi_minor_by_checker": required_abi_minor,
        "required_sdk_revision": _parse_int_from_text(
            checker_text, r"^REQUIRED_SDK_REVISION\s*=\s*(\d+)\b"
        ),
        "candidate_manifest_contract": manifest_contract,
        "candidate_manifest_minor": manifest_contract.get("minor"),
        "candidate_contract_md_abi_minor": _parse_int_from_text(
            contract_md, r"Contract ABI\s+1\.(\d+)"
        ),
        "candidate_core_contract": core_contract,
        "candidate_core_minor": core_contract.get("minor"),
        "manifest_gen_abi_served_minor": abi_served_minor,
        "manifest_gen_has_abi_1_6_or_ordered_credentials": bool(
            manifest_gen_text and (
                re.search(r"\b1\.6\b|ordered[_ ]credentials|context\.credentials", manifest_gen_text)
            )
        ),
        "manifest_minor_below_required": (
            isinstance(manifest_contract.get("minor"), int)
            and manifest_contract.get("minor") < required_abi_minor
        ),
        "core_minor_below_required": (
            isinstance(core_contract.get("minor"), int)
            and core_contract["minor"] < required_abi_minor
        ),
        "candidate_copied_rust_wire_credential_context_present": isinstance(candidate_context, dict),
        "source_rust_wire_credential_context_target": source_context.get("target") if isinstance(source_context, dict) else None,
        "source_rust_wire_credential_context_status": source_context.get("status") if isinstance(source_context, dict) else None,
        "source_rust_wire_credential_vector_count": len(source_context.get("vectors") or []) if isinstance(source_context, dict) else 0,
        "direct_stream_credential_orders": stream_order_ok,
    }

    a3_gates = {
        "capability_map_gate_pass": capmap.get("gate", {}).get("pass"),
        "capability_map_gate": capmap.get("gate"),
        "ownership_gate_pass": ownership.get("summary", {}).get("gate_pass"),
        "ownership_summary": {
            key: ownership.get("summary", {}).get(key)
            for key in (
                "gate_pass",
                "paths_with_one_owner",
                "paths_per_owner",
                "core_owned_paths_with_rpc_to_capability",
                "handlers_not_in_openapi",
                "openapi_operations_without_handler",
            )
        },
        "ownership_openapi": ownership.get("openapi"),
        "callback_graph_gate": graph.get("gate"),
        "openapi_stale_diagnostic": None,  # filled by caller
        "openapi_diff": None,  # filled by caller
        "world": {
            "as_of": as_of,
            "observed_controller_inventory_sha256": snapshot["observed_controller_inventory_sha256"],
            "a3_controller_inventory_sha256": a3_hash,
            "candidate_media_inventory_a3_sha256": candidate_inventory_hash,
            "candidate_provenance_controller_inventory_sha256": provenance_inventory,
            "candidate_provenance_matches_a3": provenance_inventory == a3_hash,
            "captured_fixture_inventory_matches_candidate_a3": provenance_inventory == a3_hash,
            "observed_inventory_matches_candidate_a3": (
                snapshot["observed_controller_inventory_sha256"] == a3_hash
            ),
        },
    }

    return {
        "new_routes": new_routes,
        "route_scope_changes_from_previous_manifest": route_changes,
        "dependency_gaps": dependency_gaps,
        "abi_gaps": abi_gaps,
        "a3_gates": a3_gates,
        "candidate_manifest_route_count": len(manifest.get("routes") or []),
        "candidate_media_index": media_index,
        "candidate_a3_inventory_sha256": a3_hash,
        "candidate_media_inventory_a3_sha256": candidate_inventory_hash,
        "candidate_provenance_controller_inventory_sha256": provenance_inventory,
        "candidate_output_hashes": {
            rel: sha256_file(workdir / rel)
            for rel in (
                "docs/controller-migration/openapi-working-tree.json",
                "docs/controller-migration/ownership-map.json",
                "docs/controller-migration/ownership-map.md",
                "docs/controller-migration/capability-map.json",
                "docs/controller-migration/capability-map.md",
                "docs/controller-migration/callback-graph.json",
                "docs/controller-migration/callback-graph.md",
                "capabilities/media/manifest.json",
                "capabilities/media/contract.md",
                "capabilities/media/contract.schema.json",
                "capabilities/media/inventory.json",
                "capabilities/media/fixtures/PROVENANCE.json",
                "capabilities/index.json",
                *(
                    (
                        "capabilities/core/core.json",
                        "capabilities/core/contract.md",
                        "capabilities/core/contract.schema.json",
                    )
                    if include_core_outputs else ()
                ),
            )
            if (workdir / rel).is_file()
        },
    }


def _compact_cutover_report(doc: Any) -> dict[str, Any] | None:
    if not isinstance(doc, dict):
        return None
    gates = []
    for gate in doc.get("gates") or []:
        if not isinstance(gate, dict):
            continue
        gates.append({
            "id": gate.get("id"),
            "kind": gate.get("kind"),
            "status": gate.get("status"),
            "summary": gate.get("summary"),
            "findings": [
                {
                    "code": finding.get("code"),
                    "message": finding.get("message"),
                    "artifact": finding.get("artifact"),
                }
                for finding in gate.get("findings") or []
                if isinstance(finding, dict)
            ],
        })
    return {
        "schema": doc.get("schema"),
        "status": doc.get("status"),
        "automated_checks_passed": doc.get("automated_checks_passed"),
        "cutover_ready": doc.get("cutover_ready"),
        "manual_gates_pending": doc.get("manual_gates_pending"),
        "summary": doc.get("summary"),
        "gates": gates,
    }


def _combined_counts(workdir: Path) -> dict[str, Any]:
    index = _load_json_optional(workdir / "capabilities/index.json") or {}
    caps = index.get("capabilities") if isinstance(index, dict) else {}
    if not isinstance(caps, dict):
        caps = {}

    def row(name: str) -> dict[str, Any]:
        entry = caps.get(name)
        if not isinstance(entry, dict):
            return {"present": False, "routes": 0, "operations": 0, "issues": 0,
                    "contract_minor": None}
        return {
            "present": True,
            "routes": entry.get("routes", 0) if isinstance(entry.get("routes"), int) else 0,
            "operations": (
                entry.get("operations", 0) if isinstance(entry.get("operations"), int) else 0
            ),
            "issues": entry.get("issues", 0) if isinstance(entry.get("issues"), int) else 0,
            "contract_minor": entry.get("contract_minor"),
        }

    core = row("core")
    media = row("media")
    return {
        "capabilities": sorted(caps),
        "core": core,
        "media": media,
        "combined": {
            "routes": core["routes"] + media["routes"],
            "operations": core["operations"] + media["operations"],
            "issues": core["issues"] + media["issues"],
        },
    }


def _write_logs(out: Path, commands: dict[str, Any], *, subdir: str = "logs") -> None:
    logs = out / subdir
    logs.mkdir(parents=True, exist_ok=True)
    for name, result in commands.items():
        text = (
            f"$ {' '.join(result.get('cmd') or [])}\n"
            f"returncode: {result.get('returncode')}\n"
            f"--- stdout ---\n{result.get('stdout', '')}\n"
            f"--- stderr ---\n{result.get('stderr', '')}\n"
        )
        (logs / f"{name}.txt").write_text(text, encoding="utf-8")


def _copy_candidate_outputs(
    workdir: Path, out: Path, *, subdir: str = "candidate",
    include_core: bool = False,
) -> None:
    candidate = out / subdir
    files = [
        "docs/controller-migration/openapi-working-tree.json",
        "docs/controller-migration/ownership-map.json",
        "docs/controller-migration/ownership-map.md",
        "docs/controller-migration/capability-map.json",
        "docs/controller-migration/capability-map.md",
        "docs/controller-migration/callback-graph.json",
        "docs/controller-migration/callback-graph.md",
        "capabilities/media/manifest.json",
        "capabilities/media/contract.md",
        "capabilities/media/contract.schema.json",
        "capabilities/media/inventory.json",
        "capabilities/media/fixtures/PROVENANCE.json",
        "capabilities/index.json",
        "capabilities/local-policy.json",
    ]
    if include_core:
        files += [
            "patches/core.nodes.get.patch",
            "capabilities/core/core.json",
            "capabilities/core/contract.md",
            "capabilities/core/contract.schema.json",
        ]
    for rel in files:
        src = workdir / rel
        if src.is_file():
            _copy_bytes(src, candidate / rel)
    fixture_dir = workdir / "capabilities/media/fixtures/m0"
    if fixture_dir.is_dir():
        for src in sorted(fixture_dir.glob("*.json")):
            _copy_bytes(src, candidate / "capabilities/media/fixtures/m0" / src.name)


def _copy_generic_evidence(workdir: Path, out: Path, *, subdir: str) -> None:
    evidence_dir = workdir / "generic-all-evidence"
    if not evidence_dir.is_dir():
        return
    dest = out / subdir / "generic-all"
    for name in ("BLOCKERS.md", "summary.json"):
        src = evidence_dir / name
        if src.is_file():
            _copy_bytes(src, dest / name)
    patches_dir = evidence_dir / "patches"
    if patches_dir.is_dir():
        for src in sorted(patches_dir.glob("*.patch")):
            _copy_bytes(src, out / subdir / "patches" / src.name)


def _generate_a3_stage(workdir: Path, env: dict[str, str], py: str) -> dict[str, Any]:
    """Run the real A3 generators in one isolated candidate copy."""
    commands: dict[str, Any] = {}
    commands["openapi_generate"] = _run(
        [py, "tools/controller_migration/openapi_working_tree.py"], workdir, env
    )
    commands["openapi_check_after"] = _run(
        [py, "tools/controller_migration/openapi_working_tree.py", "--check"], workdir, env
    )
    commands["ownership_generate"] = _run(
        [py, "tools/controller_migration/ownership_map.py"], workdir, env
    )
    commands["callback_graph_generate"] = _run(
        [py, "tools/controller_migration/callback_graph.py"], workdir, env
    )
    commands["capability_map_generate"] = _run(
        [py, "tools/controller_migration/capability_map.py"], workdir, env
    )
    return commands


def _merge_abi16_candidate_outputs(candidate_out: Path, capabilities_dir: Path) -> None:
    """Install generated core+media candidate artifacts into the isolated
    candidate's capabilities directory for analysis/cutover checks."""
    for rel in (
        "core/core.json",
        "core/contract.md",
        "core/contract.schema.json",
        "media/manifest.json",
        "media/contract.md",
        "media/contract.schema.json",
        "media/inventory.json",
        "index.json",
        "local-policy.json",
    ):
        src = candidate_out / rel
        if src.is_file():
            _copy_bytes(src, capabilities_dir / rel)


def _edge_symbol(edge: dict[str, Any]) -> str:
    symbol = edge.get("symbol")
    if isinstance(symbol, str) and symbol:
        return symbol
    proposed = edge.get("proposed")
    if isinstance(proposed, str) and "#" in proposed:
        return proposed.split("#", 1)[1]
    return ""


def _parse_dropped_edge_key(key: Any) -> dict[str, Any]:
    """Parse a dropped_edges key `<kind> <symbol> <file>:<line>` and expose
    its semantic components.  Event arguments and rpc module/callee are kept
    distinct so an event argument such as `event_queue=state.events` is never
    misread as a dotted rpc symbol."""
    text = str(key)
    kind, sep1, rest = text.partition(" ")
    symbol, sep2, source = rest.rpartition(" ")
    source_match = re.fullmatch(r"(.+):(\d+)", source) if sep2 else None
    if not (sep1 and sep2 and source_match and kind.strip() and symbol.strip()):
        return {
            "ok": False,
            "reason": "dropped_edges key is not kind symbol file:line form",
        }
    parsed: dict[str, Any] = {
        "ok": True,
        "kind": kind,
        "symbol": symbol,
        "source": source,
        "source_file": source_match.group(1),
        "source_line": int(source_match.group(2)),
        "module": None,
        "callee": None,
        "event_arguments": {},
    }
    if kind == "event":
        if "=" in symbol:
            args: dict[str, str] = {}
            for part in symbol.split(","):
                name, sep, value = part.partition("=")
                name, value = name.strip(), value.strip()
                if not sep or not name or not value or name in args:
                    return {
                        "ok": False,
                        "reason": "event dropped_edges key has malformed event arguments",
                    }
                args[name] = value
            parsed["event_arguments"] = args
        return parsed
    if kind in ("rpc", "shared-state"):
        if "." not in symbol:
            return {
                "ok": False,
                "reason": "rpc/shared-state dropped_edges key has no module.callee symbol",
            }
        module, callee = symbol.rsplit(".", 1)
        if not module or not callee:
            return {
                "ok": False,
                "reason": "rpc/shared-state dropped_edges key has malformed module.callee symbol",
            }
        parsed["module"] = module
        parsed["callee"] = callee
    return parsed


def _edge_event_arguments(symbol: str) -> dict[str, str]:
    args: dict[str, str] = {}
    if "=" not in symbol:
        return args
    for part in symbol.split(","):
        name, sep, value = part.partition("=")
        if not sep:
            continue
        args[name.strip()] = value.strip()
    return args


def repair_dropped_edge_line_drift(workdir: Path) -> dict[str, Any]:
    """Bounded isolated-candidate repair for stale dropped_edges line numbers.

    An entry is updated only when its semantic fingerprint (owner/producer,
    kind, exact event arguments or rpc module+callee symbol, source file) plus
    a moved line matches exactly one current A2 callback edge.  Reasons are
    preserved byte-for-byte as JSON values, entries are never removed or
    suppressed, and ambiguous/missing/malformed records are left untouched and
    reported (fail closed).
    """
    graph = _load_json_optional(workdir / "docs/controller-migration/callback-graph.json") or {}
    edges = graph.get("edges") if isinstance(graph, dict) else []
    if not isinstance(edges, list):
        edges = []
    repairs: list[dict[str, Any]] = []
    rejected: list[dict[str, Any]] = []
    patches: list[dict[str, Any]] = []
    for ov_path in sorted((workdir / "capabilities").glob("*/overrides.json")):
        cap = ov_path.parent.name
        original_text = _read_text(ov_path)
        if original_text is None:
            continue
        try:
            doc = json.loads(original_text)
        except json.JSONDecodeError:
            continue
        if not isinstance(doc, dict) or not isinstance(doc.get("dropped_edges"), dict):
            continue
        dropped = doc["dropped_edges"]
        produced = [
            edge for edge in edges
            if isinstance(edge, dict)
            and edge.get("producer") == cap
            and edge.get("consumer") != cap
        ]
        current_keys = {
            f"{edge.get('kind')} {_edge_symbol(edge)} {edge.get('source')}"
            for edge in produced
        }
        stale_keys = [key for key in dropped if key not in current_keys]
        if not stale_keys:
            continue
        changed = False
        new_dropped: dict[str, Any] = {}
        for key, reason in dropped.items():
            if key not in stale_keys:
                new_dropped[key] = reason
                continue
            parsed_key = _parse_dropped_edge_key(key)
            if not parsed_key.get("ok"):
                rejected.append({
                    "capability": cap,
                    "old_key": key,
                    "reason": parsed_key.get("reason"),
                })
                new_dropped[key] = reason
                continue
            kind = parsed_key["kind"]
            symbol = parsed_key["symbol"]
            old_file = parsed_key["source_file"]
            old_line = parsed_key["source_line"]
            key_module = parsed_key.get("module")
            key_callee = parsed_key.get("callee")
            key_event_args = parsed_key.get("event_arguments") or {}
            matches = []
            for edge in produced:
                if (
                    str(edge.get("kind")) != kind
                    or edge.get("producer") != cap
                    or _edge_symbol(edge) != symbol
                ):
                    continue
                edge_source = edge.get("source")
                edge_match = (
                    re.fullmatch(r"(.+):(\d+)", str(edge_source))
                    if isinstance(edge_source, str) else None
                )
                if not edge_match or edge_match.group(1) != old_file:
                    continue
                if int(edge_match.group(2)) == old_line:
                    continue
                edge_caller = edge.get("producer_module")
                if not isinstance(edge_caller, str) or not edge_caller.strip():
                    continue
                if kind in ("rpc", "shared-state"):
                    edge_symbol = _edge_symbol(edge)
                    edge_module, _, edge_callee = edge_symbol.rpartition(".")
                    if edge_caller != key_module or edge_callee != key_callee:
                        continue
                elif kind == "event":
                    edge_args = _edge_event_arguments(_edge_symbol(edge))
                    if edge_args != key_event_args:
                        continue
                    if not edge.get("consumer_module"):
                        continue
                matches.append(edge)
            if len(matches) != 1:
                rejected.append({
                    "capability": cap,
                    "old_key": key,
                    "reason": "no unique exact owner/kind/module/callee/event-arguments moved-line A2 match",
                    "match_count": len(matches),
                    "matching_sources": sorted({
                        str(edge.get("source")) for edge in matches
                    }),
                })
                new_dropped[key] = reason
                continue
            edge = matches[0]
            edge_symbol = _edge_symbol(edge)
            edge_module, _, edge_callee = (
                edge_symbol.rpartition(".")
                if kind in ("rpc", "shared-state") else (None, "", None)
            )
            event_args = _edge_event_arguments(edge_symbol) if kind == "event" else {}
            new_source = str(edge.get("source"))
            new_key = f"{kind} {symbol} {new_source}"
            if new_key != key and new_key in dropped:
                rejected.append({
                    "capability": cap,
                    "old_key": key,
                    "new_key": new_key,
                    "reason": "repaired coordinate collides with another dropped_edges key",
                })
                new_dropped[key] = reason
                continue
            new_dropped[new_key] = reason
            changed = True
            repairs.append({
                "capability": cap,
                "old_key": key,
                "new_key": new_key,
                "reason_preserved": True,
                "original_reason_sha256": sha256_bytes(
                    json.dumps(reason, sort_keys=True, ensure_ascii=False).encode("utf-8")
                ),
                "owner": cap,
                "kind": kind,
                "caller": edge.get("producer_module"),
                "module": edge_module if edge_module else edge.get("producer_module"),
                "callee": edge_callee if kind in ("rpc", "shared-state") else None,
                "event_arguments": event_args,
                "method": symbol,
                "old_source": parsed_key["source"],
                "new_source": new_source,
                "old_line": old_line,
                "new_line": int(str(new_source).rsplit(":", 1)[1]),
                "match": {
                    "producer": edge.get("producer"),
                    "consumer": edge.get("consumer"),
                    "kind": edge.get("kind"),
                    "caller": edge.get("producer_module"),
                    "producer_module": edge.get("producer_module"),
                    "consumer_module": edge.get("consumer_module"),
                    "module": edge_module if edge_module else edge.get("producer_module"),
                    "callee": edge_callee if kind in ("rpc", "shared-state") else None,
                    "event_arguments": event_args,
                    "topic": edge.get("topic"),
                    "symbol": edge_symbol,
                    "source": edge.get("source"),
                    "pass": edge.get("pass"),
                    "detail": edge.get("detail"),
                    "resolution": edge.get("resolution"),
                },
            })
        if not changed:
            continue
        doc["dropped_edges"] = new_dropped
        updated_text = json.dumps(doc, indent=2, ensure_ascii=False) + "\n"
        if updated_text == original_text:
            continue
        ov_path.write_text(updated_text, encoding="utf-8")
        diff = "".join(difflib.unified_diff(
            original_text.splitlines(keepends=True),
            updated_text.splitlines(keepends=True),
            fromfile=f"a/capabilities/{cap}/overrides.json",
            tofile=f"b/capabilities/{cap}/overrides.json",
        ))
        patches.append({
            "capability": cap,
            "path": f"capabilities/{cap}/overrides.json",
            "old_sha256": sha256_bytes(original_text.encode()),
            "new_sha256": sha256_bytes(updated_text.encode()),
            "diff": diff,
        })
    return {
        "applied": bool(patches),
        "repairs": repairs,
        "rejected": rejected,
        "patches": patches,
    }


def _extract_generic_evidence(
    generic_out: Path, blockers_text: str, blockers_sha: str | None,
) -> dict[str, Any]:
    index = _load_json_optional(generic_out / "index.json") or {}
    caps = index.get("capabilities") if isinstance(index, dict) else {}
    if not isinstance(caps, dict):
        caps = {}
    media_entry = caps.get("media") if isinstance(caps.get("media"), dict) else {}
    core_entry = caps.get("core") if isinstance(caps.get("core"), dict) else {}
    media_doc = _load_json_optional(generic_out / "media/manifest.json") or {}
    manifest = media_doc.get("manifest") if isinstance(media_doc, dict) else {}
    if not isinstance(manifest, dict):
        manifest = {}
    core_doc = _load_json_optional(generic_out / "core/core.json") or {}
    core_contract = core_doc.get("contract") if isinstance(core_doc, dict) else {}
    if not isinstance(core_contract, dict):
        core_contract = {}
    requires = manifest.get("requires") if isinstance(manifest.get("requires"), list) else []
    required_contracts = sorted(
        str(item.get("contract")) for item in requires
        if isinstance(item, dict) and item.get("contract")
    )
    media_requires_video_streams = any(
        c == "org.ozma.controller.video-streams" or c.endswith(".video-streams")
        for c in required_contracts
    )
    edges = media_entry.get("library_edges") if isinstance(media_entry, dict) else []
    dropped = None
    if isinstance(edges, list):
        for edge in edges:
            if (
                isinstance(edge, dict)
                and edge.get("library") == "ozma-media-probe"
                and edge.get("replaces_requirement") == "video-streams"
            ):
                dropped = edge.get("contract_requirement_dropped")
    blockers_line = None
    blockers_yes = None
    for line in blockers_text.splitlines():
        if "`ozma-media-probe`" not in line or "|" not in line:
            continue
        cells = [cell.strip() for cell in line.strip().strip("|").split("|")]
        dropped_cell = cells[-1].replace("**", "").strip().lower() if cells else ""
        if dropped_cell in ("yes", "no"):
            blockers_line = line.strip()
            blockers_yes = dropped_cell == "yes"
            break
    establishes = bool(
        media_entry and dropped is True and not media_requires_video_streams
        and blockers_yes is True
    )
    media_contract = manifest.get("contract") if isinstance(manifest.get("contract"), dict) else {}
    return {
        "generic_index_capabilities": sorted(caps),
        "generic_core_contract": core_contract,
        "generic_core_contract_minor": core_contract.get("minor"),
        "generic_media_manifest_contract": media_contract,
        "generic_media_manifest_minor": media_contract.get("minor"),
        "generic_media_requires": required_contracts,
        "generic_media_requires_video_streams": media_requires_video_streams,
        "generic_library_edge_contract_requirement_dropped": dropped,
        "blockers_sha256": blockers_sha,
        "blockers_library_edge_line": blockers_line,
        "blockers_library_edge_yes": blockers_yes,
        "establishes_library_edge": establishes,
        "generic_counts": {
            "core_routes": core_entry.get("routes", 0) if isinstance(core_entry, dict) else 0,
            "core_operations": core_entry.get("operations", 0) if isinstance(core_entry, dict) else 0,
            "core_issues": core_entry.get("issues", 0) if isinstance(core_entry, dict) else 0,
            "media_routes": media_entry.get("routes", 0) if isinstance(media_entry, dict) else 0,
            "media_operations": media_entry.get("operations", 0) if isinstance(media_entry, dict) else 0,
            "media_issues": media_entry.get("issues", 0) if isinstance(media_entry, dict) else 0,
        },
    }


def _run_generic_all_attempt(
    workdir: Path, env: dict[str, str], py: str, blockers_path: Path,
) -> tuple[dict[str, Any], str, str | None, dict[str, Any] | None]:
    generic_out = Path(tempfile.mkdtemp(prefix="media-generic-all-out-"))
    try:
        result = _run(
            [py, "tools/controller_migration/manifest_gen.py", "--all",
             "--out", str(generic_out), "--blockers", str(blockers_path)],
            workdir, env, timeout=300,
        )
        blockers_text = _read_text(blockers_path) or ""
        blockers_sha = sha256_file(blockers_path)
        evidence = (
            _extract_generic_evidence(generic_out, blockers_text, blockers_sha)
            if result.get("returncode") == 0 and blockers_text else None
        )
        if evidence is not None:
            evidence["blockers_report_generated"] = True
        return result, blockers_text, blockers_sha, evidence
    finally:
        shutil.rmtree(generic_out, ignore_errors=True)


def _attempt_summary(result: dict[str, Any]) -> dict[str, Any]:
    stderr_text = (result.get("stderr") or "").strip()
    stdout_text = (result.get("stdout") or "").strip()
    stderr_lines = [line for line in stderr_text.splitlines() if line.strip()]
    stdout_lines = [line for line in stdout_text.splitlines() if line.strip()]
    return {
        "cmd": result.get("cmd"),
        "returncode": result.get("returncode"),
        "error_line": stderr_lines[-1] if stderr_lines else None,
        "stderr_tail": stderr_lines[-8:],
        "stdout_tail": stdout_lines[-5:],
    }


# A legacy alias is global. Pin both the guard/callers and the wire definition
# so a new use (especially credentials) cannot inherit this review silently.
_NODE_LOOKUP_INPUTS = {
    "controller/api.py": "63dd8c693da91ab1255f000f123cdef36f7f5243df3e9489320da8de79030cf8",
    "controller/permissions.py": "954429827b6ce0cd30619ebbe0934fa76209d6c86405ca055dd14065549879e9",
    "controller/esphome_bridge_api.py": "dec1905cf95a5954b7cfc32dda49fc80f2ad97d6d8e611a612555b24f705c1e6",
    "controller/node_component_distribution.py": "0456a69358b23d933826c433751dede367a6522f3c8d454f83588662499aa43d",
    "controller/media_receiver_api.py": "bd820bcafa035835a644bfc8a92734463869a11be1ac8aef8def0065c9d37197",
    "capabilities/core/overrides.json": "52cfd70f857036d6c63d52703e21b0d04d340a42f178dc3369a71b4ac762d7d9",
}


def _map_candidate_node_lookup(workdir: Path) -> None:
    """Map only the shared _require_scope registry read, never authorization."""
    for rel, digest in _NODE_LOOKUP_INPUTS.items():
        if sha256_file(workdir / rel) != digest:
            raise CandidateError(f"state.nodes.get review required: changed {rel}")
    graph = _load_json_optional(workdir / "docs/controller-migration/callback-graph.json") or {}
    symbol = "state.nodes.get"
    actual = [e for e in graph.get("edges", []) if e.get("producer") == "core" and (
        e.get("symbol") == symbol or (e.get("proposed") or "").split("#", 1)[-1] == symbol
    )]
    expected = [
        {"producer": "core", "consumer": owner, "kind": "rpc", "source": "controller/api.py:1324",
         "proposed": f"org.ozma.controller.core/1#{symbol}", "symbol": symbol, "topic": "",
         "producer_module": "state", "consumer_module": module, "pass": "P3-wiring",
         "detail": f"resolver callback {callback}", "aggregator": False, "occurrences": count}
        for owner, module, callback, count in (
            ("home-iot", "esphome_bridge_api", "_require_esphome_scope registered as require_scope on build_router", 1),
            ("media", "media_receiver_api", "_media_playback_context registered as build_receiver_router on build_receiver_router", 2),
            ("msp-it", "node_component_distribution", "_require_node_component_admin registered as build_router on build_router", 1),
        )
    ]
    if len(actual) != len(expected) or not all(edge in actual for edge in expected):
        raise CandidateError(f"state.nodes.get review required: A2 callback records changed: {actual!r}")

    rel = "capabilities/core/overrides.json"
    path = workdir / rel
    original = path.read_text(encoding="utf-8")
    revised = original.replace('        "state.get_node"\n', '        "state.get_node",\n        "state.nodes.get"\n', 1)
    target = json.loads(original)
    target["operations"]["nodes.get"]["legacy"].append(symbol)
    if json.loads(revised) != target:
        raise CandidateError("state.nodes.get review required: alias patch mismatch")
    patch = difflib.unified_diff(original.splitlines(True), revised.splitlines(True),
                                 fromfile=f"a/{rel}", tofile=f"b/{rel}")
    _write_file(workdir / "patches/core.nodes.get.patch", "".join(patch).encode())
    path.write_text(revised, encoding="utf-8")


def _generate_manifest_stage(
    workdir: Path,
    env: dict[str, str],
    py: str,
    *,
    media_abi16_candidate: bool = False,
) -> dict[str, Any]:
    """Run generic --all into a temp output (fresh BLOCKERS evidence), retry
    within a bounded limit after exact isolated dropped-edge line-coordinate
    repairs, then run the media/candidate manifest generation and isolated
    cutover checker.  Every attempt and repair step is preserved as evidence."""
    commands: dict[str, Any] = {}
    blockers_path = workdir / "capabilities" / "BLOCKERS.md"
    original_blockers = blockers_path.read_bytes() if blockers_path.is_file() else None
    evidence_dir = workdir / "generic-all-evidence"
    evidence_dir.mkdir(parents=True, exist_ok=True)
    max_attempts = 1 + MAX_GENERIC_ALL_REPAIR_RETRIES

    first_result, _first_text, _first_sha, first_evidence = _run_generic_all_attempt(
        workdir, env, py, blockers_path,
    )
    attempts = [first_result]
    repair_result: dict[str, Any] = {
        "applied": False, "repairs": [], "rejected": [], "patches": [], "steps": [],
    }
    first_failure = None
    generic_evidence: dict[str, Any] | None = first_evidence

    if generic_evidence is None:
        first_failure = _attempt_summary(first_result)
        # Restore the copied tracked blockers before any repair/retry so a
        # failed/partial run never supplies fresh evidence to the checker.
        if original_blockers is not None:
            blockers_path.write_bytes(original_blockers)
        while len(attempts) < max_attempts:
            step = repair_dropped_edge_line_drift(workdir)
            step["repair_step"] = len(repair_result["steps"]) + 1
            repair_result["steps"].append(step)
            repair_result["applied"] = repair_result["applied"] or step.get("applied", False)
            repair_result["repairs"].extend(step.get("repairs") or [])
            repair_result["rejected"].extend(step.get("rejected") or [])
            repair_result["patches"].extend(step.get("patches") or [])
            if step.get("patches"):
                patch_dir = evidence_dir / "patches"
                patch_dir.mkdir(parents=True, exist_ok=True)
                for patch in step["patches"]:
                    patch_file = patch_dir / f"{patch['capability']}.overrides.dropped_edges.patch"
                    if patch_file.exists():
                        patch_file = patch_dir / (
                            f"{patch['capability']}.overrides.dropped_edges."
                            f"step{step['repair_step']}.patch"
                        )
                    patch_file.write_text(patch["diff"], encoding="utf-8")
                    patch["evidence_patch"] = str(patch_file.relative_to(workdir))
                    patch["evidence_patch_sha256"] = sha256_file(patch_file)
            if not step.get("applied"):
                break
            retry_result, _retry_text, _retry_sha, retry_evidence = _run_generic_all_attempt(
                workdir, env, py, blockers_path,
            )
            attempts.append(retry_result)
            if retry_evidence is not None:
                generic_evidence = retry_evidence
                break
            if original_blockers is not None:
                blockers_path.write_bytes(original_blockers)
        if generic_evidence is None:
            last_result = attempts[-1]
            last_summary = _attempt_summary(last_result)
            if len(attempts) == 1:
                generic_evidence = {
                    "error": "generic manifest_gen --all did not produce a blockers report",
                    "returncode": first_result.get("returncode"),
                    "error_line": first_failure.get("error_line"),
                    "stderr_tail": first_failure.get("stderr_tail"),
                    "establishes_library_edge": False,
                    "blockers_report_generated": False,
                }
            else:
                generic_evidence = {
                    "error": "generic manifest_gen --all retry after line repair did not produce a blockers report",
                    "returncode": last_result.get("returncode"),
                    "error_line": last_summary.get("error_line"),
                    "stderr_tail": last_summary.get("stderr_tail"),
                    "establishes_library_edge": False,
                    "blockers_report_generated": False,
                }
    else:
        first_failure = None

    retried = len(attempts) > 1
    if retried:
        commands["generic_all_generate_first"] = attempts[0]
        if len(attempts) > 2:
            for idx, result in enumerate(attempts[1:-1], start=2):
                commands[f"generic_all_generate_attempt_{idx}"] = result
        commands["generic_all_generate"] = attempts[-1]
    else:
        commands["generic_all_generate"] = first_result

    assert generic_evidence is not None
    generic_evidence["attempts"] = [_attempt_summary(result) for result in attempts]
    generic_evidence["first_failure"] = first_failure
    generic_evidence["repair"] = repair_result
    generic_evidence["retried_after_repair"] = retried
    generic_evidence["max_attempts"] = max_attempts
    generic_evidence["bounded_repair_steps"] = len(repair_result["steps"])
    if generic_evidence.get("blockers_report_generated"):
        _copy_bytes(blockers_path, evidence_dir / "BLOCKERS.md")
        generic_evidence["fresh_blockers_copied"] = True
    else:
        generic_evidence["fresh_blockers_copied"] = False
        if (evidence_dir / "BLOCKERS.md").exists():
            (evidence_dir / "BLOCKERS.md").unlink()

    if media_abi16_candidate:
        _map_candidate_node_lookup(workdir)
        # manifest_gen requires --out outside the script's repository copy and
        # absent/empty.  Use a sibling temporary directory, then merge the
        # generated core+media artifacts into the isolated candidate copy.
        candidate_out = Path(tempfile.mkdtemp(prefix="media-abi16-candidate-"))
        try:
            commands["manifest_generate"] = _run(
                [py, "tools/controller_migration/manifest_gen.py",
                 "--cap", "media", "--media-abi16-candidate", "--out", str(candidate_out)],
                workdir, env,
            )
            if commands["manifest_generate"].get("returncode") == 0 and candidate_out.is_dir():
                _merge_abi16_candidate_outputs(candidate_out, workdir / "capabilities")
        finally:
            shutil.rmtree(candidate_out, ignore_errors=True)
    else:
        commands["manifest_generate"] = _run(
            [py, "tools/controller_migration/manifest_gen.py", "--cap", "media",
             "--out", str(workdir / "capabilities")],
            workdir, env,
        )
    log_dir = workdir / "logs"
    log_dir.mkdir(parents=True, exist_ok=True)
    (log_dir / "manifest_gen.stdout").write_text(
        commands["manifest_generate"].get("stdout", ""), encoding="utf-8"
    )
    # Record generic-vs-candidate version differences alongside evidence.
    candidate_media_doc = _load_json_optional(workdir / "capabilities/media/manifest.json") or {}
    candidate_manifest = (
        candidate_media_doc.get("manifest") if isinstance(candidate_media_doc, dict) else {}
    )
    candidate_media_contract = (
        candidate_manifest.get("contract") if isinstance(candidate_manifest, dict) else {}
    )
    candidate_core_doc = _load_json_optional(workdir / "capabilities/core/core.json") or {}
    candidate_core_contract = (
        candidate_core_doc.get("contract") if isinstance(candidate_core_doc, dict) else {}
    )
    generic_evidence["candidate_core_contract"] = candidate_core_contract
    generic_evidence["candidate_core_contract_minor"] = (
        candidate_core_contract.get("minor") if isinstance(candidate_core_contract, dict) else None
    )
    generic_evidence["candidate_media_manifest_contract"] = candidate_media_contract
    generic_evidence["candidate_media_manifest_minor"] = (
        candidate_media_contract.get("minor") if isinstance(candidate_media_contract, dict) else None
    )
    generic_evidence["version_differences"] = {
        "scope": "generic --all output (temporary, blockers evidence only) vs candidate --media-abi16-candidate output",
        "generic_media_manifest_minor": generic_evidence.get("generic_media_manifest_minor"),
        "candidate_media_manifest_minor": generic_evidence.get("candidate_media_manifest_minor"),
        "generic_core_contract_minor": generic_evidence.get("generic_core_contract_minor"),
        "candidate_core_contract_minor": generic_evidence.get("candidate_core_contract_minor"),
    }
    (evidence_dir / "summary.json").write_text(dump_json(generic_evidence), encoding="utf-8")

    cutover_report = None
    if (workdir / "scripts/check_media_cutover.py").is_file():
        commands["cutover_check"] = _run(
            [py, "scripts/check_media_cutover.py", "--repo", str(workdir), "--json"],
            workdir, env,
        )
        try:
            cutover_doc = json.loads(commands["cutover_check"].get("stdout") or "")
        except json.JSONDecodeError:
            cutover_doc = None
        cutover_report = _compact_cutover_report(cutover_doc)
    return {
        "commands": commands,
        "cutover_report": cutover_report,
        "generic_evidence": generic_evidence,
    }


def _recapture_variant(
    workdir: Path,
    env: dict[str, str],
    py: str,
    out: Path,
    *,
    variant: str,
    as_of: str,
) -> dict[str, Any]:
    """Run capture.py and capture.py --check inside an isolated candidate copy.

    Never touches repository fixtures.  Copies recaptured candidate M0 fixtures
    and refreshed provenance below candidate/recaptured-m0/<variant>, and
    updates the isolated workdir's candidate fixture copies for manifest
    generation when capture succeeds.
    """
    capture_script = workdir / "docs/media-migration/m0/capture.py"
    if not capture_script.is_file():
        return {
            "variant": variant,
            "status": "not_available",
            "reason": "capture.py missing from isolated snapshot",
            "capture_returncode": None,
            "check_returncode": None,
            "verified": False,
        }
    capture_cmd = _run([py, "docs/media-migration/m0/capture.py"], workdir, env, timeout=300)
    check_cmd = _run([py, "docs/media-migration/m0/capture.py", "--check"], workdir, env, timeout=300)
    result: dict[str, Any] = {
        "variant": variant,
        "capture_returncode": capture_cmd.get("returncode"),
        "check_returncode": check_cmd.get("returncode"),
        "capture_command": capture_cmd,
        "check_command": check_cmd,
        "verified": capture_cmd.get("returncode") == 0 and check_cmd.get("returncode") == 0,
        "capture_stdout": (capture_cmd.get("stdout") or "").strip(),
        "capture_check_stdout": (check_cmd.get("stdout") or "").strip(),
        "copied_to": None,
    }
    if capture_cmd.get("returncode") != 0:
        result["status"] = "capture_failed"
        return result
    try:
        provenance_report = prepare_fixture_candidate(workdir, as_of)
    except CandidateError as exc:
        result["status"] = "provenance_failed"
        result["reason"] = str(exc)
        return result
    fixture_dir = workdir / "docs/media-migration/m0/fixtures"
    fixture_hashes = {
        path.name: sha256_file(path) for path in sorted(fixture_dir.glob("*.json"))
    }
    dest = out / "candidate" / "recaptured-m0" / variant
    _copy_bytes(workdir / "capabilities/media/fixtures/PROVENANCE.json", dest / "PROVENANCE.json")
    _copy_bytes(workdir / "docs/controller-migration/ownership-map.json", dest / "ownership-map.json")
    dest_fixtures = dest / "fixtures"
    dest_fixtures.mkdir(parents=True, exist_ok=True)
    for path in sorted(fixture_dir.glob("*.json")):
        _copy_bytes(path, dest_fixtures / path.name)
    capmap = _load_json_optional(workdir / "docs/controller-migration/capability-map.json") or {}
    isolated_a3 = (
        capmap.get("inventory", {}).get("controller_inventory_sha256")
        if isinstance(capmap, dict) else None
    )
    captured_inventory = provenance_report.get("captured_fixture_inventory_sha256")
    result.update({
        "status": "recaptured" if result["verified"] else "recaptured_check_failed",
        "fixture_hashes": fixture_hashes,
        "candidate_provenance_sha256": sha256_file(dest / "PROVENANCE.json"),
        "candidate_provenance_controller_inventory_sha256": captured_inventory,
        "isolated_a3_inventory_sha256": isolated_a3,
        "candidate_inventory_matches_isolated_a3": (
            bool(captured_inventory) and captured_inventory == isolated_a3
        ),
        "copied_to": str(dest),
    })
    return result


def render_report_md(report: dict[str, Any]) -> str:
    lines: list[str] = []
    w = lines.append
    w("# Media contract candidate (isolated, read-only derivation)")
    w("")
    w("Generated by `scripts/prepare_media_contract.py` from one observed snapshot of the working tree. "
      "No generated artifact, sign-off, or ABI/cutover claim in the repository was modified.")
    w("")
    w("## Pinned observed inputs")
    w("")
    snap = report["snapshot"]
    w(f"- Observed git HEAD: `{snap['git'].get('head') or 'unknown'}`")
    w(f"- Observed controller inventory SHA-256: `{snap['observed_controller_inventory_sha256']}` "
      f"({snap['observed_controller_file_count']} files)")
    w(f"- Candidate A3 inventory SHA-256: `{report['analysis'].get('candidate_a3_inventory_sha256')}`")
    w(f"- Candidate media inventory A3 SHA-256: "
      f"`{report['analysis'].get('candidate_media_inventory_a3_sha256')}`")
    w(f"- Candidate provenance controller inventory SHA-256: "
      f"`{report['analysis'].get('candidate_provenance_controller_inventory_sha256')}`")
    w(f"- Candidate ABI 1.6 mode (`--media-abi16-candidate`): "
      f"`{report.get('media_abi16_candidate')}`")
    w("")
    w("## OpenAPI staleness and candidate route scopes")
    w("")
    oa = report.get("openapi_diagnostics", {})
    diff = oa.get("diff", {})
    w(f"- Existing working-tree OpenAPI stale before regeneration: "
      f"`{str(oa.get('stale_before')).lower()}`")
    w(f"- Added paths: `{', '.join(diff.get('added_paths') or []) or 'none'}`")
    w(f"- Removed paths: `{', '.join(diff.get('removed_paths') or []) or 'none'}`")
    w("")
    w("| Route | Scope | Expected | Handler | Location | Present |")
    w("|---|---|---|---|---|---|")
    for key, route in sorted(report["analysis"].get("new_routes", {}).items()):
        w(f"| `{key}` | `{route.get('derived_scope')}` | `{route.get('expected_scope')}` | "
          f"`{route.get('handler')}` | `{route.get('location')}` | "
          f"{route.get('present_in_candidate_manifest')} |")
    w("")
    receiver_modules = report.get("receiver_modules") or {}
    if receiver_modules:
        w("## Conditional receiver modules and opt-in route scopes")
        w("")
        w("Receiver routes are conditional on isolated `OZMA_MEDIA_KODI_DEVICE_ID`; "
          "default and opt-in outputs are kept separate.")
        w("")
        for name in RECEIVER_MODULES:
            w(f"- `controller/{name}` present: `{(receiver_modules.get('present') or {}).get(name)}`")
        w(f"- All receiver modules present: `{receiver_modules.get('all_present')}`")
        w(f"- Final run required after modules land: `{receiver_modules.get('final_run_required')}`")
        scan_patch = (
            (report.get("module_ownership_candidate") or {}).get("conditional_receiver_scan_patch") or {}
        )
        w(f"- Isolated conditional receiver scan patch applied: `{scan_patch.get('applied')}` "
          f"({scan_patch.get('reason')})")
        if receiver_modules.get("note"):
            w(f"- Note: {receiver_modules.get('note')}")
        w("")
        opt_in = report.get("receiver_opt_in") or {}
        w(f"- Opt-in status: `{opt_in.get('status')}`")
        w(f"- Isolated env key: `{opt_in.get('env_key')}` (synthetic value `{opt_in.get('env_value')}`)")
        w(f"- Provider/network calls: `{opt_in.get('provider_network_calls')}`")
        w("")
        w("| Route | Default present | Opt-in scope | Expected | Opt-in present | Opt-in handler |")
        w("|---|---|---|---|---|---|")
        default_routes = opt_in.get("default_routes") or {}
        opt_in_routes = opt_in.get("routes") or {}
        for key in sorted(set(default_routes) | set(opt_in_routes)):
            default_route = default_routes.get(key) or {}
            opt_route = opt_in_routes.get(key) or {}
            w(f"| `{key}` | `{default_route.get('present_in_candidate_manifest')}` | "
              f"`{opt_route.get('derived_scope')}` | `{opt_route.get('expected_scope')}` | "
              f"`{opt_route.get('present_in_candidate_manifest')}` | "
              f"`{opt_route.get('handler')}` |")
        w("")
        opt_hashes = opt_in.get("candidate_output_hashes") or {}
        if opt_hashes:
            w("Opt-in candidate output hashes:")
            w("")
            for name, digest in sorted(opt_hashes.items()):
                w(f"- `{name}`: `{digest}`")
            w("")
    w("## M0 provenance candidate")
    w("")
    prov = report["provenance"]
    w(f"- Current source fixtures: {prov['source_fixture_count']}")
    w(f"- Existing copies missing: `{', '.join(prov['existing_missing_copies']) or 'none'}`")
    w(f"- Existing copies differing from source: "
      f"{len(prov['existing_source_drift'])} "
      f"(`{', '.join(d['copy'] for d in prov['existing_source_drift']) or 'none'}`)")
    w(f"- Candidate PROVENANCE SHA-256: `{prov['candidate_provenance_sha256']}`")
    w(f"- Captured fixture inventory SHA-256: `{prov.get('captured_fixture_inventory_sha256')}`")
    final_prov = report["analysis"].get("provenance_gaps") or {}
    w(f"- Final candidate fixture origin: `{final_prov.get('candidate_fixture_origin')}`; "
      f"final provenance SHA-256: `{final_prov.get('candidate_provenance_sha256')}`; "
      f"matches candidate A3: `{final_prov.get('matches_candidate_a3')}`")
    recapture = report.get("candidate_m0_recapture")
    if recapture:
        w("")
        w("### Isolated M0 recapture (`--recapture-m0`)")
        w("")
        for variant, item in sorted(recapture.items()):
            w(f"- `{variant}`: status `{item.get('status')}`, capture rc `{item.get('capture_returncode')}`, "
              f"check rc `{item.get('check_returncode')}`, verified `{item.get('verified')}`, "
              f"inventory matches A3 `{item.get('candidate_inventory_matches_isolated_a3')}`")
            if item.get("copied_to"):
                w(f"  - isolated recaptured copies: `{item.get('copied_to')}`")
    w("")
    w("## Generator diagnostics and gaps")
    w("")
    gates = report["analysis"]["a3_gates"]
    w(f"- A3 capability-map gate pass: `{gates.get('capability_map_gate_pass')}`")
    w(f"- A3 ownership gate pass: `{gates.get('ownership_gate_pass')}`")
    w(f"- A3 callback-graph gate: `{gates.get('callback_graph_gate')}`")
    dep = report["analysis"]["dependency_gaps"]
    w(f"- Media still requires served video-streams contract: "
      f"`{dep.get('video_streams_contract_required')}`")
    w(f"- Library edge contract requirement dropped: "
      f"`{dep.get('library_edge_contract_requirement_dropped')}`")
    w(f"- Contract still says video-streams is still required: "
      f"`{dep.get('contract_md_still_requires_video_streams')}`")
    abi = report["analysis"]["abi_gaps"]
    w(f"- Candidate manifest ABI minor: `{abi.get('candidate_manifest_minor')}` "
      f"(required `{abi.get('required_abi_minor_by_checker')}`)")
    w(f"- Candidate core ABI minor: `{abi.get('candidate_core_minor')}`")
    w(f"- Generator ABI served minor: `{abi.get('manifest_gen_abi_served_minor')}`")
    counts = report.get("candidate_combined_counts") or {}
    for label in ("default", "opt-in"):
        item = counts.get(label)
        if not isinstance(item, dict):
            continue
        core, media, combined = item["core"], item["media"], item["combined"]
        w(f"- Candidate core+media counts (`{label}`): capabilities `{item['capabilities']}`; "
          f"core routes/operations/issues `{core['routes']}/{core['operations']}/{core['issues']}`; "
          f"media `{media['routes']}/{media['operations']}/{media['issues']}`; "
          f"combined `{combined['routes']}/{combined['operations']}/{combined['issues']}`")
    w("")
    generic = report.get("generic_all_evidence") or {}
    if generic:
        w("### Generic `manifest_gen.py --all` supporting evidence")
        w("")
        w("Generic `--all` runs separately into a temporary `--out`; only its generated "
          "`--blockers` file is copied into the isolated working copy and candidate evidence dir. "
          "Version differences versus the media-only ABI 1.6 candidate are marked explicitly.")
        w("")
        for label in ("default", "opt-in"):
            item = generic.get(label)
            if not isinstance(item, dict):
                w(f"- `{label}`: not run")
                continue
            w(f"- `{label}`: establishes library edge `{item.get('establishes_library_edge')}`; "
              f"generic media manifest ABI minor `{item.get('generic_media_manifest_minor')}` vs "
              f"candidate ABI minor `{item.get('candidate_media_manifest_minor')}`; "
              f"generic core contract ABI minor `{item.get('generic_core_contract_minor')}` vs "
              f"candidate core minor `{item.get('candidate_core_contract_minor')}`")
            if item.get("error_line"):
                w(f"  - generic --all failed (rc `{item.get('returncode')}`): `{item.get('error_line')}`")
            attempts = item.get("attempts") or []
            if attempts:
                w("  - attempts: " + "; ".join(
                    f"#{idx + 1} rc={attempt.get('returncode')}"
                    + (f" ({attempt.get('error_line')})" if attempt.get("error_line") else "")
                    for idx, attempt in enumerate(attempts)
                ))
            first_failure = item.get("first_failure")
            if isinstance(first_failure, dict) and first_failure:
                w(f"  - preserved first failure: rc `{first_failure.get('returncode')}`; "
                  f"`{first_failure.get('error_line')}`")
            repair = item.get("repair") or {}
            for entry in repair.get("repairs") or []:
                w(f"  - repaired isolated override line coordinate: `{entry.get('old_key')}` -> "
                  f"`{entry.get('new_key')}` (reason preserved=`{entry.get('reason_preserved')}`, "
                  f"owner=`{entry.get('owner')}`, method=`{entry.get('method')}`, "
                  f"module=`{entry.get('module')}`)")
            for entry in repair.get("rejected") or []:
                w(f"  - rejected stale entry `{entry.get('old_key')}`: {entry.get('reason')} "
                  f"(matches={entry.get('match_count')})")
            for patch in repair.get("patches") or []:
                w(f"  - review patch: `{patch.get('evidence_patch')}` "
                  f"(sha256 `{patch.get('evidence_patch_sha256')}`)")
            if item.get("blockers_library_edge_line"):
                w(f"  - fresh blockers row: `{item.get('blockers_library_edge_line')}`")
            if item.get("blockers_sha256"):
                w(f"  - fresh blockers SHA-256: `{item.get('blockers_sha256')}`; copied to "
                  f"`candidate/{label if label == 'default' else 'opt-in'}/generic-all/BLOCKERS.md`")
        w("")
    manifest_issues = dep.get("candidate_manifest_issues") or []
    if manifest_issues:
        w("Manifest generator issues in the candidate:")
        w("")
        for issue in manifest_issues:
            w(f"- {issue}")
        w("")
    cutover = report.get("candidate_cutover_check")
    if cutover:
        w("## Candidate check_media_cutover result (isolated copy only)")
        w("")
        w(f"- status: `{cutover.get('status')}`")
        w(f"- automated_checks_passed: `{cutover.get('automated_checks_passed')}`")
        w(f"- cutover_ready: `{cutover.get('cutover_ready')}`")
        for gate in cutover.get("gates", []):
            w(f"- `{gate['id']}`: `{gate['status']}` — {gate.get('summary')}")
        w("")
    w("## Candidate output files")
    w("")
    w("Machine-readable evidence: `report.json`. Candidate artifacts are under `candidate/`; "
      "command output is under `logs/`. These are isolated copies for review, not promoted outputs.")
    w("")
    return "\n".join(lines)


def _receiver_modules_state(workdir: Path) -> dict[str, Any]:
    present = {
        name: (workdir / "controller" / name).is_file() for name in RECEIVER_MODULES
    }
    missing = [name for name, exists in present.items() if not exists]
    all_present = not missing
    return {
        "present": present,
        "all_present": all_present,
        "missing": missing,
        "final_run_required": not all_present,
        "note": (
            None
            if all_present
            else "Missing controller module(s): "
                 + ", ".join(f"controller/{name}" for name in missing)
                 + ". Receiver opt-in route capture was skipped; rerun the candidate once both modules are present."
        ),
    }


def _candidate_provenance_gaps(
    workdir: Path, analysis: dict[str, Any], provenance_report: dict[str, Any],
    *, recaptured: bool,
) -> dict[str, Any]:
    prov = _load_json_optional(workdir / "capabilities/media/fixtures/PROVENANCE.json") or {}
    fixture_dir = workdir / "capabilities/media/fixtures/m0"
    hashes = (
        _fixture_inventory_hashes(sorted(fixture_dir.glob("*.json")))
        if fixture_dir.is_dir() else {}
    )
    fixture_inv = next(iter(hashes)) if len(hashes) == 1 else None
    return {
        "captured_fixture_inventory_sha256": fixture_inv,
        "candidate_provenance_controller_inventory_sha256": (
            prov.get("controller_inventory_sha256") if isinstance(prov, dict) else None
        ),
        "candidate_provenance_sha256": sha256_file(
            workdir / "capabilities/media/fixtures/PROVENANCE.json"
        ),
        "candidate_fixture_origin": (
            "recaptured-isolated-candidate" if recaptured else "copied-source"
        ),
        "candidate_a3_inventory_sha256": analysis.get("candidate_a3_inventory_sha256"),
        "candidate_media_inventory_a3_sha256": analysis.get("candidate_media_inventory_a3_sha256"),
        "matches_candidate_a3": fixture_inv == analysis.get("candidate_a3_inventory_sha256"),
        "existing_copy_drift": provenance_report.get("existing_source_drift"),
        "existing_missing_copies": provenance_report.get("existing_missing_copies"),
        "existing_capture": provenance_report.get("existing_capture"),
        "source_capture_sha256": provenance_report.get("source_capture_sha256"),
        "source_readme_sha256": provenance_report.get("source_readme_sha256"),
    }


def prepare_candidate(
    repo: Path,
    out: Path,
    *,
    as_of: str | None = None,
    recapture_m0: bool = False,
    receiver_device_id: str = DEFAULT_RECEIVER_DEVICE_ID,
    media_abi16_candidate: bool = False,
) -> dict[str, Any]:
    repo = repo.resolve()
    out = out.resolve()
    if not repo.is_dir():
        raise CandidateError(f"repository root is missing: {repo}")
    if out == repo or repo in out.parents:
        raise CandidateError(
            "--out must be outside the repository; this tool only writes isolated candidate output"
        )
    if out.exists() and any(out.iterdir()):
        raise CandidateError(f"--out already exists and is not empty: {out}")
    if (
        not isinstance(receiver_device_id, str)
        or not re.fullmatch(r"[A-Za-z0-9._:-]{1,128}", receiver_device_id)
    ):
        raise CandidateError("--receiver-device-id must be 1 to 128 URL-safe identifier characters")

    as_of = as_of or datetime.now(timezone.utc).date().isoformat()
    out.mkdir(parents=True, exist_ok=True)
    base_dir = Path(tempfile.mkdtemp(prefix="media-contract-base-"))
    workdir_default = Path(tempfile.mkdtemp(prefix="media-contract-default-"))
    workdir_opt_in: Path | None = None
    commands: dict[str, Any] = {}
    try:
        snapshot = snapshot_repo(repo, base_dir)
        git_dir = snapshot["git"].get("git_dir")
        env = _run_env(git_dir)
        # A relative PATH can yield a relative executable. Child commands run
        # in isolated directories; keep the venv symlink when anchoring it.
        py = os.path.abspath(sys.executable) if sys.executable else "python3"

        # Preserve the pre-candidate manifest in the isolated tree for a
        # route/scope delta comparison.
        previous_manifest = base_dir / "capabilities/media/manifest.json"
        if previous_manifest.is_file():
            _copy_bytes(previous_manifest, base_dir / "candidate-previous-manifest.json")

        old_openapi = _load_json_optional(
            base_dir / "docs/controller-migration/openapi-working-tree.json"
        )
        old_openapi_paths = _openapi_paths(old_openapi)

        # Baseline diagnostics before candidate repairs in the temp copy.
        commands["openapi_check_before"] = _run(
            [py, "tools/controller_migration/openapi_working_tree.py", "--check"], base_dir, env
        )
        commands["capability_map_check_before"] = _run(
            [py, "tools/controller_migration/capability_map.py", "--check"], base_dir, env
        )
        commands["ownership_check_before"] = _run(
            [py, "tools/controller_migration/ownership_map.py", "--check"], base_dir, env
        )
        commands["callback_graph_check_before"] = _run(
            [py, "tools/controller_migration/callback_graph.py", "--check"], base_dir, env
        )
        commands["manifest_check_before"] = _run(
            [py, "tools/controller_migration/manifest_gen.py", "--check", "--cap", "media",
             "--out", str(base_dir / "capabilities")],
            base_dir, env,
        )

        capmap_path = base_dir / "tools/controller_migration/capability_map.py"
        table_text = _read_text(capmap_path)
        if table_text is None:
            raise CandidateError("snapshot capability_map.py missing")
        existing_keys = parse_module_table_keys(table_text)
        module_rows, unresolved_modules = derive_module_rows(base_dir, existing_keys)
        module_patch = patch_capability_map(base_dir, module_rows)
        receiver_scan_patch = patch_conditional_receiver_scanning(base_dir)

        provenance_report = prepare_fixture_candidate(base_dir, as_of)
        receiver_modules = _receiver_modules_state(base_dir)

        # Clone the prepared isolated base into distinct default and opt-in
        # workdirs.  The default candidate never sees the receiver env var.
        combined_expected = {**EXPECTED_NEW_ROUTES, **EXPECTED_RECEIVER_ROUTES}
        receiver_keys = {f"{method} {path}" for method, path in EXPECTED_RECEIVER_ROUTES}

        shutil.copytree(base_dir, workdir_default, dirs_exist_ok=True)
        default_a3_commands = _generate_a3_stage(workdir_default, env, py)
        commands.update(default_a3_commands)
        recapture_results: dict[str, Any] | None = None
        if recapture_m0:
            recapture_results = {}
            recapture_results["default"] = _recapture_variant(
                workdir_default, _run_env(git_dir), py, out,
                variant="default", as_of=as_of,
            )
            _write_recapture_logs(out, recapture_results["default"])
        default_manifest_stage = _generate_manifest_stage(
            workdir_default, env, py, media_abi16_candidate=media_abi16_candidate,
        )
        commands.update(default_manifest_stage["commands"])
        candidate_cutover = default_manifest_stage["cutover_report"]
        default_generic_evidence = default_manifest_stage.get("generic_evidence")
        new_openapi = _load_json_optional(
            workdir_default / "docs/controller-migration/openapi-working-tree.json"
        )

        # Analyze the default candidate.  Receiver routes are looked up too so
        # the default output records them as absent rather than conflating them
        # with the opt-in candidate.
        analysis = analyze_candidate(
            workdir_default, snapshot, as_of, expected_routes=combined_expected,
            include_core_outputs=media_abi16_candidate,
        )
        all_default_new_routes = analysis.pop("new_routes")
        analysis["receiver_routes_default"] = {
            key: value for key, value in all_default_new_routes.items() if key in receiver_keys
        }
        analysis["new_routes"] = {
            key: value for key, value in all_default_new_routes.items() if key not in receiver_keys
        }
        analysis["media_abi16_candidate"] = media_abi16_candidate
        analysis["a3_gates"]["openapi_stale_diagnostic"] = {
            "check_before": commands["openapi_check_before"],
            "check_after": commands["openapi_check_after"],
            "stale_before": commands["openapi_check_before"].get("returncode") != 0,
        }
        stale_before = (
            commands["openapi_check_before"].get("returncode") != 0
            or "stale" in (commands["openapi_check_before"].get("stdout") or "").lower()
        )
        analysis["a3_gates"]["openapi_stale_diagnostic"]["stale_before"] = stale_before
        analysis["a3_gates"]["openapi_stale_diagnostic"]["old_path_count"] = len(old_openapi_paths)
        openapi_diff = diff_openapi(old_openapi, new_openapi)
        analysis["a3_gates"]["openapi_diff"] = openapi_diff
        analysis["a3_gates"]["openapi_stale_diagnostic"]["diff"] = openapi_diff
        default_recaptured = bool(
            recapture_results and recapture_results.get("default", {}).get("capture_returncode") == 0
        )
        analysis["provenance_gaps"] = _candidate_provenance_gaps(
            workdir_default, analysis, provenance_report, recaptured=default_recaptured,
        )
        default_combined_counts = _combined_counts(workdir_default)

        # Conditional receiver opt-in candidate, kept in its own workdir and
        # output tree.  Only the synthetic receiver device id is injected; all
        # ambient OZMA media/provider env vars were stripped by _run_env.
        opt_in_commands: dict[str, Any] = {}
        opt_in_counts: dict[str, Any] | None = None
        opt_in_generic_evidence: dict[str, Any] | None = None
        opt_in: dict[str, Any] = {
            "status": "not_run_missing_modules",
            "env_key": "OZMA_MEDIA_KODI_DEVICE_ID",
            "env_value": receiver_device_id,
            "provider_network_calls": False,
            "final_run_required": not receiver_modules["all_present"],
            "expected_routes": {
                f"{m} {p}": {"scope": exp["scope"]} for (m, p), exp in EXPECTED_RECEIVER_ROUTES.items()
            },
            "default_routes": analysis["receiver_routes_default"],
            "routes": {},
            "candidate_a3_inventory_sha256": None,
            "candidate_media_inventory_a3_sha256": None,
            "candidate_output_hashes": {},
        }
        if not receiver_modules["all_present"]:
            opt_in["reason"] = receiver_modules["note"]
            opt_in["routes"] = {
                key: {
                    **value,
                    "derived_scope": None,
                    "scope_matches": False,
                    "present_in_candidate_manifest": False,
                }
                for key, value in analysis["receiver_routes_default"].items()
            }
        else:
            env_opt_in = _run_env(git_dir, receiver_device_id=receiver_device_id)
            workdir_opt_in = Path(tempfile.mkdtemp(prefix="media-contract-optin-"))
            shutil.copytree(base_dir, workdir_opt_in, dirs_exist_ok=True)
            opt_a3_commands = _generate_a3_stage(workdir_opt_in, env_opt_in, py)
            opt_in_commands.update(opt_a3_commands)
            if recapture_m0:
                assert recapture_results is not None
                recapture_results["opt-in"] = _recapture_variant(
                    workdir_opt_in, env_opt_in, py, out,
                    variant="opt-in", as_of=as_of,
                )
                _write_recapture_logs(out, recapture_results["opt-in"])
            opt_manifest_stage = _generate_manifest_stage(
                workdir_opt_in, env_opt_in, py, media_abi16_candidate=media_abi16_candidate,
            )
            opt_in_commands.update(opt_manifest_stage["commands"])
            opt_in_generic_evidence = opt_manifest_stage.get("generic_evidence")
            opt_analysis = analyze_candidate(
                workdir_opt_in, snapshot, as_of, expected_routes=combined_expected,
                include_core_outputs=media_abi16_candidate,
            )
            all_opt_routes = opt_analysis["new_routes"]
            receiver_routes = {
                key: value for key, value in all_opt_routes.items() if key in receiver_keys
            }
            opt_recaptured = bool(
                recapture_results and recapture_results.get("opt-in", {}).get("capture_returncode") == 0
            )
            opt_in_counts = _combined_counts(workdir_opt_in)
            opt_in.update({
                "routes": receiver_routes,
                "playback_routes": {
                    key: value for key, value in all_opt_routes.items() if key not in receiver_keys
                },
                "candidate_a3_inventory_sha256": opt_analysis.get("candidate_a3_inventory_sha256"),
                "candidate_media_inventory_a3_sha256": opt_analysis.get(
                    "candidate_media_inventory_a3_sha256"
                ),
                "candidate_output_hashes": opt_analysis.get("candidate_output_hashes", {}),
                "manifest_route_count": opt_analysis.get("candidate_manifest_route_count"),
                "route_scope_changes_from_previous_manifest": opt_analysis.get(
                    "route_scope_changes_from_previous_manifest"
                ),
                "abi_gaps": opt_analysis.get("abi_gaps"),
                "provenance_gaps": _candidate_provenance_gaps(
                    workdir_opt_in, opt_analysis, provenance_report,
                    recaptured=opt_recaptured,
                ),
                "candidate_cutover_check": opt_manifest_stage["cutover_report"],
                "generic_all_evidence": opt_in_generic_evidence,
                "media_abi16_candidate": media_abi16_candidate,
            })
            routes_ok = bool(receiver_routes) and all(
                route["present_in_candidate_manifest"] and route["scope_matches"]
                for route in receiver_routes.values()
            )
            manifest_rc = opt_in_commands["manifest_generate"].get("returncode")
            opt_in["status"] = "captured" if routes_ok and manifest_rc == 0 else "failed"
            opt_in["final_run_required"] = opt_in["status"] != "captured" or not receiver_modules["all_present"]
            if opt_in["status"] != "captured":
                opt_in["reason"] = "opt-in receiver generation did not produce all expected scoped routes"
            _copy_candidate_outputs(
                workdir_opt_in, out, subdir="candidate/opt-in",
                include_core=media_abi16_candidate,
            )
            _copy_generic_evidence(workdir_opt_in, out, subdir="candidate/opt-in")
            _write_logs(out, opt_in_commands, subdir="logs/opt-in")

        _copy_candidate_outputs(
            workdir_default, out, include_core=media_abi16_candidate,
        )
        _copy_generic_evidence(workdir_default, out, subdir="candidate")

        report = {
            "schema": REPORT_SCHEMA,
            "generated_utc": datetime.now(timezone.utc).isoformat(),
            "as_of_date": as_of,
            "read_only_checkout": True,
            "live_calls": False,
            "media_abi16_candidate": media_abi16_candidate,
            "repo": str(repo),
            "snapshot": snapshot,
            "module_ownership_candidate": {
                "existing_module_table_keys_count": len(existing_keys),
                "unresolved_missing_modules": unresolved_modules,
                "patch": module_patch,
                "conditional_receiver_scan_patch": receiver_scan_patch,
            },
            "receiver_modules": receiver_modules,
            "receiver_opt_in": opt_in,
            "provenance": provenance_report,
            "openapi_diagnostics": analysis["a3_gates"]["openapi_stale_diagnostic"],
            "analysis": analysis,
            "candidate_combined_counts": {
                "default": default_combined_counts,
                "opt-in": opt_in_counts,
            },
            "generic_all_evidence": {
                "default": default_generic_evidence,
                "opt-in": opt_in_generic_evidence,
            },
            "candidate_cutover_check": candidate_cutover,
            "candidate_m0_recapture": recapture_results,
            "commands": commands,
            "commands_opt_in": opt_in_commands,
        }
        (out / "candidate" / "patches").mkdir(parents=True, exist_ok=True)
        (out / "candidate" / "patches" / "capability_map.module_rows.patch").write_text(
            module_patch["diff"], encoding="utf-8"
        )
        if receiver_scan_patch.get("diff"):
            (out / "candidate" / "patches" / "ownership_map.conditional_receiver.patch").write_text(
                receiver_scan_patch["diff"], encoding="utf-8"
            )
        (out / "candidate" / "candidate-module-rows.json").write_text(
            dump_json({
                "rows": module_rows,
                "unresolved": unresolved_modules,
                "explicit_reviewed_map": {
                    key: {"owner": value[0], "reason": value[1]}
                    for key, value in CANDIDATE_MODULE_ROWS.items()
                },
                "receiver_modules": receiver_modules,
            }),
            encoding="utf-8",
        )
        _write_logs(out, commands)
        (out / "report.json").write_text(dump_json(report), encoding="utf-8")
        (out / "report.md").write_text(render_report_md(report), encoding="utf-8")
        return report
    finally:
        shutil.rmtree(base_dir, ignore_errors=True)
        shutil.rmtree(workdir_default, ignore_errors=True)
        if workdir_opt_in is not None:
            shutil.rmtree(workdir_opt_in, ignore_errors=True)


def _write_recapture_logs(out: Path, result: dict[str, Any]) -> None:
    variant = result.get("variant") or "unknown"
    capture_cmd = result.get("capture_command")
    check_cmd = result.get("check_command")
    commands = {}
    if isinstance(capture_cmd, dict):
        commands["capture"] = capture_cmd
    if isinstance(check_cmd, dict):
        commands["capture_check"] = check_cmd
    if commands:
        _write_logs(out, commands, subdir=f"logs/recapture-{variant}")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=(__doc__ or "").splitlines()[0])
    parser.add_argument(
        "--repo",
        default=str(Path(__file__).resolve().parents[1]),
        help="repository root to snapshot read-only (default: this checkout)",
    )
    parser.add_argument(
        "--out",
        required=True,
        help="isolated output directory outside the repository (must be empty or absent)",
    )
    parser.add_argument(
        "--as-of",
        help="UTC date recorded as candidate copied_utc_date (YYYY-MM-DD; default today)",
    )
    parser.add_argument(
        "--receiver-device-id",
        default=DEFAULT_RECEIVER_DEVICE_ID,
        help=(
            "synthetic OZMA_MEDIA_KODI_DEVICE_ID used only in the isolated opt-in "
            "receiver workdir (default: %(default)s)"
        ),
    )
    parser.add_argument(
        "--recapture-m0",
        action="store_true",
        help=(
            "also run capture.py and capture.py --check inside isolated candidate "
            "copies and write recaptured M0 fixtures under candidate/recaptured-m0/"
        ),
    )
    parser.add_argument(
        "--media-abi16-candidate",
        action="store_true",
        help=(
            "run manifest_gen.py --media-abi16-candidate into an isolated empty "
            "output, capturing candidate core+media artifacts together"
        ),
    )
    args = parser.parse_args(argv)
    if args.as_of and not re.fullmatch(r"\d{4}-\d{2}-\d{2}", args.as_of):
        print("error: --as-of must be YYYY-MM-DD", file=sys.stderr)
        return 2
    try:
        report = prepare_candidate(
            Path(args.repo), Path(args.out), as_of=args.as_of,
            recapture_m0=args.recapture_m0,
            receiver_device_id=args.receiver_device_id,
            media_abi16_candidate=args.media_abi16_candidate,
        )
    except CandidateError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2
    analysis = report["analysis"]
    print(f"candidate written to {Path(args.out).resolve()}")
    print(f"observed controller inventory: {report['snapshot']['observed_controller_inventory_sha256']}")
    print(f"default candidate A3 inventory: {analysis.get('candidate_a3_inventory_sha256')}")
    for key, route in sorted(analysis["new_routes"].items()):
        print(f"route {key}: scope={route.get('derived_scope')} expected={route.get('expected_scope')} "
              f"handler={route.get('handler')} present={route.get('present_in_candidate_manifest')}")
    modules = report.get("receiver_modules") or {}
    print(f"receiver modules present: {modules.get('present')} "
          f"(final run required: {modules.get('final_run_required')})")
    opt_in = report.get("receiver_opt_in") or {}
    print(f"receiver opt-in: status={opt_in.get('status')} "
          f"a3_inventory={opt_in.get('candidate_a3_inventory_sha256')}")
    for key, route in sorted((opt_in.get("routes") or {}).items()):
        print(f"receiver route {key}: scope={route.get('derived_scope')} "
              f"expected={route.get('expected_scope')} "
              f"present={route.get('present_in_candidate_manifest')} "
              f"handler={route.get('handler')}")
    print(f"media-abi16-candidate: {report.get('media_abi16_candidate')}")
    print(f"manifest ABI minor: {analysis['abi_gaps'].get('candidate_manifest_minor')} "
          f"(required {analysis['abi_gaps'].get('required_abi_minor_by_checker')}); "
          f"core ABI minor: {analysis['abi_gaps'].get('candidate_core_minor')}")
    print(f"video-streams still required: "
          f"{analysis['dependency_gaps'].get('video_streams_contract_required')}")
    print(f"unresolved module rows: {report['module_ownership_candidate']['unresolved_missing_modules']}")
    recapture = report.get("candidate_m0_recapture")
    if recapture:
        for variant, item in sorted(recapture.items()):
            print(f"M0 recapture {variant}: status={item.get('status')} "
                  f"capture_rc={item.get('capture_returncode')} "
                  f"check_rc={item.get('check_returncode')} "
                  f"verified={item.get('verified')} "
                  f"inventory_matches_a3={item.get('candidate_inventory_matches_isolated_a3')}")
    elif not args.recapture_m0:
        print("M0 recapture: not requested (use --recapture-m0 to run capture.py in isolated copies)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
