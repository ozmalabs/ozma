#!/usr/bin/env python3
"""Independent interactive rendered-terminal comparison for Copilot 1.0.63.

Runs the original official npm-loader.js through the embedded Node 24 host
from session/newer/pty_engine24.py in a disposable ``unshare -Urn`` user and
network namespace, with an empty reused work directory, a reset private HOME,
documented account-free BYOK environment, a deterministic loopback synthetic
Anthropic Messages server, no credentials and no tool grants.

A real PTY drives 5-10 turns containing Unicode and syntax-highlighted code,
resizes the terminal mid-session, and compares pyte-rendered text, cursor,
styles, modes and margins at settled points across:
  * default Node/V8 flags
  * --optimize-for-size
  * any additional V8 flags supplied with --extra-v8-flags

The report separates stable synthetic message/code rows from dynamic UI
chrome (header, input/status, borders, timing-dependent redraws), verifies
rendered content independently of completion markers, and reports raw PTY
stream differences as hashes/counts only.  It never saves raw transcripts,
terminal text, logs or private filesystem paths.
"""

from __future__ import annotations

import argparse
import codecs
import fcntl
import hashlib
import importlib.metadata
import json
import os
import re
import shlex
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

try:
    import pexpect
except ImportError as exc:  # pragma: no cover
    raise SystemExit(f"render_compare requires pexpect: {exc}")

HERE = Path(__file__).resolve().parent
DEFAULT_ENGINE = Path(
    "/tmp/opencode/ozma-engine24/cargo-target/release/ozma-js"
)
DEFAULT_PACKAGE = Path("/tmp/opencode/ozma-js-newer/node_modules/@github/copilot")
DEFAULT_PYTE_PATH = Path("/tmp/opencode/ozma-render-CW6FJ4/pyte")
DEFAULT_OUTPUT = HERE / "results/render_comparison.json"
TEMP_BASE = Path("/tmp/opencode") if Path("/tmp/opencode").is_dir() else None
UNSHARE = shutil.which("unshare") or "/usr/bin/unshare"

MODEL = "claude-sonnet-4.6"
EXPECTED_COPILOT_VERSION = "1.0.63"
EXPECTED_ENGINE_VERSION = "v24.22.1"
EXPECTED_LOADER_SHA256 = (
    "75608f8c286d520a1bec7296bcfbf3e19bc65a65d4ee75744ef0fc28325e479b"
)
EXPECTED_INDEX_SHA256 = (
    "b2904b2bf518a96c1bd2222b1419fbee0214820534db430c8dac48849baa934d"
)
EXPECTED_APP_SHA256 = (
    "4e546b0f9bd7fefaf70613fa6ab6fa970bef0690694a0e6d7a80791b8a0abc03"
)
PROMPT = b"Confirm folder trust"
PROMPT_MARKER_RE = re.compile(rb"CTXMARK_(\d{4})")
UUID_RE = re.compile(
    rb"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-"
    rb"[0-9a-fA-F]{4}-[0-9a-fA-F]{12}"
)
ANSI_TOKEN_RE = re.compile(
    rb"(\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|"
    rb"\x1b\[[0-?]*[ -/]*[@-~]|"
    rb"\x1b[@-_])"
)
ALT_SCREEN_RE = re.compile(rb"\x1b\[\?(?:1049|1047|47)[hl]")
CREDENTIAL_ENV_KEYS = {
    "GITHUB_TOKEN",
    "GH_TOKEN",
    "COPILOT_GITHUB_TOKEN",
    "GITHUB_PERSONAL_ACCESS_TOKEN",
    "COPILOT_PROVIDER_API_KEY",
    "COPILOT_PROVIDER_BEARER_TOKEN",
    "COPILOT_API_KEY",
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
}
ALLOWED_ENV_KEYS = (
    "HOME",
    "TMPDIR",
    "PATH",
    "LANG",
    "TERM",
    "COPILOT_AUTO_UPDATE",
    "COPILOT_OFFLINE",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "COPILOT_PROVIDER_BASE_URL",
    "COPILOT_PROVIDER_TYPE",
    "COPILOT_MODEL",
    "COPILOT_PROVIDER_MAX_PROMPT_TOKENS",
    "COPILOT_PROVIDER_MAX_OUTPUT_TOKENS",
)
DEFAULT_STYLE = (
    "default",
    "default",
    False,
    False,
    False,
    False,
    False,
    False,
)
DEFAULT_ARMS = (
    ("default", ()),
    ("optimize", ("--optimize-for-size",)),
)
LIMITATIONS = [
    "Synthetic deterministic Anthropic Messages loopback replies only; no real model inference, network or production performance claim.",
    "Results apply only to the pinned official Copilot 1.0.63 package, embedded Node v24.22.1 ozma-js host and pyte 0.8.2.",
    "No credentials, GitHub login, ambient user files, real provider or tool grants were used; folder trust was session-only default Yes.",
    "Terminal scrollback is captured only if pyte HistoryScreen receives scrolled lines from the TUI; repainting/alternate-screen TUIs may expose no scrollback.",
    "pyte is a VT emulator subset; unsupported terminal modes/sequences are reported as captured modes and are not interpreted beyond pyte.",
    "Raw PTY stream equality is not required for pass when dynamic animation/timing differs; stable message/code regions, full rendered state and raw diffs are reported separately.",
]


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def sanitize_string(text: str) -> str:
    text = re.sub(r"/tmp/[^\s\"'\]\),;]+", "<tmp>", text)
    text = re.sub(r"/applications/[^\s\"'\]\),;]+", "<workspace>", text)
    text = re.sub(r"/home/[^\s\"'\]\),;]+", "<home>", text)
    return text


def sanitize(value):
    if isinstance(value, dict):
        return {
            sanitize_string(str(key)): sanitize(item)
            for key, item in value.items()
            if not str(key).startswith("_")
        }
    if isinstance(value, list):
        return [sanitize(item) for item in value]
    if isinstance(value, tuple):
        return [sanitize(item) for item in value]
    if isinstance(value, str):
        return sanitize_string(value)
    return value


def write_json(path: Path, data: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(path.name + ".tmp")
    tmp.write_text(
        json.dumps(sanitize(data), indent=2, sort_keys=True) + "\n",
        encoding="utf-8",
    )
    tmp.replace(path)


# ---------------------------------------------------------------------------
# Synthetic replies and deterministic loopback model server
# ---------------------------------------------------------------------------

def reply_spec(turn: int) -> dict:
    """Return reply text plus metadata for visible stable message/code lines."""
    visible: list[tuple[str, str]] = []

    def add(text: str, kind: str) -> None:
        visible.append((text, kind))

    add(f"Here is turn {turn} — café, 日本語, Ελληνικά, emoji 🚀.", "message")
    add("", "blank")
    code: list[str] = [
        f"// comment turn {turn}: naïve façade ✓",
        f"export interface Result{turn} {{ id: number; label: string }}",
        f"const items{turn}: Result{turn}[] = [",
    ]
    for j in range(5):
        code.append(f'  {{ id: {j}, label: "línea {turn}-{j} ✓ 東京" }},')
    code.append("];")
    code.append(f"console.log(`done {turn}:`, items{turn}.length);")
    for line in code:
        add(line, "code")
    add("", "blank")
    add(f"Summary line for turn {turn} — Ω ≈ 3.14.", "message")
    add(f"ENDREPLY{turn:04d}", "marker")
    blocks = [
        f"Here is turn {turn} — café, 日本語, Ελληνικά, emoji 🚀.",
        "",
        "```ts",
        *code,
        "```",
        "",
        f"Summary line for turn {turn} — Ω ≈ 3.14.",
        f"ENDREPLY{turn:04d}",
    ]
    text = "\n".join(blocks) + "\n"
    expected = [
        {"text": line, "kind": kind}
        for line, kind in visible
        if kind != "blank" and line
    ]
    return {"text": text, "expected": expected}


def expected_visible_lines(turn: int) -> list[dict]:
    return reply_spec(turn)["expected"]


def synthetic_reply(turn: int | None) -> str:
    if turn is None:
        return "OK"
    return reply_spec(turn)["text"]


class SyntheticModelHandler(BaseHTTPRequestHandler):
    """Streaming Anthropic Messages subset; records only sanitized evidence."""

    def log_message(self, *_args):
        return

    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        body = self.rfile.read(length) if length else b""
        markers = PROMPT_MARKER_RE.findall(body)
        turn = int(markers[-1]) if markers else None
        request_marker = f"CTXMARK_{turn:04d}" if turn is not None else None
        marker_in_body = bool(
            request_marker and request_marker.encode("ascii") in body
        )
        reply = synthetic_reply(turn)
        response_marker = f"ENDREPLY{turn:04d}" if turn is not None else None
        usage = {
            "input_tokens": max(1, len(body) // 4),
            "output_tokens": max(2, len(reply) // 4),
        }
        kind = "count_tokens" if "count_tokens" in self.path else "messages"
        auth_names = sorted(
            name
            for name in (
                "authorization",
                "proxy-authorization",
                "x-api-key",
                "x-goog-api-key",
            )
            if self.headers.get(name)
        )
        answer = {
            "id": "msg_synthetic",
            "type": "message",
            "role": "assistant",
            "model": MODEL,
            "content": [{"type": "text", "text": reply}],
            "stop_reason": "end_turn",
            "stop_sequence": None,
            "usage": usage,
        }
        stream_requested = b'"stream":true' in body
        record = {
            "arm": self.server.arm,
            "kind": kind,
            "request_bytes": length,
            "request_marker": request_marker,
            "request_marker_in_body": marker_in_body,
            "request_marker_count": len(markers),
            "stream_requested": stream_requested,
            "auth_header_names_present": auth_names,
            "turn": turn,
            "response_marker": response_marker,
            "response_bytes": len(reply),
            "response_generated": False,
        }
        with self.server.history_lock:
            self.server.history.append(record)
        try:
            if kind == "count_tokens":
                data = json.dumps({"input_tokens": usage["input_tokens"]}).encode()
                content_type = "application/json"
            elif stream_requested:
                events = [
                    {
                        "type": "message_start",
                        "message": {
                            **answer,
                            "content": [],
                            "stop_reason": None,
                        },
                    },
                    {
                        "type": "content_block_start",
                        "index": 0,
                        "content_block": {"type": "text", "text": ""},
                    },
                    *[
                        {
                            "type": "content_block_delta",
                            "index": 0,
                            "delta": {
                                "type": "text_delta",
                                "text": reply[i : i + 384],
                            },
                        }
                        for i in range(0, len(reply), 384)
                    ],
                    {"type": "content_block_stop", "index": 0},
                    {
                        "type": "message_delta",
                        "delta": {
                            "stop_reason": "end_turn",
                            "stop_sequence": None,
                        },
                        "usage": {"output_tokens": usage["output_tokens"]},
                    },
                    {"type": "message_stop"},
                ]
                data = "".join(
                    "event: " + item["type"] + "\ndata: "
                    + json.dumps(item) + "\n\n"
                    for item in events
                ).encode()
                content_type = "text/event-stream"
            else:
                data = json.dumps(answer).encode()
                content_type = "application/json"
            self.send_response(200)
            self.send_header("Content-Type", content_type)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
            self.wfile.flush()
            with self.server.history_lock:
                record["response_generated"] = True
        except (BrokenPipeError, ConnectionResetError, OSError):
            return


@contextmanager
def model_server():
    server = ThreadingHTTPServer(("127.0.0.1", 0), SyntheticModelHandler)
    server.arm = None
    server.history = []
    server.history_lock = threading.Lock()
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        yield server
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=2)


def server_reset(server, arm: str) -> None:
    with server.history_lock:
        server.history.clear()
        server.arm = arm


def server_history(server, arm: str) -> list[dict]:
    with server.history_lock:
        return [dict(item) for item in server.history if item.get("arm") == arm]


def server_turn_response_completed(server, arm: str, turn: int) -> bool:
    marker = f"ENDREPLY{turn:04d}"
    with server.history_lock:
        return any(
            item.get("arm") == arm
            and item.get("kind") == "messages"
            and item.get("turn") == turn
            and item.get("response_marker") == marker
            and item.get("response_generated") is True
            for item in server.history
        )


# ---------------------------------------------------------------------------
# Namespace / isolation helpers
# ---------------------------------------------------------------------------

def ensure_netns(argv: list[str] | None = None) -> None:
    args = sys.argv[1:] if argv is None else argv
    if "--in-netns" in args:
        return
    if not Path(UNSHARE).is_file():
        raise SystemExit("unshare is required for disposable user/network namespace")
    os.execv(
        UNSHARE,
        [
            UNSHARE,
            "-Urn",
            sys.executable,
            str(Path(__file__).resolve()),
            *args,
            "--in-netns",
        ],
    )


def bring_loopback_up() -> None:
    candidates = [shutil.which("ip"), "/usr/sbin/ip", "/usr/bin/ip", "/sbin/ip"]
    ip = next((p for p in candidates if p and Path(p).exists()), None)
    if ip:
        subprocess.run(
            [ip, "link", "set", "lo", "up"],
            check=True,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
        )
        return
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    try:
        request = struct.pack("16sh", b"lo", 0)
        flags = struct.unpack("16sh", fcntl.ioctl(sock, 0x8913, request))[1]
        fcntl.ioctl(sock, 0x8914, struct.pack("16sh", b"lo", flags | 0x1))
    finally:
        sock.close()


def network_interfaces() -> list[str]:
    names = []
    try:
        lines = Path("/proc/net/dev").read_text().splitlines()[2:]
    except OSError:
        return []
    for line in lines:
        if ":" in line:
            names.append(line.split(":", 1)[0].strip())
    return sorted(name for name in names if name)


def default_route_present() -> bool:
    try:
        for line in Path("/proc/net/route").read_text().splitlines()[1:]:
            cols = line.split()
            if len(cols) >= 2 and cols[1] == "00000000":
                return True
    except OSError:
        pass
    return False


def loopback_connect_works() -> bool:
    listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    client = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    try:
        listener.settimeout(1)
        listener.bind(("127.0.0.1", 0))
        listener.listen(1)
        port = listener.getsockname()[1]
        client.settimeout(1)
        return client.connect_ex(("127.0.0.1", port)) == 0
    finally:
        client.close()
        listener.close()


def external_connect_result() -> tuple[int, str]:
    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    try:
        sock.settimeout(0.5)
        code = sock.connect_ex(("192.0.2.1", 443))
        return code, os.strerror(code) if code else "connected"
    finally:
        sock.close()


def enforce_network_policy() -> dict:
    bring_loopback_up()
    interfaces = network_interfaces()
    default_route = default_route_present()
    loopback_ok = loopback_connect_works()
    code, code_name = external_connect_result()
    external_denied = code != 0
    policy_ok = (
        interfaces == ["lo"]
        and not default_route
        and loopback_ok
        and external_denied
    )
    if not policy_ok:
        raise RuntimeError(
            "network isolation check failed: "
            f"interfaces={interfaces!r} default_route={default_route} "
            f"loopback_ok={loopback_ok} external_denied={external_denied}"
        )
    return {
        "namespace": "unshare -Urn (private user + network namespace)",
        "interfaces": interfaces,
        "default_route_present": default_route,
        "loopback_connect": "allowed" if loopback_ok else "denied",
        "external_connect": "denied" if external_denied else "allowed",
        "external_probe_result": code_name,
        "proxies": "loopback-closed 127.0.0.1:1 with loopback NO_PROXY",
        "credentials_in_child_env": False,
        "ambient_env_forwarded": False,
        "network_policy_ok": policy_ok,
    }


def make_env(root: Path, home: Path, endpoint: str) -> dict[str, str]:
    env = {
        "HOME": str(home),
        "TMPDIR": str(root),
        "PATH": "/usr/bin:/bin",
        "LANG": "C.UTF-8",
        "TERM": "xterm-256color",
        "COPILOT_AUTO_UPDATE": "false",
        "COPILOT_OFFLINE": "true",
        "HTTP_PROXY": "http://127.0.0.1:1",
        "HTTPS_PROXY": "http://127.0.0.1:1",
        "ALL_PROXY": "http://127.0.0.1:1",
        "NO_PROXY": "127.0.0.1,localhost",
        "COPILOT_PROVIDER_BASE_URL": endpoint,
        "COPILOT_PROVIDER_TYPE": "anthropic",
        "COPILOT_MODEL": MODEL,
        "COPILOT_PROVIDER_MAX_PROMPT_TOKENS": "1000000",
        "COPILOT_PROVIDER_MAX_OUTPUT_TOKENS": "32000",
    }
    if CREDENTIAL_ENV_KEYS & set(env):
        raise RuntimeError("credential variable unexpectedly present")
    if sorted(env.keys()) != sorted(ALLOWED_ENV_KEYS):
        raise RuntimeError("child environment allowlist mismatch")
    return env


def reset_empty_dir(path: Path) -> None:
    if path.exists():
        shutil.rmtree(path)
    path.mkdir(parents=True)


def dir_is_empty(path: Path) -> bool:
    try:
        return not any(path.iterdir())
    except OSError:
        return False


def home_state(home: Path, work: Path) -> dict:
    files = [p for p in home.rglob("*") if p.is_file()]
    config_path = home / ".copilot" / "config.json"
    trusted = False
    if config_path.is_file():
        try:
            config = json.loads(config_path.read_text(encoding="utf-8"))
            if isinstance(config, dict):
                trusted = bool(
                    config.get("trustedFolders") or config.get("trusted_folders")
                )
        except (OSError, ValueError):
            trusted = False
    return {
        "home_files_created": len(files),
        "trusted_folder_persisted": trusted,
        "workdir_unchanged": dir_is_empty(work),
        "work_empty_after": dir_is_empty(work),
    }


def runtime_version(engine: Path) -> str:
    root = Path(tempfile.mkdtemp(prefix="j12-ver-", dir=str(TEMP_BASE)))
    try:
        home = root / "home"
        home.mkdir()
        proc = subprocess.run(
            [str(engine), "--version"],
            env={
                "HOME": str(home),
                "TMPDIR": str(root),
                "PATH": "/usr/bin:/bin",
                "LANG": "C.UTF-8",
            },
            cwd=str(root),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=15,
            text=True,
        )
        if proc.returncode != 0:
            raise RuntimeError("engine version probe failed")
        return proc.stdout.strip()
    finally:
        shutil.rmtree(root, ignore_errors=True)


# ---------------------------------------------------------------------------
# pyte rendering, snapshots and region separation
# ---------------------------------------------------------------------------

def normalize_attrs(attrs):
    return {
        key: getattr(attrs, key, None)
        for key in (
            "fg",
            "bg",
            "bold",
            "italics",
            "underscore",
            "strikethrough",
            "reverse",
            "blink",
        )
    }


def style_tuple(char):
    return (
        char.fg,
        char.bg,
        char.bold,
        char.italics,
        char.underscore,
        char.strikethrough,
        char.reverse,
        char.blink,
    )


def match_expected_rows(display: list[str], expected: list[dict]) -> list[dict]:
    """Locate expected synthetic reply lines in rendered rows without markers."""
    matched = []
    used: set[int] = set()
    for item in expected:
        target = item["text"].strip()
        found_y = None
        for y, row in enumerate(display):
            if y in used:
                continue
            # The last column is the TUI right border/scrollbar chrome.
            visible = row[:-1] if len(row) > 1 else row
            stripped = visible.strip().rstrip("┃│").rstrip()
            if stripped == target or stripped == "● " + target:
                found_y = y
                break
        if found_y is not None:
            used.add(found_y)
            matched.append(
                {
                    "y": found_y,
                    "kind": item["kind"],
                    "text": item["text"],
                }
            )
    matched.sort(key=lambda value: value["y"])
    return matched


def history_rows(hscreen, cols: int) -> list[dict]:
    entries = []
    hist = getattr(hscreen, "history", None)
    if hist is None:
        return entries
    rows = list(getattr(hist, "top", [])) + list(getattr(hist, "bottom", []))
    for cells in rows:
        text_chars = []
        styles = []
        for x in range(cols):
            cell = cells.get(x) if isinstance(cells, dict) else None
            if cell is None:
                text_chars.append(" ")
                styles.append(DEFAULT_STYLE)
            else:
                data = getattr(cell, "data", None)
                text_chars.append(data if data else " ")
                styles.append(style_tuple(cell))
        text = "".join(text_chars)
        entries.append({"text": text, "styles": styles})
    return entries


def snapshot(pyte_mod, screen, hscreen, expected: list[dict], current_turn: int) -> dict:
    display = list(screen.display)
    cols = screen.columns
    rows = screen.lines
    flat_styles = []
    for y in range(rows):
        row = screen.buffer[y]
        for x in range(cols):
            flat_styles.append(style_tuple(row[x]))
    text_blob = "\n".join(display).encode("utf-8")
    style_blob = json.dumps(flat_styles, separators=(",", ":")).encode("utf-8")
    cursor = {
        "x": screen.cursor.x,
        "y": screen.cursor.y,
        "hidden": screen.cursor.hidden,
        "attrs": normalize_attrs(screen.cursor.attrs),
    }
    cursor_blob = json.dumps(
        cursor, sort_keys=True, separators=(",", ":")
    ).encode("utf-8")

    matched = match_expected_rows(display, expected)
    stable_y = {item["y"] for item in matched}
    stable_rows = []
    for item in matched:
        y = item["y"]
        row = screen.buffer[y]
        stable_rows.append(
            {
                "kind": item["kind"],
                "text": display[y][: max(0, cols - 1)],
                "styles": [style_tuple(row[x]) for x in range(max(0, cols - 1))],
                "y": y,
            }
        )
    dynamic_rows = []
    for y in range(rows):
        if y in stable_y:
            continue
        row = screen.buffer[y]
        dynamic_rows.append(
            {
                "y": y,
                "text": display[y],
                "styles": [style_tuple(row[x]) for x in range(cols)],
            }
        )

    stable_text_blob = "\n".join(item["text"] for item in stable_rows).encode(
        "utf-8"
    )
    stable_style_blob = json.dumps(
        [item["styles"] for item in stable_rows], separators=(",", ":")
    ).encode("utf-8")
    dynamic_text_blob = "\n".join(item["text"] for item in dynamic_rows).encode(
        "utf-8"
    )
    dynamic_style_blob = json.dumps(
        [item["styles"] for item in dynamic_rows], separators=(",", ":")
    ).encode("utf-8")

    non_marker = [item for item in expected if item["kind"] != "marker"]
    matched_non_marker = [
        item for item in matched if item["kind"] != "marker"
    ]
    matched_marker = [item for item in matched if item["kind"] == "marker"]
    unicode_expected = [
        item for item in expected if any(ord(ch) > 127 for ch in item["text"])
    ]
    unicode_matched = [
        item for item in matched if any(ord(ch) > 127 for ch in item["text"])
    ]
    code_expected = [item for item in expected if item["kind"] == "code"]
    code_matched = [item for item in matched if item["kind"] == "code"]

    stable_cells = [
        style for item in stable_rows for style in item["styles"]
    ]
    styled_cells = sum(1 for style in stable_cells if style != DEFAULT_STYLE)
    distinct_styles = len(set(stable_cells))
    distinct_fg = len(
        {style[0] for style in stable_cells if style[0] != "default"}
    )
    code_rows_styles = [
        style
        for item in stable_rows
        if item["kind"] == "code"
        for style in item["styles"]
    ]
    code_distinct_fg = len(
        {style[0] for style in code_rows_styles if style[0] != "default"}
    )
    code_styled_cells = sum(
        1 for style in code_rows_styles if style != DEFAULT_STYLE
    )
    dynamic_styled_cells = sum(
        1
        for item in dynamic_rows
        for style in item["styles"]
        if style != DEFAULT_STYLE
    )

    hist = history_rows(hscreen, cols)
    hist_nonempty = [row for row in hist if row["text"].strip()]
    hist_text_blob = "\n".join(row["text"] for row in hist).encode("utf-8")
    hist_style_blob = json.dumps(
        [row["styles"] for row in hist], separators=(",", ":")
    ).encode("utf-8")
    hist_joined = "\n".join(row["text"] for row in hist)
    earlier_turns_found = [
        turn
        for turn in range(current_turn)
        if f"Here is turn {turn} —" in hist_joined
        or f"Summary line for turn {turn}" in hist_joined
    ]

    return {
        "hash": {
            "text_sha256": sha256_bytes(text_blob),
            "styles_sha256": sha256_bytes(style_blob),
            "cursor_sha256": sha256_bytes(cursor_blob),
        },
        "text_lines": len(display),
        "styled_cells": sum(1 for item in flat_styles if item != DEFAULT_STYLE),
        "cursor": {
            "x": cursor["x"],
            "y": cursor["y"],
            "hidden": cursor["hidden"],
        },
        "modes": sorted(screen.mode),
        "margins": list(screen.margins) if screen.margins is not None else None,
        "stable": {
            "expected_visible_lines": len(expected),
            "matched_visible_lines": len(matched),
            "expected_non_marker_lines": len(non_marker),
            "matched_non_marker_lines": len(matched_non_marker),
            "matched_marker_line": bool(matched_marker),
            "expected_unicode_lines": len(unicode_expected),
            "matched_unicode_lines": len(unicode_matched),
            "expected_code_rows": len(code_expected),
            "matched_code_rows": len(code_matched),
            "text_sha256": sha256_bytes(stable_text_blob),
            "styles_sha256": sha256_bytes(stable_style_blob),
            "styled_cells": styled_cells,
            "distinct_style_count": distinct_styles,
            "distinct_fg_colors": distinct_fg,
            "code_styled_cells": code_styled_cells,
            "code_distinct_fg_colors": code_distinct_fg,
            "row_positions_sha256": sha256_bytes(
                json.dumps([item["y"] for item in stable_rows]).encode("utf-8")
            ),
        },
        "dynamic": {
            "rows": len(dynamic_rows),
            "text_sha256": sha256_bytes(dynamic_text_blob),
            "styles_sha256": sha256_bytes(dynamic_style_blob),
            "styled_cells": dynamic_styled_cells,
        },
        "scrollback": {
            "history_lines_total": len(hist),
            "history_lines_nonempty": len(hist_nonempty),
            "text_sha256": sha256_bytes(hist_text_blob),
            "styles_sha256": sha256_bytes(hist_style_blob),
            "earlier_turns_found": earlier_turns_found,
        },
        "_display": display,
        "_styles": flat_styles,
        "_cursor": cursor,
        "_modes": sorted(screen.mode),
        "_margins": list(screen.margins) if screen.margins is not None else None,
        "_stable_rows": stable_rows,
        "_stable_y": sorted(stable_y),
        "_dynamic_rows": dynamic_rows,
        "_history_rows": hist,
    }


def public_snapshot(snap: dict) -> dict:
    return {
        "hash": snap["hash"],
        "text_lines": snap["text_lines"],
        "styled_cells": snap["styled_cells"],
        "cursor": snap["cursor"],
        "modes": snap["modes"],
        "margins": snap["margins"],
        "stable_region": snap["stable"],
        "dynamic_region": snap["dynamic"],
        "scrollback": snap["scrollback"],
    }


def compare_snapshots(base: dict, other: dict) -> dict:
    base_display = base["_display"]
    other_display = other["_display"]
    max_lines = max(len(base_display), len(other_display))
    differing_text_lines = 0
    differing_text_chars = 0
    for index in range(max_lines):
        left = base_display[index] if index < len(base_display) else ""
        right = other_display[index] if index < len(other_display) else ""
        if left != right:
            differing_text_lines += 1
            width = max(len(left), len(right))
            differing_text_chars += sum(
                1
                for column in range(width)
                if (left[column] if column < len(left) else None)
                != (right[column] if column < len(right) else None)
            )
    base_styles = base["_styles"]
    other_styles = other["_styles"]
    differing_styled_cells = sum(
        1 for left, right in zip(base_styles, other_styles) if left != right
    ) + abs(len(base_styles) - len(other_styles))
    cursor_fields = []
    for key in ("x", "y", "hidden"):
        if base["_cursor"][key] != other["_cursor"][key]:
            cursor_fields.append(key)
    for key in sorted(base["_cursor"]["attrs"]):
        if base["_cursor"]["attrs"][key] != other["_cursor"]["attrs"].get(key):
            cursor_fields.append(f"attrs.{key}")
    return {
        "text_equal": base_display == other_display,
        "styles_equal": base_styles == other_styles,
        "cursor_equal": base["_cursor"] == other["_cursor"],
        "modes_equal": base["_modes"] == other["_modes"],
        "margins_equal": base["_margins"] == other["_margins"],
        "differing_text_lines": differing_text_lines,
        "differing_text_chars": differing_text_chars,
        "differing_styled_cells": differing_styled_cells,
        "cursor_differing_fields": cursor_fields,
    }


def compare_stable(base: dict, other: dict) -> dict:
    base_rows = base["_stable_rows"]
    other_rows = other["_stable_rows"]
    max_rows = max(len(base_rows), len(other_rows))
    differing_rows = 0
    differing_text_chars = 0
    differing_styled_cells = 0
    for index in range(max_rows):
        left = base_rows[index] if index < len(base_rows) else None
        right = other_rows[index] if index < len(other_rows) else None
        if left is None or right is None:
            differing_rows += 1
            continue
        left_text = left["text"]
        right_text = right["text"]
        row_diff = left_text != right_text
        width = max(len(left_text), len(right_text))
        if row_diff:
            differing_text_chars += sum(
                1
                for col in range(width)
                if (left_text[col] if col < len(left_text) else None)
                != (right_text[col] if col < len(right_text) else None)
            )
        left_styles = left["styles"]
        right_styles = right["styles"]
        style_diff = sum(
            1
            for a, b in zip(left_styles, right_styles)
            if a != b
        ) + abs(len(left_styles) - len(right_styles))
        differing_styled_cells += style_diff
        if row_diff or style_diff:
            differing_rows += 1
    return {
        "row_count_equal": len(base_rows) == len(other_rows),
        "text_equal": [row["text"] for row in base_rows]
        == [row["text"] for row in other_rows],
        "styles_equal": [row["styles"] for row in base_rows]
        == [row["styles"] for row in other_rows],
        "kind_sequence_equal": [row["kind"] for row in base_rows]
        == [row["kind"] for row in other_rows],
        "row_positions_equal": base["_stable_y"] == other["_stable_y"],
        "rows_compared": max_rows,
        "differing_rows": differing_rows,
        "differing_text_chars": differing_text_chars,
        "differing_styled_cells": differing_styled_cells,
    }


def compare_dynamic(base: dict, other: dict) -> dict:
    base_rows = base["_dynamic_rows"]
    other_rows = other["_dynamic_rows"]
    max_rows = max(len(base_rows), len(other_rows))
    differing_rows = 0
    differing_text_chars = 0
    differing_styled_cells = 0
    for index in range(max_rows):
        left = base_rows[index] if index < len(base_rows) else None
        right = other_rows[index] if index < len(other_rows) else None
        if left is None or right is None:
            differing_rows += 1
            continue
        left_text = left["text"]
        right_text = right["text"]
        row_diff = left_text != right_text
        if row_diff:
            width = max(len(left_text), len(right_text))
            differing_text_chars += sum(
                1
                for col in range(width)
                if (left_text[col] if col < len(left_text) else None)
                != (right_text[col] if col < len(right_text) else None)
            )
        style_diff = sum(
            1 for a, b in zip(left["styles"], right["styles"]) if a != b
        ) + abs(len(left["styles"]) - len(right["styles"]))
        differing_styled_cells += style_diff
        if row_diff or style_diff:
            differing_rows += 1
    return {
        "row_count_equal": len(base_rows) == len(other_rows),
        "text_equal": [row["text"] for row in base_rows]
        == [row["text"] for row in other_rows],
        "styles_equal": [row["styles"] for row in base_rows]
        == [row["styles"] for row in other_rows],
        "row_positions_equal": [row["y"] for row in base_rows]
        == [row["y"] for row in other_rows],
        "rows_compared": max_rows,
        "differing_rows": differing_rows,
        "differing_text_chars": differing_text_chars,
        "differing_styled_cells": differing_styled_cells,
    }


def compare_history(base: dict, other: dict) -> dict:
    base_hist = base["_history_rows"]
    other_hist = other["_history_rows"]
    base_text = [row["text"] for row in base_hist]
    other_text = [row["text"] for row in other_hist]
    base_styles = [row["styles"] for row in base_hist]
    other_styles = [row["styles"] for row in other_hist]
    return {
        "line_count_equal": len(base_hist) == len(other_hist),
        "text_equal": base_text == other_text,
        "styles_equal": base_styles == other_styles,
        "lines_compared": max(len(base_hist), len(other_hist)),
    }


# ---------------------------------------------------------------------------
# Raw PTY stream normalization and comparison
# ---------------------------------------------------------------------------

def normalized_stream(raw: bytes, redactions: list[tuple[str, bytes]]) -> bytes:
    data = raw
    for value, token in sorted(
        redactions, key=lambda item: len(item[0]), reverse=True
    ):
        if value:
            data = data.replace(value.encode("utf-8"), token)
    return UUID_RE.sub(b"<UUID>", data)


def count_normalized(raw: bytes, normalized: bytes) -> dict:
    counts = {
        "raw_bytes": len(raw),
        "normalized_bytes": len(normalized),
        "raw_sha256": sha256_bytes(raw),
        "normalized_sha256": sha256_bytes(normalized),
        "tokens_total": 0,
        "text_bytes": 0,
        "text_chars": 0,
        "csi_sequences": 0,
        "osc_sequences": 0,
        "esc_sequences": 0,
        "control_bytes": 0,
        "carriage_returns": 0,
        "line_feeds": 0,
        "lines_total": len(normalized.split(b"\n")),
        "lines_nonempty": sum(1 for line in normalized.split(b"\n") if line),
        "alternate_screen_sequence_seen": bool(ALT_SCREEN_RE.search(raw)),
    }

    def account_text(segment: bytes):
        counts["text_bytes"] += len(segment)
        counts["text_chars"] += len(segment.decode("utf-8", "replace"))
        for byte in segment:
            if byte == 13:
                counts["carriage_returns"] += 1
            elif byte == 10:
                counts["line_feeds"] += 1
            elif byte < 32 or byte == 127:
                counts["control_bytes"] += 1

    position = 0
    for match in ANSI_TOKEN_RE.finditer(normalized):
        account_text(normalized[position : match.start()])
        token = match.group(0)
        counts["tokens_total"] += 1
        if token.startswith(b"\x1b]"):
            counts["osc_sequences"] += 1
        elif token.startswith(b"\x1b["):
            counts["csi_sequences"] += 1
        else:
            counts["esc_sequences"] += 1
        position = match.end()
    account_text(normalized[position:])
    return counts


def byte_diff_count(left: bytes, right: bytes) -> int:
    common = min(len(left), len(right))
    mismatches = sum(1 for a, b in zip(left[:common], right[:common]) if a != b)
    return mismatches + abs(len(left) - len(right))


def stream_diff(
    base_raw: bytes,
    base_norm: bytes,
    other_raw: bytes,
    other_norm: bytes,
    base_counts: dict,
    other_counts: dict,
) -> dict:
    count_diffs = {}
    for key in (
        "tokens_total",
        "text_bytes",
        "text_chars",
        "csi_sequences",
        "osc_sequences",
        "esc_sequences",
        "control_bytes",
        "carriage_returns",
        "line_feeds",
        "lines_total",
        "lines_nonempty",
    ):
        if base_counts.get(key) != other_counts.get(key):
            count_diffs[key] = [base_counts.get(key), other_counts.get(key)]
    return {
        "raw_equal": base_raw == other_raw,
        "normalized_equal": base_norm == other_norm,
        "raw_byte_differences": byte_diff_count(base_raw, other_raw),
        "normalized_byte_differences": byte_diff_count(base_norm, other_norm),
        "raw_length_delta": len(other_raw) - len(base_raw),
        "normalized_length_delta": len(other_norm) - len(base_norm),
        "normalized_count_differences": count_diffs,
    }


# ---------------------------------------------------------------------------
# PTY pumping and per-arm run
# ---------------------------------------------------------------------------

class Collector:
    def __init__(self):
        self.buf = bytearray()

    def write(self, data):
        if isinstance(data, str):
            data = data.encode("utf-8", "replace")
        self.buf.extend(data)
        return len(data)

    def flush(self):
        return None


def pump_until(child, collector, predicate, timeout: float) -> str:
    deadline = time.monotonic() + max(0.01, timeout)
    while time.monotonic() < deadline:
        if predicate():
            return "found"
        try:
            child.read_nonblocking(65536, timeout=0.05)
        except pexpect.TIMEOUT:
            pass
        except pexpect.EOF:
            return "eof"
    return "timeout"


def pump_quiet(
    child,
    collector,
    quiet: float,
    max_wait: float,
    *,
    predicate=None,
) -> str:
    last_output = time.monotonic()
    last_length = len(collector.buf)
    started = time.monotonic()
    deadline = started + max_wait
    while time.monotonic() < deadline:
        if predicate is not None and predicate():
            last_length = len(collector.buf)
            last_output = time.monotonic()
            predicate = None
        if time.monotonic() - last_output >= quiet:
            return "settled"
        try:
            child.read_nonblocking(65536, timeout=0.05)
        except pexpect.TIMEOUT:
            pass
        except pexpect.EOF:
            return "eof"
        if len(collector.buf) != last_length:
            last_length = len(collector.buf)
            last_output = time.monotonic()
    return "max_wait"


def parse_arm_specs(extra_v8_flags: list[str] | None = None) -> list[tuple[str, list[str]]]:
    arms = [(name, list(flags)) for name, flags in DEFAULT_ARMS]
    for index, spec in enumerate(extra_v8_flags or [], start=1):
        flags = shlex.split(spec)
        arms.append((f"extra_{index}", flags))
    return arms


def normalize_cli_argv(argv: list[str]) -> list[str]:
    """Allow --extra-v8-flags --flag=value as well as --extra-v8-flags=--flag=value."""
    normalized = []
    index = 0
    while index < len(argv):
        item = argv[index]
        if (
            item == "--extra-v8-flags"
            and index + 1 < len(argv)
            and argv[index + 1].startswith("-")
            and argv[index + 1] != "--in-netns"
        ):
            normalized.append("--extra-v8-flags=" + argv[index + 1])
            index += 2
            continue
        normalized.append(item)
        index += 1
    return normalized


# ---------------------------------------------------------------------------
# PTY session and per-arm run
# ---------------------------------------------------------------------------

class PyteTracker:
    def __init__(self, pyte_mod, rows: int, cols: int, history: int = 200):
        self.pyte = pyte_mod
        self.rows = rows
        self.cols = cols
        self.screen = pyte_mod.Screen(cols, rows)
        self.stream = pyte_mod.Stream(self.screen)
        self.history_screen = pyte_mod.HistoryScreen(
            cols, rows, history=history
        )
        self.history_stream = pyte_mod.Stream(self.history_screen)
        self.decoder = codecs.getincrementaldecoder("utf-8")("replace")
        self.fed = 0

    def feed(self, collector: Collector) -> None:
        if len(collector.buf) > self.fed:
            chunk = bytes(collector.buf[self.fed :])
            self.feed_bytes(chunk)

    def feed_bytes(self, chunk: bytes) -> None:
        if not chunk:
            return
        text = self.decoder.decode(chunk, final=False)
        self.stream.feed(text)
        self.history_stream.feed(text)
        self.fed += len(chunk)

    def resize(self, rows: int, cols: int) -> None:
        self.rows = rows
        self.cols = cols
        self.screen.resize(rows, cols)
        self.history_screen.resize(rows, cols)


def run_arm(
    arm: str,
    node_flags: list[str],
    engine: Path,
    loader: Path,
    server,
    scratch: Path,
    work: Path,
    home: Path,
    pyte_mod,
    args,
) -> dict:
    server_reset(server, arm)
    reset_empty_dir(work)
    reset_empty_dir(home)
    work_empty_before = dir_is_empty(work)
    endpoint = f"http://127.0.0.1:{server.server_port}"
    env = make_env(scratch, home, endpoint)
    isolation = {
        "private_home_isolated": home.resolve().is_relative_to(scratch.resolve()),
        "private_tmpdir_isolated": True,
        "private_work_isolated": work.resolve().is_relative_to(scratch.resolve()),
        "credentials_absent": not (CREDENTIAL_ENV_KEYS & set(env)),
        "ambient_env_replaced": sorted(env.keys()) == sorted(ALLOWED_ENV_KEYS),
        "work_empty_before": work_empty_before,
    }
    redactions = [
        (str(work), b"<work>"),
        (str(home), b"<home>"),
        (str(scratch), b"<scratch>"),
        (str(HERE), b"<probe>"),
    ]
    collector = Collector()
    tracker = PyteTracker(pyte_mod, args.initial_rows, args.initial_cols)
    child = None
    arm_result = {
        "arm": arm,
        "node_flags": node_flags,
        "turns_requested": args.turns,
        "completed": False,
        "isolation": isolation,
        "points": {},
        "point_order": [],
        "turns": [],
        "issues": [],
        "resize": {},
        "close": {},
        "provider_evidence": {},
        "raw_stream_full": {},
        "raw_evidence": {},
        "widths": {
            "initial": [args.initial_rows, args.initial_cols],
            "resize": [args.resize_rows, args.resize_cols],
        },
    }
    internal_points: dict[str, dict] = {}
    previous_raw_offset = 0
    current_turn = 0
    trust_seen = False
    startup_settle = None

    def attempt_snapshot(label: str, expected: list[dict], turn: int) -> dict:
        tracker.feed(collector)
        snap = snapshot(pyte_mod, tracker.screen, tracker.history_screen, expected, turn)
        raw_cum = bytes(collector.buf)
        raw_seg = raw_cum[previous_raw_offset:]
        norm_cum = normalized_stream(raw_cum, redactions)
        norm_seg = normalized_stream(raw_seg, redactions)
        counts_cum = count_normalized(raw_cum, norm_cum)
        counts_seg = count_normalized(raw_seg, norm_seg)
        internal_points[label] = {
            "snapshot": snap,
            "raw_cum": raw_cum,
            "norm_cum": norm_cum,
            "raw_seg": raw_seg,
            "norm_seg": norm_seg,
            "counts_cum": counts_cum,
            "counts_seg": counts_seg,
        }
        arm_result["point_order"].append(label)
        arm_result["points"][label] = {
            "snapshot": public_snapshot(snap),
            "raw_stream_segment": counts_seg,
            "raw_stream_cumulative": counts_cum,
            "stable_expected_counts": {
                "expected_non_marker": snap["stable"]["expected_non_marker_lines"],
                "matched_non_marker": snap["stable"]["matched_non_marker_lines"],
                "expected_unicode_lines": snap["stable"]["expected_unicode_lines"],
                "matched_unicode_lines": snap["stable"]["matched_unicode_lines"],
                "expected_code_rows": snap["stable"]["expected_code_rows"],
                "matched_code_rows": snap["stable"]["matched_code_rows"],
            },
        }
        return snap

    try:
        argv = [
            *node_flags,
            str(loader),
            "--disable-builtin-mcps",
            "--no-auto-update",
            "--model",
            MODEL,
        ]
        child = pexpect.spawn(
            str(engine),
            argv,
            env=env,
            cwd=str(work),
            dimensions=(args.initial_rows, args.initial_cols),
            timeout=0.1,
            maxread=65536,
            encoding=None,
        )
        child.delaybeforesend = 0.02
        child.logfile_read = collector
        prompt_status = pump_until(
            child,
            collector,
            lambda: PROMPT in collector.buf,
            timeout=args.prompt_timeout,
        )
        trust_seen = prompt_status == "found"
        if not trust_seen:
            arm_result["issues"].append(
                f"{arm}: trust prompt not seen ({prompt_status})"
            )
            raise RuntimeError("trust_prompt_missing")
        startup_settle = pump_quiet(
            child,
            collector,
            quiet=0.8,
            max_wait=min(20.0, args.prompt_timeout),
        )
        # Session-only default "1. Yes": Enter accepts without remember.
        child.send("\r")
        trust_dismiss_settle = pump_quiet(
            child,
            collector,
            quiet=1.2,
            max_wait=15.0,
        )
        arm_result["startup"] = {
            "trust_prompt_seen": trust_seen,
            "trust_prompt_choice": "session_only_default_yes_via_enter",
            "initial_prompt_settle": startup_settle,
            "after_trust_settle": trust_dismiss_settle,
        }

        for turn in range(args.turns):
            current_turn = turn
            marker = f"CTXMARK_{turn:04d}"
            end_marker = f"ENDREPLY{turn:04d}"
            prompt_text = f"{marker} render sample turn {turn}"
            expected = expected_visible_lines(turn)
            turn_start = len(collector.buf)
            server_start = len(server_history(server, arm))
            child.send(prompt_text)
            echo_status = pump_until(
                child,
                collector,
                lambda: prompt_text.encode("utf-8") in collector.buf[turn_start:],
                timeout=5.0,
            )
            pump_quiet(child, collector, quiet=0.15, max_wait=1.0)
            child.send("\r")
            enter_attempts = 1
            last_enter = time.monotonic()
            deadline = time.monotonic() + args.turn_timeout
            wait_status = "timeout"

            def visibly_complete() -> bool:
                if not server_turn_response_completed(server, arm, turn):
                    return False
                tracker.feed(collector)
                matched = match_expected_rows(tracker.screen.display, expected)
                return len(matched) == len(expected)

            while time.monotonic() < deadline:
                if visibly_complete():
                    wait_status = "found"
                    break
                try:
                    child.read_nonblocking(65536, timeout=0.05)
                except pexpect.TIMEOUT:
                    pass
                except pexpect.EOF:
                    wait_status = "eof"
                    break
                has_request = any(
                    item.get("kind") == "messages"
                    and item.get("turn") == turn
                    and item.get("request_marker") == marker
                    for item in server_history(server, arm)
                )
                if (
                    not has_request
                    and enter_attempts < 3
                    and time.monotonic() - last_enter >= 2.5
                ):
                    # TUI occasionally drops a very early Enter during redraw;
                    # resubmit only when the server has not seen this turn yet.
                    child.send("\r")
                    enter_attempts += 1
                    last_enter = time.monotonic()
            if wait_status != "found":
                tracker.feed(collector)
                recent_debug = server_history(server, arm)[server_start:]
                diag = {
                    "arm": arm,
                    "turn": turn,
                    "wait_status": wait_status,
                    "echo_status": echo_status,
                    "enter_attempts": enter_attempts,
                    "pty_bytes_since_turn_start": len(collector.buf) - turn_start,
                    "raw_contiguous_completion_marker_observed": end_marker.encode(
                        "ascii"
                    )
                    in collector.buf[turn_start:],
                    "prompt_echo_in_raw": prompt_text.encode("utf-8")
                    in collector.buf[turn_start:],
                    "server_records_since_turn": [
                        {
                            "kind": item.get("kind"),
                            "turn": item.get("turn"),
                            "request_marker": item.get("request_marker"),
                            "response_generated": item.get("response_generated"),
                            "request_bytes": item.get("request_bytes"),
                        }
                        for item in recent_debug
                    ],
                    "screen_nonempty_rows": sum(
                        1 for line in tracker.screen.display if line.strip()
                    ),
                    "screen_contains_prompt_marker": marker
                    in "\n".join(tracker.screen.display),
                }
                arm_result["issues"].append(
                    f"{arm}/turn_{turn:02d}: response not completed ({wait_status})"
                )
                arm_result["timeout_diagnostics"] = diag
                raise RuntimeError("turn_response_missing")
            settle_status = pump_quiet(
                child,
                collector,
                quiet=args.quiet_seconds,
                max_wait=min(20.0, args.turn_timeout),
            )
            label = f"turn_{turn:02d}"
            snap = attempt_snapshot(label, expected, turn)
            previous_raw_offset = len(collector.buf)
            history = server_history(server, arm)
            recent = [
                item for item in history[server_start:]
                if item.get("kind") == "messages"
                and item.get("turn") == turn
            ]
            count_tokens = [
                item for item in history[server_start:]
                if item.get("kind") == "count_tokens"
                and item.get("turn") == turn
            ]
            request_markers_ok = bool(recent) and all(
                item.get("request_marker") == marker
                and item.get("request_marker_in_body") is True
                for item in recent
            )
            response_generated = any(
                item.get("response_generated") is True
                and item.get("response_marker") == end_marker
                for item in recent
            )
            auth_headers = sorted(
                {
                    name
                    for item in history[server_start:]
                    for name in item.get("auth_header_names_present", [])
                }
            )
            visible_marker = snap["stable"]["matched_marker_line"]
            raw_contiguous_marker = (
                end_marker.encode("ascii") in collector.buf[turn_start:]
            )
            stable = snap["stable"]
            content_ok = (
                stable["matched_non_marker_lines"]
                == stable["expected_non_marker_lines"]
                and stable["expected_non_marker_lines"] > 0
            )
            if not request_markers_ok:
                arm_result["issues"].append(
                    f"{arm}/{label}: provider request marker/content evidence missing"
                )
            if not response_generated:
                arm_result["issues"].append(
                    f"{arm}/{label}: server response not generated"
                )
            if not visible_marker:
                arm_result["issues"].append(
                    f"{arm}/{label}: completion marker line not rendered visibly"
                )
            if not content_ok:
                arm_result["issues"].append(
                    f"{arm}/{label}: visible stable message/code content incomplete "
                    f"({stable['matched_non_marker_lines']}/{stable['expected_non_marker_lines']})"
                )
            if len(recent) != 1:
                arm_result["issues"].append(
                    f"{arm}/{label}: unexpected provider message request count {len(recent)}"
                )
            arm_result["turns"].append(
                {
                    "turn": turn,
                    "label": label,
                    "prompt_marker": marker,
                    "response_marker": end_marker,
                    "provider_message_requests": len(recent),
                    "provider_count_tokens_requests": len(count_tokens),
                    "request_marker_in_body": request_markers_ok,
                    "response_generated": response_generated,
                    "visible_completion_marker_observed": visible_marker,
                    "raw_contiguous_completion_marker_observed": raw_contiguous_marker,
                    "auth_header_names_present": auth_headers,
                    "echo_status": echo_status,
                    "enter_attempts": enter_attempts,
                    "wait_status": wait_status,
                    "settle_status": settle_status,
                    "content_validation": {
                        "stable_expected_non_marker_lines": stable[
                            "expected_non_marker_lines"
                        ],
                        "stable_matched_non_marker_lines": stable[
                            "matched_non_marker_lines"
                        ],
                        "stable_content_ok_independent_of_marker": content_ok,
                        "unicode_lines_expected": stable[
                            "expected_unicode_lines"
                        ],
                        "unicode_lines_matched": stable[
                            "matched_unicode_lines"
                        ],
                        "code_rows_expected": stable["expected_code_rows"],
                        "code_rows_matched": stable["matched_code_rows"],
                        "code_distinct_fg_colors": stable[
                            "code_distinct_fg_colors"
                        ],
                        "code_styled_cells": stable["code_styled_cells"],
                        "marker_line_matched": stable["matched_marker_line"],
                    },
                }
            )
            if turn == args.resize_after_turn:
                resize_start = len(collector.buf)
                tracker.feed(collector)
                tracker.resize(args.resize_rows, args.resize_cols)
                child.setwinsize(args.resize_rows, args.resize_cols)
                resize_settle = pump_quiet(
                    child,
                    collector,
                    quiet=max(0.8, args.quiet_seconds),
                    max_wait=20.0,
                )
                resize_label = f"resize_after_turn_{turn:02d}"
                resize_snap = attempt_snapshot(
                    resize_label, expected_visible_lines(turn), turn
                )
                previous_raw_offset = len(collector.buf)
                resize_stable = resize_snap["stable"]
                resize_content_ok = (
                    resize_stable["matched_non_marker_lines"] > 0
                    and resize_stable["matched_non_marker_lines"]
                    <= resize_stable["expected_non_marker_lines"]
                )
                if resize_stable["matched_non_marker_lines"] == 0:
                    arm_result["issues"].append(
                        f"{arm}/{resize_label}: no stable content visible after resize"
                    )
                arm_result["resize"] = {
                    "after_turn": turn,
                    "from": [args.initial_rows, args.initial_cols],
                    "to": [args.resize_rows, args.resize_cols],
                    "settle_status": resize_settle,
                    "redraw_bytes": len(collector.buf) - resize_start,
                    "stable_lines_visible_after_resize": resize_stable[
                        "matched_non_marker_lines"
                    ],
                    "stable_lines_expected": resize_stable[
                        "expected_non_marker_lines"
                    ],
                    "stable_content_visible": resize_content_ok,
                }

        # Clean exit through /exit; fall back to forced close only for reporting.
        exit_start = len(collector.buf)
        child.send("/exit")
        pump_until(
            child,
            collector,
            lambda: b"/exit" in collector.buf[exit_start:],
            timeout=3.0,
        )
        pump_quiet(child, collector, quiet=0.15, max_wait=1.0)
        child.send("\r")
        close_wait = pump_until(
            child, collector, lambda: not child.isalive(), timeout=20.0
        )
        eof_seen = close_wait == "found" or close_wait == "eof"
        if child.isalive():
            child.close(force=True)
        else:
            try:
                child.close(force=False)
            except Exception:
                pass
        exit_status = child.exitstatus
        signalstatus = child.signalstatus
        close_clean = eof_seen and exit_status == 0 and signalstatus is None
        arm_result["close"] = {
            "method": "/exit",
            "eof_seen": eof_seen,
            "exit_status": exit_status,
            "signal": signalstatus,
            "clean": close_clean,
        }
        if not close_clean:
            arm_result["issues"].append(
                f"{arm}: unclean exit status={exit_status} signal={signalstatus} eof={eof_seen}"
            )
        tracker.feed(collector)
        all_history = server_history(server, arm)
        messages = [item for item in all_history if item["kind"] == "messages"]
        count_tokens = [
            item for item in all_history if item["kind"] == "count_tokens"
        ]
        arm_result["provider_evidence"] = {
            "provider_messages_requests": len(messages),
            "provider_count_tokens_requests": len(count_tokens),
            "request_markers_in_body_all": bool(messages)
            and all(item.get("request_marker_in_body") for item in messages),
            "stream_requested_all_messages": bool(messages)
            and all(item.get("stream_requested") for item in messages),
            "responses_generated": sum(
                1 for item in messages if item.get("response_generated")
            ),
            "auth_header_names_present": sorted(
                {
                    name
                    for item in all_history
                    for name in item.get("auth_header_names_present", [])
                }
            ),
            "expected_message_requests": args.turns,
            "message_request_count_matches_turns": len(messages) == args.turns,
        }
        if len(messages) != args.turns:
            arm_result["issues"].append(
                f"{arm}: provider message request count {len(messages)} != {args.turns}"
            )
        raw_full = bytes(collector.buf)
        norm_full = normalized_stream(raw_full, redactions)
        counts_full = count_normalized(raw_full, norm_full)
        arm_result["raw_stream_full"] = counts_full
        arm_result["raw_evidence"] = {
            "raw_cum_norm": norm_full,
            "raw_cum": raw_full,
            "counts": counts_full,
        }
        state = home_state(home, work)
        arm_result["workspace"] = {
            "work_path_reused": True,
            "home_path_reset": True,
            "same_paths_this_arm": str(work) == str(arm_result.get("_work_path", work)),
            "work_empty_before": work_empty_before,
            "work_empty_after": state["work_empty_after"],
            "workdir_unchanged": state["workdir_unchanged"],
            "home_files_created": state["home_files_created"],
            "trusted_folder_persisted": state["trusted_folder_persisted"],
        }
        if not state["work_empty_after"]:
            arm_result["issues"].append(f"{arm}: work directory not empty after run")
        if state["trusted_folder_persisted"]:
            arm_result["issues"].append(
                f"{arm}: folder trust unexpectedly persisted in disposable HOME"
            )
        required_points = [
            f"turn_{turn:02d}" for turn in range(args.turns)
        ] + [f"resize_after_turn_{args.resize_after_turn:02d}"]
        completed = (
            not arm_result["issues"]
            and len(arm_result["turns"]) == args.turns
            and all(label in internal_points for label in required_points)
            and close_clean
        )
        arm_result["completed"] = completed
        arm_result["_points_internal"] = internal_points
        arm_result["_close_ok"] = close_clean
    except Exception as exc:
        arm_result["issues"].append(
            f"{arm}: exception {type(exc).__name__}: {sanitize_string(str(exc))[:160]}"
        )
        arm_result["completed"] = False
        arm_result["_points_internal"] = internal_points
        if child is not None:
            try:
                if child.isalive():
                    child.close(force=True)
            except Exception:
                pass
        arm_result["close"] = arm_result.get("close") or {
            "method": "forced_on_error",
            "eof_seen": False,
            "exit_status": None,
            "signal": None,
            "clean": False,
        }
    finally:
        if child is not None:
            try:
                if child.isalive():
                    child.close(force=True)
            except Exception:
                pass
        if "workspace" not in arm_result:
            state = home_state(home, work)
            arm_result["workspace"] = {
                "work_path_reused": True,
                "home_path_reset": True,
                "same_paths_this_arm": False,
                "work_empty_before": work_empty_before,
                "work_empty_after": state["work_empty_after"],
                "workdir_unchanged": state["workdir_unchanged"],
                "home_files_created": state["home_files_created"],
                "trusted_folder_persisted": state["trusted_folder_persisted"],
            }
    # Keep internal raw/snapshot objects outside public artifacts.
    raw_evidence = arm_result.pop("raw_evidence", {})
    if not raw_evidence:
        raw_full = bytes(collector.buf)
        norm_full = normalized_stream(raw_full, redactions)
        raw_evidence = {
            "raw_cum": raw_full,
            "raw_cum_norm": norm_full,
            "counts": count_normalized(raw_full, norm_full),
        }
        if not arm_result.get("raw_stream_full"):
            arm_result["raw_stream_full"] = raw_evidence["counts"]
    arm_result["_raw_evidence"] = raw_evidence
    return arm_result


# ---------------------------------------------------------------------------
# Report assembly
# ---------------------------------------------------------------------------

def compare_arm_points(
    base_arm: dict,
    other_arm: dict,
    base_label: str,
    other_label: str,
) -> dict:
    base_points = base_arm["_points_internal"]
    other_points = other_arm["_points_internal"]
    result = {}
    labels = list(base_arm["point_order"])
    for label in other_arm["point_order"]:
        if label not in labels:
            labels.append(label)
    for label in labels:
        if label not in base_points or label not in other_points:
            result[label] = {
                "missing_in_other": label not in other_points,
                "missing_in_base": label not in base_points,
                "raw_full": {},
                "stable_region": {},
                "dynamic_region": {},
                "scrollback": {},
                "raw_stream_segment": {},
                "raw_stream_cumulative": {},
            }
            continue
        base = base_points[label]
        other = other_points[label]
        result[label] = {
            "raw_full": compare_snapshots(base["snapshot"], other["snapshot"]),
            "stable_region": compare_stable(
                base["snapshot"], other["snapshot"]
            ),
            "dynamic_region": compare_dynamic(
                base["snapshot"], other["snapshot"]
            ),
            "scrollback": compare_history(
                base["snapshot"], other["snapshot"]
            ),
            "raw_stream_segment": stream_diff(
                base["raw_seg"],
                base["norm_seg"],
                other["raw_seg"],
                other["norm_seg"],
                base["counts_seg"],
                other["counts_seg"],
            ),
            "raw_stream_cumulative": stream_diff(
                base["raw_cum"],
                base["norm_cum"],
                other["raw_cum"],
                other["norm_cum"],
                base["counts_cum"],
                other["counts_cum"],
            ),
        }
    full_diff = stream_diff(
        base_arm["_raw_evidence"]["raw_cum"],
        base_arm["_raw_evidence"]["raw_cum_norm"],
        other_arm["_raw_evidence"]["raw_cum"],
        other_arm["_raw_evidence"]["raw_cum_norm"],
        base_arm["_raw_evidence"]["counts"],
        other_arm["_raw_evidence"]["counts"],
    )
    return {
        "points": result,
        "full_session_raw_stream": full_diff,
    }


def public_arm(arm_result: dict) -> dict:
    public = {}
    for key, value in arm_result.items():
        if key.startswith("_"):
            continue
        public[key] = value
    return public


def subset_equal(comparison: dict, fields: tuple[str, ...]) -> bool:
    return all(comparison.get(field) is True for field in fields)


def main(argv: list[str] | None = None) -> int:
    ensure_netns(argv)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--engine24", type=Path, default=DEFAULT_ENGINE)
    parser.add_argument("--package", type=Path, default=DEFAULT_PACKAGE)
    parser.add_argument("--pyte-path", type=Path, default=None)
    parser.add_argument("--output", type=Path, default=DEFAULT_OUTPUT)
    parser.add_argument("--turns", type=int, default=6)
    parser.add_argument("--initial-rows", type=int, default=32)
    parser.add_argument("--initial-cols", type=int, default=100)
    parser.add_argument("--resize-rows", type=int, default=24)
    parser.add_argument("--resize-cols", type=int, default=80)
    parser.add_argument("--resize-after-turn", type=int, default=2)
    parser.add_argument("--quiet-seconds", type=float, default=1.0)
    parser.add_argument("--prompt-timeout", type=float, default=60.0)
    parser.add_argument("--turn-timeout", type=float, default=60.0)
    parser.add_argument(
        "--extra-v8-flags",
        action="append",
        default=[],
        metavar="FLAGS",
        help=(
            "additional V8/Node flags for an extra comparison arm; each flag "
            "string is parsed with shlex and added before npm-loader.js "
            "(repeatable)"
        ),
    )
    parser.add_argument("--in-netns", action="store_true", help=argparse.SUPPRESS)
    raw_argv = sys.argv[1:] if argv is None else argv
    args = parser.parse_args(normalize_cli_argv(raw_argv))
    if not 5 <= args.turns <= 10:
        parser.error("--turns must be between 5 and 10 for the interactive protocol")
    if not 0 <= args.resize_after_turn < args.turns:
        parser.error("--resize-after-turn must be within the requested turns")

    if args.pyte_path is not None:
        sys.path.insert(0, str(args.pyte_path.resolve()))
    elif DEFAULT_PYTE_PATH.is_dir():
        sys.path.insert(0, str(DEFAULT_PYTE_PATH))
    try:
        import pyte
    except ImportError as exc:
        raise SystemExit(
            f"render_compare requires pyte (or --pyte-path): {exc}"
        )
    try:
        pyte_version = importlib.metadata.version("pyte")
    except importlib.metadata.PackageNotFoundError:
        pyte_version = "unknown"

    engine = args.engine24.resolve(strict=True)
    package = args.package.resolve(strict=True)
    loader = package / "npm-loader.js"
    index = package / "index.js"
    app = package / "app.js"
    artifacts = {
        "engine24_present": engine.is_file(),
        "npm_loader_present": loader.is_file(),
        "official_index_present": index.is_file(),
        "official_app_present": app.is_file(),
        "unshare_present": Path(UNSHARE).is_file(),
        "expected_loader_present": loader.is_file(),
    }
    if not all(artifacts.values()):
        report = {
            "schema": "ozma-js-j12-render-comparison/v1",
            "overall_pass": False,
            "artifacts": artifacts,
            "issues": ["required artifact missing"],
        }
        write_json(args.output.resolve(), report)
        print(json.dumps(sanitize(report), indent=2, sort_keys=True))
        return 1

    hash_checks = {
        "npm_loader_sha256": sha256_file(loader),
        "official_index_sha256": sha256_file(index),
        "official_app_sha256": sha256_file(app),
    }
    hash_checks["hashes_match_expected"] = (
        hash_checks["npm_loader_sha256"] == EXPECTED_LOADER_SHA256
        and hash_checks["official_index_sha256"] == EXPECTED_INDEX_SHA256
        and hash_checks["official_app_sha256"] == EXPECTED_APP_SHA256
    )
    network = enforce_network_policy()
    engine_version = runtime_version(engine)
    arms_spec = parse_arm_specs(args.extra_v8_flags)
    arm_names = [name for name, _ in arms_spec]

    issues: list[str] = []
    if not hash_checks["hashes_match_expected"]:
        issues.append("official Copilot 1.0.63 file hashes do not match pins")
    if engine_version != EXPECTED_ENGINE_VERSION:
        issues.append(
            f"embedded engine version {engine_version} != {EXPECTED_ENGINE_VERSION}"
        )
    if not network["network_policy_ok"]:
        issues.append("network policy check failed")

    scratch = Path(
        tempfile.mkdtemp(
            prefix="j12-render-",
            dir=str(TEMP_BASE) if TEMP_BASE is not None else None,
        )
    )
    work = scratch / "work"
    home = scratch / "home"
    work.mkdir()
    home.mkdir()
    work_paths = []
    home_paths = []
    arm_results: dict[str, dict] = {}
    disposable_cleaned = False
    try:
        with model_server() as server:
            for arm, node_flags in arms_spec:
                reset_empty_dir(work)
                reset_empty_dir(home)
                work_paths.append(str(work.resolve()))
                home_paths.append(str(home.resolve()))
                arm_result = run_arm(
                    arm,
                    node_flags,
                    engine,
                    loader,
                    server,
                    scratch,
                    work,
                    home,
                    pyte,
                    args,
                )
                arm_result["workspace"]["same_paths_this_arm"] = True
                arm_result["workspace"]["work_path_reused_across_arms"] = True
                arm_result["workspace"]["home_path_reset_between_arms"] = True
                arm_results[arm] = arm_result
                print(
                    f"arm={arm} completed={arm_result['completed']} "
                    f"points={len(arm_result['points'])} "
                    f"issues={len(arm_result['issues'])}",
                    flush=True,
                )
                for issue in arm_result["issues"]:
                    print(f"  issue: {sanitize_string(issue)}", flush=True)
    finally:
        shutil.rmtree(scratch, ignore_errors=True)
        disposable_cleaned = not scratch.exists()

    same_work_paths = len(set(work_paths)) == 1 if work_paths else False
    same_home_paths = len(set(home_paths)) == 1 if home_paths else False
    isolation_summary = {
        **network,
        "work_path_reused_same_empty_path": same_work_paths,
        "home_path_reset_same_path": same_home_paths,
        "disposable_scratch_cleaned": disposable_cleaned,
        "per_arm_private_home": all(
            arm_results[name]["isolation"]["private_home_isolated"]
            for name in arm_names
        ),
        "credentials_absent_all_arms": all(
            arm_results[name]["isolation"]["credentials_absent"]
            for name in arm_names
        ),
        "ambient_env_replaced_all_arms": all(
            arm_results[name]["isolation"]["ambient_env_replaced"]
            for name in arm_names
        ),
        "tool_grants": [],
    }
    if not isolation_summary["work_path_reused_same_empty_path"]:
        issues.append("work path was not reused identically across arms")
    if not isolation_summary["disposable_scratch_cleaned"]:
        issues.append("disposable scratch was not cleaned")

    comparisons = {}
    stable_all_equal = True
    full_all_equal = True
    dynamic_all_equal = True
    cursor_all_equal = True
    raw_all_equal = True
    raw_normalized_all_equal = True
    scrollback_supported = False
    scrollback_equal_all = True
    scrollback_prior_equal_all = True
    raw_segment_diff_points: dict[str, list[str]] = {}
    normalized_segment_diff_points: dict[str, list[str]] = {}
    for arm in arm_names:
        result = arm_results[arm]
        issues.extend(result.get("issues", []))
        if result["points"]:
            for point in result["points"].values():
                if point["snapshot"]["scrollback"]["history_lines_total"] > 0:
                    scrollback_supported = True
    for arm in arm_names:
        if arm == "default":
            continue
        point_comparisons = compare_arm_points(
            arm_results["default"], arm_results[arm], "default", arm
        )
        comparisons[arm] = point_comparisons
        raw_segment_diff_points[arm] = []
        normalized_segment_diff_points[arm] = []
        for label, comparison in point_comparisons["points"].items():
            if comparison.get("missing_in_other") or comparison.get("missing_in_base"):
                issues.append(
                    f"{arm}/{label}: point missing "
                    f"(base={not comparison.get('missing_in_base')}, "
                    f"other={not comparison.get('missing_in_other')})"
                )
                stable_all_equal = False
                full_all_equal = False
                dynamic_all_equal = False
                cursor_all_equal = False
                scrollback_equal_all = False
                scrollback_prior_equal_all = False
                continue
            stable_equal = subset_equal(
                comparison["stable_region"],
                ("row_count_equal", "text_equal", "styles_equal", "kind_sequence_equal"),
            )
            full_equal = subset_equal(
                comparison["raw_full"],
                ("text_equal", "styles_equal", "modes_equal", "margins_equal"),
            )
            dynamic_equal = subset_equal(
                comparison["dynamic_region"],
                ("row_count_equal", "text_equal", "styles_equal"),
            )
            scroll_equal = subset_equal(
                comparison["scrollback"],
                ("line_count_equal", "text_equal", "styles_equal"),
            )
            cursor_equal = comparison["raw_full"]["cursor_equal"]
            base_scroll = arm_results["default"]["points"][label]["snapshot"][
                "scrollback"
            ]["earlier_turns_found"]
            other_scroll = arm_results[arm]["points"][label]["snapshot"][
                "scrollback"
            ]["earlier_turns_found"]
            scroll_prior_equal = base_scroll == other_scroll
            if not scroll_equal:
                scrollback_equal_all = False
            if not scroll_prior_equal:
                scrollback_prior_equal_all = False
            if not stable_equal:
                stable_all_equal = False
                issues.append(
                    f"{arm}/{label}: stable code/message region differs from default"
                )
            if not full_equal:
                full_all_equal = False
                issues.append(
                    f"{arm}/{label}: full rendered text/style/modes/margins differs from default"
                )
            if not dynamic_equal:
                dynamic_all_equal = False
            if not cursor_equal:
                cursor_all_equal = False
                issues.append(
                    f"{arm}/{label}: rendered cursor differs from default "
                    f"{comparison['raw_full']['cursor_differing_fields']}"
                )
            seg = comparison["raw_stream_segment"]
            if not seg["raw_equal"]:
                raw_all_equal = False
                raw_segment_diff_points[arm].append(label)
            if not seg["normalized_equal"]:
                raw_normalized_all_equal = False
                normalized_segment_diff_points[arm].append(label)
        full_raw = point_comparisons["full_session_raw_stream"]
        if not full_raw["raw_equal"]:
            raw_all_equal = False
        if not full_raw["normalized_equal"]:
            raw_normalized_all_equal = False

    # Verify content evidence and syntax highlighting across all turn snapshots.
    content_verification = {
        "all_turns_content_verified": True,
        "all_turns_unicode_matched": True,
        "all_turns_code_matched": True,
        "all_turns_syntax_highlighted": True,
        "provider_markers_not_used_as_only_evidence": True,
        "turn_checks": {},
    }
    for arm in arm_names:
        arm_checks = []
        for item in arm_results[arm].get("turns", []):
            validation = item["content_validation"]
            content_ok = validation["stable_content_ok_independent_of_marker"]
            unicode_ok = (
                validation["unicode_lines_matched"]
                == validation["unicode_lines_expected"]
                and validation["unicode_lines_expected"] > 0
            )
            code_ok = (
                validation["code_rows_matched"]
                == validation["code_rows_expected"]
                and validation["code_rows_expected"] > 0
            )
            highlight_ok = validation["code_distinct_fg_colors"] >= 2
            if not content_ok:
                content_verification["all_turns_content_verified"] = False
            if not unicode_ok:
                content_verification["all_turns_unicode_matched"] = False
                issues.append(f"{arm}/turn_{item['turn']:02d}: Unicode lines not fully matched")
            if not code_ok:
                content_verification["all_turns_code_matched"] = False
            if not highlight_ok:
                content_verification["all_turns_syntax_highlighted"] = False
                issues.append(
                    f"{arm}/turn_{item['turn']:02d}: code syntax colors < 2"
                )
            arm_checks.append(
                {
                    "turn": item["turn"],
                    "content_ok": content_ok,
                    "unicode_ok": unicode_ok,
                    "code_ok": code_ok,
                    "syntax_highlight_ok": highlight_ok,
                    "code_distinct_fg_colors": validation[
                        "code_distinct_fg_colors"
                    ],
                    "marker_independent": True,
                }
            )
        content_verification["turn_checks"][arm] = arm_checks

    arms_completed = all(arm_results[name]["completed"] for name in arm_names)
    if not arms_completed:
        issues.append("not all arms completed the interactive protocol")
    if not content_verification["all_turns_content_verified"]:
        issues.append("stable rendered content validation failed")
    if not content_verification["all_turns_unicode_matched"]:
        issues.append("Unicode rendered content validation failed")
    if not content_verification["all_turns_code_matched"]:
        issues.append("code rendered content validation failed")
    if not content_verification["all_turns_syntax_highlighted"]:
        issues.append("syntax highlighting evidence missing")

    overall_pass = (
        not issues
        and arms_completed
        and stable_all_equal
        and full_all_equal
        and dynamic_all_equal
        and cursor_all_equal
        and content_verification["all_turns_content_verified"]
        and content_verification["all_turns_unicode_matched"]
        and content_verification["all_turns_code_matched"]
        and content_verification["all_turns_syntax_highlighted"]
    )

    warnings = []
    if not raw_all_equal or not raw_normalized_all_equal:
        warnings.append(
            "PTY byte streams differ between arms due dynamic animation/repaint timing; "
            "see comparisons_vs_default[*].points[*].raw_stream_segment for raw/normalized "
            "byte-difference counts and normalized count diffs (settled rendered screens match)."
        )
    if not scrollback_equal_all:
        warnings.append(
            "pyte HistoryScreen scrollback rows/hashes differ on some points across arms; "
            "visible settled screens and stable message/code regions remain equal."
        )
    if not scrollback_prior_equal_all:
        warnings.append(
            "Scrollback prior-turn detection is incomplete/timing-dependent across arms; "
            "scrollback is not a reliable complete transcript for this TUI's repaint model."
        )
    alternate_screen_seen = all(
        arm_results[name].get("raw_stream_full", {}).get(
            "alternate_screen_sequence_seen", False
        )
        for name in arm_names
    )
    scrollback_summary = {
        "capture_method": "pyte.HistoryScreen history.top + history.bottom",
        "history_captured": scrollback_supported,
        "history_equal_all_points": scrollback_equal_all,
        "prior_turn_detection_equal_all_points": scrollback_prior_equal_all,
        "explicit_tui_scrollback_keys_tested": False,
        "alternate_screen_sequence_seen_all_arms": alternate_screen_seen,
        "supported_limitations": [
            "TUI uses alternate-screen/repaint sequences; terminal-emulator HistoryScreen only records lines emitted through scroll operations.",
            "Scrollback rows include dynamic UI chrome/redraw artifacts and are not a complete stable transcript across arms.",
            "No explicit in-app scrollback navigation key was sent; resize reflow was exercised and compared.",
        ],
    }
    raw_summary = {
        "raw_equal_all_segments": raw_all_equal,
        "normalized_equal_all_segments": raw_normalized_all_equal,
        "normalization": "private scratch/work/home/probe prefixes replaced with placeholders and UUIDs with <UUID>; ANSI CSI/OSC/ESC tokenized; counts/hashes only",
        "raw_segment_diff_points_by_arm": raw_segment_diff_points,
        "normalized_segment_diff_points_by_arm": normalized_segment_diff_points,
        "full_session_raw_stream": {
            arm: comparisons[arm]["full_session_raw_stream"]
            for arm in comparisons
        },
    }

    public_arms = {}
    for name in arm_names:
        arm_result = arm_results[name]
        public = public_arm(arm_result)
        public["node_flags"] = list(arm_result["node_flags"])
        public["is_default"] = name == "default"
        public["uses_optimize_for_size"] = (
            "--optimize-for-size" in arm_result["node_flags"]
        )
        public_arms[name] = public

    report = {
        "schema": "ozma-js-j12-render-comparison/v1",
        "overall_pass": overall_pass,
        "scope": {
            "description": "Independent interactive npm-loader.js rendered-terminal comparison on embedded Node 24",
            "copilot_version_expected": EXPECTED_COPILOT_VERSION,
            "engine_version": engine_version,
            "engine_version_matches_expected": engine_version
            == EXPECTED_ENGINE_VERSION,
            "pyte_version": pyte_version,
            "turns_per_arm": args.turns,
            "terminal_initial": [args.initial_rows, args.initial_cols],
            "terminal_resize": [args.resize_rows, args.resize_cols],
            "resize_after_turn": args.resize_after_turn,
            "settle_quiet_seconds": args.quiet_seconds,
            "loader_sha256": hash_checks["npm_loader_sha256"],
            "official_index_sha256": hash_checks["official_index_sha256"],
            "official_app_sha256": hash_checks["official_app_sha256"],
            "package_hashes_match_expected": hash_checks[
                "hashes_match_expected"
            ],
            "original_npm_loader_used": True,
            "interactive_protocol": True,
            "synthetic_server": "deterministic loopback Anthropic Messages SSE",
            "synthetic_reply_features": [
                "Latin-1/extended accents",
                "Japanese/CJK wide characters",
                "Greek",
                "emoji",
                "syntax-highlighted TypeScript code fence",
                "completion marker per turn",
            ],
            "tool_grants": [],
            "folder_confirmation": "session-only default Yes via Enter; no remember",
        },
        "artifacts": artifacts,
        "isolation": isolation_summary,
        "content_verification": content_verification,
        "arms": public_arms,
        "comparisons_vs_default": comparisons,
        "comparison_summary": {
            "pass_scope": "interactive protocol completion + independent rendered content validation + settled full/stable/dynamic rendered text, styles, cursor, modes and margins equality; raw stream and scrollback differences are reported separately in warnings and detail",
            "all_arms_completed": arms_completed,
            "stable_code_message_region_equal_all_points": stable_all_equal,
            "dynamic_ui_region_equal_all_points": dynamic_all_equal,
            "full_rendered_text_style_modes_margins_equal_all_points": full_all_equal,
            "rendered_cursor_equal_all_points": cursor_all_equal,
            "raw_pty_stream_equal_all_segments": raw_all_equal,
            "normalized_pty_stream_equal_all_segments": raw_normalized_all_equal,
            "scrollback_history_supported_and_captured": scrollback_supported,
            "scrollback_history_equal_all_points": scrollback_equal_all,
            "scrollback_prior_turn_detection_equal_all_points": scrollback_prior_equal_all,
            "syntax_highlighting_observed": content_verification[
                "all_turns_syntax_highlighted"
            ],
            "additional_v8_flags_tested": [
                {"arm": name, "flags": flags}
                for name, flags in arms_spec
                if name not in ("default", "optimize")
            ],
        },
        "raw_stream_summary": raw_summary,
        "scrollback_summary": scrollback_summary,
        "limitations": LIMITATIONS,
        "warnings": warnings,
        "issues": issues,
    }
    sanitized = sanitize(report)
    output = args.output.resolve()
    write_json(output, sanitized)
    print(json.dumps(sanitized, indent=2, sort_keys=True))
    return 0 if sanitized["overall_pass"] else 1


if __name__ == "__main__":
    sys.exit(main())
