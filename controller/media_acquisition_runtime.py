# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Explicit optional binding from voice acquisition to the durable media index."""

from __future__ import annotations

import os
from pathlib import Path
from typing import Mapping

if __package__:
    from .media_index import MediaIndex
else:
    from media_index import MediaIndex


def configured_runtime(
    env: Mapping[str, str] | None = None,
) -> tuple[MediaIndex, str] | None:
    """Return a per-user acquisition projection only with an explicit binding."""
    values = os.environ if env is None else env
    path_value = values.get("OZMA_MEDIA_INDEX_PATH", "").strip()
    user_id = values.get("OZMA_MOVIE_WATCH_PRINCIPAL_USER_ID", "").strip()
    if not path_value and not user_id:
        return None
    if not path_value or not user_id:
        raise ValueError("Acquisition projection requires the media index and named movie-watch user mapping.")
    path = Path(path_value).expanduser()
    if not path.is_absolute():
        raise ValueError("OZMA_MEDIA_INDEX_PATH must be absolute.")
    if len(user_id) > 256:
        raise ValueError("Movie-watch principal user ID is invalid.")
    return MediaIndex(path), f"user:{user_id}"
