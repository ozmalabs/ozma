#!/usr/bin/env python3
"""C2-C3 graph census for Claude Code mod hook TypeScript/TSX sources.

Run with the Ozagia virtual environment interpreter so Ozagia's tree-sitter
TypeScript/TSX parser is importable:

    ozagia/.venv/bin/python ozma/scripts/intent_pilot/claude_bench/graph/census.py

Python performs structural extraction only (using Ozagia's tree-sitter parser
via ``ozagia.index.js_bindings.parse``), emits transformed length-prefixed
token streams to the Rust crate over stdin, and writes the Rust-computed
census to ``report.json``.  No source text or canonical token dump is written
to the report or to a temporary file.
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.metadata
import json
import platform
import subprocess
import time
from datetime import UTC, datetime
from pathlib import Path

try:
    from ozagia.index.js_bindings import parse as oz_parse
except Exception as error:  # pragma: no cover - depends on interpreter
    raise SystemExit(
        "run with ozagia/.venv/bin/python so ozagia tree-sitter TS/TSX "
        f"parser is available: {error}"
    ) from error

HERE = Path(__file__).resolve().parent
DEFAULT_SOURCE = Path("/tmp/opencode/claude-code-bench/mods")
DEFAULT_BINARY = HERE / "target" / "release" / "claude_bench_graph"
DEFAULT_FALLBACK_SCRIPT = HERE / "ts_fallback.js"
DEFAULT_TYPESCRIPT = Path("/tmp/opencode/claude-bench-tools/node_modules/typescript")
DEFAULT_NODE = "node"
POLICY_MODS = ("hipaa-default", "privacy", "sec-default")
FUNCTION_TYPES = frozenset(
    {
        "function_declaration",
        "generator_function_declaration",
        "function_expression",
        "arrow_function",
        "method_definition",
    }
)
COMMENT_TYPES = frozenset({"comment", "html_comment", "hash_bang_line"})
MAX_FILE_BYTES = 1_048_576
overall_start = 0.0


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    return sha256_bytes(path.read_bytes())


def discover(source_root: Path) -> tuple[list[Path], list[str]]:
    files: set[Path] = set()
    mods: list[str] = []
    for mod_dir in sorted(source_root.iterdir()):
        if not mod_dir.is_dir():
            continue
        hooks = mod_dir / "hooks"
        if not hooks.is_dir():
            continue
        mods.append(mod_dir.name)
        for pattern in ("**/*.ts", "**/*.tsx"):
            for path in hooks.glob(pattern):
                if path.is_file():
                    files.add(path)
    ordered = sorted(files, key=lambda p: p.relative_to(source_root).as_posix())
    return ordered, mods


def line_count(data: bytes) -> int:
    if not data:
        return 0
    return data.count(b"\n") + (0 if data.endswith(b"\n") else 1)


def property_like(node) -> bool:
    parent = node.parent
    if parent is None:
        return False
    if parent.type == "member_expression":
        prop = parent.child_by_field_name("property")
        return prop is not None and prop.id == node.id
    if parent.type in {
        "pair",
        "method_definition",
        "public_field_definition",
        "property_signature",
    }:
        key = parent.child_by_field_name("key") or parent.child_by_field_name("name")
        return key is not None and key.id == node.id
    return False


def encode_canonical(pieces: list[str]) -> str:
    return "".join(f"{len(piece.encode('utf-8'))}:{piece}" for piece in pieces)


def extract_canonical(node, data: bytes) -> tuple[str, str, int]:
    exact_pieces: list[str] = []
    structural_pieces: list[str] = []
    identifiers: dict[str, int] = {}
    stack = [node]
    while stack:
        current = stack.pop()
        if current.child_count == 0:
            if current.type in COMMENT_TYPES:
                continue
            text = data[current.start_byte : current.end_byte].decode("utf-8")
            exact_pieces.append(f"{current.type}:{text}")
            if current.type == "identifier" and not property_like(current):
                if text not in identifiers:
                    identifiers[text] = len(identifiers)
                structural_pieces.append(f"{current.type}:${identifiers[text]}")
            else:
                structural_pieces.append(f"{current.type}:{text}")
        else:
            children = current.children
            stack.extend(reversed(children))
    return (
        encode_canonical(exact_pieces),
        encode_canonical(structural_pieces),
        len(exact_pieces),
    )


def clean_name(raw: str) -> str:
    text = " ".join(raw.split())
    if not text:
        return "<anonymous>"
    if len(text) > 80:
        return text[:77] + "..."
    return text


def region_name(node, data: bytes) -> str:
    name = node.child_by_field_name("name")
    if name is not None:
        raw = data[name.start_byte : name.end_byte].decode("utf-8")
        if name.type in {"identifier", "property_identifier", "type_identifier"}:
            return clean_name(raw)
        return "<anonymous>"
    parent = node.parent
    if parent is not None:
        if parent.type == "variable_declarator":
            target = parent.child_by_field_name("name")
            if target is not None:
                raw = data[target.start_byte : target.end_byte].decode("utf-8")
                if target.type == "identifier":
                    return clean_name(raw)
                if len(" ".join(raw.split())) <= 40:
                    return clean_name(raw)
        elif parent.type == "pair":
            key = parent.child_by_field_name("key") or parent.child_by_field_name("name")
            if key is not None:
                raw = data[key.start_byte : key.end_byte].decode("utf-8")
                if key.type in {"identifier", "property_identifier", "string"}:
                    return clean_name(raw)
        elif parent.type == "assignment_expression":
            left = parent.child_by_field_name("left")
            if left is not None and left.type in {"identifier", "member_expression"}:
                raw = data[left.start_byte : left.end_byte].decode("utf-8")
                if len(raw) <= 80:
                    return clean_name(raw)
    return "<anonymous>"


def parse_error_details(root, data: bytes) -> dict:
    error_nodes = 0
    missing_nodes = 0
    error_lines: set[int] = set()
    error_types: set[str] = set()
    stack = [root]
    while stack:
        node = stack.pop()
        if node.is_error:
            error_nodes += 1
            error_lines.add(node.start_point[0] + 1)
            error_types.add(node.type)
        if node.is_missing:
            missing_nodes += 1
            error_lines.add(node.start_point[0] + 1)
            error_types.add(node.type)
        stack.extend(node.children)
    return {
        "error_node_count": error_nodes,
        "missing_node_count": missing_nodes,
        "error_lines": sorted(error_lines)[:12],
        "error_node_types": sorted(error_types)[:8],
    }


def tool_manifest_sha256() -> str:
    material = ""
    for relative in (
        "Cargo.toml",
        "Cargo.lock",
        "src/lib.rs",
        "src/main.rs",
        "ts_fallback.js",
    ):
        path = HERE / relative
        if path.is_file():
            material += f"{relative}\0{sha256_file(path)}\n"
    return sha256_bytes(material.encode("utf-8"))


def run_fallback(
    node_executable: str,
    fallback_script: Path,
    typescript: Path,
    entries: list[dict],
) -> tuple[str, dict[str, dict]]:
    request = {"files": entries}
    input_bytes = json.dumps(
        request, separators=(",", ":"), ensure_ascii=False
    ).encode("utf-8")
    process = subprocess.run(
        [node_executable, str(fallback_script), str(typescript)],
        input=input_bytes,
        capture_output=True,
        check=False,
    )
    if process.returncode != 0:
        stderr = process.stderr.decode("utf-8", errors="replace").strip()
        raise SystemExit(
            f"TypeScript fallback failed ({process.returncode}): {stderr[:1200]}"
        )
    try:
        payload = json.loads(process.stdout)
    except json.JSONDecodeError as error:
        raise SystemExit(f"TypeScript fallback returned invalid JSON: {error}") from error
    version = payload.get("typescript_version")
    results = payload.get("results")
    if not isinstance(version, str) or not isinstance(results, list):
        raise SystemExit("TypeScript fallback response missing version/results")
    if len(results) != len(entries):
        raise SystemExit(
            f"TypeScript fallback result count mismatch: {len(results)} != {len(entries)}"
        )
    by_path: dict[str, dict] = {}
    for entry, result in zip(entries, results):
        if not isinstance(result, dict) or result.get("path") != entry["path"]:
            raise SystemExit(
                f"TypeScript fallback result path mismatch for {entry['path']}"
            )
        by_path[entry["path"]] = result
    return version, by_path


def build_input(
    source: Path,
    binary: Path,
    node_executable: str,
    fallback_script: Path,
    typescript: Path,
    elapsed: dict,
) -> dict:
    source_root = source.resolve()
    files_paths, mods = discover(source_root)

    discovery_done = time.perf_counter()
    extract_start = discovery_done

    files_records = []
    skipped = []
    parse_failures = []
    functions = []
    function_id = 0
    pending_fallback = []

    for path in files_paths:
        relative = path.relative_to(source_root).as_posix()
        module = relative.split("/", 1)[0]
        try:
            data = path.read_bytes()
        except OSError as error:
            files_records.append(
                {
                    "path": relative,
                    "mod": module,
                    "sha256": sha256_bytes(b""),
                    "bytes": 0,
                    "line_count": 0,
                    "status": "skipped",
                    "function_count": 0,
                    "parser": None,
                }
            )
            skipped.append(
                {
                    "path": relative,
                    "mod": module,
                    "sha256": sha256_bytes(b""),
                    "bytes": 0,
                    "reason": f"read_error: {type(error).__name__}: {error}",
                }
            )
            continue

        digest = sha256_bytes(data)
        lines = line_count(data)
        base_file = {
            "path": relative,
            "mod": module,
            "sha256": digest,
            "bytes": len(data),
            "line_count": lines,
        }
        if len(data) > MAX_FILE_BYTES:
            files_records.append(
                {**base_file, "status": "skipped", "function_count": 0, "parser": None}
            )
            skipped.append(
                {
                    "path": relative,
                    "mod": module,
                    "sha256": digest,
                    "bytes": len(data),
                    "reason": "oversized_file",
                }
            )
            continue
        try:
            data.decode("utf-8")
        except UnicodeDecodeError as error:
            files_records.append(
                {**base_file, "status": "skipped", "function_count": 0, "parser": None}
            )
            skipped.append(
                {
                    "path": relative,
                    "mod": module,
                    "sha256": digest,
                    "bytes": len(data),
                    "reason": f"invalid_utf8: {error.start}:{error.end}",
                }
            )
            continue

        try:
            tree = oz_parse(data, path.name)
        except (RuntimeError, ValueError, TypeError) as error:
            pending_fallback.append(
                {
                    "relative": relative,
                    "module": module,
                    "base_file": base_file,
                    "data": data,
                    "tree_sitter_failure": {
                        "reason": f"parser_exception: {type(error).__name__}: {error}"
                    },
                }
            )
            continue

        root = tree.root_node
        if root.has_error:
            details = parse_error_details(root, data)
            pending_fallback.append(
                {
                    "relative": relative,
                    "module": module,
                    "base_file": base_file,
                    "data": data,
                    "tree_sitter_failure": {
                        "reason": "tree-sitter parse error",
                        **details,
                    },
                }
            )
            continue

        file_functions = 0
        stack = [(root, 0)]
        while stack:
            node, depth = stack.pop()
            is_region = False
            if node.type in FUNCTION_TYPES:
                body = node.child_by_field_name("body")
                if body is not None:
                    is_region = True
                    exact, structural, token_count = extract_canonical(node, data)
                    start_line = node.start_point[0] + 1
                    end_line = node.end_point[0] + 1
                    start_byte = int(node.start_byte)
                    end_byte = int(node.end_byte)
                    functions.append(
                        {
                            "id": function_id,
                            "mod": module,
                            "path": relative,
                            "kind": node.type,
                            "name": region_name(node, data),
                            "start_line": start_line,
                            "end_line": end_line,
                            "start_byte": start_byte,
                            "end_byte": end_byte,
                            "line_count": end_line - start_line + 1,
                            "byte_count": end_byte - start_byte,
                            "token_count": token_count,
                            "nesting_depth": depth,
                            "canonical_token": exact,
                            "canonical_structural": structural,
                            "parser": "tree-sitter",
                        }
                    )
                    function_id += 1
                    file_functions += 1
            child_depth = depth + (1 if is_region else 0)
            children = node.children
            for child in reversed(children):
                stack.append((child, child_depth))
        files_records.append(
            {
                **base_file,
                "status": "parsed",
                "function_count": file_functions,
                "parser": "tree-sitter",
            }
        )

    fallback_start = time.perf_counter()
    fallback_entries = [
        {
            "path": item["relative"],
            "fileName": Path(item["relative"]).name,
            "text": item["data"].decode("utf-8"),
        }
        for item in pending_fallback
    ]
    fallback_version, fallback_results = run_fallback(
        node_executable, fallback_script, typescript, fallback_entries
    )
    elapsed["fallback_parse_seconds"] = round(time.perf_counter() - fallback_start, 6)

    for item in pending_fallback:
        relative = item["relative"]
        module = item["module"]
        digest = sha256_bytes(item["data"])
        result = fallback_results[relative]
        if result.get("ok") is True:
            raw_functions = result.get("functions")
            if not isinstance(raw_functions, list):
                raise SystemExit(
                    f"TypeScript fallback missing functions for {relative}"
                )
            file_functions = 0
            for function in raw_functions:
                try:
                    start_line = int(function["start_line"])
                    end_line = int(function["end_line"])
                    start_byte = int(function["start_byte"])
                    end_byte = int(function["end_byte"])
                    token_count = int(function["token_count"])
                    nesting_depth = int(function["nesting_depth"])
                    kind = str(function["kind"])
                    name = str(function["name"])
                    canonical_token = str(function["canonical_token"])
                    canonical_structural = str(function["canonical_structural"])
                except (KeyError, TypeError, ValueError) as error:
                    raise SystemExit(
                        f"TypeScript fallback invalid function record for {relative}: {error}"
                    ) from error
                functions.append(
                    {
                        "id": function_id,
                        "mod": module,
                        "path": relative,
                        "kind": kind,
                        "name": name,
                        "start_line": start_line,
                        "end_line": end_line,
                        "start_byte": start_byte,
                        "end_byte": end_byte,
                        "line_count": end_line - start_line + 1,
                        "byte_count": end_byte - start_byte,
                        "token_count": token_count,
                        "nesting_depth": nesting_depth,
                        "canonical_token": canonical_token,
                        "canonical_structural": canonical_structural,
                        "parser": "typescript-compiler-fallback",
                    }
                )
                function_id += 1
                file_functions += 1
            files_records.append(
                {
                    **item["base_file"],
                    "status": "parsed",
                    "function_count": file_functions,
                    "parser": "typescript-compiler-fallback",
                }
            )
            continue

        details = result.get("diagnostics")
        if not isinstance(details, dict):
            details = {}
        failure = {
            "path": relative,
            "mod": module,
            "sha256": digest,
            "bytes": len(item["data"]),
            **item["tree_sitter_failure"],
            "fallback_attempted": True,
            "fallback_reason": "typescript compiler parse error",
            "fallback_error_count": int(details.get("count", 0)),
            "fallback_error_lines": list(details.get("lines", []))[:12],
            "fallback_error_codes": list(details.get("codes", []))[:8],
        }
        if result.get("exception"):
            failure["fallback_exception"] = str(result["exception"])
        parse_failures.append(failure)
        files_records.append(
            {
                **item["base_file"],
                "status": "parse_failed",
                "function_count": 0,
                "parser": None,
            }
        )

    extract_done = time.perf_counter()
    elapsed["parse_extract_seconds"] = round(extract_done - extract_start, 6)
    elapsed["extract_wall_seconds"] = round(extract_done - overall_start, 6)

    try:
        ts_version = importlib.metadata.version("tree-sitter")
    except importlib.metadata.PackageNotFoundError:
        ts_version = "unknown"
    try:
        tsts_version = importlib.metadata.version("tree-sitter-typescript")
    except importlib.metadata.PackageNotFoundError:
        tsts_version = "unknown"

    return {
        "schema_version": 1,
        "source_root": str(source_root),
        "generated_at": datetime.now(UTC).isoformat(timespec="seconds"),
        "policy_mods": list(POLICY_MODS),
        "mods_discovered": sorted(mods),
        "extractor": {
            "name": "ozagia.index.js_bindings.parse with verified TypeScript compiler fallback",
            "primary_parser": "ozagia.index.js_bindings.parse (tree-sitter-typescript TSX grammar)",
            "fallback_parser": (
                "TypeScript compiler API (ts.createSourceFile parseDiagnostics "
                "+ AST leaf extraction, ts_fallback.js)"
            ),
            "fallback_script": fallback_script.name,
            "fallback_script_sha256": sha256_file(fallback_script),
            "fallback_typescript_version": fallback_version,
            "fallback_typescript_path": str(typescript.resolve()),
            "language_registry": "ozagia.index.tag_languages (typescript/tsx)",
            "python": platform.python_version(),
            "tree_sitter": ts_version,
            "tree_sitter_typescript": tsts_version,
        },
        "timing": {
            "discovery_seconds": round(discovery_done - overall_start, 6),
            **elapsed,
        },
        "files": files_records,
        "skipped": skipped,
        "parse_failures": parse_failures,
        "functions": functions,
        "checksums": {
            "extractor_sha256": sha256_file(Path(__file__).resolve()),
            "fallback_extractor_sha256": sha256_file(fallback_script),
            "rust_binary_sha256": sha256_file(binary),
            "tool_sources_manifest_sha256": tool_manifest_sha256(),
        },
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, default=DEFAULT_SOURCE)
    parser.add_argument("--output", type=Path, default=HERE / "report.json")
    parser.add_argument("--binary", type=Path, default=DEFAULT_BINARY)
    parser.add_argument("--fallback-script", type=Path, default=DEFAULT_FALLBACK_SCRIPT)
    parser.add_argument("--typescript", type=Path, default=DEFAULT_TYPESCRIPT)
    parser.add_argument("--node", default=DEFAULT_NODE)
    args = parser.parse_args()

    source = args.source
    binary = args.binary
    fallback_script = args.fallback_script
    typescript = args.typescript
    if not source.is_dir():
        raise SystemExit(f"source root not found: {source}")
    if not binary.is_file():
        raise SystemExit(
            f"Rust binary not found: {binary}. Build offline first: "
            f"cargo build --release --offline --manifest-path {HERE / 'Cargo.toml'}"
        )
    if not fallback_script.is_file():
        raise SystemExit(f"TypeScript fallback script not found: {fallback_script}")
    if not typescript.exists():
        raise SystemExit(f"TypeScript compiler module not found: {typescript}")

    global overall_start
    overall_start = time.perf_counter()
    elapsed: dict[str, float] = {}
    input_doc = build_input(
        source, binary, args.node, fallback_script, typescript, elapsed
    )
    input_bytes = json.dumps(
        input_doc, separators=(",", ":"), sort_keys=True, ensure_ascii=False
    ).encode("utf-8")

    rust_start = time.perf_counter()
    process = subprocess.run(
        [str(binary)],
        input=input_bytes,
        capture_output=True,
        check=False,
    )
    rust_wall = time.perf_counter() - rust_start
    if process.returncode != 0:
        stderr = process.stderr.decode("utf-8", errors="replace").strip()
        raise SystemExit(f"Rust census failed ({process.returncode}): {stderr[:1200]}")
    try:
        report = json.loads(process.stdout)
    except json.JSONDecodeError as error:
        raise SystemExit(f"Rust census returned invalid JSON: {error}") from error

    report.setdefault("timing", {})["rust_invocation_wall_seconds"] = round(
        rust_wall, 6
    )
    report["timing"]["total_before_write_seconds"] = round(
        time.perf_counter() - overall_start, 6
    )
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(
        json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )

    coverage = report.get("coverage", {})
    matching = report.get("repeated_regions", {}).get("matching", {})
    summary = {
        "report": str(args.output),
        "discovered_files": coverage.get("discovered_files"),
        "parsed_files": coverage.get("parsed_files"),
        "parse_failed_files": coverage.get("parse_failed_files"),
        "skipped_files": coverage.get("skipped_files"),
        "functions": coverage.get("functions"),
        "repeated_structural_groups": matching.get("repeated_structural_groups"),
        "representative_groups": len(
            report.get("repeated_regions", {}).get("representative", [])
        ),
        "opportunities": report.get("opportunities", {}).get("total"),
        "seconds": report.get("timing", {}).get("total_before_write_seconds"),
    }
    print(json.dumps(summary, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
