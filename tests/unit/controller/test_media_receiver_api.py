from __future__ import annotations

import asyncio
from dataclasses import replace
import hashlib
import inspect
import os
from datetime import datetime, timedelta, timezone
from pathlib import Path
import subprocess
import sys
from types import SimpleNamespace
from urllib.parse import quote, unquote

import httpx
import pytest
from fastapi import FastAPI, HTTPException, Request
from fastapi.testclient import TestClient

from controller import media_receiver_api
from controller.api import build_app
from controller.auth import AuthConfig, create_jwt
from controller.delivery_offers import (
    DeliveryOffer,
    OfferEvidence,
    OfferEvidenceKind,
    OfferGrant,
    OfferReadiness,
)
from controller.media_index import MediaIndex, ProviderMediaItem
from controller.media_playback import PlaybackOwnerRegistry
from controller.media_playback_sqlite import SqlitePlaybackOwnerRegistry
from controller.media_router import MediaRouter, MediaRouterConfig
from controller import media_router as media_router_module
from controller.scenarios import ScenarioManager
from controller.state import AppState
from controller.transport import IdentityKeyPair

pytestmark = pytest.mark.unit

_REAL_ASYNC_CLIENT = httpx.AsyncClient

ROOT = Path(__file__).resolve().parents[3]
SCOPE = "viewer:user-1"
USER_ID = "user-1"
OFFER_ID = "offer:one"
OTHER_OFFER_ID = "offer:other"
ORIGIN = "https://controller.lan"
DEVICE_ID = "kodi-lounge-1"
TARGET = "lounge"
TICKET = "ticket-secret-value"
SNAPSHOT_KEYS = {
    "session_id",
    "generation",
    "owner_id",
    "device_id",
    "offer_id",
    "encoder_id",
    "destination_id",
    "state",
    "active",
    "feedback_available",
    "confirmed",
    "player_id",
    "media_type",
    "provider_item_id",
    "position_ms",
    "speed",
}


def _cookie_url(origin: str, offer_id: str, ticket: str) -> str:
    encoded = quote(f"ozma_media_content={ticket}", safe=".-_")
    return (
        f"{origin}/api/v1/media/offers/{quote(offer_id, safe='')}/content"
        f"|Cookie={encoded}"
    )


def _kodi_time(seconds: float) -> dict:
    total_ms = int(round(seconds * 1000))
    return {
        "hours": total_ms // 3_600_000,
        "minutes": (total_ms % 3_600_000) // 60_000,
        "seconds": (total_ms % 60_000) // 1000,
        "milliseconds": total_ms % 1000,
    }


class OfflineJsonRpcClient:
    """httpx.AsyncClient replacement for an in-memory fake Kodi JSON-RPC."""

    def __init__(self, backend: "FakeKodi", **_kwargs) -> None:
        self.backend = backend

    async def __aenter__(self) -> "OfflineJsonRpcClient":
        return self

    async def __aexit__(self, *_args) -> None:
        return None

    async def post(self, url: str, *, json=None, auth=None) -> httpx.Response:
        method = json["method"]
        self.backend.auth.append(auth)
        delay = self.backend.delays.get(method, 0.0)
        if delay:
            self.backend.active_in_flight[method] = (
                self.backend.active_in_flight.get(method, 0) + 1
            )
            self.backend.max_in_flight[method] = max(
                self.backend.max_in_flight.get(method, 0),
                self.backend.active_in_flight[method],
            )
            await asyncio.sleep(delay)
            self.backend.active_in_flight[method] -= 1
        result = self.backend.dispatch(json)
        if inspect.isawaitable(result):
            result = await result
        return httpx.Response(
            200, json=result, request=httpx.Request("POST", url),
        )


class FakeKodi:
    """Offline Kodi JSON-RPC backend with optional per-method delay."""

    def __init__(self) -> None:
        self.calls: list[tuple[str, dict]] = []
        self.auth: list[tuple[str, str] | None] = []
        self.active: dict[int, dict] = {}
        self.next_player_id = 7
        self.delays: dict[str, float] = {}
        self.active_in_flight: dict[str, int] = {}
        self.max_in_flight: dict[str, int] = {}

    def effect_calls(self) -> list[str]:
        return [
            method for method, _params in self.calls
            if method in {"Player.Open", "Player.PlayPause", "Player.Seek", "Player.Stop"}
        ]

    def _default(self, method: str, params: dict):
        if method == "Player.GetActivePlayers":
            return [
                {"playerid": player_id, "type": info["type"]}
                for player_id, info in sorted(self.active.items())
            ]
        if method == "Player.GetItem":
            info = self.active[params["playerid"]]
            return {
                "item": {
                    "id": info.get("id", 0),
                    "type": info.get("item_type", "unknown"),
                    "title": info.get("title", "Granted offer"),
                    "file": info["file"],
                },
            }
        if method == "Player.GetProperties":
            info = self.active[params["playerid"]]
            return {
                "time": _kodi_time(info["position"]),
                "totaltime": _kodi_time(info.get("duration", 120.0)),
                "speed": info["speed"],
            }
        if method == "Player.Open":
            for existing_id in [
                player_id
                for player_id, info in self.active.items()
                if info["type"] == "video"
            ]:
                self.active.pop(existing_id)
            player_id = self.next_player_id
            self.next_player_id += 1
            self.active[player_id] = {
                "type": "video",
                "item_type": "unknown",
                "id": 0,
                "title": "Granted offer",
                "file": params["item"]["file"],
                "position": 12.0,
                "duration": 120.0,
                "speed": 1,
            }
            return "OK"
        if method == "Player.PlayPause":
            info = self.active[params["playerid"]]
            info["speed"] = 1 if params["play"] else 0
            return {"speed": info["speed"]}
        if method == "Player.Seek":
            info = self.active[params["playerid"]]
            value = params["value"]
            time_value = value["time"] if isinstance(value, dict) and "time" in value else value
            info["position"] = (
                float(time_value.get("hours", 0)) * 3600
                + float(time_value.get("minutes", 0)) * 60
                + float(time_value.get("seconds", 0))
                + float(time_value.get("milliseconds", 0)) / 1000
            )
            return {"time": _kodi_time(info["position"])}
        if method == "Player.Stop":
            self.active.pop(params["playerid"], None)
            return "OK"
        if method == "GUI.GetProperties":
            return {"currentwindow": {"id": 10000}}
        if method in {"Input.Back", "Input.Home"}:
            return "OK"
        raise AssertionError(f"unexpected Kodi JSON-RPC method: {method}")

    def dispatch(self, payload: dict) -> dict:
        method = payload["method"]
        params = payload.get("params") or {}
        self.calls.append((method, params))
        return {
            "jsonrpc": "2.0",
            "id": payload["id"],
            "result": self._default(method, params),
        }


def _build_index(tmp_path: Path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    now = datetime.now(timezone.utc)
    index.sync(
        "jellyfin",
        SCOPE,
        [
            ProviderMediaItem(
                provider="jellyfin",
                provider_item_id="jf-1",
                principal_scope=SCOPE,
                title="Arrival",
                media_type="movie",
                release_year=2016,
                source_revision="r1",
                provider_ids={"tmdb": "329865"},
                raw_reference={"Id": "jf-1"},
                observed_at=now.isoformat(),
            ),
        ],
        cursor="c1",
        completed=True,
        full_scan=True,
    )
    evidence = OfferEvidence(
        kind=OfferEvidenceKind.destination_readback,
        source_revision="r1",
        observed_at=now,
        reference="jellyfin:jf-1:source-1",
        provider_item_id="jf-1",
        content_sha256=hashlib.sha256(b"offline media bytes").hexdigest(),
        destination_path_sha256=hashlib.sha256(
            str((tmp_path / "Arrival.mp4").resolve()).encode(),
        ).hexdigest(),
        video_codec="h264",
        width=1280,
        height=720,
    )
    offer = DeliveryOffer(
        offer_id=OFFER_ID,
        work_id="movie:tmdb:329865",
        edition_id="edition:jf-1",
        rendition_id="h264-720p",
        provider="jellyfin",
        provider_item_id="jf-1",
        principal_scope=SCOPE,
        source_revision="r1",
        readiness=OfferReadiness.ready,
        observed_at=now,
        width=1280,
        height=720,
        video_codec="h264",
        verified_readiness_evidence=evidence,
    )
    grant = OfferGrant(
        grant_id="grant:one",
        offer_id=OFFER_ID,
        principal_scope=SCOPE,
        permissions=frozenset({"playback.read"}),
        valid_from=now - timedelta(minutes=1),
        valid_until=now + timedelta(minutes=10),
    )
    assert index.put_delivery_offer(offer)
    index.put_offer_grant(grant)
    return index, offer, grant


def _router(
    *,
    origin: str = ORIGIN,
    target: str = TARGET,
    kodi_url: str = "https://kodi.lan",
    kodi_user: str = "kodi-user",
    kodi_password: str = "kodi-password",
) -> MediaRouter:
    return MediaRouter(
        MediaRouterConfig(
            kodi_url=kodi_url,
            kodi_user=kodi_user,
            kodi_password=kodi_password,
            receiver_content_origin=origin,
            default_target=target,
        )
    )


def _offline_rpc(monkeypatch, fake: FakeKodi) -> None:
    monkeypatch.setattr(
        media_router_module.httpx,
        "AsyncClient",
        lambda **kwargs: OfflineJsonRpcClient(fake, **kwargs),
    )


@pytest.fixture(autouse=True)
def _clean_receiver_env(monkeypatch):
    for name in (
        "OZMA_MEDIA_KODI_DEVICE_ID",
        "OZMA_MEDIA_KODI_TARGET",
        "OZMA_MEDIA_KODI_ENCODER_ID",
        "OZMA_MEDIA_KODI_DESTINATION_ID",
        "OZMA_MEDIA_PLAYBACK_DB",
    ):
        monkeypatch.delenv(name, raising=False)


def _production_app(
    tmp_path: Path,
    monkeypatch,
    fake: FakeKodi,
    *,
    origin: str = ORIGIN,
    target: str = TARGET,
    kodi_url: str = "https://kodi.lan",
    device_id: str = DEVICE_ID,
    opt_in: bool = True,
    registry: PlaybackOwnerRegistry | None = None,
    index=None,
    grant=None,
    keypair: IdentityKeyPair | None = None,
    media_ticket_keypair: IdentityKeyPair | None = None,
):
    if opt_in:
        monkeypatch.setenv("OZMA_MEDIA_KODI_DEVICE_ID", device_id)
        monkeypatch.setenv("OZMA_MEDIA_KODI_TARGET", target)
    else:
        monkeypatch.delenv("OZMA_MEDIA_KODI_DEVICE_ID", raising=False)
    _offline_rpc(monkeypatch, fake)
    keypair = keypair or IdentityKeyPair.generate()
    router = _router(origin=origin, target=target, kodi_url=kodi_url)
    if index is None:
        index, offer, grant = _build_index(tmp_path)
    else:
        offer = index.get_delivery_offer(SCOPE, OFFER_ID)
    state = AppState()
    app = build_app(
        state,
        ScenarioManager(tmp_path / "scenarios.json", state),
        auth_config=AuthConfig(enabled=True),
        jwt_keypair=keypair,
        media_ticket_keypair=media_ticket_keypair,
        media_router_runtime=(router, USER_ID),
    )
    app.state.media_catalog_runtime = (index, None, SCOPE, USER_ID)
    if registry is not None:
        app.state.media_playback = registry
    return SimpleNamespace(
        app=app,
        keypair=keypair,
        router=router,
        index=index,
        offer=offer,
        grant=grant,
    )


def _auth_headers(
    keypair: IdentityKeyPair,
    *,
    user_id: str = USER_ID,
    scopes: tuple[str, ...] = ("read", "write"),
) -> dict[str, str]:
    return {
        "Authorization": "Bearer " + create_jwt(
            keypair, list(scopes), subject=user_id,
        ),
    }


def _isolated_app(
    tmp_path: Path,
    monkeypatch,
    fake: FakeKodi,
    *,
    origin: str = ORIGIN,
    target: str = TARGET,
    kodi_url: str = "https://kodi.lan",
    device_id: str = DEVICE_ID,
    index=None,
    registry: PlaybackOwnerRegistry | None = None,
    ticket: str = TICKET,
):
    monkeypatch.setenv("OZMA_MEDIA_KODI_DEVICE_ID", device_id)
    monkeypatch.setenv("OZMA_MEDIA_KODI_TARGET", target)
    _offline_rpc(monkeypatch, fake)
    router = _router(origin=origin, target=target, kodi_url=kodi_url)
    if index is None:
        index, _offer, _grant = _build_index(tmp_path)
    registry = registry or PlaybackOwnerRegistry()
    calls = {
        "playback_context": [],
        "router_for_user": [],
        "issue_ticket": [],
        "issue_ticket_bindings": [],
    }
    tokens = {
        "read": {"read"},
        "write": {"read", "write"},
        "write-only": {"write"},
    }

    def require_scope(request: Request, scope: str):
        header = request.headers.get("authorization", "")
        token = header[7:] if header.startswith("Bearer ") else ""
        scopes = tokens.get(token)
        if scopes is None:
            raise HTTPException(401, "Authentication required")
        if scope not in scopes:
            raise HTTPException(403, "Insufficient scope")

    def playback_context(request: Request, scope: str):
        require_scope(request, scope)
        calls["playback_context"].append(scope)
        return index, SCOPE, USER_ID

    def router_for_user(request: Request, scope: str):
        require_scope(request, scope)
        calls["router_for_user"].append(scope)
        return router

    def issue_ticket(
        *,
        principal_user_id: str,
        principal_scope: str,
        offer_id: str,
        grant_id: str,
        source_revision: str,
    ) -> str:
        calls["issue_ticket"].append(principal_user_id)
        calls["issue_ticket_bindings"].append({
            "principal_user_id": principal_user_id,
            "principal_scope": principal_scope,
            "offer_id": offer_id,
            "grant_id": grant_id,
            "source_revision": source_revision,
        })
        return ticket

    app = FastAPI()
    app.state.media_playback = registry
    app.include_router(
        media_receiver_api.build_receiver_router(
            app, playback_context, router_for_user, issue_ticket,
        ),
    )
    return SimpleNamespace(
        app=app,
        client=TestClient(app),
        router=router,
        index=index,
        registry=registry,
        fake=fake,
        calls=calls,
        ticket=ticket,
    )


def test_package_and_top_level_import_paths_expose_factory():
    assert callable(media_receiver_api.build_receiver_router)

    script = (
        "import sys\n"
        f"sys.path.insert(0, {str(ROOT / 'controller')!r})\n"
        "import media_receiver_api\n"
        "import media_receiver_owner\n"
        "assert media_receiver_api.__package__ in ('', None)\n"
        "assert media_receiver_owner.__package__ in ('', None)\n"
        "assert callable(media_receiver_api.build_receiver_router)\n"
    )
    completed = subprocess.run(
        [sys.executable, "-c", script],
        cwd=str(ROOT),
        capture_output=True,
        text=True,
        timeout=30,
        env={**os.environ, "PYTHONPATH": ""},
    )
    assert completed.returncode == 0, completed.stderr + completed.stdout


def test_get_receiver_info_uses_read_context_and_returns_device_target(tmp_path, monkeypatch):
    env = _isolated_app(tmp_path, monkeypatch, FakeKodi(), target="lounge")
    with env.client as client:
        assert client.get("/api/v1/media/receiver").status_code == 401
        denied = client.get(
            "/api/v1/media/receiver",
            headers={"Authorization": "Bearer write-only"},
        )
        assert denied.status_code == 403
        response = client.get(
            "/api/v1/media/receiver",
            headers={"Authorization": "Bearer read"},
        )
    assert response.status_code == 200
    assert response.json() == {"device_id": DEVICE_ID, "target": "lounge"}
    assert response.headers["cache-control"] == "no-store"
    assert env.calls["playback_context"] == ["read"]
    assert env.calls["router_for_user"] == ["read"]


def test_isolated_play_reconnect_controls_and_secret_redaction(tmp_path, monkeypatch):
    fake = FakeKodi()
    env = _isolated_app(tmp_path, monkeypatch, fake, ticket=TICKET)
    write = {"Authorization": "Bearer write"}
    read = {"Authorization": "Bearer read"}

    with env.client as client:
        denied = client.post(
            "/api/v1/media/receiver/play",
            json={"offer_id": OFFER_ID},
            headers=read,
        )
        assert denied.status_code == 403
        assert fake.calls == []
        assert env.calls["issue_ticket"] == []

        played = client.post(
            "/api/v1/media/receiver/play",
            json={"offer_id": OFFER_ID},
            headers=write,
        )
        assert played.status_code == 200, played.text
        payload = played.json()
        assert set(payload) == SNAPSHOT_KEYS
        assert payload["owner_id"] == "receiver:" + DEVICE_ID
        assert payload["device_id"] == DEVICE_ID
        assert payload["offer_id"] == OFFER_ID
        assert payload["encoder_id"] == "direct"
        assert payload["destination_id"] == "kodi:" + DEVICE_ID
        assert payload["state"] == "playing"
        assert payload["active"] is True
        assert payload["feedback_available"] is True
        assert payload["confirmed"] is True
        assert payload["player_id"] == 7
        assert payload["position_ms"] == 12_000
        assert payload["speed"] == 1
        assert "lease_token" not in played.text
        assert TICKET not in played.text
        assert "Cookie" not in played.text
        assert "ozma_media_content" not in played.text
        assert played.headers["cache-control"] == "no-store"
        assert env.calls["issue_ticket"] == [USER_ID]
        stored_offer = env.index.get_delivery_offer(SCOPE, OFFER_ID)
        stored_grant = env.index.get_offer_grant(SCOPE, "grant:one", OFFER_ID)
        assert env.calls["issue_ticket_bindings"] == [{
            "principal_user_id": USER_ID,
            "principal_scope": SCOPE,
            "offer_id": OFFER_ID,
            "grant_id": stored_grant.grant_id,
            "source_revision": stored_offer.source_revision,
        }]
        assert fake.effect_calls() == ["Player.Open"]
        open_file = next(
            params["item"]["file"]
            for method, params in fake.calls if method == "Player.Open"
        )
        assert open_file == _cookie_url(ORIGIN, OFFER_ID, TICKET)

        conflict = client.post(
            "/api/v1/media/receiver/play",
            json={"offer_id": OFFER_ID},
            headers=write,
        )
        assert conflict.status_code == 409
        assert conflict.json()["detail"]["code"] == "media_receiver_conflict"
        assert fake.effect_calls() == ["Player.Open"]

        # Same-process reconnect: control uses only the snapshotted session id
        # and generation; the lease token remains private to the adapter.
        handle = {
            "session_id": payload["session_id"],
            "generation": payload["generation"],
        }
        write_only_observe = client.post(
            "/api/v1/media/receiver/control",
            json={**handle, "action": "observe"},
            headers={"Authorization": "Bearer write-only"},
        )
        assert write_only_observe.status_code == 200
        assert write_only_observe.json()["state"] == "playing"
        read_only_observe = client.post(
            "/api/v1/media/receiver/control",
            json={**handle, "action": "observe"},
            headers=read,
        )
        assert read_only_observe.status_code == 403
        observed = client.post(
            "/api/v1/media/receiver/control",
            json={**handle, "action": "observe"},
            headers=write,
        )
        assert observed.status_code == 200
        assert observed.json()["state"] == "playing"
        assert env.calls["playback_context"][-1] == "write"
        assert fake.effect_calls() == ["Player.Open"]

        for action, headers in (("pause", read), ("observe", read), ("heartbeat", read)):
            denied_control = client.post(
                "/api/v1/media/receiver/control",
                json={**handle, "action": action},
                headers=headers,
            )
            assert denied_control.status_code == 403
        assert fake.effect_calls() == ["Player.Open"]

        paused = client.post(
            "/api/v1/media/receiver/control",
            json={**handle, "action": "pause"},
            headers=write,
        )
        assert paused.status_code == 200
        assert paused.json()["state"] == "paused"
        assert paused.json()["speed"] == 0

        sought = client.post(
            "/api/v1/media/receiver/control",
            json={**handle, "action": "seek", "position_seconds": 42},
            headers=write,
        )
        assert sought.status_code == 200
        assert sought.json()["position_ms"] == 42_000
        assert sought.json()["state"] == "paused"

        resumed = client.post(
            "/api/v1/media/receiver/control",
            json={**handle, "action": "resume"},
            headers=write,
        )
        assert resumed.status_code == 200
        assert resumed.json()["state"] == "playing"

        heartbeat = client.post(
            "/api/v1/media/receiver/control",
            json={**handle, "action": "heartbeat"},
            headers=write,
        )
        assert heartbeat.status_code == 200
        assert heartbeat.json()["state"] == "playing"
        assert heartbeat.json()["position_ms"] == 42_000
        effects_before_stale = list(fake.effect_calls())
        assert effects_before_stale.count("Player.PlayPause") == 2

        stale_generation = client.post(
            "/api/v1/media/receiver/control",
            json={
                "session_id": payload["session_id"],
                "generation": payload["generation"] + 1,
                "action": "pause",
            },
            headers=write,
        )
        assert stale_generation.status_code == 409
        assert stale_generation.json()["detail"]["code"] == "media_receiver_stale_control"
        assert fake.effect_calls() == effects_before_stale

        unknown_session = client.post(
            "/api/v1/media/receiver/control",
            json={
                "session_id": "not-the-current-session",
                "generation": payload["generation"],
                "action": "pause",
            },
            headers=write,
        )
        assert unknown_session.status_code == 409
        assert fake.effect_calls() == effects_before_stale

        # The Kodi item changed to another offer: no effect may be sent to it.
        fake.active[payload["player_id"]]["file"] = _cookie_url(
            ORIGIN, OTHER_OFFER_ID, "other-ticket",
        )
        changed = client.post(
            "/api/v1/media/receiver/control",
            json={**handle, "action": "pause"},
            headers=write,
        )
        assert changed.status_code == 409
        assert changed.json()["detail"]["code"] == "media_receiver_stale_control"
        assert fake.effect_calls() == effects_before_stale

    binding = env.registry.active_owner_binding(
        principal_scope=SCOPE,
        principal_user_id=USER_ID,
        owner_id="receiver:" + DEVICE_ID,
    )
    assert binding is not None
    assert binding.offer_id == OFFER_ID


def test_isolated_control_and_play_validation_and_stop_staleness(tmp_path, monkeypatch):
    fake = FakeKodi()
    env = _isolated_app(tmp_path, monkeypatch, fake)
    write = {"Authorization": "Bearer write"}
    with env.client as client:
        for body in (
            {},
            {"offer_id": OFFER_ID, "extra": 1},
            {"offer_id": ""},
            {"offer_id": True},
            {"offer_id": 4},
        ):
            response = client.post(
                "/api/v1/media/receiver/play", json=body, headers=write,
            )
            assert response.status_code == 422, body
        missing = client.post(
            "/api/v1/media/receiver/play",
            json={"offer_id": "offer:missing"},
            headers=write,
        )
        assert missing.status_code == 404
        assert env.calls["issue_ticket"] == []
        assert fake.calls == []

        played = client.post(
            "/api/v1/media/receiver/play",
            json={"offer_id": OFFER_ID},
            headers=write,
        )
        assert played.status_code == 200
        handle = {
            "session_id": played.json()["session_id"],
            "generation": played.json()["generation"],
        }
        bad_bodies = (
            {},
            {**handle},
            {**handle, "action": "toggle"},
            {**handle, "action": "seek"},
            {**handle, "action": "seek", "position_seconds": -1},
            {**handle, "action": "seek", "position_seconds": True},
            {**handle, "action": "pause", "position_seconds": 10},
            {**handle, "action": "pause", "extra": 1},
            {**handle, "action": "observe", "position_seconds": 0},
            {"session_id": "", "generation": 1, "action": "pause"},
            {"session_id": handle["session_id"], "generation": 0, "action": "pause"},
            {"session_id": handle["session_id"], "generation": True, "action": "pause"},
        )
        for body in bad_bodies:
            response = client.post(
                "/api/v1/media/receiver/control", json=body, headers=write,
            )
            assert response.status_code == 422, body
        assert fake.effect_calls() == ["Player.Open"]

        stopped = client.post(
            "/api/v1/media/receiver/control",
            json={**handle, "action": "stop"},
            headers=write,
        )
        assert stopped.status_code == 200
        stop_payload = stopped.json()
        assert set(stop_payload) == SNAPSHOT_KEYS
        assert stop_payload["state"] == "stopped"
        assert stop_payload["active"] is False
        assert stop_payload["confirmed"] is True
        assert stop_payload["feedback_available"] is False
        assert stop_payload["player_id"] is None
        assert stop_payload["position_ms"] is None
        assert stop_payload["speed"] is None
        assert fake.effect_calls() == ["Player.Open", "Player.Stop"]

        after_stop = client.post(
            "/api/v1/media/receiver/control",
            json={**handle, "action": "pause"},
            headers=write,
        )
        assert after_stop.status_code == 409
        assert fake.effect_calls() == ["Player.Open", "Player.Stop"]
    assert env.registry.active_owner_binding(
        principal_scope=SCOPE,
        principal_user_id=USER_ID,
        owner_id="receiver:" + DEVICE_ID,
    ) is None


@pytest.mark.parametrize(
    "origin",
    [
        "https://controller.lan",
        "https://controller.lan:7443",
        "http://127.0.0.1:7380",
        "http://localhost:7380",
        "http://[::1]:7380",
    ],
)
def test_origin_policy_allows_https_and_loopback_http(tmp_path, monkeypatch, origin):
    fake = FakeKodi()
    env = _isolated_app(tmp_path, monkeypatch, fake, origin=origin)
    with env.client as client:
        response = client.post(
            "/api/v1/media/receiver/play",
            json={"offer_id": OFFER_ID},
            headers={"Authorization": "Bearer write"},
        )
    assert response.status_code == 200, response.text
    assert env.calls["issue_ticket"] == [USER_ID]
    assert fake.effect_calls() == ["Player.Open"]
    open_file = next(
        params["item"]["file"]
        for method, params in fake.calls if method == "Player.Open"
    )
    assert open_file == _cookie_url(origin.rstrip("/"), OFFER_ID, TICKET)


@pytest.mark.parametrize(
    "origin",
    [
        "",
        "http://controller.lan",
        "http://10.0.0.5:7380",
        "http://0.0.0.0:7380",
        "https://user:pass@controller.lan",
        "https://controller.lan/path",
        "https://controller.lan?x=1",
        "https://[::1",
        "ftp://controller.lan",
    ],
)
def test_origin_policy_rejects_remote_http_and_unsafe_origins_before_ticket(
    tmp_path, monkeypatch, origin,
):
    fake = FakeKodi()
    env = _isolated_app(tmp_path, monkeypatch, fake, origin=origin)
    with env.client as client:
        response = client.post(
            "/api/v1/media/receiver/play",
            json={"offer_id": OFFER_ID},
            headers={"Authorization": "Bearer write"},
        )
    assert response.status_code == 503, response.text
    assert response.json()["detail"]["code"] == "media_receiver_unavailable"
    assert TICKET not in response.text
    assert env.calls["issue_ticket"] == []
    assert fake.calls == []
    assert env.registry.active_owner_binding(
        principal_scope=SCOPE,
        principal_user_id=USER_ID,
        owner_id="receiver:" + DEVICE_ID,
    ) is None


def test_build_app_opt_in_includes_receiver_router_and_gates_legacy_media_routes(
    tmp_path, monkeypatch,
):
    fake = FakeKodi()
    env = _production_app(tmp_path, monkeypatch, fake, opt_in=True)
    headers = _auth_headers(env.keypair, scopes=("read", "write"))
    with TestClient(env.app) as client:
        info = client.get("/api/v1/media/receiver", headers=headers)
        assert info.status_code == 200
        assert info.json() == {"device_id": DEVICE_ID, "target": TARGET}
        assert info.headers["cache-control"] == "no-store"

        legacy_play = client.post(
            "/api/v1/media/play",
            json={"query": "Arrival", "kind": "movie", "target": "lounge"},
            headers=headers,
        )
        assert legacy_play.status_code == 409
        legacy_control = client.post(
            "/api/v1/media/control",
            json={"action": "pause", "target": "lounge"},
            headers=headers,
        )
        assert legacy_control.status_code == 409
        legacy_granted = client.post(
            f"/api/v1/media/offers/{OFFER_ID}/play",
            json={},
            headers=headers,
        )
        assert legacy_granted.status_code == 409
        assert fake.calls == []

        open_body = {
            "offer_id": OFFER_ID,
            "owner_id": "receiver:" + DEVICE_ID,
            "encoder_id": "encoder:a",
            "destination_id": "destination:a",
        }
        for reserved_owner in ("receiver:" + DEVICE_ID, " Receiver:Kodi-Lounge-1 "):
            reserved = client.post(
                "/api/v1/media/playback/open",
                json={**open_body, "owner_id": reserved_owner},
                headers=headers,
            )
            assert reserved.status_code == 422, reserved.text
            assert "Receiver ownership is reserved" in reserved.text
        normal = client.post(
            "/api/v1/media/playback/open",
            json={**open_body, "owner_id": "owner:living-room"},
            headers=headers,
        )
        assert normal.status_code == 200
        assert set(normal.json()) == {"session_id", "generation", "lease_token"}
        assert fake.calls == []


def test_build_app_without_opt_in_does_not_mount_receiver_router(tmp_path, monkeypatch):
    fake = FakeKodi()
    env = _production_app(tmp_path, monkeypatch, fake, opt_in=False)
    headers = _auth_headers(env.keypair, scopes=("read", "write"))
    with TestClient(env.app) as client:
        missing = client.get("/api/v1/media/receiver", headers=headers)
        assert missing.status_code == 404
        legacy_validation = client.post(
            "/api/v1/media/play", json={}, headers=headers,
        )
        assert legacy_validation.status_code == 422
        assert fake.calls == []


def test_legacy_kodi_signs_with_media_key(tmp_path, monkeypatch):
    from controller.auth import verify_jwt
    fake = FakeKodi()
    media = IdentityKeyPair.generate()
    env = _production_app(tmp_path, monkeypatch, fake, opt_in=False, media_ticket_keypair=media)
    with TestClient(env.app) as client:
        played = client.post(
            f"/api/v1/media/offers/{quote(OFFER_ID, safe='')}/play", json={},
            headers=_auth_headers(env.keypair, scopes=("read", "write")),
        )
        assert played.status_code == 200, played.text
        opened = next(params['item']['file'] for method, params in fake.calls if method == 'Player.Open')
        ticket = unquote(opened.split('|Cookie=', 1)[1]).split('=', 1)[1]
        claims = verify_jwt(ticket, media.public_key, expected_audience='ozma-media-content')
        assert claims['grant_id'] == env.grant.grant_id
        assert verify_jwt(ticket, env.keypair.public_key, expected_audience='ozma-media-content') is None

@pytest.mark.parametrize('dedicated', [False, True])
def test_build_app_receiver_route_play_control_reconnect_and_redaction(tmp_path, monkeypatch, dedicated):
    fake = FakeKodi()
    media = IdentityKeyPair.generate() if dedicated else None
    env = _production_app(tmp_path, monkeypatch, fake, opt_in=True, media_ticket_keypair=media)
    write_headers = _auth_headers(env.keypair, scopes=("read", "write"))
    read_headers = _auth_headers(env.keypair, scopes=("read",))
    other_headers = _auth_headers(env.keypair, user_id="user-2", scopes=("read", "write"))

    with TestClient(env.app) as client:
        wrong_user = client.get("/api/v1/media/receiver", headers=other_headers)
        assert wrong_user.status_code == 403

        played = client.post(
            "/api/v1/media/receiver/play",
            json={"offer_id": OFFER_ID},
            headers=write_headers,
        )
        assert played.status_code == 200, played.text
        payload = played.json()
        assert set(payload) == SNAPSHOT_KEYS
        assert payload["owner_id"] == "receiver:" + DEVICE_ID
        assert payload["device_id"] == DEVICE_ID
        assert payload["offer_id"] == OFFER_ID
        assert payload["state"] == "playing"
        assert payload["position_ms"] == 12_000
        assert payload["speed"] == 1
        assert "lease_token" not in played.text
        assert "Cookie" not in played.text

        open_file = next(
            params["item"]["file"]
            for method, params in fake.calls if method == "Player.Open"
        )
        assert "|Cookie=ozma_media_content%3D" in open_file
        ticket = unquote(open_file.split("|Cookie=", 1)[1]).split("=", 1)[1]
        assert ticket and ticket not in played.text
        from controller.auth import verify_jwt
        ticket_claims = verify_jwt(
            ticket, (media or env.keypair).public_key,
            expected_audience="ozma-media-content",
        )
        if dedicated:
            assert verify_jwt(ticket, env.keypair.public_key, expected_audience="ozma-media-content") is None
        assert ticket_claims is not None
        assert ticket_claims["sub"] == USER_ID
        assert ticket_claims["scopes"] == ["read"]
        assert ticket_claims["offer_id"] == OFFER_ID
        assert ticket_claims["grant_id"] == env.grant.grant_id
        assert ticket_claims["source_revision"] == env.offer.source_revision
        assert ticket_claims["principal_scope"] == SCOPE

        binding = env.app.state.media_playback.active_owner_binding(
            principal_scope=SCOPE,
            principal_user_id=USER_ID,
            owner_id="receiver:" + DEVICE_ID,
        )
        assert binding is not None
        assert binding.session_id == payload["session_id"]
        assert binding.generation == payload["generation"]
        assert binding.offer_id == OFFER_ID
        assert binding.encoder_id == "direct"
        assert binding.destination_id == "kodi:" + DEVICE_ID

        # A reconnected request uses only the snapshotted handle; no lease
        # token was ever returned to the client or accepted from it.
        handle = {
            "session_id": payload["session_id"],
            "generation": payload["generation"],
        }
        # Every control POST is write-scoped, including observe.
        read_only_observe = client.post(
            "/api/v1/media/receiver/control",
            json={**handle, "action": "observe"},
            headers=read_headers,
        )
        assert read_only_observe.status_code == 403
        observed = client.post(
            "/api/v1/media/receiver/control",
            json={**handle, "action": "observe"},
            headers=write_headers,
        )
        assert observed.status_code == 200, observed.text
        assert observed.json()["state"] == "playing"
        assert ticket not in observed.text

        denied = client.post(
            "/api/v1/media/receiver/control",
            json={**handle, "action": "pause"},
            headers=read_headers,
        )
        assert denied.status_code == 403

        paused = client.post(
            "/api/v1/media/receiver/control",
            json={**handle, "action": "pause"},
            headers=write_headers,
        )
        assert paused.status_code == 200, paused.text
        assert paused.json()["state"] == "paused"
        assert paused.json()["speed"] == 0
        assert ticket not in paused.text

        sought = client.post(
            "/api/v1/media/receiver/control",
            json={**handle, "action": "seek", "position_seconds": 42},
            headers=write_headers,
        )
        assert sought.status_code == 200, sought.text
        assert sought.json()["position_ms"] == 42_000

        resumed = client.post(
            "/api/v1/media/receiver/control",
            json={**handle, "action": "resume"},
            headers=write_headers,
        )
        assert resumed.status_code == 200, resumed.text
        assert resumed.json()["state"] == "playing"

        stopped = client.post(
            "/api/v1/media/receiver/control",
            json={**handle, "action": "stop"},
            headers=write_headers,
        )
        assert stopped.status_code == 200, stopped.text
        assert stopped.json()["state"] == "stopped"
        assert stopped.json()["active"] is False

        stale = client.post(
            "/api/v1/media/receiver/control",
            json={**handle, "action": "pause"},
            headers=write_headers,
        )
        assert stale.status_code == 409
        assert stale.json()["detail"]["code"] == "media_receiver_stale_control"
        assert fake.effect_calls() == [
            "Player.Open", "Player.PlayPause", "Player.Seek", "Player.PlayPause", "Player.Stop",
        ]

    assert env.app.state.media_playback.active_owner_binding(
        principal_scope=SCOPE,
        principal_user_id=USER_ID,
        owner_id="receiver:" + DEVICE_ID,
    ) is None


def test_build_app_receiver_enforces_lease_expiry_and_grant_revocation_before_effects(
    tmp_path, monkeypatch,
):
    now = [1000.0]
    registry = PlaybackOwnerRegistry(clock=lambda: now[0])
    fake = FakeKodi()
    env = _production_app(
        tmp_path, monkeypatch, fake, opt_in=True, registry=registry,
    )
    headers = _auth_headers(env.keypair, scopes=("read", "write"))
    with TestClient(env.app) as client:
        played = client.post(
            "/api/v1/media/receiver/play",
            json={"offer_id": OFFER_ID},
            headers=headers,
        )
        assert played.status_code == 200, played.text
        payload = played.json()
        handle = {
            "session_id": payload["session_id"],
            "generation": payload["generation"],
        }
        effects_before = list(fake.effect_calls())

        now[0] += registry.ttl_seconds + 1.0
        expired = client.post(
            "/api/v1/media/receiver/control",
            json={**handle, "action": "pause"},
            headers=headers,
        )
        assert expired.status_code == 409
        assert expired.json()["detail"]["code"] == "media_receiver_stale_control"
        assert fake.effect_calls() == effects_before

        # A fresh session after expiry is a new generation; the old handle
        # still cannot control it.
        replacement = client.post(
            "/api/v1/media/receiver/play",
            json={"offer_id": OFFER_ID},
            headers=headers,
        )
        assert replacement.status_code == 200, replacement.text
        assert replacement.json()["generation"] > payload["generation"]
        effects_before = list(fake.effect_calls())
        old_handle = client.post(
            "/api/v1/media/receiver/control",
            json={**handle, "action": "pause"},
            headers=headers,
        )
        assert old_handle.status_code == 409
        assert fake.effect_calls() == effects_before

        new_payload = replacement.json()
        new_handle = {
            "session_id": new_payload["session_id"],
            "generation": new_payload["generation"],
        }
        assert env.index.revoke_offer_grant(SCOPE, env.grant.grant_id)
        revoked = client.post(
            "/api/v1/media/receiver/control",
            json={**new_handle, "action": "pause"},
            headers=headers,
        )
        assert revoked.status_code == 403
        assert revoked.json()["detail"]["code"] == "media_receiver_denied"
        assert fake.effect_calls() == effects_before
        assert env.app.state.media_playback.active_owner_binding(
            principal_scope=SCOPE,
            principal_user_id=USER_ID,
            owner_id="receiver:" + DEVICE_ID,
        ) is None


@pytest.mark.asyncio
async def test_build_app_receiver_serializes_concurrent_effects(tmp_path, monkeypatch):
    fake = FakeKodi()
    fake.delays["Player.Seek"] = 0.05
    env = _production_app(tmp_path, monkeypatch, fake, opt_in=True)
    headers = _auth_headers(env.keypair, scopes=("read", "write"))
    transport = httpx.ASGITransport(app=env.app)
    async with _REAL_ASYNC_CLIENT(
        transport=transport, base_url="http://testserver", headers=headers,
    ) as client:
        played = await client.post(
            "/api/v1/media/receiver/play", json={"offer_id": OFFER_ID},
        )
        assert played.status_code == 200, played.text
        payload = played.json()
        handle = {
            "session_id": payload["session_id"],
            "generation": payload["generation"],
        }
        first, second = await asyncio.gather(
            client.post(
                "/api/v1/media/receiver/control",
                json={**handle, "action": "seek", "position_seconds": 20},
            ),
            client.post(
                "/api/v1/media/receiver/control",
                json={**handle, "action": "seek", "position_seconds": 30},
            ),
        )
        assert first.status_code == 200, first.text
        assert second.status_code == 200, second.text
        assert fake.effect_calls().count("Player.Seek") == 2
        assert fake.max_in_flight["Player.Seek"] == 1
        final = await client.post(
            "/api/v1/media/receiver/control",
            json={**handle, "action": "observe"},
        )
        assert final.status_code == 200
        assert final.json()["position_ms"] == 30_000


@pytest.mark.parametrize(
    "kodi_url",
    [
        "https://kodi.lan",
        "https://kodi.lan:8443/kodi",
        "http://127.0.0.1:8080",
        "http://localhost:8080",
        "http://[::1]:8080",
    ],
)
def test_kodi_rpc_url_policy_allows_https_and_loopback_http_with_credentials(
    tmp_path, monkeypatch, kodi_url,
):
    fake = FakeKodi()
    env = _isolated_app(tmp_path, monkeypatch, fake, kodi_url=kodi_url)
    with env.client as client:
        response = client.post(
            "/api/v1/media/receiver/play",
            json={"offer_id": OFFER_ID},
            headers={"Authorization": "Bearer write"},
        )
    assert response.status_code == 200, response.text
    assert fake.effect_calls() == ["Player.Open"]
    assert fake.auth
    assert all(auth == ("kodi-user", "kodi-password") for auth in fake.auth)
    assert env.calls["issue_ticket"] == [USER_ID]


@pytest.mark.parametrize(
    "kodi_url",
    [
        "",
        "http://kodi.lan",
        "http://10.0.0.5:8080",
        "http://0.0.0.0:8080",
        "https://[::1",
        "not a url",
        "https://user:super-secret-pass@kodi.lan",
        "https://kodi.lan:99999",
        "https://kodi.lan?x=1",
        "https://kodi.lan#frag",
        "https://kodi.lan\\@evil.lan",
        "ftp://kodi.lan",
    ],
)
def test_unsafe_or_malformed_kodi_rpc_url_rejected_before_ticket_or_rpc(
    tmp_path, monkeypatch, kodi_url,
):
    fake = FakeKodi()
    env = _isolated_app(tmp_path, monkeypatch, fake, kodi_url=kodi_url)
    with env.client as client:
        response = client.post(
            "/api/v1/media/receiver/play",
            json={"offer_id": OFFER_ID},
            headers={"Authorization": "Bearer write"},
        )
    assert response.status_code == 503, response.text
    assert response.json()["detail"]["code"] == "media_receiver_unavailable"
    assert "super-secret-pass" not in response.text
    assert "kodi.lan" not in response.text
    assert env.calls["issue_ticket"] == []
    assert fake.calls == []
    assert env.registry.active_owner_binding(
        principal_scope=SCOPE,
        principal_user_id=USER_ID,
        owner_id="receiver:" + DEVICE_ID,
    ) is None


def test_control_rejects_unsafe_or_changed_remote_config_before_effects(
    tmp_path, monkeypatch,
):
    fake = FakeKodi()
    env = _isolated_app(tmp_path, monkeypatch, fake)
    write = {"Authorization": "Bearer write"}
    with env.client as client:
        played = client.post(
            "/api/v1/media/receiver/play",
            json={"offer_id": OFFER_ID},
            headers=write,
        )
        assert played.status_code == 200, played.text
        payload = played.json()
        handle = {
            "session_id": payload["session_id"],
            "generation": payload["generation"],
        }
        effects_before = list(fake.effect_calls())

        env.router.config.kodi_url = "http://remote-kodi.lan"
        unsafe_kodi = client.post(
            "/api/v1/media/receiver/control",
            json={**handle, "action": "pause"},
            headers=write,
        )
        assert unsafe_kodi.status_code == 503
        assert unsafe_kodi.json()["detail"]["code"] == "media_receiver_unavailable"
        assert "remote-kodi.lan" not in unsafe_kodi.text
        assert fake.effect_calls() == effects_before

        env.router.config.kodi_url = "https://[::1"
        malformed_kodi = client.post(
            "/api/v1/media/receiver/control",
            json={**handle, "action": "pause"},
            headers=write,
        )
        assert malformed_kodi.status_code == 503
        assert fake.effect_calls() == effects_before

        env.router.config.kodi_url = "https://kodi.lan"
        env.router.config.receiver_content_origin = "http://remote-controller.lan"
        unsafe_origin = client.post(
            "/api/v1/media/receiver/control",
            json={**handle, "action": "pause"},
            headers=write,
        )
        assert unsafe_origin.status_code == 503
        assert "remote-controller.lan" not in unsafe_origin.text
        assert fake.effect_calls() == effects_before

        env.router.config.receiver_content_origin = ORIGIN
        for mutate, restore in (
            (
                lambda: setattr(env.router.config, "kodi_url", "https://other-kodi.lan"),
                lambda: setattr(env.router.config, "kodi_url", "https://kodi.lan"),
            ),
            (
                lambda: setattr(env.router.config, "receiver_content_origin", "https://other-controller.lan"),
                lambda: setattr(env.router.config, "receiver_content_origin", ORIGIN),
            ),
            (
                lambda: setattr(env.router.config, "kodi_password", "rotated-password"),
                lambda: setattr(env.router.config, "kodi_password", "kodi-password"),
            ),
        ):
            mutate()
            changed = client.post(
                "/api/v1/media/receiver/control",
                json={**handle, "action": "pause"},
                headers=write,
            )
            assert changed.status_code == 409, changed.text
            assert changed.json()["detail"]["code"] == "media_receiver_stale_control"
            assert fake.effect_calls() == effects_before
            restore()

        paused = client.post(
            "/api/v1/media/receiver/control",
            json={**handle, "action": "pause"},
            headers=write,
        )
        assert paused.status_code == 200, paused.text
        assert paused.json()["state"] == "paused"
        assert fake.effect_calls() == [*effects_before, "Player.PlayPause"]


def test_isolated_router_verifies_active_grant_before_ticket_and_exact_offer_binding(
    tmp_path, monkeypatch,
):
    fake = FakeKodi()
    env = _isolated_app(tmp_path, monkeypatch, fake)
    original_authorize = env.index.authorize_delivery_offer
    original_active = env.index.offer_grant_is_active
    events: list[tuple] = []
    ticket_counts_at_active: list[int] = []

    def authorize(principal_scope, offer_id, *args, **kwargs):
        events.append(("authorize", principal_scope, offer_id))
        return original_authorize(principal_scope, offer_id, *args, **kwargs)

    def active(principal_scope, offer_id, grant_id, *, expected_offer, at=None):
        ticket_counts_at_active.append(len(env.calls["issue_ticket"]))
        events.append(("active", principal_scope, offer_id, grant_id, expected_offer))
        return original_active(
            principal_scope, offer_id, grant_id,
            expected_offer=expected_offer, at=at,
        )

    monkeypatch.setattr(env.index, "authorize_delivery_offer", authorize)
    monkeypatch.setattr(env.index, "offer_grant_is_active", active)
    with env.client as client:
        played = client.post(
            "/api/v1/media/receiver/play",
            json={"offer_id": OFFER_ID},
            headers={"Authorization": "Bearer write"},
        )
    assert played.status_code == 200, played.text
    assert env.calls["issue_ticket"] == [USER_ID]
    assert fake.effect_calls() == ["Player.Open"]
    expected_offer = env.index.get_delivery_offer(SCOPE, OFFER_ID)
    assert events[0] == ("authorize", SCOPE, OFFER_ID)
    assert events[1] == (
        "active", SCOPE, OFFER_ID, "grant:one", expected_offer,
    )
    assert ticket_counts_at_active[0] == 0
    assert len(ticket_counts_at_active) >= 1


def test_isolated_router_inactive_grant_denies_before_ticket_or_kodi(
    tmp_path, monkeypatch,
):
    fake = FakeKodi()
    env = _isolated_app(tmp_path, monkeypatch, fake)
    monkeypatch.setattr(
        env.index, "offer_grant_is_active",
        lambda *_args, **_kwargs: False,
    )
    with env.client as client:
        response = client.post(
            "/api/v1/media/receiver/play",
            json={"offer_id": OFFER_ID},
            headers={"Authorization": "Bearer write"},
        )
    assert response.status_code == 403
    assert response.json()["detail"]["code"] == "media_receiver_denied"
    assert TICKET not in response.text
    assert env.calls["issue_ticket"] == []
    assert fake.calls == []
    assert env.registry.active_owner_binding(
        principal_scope=SCOPE,
        principal_user_id=USER_ID,
        owner_id="receiver:" + DEVICE_ID,
    ) is None


def test_isolated_router_rejects_mismatched_authorized_offer_or_grant_scope(
    tmp_path, monkeypatch,
):
    fake = FakeKodi()
    env = _isolated_app(tmp_path, monkeypatch, fake)
    original = env.index.authorize_delivery_offer

    def wrong_offer(principal_scope, offer_id, *args, **kwargs):
        offer, grant = original(principal_scope, offer_id, *args, **kwargs)
        return replace(offer, offer_id=OTHER_OFFER_ID), grant

    monkeypatch.setattr(env.index, "authorize_delivery_offer", wrong_offer)
    with env.client as client:
        wrong_a = client.post(
            "/api/v1/media/receiver/play",
            json={"offer_id": OFFER_ID},
            headers={"Authorization": "Bearer write"},
        )
        assert wrong_a.status_code == 404

        def wrong_scope(principal_scope, offer_id, *args, **kwargs):
            offer, grant = original(principal_scope, offer_id, *args, **kwargs)
            return offer, replace(grant, principal_scope="viewer:other")

        monkeypatch.setattr(env.index, "authorize_delivery_offer", wrong_scope)
        wrong_b = client.post(
            "/api/v1/media/receiver/play",
            json={"offer_id": OFFER_ID},
            headers={"Authorization": "Bearer write"},
        )
        assert wrong_b.status_code == 404

        def wrong_grant_offer(principal_scope, offer_id, *args, **kwargs):
            offer, grant = original(principal_scope, offer_id, *args, **kwargs)
            return offer, replace(grant, offer_id=OTHER_OFFER_ID)

        monkeypatch.setattr(env.index, "authorize_delivery_offer", wrong_grant_offer)
        wrong_c = client.post(
            "/api/v1/media/receiver/play",
            json={"offer_id": OFFER_ID},
            headers={"Authorization": "Bearer write"},
        )
        assert wrong_c.status_code == 404
    assert env.calls["issue_ticket"] == []
    assert fake.calls == []


def test_build_app_receiver_works_with_shared_sqlite_registry(tmp_path, monkeypatch):
    state_dir = tmp_path / "state"
    state_dir.mkdir(mode=0o700, exist_ok=True)
    os.chmod(state_dir, 0o700)
    db_path = state_dir / "playback.sqlite"
    monkeypatch.setenv("OZMA_MEDIA_PLAYBACK_DB", str(db_path))
    fake = FakeKodi()
    keypair = IdentityKeyPair.generate()
    index, offer, grant = _build_index(tmp_path)
    other_offer = replace(offer, offer_id=OTHER_OFFER_ID)
    other_grant = replace(grant, grant_id="grant:two", offer_id=OTHER_OFFER_ID)
    assert index.put_delivery_offer(other_offer)
    index.put_offer_grant(other_grant)

    dir_a = tmp_path / "a"
    dir_b = tmp_path / "b"
    dir_a.mkdir()
    dir_b.mkdir()
    env_a = _production_app(
        dir_a, monkeypatch, fake, opt_in=True, index=index, grant=grant, keypair=keypair,
    )
    env_b = _production_app(
        dir_b, monkeypatch, fake, opt_in=True, index=index, grant=grant, keypair=keypair,
    )
    registry_a = env_a.app.state.media_playback
    registry_b = env_b.app.state.media_playback
    assert isinstance(registry_a, SqlitePlaybackOwnerRegistry)
    assert isinstance(registry_b, SqlitePlaybackOwnerRegistry)
    assert registry_a is not registry_b
    assert db_path.exists()
    headers = _auth_headers(keypair, scopes=("read", "write"))

    with TestClient(env_a.app) as client_a, TestClient(env_b.app) as client_b:
        played_a = client_a.post(
            "/api/v1/media/receiver/play",
            json={"offer_id": OFFER_ID},
            headers=headers,
        )
        assert played_a.status_code == 200, played_a.text
        payload_a = played_a.json()
        handle_a = {
            "session_id": payload_a["session_id"],
            "generation": payload_a["generation"],
        }
        assert fake.effect_calls() == ["Player.Open"]

        # The other app cannot reuse A's handle (its adapter/token is private
        # to A's process-local session map) and cannot steal the shared lease.
        from_other_app = client_b.post(
            "/api/v1/media/receiver/control",
            json={**handle_a, "action": "observe"},
            headers=headers,
        )
        assert from_other_app.status_code == 409
        different_offer_conflict = client_b.post(
            "/api/v1/media/receiver/play",
            json={"offer_id": OTHER_OFFER_ID},
            headers=headers,
        )
        assert different_offer_conflict.status_code == 409
        assert different_offer_conflict.json()["detail"]["code"] == "media_receiver_conflict"
        active_still = registry_a.active_owner_binding(
            principal_scope=SCOPE,
            principal_user_id=USER_ID,
            owner_id="receiver:" + DEVICE_ID,
        )
        assert active_still is not None
        assert active_still.session_id == payload_a["session_id"]
        conflict = client_b.post(
            "/api/v1/media/receiver/play",
            json={"offer_id": OFFER_ID},
            headers=headers,
        )
        assert conflict.status_code == 409, conflict.text
        assert conflict.json()["detail"]["code"] == "media_receiver_conflict"
        assert fake.effect_calls() == ["Player.Open"]

        stopped_a = client_a.post(
            "/api/v1/media/receiver/control",
            json={**handle_a, "action": "stop"},
            headers=headers,
        )
        assert stopped_a.status_code == 200, stopped_a.text
        assert stopped_a.json()["state"] == "stopped"
        assert fake.effect_calls() == ["Player.Open", "Player.Stop"]

        played_b = client_b.post(
            "/api/v1/media/receiver/play",
            json={"offer_id": OFFER_ID},
            headers=headers,
        )
        assert played_b.status_code == 200, played_b.text
        payload_b = played_b.json()
        assert payload_b["generation"] > payload_a["generation"]
        handle_b = {
            "session_id": payload_b["session_id"],
            "generation": payload_b["generation"],
        }
        paused_b = client_b.post(
            "/api/v1/media/receiver/control",
            json={**handle_b, "action": "pause"},
            headers=headers,
        )
        assert paused_b.status_code == 200, paused_b.text
        assert paused_b.json()["state"] == "paused"
        assert fake.effect_calls() == [
            "Player.Open", "Player.Stop", "Player.Open", "Player.PlayPause",
        ]
