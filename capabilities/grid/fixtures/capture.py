#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Capture the grid P1 fixtures from the current Python controller code.

Builds the FastAPI app in-process the way scripts/gen-controller-openapi.py
does (fake AppState, scratch working directory, no managers started), with
auth enabled and a JWT key generated for this run only. It does not contact a
running controller, start mDNS or the grid health loop, or write under
controller/.

Writes, next to this file:
  http.json     ordered request/response steps over every grid route
  denied.json   one denied-access case per write operation, plus 401 and 503
  events.json   events each step is expected to publish (grid publishes none)

Run from the repository root (needs the controller's Python dependencies):

  python3 capabilities/grid/fixtures/capture.py           # write
  python3 capabilities/grid/fixtures/capture.py --check   # exit 1 if stale

Every 2xx JSON body is validated against capabilities/grid/contract.schema.json.
Values of `last_seen` and `claimed_at` (time.monotonic()) are recorded as 0 and
listed in `volatile`: a replay compares their type, not their value.
"""
from __future__ import annotations

import argparse
import json
import os
import sys
import tempfile
from pathlib import Path

sys.dont_write_bytecode = True  # keep controller/ free of new __pycache__ files

HERE = Path(__file__).resolve().parent
CAP_DIR = HERE.parent
REPO = CAP_DIR.parents[1]
CONTROLLER = REPO / "controller"
VOLATILE_KEYS = {"last_seen", "claimed_at"}
G = "/api/v1/grid"

# (id, principal, method, path, query, body). body: dict/list -> JSON, str -> raw JSON text.
STEPS = [
    ("state-empty", "read", "GET", f"{G}/state", None, None),
    ("desks-list-empty", "read", "GET", f"{G}/desks", None, None),
    ("desk-register-a", "write", "POST", f"{G}/desks", None,
     {"id": "desk-a", "name": "Desk A", "host": "192.0.2.10", "port": 7380, "marks": ["mark-1"],
      "failover_group": "zone-1", "priority": 10}),
    ("desk-register-b-defaults", "write", "POST", f"{G}/desks", None,
     {"id": "desk-b", "host": "192.0.2.11", "failover_group": "zone-1", "priority": 5}),
    ("desk-register-missing-host", "write", "POST", f"{G}/desks", None, {"id": "desk-x"}),
    ("desk-register-invalid-json", "write", "POST", f"{G}/desks", None, "{not json"),
    ("desks-list", "read", "GET", f"{G}/desks", None, None),
    ("desk-get", "read", "GET", f"{G}/desks/desk-a", None, None),
    ("desk-get-missing", "read", "GET", f"{G}/desks/no-such-desk", None, None),
    ("desk-update", "write", "PUT", f"{G}/desks/desk-b", None, {"name": "Desk B", "priority": 7, "unknown": 1}),
    ("desk-update-missing", "write", "PUT", f"{G}/desks/no-such-desk", None, {"priority": 1}),
    ("failover-candidates", "read", "GET", f"{G}/desks/desk-a/failover-candidates", None, None),
    ("failover-candidates-unknown", "read", "GET", f"{G}/desks/no-such-desk/failover-candidates", None, None),
    ("claims-list-empty", "read", "GET", f"{G}/claims", None, None),
    ("claim", "write", "POST", f"{G}/claims", None, {"mark_id": "mark-1", "desk_id": "desk-a"}),
    ("claim-transfer", "write", "POST", f"{G}/claims", None, {"mark_id": "mark-1", "desk_id": "desk-b", "shared": True}),
    ("claim-missing-desk", "write", "POST", f"{G}/claims", None, {"mark_id": "mark-2"}),
    ("claims-list", "read", "GET", f"{G}/claims", None, None),
    ("claim-release-not-holder", "write", "DELETE", f"{G}/claims/mark-1", {"desk_id": "desk-a"}, None),
    ("claim-release-json-body", "write", "DELETE", f"{G}/claims/mark-1", None, {"desk_id": "desk-b"}),
    ("claim-second", "write", "POST", f"{G}/claims", None, {"mark_id": "mark-2", "desk_id": "desk-a"}),
    ("feeds-list-empty", "read", "GET", f"{G}/feeds", None, None),
    ("feed-register", "write", "POST", f"{G}/feeds", None,
     {"feed_id": "desk-a-feed", "desk_id": "desk-a", "name": "Desk A output",
      "hls_url": "http://192.0.2.10:7380/stream/stream.m3u8", "audio": True}),
    ("feed-register-missing-desk", "write", "POST", f"{G}/feeds", None, {"feed_id": "feed-x"}),
    ("feed-get", "read", "GET", f"{G}/feeds/desk-a-feed", None, None),
    ("feed-get-missing", "read", "GET", f"{G}/feeds/no-such-feed", None, None),
    ("feed-subscribe", "write", "POST", f"{G}/feeds/desk-a-feed/subscribe", None, {"desk_id": "desk-b"}),
    ("feed-subscribe-missing-desk", "write", "POST", f"{G}/feeds/desk-a-feed/subscribe", None, {}),
    ("feed-subscribe-unknown", "write", "POST", f"{G}/feeds/no-such-feed/subscribe", None, {"desk_id": "desk-b"}),
    ("feeds-list", "read", "GET", f"{G}/feeds", None, None),
    ("feed-unsubscribe", "write", "POST", f"{G}/feeds/desk-a-feed/unsubscribe", None, {"desk_id": "desk-b"}),
    ("feed-unsubscribe-empty-desk", "write", "POST", f"{G}/feeds/desk-a-feed/unsubscribe", None, {}),
    ("feed-unsubscribe-unknown", "write", "POST", f"{G}/feeds/no-such-feed/unsubscribe", None, {"desk_id": "desk-b"}),
    ("desk-update-any-attribute", "write", "PUT", f"{G}/desks/desk-b", None, {"online": False}),
    ("failover-candidates-after-offline", "read", "GET", f"{G}/desks/desk-a/failover-candidates", None, None),
    ("state-full", "read", "GET", f"{G}/state", None, None),
    ("desk-unregister", "write", "DELETE", f"{G}/desks/desk-a", None, None),
    ("desk-unregister-unknown", "write", "DELETE", f"{G}/desks/no-such-desk", None, None),
    ("state-after-unregister", "read", "GET", f"{G}/state", None, None),
    ("feed-unregister", "write", "DELETE", f"{G}/feeds/desk-a-feed", None, None),
    ("feed-unregister-missing", "write", "DELETE", f"{G}/feeds/desk-a-feed", None, None),
    ("state-final", "admin", "GET", f"{G}/state", None, None),
]

PRINCIPALS = {"read": ["read"], "write": ["read", "write"], "admin": ["admin"]}


def _matches(template: str, raw_path: str) -> bool:
    """A4 revision 2 template match: exact, `{name}` one segment, final `{name:path}` the rest."""
    have = raw_path.split("?")[0].split("/")[1:]
    want = template.split("/")[1:]
    for i, seg in enumerate(want):
        if seg.startswith("{") and seg.endswith(":path}"):
            return len(have) > i and all(have[i:])
        if i >= len(have) or (seg.startswith("{") and not have[i]) or (not seg.startswith("{") and seg != have[i]):
            return False
    return len(have) == len(want)


def _precedence(template: str) -> tuple:
    return tuple(0 if s.endswith(":path}") else 1 if s.startswith("{") else 2 for s in template.split("/")[1:])


def resolve_route(manifest: dict, method: str, path: str) -> str | None:
    """A4 revision 2 resolve_route: among matching templates that list the method,
    the highest precedence (static beats parameter beats tail, from the left)."""
    best = None
    for route in manifest["routes"]:
        if method in route["methods"] and _matches(route["path"], path) \
                and (best is None or _precedence(route["path"]) > _precedence(best["path"])):
            best = route
    return best["id"] if best else None


def scrub(value, pointer=""):
    """Replace volatile values with 0; return (value, pointers)."""
    found = []
    if isinstance(value, dict):
        out = {}
        for k, v in value.items():
            p = f"{pointer}/{k}"
            if k in VOLATILE_KEYS and isinstance(v, (int, float)) and not isinstance(v, bool):
                out[k] = 0
                found.append(p)
            else:
                out[k], more = scrub(v, p)
                found += more
        return out, found
    if isinstance(value, list):
        out = []
        for i, v in enumerate(value):
            item, more = scrub(v, f"{pointer}/{i}")
            out.append(item)
            found += more
        return out, found
    return value, found


def build(tmp: Path, with_grid: bool):
    os.environ.pop("OZMA_GRAPHQL", None)
    for p in (str(REPO), str(CONTROLLER)):
        if p not in sys.path:
            sys.path.insert(0, p)
    from api import build_app
    from auth import AuthConfig
    from grid import GridService
    from scenarios import ScenarioManager
    from state import AppState
    from transport import IdentityKeyPair

    state = AppState(node_token_store_path=tmp / "node-tokens.json")
    scenarios = ScenarioManager(tmp / "scenarios.json", state)
    grid = GridService(name="Fixture Grid", port=7381, data_dir=tmp / "grid") if with_grid else None
    keypair = IdentityKeyPair.generate()  # this run only; never stored
    app = build_app(state, scenarios, auth_config=AuthConfig(enabled=True, wireguard_bypass_subnets=[]),
                    jwt_keypair=keypair, grid=grid)
    return app, keypair, state


def request(client, tokens, principal, method, path, query, body):
    headers = {}
    if principal is not None:
        headers["Authorization"] = f"Bearer {tokens[principal]}"
    kwargs = {"params": query or None, "headers": headers}
    rec = {"method": method, "path": path}
    if query:
        rec["query"] = query
    if isinstance(body, str):
        headers["content-type"] = "application/json"
        kwargs["content"] = body.encode()
        rec["headers"] = [["content-type", "application/json"]]
        rec["body"] = body
    elif body is not None:
        kwargs["json"] = body
        rec["headers"] = [["content-type", "application/json"]]
        rec["json"] = body
    resp = client.request(method, path, **kwargs)
    out = {"status": resp.status_code}
    try:
        data = resp.json()
        data, volatile = scrub(data)
        out["json"] = data
    except ValueError:
        out["text"] = resp.text
        volatile = []
    return rec, out, volatile


def capture() -> dict[str, str]:
    from fastapi.testclient import TestClient
    from jsonschema import Draft202012Validator

    manifest = json.loads((CAP_DIR / "manifest.json").read_text())["manifest"]
    schema = json.loads((CAP_DIR / "contract.schema.json").read_text())
    inventory = json.loads((REPO / "docs/controller-migration/capability-map.json").read_text())["inventory"]
    write_ops = sorted({(m, r["path"], r["id"]) for r in manifest["routes"] if r.get("scope") != "read"
                        for m in r["methods"]})
    previous = Path.cwd()
    with tempfile.TemporaryDirectory(prefix="ozma-grid-fixtures-") as tmpdir:
        tmp = Path(tmpdir)
        os.chdir(tmp)
        try:
            app, keypair, state = build(tmp, with_grid=True)
            from auth import create_jwt
            tokens = {name: create_jwt(keypair, scopes, subject=f"fixture-{name}")
                      for name, scopes in PRINCIPALS.items()}
            client = TestClient(app, raise_server_exceptions=False)
            steps, problems, events = [], [], {}
            for sid, principal, method, path, query, body in STEPS:
                rec, out, volatile = request(client, tokens, principal, method, path, query, body)
                route = resolve_route(manifest, method, path)
                if route is None:
                    problems.append(f"{sid}: no manifest route for {method} {path}")
                if 200 <= out["status"] < 300 and "json" in out:
                    ref = f"http.{route}.{method}.response"
                    if ref not in schema["$defs"]:
                        problems.append(f"{sid}: contract has no {ref}")
                    else:
                        v = Draft202012Validator({"$defs": schema["$defs"], "$ref": f"#/$defs/{ref}"})
                        errs = sorted(e.message for e in v.iter_errors(out["json"]))
                        if errs:
                            problems.append(f"{sid}: response does not match {ref}: {errs[:3]}")
                step = {"id": sid, "route": route, "principal": principal, "request": rec, "response": out}
                if volatile:
                    step["volatile"] = volatile
                steps.append(step)
                events[sid] = []
            legacy_events = []
            while not state.events.empty():
                legacy_events.append(state.events.get_nowait())
            before = client.get(f"{G}/state", headers={"Authorization": f"Bearer {tokens['read']}"}).json()

            denied = []
            for method, template, route in write_ops:
                path = template.replace("{desk_id}", "desk-b").replace("{mark_id}", "mark-1") \
                             .replace("{feed_id}", "desk-a-feed")
                body = {"desk_id": "desk-b", "mark_id": "mark-9", "id": "desk-z", "host": "192.0.2.99",
                        "feed_id": "feed-z"} if method in ("POST", "PUT") else None
                rec, out, volatile = request(client, tokens, "read", method, path, None, body)
                denied.append({"id": f"denied-{route}-{method.lower()}", "route": route, "principal": "read",
                               "request": rec, "legacy_response": out,
                               "edge_expected": {"fault": "denied", "status": 403, "json": {"detail": "denied"}},
                               "effect": "none"})
            rec, out, _ = request(client, tokens, None, "POST", f"{G}/desks", None, {"id": "desk-z", "host": "h"})
            denied.append({"id": "unauthenticated-desks-write", "route": resolve_route(manifest, "POST", f"{G}/desks"),
                           "principal": None, "request": rec, "legacy_response": out,
                           "edge_expected": {"status": 401, "note": "answered by the edge before dispatch (A4 http)"},
                           "effect": "none"})
            after = client.get(f"{G}/state", headers={"Authorization": f"Bearer {tokens['read']}"}).json()
            if after != before:
                problems.append("a denied request changed grid state")

            (tmp / "no-grid").mkdir()
            app2, keypair2, _ = build(tmp / "no-grid", with_grid=False)
            client2 = TestClient(app2, raise_server_exceptions=False)
            token2 = create_jwt(keypair2, ["read"], subject="fixture-read")
            rec, out, _ = request(client2, {"read": token2}, "read", "GET", f"{G}/state", None, None)
            denied.append({"id": "unavailable-state", "route": resolve_route(manifest, "GET", f"{G}/state"),
                           "principal": "read", "request": rec, "legacy_response": out,
                           "edge_expected": {"fault": "unavailable", "status": 503, "json": {"detail": "unavailable"}},
                           "setup": "grid service not configured (build_app(grid=None)); under the core: capability "
                                    "not registered or not serving"})
        finally:
            os.chdir(previous)
    if problems:
        raise SystemExit("fixture problems:\n  " + "\n  ".join(problems))
    covered = {(s["request"]["method"], s["route"]) for s in steps}
    missing = sorted(f"{m} {r['id']}" for r in manifest["routes"] for m in r["methods"] if (m, r["id"]) not in covered)
    if missing:
        raise SystemExit(f"routes without a step: {missing}")
    source = {
        "capture": "capabilities/grid/fixtures/capture.py",
        "app": "controller/api.py build_app(AppState, ScenarioManager, auth_config=AuthConfig(enabled=True, "
               "wireguard_bypass_subnets=[]), jwt_keypair=<per-run>, grid=GridService(name='Fixture Grid', "
               "port=7381, data_dir=<tmp>))",
        "a3_inventory_sha256": inventory["controller_inventory_sha256"],
        "principals": {k: v for k, v in PRINCIPALS.items()},
        "volatile": "JSON pointers whose value is time.monotonic(); recorded as 0, compare type only",
    }
    http_doc = {"schema": "ozma.controller-migration.http-fixtures/1", "capability": "grid", "source": source,
                "stateful": True, "steps": steps}
    denied_doc = {"schema": "ozma.controller-migration.denied-fixtures/1", "capability": "grid", "source": source,
                  "precondition": "run after every step of http.json",
                  "note": ("legacy_response is the Python controller (auth middleware, insufficient_scope). "
                           "edge_expected is the A4 core edge: fault mapped once to HTTP, body {\"detail\": fault}. "
                           "P1 decides whether the edge keeps the legacy body for compatibility."),
                  "cases": denied}
    events_doc = {"schema": "ozma.controller-migration.event-fixtures/1", "capability": "grid", "source": source,
                  "publishes": manifest["events"]["publish"], "subscribes": manifest["events"]["subscribe"],
                  "observed_legacy_events": legacy_events,
                  "note": ("Grid publishes no events today (grid.py has no event bus access; AppState.events stayed "
                           "empty over every step). Each step therefore expects none."),
                  "expected": events}
    dump = lambda d: json.dumps(d, indent=2, ensure_ascii=False) + "\n"  # noqa: E731
    return {"http.json": dump(http_doc), "denied.json": dump(denied_doc), "events.json": dump(events_doc)}


def main() -> int:
    ap = argparse.ArgumentParser(description=(__doc__ or "").split("\n")[0])
    ap.add_argument("--check", action="store_true", help="exit 1 if the fixture files differ from a new capture")
    args = ap.parse_args()
    files = capture()
    stale = [n for n, t in files.items() if not (HERE / n).exists() or (HERE / n).read_text() != t]
    if args.check:
        for n in stale:
            print(f"stale: capabilities/grid/fixtures/{n}")
        if not stale:
            print("fixtures up to date")
        return 1 if stale else 0
    for name, text in files.items():
        (HERE / name).write_text(text, encoding="utf-8")
    print(f"wrote {', '.join(files)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
