# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Keep production media runtimes on the single serving FastAPI app."""

import ast
import asyncio
from pathlib import Path
import threading

import pytest

pytestmark = pytest.mark.unit


def test_main_serving_app_receives_both_media_compatibility_runtimes():
    repository_root = Path(__file__).resolve().parents[3]
    tree = ast.parse((repository_root / "controller" / "main.py").read_text())
    app_calls = [
        node for node in ast.walk(tree)
        if isinstance(node, ast.Call)
        and isinstance(node.func, ast.Name)
        and node.func.id == "build_app"
    ]

    assert len(app_calls) == 1
    keyword_names = {keyword.arg for keyword in app_calls[0].keywords}
    assert "media_router_runtime" in keyword_names
    assert "jellyfin_compat_runtime" in keyword_names


def test_catalog_startup_passes_only_sync_worker_arguments(tmp_path, monkeypatch):
    from fastapi.testclient import TestClient

    from controller import media_catalog_runtime
    from controller import media_hls
    from controller.api import build_app
    from controller.auth import AuthConfig
    from controller.media_index import MediaIndex
    from controller.scenarios import ScenarioManager
    from controller.state import AppState
    from controller.stream import StreamManager

    index = MediaIndex(tmp_path / "media.sqlite")
    adapter = object()
    scope = "qualification/viewer"
    principal_user_id = "ozma-viewer"
    runtime = (index, adapter, scope, principal_user_id)
    monkeypatch.setattr(media_catalog_runtime, "configured_runtime", lambda: runtime)
    started = threading.Event()
    received = []

    async def sync_worker(*args):
        received.extend(args)
        started.set()
        await asyncio.Event().wait()

    monkeypatch.setattr(media_catalog_runtime, "run_catalog_sync", sync_worker)
    cleanup_started = threading.Event()
    cleanup_indexes = []

    def cleanup_worker(cleanup_index):
        cleanup_indexes.append(cleanup_index)
        cleanup_started.set()

    monkeypatch.setattr(media_hls, "cleanup_configured_hls_packages", cleanup_worker)
    state = AppState()
    app = build_app(
        state,
        ScenarioManager(tmp_path / "scenarios.json", state),
        streams=StreamManager(state, static_dir=tmp_path / "streams"),
        auth_config=AuthConfig(enabled=False),
    )

    with TestClient(app):
        assert started.wait(timeout=2)
        assert received == [index, adapter, scope]
        assert app.state.media_catalog_runtime == runtime
        assert cleanup_started.wait(timeout=2)
        assert cleanup_indexes == [index]

