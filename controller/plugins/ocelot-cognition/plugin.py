# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Ocelot cognition plugin.

This plugin is intentionally optional. Enable it by setting
OZMA_OCELOT_TOKEN (and optionally OZMA_OCELOT_URL). The deterministic rule
parser remains the fallback; Ocelot is a richer understanding seed, not a hard
dependency.
"""

import logging

from cognition import OcelotCognition

log = logging.getLogger("ozma.plugins.ocelot-cognition")


def register(ozma):
    cfg = getattr(ozma, "config", None)
    if cfg is None:
        log.warning("No controller config available; Ocelot disabled")
        return
    mode = getattr(cfg, "cognition_backend", "auto").lower()
    if mode == "rules":
        log.info("OZMA_COGNITION=rules; Ocelot cognition disabled")
        return
    if not getattr(cfg, "ocelot_token", ""):
        log.info("OZMA_OCELOT_TOKEN not set; Ocelot cognition disabled")
        return

    provider = OcelotCognition(
        base_url=getattr(cfg, "ocelot_url", "http://127.0.0.1:8790/v1"),
        token=cfg.ocelot_token,
        model=getattr(cfg, "ocelot_model", "ocelot"),
        timeout=float(getattr(cfg, "ocelot_timeout", 20.0)),
    )
    ozma.register_cognition_provider(provider)
    log.info("Ocelot cognition registered at %s", provider.base_url)
