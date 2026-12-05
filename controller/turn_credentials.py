# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Short-lived TURN credentials for nodes and sessions.

The controller acts as an RFC 8489 long-term credential issuer using the
coturn ``use-auth-secret`` convention:

* username  = ``"<expiry_epoch>:<subject>:<realm>"``
* credential = ``base64(HMAC(secret, username))``

The default HMAC profile is SHA-1 because that is what coturn's
``use-auth-secret`` mode verifies. An explicit ``hmac-sha256`` profile is
available only for a relay deployment that is known to verify it; enabling it
against stock coturn makes every credential fail at the relay.

The realm and subject are both authenticated by the MAC and checked by
``verify`` before the MAC and expiry. Secrets must be at least 32 bytes of
random data. Rotation uses a current secret for issuance plus an optional
previous secret that is still accepted by the verifier:

* issue  -> current secret only
* verify -> current secret, then previous secret

The secret is never logged or serialized; only the derived credential leaves
the controller.
"""

from __future__ import annotations

import base64
import hashlib
import hmac
import time
from pathlib import Path

DEFAULT_TTL_SECONDS = 3600
MAX_TTL_SECONDS = 86400
MAX_SUBJECT_LENGTH = 128
MAX_REALM_LENGTH = 128
MIN_SECRET_BYTES = 32
DEFAULT_REALM = "ozma"

PROFILE_HMAC_SHA1 = "hmac-sha1"
PROFILE_HMAC_SHA256 = "hmac-sha256"
_PROFILE_DIGESTS = {
    PROFILE_HMAC_SHA1: hashlib.sha1,
    PROFILE_HMAC_SHA256: hashlib.sha256,
}

# Placeholder secrets that are long enough but still guessable.
_WEAK_SECRET_VALUES = frozenset(
    {
        "changemechangemechangemechangeme",
        "passwordpasswordpasswordpassword",
        "secretsecretsecretsecretsecretse",
        "ozmaozmaozmaozmaozmaozmaozmaozma",
    }
)


class TurnCredentialError(ValueError):
    """Typed TURN credential configuration/issuance failure."""

    def __init__(self, code: str, message: str) -> None:
        super().__init__(message)
        self.code = code


def parse_turn_servers(raw: str) -> list[str]:
    """Parse and validate ``OZMA_TURN_SERVERS``.

    The value is a comma list of ``turn:``/``turns:`` URLs such as
    ``turn:relay.example:3478?transport=udp``. Malformed values raise
    :class:`TurnCredentialError` at startup rather than issuing credentials
    for a server the node cannot use.
    """
    servers: list[str] = []
    for entry in (raw or "").split(","):
        value = entry.strip()
        if not value:
            continue
        scheme, separator, rest = value.partition(":")
        if not separator or scheme.lower() not in ("turn", "turns"):
            raise TurnCredentialError(
                "turn_server_invalid",
                f"TURN server {value!r} must use the turn: or turns: scheme",
            )
        rest = rest.strip()
        if rest.startswith("//"):
            rest = rest[2:]
        authority, _, query = rest.partition("?")
        if not authority:
            raise TurnCredentialError(
                "turn_server_invalid", f"TURN server {value!r} has no host"
            )
        if "@" in authority:
            raise TurnCredentialError(
                "turn_server_invalid",
                f"TURN server {value!r} must not embed credentials",
            )
        _validate_authority(authority, value)
        for pair in query.split("&"):
            if not pair:
                continue
            key, _, transport = pair.partition("=")
            if key.lower() != "transport":
                raise TurnCredentialError(
                    "turn_server_invalid",
                    f"TURN server {value!r} has unsupported query parameter {key!r}",
                )
            if transport.lower() not in ("udp", "tcp", "tls"):
                raise TurnCredentialError(
                    "turn_server_invalid",
                    f"TURN server {value!r} has unsupported transport {transport!r}",
                )
        servers.append(value)
    return servers


def _validate_authority(authority: str, original: str) -> None:
    if authority.startswith("["):
        host, separator, tail = authority[1:].partition("]")
        if not separator or not host:
            raise TurnCredentialError(
                "turn_server_invalid",
                f"TURN server {original!r} has an invalid IPv6 host",
            )
        if tail:
            if not tail.startswith(":"):
                raise TurnCredentialError(
                    "turn_server_invalid",
                    f"TURN server {original!r} has an invalid port",
                )
            _validate_port(tail[1:], original)
        return
    if ":" in authority:
        if authority.count(":") != 1:
            raise TurnCredentialError(
                "turn_server_invalid",
                f"TURN server {original!r} must bracket an IPv6 address",
            )
        _, port = authority.split(":", 1)
        _validate_port(port, original)


def _validate_port(port: str, original: str) -> None:
    if not port.isdigit() or not 0 < int(port) <= 65535:
        raise TurnCredentialError(
            "turn_server_invalid", f"TURN server {original!r} has an invalid port"
        )


def credential_for(
    secret: str, username: str, profile: str = PROFILE_HMAC_SHA1
) -> str:
    """Return the long-term TURN credential for ``username``.

    ``profile`` selects the shared-secret HMAC. Keep the default SHA-1 profile
    for coturn; the SHA-256 profile is an explicit deployment contract.
    """
    digestmod = _profile_digest(profile)
    digest = hmac.new(
        secret.encode("utf-8"), username.encode("utf-8"), digestmod
    ).digest()
    return base64.b64encode(digest).decode("ascii")


def verify_credential(
    secret: str,
    username: str,
    credential: str,
    profile: str = PROFILE_HMAC_SHA1,
) -> bool:
    """Constant-time credential check used by tests and TURN servers."""
    expected = credential_for(secret, username, profile).encode("ascii")
    return hmac.compare_digest(expected, (credential or "").encode("utf-8"))


def _profile_digest(profile: str):
    digestmod = _PROFILE_DIGESTS.get(profile)
    if digestmod is None:
        raise TurnCredentialError(
            "turn_profile_invalid",
            "OZMA_TURN_CREDENTIAL_PROFILE must be hmac-sha1 or hmac-sha256",
        )
    return digestmod


def _validate_secret(value: str, name: str) -> str:
    secret = (value or "").strip()
    if not secret:
        raise TurnCredentialError(
            "turn_secret_missing", f"{name} is required with OZMA_TURN_SERVERS"
        )
    raw = secret.encode("utf-8")
    if len(raw) < MIN_SECRET_BYTES:
        raise TurnCredentialError(
            "turn_secret_weak",
            f"{name} must be at least {MIN_SECRET_BYTES} bytes of random data",
        )
    if secret.lower() in _WEAK_SECRET_VALUES:
        raise TurnCredentialError(
            "turn_secret_weak", f"{name} is a known placeholder value"
        )
    if len(set(raw)) < 8:
        raise TurnCredentialError(
            "turn_secret_weak", f"{name} does not contain enough random data"
        )
    for period in range(1, min(16, len(raw) // 2) + 1):
        if len(raw) % period == 0 and raw == raw[:period] * (len(raw) // period):
            raise TurnCredentialError(
                "turn_secret_weak", f"{name} repeats a short pattern"
            )
    return secret


def _read_secret_file(path: str, name: str) -> str:
    try:
        return Path(path).read_text(encoding="utf-8").strip()
    except OSError:
        raise TurnCredentialError(
            "turn_secret_file_invalid", f"{name} could not be read"
        ) from None


def _resolve_secret(
    secret: str, secret_file: str, name: str, *, required: bool
) -> str:
    secret = (secret or "").strip()
    secret_file = (secret_file or "").strip()
    if secret and secret_file:
        raise TurnCredentialError(
            "turn_secret_ambiguous",
            f"set only one of {name} or {name}_FILE",
        )
    if secret_file:
        secret = _read_secret_file(secret_file, f"{name}_FILE")
    if not required and not secret:
        return ""
    return _validate_secret(secret, name)


def _clean_realm(realm: str) -> str:
    realm = (realm or "").strip()
    if not realm:
        raise TurnCredentialError(
            "turn_realm_invalid", "OZMA_TURN_REALM must not be empty"
        )
    if len(realm) > MAX_REALM_LENGTH:
        raise TurnCredentialError(
            "turn_realm_invalid", "OZMA_TURN_REALM is too long"
        )
    if ":" in realm or any(ord(char) < 32 or ord(char) == 127 for char in realm):
        raise TurnCredentialError(
            "turn_realm_invalid",
            "OZMA_TURN_REALM must not contain ':' or control characters",
        )
    return realm


def _split_username(username: str) -> tuple[int, str, str] | None:
    parts = (username or "").split(":")
    if len(parts) != 3:
        return None
    expiry, subject, realm = parts
    if not expiry.isdigit() or not subject or not realm:
        return None
    return int(expiry), subject, realm


def _text_equal(left: str, right: str) -> bool:
    return hmac.compare_digest(left.encode("utf-8"), right.encode("utf-8"))


class TurnCredentialIssuer:
    """Issues and verifies short-lived TURN long-term credentials."""

    def __init__(
        self,
        servers: str | list[str],
        secret: str = "",
        ttl_seconds: int = DEFAULT_TTL_SECONDS,
        *,
        previous_secret: str = "",
        secret_file: str = "",
        previous_secret_file: str = "",
        realm: str = DEFAULT_REALM,
        profile: str = PROFILE_HMAC_SHA1,
    ) -> None:
        if isinstance(servers, str):
            parsed_servers = parse_turn_servers(servers)
        else:
            parsed_servers = parse_turn_servers(",".join(servers))
        if not parsed_servers:
            raise TurnCredentialError(
                "turn_not_configured", "no OZMA_TURN_SERVERS are configured"
            )
        if not isinstance(ttl_seconds, int) or not 0 < ttl_seconds <= MAX_TTL_SECONDS:
            raise TurnCredentialError(
                "turn_ttl_invalid",
                f"OZMA_TURN_TTL_SECONDS must be between 1 and {MAX_TTL_SECONDS}",
            )
        self._realm = _clean_realm(realm)
        _profile_digest(profile)
        current = _resolve_secret(
            secret, secret_file, "OZMA_TURN_SECRET", required=True
        )
        previous = _resolve_secret(
            previous_secret,
            previous_secret_file,
            "OZMA_TURN_PREVIOUS_SECRET",
            required=False,
        )
        self._secrets = (current, previous) if previous else (current,)
        self._servers = parsed_servers
        self.ttl_seconds = ttl_seconds
        self.profile = profile

    @classmethod
    def from_settings(
        cls,
        servers: str,
        secret: str = "",
        ttl_seconds: int = DEFAULT_TTL_SECONDS,
        *,
        previous_secret: str = "",
        secret_file: str = "",
        previous_secret_file: str = "",
        realm: str = DEFAULT_REALM,
        profile: str = PROFILE_HMAC_SHA1,
    ) -> "TurnCredentialIssuer | None":
        """Build an issuer, or ``None`` when TURN is not configured.

        A partially configured value (servers without a secret) raises a typed
        error instead of issuing credentials the TURN server would reject.
        """
        if not (servers or "").strip():
            return None
        return cls(
            servers,
            secret,
            ttl_seconds,
            previous_secret=previous_secret,
            secret_file=secret_file,
            previous_secret_file=previous_secret_file,
            realm=realm,
            profile=profile,
        )

    @property
    def servers(self) -> list[str]:
        return list(self._servers)

    @property
    def realm(self) -> str:
        return self._realm

    @property
    def rotation_enabled(self) -> bool:
        return len(self._secrets) > 1

    def issue(self, subject: str, now: float | None = None) -> dict:
        """Issue one credential set for ``subject`` (node or session id)."""
        subject = _clean_subject(subject)
        issued_at = int(time.time() if now is None else now)
        expires_at = issued_at + self.ttl_seconds
        username = f"{expires_at}:{subject}:{self._realm}"
        return {
            "servers": list(self._servers),
            "username": username,
            "credential": credential_for(self._secrets[0], username, self.profile),
            "expires_at": expires_at,
        }

    def verify(
        self,
        username: str,
        credential: str,
        *,
        subject: str,
        realm: str,
        now: float | None = None,
    ) -> bool:
        """Verify binding, MAC and expiry, in that order.

        ``subject`` and ``realm`` are the values the caller expects. They are
        compared before the MAC and expiry so a credential minted for another
        node/session or realm is rejected even when the MAC is valid. The MAC
        is verified before the embedded expiry, so an expired credential is
        not distinguishable from a forged one by timing or oracle behavior.
        """
        parsed = _split_username(username)
        if parsed is None:
            return False
        expiry, embedded_subject, embedded_realm = parsed
        if not _text_equal(embedded_subject, subject):
            return False
        if not _text_equal(embedded_realm, realm):
            return False
        if not self._verify_mac(username, credential or ""):
            return False
        current = int(time.time() if now is None else now)
        return expiry > current

    def _verify_mac(self, username: str, credential: str) -> bool:
        valid = False
        for secret in self._secrets:
            valid |= verify_credential(secret, username, credential, self.profile)
        return valid

    def __repr__(self) -> str:
        return (
            f"TurnCredentialIssuer(servers={self._servers!r}, "
            f"realm={self._realm!r}, profile={self.profile!r}, "
            f"ttl_seconds={self.ttl_seconds}, secret=<redacted>)"
        )


def _clean_subject(subject: str) -> str:
    subject = (subject or "").strip()
    if not subject:
        raise TurnCredentialError(
            "turn_subject_missing", "a node or session id is required"
        )
    if len(subject) > MAX_SUBJECT_LENGTH:
        raise TurnCredentialError(
            "turn_subject_invalid", "node or session id is too long"
        )
    if ":" in subject or any(ord(char) < 32 or ord(char) == 127 for char in subject):
        raise TurnCredentialError(
            "turn_subject_invalid",
            "node or session id must not contain ':' or control characters",
        )
    return subject
