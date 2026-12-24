from __future__ import annotations

import json
import os
from pathlib import Path
import stat

import pytest

from scripts import qualify_media_rollback as rollback

pytestmark = pytest.mark.unit


def _valid_snapshot(tmp_path: Path) -> Path:
    index = rollback.MediaIndex(tmp_path / "index.sqlite")
    return index.backup(tmp_path / "backup.sqlite")


def test_private_root_guard_rejects_live_production_public_and_symlink_paths(tmp_path):
    private = tmp_path / "private"
    private.mkdir(mode=0o700)
    os.chmod(private, 0o700)
    assert rollback.validate_isolated_directory(private, "test root") == private

    public = tmp_path / "public"
    public.mkdir(mode=0o755)
    os.chmod(public, 0o755)
    with pytest.raises(rollback.RollbackRehearsalError, match="private"):
        rollback.validate_isolated_directory(public, "test root")

    link = tmp_path / "link"
    link.symlink_to(private, target_is_directory=True)
    with pytest.raises(rollback.RollbackRehearsalError, match="real, non-symlink"):
        rollback.validate_isolated_directory(link, "test root")

    file_path = tmp_path / "file"
    file_path.write_text("not a directory", encoding="utf-8")
    os.chmod(file_path, 0o600)
    with pytest.raises(rollback.RollbackRehearsalError, match="real, non-symlink"):
        rollback.validate_isolated_directory(file_path, "test root")

    for production in (
        Path("/etc/ozma/rollback-should-not-exist"),
        Path("/etc/ozma-media/rollback-should-not-exist"),
        Path("/var/lib/ozma/rollback-should-not-exist"),
        Path("/var/lib/ozma-media/rollback-should-not-exist"),
        Path.home() / ".config" / "ozma" / "rollback-should-not-exist",
        rollback.REPO_ROOT / "controller",
    ):
        with pytest.raises(rollback.RollbackRehearsalError, match="live or production"):
            rollback.validate_isolated_directory(production, "test root")


def test_isolated_child_environment_strips_ambient_provider_and_proxy_settings(monkeypatch):
    monkeypatch.setenv("OZMA_JELLYFIN_URL", "https://provider.example.invalid")
    monkeypatch.setenv("OZMA_JELLYFIN_API_KEY", "must-not-reach-child")
    monkeypatch.setenv("HTTP_PROXY", "http://proxy.example.invalid:8080")
    monkeypatch.setenv("HTTPS_PROXY", "http://proxy.example.invalid:8080")

    env = rollback._isolated_env()

    assert not any(key.startswith("OZMA_") for key in env)
    assert "HTTP_PROXY" not in env and "HTTPS_PROXY" not in env
    assert env["NO_PROXY"] == "127.0.0.1,localhost,::1"
    assert "must-not-reach-child" not in repr(env)


def test_private_env_rewrite_is_atomic_private_and_rejects_public_files(tmp_path):
    env_path = tmp_path / "media.env"
    env_path.write_text(
        "OZMA_API_HOST=127.0.0.1\nOZMA_MEDIA_INDEX_PATH=/old/index.sqlite\n",
        encoding="utf-8",
    )
    os.chmod(env_path, 0o600)
    rollback._write_private_env_rewrite(
        env_path,
        replace_key="OZMA_MEDIA_INDEX_PATH",
        replacement="/new/restored.sqlite",
        new_path=env_path,
    )
    assert stat.S_IMODE(env_path.stat().st_mode) == 0o600
    text = env_path.read_text(encoding="utf-8")
    assert "OZMA_MEDIA_INDEX_PATH=/new/restored.sqlite\n" in text
    assert "/old/index.sqlite" not in text
    assert not list(tmp_path.glob(".media.env-*"))

    os.chmod(env_path, 0o644)
    with pytest.raises(rollback.RollbackRehearsalError, match="private"):
        rollback._write_private_env_rewrite(
            env_path,
            replace_key="OZMA_MEDIA_INDEX_PATH",
            replacement="/other.sqlite",
            new_path=env_path,
        )
    assert stat.S_IMODE(env_path.stat().st_mode) == 0o644


def test_real_restore_path_accepts_private_snapshot_and_rejects_bad_candidates(tmp_path):
    backup = _valid_snapshot(tmp_path)

    restored = tmp_path / "restored.sqlite"
    completed = rollback._run_restore(rollback.RESTORE_SCRIPT, backup, restored)
    assert completed.returncode == 0
    assert "Restored media index" in completed.stdout
    assert restored.is_file()
    assert stat.S_IMODE(restored.stat().st_mode) == 0o600

    corrupt_source = tmp_path / "corrupt.sqlite"
    corrupt_source.write_bytes(backup.read_bytes()[:128])
    os.chmod(corrupt_source, 0o600)
    corrupt_destination = tmp_path / "corrupt-restored.sqlite"
    corrupt = rollback._run_restore(rollback.RESTORE_SCRIPT, corrupt_source, corrupt_destination)
    assert corrupt.returncode != 0
    assert not corrupt_destination.exists()

    public_source = tmp_path / "public.sqlite"
    public_source.write_bytes(backup.read_bytes())
    os.chmod(public_source, 0o644)
    public_destination = tmp_path / "public-restored.sqlite"
    public = rollback._run_restore(rollback.RESTORE_SCRIPT, public_source, public_destination)
    assert public.returncode != 0
    assert not public_destination.exists()

    existing_destination = tmp_path / "existing.sqlite"
    existing_destination.write_bytes(b"do not overwrite")
    os.chmod(existing_destination, 0o600)
    existing = rollback._run_restore(rollback.RESTORE_SCRIPT, backup, existing_destination)
    assert existing.returncode != 0
    assert existing_destination.read_bytes() == b"do not overwrite"

    symlink_source = tmp_path / "symlink.sqlite"
    symlink_source.symlink_to(backup)
    symlink_destination = tmp_path / "symlink-restored.sqlite"
    symlink_result = rollback._run_restore(rollback.RESTORE_SCRIPT, symlink_source, symlink_destination)
    assert symlink_result.returncode != 0
    assert not symlink_destination.exists()


def test_rehearsal_qualifies_python_local_rollback_and_scope_boundaries(tmp_path):
    report = rollback.run_rehearsal(tmp_parent=tmp_path)

    assert report["ok"] is True
    assert report["schema"] == rollback.REPORT_SCHEMA
    assert report["scope"] == "python-local-recovery-only"
    assert report["rust_cutover_signoff"] is False
    assert report["python_single_owner"] is True
    assert report["live_calls"] is False
    assert report["provider_configured"] is False
    assert report["baseline_progress_ms"] == rollback.BASELINE_POSITION_MS
    assert report["candidate_progress_ms"] == rollback.CANDIDATE_POSITION_MS
    assert report["restored_progress_ms"] == rollback.BASELINE_POSITION_MS
    assert report["restored_progress_ms"] != report["candidate_progress_ms"]
    assert report["restored_duration_ms"] == rollback.PROGRESS_DURATION_MS
    assert report["restored_progress_watched"] is False
    assert report["restored_progress_timestamp_preserved"] is True
    assert report["single_python_owner_before"] == 1
    assert report["single_python_owner_after"] == 1
    assert report["old_pid_replaced"] is True
    assert report["backup_integrity"] == "ok"
    assert report["backup_mode"] == "0600"
    assert report["backup_progress_ms"] == rollback.BASELINE_POSITION_MS
    assert report["backup_active_grants"] == 1
    assert report["controlled_candidate_failure"] is True
    assert report["candidate_snapshot_restore_rejected"] is True
    assert report["candidate_service_start_rejected"] is True
    assert report["candidate_state_present_before_rollback"] is True
    assert report["candidate_state_absent_after_rollback"] is True
    assert report["restore_tool"] == "scripts/media_migration_restore.py"
    assert report["restore_integrity"] == "ok"
    assert report["restore_destination_private"] is True
    assert report["old_lease_event_status"] == 404
    assert report["old_lease_read_status"] == 404
    assert report["old_lease_value_not_reflected"] is True
    assert report["fresh_owner_lease_opened"] is True
    assert report["fresh_owner_lease_generation"] == 1
    assert all(report["checks"].values())
    assert all(report["grant_boundaries"].values())
    assert report["cleanup"] == {
        "cleanup_ok": True,
        "forced": False,
        "remaining_pids": [],
        "stop_ok": True,
        "temporary_root_removed": True,
    }

    serialized = json.dumps(report)
    assert str(tmp_path) not in serialized
    assert "lease_token" not in serialized
    assert "password" not in serialized.casefold()
    assert "secret" not in serialized.casefold()


@pytest.mark.parametrize("stage", ["after_setup", "after_baseline", "after_restart"])
def test_fault_injection_always_stops_the_owner_and_removes_the_temp_root(tmp_path, stage):
    observed: dict = {}

    def inject(stage_name: str, state: dict) -> None:
        if stage_name != stage:
            return
        observed.update(state)
        observed["pids"] = rollback._managed_service_pids(Path(state["env_file"]))
        raise RuntimeError("injected rehearsal failure")

    with pytest.raises(RuntimeError, match="injected rehearsal failure"):
        rollback.run_rehearsal(tmp_parent=tmp_path, fault_hook=inject)

    assert "temp_root" in observed
    temp_root = Path(observed["temp_root"])
    service_root = Path(observed["service_root"])
    env_file = Path(observed["env_file"])
    assert not temp_root.exists()
    assert not service_root.exists()
    assert rollback._managed_service_pids(env_file) == []
    for pid in observed.get("pids", []):
        assert not rollback._pid_alive(pid)
    if stage in {"after_baseline", "after_restart"}:
        assert observed["pids"]


def test_cli_rejects_forbidden_tmp_parent_without_creating_anything(tmp_path, capsys):
    link = tmp_path / "controller-link"
    link.symlink_to(rollback.REPO_ROOT / "controller", target_is_directory=True)

    code = rollback.main(["--tmp-parent", str(link)])
    output = json.loads(capsys.readouterr().out)

    assert code == 1
    assert output["ok"] is False
    assert output["schema"] == rollback.REPORT_SCHEMA
    assert output["scope"] == "python-local-recovery-only"
    assert output["rust_cutover_signoff"] is False
    assert "live or production" in output["error"]
    assert not list(tmp_path.glob("ozma-media-rollback-*"))
