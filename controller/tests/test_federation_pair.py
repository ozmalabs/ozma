import json
import os
import stat
import time
from concurrent.futures import ThreadPoolExecutor
from unittest.mock import Mock

import pytest
from fastapi import FastAPI, HTTPException
from fastapi.testclient import TestClient

try:
    from controller import federation_pair as pair
except ModuleNotFoundError:
    import federation_pair as pair


BASE = "/api/v1/federation/pair"


@pytest.fixture
def setup(tmp_path, monkeypatch):
    config = tmp_path / "pair.json"
    handoff = tmp_path / "receiver.json"
    tmp_path.chmod(0o700)
    config.write_text(json.dumps({
        "target": "target", "origin": "http://10.1.2.3:17385", "client": "viewer",
        "window": "fake0", "camera": "fake1", "expires_at": int(time.time()) + 600,
        "credentials": ["share.firstSecret", "camera.otherSecret"],
    }))
    config.chmod(0o600)
    monkeypatch.setenv("OZMA_FEDERATION_PAIR_FILE", str(config))
    monkeypatch.setenv("OZMA_FEDERATION_HANDOFF_FILE", str(handoff))
    conn = Mock()
    monkeypatch.setattr(pair.http.client, "HTTPConnection", Mock(return_value=conn))

    def admin(request):
        if request.headers.get("authorization") != "admin":
            raise HTTPException(403)

    app = FastAPI()
    app.include_router(pair.build_router(admin))
    with TestClient(app, headers={"authorization": "admin"}) as client:
        yield client, config, handoff, conn


def reply(state, status=200):
    response = Mock(status=status)
    response.read.return_value = json.dumps({
        "session": {"id": "sess-1", "state": state, "resume_token": "privateResume"},
        "offer": {"session_id": "sess-1", "token": "privateOffer"},
        "transport": {"certificate_der_base64": "privateTransport"},
    }).encode()
    return response


def test_lifecycle(setup, caplog):
    client, _, handoff, conn = setup
    conn.getresponse.side_effect = [reply("pending_consent", 201), reply("preparing"),
                                    reply("streaming"), reply("ended")]
    offered = client.get(BASE).json()
    assert set(offered) == {"available", "revision", "target", "window", "camera", "expires_at", "state"}
    body = {"revision": offered["revision"]}
    for action, expected in [("request", "pending"), (None, "approved"), ("start", "active"), ("stop", "ended")]:
        result = client.post(f"{BASE}/{action}", json=body) if action else client.get(BASE)
        assert result.json() == {**offered, "session_id": "sess-1", "state": expected}
        assert "no-store" in result.headers["cache-control"]
        if action == "request":
            assert client.post(BASE + "/start", json=body).status_code == 409
        if action == "start":
            assert stat.S_IMODE(handoff.stat().st_mode) == 0o600
            data = json.loads(handoff.read_text())
            assert set(data) == {"offer", "transport"}
            assert data["offer"]["token"] == "privateOffer"
        else:
            assert not handoff.exists()
    calls = conn.request.call_args_list
    assert [c.args[:2] for c in calls] == [
        ("POST", "/api/v1/sessions"), ("GET", "/api/v1/sessions/sess-1"),
        ("POST", "/api/v1/sessions/sess-1/start"), ("POST", "/api/v1/sessions/sess-1/stop"),
    ]
    for call in calls:
        assert call.args[3]["Authorization"] == "Bearer share.firstSecret"
        assert call.args[3]["X-Ozma-Required-Grant"] == "camera.otherSecret"
    spec = json.loads(calls[0].args[2])
    assert "input" not in spec and "audio" not in spec and spec["client_id"] == "viewer"
    assert spec["tracks"] == [{"track_id": "window", "kind": "capture", "source_id": "fake0"},
                              {"track_id": "camera", "kind": "capture", "source_id": "fake1"}]
    assert "Secret" not in caplog.text and "privateOffer" not in caplog.text


@pytest.mark.parametrize("origin", ["http://127.0.0.1:17385", "http://10.1.2.3:17385/",
                                    "http://10.1.2.3:17385@other", "http://10.1.2.300:17385",
                                    "https://10.1.2.3:17385", "http://10.1.2.3:7382"])
def test_origin(setup, origin):
    client, config, _, conn = setup
    config.write_text(json.dumps({**json.loads(config.read_text()), "origin": origin}))
    assert client.get(BASE).json() == {"available": False}
    conn.request.assert_not_called()


def test_private_file_and_revision(setup, monkeypatch):
    client, config, _, conn = setup
    denied = {"authorization": "user"}
    assert client.get(BASE, headers=denied).status_code == 403
    body = {"revision": client.get(BASE).json()["revision"]}
    assert client.post(BASE + "/request", headers=denied, json=body).status_code == 403
    config.write_text(config.read_text() + "\n")
    assert client.post(BASE + "/request", json=body).status_code == 409
    config.chmod(0o640)
    assert client.get(BASE).json() == {"available": False}
    config.chmod(0o600)
    config.symlink_to(config.rename(config.with_suffix(".bak")))
    assert client.get(BASE).json() == {"available": False}
    monkeypatch.delenv("OZMA_FEDERATION_PAIR_FILE")
    assert client.get(BASE).json() == {"available": False}
    conn.request.assert_not_called()


@pytest.mark.parametrize("change", [
    {"expires_at": 1}, {"expires_at": True}, {"camera": "fake0"},
    {"credentials": ["a.one", "a.two"]}, {"credentials": ["a.one", "b.two\n"]},
    {"credentials": ["a.one"]}, {"target": None}, {"unknown": "value"},
])
def test_invalid_pair(setup, change):
    client, config, _, conn = setup
    config.write_text(json.dumps({**json.loads(config.read_text()), **change}))
    assert client.get(BASE).json() == {"available": False}
    conn.request.assert_not_called()


@pytest.mark.parametrize("failure", [TimeoutError("firstSecret"), reply("pending_consent", 307)])
def test_no_replay_or_redirect(setup, failure):
    client, _, _, conn = setup
    body = {"revision": client.get(BASE).json()["revision"]}
    conn.getresponse.side_effect = [failure]
    with ThreadPoolExecutor(2) as pool:
        responses = list(pool.map(lambda _: client.post(BASE + "/request", json=body), range(2)))
    assert sorted(r.status_code for r in responses) == [409, 502]
    assert all("firstSecret" not in r.text for r in responses)
    conn.request.assert_called_once()


def test_handoff_never_replaces_or_cleans_unrelated_file(setup):
    client, _, handoff, conn = setup
    conn.getresponse.side_effect = [reply("pending_consent", 201), reply("preparing"),
                                    reply("streaming"), reply("ended")]
    body = {"revision": client.get(BASE).json()["revision"]}
    client.post(BASE + "/request", json=body)
    client.get(BASE)
    handoff.write_text("existing")
    assert client.post(BASE + "/start", json=body).status_code == 409
    assert handoff.read_text() == "existing"
    handoff.unlink()
    assert client.post(BASE + "/start", json=body).status_code == 200
    os.unlink(handoff)
    handoff.write_text("replacement")
    assert client.post(BASE + "/stop", json=body).status_code == 200
    assert handoff.read_text() == "replacement"


def restart():
    app = FastAPI()
    app.include_router(pair.build_router(lambda request: None))
    return TestClient(app)


def test_restart_reconciles_only_by_get(setup):
    client, config, handoff, conn = setup
    body = {"revision": client.get(BASE).json()["revision"]}
    conn.getresponse.side_effect = [reply("pending_consent", 201), reply("pending_consent"),
                                    reply("ready"), reply("streaming"), TimeoutError(),
                                    reply("streaming"), reply("ended")]
    assert client.post(BASE + "/request", json=body).status_code == 200
    with restart() as recovered:
        for action in ("request", "start", "stop"):
            assert recovered.post(BASE + "/" + action, json=body).status_code == 409
        assert recovered.get(BASE).json()["state"] == "pending"
        assert recovered.get(BASE).json()["state"] == "approved"
        assert recovered.post(BASE + "/start", json=body).json()["state"] == "active"
    journal = config.with_name("pair.json.journal")
    assert stat.S_IMODE(journal.stat().st_mode) == 0o600
    raw = journal.read_text()
    assert json.loads(raw)["revision"] == body["revision"]
    assert all(value not in raw for value in ("Secret", "private", "viewer", "10.1.2.3", "token"))
    handoff.unlink()  # The receiver consumed it. Recovery must not reissue it.
    with restart() as recovered:
        assert recovered.get(BASE).status_code == 502
        assert recovered.post(BASE + "/start", json=body).status_code == 409
        assert recovered.get(BASE).json()["state"] == "active"
        assert not handoff.exists()
        assert recovered.post(BASE + "/stop", json=body).json()["state"] == "ended"
    with restart() as recovered:
        assert recovered.get(BASE).json()["state"] == "ended"
        assert recovered.post(BASE + "/request", json=body).status_code == 409
    assert [c.args[0] for c in conn.request.call_args_list] == [
        "POST", "GET", "GET", "POST", "GET", "GET", "POST"]
    assert all(c.args[1] == "/api/v1/sessions/sess-1" for c in conn.request.call_args_list
               if c.args[0] == "GET")


@pytest.mark.parametrize("lost", [True, False])
def test_request_reserved_before_send_and_rotation_survives_rollback(setup, lost):
    client, config, _, conn = setup
    original = config.read_bytes()
    body = {"revision": client.get(BASE).json()["revision"]}

    def response():
        reserved = json.loads(config.with_name("pair.json.journal").read_text())
        assert reserved["ended"] and reserved["session_id"] is None
        if lost:
            raise TimeoutError
        return reply("pending_consent", 201)

    conn.getresponse.side_effect = response
    assert client.post(BASE + "/request", json=body).status_code == (502 if lost else 200)
    with restart() as recovered:
        assert recovered.post(BASE + "/request", json=body).status_code == 409
        if lost:
            assert recovered.get(BASE).json()["state"] == "unconfirmed"
        config.write_bytes(original + b"\n")
        assert recovered.get(BASE).json()["state"] == "offered"
    config.write_bytes(original)
    with restart() as recovered:
        assert recovered.get(BASE).json() == {"available": False}
        assert recovered.post(BASE + "/request", json=body).json() == {"available": False}
    conn.request.assert_called_once()


@pytest.mark.parametrize("replacement", ["none", "copied", "modified", "symlink"])
def test_restart_cleanup_checks_handoff_identity(setup, replacement):
    client, config, handoff, conn = setup
    conn.getresponse.side_effect = [reply("pending_consent", 201), reply("ready"),
                                    reply("streaming"), reply("ended")]
    body = {"revision": client.get(BASE).json()["revision"]}
    client.post(BASE + "/request", json=body)
    client.get(BASE)
    client.post(BASE + "/start", json=body)
    assert handoff.exists()
    if replacement == "copied":
        copy = handoff.with_suffix(".new")
        copy.write_bytes(handoff.read_bytes())
        copy.chmod(0o600)
        copy.replace(handoff)
    elif replacement == "modified":
        handoff.write_text("replacement")
    elif replacement == "symlink":
        handoff.unlink()
        handoff.symlink_to(config)
    with restart() as recovered:
        assert recovered.get(BASE).json()["state"] == "ended"
    assert handoff.exists() == (replacement != "none")


@pytest.mark.parametrize("failure", ["replace", "corrupt", "public", "symlink"])
def test_unsafe_journal_blocks_request(setup, monkeypatch, failure):
    client, config, _, conn = setup
    body = {"revision": client.get(BASE).json()["revision"]}
    journal = config.with_name("pair.json.journal")
    before = journal.read_bytes()
    if failure == "replace":
        monkeypatch.setattr(pair.os, "replace", Mock(side_effect=OSError()))
    elif failure == "corrupt":
        journal.write_text("{}")
    elif failure == "public":
        journal.chmod(0o640)
    else:
        journal.symlink_to(journal.rename(journal.with_suffix(".bak")))
    assert client.post(BASE + "/request", json=body).status_code == 502
    if failure == "replace":
        assert journal.read_bytes() == before
        assert set(config.parent.iterdir()) == {config, journal}
    conn.request.assert_not_called()


def test_restart_after_offer_removal_retires_and_cleans(setup):
    client, config, handoff, conn = setup
    conn.getresponse.side_effect = [reply("pending_consent", 201), reply("ready"), reply("streaming")]
    body = {"revision": client.get(BASE).json()["revision"]}
    client.post(BASE + "/request", json=body)
    client.get(BASE)
    client.post(BASE + "/start", json=body)
    assert handoff.exists()
    backup = config.rename(config.with_suffix(".bak"))
    with restart() as recovered:
        assert recovered.get(BASE).json() == {"available": False}
        assert not handoff.exists()
    backup.rename(config)
    with restart() as recovered:
        assert recovered.get(BASE).json() == {"available": False}
    assert conn.request.call_count == 3


def test_restart_after_lost_start_does_not_repeat_it(setup):
    client, _, handoff, conn = setup
    conn.getresponse.side_effect = [reply("pending_consent", 201), reply("ready"),
                                    TimeoutError(), reply("streaming")]
    body = {"revision": client.get(BASE).json()["revision"]}
    client.post(BASE + "/request", json=body)
    client.get(BASE)
    assert client.post(BASE + "/start", json=body).status_code == 502
    with restart() as recovered:
        assert recovered.get(BASE).json()["state"] == "active"
        assert recovered.post(BASE + "/start", json=body).status_code == 409
    assert not handoff.exists()
    assert [c.args[0] for c in conn.request.call_args_list] == ["POST", "GET", "POST", "GET"]
