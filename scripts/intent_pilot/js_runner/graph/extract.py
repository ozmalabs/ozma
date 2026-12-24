#!/usr/bin/env python3
"""Static, offline graph extraction for the pinned Copilot JS application.

Run with the Ozagia virtual environment interpreter:

    ozagia/.venv/bin/python extract.py

Python discovers every JavaScript file under the pinned package, hashes it
read-only, parses it with Ozagia's ``ozagia.index.js_bindings.parse`` binding,
and sends only syntax facts (specifiers, API counts, boundary tokens, parse
metadata and hashes) to the offline Rust crate.  Rust resolves imports and
requires, computes reachable closures, aggregates the boundary/API inventory and
selects conservative placement eligibility, then emits ``report.json``.

The application is never executed or modified.  No source text or snippet is
written into the report; only paths, hashes, counts, specifiers and identifier
names are retained.
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.metadata
import json
import platform
import re
import subprocess
import time
from collections import Counter
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

try:
    from ozagia.index.js_bindings import parse as oz_parse
except Exception as error:  # pragma: no cover - depends on interpreter
    raise SystemExit(
        "run with ozagia/.venv/bin/python so Ozagia's tree-sitter parser is "
        f"available: {error}"
    ) from error

HERE = Path(__file__).resolve().parent
DEFAULT_SOURCE = Path("/tmp/opencode/ozma-js-feasibility/node_modules/@github/copilot")
DEFAULT_BINARY = HERE / "target" / "release" / "copilot_js_graph"
JS_SUFFIXES = (".js", ".mjs", ".cjs")
# js_bindings.language_for is suffix-based and registers .js/.jsx/.ts/.tsx;
# ES module .mjs and CommonJS .cjs are parsed with the same TSX grammar.
PARSE_SUFFIX = {".js": ".js", ".mjs": ".js", ".cjs": ".js"}
COMMENT_TYPES = frozenset({"comment", "html_comment", "hash_bang_line"})
FUNCTION_TYPES = frozenset({"arrow_function", "function_expression", "function"})

NODE_GLOBALS = (
    "process",
    "Buffer",
    "require",
    "__dirname",
    "__filename",
    "setImmediate",
)
RUNTIME_GLOBALS = (
    "WebAssembly",
    "Worker",
    "SharedWorker",
    "Atomics",
    "SharedArrayBuffer",
    "eval",
    "Function",
    "fetch",
    "Deno",
    "Bun",
    "XMLHttpRequest",
    "WebSocket",
    "EventSource",
)
WORKER_API_NAMES = frozenset(
    {
        "workerData",
        "parentPort",
        "isMainThread",
        "MessageChannel",
        "MessagePort",
        "BroadcastChannel",
        "Worker",
    }
)

BOUNDARY_PATTERNS = (
    (
        "native_addon_path",
        re.compile(r"^(?:\.{0,2}/)?[^\s]*\.node$"),
    ),
    (
        "wasm_path",
        re.compile(r"^(?:\.{0,2}/)?[^\s]*\.wasm$"),
    ),
    (
        "worker_script_path",
        re.compile(r"^(?:\.{0,2}/)?(?:[^\s]*/)?worker/[^\s]+\.(?:js|mjs|cjs)$"),
    ),
    (
        "addon_package",
        re.compile(r"^(?:@(?:img|teddyzhu)/[A-Za-z0-9._/-]+|sharp|clipboard|keytar)$"),
    ),
    (
        "prebuild_marker",
        re.compile(r"^(?:prebuilds/|node_modules\.asar(?:\.unpacked)?)$"),
    ),
    (
        "worker_runtime",
        re.compile(r"^(?:node:)?(?:worker_threads|workerData|parentPort)$"),
    ),
)


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    return sha256_bytes(path.read_bytes())


def clean_text(raw: str, limit: int = 160) -> str:
    return re.sub(r"[\s]+", " ", raw).strip()[:limit]


def node_text(data: bytes, node: Any) -> str:
    return data[node.start_byte : node.end_byte].decode("utf-8", "replace")


def unquote(raw: str) -> str:
    text = raw.strip()
    if len(text) >= 2 and text[0] == text[-1] and text[0] in "'\"`":
        quote = text[0]
        inner = text[1:-1]
        if quote != "`" or "${" not in inner:
            out: list[str] = []
            escaped = False
            for char in inner:
                if escaped:
                    mapping = {
                        "n": "\n",
                        "r": "\r",
                        "t": "\t",
                        "\\": "\\",
                        "'": "'",
                        '"': '"',
                        "`": "`",
                    }
                    out.append(mapping.get(char, char))
                    escaped = False
                elif char == "\\":
                    escaped = True
                else:
                    out.append(char)
            if escaped:
                out.append("\\")
            return "".join(out)
    return text


def property_like(node: Any) -> bool:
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


def binding_like(node: Any) -> bool:
    parent = node.parent
    if parent is None:
        return False
    if parent.type == "variable_declarator":
        name = parent.child_by_field_name("name")
        return name is not None and name.id == node.id
    if parent.type in {
        "function_declaration",
        "function_expression",
        "class_declaration",
        "generator_function_declaration",
        "generator_function",
    }:
        name = parent.child_by_field_name("name")
        return name is not None and name.id == node.id
    return parent.type in {
        "formal_parameters",
        "import_specifier",
        "export_specifier",
        "namespace_import",
    }


def in_type_context(node: Any) -> bool:
    current = node.parent
    while current is not None:
        if current.type.endswith("_type") or current.type in {
            "type_annotation",
            "type_arguments",
            "type_parameters",
            "type_identifier",
            "predefined_type",
            "interface_declaration",
            "type_alias_declaration",
        }:
            return True
        if current.type in {"import_statement", "export_statement"}:
            return False
        current = current.parent
    return False


def string_argument(arguments: Any, data: bytes) -> str | None:
    if arguments is None:
        return None
    named = [
        child for child in arguments.named_children if child.type not in COMMENT_TYPES
    ]
    if len(named) != 1 or named[0].type != "string":
        return None
    return unquote(node_text(data, named[0]))


def classify_boundary_literal(value: str) -> str | None:
    if not value or len(value) > 120 or re.search(r"[\s\"'`\\]", value):
        return None
    for category, pattern in BOUNDARY_PATTERNS:
        if pattern.match(value):
            return category
    return None


def find_require_shims(root: Any, data: bytes) -> tuple[bool, set[str]]:
    defined = False
    aliases: set[str] = set()
    stack = [root]
    while stack:
        node = stack.pop()
        if node.type == "variable_declarator":
            name = node.child_by_field_name("name")
            value = node.child_by_field_name("value")
            if (
                name is not None
                and name.type == "identifier"
                and node_text(data, name) == "require"
                and value is not None
                and value.type in FUNCTION_TYPES
            ):
                defined = True
        if node.type == "call_expression":
            callee = node.child_by_field_name("function")
            if callee is not None and callee.type == "member_expression":
                obj = callee.child_by_field_name("object")
                prop = callee.child_by_field_name("property")
                if (
                    obj is not None
                    and prop is not None
                    and node_text(data, obj) == "require"
                    and node_text(data, prop) == "apply"
                ):
                    owner = node
                    while owner is not None and owner.type != "variable_declarator":
                        owner = owner.parent
                    if owner is not None:
                        name = owner.child_by_field_name("name")
                        if name is not None and name.type == "identifier":
                            aliases.add(node_text(data, name))
                            defined = True
        stack.extend(reversed(node.children))
    return defined, aliases


def empty_extract(parse_status: str, parse_error: str = "") -> dict[str, Any]:
    return {
        "parse_status": parse_status,
        "parse_error": parse_error,
        "tree_returned": False,
        "has_error": False,
        "error_nodes": 0,
        "missing_nodes": 0,
        "nodes_total": 0,
        "named_nodes": 0,
        "errors": [],
        "missing": [],
        "edges": [],
        "globals": {},
        "worker_constructors": 0,
        "worker_api_refs": {},
        "boundary_literals": [],
        "require_shim_defined": False,
        "create_require_calls": 0,
        "eval_calls": 0,
        "function_constructors": 0,
        "process_loading_calls": 0,
        "network_calls": 0,
    }


def extract_ast(data: bytes, suffix: str) -> dict[str, Any]:
    parser_suffix = PARSE_SUFFIX.get(suffix, ".js")
    try:
        tree = oz_parse(data, f"source{parser_suffix}")
    except Exception as error:  # noqa: BLE001 - reported as parse failure
        return {
            **empty_extract(
                "parse_exception", clean_text(f"{type(error).__name__}: {error}")
            ),
            "parser": "ozagia.index.js_bindings.parse",
            "parser_suffix_used": parser_suffix,
        }
    root = tree.root_node
    shim_defined, shim_aliases = find_require_shims(root, data)

    edges: Counter[tuple[str, str | None]] = Counter()
    globals_count: Counter[str] = Counter()
    worker_api: Counter[str] = Counter()
    boundary_literals: Counter[tuple[str, str]] = Counter()
    error_locations: list[dict[str, Any]] = []
    missing_locations: list[dict[str, Any]] = []
    nodes_total = 0
    named_nodes = 0
    error_nodes = 0
    missing_nodes = 0
    worker_constructors = 0
    create_require_calls = 0
    eval_calls = 0
    function_constructors = 0
    process_loading_calls = 0
    network_calls = 0

    stack = [root]
    while stack:
        node = stack.pop()
        kind = node.type
        nodes_total += 1
        if node.is_named:
            named_nodes += 1
        if kind == "ERROR":
            error_nodes += 1
            if len(error_locations) < 64:
                error_locations.append(
                    {
                        "line": int(node.start_point[0]) + 1,
                        "end_line": int(node.end_point[0]) + 1,
                        "parent_type": node.parent.type if node.parent else None,
                        "children_types": [child.type for child in node.children][:12],
                    }
                )
        if node.is_missing:
            missing_nodes += 1
            if len(missing_locations) < 64:
                missing_locations.append(
                    {
                        "line": int(node.start_point[0]) + 1,
                        "node_type": node.type,
                        "parent_type": node.parent.type if node.parent else None,
                    }
                )

        if kind == "import_statement":
            source = node.child_by_field_name("source")
            if source is None:
                source = next(
                    (child for child in node.named_children if child.type == "string"),
                    None,
                )
            if source is not None:
                spec = unquote(node_text(data, source))
                edges[("import", spec)] += 1
            continue
        if kind == "export_statement":
            source = node.child_by_field_name("source")
            if source is not None:
                spec = unquote(node_text(data, source))
                edges[("export", spec)] += 1
                continue
        if kind == "call_expression":
            callee = node.child_by_field_name("function")
            arguments = node.child_by_field_name("arguments")
            if callee is not None and callee.type == "import":
                spec = string_argument(arguments, data)
                if spec is None:
                    edges[("dynamic_import_nonliteral", None)] += 1
                else:
                    edges[("dynamic_import", spec)] += 1
            elif (
                callee is not None
                and callee.type == "identifier"
                and not property_like(callee)
            ):
                name = node_text(data, callee)
                if name == "createRequire":
                    create_require_calls += 1
                elif name == "eval":
                    eval_calls += 1
                elif name == "fetch":
                    network_calls += 1
                elif name == "Function":
                    function_constructors += 1
                if name in ("require", *shim_aliases):
                    spec = string_argument(arguments, data)
                    if name == "require":
                        edge_kind = (
                            "require" if spec is not None else "require_nonliteral"
                        )
                    else:
                        edge_kind = (
                            "require_shim"
                            if spec is not None
                            else "require_shim_nonliteral"
                        )
                    edges[(edge_kind, spec)] += 1
            elif callee is not None and callee.type == "member_expression":
                obj = callee.child_by_field_name("object")
                prop = callee.child_by_field_name("property")
                prop_name = node_text(data, prop) if prop is not None else ""
                if prop_name == "createRequire":
                    create_require_calls += 1
                if (
                    obj is not None
                    and prop is not None
                    and node_text(data, obj) == "process"
                    and prop_name in {"binding", "dlopen"}
                ):
                    process_loading_calls += 1
                if prop_name in {"WebSocket", "EventSource"}:
                    network_calls += 1
        elif kind == "new_expression":
            constructor = node.child_by_field_name("constructor")
            if constructor is not None:
                ctor_text = node_text(data, constructor)
                ctor_prop = ""
                if constructor.type == "member_expression":
                    prop = constructor.child_by_field_name("property")
                    ctor_prop = node_text(data, prop) if prop is not None else ""
                elif constructor.type == "identifier":
                    ctor_prop = ctor_text
                if ctor_prop in {"Worker", "SharedWorker"}:
                    worker_constructors += 1
                elif ctor_prop == "Function":
                    function_constructors += 1
                elif ctor_prop in {"WebSocket", "EventSource"}:
                    network_calls += 1
        elif kind in {"identifier", "property_identifier"}:
            text = node_text(data, node)
            if kind == "property_identifier":
                if text in WORKER_API_NAMES:
                    worker_api[text] += 1
            elif (
                not property_like(node)
                and not binding_like(node)
                and not in_type_context(node)
                and (text in NODE_GLOBALS or text in RUNTIME_GLOBALS)
            ):
                globals_count[text] += 1
        elif kind == "string":
            value = unquote(node_text(data, node))
            category = classify_boundary_literal(value)
            if category is not None:
                boundary_literals[(category, value)] += 1

        if node.child_count:
            stack.extend(reversed(node.children))

    return {
        "parser": "ozagia.index.js_bindings.parse",
        "parser_suffix_used": parser_suffix,
        "parse_status": "ok",
        "parse_error": "",
        "tree_returned": True,
        "has_error": bool(root.has_error),
        "error_nodes": error_nodes,
        "missing_nodes": missing_nodes,
        "nodes_total": nodes_total,
        "named_nodes": named_nodes,
        "errors": error_locations,
        "missing": missing_locations,
        "edges": [
            {"kind": kind, "specifier": spec, "count": count}
            for (kind, spec), count in sorted(
                edges.items(), key=lambda item: (item[0][0], item[0][1] or "")
            )
        ],
        "globals": dict(sorted(globals_count.items())),
        "worker_constructors": worker_constructors,
        "worker_api_refs": dict(sorted(worker_api.items())),
        "boundary_literals": [
            {"category": category, "value": value, "count": count}
            for (category, value), count in sorted(
                boundary_literals.items(), key=lambda item: (item[0][0], item[0][1])
            )
        ],
        "require_shim_defined": bool(shim_defined),
        "create_require_calls": create_require_calls,
        "eval_calls": eval_calls,
        "function_constructors": function_constructors,
        "process_loading_calls": process_loading_calls,
        "network_calls": network_calls,
    }


def extract_file(path: Path, root: Path) -> dict[str, Any]:
    relative = path.relative_to(root).as_posix()
    data = path.read_bytes()
    base = {
        "path": relative,
        "sha256": sha256_bytes(data),
        "bytes": len(data),
        "lines": 0
        if not data
        else data.count(b"\n") + (0 if data.endswith(b"\n") else 1),
        "utf8": True,
    }
    try:
        data.decode("utf-8")
    except UnicodeDecodeError:
        return {
            **base,
            "utf8": False,
            **empty_extract("invalid_utf8", "invalid UTF-8"),
            "parser": "ozagia.index.js_bindings.parse",
            "parser_suffix_used": PARSE_SUFFIX.get(path.suffix.lower(), ".js"),
        }
    return {
        **base,
        **extract_ast(data, path.suffix.lower()),
    }


def discover_js(root: Path) -> list[Path]:
    paths = [
        path
        for path in root.rglob("*")
        if path.is_file() and path.suffix.lower() in JS_SUFFIXES
    ]
    return sorted(paths, key=lambda path: path.relative_to(root).as_posix())


def discover_boundary_assets(root: Path) -> list[dict[str, Any]]:
    assets: list[dict[str, Any]] = []
    for path in root.rglob("*"):
        if not path.is_file():
            continue
        relative = path.relative_to(root).as_posix()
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
        assets.append(
            {
                "path": relative,
                "kind": kind,
                "bytes": path.stat().st_size,
            }
        )
    assets.sort(key=lambda item: item["path"])
    return assets


def discover_package_dirs(root: Path) -> list[str]:
    dirs = {""}
    for path in root.rglob("package.json"):
        if path.is_file():
            dirs.add(path.parent.relative_to(root).as_posix())
    return sorted(dirs)


def tool_manifest_sha256() -> str:
    material = ""
    for relative in (
        "Cargo.toml",
        "Cargo.lock",
        "src/lib.rs",
        "src/main.rs",
        "extract.py",
    ):
        path = HERE / relative
        if path.is_file():
            material += f"{relative}\0{sha256_file(path)}\n"
    return sha256_bytes(material.encode("utf-8"))


def build_input(
    source: Path, binary: Path, elapsed: dict[str, float]
) -> dict[str, Any]:
    root = source.resolve()
    package_json = root / "package.json"
    if not package_json.is_file():
        raise SystemExit(f"package.json not found under source root: {root}")
    package_raw = package_json.read_bytes()
    discovery_start = time.perf_counter()
    paths = discover_js(root)
    boundary_assets = discover_boundary_assets(root)
    package_dirs = discover_package_dirs(root)
    discovery_done = time.perf_counter()
    files = [extract_file(path, root) for path in paths]
    extract_done = time.perf_counter()
    elapsed["discovery_seconds"] = round(discovery_done - discovery_start, 6)
    elapsed["extract_seconds"] = round(extract_done - discovery_done, 6)
    try:
        tree_sitter_version = importlib.metadata.version("tree-sitter")
        ts_version = importlib.metadata.version("tree-sitter-typescript")
    except importlib.metadata.PackageNotFoundError:
        tree_sitter_version = "unknown"
        ts_version = "unknown"
    return {
        "schema_version": 1,
        "source_root": str(root),
        "generated_at": datetime.now(UTC).isoformat(timespec="seconds"),
        "policy": "conservative-placement/1",
        "package_json": {
            "path": "package.json",
            "sha256": sha256_bytes(package_raw),
            "bytes": len(package_raw),
            "text": package_raw.decode("utf-8"),
        },
        "files": files,
        "boundary_assets": boundary_assets,
        "package_dirs": package_dirs,
        "extractor": {
            "name": "ozagia.index.js_bindings.parse (tree-sitter TSX grammar)",
            "python": platform.python_version(),
            "tree_sitter": tree_sitter_version,
            "tree_sitter_typescript": ts_version,
            "suffix_fallback": {".mjs": ".js", ".cjs": ".js"},
            "extractor_sha256": sha256_file(Path(__file__).resolve()),
            "rust_binary_sha256": sha256_file(binary),
            "tool_sources_manifest_sha256": tool_manifest_sha256(),
        },
        "timing": elapsed,
    }


def run(source: Path, output: Path, binary: Path) -> dict[str, Any]:
    started = time.perf_counter()
    elapsed: dict[str, float] = {}
    input_doc = build_input(source, binary, elapsed)
    payload = json.dumps(input_doc, separators=(",", ":"), ensure_ascii=False).encode(
        "utf-8"
    )
    rust_start = time.perf_counter()
    process = subprocess.run(
        [str(binary)], input=payload, capture_output=True, check=False
    )
    rust_wall = time.perf_counter() - rust_start
    if process.returncode != 0:
        stderr = process.stderr.decode("utf-8", errors="replace").strip()
        raise SystemExit(
            f"Rust graph aggregation failed ({process.returncode}): {stderr[:1600]}"
        )
    try:
        report = json.loads(process.stdout)
    except json.JSONDecodeError as error:
        raise SystemExit(
            f"Rust graph aggregation returned invalid JSON: {error}"
        ) from error
    report.setdefault("timing", {})
    report["timing"]["rust_wall_seconds"] = round(rust_wall, 6)
    report["timing"]["total_before_write_seconds"] = round(
        time.perf_counter() - started, 6
    )
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(
        json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )
    return report


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, default=DEFAULT_SOURCE)
    parser.add_argument("--output", type=Path, default=HERE / "report.json")
    parser.add_argument("--binary", type=Path, default=DEFAULT_BINARY)
    args = parser.parse_args()
    if not args.source.is_dir():
        raise SystemExit(f"source package directory not found: {args.source}")
    if not args.binary.is_file():
        raise SystemExit(
            f"Rust binary not found: {args.binary}. Build first: "
            f"cargo build --release --offline --manifest-path {HERE / 'Cargo.toml'}"
        )
    report = run(args.source, args.output, args.binary)
    print(
        json.dumps(
            {
                "report": str(args.output),
                "files": len(report.get("files", [])),
                "entries": len(report.get("entries", [])),
                "eligible_files": sum(
                    1
                    for item in report.get("files", [])
                    if item.get("eligibility", {}).get("eligible")
                ),
                "eligible_entries": sum(
                    1 for item in report.get("entries", []) if item.get("eligible")
                ),
                "seconds": report.get("timing", {}).get("total_before_write_seconds"),
            },
            indent=2,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
