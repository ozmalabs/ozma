#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Synthetic scenario proving the intentional proxy stream_url behavior.

Runs `proxy-stream-url-scenario.json` against:
1. the actual Python controller API in direct mode (legacy direct node origin);
2. the actual Python controller API in capability mode (`state.core_node_http`
   set, matching the legacy capability integration), proving the Python
   `_core_proxy_stream_url` predicate; and
3. the actual integrated Rust gateway (`ozma-controller` binary plus legacy
   capability) in an isolated temporary directory on loopback, when the
   rebuilt edge binary is available.

It does not edit baselines, acceptance files, production code or the saved
judge, and leaves no state in the checkout.
"""
from __future__ import annotations

import argparse
import copy
import io
import json
import os
import secrets
import shutil
import socket
import subprocess
import sys
import tarfile
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
SCENARIO = HERE / "proxy-stream-url-scenario.json"
TARGET_SH = HERE / "target.sh"
C0 = REPO / "docs" / "controller-migration" / "core-replay" / "scenarios" / "_node_wire.json"
HLS_ID = "hls-proxy-synthetic._ozma._udp.local."
PORT_MISMATCH_ID = "port-mismatch-synthetic._ozma._udp.local."
PATH_MISMATCH_ID = "path-mismatch-synthetic._ozma._udp.local."
DIRECT_HLS = "http://192.0.2.51:7382/stream/stream.m3u8"


def expected_proxy(node_id: str) -> str:
    from urllib.parse import quote
    return f"/api/v1/streams/{quote(node_id, safe='')}/hls/stream.m3u8"


def load_steps() -> list[dict[str, Any]]:
    scenario = json.loads(SCENARIO.read_text())
    wire = json.loads(C0.read_text())["bodies"]
    steps = []
    for raw in scenario["steps"]:
        step = copy.deepcopy(raw)
        if "body_ref" in step:
            body = copy.deepcopy(wire[step["body_ref"]])
            for key, value in (step.pop("body_patch", None) or {}).items():
                if value is None:
                    body.pop(key, None)
                else:
                    body[key] = value
            step["json"] = body
        steps.append(step)
    return steps


def clean_env() -> dict[str, str]:
    """Minimal environment for local gateway/tool subprocesses: no secrets."""
    env = {
        "PATH": os.environ.get("PATH", os.defpath),
        "HOME": os.environ.get("HOME", str(Path.home())),
        "LANG": os.environ.get("LANG", "C.UTF-8"),
    }
    if os.environ.get("PYTHONUSERBASE"):
        env["PYTHONUSERBASE"] = os.environ["PYTHONUSERBASE"]
    return env


def resolve_gateway_config(require_rust: bool) -> tuple[Path | None, Path | None, Path | None]:
    if not require_rust:
        return None, None, None
    sdk_env = os.environ.get("OZMA_GATE_SDK")
    if sdk_env:
        sdk = Path(sdk_env)
    else:
        sdk = REPO.parent / "sdk-b2" / "python" / "ozma-capability" / "src"
    if not (sdk / "ozma_capability").is_dir():
        raise SystemExit(
            "OZMA_GATE_SDK must point to the ozma_capability source directory "
            f"(or the standard path {REPO.parent / 'sdk-b2' / 'python' / 'ozma-capability' / 'src'} must exist)"
        )
    edge = Path(os.environ.get("OZMA_GATE_EDGE", REPO / "target/debug/ozma-controller"))
    tool = Path(os.environ.get("OZMA_GATE_TOOL", REPO / "target/debug/ozma-controller-auth"))
    if not edge.is_file():
        raise SystemExit(
            f"Rust gateway binary not found: {edge} (build it, set OZMA_GATE_EDGE, "
            "or pass --python-only explicitly to skip the Rust gateway)"
        )
    if not tool.is_file():
        raise SystemExit(f"Rust gateway JWT tool not found: {tool} (set OZMA_GATE_TOOL)")
    return sdk, edge, tool


def run_python_scenario(steps: list[dict[str, Any]], capability_mode: bool) -> dict[str, dict[str, Any]]:
    sys.path.insert(0, str(REPO / "tools" / "controller_migration"))
    sys.dont_write_bytecode = True
    import core_replay

    class CapabilityTarget(core_replay.PythonTarget):
        def start(self, profile: str):
            events = super().start(profile)
            if capability_mode:
                self.state.core_node_http = object()
            return events

    target = CapabilityTarget()
    results: dict[str, dict[str, Any]] = {}
    target.start("open")
    try:
        for step in steps:
            response = target.request(step["method"], step["path"], query=None, headers={},
                                      body=step.get("json"), has_body="json" in step, raw=None)
            if response["status"] != 200:
                raise SystemExit(f"Python {'capability' if capability_mode else 'direct'} step "
                                 f"{step['name']!r} returned {response['status']}")
            results[step["name"]] = response["body"]
    finally:
        target.stop()
    return results


def find_free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def run_rust_scenario(
    steps: list[dict[str, Any]],
    sdk: Path,
    edge: Path,
    tool: Path,
) -> dict[str, dict[str, Any]]:
    gate = Path(tempfile.mkdtemp(prefix="ozma-proxy-scenario-"))
    try:
        seed = gate / "seed"
        seed.mkdir(mode=0o700)
        subprocess.run(
            [str(tool), "jwt-issue", "--state-dir", str(seed), "--sub", "admin",
             "--scopes", "read", "--expiry", "3600"],
            check=True, capture_output=True, text=True, timeout=30, env=clean_env(),
        )
        (seed / "internal.secret").write_text(secrets.token_urlsafe(32))
        os.chmod(seed / "internal.secret", 0o600)
        archive = subprocess.check_output(
            ["git", "-C", str(REPO), "archive", "HEAD", "controller"],
            timeout=60, env=clean_env(),
        )
        with tarfile.open(fileobj=io.BytesIO(archive)) as tar:
            try:
                tar.extractall(gate, filter="data")
            except TypeError:
                tar.extractall(gate)
        port = find_free_port()
        env = clean_env()
        env.update({
            "GATE_DIR": str(gate), "GATE_MODE": "edge", "GATE_PORT": str(port),
            "GATE_PY": sys.executable, "GATE_SDK": str(sdk), "GATE_EDGE": str(edge),
            "GATE_TOOL": str(tool), "GATE_CONTROLLER": str(gate / "controller"),
            "GATE_C1": str(REPO / "ozma-controller-auth" / "gate"),
            "OZMA_REPLAY_PROFILE": "open", "OZMA_GATE_C0_REPO": str(REPO),
            "PYTHONUSERBASE": os.environ.get("PYTHONUSERBASE", str(Path.home() / ".local")),
        })
        try:
            subprocess.run([str(TARGET_SH), "reset"], env=env, check=True, capture_output=True,
                           text=True, timeout=120)
            base = f"http://127.0.0.1:{port}"
            results: dict[str, dict[str, Any]] = {}
            for step in steps:
                data = None
                headers = {}
                if "json" in step:
                    data = json.dumps(step["json"]).encode()
                    headers["content-type"] = "application/json"
                req = urllib.request.Request(base + step["path"], data=data, method=step["method"], headers=headers)
                try:
                    with urllib.request.urlopen(req, timeout=30) as resp:
                        body = json.loads(resp.read().decode())
                except urllib.error.HTTPError as exc:
                    raise SystemExit(f"Rust gateway step {step['name']!r} returned {exc.code}: "
                                     f"{exc.read().decode()[:300]}")
                results[step["name"]] = body
            return results
        finally:
            subprocess.run([str(TARGET_SH), "stop"], env=env, capture_output=True, text=True, timeout=30)
    finally:
        shutil.rmtree(gate, ignore_errors=True)


def check_mode(label: str, results: dict[str, dict[str, Any]], *, capability: bool) -> list[str]:
    problems: list[str] = []
    listing = results["list synthetic nodes"]["nodes"]
    by_id = {n["id"]: n for n in listing}
    for node_id in (HLS_ID, PORT_MISMATCH_ID, PATH_MISMATCH_ID):
        if node_id not in by_id:
            problems.append(f"{label}: list missing {node_id}")
    if HLS_ID in by_id:
        got = by_id[HLS_ID].get("stream_url")
        want = expected_proxy(HLS_ID) if capability else DIRECT_HLS
        if got != want:
            problems.append(f"{label}: list {HLS_ID} stream_url {got!r} != {want!r}")
    for node_id in (PORT_MISMATCH_ID, PATH_MISMATCH_ID):
        if node_id in by_id:
            got = by_id[node_id].get("stream_url")
            if capability:
                if got is not None:
                    problems.append(f"{label}: non-proxyable {node_id} unexpectedly has stream_url {got!r}")
            else:
                if not (isinstance(got, str) and got.startswith("http://192.0.2.")):
                    problems.append(f"{label}: direct baseline {node_id} should expose direct origin, got {got!r}")
    get_hls = results["get proxyable HLS synthetic node"].get("stream_url")
    want_hls = expected_proxy(HLS_ID) if capability else DIRECT_HLS
    if get_hls != want_hls:
        problems.append(f"{label}: get {HLS_ID} stream_url {get_hls!r} != {want_hls!r}")
    for step_name, node_id in (("get port-mismatch synthetic node", PORT_MISMATCH_ID),
                               ("get path-mismatch synthetic node", PATH_MISMATCH_ID)):
        got = results[step_name].get("stream_url")
        if capability and got is not None:
            problems.append(f"{label}: get non-proxyable {node_id} unexpectedly has stream_url {got!r}")
        if not capability and not (isinstance(got, str) and got.startswith("http://192.0.2.")):
            problems.append(f"{label}: direct baseline get {node_id} should expose direct origin, got {got!r}")
    if capability:
        # Node-list/get routes must never expose direct node origins. (The
        # registration response is unchanged baseline behavior and is not one
        # of the proxy differential fields.)
        visibility = {name: body for name, body in results.items()
                      if name == "list synthetic nodes" or name.startswith("get ")}
        serialized = json.dumps(visibility, sort_keys=True)
        if "http://192.0.2.51" in serialized or "http://192.0.2.52" in serialized or "http://192.0.2.53" in serialized:
            problems.append(f"{label}: direct node origin leaked into capability/gateway node list/get response")
    return problems


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--python-only", action="store_true", help="explicitly skip the Rust gateway run")
    args = ap.parse_args(argv)
    # Resolve configuration before PythonTarget imports strip OZMA_* from env.
    sdk, edge, tool = resolve_gateway_config(require_rust=not args.python_only)
    steps = load_steps()
    problems: list[str] = []
    direct = run_python_scenario(steps, capability_mode=False)
    problems.extend(check_mode("python-direct", direct, capability=False))
    cap = run_python_scenario(steps, capability_mode=True)
    problems.extend(check_mode("python-capability", cap, capability=True))
    rust = None
    if not args.python_only:
        assert sdk is not None and edge is not None and tool is not None
        rust = run_rust_scenario(steps, sdk, edge, tool)
        problems.extend(check_mode("rust-gateway", rust, capability=True))
        if rust["list synthetic nodes"]["nodes"][0].get("stream_url") != expected_proxy(HLS_ID):
            problems.append("rust-gateway: proxy differs from Python capability predicate")
    if problems:
        print("FAIL: synthetic proxy stream_url scenario:", file=sys.stderr)
        for problem in problems:
            print(f"- {problem}", file=sys.stderr)
        return 1
    modes = "python-direct, python-capability" + (", rust-gateway" if rust is not None else " (rust-gateway skipped: --python-only)")
    print(f"PASS: synthetic proxy stream_url scenario ({modes})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
