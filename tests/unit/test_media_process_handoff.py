# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Bounded two-process handoff checks for the shared SQLite playback registry.

This suite exercises only the Python ``SqlitePlaybackOwnerRegistry`` over a
private temporary SQLite database on the local host.  It makes no network,
provider, media-byte, hardware, or production-path calls.  The handoff
evidence is player/playback-owner fencing only: it does not qualify a
production storage lease, a Rust media worker handoff, or Rust owner rollback.
"""

from __future__ import annotations

import json
import os
from pathlib import Path
import shutil
import signal
import sqlite3
import stat
import subprocess
import sys
import tempfile
import time

import pytest

from controller.media_playback_sqlite import SqlitePlaybackOwnerRegistry

pytestmark = pytest.mark.unit

REPO_ROOT = Path(__file__).resolve().parents[2]
SCOPE = "viewer:user-1"
USER_ID = "user-1"
OFFER_ID = "offer:process-handoff"
OWNER_ID = "owner:living-room"
TTL_SECONDS = 60.0
MAX_WAIT_SECONDS = 10.0


WORKER_SOURCE = r'''
import json
import os
from pathlib import Path
import sys
import time

from controller.media_playback_sqlite import SqlitePlaybackOwnerRegistry


def _write_result(path_text, payload):
    path = Path(path_text)
    temporary = path.with_name(f".{path.name}.{os.getpid()}.tmp")
    fd = os.open(
        temporary,
        os.O_WRONLY | os.O_CREAT | os.O_EXCL,
        0o600,
    )
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            json.dump(payload, handle, sort_keys=True)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(temporary, path)
    finally:
        try:
            os.unlink(temporary)
        except FileNotFoundError:
            pass


def _touch_private(path):
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    os.close(fd)


payload = json.loads(sys.stdin.read())
result_path = payload.get("result")
try:
    clock_file = payload.get("clock_file")
    clock = None
    if clock_file:
        clock_path = Path(clock_file)
        clock = lambda: float(clock_path.read_text(encoding="ascii").strip())
    registry = SqlitePlaybackOwnerRegistry(
        Path(payload["db"]),
        ttl_seconds=float(payload.get("ttl_seconds", 60.0)),
        clock=clock,
    )
    if payload.get("ready"):
        _touch_private(payload["ready"])
    barrier = payload.get("barrier")
    if barrier:
        deadline = time.monotonic() + 20.0
        barrier_path = Path(barrier)
        while not barrier_path.exists():
            if time.monotonic() > deadline:
                raise TimeoutError("handoff barrier timed out")
            time.sleep(0.005)

    op = payload["op"]
    scope = payload["scope"]
    user = payload["user"]
    if op in {"contend", "open"}:
        opened = registry.open_session(
            principal_scope=scope,
            principal_user_id=user,
            offer_id=payload["offer_id"],
            owner_id=payload["owner_id"],
            encoder_id=payload.get("encoder_id", "encoder:nvenc-0"),
            destination_id=payload.get("destination_id", "destination:hdmi-1"),
            grant_id=payload.get("grant_id", "grant:handoff"),
        )
        out = {
            "ok": True,
            "session_id": opened.session_id,
            "generation": opened.generation,
            "lease_token": opened.lease_token,
        }
    elif op == "event":
        observed = registry.record_event(
            principal_scope=scope,
            principal_user_id=user,
            session_id=payload["session_id"],
            generation=payload["generation"],
            lease_token=payload["lease_token"],
            sequence=payload["sequence"],
            event=payload["event"],
            position_ms=payload["position_ms"],
        )
        out = {"ok": True, "observed": observed.to_dict()}
    elif op == "read":
        observed = registry.read_session(
            principal_scope=scope,
            principal_user_id=user,
            session_id=payload["session_id"],
        )
        out = {"ok": True, "observed": observed.to_dict()}
    elif op == "active":
        binding = registry.active_owner_binding(
            principal_scope=scope,
            principal_user_id=user,
            owner_id=payload["owner_id"],
        )
        if binding is None:
            binding_out = None
        else:
            binding_out = {
                "session_id": binding.session_id,
                "generation": binding.generation,
                "offer_id": binding.offer_id,
                "owner_id": binding.owner_id,
                "encoder_id": binding.encoder_id,
                "destination_id": binding.destination_id,
                "grant_id": binding.grant_id,
                "offer_is_none": binding.offer is None,
            }
        out = {"ok": True, "binding": binding_out}
    else:
        raise ValueError("unknown operation")
except Exception as exc:
    out = {
        "ok": False,
        "error": type(exc).__name__,
        "status_code": getattr(exc, "status_code", None),
        "message": str(exc),
    }

if result_path:
    _write_result(result_path, out)
else:
    sys.stdout.write(json.dumps(out))

if payload.get("op") == "contend" and out.get("ok"):
    hold_file = payload.get("hold_until")
    hold_deadline = time.monotonic() + float(payload.get("hold_seconds", 30.0))
    while time.monotonic() < hold_deadline:
        if hold_file and Path(hold_file).exists():
            break
        time.sleep(0.02)
'''


def _worker_env() -> dict[str, str]:
    env = os.environ.copy()
    existing = env.get("PYTHONPATH", "")
    env["PYTHONPATH"] = (
        str(REPO_ROOT) if not existing else f"{REPO_ROOT}{os.pathsep}{existing}"
    )
    return env


def _write_private(path: Path, text: str, *, overwrite: bool = False) -> None:
    flags = os.O_WRONLY | os.O_CREAT
    flags |= os.O_TRUNC if overwrite else os.O_EXCL
    fd = os.open(path, flags, 0o600)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            handle.write(text)
            handle.flush()
            os.fsync(handle.fileno())
    except Exception:
        try:
            os.close(fd)
        except OSError:
            pass
        raise


def _touch_private(path: Path) -> None:
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    os.close(fd)


def _read_json(path: Path) -> dict:
    with path.open("r", encoding="utf-8") as handle:
        return json.load(handle)


def _pid_alive(pid: int) -> bool:
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    return True


class _HandoffWorkspace:
    """Private temporary workspace that always reaps children and removes files."""

    def __init__(self, parent: Path) -> None:
        parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        os.chmod(parent, 0o700)
        self.root = Path(
            tempfile.mkdtemp(prefix="media-process-handoff-", dir=str(parent))
        )
        os.chmod(self.root, 0o700)
        self.script = self.root / "handoff_worker.py"
        _write_private(self.script, WORKER_SOURCE)
        self.processes: list[subprocess.Popen] = []

    def __enter__(self) -> "_HandoffWorkspace":
        return self

    def __exit__(self, _exc_type, _exc, _traceback) -> None:
        self.cleanup()

    def spawn(self, payload: dict) -> subprocess.Popen:
        process = subprocess.Popen(
            [sys.executable, "-u", str(self.script)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            env=_worker_env(),
            cwd=REPO_ROOT,
        )
        self.processes.append(process)
        assert process.stdin is not None
        process.stdin.write(json.dumps(payload))
        process.stdin.close()
        process.stdin = None
        return process

    def run(self, payload: dict, *, timeout: float = MAX_WAIT_SECONDS) -> dict:
        completed = subprocess.run(
            [sys.executable, "-u", str(self.script)],
            input=json.dumps(payload),
            capture_output=True,
            text=True,
            timeout=timeout,
            env=_worker_env(),
            cwd=REPO_ROOT,
        )
        assert completed.returncode == 0, (
            "handoff worker failed without exposing payload values: "
            f"returncode={completed.returncode} stderr={completed.stderr!r}"
        )
        lines = [line for line in completed.stdout.splitlines() if line.strip()]
        assert lines, "handoff worker produced no result"
        return json.loads(lines[-1])

    def cleanup(self) -> None:
        cleanup_errors: list[Exception] = []
        for process in self.processes:
            try:
                if process.poll() is None:
                    process.terminate()
                    try:
                        process.wait(timeout=2.0)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait(timeout=5.0)
            except Exception as exc:  # pragma: no cover - surfaces reap errors
                cleanup_errors.append(exc)
            finally:
                for stream in (process.stdin, process.stdout, process.stderr):
                    if stream is not None:
                        try:
                            stream.close()
                        except OSError:
                            pass
        try:
            if self.root.exists():
                shutil.rmtree(self.root)
        except OSError as exc:  # pragma: no cover - surfaces temp cleanup errors
            cleanup_errors.append(exc)
        assert not self.root.exists(), "handoff temporary root was not removed"
        assert all(
            process.poll() is not None for process in self.processes
        ), "handoff child process was not reaped"
        if cleanup_errors:
            raise cleanup_errors[0]


def _wait_for_paths(
    paths: list[Path],
    processes: list[subprocess.Popen],
    *,
    timeout: float = MAX_WAIT_SECONDS,
) -> None:
    deadline = time.monotonic() + timeout
    while not all(path.exists() for path in paths):
        if time.monotonic() > deadline:
            raise AssertionError("timed out waiting for bounded handoff evidence")
        if all(process.poll() is not None for process in processes) and not all(
            path.exists() for path in paths
        ):
            raise AssertionError("handoff workers exited without writing results")
        time.sleep(0.005)


def _clock(clock_file: Path):
    def now() -> float:
        return float(clock_file.read_text(encoding="ascii").strip())
    return now


def _payload(
    db_path: Path,
    clock_file: Path,
    op: str,
    **extra,
) -> dict:
    return {
        "db": str(db_path),
        "clock_file": str(clock_file),
        "ttl_seconds": TTL_SECONDS,
        "scope": SCOPE,
        "user": USER_ID,
        "offer_id": OFFER_ID,
        "owner_id": OWNER_ID,
        "op": op,
        **extra,
    }


def _session(open_result: dict, **extra) -> dict:
    return {
        "session_id": open_result["session_id"],
        "generation": open_result["generation"],
        "lease_token": open_result["lease_token"],
        **extra,
    }


def _assert_not_leaked(result: dict, *secrets: str) -> None:
    serialized = json.dumps(result)
    for secret in secrets:
        assert secret and secret not in serialized, "lease capability leaked in output"


def _assert_private_file(path: Path) -> None:
    info = path.lstat()
    assert stat.S_ISREG(info.st_mode)
    assert info.st_nlink == 1
    assert stat.S_IMODE(info.st_mode) & 0o077 == 0


def _assert_no_raw_token_in_store(db_path: Path, *tokens: str) -> None:
    for suffix in ("", "-wal", "-shm", "-journal"):
        path = Path(f"{db_path}{suffix}")
        if not path.exists():
            continue
        _assert_private_file(path)
        data = path.read_bytes()
        for token in tokens:
            assert token.encode("utf-8") not in data


def test_two_process_handoff_kill_expiry_progress_reopen_and_integrity(tmp_path):
    with _HandoffWorkspace(tmp_path) as ws:
        assert stat.S_IMODE(ws.root.stat().st_mode) == 0o700
        _assert_private_file(ws.script)

        db_path = ws.root / "playback.sqlite"
        clock_file = ws.root / "clock.txt"
        _write_private(clock_file, "1000.0")
        barrier = ws.root / "barrier"
        ready_paths = [ws.root / f"ready-{index}" for index in range(2)]
        result_paths = [ws.root / f"result-{index}" for index in range(2)]

        # Initialize the real shared database before the two independent
        # Python contenders race the same viewer/player owner slot.
        SqlitePlaybackOwnerRegistry(
            db_path, ttl_seconds=TTL_SECONDS, clock=_clock(clock_file),
        )

        contenders: list[subprocess.Popen] = []
        for index in range(2):
            contenders.append(ws.spawn(_payload(
                db_path,
                clock_file,
                "contend",
                ready=str(ready_paths[index]),
                barrier=str(barrier),
                result=str(result_paths[index]),
                hold_seconds=30.0,
            )))
        _wait_for_paths(ready_paths, contenders)
        for ready_path in ready_paths:
            _assert_private_file(ready_path)
        _touch_private(barrier)
        _wait_for_paths(result_paths, contenders)
        for result_path in result_paths:
            _assert_private_file(result_path)

        outcomes = [_read_json(path) for path in result_paths]
        winners = [
            (process, outcome)
            for process, outcome in zip(contenders, outcomes)
            if outcome.get("ok")
        ]
        losers = [
            (process, outcome)
            for process, outcome in zip(contenders, outcomes)
            if not outcome.get("ok")
        ]
        assert len(winners) == 1
        assert len(losers) == 1
        winner_process, winner = winners[0]
        loser_process, loser = losers[0]
        assert winner["generation"] == 1
        assert loser["error"] == "PlaybackConflictError"
        assert loser["status_code"] == 409
        _assert_not_leaked(loser, winner["lease_token"])
        assert loser_process.wait(timeout=5.0) == 0
        assert winner_process.poll() is None

        winner_session = _session(winner)
        playing = ws.run(_payload(
            db_path, clock_file, "event",
            **winner_session,
            sequence=1, event="playing", position_ms=1000,
        ))
        assert playing["ok"] is True
        assert playing["observed"]["state"] == "playing"
        assert playing["observed"]["position_ms"] == 1000

        # Heartbeat renewal and stale sequence checks must not overwrite the
        # owner's reported progress.
        heartbeat = ws.run(_payload(
            db_path, clock_file, "event",
            **winner_session,
            sequence=2, event="heartbeat", position_ms=999999,
        ))
        assert heartbeat["ok"] is True
        assert heartbeat["observed"]["state"] == "playing"
        assert heartbeat["observed"]["position_ms"] == 1000
        stale_sequence = ws.run(_payload(
            db_path, clock_file, "event",
            **winner_session,
            sequence=1, event="paused", position_ms=1,
        ))
        assert stale_sequence["ok"] is False
        assert stale_sequence["status_code"] == 409
        _assert_not_leaked(stale_sequence, winner["lease_token"])
        observed = ws.run(_payload(
            db_path, clock_file, "read", **winner_session,
        ))
        assert observed["ok"] is True
        assert observed["observed"]["position_ms"] == 1000
        assert observed["observed"]["active"] is True
        _assert_not_leaked(observed, winner["lease_token"])

        # Kill the owner with SIGKILL.  The registry isolates per operation,
        # so process death alone leaves the durable lease live until expiry.
        os.kill(winner_process.pid, signal.SIGKILL)
        assert winner_process.wait(timeout=5.0) == -signal.SIGKILL
        assert not _pid_alive(winner_process.pid)

        still_live = ws.run(_payload(
            db_path, clock_file, "read", **winner_session,
        ))
        assert still_live["ok"] is True
        assert still_live["observed"]["active"] is True
        assert still_live["observed"]["position_ms"] == 1000
        _assert_not_leaked(still_live, winner["lease_token"])

        pre_expiry_contention = ws.run(_payload(db_path, clock_file, "open"))
        assert pre_expiry_contention["ok"] is False
        assert pre_expiry_contention["error"] == "PlaybackConflictError"
        assert pre_expiry_contention["status_code"] == 409
        _assert_not_leaked(pre_expiry_contention, winner["lease_token"])

        # Deterministic shared clock advances past the 60-second TTL.
        _write_private(clock_file, "1060.5", overwrite=True)
        replacement = ws.run(_payload(db_path, clock_file, "open"))
        assert replacement["ok"] is True
        assert replacement["generation"] == 2
        assert replacement["session_id"] != winner["session_id"]
        assert replacement["lease_token"] != winner["lease_token"]
        replacement_session = _session(replacement)

        # A replacement starts its own opening session; the registry does not
        # transfer old playback progress into the new owner session.
        replacement_initial = ws.run(_payload(
            db_path, clock_file, "read", **replacement_session,
        ))
        assert replacement_initial["ok"] is True
        assert replacement_initial["observed"]["state"] == "opening"
        assert replacement_initial["observed"]["position_ms"] == 0
        assert replacement_initial["observed"]["active"] is True
        _assert_not_leaked(replacement_initial, replacement["lease_token"])

        # The killed owner's expired credentials remain refused everywhere.
        stale_read = ws.run(_payload(
            db_path, clock_file, "read", **winner_session,
        ))
        assert stale_read["ok"] is False
        assert stale_read["status_code"] == 409
        _assert_not_leaked(
            stale_read, winner["lease_token"], replacement["lease_token"],
        )
        stale_event = ws.run(_payload(
            db_path, clock_file, "event",
            **winner_session,
            sequence=3, event="playing", position_ms=1,
        ))
        assert stale_event["ok"] is False
        assert stale_event["status_code"] == 409
        _assert_not_leaked(
            stale_event, winner["lease_token"], replacement["lease_token"],
        )

        active = ws.run(_payload(db_path, clock_file, "active"))
        assert active["ok"] is True
        assert active["binding"]["session_id"] == replacement["session_id"]
        assert active["binding"]["generation"] == 2
        assert active["binding"]["offer_id"] == OFFER_ID
        _assert_not_leaked(
            active, winner["lease_token"], replacement["lease_token"],
        )

        replacement_playing = ws.run(_payload(
            db_path, clock_file, "event",
            **replacement_session,
            sequence=1, event="playing", position_ms=2400,
        ))
        assert replacement_playing["ok"] is True
        assert replacement_playing["observed"]["position_ms"] == 2400

        # Even with valid old credentials/sequence values, the old owner
        # cannot mutate the replacement's observed progress.
        stale_after_progress = ws.run(_payload(
            db_path, clock_file, "event",
            **winner_session,
            sequence=4, event="paused", position_ms=5,
        ))
        assert stale_after_progress["ok"] is False
        assert stale_after_progress["status_code"] == 409
        _assert_not_leaked(
            stale_after_progress,
            winner["lease_token"],
            replacement["lease_token"],
        )

        replacement_heartbeat = ws.run(_payload(
            db_path, clock_file, "event",
            **replacement_session,
            sequence=2, event="heartbeat", position_ms=8888,
        ))
        assert replacement_heartbeat["ok"] is True
        assert replacement_heartbeat["observed"]["position_ms"] == 2400
        duplicate_sequence = ws.run(_payload(
            db_path, clock_file, "event",
            **replacement_session,
            sequence=2, event="playing", position_ms=123,
        ))
        assert duplicate_sequence["ok"] is False
        assert duplicate_sequence["status_code"] == 409
        _assert_not_leaked(duplicate_sequence, replacement["lease_token"])

        final_read = ws.run(_payload(
            db_path, clock_file, "read", **replacement_session,
        ))
        assert final_read["ok"] is True
        assert final_read["observed"]["state"] == "playing"
        assert final_read["observed"]["position_ms"] == 2400
        assert final_read["observed"]["active"] is True
        _assert_not_leaked(final_read, replacement["lease_token"])

        # Fresh reopen of the same private database path through both a new
        # in-process registry and another independent Python process.
        reopened = SqlitePlaybackOwnerRegistry(
            db_path, ttl_seconds=TTL_SECONDS, clock=_clock(clock_file),
        )
        reopened_state = reopened.read_session(
            principal_scope=SCOPE,
            principal_user_id=USER_ID,
            session_id=replacement["session_id"],
        )
        assert reopened_state.state == "playing"
        assert reopened_state.position_ms == 2400
        assert reopened_state.active is True
        reopened_binding = reopened.active_owner_binding(
            principal_scope=SCOPE,
            principal_user_id=USER_ID,
            owner_id=OWNER_ID,
        )
        assert reopened_binding is not None
        assert reopened_binding.session_id == replacement["session_id"]
        assert reopened_binding.generation == 2
        assert reopened_binding.offer is None
        assert dict(reopened_binding.offer_binding)["offer_id"] == OFFER_ID

        worker_reopen = ws.run(_payload(
            db_path, clock_file, "read", **replacement_session,
        ))
        assert worker_reopen["ok"] is True
        assert worker_reopen["observed"]["position_ms"] == 2400
        _assert_not_leaked(worker_reopen, replacement["lease_token"])
        worker_stale = ws.run(_payload(
            db_path, clock_file, "read", **winner_session,
        ))
        assert worker_stale["ok"] is False
        assert worker_stale["status_code"] == 409
        _assert_not_leaked(worker_stale, winner["lease_token"])

        # SQLite integrity, monotonic metadata, private owner files, and no
        # raw lease token persisted in the store or its sidecars.
        _assert_private_file(db_path)
        with sqlite3.connect(
            f"{db_path.as_uri()}?mode=ro", uri=True, timeout=2.0,
        ) as connection:
            assert connection.execute("PRAGMA integrity_check").fetchall() == [
                ("ok",),
            ]
            assert connection.execute(
                "SELECT singleton, schema_version, generation "
                "FROM playback_owner_meta"
            ).fetchall() == [(1, 1, 2)]
            rows = connection.execute(
                "SELECT generation, active, expired, invalidated, "
                "position_ms, last_sequence "
                "FROM playback_owner_sessions ORDER BY generation"
            ).fetchall()
        assert rows == [
            (1, 0, 1, 1, 1000, 2),
            (2, 1, 0, 0, 2400, 2),
        ]
        _assert_no_raw_token_in_store(
            db_path, winner["lease_token"], replacement["lease_token"],
        )

        for safe_output in (
            loser,
            stale_sequence,
            observed,
            still_live,
            pre_expiry_contention,
            replacement_initial,
            stale_read,
            stale_event,
            active,
            stale_after_progress,
            duplicate_sequence,
            final_read,
            worker_reopen,
            worker_stale,
        ):
            _assert_not_leaked(
                safe_output, winner["lease_token"], replacement["lease_token"],
            )

        root = ws.root
    assert not root.exists()
    assert all(process.poll() is not None for process in ws.processes)
    assert not list(tmp_path.glob("media-process-handoff-*"))


class _InjectedHandoffFailure(RuntimeError):
    pass


def test_workspace_reaps_owner_and_removes_private_temp_on_failure(tmp_path):
    root_ref: Path | None = None
    holder: subprocess.Popen | None = None
    holder_result: Path | None = None

    with pytest.raises(_InjectedHandoffFailure, match="injected"):
        with _HandoffWorkspace(tmp_path) as ws:
            root_ref = ws.root
            assert stat.S_IMODE(root_ref.stat().st_mode) == 0o700
            db_path = ws.root / "cleanup.sqlite"
            clock_file = ws.root / "clock.txt"
            _write_private(clock_file, "2000.0")
            holder_result = ws.root / "holder-result.json"
            holder = ws.spawn(_payload(
                db_path,
                clock_file,
                "contend",
                result=str(holder_result),
                hold_seconds=30.0,
            ))
            _wait_for_paths([holder_result], [holder])
            assert _read_json(holder_result)["ok"] is True
            assert holder.poll() is None
            raise _InjectedHandoffFailure("injected")

    assert root_ref is not None and not root_ref.exists()
    assert holder is not None and holder.poll() is not None
    assert holder_result is not None and not holder_result.exists()
    assert not _pid_alive(holder.pid)
    assert not list(tmp_path.glob("media-process-handoff-*"))
