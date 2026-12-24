#!/usr/bin/env python3
"""Mechanical adapter: JS bytes -> ozagia.index.js_graph.aperture_input JSON.

Run with the repository's ozagia virtual environment:

    ozagia/.venv/bin/python adapter.py js/compute.js results/graph.json

No parsing, rewriting, or evaluation of the JavaScript happens here.
"""
from __future__ import annotations

import hashlib
import json
import sys
from pathlib import Path

from ozagia.index.js_graph import aperture_input


def main() -> int:
    if len(sys.argv) != 3:
        print("usage: adapter.py <source.js> <graph.json>", file=sys.stderr)
        return 1
    source_path = Path(sys.argv[1])
    output_path = Path(sys.argv[2])
    source = source_path.read_bytes()
    graph = aperture_input(source)
    output_path.write_text(json.dumps(graph, indent=2) + "\n", encoding="utf-8")
    summary = {
        "ok": True,
        "adapter": "ozagia.index.js_graph.aperture_input",
        "source_sha256": hashlib.sha256(source).hexdigest(),
        "source_bytes": len(source),
        "schema": graph["nodes"][0]["attrs"].get("schema"),
        "extractor": graph["nodes"][0]["attrs"].get("extractor"),
        "nodes": len(graph["nodes"]),
        "edges": len(graph["edges"]),
    }
    print(json.dumps(summary, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
