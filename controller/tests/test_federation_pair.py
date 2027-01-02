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
    monkeypatch.delenv("OZMA_FEDERATION_VIEWER_BIN", raising=False)
    conn = Mock()
    monkeypatch.setattr(pair.http.client, "HTTPConnection", Mock(return_value=conn))

    def admin(request):
        if request.headers.get("authorization") != "admin":
            raise HTTPException(403)

    app = FastAPI()
    app.include_router(pair.build_router(admin))
    with TestClient(app, headers={"authorization": "admin"}) as client:
        yield client, config, handoff, conn


def reply(state, status=200, *, expiry=None):
    response = Mock(status=status)
    response.read.return_value = json.dumps({
        "session": {"id": "sess-1", "state": state, "resume_token": "privateResume"},
        "offer": {"session_id": "sess-1", "token": "privateOffer",
                  "expires_at": expiry if expiry is not None else int(time.time() + 60) * 1000},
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


@pytest.fixture
def desktop(setup, monkeypatch):
    client, config, handoff, conn = setup
    binary = config.with_name("ozma-receive")
    binary.write_text("#!/bin/sh\nexec /bin/sleep 30\n")
    binary.chmod(0o700)
    monkeypatch.setenv("DISPLAY", ":1")
    monkeypatch.setenv("OZMA_FEDERATION_VIEWER_BIN", str(binary))
    monkeypatch.setenv("CONTROLLER_SECRET", "verySecret")
    popen = Mock(wraps=pair.subprocess.Popen)
    monkeypatch.setattr(pair.subprocess, "Popen", popen)
    body = {"revision": client.get(BASE).json()["revision"]}
    conn.getresponse.side_effect = [reply("pending_consent", 201), reply("ready")]
    assert client.post(BASE + "/request", json=body).status_code == 200
    assert client.get(BASE).json()["state"] == "approved"
    assert client.post(BASE + "/launch", json=body).status_code == 409
    conn.getresponse.side_effect = None
    conn.getresponse.return_value = reply("streaming")
    return body, binary, popen


def test_explicit_launch_once(setup, desktop, caplog):
    client, config, handoff, conn = setup
    body, binary, popen = desktop
    assert client.post(BASE + "/start", json=body).json()["can_launch"]
    assert client.get(BASE).json()["can_launch"]
    assert client.post(BASE + "/launch", json=body, headers={"authorization": "user"}).status_code == 403
    assert client.post(BASE + "/launch", json={**body, "args": []}).status_code == 400
    assert client.post(BASE + "/launch", json={"revision": "stale"}).status_code == 409
    journal = config.with_name("pair.json.journal")
    legacy = json.loads(journal.read_text())
    del legacy["launched"]
    journal.write_text(json.dumps(legacy))
    popen.assert_not_called()
    with ThreadPoolExecutor(2) as pool:
        responses = list(pool.map(lambda _: client.post(BASE + "/launch", json=body), range(2)))
    assert sorted(r.status_code for r in responses) == [200, 409]
    assert next(r for r in responses if r.is_success).json()["can_launch"] is False
    assert conn.request.call_args.args[:2] == ("GET", "/api/v1/sessions/sess-1")
    assert json.loads(journal.read_text())["launched"] is True
    with restart() as recovered:
        assert recovered.get(BASE).json()["can_launch"] is False
        assert recovered.post(BASE + "/launch", json=body).status_code == 409
    popen.assert_called_once()
    args, kwargs = popen.call_args
    assert args == ([str(binary), "--handoff", str(handoff), "--window"],)
    assert not kwargs["shell"] and kwargs["close_fds"]
    assert kwargs["env"]["DISPLAY"] == ":1"
    assert not {"CONTROLLER_SECRET", "OZMA_FEDERATION_PAIR_FILE"} & kwargs["env"].keys()
    assert all(kwargs[k] == pair.subprocess.DEVNULL for k in ("stdin", "stdout", "stderr"))
    assert all(s not in caplog.text + journal.read_text() + str(args) for s in ("Secret", "privateOffer"))
    conn.getresponse.return_value = reply("ended")
    assert client.post(BASE + "/stop", json=body).status_code == 200
    assert not handoff.exists()


def test_explicit_paths_must_be_absolute_and_paired(tmp_path):
    for slot, handoff in [(tmp_path, None), (None, tmp_path),
                          (tmp_path, tmp_path.relative_to(tmp_path.parent)),
                          (tmp_path.relative_to(tmp_path.parent), tmp_path)]:
        with pytest.raises(ValueError):
            pair.build_router(lambda request: None, slot=slot, handoff=handoff)


@pytest.mark.parametrize("finish", ["stop", "withdraw", "remove"])
def test_concurrent_pair_routers(setup, desktop, monkeypatch, finish):
    _, config, legacy_output, _ = setup
    _, _, popen = desktop
    legacy_journal = config.with_name("pair.json.journal")
    before = legacy_journal.read_bytes()
    app = FastAPI()
    slots = [config.with_name(f"slot-{i}") for i in range(2)]
    outputs = [config.with_name(f"handoff-{i}") for i in range(2)]
    journals = [p.with_suffix(".journal") for p in slots]
    for i, slot in enumerate(slots):
        pair._save(slot, {**json.loads(config.read_text()), "target": str(i)})
        app.include_router(pair.build_router(lambda request: None, prefix=f"/pairs/{i}",
                                             slot=slot, handoff=outputs[i]))

    states = {}

    def admit(offer, action, sid):
        target = offer["target"]
        if action:
            states[target] = {"request": "pending", "start": "active", "stop": "ended"}[action]
        elif states[target] == "pending":
            states[target] = "approved"
        return "sess-1", states[target], json.loads(reply("streaming").read())

    monkeypatch.setattr(pair, "_admit", admit)
    children = {}

    def capture(argv, **kwargs):
        child = popen._mock_wraps(argv, **kwargs)
        children[argv[2]] = child
        return child

    popen.side_effect = capture
    with TestClient(app) as client:
        def launch(i):
            base = f"/pairs/{i}"
            offered = client.get(base).json()
            assert offered["target"] == str(i)
            body = {"revision": offered["revision"]}
            assert client.post(base + "/request", json=body).json()["state"] == "pending"
            assert client.get(base).json()["state"] == "approved"
            assert client.post(base + "/start", json=body).json()["can_launch"]
            assert client.post(base + "/launch", json=body).json()["can_launch"] is False
            return body

        with ThreadPoolExecutor(2) as pool:
            first, second = pool.map(launch, range(2))
        assert client.post("/pairs/0/stop", json=second).status_code == 409
        other = journals[1].read_bytes(), outputs[1].read_bytes()
        if finish == "stop":
            assert client.post("/pairs/0/stop", json=first).json()["state"] == "ended"
        elif finish == "withdraw":
            pair._cleanup(pair._read_journal(journals[0]), handoff=outputs[0])
        else:
            slots[0].unlink()
            assert client.get("/pairs/0").json() == {"available": False}
        assert children[str(outputs[0])].wait(timeout=3) < 0
        assert not outputs[0].exists()
        assert children[str(outputs[1])].poll() is None
        assert other == (journals[1].read_bytes(), outputs[1].read_bytes())
    assert children[str(outputs[1])].returncode is not None
    assert legacy_journal.read_bytes() == before
    assert not legacy_output.exists()


@pytest.mark.parametrize("change", ["relative", "missing", "writable", "nonexec", "symlink", "headless",
                                    "expired", "replaced", "public", "disabled", "ended", "timeout", "rotated"])
def test_launch_fails_closed(setup, desktop, monkeypatch, change):
    client, config, handoff, conn = setup
    body, binary, popen = desktop
    if change == "expired":
        conn.getresponse.return_value = reply("streaming", expiry=1)
    assert client.post(BASE + "/start", json=body).status_code == 200
    if change == "relative":
        monkeypatch.setenv("OZMA_FEDERATION_VIEWER_BIN", binary.name)
    elif change == "missing":
        binary.unlink()
    elif change == "writable":
        binary.chmod(0o777)
    elif change == "nonexec":
        binary.chmod(0o600)
    elif change == "symlink":
        binary.symlink_to(binary.rename(binary.with_suffix(".bak")))
    elif change == "headless":
        for key in ("DISPLAY", "WAYLAND_DISPLAY"):
            monkeypatch.delenv(key, raising=False)
    elif change == "disabled":
        monkeypatch.delenv("OZMA_FEDERATION_VIEWER_BIN")
    elif change == "public":
        handoff.chmod(0o644)
    elif change == "replaced":
        def replace():
            pair._save_bytes(handoff, handoff.read_bytes())
            return reply("streaming")
        conn.getresponse.side_effect = replace
    elif change == "ended":
        conn.getresponse.return_value = reply("ended")
    elif change == "timeout":
        conn.getresponse.side_effect = TimeoutError("privateOffer")
    elif change == "rotated":
        def rotate():
            config.write_text(config.read_text() + "\n")
            return reply("streaming")
        conn.getresponse.side_effect = rotate
    response = client.post(BASE + "/launch", json=body)
    assert response.status_code == (502 if change == "timeout" else 409)
    assert "privateOffer" not in response.text
    popen.assert_not_called()


def test_launch_reserved_before_exec_failure(setup, desktop, caplog):
    client, config, _, _ = setup
    body, _, popen = desktop
    client.post(BASE + "/start", json=body)

    def fail(*args, **kwargs):
        assert pair._read_journal(config.with_name("pair.json.journal"))["launched"]
        raise OSError("privateOffer")

    popen.side_effect = fail
    response = client.post(BASE + "/launch", json=body)
    assert response.status_code == 502
    assert "privateOffer" not in response.text + caplog.text
    with restart() as recovered:
        assert recovered.get(BASE).json()["can_launch"] is False
        assert recovered.post(BASE + "/launch", json=body).status_code == 409
    popen.assert_called_once()


@pytest.mark.parametrize("action", ["shutdown", "withdraw", "stop"])
def test_viewer_reaped(setup, desktop, action):
    client, config, _, conn = setup
    body, _, popen = desktop
    children = []
    spawn = popen._mock_wraps
    def capture(*args, **kwargs):
        children.append(spawn(*args, **kwargs))
        return children[-1]
    popen.side_effect = capture
    client.post(BASE + "/start", json=body)
    with restart() as recovered:
        assert recovered.post(BASE + "/launch", json=body).status_code == 409
        assert recovered.get(BASE).json()["can_launch"]
        assert recovered.post(BASE + "/launch", json=body).status_code == 200
        assert children[0].poll() is None
        if action == "withdraw":
            pair._cleanup(pair._read_journal(config.with_name("pair.json.journal")))
        elif action == "stop":
            conn.getresponse.return_value = reply("ended")
            recovered.post(BASE + "/stop", json=body)
        if action != "shutdown":
            assert children[0].wait(timeout=3) < 0
    assert children[0].returncode is not None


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
