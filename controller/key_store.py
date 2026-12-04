# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""
Controller master key store.

A single 32-byte master key protects all zero-knowledge data:
  - Mesh CA keypair (WireGuard peering, node certificates)
  - Camera footage encryption
  - Config / scenario backups
  - Room correction profiles

The key is memory-only after unlock.  At rest it is protected by one of:

  password  — Argon2id → KEK → ChaCha20-Poly1305(master_key)
  export    — BIP39 24-word mnemonic encodes the master key directly.
              No separate password.  The words ARE the key.
              Store like cash.
  none      — Ephemeral: new key generated each start.  All encrypted data
              is lost on restart.  Requires explicit confirmation.

Key hierarchy
─────────────
  master_key (32 bytes, os.urandom)
      │
      ├─ HKDF(hkdf_salt, "ozma:v1:mesh_ca")   → mesh CA key
      ├─ HKDF(hkdf_salt, "ozma:v1:footage")   → camera footage key
      ├─ HKDF(hkdf_salt, "ozma:v1:config")    → config backup key
      ├─ HKDF(hkdf_salt, "ozma:v1:verify")    → key verification AEAD
      └─ HKDF(hkdf_salt, "ozma:v1:<purpose>") → any future purpose

hkdf_salt is 32 bytes, stored in plaintext in the blob (not secret).
It makes all subkeys installation-unique even if master keys collide.

Blob format (key.json on disk)
───────────────────────────────
{
  "version":       1,
  "method":        "password" | "export" | "none",
  "controller_id": "<id>",
  "hkdf_salt":     "<base64 32 bytes>",
  "verify_nonce":  "<base64 12 bytes>",
  "verify_ct":     "<base64 30 bytes>",   // ChaCha20-Poly1305 auth blob
  "blob_mac":      "<hex HMAC-SHA-256>",  // authenticates all fields above
  // password method only:
  "argon2_t":      3,
  "argon2_m":      131072,
  "argon2_p":      4,
  "argon2_salt":   "<base64 16 bytes>",
  "key_nonce":     "<base64 12 bytes>",
  "key_ct":        "<base64 48 bytes>",   // ChaCha20-Poly1305(KEK, master_key)
}

Security notes
──────────────
- Blob structure and Argon2id parameters are validated against a fixed policy
  before any KDF or AEAD work; unknown versions/methods and malformed or
  oversized fields are rejected.
- ``blob_mac`` is HMAC-SHA-256 over the canonical security-relevant fields
  (version, method, controller id, HKDF salt, Argon2 parameters/salt, nonces
  and ciphertexts) using a controller-local 32-byte key
  (``blob_auth.key``, mode 0600).  This binds the parameters to this
  controller so a tampered file or malicious Connect restore cannot downgrade
  them.  Legacy unauthenticated blobs are rejected unless the operator passes
  ``allow_legacy=True``.
- Rate-limiting: 5 failed unlock attempts → 5-minute lockout; attempt/lockout
  state is persisted (``unlock_state.json``, mode 0600) and restored on start.
- BYOK (cloud controller Pro): key injected via API, memory-only, TTL-evicted
- Locked state: derive_subkey() raises KeyLockedError; callers must handle
- No timing oracle: AEAD tag verification is constant-time inside OpenSSL;
  MAC and controller-id comparisons use ``hmac.compare_digest()``
- Core dumps disabled at startup; mlock attempted (not fatal if denied)
- Blob writes are atomic (write to .tmp, fsync, rename) and mode 0600
"""

from __future__ import annotations

import asyncio
import base64
import hashlib
import hmac
import json
import logging
import mmap
import os
import struct
import time
from dataclasses import dataclass, field
from enum import Enum
from pathlib import Path
from typing import Any

from cryptography.hazmat.primitives.ciphers.aead import ChaCha20Poly1305
from cryptography.hazmat.primitives.kdf.hkdf import HKDF
from cryptography.hazmat.primitives import hashes
from cryptography.exceptions import InvalidTag

log = logging.getLogger("ozma.key_store")

DATA_DIR = Path(__file__).parent / "key_data"

# ── Blob policy ───────────────────────────────────────────────────────────────

BLOB_VERSION = 1
SUPPORTED_METHODS = frozenset(("password", "export", "none"))

# Reject absurd input before parsing/allocating.  A valid blob is < 2 KiB.
MAX_BLOB_BYTES = 64 * 1024
MAX_B64_FIELD_CHARS = 4096
MAX_CONTROLLER_ID_CHARS = 256

# Fields covered by the controller-local HMAC.  Anything that influences key
# derivation or unlock policy must be included.
_AUTH_FIELDS = (
    "version", "method", "controller_id", "hkdf_salt",
    "verify_nonce", "verify_ct",
    "argon2_t", "argon2_m", "argon2_p", "argon2_salt",
    "key_nonce", "key_ct",
)
_BLOB_AUTH_DOMAIN = b"ozma:keyblob:auth:v1\x00"

# Controller policy for Argon2id parameters read from disk / Connect.
# The calibration floor is 64 MiB; reject anything weaker or beyond a
# reasonable memory/time ceiling so a hostile blob cannot weaken the KDF or
# exhaust the controller during unlock.
ARGON2_T_MIN = 2
ARGON2_T_MAX = 10
ARGON2_M_MIN = 65536          # KiB = 64 MiB
ARGON2_M_MAX = 1024 * 1024    # KiB = 1 GiB
ARGON2_P_MIN = 1
ARGON2_P_MAX = 16

_AUTH_KEY_FILE = "blob_auth.key"
_LOCKOUT_STATE_FILE = "unlock_state.json"
_MAX_LOCKOUT_STATE_BYTES = 4096

# ── Optional deps ─────────────────────────────────────────────────────────────

try:
    from argon2.low_level import hash_secret_raw, Type as _Argon2Type
    _HAS_ARGON2 = True
except ImportError:
    _HAS_ARGON2 = False
    log.warning("argon2-cffi not installed — password backup method unavailable")

try:
    from mnemonic import Mnemonic as _Mnemonic
    _mnemo = _Mnemonic("english")
    _HAS_BIP39 = True
except ImportError:
    _HAS_BIP39 = False
    log.warning("mnemonic not installed — BIP39 export will use hex fallback")


# ── BIP39 helpers ─────────────────────────────────────────────────────────────

def bip39_encode(key: bytes) -> list[str]:
    """Encode 32-byte key as 24 BIP39 words (with checksum)."""
    if len(key) != 32:
        raise ValueError("BIP39 encode requires exactly 32 bytes")
    if _HAS_BIP39:
        return _mnemo.to_mnemonic(key).split()
    # Hex fallback (not user-friendly, but functional)
    return [key.hex()]


def bip39_decode(words: list[str]) -> bytes:
    """Decode BIP39 words to 32-byte key; raises ValueError on bad checksum."""
    if _HAS_BIP39:
        phrase = " ".join(words)
        if not _mnemo.check(phrase):
            raise ValueError("Invalid mnemonic — checksum failed or unknown words")
        key = _mnemo.to_entropy(phrase)
        if len(key) != 32:
            raise ValueError(f"Mnemonic decoded to {len(key)} bytes, expected 32")
        return key
    # Hex fallback
    if len(words) != 1:
        raise ValueError("Expected hex fallback (single token)")
    return bytes.fromhex(words[0])


# ── Memory security ───────────────────────────────────────────────────────────

class SecureBytes:
    """
    mmap-backed buffer for key material.

    - mlock() attempted to prevent swapping (requires CAP_IPC_LOCK or ulimit)
    - Zeroed on __del__ and explicit close()
    - Not immune to /proc/self/mem or ptrace by root — mitigate at OS level
    """

    def __init__(self, data: bytes) -> None:
        self._len = len(data)
        self._closed = False
        try:
            self._buf = mmap.mmap(-1, max(self._len, 1))
        except OSError:
            # Fallback: plain bytearray (no mlock, but still zeroed on close)
            self._buf = None
            self._fallback = bytearray(data)
            return
        self._buf.write(data)
        self._buf.seek(0)
        # Attempt mlock — not fatal if denied
        try:
            import ctypes
            import ctypes.util
            libc = ctypes.CDLL(ctypes.util.find_library("c"), use_errno=True)
            addr = ctypes.addressof(ctypes.c_char.from_buffer(self._buf))
            libc.mlock(ctypes.c_void_p(addr), ctypes.c_size_t(self._len))
        except Exception:
            pass  # mlock is best-effort

    def read(self) -> bytes:
        if self._closed:
            raise RuntimeError("SecureBytes already closed")
        if self._buf is None:
            return bytes(self._fallback)
        self._buf.seek(0)
        return self._buf.read(self._len)

    def close(self) -> None:
        if self._closed:
            return
        self._closed = True
        if self._buf is None:
            for i in range(len(self._fallback)):
                self._fallback[i] = 0
            return
        try:
            self._buf.seek(0)
            self._buf.write(b"\x00" * self._len)
            self._buf.close()
        except Exception:
            pass

    def __del__(self) -> None:
        try:
            self.close()
        except Exception:
            pass

    def __bool__(self) -> bool:
        return not self._closed


# ── Enums and exceptions ──────────────────────────────────────────────────────

class BackupMethod(str, Enum):
    PASSWORD = "password"
    EXPORT   = "export"   # BIP39 words encode the key directly
    NONE     = "none"     # ephemeral — key lost on restart


class KeyState(str, Enum):
    UNINITIALISED = "uninitialised"
    LOCKED        = "locked"
    UNLOCKED      = "unlocked"


class KeyLockedError(Exception):
    """Raised by derive_subkey() when the master key is not in memory."""


class KeyNotInitialisedError(Exception):
    """Raised when the key store has no blob yet."""


class KeyBlobError(ValueError):
    """Raised when a key blob is malformed, out of policy or unauthenticated."""


class KeyRestoreError(RuntimeError):
    """Raised when a Connect restore blob is rejected by policy or authentication."""


class UnlockRateLimitedError(Exception):
    """Too many failed attempts — caller must wait before retrying."""
    def __init__(self, retry_after: float) -> None:
        self.retry_after = retry_after
        super().__init__(f"Rate limited — retry after {int(retry_after - time.monotonic())}s")


# ── BYOK session ──────────────────────────────────────────────────────────────

@dataclass
class InjectedSession:
    key:        SecureBytes
    expires_at: float          # monotonic
    actor:      str
    source_ip:  str
    ttl:        int

    @property
    def expired(self) -> bool:
        return time.monotonic() > self.expires_at

    def to_dict(self) -> dict[str, Any]:
        remaining = max(0, int(self.expires_at - time.monotonic()))
        return {
            "actor": self.actor,
            "source_ip": self.source_ip,
            "ttl": self.ttl,
            "seconds_remaining": remaining,
        }


# ── KeyStore ──────────────────────────────────────────────────────────────────

_VERIFY_PLAINTEXT = b"ozma-verify-v1"
_SUBKEY_VERSION   = "v1"
_VERIFY_CT_LEN    = len(_VERIFY_PLAINTEXT) + 16


class KeyStore:
    """
    Controller master key store.  Single instance per controller process.
    Thread-safe for asyncio (no locking needed — single-threaded event loop).

    Blobs are structurally validated and authenticated (controller-local
    HMAC-SHA-256) before any password KDF runs.  ``allow_legacy=True`` is the
    explicit operator-confirmed migration path for pre-authentication blobs;
    it never relaxes the Argon2/method/field policy.
    """

    MAX_ATTEMPTS     = 5
    LOCKOUT_SECONDS  = 300
    BYOK_DEFAULT_TTL = 3600
    BYOK_MAX_TTL     = 86400

    # Argon2id defaults — may be calibrated down at init on slow hardware.
    # Values read from a blob must stay inside ARGON2_* policy bounds below.
    ARGON2_T = 3
    ARGON2_M = 131072   # 128 MiB
    ARGON2_P = 4

    ARGON2_T_MIN = ARGON2_T_MIN
    ARGON2_T_MAX = ARGON2_T_MAX
    ARGON2_M_MIN = ARGON2_M_MIN
    ARGON2_M_MAX = ARGON2_M_MAX
    ARGON2_P_MIN = ARGON2_P_MIN
    ARGON2_P_MAX = ARGON2_P_MAX

    def __init__(self, data_dir: Path = DATA_DIR,
                 controller_id: str = "",
                 *,
                 auth_key: bytes | None = None,
                 allow_legacy: bool = False) -> None:
        self._dir = data_dir
        self._dir.mkdir(parents=True, exist_ok=True)
        self._blob_path = self._dir / "key.json"
        self._lockout_path = self._dir / _LOCKOUT_STATE_FILE
        self._controller_id = controller_id

        if auth_key is not None and len(auth_key) != 32:
            raise ValueError("auth_key must be exactly 32 bytes")
        self._auth_key: bytes | None = auth_key
        self._auth_key_path = self._dir / _AUTH_KEY_FILE
        self._allow_legacy = bool(allow_legacy)

        self._master_key:   SecureBytes | None  = None
        self._blob:         dict | None         = None
        self._state:        KeyState            = KeyState.UNINITIALISED
        self._method:       BackupMethod        = BackupMethod.NONE
        self._hkdf_salt:    bytes               = b""
        self._injected:     InjectedSession | None = None
        self._blob_error:   str | None          = None

        # Unlock rate limiting.  ``_lockout_until`` is monotonic (in-process);
        # the wall-clock equivalent is persisted in unlock_state.json.
        self._failed_attempts: int   = 0
        self._lockout_until:   float = 0.0

        self._evict_task: asyncio.Task | None = None

        # Disable core dumps — best-effort
        try:
            import resource
            resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
        except Exception:
            pass

        self._load()

    # ── Lifecycle ─────────────────────────────────────────────────────────────

    async def start(self) -> None:
        # Auto-unlock ephemeral key
        if self._method == BackupMethod.NONE and self._state == KeyState.LOCKED:
            self._generate_ephemeral()
        log.info("Key store started: state=%s method=%s",
                 self._state.value, self._method.value)

    async def stop(self) -> None:
        if self._evict_task:
            self._evict_task.cancel()
        self.lock()

    # ── Initialisation ────────────────────────────────────────────────────────

    async def init_password(self, password: str) -> None:
        """
        First-time init with password backup.
        Calibrates Argon2 parameters for this hardware, then generates and
        wraps the master key.  Key is unlocked immediately after init.
        """
        if not _HAS_ARGON2:
            raise RuntimeError("argon2-cffi required for password method — pip install argon2-cffi")
        if not password:
            raise ValueError("Password must not be empty")

        master_key = os.urandom(32)
        hkdf_salt  = os.urandom(32)
        m          = await _calibrate_argon2()

        argon2_salt = os.urandom(16)
        kek = _derive_kek_password(password, argon2_salt,
                                    t=self.ARGON2_T, m=m, p=self.ARGON2_P)
        key_nonce, key_ct = _encrypt(master_key, kek)
        v_nonce, v_ct = _make_verify_blob(master_key, hkdf_salt)

        blob = {
            "version":       1,
            "method":        BackupMethod.PASSWORD.value,
            "controller_id": self._controller_id,
            "hkdf_salt":     _b64(hkdf_salt),
            "verify_nonce":  _b64(v_nonce),
            "verify_ct":     _b64(v_ct),
            "argon2_t":      self.ARGON2_T,
            "argon2_m":      m,
            "argon2_p":      self.ARGON2_P,
            "argon2_salt":   _b64(argon2_salt),
            "key_nonce":     _b64(key_nonce),
            "key_ct":        _b64(key_ct),
        }
        self._commit(blob, master_key, hkdf_salt, BackupMethod.PASSWORD)
        log.info("Key store initialised: method=password argon2_m=%d", m)

    async def init_export(self) -> list[str]:
        """
        First-time init with BIP39 export backup.
        Returns 24 words that ARE the master key.  Display to user once.
        Key is unlocked immediately after init.
        """
        master_key = os.urandom(32)
        hkdf_salt  = os.urandom(32)
        v_nonce, v_ct = _make_verify_blob(master_key, hkdf_salt)

        blob = {
            "version":       1,
            "method":        BackupMethod.EXPORT.value,
            "controller_id": self._controller_id,
            "hkdf_salt":     _b64(hkdf_salt),
            "verify_nonce":  _b64(v_nonce),
            "verify_ct":     _b64(v_ct),
        }
        self._commit(blob, master_key, hkdf_salt, BackupMethod.EXPORT)
        words = bip39_encode(master_key)
        log.info("Key store initialised: method=export")
        return words

    async def init_none(self, confirm: bool = False) -> None:
        """
        Ephemeral mode — key is lost on restart.  Requires explicit confirm=True.
        """
        if not confirm:
            raise ValueError("Pass confirm=True to acknowledge key loss on restart")
        master_key = os.urandom(32)
        hkdf_salt  = os.urandom(32)

        blob = {
            "version":       1,
            "method":        BackupMethod.NONE.value,
            "controller_id": self._controller_id,
            "hkdf_salt":     _b64(hkdf_salt),
        }
        self._commit(blob, master_key, hkdf_salt, BackupMethod.NONE)
        log.info("Key store initialised: method=none (ephemeral)")

    # ── Unlock ────────────────────────────────────────────────────────────────

    async def unlock_password(self, password: str) -> bool:
        """Unlock with password.  Returns True on success, False on wrong password."""
        self._check_rate_limit()
        self._require_blob()   # raises KeyNotInitialisedError if no blob
        if self._state == KeyState.UNLOCKED:
            return True
        if self._method != BackupMethod.PASSWORD:
            raise ValueError(f"Key method is {self._method.value}, not password")
        if not _HAS_ARGON2:
            raise RuntimeError("argon2-cffi not installed")

        blob = self._require_valid_blob()
        argon2_salt = _unb64(blob["argon2_salt"])
        kek = _derive_kek_password(
            password, argon2_salt,
            t=blob["argon2_t"], m=blob["argon2_m"], p=blob["argon2_p"],
        )
        try:
            candidate = _decrypt(_unb64(blob["key_nonce"]), _unb64(blob["key_ct"]), kek)
        except InvalidTag:
            self._record_failure()
            return False

        if not _verify_master_key(candidate, _unb64(blob["hkdf_salt"]),
                                   _unb64(blob["verify_nonce"]),
                                   _unb64(blob["verify_ct"])):
            self._record_failure()
            return False

        self._set_unlocked(candidate, _unb64(blob["hkdf_salt"]))
        self._reset_failures()
        log.info("Key store unlocked (password)")
        return True

    async def unlock_export(self, words: list[str]) -> bool:
        """Unlock with BIP39 words.  Returns True on success."""
        self._check_rate_limit()
        if self._state == KeyState.UNLOCKED:
            return True
        if self._method != BackupMethod.EXPORT:
            raise ValueError(f"Key method is {self._method.value}, not export")

        blob = self._require_valid_blob()
        try:
            candidate = bip39_decode(words)
        except ValueError:
            self._record_failure()
            return False

        if not _verify_master_key(candidate, _unb64(blob["hkdf_salt"]),
                                   _unb64(blob["verify_nonce"]),
                                   _unb64(blob["verify_ct"])):
            self._record_failure()
            return False

        self._set_unlocked(candidate, _unb64(blob["hkdf_salt"]))
        self._reset_failures()
        log.info("Key store unlocked (export words)")
        return True

    def lock(self) -> None:
        """Evict master key from memory.  Clears injected session too."""
        if self._master_key:
            self._master_key.close()
            self._master_key = None
        if self._injected:
            self._injected.key.close()
            self._injected = None
        if self._method != BackupMethod.NONE:
            self._state = KeyState.LOCKED
        log.info("Key store locked")

    # ── BYOK (cloud controller Pro) ───────────────────────────────────────────

    async def inject(self, key_bytes: bytes, ttl: int = BYOK_DEFAULT_TTL,
                     actor: str = "", source_ip: str = "") -> InjectedSession:
        """
        Inject a master key for a bounded session (BYOK cloud controller).

        The key is held in memory only — never persisted.  It is evicted when:
          - TTL expires (background task)
          - lock() is called
          - stop() is called
        """
        if len(key_bytes) != 32:
            raise ValueError("Injected key must be exactly 32 bytes")
        ttl = min(max(ttl, 60), self.BYOK_MAX_TTL)

        # Evict any previous injected session
        if self._injected:
            self._injected.key.close()

        session = InjectedSession(
            key=SecureBytes(key_bytes),
            expires_at=time.monotonic() + ttl,
            actor=actor,
            source_ip=source_ip,
            ttl=ttl,
        )
        self._injected = session

        # Derive hkdf_salt from the injected key (deterministic, no stored blob needed)
        self._hkdf_salt = _hkdf(key_bytes, b"", "ozma:v1:hkdf_salt_derive")
        self._state = KeyState.UNLOCKED

        # Schedule eviction (guard against closed loop in tests)
        if self._evict_task:
            try:
                self._evict_task.cancel()
            except RuntimeError:
                pass
        try:
            self._evict_task = asyncio.create_task(
                self._evict_after(ttl), name="key-byok-evict"
            )
        except RuntimeError:
            self._evict_task = None  # no running loop (e.g. tests)
        log.info("Key injected by %s from %s TTL=%ds", actor, source_ip, ttl)
        return session

    def evict_injected(self) -> None:
        """Explicitly evict BYOK injected session."""
        if self._injected:
            self._injected.key.close()
            self._injected = None
            if self._method == BackupMethod.NONE:
                self._state = KeyState.LOCKED
            elif self._master_key:
                pass  # permanent key still loaded
            else:
                self._state = KeyState.LOCKED
            log.info("Injected key session evicted")

    # ── Subkey derivation ─────────────────────────────────────────────────────

    def derive_subkey(self, purpose: str) -> bytes:
        """
        Derive a purpose-specific 32-byte subkey from the master key.

        Raises KeyLockedError if the master key is not in memory.
        Raises KeyNotInitialisedError if the store has never been initialised.

        Callers should derive on demand and discard the result; do not store
        derived subkeys in long-lived variables.
        """
        if self._state == KeyState.UNINITIALISED:
            raise KeyNotInitialisedError("Key store not initialised")

        # Injected session takes precedence and checks TTL
        if self._injected:
            if self._injected.expired:
                self.evict_injected()
                raise KeyLockedError("Injected key session expired")
            master = self._injected.key.read()
            salt = self._hkdf_salt
            return _hkdf(master, salt, f"ozma:{_SUBKEY_VERSION}:{purpose}")

        if self._state != KeyState.UNLOCKED or self._master_key is None:
            raise KeyLockedError(
                f"Key store is {self._state.value} — unlock before accessing encrypted data"
            )
        master = self._master_key.read()
        return _hkdf(master, self._hkdf_salt, f"ozma:{_SUBKEY_VERSION}:{purpose}")

    # ── Method change ─────────────────────────────────────────────────────────

    async def change_method(self, new_method: BackupMethod,
                             password: str = "",
                             confirm_none: bool = False) -> list[str] | None:
        """
        Change backup method.  Requires the key to be unlocked.

        Transactional: new blob written atomically; old blob preserved until
        write succeeds.  Returns BIP39 words if new_method=export, else None.

        Note: changing method does NOT rotate the master key.  The old method's
        credentials still work against the same underlying key until the caller
        explicitly rotates via rotate_master() (not yet implemented).
        """
        if self._state != KeyState.UNLOCKED:
            raise KeyLockedError("Must be unlocked to change backup method")

        # Derive current master key bytes
        master = self._current_master_bytes()
        hkdf_salt = self._hkdf_salt

        if new_method == BackupMethod.PASSWORD:
            if not password:
                raise ValueError("Password required for password method")
            if not _HAS_ARGON2:
                raise RuntimeError("argon2-cffi not installed")
            m = await _calibrate_argon2()
            argon2_salt = os.urandom(16)
            kek = _derive_kek_password(password, argon2_salt,
                                        t=self.ARGON2_T, m=m, p=self.ARGON2_P)
            key_nonce, key_ct = _encrypt(master, kek)
            v_nonce, v_ct = _make_verify_blob(master, hkdf_salt)
            new_blob = {
                "version":       1,
                "method":        BackupMethod.PASSWORD.value,
                "controller_id": self._controller_id,
                "hkdf_salt":     _b64(hkdf_salt),
                "verify_nonce":  _b64(v_nonce),
                "verify_ct":     _b64(v_ct),
                "argon2_t":      self.ARGON2_T,
                "argon2_m":      m,
                "argon2_p":      self.ARGON2_P,
                "argon2_salt":   _b64(argon2_salt),
                "key_nonce":     _b64(key_nonce),
                "key_ct":        _b64(key_ct),
            }
            self._atomic_save(new_blob)
            self._blob = new_blob
            self._method = BackupMethod.PASSWORD
            log.info("Key method changed to password")
            return None

        elif new_method == BackupMethod.EXPORT:
            v_nonce, v_ct = _make_verify_blob(master, hkdf_salt)
            new_blob = {
                "version":       1,
                "method":        BackupMethod.EXPORT.value,
                "controller_id": self._controller_id,
                "hkdf_salt":     _b64(hkdf_salt),
                "verify_nonce":  _b64(v_nonce),
                "verify_ct":     _b64(v_ct),
            }
            self._atomic_save(new_blob)
            self._blob = new_blob
            self._method = BackupMethod.EXPORT
            words = bip39_encode(master)
            log.info("Key method changed to export")
            return words

        elif new_method == BackupMethod.NONE:
            if not confirm_none:
                raise ValueError("Pass confirm_none=True to acknowledge key loss on restart")
            new_blob = {
                "version":       1,
                "method":        BackupMethod.NONE.value,
                "controller_id": self._controller_id,
                "hkdf_salt":     _b64(hkdf_salt),
            }
            self._atomic_save(new_blob)
            self._blob = new_blob
            self._method = BackupMethod.NONE
            log.info("Key method changed to none (ephemeral)")
            return None

        else:
            raise ValueError(f"Unknown backup method: {new_method}")

    # ── Export words ──────────────────────────────────────────────────────────

    def export_words(self) -> list[str]:
        """Return the BIP39 recovery words.  Requires unlocked state."""
        if self._state != KeyState.UNLOCKED:
            raise KeyLockedError("Must be unlocked to export words")
        return bip39_encode(self._current_master_bytes())

    # ── Connect cloud backup ──────────────────────────────────────────────────

    async def backup_to_connect(self, connect: Any) -> None:
        """
        Push the on-disk key blob to Ozma Connect for account-level backup.

        The blob is already public-safe: the password method stores only an
        Argon2id-protected ciphertext; the export method stores no secret at all
        (the user holds the words); the none method stores no key material.

        Connect stores the blob verbatim.  Even if Connect is compromised the
        attacker still needs the user's password or word list to recover the key.

        Raises:
            KeyNotInitialisedError  — no blob to push
            RuntimeError            — Connect client unavailable or RPC failed
        """
        blob = self._require_valid_blob()
        if connect is None:
            raise RuntimeError("Connect client is not available")
        # Ensure the uploaded copy carries the current controller MAC, even if
        # this process loaded a legacy blob that has not been saved since.
        self._atomic_save(blob)
        blob_bytes = json.dumps(blob, indent=2).encode()
        await connect.store_key_blob(
            controller_id=self._controller_id,
            blob=blob_bytes,
        )
        log.info("Key blob pushed to Connect (method=%s, size=%d bytes)",
                 self._method.value, len(blob_bytes))

    async def restore_from_connect(self, connect: Any,
                                   *,
                                   allow_unauthenticated: bool = False) -> None:
        """
        Pull the key blob from Ozma Connect and write it locally.

        Used for disaster recovery when the controller's local storage has been
        lost (hardware failure, re-flash).  The blob must still be unlocked by
        the user's password or word list before any subkeys can be derived.

        The blob is validated against the same structure/Argon2 policy as a
        local blob and must carry a controller-local HMAC that verifies here.
        A fresh controller has no ``blob_auth.key``, so disaster recovery of an
        authenticated backup requires ``allow_unauthenticated=True`` — an
        explicit operator confirmation that the blob was obtained out of band.
        Unauthenticated (legacy) blobs are always rejected without that flag.

        After restore, call unlock_password() or unlock_export() as normal.

        Raises:
            RuntimeError  — Connect unavailable, no blob, malformed/out-of-policy
                            blob, authentication failure, or ephemeral method
        """
        if connect is None:
            raise RuntimeError("Connect client is not available")
        blob_bytes = await connect.fetch_key_blob(controller_id=self._controller_id)
        if not blob_bytes:
            raise RuntimeError("No key blob found in Connect for this controller")
        if not isinstance(blob_bytes, (bytes, bytearray)):
            raise KeyRestoreError("Key blob from Connect is not bytes")
        if len(blob_bytes) > MAX_BLOB_BYTES:
            raise KeyRestoreError("Key blob from Connect is oversized")
        try:
            blob = json.loads(blob_bytes)
        except json.JSONDecodeError as exc:
            raise KeyRestoreError(f"Key blob from Connect is corrupt: {exc}") from exc
        if not isinstance(blob, dict):
            raise KeyRestoreError("Key blob from Connect is not a JSON object")

        remote_id = blob.get("controller_id", "")
        if (not isinstance(remote_id, str)
                or not hmac.compare_digest(remote_id, self._controller_id)):
            raise KeyRestoreError(
                "Key blob controller_id mismatch — this blob belongs to a different controller"
            )

        try:
            _validate_blob(blob)
        except KeyBlobError as exc:
            raise KeyRestoreError(f"Key blob from Connect rejected: {exc}") from exc

        if blob["method"] == BackupMethod.NONE.value:
            raise KeyRestoreError(
                "Refusing to restore an ephemeral (method=none) key blob — it would discard the local key"
            )

        auth_key = self._get_auth_key(create=False)
        mac = blob.get("blob_mac")
        authenticated = (
            auth_key is not None
            and isinstance(mac, str)
            and _verify_blob_mac(blob, auth_key)
        )
        # A blob that claims a MAC and fails it is tampered / from another
        # controller, not "legacy unsigned"; never bless it with the flag.
        if auth_key is not None and isinstance(mac, str) and not authenticated:
            raise KeyRestoreError(
                "Key blob from Connect failed authentication (tampered or "
                "belongs to a different controller)"
            )
        if not authenticated:
            if not allow_unauthenticated:
                raise KeyRestoreError(
                    "Key blob from Connect could not be authenticated by this controller; "
                    "restore is refused (pass allow_unauthenticated=true only after "
                    "confirming the blob out of band)"
                )
            log.warning("Restoring UNAUTHENTICATED key blob from Connect "
                        "(operator confirmation)")

        self._dir.mkdir(parents=True, exist_ok=True)
        # Re-sign under this controller's local auth key before persisting.
        self._atomic_save(blob)
        self._blob      = blob
        self._method    = BackupMethod(blob["method"])
        self._hkdf_salt = _unb64(blob["hkdf_salt"])
        self._blob_error = None
        self._state     = KeyState.LOCKED
        log.info("Key blob restored from Connect (method=%s, authenticated=%s) "
                 "— unlock to proceed", self._method.value, authenticated)

    def connect_backup_enabled(self) -> bool:
        """True if the current blob supports Connect backup (not the none method)."""
        return self._blob is not None and self._method != BackupMethod.NONE

    # ── Status ────────────────────────────────────────────────────────────────

    def get_status(self) -> dict[str, Any]:
        remaining = max(0.0, self._lockout_until - time.monotonic())
        d: dict[str, Any] = {
            "state":     self._state.value,
            "method":    self._method.value,
            "has_blob":  self._blob is not None or self._blob_error is not None,
            "blob_valid": self._blob is not None and self._blob_error is None,
            "blob_error": self._blob_error,
            "failed_attempts": self._failed_attempts,
            "rate_limited": remaining > 0,
            "lockout_remaining_seconds": int(remaining),
        }
        if self._injected and not self._injected.expired:
            d["injected_session"] = self._injected.to_dict()
        else:
            d["injected_session"] = None
        if self._blob:
            d["controller_id"] = self._blob.get("controller_id", "")
        return d

    # ── Internal helpers ──────────────────────────────────────────────────────

    def _require_blob(self) -> dict:
        if not self._blob:
            raise KeyNotInitialisedError("No key blob found — run init first")
        return self._blob

    def _require_valid_blob(self) -> dict:
        blob = self._require_blob()
        try:
            _validate_blob(blob)
        except KeyBlobError as exc:
            raise KeyBlobError(f"Key blob is invalid: {exc}") from exc
        return blob

    def _current_master_bytes(self) -> bytes:
        if self._injected and not self._injected.expired:
            return self._injected.key.read()
        if self._master_key:
            return self._master_key.read()
        raise KeyLockedError("No master key in memory")

    def _generate_ephemeral(self) -> None:
        master_key = os.urandom(32)
        self._set_unlocked(master_key, _unb64(self._blob["hkdf_salt"])
                           if self._blob else os.urandom(32))

    def _set_unlocked(self, master_key: bytes, hkdf_salt: bytes) -> None:
        if self._master_key:
            self._master_key.close()
        self._master_key = SecureBytes(master_key)
        self._hkdf_salt  = hkdf_salt
        self._state      = KeyState.UNLOCKED

    def _commit(self, blob: dict, master_key: bytes,
                hkdf_salt: bytes, method: BackupMethod) -> None:
        """Write blob to disk and set in-memory state."""
        self._atomic_save(blob)
        self._blob   = blob
        self._method = method
        self._blob_error = None
        self._set_unlocked(master_key, hkdf_salt)

    def _get_auth_key(self, *, create: bool) -> bytes | None:
        """
        Return the controller-local blob-authentication key.

        The key is random per controller and never leaves local storage; it is
        not part of the Connect backup (that is why DR needs an explicit
        operator confirmation).  A corrupt key file is fatal for writes and
        makes existing blobs unauthenticated — never silently replaced.
        """
        if self._auth_key is not None:
            return self._auth_key
        if self._auth_key_path.exists():
            try:
                raw = self._auth_key_path.read_bytes().strip()
                key = bytes.fromhex(raw.decode("ascii"))
                if len(key) != 32:
                    raise ValueError("expected 32 bytes")
            except Exception as exc:
                log.error("Key blob auth key %s is unreadable: %s",
                          self._auth_key_path, exc)
                if create:
                    raise KeyBlobError(
                        "Key blob auth key is corrupt; refusing to overwrite it"
                    ) from exc
                return None
            self._auth_key = key
            return key
        if not create:
            return None
        key = os.urandom(32)
        _write_private(self._auth_key_path, (key.hex() + "\n").encode("ascii"))
        self._auth_key = key
        log.info("Created controller blob-auth key (%s)", self._auth_key_path)
        return key

    def _atomic_save(self, blob: dict) -> None:
        """Validate, authenticate and atomically write a blob with mode 0600."""
        try:
            _validate_blob(blob)
        except KeyBlobError:
            raise
        except Exception as exc:
            raise KeyBlobError(f"Invalid key blob: {exc}") from exc
        auth_key = self._get_auth_key(create=True)
        if auth_key is None:
            raise KeyBlobError("No key blob auth key available")
        blob["blob_mac"] = _compute_blob_mac(blob, auth_key)
        data = json.dumps(blob, indent=2, sort_keys=True).encode()
        if len(data) > MAX_BLOB_BYTES:
            raise KeyBlobError("Key blob exceeds size limit")
        _write_private(self._blob_path, data)
        self._blob_error = None

    def _load(self) -> None:
        self._load_lockout_state()
        if not self._blob_path.exists():
            return
        try:
            if self._blob_path.stat().st_size > MAX_BLOB_BYTES:
                raise KeyBlobError("blob exceeds size limit")
            raw = self._blob_path.read_text()
            blob = json.loads(raw)
            _validate_blob(blob)
        except KeyBlobError as exc:
            self._blob_error = str(exc)
            log.error("Rejected key blob %s: %s", self._blob_path, exc)
            return
        except Exception as exc:
            self._blob_error = str(exc)
            log.error("Failed to load key blob %s: %s", self._blob_path, exc)
            return

        auth_key = self._get_auth_key(create=False)
        mac = blob.get("blob_mac")
        if auth_key is not None and isinstance(mac, str):
            if not _verify_blob_mac(blob, auth_key):
                self._blob_error = (
                    "blob authentication failed (tampered or belongs to a "
                    "different controller)"
                )
                log.error("Rejected key blob %s: %s",
                          self._blob_path, self._blob_error)
                return
            verified = True
        else:
            verified = False
        if not verified:
            if not self._allow_legacy:
                self._blob_error = (
                    "blob is not authenticated by this controller "
                    "(legacy; operator migration required)"
                )
                log.error("Rejected unauthenticated key blob %s: %s",
                          self._blob_path, self._blob_error)
                return
            log.warning("Loading UNAUTHENTICATED legacy key blob %s "
                        "(operator-confirmed migration)", self._blob_path)
            # Re-sign immediately so the migration completes exactly once.
            self._atomic_save(blob)

        self._blob      = blob
        self._method    = BackupMethod(blob["method"])
        self._hkdf_salt = _unb64(blob["hkdf_salt"])
        self._blob_error = None
        self._state     = KeyState.LOCKED
        log.debug("Key blob loaded: method=%s", self._method.value)

    def _load_lockout_state(self) -> None:
        if not self._lockout_path.exists():
            return
        try:
            if self._lockout_path.stat().st_size > _MAX_LOCKOUT_STATE_BYTES:
                raise ValueError("state file oversized")
            data = json.loads(self._lockout_path.read_text())
            if not isinstance(data, dict):
                raise ValueError("state is not an object")
            attempts = data.get("failed_attempts", 0)
            if type(attempts) is not int:
                raise ValueError("failed_attempts is not an integer")
            attempts = max(0, min(attempts, self.MAX_ATTEMPTS))
            until = data.get("lockout_until", 0)
            if type(until) not in (int, float):
                raise ValueError("lockout_until is not numeric")
            now = time.time()
            remaining = max(0.0, float(until) - now)
            # Never allow a tampered state file to lock the controller out for
            # longer than one normal lockout period.
            remaining = min(remaining, float(self.LOCKOUT_SECONDS))
            if remaining > 0:
                self._failed_attempts = self.MAX_ATTEMPTS
                self._lockout_until = time.monotonic() + remaining
                log.warning("Restored unlock lockout: %ds remaining", int(remaining))
            else:
                self._failed_attempts = min(attempts, self.MAX_ATTEMPTS - 1)
                self._lockout_until = 0.0
        except Exception as exc:
            log.warning("Ignoring unreadable unlock state %s: %s",
                        self._lockout_path, exc)
            self._failed_attempts = 0
            self._lockout_until = 0.0

    def _persist_lockout_state(self) -> None:
        remaining = max(0.0, self._lockout_until - time.monotonic())
        data = {
            "failed_attempts": min(self._failed_attempts, self.MAX_ATTEMPTS),
            "lockout_until": time.time() + remaining,
            "updated_at": time.time(),
        }
        try:
            _write_private(self._lockout_path,
                           json.dumps(data, sort_keys=True).encode())
        except Exception as exc:
            # Persistence is defence-in-depth; do not break unlock on ENOSPC.
            log.error("Failed to persist unlock state: %s", exc)

    def _reset_failures(self) -> None:
        self._failed_attempts = 0
        self._lockout_until = 0.0
        self._persist_lockout_state()

    def _check_rate_limit(self) -> None:
        if self._lockout_until:
            if time.monotonic() < self._lockout_until:
                raise UnlockRateLimitedError(self._lockout_until)
            # Lockout expired — start a fresh attempt window.
            self._failed_attempts = 0
            self._lockout_until = 0.0
            self._persist_lockout_state()

    def _record_failure(self) -> None:
        self._failed_attempts = min(self._failed_attempts + 1, self.MAX_ATTEMPTS)
        if self._failed_attempts >= self.MAX_ATTEMPTS:
            self._lockout_until = time.monotonic() + self.LOCKOUT_SECONDS
            log.warning("Key unlock rate limited after %d failures (%ds lockout)",
                        self._failed_attempts, self.LOCKOUT_SECONDS)
        self._persist_lockout_state()

    async def _evict_after(self, ttl: int) -> None:
        await asyncio.sleep(ttl)
        self.evict_injected()


# ── Pure crypto helpers ───────────────────────────────────────────────────────

def _b64(data: bytes) -> str:
    return base64.b64encode(data).decode()


def _unb64(s: str) -> bytes:
    return base64.b64decode(s)


# ── Blob validation and authentication ───────────────────────────────────────

def _require_b64(blob: dict, name: str, expected_len: int) -> bytes:
    value = blob.get(name)
    if not isinstance(value, str):
        raise KeyBlobError(f"{name} is missing or not a string")
    if len(value) > MAX_B64_FIELD_CHARS:
        raise KeyBlobError(f"{name} is oversized")
    try:
        raw = base64.b64decode(value.encode("ascii"), validate=True)
    except Exception as exc:
        raise KeyBlobError(f"{name} is not valid base64") from exc
    if len(raw) != expected_len:
        raise KeyBlobError(
            f"{name} must decode to {expected_len} bytes, got {len(raw)}"
        )
    return raw


def _check_b64_if_present(blob: dict, name: str) -> None:
    value = blob.get(name)
    if value is None:
        return
    if not isinstance(value, str):
        raise KeyBlobError(f"{name} is not a string")
    if len(value) > MAX_B64_FIELD_CHARS:
        raise KeyBlobError(f"{name} is oversized")
    try:
        base64.b64decode(value.encode("ascii"), validate=True)
    except Exception as exc:
        raise KeyBlobError(f"{name} is not valid base64") from exc


def _validate_blob(blob: Any) -> None:
    """
    Enforce blob version, method and field/Argon2 policy bounds.

    Pure structural/policy validation: callers must separately verify
    ``blob_mac``.  This runs before any KDF or AEAD work so a hostile blob can
    neither weaken the password KDF nor trigger unbounded memory use.
    """
    if not isinstance(blob, dict):
        raise KeyBlobError("blob is not a JSON object")

    version = blob.get("version")
    if type(version) is not int or version != BLOB_VERSION:
        raise KeyBlobError(f"unsupported blob version: {version!r}")

    method = blob.get("method")
    if not isinstance(method, str) or method not in SUPPORTED_METHODS:
        raise KeyBlobError(f"unknown backup method: {method!r}")

    controller_id = blob.get("controller_id")
    if not isinstance(controller_id, str):
        raise KeyBlobError("controller_id is missing or not a string")
    if len(controller_id) > MAX_CONTROLLER_ID_CHARS:
        raise KeyBlobError("controller_id is oversized")

    _require_b64(blob, "hkdf_salt", 32)
    for optional in ("verify_nonce", "verify_ct", "argon2_salt",
                     "key_nonce", "key_ct"):
        _check_b64_if_present(blob, optional)

    if method in (BackupMethod.PASSWORD.value, BackupMethod.EXPORT.value):
        _require_b64(blob, "verify_nonce", 12)
        _require_b64(blob, "verify_ct", _VERIFY_CT_LEN)

    if method == BackupMethod.PASSWORD.value:
        t = blob.get("argon2_t")
        m = blob.get("argon2_m")
        p = blob.get("argon2_p")
        for name, value in (("argon2_t", t), ("argon2_m", m), ("argon2_p", p)):
            if type(value) is not int:
                raise KeyBlobError(f"{name} is missing or not an integer")
        if not (ARGON2_T_MIN <= t <= ARGON2_T_MAX):
            raise KeyBlobError(
                f"argon2_t={t} outside policy [{ARGON2_T_MIN}, {ARGON2_T_MAX}]"
            )
        if not (ARGON2_M_MIN <= m <= ARGON2_M_MAX):
            raise KeyBlobError(
                f"argon2_m={m} outside policy [{ARGON2_M_MIN}, {ARGON2_M_MAX}]"
            )
        if not (ARGON2_P_MIN <= p <= ARGON2_P_MAX):
            raise KeyBlobError(
                f"argon2_p={p} outside policy [{ARGON2_P_MIN}, {ARGON2_P_MAX}]"
            )
        if m < 8 * p:
            raise KeyBlobError("argon2_m is too small for argon2_p")
        _require_b64(blob, "argon2_salt", 16)
        _require_b64(blob, "key_nonce", 12)
        _require_b64(blob, "key_ct", 48)

    mac = blob.get("blob_mac")
    if mac is not None:
        if not isinstance(mac, str) or len(mac) > 128:
            raise KeyBlobError("blob_mac is malformed")


def _canonical_blob_bytes(blob: dict) -> bytes:
    payload = {name: blob[name] for name in _AUTH_FIELDS if name in blob}
    return _BLOB_AUTH_DOMAIN + json.dumps(
        payload, sort_keys=True, separators=(",", ":"), ensure_ascii=True
    ).encode("utf-8")


def _compute_blob_mac(blob: dict, auth_key: bytes) -> str:
    return hmac.new(auth_key, _canonical_blob_bytes(blob),
                    hashlib.sha256).hexdigest()


def _verify_blob_mac(blob: dict, auth_key: bytes) -> bool:
    given = blob.get("blob_mac")
    if not isinstance(given, str) or len(given) != 64:
        return False
    expected = _compute_blob_mac(blob, auth_key)
    return hmac.compare_digest(given, expected)


def _write_private(path: Path, data: bytes) -> None:
    """Atomically write *data* to *path* with mode 0600 and fsync."""
    tmp = path.with_name(path.name + ".tmp")
    flags = os.O_WRONLY | os.O_CREAT | os.O_TRUNC | os.O_CLOEXEC
    if hasattr(os, "O_NOFOLLOW"):
        flags |= os.O_NOFOLLOW
    fd = os.open(tmp, flags, 0o600)
    try:
        try:
            os.write(fd, data)
            os.fsync(fd)
        finally:
            os.close(fd)
        os.chmod(tmp, 0o600)
        os.replace(tmp, path)
        try:
            dfd = os.open(path.parent, os.O_RDONLY)
            try:
                os.fsync(dfd)
            finally:
                os.close(dfd)
        except OSError:
            pass
    except BaseException:
        try:
            tmp.unlink()
        except OSError:
            pass
        raise


def _hkdf(ikm: bytes, salt: bytes, info: str) -> bytes:
    return HKDF(
        algorithm=hashes.SHA256(),
        length=32,
        salt=salt or None,
        info=info.encode(),
    ).derive(ikm)


def _encrypt(plaintext: bytes, key: bytes) -> tuple[bytes, bytes]:
    """Returns (nonce, ciphertext+tag)."""
    nonce = os.urandom(12)
    ct = ChaCha20Poly1305(key).encrypt(nonce, plaintext, b"")
    return nonce, ct


def _decrypt(nonce: bytes, ct_tag: bytes, key: bytes) -> bytes:
    """Raises InvalidTag on wrong key."""
    return ChaCha20Poly1305(key).decrypt(nonce, ct_tag, b"")


def _make_verify_blob(master_key: bytes, hkdf_salt: bytes) -> tuple[bytes, bytes]:
    """Return (nonce, ciphertext+tag) for the key-verification AEAD blob."""
    verify_key = _hkdf(master_key, hkdf_salt, f"ozma:{_SUBKEY_VERSION}:verify")
    return _encrypt(_VERIFY_PLAINTEXT, verify_key)


def _verify_master_key(candidate: bytes, hkdf_salt: bytes,
                        v_nonce: bytes, v_ct: bytes) -> bool:
    """Verify candidate master key against stored verification blob."""
    verify_key = _hkdf(candidate, hkdf_salt, f"ozma:{_SUBKEY_VERSION}:verify")
    try:
        plaintext = _decrypt(v_nonce, v_ct, verify_key)
        return plaintext == _VERIFY_PLAINTEXT
    except InvalidTag:
        return False


def _derive_kek_password(password: str, salt: bytes,
                          t: int, m: int, p: int) -> bytes:
    if not _HAS_ARGON2:
        raise RuntimeError("argon2-cffi not installed")
    return hash_secret_raw(
        secret=password.encode(),
        salt=salt,
        time_cost=t,
        memory_cost=m,
        parallelism=p,
        hash_len=32,
        type=_Argon2Type.ID,
    )


async def _calibrate_argon2(target_ms: int = 1500) -> int:
    """
    Return the largest Argon2id memory_cost (KiB) that completes in target_ms.
    Defaults to 131072 (128 MiB) if calibration cannot run.
    """
    if not _HAS_ARGON2:
        return 65536
    import time as _time
    test_pw = b"calibration-test"
    test_salt = os.urandom(16)
    best = 65536
    for m in [65536, 131072, 262144]:
        t0 = _time.monotonic()
        try:
            _derive_kek_password(test_pw.decode(), test_salt, t=3, m=m, p=4)
        except Exception:
            break
        elapsed_ms = (_time.monotonic() - t0) * 1000
        if elapsed_ms <= target_ms:
            best = m
        else:
            break
    log.debug("Argon2 calibration: selected m=%d KiB", best)
    return best
