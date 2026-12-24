#!/usr/bin/env python3
"""Separate research: Copilot 1.0.63 official JS fallback and documented BYOK.

Runs only the installed official package under /tmp/opencode/ozma-js-newer via
the embedded ozma-js host, inside a private user/network namespace with only
loopback, disposable HOME/work directories and no credentials or user data.

The official documented BYOK surface is checked first from --help and the help
environment/providers topics. Because 1.0.63 documents account-free custom
providers, the probe runs a local synthetic Anthropic Messages-format loopback
server (the format used by the earlier claude_bench/acquire/context.py Model)
through noninteractive -p mode and records /proc proof that no external Copilot
binary is executed or mapped. Boundaries are documented for npm-loader.js and
ACP mode. Preview pins are not touched.
"""

from __future__ import annotations

import argparse
import errno
import hashlib
import json
import os
import queue
import re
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

HERE = Path(__file__).resolve().parent
JS_RUNNER = HERE.parent.parent
DEFAULT_OZMA = JS_RUNNER / "host/target/release/ozma-js"
DEFAULT_PACKAGE = Path(
    "/tmp/opencode/ozma-js-newer/node_modules/@github/copilot"
)
DEFAULT_ENTRY = DEFAULT_PACKAGE / "index.js"
DEFAULT_LOADER = DEFAULT_PACKAGE / "npm-loader.js"
DEFAULT_APP = DEFAULT_PACKAGE / "app.js"

EXPECTED_VERSION = "1.0.63"
EXPECTED_COMMIT = "c440c72e8c"
EXPECTED_HASHES = {
    "index.js": "b2904b2bf518a96c1bd2222b1419fbee0214820534db430c8dac48849baa934d",
    "app.js": "4e546b0f9bd7fefaf70613fa6ab6fa970bef0690694a0e6d7a80791b8a0abc03",
    "npm-loader.js": "75608f8c286d520a1bec7296bcfbf3e19bc65a65d4ee75744ef0fc28325e479b",
}
MODEL = "claude-sonnet-4.6"
HELP_TOPICS = [
    ("--help", ["--help"]),
    ("--version", ["--version"]),
    ("help environment", ["help", "environment"]),
    ("help providers", ["help", "providers"]),
    ("help config", ["help", "config"]),
    ("help commands", ["help", "commands"]),
]
LIMITS = [
    "Separate research only: preview pins, package trees and sibling files were not edited or replaced.",
    "Official npm-loader.js still requires Node.js v24 or higher and refuses embedded libnode v22.22.3 when optional native packages are omitted; direct official index.js is the tested JS fallback entry.",
    "ACP mode's session/new still requires GitHub authentication in 1.0.63 despite documented BYOK; the successful account-free provider exercise uses noninteractive -p prompt mode.",
    "The synthetic provider is deterministic and loopback-only (Anthropic Messages format matching the earlier context.py Model); no real inference, GitHub login, GitHub token or provider credential was used.",
    "Network denial is enforced by this probe's private user/network namespace only; it is not a production sandboxing claim.",
    "No interactive TUI, tools, edits or multi-turn conversation were exercised in this separate 1.0.63 provider probe.",
    "Results are one Linux x86-64 sample against this pinned pre-release package and do not establish update compatibility or performance.",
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


def normalize_space(text: str) -> str:
    return re.sub(r"\s+", " ", text).strip()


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
    root = Path(tempfile.mkdtemp(prefix="ozma-newer-", dir=base))
    try:
        home = root / "home"
        work = root / "work"
        home.mkdir()
        work.mkdir()
        yield root, home, work
    finally:
        shutil.rmtree(root, ignore_errors=True)


def child_env(root: Path, home: Path, provider: dict | None = None) -> dict[str, str]:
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
    }
    if provider:
        env.update(provider)
    for key in (
        "GITHUB_TOKEN",
        "GH_TOKEN",
        "COPILOT_GITHUB_TOKEN",
        "GITHUB_PERSONAL_ACCESS_TOKEN",
        "COPILOT_PROVIDER_API_KEY",
        "COPILOT_PROVIDER_BEARER_TOKEN",
    ):
        if key in env:
            raise RuntimeError(f"credential variable unexpectedly set: {key}")
    return env


class Model(BaseHTTPRequestHandler):
    """Earlier context.py Anthropic Messages-format synthetic model."""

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


def run_capture(
    binary: Path,
    entry: Path,
    args: list[str],
    env: dict,
    work: Path,
    timeout: float = 60,
) -> dict:
    proc = subprocess.run(
        [str(binary), str(entry), *args],
        env=env,
        cwd=str(work),
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        timeout=timeout,
    )
    return {
        "exit_status": proc.returncode,
        "stdout": proc.stdout,
        "stderr": proc.stderr,
        "stdout_text": proc.stdout.decode("utf-8", "replace"),
        "stderr_text": proc.stderr.decode("utf-8", "replace"),
    }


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


def run_help_checks(ozma: Path, entry: Path) -> tuple[dict, dict[str, str]]:
    results = {}
    texts = {}
    for label, args in HELP_TOPICS:
        root_ref = None
        with disposable() as (root, home, work):
            root_ref = root
            env = child_env(root, home)
            captured = run_capture(ozma, entry, args, env, work, timeout=45)
            results[label] = {
                "exit_status": captured["exit_status"],
                "stdout_bytes": len(captured["stdout"]),
                "stderr_bytes": len(captured["stderr"]),
                "stdout_sha256": sha256_bytes(captured["stdout"]),
                "stderr_sha256": sha256_bytes(captured["stderr"]),
                "clean_exit": captured["exit_status"] == 0
                and len(captured["stderr"]) == 0,
                "disposable_cleaned": False,
            }
            texts[label] = captured["stdout_text"]
        results[label]["disposable_cleaned"] = (
            not root_ref.exists() if root_ref else False
        )
    return results, texts


def parse_byok_documentation(
    help_texts: dict[str, str], help_results: dict
) -> dict:
    main = help_texts.get("--help", "")
    env_text = help_texts.get("help environment", "")
    providers = help_texts.get("help providers", "")
    config_text = help_texts.get("help config", "")
    main_norm = normalize_space(main)
    env_norm = normalize_space(env_text)
    providers_norm = normalize_space(providers)
    config_norm = normalize_space(config_text)

    topics = []
    match = re.search(
        r"Help Topics:\s*(.*?)\s*(?:Examples:|$)", main, flags=re.DOTALL
    )
    if match:
        for line in match.group(1).splitlines():
            stripped = line.strip()
            if stripped:
                topics.append(stripped.split()[0])

    env_names: list[str] = []
    for match in re.finditer(r"`([A-Z][A-Z0-9_]*)`", env_text):
        name = match.group(1)
        if name not in env_names:
            env_names.append(name)
    provider_env_vars = [
        name for name in env_names if name.startswith("COPILOT_PROVIDER_")
    ]
    provider_types = list(
        dict.fromkeys(re.findall(r'"(openai|azure|anthropic)"', env_norm))
    )

    base_url_activates = (
        "Set the COPILOT_PROVIDER_BASE_URL environment variable to activate BYOK mode"
        in providers_norm
    )
    github_auth_not_required = (
        "GitHub authentication is not required" in providers_norm
        and "GitHub authentication is not required" in env_norm
    )
    api_key_optional = (
        "API key for the custom provider. Optional for local providers like Ollama."
        in env_norm
    )
    model_required = "A model is required for BYOK" in providers_norm
    offline_requires_local = (
        "Requires a local model provider (COPILOT_PROVIDER_BASE_URL)"
        in env_norm
    )
    providers_topic_listed = (
        "providers" in topics
        and "Custom Model Providers (BYOK)" in main_norm
    )
    supported = all(
        [
            "COPILOT_PROVIDER_BASE_URL" in provider_env_vars,
            "COPILOT_PROVIDER_TYPE" in provider_env_vars,
            "COPILOT_MODEL" in env_names,
            "anthropic" in provider_types,
            base_url_activates,
            github_auth_not_required,
            api_key_optional,
            model_required,
            offline_requires_local,
            providers_topic_listed,
        ]
    )
    return {
        "help_topics": topics,
        "provider_help_sha256": help_results["help providers"]["stdout_sha256"],
        "environment_help_sha256": help_results["help environment"][
            "stdout_sha256"
        ],
        "main_help_sha256": help_results["--help"]["stdout_sha256"],
        "documented_env_names": env_names,
        "documented_provider_env_vars": provider_env_vars,
        "provider_types": provider_types,
        "base_url_activates_byok": base_url_activates,
        "github_auth_not_required": github_auth_not_required,
        "api_key_optional_for_local_providers": api_key_optional,
        "model_required_for_byok": model_required,
        "offline_requires_local_provider": offline_requires_local,
        "help_providers_topic_listed": providers_topic_listed,
        "documented_account_free_loopback_byok": supported,
        "conclusion": (
            "supported by documented BYOK; GitHub login/token not required"
            if supported
            else "not supported by documented features"
        ),
    }


def run_npm_loader_boundary(
    ozma: Path, loader: Path, embedded_version: str
) -> dict:
    root_ref = None
    result = {}
    with disposable() as (root, home, work):
        root_ref = root
        captured = run_capture(
            ozma,
            loader,
            ["--help"],
            child_env(root, home),
            work,
            timeout=30,
        )
        stderr = captured["stderr_text"]
        package_dir = loader.parent
        optional_present = any(
            (package_dir.parent / name).exists()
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
        requires_24 = "requires Node.js v24 or higher" in stderr
        result = {
            "entry": "npm-loader.js",
            "exit_status": captured["exit_status"],
            "stdout_bytes": len(captured["stdout"]),
            "stderr_bytes": len(captured["stderr"]),
            "stderr_sha256": sha256_bytes(captured["stderr"]),
            "requires_node_24_message": requires_24,
            "node_major_required": 24,
            "embedded_node_version": embedded_version,
            "optional_native_package_present": optional_present,
            "blocked_by_node_version_check": (
                captured["exit_status"] == 1
                and requires_24
                and not optional_present
            ),
            "disposable_cleaned": False,
        }
    result["disposable_cleaned"] = not root_ref.exists() if root_ref else False
    return result


def run_acp_boundary(ozma: Path, entry: Path, embedded_version: str) -> dict:
    root_ref = None
    result = {}
    with disposable() as (root, home, work):
        root_ref = root
        with model_server() as server:
            provider = {
                "COPILOT_PROVIDER_BASE_URL": f"http://127.0.0.1:{server.server_port}",
                "COPILOT_PROVIDER_TYPE": "anthropic",
                "COPILOT_MODEL": MODEL,
            }
            env = child_env(root, home, provider)
            proc = subprocess.Popen(
                [
                    str(ozma),
                    str(entry),
                    "--acp",
                    "--disable-builtin-mcps",
                    "--no-auto-update",
                    "--model",
                    MODEL,
                ],
                cwd=str(work),
                env=env,
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
            )
            lines: queue.Queue = queue.Queue()

            def collect():
                for line in proc.stdout:
                    lines.put(line)
                lines.put(None)

            threading.Thread(target=collect, daemon=True).start()

            def send(obj):
                proc.stdin.write(json.dumps(obj).encode() + b"\n")
                proc.stdin.flush()

            def receive():
                line = lines.get(timeout=30)
                if not line:
                    raise RuntimeError("acp eof")
                return json.loads(line)

            def rpc(number, method, params):
                send(
                    {
                        "jsonrpc": "2.0",
                        "id": number,
                        "method": method,
                        "params": params,
                    }
                )
                while True:
                    msg = receive()
                    if msg.get("id") == number:
                        if "error" in msg:
                            return None, msg["error"]
                        return msg["result"], None

            init_result, init_error = rpc(
                1,
                "initialize",
                {"protocolVersion": 1, "clientCapabilities": {}},
            )
            auth_methods = []
            agent_version = None
            if isinstance(init_result, dict):
                auth_methods = [
                    m.get("id")
                    for m in init_result.get("authMethods", [])
                    if isinstance(m, dict)
                ]
                info = init_result.get("agentInfo")
                if isinstance(info, dict):
                    agent_version = info.get("version")
            session_result, session_error = rpc(
                2,
                "session/new",
                {"cwd": str(work), "mcpServers": []},
            )
            error_message = None
            error_code = None
            if isinstance(session_error, dict):
                error_message = session_error.get("message")
                error_code = session_error.get("code")
            try:
                if proc.stdin:
                    proc.stdin.close()
            except OSError:
                pass
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.terminate()
                try:
                    proc.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=3)
            result = {
                "initialize_ok": init_error is None and init_result is not None,
                "agent_version": agent_version,
                "auth_methods": auth_methods,
                "session_new_ok": session_error is None and session_result is not None,
                "session_new_error": (
                    "Authentication required"
                    if error_message == "Authentication required"
                    else ("other" if error_message else None)
                ),
                "session_new_error_code": error_code,
                "authentication_required": error_message
                == "Authentication required",
                "provider_requests": len(server.requests),
                "embedded_node_version": embedded_version,
                "disposable_cleaned": False,
            }
    result["disposable_cleaned"] = not root_ref.exists() if root_ref else False
    return result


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


def capture_proc_proof(root_pid: int, ozma: Path) -> dict:
    pids = process_tree(root_pid)
    ozma_real = ozma.resolve()
    ozma_hash = sha256_file(ozma)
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
            mapped_names = sorted(
                {Path(p).name for p in mapped_paths}
            )
            exe_path = Path(exe)
            try:
                exe_matches = exe_path.resolve() == ozma_real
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
            copilot_map_basenames = sorted({Path(p).name for p in copilot_maps})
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
            for arg in args[1:]:
                if arg.endswith((".js", ".mjs", ".cjs")):
                    entry_basename = Path(arg).name
                    break
            rows.append(
                {
                    "exe_basename": Path(exe).name,
                    "exe_matches_ozma_js": exe_matches,
                    "exe_hash_matches_ozma_js": proc_hash == ozma_hash,
                    "libnode_mapped": bool(libnode),
                    "libnode_basename": libnode[0] if libnode else None,
                    "copilot_related_mappings": len(copilot_maps),
                    "copilot_related_mapping_basenames": copilot_map_basenames,
                    "native_copilot_mappings": len(native_copilot_maps),
                    "entry_script_basename": entry_basename,
                    "exe_is_copilot_binary": Path(exe).name.lower()
                    in {"copilot", "copilot.exe"},
                }
            )
        except OSError as exc:
            rows.append({"error": type(exc).__name__})
    exe_names = sorted({row.get("exe_basename", "?") for row in rows})
    return {
        "sample_while_model_waiting": True,
        "process_count": len(rows),
        "exe_basenames": exe_names,
        "all_executables_same_as_ozma_js": all(
            row.get("exe_matches_ozma_js") is True for row in rows
        ),
        "all_exe_hashes_match_ozma_js": all(
            row.get("exe_hash_matches_ozma_js") is True for row in rows
        ),
        "libnode_mapped": all(row.get("libnode_mapped") is True for row in rows),
        "libnode_basenames": sorted(
            {
                row.get("libnode_basename")
                for row in rows
                if row.get("libnode_basename")
            }
        ),
        "copilot_related_mappings": sum(
            row.get("copilot_related_mappings", 0) for row in rows
        ),
        "copilot_related_mapping_basenames": sorted(
            {
                name
                for row in rows
                for name in row.get("copilot_related_mapping_basenames", [])
            }
        ),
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
        "external_copilot_binary_seen": any(
            row.get("exe_is_copilot_binary") is True for row in rows
        ),
        "ozma_js_sha256": ozma_hash,
    }


def run_provider_session(ozma: Path, entry: Path) -> dict:
    release = threading.Event()
    request_seen = threading.Event()
    root_ref = None
    result = {}
    with disposable() as (root, home, work):
        root_ref = root
        with model_server(
            reply="OK",
            release_event=release,
            on_request=lambda _record: request_seen.set(),
        ) as server:
            provider = {
                "COPILOT_PROVIDER_BASE_URL": (
                    f"http://127.0.0.1:{server.server_port}"
                ),
                "COPILOT_PROVIDER_TYPE": "anthropic",
                "COPILOT_MODEL": MODEL,
            }
            env = child_env(root, home, provider)
            proc = subprocess.Popen(
                [
                    str(ozma),
                    str(entry),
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
                    raise RuntimeError(
                        "synthetic provider did not receive a request "
                        f"(exit={proc.returncode}, stderr={err[-300:]!r})"
                    )
                proc_proof = capture_proc_proof(proc.pid, ozma)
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
            log_text = ""
            for log_path in sorted(home.rglob("*.log")):
                log_text += log_path.read_text(encoding="utf-8", errors="replace")
            state = home_state(home, work)
            stdout_text = out.decode("utf-8", "replace")
            stderr_text = err.decode("utf-8", "replace")
            result = {
                "mode": "noninteractive -p prompt through official index.js",
                "provider_type": "anthropic",
                "model": MODEL,
                "listen_address": "127.0.0.1",
                "ephemeral_port": True,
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
                    "signal": None if proc.returncode is not None and proc.returncode >= 0 else -proc.returncode,
                    "stdout_sha256": sha256_bytes(out),
                    "stderr_sha256": sha256_bytes(err),
                    "reply_ok_seen": "OK" in stdout_text,
                    "local_usage_stats_seen": "Tokens" in stderr_text,
                    "login_prompt_seen": "/login" in stdout_text
                    or "/login" in stderr_text,
                },
                "log_markers": {
                    "offline_mode_logged": "Running in offline mode" in log_text,
                    "custom_provider_anthropic_logged": (
                        "Using custom provider: type=anthropic" in log_text
                    ),
                    "provider_auth_warning_logged": (
                        "typically requires authentication" in log_text
                    ),
                    "github_login_logged": "/login" in log_text
                    or "copilot login" in log_text.lower(),
                },
                "proc_proof": proc_proof,
                "home_files_created": state["home_files_created"],
                "trusted_folder_persisted": state["trusted_folder_persisted"],
                "workdir_unchanged": state["workdir_unchanged"],
                "disposable_cleaned": False,
            }
    result["disposable_cleaned"] = not root_ref.exists() if root_ref else False
    return result


def runtime_version(binary: Path) -> str:
    with disposable() as (root, home, work):
        proc = subprocess.run(
            [str(binary), "--version"],
            env=child_env(root, home),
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


def build_limits() -> list[str]:
    return list(LIMITS)


def validate_report(report: dict) -> list[str]:
    errors: list[str] = []
    pkg = report.get("package", {})
    if pkg.get("version") != EXPECTED_VERSION:
        errors.append("unexpected package version")
    if pkg.get("commit") != EXPECTED_COMMIT:
        errors.append("unexpected package commit")
    for name, expected in EXPECTED_HASHES.items():
        if pkg.get("files", {}).get(name, {}).get("sha256") != expected:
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
    byok = report.get("documented_byok", {})
    if byok.get("documented_account_free_loopback_byok") is not True:
        errors.append("documented BYOK missing")
    if byok.get("github_auth_not_required") is not True:
        errors.append("BYOK auth-not-required doc missing")
    if byok.get("base_url_activates_byok") is not True:
        errors.append("BYOK base URL doc missing")
    if byok.get("model_required_for_byok") is not True:
        errors.append("BYOK model requirement missing")
    if byok.get("offline_requires_local_provider") is not True:
        errors.append("offline local provider doc missing")
    embedded = report.get("embedded_js_runs", {})
    if embedded.get("embedded_node_version") != "v22.22.3":
        errors.append("unexpected embedded Node version")
    loader = embedded.get("npm_loader_boundary", {})
    if loader.get("blocked_by_node_version_check") is not True:
        errors.append("npm-loader boundary not observed")
    if loader.get("optional_native_package_present") is not False:
        errors.append("optional native package unexpectedly present")
    acp = embedded.get("acp_boundary", {})
    if acp.get("authentication_required") is not True:
        errors.append("ACP auth boundary not observed")
    if acp.get("provider_requests") != 0:
        errors.append("ACP unexpectedly reached provider")
    session = report.get("provider_session", {})
    if session.get("cli", {}).get("exit_status") != 0:
        errors.append("provider session exit status not 0")
    if session.get("cli", {}).get("reply_ok_seen") is not True:
        errors.append("provider reply not seen")
    if session.get("cli", {}).get("login_prompt_seen") is not False:
        errors.append("login prompt seen")
    requests = session.get("server_requests", [])
    if len(requests) != 1:
        errors.append(f"unexpected provider request count: {len(requests)}")
    else:
        req = requests[0]
        if req.get("method") != "POST" or req.get("path") != "/v1/messages":
            errors.append("unexpected provider request path")
        if req.get("model") != MODEL or req.get("stream") is not True:
            errors.append("unexpected provider request model/stream")
        if req.get("messages", 0) < 1:
            errors.append("provider request has no messages")
        if req.get("auth_headers"):
            errors.append("provider request had auth headers")
    creds = session.get("credentials", {})
    if (
        creds.get("github_token_env_present")
        or creds.get("provider_api_key_env_present")
        or creds.get("provider_bearer_token_env_present")
        or creds.get("request_auth_headers")
    ):
        errors.append("credentials present in provider session")
    proof = session.get("proc_proof", {})
    if proof.get("all_executables_same_as_ozma_js") is not True:
        errors.append("process executable not ozma-js")
    if proof.get("all_exe_hashes_match_ozma_js") is not True:
        errors.append("process executable hash mismatch")
    if proof.get("libnode_mapped") is not True:
        errors.append("libnode not mapped")
    if proof.get("external_copilot_binary_seen") is not False:
        errors.append("external copilot binary seen")
    if proof.get("native_copilot_mappings") != 0:
        errors.append("native copilot mappings seen")
    for marker in (
        "offline_mode_logged",
        "custom_provider_anthropic_logged",
    ):
        if session.get("log_markers", {}).get(marker) is not True:
            errors.append(f"log marker missing: {marker}")
    if session.get("trusted_folder_persisted") is not False:
        errors.append("trusted folder persisted")
    if session.get("workdir_unchanged") is not True:
        errors.append("workdir changed")
    if session.get("disposable_cleaned") is not True:
        errors.append("disposable root not cleaned")
    if report.get("requirements", {}).get("no_upstream_edits") is not True:
        errors.append("no-upstream-edits flag false")
    if not report.get("limits"):
        errors.append("limits missing")
    return errors


def parse_args(argv: list[str]):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ozma-js", type=Path, default=DEFAULT_OZMA)
    parser.add_argument("--package", type=Path, default=DEFAULT_PACKAGE)
    parser.add_argument(
        "--output", type=Path, default=HERE / "results" / "session.json"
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
    tree_before, file_count = tree_digest(package_root)
    embedded_version = runtime_version(ozma)

    help_results, help_texts = run_help_checks(ozma, entry)
    documented_byok = parse_byok_documentation(help_texts, help_results)
    if not documented_byok["documented_account_free_loopback_byok"]:
        raise SystemExit("documented BYOK surface not found as expected")

    loader_boundary = run_npm_loader_boundary(ozma, loader, embedded_version)
    acp_boundary = run_acp_boundary(ozma, entry, embedded_version)
    provider_session = run_provider_session(ozma, entry)

    tree_after, file_count_after = tree_digest(package_root)
    package_unchanged = tree_before == tree_after and file_count == file_count_after
    hashes_after_match = all(
        sha256_file(path) == EXPECTED_HASHES[name]
        for name, path in (("index.js", entry), ("app.js", app), ("npm-loader.js", loader))
    )

    report = {
        "research": "Copilot 1.0.63 official JS fallback and documented BYOK loopback",
        "scope": (
            "Separate research only under session/newer using the npm-installed "
            "official package in an isolated temporary research prefix; "
            "preview pins and sibling files are not edited."
        ),
        "package": {
            "name": "@github/copilot",
            "version": EXPECTED_VERSION,
            "commit": EXPECTED_COMMIT,
            "install_command": (
                "npm install --ignore-scripts --omit=optional --no-audit "
                "--no-fund @github/copilot@1.0.63"
            ),
            "optional_native_package_present": optional_present,
            "files": files,
            "package_tree_sha256": tree_before,
            "package_tree_sha256_after": tree_after,
            "file_count": file_count,
            "unchanged": package_unchanged and hashes_after_match,
        },
        "network": policy,
        "documented_byok": documented_byok,
        "embedded_js_runs": {
            "host_entry": "ozma-js calling official index.js",
            "embedded_node_version": embedded_version,
            "help": help_results,
            "npm_loader_boundary": loader_boundary,
            "acp_boundary": acp_boundary,
        },
        "provider_session": provider_session,
        "requirements": {
            "documented_account_free_loopback_byok": documented_byok[
                "documented_account_free_loopback_byok"
            ],
            "official_package_version": EXPECTED_VERSION,
            "official_entry_hashes_verified": True,
            "official_js_entry_runs_under_embedded_ozma_js": True,
            "npm_loader_requires_node_24_or_native_optional": True,
            "acp_session_new_requires_github_auth": True,
            "local_synthetic_provider_used": True,
            "provider_request_succeeded": len(provider_session["server_requests"]) == 1
            and provider_session["cli"]["reply_ok_seen"],
            "github_login_or_token_used": False,
            "provider_credentials_used": False,
            "ambient_user_home_used": False,
            "external_network_allowed": False,
            "network_denial_enforced": True,
            "no_external_copilot_binary": True,
            "proc_proof_captured": True,
            "no_upstream_edits": package_unchanged and hashes_after_match,
            "preview_pins_replaced": False,
        },
        "limits": build_limits(),
    }
    report["requirements"]["no_external_copilot_binary"] = (
        provider_session["proc_proof"]["external_copilot_binary_seen"] is False
        and provider_session["proc_proof"]["all_executables_same_as_ozma_js"]
        is True
    )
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
