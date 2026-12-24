# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Explicit media-owned configuration for read-only Seerr discovery.

Discovery is scoped to the configured media catalog principal.  The older
voice-owned configuration remains the fallback only when none of the media
settings are present, so an operator cannot accidentally split Seerr origin,
user, and credential between the two owners.
"""

from __future__ import annotations

from dataclasses import dataclass, field
import os
import re
from typing import Any, Mapping

from yarl import URL


SEERR_ORIGIN_ENV = "OZMA_MEDIA_SEERR_ORIGIN"
SEERR_USER_ID_ENV = "OZMA_MEDIA_SEERR_USER_ID"
SEERR_API_KEY_ENV = "OZMA_MEDIA_SEERR_API_KEY"
SEERR_DISCOVERY_ENV = (SEERR_ORIGIN_ENV, SEERR_USER_ID_ENV, SEERR_API_KEY_ENV)

_API_KEY_PATTERN = re.compile(r"[!-~]+")
_LOOPBACK_HOSTS = frozenset({"localhost", "127.0.0.1", "::1"})
_MAX_USER_ID = (1 << 63) - 1


class DiscoveryConfigError(ValueError):
    """Invalid media-owned Seerr discovery configuration.

    Messages name settings but never include configured values or credentials.
    """


@dataclass(frozen=True)
class SeerrDiscoveryConfig:
    """Validated Seerr discovery origin, user, and credential."""

    origin: str
    user_id: int
    api_key: str = field(repr=False)

    def viewer_is_bound(self, ctx: Any, catalog_principal_user_id: str | None) -> bool:
        return viewer_is_bound(ctx, catalog_principal_user_id)


def _validate_origin(raw: str) -> str:
    if not raw or any(
        character.isspace() or ord(character) < 32 or ord(character) == 127
        for character in raw
    ):
        raise DiscoveryConfigError(
            f"{SEERR_ORIGIN_ENV} must be an HTTP(S) origin without credentials, query, or path."
        )
    try:
        url = URL(raw)
    except ValueError:
        raise DiscoveryConfigError(
            f"{SEERR_ORIGIN_ENV} must be an HTTP(S) origin without credentials, query, or path."
        ) from None
    if (
        url.scheme not in {"http", "https"}
        or not url.host
        or url.user is not None
        or url.password is not None
        or url.query_string
        or url.fragment
        or url.path != "/"
        or (url.scheme == "http" and url.host not in _LOOPBACK_HOSTS)
    ):
        raise DiscoveryConfigError(
            f"{SEERR_ORIGIN_ENV} must be an HTTP(S) origin without credentials, query, or path."
        )
    return str(url).rstrip("/")


def _validate_user_id(raw: str) -> int:
    if not re.fullmatch(r"[0-9]+", raw):
        raise DiscoveryConfigError(
            f"{SEERR_USER_ID_ENV} must be a positive integer."
        )
    try:
        user_id = int(raw)
    except ValueError:
        raise DiscoveryConfigError(
            f"{SEERR_USER_ID_ENV} must be a positive integer."
        ) from None
    if not 1 <= user_id <= _MAX_USER_ID:
        raise DiscoveryConfigError(
            f"{SEERR_USER_ID_ENV} must be a positive integer."
        )
    return user_id


def _validate_api_key(raw: str) -> str:
    if not _API_KEY_PATTERN.fullmatch(raw):
        raise DiscoveryConfigError(f"{SEERR_API_KEY_ENV} is invalid.")
    return raw


def configured_discovery(
    env: Mapping[str, str] | None = None,
) -> SeerrDiscoveryConfig | None:
    """Return validated explicit discovery settings, or None when all are unset.

    Partial configuration is rejected rather than falling back to the voice
    settings.  Invalid values raise a message that never contains the value.
    """
    values_env = os.environ if env is None else env
    values = {
        name: values_env.get(name, "").strip()
        for name in SEERR_DISCOVERY_ENV
    }
    if not any(values.values()):
        return None
    if not all(values.values()):
        raise DiscoveryConfigError(
            "Media Seerr discovery requires origin, user ID, and API key together."
        )
    return SeerrDiscoveryConfig(
        origin=_validate_origin(values[SEERR_ORIGIN_ENV]),
        user_id=_validate_user_id(values[SEERR_USER_ID_ENV]),
        api_key=_validate_api_key(values[SEERR_API_KEY_ENV]),
    )


def viewer_is_bound(ctx: Any, catalog_principal_user_id: str | None) -> bool:
    """Only the named JWT principal bound to the catalog may use discovery."""
    return bool(
        isinstance(catalog_principal_user_id, str)
        and catalog_principal_user_id
        and getattr(ctx, "authenticated", False)
        and getattr(ctx, "auth_method", "") == "jwt"
        and getattr(ctx, "user_id", "")
        and ctx.user_id == catalog_principal_user_id
    )


configured_seerr_discovery = configured_discovery
