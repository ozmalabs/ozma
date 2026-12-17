"""Build safe MediaBrowser authorization headers for Jellyfin APIs."""

from __future__ import annotations


def jellyfin_authorization_header(token: str | None = None) -> str:
    """Return Jellyfin's complete client authorization scheme."""
    header = (
        'MediaBrowser Client="Ozma", Device="Ozma Controller", '
        'DeviceId="ozma-controller", Version="1.0.0"'
    )
    if token is None:
        return header
    if not isinstance(token, str) or not token or "\r" in token or "\n" in token:
        raise ValueError("Jellyfin authorization token is invalid.")
    quoted_token = token.replace("\\", "\\\\").replace('"', '\\"')
    return f'{header}, Token="{quoted_token}"'
