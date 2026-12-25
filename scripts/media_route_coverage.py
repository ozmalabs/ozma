"""Inventory DAG I HTTP registrations without starting the controller or worker."""

import argparse
import ast
import hashlib
import json
import re
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
BASE = "e4711a484"
DISPATCH = "ozma-media-parity/src/shadow/sqlite/progress_write_test/dispatch.rs"
PREFIX = "/api/v1/media/"


def python_operations(source, receiver, prefix=""):
    operations = set()
    for node in ast.walk(ast.parse(source)):
        if not isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            continue
        for call in node.decorator_list:
            if not isinstance(call, ast.Call) or not isinstance(call.func, ast.Attribute):
                continue
            obj = call.func.value
            if not isinstance(obj, ast.Name) or obj.id != receiver:
                continue
            verb = call.func.attr
            if verb not in ("get", "post", "put", "patch", "delete", "head", "options", "api_route"):
                continue
            kwargs = {kw.arg: kw.value for kw in call.keywords}
            path = ast.literal_eval(call.args[0] if call.args else kwargs["path"])
            if not path.startswith(prefix):
                continue
            methods = ast.literal_eval(kwargs["methods"]) if verb == "api_route" else [verb]
            for method in methods:
                key = method.upper(), path
                if key in operations:
                    raise ValueError(f"duplicate Python operation: {key}")
                operations.add(key)
    return operations


def index_routes(routes):
    operations = {}
    ids = set()
    for route in routes:
        rid = route["id"]
        if rid in ids or route["kind"] != "http" or not route["methods"]:
            raise ValueError(f"duplicate or invalid route: {rid}")
        ids.add(rid)
        for method in route["methods"]:
            key = method, route["path"]
            if key in operations:
                raise ValueError(f"duplicate HTTP operation: {key}")
            operations[key] = rid
    return operations


def worker_routes(source, routes, capability, *, baseline=False):
    # Reviewed expansion of signed_as(true, capability). Guard both the helpers
    # and the builder so a new branch cannot silently escape this inventory.
    constants = source[source.index("const PATH:"):source.index("struct Progress {")]
    builder = source[source.index("fn signed("):source.index("async fn router(")]
    digest = hashlib.sha256((constants + builder).encode()).hexdigest()
    expected = ("02ecbebebe1eaaa4d97d59a5f6ff586b735fbc849838fcfc85d9d1f7a8f915a6" if baseline else
                "4ae8842b0106e6274e1ff4b6f02b0fd7294da1842e6360365ab79094a394f497")
    if digest != expected:
        raise ValueError(f"review signed_as and route constants before updating inventory: {digest}")
    values = dict(re.findall(r'const (\w+): &str = "([^"]+)";', constants))
    names = ["ROUTE", "PROGRESS_READ", "BROWSE_READ", "HLS_ROUTE", "CONTENT_ROUTE",
             "HLS_POST", "HLS_CLOSE"]
    if not baseline:
        names.extend(["TRACKS", "SEARCH", "ITEM", "SELECT", "COLLECTIONS", "MEMBERS",
                      "LIBRARY", "CANDIDATES", "IDENTITY", "METADATA", "WATCH_READ", "WATCH_WRITE",
                      "WF_LIST", "WF_GET", "WF_SUBMIT", "WF_CANCEL", "WF_RECONSIDER", "WF_RESUME", "WF_DISPATCH",
                      "PLACE_LIST", "PLACE_PUT", "OPT_LIST", "OPT_PUT", "PLACE_JOBS", "PLACE_CANCEL",
                      "ACQUISITIONS", "ARTWORK", "SEERR", "HEALTH", "ROUTER_SEARCH",
                      "CONTROL", "PLAY", "OFFER_PLAY"])
    if capability == "media":
        names.append("ISSUE_ROUTE")
    cloned = [values[name] for name in names]
    # Case-sensitive Jellyfin aliases can have a collision suffix after .public.
    pattern = r'"([\w.]+\.public)"' if baseline else r'"([\w.]+\.public(?:\.[0-9a-f]{6})?)"'
    cloned.extend(re.findall(pattern, constants))
    if not baseline:
        # These two long IDs end in a truncated name plus digest instead of .public.
        cloned.extend(re.findall(r'"((?:emby\.)?videos\.item_id\.hls\.[\w.]+\.[0-9a-f]{8})"', constants))
    by_id = {route["id"]: route for route in routes}
    result = [by_id[rid] for rid in cloned]
    if not baseline:
        for rid, method, path in [("MOVIE_READ", "GET", "MOVIES"),
                                  ("MOVIE_CANCEL", "POST", "CANCEL_MOVIE")]:
            result.append(dict(id=values[rid], kind="http", methods=[method], path=values[path]))
    job = PREFIX + "hls-jobs/{job_id}"
    for rid, method, path in [
        (values["CONTINUE_READ"], "GET", values["CONTINUE"]),
        (values["JOB_GET"], "GET", job),
        (values["JOB_CANCEL"], "DELETE", job),
        ("media.playback.read", "GET", values["READ"]),
        ("media.playback.open", "POST", values["OPEN"]),
        ("media.playback.event", "POST", values["EVENT"]),
    ]:
        result.append({"id": rid, "kind": "http", "methods": [method], "path": path})
    return index_routes(result)


def inventory(read, *, baseline=False):
    routes = json.loads(read("capabilities/media/manifest.json"))["manifest"]["routes"]
    manifest = index_routes(routes)
    python = python_operations(read("controller/api.py"), "app", PREFIX)
    python |= python_operations(read("controller/jellyfin_compat.py"), "router")
    source = read(DISPATCH)
    media = worker_routes(source, routes, "media", baseline=baseline)
    probe = worker_routes(source, routes, "probe", baseline=baseline)
    rows = []
    for key in sorted(python | manifest.keys() | media.keys() | probe.keys()):
        rows.append(dict(method=key[0], path=key[1], python=key in python,
                         manifest=manifest.get(key), media=media.get(key), probe=probe.get(key)))
    counts = {"manifest_routes": len(routes), "python_operations": len(python),
              "manifest_operations": len(manifest)}
    for name, worker in [("media", media), ("probe", probe)]:
        counts[name] = dict(
            registered_routes=len(set(worker.values())), registered_operations=len(worker),
            manifest_registered=len(manifest.keys() & worker.keys()),
            manifest_missing=len(manifest.keys() - worker.keys()),
            python_registered_outside_manifest=len((python & worker.keys()) - manifest.keys()),
            python_missing=len(python - worker.keys()),
            fixture_only=len(worker.keys() - python - manifest.keys()),
        )
    return {"counts": counts, "operations": rows}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", action="store_true", help=f"read all inputs from Git {BASE}")
    args = parser.parse_args()

    def read(path):
        if args.baseline:
            return subprocess.check_output(["git", "show", f"{BASE}:{path}"], cwd=ROOT, text=True)
        return (ROOT / path).read_text(encoding="utf-8")

    print(json.dumps(inventory(read, baseline=args.baseline), indent=2, sort_keys=True))


if __name__ == "__main__":
    main()
