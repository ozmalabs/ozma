from types import SimpleNamespace

import httpx
import pytest

from controller import voice_seerr, voice_terminal
from controller.voice_jellyfin import movie_available
from controller.workflow_effects import Watch


@pytest.mark.asyncio
async def test_radarr_queue_eta_belongs_to_the_requested_movie(monkeypatch):
    client = httpx.AsyncClient

    def queue(request):
        assert request.url.path == "/api/v3/queue"
        return httpx.Response(200, json={"records": [
            {"movie": {"tmdbId": 10}, "status": "downloading", "timeleft": "00:01:00"},
            {"movie": {"tmdbId": 20}, "status": "downloading", "timeleft": "00:08:00"},
        ]})

    monkeypatch.setattr(httpx, "AsyncClient", lambda **kwargs: client(transport=httpx.MockTransport(queue), **kwargs))
    status = await voice_seerr.download_status("http://127.0.0.1:7878", "test", 20)
    assert status == ("eta:10", "Radarr estimates the download will finish in about 10 minutes, plus time for Jellyfin to add it.")
    assert await voice_seerr.download_status("http://127.0.0.1:7878", "test", 30) is None


@pytest.mark.asyncio
async def test_seerr_encodes_search_and_rechecks_before_post(monkeypatch):
    seerr = voice_seerr.Seerr("http://127.0.0.1:5055", "test-key", 2)
    calls = []

    async def call(method, path, **kwargs):
        calls.append((method, path, kwargs))
        if path.startswith("/search?"):
            return {"results": [{"mediaType": "movie", "title": "Local Hero", "id": 1, "releaseDate": "1983-02-17"}]}
        return {}

    monkeypatch.setattr(seerr, "call", call)
    movie, = await seerr.find("Local Hero (1983)")
    await seerr.request(movie)
    assert calls == [
        ("GET", "/search?query=Local%20Hero", {}), ("GET", "/movie/1", {}),
        ("POST", "/request", {"json": {"mediaType": "movie", "mediaId": 1, "userId": 2, "is4k": False}}),
    ]


@pytest.mark.asyncio
async def test_watcher_waits_for_jellyfin_tmdb_id():
    class Router:
        checks = 0

        async def search_jellyfin(self, *args, **kwargs):
            self.checks += 1
            return [SimpleNamespace(raw={"ProviderIds": {"Tmdb": str(self.checks)}})]

    router = Router()
    async def check():
        return await movie_available(router, "Local Hero", 2)

    assert await Watch(check, interval=0, timeout=1).wait()
    assert router.checks == 2


@pytest.mark.asyncio
@pytest.mark.parametrize("autoplay, answers, expected", [
    (False, [False], ["confirm"]),
    (False, [True, False], ["confirm", "request", "notify", "watch", "confirm"]),
    (False, [True, True], ["confirm", "request", "notify", "watch", "confirm", "play"]),
    (True, [True], ["confirm", "request", "notify", "watch", "notify", "play"]),
])
async def test_missing_movie_requires_confirmation_then_offers_playback(monkeypatch, tmp_path, autoplay, answers, expected):
    events = []
    movie = voice_seerr.Movie(2, "Local Hero", "1983")
    answers = iter(answers)

    class Seerr:
        def __init__(self, *args):
            pass

        async def find(self, title):
            return [movie]

        async def status(self, selected):
            return None, False

        async def request(self, selected):
            assert selected == movie
            events.append("request")
            return "Requested"

    class Interaction:
        async def confirm(self, prompt):
            assert movie.label in prompt
            events.append("confirm")
            return next(answers)

        async def notify(self, message):
            events.append("notify")

    async def available(router, title, tmdb_id):
        assert (title, tmdb_id) == (movie.title, movie.id)
        events.append("watch")
        return True

    async def play(title, **kwargs):
        assert kwargs["tmdb_id"] == movie.id
        events.append("play")
        return "Playing"

    monkeypatch.setattr(voice_terminal, "Seerr", Seerr)
    monkeypatch.setattr(voice_terminal, "movie_available", available)
    monkeypatch.setattr(voice_terminal, "play_movie", play)
    config = voice_terminal.VoiceConfig(
        nemo_origin="http://127.0.0.1:18030",
        jellyfin={"origin": "http://127.0.0.1:8096", "display_socket": tmp_path / "mpv.sock"},
        seerr={"origin": "http://127.0.0.1:5055", "user_id": 2},
    )
    await voice_terminal.request_movie(config, movie.title, "test-key", autoplay, Interaction())
    assert events == expected


@pytest.mark.asyncio
async def test_foreground_decision_resumes_without_reacquisition(monkeypatch, tmp_path):
    from unittest.mock import AsyncMock

    movie = voice_seerr.Movie(2, 'Local Hero', '1983')
    seerr = AsyncMock()
    seerr.find.return_value = [movie]
    seerr.status.return_value = None, False
    seerr.request.return_value = 'Requested'
    available = AsyncMock(return_value=True)
    play = AsyncMock(return_value='Playing')
    monkeypatch.setattr(voice_terminal, 'Seerr', lambda *args: seerr)
    monkeypatch.setattr(voice_terminal, 'movie_available', available)
    monkeypatch.setattr(voice_terminal, 'play_movie', play)
    config = voice_terminal.VoiceConfig(
        nemo_origin='http://127.0.0.1:18030', pending_movies=tmp_path / 'pending.db',
        jellyfin={'origin': 'http://127.0.0.1:8096', 'display_socket': tmp_path / 'mpv.sock'},
        seerr={'origin': 'http://127.0.0.1:5055', 'user_id': 2},
    )
    interaction = AsyncMock()
    interaction.confirm.side_effect = [True, OSError('interrupted prompt')]
    with pytest.raises(OSError):
        await voice_terminal.request_movie(config, movie.title, 'test-key', False, interaction)
    interaction.confirm.side_effect = [True]
    await voice_terminal.resume_movie_watches(config, 'test-key', interaction)
    await voice_terminal.resume_movie_watches(config, 'test-key', interaction)
    seerr.request.assert_awaited_once()
    available.assert_awaited_once()
    play.assert_awaited_once()
