from types import SimpleNamespace
import asyncio
import json
import sys

import httpx
import pytest

from controller import voice_seerr, voice_terminal
from controller.voice_catalog import Catalog
from controller.voice_jellyfin import movie_available
from controller.workflow_effects import Watch


@pytest.mark.asyncio
async def test_seerr_watch_uses_exact_configured_jellyfin_catalogue_and_preserves_launch(monkeypatch):
    from controller import voice_catalog

    calls = []

    async def catalogue_call(_catalog, operation, payload):
        calls.append((operation, payload))
        if operation == "search":
            return {"offers": [{
                "subject": "tmdb:45745", "title": "Sintel", "destination": "virtual-display",
                "reference": "opaque", "entitlement": "included",
            }]}
        return {"status": "launched", "subject": "tmdb:45745", "destination": "virtual-display"}

    monkeypatch.setattr(voice_catalog, "_call", catalogue_call)
    config = voice_terminal.VoiceConfig(
        nemo_origin="http://127.0.0.1:18030",
        catalogs=[Catalog(provider="Jellyfin", endpoint="https://catalog.example", destinations=["virtual-display"])],
    )
    result = await voice_terminal._play_seerr_catalog_offer(
        voice_terminal.PendingMovie(45745, "Sintel", "2010", 9999999999, 0), config,
    )

    assert result is not None
    assert result.status == voice_terminal.Status.LAUNCHED
    assert "playback has not been verified" in result.message
    assert [operation for operation, _payload in calls] == ["search", "play"]


@pytest.mark.asyncio
async def test_seerr_watch_rejects_catalogue_offer_for_different_tmdb_work(monkeypatch):
    from controller import voice_catalog

    async def catalogue_call(_catalog, operation, _payload):
        assert operation == "search"
        return {"offers": [{
            "subject": "tmdb:999", "title": "Sintel", "destination": "virtual-display",
            "reference": "wrong-edition", "entitlement": "included",
        }]}

    monkeypatch.setattr(voice_catalog, "_call", catalogue_call)
    config = voice_terminal.VoiceConfig(
        nemo_origin="http://127.0.0.1:18030",
        catalogs=[Catalog(provider="jellyfin", endpoint="https://catalog.example", destinations=["virtual-display"])],
    )
    result = await voice_terminal._play_seerr_catalog_offer(
        voice_terminal.PendingMovie(45745, "Sintel", "2010", 9999999999, 0), config,
    )
    assert result is not None
    assert result.status == voice_terminal.Status.NOT_FOUND


@pytest.mark.asyncio
async def test_radarr_queue_eta_belongs_to_the_requested_movie(monkeypatch):
    client = httpx.AsyncClient
    queue_data = {"value": {"records": [
        {"movie": {"tmdbId": 10}, "status": "downloading", "timeleft": "00:01:00"},
        {"movie": {"tmdbId": 20}, "status": "downloading", "timeleft": "00:08:00"},
    ]}}

    def handler(request):
        assert request.url.path == "/api/v3/queue"
        return httpx.Response(200, json=queue_data["value"])

    monkeypatch.setattr(
        httpx, "AsyncClient",
        lambda **kwargs: client(transport=httpx.MockTransport(handler), **kwargs),
    )
    status = await voice_seerr.download_status("http://127.0.0.1:7878", "test", 20)
    assert status == ("eta:10", "Radarr estimates the download will finish in about 10 minutes, plus time for Jellyfin to add it.")
    queue_data["value"] = {"records": []}
    absent = await voice_seerr.download_status("http://127.0.0.1:7878", "test", 30)
    assert absent is not None and absent[0] == "not_found"
    queue_data["value"] = {"records": [{}] * 100, "totalRecords": 120}
    partial = await voice_seerr.download_status("http://127.0.0.1:7878", "test", 30)
    assert partial is not None and partial[0] == "incomplete"


@pytest.mark.asyncio
async def test_radarr_queue_searches_later_pages_for_matching_movie(monkeypatch):
    client = httpx.AsyncClient
    pages = {
        1: {"records": [{}] * 100, "totalRecords": 120},
        2: {"records": [
            {"movie": {"tmdbId": 20}, "status": "downloading", "timeleft": "00:08:00"},
        ], "totalRecords": 120},
    }
    requested_pages = []

    def handler(request):
        page = int(request.url.params["page"])
        assert request.url.params["pageSize"] == str(voice_seerr.RADARR_QUEUE_PAGE_SIZE)
        requested_pages.append(page)
        return httpx.Response(200, json=pages[page])

    monkeypatch.setattr(
        httpx, "AsyncClient",
        lambda **kwargs: client(transport=httpx.MockTransport(handler), **kwargs),
    )
    status = await voice_seerr.download_status("http://127.0.0.1:7878", "test", 20)
    assert status is not None and status[0] == "eta:10"
    assert requested_pages == [1, 2]


@pytest.mark.asyncio
async def test_radarr_queue_caps_pages_and_preserves_unknown_absence(monkeypatch):
    client = httpx.AsyncClient
    requested_pages = []

    def handler(request):
        requested_pages.append(int(request.url.params["page"]))
        return httpx.Response(200, json={"records": [{}] * 100, "totalRecords": 1000})

    monkeypatch.setattr(
        httpx, "AsyncClient",
        lambda **kwargs: client(transport=httpx.MockTransport(handler), **kwargs),
    )
    status = await voice_seerr.download_status("http://127.0.0.1:7878", "test", 20)
    assert status is not None and status[0] == "incomplete"
    assert requested_pages == list(range(1, voice_seerr.RADARR_QUEUE_MAX_PAGES + 1))


@pytest.mark.asyncio
async def test_radarr_queue_total_change_keeps_absence_unknown(monkeypatch):
    client = httpx.AsyncClient
    requested_pages = []

    def handler(request):
        page = int(request.url.params["page"])
        requested_pages.append(page)
        total = 200 if page == 1 else 250
        return httpx.Response(200, json={"records": [{}] * 100, "totalRecords": total})

    monkeypatch.setattr(
        httpx, "AsyncClient",
        lambda **kwargs: client(transport=httpx.MockTransport(handler), **kwargs),
    )
    status = await voice_seerr.download_status("http://127.0.0.1:7878", "test", 20)
    assert status is not None and status[0] == "incomplete"
    assert requested_pages == [1, 2]


@pytest.mark.asyncio
async def test_seerr_encodes_search_and_rechecks_before_post(monkeypatch):
    seerr = voice_seerr.Seerr(
        "http://127.0.0.1:5055", "test-key", 2,
        request_server_id=0, request_profile_id=3,
        request_root_folder="/media/ozma-qualification",
    )
    calls = []

    async def call(method, path, **kwargs):
        calls.append((method, path, kwargs))
        if path.startswith("/search?"):
            return {"results": [{"mediaType": "movie", "title": "Local Hero", "id": 1, "releaseDate": "1983-02-17"}]}
        if method == "POST":
            return {"id": 44}
        return {}

    monkeypatch.setattr(seerr, "call", call)
    movie, = await seerr.find("Local Hero (1983)")
    await seerr.request(movie)
    assert seerr.last_request_id == "44"
    assert calls == [
        ("GET", "/search?query=Local%20Hero", {}), ("GET", "/movie/1", {}),
        ("POST", "/request", {"json": {
            "mediaType": "movie", "mediaId": 1, "userId": 2, "is4k": False,
            "serverId": 0, "profileId": 3, "rootFolder": "/media/ozma-qualification",
        }}),
    ]


def test_seerr_request_target_requires_a_complete_safe_binding():
    with pytest.raises(voice_seerr.SeerrError, match="bind a server, profile, and safe absolute"):
        voice_seerr.Seerr(
            "http://127.0.0.1:5055", "test-key", 2,
            request_server_id=0, request_profile_id=3,
        )
    with pytest.raises(voice_seerr.SeerrError, match="safe absolute"):
        voice_seerr.Seerr(
            "http://127.0.0.1:5055", "test-key", 2,
            request_server_id=0, request_profile_id=3,
            request_root_folder="/media/../movies",
        )


@pytest.mark.asyncio
async def test_seerr_distinguishes_definite_rejection_from_ambiguous_post(monkeypatch):
    def response(status):
        def handler(request):
            assert request.method == "POST"
            return httpx.Response(status, json={"message": "provider detail must not escape"}, request=request)
        return handler

    original = httpx.AsyncClient
    monkeypatch.setattr(httpx, "AsyncClient", lambda **kwargs: original(
        transport=httpx.MockTransport(response(422)), **kwargs,
    ))
    seerr = voice_seerr.Seerr("http://127.0.0.1:5055", "test-key", 2)
    with pytest.raises(voice_seerr.SeerrRequestRejected, match="HTTP 422"):
        await seerr.call("POST", "/request", json={})

    monkeypatch.setattr(httpx, "AsyncClient", lambda **kwargs: original(
        transport=httpx.MockTransport(response(503)), **kwargs,
    ))
    with pytest.raises(voice_seerr.SeerrError, match="Check Seerr before retrying") as error:
        await seerr.call("POST", "/request", json={})
    assert not isinstance(error.value, voice_seerr.SeerrRequestRejected)


@pytest.mark.asyncio
async def test_seerr_reconciles_an_accepted_lost_reply_without_resubmitting(monkeypatch):
    seerr = voice_seerr.Seerr("http://127.0.0.1:5055", "test-key", 2)
    movie = voice_seerr.Movie(27, "Local Hero", "1983")
    calls = []
    states = iter((
        {"mediaInfo": {"status": 1, "requests": []}},
        {"mediaInfo": {"status": 1, "requests": [{
            "id": 61, "is4k": False, "status": 1, "requestedBy": {"id": 2},
        }]}},
    ))

    def response(request):
        calls.append((request.method, request.url.path))
        assert request.headers["x-api-key"] == "test-key"
        if request.method == "GET":
            return httpx.Response(200, json=next(states), request=request)
        assert request.method == "POST" and request.url.path == "/api/v1/request"
        assert json.loads(request.content) == {
            "mediaType": "movie", "mediaId": movie.id, "userId": 2, "is4k": False,
        }
        return httpx.Response(503, json={"error": "reply lost"}, request=request)

    original = httpx.AsyncClient
    monkeypatch.setattr(httpx, "AsyncClient", lambda **kwargs: original(
        transport=httpx.MockTransport(response), **kwargs,
    ))

    result = await seerr.request(movie)

    assert result == "Seerr now reports this movie as requested or available. I won't submit it again."
    assert seerr.last_request_id == "61"
    assert calls == [
        ("GET", "/api/v1/movie/27"), ("POST", "/api/v1/request"),
        ("GET", "/api/v1/movie/27"),
    ]


@pytest.mark.asyncio
async def test_seerr_keeps_a_lost_reply_unknown_when_status_readback_is_negative(monkeypatch):
    seerr = voice_seerr.Seerr("http://127.0.0.1:5055", "test-key", 2)
    movie = voice_seerr.Movie(28, "Local Hero", "1983")
    calls = []

    async def call(method, path, **_kwargs):
        calls.append((method, path))
        if method == "POST":
            raise voice_seerr.SeerrError("request reply was lost")
        return {"mediaInfo": {"status": 1, "requests": []}}

    monkeypatch.setattr(seerr, "call", call)

    with pytest.raises(voice_seerr.SeerrError, match="request reply was lost"):
        await seerr.request(movie)

    assert calls == [("GET", "/movie/28"), ("POST", "/request"), ("GET", "/movie/28")]


@pytest.mark.asyncio
async def test_seerr_treats_canceled_status_four_as_inactive(monkeypatch):
    seerr = voice_seerr.Seerr("http://127.0.0.1:5055", "test-key", 2)
    movie = voice_seerr.Movie(28, "Local Hero", "1983")

    async def call(_method, _path, **_kwargs):
        return {"mediaInfo": {"status": 1, "requests": [{
            "id": 62, "is4k": False, "status": 4, "requestedBy": {"id": 2},
        }]}}

    monkeypatch.setattr(seerr, "call", call)
    assert await seerr.status(movie) == (1, False)
    assert seerr.last_request_id is None


@pytest.mark.parametrize("malformed", [
    {"mediaInfo": {"status": 1, "requests": "malformed"}},
    {"mediaInfo": {"status": 6, "requests": []}},
    {"mediaInfo": {"status": 1, "requests": [{"is4k": False, "status": 5}]}},
])
@pytest.mark.asyncio
async def test_seerr_malformed_readback_after_lost_reply_stays_unknown_without_retry(monkeypatch, malformed):
    seerr = voice_seerr.Seerr("http://127.0.0.1:5055", "test-key", 2)
    movie = voice_seerr.Movie(29, "Local Hero", "1983")
    calls = []
    readbacks = iter((
        {"mediaInfo": {"status": 1, "requests": []}},
        malformed,
    ))

    async def call(method, path, **_kwargs):
        calls.append((method, path))
        if method == "POST":
            raise voice_seerr.SeerrError("request reply was lost")
        return next(readbacks)

    monkeypatch.setattr(seerr, "call", call)

    with pytest.raises(voice_seerr.SeerrError, match="request reply was lost"):
        await seerr.request(movie)

    assert calls == [("GET", "/movie/29"), ("POST", "/request"), ("GET", "/movie/29")]


@pytest.mark.asyncio
async def test_rejected_seerr_request_closes_the_saved_watch(monkeypatch, tmp_path):
    movie = voice_seerr.Movie(22, "Local Hero", "1983")
    constructed = []

    class Seerr:
        def __init__(self, *args, **kwargs):
            constructed.append(kwargs)

        async def find(self, _title):
            return [movie]

        async def status(self, _movie):
            return None, False

        async def request(self, _movie):
            raise voice_seerr.SeerrRequestRejected("Seerr rejected the request (HTTP 422); it was not accepted.")

    monkeypatch.setattr(voice_terminal, "Seerr", Seerr)
    monkeypatch.setenv("OZMA_MEDIA_INDEX_PATH", str(tmp_path / "media.sqlite"))
    monkeypatch.setenv("OZMA_MOVIE_WATCH_PRINCIPAL_USER_ID", "alice")
    monkeypatch.setenv("OZMA_SEERR_REQUEST_SERVER_ID", "0")
    monkeypatch.setenv("OZMA_SEERR_REQUEST_PROFILE_ID", "3")
    monkeypatch.setenv("OZMA_SEERR_REQUEST_ROOT_FOLDER", "/media/ozma-qualification")
    config = voice_terminal.VoiceConfig(
        nemo_origin="http://127.0.0.1:18030", pending_movies=tmp_path / "pending.db",
        jellyfin={"origin": "http://127.0.0.1:8096", "display_socket": tmp_path / "mpv.sock"},
        seerr={"origin": "http://127.0.0.1:5055", "user_id": 2},
    )

    class Interaction:
        async def confirm(self, _prompt):
            return True

        async def notify(self, _message):
            pass

    with pytest.raises(voice_seerr.SeerrRequestRejected, match="not accepted"):
        await voice_terminal.request_movie(config, movie.title, "test-key", False, Interaction())
    assert constructed == [{
        "request_server_id": 0, "request_profile_id": 3,
        "request_root_folder": "/media/ozma-qualification",
    }]

    pending = voice_terminal.pending_for(config)
    watches = await pending.watching(recover=True)
    assert watches == []
    import sqlite3
    with sqlite3.connect(config.pending_movies) as database:
        assert database.execute("SELECT status FROM movie_occurrences").fetchone() == ("rejected",)
    from controller.media_index import MediaIndex
    assert MediaIndex(tmp_path / "media.sqlite").list_acquisitions("user:alice")[0].state.value == "rejected"


@pytest.mark.asyncio
async def test_expired_viewing_watch_leaves_accepted_acquisition_outstanding(monkeypatch, tmp_path):
    movie = voice_seerr.Movie(23, "Local Hero", "1983")

    class Seerr:
        accepted = False

        def __init__(self, *args):
            pass

        async def find(self, _title):
            return [movie]

        async def status(self, _movie):
            return None, False

        async def request(self, _movie):
            self.accepted = True
            self.last_request_id = "seerr-request-23"
            return "Accepted by Seerr"

    seerr = Seerr()
    monkeypatch.setattr(voice_terminal, "Seerr", lambda *args: seerr)
    monkeypatch.setattr(voice_terminal, "movie_available", lambda *_args: asyncio.sleep(0, result=False))
    async def queued_status(*_args):
        return "downloading", "Radarr reports the matching movie in its queue."
    monkeypatch.setattr(voice_terminal, "download_status", queued_status)
    monkeypatch.setenv("OZMA_MEDIA_INDEX_PATH", str(tmp_path / "media.sqlite"))
    monkeypatch.setenv("OZMA_MOVIE_WATCH_PRINCIPAL_USER_ID", "alice")
    config = voice_terminal.VoiceConfig(
        nemo_origin="http://127.0.0.1:18030", pending_movies=tmp_path / "pending.db",
        jellyfin={"origin": "http://127.0.0.1:8096", "display_socket": tmp_path / "mpv.sock"},
        seerr={"origin": "http://127.0.0.1:5055", "user_id": 2,
               "radarr_origin": "http://127.0.0.1:7878",
               "poll_seconds": 1, "watch_seconds": 1},
    )

    class Interaction:
        async def confirm(self, _prompt):
            return True

        async def notify(self, _message):
            pass

    result = await voice_terminal.request_movie(config, movie.title, "test-key", False, Interaction())
    assert "stopped watching" in result
    assert seerr.accepted

    await asyncio.sleep(1.05)
    await voice_terminal.resume_movie_watches(config, "test-key", Interaction())
    pending = voice_terminal.pending_for(config)
    rows = await pending.watching(recover=True)
    assert rows == []
    assert seerr.accepted
    from controller.media_index import MediaIndex
    acquisitions = MediaIndex(tmp_path / "media.sqlite").list_acquisitions(
        "user:alice", work_id="movie:tmdb:23",
    )
    assert len(acquisitions) == 1
    assert acquisitions[0].state.value == "queued"
    assert acquisitions[0].provider_request_id == "seerr-request-23"


@pytest.mark.asyncio
async def test_stale_radarr_queue_observation_downgrades_queued_progress_to_unknown(monkeypatch, tmp_path):
    movie = voice_seerr.Movie(24, "Local Hero", "1983")

    class Seerr:
        def __init__(self, *args):
            self.last_request_id = "seerr-request-24"

        async def find(self, _title):
            return [movie]

        async def status(self, _movie):
            return None, False

        async def request(self, _movie):
            return "Accepted by Seerr"

    monkeypatch.setattr(voice_terminal, "Seerr", Seerr)
    monkeypatch.setattr(voice_terminal, "movie_available", lambda *_args: asyncio.sleep(0, result=False))
    observations = iter([
        ("downloading", "Radarr reports an active queue row."),
        ("not_found", "A complete Radarr read no longer contains this movie."),
    ])

    async def queue_status(*_args):
        try:
            return next(observations)
        except StopIteration:
            return "not_found", "A complete Radarr read no longer contains this movie."

    monkeypatch.setattr(voice_terminal, "download_status", queue_status)
    monkeypatch.setenv("OZMA_MEDIA_INDEX_PATH", str(tmp_path / "media.sqlite"))
    monkeypatch.setenv("OZMA_MOVIE_WATCH_PRINCIPAL_USER_ID", "alice")
    config = voice_terminal.VoiceConfig(
        nemo_origin="http://127.0.0.1:18030", pending_movies=tmp_path / "pending.db",
        jellyfin={"origin": "http://127.0.0.1:8096", "display_socket": tmp_path / "mpv.sock"},
        seerr={"origin": "http://127.0.0.1:5055", "user_id": 2,
               "radarr_origin": "http://127.0.0.1:7878", "poll_seconds": 1, "watch_seconds": 3},
    )

    class Interaction:
        async def confirm(self, _prompt):
            return True

        async def notify(self, _message):
            pass

    result = await voice_terminal.request_movie(config, movie.title, "test-key", False, Interaction())
    assert "stopped watching" in result
    from controller.media_index import MediaIndex
    acquisition, = MediaIndex(tmp_path / "media.sqlite").list_acquisitions(
        "user:alice", work_id="movie:tmdb:24",
    )
    assert acquisition.state.value == "unknown"
    assert "no longer contains" in (acquisition.evidence or "")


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
async def test_spoken_cancel_stops_only_one_exact_active_watch(monkeypatch, tmp_path):
    config = voice_terminal.VoiceConfig(
        nemo_origin="http://127.0.0.1:18030", pending_movies=tmp_path / "pending.db",
        jellyfin={"origin": "http://127.0.0.1:8096", "display_socket": tmp_path / "mpv.sock"},
        seerr={"origin": "http://127.0.0.1:5055", "user_id": 2},
    )
    pending = voice_terminal.pending_for(config)
    assert pending is not None
    movie = voice_terminal.PendingMovie(101, "Arrival", "2016", 9_999_999_999, 0,
                                        occurrence="arrival-2016")
    other_edition = voice_terminal.PendingMovie(202, "Arrival", "1996", 9_999_999_999, 0,
                                                occurrence="arrival-1996")
    await pending.remember(movie)
    await pending.remember(other_edition)
    monkeypatch.setattr(
        voice_terminal, "transcribe",
        lambda *_args, **_kwargs: asyncio.sleep(0, result="Cancel watching for Arrival (2016)"),
    )

    result = await voice_terminal.run_turn(config, b"audio", "", None)

    assert "Stopped watching for Arrival" in result
    assert "remains outstanding" in result
    assert (await pending.state(movie))[0] == "cancelled"
    assert (await pending.state(other_edition))[0] == "watching"


@pytest.mark.asyncio
async def test_spoken_cancel_interrupts_separate_long_running_watch_process(monkeypatch, tmp_path):
    config = voice_terminal.VoiceConfig(
        nemo_origin="http://127.0.0.1:18030", pending_movies=tmp_path / "pending.db",
        jellyfin={"origin": "http://127.0.0.1:8096", "display_socket": tmp_path / "mpv.sock"},
        seerr={"origin": "http://127.0.0.1:5055", "user_id": 2, "poll_seconds": 30},
    )
    pending = voice_terminal.pending_for(config)
    assert pending is not None
    movie = voice_terminal.PendingMovie(
        303, "Arrival", "2016", 9_999_999_999, 0, occurrence="arrival-worker",
    )
    await pending.remember(movie)
    availability_checked = asyncio.Event()

    async def unavailable(*_args, **_kwargs):
        availability_checked.set()
        return False

    monkeypatch.setattr(voice_terminal, "movie_available", unavailable)
    monkeypatch.setattr(
        voice_terminal, "transcribe",
        lambda *_args, **_kwargs: asyncio.sleep(0, result="Stop watching for Arrival (2016)"),
    )

    class Interaction:
        async def confirm(self, _prompt):
            return False

        async def notify(self, _message):
            pass

    worker = asyncio.create_task(
        voice_terminal.resume_movie_watches(config, "test-key", Interaction()),
    )
    await asyncio.wait_for(availability_checked.wait(), timeout=1)

    result = await voice_terminal.run_turn(config, b"audio", "", None)
    assert "Stopped watching for Arrival" in result
    assert "remains outstanding" in result
    await asyncio.wait_for(worker, timeout=1)
    assert (await pending.state(movie))[0] == "cancelled"


@pytest.mark.asyncio
async def test_spoken_cancel_refuses_ambiguous_watch_title(monkeypatch, tmp_path):
    config = voice_terminal.VoiceConfig(
        nemo_origin="http://127.0.0.1:18030", pending_movies=tmp_path / "pending.db",
        jellyfin={"origin": "http://127.0.0.1:8096", "display_socket": tmp_path / "mpv.sock"},
        seerr={"origin": "http://127.0.0.1:5055", "user_id": 2},
    )
    pending = voice_terminal.pending_for(config)
    assert pending is not None
    first = voice_terminal.PendingMovie(101, "Arrival", "2016", 9_999_999_999, 0,
                                        occurrence="arrival-2016")
    second = voice_terminal.PendingMovie(202, "Arrival", "1996", 9_999_999_999, 0,
                                         occurrence="arrival-1996")
    await pending.remember(first)
    await pending.remember(second)
    monkeypatch.setattr(
        voice_terminal, "transcribe",
        lambda *_args, **_kwargs: asyncio.sleep(0, result="Stop watching for Arrival"),
    )

    result = await voice_terminal.run_turn(config, b"audio", "", None)

    assert "release year" in result
    assert (await pending.state(first))[0] == "watching"
    assert (await pending.state(second))[0] == "watching"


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
        return voice_terminal.Result(voice_terminal.Status.FULFILLED, "Playing")

    monkeypatch.setattr(voice_terminal, "Seerr", Seerr)
    monkeypatch.setattr(voice_terminal, "movie_available", available)
    monkeypatch.setattr(voice_terminal, "play_movie_result", play)
    config = voice_terminal.VoiceConfig(
        nemo_origin="http://127.0.0.1:18030",
        jellyfin={"origin": "http://127.0.0.1:8096", "display_socket": tmp_path / "mpv.sock"},
        seerr={"origin": "http://127.0.0.1:5055", "user_id": 2},
    )
    await voice_terminal.request_movie(config, movie.title, "test-key", autoplay, Interaction())
    assert events == expected


@pytest.mark.asyncio
@pytest.mark.parametrize(("receiver_status", "expected_acquisition_state"), [
    (voice_terminal.Status.FULFILLED, "playable"),
    (voice_terminal.Status.LAUNCHED, "imported"),
])
async def test_foreground_decision_resumes_without_reacquisition(
    monkeypatch, tmp_path, receiver_status, expected_acquisition_state,
):
    from unittest.mock import AsyncMock

    movie = voice_seerr.Movie(2, 'Local Hero', '1983')
    seerr = AsyncMock()
    seerr.find.return_value = [movie]
    seerr.status.return_value = None, False
    seerr.request.return_value = 'Requested'
    available = AsyncMock(side_effect=[False, True])
    play = AsyncMock(return_value=voice_terminal.Result(receiver_status, 'Receiver result'))
    monkeypatch.setattr(voice_terminal, 'Seerr', lambda *args: seerr)
    monkeypatch.setattr(voice_terminal, 'movie_available', available)
    monkeypatch.setattr(voice_terminal, 'play_movie_result', play)
    monkeypatch.setenv("OZMA_MEDIA_INDEX_PATH", str(tmp_path / "media.sqlite"))
    monkeypatch.setenv("OZMA_MOVIE_WATCH_PRINCIPAL_USER_ID", "alice")
    config = voice_terminal.VoiceConfig(
        nemo_origin='http://127.0.0.1:18030', pending_movies=tmp_path / 'pending.db',
        jellyfin={'origin': 'http://127.0.0.1:8096', 'display_socket': tmp_path / 'mpv.sock'},
        seerr={'origin': 'http://127.0.0.1:5055', 'user_id': 2,
               'poll_seconds': 1, 'watch_seconds': 60},
    )
    interaction = AsyncMock()
    interaction.confirm.side_effect = [True, OSError('interrupted prompt')]
    with pytest.raises(OSError):
        await voice_terminal.request_movie(config, movie.title, 'test-key', False, interaction)
    interaction.confirm.side_effect = [True]
    await voice_terminal.resume_movie_watches(config, 'test-key', interaction)
    await voice_terminal.resume_movie_watches(config, 'test-key', interaction)
    seerr.request.assert_awaited_once()
    assert available.await_count == 2
    play.assert_awaited_once()
    from controller.media_index import MediaIndex
    acquisition, = MediaIndex(tmp_path / "media.sqlite").list_acquisitions(
        "user:alice", work_id="movie:tmdb:2",
    )
    assert acquisition.state.value == expected_acquisition_state


@pytest.mark.asyncio
async def test_lost_seerr_request_reply_keeps_watch_without_duplicate_post(monkeypatch, tmp_path):
    import asyncio

    movie = voice_seerr.Movie(20, "Local Hero", "1983")

    class Seerr:
        requests = 0
        status_reads = 0
        last_request_id = None

        def __init__(self, *args):
            pass

        async def find(self, _title):
            return [movie]

        async def status(self, _movie):
            self.status_reads += 1
            if self.status_reads >= 2:
                self.last_request_id = "seerr-request-20"
            return (2, True) if self.status_reads >= 2 else (None, False)

        async def request(self, _movie):
            self.requests += 1
            raise voice_seerr.SeerrError(
                "I couldn't confirm that Seerr accepted the request. Check Seerr before retrying."
            )

    seerr = Seerr()
    monkeypatch.setattr(voice_terminal, "Seerr", lambda *args: seerr)
    monkeypatch.setenv("OZMA_MEDIA_INDEX_PATH", str(tmp_path / "media.sqlite"))
    monkeypatch.setenv("OZMA_MOVIE_WATCH_PRINCIPAL_USER_ID", "alice")
    monkeypatch.setenv("OZMA_SEERR_API_KEY", "test-seerr-key")
    config = voice_terminal.VoiceConfig(
        nemo_origin="http://127.0.0.1:18030",
        pending_movies=tmp_path / "pending.db",
        jellyfin={"origin": "http://127.0.0.1:8096", "display_socket": tmp_path / "mpv.sock"},
        seerr={"origin": "http://127.0.0.1:5055", "user_id": 2, "poll_seconds": 1},
    )

    class Interaction:
        async def confirm(self, _prompt):
            return True

        async def notify(self, _message):
            pass

    with pytest.raises(voice_seerr.SeerrError, match="Check Seerr before retrying"):
        await voice_terminal.request_movie(config, movie.title, "test-key", False, Interaction())

    pending = voice_terminal.pending_for(config)
    assert len(await pending.watching()) == 1
    available_checked = asyncio.Event()

    async def unavailable(*_args, **_kwargs):
        available_checked.set()
        return False

    monkeypatch.setattr(voice_terminal, "movie_available", unavailable)
    watcher = asyncio.create_task(voice_terminal.resume_movie_watches(config, "test-key", Interaction()))
    await asyncio.wait_for(available_checked.wait(), timeout=1)
    watcher.cancel()
    with pytest.raises(asyncio.CancelledError):
        await watcher

    assert seerr.requests == 1
    assert seerr.status_reads == 2
    assert len(await pending.watching()) == 1
    from controller.media_index import MediaIndex
    acquisition, = MediaIndex(tmp_path / "media.sqlite").list_acquisitions(
        "user:alice", work_id="movie:tmdb:20",
    )
    assert acquisition.state.value == "accepted"
    assert acquisition.provider_request_id == "seerr-request-20"


@pytest.mark.asyncio
async def test_terminal_lists_and_cancels_a_saved_watch_without_provider_credentials(
    monkeypatch, tmp_path, capsys,
):
    config = voice_terminal.VoiceConfig(
        nemo_origin="http://127.0.0.1:18030",
        pending_movies=tmp_path / "pending.db",
        jellyfin={"origin": "http://127.0.0.1:8096", "display_socket": tmp_path / "mpv.sock"},
        seerr={"origin": "http://127.0.0.1:5055", "user_id": 2},
    )
    config_path = tmp_path / "voice.json"
    config_path.write_text(config.model_dump_json())
    watch = voice_terminal.PendingMovie(21, "Local Hero", "1983", 4_000_000_000, 0, occurrence="test-watch-id")
    pending = voice_terminal.pending_for(config)
    await pending.remember(watch)
    monkeypatch.setenv("OZMA_JELLYFIN_API_KEY", "")
    monkeypatch.setenv("OZMA_SEERR_API_KEY", "")
    monkeypatch.setattr(voice_terminal, "capture", lambda *_args: pytest.fail("watch management must not capture audio"))

    monkeypatch.setattr(sys, "argv", ["voice-terminal", "--config", str(config_path), "--list-watches"])
    assert await asyncio.to_thread(voice_terminal.main) == 0
    listing = json.loads(capsys.readouterr().out)
    assert listing == [{
        "watch_id": "test-watch-id", "work_id": "movie:tmdb:21",
        "title": "Local Hero", "year": "1983",
        "status": "watching", "cancellable": True,
    }]

    monkeypatch.setattr(sys, "argv", [
        "voice-terminal", "--config", str(config_path), "--cancel-watch", "test-watch-id",
    ])
    assert await asyncio.to_thread(voice_terminal.main) == 0
    assert capsys.readouterr().out.strip() == "Canceled the watch for Local Hero."
    assert (await pending.state(watch))[0] == "cancelled"


@pytest.mark.asyncio
async def test_replayed_seerr_request_does_not_regress_imported_acquisition(monkeypatch, tmp_path):
    from datetime import datetime, timezone
    import time

    from controller.media_acquisition import AcquisitionRecord, AcquisitionState
    from controller.media_index import MediaIndex

    movie = voice_seerr.Movie(29, "Local Hero", "1983")
    now = datetime.now(timezone.utc)
    index_path = tmp_path / "media.sqlite"
    index = MediaIndex(index_path)
    index.begin_acquisition(AcquisitionRecord(
        acquisition_id="seerr-request:29", idempotency_key="seerr-request:29",
        principal_scope="user:alice", work_id=f"movie:tmdb:{movie.id}", provider="seerr",
        state=AcquisitionState.submitting, created_at=now, updated_at=now,
    ))
    index.transition_acquisition(
        "seerr-request:29", "user:alice", AcquisitionState.accepted,
        provider_request_id="29", at=now,
    )
    index.transition_acquisition(
        "seerr-request:29", "user:alice", AcquisitionState.imported, at=now,
    )

    class Seerr:
        def __init__(self, *_args):
            pass

        async def requested_movies(self, after_id):
            if after_id is None:
                return 28, []
            if after_id < 29:
                return 29, [(29, movie, time.time() - 1)]
            return after_id, []

        async def status(self, _movie):
            return 3, True

    monkeypatch.setattr(voice_terminal, "Seerr", Seerr)
    monkeypatch.setenv("OZMA_MEDIA_INDEX_PATH", str(index_path))
    monkeypatch.setenv("OZMA_MOVIE_WATCH_PRINCIPAL_USER_ID", "alice")
    monkeypatch.setenv("OZMA_SEERR_API_KEY", "test-seerr-key")
    available_checked = asyncio.Event()

    async def unavailable(*_args, **_kwargs):
        available_checked.set()
        return False

    monkeypatch.setattr(voice_terminal, "movie_available", unavailable)
    config = voice_terminal.VoiceConfig(
        nemo_origin="http://127.0.0.1:18030", pending_movies=tmp_path / "pending.db",
        jellyfin={"origin": "http://127.0.0.1:8096", "display_socket": tmp_path / "mpv.sock"},
        seerr={"origin": "http://127.0.0.1:5055", "user_id": 2,
               "poll_seconds": 1, "watch_external_requests": True},
    )
    pending = voice_terminal.pending_for(config)
    await pending.cursor(28)

    class Interaction:
        async def confirm(self, _prompt):
            pytest.fail("An unavailable item must not prompt for playback")

        async def notify(self, _message):
            pass

    watcher = asyncio.create_task(
        voice_terminal.resume_movie_watches(config, "test-jellyfin-key", Interaction()),
    )
    try:
        await asyncio.wait_for(available_checked.wait(), timeout=2)
        await asyncio.sleep(0)
        assert not watcher.done()
    finally:
        watcher.cancel()
        with pytest.raises(asyncio.CancelledError):
            await watcher

    acquisition, = index.list_acquisitions("user:alice", work_id=f"movie:tmdb:{movie.id}")
    assert acquisition.state == AcquisitionState.imported
    assert acquisition.provider_request_id == "29"
