#!/usr/bin/env python3
"""Extract structural records and token counts from Discord's public web assets.

The script verifies every downloaded JS asset against ``manifest.json`` (SHA-256
and byte size) and the cached ``app.html`` hash, parses each JS file with
Ozagia's tree-sitter binding (``ozagia.index.js_bindings.parse``), and writes a
TSV stream of observed records.  All aggregation, structural grouping and the
mechanism feature census are performed by the offline Rust crate in
``crate/``, which this script invokes to produce ``results/graph_report.json``.

No source snippets are written to the report: only file names, sizes, node
type sequences (structural shapes), token identifiers and counts.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import time
from collections import Counter
from pathlib import Path

DEFAULT_ASSETS = Path("/tmp/opencode/discord-web/assets")
DEFAULT_MANIFEST = Path("/tmp/opencode/discord-web/manifest.json")
DEFAULT_APP_HTML = Path("/tmp/opencode/discord-bench/app.html")
DEFAULT_OUT_DIR = Path(__file__).resolve().parent / "results"
DEFAULT_RECORDS_PATH = Path("/tmp/opencode/discord-graph-records.tsv")
DEFAULT_CRATE = Path(__file__).resolve().parent / "crate"

FUNCTION_TYPES = {
    "function_declaration",
    "function_expression",
    "arrow_function",
    "generator_function_declaration",
    "generator_function",
    "method_definition",
}
CLASS_TYPES = {"class_declaration", "class"}
REGION_TYPES = FUNCTION_TYPES | CLASS_TYPES
IDENT_TYPES = {
    "identifier",
    "property_identifier",
    "shorthand_property_identifier",
    "shorthand_property_identifier_pattern",
    "private_property_identifier",
    "type_identifier",
    "statement_identifier",
}

EXACT_IDENTIFIERS = {
    "MessageStore",
    "useVirtual",
    "useVirtualFocus",
    "isVirtualized",
    "isVirtualizedList",
    "shouldUseVirtualFocus",
    "VirtualizedList",
    "memoize",
    "CacheStore",
    "cache",
    "cached",
    "Cache",
    "caches",
    "Caches",
    "WeakMap",
    "Map",
    "Set",
}
EXACT_STRINGS = {
    "MessageStore",
    "useVirtual",
    "useVirtualFocus",
    "isVirtualized",
    "isVirtualizedList",
    "memoize",
    "CacheStore",
}
RAW_SUBSTRINGS = (
    "MessageStore",
    "useVirtual",
    "memoize",
    "cache",
    "WeakMap",
    "memoizeOne",
)
SHAPE_PREVIEW_TYPES = 32
SHAPE_PREVIEW_CHARS = 220


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def clean_text(value: str, limit: int = 220) -> str:
    """Make a value TSV/JSON safe (strip tabs/newlines, bound length)."""
    return re.sub(r"[\t\r\n]+", " ", value)[:limit]


def string_literal_value(node) -> str:
    parts = []
    for child in node.children:
        if child.type == "string_fragment":
            parts.append(child.text.decode("utf-8", "replace"))
    return "".join(parts)


def region_shape(node) -> tuple[str, int, str]:
    """Hash the pre-order named node-type sequence of a region subtree.

    Only node type names are hashed/previewed; identifier values and literals are
    never included, so shapes are structural signatures, not source snippets.
    """
    digest = hashlib.sha256()
    preview: list[str] = []
    count = 0
    stack = [node]
    while stack:
        current = stack.pop()
        count += 1
        if current.is_named:
            digest.update(current.type.encode("ascii"))
            digest.update(b",")
            if len(preview) < SHAPE_PREVIEW_TYPES:
                preview.append(current.type)
        if current.child_count:
            stack.extend(reversed(current.children))
    return digest.hexdigest()[:16], count, " ".join(preview)[:SHAPE_PREVIEW_CHARS]


def features_for_identifier(text: str, node_type: str, counts: Counter) -> None:
    if text in EXACT_IDENTIFIERS:
        counts[("exact_identifier", node_type, text)] += 1
    if "MessageStore" in text:
        counts[("message_store_identifier_substring", node_type, text)] += 1
    lowered = text.lower()
    if "usevirtual" in lowered or "irtualiz" in lowered:
        counts[("virtualization_identifier_family", node_type, text)] += 1
    if "memoiz" in text.lower():
        counts[("memoize_identifier_family", node_type, text)] += 1
    if "cache" in text.lower():
        counts[("cache_identifier_family", node_type, text)] += 1
    if text in ("WeakMap", "Map", "Set"):
        counts[("collection_constructor_token", node_type, text)] += 1


def features_for_string(value: str, counts: Counter) -> None:
    if value in EXACT_STRINGS:
        counts[("exact_string", "string", value)] += 1
    if "MessageStore" in value:
        counts[("message_store_string_family", "string", value)] += 1
    if "useVirtual" in value or "irtualiz" in value:
        counts[("virtualization_string_family", "string", value)] += 1
    if "memoiz" in value.lower() and len(value) <= 80:
        counts[("memoize_string_family", "string", value)] += 1


def extract_file(path: Path, js_bindings) -> tuple[list[str], dict]:
    """Parse one JS file and return TSV rows plus per-file stats."""
    name = path.name
    source = path.read_bytes()
    rows: list[str] = []
    feature_counts: Counter = Counter()
    region_rows: list[str] = []
    stats = {
        "file": name,
        "bytes": len(source),
        "status": "ok",
        "has_error": "false",
        "error_nodes": 0,
        "missing_nodes": 0,
        "named_nodes": 0,
        "nodes_total": 0,
        "regions": 0,
        "parse_error": "",
    }
    try:
        tree = js_bindings.parse(source, name)
    except Exception as exc:  # noqa: BLE001  # pragma: no cover - reported as parse failure
        stats["status"] = "parse_error"
        stats["parse_error"] = clean_text(f"{type(exc).__name__}: {exc}", 180)
        rows.append(
            "FILE\t{file}\t{bytes}\t{status}\t{has_error}\t{error_nodes}\t{missing_nodes}"
            "\t{named_nodes}\t{nodes_total}\t{regions}\t{parse_error}".format(**stats)
        )
        return rows, stats

    root = tree.root_node
    stats["has_error"] = "true" if root.has_error else "false"
    stack = [root]
    while stack:
        node = stack.pop()
        node_type = node.type
        stats["nodes_total"] += 1
        if node.is_named:
            stats["named_nodes"] += 1
        if node_type == "ERROR":
            stats["error_nodes"] += 1
        if node.is_missing:
            stats["missing_nodes"] += 1

        if node.is_named and node_type in REGION_TYPES:
            kind = "function" if node_type in FUNCTION_TYPES else "class"
            shape_hash, shape_nodes, preview = region_shape(node)
            region_rows.append(
                f"REGION\t{name}\t{kind}\t{node_type}\t{shape_hash}\t{shape_nodes}\t{preview}"
            )
            stats["regions"] += 1
        elif node_type in IDENT_TYPES:
            text = node.text.decode("utf-8", "replace")
            if len(text) <= 80:
                features_for_identifier(text, node_type, feature_counts)
        elif node_type == "string":
            value = string_literal_value(node)
            if value:
                features_for_string(value, feature_counts)

        if node.child_count:
            stack.extend(reversed(node.children))

    for needle in RAW_SUBSTRINGS:
        count = source.count(needle.encode("utf-8"))
        if count:
            feature_counts[("raw_substring", "bytes", needle)] += count

    rows.append(
        "FILE\t{file}\t{bytes}\t{status}\t{has_error}\t{error_nodes}\t{missing_nodes}"
        "\t{named_nodes}\t{nodes_total}\t{regions}\t{parse_error}".format(**stats)
    )
    rows.extend(region_rows)
    for (family, token_kind, token), count in sorted(feature_counts.items()):
        rows.append(
            f"FEATURE\t{name}\t{family}\t{token_kind}\t{clean_text(token, 120)}\t{count}"
        )
    return rows, stats


def verify_inputs(
    assets_dir: Path, manifest_path: Path, app_html: Path
) -> tuple[list[tuple[str, str]], dict]:
    manifest = json.loads(manifest_path.read_text())
    urls = manifest.get("urls", {})
    html_sha = sha256_file(app_html)
    html_bytes = app_html.stat().st_size
    manifest_ok = 0
    mismatches = []
    for url, expected in sorted(urls.items()):
        local = assets_dir / Path(url).name
        if not local.is_file():
            mismatches.append({"url": url, "reason": "missing"})
            continue
        actual_sha = sha256_file(local)
        actual_bytes = local.stat().st_size
        if actual_sha != expected.get("sha256") or actual_bytes != expected.get(
            "bytes"
        ):
            mismatches.append({"url": url, "reason": "hash_or_size_mismatch"})
        else:
            manifest_ok += 1
    local_js = sorted(assets_dir.glob("*.js"))
    manifest_keys = {Path(url).name for url in urls}
    extra_local = [p.name for p in local_js if p.name not in manifest_keys]
    total_js_bytes = sum(p.stat().st_size for p in local_js)

    html = app_html.read_text(errors="replace")
    refs = sorted(set(re.findall(r"/assets/([A-Za-z0-9._-]+)", html)))
    present_refs = [r for r in refs if (assets_dir / r).is_file()]
    missing_refs = [r for r in refs if not (assets_dir / r).is_file()]
    present_ext = Counter(Path(r).suffix or "<none>" for r in present_refs)
    missing_ext = Counter(Path(r).suffix or "<none>" for r in missing_refs)

    meta: list[tuple[str, str]] = [
        ("assets_dir", str(assets_dir)),
        ("manifest_path", str(manifest_path)),
        ("manifest_sha256", sha256_file(manifest_path)),
        ("manifest_url_count", str(len(urls))),
        ("manifest_assets_verified", str(manifest_ok)),
        ("manifest_asset_mismatches", str(len(mismatches))),
        ("manifest_html_sha256", str(manifest.get("html_sha256", ""))),
        ("app_html_path", str(app_html)),
        ("app_html_sha256", html_sha),
        ("app_html_bytes", str(html_bytes)),
        (
            "app_html_hash_matches_manifest",
            "true" if html_sha == manifest.get("html_sha256") else "false",
        ),
        ("asset_dir_files_total", str(len(local_js))),
        ("asset_dir_js_files", str(len(local_js))),
        ("asset_dir_js_bytes", str(total_js_bytes)),
        ("manifest_extra_local_js_files", str(len(extra_local))),
        ("html_asset_refs_unique", str(len(refs))),
        ("html_asset_refs_present", str(len(present_refs))),
        ("html_asset_refs_missing", str(len(missing_refs))),
        (
            "html_asset_refs_present_by_ext",
            json.dumps(dict(sorted(present_ext.items())), separators=(",", ":")),
        ),
        (
            "html_asset_refs_missing_by_ext",
            json.dumps(dict(sorted(missing_ext.items())), separators=(",", ":")),
        ),
        ("parser", "ozagia.index.js_bindings.parse (tree-sitter TypeScript grammar)"),
        ("accounts_used", "none"),
        ("source_snippets_in_report", "none"),
    ]
    summary = {
        "manifest_ok": manifest_ok,
        "manifest_mismatches": mismatches,
        "html_ok": html_sha == manifest.get("html_sha256"),
        "local_js": len(local_js),
        "total_js_bytes": total_js_bytes,
        "extra_local": extra_local,
        "html_refs": {
            "unique": len(refs),
            "present": len(present_refs),
            "missing": len(missing_refs),
        },
    }
    return meta, summary


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--assets-dir", type=Path, default=DEFAULT_ASSETS)
    parser.add_argument("--manifest", type=Path, default=DEFAULT_MANIFEST)
    parser.add_argument("--app-html", type=Path, default=DEFAULT_APP_HTML)
    parser.add_argument("--out-dir", type=Path, default=DEFAULT_OUT_DIR)
    parser.add_argument("--records-path", type=Path, default=DEFAULT_RECORDS_PATH)
    parser.add_argument("--crate-dir", type=Path, default=DEFAULT_CRATE)
    parser.add_argument("--top-groups", type=int, default=20)
    parser.add_argument(
        "--extract-only",
        action="store_true",
        help="write records TSV but skip the Rust crate",
    )
    args = parser.parse_args(argv)

    try:
        from ozagia.index import js_bindings
    except Exception as exc:  # noqa: BLE001  # pragma: no cover
        print(
            f"cannot import ozagia.index.js_bindings ({exc}); run with ozagia/.venv/bin/python",
            file=sys.stderr,
        )
        return 2

    args.out_dir.mkdir(parents=True, exist_ok=True)
    meta, verify_summary = verify_inputs(args.assets_dir, args.manifest, args.app_html)
    if verify_summary["manifest_mismatches"] or not verify_summary["html_ok"]:
        print(f"asset verification failed: {verify_summary}", file=sys.stderr)
        return 1

    started = time.time()
    records_path = args.records_path
    records_path.parent.mkdir(parents=True, exist_ok=True)
    files = sorted(args.assets_dir.glob("*.js"), key=lambda p: p.name)
    all_file_rows: list[str] = []
    all_region_rows: list[str] = []
    all_feature_rows: list[str] = []
    failures = 0
    for index, path in enumerate(files, start=1):
        rows, stats = extract_file(path, js_bindings)
        if stats["status"] != "ok":
            failures += 1
        for row in rows:
            if row.startswith("FILE\t"):
                all_file_rows.append(row)
            elif row.startswith("REGION\t"):
                all_region_rows.append(row)
            else:
                all_feature_rows.append(row)
        if index % 50 == 0 or index == len(files):
            print(f"[extract] parsed {index}/{len(files)} files", flush=True)
    meta.append(("extract_elapsed_s", f"{time.time() - started:.2f}"))
    meta.append(("parsed_files", str(len(files) - failures)))
    meta.append(("parse_failures", str(failures)))
    with open(records_path, "w", encoding="utf-8") as handle:
        handle.writelines(
            f"META\t{key}\t{clean_text(value, 400)}\n" for key, value in meta
        )
        handle.writelines(row + "\n" for row in all_file_rows)
        handle.writelines(row + "\n" for row in all_region_rows)
        handle.writelines(row + "\n" for row in all_feature_rows)
    print(
        f"[extract] wrote {records_path}: files={len(all_file_rows)} regions={len(all_region_rows)} "
        f"feature_rows={len(all_feature_rows)} failures={failures}",
        flush=True,
    )
    if args.extract_only:
        return 0

    report_path = args.out_dir / "graph_report.json"
    cmd = [
        "cargo",
        "run",
        "--release",
        "--offline",
        "--quiet",
        "--manifest-path",
        str(args.crate_dir / "Cargo.toml"),
        "--",
        "--records",
        str(records_path),
        "--out",
        str(report_path),
        "--top-groups",
        str(args.top_groups),
        "--generated-at",
        time.strftime("%Y-%m-%dT%H:%M:%S%z"),
    ]
    env = dict(os.environ)
    env.setdefault("CARGO_TARGET_DIR", "/tmp/opencode/discord-graph-target")
    completed = subprocess.run(
        cmd, env=env, capture_output=True, text=True, check=False
    )
    if completed.returncode != 0:
        print(completed.stdout, file=sys.stderr)
        print(completed.stderr, file=sys.stderr)
        return completed.returncode
    print(f"[extract] rust analysis wrote {report_path}", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
