# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""
Plugin / extension API — third-party extensions without forking.

Plugins can add:
  - Control surface drivers (new input devices)
  - Screen drivers (new display outputs)
  - Overlay sources (new video sources)
  - Metric sources (new data providers)
  - Automation commands (new DSL commands)
  - Widget types (new screen widgets)
  - Widget packs (new visual themes)
  - Description packs (new sensor personality)
  - Wallpaper sources (new background providers)
  - Export targets (new monitoring integrations)
  - Service filters (scoped proxy plugins for content sharing)

Plugin structure (controller/plugins/{plugin_id}/):
  manifest.json     — metadata, capabilities, entry point
  plugin.py         — Python module loaded at startup
  requirements.txt  — Python dependencies (optional)
  static/           — web assets (optional)
  README.md         — documentation

manifest.json:
  {
    "id": "my-plugin",
    "name": "My Custom Plugin",
    "version": "1.0.0",
    "author": "community",
    "description": "Adds XYZ capability",
    "entry_point": "plugin.py",
    "capabilities": ["control_surface", "metric_source"],
    "ozma_min_version": "1.0.0"
  }

Plugin entry point (plugin.py):
  def register(ozma):
      # ozma is the plugin context with access to all subsystems
      ozma.register_control_surface(MyCustomSurface())
      ozma.register_metric_source("my-metrics", my_collector)
      ozma.register_automation_command("my-command", my_handler)
"""

from __future__ import annotations

import importlib.util
import json
import logging
import sys
from dataclasses import dataclass, field, fields
from pathlib import Path
from typing import Any

log = logging.getLogger("ozma.plugins")

PLUGINS_DIR = Path(__file__).parent / "plugins"


@dataclass
class PluginManifest:
    """Plugin metadata."""
    id: str
    name: str
    version: str = "1.0.0"
    author: str = ""
    description: str = ""
    entry_point: str = "plugin.py"
    capabilities: list[str] = field(default_factory=list)
    ozma_min_version: str = "1.0.0"
    enabled: bool = True
    loaded: bool = False
    error: str = ""

    def to_dict(self) -> dict[str, Any]:
        return {
            "id": self.id, "name": self.name, "version": self.version,
            "author": self.author, "description": self.description,
            "capabilities": self.capabilities,
            "enabled": self.enabled, "loaded": self.loaded,
            "error": self.error,
        }


class ServiceFilter:
    """Base class for service proxy filters.

    Service filters sit in the proxy pipeline and provide scoped access
    to backend services.  A Jellyfin filter, for example, maps an Ozma
    share grant to a Jellyfin user with access to only the granted libraries.

    Subclass this and register via ``ozma.register_service_filter()``.
    """

    service_type: str = ""  # "jellyfin", "immich", "gitea", etc.

    async def filter_request(self, request: Any, service: Any,
                             grant: Any | None = None) -> Any:
        """Modify or reject a request before it reaches the backend.

        Return the (possibly modified) request to continue proxying,
        or return a ``Response`` to short-circuit.
        """
        return request

    async def filter_response(self, response: Any, service: Any,
                              grant: Any | None = None) -> Any:
        """Modify a response before it reaches the client."""
        return response

    async def setup_backend_access(self, service: Any, grant: Any) -> dict:
        """Create or configure a scoped user/token on the backend for this grant.

        Called when a new share grant is created.  Returns metadata that
        the filter stores (e.g. backend user ID, auth token).

        Override in subclasses.
        """
        return {}

    async def teardown_backend_access(self, service: Any, grant: Any,
                                       metadata: dict) -> None:
        """Remove the backend user/token when a grant is revoked.

        Override in subclasses.
        """
        pass


class PluginContext:
    """
    Context object passed to plugins during registration.

    Provides access to ozma subsystems for extending functionality.
    """

    def __init__(self) -> None:
        self._control_surfaces: list[Any] = []
        self._metric_sources: list[tuple[str, Any]] = []
        self._automation_commands: dict[str, Any] = {}
        self._overlay_sources: list[Any] = []
        self._screen_drivers: list[Any] = []
        self._export_targets: list[Any] = []
        self._service_filters: dict[str, ServiceFilter] = {}  # service_type → filter
        self._media_router: Any | None = None

    def register_control_surface(self, surface: Any) -> None:
        self._control_surfaces.append(surface)

    def register_metric_source(self, source_id: str, collector: Any) -> None:
        self._metric_sources.append((source_id, collector))

    def register_automation_command(self, command: str, handler: Any) -> None:
        self._automation_commands[command] = handler

    def register_overlay_source(self, source: Any) -> None:
        self._overlay_sources.append(source)

    def register_screen_driver(self, driver: Any) -> None:
        self._screen_drivers.append(driver)

    def register_export_target(self, target: Any) -> None:
        self._export_targets.append(target)

    def register_service_filter(self, filter: ServiceFilter) -> None:
        """Register a scoped proxy filter for a service type."""
        self._service_filters[filter.service_type] = filter
        log.info("Registered service filter: %s", filter.service_type)

    def register_media_router(self, media_router: Any) -> None:
        """Register the media source/receiver adapter supplied by a plugin."""
        if self._media_router is not None:
            raise ValueError("A media router is already registered")
        self._media_router = media_router

    @property
    def media_router(self) -> Any | None:
        return self._media_router

    def get_service_filter(self, service_type: str) -> ServiceFilter | None:
        """Look up a service filter by type."""
        return self._service_filters.get(service_type)


class PluginManager:
    """
    Loads and manages plugins from the plugins/ directory.
    """

    def __init__(self) -> None:
        self._plugins: dict[str, PluginManifest] = {}
        self._context = PluginContext()

    @property
    def context(self) -> PluginContext:
        return self._context

    def load_all(self) -> int:
        """Load all plugins from the plugins/ directory."""
        if not PLUGINS_DIR.exists():
            PLUGINS_DIR.mkdir(parents=True, exist_ok=True)
            return 0

        count = 0
        for plugin_dir in sorted(PLUGINS_DIR.iterdir()):
            if not plugin_dir.is_dir():
                continue
            manifest_path = plugin_dir / "manifest.json"
            if not manifest_path.exists():
                continue

            try:
                data = json.loads(manifest_path.read_text())
                manifest_fields = {item.name for item in fields(PluginManifest)}
                manifest = PluginManifest(**{
                    key: value for key, value in data.items()
                    if key in manifest_fields
                })
                manifest.id = manifest.id or plugin_dir.name

                if not manifest.enabled:
                    self._plugins[manifest.id] = manifest
                    continue

                # Load the plugin module
                entry = plugin_dir / manifest.entry_point
                if entry.exists():
                    spec = importlib.util.spec_from_file_location(
                        f"ozma_plugin_{manifest.id}", str(entry)
                    )
                    if spec and spec.loader:
                        module = importlib.util.module_from_spec(spec)
                        sys.modules[f"ozma_plugin_{manifest.id}"] = module
                        spec.loader.exec_module(module)

                        # Call register() if it exists
                        if hasattr(module, "register"):
                            module.register(self._context)

                        manifest.loaded = True
                        count += 1
                        log.info("Plugin loaded: %s v%s (%s)",
                                 manifest.name, manifest.version,
                                 ", ".join(manifest.capabilities))

                self._plugins[manifest.id] = manifest

            except Exception as e:
                log.warning("Failed to load plugin %s: %s", plugin_dir.name, e)
                if plugin_dir.name not in self._plugins:
                    self._plugins[plugin_dir.name] = PluginManifest(
                        id=plugin_dir.name, name=plugin_dir.name,
                        error=str(e), loaded=False,
                    )

        return count

    def list_plugins(self) -> list[dict]:
        return [p.to_dict() for p in self._plugins.values()]

    def get_plugin(self, plugin_id: str) -> PluginManifest | None:
        return self._plugins.get(plugin_id)

    def enable_plugin(self, plugin_id: str) -> bool:
        p = self._plugins.get(plugin_id)
        if p:
            p.enabled = True
            return True
        return False

    def disable_plugin(self, plugin_id: str) -> bool:
        p = self._plugins.get(plugin_id)
        if p:
            p.enabled = False
            return True
        return False
