#!/usr/bin/env python3
"""Offline Ozagia extraction and Rust graph-record generation for 1.0.63.

Run with Ozagia's virtual-environment interpreter, for example from the ozma
checkout root:

    ozagia/.venv/bin/python \
      ozma/scripts/intent_pilot/js_runner/conversation/profile/extract.py

The script reads the pinned, unchanged ``@github/copilot@1.0.63`` package
read-only: ``index.js``, sibling ``app.js``, alternate entry
``npm-loader.js``, ``package.json`` and the Linux x64
``prebuilds/linux-x64/runtime.node`` prebuild loaded by the application.
Both analyzed JavaScript entries are parsed with
``ozagia.index.js_bindings.parse``
(tree-sitter TSX grammar), and only bounded syntax facts are retained: hashes,
sizes, path/node:path import bindings, basename/dirname-relevant call-site line
numbers/classes and explicit limits.

Only import/call subtrees that are completely error-free (no ERROR or missing
node in the node or any ancestor) contribute evidence.  The whole-file flag is
recorded explicitly because the pinned minified files contain parser ERROR
nodes.  No source text, snippets or third-party code are sent to Rust or
written to the graph record.

The Python script pipes facts to the standalone Rust ``ozma-chat-graph``
binary, which validates pins/formulas and emits the compact JSON graph record.
The ``ozma-chat-run`` selector embeds that record at compile time and requires
clean path-bound evidence for both basename and dirname in both entries under
the joint ``posix-path-v1`` policy.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import subprocess
import sys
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
DEFAULT_PACKAGE = Path(
    "/tmp/opencode/ozma-js-newer/node_modules/@github/copilot"
)
DEFAULT_ENTRY = DEFAULT_PACKAGE / "index.js"
DEFAULT_BUILDER = HERE / "target" / "release" / "ozma-chat-graph"
DEFAULT_OUTPUT = HERE / "graph.json"

PINNED_NAME = "@github/copilot"
PINNED_VERSION = "1.0.63"
PINNED_ENTRY_SHA256 = (
    "b2904b2bf518a96c1bd2222b1419fbee0214820534db430c8dac48849baa934d"
)
PINNED_ENTRY_BYTES = 16_030
PINNED_APP_SHA256 = (
    "4e546b0f9bd7fefaf70613fa6ab6fa970bef0690694a0e6d7a80791b8a0abc03"
)
PINNED_APP_BYTES = 9_904_363
PINNED_LOADER_SHA256 = (
    "75608f8c286d520a1bec7296bcfbf3e19bc65a65d4ee75744ef0fc28325e479b"
)
PINNED_LOADER_BYTES = 1_310
PINNED_PACKAGE_SHA256 = (
    "0891333133e93d0f81dead37b6d07ae9117c13bbdcc3670478e2e9c325d4e661"
)
PINNED_PACKAGE_BYTES = 2_271
PINNED_RUNTIME_PATH = "prebuilds/linux-x64/runtime.node"
PINNED_RUNTIME_SHA256 = (
    "ac6f36a82c72c552a2927b1b06c6b297ccdf6072d52b879ab365e6090f523150"
)
PINNED_RUNTIME_BYTES = 37_386_920

ENTRY_SPECS = (
    ("index.js", PINNED_ENTRY_SHA256, PINNED_ENTRY_BYTES),
    ("app.js", PINNED_APP_SHA256, PINNED_APP_BYTES),
)
PATH_SPECIFIERS = {"path", "node:path"}
PATH_FUNCTION_IMPORTS = {"basename", "dirname"}
QUALIFYING_OPERATIONS = ("basename", "dirname")
PATH_RELEVANT_IMPORTS = {"basename", "dirname", "posix", "win32"}
COMMENT_TYPES = frozenset({"comment", "html_comment", "hash_bang_line"})


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_path(path: Path) -> tuple[str, int]:
    digest = hashlib.sha256()
    total = 0
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
            total += len(chunk)
    return digest.hexdigest(), total


def unquote(raw: str) -> str:
    text = raw.strip()
    if len(text) >= 2 and text[0] == text[-1] and text[0] in "'\"`":
        inner = text[1:-1]
        if text[0] != "`" or "${" not in inner:
            return inner
    return text


def node_text(data: bytes, node: Any) -> str:
    return data[node.start_byte : node.end_byte].decode("utf-8", "replace")


def is_clean_subtree(node: Any) -> bool:
    """True only when node and every descendant/ancestor subtree is clean."""
    if node is None or node.has_error or node.is_missing:
        return False
    current = node
    while current is not None:
        if current.type == "ERROR" or current.is_missing:
            return False
        current = current.parent
    return True


def import_source(node: Any, data: bytes) -> str | None:
    source = node.child_by_field_name("source")
    if source is None:
        source = next(
            (child for child in node.named_children if child.type == "string"),
            None,
        )
    if source is None:
        return None
    return unquote(node_text(data, source))


def import_bindings(
    node: Any, data: bytes, line: int, specifier: str
) -> list[dict[str, Any]]:
    bindings: list[dict[str, Any]] = []

    def walk_clause(clause: Any) -> None:
        for child in clause.named_children:
            if child.type == "identifier":
                bindings.append(
                    {
                        "line": line,
                        "specifier": specifier,
                        "kind": "default",
                        "local": node_text(data, child),
                    }
                )
            elif child.type == "namespace_import":
                identifiers = [
                    item for item in child.named_children if item.type == "identifier"
                ]
                if identifiers:
                    bindings.append(
                        {
                            "line": line,
                            "specifier": specifier,
                            "kind": "namespace",
                            "local": node_text(data, identifiers[-1]),
                        }
                    )
            elif child.type == "named_imports":
                for spec in child.named_children:
                    if spec.type != "import_specifier":
                        continue
                    identifiers = [
                        item for item in spec.named_children if item.type == "identifier"
                    ]
                    if not identifiers:
                        continue
                    imported = node_text(data, identifiers[0])
                    local = node_text(data, identifiers[-1])
                    if imported in PATH_RELEVANT_IMPORTS:
                        bindings.append(
                            {
                                "line": line,
                                "specifier": specifier,
                                "kind": "named",
                                "imported": imported,
                                "local": local,
                            }
                        )

    for child in node.named_children:
        if child.type == "import_clause":
            walk_clause(child)
    return bindings


def argument_count(arguments: Any) -> int:
    if arguments is None:
        return 0
    return sum(
        1 for child in arguments.named_children if child.type not in COMMENT_TYPES
    )


def extract_entry(path: Path, expected_sha: str, expected_bytes: int) -> dict[str, Any]:
    if not path.is_file():
        raise SystemExit(f"pinned entry not found: {path}")
    data = path.read_bytes()
    digest = sha256_bytes(data)
    if digest != expected_sha:
        raise SystemExit(
            f"{path.name} SHA-256 does not match the reviewed 1.0.63 profile pin"
        )
    if len(data) != expected_bytes:
        raise SystemExit(
            f"{path.name} byte length does not match the reviewed 1.0.63 profile pin"
        )

    try:
        tree = oz_parse(data, "source.js")
    except Exception as error:  # noqa: BLE001 - extraction failure is fatal
        raise SystemExit(
            f"Ozagia js_bindings.parse failed for {path.name}: {type(error).__name__}"
        ) from error
    root = tree.root_node
    if root is None:
        raise SystemExit(f"Ozagia parser returned no root node for {path.name}")

    nodes_total = 0
    named_nodes = 0
    error_nodes = 0
    missing_nodes = 0
    import_counts = {"path": 0, "node:path": 0}
    clean_imports = 0
    unclean_imports = 0
    bindings: list[dict[str, Any]] = []
    path_bindings: dict[str, list[dict[str, Any]]] = {}

    # Pass 1: whole-file parse metadata and clean path/node:path imports.
    stack = [root]
    while stack:
        node = stack.pop()
        nodes_total += 1
        if node.is_named:
            named_nodes += 1
        if node.type == "ERROR":
            error_nodes += 1
        if node.is_missing:
            missing_nodes += 1

        if node.type == "import_statement":
            specifier = import_source(node, data)
            if specifier in PATH_SPECIFIERS:
                import_counts[specifier] += 1
                if is_clean_subtree(node):
                    clean_imports += 1
                    line = int(node.start_point[0]) + 1
                    for binding in import_bindings(node, data, line, specifier):
                        bindings.append(binding)
                        path_bindings.setdefault(binding["local"], []).append(binding)
                else:
                    unclean_imports += 1

        if node.child_count:
            stack.extend(reversed(node.children))

    path_bound: dict[str, list[dict[str, Any]]] = {
        operation: [] for operation in QUALIFYING_OPERATIONS
    }
    unresolved: dict[str, list[dict[str, Any]]] = {
        operation: [] for operation in QUALIFYING_OPERATIONS
    }
    clean_calls = 0
    unclean_calls = 0

    def call_operation(function: Any) -> str | None:
        if function is None:
            return None
        if function.type == "identifier":
            local = node_text(data, function)
            for item in path_bindings.get(local, []):
                if item["kind"] == "named" and item.get("imported") in PATH_FUNCTION_IMPORTS:
                    return str(item["imported"])
            return None
        if function.type == "member_expression":
            prop = function.child_by_field_name("property")
            if prop is not None:
                name = node_text(data, prop)
                if name in PATH_FUNCTION_IMPORTS:
                    return name
        return None

    # Pass 2: only clean call-expression subtrees contribute call evidence.
    stack = [root]
    while stack:
        node = stack.pop()
        if node.type == "call_expression":
            function = node.child_by_field_name("function")
            arguments = node.child_by_field_name("arguments")
            operation = call_operation(function)
            if operation is not None:
                if not is_clean_subtree(node):
                    unclean_calls += 1
                else:
                    clean_calls += 1
                    line = int(node.start_point[0]) + 1
                    argc = argument_count(arguments)
                    matched = False
                    if function.type == "identifier":
                        local = node_text(data, function)
                        for binding in path_bindings.get(local, []):
                            if (
                                binding["kind"] == "named"
                                and binding.get("imported") == operation
                            ):
                                matched = True
                                path_bound[operation].append(
                                    {
                                        "line": line,
                                        "kind": "direct_alias",
                                        "specifier": binding["specifier"],
                                        "import_line": binding["line"],
                                        "arg_count": argc,
                                    }
                                )
                    elif function.type == "member_expression":
                        obj = function.child_by_field_name("object")
                        if obj is not None:
                            parts = node_text(data, obj).split(".")
                            base = parts[0]
                            for binding in path_bindings.get(base, []):
                                if (
                                    binding["kind"] in ("default", "namespace")
                                    and len(parts) == 1
                                ):
                                    matched = True
                                    path_bound[operation].append(
                                        {
                                            "line": line,
                                            "kind": "default_or_namespace_member",
                                            "specifier": binding["specifier"],
                                            "import_line": binding["line"],
                                            "arg_count": argc,
                                        }
                                    )
                                    break
                                if (
                                    binding["kind"] in ("default", "namespace")
                                    and len(parts) == 2
                                    and parts[1] in ("posix", "win32")
                                ) or (
                                    binding["kind"] == "named"
                                    and binding.get("imported") in ("posix", "win32")
                                    and len(parts) == 1
                                ):
                                    matched = True
                                    path_bound[operation].append(
                                        {
                                            "line": line,
                                            "kind": "posix_or_win32_member",
                                            "specifier": binding["specifier"],
                                            "import_line": binding["line"],
                                            "arg_count": argc,
                                        }
                                    )
                                    break
                    if not matched:
                        # Receiver is not an explicit path/node:path import
                        # binding (for example a bundled CommonJS wrapper).
                        # Record syntax only; do not attribute it to path.
                        unresolved[operation].append({"line": line, "arg_count": argc})
        if node.child_count:
            stack.extend(reversed(node.children))

    operation_facts: dict[str, Any] = {}
    for operation in QUALIFYING_OPERATIONS:
        sites = path_bound[operation]
        by_kind = {
            "direct_alias": sum(1 for site in sites if site["kind"] == "direct_alias"),
            "default_or_namespace_member": sum(
                1 for site in sites if site["kind"] == "default_or_namespace_member"
            ),
            "posix_or_win32_member": sum(
                1 for site in sites if site["kind"] == "posix_or_win32_member"
            ),
        }
        if len(sites) != sum(by_kind.values()):
            raise SystemExit(f"internal error: {operation} call class mismatch")
        operation_facts[operation] = {
            "total": len(sites) + len(unresolved[operation]),
            "path_bound": {
                "total": len(sites),
                "direct_alias": by_kind["direct_alias"],
                "default_or_namespace_member": by_kind[
                    "default_or_namespace_member"
                ],
                "posix_or_win32_member": by_kind["posix_or_win32_member"],
                "sites": sites,
            },
            "unresolved_member": {
                "total": len(unresolved[operation]),
                "sites": unresolved[operation],
            },
        }
        if operation_facts[operation]["total"] != len(sites) + len(unresolved[operation]):
            raise SystemExit(f"internal error: {operation} total mismatch")

    return {
        "path": path.name,
        "sha256": digest,
        "bytes": len(data),
        "parse": {
            "extractor": "ozagia.index.js_bindings.parse",
            "suffix_used": ".js",
            "has_error": bool(root.has_error),
            "error_nodes": error_nodes,
            "missing_nodes": missing_nodes,
            "nodes_total": nodes_total,
            "named_nodes": named_nodes,
            "whole_file_eligible": False,
            "clean_evidence_only": True,
        },
        "imports": {
            "total": import_counts["path"] + import_counts["node:path"],
            "path": import_counts["path"],
            "node:path": import_counts["node:path"],
            "clean_total": clean_imports,
            "unclean_excluded": unclean_imports,
            "path_bindings": bindings,
        },
        "calls": {
            "total": clean_calls + unclean_calls,
            "clean_total": clean_calls,
            "unclean_excluded": unclean_calls,
            "error_free_only": True,
            "required_operations": list(QUALIFYING_OPERATIONS),
            "operations": operation_facts,
        },
    }


def extract_facts(entry: Path) -> dict[str, Any]:
    package_dir = entry.parent
    package_path = package_dir / "package.json"
    try:
        package_bytes = package_path.read_bytes()
    except Exception as error:
        raise SystemExit(f"cannot read package.json beside entry: {error}") from error
    package_sha = sha256_bytes(package_bytes)
    if package_sha != PINNED_PACKAGE_SHA256 or len(package_bytes) != PINNED_PACKAGE_BYTES:
        raise SystemExit(
            "package.json SHA-256 or size does not match the reviewed 1.0.63 profile pin"
        )
    try:
        package = json.loads(package_bytes.decode("utf-8"))
    except Exception as error:
        raise SystemExit(f"cannot parse package.json beside entry: {error}") from error
    if package.get("name") != PINNED_NAME or package.get("version") != PINNED_VERSION:
        raise SystemExit(
            "source package does not match the reviewed 1.0.63 profile pin: "
            f"{package.get('name')}@{package.get('version')}"
        )

    loader_path = package_dir / "npm-loader.js"
    if not loader_path.is_file():
        raise SystemExit(f"pinned alternate entry not found: {loader_path}")
    loader_bytes_raw = loader_path.read_bytes()
    loader_sha = sha256_bytes(loader_bytes_raw)
    if (
        loader_sha != PINNED_LOADER_SHA256
        or len(loader_bytes_raw) != PINNED_LOADER_BYTES
    ):
        raise SystemExit(
            "npm-loader.js SHA-256 or size does not match the reviewed 1.0.63 profile pin"
        )

    runtime_path = package_dir / PINNED_RUNTIME_PATH
    if not runtime_path.is_file():
        raise SystemExit(f"pinned runtime.node asset not found: {runtime_path}")
    runtime_sha, runtime_bytes = sha256_path(runtime_path)
    if (
        runtime_sha != PINNED_RUNTIME_SHA256
        or runtime_bytes != PINNED_RUNTIME_BYTES
    ):
        raise SystemExit(
            "runtime.node SHA-256 or size does not match the reviewed 1.0.63 profile pin"
        )

    entries: dict[str, Any] = {}
    for name, expected_sha, expected_bytes in ENTRY_SPECS:
        entries[name] = extract_entry(package_dir / name, expected_sha, expected_bytes)

    return {
        "schema_version": 2,
        "package": {"name": PINNED_NAME, "version": PINNED_VERSION},
        "loader": {
            "path": "npm-loader.js",
            "sha256": loader_sha,
            "bytes": len(loader_bytes_raw),
        },
        "entries": entries,
        "assets": [
            {
                "path": "package.json",
                "sha256": package_sha,
                "bytes": len(package_bytes),
            },
            {
                "path": PINNED_RUNTIME_PATH,
                "sha256": runtime_sha,
                "bytes": runtime_bytes,
            },
        ],
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--entry", type=Path, default=DEFAULT_ENTRY)
    parser.add_argument("--output", type=Path, default=DEFAULT_OUTPUT)
    parser.add_argument("--builder", type=Path, default=DEFAULT_BUILDER)
    parser.add_argument(
        "--check",
        action="store_true",
        help="compare generated graph bytes with --output instead of writing",
    )
    args = parser.parse_args()
    if not args.entry.is_file():
        raise SystemExit(f"pinned entry not found: {args.entry}")
    if not args.builder.is_file():
        raise SystemExit(
            f"Rust graph builder not found: {args.builder}. Build first: "
            f"cargo build --release --offline --manifest-path {HERE / 'Cargo.toml'}"
        )

    facts = extract_facts(args.entry)
    payload = json.dumps(facts, separators=(",", ":"), ensure_ascii=False).encode("utf-8")
    process = subprocess.run(
        [str(args.builder)],
        input=payload,
        capture_output=True,
        check=False,
    )
    if process.returncode != 0:
        stderr = process.stderr.decode("utf-8", errors="replace").strip()
        raise SystemExit(
            f"Rust graph builder failed ({process.returncode}): {stderr[:800]}"
        )
    generated = process.stdout
    try:
        graph = json.loads(generated)
    except json.JSONDecodeError as error:
        raise SystemExit(f"Rust graph builder returned invalid JSON: {error}") from error

    if args.check:
        existing = args.output.read_bytes() if args.output.is_file() else b""
        if existing != generated:
            raise SystemExit(
                f"graph record differs from {args.output}; regenerate with --output"
            )
    else:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_bytes(generated)

    entries = graph.get("entries", {})
    summary_entries = {}
    for label in ("index.js", "app.js"):
        entry = entries.get(label, {})
        operations = entry.get("calls", {}).get("operations", {})
        summary_entries[label] = {
            "bytes": entry.get("bytes"),
            "sha256": entry.get("sha256"),
            "parse_error_nodes": entry.get("parse", {}).get("error_nodes"),
            "imports_total": entry.get("imports", {}).get("total"),
            "imports_clean": entry.get("imports", {}).get("clean_total"),
            "import_bindings": len(
                entry.get("imports", {}).get("path_bindings", [])
            ),
            "basename_path_bound": operations.get("basename", {})
            .get("path_bound", {})
            .get("total"),
            "dirname_path_bound": operations.get("dirname", {})
            .get("path_bound", {})
            .get("total"),
            "unresolved_member_calls": sum(
                item.get("unresolved_member", {}).get("total", 0)
                for item in operations.values()
            ),
        }
    print(
        json.dumps(
            {
                "graph": str(args.output),
                "sha256": hashlib.sha256(generated).hexdigest(),
                "whole_file_eligible": graph.get("whole_file_eligible"),
                "loader": graph.get("loader"),
                "entries": summary_entries,
                "assets": graph.get("assets"),
                "check_only": bool(args.check),
            },
            indent=2,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
