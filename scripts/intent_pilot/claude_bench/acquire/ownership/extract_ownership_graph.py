#!/usr/bin/env python3
"""Export the owned representative long-context host value graph.

This extractor only parses measured JSON evidence and converts it into the
ownership graph and measurement input schemas. It does not classify nodes,
validate ownership, choose representations, or make eviction decisions; all of
those decisions are made by the Rust `ownership` binary.

The representative host graph is owned benchmark input grounded in the
recorded Claude 650-turn / 1000-line terminal shape in
`../terminal-claude-long.json`: durable transcript bytes reflect the sum of
response bytes across turns, while per-node resident/PSS bytes partition the
last-turn measured PSS (anonymous + file-backed). Both PSS parts are kept
exact; remaining anonymous bytes are distributed by documented relative
weights so the exported measurements sum to the measured process PSS.
"""

import argparse
import hashlib
import json
import math
import statistics
from pathlib import Path

GRAPH_SCHEMA = "ozma.claude_bench.acquire.ownership.graph/1"
MEASUREMENTS_SCHEMA = "ozma.claude_bench.acquire.ownership.measurements/1"


def canonical_bytes(value):
    return json.dumps(
        value, sort_keys=True, separators=(",", ":"), ensure_ascii=False
    ).encode("utf-8")


def sha256_bytes(data):
    return hashlib.sha256(data).hexdigest()


def load_evidence(source):
    evidence = json.loads(Path(source).read_text(encoding="utf-8"))
    if evidence.get("host") != "claude":
        raise SystemExit(f"unsupported evidence host: {evidence.get('host')!r}")
    if evidence.get("lines") != 1000:
        raise SystemExit(f"expected 1000-line responses, got {evidence.get('lines')!r}")
    rows = evidence.get("rows")
    if not isinstance(rows, list) or len(rows) < 2:
        raise SystemExit("evidence rows are missing")
    turns = [row for row in rows if int(row.get("turn", 0)) >= 1]
    if len(turns) != 650 or max(int(row["turn"]) for row in turns) != 650:
        raise SystemExit("evidence is not the 650-turn / 1000-line shape")
    return evidence, rows, turns


def node(
    node_id,
    kind,
    owner,
    lifetime,
    mutability,
    *,
    visible_current=False,
    credential=False,
    pending_side_effect=False,
    evictable=False,
    reconstructible_from=(),
):
    return {
        "id": node_id,
        "kind": kind,
        "owner": owner,
        "lifetime": lifetime,
        "mutability": mutability,
        "visible_current": visible_current,
        "credential": credential,
        "pending_side_effect": pending_side_effect,
        "evictable": evictable,
        "reconstructible_from": list(reconstructible_from),
    }


def build_graph_and_measurements(source):
    evidence, rows, turns = load_evidence(source)
    response_bytes = [int(row["response_bytes"]) for row in turns]
    history_bytes = sum(response_bytes)
    median_response_bytes = int(statistics.median(response_bytes))
    last_row = rows[-1]
    if int(last_row["turn"]) != 650:
        raise SystemExit("last evidence row is not turn 650")
    pss_anon = int(last_row["Pss_Anon"]) * 1024
    pss_file = int(last_row["Pss_File"]) * 1024
    pss_total = int(last_row["Pss"]) * 1024
    rss_total = int(last_row["Rss"]) * 1024
    if pss_anon + pss_file != pss_total:
        raise SystemExit("measured PSS parts do not sum to total PSS")

    # Every anonymous value node except the transcript carries a relative
    # weight. The transcript gets its actual recorded cumulative response bytes.
    transcript_bytes = min(history_bytes, pss_anon)
    remaining_anon = pss_anon - transcript_bytes

    specs = [
        # node, kind, owner, lifetime, mutability, flags..., weight, alternatives
        (
            node(
                "session.transcript.messages",
                "transcript_messages",
                "host.session",
                "persistent",
                "append_only",
            ),
            None,
            "compressed",
        ),
        (
            node(
                "session.transcript.tool_events",
                "transcript_tool_events",
                "host.tools",
                "persistent",
                "append_only",
            ),
            18.0,
            "compressed",
        ),
        (
            node(
                "session.metadata",
                "session_metadata",
                "host.session",
                "persistent",
                "mutable",
            ),
            0.5,
            None,
        ),
        (
            node(
                "session.credential_token",
                "session_credential",
                "host.auth",
                "session",
                "immutable",
                credential=True,
            ),
            1.0,
            None,
        ),
        (
            node(
                "pending.tool_operation",
                "pending_operation",
                "host.tools",
                "operation",
                "mutable",
                pending_side_effect=True,
            ),
            4.0,
            None,
        ),
        (
            node(
                "terminal.viewport.current",
                "visible_viewport",
                "host.terminal",
                "request",
                "mutable",
                visible_current=True,
            ),
            8.0,
            "compressed",
        ),
        (
            node(
                "terminal.scrollback.visible",
                "visible_scrollback",
                "host.terminal",
                "session",
                "append_only",
                visible_current=True,
            ),
            26.0,
            "compressed",
        ),
        (
            node(
                "host.shared.system_prompt",
                "shared_prompt",
                "host.shared",
                "process",
                "immutable",
            ),
            2.0,
            None,
        ),
        (
            node(
                "host.shared.model_catalog",
                "shared_catalog",
                "host.shared",
                "process",
                "immutable",
            ),
            1.0,
            None,
        ),
        (
            node(
                "cache.prefix.rendered",
                "shared_prefix",
                "host.cache",
                "session",
                "immutable",
            ),
            10.0,
            None,
        ),
        (
            node(
                "cache.prefix.tokenized",
                "shared_prefix",
                "host.cache",
                "session",
                "immutable",
            ),
            10.0,
            None,
        ),
        (
            node(
                "context.tokenized_prompt",
                "derived_prompt",
                "host.context",
                "turn",
                "immutable",
                evictable=True,
                reconstructible_from=(
                    "session.transcript.messages",
                    "host.shared.system_prompt",
                ),
            ),
            40.0,
            None,
        ),
        (
            node(
                "context.compacted_summary",
                "derived_summary",
                "host.context",
                "turn",
                "immutable",
                evictable=True,
                reconstructible_from=("session.transcript.messages",),
            ),
            9.0,
            None,
        ),
        (
            node(
                "context.token_cache.blocks",
                "derived_token_cache",
                "host.context",
                "request",
                "immutable",
                evictable=True,
                reconstructible_from=("context.tokenized_prompt",),
            ),
            22.0,
            None,
        ),
        (
            node(
                "context.token_cache.attention",
                "derived_attention_cache",
                "host.context",
                "request",
                "immutable",
                evictable=True,
                reconstructible_from=("context.tokenized_prompt",),
            ),
            12.0,
            None,
        ),
        (
            node(
                "terminal.render.lines",
                "derived_render",
                "host.terminal",
                "request",
                "immutable",
                evictable=True,
                reconstructible_from=("terminal.viewport.current",),
            ),
            28.0,
            None,
        ),
        (
            node(
                "terminal.line_index",
                "derived_index",
                "host.terminal",
                "request",
                "immutable",
                evictable=True,
                reconstructible_from=("terminal.render.lines",),
            ),
            6.0,
            None,
        ),
        (
            node(
                "files.snapshot.bytes",
                "session_snapshot",
                "host.tools",
                "session",
                "immutable",
            ),
            14.0,
            "mapped",
        ),
        (
            node(
                "files.snapshot.ast",
                "derived_ast",
                "host.tools",
                "turn",
                "immutable",
                evictable=True,
                reconstructible_from=("files.snapshot.bytes",),
            ),
            12.0,
            None,
        ),
        (
            node(
                "turn.working_buffer",
                "private_scratch",
                "host.session",
                "turn",
                "mutable",
                evictable=True,
            ),
            3.0,
            "compressed",
        ),
        (
            node(
                "turn.parser_scratch",
                "private_scratch",
                "host.session",
                "turn",
                "mutable",
                evictable=True,
            ),
            5.0,
            "compressed",
        ),
    ]
    other_weight_total = sum(
        float(weight) for _, weight, _ in specs if weight is not None
    )

    bytes_by_id = {"session.transcript.messages": transcript_bytes}
    exact_parts = []
    for entry, weight, _ in specs:
        if entry["id"] == "session.transcript.messages":
            continue
        share = remaining_anon * (float(weight) / other_weight_total)
        base = math.floor(share)
        exact_parts.append((entry["id"], base, share - base))
    assigned = sum(base for _, base, _ in exact_parts)
    remainder = remaining_anon - assigned
    order = sorted(exact_parts, key=lambda item: (-item[2], item[0]))
    for index, (entry_id, base, _) in enumerate(order):
        bytes_by_id[entry_id] = base + (1 if index < remainder else 0)

    runtime_node = node(
        "host.shared.runtime_pages",
        "shared_runtime_pages",
        "host.runtime",
        "process",
        "immutable",
    )

    nodes = [entry for entry, _, _ in specs] + [runtime_node]
    nodes.sort(key=lambda item: item["id"])
    alias_edges = [
        {"from": "cache.prefix.rendered", "to": "cache.prefix.tokenized"}
    ]

    graph = {
        "schema": GRAPH_SCHEMA,
        "session": {
            "id": "owned-representative-claude-650x1000",
            "host": "claude-terminal-representative",
            "turns": 650,
            "response_lines": 1000,
        },
        "nodes": nodes,
        "alias_edges": alias_edges,
    }

    def latency_for(size_bytes):
        # A single byte-driven measured load/recompute latency model; the Rust
        # planner decides which nodes are actually allowed to be recomputed.
        return round(2.0 + size_bytes / 1_000_000.0 * 6.0, 3)

    def alternatives_for(entry_id, kind, size_bytes):
        rules = {
            "compressed": {
                "session.transcript.messages": (0.35, lambda b: 25.0 + b / 1_000_000.0 * 2.0),
                "session.transcript.tool_events": (0.40, lambda b: 20.0 + b / 1_000_000.0 * 2.0),
                "terminal.viewport.current": (0.45, lambda b: 12.0),
                "terminal.scrollback.visible": (0.40, lambda b: 18.0 + b / 1_000_000.0 * 3.0),
                "turn.working_buffer": (0.50, lambda b: 2.0),
                "turn.parser_scratch": (0.50, lambda b: 2.5),
            },
            "mapped": {
                "files.snapshot.bytes": (0.25, lambda b: 15.0),
            },
        }
        rule = rules.get(kind, {}).get(entry_id)
        if rule is None:
            return None
        ratio, latency_fn = rule
        reduced = max(0, round(size_bytes * ratio))
        return {
            "kind": kind,
            "resident_bytes": reduced,
            "pss_bytes": reduced,
            "latency_ms": round(latency_fn(size_bytes), 3),
        }

    measurement_nodes = []
    for entry in nodes:
        entry_id = entry["id"]
        if entry_id == "host.shared.runtime_pages":
            resident_bytes = pss_file
        else:
            resident_bytes = bytes_by_id[entry_id]
        pss_bytes = resident_bytes
        expected_kind = next(
            (kind for item, _, kind in specs if item["id"] == entry_id), None
        )
        alternatives = []
        if expected_kind is not None and not entry["credential"] and not entry["pending_side_effect"]:
            alternative = alternatives_for(entry_id, expected_kind, resident_bytes)
            if alternative is not None:
                alternatives.append(alternative)
        measurement_nodes.append(
            {
                "id": entry_id,
                "resident_bytes": resident_bytes,
                "pss_bytes": pss_bytes,
                "latency_ms": latency_for(resident_bytes),
                "alternatives": alternatives,
            }
        )
    measurement_nodes.sort(key=lambda item: item["id"])

    measurements = {
        "schema": MEASUREMENTS_SCHEMA,
        "graph_sha256": sha256_bytes(canonical_bytes(graph)),
        "measured_turn": 650,
        "stale": False,
        "nodes": measurement_nodes,
    }
    provenance = {
        "source_host": evidence["host"],
        "turns": 650,
        "response_lines": 1000,
        "history_response_bytes": history_bytes,
        "median_response_bytes": median_response_bytes,
        "last_response_bytes": int(last_row["response_bytes"]),
        "measured_pss_bytes": pss_total,
        "measured_rss_bytes": rss_total,
        "anonymous_pss_bytes": pss_anon,
        "file_pss_bytes": pss_file,
        "idle_10s_pss_bytes": int(evidence["idle_10s"]["Pss"]) * 1024,
    }
    return graph, measurements, provenance


def write_json(path, value):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        json.dumps(value, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )


def main():
    script_dir = Path(__file__).resolve().parent
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--source",
        default=str(script_dir.parent / "terminal-claude-long.json"),
        help="measured terminal evidence JSON",
    )
    parser.add_argument(
        "--graph-output",
        default=str(script_dir / "graph.json"),
        help="exported graph path",
    )
    parser.add_argument(
        "--measurements-output",
        default=str(script_dir / "measurements.json"),
        help="exported measurements path",
    )
    args = parser.parse_args()

    graph, measurements, provenance = build_graph_and_measurements(args.source)
    write_json(args.graph_output, graph)
    write_json(args.measurements_output, measurements)
    summary = {
        "graph_output": str(args.graph_output),
        "measurements_output": str(args.measurements_output),
        "graph_sha256": measurements["graph_sha256"],
        "node_count": len(graph["nodes"]),
        "provenance": provenance,
    }
    print(json.dumps(summary, indent=2, sort_keys=True))


if __name__ == "__main__":
    main()
