#!/usr/bin/env python3
"""Extract syntax facts for Claude Code hook module dependency graphs.

Run with the Ozagia virtual environment interpreter:

    ozagia/.venv/bin/python extract.py

Python is used for filesystem discovery and bounded Ozagia tree-sitter
extraction only.  It sends module specifiers, effect markers, function-region
fingerprints and file hashes to the Rust binary over stdin.  Rust discovers
entries from hooks.json, resolves runtime imports/exports (including .js to TS,
directory indexes, TSX and cycles), selects closures, decides eligibility,
groups shared immutable exact regions and emits report.json.  The upstream
checkout is opened read-only; no source text is written into the report.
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
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

try:
    from ozagia.index.js_bindings import parse as oz_parse
except Exception as error:  # pragma: no cover - depends on interpreter
    raise SystemExit(
        "run with ozagia/.venv/bin/python so Ozagia's tree-sitter TS/TSX "
        f"parser is available: {error}"
    ) from error

HERE = Path(__file__).resolve().parent
DEFAULT_SOURCE = Path("/tmp/opencode/claude-code-bench")
DEFAULT_BINARY = HERE / "target" / "release" / "claude_bench_acquire_graph"
POLICY_MODS = ["hipaa-default", "privacy", "sec-default"]
KNOWN_PUBLIC_MODS = ["agents-md", "diff", "easel", "telemetry"]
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
TYPE_CONTEXT_TYPES = frozenset(
    {
        "type_annotation",
        "type_arguments",
        "type_parameters",
        "type_parameter",
        "type_identifier",
        "predefined_type",
        "type_query",
        "type_predicate",
        "type_alias_declaration",
        "interface_declaration",
        "interface_body",
        "constraint",
        "method_signature",
        "property_signature",
        "call_signature",
        "construct_signature",
        "index_signature",
        "literal_type",
        "union_type",
        "intersection_type",
        "generic_type",
        "object_type",
        "array_type",
        "tuple_type",
        "function_type",
        "conditional_type",
        "mapped_type",
        "template_literal_type",
        "named_tuple_member",
        "nullable_type",
        "parenthesized_type",
        "rest_type",
        "this_type",
        "infer_type",
        "asserts",
    }
)
MAX_FILE_BYTES = 1_048_576
IMPORT_RE = re.compile(
    r"(?m)^[ \t]*(import|export)\b([^\n;]*?)(?:\bfrom\s*)?(['\"])([^'\"]+)\3"
)
DYNAMIC_IMPORT_RE = re.compile(r"\bimport\s*\(\s*(['\"])([^'\"]+)\1\s*\)")
REQUIRE_RE = re.compile(r"\brequire\s*\(\s*(['\"])([^'\"]+)\1\s*\)")


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    return sha256_bytes(path.read_bytes())


def unquote(raw: str) -> str:
    text = raw.strip()
    if len(text) >= 2 and text[0] == text[-1] and text[0] in "'\"":
        quote = text[0]
        inner = text[1:-1]
    elif len(text) >= 2 and text[0] == "`" and text[-1] == "`":
        quote = "`"
        inner = text[1:-1]
    else:
        return text
    out = []
    escaped = False
    for char in inner:
        if escaped:
            mapping = {"n": "\n", "r": "\r", "t": "\t", "\\": "\\", "'": "'", '"': quote}
            out.append(mapping.get(char, char))
            escaped = False
        elif char == "\\":
            escaped = True
        else:
            out.append(char)
    if escaped:
        out.append("\\")
    return "".join(out)


def node_text(data: bytes, node: Any) -> str:
    return data[node.start_byte : node.end_byte].decode("utf-8")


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


def in_type_context(node: Any) -> bool:
    current = node.parent
    while current is not None:
        if current.type in TYPE_CONTEXT_TYPES:
            return True
        if current.type in {"import_statement", "export_statement"}:
            return False
        current = current.parent
    return False


def import_runtime(node: Any) -> bool:
    for child in node.children:
        if child.type == "type":
            return False
    clause = next((child for child in node.children if child.type == "import_clause"), None)
    if clause is None:
        return True
    for child in clause.children:
        if child.type == "namespace_import":
            return True
        if child.type == "identifier":
            return True
        if child.type == "named_imports":
            specs = [item for item in child.children if item.type == "import_specifier"]
            if not specs:
                return True
            for spec in specs:
                if not any(part.type == "type" for part in spec.children):
                    return True
            return False
    return True


def export_runtime(node: Any) -> bool:
    for child in node.children:
        if child.type == "type":
            return False
    clause = next(
        (child for child in node.children if child.type in {"export_clause", "namespace_export"}),
        None,
    )
    if clause is None:
        return True
    if clause.type == "namespace_export":
        return True
    specs = [item for item in clause.children if item.type == "export_specifier"]
    if not specs:
        return True
    return any(not any(part.type == "type" for part in spec.children) for spec in specs)


def export_form(node: Any) -> str:
    for child in node.children:
        if child.type == "namespace_export":
            return "namespace"
        if child.type == "*":
            return "star"
        if child.type == "export_clause":
            return "named"
    return "other"


def clean_name(raw: str) -> str:
    text = " ".join(raw.split())
    if not text:
        return "<anonymous>"
    if len(text) > 80:
        return text[:77] + "..."
    return text


def region_name(node: Any, data: bytes) -> str:
    name = node.child_by_field_name("name")
    if name is not None:
        raw = node_text(data, name)
        if name.type in {"identifier", "property_identifier", "type_identifier"}:
            return clean_name(raw)
        return "<anonymous>"
    parent = node.parent
    if parent is not None:
        if parent.type == "variable_declarator":
            target = parent.child_by_field_name("name")
            if target is not None:
                raw = node_text(data, target)
                if target.type == "identifier":
                    return clean_name(raw)
                if len(" ".join(raw.split())) <= 40:
                    return clean_name(raw)
        elif parent.type == "pair":
            key = parent.child_by_field_name("key") or parent.child_by_field_name("name")
            if key is not None:
                raw = node_text(data, key)
                if key.type in {"identifier", "property_identifier", "string"}:
                    return clean_name(raw)
        elif parent.type == "assignment_expression":
            left = parent.child_by_field_name("left")
            if left is not None and left.type in {"identifier", "member_expression"}:
                raw = node_text(data, left)
                if len(raw) <= 80:
                    return clean_name(raw)
    return "<anonymous>"


def extract_region(node: Any, data: bytes, rel_path: str) -> dict[str, Any]:
    start = int(node.start_byte)
    end = int(node.end_byte)
    chunk = data[start:end]
    start_line = int(node.start_point[0]) + 1
    end_line = int(node.end_point[0]) + 1
    return {
        "path": rel_path,
        "kind": node.type,
        "name": region_name(node, data),
        "start_line": start_line,
        "end_line": end_line,
        "start_byte": start,
        "end_byte": end,
        "bytes": len(chunk),
        "sha256": sha256_bytes(chunk),
    }


def string_argument(arguments: Any, data: bytes) -> str | None:
    if arguments is None:
        return None
    named = [child for child in arguments.named_children if child.type not in COMMENT_TYPES]
    if len(named) != 1 or named[0].type != "string":
        return None
    return unquote(node_text(data, named[0]))


def extract_ast(data: bytes, rel_path: str) -> dict[str, Any]:
    tree = oz_parse(data, Path(rel_path).name)
    root = tree.root_node
    if root.has_error:
        return extract_text_fallback(data, rel_path, root)
    imports: list[dict[str, Any]] = []
    exports: list[dict[str, Any]] = []
    effects: set[str] = set()
    regions: list[dict[str, Any]] = []
    type_only_edges = 0

    stack = [root]
    while stack:
        node = stack.pop()
        kind = node.type
        if kind in COMMENT_TYPES:
            continue
        if kind == "import_statement":
            source = node.child_by_field_name("source")
            if source is not None:
                spec = unquote(node_text(data, source))
                line = int(source.start_point[0]) + 1
                if import_runtime(node):
                    imports.append(
                        {"specifier": spec, "kind": "import", "line": line, "form": "static"}
                    )
                else:
                    type_only_edges += 1
            # Import clauses never contain runtime calls or regions.
            continue
        if kind == "export_statement":
            source = node.child_by_field_name("source")
            if source is not None:
                spec = unquote(node_text(data, source))
                line = int(source.start_point[0]) + 1
                if export_runtime(node):
                    exports.append(
                        {
                            "specifier": spec,
                            "kind": "export",
                            "line": line,
                            "form": export_form(node),
                        }
                    )
                else:
                    type_only_edges += 1
                continue
        if kind == "call_expression":
            callee = node.child_by_field_name("function")
            if callee is None:
                callee = next((c for c in node.children if c.type in {"import", "identifier", "member_expression"}), None)
            arguments = node.child_by_field_name("arguments")
            if callee is not None and callee.type == "import":
                effects.add("dynamic_import")
                spec = string_argument(arguments, data)
                if spec is None:
                    effects.add("dynamic_import_nonliteral")
                else:
                    imports.append(
                        {
                            "specifier": spec,
                            "kind": "dynamic_import",
                            "line": int(callee.start_point[0]) + 1,
                            "form": "dynamic",
                        }
                    )
            elif (
                callee is not None
                and callee.type == "identifier"
                and not property_like(callee)
                and node_text(data, callee) == "require"
            ):
                effects.add("require_call")
                spec = string_argument(arguments, data)
                if spec is None:
                    effects.add("require_nonliteral")
                else:
                    imports.append(
                        {
                            "specifier": spec,
                            "kind": "require",
                            "line": int(callee.start_point[0]) + 1,
                            "form": "require",
                        }
                    )
            elif (
                callee is not None
                and callee.type == "identifier"
                and not property_like(callee)
            ):
                name = node_text(data, callee)
                if name == "eval":
                    effects.add("eval_call")
                elif name == "Function":
                    effects.add("function_constructor")
                elif name == "fetch":
                    effects.add("network_call")
                elif name == "Worker":
                    effects.add("worker_global")
        elif kind == "new_expression":
            constructor = node.child_by_field_name("constructor")
            if constructor is None:
                constructor = next(
                    (c for c in node.named_children if c.type in {"identifier", "member_expression"}),
                    None,
                )
            if constructor is not None and constructor.type == "identifier":
                name = node_text(data, constructor)
                if name == "Function":
                    effects.add("function_constructor")
                elif name == "Worker":
                    effects.add("worker_global")
                elif name in {"WebSocket", "EventSource"}:
                    effects.add("network_global")
        elif kind == "identifier":
            if property_like(node) or in_type_context(node):
                pass
            else:
                name = node_text(data, node)
                if name == "process":
                    effects.add("process_global")
                elif name == "WebAssembly":
                    effects.add("wasm_global")
                elif name in {"Deno", "Bun"}:
                    effects.add("runtime_global")
                elif name in {"XMLHttpRequest"}:
                    effects.add("network_global")
        if kind in FUNCTION_TYPES:
            body = node.child_by_field_name("body")
            if body is not None:
                regions.append(extract_region(node, data, rel_path))
        stack.extend(reversed(node.children))

    return {
        "parser": "ozagia-tree-sitter",
        "parser_detail": "ozagia.index.js_bindings.parse (tree-sitter-typescript TSX grammar)",
        "imports": imports,
        "exports": exports,
        "effects": sorted(effects),
        "regions": regions,
        "type_only_edges": type_only_edges,
    }


def extract_text_fallback(data: bytes, rel_path: str, root: Any) -> dict[str, Any]:
    """Conservative fallback for Ozagia grammar gaps (notably export type *)."""
    text = data.decode("utf-8")
    imports: list[dict[str, Any]] = []
    exports: list[dict[str, Any]] = []
    effects: set[str] = set()
    for match in IMPORT_RE.finditer(text):
        keyword, middle, _, spec = match.groups()
        line = text.count("\n", 0, match.start()) + 1
        stripped = middle.strip()
        if keyword == "import":
            if re.match(r"type\b", stripped):
                continue
            if "from" not in match.group(0) and stripped and not stripped.startswith(("{", "*")):
                # Local declaration named import (never matches a module edge).
                continue
            imports.append(
                {"specifier": spec, "kind": "import", "line": line, "form": "static"}
            )
        else:
            if re.match(r"type\b", stripped):
                continue
            if "from" not in match.group(0):
                continue
            form = "namespace" if stripped.startswith("* as") else ("star" if stripped.startswith("*") else "named")
            exports.append(
                {"specifier": spec, "kind": "export", "line": line, "form": form}
            )
    for match in DYNAMIC_IMPORT_RE.finditer(text):
        effects.add("dynamic_import")
        imports.append(
            {
                "specifier": match.group(2),
                "kind": "dynamic_import",
                "line": text.count("\n", 0, match.start()) + 1,
                "form": "dynamic",
            }
        )
    for match in REQUIRE_RE.finditer(text):
        effects.add("require_call")
        imports.append(
            {
                "specifier": match.group(2),
                "kind": "require",
                "line": text.count("\n", 0, match.start()) + 1,
                "form": "require",
            }
        )
    if re.search(r"\beval\s*\(", text):
        effects.add("eval_call")
    return {
        "parser": "text-fallback",
        "parser_detail": (
            "tree-sitter parse error; conservative line/regex extraction for "
            "grammar-gap export type * and tuple aliases"
        ),
        "imports": imports,
        "exports": exports,
        "effects": sorted(effects),
        "regions": [],
        "type_only_edges": 0,
        "tree_sitter_error": True,
    }


def extract_file(path: Path, root: Path) -> dict[str, Any]:
    relative = path.relative_to(root).as_posix()
    mod_name = relative.split("/")[1] if relative.startswith("mods/") else relative.split("/")[0]
    data = path.read_bytes()
    base = {
        "path": relative,
        "mod": mod_name,
        "sha256": sha256_bytes(data),
        "bytes": len(data),
        "lines": 0 if not data else data.count(b"\n") + (0 if data.endswith(b"\n") else 1),
        "utf8": True,
    }
    try:
        data.decode("utf-8")
    except UnicodeDecodeError:
        return {
            **base,
            "utf8": False,
            "parser": "unparsed",
            "parser_detail": "invalid UTF-8",
            "imports": [],
            "exports": [],
            "effects": ["invalid_utf8"],
            "regions": [],
            "type_only_edges": 0,
        }
    extracted = extract_ast(data, relative)
    return {**base, **extracted}


def discover(root: Path) -> tuple[list[dict[str, Any]], list[Path]]:
    mods_root = root / "mods"
    mods: list[dict[str, Any]] = []
    files: set[Path] = set()
    for mod_dir in sorted(mods_root.iterdir()) if mods_root.is_dir() else []:
        if not mod_dir.is_dir():
            continue
        hooks = mod_dir / "hooks"
        if not hooks.is_dir():
            continue
        for pattern in ("**/*.ts", "**/*.tsx"):
            for path in hooks.glob(pattern):
                if path.is_file():
                    files.add(path)
        hooks_json = hooks / "hooks.json"
        if hooks_json.is_file():
            raw = hooks_json.read_bytes()
            try:
                text = raw.decode("utf-8")
            except UnicodeDecodeError:
                text = ""
            mods.append(
                {
                    "mod": mod_dir.name,
                    "hooks_json_path": hooks_json.relative_to(root).as_posix(),
                    "hooks_json_sha256": sha256_bytes(raw),
                    "hooks_json_text": text,
                }
            )
    return mods, sorted(files, key=lambda p: p.relative_to(root).as_posix())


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


def build_input(source: Path, binary: Path, elapsed: dict[str, float]) -> dict[str, Any]:
    root = source.resolve()
    mods, paths = discover(root)
    discovery_done = time.perf_counter()
    extract_start = discovery_done
    files = []
    for path in paths:
        files.append(extract_file(path, root))
    extract_done = time.perf_counter()
    elapsed["discovery_seconds"] = round(discovery_done - start_clock, 6)
    elapsed["extract_seconds"] = round(extract_done - extract_start, 6)
    try:
        tree_sitter_version = importlib.metadata.version("tree-sitter")
        ts_version = importlib.metadata.version("tree-sitter-typescript")
    except importlib.metadata.PackageNotFoundError:
        tree_sitter_version = "unknown"
        ts_version = "unknown"
    return {
        "schema_version": 1,
        "source_root": str(root),
        "mods_root": str(root / "mods"),
        "generated_at": datetime.now(UTC).isoformat(timespec="seconds"),
        "policy_mods": POLICY_MODS,
        "known_public_mods": KNOWN_PUBLIC_MODS,
        "mods": mods,
        "files": files,
        "extractor": {
            "name": "ozagia.index.js_bindings.parse (tree-sitter TSX grammar)",
            "python": platform.python_version(),
            "tree_sitter": tree_sitter_version,
            "tree_sitter_typescript": ts_version,
            "extractor_sha256": sha256_file(Path(__file__).resolve()),
            "rust_binary_sha256": sha256_file(binary),
            "tool_sources_manifest_sha256": tool_manifest_sha256(),
        },
        "timing": elapsed,
    }


def run(source: Path, output: Path, binary: Path) -> dict[str, Any]:
    global start_clock
    start_clock = time.perf_counter()
    elapsed: dict[str, float] = {}
    input_doc = build_input(source, binary, elapsed)
    payload = json.dumps(input_doc, separators=(",", ":"), ensure_ascii=False).encode("utf-8")
    rust_start = time.perf_counter()
    process = subprocess.run([str(binary)], input=payload, capture_output=True, check=False)
    rust_wall = time.perf_counter() - rust_start
    if process.returncode != 0:
        stderr = process.stderr.decode("utf-8", errors="replace").strip()
        raise SystemExit(f"Rust graph resolution failed ({process.returncode}): {stderr[:1600]}")
    try:
        report = json.loads(process.stdout)
    except json.JSONDecodeError as error:
        raise SystemExit(f"Rust graph resolution returned invalid JSON: {error}") from error
    report.setdefault("timing", {})["rust_wall_seconds"] = round(rust_wall, 6)
    report["timing"]["total_before_write_seconds"] = round(time.perf_counter() - start_clock, 6)
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    return report


start_clock = 0.0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, default=DEFAULT_SOURCE)
    parser.add_argument("--output", type=Path, default=HERE / "report.json")
    parser.add_argument("--binary", type=Path, default=DEFAULT_BINARY)
    args = parser.parse_args()
    if not (args.source / "mods").is_dir():
        raise SystemExit(f"mods directory not found under source root: {args.source}")
    if not args.binary.is_file():
        raise SystemExit(
            f"Rust binary not found: {args.binary}. Build first: "
            f"cargo build --release --offline --manifest-path {HERE / 'Cargo.toml'}"
        )
    report = run(args.source, args.output, args.binary)
    summary = {
        "report": str(args.output),
        "entries": len(report.get("entries", [])),
        "eligible_entries": sum(1 for e in report.get("entries", []) if e.get("eligible")),
        "files": len(report.get("files", [])),
        "shared_regions": len(report.get("shared_regions", [])),
        "cycles": len(report.get("cycles", [])),
        "seconds": report.get("timing", {}).get("total_before_write_seconds"),
    }
    print(json.dumps(summary, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
