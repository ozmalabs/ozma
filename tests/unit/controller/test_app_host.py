# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""App-host ownership through the real controller and browser publisher."""

import json
import os
import secrets
import socket
import subprocess
import sys
import time
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from threading import Thread
from types import SimpleNamespace

import httpx
import pytest
import uvicorn
from fastapi.testclient import TestClient

from api import build_app
from auth import AuthConfig, create_jwt
from scenarios import ScenarioManager
from state import AppState
from transport import IdentityKeyPair


INGEST = "/api/v1/app-host/instances"
APP = "/api/v1/apps/browser-scene"
FRAME = f"{APP}/remote-display-ir"
SCENE = Path(__file__).resolve().parents[3] / "ozma-protocol/examples/browser-scene"


def _app(tmp_path, **kwargs):
    state = AppState()
    return build_app(state, ScenarioManager(tmp_path / "scenarios.json", state), **kwargs)


def _configure(monkeypatch):
    publishers = [
        {"host": {"scope": "test", "resource_id": host}, "app_id": app_id, "token": secrets.token_urlsafe(32)}
        for host, app_id in (("host-a", "browser-scene"), ("host-b", "browser-scene"), ("host-a", "disk-analyzer"))
    ]
    monkeypatch.setenv("OZMA_APP_HOST_PUBLISHERS", json.dumps(publishers))
    return publishers


def _auth(token):
    return {"Authorization": f"Bearer {token}"}


def _selectors(instance):
    return {
        "host_scope": instance["host"]["scope"],
        "host_resource_id": instance["host"]["resource_id"],
        "instance_id": instance["instance_id"],
    }


def _snapshot(revision=1, value=4):
    return {"revision": revision, "nodes": [{"id": "scroll", "label": "Scroll", "value": value}]}


def test_opt_in_disabled_and_invalid_config(monkeypatch, tmp_path):
    monkeypatch.delenv("OZMA_APP_HOST_PUBLISHERS", raising=False)
    assert TestClient(_app(tmp_path)).post(INGEST, json=_snapshot()).status_code == 404
    publishers = _configure(monkeypatch)
    publishers[1]["token"] = publishers[0]["token"]
    monkeypatch.setenv("OZMA_APP_HOST_PUBLISHERS", json.dumps(publishers))
    with pytest.raises(ValueError, match="^invalid OZMA_APP_HOST_PUBLISHERS configuration$"):
        _app(tmp_path)


def test_owner_scope_revisions_and_retirement(monkeypatch, tmp_path):
    a, b, other_app = _configure(monkeypatch)
    key = IdentityKeyPair.generate()
    client = TestClient(_app(tmp_path, auth_config=AuthConfig(enabled=True), mesh_ca=SimpleNamespace(controller_keypair=key)))
    admin = _auth(create_jwt(key, ["admin"]))
    owner = _auth(a["token"])
    assert client.post("/api/v1/apps", headers=admin, json={"app_id": a["app_id"]}).status_code == 201
    assert client.post(INGEST, json=_snapshot()).status_code == 401
    assert client.post(INGEST, headers=admin, json=_snapshot()).status_code == 401
    assert client.post(INGEST, headers=owner, json={**_snapshot(), "host": b["host"]}).status_code == 422
    assert client.post(INGEST, headers=owner, json={**_snapshot(), "instance_id": "caller-chosen"}).status_code == 422
    unsafe = _snapshot()
    unsafe["nodes"][0]["control_action"] = {"action": "media.play"}
    assert client.post(INGEST, headers=owner, json=unsafe).status_code == 422
    assert client.post(INGEST, headers=owner, content=b"x" * 65537).status_code == 413

    created = client.post(INGEST, headers=owner, json=_snapshot())
    assert created.status_code == 201, created.text
    instance = created.json()
    assert instance["host"] == a["host"] and instance["app_id"] == a["app_id"]
    another = client.post(INGEST, headers=owner, json=_snapshot(value=38)).json()
    assert another["instance_id"] != instance["instance_id"]
    url = f"{INGEST}/{instance['instance_id']}"
    assert client.get(FRAME, headers=owner, params=_selectors(instance)).status_code == 401
    for wrong in (b, other_app):
        headers = _auth(wrong["token"])
        assert client.put(url, headers=headers, json=_snapshot(2, 90)).status_code == 404
        assert client.delete(url, headers=headers).status_code == 204
    assert client.put(url, headers=owner, json=_snapshot(2, 5)).status_code == 200
    assert client.put(url, headers=owner, json=_snapshot(1, 90)).status_code == 409
    frame = client.get(FRAME, headers=admin, params=_selectors(instance)).json()
    assert frame["nodes"] == [{"id": "scroll", "label": "Scroll", "value": 5, "role": "text"}]
    assert not frame["interactive"] and frame["fabric_bindings"] == []
    assert client.get(FRAME, headers=admin, params=_selectors(another)).json()["nodes"][0]["value"] == 38
    assert client.delete(url, headers=owner).status_code == 204
    assert client.put(url, headers=owner, json=_snapshot(3, 90)).status_code == 404
    assert client.get(FRAME, headers=admin, params=_selectors(instance)).status_code == 404


def test_live_browser_publisher(monkeypatch, tmp_path):
    playwright = pytest.importorskip("playwright.sync_api")
    with playwright.sync_playwright() as service:
        if not Path(service.chromium.executable_path).exists():
            pytest.skip("Playwright Chromium is not installed")
    owner, *_ = _configure(monkeypatch)
    app = _app(tmp_path)
    site_root = tmp_path / "browser-scene"
    site_root.mkdir()
    (site_root / "producer.js").write_bytes((SCENE / "producer.js").read_bytes())
    # Add a browser scroll to the fixture shell; all observations still come from its real producer.
    (site_root / "index.html").write_text((SCENE / "index.html").read_text().replace("</body>", """
        <script>
        window.addEventListener('ozma-scene', ({detail}) => {
            if (detail.type === 'scene_commit' && detail.commit.revision === 1) {
                document.querySelector('#stage').scrollTop = Number(new URLSearchParams(location.search).get('offset'));
            }
        });
        </script></body>
    """))
    with socket.socket() as listener, ThreadingHTTPServer(
        ("127.0.0.1", 0), partial(SimpleHTTPRequestHandler, directory=site_root),
    ) as site:
        listener.bind(("127.0.0.1", 0))
        server = uvicorn.Server(uvicorn.Config(app, log_level="error"))
        api_thread = Thread(target=server.run, kwargs={"sockets": [listener]}, daemon=True)
        site_thread = Thread(target=site.serve_forever, daemon=True)
        api_thread.start()
        site_thread.start()
        processes = []
        try:
            deadline = time.monotonic() + 10
            while not server.started and time.monotonic() < deadline:
                time.sleep(0.03)
            assert server.started
            controller = f"http://127.0.0.1:{listener.getsockname()[1]}"
            with httpx.Client(base_url=controller) as client:
                assert client.post(INGEST, json=_snapshot()).status_code == 401
                assert client.post("/api/v1/apps", json={"app_id": owner["app_id"]}).status_code == 201
                instances = []
                for offset in (60, 215):
                    with (tmp_path / f"publisher-{offset}.log").open("w+") as output:
                        env = {k: v for k, v in os.environ.items() if k != "OZMA_APP_HOST_PUBLISHERS"}
                        env["OZMA_APP_HOST_TOKEN"] = owner["token"]
                        process = subprocess.Popen([
                            sys.executable, str(SCENE / "publish_app.py"), "--headless", "--controller", controller,
                            "--page", f"http://127.0.0.1:{site.server_port}/?offset={offset}",
                        ], env=env, stdout=output, stderr=output)
                        processes.append(process)
                        deadline = time.monotonic() + 15
                        line = ""
                        while not line and process.poll() is None and time.monotonic() < deadline:
                            output.seek(0)
                            line = output.readline()
                            if not line:
                                time.sleep(0.05)
                        assert line, "browser publisher did not publish its instance"
                        instances.append(json.loads(line))
                assert instances[0] != instances[1]

                def observed(instance, binding_id=None):
                    params = _selectors(instance)
                    if binding_id is not None:
                        params["binding_id"] = binding_id
                    response = client.get(FRAME, params=params)
                    assert response.status_code == 200, response.text
                    frame = response.json()
                    return frame, {node["id"]: node["value"] for node in frame["nodes"]}

                snapshots = [observed(instance)[1] for instance in instances]
                assert [snapshot["scroll"] for snapshot in snapshots] == [60, 215]
                assert snapshots[0]["placement"] != snapshots[1]["placement"]
                # Binding and reconnect exercise the same IDs returned by the publisher API.
                instance = instances[0]
                window = {"instance": instance, "window_id": "main"}
                values = []
                for display in ("a", "b"):
                    binding = {"window": window, "binding_id": display, "display_id": display,
                               "receiver": {"scope": "test", "resource_id": display}}
                    assert client.put(f"{FRAME}/bindings", json=binding).status_code == 200
                    frame, snapshot = observed(instance, display)
                    assert frame["graph"]["nodes"][1]["presentation_binding"] == binding
                    assert snapshot["scroll"] == 60
                    values.append(frame["graph"]["nodes"][1]["id"])
                assert values[0] == values[1]
                old_binding = {**_selectors(instance), "binding_id": "a"}
                assert client.delete(f"{FRAME}/bindings", params=old_binding).status_code == 204
                assert client.get(FRAME, params=old_binding).status_code == 404
                deadline = time.monotonic() + 5
                while snapshot["video_frame"] <= snapshots[0]["video_frame"] and time.monotonic() < deadline:
                    time.sleep(0.05)
                    _, snapshot = observed(instance, "b")
                assert snapshot["video_frame"] > snapshots[0]["video_frame"]
                assert snapshot["scroll"] == 60
                processes[0].terminate()
                assert processes[0].wait(timeout=10) == 0
                assert client.get(FRAME, params=_selectors(instance)).status_code == 404
                assert observed(instances[1])[1]["scroll"] == 215
        finally:
            for process in processes:
                if process.poll() is None:
                    process.terminate()
            for process in processes:
                try:
                    process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()
            server.should_exit = True
            site.shutdown()
            api_thread.join(timeout=5)
            site_thread.join(timeout=5)
