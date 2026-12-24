#!/usr/bin/python3
"""Drive one W6 GTK view over JSONL and observe it independently via AT-SPI.

Run system Python under ``dbus-run-session`` and an Xvfb display, for example:

    dbus-run-session -- xvfb-run -a /usr/bin/python3 native_probe.py ...
"""

from __future__ import annotations

import argparse
import json
import os
import re
import select
import subprocess
import sys
import time
from pathlib import Path

import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi  # noqa: E402

REPLY_KEYS = {"ok", "snapshot", "focus", "anchor", "handoff", "error"}
MAIN_STEPS = [
    ("open", "a", 0),
    ("older", "older", 1),
    ("events", "events", 2),
    ("b", "b", 3),
    ("return", "a", 4),
]


def norm_text(value):
    text = re.sub(r"\s+", " ", str(value or "")).strip()
    return re.sub(r"\s*:\s*", ":", text)


def now():
    return time.monotonic()


def read_line(stream, timeout):
    """Read one raw JSON line without buffering beyond it."""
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


class Session:
    def __init__(self, binary, mode, port, expected, out_path, phase_file=None):
        self.binary = binary
        self.mode = mode
        self.port = port
        self.expected = expected
        self.out_path = out_path
        self.phase_file = phase_file
        self.proc = None
        self.stderr_path = out_path.with_suffix(".stderr.txt")
        self.stderr_file = None
        self.app = None
        self.app_match = None
        self.atspi_error = None
        self.early_stdout = None
        self.greeting_checked = False
        self.replies = {}
        self.atspi = {
            "available": False,
            "error": None,
            "application": None,
            "match": None,
            "states": {},
            "initial": None,
            "raw_states": {},
        }
        self.errors = []

    def start(self):
        env = dict(os.environ)
        env.pop("NO_AT_BRIDGE", None)
        env["NO_AT_BRIDGE"] = "0"
        env.setdefault("GTK_MODULES", "gail:atk-bridge")
        env["GNOME_ACCESSIBILITY"] = "1"
        env["GTK_A11Y"] = "atspi"
        self.stderr_file = open(self.stderr_path, "wb")
        self.proc = subprocess.Popen(
            [str(self.binary), "--mode", self.mode, "--port", str(self.port)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=self.stderr_file,
            bufsize=0,
            env=env,
        )
        # The protocol forbids an automatic read or a stdout greeting. Give
        # startup a window to misbehave before the first input line is sent.
        line = read_line(self.proc.stdout, 0.45)
        self.greeting_checked = True
        if line is not None:
            self.early_stdout = line

    def mark_phase(self, label):
        if self.phase_file is None:
            return
        try:
            self.phase_file.write_text(label + "\n", encoding="utf-8")
        except OSError:
            pass

    def send(self, action, timeout=7.0):
        request = json.dumps({"action": action}) + "\n"
        self.proc.stdin.write(request.encode("utf-8"))
        self.proc.stdin.flush()
        line = read_line(self.proc.stdout, timeout)
        if line is None:
            raise TimeoutError(f"no reply for {action!r} within {timeout}s")
        try:
            reply = json.loads(line)
        except json.JSONDecodeError as exc:
            raise ValueError(f"non-JSON reply for {action!r}: {line!r}") from exc
        return reply

    def find_app(self, timeout=3.0):
        desktop = Atspi.get_desktop(0)
        deadline = now() + timeout
        while now() < deadline:
            apps = []
            try:
                count = desktop.get_child_count()
                apps = [desktop.get_child_at_index(i) for i in range(count)]
            except Exception as exc:  # pragma: no cover - platform dependent
                self.atspi_error = f"desktop query failed: {exc}"
            for app in apps:
                if app is None:
                    continue
                try:
                    if app.get_process_id() == self.proc.pid:
                        self.app = app
                        self.app_match = {"by": "pid", "name": app.get_name()}
                        return True
                except Exception:
                    pass
            time.sleep(0.12)
        # Some wrappers change the process identity; accept a single visible
        # W6-like window only as a clearly labelled fallback.
        for app in apps:
            if app is None:
                continue
            try:
                name = (app.get_name() or "").lower()
                windows = []
                for i in range(app.get_child_count()):
                    window = app.get_child_at_index(i)
                    if window is not None:
                        windows.append((window.get_name() or "").lower())
                joined = " ".join([name, *windows])
                if any(token in joined for token in ("w6", "channel", "ozma")):
                    self.app = app
                    self.app_match = {
                        "by": "window-name",
                        "name": app.get_name(),
                        "windows": windows,
                    }
                    return True
            except Exception:
                continue
        self.atspi_error = (
            f"application pid {self.proc.pid} not registered with AT-SPI"
        )
        return False

    def dump_node(self, obj, depth=0, counter=None):
        if counter is None:
            counter = {"count": 0}
        if counter["count"] >= 800 or depth > 16:
            return None
        counter["count"] += 1
        try:
            role = obj.get_role_name() or ""
        except Exception:
            role = ""
        try:
            name = obj.get_name() or ""
        except Exception:
            name = ""
        try:
            states = sorted(
                state.value_nick for state in obj.get_state_set().get_states()
            )
        except Exception:
            states = []
        text = ""
        try:
            text = Atspi.Text.get_text(obj, 0, -1) or ""
        except Exception:
            pass
        children = []
        try:
            count = obj.get_child_count()
        except Exception:
            count = 0
        for index in range(min(count, 200)):
            try:
                child = obj.get_child_at_index(index)
            except Exception:
                child = None
            if child is not None:
                dumped = self.dump_node(child, depth + 1, counter)
                if dumped is not None:
                    children.append(dumped)
        return {
            "role": role,
            "name": name,
            "text": text,
            "states": states,
            "children": children,
        }

    def flatten(self, node, depth=0, out=None):
        if out is None:
            out = []
        if node is None:
            return out
        out.append(
            {
                "role": node["role"],
                "name": node["name"],
                "text": node["text"],
                "states": node["states"],
                "depth": depth,
            }
        )
        for child in node.get("children", []):
            self.flatten(child, depth + 1, out)
        return out

    def node_fragment(self, node):
        # An accessible name belongs to the node itself. Native GTK list items
        # are named "Ada: a-3" and also contain a visible "[3#1] Ada: a-3"
        # label child; concatenating that child duplicates the row text.
        if node.get("name"):
            return node["name"]
        if node.get("text") and node.get("role", "").lower() in (
            "label",
            "static text",
        ):
            return node["text"]
        parts = []
        for child in node.get("children", []):
            fragment = self.node_fragment(child)
            if fragment:
                parts.append(fragment)
        return "".join(parts)

    def semantic(self, tree):
        if tree is None:
            return None
        flat = self.flatten(tree)
        buttons = []
        headings = []
        listitems = []
        lists = []
        texts = []
        focused = []
        roles = sorted({node["role"] for node in flat})
        for node in flat:
            role = node["role"].lower()
            states = set(node["states"])
            name = norm_text(node["name"])
            text_value = norm_text(node["text"])
            if name:
                texts.append(name)
            if text_value and text_value not in texts:
                texts.append(text_value)
            if role in ("push button", "toggle button", "button"):
                pressed = None
                if (
                    role == "toggle button"
                    or "checkable" in states
                    or "checked" in states
                ):
                    pressed = "checked" in states
                elif "pressed" in states:
                    pressed = True
                disabled = ("enabled" not in states) or ("sensitive" not in states)
                buttons.append(
                    {
                        "role": "button",
                        "raw_role": node["role"],
                        "name": name,
                        "pressed": pressed,
                        "disabled": disabled,
                        "focused": "focused" in states,
                        "states": node["states"],
                    }
                )
            if role in ("heading",):
                headings.append(name)
            if role in ("list", "list box"):
                lists.append(name)
            if "focused" in states:
                focused.append({"role": node["role"], "name": name})
        # Recover item text from nested nodes rather than flattened siblings.
        def walk(node):
            role = node["role"].lower()
            if role in ("list item",):
                listitems.append(norm_text(self.node_fragment(node)))
            for child in node.get("children", []):
                walk(child)

        walk(tree)
        return {
            "roles": roles,
            "buttons": buttons,
            "headings": headings,
            "lists": lists,
            "listitems": listitems,
            "texts": texts,
            "focused": focused,
        }

    def query_atspi(self, label, expected_status=None, wait=1.2):
        if self.app is None:
            if self.atspi_error is None:
                self.atspi_error = "no AT-SPI application"
            self.atspi["states"][label] = None
            self.atspi["raw_states"][label] = None
            return None
        deadline = now() + wait
        final = None
        while True:
            try:
                tree = self.dump_node(self.app)
                semantic = self.semantic(tree)
            except Exception as exc:
                self.atspi_error = f"AT-SPI query failed: {exc}"
                tree = None
                semantic = None
            final = (tree, semantic)
            if semantic is None:
                break
            if expected_status is None:
                if wait > 0:
                    time.sleep(min(0.15, wait))
                    try:
                        tree = self.dump_node(self.app)
                        semantic = self.semantic(tree)
                    except Exception as exc:
                        self.atspi_error = f"AT-SPI query failed: {exc}"
                        tree = None
                        semantic = None
                    final = (tree, semantic)
                break
            wanted = norm_text(expected_status)
            if wanted in semantic["texts"]:
                break
            if now() >= deadline:
                break
            time.sleep(0.12)
        tree, semantic = final
        self.atspi["states"][label] = semantic
        self.atspi["raw_states"][label] = (
            [
                {
                    "role": node["role"],
                    "name": node["name"],
                    "states": node["states"],
                    "depth": node["depth"],
                }
                for node in self.flatten(tree)
            ]
            if tree is not None
            else None
        )
        return semantic

    def run(self):
        report = {
            "mode": self.mode,
            "binary": str(self.binary),
            "pid": None,
            "greeting_checked": False,
            "early_stdout": None,
            "replies": {},
            "atspi": self.atspi,
            "quit": None,
            "returncode": None,
            "extra_stdout": [],
            "errors": self.errors,
        }
        try:
            self.start()
            report["pid"] = self.proc.pid
            if self.early_stdout is not None:
                self.errors.append(
                    f"unexpected stdout before first input: {self.early_stdout!r}"
                )
            if self.find_app():
                self.atspi["available"] = True
                self.atspi["application"] = self.app.get_name()
                self.atspi["match"] = self.app_match
                tree = self.dump_node(self.app)
                self.atspi["initial"] = self.semantic(tree)
                self.atspi["raw_states"]["initial"] = (
                    [
                        {
                            "role": node["role"],
                            "name": node["name"],
                            "states": node["states"],
                            "depth": node["depth"],
                        }
                        for node in self.flatten(tree)
                    ]
                    if tree is not None
                    else None
                )
            else:
                self.atspi["error"] = self.atspi_error

            statuses = self.expected["statuses"]
            for name, action, index in MAIN_STEPS:
                self.mark_phase(name)
                reply = self.send(action)
                self.replies[name] = reply
                self.query_atspi(
                    name, expected_status=statuses[name], wait=1.2
                )
                # The protocol has one response per input. Preserve any extra
                # early lines separately if they ever appear.
                if isinstance(reply, dict) and set(reply) != REPLY_KEYS:
                    self.errors.append(
                        f"{name}: reply keys {sorted(reply)} != {sorted(REPLY_KEYS)}"
                    )

            # Handoff clears the visible content and snapshot. Restore after
            # handoff revalidates the previously loaded channel from the
            # server (fresh latest snapshot), not from an obsolete snapshot.
            for action in ("handoff", "restore"):
                self.mark_phase(action)
                reply = self.send(action)
                self.replies[action] = reply
                self.query_atspi(
                    action,
                    expected_status=(
                        statuses["open"] if action == "restore"
                        else statuses.get("handoff")
                    ),
                    wait=1.0,
                )
            for name, action in (("restored_b", "b"), ("restored_a", "a")):
                self.mark_phase(name)
                reply = self.send(action)
                self.replies[name] = reply
                self.query_atspi(
                    name,
                    expected_status=(
                        statuses["b"] if name == "restored_b"
                        else statuses.get("restored_a")
                    ),
                    wait=0.8,
                )

            self.mark_phase("disable")
            disable_reply = self.send("disable")
            self.replies["disable"] = disable_reply
            self.query_atspi(
                "disable", expected_status=statuses.get("disable"), wait=0.8
            )
            for name, action in (
                ("denied_a", "a"),
                ("denied_older", "older"),
                ("denied_events", "events"),
                ("denied_b", "b"),
            ):
                self.mark_phase(name)
                reply = self.send(action)
                self.replies[name] = reply

            self.mark_phase("quit")
            quit_reply = self.send("quit", timeout=4.0)
            self.replies["quit"] = quit_reply
            try:
                self.proc.wait(timeout=4)
            except subprocess.TimeoutExpired:
                self.errors.append("process did not exit after quit")
                self.proc.kill()
                self.proc.wait(timeout=3)
            report["returncode"] = self.proc.returncode
            # Drain any trailing stdout lines without blocking.
            while True:
                line = read_line(self.proc.stdout, 0.05)
                if line is None:
                    break
                self.errors.append(f"unexpected extra stdout: {line!r}")
                report["extra_stdout"].append(line)
            report["quit"] = quit_reply
        except Exception as exc:
            self.errors.append(f"{type(exc).__name__}: {exc}")
        finally:
            if self.proc is not None and self.proc.poll() is None:
                try:
                    self.proc.kill()
                    self.proc.wait(timeout=3)
                except Exception:
                    pass
            if self.stderr_file is not None:
                try:
                    self.stderr_file.close()
                except Exception:
                    pass
            report["greeting_checked"] = self.greeting_checked
            report["early_stdout"] = self.early_stdout
            report["replies"] = self.replies
            report["atspi"] = self.atspi
            try:
                stderr_text = self.stderr_path.read_text(
                    encoding="utf-8", errors="replace"
                )
            except OSError:
                stderr_text = ""
            report["stderr_tail"] = "\n".join(stderr_text.splitlines()[-20:])
        return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--mode", required=True, choices=("native", "package"))
    parser.add_argument("--port", required=True, type=int)
    parser.add_argument("--expected", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--phase-file", type=Path)
    args = parser.parse_args()
    expected = json.loads(args.expected.read_text(encoding="utf-8"))
    session = Session(
        args.binary, args.mode, args.port, expected, args.out,
        phase_file=args.phase_file,
    )
    report = session.run()
    args.out.write_text(json.dumps(report, indent=2), encoding="utf-8")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
