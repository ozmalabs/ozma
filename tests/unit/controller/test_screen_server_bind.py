# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Screen WebSocket server bind defaults and registration token auth."""
import json
import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).parent.parent.parent.parent / "controller"))
pytestmark = pytest.mark.unit


class FakeWebSocket:
    def __init__(self, messages=()):
        self._messages = list(messages)
        self.sent = []
        self.closed = None

    def __aiter__(self):
        self._iterator = iter(self._messages)
        return self

    async def __anext__(self):
        try:
            return next(self._iterator)
        except StopIteration:
            raise StopAsyncIteration

    async def send(self, message):
        self.sent.append(message)

    async def close(self, code=1000, reason=""):
        self.closed = (code, reason)


def test_default_bind_is_loopback(monkeypatch):
    from screen_server import resolve_bind

    monkeypatch.delenv("OZMA_SCREEN_BIND", raising=False)
    assert resolve_bind() == "127.0.0.1"
    monkeypatch.setenv("OZMA_SCREEN_BIND", "0.0.0.0")
    assert resolve_bind() == "0.0.0.0"


async def test_non_loopback_without_token_refuses_to_listen(monkeypatch, caplog):
    from screen_server import ScreenWebSocketServer

    monkeypatch.setenv("OZMA_SCREEN_BIND", "0.0.0.0")
    monkeypatch.delenv("OZMA_SCREEN_TOKEN", raising=False)
    server = ScreenWebSocketServer(object())
    with caplog.at_level("ERROR"):
        await server.start()
    assert server._server is None
    assert "OZMA_SCREEN_TOKEN" in caplog.text


async def test_bad_registration_token_is_rejected(monkeypatch):
    from screen_server import ScreenWebSocketServer

    monkeypatch.setenv("OZMA_SCREEN_TOKEN", "secret")
    ws = FakeWebSocket([
        json.dumps({"type": "register", "device_id": "bad", "token": "wrong"}),
    ])
    server = ScreenWebSocketServer(object())
    await server._handle_client(ws)

    assert ws.closed is not None
    assert ws.closed[0] == 4001


async def test_good_registration_token_in_path_is_accepted(monkeypatch):
    from screen_server import ScreenWebSocketServer

    monkeypatch.setenv("OZMA_SCREEN_TOKEN", "secret")
    ws = FakeWebSocket([])
    server = ScreenWebSocketServer(object())
    await server._handle_client(ws, path="/?token=secret")
    assert ws.closed is None
