"""Explicitly configured access to the durable local movie-watch store."""

from __future__ import annotations

import os
from pathlib import Path
import stat
from typing import Mapping


def configured_runtime(
    env: Mapping[str, str] | None = None,
) -> tuple[object, str] | None:
    """Load the voice watch config bound to one named Ozma user."""
    values = os.environ if env is None else env
    config_value = values.get("OZMA_VOICE_CONFIG_PATH", "").strip()
    principal_user_id = values.get("OZMA_MOVIE_WATCH_PRINCIPAL_USER_ID", "").strip()
    if not config_value and not principal_user_id:
        return None
    if not config_value or not principal_user_id:
        raise ValueError("Movie watch API requires an explicit config and named user mapping.")

    path = Path(config_value).expanduser()
    if not path.is_absolute():
        raise ValueError("Voice config path must be absolute.")
    try:
        fd = os.open(path, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0))
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_mode & 0o077:
            raise ValueError("Voice config must be a private regular file.")
        with os.fdopen(fd, "rb") as source:
            fd = -1
            content = source.read(2 * 1024 * 1024 + 1)
        if len(content) > 2 * 1024 * 1024:
            raise ValueError("Voice config exceeds the maximum size.")
    except OSError as exc:
        raise ValueError("Voice config is unavailable.") from exc
    finally:
        if "fd" in locals() and fd >= 0:
            os.close(fd)

    if __package__:
        from .voice_terminal import VoiceConfig, pending_for
    else:
        from controller.voice_terminal import VoiceConfig, pending_for
    try:
        config = VoiceConfig.model_validate_json(content)
    except Exception as exc:
        raise ValueError("Voice config is invalid.") from exc
    if pending_for(config) is None:
        raise ValueError("Voice config must bind a movie-watch store, Seerr, and Jellyfin.")
    return config, principal_user_id
