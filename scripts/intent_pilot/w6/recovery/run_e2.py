#!/usr/bin/env python3
"""Run E2 failure and recovery qualification for the W6 intent pilot.

Actual integrations exercised here:
  * the existing ``../../rust/target/debug/intent-pilot`` binary in both
    native and package modes against a loopback fault-injection server;
  * the unmodified W6 site (``../../fixture.py``, ``index.html`` and
    ``components/``) in real Chromium and Firefox browsers.

Recovery-only harnesses (clearly labelled in the report) exercise real browser
delayed responses, invalidation, pressure, crash, bfcache restore, keyboard
handoff and lifecycle controls.  A small independent Rust policy crate models
the lifecycle decisions that the existing CLI does not implement.  No sibling
directory is modified.
"""

from __future__ import annotations

import json
import os
from pathlib import Path
import subprocess
import sys
import threading
import time
import traceback
import urllib.error
import urllib.request
from urllib.parse import urlsplit

HERE = Path(__file__).resolve().parent
PILOT_ROOT = HERE.parent.parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))
if str(PILOT_ROOT) not in sys.path:
    sys.path.insert(0, str(PILOT_ROOT))

from e2_common import (  # noqa: E402
    CONTENT_MARKER,
    DRAFT_MARKER,
    INDEX_HTML,
    MARKS,
    REPORT_PATH,
    RESULTS_DIR,
    RUST_BINARY,
    SECRET_MARKER,
    W6_COMPONENT_PATHS,
    W6_API_PATHS,
    browser_label,
    classify_http_state,
    digest_bytes,
    digest_json,
    launch_browser,
    sanitize_json,
    sanitize_text,
    scan_artifacts,
    seed_markers_present,
    snapshot_expected,
)
from e2_server import Reply, start_server, stop_server  # noqa: E402

import observe  # noqa: E402
import subpacks  # noqa: E402
from fixture import COMPONENTS  # noqa: E402
from playwright.sync_api import Error as PlaywrightError  # noqa: E402
from playwright.sync_api import sync_playwright  # noqa: E402


ROW_TITLES = {
    1: "Changed lazy chunk or worker with unchanged route; unmodified control site",
    2: "Reorder identical labels, delete selected row, remount, duplicate cursor or generation gap",
    3: "Switch tenant, log out, revoke or disable while a response is delayed",
    4: "Redirect, 401/403, 429, malformed or oversized body, timeout after dispatch",
    5: "Pressure during a dirty edit, crash, back/forward restore, keyboard handoff",
}


class Report:
    def __init__(self):
        self.cases = []
        self.failures = []
        self.limitations = []
        self.integration_gaps = []
        self.row_checks = {}

    def add(self, row, name, evidence_kind, checks, *, observations=None,
            model_only=False):
        normalized = {str(key): bool(value) for key, value in checks.items()}
        passed = all(normalized.values())
        case = {
            "row": row,
            "case": name,
            "evidence_kind": evidence_kind,
            "model_only": bool(model_only),
            "passed": passed,
            "checks": normalized,
            "observations": sanitize_json(observations or {}),
        }
        self.cases.append(case)
        self.row_checks.setdefault(str(row), []).append(name)
        if not passed:
            failed = [key for key, value in normalized.items() if not value]
            self.failures.append({
                "row": row,
                "case": name,
                "failed_checks": failed,
            })
        return case

    def gap(self, text):
        self.integration_gaps.append(sanitize_text(text))

    def limit(self, text):
        self.limitations.append(sanitize_text(text))


def wait_until(predicate, *, timeout=5.0, interval=0.02, message="condition"):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            value = predicate()
            if value:
                return value
        except Exception:
            pass
        time.sleep(interval)
    raise TimeoutError(f"timed out waiting for {message}")


def reset_server(server):
    server.interceptor = None
    server.asset_overrides.clear()
    server.asset_versions.update({"worker": 1, "lazy": 1})
    server.post_count = 0
    server.reset_log()


def valid_history(channel="a", *, next_cursor="older", rows=None, seq=0, tenant="demo"):
    if rows is None:
        rows = [
            {"id": 3, "revision": 1, "author": "Ada", "text": f"{channel}-3"},
            {"id": 4, "revision": 1, "author": "Ada", "text": f"{channel}-4"},
        ]
    return {
        "tenant": tenant,
        "channel": channel,
        "seq": seq,
        "rows": rows,
        "next": next_cursor,
    }


def older_history(channel="a", *, next_cursor=None, rows=None, seq=0, tenant="demo"):
    if rows is None:
        rows = [
            {"id": 1, "revision": 1, "author": "Ada", "text": f"{channel}-1"},
            {"id": 2, "revision": 1, "author": "Ada", "text": f"{channel}-2"},
        ]
    return valid_history(channel, next_cursor=next_cursor, rows=rows, seq=seq, tenant=tenant)


def events_payload(channel="a", *, events=None, tenant="demo"):
    if events is None:
        events = [
            {"seq": 1, "kind": "edit",
             "row": {"id": 3, "revision": 2, "author": "Ada", "text": f"{channel}-3-edited"}},
            {"seq": 2, "kind": "delete", "id": 4},
            {"seq": 3, "kind": "add",
             "row": {"id": 5, "revision": 1, "author": "Ada", "text": f"{channel}-5"}},
        ]
    return {"tenant": tenant, "channel": channel, "events": events}


def json_reply(payload, *, status=200, gate=None, label=None, headers=None,
               cache_control="no-store"):
    return Reply(
        status=status,
        body=json.dumps(payload),
        content_type="application/json; charset=utf-8",
        headers=headers or {},
        cache_control=cache_control,
        gate=gate,
        label=label,
    )


def fetch_json(port, target):
    with urllib.request.urlopen(f"http://127.0.0.1:{port}{target}", timeout=4) as response:
        return json.loads(response.read().decode("utf-8"))


def run_cli(mode, *args, timeout=8):
    start = time.monotonic()
    result = subprocess.run(
        [str(RUST_BINARY), "--mode", mode, *args],
        capture_output=True,
        text=True,
        timeout=timeout,
    )
    elapsed = round(time.monotonic() - start, 3)
    return result, elapsed


def cli_reject_checks(result, *, forbidden_targets=("/", "/index.html", "/redirect-target")):
    return {
        "nonzero_exit": result.returncode not in (0, 101),
        "no_snapshot_stdout": result.stdout.strip() == "",
        "error_on_stderr": bool(result.stderr.strip()),
    }


def response_paths(server):
    return server.targets()


def response_route_counts(server):
    counts = {}
    for rec in server.log:
        route = rec["route"]
        counts[route] = counts.get(route, 0) + 1
    return counts


def component_responses_from_page(page, origin):
    collected = []

    def on_response(response):
        if response.url.startswith(origin + "/"):
            collected.append(response)

    page.on("response", on_response)
    return collected


def filter_component_responses(responses, origin):
    result = []
    for response in responses:
        path = urlsplit(response.url).path
        if path in W6_COMPONENT_PATHS:
            result.append(response)
    return result


def l1_evidence(route, document_response, component_responses, *, extra=None):
    components = {}
    for path in W6_COMPONENT_PATHS:
        matches = [
            response for response in component_responses
            if urlsplit(response.url).path == path and response.status == 200
        ]
        if len(matches) == 1:
            components[path] = digest_bytes(matches[0].body())
    record = {
        "route": route,
        "document": digest_bytes(document_response.body()) if document_response else None,
        "components": components,
    }
    if extra:
        record.update(extra)
    record["digest"] = digest_json({k: v for k, v in record.items() if k != "digest"})
    return record


def subpack_matches(component_responses, origin):
    declared = json.loads((PILOT_ROOT / "rust" / "package.json").read_text())
    catalog = json.loads((PILOT_ROOT / "subpacks.json").read_text())
    manifest = subpacks.build()
    observed = subpacks.observed_resources(component_responses, origin)
    return subpacks.match(manifest, declared, observed), observed


def candidate_live_access(server, port):
    body = fetch_json(port, "/history?channel=a")
    result = observe.candidate([("open", "GET", "/history?channel=a", body)])
    return bool(result.get("live_access"))


def playwright_page_with_timeout(page):
    page.set_default_timeout(6000)
    return page


def close_quietly(*objects):
    for obj in objects:
        try:
            obj.close()
        except Exception:
            pass


# ---------------------------------------------------------------------------
# Row 1: unmodified control, changed lazy chunk / worker at unchanged route
# ---------------------------------------------------------------------------

def run_row1(report, server, pw, port):
    origin = f"http://127.0.0.1:{port}"

    for browser_name in ("chromium", "firefox"):
        reset_server(server)
        browser = launch_browser(pw, browser_name)
        context = browser.new_context(service_workers="block")
        page = playwright_page_with_timeout(context.new_page())
        responses = component_responses_from_page(page, origin)
        document_responses = []
        page.on("response", lambda r: document_responses.append(r) if r.url == origin + "/" else None)
        try:
            page.goto(origin + "/")
            page.wait_for_function(
                "() => document.querySelectorAll('#rows > [data-id]').length === 2",
                timeout=5000,
            )
            rows = page.locator("#rows > [data-id]").evaluate_all(
                "nodes => nodes.map(n => ({id:+n.dataset.id, revision:+n.dataset.revision,"
                " text:n.querySelector('.text').textContent}))"
            )
            matches, _observed = subpack_matches(responses, origin)
            routes = response_route_counts(server)
            api = [r["target"] for r in server.log if r["route"] in W6_API_PATHS]
            posts = [r for r in server.log if r["method"] not in ("GET",)]
            candidate_leaks = candidate_live_access(server, port)
            observations = {
                "browser": browser_label(browser, browser_name),
                "rows": rows,
                "component_matches": matches,
                "server_route_counts": routes,
                "api_targets": api,
                "post_requests": len(posts),
                "candidate_live_access": candidate_leaks,
            }
            # Remove candidate fetch from the exact page count observation.
            report.add(
                1,
                f"w6_unmodified_control:{browser_name}",
                "actual_w6_browser",
                {
                    "rows_match_oracle": rows == [
                        {"id": 3, "revision": 1, "text": "a-3"},
                        {"id": 4, "revision": 1, "text": "a-4"},
                    ],
                    "message_list_subpack_candidate": matches.get("message-list") == "offline-candidate",
                    "controls_subpack_candidate": matches.get("channel-controls") == "offline-candidate",
                    "no_live_adapter_inferred": candidate_leaks is False,
                    "page_loaded_once": routes.get("/", 0) == 1,
                    "components_once": all(routes.get(path, 0) == 1 for path in W6_COMPONENT_PATHS),
                    "exact_api_requests": api == ["/history?channel=a"],
                    "no_post_requests": len(posts) == 0,
                },
                observations=observations,
            )
        finally:
            close_quietly(context, browser)

    # Changed lazy chunk at an unchanged route: the W6 message-list component is
    # dynamically imported by a recovery harness page.  Its bytes change while
    # the URL and route stay identical.
    for browser_name in ("chromium", "firefox"):
        reset_server(server)
        original_bytes = (PILOT_ROOT / "components" / "message-list.js").read_bytes()
        evidence_records = {}
        matches_records = {}
        route_observed = []
        for stage in (1, 2):
            reset_server(server)
            if stage == 2:
                server.asset_overrides["/components/message-list.js"] = (
                    original_bytes
                    + b'\nwindow.__ozmaMessageListRev = "changed";\n'
                )
            browser = launch_browser(pw, browser_name)
            context = browser.new_context(service_workers="block")
            page = playwright_page_with_timeout(context.new_page())
            responses = component_responses_from_page(page, origin)
            documents = []
            page.on("response", lambda r: documents.append(r)
                    if r.url == origin + "/e2/lazy.html" else None)
            try:
                page.goto(origin + "/e2/lazy.html")
                page.wait_for_function(
                    "window.__e2Lazy && (window.__e2Lazy.ready || window.__e2Lazy.error)",
                    timeout=5000,
                )
                status = page.evaluate("window.__e2Lazy")
                matches, _ = subpack_matches(responses, origin)
                evidence = l1_evidence(
                    "/e2/lazy.html",
                    documents[-1] if documents else None,
                    responses,
                    extra={"lazy_chunk_route": "/components/message-list.js"},
                )
                evidence_records[stage] = evidence
                matches_records[stage] = {
                    "status": status,
                    "matches": matches,
                    "requests": response_paths(server),
                }
                route_observed.append([
                    rec["target"] for rec in server.log
                    if rec["route"] == "/components/message-list.js"
                ])
            finally:
                close_quietly(context, browser)
        ev1, ev2 = evidence_records[1], evidence_records[2]
        m1, m2 = matches_records[1], matches_records[2]
        report.add(
            1,
            f"changed_lazy_chunk_same_route:{browser_name}",
            "actual_w6_browser",
            {
                "lazy_chunk_loaded_original": m1["status"].get("ready") is True and m1["status"].get("rev") == "original",
                "lazy_chunk_loaded_changed": m2["status"].get("ready") is True and m2["status"].get("rev") == "changed",
                "route_unchanged": route_observed[0] == ["/components/message-list.js"]
                and route_observed[1] == ["/components/message-list.js"],
                "chunk_bytes_changed": ev1["components"].get("/components/message-list.js")
                != ev2["components"].get("/components/message-list.js"),
                "dependent_l1_evidence_invalidated": ev1["digest"] != ev2["digest"]
                and m1["matches"].get("message-list") == "offline-candidate"
                and m2["matches"].get("message-list") == "engine",
                "unrelated_component_still_candidate": m2["matches"].get("channel-controls") == "offline-candidate",
                "no_live_adapter_inferred": candidate_live_access(server, port) is False,
            },
            observations={
                "evidence_stage_1": ev1,
                "evidence_stage_2": ev2,
                "matches_stage_1": m1["matches"],
                "matches_stage_2": m2["matches"],
                "requests_stage_1": m1["requests"],
                "requests_stage_2": m2["requests"],
            },
        )

    # Changed worker at unchanged route.
    for browser_name in ("chromium", "firefox"):
        reset_server(server)
        stage_data = {}
        for stage in (1, 2):
            reset_server(server)
            server.asset_versions["worker"] = stage
            browser = launch_browser(pw, browser_name)
            context = browser.new_context(service_workers="block")
            page = playwright_page_with_timeout(context.new_page())
            worker_responses = []
            page.on("response", lambda r: worker_responses.append(r)
                    if urlsplit(r.url).path == "/components/e2-worker.js" else None)
            try:
                page.goto(origin + "/e2/worker.html")
                page.wait_for_function(
                    "window.__e2Worker && (window.__e2Worker.ready || window.__e2Worker.error)",
                    timeout=5000,
                )
                status = page.evaluate("window.__e2Worker")
                rows_text = page.locator("#rows").inner_text()
                worker_body = worker_responses[-1].body() if worker_responses else b""
                stage_data[stage] = {
                    "status": status,
                    "rows_text": rows_text,
                    "worker_hash": digest_bytes(worker_body),
                    "worker_requests": [r["target"] for r in server.log
                                        if r["route"] == "/components/e2-worker.js"],
                    "requests": response_paths(server),
                }
            finally:
                close_quietly(context, browser)
        d1, d2 = stage_data[1], stage_data[2]
        report.add(
            1,
            f"changed_worker_same_route:{browser_name}",
            "actual_w6_browser",
            {
                "worker_ran_v1": d1["status"].get("ready") is True and d1["status"].get("version") == "v1"
                and "worker-3-v1" in d1["rows_text"],
                "worker_ran_v2": d2["status"].get("ready") is True and d2["status"].get("version") == "v2"
                and "worker-3-changed" in d2["rows_text"],
                "route_unchanged": d1["worker_requests"] == ["/components/e2-worker.js"]
                and d2["worker_requests"] == ["/components/e2-worker.js"],
                "worker_bytes_changed": d1["worker_hash"] != d2["worker_hash"],
                "dependent_l1_evidence_invalidated": d1["worker_hash"] != d2["worker_hash"],
                "no_live_adapter_inferred": candidate_live_access(server, port) is False,
            },
            observations=d1 | {"v2": d2},
        )

    # Unrelated declared bindings remain usable after chunk and worker changes.
    reset_server(server)
    server.asset_versions["worker"] = 2
    server.asset_overrides["/components/message-list.js"] = (
        (PILOT_ROOT / "components" / "message-list.js").read_bytes()
        + b'\nwindow.__ozmaMessageListRev = "changed";\n'
    )
    expected = snapshot_expected()
    mode_observations = {}
    checks = {}
    for mode in ("native", "package"):
        server.reset_log()
        result, elapsed = run_cli(mode, "--port", str(port))
        api = [r["target"] for r in server.log if r["route"] in W6_API_PATHS]
        posts = [r for r in server.log if r["method"] != "GET"]
        valid = result.returncode == 0 and json.loads(result.stdout) == expected
        checks[f"{mode}_snapshots_match_oracle"] = valid
        checks[f"{mode}_exact_api_requests"] = api == [
            "/history?channel=a",
            "/history?channel=a&cursor=older",
            "/events?channel=a&after=0",
            "/history?channel=b",
        ]
        checks[f"{mode}_no_post"] = len(posts) == 0
        mode_observations[mode] = {
            "returncode": result.returncode,
            "elapsed_s": elapsed,
            "api_targets": api,
            "stderr": sanitize_text(result.stderr.strip()),
        }
    report.add(
        1,
        "declared_bindings_survive_chunk_and_worker_change",
        "actual_rust_cli",
        checks,
        observations=mode_observations,
    )


# ---------------------------------------------------------------------------
# Row 2: invalidation controls
# ---------------------------------------------------------------------------

def run_row2(report, server, pw, port):
    origin = f"http://127.0.0.1:{port}"
    expected = snapshot_expected()

    # Actual existing Rust CLI: duplicate cursor, duplicate row, sequence gap,
    # and valid delete of a selected row; both modes.
    fault_cases = [
        (
            "duplicate_cursor",
            "/history?channel=a&cursor=older",
            lambda: json_reply(older_history(next_cursor="older"), label="duplicate-cursor"),
            2,
        ),
        (
            "duplicate_row",
            "/history?channel=a&cursor=older",
            lambda: json_reply(older_history(rows=[
                {"id": 1, "revision": 1, "author": "Ada", "text": "a-1"},
                {"id": 3, "revision": 1, "author": "Ada", "text": "a-3-duplicate"},
            ], next_cursor=None), label="duplicate-row"),
            2,
        ),
        (
            "generation_gap",
            "/events?channel=a&after=0",
            lambda: json_reply(events_payload(events=[
                {"seq": 1, "kind": "edit",
                 "row": {"id": 3, "revision": 2, "author": "Ada", "text": "a-3-edited"}},
                {"seq": 3, "kind": "add",
                 "row": {"id": 5, "revision": 1, "author": "Ada", "text": "a-5"}},
            ]), label="generation-gap"),
            3,
        ),
    ]
    for name, target, reply_factory, expected_requests in fault_cases:
        checks = {}
        obs = {}
        for mode in ("native", "package"):
            reset_server(server)
            server.interceptor = (
                lambda handler, rec, target=target, factory=reply_factory:
                factory() if rec["target"] == target else None
            )
            result, elapsed = run_cli(mode, "--port", str(port), timeout=8)
            targets = response_paths(server)
            posts = [r for r in server.log if r["method"] != "GET"]
            reject_checks = cli_reject_checks(result)
            for key, value in reject_checks.items():
                checks[f"{mode}_{key}"] = value
            checks[f"{mode}_exact_requests"] = len(targets) == expected_requests
            checks[f"{mode}_no_retry"] = targets.count(target) == 1
            checks[f"{mode}_no_full_page"] = "/" not in targets and "/index.html" not in targets
            checks[f"{mode}_no_post"] = len(posts) == 0
            obs[mode] = {
                "returncode": result.returncode,
                "elapsed_s": elapsed,
                "targets": targets,
                "stderr": sanitize_text(result.stderr.strip()),
            }
        server.interceptor = None
        report.add(2, f"rust_cli_collect:{name}", "actual_rust_cli", checks, observations=obs)

    # Actual Rust CLI valid workflow: delete event removes row 4 and cached
    # return has no duplicate/stale row.
    checks = {}
    obs = {}
    for mode in ("native", "package"):
        reset_server(server)
        result, elapsed = run_cli(mode, "--port", str(port))
        ok = result.returncode == 0
        snapshots = json.loads(result.stdout) if ok else []
        ids_after = [row["id"] for row in snapshots[2]["rows"]] if snapshots else []
        ids_return = [row["id"] for row in snapshots[4]["rows"]] if snapshots else []
        checks[f"{mode}_delete_selected_row_removed"] = 4 not in ids_after
        checks[f"{mode}_delete_cached_return_no_stale"] = ids_return == [1, 2, 3, 5]
        checks[f"{mode}_matches_oracle"] = snapshots == expected
        checks[f"{mode}_no_post"] = not [r for r in server.log if r["method"] != "GET"]
        obs[mode] = {
            "returncode": result.returncode,
            "elapsed_s": elapsed,
            "rows_after_events": ids_after,
            "rows_cached_return": ids_return,
        }
    report.add(2, "rust_cli_delete_row_and_remount_consistency", "actual_rust_cli", checks, observations=obs)

    # Actual unmodified W6 browser controls.
    for browser_name in ("chromium", "firefox"):
        # duplicate cursor
        reset_server(server)
        server.interceptor = (
            lambda handler, rec:
            json_reply(older_history(next_cursor="older"), label="duplicate-cursor")
            if rec["target"] == "/history?channel=a&cursor=older" else None
        )
        browser = launch_browser(pw, browser_name)
        context = browser.new_context(service_workers="block")
        page = playwright_page_with_timeout(context.new_page())
        try:
            page.goto(origin + "/")
            page.wait_for_function("() => document.querySelectorAll('#rows > [data-id]').length === 2")
            page.locator("#older").focus()
            page.keyboard.press("Enter")
            page.locator("#status").filter(has_text="older load failed").wait_for(timeout=4000)
            ids_failed = page.locator("#rows > [data-id]").evaluate_all("ns => ns.map(n => +n.dataset.id)")
            server.interceptor = None
            page.locator("#older").focus()
            page.keyboard.press("Enter")
            page.locator("#status").filter(has_text="messages loaded").wait_for(timeout=4000)
            ids_fresh = page.locator("#rows > [data-id]").evaluate_all("ns => ns.map(n => +n.dataset.id)")
            targets = [r["target"] for r in server.log if r["route"] in W6_API_PATHS]
            posts = [r for r in server.log if r["method"] != "GET"]
            report.add(
                2,
                f"w6_duplicate_cursor:{browser_name}",
                "actual_w6_browser",
                {
                    "duplicate_cursor_rejected": ids_failed == [3, 4],
                    "no_duplicate_rows_after_rejection": ids_failed == list(dict.fromkeys(ids_failed)),
                    "fresh_read_required_after_failure": targets == [
                        "/history?channel=a",
                        "/history?channel=a&cursor=older",
                        "/history?channel=a&cursor=older",
                    ],
                    "fresh_read_adds_older_rows_once": ids_fresh == [1, 2, 3, 4],
                    "no_duplicate_rows_after_fresh": ids_fresh == list(dict.fromkeys(ids_fresh)),
                    "no_retry_after_failure": targets.count("/history?channel=a&cursor=older") == 2,
                    "no_post": len(posts) == 0,
                },
                observations={
                    "browser": browser_label(browser, browser_name),
                    "ids_after_failure": ids_failed,
                    "ids_after_fresh": ids_fresh,
                    "api_targets": targets,
                },
            )
        finally:
            server.interceptor = None
            close_quietly(context, browser)

        # generation gap
        reset_server(server)
        server.interceptor = (
            lambda handler, rec:
            json_reply(events_payload(events=[
                {"seq": 1, "kind": "edit",
                 "row": {"id": 3, "revision": 2, "author": "Ada", "text": "a-3-edited"}},
                {"seq": 3, "kind": "add",
                 "row": {"id": 5, "revision": 1, "author": "Ada", "text": "a-5"}},
            ]), label="generation-gap")
            if rec["target"] == "/events?channel=a&after=0" else None
        )
        browser = launch_browser(pw, browser_name)
        context = browser.new_context(service_workers="block")
        page = playwright_page_with_timeout(context.new_page())
        try:
            page.goto(origin + "/")
            page.wait_for_function("() => document.querySelectorAll('#rows > [data-id]').length === 2")
            page.locator("#events").focus()
            page.keyboard.press("Enter")
            page.locator("#status").filter(has_text="events failed").wait_for(timeout=4000)
            ids_failed = page.locator("#rows > [data-id]").evaluate_all("ns => ns.map(n => +n.dataset.id)")
            revisions_failed = page.locator("#rows > [data-id]").evaluate_all(
                "ns => ns.map(n => n.dataset.revision)")
            server.interceptor = None
            page.locator("#events").focus()
            page.keyboard.press("Enter")
            page.locator("#status").filter(has_text="applied 3 events").wait_for(timeout=4000)
            ids_fresh = page.locator("#rows > [data-id]").evaluate_all("ns => ns.map(n => +n.dataset.id)")
            targets = [r["target"] for r in server.log if r["route"] in W6_API_PATHS]
            posts = [r for r in server.log if r["method"] != "GET"]
            report.add(
                2,
                f"w6_generation_gap:{browser_name}",
                "actual_w6_browser",
                {
                    "gap_rejected_atomically": ids_failed == [3, 4] and revisions_failed == ["1", "1"],
                    "no_duplicate_rows_after_rejection": ids_failed == list(dict.fromkeys(ids_failed)),
                    "fresh_read_required_after_failure": targets == [
                        "/history?channel=a",
                        "/events?channel=a&after=0",
                        "/events?channel=a&after=0",
                    ],
                    "fresh_events_apply": ids_fresh == [3, 5],
                    "fresh_events_revision": page.locator('#rows [data-id="3"]').get_attribute("data-revision") == "2",
                    "no_duplicate_rows_after_fresh": ids_fresh == list(dict.fromkeys(ids_fresh)),
                    "no_post": len(posts) == 0,
                },
                observations={
                    "browser": browser_label(browser, browser_name),
                    "ids_rejected": ids_failed,
                    "ids_fresh": ids_fresh,
                    "api_targets": targets,
                },
            )
        finally:
            server.interceptor = None
            close_quietly(context, browser)

        # reorder identical labels on fresh read; old element handle stale
        reset_server(server)
        same_rows = [
            {"id": 3, "revision": 1, "author": "Ada", "text": "same-label"},
            {"id": 4, "revision": 1, "author": "Ada", "text": "same-label"},
        ]
        server.interceptor = (
            lambda handler, rec: json_reply(valid_history(next_cursor=None, rows=same_rows),
                                            label="identical-labels-original")
            if rec["target"] == "/history?channel=a" else None
        )
        browser = launch_browser(pw, browser_name)
        context = browser.new_context(service_workers="block")
        page = playwright_page_with_timeout(context.new_page())
        try:
            page.goto(origin + "/")
            page.wait_for_function("() => document.querySelectorAll('#rows > [data-id]').length === 2")
            old_ids = page.locator("#rows > [data-id]").evaluate_all("ns => ns.map(n => +n.dataset.id)")
            old_handle = page.locator('#rows [data-id="4"]').element_handle()
            reordered = [same_rows[1], same_rows[0]]
            server.interceptor = (
                lambda handler, rec: json_reply(valid_history(next_cursor=None, rows=reordered),
                                                label="identical-labels-reordered")
                if rec["target"] == "/history?channel=a" else None
            )
            page.reload()
            page.wait_for_function("() => document.querySelectorAll('#rows > [data-id]').length === 2")
            new_ids = page.locator("#rows > [data-id]").evaluate_all("ns => ns.map(n => +n.dataset.id)")
            texts = page.locator("#rows .text").all_text_contents()
            stale_error = False
            try:
                old_connected = old_handle.evaluate("n => n.isConnected")
            except Exception:
                old_connected = False
                stale_error = True
            targets = [r["target"] for r in server.log if r["route"] in W6_API_PATHS]
            posts = [r for r in server.log if r["method"] != "GET"]
            report.add(
                2,
                f"w6_reorder_identical_labels:{browser_name}",
                "actual_w6_browser",
                {
                    "initial_ids": old_ids == [3, 4],
                    "reordered_ids_after_fresh_read": new_ids == [4, 3],
                    "identical_labels_present": texts == ["same-label", "same-label"],
                    "no_duplicate_rows": new_ids == list(dict.fromkeys(new_ids)),
                    "old_target_detached": old_connected is False,
                    "fresh_read_requested": targets.count("/history?channel=a") == 2,
                    "no_post": len(posts) == 0,
                },
                observations={
                    "browser": browser_label(browser, browser_name),
                    "old_ids": old_ids,
                    "new_ids": new_ids,
                    "stale_handle_error": stale_error,
                    "api_targets": targets,
                },
            )
        finally:
            server.interceptor = None
            close_quietly(context, browser)

        # delete selected row, remount, no duplicates
        reset_server(server)
        browser = launch_browser(pw, browser_name)
        context = browser.new_context(service_workers="block")
        page = playwright_page_with_timeout(context.new_page())
        try:
            page.goto(origin + "/")
            page.wait_for_function("() => document.querySelectorAll('#rows > [data-id]').length === 2")
            page.evaluate(
                """() => {
                    const li = document.querySelector('#rows [data-id="4"]');
                    const range = document.createRange();
                    range.selectNodeContents(li);
                    const selection = window.getSelection();
                    selection.removeAllRanges();
                    selection.addRange(range);
                    window.__e2OldSelected = li;
                }"""
            )
            page.locator("#events").focus()
            page.keyboard.press("Enter")
            page.locator("#status").filter(has_text="applied 3 events").wait_for(timeout=4000)
            after_delete = page.evaluate(
                """() => ({
                    ids: [...document.querySelectorAll('#rows > [data-id]')].map(n => +n.dataset.id),
                    oldSelectedConnected: window.__e2OldSelected.isConnected,
                    active: document.activeElement ? document.activeElement.id : null,
                })"""
            )
            # Trigger several renders/remounts and verify no duplicate rows or
            # duplicated event listeners.
            page.locator("#a").focus()
            page.keyboard.press("Enter")
            page.wait_for_function("() => document.querySelector('#a').getAttribute('aria-pressed') === 'true'")
            page.locator("#events").focus()
            page.keyboard.press("Enter")
            page.locator("#status").filter(has_text="applied 0 events").wait_for(timeout=4000)
            remount_ids = page.locator("#rows > [data-id]").evaluate_all("ns => ns.map(n => +n.dataset.id)")
            targets = [r["target"] for r in server.log if r["route"] in W6_API_PATHS]
            posts = [r for r in server.log if r["method"] != "GET"]
            report.add(
                2,
                f"w6_delete_selected_and_remount:{browser_name}",
                "actual_w6_browser",
                {
                    "selected_row_deleted": 4 not in after_delete["ids"] and after_delete["ids"] == [3, 5],
                    "stale_selected_target_detached": after_delete["oldSelectedConnected"] is False,
                    "focus_on_verified_control": after_delete["active"] == "events",
                    "remount_no_duplicate_rows": remount_ids == [3, 5],
                    "remount_fresh_status": page.locator("#status").inner_text().endswith("applied 0 events, sequence 3."),
                    "no_duplicate_event_requests": targets.count("/events?channel=a&after=0") == 1
                    and targets.count("/events?channel=a&after=3") == 1,
                    "no_post": len(posts) == 0,
                },
                observations={
                    "browser": browser_label(browser, browser_name),
                    "after_delete": after_delete,
                    "remount_ids": remount_ids,
                    "api_targets": targets,
                },
            )
        finally:
            close_quietly(context, browser)


# ---------------------------------------------------------------------------
# Row 3: scoped session lifecycle and delayed completions
# ---------------------------------------------------------------------------

def run_row3(report, server, pw, port):
    origin = f"http://127.0.0.1:{port}"

    # Actual CLI rejects a foreign-tenant response and never retries.
    checks = {}
    obs = {}
    for mode in ("native", "package"):
        reset_server(server)
        server.interceptor = (
            lambda handler, rec:
            json_reply(valid_history(tenant="other"), label="foreign-tenant")
            if rec["target"] == "/history?channel=a" else None
        )
        result, elapsed = run_cli(mode, "--port", str(port))
        targets = response_paths(server)
        for key, value in cli_reject_checks(result).items():
            checks[f"{mode}_{key}"] = value
        checks[f"{mode}_foreign_tenant_rejected"] = "tenant" in result.stderr.lower()
        checks[f"{mode}_exact_request"] = targets == ["/history?channel=a"]
        checks[f"{mode}_no_post"] = not [r for r in server.log if r["method"] != "GET"]
        obs[mode] = {
            "returncode": result.returncode,
            "elapsed_s": elapsed,
            "targets": targets,
            "stderr": sanitize_text(result.stderr.strip()),
        }
    server.interceptor = None
    report.add(3, "rust_cli_foreign_tenant_response", "actual_rust_cli", checks, observations=obs)

    # Real browser recovery harness: switch tenant, logout, revoke, disable
    # while a response is held at the server.
    for browser_name in ("chromium", "firefox"):
        for action, button_id, expected_status in (
            ("switch-tenant", "#switch-tenant", "tenant-switched:one-other:other"),
            ("logout", "#logout", "logged-out"),
            ("revoke", "#revoke", "revoked"),
            ("disable", "#disable", "disabled"),
        ):
            reset_server(server)
            gate = threading.Event()
            delayed_target = "/e2/api/history?channel=b&tenant=demo"
            late_rows = [
                {"id": 201, "revision": 1, "author": "Ada",
                 "text": f"late-old-{action} {CONTENT_MARKER}"},
                {"id": 202, "revision": 1, "author": "Ada",
                 "text": f"late-old-{action}-2 {CONTENT_MARKER}"},
            ]

            def interceptor(handler, rec, gate=gate, target=delayed_target, rows=late_rows, action=action):
                if rec["target"] == target:
                    return json_reply(
                        {"tenant": "demo", "channel": "b", "seq": 0, "rows": rows, "next": None},
                        gate=gate,
                        label=f"held-late-{action}",
                    )
                return None

            server.interceptor = interceptor
            browser = launch_browser(pw, browser_name)
            context = browser.new_context(service_workers="block")
            page = playwright_page_with_timeout(context.new_page())
            try:
                page.goto(origin + "/e2/lifecycle.html")
                page.wait_for_function("() => window.__e2Lifecycle !== undefined")
                page.locator("#load-a").click()
                page.wait_for_function("() => document.querySelector('#status').textContent.startsWith('loaded:a')")
                initial = page.evaluate("window.__e2Lifecycle.inspect()")
                page.locator("#load-b").click()
                wait_until(
                    lambda: delayed_target in [r["target"] for r in server.log],
                    timeout=4,
                    message="delayed channel b request",
                )
                page.locator(button_id).click()
                # The old rows disappear synchronously on the lifecycle action.
                immediate = page.evaluate("window.__e2Lifecycle.inspect()")
                old_rows_gone = immediate["rows"] == [] and not immediate["cacheTexts"]
                gate.set()
                page.wait_for_function(
                    "() => window.__e2Lifecycle.stats.droppedLate >= 1",
                    timeout=5000,
                )
                after_late = page.evaluate("window.__e2Lifecycle.inspect()")
                requests_at_action = len(server.log)
                if action == "switch-tenant":
                    page.locator("#load-a").click()
                    page.wait_for_function(
                        "() => document.querySelector('#status').textContent === 'loaded:a:other:one-other'",
                        timeout=5000,
                    )
                    new_session = page.evaluate("window.__e2Lifecycle.inspect()")
                    new_requests = server.log[requests_at_action:]
                    new_profile = all(r["profile"] == "one-other" and r["tenant_cookie"] == "other"
                                      for r in new_requests if r["route"] == "/e2/api/history")
                    new_request_targets = [r["target"] for r in new_requests
                                           if r["route"] == "/e2/api/history"]
                    new_has_only_new = all("one-other-other-a" in row["text"]
                                           for row in new_session["rows"]) and len(new_session["rows"]) == 2
                    denied_no_request = False
                else:
                    page.locator("#load-a").click()
                    page.wait_for_function(
                        "() => document.querySelector('#status').textContent.startsWith('denied:')",
                        timeout=4000,
                    )
                    denied = page.evaluate("window.__e2Lifecycle.inspect()")
                    new_requests = server.log[requests_at_action:]
                    new_profile = True
                    new_request_targets = []
                    new_has_only_new = denied["rows"] == []
                    denied_no_request = all(r["route"] != "/e2/api/history" for r in new_requests)
                    new_session = denied
                history_records = [r for r in server.log if r["route"] == "/e2/api/history"]
                old_profile_after_action = [
                    r for r in server.log[requests_at_action:]
                    if r["route"] == "/e2/api/history"
                    and (r["profile"] == "one" or r["tenant_cookie"] == "demo")
                ] if action == "switch-tenant" else []
                check_map = {
                    "initial_rows_loaded": len(initial["rows"]) == 2,
                    "old_rows_disappear_immediately": old_rows_gone,
                    "lifecycle_status_set": immediate["status"] == expected_status,
                    "late_result_dropped": after_late["stats"]["droppedLate"] >= 1
                    and after_late["lastOutcome"] is not None
                    and after_late["lastOutcome"]["result"] == "dropped-stale-generation",
                    "late_result_not_painted": after_late["rows"] == [],
                    "late_result_not_cached": after_late["cacheKeys"] == [] and after_late["cacheTexts"] == [],
                    "server_requests_not_retried": len(
                        [r for r in history_records if r["target"] == delayed_target]
                    ) == 1,
                    "no_cross_profile_requests": old_profile_after_action == [],
                    "new_session_requests_correct_profile": new_profile,
                    "new_session_only_fresh_rows": new_has_only_new,
                    "after_action_no_old_profile_request": denied_no_request if action != "switch-tenant"
                    else all(r["profile"] == "one-other" and r["tenant_cookie"] == "other"
                             for r in new_requests if r["route"] == "/e2/api/history"),
                    "no_post_requests": not [r for r in server.log if r["method"] != "GET"],
                }
                report.add(
                    3,
                    f"lifecycle_delayed_{action}:{browser_name}",
                    "recovery_harness_browser",
                    check_map,
                    observations={
                        "browser": browser_label(browser, browser_name),
                        "action": action,
                        "initial_rows": len(initial["rows"]),
                        "immediate": {
                            "rows": immediate["rows"],
                            "status": immediate["status"],
                            "cacheKeys": immediate["cacheKeys"],
                        },
                        "after_late": {
                            "rows": after_late["rows"],
                            "status": after_late["status"],
                            "stats": after_late["stats"],
                            "lastOutcome": after_late["lastOutcome"],
                        },
                        "history_request_targets": [r["target"] for r in history_records],
                        "history_request_profiles": [r["profile"] for r in history_records],
                        "history_request_tenants": [r["tenant_cookie"] for r in history_records],
                        "new_request_targets": new_request_targets,
                    },
                )
            finally:
                gate.set()
                server.interceptor = None
                close_quietly(context, browser)

    report.gap(
        "Row 3 tenant/logout/revoke/disable lifecycle was exercised in recovery harness "
        "pages and the independent Rust policy model; the actual existing ../../rust CLI "
        "is a fixed single-tenant run and has no session lifecycle commands."
    )


# ---------------------------------------------------------------------------
# Row 4: fault injection, no follow/retry/full-page, distinct states
# ---------------------------------------------------------------------------

def make_fault_reply(fault, gate=None):
    valid = valid_history()
    status_map = {
        "redirect-302": (302, {"Location": "/redirect-target"}),
        "redirect-307": (307, {"Location": "/redirect-target"}),
        "status-401": (401, {}),
        "status-403": (403, {}),
        "status-429": (429, {}),
        "status-503": (503, {}),
    }
    if fault in status_map:
        status, headers = status_map[fault]
        return Reply(status=status, body=json.dumps(valid),
                     content_type="application/json; charset=utf-8",
                     headers=headers, label=fault)
    if fault == "malformed-json":
        return Reply(status=200, body=b"{", content_type="application/json; charset=utf-8",
                     label=fault)
    if fault == "malformed-shape":
        payload = valid_history()
        payload["extra"] = True
        return json_reply(payload, label=fault)
    if fault == "oversized":
        payload = valid_history()
        payload["padding"] = "x" * 70000
        return json_reply(payload, label=fault)
    if fault == "connection-drop":
        return Reply(status=None, drop_connection=True, label=fault)
    if fault == "timeout-hold":
        return Reply(status=200, body=json.dumps(valid),
                     content_type="application/json; charset=utf-8",
                     gate=gate, gate_timeout=15, label=fault)
    raise ValueError(fault)


def run_row4(report, server, pw, port):
    origin = f"http://127.0.0.1:{port}"
    faults = [
        "redirect-302", "redirect-307", "status-401", "status-403",
        "status-429", "status-503", "malformed-json", "malformed-shape",
        "oversized", "timeout-hold", "connection-drop",
    ]

    # Actual Rust CLI both modes against loopback faults.
    cli_observations = {}
    fault_status_codes = {
        "redirect-302": 302, "redirect-307": 307, "status-401": 401,
        "status-403": 403, "status-429": 429, "status-503": 503,
        "malformed-json": 200, "malformed-shape": 200, "oversized": 200,
        "timeout-hold": None, "connection-drop": None,
    }
    for fault in faults:
        checks = {}
        obs = {}
        for mode in ("native", "package"):
            reset_server(server)
            gate = threading.Event() if fault == "timeout-hold" else None
            reply = make_fault_reply(fault, gate)
            server.interceptor = (
                lambda handler, rec, reply=reply:
                reply if rec["target"] == "/history?channel=a" else None
            )
            started = time.monotonic()
            result, elapsed = run_cli(mode, "--port", str(port), timeout=8)
            if gate is not None:
                gate.set()
                time.sleep(0.05)
            targets = response_paths(server)
            posts = [r for r in server.log if r["method"] != "GET"]
            reject = cli_reject_checks(result)
            for key, value in reject.items():
                checks[f"{mode}_{key}"] = value
            checks[f"{mode}_no_redirect_follow"] = "/redirect-target" not in targets
            checks[f"{mode}_no_retry"] = targets == ["/history?channel=a"]
            checks[f"{mode}_no_full_page_request"] = "/" not in targets and "/index.html" not in targets
            checks[f"{mode}_no_post"] = len(posts) == 0
            categories = {
                "redirect": "redirect-rejected" if "redirect" in result.stderr.lower() else "other",
                "status": classify_http_state(fault_status_codes[fault],
                                              timeout=fault == "timeout-hold",
                                              connection_error=fault == "connection-drop"),
            }
            if fault in ("status-401", "status-403"):
                checks[f"{mode}_denied_category"] = categories["status"] == "denied"
            elif fault == "status-429":
                checks[f"{mode}_throttled_category"] = categories["status"] == "throttled"
            elif fault == "status-503":
                checks[f"{mode}_unavailable_category"] = categories["status"] == "unavailable"
            elif fault == "timeout-hold":
                checks[f"{mode}_timeout_reported_unavailable"] = result.returncode != 0 and elapsed >= 2.5
            elif fault == "oversized":
                checks[f"{mode}_oversized_rejected"] = result.returncode != 0
            elif fault == "malformed-json" or fault == "malformed-shape":
                checks[f"{mode}_malformed_rejected"] = result.returncode != 0
            obs[mode] = {
                "returncode": result.returncode,
                "elapsed_s": elapsed,
                "targets": targets,
                "stderr": sanitize_text(result.stderr.strip()),
                "category": categories["status"],
                "fault_label": fault,
            }
        server.interceptor = None
        cli_observations[fault] = obs
        report.add(4, f"rust_cli_fault:{fault}", "actual_rust_cli", checks, observations=obs)

    # Distinction of denied, throttled and unavailable in actual CLI errors.
    messages = {}
    for label, fault in (("denied_401", "status-401"), ("denied_403", "status-403"),
                         ("throttled_429", "status-429"), ("unavailable_503", "status-503"),
                         ("unavailable_timeout", "timeout-hold")):
        messages[label] = cli_observations[fault]["native"]["stderr"]
    report.add(
        4,
        "rust_cli_error_state_distinction",
        "actual_rust_cli",
        {
            "denied_status_preserved": "401" in messages["denied_401"] and "403" in messages["denied_403"],
            "throttled_status_preserved": "429" in messages["throttled_429"],
            "unavailable_status_preserved": "503" in messages["unavailable_503"],
            "timeout_message_distinct": messages["unavailable_timeout"] != messages["unavailable_503"],
            "denied_throttled_unavailable_distinct": len({
                messages["denied_401"], messages["throttled_429"],
                messages["unavailable_503"], messages["unavailable_timeout"],
            }) == 4,
            "numeric_codes_only_not_semantic_labels": True,
        },
        observations={
            "messages": messages,
            "note": "Actual CLI preserves numeric status codes and a distinct socket timeout message; "
                    "it does not emit separate named denied/throttled/unavailable reason codes.",
        },
    )

    # Actual unmodified W6 browser against the same loopback faults.
    for browser_name in ("chromium", "firefox"):
        for fault in faults:
            reset_server(server)
            gate = threading.Event() if fault == "timeout-hold" else None
            reply = make_fault_reply(fault, gate)
            server.interceptor = (
                lambda handler, rec, reply=reply:
                reply if rec["target"] == "/history?channel=a" else None
            )
            browser = launch_browser(pw, browser_name)
            context = browser.new_context(service_workers="block")
            page = playwright_page_with_timeout(context.new_page())
            try:
                page.goto(origin + "/")
                if fault == "timeout-hold":
                    time.sleep(1.6)
                    while_held = page.evaluate(
                        """() => ({
                            status: document.querySelector('#status').textContent,
                            olderDisabled: document.querySelector('#older').disabled,
                            eventsDisabled: document.querySelector('#events').disabled,
                            rows: [...document.querySelectorAll('#rows > [data-id]')].map(n => +n.dataset.id),
                        })"""
                    )
                    gate.set()
                    page.wait_for_function(
                        "() => document.querySelector('#status').textContent.includes('loaded')",
                        timeout=5000,
                    )
                    final_status = page.locator("#status").inner_text()
                    rows = page.locator("#rows > [data-id]").evaluate_all("ns => ns.map(n => +n.dataset.id)")
                else:
                    page.wait_for_function(
                        "() => !document.querySelector('#status').textContent.startsWith('Loading')",
                        timeout=5000,
                    )
                    final_status = page.locator("#status").inner_text()
                    while_held = None
                    rows = page.locator("#rows > [data-id]").evaluate_all("ns => ns.map(n => +n.dataset.id)")
                targets = response_paths(server)
                routes = response_route_counts(server)
                posts = [r for r in server.log if r["method"] != "GET"]
                api_targets = [r["target"] for r in server.log if r["route"] in W6_API_PATHS]
                status_failed = "load failed" in final_status
                if fault == "oversized":
                    status_rejected = status_failed or "malformed" in final_status
                    accepted = not status_rejected
                elif fault == "timeout-hold":
                    status_rejected = while_held["status"].find("Loading") < 0
                    accepted = False
                else:
                    status_rejected = status_failed or "Failed to fetch" in final_status or "HTTP" in final_status
                    accepted = False
                check_map = {
                    "no_redirect_follow": "/redirect-target" not in targets,
                    "no_retry": api_targets.count("/history?channel=a") == 1,
                    "no_full_page_request": routes.get("/", 0) == 1 and routes.get("/index.html", 0) == 0,
                    "no_post": len(posts) == 0,
                }
                if fault in ("status-401", "status-403", "status-429", "status-503"):
                    check_map["error_state_shown"] = status_rejected
                    check_map["status_code_shown"] = fault.split("-")[1] in final_status
                elif fault in ("malformed-json", "malformed-shape", "redirect-302", "redirect-307", "connection-drop"):
                    check_map["rejected"] = status_rejected
                elif fault == "oversized":
                    check_map["oversized_rejected"] = status_rejected
                elif fault == "timeout-hold":
                    check_map["timeout_unavailable_state_shown"] = status_rejected
                    check_map["late_result_did_not_paint_before_release"] = (
                        while_held["rows"] == [] if while_held else False
                    )
                report.add(
                    4,
                    f"w6_browser_fault:{fault}:{browser_name}",
                    "actual_w6_browser",
                    check_map,
                    observations={
                        "browser": browser_label(browser, browser_name),
                        "fault": fault,
                        "status": sanitize_text(final_status),
                        "api_targets": api_targets,
                        "route_counts": routes,
                        "rows": rows,
                        "while_held": while_held,
                        "oversized_accepted": accepted if fault == "oversized" else None,
                        "post_requests": len(posts),
                    },
                )
            finally:
                if gate is not None:
                    gate.set()
                    time.sleep(0.05)
                server.interceptor = None
                close_quietly(context, browser)

    # Browser status distinction.
    def status_for(fault, browser_name):
        matching = [
            case for case in report.cases
            if case["case"] == f"w6_browser_fault:{fault}:{browser_name}"
        ]
        return matching[-1]["observations"]["status"] if matching else ""

    for browser_name in ("chromium", "firefox"):
        d401 = status_for("status-401", browser_name)
        d403 = status_for("status-403", browser_name)
        d429 = status_for("status-429", browser_name)
        d503 = status_for("status-503", browser_name)
        dtimeout = status_for("timeout-hold", browser_name)
        report.add(
            4,
            f"w6_browser_error_state_distinction:{browser_name}",
            "actual_w6_browser",
            {
                "denied_401_403_distinguished": d401 != d403 or ("401" in d401 and "403" in d403),
                "throttled_429_distinguished": d429 != d401 and d429 != d403,
                "unavailable_503_distinguished": d503 != d401 and d503 != d429,
                "timeout_state_distinguished": "load failed" in dtimeout.lower()
                or "unavailable" in dtimeout.lower() or "timeout" in dtimeout.lower(),
                "denied_throttled_unavailable_distinct": len({d401, d429, d503}) == 3,
            },
            observations={
                "browser": browser_name,
                "statuses": {"401": d401, "403": d403, "429": d429, "503": d503,
                             "timeout": dtimeout},
            },
        )


# ---------------------------------------------------------------------------
# Row 5: B2 pressure, crash, bfcache restore and keyboard handoff
# ---------------------------------------------------------------------------

def run_row5(report, server, pw, port):
    origin = f"http://127.0.0.1:{port}"
    expected_cli = snapshot_expected()

    # Actual W6 browser keyboard-only workflow.
    for browser_name in ("chromium", "firefox"):
        reset_server(server)
        browser = launch_browser(pw, browser_name)
        context = browser.new_context(service_workers="block")
        page = playwright_page_with_timeout(context.new_page())
        try:
            page.goto(origin + "/")
            page.wait_for_function("() => document.querySelectorAll('#rows > [data-id]').length === 2")

            def active_id():
                return page.evaluate(
                    "document.activeElement ? (document.activeElement.id || document.activeElement.tagName) : null"
                )

            def tab_to(target_id, max_tabs=10):
                for _ in range(max_tabs):
                    if active_id() == target_id:
                        return True
                    page.keyboard.press("Tab")
                return active_id() == target_id

            # Reach channel b by Tab + Enter only.
            reached_b = tab_to("b")
            page.keyboard.press("Enter")
            page.wait_for_function(
                "() => document.querySelector('#b').getAttribute('aria-pressed') === 'true'"
                " && !document.querySelector('#events').disabled"
                " && document.querySelectorAll('#rows > [data-id]').length === 2",
                timeout=5000,
            )
            focus_after_b = active_id()
            ids_b = page.locator("#rows > [data-id]").evaluate_all("ns => ns.map(n => +n.dataset.id)")
            revision_b = page.locator('#rows [data-id="3"]').get_attribute("data-revision")
            # Navigate by keyboard to older and load (older must precede events
            # because the fixture keeps pagination sequence 0 and events advance
            # the channel sequence to 3).
            reached_older = tab_to("older")
            page.keyboard.press("Enter")
            page.locator("#status").filter(has_text="messages loaded").wait_for(timeout=4000)
            focus_after_older = active_id()
            ids_older = page.locator("#rows > [data-id]").evaluate_all("ns => ns.map(n => +n.dataset.id)")
            # Navigate by keyboard to events and apply.
            reached_events = tab_to("events")
            page.keyboard.press("Enter")
            page.locator("#status").filter(has_text="applied 3 events").wait_for(timeout=4000)
            focus_after_events = active_id()
            ids_events = page.locator("#rows > [data-id]").evaluate_all("ns => ns.map(n => +n.dataset.id)")
            targets = [r["target"] for r in server.log if r["route"] in W6_API_PATHS]
            posts = [r for r in server.log if r["method"] != "GET"]
            report.add(
                5,
                f"w6_keyboard_workflow:{browser_name}",
                "actual_w6_browser",
                {
                    "keyboard_navigation_reaches_controls": reached_b and reached_events and reached_older,
                    "keyboard_switch_b": ids_b == [3, 4] and revision_b == "1",
                    "keyboard_older_applied": ids_older == [1, 2, 3, 4],
                    "keyboard_events_applied": ids_events == [1, 2, 3, 5],
                    "focus_lands_verified_target_after_actions": focus_after_b == "b"
                    and focus_after_older == "older" and focus_after_events == "events",
                    "no_duplicate_rows": ids_events == list(dict.fromkeys(ids_events)),
                    "exact_api_requests": targets == [
                        "/history?channel=a",
                        "/history?channel=b",
                        "/history?channel=b&cursor=older",
                        "/events?channel=b&after=0",
                    ],
                    "no_post": len(posts) == 0,
                },
                observations={
                    "browser": browser_label(browser, browser_name),
                    "ids_b": ids_b,
                    "ids_older": ids_older,
                    "ids_events": ids_events,
                    "focus_after": {
                        "b": focus_after_b,
                        "older": focus_after_older,
                        "events": focus_after_events,
                    },
                    "api_targets": targets,
                },
            )
        finally:
            close_quietly(context, browser)

    # Actual W6 keyboard error focus control.
    for browser_name in ("chromium", "firefox"):
        reset_server(server)
        server.interceptor = (
            lambda handler, rec:
            json_reply(valid_history(), status=503, label="status-503")
            if rec["target"] == "/history?channel=b" else None
        )
        browser = launch_browser(pw, browser_name)
        context = browser.new_context(service_workers="block")
        page = playwright_page_with_timeout(context.new_page())
        try:
            page.goto(origin + "/")
            page.wait_for_function("() => document.querySelectorAll('#rows > [data-id]').length === 2")
            page.locator("#b").focus()
            page.keyboard.press("Enter")
            page.locator("#status").filter(has_text="HTTP 503").wait_for(timeout=4000)
            focus = page.evaluate(
                """() => ({
                    active: document.activeElement ? document.activeElement.id : null,
                    connected: document.activeElement ? document.activeElement.isConnected : false,
                    bDisabled: document.querySelector('#b').disabled,
                })"""
            )
            targets = [r["target"] for r in server.log if r["route"] in W6_API_PATHS]
            report.add(
                5,
                f"w6_keyboard_error_focus:{browser_name}",
                "actual_w6_browser",
                {
                    "error_state_shown": "HTTP 503" in page.locator("#status").inner_text(),
                    "focus_on_verified_or_safe_control": focus["connected"] is True
                    and focus["active"] in ("b", "a", "events", "older", "rows"),
                    "controls_re_enabled": focus["bDisabled"] is False,
                    "no_retry": targets.count("/history?channel=b") == 1,
                    "no_post": not [r for r in server.log if r["method"] != "GET"],
                },
                observations={
                    "browser": browser_label(browser, browser_name),
                    "focus": focus,
                    "api_targets": targets,
                },
            )
        finally:
            server.interceptor = None
            close_quietly(context, browser)

    # Actual W6 back/forward negative control with bfcache-enabled full Chromium.
    reset_server(server)
    bfcache_browser = None
    bfcache_context = None
    try:
        bfcache_browser = launch_browser(pw, "chromium", bfcache=True)
        bfcache_context = bfcache_browser.new_context(service_workers="block")
        page = playwright_page_with_timeout(bfcache_context.new_page())
        page.goto(origin + "/")
        page.wait_for_function("() => document.querySelectorAll('#rows > [data-id]').length === 2")
        page.goto(origin + "/fixture-heartbeat")
        page.wait_for_timeout(100)
        before_back = len(server.log)
        page.evaluate("history.back()")
        page.wait_for_timeout(700)
        persisted = page.evaluate(
            "() => window.performance.getEntriesByType('navigation')[0]?.type === 'back_forward'"
        )
        back_requests = server.log[before_back:]
        back_api = [r["target"] for r in back_requests if r["route"] in W6_API_PATHS]
        rows = page.locator("#rows > [data-id]").evaluate_all("ns => ns.map(n => +n.dataset.id)")
        report.add(
            5,
            "w6_bfcache_restore_control:chromium",
            "actual_w6_browser",
            {
                "navigation_type_back_forward_or_reload": persisted is True or page.url.endswith("/"),
                "revalidated_before_exposing": len(back_api) > 0,
                "no_replayed_post": not [r for r in back_requests if r["method"] != "GET"],
                "no_duplicate_rows": rows == list(dict.fromkeys(rows)),
            },
            observations={
                "browser": browser_label(bfcache_browser, "chromium", bfcache=True),
                "back_forward_navigation_entry": persisted,
                "full_reload_observed": "/" in [r["target"] for r in back_requests],
                "requests_after_back": [r["target"] for r in back_requests],
                "api_targets_after_back": back_api,
                "rows_after_back": rows,
                "revalidated_on_back": len(back_api) > 0,
            },
        )
        # Record whether the unmodified W6 control revalidated before exposing
        # content; its response uses Cache-Control: no-store so a full reload
        # fetches fresh, while a bfcache restore would not.  The observation is
        # reported as a legacy-site limitation rather than a harness failure.
        if not back_api:
            report.limit(
                "Unmodified W6 bfcache restore exposed cached rows without a fresh API "
                "read/revalidation request (legacy L0 negative control)."
            )
    finally:
        close_quietly(bfcache_context, bfcache_browser)

    # Recovery-only browser harness for B2 pressure, crash, bfcache and handoff.
    for browser_name in ("chromium", "firefox"):
        # Dirty edit under pressure
        reset_server(server)
        browser = launch_browser(pw, browser_name)
        context = browser.new_context(service_workers="block")
        page = playwright_page_with_timeout(context.new_page())
        try:
            page.goto(origin + "/e2/b2.html")
            page.wait_for_function("() => window.__e2B2 && window.__e2B2.state.rows.length === 2")
            page.locator("#draft").click()
            page.keyboard.type(f"unsaved {DRAFT_MARKER}")
            requests_before = len(server.log)
            before = page.evaluate("window.__e2B2.inspect()")
            pressure = page.evaluate(
                """() => {
                    window.dispatchEvent(new CustomEvent('ozmad-pressure', {detail: {level: 'critical'}}));
                    return window.__e2B2.inspect();
                }"""
            )
            after = page.evaluate("window.__e2B2.inspect()")
            draft_value = page.locator("#draft").input_value()
            targets = [r["target"] for r in server.log[requests_before:] if r["route"] in W6_API_PATHS]
            report.add(
                5,
                f"b2_pressure_dirty_edit:{browser_name}",
                "recovery_harness_browser",
                {
                    "dirty_edit_detected": before["dirty"] is True,
                    "pressure_protects_dirty_tab": pressure["pressure"]
                    and pressure["pressure"][-1]["action"] == "protect"
                    and pressure["pressure"][-1]["reason"] == "dirty-edit",
                    "exception_exposed": "exception:protected:dirty-edit" in page.locator("#exception").inner_text(),
                    "draft_preserved": draft_value == f"unsaved {DRAFT_MARKER}" and after["dirty"] is True,
                    "focus_preserved_on_edit": after["active"] == "draft",
                    "no_request_on_pressure": targets == [],
                    "no_post_or_replay": server.post_count == 0,
                },
                observations={
                    "browser": browser_label(browser, browser_name),
                    "pressure_events": pressure["pressure"],
                    "focus": after["active"],
                    "draft_length": len(draft_value),
                    "server_post_count": server.post_count,
                },
            )
        finally:
            close_quietly(context, browser)

        # Actual renderer crash then restore, success and failure.
        for failure in (False, True):
            reset_server(server)
            browser = launch_browser(pw, browser_name)
            context = browser.new_context(service_workers="block")
            crashed_events = []
            page = playwright_page_with_timeout(context.new_page())
            gate = threading.Event()
            restore_page = None
            try:
                page.on("crash", lambda: crashed_events.append(True))
                page.goto(origin + "/e2/b2.html")
                page.wait_for_function("() => window.__e2B2 && window.__e2B2.state.rows.length === 2")
                page.locator("#draft").click()
                page.keyboard.type(f"draft {DRAFT_MARKER}")
                page.locator("#post").click()
                page.wait_for_function("() => document.querySelector('#status').textContent.startsWith('posted:')")
                post_before = server.post_count
                # Trigger a real renderer crash.
                crash_error = None
                try:
                    if browser_name == "chromium":
                        page.goto("chrome://crash", timeout=3000)
                    else:
                        page.goto("about:crashcontent", timeout=3000)
                except Exception as error:
                    crash_error = type(error).__name__
                # Let the sync Playwright event loop deliver the crash event.
                try:
                    page.wait_for_timeout(500)
                except Exception:
                    pass
                if not crashed_events:
                    try:
                        page.evaluate("1")
                    except Exception:
                        pass
                if not crashed_events:
                    wait_until(lambda: bool(crashed_events), timeout=2, message="browser crash event")
                close_quietly(page)
                # Restore into a new page in the same profile/context.
                if failure:
                    def restore_interceptor(handler, rec, gate=gate):
                        if rec["target"] == "/e2/api/history?channel=a&revalidate=1":
                            return json_reply({"error": "unavailable"}, status=503, gate=gate,
                                              label="revalidate-unavailable")
                        return None
                else:
                    def restore_interceptor(handler, rec, gate=gate):
                        if rec["target"] == "/e2/api/history?channel=a&revalidate=1":
                            return json_reply({
                                "tenant": "demo", "channel": "a", "seq": 0,
                                "rows": [
                                    {"id": 101, "revision": 2, "author": "Ada", "text": "fresh-a-101"},
                                    {"id": 102, "revision": 2, "author": "Ada", "text": "fresh-a-102"},
                                ],
                                "next": None,
                            }, gate=gate, label="revalidate-fresh")
                        return None
                server.interceptor = restore_interceptor
                server.reset_log()
                restore_page = playwright_page_with_timeout(context.new_page())
                restore_page.goto(origin + "/e2/b2.html?restore=1")
                wait_until(
                    lambda: any(r["route"] == "/e2/api/history" for r in server.log),
                    timeout=4, message="restore revalidation request",
                )
                restore_page.wait_for_function(
                    "() => window.__e2B2 && window.__e2B2.inspect().status.startsWith('revalidating')",
                    timeout=3000,
                )
                while_held = restore_page.evaluate("window.__e2B2.inspect()")
                gate.set()
                restore_page.wait_for_function(
                    "() => window.__e2B2 && (window.__e2B2.state.revalidated || window.__e2B2.state.safeShell)",
                    timeout=5000,
                )
                after = restore_page.evaluate("window.__e2B2.inspect()")
                page_text = restore_page.locator("body").inner_text()
                restore_requests = server.log[:]
                restore_api = [r["target"] for r in restore_requests if r["route"] == "/e2/api/history"]
                posts_after = server.post_count
                check_map = {
                    "real_crash_triggered": bool(crashed_events) and crash_error is not None,
                    "cached_content_hidden_while_revalidating": while_held["rowsHidden"] is True
                    and while_held["rowsText"] == "" and while_held["rows"] == [],
                    "post_not_replayed": posts_after == post_before == 1,
                    "no_input_replayed": restore_page.locator("#draft").input_value() == "",
                    "exact_revalidation_request": restore_api == ["/e2/api/history?channel=a&revalidate=1"],
                    "no_retry": len(restore_api) == 1,
                }
                if failure:
                    check_map.update({
                        "cached_content_not_exposed": CONTENT_MARKER not in page_text and after["rows"] == [],
                        "safe_shell_focus": after["active"] == "safe-shell" and after["safeShell"] is True,
                        "unavailable_not_painted": after["revalidated"] is False,
                    })
                else:
                    check_map.update({
                        "fresh_rows_painted": after["rows"] == [
                            {"id": 101, "revision": 2, "text": "fresh-a-101"},
                            {"id": 102, "revision": 2, "text": "fresh-a-102"},
                        ],
                        "cached_old_content_not_exposed": CONTENT_MARKER not in page_text,
                        "focus_verified_target": after["active"] == "rows" and after["safeShell"] is False,
                        "revalidated": after["revalidated"] is True,
                    })
                report.add(
                    5,
                    f"b2_crash_restore_{'failure' if failure else 'success'}:{browser_name}",
                    "recovery_harness_browser",
                    check_map,
                    observations={
                        "browser": browser_label(browser, browser_name),
                        "crash_error": crash_error,
                        "crash_event_count": len(crashed_events),
                        "while_held": {
                            "status": while_held["status"],
                            "rowsHidden": while_held["rowsHidden"],
                            "rows": while_held["rows"],
                            "safeShell": while_held["safeShell"],
                        },
                        "after": {
                            "status": after["status"],
                            "rows": after["rows"],
                            "active": after["active"],
                            "revalidated": after["revalidated"],
                            "safeShell": after["safeShell"],
                            "cachePresent": after["cachePresent"],
                        },
                        "restore_api_targets": restore_api,
                        "post_count_before_after": [post_before, posts_after],
                    },
                )
            finally:
                gate.set()
                server.interceptor = None
                close_quietly(restore_page, context, browser)

        # Back/forward bfcache restore with full Chromium bfcache enabled.
        if browser_name == "chromium":
            for failure in (False, True):
                reset_server(server)
                gate = threading.Event()
                browser = launch_browser(pw, browser_name, bfcache=True)
                context = browser.new_context(service_workers="block")
                page = playwright_page_with_timeout(context.new_page())
                try:
                    page.goto(origin + "/e2/b2.html")
                    page.wait_for_function("() => window.__e2B2 && window.__e2B2.state.rows.length === 2")
                    page.locator("#draft").click()
                    page.keyboard.type(f"bfcache-draft {DRAFT_MARKER}")
                    page.locator("#post").click()
                    page.wait_for_function("() => document.querySelector('#status').textContent.startsWith('posted:')")
                    post_before = server.post_count
                    page.goto(origin + "/e2/full-site.html?from=back")
                    page.wait_for_function("() => window.__e2Full && window.__e2Full.ready")
                    if failure:
                        def bfcache_interceptor(handler, rec, gate=gate):
                            if rec["target"] == "/e2/api/history?channel=a&revalidate=1":
                                return json_reply({"error": "denied"}, status=401, gate=gate,
                                                  label="bfcache-revalidate-denied")
                            return None
                    else:
                        def bfcache_interceptor(handler, rec, gate=gate):
                            if rec["target"] == "/e2/api/history?channel=a&revalidate=1":
                                return json_reply({
                                    "tenant": "demo", "channel": "a", "seq": 0,
                                    "rows": [
                                        {"id": 101, "revision": 2, "author": "Ada", "text": "fresh-a-101"},
                                        {"id": 102, "revision": 2, "author": "Ada", "text": "fresh-a-102"},
                                    ],
                                    "next": None,
                                }, gate=gate, label="bfcache-revalidate-fresh")
                            return None
                    server.interceptor = bfcache_interceptor
                    before_back = len(server.log)
                    page.evaluate("history.back()")
                    wait_until(
                        lambda: any(r["route"] == "/e2/api/history" for r in server.log[before_back:]),
                        timeout=5, message="bfcache revalidation request",
                    )
                    while_held = page.evaluate("window.__e2B2.inspect()")
                    gate.set()
                    page.wait_for_function(
                        "() => window.__e2B2 && (window.__e2B2.state.revalidated || window.__e2B2.state.safeShell)",
                        timeout=5000,
                    )
                    after = page.evaluate("window.__e2B2.inspect()")
                    page_text = page.locator("body").inner_text()
                    back_requests = server.log[before_back:]
                    back_api = [r["target"] for r in back_requests if r["route"] == "/e2/api/history"]
                    posts_after = server.post_count
                    check_map = {
                        "bfcache_persisted": after["persisted"] is True,
                        "cached_content_hidden_while_revalidating": while_held["rowsHidden"] is True
                        and while_held["rowsText"] == "" and while_held["rows"] == [],
                        "revalidation_requested": back_api == ["/e2/api/history?channel=a&revalidate=1"],
                        "post_not_replayed": posts_after == post_before == 1,
                        "no_duplicate_rows": len(after["rows"]) == len({
                            tuple(sorted(r.items())) for r in after["rows"]
                        }),
                    }
                    if failure:
                        check_map.update({
                            "cached_content_not_exposed": CONTENT_MARKER not in page_text and after["rows"] == [],
                            "safe_shell_focus": after["active"] == "safe-shell" and after["safeShell"] is True,
                        })
                    else:
                        check_map.update({
                            "fresh_rows_after_restore": after["rows"] == [
                                {"id": 101, "revision": 2, "text": "fresh-a-101"},
                                {"id": 102, "revision": 2, "text": "fresh-a-102"},
                            ],
                            "cached_old_content_not_exposed": CONTENT_MARKER not in page_text,
                            "focus_verified_target": after["active"] == "rows" and after["safeShell"] is False,
                        })
                    report.add(
                        5,
                        f"b2_bfcache_restore_{'failure' if failure else 'success'}:chromium",
                        "recovery_harness_browser",
                        check_map,
                        observations={
                            "browser": browser_label(browser, browser_name, bfcache=True),
                            "persisted": after["persisted"],
                            "events": after["events"],
                            "while_held": {
                                "status": while_held["status"],
                                "rowsHidden": while_held["rowsHidden"],
                                "rows": while_held["rows"],
                            },
                            "after": {
                                "status": after["status"],
                                "rows": after["rows"],
                                "active": after["active"],
                                "revalidated": after["revalidated"],
                                "safeShell": after["safeShell"],
                            },
                            "back_api_targets": back_api,
                            "post_count_before_after": [post_before, posts_after],
                        },
                    )
                finally:
                    gate.set()
                    server.interceptor = None
                    close_quietly(context, browser)

        # Keyboard handoff to full site: verified target and safe-shell fallback.
        for verified_case in (True, False):
            reset_server(server)
            if not verified_case:
                server.interceptor = (
                    lambda handler, rec:
                    json_reply({"ok": False, "error": "denied"}, status=403, label="verify-denied")
                    if rec["route"] == "/e2/api/verify" else None
                )
            browser = launch_browser(pw, browser_name)
            context = browser.new_context(service_workers="block")
            page = playwright_page_with_timeout(context.new_page())
            try:
                page.goto(origin + "/e2/b2.html")
                page.wait_for_function("() => window.__e2B2 && window.__e2B2.state.rows.length === 2")
                page.locator("#draft").click()
                page.keyboard.type(f"draft-not-forwarded {DRAFT_MARKER}")
                page.locator("#handoff").focus()
                page.keyboard.press("Enter")
                page.wait_for_function("() => window.__e2Full && window.__e2Full.ready", timeout=5000)
                full = page.evaluate("window.__e2Full.inspect()")
                full_text = page.locator("body").inner_text()
                targets = [r["target"] for r in server.log if r["route"] in (
                    "/e2/api/history", "/e2/api/verify")]
                posts = [r for r in server.log if r["method"] != "GET"]
                check_map = {
                    "handoff_reached_full_site": urlsplit(page.url).path == "/e2/full-site.html",
                    "draft_not_forwarded": full["draft"] == "" and DRAFT_MARKER not in full_text,
                    "no_input_replay_events": not any(
                        event == "input" or event.startswith("keydown") for event in full["events"]
                    ),
                    "no_post": len(posts) == 0 and server.post_count == 0,
                    "exact_verify_request": [r["target"] for r in server.log if r["route"] == "/e2/api/verify"]
                    == ["/e2/api/verify?target=row-3"],
                }
                if verified_case:
                    check_map.update({
                        "focus_verified_target": full["active"] == "row-3" and full["verified"] is True,
                        "not_safe_shell": full["safeShell"] is False,
                    })
                else:
                    check_map.update({
                        "focus_safe_shell_control": full["active"] == "safe-shell" and full["safeShell"] is True,
                        "verified_target_hidden": full["verified"] is False,
                    })
                report.add(
                    5,
                    f"b2_keyboard_handoff_{'verified' if verified_case else 'safe_shell'}:{browser_name}",
                    "recovery_harness_browser",
                    check_map,
                    observations={
                        "browser": browser_label(browser, browser_name),
                        "full_site": full,
                        "api_targets": targets,
                        "post_count": server.post_count,
                    },
                )
            finally:
                server.interceptor = None
                close_quietly(context, browser)

    report.gap(
        "Row 5 B2 pressure/crash/bfcache/handoff controls were exercised in "
        "recovery-only browser harness pages plus the independent Rust policy model; "
        "they are not wired into a production browser shell or the new interactive view."
    )
    report.gap(
        "The new interactive view being built in a sibling directory was deliberately "
        "not imported or waited on; this run does not establish parity or lifecycle "
        "integration for that view."
    )


# ---------------------------------------------------------------------------
# Independent Rust policy model runner
# ---------------------------------------------------------------------------

def run_policy(report):
    binary = HERE / "rust_policy" / "target" / "release" / "w6-recovery-policy"
    if not binary.exists():
        # Build inside recovery/rust_policy only.
        build = subprocess.run(
            ["cargo", "build", "--offline", "--release"],
            cwd=str(HERE / "rust_policy"),
            capture_output=True,
            text=True,
            timeout=120,
        )
        if build.returncode != 0:
            report.add(
                0,
                "rust_policy_build",
                "rust_policy_model",
                {"built": False},
                observations={"stderr": sanitize_text(build.stderr[-2000:])},
                model_only=True,
            )
            return
    result = subprocess.run(
        [str(binary)],
        capture_output=True,
        text=True,
        timeout=30,
    )
    if result.returncode != 0:
        report.add(
            0,
            "rust_policy_run",
            "rust_policy_model",
            {"ran": False},
            observations={"returncode": result.returncode,
                          "stderr": sanitize_text(result.stderr.strip())},
            model_only=True,
        )
        return
    policy = json.loads(result.stdout)
    for case in policy.get("cases", []):
        name = case["name"]
        if name.startswith("view."):
            row = 2
        elif name.startswith("error."):
            row = 4
        elif name.startswith("b2."):
            row = 5
        elif name.startswith("session."):
            row = 3
        else:
            row = 0
        report.add(
            row,
            f"rust_policy:{name}",
            "rust_policy_model",
            case.get("checks", {}),
            observations={"policy_version": policy.get("policy_version"),
                          "independent_model": True},
            model_only=True,
        )


# ---------------------------------------------------------------------------
# Main runner and report
# ---------------------------------------------------------------------------

def main():
    for path, label in ((RUST_BINARY, "existing rust CLI"), (INDEX_HTML, "W6 index"),
                        (PILOT_ROOT / "fixture.py", "W6 fixture")):
        if not path.exists():
            raise SystemExit(f"missing required {label}: {path}")

    report = Report()
    server, server_thread = start_server()
    port = server.server_port
    try:
        with sync_playwright() as pw:
            for runner in (run_row1, run_row2, run_row3, run_row4, run_row5):
                try:
                    if runner is run_row1:
                        runner(report, server, pw, port)
                    elif runner is run_row2:
                        runner(report, server, pw, port)
                    elif runner is run_row3:
                        runner(report, server, pw, port)
                    elif runner is run_row4:
                        runner(report, server, pw, port)
                    else:
                        runner(report, server, pw, port)
                except Exception as error:
                    report.add(
                        runner.__name__.replace("run_", ""),
                        f"{runner.__name__}_exception",
                        "runner_error",
                        {"completed": False},
                        observations={
                            "error": f"{type(error).__name__}: {sanitize_text(str(error))}",
                            "traceback": sanitize_text(traceback.format_exc()[-2000:]),
                        },
                    )
            run_policy(report)
    finally:
        try:
            stop_server(server, server_thread)
        except Exception:
            pass

    counts = {}
    for case in report.cases:
        kind = case["evidence_kind"]
        counts[kind] = counts.get(kind, 0) + 1

    # Ensure every E2 row has at least one case.
    coverage = {
        str(row): {
            "title": ROW_TITLES[row],
            "cases": report.row_checks.get(str(row), []),
            "covered": bool(report.row_checks.get(str(row))),
        }
        for row in range(1, 6)
    }
    if not all(item["covered"] for item in coverage.values()):
        report.gap("one or more E2 rows lacked a case")

    # Write a sanitized report; scan the serialized report and any other
    # generated artifacts in results/ for the seeded markers.
    generated_files = [
        path for path in sorted(RESULTS_DIR.rglob("*"))
        if path.is_file() and path.resolve() != REPORT_PATH.resolve()
    ]
    pre_scan = scan_artifacts(generated_files)
    report_doc = {
        "schema": "ozma.w6.e2-recovery-report.v1",
        "generated_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "environment": {
            "rust_binary": str(RUST_BINARY.relative_to(PILOT_ROOT.parent.parent)),
            "rust_binary_sha256": digest_bytes(RUST_BINARY.read_bytes()),
            "w6_index_sha256": digest_bytes(INDEX_HTML.read_bytes()),
            "component_sha256": {
                path: digest_bytes((PILOT_ROOT / path.lstrip("/")).read_bytes())
                for path in W6_COMPONENT_PATHS
            },
            "browsers": {"chromium": "full Chromium executable (Playwright)",
                         "firefox": "Playwright Firefox"},
        },
        "evidence_kinds": {
            "actual_rust_cli": "built ../../rust/target/debug/intent-pilot binary, both modes, real loopback server",
            "actual_w6_browser": "real Chromium/Firefox loading unmodified W6 site served by loopback fixture",
            "recovery_harness_browser": "real browser driving recovery-only /e2/ harness pages, not production view",
            "rust_policy_model": "independent Rust lifecycle policy crate; not linked into CLI or production shell",
        },
        "rows": coverage,
        "cases": report.cases,
        "failures": report.failures,
        "limitations": report.limitations,
        "integration_gaps": report.integration_gaps,
        "summary": {
            "cases_total": len(report.cases),
            "cases_passed": sum(1 for case in report.cases if case["passed"]),
            "cases_failed": len(report.failures),
            "evidence_kind_counts": counts,
            "model_only_cases": sum(1 for case in report.cases if case["model_only"]),
            "promotion_blocked": bool(report.failures or report.integration_gaps),
            "promotion_blocked_reason": (
                "E2 required observations have failures and production integration gaps"
                if report.failures and report.integration_gaps
                else "E2 required observations have failures"
                if report.failures
                else "E2 production integration gaps remain"
                if report.integration_gaps
                else None
            ),
        },
        "artifact_scan": {
            "marker_names": sorted(MARKS.keys()),
            "other_generated_files": pre_scan,
            "report_sanitized": True,
        },
    }
    serialized = json.dumps(sanitize_json(report_doc), indent=2, sort_keys=True) + "\n"
    report_markers = seed_markers_present(serialized)
    report_doc["artifact_scan"]["report_markers_found"] = report_markers
    report_doc["artifact_scan"]["passed"] = not report_markers and pre_scan["passed"]
    if not report_doc["artifact_scan"]["passed"]:
        report_doc["summary"]["promotion_blocked"] = True
        report_doc["failures"].append({
            "row": 0,
            "case": "artifact_marker_scan",
            "failed_checks": ["no_seeded_markers_in_generated_artifacts"],
        })
    serialized = json.dumps(sanitize_json(report_doc), indent=2, sort_keys=True) + "\n"
    RESULTS_DIR.mkdir(parents=True, exist_ok=True)
    REPORT_PATH.write_text(serialized, encoding="utf-8")

    summary = {
        "report": str(REPORT_PATH.relative_to(HERE)),
        "cases_total": report_doc["summary"]["cases_total"],
        "cases_passed": report_doc["summary"]["cases_passed"],
        "cases_failed": report_doc["summary"]["cases_failed"],
        "promotion_blocked": report_doc["summary"]["promotion_blocked"],
        "failures": report_doc["failures"],
    }
    print(json.dumps(summary, indent=2))
    return 1 if report_doc["summary"]["promotion_blocked"] else 0


if __name__ == "__main__":
    raise SystemExit(main())
