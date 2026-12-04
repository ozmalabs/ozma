# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Controller private-key protection at rest.

The controller keeps a small number of long-lived Ed25519 keys.  They are
purpose-separated and never shared:

  mesh-ca               — signs node pairing certificates (``pairing.MeshCA``)
  mesh-controller-id    — controller identity / legacy session handshake
  jwt-signing           — JWT and OIDC id_token signing

AES-256-GCM envelope
────────────────────
Every stored private key is wrapped independently:

  {"version": 1, "alg": "AES-256-GCM", "kdf": "raw" | "scrypt",
   "purpose": "<purpose>", "salt": "<base64>", "nonce": "<base64>",
   "ct": "<base64>"}

``purpose``, ``kdf`` and ``salt`` are authenticated as associated data, so a
ciphertext cannot be moved between purposes (for example a JWT key cannot be
passed off as the mesh CA key).

Master key sources (checked in this order)
──────────────────────────────────────────
1. ``OZMA_CONTROLLER_KEY_PASSPHRASE_FILE`` — operator passphrase file.
   A per-envelope scrypt salt derives the AES key.
2. ``OZMA_CONTROLLER_MASTER_KEY_FILE`` — raw key material (>= 32 bytes).
3. ``<state dir>/controller-master.key`` — generated on first use with mode
   ``0600`` in a ``0700`` directory.

If both environment variables are set the controller refuses to start instead
of silently preferring one.  A missing operator-configured file is an error;
only the default path is generated automatically, and only when asked.

File handling
─────────────
Reads use ``O_NOFOLLOW`` and reject non-regular files or modes with group/other
access.  Writes are atomic: same-directory temp file opened ``O_NOFOLLOW`` with
mode 0600, ``fsync``, ``os.replace``, then directory ``fsync``.  New state
directories are created ``0700``.
"""

from __future__ import annotations

import base64
import hashlib
import logging
import os
import stat
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Mapping

from cryptography.exceptions import InvalidTag
from cryptography.hazmat.primitives.ciphers.aead import AESGCM

log = logging.getLogger("ozma.key_at_rest")

ENV_MASTER_KEY_FILE = "OZMA_CONTROLLER_MASTER_KEY_FILE"
ENV_PASSPHRASE_FILE = "OZMA_CONTROLLER_KEY_PASSPHRASE_FILE"

MASTER_KEY_FILENAME = "controller-master.key"
JWT_KEY_FILENAME = "controller-jwt.key"

STATE_DIR_NAME = "state"
DEFAULT_STATE_DIR = Path(__file__).resolve().parent / STATE_DIR_NAME

ENVELOPE_VERSION = 1
ENVELOPE_ALG = "AES-256-GCM"
ENVELOPE_KDF_RAW = "raw"
ENVELOPE_KDF_SCRYPT = "scrypt"

MASTER_KEY_BYTES = 32
MIN_MASTER_FILE_BYTES = 32
MIN_PASSPHRASE_BYTES = 16
MAX_KEY_FILE_BYTES = 8192
MAX_ENVELOPE_BYTES = 16 * 1024

_SCRYPT_N = 2 ** 14
_SCRYPT_R = 8
_SCRYPT_P = 1
_SCRYPT_MAXMEM = 64 * 1024 * 1024

_AAD_DOMAIN = b"ozma:controller-key-at-rest:v1\x00"

JWT_KEY_PURPOSE = "jwt-signing"
MESH_CA_KEY_PURPOSE = "mesh-ca"
CONTROLLER_IDENTITY_KEY_PURPOSE = "mesh-controller-id"


class KeyAtRestError(RuntimeError):
    """Base class for controller key-at-rest failures."""

    code = "key_at_rest_error"


class MasterKeyConfigError(KeyAtRestError):
    """The configured master-key source is ambiguous or too weak."""

    code = "master_key_config_invalid"


class MasterKeyUnavailableError(KeyAtRestError):
    """An operator-configured master key is missing or unreadable."""

    code = "master_key_unavailable"


class KeyFileMissingError(KeyAtRestError):
    """A required private key file does not exist."""

    code = "key_file_missing"


class UnsafeKeyFileError(KeyAtRestError):
    """A key file is a symlink, non-regular, or readable by other users."""

    code = "unsafe_key_file"


class KeyDecryptError(KeyAtRestError):
    """Ciphertext authentication failed (wrong key, wrong purpose or tamper)."""

    code = "key_decrypt_failed"


class PlaintextKeyMigrationRequired(KeyAtRestError):
    """A legacy plaintext private key requires explicit operator migration."""

    code = "plaintext_key_migration_required"


@dataclass(frozen=True)
class MasterKey:
    """Master key material and its provenance.

    ``material`` is the raw 32-byte file key, or the passphrase bytes when
    ``source == "passphrase"`` (the per-envelope scrypt salt then derives the
    AES key).
    """

    material: bytes
    source: str  # "file" | "passphrase" | "generated"


# ── Master key loading ────────────────────────────────────────────────────────

def resolve_master_key_path(default_path: Path) -> Path:
    """Return the operator-configured master-key path or *default_path*."""
    configured = os.environ.get(ENV_MASTER_KEY_FILE, "").strip()
    return Path(configured).expanduser() if configured else Path(default_path)


def _passphrase_path() -> str:
    return os.environ.get(ENV_PASSPHRASE_FILE, "").strip()


def load_master_key(
    default_path: Path,
    *,
    create_if_missing: bool = False,
) -> MasterKey:
    """Load the controller master key.

    Raises:
        MasterKeyConfigError: both environment sources are configured, the
            passphrase is too short, or the key file is too short.
        MasterKeyUnavailableError: an operator-configured file is missing.
        UnsafeKeyFileError: the file is a symlink/non-regular or has
            group/other permission bits.
    """
    passphrase_path = _passphrase_path()
    configured_key_path = os.environ.get(ENV_MASTER_KEY_FILE, "").strip()

    if passphrase_path and configured_key_path:
        raise MasterKeyConfigError(
            f"{ENV_MASTER_KEY_FILE} and {ENV_PASSPHRASE_FILE} are both set; "
            "configure exactly one master-key source"
        )

    if passphrase_path:
        raw = _read_private_file(Path(passphrase_path).expanduser(),
                                 max_bytes=MAX_KEY_FILE_BYTES,
                                 missing_error=MasterKeyUnavailableError)
        passphrase = raw.strip()
        if len(passphrase) < MIN_PASSPHRASE_BYTES:
            raise MasterKeyConfigError(
                f"passphrase file must contain at least {MIN_PASSPHRASE_BYTES} bytes"
            )
        return MasterKey(material=passphrase, source="passphrase")

    path = Path(configured_key_path).expanduser() if configured_key_path else Path(default_path)
    if not _lexists(path):
        if configured_key_path:
            raise MasterKeyUnavailableError(
                f"master key file {path} does not exist (set by {ENV_MASTER_KEY_FILE})"
            )
        if not create_if_missing:
            raise MasterKeyUnavailableError(
                f"master key file {path} does not exist; refusing to generate a "
                "replacement key for existing ciphertext"
            )
        key = os.urandom(MASTER_KEY_BYTES)
        ensure_private_dir(path.parent, tighten=True)
        write_private_file(path, key)
        log.info("Generated controller master key %s", path)
        return MasterKey(material=key, source="generated")

    raw = _read_private_file(path, max_bytes=MAX_KEY_FILE_BYTES,
                             missing_error=MasterKeyUnavailableError)
    if len(raw) < MIN_MASTER_FILE_BYTES:
        raise MasterKeyConfigError(
            f"master key file {path} must contain at least {MIN_MASTER_FILE_BYTES} bytes"
        )
    material = raw if len(raw) == MASTER_KEY_BYTES else _hkdf32(raw)
    return MasterKey(material=material, source="file")


# ── Envelope encryption ──────────────────────────────────────────────────────

def encrypt_private_key(private_key: bytes, purpose: str,
                        master: MasterKey) -> dict[str, Any]:
    """Wrap *private_key* in an AES-256-GCM envelope for *purpose*."""
    if not private_key:
        raise ValueError("private key must not be empty")
    if not purpose:
        raise ValueError("purpose must not be empty")

    if master.source == "passphrase":
        kdf = ENVELOPE_KDF_SCRYPT
        salt = os.urandom(16)
        key = _scrypt(master.material, salt)
    else:
        kdf = ENVELOPE_KDF_RAW
        salt = b""
        key = master.material

    nonce = os.urandom(12)
    aad = _envelope_aad(purpose, kdf, salt)
    ciphertext = AESGCM(key).encrypt(nonce, private_key, aad)
    return {
        "version": ENVELOPE_VERSION,
        "alg": ENVELOPE_ALG,
        "kdf": kdf,
        "purpose": purpose,
        "salt": _b64(salt),
        "nonce": _b64(nonce),
        "ct": _b64(ciphertext),
    }


def decrypt_private_key(envelope: Any, purpose: str,
                        master: MasterKey) -> bytes:
    """Decrypt an envelope, binding it to *purpose*.

    Raises:
        KeyDecryptError: malformed envelope, purpose/source mismatch, wrong
            master key or tampered ciphertext.  Never regenerates a key.
    """
    try:
        if not isinstance(envelope, Mapping):
            raise KeyDecryptError("encrypted key envelope is not an object")
        version = envelope.get("version")
        if type(version) is not int or version != ENVELOPE_VERSION:
            raise KeyDecryptError(f"unsupported key envelope version: {version!r}")
        if envelope.get("alg") != ENVELOPE_ALG:
            raise KeyDecryptError(f"unsupported key envelope algorithm: {envelope.get('alg')!r}")
        stored_purpose = envelope.get("purpose")
        if not isinstance(stored_purpose, str) or stored_purpose != purpose:
            raise KeyDecryptError("key envelope purpose mismatch")
        kdf = envelope.get("kdf")
        if kdf not in (ENVELOPE_KDF_RAW, ENVELOPE_KDF_SCRYPT):
            raise KeyDecryptError(f"unsupported key envelope KDF: {kdf!r}")

        expected_kdf = (
            ENVELOPE_KDF_SCRYPT if master.source == "passphrase"
            else ENVELOPE_KDF_RAW
        )
        if kdf != expected_kdf:
            raise KeyDecryptError(
                "key envelope requires a "
                + ("passphrase" if kdf == ENVELOPE_KDF_SCRYPT else "master key file")
                + " but a different master-key source is configured"
            )

        salt = _unb64_field(envelope.get("salt"), "salt")
        nonce = _unb64_field(envelope.get("nonce"), "nonce")
        ciphertext = _unb64_field(envelope.get("ct"), "ct")
        if len(nonce) != 12:
            raise KeyDecryptError("key envelope nonce must be 12 bytes")
        if len(ciphertext) < 16 or len(ciphertext) > MAX_ENVELOPE_BYTES:
            raise KeyDecryptError("key envelope ciphertext length is invalid")
        if kdf == ENVELOPE_KDF_SCRYPT:
            if len(salt) != 16:
                raise KeyDecryptError("key envelope scrypt salt must be 16 bytes")
            key = _scrypt(master.material, salt)
        else:
            if salt:
                raise KeyDecryptError("raw key envelope must not carry a salt")
            key = master.material

        aad = _envelope_aad(purpose, kdf, salt)
        return AESGCM(key).decrypt(nonce, ciphertext, aad)
    except KeyDecryptError:
        raise
    except (InvalidTag, ValueError, TypeError, KeyError) as exc:
        raise KeyDecryptError(
            "key envelope authentication failed (wrong master key, wrong "
            "purpose or tampered ciphertext)"
        ) from exc


def is_envelope(value: Any) -> bool:
    """True if *value* is a key envelope object written by this module."""
    return (
        isinstance(value, Mapping)
        and value.get("alg") == ENVELOPE_ALG
        and value.get("version") == ENVELOPE_VERSION
    )


# ── Private file handling ────────────────────────────────────────────────────

def ensure_private_dir(path: Path, *, tighten: bool = True) -> None:
    """Create *path* with mode 0700 and refuse symlinks.

    When *tighten* is true an existing directory with group/other access is
    chmod-ed to 0700.  Callers that legitimately share a parent directory
    (for example the source tree) pass ``tighten=False``; a failure to tighten
    is then only logged.
    """
    path = Path(path)
    if not _lexists(path):
        os.makedirs(path, mode=0o700, exist_ok=True)
    st = os.lstat(path)
    if stat.S_ISLNK(st.st_mode):
        raise UnsafeKeyFileError(f"{path} is a symlink")
    if not stat.S_ISDIR(st.st_mode):
        raise UnsafeKeyFileError(f"{path} is not a directory")
    if st.st_mode & 0o077:
        if not tighten:
            log.debug("Directory %s is not 0700; leaving shared parent unchanged", path)
            return
        try:
            os.chmod(path, 0o700)
        except OSError as exc:
            raise UnsafeKeyFileError(
                f"cannot tighten {path} to 0700: {exc}"
            ) from exc


def write_private_file(path: Path, data: bytes) -> None:
    """Atomically write *data* with mode 0600, fsync and rename."""
    path = Path(path)
    if _lexists(path) and stat.S_ISLNK(os.lstat(path).st_mode):
        raise UnsafeKeyFileError(f"{path} is a symlink; refusing to replace it")
    ensure_private_dir(path.parent, tighten=False)
    tmp = path.with_name(path.name + ".tmp")
    flags = os.O_WRONLY | os.O_CREAT | os.O_TRUNC | os.O_CLOEXEC
    if hasattr(os, "O_NOFOLLOW"):
        flags |= os.O_NOFOLLOW
    try:
        fd = os.open(tmp, flags, 0o600)
    except OSError as exc:
        raise UnsafeKeyFileError(f"cannot create {tmp}: {exc}") from exc
    try:
        try:
            os.write(fd, data)
            os.fsync(fd)
        finally:
            os.close(fd)
        os.chmod(tmp, 0o600)
        os.replace(tmp, path)
        _fsync_dir(path.parent)
    except BaseException:
        try:
            tmp.unlink()
        except OSError:
            pass
        raise


def read_private_file(path: Path, *, max_bytes: int = MAX_KEY_FILE_BYTES) -> bytes:
    """Read a private regular file, rejecting symlinks and unsafe modes."""
    return _read_private_file(Path(path), max_bytes=max_bytes,
                              missing_error=KeyFileMissingError)


def _read_private_file(path: Path, *, max_bytes: int,
                       missing_error: type[KeyAtRestError]) -> bytes:
    flags = os.O_RDONLY | os.O_CLOEXEC
    if hasattr(os, "O_NOFOLLOW"):
        flags |= os.O_NOFOLLOW
    try:
        fd = os.open(path, flags)
    except FileNotFoundError as exc:
        raise missing_error(f"{path} does not exist") from exc
    except OSError as exc:
        raise UnsafeKeyFileError(f"cannot open {path}: {exc}") from exc
    try:
        st = os.fstat(fd)
        if not stat.S_ISREG(st.st_mode):
            raise UnsafeKeyFileError(f"{path} is not a regular file")
        if st.st_mode & 0o077:
            raise UnsafeKeyFileError(
                f"{path} is accessible by group/other "
                f"(mode {stat.S_IMODE(st.st_mode):04o}); require 0600"
            )
        if st.st_size > max_bytes:
            raise UnsafeKeyFileError(f"{path} exceeds {max_bytes} bytes")
        chunks = []
        remaining = max_bytes + 1
        while remaining > 0:
            chunk = os.read(fd, remaining)
            if not chunk:
                break
            chunks.append(chunk)
            remaining -= len(chunk)
        data = b"".join(chunks)
        if len(data) > max_bytes:
            raise UnsafeKeyFileError(f"{path} exceeds {max_bytes} bytes")
        return data
    finally:
        os.close(fd)


# ── Helpers ──────────────────────────────────────────────────────────────────

def _lexists(path: Path) -> bool:
    try:
        os.lstat(path)
        return True
    except FileNotFoundError:
        return False


def _fsync_dir(path: Path) -> None:
    try:
        dfd = os.open(path, os.O_RDONLY)
    except OSError:
        return
    try:
        os.fsync(dfd)
    except OSError:
        pass
    finally:
        os.close(dfd)


def _b64(data: bytes) -> str:
    return base64.b64encode(data).decode("ascii")


def _unb64_field(value: Any, name: str) -> bytes:
    if not isinstance(value, str) or len(value) > MAX_KEY_FILE_BYTES:
        raise KeyDecryptError(f"key envelope {name} is missing or oversized")
    try:
        return base64.b64decode(value.encode("ascii"), validate=True)
    except Exception as exc:
        raise KeyDecryptError(f"key envelope {name} is not valid base64") from exc


def _envelope_aad(purpose: str, kdf: str, salt: bytes) -> bytes:
    return (
        _AAD_DOMAIN
        + purpose.encode("utf-8") + b"\x00"
        + kdf.encode("ascii") + b"\x00"
        + salt
    )


def _hkdf32(material: bytes) -> bytes:
    # HKDF is not needed for exact 32-byte files; for longer operator key
    # material this gives a uniform 32-byte key without truncation bias.
    from cryptography.hazmat.primitives import hashes
    from cryptography.hazmat.primitives.kdf.hkdf import HKDF

    return HKDF(
        algorithm=hashes.SHA256(),
        length=MASTER_KEY_BYTES,
        salt=None,
        info=b"ozma:controller-master-key:v1",
    ).derive(material)


def _scrypt(passphrase: bytes, salt: bytes) -> bytes:
    return hashlib.scrypt(
        passphrase,
        salt=salt,
        n=_SCRYPT_N,
        r=_SCRYPT_R,
        p=_SCRYPT_P,
        maxmem=_SCRYPT_MAXMEM,
        dklen=32,
    )
