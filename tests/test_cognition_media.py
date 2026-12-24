"""Unit tests for the optional cognition/media router plugins.

No network, no Home Assistant, no Kodi: these exercise the intent contract and
content-selection rules that voice and automation callers depend on.
"""

import asyncio

import pytest

from cognition import (
    CognitionProvider,
    CognitionResult,
    CognitionRouter,
    RuleCognition,
    _parse_json_object,
)
from media_router import MediaItem, MediaRouter, MediaRouterConfig


def test_rule_cognition_movie_target():
    result = asyncio.run(RuleCognition().understand("Play Dune on the TV"))
    assert result.intent == "media.play"
    assert result.slots["query"] == "Dune"
    assert result.slots["target"] == "TV"
    assert result.slots["kind"] == "auto"


def test_rule_cognition_next_episode():
    result = asyncio.run(
        RuleCognition().understand("play next episode of Samurai Pizza Cats")
    )
    assert result.intent == "media.play"
    assert result.slots == {
        "query": "Samurai Pizza Cats",
        "kind": "series",
        "mode": "next",
    }


def test_rule_cognition_music_is_marked_for_music_assistant():
    result = asyncio.run(RuleCognition().understand("play Spotify in the kitchen"))
    assert result.intent == "media.play"
    assert result.slots["kind"] == "music"
    assert result.slots["service"] == "spotify"


def test_parse_json_object_tolerates_fences_and_prose():
    assert _parse_json_object('```json\n{"intent":"media.play","confidence":0.9}\n```')
    assert _parse_json_object('Sure: {"intent":"media.search","slots":{"query":"Dune"}}')
    assert _parse_json_object("not json") is None


def test_router_falls_back_when_provider_fails():
    class Broken(CognitionProvider):
        name = "broken"

        async def understand(self, text, context=None):
            raise RuntimeError("down")

    router = CognitionRouter([Broken()])
    result = asyncio.run(router.understand("play Dune"))
    assert result.provider == "rules"
    assert result.intent == "media.play"
    assert "cognition_errors" in result.slots


def test_media_pick_requires_unique_match_across_sources_and_rejects_unrelated_movies():
    router = MediaRouter(MediaRouterConfig())
    items = [
        MediaItem("jelly", "Dune: Part Two", 2024, "movie", "jellyfin"),
        MediaItem("kodi", "Dune: Part Two", 2024, "movie", "kodi"),
        MediaItem("other", "The Wolverine", 2013, "movie", "jellyfin"),
    ]
    assert router._pick("Dune Part Two", items, "movie") is None
    assert router._pick("Dune Part Two", items[::-1], "movie") is None
    for match in items[:2]:
        assert router._pick("Dune Part Two", [match, items[2]], "movie") is match
    assert router._pick("Samurai Pizza Cats", items, "movie") is None


def test_next_episode_prefers_resume_then_first_unwatched():
    router = MediaRouter(MediaRouterConfig())
    episodes = [
        MediaItem("1", "One", 2020, "episode", "kodi", playcount=1, season=1, episode=1),
        MediaItem("2", "Two", 2020, "episode", "kodi", playcount=0, season=1, episode=2),
        MediaItem("3", "Three", 2020, "episode", "kodi", playcount=0, season=1, episode=3),
    ]
    chosen, restart = router._next_episode(episodes)
    assert chosen.id == "2"
    assert restart is False
    episodes[1].resume_position = 120
    chosen, restart = router._next_episode(episodes)
    assert chosen.id == "2"
    assert restart is False
