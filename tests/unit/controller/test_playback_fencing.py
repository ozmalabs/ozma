from __future__ import annotations

from contextlib import closing
from datetime import datetime, timedelta, timezone
import fcntl
import inspect
import json
import os
from pathlib import Path
import secrets
import select
import sqlite3
import stat
import subprocess
import sys
import threading
import time
from types import SimpleNamespace

import pytest

from controller.media_playback import (
    PlaybackConflictError,
    PlaybackError,
    PlaybackForbiddenError,
    PlaybackNotFoundError,
    PlaybackOwnerRegistry,
    PlaybackUnavailableError,
    PlaybackValidationError,
)
from controller import media_playback_sqlite as media_playback_sqlite_backend
from controller.media_playback_sqlite import (
    SqlitePlaybackOwnerRegistry,
    _current_boot_epoch,
)
from controller.delivery_offers import (
    DeliveryOffer,
    OfferEvidence,
    OfferEvidenceKind,
    OfferReadiness,
)

pytestmark = pytest.mark.unit

REPO_ROOT = Path(__file__).resolve().parents[3]
SCOPE = "viewer:user-1"
USER_ID = "user-1"
OFFER_ID = "offer:fencing:one"
OWNER_ID = "owner:living-room"


def _offer(*, scope: str = SCOPE, offer_id: str = OFFER_ID, revision: str = "rev-1") -> DeliveryOffer:
    now = datetime(2026, 12, 24, tzinfo=timezone.utc)
    evidence = OfferEvidence(
        kind=OfferEvidenceKind.destination_readback,
        source_revision=revision,
        observed_at=now,
        reference="readback:one",
        provider_item_id="item:one",
        content_sha256="a" * 64,
        destination_path_sha256="b" * 64,
    )
    return DeliveryOffer(
        offer_id=offer_id,
        work_id="work:one",
        edition_id="edition:one",
        rendition_id="rendition:one",
        provider="jellyfin",
        provider_item_id="item:one",
        principal_scope=scope,
        source_revision=revision,
        readiness=OfferReadiness.ready,
        observed_at=now,
        width=1920,
        height=1080,
        video_codec="h264",
        verified_readiness_evidence=evidence,
    )


def _open_kwargs(
    *, owner_id: str = OWNER_ID, offer_id: str = OFFER_ID,
) -> dict:
    return {
        "principal_scope": SCOPE,
        "principal_user_id": USER_ID,
        "offer_id": offer_id,
        "owner_id": owner_id,
        "encoder_id": "encoder:nvenc-0",
        "destination_id": "destination:hdmi-1",
        "offer": _offer(offer_id=offer_id),
        "grant_id": "grant:one",
    }


def _event_kwargs(opened, *, sequence=1, event="playing", position_ms=0) -> dict:
    return {
        "principal_scope": SCOPE,
        "principal_user_id": USER_ID,
        "session_id": opened.session_id,
        "generation": opened.generation,
        "lease_token": opened.lease_token,
        "sequence": sequence,
        "event": event,
        "position_ms": position_ms,
    }


def _db_files(db_path: Path) -> list[Path]:
    files = []
    for suffix in ("", "-wal", "-shm"):
        path = Path(f"{db_path}{suffix}")
        if path.exists():
            files.append(path)
    return files


def _assert_token_not_persisted(db_path: Path, token: str) -> None:
    token_bytes = token.encode("utf-8")
    for path in _db_files(db_path):
        assert token_bytes not in path.read_bytes(), path


WORKER_SOURCE = r'''
import json
import sys
import time
from pathlib import Path

from controller.media_playback_sqlite import SqlitePlaybackOwnerRegistry


def _binding_dict(binding):
    if binding is None:
        return None
    return {
        "session_id": binding.session_id,
        "generation": binding.generation,
        "offer_id": binding.offer_id,
        "grant_id": binding.grant_id,
        "offer_binding": [list(pair) for pair in binding.offer_binding],
        "owner_id": binding.owner_id,
        "encoder_id": binding.encoder_id,
        "destination_id": binding.destination_id,
        "offer_is_none": binding.offer is None,
    }


payload = json.loads(sys.argv[1])
ready = payload.get("ready")
if ready:
    Path(ready).touch()
barrier = payload.get("barrier")
if barrier:
    deadline = time.monotonic() + 20.0
    barrier_path = Path(barrier)
    while not barrier_path.exists():
        if time.monotonic() > deadline:
            raise SystemExit("barrier timeout")
        time.sleep(0.002)

try:
    options = {}
    for key in ("ttl_seconds", "max_sessions"):
        if key in payload:
            options[key] = payload[key]
    if payload.get("clock_file"):
        clock_file = Path(payload["clock_file"])
        options["clock"] = lambda: float(clock_file.read_text(encoding="ascii").strip())
    registry = SqlitePlaybackOwnerRegistry(Path(payload["db"]), **options)
    op = payload["op"]
    if op == "open":
        opened = registry.open_session(
            principal_scope=payload["scope"],
            principal_user_id=payload["user"],
            offer_id=payload["offer_id"],
            owner_id=payload["owner_id"],
            encoder_id=payload.get("encoder_id", "encoder:nvenc-0"),
            destination_id=payload.get("destination_id", "destination:hdmi-1"),
            grant_id=payload.get("grant_id", "grant:one"),
        )
        out = {
            "ok": True,
            "session_id": opened.session_id,
            "generation": opened.generation,
            "lease_token": opened.lease_token,
        }
    elif op == "event":
        observed = registry.record_event(
            principal_scope=payload["scope"],
            principal_user_id=payload["user"],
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
            principal_scope=payload["scope"],
            principal_user_id=payload["user"],
            session_id=payload["session_id"],
        )
        out = {"ok": True, "observed": observed.to_dict()}
    elif op == "invalidate":
        args = {
            "principal_scope": payload["scope"],
            "principal_user_id": payload["user"],
            "session_id": payload["session_id"],
        }
        if "generation" in payload:
            args["generation"] = payload["generation"]
        if "lease_token" in payload:
            args["lease_token"] = payload["lease_token"]
        out = {"ok": True, "invalidated": bool(registry.invalidate_session(**args))}
    elif op == "active":
        binding = registry.active_owner_binding(
            principal_scope=payload["scope"],
            principal_user_id=payload["user"],
            owner_id=payload["owner_id"],
        )
        out = {"ok": True, "binding": _binding_dict(binding)}
    else:
        raise ValueError("unknown operation")
except Exception as exc:
    out = {
        "ok": False,
        "error": type(exc).__name__,
        "status_code": getattr(exc, "status_code", None),
        "message": str(exc),
    }

sys.stdout.write(json.dumps(out))
'''


@pytest.fixture
def worker_script(tmp_path):
    script = tmp_path / "playback_fencing_worker.py"
    script.write_text(WORKER_SOURCE, encoding="utf-8")
    return script


def _worker_env() -> dict[str, str]:
    env = os.environ.copy()
    existing = env.get("PYTHONPATH", "")
    env["PYTHONPATH"] = (
        str(REPO_ROOT) if not existing else f"{REPO_ROOT}{os.pathsep}{existing}"
    )
    return env


def _run_worker(script: Path, payload: dict, *, timeout: float = 30.0) -> dict:
    completed = subprocess.run(
        [sys.executable, str(script), json.dumps(payload)],
        capture_output=True,
        text=True,
        timeout=timeout,
        env=_worker_env(),
        cwd=REPO_ROOT,
    )
    assert completed.returncode == 0, (completed.stdout, completed.stderr)
    return json.loads(completed.stdout.strip().splitlines()[-1])


def _race_workers(script: Path, payloads: list[dict], tmp_path: Path) -> list[dict]:
    barrier = tmp_path / f"barrier-{secrets.token_hex(8)}"
    processes = []
    for payload in payloads:
        process = subprocess.Popen(
            [sys.executable, str(script), json.dumps({**payload, "barrier": str(barrier)})],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            env=_worker_env(),
            cwd=REPO_ROOT,
        )
        processes.append(process)
    barrier.touch()
    results = []
    for process in processes:
        stdout, stderr = process.communicate(timeout=30)
        assert process.returncode == 0, (stdout, stderr)
        results.append(json.loads(stdout.strip().splitlines()[-1]))
    return results


def _worker_payload(db_path: Path, op: str, **extra) -> dict:
    return {
        "db": str(db_path),
        "op": op,
        "scope": SCOPE,
        "user": USER_ID,
        "offer_id": OFFER_ID,
        "owner_id": OWNER_ID,
        **extra,
    }


def _assert_no_error_token(result: dict, token: str) -> None:
    assert token not in json.dumps(result)


def test_sqlite_registry_public_interface_semantics_and_token_redaction(tmp_path):
    # The public method signatures match the process-local registry.
    for name in (
        "open_session",
        "lookup_binding",
        "active_owner_binding",
        "invalidate_session",
        "record_event",
        "read_session",
    ):
        assert inspect.signature(
            getattr(SqlitePlaybackOwnerRegistry, name),
        ) == inspect.signature(getattr(PlaybackOwnerRegistry, name))
    with pytest.raises(ValueError):
        SqlitePlaybackOwnerRegistry(tmp_path / "bad-ttl.sqlite", ttl_seconds=0)
    with pytest.raises(ValueError):
        SqlitePlaybackOwnerRegistry(
            tmp_path / "bad-cap.sqlite", max_sessions=True,
        )
    with pytest.raises(ValueError):
        SqlitePlaybackOwnerRegistry(tmp_path / "bad-clock.sqlite", clock=1)

    clock = [100.0]
    db_path = tmp_path / "playback.sqlite"
    registry = SqlitePlaybackOwnerRegistry(db_path, clock=lambda: clock[0])
    opened = registry.open_session(**_open_kwargs())
    assert opened.generation == 1
    assert len(opened.session_id) >= 32
    assert len(opened.lease_token) >= 32

    binding = registry.lookup_binding(
        principal_scope=SCOPE, principal_user_id=USER_ID,
        session_id=opened.session_id,
    )
    assert binding.session_id == opened.session_id
    assert binding.generation == opened.generation
    assert binding.offer is None
    assert dict(binding.offer_binding)["offer_id"] == OFFER_ID
    assert binding.owner_id == OWNER_ID
    active = registry.active_owner_binding(
        principal_scope=SCOPE, principal_user_id=USER_ID, owner_id=OWNER_ID,
    )
    assert active is not None and active.session_id == opened.session_id

    observed = registry.read_session(
        principal_scope=SCOPE, principal_user_id=USER_ID,
        session_id=opened.session_id,
    )
    assert observed.state == "opening"
    assert observed.sequence == 0
    assert observed.active is True
    assert opened.lease_token not in json.dumps(observed.to_dict())
    assert opened.lease_token not in json.dumps(observed.event_response())

    playing = registry.record_event(**_event_kwargs(opened, sequence=1, event="playing", position_ms=50))
    assert playing.state == "playing"
    assert playing.position_ms == 50
    seeked = registry.record_event(**_event_kwargs(opened, sequence=2, event="seeked", position_ms=900))
    assert seeked.state == "playing"
    clock[0] = 150.0
    heartbeat = registry.record_event(**_event_kwargs(opened, sequence=3, event="heartbeat", position_ms=9999))
    assert heartbeat.state == "playing"
    assert registry.read_session(
        principal_scope=SCOPE, principal_user_id=USER_ID,
        session_id=opened.session_id,
    ).position_ms == 900
    with pytest.raises(PlaybackConflictError):
        registry.record_event(**_event_kwargs(opened, sequence=3, event="paused", position_ms=1))
    with pytest.raises(PlaybackForbiddenError) as wrong_token:
        registry.record_event(**{
            **_event_kwargs(opened, sequence=4, event="paused", position_ms=1),
            "lease_token": "x" * 43,
        })
    assert opened.lease_token not in str(wrong_token.value)
    with pytest.raises(PlaybackConflictError):
        registry.record_event(**{
            **_event_kwargs(opened, sequence=4, event="paused", position_ms=1),
            "generation": opened.generation + 1,
        })
    with pytest.raises(PlaybackConflictError):
        registry.record_event(**{
            **_event_kwargs(opened, sequence=2, event="paused", position_ms=1),
        })
    with pytest.raises(PlaybackNotFoundError):
        registry.read_session(
            principal_scope="viewer:other", principal_user_id=USER_ID,
            session_id=opened.session_id,
        )
    with pytest.raises(PlaybackValidationError):
        registry.read_session(
            principal_scope=SCOPE, principal_user_id=USER_ID, session_id=" ",
        )

    # Heartbeat at t=150 renewed expiry to t=210; non-heartbeat at t=200
    # must not renew it.
    clock[0] = 200.0
    registry.record_event(**_event_kwargs(opened, sequence=4, event="paused", position_ms=100))
    clock[0] = 210.1
    with pytest.raises(PlaybackConflictError, match="expired"):
        registry.read_session(
            principal_scope=SCOPE, principal_user_id=USER_ID,
            session_id=opened.session_id,
        )
    assert registry.active_owner_binding(
        principal_scope=SCOPE, principal_user_id=USER_ID, owner_id=OWNER_ID,
    ) is None
    _assert_token_not_persisted(db_path, opened.lease_token)

    # The raw token never appears in SQLite; only a fixed-size digest is stored.
    with closing(sqlite3.connect(db_path)) as db:
        columns = [row[1] for row in db.execute("PRAGMA table_info(playback_owner_sessions)")]
        assert "lease_token" not in columns
        assert "token_digest" in columns
        digest = db.execute(
            "SELECT token_digest FROM playback_owner_sessions WHERE session_id=?",
            (opened.session_id,),
        ).fetchone()[0]
        assert isinstance(digest, bytes) and len(digest) == 32
        assert opened.lease_token.encode("utf-8") not in digest
    _assert_token_not_persisted(db_path, opened.lease_token)

    # The default remains a process-local registry with the original restart
    # fail-closed behavior.
    local = PlaybackOwnerRegistry()
    local_opened = local.open_session(**_open_kwargs())
    assert type(local) is PlaybackOwnerRegistry
    assert local_opened.generation == 1


def test_runtime_writer_excludes_initialization_until_sqlite_closes(tmp_path):
    db_path = tmp_path / "writer-lock.sqlite"
    registry = SqlitePlaybackOwnerRegistry(db_path)
    # A separate open file description contends just like another process's
    # initializer. It must not inspect immutable pages during a write/checkpoint.
    with db_path.open("rb") as probe:
        with registry._transaction():
            with pytest.raises(BlockingIOError):
                fcntl.flock(probe, fcntl.LOCK_EX | fcntl.LOCK_NB)
        fcntl.flock(probe, fcntl.LOCK_EX | fcntl.LOCK_NB)

def test_independent_processes_race_same_owner_open_and_allocate_generation(tmp_path, worker_script):
    db_path = tmp_path / "race-open.sqlite"
    contenders = 6
    results = _race_workers(
        worker_script,
        [_worker_payload(db_path, "open") for _ in range(contenders)],
        tmp_path,
    )
    winners = [item for item in results if item["ok"]]
    conflicts = [item for item in results if not item["ok"]]
    assert len(winners) == 1
    assert winners[0]["generation"] == 1
    assert len(conflicts) == contenders - 1
    for item in conflicts:
        assert item["error"] == "PlaybackConflictError"
        assert item["status_code"] == 409
        assert "lease_token" not in item["message"]
    assert len({item["session_id"] for item in winners}) == 1

    # After a close/release, independent competing writers for distinct owners
    # receive distinct, strictly increasing generations in one serialized DB.
    winner = winners[0]
    closed = _run_worker(worker_script, _worker_payload(
        db_path, "event",
        session_id=winner["session_id"],
        generation=winner["generation"],
        lease_token=winner["lease_token"],
        sequence=1,
        event="closed",
        position_ms=0,
    ))
    assert closed["ok"] is True
    assert closed["observed"]["state"] == "closed"

    separate_owners = 4
    distinct = _race_workers(
        worker_script,
        [
            _worker_payload(
                db_path, "open",
                owner_id=f"owner:parallel-{index}",
            )
            for index in range(separate_owners)
        ],
        tmp_path,
    )
    assert all(item["ok"] for item in distinct), distinct
    generations = sorted(item["generation"] for item in distinct)
    assert generations == list(range(2, 2 + separate_owners))
    assert len({item["session_id"] for item in distinct}) == separate_owners
    assert len({item["lease_token"] for item in distinct}) == separate_owners
    for item in distinct:
        _assert_token_not_persisted(db_path, item["lease_token"])


def test_independent_processes_heartbeat_event_race_and_clock_expiry(tmp_path, worker_script):
    db_path = tmp_path / "cross-process.sqlite"
    clock_file = tmp_path / "clock.txt"
    clock_file.write_text("100.0", encoding="ascii")

    opened = _run_worker(worker_script, _worker_payload(
        db_path, "open", clock_file=str(clock_file),
    ))
    assert opened["ok"] is True
    session = {
        "session_id": opened["session_id"],
        "generation": opened["generation"],
        "lease_token": opened["lease_token"],
    }

    # Two independent processes race the same event sequence.  Exactly one
    # compare-and-set event commits and the other observes the stale sequence.
    raced = _race_workers(
        worker_script,
        [
            _worker_payload(
                db_path, "event", clock_file=str(clock_file), **session,
                sequence=1, event="playing", position_ms=100,
            ),
            _worker_payload(
                db_path, "event", clock_file=str(clock_file), **session,
                sequence=1, event="paused", position_ms=200,
            ),
        ],
        tmp_path,
    )
    accepted = [item for item in raced if item["ok"]]
    rejected = [item for item in raced if not item["ok"]]
    assert len(accepted) == 1
    assert len(rejected) == 1
    assert rejected[0]["status_code"] == 409
    assert rejected[0]["error"] == "PlaybackConflictError"
    assert "stale" in rejected[0]["message"]
    _assert_no_error_token(rejected[0], session["lease_token"])

    observed = _run_worker(worker_script, _worker_payload(
        db_path, "read", clock_file=str(clock_file), **session,
    ))
    assert observed["ok"] is True
    assert observed["observed"]["sequence"] == 1
    assert observed["observed"]["state"] in {"playing", "paused"}
    assert observed["observed"]["position_ms"] in {100, 200}
    assert session["lease_token"] not in json.dumps(observed)

    # Heartbeat from another process renews expiry to t=150+60=210 and does
    # not move the observed position.
    clock_file.write_text("150.0", encoding="ascii")
    position_before = observed["observed"]["position_ms"]
    state_before = observed["observed"]["state"]
    heartbeat = _run_worker(worker_script, _worker_payload(
        db_path, "event", clock_file=str(clock_file), **session,
        sequence=2, event="heartbeat", position_ms=999999,
    ))
    assert heartbeat["ok"] is True
    assert heartbeat["observed"]["state"] == state_before
    assert heartbeat["observed"]["position_ms"] == position_before

    clock_file.write_text("200.0", encoding="ascii")
    at_200 = _run_worker(worker_script, _worker_payload(
        db_path, "event", clock_file=str(clock_file), **session,
        sequence=3, event="paused", position_ms=position_before + 1,
    ))
    assert at_200["ok"] is True

    # Non-heartbeat at t=200 did not renew expiry past 210.
    clock_file.write_text("210.0", encoding="ascii")
    expired_read = _run_worker(worker_script, _worker_payload(
        db_path, "read", clock_file=str(clock_file), **session,
    ))
    assert expired_read["ok"] is False
    assert expired_read["status_code"] == 409
    assert expired_read["error"] == "PlaybackConflictError"
    assert session["lease_token"] not in json.dumps(expired_read)

    expired_event = _run_worker(worker_script, _worker_payload(
        db_path, "event", clock_file=str(clock_file), **session,
        sequence=4, event="heartbeat", position_ms=0,
    ))
    assert expired_event["ok"] is False
    assert expired_event["status_code"] == 409
    assert session["lease_token"] not in json.dumps(expired_event)

    # Expiry released the writer slot across processes with a higher generation.
    replacement = _run_worker(worker_script, _worker_payload(
        db_path, "open", clock_file=str(clock_file),
    ))
    assert replacement["ok"] is True
    assert replacement["generation"] == opened["generation"] + 1
    assert replacement["session_id"] != opened["session_id"]
    assert replacement["lease_token"] != opened["lease_token"]

    # Real Linux CLOCK_MONOTONIC expiry works without an injected clock.
    real_db = tmp_path / "real-expiry.sqlite"
    real_open = _run_worker(worker_script, _worker_payload(
        real_db, "open", ttl_seconds=0.4,
    ))
    assert real_open["ok"] is True
    time.sleep(0.65)
    real_expired = _run_worker(worker_script, _worker_payload(
        real_db, "read", ttl_seconds=0.4,
        session_id=real_open["session_id"],
        generation=real_open["generation"],
        lease_token=real_open["lease_token"],
    ))
    assert real_expired["ok"] is False
    assert real_expired["status_code"] == 409


def test_worker_restart_preserves_live_lease_and_generation_monotonically(tmp_path, worker_script):
    db_path = tmp_path / "restart.sqlite"
    opened = _run_worker(worker_script, _worker_payload(db_path, "open"))
    assert opened["ok"] is True
    session = {
        "session_id": opened["session_id"],
        "generation": opened["generation"],
        "lease_token": opened["lease_token"],
    }

    # A fresh controller worker/process sees the live lease and refuses to
    # steal the owner slot.
    conflict = _run_worker(worker_script, _worker_payload(db_path, "open"))
    assert conflict["ok"] is False
    assert conflict["status_code"] == 409
    _assert_no_error_token(conflict, session["lease_token"])

    # A different fresh process can read and record an event with the token.
    read = _run_worker(worker_script, _worker_payload(db_path, "read", **session))
    assert read["ok"] is True
    assert read["observed"]["active"] is True
    assert read["observed"]["state"] == "opening"
    playing = _run_worker(worker_script, _worker_payload(
        db_path, "event", **session,
        sequence=1, event="playing", position_ms=1234,
    ))
    assert playing["ok"] is True
    assert playing["observed"]["state"] == "playing"
    assert playing["observed"]["position_ms"] == 1234

    # In-process registry re-instantiation is another restart style and keeps
    # the same durable state.
    registry = SqlitePlaybackOwnerRegistry(db_path)
    assert registry.read_session(
        principal_scope=SCOPE, principal_user_id=USER_ID,
        session_id=session["session_id"],
    ).position_ms == 1234
    assert registry.active_owner_binding(
        principal_scope=SCOPE, principal_user_id=USER_ID, owner_id=OWNER_ID,
    ).session_id == session["session_id"]

    closed = _run_worker(worker_script, _worker_payload(
        db_path, "event", **session,
        sequence=2, event="closed", position_ms=1300,
    ))
    assert closed["ok"] is True
    replacement = _run_worker(worker_script, _worker_payload(db_path, "open"))
    assert replacement["ok"] is True
    assert replacement["generation"] == opened["generation"] + 1
    assert replacement["session_id"] != session["session_id"]
    assert replacement["lease_token"] != session["lease_token"]

    # The old session and token fail closed after replacement; reads and
    # callbacks cannot release or mutate the new writer.
    stale_read = _run_worker(worker_script, _worker_payload(db_path, "read", **session))
    assert stale_read["ok"] is False
    assert stale_read["status_code"] == 409
    _assert_no_error_token(stale_read, session["lease_token"])
    stale_event = _run_worker(worker_script, _worker_payload(
        db_path, "event", **session,
        sequence=3, event="closed", position_ms=0,
    ))
    assert stale_event["ok"] is False
    assert stale_event["status_code"] == 409
    replacement_session = {
        "session_id": replacement["session_id"],
        "generation": replacement["generation"],
        "lease_token": replacement["lease_token"],
    }
    replacement_read = _run_worker(
        worker_script, _worker_payload(db_path, "read", **replacement_session),
    )
    assert replacement_read["ok"] is True
    assert replacement_read["observed"]["active"] is True
    _assert_token_not_persisted(db_path, session["lease_token"])


def test_stale_callback_invalidation_is_compare_and_set_for_exact_lease(tmp_path):
    db_path = tmp_path / "invalidation.sqlite"
    registry = SqlitePlaybackOwnerRegistry(db_path)
    first = registry.open_session(**_open_kwargs())
    assert registry.record_event(
        **_event_kwargs(first, sequence=1, event="playing", position_ms=10),
    ).state == "playing"

    # Wrong credentials are compare-and-set failures and leave the lease live.
    assert registry.invalidate_session(
        principal_scope=SCOPE, principal_user_id=USER_ID,
        session_id=first.session_id,
        generation=first.generation + 1,
        lease_token=first.lease_token,
    ) is False
    assert registry.invalidate_session(
        principal_scope=SCOPE, principal_user_id=USER_ID,
        session_id=first.session_id,
        generation=first.generation,
        lease_token="wrong-token",
    ) is False
    assert registry.read_session(
        principal_scope=SCOPE, principal_user_id=USER_ID,
        session_id=first.session_id,
    ).active is True

    # Exact invalidation releases the slot and lets a fresh binding open.
    assert registry.invalidate_session(
        principal_scope=SCOPE, principal_user_id=USER_ID,
        session_id=first.session_id,
        generation=first.generation,
        lease_token=first.lease_token,
    ) is True
    with pytest.raises(PlaybackConflictError):
        registry.read_session(
            principal_scope=SCOPE, principal_user_id=USER_ID,
            session_id=first.session_id,
        )
    replacement = registry.open_session(**_open_kwargs())
    assert replacement.generation == first.generation + 1
    assert registry.record_event(
        **_event_kwargs(replacement, sequence=1, event="playing", position_ms=20),
    ).position_ms == 20

    # A stale callback for the old lease, even with its valid old credentials,
    # cannot release or invalidate the replacement writer slot.
    stale_invalidate = registry.invalidate_session(
        principal_scope=SCOPE, principal_user_id=USER_ID,
        session_id=first.session_id,
        generation=first.generation,
        lease_token=first.lease_token,
    )
    assert stale_invalidate is True
    active = registry.active_owner_binding(
        principal_scope=SCOPE, principal_user_id=USER_ID, owner_id=OWNER_ID,
    )
    assert active is not None
    assert active.session_id == replacement.session_id
    assert active.generation == replacement.generation
    assert registry.record_event(
        **_event_kwargs(replacement, sequence=2, event="paused", position_ms=21),
    ).state == "paused"
    with pytest.raises(PlaybackConflictError):
        registry.record_event(
            **_event_kwargs(first, sequence=2, event="closed", position_ms=0),
        )
    assert registry.read_session(
        principal_scope=SCOPE, principal_user_id=USER_ID,
        session_id=replacement.session_id,
    ).active is True


def test_boot_epoch_change_expires_old_sessions_and_keeps_generation_monotonic(tmp_path):
    db_path = tmp_path / "boot-epoch.sqlite"
    registry = SqlitePlaybackOwnerRegistry(db_path)
    opened = registry.open_session(**_open_kwargs())
    assert registry.record_event(
        **_event_kwargs(opened, sequence=1, event="playing", position_ms=1),
    ).state == "playing"

    old_boot = "00000000-0000-0000-0000-000000000001"
    with closing(sqlite3.connect(db_path)) as db:
        db.execute(
            "UPDATE playback_owner_meta SET boot_epoch=?",
            (old_boot,),
        )
        db.commit()
    assert _current_boot_epoch() != old_boot

    # The new boot keeps the monotonic generation, but treats all previous
    # monotonic timestamps and sessions as expired/fail closed.
    restarted = SqlitePlaybackOwnerRegistry(db_path)
    assert restarted.active_owner_binding(
        principal_scope=SCOPE, principal_user_id=USER_ID, owner_id=OWNER_ID,
    ) is None
    with pytest.raises(PlaybackConflictError, match="expired"):
        restarted.read_session(
            principal_scope=SCOPE, principal_user_id=USER_ID,
            session_id=opened.session_id,
        )
    with pytest.raises(PlaybackConflictError):
        restarted.record_event(
            **_event_kwargs(opened, sequence=2, event="heartbeat", position_ms=1),
        )
    replacement = restarted.open_session(**_open_kwargs())
    assert replacement.generation == opened.generation + 1
    assert restarted.read_session(
        principal_scope=SCOPE, principal_user_id=USER_ID,
        session_id=replacement.session_id,
    ).active is True
    with closing(sqlite3.connect(db_path)) as db:
        boot = db.execute(
            "SELECT boot_epoch FROM playback_owner_meta WHERE singleton=1",
        ).fetchone()[0]
        assert boot == _current_boot_epoch()


def test_bounded_sessions_evicts_inactive_and_rejects_full_active_store(tmp_path):
    db_path = tmp_path / "bounded.sqlite"
    clock = [100.0]
    registry = SqlitePlaybackOwnerRegistry(
        db_path, max_sessions=2, clock=lambda: clock[0],
    )
    first = registry.open_session(**_open_kwargs(owner_id="owner:a"))
    clock[0] = 110.0
    second = registry.open_session(**_open_kwargs(owner_id="owner:b"))
    with pytest.raises(PlaybackUnavailableError) as full:
        registry.open_session(**_open_kwargs(owner_id="owner:c"))
    assert full.value.status_code == 503

    clock[0] = 120.0
    registry.record_event(**_event_kwargs(first, sequence=1, event="closed", position_ms=0))
    third = registry.open_session(**_open_kwargs(owner_id="owner:c"))
    assert third.generation == 3
    with pytest.raises(PlaybackNotFoundError):
        registry.read_session(
            principal_scope=SCOPE, principal_user_id=USER_ID,
            session_id=first.session_id,
        )
    assert registry.read_session(
        principal_scope=SCOPE, principal_user_id=USER_ID,
        session_id=second.session_id,
    ).active is True

    # An expired inactive session is also reclaimable.
    clock[0] = 400.0
    assert registry.active_owner_binding(
        principal_scope=SCOPE, principal_user_id=USER_ID, owner_id="owner:b",
    ) is None
    fourth = registry.open_session(**_open_kwargs(owner_id="owner:d"))
    assert fourth.generation == 4
    assert registry.read_session(
        principal_scope=SCOPE, principal_user_id=USER_ID,
        session_id=fourth.session_id,
    ).active is True


@pytest.mark.parametrize("tamper", [
    "meta_generation_text",
    "meta_boot_invalid",
    "row_state",
    "row_token_digest",
    "row_binding",
    "row_active_expired",
    "drop_active_index",
])
def test_malformed_sqlite_state_fails_closed(tmp_path, tamper):
    db_path = tmp_path / f"malformed-{tamper}.sqlite"
    registry = SqlitePlaybackOwnerRegistry(db_path)
    opened = registry.open_session(**_open_kwargs())
    with closing(sqlite3.connect(db_path)) as db:
        if tamper == "meta_generation_text":
            db.execute("UPDATE playback_owner_meta SET generation='bad'")
        elif tamper == "meta_boot_invalid":
            db.execute("UPDATE playback_owner_meta SET boot_epoch='not-a-boot-id'")
        elif tamper == "row_state":
            db.execute(
                "UPDATE playback_owner_sessions SET state='bogus' WHERE session_id=?",
                (opened.session_id,),
            )
        elif tamper == "row_token_digest":
            db.execute(
                "UPDATE playback_owner_sessions SET token_digest=? WHERE session_id=?",
                (b"short", opened.session_id),
            )
        elif tamper == "row_binding":
            db.execute(
                "UPDATE playback_owner_sessions SET offer_binding='{bad json' WHERE session_id=?",
                (opened.session_id,),
            )
        elif tamper == "row_active_expired":
            db.execute(
                "UPDATE playback_owner_sessions SET active=1, expired=1 WHERE session_id=?",
                (opened.session_id,),
            )
        elif tamper == "drop_active_index":
            db.execute("DROP INDEX playback_owner_sessions_active_owner_idx")
        db.commit()
    with pytest.raises(PlaybackUnavailableError) as exc:
        SqlitePlaybackOwnerRegistry(db_path)
    assert exc.value.status_code == 503
    assert opened.lease_token not in str(exc.value)


def test_malformed_state_after_open_fails_closed_and_insecure_db_rejected(tmp_path):
    db_path = tmp_path / "live-malformed.sqlite"
    registry = SqlitePlaybackOwnerRegistry(db_path)
    opened = registry.open_session(**_open_kwargs())
    with closing(sqlite3.connect(db_path)) as db:
        db.execute(
            "UPDATE playback_owner_sessions SET offer_binding='not-json' WHERE session_id=?",
            (opened.session_id,),
        )
        db.commit()
    with pytest.raises(PlaybackUnavailableError) as exc:
        registry.read_session(
            principal_scope=SCOPE, principal_user_id=USER_ID,
            session_id=opened.session_id,
        )
    assert exc.value.status_code == 503
    assert opened.lease_token not in str(exc.value)

    corrupt = tmp_path / "not-sqlite.sqlite"
    corrupt.write_bytes(b"not a sqlite playback owner database")
    os.chmod(corrupt, 0o600)
    with pytest.raises(PlaybackUnavailableError):
        SqlitePlaybackOwnerRegistry(corrupt)

    insecure = tmp_path / "insecure.sqlite"
    SqlitePlaybackOwnerRegistry(insecure)
    os.chmod(insecure, 0o644)
    with pytest.raises(PlaybackUnavailableError):
        SqlitePlaybackOwnerRegistry(insecure)


@pytest.mark.parametrize("journal_mode", ["delete", "wal"])
def test_unrecognized_sqlite_database_is_rejected_without_mutation(tmp_path, journal_mode):
    db_path = tmp_path / f"unrelated-{journal_mode}.sqlite"
    with closing(sqlite3.connect(db_path)) as db:
        assert db.execute(f"PRAGMA journal_mode={journal_mode.upper()}").fetchone()[0].lower() == journal_mode
        db.execute("CREATE TABLE unrelated_records(id INTEGER PRIMARY KEY, payload TEXT)")
        db.execute("INSERT INTO unrelated_records(payload) VALUES ('keep-me')")
        db.commit()
    os.chmod(db_path, 0o600)
    before_bytes = db_path.read_bytes()
    before_stat = db_path.stat()
    before_entries = sorted(path.name for path in tmp_path.iterdir())

    with pytest.raises(PlaybackUnavailableError) as exc:
        SqlitePlaybackOwnerRegistry(db_path)
    assert exc.value.status_code == 503

    after_stat = db_path.stat()
    assert db_path.read_bytes() == before_bytes
    assert stat_mode(after_stat) == stat_mode(before_stat)
    assert after_stat.st_mtime_ns == before_stat.st_mtime_ns
    assert sorted(path.name for path in tmp_path.iterdir()) == before_entries
    # SQLite header read/write format bytes record legacy (1) vs WAL (2)
    # journaling; checking them directly avoids opening/mutating the file.
    header = db_path.read_bytes()[:20]
    expected_format_version = 2 if journal_mode == "wal" else 1
    assert header[18] == expected_format_version
    assert header[19] == expected_format_version
    with closing(sqlite3.connect(
        f"file:{db_path}?mode=ro&immutable=1", uri=True,
    )) as db:
        assert db.execute("SELECT payload FROM unrelated_records").fetchall() == [("keep-me",)]


def stat_mode(info: os.stat_result) -> int:
    return info.st_mode & 0o7777


def test_empty_and_non_sqlite_existing_files_are_rejected_unchanged(tmp_path):
    cases = {
        "empty.sqlite": b"",
        "text.sqlite": b"this is not a playback owner database\n",
    }
    for name, content in cases.items():
        path = tmp_path / name
        path.write_bytes(content)
        os.chmod(path, 0o600)
        before_entries = sorted(item.name for item in tmp_path.iterdir())
        with pytest.raises(PlaybackUnavailableError) as exc:
            SqlitePlaybackOwnerRegistry(path)
        assert exc.value.status_code == 503
        assert path.read_bytes() == content
        assert sorted(item.name for item in tmp_path.iterdir()) == before_entries


def test_runtime_refuses_removed_replaced_or_hardlinked_registry(tmp_path):
    db_path = tmp_path / "identity.sqlite"
    registry = SqlitePlaybackOwnerRegistry(db_path)
    opened = registry.open_session(**_open_kwargs())
    session = {
        "principal_scope": SCOPE,
        "principal_user_id": USER_ID,
        "session_id": opened.session_id,
    }
    assert registry.read_session(**session).active is True
    saved_bytes = db_path.read_bytes()

    # A hardlink makes the database inode non-exclusive and must fail closed.
    hardlink = tmp_path / "identity-hardlink.sqlite"
    os.link(db_path, hardlink)
    with pytest.raises(PlaybackUnavailableError) as hardlinked:
        registry.read_session(**session)
    assert hardlinked.value.status_code == 503
    hardlink.unlink()
    assert registry.read_session(**session).active is True

    # Replacing the database with a different inode, even with identical
    # contents, is refused by the recorded file identity.  Keep the old inode
    # reachable while creating the replacement so the inode number cannot be
    # immediately reused.
    moved = tmp_path / "identity-moved.sqlite"
    os.replace(db_path, moved)
    db_path.write_bytes(saved_bytes)
    os.chmod(db_path, 0o600)
    assert db_path.stat().st_ino != moved.stat().st_ino
    with pytest.raises(PlaybackUnavailableError) as replaced:
        registry.read_session(**session)
    assert replaced.value.status_code == 503
    assert db_path.read_bytes() == saved_bytes
    db_path.unlink()
    moved.unlink()

    # A removed registry is not recreated by runtime operations (no O_CREAT).
    with pytest.raises(PlaybackUnavailableError) as removed:
        registry.record_event(
            **_event_kwargs(opened, sequence=1, event="playing", position_ms=1),
        )
    assert removed.value.status_code == 503
    assert not db_path.exists()
    assert not Path(f"{db_path}-wal").exists()
    assert not Path(f"{db_path}-shm").exists()
    assert not Path(f"{db_path}-journal").exists()


def test_runtime_rejects_unsafe_sidecars_without_blocking_or_touching_targets(tmp_path):
    db_path = tmp_path / "sidecar.sqlite"
    registry = SqlitePlaybackOwnerRegistry(db_path)
    opened = registry.open_session(**_open_kwargs())
    session = {
        "principal_scope": SCOPE,
        "principal_user_id": USER_ID,
        "session_id": opened.session_id,
    }
    victim = tmp_path / "victim-data"
    victim.write_bytes(b"keep-victim-intact")
    os.chmod(victim, 0o600)

    wal_link = Path(f"{db_path}-wal")
    wal_link.symlink_to(victim)
    with pytest.raises(PlaybackUnavailableError) as symlinked:
        registry.read_session(**session)
    assert symlinked.value.status_code == 503
    assert victim.read_bytes() == b"keep-victim-intact"
    assert wal_link.is_symlink()
    wal_link.unlink()

    shm_link = Path(f"{db_path}-shm")
    os.link(victim, shm_link)
    with pytest.raises(PlaybackUnavailableError) as hardlinked:
        registry.read_session(**session)
    assert hardlinked.value.status_code == 503
    assert victim.read_bytes() == b"keep-victim-intact"
    shm_link.unlink()

    # A FIFO at the rollback-journal path must be rejected without blocking.
    journal_fifo = Path(f"{db_path}-journal")
    os.mkfifo(journal_fifo, 0o600)
    started = time.monotonic()
    with pytest.raises(PlaybackUnavailableError) as fifo:
        registry.read_session(**session)
    assert fifo.value.status_code == 503
    assert time.monotonic() - started < 2.0
    stat_result = journal_fifo.lstat()
    assert stat.S_ISFIFO(stat_result.st_mode)
    journal_fifo.unlink()

    # Once the unsafe sidecars are gone the intact registry still works.
    assert registry.read_session(**session).active is True


def test_runtime_sidecar_check_retries_transient_unlinked_snapshot(
    tmp_path, monkeypatch,
):
    db_path = tmp_path / "sidecar-churn.sqlite"
    registry = SqlitePlaybackOwnerRegistry(db_path)
    opened = registry.open_session(**_open_kwargs())
    session = {
        "principal_scope": SCOPE,
        "principal_user_id": USER_ID,
        "session_id": opened.session_id,
    }
    wal_path = Path(f"{db_path}-wal")
    wal_path.write_bytes(b"")
    os.chmod(wal_path, 0o600)
    target_ino = wal_path.stat().st_ino
    original_fstat = media_playback_sqlite_backend.os.fstat
    injected = False

    def racing_fstat(fd):
        nonlocal injected
        info = original_fstat(fd)
        if not injected and info.st_ino == target_ino:
            injected = True
            return SimpleNamespace(
                st_mode=info.st_mode,
                st_nlink=0,
                st_dev=info.st_dev,
                st_ino=info.st_ino,
            )
        return info

    monkeypatch.setattr(media_playback_sqlite_backend.os, "fstat", racing_fstat)
    assert registry.read_session(**session).active is True
    assert injected is True


def test_threaded_competing_registry_instances_share_process_lock(tmp_path):
    db_path = tmp_path / "threaded-instances.sqlite"
    initializer = SqlitePlaybackOwnerRegistry(db_path)
    registries = [SqlitePlaybackOwnerRegistry(db_path) for _ in range(6)]
    assert len({id(registry) for registry in registries}) == 6
    lock_a = media_playback_sqlite_backend._process_lock_for_path(db_path)
    lock_b = media_playback_sqlite_backend._process_lock_for_path(db_path)
    assert lock_a is lock_b

    barrier = threading.Barrier(len(registries))
    results: list[dict] = [{} for _ in registries]

    def contender(index: int) -> None:
        barrier.wait()
        try:
            opened = registries[index].open_session(**_open_kwargs())
            results[index] = {
                "ok": True,
                "session_id": opened.session_id,
                "generation": opened.generation,
                "lease_token": opened.lease_token,
            }
        except PlaybackConflictError as exc:
            results[index] = {
                "ok": False,
                "error": "PlaybackConflictError",
                "status_code": exc.status_code,
            }
        except Exception as exc:  # pragma: no cover - surfaces lock failures
            results[index] = {
                "ok": False,
                "error": type(exc).__name__,
                "message": str(exc),
            }

    threads = [
        threading.Thread(target=contender, args=(index,))
        for index in range(len(registries))
    ]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join(timeout=30)
        assert not thread.is_alive()
    winners = [item for item in results if item["ok"]]
    conflicts = [item for item in results if not item["ok"]]
    assert len(winners) == 1
    assert winners[0]["generation"] == 1
    assert len(conflicts) == len(registries) - 1
    for item in conflicts:
        assert item["error"] == "PlaybackConflictError"
        assert item["status_code"] == 409

    # A second race with separate owners through distinct instances must all
    # succeed with unique increasing generations and no lost/corrupt state.
    barrier_two = threading.Barrier(len(registries))
    distinct_results: list[dict] = [{} for _ in registries]

    def distinct_contender(index: int) -> None:
        barrier_two.wait()
        try:
            opened = registries[index].open_session(
                **_open_kwargs(owner_id=f"owner:thread-{index}"),
            )
            distinct_results[index] = {
                "ok": True,
                "session_id": opened.session_id,
                "generation": opened.generation,
            }
        except Exception as exc:  # pragma: no cover - surfaces lock failures
            distinct_results[index] = {
                "ok": False,
                "error": type(exc).__name__,
                "message": str(exc),
            }

    distinct_threads = [
        threading.Thread(target=distinct_contender, args=(index,))
        for index in range(len(registries))
    ]
    for thread in distinct_threads:
        thread.start()
    for thread in distinct_threads:
        thread.join(timeout=30)
        assert not thread.is_alive()
    assert all(item.get("ok") for item in distinct_results), distinct_results
    generations = sorted(item["generation"] for item in distinct_results)
    assert generations == list(range(2, 2 + len(registries)))
    assert len({item["session_id"] for item in distinct_results}) == len(registries)

    # Close the original winner so the store remains a valid reference point.
    winner = winners[0]
    initializer.record_event(
        principal_scope=SCOPE,
        principal_user_id=USER_ID,
        session_id=winner["session_id"],
        generation=winner["generation"],
        lease_token=winner["lease_token"],
        sequence=1,
        event="closed",
        position_ms=0,
    )


def test_threaded_instances_and_simultaneous_subprocess_contender_race_owner(
    tmp_path, worker_script,
):
    db_path = tmp_path / "mixed-race.sqlite"
    barrier = tmp_path / "mixed-barrier"
    thread_count = 4
    process_count = 2
    thread_results: list[dict] = [{} for _ in range(thread_count)]

    def contender(index: int) -> None:
        deadline = time.monotonic() + 20.0
        while not barrier.exists():
            if time.monotonic() > deadline:
                thread_results[index] = {
                    "ok": False, "error": "BarrierTimeout",
                }
                return
            time.sleep(0.001)
        try:
            registry = SqlitePlaybackOwnerRegistry(db_path)
            opened = registry.open_session(**_open_kwargs())
            thread_results[index] = {
                "ok": True,
                "session_id": opened.session_id,
                "generation": opened.generation,
                "lease_token": opened.lease_token,
            }
        except PlaybackConflictError as exc:
            thread_results[index] = {
                "ok": False,
                "error": "PlaybackConflictError",
                "status_code": exc.status_code,
            }
        except Exception as exc:  # pragma: no cover - surfaces lock failures
            thread_results[index] = {
                "ok": False,
                "error": type(exc).__name__,
                "message": str(exc),
            }

    threads = [
        threading.Thread(target=contender, args=(index,))
        for index in range(thread_count)
    ]
    for thread in threads:
        thread.start()

    processes = []
    ready_files = []
    for index in range(process_count):
        ready = tmp_path / f"mixed-ready-{index}"
        ready_files.append(ready)
        payload = {
            **_worker_payload(db_path, "open"),
            "barrier": str(barrier),
            "ready": str(ready),
        }
        processes.append(subprocess.Popen(
            [sys.executable, str(worker_script), json.dumps(payload)],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            env=_worker_env(),
            cwd=REPO_ROOT,
        ))

    ready_deadline = time.monotonic() + 10.0
    while not all(path.exists() for path in ready_files):
        assert time.monotonic() < ready_deadline, "subprocess contender did not start"
        assert all(process.poll() is None for process in processes)
        time.sleep(0.005)
    barrier.touch()

    for thread in threads:
        thread.join(timeout=30)
        assert not thread.is_alive()
    process_results = []
    for process in processes:
        stdout, stderr = process.communicate(timeout=30)
        assert process.returncode == 0, (stdout, stderr)
        process_results.append(json.loads(stdout.strip().splitlines()[-1]))

    all_results = thread_results + process_results
    winners = [item for item in all_results if item.get("ok")]
    losers = [item for item in all_results if not item.get("ok")]
    assert len(winners) == 1, all_results
    assert winners[0]["generation"] == 1
    assert len(losers) == thread_count + process_count - 1
    for item in losers:
        assert item.get("error") == "PlaybackConflictError", item
        assert item.get("status_code") == 409
        assert "lease_token" not in json.dumps(item)

    winner = winners[0]
    registry = SqlitePlaybackOwnerRegistry(db_path)
    closed = registry.record_event(
        principal_scope=SCOPE,
        principal_user_id=USER_ID,
        session_id=winner["session_id"],
        generation=winner["generation"],
        lease_token=winner["lease_token"],
        sequence=1,
        event="closed",
        position_ms=0,
    )
    assert closed.state == "closed"
    replacement = registry.open_session(**_open_kwargs())
    assert replacement.generation == winner["generation"] + 1


@pytest.mark.skipif(not hasattr(os, "fork"), reason="fork is required")
def test_process_lock_is_reset_in_forked_child(tmp_path):
    db_path = tmp_path / "fork-lock.sqlite"
    registry = SqlitePlaybackOwnerRegistry(db_path)
    opened = registry.open_session(**_open_kwargs())
    lock = media_playback_sqlite_backend._process_lock_for_path(db_path)
    lock.acquire()
    try:
        read_fd, write_fd = os.pipe()
        pid = os.fork()
        if pid == 0:
            try:
                os.close(read_fd)
                # Both the inherited instance and a fresh instance must avoid
                # deadlocking on the parent's held lock in the child.
                observed = registry.read_session(
                    principal_scope=SCOPE,
                    principal_user_id=USER_ID,
                    session_id=opened.session_id,
                )
                fresh = SqlitePlaybackOwnerRegistry(db_path)
                active = fresh.active_owner_binding(
                    principal_scope=SCOPE,
                    principal_user_id=USER_ID,
                    owner_id=OWNER_ID,
                )
                ok = (
                    observed.active is True
                    and active is not None
                    and active.session_id == opened.session_id
                )
                os.write(write_fd, b"ok" if ok else b"bad")
            except BaseException as exc:  # pragma: no cover - surfaces deadlock/failure
                try:
                    os.write(write_fd, f"{type(exc).__name__}:{exc}".encode())
                except OSError:
                    pass
            finally:
                try:
                    os.close(write_fd)
                except OSError:
                    pass
                os._exit(0)
        os.close(write_fd)
        try:
            readable, _, _ = select.select([read_fd], [], [], 5.0)
            assert readable, "forked child deadlocked on inherited process lock"
            data = os.read(read_fd, 128)
        finally:
            os.close(read_fd)
        waited_pid, status = os.waitpid(pid, 0)
        assert waited_pid == pid
        assert os.WIFEXITED(status) and os.WEXITSTATUS(status) == 0
        assert data == b"ok", data
    finally:
        lock.release()
