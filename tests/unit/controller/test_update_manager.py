# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Fail-closed tests for controller A/B OTA verification."""

from __future__ import annotations

import base64
import hashlib
import subprocess
import sys
import urllib.request
from pathlib import Path
from types import SimpleNamespace

import pytest

sys.path.insert(0, str(Path(__file__).parent.parent.parent.parent / "controller"))

pytestmark = pytest.mark.unit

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
def no_write(monkeypatch):
    """Fail the test if anything invokes a subprocess (notably dd)."""
    calls: list[list[str]] = []

    def fake_run(cmd, *args, **kwargs):
        calls.append(list(cmd))
        pytest.fail(f"subprocess must not run on a rejected update: {cmd}")

    monkeypatch.setattr(subprocess, "run", fake_run)
    return calls


_VALID_SIGNATURE = object()


def _sign(env, data: bytes = ARTIFACT) -> str:
    return base64.b64encode(env.kp.sign(data)).decode("ascii")


def _info(
    env,
    *,
    data: bytes = ARTIFACT,
    signature: str | None | object = _VALID_SIGNATURE,
    **overrides,
):
    info = {
        "available": True,
        "version": "9.9.9",
        "url": "https://updates.example/ozma.img",
        "sha256": hashlib.sha256(data).hexdigest(),
        "signature": (
            _sign(env, data) if signature is _VALID_SIGNATURE else signature
        ),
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
    env, monkeypatch, no_write
):
    def unexpected_download(*args, **kwargs):
        pytest.fail("malformed signature must not download")

    monkeypatch.setattr(urllib.request, "urlretrieve", unexpected_download)
    result = await env.mgr.apply_update(_info(env, signature="not base64 !!!"))

    assert result.ok is False
    assert result.error == env.um.UpdateError.SIGNATURE_MALFORMED
    assert no_write == []


async def test_wrong_length_signature_rejects_before_download(
    env, monkeypatch, no_write
):
    def unexpected_download(*args, **kwargs):
        pytest.fail("wrong-length signature must not download")

    monkeypatch.setattr(urllib.request, "urlretrieve", unexpected_download)
    short = base64.b64encode(b"\x00" * 32).decode()
    result = await env.mgr.apply_update(_info(env, signature=short))

    assert result.ok is False
    assert result.error == env.um.UpdateError.SIGNATURE_LENGTH
    assert "64 bytes" in result.detail
    assert no_write == []


async def test_bad_signature_rejects_before_write(env, monkeypatch, no_write):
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
    wrong_hash = hashlib.sha256(b"different artifact").hexdigest()
    result = await env.mgr.apply_update(_info(env, sha256=wrong_hash))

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
