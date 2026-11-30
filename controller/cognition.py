# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Optional cognition / intent backends.

Ozma's routing intent is a structured declaration of what the user wants. This
module is the text -> intent boundary. It deliberately keeps cognition optional:
a deterministic rule parser is always available, and richer graph-native
cognition (Ocelot) can be registered as a provider by a plugin.

An intent is NOT a route. It is the input to media/target resolution and, once
the receiver is known, to the routing engine.
"""

from __future__ import annotations

import json
import logging
import re
from dataclasses import dataclass, field
from typing import Any, Optional

import httpx

log = logging.getLogger("ozma.cognition")

INTENT_MEDIA_PLAY = "media.play"
INTENT_MEDIA_SEARCH = "media.search"
INTENT_DEVICE_CONTROL = "device.control"
INTENT_UNKNOWN = "unknown"


@dataclass
class CognitionResult:
    """A structured interpretation of a user utterance."""

    intent: str
    slots: dict[str, Any] = field(default_factory=dict)
    confidence: float = 0.0
    provider: str = "unknown"
    reply: str | None = None
    raw: str | None = None

    def to_dict(self) -> dict[str, Any]:
        return {
            "intent": self.intent,
            "slots": self.slots,
            "confidence": round(float(self.confidence), 3),
            "provider": self.provider,
            "reply": self.reply,
        }


class CognitionProvider:
    """Base class for an optional intent-understanding backend."""

    name = "base"

    async def understand(
        self, text: str, context: dict[str, Any] | None = None
    ) -> CognitionResult:
        raise NotImplementedError

    async def health(self) -> dict[str, Any]:
        return {"name": self.name, "ok": True}


# ---------------------------------------------------------------------------
# Deterministic fallback
# ---------------------------------------------------------------------------

_PLAY_RE = re.compile(
    r"^(?:please\s+)?(?:can\s+you\s+)?"
    r"(?:play|watch|put\s+on|start)\s+"
    r"(?:the\s+)?(?:(movie|film|series|show|episode)\s+)?"
    r"(?P<query>.+?)"
    r"(?:\s+(?:on|in)\s+(?:the\s+)?(?P<target>.+?))?"
    r"[.!?]?$",
    re.IGNORECASE,
)
_NEXT_RE = re.compile(
    r"^(?:please\s+)?(?:play\s+|watch\s+|start\s+)?"
    r"(?:the\s+)?next\s+episode\s+of\s+"
    r"(?P<query>.+?)"
    r"(?:\s+(?:on|in)\s+(?:the\s+)?(?P<target>.+?))?"
    r"[.!?]?$",
    re.IGNORECASE,
)
_SEARCH_RE = re.compile(
    r"^(?:find|search|look\s+for|what(?:'s| is)\s+on)\s+(?P<query>.+)$",
    re.IGNORECASE,
)
_MUSIC_WORDS = ("spotify", "music", "song", "album", "playlist", "radio", "podcast")


class RuleCognition(CognitionProvider):
    """Cheap, deterministic baseline. Always available; no model required."""

    name = "rules"

    async def understand(
        self, text: str, context: dict[str, Any] | None = None
    ) -> CognitionResult:
        raw = " ".join(text.strip().split())
        slots: dict[str, Any] = {}
        intent = INTENT_UNKNOWN
        confidence = 0.0

        m = _NEXT_RE.match(raw) or _PLAY_RE.match(raw)
        if m:
            groups = m.groupdict()
            query = (groups.get("query") or "").strip(" .,!?:;-")
            target = (groups.get("target") or "").strip(" .,!?:;-")
            query = re.sub(
                r"^(?:the\s+)?next\s+episode\s+of\s+",
                "",
                query,
                flags=re.IGNORECASE,
            ).strip()
            query = re.sub(
                r"\s+(?:the\s+)?next\s+episode$", "", query, flags=re.IGNORECASE
            ).strip()
            if query:
                slots = {"query": query, "target": target or None}
                lowered = raw.casefold()
                if any(w in lowered for w in _MUSIC_WORDS):
                    slots["kind"] = "music"
                    slots["service"] = "spotify" if "spotify" in lowered else None
                elif any(w in lowered for w in ("episode", "season", "series", "show")):
                    slots["kind"] = "series"
                    slots["mode"] = "next"
                else:
                    slots["kind"] = "auto"
                intent = INTENT_MEDIA_PLAY
                confidence = 0.72
        else:
            sm = _SEARCH_RE.match(raw)
            if sm:
                query = sm.group("query").strip(" .,!?:;-")
                if query:
                    slots = {"query": query, "kind": "auto"}
                    intent = INTENT_MEDIA_SEARCH
                    confidence = 0.6

        if context:
            if context.get("room") and not slots.get("target"):
                slots["target"] = context["room"]
            if context.get("profile"):
                slots["profile"] = context["profile"]

        return CognitionResult(
            intent=intent,
            slots={k: v for k, v in slots.items() if v is not None},
            confidence=confidence,
            provider=self.name,
            raw=raw,
        )


# ---------------------------------------------------------------------------
# Ocelot (optional graph-native cognition backend)
# ---------------------------------------------------------------------------

_OCELOT_SYSTEM = """You are the intent parser for Ozma, a media and device router.
Return ONLY one JSON object. Do not use markdown fences. Do not add commentary.

Schema:
{
  "intent": "media.play" | "media.search" | "device.control" | "unknown",
  "confidence": 0.0..1.0,
  "slots": {
    "query": "title or device name",
    "kind": "movie" | "series" | "episode" | "music" | "auto",
    "target": "room or device phrase, or null",
    "room": "originating room, or null",
    "service": "jellyfin" | "kodi" | "spotify" | null,
    "mode": "play" | "resume" | "next" | "search"
  },
  "reply": null
}

Interpretation rules:
- "play Dune on the TV" -> intent media.play, query Dune, kind auto, target TV.
- "play next episode of Samurai Pizza Cats" -> media.play, query Samurai Pizza Cats, kind series, mode next.
- "play Samurai Pizza Cats" -> media.play, query Samurai Pizza Cats, kind auto.
- "play Spotify in the kitchen" -> media.play, query Spotify, kind music, service spotify, target kitchen.
- "find Dune" / "search for Dune" -> media.search.
- Unrelated requests -> unknown with low confidence.
Return confidence below 0.5 when unsure.
"""


class OcelotCognition(CognitionProvider):
    """Optional Ocelot graph-native cognition via its OpenAI-compatible API.

    Ocelot is stateful; callers may pass ``session_id`` in context. The provider
    keeps the prompt contract strict and falls back to RuleCognition at the
    router level if Ocelot is unavailable or returns non-JSON.
    """

    name = "ocelot"

    def __init__(
        self,
        base_url: str = "http://127.0.0.1:8790/v1",
        token: str = "",
        model: str = "ocelot",
        timeout: float = 20.0,
    ) -> None:
        self.base_url = base_url.rstrip("/")
        self.token = token
        self.model = model
        self.timeout = timeout

    @property
    def enabled(self) -> bool:
        return bool(self.token)

    async def health(self) -> dict[str, Any]:
        if not self.enabled:
            return {"name": self.name, "ok": False, "error": "OZMA_OCELOT_TOKEN not set"}
        url = self.base_url.removesuffix("/v1") + "/health"
        try:
            async with httpx.AsyncClient(timeout=4.0) as client:
                r = await client.get(url)
            return {
                "name": self.name,
                "ok": r.status_code < 400,
                "status": r.status_code,
                "url": self.base_url,
            }
        except httpx.HTTPError as exc:
            return {"name": self.name, "ok": False, "error": str(exc), "url": self.base_url}

    async def understand(
        self, text: str, context: dict[str, Any] | None = None
    ) -> CognitionResult:
        if not self.enabled:
            raise RuntimeError("Ocelot token is not configured")

        context = context or {}
        user_text = text
        if context.get("room"):
            user_text += f"\n[originating room: {context['room']}]"
        if context.get("profile"):
            user_text += f"\n[profile: {context['profile']}]"

        payload = {
            "model": self.model,
            "messages": [
                {"role": "system", "content": _OCELOT_SYSTEM},
                {"role": "user", "content": user_text},
            ],
            "stream": False,
        }
        headers = {
            "Authorization": f"Bearer {self.token}",
            "Content-Type": "application/json",
        }
        if context.get("session_id"):
            headers["Ocelot-Session-ID"] = str(context["session_id"])

        async with httpx.AsyncClient(timeout=self.timeout) as client:
            r = await client.post(
                f"{self.base_url}/chat/completions", json=payload, headers=headers
            )
        if r.status_code >= 400:
            raise RuntimeError(f"Ocelot HTTP {r.status_code}: {r.text[:300]}")
        data = r.json()
        try:
            content = data["choices"][0]["message"]["content"]
        except (KeyError, IndexError, TypeError) as exc:
            raise RuntimeError("Ocelot returned no message content") from exc

        parsed = _parse_json_object(content)
        if parsed is None:
            raise RuntimeError("Ocelot returned non-JSON intent")

        intent = str(parsed.get("intent") or INTENT_UNKNOWN)
        slots = parsed.get("slots") or {}
        if not isinstance(slots, dict):
            slots = {}
        confidence = float(parsed.get("confidence") or 0.0)
        return CognitionResult(
            intent=intent,
            slots=slots,
            confidence=max(0.0, min(1.0, confidence)),
            provider=self.name,
            reply=parsed.get("reply"),
            raw=content,
        )


def _parse_json_object(text: str) -> dict[str, Any] | None:
    text = text.strip()
    if text.startswith("```"):
        text = re.sub(r"^```(?:json)?\s*", "", text)
        text = re.sub(r"\s*```$", "", text)
    try:
        value = json.loads(text)
        return value if isinstance(value, dict) else None
    except json.JSONDecodeError:
        pass
    # Tolerate a model that adds a sentence around the object.
    start, end = text.find("{"), text.rfind("}")
    if start >= 0 and end > start:
        try:
            value = json.loads(text[start : end + 1])
            return value if isinstance(value, dict) else None
        except json.JSONDecodeError:
            return None
    return None


class CognitionRouter:
    """Try optional providers in order, then deterministic rules."""

    def __init__(
        self,
        providers: list[CognitionProvider] | None = None,
        fallback: CognitionProvider | None = None,
        min_confidence: float = 0.5,
    ) -> None:
        self.providers = providers or []
        self.fallback = fallback or RuleCognition()
        self.min_confidence = min_confidence

    async def understand(
        self, text: str, context: dict[str, Any] | None = None
    ) -> CognitionResult:
        errors: list[str] = []
        for provider in self.providers:
            try:
                result = await provider.understand(text, context)
            except Exception as exc:  # optional backend: never break the request
                errors.append(f"{provider.name}: {exc}")
                log.warning("Cognition provider %s failed: %s", provider.name, exc)
                continue
            if result.intent != INTENT_UNKNOWN and result.confidence >= self.min_confidence:
                return result

        result = await self.fallback.understand(text, context)
        if errors:
            result.slots.setdefault("cognition_errors", errors)
        return result

    async def health(self) -> list[dict[str, Any]]:
        out = []
        for provider in [*self.providers, self.fallback]:
            try:
                out.append(await provider.health())
            except Exception as exc:
                out.append({"name": provider.name, "ok": False, "error": str(exc)})
        return out
