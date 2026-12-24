from __future__ import annotations

import importlib.util
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import shutil
import socket
import stat
import subprocess
import sys
import threading

import httpx
import pytest

REPO_ROOT = Path(__file__).resolve().parents[2]


def _load_service_module():
    spec = importlib.util.spec_from_file_location(
        "ozma_media_service", REPO_ROOT / "scripts" / "ozma_media_service.py",
    )
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


service = _load_service_module()
pytestmark = pytest.mark.unit


def _free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def _setup_root(tmp_path: Path, **kwargs) -> tuple[Path, int, dict]:
    root = tmp_path / "media-service"
    port = kwargs.pop("port", _free_port())
    result = service.setup_service(root, port=port, **kwargs)
    return root, port, result


def _make_synthetic_video(path: Path, *, duration: int = 2) -> None:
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


def _rewrite_env(env_path: Path, transform) -> None:
    updated = transform(env_path.read_text(encoding="utf-8"))
    env_path.write_text(updated, encoding="utf-8")
    os.chmod(env_path, 0o600)


def _checks_by_name(result: dict) -> dict[str, dict]:
    return {check["name"]: check for check in result.get("checks", [])}


def test_setup_creates_private_isolated_layout_and_explicit_cpu_hls(tmp_path):
    root, port, result = _setup_root(tmp_path)
    assert result["ok"] is True
    assert result["action"] == "created"
    assert result["config"]["api_host"] == "127.0.0.1"
    assert result["config"]["hls_video_encoder"] == "libx264"
    assert result["config"]["jellyfin_configured"] is False
    assert result["config"]["jellyfin_compat_enabled"] is False
    env_path = root / "media.env"
    assert stat.S_IMODE(root.stat().st_mode) == 0o700
    assert stat.S_IMODE(env_path.stat().st_mode) == 0o600
    for relative in service.SERVICE_DIRECTORIES:
        path = root / relative
        assert path.is_dir()
        assert stat.S_IMODE(path.stat().st_mode) == 0o700
    assert stat.S_IMODE((root / "state" / "users.json").stat().st_mode) == 0o600
    assert stat.S_IMODE((root / "state" / "controller-master.key").stat().st_mode) == 0o600
    assert (root / "state" / "controller-master.key").read_bytes().__len__() == 32
    env = service._read_env_file(env_path)
    assert env["OZMA_AUTH"] == "1"
    assert env["OZMA_API_HOST"] == "127.0.0.1"
    assert env["OZMA_API_PORT"] == str(port)
    assert env["OZMA_MEDIA_HLS_ROOT"] == str(root / "hls")
    assert env["OZMA_MEDIA_HLS_VIDEO_ENCODER"] == "libx264"
    assert "OZMA_MEDIA_HLS_GPU_INDEX" not in env
    assert json.loads(env["OZMA_MEDIA_SOURCE_ROOTS"]) == [str(root / "media")]
    assert env["OZMA_MEDIA_SERVICE_ROOT"] == str(root)
    assert env["OZMA_MEDIA_PRINCIPAL_USER_ID"] == result["config"]["principal_user_id"]
    assert env["OZMA_MEDIA_ROUTER_PRINCIPAL_USER_ID"] == env["OZMA_MEDIA_PRINCIPAL_USER_ID"]
    assert "OZMA_JELLYFIN_URL" not in env
    assert env["OZMA_MEDIA_SERVICE_LOGIN_PASSWORD"] not in json.dumps(result)
    assert env["OZMA_AUTH_PASSWORD"] not in json.dumps(result)

    again = service.setup_service(root, port=port)
    assert again["ok"] is True
    assert again["action"] == "unchanged"
    assert again["already_configured"] is True
    assert (root / "media.env").read_text(encoding="utf-8") == env_path.read_text(encoding="utf-8")

    # Secrets are accepted only from private files or stdin, never CLI flag values.
    password_file = tmp_path / "owner-password.txt"
    password_file.write_text("FilePass-123_\n", encoding="utf-8")
    os.chmod(password_file, 0o600)
    api_key_file = tmp_path / "jellyfin-key.txt"
    api_key_file.write_text("file-token-123\n", encoding="utf-8")
    os.chmod(api_key_file, 0o600)
    file_root = tmp_path / "file-secret-service"
    file_port = _free_port()
    completed = subprocess.run([
        sys.executable, str(REPO_ROOT / "scripts" / "ozma_media_service.py"),
        "setup", "--root", str(file_root), "--port", str(file_port),
        "--password-file", str(password_file),
        "--jellyfin-url", "https://jellyfin.example.invalid",
        "--jellyfin-user-id", "viewer-1234",
        "--jellyfin-api-key-file", str(api_key_file),
    ], capture_output=True, text=True, timeout=30)
    assert completed.returncode == 0, completed.stderr
    file_result = json.loads(completed.stdout)
    assert file_result["ok"] is True
    assert "FilePass-123_" not in completed.stdout
    assert "file-token-123" not in completed.stdout
    file_env = service._read_env_file(file_root / "media.env")
    assert file_env["OZMA_AUTH_PASSWORD"] == "FilePass-123_"
    assert file_env["OZMA_JELLYFIN_API_KEY"] == "file-token-123"

    os.chmod(password_file, 0o644)
    unsafe_root = tmp_path / "unsafe-secret-service"
    rejected = subprocess.run([
        sys.executable, str(REPO_ROOT / "scripts" / "ozma_media_service.py"),
        "setup", "--root", str(unsafe_root), "--port", str(_free_port()),
        "--password-file", str(password_file),
    ], capture_output=True, text=True, timeout=30)
    assert rejected.returncode != 0
    assert not unsafe_root.exists()
    assert "FilePass-123_" not in rejected.stderr
    os.chmod(password_file, 0o600)

    stdin_root = tmp_path / "stdin-secret-service"
    stdin_port = _free_port()
    stdin_completed = subprocess.run([
        sys.executable, str(REPO_ROOT / "scripts" / "ozma_media_service.py"),
        "setup", "--root", str(stdin_root), "--port", str(stdin_port),
        "--password-stdin",
    ], input="StdinPass-123\n", capture_output=True, text=True, timeout=30)
    assert stdin_completed.returncode == 0, stdin_completed.stderr
    assert "StdinPass-123" not in stdin_completed.stdout
    assert service._read_env_file(stdin_root / "media.env")["OZMA_AUTH_PASSWORD"] == "StdinPass-123"

    for old_flag, secret in (("--password", "ArgvSecret-123"), ("--jellyfin-api-key", "argv-token-123")):
        rejected_flag = subprocess.run([
            sys.executable, str(REPO_ROOT / "scripts" / "ozma_media_service.py"),
            "setup", "--root", str(tmp_path / f"rejected-{old_flag.strip('-')}"),
            "--port", str(_free_port()), old_flag, secret,
        ], capture_output=True, text=True, timeout=30)
        assert rejected_flag.returncode != 0
        assert "Secret CLI options are not accepted" in rejected_flag.stderr
        assert secret not in rejected_flag.stderr


def test_setup_rejects_live_paths_partial_jellyfin_and_live_controller_port(tmp_path):
    live_root = Path("/var/lib/ozma/ozma-media-service-test-should-not-exist")
    with pytest.raises(service.ServiceError, match="live Ozma path"):
        service.setup_service(live_root)
    assert not live_root.exists()

    with pytest.raises(service.ServiceError, match="live Ozma path"):
        service.setup_service(Path.home() / ".config" / "ozma" / "media-service-test")

    partial_root = tmp_path / "partial-jellyfin"
    with pytest.raises(service.ServiceError, match="Jellyfin requires URL, API key, and viewer user ID together"):
        service.setup_service(
            partial_root, jellyfin_url="https://jellyfin.example.invalid",
        )
    assert not partial_root.exists()

    with pytest.raises(service.ServiceError, match="user ID together"):
        service.setup_service(
            partial_root,
            jellyfin_url="https://jellyfin.example.invalid",
            jellyfin_api_key="token-value",
        )
    with pytest.raises(service.ServiceError, match="Port 7380"):
        service.setup_service(tmp_path / "live-port", port=7380)
    with pytest.raises(service.ServiceError, match="loopback"):
        service.setup_service(tmp_path / "public-host", host="0.0.0.0")
    with pytest.raises(service.ServiceError, match="gpu-index"):
        service.setup_service(
            tmp_path / "gpu-with-cpu", hls_encoder="libx264", gpu_index=0,
        )
    for index, bad_password in enumerate((
        "short", "bad pass", "bad\npass", 'bad"pass', "bad\\pass",
    )):
        bad_root = tmp_path / f"bad-password-{index}"
        with pytest.raises(service.ServiceError, match="password"):
            service.setup_service(bad_root, password=bad_password)
        assert not bad_root.exists()
    with pytest.raises(service.ServiceError, match="jellyfin-compat-db requires"):
        service.setup_service(tmp_path / "compat-db-without-flag", jellyfin_compat_db="/tmp/db.sqlite")


def test_validation_catches_unsafe_permissions_missing_encoder_and_bad_paths(tmp_path):
    root, _port, _result = _setup_root(tmp_path)
    env_path = root / "media.env"
    assert service.validate_service(root)["ok"] is True

    os.chmod(env_path, 0o644)
    result = service.validate_service(root)
    assert result["ok"] is False
    assert _checks_by_name(result)["env_file"]["ok"] is False
    os.chmod(env_path, 0o600)

    os.chmod(root / "hls", 0o755)
    result = service.validate_service(root)
    assert result["ok"] is False
    assert _checks_by_name(result)["hls_root"]["ok"] is False
    assert _checks_by_name(result)["directory:hls"]["ok"] is False
    os.chmod(root / "hls", 0o700)

    original = env_path.read_text(encoding="utf-8")
    _rewrite_env(
        env_path,
        lambda text: "\n".join(
            line for line in text.splitlines()
            if not line.startswith("OZMA_MEDIA_HLS_VIDEO_ENCODER=")
        ) + "\n",
    )
    result = service.validate_service(root)
    assert result["ok"] is False
    assert _checks_by_name(result)["hls_encoder_explicit"]["ok"] is False

    _rewrite_env(
        env_path,
        lambda text: text.rstrip("\n") + "\nOZMA_MEDIA_HLS_GPU_INDEX=0\n",
    )
    # The encoder is still omitted here; add it back with the conflicting GPU index.
    _rewrite_env(
        env_path,
        lambda text: text.replace(
            "# HLS storage and explicit CPU fallback (libx264 is never implicit)\n",
            "# HLS storage and explicit CPU fallback (libx264 is never implicit)\n"
            "OZMA_MEDIA_HLS_VIDEO_ENCODER=libx264\n",
        ),
    )
    result = service.validate_service(root)
    assert result["ok"] is False
    assert _checks_by_name(result)["hls_video_encoder"]["ok"] is False

    env_path.write_text(original, encoding="utf-8")
    os.chmod(env_path, 0o600)
    _rewrite_env(
        env_path,
        lambda text: text.rstrip("\n") + "\nOZMA_JELLYFIN_URL=https://jellyfin.example.invalid\n",
    )
    result = service.validate_service(root)
    assert result["ok"] is False
    assert _checks_by_name(result)["jellyfin_config"]["ok"] is False

    env_path.write_text(original.replace(
        f"OZMA_MEDIA_SOURCE_ROOTS={json.dumps([str(root / 'media')])}",
        'OZMA_MEDIA_SOURCE_ROOTS=["relative/path"]',
    ), encoding="utf-8")
    os.chmod(env_path, 0o600)
    result = service.validate_service(root)
    assert result["ok"] is False
    assert _checks_by_name(result)["media_source_roots"]["ok"] is False

    env_path.write_text(original, encoding="utf-8")
    os.chmod(env_path, 0o600)
    for marker in (
        'OZMA_API_HOST="127.0.0.1"',
        "OZMA_API_HOST= 127.0.0.1",
    ):
        _rewrite_env(
            env_path,
            lambda text, marker=marker: text.replace("OZMA_API_HOST=127.0.0.1", marker),
        )
        result = service.validate_service(root)
        assert result["ok"] is False
        assert _checks_by_name(result)["env_parse"]["ok"] is False
    env_path.write_text(original, encoding="utf-8")
    os.chmod(env_path, 0o600)
    assert service.validate_service(root)["ok"] is True


def test_scan_uses_existing_tool_on_synthetic_media_and_backup_restore_guidance(tmp_path):
    root, _port, _result = _setup_root(tmp_path)
    media = root / "media" / "Synthetic Clip.mp4"
    _make_synthetic_video(media)
    preflight = service.preflight_service(root)
    assert preflight["ok"] is True, preflight

    completed = subprocess.run([
        sys.executable, str(REPO_ROOT / "scripts" / "ozma_media_service.py"),
        "scan", "--root", str(root),
    ], capture_output=True, text=True, timeout=120)
    assert completed.returncode == 0, completed.stderr
    scanned = json.loads(completed.stdout)
    assert scanned["ok"] is True
    assert scanned["tool"] == "scripts/register_local_media_library.py"
    assert scanned["scanned"] == 1
    assert scanned["offers_published"] == 1
    index_path = root / "state" / "media-index.sqlite"
    assert stat.S_IMODE(index_path.stat().st_mode) == 0o600
    page = service.MediaIndex(index_path).browse_page("local/media", limit=10)
    assert [item["title"] for item in page.items] == ["Synthetic Clip"]

    backup = service.backup_service(root, include_config=True)
    assert backup["ok"] is True
    backup_path = Path(backup["backup"])
    assert backup_path.is_file()
    assert stat.S_IMODE(backup_path.stat().st_mode) == 0o600
    assert backup["size_bytes"] > 0
    assert backup["config_backup"] is not None
    assert stat.S_IMODE(Path(backup["config_backup"]).stat().st_mode) == 0o600
    guidance = "\n".join(backup["restart_guidance"])
    assert "stop" in guidance.lower()
    assert "restart" in guidance.lower()
    assert "health" in guidance.lower()
    assert set(backup["commands"]) == {"stop", "restore", "restart", "health"}
    restored_path = service.MediaIndex.restore_backup(
        backup_path, root / "state" / "media-index.restored.sqlite",
    )
    assert stat.S_IMODE(restored_path.stat().st_mode) == 0o600
    restored_page = service.MediaIndex(restored_path).browse_page("local/media", limit=10)
    assert [item["title"] for item in restored_page.items] == ["Synthetic Clip"]


def test_optional_jellyfin_preflight_checks_users_me_without_exposing_token(tmp_path):
    os.environ.setdefault("NO_PROXY", "127.0.0.1,localhost")
    requests_seen: list[tuple[str, str]] = []
    viewer_id = "viewer-1234"

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, _format, *_args):
            return

        def do_GET(self):
            auth = self.headers.get("Authorization", "")
            requests_seen.append((self.path, auth))
            if self.path != "/Users/Me":
                self.send_error(404)
                return
            if "MediaBrowser" not in auth or 'Token="jellyfin-token-123"' not in auth:
                self.send_error(401)
                return
            body = json.dumps({"Id": viewer_id}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        root, _port, result = _setup_root(
            tmp_path,
            jellyfin_url=f"http://127.0.0.1:{server.server_address[1]}",
            jellyfin_api_key="jellyfin-token-123",
            jellyfin_user_id=viewer_id,
        )
        assert result["config"]["jellyfin_configured"] is True
        assert "jellyfin-token-123" not in json.dumps(result)
        validation = service.validate_service(root)
        assert validation["ok"] is True, validation
        preflight = service.preflight_service(root)
        assert preflight["ok"] is True, preflight
        assert _checks_by_name(preflight)["jellyfin_upstream"]["ok"] is True
        assert any(path == "/Users/Me" and "MediaBrowser" in auth for path, auth in requests_seen)

        env_path = root / "media.env"
        original = env_path.read_text(encoding="utf-8")
        _rewrite_env(env_path, lambda text: text.replace(
            f"OZMA_JELLYFIN_USER_ID={viewer_id}", "OZMA_JELLYFIN_USER_ID=other-viewer",
        ))
        mismatched = service.preflight_service(root)
        assert mismatched["ok"] is False
        assert _checks_by_name(mismatched)["jellyfin_upstream"]["ok"] is False
        assert "jellyfin-token-123" not in json.dumps(mismatched)
        skipped = service.preflight_service(root, skip_upstream=True)
        assert skipped["ok"] is True
        assert _checks_by_name(skipped)["jellyfin_upstream"]["detail"].startswith("optional Jellyfin upstream check skipped")
        env_path.write_text(original, encoding="utf-8")
        os.chmod(env_path, 0o600)
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=5)


def test_actual_authenticated_controller_start_health_and_explicit_cpu_hls(tmp_path):
    root, port, _result = _setup_root(tmp_path)
    _make_synthetic_video(root / "media" / "Live Controller Clip.mp4", duration=2)
    scan = service.scan_library(root)
    assert scan["ok"] is True
    assert scan["scanned"] == 1
    assert scan["offers_published"] == 1
    preflight = service.preflight_service(root)
    assert preflight["ok"] is True, preflight

    started = service.start_service(root, timeout=45)
    try:
        assert started["ok"] is True, started
        assert started["running"] is True
        pid = started["pid"]
        assert isinstance(pid, int) and pid > 1
        assert stat.S_IMODE((root / "logs" / "controller.log").stat().st_mode) == 0o600
        assert stat.S_IMODE((root / "run" / "controller.pid").stat().st_mode) == 0o600
        pid_payload = json.loads((root / "run" / "controller.pid").read_text(encoding="utf-8"))
        assert pid_payload["entrypoint"] == str(REPO_ROOT / "scripts" / "ozma_media_service.py")
        assert not (root / "controller-runtime").exists()
        assert "OZMA_MEDIA_SERVICE_CONTROLLER_DIR" not in (root / "media.env").read_text(encoding="utf-8")
        assert (root / "state" / "controller-jwt.key").is_file()
        assert stat.S_IMODE((root / "state" / "controller-jwt.key").stat().st_mode) == 0o600

        env = service._read_env_file(root / "media.env")
        password = env["OZMA_AUTH_PASSWORD"].encode()
        assert password.decode() not in json.dumps(started)
        assert password.decode() not in json.dumps(
            service.health_service(root),
        )
        assert password not in (root / "run" / "controller.pid").read_bytes()
        argv = Path(f"/proc/{pid}/cmdline").read_bytes().split(b"\0")
        assert password not in argv
        assert all(b"--workers" not in item for item in argv)
        assert b"controller/main.py" not in b" ".join(argv)

        health = service.health_service(root)
        assert health["ok"] is True, health
        assert health["auth"]["ok"] is True
        assert health["media_catalog"]["item_count"] == 1
        assert health["hls"]["video_encoder"] == "libx264"
        assert health["hls"]["cpu_fallback_explicit"] is True
        assert health["jellyfin"] == {"configured": False, "ok": None}

        running_preflight = service.preflight_service(root)
        assert running_preflight["ok"] is True, running_preflight
        assert "already running" in _checks_by_name(running_preflight)["controller_port"]["detail"]

        origin = f"http://127.0.0.1:{port}"
        with httpx.Client(timeout=20, trust_env=False, follow_redirects=False) as client:
            assert client.get(origin + "/health").json() == {"status": "ok"}
            ui_root = REPO_ROOT / "controller" / "static" / "ui"
            if (ui_root / "index.html").is_file():
                unauthenticated_ui = client.get(origin + "/ui/")
                assert unauthenticated_ui.status_code == 200
                assert "<title>Ozma Controller</title>" in unauthenticated_ui.text
                for asset in re.findall(
                    r'(?:src|href)="(/ui/[^"]+)"', unauthenticated_ui.text,
                ):
                    if not asset.startswith("/ui/assets/"):
                        continue
                    asset_path = ui_root / asset.removeprefix("/ui/")
                    if not asset_path.is_file():
                        continue
                    asset_response = client.get(origin + asset)
                    assert asset_response.status_code == 200
                    assert len(asset_response.content) == asset_path.stat().st_size
                    assert "text/html" not in asset_response.headers.get("content-type", "")
            login = client.post(origin + "/api/v1/auth/token", json={
                "username": env["OZMA_MEDIA_SERVICE_LOGIN_USERNAME"],
                "password": env["OZMA_MEDIA_SERVICE_LOGIN_PASSWORD"],
            })
            assert login.status_code == 200
            token = login.json()["token"]
            headers = {"Authorization": f"Bearer {token}"}
            current = client.get(origin + "/api/v1/users/me", headers=headers)
            assert current.status_code == 200
            assert current.json()["id"] == env["OZMA_MEDIA_PRINCIPAL_USER_ID"]
            for blocked_path in (
                "/api/v1/nodes", "/api/v1/services", "/api/v1/users",
                "/api/v1/scenarios", "/docs", "/openapi.json", "/metrics",
            ):
                assert client.get(origin + blocked_path, headers=headers).status_code == 404
                assert client.get(origin + blocked_path).status_code == 404
            assert client.get(origin + "/System/Info/Public").status_code == 404
            unauthenticated = client.get(origin + "/api/v1/media/catalog/browse")
            assert unauthenticated.status_code == 401
            browse = client.get(origin + "/api/v1/media/catalog/browse", headers=headers)
            assert browse.status_code == 200
            items = browse.json()["items"]
            assert [item["title"] for item in items] == ["Live Controller Clip"]
            offer_id = f"ozma-local:{items[0]['provider_item_id']}"
            tracks = client.get(
                origin + f"/api/v1/media/offers/{offer_id}/tracks", headers=headers,
            )
            assert tracks.status_code == 200, tracks.text
            content_url = f"/api/v1/media/offers/{offer_id}/content"
            direct_head = client.head(origin + content_url, headers=headers)
            assert direct_head.status_code == 200
            assert int(direct_head.headers["content-length"]) == (
                root / "media" / "Live Controller Clip.mp4"
            ).stat().st_size
            direct_range = client.get(
                origin + content_url, headers={**headers, "Range": "bytes=0-1023"},
            )
            assert direct_range.status_code == 206
            assert len(direct_range.content) == 1024
            assert direct_range.headers["content-range"].startswith("bytes 0-1023/")
            hls = client.post(
                origin + f"/api/v1/media/offers/{offer_id}/hls",
                headers=headers, json={},
            )
            assert hls.status_code == 201, hls.text
            session = hls.json()
            master = client.get(origin + session["master_url"], headers=headers)
            assert master.status_code == 200
            assert master.text.startswith("#EXTM3U")
            playlist = client.get(
                origin + session["variants"][0]["playlist_url"], headers=headers,
            )
            assert playlist.status_code == 200
            segment_name = next(
                line for line in playlist.text.splitlines()
                if line and not line.startswith("#")
            )
            segment = client.get(
                origin + f"/api/v1/media/hls/{session['session_id']}/"
                f"{session['variants'][0]['name']}/{segment_name}",
                headers=headers,
            )
            assert segment.status_code == 200
            assert len(segment.content) > 0
        package_root = root / "hls" / session["session_id"]
        assert package_root.is_dir()
        assert stat.S_IMODE(package_root.stat().st_mode) == 0o700
        assert stat.S_IMODE((package_root / "master.m3u8").stat().st_mode) == 0o600
        with socket.create_connection(("127.0.0.1", port), timeout=5) as raw:
            raw.sendall((
                "GET /api/v1/events HTTP/1.1\r\n"
                f"Host: 127.0.0.1:{port}\r\n"
                "Upgrade: websocket\r\n"
                "Connection: Upgrade\r\n"
                "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n"
                "Sec-WebSocket-Version: 13\r\n\r\n"
            ).encode("ascii"))
            upgrade_response = raw.recv(4096)
        status_line = upgrade_response.split(b"\r\n", 1)[0]
        assert b" 101 " not in status_line
        assert status_line.startswith(b"HTTP/1.1 404")
    finally:
        stopped = service.stop_service(root, timeout=10)
    assert stopped["ok"] is True
    assert stopped["stopped"] is True
    assert not (root / "run" / "controller.pid").exists()
    with pytest.raises(ProcessLookupError):
        os.kill(pid, 0)


def test_optional_jellyfin_compatibility_runtime_on_allowlisted_entrypoint(tmp_path):
    root, port, result = _setup_root(
        tmp_path,
        jellyfin_compat=True,
        jellyfin_compat_server_name="MediaCompat",
    )
    assert result["config"]["jellyfin_compat_enabled"] is True
    env = service._read_env_file(root / "media.env")
    assert env["OZMA_JELLYFIN_COMPAT"] == "1"
    assert env["OZMA_JELLYFIN_COMPAT_DB"] == str(root / "state" / "jellyfin-compat.sqlite")
    assert service.validate_service(root)["ok"] is True
    assert service.preflight_service(root)["ok"] is True

    started = service.start_service(root, timeout=45)
    try:
        assert started["ok"] is True, started
        assert started["health"]["media_catalog"]["item_count"] == 0
        origin = f"http://127.0.0.1:{port}"
        with httpx.Client(timeout=20, trust_env=False, follow_redirects=False) as client:
            public = client.get(origin + "/System/Info/Public")
            assert public.status_code == 200
            assert public.json()["ServerName"] == "MediaCompat"
            login = client.post(origin + "/Users/AuthenticateByName", json={
                "Username": env["OZMA_MEDIA_SERVICE_LOGIN_USERNAME"],
                "Pw": env["OZMA_MEDIA_SERVICE_LOGIN_PASSWORD"],
            })
            assert login.status_code == 200, login.text
            emby_token = login.json()["AccessToken"]
            me = client.get(origin + "/Users/Me", headers={"X-Emby-Token": emby_token})
            assert me.status_code == 200
            assert me.json()["Id"] == env["OZMA_MEDIA_PRINCIPAL_USER_ID"]
            assert client.get(origin + "/Users/Me").status_code == 401
            assert client.get(origin + "/api/v1/nodes").status_code == 404
            assert client.get(origin + "/api/v1/users").status_code == 404
            assert client.get(origin + "/api/v1/media/health").status_code == 401
        compat_db = root / "state" / "jellyfin-compat.sqlite"
        assert compat_db.is_file()
        assert stat.S_IMODE(compat_db.stat().st_mode) == 0o600
    finally:
        stopped = service.stop_service(root, timeout=10)
    assert stopped["ok"] is True
    assert stopped["stopped"] is True
