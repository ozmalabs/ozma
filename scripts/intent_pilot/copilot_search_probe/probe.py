"""P3 feasibility probe: Copilot grep tool -> PATH rg bridge -> /usr/bin/rg.

The probe uses only a synthetic loopback model, isolated temporary homes, and
disposable owned fixtures. It records counts and equality booleans only; it
never writes queries, paths, command output, or environment values into the
report.
"""

from __future__ import annotations

import argparse
import ctypes
import json
import os
import select
import shutil
import struct
import subprocess
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

PROJECT_DIR = Path(__file__).resolve().parent
DEFAULT_COPILOT = Path(
    "/tmp/opencode/e-copilot/node_modules/@github/copilot-linux-x64/copilot"
)
EXPECTED_COPILOT_VERSION = "1.0.129"
REAL_RG = Path("/usr/bin/rg")
SYNTHETIC_MODEL = "synthetic-loopback"
SYNTHETIC_PROMPT = (
    "Run the supplied synthetic grep requests with the grep tool, then reply "
    "with the final synthetic acknowledgement."
)

# Fixed, wholly synthetic fixtures and search requests. Their contents and
# arguments are never included in the sanitized report.
FIXTURE_FILES = {
    "alpha.txt": (
        b"synthetic alpha one\n"
        b"needle beta two\n"
        b"synthetic gamma three\n"
        b"needle delta four\n"
    ),
    "nested/beta.md": b"needle uppercase NEEDLE\nother synthetic text\n",
    "nested/gamma.log": b"no synthetic match here\n",
}

SEARCH_PLAN = [
    {
        "pattern": "needle",
        "paths": "alpha.txt",
        "output_mode": "content",
        "-n": True,
    },
    {
        "pattern": "needle",
        "paths": "nested",
        "output_mode": "count",
        "glob": "*.md",
    },
    {
        "pattern": "NEEDLE",
        "paths": "nested/beta.md",
        "output_mode": "files_with_matches",
        "-i": True,
    },
    {
        "pattern": "absent-synthetic-token",
        "paths": "alpha.txt",
        "output_mode": "files_with_matches",
    },
]

NOT_CLAIMED = [
    "speed",
    "memory",
    "replacement of the main JS process",
    "production readiness",
    "non-Linux support",
]


class ProbeError(RuntimeError):
    """Error carrying only a sanitized category/counts, never raw data."""


def _safe_error(category: str, **counts: object) -> ProbeError:
    detail = " ".join(f"{key}={value}" for key, value in sorted(counts.items()))
    return ProbeError(f"{category} {detail}".strip())


class InotifyCount:
    """Count matching inotify events on one file without reading its content."""

    def __init__(self, path: Path, mask: int) -> None:
        self.path = path
        self.mask = mask
        self.libc = ctypes.CDLL(None, use_errno=True)
        self.fd = self.libc.inotify_init1(os.O_NONBLOCK | os.O_CLOEXEC)
        if self.fd < 0:
            raise _safe_error("inotify_init_failed")
        wd = self.libc.inotify_add_watch(
            self.fd, os.fsencode(str(path)), ctypes.c_uint32(mask)
        )
        if wd < 0:
            os.close(self.fd)
            raise _safe_error("inotify_watch_failed")
        self.wd = wd
        self.count = 0
        self._stop = threading.Event()
        self._thread = threading.Thread(target=self._run, daemon=True)
        self._thread.start()

    def _drain(self) -> None:
        total = 0
        while True:
            try:
                data = os.read(self.fd, 65536)
            except BlockingIOError:
                break
            if not data:
                break
            offset = 0
            while offset + 16 <= len(data):
                _wd, mask, _cookie, name_len = struct.unpack_from(
                    "iIII", data, offset
                )
                offset += 16 + name_len
                if mask & self.mask:
                    total += 1
        self.count += total

    def _run(self) -> None:
        while not self._stop.is_set():
            try:
                readable, _, _ = select.select([self.fd], [], [], 0.01)
            except (OSError, ValueError):
                break
            if readable:
                self._drain()

    def close(self) -> int:
        self._stop.set()
        self._thread.join(timeout=2)
        if self._thread.is_alive():
            os.close(self.fd)
            raise _safe_error("inotify_reader_stuck")
        try:
            self._drain()
        finally:
            os.close(self.fd)
        return self.count

    def __enter__(self) -> "InotifyCount":
        return self

    def __exit__(self, *_exc: object) -> None:
        if self._thread.is_alive():
            self.close()


def _minimal_rg_env() -> dict[str, str]:
    return {"PATH": "/usr/bin:/bin", "LANG": "C.UTF-8"}


def _write_fixture(root: Path) -> Path:
    scratch = root / "scratch"
    scratch.mkdir(mode=0o700)
    os.chmod(scratch, 0o700)
    (scratch / "nested").mkdir(mode=0o700)
    os.chmod(scratch / "nested", 0o700)
    for relative, content in FIXTURE_FILES.items():
        target = scratch / relative
        target.write_bytes(content)
        os.chmod(target, 0o600)
    return scratch


def _fixture_is_owned_and_private(scratch: Path) -> bool:
    uid = os.geteuid()
    entries = [scratch, *scratch.rglob("*")]
    if not entries:
        return False
    for entry in entries:
        stat = entry.lstat()
        if stat.st_uid != uid or stat.st_mode & 0o077:
            return False
    return True


def build_bridge() -> Path:
    cargo = shutil.which("cargo")
    if cargo is None:
        raise _safe_error("cargo_missing")
    target_dir = PROJECT_DIR / "target"
    env = {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "HOME": os.environ.get("HOME", "/tmp"),
        "LANG": "C.UTF-8",
        "CARGO_NET_OFFLINE": "true",
    }
    result = subprocess.run(
        [
            cargo,
            "build",
            "--release",
            "--offline",
            "--manifest-path",
            str(PROJECT_DIR / "Cargo.toml"),
            "--target-dir",
            str(target_dir),
        ],
        cwd=PROJECT_DIR,
        env=env,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        timeout=120,
    )
    if result.returncode != 0:
        raise _safe_error("bridge_build_failed", returncode=result.returncode)
    bridge = target_dir / "release" / "rg-bridge"
    if not bridge.is_file():
        raise _safe_error("bridge_binary_missing")
    return bridge


def _system_rg_version() -> str:
    result = subprocess.run(
        [str(REAL_RG), "--version"],
        env=_minimal_rg_env(),
        stdin=subprocess.DEVNULL,
        capture_output=True,
        timeout=10,
    )
    if result.returncode != 0:
        raise _safe_error("system_rg_version_failed")
    first = result.stdout.decode("utf-8", "replace").splitlines()[0:1]
    if not first:
        raise _safe_error("system_rg_version_empty")
    return first[0].split()[1]


def run_bridge_checks(bridge: Path, root: Path) -> dict[str, object]:
    """Compare direct /usr/bin/rg with the bridge through an isolated PATH entry."""

    scenario = root / "bridge"
    scenario.mkdir(mode=0o700)
    bin_dir = scenario / "bin"
    bin_dir.mkdir(mode=0o700)
    path_rg = bin_dir / "rg"
    path_rg.symlink_to(bridge)
    scratch = _write_fixture(scenario)

    # (args, stdin, expected forwarded status)
    cases = [
        (["-n", "-f", "-", "--", "alpha.txt"], b"needle\n", 0),
        (["-n", "--", "absent-synthetic-token", "alpha.txt"], b"", 1),
        (["-n", "--", "(", "alpha.txt"], b"", 2),
    ]
    env = _minimal_rg_env()
    exact = 0
    stdin_forwarded = False
    for case_number, (args, stdin, expected_rc) in enumerate(cases, start=1):
        direct = subprocess.run(
            [str(REAL_RG), *args],
            cwd=scratch,
            env=env,
            input=stdin,
            capture_output=True,
            timeout=10,
        )
        with InotifyCount(bridge, 0x20) as watch:  # IN_OPEN
            bridged = subprocess.run(
                [str(path_rg), *args],
                cwd=scratch,
                env=env,
                input=stdin,
                capture_output=True,
                timeout=10,
            )
            opens = watch.close()
        matched = (
            direct.returncode == expected_rc
            and bridged.returncode == direct.returncode
            and bridged.stdout == direct.stdout
            and bridged.stderr == direct.stderr
            and opens == 1
        )
        if not matched:
            raise _safe_error("bridge_passthrough_mismatch", case=case_number)
        exact += 1
        if args[:3] == ["-n", "-f", "-"]:
            if not direct.stdout:
                raise _safe_error("bridge_stdin_case_empty")
            stdin_forwarded = True
        # Let the watcher read this open before the next case.
        time.sleep(0.02)

    return {
        "direct_cases": len(cases),
        "direct_exact_matches": exact,
        "direct_bridge_invocations": exact,
        "stdin_forwarded": stdin_forwarded,
        "stdout_exact": True,
        "stderr_exact": True,
        "exit_status_exact": True,
    }


class _SyntheticModelHandler(BaseHTTPRequestHandler):
    def log_message(self, _format: str, *args: object) -> None:
        pass

    def log_error(self, _format: str, *args: object) -> None:
        pass

    def do_POST(self) -> None:
        try:
            length = int(self.headers.get("Content-Length", "0"))
            payload = json.loads(self.rfile.read(length))
        except Exception:
            self.send_response(400)
            self.end_headers()
            return

        with self.server.lock:
            self.server.request_count += 1
            messages = payload.get("messages") or []
            tools = payload.get("tools") or []
            names = [
                (tool.get("function") or tool).get("name")
                for tool in tools
                if isinstance(tool, dict)
            ]
            if names != ["grep"]:
                self.server.only_grep = False
            tool_messages = [
                message
                for message in messages
                if isinstance(message, dict) and message.get("role") == "tool"
            ]
            if len(tool_messages) > self.server.result_count:
                for message in tool_messages[self.server.result_count :]:
                    self.server.tool_results.append(message.get("content"))
                self.server.result_count = len(tool_messages)
            plan_index = len(tool_messages)
            model = payload.get("model", SYNTHETIC_MODEL)
            if plan_index < len(self.server.plan):
                args = self.server.plan[plan_index]
                self.server.tool_calls_emitted += 1
                message = {
                    "id": f"chatcmpl-synthetic-{self.server.request_count}",
                    "object": "chat.completion",
                    "created": int(time.time()),
                    "model": model,
                    "choices": [
                        {
                            "index": 0,
                            "message": {
                                "role": "assistant",
                                "content": None,
                                "tool_calls": [
                                    {
                                        "id": f"call_synthetic_{plan_index}",
                                        "type": "function",
                                        "function": {
                                            "name": "grep",
                                            "arguments": json.dumps(
                                                args, separators=(",", ":")
                                            ),
                                        },
                                    }
                                ],
                            },
                            "finish_reason": "tool_calls",
                        }
                    ],
                    "usage": {
                        "prompt_tokens": 16,
                        "completion_tokens": 8,
                        "total_tokens": 24,
                    },
                }
            else:
                if plan_index == len(self.server.plan):
                    self.server.final_returned += 1
                message = {
                    "id": f"chatcmpl-synthetic-{self.server.request_count}",
                    "object": "chat.completion",
                    "created": int(time.time()),
                    "model": model,
                    "choices": [
                        {
                            "index": 0,
                            "message": {
                                "role": "assistant",
                                "content": "SYNTHETIC_PROBE_DONE",
                            },
                            "finish_reason": "stop",
                        }
                    ],
                    "usage": {
                        "prompt_tokens": 16,
                        "completion_tokens": 4,
                        "total_tokens": 20,
                    },
                }
            stream = bool(payload.get("stream"))

        if stream:
            delta = {"role": "assistant"}
            choice_message = message["choices"][0]["message"]
            if choice_message.get("content") is not None:
                delta["content"] = choice_message["content"]
            if choice_message.get("tool_calls"):
                delta["tool_calls"] = [
                    {**call, "index": index}
                    for index, call in enumerate(choice_message["tool_calls"])
                ]
            chunks = [
                {
                    "id": message["id"],
                    "object": "chat.completion.chunk",
                    "created": message["created"],
                    "model": model,
                    "choices": [
                        {
                            "index": 0,
                            "delta": delta,
                            "finish_reason": None,
                        }
                    ],
                },
                {
                    "id": message["id"],
                    "object": "chat.completion.chunk",
                    "created": message["created"],
                    "model": model,
                    "choices": [
                        {
                            "index": 0,
                            "delta": {},
                            "finish_reason": message["choices"][0]["finish_reason"],
                        }
                    ],
                    "usage": message["usage"],
                },
            ]
            data = b"".join(
                ("data: " + json.dumps(chunk) + "\n\n").encode()
                for chunk in chunks
            ) + b"data: [DONE]\n\n"
            content_type = "text/event-stream"
        else:
            data = json.dumps(message).encode()
            content_type = "application/json"
        self.send_response(200)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def _run_synthetic_model(
    plan: list[dict[str, object]],
) -> tuple[ThreadingHTTPServer, threading.Thread]:
    server = ThreadingHTTPServer(("127.0.0.1", 0), _SyntheticModelHandler)
    server.daemon_threads = True
    server.lock = threading.Lock()
    server.plan = plan
    server.request_count = 0
    server.only_grep = True
    server.tool_results = []
    server.result_count = 0
    server.tool_calls_emitted = 0
    server.final_returned = 0
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return server, thread


def _copilot_env(
    scenario: Path, port: int, search_path: str, delegated: bool
) -> dict[str, str]:
    home = scenario / "home"
    tmp = scenario / "tmp"
    for directory in (
        home,
        home / ".copilot",
        tmp,
        scenario / "cache",
        scenario / "config",
        scenario / "state",
        scenario / "logs",
    ):
        directory.mkdir(mode=0o700, parents=True, exist_ok=True)
        os.chmod(directory, 0o700)

    env = {
        "HOME": str(home),
        "TMPDIR": str(tmp),
        "PATH": search_path,
        "LANG": "C.UTF-8",
        "LC_ALL": "C.UTF-8",
        "TERM": "dumb",
        "NO_COLOR": "1",
        "COPILOT_HOME": str(home / ".copilot"),
        "COPILOT_CACHE_HOME": str(scenario / "cache" / "copilot"),
        "XDG_CACHE_HOME": str(scenario / "cache"),
        "XDG_CONFIG_HOME": str(scenario / "config"),
        "XDG_STATE_HOME": str(scenario / "state"),
        "COPILOT_OFFLINE": "true",
        "COPILOT_AUTO_UPDATE": "false",
        "COPILOT_DISABLE_LOGIN_SHELL_ENV": "1",
        "COPILOT_PROVIDER_BASE_URL": f"http://127.0.0.1:{port}/v1",
        "COPILOT_PROVIDER_TYPE": "openai",
        "COPILOT_PROVIDER_API_KEY": "synthetic-loopback-fixture",
        "COPILOT_MODEL": SYNTHETIC_MODEL,
        "COPILOT_PROVIDER_MAX_PROMPT_TOKENS": "100000",
        "COPILOT_PROVIDER_MAX_OUTPUT_TOKENS": "4000",
        "USE_TGREP": "false",
        "HTTP_PROXY": "http://127.0.0.1:1",
        "HTTPS_PROXY": "http://127.0.0.1:1",
        "NO_PROXY": "localhost,127.0.0.1",
    }
    if delegated:
        env["USE_BUILTIN_RIPGREP"] = "false"
    return env


def _copilot_command(copilot: Path, scenario: Path) -> list[str]:
    return [
        str(copilot),
        "--no-auto-update",
        "--disable-builtin-mcps",
        "--disable-client-telemetry",
        "--no-custom-instructions",
        "--log-level",
        "none",
        "--log-dir",
        str(scenario / "logs"),
        "--output-format",
        "json",
        "--available-tools",
        "grep",
        "--allow-tool",
        "grep",
        "--model",
        SYNTHETIC_MODEL,
        "--stream",
        "off",
        "-p",
        SYNTHETIC_PROMPT,
    ]


def _run_copilot_scenario(
    copilot: Path,
    bridge: Path,
    scenario: Path,
    delegated: bool,
    plan: list[dict[str, object]],
) -> dict[str, object]:
    scenario.mkdir(mode=0o700)
    scratch = _write_fixture(scenario)
    if not _fixture_is_owned_and_private(scratch):
        raise _safe_error("fixture_not_owned_or_private")

    if delegated:
        bin_dir = scenario / "path-bin"
        bin_dir.mkdir(mode=0o700)
        (bin_dir / "rg").symlink_to(bridge)
        if sorted(entry.name for entry in bin_dir.iterdir()) != ["rg"]:
            raise _safe_error("bridge_path_not_isolated")
        search_path = f"{bin_dir}:/usr/bin:/bin"
    else:
        search_path = "/usr/bin:/bin"

    server, server_thread = _run_synthetic_model(plan)
    try:
        port = server.server_port
        env = _copilot_env(scenario, port, search_path, delegated)
        command = _copilot_command(copilot, scenario)
        with InotifyCount(bridge, 0x20) as watch:  # IN_OPEN
            try:
                result = subprocess.run(
                    command,
                    cwd=scratch,
                    env=env,
                    stdin=subprocess.DEVNULL,
                    capture_output=True,
                    timeout=60,
                )
            except subprocess.TimeoutExpired:
                raise _safe_error("copilot_timeout", delegated=int(delegated))
            bridge_opens = watch.close()
    finally:
        server.shutdown()
        server.server_close()
        server_thread.join(timeout=5)

    stdout_text = result.stdout.decode("utf-8", "replace")
    stderr_bytes = len(result.stderr)
    event_counts: dict[str, int] = {}
    copilot_version = None
    selected_model = None
    for line in stdout_text.splitlines():
        try:
            event = json.loads(line)
        except json.JSONDecodeError:
            continue
        if not isinstance(event, dict):
            continue
        event_type = event.get("type")
        if isinstance(event_type, str):
            event_counts[event_type] = event_counts.get(event_type, 0) + 1
        if event_type == "session.start":
            data = event.get("data") or {}
            copilot_version = data.get("copilotVersion")
            selected_model = data.get("selectedModel")

    expected_requests = len(plan) + 1
    safe_counts = {
        "returncode": result.returncode,
        "requests": server.request_count,
        "expected_requests": expected_requests,
        "tool_results": len(server.tool_results),
        "bridge_opens": bridge_opens,
        "stderr_bytes": stderr_bytes,
    }
    if result.returncode != 0:
        raise _safe_error("copilot_nonzero", **safe_counts)
    if server.request_count != expected_requests:
        raise _safe_error("model_request_count_mismatch", **safe_counts)
    if not server.only_grep:
        raise _safe_error("unexpected_tool_offered", **safe_counts)
    if len(server.tool_results) != len(plan):
        raise _safe_error("tool_result_count_mismatch", **safe_counts)
    if server.final_returned != 1:
        raise _safe_error("synthetic_final_count_mismatch", **safe_counts)
    if copilot_version != EXPECTED_COPILOT_VERSION:
        raise _safe_error("unexpected_copilot_version", **safe_counts)
    if selected_model != SYNTHETIC_MODEL:
        raise _safe_error("unexpected_selected_model", **safe_counts)
    if stderr_bytes != 0:
        raise _safe_error("copilot_stderr_nonempty", **safe_counts)
    if event_counts.get("tool.execution_complete", 0) != len(plan):
        raise _safe_error("tool_event_count_mismatch", **safe_counts)

    total_result_bytes = sum(
        len(value.encode("utf-8")) if isinstance(value, str) else 0
        for value in server.tool_results
    )
    return {
        "exit_code_zero": True,
        "stderr_bytes": stderr_bytes,
        "copilot_version": copilot_version,
        "model_requests": server.request_count,
        "synthetic_tool_calls": server.tool_calls_emitted,
        "grep_only_tools": server.only_grep,
        "tool_results": len(server.tool_results),
        "tool_result_total_bytes": total_result_bytes,
        "tool_execution_events": event_counts.get("tool.execution_complete", 0),
        "bridge_opens": bridge_opens,
        "_raw_tool_results": server.tool_results,
    }


def run_probe(
    copilot: Path = DEFAULT_COPILOT,
    write_report: Path | None = None,
) -> dict[str, object]:
    if not copilot.is_file():
        raise _safe_error("copilot_binary_missing")
    if not REAL_RG.is_file():
        raise _safe_error("system_rg_missing")

    bridge = build_bridge()
    rg_version = _system_rg_version()

    temp_base = "/tmp/opencode" if Path("/tmp/opencode").is_dir() else None
    with tempfile.TemporaryDirectory(
        prefix="copilot-search-probe-", dir=temp_base
    ) as temp_dir:
        root = Path(temp_dir)
        os.chmod(root, 0o700)
        if root.lstat().st_uid != os.geteuid():
            raise _safe_error("temp_root_not_owned")

        bridge_checks = run_bridge_checks(bridge, root)

        default_dir = root / "default"
        delegated_dir = root / "delegated"
        default = _run_copilot_scenario(
            copilot, bridge, default_dir, False, SEARCH_PLAN
        )
        delegated = _run_copilot_scenario(
            copilot, bridge, delegated_dir, True, SEARCH_PLAN
        )

        default_results = default.pop("_raw_tool_results")
        delegated_results = delegated.pop("_raw_tool_results")
        identical = (
            len(default_results) == len(delegated_results) == len(SEARCH_PLAN)
            and all(
                left == right
                for left, right in zip(default_results, delegated_results)
            )
        )
        if not identical:
            raise _safe_error(
                "tool_results_differ",
                results=len(default_results),
                synthetic_calls=len(SEARCH_PLAN),
            )
        if default["bridge_opens"] != 0:
            raise _safe_error(
                "default_used_bridge", opens=default["bridge_opens"]
            )
        if delegated["bridge_opens"] != len(SEARCH_PLAN):
            raise _safe_error(
                "delegated_bridge_count_mismatch",
                opens=delegated["bridge_opens"],
                expected=len(SEARCH_PLAN),
            )
        if default["tool_result_total_bytes"] != delegated[
            "tool_result_total_bytes"
        ]:
            raise _safe_error("tool_result_bytes_mismatch")

    report: dict[str, object] = {
        "probe": "copilot_search_bridge_feasibility",
        "scope": "P3 feasibility only; synthetic loopback model and disposable owned fixtures",
        "feasible": True,
        "note": (
            "Copilot's grep tool already uses ripgrep natively. This probe only "
            "checks whether an external delegation hook works. It makes no speed "
            "or memory claim and does not propose replacing the main JS process."
        ),
        "versions": {
            "copilot": EXPECTED_COPILOT_VERSION,
            "system_rg": rg_version,
            "delegation_switch": "USE_BUILTIN_RIPGREP=false",
        },
        "isolation": {
            "temporary_home": True,
            "temporary_copilot_home": True,
            "offline_mode": True,
            "loopback_model_only": True,
            "grep_only_tool": True,
            "owned_private_scratch": True,
            "bridge_path_only_in_delegated_run": True,
            "bridge_logging": False,
            "user_config_or_account_used": False,
        },
        "bridge": bridge_checks,
        "copilot": {
            "synthetic_grep_calls": len(SEARCH_PLAN),
            "default": default,
            "delegated": delegated,
            "tool_results_identical": identical,
            "dispatched_to_bridge": delegated["bridge_opens"]
            == len(SEARCH_PLAN),
        },
        "not_claimed": NOT_CLAIMED,
    }

    if write_report is not None:
        write_report.write_text(json.dumps(report, indent=2) + "\n")
    return report


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--copilot",
        type=Path,
        default=DEFAULT_COPILOT,
        help="pinned Copilot CLI binary (launched only with isolated temporary homes)",
    )
    parser.add_argument(
        "--report",
        type=Path,
        help="write the sanitized count-only report JSON here",
    )
    args = parser.parse_args()
    report = run_probe(args.copilot, args.report)
    print(json.dumps(report, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
