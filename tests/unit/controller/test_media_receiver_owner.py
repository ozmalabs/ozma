from __future__ import annotations

from datetime import datetime, timedelta, timezone
import hashlib
from types import SimpleNamespace
from urllib.parse import quote

import httpx
import pytest

from controller import media_router as media_router_module
from controller.delivery_offers import (
    DeliveryOffer,
    OfferEvidence,
    OfferEvidenceKind,
    OfferGrant,
    OfferReadiness,
)
from controller.media_index import MediaIndex, ProviderMediaItem
from controller.media_playback import (
    PlaybackConflictError,
    PlaybackOwnerRegistry,
    PlaybackSessionBinding,
)
from controller.media_receiver_owner import (
    RECEIVER_OWNER_PREFIX,
    KodiReceiverOwner,
    ReceiverOwnerConfig,
    ReceiverOwnerConflictError,
    ReceiverOwnerDeniedError,
    ReceiverOwnerOutcomeUnknownError,
    ReceiverOwnerStaleError,
    ReceiverOwnerValidationError,
    ReceiverPlaybackHandle,
)
from controller.media_router import MediaRouter, MediaRouterConfig

SCOPE = "viewer:user-1"
USER_ID = "user-1"
OFFER_ID = "offer:one"
OTHER_OFFER_ID = "offer:other"
ORIGIN = "https://controller.lan"
TICKET = "header.payload.signature-secret"
ENCODER_ID = "encoder:controller-media"
DESTINATION_ID = "destination:lounge-tv"
DEVICE_ID = "kodi-lounge-1"


def content_url(offer_id: str = OFFER_ID, origin: str = ORIGIN) -> str:
    return f"{origin}/api/v1/media/offers/{quote(offer_id, safe='')}/content"


def bad_envelope() -> dict:
    return {"jsonrpc": "2.0", "id": 999, "result": "OK"}


def kodi_time(seconds: float) -> dict:
    total_ms = int(round(seconds * 1000))
    return {
        "hours": total_ms // 3_600_000,
        "minutes": (total_ms % 3_600_000) // 60_000,
        "seconds": (total_ms % 60_000) // 1000,
        "milliseconds": total_ms % 1000,
    }


class OfflineJsonRpcClient:
    """httpx.AsyncClient stand-in that speaks to an in-memory fake Kodi."""

    def __init__(self, backend: "FakeKodi", **_kwargs) -> None:
        self.backend = backend

    async def __aenter__(self) -> "OfflineJsonRpcClient":
        return self

    async def __aexit__(self, *_args) -> None:
        return None

    async def post(self, url: str, *, json=None, auth=None) -> httpx.Response:
        self.backend.auth.append(auth)
        return httpx.Response(
            200,
            json=self.backend.dispatch(json),
            request=httpx.Request("POST", url),
        )


class FakeKodi:
    """Small offline Kodi JSON-RPC backend with real MediaRouter envelopes."""

    def __init__(self) -> None:
        self.calls: list[tuple[str, dict]] = []
        self.auth: list[tuple[str, str] | None] = []
        self.active: dict[int, dict] = {}
        self.next_player_id = 7
        self.hooks: dict[str, list] = {}

    def once(self, method: str, hook) -> None:
        self.hooks.setdefault(method, []).append(hook)

    def effect_calls(self) -> list[str]:
        return [
            method for method, _params in self.calls
            if method in {"Player.Open", "Player.PlayPause", "Player.Seek", "Player.Stop"}
        ]

    def _hook_for(self, method: str):
        pending = self.hooks.get(method)
        if pending:
            return pending.pop(0)
        return None

    def default_result(self, method: str, params: dict):
        if method == "Player.GetActivePlayers":
            return [
                {"playerid": player_id, "type": info["type"]}
                for player_id, info in sorted(self.active.items())
            ]
        if method == "Player.GetItem":
            player_id = params["playerid"]
            info = self.active[player_id]
            return {
                "item": {
                    "id": info.get("id", 0),
                    "type": info.get("item_type", "unknown"),
                    "title": info.get("title", "Granted offer"),
                    # Deliberately includes the Cookie suffix so tests prove
                    # the adapter never surfaces or retains it.
                    "file": info["file"],
                },
            }
        if method == "Player.GetProperties":
            player_id = params["playerid"]
            info = self.active[player_id]
            return {
                "time": kodi_time(info["position"]),
                "totaltime": kodi_time(info.get("duration", 120.0)),
                "speed": info["speed"],
            }
        if method == "Player.Open":
            file_value = params["item"]["file"]
            # Kodi's Player.Open replaces the active video playback on the
            # receiver; it does not leave two video players contending.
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
                "file": file_value,
                "position": 12.0,
                "duration": 120.0,
                "speed": 1,
            }
            return "OK"
        if method == "Player.PlayPause":
            player_id = params["playerid"]
            info = self.active[player_id]
            info["speed"] = 1 if params["play"] else 0
            return {"speed": info["speed"]}
        if method == "Player.Seek":
            player_id = params["playerid"]
            info = self.active[player_id]
            value = params["value"]
            time_value = value["time"] if isinstance(value, dict) and "time" in value else value
            info["position"] = (
                float(time_value.get("hours", 0)) * 3600
                + float(time_value.get("minutes", 0)) * 60
                + float(time_value.get("seconds", 0))
                + float(time_value.get("milliseconds", 0)) / 1000
            )
            return {"time": kodi_time(info["position"])}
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
        hook = self._hook_for(method)
        if hook is not None:
            result = hook(self, params, lambda: self.default_result(method, params))
        else:
            result = self.default_result(method, params)
        if isinstance(result, dict) and result.get("jsonrpc") == "2.0":
            return result
        return {"jsonrpc": "2.0", "id": payload["id"], "result": result}


def build_index(
    tmp_path,
    *,
    offer_id: str = OFFER_ID,
    scope: str = SCOPE,
    provider_item_id: str = "jf-1",
    source_revision: str = "r1",
    grant_id: str = "grant:one",
):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    now = datetime.now(timezone.utc)
    index.sync(
        "jellyfin",
        scope,
        [
            ProviderMediaItem(
                provider="jellyfin",
                provider_item_id=provider_item_id,
                principal_scope=scope,
                title="Arrival",
                media_type="movie",
                release_year=2016,
                source_revision=source_revision,
                provider_ids={"tmdb": "329865"},
                raw_reference={"Id": provider_item_id},
                observed_at=now.isoformat(),
            ),
        ],
        cursor="c1",
        completed=True,
        full_scan=True,
    )
    content = b"offline synthetic media bytes"
    content_hash = hashlib.sha256(content).hexdigest()
    path_hash = hashlib.sha256(
        str((tmp_path / "Arrival.mp4").resolve()).encode(),
    ).hexdigest()
    evidence = OfferEvidence(
        kind=OfferEvidenceKind.destination_readback,
        source_revision=source_revision,
        observed_at=now,
        reference="jellyfin:jf-1:source-1",
        provider_item_id=provider_item_id,
        content_sha256=content_hash,
        destination_path_sha256=path_hash,
        video_codec="h264",
        width=1280,
        height=720,
    )
    offer = DeliveryOffer(
        offer_id=offer_id,
        work_id="movie:tmdb:329865",
        edition_id="edition:jf-1",
        rendition_id="h264-720p",
        provider="jellyfin",
        provider_item_id=provider_item_id,
        principal_scope=scope,
        source_revision=source_revision,
        readiness=OfferReadiness.ready,
        observed_at=now,
        width=1280,
        height=720,
        video_codec="h264",
        verified_readiness_evidence=evidence,
    )
    grant = OfferGrant(
        grant_id=grant_id,
        offer_id=offer_id,
        principal_scope=scope,
        permissions=frozenset({"playback.read"}),
        valid_from=now - timedelta(minutes=1),
        valid_until=now + timedelta(minutes=10),
    )
    index.put_delivery_offer(offer)
    index.put_offer_grant(grant)
    return index, offer, grant


def make_config(**overrides) -> ReceiverOwnerConfig:
    values = {
        "device_id": DEVICE_ID,
        "offer_id": OFFER_ID,
        "encoder_id": ENCODER_ID,
        "destination_id": DESTINATION_ID,
        "target": "lounge",
    }
    values.update(overrides)
    return ReceiverOwnerConfig(**values)


@pytest.fixture
def env(tmp_path, monkeypatch):
    fake = FakeKodi()
    monkeypatch.setattr(
        media_router_module.httpx,
        "AsyncClient",
        lambda **kwargs: OfflineJsonRpcClient(fake, **kwargs),
    )
    router = MediaRouter(
        MediaRouterConfig(
            kodi_url="http://kodi.invalid",
            kodi_user="kodi-user",
            kodi_password="kodi-password",
            receiver_content_origin=ORIGIN,
        )
    )
    index, offer, grant = build_index(tmp_path)
    registry = PlaybackOwnerRegistry()
    config = make_config()
    owner = KodiReceiverOwner(
        router=router,
        registry=registry,
        index=index,
        principal_scope=SCOPE,
        principal_user_id=USER_ID,
        config=config,
        observation_timeout=0.08,
        poll_interval=0.005,
    )
    return SimpleNamespace(
        fake=fake,
        router=router,
        index=index,
        offer=offer,
        grant=grant,
        registry=registry,
        config=config,
        owner=owner,
    )


@pytest.mark.asyncio
async def test_play_uses_stable_lease_and_independently_observes_kodi_player(env):
    snapshot = await env.owner.play(
        content_url=content_url(), ticket=TICKET,
    )

    assert snapshot.owner_id == RECEIVER_OWNER_PREFIX + DEVICE_ID
    assert snapshot.device_id == DEVICE_ID
    assert snapshot.offer_id == OFFER_ID
    assert snapshot.encoder_id == ENCODER_ID
    assert snapshot.destination_id == DESTINATION_ID
    assert snapshot.state == "playing"
    assert snapshot.active is True
    assert snapshot.feedback_available is True
    assert snapshot.confirmed is True
    assert snapshot.player_id == 7
    assert snapshot.media_type == "granted_offer"
    assert snapshot.position_ms == 12_000
    assert snapshot.speed == 1

    # The open used the short-lived cookie, but the adapter independently
    # queried the real player identity and position/speed rather than trusting
    # Player.Open's "OK" or its own return value.
    assert env.fake.effect_calls() == ["Player.Open"]
    assert "Player.GetProperties" in [method for method, _ in env.fake.calls]
    open_file = next(
        params["item"]["file"]
        for method, params in env.fake.calls if method == "Player.Open"
    )
    assert open_file == (
        content_url() + "|Cookie=ozma_media_content%3D" + TICKET
    )
    assert TICKET not in str(snapshot.to_dict())
    assert "Cookie" not in str(snapshot.to_dict())
    assert "ozma_media_content" not in str(snapshot)

    binding = env.registry.active_owner_binding(
        principal_scope=SCOPE,
        principal_user_id=USER_ID,
        owner_id=snapshot.owner_id,
    )
    assert isinstance(binding, PlaybackSessionBinding)
    assert binding.session_id == snapshot.session_id
    assert binding.generation == snapshot.generation
    assert binding.offer_id == OFFER_ID
    assert binding.encoder_id == ENCODER_ID
    assert binding.destination_id == DESTINATION_ID
    assert binding.grant_id == env.grant.grant_id
    assert binding.offer == env.offer

    observed = env.registry.read_session(
        principal_scope=SCOPE,
        principal_user_id=USER_ID,
        session_id=snapshot.session_id,
    )
    assert observed.state == "playing"
    assert observed.position_ms == 12_000
    assert observed.sequence == 1
    assert observed.active is True
    assert TICKET not in str(observed.to_dict())


@pytest.mark.asyncio
async def test_play_rejects_wrong_offer_url_and_noncanonical_target_before_effect(env):
    with pytest.raises(ReceiverOwnerValidationError) as error:
        await env.owner.play(
            content_url=content_url(OTHER_OFFER_ID), ticket=TICKET,
        )
    assert TICKET not in str(error.value)
    assert env.fake.calls == []
    assert env.registry.active_owner_binding(
        principal_scope=SCOPE,
        principal_user_id=USER_ID,
        owner_id=env.owner.owner_id,
    ) is None

    for target in ("TV", "bedroom", "lounge TV"):
        with pytest.raises(ValueError, match="canonical Kodi destination"):
            KodiReceiverOwner(
                router=env.router,
                registry=env.registry,
                index=env.index,
                principal_scope=SCOPE,
                principal_user_id=USER_ID,
                config=make_config(target=target),
            )


@pytest.mark.asyncio
async def test_exclusive_owner_conflict_does_not_steal_or_reopen(env):
    first = await env.owner.play(content_url=content_url(), ticket=TICKET)

    with pytest.raises(ReceiverOwnerConflictError):
        await env.owner.play(content_url=content_url(), ticket=TICKET)

    assert env.fake.effect_calls() == ["Player.Open"]
    binding = env.registry.active_owner_binding(
        principal_scope=SCOPE,
        principal_user_id=USER_ID,
        owner_id=env.owner.owner_id,
    )
    assert binding is not None
    assert binding.session_id == first.session_id
    assert binding.generation == first.generation

    paused = await env.owner.pause(first.handle)
    assert paused.state == "paused"
    assert paused.speed == 0
    assert paused.session_id == first.session_id


@pytest.mark.asyncio
async def test_control_observes_position_speed_and_reports_into_registry(env):
    played = await env.owner.play(content_url=content_url(), ticket=TICKET)
    handle = played.handle

    paused = await env.owner.pause(handle)
    assert paused.state == "paused"
    assert paused.speed == 0
    assert paused.feedback_available is True
    assert paused.confirmed is True
    observed = env.registry.read_session(
        principal_scope=SCOPE,
        principal_user_id=USER_ID,
        session_id=handle.session_id,
    )
    assert observed.state == "paused"
    assert observed.sequence == 2

    sought = await env.owner.seek(handle, 42)
    assert sought.position_ms == 42_000
    assert sought.state == "paused"
    assert sought.speed == 0
    observed = env.registry.read_session(
        principal_scope=SCOPE,
        principal_user_id=USER_ID,
        session_id=handle.session_id,
    )
    assert observed.state == "paused"
    assert observed.position_ms == 42_000
    assert observed.sequence == 3

    resumed = await env.owner.resume(handle)
    assert resumed.state == "playing"
    assert resumed.speed == 1
    observed = env.registry.read_session(
        principal_scope=SCOPE,
        principal_user_id=USER_ID,
        session_id=handle.session_id,
    )
    assert observed.state == "playing"
    assert observed.sequence == 4

    # External Kodi changes are reflected by independent observation, and a
    # transport transition updates the registry without an effect command.
    env.fake.active[7]["position"] = 55.5
    env.fake.active[7]["speed"] = 0
    observed_snapshot = await env.owner.observe(handle)
    assert observed_snapshot.state == "paused"
    assert observed_snapshot.position_ms == 55_500
    assert observed_snapshot.speed == 0
    observed = env.registry.read_session(
        principal_scope=SCOPE,
        principal_user_id=USER_ID,
        session_id=handle.session_id,
    )
    assert observed.state == "paused"
    assert observed.position_ms == 55_500
    assert observed.sequence == 5


@pytest.mark.asyncio
async def test_lost_open_reply_reconciles_by_identity_without_duplicate_open(env):
    def lost_after_open(fake, params, default):
        default()
        return bad_envelope()

    env.fake.once("Player.Open", lost_after_open)
    snapshot = await env.owner.play(content_url=content_url(), ticket=TICKET)

    assert snapshot.state == "playing"
    assert snapshot.player_id == 7
    assert snapshot.position_ms == 12_000
    assert snapshot.speed == 1
    assert snapshot.confirmed is True
    assert env.fake.effect_calls() == ["Player.Open"]
    assert TICKET not in str(snapshot.to_dict())
    assert TICKET not in str(env.registry.read_session(
        principal_scope=SCOPE,
        principal_user_id=USER_ID,
        session_id=snapshot.session_id,
    ).to_dict())


@pytest.mark.asyncio
async def test_lost_open_with_no_observable_player_is_unknown_and_not_retried(env):
    env.fake.once("Player.Open", lambda _fake, _params, _default: bad_envelope())

    with pytest.raises(ReceiverOwnerOutcomeUnknownError) as error:
        await env.owner.play(content_url=content_url(), ticket=TICKET)

    assert error.value.code == "media_receiver_outcome_unknown"
    assert TICKET not in str(error.value)
    assert env.fake.effect_calls() == ["Player.Open"]
    # The ambiguous lease is retained so a second start cannot duplicate open.
    with pytest.raises(ReceiverOwnerConflictError):
        await env.owner.play(content_url=content_url(), ticket=TICKET)
    assert env.fake.effect_calls() == ["Player.Open"]


@pytest.mark.asyncio
async def test_lost_pause_reply_reconciles_from_observed_speed_without_duplicate(env):
    played = await env.owner.play(content_url=content_url(), ticket=TICKET)

    def lost_pause(fake, params, default):
        result = default()
        # Force MediaRouter.control's own readback to fail as well so the
        # adapter itself must reconcile the ambiguous effect.
        fake.once(
            "Player.GetProperties",
            lambda _fake2, _params2, _default2: bad_envelope(),
        )
        return {"jsonrpc": "2.0", "id": 999, "result": result}

    env.fake.once("Player.PlayPause", lost_pause)
    paused = await env.owner.pause(played.handle)

    assert paused.state == "paused"
    assert paused.speed == 0
    assert paused.confirmed is True
    assert env.fake.effect_calls().count("Player.PlayPause") == 1
    assert env.fake.effect_calls().count("Player.Open") == 1


@pytest.mark.asyncio
async def test_ambiguous_seek_without_effect_is_not_retried(env):
    played = await env.owner.play(content_url=content_url(), ticket=TICKET)

    env.fake.once(
        "Player.Seek",
        lambda _fake, _params, _default: bad_envelope(),
    )
    with pytest.raises(ReceiverOwnerOutcomeUnknownError):
        await env.owner.seek(played.handle, 42)

    assert env.fake.effect_calls().count("Player.Seek") == 1
    assert env.fake.active[7]["position"] == 12.0
    # The failed ambiguous command did not invent paused/seeked state.
    observed = env.registry.read_session(
        principal_scope=SCOPE,
        principal_user_id=USER_ID,
        session_id=played.session_id,
    )
    assert observed.state == "playing"


@pytest.mark.asyncio
async def test_lost_seek_reply_reconciles_from_observed_position_without_duplicate(env):
    played = await env.owner.play(content_url=content_url(), ticket=TICKET)

    def lost_seek(fake, params, default):
        result = default()
        fake.once(
            "Player.GetProperties",
            lambda _fake2, _params2, _default2: bad_envelope(),
        )
        return {"jsonrpc": "2.0", "id": 999, "result": result}

    env.fake.once("Player.Seek", lost_seek)
    sought = await env.owner.seek(played.handle, 42)

    assert sought.position_ms == 42_000
    assert sought.confirmed is True
    assert env.fake.effect_calls().count("Player.Seek") == 1
    observed = env.registry.read_session(
        principal_scope=SCOPE,
        principal_user_id=USER_ID,
        session_id=played.session_id,
    )
    assert observed.state == "playing"
    assert observed.position_ms == 42_000


@pytest.mark.asyncio
async def test_stop_confirms_after_lost_reply_and_readback_failure_without_duplicate(env):
    played = await env.owner.play(content_url=content_url(), ticket=TICKET)

    def lost_stop(fake, params, default):
        default()
        fake.once(
            "Player.GetActivePlayers",
            lambda _fake2, _params2, _default2: bad_envelope(),
        )
        return bad_envelope()

    env.fake.once("Player.Stop", lost_stop)
    stopped = await env.owner.stop(played.handle)

    assert stopped.state == "stopped"
    assert stopped.active is False
    assert stopped.confirmed is True
    assert stopped.feedback_available is False
    assert env.fake.effect_calls().count("Player.Stop") == 1
    observed = env.registry.read_session(
        principal_scope=SCOPE,
        principal_user_id=USER_ID,
        session_id=played.session_id,
    )
    assert observed.state == "ended"
    assert observed.active is False
    with pytest.raises(ReceiverOwnerStaleError):
        await env.owner.pause(played.handle)
    assert env.fake.effect_calls().count("Player.Stop") == 1


@pytest.mark.asyncio
async def test_stop_with_feedback_withdrawn_requires_empty_active_video_readback(env):
    played = await env.owner.play(content_url=content_url(), ticket=TICKET)
    withdrawn = env.owner.withdraw_feedback(played.handle)
    assert withdrawn.feedback_available is False
    assert withdrawn.confirmed is False
    assert withdrawn.state == "unknown"
    assert withdrawn.active is True

    # The stop effect is ambiguous and not applied; a player is still active.
    env.fake.once("Player.Stop", lambda _fake, _params, _default: bad_envelope())
    with pytest.raises(ReceiverOwnerOutcomeUnknownError):
        await env.owner.stop(played.handle)

    assert env.fake.effect_calls().count("Player.Stop") == 1
    assert env.fake.active
    # No stop confirmation or transport state is invented after withdrawal:
    # the lease stays active with its last accepted observation unchanged.
    held = env.registry.read_session(
        principal_scope=SCOPE,
        principal_user_id=USER_ID,
        session_id=played.session_id,
    )
    assert held.active is True
    assert held.state == "playing"
    assert held.sequence == 1

    # With feedback withdrawn, stop is confirmed only by independent empty
    # Player.GetActivePlayers readback; the return value is not trusted alone.
    def apply_stop_then_lose_reply(fake, params, default):
        default()
        return bad_envelope()

    env.fake.once("Player.Stop", apply_stop_then_lose_reply)
    stopped = await env.owner.stop(played.handle)
    assert stopped.state == "stopped"
    assert stopped.confirmed is True
    assert stopped.feedback_available is False
    assert env.fake.effect_calls().count("Player.Stop") == 2


@pytest.mark.asyncio
async def test_control_refuses_to_retarget_other_video_when_feedback_or_identity_is_gone(env):
    played = await env.owner.play(content_url=content_url(), ticket=TICKET)
    env.owner.withdraw_feedback(played.handle)
    other_url = content_url(OTHER_OFFER_ID) + "|Cookie=ozma_media_content%3Dother"
    env.fake.active[7]["file"] = other_url
    before_effects = env.fake.effect_calls()

    with pytest.raises(ReceiverOwnerStaleError):
        await env.owner.stop(played.handle)

    assert env.fake.effect_calls() == before_effects
    assert env.fake.active[7]["file"] == other_url
    with pytest.raises(ReceiverOwnerStaleError):
        await env.owner.pause(played.handle)
    assert env.fake.effect_calls() == before_effects

    # Observation also cannot bind to the other offer's player.
    observed = await env.owner.observe(played.handle)
    assert observed.feedback_available is False
    assert observed.confirmed is False
    assert observed.state == "unknown"


@pytest.mark.asyncio
async def test_revoked_grant_invalidates_lease_and_refuses_stale_controls_without_kodi(env):
    played = await env.owner.play(content_url=content_url(), ticket=TICKET)
    assert env.index.revoke_offer_grant(SCOPE, env.grant.grant_id)
    calls_before = len(env.fake.calls)

    with pytest.raises(ReceiverOwnerDeniedError):
        await env.owner.seek(played.handle, 30)

    assert len(env.fake.calls) == calls_before
    assert env.registry.active_owner_binding(
        principal_scope=SCOPE,
        principal_user_id=USER_ID,
        owner_id=env.owner.owner_id,
    ) is None
    with pytest.raises(PlaybackConflictError):
        env.registry.read_session(
            principal_scope=SCOPE,
            principal_user_id=USER_ID,
            session_id=played.session_id,
        )

    # The same handle is now stale and must not touch Kodi or registry effects.
    with pytest.raises(ReceiverOwnerStaleError):
        await env.owner.pause(played.handle)
    assert len(env.fake.calls) == calls_before

    with pytest.raises(ReceiverOwnerDeniedError):
        await env.owner.play(content_url=content_url(), ticket=TICKET)
    assert len(env.fake.calls) == calls_before


@pytest.mark.asyncio
async def test_external_registry_invalidation_and_old_generation_control_are_refused(env):
    played = await env.owner.play(content_url=content_url(), ticket=TICKET)
    assert env.registry.invalidate_session(
        principal_scope=SCOPE,
        principal_user_id=USER_ID,
        session_id=played.session_id,
        generation=played.generation,
    )
    calls_before = len(env.fake.calls)
    with pytest.raises(ReceiverOwnerStaleError):
        await env.owner.control(played.handle, "pause")
    assert len(env.fake.calls) == calls_before

    replacement = await env.owner.play(content_url=content_url(), ticket=TICKET)
    assert replacement.generation > played.generation
    calls_before = len(env.fake.calls)
    with pytest.raises(ReceiverOwnerStaleError):
        await env.owner.pause(played.handle)
    assert len(env.fake.calls) == calls_before

    paused = await env.owner.pause(replacement.handle)
    assert paused.state == "paused"
    assert paused.session_id == replacement.session_id


@pytest.mark.asyncio
async def test_observe_withdraws_feedback_on_unavailable_readback_then_rebinds(env):
    played = await env.owner.play(content_url=content_url(), ticket=TICKET)

    env.fake.once(
        "Player.GetActivePlayers",
        lambda _fake, _params, _default: bad_envelope(),
    )
    lost = await env.owner.observe(played.handle)
    assert lost.feedback_available is False
    assert lost.confirmed is False
    assert lost.state == "unknown"
    assert lost.active is True
    # Lease remains active; observation loss is not a lease release.
    assert env.registry.active_owner_binding(
        principal_scope=SCOPE,
        principal_user_id=USER_ID,
        owner_id=env.owner.owner_id,
    ) is not None

    rebound = await env.owner.observe(played.handle)
    assert rebound.feedback_available is True
    assert rebound.confirmed is True
    assert rebound.state == "playing"
    assert rebound.player_id == 7
    assert rebound.position_ms == 12_000


@pytest.mark.asyncio
async def test_heartbeat_renews_injected_registry_lease_without_changing_state(env):
    played = await env.owner.play(content_url=content_url(), ticket=TICKET)
    before = env.registry.read_session(
        principal_scope=SCOPE,
        principal_user_id=USER_ID,
        session_id=played.session_id,
    )
    renewed = await env.owner.heartbeat(played.handle)
    after = env.registry.read_session(
        principal_scope=SCOPE,
        principal_user_id=USER_ID,
        session_id=played.session_id,
    )
    assert renewed.state == "playing"
    assert renewed.position_ms == 12_000
    assert after.sequence == before.sequence + 1
    assert after.state == before.state
    assert after.position_ms == before.position_ms


@pytest.mark.asyncio
async def test_handle_validation_and_invalidation_are_strict(env):
    with pytest.raises(ReceiverOwnerValidationError):
        await env.owner.control("not-a-handle", "pause")  # type: ignore[arg-type]

    played = await env.owner.play(content_url=content_url(), ticket=TICKET)
    stale = ReceiverPlaybackHandle("other-session", played.generation)
    with pytest.raises(ReceiverOwnerStaleError):
        await env.owner.pause(stale)
    # A stale handle cannot invalidate the live receiver lease.
    with pytest.raises(ReceiverOwnerStaleError):
        env.owner.invalidate(stale)
    assert env.registry.active_owner_binding(
        principal_scope=SCOPE,
        principal_user_id=USER_ID,
        owner_id=env.owner.owner_id,
    ) is not None


@pytest.mark.asyncio
async def test_two_adapters_with_same_device_id_share_one_exclusive_lease(env):
    second = KodiReceiverOwner(
        router=env.router,
        registry=env.registry,
        index=env.index,
        principal_scope=SCOPE,
        principal_user_id=USER_ID,
        config=env.config,
        observation_timeout=0.08,
        poll_interval=0.005,
    )
    first_snapshot = await env.owner.play(content_url=content_url(), ticket=TICKET)

    with pytest.raises(ReceiverOwnerConflictError):
        await second.play(content_url=content_url(), ticket=TICKET)
    assert env.fake.effect_calls() == ["Player.Open"]

    # The owner slot is keyed by stable server device identity, not by the
    # adapter instance; the first adapter still controls its exact lease.
    paused = await env.owner.pause(first_snapshot.handle)
    assert paused.state == "paused"
    with pytest.raises(ReceiverOwnerStaleError):
        await second.pause(first_snapshot.handle)


@pytest.mark.asyncio
async def test_expired_injected_registry_lease_refuses_control_without_kodi(env):
    now = [1000.0]
    registry = PlaybackOwnerRegistry(clock=lambda: now[0])
    owner = KodiReceiverOwner(
        router=env.router,
        registry=registry,
        index=env.index,
        principal_scope=SCOPE,
        principal_user_id=USER_ID,
        config=env.config,
        observation_timeout=0.08,
        poll_interval=0.005,
    )
    played = await owner.play(content_url=content_url(), ticket=TICKET)
    calls_before = len(env.fake.calls)
    now[0] += registry.ttl_seconds + 1.0

    with pytest.raises(ReceiverOwnerStaleError):
        await owner.pause(played.handle)
    assert len(env.fake.calls) == calls_before

    # The expired slot is reuseable only after the registry expires it; no
    # stale handle from the previous session/generation controls the new one.
    replacement = await owner.play(content_url=content_url(), ticket=TICKET)
    assert replacement.generation > played.generation
    calls_before = len(env.fake.calls)
    with pytest.raises(ReceiverOwnerStaleError):
        await owner.pause(played.handle)
    assert len(env.fake.calls) == calls_before
