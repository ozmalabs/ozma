#!/usr/bin/env python3
"""Validate graph/report.json against the read-only mod source inventory.

Uses only the Python standard library so it can be run with either system
python3 or ozagia/.venv/bin/python.  It never writes to the mod source tree.
"""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path

HERE = Path(__file__).resolve().parent
DEFAULT_REPORT = HERE / "report.json"
DEFAULT_SOURCE = Path("/tmp/opencode/claude-code-bench/mods")
POLICY_MODS = {"hipaa-default", "privacy", "sec-default"}
FORBIDDEN_KEYS = {
    "canonical",
    "canonical_token",
    "canonical_structural",
    "source",
    "source_text",
    "snippet",
    "content",
}


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    return sha256_bytes(path.read_bytes())


def discover(source_root: Path) -> list[str]:
    files: set[Path] = set()
    for mod_dir in source_root.iterdir():
        if not mod_dir.is_dir():
            continue
        hooks = mod_dir / "hooks"
        if not hooks.is_dir():
            continue
        for pattern in ("**/*.ts", "**/*.tsx"):
            for path in hooks.glob(pattern):
                if path.is_file():
                    files.add(path)
    return sorted(p.relative_to(source_root).as_posix() for p in files)


def walk_keys(value, path="root"):
    if isinstance(value, dict):
        for key, item in value.items():
            if key in FORBIDDEN_KEYS:
                raise ValueError(f"report contains disallowed source-like key {path}.{key}")
            walk_keys(item, f"{path}.{key}")
    elif isinstance(value, list):
        for index, item in enumerate(value):
            walk_keys(item, f"{path}[{index}]")


def check_manifest(report: dict, source: Path) -> dict:
    files = report["files"]
    by_path = {entry["path"]: entry for entry in files}
    if len(by_path) != len(files):
        raise ValueError("duplicate path in report files")
    expected_paths = discover(source)
    if sorted(by_path) != expected_paths:
        missing = set(expected_paths) - set(by_path)
        extra = set(by_path) - set(expected_paths)
        raise ValueError(f"file coverage drift: missing={sorted(missing)[:5]} extra={sorted(extra)[:5]}")
    material = ""
    per_mod_material: dict[str, list[str]] = {}
    for relative in expected_paths:
        data = (source / relative).read_bytes()
        digest = sha256_bytes(data)
        entry = by_path[relative]
        if entry["sha256"] != digest:
            raise ValueError(f"sha256 drift for {relative}")
        if entry["bytes"] != len(data):
            raise ValueError(f"byte size drift for {relative}")
        if entry.get("mod") != relative.split("/", 1)[0]:
            raise ValueError(f"mod mismatch for {relative}")
        if entry.get("policy_mod") != (entry["mod"] in POLICY_MODS):
            raise ValueError(f"policy_mod flag mismatch for {relative}")
        material += f"{relative}\0{digest}\n"
        per_mod_material.setdefault(entry["mod"], []).append(f"{relative}\0{digest}\n")
    checksums = report["checksums"]
    expected_manifest = sha256_bytes(material.encode("utf-8"))
    if checksums.get("source_file_manifest_sha256") != expected_manifest:
        raise ValueError("source_file_manifest_sha256 mismatch")
    reported_per_mod = checksums.get("source_files_per_mod_manifest_sha256", {})
    if sorted(reported_per_mod) != sorted(per_mod_material):
        raise ValueError("per-mod manifest key drift")
    for mod, parts in per_mod_material.items():
        expected = sha256_bytes("".join(parts).encode("utf-8"))
        if reported_per_mod[mod] != expected:
            raise ValueError(f"per-mod manifest mismatch for {mod}")
    for key in (
        "extractor_sha256",
        "fallback_extractor_sha256",
        "rust_binary_sha256",
        "tool_sources_manifest_sha256",
    ):
        value = checksums.get(key)
        if not isinstance(value, str) or len(value) != 64:
            raise ValueError(f"invalid checksum field {key}")
    if checksums["extractor_sha256"] != sha256_file(HERE / "census.py"):
        raise ValueError("extractor_sha256 does not match census.py")
    if checksums["fallback_extractor_sha256"] != sha256_file(HERE / "ts_fallback.js"):
        raise ValueError("fallback_extractor_sha256 does not match ts_fallback.js")
    tool_material = ""
    for relative in (
        "Cargo.toml",
        "Cargo.lock",
        "src/lib.rs",
        "src/main.rs",
        "ts_fallback.js",
    ):
        path = HERE / relative
        if path.is_file():
            tool_material += f"{relative}\0{sha256_file(path)}\n"
    expected_tool = sha256_bytes(tool_material.encode("utf-8"))
    if checksums["tool_sources_manifest_sha256"] != expected_tool:
        raise ValueError("tool_sources_manifest_sha256 drift")
    binary = HERE / "target" / "release" / "claude_bench_graph"
    if binary.is_file() and checksums["rust_binary_sha256"] != sha256_file(binary):
        raise ValueError("rust_binary_sha256 does not match release binary")
    return {"files_checked": len(expected_paths), "bytes_checked": sum(len((source / p).read_bytes()) for p in expected_paths)}


def validate(report: dict, source: Path) -> dict:
    if report.get("schema") != "claude-code-bench.graph-census/1":
        raise ValueError("unexpected schema")
    for key in (
        "coverage",
        "skipped",
        "parse_failures",
        "repeated_regions",
        "opportunities",
        "policy_inventory",
        "timing",
        "checksums",
        "files",
    ):
        if key not in report:
            raise ValueError(f"missing report key {key}")
    walk_keys(report)

    coverage = report["coverage"]
    files = report["files"]
    if coverage["discovered_files"] != len(files):
        raise ValueError("discovered_files does not match files length")
    if coverage["attempted_files"] != coverage["parsed_files"] + coverage["parse_failed_files"]:
        raise ValueError("attempted_files invariant failed")
    if coverage["discovered_files"] != (
        coverage["parsed_files"] + coverage["parse_failed_files"] + coverage["skipped_files"]
    ):
        raise ValueError("discovered_files invariant failed")
    if coverage["functions"] != sum(entry["function_count"] for entry in files):
        raise ValueError("function count does not match file entries")
    by_status = {"parsed": [], "parse_failed": [], "skipped": []}
    parsed_by_parser: dict[str, int] = {}
    file_parser: dict[str, str | None] = {}
    for entry in files:
        if entry["status"] not in by_status:
            raise ValueError(f"bad file status {entry['status']}")
        by_status[entry["status"]].append(entry["path"])
        parser = entry.get("parser")
        if entry["status"] == "parsed":
            if parser not in {"tree-sitter", "typescript-compiler-fallback"}:
                raise ValueError(f"bad parser provenance {parser!r} for {entry['path']}")
            parsed_by_parser[parser] = parsed_by_parser.get(parser, 0) + 1
        elif parser is not None:
            raise ValueError(f"non-parsed file has parser provenance for {entry['path']}")
        file_parser[entry["path"]] = parser
    if coverage.get("parsed_by_parser") != parsed_by_parser:
        raise ValueError("parsed_by_parser count mismatch")
    if coverage["parse_failed_files"] != len(by_status["parse_failed"]):
        raise ValueError("parse_failed_files count mismatch")
    if coverage["skipped_files"] != len(by_status["skipped"]):
        raise ValueError("skipped_files count mismatch")
    if sorted(item["path"] for item in report["parse_failures"]) != sorted(by_status["parse_failed"]):
        raise ValueError("parse_failures list mismatch")
    if sorted(item["path"] for item in report["skipped"]) != sorted(by_status["skipped"]):
        raise ValueError("skipped list mismatch")
    for item in report["parse_failures"]:
        if item.get("fallback_attempted") is not True:
            raise ValueError(f"parse failure missing fallback attempt evidence for {item['path']}")
        if not isinstance(item.get("fallback_reason"), str):
            raise TypeError(f"parse failure missing fallback reason for {item['path']}")
        if not isinstance(item.get("fallback_error_count"), int):
            raise TypeError(f"parse failure missing fallback error count for {item['path']}")
        if not isinstance(item.get("fallback_error_lines"), list):
            raise TypeError(f"parse failure missing fallback error lines for {item['path']}")
        if not isinstance(item.get("fallback_error_codes"), list):
            raise TypeError(f"parse failure missing fallback error codes for {item['path']}")
    extractor = report.get("extractor")
    if not isinstance(extractor, dict):
        raise TypeError("missing extractor metadata")
    if extractor.get("fallback_script_sha256") != report["checksums"].get("fallback_extractor_sha256"):
        raise ValueError("extractor fallback script hash mismatch")
    if not isinstance(extractor.get("fallback_typescript_version"), str):
        raise TypeError("missing fallback TypeScript compiler version")

    per_mod = coverage["by_mod"]
    mods_in_files = sorted({entry["mod"] for entry in files})
    if sorted(per_mod) != mods_in_files:
        raise ValueError("by_mod keys mismatch")
    for mod, row in per_mod.items():
        mod_files = [entry for entry in files if entry["mod"] == mod]
        if row["files_discovered"] != len(mod_files):
            raise ValueError(f"by_mod discovered mismatch for {mod}")
        if row["functions"] != sum(entry["function_count"] for entry in mod_files):
            raise ValueError(f"by_mod functions mismatch for {mod}")
        if row["policy_read_only"] != (mod in POLICY_MODS) or row["inventory_only"] != (mod in POLICY_MODS):
            raise ValueError(f"policy flags mismatch for {mod}")

    matching = report["repeated_regions"]["matching"]
    if matching["functions_total"] != coverage["functions"]:
        raise ValueError("matching functions_total mismatch")
    representative = report["repeated_regions"]["representative"]
    if matching["repeated_structural_groups"] > 0 and not representative:
        raise ValueError("no representative repeated regions recorded")
    if len(representative) > report["repeated_regions"]["representation_limit"]:
        raise ValueError("representative cap exceeded")
    group_ids = set()
    for group in representative:
        if len(group["structural_sha256"]) != 64:
            raise ValueError("bad group structural hash")
        if group["occurrence_count"] != len(group["occurrences"]) + group["occurrences_omitted"]:
            raise ValueError("group occurrence count mismatch")
        if group["policy_touched"] != bool(set(group["mods"]) & POLICY_MODS):
            raise ValueError("group policy_touched mismatch")
        if group["id"] in group_ids:
            raise ValueError("duplicate group id")
        group_ids.add(group["id"])
        for occ in group["occurrences"]:
            if occ["path"] not in {entry["path"] for entry in files}:
                raise ValueError("occurrence path not in manifest")
            if occ["start_line"] < 1 or occ["end_line"] < occ["start_line"]:
                raise ValueError("invalid occurrence line span")
            if occ.get("parser") != file_parser.get(occ["path"]):
                raise ValueError("occurrence parser provenance mismatch")
            if occ.get("parser") not in {"tree-sitter", "typescript-compiler-fallback"}:
                raise ValueError("invalid occurrence parser provenance")

    opportunities = report["opportunities"]
    if opportunities["total"] != len(opportunities["items"]):
        raise ValueError("opportunity total mismatch")
    thresholds = opportunities["thresholds"]
    for opportunity in opportunities["items"]:
        if opportunity["applied"] is not False or opportunity["review_required"] is not True:
            raise ValueError("opportunity must be review-only and unapplied")
        if opportunity["basis"]["exact_token_match"] is not True:
            raise ValueError("opportunity must require exact token match")
        if opportunity["basis"]["token_count"] < thresholds["min_tokens"]:
            raise ValueError("opportunity below token threshold")
        if opportunity["occurrence_count"] < thresholds["min_distinct_files"]:
            raise ValueError("opportunity below file threshold")
        occ_paths = {occ["path"] for occ in opportunity["occurrences"]}
        if len(occ_paths) < thresholds["min_distinct_files"]:
            raise ValueError("opportunity distinct file threshold failed")
        occ_mods = {occ["mod"] for occ in opportunity["occurrences"]}
        if occ_mods & POLICY_MODS:
            raise ValueError("opportunity touches policy mod")
        for occ in opportunity["occurrences"]:
            if occ["path"] not in file_parser:
                raise ValueError("opportunity occurrence path not in manifest")
            if occ.get("parser") != file_parser.get(occ["path"]):
                raise ValueError("opportunity occurrence parser provenance mismatch")
            if occ["token_sha256"] != opportunity["basis"]["token_sha256"]:
                raise ValueError("opportunity occurrence token mismatch")
            if occ["structural_sha256"] != opportunity["basis"]["structural_sha256"]:
                raise ValueError("opportunity occurrence structural mismatch")
        if opportunity["group_id"] not in group_ids and not any(
            item.get("group_id") == opportunity["group_id"]
            for item in report["policy_inventory"]["representative_groups"]
        ) and not opportunity["group_id"].startswith("rg-"):
            raise ValueError("bad opportunity group id")
    for item in report["policy_inventory"]["suppressed_opportunity_groups"]:
        if not set(item["mods"]) & POLICY_MODS:
            raise ValueError("suppressed group does not touch policy mod")
    if report["policy_inventory"]["policy_mods"] != sorted(POLICY_MODS):
        raise ValueError("policy mods list mismatch")

    timing = report["timing"]
    for key in (
        "parse_extract_seconds",
        "rust_compute_seconds",
        "rust_invocation_wall_seconds",
        "total_before_write_seconds",
    ):
        value = timing.get(key)
        if not isinstance(value, (int, float)) or value < 0:
            raise ValueError(f"invalid timing field {key}")
    if timing["total_before_write_seconds"] + 1e-6 < timing["parse_extract_seconds"]:
        raise ValueError("total timing less than extraction timing")

    manifest_info = check_manifest(report, source)
    return {
        "ok": True,
        "schema": report["schema"],
        "files": coverage["discovered_files"],
        "parsed": coverage["parsed_files"],
        "parse_failures": coverage["parse_failed_files"],
        "skipped": coverage["skipped_files"],
        "functions": coverage["functions"],
        "repeated_structural_groups": matching["repeated_structural_groups"],
        "representative_groups": len(representative),
        "opportunities": opportunities["total"],
        **manifest_info,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=Path, default=DEFAULT_REPORT)
    parser.add_argument("--source", type=Path)
    args = parser.parse_args()
    report = json.loads(args.report.read_text(encoding="utf-8"))
    source = args.source or Path(report["scope"]["root"])
    if not source.is_dir():
        raise SystemExit(f"source root not found: {source}")
    result = validate(report, source)
    print(json.dumps(result, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
