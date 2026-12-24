#!/usr/bin/python3
"""I3/E3 matched local measurement runner for the W6 fixture.

The runner uses the unmodified ``../../fixture.py`` oracle (through
``verify.EXPECTED`` / ``verify.PATHS``), system Python Playwright Chromium
under a private Xvfb display, seven fixed background tabs, and the sibling
``../view/target/release/w6-view`` JSONL contract for the typed view arms.

Only arms A/B/C over the supplied synthetic loopback fixture are supported.
No live site, credentials, writes or background polling are used. Raw arm
checkpoints are sanitized JSON written atomically under the output directory.
"""

from __future__ import annotations

import argparse
import contextlib
import copy
import dataclasses
import datetime as dt
import hashlib
import json
import math
import os
import platform
import re
import select
import shutil
import statistics
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path
from typing import Any, Callable, Iterable

import psutil

HERE = Path(__file__).resolve().parent
W6_DIR = HERE.parent
PILOT_DIR = W6_DIR.parent
if str(PILOT_DIR) not in sys.path:
    sys.path.insert(0, str(PILOT_DIR))

from fixture import COMPONENTS, make_server  # noqa: E402
import verify as verify_module  # noqa: E402

EXPECTED = verify_module.EXPECTED
PATHS = verify_module.PATHS

DEFAULT_CHROMIUM = Path(
    str(Path.home() / ".cache/ms-playwright/chromium-1255/chrome-linux64/chrome")
)
DEFAULT_VIEW = W6_DIR / "view" / "target" / "release" / "w6-view"

FULL_ARM_SECONDS = 1800.0
DIAGNOSTIC_ARM_SECONDS = 8.0
FULL_TASK_INTERVAL = 30.0
DIAGNOSTIC_TASK_INTERVAL = 1.5
SAMPLE_INTERVAL = 1.0
BACKGROUND_TABS = 7
BACKGROUND_COUNT = 7
VIEWPORT = {"width": 1280, "height": 800}
BRIDGE_STYLE = "#rows {max-height: 55px; overflow-anchor: none}"

IMPLEMENTATIONS = ("native", "package")
LIFECYCLES = ("cold", "warm")
SEQUENCES = ("mixed", "read-only")
ARM_ROLES = ("A", "B", "C")
PERMUTATIONS = (
    ("A", "B", "C"),
    ("A", "C", "B"),
    ("B", "A", "C"),
    ("B", "C", "A"),
    ("C", "A", "B"),
    ("C", "B", "A"),
)
NOISE_PAIRS = 6
ABC_BLOCKS = 6
REPLY_KEYS = {"ok", "snapshot", "focus", "anchor", "handoff", "error"}
VIEW_ACTIONS = ("a", "b", "older", "events", "disable", "handoff", "restore", "quit")

MIN_FULL_ARM_SECONDS = FULL_ARM_SECONDS
MIN_COMPLETION_SAMPLES = 20
MIN_SWITCH_SAMPLES = 30
MIN_RESTORE_SAMPLES = 5
MIN_RESTORE_SAMPLES_READ_ONLY = 0

SEQUENCE_DEFS = {
    "mixed": {
        "steps": (
            {"action": "a", "expected_index": 0, "expected_path": PATHS[0], "kind": "open"},
            {
                "action": "older",
                "expected_index": 1,
                "expected_path": PATHS[1],
                "kind": "paginate",
                "check_anchor": True,
            },
            {
                "action": "events",
                "expected_index": 2,
                "expected_path": PATHS[2],
                "kind": "events",
                "check_anchor": True,
            },
            {"action": "b", "expected_index": 3, "expected_path": PATHS[3], "kind": "switch"},
            {
                "action": "a",
                "expected_index": 4,
                "expected_path": None,
                "kind": "switch",
                "check_anchor": True,
            },
            {
                "action": "handoff",
                "expected_index": 4,
                "expected_path": None,
                "kind": "handoff",
            },
        ),
        "switch_expect": (
            {"action": "b", "expected_index": 3},
            {"action": "a", "expected_index": 4},
        ),
        "view_paths": tuple(PATHS),
    },
    "read-only": {
        "steps": (
            {"action": "a", "expected_index": 0, "expected_path": PATHS[0], "kind": "open"},
            {
                "action": "older",
                "expected_index": 1,
                "expected_path": PATHS[1],
                "kind": "paginate",
                "check_anchor": True,
            },
            {"action": "b", "expected_index": 3, "expected_path": PATHS[3], "kind": "switch"},
            {
                "action": "a",
                "expected_index": 1,
                "expected_path": None,
                "kind": "switch",
                "check_anchor": True,
            },
        ),
        "switch_expect": (
            {"action": "b", "expected_index": 3},
            {"action": "a", "expected_index": 1},
        ),
        "view_paths": (PATHS[0], PATHS[1], PATHS[3]),
    },
}

STATIC_PATHS = {"/", "/index.html", "/favicon.ico", *COMPONENTS}


# ---------------------------------------------------------------------------
# Sanitized JSON and small utilities


SECRET_KEY_RE = re.compile(
    r"(?:^|[_-])(?:token|secret|password|passwd|cookie|authorization|"
    r"api_?key|credential|private_?key|session_?key|set_cookie)(?:$|[_-])",
    re.IGNORECASE,
)
SECRET_QUERY_RE = re.compile(
    r"(?:token|secret|password|passwd|key|signature|sig|auth|code|session)",
    re.IGNORECASE,
)
BEARER_RE = re.compile(r"(?i)\bbearer\s+[A-Za-z0-9._~+/=-]+")
URL_USERINFO_RE = re.compile(r"(https?://)([^/\s:@]+):([^/\s@]+)@")


def utc_now() -> str:
    return dt.datetime.now(dt.timezone.utc).isoformat(timespec="milliseconds")


def sanitize_text(value: Any) -> str:
    text = str(value)
    text = re.sub(r'\b(?:Ada|[ab]-[1-5](?:-edited)?)\b', '[fixture]', text)
    text = BEARER_RE.sub("Bearer [REDACTED]", text)
    text = URL_USERINFO_RE.sub(r"\1[REDACTED]@", text)

    def redact_query(match: re.Match[str]) -> str:
        prefix, key, value = match.group(1), match.group(2), match.group(3)
        if SECRET_QUERY_RE.search(key):
            return f"{prefix}{key}=[REDACTED]"
        return match.group(0)

    text = re.sub(r"([?&])([^=&#\s]+)=([^&#\s]*)", redact_query, text)
    # Avoid control characters making logs ambiguous; JSON still escapes them.
    text = "".join(
        ch if (ch in "\n\t" or ord(ch) >= 0x20) else f"\\u{ord(ch):04x}"
        for ch in text
    )
    return text


def sanitize_value(value: Any) -> Any:
    if isinstance(value, Path):
        return sanitize_text(str(value))
    if dataclasses.is_dataclass(value):
        return sanitize_value(dataclasses.asdict(value))
    if isinstance(value, dict):
        result = {}
        for key, item in value.items():
            text_key = str(key)
            if text_key in ('author', 'text') or SECRET_KEY_RE.search(text_key):
                result[text_key] = "[REDACTED]"
            else:
                result[text_key] = sanitize_value(item)
        return result
    if isinstance(value, (list, tuple)):
        return [sanitize_value(item) for item in value]
    if isinstance(value, (set, frozenset)):
        return [sanitize_value(item) for item in sorted(value, key=str)]
    if isinstance(value, str):
        return sanitize_text(value)
    if isinstance(value, float):
        return value if math.isfinite(value) else None
    if value is None or isinstance(value, (bool, int)):
        return value
    return sanitize_text(value)


def atomic_write_json(path: Path, payload: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    clean = sanitize_value(payload)
    encoded = json.dumps(
        clean, indent=2, sort_keys=True, ensure_ascii=False, allow_nan=False
    ) + "\n"
    temp = path.with_name(f".{path.name}.tmp.{os.getpid()}.{threading.get_ident()}")
    with open(temp, "w", encoding="utf-8") as handle:
        handle.write(encoded)
        handle.flush()
        os.fsync(handle.fileno())
    os.replace(temp, path)


def sha256_file(path: Path) -> str | None:
    try:
        digest = hashlib.sha256()
        with open(path, "rb") as handle:
            while True:
                chunk = handle.read(1024 * 1024)
                if not chunk:
                    break
                digest.update(chunk)
        return digest.hexdigest()
    except OSError:
        return None


def canonical_digest(payload: Any) -> str:
    encoded = json.dumps(
        sanitize_value(payload), sort_keys=True, separators=(",", ":"), allow_nan=False
    ).encode("utf-8")
    return "sha256:" + hashlib.sha256(encoded).hexdigest()


def config_digest(config: dict) -> str:
    frozen = {
        key: copy.deepcopy(value)
        for key, value in config.items()
        if key not in ("backgrounds", "_digest")
    }
    build = frozen.get("build")
    if isinstance(build, dict):
        build.pop("created_at", None)
    return canonical_digest(frozen)


def api_requests(requests: Iterable[str]) -> list[str]:
    from urllib.parse import urlsplit

    return [path for path in requests if urlsplit(path).path not in STATIC_PATHS]


def snapshot_requests(server) -> list[str]:
    lock = getattr(server, "_requests_lock", None)
    if lock is not None:
        with lock:
            return list(server.requests)
    return list(server.requests)


def clear_requests(server) -> None:
    lock = getattr(server, "_requests_lock", None)
    if lock is not None:
        with lock:
            server.requests.clear()
    else:
        server.requests.clear()


def new_api_requests(server, before_count: int) -> list[str]:
    requests = snapshot_requests(server)
    return api_requests(requests[before_count:])


def percentile(values: Iterable[float], q: float) -> float | None:
    ordered = sorted(float(v) for v in values if v is not None and math.isfinite(float(v)))
    if not ordered:
        return None
    rank = max(1, math.ceil(q * len(ordered)))
    return ordered[min(rank - 1, len(ordered) - 1)]


def latency_summary(values: Iterable[float]) -> dict:
    clean = [float(v) for v in values if v is not None and math.isfinite(float(v))]
    if not clean:
        return {
            "count": 0,
            "min_ms": None,
            "median_ms": None,
            "p50_ms": None,
            "p95_ms": None,
            "max_ms": None,
        }
    return {
        "count": len(clean),
        "min_ms": round(min(clean), 3),
        "median_ms": round(statistics.median(clean), 3),
        "p50_ms": round(percentile(clean, 0.50), 3),
        "p95_ms": round(percentile(clean, 0.95), 3),
        "max_ms": round(max(clean), 3),
    }


# ---------------------------------------------------------------------------
# Schedule and scenario filtering


@dataclasses.dataclass(frozen=True)
class ArmTask:
    implementation: str
    sequence: str
    lifecycle: str
    block_kind: str  # aa | abc | smoke
    block_index: int
    block_name: str
    order: tuple[str, ...]
    slot: int
    arm: str
    label: str

    @property
    def scenario(self) -> str:
        return f"{self.implementation}:{self.sequence}:{self.lifecycle}"

    @property
    def scenario_slug(self) -> str:
        return self.scenario.replace(":", "-")

    @property
    def key(self) -> str:
        return f"{self.scenario}:{self.label}"

    def as_dict(self) -> dict:
        return {
            "scenario": self.scenario,
            "implementation": self.implementation,
            "sequence": self.sequence,
            "lifecycle": self.lifecycle,
            "block_kind": self.block_kind,
            "block_index": self.block_index,
            "block_name": self.block_name,
            "order": list(self.order),
            "slot": self.slot,
            "arm": self.arm,
            "label": self.label,
        }


@dataclasses.dataclass(frozen=True)
class ScheduleFilter:
    scenarios: tuple[str, ...] = ()
    implementations: tuple[str, ...] = IMPLEMENTATIONS
    sequences: tuple[str, ...] = SEQUENCES
    lifecycles: tuple[str, ...] = LIFECYCLES
    block_kinds: tuple[str, ...] = ("aa", "abc")
    block_indices: tuple[int, ...] = (1, 2, 3, 4, 5, 6)
    arms: tuple[str, ...] = ARM_ROLES
    max_arms: int | None = None


def normalize_scenario(value: str) -> str:
    parts = re.split(r"[:/,]", value.strip())
    if len(parts) != 3:
        raise ValueError(f"invalid scenario {value!r}; expected impl:sequence:lifecycle")
    implementation, sequence, lifecycle = parts
    if implementation not in IMPLEMENTATIONS:
        raise ValueError(f"invalid implementation in scenario: {implementation!r}")
    if sequence not in SEQUENCES:
        raise ValueError(f"invalid sequence in scenario: {sequence!r}")
    if lifecycle not in LIFECYCLES:
        raise ValueError(f"invalid lifecycle in scenario: {lifecycle!r}")
    return f"{implementation}:{sequence}:{lifecycle}"


def all_scenarios() -> tuple[str, ...]:
    return tuple(
        f"{implementation}:{sequence}:{lifecycle}"
        for implementation in IMPLEMENTATIONS
        for sequence in SEQUENCES
        for lifecycle in LIFECYCLES
    )


def build_schedule(flt: ScheduleFilter | None = None) -> list[ArmTask]:
    flt = flt or ScheduleFilter()
    selected = (
        {normalize_scenario(item) for item in flt.scenarios}
        if flt.scenarios
        else None
    )
    tasks: list[ArmTask] = []
    for implementation in IMPLEMENTATIONS:
        if implementation not in flt.implementations:
            continue
        for sequence in SEQUENCES:
            if sequence not in flt.sequences:
                continue
            for lifecycle in LIFECYCLES:
                if lifecycle not in flt.lifecycles:
                    continue
                scenario = f"{implementation}:{sequence}:{lifecycle}"
                if selected is not None and scenario not in selected:
                    continue
                if "aa" in flt.block_kinds and "A" in flt.arms:
                    for index in range(1, NOISE_PAIRS + 1):
                        if index not in flt.block_indices:
                            continue
                        for slot, suffix in enumerate(("first", "second")):
                            tasks.append(
                                ArmTask(
                                    implementation=implementation,
                                    sequence=sequence,
                                    lifecycle=lifecycle,
                                    block_kind="aa",
                                    block_index=index,
                                    block_name=f"aa-{index:02d}",
                                    order=("A", "A"),
                                    slot=slot,
                                    arm="A",
                                    label=f"aa-{index:02d}-{suffix}-A",
                                )
                            )
                if "abc" in flt.block_kinds:
                    for index in range(1, ABC_BLOCKS + 1):
                        if index not in flt.block_indices:
                            continue
                        order = PERMUTATIONS[(index - 1) % len(PERMUTATIONS)]
                        for slot, arm in enumerate(order):
                            if arm not in flt.arms:
                                continue
                            tasks.append(
                                ArmTask(
                                    implementation=implementation,
                                    sequence=sequence,
                                    lifecycle=lifecycle,
                                    block_kind="abc",
                                    block_index=index,
                                    block_name=f"abc-{index:02d}",
                                    order=order,
                                    slot=slot,
                                    arm=arm,
                                    label=f"abc-{index:02d}-slot{slot + 1}-{arm}",
                                )
                            )
    if flt.max_arms is not None:
        tasks = tasks[: max(0, flt.max_arms)]
    return tasks


def smoke_task(
    implementation: str = "native",
    sequence: str = "mixed",
    lifecycle: str = "cold",
) -> ArmTask:
    return ArmTask(
        implementation=implementation,
        sequence=sequence,
        lifecycle=lifecycle,
        block_kind="smoke",
        block_index=0,
        block_name="smoke-a",
        order=("A",),
        slot=0,
        arm="A",
        label="smoke-a",
    )


# ---------------------------------------------------------------------------
# w6-view JSONL contract client


class ProtocolError(RuntimeError):
    pass


class ViewClient:
    """One ``w6-view`` process with the frozen line JSON contract."""

    def __init__(
        self,
        binary: Path,
        mode: str,
        port: int,
        *,
        timeout: float = 8.0,
        startup_grace: float = 0.15,
    ) -> None:
        self.binary = Path(binary)
        self.mode = mode
        self.port = int(port)
        self.timeout = timeout
        self.startup_grace = startup_grace
        self.proc: subprocess.Popen | None = None
        self.early_stdout: str | None = None
        self.startup_ms: float | None = None
        self._stderr = None
        self._started_at = 0.0
        self.greeting_checked = False

    def start(self) -> None:
        if not self.binary.is_file():
            raise ProtocolError(f"w6-view binary missing: {self.binary}")
        self._stderr = tempfile.TemporaryFile()
        t0 = time.perf_counter()
        self.proc = subprocess.Popen(
            [
                str(self.binary),
                "--mode",
                self.mode,
                "--port",
                str(self.port),
            ],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=self._stderr,
            bufsize=0,
        )
        self._started_at = time.monotonic()
        # Contract: no stdout greeting and no automatic read before input.
        line = self._read_line(self.startup_grace)
        self.greeting_checked = True
        if line is not None:
            self.early_stdout = line
            raise ProtocolError(f"w6-view emitted stdout before first input: {line!r}")
        if self.proc.poll() is not None:
            raise ProtocolError(
                f"w6-view exited during startup with code {self.proc.returncode}: "
                f"{self.stderr_tail()}"
            )
        self.startup_ms = round((time.perf_counter() - t0) * 1000, 3)

    def _read_line(self, timeout: float) -> str | None:
        if self.proc is None or self.proc.stdout is None:
            raise ProtocolError("w6-view process not started")
        if not select.select([self.proc.stdout], [], [], max(0.0, timeout))[0]:
            return None
        chunks = bytearray()
        while True:
            byte = self.proc.stdout.read(1)
            if not byte:
                return chunks.decode("utf-8", "replace") if chunks else None
            if byte == b"\n":
                return chunks.decode("utf-8", "replace")
            chunks.extend(byte)

    def send(self, action: str, timeout: float | None = None) -> tuple[dict, float]:
        if action not in VIEW_ACTIONS:
            raise ProtocolError(f"unknown view action {action!r}")
        if self.proc is None or self.proc.stdin is None:
            raise ProtocolError("w6-view process not running")
        if self.proc.poll() is not None:
            raise ProtocolError(
                f"w6-view exited with code {self.proc.returncode}: {self.stderr_tail()}"
            )
        request = json.dumps({"action": action}, separators=(",", ":")).encode() + b"\n"
        t0 = time.perf_counter()
        try:
            self.proc.stdin.write(request)
            self.proc.stdin.flush()
        except (BrokenPipeError, OSError) as exc:
            raise ProtocolError(f"w6-view write failed for {action!r}: {exc}") from exc
        line = self._read_line(self.timeout if timeout is None else timeout)
        elapsed_ms = (time.perf_counter() - t0) * 1000
        if line is None:
            raise ProtocolError(
                f"no w6-view reply for {action!r} within "
                f"{self.timeout if timeout is None else timeout}s"
            )
        try:
            reply = json.loads(line)
        except json.JSONDecodeError as exc:
            raise ProtocolError(f"non-JSON w6-view reply for {action!r}: {line!r}") from exc
        validate_reply_shape(reply, action)
        return reply, elapsed_ms

    def quit(self, timeout: float = 4.0) -> dict:
        info: dict[str, Any] = {
            "reply": None,
            "returncode": None,
            "forced_kill": False,
            "stderr_tail": "",
        }
        if self.proc is None:
            return info
        try:
            if self.proc.poll() is None:
                try:
                    reply, _ = self.send("quit", timeout=timeout)
                    info["reply"] = reply
                except ProtocolError as exc:
                    info["quit_error"] = str(exc)
                try:
                    self.proc.wait(timeout=timeout)
                except subprocess.TimeoutExpired:
                    info["forced_kill"] = True
                    self.proc.kill()
                    self.proc.wait(timeout=3)
            info["returncode"] = self.proc.returncode
        finally:
            info["stderr_tail"] = self.stderr_tail()
            for stream in (self.proc.stdin, self.proc.stdout):
                with contextlib.suppress(Exception):
                    stream.close()
            if self._stderr is not None:
                with contextlib.suppress(Exception):
                    self._stderr.close()
                self._stderr = None
        return info

    def stop(self) -> None:
        if self.proc is not None:
            if self.proc.poll() is None:
                with contextlib.suppress(Exception):
                    self.proc.kill()
                with contextlib.suppress(Exception):
                    self.proc.wait(timeout=2)
            for stream in (self.proc.stdin, self.proc.stdout):
                if stream is not None:
                    with contextlib.suppress(Exception):
                        stream.close()
        if self._stderr is not None:
            with contextlib.suppress(Exception):
                self._stderr.close()
            self._stderr = None

    def stderr_tail(self, limit: int = 4096) -> str:
        if self._stderr is None:
            return ""
        try:
            self._stderr.flush()
            self._stderr.seek(0, os.SEEK_END)
            size = self._stderr.tell()
            self._stderr.seek(max(0, size - limit))
            return self._stderr.read().decode("utf-8", "replace")
        except Exception:
            return ""


def validate_reply_shape(reply: Any, action: str) -> None:
    if not isinstance(reply, dict):
        raise ProtocolError(f"reply for {action!r} is not an object")
    if set(reply) != REPLY_KEYS:
        raise ProtocolError(
            f"reply keys for {action!r} are {sorted(reply)} != {sorted(REPLY_KEYS)}"
        )
    if not isinstance(reply["ok"], bool):
        raise ProtocolError(f"reply ok for {action!r} is not bool")
    if reply["snapshot"] is not None and not isinstance(reply["snapshot"], dict):
        raise ProtocolError(f"reply snapshot for {action!r} is not object/null")
    if not isinstance(reply["focus"], str):
        raise ProtocolError(f"reply focus for {action!r} is not string")
    anchor = reply["anchor"]
    if anchor is not None and (
        isinstance(anchor, bool) or not isinstance(anchor, (int, str))
    ):
        raise ProtocolError(f"reply anchor for {action!r} is not id/null")
    if not isinstance(reply["handoff"], bool):
        raise ProtocolError(f"reply handoff for {action!r} is not bool")
    if reply["error"] is not None and not isinstance(reply["error"], str):
        raise ProtocolError(f"reply error for {action!r} is not string/null")


def validate_view_action_reply(
    reply: dict,
    action: str,
    expected: dict,
) -> list[str]:
    failures: list[str] = []
    if not reply.get("ok"):
        failures.append(f"view {action!r} ok=false error={reply.get('error')!r}")
        return failures
    if reply.get("error") is not None:
        failures.append(f"view {action!r} succeeded with error={reply.get('error')!r}")
    if action == "handoff":
        if reply.get("handoff") is not True:
            failures.append(f"view handoff reply handoff={reply.get('handoff')!r} != True")
        if reply.get("snapshot") is not None or reply.get("anchor") is not None:
            failures.append("handoff exposed stale content or anchor")
        return failures
    else:
        if reply.get("handoff") is not False:
            failures.append(
                f"view {action!r} reply handoff={reply.get('handoff')!r} != False"
            )
    snapshot = reply.get("snapshot")
    if snapshot != expected:
        failures.append(
            f"view {action!r} snapshot mismatch: {snapshot!r} != {expected!r}"
        )
    focus = reply.get("focus")
    if not isinstance(focus, str):
        failures.append(f"view {action!r} focus is not string: {focus!r}")
    anchor = reply.get("anchor")
    if anchor is not None:
        ids = {str(row.get("id")) for row in expected.get("rows", [])}
        if str(anchor) not in ids:
            failures.append(
                f"view {action!r} anchor {anchor!r} not in snapshot row ids {sorted(ids)}"
            )
    return failures


# ---------------------------------------------------------------------------
# Linux metrics, energy, GPU, sampler


_DEV_NULL = None


def _read_text(path: str | Path) -> str | None:
    try:
        return Path(path).read_text(encoding="utf-8", errors="replace")
    except OSError:
        return None


def _read_int(path: str | Path) -> int | None:
    text = _read_text(path)
    if text is None:
        return None
    try:
        return int(text.strip())
    except ValueError:
        return None


class EnergyReader:
    """Read Intel RAPL package energy, failing closed to unknown."""

    def __init__(self, root: Path | None = None) -> None:
        self.root = Path(root) if root is not None else Path("/sys/class/powercap")
        self.domains: list[dict[str, Any]] = []
        self.last_uj: dict[str, int] = {}
        self.total_uj = 0.0
        self.status = "unknown"
        self.reason: str | None = None
        self._discover()

    def _discover(self) -> None:
        try:
            entries = sorted(self.root.glob("intel-rapl:*"))
        except OSError as exc:
            self.reason = f"powercap discovery failed: {exc}"
            return
        for entry in entries:
            name = (_read_text(entry / "name") or "").strip()
            if not name.startswith("package-"):
                continue
            domain = {
                "name": name,
                "path": str(entry),
                "energy_path": str(entry / "energy_uj"),
                "max_range": None,
                "readable": False,
                "error": None,
            }
            try:
                max_range = int((entry / "max_energy_range_uj").read_text().strip())
                initial = int((entry / "energy_uj").read_text().strip())
            except Exception as exc:  # PermissionError, OSError, ValueError
                domain["error"] = f"{type(exc).__name__}: {exc}"
                self.domains.append(domain)
                if self.reason is None:
                    self.reason = f"{domain['energy_path']}: {domain['error']}"
                continue
            domain["max_range"] = max_range
            domain["readable"] = True
            self.domains.append(domain)
            self.last_uj[domain["energy_path"]] = initial
        if not self.domains:
            self.reason = self.reason or "no intel-rapl package energy domain found"
            return
        if any(not d["readable"] for d in self.domains):
            self.reason = self.reason or "RAPL package domain unreadable"
            return
        self.status = "known"
        self.reason = None

    def describe(self) -> dict:
        return {
            "root": str(self.root),
            "status": self.status,
            "reason": self.reason,
            "domains": self.domains,
        }

    def sample(self) -> dict:
        if self.status != "known":
            return {
                "status": "unknown",
                "delta_uj": None,
                "total_j": None,
                "reason": self.reason or "energy unavailable",
            }
        total_delta = 0
        for domain in self.domains:
            path = domain["energy_path"]
            try:
                current = int(Path(path).read_text().strip())
            except Exception as exc:
                self.status = "unknown"
                self.reason = f"{path}: {type(exc).__name__}: {exc}"
                return {
                    "status": "unknown",
                    "delta_uj": None,
                    "total_j": None,
                    "reason": self.reason,
                }
            previous = self.last_uj[path]
            delta = current - previous
            if delta < 0:
                delta += int(domain["max_range"] or 0)
            self.last_uj[path] = current
            total_delta += delta
        self.total_uj += total_delta
        return {
            "status": "known",
            "delta_uj": total_delta,
            "total_j": round(self.total_uj / 1_000_000.0, 9),
            "reason": None,
        }


def read_meminfo() -> dict:
    values: dict[str, int] = {}
    text = _read_text("/proc/meminfo") or ""
    for line in text.splitlines():
        if ":" not in line:
            continue
        key, rest = line.split(":", 1)
        parts = rest.strip().split()
        if parts and parts[0].isdigit():
            values[key] = int(parts[0])
    available = values.get("MemAvailable")
    total = values.get("MemTotal")
    swap_total = values.get("SwapTotal")
    swap_free = values.get("SwapFree")
    return {
        "available_mib": round(available / 1024, 3) if available is not None else None,
        "total_mib": round(total / 1024, 3) if total is not None else None,
        "swap_total_mib": round(swap_total / 1024, 3) if swap_total is not None else None,
        "swap_used_mib": (
            round((swap_total - swap_free) / 1024, 3)
            if swap_total is not None and swap_free is not None
            else None
        ),
    }


def read_vmstat() -> dict:
    wanted = {
        "pswpin",
        "pswpout",
        "pgmajfault",
        "nr_free_pages",
        "nr_dirty",
        "nr_writeback",
    }
    result: dict[str, int | None] = {key: None for key in wanted}
    text = _read_text("/proc/vmstat") or ""
    for line in text.splitlines():
        parts = line.split()
        if len(parts) == 2 and parts[0] in wanted:
            try:
                result[parts[0]] = int(parts[1])
            except ValueError:
                pass
    return result


def read_pressure() -> dict:
    result: dict[str, Any] = {"available": False, "errors": []}
    for kind in ("cpu", "memory", "io"):
        text = _read_text(f"/proc/pressure/{kind}")
        if text is None:
            result[kind] = None
            continue
        result["available"] = True
        parsed: dict[str, dict[str, float]] = {}
        for line in text.splitlines():
            parts = line.split()
            if not parts or parts[0] not in ("some", "full"):
                continue
            row: dict[str, float] = {}
            for token in parts[1:]:
                if "=" not in token:
                    continue
                key, val = token.split("=", 1)
                try:
                    row[key] = float(val)
                except ValueError:
                    pass
            parsed[parts[0]] = row
        result[kind] = parsed
    return result


def read_gpu_memory() -> dict:
    """Snapshot system GPU memory (used) once; unknown if no provider."""
    sysfs_values: list[dict] = []
    drm = Path("/sys/class/drm")
    try:
        cards = sorted(drm.glob("card[0-9]*"))
    except OSError:
        cards = []
    seen: set[str] = set()
    for card in cards:
        if card.name in seen:
            continue
        device = card / "device"
        used_path = device / "mem_info_vram_used"
        total_path = device / "mem_info_vram_total"
        if not used_path.exists():
            continue
        used = _read_int(used_path)
        total = _read_int(total_path)
        if used is not None:
            seen.add(card.name)
            sysfs_values.append(
                {
                    "card": card.name,
                    "used_mib": round(used / (1024 * 1024), 3),
                    "total_mib": round(total / (1024 * 1024), 3)
                    if total is not None
                    else None,
                }
            )
    if sysfs_values:
        return {
            "status": "known",
            "source": "sysfs-drm",
            "scope": "system",
            "used_mib": round(sum(row["used_mib"] for row in sysfs_values), 3),
            "gpus": sysfs_values,
        }
    nvidia_smi = shutil.which("nvidia-smi")
    if nvidia_smi:
        try:
            proc = subprocess.run(
                [
                    nvidia_smi,
                    "--query-gpu=index,name,memory.used,memory.total",
                    "--format=csv,noheader,nounits",
                ],
                capture_output=True,
                text=True,
                timeout=3,
            )
            if proc.returncode == 0:
                rows = []
                for line in proc.stdout.splitlines():
                    parts = [part.strip() for part in line.split(",")]
                    if len(parts) >= 4:
                        rows.append(
                            {
                                "index": parts[0],
                                "name": parts[1],
                                "used_mib": float(parts[2]),
                                "total_mib": float(parts[3]),
                            }
                        )
                if rows:
                    return {
                        "status": "known",
                        "source": "nvidia-smi",
                        "scope": "system",
                        "used_mib": round(sum(r["used_mib"] for r in rows), 3),
                        "gpus": rows,
                    }
            return {
                "status": "unknown",
                "source": "nvidia-smi",
                "reason": f"nvidia-smi failed: rc={proc.returncode} "
                f"{proc.stderr.strip()[:200]}",
            }
        except Exception as exc:
            return {
                "status": "unknown",
                "source": "nvidia-smi",
                "reason": f"{type(exc).__name__}: {exc}",
            }
    return {"status": "unknown", "source": None, "reason": "no GPU memory provider"}


def _pss_swap_kib(pid: int) -> tuple[int, int] | None:
    """Return (Pss, SwapPss) KiB; None only when the process vanished."""
    try:
        with open(f"/proc/{pid}/smaps_rollup", "r", encoding="utf-8") as handle:
            pss = 0
            swap = 0
            found = False
            for line in handle:
                if line.startswith("Pss:"):
                    pss = int(line.split()[1])
                    found = True
                elif line.startswith("SwapPss:"):
                    swap = int(line.split()[1])
            return (pss, swap) if found else None
    except (FileNotFoundError, ProcessLookupError):
        return None
    except PermissionError:
        raise


def _cpu_seconds(pid: int) -> float | None:
    text = _read_text(f"/proc/{pid}/stat")
    if text is None:
        return None
    try:
        tail = text.rsplit(")", 1)[1].strip().split()
        ticks = int(tail[11]) + int(tail[12])
        return ticks / os.sysconf("SC_CLK_TCK")
    except (IndexError, ValueError, OSError):
        return None


def _is_renderer(pid: int) -> bool:
    try:
        raw = Path(f"/proc/{pid}/cmdline").read_bytes()
    except OSError:
        return False
    return b"--type=renderer" in raw


def read_tree_stats(pids: Iterable[int]) -> dict:
    seen: set[int] = set()
    pss_kib = 0
    swap_kib = 0
    process_count = 0
    renderer_count = 0
    cpu_seconds = 0.0
    vanished = 0
    missing: list[dict] = []
    for pid in sorted(set(int(p) for p in pids)):
        if pid in seen:
            continue
        seen.add(pid)
        try:
            values = _pss_swap_kib(pid)
        except PermissionError as exc:
            missing.append({"pid": pid, "error": f"PermissionError: {exc}"})
            continue
        if values is None:
            vanished += 1
            continue
        pss, swap = values
        cpu = _cpu_seconds(pid)
        if cpu is None:
            # Process vanished between smaps and stat; do not count the PSS.
            vanished += 1
            continue
        pss_kib += pss
        swap_kib += swap
        cpu_seconds += cpu
        process_count += 1
        if _is_renderer(pid):
            renderer_count += 1
    return {
        "pss_mib": round(pss_kib / 1024.0, 6),
        "swap_pss_mib": round(swap_kib / 1024.0, 6),
        "processes": process_count,
        "renderer_processes": renderer_count,
        "cpu_seconds": round(cpu_seconds, 6),
        "vanished": vanished,
        "missing_processes": missing,
        "complete": process_count > 0 and not missing,
    }


class Sampler:
    """1 Hz whole-tree sampler plus action-time snapshots."""

    def __init__(
        self,
        pid_provider: Callable[[], set[int]],
        *,
        interval: float = SAMPLE_INTERVAL,
        energy_root: Path | None = None,
    ) -> None:
        self.pid_provider = pid_provider
        self.interval = float(interval)
        self.energy = EnergyReader(energy_root)
        self.energy_meta = self.energy.describe()
        self.gpu_start = read_gpu_memory()
        self.samples: list[dict] = []
        self.action_samples: list[dict] = []
        self.start_monotonic = time.monotonic()
        self.start_wall = utc_now()
        self._stop = threading.Event()
        self._thread: threading.Thread | None = None
        self._sample_lock = threading.RLock()
        self._overheads_ms: list[float] = []
        self._last_sample_elapsed = -1.0
        self.energy_baseline_total_uj = 0.0

    def start(self) -> None:
        baseline = self.record(label="steady")
        self.energy_baseline_total_uj = baseline.get("_energy_total_uj", 0.0)
        self._thread = threading.Thread(
            target=self._run, name="w6-matched-sampler", daemon=True
        )
        self._thread.start()

    def _run(self) -> None:
        next_tick = self.interval
        while not self._stop.is_set():
            target = self.start_monotonic + next_tick
            while not self._stop.is_set():
                delay = target - time.monotonic()
                if delay <= 0:
                    break
                if self._stop.wait(min(delay, 0.25)):
                    break
            if self._stop.is_set():
                break
            self.record(label="steady")
            next_tick += self.interval

    def record(self, label: str = "steady") -> dict:
        with self._sample_lock:
            t0 = time.perf_counter()
            now = time.monotonic()
            elapsed = now - self.start_monotonic
            pids = set()
            try:
                pids = set(self.pid_provider() or ())
            except Exception as exc:
                pid_error = f"{type(exc).__name__}: {exc}"
            else:
                pid_error = None
            tree = read_tree_stats(pids)
            energy = self.energy.sample()
            mem = read_meminfo()
            vm = read_vmstat()
            pressure = read_pressure()
            overhead_ms = (time.perf_counter() - t0) * 1000
            self._overheads_ms.append(overhead_ms)
            sample: dict[str, Any] = {
                "label": label,
                "elapsed_seconds": round(elapsed, 6),
                "wall_time": utc_now(),
                "pss_mib": tree["pss_mib"],
                "swap_pss_mib": tree["swap_pss_mib"],
                "processes": tree["processes"],
                "renderer_processes": tree["renderer_processes"],
                "cpu_seconds": tree["cpu_seconds"],
                "vanished": tree["vanished"],
                "missing_processes": tree["missing_processes"],
                "complete": tree["complete"],
                "pid_error": pid_error,
                "memory_available_mib": mem["available_mib"],
                "memory_total_mib": mem["total_mib"],
                "swap_used_mib": mem["swap_used_mib"],
                "vmstat": vm,
                "pressure": pressure,
                "energy_status": energy["status"],
                "energy_delta_j": (
                    round(energy["delta_uj"] / 1_000_000.0, 9)
                    if energy["delta_uj"] is not None
                    else None
                ),
                "energy_total_j": energy["total_j"],
                "energy_reason": energy["reason"],
                "sample_overhead_ms": round(overhead_ms, 4),
                "_energy_total_uj": (
                    energy["total_j"] * 1_000_000.0
                    if energy["total_j"] is not None
                    else None
                ),
            }
            if label == "steady":
                self.samples.append(sample)
                self._last_sample_elapsed = elapsed
            else:
                self.action_samples.append(sample)
            return sample

    def stop(self) -> None:
        self._stop.set()
        if self._thread is not None:
            self._thread.join(timeout=max(2.0, self.interval + 1.0))
        with self._sample_lock:
            now = time.monotonic()
            if (
                self._last_sample_elapsed < 0
                or now - self.start_monotonic > self._last_sample_elapsed + 0.001
            ):
                self.record(label="steady")
        self.gpu_end = read_gpu_memory()

    def raw_snapshot(self) -> dict:
        return {
            "samples": list(self.samples),
            "action_samples": list(self.action_samples),
            "energy": self.energy_meta,
            "gpu_start": self.gpu_start,
            "gpu_end": getattr(self, "gpu_end", None),
            "overheads_ms": list(self._overheads_ms),
        }


def _strip_internal(sample: dict) -> dict:
    return {k: v for k, v in sample.items() if not k.startswith("_")}


def summarize_samples(
    samples: list[dict],
    *,
    interval: float,
    action_samples: list[dict] | None = None,
    energy_meta: dict | None = None,
    gpu_start: dict | None = None,
    gpu_end: dict | None = None,
    overheads_ms: list[float] | None = None,
) -> dict:
    clean = sorted(
        (_strip_internal(dict(s)) for s in samples),
        key=lambda item: item.get("elapsed_seconds", 0.0),
    )
    if not clean:
        return {
            "duration_seconds": 0.0,
            "sample_count": 0,
            "expected_samples": 0,
            "missing_samples": 0,
            "gaps": [],
            "complete_samples": 0,
            "incomplete_samples": 0,
            "integrated_pss_mib_seconds": None,
            "median_pss_mib": None,
            "peak_pss_mib": None,
            "process_count": {"min": None, "max": None, "median": None, "peak": None},
            "renderer_process_count": {"min": None, "max": None, "median": None},
            "integrated_swap_mib_seconds": None,
            "median_swap_pss_mib": None,
            "peak_swap_pss_mib": None,
            "cpu_seconds": None,
            "cpu_core_fraction": None,
            "energy": {"status": "unknown", "joules": None, "reason": "no samples"},
            "gpu": {"status": "unknown", "delta_mib": None, "reason": "no samples"},
            "pressure": {},
            "swap_io": {},
            "memory_available": {},
            "sample_overhead_ms": {"mean": None, "max": None, "total": None},
        }
    duration = max(0.0, clean[-1]["elapsed_seconds"] - clean[0]["elapsed_seconds"])
    integrated_pss = 0.0
    integrated_swap = 0.0
    for first, second in zip(clean, clean[1:]):
        dt_seconds = second["elapsed_seconds"] - first["elapsed_seconds"]
        integrated_pss += (first["pss_mib"] + second["pss_mib"]) / 2 * dt_seconds
        integrated_swap += (
            (first["swap_pss_mib"] + second["swap_pss_mib"]) / 2 * dt_seconds
        )
    gaps = []
    missing = 0
    for first, second in zip(clean, clean[1:]):
        delta = second["elapsed_seconds"] - first["elapsed_seconds"]
        if delta > interval * 1.5:
            missed = max(1, int(round(delta / interval)) - 1)
            missing += missed
            gaps.append(
                {
                    "from_seconds": first["elapsed_seconds"],
                    "to_seconds": second["elapsed_seconds"],
                    "gap_seconds": round(delta, 3),
                    "estimated_missing": missed,
                }
            )
    expected = max(1, int(duration / interval) + 1) if duration > 0 else len(clean)
    missing = max(missing, max(0, expected - len(clean)))
    pss_values = [s["pss_mib"] for s in clean]
    swap_values = [s["swap_pss_mib"] for s in clean]
    process_values = [s["processes"] for s in clean]
    renderer_values = [s["renderer_processes"] for s in clean]
    cpu_first = clean[0].get("cpu_seconds")
    cpu_last = clean[-1].get("cpu_seconds")
    cpu_delta = (
        round(cpu_last - cpu_first, 6)
        if cpu_first is not None and cpu_last is not None
        else None
    )

    energies = [
        s
        for s in clean
        if s.get("energy_status") == "known" and s.get("energy_total_j") is not None
    ]
    if len(energies) == len(clean):
        energy = {
            "status": "known",
            "joules": round(
                max(0.0, clean[-1]["energy_total_j"] - clean[0]["energy_total_j"]),
                9,
            ),
            "reason": None,
        }
    else:
        reasons = sorted(
            {s.get("energy_reason") for s in clean if s.get("energy_reason")}
        )
        energy = {
            "status": "unknown",
            "joules": None,
            "reason": "; ".join(reasons) or "missing RAPL energy samples",
        }

    if (
        gpu_start
        and gpu_end
        and gpu_start.get("status") == "known"
        and gpu_end.get("status") == "known"
    ):
        gpu = {
            "status": "known",
            "source": gpu_start.get("source"),
            "scope": gpu_start.get("scope"),
            "start_used_mib": gpu_start.get("used_mib"),
            "end_used_mib": gpu_end.get("used_mib"),
            "delta_mib": round(
                gpu_end["used_mib"] - gpu_start["used_mib"], 3
            ),
            "reason": None,
        }
    else:
        gpu = {
            "status": "unknown",
            "source": (gpu_start or {}).get("source"),
            "delta_mib": None,
            "reason": (gpu_start or {}).get("reason")
            or (gpu_end or {}).get("reason")
            or "GPU provider unavailable",
        }

    pressure_keys = {}
    first_pressure = clean[0].get("pressure") or {}
    last_pressure = clean[-1].get("pressure") or {}
    for kind in ("cpu", "memory", "io"):
        for scope in ("some", "full"):
            first_row = (first_pressure.get(kind) or {}).get(scope) or {}
            last_row = (last_pressure.get(kind) or {}).get(scope) or {}
            if "total" in last_row and "total" in first_row:
                pressure_keys[f"{kind}_{scope}_stall_us"] = int(
                    last_row["total"] - first_row["total"]
                )
            if "avg300" in last_row:
                pressure_keys[f"{kind}_{scope}_avg300"] = last_row["avg300"]

    vm_first = clean[0].get("vmstat") or {}
    vm_last = clean[-1].get("vmstat") or {}
    swap_io = {}
    for key in ("pswpin", "pswpout", "pgmajfault"):
        if vm_first.get(key) is not None and vm_last.get(key) is not None:
            swap_io[f"{key}_delta"] = vm_last[key] - vm_first[key]

    available_values = [
        s["memory_available_mib"]
        for s in clean
        if s.get("memory_available_mib") is not None
    ]
    swap_used_values = [
        s["swap_used_mib"]
        for s in clean
        if s.get("swap_used_mib") is not None
    ]
    overhead_values = (
        list(overheads_ms)
        if overheads_ms is not None
        else [s.get("sample_overhead_ms") for s in clean if s.get("sample_overhead_ms") is not None]
    )
    return {
        "duration_seconds": round(duration, 3),
        "sample_count": len(clean),
        "expected_samples": expected,
        "missing_samples": missing,
        "gaps": gaps,
        "complete_samples": sum(1 for s in clean if s.get("complete")),
        "incomplete_samples": sum(1 for s in clean if not s.get("complete")),
        "integrated_pss_mib_seconds": round(integrated_pss, 3),
        "median_pss_mib": round(statistics.median(pss_values), 3),
        "peak_pss_mib": round(max(pss_values), 3),
        "min_pss_mib": round(min(pss_values), 3),
        "process_count": {
            "min": min(process_values),
            "max": max(process_values),
            "median": statistics.median(process_values),
            "peak": max(process_values),
        },
        "renderer_process_count": {
            "min": min(renderer_values),
            "max": max(renderer_values),
            "median": statistics.median(renderer_values),
        },
        "integrated_swap_mib_seconds": round(integrated_swap, 3),
        "median_swap_pss_mib": round(statistics.median(swap_values), 3),
        "peak_swap_pss_mib": round(max(swap_values), 3),
        "cpu_seconds": cpu_delta,
        "cpu_core_fraction": (
            round(cpu_delta / duration, 6)
            if cpu_delta is not None and duration > 0
            else None
        ),
        "energy": energy,
        "gpu": gpu,
        "pressure": pressure_keys,
        "swap_io": swap_io,
        "memory_available": {
            "min_mib": round(min(available_values), 3) if available_values else None,
            "median_mib": round(statistics.median(available_values), 3)
            if available_values
            else None,
            "swap_used_median_mib": round(statistics.median(swap_used_values), 3)
            if swap_used_values
            else None,
        },
        "sample_overhead_ms": {
            "mean": round(statistics.mean(overhead_values), 4)
            if overhead_values
            else None,
            "max": round(max(overhead_values), 4) if overhead_values else None,
            "total": round(sum(overhead_values), 4) if overhead_values else None,
        },
        "action_sample_count": len(action_samples or []),
        "_energy_meta": energy_meta,
    }


# ---------------------------------------------------------------------------
# Xvfb display


class XvfbDisplay:
    def __init__(self, geometry: str = "1280x800x24") -> None:
        self.geometry = geometry
        self.proc: subprocess.Popen | None = None
        self.display: str | None = None
        self.log = tempfile.TemporaryFile()

    def start(self) -> str:
        if not shutil.which("Xvfb"):
            raise RuntimeError("Xvfb not installed")
        display_num = None
        for candidate in range(90, 240):
            lock = Path(f"/tmp/.X{candidate}-lock")
            sock = Path(f"/tmp/.X11-unix/X{candidate}")
            if lock.exists() or sock.exists():
                continue
            display_num = candidate
            break
        if display_num is None:
            raise RuntimeError("no free Xvfb display number")
        self.display = f":{display_num}"
        self.proc = subprocess.Popen(
            [
                "Xvfb",
                self.display,
                "-screen",
                "0",
                self.geometry,
                "-nolisten",
                "tcp",
                "-ac",
            ],
            stdout=self.log,
            stderr=self.log,
        )
        sock = Path(f"/tmp/.X11-unix/X{display_num}")
        deadline = time.monotonic() + 5.0
        while time.monotonic() < deadline:
            if self.proc.poll() is not None:
                raise RuntimeError(f"Xvfb exited with code {self.proc.returncode}")
            if sock.exists():
                return self.display
            time.sleep(0.05)
        raise RuntimeError(f"Xvfb display {self.display} did not become ready")

    def stop(self) -> None:
        if self.proc is not None and self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                with contextlib.suppress(Exception):
                    self.proc.wait(timeout=2)
        with contextlib.suppress(Exception):
            self.log.close()

    def __enter__(self) -> str:
        return self.start()

    def __exit__(self, *args) -> None:
        self.stop()


# ---------------------------------------------------------------------------
# B2 eligibility / lifecycle


def inspect_b2_page(page, origin: str) -> dict:
    if page is None:
        return {
            "resolved": True,
            "eligible_clean": False,
            "reasons": ["no_page"],
            "evidence": None,
        }
    try:
        if page.is_closed():
            return {
                "resolved": True,
                "eligible_clean": False,
                "reasons": ["page_closed"],
                "evidence": None,
            }
    except Exception as exc:
        return {
            "resolved": False,
            "eligible_clean": False,
            "reasons": [f"page_state_error: {type(exc).__name__}: {exc}"],
            "evidence": None,
        }
    script = """(origin) => {
        const inputs = [...document.querySelectorAll('input,textarea,select')];
        const dirtyInputs = inputs.filter(el => {
            const type = (el.getAttribute('type') || '').toLowerCase();
            if (type === 'checkbox' || type === 'radio') return el.checked !== el.defaultChecked;
            if (el.tagName === 'SELECT') return [...el.options].some(o => o.selected && !o.defaultSelected);
            return (el.value || '').length > 0;
        }).length;
        const editables = [...document.querySelectorAll('[contenteditable]')];
        const dirtyEditable = editables.filter(el =>
            el.isContentEditable && (el.textContent || '').length > 0).length;
        const media = [...document.querySelectorAll('audio,video')].filter(el =>
            !el.paused || el.currentTime > 0 || !!el.getAttribute('src')).length;
        const passwordFields = document.querySelectorAll('input[type=password]').length;
        const downloads = document.querySelectorAll('a[download]').length;
        const statusEl = document.querySelector('#status');
        const status = statusEl ? (statusEl.textContent || '') : '';
        const url = new URL(location.href);
        const list = window.OzmaMessageList;
        return {
            url: location.href,
            origin: location.origin,
            path: url.pathname,
            query: url.search,
            origin_ok: origin === null ? true : location.origin === origin,
            readyState: document.readyState,
            title: document.title,
            has_message_list: !!(list && typeof list.create === 'function'),
            rows: document.querySelectorAll('#rows > [data-id]').length,
            dirty_inputs: dirtyInputs + dirtyEditable,
            active_media: media,
            password_fields: passwordFields,
            downloads,
            status,
            failed_status: /failed/i.test(status),
        };
    }"""
    try:
        evidence = page.evaluate(script, origin)
    except Exception as exc:
        return {
            "resolved": False,
            "eligible_clean": False,
            "reasons": [f"inspection_failed: {type(exc).__name__}: {exc}"],
            "evidence": None,
        }
    if not isinstance(evidence, dict):
        return {
            "resolved": False,
            "eligible_clean": False,
            "reasons": ["inspection returned non-object"],
            "evidence": evidence,
        }
    required = (
        "origin_ok",
        "readyState",
        "has_message_list",
        "rows",
        "dirty_inputs",
        "active_media",
        "password_fields",
        "downloads",
        "failed_status",
        "path",
    )
    missing = [key for key in required if key not in evidence]
    reasons: list[str] = []
    if missing:
        reasons.append(f"inspection_missing_fields:{','.join(missing)}")
    else:
        if not evidence["origin_ok"]:
            reasons.append("origin_mismatch")
        if evidence["path"] not in ("/", "/index.html"):
            reasons.append(f"unexpected_path:{evidence['path']}")
        if evidence["readyState"] != "complete":
            reasons.append(f"ready_state:{evidence['readyState']}")
        if not evidence["has_message_list"]:
            reasons.append("site_script_not_executed")
        if int(evidence["rows"] or 0) <= 0:
            reasons.append("no_rows")
        if int(evidence["dirty_inputs"] or 0) > 0:
            reasons.append("dirty_input")
        if int(evidence["active_media"] or 0) > 0:
            reasons.append("active_media")
        if int(evidence["password_fields"] or 0) > 0:
            reasons.append("auth_form")
        if int(evidence["downloads"] or 0) > 0:
            reasons.append("download")
        if evidence["failed_status"]:
            reasons.append("failed_status")
    resolved = not missing
    return {
        "resolved": resolved,
        "eligible_clean": resolved and not reasons,
        "reasons": reasons,
        "evidence": evidence,
    }


def b2_release_page(page, origin: str, label: str) -> dict:
    info = inspect_b2_page(page, origin)
    record = {
        "timestamp": utc_now(),
        "label": label,
        "action": "release",
        "eligible_check": info,
        "performed": False,
        "eligible_clean_only": True,
        "duration_ms": None,
    }
    if not info["eligible_clean"]:
        record["skipped_reason"] = "not_eligible_clean"
        return record
    t0 = time.perf_counter()
    try:
        page.close()
    except Exception as exc:
        record["error"] = f"{type(exc).__name__}: {exc}"
        return record
    record["performed"] = True
    record["duration_ms"] = round((time.perf_counter() - t0) * 1000, 3)
    return record


def freeze_b2_page(context, page, origin: str, label: str) -> dict:
    info = inspect_b2_page(page, origin)
    record = {
        "timestamp": utc_now(),
        "label": label,
        "action": "freeze",
        "eligible_check": info,
        "performed": False,
        "eligible_clean_only": True,
        "method": None,
    }
    if not info["eligible_clean"]:
        record["skipped_reason"] = "not_eligible_clean"
        return record, None
    try:
        session = context.new_cdp_session(page)
        session.send("Page.setWebLifecycleState", {"state": "frozen"})
        record["performed"] = True
        record["method"] = "cdp.Page.setWebLifecycleState:frozen"
        return record, session
    except Exception as exc:
        record["error"] = f"{type(exc).__name__}: {exc}"
        return record, None


def restore_b2_page(context, page, session, origin: str, label: str) -> dict:
    record = {
        "timestamp": utc_now(),
        "label": label,
        "action": "restore",
        "performed": False,
        "method": None,
        "duration_ms": None,
    }
    if session is None or page is None:
        record["skipped_reason"] = "not_frozen"
        return record
    t0 = time.perf_counter()
    try:
        session.send("Page.setWebLifecycleState", {"state": "active"})
        page.evaluate("() => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)))")
        record["performed"] = True
        record["method"] = "cdp.Page.setWebLifecycleState:active"
        record["duration_ms"] = round((time.perf_counter() - t0) * 1000, 3)
        record["site_script_after_restore"] = inspect_b2_page(page, origin)
    except Exception as exc:
        record["error"] = f"{type(exc).__name__}: {exc}"
    finally:
        with contextlib.suppress(Exception):
            session.detach()
    return record


# ---------------------------------------------------------------------------
# Browser page helpers


ROWS_WAIT_JS = """rows => {
    const nodes = [...document.querySelectorAll('#rows > [data-id]')];
    return nodes.length === rows.length && nodes.every((n, i) =>
        +n.dataset.id === rows[i].id && +n.dataset.revision === rows[i].revision &&
        n.querySelector('.author').textContent.trim() === rows[i].author &&
        n.querySelector('.text').textContent.trim() === rows[i].text);
}"""

CHANNEL_WAIT_JS = """id => {
    const pressed = document.querySelector('button[aria-pressed=true]');
    return !!pressed && pressed.id === id;
}"""

READ_VIEW_JS = """() => {
    const channel = document.querySelector('button[aria-pressed=true]');
    const rows = [...document.querySelectorAll('#rows > [data-id]')].map(r => ({
        id: +r.dataset.id,
        revision: +r.dataset.revision,
        author: r.querySelector('.author').textContent.trim(),
        text: r.querySelector('.text').textContent.trim(),
    }));
    const resources = performance.getEntriesByType('resource').map(e => e.name);
    const list = window.OzmaMessageList;
    return {
        channel: channel ? channel.id : null,
        rows,
        has_message_list: !!(list && typeof list.create === 'function'),
        resources: resources.filter(name => name.includes('/components/')),
        status: (document.querySelector('#status') || {}).textContent || '',
        visibility: document.visibilityState,
    };
}"""


def wait_fixture_initial(page, timeout_ms: int = 8000) -> None:
    expected = EXPECTED[0]
    page.wait_for_function(ROWS_WAIT_JS, arg=expected["rows"], timeout=timeout_ms)
    page.wait_for_function(CHANNEL_WAIT_JS, arg=expected["channel"], timeout=timeout_ms)


def goto_fixture_page(page, origin: str, timeout_ms: int = 8000) -> float:
    t0 = time.perf_counter()
    page.goto(origin + "/", wait_until="load", timeout=timeout_ms)
    wait_fixture_initial(page, timeout_ms)
    page.add_style_tag(content=BRIDGE_STYLE)
    # Wait one layout/paint registration after applying the anchor probe style.
    page.evaluate(
        "() => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)))"
    )
    return round((time.perf_counter() - t0) * 1000, 3)


def browser_actual_state(page) -> dict:
    return page.evaluate(READ_VIEW_JS)


def verify_browser_view(actual: dict, expected: dict) -> list[str]:
    failures = []
    if actual.get("channel") != expected["channel"]:
        failures.append(
            f"channel {actual.get('channel')!r} != {expected['channel']!r}"
        )
    if actual.get("rows") != expected["rows"]:
        failures.append(f"rows {actual.get('rows')!r} != {expected['rows']!r}")
    if not actual.get("has_message_list"):
        failures.append("site script marker window.OzmaMessageList missing")
    return failures


def browser_anchor_offset(page) -> float | None:
    try:
        value = page.locator('#rows [data-id="3"]').evaluate(
            "row => row.offsetTop - row.parentElement.scrollTop"
        )
        return float(value)
    except Exception:
        return None


def install_input_probe(page) -> None:
    page.evaluate(
        """() => {
            if (!window.__w6Probe) {
                window.__w6Probe = {input: null, clicks: 0};
                const capture = (e) => {
                    if (e.type === 'keydown' && (e.key === 'Enter' || e.key === ' ')) {
                        window.__w6Probe.input = performance.now();
                    }
                    if (e.type === 'click') window.__w6Probe.clicks += 1;
                };
                window.addEventListener('keydown', capture, true);
                window.addEventListener('click', capture, true);
            }
            window.__w6Probe.input = null;
            window.__w6Probe.clicks = 0;
        }"""
    )


def browser_press_action(page, action: str, expected: dict, timeout_ms: int = 6000) -> dict:
    install_input_probe(page)
    t0 = time.perf_counter()
    button = page.locator("#" + action)
    button.focus()
    button.press("Enter")
    page.wait_for_function(ROWS_WAIT_JS, arg=expected["rows"], timeout=timeout_ms)
    page.wait_for_function(CHANNEL_WAIT_JS, arg=expected["channel"], timeout=timeout_ms)
    action_ms = round((time.perf_counter() - t0) * 1000, 3)
    actual = browser_actual_state(page)
    failures = verify_browser_view(actual, expected)
    timing = page.evaluate(
        """async () => {
            const input = window.__w6Probe ? window.__w6Probe.input : null;
            const correct = (input == null) ? null : performance.now() - input;
            const done = await new Promise(resolve => requestAnimationFrame(() =>
                requestAnimationFrame(() => resolve(performance.now()))));
            return {input, correct, done};
        }"""
    )
    input_value = timing.get("input")
    input_to_correct = (
        round(float(timing["correct"]), 3)
        if input_value is not None and timing.get("correct") is not None
        else None
    )
    input_to_paint = (
        round(float(timing["done"]) - float(input_value), 3)
        if input_value is not None and timing.get("done") is not None
        else None
    )
    return {
        "action_ms": action_ms,
        "input_to_correct_view_ms": input_to_correct,
        "input_to_paint_ms": input_to_paint,
        "paint_status": "known" if input_to_paint is not None else "unknown",
        "paint_reason": None if input_to_paint is not None else "no page keydown capture",
        "actual": actual,
        "failures": failures,
    }


def browser_open_measure(page, origin: str) -> dict:
    t0 = time.perf_counter()
    goto_fixture_page(page, origin)
    action_ms = round((time.perf_counter() - t0) * 1000, 3)
    actual = browser_actual_state(page)
    failures = verify_browser_view(actual, EXPECTED[0])
    page.evaluate(
        "() => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(() => r(performance.now()))))"
    )
    return {
        "action_ms": action_ms,
        "open_to_paint_ms": round((time.perf_counter() - t0) * 1000, 3),
        "input_to_correct_view_ms": None,
        "input_to_paint_ms": None,
        "paint_status": "not_applicable_no_input",
        "paint_reason": "open has no user input event",
        "actual": actual,
        "failures": failures,
    }


def browser_handoff_measure(page, timeout_ms: int = 5000) -> dict:
    t0 = time.perf_counter()
    failures = []
    try:
        page.bring_to_front()
        actual = browser_actual_state(page)
        if not actual.get("has_message_list"):
            failures.append("site script marker missing after handoff")
        page.evaluate(
            "() => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)))"
        )
    except Exception as exc:
        actual = None
        failures.append(f"{type(exc).__name__}: {exc}")
    return {
        "action_ms": round((time.perf_counter() - t0) * 1000, 3),
        "actual": actual,
        "failures": failures,
    }


def snapshot_json_bytes(value: Any) -> int:
    return len(json.dumps(value, separators=(",", ":"), ensure_ascii=False).encode("utf-8"))


# ---------------------------------------------------------------------------
# Instrumentation


def collect_provider_instrumentation(
    context,
    origin: str,
    *,
    driver_pid: int | None,
    view_proc,
    phase: str,
) -> dict:
    record: dict[str, Any] = {
        "phase": phase,
        "timestamp": utc_now(),
        "pages": [],
        "site_script_status": "unknown",
        "fixture_renderer_residency": "unknown",
        "browser_renderer_process_count": None,
        "view_resident": None,
        "provider": "playwright+procfs",
        "errors": [],
    }
    try:
        pages = list(context.pages)
    except Exception as exc:
        record["errors"].append(f"page enumeration failed: {type(exc).__name__}: {exc}")
        pages = []
    else:
        fixture_pages = [p for p in pages if not p.is_closed() and p.url.startswith(origin)]
        record["fixture_page_count"] = len(fixture_pages)
        record["total_page_count"] = len(pages)
        if fixture_pages:
            record["fixture_renderer_residency"] = "present"
        else:
            record["fixture_renderer_residency"] = "absent"
        any_executed = False
        unknown = False
        for page in fixture_pages:
            entry: dict[str, Any] = {"url": page.url}
            try:
                actual = browser_actual_state(page)
                entry.update(
                    {
                        "has_message_list": actual.get("has_message_list"),
                        "rows": len(actual.get("rows") or []),
                        "resources": actual.get("resources"),
                        "status": actual.get("status"),
                        "visibility": actual.get("visibility"),
                    }
                )
                if actual.get("has_message_list") and actual.get("rows"):
                    any_executed = True
            except Exception as exc:
                unknown = True
                entry["error"] = f"{type(exc).__name__}: {exc}"
            record["pages"].append(entry)
        if unknown and not any_executed:
            record["site_script_status"] = "unknown"
        elif any_executed:
            record["site_script_status"] = "executed"
        elif fixture_pages:
            record["site_script_status"] = "not_executed"
        else:
            record["site_script_status"] = "not_executed"
    if driver_pid is not None:
        try:
            root = psutil.Process(driver_pid)
            children = root.children(recursive=True)
            record["browser_renderer_process_count"] = sum(
                1 for child in children if _is_renderer(child.pid)
            )
        except Exception as exc:
            record["errors"].append(f"process tree failed: {type(exc).__name__}: {exc}")
    else:
        record["errors"].append("driver pid unavailable")
    try:
        if view_proc is not None and view_proc.poll() is None:
            record["view_resident"] = True
            record["view_pid"] = view_proc.pid
        else:
            record["view_resident"] = False if view_proc is None else False
    except Exception:
        record["view_resident"] = None
    return record


def summarize_instrumentation(phases: list[dict], task_arm: str, paint_statuses: list[str]) -> dict:
    site_statuses = [p.get("site_script_status") for p in phases]
    if any(status == "unknown" for status in site_statuses):
        site_status = "unknown"
    elif any(status == "executed" for status in site_statuses):
        site_status = "executed"
    elif site_statuses:
        site_status = "not_executed"
    else:
        site_status = "unknown"
    renderer_statuses = [p.get("fixture_renderer_residency") for p in phases]
    known_renderer = [s for s in renderer_statuses if s in ("present", "absent")]
    if not known_renderer:
        renderer_status = "unknown"
    elif renderer_statuses and renderer_statuses[-1] == "unknown":
        renderer_status = "unknown"
    else:
        renderer_status = renderer_statuses[-1] if renderer_statuses else "unknown"
    known_paint = bool(paint_statuses) and all(s == "known" for s in paint_statuses)
    if task_arm != "A":
        paint = {
            "status": "unknown",
            "reason": "w6-view JSONL contract exposes no pixel/paint provider; typed view reports verified state only",
        }
    elif known_paint:
        paint = {"status": "known", "reason": None}
    else:
        paint = {
            "status": "unknown",
            "reason": "browser paint timing missing for one or more actions",
        }
    return {
        "site_script_execution": {
            "status": site_status,
            "source": "Playwright DOM/provider instrumentation",
        },
        "renderer_residency": {
            "status": renderer_status,
            "ever_present": any(s == "present" for s in renderer_statuses),
            "source": "Playwright page targets + Chromium renderer process tree",
        },
        "paint": paint,
        "phases": phases,
    }


# ---------------------------------------------------------------------------
# Arm runtime


class ArmFailure(RuntimeError):
    pass


class ArmRuntime:
    def __init__(
        self,
        task: ArmTask,
        config: dict,
        build_meta: dict,
        out_dir: Path,
    ) -> None:
        self.task = task
        self.config = config
        self.build_meta = build_meta
        self.out_dir = out_dir
        self.raw: dict[str, Any] = {
            "samples": [],
            "action_samples": [],
            "attempts": [],
            "pressure_events": [],
            "b2_events": [],
            "instrumentation": [],
            "view_processes": [],
            "server_requests": [],
            "errors": [],
        }
        self.failures: list[str] = []
        self.server = None
        self.server_thread = None
        self.playwright = None
        self.browser = None
        self.context = None
        self.driver_pid: int | None = None
        self.sampler: Sampler | None = None
        self.view: ViewClient | None = None
        self.view_readings = 0
        self.retained_page = None
        self.current_page = None
        self.frozen_page = None
        self.frozen_session = None
        self.origin = ""
        self.arm_start = 0.0
        self.b2_setup_release = None
        self.b2_handoff_releases: list[dict] = []
        self.pressure_events: list[dict] = []

    def run(self) -> dict:
        started_at = utc_now()
        try:
            self._setup()
            self._workload()
            self._finish_measurement()
        except Exception as exc:
            message = f"{type(exc).__name__}: {exc}"
            self.failures.append(message)
            self.raw["errors"].append(message)
        finally:
            self._cleanup()
        summary = self._summarize(started_at)
        ok = not self.failures and bool(summary.get("parity", {}).get("passed"))
        result = {
            "schema": "ozma.w6.matched.arm.v1",
            "sanitized": True,
            "ok": ok,
            "started_at": started_at,
            "finished_at": utc_now(),
            "config_digest": self.config.get("_digest"),
            "task": self.task.as_dict(),
            "build": self.build_meta,
            "config": {
                k: v
                for k, v in self.config.items()
                if not k.startswith("_") and k not in ("backgrounds", "build")
            },
            "summary": summary,
            "raw": self.raw,
            "failures": list(self.failures),
        }
        return result

    def _setup(self) -> None:
        executable = Path(self.config["executable"])
        if not executable.is_file():
            raise ArmFailure(f"Chromium executable missing: {executable}")
        self.server = make_server()
        self.server_thread = threading.Thread(
            target=self.server.serve_forever,
            kwargs={"poll_interval": 0.02},
            name="w6-matched-fixture",
            daemon=True,
        )
        self.server_thread.start()
        self.origin = f"http://127.0.0.1:{self.server.server_port}"
        before = {p.pid for p in psutil.Process().children(recursive=False)}
        from playwright.sync_api import sync_playwright

        self.playwright = sync_playwright().start()
        after = {p.pid for p in psutil.Process().children(recursive=False)}
        new_children = sorted(after - before)
        if not new_children:
            raise ArmFailure("Playwright driver child process not found")
        # The newly spawned Node driver is the parent of the browser tree.
        self.driver_pid = new_children[0]
        if len(new_children) > 1:
            for pid in new_children:
                try:
                    cmd = " ".join(psutil.Process(pid).cmdline()).lower()
                except psutil.Error:
                    continue
                if "playwright" in cmd or "node" in cmd:
                    self.driver_pid = pid
                    break
        launch_args = []
        if os.geteuid() == 0:
            launch_args.append("--no-sandbox")
        self.browser = self.playwright.chromium.launch(
            executable_path=str(executable),
            headless=False,
            args=launch_args,
        )
        self.context = self.browser.new_context(
            viewport=VIEWPORT,
            service_workers="block",
            accept_downloads=False,
        )

        origin = self.origin
        backgrounds = self.config.get("backgrounds") or []
        by_origin = {item["url"]: item["html"] for item in backgrounds}

        def route_handler(route):
            url = route.request.url
            if url.startswith(origin + "/") or url == origin:
                route.continue_()
                return
            item = by_origin.get(url)
            if item is not None:
                route.fulfill(
                    status=200,
                    content_type="text/html; charset=utf-8",
                    body=item,
                )
                return
            route.abort()

        self.context.route("**/*", route_handler)
        for index in range(BACKGROUND_TABS):
            page = self.context.new_page()
            bg_url = f"https://site-{index}.invalid/"
            page.goto(bg_url, wait_until="load", timeout=8000)
            page.wait_for_selector("p", timeout=5000)

        if self.task.arm in ("A", "B"):
            page = self.context.new_page()
            goto_fixture_page(page, self.origin)
            if self.task.arm == "A":
                self.current_page = page
                page.bring_to_front()
            else:
                self.retained_page = page
            setup_check = inspect_b2_page(page, self.origin)
            self.raw["b2_events"].append(
                {
                    "timestamp": utc_now(),
                    "label": "setup-inspect",
                    "action": "inspect",
                    "eligible_check": setup_check,
                    "performed": False,
                    "eligible_clean_only": True,
                }
            )
            self._instrument("setup")
        elif self.task.arm == "C" and self.task.lifecycle == "warm":
            page = self.context.new_page()
            goto_fixture_page(page, self.origin)
            self._instrument("setup-warm-before-release", page=page)
            release = b2_release_page(page, self.origin, "setup-warm-release")
            self.b2_setup_release = release
            self.raw["b2_events"].append(release)
            if not release.get("performed"):
                raise ArmFailure(
                    f"B2 refused warm release (eligible clean only): "
                    f"{release.get('eligible_check', {}).get('reasons')} "
                    f"{release.get('error', '')}".strip()
                )
            self._instrument("after_warm_release")
        else:
            self._instrument("setup-cold-no-page")
        self.sampler = Sampler(
            self._tracked_pids,
            interval=float(self.config["sample_interval"]),
        )
        self.sampler.start()

    def _tracked_pids(self) -> set[int]:
        pids: set[int] = set()
        if self.driver_pid is not None:
            try:
                root = psutil.Process(self.driver_pid)
                pids.update(child.pid for child in root.children(recursive=True))
            except psutil.Error:
                pass
        proc = self.view.proc if self.view is not None else None
        if proc is not None and proc.poll() is None:
            pids.add(proc.pid)
            try:
                pids.update(
                    child.pid
                    for child in psutil.Process(proc.pid).children(recursive=True)
                )
            except psutil.Error:
                pass
        return pids

    def _instrument(self, phase: str, page=None) -> dict:
        if self.context is None:
            return {}
        record = collect_provider_instrumentation(
            self.context,
            self.origin,
            driver_pid=self.driver_pid,
            view_proc=(self.view.proc if self.view is not None else None),
            phase=phase,
        )
        if page is not None:
            record["target_page"] = page.url
        self.raw["instrumentation"].append(record)
        return record

    def _start_view(self) -> None:
        if self.view is not None:
            self._stop_view()
        before_requests = len(snapshot_requests(self.server))
        grace = float(self.config["view_startup_grace"])
        if self.raw["view_processes"]:
            # Re-check the contract quickly on replacement task processes;
            # the full no-greeting window is checked on the first process.
            grace = min(grace, 0.01)
        client = ViewClient(
            Path(self.config["view_binary"]),
            self.task.implementation,
            self.server.server_port,
            timeout=float(self.config["view_timeout"]),
            startup_grace=grace,
        )
        client.start()
        new_requests = snapshot_requests(self.server)[before_requests:]
        info = {
            "attempt_start": getattr(self, "_attempt_counter", 0),
            "pid": client.proc.pid if client.proc else None,
            "startup_ms": client.startup_ms,
            "greeting_checked": client.greeting_checked,
            "early_stdout": client.early_stdout,
            "automatic_read_requests": new_requests,
        }
        self.raw["view_processes"].append(info)
        if new_requests:
            client.stop()
            raise ArmFailure(
                f"w6-view performed automatic read on startup: {new_requests}"
            )
        self.view = client

    def _stop_view(self) -> None:
        if self.view is None:
            return
        client = self.view
        try:
            info = client.quit()
        except Exception as exc:
            info = {"quit_error": f"{type(exc).__name__}: {exc}"}
            client.stop()
        if self.raw["view_processes"]:
            self.raw["view_processes"][-1].update(info)
        self.view = None

    def _workload(self) -> None:
        arm_seconds = float(self.config["arm_seconds"])
        task_interval = float(self.config["task_interval"])
        planned_pressure = generate_pressure_events(self.config)
        self.arm_start = time.monotonic()
        self._attempt_counter = 0
        next_attempt_time = 0.0
        pressure_cursor = 0
        active_pressure: dict | None = None
        arm_failed = False
        while not arm_failed:
            elapsed = time.monotonic() - self.arm_start
            if elapsed >= arm_seconds and self._attempt_counter > 0:
                break
            if (
                active_pressure is None
                and pressure_cursor < len(planned_pressure)
                and elapsed >= planned_pressure[pressure_cursor]["start_seconds"]
            ):
                active_pressure = self._apply_pressure(
                    planned_pressure[pressure_cursor], elapsed
                )
                pressure_cursor += 1
                continue
            if active_pressure is not None:
                hold = float(active_pressure["planned"]["hold_seconds"])
                start_actual = float(active_pressure["actual_start_elapsed"])
                end_at = self.arm_start + start_actual + hold
                end_limit = self.arm_start + arm_seconds
                while time.monotonic() < min(end_at, end_limit):
                    time.sleep(min(0.05, max(0.0, min(end_at, end_limit) - time.monotonic())))
                self._release_pressure(active_pressure)
                active_pressure = None
                if time.monotonic() - self.arm_start >= arm_seconds:
                    break
                continue
            due_mono = self.arm_start + next_attempt_time
            now = time.monotonic()
            if now < due_mono:
                target = min(due_mono, self.arm_start + arm_seconds)
                if pressure_cursor < len(planned_pressure):
                    target = min(
                        target,
                        self.arm_start
                        + planned_pressure[pressure_cursor]["start_seconds"],
                    )
                delay = max(0.0, target - now)
                if delay > 0:
                    time.sleep(min(0.2, delay))
                continue
            if time.monotonic() - self.arm_start >= arm_seconds and self._attempt_counter > 0:
                break
            attempt = self._run_attempt(self._attempt_counter)
            self.raw["attempts"].append(attempt)
            self._attempt_counter += 1
            next_attempt_time = self._attempt_counter * task_interval
            if not attempt.get("ok"):
                arm_failed = True
                for error in attempt.get("errors", []):
                    self.failures.append(error)
                break
        while active_pressure is not None:
            self._release_pressure(active_pressure)
            active_pressure = None
        for pending in planned_pressure[pressure_cursor:]:
            self.raw["pressure_events"].append(
                {
                    "planned": pending,
                    "applied": False,
                    "reason": "arm ended before scheduled pressure",
                }
            )

    def _apply_pressure(self, planned: dict, elapsed: float) -> dict:
        record: dict[str, Any] = {
            "planned": planned,
            "actual_start_elapsed": round(elapsed, 3),
            "b2": None,
            "verified": None,
        }
        if self.task.arm == "A":
            info = inspect_b2_page(self.current_page, self.origin)
            record["b2"] = {
                "action": "protected",
                "reason": "active foreground fixture page is protected/in-use",
                "eligible_check": info,
            }
            record["verified"] = bool(info.get("resolved"))
        elif self.task.arm == "B":
            if self.retained_page is not None and not self.retained_page.is_closed():
                freeze, session = freeze_b2_page(
                    self.context, self.retained_page, self.origin, "pressure-freeze"
                )
                record["b2"] = freeze
                if freeze.get("performed") and session is not None:
                    self.frozen_page = self.retained_page
                    self.frozen_session = session
                    record["verified"] = True
                elif freeze.get("skipped_reason") == "not_eligible_clean":
                    # Correct B2 protection: do not freeze unknown/dirty pages.
                    record["verified"] = bool(
                        freeze.get("eligible_check", {}).get("resolved")
                    )
                else:
                    record["verified"] = False
            else:
                record["b2"] = {
                    "action": "protected",
                    "reason": "retained page absent/unavailable",
                }
                record["verified"] = False
        else:
            # C cold has no page; C warm released its eligible clean page at setup.
            pages = []
            try:
                pages = [
                    p
                    for p in self.context.pages
                    if not p.is_closed() and p.url.startswith(self.origin)
                ]
            except Exception:
                pages = []
            if not pages:
                info = {
                    "resolved": True,
                    "eligible_clean": False,
                    "reasons": ["no_fixture_page_in_c_arm"],
                    "evidence": None,
                }
                record["b2"] = {
                    "action": "discard_eligible",
                    "performed": False,
                    "reason": "no fixture page resident after cold avoidance/eligible release",
                    "eligible_check": info,
                }
                record["verified"] = True
            else:
                release = b2_release_page(
                    pages[0], self.origin, "pressure-c-release"
                )
                record["b2"] = release
                record["verified"] = bool(
                    release.get("performed")
                    or release.get("skipped_reason") == "not_eligible_clean"
                )
                if release.get("performed"):
                    self.raw["b2_events"].append(release)
        self.pressure_events.append(record)
        self.raw["pressure_events"].append(record)
        if self.sampler is not None:
            self.sampler.record(label="action-pressure")
        self._instrument("pressure-applied")
        return record

    def _release_pressure(self, record: dict) -> None:
        record["actual_end_elapsed"] = round(
            time.monotonic() - self.arm_start, 3
        )
        record["duration_seconds"] = round(
            record["actual_end_elapsed"] - record["actual_start_elapsed"], 3
        )
        if self.task.arm == "B" and self.frozen_session is not None:
            restore = restore_b2_page(
                self.context,
                self.frozen_page,
                self.frozen_session,
                self.origin,
                "pressure-restore",
            )
            record["restore"] = restore
            if not restore.get("performed"):
                record["verified"] = False
            self.frozen_session = None
            self.frozen_page = None
            self.raw["b2_events"].append(restore)
        else:
            record["restore"] = {
                "action": "none",
                "reason": "no frozen fixture page in this arm",
            }
        if self.sampler is not None:
            self.sampler.record(label="action-pressure")
        self._instrument("pressure-released")

    def _run_attempt(self, attempt_index: int) -> dict:
        self._attempt_counter = attempt_index
        t0 = time.perf_counter()
        errors: list[str] = []
        actions: list[dict] = []
        switches: list[dict] = []
        attempt = {
            "attempt": attempt_index,
            "ok": False,
            "started_at": utc_now(),
            "actions": actions,
            "switches": switches,
            "handoff": None,
            "restore_ms": None,
            "handoff_open_ms": None,
            "task_completion_ms": None,
            "sequence_ms": None,
            "startup_ms": None,
            "errors": errors,
        }
        handoff_page = None
        try:
            clear_requests(self.server)
            if self.task.arm == "A":
                if self.current_page is None or self.current_page.is_closed():
                    startup_start = time.perf_counter()
                    self.current_page = self.context.new_page()
                    attempt["startup_ms"] = round(
                        (time.perf_counter() - startup_start) * 1000, 3
                    )
                else:
                    attempt["startup_ms"] = 0.0
            else:
                self._start_view()
                attempt["startup_ms"] = (
                    self.view.startup_ms if self.view is not None else None
                )
            sequence_def = SEQUENCE_DEFS[self.task.sequence]
            steps = list(sequence_def["steps"])
            handoff_step = next((s for s in steps if s["action"] == "handoff"), None)
            for step in steps:
                if step["action"] == "handoff":
                    self._run_switch_burst(attempt, switches, errors)
                    self._do_handoff(step, attempt, errors)
                    if self.task.arm == "C":
                        handoff_page = getattr(self, "_handoff_page", None)
                    break
                self._do_action(step, attempt, actions, errors)
            if handoff_step is None:
                self._run_switch_burst(attempt, switches, errors)
            attempt["task_completion_ms"] = round((time.perf_counter() - t0) * 1000, 3)
            attempt["sequence_ms"] = round(
                sum(a.get("action_ms") or 0.0 for a in actions), 3
            )
            attempt["ok"] = not errors
        except Exception as exc:
            errors.append(f"{type(exc).__name__}: {exc}")
            attempt["ok"] = False
        finally:
            if self.task.arm == "C" and handoff_page is not None:
                try:
                    if not handoff_page.is_closed():
                        release = b2_release_page(
                            handoff_page, self.origin, "post-handoff-release"
                        )
                        self.b2_handoff_releases.append(release)
                        self.raw["b2_events"].append(release)
                        if not release.get("performed"):
                            errors.append(
                                "B2 refused post-handoff release: "
                                + str(release.get("eligible_check", {}).get("reasons"))
                            )
                            attempt["ok"] = False
                except Exception as exc:
                    errors.append(f"post-handoff cleanup failed: {type(exc).__name__}: {exc}")
                    attempt["ok"] = False
                self._handoff_page = None
            if not attempt["ok"]:
                self._instrument("attempt-failed")
            else:
                self._instrument("attempt-end")
        # attach ledger parity metadata and return
        return attempt

    def _record_action(
        self,
        step: dict,
        *,
        request_check: Callable[[], list[str]],
        action_ms: float,
        input_to_correct: float | None,
        input_to_paint: float | None,
        paint_status: str,
        paint_reason: str | None,
        actual: Any,
        snapshot_bytes: int,
        focus: str | None,
        anchor: Any,
        handoff: bool | None,
        response_error: str | None,
        action_failures: list[str],
        anchor_offset: float | None = None,
    ) -> dict:
        request_failures = request_check()
        failures = list(request_failures) + list(action_failures)
        if response_error:
            failures.append(response_error)
        record = {
            "action": step["action"],
            "kind": step["kind"],
            "expected_index": step["expected_index"],
            "expected_snapshot": EXPECTED[step["expected_index"]],
            "action_ms": round(action_ms, 3),
            "input_to_correct_view_ms": input_to_correct,
            "input_to_paint_ms": input_to_paint,
            "paint_status": paint_status,
            "paint_reason": paint_reason,
            "snapshot_bytes": snapshot_bytes,
            "actual": actual,
            "focus": focus,
            "anchor": anchor,
            "handoff": handoff,
            "error": response_error,
            "anchor_offset": anchor_offset,
            "ok": not failures,
            "failures": failures,
        }
        return record

    def _check_requests(self, expected_path: str | None, before_count: int) -> list[str]:
        actual = new_api_requests(self.server, before_count)
        expected = [expected_path] if expected_path else []
        if actual != expected:
            return [f"server api requests {actual!r} != {expected!r}"]
        return []

    def _do_action(
        self, step: dict, attempt: dict, actions: list[dict], errors: list[str]
    ) -> None:
        action = step["action"]
        expected = EXPECTED[step["expected_index"]]
        before_count = len(snapshot_requests(self.server))
        failures: list[str] = []
        anchor_offset = None
        focus = None
        anchor = None
        handoff = None
        response_error = None
        if self.task.arm == "A":
            page = self.current_page
            if action == "a" and step["kind"] == "open":
                result = browser_open_measure(page, self.origin)
                action_ms = result["action_ms"]
                input_correct = None
                input_paint = None
                paint_status = result["paint_status"]
                paint_reason = result["paint_reason"]
                actual = result["actual"]
                snapshot_bytes = snapshot_json_bytes(actual)
                failures.extend(result["failures"])
            else:
                try:
                    result = browser_press_action(page, action, expected)
                    action_ms = result["action_ms"]
                    input_correct = result["input_to_correct_view_ms"]
                    input_paint = result["input_to_paint_ms"]
                    paint_status = result["paint_status"]
                    paint_reason = result["paint_reason"]
                    actual = result["actual"]
                    snapshot_bytes = snapshot_json_bytes(actual)
                    failures.extend(result["failures"])
                except Exception as exc:
                    action_ms = 0.0
                    input_correct = None
                    input_paint = None
                    paint_status = "unknown"
                    paint_reason = None
                    actual = None
                    snapshot_bytes = 0
                    failures.append(f"{type(exc).__name__}: {exc}")
            if step.get("check_anchor"):
                anchor_offset = browser_anchor_offset(page)
                if anchor_offset is None or abs(anchor_offset) > 1:
                    failures.append(f"lost scroll anchor: {anchor_offset!r}")
        else:
            client = self.view
            if client is None:
                raise ArmFailure("w6-view process missing")
            before_view = len(snapshot_requests(self.server))
            try:
                if action == "a" and step["kind"] == "open":
                    reply, elapsed_ms = client.send("a")
                else:
                    reply, elapsed_ms = client.send(action)
                action_ms = elapsed_ms
                input_correct = None if step["kind"] == "open" else elapsed_ms
                input_paint = None
                paint_status = "unknown"
                paint_reason = (
                    "w6-view JSONL contract exposes no pixel/paint provider"
                )
                actual = reply.get("snapshot")
                focus = reply.get("focus")
                anchor = reply.get("anchor")
                handoff = reply.get("handoff")
                response_error = reply.get("error")
                snapshot_bytes = snapshot_json_bytes(actual) if actual is not None else 0
                failures.extend(validate_view_action_reply(reply, action, expected))
            except Exception as exc:
                action_ms = 0.0
                input_correct = None
                input_paint = None
                paint_status = "unknown"
                paint_reason = "protocol failure"
                actual = None
                failures.append(f"{type(exc).__name__}: {exc}")
                before_count = before_view
        try:
            request_failures = self._check_requests(
                step.get("expected_path"), before_count
            )
        except Exception as exc:
            request_failures = [f"request log check failed: {type(exc).__name__}: {exc}"]
        if request_failures:
            failures.extend(request_failures)
        if (
            self.task.arm != "A"
            and step.get("check_anchor")
            and action != "handoff"
        ):
            # Anchor validity is checked in the reply validator; offset not exposed.
            pass
        record = {
            "action": action,
            "kind": step["kind"],
            "expected_index": step["expected_index"],
            "expected_snapshot": EXPECTED[step["expected_index"]],
            "action_ms": round(action_ms, 3),
            "input_to_correct_view_ms": input_correct,
            "input_to_paint_ms": input_paint,
            "paint_status": paint_status,
            "paint_reason": paint_reason,
            "snapshot_bytes": snapshot_bytes,
            "actual": actual,
            "focus": focus,
            "anchor": anchor,
            "handoff": handoff,
            "error": response_error,
            "anchor_offset": anchor_offset,
            "ok": not failures,
            "failures": failures,
        }
        actions.append(record)
        if failures:
            errors.extend(f"{action}: {failure}" for failure in failures)

    def _run_switch_burst(
        self,
        attempt: dict,
        switches: list[dict],
        errors: list[str],
    ) -> None:
        pairs = int(self.config.get("switches_per_task", 0))
        if pairs <= 0:
            return
        sequence_def = SEQUENCE_DEFS[self.task.sequence]
        expected_b, expected_a = sequence_def["switch_expect"]
        for pair in range(pairs):
            for expectation in (expected_b, expected_a):
                action = expectation["action"]
                expected = EXPECTED[expectation["expected_index"]]
                before_count = len(snapshot_requests(self.server))
                failures: list[str] = []
                focus = None
                anchor = None
                handoff = None
                response_error = None
                if self.task.arm == "A":
                    try:
                        result = browser_press_action(
                            self.current_page, action, expected
                        )
                        action_ms = result["action_ms"]
                        input_correct = result["input_to_correct_view_ms"]
                        input_paint = result["input_to_paint_ms"]
                        paint_status = result["paint_status"]
                        paint_reason = result["paint_reason"]
                        actual = result["actual"]
                        snapshot_bytes = snapshot_json_bytes(actual)
                        failures.extend(result["failures"])
                    except Exception as exc:
                        action_ms = 0.0
                        input_correct = None
                        input_paint = None
                        paint_status = "unknown"
                        paint_reason = None
                        actual = None
                        snapshot_bytes = 0
                        failures.append(f"{type(exc).__name__}: {exc}")
                else:
                    try:
                        reply, elapsed_ms = self.view.send(action)
                        action_ms = elapsed_ms
                        input_correct = elapsed_ms
                        input_paint = None
                        paint_status = "unknown"
                        paint_reason = (
                            "w6-view JSONL contract exposes no pixel/paint provider"
                        )
                        actual = reply.get("snapshot")
                        focus = reply.get("focus")
                        anchor = reply.get("anchor")
                        handoff = reply.get("handoff")
                        response_error = reply.get("error")
                        snapshot_bytes = (
                            snapshot_json_bytes(actual) if actual is not None else 0
                        )
                        failures.extend(
                            validate_view_action_reply(reply, action, expected)
                        )
                    except Exception as exc:
                        action_ms = 0.0
                        input_correct = None
                        input_paint = None
                        paint_status = "unknown"
                        paint_reason = "protocol failure"
                        actual = None
                        snapshot_bytes = 0
                        failures.append(f"{type(exc).__name__}: {exc}")
                failures.extend(self._check_requests(None, before_count))
                record = {
                    "pair": pair,
                    "action": action,
                    "expected_index": expectation["expected_index"],
                    "action_ms": round(action_ms, 3),
                    "input_to_correct_view_ms": input_correct,
                    "input_to_paint_ms": input_paint,
                    "paint_status": paint_status,
                    "paint_reason": paint_reason,
                    "snapshot_bytes": snapshot_bytes,
                    "actual": actual,
                    "focus": focus,
                    "anchor": anchor,
                    "handoff": handoff,
                    "error": response_error,
                    "ok": not failures,
                    "failures": failures,
                }
                switches.append(record)
                if failures:
                    errors.extend(f"cached switch {action}: {failure}" for failure in failures)
                    return

    def _do_handoff(
        self, step: dict, attempt: dict, errors: list[str]
    ) -> None:
        expected = EXPECTED[step["expected_index"]]
        before_count = len(snapshot_requests(self.server))
        failures: list[str] = []
        handoff_record: dict[str, Any] = {
            "action": "handoff",
            "expected_index": step["expected_index"],
            "view": None,
            "browser": None,
            "ok": False,
            "failures": failures,
        }
        if self.task.arm == "A":
            result = browser_handoff_measure(self.current_page)
            after = snapshot_requests(self.server)[before_count:]
            failures.extend(result["failures"])
            if after:
                failures.append(f"handoff produced requests {after!r}")
            handoff_record["browser"] = result
            handoff_record["action_ms"] = result["action_ms"]
            attempt["handoff"] = handoff_record
            attempt["handoff_ms"] = result["action_ms"]
        else:
            client = self.view
            try:
                reply, elapsed_ms = client.send("handoff")
                view_failures = validate_view_action_reply(reply, "handoff", expected)
                failures.extend(view_failures)
                handoff_record["view"] = {
                    "reply": reply,
                    "action_ms": round(elapsed_ms, 3),
                    "snapshot_bytes": snapshot_json_bytes(reply.get("snapshot")),
                    "failures": view_failures,
                }
                after = snapshot_requests(self.server)[before_count:]
                if after:
                    failures.append(f"view handoff made requests {after!r}")
            except Exception as exc:
                failures.append(f"{type(exc).__name__}: {exc}")
            if self.task.arm == "B":
                if self.retained_page is None or self.retained_page.is_closed():
                    failures.append("retained browser page is not resident")
                    browser_result = {"action_ms": None, "failures": ["retained page missing"]}
                else:
                    started = time.perf_counter()
                    goto_fixture_page(self.retained_page, self.origin)
                    browser_result = browser_handoff_measure(self.retained_page)
                    browser_result['action_ms'] = round((time.perf_counter() - started) * 1000, 3)
                    failures.extend(browser_result["failures"])
                    failures.extend(verify_browser_view(browser_actual_state(self.retained_page), EXPECTED[0]))
                    failures.extend(self._check_requests(PATHS[0], before_count))
                handoff_record["browser"] = browser_result
                if handoff_record.get("view"):
                    handoff_record["action_ms"] = handoff_record["view"]["action_ms"]
                    attempt["handoff_ms"] = handoff_record["view"]["action_ms"]
            elif self.task.arm == "C":
                page = None
                try:
                    t_open = time.perf_counter()
                    page = self.context.new_page()
                    goto_ms = goto_fixture_page(page, self.origin)
                    open_to_paint = page.evaluate(
                        "() => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(() => r(performance.now()))))"
                    )
                    handoff_ms = round((time.perf_counter() - t_open) * 1000, 3)
                    actual = browser_actual_state(page)
                    browser_failures = verify_browser_view(actual, EXPECTED[0])
                    failures.extend(browser_failures)
                    after_open = snapshot_requests(self.server)[before_count:]
                    after_open_api = api_requests(after_open)
                    # View handoff itself must make no requests; the full-site
                    # browser page load is the counted L0 fallback.
                    view_part = after_open_api[:]
                    if view_part != [PATHS[0]]:
                        failures.append('unexpected requests during cold browser handoff')
                    handoff_record["browser"] = {
                        "action_ms": handoff_ms,
                        "goto_ms": goto_ms,
                        "open_to_paint_ms": round(open_to_paint, 3),
                        "actual": actual,
                        "api_requests": view_part,
                        "all_requests": after_open,
                        "failures": browser_failures,
                        "lifecycle": self.task.lifecycle,
                    }
                    attempt["handoff_open_ms"] = handoff_ms
                    attempt["restore_ms"] = handoff_ms
                    if self.sampler is not None:
                        self.sampler.record(label="action-handoff-open")
                    self._instrument("handoff-open", page=page)
                    self._handoff_page = page
                except Exception as exc:
                    failures.append(f"full-site handoff failed: {type(exc).__name__}: {exc}")
                    handoff_record["browser"] = {"error": str(exc)}
                if handoff_record.get("view"):
                    handoff_record["action_ms"] = handoff_record["view"]["action_ms"]
                    attempt["handoff_ms"] = handoff_record["view"]["action_ms"]
        if self.task.arm != 'A' and not failures:
            elapsed = handoff_record['view']['action_ms'] + handoff_record['browser']['action_ms']
            handoff_record['action_ms'] = attempt['handoff_ms'] = round(elapsed, 3)
        handoff_record["ok"] = not failures
        attempt["handoff"] = handoff_record
        if failures:
            errors.extend(f"handoff: {failure}" for failure in failures)

    def _finish_measurement(self) -> None:
        if self.sampler is not None:
            self.sampler.stop()
        self._instrument("final-before-cleanup")

    def _cleanup(self) -> None:
        if self.sampler is not None and getattr(self.sampler, "_thread", None) is not None:
            try:
                if not self.sampler._stop.is_set():
                    self.sampler.stop()
            except Exception:
                pass
        if self.frozen_session is not None:
            with contextlib.suppress(Exception):
                self.frozen_session.send(
                    "Page.setWebLifecycleState", {"state": "active"}
                )
            with contextlib.suppress(Exception):
                self.frozen_session.detach()
            self.frozen_session = None
        self._stop_view()
        if self.context is not None:
            with contextlib.suppress(Exception):
                self.context.close()
        if self.browser is not None:
            with contextlib.suppress(Exception):
                self.browser.close()
        if self.playwright is not None:
            with contextlib.suppress(Exception):
                self.playwright.stop()
        if self.server is not None:
            with contextlib.suppress(Exception):
                self.server.shutdown()
            with contextlib.suppress(Exception):
                self.server.server_close()
        if self.server_thread is not None:
            self.server_thread.join(timeout=3)
        if self.server is not None:
            self.raw["server_requests"] = snapshot_requests(self.server)

    def _summarize(self, started_at: str) -> dict:
        raw = self.raw
        samples = []
        energy_meta = None
        gpu_start = None
        gpu_end = None
        overheads = None
        if self.sampler is not None:
            snap = self.sampler.raw_snapshot()
            samples = snap["samples"]
            raw["samples"] = [_strip_internal(s) for s in samples]
            raw["action_samples"] = [_strip_internal(s) for s in snap["action_samples"]]
            energy_meta = snap["energy"]
            gpu_start = snap["gpu_start"]
            gpu_end = snap.get("gpu_end")
            overheads = snap["overheads_ms"]
            raw["energy_meta"] = energy_meta
            raw["gpu"] = {"start": gpu_start, "end": gpu_end}
        metrics = summarize_samples(
            samples,
            interval=float(self.config["sample_interval"]),
            action_samples=raw.get("action_samples"),
            energy_meta=energy_meta,
            gpu_start=gpu_start,
            gpu_end=gpu_end,
            overheads_ms=overheads,
        )
        metrics.pop("_energy_meta", None)

        attempts = raw["attempts"]
        completion_values = [
            a["task_completion_ms"]
            for a in attempts
            if a.get("task_completion_ms") is not None
        ]
        completion_summary = latency_summary(completion_values)
        completion_summary["cold_ms"] = (
            attempts[0].get("task_completion_ms")
            if attempts and attempts[0].get("task_completion_ms") is not None
            else None
        )
        warm_values = [
            a["task_completion_ms"]
            for a in attempts[1:]
            if a.get("task_completion_ms") is not None
        ]
        completion_summary["warm_median_ms"] = (
            round(statistics.median(warm_values), 3) if warm_values else None
        )
        completion_summary["warm_p95_ms"] = (
            round(percentile(warm_values, 0.95), 3) if warm_values else None
        )

        switch_actions = []
        input_actions = []
        paint_actions = []
        for attempt in attempts:
            for action in attempt.get("actions", []):
                if action["kind"] in ("open", "handoff"):
                    continue
                input_actions.append(action)
                if action.get("input_to_correct_view_ms") is not None:
                    paint_actions.append(action)
                if action["action"] in ("a", "b"):
                    switch_actions.append(action)
            for switch in attempt.get("switches", []):
                input_actions.append(switch)
                if switch.get("input_to_correct_view_ms") is not None:
                    paint_actions.append(switch)
                if switch["action"] in ("a", "b"):
                    switch_actions.append(switch)

        def values_for(records: list[dict], key: str) -> list[float]:
            return [
                float(r[key])
                for r in records
                if r.get(key) is not None and math.isfinite(float(r[key]))
            ]

        switch_correct = latency_summary(values_for(switch_actions, "input_to_correct_view_ms"))
        switch_paint = latency_summary(values_for(switch_actions, "input_to_paint_ms"))
        input_correct = latency_summary(values_for(input_actions, "input_to_correct_view_ms"))
        input_paint = latency_summary(values_for(input_actions, "input_to_paint_ms"))
        paint_statuses = [r.get("paint_status") for r in input_actions if r.get("paint_status")]
        if self.task.arm == "A" and input_actions:
            paint_known = (
                all(r.get("paint_status") == "known" for r in input_actions)
                and input_paint["count"] == len(input_actions)
            )
            paint_summary_latency = {
                **input_paint,
                "status": "known" if paint_known else "unknown",
                "reason": None if paint_known else "browser paint sample missing",
            }
            switch_paint_summary = {
                **switch_paint,
                "status": "known"
                if switch_paint["count"] == len(switch_actions) and switch_actions
                else "unknown",
                "reason": None
                if switch_paint["count"] == len(switch_actions) and switch_actions
                else "browser switch paint sample missing",
            }
        else:
            paint_summary_latency = {
                **input_paint,
                "status": "unknown",
                "reason": "w6-view contract exposes no pixel/paint provider",
            }
            switch_paint_summary = {
                **switch_paint,
                "status": "unknown",
                "reason": "w6-view contract exposes no pixel/paint provider",
            }

        restore_values = []
        for attempt in attempts:
            if attempt.get("restore_ms") is not None:
                restore_values.append(float(attempt["restore_ms"]))
        for event in raw.get("pressure_events", []):
            restore = event.get("restore") or {}
            if restore.get("duration_ms") is not None:
                restore_values.append(float(restore["duration_ms"]))
        restore_summary = latency_summary(restore_values)

        snapshot_values = []
        for attempt in attempts:
            for action in list(attempt.get("actions", [])) + list(attempt.get("switches", [])):
                if action.get("snapshot_bytes") is not None:
                    snapshot_values.append(action["snapshot_bytes"])
        snapshot_summary = {
            "count": len(snapshot_values),
            "total_bytes": sum(snapshot_values),
            "max_bytes": max(snapshot_values) if snapshot_values else None,
            "median_bytes": round(statistics.median(snapshot_values), 3)
            if snapshot_values
            else None,
        }

        coverage = {
            "attempts": len(attempts),
            "completed_attempts": sum(1 for a in attempts if a.get("ok")),
            "failed_attempts": sum(1 for a in attempts if not a.get("ok")),
            "handoffs": sum(
                1 for a in attempts if a.get("handoff") is not None
            ),
            "completed_l3_tasks": (
                sum(1 for a in attempts if a.get("ok"))
                if self.task.arm in ("B", "C")
                else 0
            ),
            "completed_l0_tasks": (
                sum(1 for a in attempts if a.get("ok"))
                if self.task.arm == "A"
                else 0
            ),
            "unsupported_handoff_tasks": sum(
                1 for a in attempts if a.get("handoff") is not None
            ),
            "failure_reasons": sorted(
                {
                    error.split(":", 1)[0]
                    for a in attempts
                    for error in a.get("errors", [])
                }
            ),
            "time_at_l0_seconds": round(
                sum(float(a.get("handoff_open_ms") or 0.0) for a in attempts)
                / 1000.0,
                3,
            ),
            "handoff_time_seconds": round(
                sum(float(a.get("handoff_ms") or 0.0) for a in attempts) / 1000.0,
                3,
            ),
        }

        ledger_rows = 0
        parity_failures: list[str] = []
        for attempt in attempts:
            for action in list(attempt.get("actions", [])) + list(attempt.get("switches", [])):
                ledger_rows += 1
                if not action.get("ok"):
                    parity_failures.extend(
                        f"attempt {attempt.get('attempt')} {action.get('action')}: {failure}"
                        for failure in action.get("failures", [])
                    )
            handoff = attempt.get("handoff")
            if handoff is not None:
                ledger_rows += 1
                if not handoff.get("ok"):
                    parity_failures.extend(
                        f"attempt {attempt.get('attempt')} handoff: {failure}"
                        for failure in handoff.get("failures", [])
                    )
            if not attempt.get("ok") and not attempt.get("errors"):
                parity_failures.append(
                    f"attempt {attempt.get('attempt')} failed without reason"
                )
        parity = {
            "oracle": "unmodified verify.EXPECTED / verify.PATHS",
            "rows_checked": ledger_rows,
            "passed": not parity_failures and not self.failures,
            "failures": parity_failures + list(self.failures),
        }

        phases = list(raw["instrumentation"])
        instrumentation = summarize_instrumentation(
            phases, self.task.arm, paint_statuses
        )

        b2_events = list(raw.get("b2_events", []))
        b2_release_events = [
            event for event in b2_events if event.get("action") == "release"
        ]
        b2_violations = [
            event
            for event in b2_release_events
            if event.get("performed") and not event.get("eligible_check", {}).get("eligible_clean")
        ]
        pressure_planned = generate_pressure_events(self.config)
        pressure_records = raw.get("pressure_events", [])
        pressure_applied = [
            event for event in pressure_records if event.get("actual_start_elapsed") is not None
        ]
        pressure_verified = all(
            event.get("verified") is True for event in pressure_applied
        ) and len(pressure_applied) == len(pressure_planned)
        if self.task.arm == "C" and self.task.lifecycle == "warm":
            setup_release_required = True
            setup_release_ok = bool(
                self.b2_setup_release and self.b2_setup_release.get("performed")
            )
        elif self.task.arm == "C":
            setup_release_required = False
            setup_release_ok = True
        else:
            setup_release_required = False
            setup_release_ok = True
        b2 = {
            "eligible_clean_only": True,
            "setup_release_required": setup_release_required,
            "setup_release_ok": setup_release_ok,
            "releases": b2_release_events,
            "violations": b2_violations,
            "pressure_planned": len(pressure_planned),
            "pressure_applied": len(pressure_applied),
            "pressure_verified": pressure_verified,
            "pressure_events": pressure_records,
            "verified": (
                not b2_violations
                and setup_release_ok
                and (not pressure_planned or pressure_verified)
            ),
        }

        ok_attempts = [a for a in attempts if a.get("ok")]
        summary = {
            "ok": not self.failures,
            "arm": self.task.arm,
            "scenario": self.task.scenario,
            "diagnostic": bool(self.config.get("diagnostic")),
            "arm_seconds": float(self.config.get("arm_seconds", 0.0)),
            "metrics": metrics,
            "latency": {
                "completion": completion_summary,
                "channel_switch": {
                    **switch_correct,
                    "input_to_paint": switch_paint_summary,
                },
                "input": {
                    **input_correct,
                    "input_to_paint": paint_summary_latency,
                },
                "restore": restore_summary,
            },
            "snapshot_bytes": snapshot_summary,
            "coverage": coverage,
            "parity": parity,
            "instrumentation": instrumentation,
            "b2": b2,
            "pressure": {
                "planned": pressure_planned,
                "events": pressure_records,
            },
            "failures": list(self.failures)
            + [error for a in attempts for error in a.get("errors", [])],
            "successful_attempts": len(ok_attempts),
        }
        return summary


def generate_pressure_events(config: dict) -> list[dict]:
    sequence = config.get("pressure_sequence", "none")
    arm_seconds = float(config.get("arm_seconds", 0.0))
    if sequence == "none" or arm_seconds <= 0:
        return []
    ratio = float(config.get("pressure_at_ratio", 0.5))
    hold = float(config.get("pressure_hold_seconds") or 0.0)
    if hold <= 0:
        hold = max(0.2, min(60.0, arm_seconds * 0.1))
    events = []
    if sequence == "midpoint":
        start = max(0.05, min(arm_seconds * ratio, max(0.05, arm_seconds - hold - 0.05)))
        events.append(
            {
                "index": 1,
                "start_seconds": round(start, 3),
                "hold_seconds": round(hold, 3),
                "end_seconds": round(start + hold, 3),
                "kind": "midpoint",
            }
        )
    elif sequence == "periodic":
        every = float(config.get("pressure_every_seconds") or 1800.0)
        if every <= 0:
            every = 1800.0
        start = every
        index = 1
        while start + hold <= arm_seconds + 1e-6:
            events.append(
                {
                    "index": index,
                    "start_seconds": round(start, 3),
                    "hold_seconds": round(hold, 3),
                    "end_seconds": round(start + hold, 3),
                    "kind": "periodic",
                }
            )
            start += every
            index += 1
        if not events:
            # Short diagnostic periodic run: still use one deterministic event.
            start = max(0.05, min(arm_seconds * ratio, max(0.05, arm_seconds - hold - 0.05)))
            events.append(
                {
                    "index": 1,
                    "start_seconds": round(start, 3),
                    "hold_seconds": round(hold, 3),
                    "end_seconds": round(start + hold, 3),
                    "kind": "periodic-short",
                }
            )
    elif sequence != "none":
        raise ValueError(f"unknown pressure sequence {sequence!r}")
    return events


def background_pages(config: dict) -> list[dict]:
    seed = int(config.get("profile_seed", 1))
    rng_seed_base = seed & 0xFFFFFFFF
    pages = []
    for index in range(BACKGROUND_TABS):
        rows = []
        for row in range(500):
            marker = (rng_seed_base + index * 7919 + row * 104729) % 997
            rows.append(f"Document {index}-{row} seed {marker}")
        html = (
            "<!doctype html><html><head><title>Ozma background "
            f"{index}</title></head><body><main>"
            + "".join(f"<p>{text}</p>" for text in rows)
            + "</main></body></html>"
        )
        pages.append({"url": f"https://site-{index}.invalid/", "html": html})
    return pages


# ---------------------------------------------------------------------------
# Decisions


def _arm_summary(arm: dict | None) -> dict | None:
    if not isinstance(arm, dict):
        return None
    if not arm.get("ok"):
        return None
    summary = arm.get("summary")
    if not isinstance(summary, dict):
        return None
    return summary


def _metric(summary: dict, *path, default=None):
    value: Any = summary
    for key in path:
        if not isinstance(value, dict) or key not in value:
            return default
        value = value[key]
    return value


def _required_measurement_problems(
    arms: list[dict],
    config: dict,
    *,
    sequence: str | None = None,
) -> list[str]:
    problems: list[str] = []
    if config.get("diagnostic") or float(config.get("arm_seconds", 0)) < MIN_FULL_ARM_SECONDS:
        problems.append("diagnostic_or_short_run")
    for arm in arms:
        summary = arm.get("summary") if isinstance(arm, dict) else None
        label = arm.get("task", {}).get("label", "arm") if isinstance(arm, dict) else "arm"
        if not isinstance(arm, dict) or not arm.get("ok") or not isinstance(summary, dict):
            problems.append(f"arm_failed:{label}")
            continue
        metrics = summary.get("metrics", {})
        energy = metrics.get("energy", {})
        if energy.get("status") != "known" or energy.get("joules") is None:
            problems.append("missing_energy")
        samples = metrics.get("samples", {})
        if (
            samples.get("sample_count", 0) <= 0
            or samples.get("missing_samples", 0) > 0
            or samples.get("gaps")
        ):
            problems.append("missing_or_gapped_samples")
        if samples.get("incomplete_samples", 0) > 0:
            problems.append("incomplete_pss_samples")
        instrumentation = summary.get("instrumentation", {})
        if _metric(instrumentation, "site_script_execution", "status") in (
            "unknown",
            None,
        ):
            problems.append("missing_site_script_instrumentation")
        if _metric(instrumentation, "renderer_residency", "status") in (
            "unknown",
            None,
        ):
            problems.append("missing_renderer_instrumentation")
        if _metric(instrumentation, "paint", "status") != "known":
            problems.append("missing_paint")
        latency = summary.get("latency", {})
        completion = latency.get("completion", {})
        channel_switch = latency.get("channel_switch", {})
        input_metrics = latency.get("input", {})
        if (completion.get("count") or 0) < MIN_COMPLETION_SAMPLES:
            problems.append("insufficient_completion_samples")
        if (channel_switch.get("count") or 0) < MIN_SWITCH_SAMPLES:
            problems.append("insufficient_switch_samples")
        if (input_metrics.get("count") or 0) < MIN_SWITCH_SAMPLES:
            problems.append("insufficient_input_samples")
        if (
            channel_switch.get("input_to_paint", {}).get("status") != "known"
            or channel_switch.get("input_to_paint", {}).get("p95_ms") is None
        ):
            problems.append("missing_paint")
        if (input_metrics.get("input_to_paint", {}).get("p95_ms")) is None:
            problems.append("missing_paint")
        b2 = summary.get("b2", {})
        if not b2.get("eligible_clean_only") or b2.get("violations"):
            problems.append("b2_eligibility_violation")
        if not b2.get("verified"):
            problems.append("b2_pressure_unverified")
        if b2.get("setup_release_required") and not b2.get("setup_release_ok"):
            problems.append("b2_warm_release_missing")
        role = arm.get("task", {}).get("arm")
        restore_count = (latency.get("restore", {}).get("count") or 0)
        if sequence == "mixed" and role == "C" and restore_count < MIN_RESTORE_SAMPLES:
            problems.append("insufficient_restore_samples")
        if role == "C" and (restore_count or 0) > 0:
            if latency.get("restore", {}).get("p95_ms") is None:
                problems.append("missing_restore_p95")
    return sorted(set(problems))


def _arm_failure_problems(arms: list[dict]) -> list[str]:
    problems = []
    for arm in arms:
        label = arm.get("task", {}).get("label", "arm") if isinstance(arm, dict) else "arm"
        if not isinstance(arm, dict) or not arm.get("ok"):
            problems.append(f"arm_failed:{label}")
            continue
        parity = arm.get("summary", {}).get("parity", {})
        if not parity.get("passed"):
            for failure in parity.get("failures", []):
                problems.append(f"parity:{label}:{failure}")
    return problems


def _no_regression_detail(
    arm_summaries: list[tuple[dict, dict]],
    *,
    completion_noise: float | None,
    input_noise: float | None,
    energy_noise: float | None,
    paint_input_key: str = "p95_ms",
) -> tuple[bool | None, dict, list[str]]:
    details = []
    regressions = []
    missing = False
    for index, (base, candidate) in enumerate(arm_summaries, start=1):
        a_comp = _metric(base, "latency", "completion", "median_ms")
        c_comp = _metric(candidate, "latency", "completion", "median_ms")
        a_input = _metric(base, "latency", "input", "p95_ms")
        c_input = _metric(candidate, "latency", "input", "p95_ms")
        a_energy = _metric(base, "metrics", "energy", "joules")
        c_energy = _metric(candidate, "metrics", "energy", "joules")
        row = {
            "block": index,
            "completion_delta_ms": (
                round(c_comp - a_comp, 3)
                if a_comp is not None and c_comp is not None
                else None
            ),
            "input_delta_ms": (
                round(c_input - a_input, 3)
                if a_input is not None and c_input is not None
                else None
            ),
            "energy_delta_j": (
                round(c_energy - a_energy, 6)
                if a_energy is not None and c_energy is not None
                else None
            ),
            "completion_noise_bound_ms": completion_noise,
            "input_noise_bound_ms": input_noise,
            "energy_noise_bound_j": energy_noise,
        }
        for label, delta, bound in (
            ("completion", row["completion_delta_ms"], completion_noise),
            ("input", row["input_delta_ms"], input_noise),
            ("energy", row["energy_delta_j"], energy_noise),
        ):
            if delta is None or bound is None:
                missing = True
                row[f"{label}_regression"] = None
            else:
                regression = delta > bound
                row[f"{label}_regression"] = regression
                if regression:
                    regressions.append(f"block{index}:{label}+{delta}>{bound}")
        details.append(row)
    if missing:
        return None, {"blocks": details, "regressions": regressions}, regressions
    return not regressions, {"blocks": details, "regressions": regressions}, regressions


def _target_checks(summary: dict) -> dict:
    cold = _metric(summary, "latency", "completion", "cold_ms")
    switch_p95 = _metric(summary, "latency", "channel_switch", "p95_ms")
    input_p95 = _metric(summary, "latency", "input", "p95_ms")
    checks = {
        "cold_task_ms_lte_2000": (
            None if cold is None else bool(cold <= 2000.0)
        ),
        "channel_switch_p95_ms_lte_100": (
            None if switch_p95 is None else bool(switch_p95 <= 100.0)
        ),
        "input_p95_ms_lte_100": (
            None if input_p95 is None else bool(input_p95 <= 100.0)
        ),
    }
    unknown = [k for k, v in checks.items() if v is None]
    failed = [k for k, v in checks.items() if v is False]
    return {
        "checks": checks,
        "unknown": unknown,
        "failed": failed,
        "met": (not failed and not unknown) if (failed or unknown) else True,
    }


def _range_summary(values: list[float] | None) -> dict | None:
    if values is None:
        return None
    clean = [float(v) for v in values if v is not None]
    if not clean:
        return {"min": None, "max": None, "range": None, "values": []}
    return {
        "min": round(min(clean), 6),
        "max": round(max(clean), 6),
        "range": round(max(clean) - min(clean), 6),
        "values": [round(v, 6) for v in clean],
    }


def evaluate_scenario(
    scenario_key: str,
    arms: dict,
    config: dict,
) -> dict:
    implementation, sequence, lifecycle = scenario_key.split(":")
    aa_pairs: list[list[dict]] = arms.get("aa", [])
    abc_blocks: list[dict[str, dict]] = arms.get("abc", [])
    all_arms: list[dict] = []
    completeness_reasons: list[str] = []
    if len(aa_pairs) != NOISE_PAIRS:
        completeness_reasons.append(
            f"expected {NOISE_PAIRS} AA pairs, have {len(aa_pairs)}"
        )
    for pair in aa_pairs:
        if len(pair) != 2:
            completeness_reasons.append("AA pair does not have two arms")
        all_arms.extend(pair)
    if len(abc_blocks) != ABC_BLOCKS:
        completeness_reasons.append(
            f"expected {ABC_BLOCKS} ABC blocks, have {len(abc_blocks)}"
        )
    for block in abc_blocks:
        for role in ARM_ROLES:
            if role not in block:
                completeness_reasons.append(f"ABC block missing arm {role}")
            else:
                all_arms.append(block[role])
    arm_failures = _arm_failure_problems(all_arms)
    measurement_problems = _required_measurement_problems(
        all_arms, config, sequence=sequence
    )

    def extract_pss(arm):
        s = _arm_summary(arm)
        return _metric(s, "metrics", "integrated_pss_mib_seconds") if s else None

    def extract_switch(arm):
        s = _arm_summary(arm)
        return _metric(s, "latency", "channel_switch", "p95_ms") if s else None

    def extract_completion(arm):
        s = _arm_summary(arm)
        return _metric(s, "latency", "completion", "median_ms") if s else None

    def extract_input(arm):
        s = _arm_summary(arm)
        return _metric(s, "latency", "input", "p95_ms") if s else None

    def extract_energy(arm):
        s = _arm_summary(arm)
        if not s:
            return None
        energy = _metric(s, "metrics", "energy", default={})
        return energy.get("joules") if energy.get("status") == "known" else None

    def aa_noise(extractor):
        values = []
        for pair in aa_pairs:
            if len(pair) != 2:
                return None
            first = extractor(pair[0])
            second = extractor(pair[1])
            if first is None or second is None:
                return None
            values.append(abs(float(second) - float(first)))
        return values

    aa_pss = aa_noise(extract_pss)
    aa_switch = aa_noise(extract_switch)
    aa_completion = aa_noise(extract_completion)
    aa_input = aa_noise(extract_input)
    aa_energy = aa_noise(extract_energy)
    noise_pss_bound = max(aa_pss) if aa_pss else None
    noise_switch_bound = max(aa_switch) if aa_switch else None
    noise_completion_bound = max(aa_completion) if aa_completion else None
    noise_input_bound = max(aa_input) if aa_input else None
    noise_energy_bound = max(aa_energy) if aa_energy else None

    blocker_reasons = []
    if completeness_reasons:
        blocker_reasons.extend(completeness_reasons)
    if measurement_problems:
        blocker_reasons.extend(measurement_problems)
    for name, values in (
        ("aa_pss_noise", aa_pss),
        ("aa_switch_noise", aa_switch),
        ("aa_completion_noise", aa_completion),
        ("aa_input_noise", aa_input),
        ("aa_energy_noise", aa_energy),
    ):
        if values is None:
            blocker_reasons.append(f"missing_{name}")
    blocker_reasons = sorted(set(blocker_reasons))

    blocks_out = []
    paired_by_role: dict[str, list[dict]] = {role: [] for role in ("B", "C")}
    for index, block in enumerate(abc_blocks, start=1):
        base = block.get("A")
        base_summary = _arm_summary(base)
        row = {"block": index, "order": None, "A": {}, "B": {}, "C": {}}
        if isinstance(base, dict):
            row["order"] = base.get("task", {}).get("order")
        for role in ARM_ROLES:
            arm = block.get(role)
            summary = _arm_summary(arm)
            row[role] = {
                "label": arm.get("task", {}).get("label") if isinstance(arm, dict) else None,
                "integrated_pss_mib_seconds": extract_pss(arm),
                "channel_switch_p95_ms": extract_switch(arm),
                "completion_median_ms": extract_completion(arm),
                "input_p95_ms": extract_input(arm),
                "energy_j": extract_energy(arm),
                "paint_status": _metric(summary, "instrumentation", "paint", "status")
                if summary
                else None,
            }
        for role in ("B", "C"):
            arm = block.get(role)
            if base_summary is None or _arm_summary(arm) is None:
                paired = {
                    "block": index,
                    "memory_saved_mib_seconds": None,
                    "memory_exceeds_noise": None,
                    "switch_reduction_ms": None,
                    "speed_exceeds_noise": None,
                }
            else:
                pss_saved = (
                    float(extract_pss(base)) - float(extract_pss(arm))
                    if extract_pss(base) is not None and extract_pss(arm) is not None
                    else None
                )
                switch_red = (
                    float(extract_switch(base)) - float(extract_switch(arm))
                    if extract_switch(base) is not None
                    and extract_switch(arm) is not None
                    else None
                )
                paired = {
                    "block": index,
                    "memory_saved_mib_seconds": round(pss_saved, 3)
                    if pss_saved is not None
                    else None,
                    "memory_exceeds_noise": (
                        None
                        if pss_saved is None or noise_pss_bound is None
                        else bool(pss_saved > noise_pss_bound)
                    ),
                    "switch_reduction_ms": round(switch_red, 3)
                    if switch_red is not None
                    else None,
                    "speed_exceeds_noise": (
                        None
                        if switch_red is None or noise_switch_bound is None
                        else bool(switch_red > noise_switch_bound)
                    ),
                }
            paired_by_role[role].append(paired)

    def evaluate_claim(role: str, kind: str) -> dict:
        reason_list: list[str] = []
        if arm_failures:
            return {
                "status": "not_supported",
                "reasons": sorted(set(["parity_or_arm_failure"] + arm_failures[:10])),
            }
        if blocker_reasons:
            return {
                "status": "inconclusive",
                "reasons": blocker_reasons,
            }
        noise_bound = noise_pss_bound if kind == "memory" else noise_switch_bound
        if noise_bound is None:
            return {"status": "inconclusive", "reasons": [f"missing_aa_{kind}_noise"]}
        if len(paired_by_role[role]) != ABC_BLOCKS:
            return {"status": "inconclusive", "reasons": ["missing_abc_blocks"]}
        if kind == "memory":
            values = [
                p["memory_exceeds_noise"] for p in paired_by_role[role]
            ]
            metric_values = [
                p["memory_saved_mib_seconds"] for p in paired_by_role[role]
            ]
        else:
            values = [p["speed_exceeds_noise"] for p in paired_by_role[role]]
            metric_values = [
                p["switch_reduction_ms"] for p in paired_by_role[role]
            ]
        if any(v is None for v in values) or any(v is None for v in metric_values):
            return {
                "status": "inconclusive",
                "reasons": [f"missing_{kind}_block_measurement"],
            }
        count = sum(1 for v in values if v)
        # No-regression is evaluated separately below and folded in here.
        claim = {
            "role": role,
            "metric": kind,
            "blocks_exceeding_noise": count,
            "required_blocks": 5,
            "of_blocks": len(values),
            "noise_bound": noise_bound,
            "paired_differences": [
                {
                    "block": p["block"],
                    "saved_mib_seconds"
                    if kind == "memory"
                    else "reduction_ms": (
                        p["memory_saved_mib_seconds"]
                        if kind == "memory"
                        else p["switch_reduction_ms"]
                    ),
                    "exceeds_noise": (
                        p["memory_exceeds_noise"]
                        if kind == "memory"
                        else p["speed_exceeds_noise"]
                    ),
                }
                for p in paired_by_role[role]
            ],
        }
        if count < 5:
            return {
                "status": "not_supported",
                "reasons": ["fewer_than_5_of_6_blocks_exceeding_noise"],
                **claim,
            }
        return {"status": "checking", "reasons": [], **claim}

    # No regression per role, using all six ABC blocks.
    no_regression: dict[str, dict] = {}
    role_summaries: dict[str, list[tuple[dict, dict]]] = {"B": [], "C": []}
    for block in abc_blocks:
        if all(role in block for role in ARM_ROLES):
            a_sum = _arm_summary(block["A"])
            for role in ("B", "C"):
                b_sum = _arm_summary(block[role])
                if a_sum is not None and b_sum is not None:
                    role_summaries[role].append((a_sum, b_sum))
    for role in ("B", "C"):
        ok, details, regressions = _no_regression_detail(
            role_summaries[role],
            completion_noise=noise_completion_bound,
            input_noise=noise_input_bound,
            energy_noise=noise_energy_bound,
        )
        no_regression[role] = {
            "ok": ok,
            "regressions": regressions,
            **details,
        }

    targets: dict[str, dict] = {}
    for role in ("B", "C"):
        summaries = [
            _arm_summary(block.get(role))
            for block in abc_blocks
            if isinstance(block.get(role), dict)
        ]
        if not summaries or any(s is None for s in summaries):
            targets[role] = {
                "met": None,
                "failed": [],
                "unknown": ["missing_arm_summary"],
            }
            continue
        checks = [_target_checks(s) for s in summaries]
        failed = sorted({k for c in checks for k in c["failed"]})
        unknown = sorted({k for c in checks for k in c["unknown"]})
        targets[role] = {
            "met": (not failed and not unknown) if (failed or unknown) else True,
            "failed": failed,
            "unknown": unknown,
        }

    claims: dict[str, dict] = {}
    for role in ("B", "C"):
        claims[role] = {}
        for kind in ("speed", "memory"):
            claim = evaluate_claim(role, kind)
            if claim.get("status") == "checking":
                # Fold no-regression and target checks in.
                if no_regression[role].get("ok") is None:
                    claim["status"] = "inconclusive"
                    claim["reasons"] = sorted(
                        set(claim.get("reasons", []) + ["missing_no_regression_metric"])
                    )
                elif not no_regression[role]["ok"]:
                    claim["status"] = "not_supported"
                    claim["reasons"] = sorted(
                        set(
                            claim.get("reasons", [])
                            + [
                                "regression_beyond_aa_noise:"
                                + ",".join(no_regression[role]["regressions"])
                            ]
                        )
                    )
                elif targets[role].get("met") is False:
                    claim["status"] = "not_supported"
                    claim["reasons"] = sorted(
                        set(
                            claim.get("reasons", [])
                            + [
                                "parent_responsiveness_target_failed:"
                                + ",".join(targets[role]["failed"])
                            ]
                        )
                    )
                elif targets[role].get("met") is None:
                    claim["status"] = "inconclusive"
                    claim["reasons"] = sorted(
                        set(
                            claim.get("reasons", [])
                            + ["parent_target_unknown"]
                        )
                    )
                else:
                    claim["status"] = "supported"
                    claim["reasons"] = []
            claim["claim_supported"] = claim.get("status") == "supported"
            claims[role][kind] = claim

    # C loses after handoff for the mixed sequence.
    stop_adapter_expansion = False
    loses_details = []
    if sequence == "mixed":
        for paired in paired_by_role["C"]:
            memory_lost = paired["memory_saved_mib_seconds"] is not None and (
                paired["memory_saved_mib_seconds"] < 0
                or (
                    noise_pss_bound is not None
                    and paired["memory_saved_mib_seconds"] <= -noise_pss_bound
                )
            )
            speed_lost = paired["switch_reduction_ms"] is not None and (
                paired["switch_reduction_ms"] < 0
                or (
                    noise_switch_bound is not None
                    and paired["switch_reduction_ms"] <= -noise_switch_bound
                )
            )
            if memory_lost or speed_lost:
                stop_adapter_expansion = True
                loses_details.append(
                    {
                        "block": paired["block"],
                        "memory_lost": memory_lost,
                        "speed_lost": speed_lost,
                    }
                )
        if (
            no_regression.get("C", {}).get("ok") is False
            and any("completion" in r or "energy" in r for r in no_regression["C"].get("regressions", []))
        ):
            stop_adapter_expansion = True

    parity = {
        "passed": not arm_failures,
        "failures": arm_failures,
    }
    coverage = {
        "attempts": sum(
            _metric(_arm_summary(a), "coverage", "attempts", default=0) or 0
            for a in all_arms
        ),
        "completed_attempts": sum(
            _metric(_arm_summary(a), "coverage", "completed_attempts", default=0) or 0
            for a in all_arms
        ),
        "failed_attempts": sum(
            _metric(_arm_summary(a), "coverage", "failed_attempts", default=0) or 0
            for a in all_arms
        ),
        "handoffs": sum(
            _metric(_arm_summary(a), "coverage", "handoffs", default=0) or 0
            for a in all_arms
        ),
        "completed_l3_tasks": sum(
            _metric(_arm_summary(a), "coverage", "completed_l3_tasks", default=0) or 0
            for a in all_arms
        ),
        "completed_l0_tasks": sum(
            _metric(_arm_summary(a), "coverage", "completed_l0_tasks", default=0) or 0
            for a in all_arms
        ),
        "unsupported_handoff_tasks": sum(
            _metric(_arm_summary(a), "coverage", "unsupported_handoff_tasks", default=0)
            or 0
            for a in all_arms
        ),
        "time_at_l0_seconds": round(
            sum(
                _metric(_arm_summary(a), "coverage", "time_at_l0_seconds", default=0)
                or 0
                for a in all_arms
            ),
            3,
        ),
        "failure_reasons": sorted(
            {
                reason
                for a in all_arms
                if isinstance(_arm_summary(a), dict)
                for reason in _metric(
                    _arm_summary(a), "coverage", "failure_reasons", default=[]
                )
                or []
            }
        ),
    }
    fail_closed = bool(
        blocker_reasons
        or arm_failures
        or any(
            claims[role][kind].get("status") == "inconclusive"
            for role in ("B", "C")
            for kind in ("speed", "memory")
        )
    )
    return {
        "scenario": scenario_key,
        "implementation": implementation,
        "sequence": sequence,
        "lifecycle": lifecycle,
        "diagnostic": bool(config.get("diagnostic")),
        "arm_seconds": float(config.get("arm_seconds", 0.0)),
        "parity": parity,
        "fail_closed": fail_closed,
        "reasons": blocker_reasons,
        "measurements_known": {
            "energy": "ok" if "missing_energy" not in blocker_reasons else "missing",
            "paint": "ok" if "missing_paint" not in blocker_reasons else "missing",
            "samples": (
                "ok"
                if not any("sample" in r for r in blocker_reasons)
                else "missing_or_insufficient"
            ),
            "instrumentation": (
                "ok"
                if not any("instrumentation" in r for r in blocker_reasons)
                else "missing"
            ),
        },
        "aa_noise": {
            "pairs": NOISE_PAIRS,
            "pss_abs_delta_integrated_mib_seconds": aa_pss,
            "pss_bound_mib_seconds": noise_pss_bound,
            "pss_range": _range_summary(aa_pss),
            "switch_abs_delta_p95_ms": aa_switch,
            "switch_bound_ms": noise_switch_bound,
            "switch_range": _range_summary(aa_switch),
            "completion_abs_delta_median_ms": aa_completion,
            "completion_bound_ms": noise_completion_bound,
            "completion_range": _range_summary(aa_completion),
            "input_abs_delta_p95_ms": aa_input,
            "input_bound_ms": noise_input_bound,
            "input_range": _range_summary(aa_input),
            "energy_abs_delta_j": aa_energy,
            "energy_bound_j": noise_energy_bound,
            "energy_range": _range_summary(aa_energy),
        },
        "blocks": blocks_out,
        "no_regression": no_regression,
        "targets": targets,
        "claims": {
            "speed": {"B": claims["B"]["speed"], "C": claims["C"]["speed"]},
            "memory": {"B": claims["B"]["memory"], "C": claims["C"]["memory"]},
        },
        "stop_adapter_expansion": stop_adapter_expansion,
        "loses_after_handoff": loses_details,
        "coverage": coverage,
        "blockers": blocker_reasons,
    }


def evaluate_implementation(
    implementation: str,
    scenario_decisions: dict[str, dict],
    *,
    config: dict,
) -> dict:
    required = [
        f"{implementation}:{seq}:{life}" for seq in SEQUENCES for life in LIFECYCLES
    ]
    present = [key for key in required if key in scenario_decisions]
    missing = [key for key in required if key not in scenario_decisions]
    partial = bool(missing)

    def aggregate(path: tuple[str, ...]) -> dict:
        entries = {}
        for key in required:
            if key not in scenario_decisions:
                entries[key] = {"status": "inconclusive", "reasons": ["missing_scenario"]}
                continue
            value = scenario_decisions[key]
            for part in path:
                value = value[part]
            entries[key] = value
        statuses = [entry["status"] for entry in entries.values()]
        if any(status == "not_supported" for status in statuses):
            status = "not_supported"
        elif all(status == "supported" for status in statuses) and not partial:
            status = "supported"
        else:
            status = "inconclusive"
        reasons = sorted(
            {
                reason
                for entry in entries.values()
                for reason in entry.get("reasons", [])
                if reason
            }
        )
        if partial:
            reasons = sorted(set(reasons + ["missing_scenarios"]))
        return {
            "status": status,
            "claim_supported": status == "supported",
            "scenarios": entries,
            "reasons": reasons,
        }

    stop = any(
        decision.get("stop_adapter_expansion")
        for decision in scenario_decisions.values()
        if decision.get("implementation") == implementation
    )
    speed_b = aggregate(("claims", "speed", "B"))
    speed_c = aggregate(("claims", "speed", "C"))
    memory_b = aggregate(("claims", "memory", "B"))
    memory_c = aggregate(("claims", "memory", "C"))
    decisions = {
        "implementation": implementation,
        "partial": partial,
        "missing_scenarios": missing,
        "scenarios": {
            key: {
                "speed": scenario_decisions[key]["claims"]["speed"],
                "memory": scenario_decisions[key]["claims"]["memory"],
                "no_regression": scenario_decisions[key]["no_regression"],
                "targets": scenario_decisions[key]["targets"],
                "fail_closed": scenario_decisions[key]["fail_closed"],
                "stop_adapter_expansion": scenario_decisions[key][
                    "stop_adapter_expansion"
                ],
                "coverage": scenario_decisions[key]["coverage"],
            }
            for key in required
            if key in scenario_decisions
        },
        "speed": {
            "B": speed_b,
            "C": speed_c,
            "report_only_B_helps_latency": (
                speed_b["status"] == "supported" and speed_c["status"] != "supported"
            ),
        },
        "memory": {"B": memory_b, "C": memory_c},
        "stop_adapter_expansion": stop,
        "fail_closed": any(
            decision.get("fail_closed")
            for decision in scenario_decisions.values()
            if decision.get("implementation") == implementation
        ),
    }
    return decisions


# ---------------------------------------------------------------------------
# Checkpoint persistence and suite execution


def arm_checkpoint_path(out_dir: Path, task: ArmTask) -> Path:
    block_dir = out_dir / "arms" / task.scenario_slug
    suffix = f"slot{task.slot + 1}-{task.arm}"
    return block_dir / f"{task.block_name}-{suffix}.json"


def load_checkpoint(path: Path, config_digest: str, task: ArmTask) -> dict | None:
    if not path.is_file():
        return None
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except Exception:
        return None
    if data.get("schema") != "ozma.w6.matched.arm.v1":
        return None
    if data.get("config_digest") != config_digest:
        return None
    if data.get("task", {}).get("label") != task.label:
        return None
    return data


def resolve_config(args) -> dict:
    diagnostic = bool(args.diagnostic)
    arm_seconds = args.arm_seconds
    if args.duration_hours is not None:
        arm_seconds = float(args.duration_hours) * 3600.0
    if arm_seconds is None:
        arm_seconds = DIAGNOSTIC_ARM_SECONDS if diagnostic else FULL_ARM_SECONDS
    task_interval = args.task_interval
    if task_interval is None:
        task_interval = DIAGNOSTIC_TASK_INTERVAL if diagnostic else FULL_TASK_INTERVAL
    sample_interval = args.sample_interval
    if sample_interval is None:
        sample_interval = SAMPLE_INTERVAL
    switches = args.switches_per_task
    if switches is None:
        switches = 2 if diagnostic else 5
    pressure_sequence = args.pressure_sequence
    if args.no_pressure or args.smoke_a:
        pressure_sequence = "none"
    pressure_hold = args.pressure_hold_seconds
    pressure_every = args.pressure_every_seconds
    executable = Path(
        args.executable
        or os.environ.get("W6_CHROMIUM")
        or str(DEFAULT_CHROMIUM)
    ).expanduser()
    view_binary = Path(
        args.view_binary
        or os.environ.get("W6_VIEW_BINARY")
        or str(DEFAULT_VIEW)
    ).expanduser()
    config = {
        "executable": str(executable),
        "view_binary": str(view_binary),
        "arm_seconds": float(arm_seconds),
        "task_interval": float(task_interval),
        "sample_interval": float(sample_interval),
        "switches_per_task": int(switches),
        "diagnostic": diagnostic,
        "profile_seed": int(args.profile_seed),
        "viewport": dict(VIEWPORT),
        "background_tabs": BACKGROUND_TABS,
        "pressure_sequence": pressure_sequence,
        "pressure_at_ratio": float(args.pressure_at_ratio),
        "pressure_hold_seconds": pressure_hold,
        "pressure_every_seconds": pressure_every,
        "view_timeout": float(args.view_timeout),
        "view_startup_grace": float(args.view_startup_grace),
        "full_arm_seconds": FULL_ARM_SECONDS,
        "dataset": "unmodified ../../fixture.py + ../../index.html",
        "oracle": "unmodified verify.EXPECTED / verify.PATHS",
        "network_schedule": (
            "fixture loopback API: open a, older a, events a after 0, switch b, "
            "cached return a; 7 fixed synthetic background tabs intercepted "
            "off-origin; no external network"
        ),
        "backgrounds": background_pages({"profile_seed": int(args.profile_seed)}),
    }
    config["backgrounds_digest"] = canonical_digest(config["backgrounds"])
    config["build"] = build_metadata(config)
    config["_digest"] = config_digest(config)
    return config


def build_metadata(config: dict) -> dict:
    uname = platform.uname()
    cpu_model = None
    cpu_text = _read_text("/proc/cpuinfo") or ""
    for line in cpu_text.splitlines():
        if line.lower().startswith("model name"):
            cpu_model = line.split(":", 1)[1].strip()
            break
    browser_path = Path(config["executable"])
    view_path = Path(config["view_binary"])
    try:
        import playwright as playwright_module
        import importlib.metadata

        try:
            playwright_version = importlib.metadata.version("playwright")
        except Exception:
            playwright_version = getattr(playwright_module, "__version__", None)
    except Exception:
        playwright_version = None
    return {
        "created_at": utc_now(),
        "platform": platform.platform(),
        "system": uname.system,
        "release": uname.release,
        "version": uname.version,
        "machine": uname.machine,
        "python": sys.version,
        "python_executable": sys.executable,
        "playwright": playwright_version,
        "psutil": psutil.__version__,
        "cpu_model": cpu_model,
        "host_memory_mib": psutil.virtual_memory().total // (1024 * 1024),
        "chromium": {
            "path": str(browser_path),
            "exists": browser_path.is_file(),
            "size_bytes": browser_path.stat().st_size if browser_path.is_file() else None,
            "sha256": sha256_file(browser_path) if browser_path.is_file() else None,
            "version_expected": "159.0.8154.6 (chromium-1255)",
        },
        "view": {
            "path": str(view_path),
            "exists": view_path.is_file(),
            "size_bytes": view_path.stat().st_size if view_path.is_file() else None,
            "sha256": sha256_file(view_path) if view_path.is_file() else None,
        },
        "fixture": {
            "path": str(PILOT_DIR / "fixture.py"),
            "sha256": sha256_file(PILOT_DIR / "fixture.py"),
        },
        "index": {
            "path": str(PILOT_DIR / "index.html"),
            "sha256": sha256_file(PILOT_DIR / "index.html"),
        },
        "verify": {
            "path": str(PILOT_DIR / "verify.py"),
            "sha256": sha256_file(PILOT_DIR / "verify.py"),
        },
        "display": "private Xvfb, headed Chromium",
        "xvfb": shutil.which("Xvfb"),
    }


def collect_arms_into_scenarios(tasks: list[ArmTask], results: dict[str, dict]) -> dict:
    scenarios: dict[str, dict] = {}
    for task in tasks:
        result = results.get(task.key)
        if result is None:
            continue
        scenario = scenarios.setdefault(task.scenario, {"aa": {}, "abc": {}})
        if task.block_kind == "aa":
            block = scenario["aa"].setdefault(task.block_index, [None, None])
            block[task.slot] = result
        elif task.block_kind == "abc":
            block = scenario["abc"].setdefault(task.block_index, {})
            block[task.arm] = result
    normalized = {}
    for scenario, blocks in scenarios.items():
        aa = [
            pair
            for _, pair in sorted(blocks["aa"].items())
            if all(arm is not None for arm in pair)
        ]
        abc = [
            block
            for _, block in sorted(blocks["abc"].items())
            if all(role in block for role in ARM_ROLES)
        ]
        normalized[scenario] = {"aa": aa, "abc": abc}
    return normalized


def run_suite(
    config: dict,
    tasks: list[ArmTask],
    *,
    out_dir: Path,
    resume: bool = False,
    display: XvfbDisplay | None = None,
) -> dict:
    config = copy.deepcopy(config)
    config["_digest"] = config_digest(config)
    build_meta = config.get("build") or build_metadata(config)
    own_display = display is None
    if own_display:
        display = XvfbDisplay()
        display_value = display.start()
    else:
        display_value = display.display
    old_display = os.environ.get("DISPLAY")
    os.environ["DISPLAY"] = display_value or ""
    results: dict[str, dict] = {}
    run_failures: list[str] = []
    try:
        for index, task in enumerate(tasks, start=1):
            path = arm_checkpoint_path(out_dir, task)
            loaded = load_checkpoint(path, config["_digest"], task) if resume else None
            if loaded is not None:
                result = loaded
            else:
                print(
                    f"[{index}/{len(tasks)}] arm {task.scenario} {task.label} "
                    f"arm_seconds={config['arm_seconds']}",
                    file=sys.stderr,
                    flush=True,
                )
                runtime = ArmRuntime(task, config, build_meta, out_dir)
                result = runtime.run()
                atomic_write_json(path, result)
            results[task.key] = result
            if not result.get("ok"):
                run_failures.append(
                    f"{task.scenario}:{task.label}: {result.get('failures', [])}"
                )
                if task.block_kind == "smoke":
                    break
    finally:
        if own_display and display is not None:
            display.stop()
        if old_display is None:
            os.environ.pop("DISPLAY", None)
        else:
            os.environ["DISPLAY"] = old_display

    scenarios_for_tasks: dict[str, list[ArmTask]] = {}
    for task in tasks:
        if task.block_kind in ("aa", "abc"):
            scenarios_for_tasks.setdefault(task.scenario, []).append(task)
    scenario_arms = collect_arms_into_scenarios(tasks, results)
    scenario_decisions: dict[str, dict] = {}
    if all(task.block_kind != "smoke" for task in tasks) and scenario_arms:
        for scenario_key, arms in sorted(scenario_arms.items()):
            scenario_decisions[scenario_key] = evaluate_scenario(
                scenario_key, arms, config
            )
    implementations = {}
    for implementation in IMPLEMENTATIONS:
        relevant = {
            key: decision
            for key, decision in scenario_decisions.items()
            if key.startswith(implementation + ":")
        }
        if relevant:
            implementations[implementation] = evaluate_implementation(
                implementation, relevant, config=config
            )
    arm_summaries = []
    for task in tasks:
        result = results.get(task.key)
        if result is None:
            arm_summaries.append(
                {
                    "task": task.as_dict(),
                    "ok": False,
                    "checkpoint": str(arm_checkpoint_path(out_dir, task)),
                    "failures": ["arm not executed"],
                }
            )
        else:
            arm_summaries.append(
                {
                    "task": task.as_dict(),
                    "ok": result.get("ok"),
                    "checkpoint": str(arm_checkpoint_path(out_dir, task)),
                    "summary": result.get("summary"),
                    "failures": result.get("failures"),
                }
            )
    suite = {
        "schema": "ozma.w6.matched.run.v1",
        "sanitized": True,
        "generated_at": utc_now(),
        "config_digest": config["_digest"],
        "diagnostic": bool(config["diagnostic"]),
        "arm_seconds": config["arm_seconds"],
        "full_arm_seconds": FULL_ARM_SECONDS,
        "tasks": len(tasks),
        "arms": arm_summaries,
        "decisions": {
            "scenarios": scenario_decisions,
            "implementations": implementations,
        },
        "run_failures": run_failures,
    }
    atomic_write_json(out_dir / "summary.json", suite)
    return suite


def run_smoke_a(
    config: dict,
    *,
    out_dir: Path,
    task: ArmTask | None = None,
) -> dict:
    task = task or smoke_task()
    display = XvfbDisplay()
    old_display = os.environ.get("DISPLAY")
    os.environ["DISPLAY"] = display.start()
    try:
        runtime = ArmRuntime(task, config, config.get("build") or build_metadata(config), out_dir)
        result = runtime.run()
        atomic_write_json(out_dir / "smoke-a.json", result)
        return result
    finally:
        display.stop()
        if old_display is None:
            os.environ.pop("DISPLAY", None)
        else:
            os.environ["DISPLAY"] = old_display


# ---------------------------------------------------------------------------
# CLI


def parse_csv(value: str | None, cast=str) -> tuple:
    if not value:
        return ()
    return tuple(cast(part.strip()) for part in value.split(",") if part.strip())


def build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description=__doc__,
        formatter_class=argparse.ArgumentDefaultsHelpFormatter,
    )
    parser.add_argument(
        "--executable",
        help="Chromium executable path (default: W6_CHROMIUM env or configured chromium-1255)",
    )
    parser.add_argument(
        "--view-binary",
        help="w6-view executable (default: sibling ../view/target/release/w6-view)",
    )
    parser.add_argument("--out", type=Path, default=HERE / "results" / "run")
    parser.add_argument("--diagnostic", action="store_true")
    parser.add_argument("--arm-seconds", type=float, default=None)
    parser.add_argument("--duration-hours", type=float, default=None)
    parser.add_argument("--task-interval", type=float, default=None)
    parser.add_argument("--sample-interval", type=float, default=None)
    parser.add_argument("--switches-per-task", type=int, default=None)
    parser.add_argument("--profile-seed", type=int, default=1)
    parser.add_argument(
        "--pressure-sequence",
        choices=("none", "midpoint", "periodic"),
        default="midpoint",
    )
    parser.add_argument("--no-pressure", action="store_true")
    parser.add_argument("--pressure-at-ratio", type=float, default=0.5)
    parser.add_argument("--pressure-hold-seconds", type=float, default=None)
    parser.add_argument("--pressure-every-seconds", type=float, default=None)
    parser.add_argument("--view-timeout", type=float, default=8.0)
    parser.add_argument("--view-startup-grace", type=float, default=0.15)
    parser.add_argument("--resume", action="store_true")
    parser.add_argument("--smoke-a", action="store_true")
    parser.add_argument("--scenario", action="append", default=[])
    parser.add_argument(
        "--implementation",
        choices=(*IMPLEMENTATIONS, "both"),
        default="both",
    )
    parser.add_argument(
        "--sequence",
        choices=(*SEQUENCES, "both"),
        default="both",
    )
    parser.add_argument(
        "--lifecycle",
        choices=(*LIFECYCLES, "both"),
        default="both",
    )
    parser.add_argument(
        "--block-kind",
        choices=("aa", "abc", "both"),
        default="both",
    )
    parser.add_argument("--block-index", default=None)
    parser.add_argument("--arm", default="A,B,C")
    parser.add_argument("--max-arms", type=int, default=None)
    return parser


def validate_config(config: dict) -> None:
    if not math.isfinite(config["arm_seconds"]) or config["arm_seconds"] <= 0:
        raise SystemExit("--arm-seconds/--duration-hours must be positive")
    if config["task_interval"] <= 0 or config["sample_interval"] <= 0:
        raise SystemExit("--task-interval and --sample-interval must be positive")
    if config["switches_per_task"] < 0:
        raise SystemExit("--switches-per-task must be non-negative")
    if config["pressure_at_ratio"] <= 0 or config["pressure_at_ratio"] >= 1:
        raise SystemExit("--pressure-at-ratio must be between 0 and 1")
    if config["arm_seconds"] < config["sample_interval"] * 2 and not config["diagnostic"]:
        raise SystemExit("full arm must cover at least two samples")


def main(argv: list[str] | None = None) -> int:
    parser = build_arg_parser()
    args = parser.parse_args(argv)
    config = resolve_config(args)
    validate_config(config)
    out_dir = Path(args.out).expanduser()
    if args.smoke_a:
        if config["pressure_sequence"] != "none" and not args.no_pressure:
            # Smoke is intentionally a short A-only preflight; make pressure
            # deterministic and short if the caller leaves the default.
            config["pressure_sequence"] = "none"
        result = run_smoke_a(config, out_dir=out_dir)
        print(
            json.dumps(
                sanitize_value(
                    {
                        "smoke": "A",
                        "ok": result.get("ok"),
                        "output": str(out_dir / "smoke-a.json"),
                        "summary": result.get("summary", {}).get("metrics"),
                        "parity": result.get("summary", {}).get("parity"),
                        "failures": result.get("failures"),
                    }
                ),
                indent=2,
                sort_keys=True,
            )
        )
        return 0 if result.get("ok") else 1

    scenario_values = []
    for value in args.scenario:
        scenario_values.extend(part.strip() for part in value.split(",") if part.strip())
    block_indices = parse_csv(args.block_index, int) or (1, 2, 3, 4, 5, 6)
    if any(index < 1 or index > 6 for index in block_indices):
        parser.error("--block-index values must be 1..6")
    arms = parse_csv(args.arm)
    for arm in arms:
        if arm not in ARM_ROLES:
            parser.error(f"invalid --arm value {arm!r}")
    block_kinds = (
        ("aa", "abc")
        if args.block_kind == "both"
        else (args.block_kind,)
    )
    flt = ScheduleFilter(
        scenarios=tuple(scenario_values),
        implementations=IMPLEMENTATIONS
        if args.implementation == "both"
        else (args.implementation,),
        sequences=SEQUENCES if args.sequence == "both" else (args.sequence,),
        lifecycles=LIFECYCLES if args.lifecycle == "both" else (args.lifecycle,),
        block_kinds=block_kinds,
        block_indices=tuple(block_indices),
        arms=tuple(arms),
        max_arms=args.max_arms,
    )
    try:
        tasks = build_schedule(flt)
    except ValueError as exc:
        parser.error(str(exc))
    if not tasks:
        parser.error("schedule filter selected no arms")
    suite = run_suite(
        config,
        tasks,
        out_dir=out_dir,
        resume=bool(args.resume),
    )
    atomic_write_json(out_dir / "config.json", {k: v for k, v in config.items() if k != "backgrounds"})
    print(
        json.dumps(
            sanitize_value(
                {
                    "tasks": len(tasks),
                    "summary": str(out_dir / "summary.json"),
                    "diagnostic": config["diagnostic"],
                    "arm_seconds": config["arm_seconds"],
                    "run_failures": suite.get("run_failures"),
                    "decisions": {
                        key: {
                            "speed": {
                                role: value.get("status")
                                for role, value in data.get("speed", {}).items()
                                if role in ("B", "C")
                            },
                            "memory": {
                                role: value.get("status")
                                for role, value in data.get("memory", {}).items()
                            },
                            "stop_adapter_expansion": data.get(
                                "stop_adapter_expansion"
                            ),
                        }
                        for key, data in suite.get("decisions", {})
                        .get("implementations", {})
                        .items()
                    },
                }
            ),
            indent=2,
            sort_keys=True,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
