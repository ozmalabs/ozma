#!/usr/bin/env python3
"""Validate graph/report.json against the read-only pinned JS package.

Uses only the Python standard library.  Verifies exact JS file hashes, sizes,
line counts, parse metadata, manifest checksums, import resolution/graph edges,
closures, boundary/API aggregates and conservative placement eligibility.
Never writes to the source package.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
from collections import Counter
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
DEFAULT_REPORT = HERE / "report.json"
DEFAULT_SOURCE = Path("/tmp/opencode/ozma-js-feasibility/node_modules/@github/copilot")
SCHEMA = "ozma-js-runner.graph/1"
POLICY = "conservative-placement/1"
JS_SUFFIXES = (".js", ".mjs", ".cjs")
FORBIDDEN_KEYS = {
    "canonical",
    "canonical_token",
    "canonical_structural",
    "source_text",
    "snippets",
    "snippet",
    "content",
    "text",
    "raw_source",
    "source_code",
}
REASON_CODES = {
    "parse_errors",
    "parse_exception",
    "invalid_utf8",
    "parse_error",
    "empty_file",
    "unresolved_import",
    "external_dependency",
    "dynamic_import",
    "dynamic_require",
    "require_shim",
    "create_require",
    "node_api_dependency",
    "worker_boundary",
    "addon_boundary",
    "wasm_boundary",
    "eval_call",
    "function_constructor",
    "process_loading",
    "network_api",
    "missing_entry",
}
NODE_GLOBALS = {
    "process",
    "Buffer",
    "require",
    "__dirname",
    "__filename",
    "setImmediate",
}
EDGE_KINDS = {
    "import",
    "export",
    "require",
    "require_nonliteral",
    "require_shim",
    "require_shim_nonliteral",
    "dynamic_import",
    "dynamic_import_nonliteral",
}
RESOLUTION_KINDS = {
    "node_builtin",
    "relative_js",
    "bare_resolved_js",
    "addon_boundary",
    "wasm_boundary",
    "relative_unresolved",
    "external_unresolved",
    "nonliteral",
}


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    return sha256_bytes(path.read_bytes())


def line_count(data: bytes) -> int:
    return 0 if not data else data.count(b"\n") + (0 if data.endswith(b"\n") else 1)


def walk_keys(value: Any, path: str = "root") -> None:
    if isinstance(value, dict):
        for key, item in value.items():
            if key in FORBIDDEN_KEYS:
                raise ValueError(
                    f"report contains disallowed source-like key {path}.{key}"
                )
            walk_keys(item, f"{path}.{key}")
    elif isinstance(value, list):
        for index, item in enumerate(value):
            walk_keys(item, f"{path}[{index}]")
    elif isinstance(value, str):
        if "\n" in value or "\r" in value or "\t" in value:
            raise ValueError(f"report string contains raw whitespace at {path}")
        if len(value) > 512:
            raise ValueError(f"report string exceeds bound at {path}")


def discover_js(root: Path) -> dict[str, Path]:
    return {
        path.relative_to(root).as_posix(): path
        for path in sorted(root.rglob("*"))
        if path.is_file() and path.suffix.lower() in JS_SUFFIXES
    }


def discover_assets(root: Path) -> dict[str, tuple[str, int]]:
    found: dict[str, tuple[str, int]] = {}
    for path in root.rglob("*"):
        if not path.is_file():
            continue
        suffix = path.suffix.lower()
        name = path.name
        if suffix == ".node":
            kind = "native_addon"
        elif suffix == ".wasm":
            kind = "wasm"
        elif suffix == ".dll":
            kind = "native_library"
        elif suffix == ".exe":
            kind = "native_executable"
        elif name in {"rg", "spawn-helper"}:
            kind = "external_binary"
        else:
            continue
        found[path.relative_to(root).as_posix()] = (kind, path.stat().st_size)
    return found


def normalize_builtin(specifier: str) -> str | None:
    if specifier.startswith("node:"):
        return specifier[len("node:") :]
    builtins = {
        "assert",
        "assert/strict",
        "async_hooks",
        "buffer",
        "child_process",
        "cluster",
        "console",
        "constants",
        "crypto",
        "dgram",
        "diagnostics_channel",
        "dns",
        "dns/promises",
        "domain",
        "events",
        "fs",
        "fs/promises",
        "http",
        "http2",
        "https",
        "inspector",
        "inspector/promises",
        "module",
        "net",
        "os",
        "path",
        "path/posix",
        "path/win32",
        "perf_hooks",
        "process",
        "punycode",
        "querystring",
        "readline",
        "readline/promises",
        "repl",
        "sea",
        "sqlite",
        "stream",
        "stream/consumers",
        "stream/promises",
        "stream/web",
        "string_decoder",
        "sys",
        "test",
        "test/reporters",
        "timers",
        "timers/promises",
        "tls",
        "trace_events",
        "tty",
        "url",
        "util",
        "util/types",
        "v8",
        "vm",
        "wasi",
        "worker_threads",
        "zlib",
    }
    return specifier if specifier in builtins else None


def normalize_entry_path(raw: str) -> str:
    return raw.removeprefix("./").replace("\\", "/")


def is_js_path(raw: str) -> bool:
    return Path(raw).suffix.lower() in JS_SUFFIXES


def collect_export_entries(value: Any, subpath: str, out: set[tuple[str, str]]) -> None:
    if isinstance(value, str):
        if is_js_path(value):
            kind = "sdk" if subpath in ("./sdk", "sdk") else "export"
            out.add((kind, normalize_entry_path(value)))
    elif isinstance(value, dict):
        for key, item in value.items():
            if key == "types":
                continue
            next_subpath = key if key.startswith(".") else subpath
            collect_export_entries(item, next_subpath, out)
    elif isinstance(value, list):
        for item in value:
            collect_export_entries(item, subpath, out)


def expected_entries(
    package: dict[str, Any], js_paths: set[str]
) -> set[tuple[str, str]]:
    out: set[tuple[str, str]] = set()
    bin_field = package.get("bin")
    if isinstance(bin_field, str):
        out.add(("bin", normalize_entry_path(bin_field)))
    elif isinstance(bin_field, dict):
        for raw in bin_field.values():
            if isinstance(raw, str):
                out.add(("bin", normalize_entry_path(raw)))
    if "exports" in package:
        collect_export_entries(package["exports"], "", out)
    for path in js_paths:
        if path.startswith("worker/"):
            out.add(("worker", path))
    return out


def closure_from_outgoing(start: str, outgoing: dict[str, set[str]]) -> list[str]:
    seen = {start}
    queue = [start]
    while queue:
        current = queue.pop()
        for target in outgoing.get(current, set()):
            if target not in seen:
                seen.add(target)
                queue.append(target)
    return sorted(seen)


def validate(
    report: dict[str, Any], source: Path, *, binary: Path | None = None
) -> dict[str, Any]:
    if not isinstance(report, dict):
        raise TypeError("report must be a JSON object")
    if report.get("schema") != SCHEMA:
        raise ValueError(f"unexpected schema {report.get('schema')!r}")
    required = {
        "scope",
        "package",
        "summary",
        "coverage",
        "entries",
        "files",
        "graph",
        "node_api_inventory",
        "boundaries",
        "checksums",
        "extractor",
        "timing",
    }
    missing = required - set(report)
    if missing:
        raise ValueError(f"missing report keys: {sorted(missing)}")
    walk_keys(report)

    scope = report["scope"]
    if scope.get("eligibility_policy") != POLICY:
        raise ValueError("unexpected eligibility policy")
    if scope.get("executed") is not False or scope.get("source_copied") is not False:
        raise ValueError("scope must be static, non-executing and source-free")
    if scope.get("mode") != "static-offline-read-only":
        raise ValueError("unexpected scope mode")

    root = source.resolve()
    disk_js = discover_js(root)
    files = report["files"]
    if not isinstance(files, list) or not files:
        raise ValueError("files must be a non-empty array")
    files_by_path: dict[str, dict[str, Any]] = {}
    for item in files:
        path = item.get("path")
        if not isinstance(path, str) or path in files_by_path:
            raise ValueError(f"duplicate or invalid file path: {path!r}")
        if path.startswith("/") or ".." in path.split("/"):
            raise ValueError(f"file path escapes source root: {path}")
        files_by_path[path] = item
    if set(files_by_path) != set(disk_js):
        missing_disk = sorted(set(disk_js) - set(files_by_path))[:5]
        extra_disk = sorted(set(files_by_path) - set(disk_js))[:5]
        raise ValueError(
            f"JS file discovery mismatch: missing={missing_disk} extra={extra_disk}"
        )

    package_json_path = root / "package.json"
    if not package_json_path.is_file():
        raise ValueError("package.json missing from source")
    package_raw = package_json_path.read_bytes()
    package = json.loads(package_raw.decode("utf-8"))
    pkg_wire = report["package"]
    if pkg_wire.get("package_json_sha256") != sha256_bytes(package_raw):
        raise ValueError("package.json sha256 mismatch")
    if pkg_wire.get("package_json_bytes") != len(package_raw):
        raise ValueError("package.json byte length mismatch")
    if scope.get("package") != package.get("name"):
        raise ValueError("scope package mismatch")
    if scope.get("version") != package.get("version"):
        raise ValueError("scope version mismatch")
    if pkg_wire.get("good") is not None:  # pragma: no cover - defensive only
        raise ValueError("unexpected package field")

    # Read-only per-file verification and parse integrity.
    actual: dict[str, bytes] = {}
    manifest_material = ""
    extension_stats: dict[str, Counter] = {}
    totals = Counter()
    for path, record in files_by_path.items():
        data = disk_js[path].read_bytes()
        actual[path] = data
        if record["sha256"] != sha256_bytes(data):
            raise ValueError(f"sha256 drift for {path}")
        if record["bytes"] != len(data):
            raise ValueError(f"byte length drift for {path}")
        if record["lines"] != line_count(data):
            raise ValueError(f"line count drift for {path}")
        try:
            data.decode("utf-8")
            utf8 = True
        except UnicodeDecodeError:
            utf8 = False
        if record.get("utf8") is not utf8:
            raise ValueError(f"utf8 flag drift for {path}")
        manifest_material += f"{path}\0{record['sha256']}\0{record['bytes']}\n"
        parse = record.get("parse")
        if not isinstance(parse, dict):
            raise TypeError(f"missing parse object for {path}")
        status = parse.get("status")
        if status not in {"ok", "parse_exception", "invalid_utf8"}:
            raise ValueError(f"invalid parse status for {path}: {status!r}")
        if status == "ok" and not parse.get("tree_returned"):
            raise ValueError(f"tree not returned for ok parse: {path}")
        if status != "ok" and parse.get("tree_returned"):
            raise ValueError(f"tree returned for failed parse: {path}")
        if record.get("parser") != "ozagia.index.js_bindings.parse":
            raise ValueError(f"unexpected parser for {path}")
        if status == "ok":
            parsed_errors = (
                bool(parse.get("has_error"))
                or parse.get("error_nodes", 0) > 0
                or parse.get("missing_nodes", 0) > 0
            )
            if bool(parse.get("has_error")) != (
                parse.get("error_nodes", 0) > 0 or parse.get("missing_nodes", 0) > 0
            ):
                raise ValueError(f"has_error/error-node mismatch for {path}")
            if len(parse.get("errors", [])) > parse.get("error_nodes", 0):
                raise ValueError(f"too many error locations for {path}")
            if len(parse.get("missing", [])) > parse.get("missing_nodes", 0):
                raise ValueError(f"too many missing locations for {path}")
        else:
            parsed_errors = False
        totals["files"] += 1
        totals["bytes"] += len(data)
        totals["lines"] += line_count(data)
        totals["nodes_total"] += parse.get("nodes_total", 0)
        totals["named_nodes"] += parse.get("named_nodes", 0)
        if status == "ok":
            totals["parsed"] += 1
            if utf8 and parsed_errors:
                totals["tree_errors"] += 1
            elif utf8:
                totals["clean_trees"] += 1
        else:
            totals["parse_exceptions"] += 1
        if len(data) == 0:
            totals["empty"] += 1
        suffix = Path(path).suffix.lower()
        stat = extension_stats.setdefault(
            suffix,
            Counter(files=0, bytes=0, parsed=0, tree_errors=0, parse_exceptions=0),
        )
        stat["files"] += 1
        stat["bytes"] += len(data)
        stat["parsed"] += int(status == "ok")
        stat["tree_errors"] += int(status == "ok" and utf8 and parsed_errors)
        stat["parse_exceptions"] += int(status != "ok")
        totals["error_nodes"] += parse.get("error_nodes", 0)
        totals["missing_nodes"] += parse.get("missing_nodes", 0)

    manifest_sha = sha256_bytes(manifest_material.encode("utf-8"))
    checksums = report["checksums"]
    if checksums.get("source_file_manifest_sha256") != manifest_sha:
        raise ValueError("source_file_manifest_sha256 mismatch")

    # Expected package entries.
    expected = expected_entries(package, set(disk_js))
    entries = report["entries"]
    if not isinstance(entries, list):
        raise TypeError("entries must be an array")
    entry_pairs: set[tuple[str, str]] = set()
    for entry in entries:
        pair = (entry.get("kind"), entry.get("path"))
        if pair in entry_pairs:
            raise ValueError(f"duplicate entry {pair}")
        entry_pairs.add(pair)
        for key in (
            "closure",
            "closure_bytes",
            "closure_sha256",
            "eligible",
            "reasons",
            "exists",
        ):
            if key not in entry:
                raise ValueError(f"entry missing {key}: {pair}")
    if entry_pairs != expected:
        raise ValueError(
            f"entry discovery mismatch: expected={sorted(expected)} got={sorted(entry_pairs)}"
        )

    # Per-file imports/resolution, node APIs, effects and expected own reasons.
    outgoing: dict[str, set[str]] = {}
    resolved_edges: list[dict[str, Any]] = []
    edges_by_kind: Counter = Counter()
    resolutions_by_kind: Counter = Counter()
    file_builtins_expected: dict[str, dict[str, int]] = {}
    file_globals: dict[str, dict[str, int]] = {}
    file_own_reasons: dict[str, set[str]] = {}
    file_worker_threads: set[str] = set()
    file_worker_constructors: set[str] = set()
    file_worker_api: set[str] = set()
    file_create_require: set[str] = set()
    file_addon: set[str] = set()
    file_wasm: set[str] = set()
    file_worker_boundary: set[str] = set()
    aggregate_builtins: Counter = Counter()
    aggregate_globals: Counter = Counter()
    files_using_node_api: list[str] = []
    files_using_builtins: list[str] = []

    for path, record in files_by_path.items():
        parse = record["parse"]
        builtins: Counter = Counter()
        globals_map = record.get("node_apis", {}).get("globals", {})
        if not isinstance(globals_map, dict):
            raise TypeError(f"bad node_apis.globals for {path}")
        for name, count in globals_map.items():
            if not isinstance(count, int) or count <= 0:
                raise ValueError(f"bad global count for {path}: {name}")
        file_globals[path] = globals_map
        reasons: set[str] = set()
        if not record.get("utf8"):
            reasons.add("invalid_utf8")
        elif parse["status"] == "parse_exception":
            reasons.add("parse_exception")
        elif parse["status"] != "ok":
            reasons.add("parse_error")
        elif (
            parse.get("has_error")
            or parse.get("error_nodes", 0) > 0
            or parse.get("missing_nodes", 0) > 0
        ):
            reasons.add("parse_errors")
        if record["bytes"] == 0:
            reasons.add("empty_file")

        effects = set(record.get("effects", []))
        if "require_shim" in effects:
            reasons.add("require_shim")
        if "create_require" in effects:
            reasons.add("create_require")
            file_create_require.add(path)
        if "eval_call" in effects:
            reasons.add("eval_call")
        if "function_constructor" in effects:
            reasons.add("function_constructor")
        if "process_loading" in effects:
            reasons.add("process_loading")
        if "network_call" in effects:
            reasons.add("network_api")

        imports = record.get("imports")
        if not isinstance(imports, list):
            raise TypeError(f"imports must be array for {path}")
        has_worker_threads = False
        has_addon_edge = False
        has_wasm_edge = False
        for edge in imports:
            specifier = edge.get("specifier")
            kind = edge.get("kind")
            count = edge.get("count")
            resolution = edge.get("resolution")
            if kind not in EDGE_KINDS or not isinstance(count, int) or count <= 0:
                raise ValueError(f"bad edge for {path}: {edge}")
            if (
                not isinstance(resolution, dict)
                or resolution.get("kind") not in RESOLUTION_KINDS
            ):
                raise ValueError(f"bad resolution for {path}: {edge}")
            edges_by_kind[kind] += count
            resolution_kind = resolution["kind"]
            resolutions_by_kind[resolution_kind] += count
            if kind in {"dynamic_import", "dynamic_import_nonliteral"}:
                reasons.add("dynamic_import")
            if kind in {"require_nonliteral", "require_shim_nonliteral"}:
                reasons.add("dynamic_require")
            if kind in {"require_shim", "require_shim_nonliteral"}:
                reasons.add("require_shim")
            if resolution_kind == "nonliteral":
                if specifier is not None:
                    raise ValueError(f"nonliteral edge has specifier: {path}")
                if kind not in {
                    "dynamic_import_nonliteral",
                    "require_nonliteral",
                    "require_shim_nonliteral",
                }:
                    raise ValueError(f"literal edge marked nonliteral: {path}:{edge}")
                continue
            if not isinstance(specifier, str) or not specifier:
                raise ValueError(f"literal edge missing specifier for {path}")
            if resolution_kind == "node_builtin":
                builtin = resolution.get("builtin")
                if (
                    not isinstance(builtin, str)
                    or normalize_builtin(specifier) != builtin
                ):
                    raise ValueError(
                        f"builtin resolution mismatch for {path}:{specifier}"
                    )
                builtins[builtin] += count
                if builtin == "worker_threads":
                    has_worker_threads = True
            elif resolution_kind in {"relative_js", "bare_resolved_js"}:
                target = resolution.get("target")
                if target not in files_by_path:
                    raise ValueError(f"resolved target missing for {path}: {target!r}")
                outgoing.setdefault(path, set()).add(target)
                resolved_edges.append(
                    {
                        "from": path,
                        "to": target,
                        "specifier": specifier,
                        "kind": kind,
                        "count": count,
                    }
                )
            elif resolution_kind == "addon_boundary":
                has_addon_edge = True
                reasons.add("addon_boundary")
                if not isinstance(resolution.get("package_present"), bool):
                    raise ValueError(f"addon boundary package_present bad for {path}")
                if not isinstance(resolution.get("asset_present"), bool):
                    raise ValueError(f"addon boundary asset_present bad for {path}")
            elif resolution_kind == "wasm_boundary":
                has_wasm_edge = True
                reasons.add("wasm_boundary")
            elif resolution_kind == "relative_unresolved":
                reasons.add("unresolved_import")
            elif resolution_kind == "external_unresolved":
                reasons.add("external_dependency")
        if has_worker_threads:
            file_worker_threads.add(path)

        recorded_builtins = record.get("node_apis", {}).get("builtins", {})
        if recorded_builtins != dict(sorted(builtins.items())):
            raise ValueError(f"node_apis.builtins mismatch for {path}")
        file_builtins_expected[path] = dict(builtins)
        aggregate_builtins.update(builtins)
        aggregate_globals.update(globals_map)
        if builtins:
            files_using_builtins.append(path)
            files_using_node_api.append(path)
        elif any(name in NODE_GLOBALS for name in globals_map):
            files_using_node_api.append(path)
        if builtins or any(name in NODE_GLOBALS for name in globals_map):
            reasons.add("node_api_dependency")
        if globals_map.get("WebAssembly", 0) > 0:
            reasons.add("wasm_boundary")

        boundary_literals = record.get("boundary_literals", [])
        if not isinstance(boundary_literals, list):
            raise TypeError(f"boundary_literals must be array for {path}")
        worker_literal = False
        addon_literal = False
        wasm_literal = False
        for literal in boundary_literals:
            category = literal.get("category")
            value = literal.get("value")
            count = literal.get("count")
            if (
                not isinstance(value, str)
                or not value
                or not isinstance(count, int)
                or count <= 0
                or re.search(r"\s", value)
            ):
                raise ValueError(f"bad boundary literal for {path}: {literal}")
            if category in {"worker_script_path", "worker_runtime"}:
                worker_literal = True
            elif category in {"native_addon_path", "addon_package", "prebuild_marker"}:
                addon_literal = True
            elif category == "wasm_path":
                wasm_literal = True
            else:
                raise ValueError(
                    f"unknown boundary literal category for {path}: {category}"
                )
        worker_constructors = record.get("worker_constructors", 0)
        worker_api_refs = record.get("worker_api_refs", {})
        if not isinstance(worker_constructors, int) or worker_constructors < 0:
            raise ValueError(f"bad worker_constructors for {path}")
        if not isinstance(worker_api_refs, dict):
            raise TypeError(f"bad worker_api_refs for {path}")
        if record.get("path") != path:
            raise ValueError("file path field mismatch")
        if worker_constructors > 0:
            file_worker_constructors.add(path)
        if worker_api_refs:
            file_worker_api.add(path)
        if (
            has_worker_threads
            or worker_constructors > 0
            or bool(worker_api_refs)
            or worker_literal
            or path.startswith("worker/")
        ):
            reasons.add("worker_boundary")
        if has_addon_edge or addon_literal:
            reasons.add("addon_boundary")
        if has_wasm_edge or wasm_literal:
            reasons.add("wasm_boundary")
        if "worker_boundary" in reasons:
            file_worker_boundary.add(path)
        if "addon_boundary" in reasons:
            file_addon.add(path)
        if "wasm_boundary" in reasons:
            file_wasm.add(path)
        file_own_reasons[path] = reasons

    if report["summary"]["edge_occurrences_by_kind"] != dict(
        sorted(edges_by_kind.items())
    ):
        raise ValueError("summary edge_occurrences_by_kind mismatch")
    if report["summary"]["resolved_occurrences_by_kind"] != dict(
        sorted(resolutions_by_kind.items())
    ):
        raise ValueError("summary resolved_occurrences_by_kind mismatch")

    # Coverage and summary counts.
    coverage = report["coverage"]
    if coverage["js_files_discovered"] != totals["files"]:
        raise ValueError("coverage discovered count mismatch")
    if coverage["js_files_attempted"] != totals["files"]:
        raise ValueError("coverage attempted count mismatch")
    if coverage["js_files_parsed"] != totals["parsed"]:
        raise ValueError("coverage parsed count mismatch")
    if coverage["js_files_parse_exceptions"] != totals["parse_exceptions"]:
        raise ValueError("coverage parse exception count mismatch")
    if coverage["js_files_tree_errors"] != totals["tree_errors"]:
        raise ValueError("coverage tree error count mismatch")
    if coverage["js_files_clean_trees"] != totals["clean_trees"]:
        raise ValueError("coverage clean tree count mismatch")
    if coverage["js_files_empty"] != totals["empty"]:
        raise ValueError("coverage empty count mismatch")
    if (
        coverage["js_bytes"] != totals["bytes"]
        or coverage["js_lines"] != totals["lines"]
    ):
        raise ValueError("coverage byte/line totals mismatch")
    if coverage["js_files_skipped"] != 0 or coverage["skipped"] != []:
        raise ValueError("unexpected skipped coverage")
    if coverage["parse_errors"]["error_nodes"] != totals["error_nodes"]:
        raise ValueError("coverage error node total mismatch")
    if coverage["parse_errors"]["missing_nodes"] != totals["missing_nodes"]:
        raise ValueError("coverage missing node total mismatch")
    expected_ext = {
        suffix: dict(stat) for suffix, stat in sorted(extension_stats.items())
    }
    if coverage["by_extension"] != expected_ext:
        raise ValueError("coverage by_extension mismatch")
    expected_coverage = totals["parsed"] / totals["files"] if totals["files"] else 0.0
    if abs(coverage["coverage_fraction"] - expected_coverage) > 1e-9:
        raise ValueError("coverage_fraction mismatch")
    expected_clean = totals["clean_trees"] / totals["files"] if totals["files"] else 0.0
    if abs(coverage["clean_tree_fraction"] - expected_clean) > 1e-9:
        raise ValueError("clean_tree_fraction mismatch")

    summary = report["summary"]
    summary_fields = {
        "js_files": totals["files"],
        "js_bytes": totals["bytes"],
        "js_lines": totals["lines"],
        "parsed_files": totals["parsed"],
        "parse_exception_files": totals["parse_exceptions"],
        "tree_error_files": totals["tree_errors"],
        "clean_tree_files": totals["clean_trees"],
        "empty_files": totals["empty"],
        "error_nodes": totals["error_nodes"],
        "missing_nodes": totals["missing_nodes"],
        "nodes_total": totals["nodes_total"],
        "named_nodes": totals["named_nodes"],
        "entries": len(entries),
        "node_builtin_unique": len(aggregate_builtins),
        "node_builtin_files": len(files_using_builtins),
        "node_api_files": len(files_using_node_api),
        "worker_boundary_files": len(file_worker_boundary),
        "addon_boundary_files": len(file_addon),
        "wasm_boundary_files": len(file_wasm),
    }
    for key, value in summary_fields.items():
        if summary.get(key) != value:
            raise ValueError(
                f"summary.{key} mismatch: {summary.get(key)!r} != {value!r}"
            )

    # Node API inventory aggregates.
    node_inventory = report["node_api_inventory"]
    if node_inventory["builtins"] != dict(sorted(aggregate_builtins.items())):
        raise ValueError("node_api_inventory.builtins mismatch")
    if node_inventory["globals"] != dict(sorted(aggregate_globals.items())):
        raise ValueError("node_api_inventory.globals mismatch")
    if node_inventory["files_using_node_api"] != sorted(files_using_node_api):
        raise ValueError("node_api_inventory.files_using_node_api mismatch")
    if node_inventory["files_using_node_builtins"] != sorted(files_using_builtins):
        raise ValueError("node_api_inventory.files_using_node_builtins mismatch")

    # Graph resolved edges and cycles.
    graph = report["graph"]
    resolved_edges.sort(
        key=lambda item: (
            item["from"],
            item["specifier"],
            item["kind"],
            item["to"],
            item["count"],
        )
    )
    reported_edges = sorted(
        graph["resolved_edges"],
        key=lambda item: (
            item["from"],
            item["specifier"],
            item["kind"],
            item["to"],
            item["count"],
        ),
    )
    if reported_edges != resolved_edges:
        raise ValueError("graph.resolved_edges mismatch")
    if graph.get("resolved_edge_count") != len(resolved_edges):
        raise ValueError("graph.resolved_edge_count mismatch")
    if graph.get("unresolved_occurrences") != resolutions_by_kind.get(
        "relative_unresolved", 0
    ):
        raise ValueError("graph.unresolved_occurrences mismatch")
    if graph.get("external_occurrences") != resolutions_by_kind.get(
        "external_unresolved", 0
    ):
        raise ValueError("graph.external_occurrences mismatch")
    if graph.get("addon_boundary_occurrences") != resolutions_by_kind.get(
        "addon_boundary", 0
    ):
        raise ValueError("graph.addon_boundary_occurrences mismatch")
    if graph.get("wasm_boundary_occurrences") != resolutions_by_kind.get(
        "wasm_boundary", 0
    ):
        raise ValueError("graph.wasm_boundary_occurrences mismatch")
    if graph.get("nonliteral_occurrences") != resolutions_by_kind.get("nonliteral", 0):
        raise ValueError("graph.nonliteral_occurrences mismatch")
    if graph.get("cycles") != [] and not isinstance(graph.get("cycles"), list):
        raise ValueError("graph.cycles must be array")

    # Boundaries aggregates and on-disk boundary assets.
    boundaries = report["boundaries"]
    worker = boundaries["worker"]
    if worker["worker_entry_files"] != sorted(
        path for path in files_by_path if path.startswith("worker/")
    ):
        raise ValueError("boundaries.worker.worker_entry_files mismatch")
    if worker["worker_threads_files"] != sorted(file_worker_threads):
        raise ValueError("boundaries.worker.worker_threads_files mismatch")
    if worker["worker_constructor_files"] != sorted(file_worker_constructors):
        raise ValueError("boundaries.worker.worker_constructor_files mismatch")
    if worker["worker_api_files"] != sorted(file_worker_api):
        raise ValueError("boundaries.worker.worker_api_files mismatch")
    expected_worker_refs = []
    for path, record in sorted(files_by_path.items()):
        for literal in record.get("boundary_literals", []):
            if literal["category"] == "worker_script_path":
                expected_worker_refs.append(
                    {"path": path, "value": literal["value"], "count": literal["count"]}
                )
    if worker["worker_script_references"] != expected_worker_refs:
        raise ValueError("boundaries.worker.worker_script_references mismatch")
    worker_summary = {
        "worker_entry_files": len(worker["worker_entry_files"]),
        "worker_threads_files": len(worker["worker_threads_files"]),
        "worker_constructor_files": len(worker["worker_constructor_files"]),
        "worker_api_files": len(worker["worker_api_files"]),
        "worker_boundary_files": len(file_worker_boundary),
    }
    if worker["summary"] != worker_summary:
        raise ValueError("boundaries.worker.summary mismatch")

    addon = boundaries["addon"]
    if addon["files_with_addon_boundary"] != sorted(file_addon):
        raise ValueError("boundaries.addon.files_with_addon_boundary mismatch")
    if addon["files_with_wasm_boundary"] != sorted(file_wasm):
        raise ValueError("boundaries.addon.files_with_wasm_boundary mismatch")
    if addon["files_with_create_require"] != sorted(file_create_require):
        raise ValueError("boundaries.addon.files_with_create_require mismatch")
    if addon["native_addon_specifier_occurrences"] != resolutions_by_kind.get(
        "addon_boundary", 0
    ):
        raise ValueError("boundaries.addon.native_addon_specifier_occurrences mismatch")
    if addon["wasm_specifier_occurrences"] != resolutions_by_kind.get(
        "wasm_boundary", 0
    ):
        raise ValueError("boundaries.addon.wasm_specifier_occurrences mismatch")
    disk_assets = discover_assets(root)
    reported_assets = {
        item["path"]: (item["kind"], item["bytes"]) for item in addon["assets"]
    }
    if reported_assets != disk_assets:
        raise ValueError("boundaries.addon.assets mismatch with source package")
    asset_counts: Counter = Counter()
    for kind, _ in disk_assets.values():
        asset_counts[kind] += 1
    if addon["asset_counts_by_kind"] != dict(sorted(asset_counts.items())):
        raise ValueError("boundaries.addon.asset_counts_by_kind mismatch")

    # Eligibility per file (including closure propagation), entries and reasons.
    file_closures: dict[str, list[str]] = {}
    for path, own_reasons in file_own_reasons.items():
        closure = closure_from_outgoing(path, outgoing)
        file_closures[path] = closure
        closure_reasons: set[str] = set()
        for member in closure:
            closure_reasons |= file_own_reasons[member]
        eligibility_record = files_by_path[path].get("eligibility")
        if not isinstance(eligibility_record, dict):
            raise TypeError(f"missing eligibility for {path}")
        own_reported = set(eligibility_record.get("own_reasons", []))
        reasons_reported = set(eligibility_record.get("reasons", []))
        if not own_reported <= REASON_CODES or not reasons_reported <= REASON_CODES:
            raise ValueError(
                f"unknown reason code for {path}: {own_reported | reasons_reported}"
            )
        if own_reported != own_reasons:
            raise ValueError(
                f"own_reasons mismatch for {path}: {sorted(own_reported)} != {sorted(own_reasons)}"
            )
        if reasons_reported != closure_reasons:
            raise ValueError(
                f"closure reasons mismatch for {path}: "
                f"{sorted(reasons_reported)} != {sorted(closure_reasons)}"
            )
        if eligibility_record.get("eligible") is not (not closure_reasons):
            raise ValueError(f"file eligible/reasons mismatch for {path}")
        if eligibility_record.get("closure") != closure:
            raise ValueError(f"file closure mismatch for {path}")

    entry_membership: dict[str, list[str]] = {}
    for entry in entries:
        key = f"{entry['kind']}:{entry['path']}"
        path = entry["path"]
        exists = path in files_by_path
        if entry["exists"] is not exists:
            raise ValueError(f"entry exists flag mismatch for {key}")
        if exists:
            closure = file_closures[path]
            reasons: set[str] = set()
            for member in closure:
                reasons |= file_own_reasons[member]
            material = "".join(
                f"{member}\0{files_by_path[member]['sha256']}\n" for member in closure
            )
            if entry["closure"] != closure:
                raise ValueError(f"entry closure mismatch for {key}")
            if entry["closure_bytes"] != sum(
                files_by_path[m]["bytes"] for m in closure
            ):
                raise ValueError(f"entry closure_bytes mismatch for {key}")
            if entry["closure_sha256"] != sha256_bytes(material.encode("utf-8")):
                raise ValueError(f"entry closure_sha256 mismatch for {key}")
            if entry["reasons"] != sorted(reasons):
                raise ValueError(f"entry reasons mismatch for {key}")
            if entry["eligible"] is not (not reasons):
                raise ValueError(f"entry eligible/reasons mismatch for {key}")
            for member in closure:
                entry_membership.setdefault(member, []).append(key)
        else:
            if entry["closure"] != [] or entry["reasons"] != ["missing_entry"]:
                raise ValueError(f"missing entry shape mismatch for {key}")
            if entry["eligible"] is not False:
                raise ValueError(f"missing entry must be ineligible: {key}")
    for path, record in files_by_path.items():
        expected_keys = sorted(entry_membership.get(path, []))
        if record.get("entries") != expected_keys:
            raise ValueError(f"file entry membership mismatch for {path}")

    expected_closure_manifests = {
        f"{entry['kind']}:{entry['path']}": entry["closure_sha256"] for entry in entries
    }
    if checksums.get("closure_manifests_sha256") != expected_closure_manifests:
        raise ValueError("closure_manifests_sha256 mismatch")

    eligible_files = sum(
        1 for record in files_by_path.values() if record["eligibility"]["eligible"]
    )
    eligible_entries = sum(1 for entry in entries if entry["eligible"])
    summary_places = {
        "placement_eligible_files": eligible_files,
        "placement_ineligible_files": len(files_by_path) - eligible_files,
        "eligible_entries": eligible_entries,
        "ineligible_entries": len(entries) - eligible_entries,
        "cycles": len(graph["cycles"]),
    }
    for key, value in summary_places.items():
        if summary.get(key) != value:
            raise ValueError(f"summary.{key} mismatch")

    # Extractor/checksum provenance.
    extractor = report["extractor"]
    extract_path = HERE / "extract.py"
    if extract_path.is_file() and extractor.get("extractor_sha256") != sha256_file(
        extract_path
    ):
        raise ValueError("extractor_sha256 mismatch")
    tool_material = ""
    for relative in (
        "Cargo.toml",
        "Cargo.lock",
        "src/lib.rs",
        "src/main.rs",
        "extract.py",
    ):
        path = HERE / relative
        if path.is_file():
            tool_material += f"{relative}\0{sha256_file(path)}\n"
    tool_sha = sha256_bytes(tool_material.encode("utf-8"))
    if extractor.get("tool_sources_manifest_sha256") != tool_sha:
        raise ValueError("tool_sources_manifest_sha256 mismatch")
    if checksums.get("tool_sources_manifest_sha256") != tool_sha:
        raise ValueError("checksums tool_sources_manifest_sha256 mismatch")
    if checksums.get("extractor_sha256") != extractor.get("extractor_sha256"):
        raise ValueError("checksums extractor_sha256 mismatch")
    if checksums.get("rust_binary_sha256") != extractor.get("rust_binary_sha256"):
        raise ValueError("checksums rust_binary_sha256 mismatch")
    if (
        binary is not None
        and binary.is_file()
        and extractor.get("rust_binary_sha256") != sha256_file(binary)
    ):
        raise ValueError("rust_binary_sha256 mismatch")

    # Conservative policy invariants: no eligible file may have a reason.
    for path, record in files_by_path.items():
        if record["eligibility"]["eligible"] and record["eligibility"]["reasons"]:
            raise ValueError(f"eligible file carries reasons: {path}")

    return {
        "schema": SCHEMA,
        "files": len(files_by_path),
        "bytes": totals["bytes"],
        "parsed": totals["parsed"],
        "tree_error_files": totals["tree_errors"],
        "parse_exception_files": totals["parse_exceptions"],
        "clean_tree_files": totals["clean_trees"],
        "entries": len(entries),
        "eligible_files": eligible_files,
        "eligible_entries": eligible_entries,
        "worker_boundary_files": len(file_worker_boundary),
        "addon_boundary_files": len(file_addon),
        "wasm_boundary_files": len(file_wasm),
        "resolved_edges": len(resolved_edges),
        "assets": len(disk_assets),
        "manifest_sha256": manifest_sha,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=Path, default=DEFAULT_REPORT)
    parser.add_argument("--source", type=Path, default=DEFAULT_SOURCE)
    parser.add_argument(
        "--binary", type=Path, default=HERE / "target" / "release" / "copilot_js_graph"
    )
    args = parser.parse_args()
    report = json.loads(args.report.read_text(encoding="utf-8"))
    summary = validate(report, args.source, binary=args.binary)
    print(json.dumps(summary, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
