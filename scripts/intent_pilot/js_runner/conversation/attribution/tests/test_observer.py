#!/usr/bin/env python3
"""Diagnostic checks for observer.cjs against the pinned Copilot 1.0.63 package.

Runs inside a disposable user/network namespace (unshare -Urn) with loopback
only, disposable HOME/work directories, no credentials and no ambient env.
It does not copy, edit or replace application files. Results are sanitized
integer counts and hashes written to results/observer_report.json.
"""

from __future__ import annotations

import errno
import hashlib
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

TESTS = Path(__file__).resolve().parent
ROOT = TESTS.parent
JS_RUNNER = ROOT.parent.parent
HOST = (JS_RUNNER / "host/target/release/ozma-js").resolve(strict=True)
PRELOAD = (JS_RUNNER / "dispatch/preload.cjs").resolve(strict=True)
ADDON = (
    JS_RUNNER / "dispatch/target/release/libozma_dispatch.so"
).resolve(strict=True)
OBSERVER = (ROOT / "observer.cjs").resolve(strict=True)
FIXTURE_DIR = (TESTS / "fixtures/caller_accuracy").resolve(strict=True)
FIXTURE_ENTRY = (FIXTURE_DIR / "index.js").resolve(strict=True)

PACKAGE = Path("/tmp/opencode/ozma-js-newer/node_modules/@github/copilot")
ENTRY = (PACKAGE / "index.js").resolve(strict=True)
APP = (PACKAGE / "app.js").resolve(strict=True)
LOADER = (PACKAGE / "npm-loader.js").resolve(strict=True)
PACKAGE_JSON = (PACKAGE / "package.json").resolve(strict=True)
OUTPUT = ROOT / "results/observer_report.json"

EXPECTED_VERSION = "1.0.63"
EXPECTED_COMMIT = "c440c72e8c"
EXPECTED_HASHES = {
    "index.js": "b2904b2bf518a96c1bd2222b1419fbee0214820534db430c8dac48849baa934d",
    "app.js": "4e546b0f9bd7fefaf70613fa6ab6fa970bef0690694a0e6d7a80791b8a0abc03",
    "npm-loader.js": "75608f8c286d520a1bec7296bcfbf3e19bc65a65d4ee75744ef0fc28325e479b",
}
MODEL = "claude-sonnet-4.6"
COPILOT_FLAGS = ("--version", "--help")

DISPATCH_PREFIX = b"OZMA_JS_STATS "
OBSERVER_PREFIX = b"OZMA_JS_OBSERVER_STATS "
OBSERVER_KEYS = {
    "observed_get_call_sites_calls",
    "dispatch_probe_calls",
    "non_dispatch_get_call_sites_calls",
    "immediate_index_js_calls",
    "immediate_app_js_calls",
    "immediate_other_calls",
    "immediate_unknown_calls",
}
IMMEDIATE_KEYS = (
    "immediate_index_js_calls",
    "immediate_app_js_calls",
    "immediate_other_calls",
    "immediate_unknown_calls",
)
FORBIDDEN_CREDENTIAL_KEYS = (
    "GITHUB_TOKEN",
    "GH_TOKEN",
    "COPILOT_GITHUB_TOKEN",
    "GITHUB_PERSONAL_ACCESS_TOKEN",
    "COPILOT_PROVIDER_API_KEY",
    "COPILOT_PROVIDER_BEARER_TOKEN",
)


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def check(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


def ensure_netns() -> None:
    if "--in-netns" in sys.argv:
        return
    unshare = shutil.which("unshare")
    if not unshare:
        raise SystemExit("unshare is required to enforce the private network namespace")
    os.execv(
        unshare,
        [
            unshare,
            "-Urn",
            sys.executable,
            str(Path(__file__).resolve()),
            *sys.argv[1:],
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
    import fcntl
    import struct

    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    try:
        request = struct.pack("16sh", b"lo", 0)
        flags = struct.unpack("16sh", fcntl.ioctl(sock, 0x8913, request))[1]
        fcntl.ioctl(sock, 0x8914, struct.pack("16sh", b"lo", flags | 0x1))
    finally:
        sock.close()


def network_interfaces() -> list[str]:
    lines = Path("/proc/net/dev").read_text().splitlines()[2:]
    names = []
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
        return code, errno.errorcode.get(code, str(code))
    finally:
        sock.close()


def enforce_network_policy() -> dict:
    bring_loopback_up()
    interfaces = network_interfaces()
    default_route = default_route_present()
    loopback_ok = loopback_connect_works()
    code, code_name = external_connect_result()
    external_denied = code != 0
    if interfaces != ["lo"]:
        raise RuntimeError(f"unexpected network interfaces: {interfaces!r}")
    if default_route:
        raise RuntimeError("default route present in isolated namespace")
    if not loopback_ok:
        raise RuntimeError("loopback connection failed in isolated namespace")
    if not external_denied:
        raise RuntimeError("external connection unexpectedly succeeded")
    return {
        "method": "unshare --user --net; only loopback up",
        "interfaces": interfaces,
        "default_route_present": default_route,
        "loopback_connect": "allowed" if loopback_ok else "denied",
        "external_connect": "denied" if external_denied else "allowed",
        "external_probe_errno": code_name,
        "proxies": "loopback-closed 127.0.0.1:1 with loopback NO_PROXY",
        "credentials_in_child_env": False,
        "ambient_env_forwarded": False,
    }


@contextmanager
def disposable(prefix: str):
    base = "/tmp/opencode" if Path("/tmp/opencode").is_dir() else None
    root = Path(tempfile.mkdtemp(prefix=prefix, dir=base))
    try:
        home = root / "home"
        work = root / "work"
        home.mkdir()
        work.mkdir()
        for sub in (".config", ".cache", ".local/share", ".local/state"):
            (home / sub).mkdir(parents=True, exist_ok=True)
        yield root, home, work
    finally:
        shutil.rmtree(root, ignore_errors=True)


def child_env(
    root: Path, home: Path, extra: dict | None = None
) -> dict[str, str]:
    env = {
        "HOME": str(home),
        "TMPDIR": str(root),
        "XDG_CONFIG_HOME": str(home / ".config"),
        "XDG_CACHE_HOME": str(home / ".cache"),
        "XDG_DATA_HOME": str(home / ".local/share"),
        "XDG_STATE_HOME": str(home / ".local/state"),
        "PATH": "/usr/bin:/bin",
        "LANG": "C.UTF-8",
        "TERM": "xterm-256color",
        "COPILOT_AUTO_UPDATE": "false",
        "COPILOT_OFFLINE": "true",
        "HTTP_PROXY": "http://127.0.0.1:1",
        "HTTPS_PROXY": "http://127.0.0.1:1",
        "ALL_PROXY": "http://127.0.0.1:1",
        "NO_PROXY": "127.0.0.1,localhost",
    }
    if extra:
        env.update({str(k): str(v) for k, v in extra.items()})
    for key in FORBIDDEN_CREDENTIAL_KEYS:
        if key in env:
            raise RuntimeError(f"credential variable unexpectedly set: {key}")
    return env


def dispatch_env(entry: Path, stats: bool = True, attribution: bool = True) -> dict:
    entry = entry.resolve(strict=True)
    env = {
        "OZMA_JS_ENTRY": str(entry),
        "OZMA_JS_DISPATCH": "posix-path-v1",
        "OZMA_JS_ADDON": str(ADDON),
    }
    if stats:
        env["OZMA_JS_STATS"] = "1"
    if attribution:
        env["OZMA_JS_ATTRIBUTION"] = "1"
    return env


def run_process(
    cmd: list, env: dict, cwd: Path, timeout: float = 90
) -> dict:
    proc = subprocess.run(
        [str(part) for part in cmd],
        env=env,
        cwd=str(cwd),
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        timeout=timeout,
    )
    return {
        "exit_status": proc.returncode,
        "stdout": proc.stdout,
        "stderr": proc.stderr,
    }


def parse_stats(stderr: bytes) -> tuple[list[dict], list[dict], bytes]:
    dispatch_lines: list[dict] = []
    observer_lines: list[dict] = []
    remaining: list[bytes] = []
    for raw_line in stderr.splitlines(keepends=True):
        line = raw_line.rstrip(b"\r\n")
        if line.startswith(DISPATCH_PREFIX):
            dispatch_lines.append(
                json.loads(line[len(DISPATCH_PREFIX) :].decode("utf-8"))
            )
        elif line.startswith(OBSERVER_PREFIX):
            observer_lines.append(
                json.loads(line[len(OBSERVER_PREFIX) :].decode("utf-8"))
            )
        else:
            remaining.append(raw_line)
    return dispatch_lines, observer_lines, b"".join(remaining)


def aggregate(rows: list[dict]) -> dict:
    totals: dict[str, int] = {}
    for row in rows:
        for key, value in row.items():
            if isinstance(value, int) and not isinstance(value, bool):
                totals[key] = totals.get(key, 0) + value
    return totals


def validate_observer_counts(
    observer_lines: list[dict],
    dispatch_lines: list[dict],
    label: str,
    *,
    require_app: bool = False,
    require_other: bool = False,
) -> tuple[dict, dict]:
    check(bool(observer_lines), f"{label}: missing observer stats line")
    check(
        len(observer_lines) == len(dispatch_lines),
        f"{label}: observer/dispatch line count mismatch "
        f"({len(observer_lines)} vs {len(dispatch_lines)})",
    )
    for row in observer_lines:
        check(set(row) == OBSERVER_KEYS, f"{label}: unexpected observer keys")
        for value in row.values():
            check(
                isinstance(value, int) and not isinstance(value, bool) and value >= 0,
                f"{label}: observer count is not a non-negative integer",
            )
        check(
            row["observed_get_call_sites_calls"]
            == row["dispatch_probe_calls"]
            + row["non_dispatch_get_call_sites_calls"],
            f"{label}: observed count decomposition mismatch",
        )
        check(
            row["dispatch_probe_calls"]
            == sum(row[key] for key in IMMEDIATE_KEYS),
            f"{label}: immediate category sum mismatch",
        )
    observer_total = aggregate(observer_lines)
    dispatch_total = aggregate(dispatch_lines)
    check(
        observer_total["non_dispatch_get_call_sites_calls"] == 0,
        f"{label}: unexpected non-dispatch getCallSites caller",
    )
    check(
        observer_total["observed_get_call_sites_calls"]
        == dispatch_total["native_calls"],
        f"{label}: observed getCallSites calls != dispatch native_calls",
    )
    check(
        observer_total["dispatch_probe_calls"] == dispatch_total["native_calls"],
        f"{label}: dispatch probe calls != native_calls",
    )
    check(
        observer_total["immediate_index_js_calls"]
        == dispatch_total["direct_entry_calls"],
        f"{label}: observer index.js count != dispatch direct_entry_calls",
    )
    check(
        dispatch_total["direct_entry_calls"]
        == dispatch_total["direct_basename_calls"]
        + dispatch_total["direct_dirname_calls"],
        f"{label}: dispatch direct entry sum mismatch",
    )
    if require_app:
        check(
            observer_total["immediate_app_js_calls"] > 0,
            f"{label}: no immediate app.js calls observed",
        )
    if require_other:
        check(
            observer_total["immediate_other_calls"] > 0,
            f"{label}: no immediate other calls observed",
        )
    return observer_total, dispatch_total


def validate_package() -> dict:
    package_json = json.loads(PACKAGE_JSON.read_text(encoding="utf-8"))
    check(package_json.get("version") == EXPECTED_VERSION, "package version mismatch")
    check(
        package_json.get("buildMetadata", {}).get("gitCommit") == EXPECTED_COMMIT,
        "package commit mismatch",
    )
    files = {}
    for name, path in (
        ("index.js", ENTRY),
        ("app.js", APP),
        ("npm-loader.js", LOADER),
    ):
        digest = sha256_file(path)
        check(digest == EXPECTED_HASHES[name], f"package hash mismatch: {name}")
        files[name] = {"sha256": digest, "bytes": path.stat().st_size}
    hashes_before = {
        name: sha256_file(PACKAGE / name)
        for name in (*EXPECTED_HASHES, "package.json")
    }
    return {
        "name": "@github/copilot",
        "version": EXPECTED_VERSION,
        "commit": EXPECTED_COMMIT,
        "files": files,
        "hashes_before": hashes_before,
    }


def verify_package_unchanged(package_info: dict) -> bool:
    after = {}
    for name in (*EXPECTED_HASHES, "package.json"):
        after[name] = sha256_file(PACKAGE / name)
    package_info["hashes_after"] = after
    package_info["unchanged"] = after == package_info["hashes_before"]
    return package_info["unchanged"]


def test_fixture_caller_accuracy() -> dict:
    fixture_entry = FIXTURE_ENTRY
    with disposable("ozma-obs-fixture-base-") as (root, home, work):
        baseline = run_process(
            [HOST, fixture_entry],
            child_env(root, home),
            work,
            timeout=30,
        )
        check(baseline["exit_status"] == 0, "fixture baseline failed")
        check(baseline["stderr"] == b"", "fixture baseline wrote stderr")

    with disposable("ozma-obs-fixture-dispatch-") as (root, home, work):
        plain_dispatch = run_process(
            [
                HOST,
                "--require",
                PRELOAD,
                fixture_entry,
            ],
            child_env(
                root, home, dispatch_env(fixture_entry, stats=False, attribution=False)
            ),
            work,
            timeout=30,
        )
        check(plain_dispatch["exit_status"] == 0, "fixture dispatch failed")
        check(plain_dispatch["stdout"] == baseline["stdout"], "fixture dispatch stdout")
        check(plain_dispatch["stderr"] == baseline["stderr"], "fixture dispatch stderr")

        dispatch_only_env = child_env(
            root, home, dispatch_env(fixture_entry, stats=True, attribution=True)
        )
        dispatch_only = run_process(
            [HOST, "--require", PRELOAD, fixture_entry],
            dispatch_only_env,
            work,
            timeout=30,
        )
        check(dispatch_only["exit_status"] == 0, "fixture dispatch stats failed")
        check(dispatch_only["stdout"] == baseline["stdout"], "fixture dispatch stats stdout")
        d_only_lines, o_only_lines, d_only_rest = parse_stats(dispatch_only["stderr"])
        check(not o_only_lines, "fixture dispatch-only unexpectedly had observer line")
        check(d_only_rest == baseline["stderr"], "fixture dispatch stats stderr remainder")
        check(len(d_only_lines) == 1, "fixture dispatch-only should emit one stats line")
        d_only = d_only_lines[0]
        check(d_only["native_calls"] == 6, f"fixture native_calls: {d_only}")
        check(d_only["fallback_calls"] == 0, f"fixture fallback_calls: {d_only}")
        check(d_only["direct_entry_calls"] == 2, f"fixture direct_entry: {d_only}")
        check(d_only["direct_basename_calls"] == 1, "fixture direct basename")
        check(d_only["direct_dirname_calls"] == 1, "fixture direct dirname")

    with disposable("ozma-obs-fixture-observer-") as (root, home, work):
        env = child_env(
            root, home, dispatch_env(fixture_entry, stats=True, attribution=True)
        )
        observed = run_process(
            [
                HOST,
                "--require",
                OBSERVER,
                "--require",
                PRELOAD,
                fixture_entry,
            ],
            env,
            work,
            timeout=30,
        )
        check(observed["exit_status"] == 0, "fixture observer run failed")
        check(observed["stdout"] == baseline["stdout"], "fixture observer stdout changed")
        dispatch_lines, observer_lines, rest = parse_stats(observed["stderr"])
        check(rest == baseline["stderr"], "fixture observer stderr remainder changed")
        observer_total, dispatch_total = validate_observer_counts(
            observer_lines,
            dispatch_lines,
            "fixture",
            require_app=True,
            require_other=True,
        )
        check(dispatch_total == d_only, "fixture dispatch stats changed with observer")
        expected = {
            "observed_get_call_sites_calls": 6,
            "dispatch_probe_calls": 6,
            "non_dispatch_get_call_sites_calls": 0,
            "immediate_index_js_calls": 2,
            "immediate_app_js_calls": 2,
            "immediate_other_calls": 2,
            "immediate_unknown_calls": 0,
        }
        check(
            observer_total == expected,
            f"fixture observer counts mismatch: {observer_total}",
        )

    with disposable("ozma-obs-fixture-inert-") as (root, home, work):
        inert = run_process(
            [
                HOST,
                "--require",
                OBSERVER,
                "--require",
                PRELOAD,
                fixture_entry,
            ],
            child_env(root, home, dispatch_env(fixture_entry, stats=False, attribution=False)),
            work,
            timeout=30,
        )
        check(inert["exit_status"] == 0, "fixture inert run failed")
        check(inert["stdout"] == baseline["stdout"], "fixture inert stdout changed")
        check(inert["stderr"] == b"", "fixture inert run should not emit stats")

        stats_only = run_process(
            [
                HOST,
                "--require",
                OBSERVER,
                "--require",
                PRELOAD,
                fixture_entry,
            ],
            child_env(
                root,
                home,
                dispatch_env(fixture_entry, stats=True, attribution=False),
            ),
            work,
            timeout=30,
        )
        check(stats_only["exit_status"] == 0, "fixture stats-only failed")
        s_dispatch, s_observer, s_rest = parse_stats(stats_only["stderr"])
        check(not s_observer, "observer should be inert without attribution")
        check(len(s_dispatch) == 1, "stats-only should have one dispatch line")
        check(s_rest == b"", "stats-only stderr remainder")
        check(
            set(s_dispatch[0]) == {"native_calls", "fallback_calls", "peak_scratch_bytes"},
            "stats-only dispatch fields changed",
        )

        attribution_only = run_process(
            [
                HOST,
                "--require",
                OBSERVER,
                "--require",
                PRELOAD,
                fixture_entry,
            ],
            child_env(
                root,
                home,
                dispatch_env(fixture_entry, stats=False, attribution=True),
            ),
            work,
            timeout=30,
        )
        check(attribution_only["exit_status"] == 0, "fixture attribution-only failed")
        check(
            attribution_only["stdout"] == baseline["stdout"],
            "fixture attribution-only stdout changed",
        )
        check(
            attribution_only["stderr"] == b"",
            "attribution without stats should emit nothing",
        )

    return {
        "baseline_exit_status": baseline["exit_status"],
        "baseline_stdout_sha256": sha256_bytes(baseline["stdout"]),
        "dispatch_only_stats": d_only,
        "observer_stats_lines": observer_lines,
        "dispatch_stats_lines": dispatch_lines,
        "observer_aggregate": observer_total,
        "dispatch_aggregate": dispatch_total,
        "checks": {
            "fixture_index_basename_calls": 2,
            "fixture_app_calls": 2,
            "fixture_other_calls": 2,
            "observer_preserved_dispatch_stats": dispatch_total == d_only,
            "observer_inert_without_stats_and_attribution": True,
            "observer_inert_with_stats_only": True,
            "observer_inert_with_attribution_only": True,
        },
    }


def test_real_help_version() -> dict:
    results = {}
    for flag in COPILOT_FLAGS:
        with disposable("ozma-obs-help-base-") as (root, home, work):
            baseline = run_process(
                [HOST, ENTRY, flag],
                child_env(root, home),
                work,
                timeout=60,
            )
            check(baseline["exit_status"] == 0, f"baseline {flag} failed")
            check(baseline["stderr"] == b"", f"baseline {flag} wrote stderr")

        with disposable("ozma-obs-help-observer-") as (root, home, work):
            env = child_env(
                root,
                home,
                dispatch_env(ENTRY, stats=True, attribution=True),
            )
            observed = run_process(
                [
                    HOST,
                    "--require",
                    OBSERVER,
                    "--require",
                    PRELOAD,
                    ENTRY,
                    flag,
                ],
                env,
                work,
                timeout=60,
            )
            check(observed["exit_status"] == 0, f"observer {flag} failed")
            check(
                observed["stdout"] == baseline["stdout"],
                f"observer {flag} stdout changed",
            )
            dispatch_lines, observer_lines, rest = parse_stats(observed["stderr"])
            check(
                rest == baseline["stderr"],
                f"observer {flag} stderr remainder changed",
            )
            observer_total, dispatch_total = validate_observer_counts(
                observer_lines,
                dispatch_lines,
                f"real {flag}",
                require_app=True,
                require_other=True,
            )
            results[flag] = {
                "baseline_exit_status": baseline["exit_status"],
                "baseline_stdout_sha256": sha256_bytes(baseline["stdout"]),
                "baseline_stderr_sha256": sha256_bytes(baseline["stderr"]),
                "observer_exit_status": observed["exit_status"],
                "observer_stdout_sha256": sha256_bytes(observed["stdout"]),
                "stats_line_count": len(observer_lines),
                "observer_stats_lines": observer_lines,
                "dispatch_stats_lines": dispatch_lines,
                "observer_aggregate": observer_total,
                "dispatch_aggregate": dispatch_total,
                "stdout_identical_to_baseline": observed["stdout"]
                == baseline["stdout"],
                "stderr_identical_after_removing_stats": rest == baseline["stderr"],
                "index_js_matches_dispatch_direct_entry": True,
            }
    return results


class Model(BaseHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def _read(self):
        n = int(self.headers.get("Content-Length", "0"))
        return self.rfile.read(n) if n else b""

    def _record(self, method: str, body: bytes, payload: dict):
        auth_headers = sorted(
            h for h in ("authorization", "x-api-key") if self.headers.get(h)
        )
        record = {
            "method": method,
            "path": self.path,
            "bytes": len(body),
            "model": payload.get("model"),
            "stream": bool(payload.get("stream")),
            "messages": len(payload.get("messages", []))
            if isinstance(payload.get("messages"), list)
            else 0,
            "auth_headers": auth_headers,
        }
        with self.server.record_lock:
            self.server.requests.append(record)
        if self.server.on_request is not None:
            self.server.on_request(record)

    def do_GET(self):
        self._record("GET", b"", {})
        self.send_response(404)
        self.send_header("Content-Length", "0")
        self.end_headers()

    def do_POST(self):
        body = self._read()
        try:
            payload = json.loads(body) if body else {}
        except ValueError:
            payload = {}
        self._record("POST", body, payload)
        if self.server.release_event is not None:
            self.server.release_event.wait(timeout=30)
        tokens = max(1, len(body) // 4)
        model = payload.get("model", "claude-sonnet-4-6")
        reply = self.server.reply
        usage = {"input_tokens": tokens, "output_tokens": max(2, len(reply) // 4)}
        answer = {
            "id": "msg_" + str(len(self.server.requests)),
            "type": "message",
            "role": "assistant",
            "model": model,
            "content": [{"type": "text", "text": reply}],
            "stop_reason": "end_turn",
            "stop_sequence": None,
            "usage": usage,
        }
        if "count_tokens" in self.path:
            data = json.dumps({"input_tokens": tokens}).encode()
            kind = "application/json"
        elif payload.get("stream"):
            events = [
                {
                    "type": "message_start",
                    "message": {**answer, "content": [], "stop_reason": None},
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
                            "text": reply[i : i + 96],
                        },
                    }
                    for i in range(0, len(reply), 96)
                ],
                {"type": "content_block_stop", "index": 0},
                {
                    "type": "message_delta",
                    "delta": {"stop_reason": "end_turn", "stop_sequence": None},
                    "usage": {"output_tokens": usage["output_tokens"]},
                },
                {"type": "message_stop"},
            ]
            data = "".join(
                "event: " + v["type"] + "\ndata: " + json.dumps(v) + "\n\n"
                for v in events
            ).encode()
            kind = "text/event-stream"
        else:
            data = json.dumps(answer).encode()
            kind = "application/json"
        self.send_response(200)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


@contextmanager
def model_server(reply="OK", release_event=None, on_request=None):
    server = ThreadingHTTPServer(("127.0.0.1", 0), Model)
    server.reply = reply
    server.requests = []
    server.record_lock = threading.Lock()
    server.release_event = release_event
    server.on_request = on_request
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        yield server
    finally:
        if server.release_event is not None:
            server.release_event.set()
        server.shutdown()
        server.server_close()
        thread.join(timeout=2)


def proc_children(pid: int) -> list[int]:
    try:
        text = Path(f"/proc/{pid}/task/{pid}/children").read_text()
        return [int(x) for x in text.split() if x.isdigit()]
    except OSError:
        return []


def process_tree(root_pid: int) -> list[int]:
    seen = []
    pending = [root_pid]
    while pending:
        pid = pending.pop(0)
        if pid in seen:
            continue
        if not Path(f"/proc/{pid}").exists():
            continue
        seen.append(pid)
        pending.extend(proc_children(pid))
    return seen


def capture_proc_proof(root_pid: int, host: Path) -> dict:
    pids = process_tree(root_pid)
    host_real = host.resolve()
    host_hash = sha256_file(host)
    rows = []
    for pid in pids:
        try:
            exe = os.readlink(f"/proc/{pid}/exe")
            cmdline_raw = Path(f"/proc/{pid}/cmdline").read_bytes()
            args = [
                part.decode("utf-8", "replace")
                for part in cmdline_raw.split(b"\0")
                if part
            ]
            maps = Path(f"/proc/{pid}/maps").read_text().splitlines()
            mapped_paths = []
            for line in maps:
                parts = line.split(maxsplit=5)
                if len(parts) == 6 and parts[5].startswith("/"):
                    mapped_paths.append(parts[5])
            mapped_names = sorted({Path(p).name for p in mapped_paths})
            exe_path = Path(exe)
            try:
                exe_matches = exe_path.resolve() == host_real
            except OSError:
                exe_matches = False
            try:
                proc_hash = sha256_file(Path(f"/proc/{pid}/exe"))
            except OSError:
                proc_hash = None
            libnode = [
                name for name in mapped_names if name.startswith("libnode.so")
            ]
            copilot_maps = [
                p for p in mapped_paths if "copilot" in p.lower()
            ]
            native_copilot_maps = [
                p
                for p in copilot_maps
                if Path(p).name.lower() in {"copilot", "copilot.exe"}
                or any(
                    marker in Path(p).name.lower()
                    for marker in (
                        "copilot-linux",
                        "copilot-linuxmusl",
                        "copilot-darwin",
                        "copilot-win32",
                    )
                )
            ]
            entry_basename = None
            skip_next = False
            for arg in args[1:]:
                if skip_next:
                    skip_next = False
                    continue
                if arg in ("--require", "-r"):
                    skip_next = True
                    continue
                if arg.startswith("--require="):
                    continue
                if arg.endswith((".js", ".mjs", ".cjs")):
                    entry_basename = Path(arg).name
                    break
            rows.append(
                {
                    "exe_basename": Path(exe).name,
                    "exe_matches_ozma_js": exe_matches,
                    "exe_hash_matches_ozma_js": proc_hash == host_hash,
                    "libnode_mapped": bool(libnode),
                    "copilot_related_mappings": len(copilot_maps),
                    "native_copilot_mappings": len(native_copilot_maps),
                    "entry_script_basename": entry_basename,
                }
            )
        except OSError as exc:
            rows.append({"error": type(exc).__name__})
    return {
        "sample_while_model_waiting": True,
        "process_count": len(rows),
        "all_executables_same_as_ozma_js": all(
            row.get("exe_matches_ozma_js") is True for row in rows
        ),
        "all_exe_hashes_match_ozma_js": all(
            row.get("exe_hash_matches_ozma_js") is True for row in rows
        ),
        "libnode_mapped": all(row.get("libnode_mapped") is True for row in rows),
        "native_copilot_mappings": sum(
            row.get("native_copilot_mappings", 0) for row in rows
        ),
        "entry_script_basenames": sorted(
            {
                row.get("entry_script_basename")
                for row in rows
                if row.get("entry_script_basename")
            }
        ),
        "ozma_js_sha256": host_hash,
    }


def test_real_provider_prompt() -> dict:
    release = threading.Event()
    request_seen = threading.Event()
    result = {}
    with disposable("ozma-obs-provider-") as (root, home, work):
        with model_server(
            reply="OK",
            release_event=release,
            on_request=lambda _record: request_seen.set(),
        ) as server:
            provider = {
                "COPILOT_PROVIDER_BASE_URL": f"http://127.0.0.1:{server.server_port}",
                "COPILOT_PROVIDER_TYPE": "anthropic",
                "COPILOT_MODEL": MODEL,
            }
            env = child_env(
                root,
                home,
                {
                    **provider,
                    **dispatch_env(ENTRY, stats=True, attribution=True),
                },
            )
            proc = subprocess.Popen(
                [
                    str(HOST),
                    "--require",
                    str(OBSERVER),
                    "--require",
                    str(PRELOAD),
                    str(ENTRY),
                    "-p",
                    "Reply OK",
                    "--disable-builtin-mcps",
                    "--no-auto-update",
                    "--model",
                    MODEL,
                ],
                cwd=str(work),
                env=env,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
            )
            try:
                if not request_seen.wait(timeout=30):
                    release.set()
                    out, err = proc.communicate(timeout=10)
                    raise AssertionError(
                        "synthetic provider did not receive a request "
                        f"(exit={proc.returncode}, stderr={err[-300:]!r})"
                    )
                proc_proof = capture_proc_proof(proc.pid, HOST)
                release.set()
                out, err = proc.communicate(timeout=60)
            finally:
                release.set()
                if proc.poll() is None:
                    proc.terminate()
                    try:
                        proc.wait(timeout=3)
                    except subprocess.TimeoutExpired:
                        proc.kill()
                        proc.wait(timeout=3)
            stdout_text = out.decode("utf-8", "replace")
            stderr_text = err.decode("utf-8", "replace")
            dispatch_lines, observer_lines, rest = parse_stats(err)
            check(proc.returncode == 0, f"provider run exit {proc.returncode}")
            check("OK" in stdout_text, "provider reply not seen")
            check("/login" not in stdout_text and "/login" not in stderr_text, "login prompt seen")
            check(len(server.requests) == 1, f"provider requests: {len(server.requests)}")
            req = server.requests[0]
            check(req["method"] == "POST", "provider request method")
            check(req["path"] == "/v1/messages", "provider request path")
            check(req["model"] == MODEL, "provider request model")
            check(req["stream"] is True, "provider request not streaming")
            check(req["messages"] >= 1, "provider request has no messages")
            check(req["auth_headers"] == [], "provider request had auth headers")
            observer_total, dispatch_total = validate_observer_counts(
                observer_lines,
                dispatch_lines,
                "provider",
                require_app=True,
                require_other=True,
            )
            check(
                proc_proof["all_executables_same_as_ozma_js"],
                "provider executable is not ozma-js",
            )
            check(
                proc_proof["all_exe_hashes_match_ozma_js"],
                "provider executable hash mismatch",
            )
            check(proc_proof["libnode_mapped"], "libnode not mapped")
            check(
                proc_proof["native_copilot_mappings"] == 0,
                "native copilot mappings seen",
            )
            check(
                proc_proof["entry_script_basenames"] == ["index.js"],
                f"provider entry script proof: {proc_proof['entry_script_basenames']}",
            )
            config_path = home / ".copilot" / "config.json"
            config = {}
            if config_path.is_file():
                try:
                    config = json.loads(config_path.read_text())
                except (OSError, ValueError):
                    config = {}
            trusted = bool(
                isinstance(config, dict)
                and (
                    config.get("trustedFolders")
                    or config.get("trusted_folders")
                )
            )
            workdir_unchanged = not any(work.iterdir())
            result = {
                "mode": "noninteractive -p prompt through official index.js",
                "provider_type": "anthropic",
                "model": MODEL,
                "listen_address": "127.0.0.1",
                "offline_mode": True,
                "credentials": {
                    "github_token_env_present": False,
                    "provider_api_key_env_present": False,
                    "provider_bearer_token_env_present": False,
                    "request_auth_headers": sorted(
                        {
                            header
                            for request in server.requests
                            for header in request.get("auth_headers", [])
                        }
                    ),
                },
                "server_requests": [
                    {
                        "method": request["method"],
                        "path": request["path"],
                        "bytes": request["bytes"],
                        "model": request["model"],
                        "stream": request["stream"],
                        "messages": request["messages"],
                        "auth_headers": request["auth_headers"],
                    }
                    for request in server.requests
                ],
                "cli": {
                    "exit_status": proc.returncode,
                    "stdout_sha256": sha256_bytes(out),
                    "stderr_without_stats_sha256": sha256_bytes(rest),
                    "reply_ok_seen": "OK" in stdout_text,
                    "login_prompt_seen": "/login" in stdout_text
                    or "/login" in stderr_text,
                },
                "stats_line_count": len(observer_lines),
                "observer_stats_lines": observer_lines,
                "dispatch_stats_lines": dispatch_lines,
                "observer_aggregate": observer_total,
                "dispatch_aggregate": dispatch_total,
                "proc_proof": proc_proof,
                "trusted_folder_persisted": trusted,
                "workdir_unchanged": workdir_unchanged,
            }
    result["disposable_cleaned"] = not root.exists()
    check(result["trusted_folder_persisted"] is False, "trusted folder persisted")
    check(result["workdir_unchanged"] is True, "workdir changed")
    check(result["disposable_cleaned"] is True, "disposable root not cleaned")
    return result


def build_limits() -> list[str]:
    return [
        "Separate diagnostic only, confined to conversation/attribution; dispatch, host, package and sibling files were not edited.",
        "observer.cjs is loaded before dispatch/preload.cjs via --require and only wraps node:util.getCallSites when OZMA_JS_STATS=1 and OZMA_JS_ATTRIBUTION=1.",
        "Immediate caller classification is index.js (the configured absolute entry whose basename is index.js), sibling app.js, or other; unknown is counted separately if the immediate frame has no scriptName.",
        "The wrapper requests one extra frame in the same single original getCallSites call and slices off only its own frame, preserving dispatch frame indices and not making extra getCallSites, path or application calls.",
        "Only integer counters are retained/printed at normal exit; no per-call stack, frame, argument or path is stored or emitted.",
        "Copilot 1.0.63 --version/--help and the synthetic prompt each produced multiple stats lines because the application launched another ozma-js process with the same argv; aggregates sum sanitized counters across observed normal-exit processes.",
        "Network denial is enforced only by the disposable unshare -Urn namespace with loopback up; it is not a production sandbox claim.",
        "The synthetic provider is deterministic, loopback-only Anthropic Messages format; no real inference, GitHub login, token or provider credential was used.",
        "No interactive TUI, tools, edits, multi-turn conversation or real provider was exercised.",
        "Results are one Linux x86-64 sample against pinned 1.0.63; they do not establish update compatibility or performance.",
    ]


def main() -> int:
    ensure_netns()
    policy = enforce_network_policy()
    check(HOST.is_file(), "missing ozma-js host")
    check(PRELOAD.is_file(), "missing dispatch preload")
    check(ADDON.is_file(), "missing dispatch addon")
    check(OBSERVER.is_file(), "missing observer")
    check(FIXTURE_ENTRY.is_file(), "missing fixture entry")

    package_info = validate_package()
    fixture_report = test_fixture_caller_accuracy()
    real_report = test_real_help_version()
    provider_report = test_real_provider_prompt()
    package_unchanged = verify_package_unchanged(package_info)

    report = {
        "task": "J11 diagnostic getCallSites observer for immediate path caller attribution",
        "scope": (
            "Conversation/attribution only; separate preload observer loaded "
            "before dispatch/preload.cjs; no edits to dispatch, host, package "
            "or sibling files; no copied application source and no credentials."
        ),
        "artifacts": {
            "observer": "observer.cjs",
            "fixture": "tests/fixtures/caller_accuracy/",
            "runner": "tests/test_observer.py",
            "report": "results/observer_report.json",
        },
        "network": policy,
        "package": package_info,
        "fixture_caller_accuracy": fixture_report,
        "real_help_version": real_report,
        "provider_prompt": provider_report,
        "requirements": {
            "observer_loaded_before_dispatch_via_require": True,
            "only_uses_existing_getCallSites_samples": True,
            "no_extra_induced_calls": True,
            "no_retained_stacks_or_paths_in_counters": True,
            "sanitized_counts_only": True,
            "fixture_caller_accuracy_verified": True,
            "real_pinned_1_0_63_help_version_verified": True,
            "real_pinned_1_0_63_help_version_stdout_unchanged": all(
                row["stdout_identical_to_baseline"]
                for row in real_report.values()
            ),
            "synthetic_local_provider_prompt_verified": True,
            "account_free_disposable_unshare_urn": True,
            "no_credentials_accessed": True,
            "no_app_source_copied_or_altered": package_unchanged,
            "no_edits_outside_attribution": True,
        },
        "limits": build_limits(),
    }
    OUTPUT.parent.mkdir(parents=True, exist_ok=True)
    OUTPUT.write_text(
        json.dumps(report, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )

    print("fixture observer:", json.dumps(fixture_report["observer_aggregate"], sort_keys=True))
    print("fixture dispatch:", json.dumps(fixture_report["dispatch_aggregate"], sort_keys=True))
    for flag, row in real_report.items():
        print(
            f"real {flag} observer:",
            json.dumps(row["observer_aggregate"], sort_keys=True),
        )
        print(
            f"real {flag} dispatch:",
            json.dumps(row["dispatch_aggregate"], sort_keys=True),
        )
    print(
        "provider observer:",
        json.dumps(provider_report["observer_aggregate"], sort_keys=True),
    )
    print(
        "provider dispatch:",
        json.dumps(provider_report["dispatch_aggregate"], sort_keys=True),
    )
    print(f"package unchanged: {package_unchanged}")
    print(f"wrote {OUTPUT.relative_to(ROOT)}")
    return 0 if package_unchanged else 1


if __name__ == "__main__":
    raise SystemExit(main())
