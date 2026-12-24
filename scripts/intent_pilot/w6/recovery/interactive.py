#!/usr/bin/env python3
"""E2 interactive-view qualification for w6-view under Xvfb.

This separate runner exercises the actual binary at
``../view/target/release/w6-view`` in both ``--mode native`` and
``--mode package`` against the recovery loopback E2 server.  It writes a
separate sanitized ``results/interactive-report.json``; the earlier browser/L0
``results/e2-report.json`` is never modified.
"""

from __future__ import annotations

import json
import os
from pathlib import Path
import queue
import shutil
import subprocess
import sys
import threading
import time
import traceback
from urllib.parse import urlsplit

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

from e2_common import (  # noqa: E402
    HERE as RECOVERY_HERE,
    MARKS,
    RUST_BINARY,
    RESULTS_DIR,
    digest_bytes,
    sanitize_json,
    sanitize_text,
    scan_artifacts,
    seed_markers_present,
)
from e2_server import Reply, RunningServer, start_server, stop_server  # noqa: E402

VIEW_BINARY = HERE.parent / "view" / "target" / "release" / "w6-view"
INTERACTIVE_REPORT = RESULTS_DIR / "interactive-report.json"
L0_REPORT = RESULTS_DIR / "e2-report.json"


class Xvfb:
    """Start a private Xvfb display and stop it on cleanup."""

    def __init__(self):
        self.process = None
        self.display = None
        self._counter = 0

    def __enter__(self):
        if shutil.which("Xvfb") is None:
            raise RuntimeError("Xvfb is not installed")
        pid = os.getpid()
        base = 200 + (pid % 600)
        for slot in range(200):
            number = 100 + ((base + slot * 37) % 800)
            lock = Path(f"/tmp/.X{number}-lock")
            sock = Path(f"/tmp/.X11-unix/X{number}")
            if lock.exists() or sock.exists():
                continue
            child = subprocess.Popen(
                ["Xvfb", f":{number}", "-screen", "0", "1024x768x24", "-nolisten", "tcp"],
                stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            deadline = time.monotonic() + 5
            while time.monotonic() < deadline:
                if sock.exists():
                    self.process = child
                    self.display = f":{number}"
                    return self
                if child.poll() is not None:
                    break
                time.sleep(0.02)
            try:
                child.kill()
                child.wait(timeout=2)
            except Exception:
                pass
        raise RuntimeError("could not start Xvfb")

    def __exit__(self, exc_type, exc, tb):
        if self.process is not None:
            try:
                self.process.kill()
                self.process.wait(timeout=3)
            except Exception:
                pass


class ViewSession:
    """Line-oriented stdin/stdout session for the real w6-view binary."""

    def __init__(self, display, mode, port):
        if not VIEW_BINARY.exists():
            raise RuntimeError(f"missing interactive view binary: {VIEW_BINARY}")
        env = os.environ.copy()
        env["DISPLAY"] = display
        env.setdefault("NO_AT_BRIDGE", "1")
        self.child = subprocess.Popen(
            [str(VIEW_BINARY), "--mode", mode, "--port", str(port)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            bufsize=1,
            env=env,
        )
        self.lines: queue.Queue = queue.Queue()
        self._stdout_thread = threading.Thread(target=self._read_stdout, daemon=True)
        self._stdout_thread.start()
        self._stderr_chunks: list[str] = []
        self._stderr_thread = threading.Thread(target=self._read_stderr, daemon=True)
        self._stderr_thread.start()

    def _read_stdout(self):
        try:
            for line in self.child.stdout:
                if line.endswith("\n"):
                    line = line[:-1]
                self.lines.put(line)
        except Exception:
            pass

    def _read_stderr(self):
        try:
            for line in self.child.stderr:
                if len(self._stderr_chunks) < 200:
                    self._stderr_chunks.append(line)
        except Exception:
            pass

    def send_raw(self, text: str):
        assert self.child.stdin is not None
        self.child.stdin.write(text)
        self.child.stdin.flush()

    def send(self, action: str):
        self.send_raw(json.dumps({"action": action}) + "\n")

    def recv(self, timeout=5.0):
        try:
            line = self.lines.get(timeout=timeout)
        except queue.Empty as error:
            raise TimeoutError("timed out waiting for w6-view reply") from error
        try:
            return json.loads(line)
        except json.JSONDecodeError as error:
            raise AssertionError(f"reply is not JSON: {line!r}") from error

    def expect_no_line(self, wait=0.2):
        try:
            line = self.lines.get(timeout=wait)
        except queue.Empty:
            return
        raise AssertionError(f"unexpected extra stdout line: {line!r}")

    def act(self, action: str, timeout=5.0):
        started = time.monotonic()
        self.send(action)
        reply = self.recv(timeout)
        return reply, round(time.monotonic() - started, 3)

    def wait_exit(self, timeout=5.0):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            status = self.child.poll()
            if status is not None:
                return status
            time.sleep(0.02)
        raise TimeoutError("w6-view did not exit")

    def close_quietly(self):
        try:
            if self.child.poll() is None:
                self.child.kill()
                self.child.wait(timeout=2)
        except Exception:
            pass
        for stream in (self.child.stdin, self.child.stdout, self.child.stderr):
            try:
                if stream is not None:
                    stream.close()
            except Exception:
                pass

    def stderr_text(self):
        try:
            self._stderr_thread.join(timeout=0.2)
        except Exception:
            pass
        return sanitize_text("".join(self._stderr_chunks[-40:]))


def wait_until(predicate, *, timeout=4.0, interval=0.01, message="condition"):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return
        time.sleep(interval)
    raise TimeoutError(f"timed out waiting for {message}")


class Report:
    def __init__(self):
        self.cases = []
        self.failures = []

    def add(self, mode, name, checks, observations=None):
        normalized = {str(key): bool(value) for key, value in checks.items()}
        passed = all(normalized.values())
        case = {
            "scope": "interactive_view_binary_under_xvfb",
            "evidence_kind": "actual_w6_view_binary_xvfb",
            "mode": mode,
            "case": name,
            "passed": passed,
            "checks": normalized,
            "observations": sanitize_json(observations or {}),
        }
        self.cases.append(case)
        if not passed:
            self.failures.append({
                "mode": mode,
                "case": name,
                "failed_checks": [key for key, value in normalized.items() if not value],
            })
        return case


def ids_of(reply):
    snapshot = reply.get("snapshot")
    if not isinstance(snapshot, dict):
        return []
    rows = snapshot.get("rows")
    if not isinstance(rows, list):
        return []
    return [row.get("id") for row in rows]


def texts_of(reply):
    snapshot = reply.get("snapshot")
    if not isinstance(snapshot, dict):
        return []
    rows = snapshot.get("rows")
    if not isinstance(rows, list):
        return []
    return [row.get("text") for row in rows]


def unique_ids(ids):
    return len(ids) == len(set(ids))


def history_payload(channel="a", *, next_cursor="older", rows=None, seq=0):
    if rows is None:
        rows = [
            {"id": 3, "revision": 1, "author": "Ada", "text": f"{channel}-3"},
            {"id": 4, "revision": 1, "author": "Ada", "text": f"{channel}-4"},
        ]
    return {
        "tenant": "demo", "channel": channel, "seq": seq,
        "rows": rows, "next": next_cursor,
    }


def older_payload(channel="a", *, next_cursor=None, rows=None, seq=0):
    if rows is None:
        rows = [
            {"id": 1, "revision": 1, "author": "Ada", "text": f"{channel}-1"},
            {"id": 2, "revision": 1, "author": "Ada", "text": f"{channel}-2"},
        ]
    return {
        "tenant": "demo", "channel": channel, "seq": seq,
        "rows": rows, "next": next_cursor,
    }


def events_payload(channel="a", *, events=None):
    if events is None:
        events = [
            {"seq": 1, "kind": "edit",
             "row": {"id": 3, "revision": 2, "author": "Ada", "text": f"{channel}-3-edited"}},
            {"seq": 2, "kind": "delete", "id": 4},
            {"seq": 3, "kind": "add",
             "row": {"id": 5, "revision": 1, "author": "Ada", "text": f"{channel}-5"}},
        ]
    return {"tenant": "demo", "channel": channel, "events": events}


def json_reply(payload, *, status=200, body=None, content_type="application/json; charset=utf-8",
               gate=None, label=None):
    raw = json.dumps(payload) if body is None else body
    return Reply(
        status=status,
        body=raw,
        content_type=content_type,
        gate=gate,
        label=label,
        gate_timeout=20,
    )


def target_list(server):
    return [record["target"] for record in server.log]


def run_case(report, xvfb, mode, name, body, *, view_binary_info=None):
    started = time.monotonic()
    try:
        result = body()
        checks = dict(result["checks"])
        checks["completed"] = True
        report.add(mode, name, checks, result.get("observations"))
    except Exception as error:
        report.add(
            mode,
            name,
            {"completed": False},
            {
                "error": f"{type(error).__name__}: {sanitize_text(str(error))}",
                "traceback": sanitize_text(traceback.format_exc()[-1800:]),
                "elapsed_s": round(time.monotonic() - started, 3),
            },
        )


def case_restore_handoff_subsequent(xvfb, mode):
    with RunningServer() as server:
        view = ViewSession(xvfb.display, mode, server.server_port)
        try:
            view.expect_no_line(0.15)
            startup_requests = target_list(server)
            r_a, _ = view.act("a")
            r_older, _ = view.act("older")
            r_events, _ = view.act("events")
            r_handoff, _ = view.act("handoff")
            r_refused, _ = view.act("a")
            after_handoff_no_request = target_list(server)
            r_restore, _ = view.act("restore")
            r_older2, _ = view.act("older")
            r_events2, _ = view.act("events")
            view.expect_no_line(0.15)
            requests = target_list(server)
            r_quit, _ = view.act("quit")
            exit_status = view.wait_exit()
            expected_requests = [
                "/history?channel=a",
                "/history?channel=a&cursor=older",
                "/events?channel=a&after=0",
                "/history?channel=a",
                "/history?channel=a&cursor=older",
                "/events?channel=a&after=0",
            ]
            return {
                "checks": {
                    "no_startup_request_or_greeting": startup_requests == [],
                    "initial_open": r_a["ok"] is True and ids_of(r_a) == [3, 4] and r_a["anchor"] == 3,
                    "initial_older_events": r_older["ok"] is True
                    and r_events["ok"] is True and ids_of(r_events) == [1, 2, 3, 5],
                    "handoff_hides_content_no_request": r_handoff["ok"] is True
                    and r_handoff["snapshot"] is None and r_handoff["handoff"] is True
                    and r_handoff["focus"] == "Restore native view",
                    "refused_while_handed_off_no_request": r_refused["ok"] is False
                    and r_refused["snapshot"] is None and r_refused["handoff"] is True,
                    "handoff_refusal_made_no_request": after_handoff_no_request == [
                        "/history?channel=a",
                        "/history?channel=a&cursor=older",
                        "/events?channel=a&after=0",
                    ],
                    "restore_revalidates_fresh_not_stale": r_restore["ok"] is True
                    and ids_of(r_restore) == [3, 4] and r_restore["snapshot"]["seq"] == 0
                    and r_restore["snapshot"]["next"] == "older" and r_restore["handoff"] is False,
                    "subsequent_older_after_restore": r_older2["ok"] is True
                    and ids_of(r_older2) == [1, 2, 3, 4] and unique_ids(ids_of(r_older2)),
                    "subsequent_events_after_restore": r_events2["ok"] is True
                    and ids_of(r_events2) == [1, 2, 3, 5] and r_events2["snapshot"]["seq"] == 3
                    and unique_ids(ids_of(r_events2)),
                    "exact_requests_no_retry": requests == expected_requests,
                    "no_extra_reply": True,  # expect_no_line above
                    "no_post": not [r for r in server.log if r["method"] != "GET"],
                    "clean_quit": r_quit["ok"] is True and exit_status == 0,
                },
                "observations": {
                    "requests": requests,
                    "focus": {
                        "open": r_a["focus"], "handoff": r_handoff["focus"],
                        "refused": r_refused["focus"], "restore": r_restore["focus"],
                    },
                    "restore_ids": ids_of(r_restore),
                    "after_restore_ids": ids_of(r_events2),
                    "error": sanitize_text(str(r_quit.get("error"))),
                },
            }
        finally:
            view.close_quietly()


def case_disable_restore_subsequent(xvfb, mode):
    with RunningServer() as server:
        view = ViewSession(xvfb.display, mode, server.server_port)
        try:
            view.expect_no_line(0.15)
            r_a, _ = view.act("a")
            r_disable, _ = view.act("disable")
            r_refused, _ = view.act("a")
            r_restore, _ = view.act("restore")
            r_fresh, _ = view.act("a")
            r_b, _ = view.act("b")
            r_cached, _ = view.act("a")
            view.expect_no_line(0.15)
            requests = target_list(server)
            r_quit, _ = view.act("quit")
            exit_status = view.wait_exit()
            return {
                "checks": {
                    "initial_open": r_a["ok"] is True and ids_of(r_a) == [3, 4],
                    "disable_clears_without_request": r_disable["ok"] is True
                    and r_disable["snapshot"] is None and r_disable["handoff"] is True
                    and r_disable["focus"] == "Restore native view",
                    "refused_while_disabled_no_request": r_refused["ok"] is False
                    and r_refused["snapshot"] is None and r_refused["handoff"] is True,
                    "restore_from_disable_empty_shell": r_restore["ok"] is True
                    and r_restore["snapshot"] is None and r_restore["handoff"] is False
                    and r_restore["focus"] == "Channel a",
                    "fresh_read_after_restore": r_fresh["ok"] is True
                    and ids_of(r_fresh) == [3, 4] and r_fresh["snapshot"]["channel"] == "a",
                    "subsequent_channel_b": r_b["ok"] is True and ids_of(r_b) == [3, 4]
                    and texts_of(r_b) == ["b-3", "b-4"],
                    "cached_return_no_request": r_cached["ok"] is True
                    and texts_of(r_cached) == ["a-3", "a-4"]
                    and r_cached["focus"] == "Channel a",
                    "no_stale_rows_or_duplicates": unique_ids(ids_of(r_fresh))
                    and unique_ids(ids_of(r_b)) and unique_ids(ids_of(r_cached))
                    and "b-" not in r_fresh["snapshot"]["rows"][0]["text"],
                    "exact_requests_no_retry": requests == [
                        "/history?channel=a", "/history?channel=a", "/history?channel=b",
                    ],
                    "no_extra_reply": True,
                    "no_post": not [r for r in server.log if r["method"] != "GET"],
                    "clean_quit": r_quit["ok"] is True and exit_status == 0,
                },
                "observations": {
                    "requests": requests,
                    "focus": {"disable": r_disable["focus"], "restore": r_restore["focus"],
                              "cached": r_cached["focus"]},
                    "ids": {"fresh": ids_of(r_fresh), "b": ids_of(r_b),
                            "cached": ids_of(r_cached)},
                },
            }
        finally:
            view.close_quietly()


def case_failure_response_open(xvfb, mode):
    with RunningServer() as server:
        server.interceptor = (
            lambda handler, record: json_reply({"error": "unavailable"}, status=503,
                                                label="open-503")
            if record["target"] == "/history?channel=a" else None
        )
        view = ViewSession(xvfb.display, mode, server.server_port)
        try:
            view.expect_no_line(0.15)
            r_a, elapsed = view.act("a")
            view.expect_no_line(0.2)
            after_failure_requests = target_list(server)
            server.interceptor = None
            r_b, _ = view.act("b")
            r_a2, _ = view.act("a")
            view.expect_no_line(0.15)
            requests = target_list(server)
            r_quit, _ = view.act("quit")
            exit_status = view.wait_exit()
            return {
                "checks": {
                    "failure_rejected_no_snapshot": r_a["ok"] is False
                    and r_a["snapshot"] is None and r_a["anchor"] is None
                    and bool(r_a["error"]) and "503" in r_a["error"],
                    "no_retry_after_failure": after_failure_requests == ["/history?channel=a"],
                    "no_stale_rows_after_failure": "rows" not in r_a
                    or r_a.get("snapshot") is None,
                    "subsequent_other_channel_fresh": r_b["ok"] is True
                    and ids_of(r_b) == [3, 4] and texts_of(r_b) == ["b-3", "b-4"],
                    "subsequent_a_fresh_no_stale": r_a2["ok"] is True
                    and texts_of(r_a2) == ["a-3", "a-4"] and unique_ids(ids_of(r_a2)),
                    "exact_requests_no_retry": requests == [
                        "/history?channel=a", "/history?channel=b", "/history?channel=a",
                    ],
                    "no_extra_reply": True,
                    "no_post": not [r for r in server.log if r["method"] != "GET"],
                    "clean_quit": r_quit["ok"] is True and exit_status == 0,
                },
                "observations": {
                    "failure_reply": {
                        "ok": r_a["ok"], "snapshot": r_a["snapshot"],
                        "error": sanitize_text(str(r_a["error"])), "focus": r_a["focus"],
                        "elapsed_s": elapsed,
                    },
                    "requests_before_explicit_retry": after_failure_requests,
                    "final_requests": requests,
                    "subsequent_ids": {"b": ids_of(r_b), "a": ids_of(r_a2)},
                },
            }
        finally:
            view.close_quietly()


def case_failure_response_events(xvfb, mode):
    with RunningServer() as server:
        view = ViewSession(xvfb.display, mode, server.server_port)
        try:
            r_a, _ = view.act("a")
            server.interceptor = (
                lambda handler, record: json_reply({"error": "denied"}, status=401,
                                                    label="events-401")
                if record["target"] == "/events?channel=a&after=0" else None
            )
            r_events_fail, _ = view.act("events")
            view.expect_no_line(0.2)
            after_failure_requests = target_list(server)
            server.interceptor = None
            r_events_ok, _ = view.act("events")
            view.expect_no_line(0.15)
            requests = target_list(server)
            r_quit, _ = view.act("quit")
            exit_status = view.wait_exit()
            return {
                "checks": {
                    "initial_load": r_a["ok"] is True and ids_of(r_a) == [3, 4],
                    "events_failure_keeps_previous_snapshot": r_events_fail["ok"] is False
                    and ids_of(r_events_fail) == [3, 4]
                    and r_events_fail["snapshot"]["seq"] == 0
                    and bool(r_events_fail["error"]),
                    "events_failure_no_partial_rows": texts_of(r_events_fail)
                    == ["a-3", "a-4"] and unique_ids(ids_of(r_events_fail)),
                    "no_retry_after_failure": after_failure_requests == [
                        "/history?channel=a", "/events?channel=a&after=0",
                    ],
                    "explicit_retry_succeeds": r_events_ok["ok"] is True
                    and ids_of(r_events_ok) == [3, 5] and r_events_ok["snapshot"]["seq"] == 3,
                    "exact_requests": requests == [
                        "/history?channel=a", "/events?channel=a&after=0",
                        "/events?channel=a&after=0",
                    ],
                    "no_stale_or_duplicate_rows": unique_ids(ids_of(r_events_ok)),
                    "no_extra_reply": True,
                    "no_post": not [r for r in server.log if r["method"] != "GET"],
                    "clean_quit": r_quit["ok"] is True and exit_status == 0,
                },
                "observations": {
                    "failure_snapshot_ids": ids_of(r_events_fail),
                    "failure_error": sanitize_text(str(r_events_fail["error"])),
                    "after_success_ids": ids_of(r_events_ok),
                    "requests_before_explicit_retry": after_failure_requests,
                    "final_requests": requests,
                },
            }
        finally:
            view.close_quietly()


def case_duplicate_cursor(xvfb, mode):
    with RunningServer() as server:
        view = ViewSession(xvfb.display, mode, server.server_port)
        try:
            r_a, _ = view.act("a")
            server.interceptor = (
                lambda handler, record: json_reply(older_payload(next_cursor="older"),
                                                    label="duplicate-cursor")
                if record["target"] == "/history?channel=a&cursor=older" else None
            )
            r_older_fail, _ = view.act("older")
            view.expect_no_line(0.2)
            after_failure_requests = target_list(server)
            server.interceptor = None
            r_older_ok, _ = view.act("older")
            view.expect_no_line(0.15)
            requests = target_list(server)
            r_quit, _ = view.act("quit")
            exit_status = view.wait_exit()
            return {
                "checks": {
                    "initial_load": r_a["ok"] is True and ids_of(r_a) == [3, 4],
                    "duplicate_cursor_rejected": r_older_fail["ok"] is False
                    and bool(r_older_fail["error"]),
                    "previous_rows_kept_without_duplicates": ids_of(r_older_fail) == [3, 4]
                    and unique_ids(ids_of(r_older_fail)),
                    "no_retry_after_failure": after_failure_requests == [
                        "/history?channel=a", "/history?channel=a&cursor=older",
                    ],
                    "explicit_fresh_read_succeeds": r_older_ok["ok"] is True
                    and ids_of(r_older_ok) == [1, 2, 3, 4]
                    and r_older_ok["snapshot"]["next"] is None,
                    "fresh_no_duplicate_rows": unique_ids(ids_of(r_older_ok)),
                    "exact_requests": requests == [
                        "/history?channel=a", "/history?channel=a&cursor=older",
                        "/history?channel=a&cursor=older",
                    ],
                    "no_extra_reply": True,
                    "no_post": not [r for r in server.log if r["method"] != "GET"],
                    "clean_quit": r_quit["ok"] is True and exit_status == 0,
                },
                "observations": {
                    "failure_error": sanitize_text(str(r_older_fail["error"])),
                    "failure_ids": ids_of(r_older_fail),
                    "fresh_ids": ids_of(r_older_ok),
                    "requests_before_explicit_retry": after_failure_requests,
                    "final_requests": requests,
                },
            }
        finally:
            view.close_quietly()


def case_sequence_gap(xvfb, mode):
    with RunningServer() as server:
        view = ViewSession(xvfb.display, mode, server.server_port)
        try:
            r_a, _ = view.act("a")
            server.interceptor = (
                lambda handler, record: json_reply(events_payload(events=[
                    {"seq": 1, "kind": "edit",
                     "row": {"id": 3, "revision": 2, "author": "Ada", "text": "a-3-edited"}},
                    {"seq": 3, "kind": "add",
                     "row": {"id": 5, "revision": 1, "author": "Ada", "text": "a-5"}},
                ]), label="sequence-gap")
                if record["target"] == "/events?channel=a&after=0" else None
            )
            r_events_fail, _ = view.act("events")
            view.expect_no_line(0.2)
            after_failure_requests = target_list(server)
            server.interceptor = None
            r_events_ok, _ = view.act("events")
            view.expect_no_line(0.15)
            requests = target_list(server)
            r_quit, _ = view.act("quit")
            exit_status = view.wait_exit()
            return {
                "checks": {
                    "initial_load": r_a["ok"] is True and ids_of(r_a) == [3, 4],
                    "sequence_gap_rejected_atomically": r_events_fail["ok"] is False
                    and ids_of(r_events_fail) == [3, 4]
                    and r_events_fail["snapshot"]["seq"] == 0
                    and bool(r_events_fail["error"]),
                    "no_partial_rows_after_gap": texts_of(r_events_fail) == ["a-3", "a-4"],
                    "no_retry_after_failure": after_failure_requests == [
                        "/history?channel=a", "/events?channel=a&after=0",
                    ],
                    "explicit_fresh_events_succeeds": r_events_ok["ok"] is True
                    and ids_of(r_events_ok) == [3, 5] and r_events_ok["snapshot"]["seq"] == 3,
                    "no_stale_or_duplicate_rows": unique_ids(ids_of(r_events_ok)),
                    "exact_requests": requests == [
                        "/history?channel=a", "/events?channel=a&after=0",
                        "/events?channel=a&after=0",
                    ],
                    "no_extra_reply": True,
                    "no_post": not [r for r in server.log if r["method"] != "GET"],
                    "clean_quit": r_quit["ok"] is True and exit_status == 0,
                },
                "observations": {
                    "failure_error": sanitize_text(str(r_events_fail["error"])),
                    "failure_ids": ids_of(r_events_fail),
                    "fresh_ids": ids_of(r_events_ok),
                    "requests_before_explicit_retry": after_failure_requests,
                    "final_requests": requests,
                },
            }
        finally:
            view.close_quietly()


def open_fault_case(xvfb, mode, fault_name, reply_factory, expected_error_hint=None):
    with RunningServer() as server:
        server.interceptor = (
            lambda handler, record, factory=reply_factory:
            factory() if record["target"] == "/history?channel=a" else None
        )
        view = ViewSession(xvfb.display, mode, server.server_port)
        try:
            view.expect_no_line(0.15)
            r_a, elapsed = view.act("a")
            view.expect_no_line(0.2)
            after_failure_requests = target_list(server)
            server.interceptor = None
            r_b, _ = view.act("b")
            r_a2, _ = view.act("a")
            view.expect_no_line(0.15)
            requests = target_list(server)
            r_quit, _ = view.act("quit")
            exit_status = view.wait_exit()
            error_text = str(r_a.get("error") or "")
            hint_ok = True if expected_error_hint is None else expected_error_hint.lower() in error_text.lower()
            return {
                "checks": {
                    "fault_rejected_no_snapshot": r_a["ok"] is False
                    and r_a["snapshot"] is None and bool(error_text),
                    "expected_error_kind": hint_ok,
                    "no_retry_after_failure": after_failure_requests == ["/history?channel=a"],
                    "no_stale_rows": r_a["snapshot"] is None,
                    "subsequent_b_fresh": r_b["ok"] is True
                    and texts_of(r_b) == ["b-3", "b-4"] and unique_ids(ids_of(r_b)),
                    "subsequent_a_fresh": r_a2["ok"] is True
                    and texts_of(r_a2) == ["a-3", "a-4"] and unique_ids(ids_of(r_a2)),
                    "exact_requests_no_retry": requests == [
                        "/history?channel=a", "/history?channel=b", "/history?channel=a",
                    ],
                    "no_extra_reply": True,
                    "no_post": not [r for r in server.log if r["method"] != "GET"],
                    "clean_quit": r_quit["ok"] is True and exit_status == 0,
                },
                "observations": {
                    "fault": fault_name,
                    "error": sanitize_text(error_text),
                    "elapsed_s": elapsed,
                    "requests_before_explicit_retry": after_failure_requests,
                    "final_requests": requests,
                    "subsequent_ids": {"b": ids_of(r_b), "a": ids_of(r_a2)},
                },
            }
        finally:
            view.close_quietly()


def case_restore_failure_then_fresh(xvfb, mode):
    with RunningServer() as server:
        view = ViewSession(xvfb.display, mode, server.server_port)
        try:
            r_a, _ = view.act("a")
            r_handoff, _ = view.act("handoff")
            server.interceptor = (
                lambda handler, record: json_reply({"error": "unavailable"}, status=503,
                                                    label="restore-503")
                if record["target"] == "/history?channel=a" else None
            )
            r_restore_fail, _ = view.act("restore")
            view.expect_no_line(0.2)
            after_failure_requests = target_list(server)
            server.interceptor = None
            r_fresh, _ = view.act("a")
            r_older, _ = view.act("older")
            view.expect_no_line(0.15)
            requests = target_list(server)
            r_quit, _ = view.act("quit")
            exit_status = view.wait_exit()
            return {
                "checks": {
                    "initial_and_handoff": r_a["ok"] is True and ids_of(r_a) == [3, 4]
                    and r_handoff["ok"] is True and r_handoff["handoff"] is True,
                    "restore_failure_rejected_no_snapshot": r_restore_fail["ok"] is False
                    and r_restore_fail["snapshot"] is None
                    and bool(r_restore_fail["error"]) and "503" in r_restore_fail["error"],
                    "no_retry_after_restore_failure": after_failure_requests == [
                        "/history?channel=a", "/history?channel=a",
                    ],
                    "no_stale_rows_after_restore_failure": r_restore_fail["snapshot"] is None,
                    "subsequent_fresh_a": r_fresh["ok"] is True
                    and ids_of(r_fresh) == [3, 4] and unique_ids(ids_of(r_fresh)),
                    "subsequent_interaction_older": r_older["ok"] is True
                    and ids_of(r_older) == [1, 2, 3, 4] and unique_ids(ids_of(r_older)),
                    "exact_requests_no_retry": requests == [
                        "/history?channel=a", "/history?channel=a",
                        "/history?channel=a", "/history?channel=a&cursor=older",
                    ],
                    "no_extra_reply": True,
                    "no_post": not [r for r in server.log if r["method"] != "GET"],
                    "clean_quit": r_quit["ok"] is True and exit_status == 0,
                },
                "observations": {
                    "restore_failure_error": sanitize_text(str(r_restore_fail["error"])),
                    "requests_before_explicit_fresh": after_failure_requests,
                    "final_requests": requests,
                    "fresh_ids": ids_of(r_fresh),
                    "older_ids": ids_of(r_older),
                },
            }
        finally:
            view.close_quietly()


def case_delayed_disable_restore(xvfb, mode):
    with RunningServer() as server:
        gate = threading.Event()
        view = ViewSession(xvfb.display, mode, server.server_port)
        try:
            r_a, _ = view.act("a")
            server.interceptor = (
                lambda handler, record, gate=gate:
                json_reply(history_payload("b"), gate=gate, label="held-b")
                if record["target"] == "/history?channel=b" else None
            )
            view.send("b")
            wait_until(
                lambda: "/history?channel=b" in target_list(server),
                timeout=4, message="held channel b request",
            )
            started = time.monotonic()
            view.send("disable")
            cancelled = view.recv(2.5)
            disabled = view.recv(2.5)
            prompt_elapsed = round(time.monotonic() - started, 3)
            requests_while_held = target_list(server)
            gate.set()
            view.expect_no_line(0.35)  # late response must not paint or reply
            requests_after_release = target_list(server)
            server.interceptor = None
            r_refused, _ = view.act("a")
            r_restore, _ = view.act("restore")
            r_fresh, _ = view.act("a")
            r_older, _ = view.act("older")
            view.expect_no_line(0.15)
            requests = target_list(server)
            r_quit, _ = view.act("quit")
            exit_status = view.wait_exit()
            return {
                "checks": {
                    "initial_load": r_a["ok"] is True and ids_of(r_a) == [3, 4],
                    "preempt_prompt_replies": prompt_elapsed < 2.0,
                    "cancelled_b_no_snapshot": cancelled["ok"] is False
                    and cancelled["snapshot"] is None and bool(cancelled["error"]),
                    "disabled_reply_clears": disabled["ok"] is True
                    and disabled["snapshot"] is None and disabled["handoff"] is True
                    and disabled["focus"] == "Restore native view",
                    "no_extra_request_while_held": requests_while_held == [
                        "/history?channel=a", "/history?channel=b",
                    ],
                    "late_response_no_reply_or_request": requests_after_release == [
                        "/history?channel=a", "/history?channel=b",
                    ],
                    "refused_while_disabled_no_request": r_refused["ok"] is False
                    and r_refused["snapshot"] is None and r_refused["handoff"] is True,
                    "restore_from_disable_empty": r_restore["ok"] is True
                    and r_restore["snapshot"] is None and r_restore["handoff"] is False
                    and r_restore["focus"] == "Channel a",
                    "fresh_a_no_stale_b": r_fresh["ok"] is True
                    and ids_of(r_fresh) == [3, 4]
                    and all("b-" not in text for text in texts_of(r_fresh)),
                    "subsequent_older": r_older["ok"] is True
                    and ids_of(r_older) == [1, 2, 3, 4] and unique_ids(ids_of(r_older)),
                    "exact_requests_no_retry": requests == [
                        "/history?channel=a", "/history?channel=b",
                        "/history?channel=a", "/history?channel=a&cursor=older",
                    ],
                    "no_extra_reply": True,
                    "no_post": not [r for r in server.log if r["method"] != "GET"],
                    "clean_quit": r_quit["ok"] is True and exit_status == 0,
                },
                "observations": {
                    "prompt_elapsed_s": prompt_elapsed,
                    "cancelled": {
                        "ok": cancelled["ok"], "error": sanitize_text(str(cancelled["error"])),
                        "focus": cancelled["focus"], "handoff": cancelled["handoff"],
                    },
                    "disabled_focus": disabled["focus"],
                    "requests_while_held": requests_while_held,
                    "requests_after_release": requests_after_release,
                    "fresh_ids": ids_of(r_fresh),
                    "older_ids": ids_of(r_older),
                },
            }
        finally:
            gate.set()
            view.close_quietly()


def main():
    if not VIEW_BINARY.exists():
        print(f"missing interactive view binary: {VIEW_BINARY}", file=sys.stderr)
        return 2
    if not L0_REPORT.exists():
        print(f"missing L0 failure report: {L0_REPORT}", file=sys.stderr)
        return 2

    l0_before_bytes = L0_REPORT.read_bytes()
    l0_before = json.loads(l0_before_bytes)
    l0_failures_before = l0_before.get("failures", [])
    l0_sha_before = digest_bytes(l0_before_bytes)

    report = Report()
    with Xvfb() as xvfb:
        for mode in ("native", "package"):
            run_case(report, xvfb, mode, "restore_handoff_subsequent",
                     lambda mode=mode: case_restore_handoff_subsequent(xvfb, mode))
            run_case(report, xvfb, mode, "disable_restore_subsequent",
                     lambda mode=mode: case_disable_restore_subsequent(xvfb, mode))
            run_case(report, xvfb, mode, "failure_response_open",
                     lambda mode=mode: case_failure_response_open(xvfb, mode))
            run_case(report, xvfb, mode, "failure_response_events",
                     lambda mode=mode: case_failure_response_events(xvfb, mode))
            run_case(report, xvfb, mode, "duplicate_cursor",
                     lambda mode=mode: case_duplicate_cursor(xvfb, mode))
            run_case(report, xvfb, mode, "sequence_gap",
                     lambda mode=mode: case_sequence_gap(xvfb, mode))
            run_case(
                report, xvfb, mode, "malformed_json",
                lambda mode=mode: open_fault_case(
                    xvfb, mode, "malformed-json",
                    lambda: json_reply({}, body="{", content_type="application/json"),
                    "invalid JSON",
                ),
            )
            run_case(
                report, xvfb, mode, "malformed_shape",
                lambda mode=mode: open_fault_case(
                    xvfb, mode, "malformed-shape",
                    lambda: json_reply({**history_payload(), "extra": True},
                                       label="malformed-shape"),
                    "response",
                ),
            )
            run_case(
                report, xvfb, mode, "oversized",
                lambda mode=mode: open_fault_case(
                    xvfb, mode, "oversized",
                    lambda: json_reply({**history_payload(), "padding": "x" * 70000},
                                       label="oversized"),
                    "size",
                ),
            )
            run_case(report, xvfb, mode, "restore_failure_then_fresh",
                     lambda mode=mode: case_restore_failure_then_fresh(xvfb, mode))
            run_case(report, xvfb, mode, "delayed_disable_restore",
                     lambda mode=mode: case_delayed_disable_restore(xvfb, mode))

    l0_after_bytes = L0_REPORT.read_bytes()
    l0_sha_after = digest_bytes(l0_after_bytes)
    l0_after = json.loads(l0_after_bytes)
    l0_intact = (
        l0_sha_before == l0_sha_after
        and l0_before_bytes == l0_after_bytes
        and l0_after.get("failures") == l0_failures_before
        and l0_after.get("summary", {}).get("cases_failed") == 15
    )

    generated_other = [
        path for path in sorted(RESULTS_DIR.rglob("*"))
        if path.is_file() and path.resolve() != INTERACTIVE_REPORT.resolve()
        and path.name != INTERACTIVE_REPORT.name
    ]
    other_scan = scan_artifacts(generated_other)
    environment = {
        "view_binary": str(VIEW_BINARY.relative_to(HERE.parent.parent.parent)),
        "view_binary_sha256": digest_bytes(VIEW_BINARY.read_bytes()),
        "view_binary_bytes": VIEW_BINARY.stat().st_size,
        "xvfb": "Xvfb 1024x768x24 private display",
        "server": "recovery e2_server.py loopback fault-injection server",
        "rust_cli_binary": str(RUST_BINARY.relative_to(HERE.parent.parent.parent)),
    }
    summary = {
        "cases_total": len(report.cases),
        "cases_passed": sum(1 for case in report.cases if case["passed"]),
        "cases_failed": len(report.failures),
        "promotion_blocked": bool(report.failures),
        "l0_report_intact": l0_intact,
    }
    doc = {
        "schema": "ozma.w6.e2-interactive-report.v1",
        "generated_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "scope": {
            "tested": "actual ../view/target/release/w6-view binary in both --mode native and --mode package under a real private Xvfb display, driven through its stdin/stdout JSON protocol against the recovery E2 loopback server",
            "not_tested": "not a browser L0 run; not the recovery policy crate; not the browser fixtures; not any sibling interactive view other than the actual w6-view binary; no edits outside recovery/",
            "evidence_kind": "actual_w6_view_binary_xvfb",
        },
        "environment": environment,
        "modes": ["native", "package"],
        "cases": report.cases,
        "failures": report.failures,
        "summary": summary,
        "l0_report_integrity": {
            "path": str(L0_REPORT.relative_to(HERE)),
            "sha256_before": l0_sha_before,
            "sha256_after": l0_sha_after,
            "failure_count": len(l0_failures_before),
            "unchanged": l0_intact,
        },
        "artifact_scan": {
            "marker_names": sorted(MARKS.keys()),
            "other_generated_files": other_scan,
            "report_sanitized": True,
            "report_markers_found": [],
            "passed": other_scan["passed"],
        },
    }
    serialized = json.dumps(sanitize_json(doc), indent=2, sort_keys=True) + "\n"
    markers = seed_markers_present(serialized)
    doc["artifact_scan"]["report_markers_found"] = markers
    doc["artifact_scan"]["passed"] = other_scan["passed"] and not markers
    if not doc["artifact_scan"]["passed"] or not l0_intact:
        summary["promotion_blocked"] = True
        if not l0_intact:
            report.failures.append({
                "mode": "all",
                "case": "l0_report_integrity",
                "failed_checks": ["l0_failure_report_unchanged"],
            })
        if not doc["artifact_scan"]["passed"]:
            report.failures.append({
                "mode": "all",
                "case": "artifact_marker_scan",
                "failed_checks": ["no_seeded_markers_in_generated_artifacts"],
            })
        doc["failures"] = report.failures
        doc["summary"] = summary
    serialized = json.dumps(sanitize_json(doc), indent=2, sort_keys=True) + "\n"
    RESULTS_DIR.mkdir(parents=True, exist_ok=True)
    INTERACTIVE_REPORT.write_text(serialized, encoding="utf-8")

    print(json.dumps({
        "report": str(INTERACTIVE_REPORT.relative_to(HERE)),
        "summary": doc["summary"],
        "failures": doc["failures"],
        "l0_report_intact": l0_intact,
    }, indent=2))
    return 1 if doc["summary"]["promotion_blocked"] else 0


if __name__ == "__main__":
    raise SystemExit(main())
