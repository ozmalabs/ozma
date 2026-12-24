#!/usr/bin/env python3
"""W6 integration parity ledger: real Chromium site vs two native GTK views.

The browser side uses unmodified ``../../fixture.py`` and ``../../verify.py``
(EXPECTED snapshots and PATHS). The native side drives the agreed JSONL
protocol of ``../view/target/release/w6-view`` and observes the GTK window
independently through AT-SPI under ``dbus-run-session`` + Xvfb.
"""

from __future__ import annotations

import argparse
import copy
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from datetime import datetime, timezone
from pathlib import Path
from threading import Thread

HERE = Path(__file__).resolve().parent
W6 = HERE.parent
INTENT = W6.parent
sys.path.insert(0, str(INTENT))

import fixture  # noqa: E402
import verify  # noqa: E402

PATHS = list(verify.PATHS)
EXPECTED = copy.deepcopy(verify.EXPECTED)
COMPONENTS = fixture.COMPONENTS
DEFAULT_BINARY = W6 / "view" / "target" / "release" / "w6-view"

STATUSES = {
    "open": "Channel a — loaded 2 messages.",
    "older": "Channel a — 4 messages loaded.",
    "events": "Channel a — applied 3 events, sequence 3.",
    "b": "Channel b — loaded 2 messages.",
    "return": "Channel a — 4 messages, sequence 3.",
    # Native lifecycle text used for independent AT-SPI polling.
    "restore": "Channel a — loaded 2 messages.",
    "restored_a": "Channel a — 2 messages, sequence 0.",
    "handoff": "Handed off to the full site. Native view is inactive.",
    "disable": "Native view disabled — handed off to the full site.",
}
STEPS = [
    {"name": "open", "gesture": None, "action": "a", "index": 0},
    {"name": "older", "gesture": "older", "action": "older", "index": 1},
    {"name": "events", "gesture": "events", "action": "events", "index": 2},
    {"name": "b", "gesture": "b", "action": "b", "index": 3},
    {"name": "return", "gesture": "a", "action": "a", "index": 4},
]
# Native GTK view adds lifecycle controls around the same web action buttons.
WEB_BUTTON_NAMES = ["Channel a", "Channel b", "Apply events", "Load older"]
SHELL_BUTTON_NAMES = [
    "Open full site",
    "Disable native view",
    "Restore native view",
    "Quit",
]
# Request phases in the order the probe drives them. Handoff clears content;
# restore revalidates the previously loaded channel from the server (fresh
# latest snapshot), and only restored_a is then a cache hit.
EXPECTED_PHASE_PATHS = {
    "open": ["/history?channel=a"],
    "older": ["/history?channel=a&cursor=older"],
    "events": ["/events?channel=a&after=0"],
    "b": ["/history?channel=b"],
    "return": [],
    "handoff": [],
    "restore": ["/history?channel=a"],
    "restored_b": ["/history?channel=b"],
    "restored_a": [],
    "disable": [],
    "denied_a": [],
    "denied_older": [],
    "denied_events": [],
    "denied_b": [],
    "quit": [],
}
REPLY_KEYS = {"ok", "snapshot", "focus", "anchor", "handoff", "error"}
BROWSER_LIMITS = [
    "sequence number and next cursor are not rendered in the W6 DOM or CDP AX tree; they are compared through verify.EXPECTED and server responses",
    "tenant is not rendered in the W6 UI; it is compared through verify.EXPECTED and server responses",
    "the browser listitem AX nodes have empty accessible names; their text is reconstructed from child StaticText nodes",
]


def norm_text(value):
    text = re.sub(r"\s+", " ", str(value or "")).strip()
    return re.sub(r"\s*:\s*", ":", text)


def norm_focus(value):
    if value is None:
        return None
    text = str(value).strip().lower()
    if text in ("", "body", "none", "null", "window", "root", "default"):
        return "body"
    text = text.removeprefix("button:").removeprefix("button#").removeprefix("#")
    aliases = {
        "channel a": "a",
        "channel b": "b",
        "apply events": "events",
        "load older": "older",
        "messages": "rows",
        "list": "rows",
    }
    return aliases.get(text, text)


def filter_requests(requests):
    return [
        path
        for path in requests
        if path not in ("/", "/favicon.ico") and path not in COMPONENTS
    ]


def take_requests(server):
    with server._requests_lock:
        return list(server.requests)


def clear_requests(server):
    with server._requests_lock:
        server.requests.clear()


# ---------------------------------------------------------------------------
# Browser observations (real fixture + verify workflow, CDP Accessibility)


def ax_boolean(value):
    if value is True or value == "true":
        return True
    if value is False or value == "false":
        return False
    return None


def ax_descendant_text(node, by_id):
    name = (node.get("name") or {}).get("value")
    if name:
        return name
    if node.get("role", {}).get("value") == "StaticText":
        return ""
    parts = []

    def collect(node_id):
        child = by_id.get(node_id)
        if child is None:
            return
        role = (child.get("role") or {}).get("value")
        if role == "StaticText":
            child_name = (child.get("name") or {}).get("value")
            if child_name:
                parts.append(child_name)
            return
        for grandchild_id in child.get("childIds", []):
            collect(grandchild_id)

    for child_id in node.get("childIds", []):
        collect(child_id)
    return "".join(parts)


def project_browser_ax(tree):
    nodes = tree.get("nodes", [])
    by_id = {node["nodeId"]: node for node in nodes}
    buttons = []
    headings = []
    statuses = []
    lists = []
    listitems = []
    landmarks = []
    focused = []
    roles = []
    for node in nodes:
        if node.get("ignored"):
            continue
        role = (node.get("role") or {}).get("value")
        name = (node.get("name") or {}).get("value") or ""
        props = {
            prop["name"]: prop.get("value", {}).get("value")
            for prop in node.get("properties", [])
        }
        roles.append(role)
        if ax_boolean(props.get("focused")):
            focused.append({"role": role, "name": norm_text(name)})
        if role == "button":
            buttons.append(
                {
                    "role": "button",
                    "name": norm_text(name),
                    "pressed": ax_boolean(props.get("pressed")),
                    "disabled": bool(ax_boolean(props.get("disabled"))),
                    "focused": bool(ax_boolean(props.get("focused"))),
                }
            )
        elif role == "heading":
            headings.append(norm_text(name))
        elif role == "status":
            statuses.append(
                {
                    "text": norm_text(ax_descendant_text(node, by_id)),
                    "live": props.get("live"),
                    "atomic": ax_boolean(props.get("atomic")),
                }
            )
        elif role == "list":
            lists.append(
                {
                    "name": norm_text(name),
                    "focused": bool(ax_boolean(props.get("focused"))),
                }
            )
        elif role == "listitem":
            listitems.append(norm_text(ax_descendant_text(node, by_id)))
        elif role in ("navigation", "main"):
            landmarks.append({"role": role, "name": norm_text(name)})
    return {
        "roles": roles,
        "buttons": buttons,
        "headings": headings,
        "statuses": statuses,
        "lists": lists,
        "listitems": listitems,
        "landmarks": landmarks,
        "focused": focused,
    }


def browser_capture(page, cdp):
    focus = page.evaluate(
        "() => { const el = document.activeElement; return el ? (el.id || el.tagName.toLowerCase()) : 'body'; }"
    )
    selection = page.locator("button[aria-pressed=true]").get_attribute("id")
    anchor = page.evaluate(
        """() => {
            const list = document.querySelector('#rows');
            const top = list.scrollTop;
            let id = null, offset = null;
            for (const el of list.children) {
                if (el.offsetTop + el.offsetHeight > top) {
                    id = +el.dataset.id;
                    offset = el.offsetTop - top;
                    break;
                }
            }
            return {anchor: id, offset, scroll_top: top,
                    scroll_height: list.scrollHeight, client_height: list.clientHeight};
        }"""
    )
    dom_rows = page.locator("#rows > [data-id]").evaluate_all(
        """nodes => nodes.map(r => ({
            id: +r.dataset.id, revision: +r.dataset.revision,
            author: r.querySelector('.author').textContent,
            text: r.querySelector('.text').textContent
        }))"""
    )
    status_text = page.locator("#status").text_content()
    ax_tree = cdp.send("Accessibility.getFullAXTree")
    return {
        "focus": focus,
        "selection": selection,
        "anchor": anchor,
        "rows": dom_rows,
        "status": status_text,
        "ax": project_browser_ax(ax_tree),
    }


def default_chromium():
    """Prefer the newest complete cached Playwright Chromium build.

    The older local chromium-1208 full executable intermittently closes during
    the W6 workflow (also noted in ../README.md). If no complete cached build
    is found, return None so Playwright chooses its bundled browser.
    """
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


def observe_browser(executable):
    requested_executable = executable
    if executable is None:
        executable = default_chromium()
    report = {
        "engine": None,
        "executable": executable,
        "requested_executable": requested_executable,
        "states": {},
        "requests": [],
        "handoff": None,
        "errors": [],
    }
    server = fixture.make_server()
    thread = Thread(target=server.serve_forever, args=(0.02,), daemon=True)
    thread.start()
    origin_port = server.server_port
    origin = f"http://127.0.0.1:{origin_port}"
    try:
        from playwright.sync_api import sync_playwright

        with sync_playwright() as pw:
            launch = {"headless": True}
            if executable:
                launch["executable_path"] = executable
            browser = pw.chromium.launch(**launch)
            report["engine"] = browser.version
            try:
                page = browser.new_page(service_workers="block")
                page.route(
                    "**/*",
                    lambda route: route.continue_()
                    if route.request.url.startswith(origin + "/")
                    else route.abort(),
                )
                cdp = page.context.new_cdp_session(page)
                cdp.send("Accessibility.enable")
                page.goto(origin)
                page.add_style_tag(
                    content="#rows {max-height: 55px; overflow-anchor: none}"
                )

                consumed = 0
                for index, step in enumerate(STEPS):
                    name = step["name"]
                    expected = EXPECTED[step["index"]]
                    if step["gesture"] is not None:
                        button = page.locator("#" + step["gesture"])
                        button.focus()
                        button.press("Enter")
                    page.wait_for_function(
                        """want => {
                            const nodes = [...document.querySelectorAll('#rows > [data-id]')];
                            const rowsOk = nodes.length === want.rows.length && nodes.every((n, i) =>
                                +n.dataset.id === want.rows[i].id &&
                                +n.dataset.revision === want.rows[i].revision &&
                                n.querySelector('.author').textContent.trim() === want.rows[i].author &&
                                n.querySelector('.text').textContent.trim() === want.rows[i].text);
                            const pressed = document.querySelector('button[aria-pressed=true]');
                            return rowsOk && pressed && pressed.id === want.channel &&
                                document.querySelector('#status').textContent === want.status;
                        }""",
                        arg={
                            "rows": expected["rows"],
                            "channel": expected["channel"],
                            "status": STATUSES[name],
                        },
                        timeout=5000,
                    )
                    capture = browser_capture(page, cdp)
                    requests_now = filter_requests(take_requests(server))
                    capture["requests_added"] = requests_now[consumed:]
                    consumed = len(requests_now)
                    report["states"][name] = capture

                requests_before_handoff = filter_requests(take_requests(server))
                report["requests"] = requests_before_handoff
                # Simulate browser handoff at the end of the confirmed workflow:
                # one fresh focused interaction must cause exactly one request
                # and no replay of any earlier action.
                before = report["states"]["return"]
                page.locator("#events").focus()
                page.locator("#events").press("Enter")
                page.wait_for_function(
                    "() => document.querySelector('#status').textContent === "
                    "'Channel a — applied 0 events, sequence 3.'",
                    timeout=5000,
                )
                after = browser_capture(page, cdp)
                requests_after = filter_requests(take_requests(server))
                report["handoff"] = {
                    "before_rows": before["rows"],
                    "after": after,
                    "requests_added": requests_after[len(requests_before_handoff):],
                    "requests_unchanged_before_interaction": (
                        requests_after[: len(requests_before_handoff)]
                        == requests_before_handoff
                    ),
                }
            finally:
                browser.close()
    except Exception as exc:
        report["errors"].append(f"{type(exc).__name__}: {exc}")
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=5)
    return report, EXPECTED


# ---------------------------------------------------------------------------
# Native process + independent AT-SPI helper


class PhaseFixtureHandler(fixture.FixtureHandler):
    def do_GET(self):  # noqa: N802 - stdlib signature
        phase = None
        phase_file = getattr(self.server, "phase_file", None)
        if phase_file is not None:
            try:
                phase = Path(phase_file).read_text(encoding="utf-8").strip() or None
            except OSError:
                phase = None
        with self.server._requests_lock:
            self.server.phase_requests.append((phase, self.path))
        super().do_GET()


def make_phase_server(phase_file):
    server = fixture.FixtureServer(("127.0.0.1", 0), PhaseFixtureHandler)
    server.phase_file = phase_file
    server.phase_requests = []
    return server


def observe_native(binary, mode, port, expected_path, tmpdir, timeout=70,
                   phase_file=None):
    out_path = Path(tmpdir) / f"atspi-{mode}.json"
    command = [
        "dbus-run-session",
        "--",
        "xvfb-run",
        "-a",
        "/usr/bin/python3",
        str(HERE / "native_probe.py"),
        "--binary",
        str(binary),
        "--mode",
        mode,
        "--port",
        str(port),
        "--expected",
        str(expected_path),
        "--out",
        str(out_path),
    ]
    if phase_file is not None:
        command.extend(["--phase-file", str(phase_file)])
    try:
        result = subprocess.run(
            command, capture_output=True, text=True, timeout=timeout
        )
        proc_rc = result.returncode
        stderr = result.stderr
    except subprocess.TimeoutExpired as exc:
        proc_rc = None
        stderr = (
            f"native_probe timeout after {timeout}s: "
            f"{(exc.stderr or '')[-1000:]}"
        )
        result = None
    if out_path.exists():
        report = json.loads(out_path.read_text(encoding="utf-8"))
    else:
        report = {
            "mode": mode,
            "binary": str(binary),
            "replies": {},
            "atspi": {"available": False, "states": {}, "error": "no probe output"},
            "errors": [
                f"native_probe wrote no result (rc={proc_rc}): {stderr[-1500:]}"
            ],
        }
    report["probe_returncode"] = proc_rc
    report["probe_stderr_tail"] = "\n".join(stderr.splitlines()[-12:])
    return report


# ---------------------------------------------------------------------------
# Ledger comparisons


class Ledger:
    def __init__(self):
        self.checks = []
        self.missing = []
        self._missing_keys = set()

    def check(self, name, ok, detail=None):
        entry = {"name": name, "ok": bool(ok)}
        if detail is not None:
            entry["detail"] = detail
        self.checks.append(entry)

    def missing_observable(self, where, observable, detail=None):
        key = (where, observable)
        if key in self._missing_keys:
            return
        self._missing_keys.add(key)
        entry = {"where": where, "observable": observable}
        if detail is not None:
            entry["detail"] = detail
        self.missing.append(entry)

    def equal(self, name, actual, expected, label=None):
        ok = actual == expected
        detail = None
        if not ok:
            detail = {
                "actual": actual if label is None else {label: actual},
                "expected": expected if label is None else {label: expected},
            }
        self.check(name, ok, detail)
        return ok

    @property
    def passed(self):
        return all(entry["ok"] for entry in self.checks)


def expected_browser_buttons(index, snapshot):
    channel = snapshot["channel"]
    older_disabled = snapshot["next"] is None
    return [
        {
            "role": "button",
            "name": "Channel a",
            "pressed": channel == "a",
            "disabled": False,
            "focused": None,
        },
        {
            "role": "button",
            "name": "Channel b",
            "pressed": channel == "b",
            "disabled": False,
            "focused": None,
        },
        {
            "role": "button",
            "name": "Apply events",
            "pressed": None,
            "disabled": False,
            "focused": None,
        },
        {
            "role": "button",
            "name": "Load older",
            "pressed": None,
            "disabled": older_disabled,
            "focused": None,
        },
    ]


def check_reply_shape(ledger, prefix, reply, allow_snapshot=True):
    if not isinstance(reply, dict):
        ledger.check(f"{prefix}.shape", False, f"reply is not an object: {reply!r}")
        return False
    keys_ok = set(reply) == REPLY_KEYS
    ledger.check(
        f"{prefix}.keys",
        keys_ok,
        None if keys_ok else {"actual": sorted(reply), "expected": sorted(REPLY_KEYS)},
    )
    types_ok = (
        isinstance(reply.get("ok"), bool)
        and (reply.get("snapshot") is None or isinstance(reply.get("snapshot"), dict))
        and isinstance(reply.get("focus"), str)
        and (
            reply.get("anchor") is None
            or (
                isinstance(reply.get("anchor"), int)
                and not isinstance(reply.get("anchor"), bool)
            )
        )
        and isinstance(reply.get("handoff"), bool)
        and (reply.get("error") is None or isinstance(reply.get("error"), str))
    )
    ledger.check(
        f"{prefix}.types",
        types_ok,
        None if types_ok else reply,
    )
    if not allow_snapshot and reply.get("snapshot") is not None:
        ledger.check(f"{prefix}.snapshot_absent", False, reply.get("snapshot"))
    return keys_ok and types_ok


def compare_browser(ledger, browser):
    ledger.check(
        "browser.workflow_completed",
        not browser.get("errors"),
        browser.get("errors"),
    )
    ledger.check("browser.engine", bool(browser.get("engine")), browser.get("engine"))
    ledger.equal("browser.requests", browser.get("requests"), PATHS)
    states = browser.get("states", {})
    ledger.check(
        "browser.states_complete",
        set(states) == {step["name"] for step in STEPS},
        sorted(states),
    )
    for step in STEPS:
        name = step["name"]
        snapshot = EXPECTED[step["index"]]
        state = states.get(name)
        if state is None:
            ledger.check(f"browser.{name}.present", False)
            continue
        ledger.equal(f"browser.{name}.rows", state["rows"], snapshot["rows"])
        ledger.equal(
            f"browser.{name}.selection", state["selection"], snapshot["channel"]
        )
        ledger.equal(f"browser.{name}.status", state["status"], STATUSES[name])
        ledger.check(
            f"browser.{name}.focus",
            isinstance(state["focus"], str) and bool(state["focus"]),
            state["focus"],
        )
        anchor = state["anchor"]
        ledger.equal(f"browser.{name}.anchor.id", anchor["anchor"], 3)
        ledger.check(
            f"browser.{name}.anchor.offset",
            anchor["offset"] is not None and abs(anchor["offset"]) <= 1,
            anchor,
        )
        ax = state["ax"]
        expected_controls = expected_browser_buttons(step["index"], snapshot)
        actual_controls = [
            {
                "role": button["role"],
                "name": button["name"],
                "pressed": button["pressed"],
                "disabled": button["disabled"],
                "focused": None,
            }
            for button in ax["buttons"]
        ]
        ledger.equal(
            f"browser.{name}.ax.buttons", actual_controls, expected_controls
        )
        ledger.equal(
            f"browser.{name}.ax.headings", ax["headings"], ["Demo channels"]
        )
        ledger.equal(
            f"browser.{name}.ax.landmarks",
            ax["landmarks"],
            [
                {"role": "navigation", "name": "Channels and actions"},
                {"role": "main", "name": "Channel history"},
            ],
        )
        ledger.equal(f"browser.{name}.ax.lists", [l["name"] for l in ax["lists"]], ["Messages"])
        ledger.equal(f"browser.{name}.ax.listitems", ax["listitems"], [norm_text(f"{row['author']}: {row['text']}") for row in snapshot["rows"]])
        ledger.equal(
            f"browser.{name}.ax.status",
            [entry["text"] for entry in ax["statuses"]],
            [norm_text(STATUSES[name])],
        )
        live = [entry.get("live") for entry in ax["statuses"]]
        ledger.equal(f"browser.{name}.ax.status_live", live, ["polite"])
        ledger.check(
            f"browser.{name}.ax.focused",
            isinstance(ax["focused"], list) and len(ax["focused"]) >= 1,
            ax["focused"],
        )
    handoff = browser.get("handoff")
    if not isinstance(handoff, dict):
        ledger.check("browser.handoff.present", False, handoff)
        return
    after = handoff["after"]
    ledger.check(
        "browser.handoff.requests_unchanged_before_interaction",
        handoff["requests_unchanged_before_interaction"],
    )
    ledger.equal(
        "browser.handoff.single_fresh_request",
        handoff["requests_added"],
        ["/events?channel=a&after=3"],
    )
    ledger.equal("browser.handoff.rows_unchanged", after["rows"], handoff["before_rows"])
    ledger.equal("browser.handoff.selection", after["selection"], "a")
    ledger.equal(
        "browser.handoff.status",
        after["status"],
        "Channel a — applied 0 events, sequence 3.",
    )
    ledger.equal("browser.handoff.anchor.id", after["anchor"]["anchor"], 3)
    ledger.check(
        "browser.handoff.anchor.offset",
        after["anchor"]["offset"] is not None
        and abs(after["anchor"]["offset"]) <= 1,
        after["anchor"],
    )
    ledger.equal(
        "browser.handoff.ax.listitems",
        after["ax"]["listitems"],
        [
            norm_text(f"{row['author']}: {row['text']}")
            for row in handoff["before_rows"]
        ],
    )


def compare_native(ledger, mode, result, browser):
    prefix = f"native.{mode}"
    errors = result.get("errors", [])
    ledger.check(f"{prefix}.probe_errors", not errors, errors)
    ledger.check(
        f"{prefix}.no_stdout_greeting",
        result.get("greeting_checked") is True
        and result.get("early_stdout") is None,
        {
            "greeting_checked": result.get("greeting_checked"),
            "early_stdout": result.get("early_stdout"),
        },
    )
    phase_requests = result.get("phase_requests", [])
    observed_phases = {}
    for phase, path in phase_requests:
        observed_phases.setdefault(phase, []).append(path)
    expected_total_paths = [
        path
        for paths in EXPECTED_PHASE_PATHS.values()
        for path in paths
    ]
    ledger.equal(f"{prefix}.requests", result.get("requests"), expected_total_paths)
    ledger.equal(
        f"{prefix}.requests.phase_sequence",
        phase_requests,
        [
            (phase, path)
            for phase, paths in EXPECTED_PHASE_PATHS.items()
            for path in paths
        ],
    )
    for phase, expected_paths in EXPECTED_PHASE_PATHS.items():
        ledger.equal(
            f"{prefix}.requests.phase.{phase}",
            observed_phases.get(phase, []),
            expected_paths,
        )
    replies = result.get("replies", {})
    required_replies = [
        "open",
        "older",
        "events",
        "b",
        "return",
        "handoff",
        "restore",
        "restored_b",
        "restored_a",
        "disable",
        "denied_a",
        "denied_older",
        "denied_events",
        "denied_b",
        "quit",
    ]
    missing_replies = [name for name in required_replies if name not in replies]
    ledger.check(
        f"{prefix}.replies_complete", not missing_replies, missing_replies
    )
    for name in required_replies:
        if name in replies:
            check_reply_shape(ledger, f"{prefix}.reply.{name}", replies[name])

    browser_states = browser.get("states", {})
    for step in STEPS:
        name = step["name"]
        reply = replies.get(name)
        if not isinstance(reply, dict):
            continue
        snapshot = EXPECTED[step["index"]]
        ledger.equal(f"{prefix}.{name}.ok", reply.get("ok"), True)
        ledger.equal(f"{prefix}.{name}.error", reply.get("error"), None)
        ledger.equal(f"{prefix}.{name}.handoff", reply.get("handoff"), False)
        ledger.equal(f"{prefix}.{name}.snapshot", reply.get("snapshot"), snapshot)
        ledger.check(
            f"{prefix}.{name}.focus_type",
            isinstance(reply.get("focus"), str) and bool(reply.get("focus")),
            reply.get("focus"),
        )
        b_state = browser_states.get(name)
        if b_state is not None:
            ledger.equal(
                f"{prefix}.{name}.anchor_vs_browser",
                reply.get("anchor"),
                b_state["anchor"]["anchor"],
            )
            ledger.equal(
                f"{prefix}.{name}.selection_vs_browser",
                (reply.get("snapshot") or {}).get("channel"),
                b_state["selection"],
            )
            ledger.equal(
                f"{prefix}.{name}.focus_vs_browser",
                norm_focus(reply.get("focus")),
                norm_focus(b_state["focus"]),
                label="normalized_focus",
            )

    # Handoff clears the old snapshot and content. Restore after handoff
    # revalidates the previously loaded channel (fresh latest snapshot), so
    # restored_b fetches b because the cache was cleared, and restored_a is
    # then the cached fresh a snapshot rather than the obsolete edited state.
    handoff = replies.get("handoff")
    if isinstance(handoff, dict):
        ledger.equal(f"{prefix}.handoff.ok", handoff.get("ok"), True)
        ledger.equal(f"{prefix}.handoff.error", handoff.get("error"), None)
        ledger.equal(f"{prefix}.handoff.handoff", handoff.get("handoff"), True)
        ledger.equal(f"{prefix}.handoff.snapshot_cleared", handoff.get("snapshot"), None)
        ledger.equal(f"{prefix}.handoff.anchor_cleared", handoff.get("anchor"), None)
        ledger.equal(
            f"{prefix}.handoff.focus_restore", handoff.get("focus"),
            "Restore native view",
        )
    restore = replies.get("restore")
    if isinstance(restore, dict):
        ledger.equal(f"{prefix}.restore.ok", restore.get("ok"), True)
        ledger.equal(f"{prefix}.restore.error", restore.get("error"), None)
        ledger.equal(f"{prefix}.restore.handoff", restore.get("handoff"), False)
        ledger.equal(
            f"{prefix}.restore.snapshot_revalidated",
            restore.get("snapshot"),
            EXPECTED[0],
        )
    for name, index in (("restored_b", 3), ("restored_a", 0)):
        reply = replies.get(name)
        if isinstance(reply, dict):
            ledger.equal(f"{prefix}.{name}.ok", reply.get("ok"), True)
            ledger.equal(f"{prefix}.{name}.error", reply.get("error"), None)
            ledger.equal(f"{prefix}.{name}.handoff", reply.get("handoff"), False)
            ledger.equal(
                f"{prefix}.{name}.snapshot_after_restore",
                reply.get("snapshot"),
                EXPECTED[index],
            )

    # Disable clears pending/visible state and blocks later input.
    disable = replies.get("disable")
    if isinstance(disable, dict):
        ledger.equal(f"{prefix}.disable.ok", disable.get("ok"), True)
        ledger.equal(f"{prefix}.disable.handoff", disable.get("handoff"), True)
        ledger.equal(f"{prefix}.disable.snapshot_cleared", disable.get("snapshot"), None)
        ledger.equal(f"{prefix}.disable.anchor_cleared", disable.get("anchor"), None)
        ledger.equal(
            f"{prefix}.disable.focus_restore", disable.get("focus"),
            "Restore native view",
        )
        ledger.check(
            f"{prefix}.disable.error_null",
            disable.get("error") is None,
            disable.get("error"),
        )
    for name in ("denied_a", "denied_older", "denied_events", "denied_b"):
        reply = replies.get(name)
        if not isinstance(reply, dict):
            continue
        ledger.equal(f"{prefix}.{name}.denied", reply.get("ok"), False)
        ledger.equal(f"{prefix}.{name}.snapshot_none", reply.get("snapshot"), None)
        ledger.equal(f"{prefix}.{name}.handoff", reply.get("handoff"), True)
        ledger.check(
            f"{prefix}.{name}.error_present",
            isinstance(reply.get("error"), str) and bool(reply.get("error")),
            reply.get("error"),
        )
    post_disable_phases = {
        phase: observed_phases.get(phase, [])
        for phase in ("disable", "denied_a", "denied_older", "denied_events", "denied_b")
    }
    ledger.check(
        f"{prefix}.no_input_replay_after_disable",
        all(not paths for paths in post_disable_phases.values()),
        post_disable_phases,
    )
    ledger.equal(f"{prefix}.quit_returncode", result.get("returncode"), 0)
    ledger.check(
        f"{prefix}.no_extra_stdout",
        result.get("extra_stdout") == [],
        result.get("extra_stdout"),
    )
    compare_native_atspi(ledger, mode, result, browser, replies)


def compare_native_atspi(ledger, mode, result, browser, replies):
    prefix = f"native.{mode}.atspi"
    atspi = result.get("atspi", {})
    available = bool(atspi.get("available"))
    ledger.check(
        f"{prefix}.available",
        available,
        None if available else atspi.get("error"),
    )
    if not available:
        ledger.missing_observable(
            f"native.{mode}", "AT-SPI accessibility tree", atspi.get("error")
        )
        return
    states = atspi.get("states", {})
    browser_states = browser.get("states", {})
    for step in STEPS:
        name = step["name"]
        sem = states.get(name)
        where = f"native.{mode}.{name}"
        if not sem:
            ledger.check(f"{prefix}.{name}.present", False, "no AT-SPI state")
            ledger.missing_observable(where, "AT-SPI state")
            continue
        b_ax = browser_states.get(name, {}).get("ax")
        if not b_ax:
            continue

        browser_buttons = [
            {
                "name": norm_text(button["name"]),
                "disabled": button["disabled"],
                "pressed": button["pressed"],
            }
            for button in b_ax["buttons"]
        ]
        native_all_buttons = [
            {
                "name": norm_text(button["name"]),
                "disabled": button["disabled"],
                "pressed": button["pressed"],
                "focused": button.get("focused"),
            }
            for button in sem.get("buttons", [])
        ]
        # Native lifecycle controls are deliberately separate from the four
        # web action buttons; compare each set on its own terms.
        web_names = {norm_text(name) for name in WEB_BUTTON_NAMES}
        shell_names = {norm_text(name) for name in SHELL_BUTTON_NAMES}
        native_buttons = [
            button for button in native_all_buttons if button["name"] in web_names
        ]
        shell_buttons = [
            button for button in native_all_buttons if button["name"] in shell_names
        ]
        unexpected_buttons = [
            button["name"]
            for button in native_all_buttons
            if button["name"] not in web_names and button["name"] not in shell_names
        ]
        ledger.equal(
            f"{prefix}.{name}.button_names",
            [button["name"] for button in native_buttons],
            [button["name"] for button in browser_buttons],
        )
        ledger.equal(
            f"{prefix}.{name}.shell_button_names",
            [button["name"] for button in shell_buttons],
            [norm_text(name) for name in SHELL_BUTTON_NAMES],
        )
        ledger.equal(
            f"{prefix}.{name}.unexpected_buttons",
            unexpected_buttons,
            [],
        )
        ledger.equal(
            f"{prefix}.{name}.button_disabled",
            {button["name"]: button["disabled"] for button in native_buttons},
            {button["name"]: button["disabled"] for button in browser_buttons},
        )
        channel_names = ("Channel a", "Channel b")
        native_pressed = {
            button["name"]: button["pressed"]
            for button in native_buttons
            if button["name"] in channel_names
        }
        browser_pressed = {
            button["name"]: button["pressed"]
            for button in browser_buttons
            if button["name"] in channel_names
        }
        if any(value is None for value in native_pressed.values()):
            ledger.missing_observable(
                where,
                "AT-SPI pressed/checked state for channel toggle buttons",
                native_pressed,
            )
        else:
            ledger.equal(
                f"{prefix}.{name}.button_pressed", native_pressed, browser_pressed
            )

        native_texts = set(sem.get("texts", []))
        native_headings = set(sem.get("headings", []))
        browser_heading_names = [norm_text(value) for value in b_ax["headings"]]
        for heading in browser_heading_names:
            ledger.check(
                f"{prefix}.{name}.heading.{heading}",
                heading in native_headings or heading in native_texts,
                {
                    "native_headings": sorted(native_headings),
                    "native_texts": sorted(native_texts),
                },
            )
        if not any(
            role.lower() in ("heading",) for role in sem.get("roles", [])
        ) and "heading" not in sem.get("roles", []):
            ledger.missing_observable(
                where, "AT-SPI heading role (text is still compared)"
            )

        expected_status = norm_text(STATUSES[name])
        ledger.check(
            f"{prefix}.{name}.status_text",
            expected_status in native_texts,
            {
                "expected": expected_status,
                "native_texts": sorted(native_texts),
            },
        )
        roles_lower = {role.lower() for role in sem.get("roles", [])}
        if not roles_lower.intersection(
            {"status", "status bar", "notification", "alert"}
        ):
            ledger.missing_observable(
                where,
                "AT-SPI status/live-region role (browser has role=status aria-live=polite)",
            )
        ledger.missing_observable(
            where,
            "AT-SPI aria-live polite/atomic announcement metadata",
            "no direct AT-SPI equivalent is asserted by this ledger",
        )

        expected_items = [
            norm_text(item) for item in b_ax.get("listitems", [])
        ]
        native_items = [
            norm_text(item) for item in sem.get("listitems", [])
        ]
        if native_items:
            ledger.equal(
                f"{prefix}.{name}.listitems", native_items, expected_items
            )
        else:
            ledger.missing_observable(
                where,
                "AT-SPI list/listitem roles (row text is still compared from labels)",
            )
            for item in expected_items:
                ledger.check(
                    f"{prefix}.{name}.row_text.{item}",
                    item in native_texts,
                    {
                        "expected": item,
                        "native_texts": sorted(native_texts),
                    },
                )
        if not roles_lower.intersection({"list", "list box"}):
            ledger.missing_observable(
                where, "AT-SPI list role for the message container"
            )

        for landmark in b_ax.get("landmarks", []):
            landmark_name = norm_text(landmark["name"])
            present = landmark_name in native_texts
            if not present:
                ledger.missing_observable(
                    where,
                    f"AT-SPI landmark name {landmark_name!r} (browser role {landmark['role']})",
                )
            else:
                ledger.check(
                    f"{prefix}.{name}.landmark.{landmark['role']}",
                    present,
                )

        # Independent AT-SPI focus, when exposed. GTK may focus the Messages
        # list as well as a button; compare any focused control/list node.
        focused_nodes = sem.get("focused", [])
        reply = replies.get(name) if isinstance(replies, dict) else None
        reply_focus = norm_focus(reply.get("focus")) if isinstance(reply, dict) else None
        if not focused_nodes:
            ledger.missing_observable(
                where, "AT-SPI focused state on a control or window"
            )
        else:
            focused_controls = [
                node
                for node in focused_nodes
                if node.get("role", "").lower()
                in (
                    "push button",
                    "toggle button",
                    "button",
                    "list",
                    "list box",
                )
            ]
            if focused_controls:
                atspi_focus = norm_focus(focused_controls[0].get("name"))
                ledger.equal(
                    f"{prefix}.{name}.focused_node_vs_reply",
                    atspi_focus,
                    reply_focus,
                )
            elif reply_focus != "body":
                ledger.missing_observable(
                    where,
                    "AT-SPI focused control matching protocol focus",
                    {
                        "reply_focus": reply.get("focus") if isinstance(reply, dict) else None,
                        "atspi_focused": focused_nodes,
                    },
                )

    # Restore after handoff revalidates the previous channel a from the server;
    # its fresh latest snapshot matches the browser's open state (rows 3, 4).
    restore_sem = states.get("restore")
    if restore_sem:
        expected_items = [
            norm_text(item)
            for item in browser_states.get("open", {})
            .get("ax", {})
            .get("listitems", [])
        ]
        native_texts = set(restore_sem.get("texts", []))
        native_items = [
            norm_text(item) for item in restore_sem.get("listitems", [])
        ]
        if native_items:
            ledger.equal(
                f"{prefix}.restore.listitems", native_items, expected_items
            )
        else:
            for item in expected_items:
                ledger.check(
                    f"{prefix}.restore.row_text.{item}", item in native_texts
                )
        ledger.check(
            f"{prefix}.restore.status_text",
            norm_text(STATUSES["open"]) in native_texts,
            {
                "expected": norm_text(STATUSES["open"]),
                "native_texts": sorted(native_texts),
            },
        )
    else:
        ledger.missing_observable(
            f"native.{mode}.restore", "AT-SPI state after restore"
        )

    def split_sem_buttons(sem):
        all_buttons = [
            {
                "name": norm_text(button.get("name")),
                "disabled": bool(button.get("disabled")),
                "focused": bool(button.get("focused")),
            }
            for button in (sem or {}).get("buttons", [])
        ]
        web = [button for button in all_buttons if button["name"] in web_names]
        shell = [button for button in all_buttons if button["name"] in shell_names]
        return web, shell

    def check_lifecycle_state(label, sem, reply, expected_status):
        web, shell = split_sem_buttons(sem)
        ledger.check(
            f"{prefix}.{label}.controls_disabled",
            bool(web) and all(button["disabled"] for button in web),
            web,
        )
        restore_btn = next(
            (button for button in shell
             if button["name"] == norm_text("Restore native view")),
            None,
        )
        quit_btn = next(
            (button for button in shell if button["name"] == norm_text("Quit")),
            None,
        )
        ledger.check(
            f"{prefix}.{label}.restore_control_enabled_focused",
            restore_btn is not None
            and restore_btn["disabled"] is False
            and restore_btn["focused"] is True,
            restore_btn,
        )
        ledger.check(
            f"{prefix}.{label}.quit_control_enabled",
            quit_btn is not None and quit_btn["disabled"] is False,
            quit_btn,
        )
        texts = set((sem or {}).get("texts", []))
        ledger.check(
            f"{prefix}.{label}.status_text",
            norm_text(expected_status) in texts,
            {
                "expected": norm_text(expected_status),
                "native_texts": sorted(texts),
            },
        )
        focused = (sem or {}).get("focused", [])
        ledger.check(
            f"{prefix}.{label}.focused_restore",
            any(
                norm_text(node.get("name")) == norm_text("Restore native view")
                for node in focused
            ),
            focused,
        )
        ledger.check(
            f"{prefix}.{label}.rows_hidden",
            not (sem or {}).get("listitems"),
            (sem or {}).get("listitems"),
        )
        ledger.equal(
            f"{prefix}.{label}.reply_snapshot_cleared",
            (reply or {}).get("snapshot") if isinstance(reply, dict) else None,
            None,
        )

    handoff_sem = states.get("handoff")
    if handoff_sem:
        check_lifecycle_state(
            "handoff", handoff_sem, replies.get("handoff"), STATUSES["handoff"]
        )
    else:
        ledger.missing_observable(
            f"native.{mode}.handoff", "AT-SPI state after handoff"
        )
    disable_sem = states.get("disable")
    if disable_sem:
        check_lifecycle_state(
            "disable", disable_sem, replies.get("disable"), STATUSES["disable"]
        )
    else:
        ledger.missing_observable(
            f"native.{mode}.disable", "AT-SPI state after disable"
        )


def compare_modes(ledger, modes):
    if not all(mode in modes for mode in ("native", "package")):
        return
    left = modes["native"].get("replies", {})
    right = modes["package"].get("replies", {})
    ledger.equal("modes.protocol_replies_parity", left, right)
    left_sem = {
        name: value
        for name, value in modes["native"]
        .get("atspi", {})
        .get("states", {})
        .items()
        if value
    }
    right_sem = {
        name: value
        for name, value in modes["package"]
        .get("atspi", {})
        .get("states", {})
        .items()
        if value
    }
    if left_sem or right_sem:
        ledger.equal("modes.atspi_semantics_parity", left_sem, right_sem)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--binary", type=Path, default=DEFAULT_BINARY, help="w6-view binary"
    )
    parser.add_argument(
        "--executable",
        help="specific Chromium executable (default: Playwright's bundled Chromium)",
    )
    parser.add_argument(
        "--browser-only",
        action="store_true",
        help="run and check only the Chromium fixture side",
    )
    parser.add_argument(
        "--output", type=Path, help="also write the JSON ledger to this path"
    )
    args = parser.parse_args()

    binary = args.binary.expanduser().resolve()
    if not args.browser_only:
        if not binary.exists():
            print(
                f"error: native view binary not found: {binary}\n"
                "The ledger does not wait for or build the sibling w6-view; "
                "use --browser-only to test the browser side now.",
                file=sys.stderr,
            )
            return 2
        if not os.access(binary, os.X_OK):
            print(f"error: native view is not executable: {binary}", file=sys.stderr)
            return 2

    ledger = Ledger()
    browser, _ = observe_browser(args.executable)
    compare_browser(ledger, browser)

    native_reports = {}
    if not args.browser_only:
        with tempfile.TemporaryDirectory(prefix="w6-ledger-") as tmp:
            expected_path = Path(tmp) / "expected.json"
            expected_path.write_text(
                json.dumps(
                    {
                        "snapshots": EXPECTED,
                        "paths": PATHS,
                        "statuses": STATUSES,
                    }
                ),
                encoding="utf-8",
            )
            phase_path = Path(tmp) / "phase.txt"
            server = make_phase_server(phase_path)
            thread = Thread(target=server.serve_forever, args=(0.02,), daemon=True)
            thread.start()
            try:
                for mode in ("native", "package"):
                    clear_requests(server)
                    with server._requests_lock:
                        server.phase_requests.clear()
                    result = observe_native(
                        binary,
                        mode,
                        server.server_port,
                        expected_path,
                        tmp,
                        phase_file=phase_path,
                    )
                    result["requests"] = filter_requests(take_requests(server))
                    result["phase_requests"] = [
                        (phase, path)
                        for phase, path in server.phase_requests
                        if path not in ("/", "/favicon.ico")
                        and path not in COMPONENTS
                    ]
                    native_reports[mode] = result
                    compare_native(ledger, mode, result, browser)
            finally:
                server.shutdown()
                server.server_close()
                thread.join(timeout=5)
        compare_modes(ledger, native_reports)

    report = {
        "generated_at": datetime.now(timezone.utc).isoformat(),
        "browser_only": bool(args.browser_only),
        "binary": binary.name if binary else None,
        "paths": PATHS,
        "browser": {"engine": browser.get("engine")},
        "native_modes": list(native_reports),
        "missing_observables": ledger.missing,
        "browser_limits": BROWSER_LIMITS,
        # Keep raw text, AX trees and failure payloads out of saved evidence.
        "checks": [{"name": c["name"], "ok": c["ok"]} for c in ledger.checks],
        "passed": ledger.passed,
        "complete": ledger.passed and not ledger.missing,
    }
    text = json.dumps(report, indent=2, ensure_ascii=False)
    if args.output:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(text + "\n", encoding="utf-8")
    print(text)
    failures = [entry for entry in ledger.checks if not entry["ok"]]
    print(
        f"ledger: passed={ledger.passed} checks={len(ledger.checks)} "
        f"failures={len(failures)} missing_observables={len(ledger.missing)} "
        f"browser_only={args.browser_only}",
        file=sys.stderr,
    )
    for entry in failures[:25]:
        print(f"  FAIL {entry['name']}", file=sys.stderr)
    return 0 if ledger.passed else 1


if __name__ == "__main__":
    raise SystemExit(main())
