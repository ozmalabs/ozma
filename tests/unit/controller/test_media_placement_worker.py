from __future__ import annotations

import json
from datetime import datetime, timezone
import sys
from types import SimpleNamespace

import pytest

from controller.media_index import MediaIndex
from controller.media_placement_worker import (
    _existing_media_index, execute_planned_batch, main, reconcile_capacity,
    recover_batch, recover_eviction_batch,
)
from controller.media_placement import PlacementError, PlacementJobState


def test_recovery_batch_reports_empty_database(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")

    assert recover_batch(
        index, older_than_seconds=60, batch_size=10,
        now=datetime(2026, 12, 12, tzinfo=timezone.utc),
    ) == {"examined": 0, "copied": 0, "failed": 0, "still_copying": 0}


def test_execution_batch_reports_copies_and_failures_without_stopping(tmp_path, monkeypatch):
    class FakeIndex:
        def list_planned_placement_jobs(self, *, limit):
            assert limit == 10
            return [SimpleNamespace(job_id="copy-1"), SimpleNamespace(job_id="copy-2")]

    def execute(_index, job_id):
        if job_id == "copy-2":
            raise PlacementError("grant expired")
        return SimpleNamespace(state=PlacementJobState.copied)

    monkeypatch.setattr("controller.media_placement_worker.run_placement_copy", execute)

    assert execute_planned_batch(FakeIndex(), batch_size=10) == {
        "examined": 2, "copied": 1, "failed": 1, "still_copying": 0,
    }


def test_worker_recovers_durable_evictions_and_continues_after_a_busy_reader(tmp_path, monkeypatch):
    class FakeIndex:
        def list_evicting_placement_jobs(self, *, limit):
            assert limit == 10
            return [SimpleNamespace(job_id="evict-1"), SimpleNamespace(job_id="evict-2")]

    def evict(index, job_id):
        assert isinstance(index, FakeIndex)
        if job_id == "evict-1":
            raise PlacementError("active reader")
        return SimpleNamespace(state=PlacementJobState.evicted)

    monkeypatch.setattr("controller.media_placement_worker.evict_verified_placement_copy", evict)

    assert recover_eviction_batch(FakeIndex(), batch_size=10) == {
        "examined": 2, "evicted": 1, "failed": 1,
    }


def test_worker_requires_existing_initialized_media_database(tmp_path):
    path = tmp_path / "catalog.sqlite"
    with pytest.raises(ValueError, match="unavailable or invalid"):
        _existing_media_index(path)

    MediaIndex(path)
    assert _existing_media_index(path) == path.resolve()


def test_worker_rejects_database_symlink(tmp_path):
    path = tmp_path / "catalog.sqlite"
    MediaIndex(path)
    alias = tmp_path / "catalog-link.sqlite"
    alias.symlink_to(path)

    with pytest.raises(ValueError, match="existing regular file"):
        _existing_media_index(alias)


def test_worker_reconciles_configured_capacity_without_reporting_paths(tmp_path):
    root = tmp_path / "media"
    root.mkdir()
    (root / "existing.mkv").write_bytes(b"existing")
    index = MediaIndex(tmp_path / "catalog.sqlite")
    index.configure_placement_capacity(root, capacity_bytes=100)

    result = reconcile_capacity(index, root)

    assert result["observed_unmanaged_bytes"] == 8
    assert result["observed_file_count"] == 1
    assert result["available_bytes"] == 92


def test_worker_cli_runs_one_shot_capacity_reconciliation(tmp_path, monkeypatch, capsys):
    root = tmp_path / "media"
    root.mkdir()
    (root / "existing.mkv").write_bytes(b"existing")
    database = tmp_path / "catalog.sqlite"
    index = MediaIndex(database)
    index.configure_placement_capacity(root, capacity_bytes=100)
    monkeypatch.setattr(sys, "argv", [
        "media_placement_worker", "--database", str(database),
        "--reconcile-capacity-root", str(root),
    ])

    main()

    output = capsys.readouterr().out
    result = json.loads(output)
    assert result["capacity_inventory"] == "complete"
    assert result["observed_unmanaged_bytes"] == 8
    assert str(root) not in output


def test_worker_cli_plans_enabled_policies_once(tmp_path, monkeypatch, capsys):
    database = tmp_path / "catalog.sqlite"
    MediaIndex(database)
    runtime_index = MediaIndex(database)
    adapter = object()
    monkeypatch.setattr(sys, "argv", [
        "media_placement_worker", "--database", str(database), "--plan-policies",
    ])
    monkeypatch.setattr(
        "controller.media_placement_worker.configured_runtime",
        lambda: (runtime_index, adapter, "viewer-scope", "viewer-user"),
    )

    async def plan(index, selected_adapter, *, principal_scope):
        assert index.path == database
        assert selected_adapter is adapter
        assert principal_scope == "viewer-scope"
        return (object(), object())

    monkeypatch.setattr("controller.media_placement_worker.plan_enabled_working_sets", plan)

    main()

    output_text = capsys.readouterr().out
    output = json.loads(output_text)
    assert output["planned"] == 2
    assert "execution" not in output
    assert "viewer-scope" not in output_text


def test_worker_watch_mode_refreshes_policy_then_executes_each_poll(tmp_path, monkeypatch, capsys):
    database = tmp_path / "catalog.sqlite"
    MediaIndex(database)
    runtime_index = MediaIndex(database)
    adapter = object()
    monkeypatch.setattr(sys, "argv", [
        "media_placement_worker", "--database", str(database), "--watch",
        "--poll-seconds", "10", "--plan-policies", "--execute-planned",
    ])
    monkeypatch.setattr(
        "controller.media_placement_worker.configured_runtime",
        lambda: (runtime_index, adapter, "viewer-scope", "viewer-user"),
    )
    planned = []
    executed = []

    async def plan(index, selected_adapter, *, principal_scope):
        assert index.path == database
        assert selected_adapter is adapter
        assert principal_scope == "viewer-scope"
        planned.append(True)
        return (object(),)

    def execute(index, *, batch_size):
        assert isinstance(index, MediaIndex)
        assert batch_size == 100
        executed.append(True)
        return {"examined": 1, "copied": 1, "failed": 0, "still_copying": 0}

    monkeypatch.setattr("controller.media_placement_worker.plan_enabled_working_sets", plan)
    monkeypatch.setattr("controller.media_placement_worker.execute_planned_batch", execute)
    monkeypatch.setattr(
        "controller.media_placement_worker.time.sleep",
        lambda _seconds: (_ for _ in ()).throw(KeyboardInterrupt),
    )

    with pytest.raises(KeyboardInterrupt):
        main()

    output_text = capsys.readouterr().out
    report = json.loads(output_text.splitlines()[-1])
    assert planned == [True]
    assert executed == [True]
    assert report["planned"] == 1
    assert report["execution"]["copied"] == 1
    assert "viewer-scope" not in output_text


def test_worker_watch_mode_runs_capacity_scan_with_recovery_poll(tmp_path, monkeypatch, capsys):
    root = tmp_path / "media"
    root.mkdir()
    (root / "existing.mkv").write_bytes(b"existing")
    database = tmp_path / "catalog.sqlite"
    index = MediaIndex(database)
    index.configure_placement_capacity(root, capacity_bytes=100)
    monkeypatch.setattr(sys, "argv", [
        "media_placement_worker", "--database", str(database), "--watch",
        "--poll-seconds", "10", "--reconcile-capacity-root", str(root),
        "--inventory-interval-seconds", "60",
    ])

    def stop_after_first_poll(_seconds):
        raise KeyboardInterrupt

    monkeypatch.setattr("controller.media_placement_worker.time.sleep", stop_after_first_poll)
    with pytest.raises(KeyboardInterrupt):
        main()

    output_lines = capsys.readouterr().out.splitlines()
    assert json.loads(output_lines[0])["capacity_inventory"] == "complete"
    assert json.loads(output_lines[1])["examined"] == 0
