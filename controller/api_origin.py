# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Validation helpers for externally advertised controller API origins."""

from ipaddress import ip_address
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


def discovered_controller_origin(properties: dict[str, str], host: str, port: int | str) -> str:
    """Use an advertised TLS origin, or retain the legacy mDNS HTTP endpoint."""
    if isinstance(port, bool) or not isinstance(port, (int, str)):
        raise ValueError("Discovered controller API port must be an integer")
    if isinstance(port, str) and (not port or not port.isascii() or not port.isdecimal()):
        raise ValueError("Discovered controller API port must be an integer")
    try:
        api_port = int(port)
    except ValueError as error:
        raise ValueError("Discovered controller API port must be an integer") from error
    if not 1 <= api_port <= 65535:
        raise ValueError("Discovered controller API port must be between 1 and 65535")

    advertised = properties.get("api_origin", "").strip()
    if advertised:
        return parse_https_origin(advertised)
    try:
        address = ip_address(host)
    except ValueError:
        authority = host
    else:
        authority = f"[{address.compressed}]" if address.version == 6 else address.compressed
    return f"http://{authority}:{api_port}"
