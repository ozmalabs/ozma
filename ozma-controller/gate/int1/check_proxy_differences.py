#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Strict differential check for targeted or full C0 proxy stream_url changes.

    check_proxy_differences.py --gate GATE_DIR [--baseline-dir DIR] [--all-c0]
    check_proxy_differences.py --edge-dir DIR [--baseline-dir DIR]

This is a separate check; it does not edit the saved judge, baselines,
acceptance files or production code. It requires the exact 13 expected steps /
17 ``stream_url`` fields from the targeted C0 lifecycle replay (01, 02, 03, 04,
06, 11) to be present exactly once on both sides and be the exact proxy
differential:

* each candidate value is exactly the safe controller proxy
  ``/api/v1/streams/<quote(node_id, safe='')>/hls/stream.m3u8`` for the node
  at that field path; direct origins, traversal, wrong-node URLs, queries,
  fragments, backslashes and double slashes are rejected;
* each baseline value is the direct node origin for that node (scheme+host,
  ``/stream/stream.m3u8``, path/port matching the node record);
* the expected changed paths are exact (no missing expected path and no extra
  ``stream_url`` drift anywhere else in the replay); outside the expected
  steps only the enumerated known D4 persisted-node changes are allowed, with
  exact node/path/value validation, and any other ``stream_url`` drift is
  rejected even when the step has unrelated changes; and
* for each expected step, everything except those exact ``stream_url`` fields
  matches the baseline (status, events, state and all other response fields).

The result counts are tracked from the actual unique expected scenario/step
and field sets verified, not from constants: absent or duplicate expected
steps/fields on either side fail.

With --all-c0, require all 16 scenarios, four more proxy changes and the
deleted-user D3 denial. Also check URLs outside response bodies.
"""
from __future__ import annotations

import argparse
import copy
import json
import sys
from pathlib import Path
from typing import Any
from urllib.parse import quote, unquote, urlsplit

REPO = Path(__file__).resolve().parents[3]
DEFAULT_BASELINE = REPO / "docs" / "controller-migration" / "core-replay" / "baseline"

HW = "hw-1._ozma._udp.local."
DESK = "desk-1._ozma._udp.local."
MINOR = "minor-1._ozma._udp.local."
BADMESH = "badmesh-1._ozma._udp.local."

# Exact expected proxy steps and leaf paths: scenario -> step index ->
# {path under response.body: node id}. 13 steps, 17 field paths.
EXPECTED: dict[str, dict[int, dict[str, str]]] = {
    "01-register-profiles": {
        11: {
            "/nodes/0/stream_url": HW,
            "/nodes/2/stream_url": DESK,
            "/nodes/4/stream_url": MINOR,
            "/nodes/5/stream_url": BADMESH,
        },
        12: {"/stream_url": HW},
        14: {"/stream_url": DESK},
    },
    "02-reregister": {
        4: {"/stream_url": HW},
        8: {"/stream_url": HW},
        10: {"/stream_url": HW},
        16: {"/nodes/0/stream_url": HW},
    },
    "03-heartbeat": {
        2: {"/stream_url": DESK},
        4: {"/stream_url": DESK},
    },
    "04-focus": {
        3: {"/nodes/0/stream_url": HW},
        5: {"/nodes/0/stream_url": HW},
    },
    "06-node-token-auth": {
        30: {"/nodes/0/stream_url": HW},
    },
    "11-restart-recovery": {
        28: {
            "/nodes/0/stream_url": HW,
            "/nodes/2/stream_url": DESK,
        },
    },
}

# The only other stream_url changes in the replay are the known D4 persisted
# node steps: the Rust core keeps the registry across restart while the
# Python baseline has an empty registry. Enumerate exact paths/nodes/mode;
# everything else outside EXPECTED is forbidden, regardless of any unrelated
# differences in the same step.
# mode "proxy": baseline absent, edge exact safe proxy URL for node id.
# mode "direct": baseline absent, edge exact direct node HLS origin for node.
KNOWN_D4_STREAM_URL: dict[str, dict[int, dict[str, tuple[str, str]]]] = {
    "11-restart-recovery": {
        13: {
            "/nodes/0/stream_url": ("proxy", HW),
            "/nodes/2/stream_url": ("proxy", DESK),
        },
        14: {
            f"/nodes/{HW}/stream_url": ("direct", HW),
            f"/nodes/{DESK}/stream_url": ("direct", DESK),
        },
        30: {
            "/nodes/0/stream_url": ("proxy", HW),
            "/nodes/2/stream_url": ("proxy", DESK),
        },
    },
}

FULL_EXPECTED = {
    **EXPECTED,
    "09-users-scopes": {20: {"/nodes/0/stream_url": HW}},
    "12-node-removal": {18: {"/nodes/1/stream_url": HW}},
    "14-status-events": {22: {"/stream_url": DESK}},
    "15-node-fields": {18: {"/stream_url": HW}},
}
D4_STEP_SET = {
    (scenario, step) for scenario, steps in KNOWN_D4_STREAM_URL.items() for step in steps
}
D4_FIELD_SET = {
    (scenario, step, path)
    for scenario, steps in KNOWN_D4_STREAM_URL.items()
    for step, fields in steps.items()
    for path in fields
}


class CheckFailure(Exception):
    pass


def expected_proxy_url(node_id: str) -> str:
    """The exact safe proxy URL for a proxyable node id."""
    if not isinstance(node_id, str) or not node_id or ".." in node_id:
        raise CheckFailure(f"invalid node id for proxy URL: {node_id!r}")
    return f"/api/v1/streams/{quote(node_id, safe='')}/hls/stream.m3u8"


def check_proxy_url(url: Any, node_id: str, path: str) -> list[str]:
    """Validate one candidate proxy URL against the exact safe predicate."""
    problems: list[str] = []
    label = f"{path} ({node_id!r})"
    if not isinstance(url, str):
        return [f"{label}: stream_url is not a string: {url!r}"]
    expected = expected_proxy_url(node_id)
    if url != expected:
        problems.append(f"{label}: candidate {url!r} != expected proxy {expected!r}")
    split = urlsplit(url)
    if split.scheme or split.netloc:
        problems.append(f"{label}: direct origin/scheme not allowed: {url!r}")
    if split.query or split.fragment:
        problems.append(f"{label}: query/fragment not allowed: {url!r}")
    if url.startswith("//") or "\\" in url or ".." in url or "?" in url or "#" in url:
        problems.append(f"{label}: unsafe traversal/separator characters: {url!r}")
    if split.path != url:
        problems.append(f"{label}: path contains extra URL parts: {url!r}")
    parts = url.split("/")
    if len(parts) != 7 or parts[:4] != ["", "api", "v1", "streams"] or parts[5:] != ["hls", "stream.m3u8"]:
        problems.append(f"{label}: wrong proxy path shape: {url!r}")
    if len(parts) == 7:
        encoded = parts[4]
        if encoded != quote(node_id, safe=""):
            problems.append(f"{label}: proxy node segment {encoded!r} is not exact for node {node_id!r}")
        if unquote(encoded) != node_id:
            problems.append(f"{label}: proxy node segment decodes to {unquote(encoded)!r}, not {node_id!r}")
        if encoded in (".", ".."):
            problems.append(f"{label}: traversal node segment: {encoded!r}")
    return problems


def check_direct_origin(url: Any, node: dict[str, Any], path: str) -> list[str]:
    """Validate the baseline direct-origin value for a proxyable node."""
    problems: list[str] = []
    label = f"{path} ({node.get('id')!r}) direct"
    if not isinstance(url, str):
        return [f"{label}: stream_url is not a string: {url!r}"]
    split = urlsplit(url)
    if split.scheme not in ("http", "https") or not split.netloc:
        problems.append(f"{label}: not a direct node origin: {url!r}")
    if split.path != "/stream/stream.m3u8" or split.query or split.fragment or split.username or split.password:
        problems.append(f"{label}: not the expected direct HLS origin: {url!r}")
    if node.get("host") is not None and split.hostname != node.get("host"):
        problems.append(f"{label}: origin host {split.hostname!r} != node host {node.get('host')!r}")
    if isinstance(node.get("api_port"), int) and split.port != node.get("api_port"):
        problems.append(f"{label}: origin port {split.port!r} != node api_port {node.get('api_port')!r}")
    return problems


def collect_stream_urls(value: Any, path: str = "") -> dict[str, Any]:
    """Collect every stream_url leaf under a JSON value."""
    out: dict[str, Any] = {}
    if isinstance(value, dict):
        for key, child in value.items():
            child_path = f"{path}/{key}"
            if key == "stream_url":
                out[child_path] = child
            else:
                out.update(collect_stream_urls(child, child_path))
    elif isinstance(value, list):
        for index, child in enumerate(value):
            out.update(collect_stream_urls(child, f"{path}/{index}"))
    return out


def other_urls(step: dict[str, Any]) -> dict[str, Any]:
    return {k: v for k, v in collect_stream_urls(step).items()
            if not k.startswith(("/response/body/", "/events/"))}


def check_event_urls(scenario: str, idx: int, baseline: dict, edge: dict) -> list[str]:
    # Core events are additional topics; their order relative to legacy
    # events can vary. Derive the identity from the saved response only.
    label = f"{scenario} step {idx}"
    body = baseline.get("response", {}).get("body")
    expected = None
    if isinstance(body, dict):
        node = body.get("node")
        if (baseline.get("request", {}).get("path") == "/api/v1/nodes/register"
                and isinstance(node, dict) and "stream_url" in node):
            expected = ("org.ozma.controller.core.node.registered", node["id"])
        if idx in {"02-reregister": (6, 12), "15-node-fields": (3, 15)}.get(scenario, ()):
            expected = ("org.ozma.controller.core.node.updated", body.get("node_id"))
    seen = []
    for event in edge.get("events") or []:
        urls = collect_stream_urls(event)
        if not urls:
            continue
        if set(urls) != {"/node/stream_url"} or not expected:
            return [f"{label}: unexpected event stream_url"]
        seen.append((event.get("type"), event["node"].get("id")))
        if not expected[1]:
            return [f"{label}: missing baseline event node id"]
        problems = check_proxy_url(urls["/node/stream_url"], expected[1], label)
        if problems:
            return problems
    if seen != ([expected] if expected else []):
        return [f"{label}: expected event proxy for {expected}, got {seen}"]
    return []


def remove_paths(value: Any, paths: list[str]) -> Any:
    """Deep-copy value with the specified response-body paths removed."""
    out = copy.deepcopy(value)
    for path in paths:
        parts = [p for p in path.strip("/").split("/") if p]
        try:
            cur = out
            for part in parts[:-1]:
                cur = cur[int(part)] if isinstance(cur, list) else cur[part]
            last = parts[-1]
            if isinstance(cur, list):
                cur[int(last)] = None
            else:
                cur.pop(last, None)
        except (KeyError, IndexError, TypeError, ValueError):
            continue
    return out


def get_node_for_field(body: Any, path: str) -> dict[str, Any]:
    node = body
    for part in [p for p in path.strip("/").split("/") if p][:-1]:
        node = node[int(part)] if isinstance(node, list) else node[part]
    if not isinstance(node, dict):
        raise CheckFailure(f"{path}: parent node is not an object")
    return node


def _no_duplicate_keys(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    out: dict[str, Any] = {}
    for key, value in pairs:
        if key in out:
            raise CheckFailure(f"duplicate JSON key {key!r}")
        out[key] = value
    return out


def load_json(path: Path) -> Any:
    if not path.is_file():
        raise CheckFailure(f"missing record: {path}")
    try:
        return json.loads(path.read_text(), object_pairs_hook=_no_duplicate_keys)
    except json.JSONDecodeError as exc:
        raise CheckFailure(f"malformed JSON record {path}: {exc}") from exc


def index_steps(steps: list[Any], side: str, scenario: str, problems: list[str]) -> dict[int, dict[str, Any]]:
    by_index: dict[int, dict[str, Any]] = {}
    for step in steps:
        if not isinstance(step, dict):
            problems.append(f"{scenario}: non-object step in {side} record")
            continue
        index = step.get("index")
        if not isinstance(index, int) or isinstance(index, bool):
            problems.append(f"{scenario}: invalid step index {index!r} in {side}")
            continue
        if index in by_index:
            problems.append(f"{scenario}: duplicate step index {index} in {side}")
            continue
        by_index[index] = step
    return by_index


def verify_expected_step(
    scenario: str,
    idx: int,
    expected: dict[str, str],
    bstep: dict[str, Any],
    estep: dict[str, Any],
    bbody: Any,
    ebody: Any,
) -> tuple[list[str], set[str], bool]:
    """Validate one expected step; return problems, verified paths, step ok."""
    problems: list[str] = []
    verified_paths: set[str] = set()
    b_urls = collect_stream_urls(bbody)
    e_urls = collect_stream_urls(ebody)
    changed = {p for p in set(b_urls) | set(e_urls) if b_urls.get(p) != e_urls.get(p)}
    if changed != set(expected):
        missing = sorted(set(expected) - changed)
        extra = sorted(changed - set(expected))
        if missing:
            problems.append(f"{scenario} step {idx}: missing expected proxy changes: {missing}")
        if extra:
            problems.append(f"{scenario} step {idx}: extra stream_url drift: {extra}")
        return problems, verified_paths, False
    for path, node_id in expected.items():
        path_problems: list[str] = []
        try:
            bnode = get_node_for_field(bbody, path)
            enode = get_node_for_field(ebody, path)
        except (KeyError, IndexError, TypeError, CheckFailure) as exc:
            problems.append(f"{scenario} step {idx} {path}: cannot locate node: {exc}")
            continue
        if bnode.get("id") != node_id or enode.get("id") != node_id:
            path_problems.append(
                f"{scenario} step {idx} {path}: node identity {bnode.get('id')!r}/"
                f"{enode.get('id')!r} != expected {node_id!r}"
            )
        bval, eval_ = b_urls.get(path), e_urls.get(path)
        path_problems.extend(check_direct_origin(bval, bnode, f"{scenario} step {idx} {path}"))
        path_problems.extend(check_proxy_url(eval_, node_id, f"{scenario} step {idx} {path}"))
        if bnode != {**enode, "stream_url": bval}:
            path_problems.append(f"{scenario} step {idx} {path}: node differs beyond stream_url")
        problems.extend(path_problems)
        if not path_problems:
            verified_paths.add(path)
    # Nothing else in the expected step may differ.
    b_without = copy.deepcopy(bstep)
    e_without = copy.deepcopy(estep)
    b_without["response"]["body"] = remove_paths(bbody, list(expected))
    e_without["response"]["body"] = remove_paths(ebody, list(expected))
    if b_without != e_without:
        problems.append(f"{scenario} step {idx}: unrelated drift beyond the exact stream_url fields")
        return problems, verified_paths, False
    return problems, verified_paths, not problems


def verify_known_d4_step(
    scenario: str,
    idx: int,
    known: dict[str, tuple[str, str]],
    bbody: Any,
    ebody: Any,
) -> tuple[list[str], set[str], bool]:
    """Validate an enumerated known D4 persisted-node stream_url step."""
    problems: list[str] = []
    verified_paths: set[str] = set()
    b_urls = collect_stream_urls(bbody)
    e_urls = collect_stream_urls(ebody)
    changed = {p for p in set(b_urls) | set(e_urls) if b_urls.get(p) != e_urls.get(p)}
    if changed != set(known):
        missing = sorted(set(known) - changed)
        extra = sorted(changed - set(known))
        if missing:
            problems.append(f"{scenario} step {idx}: missing known D4 stream_url changes: {missing}")
        if extra:
            problems.append(f"{scenario} step {idx}: unexpected D4/extra stream_url drift: {extra}")
        return problems, verified_paths, False
    for path, (mode, node_id) in known.items():
        path_problems: list[str] = []
        if path in b_urls:
            path_problems.append(f"{scenario} step {idx} {path}: baseline already has stream_url {b_urls[path]!r}")
        if path not in e_urls:
            path_problems.append(f"{scenario} step {idx} {path}: edge stream_url is absent")
            problems.extend(path_problems)
            continue
        try:
            enode = get_node_for_field(ebody, path)
        except (KeyError, IndexError, TypeError, CheckFailure) as exc:
            problems.append(f"{scenario} step {idx} {path}: cannot locate node: {exc}")
            continue
        if enode.get("id") != node_id:
            path_problems.append(
                f"{scenario} step {idx} {path}: node identity {enode.get('id')!r} != expected {node_id!r}"
            )
        if mode == "proxy":
            path_problems.extend(check_proxy_url(e_urls[path], node_id, f"{scenario} step {idx} {path}"))
        elif mode == "direct":
            path_problems.extend(check_direct_origin(e_urls[path], enode, f"{scenario} step {idx} {path}"))
        else:
            path_problems.append(f"{scenario} step {idx} {path}: unknown known-D4 mode {mode!r}")
        problems.extend(path_problems)
        if not path_problems:
            verified_paths.add(path)
    return problems, verified_paths, not problems


def check(edge_dir: Path, baseline_dir: Path, *, all_c0: bool = False) -> tuple[int, int, int, int, list[str]]:
    problems: list[str] = []
    verified_steps: set[tuple[str, int]] = set()
    verified_fields: set[tuple[str, int, str]] = set()
    verified_d4_steps: set[tuple[str, int]] = set()
    verified_d4_fields: set[tuple[str, int, str]] = set()

    expected = FULL_EXPECTED if all_c0 else EXPECTED
    scenarios = list(expected)
    if all_c0:
        scenarios = sorted(p.stem for p in baseline_dir.glob("[0-9][0-9]-*.json"))
        if [s[:2] for s in scenarios] != [f"{n:02}" for n in range(1, 17)]:
            raise CheckFailure("expected one C0 baseline for each scenario 01-16")
    for scenario, extra in KNOWN_D4_STREAM_URL.items():
        if extra and scenario not in scenarios:
            scenarios.append(scenario)

    for scenario in scenarios:
        base = load_json(baseline_dir / f"{scenario}.json")
        edge = load_json(edge_dir / f"{scenario}.json")
        bsteps = base.get("steps")
        esteps = edge.get("steps")
        if not isinstance(bsteps, list) or not isinstance(esteps, list):
            problems.append(f"{scenario}: record has no steps list")
            continue
        bmap = index_steps(bsteps, "baseline", scenario, problems)
        emap = index_steps(esteps, "edge", scenario, problems)
        if set(bmap) != set(emap):
            problems.append(
                f"{scenario}: step index set drift baseline-only={sorted(set(bmap) - set(emap))} "
                f"edge-only={sorted(set(emap) - set(bmap))}"
            )
        expected_steps = expected.get(scenario, {})
        d4_steps = KNOWN_D4_STREAM_URL.get(scenario, {})
        if all_c0:
            if not bmap or list(bmap) != list(emap):
                problems.append(f"{scenario}: empty or reordered steps")
            for idx in bmap.keys() & emap.keys():
                if bmap[idx].get("name") != emap[idx].get("name"):
                    problems.append(f"{scenario} step {idx}: step name drift")
                if other_urls(bmap[idx]) != other_urls(emap[idx]):
                    problems.append(f"{scenario} step {idx}: stream_url drift outside response body")
                problems.extend(check_event_urls(scenario, idx, bmap[idx], emap[idx]))
        for idx in sorted(set(expected_steps) | set(d4_steps)):
            if idx not in bmap:
                problems.append(f"{scenario} step {idx}: missing expected step in baseline")
            if idx not in emap:
                problems.append(f"{scenario} step {idx}: missing expected step in edge")
            if idx not in bmap or idx not in emap:
                continue
            bstep, estep = bmap[idx], emap[idx]
            if bstep.get("name") != estep.get("name"):
                problems.append(
                    f"{scenario} step {idx}: step name drift {bstep.get('name')!r} != {estep.get('name')!r}"
                )
            bbody = bstep.get("response", {}).get("body")
            ebody = estep.get("response", {}).get("body")
            if idx in expected_steps:
                step_problems, paths, ok = verify_expected_step(
                    scenario, idx, expected_steps[idx], bstep, estep, bbody, ebody
                )
                problems.extend(step_problems)
                for path in paths:
                    verified_fields.add((scenario, idx, path))
                if ok:
                    verified_steps.add((scenario, idx))
            else:
                step_problems, paths, ok = verify_known_d4_step(
                    scenario, idx, d4_steps[idx], bbody, ebody
                )
                problems.extend(step_problems)
                for path in paths:
                    verified_d4_fields.add((scenario, idx, path))
                if ok:
                    verified_d4_steps.add((scenario, idx))
        # Any other step outside EXPECTED and the enumerated known D4 steps
        # must have no stream_url changes at all, even if unrelated fields differ.
        allowed = set(expected_steps) | set(d4_steps)
        if all_c0 and scenario == "09-users-scopes":
            # D3 removes the entire node list for a deleted user's JWT.
            before = bmap.get(40, {}).get("response", {})
            after = emap.get(40, {}).get("response", {})
            urls = collect_stream_urls(before.get("body"))
            if (bmap.get(40, {}).get("name") != "deleted user's JWT still reads nodes"
                    or before.get("status") != 200
                    or urls != {"/nodes/0/stream_url": "http://192.0.2.10:7382/stream/stream.m3u8"}
                    or before["body"]["nodes"][0].get("id") != HW
                    or after.get("status") != 401
                    or after.get("body") != {"auth_enabled": True, "error": "Authentication required"}):
                problems.append(f"{scenario} step 40: expected exact D3 deleted-user denial")
            allowed.add(40)
        for idx in sorted(set(bmap) & set(emap) - allowed):
            bbody = bmap[idx].get("response", {}).get("body")
            ebody = emap[idx].get("response", {}).get("body")
            b_urls = collect_stream_urls(bbody)
            e_urls = collect_stream_urls(ebody)
            changed = {p for p in set(b_urls) | set(e_urls)
                       if p not in b_urls or p not in e_urls or b_urls[p] != e_urls[p]}
            if changed:
                problems.append(
                    f"{scenario} step {idx}: unexpected stream_url drift outside expected/D4 steps: "
                    f"{sorted(changed)}"
                )
        # Also check steps present only on one side already reported above;
        # no stream_url-specific duplicate message needed.

    # Track actual unique verified sets, not hardcoded counts.
    expected_steps_set = {(s, i) for s, steps in expected.items() for i in steps}
    expected_fields_set = {(s, i, p) for s, steps in expected.items() for i, paths in steps.items() for p in paths}
    if verified_steps != expected_steps_set and not any("missing expected step" in p for p in problems):
        problems.append(f"verified expected steps {len(verified_steps)} != expected {len(expected_steps_set)}")
    if verified_fields != expected_fields_set and not any("missing expected" in p for p in problems):
        problems.append(f"verified expected fields {len(verified_fields)} != expected {len(expected_fields_set)}")
    if verified_d4_steps != D4_STEP_SET and not any("missing expected step" in p for p in problems):
        problems.append(f"verified known D4 steps {len(verified_d4_steps)} != expected {len(D4_STEP_SET)}")
    if verified_d4_fields != D4_FIELD_SET and not any("missing expected" in p for p in problems):
        problems.append(f"verified known D4 fields {len(verified_d4_fields)} != expected {len(D4_FIELD_SET)}")
    return (
        len(verified_steps),
        len(verified_fields),
        len(verified_d4_steps),
        len(verified_d4_fields),
        problems,
    )


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    src = ap.add_mutually_exclusive_group(required=True)
    src.add_argument("--gate", type=Path, help="gate directory containing edge/ records")
    src.add_argument("--edge-dir", type=Path, help="edge records directory")
    ap.add_argument("--baseline-dir", type=Path, default=DEFAULT_BASELINE)
    ap.add_argument("--all-c0", action="store_true", help="require all 16 C0 scenarios, including D3")
    args = ap.parse_args(argv)
    edge_dir = args.edge_dir if args.edge_dir is not None else args.gate / "edge"
    try:
        steps, fields, d4_steps, d4_fields, problems = check(edge_dir, args.baseline_dir, all_c0=args.all_c0)
    except CheckFailure as exc:
        print(f"FAIL: {exc}", file=sys.stderr)
        return 1
    if problems:
        print(f"FAIL: {len(problems)} proxy-difference violation(s):", file=sys.stderr)
        for problem in problems:
            print(f"- {problem}", file=sys.stderr)
        return 1
    print(
        f"PASS: exact {steps} proxy steps / {fields} stream_url fields verified; "
        f"{d4_steps} known D4 steps / {d4_fields} fields validated"
        + ("; D3 denial verified across full C0 suite" if args.all_c0 else "")
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
