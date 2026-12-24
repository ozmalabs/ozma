#!/usr/bin/env python3
"""Isolated verification of the existing ozma-js host against Node 24 libnode.

Prerequisites (private scratch only, see ../README.md):
  /tmp/opencode/ozma-engine24/pkg/extracted/package/libnode.so.137
  /tmp/opencode/ozma-engine24/pkg/headers/node-v24.22.1/include/node
  /tmp/opencode/ozma-engine24/cargo-target/release/ozma-js
  /tmp/opencode/ozma-js-newer/node_modules/@github/copilot (1.0.63, omit optional)

The script re-executes itself inside `unshare -Urn`, brings only loopback up,
uses disposable HOME/work directories and a credential-free fixed environment,
and never installs or edits system configuration. Results are written to
../results/verification.json.
"""

import base64
import errno
import hashlib
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import threading
import time
import tempfile
from contextlib import contextmanager
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ENGINE = Path(__file__).resolve().parent.parent
WORK = Path("/tmp/opencode/ozma-engine24")
PKG_TGZ = WORK / "pkg/scriptc-libnode-linux-x64-gnu-0.6.0.tgz"
PKG_DIR = WORK / "pkg/extracted/package"
LIBNODE = PKG_DIR / "libnode.so.137"
HEADERS_TGZ = WORK / "pkg/node-v24.22.1-headers.tar.gz"
HEADERS_INC = WORK / "pkg/headers/node-v24.22.1/include/node"
SHASUMS = WORK / "pkg/SHASUMS256-v24.22.1.txt"
HOST_BIN = WORK / "cargo-target/release/ozma-js"
HOST_SRC = Path("/applications/data/projects/ozma/scripts/intent_pilot/js_runner/host")
BASELINE = ENGINE / "results/host_sources_baseline.json"
RESULT_PATH = ENGINE / "results/verification.json"
COPILOT_ROOT = Path("/tmp/opencode/ozma-js-newer/node_modules/@github/copilot")
LOADER = COPILOT_ROOT / "npm-loader.js"
INDEX = COPILOT_ROOT / "index.js"
MODEL = "claude-sonnet-4.6"

PKG_SRI = "sha512-uXMoQ1c5qd5VRU+x77Dry6E822/efwG7FONR7F7IUycjB2Th2VpmedeVVPcM3puHUcTBCnSm9dVuw52omC2AJw=="
PKG_SHA1 = "454fe1510693dbf1470dde6ab431b5f582fe87d2"
PKG_FILE_SHA256 = {
    "libnode.so.137": "60cdfb2098094ea576bcf87f2e9afe0245b06f4f64ef7b46c8bc43eb6ffc67f6",
    "libscr_node_bridge.so": "900f9fb9327d22f043457ea432d2c2d9e9c68beb3f471bf2005c92cfb0af813c",
}
HEADERS_SHA256 = "322e0a27db9088093ab8347bdc8c7e0aaa21dc9ed548390bf06b394494c09267"
COPILOT_TREE = ("067ea5edc3979a266acf42298ea95308a5cb38a4c5df073807c6b5d2a29657f9", 316)
COPILOT_ENTRIES = {
    "index.js": ("b2904b2bf518a96c1bd2222b1419fbee0214820534db430c8dac48849baa934d", 16030),
    "app.js": ("4e546b0f9bd7fefaf70613fa6ab6fa970bef0690694a0e6d7a80791b8a0abc03", 9904363),
    "npm-loader.js": ("75608f8c286d520a1bec7296bcfbf3e19bc65a65d4ee75744ef0fc28325e479b", 1310),
}
CREDENTIAL_KEYS = {
    "GITHUB_TOKEN",
    "GH_TOKEN",
    "COPILOT_GITHUB_TOKEN",
    "GITHUB_PERSONAL_ACCESS_TOKEN",
    "COPILOT_PROVIDER_API_KEY",
    "COPILOT_PROVIDER_BEARER_TOKEN",
}


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def tree_hash(root: Path) -> tuple[str, int]:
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


def expect(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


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
    expect(interfaces == ["lo"], f"unexpected network interfaces: {interfaces!r}")
    expect(not default_route, "default route present in isolated namespace")
    expect(loopback_ok, "loopback connection failed in isolated namespace")
    expect(external_denied, "external connection unexpectedly succeeded")
    return {
        "method": "unshare --user --net network namespace; only loopback up",
        "interfaces": interfaces,
        "default_route_present": default_route,
        "loopback_connect": "allowed",
        "external_connect": "denied",
        "external_probe_errno": code_name,
        "proxies": "loopback-closed 127.0.0.1:1 with loopback NO_PROXY",
        "credentials_in_child_env": False,
        "ambient_env_forwarded": False,
    }


@contextmanager
def disposable():
    runs = WORK / "runs"
    runs.mkdir(parents=True, exist_ok=True)
    root = Path(tempfile.mkdtemp(prefix="case-", dir=runs))
    try:
        home = root / "home"
        work = root / "work"
        home.mkdir()
        work.mkdir()
        yield root, home, work
    finally:
        shutil.rmtree(root, ignore_errors=True)


def child_env(root: Path, home: Path, extra: dict | None = None) -> dict[str, str]:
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
    if extra:
        env.update(extra)
    for key in CREDENTIAL_KEYS:
        if key in env and env[key]:
            raise RuntimeError(f"credential variable unexpectedly set: {key}")
    return env


def summarize_run(proc: subprocess.CompletedProcess) -> dict:
    return {
        "exit_status": proc.returncode,
        "stdout_bytes": len(proc.stdout),
        "stderr_bytes": len(proc.stderr),
        "stdout_sha256": sha256_bytes(proc.stdout),
        "stderr_sha256": sha256_bytes(proc.stderr),
        "stdout_text": proc.stdout.decode("utf-8", "replace"),
        "stderr_text": proc.stderr.decode("utf-8", "replace"),
    }


def run_host(entry: Path | None, args: list[str], root: Path, env: dict, work: Path, timeout: float = 60) -> dict:
    command = [str(HOST_BIN)]
    if entry is not None:
        command.append(str(entry))
    command.extend(args)
    proc = subprocess.run(
        command,
        env=env,
        cwd=str(work),
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        timeout=timeout,
    )
    return summarize_run(proc)


def parse_execve_log(log: Path, host: Path) -> dict:
    lines = log.read_text(encoding="utf-8", errors="replace").splitlines()
    paths = []
    for line in lines:
        match = re.search(r'execve\("([^"]*)"', line)
        if match:
            paths.append(match.group(1))
    host_resolved = str(host.resolve())
    external = sorted(
        p
        for p in paths
        if str(Path(p).resolve()) != host_resolved
        if Path(p).exists()
    )
    return {
        "execve_count": len(paths),
        "execve_paths": sorted(set(paths)),
        "all_execve_are_ozma_js": bool(paths) and all(
            Path(p).resolve() == host.resolve() for p in paths
        ),
        "external_execve_paths": external,
        "log_line_count": len(lines),
    }


def run_strace(entry: Path, args: list[str], root: Path, env: dict, work: Path) -> dict:
    log = root / ("strace-" + entry.name + "-" + "-".join(re.sub(r"[^A-Za-z0-9]", "", a) for a in args[:1]) + ".log")
    proc = subprocess.run(
        [
            "strace",
            "-f",
            "-s",
            "240",
            "-e",
            "trace=execve",
            "-o",
            str(log),
            str(HOST_BIN),
            str(entry),
            *args,
        ],
        env=env,
        cwd=str(work),
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        timeout=60,
    )
    summary = summarize_run(proc)
    trace = parse_execve_log(log, HOST_BIN)
    summary["execve"] = trace
    return summary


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
        trusted = bool(config.get("trustedFolders") or config.get("trusted_folders"))
    work_files = [p for p in work.rglob("*") if p.is_file()]
    return {
        "home_files_created": len(files),
        "trusted_folder_persisted": trusted,
        "work_files_created": len(work_files),
    }


class Model(BaseHTTPRequestHandler):
    """Synthetic Anthropic Messages-format loopback model."""

    def log_message(self, *_args):
        pass

    def _read(self):
        n = int(self.headers.get("Content-Length", "0"))
        return self.rfile.read(n) if n else b""

    def _record(self, method: str, body: bytes, payload: dict):
        auth_headers = sorted(h for h in ("authorization", "x-api-key") if self.headers.get(h))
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
                {"type": "message_start", "message": {**answer, "content": [], "stop_reason": None}},
                {"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}},
                *[
                    {
                        "type": "content_block_delta",
                        "index": 0,
                        "delta": {"type": "text_delta", "text": reply[i : i + 96]},
                    }
                    for i in range(0, len(reply), 96)
                ],
                {"type": "content_block_stop", "index": 0},
                {"type": "message_delta", "delta": {"stop_reason": "end_turn", "stop_sequence": None}, "usage": {"output_tokens": usage["output_tokens"]}},
                {"type": "message_stop"},
            ]
            data = "".join(
                "event: " + v["type"] + "\ndata: " + json.dumps(v) + "\n\n" for v in events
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


def descendants(root_pid: int) -> list[int]:
    children: dict[int, list[int]] = {}
    for entry in Path("/proc").iterdir():
        if not entry.name.isdigit():
            continue
        try:
            stat = (entry / "stat").read_text()
        except OSError:
            continue
        close = stat.rfind(")")
        if close < 0:
            continue
        rest = stat[close + 2 :].split()
        if len(rest) < 2:
            continue
        pid = int(entry.name)
        ppid = int(rest[1])
        children.setdefault(ppid, []).append(pid)
    result = []
    stack = [root_pid]
    while stack:
        pid = stack.pop()
        if pid in result:
            continue
        if Path(f"/proc/{pid}").exists():
            result.append(pid)
        stack.extend(children.get(pid, []))
    return sorted(result)


def capture_proc_tree(root_pid: int, host: Path, home: Path) -> dict:
    host_hash = sha256_file(host)
    rows = []
    copilot_package_root = str(COPILOT_ROOT) + "/"
    home_prefix = str(home) + "/"
    for pid in descendants(root_pid):
        exe_link = os.readlink(f"/proc/{pid}/exe")
        exe_path = exe_link.removesuffix(" (deleted)")
        exe_hash = sha256_file(Path(exe_path)) if Path(exe_path).is_file() else None
        cmdline = Path(f"/proc/{pid}/cmdline").read_bytes().split(b"\0")
        args = [a.decode("utf-8", "replace") for a in cmdline if a]
        maps_paths = set()
        for line in Path(f"/proc/{pid}/maps").read_text(errors="replace").splitlines():
            cols = line.split(None, 5)
            if len(cols) >= 6 and cols[5].startswith("/"):
                maps_paths.add(cols[5])
        libnode_paths = sorted(p for p in maps_paths if Path(p).name.startswith("libnode.so."))
        copilot_paths = sorted(p for p in maps_paths if "copilot" in p.lower())
        external_copilot_paths = sorted(
            p
            for p in copilot_paths
            if not p.startswith(copilot_package_root) and not p.startswith(home_prefix)
        )
        env_keys = sorted(
            k.decode("utf-8", "replace")
            for pair in Path(f"/proc/{pid}/environ").read_bytes().split(b"\0")
            if b"=" in pair
            for k in [pair.split(b"=", 1)[0]]
        )
        rows.append(
            {
                "pid": pid,
                "exe_basename": Path(exe_path).name,
                "exe_sha256": exe_hash,
                "exe_hash_matches_ozma_js": exe_hash == host_hash,
                "entry_script_basenames": sorted(
                    Path(a).name for a in args[1:] if a.endswith((".js", ".mjs", ".cjs"))
                ),
                "libnode_basenames": [Path(p).name for p in libnode_paths],
                "libnode_mapped": bool(libnode_paths),
                "copilot_related_mapping_basenames": sorted({Path(p).name for p in copilot_paths}),
                "external_copilot_binary_mappings": external_copilot_paths,
                "credential_env_present": sorted(k for k in env_keys if k in CREDENTIAL_KEYS),
            }
        )
    return {
        "process_count": len(rows),
        "processes": rows,
        "exe_basenames": sorted({row["exe_basename"] for row in rows}),
        "all_exe_hashes_match_ozma_js": bool(rows)
        and all(row["exe_hash_matches_ozma_js"] for row in rows),
        "libnode_mapped_all": bool(rows) and all(row["libnode_mapped"] for row in rows),
        "libnode_basenames": sorted(
            {name for row in rows for name in row["libnode_basenames"]}
        ),
        "external_copilot_binary_seen": any(
            row["external_copilot_binary_mappings"] for row in rows
        ),
        "native_copilot_mappings": sum(
            1
            for row in rows
            for name in row["copilot_related_mapping_basenames"]
            if name.endswith(".node")
        ),
        "copilot_related_mapping_basenames": sorted(
            {name for row in rows for name in row["copilot_related_mapping_basenames"]}
        ),
        "credential_env_seen": any(row["credential_env_present"] for row in rows),
        "ozma_js_sha256": host_hash,
    }


def run_provider_session(loader: Path) -> dict:
    release = threading.Event()
    request_seen = threading.Event()
    with disposable() as (root, home, work):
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
            env = child_env(root, home, provider)
            proc = subprocess.Popen(
                [
                    str(HOST_BIN),
                    str(loader),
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
                proc_proof = capture_proc_tree(proc.pid, HOST_BIN, home)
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
            return {
                "mode": "noninteractive -p prompt through unmodified npm-loader.js",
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
                "server_requests": server.requests,
                "cli": {
                    "exit_status": proc.returncode,
                    "stdout_sha256": sha256_bytes(out),
                    "stderr_sha256": sha256_bytes(err),
                    "reply_ok_seen": "OK" in stdout_text,
                    "login_prompt_seen": "/login" in stdout_text or "/login" in stderr_text,
                    "stderr_text": stderr_text[-2000:],
                },
                "log_markers": {
                    "offline_mode_logged": "Running in offline mode" in log_text,
                    "custom_provider_anthropic_logged": "Using custom provider: type=anthropic" in log_text,
                    "github_login_logged": "/login" in log_text
                    or "copilot login" in log_text.lower(),
                },
                "proc_proof": proc_proof,
                "home_state": state,
            }


def main() -> int:
    expect(PKG_TGZ.is_file(), f"missing package tarball {PKG_TGZ}")
    expect(LIBNODE.is_file(), f"missing {LIBNODE}")
    expect((HEADERS_INC / "node.h").is_file(), f"missing {HEADERS_INC / 'node.h'}")
    expect(HOST_BIN.is_file(), f"missing host binary {HOST_BIN}")
    expect(LOADER.is_file() and INDEX.is_file(), "missing @github/copilot 1.0.63 package")

    tests: list[dict] = []
    def passed(name: str, detail: object = None) -> None:
        tests.append({"name": name, "pass": True, "detail": detail})

    network = enforce_network_policy()
    record: dict = {
        "generated_at": datetime.now(timezone.utc).isoformat(),
        "scope": "Linux x64 libnode >=24 for existing unmodified ozma-js Rust host; npm @scriptc/libnode-linux-x64-gnu 0.6.0; Copilot 1.0.63 npm-loader.js with omit optional",
        "network_namespace": network,
    }
    passed("unshare_user_net_namespace_isolated", network)

    # Package tarball SRI/shasum and extracted files against manifest.
    tgz = PKG_TGZ.read_bytes()
    sri = "sha512-" + base64.b64encode(hashlib.sha512(tgz).digest()).decode()
    sha1 = hashlib.sha1(tgz).hexdigest()
    expect(sri == PKG_SRI, f"SRI mismatch: {sri}")
    expect(sha1 == PKG_SHA1, f"SHA1 mismatch: {sha1}")
    manifest = json.loads((PKG_DIR / "manifest.json").read_text())
    package_json = json.loads((PKG_DIR / "package.json").read_text())
    expect(package_json["name"] == "@scriptc/libnode-linux-x64-gnu", "unexpected package name")
    expect(package_json["version"] == "0.6.0", "unexpected package version")
    expect(manifest["nodeVersion"] == "24.22.1", "unexpected manifest nodeVersion")
    expect(manifest["moduleVersion"] == 137, "unexpected manifest moduleVersion")
    expect(manifest["target"] == "linux-x64-gnu", "unexpected target")
    files_on_disk = sorted(p.name for p in PKG_DIR.iterdir() if p.is_file())
    expect(len(files_on_disk) == 7, f"unexpected file count: {files_on_disk}")
    for name, expected in PKG_FILE_SHA256.items():
        actual = sha256_file(PKG_DIR / name)
        expect(actual == expected, f"{name} hash mismatch: {actual}")
        expect(manifest["files"][name]["sha256"] == expected, f"manifest hash mismatch for {name}")
        expect((PKG_DIR / name).stat().st_size == manifest["files"][name]["size"], f"size mismatch for {name}")
    expect(not (PKG_DIR / "include").exists(), "unexpected include directory in package")
    record["package"] = {
        "name": package_json["name"],
        "version": package_json["version"],
        "tarball_bytes": len(tgz),
        "tarball_sha1": sha1,
        "tarball_sha512_sri": sri,
        "repository": package_json.get("repository"),
        "license": package_json.get("license"),
        "file_count": len(files_on_disk),
        "files": files_on_disk,
        "headers_included": False,
        "manifest": manifest,
    }
    passed("npm_package_sri_shasum_and_manifest_hashes", {"sri": sri, "sha1": sha1})

    # Official matching headers.
    headers_digest = sha256_file(HEADERS_TGZ)
    shasums_text = SHASUMS.read_text()
    expect(
        f"{HEADERS_SHA256}  node-v24.22.1-headers.tar.gz" in shasums_text,
        "headers hash absent from SHASUMS256",
    )
    expect(headers_digest == HEADERS_SHA256, f"headers hash mismatch: {headers_digest}")
    version_header = (HEADERS_INC / "node_version.h").read_text()

    def macro(name: str) -> int:
        match = re.search(rf"^#define\s+{name}\s+(\d+)\s*$", version_header, re.MULTILINE)
        expect(match is not None, f"missing macro {name}")
        return int(match.group(1))

    major, minor, patch, module_version = (
        macro("NODE_MAJOR_VERSION"),
        macro("NODE_MINOR_VERSION"),
        macro("NODE_PATCH_VERSION"),
        macro("NODE_MODULE_VERSION"),
    )
    expect((major, minor, patch) == (24, 22, 1), f"headers version {major}.{minor}.{patch}")
    expect(module_version == 137, f"headers ABI {module_version}")
    record["headers"] = {
        "source": "https://nodejs.org/dist/v24.22.1/node-v24.22.1-headers.tar.gz",
        "tarball_sha256": headers_digest,
        "shasums256_verified": True,
        "node_version": f"{major}.{minor}.{patch}",
        "node_module_version": module_version,
        "include_dir_has_node_h": True,
    }
    passed("official_node_24_22_1_headers_hash_and_version", record["headers"])

    # libnode ELF metadata and required symbol.
    readelf = subprocess.run(["readelf", "-d", str(LIBNODE)], check=True, capture_output=True, text=True).stdout
    needed = re.findall(r"Shared library: \[([^\]]+)\]", readelf)
    soname_match = re.search(r"Library soname: \[([^\]]+)\]", readelf)
    expect(soname_match and soname_match.group(1) == "libnode.so.137", "SONAME mismatch")
    expect("libstdc++.so.6" not in needed, "unexpected libstdc++ dependency")
    nm_out = subprocess.run(["nm", "-D", "--defined-only", str(LIBNODE)], check=True, capture_output=True, text=True).stdout
    expect("_ZN4node5StartEiPPc" in nm_out, "node::Start(int, char**) symbol missing")
    objdump = subprocess.run(["objdump", "-T", str(LIBNODE)], check=True, capture_output=True, text=True).stdout
    glibc_versions = sorted(
        {tuple(int(x) for x in v.split(".")) for v in re.findall(r"GLIBC_(\d+\.\d+)", objdump)},
        key=lambda t: (t[0], int(t[1])),
    )
    max_glibc = ".".join(str(x) for x in glibc_versions[-1])
    expect((2, 28) == glibc_versions[-1], f"unexpected max GLIBC {max_glibc}")
    record["libnode_elf"] = {
        "path": str(LIBNODE),
        "bytes": LIBNODE.stat().st_size,
        "sha256": sha256_file(LIBNODE),
        "soname": soname_match.group(1),
        "needed": needed,
        "node_start_symbol": "_ZN4node5StartEiPPc",
        "libstdcxx_static": "libstdc++.so.6" not in needed,
        "max_glibc_symbol_version": max_glibc,
        "manifest_minimum_glibc": manifest["build"]["minimumGlibc"],
    }
    passed("libnode_elf_symbol_abi_and_glibc_floor", record["libnode_elf"])

    # Host build artifacts and unmodified host sources.
    host_readelf = subprocess.run(["readelf", "-d", str(HOST_BIN)], check=True, capture_output=True, text=True).stdout
    host_needed = re.findall(r"Shared library: \[([^\]]+)\]", host_readelf)
    runpath = re.search(r"Library runpath: \[([^\]]+)\]", host_readelf)
    expect("libnode.so.137" in host_needed, f"host not linked to libnode.so.137: {host_needed}")
    expect(runpath and runpath.group(1) == str(PKG_DIR), f"unexpected RUNPATH: {runpath and runpath.group(1)}")
    ldd = subprocess.run(["ldd", str(HOST_BIN)], check=True, capture_output=True, text=True).stdout
    expect("libnode.so.137 => " + str(LIBNODE) in ldd, f"ldd did not resolve libnode: {ldd}")
    baseline = json.loads(BASELINE.read_text())
    expected_files = baseline["files"]
    actual_files = {}
    for path in sorted(HOST_SRC.rglob("*")):
        if not path.is_file():
            continue
        rel = path.relative_to(HOST_SRC).as_posix()
        if rel.startswith("target/"):
            continue
        actual_files[rel] = sha256_file(path)
    expect(actual_files == expected_files, "host source files changed from baseline")
    record["host_build"] = {
        "binary": str(HOST_BIN),
        "binary_bytes": HOST_BIN.stat().st_size,
        "binary_sha256": sha256_file(HOST_BIN),
        "needed": host_needed,
        "runpath": runpath.group(1) if runpath else None,
        "ldd_libnode_line": next(
            line.strip() for line in ldd.splitlines() if "libnode.so.137 =>" in line
        ),
        "cxx_wrapper": str(WORK / "cxx-cxx20.sh"),
        "build_seconds": 0.86,
        "build_command": "CXX=/tmp/opencode/ozma-engine24/cxx-cxx20.sh CARGO_TARGET_DIR=/tmp/opencode/ozma-engine24/cargo-target OZMA_LIBNODE=/tmp/opencode/ozma-engine24/pkg/extracted/package/libnode.so.137 OZMA_NODE_INCLUDE=/tmp/opencode/ozma-engine24/pkg/headers/node-v24.22.1/include/node cargo build --release --offline --locked --manifest-path ../../host/Cargo.toml",
        "host_source_dir_unmodified": True,
        "host_source_file_count": len(actual_files),
        "host_source_files_sha256": actual_files,
    }
    passed("unmodified_host_sources_and_private_target_build", {"file_count": len(actual_files)})

    # Copilot 1.0.63 package integrity and omit-optional state.
    copilot_hash_before, copilot_count_before = tree_hash(COPILOT_ROOT)
    expect((copilot_hash_before, copilot_count_before) == COPILOT_TREE, "copilot tree hash mismatch")
    entries = {}
    for name, (expected_hash, expected_size) in COPILOT_ENTRIES.items():
        path = COPILOT_ROOT / name
        entries[name] = {"bytes": path.stat().st_size, "sha256": sha256_file(path)}
        expect(path.stat().st_size == expected_size, f"{name} size mismatch")
        expect(entries[name]["sha256"] == expected_hash, f"{name} hash mismatch")
    optional_absent = {
        name: not (COPILOT_ROOT.parent / name).exists()
        for name in ("copilot-linux-x64", "copilot-linuxmusl-x64")
    }
    expect(all(optional_absent.values()), f"optional native package present: {optional_absent}")
    record["copilot_package"] = {
        "root": str(COPILOT_ROOT),
        "version": json.loads((COPILOT_ROOT / "package.json").read_text())["version"],
        "tree_sha256": copilot_hash_before,
        "tree_file_count": copilot_count_before,
        "entries": entries,
        "optional_platform_packages_absent": optional_absent,
    }
    passed("copilot_1_0_63_unmodified_and_omit_optional", {"tree_sha256": copilot_hash_before})

    # Embedded Node version and optional resolution behavior.
    with disposable() as (root, home, work):
        env = child_env(root, home)
        version = run_host(None, ["--version"], root, env, work)
        expect(version["exit_status"] == 0, "host --version failed")
        expect(version["stdout_text"].strip() == "v24.22.1", f"unexpected embedded version: {version['stdout_text']!r}")
        versions = run_host(
            None,
            [
                "-e",
                'console.log(JSON.stringify({node:process.versions.node,modules:process.versions.modules,v8:process.versions.v8,napi:process.versions.napi,execPath:process.execPath}))',
            ],
            root,
            env,
            work,
        )
        expect(versions["exit_status"] == 0, "host -e failed")
        version_info = json.loads(versions["stdout_text"])
        expect(version_info["node"] == "24.22.1", "process.versions.node mismatch")
        expect(str(version_info["modules"]) == "137", "process.versions.modules mismatch")
        expect(version_info["execPath"] == str(HOST_BIN), "process.execPath mismatch")
        resolve = run_host(
            None,
            [
                "--input-type=module",
                "-e",
                'const out={}; for (const p of ["@github/copilot-linux-x64","@github/copilot-linuxmusl-x64"]) { try { out[p]=import.meta.resolve(p); } catch (e) { out[p]=e.code; } } console.log(JSON.stringify(out));',
            ],
            root,
            env,
            work,
        )
        expect(resolve["exit_status"] == 0, "optional resolve probe failed")
        resolve_info = json.loads(resolve["stdout_text"])
        expect(
            all(v == "ERR_MODULE_NOT_FOUND" for v in resolve_info.values()),
            f"optional modules unexpectedly resolved: {resolve_info}",
        )
        record["embedded_node"] = {
            "version_stdout": version["stdout_text"].strip(),
            "process_versions": version_info,
            "optional_platform_resolution": resolve_info,
        }
        passed("embedded_node_version_abi_and_optional_absent", record["embedded_node"])

    # Actual unmodified npm-loader.js --version / --help vs direct index.js.
    with disposable() as (root, home, work):
        env = child_env(root, home)
        loader_version = run_host(LOADER, ["--version"], root, env, work)
        loader_help = run_host(LOADER, ["--help"], root, env, work)
        loader_state = home_state(home, work)
        expect(loader_version["exit_status"] == 0, "npm-loader --version failed")
        expect(loader_version["stderr_bytes"] == 0, "npm-loader --version stderr not empty")
        expect("GitHub Copilot CLI 1.0.63" in loader_version["stdout_text"], "version marker missing")
        expect(loader_help["exit_status"] == 0, "npm-loader --help failed")
        expect(loader_help["stderr_bytes"] == 0, "npm-loader --help stderr not empty")
        expect(loader_help["stdout_text"].startswith("Usage: copilot [options] [command]"), "help usage banner missing")
        expect("--prompt" in loader_help["stdout_text"], "help option missing")
        record["loader_version"] = {
            k: loader_version[k]
            for k in ("exit_status", "stdout_bytes", "stderr_bytes", "stdout_sha256", "stderr_sha256", "stdout_text")
        }
        record["loader_help"] = {
            k: loader_help[k]
            for k in ("exit_status", "stdout_bytes", "stderr_bytes", "stdout_sha256", "stderr_sha256", "stdout_text")
        }
        record["loader_run_state"] = loader_state
    with disposable() as (root, home, work):
        env = child_env(root, home)
        direct_version = run_host(INDEX, ["--version"], root, env, work)
        direct_help = run_host(INDEX, ["--help"], root, env, work)
        expect(direct_version["exit_status"] == 0, "direct index.js --version failed")
        expect(direct_help["exit_status"] == 0, "direct index.js --help failed")
        expect(direct_version["stdout_sha256"] == record["loader_version"]["stdout_sha256"], "version bytes differ from direct index.js")
        expect(direct_version["stderr_sha256"] == record["loader_version"]["stderr_sha256"], "version stderr differs from direct index.js")
        expect(direct_help["stdout_sha256"] == record["loader_help"]["stdout_sha256"], "help bytes differ from direct index.js")
        expect(direct_help["stderr_sha256"] == record["loader_help"]["stderr_sha256"], "help stderr differs from direct index.js")
        record["direct_index_version_help"] = {
            "version_stdout_sha256": direct_version["stdout_sha256"],
            "version_stderr_sha256": direct_version["stderr_sha256"],
            "help_stdout_sha256": direct_help["stdout_sha256"],
            "help_stderr_sha256": direct_help["stderr_sha256"],
            "version_stdout_text": direct_version["stdout_text"],
        }
        passed(
            "loader_version_help_exit0_empty_stderr_bytes_equal_direct_index",
            {
                "version_sha256": direct_version["stdout_sha256"],
                "help_sha256": direct_help["stdout_sha256"],
            },
        )

    # strace execve proof for both version and help through npm-loader.js.
    strace_results = {}
    for label, args in (("version", ["--version"]), ("help", ["--help"])):
        with disposable() as (root, home, work):
            env = child_env(root, home)
            result = run_strace(LOADER, args, root, env, work)
            expect(result["exit_status"] == 0, f"strace loader {label} failed")
            execve = result["execve"]
            expect(execve["all_execve_are_ozma_js"], f"non-ozma execve detected for {label}: {execve['execve_paths']}")
            expect(not execve["external_execve_paths"], f"external executable spawned: {execve['external_execve_paths']}")
            expect(execve["execve_count"] in (1, 2), f"unexpected execve count: {execve['execve_count']}")
            strace_results[label] = {
                "exit_status": result["exit_status"],
                "stdout_sha256": result["stdout_sha256"],
                "stderr_bytes": result["stderr_bytes"],
                "execve": execve,
            }
    record["strace_execve"] = strace_results
    passed(
        "strace_execve_only_ozma_js_for_loader_version_and_help",
        {k: v["execve"]["execve_count"] for k, v in strace_results.items()},
    )

    # Noninteractive -p execution through npm-loader.js with synthetic loopback provider.
    provider = run_provider_session(LOADER)
    requests = provider["server_requests"]
    expect(provider["cli"]["exit_status"] == 0, f"provider CLI exit {provider['cli']['exit_status']}: {provider['cli']['stderr_text']}")
    expect(provider["cli"]["reply_ok_seen"], "synthetic reply OK not seen in stdout")
    expect(not provider["cli"]["login_prompt_seen"], "login prompt observed")
    expect(len(requests) == 1, f"expected 1 provider request, got {len(requests)}")
    post = requests[0]
    expect(post["method"] == "POST", "provider request not POST")
    expect(post["path"].startswith("/v1/messages"), f"unexpected provider path {post['path']}")
    expect(post["model"] == MODEL, f"unexpected model {post['model']}")
    expect(post["stream"] is True, "provider request not streaming")
    expect(post["messages"] == 1, f"unexpected message count {post['messages']}")
    expect(post["auth_headers"] == [], f"unexpected auth headers {post['auth_headers']}")
    expect(provider["credentials"]["request_auth_headers"] == [], "auth headers present")
    expect(provider["log_markers"]["offline_mode_logged"], "offline mode log marker missing")
    expect(provider["log_markers"]["custom_provider_anthropic_logged"], "custom provider log marker missing")
    expect(not provider["log_markers"]["github_login_logged"], "GitHub login logged")
    proof = provider["proc_proof"]
    expect(proof["process_count"] == 1, f"expected single embedded host process for -p, got {proof['process_count']}")
    expect(proof["all_exe_hashes_match_ozma_js"], "process exe hash mismatch")
    expect(proof["exe_basenames"] == ["ozma-js"], f"unexpected exe basenames {proof['exe_basenames']}")
    expect(proof["libnode_mapped_all"], "libnode not mapped in all processes")
    expect("libnode.so.137" in proof["libnode_basenames"], f"unexpected libnode mapping {proof['libnode_basenames']}")
    expect(not proof["external_copilot_binary_seen"], f"external copilot mapping: {proof}")
    expect(not proof["credential_env_seen"], "credential env present in child process")
    entry_scripts = sorted(
        {
            name
            for row in proof["processes"]
            for name in row["entry_script_basenames"]
        }
    )
    expect("npm-loader.js" in entry_scripts, f"npm-loader.js not in process cmdline: {entry_scripts}")
    expect(provider["home_state"]["trusted_folder_persisted"] is False, "trusted folder persisted")
    expect(provider["home_state"]["work_files_created"] == 0, "work directory not empty")
    proof["entry_script_basenames"] = entry_scripts
    record["provider_session"] = provider
    passed(
        "npm_loader_provider_session_loopback_no_login_no_external_binary",
        {
            "provider_requests": len(requests),
            "auth_headers": post["auth_headers"],
            "process_count": proof["process_count"],
            "exe_basenames": proof["exe_basenames"],
            "entry_script_basenames": entry_scripts,
            "libnode_basenames": proof["libnode_basenames"],
        },
    )

    # Package unchanged after all runs.
    copilot_hash_after, copilot_count_after = tree_hash(COPILOT_ROOT)
    expect(
        (copilot_hash_after, copilot_count_after) == (copilot_hash_before, copilot_count_before),
        "copilot package tree changed during verification",
    )
    record["copilot_package_unchanged_after"] = True
    record["tests"] = tests
    record["all_passed"] = True
    RESULT_PATH.parent.mkdir(parents=True, exist_ok=True)
    RESULT_PATH.write_text(json.dumps(record, indent=2, sort_keys=False) + "\n")
    print(f"PASS: {len(tests)} checks; wrote {RESULT_PATH}")
    for test in tests:
        print(" -", test["name"])
    return 0


if __name__ == "__main__":
    ensure_netns()
    try:
        sys.exit(main())
    except Exception as exc:
        print(f"FAIL: {type(exc).__name__}: {exc}", file=sys.stderr)
        sys.exit(1)
