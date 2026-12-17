import asyncio

import pytest

from controller import voice_jellyfin
from controller.media_router import MediaItem


@pytest.fixture(autouse=True)
def media_metadata(monkeypatch):
    async def details(self, path, params):
        return {"MediaSources": [{
            "Id": path.split("/")[2],
            "MediaStreams": [{"Type": "Video", "Codec": "hevc", "Width": 1280, "Height": 720}],
        }]}

    async def decoders():
        return {"hevc"}

    monkeypatch.setattr(voice_jellyfin.MediaRouter, "_jellyfin", details)
    monkeypatch.setattr(voice_jellyfin, "local_decoders", decoders)


def test_media_intent_uses_only_configured_virtual_display():
    assert voice_jellyfin.movie_title("Play The Secret Life of Bees on the virtual display.") == (
        "The Secret Life of Bees"
    )
    assert voice_jellyfin.movie_title("Play Dune on the lounge TV") is None


def test_duplicate_title_requires_year_before_playing(monkeypatch, tmp_path):
    first_id = "1" * 32
    second_id = "2" * 32
    played = []

    async def search(self, query, *, kind, limit, descriptions=False):
        assert query == "Dune" and kind == "movie"
        return [
            MediaItem(first_id, "Dune", 1984, "movie", "jellyfin"),
            MediaItem(second_id, "Dune", 2021, "movie", "jellyfin"),
        ]

    async def play(socket, stream, authorization):
        played.append((socket, stream, authorization))

    monkeypatch.setattr(voice_jellyfin.MediaRouter, "search_jellyfin", search)
    monkeypatch.setattr(voice_jellyfin, "play", play)
    socket = tmp_path / "mpv.sock"
    config = {"origin": "http://127.0.0.1:8096", "token": "test-token", "socket": socket}

    assert "more than one" in asyncio.run(voice_jellyfin.play_movie("Dune", **config))
    assert not played
    assert "Playing Dune" in asyncio.run(voice_jellyfin.play_movie("Dune 2021", **config))
    assert played == [(socket, f"http://127.0.0.1:8096/Videos/{second_id}/stream?Static=true&MediaSourceId={second_id}", 'MediaBrowser Client="Ozma", Device="Ozma Controller", DeviceId="ozma-controller", Version="1.0.0", Token="test-token"')]


def test_description_uses_provider_metadata_and_selected_movie(monkeypatch, tmp_path):
    first_id = "1" * 32
    second_id = "2" * 32

    async def search(self, query, *, kind, limit, descriptions=False):
        assert query == "the movie based on a radio play" and descriptions
        return [
            MediaItem(first_id, "The Signal", 2005, "movie", "jellyfin"),
            MediaItem(second_id, "Night Broadcast", 2021, "movie", "jellyfin", raw={"Overview": "Adapted from a radio play."}),
        ]

    async def choose(text, candidates, **kwargs):
        assert text == "the movie based on a radio play"
        assert candidates[second_id]["overview"] == "Adapted from a radio play."
        assert kwargs["origin"] == "http://127.0.0.1:18021/v1"
        return second_id

    async def play(socket, stream, authorization):
        assert f"/Videos/{second_id}/stream" in stream

    monkeypatch.setattr(voice_jellyfin.MediaRouter, "search_jellyfin", search)
    monkeypatch.setattr(voice_jellyfin, "choose_candidate", choose)
    monkeypatch.setattr(voice_jellyfin, "play", play)

    result = asyncio.run(voice_jellyfin.play_movie(
        "the movie based on a radio play", origin="http://127.0.0.1:8096", token="test-token",
        socket=tmp_path / "mpv.sock", inference_origin="http://127.0.0.1:18021/v1",
    ))
    assert result == "Playing Night Broadcast on the virtual display."
