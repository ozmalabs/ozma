#!/usr/bin/env python3
"""Generate a standalone borrowed/reduced-copy Rust candidate.

Python is only the tree-sitter input and I/O adapter: it parses the source
layout with the TypeScript tree-sitter grammar, serializes the raw syntax
trees and file metadata, and writes the files produced by the Rust recognizer.
All graph discovery, eligibility, pinned AST fingerprint checks, constant
extraction, fail-closed validation and generation decisions run in Rust
(``rust/src/generator.rs`` via ``kernel-gen``), which refuses unsupported
syntax, imports, signatures, algorithm shapes or data shapes before any output
file is written.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
RUST_DIR = HERE / "rust"
DEFAULT_SOURCE = Path("/tmp/opencode/claude-code-bench/mods/diff/hooks/views/layout")
DEFAULT_OUT = RUST_DIR / "src" / "generated.rs"
DEFAULT_GRAPH = HERE / "results" / "graph.json"
DEFAULT_TARGET = Path("/tmp/opencode/claude-bench-kernel-target")
OZAGIA_PYTHON = Path(os.environ.get("OZAGIA_PYTHON", sys.executable))

INPUT_SCHEMA = "claude-bench-kernel.ts-input.v1"
OUTPUT_SCHEMA = "claude-bench-kernel.generated.v1"


class Refusal(Exception):
    """Raised when the adapter or Rust recognizer refuses the input."""


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def ensure_tree_sitter():
    try:
        import tree_sitter  # noqa: F401
        import tree_sitter_typescript  # noqa: F401
    except ImportError:
        if (
            OZAGIA_PYTHON.exists()
            and os.environ.get("KERNEL_TS_REEXEC") != "1"
            and Path(sys.executable).resolve() != OZAGIA_PYTHON.resolve()
        ):
            os.environ["KERNEL_TS_REEXEC"] = "1"
            os.execv(str(OZAGIA_PYTHON), [str(OZAGIA_PYTHON), str(Path(__file__).resolve()), *sys.argv[1:]])
        raise SystemExit(
            "tree-sitter and tree-sitter-typescript are required; "
            f"install them or use {OZAGIA_PYTHON}"
        )


def text_of(node, src: bytes) -> str:
    return src[node.start_byte:node.end_byte].decode("utf-8")


def serialize_node(node, src: bytes, field: str | None = None) -> dict:
    """Serialize one raw tree-sitter node for Rust-side recognition."""
    item = {
        "type": node.type,
        "named": node.is_named,
        "start_line": node.start_point[0] + 1,
        "has_error": node.has_error,
        "text": text_of(node, src),
    }
    if field is not None:
        item["field"] = field
    children = node.children
    if children:
        item["children"] = [
            serialize_node(child, src, node.field_name_for_child(index))
            for index, child in enumerate(children)
        ]
    return item


def parser_metadata() -> dict:
    try:
        from importlib import metadata
        return {
            "tree-sitter": metadata.version("tree-sitter"),
            "tree-sitter-typescript": metadata.version("tree-sitter-typescript"),
            "grammar": "language_typescript",
        }
    except ImportError:
        return {"grammar": "language_typescript"}


def collect_input(root: Path, parser) -> dict:
    """Read the source layout and serialize raw tree-sitter ASTs.

    All regular files under the source layout are included; the Rust
    recognizer decides which ones belong to the reviewed import closure.
    """
    root_resolved = root.resolve()
    files = []
    for dirpath, dirnames, filenames in os.walk(root_resolved, followlinks=False):
        dirnames.sort()
        filenames.sort()
        for name in filenames:
            path = Path(dirpath) / name
            if not path.is_file():
                continue
            rel = path.relative_to(root_resolved).as_posix()
            entry = {"path": rel}
            try:
                path.resolve().relative_to(root_resolved)
            except ValueError:
                entry["path_error"] = f"module escapes source root: {rel}"
                files.append(entry)
                continue
            data = path.read_bytes()
            entry["sha256"] = sha256_bytes(data)
            entry["bytes"] = len(data)
            try:
                data.decode("utf-8")
            except UnicodeDecodeError as exc:
                entry["utf8_error"] = str(exc)
                files.append(entry)
                continue
            tree = parser.parse(data)
            entry["root"] = serialize_node(tree.root_node, data)
            files.append(entry)
    return {
        "schema": INPUT_SCHEMA,
        "source_root": str(root_resolved),
        "parser": parser_metadata(),
        "files": files,
    }


def cargo_environment() -> dict[str, str]:
    env = os.environ.copy()
    env.setdefault("CARGO_TARGET_DIR", str(DEFAULT_TARGET))
    return env


def build_recognizer(env: dict[str, str]) -> Path:
    command = [
        "cargo", "build", "--offline", "--locked", "--quiet",
        "--manifest-path", str(RUST_DIR / "Cargo.toml"),
        "--no-default-features", "--bin", "kernel-gen",
    ]
    proc = subprocess.run(command, env=env, capture_output=True, text=True, check=False)
    if proc.returncode != 0:
        detail = (proc.stderr or proc.stdout).strip()
        raise Refusal(f"failed to build Rust recognizer: {detail}")
    target = Path(env["CARGO_TARGET_DIR"])
    if not target.is_absolute():
        target = Path.cwd() / target
    binary = target / "debug" / "kernel-gen"
    if not binary.is_file():
        raise Refusal(f"missing Rust recognizer binary: {binary}")
    return binary


def run_recognizer(mode: str, input_data: dict) -> str:
    env = cargo_environment()
    binary = build_recognizer(env)
    payload = json.dumps(input_data, separators=(",", ":"), sort_keys=True)
    proc = subprocess.run(
        [str(binary), mode],
        input=payload,
        text=True,
        capture_output=True,
        env=env,
        check=False,
    )
    if proc.returncode != 0:
        message = proc.stderr.strip() or proc.stdout.strip() or (
            f"Rust recognizer exited {proc.returncode}"
        )
        raise Refusal(message)
    return proc.stdout


def response_field(response: dict, key: str) -> str:
    value = response.get(key)
    if not isinstance(value, str):
        raise Refusal(f"malformed Rust recognizer response field: {key}")
    return value


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--source", type=Path, default=DEFAULT_SOURCE)
    cli.add_argument("--out", type=Path, default=DEFAULT_OUT)
    cli.add_argument("--graph-out", type=Path, default=DEFAULT_GRAPH)
    cli.add_argument("--check", action="store_true", help="fail if --out is not current")
    cli.add_argument("--no-graph", action="store_true", help="do not write graph evidence")
    cli.add_argument("--print-shapes", action="store_true", help=argparse.SUPPRESS)
    args = cli.parse_args()
    ensure_tree_sitter()
    import tree_sitter_typescript as tst
    from tree_sitter import Language, Parser

    parser = Parser(Language(tst.language_typescript()))
    root = args.source.resolve()
    if not root.is_dir():
        print(f"generate.py: refused: source directory not found: {root}", file=sys.stderr)
        return 2
    try:
        input_data = collect_input(root, parser)
        if args.print_shapes:
            sys.stdout.write(run_recognizer("shapes", input_data))
            return 0
        response = json.loads(run_recognizer("generate", input_data))
        if not isinstance(response, dict) or response.get("schema") != OUTPUT_SCHEMA:
            raise Refusal("unexpected Rust recognizer response schema")
        rendered = response_field(response, "rust_text")
        graph_text = response_field(response, "graph_text")
        rust_sha = response_field(response, "rust_sha256")
        graph_digest = response_field(response, "graph_digest_sha256")
    except Refusal as exc:
        print(f"generate.py: refused: {exc}", file=sys.stderr)
        return 2
    except (OSError, ValueError) as exc:
        print(f"generate.py: refused: {exc}", file=sys.stderr)
        return 2
    if args.check:
        if not args.out.is_file():
            print(f"generate.py: refused: missing generated output {args.out}", file=sys.stderr)
            return 2
        if args.out.read_text() != rendered:
            print(f"generate.py: refused: {args.out} is stale; regenerate", file=sys.stderr)
            return 2
        if not args.no_graph and (
            not args.graph_out.is_file() or args.graph_out.read_text() != graph_text
        ):
            print(f"generate.py: refused: {args.graph_out} is stale; regenerate", file=sys.stderr)
            return 2
        print(f"current: {args.out} ({rust_sha})")
        return 0
    args.out.parent.mkdir(parents=True, exist_ok=True)
    tmp = args.out.with_name(args.out.name + ".tmp")
    tmp.write_text(rendered)
    tmp.replace(args.out)
    if not args.no_graph:
        args.graph_out.parent.mkdir(parents=True, exist_ok=True)
        args.graph_out.write_text(graph_text)
    print(f"generated {args.out} sha256={rust_sha} graph={graph_digest}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
