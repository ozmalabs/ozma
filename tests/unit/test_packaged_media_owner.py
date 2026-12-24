from __future__ import annotations

import fcntl
import json
import os
from pathlib import Path
import select
import shutil
import socket
import stat
import subprocess
import sys
import time

import pytest

REPO_ROOT = Path(__file__).resolve().parents[2]
SERVICE_SCRIPT = REPO_ROOT / "scripts" / "ozma_media_service.py"

import importlib.util

_SPEC = importlib.util.spec_from_file_location("ozma_media_service", SERVICE_SCRIPT)
assert _SPEC is not None and _SPEC.loader is not None
service = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(service)
pytestmark = pytest.mark.unit


_HOLDER_SOURCE = """\
import importlib.util
from pathlib import Path
import sys

spec = importlib.util.spec_from_file_location("ozma_media_service", Path(sys.argv[1]))
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)
with module._service_owner_lock(Path(sys.argv[2])) as fd:
    print(f"READY {fd}", flush=True)
    sys.stdin.readline()
"""

_OPERATION_HOLDER_SOURCE = """\
import importlib.util
from pathlib import Path
import sys

spec = importlib.util.spec_from_file_location("ozma_media_service", Path(sys.argv[1]))
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)
with module._service_operation_lock(Path(sys.argv[2]), timeout=5.0) as fd:
    print(f"READY {fd}", flush=True)
    sys.stdin.readline()
"""


def _free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def _setup_root(tmp_path: Path, **kwargs):
    root = tmp_path / "media-service"
    port = kwargs.pop("port", _free_port())
    result = service.setup_service(root, port=port, **kwargs)
    return root, port, result


def _subprocess_env(root: Path) -> dict[str, str]:
    return service._base_tool_env(root, {})


def _open_fd_count() -> int:
    return len(os.listdir("/proc/self/fd"))


def _spawn_script_holder(
    tmp_path: Path, root: Path, source: str, filename: str,
) -> subprocess.Popen[str]:
    holder = tmp_path / filename
    holder.write_text(source, encoding="utf-8")
    process = subprocess.Popen(
        [sys.executable, str(holder), str(SERVICE_SCRIPT), str(root)],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        env=_subprocess_env(root),
    )
    deadline = time.monotonic() + 20.0
    while time.monotonic() < deadline:
        readable, _, _ = select.select([process.stdout], [], [], 0.2)
        if readable:
            line = process.stdout.readline()
            if line.startswith("READY "):
                return process
            break
        if process.poll() is not None:
            break
    process.kill()
    _stdout, stderr = process.communicate(timeout=5)
    raise AssertionError(f"lock holder failed to start: {stderr}")


def _spawn_holder(tmp_path: Path, root: Path) -> subprocess.Popen[str]:
    return _spawn_script_holder(
        tmp_path, root, _HOLDER_SOURCE, "owner_lock_holder.py",
    )


def _spawn_operation_holder(tmp_path: Path, root: Path) -> subprocess.Popen[str]:
    return _spawn_script_holder(
        tmp_path, root, _OPERATION_HOLDER_SOURCE, "operation_lock_holder.py",
    )


def _release_holder(process: subprocess.Popen[str]) -> None:
    if process.poll() is not None:
        return
    assert process.stdin is not None
    process.stdin.write("release\n")
    process.stdin.flush()
    process.wait(timeout=10)


def _kill_process(process: subprocess.Popen[str]) -> None:
    if process.poll() is None:
        process.kill()
    process.wait(timeout=10)


def _wait_for_health(root: Path, process: subprocess.Popen[str], timeout: float = 30.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if process.poll() is not None:
            stdout, stderr = process.communicate(timeout=5)
            raise AssertionError(
                f"foreground run exited early ({process.returncode}): {stdout}\n{stderr}"
            )
        health = service.health_service(root, timeout=1.0)
        if health.get("ok"):
            return
        time.sleep(0.2)
    process.kill()
    stdout, stderr = process.communicate(timeout=5)
    raise AssertionError(f"foreground run did not become healthy: {stdout}\n{stderr}")


def _make_synthetic_video(path: Path, *, duration: int = 1) -> None:
    ffmpeg = shutil.which("ffmpeg")
    if ffmpeg is None or shutil.which("ffprobe") is None:
        pytest.skip("FFmpeg and ffprobe are required for synthetic media tests")
    path.parent.mkdir(parents=True, exist_ok=True)
    subprocess.run([
        ffmpeg, "-hide_banner", "-loglevel", "error", "-nostdin",
        "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=12",
        "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
        "-t", str(duration), "-c:v", "libx264", "-preset", "ultrafast",
        "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "64k",
        "-movflags", "+faststart", "-y", str(path),
    ], check=True, capture_output=True, timeout=60)


def test_owner_lock_uses_private_root_directory_fd_and_releases_without_leaks(tmp_path):
    root, _port, _result = _setup_root(tmp_path)
    entries_before = sorted(path.name for path in root.iterdir())
    fds_before = _open_fd_count()

    with service._service_owner_lock(root) as fd:
        locked = os.fstat(fd)
        assert stat.S_ISDIR(locked.st_mode)
        assert locked.st_ino == root.lstat().st_ino
        assert fcntl.fcntl(fd, fcntl.F_GETFD) & fcntl.FD_CLOEXEC
        with pytest.raises(service.ServiceError, match="already running"):
            service._acquire_service_owner_lock(root)
        with pytest.raises(service.ServiceError, match="already running"):
            service._check_service_owner_lock_available(root)
    with pytest.raises(OSError):
        os.fstat(fd)
    assert sorted(path.name for path in root.iterdir()) == entries_before

    with service._service_owner_lock(root) as fd_again:
        assert os.fstat(fd_again).st_ino == root.lstat().st_ino
    with pytest.raises(OSError):
        os.fstat(fd_again)
    assert _open_fd_count() == fds_before


def test_owner_lock_rejects_symlink_public_missing_and_changed_roots_without_fd_leak(tmp_path):
    root, _port, _result = _setup_root(tmp_path)
    fds_before = _open_fd_count()

    missing = tmp_path / "missing-service-root"
    with pytest.raises(service.ServiceError, match="unavailable"):
        service._acquire_service_owner_lock(missing)

    symlink = tmp_path / "service-root-link"
    symlink.symlink_to(root, target_is_directory=True)
    with pytest.raises(service.ServiceError, match="symlink"):
        service._acquire_service_owner_lock(symlink)

    regular_file = tmp_path / "not-a-directory"
    regular_file.write_text("x", encoding="utf-8")
    with pytest.raises(service.ServiceError):
        service._acquire_service_owner_lock(regular_file)

    os.chmod(root, 0o755)
    try:
        with pytest.raises(service.ServiceError, match="not private"):
            service._acquire_service_owner_lock(root)
    finally:
        os.chmod(root, 0o700)

    other = tmp_path / "other-private-root"
    other.mkdir(mode=0o700)
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC
    other_fd = os.open(other, flags)
    try:
        with pytest.raises(service.ServiceError, match="changed"):
            service._verify_private_service_root_fd(other_fd, root)
    finally:
        os.close(other_fd)

    assert _open_fd_count() == fds_before
    with service._service_owner_lock(root):
        pass


def test_two_real_owner_processes_exclude_same_root_across_kill_reopen_and_release(tmp_path):
    root, _port, _result = _setup_root(tmp_path)
    alternate_env = tmp_path / "alternate-media.env"
    alternate_env.write_text(
        (root / "media.env").read_text(encoding="utf-8").replace(
            f"OZMA_API_PORT={_port}", f"OZMA_API_PORT={_free_port()}",
        ),
        encoding="utf-8",
    )
    os.chmod(alternate_env, 0o600)

    holder = _spawn_holder(tmp_path, root)
    try:
        contender = subprocess.run(
            [
                sys.executable, str(SERVICE_SCRIPT), "run",
                "--root", str(root), "--env-file", str(alternate_env),
            ],
            capture_output=True,
            text=True,
            env=_subprocess_env(root),
            timeout=30,
        )
        assert contender.returncode != 0
        error = json.loads(contender.stderr.strip())
        assert error["ok"] is False
        assert "already running" in error["error"]

        started = service.start_service(root, timeout=5)
        assert started["ok"] is False
        assert "already running" in started["error"]
        assert not (root / "run" / "controller.pid").exists()
    finally:
        _release_holder(holder)
    assert holder.returncode == 0

    with service._service_owner_lock(root) as fd:
        assert os.fstat(fd).st_ino == root.lstat().st_ino

    killed_holder = _spawn_holder(tmp_path, root)
    _kill_process(killed_holder)
    assert killed_holder.returncode != 0
    with service._service_owner_lock(root):
        pass


def test_real_foreground_run_blocks_second_run_and_force_setup(tmp_path):
    root, port, _result = _setup_root(tmp_path)
    alternate_port = _free_port()
    alternate_env = tmp_path / "alternate-media.env"
    alternate_env.write_text(
        (root / "media.env").read_text(encoding="utf-8").replace(
            f"OZMA_API_PORT={port}", f"OZMA_API_PORT={alternate_port}",
        ),
        encoding="utf-8",
    )
    os.chmod(alternate_env, 0o600)
    original_env = (root / "media.env").read_text(encoding="utf-8")

    owner = subprocess.Popen(
        [sys.executable, str(SERVICE_SCRIPT), "run", "--root", str(root)],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        env=_subprocess_env(root),
    )
    try:
        _wait_for_health(root, owner)
        contender = subprocess.run(
            [
                sys.executable, str(SERVICE_SCRIPT), "run",
                "--root", str(root), "--env-file", str(alternate_env),
            ],
            capture_output=True,
            text=True,
            env=_subprocess_env(root),
            timeout=30,
        )
        assert contender.returncode != 0
        error = json.loads(contender.stderr.strip())
        assert error["ok"] is False
        assert "already running" in error["error"]
        assert service._free_port("127.0.0.1", alternate_port)[0]

        forced = subprocess.run(
            [
                sys.executable, str(SERVICE_SCRIPT), "setup",
                "--root", str(root), "--port", str(alternate_port), "--force",
            ],
            capture_output=True,
            text=True,
            env=_subprocess_env(root),
            timeout=30,
        )
        assert forced.returncode != 0
        forced_error = json.loads(forced.stderr.strip())
        assert forced_error["ok"] is False
        assert "already running" in forced_error["error"]
        assert (root / "media.env").read_text(encoding="utf-8") == original_env
        assert service.health_service(root, timeout=5)["ok"] is True
    finally:
        if owner.poll() is None:
            owner.terminate()
            try:
                owner.communicate(timeout=15)
            except subprocess.TimeoutExpired:
                owner.kill()
                owner.communicate(timeout=5)
    assert service._free_port("127.0.0.1", port)[0]
    with service._service_owner_lock(root):
        pass


def test_scan_backup_and_shared_playback_config_are_not_blocked_by_owner_lock(tmp_path):
    root, _port, result = _setup_root(tmp_path, shared_playback=True)
    assert result["config"]["shared_playback_enabled"] is True
    _make_synthetic_video(root / "media" / "Owner Lock Clip.mp4")
    scanned = service.scan_library(root)
    assert scanned["ok"] is True

    holder = _spawn_holder(tmp_path, root)
    try:
        rescanned = service.scan_library(root)
        assert rescanned["ok"] is True
        backup = service.backup_service(root, include_config=True)
        assert backup["ok"] is True
        assert Path(backup["backup"]).is_file()
        assert Path(backup["config_backup"]).is_file()
        validation = service.validate_service(root)
        assert validation["ok"] is True, validation
        env = service._read_env_file(root / "media.env")
        assert env["OZMA_MEDIA_PLAYBACK_DB"] == str(root / "state" / "media-playback.sqlite")
    finally:
        _release_holder(holder)


def test_owner_lock_is_scoped_to_each_isolated_root(tmp_path):
    first_root, _first_port, _first_result = _setup_root(tmp_path / "first")
    second_root, _second_port, _second_result = _setup_root(tmp_path / "second")
    with service._service_owner_lock(first_root) as first_fd:
        with service._service_owner_lock(second_root) as second_fd:
            assert os.fstat(first_fd).st_ino != os.fstat(second_fd).st_ino


def test_normal_setup_uses_root_lock_and_does_not_rewrite_under_owner(tmp_path):
    root, _port, _result = _setup_root(tmp_path)
    original = (root / "media.env").read_text(encoding="utf-8")

    holder = _spawn_holder(tmp_path, root)
    try:
        with pytest.raises(service.ServiceError, match="already running"):
            service.setup_service(root)
        assert (root / "media.env").read_text(encoding="utf-8") == original
    finally:
        _release_holder(holder)

    unchanged = service.setup_service(root)
    assert unchanged["ok"] is True
    assert unchanged["action"] == "unchanged"
    assert (root / "media.env").read_text(encoding="utf-8") == original


def test_pid_cleanup_only_removes_matching_owner(tmp_path):
    root, _port, _result = _setup_root(tmp_path)
    pid_path = root / "run" / "controller.pid"
    service.write_private_file(
        pid_path,
        json.dumps({
            "pid": 424242,
            "marker": "winner-marker",
            "entrypoint": str(SERVICE_SCRIPT),
            "env_file": str(root / "media.env"),
            "host": "127.0.0.1",
            "port": 17480,
            "started_at": "2026-01-01T00:00:00Z",
        }).encode("utf-8"),
    )
    assert service._remove_pid_file(
        root, expected_pid=424242, expected_marker="loser-marker",
    ) is False
    assert json.loads(pid_path.read_text(encoding="utf-8"))["marker"] == "winner-marker"
    assert service._remove_pid_file(
        root, expected_pid=111111, expected_marker="winner-marker",
    ) is False
    assert pid_path.exists()
    assert service._remove_pid_file(
        root, expected_pid=424242, expected_marker="winner-marker",
    ) is True
    assert not pid_path.exists()


def test_simultaneous_cli_starts_serialize_pid_publication_and_cli_stop_works(tmp_path):
    root, port, _result = _setup_root(tmp_path)
    env = _subprocess_env(root)
    processes = [
        subprocess.Popen(
            [
                sys.executable, str(SERVICE_SCRIPT), "start",
                "--root", str(root), "--timeout", "30",
            ],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            env=env,
        )
        for _ in range(2)
    ]
    results: list[dict] = []
    try:
        for process in processes:
            stdout, stderr = process.communicate(timeout=60)
            assert process.returncode == 0, f"{stdout}\n{stderr}"
            results.append(json.loads(stdout))

        assert all(result["ok"] for result in results), results
        assert all(result["running"] for result in results), results
        pids = {result.get("pid") for result in results}
        assert len(pids) == 1, results
        pid = next(iter(pids))
        assert isinstance(pid, int) and pid > 1
        assert sum(bool(result.get("already_running")) for result in results) == 1
        pid_payload = json.loads(
            (root / "run" / "controller.pid").read_text(encoding="utf-8")
        )
        assert pid_payload["pid"] == pid
        assert service._pid_alive(pid_payload)
        assert service.health_service(root, timeout=5)["ok"] is True

        stopped = subprocess.run(
            [sys.executable, str(SERVICE_SCRIPT), "stop", "--root", str(root)],
            capture_output=True,
            text=True,
            env=env,
            timeout=30,
        )
        assert stopped.returncode == 0, stopped.stderr
        stop_result = json.loads(stopped.stdout)
        assert stop_result["ok"] is True
        assert stop_result["stopped"] is True
        assert stop_result["pid"] == pid
        assert not (root / "run" / "controller.pid").exists()
        assert not service._pid_alive(pid_payload)
        assert service._free_port("127.0.0.1", port)[0]
        with service._service_owner_lock(root):
            pass
    finally:
        if (root / "run" / "controller.pid").exists():
            subprocess.run(
                [sys.executable, str(SERVICE_SCRIPT), "stop", "--root", str(root)],
                capture_output=True,
                text=True,
                env=env,
                timeout=30,
            )
        for process in processes:
            if process.poll() is None:
                process.kill()
                process.wait(timeout=5)


def test_run_foreground_checks_owner_lock_before_validation_and_releases_on_failure(
    tmp_path, capsys,
):
    root, _port, _result = _setup_root(tmp_path)
    env_path = root / "media.env"
    original = env_path.read_text(encoding="utf-8")
    env_path.write_text(
        "\n".join(
            line for line in original.splitlines()
            if not line.startswith("OZMA_MEDIA_HLS_VIDEO_ENCODER=")
        ) + "\n",
        encoding="utf-8",
    )
    os.chmod(env_path, 0o600)

    holder = _spawn_holder(tmp_path, root)
    try:
        with pytest.raises(service.ServiceError, match="already running"):
            service._run_foreground(root)
    finally:
        _release_holder(holder)

    assert service._run_foreground(root) == 1
    error = json.loads(capsys.readouterr().err)
    checks = {check["name"]: check for check in error["checks"]}
    assert checks["hls_encoder_explicit"]["ok"] is False
    with service._service_owner_lock(root):
        pass


def test_operation_lock_contention_bounds_start_and_stop(tmp_path):
    root, _port, _result = _setup_root(tmp_path)
    env = _subprocess_env(root)
    holder = _spawn_operation_holder(tmp_path, root)
    try:
        started_at = time.monotonic()
        started = service.start_service(root, timeout=0.4)
        assert time.monotonic() - started_at < 3.0
        assert started["ok"] is False
        assert "Timed out" in started["error"]
        assert not (root / "run" / "controller.pid").exists()

        stop_started_at = time.monotonic()
        stopped = subprocess.run(
            [
                sys.executable, str(SERVICE_SCRIPT), "stop",
                "--root", str(root), "--timeout", "0.4",
            ],
            capture_output=True,
            text=True,
            env=env,
            timeout=10,
        )
        assert time.monotonic() - stop_started_at < 3.0
        assert stopped.returncode != 0
        payload = json.loads((stopped.stdout or stopped.stderr).strip())
        assert payload["ok"] is False
        assert "Timed out" in payload["error"]
    finally:
        _release_holder(holder)


def test_stop_holds_operation_lock_during_pid_cleanup(tmp_path, monkeypatch):
    root, _port, _result = _setup_root(tmp_path)
    pid_path = root / "run" / "controller.pid"
    service.write_private_file(
        pid_path,
        json.dumps({
            "pid": 987654,
            "marker": "stale-owner-marker",
            "entrypoint": str(SERVICE_SCRIPT),
            "env_file": str(root / "media.env"),
            "host": "127.0.0.1",
            "port": 17480,
            "started_at": "2026-01-01T00:00:00Z",
        }).encode("utf-8"),
    )
    original_remove = service._remove_pid_file
    observed_locked = False

    def observing_remove(target_root, **kwargs):
        nonlocal observed_locked
        if Path(target_root) == root:
            with pytest.raises(service.ServiceError, match="Timed out"):
                service._acquire_service_operation_lock(root, timeout=0.05)
            observed_locked = True
        return original_remove(target_root, **kwargs)

    monkeypatch.setattr(service, "_remove_pid_file", observing_remove)
    result = service.stop_service(root, timeout=2.0)
    assert observed_locked is True
    assert result["ok"] is True
    assert result["stopped"] is False
    assert "stale PID file removed" in result["detail"]
    assert not pid_path.exists()


def test_restart_serializes_stop_and_start_without_self_deadlock(tmp_path):
    root, _port, _result = _setup_root(tmp_path)
    started = service.start_service(root, timeout=30)
    try:
        assert started["ok"] is True, started
        restarted = service.restart_service(root, timeout=30)
        assert restarted["ok"] is True, restarted
        assert restarted["restarted"] is True
        assert restarted["previous_stop"]["stopped"] is True
        assert restarted["pid"] != started["pid"]
        assert service.health_service(root, timeout=5)["ok"] is True
    finally:
        service.stop_service(root, timeout=10)
