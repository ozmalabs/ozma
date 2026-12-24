"""Exercise the isolated media service, including its real foreground child."""

import json
import os
from pathlib import Path
import stat

import httpx
import pytest

from tests.unit.test_ozma_media_service import _make_synthetic_video, _setup_root, service
from controller.auth import MEDIA_CONTENT_AUDIENCE, create_jwt, load_jwt_keypair, verify_jwt

pytestmark = pytest.mark.unit


@pytest.fixture
def isolated(tmp_path, monkeypatch):
    for name in ("OZMA_CONTROLLER_MASTER_KEY_FILE", "OZMA_CONTROLLER_KEY_PASSPHRASE_FILE"):
        monkeypatch.delenv(name, raising=False)
    root, _, _ = _setup_root(tmp_path)
    return root


def _configure(root, key):
    with (root / "media.env").open("a") as output:
        output.write(f"\nOZMA_MEDIA_TICKET_KEY_FILE={key}\n")


def test_ticket_key_opt_in_and_read_only_preflight(isolated, monkeypatch):
    root = isolated
    key = root / "state" / "custom-ticket.key"
    monkeypatch.setenv(service.TICKET_KEY_ENV, str(key))
    monkeypatch.setenv(service.PREVIOUS_TICKET_KEY_ENV, str(key))
    default = service.validate_service(root)
    assert default["ok"] and not default["config"]["media_ticket_key_configured"]
    assert not default["config"]["media_ticket_previous_public_key_configured"]
    _configure(root, key)
    for check in (service.validate_service, service.preflight_service):
        result = check(root)
        assert result["ok"] and result["config"]["media_ticket_key_configured"]
        assert key.name not in json.dumps(result)
        assert not key.exists()
        assert not (root / "state/controller-jwt.key").exists()
    key.write_bytes(os.urandom(32))
    key.chmod(0o600)
    assert service.preflight_service(root)["ok"]
    assert not (root / "state/controller-jwt.key").exists()


@pytest.mark.parametrize("case", ["relative", "live", "login", "master", "index", "source", "hls",
                                  "symlink", "hardlink", "parent", "mode", "malformed", "copied"])
def test_invalid_ticket_key_fails_closed(isolated, case):
    root = isolated
    state = root / "state"
    key = state / "custom-ticket.key"
    jwt = state / "controller-jwt.key"
    master = state / "controller-master.key"
    if case == "relative":
        key = Path(key.name)
    elif case == "live":
        key = Path("/var/lib/ozma") / key.name
    elif case == "login":
        key = jwt
    elif case == "master":
        key = master
    elif case == "index":
        key = state / "media-index.sqlite"
    elif case in ("source", "hls"):
        key = root / ("media" if case == "source" else "hls") / key.name
    elif case == "symlink":
        key.symlink_to(state / "absent")
    elif case == "hardlink":
        key.hardlink_to(master)
    elif case == "parent":
        key = root / "unsafe" / key.name
        key.parent.mkdir()
        key.parent.chmod(0o755)
    elif case == "copied":
        load_jwt_keypair(jwt, master_key_path=master)
        key.write_bytes(jwt.read_bytes())
        key.chmod(0o600)
    else:
        key.write_bytes(b"invalid-private-material" if case == "malformed" else os.urandom(32))
        key.chmod(0o600 if case == "malformed" else 0o644)
    _configure(root, key)
    result = service.preflight_service(root)
    assert not result["ok"]
    assert any(c["name"] == service.TICKET_KEY_ENV.lower() and not c["ok"] for c in result["checks"])
    assert "invalid-private-material" not in json.dumps(result)
    assert "custom-ticket.key" not in json.dumps(result)


@pytest.mark.parametrize("relative", [
    "state/media-index.sqlite-journal", "state/custom-compat.sqlite-wal", "state/custom-playback.sqlite-shm",
    "run/controller.pid", "logs/controller.log", "state/users.json.lock", "state/users.tmp", "state/scenarios.json",
])
def test_missing_ticket_key_cannot_claim_service_files(isolated, relative):
    root = isolated
    key = root / relative
    with (root / "media.env").open("a") as output:
        output.write(f"\nOZMA_JELLYFIN_COMPAT_DB={root}/state/custom-compat.sqlite\n")
        output.write(f"OZMA_MEDIA_PLAYBACK_DB={root}/state/custom-playback.sqlite\n")
    _configure(root, key)
    if relative == "state/users.json.lock":
        key.unlink(missing_ok=True)
    assert not key.exists()
    for check in (service.validate_service, service.preflight_service):
        result = check(root)
        assert not result["ok"]
        assert any(c["name"] == service.TICKET_KEY_ENV.lower() and not c["ok"] for c in result["checks"])
        assert not key.exists()
        assert not (root / "state/controller-jwt.key").exists()


@pytest.mark.parametrize('missing', ['media-ticket.key', 'controller-jwt.key'])
def test_validation_does_not_replace_disappearing_key(isolated, monkeypatch, missing):
    from controller import auth

    state = isolated / 'state'
    _configure(isolated, state / 'media-ticket.key')
    for name in ('media-ticket.key', 'controller-jwt.key'):
        load_jwt_keypair(state / name, master_key_path=state / 'controller-master.key')

    def remove_before_load(path, **kwargs):
        if path == state / missing:
            path.unlink()
        return load_jwt_keypair(path, **kwargs)

    monkeypatch.setattr(auth, 'load_jwt_keypair', remove_before_load)
    result = service.validate_service(isolated)
    assert not result['ok']
    assert not (state / missing).exists()


@pytest.mark.parametrize("case", [
    "alone", "missing", "relative", "traversal", "symlink", "hardlink", "mode", "directory",
    "reserved", "current-path", "login", "duplicate", "private", "encrypted", "invalid", "long",
])
def test_invalid_overlap_rejected_before_start(isolated, case):
    root = isolated
    state = root / "state"
    master = state / "controller-master.key"
    current = state / "new-ticket.key"
    previous = state / "old-ticket.pub"
    old_path = state / "old-ticket.key"
    old = load_jwt_keypair(old_path, master_key_path=master)
    data = old.public_key
    if case == "login":
        data = load_jwt_keypair(state / "controller-jwt.key", master_key_path=master).public_key
    elif case == "duplicate":
        data = load_jwt_keypair(current, master_key_path=master).public_key
    elif case == "private":
        data = old.private_key
    elif case == "encrypted":
        data = old_path.read_bytes()
    elif case == "invalid":
        data = bytes(32)
    elif case == "long":
        data += b"\n"
    elif case == "reserved":
        previous = state / "media-index.sqlite-wal"
    elif case == "current-path":
        previous = current
    if case == "directory":
        previous.mkdir(mode=0o700)
    elif case != "missing":
        previous.write_bytes(data)
        previous.chmod(0o644 if case == "mode" else 0o600)
    if case == "symlink":
        alias = state / "alias.pub"
        alias.symlink_to(previous)
        previous = alias
    elif case == "hardlink":
        (state / "alias.pub").hardlink_to(previous)
    elif case == "relative":
        previous = Path(previous.name)
    elif case == "traversal":
        previous = state / ".." / "state" / previous.name
    if case != "alone":
        _configure(root, current)
    with (root / "media.env").open("a") as output:
        output.write(f"\n{service.PREVIOUS_TICKET_KEY_ENV}={previous}\n")
    for check in (service.validate_service, service.preflight_service, service.start_service):
        result = check(root)
        assert not result["ok"]
        assert service.PREVIOUS_TICKET_KEY_ENV in json.dumps(result)
        assert "old-ticket.pub" not in json.dumps(result)
    with pytest.raises(service.ServiceError):
        service._media_ticket_keys(root, service._read_env_file(root / "media.env"))
    if case not in ("duplicate", "current-path"):
        assert not current.exists()


def test_run_restart_media_only_signing_rotation_and_backup(isolated):
    root = isolated
    key = root / "state/custom-ticket.key"
    _configure(root, key)
    _make_synthetic_video(root / "media" / "Ticket.mp4")
    assert service.scan_library(root)["ok"]
    env = service._read_env_file(root / "media.env")
    master = Path(env["OZMA_CONTROLLER_MASTER_KEY_FILE"])
    try:
        started = service.start_service(root)
        assert started["ok"], started
        assert stat.S_IMODE(key.stat().st_mode) == 0o600
        envelope = key.read_bytes()
        assert json.loads(envelope)["alg"] == "AES-256-GCM"
        login = load_jwt_keypair(env["OZMA_JWT_KEY_FILE"], master_key_path=master)
        media = load_jwt_keypair(key, master_key_path=master)
        assert media.public_key != login.public_key
        with httpx.Client(base_url=started["origin"], trust_env=False, timeout=15) as client:
            response = client.post("/api/v1/auth/token", json={
                "username": env[service.LOGIN_USERNAME_ENV], "password": env[service.LOGIN_PASSWORD_ENV],
            })
            response.raise_for_status()
            token = response.json()["token"]
            assert verify_jwt(token, login.public_key)
            assert verify_jwt(token, media.public_key) is None
            headers = {"Authorization": f"Bearer {token}"}
            browse = client.get("/api/v1/media/catalog/browse", headers=headers)
            offer = "ozma-local:" + browse.json()["items"][0]["provider_item_id"]
            issued = client.post(f"/api/v1/media/offers/{offer}/content-ticket", headers=headers)
            issued.raise_for_status()
            ticket = issued.cookies["ozma_media_content"]
            assert verify_jwt(ticket, media.public_key, MEDIA_CONTENT_AUDIENCE)
            assert verify_jwt(ticket, login.public_key, MEDIA_CONTENT_AUDIENCE) is None
            forged = create_jwt(media, ["admin"], subject=env["OZMA_MEDIA_PRINCIPAL_USER_ID"])
            assert client.get("/api/v1/users/me", headers={"Authorization": f"Bearer {forged}"}).status_code == 401
            content = issued.json()["content_url"]
        restarted = service.restart_service(root)
        assert restarted["ok"] and restarted["pid"] != started["pid"]
        assert key.read_bytes() == envelope
        with httpx.Client(base_url=restarted["origin"], trust_env=False, timeout=15) as client:
            assert client.get(content, headers={"Cookie": f"ozma_media_content={ticket}"}).status_code == 200
            assert client.get("/api/v1/users/me", headers=headers).status_code == 200
        backup = service.backup_service(root, include_config=True)
        assert backup["ok"]
        assert set((root / "backups").iterdir()) == {Path(backup[k]) for k in ("backup", "config_backup")}
        for path in (root / "backups").iterdir():
            data = path.read_bytes()
            assert envelope not in data and media.private_key[:32] not in data
        assert key.name not in json.dumps([started, restarted, backup])

        previous = root / "state/old-ticket.pub"
        previous.write_bytes(media.public_key)
        previous.chmod(0o600)
        key.unlink()
        env_file = root / "media.env"
        current_only = env_file.read_text()
        env_file.write_text(current_only + f"{service.PREVIOUS_TICKET_KEY_ENV}={previous}\n")
        check = service.validate_service(root)
        assert check["ok"] and check["config"]["media_ticket_previous_public_key_configured"]
        assert previous.name not in json.dumps(check) and not key.exists()
        overlap = service.restart_service(root)
        assert overlap["ok"], overlap
        new = load_jwt_keypair(key, master_key_path=master)
        assert new.public_key != media.public_key
        with httpx.Client(base_url=overlap["origin"], trust_env=False, timeout=15) as client:
            assert client.get("/api/v1/users/me", headers=headers).status_code == 200
            issued = client.post(f"/api/v1/media/offers/{offer}/content-ticket", headers=headers)
            issued.raise_for_status()
            fresh = issued.cookies["ozma_media_content"]
            assert verify_jwt(fresh, new.public_key, MEDIA_CONTENT_AUDIENCE)
            assert verify_jwt(fresh, media.public_key, MEDIA_CONTENT_AUDIENCE) is None
            client.cookies.clear()
            for cookie in (ticket, fresh):
                assert client.get(content, headers={"Cookie": f"ozma_media_content={cookie}"}).status_code == 200
            assert client.get("/api/v1/users/me", headers={"Authorization": f"Bearer {forged}"}).status_code == 401

        env_file.write_text(current_only)  # Leave the public file in place: no auto-discovery.
        retired = service.restart_service(root)
        assert retired["ok"], retired
        with httpx.Client(base_url=retired["origin"], trust_env=False, timeout=15) as client:
            assert client.get(content, headers={"Cookie": f"ozma_media_content={ticket}"}).status_code == 401
            assert client.get(content, headers={"Cookie": f"ozma_media_content={fresh}"}).status_code == 200
            assert client.get("/api/v1/users/me", headers=headers).status_code == 200
    finally:
        service.stop_service(root)
