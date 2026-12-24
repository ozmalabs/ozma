#!/usr/bin/env python3
"""J11 recovery probes for the unchanged Copilot 1.0.63 direct JS entry.

Runs only under ``../../host/target/release/ozma-js`` and a local Node 22
reference, inside a private ``unshare -Urn`` user/network namespace with only
loopback, a disposable HOME/work per case, a fixed credential-free environment
and a synthetic loopback model server. Four ``-p`` failure injections are
exercised: HTTP 401, a malformed SSE stream, a mid-stream TCP reset, and SIGINT
to the process group while a response is held. The report stores only sanitized
request/retry counts, exit behavior, bounded wall times and integrity flags.
"""

from __future__ import annotations

import argparse
import errno
import fcntl
import hashlib
import json
import os
import re
import shutil
import signal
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

HERE = Path(__file__).resolve().parent
OZMA_REL = "../../host/target/release/ozma-js"
DEFAULT_OZMA = HERE / OZMA_REL
DEFAULT_PACKAGE = Path(
    "/tmp/opencode/ozma-js-newer/node_modules/@github/copilot"
)
DEFAULT_OUTPUT = HERE / "results" / "recovery.json"
NODE22_CANDIDATES = [
    (Path.home() / ".local/opt/node-v22.23.3-linux-x64/bin/node"),
    (Path.home() / ".cache/ozagia-node/node-v22.23.5-linux-x64/bin/node"),
]

EXPECTED_VERSION = "1.0.63"
EXPECTED_COMMIT = "c440c72e8c"
EXPECTED_HASHES = {
    "index.js": "b2904b2bf518a96c1bd2222b1419fbee0214820534db430c8dac48849baa934d",
    "app.js": "4e546b0f9bd7fefaf70613fa6ab6fa970bef0690694a0e6d7a80791b8a0abc03",
    "npm-loader.js": "75608f8c286d520a1bec7296bcfbf3e19bc65a65d4ee75744ef0fc28325e479b",
}
MODEL = "claude-sonnet-4.6"
SYNTHETIC_PROMPT = "Reply OK"
INJECTIONS = ("401", "malformed_stream", "connection_drop", "held_ctrl_c")
RUNTIMES = ("ozma-js", "node22")
WALL_BOUND_S = 20.0
SIGINT_DELAY_S = 0.5
HELD_TRIGGER_WAIT_S = 10.0

MALFORMED_SSE = (
    b'event: message_start\n'
    b'data: {"type":"message_start","message":{broken\n\n'
)
DROP_SSE = (
    b'event: message_start\n'
    b'data: {"type":"message_start","message":{"id":"msg_drop"}}\n\n'
)
ERROR_401_BODY = json.dumps(
    {
        "type": "error",
        "error": {
            "type": "authentication_error",
            "message": "synthetic local 401 fixture",
        },
    },
    separators=(",", ":"),
).encode("utf-8")

CREDENTIAL_ENV_NAMES = (
    "GITHUB_TOKEN",
    "GH_TOKEN",
    "COPILOT_GITHUB_TOKEN",
    "GITHUB_PERSONAL_ACCESS_TOKEN",
    "COPILOT_PROVIDER_API_KEY",
    "COPILOT_PROVIDER_BEARER_TOKEN",
)

LIMITS = [
    "Separate J11 research only under conversation/recovery/; existing source, preview pins, package tree and sibling artifacts were not edited or replaced.",
    "Only noninteractive -p mode with one fixed synthetic short prompt, an empty disposable work directory, a fresh disposable HOME and a synthetic loopback Anthropic-format provider were exercised; no real inference, account, credential, tool grant, file edit, GitHub login or ACP session was used.",
    "Each injection is a single point-in-time failure: 401 JSON without Retry-After, one complete HTTP 200 SSE body with malformed JSON, one HTTP 200 SSE prefix followed by TCP RST, and SIGINT to a non-TTY process group 500 ms after a held request was observed. Other HTTP statuses, timeouts, partial valid streams, TLS failures, retry variants and PTY/raw-mode Ctrl-C are untested.",
    "SIGINT was sent to the process group without a controlling terminal; a real terminal Ctrl-C byte or PTY foreground-group path could differ.",
    "Node 22 reference is a separate executable (v22.23.3) running the same unchanged index.js; embedded ozma-js uses libnode v22.22.3. Matching behavior is one local sample, not a cross-version guarantee.",
    "Timing and retry counts are single-sample observations with a hard 20 s per-case wall bound; they are not latency benchmarks or production safety claims.",
    "Network denial is enforced only by this probe's private user/network namespace; child environment proxies additionally point to loopback-closed 127.0.0.1:1 with loopback NO_PROXY.",
    "Stored evidence contains no provider URL/port, raw model prompt, raw stdout/stderr, absolute workspace path, credential or user data.",
]


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def tree_digest(root: Path) -> tuple[str, int]:
    digest = hashlib.sha256()
    count = 0
    for path in sorted(p for p in root.rglob("*") if p.is_file()):
        rel = path.relative_to(root).as_posix()
        digest.update(rel.encode("utf-8"))
        digest.update(b"\0")
        digest.update(sha256_file(path).encode("ascii"))
        digest.update(b"\n")
        count += 1
    return digest.hexdigest(), count


def ensure_netns() -> None:
    if "--in-netns" in sys.argv:
        return
    unshare = shutil.which("unshare")
    if not unshare:
        raise SystemExit("unshare is required to enforce network denial")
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
        "method": "unshare --user --net network namespace; only loopback up",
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
def disposable():
    base = "/tmp/opencode" if Path("/tmp/opencode").is_dir() else None
    root = Path(tempfile.mkdtemp(prefix="ozma-recovery-", dir=base))
    try:
        home = root / "home"
        work = root / "work"
        for path in (
            home,
            work,
            root / "tmp",
            root / "xdg-config",
            root / "xdg-cache",
            root / "xdg-state",
        ):
            path.mkdir(parents=True, exist_ok=True)
        yield root, home, work
    finally:
        shutil.rmtree(root, ignore_errors=True)


def child_env(root: Path, home: Path, provider: dict | None = None) -> dict[str, str]:
    env = {
        "HOME": str(home),
        "TMPDIR": str(root / "tmp"),
        "XDG_CONFIG_HOME": str(root / "xdg-config"),
        "XDG_CACHE_HOME": str(root / "xdg-cache"),
        "XDG_STATE_HOME": str(root / "xdg-state"),
        "PATH": "/usr/bin:/bin",
        "LANG": "C.UTF-8",
        "TERM": "xterm-256color",
        "COPILOT_AUTO_UPDATE": "false",
        "COPILOT_OFFLINE": "true",
        "HTTP_PROXY": "http://127.0.0.1:1",
        "HTTPS_PROXY": "http://127.0.0.1:1",
        "ALL_PROXY": "http://127.0.0.1:1",
        "http_proxy": "http://127.0.0.1:1",
        "https_proxy": "http://127.0.0.1:1",
        "all_proxy": "http://127.0.0.1:1",
        "NO_PROXY": "127.0.0.1,localhost",
        "no_proxy": "127.0.0.1,localhost",
    }
    if provider:
        env.update(provider)
    for key in CREDENTIAL_ENV_NAMES:
        if key in env:
            raise RuntimeError(f"credential variable unexpectedly set: {key}")
    return env


class RecoveryHTTPServer(ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True

    def __init__(self, mode: str):
        super().__init__(("127.0.0.1", 0), RecoveryHandler)
        self.mode = mode
        self.lock = threading.Lock()
        self.requests: list[dict] = []
        self.tcp_connections = 0
        self.server_errors = 0
        self.request_event = threading.Event()
        self.release_event = threading.Event()
        self.t0 = time.monotonic()

    def get_request(self):
        conn, addr = super().get_request()
        with self.lock:
            self.tcp_connections += 1
        return conn, addr

    def handle_error(self, request, client_address):
        with self.lock:
            self.server_errors += 1


class RecoveryHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.0"

    def log_message(self, *_args):
        pass

    def _read_body(self) -> bytes:
        if self.headers.get("Transfer-Encoding", "").lower() == "chunked":
            chunks: list[bytes] = []
            while True:
                line = self.rfile.readline(65536).strip()
                if not line:
                    break
                size = int(line.split(b";", 1)[0], 16)
                if size == 0:
                    while True:
                        trailer = self.rfile.readline(65536)
                        if trailer in (b"\r\n", b"\n", b""):
                            break
                    break
                chunks.append(self.rfile.read(size))
                self.rfile.read(2)
            return b"".join(chunks)
        try:
            length = int(self.headers.get("Content-Length", "0") or "0")
        except ValueError:
            length = 0
        return self.rfile.read(length) if length > 0 else b""

    def do_POST(self):
        body = self._read_body()
        try:
            payload = json.loads(body) if body else {}
        except (ValueError, UnicodeDecodeError):
            payload = {}
        if not isinstance(payload, dict):
            payload = {}
        auth_headers = sorted(
            h for h in ("authorization", "x-api-key") if self.headers.get(h)
        )
        messages = payload.get("messages", [])
        record = {
            "at_ms": int(round((time.monotonic() - self.server.t0) * 1000)),
            "method": "POST",
            "path": self.path,
            "body_bytes": len(body),
            "model": payload.get("model"),
            "stream": bool(payload.get("stream")),
            "messages": len(messages) if isinstance(messages, list) else 0,
            "auth_headers": auth_headers,
        }
        with self.server.lock:
            self.server.requests.append(record)
        self.server.request_event.set()

        mode = self.server.mode
        if mode == "401":
            self.send_response(401)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(ERROR_401_BODY)))
            self.end_headers()
            self.wfile.write(ERROR_401_BODY)
            return
        if mode == "malformed_stream":
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(MALFORMED_SSE)))
            self.end_headers()
            self.wfile.write(MALFORMED_SSE)
            return
        if mode == "connection_drop":
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(DROP_SSE)
            self.wfile.flush()
            self.close_connection = True
            try:
                self.connection.setsockopt(
                    socket.SOL_SOCKET,
                    socket.SO_LINGER,
                    struct.pack("ii", 1, 0),
                )
            except OSError:
                pass
            try:
                self.connection.close()
            except OSError:
                pass
            return
        if mode == "held_ctrl_c":
            self.server.release_event.wait(timeout=WALL_BOUND_S + 15.0)
            self.close_connection = True
            return
        self.send_response(500)
        self.send_header("Content-Length", "0")
        self.end_headers()


@contextmanager
def recovery_server(mode: str):
    server = RecoveryHTTPServer(mode)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        yield server
    finally:
        server.release_event.set()
        server.shutdown()
        server.server_close()
        thread.join(timeout=2)


def home_state(home: Path, work: Path) -> dict:
    files = [p for p in home.rglob("*") if p.is_file()]
    config_path = home / ".copilot" / "config.json"
    config = {}
    if config_path.is_file():
        try:
            config = json.loads(config_path.read_text())
        except (OSError, ValueError):
            config = {}
    trusted = False
    if isinstance(config, dict):
        trusted = bool(
            config.get("trustedFolders") or config.get("trusted_folders")
        )
    return {
        "home_files_created": len(files),
        "trusted_folder_persisted": trusted,
        "workdir_unchanged": not any(work.iterdir()),
    }


def extract_cli_signals(stdout: bytes, stderr: bytes) -> dict:
    stdout_text = stdout.decode("utf-8", "replace")
    stderr_text = stderr.decode("utf-8", "replace")
    both = stdout_text + "\n" + stderr_text
    match = re.search(r"retried (\d+) times", both)
    return {
        "retry_notices": both.count("Retrying..."),
        "cli_reported_retries": int(match.group(1)) if match else None,
        "markers": {
            "auth_error": "Authentication failed with provider" in both,
            "stream_parse_error": "Failed to parse Anthropic message stream event"
            in both,
            "connection_reset": "Connection reset by peer" in both
            or "ECONNRESET" in both,
            "cancelled_by_user": "Operation cancelled by user" in both,
            "login_prompt": "/login" in both,
        },
    }


def run_case(
    injection: str,
    runtime: str,
    ozma: Path,
    package: Path,
    entry: Path,
    node22: Path,
) -> dict:
    root_ref = None
    with disposable() as (root, home, work):
        root_ref = root
        with recovery_server(injection) as server:
            provider = {
                "COPILOT_PROVIDER_BASE_URL": f"http://127.0.0.1:{server.server_port}",
                "COPILOT_PROVIDER_TYPE": "anthropic",
                "COPILOT_MODEL": MODEL,
            }
            env = child_env(root, home, provider)
            if runtime == "ozma-js":
                command = [str(ozma), str(entry)]
            elif runtime == "node22":
                command = [str(node22), str(entry)]
            else:
                raise ValueError(runtime)
            command += [
                "-p",
                SYNTHETIC_PROMPT,
                "--disable-builtin-mcps",
                "--no-auto-update",
                "--model",
                MODEL,
            ]
            t0 = time.monotonic()
            server.t0 = t0
            proc = subprocess.Popen(
                command,
                cwd=str(work),
                env=env,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                start_new_session=True,
            )
            sigint_sent = False
            timed_out = False
            forced_kill = False
            held_request_seen = None
            try:
                if injection == "held_ctrl_c":
                    held_request_seen = server.request_event.wait(
                        timeout=HELD_TRIGGER_WAIT_S
                    )
                    if held_request_seen:
                        time.sleep(SIGINT_DELAY_S)
                        if proc.poll() is None:
                            try:
                                os.killpg(proc.pid, signal.SIGINT)
                                sigint_sent = True
                            except ProcessLookupError:
                                pass
                remaining = max(0.1, WALL_BOUND_S - (time.monotonic() - t0))
                try:
                    out, err = proc.communicate(timeout=remaining)
                except subprocess.TimeoutExpired:
                    timed_out = True
                    forced_kill = True
                    try:
                        os.killpg(proc.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                    try:
                        out, err = proc.communicate(timeout=5)
                    except subprocess.TimeoutExpired:
                        proc.kill()
                        out, err = proc.communicate()
                wall = time.monotonic() - t0
            finally:
                server.release_event.set()
                if proc.poll() is None:
                    try:
                        os.killpg(proc.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                    try:
                        proc.wait(timeout=3)
                    except subprocess.TimeoutExpired:
                        proc.kill()
                        proc.wait(timeout=3)
            with server.lock:
                records = [dict(item) for item in server.requests]
                tcp_connections = server.tcp_connections
                server_errors = server.server_errors
            state = home_state(home, work)
            signals = extract_cli_signals(out, err)

        request_count = len(records)
        request_shape_ok = bool(records) and all(
            rec["method"] == "POST"
            and rec["path"] == "/v1/messages"
            and rec["model"] == MODEL
            and rec["stream"] is True
            and rec["messages"] >= 1
            and rec["body_bytes"] > 0
            for rec in records
        )
        auth_headers_present = any(rec["auth_headers"] for rec in records)
        returncode = proc.returncode
        result = {
            "id": f"{injection}/{runtime}",
            "injection": injection,
            "runtime": runtime,
            "wall_bound_s": WALL_BOUND_S,
            "wall_ms": int(round(wall * 1000)),
            "timed_out": timed_out,
            "forced_kill": forced_kill,
            "exit_code": returncode if returncode is not None and returncode >= 0 else None,
            "signal_number": -returncode if returncode is not None and returncode < 0 else None,
            "request_count": request_count,
            "retry_count": max(0, request_count - 1),
            "tcp_connections": tcp_connections,
            "request_times_ms": [rec["at_ms"] for rec in records],
            "request_shape_ok": request_shape_ok,
            "request_auth_headers_present": auth_headers_present,
            "cli_retry_notices": signals["retry_notices"],
            "cli_reported_retries": signals["cli_reported_retries"],
            "markers": signals["markers"],
            "held_request_seen_before_sigint": held_request_seen,
            "sigint_sent": sigint_sent,
            "stdout_bytes": len(out),
            "stderr_bytes": len(err),
            "server_errors": server_errors,
            "home_files_created": state["home_files_created"],
            "trusted_folder_persisted": state["trusted_folder_persisted"],
            "workdir_unchanged": state["workdir_unchanged"],
            "disposable_cleaned": False,
        }
    result["disposable_cleaned"] = not root_ref.exists() if root_ref else False
    return result


def runtime_version(binary: Path) -> str:
    with disposable() as (root, home, work):
        env = child_env(root, home)
        proc = subprocess.run(
            [str(binary), "--version"],
            env=env,
            cwd=str(work),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=15,
            text=True,
        )
        if proc.returncode != 0:
            raise RuntimeError(f"runtime version failed: {proc.returncode}")
        return proc.stdout.strip()


def node_version(binary: Path) -> str:
    proc = subprocess.run(
        [str(binary), "--version"],
        env={"PATH": "/usr/bin:/bin"},
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        timeout=15,
        text=True,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"node version failed: {proc.returncode}")
    return proc.stdout.strip()


def find_node22(explicit: Path | None) -> Path:
    candidates = [explicit] if explicit else NODE22_CANDIDATES
    for candidate in candidates:
        if candidate is None:
            continue
        path = Path(candidate)
        if not path.is_file():
            continue
        try:
            version = node_version(path)
        except (OSError, RuntimeError, subprocess.SubprocessError):
            continue
        if version.startswith("v22."):
            return path.resolve(strict=True)
    raise SystemExit(
        "Node 22 reference binary not found; pass --node22 /path/to/node-v22"
    )


def comparison_summary(cases: list[dict]) -> dict:
    by_injection: dict[str, dict] = {}
    all_equal = True
    for injection in INJECTIONS:
        rows = {case["runtime"]: case for case in cases if case["injection"] == injection}
        if "ozma-js" not in rows or "node22" not in rows:
            continue
        ozma_case = rows["ozma-js"]
        node_case = rows["node22"]
        request_counts_equal = (
            ozma_case["request_count"] == node_case["request_count"]
        )
        retries_equal = ozma_case["retry_count"] == node_case["retry_count"]
        exit_equal = (
            ozma_case["exit_code"] == node_case["exit_code"]
            and ozma_case["signal_number"] == node_case["signal_number"]
            and ozma_case["timed_out"] == node_case["timed_out"]
        )
        notices_equal = (
            ozma_case["cli_retry_notices"] == node_case["cli_retry_notices"]
            and ozma_case["cli_reported_retries"]
            == node_case["cli_reported_retries"]
        )
        markers_equal = ozma_case["markers"] == node_case["markers"]
        equal = all(
            [
                request_counts_equal,
                retries_equal,
                exit_equal,
                notices_equal,
                markers_equal,
            ]
        )
        all_equal = all_equal and equal
        by_injection[injection] = {
            "request_count_equal": request_counts_equal,
            "retry_count_equal": retries_equal,
            "exit_behavior_equal": exit_equal,
            "cli_retry_notices_equal": notices_equal,
            "markers_equal": markers_equal,
            "all_equal": equal,
        }
    return {"by_injection": by_injection, "all_equal": all_equal}


def build_failures(cases: list[dict], package_unchanged: bool) -> list[str]:
    failures: list[str] = []
    if not package_unchanged:
        failures.append("official package tree or entry hashes changed during run")
    for case in cases:
        cid = case["id"]
        if case["timed_out"]:
            failures.append(f"{cid}: hit {WALL_BOUND_S:.0f}s wall bound and was killed")
        if case["forced_kill"]:
            failures.append(f"{cid}: required forced SIGKILL cleanup")
        if case["request_count"] < 1:
            failures.append(f"{cid}: no real model request observed")
        if not case["request_shape_ok"] and case["request_count"] > 0:
            failures.append(f"{cid}: request did not match synthetic Anthropic POST shape")
        if case["request_auth_headers_present"]:
            failures.append(f"{cid}: unexpected provider auth header on request")
        if not case["disposable_cleaned"]:
            failures.append(f"{cid}: disposable root was not cleaned")
        if not case["workdir_unchanged"]:
            failures.append(f"{cid}: disposable work directory changed")
        if case["trusted_folder_persisted"]:
            failures.append(f"{cid}: trusted folder was persisted")
        if case["server_errors"]:
            failures.append(f"{cid}: {case['server_errors']} server handler error(s)")
        if case["injection"] == "held_ctrl_c" and (
            not case["held_request_seen_before_sigint"] or not case["sigint_sent"]
        ):
            failures.append(f"{cid}: SIGINT was not delivered after a held request")
    return failures


def validate_report(report: dict) -> list[str]:
    errors: list[str] = []
    pkg = report.get("package", {})
    if pkg.get("version") != EXPECTED_VERSION:
        errors.append("unexpected package version")
    if pkg.get("commit") != EXPECTED_COMMIT:
        errors.append("unexpected package commit")
    for name, expected in EXPECTED_HASHES.items():
        files = pkg.get("files", {})
        if files.get(name, {}).get("sha256") != expected:
            errors.append(f"hash mismatch: {name}")
    if pkg.get("unchanged") is not True:
        errors.append("package tree changed")
    if pkg.get("optional_native_package_present") is not False:
        errors.append("optional native package present")

    net = report.get("network", {})
    if net.get("interfaces") != ["lo"]:
        errors.append("network is not loopback-only")
    if net.get("default_route_present") is not False:
        errors.append("default route present")
    if net.get("loopback_connect") != "allowed":
        errors.append("loopback unavailable")
    if net.get("external_connect") != "denied":
        errors.append("external network not denied")
    if net.get("credentials_in_child_env") is not False:
        errors.append("credentials in child environment")

    runtimes = report.get("runtimes", {})
    if not str(runtimes.get("ozma-js", {}).get("embedded_node_version", "")).startswith("v22."):
        errors.append("embedded Node version missing/not v22")
    if not str(runtimes.get("node22", {}).get("reference_version", "")).startswith("v22."):
        errors.append("Node 22 reference version missing/not v22")
    if runtimes.get("ozma-js", {}).get("invocation") != OZMA_REL:
        errors.append("ozma-js invocation not the relative direct entry")

    harness = report.get("harness", {})
    if harness.get("wall_bound_s") != WALL_BOUND_S:
        errors.append("unexpected wall bound")
    if harness.get("prompt_text_stored") is not False:
        errors.append("prompt text stored")
    if harness.get("credentials_or_grants") is not False:
        errors.append("credentials/grants flag wrong")

    cases = report.get("cases", [])
    if not cases:
        errors.append("no cases")
    seen: set[tuple[str, str]] = set()
    for case in cases:
        cid = case.get("id", "?")
        key = (case.get("injection"), case.get("runtime"))
        if key in seen:
            errors.append(f"duplicate case: {key}")
        seen.add(key)
        if case.get("request_count") != len(case.get("request_times_ms", [])):
            errors.append(f"{cid}: request_count mismatch")
        if case.get("retry_count") != max(0, case.get("request_count", 0) - 1):
            errors.append(f"{cid}: retry_count mismatch")
        if case.get("wall_bound_s") != WALL_BOUND_S:
            errors.append(f"{cid}: case wall_bound mismatch")
        wall_ms = case.get("wall_ms", 0)
        if case.get("timed_out"):
            if not case.get("forced_kill"):
                errors.append(f"{cid}: timed out without forced kill")
            if wall_ms < WALL_BOUND_S * 1000 - 500:
                errors.append(f"{cid}: timeout wall below bound")
        else:
            if case.get("forced_kill"):
                errors.append(f"{cid}: forced kill without timeout")
            if wall_ms > WALL_BOUND_S * 1000 + 500:
                errors.append(f"{cid}: wall exceeds bound")
        if case.get("request_count", 0) < 1:
            errors.append(f"{cid}: zero requests")
        if case.get("request_shape_ok") is not True:
            errors.append(f"{cid}: request shape not ok")
        if case.get("request_auth_headers_present") is not False:
            errors.append(f"{cid}: auth header present")
        if case.get("disposable_cleaned") is not True:
            errors.append(f"{cid}: disposable not cleaned")
        if case.get("workdir_unchanged") is not True:
            errors.append(f"{cid}: workdir changed")
        if case.get("trusted_folder_persisted") is not False:
            errors.append(f"{cid}: trusted folder persisted")
        if case.get("exit_code") is None and case.get("signal_number") is None:
            errors.append(f"{cid}: missing exit status/signal")
        if case.get("injection") == "held_ctrl_c":
            if (
                case.get("held_request_seen_before_sigint") is not True
                or case.get("sigint_sent") is not True
            ):
                errors.append(f"{cid}: SIGINT not delivered after held request")
    injections_present = {case.get("injection") for case in cases}
    for injection in injections_present:
        for runtime in RUNTIMES:
            if (injection, runtime) not in seen:
                errors.append(f"missing case: {injection}/{runtime}")

    comparison = report.get("comparison", {})
    expected_comparison = comparison_summary(cases)
    if comparison != expected_comparison:
        errors.append("comparison summary inconsistent")
    summary = report.get("summary", {})
    if summary.get("case_count") != len(cases):
        errors.append("summary case_count mismatch")
    if summary.get("all_cases_within_wall_bound") is not all(
        case["wall_ms"] <= WALL_BOUND_S * 1000 + 500 for case in cases
    ):
        errors.append("summary wall-bound flag inconsistent")
    if summary.get("all_disposable_cleaned") is not all(
        case.get("disposable_cleaned") is True for case in cases
    ):
        errors.append("summary cleanup flag inconsistent")
    failures = report.get("failures")
    if not isinstance(failures, list):
        errors.append("failures list missing")
    expected_failures = build_failures(cases, pkg.get("unchanged") is True)
    if failures != expected_failures:
        errors.append("failures list inconsistent with cases/package")
    if not report.get("limits"):
        errors.append("limits missing")
    return errors


def parse_args(argv: list[str]):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ozma-js", type=Path, default=DEFAULT_OZMA)
    parser.add_argument("--package", type=Path, default=DEFAULT_PACKAGE)
    parser.add_argument("--node22", type=Path, default=None)
    parser.add_argument("--output", type=Path, default=DEFAULT_OUTPUT)
    parser.add_argument(
        "--only",
        action="append",
        choices=INJECTIONS,
        default=None,
        help="run only the named injection (repeatable)",
    )
    parser.add_argument("--net-check-only", action="store_true")
    parser.add_argument("--in-netns", action="store_true", help=argparse.SUPPRESS)
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    ensure_netns()
    args = parse_args(sys.argv[1:] if argv is None else argv)
    policy = enforce_network_policy()
    if args.net_check_only:
        print(json.dumps(policy, indent=2, sort_keys=True))
        return 0

    ozma = args.ozma_js.resolve(strict=True)
    package_root = args.package.resolve(strict=True)
    entry = package_root / "index.js"
    loader = package_root / "npm-loader.js"
    app = package_root / "app.js"
    for path in (entry, loader, app, package_root / "package.json"):
        if not path.is_file():
            raise SystemExit(f"missing expected package file: {path.name}")
    package_json = json.loads((package_root / "package.json").read_text())
    if package_json.get("version") != EXPECTED_VERSION:
        raise SystemExit("package version is not pinned 1.0.63")
    commit = package_json.get("buildMetadata", {}).get("gitCommit")
    if commit != EXPECTED_COMMIT:
        raise SystemExit("package commit is not pinned c440c72e8c")

    files = {}
    for name, path in (("index.js", entry), ("app.js", app), ("npm-loader.js", loader)):
        digest = sha256_file(path)
        if digest != EXPECTED_HASHES[name]:
            raise SystemExit(f"official file hash mismatch: {name}")
        files[name] = {"sha256": digest, "bytes": path.stat().st_size}
    optional_present = any(
        (package_root.parent / name).exists()
        for name in (
            "copilot-linux-x64",
            "copilot-linux-arm64",
            "copilot-linuxmusl-x64",
            "copilot-linuxmusl-arm64",
            "copilot-darwin-x64",
            "copilot-darwin-arm64",
            "copilot-win32-x64",
            "copilot-win32-arm64",
        )
    )
    node22 = find_node22(args.node22)
    embedded_version = runtime_version(ozma)
    reference_version = node_version(node22)
    ozma_hash = sha256_file(ozma)
    node22_hash = sha256_file(node22)
    tree_before, file_count = tree_digest(package_root)

    selected = tuple(args.only) if args.only else INJECTIONS
    cases = [
        run_case(injection, runtime, ozma, package_root, entry, node22)
        for injection in INJECTIONS
        if injection in selected
        for runtime in RUNTIMES
    ]

    tree_after, file_count_after = tree_digest(package_root)
    hashes_after_match = all(
        sha256_file(path) == EXPECTED_HASHES[name]
        for name, path in (("index.js", entry), ("app.js", app), ("npm-loader.js", loader))
    )
    package_unchanged = (
        tree_before == tree_after
        and file_count == file_count_after
        and hashes_after_match
        and sha256_file(ozma) == ozma_hash
    )
    comparison = comparison_summary(cases)
    failures = build_failures(cases, package_unchanged)
    by_injection = {}
    for injection in INJECTIONS:
        rows = {case["runtime"]: case for case in cases if case["injection"] == injection}
        if "ozma-js" not in rows or "node22" not in rows:
            continue
        by_injection[injection] = {
            runtime: {
                "requests": rows[runtime]["request_count"],
                "retries": rows[runtime]["retry_count"],
                "exit_code": rows[runtime]["exit_code"],
                "signal_number": rows[runtime]["signal_number"],
                "timed_out": rows[runtime]["timed_out"],
                "wall_ms": rows[runtime]["wall_ms"],
            }
            for runtime in RUNTIMES
        }

    report = {
        "research": "J11 Copilot 1.0.63 -p error injection and recovery",
        "scope": (
            "Separate research only under conversation/recovery/ using the "
            "unchanged official @github/copilot 1.0.63 direct entry index.js; "
            "existing preview pins, package tree and sibling artifacts are not edited."
        ),
        "package": {
            "name": "@github/copilot",
            "version": EXPECTED_VERSION,
            "commit": EXPECTED_COMMIT,
            "entry": "index.js",
            "files": files,
            "optional_native_package_present": optional_present,
            "package_tree_sha256": tree_before,
            "package_tree_sha256_after": tree_after,
            "file_count": file_count,
            "unchanged": package_unchanged,
        },
        "network": policy,
        "runtimes": {
            "ozma-js": {
                "invocation": OZMA_REL,
                "sha256": ozma_hash,
                "embedded_node_version": embedded_version,
            },
            "node22": {
                "reference_version": reference_version,
                "sha256": node22_hash,
            },
        },
        "harness": {
            "mode": "noninteractive -p prompt with synthetic loopback provider",
            "model": MODEL,
            "wall_bound_s": WALL_BOUND_S,
            "synthetic_prompt_used": True,
            "prompt_text_stored": False,
            "credentials_or_grants": False,
            "no_ambient_env": True,
            "disposable_home_and_work_per_case": True,
            "sigint_method": (
                "SIGINT to process group 500 ms after request observed while "
                "response held, non-TTY stdin"
            ),
            "injections": {
                "401": "HTTP 401 JSON authentication_error with no Retry-After",
                "malformed_stream": (
                    "HTTP 200 complete text/event-stream body whose first data "
                    "line is malformed JSON"
                ),
                "connection_drop": (
                    "HTTP 200 text/event-stream headers and one valid "
                    "message_start event, then TCP RST"
                ),
                "held_ctrl_c": (
                    "request recorded then response bytes held; SIGINT sent to "
                    "process group 500 ms later"
                ),
            },
        },
        "cases": cases,
        "comparison": comparison,
        "summary": {
            "case_count": len(cases),
            "all_cases_within_wall_bound": all(
                case["wall_ms"] <= WALL_BOUND_S * 1000 + 500 for case in cases
            ),
            "all_disposable_cleaned": all(
                case["disposable_cleaned"] for case in cases
            ),
            "all_workdirs_unchanged": all(
                case["workdir_unchanged"] for case in cases
            ),
            "all_requests_no_auth_headers": all(
                not case["request_auth_headers_present"] for case in cases
            ),
            "all_request_shapes_ok": all(
                case["request_shape_ok"] for case in cases
            ),
            "all_runtimes_match": comparison["all_equal"],
            "by_injection": by_injection,
        },
        "failures": failures,
        "limits": LIMITS,
    }
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(
        json.dumps(report, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    errors = validate_report(report)
    if errors:
        for error in errors:
            print(f"FAIL: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
