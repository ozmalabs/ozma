# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Integration and unit tests for the kernel-style Controller ComponentManager."""

from __future__ import annotations

import hashlib
import json
from pathlib import Path
from typing import Any

import pytest
from fastapi.testclient import TestClient

from component_manager import (
    CORE_ABI_VERSION,
    ComponentManager,
    ComponentPolicy,
)

pytestmark = pytest.mark.unit


@pytest.fixture(autouse=True)
def _isolate_mesh_config(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    """Keep build_app from writing controller/mesh_network.json in the repo."""
    import mesh_network

    monkeypatch.setattr(mesh_network, "CONFIG_PATH", tmp_path / "mesh_network.json")


def _write_component(
    comp_dir: Path,
    *,
    comp_id: str,
    version: str,
    code: str,
    core_abi: int = CORE_ABI_VERSION,
    origin: str = "third-party",
    publisher: str = "Acme Plugins",
    capabilities: list[str] | None = None,
    requires: list[dict[str, Any]] | None = None,
    sha256: str | None = "AUTO",
) -> Path:
    comp_dir.mkdir(parents=True, exist_ok=True)
    entrypoint_path = comp_dir / "component.py"
    entrypoint_path.write_text(code, encoding="utf-8")

    digest = hashlib.sha256(entrypoint_path.read_bytes()).hexdigest()
    manifest: dict[str, Any] = {
        "id": comp_id,
        "version": version,
        "core_abi": core_abi,
        "core_version_min": "0.1.0",
        "origin": origin,
        "publisher": publisher,
        "capabilities": capabilities if capabilities is not None else ["metrics.read"],
        "requires": requires if requires is not None else [],
        "entrypoint": "component.py",
    }
    if sha256 == "AUTO":
        manifest["sha256"] = digest
    elif sha256 is not None:
        manifest["sha256"] = sha256

    (comp_dir / "manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
    return comp_dir


def _build_test_client(
    tmp_path: Path,
    *,
    policy: ComponentPolicy | None = None,
) -> tuple[TestClient, ComponentManager]:
    from api import build_app
    from auth import AuthConfig
    from scenarios import ScenarioManager
    from state import AppState
    from stream import StreamManager

    state = AppState()
    streams = StreamManager(state, static_dir=tmp_path / "streams")
    scenarios = ScenarioManager(tmp_path / "scenarios.json", state)
    manager = ComponentManager(policy=policy)
    app = build_app(
        state,
        scenarios,
        streams=streams,
        auth_config=AuthConfig(enabled=False),
        component_manager=manager,
    )
    return TestClient(app), manager


def test_load_third_party_component_and_hot_update_with_rollback(tmp_path: Path) -> None:
    policy = ComponentPolicy(
        allow_third_party=True,
        require_sha256_for_third_party=True,
        allowed_third_party_capabilities=frozenset({"metrics.read", "routes.http"}),
    )
    client, _manager = _build_test_client(tmp_path, policy=policy)

    initial_list = client.get("/api/v1/components")
    assert initial_list.status_code == 200
    boot_id = initial_list.json()["core_boot_id"]
    assert initial_list.json()["components"] == []

    # 1. Load v1.0.0 third-party component from a temp directory
    v1_dir = _write_component(
        tmp_path / "acme_v1",
        comp_id="acme-telemetry",
        version="1.0.0",
        capabilities=["metrics.read", "routes.http"],
        code="""
from fastapi import Body

UNREGISTER_EVENTS = []

def register(ctx):
    @ctx.router.get("/info")
    def get_info():
        return {"component": ctx.component_id, "version": "1.0.0", "boot_id": ctx.core_boot_id}

    @ctx.router.post("/echo")
    def echo(payload: dict = Body(...)):
        return {"version": "1.0.0", "echo": payload}

def health_check(ctx):
    return True

def unregister(ctx):
    UNREGISTER_EVENTS.append(ctx.version)
""",
    )

    load_resp = client.post("/api/v1/components/load", json={"path": str(v1_dir)})
    assert load_resp.status_code == 201, load_resp.text
    assert load_resp.json()["core_boot_id"] == boot_id
    assert load_resp.json()["component"]["id"] == "acme-telemetry"
    assert load_resp.json()["component"]["version"] == "1.0.0"

    # Invoke live extension routes
    ext_get = client.get("/api/v1/components/ext/acme-telemetry/info")
    assert ext_get.status_code == 200
    assert ext_get.json() == {
        "component": "acme-telemetry",
        "version": "1.0.0",
        "boot_id": boot_id,
    }

    ext_post = client.post("/api/v1/components/ext/acme-telemetry/echo", json={"ping": 42})
    assert ext_post.status_code == 200
    assert ext_post.json() == {"version": "1.0.0", "echo": {"ping": 42}}

    # 2. Hot-update 1.0.0 -> 1.1.0 without restarting core
    v2_dir = _write_component(
        tmp_path / "acme_v1_1",
        comp_id="acme-telemetry",
        version="1.1.0",
        capabilities=["metrics.read", "routes.http"],
        code="""
def register(ctx):
    @ctx.router.get("/info")
    def get_info():
        return {"component": ctx.component_id, "version": "1.1.0", "boot_id": ctx.core_boot_id}

def health_check(ctx):
    return True
""",
    )

    upd_resp = client.post(
        "/api/v1/components/acme-telemetry/update",
        json={"path": str(v2_dir)},
    )
    assert upd_resp.status_code == 200, upd_resp.text
    assert upd_resp.json()["core_boot_id"] == boot_id
    assert upd_resp.json()["component"]["version"] == "1.1.0"
    assert upd_resp.json()["component"]["generation"] == 2

    # Live route immediately serves 1.1.0 with unchanged core_boot_id
    ext_v2 = client.get("/api/v1/components/ext/acme-telemetry/info")
    assert ext_v2.status_code == 200
    assert ext_v2.json()["version"] == "1.1.0"
    assert ext_v2.json()["boot_id"] == boot_id

    # 3. Failed 1.2.0 update (health_check returns False) rolls back cleanly to 1.1.0
    v3_bad_dir = _write_component(
        tmp_path / "acme_v1_2_bad",
        comp_id="acme-telemetry",
        version="1.2.0",
        capabilities=["metrics.read", "routes.http"],
        code="""
def register(ctx):
    @ctx.router.get("/info")
    def get_info():
        return {"component": ctx.component_id, "version": "1.2.0"}

def health_check(ctx):
    return False
""",
    )

    bad_upd = client.post(
        "/api/v1/components/acme-telemetry/update",
        json={"path": str(v3_bad_dir)},
    )
    assert bad_upd.status_code == 422

    # Active version is still 1.1.0 and live route still returns 1.1.0
    modinfo = client.get("/api/v1/components/acme-telemetry")
    assert modinfo.status_code == 200
    assert modinfo.json()["core_boot_id"] == boot_id
    assert modinfo.json()["component"]["version"] == "1.1.0"

    ext_after_rollback = client.get("/api/v1/components/ext/acme-telemetry/info")
    assert ext_after_rollback.status_code == 200
    assert ext_after_rollback.json()["version"] == "1.1.0"


def test_rejects_incompatible_abi_tampered_sha256_and_disallowed_capability(
    tmp_path: Path,
) -> None:
    policy = ComponentPolicy(
        allow_third_party=True,
        require_sha256_for_third_party=True,
        allowed_third_party_capabilities=frozenset({"metrics.read"}),
    )
    client, _manager = _build_test_client(tmp_path, policy=policy)

    # Incompatible core_abi
    bad_abi_dir = _write_component(
        tmp_path / "bad_abi",
        comp_id="bad-abi",
        version="1.0.0",
        core_abi=CORE_ABI_VERSION + 99,
        code="def register(ctx):\n    pass\n",
    )
    resp_abi = client.post("/api/v1/components/load", json={"path": str(bad_abi_dir)})
    assert resp_abi.status_code == 422
    assert resp_abi.json()["detail"]["code"] == "component_abi_incompatible"

    # Tampered SHA-256
    tampered_dir = _write_component(
        tmp_path / "tampered",
        comp_id="tampered-mod",
        version="1.0.0",
        code="def register(ctx):\n    pass\n",
    )
    (tampered_dir / "component.py").write_text(
        "def register(ctx):\n    raise RuntimeError('pwned')\n",
        encoding="utf-8",
    )
    resp_sha = client.post("/api/v1/components/load", json={"path": str(tampered_dir)})
    assert resp_sha.status_code == 403
    assert resp_sha.json()["detail"]["code"] == "component_integrity_error"

    # Disallowed third-party capability
    bad_cap_dir = _write_component(
        tmp_path / "bad_cap",
        comp_id="bad-cap",
        version="1.0.0",
        capabilities=["kernel.raw_exec"],
        code="def register(ctx):\n    pass\n",
    )
    resp_cap = client.post("/api/v1/components/load", json={"path": str(bad_cap_dir)})
    assert resp_cap.status_code == 403
    assert resp_cap.json()["detail"]["code"] == "component_policy_violation"


def test_dependency_refcounting_blocks_unload_until_dependent_unloaded(
    tmp_path: Path,
) -> None:
    client, _manager = _build_test_client(tmp_path)

    base_dir = _write_component(
        tmp_path / "base_bus",
        comp_id="base-bus",
        version="1.0.0",
        origin="in-tree",
        sha256=None,
        code="def register(ctx):\n    ctx.register_capability('bus', lambda: 'ok')\n",
    )
    dep_dir = _write_component(
        tmp_path / "sensor_ext",
        comp_id="sensor-ext",
        version="1.0.0",
        requires=[{"id": "base-bus", "min_version": "1.0.0"}],
        code="def register(ctx):\n    pass\n",
    )

    assert client.post("/api/v1/components/load", json={"path": str(base_dir)}).status_code == 201
    assert client.post("/api/v1/components/load", json={"path": str(dep_dir)}).status_code == 201

    base_info = client.get("/api/v1/components/base-bus").json()["component"]
    assert base_info["refcount"] == 1
    assert base_info["dependents"] == ["sensor-ext"]

    # rmmod while dependent is loaded -> 409 Conflict
    blocked_unload = client.post("/api/v1/components/base-bus/unload")
    assert blocked_unload.status_code == 409
    assert blocked_unload.json()["detail"]["code"] == "component_in_use"

    # Unload dependent first, then base-bus succeeds
    assert client.post("/api/v1/components/sensor-ext/unload").status_code == 200
    assert client.get("/api/v1/components/base-bus").json()["component"]["refcount"] == 0

    ok_unload = client.post("/api/v1/components/base-bus/unload")
    assert ok_unload.status_code == 200
    assert ok_unload.json()["unloaded"] == "base-bus"
    assert client.get("/api/v1/components/base-bus").status_code == 404
