# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Unit tests for controller private-key protection at rest."""

import base64
import json
import os
import stat
import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).parent.parent.parent.parent / "controller"))
pytestmark = pytest.mark.unit

from key_at_rest import (  # noqa: E402
    ENV_MASTER_KEY_FILE, ENV_PASSPHRASE_FILE, MASTER_KEY_FILENAME,
    MasterKey, MasterKeyConfigError, MasterKeyUnavailableError,
    KeyDecryptError, KeyFileMissingError, UnsafeKeyFileError,
    decrypt_private_key, encrypt_private_key, ensure_private_dir,
    load_master_key, read_private_file, write_private_file,
)

SECRET = os.urandom(64)
PURPOSE = "mesh-ca"


@pytest.fixture(autouse=True)
def _isolated_env(monkeypatch):
    monkeypatch.delenv(ENV_MASTER_KEY_FILE, raising=False)
    monkeypatch.delenv(ENV_PASSPHRASE_FILE, raising=False)


def _mode(path: Path) -> int:
    return stat.S_IMODE(path.stat().st_mode)


class TestMasterKeyFile:
    def test_generated_default_is_0600_in_0700_dir(self, tmp_path):
        path = tmp_path / "state" / MASTER_KEY_FILENAME
        master = load_master_key(path, create_if_missing=True)
        assert master.source == "generated"
        assert len(master.material) == 32
        assert path.read_bytes() == master.material
        assert _mode(path) == 0o600
        assert _mode(path.parent) == 0o700

    def test_missing_operator_file_is_not_generated(self, tmp_path, monkeypatch):
        path = tmp_path / "missing.key"
        monkeypatch.setenv(ENV_MASTER_KEY_FILE, str(path))
        with pytest.raises(MasterKeyUnavailableError):
            load_master_key(tmp_path / "default.key", create_if_missing=True)
        assert not path.exists()
        assert not (tmp_path / "default.key").exists()

    def test_missing_default_without_create_is_typed(self, tmp_path):
        with pytest.raises(MasterKeyUnavailableError):
            load_master_key(tmp_path / MASTER_KEY_FILENAME)
        assert not (tmp_path / MASTER_KEY_FILENAME).exists()

    def test_short_master_key_rejected(self, tmp_path):
        path = tmp_path / "short.key"
        path.write_bytes(b"x" * 31)
        path.chmod(0o600)
        with pytest.raises(MasterKeyConfigError):
            load_master_key(path)

    def test_insecure_mode_rejected(self, tmp_path):
        path = tmp_path / "wide.key"
        path.write_bytes(os.urandom(32))
        path.chmod(0o644)
        with pytest.raises(UnsafeKeyFileError):
            load_master_key(path)

    def test_symlink_rejected(self, tmp_path):
        target = tmp_path / "real.key"
        target.write_bytes(os.urandom(32))
        target.chmod(0o600)
        link = tmp_path / "link.key"
        link.symlink_to(target)
        with pytest.raises(UnsafeKeyFileError):
            load_master_key(link)
        with pytest.raises(UnsafeKeyFileError):
            read_private_file(link)

    def test_long_key_material_hkdf_is_stable(self, tmp_path):
        path = tmp_path / "long.key"
        path.write_bytes(b"k" * 64)
        path.chmod(0o600)
        first = load_master_key(path)
        second = load_master_key(path)
        assert len(first.material) == 32
        assert first.material == second.material

    def test_both_sources_rejected(self, tmp_path, monkeypatch):
        master = tmp_path / "master.key"
        master.write_bytes(os.urandom(32))
        master.chmod(0o600)
        passphrase = tmp_path / "passphrase"
        passphrase.write_bytes(b"a long operator passphrase")
        passphrase.chmod(0o600)
        monkeypatch.setenv(ENV_MASTER_KEY_FILE, str(master))
        monkeypatch.setenv(ENV_PASSPHRASE_FILE, str(passphrase))
        with pytest.raises(MasterKeyConfigError):
            load_master_key(master)


class TestPassphrase:
    def _master(self, tmp_path, text=b"correct horse battery staple"):
        path = tmp_path / "passphrase"
        path.write_bytes(text)
        path.chmod(0o600)
        os.environ[ENV_PASSPHRASE_FILE] = str(path)
        try:
            return load_master_key(tmp_path / "unused.key")
        finally:
            del os.environ[ENV_PASSPHRASE_FILE]

    def test_round_trip(self, tmp_path):
        master = self._master(tmp_path)
        assert master.source == "passphrase"
        envelope = encrypt_private_key(SECRET, PURPOSE, master)
        assert envelope["kdf"] == "scrypt"
        assert decrypt_private_key(envelope, PURPOSE, master) == SECRET

    def test_wrong_passphrase_rejected(self, tmp_path):
        master = self._master(tmp_path)
        envelope = encrypt_private_key(SECRET, PURPOSE, master)
        wrong = self._master(tmp_path, b"the wrong passphrase entirely")
        with pytest.raises(KeyDecryptError):
            decrypt_private_key(envelope, PURPOSE, wrong)

    def test_short_passphrase_rejected(self, tmp_path, monkeypatch):
        path = tmp_path / "passphrase"
        path.write_bytes(b"short")
        path.chmod(0o600)
        monkeypatch.setenv(ENV_PASSPHRASE_FILE, str(path))
        with pytest.raises(MasterKeyConfigError):
            load_master_key(tmp_path / "unused.key")

    def test_missing_passphrase_file_rejected(self, tmp_path, monkeypatch):
        monkeypatch.setenv(ENV_PASSPHRASE_FILE, str(tmp_path / "missing"))
        with pytest.raises(MasterKeyUnavailableError):
            load_master_key(tmp_path / "unused.key")


class TestEnvelope:
    @pytest.fixture
    def master(self, tmp_path):
        return load_master_key(tmp_path / "state" / MASTER_KEY_FILENAME,
                               create_if_missing=True)

    def test_round_trip_and_restart_persistence(self, tmp_path, master):
        envelope = encrypt_private_key(SECRET, PURPOSE, master)
        # Persist the master key and envelope as JSON, then reload both.
        path = tmp_path / "state" / MASTER_KEY_FILENAME
        reloaded = load_master_key(path)
        restored = json.loads(json.dumps(envelope))
        assert decrypt_private_key(restored, PURPOSE, reloaded) == SECRET

    def test_wrong_master_key_rejected(self, tmp_path, master):
        envelope = encrypt_private_key(SECRET, PURPOSE, master)
        other = load_master_key(tmp_path / "other" / MASTER_KEY_FILENAME,
                                create_if_missing=True)
        with pytest.raises(KeyDecryptError) as exc:
            decrypt_private_key(envelope, PURPOSE, other)
        assert exc.value.code == "key_decrypt_failed"

    def test_tampered_ciphertext_rejected(self, master):
        envelope = encrypt_private_key(SECRET, PURPOSE, master)
        raw = bytearray(base64.b64decode(envelope["ct"]))
        raw[0] ^= 0x01
        envelope["ct"] = base64.b64encode(bytes(raw)).decode()
        with pytest.raises(KeyDecryptError):
            decrypt_private_key(envelope, PURPOSE, master)

    def test_purpose_confusion_rejected(self, master):
        envelope = encrypt_private_key(SECRET, PURPOSE, master)
        with pytest.raises(KeyDecryptError):
            decrypt_private_key(envelope, "jwt-signing", master)

    def test_source_mismatch_rejected(self, tmp_path):
        file_master = load_master_key(tmp_path / "state" / MASTER_KEY_FILENAME,
                                      create_if_missing=True)
        envelope = encrypt_private_key(SECRET, PURPOSE, file_master)
        passphrase = MasterKey(material=b"a long operator passphrase",
                               source="passphrase")
        with pytest.raises(KeyDecryptError):
            decrypt_private_key(envelope, PURPOSE, passphrase)

    def test_malformed_envelope_rejected(self, master):
        for bad in (None, {}, {"version": 1}, {"version": 2, "alg": "AES-256-GCM"}):
            with pytest.raises(KeyDecryptError):
                decrypt_private_key(bad, PURPOSE, master)


class TestPrivateFiles:
    def test_atomic_write_mode_and_no_temp_left(self, tmp_path):
        path = tmp_path / "private" / "key.bin"
        write_private_file(path, b"secret")
        assert path.read_bytes() == b"secret"
        assert _mode(path) == 0o600
        assert _mode(path.parent) == 0o700
        assert not list(path.parent.glob("*.tmp"))

    def test_write_rejects_symlinked_directory(self, tmp_path):
        real = tmp_path / "real"
        real.mkdir()
        link = tmp_path / "link"
        link.symlink_to(real, target_is_directory=True)
        with pytest.raises(UnsafeKeyFileError):
            ensure_private_dir(link)

    def test_write_rejects_symlinked_target(self, tmp_path):
        target = tmp_path / "target"
        target.write_bytes(b"old")
        link = tmp_path / "key"
        link.symlink_to(target)
        with pytest.raises(UnsafeKeyFileError):
            write_private_file(link, b"new")
        # The symlink target must not be overwritten through the link.
        assert target.read_bytes() == b"old"

    def test_read_missing_is_typed(self, tmp_path):
        with pytest.raises(KeyFileMissingError):
            read_private_file(tmp_path / "missing")

    def test_directory_mode_is_tightened(self, tmp_path):
        path = tmp_path / "shared"
        path.mkdir()
        path.chmod(0o755)
        ensure_private_dir(path)
        assert _mode(path) == 0o700
