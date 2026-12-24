#!/usr/bin/env python3
"""Validate graph/report.json against read-only hook sources.

Uses only the Python standard library.  Checks the public entries contract,
closure reachability, eligibility exclusions, shared immutable exact regions,
per-file provenance, hashes and checksums.  Never writes to the source tree.
"""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
DEFAULT_REPORT = HERE / "report.json"
SCHEMA = "claude-code-bench.hook-module-graph/1"
FORBIDDEN_KEYS = {
    "canonical",
    "canonical_token",
    "canonical_structural",
    "source_text",
    "snippet",
    "content",
    "text",
}


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    return sha256_bytes(path.read_bytes())


def walk_keys(value: Any, path: str = "root") -> None:
    if isinstance(value, dict):
        for key, item in value.items():
            if key in FORBIDDEN_KEYS:
                raise ValueError(f"report contains disallowed source-like key {path}.{key}")
            walk_keys(item, f"{path}.{key}")
    elif isinstance(value, list):
        for index, item in enumerate(value):
            walk_keys(item, f"{path}[{index}]")


def closure_from_imports(entry: str, files_by_path: dict[str, dict[str, Any]]) -> set[str]:
    seen: set[str] = {entry}
    queue = [entry]
    while queue:
        current = queue.pop()
        file_record = files_by_path.get(current)
        if file_record is None:
            continue
        for edge in file_record.get("imports", []):
            target = edge.get("target")
            if isinstance(target, str) and target not in seen:
                seen.add(target)
                queue.append(target)
    return seen


def validate(report: dict[str, Any], source: Path) -> dict[str, Any]:
    if not isinstance(report, dict):
        raise TypeError("report must be a JSON object")
    if report.get("schema") != SCHEMA:
        raise ValueError(f"unexpected schema {report.get('schema')!r}")
    for key in (
        "scope",
        "summary",
        "entries",
        "shared_regions",
        "shared_files",
        "cycles",
        "files",
        "graph",
        "timing",
        "checksums",
        "extractor",
    ):
        if key not in report:
            raise ValueError(f"missing report key {key}")
    walk_keys(report)

    entries = report["entries"]
    if not isinstance(entries, list) or not entries:
        raise ValueError("entries must be a non-empty array")
    files = report["files"]
    if not isinstance(files, list) or not files:
        raise ValueError("files must be a non-empty array")
    files_by_path = {item["path"]: item for item in files}
    if len(files_by_path) != len(files):
        raise ValueError("duplicate path in top-level files")
    policy_mods = set(report["scope"]["policy_mods"])
    known_mods = set(report["scope"]["known_public_mods"])

    # Read-only source manifest and per-file provenance.
    manifest_material = ""
    actual: dict[str, bytes] = {}
    for path, record in files_by_path.items():
        source_path = (source / path).resolve()
        if not str(source_path).startswith(str(source.resolve()) + "/"):
            raise ValueError(f"file path escapes source root: {path}")
        if not source_path.is_file():
            raise ValueError(f"source file missing for provenance: {path}")
        data = source_path.read_bytes()
        actual[path] = data
        if record["sha256"] != sha256_bytes(data):
            raise ValueError(f"sha256 drift for {path}")
        if record["bytes"] != len(data):
            raise ValueError(f"byte length drift for {path}")
        if record["lines"] != (0 if not data else data.count(b"\n") + (0 if data.endswith(b"\n") else 1)):
            raise ValueError(f"line count drift for {path}")
        if record["mod"] != path.split("/")[1]:
            raise ValueError(f"mod mismatch for {path}")
        provenance = record.get("provenance")
        if not isinstance(provenance, dict):
            raise TypeError(f"missing per-file provenance for {path}")
        if provenance.get("sha256") != record["sha256"]:
            raise ValueError(f"provenance sha mismatch for {path}")
        if provenance.get("parser") != record["parser"]:
            raise ValueError(f"provenance parser mismatch for {path}")
        if provenance.get("entries") != record["entries"]:
            raise ValueError(f"provenance entries mismatch for {path}")
        manifest_material += f"{path}\0{record['sha256']}\n"
    manifest_sha = sha256_bytes(manifest_material.encode("utf-8"))
    if report["checksums"].get("source_file_manifest_sha256") != manifest_sha:
        raise ValueError("source_file_manifest_sha256 mismatch")

    # Entries contract, required fields, closure reachability and eligibility.
    seen_entries: set[tuple[str, str]] = set()
    file_entries: dict[str, set[str]] = {}
    diff_eligible = False
    closure_manifests: dict[str, str] = {}
    for entry in entries:
        if not isinstance(entry, dict):
            raise TypeError("entry must be an object")
        for key in ("mod", "entry", "files", "eligible", "reasons", "eligibility", "provenance"):
            if key not in entry:
                raise ValueError(f"entry missing required field {key}")
        mod = entry["mod"]
        entry_path = entry["entry"]
        if not isinstance(mod, str) or not isinstance(entry_path, str):
            raise TypeError("entry mod/entry must be strings")
        if (mod, entry_path) in seen_entries:
            raise ValueError(f"duplicate entry {mod}:{entry_path}")
        seen_entries.add((mod, entry_path))
        if not entry_path.startswith(f"mods/{mod}/hooks/"):
            raise ValueError(f"entry path outside mod hooks: {entry_path}")
        closure = entry["files"]
        if not isinstance(closure, list) or closure != sorted(set(closure)):
            raise ValueError(f"entry files must be sorted unique array: {entry_path}")
        if any(path not in files_by_path for path in closure):
            raise ValueError(f"entry file missing from provenance: {entry_path}")
        if entry["entry_exists"]:
            if entry_path not in closure:
                raise ValueError(f"entry not in its closure: {entry_path}")
            expected = closure_from_imports(entry_path, files_by_path)
            if expected != set(closure):
                missing = sorted(expected - set(closure))[:5]
                extra = sorted(set(closure) - expected)[:5]
                raise ValueError(f"closure drift for {entry_path}: missing={missing} extra={extra}")
            entry_manifest = "".join(
                f"{path}\0{files_by_path[path]['sha256']}\n" for path in closure
            )
            closure_manifests[f"{mod}:{entry_path}"] = sha256_bytes(entry_manifest.encode())
        else:
            if closure:
                raise ValueError(f"missing entry has non-empty closure: {entry_path}")
        if not isinstance(entry["eligible"], bool):
            raise TypeError(f"eligible must be bool for {entry_path}")
        reasons = entry["reasons"]
        if not isinstance(reasons, list) or len(reasons) != len(set(reasons)):
            raise ValueError(f"reasons must be unique array for {entry_path}")
        if entry["eligible"] != (len(reasons) == 0):
            raise ValueError(f"eligible/reasons mismatch for {entry_path}")
        if entry["eligibility"].get("eligible") != entry["eligible"]:
            raise ValueError(f"eligibility object mismatch for {entry_path}")
        if mod in policy_mods:
            if entry["eligible"] or "policy_mod" not in reasons:
                raise ValueError(f"policy mod not excluded: {mod}")
        elif mod not in known_mods and (entry["eligible"] or "unknown_mod" not in reasons):
            raise ValueError(f"unknown mod not excluded: {mod}")
        if mod == "diff" and entry["entry_exists"] and entry["eligible"]:
            diff_eligible = True
        closure_effects: set[str] = set()
        for path in closure:
            record = files_by_path[path]
            file_entries.setdefault(path, set()).add(f"{mod}:{entry_path}")
            closure_effects.update(record.get("effects", []))
            for ext in record.get("external_imports", []):
                if not ext.get("allowed_host") and entry["eligible"]:
                    raise ValueError(f"unknown external dependency accepted: {path}:{ext['specifier']}")
            if record.get("unresolved_imports") and entry["eligible"]:
                raise ValueError(f"unresolved import accepted: {path}")
        for effect in closure_effects:
            if entry["eligible"] or f"effect_unsafe:{effect}" not in reasons:
                raise ValueError(f"effect-unsafe file accepted in {entry_path}: {effect}")
        if len(entry["provenance"]) != len(closure):
            raise ValueError(f"per-entry provenance length mismatch for {entry_path}")
        prov_by_path = {item["path"]: item for item in entry["provenance"]}
        if sorted(prov_by_path) != sorted(closure):
            raise ValueError(f"per-entry provenance path mismatch for {entry_path}")
        for path in closure:
            prov = prov_by_path[path]
            if prov["sha256"] != files_by_path[path]["sha256"]:
                raise ValueError(f"entry provenance sha mismatch for {path}")
            if prov.get("role") != ("entry" if path == entry_path else "dependency"):
                raise ValueError(f"entry provenance role mismatch for {path}")
    if not diff_eligible:
        raise ValueError("contract requires an eligible diff entry")
    reported_closure_manifests = report["checksums"].get("closure_manifests_sha256", {})
    if reported_closure_manifests != closure_manifests:
        raise ValueError("closure_manifests_sha256 mismatch")
    for path, record in files_by_path.items():
        expected_entries = sorted(file_entries.get(path, set()))
        if record["entries"] != expected_entries:
            raise ValueError(f"file entry membership mismatch for {path}")
        if record["closure"] != bool(expected_entries):
            raise ValueError(f"file closure flag mismatch for {path}")

    # Shared immutable exact regions.
    shared_ids: set[str] = set()
    occurrence_ids: dict[str, set[str]] = {}
    region_manifest_material = ""
    for group in report["shared_regions"]:
        group_id = group.get("id")
        if not isinstance(group_id, str) or group_id in shared_ids:
            raise ValueError("bad or duplicate shared region id")
        shared_ids.add(group_id)
        if group.get("immutable") is not True or group.get("exact") is not True:
            raise ValueError(f"shared region not immutable exact: {group_id}")
        digest = group.get("sha256")
        if not isinstance(digest, str) or len(digest) != 64:
            raise ValueError(f"bad shared region digest: {group_id}")
        occurrences = group.get("occurrences", [])
        paths = {occ["path"] for occ in occurrences}
        if len(paths) < 2:
            raise ValueError(f"shared region has fewer than two distinct files: {group_id}")
        if group.get("occurrence_count") != len(occurrences):
            raise ValueError(f"shared region occurrence_count mismatch: {group_id}")
        if group.get("distinct_files") != len(paths):
            raise ValueError(f"shared region distinct_files mismatch: {group_id}")
        for occ in occurrences:
            path = occ["path"]
            if path not in files_by_path or path not in actual:
                raise ValueError(f"shared region path missing: {path}")
            data = actual[path]
            start = occ["start_byte"]
            end = occ["end_byte"]
            if not (0 <= start < end <= len(data)):
                raise ValueError(f"shared region byte span invalid: {path}")
            chunk = data[start:end]
            if sha256_bytes(chunk) != digest:
                raise ValueError(f"shared region bytes do not match digest: {path}")
            if len(chunk) != group.get("bytes"):
                raise ValueError(f"shared region byte length mismatch: {path}")
            if occ.get("file_sha256") != files_by_path[path]["sha256"]:
                raise ValueError(f"shared region file provenance mismatch: {path}")
            if occ.get("parser") != files_by_path[path]["parser"]:
                raise ValueError(f"shared region parser mismatch: {path}")
            occurrence_ids.setdefault(path, set()).add(group_id)
        region_manifest_material += (
            f"{group_id}\0{digest}\0{group.get('occurrence_count')}\n"
        )
    if report["checksums"].get("shared_region_manifest_sha256") != sha256_bytes(
        region_manifest_material.encode("utf-8")
    ):
        raise ValueError("shared_region_manifest_sha256 mismatch")
    for path, record in files_by_path.items():
        expected = sorted(occurrence_ids.get(path, set()))
        if record.get("shared_region_ids") != expected:
            raise ValueError(f"file shared_region_ids mismatch for {path}")
    for entry in entries:
        closure_set = set(entry["files"])
        expected_ids = sorted(
            group["id"]
            for group in report["shared_regions"]
            if any(occ["path"] in closure_set for occ in group["occurrences"])
        )
        if entry.get("shared_region_ids") != expected_ids:
            raise ValueError(f"entry shared_region_ids mismatch for {entry['entry']}")

    # Shared exact whole files.
    shared_file_ids: set[str] = set()
    file_shared_occurrences: dict[str, set[str]] = {}
    for group in report["shared_files"]:
        group_id = group.get("id")
        if not isinstance(group_id, str) or group_id in shared_file_ids:
            raise ValueError("bad or duplicate shared file id")
        shared_file_ids.add(group_id)
        if group.get("immutable") is not True or group.get("exact") is not True:
            raise ValueError(f"shared file not immutable exact: {group_id}")
        occurrences = group.get("occurrences", [])
        paths = {occ["path"] for occ in occurrences}
        if len(paths) < 2:
            raise ValueError(f"shared file has fewer than two distinct paths: {group_id}")
        if group.get("occurrence_count") != len(occurrences):
            raise ValueError(f"shared file occurrence_count mismatch: {group_id}")
        for occ in occurrences:
            path = occ["path"]
            if path not in actual:
                raise ValueError(f"shared file path missing: {path}")
            if sha256_bytes(actual[path]) != group.get("sha256"):
                raise ValueError(f"shared file bytes do not match digest: {path}")
            if len(actual[path]) != group.get("bytes"):
                raise ValueError(f"shared file byte length mismatch: {path}")
            file_shared_occurrences.setdefault(path, set()).add(group_id)
    for path, record in files_by_path.items():
        expected = sorted(file_shared_occurrences.get(path, set()))
        if record.get("shared_file_ids") != expected:
            raise ValueError(f"file shared_file_ids mismatch for {path}")

    # Cycles refer to closure files and have consistent shape.
    closure_paths = set()
    for entry in entries:
        closure_paths.update(entry["files"])
    for cycle in report["cycles"]:
        files_in_cycle = cycle.get("files", [])
        if not files_in_cycle or any(path not in files_by_path for path in files_in_cycle):
            raise ValueError("cycle references missing file")
        if cycle.get("kind") == "self_cycle":
            if len(files_in_cycle) != 1:
                raise ValueError("self_cycle must contain one file")
            path = files_in_cycle[0]
            if not any(edge["target"] == path for edge in files_by_path[path]["imports"]):
                raise ValueError(f"self_cycle has no self edge: {path}")
        elif cycle.get("kind") == "mutual_cycle":
            if len(files_in_cycle) < 2:
                raise ValueError("mutual_cycle must contain at least two files")
            for path in files_in_cycle:
                if path not in closure_paths:
                    raise ValueError(f"cycle file not in any closure: {path}")
        else:
            raise ValueError(f"unknown cycle kind: {cycle.get('kind')}")

    # Summaries and checksums.
    summary = report["summary"]
    if summary["entries_total"] != len(entries):
        raise ValueError("entries_total mismatch")
    if summary["eligible_entries"] != sum(1 for e in entries if e["eligible"]):
        raise ValueError("eligible_entries mismatch")
    if summary["files_discovered"] != len(files):
        raise ValueError("files_discovered mismatch")
    if summary["shared_region_groups"] != len(report["shared_regions"]):
        raise ValueError("shared_region_groups mismatch")
    if summary["shared_file_groups"] != len(report["shared_files"]):
        raise ValueError("shared_file_groups mismatch")
    if summary["cycle_groups"] != len(report["cycles"]):
        raise ValueError("cycle_groups mismatch")
    if summary["closure_files_unique"] != len(closure_paths):
        raise ValueError("closure_files_unique mismatch")
    checksums = report["checksums"]
    extractor = report["extractor"]
    if checksums.get("extractor_sha256") != sha256_file(HERE / "extract.py"):
        raise ValueError("extractor_sha256 mismatch")
    if checksums.get("extractor_sha256") != extractor.get("extractor_sha256"):
        raise ValueError("extractor metadata hash mismatch")
    binary = HERE / "target" / "release" / "claude_bench_acquire_graph"
    if binary.is_file() and checksums.get("rust_binary_sha256") != sha256_file(binary):
        raise ValueError("rust_binary_sha256 mismatch")
    tool_material = ""
    for relative in ("Cargo.toml", "Cargo.lock", "src/lib.rs", "src/main.rs", "extract.py"):
        path = HERE / relative
        if path.is_file():
            tool_material += f"{relative}\0{sha256_file(path)}\n"
    if checksums.get("tool_sources_manifest_sha256") != sha256_bytes(
        tool_material.encode("utf-8")
    ):
        raise ValueError("tool_sources_manifest_sha256 mismatch")
    timing = report["timing"]
    for key in ("extract_seconds", "rust_compute_seconds", "rust_wall_seconds", "total_before_write_seconds"):
        value = timing.get(key)
        if not isinstance(value, (int, float)) or value < 0:
            raise ValueError(f"invalid timing field {key}")
    if report.get("hooks_json_errors"):
        raise ValueError("hooks.json errors recorded")

    return {
        "ok": True,
        "schema": SCHEMA,
        "entries": len(entries),
        "eligible_entries": summary["eligible_entries"],
        "files": len(files),
        "shared_regions": len(report["shared_regions"]),
        "shared_files": len(report["shared_files"]),
        "cycles": len(report["cycles"]),
        "bytes": sum(record["bytes"] for record in files),
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=Path, default=DEFAULT_REPORT)
    parser.add_argument("--source", type=Path)
    args = parser.parse_args()
    report = json.loads(args.report.read_text(encoding="utf-8"))
    source = args.source or Path(report["scope"]["source_root"])
    if not source.is_dir():
        raise SystemExit(f"source root not found: {source}")
    result = validate(report, source)
    print(json.dumps(result, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
