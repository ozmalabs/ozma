# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Private one-shot fixture for the playback_write Rust integration test."""

from contextlib import closing
from dataclasses import asdict
import json
from pathlib import Path
import sqlite3
import sys
from tempfile import TemporaryDirectory

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from controller.media_playback import PlaybackError
from controller.media_playback_sqlite import SqlitePlaybackOwnerRegistry


def snapshot(path):
    # Avoid registry reads here: they would run another expiry sweep.
    with closing(sqlite3.connect(f"{path.as_uri()}?mode=ro", uri=True)) as db:
        db.row_factory = sqlite3.Row
        return {
            "meta": dict(db.execute("SELECT * FROM playback_owner_meta").fetchone()),
            "sessions": [
                dict(row) | {"token_digest": row["token_digest"].hex()}
                for row in db.execute(
                    "SELECT * FROM playback_owner_sessions ORDER BY generation"
                )
            ],
        }


def backup(reference, copy):
    copy.touch(mode=0o600, exist_ok=False)
    with closing(sqlite3.connect(reference)) as src, closing(sqlite3.connect(copy)) as dst:
        src.backup(dst)
        dst.execute("PRAGMA application_id=0x4f5a5057")  # synthetic Rust copy only


def acquisitions(directory, exhausted):
    directory.mkdir()
    reference = directory / "python.sqlite"
    copy = directory / "rust.sqlite"
    now = 200.0

    def reopen():
        return SqlitePlaybackOwnerRegistry(reference, ttl_seconds=10, max_sessions=4, clock=lambda: now)

    registry = reopen()
    base = dict(principal_scope="local", principal_user_id="alice", owner_id="screen",
                offer_id="offer", grant_id="grant", encoder_id="enc", destination_id="dest")
    seed = asdict(registry.open_session(**base))
    if exhausted:
        with closing(sqlite3.connect(reference)) as db:
            db.execute("UPDATE playback_owner_meta SET generation=?", ((1 << 63) - 2,))
            db.commit()
    backup(reference, copy)
    steps = []

    def run(at, op="open", **kwargs):
        nonlocal now
        now = float(at)
        request = base | kwargs if op in ("open", "race") else kwargs
        registry = reopen()
        try:
            if op == "event":
                result = registry.record_event(**request).to_dict()
            else:
                result = asdict(registry.open_session(**request))
        except PlaybackError as exc:
            result = dict(status=exc.status_code, message=exc.message)
        steps.append(dict(now=now, op=op, request=request, result=result, persisted=snapshot(reference)))
        return result

    def event(at, lease, name, seq):
        run(at, "event", **lease, principal_scope="local", principal_user_id="alice",
            event=name, sequence=seq, position_ms=seq * 100)

    run(201)  # existing Python lease
    if exhausted:
        run(202, owner_id="last")
        run(210)  # overflow must roll back expiry and replacement fencing
    else:
        winner = run(202, "race", owner_id="second")
        event(203, winner, "playing", 1)
        run(203, owner_id="second")
        event(203, seed, "closed", 1)
        seed = run(203)
        run(204, principal_user_id="bob")
        run(205, principal_scope="remote")
        run(206, owner_id="full")
        event(207, winner, "closed", 2)
        run(208, owner_id="second")  # evicts the only inactive session
        event(209, winner, "playing", 3)
        replacement = run(213, "race")  # seed expires; eviction at capacity
        event(213, seed, "playing", 1)
        event(214, replacement, "heartbeat", 1)
    return dict(copy=str(copy), steps=steps)


def fixture(directory):
    reference = directory / "python.sqlite"
    copy = directory / "rust.sqlite"
    now = 100.0
    registry = SqlitePlaybackOwnerRegistry(reference, ttl_seconds=10, clock=lambda: now)
    viewer = dict(principal_scope="local", principal_user_id="alice")

    def open_owner(owner):
        return asdict(registry.open_session(
            **viewer, owner_id=owner, offer_id="offer", encoder_id="encoder",
            destination_id="screen",
        ))

    older = open_owner("older")
    now = 102.0
    current = open_owner("current")
    renewed = open_owner("renewed")
    failed = open_owner("failed")
    ended = open_owner("ended")
    revoked = open_owner("revoked")
    lost = open_owner("lost")
    backup(reference, copy)

    steps = []

    def step(at, lease, event, sequence=None, position=None, **overrides):
        nonlocal now
        now = float(at)
        request = dict(viewer, **lease)
        request.update(overrides)
        try:
            if event == "invalidate":
                result = registry.invalidate_session(**request)
                request["event"] = event  # test operation, never sent to record_event
            else:
                request.update(event=event, sequence=sequence, position_ms=position)
                result = registry.record_event(**request).to_dict()
        except PlaybackError as exc:
            result = {"status": exc.status_code, "message": exc.message}
        steps.append(dict(now=now, request=request, result=result, persisted=snapshot(reference)))

    step(103, current, "playing", 1, 50)
    step(104, current, "paused", 2, 60, principal_scope="other")
    step(104, current, "paused", 2, 60, principal_user_id="bob", lease_token="wrong")
    step(104, current, "paused", 2, 60, session_id="missing")
    step(104, current, "paused", 2, 60, lease_token=older["lease_token"])
    step(104, current, "paused", 2, 60, generation=older["generation"])
    step(105, current, "seeked", 3, 700)
    step(106, current, "paused", 3, 0)
    step(106, current, "closed", 2, 0)
    step(107, current, "paused", 4, 710)
    step(108, current, "seeked", 5, 200)
    step(109.5, older, "playing", 1, 80)
    step(110, older, "paused", 2, 90)  # expiry sweep rolls back
    step(110, current, "playing", 6, 210)  # commits older's expiry
    step(110, older, "closed", 2, 100)
    step(111, current, "closed", 7, 220)
    step(111, current, "playing", 8, 230)
    step(111, renewed, "playing", 1, 350)
    step(111.25, renewed, "heartbeat", 2, 999, principal_user_id="bob")
    step(111.25, renewed, "heartbeat", 2, 999, principal_scope="other")
    step(111.25, renewed, "heartbeat", 2, 999, lease_token=current["lease_token"])
    step(111.5, renewed, "heartbeat", 2, 999)
    step(111.5, failed, "failed", 1, 51)
    step(111.5, failed, "heartbeat", 2, 52)
    step(111.5, ended, "ended", 1, 61)
    step(111.5, ended, "heartbeat", 2, 62)
    step(111.5, lost, "lost", 1, 71)
    step(111.5, lost, "heartbeat", 2, 72)
    step(111.5, revoked, "invalidate", principal_user_id="bob")
    step(111.5, revoked, "invalidate", lease_token=current["lease_token"])
    step(111.5, revoked, "invalidate", generation=current["generation"])
    step(111.5, revoked, "invalidate")
    step(111.5, revoked, "heartbeat", 1, 0)
    step(112, renewed, "invalidate", principal_user_id="bob")  # commits sweep
    step(113, renewed, "heartbeat", 2, 999)  # duplicate past original TTL
    step(114, renewed, "paused", 3, 360)
    step(121.5, renewed, "heartbeat", 4, 999)
    step(122, renewed, "heartbeat", 5, 999)
    return dict(copy=str(copy), steps=steps, acquisitions=[
        acquisitions(directory / "owners", False), acquisitions(directory / "limit", True),
    ])


if __name__ == "__main__":
    if len(sys.argv) != 1 or sys.stdin.readline() != "fixture\n":
        raise SystemExit("run via cargo test --test playback_write")
    with TemporaryDirectory(prefix="ozma-playback-write-") as tmp:
        data = fixture(Path(tmp).resolve())
        print(json.dumps(data), flush=True)
        if sys.stdin.readline() == "verify\n":
            for trace in data["acquisitions"]:
                # Exercise the real registry's schema, binding and row validation.
                path = Path(trace["copy"])
                now = trace["steps"][-1]["now"]
                registry = SqlitePlaybackOwnerRegistry(
                    path, ttl_seconds=10, max_sessions=4, clock=lambda: now
                )
                latest = snapshot(path)["sessions"][-1]
                state = registry.read_session(
                    principal_scope="local", principal_user_id="alice",
                    session_id=latest["session_id"],
                )
                if not state.active or state.generation != latest["generation"]:
                    raise RuntimeError("Python could not resume the Rust lease")
