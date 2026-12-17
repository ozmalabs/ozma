# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Validation helpers for externally advertised controller API origins."""

from urllib.parse import urlsplit


def parse_https_origin(value: str) -> str:
    """Return an HTTPS origin, rejecting paths, credentials, and URL suffixes."""
    text = value.strip()
    try:
        parsed = urlsplit(text)
        # Accessing .port also validates malformed or out-of-range port values.
        parsed.port
    except ValueError as error:
        raise ValueError("OZMA_API_PUBLIC_ORIGIN must be a valid HTTPS origin") from error
    if (
        parsed.scheme.lower() != "https"
        or not parsed.hostname
        or parsed.username is not None
        or parsed.password is not None
        or parsed.path not in ("", "/")
        or parsed.query
        or parsed.fragment
    ):
        raise ValueError(
            "OZMA_API_PUBLIC_ORIGIN must be an HTTPS origin without credentials, path, query, or fragment"
        )
    return text.rstrip("/")


def discovered_controller_origin(properties: dict[str, str], host: str, port: int) -> str:
    """Use an advertised TLS origin, or retain the legacy mDNS HTTP endpoint."""
    advertised = properties.get("api_origin", "").strip()
    if advertised:
        return parse_https_origin(advertised)
    return f"http://{host}:{port}"
