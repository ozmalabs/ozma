# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""JWT signing key is dedicated, persistent and purpose-separated."""

import json
import stat
import sys
from pathlib import Path
from types import SimpleNamespace

import pytest
from fastapi.testclient import TestClient

sys.path.insert(0, str(Path(__file__).parent.parent.parent.parent / "controller"))
pytestmark = pytest.mark.unit

from auth import (  # noqa: E402
    ENV_JWT_KEY_FILE, AuthConfig, create_jwt, jwt_key_path, load_jwt_keypair,
    verify_jwt,
)
from key_at_rest import (  # noqa: E402
    KeyDecryptError, MASTER_KEY_FILENAME, UnsafeKeyFileError,
)


@pytest.fixture(autouse=True)
def _isolated_env(monkeypatch):
    monkeypatch.delenv(ENV_JWT_KEY_FILE, raising=False)
    monkeypatch.delenv("OZMA_CONTROLLER_MASTER_KEY_FILE", raising=False)
    monkeypatch.delenv("OZMA_CONTROLLER_KEY_PASSPHRASE_FILE", raising=False)


def _mode(path: Path) -> int:
    return stat.S_IMODE(path.stat().st_mode)


def _master(tmp_path: Path) -> Path:
    return tmp_path / "state" / MASTER_KEY_FILENAME


def _load(tmp_path: Path, name: str = "controller-jwt.key"):
    return load_jwt_keypair(
        tmp_path / name, master_key_path=_master(tmp_path),
    )


def _mesh(tmp_path):
    from pairing import MeshCA

    ca = MeshCA(registry_path=tmp_path / "mesh_registry.json")
    ca.initialise()
    return ca


def test_generated_key_is_encrypted_0600_and_persistent(tmp_path):
    path = tmp_path / "controller-jwt.key"
    keypair = _load(tmp_path)
    assert _mode(path) == 0o600
    envelope = json.loads(path.read_text())
    assert envelope["purpose"] == "jwt-signing"
    assert envelope["alg"] == "AES-256-GCM"
    master = _master(tmp_path)
    assert _mode(master) == 0o600
    assert len(master.read_bytes()) == 32

    again = _load(tmp_path)
    assert again.public_key == keypair.public_key


def test_jwt_key_is_separate_from_mesh_keys(tmp_path):
    mesh = _mesh(tmp_path)
    jwt_kp = _load(tmp_path)
    assert jwt_kp.public_key != mesh.controller_keypair.public_key
    assert jwt_kp.public_key != mesh.ca_public_key

    token = create_jwt(jwt_kp, ["admin"], subject="user-1")
    assert verify_jwt(token, jwt_kp.public_key)["sub"] == "user-1"
    assert verify_jwt(token, mesh.controller_keypair.public_key) is None
    assert verify_jwt(token, mesh.ca_public_key) is None

    # A token signed by the mesh identity key (legacy behaviour) is not
    # accepted by the dedicated JWT verifier.
    legacy = create_jwt(mesh.controller_keypair, ["admin"])
    assert verify_jwt(legacy, jwt_kp.public_key) is None


def test_missing_key_generates_new_and_invalidates_old_tokens(tmp_path):
    mesh = _mesh(tmp_path)
    legacy = create_jwt(mesh.controller_keypair, ["admin"])
    jwt_kp = _load(tmp_path)
    assert verify_jwt(legacy, jwt_kp.public_key) is None
    assert verify_jwt(create_jwt(jwt_kp, ["admin"]), jwt_kp.public_key) is not None


def test_env_path_selects_key_file(tmp_path, monkeypatch):
    path = tmp_path / "operator" / "jwt.key"
    monkeypatch.setenv(ENV_JWT_KEY_FILE, str(path))
    assert jwt_key_path() == path
    keypair = load_jwt_keypair(master_key_path=_master(tmp_path))
    assert path.exists()
    assert load_jwt_keypair(
        master_key_path=_master(tmp_path),
    ).public_key == keypair.public_key


def test_raw_operator_seed_is_accepted(tmp_path):
    from transport import IdentityKeyPair

    source = IdentityKeyPair.generate()
    seed_file = tmp_path / "seed.key"
    seed_file.write_bytes(source.private_key[:32])
    seed_file.chmod(0o600)
    loaded = load_jwt_keypair(seed_file)
    assert loaded.public_key == source.public_key


def test_raw_operator_seed_with_insecure_mode_rejected(tmp_path):
    source = b"x" * 32
    seed_file = tmp_path / "seed.key"
    seed_file.write_bytes(source)
    seed_file.chmod(0o644)
    with pytest.raises(UnsafeKeyFileError):
        load_jwt_keypair(seed_file)


def test_wrong_master_key_rejected_without_regeneration(tmp_path):
    path = tmp_path / "controller-jwt.key"
    keypair = _load(tmp_path)
    before = path.read_bytes()
    master = _master(tmp_path)
    original_master = master.read_bytes()
    master.write_bytes(bytes(32))
    master.chmod(0o600)
    with pytest.raises(KeyDecryptError):
        _load(tmp_path)
    assert path.read_bytes() == before
    assert master.read_bytes() == bytes(32)

    # Restoring the correct master key restores the same identity; the
    # controller never regenerated the JWT key or the master key.
    master.write_bytes(original_master)
    master.chmod(0o600)
    assert _load(tmp_path).public_key == keypair.public_key


def test_api_uses_dedicated_key_not_mesh_identity(tmp_path):
    from api import build_app
    from scenarios import ScenarioManager
    from state import AppState

    mesh = _mesh(tmp_path)
    jwt_kp = _load(tmp_path)
    state = AppState()
    app = build_app(
        state,
        ScenarioManager(tmp_path / "scenarios.json", state),
        auth_config=AuthConfig(enabled=True),
        mesh_ca=SimpleNamespace(controller_keypair=mesh.controller_keypair),
        jwt_keypair=jwt_kp,
    )
    client = TestClient(app)
    good = create_jwt(jwt_kp, ["read"], subject="user-1")
    legacy = create_jwt(mesh.controller_keypair, ["read"])
    assert client.get(
        "/api/v1/status", headers={"Authorization": f"Bearer {good}"},
    ).status_code == 200
    assert client.get(
        "/api/v1/status", headers={"Authorization": f"Bearer {legacy}"},
    ).status_code == 401
