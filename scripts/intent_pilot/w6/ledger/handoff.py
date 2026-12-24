#!/usr/bin/env python3
"""Bridge an actual Rust W6 disable reply to a fresh Chromium navigation.

This file is independent of ``ledger.py``. It never restores a saved snapshot:
after explicit confirmation, a fresh page in the same persistent Chromium
profile performs a full navigation to the trusted fixture origin. The tenant
and channel are read from the actual ``/history`` response, not from the URL or
the old snapshot. A matching entity focuses the safe read-only Messages list;
a mismatched entity focuses the body as a safe shell fallback.

The report stores only derived metadata/counts and request paths. Response
bodies and HTTP headers are read transiently and never stored.
"""

from __future__ import annotations

import argparse
import copy
import json
import os
import re
import select
import subprocess
import sys
import tempfile
from datetime import datetime, timezone
from pathlib import Path
from threading import Thread
from urllib.parse import parse_qs, urlsplit

HERE = Path(__file__).resolve().parent
W6 = HERE.parent
INTENT = W6.parent
sys.path.insert(0, str(INTENT))

import fixture  # noqa: E402

DEFAULT_BINARY = W6 / "view" / "target" / "release" / "w6-view"
PUBLIC_ORIGIN_SUFFIX = "127.0.0.1"
FORBIDDEN_REPORT_KEYS = {
    "content",
    "contents",
    "headers",
    "body",
    "raw",
    "text",
    "author",
    "rows",
    "html",
}


def default_chromium():
    root = Path.home() / ".cache" / "ms-playwright"
    candidates = []
    for path in root.glob("chromium-*/chrome-linux*/chrome"):
        match = re.search(r"chromium-(\d+)$", path.parent.parent.name)
        if match and path.is_file() and os.access(path, os.X_OK):
            candidates.append((int(match.group(1)), path))
    if not candidates:
        return None
    candidates.sort()
    return str(candidates[-1][1])


def filter_assets(paths):
    filtered = []
    for path in paths:
        route = path.split("?", 1)[0]
        if route in ("/", "/index.html", "/favicon.ico"):
            continue
        if path in fixture.COMPONENTS:
            continue
        filtered.append(path)
    return filtered


class UntrustedOrigin(ValueError):
    pass


class ConfirmationRequired(ValueError):
    pass


def trusted_origin_for_port(port):
    return f"http://{PUBLIC_ORIGIN_SUFFIX}:{int(port)}"


def validate_trusted_target(target_url, trusted_origin):
    """Accept only a normalised URL on the trusted loopback origin."""
    if not isinstance(target_url, str):
        raise UntrustedOrigin("target is not a string")
    parts = urlsplit(target_url)
    if parts.scheme != "http":
        raise UntrustedOrigin("scheme is not http")
    if parts.username is not None or parts.password is not None:
        raise UntrustedOrigin("userinfo is not allowed")
    if parts.hostname != PUBLIC_ORIGIN_SUFFIX:
        raise UntrustedOrigin("host is not the trusted loopback host")
    try:
        port = parts.port
    except ValueError as exc:
        raise UntrustedOrigin("invalid port") from exc
    trusted = urlsplit(trusted_origin)
    if trusted.scheme != "http" or trusted.hostname != PUBLIC_ORIGIN_SUFFIX:
        raise UntrustedOrigin("trusted origin is malformed")
    if port != trusted.port or parts.netloc != trusted.netloc:
        raise UntrustedOrigin("origin does not match trusted origin")
    if parts.path not in ("/", "/index.html"):
        raise UntrustedOrigin("unexpected path")
    if parts.fragment:
        raise UntrustedOrigin("fragment is not allowed")
    query = parse_qs(parts.query, keep_blank_values=True)
    if parts.query and (set(query) != {"initial"} or query["initial"][0] not in ("a", "b")):
        raise UntrustedOrigin("unexpected query")
    return f"{parts.scheme}://{parts.netloc}"


def take_requests(server):
    with server._requests_lock:
        return list(server.requests)


def read_line(stream, timeout):
    if not select.select([stream], [], [], timeout)[0]:
        return None
    chunks = bytearray()
    while True:
        byte = stream.read(1)
        if not byte:
            return bytes(chunks).decode("utf-8", "replace") if chunks else None
        if byte == b"\n":
            return chunks.decode("utf-8", "replace")
        chunks.extend(byte)


# ---------------------------------------------------------------------------
# Fixture server variants. Only metadata is kept in the report.


class MutatingHandler(fixture.FixtureHandler):
    def _json(self, status, payload):
        if urlsplit(self.path).path == "/history":
            mutator = getattr(self.server, "entity_mutator", None)
            if mutator is not None:
                payload = mutator(copy.deepcopy(payload))
        super()._json(status, payload)


def make_server(mutation=None):
    handler = MutatingHandler if mutation is not None else fixture.FixtureHandler
    server = fixture.FixtureServer(("127.0.0.1", 0), handler)
    if mutation is not None:
        server.entity_mutator = mutation
    return server


# ---------------------------------------------------------------------------
# Browser bridge: persistent profile, explicit confirmation, full navigation.


class HandoffBridge:
    def __init__(self, context, trusted_origin):
        self.context = context
        self.trusted_origin = trusted_origin
        self.pending = None
        self.calls = 0

    def request_handoff(self, disable_reply, expected_entity):
        if not isinstance(disable_reply, dict):
            raise ValueError("missing disable reply")
        if disable_reply.get("ok") is not True:
            raise ValueError("disable reply was not ok")
        if disable_reply.get("handoff") is not True:
            raise ValueError("disable reply did not request handoff")
        if disable_reply.get("snapshot") is not None:
            raise ValueError("disable reply must clear the old snapshot")
        if expected_entity.get("channel") not in ("a", "b"):
            raise ValueError("unsupported expected channel")
        if not isinstance(expected_entity.get("tenant"), str):
            raise ValueError("missing expected tenant")
        self.pending = {
            "expected": {
                "tenant": expected_entity["tenant"],
                "channel": expected_entity["channel"],
            }
        }
        return self.pending

    def confirm(self, confirmed):
        if confirmed is not True:
            raise ConfirmationRequired("explicit confirmation is required")
        if self.pending is None:
            raise ValueError("no pending handoff")
        plan = self.pending
        self.pending = None
        return plan

    def target_url_for(self, channel):
        path = "/?initial=b" if channel == "b" else "/"
        return self.trusted_origin + path

    def handoff(self, disable_reply, expected_entity, confirmed):
        """Only called with the explicit confirmation result.

        Returns a fresh page after a full navigation; the caller owns closing it.
        """
        pending = self.request_handoff(disable_reply, expected_entity)
        plan = self.confirm(confirmed)
        expected = plan["expected"]
        target_url = self.target_url_for(expected["channel"])
        if validate_trusted_target(target_url, self.trusted_origin) != self.trusted_origin:
            raise UntrustedOrigin("target escaped trusted origin")
        self.calls += 1
        page = self.context.new_page()
        untrusted_attempts = []

        def route_handler(route):
            request_url = route.request.url
            if request_url.startswith(self.trusted_origin + "/"):
                route.continue_()
            else:
                untrusted_attempts.append(1)
                route.abort()

        page.route("**/*", route_handler)
        entity = None
        response_status = None
        with page.expect_response(
            lambda response: urlsplit(response.url).path == "/history",
            timeout=8000,
        ) as response_info:
            page.goto(target_url, wait_until="load", timeout=10000)
        response = response_info.value
        response_status = response.status
        parsed = response.json()
        entity = {
            "tenant": parsed.get("tenant"),
            "channel": parsed.get("channel"),
            "seq": parsed.get("seq"),
        }
        del parsed
        entity_match = (
            entity.get("tenant") == expected.get("tenant")
            and entity.get("channel") == expected.get("channel")
        )
        if entity_match:
            page.wait_for_function(
                """() => {
                    const a = document.querySelector('#a');
                    const rows = document.querySelectorAll('#rows > [data-id]');
                    return !!(a && !a.disabled && rows.length > 0 &&
                        document.querySelector('button[aria-pressed=true]'));
                }""",
                timeout=5000,
            )
        else:
            page.wait_for_function(
                """() => {
                    const a = document.querySelector('#a');
                    const b = document.querySelector('#b');
                    return !!(a && b && !a.disabled && !b.disabled);
                }""",
                timeout=5000,
            )
        location_origin = page.evaluate("() => location.origin")
        state = dom_state(page)
        return {
            "page": page,
            "expected": expected,
            "target_url": target_url,
            "target_path": urlsplit(target_url).path + (
                "?" + urlsplit(target_url).query if urlsplit(target_url).query else ""
            ),
            "trusted_origin": self.trusted_origin,
            "location_origin": location_origin,
            "location_origin_ok": location_origin == self.trusted_origin,
            "untrusted_attempts": len(untrusted_attempts),
            "response_status": response_status,
            "entity": entity,
            "entity_match": entity_match,
            "fresh_state": state,
        }


def dom_state(page):
    return page.evaluate(
        """() => {
            const pressed = document.querySelector('button[aria-pressed=true]');
            const rows = document.querySelectorAll('#rows > [data-id]');
            const active = document.activeElement;
            return {
                active_channel: pressed ? pressed.id : null,
                row_count: rows.length,
                focused: active ? (active.id || active.tagName.toLowerCase()) : 'body',
                focused_tag: active ? active.tagName.toLowerCase() : null
            };
        }"""
    )


def parse_history_entity(response):
    parsed = response.json()
    entity = {
        "tenant": parsed.get("tenant"),
        "channel": parsed.get("channel"),
        "seq": parsed.get("seq"),
    }
    del parsed
    return entity


# ---------------------------------------------------------------------------
# Native prelude for integration. Stored fields are derived metadata only.


class NativeSession:
    def __init__(self, binary, mode, port, timeout=8.0):
        self.binary = binary
        self.mode = mode
        self.port = port
        self.timeout = timeout
        self.proc = None
        self.derived = {
            "mode": mode,
            "actions": [],
            "requests": [],
            "last_row_count": None,
            "last_seq": None,
            "last_channel": None,
            "last_tenant": None,
            "disable": None,
            "requests_after_disable": None,
            "quit_ok": False,
            "returncode": None,
            "errors": [],
        }

    def start(self):
        self.proc = subprocess.Popen(
            [str(self.binary), "--mode", self.mode, "--port", str(self.port)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            bufsize=0,
        )
        early = read_line(self.proc.stdout, 0.4)
        if early is not None:
            self.derived["errors"].append("unexpected stdout greeting")
        # The greeting line, if any, must not be mistaken for a reply.

    def send(self, action):
        self.proc.stdin.write((json.dumps({"action": action}) + "\n").encode())
        self.proc.stdin.flush()
        line = read_line(self.proc.stdout, self.timeout)
        if line is None:
            raise TimeoutError(f"no reply for {action}")
        reply = json.loads(line)
        return reply

    def prepare(self, channel):
        actions = ["a", "older", "events"] if channel == "a" else [
            "a",
            "older",
            "events",
            "b",
            "older",
        ]
        self.derived["actions"] = list(actions)
        last_snapshot = None
        for action in actions:
            reply = self.send(action)
            if not reply.get("ok") or reply.get("snapshot") is None:
                raise RuntimeError(f"native action {action} failed")
            last_snapshot = reply["snapshot"]
            # Keep only derived entity metadata; discard snapshot immediately.
            self.derived["last_row_count"] = len(last_snapshot["rows"])
            self.derived["last_seq"] = last_snapshot.get("seq")
            self.derived["last_channel"] = last_snapshot.get("channel")
            self.derived["last_tenant"] = last_snapshot.get("tenant")
            last_snapshot = None
        disable = self.send("disable")
        self.derived["disable"] = {
            "ok": disable.get("ok"),
            "handoff": disable.get("handoff"),
            "snapshot_present": disable.get("snapshot") is not None,
            "error_present": disable.get("error") is not None,
        }
        return disable

    def finish(self):
        if self.proc is None:
            return
        try:
            if self.proc.poll() is None:
                reply = self.send("quit")
                self.derived["quit_ok"] = reply.get("ok") is True
                self.proc.wait(timeout=4)
            self.derived["returncode"] = self.proc.returncode
            line = read_line(self.proc.stdout, 0.05)
            if line is not None:
                self.derived["errors"].append("extra stdout after quit")
        except Exception as exc:
            self.derived["errors"].append(type(exc).__name__)
        finally:
            if self.proc.poll() is None:
                self.proc.kill()
                self.proc.wait(timeout=3)


# ---------------------------------------------------------------------------
# Ledger-like checks local to handoff.py (independent of ledger.py).


class Checks:
    def __init__(self):
        self.items = []
        self.missing = []

    def add(self, case, name, ok, detail=None):
        entry = {"case": case, "name": name, "ok": bool(ok)}
        if detail is not None:
            entry["detail"] = detail
        self.items.append(entry)

    def missing_observable(self, case, observable, detail=None):
        self.missing.append({
            "case": case,
            "observable": observable,
            **({"detail": detail} if detail is not None else {}),
        })

    @property
    def passed(self):
        return all(item["ok"] for item in self.items)


def scan_forbidden_keys(value, path="$", found=None):
    if found is None:
        found = []
    if isinstance(value, dict):
        for key, child in value.items():
            key_lower = str(key).lower()
            if key_lower in FORBIDDEN_REPORT_KEYS:
                found.append(f"{path}.{key}")
            scan_forbidden_keys(child, f"{path}.{key}", found)
    elif isinstance(value, list):
        for index, child in enumerate(value):
            scan_forbidden_keys(child, f"{path}[{index}]", found)
    return found


RAW_FIXTURE_SENTINELS = (
    "a-3",
    "a-4",
    "b-3",
    "b-4",
    "a-3-edited",
    "a-5",
    "Ada",
    "Content-Type",
    "Content-Length",
    "Cache-Control",
    "application/json",
    "text/html",
)


def scan_forbidden_values(serialized_text):
    return [token for token in RAW_FIXTURE_SENTINELS if token in serialized_text]


def run_handoff_case(checks, case_name, context, bridge, server, expected,
                     confirmed, simulate_old_row_count, native_session=None,
                     disable_reply=None, native_requests=None,
                     native_expected_count=None, untrusted_only=False,
                     expect_match=True):
    if disable_reply is None:
        disable_reply = {
            "ok": True,
            "handoff": True,
            "snapshot": None,
            "error": None,
        }
    case_report = {
        "name": case_name,
        "mode": native_session.mode if native_session else None,
        "channel": expected["channel"],
        "expected_entity": {
            "tenant": expected["tenant"],
            "channel": expected["channel"],
        },
        "confirmation": {
            "required": True,
            "unconfirmed_blocked": False,
            "confirmed": confirmed is True,
        },
        "trusted_origin": {
            "target_valid": True,
            "trusted_origin": bridge.trusted_origin,
            "location_origin_ok": None,
            "untrusted_attempts": 0,
        },
        "disable": {
            "ok": disable_reply.get("ok"),
            "handoff": disable_reply.get("handoff"),
            "snapshot_present": disable_reply.get("snapshot") is not None,
            "error_present": disable_reply.get("error") is not None,
        },
        "native": None,
        "navigation": None,
        "focus": None,
        "keyboard": None,
        "server": None,
        "errors": [],
    }
    page = None
    try:
        requests_start = len(take_requests(server))
        # Explicit confirmation gate: an unconfirmed attempt must not create a
        # page or reach the server.
        bridge.request_handoff(disable_reply, expected)
        blocked = False
        try:
            bridge.confirm(False)
        except ConfirmationRequired:
            blocked = True
        checks.add(case_name, "confirmation.unconfirmed_blocked", blocked)
        case_report["confirmation"]["unconfirmed_blocked"] = blocked
        # Declining handoff outright must not create a page or request.
        pages_before_false = len(context.pages)
        false_blocked = False
        try:
            bridge.handoff(disable_reply, expected, confirmed=False)
        except ConfirmationRequired:
            false_blocked = True
        checks.add(
            case_name,
            "confirmation.false_handoff_no_page_or_request",
            false_blocked
            and len(context.pages) == pages_before_false
            and len(take_requests(server)) == requests_start,
            {
                "blocked": false_blocked,
                "pages_before": pages_before_false,
                "pages_after": len(context.pages),
                "requests_before": requests_start,
                "requests_after": len(take_requests(server)),
            },
        )
        # Restore pending request for the confirmed attempt.
        bridge.request_handoff(disable_reply, expected)

        if untrusted_only:
            rejected = {}
            targets = {
                "wrong-host": f"http://localhost:{urlsplit(bridge.trusted_origin).port}/",
                "wrong-port": f"http://127.0.0.1:{int(urlsplit(bridge.trusted_origin).port) + 1}/",
                "https-scheme": f"https://127.0.0.1:{urlsplit(bridge.trusted_origin).port}/",
                "bad-path": bridge.trusted_origin + "/other",
            }
            for label, target in targets.items():
                try:
                    validate_trusted_target(target, bridge.trusted_origin)
                    rejected[label] = False
                except UntrustedOrigin:
                    rejected[label] = True
            all_rejected = all(rejected.values())
            checks.add(case_name, "trusted_origin.rejected_targets",
                       all_rejected, rejected)
            after = len(take_requests(server))
            checks.add(case_name, "trusted_origin.no_request_before_navigation",
                       after == requests_start,
                       {"start": requests_start, "after": after})
            case_report["trusted_origin"]["target_valid"] = False
            case_report["trusted_origin"]["rejected_targets"] = rejected
            # A bridge configured with an untrusted origin must reject before
            # creating a page or navigating anywhere.
            page_count_before = len(context.pages)
            bad_origin = f"http://localhost:{urlsplit(bridge.trusted_origin).port}"
            bad_bridge = HandoffBridge(context, bad_origin)
            try:
                bad_bridge.handoff(disable_reply, expected, confirmed=True)
                got = "accepted"
            except UntrustedOrigin:
                got = "rejected"
            checks.add(case_name, "trusted_origin.bridge_rejects_before_page",
                       got == "rejected", got)
            checks.add(case_name, "trusted_origin.no_extra_page",
                       len(context.pages) == page_count_before,
                       {"before": page_count_before, "after": len(context.pages)})
            checks.add(case_name, "trusted_origin.no_requests_after_rejection",
                       len(take_requests(server)) == requests_start)
            return case_report

        if native_session is not None:
            checks.add(case_name, "native.no_request_between_disable_and_confirm",
                       take_requests(server) == native_requests
                       and requests_start == native_expected_count,
                       {"requests_now": take_requests(server),
                        "native_requests": native_requests})
            checks.add(case_name, "native.disable_cleared_snapshot",
                       disable_reply.get("ok") is True
                       and disable_reply.get("handoff") is True
                       and disable_reply.get("snapshot") is None,
                       case_report["disable"])

        # Confirmed handoff: fresh page, full navigation on trusted origin.
        page_before = len(context.pages)
        handoff = bridge.handoff(
            disable_reply,
            expected,
            confirmed=True if confirmed is True else False,
        )
        page = handoff["page"]
        requests_after_navigation = take_requests(server)
        navigation_delta = requests_after_navigation[requests_start:]
        navigation_api = filter_assets(navigation_delta)
        navigation_has_document = any(
            path in ("/", "/index.html") or path.startswith("/?initial=")
            for path in navigation_delta
        )
        expected_channel = expected["channel"]
        navigation_doc_ok = (
            handoff["target_path"].split("?")[0] in navigation_delta
            or any(path.startswith(handoff["target_path"]) for path in navigation_delta)
        )
        checks.add(case_name, "navigation.fresh_page",
                   len(context.pages) == page_before + 1,
                   {"before": page_before, "after": len(context.pages)})
        checks.add(case_name, "navigation.full_document_requested",
                   navigation_has_document and navigation_doc_ok,
                   {"target_path": handoff["target_path"],
                    "document_paths": [
                        p for p in navigation_delta
                        if p in ("/", "/index.html") or p.startswith("/?initial=")
                    ]})
        checks.add(case_name, "trusted_origin.location_matches",
                   handoff["location_origin_ok"]
                   and handoff["location_origin"] == bridge.trusted_origin
                   and handoff["untrusted_attempts"] == 0,
                   {"location_origin": handoff["location_origin"],
                    "trusted_origin": bridge.trusted_origin,
                    "untrusted_attempts": handoff["untrusted_attempts"]})
        entity = handoff["entity"]
        checks.add(case_name, "response.tenant_channel_actual",
                   isinstance(entity.get("tenant"), str)
                   and isinstance(entity.get("channel"), str),
                   entity)
        checks.add(case_name, "response.entity_match",
                   handoff["entity_match"] is bool(expect_match),
                   {"expected_match": bool(expect_match),
                    "expected": expected,
                    "actual": entity})
        checks.add(case_name, "navigation.api_only_fresh_history",
                   navigation_api == [f"/history?channel={expected_channel}"],
                   {"actual": navigation_api,
                    "expected": [f"/history?channel={expected_channel}"]})
        expected_fresh_rows = 2 if handoff["entity_match"] else 0
        checks.add(case_name, "navigation.fresh_state_not_obsolete",
                   handoff["fresh_state"]["row_count"] == expected_fresh_rows
                   and entity.get("seq") == 0
                   and handoff["fresh_state"]["row_count"] != simulate_old_row_count,
                   {"fresh_row_count": handoff["fresh_state"]["row_count"],
                    "expected_fresh_row_count": expected_fresh_rows,
                    "response_seq": entity.get("seq"),
                    "simulated_or_native_old_row_count": simulate_old_row_count})

        if native_session is not None:
            checks.add(case_name, "native.no_replay_during_handoff",
                       filter_assets(navigation_delta)
                       == [f"/history?channel={expected_channel}"],
                       {"actual": filter_assets(navigation_delta)})

        case_report["trusted_origin"]["location_origin_ok"] = handoff["location_origin_ok"]
        case_report["trusted_origin"]["untrusted_attempts"] = handoff["untrusted_attempts"]
        case_report["navigation"] = {
            "target_path": handoff["target_path"],
            "fresh_page": True,
            "response_status": handoff["response_status"],
            "entity": handoff["entity"],
            "entity_match": handoff["entity_match"],
            "fresh_state": handoff["fresh_state"],
            "document_requested": navigation_has_document and navigation_doc_ok,
            "api_paths": navigation_api,
            "obsolete_row_count": simulate_old_row_count,
        }

        matched = handoff["entity_match"]
        if matched:
            # Focus the read-only Messages list, then fresh Tab -> older,
            # Enter -> exactly one new older-history response.
            page.locator("#rows").focus()
            focused = dom_state(page)
            checks.add(case_name, "focus.safe_target_rows",
                       focused["focused"] == "rows",
                       focused)
            count_before_tab = len(take_requests(server))
            page.keyboard.press("Tab")
            focused_after_tab = dom_state(page)
            count_after_tab = len(take_requests(server))
            checks.add(case_name, "focus.tab_reaches_older",
                       focused_after_tab["focused"] == "older",
                       focused_after_tab)
            checks.add(case_name, "keyboard.tab_no_request",
                       count_after_tab == count_before_tab,
                       {"delta": count_after_tab - count_before_tab})
            count_before_enter = len(take_requests(server))
            with page.expect_response(
                lambda response: (
                    urlsplit(response.url).path == "/history"
                    and "cursor=older" in response.url
                ),
                timeout=6000,
            ) as older_info:
                page.keyboard.press("Enter")
            older_entity = parse_history_entity(older_info.value)
            page.wait_for_function(
                "() => document.querySelectorAll('#rows > [data-id]').length === 4",
                timeout=5000,
            )
            after_enter_state = dom_state(page)
            requests_after_enter = take_requests(server)
            enter_delta = requests_after_enter[count_before_enter:]
            checks.add(case_name, "keyboard.enter_one_request",
                       enter_delta == [f"/history?channel={expected_channel}&cursor=older"],
                       {"actual": enter_delta,
                        "expected": [f"/history?channel={expected_channel}&cursor=older"]})
            checks.add(case_name, "keyboard.interaction_entity",
                       older_entity.get("tenant") == expected["tenant"]
                       and older_entity.get("channel") == expected_channel,
                       older_entity)
            checks.add(case_name, "keyboard.fresh_rows",
                       after_enter_state["row_count"] == 4
                       and after_enter_state["active_channel"] == expected_channel,
                       after_enter_state)
            case_report["focus"] = {
                "kind": "target",
                "target": "rows",
                "active_element": focused["focused"],
                "safe": focused["focused"] == "rows",
            }
            case_report["keyboard"] = {
                "kind": "fresh_tab_enter",
                "keys": ["Tab", "Enter"],
                "tab_requests_added": count_after_tab - count_before_tab,
                "enter_requests_added": len(enter_delta),
                "request_paths": enter_delta,
                "interaction_response_entity": older_entity,
                "row_count_before": 2,
                "row_count_after": after_enter_state["row_count"],
                "active_channel_after": after_enter_state["active_channel"],
            }
        else:
            # Mismatched tenant/channel: do not focus app controls. Focus body
            # as safe shell; Enter and Space must cause no network effect.
            page.evaluate(
                """() => {
                    const active = document.activeElement;
                    if (active && active.blur) active.blur();
                    if (document.body) {
                        if (!document.body.hasAttribute('tabindex')) {
                            document.body.setAttribute('tabindex', '-1');
                        }
                        document.body.focus();
                    }
                }"""
            )
            shell_state = dom_state(page)
            checks.add(case_name, "focus.safe_shell_fallback",
                       shell_state["focused"] in ("body", "html")
                       and shell_state["focused"] not in (
                           "a", "b", "events", "rows", "older"),
                       shell_state)
            keys = ["Enter", "Space"]
            count_before_keys = len(take_requests(server))
            row_count_before_keys = shell_state["row_count"]
            active_channel_before = shell_state["active_channel"]
            for key in keys:
                page.keyboard.press(key)
                page.wait_for_timeout(120)
            requests_after_keys = take_requests(server)
            key_delta = requests_after_keys[count_before_keys:]
            shell_after = dom_state(page)
            checks.add(case_name, "keyboard.safe_shell_no_request",
                       key_delta == [],
                       {"actual": key_delta})
            checks.add(case_name, "keyboard.safe_shell_state_unchanged",
                       shell_after["row_count"] == row_count_before_keys
                       and shell_after["active_channel"] == active_channel_before,
                       {"before": shell_state, "after": shell_after})
            case_report["focus"] = {
                "kind": "safe-shell",
                "target": "body",
                "active_element": shell_state["focused"],
                "safe": True,
            }
            case_report["keyboard"] = {
                "kind": "safe_shell_keys",
                "keys": keys,
                "requests_added": len(key_delta),
                "request_paths": key_delta,
                "row_count_before": row_count_before_keys,
                "row_count_after": shell_after["row_count"],
            }

        case_report["server"] = {
            "requests_at_start": requests_start,
            "requests_after_navigation": len(requests_after_navigation),
            "requests_after_keyboard": len(take_requests(server)),
            "navigation_delta_paths": navigation_delta,
        }
        if native_session is not None:
            case_report["server"]["native_requests"] = native_requests
            case_report["server"]["native_expected_count"] = native_expected_count
    except Exception as exc:
        case_report["errors"].append(f"{type(exc).__name__}: {exc}")
        checks.add(case_name, "case.completed", False, case_report["errors"])
    finally:
        if page is not None:
            try:
                page.close()
            except Exception:
                pass
    return case_report


# ---------------------------------------------------------------------------
# Suites


def run_browser_only(args, checks, profile_dir):
    cases = []
    context = None
    context_id = None
    same_context = []
    try:
        from playwright.sync_api import sync_playwright

        with sync_playwright() as pw:
            launch = {"headless": True}
            executable = args.executable or default_chromium()
            if executable:
                launch["executable_path"] = executable
            context = pw.chromium.launch_persistent_context(profile_dir, **launch)
            for blank in list(context.pages):
                blank.close()
            context_id = id(context)
            engine = context.browser.version if context.browser else None
            bridge = HandoffBridge(context, "http://127.0.0.1:0")
            specs = [
                {
                    "name": "browser-only:match-a",
                    "expected": {"tenant": "demo", "channel": "a"},
                    "mutation": None,
                    "old_rows": 4,
                    "untrusted": False,
                },
                {
                    "name": "browser-only:match-b",
                    "expected": {"tenant": "demo", "channel": "b"},
                    "mutation": None,
                    "old_rows": 4,
                    "untrusted": False,
                },
                {
                    "name": "browser-only:mismatch-tenant",
                    "expected": {"tenant": "demo", "channel": "a"},
                    "mutation": lambda payload: {
                        **payload,
                        "tenant": "other",
                    },
                    "old_rows": 4,
                    "untrusted": False,
                },
                {
                    "name": "browser-only:mismatch-channel",
                    "expected": {"tenant": "demo", "channel": "b"},
                    "mutation": lambda payload: {
                        **payload,
                        "channel": "a",
                    },
                    "old_rows": 4,
                    "untrusted": False,
                },
                {
                    "name": "browser-only:untrusted-origin",
                    "expected": {"tenant": "demo", "channel": "a"},
                    "mutation": None,
                    "old_rows": 4,
                    "untrusted": True,
                },
            ]
            for spec in specs:
                server = make_server(spec["mutation"])
                thread = Thread(
                    target=server.serve_forever, args=(0.02,), daemon=True
                )
                thread.start()
                try:
                    port = server.server_port
                    bridge.trusted_origin = trusted_origin_for_port(port)
                    if spec["untrusted"]:
                        page = None
                        case = run_handoff_case(
                            checks,
                            spec["name"],
                            context,
                            bridge,
                            server,
                            spec["expected"],
                            confirmed=True,
                            simulate_old_row_count=spec["old_rows"],
                            untrusted_only=True,
                        )
                    else:
                        case = run_handoff_case(
                            checks,
                            spec["name"],
                            context,
                            bridge,
                            server,
                            spec["expected"],
                            confirmed=True,
                            simulate_old_row_count=spec["old_rows"],
                            expect_match=spec["name"].startswith("browser-only:match-"),
                        )
                    case["requests_seen"] = take_requests(server)
                    cases.append(case)
                    if context is not None:
                        same_context.append(id(context) == context_id)
                finally:
                    server.shutdown()
                    server.server_close()
                    thread.join(timeout=5)
            context.close()
            context = None
        return {
            "engine": engine,
            "cases": cases,
            "same_context": all(same_context),
            "profile_persistent": True,
        }
    except Exception as exc:
        checks.add("browser-only", "suite.completed", False, f"{type(exc).__name__}: {exc}")
        return {
            "engine": None,
            "cases": cases,
            "same_context": all(same_context) if same_context else False,
            "profile_persistent": True,
        }
    finally:
        if context is not None:
            try:
                context.close()
            except Exception:
                pass


def run_integration(args, checks, profile_dir):
    binary = args.binary.expanduser().resolve()
    if not binary.exists():
        raise FileNotFoundError(
            f"native view binary not found: {binary}; run --browser-only or "
            "provide --binary; this tool does not wait for the sibling build"
        )
    if not os.access(binary, os.X_OK):
        raise PermissionError(f"native view is not executable: {binary}")
    modes = [m.strip() for m in args.modes.split(",") if m.strip()]
    channels = [c.strip() for c in args.channels.split(",") if c.strip()]
    for mode in modes:
        if mode not in ("native", "package"):
            raise ValueError(f"unknown mode {mode}")
    for channel in channels:
        if channel not in ("a", "b"):
            raise ValueError(f"unknown channel {channel}")
    cases = []
    context = None
    same_context = []
    coverage = set()
    try:
        from playwright.sync_api import sync_playwright

        with sync_playwright() as pw:
            launch = {"headless": True}
            executable = args.executable or default_chromium()
            if executable:
                launch["executable_path"] = executable
            context = pw.chromium.launch_persistent_context(profile_dir, **launch)
            for blank in list(context.pages):
                blank.close()
            context_id = id(context)
            engine = context.browser.version if context.browser else None
            bridge = HandoffBridge(context, "http://127.0.0.1:0")
            for mode in modes:
                for channel in channels:
                    case_name = f"{mode}:{channel}"
                    server = make_server()
                    thread = Thread(
                        target=server.serve_forever, args=(0.02,), daemon=True
                    )
                    thread.start()
                    native = NativeSession(binary, mode, server.server_port)
                    try:
                        native.start()
                        disable = native.prepare(channel)
                        native_requests = take_requests(server)
                        native_expected_count = len(native_requests)
                        expected_paths = (
                            [
                                "/history?channel=a",
                                "/history?channel=a&cursor=older",
                                "/events?channel=a&after=0",
                            ]
                            if channel == "a"
                            else [
                                "/history?channel=a",
                                "/history?channel=a&cursor=older",
                                "/events?channel=a&after=0",
                                "/history?channel=b",
                                "/history?channel=b&cursor=older",
                            ]
                        )
                        checks.add(case_name, "native.requests_match_actions",
                                   native_requests == expected_paths,
                                   {"actual": native_requests,
                                    "expected": expected_paths})
                        checks.add(case_name, "native.last_entity_channel",
                                   native.derived["last_channel"] == channel
                                   and native.derived["last_tenant"] == "demo",
                                   {"tenant": native.derived["last_tenant"],
                                    "channel": native.derived["last_channel"]})
                        bridge.trusted_origin = trusted_origin_for_port(
                            server.server_port
                        )
                        expected = {
                            "tenant": native.derived["last_tenant"],
                            "channel": native.derived["last_channel"],
                        }
                        # Disable must not dispatch anything.
                        if disable.get("ok") is not True or disable.get("handoff") is not True:
                            checks.add(case_name, "native.disable_reply", False,
                                       {"ok": disable.get("ok"),
                                        "handoff": disable.get("handoff")})
                        else:
                            checks.add(case_name, "native.disable_reply", True)
                        if disable.get("snapshot") is not None:
                            checks.add(case_name, "native.disable_snapshot_cleared",
                                       False, "snapshot was not null")
                        else:
                            checks.add(case_name, "native.disable_snapshot_cleared",
                                       True)
                        after_disable = take_requests(server)
                        checks.add(case_name, "native.disable_no_request",
                                   after_disable == native_requests,
                                   {"before": native_requests, "after": after_disable})
                        # Pass the actual Rust disable reply (never its old
                        # snapshot content) to the confirmed handoff bridge.
                        case = run_handoff_case(
                            checks,
                            case_name,
                            context,
                            bridge,
                            server,
                            expected,
                            confirmed=args.confirm_handoff,
                            simulate_old_row_count=native.derived["last_row_count"],
                            native_session=native,
                            disable_reply=disable,
                            native_requests=native_requests,
                            native_expected_count=native_expected_count,
                        )
                        del disable
                        native.finish()
                        case["native"] = native.derived
                        checks.add(case_name, "native.quit_clean",
                                   native.derived["quit_ok"]
                                   and native.derived["returncode"] == 0
                                   and not native.derived["errors"],
                                   native.derived)
                        case["requests_seen"] = take_requests(server)
                        cases.append(case)
                        coverage.add((mode, channel))
                        same_context.append(id(context) == context_id)
                    finally:
                        native.finish()
                        server.shutdown()
                        server.server_close()
                        thread.join(timeout=5)
            context.close()
            context = None
        checks.add(
            "integration",
            "coverage.all_modes_and_channels",
            coverage == {
                (mode, channel)
                for mode in ("native", "package")
                for channel in ("a", "b")
            },
            sorted(f"{m}:{c}" for m, c in coverage),
        )
        return {
            "engine": engine,
            "cases": cases,
            "same_context": all(same_context) and bool(same_context),
            "coverage": sorted(f"{m}:{c}" for m, c in coverage),
        }
    finally:
        if context is not None:
            try:
                context.close()
            except Exception:
                pass


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--browser-only", action="store_true",
                        help="run browser-side handoff self-tests without w6-view")
    parser.add_argument("--binary", type=Path, default=DEFAULT_BINARY)
    parser.add_argument("--executable", help="specific Chromium executable")
    parser.add_argument("--modes", default="native,package")
    parser.add_argument("--channels", default="a,b")
    parser.add_argument("--profile-dir", type=Path,
                        help="persistent Chromium profile directory (default: temp)")
    parser.add_argument("--confirm-handoff", action="store_true",
                        help="explicit confirmation required for real Rust handoff")
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()

    if not args.browser_only and not args.confirm_handoff:
        print(
            "error: real Rust handoff requires --confirm-handoff (explicit "
            "confirmation). Use --browser-only to test the browser side now.",
            file=sys.stderr,
        )
        return 2

    binary = args.binary.expanduser().resolve()
    if not args.browser_only:
        if not binary.exists():
            print(
                f"error: native view binary not found: {binary}\n"
                "This tool does not wait for the sibling build; use "
                "--browser-only now or run integration after it exists.",
                file=sys.stderr,
            )
            return 2
        if not os.access(binary, os.X_OK):
            print(f"error: native view is not executable: {binary}", file=sys.stderr)
            return 2

    checks = Checks()
    temp_profile = None
    profile_dir = args.profile_dir
    if profile_dir is None:
        temp_profile = tempfile.TemporaryDirectory(prefix="w6-handoff-profile-")
        profile_dir_value = temp_profile.name
    else:
        profile_dir = profile_dir.expanduser().resolve()
        profile_dir.mkdir(parents=True, exist_ok=True)
        profile_dir_value = str(profile_dir)
    try:
        if args.browser_only:
            suite = run_browser_only(args, checks, profile_dir_value)
        else:
            suite = run_integration(args, checks, profile_dir_value)
    except Exception as exc:
        checks.add("suite", "completed", False, f"{type(exc).__name__}: {exc}")
        suite = {"engine": None, "cases": [], "same_context": False}
    finally:
        if temp_profile is not None:
            temp_profile.cleanup()

    if "cases" not in suite:
        suite["cases"] = []
    checks.add(
        "profile",
        "same_persistent_profile_reused",
        suite.get("same_context") is True,
        {"same_context": suite.get("same_context")},
    )
    # Browser-side shape check: no raw content/header keys in the report.
    report = {
        "generated_at": datetime.now(timezone.utc).isoformat(),
        "browser_only": bool(args.browser_only),
        "binary": None if args.browser_only else str(binary),
        "confirmation_flag": bool(args.confirm_handoff),
        "browser": {
            "engine": suite.get("engine"),
            "profile_persistent": True,
        },
        "profile": {
            "same_context_across_cases": suite.get("same_context"),
            "persistent": True,
            "fresh_page_per_handoff": True,
        },
        "coverage": suite.get("coverage"),
        "cases": suite.get("cases", []),
        "checks": checks.items,
        "missing_observables": checks.missing,
        "passed": checks.passed,
    }
    forbidden = scan_forbidden_keys(report)
    checks.add(
        "report",
        "no_raw_content_or_headers_stored",
        not forbidden,
        forbidden or None,
    )
    report["checks"] = checks.items
    report["passed"] = checks.passed
    text = json.dumps(report, indent=2, ensure_ascii=False)
    raw_hits = scan_forbidden_values(text)
    checks.add(
        "report",
        "no_raw_fixture_content_or_header_values_stored",
        not raw_hits,
        raw_hits or None,
    )
    report["checks"] = checks.items
    report["passed"] = checks.passed
    text = json.dumps(report, indent=2, ensure_ascii=False)
    if args.output:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(text + "\n", encoding="utf-8")
    print(text)
    failures = [item for item in checks.items if not item["ok"]]
    print(
        f"handoff: passed={checks.passed} checks={len(checks.items)} "
        f"failures={len(failures)} cases={len(report['cases'])} "
        f"browser_only={args.browser_only}",
        file=sys.stderr,
    )
    for item in failures[:20]:
        print(
            f"  FAIL {item['case']}/{item['name']}: "
            f"{item.get('detail')!r}",
            file=sys.stderr,
        )
    return 0 if checks.passed else 1


if __name__ == "__main__":
    raise SystemExit(main())
