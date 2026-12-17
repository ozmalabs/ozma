"""Registration contract for the optional media router plugin."""

import importlib.util
from pathlib import Path
import shutil

import pytest

from controller.plugin_api import PluginContext
from controller import plugin_api


PLUGIN_PATH = (
    Path(__file__).parents[3] / "controller" / "plugins" / "media-router" / "plugin.py"
)


def _load_plugin():
    spec = importlib.util.spec_from_file_location("media_router_plugin_test", PLUGIN_PATH)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def test_plugin_context_rejects_a_second_media_router():
    context = PluginContext()
    router = object()
    context.register_media_router(router)
    assert context.media_router is router
    with pytest.raises(ValueError, match="already registered"):
        context.register_media_router(object())


def test_plugin_registers_router_from_environment(monkeypatch):
    monkeypatch.setenv("OZMA_MEDIA_ROUTER", "1")
    monkeypatch.setenv("OZMA_JELLYFIN_URL", "http://jellyfin")
    monkeypatch.setenv("OZMA_JELLYFIN_API_KEY", "secret")
    context = PluginContext()

    _load_plugin().register(context)

    assert context.media_router is not None
    assert context.media_router.config.jellyfin_enabled


def test_plugin_skips_when_disabled_or_unconfigured(monkeypatch):
    monkeypatch.setenv("OZMA_MEDIA_ROUTER", "off")
    monkeypatch.setenv("OZMA_JELLYFIN_URL", "http://jellyfin")
    monkeypatch.setenv("OZMA_JELLYFIN_API_KEY", "secret")
    disabled = PluginContext()
    _load_plugin().register(disabled)
    assert disabled.media_router is None

    monkeypatch.setenv("OZMA_MEDIA_ROUTER", "1")
    monkeypatch.delenv("OZMA_JELLYFIN_URL")
    monkeypatch.delenv("OZMA_JELLYFIN_API_KEY")
    unconfigured = PluginContext()
    _load_plugin().register(unconfigured)
    assert unconfigured.media_router is None


def test_plugin_manager_loads_media_router_entry_point(tmp_path, monkeypatch):
    plugin_dir = tmp_path / "media-router"
    plugin_dir.mkdir()
    shutil.copy(PLUGIN_PATH, plugin_dir / "plugin.py")
    shutil.copy(PLUGIN_PATH.parent / "manifest.json", plugin_dir / "manifest.json")
    monkeypatch.setattr(plugin_api, "PLUGINS_DIR", tmp_path)
    monkeypatch.setenv("OZMA_MEDIA_ROUTER", "1")
    monkeypatch.setenv("OZMA_JELLYFIN_URL", "http://jellyfin")
    monkeypatch.setenv("OZMA_JELLYFIN_API_KEY", "secret")

    manager = plugin_api.PluginManager()

    assert manager.load_all() == 1
    assert manager.get_plugin("media-router").loaded
    assert manager.context.media_router.config.jellyfin_enabled
