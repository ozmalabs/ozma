# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""MCP server transport, bind and authentication defaults."""
import logging
import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).parent.parent.parent.parent / "controller"))
pytestmark = pytest.mark.unit


def test_default_bind_is_loopback(monkeypatch):
    from mcp_server import resolve_bind

    monkeypatch.delenv("OZMA_MCP_BIND", raising=False)
    assert resolve_bind() == "127.0.0.1"
    monkeypatch.setenv("OZMA_MCP_BIND", "0.0.0.0")
    assert resolve_bind() == "0.0.0.0"


async def test_non_loopback_without_token_refuses_to_listen(monkeypatch, caplog):
    from mcp_server import MCPServer

    monkeypatch.setenv("OZMA_MCP_BIND", "0.0.0.0")
    monkeypatch.delenv("OZMA_MCP_TOKEN", raising=False)
    server = MCPServer()
    with caplog.at_level(logging.ERROR):
        await server.run_sse()
    assert "refusing to bind" in caplog.text
    assert "OZMA_MCP_TOKEN" in caplog.text


async def test_bearer_token_required_and_accepted(monkeypatch):
    from aiohttp.test_utils import TestClient, TestServer

    from mcp_server import MCPServer, create_sse_app

    monkeypatch.setenv("OZMA_MCP_TOKEN", "secret-token")
    app = create_sse_app(MCPServer())

    async with TestClient(TestServer(app)) as client:
        message = {"jsonrpc": "2.0", "id": 1, "method": "ping"}
        denied = await client.post("/message", json=message)
        assert denied.status == 401

        accepted = await client.post(
            "/message",
            json=message,
            headers={"Authorization": "Bearer secret-token"},
        )
        assert accepted.status == 200
        assert (await accepted.json())["result"] == {}


async def test_cors_is_allowlisted_not_wildcard(monkeypatch):
    from aiohttp.test_utils import TestClient, TestServer

    from mcp_server import MCPServer, create_sse_app

    monkeypatch.delenv("OZMA_MCP_TOKEN", raising=False)
    monkeypatch.setenv("OZMA_MCP_CORS_ORIGINS", "https://ok.example")
    app = create_sse_app(MCPServer())
    message = {"jsonrpc": "2.0", "id": 1, "method": "ping"}

    async with TestClient(TestServer(app)) as client:
        allowed = await client.post(
            "/message", json=message, headers={"Origin": "https://ok.example"}
        )
        assert allowed.headers["Access-Control-Allow-Origin"] == "https://ok.example"

        denied = await client.post(
            "/message", json=message, headers={"Origin": "https://evil.example"}
        )
        assert "Access-Control-Allow-Origin" not in denied.headers


async def test_stdio_layer_exposes_same_tool_registry():
    from mcp_server import MCPServer

    server = MCPServer()
    response = await server.handle_message(
        {"jsonrpc": "2.0", "id": 1, "method": "tools/list"}
    )
    names = {tool["name"] for tool in response["result"]["tools"]}
    assert names == {tool["name"] for tool in server._get_tools()}
    assert {"ozma_control", "ozma_list_nodes", "ozma_scenarios"} <= names


def test_cors_origins_parse_allowlist(monkeypatch):
    from mcp_server import mcp_cors_origins

    monkeypatch.delenv("OZMA_MCP_CORS_ORIGINS", raising=False)
    assert mcp_cors_origins() == []
    monkeypatch.setenv("OZMA_MCP_CORS_ORIGINS", "https://a.example, https://b.example")
    assert mcp_cors_origins() == ["https://a.example", "https://b.example"]
