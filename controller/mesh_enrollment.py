# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""One-time mesh CA enrollment tokens.

Every CSR the controller signs must be authorised by an operator-provisioned
token that is bound to one node id and one CSR public key (SPKI SHA-256). The
token is opaque, single use, expires, and is stored only as a SHA-256 digest in
``mesh-enrollment-tokens.json`` (mode ``0600``) beside the mesh CA state.

The node bearer token in :mod:`node_tokens` authenticates feed/TURN requests but
does **not** authorise certificate issuance. Only a grant from this store does.
"""

from __future__ import annotations

import datetime as _dt
import hashlib
import json
import os
import secrets
import tempfile
import threading
from dataclasses import dataclass
from pathlib import Path

from mesh_ca import MeshCaError, validate_node_id

STORE_VERSION = 1
ENROLLMENT_TOKENS_FILE = "mesh-enrollment-tokens.json"
DEFAULT_TOKEN_TTL_SECONDS = 60 * 60
MAX_TOKEN_TTL_SECONDS = 7 * 24 * 60 * 60
MIN_TOKEN_TTL_SECONDS = 60
_TOKEN_BYTES = 32


class MeshEnrollmentError(ValueError):
    """Typed one-time enrollment token failure."""

    def __init__(self, code: str, message: str) -> None:
        super().__init__(message)
        self.code = code


@dataclass(frozen=True)
class EnrollmentGrant:
    """The authorisation carried by one one-time token."""

    node_id: str
    key_fingerprint: str
    created_at: _dt.datetime
    expires_at: _dt.datetime


def normalise_key_fingerprint(value: str) -> str:
    """Validate a CSR SPKI SHA-256 fingerprint (lowercase hex)."""
    text = (value or "").strip().lower()
    if text.startswith("sha256:"):
        text = text[7:]
    if len(text) != 64 or any(char not in "0123456789abcdef" for char in text):
        raise MeshEnrollmentError(
            "mesh_enrollment_key_invalid",
            "CSR public-key fingerprint must be 64 lowercase hex characters",
        )
    return text


def _format_timestamp(value: _dt.datetime) -> str:
    return (
        value.astimezone(_dt.timezone.utc)
        .replace(microsecond=0)
        .isoformat()
        .replace("+00:00", "Z")
    )


def _parse_timestamp(value: str) -> _dt.datetime:
    text = (value or "").strip()
    if text.endswith("Z"):
        text = text[:-1] + "+00:00"
    try:
        parsed = _dt.datetime.fromisoformat(text)
    except ValueError as error:
        raise MeshEnrollmentError(
            "mesh_enrollment_store_invalid", "enrollment token timestamp is not RFC 3339"
        ) from error
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=_dt.timezone.utc)
    return parsed.astimezone(_dt.timezone.utc)


def _token_digest(token: str) -> str:
    return hashlib.sha256(token.encode("utf-8")).hexdigest()


class MeshEnrollmentTokenStore:
    """JSON-backed one-time token grants with atomic, permissioned writes."""

    def __init__(self, directory: str | os.PathLike[str]) -> None:
        self._directory = Path(directory).expanduser()
        self._path = self._directory / ENROLLMENT_TOKENS_FILE
        self._lock = threading.RLock()
        self._grants: dict[str, EnrollmentGrant] = {}
        self._load()

    @property
    def path(self) -> Path:
        return self._path

    # ── persistence ─────────────────────────────────────────────────────────

    def _load(self) -> None:
        try:
            raw = self._path.read_text()
        except FileNotFoundError:
            return
        except OSError as error:
            raise MeshEnrollmentError(
                "mesh_enrollment_io", f"read enrollment token store: {error}"
            ) from error
        try:
            data = json.loads(raw)
        except json.JSONDecodeError:
            raise MeshEnrollmentError(
                "mesh_enrollment_store_invalid",
                f"enrollment token store {self._path.name} is not valid JSON",
            ) from None
        if not isinstance(data, dict):
            raise MeshEnrollmentError(
                "mesh_enrollment_store_invalid",
                f"enrollment token store {self._path.name} is not an object",
            )
        tokens = data.get("tokens")
        if tokens is None:
            tokens = {}
        if not isinstance(tokens, dict):
            raise MeshEnrollmentError(
                "mesh_enrollment_store_invalid",
                f"enrollment token store {self._path.name} has a malformed tokens map",
            )
        loaded: dict[str, EnrollmentGrant] = {}
        for digest, entry in tokens.items():
            if (
                not isinstance(digest, str)
                or len(digest) != 64
                or any(char not in "0123456789abcdef" for char in digest)
                or not isinstance(entry, dict)
            ):
                raise MeshEnrollmentError(
                    "mesh_enrollment_store_invalid",
                    f"enrollment token store {self._path.name} has a malformed entry",
                )
            try:
                node_id = validate_node_id(str(entry.get("node_id", "")))
                key_fingerprint = normalise_key_fingerprint(
                    str(entry.get("key_fingerprint", ""))
                )
                created_at = _parse_timestamp(str(entry.get("created_at", "")))
                expires_at = _parse_timestamp(str(entry.get("expires_at", "")))
            except (MeshCaError, MeshEnrollmentError) as error:
                raise MeshEnrollmentError(
                    "mesh_enrollment_store_invalid",
                    f"enrollment token store {self._path.name} has an invalid entry: {error}",
                ) from error
            if expires_at <= created_at:
                raise MeshEnrollmentError(
                    "mesh_enrollment_store_invalid",
                    f"enrollment token store {self._path.name} has a non-positive TTL",
                )
            loaded[digest] = EnrollmentGrant(
                node_id=node_id,
                key_fingerprint=key_fingerprint,
                created_at=created_at,
                expires_at=expires_at,
            )
        self._grants = loaded

    def _save(self) -> None:
        payload = {
            "version": STORE_VERSION,
            "tokens": {
                digest: {
                    "node_id": grant.node_id,
                    "key_fingerprint": grant.key_fingerprint,
                    "created_at": _format_timestamp(grant.created_at),
                    "expires_at": _format_timestamp(grant.expires_at),
                }
                for digest, grant in sorted(self._grants.items())
            },
        }
        try:
            self._directory.mkdir(parents=True, exist_ok=True, mode=0o700)
            descriptor, temporary = tempfile.mkstemp(
                prefix=f".{self._path.name}.", dir=str(self._directory)
            )
            try:
                os.fchmod(descriptor, 0o600)
                with os.fdopen(descriptor, "w", encoding="utf-8") as handle:
                    json.dump(payload, handle, indent=2, sort_keys=True)
                    handle.write("\n")
                    handle.flush()
                    os.fsync(handle.fileno())
                os.replace(temporary, self._path)
                os.chmod(self._path, 0o600)
            except BaseException:
                try:
                    os.unlink(temporary)
                except OSError:
                    pass
                raise
        except OSError as error:
            raise MeshEnrollmentError(
                "mesh_enrollment_io", f"write enrollment token store: {error}"
            ) from error

    def _prune(self, now: _dt.datetime) -> None:
        expired = [
            digest
            for digest, grant in self._grants.items()
            if grant.expires_at <= now
        ]
        for digest in expired:
            del self._grants[digest]

    # ── grants ───────────────────────────────────────────────────────────────

    def issue(
        self,
        node_id: str,
        key_fingerprint: str,
        *,
        ttl_seconds: int = DEFAULT_TOKEN_TTL_SECONDS,
        now: _dt.datetime | None = None,
    ) -> tuple[str, EnrollmentGrant]:
        """Create a single-use token bound to ``node_id`` and one public key.

        The returned token is the only copy of the secret; only its SHA-256
        digest is persisted.
        """
        try:
            node_id = validate_node_id(node_id)
        except MeshCaError as error:
            raise MeshEnrollmentError(error.code, str(error)) from error
        key_fingerprint = normalise_key_fingerprint(key_fingerprint)
        if (
            not isinstance(ttl_seconds, int)
            or not MIN_TOKEN_TTL_SECONDS <= ttl_seconds <= MAX_TOKEN_TTL_SECONDS
        ):
            raise MeshEnrollmentError(
                "mesh_enrollment_ttl_invalid",
                f"enrollment token TTL must be between {MIN_TOKEN_TTL_SECONDS} "
                f"and {MAX_TOKEN_TTL_SECONDS} seconds",
            )
        issued_at = (now or _dt.datetime.now(_dt.timezone.utc)).astimezone(
            _dt.timezone.utc
        ).replace(microsecond=0)
        expires_at = issued_at + _dt.timedelta(seconds=ttl_seconds)
        token = secrets.token_urlsafe(_TOKEN_BYTES)
        grant = EnrollmentGrant(
            node_id=node_id,
            key_fingerprint=key_fingerprint,
            created_at=issued_at,
            expires_at=expires_at,
        )
        with self._lock:
            self._prune(issued_at)
            self._grants[_token_digest(token)] = grant
            self._save()
        return token, grant

    def lookup(self, token: str, *, now: _dt.datetime | None = None) -> EnrollmentGrant:
        """Return the grant for ``token`` without consuming it."""
        candidate = (token or "").strip()
        if not candidate:
            raise MeshEnrollmentError(
                "mesh_enrollment_token_required", "an enrollment token is required"
            )
        moment = (now or _dt.datetime.now(_dt.timezone.utc)).astimezone(
            _dt.timezone.utc
        )
        with self._lock:
            grant = self._grants.get(_token_digest(candidate))
            if grant is None:
                raise MeshEnrollmentError(
                    "mesh_enrollment_token_invalid",
                    "enrollment token is unknown or already used",
                )
            if grant.expires_at <= moment:
                raise MeshEnrollmentError(
                    "mesh_enrollment_token_expired", "enrollment token has expired"
                )
            return grant

    def redeem(
        self,
        token: str,
        *,
        node_id: str,
        key_fingerprint: str,
        now: _dt.datetime | None = None,
    ) -> EnrollmentGrant:
        """Verify and consume ``token`` atomically.

        A wrong node id or key is rejected without consuming the token; a
        correct grant is removed before the caller signs the certificate, so a
        replayed or concurrent request can never sign twice.
        """
        try:
            node_id = validate_node_id(node_id)
        except MeshCaError as error:
            raise MeshEnrollmentError(error.code, str(error)) from error
        key_fingerprint = normalise_key_fingerprint(key_fingerprint)
        moment = (now or _dt.datetime.now(_dt.timezone.utc)).astimezone(
            _dt.timezone.utc
        )
        candidate = (token or "").strip()
        if not candidate:
            raise MeshEnrollmentError(
                "mesh_enrollment_token_required", "an enrollment token is required"
            )
        with self._lock:
            digest = _token_digest(candidate)
            grant = self._grants.get(digest)
            if grant is None:
                raise MeshEnrollmentError(
                    "mesh_enrollment_token_invalid",
                    "enrollment token is unknown or already used",
                )
            if grant.expires_at <= moment:
                raise MeshEnrollmentError(
                    "mesh_enrollment_token_expired", "enrollment token has expired"
                )
            if grant.node_id != node_id:
                raise MeshEnrollmentError(
                    "mesh_enrollment_token_node_mismatch",
                    "enrollment token is bound to a different node id",
                )
            if grant.key_fingerprint != key_fingerprint:
                raise MeshEnrollmentError(
                    "mesh_enrollment_token_key_mismatch",
                    "enrollment token is bound to a different CSR public key",
                )
            del self._grants[digest]
            self._save()
            return grant
