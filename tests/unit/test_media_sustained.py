from __future__ import annotations

import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys

import pytest

from scripts import qualify_media_sustained as sustained

pytestmark = pytest.mark.unit

REPO_ROOT = Path(__file__).resolve().parents[2]


def _sustain_samples(
    duration: float,
    *,
    heartbeat_interval: float = 20.0,
    active_after: float = 999.0,
    stop_sequence_at: float | None = None,
) -> list[dict]:
    samples = []
    elapsed = 0.0
    while elapsed <= duration + 1e-9:
        sequence = 1 + int(elapsed // heartbeat_interval)
        if stop_sequence_at is not None and elapsed >= stop_sequence_at:
            sequence = 1
        active = elapsed < active_after
        samples.append({
            "elapsed_seconds": round(elapsed, 3),
            "lease_elapsed_seconds": round(elapsed + 1.0, 3),
            "client_position_ms": int(elapsed * 1000),
            "server_sequence": sequence,
            "server_state": "playing" if active else "closed",
            "server_active": active,
        })
        elapsed += 5.0
    return samples


def test_options_validation_bounds_and_clip_derivation(tmp_path):
    default = sustained.validate_options(sustained.RunOptions())
    assert default.direct_seconds == 130.0
    assert default.hls_seconds == 45.0
    assert default.clip_seconds == 180.0
    assert default.hls_start_trials == 1
    assert default.max_wall_seconds == 415.0

    configured = sustained.validate_options(sustained.RunOptions(
        direct_seconds=150.0,
        hls_seconds=130.0,
        clip_seconds=240.0,
        seek_seconds=30.0,
        hls_start_trials=4,
        max_wall_seconds=500.0,
    ))
    assert configured.clip_seconds == 240.0
    assert configured.hls_start_trials == 4
    assert configured.max_wall_seconds == 500.0

    for overrides, message in (
        ({"direct_seconds": 124.9}, "direct_seconds"),
        ({"direct_seconds": 601.0}, "direct_seconds"),
        ({"hls_seconds": 24.0}, "hls_seconds"),
        ({"hls_seconds": 601.0}, "hls_seconds"),
        ({"width": 159}, "width"),
        ({"width": 641}, "even"),
        ({"height": 89}, "height"),
        ({"fps": 0}, "fps"),
        ({"seek_seconds": 0}, "seek_seconds"),
        ({"seek_seconds": 121}, "seek_seconds"),
        ({"clip_seconds": 130}, "clip_seconds"),
        ({"hls_encoder": "hevc_nvenc"}, "hls_encoder"),
        ({"hls_start_trials": 0}, "hls_start_trials"),
        ({"hls_start_trials": 11}, "hls_start_trials"),
        ({"hls_start_trials": True}, "hls_start_trials"),
        ({"gpu_index": -1}, "gpu_index"),
        ({"max_wall_seconds": 100.0}, "max_wall_seconds"),
        ({"direct_seconds": float("nan")}, "finite"),
    ):
        with pytest.raises(sustained.SustainedQualificationError, match=message):
            sustained.validate_options(sustained.RunOptions(**overrides))


def test_private_directory_and_tmp_parent_guards(tmp_path):
    private = tmp_path / "private"
    private.mkdir(mode=0o700)
    os.chmod(private, 0o700)
    assert sustained.validate_isolated_directory(private, "root") == private
    assert sustained._validate_tmp_parent(private) == private

    public = tmp_path / "public"
    public.mkdir(mode=0o755)
    os.chmod(public, 0o755)
    with pytest.raises(sustained.SustainedQualificationError, match="private"):
        sustained.validate_isolated_directory(public, "root")

    link = tmp_path / "link"
    link.symlink_to(private, target_is_directory=True)
    with pytest.raises(sustained.SustainedQualificationError, match="symlink"):
        sustained.validate_isolated_directory(link, "root")
    with pytest.raises(sustained.SustainedQualificationError, match="symlink"):
        sustained._validate_tmp_parent(link)

    for forbidden in (
        Path("/var/lib/ozma/sustained-should-not-exist"),
        Path("/etc/ozma-media/sustained-should-not-exist"),
        Path.home() / ".config" / "ozma" / "sustained-should-not-exist",
        REPO_ROOT / "sustained-should-not-exist",
    ):
        with pytest.raises(sustained.SustainedQualificationError, match="live, production, or repository"):
            sustained.validate_isolated_directory(forbidden, "root")


def test_parser_redaction_and_loopback_origin_helpers():
    assert sustained.parse_equals_fields(
        "playing offer_id=offer:one encoder_id=direct destination_id=local "
        "lease_session=sid lease_generation=4"
    ) == {
        "offer_id": "offer:one",
        "encoder_id": "direct",
        "destination_id": "local",
        "lease_session": "sid",
        "lease_generation": "4",
    }
    assert sustained.parse_equals_fields(
        "resume: position_ms=12345 source=controller"
    ) == {"position_ms": "12345", "source": "controller"}
    assert sustained.parse_colon_fields(
        "state: playing position_ms: 1234 duration_ms: 180000 lease: active"
    ) == {
        "state": "playing",
        "position_ms": "1234",
        "duration_ms": "180000",
        "lease": "active",
    }
    redacted = sustained.redact_secrets(
        "password=pw123 token=tok-abcdef lease=tok-abcdef-extra",
        ["pw123", "tok-abcdef", "tok-abcdef-extra", "", None],
    )
    assert "pw123" not in redacted
    assert "tok-abcdef" not in redacted
    assert redacted.count("<redacted>") == 3

    sustained.assert_loopback_origin("http://127.0.0.1:17480")
    sustained.assert_loopback_origin("http://localhost:8080/")
    for bad in (
        "https://127.0.0.1:17480",
        "http://example.invalid:17480",
        "http://user:pass@127.0.0.1:17480",
        "http://127.0.0.1:17480/path",
        "http://127.0.0.1:17480/?query=1",
    ):
        with pytest.raises(sustained.SustainedQualificationError):
            sustained.assert_loopback_origin(bad)


def test_sustained_heartbeat_evidence_requires_two_ttls_and_multiple_renewals():
    good = _sustain_samples(130.0)
    evidence = sustained.assert_sustained_heartbeat_evidence(good, initial_sequence=1)
    assert evidence["heartbeats_observed"] == 6
    assert evidence["active_after_first_ttl"] is True
    assert evidence["active_after_second_ttl"] is True
    assert evidence["sustained_seconds_observed"] >= 125.0

    with pytest.raises(sustained.SustainedQualificationError, match="required wall-clock"):
        sustained.assert_sustained_heartbeat_evidence(_sustain_samples(100.0), initial_sequence=1)

    with pytest.raises(sustained.SustainedQualificationError, match="not active and playing"):
        sustained.assert_sustained_heartbeat_evidence(
            _sustain_samples(130.0, active_after=120.0), initial_sequence=1,
        )

    with pytest.raises(sustained.SustainedQualificationError, match="heartbeat renewals"):
        sustained.assert_sustained_heartbeat_evidence(
            _sustain_samples(130.0, stop_sequence_at=1.0), initial_sequence=1,
        )

    with pytest.raises(sustained.SustainedQualificationError, match="no playback observations"):
        sustained.assert_sustained_heartbeat_evidence([], initial_sequence=1)


def test_short_heartbeat_evidence_requires_advancement_and_one_renewal():
    good = _sustain_samples(45.0)
    evidence = sustained.assert_short_heartbeat_evidence(good, initial_sequence=1, required_seconds=45.0)
    assert evidence["heartbeats_observed"] == 2
    assert evidence["sustained_seconds_observed"] >= 45.0

    with pytest.raises(sustained.SustainedQualificationError, match="duration"):
        sustained.assert_short_heartbeat_evidence(good, initial_sequence=1, required_seconds=60.0)
    with pytest.raises(sustained.SustainedQualificationError, match="heartbeat renewal"):
        sustained.assert_short_heartbeat_evidence(
            _sustain_samples(45.0, stop_sequence_at=1.0), initial_sequence=1, required_seconds=45.0,
        )
    with pytest.raises(sustained.SustainedQualificationError, match="active and playing"):
        sustained.assert_short_heartbeat_evidence(
            _sustain_samples(45.0, active_after=20.0), initial_sequence=1, required_seconds=45.0,
        )


def _service_env(root: Path, port: int = 17480) -> dict[str, str]:
    service_root = root / "service"
    state = service_root / "state"
    return {
        "OZMA_MEDIA_SERVICE_ROOT": str(service_root),
        "OZMA_API_HOST": "127.0.0.1",
        "OZMA_API_PORT": str(port),
        "OZMA_AUTH": "1",
        "OZMA_VIRTUAL_ONLY": "1",
        "OZMA_AUDIO": "0",
        "OZMA_MEDIA_INDEX_PATH": str(state / "media-index.sqlite"),
        "OZMA_USERS_PATH": str(state / "users.json"),
        "OZMA_JWT_KEY_FILE": str(state / "controller-jwt.key"),
        "OZMA_CONTROLLER_MASTER_KEY_FILE": str(state / "controller-master.key"),
        "OZMA_MEDIA_HLS_ROOT": str(service_root / "hls"),
        "OZMA_MEDIA_HLS_VIDEO_ENCODER": "libx264",
        "OZMA_MEDIA_PLAYBACK_DB": str(state / "media-playback.sqlite"),
        "OZMA_MEDIA_SOURCE_ROOTS": json.dumps([str(service_root / "media")]),
    }


def test_service_environment_validation_requires_shared_playback_and_no_provider(tmp_path):
    service_root = tmp_path / "service"
    env = _service_env(tmp_path)
    facts = sustained.validate_service_environment(
        env,
        temp_root=tmp_path,
        service_root=service_root,
        expected_port=17480,
        expected_hls_encoder="libx264",
    )
    assert facts["shared_playback_enabled"] is True
    assert facts["jellyfin_configured"] is False
    assert facts["paths_confined_to_disposable_root"] is True

    missing_shared = dict(env)
    missing_shared.pop("OZMA_MEDIA_PLAYBACK_DB")
    with pytest.raises(sustained.SustainedQualificationError, match="Shared playback"):
        sustained.validate_service_environment(
            missing_shared, temp_root=tmp_path, service_root=service_root,
            expected_port=17480, expected_hls_encoder="libx264",
        )

    escaped_db = dict(env)
    escaped_db["OZMA_MEDIA_PLAYBACK_DB"] = str(tmp_path / "outside.sqlite")
    with pytest.raises(sustained.SustainedQualificationError, match="state directory"):
        sustained.validate_service_environment(
            escaped_db, temp_root=tmp_path, service_root=service_root,
            expected_port=17480, expected_hls_encoder="libx264",
        )

    for key, value in (
        ("OZMA_JELLYFIN_URL", "https://provider.example.invalid"),
        ("OZMA_MEDIA_KODI_DEVICE_ID", "receiver"),
        ("OZMA_SEERR_API_KEY", "provider-key"),
    ):
        provider = dict(env)
        provider[key] = value
        with pytest.raises(sustained.SustainedQualificationError, match="Provider or receiver"):
            sustained.validate_service_environment(
                provider, temp_root=tmp_path, service_root=service_root,
                expected_port=17480, expected_hls_encoder="libx264",
            )

    wrong_encoder = dict(env)
    wrong_encoder["OZMA_MEDIA_HLS_VIDEO_ENCODER"] = "h264_nvenc"
    with pytest.raises(sustained.SustainedQualificationError, match="HLS encoder"):
        sustained.validate_service_environment(
            wrong_encoder, temp_root=tmp_path, service_root=service_root,
            expected_port=17480, expected_hls_encoder="libx264",
        )

    public_host = dict(env)
    public_host["OZMA_API_HOST"] = "0.0.0.0"
    with pytest.raises(sustained.SustainedQualificationError, match="loopback"):
        sustained.validate_service_environment(
            public_host, temp_root=tmp_path, service_root=service_root,
            expected_port=17480, expected_hls_encoder="libx264",
        )


def test_isolated_child_environment_and_native_command_hide_secrets_and_host_devices(tmp_path, monkeypatch):
    for name, value in (
        ("OZMA_MEDIA_TOKEN", "ambient-token-secret"),
        ("OZMA_JELLYFIN_URL", "https://provider.example.invalid"),
        ("HTTP_PROXY", "http://proxy.example.invalid:8080"),
        ("DISPLAY", ":99"),
        ("WAYLAND_DISPLAY", "wayland-99"),
        ("PULSE_SERVER", "unix:/run/user/1000/pulse/native"),
        ("XDG_RUNTIME_DIR", "/run/user/1000"),
    ):
        monkeypatch.setenv(name, value)

    env = sustained._child_env(tmp_path)
    assert not any(key.startswith("OZMA_") for key in env)
    assert "HTTP_PROXY" not in env
    assert "DISPLAY" not in env and "WAYLAND_DISPLAY" not in env
    assert "PULSE_SERVER" not in env and "XDG_RUNTIME_DIR" not in env
    assert env["HOME"] == str(tmp_path / "home")
    assert env["TMPDIR"] == str(tmp_path / "tmp")
    assert stat.S_IMODE((tmp_path / "home").stat().st_mode) == 0o700
    assert stat.S_IMODE((tmp_path / "tmp").stat().st_mode) == 0o700
    assert "ambient-token-secret" not in repr(env)

    token_file = tmp_path / "viewer.token"
    token_file.write_text("bearer-secret-value\n", encoding="utf-8")
    command = sustained.build_native_command(
        sustained.DEFAULT_NATIVE_BINARY,
        origin="http://127.0.0.1:17480",
        token_file=token_file,
        state_dir=tmp_path / "state",
        mpv="/usr/bin/mpv",
    )
    joined = " ".join(command)
    assert "--headless" in command
    assert "--destination" in command and "local" in command
    assert "--token-file" in command and str(token_file) in command
    assert "bearer-secret-value" not in joined
    assert command[-1] == "repl"


def test_inventory_parser_and_optional_gpu_probe_command_are_bounded(tmp_path, monkeypatch):
    def fake_run(command, *, timeout=10.0):
        if command[0] == "ffmpeg" and "-version" in command:
            return {"returncode": 0, "stdout": "ffmpeg version synthetic\n", "stderr": ""}
        if any("encoders" in item for item in command):
            return {
                "returncode": 0,
                "stdout": (
                    "Encoders:\n"
                    " V....D libx264              H.264\n"
                    " V....D h264_nvenc           NVIDIA NVENC H.264\n"
                ),
                "stderr": "",
            }
        if any("decoders" in item for item in command):
            return {"returncode": 0, "stdout": " V....D h264                 H.264\n", "stderr": ""}
        if any("hwaccels" in item for item in command):
            return {"returncode": 0, "stdout": "Hardware acceleration methods:\ncuda\nvaapi\n", "stderr": ""}
        if command[0] == "ffprobe":
            return {"returncode": 0, "stdout": "ffprobe version synthetic\n", "stderr": ""}
        if command[0] == "mpv":
            return {
                "returncode": 0,
                "stdout": "mpv 0.37.0\nFFmpeg version 6.1.1 synthetic\n",
                "stderr": "",
            }
        if command[0] == "nvidia-smi":
            return {
                "returncode": 0,
                "stdout": "0, Synthetic GPU, 6144, 2953, 610.0\n",
                "stderr": "",
            }
        raise AssertionError(command)

    monkeypatch.setattr(sustained, "_run_readonly_command", fake_run)
    real_which = shutil.which
    monkeypatch.setattr(
        sustained.shutil,
        "which",
        lambda name, *args, **kwargs: (
            "/usr/bin/nvidia-smi" if name == "nvidia-smi"
            else real_which(name, *args, **kwargs)
        ),
    )
    inventory = sustained.collect_inventory(
        ffmpeg="ffmpeg", ffprobe="ffprobe", mpv="mpv",
    )
    assert inventory["read_only"] is True
    assert inventory["ffmpeg"]["encoders"]["libx264"] is True
    assert inventory["ffmpeg"]["encoders"]["h264_nvenc"] is True
    assert inventory["ffmpeg"]["encoders"]["h264_decoder"] is True
    assert inventory["ffmpeg"]["hwaccels"] == ["cuda", "vaapi"]
    assert inventory["gpu"]["devices"][0]["name"] == "Synthetic GPU"
    assert inventory["physical_outputs"]["used_by_this_run"] is False
    assert inventory["host_audio"]["changed_by_this_run"] is False

    recorded: list[list[str]] = []

    def fake_probe_run(command, *, timeout=10.0):
        recorded.append(list(command))
        if "h264_nvenc" in command and "-c:v" in command:
            output = Path(command[-1])
            output.write_bytes(b"x" * 4096)
            return {"returncode": 0, "stdout": "", "stderr": ""}
        if command[0] == "ffprobe":
            return {
                "returncode": 0,
                "stdout": json.dumps({
                    "streams": [{"codec_type": "video", "codec_name": "h264", "width": 160, "height": 90}],
                    "format": {"duration": "1.0"},
                }),
                "stderr": "",
            }
        raise AssertionError(command)

    private = tmp_path / "probe-root"
    private.mkdir(mode=0o700)
    os.chmod(private, 0o700)
    probe = sustained.probe_gpu_encode(
        private,
        ffmpeg="ffmpeg",
        ffprobe="ffprobe",
        gpu_index=0,
        inventory=inventory,
        run_command=fake_probe_run,
    )
    assert probe["ok"] is True
    assert probe["attempted"] is True
    assert probe["gpu_index"] == 0
    assert probe["audio_input"] is False
    assert probe["output_removed"] is True
    assert probe["bytes"] == 4096
    encode_command = recorded[0]
    assert "-c:v" in encode_command and "h264_nvenc" in encode_command
    assert "-gpu" in encode_command and encode_command[encode_command.index("-gpu") + 1] == "0"
    assert "-an" in encode_command
    assert not any("sine" in token or "audio" in token for token in encode_command)
    output_arg = Path(encode_command[-1])
    assert output_arg.is_relative_to(private)
    assert not (private / "gpu-probe").exists()

    no_gpu_inventory = json.loads(json.dumps(inventory))
    no_gpu_inventory["ffmpeg"]["encoders"]["h264_nvenc"] = False
    monkeypatch.setattr(
        sustained, "_run_readonly_command",
        lambda command, *, timeout=10.0: {"returncode": 0, "stdout": "", "stderr": ""},
    )
    unavailable = sustained.probe_gpu_encode(
        private,
        ffmpeg="ffmpeg",
        ffprobe="ffprobe",
        gpu_index=0,
        inventory=no_gpu_inventory,
        run_command=lambda command, *, timeout=10.0: {"returncode": 0, "stdout": "", "stderr": ""},
    )
    assert unavailable["attempted"] is False
    assert unavailable["ok"] is False
    assert "unavailable" in unavailable["reason"]

    low_memory = json.loads(json.dumps(inventory))
    low_memory["gpu"]["devices"][0]["memory_free_mib"] = 100.0
    skipped = sustained.probe_gpu_encode(
        private,
        ffmpeg="ffmpeg",
        ffprobe="ffprobe",
        gpu_index=0,
        inventory=low_memory,
    )
    assert skipped["attempted"] is False
    assert skipped["ok"] is False
    assert "insufficient free memory" in skipped["reason"]


def test_native_client_reads_lines_and_cleans_up_child_process(tmp_path):
    code = (
        "import sys\n"
        "print('ready', flush=True)\n"
        "for line in sys.stdin:\n"
        "    line = line.strip()\n"
        "    if line == 'quit':\n"
        "        break\n"
        "    print('state: playing position_ms: 1500 duration_ms: 180000 lease: active', flush=True)\n"
    )
    client = sustained.NativeClient([sys.executable, "-u", "-c", code], sustained._child_env(tmp_path))
    try:
        assert client.wait_contains("ready", timeout=5) == "ready"
        client.send("wait 1000")
        line = client.wait_regex(r"^state: .* position_ms:", timeout=5)
        assert sustained.parse_colon_fields(line)["position_ms"] == "1500"
    finally:
        exit_code = client.close(timeout=5)
    assert exit_code == 0
    assert client.proc.poll() is not None
    assert "ready" in client.all_text()


def test_cleanup_terminates_stray_temp_root_process_and_removes_root(tmp_path):
    root = tmp_path / "cleanup-root"
    root.mkdir(mode=0o700)
    os.chmod(root, 0o700)
    process = subprocess.Popen(
        [sys.executable, "-c", "import time; time.sleep(60)", str(root)],
        start_new_session=True,
    )
    try:
        assert sustained._pid_alive(process.pid)
        assert process.pid in sustained._pids_referencing(root)
        cleanup = sustained._cleanup_run(
            {"service_root": root / "service", "service_python": sys.executable},
            root,
        )
        assert cleanup["cleanup_ok"] is True
        assert cleanup["client_processes_closed"] is True
        assert cleanup["mpv_processes_stopped"] is True
        assert cleanup["remaining_pids"] == []
        assert cleanup["temporary_root_removed"] is True
        assert not root.exists()
        assert not sustained._pid_alive(process.pid)
    finally:
        if process.poll() is None:
            process.kill()
            process.wait(timeout=5)


def test_shared_playback_sqlite_inspection_verifies_closed_sessions(tmp_path):
    pytest.importorskip("controller.media_playback_sqlite")
    from controller.media_playback_sqlite import SqlitePlaybackOwnerRegistry

    temp_root = tmp_path / "inspect-root"
    temp_root.mkdir(mode=0o700)
    os.chmod(temp_root, 0o700)
    db_path = temp_root / "media-playback.sqlite"
    registry = SqlitePlaybackOwnerRegistry(database_path=db_path)
    opened = registry.open_session(
        principal_scope="scope:one",
        principal_user_id="user-1",
        offer_id="offer:one",
        owner_id="owner:one",
        encoder_id="direct",
        destination_id="local",
    )
    registry.record_event(
        principal_scope="scope:one",
        principal_user_id="user-1",
        session_id=opened.session_id,
        generation=opened.generation,
        lease_token=opened.lease_token,
        sequence=1,
        event="playing",
        position_ms=0,
    )
    registry.record_event(
        principal_scope="scope:one",
        principal_user_id="user-1",
        session_id=opened.session_id,
        generation=opened.generation,
        lease_token=opened.lease_token,
        sequence=2,
        event="closed",
        position_ms=15000,
    )
    os.chmod(db_path, 0o600)
    result = sustained.inspect_shared_playback_db(
        db_path,
        temp_root=temp_root,
        expected_generations={"direct": (opened.session_id, opened.generation)},
    )
    assert result["integrity"] == "ok"
    assert result["row_count"] == 1
    assert result["closed_sessions"] == 1
    assert result["all_expected_sessions_closed"] is True
    assert result["verified_sessions"][0]["state"] == "closed"
    assert result["verified_sessions"][0]["active"] is False
    assert not (temp_root / "shared-inspect").exists()

    with pytest.raises(sustained.SustainedQualificationError, match="did not contain"):
        sustained.inspect_shared_playback_db(
            db_path,
            temp_root=temp_root,
            expected_generations={"direct": ("missing-session", 1)},
        )


def test_cli_help_and_validation_failure_are_fast_and_secret_free(tmp_path):
    completed = subprocess.run(
        [sys.executable, str(REPO_ROOT / "scripts" / "qualify_media_sustained.py"), "--help"],
        cwd=REPO_ROOT,
        capture_output=True,
        text=True,
        timeout=20,
        env=sustained._isolated_env_for_commands(),
    )
    assert completed.returncode == 0, completed.stderr
    assert "sustained" in completed.stdout.lower()
    assert "--hls-start-trials" in completed.stdout
    for forbidden in ("--password", "--token ", "--token-file", "--lease-token"):
        assert forbidden not in completed.stdout

    rejected = subprocess.run(
        [
            sys.executable, str(REPO_ROOT / "scripts" / "qualify_media_sustained.py"),
            "--direct-seconds", "10",
        ],
        cwd=REPO_ROOT,
        capture_output=True,
        text=True,
        timeout=20,
        env=sustained._isolated_env_for_commands(),
    )
    assert rejected.returncode == 1
    payload = json.loads(rejected.stdout)
    assert payload["ok"] is False
    assert payload["schema"] == sustained.REPORT_SCHEMA
    assert payload["rust_cutover_signoff"] is False
    assert "direct_seconds" in payload["error"]
    assert not list(tmp_path.glob("ozma-media-sustained-*"))
