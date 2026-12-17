import httpx
import pytest

from controller import media_router
from controller.media_router import (
    KodiCommandOutcomeUnknown,
    MediaRouter,
    MediaRouterConfig,
    MediaRouterError,
)


def router():
    return MediaRouter(MediaRouterConfig(
        kodi_url="http://kodi", kodi_user="test", kodi_password="test",
    ))


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "body",
    [
        {"jsonrpc": "2.0", "id": 2, "result": {"players": []}},
        {"jsonrpc": "2.0", "id": True, "result": {"players": []}},
        {"jsonrpc": "1.0", "id": 1, "result": {"players": []}},
        {"jsonrpc": "2.0", "id": 1},
        {"jsonrpc": "2.0", "id": 1, "result": {}, "error": {}},
    ],
)
async def test_kodi_rejects_uncorrelated_or_invalid_response_envelopes(monkeypatch, body):
    media = router()

    class Client:
        async def __aenter__(self):
            return self

        async def __aexit__(self, *_args):
            return None

        async def post(self, *_args, **_kwargs):
            return httpx.Response(
                200, json=body, request=httpx.Request("POST", "http://kodi/jsonrpc"),
            )

    monkeypatch.setattr(media_router.httpx, "AsyncClient", lambda **_kwargs: Client())
    with pytest.raises(MediaRouterError, match="uncorrelated|envelope"):
        await media._kodi("Player.GetActivePlayers")


@pytest.mark.asyncio
async def test_kodi_effect_with_uncorrelated_reply_is_unknown_without_retry(monkeypatch):
    media = router()
    calls = 0

    class Client:
        async def __aenter__(self):
            return self

        async def __aexit__(self, *_args):
            return None

        async def post(self, *_args, **_kwargs):
            nonlocal calls
            calls += 1
            return httpx.Response(
                200,
                json={"jsonrpc": "2.0", "id": 99, "result": "OK"},
                request=httpx.Request("POST", "http://kodi/jsonrpc"),
            )

    monkeypatch.setattr(media_router.httpx, "AsyncClient", lambda **_kwargs: Client())
    with pytest.raises(KodiCommandOutcomeUnknown, match="uncorrelated playback reply"):
        await media._kodi("Player.Open", {"item": {"movieid": 5}})
    assert calls == 1


@pytest.mark.asyncio
async def test_kodi_rpc_error_requires_valid_json_rpc_error_object(monkeypatch):
    media = router()

    class Client:
        async def __aenter__(self):
            return self

        async def __aexit__(self, *_args):
            return None

        async def post(self, *_args, **_kwargs):
            return httpx.Response(
                200,
                json={"jsonrpc": "2.0", "id": 1, "error": {"code": "bad", "message": "failure"}},
                request=httpx.Request("POST", "http://kodi/jsonrpc"),
            )

    monkeypatch.setattr(media_router.httpx, "AsyncClient", lambda **_kwargs: Client())
    with pytest.raises(MediaRouterError, match="invalid JSON-RPC error"):
        await media._kodi("Player.GetActivePlayers")
