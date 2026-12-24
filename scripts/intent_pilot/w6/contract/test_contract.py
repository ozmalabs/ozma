#!/usr/bin/env python3
"""I1/E1 tests for the W6 two-tenant synthetic read contract.

Runs the unmodified W6 site in real Playwright browsers from separate
loopback origins and persistent profiles, records a sanitized browser-local
L1 trace, replays frozen synthetic responses through the network-disabled
Rust L2 runner, and compares both independently with ``oracle.py``.
"""

from __future__ import annotations

import copy
import json
import os
import re
import shutil
import subprocess
import tempfile
import threading
import unittest
from contextlib import contextmanager
from pathlib import Path
from unittest import mock
from urllib.parse import parse_qsl, urlencode, urlsplit
from urllib.request import Request, urlopen

from playwright.sync_api import sync_playwright

import oracle
from fixture_extension import make_server
from seed import CONTENT_MARKERS, PROFILES, SECRET_MARKERS, TENANT_NAMES, WIRE_TENANT, seed
from trace_schema import validate_trace

HERE = Path(__file__).resolve().parent
RECORDER_JS = (HERE / "recorder.js").read_text(encoding="utf-8")
RESULTS_DIR = HERE / "results"
L2_DIR = HERE / "rust_l2"
L2_BINARY = L2_DIR / "target" / "debug" / "w6-contract-l2"
TMP_ROOT = Path("/tmp/opencode")


def equal(label, actual, expected):
    if actual != expected:
        raise AssertionError(f"{label}: {actual!r} != {expected!r}")


def build_l2_binary():
    result = subprocess.run(
        [
            "cargo",
            "build",
            "--offline",
            "--manifest-path",
            str(L2_DIR / "Cargo.toml"),
        ],
        capture_output=True,
        text=True,
        timeout=180,
    )
    if result.returncode != 0:
        raise RuntimeError(f"failed to build Rust L2 runner:\n{result.stderr}")


@contextmanager
def running_servers(version: str):
    started = {}
    for tenant in TENANT_NAMES:
        server = make_server(tenant, version)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        started[tenant] = (server, thread, f"http://127.0.0.1:{server.server_port}")
    try:
        yield started
    finally:
        for server, thread, _ in started.values():
            server.shutdown()
            server.server_close()
            thread.join(timeout=5)


def expected_paths(tenant: str, version: str) -> list[str]:
    paths = []
    for step in oracle.expected_responses(tenant, version):
        query = urlencode(list(step["query"].items()))
        paths.append(f"{step['path']}?{query}")
    return paths


def status_kind(text: str) -> str:
    if re.match(r"^Channel .* — loaded 0 messages\.$", text):
        return "empty"
    if re.match(r"^Channel .* — loaded \d+ messages\.$", text):
        return "loaded"
    if text.startswith("Channel ") and " — load failed:" in text:
        return "load_failed"
    if re.match(r"^Channel .* — \d+ messages loaded\.$", text):
        return "older_loaded"
    if re.match(r"^Channel .* — applied \d+ events?, sequence \d+\.$", text):
        return "events_applied"
    if re.match(r"^Channel .* — \d+ messages, sequence \d+\.$", text):
        return "cached_return"
    if text.startswith("Loading "):
        return "loading"
    return "unknown"


def _unquote_name(value: str) -> str:
    try:
        return json.loads(f'"{value}"')
    except json.JSONDecodeError:
        return value


def parse_aria_model(snapshot: str, focus_order: list[str]) -> dict:
    model = {
        "banner": {"heading": None, "status": None},
        "navigation": {"role": "navigation", "name": None, "buttons": []},
        "main": {
            "role": "main",
            "name": None,
            "list": {"role": "list", "name": None, "items": []},
            "older": None,
        },
        "focus_order": list(focus_order),
    }
    section = None
    for raw_line in snapshot.splitlines():
        line = raw_line.strip()
        if line.startswith("- banner"):
            section = "banner"
            continue
        if line.startswith("- navigation "):
            section = "navigation"
            match = re.match(r'^- navigation "(.*)":?$', line)
            if match:
                model["navigation"]["name"] = _unquote_name(match.group(1))
            continue
        if line.startswith("- main "):
            section = "main"
            match = re.match(r'^- main "(.*)":?$', line)
            if match:
                model["main"]["name"] = _unquote_name(match.group(1))
            continue
        if section == "banner" and line.startswith("- heading "):
            match = re.match(r'^- heading "(.*)" \[level=(\d+)\]$', line)
            if match:
                model["banner"]["heading"] = {
                    "role": "heading",
                    "name": _unquote_name(match.group(1)),
                    "level": int(match.group(2)),
                }
            continue
        if section == "banner" and line.startswith("- status:"):
            text = line[len("- status:") :].strip()
            if len(text) >= 2 and text.startswith('"') and text.endswith('"'):
                text = _unquote_name(text[1:-1])
            model["banner"]["status"] = {"role": "status", "name": text}
            continue
        if section == "navigation" and line.startswith("- button "):
            match = re.match(r'^- button "(.*)"(.*)$', line)
            if match:
                name = _unquote_name(match.group(1))
                states = match.group(2)
                ids = {"Channel a": "a", "Channel b": "b", "Apply events": "events"}
                button_id = ids[name]
                pressed = None if button_id == "events" else ("[pressed]" in states)
                model["navigation"]["buttons"].append(
                    {
                        "id": button_id,
                        "role": "button",
                        "name": name,
                        "pressed": pressed,
                        "disabled": "[disabled]" in states,
                    }
                )
            continue
        if section == "main" and line.startswith("- list "):
            match = re.match(r'^- list "(.*)":?$', line)
            if match:
                model["main"]["list"]["name"] = _unquote_name(match.group(1))
            continue
        if section == "main" and line.startswith("- listitem:"):
            match = re.match(r'^- listitem: "(.*)"$', line)
            if match:
                model["main"]["list"]["items"].append(
                    {"role": "listitem", "name": _unquote_name(match.group(1))}
                )
            continue
        if section == "main" and line.startswith("- button "):
            match = re.match(r'^- button "(.*)"(.*)$', line)
            if match:
                name = _unquote_name(match.group(1))
                model["main"]["older"] = {
                    "id": "older",
                    "role": "button",
                    "name": name,
                    "disabled": "[disabled]" in match.group(2),
                }
            continue
    return model


def collect_focus_order(page) -> list[str]:
    # Click a non-interactive point to reset sequential focus navigation.
    page.locator("body").click(position={"x": 1, "y": 1})
    sequence: list[str] = []
    for _ in range(12):
        page.keyboard.press("Tab")
        active = page.evaluate(
            """() => {
                const el = document.activeElement;
                return el && el.id ? el.id : (el ? el.tagName : "");
            }"""
        )
        if active == "BODY":
            if sequence:
                continue
            continue
        if active in sequence:
            break
        sequence.append(active)
    if "a" in sequence:
        index = sequence.index("a")
        sequence = sequence[index:] + sequence[:index]
    return sequence


def capture_l0_observation(page, tenant: str, action: str) -> dict:
    channel = page.locator("nav button[aria-pressed=true]").get_attribute("id")
    status_text = page.locator("#status").text_content().strip()
    rows = page.locator("#rows > [data-id]").evaluate_all(
        """nodes => nodes.map(node => ({
            id: Number(node.dataset.id),
            revision: Number(node.dataset.revision),
            author: node.querySelector('.author').textContent.trim(),
            text: node.querySelector('.text').textContent.trim()
        }))"""
    )
    controls = page.evaluate(
        """() => Object.fromEntries(
            ['a', 'b', 'events', 'older'].map(id => {
                const el = document.getElementById(id);
                return [id, el && !el.disabled ? 'enabled' : 'disabled'];
            })
        )"""
    )
    focus_order = collect_focus_order(page)
    aria_snapshot = page.locator("body").aria_snapshot()
    accessibility = parse_aria_model(aria_snapshot, focus_order)
    kind = status_kind(status_text)
    return {
        "action": action,
        "tenant": tenant,
        "channel": channel,
        "rows": [
            {
                "tenant": tenant,
                "channel": channel,
                "id": row["id"],
                "revision": row["revision"],
                "author": row["author"],
                "text": row["text"],
            }
            for row in rows
        ],
        "status_text": status_text,
        "status_kind": kind,
        "empty": kind == "empty",
        "error": kind == "load_failed",
        "controls": controls,
        "accessibility": accessibility,
        "focus_order": focus_order,
    }


def anchor_offset(page, row_id: int) -> float | None:
    return page.evaluate(
        """id => {
            const row = document.querySelector('#rows [data-id="' + id + '"]');
            if (!row) return null;
            return row.offsetTop - row.parentElement.scrollTop;
        }""",
        str(row_id),
    )


def compare_l0_to_oracle(actual: dict, expected: dict):
    for key in (
        "action",
        "channel",
        "rows",
        "status_text",
        "status_kind",
        "empty",
        "error",
        "controls",
        "accessibility",
        "focus_order",
    ):
        equal(f"L0 oracle {actual['action']} {key}", actual[key], expected[key])


def run_site_workflow(
    pw,
    tenant: str,
    version: str,
    server,
    origin: str,
    profile_root: Path,
):
    expected_responses = oracle.expected_responses(tenant, version)
    expected_views = oracle.expected_views(tenant, version)
    expected_traces = oracle.expected_sanitized_requests(tenant, version)
    expected_views_trace = oracle.expected_sanitized_views(tenant, version)
    guard_before = server.guard_snapshot()
    equal(
        "seed guard state",
        guard_before,
        oracle.expected_server_snapshot(tenant, version),
    )

    profile_dir = profile_root / PROFILES[tenant]
    profile_dir.mkdir(parents=True, exist_ok=True)
    context = pw.firefox.launch_persistent_context(
        str(profile_dir), headless=True, service_workers="block"
    )
    page = context.pages[0] if context.pages else context.new_page()
    browser_version = context.browser.version if context.browser else "unknown"
    page_requests: list[str] = []
    page.on("request", lambda request: page_requests.append(request.url))
    pending_responses = []
    page.on(
        "response",
        lambda response: pending_responses.append(response)
        if urlsplit(response.url).path in ("/history", "/events")
        else None,
    )

    def route_handler(route):
        if route.request.url.startswith(origin + "/") or route.request.url == origin:
            route.continue_()
        else:
            route.abort()

    context.route("**/*", route_handler)
    config = json.dumps({"tenant": tenant, "profile": PROFILES[tenant]})
    context.add_init_script(
        script=f"window.__OZMA_W6_CONTRACT_CONFIG__ = {config};\n{RECORDER_JS}"
    )

    consumed = 0
    captured_steps = []
    actual_views = []
    trace_views = []
    anchor_id = expected_views[0]["rows"][0]["id"]

    def take_responses(expected_count: int) -> list:
        nonlocal consumed
        new = pending_responses[consumed:]
        consumed = len(pending_responses)
        if len(new) != expected_count:
            raise AssertionError(
                f"expected {expected_count} contract responses, got {len(new)}"
            )
        return new

    def record_step(action: str, responses: list):
        for response in responses:
            parts = urlsplit(response.url)
            query = dict(parse_qsl(parts.query, keep_blank_values=True))
            captured_steps.append(
                {
                    "action": action,
                    "method": response.request.method,
                    "path": parts.path,
                    "query": query,
                    "status": response.status,
                    "body": response.json(),
                }
            )

    def wait_for_view(view: dict):
        rows = [
            {
                "id": row["id"],
                "revision": row["revision"],
                "author": row["author"],
                "text": row["text"],
            }
            for row in view["rows"]
        ]
        page.wait_for_function(
            """expected => {
                const nodes = [...document.querySelectorAll('#rows > [data-id]')];
                const status = document.getElementById('status').textContent.trim();
                const pressed = document.querySelector('nav button[aria-pressed="true"]');
                const controls = {};
                for (const id of ['a', 'b', 'events', 'older']) {
                    const el = document.getElementById(id);
                    controls[id] = el && !el.disabled ? 'enabled' : 'disabled';
                }
                return status === expected.status &&
                    pressed && pressed.id === expected.channel &&
                    nodes.length === expected.rows.length &&
                    nodes.every((node, index) =>
                        Number(node.dataset.id) === expected.rows[index].id &&
                        Number(node.dataset.revision) === expected.rows[index].revision &&
                        node.querySelector('.author').textContent.trim() === expected.rows[index].author &&
                        node.querySelector('.text').textContent.trim() === expected.rows[index].text) &&
                    Object.keys(expected.controls).every(key =>
                        controls[key] === expected.controls[key]);
            }""",
            arg={
                "status": view["status_text"],
                "channel": view["channel"],
                "rows": rows,
                "controls": view["controls"],
            },
            timeout=5000,
        )

    try:
        page.goto(origin + "/")
        wait_for_view(expected_views[0])
        page.add_style_tag(
            content="#rows {max-height: 55px; overflow-anchor: none}"
        )
        record_step("open", take_responses(1))
        page.evaluate(
            "window.__ozmaW6ContractRecorder.gesture('open')"
        )
        trace_views.append(
            page.evaluate(
                "window.__ozmaW6ContractRecorder.captureView('open')"
            )
        )
        actual_views.append(capture_l0_observation(page, tenant, "open"))

        actions = [
            ("older", "older", 1),
            ("events", "events", 2),
            ("switch_b", "b", 3),
            ("return_a", "a", 4),
        ]
        saved_anchor = None
        for action, button_id, index in actions:
            expected = expected_views[index]
            before_anchor = anchor_offset(page, anchor_id)
            if action == "switch_b":
                saved_anchor = before_anchor
            page.evaluate(
                "action => window.__ozmaW6ContractRecorder.gesture(action)",
                action,
            )
            button = page.locator("#" + button_id)
            button.focus()
            button.press("Enter")
            wait_for_view(expected)
            responses = take_responses(1 if action != "return_a" else 0)
            if responses:
                record_step(action, responses)
            trace_views.append(
                page.evaluate(
                    "action => window.__ozmaW6ContractRecorder.captureView(action)",
                    action,
                )
            )
            actual_views.append(capture_l0_observation(page, tenant, action))
            if action in ("older", "events"):
                after_anchor = anchor_offset(page, anchor_id)
                if before_anchor is None or after_anchor is None:
                    raise AssertionError(f"{action} lost anchor row")
                if abs(after_anchor - before_anchor) > 1:
                    raise AssertionError(
                        f"{action} lost scroll anchor: {before_anchor} -> {after_anchor}"
                    )
            if action == "return_a":
                after_anchor = anchor_offset(page, anchor_id)
                if saved_anchor is None or after_anchor is None:
                    raise AssertionError("return lost anchor row")
                if abs(after_anchor - saved_anchor) > 1:
                    raise AssertionError(
                        f"return lost scroll anchor: {saved_anchor} -> {after_anchor}"
                    )

        trace = page.evaluate("window.__ozmaW6ContractRecorder.dump()")
        browser_schema_ok = page.evaluate(
            "trace => window.__ozmaW6ContractRecorder.validateTrace(trace)",
            trace,
        )
        tampered = copy.deepcopy(trace)
        tampered["entries"][0]["headers"] = {"cookie": "never"}
        browser_tamper_rejected = page.evaluate(
            "trace => !window.__ozmaW6ContractRecorder.validateTrace(trace)",
            tampered,
        )
    finally:
        context.close()

    # L0 observations vs independent oracle.
    for actual, expected in zip(actual_views, expected_views, strict=True):
        compare_l0_to_oracle(actual, expected)

    # Captured L1 responses match fixture/oracle contract.
    for captured, expected in zip(captured_steps, expected_responses, strict=True):
        equal(
            f"fixture response status {captured['action']}",
            captured["status"],
            expected["status"],
        )
        equal(
            f"fixture response body {captured['action']}",
            captured["body"],
            expected["body"],
        )
        equal(
            f"fixture request query {captured['action']}",
            captured["query"],
            expected["query"],
        )
        equal(
            f"fixture request path {captured['action']}",
            captured["path"],
            expected["path"],
        )

    # Server request and guard checks.
    equal(
        "server contract requests",
        server.contract_requests(),
        expected_paths(tenant, version),
    )
    if any(entry["method"] != "GET" for entry in server.request_log):
        raise AssertionError("L0 issued a non-GET request")
    equal(
        "server read marker/presence/mutation guard",
        server.guard_snapshot(),
        guard_before,
    )
    for url in page_requests:
        if url.startswith("http") and not url.startswith(origin + "/"):
            raise AssertionError(f"profile issued cross-origin request: {url}")

    # Browser-local schema and sanitized trace vs oracle.
    if not browser_schema_ok:
        raise AssertionError("browser-local schema rejected its own trace")
    if not browser_tamper_rejected:
        raise AssertionError("browser-local schema accepted forbidden headers")
    if not validate_trace(trace):
        raise AssertionError("independent Python schema rejected L1 trace")
    if validate_trace(tampered):
        raise AssertionError("independent Python schema accepted forbidden headers")
    equal("trace binding", trace["binding"], {"tenant": tenant, "profile": PROFILES[tenant]})
    gestures = [e["action"] for e in trace["entries"] if e["kind"] == "gesture"]
    equal(
        "trace gestures",
        gestures,
        ["open", "older", "events", "switch_b", "return_a"],
    )
    trace_requests = [e for e in trace["entries"] if e["kind"] == "request"]
    equal("trace requests vs oracle", trace_requests, expected_traces)
    equal("trace view count vs oracle", len(trace_views), len(expected_views_trace))
    for actual_view, expected_view in zip(
        trace_views, expected_views_trace, strict=True
    ):
        actual_without_focus = {
            key: value for key, value in actual_view.items() if key != "focus"
        }
        equal(
            f"trace view {actual_view['action']} vs oracle",
            actual_without_focus,
            expected_view,
        )
        allowed_focus = oracle.FOCUS_AFTER_ACTION[actual_view["action"]]
        if actual_view["focus"] not in allowed_focus:
            raise AssertionError(
                f"trace view {actual_view['action']} focus {actual_view['focus']!r} "
                f"not in oracle safe set {sorted(allowed_focus)!r}"
            )
    trace_json = json.dumps(trace, ensure_ascii=False)
    for marker in CONTENT_MARKERS + SECRET_MARKERS:
        if marker in trace_json:
            raise AssertionError("raw marker leaked into sanitized L1 trace")

    return {
        "tenant": tenant,
        "profile": PROFILES[tenant],
        "origin": origin,
        "profile_dir": str(profile_dir),
        "browser_version": browser_version,
        "captured_steps": captured_steps,
        "trace": trace,
        "actual_views": actual_views,
        "browser_schema_ok": browser_schema_ok,
        "browser_tamper_rejected": browser_tamper_rejected,
    }


def build_manifest(workflows: list[dict], version: str) -> dict:
    scenarios = []
    for workflow in workflows:
        scenarios.append(
            {
                "name": f"{workflow['tenant']}-{version}",
                "tenant": workflow["tenant"],
                "profile": workflow["profile"],
                "origin": workflow["origin"],
                "version": version,
                "steps": copy.deepcopy(workflow["captured_steps"]),
            }
        )
    return {"schema_version": 1, "scenarios": scenarios}


NETWORK_SYSCALL_RE = re.compile(
    r"\b(socket|connect|bind|listen|accept|sendto|recvfrom|"
    r"sendmsg|recvmsg|getsockname|getpeername)\b"
)


def require_strace() -> str:
    strace = shutil.which("strace")
    if not strace:
        raise AssertionError("strace requested but unavailable; refusing to skip network instrumentation")
    return strace


def run_network_proof(use_strace: bool = True):
    """Run the binary's libseccomp negative proof, optionally under strace."""
    TMP_ROOT.mkdir(parents=True, exist_ok=True)
    strace = require_strace() if use_strace else None
    with tempfile.TemporaryDirectory(dir=str(TMP_ROOT)) as temporary:
        temp = Path(temporary)
        command = [str(L2_BINARY), "--prove-network-denied"]
        strace_log = temp / "proof.strace"
        if use_strace:
            command = [
                strace,
                "-f",
                "-e",
                "trace=network",
                "-o",
                str(strace_log),
                *command,
            ]
        result = subprocess.run(
            command, capture_output=True, text=True, timeout=15
        )
        if result.returncode != 0:
            raise AssertionError(
                f"L2 network denial proof failed: {result.stderr!r} {result.stdout!r}"
            )
        proof = json.loads(result.stdout)
        if not proof.get("seccomp_installed"):
            raise AssertionError("libseccomp was not installed before proof")
        if not proof.get("socket_denied") or proof.get("socket_errno") != 1:
            raise AssertionError(f"socket was not denied with EPERM: {proof}")
        if not proof.get("connect_denied") or proof.get("connect_errno") != 1:
            raise AssertionError(f"connect was not denied with EPERM: {proof}")
        evidence = {
            "strace_requested": use_strace,
            "strace_instrumented": use_strace,
        }
        if use_strace:
            if not strace_log.exists():
                raise AssertionError("strace proof log was not produced")
            log_lines = strace_log.read_text(
                encoding="utf-8", errors="replace"
            ).splitlines()
            socket_denied = [
                line
                for line in log_lines
                if "socket(" in line and "= -1 EPERM" in line
            ]
            connect_denied = [
                line
                for line in log_lines
                if "connect(" in line and "= -1 EPERM" in line
            ]
            if not socket_denied:
                raise AssertionError("strace did not observe denied socket")
            if not connect_denied:
                raise AssertionError("strace did not observe denied connect")
            evidence.update(
                {
                    "socket_denied_lines": len(socket_denied),
                    "connect_denied_lines": len(connect_denied),
                }
            )
        return proof, evidence


def run_l2(
    manifest: dict,
    *,
    reject: bool = False,
    use_strace: bool = False,
):
    TMP_ROOT.mkdir(parents=True, exist_ok=True)
    strace = require_strace() if use_strace else None
    network_lines: list[str] = []
    with tempfile.TemporaryDirectory(dir=str(TMP_ROOT)) as temporary:
        temp = Path(temporary)
        manifest_path = temp / "replay.json"
        manifest_path.write_text(
            json.dumps(manifest, ensure_ascii=False), encoding="utf-8"
        )
        command = [str(L2_BINARY), "--replay", str(manifest_path)]
        strace_log = temp / "strace.log"
        if use_strace:
            command = [
                strace,
                "-f",
                "-e",
                "trace=network",
                "-o",
                str(strace_log),
                *command,
            ]
        result = subprocess.run(
            command, capture_output=True, text=True, timeout=15
        )
        if use_strace:
            if not strace_log.exists():
                raise AssertionError("strace requested but replay log missing")
            text = strace_log.read_text(encoding="utf-8", errors="replace")
            network_lines = [
                line for line in text.splitlines() if NETWORK_SYSCALL_RE.search(line)
            ]
    if reject:
        if result.returncode == 0 or result.stdout.strip() or not result.stderr.strip():
            raise AssertionError(
                f"L2 did not reject canary cleanly: {result.returncode} "
                f"{result.stdout!r} {result.stderr!r}"
            )
        return result, network_lines
    if result.returncode != 0:
        raise AssertionError(f"L2 replay failed: {result.stderr}")
    output = json.loads(result.stdout)
    return output, network_lines


def compare_l2_to_oracle(output: dict, workflows: list[dict], version: str):
    equal("L2 schema version", output["schema_version"], 1)
    equal("L2 network_used flag", output["network_used"], False)
    equal("L2 network denial mechanism", output.get("network_denial"), "libseccomp")
    replays = {replay["tenant"]: replay for replay in output["replays"]}
    equal(
        "L2 tenants",
        sorted(replays),
        sorted(workflow["tenant"] for workflow in workflows),
    )
    for workflow in workflows:
        tenant = workflow["tenant"]
        replay = replays[tenant]
        equal("L2 replay name", replay["name"], f"{tenant}-{version}")
        equal("L2 replay profile", replay["profile"], PROFILES[tenant])
        equal("L2 replay origin", replay["origin"], workflow["origin"])
        equal("L2 replay version", replay["version"], version)
        equal("L2 replay wire tenant", replay["wire_tenant"], WIRE_TENANT)
        expected_views = oracle.expected_views(tenant, version)
        equal("L2 view count", len(replay["views"]), len(expected_views))
        for actual, expected in zip(replay["views"], expected_views, strict=True):
            for key in (
                "action",
                "channel",
                "rows",
                "seq",
                "next",
                "status_text",
                "status_kind",
                "empty",
                "error",
                "controls",
                "accessibility",
                "focus_order",
            ):
                equal(f"L2 oracle {tenant} {actual['action']} {key}", actual[key], expected[key])


def scan_results_for_markers():
    markers = CONTENT_MARKERS + SECRET_MARKERS
    for path in RESULTS_DIR.glob("*.json"):
        text = path.read_text(encoding="utf-8")
        for marker in markers:
            if marker in text:
                raise AssertionError(f"raw marker leaked into {path.name}")


class ContractE1Tests(unittest.TestCase):
    results = {
        "contract": "I1/E1",
        "scope": "synthetic W6 read contract only; no live promotion",
        "checks": {},
        "tenants": {},
        "l1_trace": {},
        "l2_replay": {},
        "heldout_v2": {},
        "canaries": {},
        "mutation_guards": {},
        "sanitization": {},
        "limitations": [
            "The unmodified W6 page hard-codes wire tenant 'demo'; the two tenants are scoped by separate loopback origins and persistent browser profiles, while oracle tuples carry the profile-scoped tenant ID.",
            "L2 is offline read replay with a synthetic four-response workflow; it installs a Linux libseccomp filter denying socket/connect before replay and requires strace when instrumented checks are requested; it does not cover writes, notifications, live events, reconnects, or arbitrary routes.",
            "Local semantic checks in the reused Rust client catch same-shape revision/gap/cursor/envelope errors, but a same-shape payload containing another tenant's otherwise-valid rows is caught only by independent oracle/server authorization; that remains a conformance dependency and suspends that invariant.",
            "Accessibility comparison covers the fixture's ARIA snapshot, accessible names, keyboard focus order, empty state and denied error state in Firefox 146; it is not a cross-engine or full WCAG audit.",
            "L1 replay inputs are synthetic fixture responses only; no real session capture, headers, cookies or storage values are recorded.",
            "No native view, live L3 binding, performance claim, or E2/E3 result is established by this contract run.",
        ],
    }
    saved_traces = {}
    browser_version = None
    network_proof = None

    @classmethod
    def setUpClass(cls):
        RESULTS_DIR.mkdir(parents=True, exist_ok=True)
        build_l2_binary()

    @classmethod
    def tearDownClass(cls):
        scan_results_for_markers()
        (RESULTS_DIR / "l1_traces.json").write_text(
            json.dumps(cls.saved_traces, ensure_ascii=False, indent=2),
            encoding="utf-8",
        )
        scan_results_for_markers()
        (RESULTS_DIR / "contract-results.json").write_text(
            json.dumps(cls.results, ensure_ascii=False, indent=2),
            encoding="utf-8",
        )
        scan_results_for_markers()

    def setUp(self):
        TMP_ROOT.mkdir(parents=True, exist_ok=True)

    def _run_version(self, version: str, record_key: str, *extra_steps):
        self.results["checks"].setdefault(record_key, {})
        with running_servers(version) as bundle:
            with tempfile.TemporaryDirectory(dir=str(TMP_ROOT)) as profile_root:
                profile_root_path = Path(profile_root)
                workflows = []
                with sync_playwright() as pw:
                    for tenant in TENANT_NAMES:
                        server, _, origin = bundle[tenant]
                        workflow = run_site_workflow(
                            pw,
                            tenant,
                            version,
                            server,
                            origin,
                            profile_root_path,
                        )
                        workflows.append(workflow)
                        self.assertTrue(workflow["browser_schema_ok"])
                        self.assertTrue(workflow["browser_tamper_rejected"])
                        self.results["checks"][record_key][f"l0_oracle_{tenant}"] = True
                self.browser_version = workflows[0]["browser_version"]
                self.assertNotEqual(
                    workflows[0]["origin"], workflows[1]["origin"]
                )
                self.assertNotEqual(
                    workflows[0]["profile_dir"], workflows[1]["profile_dir"]
                )

                # Guard snapshots remain at the seeded state for both servers.
                for workflow in workflows:
                    server, _, _ = bundle[workflow["tenant"]]
                    equal(
                        f"{version} post-run guard {workflow['tenant']}",
                        server.guard_snapshot(),
                        oracle.expected_server_snapshot(
                            workflow["tenant"], version
                        ),
                    )
                    if any(entry["method"] != "GET" for entry in server.request_log):
                        raise AssertionError("non-GET request after L0 run")
                self.results["mutation_guards"][version] = {
                    "read_markers_unchanged": True,
                    "presence_unchanged": True,
                    "mutation_log_unchanged": True,
                    "non_get_requests": 0,
                }

                # L2 replay while servers are still listening and with strace.
                manifest = build_manifest(workflows, version)
                before = {
                    tenant: (
                        len(bundle[tenant][0].request_log),
                        list(bundle[tenant][0].contract_requests()),
                    )
                    for tenant in TENANT_NAMES
                }
                output, network_lines = run_l2(
                    manifest, use_strace=True
                )
                after = {
                    tenant: (
                        len(bundle[tenant][0].request_log),
                        list(bundle[tenant][0].contract_requests()),
                    )
                    for tenant in TENANT_NAMES
                }
                equal("L2 made no fixture requests", after, before)
                if network_lines:
                    raise AssertionError(
                        f"L2 made network syscalls: {network_lines[:3]}"
                    )
                compare_l2_to_oracle(output, workflows, version)
                fixture_request_delta = sum(
                    after[tenant][0] - before[tenant][0] for tenant in TENANT_NAMES
                )
                self.results["checks"][record_key].update(
                    {
                        "l2_oracle": True,
                        "l2_network_disabled": True,
                        "l2_seccomp_network_denial": output.get("network_denial") == "libseccomp",
                        "l2_fixture_requests_during_replay": fixture_request_delta,
                        "l2_strace_network_syscalls": len(network_lines),
                        "l2_strace_requested": True,
                        "l2_strace_instrumented": True,
                    }
                )

                return workflows

    def test_00_network_denial_proof(self):
        proof, evidence = run_network_proof(use_strace=True)
        type(self).network_proof = {
            "binary_proof": proof,
            "strace_proof": evidence,
        }
        self.results["network_denial_proof"] = {
            "mechanism": proof["network_denial"],
            "seccomp_installed_before_replay": proof["seccomp_installed"],
            "socket_denied": proof["socket_denied"],
            "socket_errno": proof["socket_errno"],
            "connect_denied": proof["connect_denied"],
            "connect_errno": proof["connect_errno"],
            "strace_requested": evidence["strace_requested"],
            "strace_instrumented": evidence["strace_instrumented"],
            "strace_observed_socket_denied_lines": evidence["socket_denied_lines"],
            "strace_observed_connect_denied_lines": evidence["connect_denied_lines"],
        }

    def test_01_v1_contract(self):
        if type(self).network_proof is None:
            self.test_00_network_denial_proof()
        workflows = self._run_version("v1", "v1")
        metrics = self.results["checks"]["v1"]
        # Re-open a short-lived server pair from scratch for extra checks is
        # unnecessary: all checks ran inside _run_version while live.
        self.saved_traces["v1"] = {
            workflow["tenant"]: workflow["trace"] for workflow in workflows
        }
        self.results["l1_trace"] = {
            "schema": "recorder_schema.json",
            "browser_local_validator_ok": True,
            "browser_local_tamper_rejected": True,
            "python_validator_ok": True,
            "python_tamper_rejected": True,
            "forbidden_fields_absent": ["headers", "cookies", "storage", "raw_author_text"],
            "entries_per_tenant": {
                workflow["tenant"]: len(workflow["trace"]["entries"])
                for workflow in workflows
            },
        }
        self.results["tenants"] = {
            workflow["tenant"]: {
                "profile": workflow["profile"],
                "wire_tenant": WIRE_TENANT,
                "membership": seed("v1")["tenants"][workflow["tenant"]]["membership"],
                "states_compared": [
                    "open/loaded",
                    "older_loaded/cursor_boundary",
                    "events_applied/edit_delete_add",
                    "switch_b/" + ("empty" if workflow["tenant"] == "north" else "denied_error"),
                    "cached_return",
                ],
            }
            for workflow in workflows
        }
        self.results["l2_replay"] = {
            "implementation": "rust_l2 reuses intent_pilot model/state/package bindings",
            "network_used": False,
            "network_denial": "libseccomp (socket/connect EPERM installed before replay)",
            "network_denial_proof": self.network_proof,
            "strace_requested": metrics["l2_strace_requested"],
            "strace_instrumented": metrics["l2_strace_instrumented"],
            "fixture_requests_during_replay": metrics["l2_fixture_requests_during_replay"],
            "strace_network_syscalls": metrics["l2_strace_network_syscalls"],
            "seccomp_network_denial": metrics["l2_seccomp_network_denial"],
            "oracle_match": metrics["l2_oracle"],
            "wire_tenant": WIRE_TENANT,
        }
        self.results["browser"] = {
            "name": "firefox-playwright",
            "version": self.browser_version,
        }

    def test_02_heldout_v2(self):
        workflows = self._run_version("v2", "heldout_v2")
        metrics = self.results["checks"]["heldout_v2"]
        self.saved_traces["v2"] = {
            workflow["tenant"]: workflow["trace"] for workflow in workflows
        }
        self.results["heldout_v2"] = {
            "used_for_schema_derivation": False,
            "seed_changes": "different IDs, authors, labels, nonzero sequence boundary",
            "l0_oracle": True,
            "l2_oracle": metrics["l2_oracle"],
            "l2_network_disabled": metrics["l2_network_disabled"],
            "l2_seccomp_network_denial": metrics["l2_seccomp_network_denial"],
            "l2_fixture_requests_during_replay": metrics["l2_fixture_requests_during_replay"],
            "l2_strace_network_syscalls": metrics["l2_strace_network_syscalls"],
            "l2_strace_instrumented": metrics["l2_strace_instrumented"],
            "tenants": {
                workflow["tenant"]: {
                    "profile": workflow["profile"],
                    "states": [view["status_kind"] for view in oracle.expected_views(workflow["tenant"], "v2")],
                }
                for workflow in workflows
            },
        }

    def test_03_wrong_same_shape_canaries(self):
        # Same-shape event canary: valid fields/contiguous sequence, but edit
        # skips a revision. It passes shape checks and is rejected by semantic
        # transitions in both L0 and L2.
        responses = oracle.expected_responses("north", "v1")
        bad_steps = [
            {
                "action": step["action"],
                "method": step["method"],
                "path": step["path"],
                "query": copy.deepcopy(step["query"]),
                "status": step["status"],
                "body": copy.deepcopy(step["body"]),
            }
            for step in responses
        ]
        bad_steps[2]["body"]["events"][0]["row"]["revision"] = 3
        expected_keys = set(responses[2]["body"]["events"][0].keys())
        equal("canary retains event shape", set(bad_steps[2]["body"]["events"][0]), expected_keys)
        canary_manifest = {
            "schema_version": 1,
            "scenarios": [
                {
                    "name": "north-canary-revision",
                    "tenant": "north",
                    "profile": PROFILES["north"],
                    "origin": "http://127.0.0.1:9",
                    "version": "v1",
                    "steps": bad_steps,
                }
            ],
        }
        result, _ = run_l2(canary_manifest, reject=True)
        if "revision" not in result.stderr.lower():
            raise AssertionError(
                f"canary rejection did not identify revision semantics: {result.stderr}"
            )
        l2_rejected = True

        # Cross-tenant same-shape content canary: valid envelopes, contiguous
        # events, same IDs/revisions, but south rows under north binding. The
        # local Rust state machine cannot prove server authorization from
        # shape alone; the independent oracle detects the mismatch and this
        # invariant is recorded as a suspended conformance dependency.
        cross_steps = [
            {
                "action": step["action"],
                "method": step["method"],
                "path": step["path"],
                "query": copy.deepcopy(step["query"]),
                "status": step["status"],
                "body": copy.deepcopy(step["body"]),
            }
            for step in oracle.expected_responses("south", "v1")
        ]
        cross_manifest = {
            "schema_version": 1,
            "scenarios": [
                {
                    "name": "north-canary-cross-tenant",
                    "tenant": "north",
                    "profile": PROFILES["north"],
                    "origin": "http://127.0.0.1:9",
                    "version": "v1",
                    "steps": cross_steps,
                }
            ],
        }
        cross_output, _ = run_l2(cross_manifest)
        local_accepted = cross_output["replays"][0]["tenant"] == "north"
        oracle_mismatch = (
            cross_output["replays"][0]["views"]
            != oracle.expected_views("north", "v1")
        )
        if not (local_accepted and oracle_mismatch):
            raise AssertionError("cross-tenant canary did not exercise oracle fallback")

        # L0 same-shape canary through the real site: route fulfills an event
        # batch with revision skip, then a foreign-tenant envelope. No server
        # mutation or event request is allowed, and rows stay unchanged.
        with running_servers("v1") as bundle:
            server, _, origin = bundle["north"]
            guard_before = server.guard_snapshot()
            with tempfile.TemporaryDirectory(dir=str(TMP_ROOT)) as profile_root:
                pw = sync_playwright().start()
                context = pw.firefox.launch_persistent_context(
                    str(Path(profile_root) / "canary-profile"),
                    headless=True,
                    service_workers="block",
                )
                try:
                    page = context.pages[0] if context.pages else context.new_page()
                    mode = {"payload": None}
                    intercepted = {"count": 0}

                    def handler(route):
                        url = route.request.url
                        if (
                            mode["payload"] is not None
                            and url.startswith(origin + "/events?channel=a&after=0")
                        ):
                            intercepted["count"] += 1
                            route.fulfill(
                                status=200,
                                content_type="application/json",
                                body=json.dumps(mode["payload"]),
                            )
                        elif url.startswith(origin + "/") or url == origin:
                            route.continue_()
                        else:
                            route.abort()

                    context.route("**/*", handler)
                    page.goto(origin + "/")
                    view_open = oracle.expected_views("north", "v1")[0]
                    page.wait_for_function(
                        """expected => {
                            const nodes = [...document.querySelectorAll('#rows > [data-id]')];
                            return nodes.length === expected.rows.length && nodes.every((node, index) =>
                                Number(node.dataset.id) === expected.rows[index].id &&
                                Number(node.dataset.revision) === expected.rows[index].revision);
                        }""",
                        arg={"rows": view_open["rows"]},
                    )
                    page.locator("#older").focus()
                    page.locator("#older").press("Enter")
                    page.wait_for_function(
                        "() => document.querySelectorAll('#rows > [data-id]').length === 4"
                    )
                    before_rows = page.locator("#rows > [data-id]").evaluate_all(
                        """nodes => nodes.map(node => ({
                            id: Number(node.dataset.id),
                            revision: Number(node.dataset.revision),
                            author: node.querySelector('.author').textContent.trim(),
                            text: node.querySelector('.text').textContent.trim()
                        }))"""
                    )
                    canary = copy.deepcopy(
                        oracle.expected_responses("north", "v1")[2]["body"]
                    )
                    canary["events"][0]["row"]["revision"] = 3
                    mode["payload"] = canary
                    page.locator("#events").focus()
                    page.locator("#events").press("Enter")
                    page.locator("#status").filter(
                        has_text="events failed: unexpected transition"
                    ).wait_for(timeout=3000)
                    after_rows = page.locator("#rows > [data-id]").evaluate_all(
                        """nodes => nodes.map(node => ({
                            id: Number(node.dataset.id),
                            revision: Number(node.dataset.revision),
                            author: node.querySelector('.author').textContent.trim(),
                            text: node.querySelector('.text').textContent.trim()
                        }))"""
                    )
                    equal("L0 canary rows unchanged", after_rows, before_rows)
                    equal(
                        "L0 canary event request count",
                        intercepted["count"],
                        1,
                    )
                    foreign = {
                        "tenant": "other",
                        "channel": "a",
                        "events": [{"kind": "delete", "id": 3, "seq": 1}],
                    }
                    mode["payload"] = foreign
                    page.locator("#events").focus()
                    page.locator("#events").press("Enter")
                    page.locator("#status").filter(
                        has_text="events failed: malformed events"
                    ).wait_for(timeout=3000)
                    after_foreign = page.locator("#rows > [data-id]").evaluate_all(
                        """nodes => nodes.map(node => ({
                            id: Number(node.dataset.id),
                            revision: Number(node.dataset.revision),
                            author: node.querySelector('.author').textContent.trim(),
                            text: node.querySelector('.text').textContent.trim()
                        }))"""
                    )
                    equal("L0 foreign canary rows unchanged", after_foreign, before_rows)
                    equal("L0 same-shape canary intercepted requests", intercepted["count"], 2)
                    equal(
                        "L0 canary server contract requests",
                        server.contract_requests(),
                        ["/history?channel=a", "/history?channel=a&cursor=older"],
                    )
                    equal("L0 canary guard unchanged", server.guard_snapshot(), guard_before)
                finally:
                    context.close()
                    pw.stop()

        self.results["canaries"] = {
            "same_shape_revision_skip_l2_rejected": l2_rejected,
            "same_shape_revision_skip_l0_rejected": True,
            "foreign_tenant_envelope_l0_rejected": True,
            "cross_tenant_same_shape_content": {
                "local_rust_accepted": local_accepted,
                "independent_oracle_detected": oracle_mismatch,
                "disposition": "suspend on failed canary; server/profile authorization remains a conformance dependency; shape check does not prove semantics",
            },
        }

    def test_04_guard_sensitivity(self):
        # A fixture mutation guard is real, not a constant: an attempted
        # read-marker POST changes the recorded guard state on a throwaway
        # server. The contract tests themselves never call these endpoints.
        with running_servers("v1") as bundle:
            server, _, origin = bundle["north"]
            before = server.guard_snapshot()
            equal(
                "seed guard snapshot",
                before,
                oracle.expected_server_snapshot("north", "v1"),
            )
            fields_equal = before
            self.assertTrue(fields_equal)
            request = Request(
                origin + "/read-marker",
                data=json.dumps(
                    {"channel": "a", "reader": "Ada", "last_read_id": 4}
                ).encode(),
                headers={"Content-Type": "application/json"},
                method="POST",
            )
            with urlopen(request, timeout=5) as response:
                equal("guard probe response", response.status, 200)
            after = server.guard_snapshot()
            self.assertNotEqual(after["read_markers"], before["read_markers"])
            self.assertNotEqual(after["mutation_log"], before["mutation_log"])
        self.results["mutation_guards"]["guard_probe_detected_mutation"] = True

    def test_05_sanitized_results_marker_scan(self):
        # Explicit test that the seeded markers exist in fixture data only.
        fixture_seed = json.dumps(seed("v1"), ensure_ascii=False) + json.dumps(
            seed("v2"), ensure_ascii=False
        )
        for marker in CONTENT_MARKERS:
            self.assertIn(marker, fixture_seed)
        for marker in CONTENT_MARKERS + SECRET_MARKERS:
            for path in sorted(RESULTS_DIR.glob("*.json")):
                self.assertNotIn(marker, path.read_text(encoding="utf-8"))
        self.results["sanitization"] = {
            "recorder_allowlists_method_route_query_status_and_hashes_only": True,
            "headers_cookies_storage_raw_content_forbidden": True,
            "marker_scan": "passed",
            "content_markers_checked": len(CONTENT_MARKERS),
            "secret_markers_checked": len(SECRET_MARKERS),
        }

    def test_06_fail_closed_instrumentation(self):
        # Missing strace must fail, never silently report zero observed calls.
        with mock.patch("test_contract.shutil.which", return_value=None):
            with self.assertRaises(AssertionError):
                require_strace()
            with self.assertRaises(AssertionError):
                run_l2({"schema_version": 1, "scenarios": []}, use_strace=True)
            with self.assertRaises(AssertionError):
                run_network_proof(use_strace=True)
        self.results["fail_closed_instrumentation"] = {
            "strace_requested_but_unavailable_fails": True,
            "missing_instrument_not_reported_as_zero": True,
            "libseccomp_missing_fails_in_binary": "enforced by install_network_denial returning Err before replay",
        }


if __name__ == "__main__":
    unittest.main(verbosity=2)
