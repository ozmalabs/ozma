from __future__ import annotations

import json
from datetime import datetime, timedelta, timezone

import pytest
from fastapi.testclient import TestClient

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
from controller.media_playback import (
    PlaybackConflictError,
    PlaybackError,
    PlaybackOwnerRegistry,
)
from controller.scenarios import ScenarioManager
from controller.state import AppState
from controller.transport import IdentityKeyPair

SCOPE = "viewer:user-1"
USER_ID = "user-1"
OFFER_ID = "offer:one"
OWNER_ID = "owner:living-room"


def _offer(*, scope: str = SCOPE, offer_id: str = OFFER_ID, revision: str = "rev-1") -> DeliveryOffer:
    now = datetime(2026, 12, 24, tzinfo=timezone.utc)
    evidence = OfferEvidence(
        kind=OfferEvidenceKind.destination_readback,
        source_revision=revision,
        observed_at=now,
        reference="readback:one",
        provider_item_id="item:one",
        content_sha256="a" * 64,
        destination_path_sha256="b" * 64,
    )
    return DeliveryOffer(
        offer_id=offer_id,
        work_id="work:one",
        edition_id="edition:one",
        rendition_id="rendition:one",
        provider="jellyfin",
        provider_item_id="item:one",
        principal_scope=scope,
        source_revision=revision,
        readiness=OfferReadiness.ready,
        observed_at=now,
        width=1920,
        height=1080,
        video_codec="h264",
        verified_readiness_evidence=evidence,
    )


class FakeMediaIndex:
    def __init__(self, *, scope: str = SCOPE, offer_id: str = OFFER_ID) -> None:
        self.scope = scope
        self.offer = _offer(scope=scope, offer_id=offer_id)
        self.grant = OfferGrant(
            grant_id="grant:one",
            offer_id=offer_id,
            principal_scope=scope,
            permissions=frozenset({"playback.read"}),
            valid_from=datetime(2026, 12, 24, tzinfo=timezone.utc),
            valid_until=datetime(2026, 12, 25, tzinfo=timezone.utc),
        )
        self.authorize_available = True
        self.grant_active = True
        self.calls: list[tuple] = []
        self.continue_watching = [
            {"work_id": "work:one", "edition_id": "edition:one", "position_ms": 9000},
        ]
        self.continue_watching_calls: list[tuple] = []
        self.continue_watching_error: Exception | None = None

    def authorize_delivery_offer(self, principal_scope, offer_id, *, at=None):
        self.calls.append(("authorize", principal_scope, offer_id))
        if (
            not self.authorize_available
            or principal_scope != self.scope
            or offer_id != self.offer.offer_id
            or self.offer.principal_scope != principal_scope
        ):
            return None
        return self.offer, self.grant

    def offer_grant_is_active(
        self, principal_scope, offer_id, grant_id, *, expected_offer, at=None,
    ):
        self.calls.append((
            "active", principal_scope, offer_id, grant_id, expected_offer,
        ))
        return bool(
            self.grant_active
            and principal_scope == self.scope
            and offer_id == self.offer.offer_id
            and grant_id == self.grant.grant_id
            and expected_offer == self.offer
        )

    def list_continue_watching(self, principal_scope, *, limit=20):
        self.continue_watching_calls.append((principal_scope, limit))
        if self.continue_watching_error is not None:
            raise self.continue_watching_error
        return self.continue_watching


class PlaybackClient:
    def __init__(self, tmp_path):
        self.keypair = IdentityKeyPair.generate()
        self.index = FakeMediaIndex()
        self.state = AppState()
        self.app = build_app(
            self.state,
            ScenarioManager(tmp_path / "scenarios.json", self.state),
            auth_config=AuthConfig(enabled=True),
            jwt_keypair=self.keypair,
        )
        self.app.state.media_catalog_runtime = (
            self.index, None, SCOPE, USER_ID,
        )
        self.client = TestClient(self.app)

    def token(self, *, user_id: str = USER_ID, scopes=("read", "write")) -> dict[str, str]:
        return {
            "Authorization": "Bearer " + create_jwt(
                self.keypair, list(scopes), subject=user_id,
            ),
        }

    def open(self, **overrides):
        body = {
            "offer_id": OFFER_ID,
            "owner_id": OWNER_ID,
            "encoder_id": "encoder:nvenc-0",
            "destination_id": "destination:hdmi-1",
        }
        body.update(overrides)
        return self.client.post(
            "/api/v1/media/playback/open", json=body, headers=self.token(),
        )

    def event(self, opened, **overrides):
        body = {
            "session_id": opened["session_id"],
            "generation": opened["generation"],
            "lease_token": opened["lease_token"],
            "sequence": 1,
            "event": "playing",
            "position_ms": 0,
        }
        body.update(overrides)
        return self.client.post(
            "/api/v1/media/playback/event", json=body, headers=self.token(),
        )

    def read(self, session_id: str):
        return self.client.get(
            "/api/v1/media/playback",
            params={"session_id": session_id},
            headers=self.token(),
        )


@pytest.fixture
def playback(tmp_path):
    return PlaybackClient(tmp_path)


def test_open_returns_opaque_secret_and_read_returns_observed_state_without_secret(playback):
    response = playback.open()
    assert response.status_code == 200
    assert response.headers["cache-control"] == "no-store"
    opened = response.json()
    assert set(opened) == {"session_id", "generation", "lease_token"}
    assert opened["generation"] == 1
    assert isinstance(opened["session_id"], str) and len(opened["session_id"]) >= 32
    assert isinstance(opened["lease_token"], str) and len(opened["lease_token"]) >= 32
    assert opened["session_id"] != opened["lease_token"]

    other = playback.open(owner_id="owner:bedroom").json()
    assert other["lease_token"] != opened["lease_token"]
    assert other["session_id"] != opened["session_id"]

    observed = playback.read(opened["session_id"])
    assert observed.status_code == 200
    payload = observed.json()
    assert payload["session_id"] == opened["session_id"]
    assert payload["offer_id"] == OFFER_ID
    assert payload["owner_id"] == OWNER_ID
    assert payload["encoder_id"] == "encoder:nvenc-0"
    assert payload["destination_id"] == "destination:hdmi-1"
    assert payload["state"] == "opening"
    assert payload["generation"] == 1
    assert payload["sequence"] == 0
    assert payload["position_ms"] == 0
    assert payload["active"] is True
    assert "lease_token" not in payload
    assert opened["lease_token"] not in observed.text


def test_open_enforces_bound_principal_and_write_scope(playback):
    unauthenticated = playback.client.post(
        "/api/v1/media/playback/open",
        json={
            "offer_id": OFFER_ID, "owner_id": OWNER_ID,
            "encoder_id": "encoder:a", "destination_id": "destination:a",
        },
    )
    assert unauthenticated.status_code == 401
    read_only = playback.client.post(
        "/api/v1/media/playback/open",
        json={
            "offer_id": OFFER_ID, "owner_id": OWNER_ID,
            "encoder_id": "encoder:a", "destination_id": "destination:a",
        },
        headers=playback.token(scopes=("read",)),
    )
    assert read_only.status_code == 403
    wrong_user = playback.client.post(
        "/api/v1/media/playback/open",
        json={
            "offer_id": OFFER_ID, "owner_id": OWNER_ID,
            "encoder_id": "encoder:a", "destination_id": "destination:a",
        },
        headers=playback.token(user_id="user-2"),
    )
    assert wrong_user.status_code == 403

    opened = playback.open().json()
    write_only = playback.client.get(
        "/api/v1/media/playback",
        params={"session_id": opened["session_id"]},
        headers=playback.token(scopes=("write",)),
    )
    assert write_only.status_code == 403
    wrong_user_read = playback.client.get(
        "/api/v1/media/playback",
        params={"session_id": opened["session_id"]},
        headers=playback.token(user_id="user-2", scopes=("read",)),
    )
    assert wrong_user_read.status_code == 403


def test_open_is_exclusive_per_viewer_and_owner_and_conflict_does_not_reissue(playback):
    opened = playback.open().json()
    conflict = playback.open(encoder_id="encoder:other", destination_id="destination:other")
    assert conflict.status_code == 409
    assert "lease_token" not in conflict.text
    # The conflict revalidated both the requested grant and the live writer.
    assert playback.index.calls.count(("authorize", SCOPE, OFFER_ID)) == 3

    # Different owner is allowed, and the original writer still works.  The
    # process generation counter is single and monotonic across all owners.
    other_owner = playback.open(owner_id="owner:kitchen")
    assert other_owner.status_code == 200
    assert other_owner.json()["generation"] == 2
    accepted = playback.event(opened, sequence=1, event="playing", position_ms=10)
    assert accepted.status_code == 200

    # The same owner id in a different viewer scope is not the same writer.
    viewer_two_index = FakeMediaIndex(scope="viewer:user-2")
    playback.app.state.media_catalog_runtime = (
        viewer_two_index, None, "viewer:user-2", "user-2",
    )
    viewer_two_open = playback.client.post(
        "/api/v1/media/playback/open",
        json={
            "offer_id": OFFER_ID, "owner_id": OWNER_ID,
            "encoder_id": "encoder:other", "destination_id": "destination:other",
        },
        headers=playback.token(user_id="user-2"),
    )
    assert viewer_two_open.status_code == 200
    assert viewer_two_open.json()["generation"] == 3
    # Viewer 2 cannot read viewer 1's session id.
    cross_viewer = playback.client.get(
        "/api/v1/media/playback",
        params={"session_id": opened["session_id"]},
        headers=playback.token(user_id="user-2"),
    )
    assert cross_viewer.status_code == 404


def test_event_lifecycle_sequence_state_and_terminal_release(playback):
    opened = playback.open().json()
    playing = playback.event(opened, sequence=1, event="playing", position_ms=100)
    assert playing.status_code == 200
    assert playing.json() == {"state": "playing", "generation": 1, "sequence": 1}
    paused = playback.event(opened, sequence=2, event="paused", position_ms=120)
    assert paused.json() == {"state": "paused", "generation": 1, "sequence": 2}
    seeked = playback.event(opened, sequence=3, event="seeked", position_ms=9000)
    assert seeked.json() == {"state": "paused", "generation": 1, "sequence": 3}
    heartbeat = playback.event(opened, sequence=4, event="heartbeat", position_ms=9050)
    assert heartbeat.json() == {"state": "paused", "generation": 1, "sequence": 4}

    observed = playback.read(opened["session_id"]).json()
    assert observed["state"] == "paused"
    assert observed["sequence"] == 4
    # Seeking moved the position; the heartbeat did not move it again.
    assert observed["position_ms"] == 9000

    duplicate = playback.event(opened, sequence=4, event="playing", position_ms=1)
    assert duplicate.status_code == 409
    regressed = playback.event(opened, sequence=3, event="playing", position_ms=1)
    assert regressed.status_code == 409
    unchanged = playback.read(opened["session_id"]).json()
    assert unchanged["state"] == "paused"
    assert unchanged["sequence"] == 4
    assert unchanged["position_ms"] == 9000

    closed = playback.event(opened, sequence=5, event="closed", position_ms=9100)
    assert closed.status_code == 200
    assert closed.json() == {"state": "closed", "generation": 1, "sequence": 5}
    after_close = playback.event(opened, sequence=6, event="playing", position_ms=0)
    assert after_close.status_code == 409
    closed_state = playback.read(opened["session_id"])
    assert closed_state.status_code == 200
    assert closed_state.json()["state"] == "closed"
    assert closed_state.json()["active"] is False

    reopened = playback.open()
    assert reopened.status_code == 200
    assert reopened.json()["generation"] == 2
    assert reopened.json()["session_id"] != opened["session_id"]
    # The old token remains stale even though the owner slot was released.
    stale = playback.event(opened, sequence=7, event="playing", position_ms=0)
    assert stale.status_code == 409
    # A new session's stale generation is rejected.
    wrong_generation = playback.event(reopened.json(), generation=1, sequence=1)
    assert wrong_generation.status_code == 409

    lost = playback.event(reopened.json(), sequence=1, event="lost", position_ms=0)
    assert lost.json()["state"] == "lost"
    final_reopen = playback.open()
    assert final_reopen.status_code == 200
    assert final_reopen.json()["generation"] == 3


@pytest.mark.parametrize("terminal", ["ended", "failed", "closed", "lost"])
def test_terminal_events_release_writer_slot(playback, terminal):
    opened = playback.open().json()
    response = playback.event(opened, sequence=1, event=terminal, position_ms=42)
    assert response.status_code == 200
    assert response.json()["state"] == terminal
    assert playback.open().json()["generation"] == 2


def test_event_requires_valid_token_generation_and_strict_body(playback):
    opened = playback.open().json()
    wrong_token = playback.event(opened, lease_token="x" * 43)
    assert wrong_token.status_code == 403
    assert opened["lease_token"] not in wrong_token.text
    wrong_generation = playback.event(opened, generation=99)
    assert wrong_generation.status_code == 409
    unknown = playback.event(opened, session_id="missing-session")
    assert unknown.status_code == 404

    valid = {
        "session_id": opened["session_id"],
        "generation": opened["generation"],
        "lease_token": opened["lease_token"],
        "sequence": 1,
        "event": "playing",
        "position_ms": 0,
    }
    headers = playback.token()
    invalid_bodies = [
        {**valid, "sequence": True},
        {**valid, "sequence": "1"},
        {**valid, "sequence": -1},
        {**valid, "sequence": 0},
        {**valid, "generation": True},
        {**valid, "generation": "1"},
        {**valid, "generation": 0},
        {**valid, "position_ms": True},
        {**valid, "position_ms": -1},
        {**valid, "position_ms": 1.5},
        {**valid, "event": "buffering"},
        {**valid, "event": None},
        {**valid, "lease_token": 123},
        {**valid, "lease_token": "x" * 513},
        {k: v for k, v in valid.items() if k != "position_ms"},
        {**valid, "unexpected": 1},
        {**valid, "session_id": ""},
    ]
    for body in invalid_bodies:
        response = playback.client.post(
            "/api/v1/media/playback/event", json=body, headers=headers,
        )
        assert response.status_code == 422, body
        assert opened["lease_token"] not in response.text

    malformed = playback.client.post(
        "/api/v1/media/playback/event",
        content=b'{"session_id":"x","session_id":"y"}',
        headers={**headers, "content-type": "application/json"},
    )
    assert malformed.status_code == 422


def test_open_and_get_fail_closed_on_malformed_or_missing_fields(playback):
    headers = playback.token()
    valid_open = {
        "offer_id": OFFER_ID, "owner_id": OWNER_ID,
        "encoder_id": "encoder:a", "destination_id": "destination:a",
    }
    for body in (
        {k: v for k, v in valid_open.items() if k != "owner_id"},
        {**valid_open, "extra": "field"},
        {**valid_open, "owner_id": True},
        {**valid_open, "owner_id": ""},
        {**valid_open, "owner_id": "   "},
        {**valid_open, "owner_id": "x" * 257},
        {**valid_open, "offer_id": None},
    ):
        response = playback.client.post(
            "/api/v1/media/playback/open", json=body, headers=headers,
        )
        assert response.status_code == 422, body
    duplicate = playback.client.post(
        "/api/v1/media/playback/open",
        content=(
            b'{"offer_id":"offer:one","offer_id":"offer:two","owner_id":"o",'
            b'"encoder_id":"e","destination_id":"d"}'
        ),
        headers={**headers, "content-type": "application/json"},
    )
    assert duplicate.status_code == 422
    missing = playback.client.get("/api/v1/media/playback", headers=headers)
    assert missing.status_code == 422
    empty = playback.client.get(
        "/api/v1/media/playback", params={"session_id": ""}, headers=headers,
    )
    assert empty.status_code == 422
    duplicate_query = playback.client.get(
        "/api/v1/media/playback?session_id=a&session_id=b", headers=headers,
    )
    assert duplicate_query.status_code == 422
    unknown = playback.read("missing-session")
    assert unknown.status_code == 404


def test_active_grant_and_exact_offer_are_revalidated_for_event_and_read(playback):
    opened = playback.open().json()
    original_offer = playback.index.offer
    playback.index.calls.clear()

    accepted = playback.event(opened, sequence=1, event="playing", position_ms=25)
    assert accepted.status_code == 200
    assert ("authorize", SCOPE, OFFER_ID) in playback.index.calls
    assert ("active", SCOPE, OFFER_ID, "grant:one", original_offer) in playback.index.calls

    # A revoked active grant definitively invalidates that exact lease.
    playback.index.grant_active = False
    denied_event = playback.event(opened, sequence=2, event="paused", position_ms=30)
    assert denied_event.status_code == 403
    denied_read = playback.read(opened["session_id"])
    assert denied_read.status_code == 403
    playback.index.grant_active = True
    invalidated_read = playback.read(opened["session_id"])
    assert invalidated_read.status_code == 409
    # The invalidated lease released the owner slot for a fresh open.
    replacement = playback.open(owner_id=OWNER_ID)
    assert replacement.status_code == 200
    assert replacement.json()["generation"] == opened["generation"] + 1
    opened = replacement.json()

    # A replacement offer/revision makes the session stale.
    playback.index.offer = _offer(revision="rev-2")
    stale_offer = playback.event(opened, sequence=2, event="paused", position_ms=30)
    assert stale_offer.status_code == 409
    stale_read = playback.read(opened["session_id"])
    assert stale_read.status_code == 409

    # An unavailable offer/grant fails closed at open and on an existing session.
    playback.index.authorize_available = False
    missing_open = playback.open(owner_id="owner:other")
    assert missing_open.status_code == 404
    unavailable_event = playback.event(opened, sequence=2, event="paused", position_ms=30)
    assert unavailable_event.status_code == 404


def test_lease_expires_after_sixty_seconds_and_only_heartbeat_renews(playback):
    clock = [1000.0]
    registry = playback.app.state.media_playback
    registry.clock = lambda: clock[0]
    opened = playback.open().json()

    clock[0] = 1050.0
    playing = playback.event(opened, sequence=1, event="playing", position_ms=10)
    assert playing.status_code == 200
    # A non-heartbeat state event at t+50 did not renew the original expiry.
    clock[0] = 1060.0
    expired_nonheartbeat = playback.event(
        opened, sequence=2, event="paused", position_ms=20,
    )
    assert expired_nonheartbeat.status_code == 409
    assert playback.read(opened["session_id"]).status_code == 409
    assert playback.open().json()["generation"] == 2

    clock[0] = 2000.0
    renewed = playback.open(owner_id="owner:renew").json()
    clock[0] = 2050.0
    heartbeat = playback.event(
        renewed, sequence=1, event="heartbeat", position_ms=15,
    )
    assert heartbeat.status_code == 200
    assert heartbeat.json()["state"] == "opening"
    assert playback.read(renewed["session_id"]).json()["position_ms"] == 0
    clock[0] = 2105.0
    assert playback.read(renewed["session_id"]).status_code == 200
    still_valid = playback.event(
        renewed, sequence=2, event="playing", position_ms=16,
    )
    assert still_valid.status_code == 200
    clock[0] = 2110.0
    expired = playback.event(
        renewed, sequence=3, event="heartbeat", position_ms=17,
    )
    assert expired.status_code == 409
    assert renewed["lease_token"] not in expired.text


def test_restart_fails_closed_without_restoring_sessions(playback, tmp_path):
    opened = playback.open().json()
    restarted_state = AppState()
    restarted_app = build_app(
        restarted_state,
        ScenarioManager(tmp_path / "scenarios-restarted.json", restarted_state),
        auth_config=AuthConfig(enabled=True),
        jwt_keypair=playback.keypair,
    )
    restarted_app.state.media_catalog_runtime = (
        playback.index, None, SCOPE, USER_ID,
    )
    restarted_client = TestClient(restarted_app)
    headers = playback.token()
    old_event = restarted_client.post(
        "/api/v1/media/playback/event",
        json={
            "session_id": opened["session_id"],
            "generation": opened["generation"],
            "lease_token": opened["lease_token"],
            "sequence": 1,
            "event": "playing",
            "position_ms": 0,
        },
        headers=headers,
    )
    assert old_event.status_code == 404
    old_read = restarted_client.get(
        "/api/v1/media/playback",
        params={"session_id": opened["session_id"]},
        headers=headers,
    )
    assert old_read.status_code == 404
    fresh = restarted_client.post(
        "/api/v1/media/playback/open",
        json={
            "offer_id": OFFER_ID, "owner_id": OWNER_ID,
            "encoder_id": "encoder:nvenc-0", "destination_id": "destination:hdmi-1",
        },
        headers=headers,
    )
    assert fresh.status_code == 200
    # Generation state is process-local too; a fresh process starts at 1 and
    # the old session/token did not survive.
    assert fresh.json()["generation"] == 1
    assert fresh.json()["session_id"] != opened["session_id"]
    assert fresh.json()["lease_token"] != opened["lease_token"]


def test_process_local_registry_bounds_session_capacity_and_rejects_conflict():
    clock = [100.0]
    registry = PlaybackOwnerRegistry(max_sessions=1, clock=lambda: clock[0])
    offer = _offer()
    first = registry.open_session(
        principal_scope=SCOPE, principal_user_id=USER_ID,
        offer_id=OFFER_ID, owner_id="owner:a", encoder_id="encoder:a",
        destination_id="destination:a", offer=offer, grant_id="grant:one",
    )
    with pytest.raises(PlaybackError) as exc:
        registry.open_session(
            principal_scope=SCOPE, principal_user_id=USER_ID,
            offer_id=OFFER_ID, owner_id="owner:b", encoder_id="encoder:b",
            destination_id="destination:b", offer=offer, grant_id="grant:one",
        )
    assert exc.value.status_code == 503
    registry.record_event(
        principal_scope=SCOPE, principal_user_id=USER_ID,
        session_id=first.session_id, generation=first.generation,
        lease_token=first.lease_token, sequence=1, event="closed", position_ms=0,
    )
    second = registry.open_session(
        principal_scope=SCOPE, principal_user_id=USER_ID,
        offer_id=OFFER_ID, owner_id="owner:b", encoder_id="encoder:b",
        destination_id="destination:b", offer=offer, grant_id="grant:one",
    )
    assert second.generation == 2
    with pytest.raises(PlaybackConflictError):
        registry.open_session(
            principal_scope=SCOPE, principal_user_id=USER_ID,
            offer_id=OFFER_ID, owner_id="owner:b", encoder_id="encoder:b",
            destination_id="destination:b", offer=offer, grant_id="grant:one",
        )


def test_seeked_preserves_playing_state_while_heartbeat_keeps_position(playback):
    opened = playback.open().json()
    playing = playback.event(opened, sequence=1, event="playing", position_ms=500)
    assert playing.json()["state"] == "playing"
    seeked = playback.event(opened, sequence=2, event="seeked", position_ms=7000)
    assert seeked.json()["state"] == "playing"
    heartbeat = playback.event(opened, sequence=3, event="heartbeat", position_ms=7000)
    assert heartbeat.json()["state"] == "playing"
    observed = playback.read(opened["session_id"]).json()
    assert observed["state"] == "playing"
    assert observed["position_ms"] == 7000
    # Even a heartbeat carrying a different position does not move observed position.
    heartbeat_two = playback.event(
        opened, sequence=4, event="heartbeat", position_ms=999999,
    )
    assert heartbeat_two.status_code == 200
    assert playback.read(opened["session_id"]).json()["position_ms"] == 7000


def test_rejects_surrogate_code_points_in_identifiers_and_tokens(playback):
    headers = {**playback.token(), "content-type": "application/json"}
    open_body = {
        "offer_id": OFFER_ID,
        "owner_id": "owner:ok",
        "encoder_id": "encoder:ok",
        "destination_id": "destination:ok",
    }
    for field in ("offer_id", "owner_id", "encoder_id", "destination_id"):
        body = {**open_body, field: "\ud800"}
        response = playback.client.post(
            "/api/v1/media/playback/open",
            content=json.dumps(body).encode("ascii"),
            headers=headers,
        )
        assert response.status_code == 422, field

    opened = playback.open().json()
    event_body = {
        "session_id": opened["session_id"],
        "generation": opened["generation"],
        "lease_token": opened["lease_token"],
        "sequence": 1,
        "event": "playing",
        "position_ms": 0,
    }
    for field, value in (
        ("session_id", "\ud800"),
        ("session_id", "sid\udfff"),
        ("lease_token", "\ud800"),
        ("lease_token", "token\udc00"),
    ):
        body = {**event_body, field: value}
        response = playback.client.post(
            "/api/v1/media/playback/event",
            content=json.dumps(body).encode("ascii"),
            headers=headers,
        )
        assert response.status_code == 422, (field, value)
        assert opened["lease_token"] not in response.text


def test_rejects_deeply_nested_json_and_bounds_streamed_request_bytes(playback):
    headers = {**playback.token(), "content-type": "application/json"}
    nested = (
        b'{"offer_id":' + b"[" * 64 + b"0" + b"]" * 64
        + b',"owner_id":"owner:a","encoder_id":"encoder:a","destination_id":"destination:a"}'
    )
    deep = playback.client.post(
        "/api/v1/media/playback/open", content=nested, headers=headers,
    )
    assert deep.status_code == 422

    oversized = (
        b'{"offer_id":"' + b"a" * 20000
        + b'","owner_id":"owner:a","encoder_id":"encoder:a","destination_id":"destination:a"}'
    )
    large = playback.client.post(
        "/api/v1/media/playback/open", content=oversized, headers=headers,
    )
    assert large.status_code == 413

    def chunks():
        yield b'{"offer_id":"'
        for _ in range(3):
            yield b"a" * 8000
        yield b'","owner_id":"owner:a","encoder_id":"encoder:a","destination_id":"destination:a"}'

    streamed = playback.client.post(
        "/api/v1/media/playback/open", content=chunks(), headers=headers,
    )
    assert streamed.status_code == 413


def test_active_grant_checker_is_required_for_open_event_and_read(playback):
    opened = playback.open().json()
    playback.index.offer_grant_is_active = None
    event = playback.event(opened, sequence=1, event="playing", position_ms=1)
    assert event.status_code == 503
    read = playback.read(opened["session_id"])
    assert read.status_code == 503
    open_again = playback.open(owner_id="owner:other")
    assert open_again.status_code == 503
    assert opened["lease_token"] not in event.text
    assert opened["lease_token"] not in read.text


def test_continue_watching_is_bound_read_scoped_no_store_and_sanitized(playback):
    headers = playback.token(scopes=("read",))
    response = playback.client.get(
        "/api/v1/media/continue-watching", headers=headers,
    )
    assert response.status_code == 200
    assert response.headers["cache-control"] == "no-store"
    assert response.json() == {"items": playback.index.continue_watching}
    assert playback.index.continue_watching_calls == [(SCOPE, 20)]

    assert playback.client.get(
        "/api/v1/media/continue-watching",
        headers=playback.token(scopes=("write",)),
    ).status_code == 403
    assert playback.client.get(
        "/api/v1/media/continue-watching",
        headers=playback.token(user_id="user-2", scopes=("read",)),
    ).status_code == 403
    assert playback.client.get("/api/v1/media/continue-watching").status_code == 401

    playback.index.continue_watching_error = RuntimeError("private backend detail")
    failed = playback.client.get(
        "/api/v1/media/continue-watching", headers=headers,
    )
    assert failed.status_code == 503
    assert "private backend detail" not in failed.text


def test_registry_reads_clock_only_while_holding_lock():
    observations: list[bool] = []
    registry = PlaybackOwnerRegistry()

    def clock():
        observations.append(registry._lock._is_owned())
        return 10.0

    registry.clock = clock
    offer = _offer()
    opened = registry.open_session(
        principal_scope=SCOPE, principal_user_id=USER_ID,
        offer_id=OFFER_ID, owner_id="owner:a", encoder_id="encoder:a",
        destination_id="destination:a", offer=offer, grant_id="grant:one",
    )
    registry.record_event(
        principal_scope=SCOPE, principal_user_id=USER_ID,
        session_id=opened.session_id, generation=opened.generation,
        lease_token=opened.lease_token, sequence=1, event="playing", position_ms=1,
    )
    registry.read_session(
        principal_scope=SCOPE, principal_user_id=USER_ID,
        session_id=opened.session_id,
    )
    assert len(observations) == 3
    assert all(observations)


def _persisted_offer(
    *,
    scope: str = SCOPE,
    offer_id: str = OFFER_ID,
    item_id: str = "jf-1",
    work_id: str = "movie:tmdb:329865",
    edition_id: str = "jellyfin:jf-1",
    revision: str = "r1",
    at: datetime | None = None,
) -> DeliveryOffer:
    now = at or datetime.now(timezone.utc)
    evidence = OfferEvidence(
        kind=OfferEvidenceKind.destination_readback,
        source_revision=revision,
        observed_at=now,
        reference=f"jellyfin:{item_id}:{revision}",
        provider_item_id=item_id,
        content_sha256="a" * 64,
        destination_path_sha256="b" * 64,
        video_codec="h264",
        width=1280,
        height=720,
    )
    return DeliveryOffer(
        offer_id=offer_id,
        work_id=work_id,
        edition_id=edition_id,
        rendition_id="h264-720p",
        provider="jellyfin",
        provider_item_id=item_id,
        principal_scope=scope,
        source_revision=revision,
        readiness=OfferReadiness.ready,
        observed_at=now,
        width=1280,
        height=720,
        video_codec="h264",
        verified_readiness_evidence=evidence,
    )


def _build_real_index_client(tmp_path, index, keypair, scenario_name):
    state = AppState()
    app = build_app(
        state,
        ScenarioManager(tmp_path / scenario_name, state),
        auth_config=AuthConfig(enabled=True),
        jwt_keypair=keypair,
    )
    app.state.media_catalog_runtime = (index, None, SCOPE, USER_ID)
    return TestClient(app)


def test_real_media_index_playback_progress_continue_watching_and_revocation_restart(
    tmp_path,
):
    db_path = tmp_path / "playback-real.sqlite"
    index = MediaIndex(db_path)
    now = datetime.now(timezone.utc)
    index.sync(
        "jellyfin",
        SCOPE,
        [ProviderMediaItem(
            provider="jellyfin",
            provider_item_id="jf-1",
            principal_scope=SCOPE,
            title="Arrival",
            media_type="movie",
            source_revision="r1",
            provider_ids={"tmdb": "329865"},
            raw_reference={"Id": "jf-1"},
            observed_at="2026-12-20T00:00:00Z",
        )],
        cursor="c1",
        completed=True,
        full_scan=True,
    )
    offer = _persisted_offer(at=now)
    grant = OfferGrant(
        grant_id="grant:real:one",
        offer_id=offer.offer_id,
        principal_scope=SCOPE,
        permissions=frozenset({"playback.read"}),
        valid_from=now - timedelta(seconds=1),
        valid_until=now + timedelta(hours=1),
    )
    assert index.put_delivery_offer(offer) is True
    index.put_offer_grant(grant)

    keypair = IdentityKeyPair.generate()
    client = _build_real_index_client(tmp_path, index, keypair, "scenarios-real.json")
    headers = {
        "Authorization": "Bearer " + create_jwt(
            keypair, ["read", "write"], subject=USER_ID,
        ),
    }
    open_response = client.post(
        "/api/v1/media/playback/open",
        json={
            "offer_id": OFFER_ID,
            "owner_id": OWNER_ID,
            "encoder_id": "encoder:nvenc-0",
            "destination_id": "destination:hdmi-1",
        },
        headers=headers,
    )
    assert open_response.status_code == 200, open_response.text
    opened = open_response.json()

    def event(sequence, event_name, position_ms):
        return client.post(
            "/api/v1/media/playback/event",
            json={
                "session_id": opened["session_id"],
                "generation": opened["generation"],
                "lease_token": opened["lease_token"],
                "sequence": sequence,
                "event": event_name,
                "position_ms": position_ms,
            },
            headers=headers,
        )

    playing = event(1, "playing", 5_000)
    assert playing.status_code == 200, playing.text
    assert playing.json() == {"state": "playing", "generation": 1, "sequence": 1}
    paused = event(2, "paused", 7_500)
    assert paused.status_code == 200, paused.text
    assert paused.json() == {"state": "paused", "generation": 1, "sequence": 2}
    observed = client.get(
        "/api/v1/media/playback",
        params={"session_id": opened["session_id"]},
        headers=headers,
    )
    assert observed.status_code == 200
    assert observed.json()["state"] == "paused"
    assert observed.json()["position_ms"] == 7_500

    progress_response = client.post(
        "/api/v1/media/progress",
        json={"offer_id": OFFER_ID, "position_ms": 7_500, "duration_ms": 120_000},
        headers=headers,
    )
    assert progress_response.status_code == 200, progress_response.text
    assert progress_response.json()["progress"]["position_ms"] == 7_500

    continue_response = client.get(
        "/api/v1/media/continue-watching", headers=headers,
    )
    assert continue_response.status_code == 200
    assert continue_response.headers["cache-control"] == "no-store"
    continue_items = continue_response.json()["items"]
    assert len(continue_items) == 1
    assert continue_items[0]["title"] == "Arrival"
    assert continue_items[0]["work_id"] == offer.work_id
    assert continue_items[0]["edition_id"] == offer.edition_id
    assert continue_items[0]["position_ms"] == 7_500
    assert continue_items[0]["duration_ms"] == 120_000

    revoked_at = datetime.now(timezone.utc)
    assert index.revoke_offer_grant(SCOPE, grant.grant_id, at=revoked_at) is True
    denied_event = event(3, "paused", 8_000)
    assert denied_event.status_code == 404
    assert opened["lease_token"] not in denied_event.text
    denied_read = client.get(
        "/api/v1/media/playback",
        params={"session_id": opened["session_id"]},
        headers=headers,
    )
    assert denied_read.status_code == 404
    assert opened["lease_token"] not in denied_read.text
    denied_progress = client.post(
        "/api/v1/media/progress",
        json={"offer_id": OFFER_ID, "position_ms": 9_000, "duration_ms": 120_000},
        headers=headers,
    )
    assert denied_progress.status_code == 404
    # The rejected write did not overwrite persisted progress.
    stored_progress = index.get_playback_progress(SCOPE, offer.work_id, offer.edition_id)
    assert stored_progress is not None
    assert stored_progress["position_ms"] == 7_500
    revoked_continue = client.get(
        "/api/v1/media/continue-watching", headers=headers,
    )
    assert revoked_continue.status_code == 200
    assert revoked_continue.json() == {"items": []}

    # Reopen the persisted SQLite store and start a fresh controller process
    # state (new playback registry).  Revocation and progress persist; the old
    # lease and session fail closed.
    restarted_index = MediaIndex(db_path)
    restarted_client = _build_real_index_client(
        tmp_path, restarted_index, keypair, "scenarios-real-restarted.json",
    )
    restarted_event = restarted_client.post(
        "/api/v1/media/playback/event",
        json={
            "session_id": opened["session_id"],
            "generation": opened["generation"],
            "lease_token": opened["lease_token"],
            "sequence": 3,
            "event": "paused",
            "position_ms": 8_000,
        },
        headers=headers,
    )
    assert restarted_event.status_code == 404
    assert restarted_client.get(
        "/api/v1/media/playback",
        params={"session_id": opened["session_id"]},
        headers=headers,
    ).status_code == 404
    assert restarted_client.post(
        "/api/v1/media/playback/open",
        json={
            "offer_id": OFFER_ID,
            "owner_id": OWNER_ID,
            "encoder_id": "encoder:nvenc-0",
            "destination_id": "destination:hdmi-1",
        },
        headers=headers,
    ).status_code == 404
    restarted_progress = restarted_client.get(
        "/api/v1/media/progress",
        params={"work_id": offer.work_id, "edition_id": offer.edition_id},
        headers=headers,
    )
    assert restarted_progress.status_code == 200
    assert restarted_progress.json()["progress"]["position_ms"] == 7_500
    restarted_continue = restarted_client.get(
        "/api/v1/media/continue-watching", headers=headers,
    )
    assert restarted_continue.status_code == 200
    assert restarted_continue.json() == {"items": []}
    assert restarted_index.list_continue_watching(SCOPE, limit=20) == []


def _real_grant(offer, grant_id: str, now: datetime) -> OfferGrant:
    return OfferGrant(
        grant_id=grant_id,
        offer_id=offer.offer_id,
        principal_scope=offer.principal_scope,
        permissions=frozenset({"playback.read"}),
        valid_from=now - timedelta(seconds=1),
        valid_until=now + timedelta(hours=1),
    )


def _seed_real_offer(tmp_path, db_name: str):
    db_path = tmp_path / db_name
    index = MediaIndex(db_path)
    now = datetime.now(timezone.utc)
    index.sync(
        "jellyfin",
        SCOPE,
        [ProviderMediaItem(
            provider="jellyfin",
            provider_item_id="jf-1",
            principal_scope=SCOPE,
            title="Arrival",
            media_type="movie",
            source_revision="r1",
            provider_ids={"tmdb": "329865"},
            raw_reference={"Id": "jf-1"},
            observed_at="2026-12-20T00:00:00Z",
        )],
        cursor="c1",
        completed=True,
        full_scan=True,
    )
    offer = _persisted_offer(at=now)
    grant = _real_grant(offer, "grant:real:one", now)
    assert index.put_delivery_offer(offer) is True
    index.put_offer_grant(grant)
    return db_path, index, offer, grant, now


def test_real_sqlite_regrant_replaces_live_lease_without_wedging_owner(tmp_path):
    db_path, index, offer, first_grant, now = _seed_real_offer(
        tmp_path, "playback-regrant.sqlite",
    )
    keypair = IdentityKeyPair.generate()
    client = _build_real_index_client(
        tmp_path, index, keypair, "scenarios-regrant.json",
    )
    headers = {
        "Authorization": "Bearer " + create_jwt(
            keypair, ["read", "write"], subject=USER_ID,
        ),
    }
    open_body = {
        "offer_id": OFFER_ID,
        "owner_id": OWNER_ID,
        "encoder_id": "encoder:nvenc-0",
        "destination_id": "destination:hdmi-1",
    }

    first = client.post("/api/v1/media/playback/open", json=open_body, headers=headers)
    assert first.status_code == 200, first.text
    first_opened = first.json()
    assert client.post(
        "/api/v1/media/playback/event",
        json={
            "session_id": first_opened["session_id"],
            "generation": first_opened["generation"],
            "lease_token": first_opened["lease_token"],
            "sequence": 1,
            "event": "playing",
            "position_ms": 100,
        },
        headers=headers,
    ).status_code == 200

    # Revoke and regrant the same offer before any old callback arrives.
    regrant_at = datetime.now(timezone.utc)
    assert index.revoke_offer_grant(SCOPE, first_grant.grant_id, at=regrant_at)
    second_grant = _real_grant(offer, "grant:real:two", regrant_at)
    index.put_offer_grant(second_grant)

    # The same owner can immediately open on the newly authorized grant.
    second = client.post("/api/v1/media/playback/open", json=open_body, headers=headers)
    assert second.status_code == 200, second.text
    second_opened = second.json()
    assert second_opened["generation"] == first_opened["generation"] + 1
    assert second_opened["session_id"] != first_opened["session_id"]
    assert second_opened["lease_token"] != first_opened["lease_token"]

    stale_event = client.post(
        "/api/v1/media/playback/event",
        json={
            "session_id": first_opened["session_id"],
            "generation": first_opened["generation"],
            "lease_token": first_opened["lease_token"],
            "sequence": 2,
            "event": "paused",
            "position_ms": 200,
        },
        headers=headers,
    )
    assert stale_event.status_code == 409
    assert first_opened["lease_token"] not in stale_event.text
    stale_read = client.get(
        "/api/v1/media/playback",
        params={"session_id": first_opened["session_id"]},
        headers=headers,
    )
    assert stale_read.status_code == 409
    assert first_opened["lease_token"] not in stale_read.text

    # A stale callback must not release the replacement writer slot.
    replacement_event = client.post(
        "/api/v1/media/playback/event",
        json={
            "session_id": second_opened["session_id"],
            "generation": second_opened["generation"],
            "lease_token": second_opened["lease_token"],
            "sequence": 1,
            "event": "playing",
            "position_ms": 1_234,
        },
        headers=headers,
    )
    assert replacement_event.status_code == 200, replacement_event.text
    replacement_read = client.get(
        "/api/v1/media/playback",
        params={"session_id": second_opened["session_id"]},
        headers=headers,
    )
    assert replacement_read.status_code == 200
    assert replacement_read.json()["state"] == "playing"
    assert replacement_read.json()["position_ms"] == 1_234
    assert replacement_read.json()["active"] is True
    conflict = client.post("/api/v1/media/playback/open", json=open_body, headers=headers)
    assert conflict.status_code == 409
    assert client.get(
        "/api/v1/media/playback",
        params={"session_id": second_opened["session_id"]},
        headers=headers,
    ).status_code == 200


def test_real_sqlite_revocation_callback_invalidates_exact_lease_then_regrant_opens(tmp_path):
    _db_path, index, offer, first_grant, now = _seed_real_offer(
        tmp_path, "playback-revoke-regrant.sqlite",
    )
    keypair = IdentityKeyPair.generate()
    client = _build_real_index_client(
        tmp_path, index, keypair, "scenarios-revoke-regrant.json",
    )
    headers = {
        "Authorization": "Bearer " + create_jwt(
            keypair, ["read", "write"], subject=USER_ID,
        ),
    }
    open_body = {
        "offer_id": OFFER_ID,
        "owner_id": OWNER_ID,
        "encoder_id": "encoder:nvenc-0",
        "destination_id": "destination:hdmi-1",
    }
    first_opened = client.post(
        "/api/v1/media/playback/open", json=open_body, headers=headers,
    ).json()
    assert client.post(
        "/api/v1/media/playback/event",
        json={
            "session_id": first_opened["session_id"],
            "generation": first_opened["generation"],
            "lease_token": first_opened["lease_token"],
            "sequence": 1,
            "event": "playing",
            "position_ms": 50,
        },
        headers=headers,
    ).status_code == 200

    regrant_at = datetime.now(timezone.utc)
    assert index.revoke_offer_grant(SCOPE, first_grant.grant_id, at=regrant_at)
    old_event = client.post(
        "/api/v1/media/playback/event",
        json={
            "session_id": first_opened["session_id"],
            "generation": first_opened["generation"],
            "lease_token": first_opened["lease_token"],
            "sequence": 2,
            "event": "paused",
            "position_ms": 60,
        },
        headers=headers,
    )
    assert old_event.status_code == 404
    old_read = client.get(
        "/api/v1/media/playback",
        params={"session_id": first_opened["session_id"]},
        headers=headers,
    )
    assert old_read.status_code == 404

    second_grant = _real_grant(offer, "grant:real:two", regrant_at)
    index.put_offer_grant(second_grant)
    replacement = client.post(
        "/api/v1/media/playback/open", json=open_body, headers=headers,
    )
    assert replacement.status_code == 200, replacement.text
    replacement_opened = replacement.json()
    assert replacement_opened["generation"] == first_opened["generation"] + 1
    assert client.post(
        "/api/v1/media/playback/event",
        json={
            "session_id": replacement_opened["session_id"],
            "generation": replacement_opened["generation"],
            "lease_token": replacement_opened["lease_token"],
            "sequence": 1,
            "event": "playing",
            "position_ms": 70,
        },
        headers=headers,
    ).status_code == 200
    # Late callback for the revoked lease cannot invalidate the replacement.
    late_event = client.post(
        "/api/v1/media/playback/event",
        json={
            "session_id": first_opened["session_id"],
            "generation": first_opened["generation"],
            "lease_token": first_opened["lease_token"],
            "sequence": 3,
            "event": "closed",
            "position_ms": 80,
        },
        headers=headers,
    )
    assert late_event.status_code == 409
    assert client.get(
        "/api/v1/media/playback",
        params={"session_id": replacement_opened["session_id"]},
        headers=headers,
    ).json()["active"] is True


def test_transient_authorization_failure_does_not_invalidate_live_lease(
    playback, monkeypatch,
):
    opened = playback.open().json()
    original_authorize = playback.index.authorize_delivery_offer

    def unavailable(*_args, **_kwargs):
        raise RuntimeError("backend temporarily unavailable")

    monkeypatch.setattr(playback.index, "authorize_delivery_offer", unavailable)
    transient_event = playback.event(opened, sequence=1, event="playing", position_ms=1)
    assert transient_event.status_code == 503
    transient_read = playback.read(opened["session_id"])
    assert transient_read.status_code == 503
    transient_open = playback.open()
    assert transient_open.status_code == 503

    monkeypatch.setattr(playback.index, "authorize_delivery_offer", original_authorize)
    accepted = playback.event(opened, sequence=1, event="playing", position_ms=1)
    assert accepted.status_code == 200
    assert playback.read(opened["session_id"]).json()["active"] is True
    assert playback.open().status_code == 409

    # A transient failure while revalidating the live writer on open conflict
    # also must not invalidate the lease.
    calls = {"count": 0}

    def transient_second_call(principal_scope, offer_id, *, at=None):
        calls["count"] += 1
        if calls["count"] == 2:
            raise RuntimeError("backend temporarily unavailable")
        return original_authorize(principal_scope, offer_id, at=at)

    monkeypatch.setattr(
        playback.index, "authorize_delivery_offer", transient_second_call,
    )
    conflict_transient = playback.open()
    assert conflict_transient.status_code == 503
    monkeypatch.setattr(playback.index, "authorize_delivery_offer", original_authorize)
    assert playback.read(opened["session_id"]).json()["active"] is True
    assert playback.event(
        opened, sequence=2, event="paused", position_ms=2,
    ).status_code == 200
