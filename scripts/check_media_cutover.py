#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Fail-closed local evidence checker for the Rust media migration/cutover.

The checker is deliberately read-only and local-only:

* it only reads files below ``--repo`` (default: this checkout);
* it never contacts a controller, provider, receiver, Jellyfin, or any network
  endpoint, and never invokes ``capture.py`` or a migration/import command;
* it never edits generated artifacts or sign-off files;
* a missing, malformed, stale, or contradictory artifact is a failure rather
  than a pass.

The automated gates cover fixture provenance drift, the generated media
manifest against the required A4.9 / ABI 1.6 ordered-credential vectors, and
the media -> ozma-media-probe <- video-streams dependency edge.  The K-media
sign-off is checked for completeness but remains a manual gate.  Formal B1
handoff, G-core, Rust media parity/shadow reads, and single-owner rollback are
reported as manual gates and are never promoted to ``pass`` by this checker,
even when prose mentions them: no local machine-verifiable acceptance artifact
exists for them in this checkout.

Exit status is 0 only when every automated and manual gate passes.  Otherwise
it is 1.  Use ``--json`` for a machine-readable report.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import re
import sys
from dataclasses import dataclass, field
from datetime import date
from pathlib import Path
from typing import Any

try:  # Python 3.11+
    import tomllib
except ModuleNotFoundError:  # pragma: no cover - old Python fallback
    tomllib = None  # type: ignore[assignment]


REPORT_SCHEMA = "ozma.media-cutover-evidence-check/1"
REQUIRED_ABI_MAJOR = 1
REQUIRED_ABI_MINOR = 6
REQUIRED_SDK_REVISION = 9  # A4.9

PROVENANCE_SCHEMA = "ozma.controller-migration.fixture-provenance/1"

STREAM_PATHS = (
    "/Videos/{item_id}/stream",
    "/emby/Videos/{item_id}/stream",
)
ORDERED_STREAM_CREDENTIALS = (
    {"in": "query", "name": "api_key"},
    {"in": "header", "name": "x-emby-token"},
    {"in": "header", "name": "authorization"},
)
REQUIRED_CREDENTIAL_VECTOR_IDS = (
    "compat.direct-stream-invalid-ticket-header-fallback",
    "compat.authorization.direct-stream-invalid-ticket-header-fallback",
    "compat.emby.direct-stream-invalid-ticket-header-fallback",
    "compat.emby.authorization.direct-stream-invalid-ticket-header-fallback",
    "compat.direct-stream-invalid-ticket-denied",
    "compat.authorization.direct-stream-invalid-ticket-denied",
    "compat.emby.direct-stream-invalid-ticket-denied",
    "compat.emby.authorization.direct-stream-invalid-ticket-denied",
    "compat.direct-stream-valid-ticket-priority",
    "compat.emby.direct-stream-valid-ticket-priority",
    "compat.direct-stream-header-source-order",
    "compat.emby.direct-stream-header-source-order",
)
REQUIRED_LIBRARY_API = {
    "routing.probe": (
        "ProbeError",
        "run_bounded_output",
        "probe_av1_rfc6381_codec",
        "probe_local_file",
    ),
    "routing.ffmpeg_provider": (
        "FfmpegDiscoveryError",
        "FfmpegBuildInventory",
        "discover_ffmpeg_build",
    ),
    "routing.formats": (
        "EvidenceBasis",
        "EvidenceFreshness",
        "PropertyEvidence",
        "VideoFormat",
        "AudioFormat",
        "SubtitleFormat",
        "MediaPresentationFormat",
    ),
    "gpu_order": ("nvenc_child_environment",),
}
FORBIDDEN_LIBRARY_DEPENDENCIES = frozenset({"ozma-media", "ozma-encode"})

PASS = "pass"
FAIL = "fail"
MANUAL = "manual_required"


@dataclass
class Finding:
    code: str
    message: str
    artifact: str | None = None

    def as_dict(self) -> dict[str, Any]:
        result: dict[str, Any] = {"code": self.code, "message": self.message}
        if self.artifact is not None:
            result["artifact"] = self.artifact
        return result


@dataclass
class GateResult:
    id: str
    title: str
    kind: str  # "automated" or "manual"
    status: str
    summary: str
    findings: list[Finding] = field(default_factory=list)
    evidence: dict[str, Any] = field(default_factory=dict)

    def fail(self, code: str, message: str, artifact: str | None = None) -> None:
        self.findings.append(Finding(code, message, artifact))

    def as_dict(self) -> dict[str, Any]:
        return {
            "id": self.id,
            "title": self.title,
            "kind": self.kind,
            "status": self.status,
            "passed": self.status == PASS,
            "summary": self.summary,
            "findings": [f.as_dict() for f in self.findings],
            "evidence": self.evidence,
        }


def _is_int(value: Any) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def _sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _sha256_file(path: Path) -> str | None:
    try:
        return _sha256_bytes(path.read_bytes())
    except OSError:
        return None


def _relative_file(root: Path, value: Any) -> Path | None:
    """Resolve a repo-relative path, rejecting absolute paths and escapes."""
    if not isinstance(value, str) or not value:
        return None
    candidate = Path(value)
    if candidate.is_absolute():
        return None
    try:
        resolved = (root / candidate).resolve()
        resolved.relative_to(root.resolve())
    except (OSError, ValueError, RuntimeError):
        return None
    return resolved


def _load_json(path: Path, artifact: str, gate: GateResult) -> Any | None:
    if not path.is_file():
        gate.fail("artifact.missing", f"required artifact is missing: {artifact}", artifact)
        return None
    try:
        doc = json.loads(path.read_text(encoding="utf-8"))
        if doc is None:
            gate.fail("artifact.wrong_type", f"{artifact} cannot be null", artifact)
        return doc
    except (OSError, UnicodeDecodeError, json.JSONDecodeError) as exc:
        gate.fail("artifact.invalid_json", f"{artifact} is not valid JSON: {exc}", artifact)
        return None


def _read_text(root: Path, rel: str, gate: GateResult, *, required: bool = True) -> str | None:
    path = _relative_file(root, rel)
    if path is None or not path.is_file():
        if required:
            gate.fail("artifact.missing", f"required artifact is missing: {rel}", rel)
        return None
    try:
        return path.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError) as exc:
        if required:
            gate.fail("artifact.unreadable", f"cannot read {rel}: {exc}", rel)
        return None


def _controller_inventory_sha256(root: Path) -> str | None:
    """Mirror capability_map.inventory() without importing controller code."""
    controller = root / "controller"
    if not controller.is_dir():
        return None
    skip = {"tests", "__pycache__", "node_modules"}
    files: list[tuple[str, str]] = []
    try:
        for path in sorted(controller.rglob("*.py")):
            rel = path.relative_to(controller)
            if any(part in skip for part in rel.parts):
                continue
            digest = _sha256_file(path)
            if digest is None:
                return None
            files.append((path.relative_to(root).as_posix(), digest))
    except OSError:
        return None
    blob = "".join(f"{name}\t{digest}\n" for name, digest in sorted(files)).encode()
    return _sha256_bytes(blob)


def _json_map(path: Path, artifact: str, gate: GateResult) -> dict[str, Any] | None:
    doc = _load_json(path, artifact, gate)
    if doc is None:
        return None
    if not isinstance(doc, dict):
        gate.fail("artifact.wrong_type", f"{artifact} must be a JSON object", artifact)
        return None
    return doc


# ---------------------------------------------------------------------------
# Provenance


def check_provenance(root: Path) -> GateResult:
    gate = GateResult(
        id="provenance",
        title="M0 fixture provenance and A3 snapshot drift",
        kind="automated",
        status=PASS,
        summary="",
    )
    fixture_dir_rel = "capabilities/media/fixtures"
    fixture_dir = root / fixture_dir_rel
    prov_rel = f"{fixture_dir_rel}/PROVENANCE.json"
    prov = _json_map(root / prov_rel, prov_rel, gate)
    if prov is None:
        gate.status = FAIL
        gate.summary = "provenance manifest missing or unreadable"
        return gate

    if prov.get("schema") != PROVENANCE_SCHEMA:
        gate.fail(
            "provenance.schema",
            f"PROVENANCE schema {prov.get('schema')!r} != {PROVENANCE_SCHEMA!r}",
            prov_rel,
        )

    entries = prov.get("files")
    if not isinstance(entries, list) or not entries:
        gate.fail("provenance.files_missing", "PROVENANCE.files must be a non-empty list", prov_rel)
        entries = []

    recorded_inventory = prov.get("controller_inventory_sha256")
    if not isinstance(recorded_inventory, str) or not re.fullmatch(r"[0-9a-f]{64}", recorded_inventory):
        gate.fail(
            "provenance.inventory_hash_format",
            "PROVENANCE.controller_inventory_sha256 must be a lowercase SHA-256 hex digest",
            prov_rel,
        )
        recorded_inventory = None

    source_dir = "docs/media-migration/m0/fixtures"
    if prov.get("source") != source_dir:
        gate.fail("provenance.source_root", f"expected authoritative source {source_dir}", prov_rel)
    listed_copies: set[str] = set()
    copy_drift: list[str] = []
    source_drift: list[str] = []
    for index, entry in enumerate(entries):
        where = f"{prov_rel}: files[{index}]"
        if not isinstance(entry, dict):
            gate.fail("provenance.entry_type", f"{where} must be an object", prov_rel)
            continue
        copy_rel = entry.get("copy")
        source_rel = entry.get("source")
        expected_sha = entry.get("sha256")
        expected_bytes = entry.get("bytes")
        if not all(isinstance(v, str) and v for v in (copy_rel, source_rel, expected_sha)):
            gate.fail("provenance.entry_fields", f"{where} needs copy, source and sha256 strings", prov_rel)
            continue
        if not _is_int(expected_bytes) or expected_bytes < 0:
            gate.fail("provenance.entry_bytes", f"{where}.bytes must be a non-negative integer", prov_rel)
        if Path(copy_rel).is_absolute() or ".." in Path(copy_rel).parts:
            gate.fail("provenance.copy_path", f"{where}.copy escapes fixtures/: {copy_rel}", prov_rel)
            continue
        if copy_rel in listed_copies:
            gate.fail("provenance.duplicate_copy", f"duplicate fixture: {copy_rel}", prov_rel)
        listed_copies.add(copy_rel)
        copy_path = fixture_dir / copy_rel
        source_path = _relative_file(root, source_rel)
        if (not copy_rel.startswith("m0/") or not copy_rel.endswith(".json")
                or source_rel != f"{source_dir}/{copy_rel[3:]}"
                or source_path != root.absolute() / source_rel
                or _relative_file(root, f"{fixture_dir_rel}/{copy_rel}") != copy_path.absolute()):
            gate.fail("provenance.source_path", f"{where}: invalid M0 source/copy pair: {source_rel}, {copy_rel}", prov_rel)
            continue
        try:
            copy_data = copy_path.read_bytes()
        except OSError:
            gate.fail(
                "provenance.copy_missing",
                f"copied fixture is missing: {fixture_dir_rel}/{copy_rel}",
                f"{fixture_dir_rel}/{copy_rel}",
            )
            continue
        copy_sha = _sha256_bytes(copy_data)
        if copy_sha != expected_sha:
            copy_drift.append(copy_rel)
            gate.fail(
                "provenance.copy_digest_mismatch",
                f"{copy_rel}: copy sha256 {copy_sha} != recorded {expected_sha}",
                f"{fixture_dir_rel}/{copy_rel}",
            )
        if _is_int(expected_bytes) and len(copy_data) != expected_bytes:
            gate.fail(
                "provenance.copy_size_mismatch",
                f"{copy_rel}: copy is {len(copy_data)} bytes, recorded {expected_bytes}",
                f"{fixture_dir_rel}/{copy_rel}",
            )
        try:
            source_data = source_path.read_bytes()
        except OSError:
            gate.fail(
                "provenance.source_missing",
                f"authoritative source fixture is missing: {source_rel}",
                source_rel,
            )
            continue
        source_sha = _sha256_bytes(source_data)
        if source_data != copy_data:
            source_drift.append(copy_rel)
            gate.fail(
                "provenance.source_drift",
                f"{copy_rel}: copy ({copy_sha}) differs from source {source_rel} ({source_sha})",
                f"{fixture_dir_rel}/{copy_rel}",
            )

    # Any capture in fixtures/m0/*.json not listed in provenance is unverified.
    m0_dir = fixture_dir / "m0"
    if m0_dir.is_dir():
        for path in sorted(m0_dir.rglob("*.json")):
            rel = path.relative_to(fixture_dir).as_posix()
            if rel not in listed_copies:
                gate.fail(
                    "provenance.unlisted_fixture",
                    f"fixture copy is not listed in PROVENANCE.json: {rel}",
                    f"{fixture_dir_rel}/{rel}",
                )

    for path in sorted((root / source_dir).rglob("*.json")):
        rel = path.relative_to(root / source_dir).as_posix()
        if f"m0/{rel}" not in listed_copies:
            gate.fail("provenance.unlisted_source", f"M0 source has no recorded copy: {rel}", prov_rel)

    capture = prov.get("capture")
    if not isinstance(capture, dict):
        gate.fail("provenance.capture_missing", "PROVENANCE.capture must be an object", prov_rel)
    else:
        for path_key, hash_key, label in (
            ("path", "sha256", "capture"),
            ("readme", "readme_sha256", "capture README"),
        ):
            rel = capture.get(path_key)
            expected = capture.get(hash_key)
            if not isinstance(rel, str) or not isinstance(expected, str):
                gate.fail(
                    "provenance.capture_fields",
                    f"PROVENANCE.capture.{path_key}/{hash_key} must be strings",
                    prov_rel,
                )
                continue
            filename = "capture.py" if path_key == "path" else "README.md"
            if rel != f"docs/media-migration/m0/{filename}":
                gate.fail("provenance.capture_path", f"unexpected {label} path: {rel}", prov_rel)
                continue
            path = _relative_file(root, rel)
            actual = _sha256_file(path) if path is not None else None
            if actual is None:
                gate.fail("provenance.capture_missing", f"{label} file is missing: {rel}", rel)
            elif actual != expected:
                gate.fail(
                    "provenance.capture_drift",
                    f"{label} {rel} sha256 {actual} != recorded {expected}",
                    rel,
                )

    # Generated inventory hash consistency: PROVENANCE, generated inventory,
    # copied fixture inventory, generated index, and A3 map must agree.
    generated_inventory_rel = "capabilities/media/inventory.json"
    generated_inventory = _json_map(root / generated_inventory_rel, generated_inventory_rel, gate)
    generated_a3 = None
    if isinstance(generated_inventory, dict):
        generated_a3 = generated_inventory.get("a3_controller_inventory_sha256")
        if not isinstance(generated_a3, str):
            generated_a3 = None
        if recorded_inventory and generated_a3 != recorded_inventory:
            gate.fail(
                "provenance.inventory_hash_drift",
                "PROVENANCE controller inventory hash "
                f"{recorded_inventory[:12]} != generated inventory {str(generated_a3)[:12]}",
                generated_inventory_rel,
            )

    copied_fixture_inventory_rel = f"{fixture_dir_rel}/m0/inventory.json"
    if "m0/inventory.json" not in listed_copies:
        gate.fail("provenance.inventory_missing", "M0 inventory must be recorded", prov_rel)
    if (root / copied_fixture_inventory_rel).is_file():
        copied_inventory = _json_map(root / copied_fixture_inventory_rel, copied_fixture_inventory_rel, gate)
        if isinstance(copied_inventory, dict):
            fixture_hash = copied_inventory.get("controller_inventory_sha256")
            if recorded_inventory and fixture_hash != recorded_inventory:
                gate.fail(
                    "provenance.fixture_inventory_hash_drift",
                    "copied M0 inventory hash "
                    f"{str(fixture_hash)[:12]} != PROVENANCE {recorded_inventory[:12]}",
                    copied_fixture_inventory_rel,
                )
            if generated_a3 and fixture_hash != generated_a3:
                gate.fail(
                    "provenance.fixture_inventory_hash_mismatch",
                    "copied M0 inventory hash "
                    f"{str(fixture_hash)[:12]} != generated inventory {generated_a3[:12]}",
                    copied_fixture_inventory_rel,
                )

    source_inventory_rel = "docs/media-migration/m0/fixtures/inventory.json"
    if (root / source_inventory_rel).is_file():
        source_inventory = _json_map(root / source_inventory_rel, source_inventory_rel, gate)
        if isinstance(source_inventory, dict):
            source_hash = source_inventory.get("controller_inventory_sha256")
            if generated_a3 and source_hash != generated_a3:
                gate.fail(
                    "provenance.source_inventory_hash_drift",
                    "source M0 inventory hash "
                    f"{str(source_hash)[:12]} != generated inventory {generated_a3[:12]}",
                    source_inventory_rel,
                )

    index_rel = "capabilities/index.json"
    index_doc = _json_map(root / index_rel, index_rel, gate)
    if index_doc is not None:
        media_entry = (
            index_doc.get("capabilities", {}).get("media")
            if isinstance(index_doc, dict) and isinstance(index_doc.get("capabilities"), dict)
            else None
        )
        if not isinstance(media_entry, dict):
            gate.fail("provenance.index_media_missing", "index lacks media entry", index_rel)
        else:
            index_a3 = media_entry.get("a3_inventory_sha256")
            if generated_a3 and index_a3 != generated_a3:
                gate.fail(
                    "provenance.index_inventory_hash_drift",
                    f"index media a3_inventory_sha256 {str(index_a3)[:12]} != inventory {generated_a3[:12]}",
                    index_rel,
                )
            if recorded_inventory and index_a3 != recorded_inventory:
                gate.fail(
                    "provenance.index_provenance_hash_drift",
                    f"index media a3_inventory_sha256 {str(index_a3)[:12]} != PROVENANCE {recorded_inventory[:12]}",
                    index_rel,
                )
            recorded_fixtures = media_entry.get("fixtures")
            if not isinstance(recorded_fixtures, dict) or set(recorded_fixtures) != listed_copies:
                gate.fail("provenance.index_fixture_set", "index fixture set differs from PROVENANCE", index_rel)
            if isinstance(recorded_fixtures, dict):
                by_copy = {
                    e.get("copy"): e.get("sha256")
                    for e in entries
                    if isinstance(e, dict) and isinstance(e.get("copy"), str)
                }
                for copy_rel, digest in recorded_fixtures.items():
                    expected = by_copy.get(copy_rel)
                    if expected != digest:
                        gate.fail(
                            "provenance.index_fixture_hash_drift",
                            f"index fixture hash for {copy_rel} ({digest}) != PROVENANCE ({expected})",
                            index_rel,
                        )

    capability_map_rel = "docs/controller-migration/capability-map.json"
    cap_map = _json_map(root / capability_map_rel, capability_map_rel, gate)
    if cap_map is not None:
        if not isinstance(cap_map.get("inventory"), dict):
            gate.fail("provenance.a3_inventory_missing", "A3 map lacks inventory", capability_map_rel)
        else:
            map_hash = cap_map["inventory"].get("controller_inventory_sha256")
            if generated_a3 and map_hash != generated_a3:
                gate.fail(
                    "provenance.a3_map_hash_drift",
                    f"A3 capability-map inventory {str(map_hash)[:12]} != media inventory {generated_a3[:12]}",
                    capability_map_rel,
                )

    live_hash = _controller_inventory_sha256(root)
    if live_hash is None:
        gate.fail("provenance.live_controller_missing", "cannot verify controller inventory", "controller/")
    else:
        gate.evidence["live_controller_inventory_sha256"] = live_hash
        if generated_a3 and live_hash != generated_a3:
            gate.fail(
                "provenance.live_controller_drift",
                "current controller/**/*.py inventory "
                f"{live_hash[:12]} != recorded A3 {generated_a3[:12]}",
                "controller/",
            )
        if recorded_inventory and live_hash != recorded_inventory and not generated_a3:
            gate.fail(
                "provenance.live_controller_drift",
                "current controller/**/*.py inventory "
                f"{live_hash[:12]} != PROVENANCE {recorded_inventory[:12]}",
                "controller/",
            )

    gate.evidence.update(
        {
            "files_recorded": len(entries),
            "copy_drift": copy_drift,
            "source_drift": source_drift,
            "recorded_inventory_sha256": recorded_inventory,
            "generated_inventory_sha256": generated_a3,
        }
    )
    if gate.findings:
        gate.status = FAIL
        gate.summary = (
            f"{len(gate.findings)} provenance problem(s): "
            f"{len(source_drift)} source drift, {len(copy_drift)} copy drift"
        )
    else:
        gate.summary = f"{len(entries)} fixture copies match provenance and authoritative sources"
    return gate


# ---------------------------------------------------------------------------
# Generated manifest / ABI 1.6 ordered credentials


def _credential_sources(route: dict[str, Any]) -> list[tuple[str, str]] | None:
    credential = route.get("credential")
    if not isinstance(credential, dict):
        return None
    sources = credential.get("sources")
    if not isinstance(sources, list):
        return None
    result: list[tuple[str, str]] = []
    for entry in sources:
        if not isinstance(entry, dict):
            return None
        where, name = entry.get("in"), entry.get("name")
        if not isinstance(where, str) or not isinstance(name, str):
            return None
        result.append((where, name))
    return result


def _validate_credential_context(
    context: Any,
    artifact: str,
    gate: GateResult,
    *,
    prefix: str,
) -> None:
    if not isinstance(context, dict):
        gate.fail(f"{prefix}.context_missing", "credential_context must be an object", artifact)
        return
    target = context.get("target")
    if not isinstance(target, str) or not re.search(r"ABI\s+1\.6\b", target):
        gate.fail(
            f"{prefix}.target_wrong",
            f"credential_context.target must identify ABI 1.6, got {target!r}",
            artifact,
        )
    expected_order = [(e["in"], e["name"]) for e in ORDERED_STREAM_CREDENTIALS]
    raw_order = context.get("source_order")
    actual_order = None
    if isinstance(raw_order, list):
        try:
            actual_order = [(e["in"], e["name"]) for e in raw_order if isinstance(e, dict)]
        except KeyError:
            actual_order = None
    if actual_order != expected_order:
        gate.fail(
            f"{prefix}.source_order",
            f"credential_context.source_order {actual_order!r} != required {expected_order!r}",
            artifact,
        )
    vectors = context.get("vectors")
    if not isinstance(vectors, list):
        gate.fail(f"{prefix}.vectors_missing", "credential_context.vectors must be a list", artifact)
        return
    ids = [v.get("id") for v in vectors if isinstance(v, dict)]
    missing = [v for v in REQUIRED_CREDENTIAL_VECTOR_IDS if v not in ids]
    if missing:
        gate.fail(
            f"{prefix}.vectors_missing",
            "missing required ABI 1.6 ordered-credential vectors: " + ", ".join(missing),
            artifact,
        )
    duplicates = sorted({v for v in ids if v is not None and ids.count(v) > 1})
    if duplicates:
        gate.fail(
            f"{prefix}.vectors_duplicate",
            "duplicate credential vectors: " + ", ".join(duplicates),
            artifact,
        )
    for vector in vectors:
        if not isinstance(vector, dict):
            gate.fail(f"{prefix}.vector_type", "credential vector must be an object", artifact)
            continue
        vector_id = vector.get("id", "<unknown>")
        entries = vector.get("ordered_context_credentials")
        if not isinstance(entries, list) or not entries:
            gate.fail(
                f"{prefix}.vector_credentials",
                f"{vector_id}: ordered_context_credentials must be a non-empty list",
                artifact,
            )
            continue
        order_positions = []
        for entry in entries:
            if not isinstance(entry, dict):
                order_positions.append(-1)
                continue
            try:
                order_positions.append(expected_order.index((entry.get("in"), entry.get("name"))))
            except ValueError:
                order_positions.append(-1)
        if -1 in order_positions or order_positions != sorted(order_positions):
            gate.fail(
                f"{prefix}.vector_order",
                f"{vector_id}: credential entries are not in required declared order",
                artifact,
            )
        forwarded = vector.get("expected_forwarded_request")
        if isinstance(forwarded, dict):
            headers = {str(k).lower() for k in (forwarded.get("headers") or {})}
            query = {str(k).lower() for k in (forwarded.get("query") or {})}
            leaked = sorted(
                ({"x-emby-token", "authorization"} & headers)
                | ({"api_key"} & query)
            )
            if leaked:
                gate.fail(
                    f"{prefix}.vector_strip",
                    f"{vector_id}: expected forwarded request still contains credential source(s): {leaked}",
                    artifact,
                )
        if vector.get("expected_log_behavior") != "credential-values-omitted":
            gate.fail(
                f"{prefix}.vector_redaction",
                f"{vector_id}: expected_log_behavior is not credential-values-omitted",
                artifact,
            )


def check_manifest_abi(root: Path) -> GateResult:
    gate = GateResult(
        id="manifest_abi",
        title="Generated media manifest vs required ABI 1.6 ordered credentials",
        kind="automated",
        status=PASS,
        summary="",
    )
    manifest_rel = "capabilities/media/manifest.json"
    manifest_doc = _json_map(root / manifest_rel, manifest_rel, gate)
    manifest: dict[str, Any] | None = None
    if isinstance(manifest_doc, dict):
        raw_manifest = manifest_doc.get("manifest")
        if isinstance(raw_manifest, dict):
            manifest = raw_manifest
        else:
            gate.fail("abi.manifest_shape", "manifest.json needs a manifest object", manifest_rel)
    if manifest is None:
        gate.status = FAIL
        gate.summary = "media manifest missing or malformed"
        return gate

    if manifest.get("id") != "media":
        gate.fail("abi.manifest_id", f"manifest id is {manifest.get('id')!r}, expected 'media'", manifest_rel)
    contract = manifest.get("contract")
    abi_minor = None
    if not isinstance(contract, dict) or not _is_int(contract.get("major")) or not _is_int(contract.get("minor")):
        gate.fail("abi.contract_shape", "manifest.contract needs integer major/minor", manifest_rel)
    else:
        abi_major, abi_minor = contract["major"], contract["minor"]
        if abi_major != REQUIRED_ABI_MAJOR or abi_minor < REQUIRED_ABI_MINOR:
            gate.fail(
                "abi.manifest_minor_below_required",
                f"generated manifest declares ABI {abi_major}.{abi_minor}; "
                f"ordered context.credentials requires ABI {REQUIRED_ABI_MAJOR}.{REQUIRED_ABI_MINOR}+",
                manifest_rel,
            )
    gate.evidence["manifest_contract"] = contract if isinstance(contract, dict) else None

    contract_md_rel = "capabilities/media/contract.md"
    contract_md = _read_text(root, contract_md_rel, gate)
    declared_md_minor = None
    if contract_md is not None:
        matches = [int(m) for m in re.findall(r"Contract ABI\s+1\.(\d+)", contract_md)]
        if not matches:
            gate.fail(
                "abi.contract_md_declaration_missing",
                "contract.md does not state a generated Contract ABI 1.x revision",
                contract_md_rel,
            )
        else:
            declared_md_minor = max(matches)
            if declared_md_minor < REQUIRED_ABI_MINOR:
                gate.fail(
                    "abi.contract_md_minor_below_required",
                    f"contract.md declares ABI 1.{declared_md_minor}; required ABI 1.{REQUIRED_ABI_MINOR}",
                    contract_md_rel,
                )
    gate.evidence["contract_md_minor"] = declared_md_minor

    # The core contract descriptor is local evidence of the served ABI.
    core_rel = "capabilities/core/core.json"
    core_doc = _json_map(root / core_rel, core_rel, gate)
    core_minor = None
    if isinstance(core_doc, dict):
        core_contract = core_doc.get("contract")
        if isinstance(core_contract, dict) and _is_int(core_contract.get("minor")):
            core_minor = core_contract["minor"]
            if core_minor < REQUIRED_ABI_MINOR:
                gate.fail(
                    "abi.core_contract_below_required",
                    f"generated core contract serves ABI 1.{core_minor}; ABI 1.{REQUIRED_ABI_MINOR} host interop is required",
                    core_rel,
                )
        else:
            gate.fail("abi.core_contract_shape", "core.json contract.minor must be an integer", core_rel)
    gate.evidence["core_contract_minor"] = core_minor

    # Authoritative M0 requirement vectors (source), then the copied fixture.
    source_vectors_rel = "docs/media-migration/m0/fixtures/rust-wire-parity.json"
    source_doc = _json_map(root / source_vectors_rel, source_vectors_rel, gate)
    source_context = None
    if isinstance(source_doc, dict):
        source_context = source_doc.get("credential_context")
        if source_context is None:
            gate.fail(
                "abi.requirement_vectors_missing",
                "authoritative M0 rust-wire-parity.json has no credential_context ordered-credential vectors",
                source_vectors_rel,
            )
        else:
            _validate_credential_context(
                source_context, source_vectors_rel, gate, prefix="abi.requirement"
            )
    copied_vectors_rel = "capabilities/media/fixtures/m0/rust-wire-parity.json"
    copied_doc = _json_map(root / copied_vectors_rel, copied_vectors_rel, gate)
    if isinstance(copied_doc, dict):
        copied_context = copied_doc.get("credential_context")
        if copied_context is None:
            gate.fail(
                "abi.copied_vectors_missing",
                "copied M0 rust-wire-parity.json has no credential_context ABI 1.6 vectors",
                copied_vectors_rel,
            )
        else:
            _validate_credential_context(
                copied_context, copied_vectors_rel, gate, prefix="abi.copied"
            )
            if source_context is not None and copied_context != source_context:
                gate.fail(
                    "abi.copied_vectors_drift",
                    "copied rust-wire-parity credential_context differs from authoritative M0 source",
                    copied_vectors_rel,
                )

    # The two direct-stream routes must declare all sources in exact order.
    routes = manifest.get("routes")
    if not isinstance(routes, list) or not routes:
        gate.fail("abi.routes_missing", "manifest.routes must be a non-empty list", manifest_rel)
        routes = []
    expected_pairs = [(e["in"], e["name"]) for e in ORDERED_STREAM_CREDENTIALS]
    for path in STREAM_PATHS:
        matching = [
            r for r in routes
            if isinstance(r, dict)
            and r.get("path") == path
            and any(str(m).upper() == "GET" for m in (r.get("methods") or []))
        ]
        if not matching:
            gate.fail(
                "abi.stream_route_missing",
                f"manifest has no GET route for required direct stream path {path}",
                manifest_rel,
            )
            continue
        if len(matching) > 1:
            gate.fail(
                "abi.stream_route_duplicate",
                f"manifest has {len(matching)} GET routes for direct stream path {path}",
                manifest_rel,
            )
        for route in matching:
            credential = route.get("credential")
            if not isinstance(credential, dict) or credential.get("kind") != "jellyfin_stream":
                gate.fail(
                    "abi.stream_credential_kind",
                    f"{path}: credential kind must be jellyfin_stream, got {credential!r}",
                    manifest_rel,
                )
            actual_pairs = _credential_sources(route)
            if actual_pairs != expected_pairs:
                gate.fail(
                    "abi.stream_credential_order",
                    f"{path}: credential sources {actual_pairs!r} != required ordered {expected_pairs!r}",
                    manifest_rel,
                )
            if route.get("auth") != "none":
                gate.fail(
                    "abi.stream_auth",
                    f"{path}: expected auth 'none', got {route.get('auth')!r}",
                    manifest_rel,
                )

    # Generated index must agree with actual generated files and contract minor.
    index_rel = "capabilities/index.json"
    index_doc = _json_map(root / index_rel, index_rel, gate)
    if index_doc is not None:
        media_entry = (
            index_doc.get("capabilities", {}).get("media")
            if isinstance(index_doc, dict) and isinstance(index_doc.get("capabilities"), dict)
            else None
        )
        if not isinstance(media_entry, dict):
            gate.fail("abi.index_entry_missing", "capabilities/index.json has no media entry", index_rel)
        else:
            if abi_minor is not None and media_entry.get("contract_minor") != abi_minor:
                gate.fail(
                    "abi.index_minor_mismatch",
                    f"index media contract_minor {media_entry.get('contract_minor')!r} != manifest {abi_minor}",
                    index_rel,
                )
            actual_overrides_hash = _sha256_file(root / "capabilities/media/overrides.json")
            if media_entry.get("overrides_sha256") != actual_overrides_hash:
                gate.fail(
                    "abi.index_overrides_drift",
                    "index media overrides_sha256 does not match capabilities/media/overrides.json",
                    index_rel,
                )
            outputs = media_entry.get("outputs_sha256")
            required_outputs = {"contract.md", "contract.schema.json", "inventory.json", "manifest.json"}
            if not isinstance(outputs, dict) or not required_outputs.issubset(outputs):
                gate.fail("abi.index_outputs_missing", "index lacks required media output digests", index_rel)
            if isinstance(outputs, dict):
                for name, expected in outputs.items():
                    if Path(name).name != name or "\x00" in name:
                        gate.fail("abi.index_output_path", f"invalid output name: {name!r}", index_rel)
                        continue
                    rel = f"capabilities/media/{name}"
                    actual = _sha256_file(root / rel)
                    if actual is None:
                        gate.fail("abi.generated_artifact_missing", f"generated artifact missing: {rel}", rel)
                    elif actual != expected:
                        gate.fail(
                            "abi.generated_artifact_drift",
                            f"{rel} sha256 {actual} != index recorded {expected}",
                            rel,
                        )

    if gate.findings:
        gate.status = FAIL
        gate.summary = f"{len(gate.findings)} ABI/manifest problem(s)"
    else:
        gate.summary = "manifest declares ABI 1.6 and ordered direct-stream credentials match the M0 vectors"
    return gate


# ---------------------------------------------------------------------------
# Dependency edge: media -> ozma-media-probe <- video-streams


def check_dependency_edge(root: Path) -> GateResult:
    gate = GateResult(
        id="dependency_edge",
        title="Library-only dependency edge (media -> ozma-media-probe <- video-streams)",
        kind="automated",
        status=PASS,
        summary="",
    )
    manifest_rel = "capabilities/media/manifest.json"
    manifest_doc = _json_map(root / manifest_rel, manifest_rel, gate)
    manifest: dict[str, Any] | None = None
    if isinstance(manifest_doc, dict) and isinstance(manifest_doc.get("manifest"), dict):
        manifest = manifest_doc["manifest"]
    if manifest is None:
        gate.fail("dependency.manifest_missing", "cannot read media manifest for dependency check", manifest_rel)
    else:
        requires = manifest.get("requires")
        if not isinstance(requires, list):
            gate.fail("dependency.requires_shape", "manifest.requires must be a list", manifest_rel)
            requires = []
        for req in requires:
            if not isinstance(req, dict):
                continue
            contract = req.get("contract")
            if isinstance(contract, str) and (
                contract == "org.ozma.controller.video-streams"
                or contract.endswith(".video-streams")
                or contract == "video-streams"
            ):
                gate.fail(
                    "dependency.served_video_streams_required",
                    "media manifest still requires the served video-streams contract; "
                    "the cutover edge must be the ozma-media-probe library only",
                    manifest_rel,
                )
        # Any library field on the manifest, if present, must not reference media/encode.
        libraries = manifest.get("libraries")
        if libraries is not None:
            serialized = json.dumps(libraries, sort_keys=True)
            for forbidden in sorted(FORBIDDEN_LIBRARY_DEPENDENCIES):
                if forbidden in serialized:
                    gate.fail(
                        "dependency.forbidden_library_reference",
                        f"manifest.libraries references forbidden dependency {forbidden}",
                        manifest_rel,
                    )

    overrides_rel = "capabilities/media/overrides.json"
    overrides = _json_map(root / overrides_rel, overrides_rel, gate)
    library: dict[str, Any] | None = None
    if isinstance(overrides, dict):
        libraries = overrides.get("libraries")
        if not isinstance(libraries, list):
            gate.fail("dependency.overrides_libraries_missing", "overrides.json has no libraries list", overrides_rel)
        else:
            for entry in libraries:
                if isinstance(entry, dict) and entry.get("name") == "ozma-media-probe":
                    library = entry
                    break
            if library is None:
                gate.fail(
                    "dependency.library_record_missing",
                    "overrides.json libraries lacks ozma-media-probe",
                    overrides_rel,
                )
        if library is not None:
            consumers = library.get("consumers")
            if not isinstance(consumers, list):
                gate.fail("dependency.library_consumers", "ozma-media-probe consumers must be a list", overrides_rel)
            else:
                for consumer in ("media", "video-streams"):
                    if consumer not in consumers:
                        gate.fail(
                            "dependency.library_consumer_missing",
                            f"ozma-media-probe consumers missing {consumer!r}",
                            overrides_rel,
                        )
            replaces = library.get("replaces")
            if not isinstance(replaces, list) or not any(
                isinstance(r, dict)
                and r.get("consumer") == "media"
                and r.get("provider") == "video-streams"
                for r in (replaces or [])
            ):
                gate.fail(
                    "dependency.library_replaces_missing",
                    "ozma-media-probe must record replaces media -> video-streams",
                    overrides_rel,
                )
            must_not = library.get("must_not_depend_on")
            if not isinstance(must_not, list):
                gate.fail("dependency.must_not_depend_on", "must_not_depend_on must be a list", overrides_rel)
            else:
                for forbidden in sorted(FORBIDDEN_LIBRARY_DEPENDENCIES):
                    if forbidden not in must_not:
                        gate.fail(
                            "dependency.must_not_depend_on_missing",
                            f"must_not_depend_on missing {forbidden}",
                            overrides_rel,
                        )
            api = library.get("api")
            if not isinstance(api, dict):
                gate.fail("dependency.library_api_missing", "ozma-media-probe api must be an object", overrides_rel)
            else:
                for module, symbols in REQUIRED_LIBRARY_API.items():
                    declared = api.get(module)
                    if not isinstance(declared, list):
                        gate.fail(
                            "dependency.library_api_module_missing",
                            f"ozma-media-probe api lacks module {module!r}",
                            overrides_rel,
                        )
                        continue
                    for symbol in symbols:
                        if symbol not in declared:
                            gate.fail(
                                "dependency.library_api_symbol_missing",
                                f"ozma-media-probe api {module} lacks symbol {symbol!r}",
                                overrides_rel,
                            )

    index_rel = "capabilities/index.json"
    index_doc = _json_map(root / index_rel, index_rel, gate)
    if index_doc is not None:
        media_entry = (
            index_doc.get("capabilities", {}).get("media")
            if isinstance(index_doc, dict) and isinstance(index_doc.get("capabilities"), dict)
            else None
        )
        if not isinstance(media_entry, dict):
            gate.fail("dependency.index_media_missing", "index.json has no media entry", index_rel)
        else:
            index_libraries = media_entry.get("libraries")
            probe = index_libraries.get("ozma-media-probe") if isinstance(index_libraries, dict) else None
            if not isinstance(probe, dict):
                gate.fail(
                    "dependency.index_library_missing",
                    "index media entry lacks ozma-media-probe library record",
                    index_rel,
                )
            else:
                if probe.get("owner") != "media":
                    gate.fail(
                        "dependency.index_owner",
                        f"index ozma-media-probe owner {probe.get('owner')!r} != 'media'",
                        index_rel,
                    )
                consumers = probe.get("consumers")
                if not isinstance(consumers, list) or not {"media", "video-streams"}.issubset(set(consumers)):
                    gate.fail(
                        "dependency.index_consumers",
                        f"index ozma-media-probe consumers {consumers!r} must include media and video-streams",
                        index_rel,
                    )
            edges = media_entry.get("library_edges")
            dropped = False
            if isinstance(edges, list):
                for edge in edges:
                    if (
                        isinstance(edge, dict)
                        and edge.get("library") == "ozma-media-probe"
                        and edge.get("replaces_requirement") == "video-streams"
                    ):
                        if edge.get("contract_requirement_dropped") is True:
                            dropped = True
                        else:
                            gate.fail(
                                "dependency.library_edge_not_dropped",
                                "index library_edges records contract_requirement_dropped=false for video-streams",
                                index_rel,
                            )
            if not dropped and not any(f.code == "dependency.library_edge_not_dropped" for f in gate.findings):
                gate.fail(
                    "dependency.library_edge_missing",
                    "index media library_edges lacks a dropped media -> video-streams library edge",
                    index_rel,
                )

    # Generated contract should not still carry the transitional requirement/API gap.
    contract_md_rel = "capabilities/media/contract.md"
    contract_md = _read_text(root, contract_md_rel, gate)
    if contract_md is not None:
        if "Still required: `org.ozma.controller.video-streams`" in contract_md:
            gate.fail(
                "dependency.contract_md_transitional_require",
                "generated contract.md still lists a transitional required video-streams dependency",
                contract_md_rel,
            )
        if not re.search(
            r"(?m)^\|\s*`gpu_order`\s*\|\s*`nvenc_child_environment`\s*\|",
            contract_md,
        ):
            gate.fail(
                "dependency.contract_md_gpu_order_missing",
                "generated contract.md library API table lacks gpu_order.nvenc_child_environment",
                contract_md_rel,
            )

    blockers_rel = "capabilities/BLOCKERS.md"
    text = _read_text(root, blockers_rel, gate)
    if text is not None:
        rows = [
            [cell.strip() for cell in line.strip().split("|")[1:-1]]
            for line in text.splitlines()
            if re.match(r"^\|\s*`ozma-media-probe`\s*\|", line)
        ]
        if (len(rows) != 1 or len(rows[0]) != 6 or rows[0][1] != "`media`"
                or rows[0][4] != "`media` -> `video-streams`" or rows[0][5] not in {"yes", "**yes**"}):
            gate.fail(
                "dependency.blockers_library_edge_not_dropped",
                "expected one media-owned ozma-media-probe row confirming the video-streams requirement was dropped",
                blockers_rel,
            )

    # Standalone crate checks: no forbidden dependencies, required symbol exported.
    crate_dir = root / "ozma-media-probe"
    cargo_rel = "ozma-media-probe/Cargo.toml"
    cargo_text = _read_text(root, cargo_rel, gate)
    if cargo_text is not None:
        parsed = None
        if tomllib is not None:
            try:
                parsed = tomllib.loads(cargo_text)
            except (tomllib.TOMLDecodeError, ValueError) as exc:
                gate.fail("dependency.cargo_toml_invalid", f"Cargo.toml is invalid TOML: {exc}", cargo_rel)
        if isinstance(parsed, dict):
            package = parsed.get("package")
            if isinstance(package, dict) and package.get("name") != "ozma-media-probe":
                gate.fail(
                    "dependency.crate_name",
                    f"crate name {package.get('name')!r} != 'ozma-media-probe'",
                    cargo_rel,
                )
            dependency_tables: list[tuple[str, Any]] = []
            for section in ("dependencies", "dev-dependencies", "build-dependencies"):
                dependency_tables.append((section, parsed.get(section)))
            targets = parsed.get("target")
            if isinstance(targets, dict):
                for target_name, target_cfg in targets.items():
                    if isinstance(target_cfg, dict):
                        for section in ("dependencies", "dev-dependencies", "build-dependencies"):
                            dependency_tables.append((f"target.{target_name}.{section}", target_cfg.get(section)))
            for table_name, table in dependency_tables:
                if not isinstance(table, dict):
                    continue
                for dep_name, spec in table.items():
                    forbidden_hit = None
                    if dep_name in FORBIDDEN_LIBRARY_DEPENDENCIES:
                        forbidden_hit = dep_name
                    elif isinstance(spec, dict):
                        package_name = spec.get("package")
                        if package_name in FORBIDDEN_LIBRARY_DEPENDENCIES:
                            forbidden_hit = package_name
                        path_value = spec.get("path")
                        if isinstance(path_value, str):
                            parts = Path(path_value).parts
                            for forbidden in FORBIDDEN_LIBRARY_DEPENDENCIES:
                                if forbidden in parts:
                                    forbidden_hit = forbidden
                    if forbidden_hit:
                        gate.fail(
                            "dependency.forbidden_crate_dependency",
                            f"{table_name} depends on forbidden crate {forbidden_hit!r}",
                            cargo_rel,
                        )
    lib_rel = "ozma-media-probe/src/lib.rs"
    gpu_rel = "ozma-media-probe/src/gpu_order.rs"
    lib_text = _read_text(root, lib_rel, gate)
    gpu_text = _read_text(root, gpu_rel, gate)
    if lib_text is not None and gpu_text is not None:
        if "gpu_order" not in lib_text or "nvenc_child_environment" not in gpu_text:
            gate.fail(
                "dependency.crate_gpu_order_export",
                "ozma-media-probe does not expose gpu_order.nvenc_child_environment",
                lib_rel,
            )

    if gate.findings:
        gate.status = FAIL
        gate.summary = f"{len(gate.findings)} dependency-edge problem(s)"
    else:
        gate.summary = "media uses only the standalone ozma-media-probe library edge"
    return gate


# ---------------------------------------------------------------------------
# Sign-off


def check_signoff(root: Path) -> GateResult:
    gate = GateResult(
        id="signoff",
        title="K-media inventory sign-off",
        kind="manual",
        status=PASS,
        summary="",
    )
    signoff_rel = "capabilities/media/SIGNOFF.md"
    text = _read_text(root, signoff_rel, gate)
    if text is None:
        gate.status = FAIL
        gate.summary = "SIGNOFF.md missing or unreadable"
        return gate

    unchecked = len(re.findall(r"(?m)^\s*-\s*\[\s\]\s+", text))
    checked = len(re.findall(r"(?m)^\s*-\s*\[[xX]\]\s+", text))
    total = unchecked + checked
    if total == 0:
        gate.fail("signoff.no_checklist", "SIGNOFF.md contains no checklist items", signoff_rel)
    elif unchecked:
        gate.fail(
            "signoff.unchecked_items",
            f"SIGNOFF.md has {unchecked} unchecked checklist item(s) of {total}",
            signoff_rel,
        )

    signatures = re.findall(
        r"(?mi)^[ \t]*Sign-off[ \t]*:([^,\n]+),[ \t]*date[ \t]*:([^\n]+)$",
        text,
    )
    signed_name = None
    signed_date = None
    if len(signatures) != 1:
        gate.fail("signoff.signature_missing", "expected exactly one Sign-off/date line", signoff_rel)
    else:
        signed_name, signed_date = (value.strip() for value in signatures[0])
        # Drop a trailing parenthetical instruction before judging the date.
        date_candidate = re.sub(r"\s*\([^)]*\)\s*$", "", signed_date).strip()
        try:
            valid_date = date.fromisoformat(date_candidate).isoformat() == date_candidate
        except ValueError:
            valid_date = False
        if signed_name.casefold() != "media codex" or not valid_date:
            gate.fail(
                "signoff.unsigned",
                f"SIGNOFF.md is unsigned (name={signed_name!r}, date={date_candidate!r})",
                signoff_rel,
            )

    # Only the reviewed generation counts. Targets and historical notes elsewhere
    # in the checklist can mention other ABI and SDK versions.
    revisions = re.findall(r"(?m)^[ \t]*(?:- )?Contract revision:([^\n]*(?:\n[ \t]+[^\n]+)*)", text)
    review = revisions[0] if len(revisions) == 1 else ""
    abi_mentions = re.findall(r"\bABI\s+1\.(\d+)\b", review)
    declared_abi = int(abi_mentions[0]) if len(abi_mentions) == 1 else None
    if declared_abi is None:
        gate.fail("signoff.abi_not_declared", "SIGNOFF.md does not declare an ABI revision", signoff_rel)
    elif declared_abi < REQUIRED_ABI_MINOR:
        gate.fail(
            "signoff.stale_abi",
            f"SIGNOFF.md reviews ABI 1.{declared_abi}; required ABI 1.{REQUIRED_ABI_MINOR}",
            signoff_rel,
        )
    revision_mentions = re.findall(r"\bA4\.(\d+)\b", review)
    declared_revision = int(revision_mentions[0]) if len(revision_mentions) == 1 else None
    if declared_revision is None:
        gate.fail("signoff.revision_not_declared", "expected one reviewed A4 revision", signoff_rel)
    elif declared_revision < REQUIRED_SDK_REVISION:
        gate.fail(
            "signoff.stale_revision",
            f"SIGNOFF.md reviews A4.{declared_revision} / SDK revision < {REQUIRED_SDK_REVISION}",
            signoff_rel,
        )
    if re.search(
        r"still uses singular\s+`?context\.credential|cannot (?:pass|represent) those\s+vectors|remains\s+blocked",
        text,
        re.IGNORECASE,
    ):
        gate.fail(
            "signoff.credential_blocker_still_open",
            "SIGNOFF.md still records the direct-stream singular credential blocker as open",
            signoff_rel,
        )

    # Before referring an otherwise complete checklist for manual review, bind
    # it to the generated inventory; a signature for another snapshot is stale.
    if not gate.findings:
        rel = "capabilities/media/inventory.json"
        inventory = _json_map(root / rel, rel, gate)
        hashes = re.findall(r"A3 controller inventory SHA-256:?\s+`?([a-f0-9]{64})\b", text)
        if not inventory or len(hashes) != 1 or hashes[0] != inventory.get("a3_controller_inventory_sha256"):
            gate.fail("signoff.inventory_mismatch", "review must identify the current A3 inventory", signoff_rel)

    gate.evidence.update(
        {
            "checked_items": checked,
            "unchecked_items": unchecked,
            "declared_abi_minor": declared_abi,
            "declared_a4_revision": declared_revision,
            "signed_name": signed_name,
            "signed_date": signed_date,
            "manual_acceptance_required": True,
        }
    )
    if gate.findings:
        gate.status = FAIL
        gate.summary = f"sign-off incomplete: {len(gate.findings)} finding(s)"
    else:
        # A completed checklist/date is evidence, but a human signature is a
        # manual acceptance gate this local script cannot certify.
        gate.status = MANUAL
        gate.summary = "checklist and signature require manual owner verification"
        gate.fail("manual.signoff_required", gate.summary, signoff_rel)
    return gate


# ---------------------------------------------------------------------------
# Formal/manual gates


def _plan_table_row(text: str | None, label: str) -> str | None:
    if not text:
        return None
    pattern = re.compile(r"(?m)^\|\s*" + re.escape(label) + r"\s*\|.*$")
    matches = pattern.findall(text)
    return matches[-1] if matches else None


def _last_line_containing(text: str | None, needle: str) -> tuple[int, str] | None:
    if not text:
        return None
    found = None
    for number, line in enumerate(text.splitlines(), 1):
        if needle.lower() in line.lower():
            found = (number, line.strip())
    return found


def _manual_gate(
    gate_id: str,
    title: str,
    code: str,
    message: str,
    artifact: str | None = None,
    evidence: dict[str, Any] | None = None,
) -> GateResult:
    gate = GateResult(
        id=gate_id,
        title=title,
        kind="manual",
        status=MANUAL,
        summary=message,
        evidence=evidence or {},
    )
    gate.fail(code, message, artifact)
    return gate


def check_formal_b1(root: Path) -> GateResult:
    plan_rel = "docs/controller-capability-migration-plan.md"
    media_plan_rel = "docs/media-fulfilment-plan.md"
    plan = _read_text(root, plan_rel, GateResult("tmp", "", "manual", MANUAL, ""), required=False)
    media_plan = _read_text(root, media_plan_rel, GateResult("tmp", "", "manual", MANUAL, ""), required=False)
    row = _plan_table_row(plan, "B1 handoff")
    last = _last_line_containing(media_plan, "formal B1")
    core_minor = None
    core_path = root / "capabilities/core/core.json"
    if core_path.is_file():
        try:
            core_doc = json.loads(core_path.read_text(encoding="utf-8"))
            contract = core_doc.get("contract") if isinstance(core_doc, dict) else None
            if isinstance(contract, dict) and _is_int(contract.get("minor")):
                core_minor = contract["minor"]
        except (OSError, UnicodeDecodeError, json.JSONDecodeError):
            pass
    details = []
    if row:
        details.append("the plan B1-handoff row cannot verify owner acceptance")
    if last:
        details.append(f"media-plan formal B1 note (line {last[0]}) is informational only")
    if core_minor is not None and core_minor < REQUIRED_ABI_MINOR:
        details.append(f"current generated core contract is ABI 1.{core_minor} (< 1.{REQUIRED_ABI_MINOR})")
    message = (
        "Formal B1 handoff (Kiro -> media Codex: ozma-capability, K-core, K-video-streams, "
        "K-media with revisions/gaps and ABI 1.6 host/worker interop) is a manual gate with "
        "no owner handoff verified by this checker."
    )
    if details:
        message += " " + "; ".join(details) + "."
    return _manual_gate(
        "formal_b1",
        "Formal B1 handoff",
        "manual.formal_b1_required",
        message,
        plan_rel if row or plan else media_plan_rel,
        {
            "core_abi_minor": core_minor,
            "plan_row_present": row is not None,
            "last_media_plan_line": last[0] if last else None,
        },
    )


def check_g_core(root: Path) -> GateResult:
    plan_rel = "docs/controller-capability-migration-plan.md"
    scratch = GateResult("tmp", "", "manual", MANUAL, "")
    plan = _read_text(root, plan_rel, scratch, required=False)
    row = _plan_table_row(plan, "G-core")
    status = "unverified"
    if row:
        if re.search(r"\bnot passed\b", row, re.IGNORECASE):
            status = "not_passed"
        elif re.search(r"\*\*passed\*\*|\bpassed\b", row, re.IGNORECASE):
            status = "mentioned_passed"
    baseline_path = root / "docs/controller-migration/core-replay/baseline/provenance.json"
    baseline_present = baseline_path.is_file()
    message = (
        "G-core core-state cutover requires the differential synthetic lifecycle replay "
        "(register, heartbeat, focus, token rotation, restart) on Rust core plus legacy, "
        "with remaining C6/contract cutovers complete; this is a manual gate."
    )
    if status == "not_passed":
        message += " docs/controller-capability-migration-plan.md currently records G-core as 'Not passed'."
    elif status == "mentioned_passed":
        message += " A plan mention of 'passed' cannot verify lifecycle acceptance."
    if baseline_present:
        message += " Baseline provenance alone cannot verify Rust lifecycle acceptance."
    return _manual_gate(
        "g_core",
        "G-core core-state cutover",
        "manual.g_core_unverified",
        message,
        plan_rel if row else None,
        {"plan_status": status, "c0_baseline_present": baseline_present},
    )


def check_rust_parity(root: Path) -> GateResult:
    gate = _manual_gate(
        "rust_parity",
        "Rust media implementation parity and shadow reads",
        "manual.rust_parity_required",
        "Rust media worker implementation/parity, shadow reads and Rust native/WASM owner-trace "
        "qualification are manual acceptance gates; this checker cannot verify owner traces.",
        "capabilities/media/fixtures/m0/rust-wire-parity.json",
        {},
    )
    details: list[str] = []
    for label, rel in (
        ("source rust-wire-parity", "docs/media-migration/m0/fixtures/rust-wire-parity.json"),
        ("copied rust-wire-parity", "capabilities/media/fixtures/m0/rust-wire-parity.json"),
        ("I5 readiness vectors", "docs/media-migration/i5-readiness-vectors.json"),
    ):
        path = root / rel
        if not path.is_file():
            details.append(f"{label} missing")
            continue
        try:
            doc = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, UnicodeDecodeError, json.JSONDecodeError):
            details.append(f"{label} unreadable")
            continue
        status = doc.get("status") if isinstance(doc, dict) else None
        if label.startswith("I5"):
            if isinstance(doc, dict) and isinstance(doc.get("rust_acceptance"), list):
                details.append(f"{label} status={status!r} (rust_acceptance checklist only)")
            else:
                details.append(f"{label} lacks rust_acceptance checklist")
        else:
            details.append(f"{label} status={status!r}")
            if label == "copied rust-wire-parity" and not (
                isinstance(doc, dict) and isinstance(doc.get("credential_context"), dict)
            ):
                details.append("copied fixture lacks ABI 1.6 credential_context vectors")
    if details:
        gate.findings[0].message += " " + "; ".join(details) + "."
        gate.summary = gate.findings[0].message
    gate.evidence["details"] = details
    return gate


def check_single_owner_rollback(root: Path) -> GateResult:
    ops_rel = "docs/media-migration-operations.md"
    scratch = GateResult("tmp", "", "manual", MANUAL, "")
    ops = _read_text(root, ops_rel, scratch, required=False)
    detail = ""
    if ops and re.search(r"manual rollback path has not been rehearsed", ops, re.IGNORECASE):
        detail = " The runbook states the manual rollback path has not been rehearsed."
    message = (
        "A rehearsed single-owner media rollback (Python remains selectable; one owner through "
        "rollback under load, including storage fencing/stop-then-start hand-off) is a manual "
        "cutover gate; runbook prose cannot verify rehearsal results."
        + detail
    )
    return _manual_gate(
        "single_owner_rollback",
        "Single-owner media rollback rehearsal",
        "manual.single_owner_rollback_required",
        message,
        ops_rel if ops else None,
        {"runbook_present": ops is not None, "not_rehearsed": bool(detail)},
    )


# ---------------------------------------------------------------------------
# Report / CLI


def check_repo(root: Path) -> dict[str, Any]:
    root = Path(root).resolve()
    gates = [
        check_provenance(root),
        check_manifest_abi(root),
        check_dependency_edge(root),
        check_signoff(root),
        check_formal_b1(root),
        check_g_core(root),
        check_rust_parity(root),
        check_single_owner_rollback(root),
    ]
    blockers: list[dict[str, Any]] = []
    for gate in gates:
        if gate.status == PASS:
            continue
        for finding in gate.findings:
            item = {"gate": gate.id, "status": gate.status, **finding.as_dict()}
            blockers.append(item)
    automated = [g for g in gates if g.kind == "automated"]
    manual = [g for g in gates if g.kind == "manual"]
    automated_ok = all(g.status == PASS for g in automated)
    cutover_ready = all(g.status == PASS for g in gates)
    if cutover_ready:
        overall = "ready"
    elif automated_ok:
        overall = "blocked_manual_gates"
    else:
        overall = "blocked"
    return {
        "schema": REPORT_SCHEMA,
        "repo": str(root),
        "read_only": True,
        "live_calls": False,
        "required_abi": {
            "major": REQUIRED_ABI_MAJOR,
            "minor": REQUIRED_ABI_MINOR,
            "sdk_revision": REQUIRED_SDK_REVISION,
        },
        "status": overall,
        "automated_checks_passed": automated_ok,
        "cutover_ready": cutover_ready,
        "manual_gates_pending": [g.id for g in manual if g.status != PASS],
        "gates": [g.as_dict() for g in gates],
        "blockers": blockers,
        "summary": {
            "gates": len(gates),
            "passed": sum(1 for g in gates if g.status == PASS),
            "failed": sum(1 for g in gates if g.status == FAIL),
            "manual_required": sum(1 for g in gates if g.status == MANUAL),
            "blockers": len(blockers),
        },
    }


def render_text(report: dict[str, Any]) -> str:
    lines = [
        f"Media cutover evidence check ({report['schema']})",
        f"repo: {report['repo']} (read-only; no live calls)",
        f"status: {report['status']} | cutover_ready: {str(report['cutover_ready']).lower()}",
        "",
    ]
    for gate in report["gates"]:
        lines.append(f"[{gate['status'].upper():15}] {gate['id']}: {gate['summary']}")
        for finding in gate["findings"]:
            artifact = f" ({finding['artifact']})" if finding.get("artifact") else ""
            lines.append(f"    - {finding['code']}: {finding['message']}{artifact}")
    lines.append("")
    s = report["summary"]
    lines.append(
        f"Summary: {s['passed']} pass, {s['failed']} fail, "
        f"{s['manual_required']} manual_required; {s['blockers']} blocker(s)"
    )
    if report["manual_gates_pending"]:
        lines.append("Manual gates pending: " + ", ".join(report["manual_gates_pending"]))
    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--repo",
        default=str(Path(__file__).resolve().parents[1]),
        help="checkout root to inspect (default: repository containing this script)",
    )
    parser.add_argument("--json", action="store_true", help="emit the report as JSON")
    args = parser.parse_args(argv)
    try:
        report = check_repo(Path(args.repo))
    except Exception as exc:  # fail closed on unexpected errors
        if args.json:
            print(
                json.dumps(
                    {
                        "schema": REPORT_SCHEMA,
                        "status": "error",
                        "cutover_ready": False,
                        "error": f"{type(exc).__name__}: {exc}",
                    },
                    indent=2,
                    sort_keys=True,
                )
            )
        else:
            print(f"media cutover check error (fail-closed): {type(exc).__name__}: {exc}", file=sys.stderr)
        return 2
    if args.json:
        print(json.dumps(report, indent=2, sort_keys=True))
    else:
        print(render_text(report))
    return 0 if report["cutover_ready"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
