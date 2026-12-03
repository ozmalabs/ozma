# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Short-lived TURN credentials for nodes and sessions.

The controller acts as an RFC 8489 long-term credential issuer using the
coturn ``use-auth-secret`` convention:

* username  = ``"<expiry_epoch>:<node_or_session_id>"``
* credential = ``base64(HMAC-SHA1(secret, username))``

The same secret is configured on the TURN server. Credentials are scoped to
one node/session and expire after ``OZMA_TURN_TTL_SECONDS``. The secret is
never logged or serialized; only the derived credential leaves the controller.
"""

from __future__ import annotations

import base64
import hashlib
import hmac
import time

DEFAULT_TTL_SECONDS = 3600
MAX_TTL_SECONDS = 86400
MAX_SUBJECT_LENGTH = 128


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


def credential_for(secret: str, username: str) -> str:
    """Return the RFC 8489 long-term TURN credential for ``username``."""
    digest = hmac.new(
        secret.encode("utf-8"), username.encode("utf-8"), hashlib.sha1
    ).digest()
    return base64.b64encode(digest).decode("ascii")


def verify_credential(secret: str, username: str, credential: str) -> bool:
    """Constant-time credential check used by tests and TURN servers."""
    expected = credential_for(secret, username).encode("ascii")
    return hmac.compare_digest(expected, (credential or "").encode("utf-8"))


class TurnCredentialIssuer:
    """Issues and verifies short-lived TURN long-term credentials."""

    def __init__(
        self,
        servers: str | list[str],
        secret: str,
        ttl_seconds: int = DEFAULT_TTL_SECONDS,
    ) -> None:
        if isinstance(servers, str):
            parsed_servers = parse_turn_servers(servers)
        else:
            parsed_servers = parse_turn_servers(",".join(servers))
        if not parsed_servers:
            raise TurnCredentialError(
                "turn_not_configured", "no OZMA_TURN_SERVERS are configured"
            )
        secret = (secret or "").strip()
        if not secret:
            raise TurnCredentialError(
                "turn_secret_missing", "OZMA_TURN_SECRET is required with OZMA_TURN_SERVERS"
            )
        if not isinstance(ttl_seconds, int) or not 0 < ttl_seconds <= MAX_TTL_SECONDS:
            raise TurnCredentialError(
                "turn_ttl_invalid",
                f"OZMA_TURN_TTL_SECONDS must be between 1 and {MAX_TTL_SECONDS}",
            )
        self._servers = parsed_servers
        self._secret = secret
        self.ttl_seconds = ttl_seconds

    @classmethod
    def from_settings(
        cls,
        servers: str,
        secret: str,
        ttl_seconds: int = DEFAULT_TTL_SECONDS,
    ) -> "TurnCredentialIssuer | None":
        """Build an issuer, or ``None`` when TURN is not configured.

        A partially configured value (servers without a secret) raises a typed
        error instead of issuing credentials the TURN server would reject.
        """
        if not (servers or "").strip():
            return None
        return cls(servers, secret, ttl_seconds)

    @property
    def servers(self) -> list[str]:
        return list(self._servers)

    def issue(self, subject: str, now: float | None = None) -> dict:
        """Issue one credential set for ``subject`` (node or session id)."""
        subject = _clean_subject(subject)
        issued_at = int(time.time() if now is None else now)
        expires_at = issued_at + self.ttl_seconds
        username = f"{expires_at}:{subject}"
        return {
            "servers": list(self._servers),
            "username": username,
            "credential": credential_for(self._secret, username),
            "expires_at": expires_at,
        }

    def verify(
        self, username: str, credential: str, now: float | None = None
    ) -> bool:
        """Verify a credential and its embedded expiry."""
        expiry, separator, _subject = (username or "").partition(":")
        if not separator or not expiry.isdigit():
            return False
        current = int(time.time() if now is None else now)
        if int(expiry) <= current:
            return False
        return verify_credential(self._secret, username, credential or "")

    def __repr__(self) -> str:
        return (
            f"TurnCredentialIssuer(servers={self._servers!r}, "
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
