# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Fail-closed tests for controller A/B OTA verification."""

from __future__ import annotations

import base64
import hashlib
import json
import subprocess
import sys
import time
import urllib.request
from pathlib import Path
from types import SimpleNamespace

import pytest

sys.path.insert(0, str(Path(__file__).parent.parent.parent.parent / "controller"))

pytestmark = pytest.mark.unit

try:
    from ota_envelope import HAVE_ML_DSA as _HAVE_ML_DSA
except ImportError:  # pragma: no cover
    _HAVE_ML_DSA = False
requires_ml_dsa = pytest.mark.skipif(
    not _HAVE_ML_DSA, reason="cryptography ML-DSA support is unavailable"
)

ARTIFACT = b"ozma-controller-image-v9.9.9\n"
DEVICE = "/dev/fake-inactive"


@pytest.fixture
def env(tmp_path, monkeypatch):
    """UpdateManager with a valid key and all filesystem/device writes isolated."""
    import update_manager as um
    from transport import IdentityKeyPair

    kp = IdentityKeyPair.generate()
    monkeypatch.setattr(um, "BOOT_CONFIG_PATH", tmp_path / "ozma-boot.json")
    monkeypatch.setattr(um, "SYSLINUX_CFG", tmp_path / "syslinux.cfg")
    monkeypatch.setattr(um, "UPDATE_TMP_PATH", tmp_path / "ozma-update.img")
    monkeypatch.setattr(
        um.BootConfig, "inactive_device", property(lambda self: DEVICE)
    )
    mgr = um.UpdateManager(firmware_ca_pubkey=kp.public_key)
    return SimpleNamespace(um=um, mgr=mgr, kp=kp, tmp_path=tmp_path)


@pytest.fixture
def legacy_env(env):
    """Manager explicitly opted into the raw Ed25519 migration window."""
    env.mgr = env.um.UpdateManager(
        firmware_ca_pubkey=env.kp.public_key, allow_legacy_raw_ed25519=True
    )
    env.allow_legacy = True
    return env


@pytest.fixture
def no_write(monkeypatch):
    """Fail the test if anything invokes a subprocess (notably dd)."""
    calls: list[list[str]] = []

    def fake_run(cmd, *args, **kwargs):
        calls.append(list(cmd))
        pytest.fail(f"subprocess must not run on a rejected update: {cmd}")

    monkeypatch.setattr(subprocess, "run", fake_run)
    return calls


_VALID_SIGNATURE = object()


def _raw_sign(env, data: bytes = ARTIFACT) -> str:
    return base64.b64encode(env.kp.sign(data)).decode("ascii")


def _envelope(
    env,
    data: bytes = ARTIFACT,
    *,
    version: str = "9.9.9",
    channel: str = "stable",
    release_id: str = "release-9.9.9",
    key_id: str = "ota-signing",
    algorithm: str = "ed25519",
    signed: bool = True,
) -> dict:
    from ota_envelope import build_envelope, build_payload

    now = int(time.time())
    payload = build_payload(
        artifact_sha256=hashlib.sha256(data).hexdigest(),
        version=version,
        channel=channel,
        release_id=release_id,
        algorithm=algorithm,
        key_id=key_id,
        issued_at=now - 30,
        expires_at=now + 3600,
        now=now,
    )
    return build_envelope(payload, env.kp) if signed else {"payload": payload}


def _info(
    env,
    *,
    data: bytes = ARTIFACT,
    signature: str | dict | None | object = _VALID_SIGNATURE,
    **overrides,
):
    envelope = (
        _envelope(env, data) if signature is _VALID_SIGNATURE else signature
    )
    info = {
        "available": True,
        "version": "9.9.9",
        "release_id": "release-9.9.9",
        "channel": "stable",
        "url": "https://updates.example/ozma.img",
        "sha256": hashlib.sha256(data).hexdigest(),
        "signature": envelope,
    }
    info.update(overrides)
    return info


def _download_writer(monkeypatch, data: bytes = ARTIFACT):
    def fake_urlretrieve(url, dest):
        Path(dest).write_bytes(data)

    monkeypatch.setattr(urllib.request, "urlretrieve", fake_urlretrieve)


async def test_missing_key_disables_updates(tmp_path, monkeypatch):
    import update_manager as um

    monkeypatch.setattr(um, "BOOT_CONFIG_PATH", tmp_path / "ozma-boot.json")
    mgr = um.UpdateManager(firmware_ca_pubkey=None)
    calls: list[str] = []
    monkeypatch.setattr(
        urllib.request, "urlretrieve", lambda *a, **k: calls.append("download")
    )
    monkeypatch.setattr(
        urllib.request, "urlopen", lambda *a, **k: calls.append("urlopen")
    )
    monkeypatch.setattr(subprocess, "run", lambda *a, **k: calls.append("run"))

    status = mgr.status()
    assert status["enabled"] is False
    assert status["disabled_reason"] == "signing_key_missing"
    assert "not supplied" in status["disabled_detail"]
    assert status["signing_key_fingerprint"] is None

    update = {
        "version": "9.9.9",
        "url": "https://updates.example/ozma.img",
        "sha256": hashlib.sha256(ARTIFACT).hexdigest(),
        "signature": base64.b64encode(b"\x00" * 64).decode(),
    }
    applied = await mgr.apply_update(update)
    assert applied.ok is False
    assert applied.error == um.UpdateError.DISABLED
    checked = await mgr.check_for_update()
    assert checked.available is False
    assert checked.error == um.UpdateError.DISABLED
    assert calls == []


@pytest.mark.parametrize(
    ("key", "reason"),
    [
        (b"", "signing_key_missing"),
        (b"\x01" * 31, "signing_key_malformed"),
        (b"\x01" * 33, "signing_key_malformed"),
        ("not-bytes", "signing_key_malformed"),
    ],
)
async def test_missing_or_malformed_key_disables_updates(
    tmp_path, monkeypatch, key, reason
):
    import update_manager as um

    monkeypatch.setattr(um, "BOOT_CONFIG_PATH", tmp_path / "ozma-boot.json")
    mgr = um.UpdateManager(firmware_ca_pubkey=key)

    assert mgr.enabled is False
    status = mgr.status()
    assert status["enabled"] is False
    assert status["disabled_reason"] == reason
    assert status["disabled_detail"]
    result = await mgr.apply_update(_info(SimpleNamespace(kp=None), signature=""))
    assert result.error == um.UpdateError.DISABLED


async def test_unavailable_crypto_backend_disables_updates(tmp_path, monkeypatch):
    import update_manager as um

    monkeypatch.setattr(um, "BOOT_CONFIG_PATH", tmp_path / "ozma-boot.json")
    monkeypatch.setattr(um, "_HAS_CRYPTO", False)
    mgr = um.UpdateManager(firmware_ca_pubkey=b"\x01" * 32)

    assert mgr.enabled is False
    status = mgr.status()
    assert status["disabled_reason"] == "crypto_unavailable"
    assert "Ed25519" in status["disabled_detail"]
    result = await mgr.apply_update(
        {
            "url": "https://updates.example/ozma.img",
            "sha256": hashlib.sha256(ARTIFACT).hexdigest(),
            "signature": base64.b64encode(b"\x00" * 64).decode(),
        }
    )
    assert result.error == um.UpdateError.DISABLED


@pytest.mark.parametrize("signature", ["", "   ", None])
async def test_missing_signature_rejects_before_download(
    env, monkeypatch, no_write, signature
):
    def unexpected_download(*args, **kwargs):
        pytest.fail("missing signature must not download")

    monkeypatch.setattr(urllib.request, "urlretrieve", unexpected_download)
    result = await env.mgr.apply_update(_info(env, signature=signature))

    assert result.ok is False
    assert result.error == env.um.UpdateError.SIGNATURE_MISSING
    assert no_write == []
    assert not env.um.UPDATE_TMP_PATH.exists()


async def test_malformed_signature_rejects_before_download(
    legacy_env, monkeypatch, no_write
):
    env = legacy_env
    def unexpected_download(*args, **kwargs):
        pytest.fail("malformed signature must not download")

    monkeypatch.setattr(urllib.request, "urlretrieve", unexpected_download)
    result = await env.mgr.apply_update(_info(env, signature="not base64 !!!"))

    assert result.ok is False
    assert result.error == env.um.UpdateError.SIGNATURE_MALFORMED
    assert no_write == []


async def test_wrong_length_signature_rejects_before_download(
    legacy_env, monkeypatch, no_write
):
    env = legacy_env
    def unexpected_download(*args, **kwargs):
        pytest.fail("wrong-length signature must not download")

    monkeypatch.setattr(urllib.request, "urlretrieve", unexpected_download)
    short = base64.b64encode(b"\x00" * 32).decode()
    result = await env.mgr.apply_update(_info(env, signature=short))

    assert result.ok is False
    assert result.error == env.um.UpdateError.SIGNATURE_LENGTH
    assert "64 bytes" in result.detail
    assert no_write == []


async def test_bad_signature_rejects_before_write(
    legacy_env, monkeypatch, no_write
):
    env = legacy_env
    _download_writer(monkeypatch)
    bad_signature = base64.b64encode(b"\x00" * 64).decode()
    result = await env.mgr.apply_update(_info(env, signature=bad_signature))

    assert result.ok is False
    assert result.error == env.um.UpdateError.SIGNATURE_INVALID
    assert no_write == []
    assert not env.um.UPDATE_TMP_PATH.exists()
    assert env.mgr.config.active_slot == "a"


async def test_sha256_mismatch_rejects_before_write(env, monkeypatch, no_write):
    _download_writer(monkeypatch)
    other = b"different artifact"
    wrong_hash = hashlib.sha256(other).hexdigest()
    result = await env.mgr.apply_update(
        _info(env, sha256=wrong_hash, signature=_envelope(env, other))
    )

    assert result.ok is False
    assert result.error == env.um.UpdateError.HASH_MISMATCH
    assert no_write == []
    assert not env.um.UPDATE_TMP_PATH.exists()


async def test_valid_signature_is_accepted(env, monkeypatch):
    _download_writer(monkeypatch)
    calls: list[list[str]] = []

    def fake_run(cmd, *args, **kwargs):
        calls.append(list(cmd))
        return subprocess.CompletedProcess(cmd, 0, b"", b"")

    monkeypatch.setattr(subprocess, "run", fake_run)
    result = await env.mgr.apply_update(_info(env))

    assert result.ok is True
    assert result.error is None
    dd_calls = [cmd for cmd in calls if cmd and cmd[0] == "dd"]
    assert len(dd_calls) == 1
    assert dd_calls[0][1] == f"if={env.um.UPDATE_TMP_PATH}"
    assert dd_calls[0][2] == f"of={DEVICE}"
    assert env.mgr.config.active_slot == "b"
    assert env.mgr.status()["last_error"] is None
    assert not env.um.UPDATE_TMP_PATH.exists()


async def test_check_network_failure_is_typed(env, monkeypatch):
    def fail_request(*args, **kwargs):
        raise OSError("update server unreachable")

    monkeypatch.setattr(urllib.request, "urlopen", fail_request)
    result = await env.mgr.check_for_update()

    assert result.available is False
    assert result.error == env.um.UpdateError.CHECK_FAILED
    assert "unreachable" in result.detail


@pytest.mark.parametrize(
    ("field", "value", "error"),
    [
        ("format", "ozma-ota-v1", "envelope_mismatch"),
        ("channel", "nightly", "envelope_mismatch"),
        ("sha256", "0" * 64, "envelope_mismatch"),
        ("key_id", "other-key", "envelope_mismatch"),
        ("version", "9.9.8", "envelope_mismatch"),
    ],
)
async def test_v2_envelope_metadata_tamper_is_rejected_before_download(
    env, monkeypatch, no_write, field, value, error
):
    def unexpected_download(*args, **kwargs):
        pytest.fail("tampered envelope must not download")

    monkeypatch.setattr(urllib.request, "urlretrieve", unexpected_download)
    envelope = _envelope(env)
    envelope["payload"][field] = value
    result = await env.mgr.apply_update(_info(env, signature=envelope))

    assert result.ok is False
    assert result.error == env.um.UpdateError(error)
    assert no_write == []


async def test_v2_expired_and_rollback_signatures_are_rejected(env, monkeypatch, no_write):
    from ota_envelope import build_envelope, build_payload

    def unexpected_download(*args, **kwargs):
        pytest.fail("rejected envelope must not download")

    monkeypatch.setattr(urllib.request, "urlretrieve", unexpected_download)
    now = int(time.time())
    expired = build_payload(
        artifact_sha256=hashlib.sha256(ARTIFACT).hexdigest(),
        version="9.9.9",
        channel="stable",
        release_id="release-9.9.9",
        algorithm="ed25519",
        key_id="ota-signing",
        issued_at=now - 7200,
        expires_at=now - 3600,
        now=now,
    )
    result = await env.mgr.apply_update(
        _info(env, signature=build_envelope(expired, env.kp))
    )
    assert result.error == env.um.UpdateError.EXPIRED
    assert no_write == []

    env.mgr._config.slot_a.version = "10.0.0"
    result = await env.mgr.apply_update(_info(env))
    assert result.error == env.um.UpdateError.ROLLBACK
    assert no_write == []


async def test_legacy_raw_signature_requires_explicit_policy(env, monkeypatch, no_write):
    raw = _raw_sign(env)
    result = await env.mgr.apply_update(_info(env, signature=raw))
    assert result.error == env.um.UpdateError.SIGNATURE_LEGACY_REJECTED
    assert no_write == []

    legacy_mgr = env.um.UpdateManager(
        firmware_ca_pubkey=env.kp.public_key, allow_legacy_raw_ed25519=True
    )
    _download_writer(monkeypatch)
    calls: list[list[str]] = []

    def fake_run(cmd, *args, **kwargs):
        calls.append(list(cmd))
        return subprocess.CompletedProcess(cmd, 0, b"", b"")

    monkeypatch.setattr(subprocess, "run", fake_run)
    result = await legacy_mgr.apply_update(_info(env, signature=raw))
    assert result.ok is True
    assert any(cmd and cmd[0] == "dd" for cmd in calls)


@requires_ml_dsa
async def test_ml_dsa_v2_sign_and_verify(tmp_path, monkeypatch):
    from cryptography.hazmat.primitives import serialization
    from cryptography.hazmat.primitives.asymmetric.mldsa import MLDSA65PrivateKey
    from ota_envelope import ML_DSA_65, build_envelope, build_payload

    import update_manager as um

    monkeypatch.setattr(um, "BOOT_CONFIG_PATH", tmp_path / "ozma-boot.json")
    monkeypatch.setattr(um, "SYSLINUX_CFG", tmp_path / "syslinux.cfg")
    monkeypatch.setattr(um, "UPDATE_TMP_PATH", tmp_path / "ozma-update.img")
    monkeypatch.setattr(
        um.BootConfig, "inactive_device", property(lambda self: DEVICE)
    )
    key = MLDSA65PrivateKey.generate()
    public = key.public_key().public_bytes(
        serialization.Encoding.Raw, serialization.PublicFormat.Raw
    )
    mgr = um.UpdateManager(
        firmware_ca_pubkey=public,
        signing_algorithm=ML_DSA_65,
        key_id="ota-ml",
    )
    now = int(time.time())
    payload = build_payload(
        artifact_sha256=hashlib.sha256(ARTIFACT).hexdigest(),
        version="9.9.9",
        channel="stable",
        release_id="release-9.9.9",
        algorithm=ML_DSA_65,
        key_id="ota-ml",
        issued_at=now - 30,
        expires_at=now + 3600,
        now=now,
    )
    info = {
        "version": "9.9.9",
        "release_id": "release-9.9.9",
        "channel": "stable",
        "url": "https://updates.example/ozma.img",
        "sha256": hashlib.sha256(ARTIFACT).hexdigest(),
        "signature": build_envelope(payload, key),
    }
    _download_writer(monkeypatch)
    calls: list[list[str]] = []

    def fake_run(cmd, *args, **kwargs):
        calls.append(list(cmd))
        return subprocess.CompletedProcess(cmd, 0, b"", b"")

    monkeypatch.setattr(subprocess, "run", fake_run)
    result = await mgr.apply_update(info)
    assert result.ok is True
    assert any(cmd and cmd[0] == "dd" for cmd in calls)


def test_sign_release_v2_round_trip_and_metadata_tamper(tmp_path):
    import importlib.util

    scripts = Path(__file__).resolve().parents[3] / "controller" / "scripts"
    spec = importlib.util.spec_from_file_location(
        "sign_release_test", scripts / "sign_release.py"
    )
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(module)

    from transport import IdentityKeyPair

    key = IdentityKeyPair.generate()
    now = int(time.time())
    artifact = tmp_path / "ozma-update-1.2.3.img"
    artifact.write_bytes(ARTIFACT)
    sig_path = module._sign_artifact(
        artifact,
        key.private_key,
        algorithm="ed25519",
        key_id="ota-signing",
        channel="stable",
        release_id="release-1.2.3",
        version="1.2.3",
        issued_at=now - 30,
        expires_at=now + 3600,
        legacy_raw=False,
    )
    assert sig_path.suffixes[-2:] == [".sig", ".json"]
    module._verify_artifact(
        artifact,
        key.public_key,
        algorithm="ed25519",
        key_id="ota-signing",
        channel="stable",
        release_id="release-1.2.3",
        version="1.2.3",
        legacy_raw=False,
    )

    envelope = json.loads(sig_path.read_text())
    envelope["payload"]["channel"] = "nightly"
    import ota_envelope

    with pytest.raises(ota_envelope.OtaEnvelopeError) as exc:
        ota_envelope.verify_envelope(
            envelope,
            public_key=key.public_key,
            algorithm="ed25519",
            key_id="ota-signing",
            now=now,
            expected_sha256=hashlib.sha256(ARTIFACT).hexdigest(),
            expected_channel="stable",
        )
    assert exc.value.code in {"channel", "signature"}

