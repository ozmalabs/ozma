# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Jellyfin/Kodi media router plugin.

Environment:
  OZMA_KODI_URL, OZMA_KODI_USER, OZMA_KODI_PASSWORD
  OZMA_JELLYFIN_URL, OZMA_JELLYFIN_API_KEY, OZMA_JELLYFIN_USER_ID
  OZMA_HA_URL, OZMA_HA_TOKEN, OZMA_TV_ENTITY
"""

import logging
import os

from media_router import MediaRouter, MediaRouterConfig

log = logging.getLogger("ozma.plugins.media-router")


def register(ozma):
    cfg = getattr(ozma, "config", None)
    enabled_by_env = os.environ.get("OZMA_MEDIA_ROUTER", "1").strip().lower() not in {
        "0", "false", "no", "off",
    }
    if not getattr(cfg, "media_router_enabled", enabled_by_env):
        log.info("Media router disabled by OZMA_MEDIA_ROUTER")
        return

    if cfg is None:
        router_cfg = MediaRouterConfig.from_env()
    else:
        router_cfg = MediaRouterConfig(
            kodi_url=getattr(cfg, "kodi_url", ""),
            kodi_user=getattr(cfg, "kodi_user", ""),
            kodi_password=getattr(cfg, "kodi_password", ""),
            kodi_timeout=float(getattr(cfg, "kodi_timeout", 10.0)),
            jellyfin_url=getattr(cfg, "jellyfin_url", ""),
            jellyfin_api_key=getattr(cfg, "jellyfin_api_key", ""),
            jellyfin_user_id=getattr(cfg, "jellyfin_user_id", ""),
            ha_url=getattr(cfg, "ha_url", "http://127.0.0.1:8123"),
            ha_token=getattr(cfg, "ha_token", ""),
            tv_entity=getattr(cfg, "tv_entity", "media_player.lounge_tv"),
            default_target=getattr(cfg, "media_target_default", "lounge"),
        )
    if not router_cfg.enabled:
        log.info("No Kodi/Jellyfin media configuration; media router disabled")
        return

    ozma.register_media_router(MediaRouter(router_cfg))
    log.info(
        "Media router registered (kodi=%s jellyfin=%s)",
        router_cfg.kodi_enabled,
        router_cfg.jellyfin_enabled,
    )
