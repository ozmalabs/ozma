import pytest
import httpx

from controller import media_router
from controller.media_router import (
    KodiCommandOutcomeUnknown,
    KodiRpcError,
    MediaItem,
    MediaRouter,
    MediaRouterError,
    MediaRouterConfig,
)


def router():
    return MediaRouter(MediaRouterConfig(kodi_url="http://kodi", kodi_user="test", kodi_password="test"))


def test_media_router_config_reads_explicit_receiver_content_origin(monkeypatch):
    monkeypatch.setenv("OZMA_MEDIA_RECEIVER_CONTENT_ORIGIN", "https://ozma.lan/")
    config = MediaRouterConfig.from_env()
    assert config.receiver_content_origin == "https://ozma.lan"


def mock_search(monkeypatch, media, search):
    async def search_with_status(query, kind="auto", limit=10):
        return await search(query, kind=kind, limit=limit), []

    monkeypatch.setattr(media, "search_with_status", search_with_status)


@pytest.mark.asyncio
async def test_same_year_same_title_items_remain_ambiguous_and_never_play(monkeypatch):
    media = router()
    selected = []

    async def search(_query, kind="auto", limit=10):
        return [
            MediaItem("edition-one", "Solaris", 1972, "movie", "kodi"),
            MediaItem("edition-two", "Solaris", 1972, "movie", "kodi"),
        ]

    async def play(item):
        selected.append(item.id)
        return False

    mock_search(monkeypatch, media, search)
    monkeypatch.setattr(media, "_play_kodi_item", play)
    result = await media.play("Solaris")

    assert result["ok"] is False
    assert result["ambiguous"] is True
    assert "specify the movie or show" in result["reply"]
    assert selected == []
    assert [item["id"] for item in result["candidates"]] == ["edition-one", "edition-two"]
    assert all(item["evidence"]["identity"]["level"] == "provider_reported" for item in result["candidates"])


@pytest.mark.asyncio
async def test_search_preserves_same_provider_edition_ids(monkeypatch):
    media = MediaRouter(MediaRouterConfig(
        kodi_url="http://kodi", kodi_user="test", kodi_password="test",
        jellyfin_url="http://jellyfin", jellyfin_api_key="test",
    ))

    async def search_jellyfin(_query, kind="auto", limit=10):
        return [
            MediaItem("cut-one", "Solaris", 1972, "movie", "jellyfin"),
            MediaItem("cut-two", "Solaris", 1972, "movie", "jellyfin"),
        ]

    async def kodi(method, _params=None):
        assert method == "VideoLibrary.GetMovies"
        return {"movies": []}

    monkeypatch.setattr(media, "search_jellyfin", search_jellyfin)
    monkeypatch.setattr(media, "_kodi", kodi)

    found = await media.search("Solaris", kind="movie")
    assert [item.id for item in found] == ["cut-one", "cut-two"]
    assert found[0].to_dict()["evidence"]["query_match"] == {
        "basis": "normalized_title_similarity", "score": 1.0,
        "score_semantics": "SequenceMatcher ratio, not a calibrated probability",
    }
    assert found[0].to_dict()["evidence"]["identity"] == {
        "level": "provider_reported", "provider": "jellyfin", "provider_item_id": "cut-one",
    }


@pytest.mark.asyncio
async def test_release_year_qualifier_selects_only_matching_movie(monkeypatch):
    media = router()
    played = []
    items = [
        MediaItem("solar-1972", "Solaris", 1972, "movie", "kodi"),
        MediaItem("solar-2002", "Solaris", 2002, "movie", "kodi"),
    ]

    async def search(query, kind="auto", limit=10):
        assert query == "Solaris"
        return items

    async def play(item):
        played.append(item.id)
        return False

    mock_search(monkeypatch, media, search)
    monkeypatch.setattr(media, "_play_kodi_item", play)
    result = await media.play("Solaris (2002)")

    assert result["ok"] is True
    assert result["item"]["id"] == "solar-2002"
    assert result["item"]["evidence"]["selection"] == {
        "basis": "exact_title_and_year", "score": 1.0,
        "score_semantics": "normalized-title SequenceMatcher ratio, not a calibrated probability",
        "requested_year": 2002,
    }
    assert played == ["solar-2002"]


def test_fuzzy_selection_reports_score_and_runner_up_evidence():
    media = router()
    items = [
        MediaItem("one", "Solaris Returns", 2020, "movie", "kodi"),
        MediaItem("two", "Solaris Revenge", 2021, "movie", "kodi"),
    ]

    selected = media._pick("Solaris Ret", items, "movie")

    assert selected is items[0]
    assert selected.selection_evidence["basis"] == "ranked_fuzzy_title"
    assert selected.selection_evidence["score"] > selected.selection_evidence["runner_up_score"]
    assert "not a calibrated probability" in selected.selection_evidence["score_semantics"]


@pytest.mark.asyncio
async def test_next_episode_result_exposes_series_and_episode_selection_evidence(monkeypatch):
    media = router()
    series = MediaItem("series-1", "Example Show", 2020, "series", "kodi")
    episode = MediaItem(
        "episode-2", "Second Episode", 2020, "episode", "kodi",
        resume_position=120.0, show_title="Example Show", season=1, episode=2,
    )

    async def search(_query, kind="auto", limit=10):
        assert kind == "auto"
        return [series]

    async def episodes(_series):
        return [episode]

    async def play(_episode):
        return True

    mock_search(monkeypatch, media, search)
    monkeypatch.setattr(media, "_episodes", episodes)
    monkeypatch.setattr(media, "_play_kodi_item", play)

    result = await media.play("Example Show", mode="next")

    assert result["item"]["evidence"]["selection"] == {
        "basis": "resume_unwatched_episode", "series_provider": "kodi",
        "series_provider_item_id": "series-1", "episode_id": "episode-2",
        "season": 1, "episode_number": 2, "resume_position_seconds": 120.0,
        "playcount": 0,
    }
    assert result["series"]["evidence"]["selection"]["basis"] == "exact_title"


@pytest.mark.asyncio
async def test_same_title_movie_and_show_requires_media_type_clarification(monkeypatch):
    media = router()
    selected = []

    async def search(_query, kind="auto", limit=10):
        return [
            MediaItem("film", "The Returned", 2013, "movie", "kodi"),
            MediaItem("show", "The Returned", 2013, "series", "kodi"),
        ]

    async def play(item):
        selected.append(item.id)
        return False

    mock_search(monkeypatch, media, search)
    monkeypatch.setattr(media, "_play_kodi_item", play)
    result = await media.play("The Returned")

    assert result["ok"] is False
    assert result["ambiguous"] is True
    assert "movie and a show" in result["reply"]
    assert selected == []


@pytest.mark.asyncio
async def test_lost_kodi_open_reply_is_reconciled_by_exact_readback_without_retry(monkeypatch):
    media = router()
    calls = []
    open_params = []

    async def no_op(*_args, **_kwargs):
        pass

    async def kodi(method, params=None):
        calls.append(method)
        if method == "VideoLibrary.GetMovieDetails":
            return {"moviedetails": {"resume": {"position": 42.0}}}
        if method == "Player.Open":
            open_params.append(params)
            raise KodiCommandOutcomeUnknown("lost reply")
        if method == "Player.GetActivePlayers":
            return [{"playerid": 1, "type": "video"}]
        if method == "Player.GetItem":
            return {"item": {"id": 5, "type": "movie", "label": "Solaris"}}
        raise AssertionError(f"unexpected Kodi method: {method}")

    monkeypatch.setattr(media, "_ensure_tv_on", no_op)
    monkeypatch.setattr(media, "_stop_playback", no_op)
    monkeypatch.setattr(media, "_ensure_kodi_ready", no_op)
    monkeypatch.setattr(media, "_kodi", kodi)

    item = MediaItem("5", "Solaris", 1972, "movie", "kodi")
    assert await media._play_kodi_item(item) is True
    assert calls.count("Player.Open") == 1
    assert calls.count("Player.GetActivePlayers") == 1
    assert calls.count("Player.GetItem") == 1
    assert open_params[0]["options"] == {"resume": True}
    assert item.playback_evidence["provider_item_id"] == "5"


@pytest.mark.asyncio
async def test_kodi_transport_failure_on_open_is_classified_as_unknown(monkeypatch):
    media = router()

    class Client:
        async def __aenter__(self):
            return self

        async def __aexit__(self, *_args):
            return None

        async def post(self, *_args, **_kwargs):
            raise httpx.ReadTimeout("reply lost")

    monkeypatch.setattr(media_router.httpx, "AsyncClient", lambda **_kwargs: Client())

    with pytest.raises(KodiCommandOutcomeUnknown, match="reply was lost"):
        await media._kodi("Player.Open", {"item": {"movieid": 5}})


@pytest.mark.asyncio
@pytest.mark.parametrize("status", [500, 502, 503])
async def test_kodi_server_error_after_open_is_classified_as_unknown(monkeypatch, status):
    media = router()

    class Client:
        async def __aenter__(self):
            return self

        async def __aexit__(self, *_args):
            return None

        async def post(self, *_args, **_kwargs):
            return httpx.Response(status, request=httpx.Request("POST", "http://kodi/jsonrpc"))

    monkeypatch.setattr(media_router.httpx, "AsyncClient", lambda **_kwargs: Client())

    with pytest.raises(KodiCommandOutcomeUnknown, match="server error"):
        await media._kodi("Player.Open", {"item": {"movieid": 5}})


@pytest.mark.asyncio
async def test_explicit_kodi_resume_rejection_retries_once_without_resume(monkeypatch):
    media = router()
    calls = []

    async def no_op(*_args, **_kwargs):
        pass

    async def kodi(method, params=None):
        if method == "VideoLibrary.GetMovieDetails":
            return {"moviedetails": {"resume": {"position": 42.0}}}
        if method == "Player.Open":
            calls.append(params)
            if "options" in params:
                raise KodiRpcError("resume option is unsupported", code=-32602)
            return {}
        raise AssertionError(f"unexpected Kodi method: {method}")

    monkeypatch.setattr(media, "_ensure_tv_on", no_op)
    monkeypatch.setattr(media, "_stop_playback", no_op)
    monkeypatch.setattr(media, "_ensure_kodi_ready", no_op)
    monkeypatch.setattr(media, "_wait_for_playback", no_op)
    monkeypatch.setattr(media, "_kodi", kodi)

    assert await media._play_kodi_item(MediaItem("5", "Solaris", 1972, "movie", "kodi"))
    assert len(calls) == 2
    assert calls[0]["options"] == {"resume": True}
    assert "options" not in calls[1]


@pytest.mark.asyncio
async def test_playback_observation_confirms_selected_library_item():
    media = router()
    calls = []

    async def kodi(method, params=None):
        calls.append((method, params))
        if method == "Player.GetActivePlayers":
            return [{"playerid": 1, "type": "video"}]
        if method == "Player.GetItem":
            assert params == {"playerid": 1, "properties": ["title"]}
            return {"item": {"id": 23, "type": "movie", "label": "Solaris"}}
        raise AssertionError(f"unexpected Kodi method: {method}")

    media._kodi = kodi
    evidence = await media._wait_for_playback(
        MediaItem("23", "Solaris", 1972, "movie", "kodi"), timeout=0.1,
    )
    assert [call[0] for call in calls] == ["Player.GetActivePlayers", "Player.GetItem"]
    assert evidence == {
        "level": "provider_readback", "provider": "kodi", "method": "Player.GetItem",
        "player_id": 1, "provider_item_id": "23", "media_type": "movie",
        "title": "Solaris", "criteria": ["provider_item_id", "media_type"],
    }


@pytest.mark.asyncio
async def test_different_active_item_does_not_confirm_selected_playback():
    media = router()

    async def kodi(method, _params=None):
        if method == "Player.GetActivePlayers":
            return [{"playerid": 1, "type": "video"}]
        if method == "Player.GetItem":
            return {"item": {"id": 99, "type": "movie", "label": "Other movie"}}
        raise AssertionError(f"unexpected Kodi method: {method}")

    media._kodi = kodi
    with pytest.raises(MediaRouterError, match="did not confirm playback"):
        await media._wait_for_playback(MediaItem("23", "Solaris", 1972, "movie", "kodi"), timeout=0.001)


@pytest.mark.asyncio
async def test_lost_readback_is_an_unknown_playback_outcome():
    media = router()

    async def kodi(_method, _params=None):
        raise MediaRouterError("private provider transport detail")

    media._kodi = kodi
    with pytest.raises(KodiCommandOutcomeUnknown, match="did not confirm playback"):
        await media._wait_for_playback(
            MediaItem("23", "Solaris", 1972, "movie", "kodi"), timeout=0.001,
        )


@pytest.mark.asyncio
async def test_search_with_status_reports_provider_failure_without_logging_details(caplog):
    media = MediaRouter(MediaRouterConfig(
        jellyfin_url="http://jellyfin", jellyfin_api_key="private-token",
        jellyfin_user_id="viewer",
    ))

    async def unavailable(*_args, **_kwargs):
        raise MediaRouterError("response contains private-token")

    media.search_jellyfin = unavailable
    items, providers = await media.search_with_status("Arrival")

    assert items == []
    assert providers == ["jellyfin"]
    assert "private-token" not in caplog.text


@pytest.mark.asyncio
async def test_play_does_not_report_no_match_when_a_provider_failed():
    media = MediaRouter(MediaRouterConfig(
        kodi_url="http://kodi", kodi_user="user", kodi_password="password",
        jellyfin_url="http://jellyfin", jellyfin_api_key="token",
        jellyfin_user_id="viewer",
    ))

    async def jellyfin_failure(*_args, **_kwargs):
        raise MediaRouterError("provider response detail")

    async def kodi_no_matches(method, _params=None):
        assert method == "VideoLibrary.GetMovies"
        return {"movies": []}

    media.search_jellyfin = jellyfin_failure
    media._kodi = kodi_no_matches
    result = await media.play("Unknown Film", kind="movie")

    assert result["ok"] is False
    assert result["status"] == "search_incomplete"
    assert result["search_complete"] is False
    assert result["unavailable_providers"] == ["jellyfin"]
    assert "couldn't find" not in result["reply"]
    assert "provider response detail" not in str(result)


@pytest.mark.asyncio
async def test_play_uses_available_provider_results_and_marks_them_partial():
    media = MediaRouter(MediaRouterConfig(
        kodi_url="http://kodi", kodi_user="user", kodi_password="password",
        jellyfin_url="http://jellyfin", jellyfin_api_key="token",
        jellyfin_user_id="viewer",
    ))

    async def jellyfin_failure(*_args, **_kwargs):
        raise MediaRouterError("provider response detail")

    async def kodi_search(method, _params=None):
        if method == "VideoLibrary.GetMovies":
            return {"movies": [{"movieid": 23, "title": "Solaris", "year": 1972}]}
        if method == "VideoLibrary.GetTVShows":
            return {"tvshows": []}
        raise AssertionError(f"unexpected Kodi method: {method}")

    async def play(_item):
        return False

    media.search_jellyfin = jellyfin_failure
    media._kodi = kodi_search
    media._play_kodi_item = play
    result = await media.play("Solaris", kind="movie")

    assert result["ok"] is True
    assert result["search_complete"] is False
    assert result["unavailable_providers"] == ["jellyfin"]
    assert result["item"]["evidence"]["identity"]["provider"] == "kodi"


@pytest.mark.asyncio
async def test_kodi_pause_and_resume_are_state_aware_and_read_back(monkeypatch):
    media = router()
    state = {"speed": 1, "time": {"hours": 0, "minutes": 0, "seconds": 8}}
    calls = []

    async def kodi(method, params=None):
        calls.append((method, params))
        if method == "Player.GetActivePlayers":
            return [{"playerid": 1, "type": "video"}]
        if method == "Player.GetItem":
            return {"item": {"id": 5, "type": "movie"}}
        if method == "Player.GetProperties":
            return {**state, "totaltime": {"hours": 0, "minutes": 5, "seconds": 0}}
        if method == "Player.PlayPause":
            state["speed"] = 0 if params["play"] is False else 1
            return {"speed": state["speed"]}
        raise AssertionError(method)

    monkeypatch.setattr(media, "_kodi", kodi)
    paused = await media.control("pause")
    assert paused["ok"] is True and paused["status"] == "confirmed"
    assert paused["evidence"]["speed"] == 0
    assert ("Player.PlayPause", {"playerid": 1, "play": False}) in calls

    call_count = len(calls)
    await media.control("pause")
    assert len(calls) == call_count + 4  # read state; do not toggle twice

    resumed = await media.control("resume")
    assert resumed["ok"] is True and resumed["evidence"]["speed"] == 1
    assert ("Player.PlayPause", {"playerid": 1, "play": True}) in calls


@pytest.mark.asyncio
async def test_kodi_seek_uses_absolute_seconds_and_stop_reads_idle(monkeypatch):
    media = router()
    calls = []
    active = True

    async def kodi(method, params=None):
        nonlocal active
        calls.append((method, params))
        if method == "Player.GetActivePlayers":
            return [{"playerid": 1, "type": "video"}] if active else []
        if method == "Player.GetItem":
            return {"item": {"id": 5, "type": "movie"}}
        if method == "Player.GetProperties":
            seconds = 15 if any(name == "Player.Seek" for name, _ in calls) else 3
            return {
                "time": {"hours": 0, "minutes": 0, "seconds": seconds},
                "totaltime": {"hours": 0, "minutes": 5, "seconds": 0}, "speed": 1,
            }
        if method == "Player.Seek":
            return {"time": {"hours": 0, "minutes": 0, "seconds": 15}}
        if method == "Player.Stop":
            active = False
            return "OK"
        raise AssertionError(method)

    monkeypatch.setattr(media, "_kodi", kodi)
    sought = await media.control("seek", position_seconds=15)
    assert sought["ok"] is True
    assert sought["evidence"]["position_seconds"] == 15
    assert ("Player.Seek", {"playerid": 1, "value": {"time": {"hours": 0, "minutes": 0, "seconds": 15}}}) in calls

    stopped = await media.control("stop")
    assert stopped["ok"] is True and stopped["status"] == "stopped"
    assert stopped["evidence"]["active_players"] == 0


@pytest.mark.asyncio
async def test_kodi_control_refuses_zero_or_multiple_active_video_players(monkeypatch):
    media = router()
    calls = []
    active = []

    async def kodi(method, _params=None):
        calls.append(method)
        if method == "Player.GetActivePlayers":
            return active
        raise AssertionError(f"Unexpected mutation/read for {method}")

    monkeypatch.setattr(media, "_kodi", kodi)
    none = await media.control("pause")
    assert none == {"ok": False, "status": "no_active_video", "action": "pause"}

    active.extend([{"playerid": 1, "type": "video"}, {"playerid": 2, "type": "video"}])
    ambiguous = await media.control("stop")
    assert ambiguous == {"ok": False, "status": "ambiguous_active_video", "action": "stop"}
    assert calls == ["Player.GetActivePlayers", "Player.GetActivePlayers"]


@pytest.mark.asyncio
async def test_kodi_controls_granted_stream_only_when_exact_offer_endpoint_matches(monkeypatch):
    media = router()
    calls = []
    speed = 1

    async def kodi(method, params=None):
        nonlocal speed
        calls.append(method)
        if method == "Player.GetActivePlayers":
            return [{"playerid": 4, "type": "video"}]
        if method == "Player.GetItem":
            return {"item": {
                "id": 0, "type": "unknown",
                "file": "https://ozma.lan/api/v1/media/offers/offer-7/content|Cookie=short.ticket",
            }}
        if method == "Player.GetProperties":
            return {
                "time": {"hours": 0, "minutes": 0, "seconds": 3},
                "totaltime": {"hours": 0, "minutes": 0, "seconds": 22},
                "speed": speed,
            }
        if method == "Player.PlayPause":
            speed = 0 if params["play"] is False else 1
            return {"speed": speed}
        raise AssertionError(method)

    monkeypatch.setattr(media, "_kodi", kodi)
    paused = await media.control(
        "pause", offer_id="offer-7",
        expected_content_url="https://ozma.lan/api/v1/media/offers/offer-7/content",
    )
    assert paused["ok"] is True and paused["status"] == "confirmed"
    assert paused["evidence"]["media_type"] == "granted_offer"
    assert paused["evidence"]["offer_id"] == "offer-7"
    assert "Player.PlayPause" in calls

    calls.clear()
    with pytest.raises(MediaRouterError, match="does not match the granted offer"):
        await media.control(
            "resume", offer_id="offer-8",
            expected_content_url="https://ozma.lan/api/v1/media/offers/offer-8/content",
        )
    assert calls == ["Player.GetActivePlayers", "Player.GetItem"]


@pytest.mark.asyncio
async def test_lost_kodi_control_reply_is_unknown_and_not_retried(monkeypatch):
    media = router()
    calls = []

    class Client:
        def __init__(self, **_kwargs):
            pass

        async def __aenter__(self):
            return self

        async def __aexit__(self, *_args):
            return None

        async def post(self, *_args, **_kwargs):
            calls.append(1)
            raise httpx.ReadTimeout("private upstream details")

    monkeypatch.setattr(media_router.httpx, "AsyncClient", Client)
    with pytest.raises(KodiCommandOutcomeUnknown, match="check the receiver before retrying"):
        await media._kodi("Player.Seek", {"playerid": 1, "value": {"time": {"hours": 0, "minutes": 0, "seconds": 15}}})
    assert len(calls) == 1


@pytest.mark.asyncio
async def test_granted_kodi_playback_uses_short_lived_cookie_and_reads_back_exact_endpoint(monkeypatch):
    media = MediaRouter(MediaRouterConfig(
        kodi_url="http://kodi", kodi_user="test", kodi_password="test",
        receiver_content_origin="https://ozma.lan",
    ))
    opened = []

    async def _noop():
        return None

    monkeypatch.setattr(media, "_ensure_tv_on", _noop)
    monkeypatch.setattr(media, "_ensure_kodi_ready", _noop)

    async def kodi(method, params=None):
        if method == "Player.Open":
            opened.append(params["item"]["file"])
            return "OK"
        if method == "Player.GetActivePlayers":
            return [{"playerid": 7, "type": "video"}]
        if method == "Player.GetItem":
            return {"item": {"file": "https://ozma.lan/api/v1/media/offers/offer-1/content"}}
        raise AssertionError(method)

    monkeypatch.setattr(media, "_kodi", kodi)
    result = await media.play_granted_content(
        "https://ozma.lan/api/v1/media/offers/offer-1/content", "header.payload.sig",
        "offer-1",
    )
    assert "|Cookie=ozma_media_content%3Dheader.payload.sig" in opened[0]
    assert result["status"] == "playing"
    assert result["evidence"]["offer_id"] == "offer-1"
    assert "header.payload.sig" not in str(result)


@pytest.mark.asyncio
async def test_granted_kodi_playback_rejects_untrusted_origin_without_opening(monkeypatch):
    media = router()
    opened = []

    async def kodi(method, params=None):
        opened.append(method)
        return "OK"

    monkeypatch.setattr(media, "_kodi", kodi)
    with pytest.raises(MediaRouterError, match="origin is not configured safely"):
        await media.play_granted_content(
            "https://evil.example/api/v1/media/offers/offer-1/content",
            "ticket", "offer-1",
        )
    assert opened == []


@pytest.mark.asyncio
async def test_granted_kodi_playback_rejects_content_url_for_another_offer(monkeypatch):
    media = MediaRouter(MediaRouterConfig(
        kodi_url="http://kodi", kodi_user="test", kodi_password="test",
        receiver_content_origin="https://ozma.lan",
    ))
    opened = []

    async def kodi(method, params=None):
        opened.append(method)
        return "OK"

    monkeypatch.setattr(media, "_kodi", kodi)
    with pytest.raises(MediaRouterError, match="origin is not configured safely"):
        await media.play_granted_content(
            "https://ozma.lan/api/v1/media/offers/other-offer/content",
            "ticket", "requested-offer",
        )
    assert opened == []
