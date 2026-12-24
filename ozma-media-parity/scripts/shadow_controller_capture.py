#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Capture sanitized, local-only read observations from the Python controller.

This script is an offline qualification oracle for the Rust shadow read
projection. It imports the real controller API and media playback registry,
creates a fresh temporary SQLite media index per scenario, strips media /
provider environment variables before importing controller modules, and
exercises only synthetic fixture data with an ephemeral in-process JWT key.
It never contacts a controller, provider, receiver, network endpoint or live
service, and never emits a JWT or lease token.

Observed responses are kept separate from each scenario's sanitized domain
snapshot. Opaque process-local session IDs are replaced by stable aliases in
both the snapshot and the observations; only the observations contain HTTP
status/body/cache-control results.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import sqlite3
import sys
import tempfile
from datetime import datetime, timedelta, timezone
from pathlib import Path
from unittest.mock import patch
from urllib.parse import parse_qsl, urlencode

ROOT = Path(__file__).resolve().parents[2]
sys.dont_write_bytecode = True
sys.path.insert(0, str(ROOT / "controller"))
sys.path.insert(0, str(ROOT))

# Keep all controller/provider env inputs out of this offline fixture capture.
for _name in list(os.environ):
    if _name.startswith(("OZMA_MEDIA_", "OZMA_JELLYFIN_")) or _name in {
        "OZMA_MEDIA_PLAYBACK_DB",
        "OZMA_MEDIA_INDEX_PATH",
        "OZMA_MEDIA_SOURCE_ROOTS",
    }:
        os.environ.pop(_name, None)
os.environ["OZMA_GRAPHQL"] = "0"

from fastapi.testclient import TestClient  # noqa: E402

from controller.api import build_app  # noqa: E402
from controller.auth import AuthConfig, create_jwt  # noqa: E402
from controller.delivery_offers import (  # noqa: E402
    DeliveryOffer,
    OfferEvidence,
    OfferEvidenceKind,
    OfferGrant,
    OfferReadiness,
)
from controller.media_identity import project_media_identity  # noqa: E402
from controller.media_index import MediaIndex, ProviderMediaItem  # noqa: E402
from controller.scenarios import ScenarioManager  # noqa: E402
from controller.state import AppState  # noqa: E402
from controller.transport import IdentityKeyPair  # noqa: E402

SCOPE = "viewer:fixture-user-1"
USER_ID = "fixture-user-1"
OTHER_USER_ID = "fixture-user-2"
OTHER_SCOPE = f"viewer:{OTHER_USER_ID}"
OWNER_ID = "owner:fixture-living-room"
ENCODER_ID = "encoder:fixture-h264"
DESTINATION_ID = "destination:fixture-hdmi"
PROVIDER = "jellyfin"
SEED = bytes([0x42]) * 32
TOKEN_NEVER_EMIT = "lease_token"
SCHEMA = "org.ozma.media.shadow-read-observations/1"
REFERENCE_READ_SCHEMA = "org.ozma.media.shadow-reference-read/1"
REFERENCE_READ_SCENARIO = "active-continue-watching-and-playback"
PROGRESS_SCENARIO = "provider-progress-and-viewer-scope"
REFERENCE_READ_SCENARIOS = frozenset({
    REFERENCE_READ_SCENARIO,
    PROGRESS_SCENARIO,
})
REFERENCE_READ_PATHS = frozenset({
    "/api/v1/media/continue-watching",
    "/api/v1/media/playback",
    "/api/v1/media/progress",
})
PROVENANCE_SOURCES = (
    "controller/api.py",
    "controller/media_index.py",
    "controller/media_playback.py",
    "controller/delivery_offers.py",
    "controller/media_catalog_runtime.py",
)


def _ms(value: datetime | None) -> int | None:
    if value is None:
        return None
    return int(value.astimezone(timezone.utc).timestamp() * 1000)


def _ms_text(value: str | None) -> int | None:
    if not value:
        return None
    return _ms(datetime.fromisoformat(value))


def _canonical_bytes(payload: object) -> bytes:
    return json.dumps(payload, sort_keys=True, separators=(",", ":")).encode("utf-8")


def _fingerprint(payload: object) -> str:
    return hashlib.sha256(_canonical_bytes(payload)).hexdigest()


def _item(
    item_id: str,
    title: str,
    tmdb: str,
    revision: str = "r1",
    *,
    scope: str = SCOPE,
    user_data: dict | None = None,
    runtime_ticks: int | None = None,
    observed_at: str = "2026-12-20T00:00:00+00:00",
) -> ProviderMediaItem:
    raw_reference: dict = {"Id": item_id}
    if user_data is not None:
        raw_reference["UserData"] = dict(user_data)
    if runtime_ticks is not None:
        raw_reference["RunTimeTicks"] = runtime_ticks
    return ProviderMediaItem(
        provider=PROVIDER,
        provider_item_id=item_id,
        principal_scope=scope,
        title=title,
        media_type="movie",
        source_revision=revision,
        provider_ids={"tmdb": tmdb},
        raw_reference=raw_reference,
        observed_at=observed_at,
    )


def _work_edition(item_id: str, tmdb: str) -> tuple[str, str]:
    identity = project_media_identity(PROVIDER, item_id, "movie", {"tmdb": tmdb})
    assert identity is not None
    return identity["work_id"], identity["edition_id"]


def _offer(
    item_id: str,
    tmdb: str,
    *,
    revision: str = "r1",
    observed_at: datetime,
) -> DeliveryOffer:
    work_id, edition_id = _work_edition(item_id, tmdb)
    evidence = OfferEvidence(
        kind=OfferEvidenceKind.destination_readback,
        source_revision=revision,
        observed_at=observed_at,
        reference=f"fixture-readback:{item_id}:{revision}",
        provider_item_id=item_id,
        content_sha256="a" * 64,
        destination_path_sha256="b" * 64,
        video_codec="h264",
        width=1280,
        height=720,
    )
    return DeliveryOffer(
        offer_id=f"offer:fixture:{item_id}",
        work_id=work_id,
        edition_id=edition_id,
        rendition_id="h264-720p",
        provider=PROVIDER,
        provider_item_id=item_id,
        principal_scope=SCOPE,
        source_revision=revision,
        readiness=OfferReadiness.ready,
        observed_at=observed_at,
        width=1280,
        height=720,
        video_codec="h264",
        verified_readiness_evidence=evidence,
    )


def _grant(
    offer: DeliveryOffer,
    *,
    now: datetime,
    grant_id: str | None = None,
    permissions: frozenset[str] = frozenset({"playback.read"}),
    valid_from: datetime | None = None,
    valid_until: datetime | None = None,
    revoked_at: datetime | None = None,
) -> OfferGrant:
    return OfferGrant(
        grant_id=grant_id or f"grant:fixture:{offer.provider_item_id}",
        offer_id=offer.offer_id,
        principal_scope=offer.principal_scope,
        permissions=permissions,
        valid_from=valid_from if valid_from is not None else now - timedelta(seconds=5),
        valid_until=valid_until if valid_until is not None else now + timedelta(hours=1),
        revoked_at=revoked_at,
    )


class ControllerHarness:
    def __init__(self, tmpdir: Path, db_path: Path, keypair: IdentityKeyPair, name: str):
        self.tmpdir = tmpdir
        self.db_path = db_path
        self.keypair = keypair
        self.index = MediaIndex(db_path)
        self.state = AppState()
        # build_app initializes mesh state even when only media routes run.
        # Concurrent Rust tests must never share the checkout's rename target.
        with patch('mesh_network.CONFIG_PATH', tmpdir / f'mesh-{name}.json'), patch.dict(os.environ, {
            'OZMA_MOBILE_STATE_DIR': str(tmpdir / 'mobile_state'),
            'OZMA_NODE_COMPONENT_STORE': str(tmpdir / 'node_components'),
            'OZMA_NODE_TOKEN_STORE': str(tmpdir / 'node_tokens.json'),
            'OZMA_DATA_DIR': str(tmpdir),
        }):
            self.app = build_app(
                self.state,
                ScenarioManager(tmpdir / f"scenarios-{name}.json", self.state),
                auth_config=AuthConfig(enabled=True),
                jwt_keypair=keypair,
            )
        self.app.state.media_catalog_runtime = (self.index, None, SCOPE, USER_ID)
        self.registry = self.app.state.media_playback
        self.clock = [1000.0]
        self.registry.clock = lambda: self.clock[0]
        self.client = TestClient(self.app)
        self.aliases: dict[str, str] = {}
        self.actual_sessions: dict[str, str] = {}

    def auth(self, *, user_id: str = USER_ID, scopes=("read",)) -> dict[str, object]:
        token = create_jwt(self.keypair, list(scopes), subject=user_id)
        return {
            "headers": {"Authorization": f"Bearer {token}"},
            "descriptor": {
                "principal_kind": "user",
                "principal_id": user_id,
                "scopes": list(scopes),
                "auth_method": "jwt",
            },
            "_token": token,
        }

    def alias_session(self, actual: str, alias: str) -> None:
        self.aliases[actual] = alias
        self.actual_sessions[alias] = actual

    def _normalize(self, value):
        if isinstance(value, str):
            return self.aliases.get(value, value)
        if isinstance(value, dict):
            return {key: self._normalize(item) for key, item in value.items()}
        if isinstance(value, list):
            return [self._normalize(item) for item in value]
        return value

    def observe(
        self,
        observation_id: str,
        method: str,
        path: str,
        *,
        auth: dict[str, object] | None,
        params: list[tuple[str, str]] | None = None,
    ) -> dict:
        headers = dict(auth["headers"]) if auth else {}
        response = self.client.request(method, path, headers=headers, params=params)
        body = response.json()
        normalized_body = self._normalize(body)
        if params:
            normalized_params = [(key, self._normalize(value)) for key, value in params]
            query = urlencode(normalized_params)
        else:
            query = ""
        request = {
            "method": method,
            "path": path,
            "query": query,
            "auth": auth["descriptor"] if auth else None,
        }
        # The token must never cross into fixture output.
        if auth:
            token = str(auth.get("_token", ""))
            assert token and token not in response.text
            assert token not in json.dumps(request)
            assert token not in json.dumps(normalized_body)
        serialized = json.dumps(normalized_body)
        assert TOKEN_NEVER_EMIT not in serialized
        return {
            "id": observation_id,
            "request": request,
            "response": {
                "status": response.status_code,
                "cache_control": response.headers.get("cache-control"),
                "body": normalized_body,
            },
        }


def collect_snapshot(
    harness: ControllerHarness,
    now: datetime,
    *,
    include_sessions: bool = True,
) -> dict:
    scope = SCOPE
    db = sqlite3.connect(harness.db_path)
    try:
        catalog_items = []
        for (
            provider,
            principal_scope,
            provider_item_id,
            title,
            media_type,
            provider_ids_json,
            source_revision,
            freshness,
            observed_at,
            raw_reference_json,
        ) in db.execute(
            "SELECT provider,principal_scope,provider_item_id,title,media_type,"
            "provider_ids,source_revision,freshness,observed_at,raw_reference "
            "FROM provider_media_items "
            "WHERE principal_scope=? ORDER BY provider,provider_item_id",
            (scope,),
        ):
            provider_ids = json.loads(provider_ids_json)
            identity = project_media_identity(
                provider, provider_item_id, media_type, provider_ids,
            )
            if identity is None:
                continue
            provider_user_data = None
            provider_runtime_ticks = None
            raw_reference = json.loads(raw_reference_json) if raw_reference_json else None
            if isinstance(raw_reference, dict):
                user_data = raw_reference.get("UserData")
                if (
                    isinstance(user_data, dict)
                    and isinstance(user_data.get("Played"), bool)
                ):
                    position_ticks = user_data.get("PlaybackPositionTicks")
                    if isinstance(position_ticks, bool) or not isinstance(position_ticks, int):
                        position_ticks = None
                    provider_user_data = {
                        "played": user_data["Played"],
                        "position_ticks": position_ticks,
                    }
                runtime_ticks = raw_reference.get("RunTimeTicks")
                if isinstance(runtime_ticks, bool) or not isinstance(runtime_ticks, int):
                    runtime_ticks = None
                provider_runtime_ticks = runtime_ticks
            catalog_items.append({
                "provider": provider,
                "provider_item_id": provider_item_id,
                "principal_scope": principal_scope,
                "title": title,
                "media_type": media_type,
                "work_id": identity["work_id"],
                "edition_id": identity["edition_id"],
                "source_revision": source_revision,
                "freshness": freshness,
                "observed_at": observed_at,
                "provider_user_data": provider_user_data,
                "provider_runtime_ticks": provider_runtime_ticks,
            })

        delivery_offers = []
        for principal_scope, offer_id, payload_json in db.execute(
            "SELECT principal_scope,offer_id,payload FROM media_delivery_offers "
            "WHERE principal_scope=? ORDER BY offer_id",
            (scope,),
        ):
            payload = json.loads(payload_json)
            evidence = payload.get("verified_readiness_evidence") or {}
            delivery_offers.append({
                "offer_id": payload["offer_id"],
                "work_id": payload["work_id"],
                "edition_id": payload["edition_id"],
                "rendition_id": payload["rendition_id"],
                "provider": payload["provider"],
                "provider_item_id": payload["provider_item_id"],
                "principal_scope": payload["principal_scope"],
                "source_revision": payload["source_revision"],
                "readiness": payload["readiness"],
                "observed_at_ms": _ms_text(payload["observed_at"]),
                "evidence_kind": evidence.get("kind"),
                "evidence_source_revision": evidence.get("source_revision"),
                "evidence_provider_item_id": evidence.get("provider_item_id"),
                "evidence_content_sha256": evidence.get("content_sha256"),
                "evidence_destination_path_sha256": evidence.get("destination_path_sha256"),
                "evidence_observed_at_ms": _ms_text(evidence.get("observed_at")),
                "offer_fingerprint": _fingerprint(payload),
            })

        offer_grants = []
        for (
            principal_scope,
            grant_id,
            offer_id,
            permissions_json,
            valid_from,
            valid_until,
            revoked_at,
        ) in db.execute(
            "SELECT principal_scope,grant_id,offer_id,permissions,valid_from,"
            "valid_until,revoked_at FROM media_offer_grants "
            "WHERE principal_scope=? ORDER BY grant_id",
            (scope,),
        ):
            offer_grants.append({
                "grant_id": grant_id,
                "offer_id": offer_id,
                "principal_scope": principal_scope,
                "permissions": sorted(json.loads(permissions_json)),
                "valid_from_ms": _ms_text(valid_from),
                "valid_until_ms": _ms_text(valid_until),
                "revoked_at_ms": _ms_text(revoked_at),
            })

        progress_rows = []
        for (
            principal_scope,
            work_id,
            edition_id,
            position_ms,
            duration_ms,
            watched,
            updated_at,
        ) in db.execute(
            "SELECT principal_scope,work_id,edition_id,position_ms,duration_ms,"
            "watched,updated_at FROM media_playback_progress "
            "WHERE principal_scope=? ORDER BY work_id,edition_id",
            (scope,),
        ):
            progress_rows.append({
                "principal_scope": principal_scope,
                "work_id": work_id,
                "edition_id": edition_id,
                "position_ms": position_ms,
                "duration_ms": duration_ms,
                "watched": bool(watched),
                "updated_at": updated_at,
                "updated_at_ms": _ms_text(updated_at),
            })
    finally:
        db.close()

    playback_sessions = []
    if include_sessions:
        with harness.registry._lock:
            for lease in sorted(
                harness.registry._sessions.values(), key=lambda item: item.session_id
            ):
                if lease.principal_scope != scope or lease.principal_user_id != USER_ID:
                    continue
                alias = harness.aliases.get(lease.session_id)
                assert alias is not None, "session was not normalized before snapshot capture"
                assert lease.offer is not None
                playback_sessions.append({
                    "session_id": alias,
                    "principal_scope": lease.principal_scope,
                    "principal_user_id": lease.principal_user_id,
                    "offer_id": lease.offer_id,
                    "grant_id": lease.grant_id,
                    "offer_binding_fingerprint": _fingerprint(lease.offer.to_dict()),
                    "owner_id": lease.owner_id,
                    "encoder_id": lease.encoder_id,
                    "destination_id": lease.destination_id,
                    "state": lease.state,
                    "generation": lease.generation,
                    "sequence": lease.last_sequence if lease.last_sequence is not None else 0,
                    "position_ms": lease.position_ms,
                    "active": lease.active,
                    "expired": lease.expired,
                    "invalidated": lease.invalidated,
                })

    return {
        "viewer": {
            "principal_user_id": USER_ID,
            "principal_scope": SCOPE,
        },
        "now_ms": _ms(now),
        "catalog_items": catalog_items,
        "delivery_offers": delivery_offers,
        "offer_grants": offer_grants,
        "progress": progress_rows,
        "playback_sessions": playback_sessions,
    }


def _seed_active_catalog(index: MediaIndex, now: datetime) -> dict[str, DeliveryOffer]:
    items = [
        _item("fx-a", "Fixture Feature A", "1001"),
        _item("fx-b", "Fixture Feature B", "1002"),
        _item("fx-c", "Fixture Feature C", "1003"),
        _item("fx-expired", "Fixture Expired Grant", "1004"),
        _item("fx-revoked", "Fixture Revoked Grant", "1005"),
        _item("fx-stale", "Fixture Stale Offer", "1006"),
        _item("fx-nogrant", "Fixture No Grant", "1007"),
        _item("fx-watched", "Fixture Watched", "1008"),
        _item("fx-zero", "Fixture Zero Position", "1009"),
    ]
    index.sync(
        PROVIDER,
        SCOPE,
        items,
        cursor="fixture-sync-1",
        completed=True,
        full_scan=True,
        checked_at=now,
    )
    offers = {
        "a": _offer("fx-a", "1001", observed_at=now),
        "b": _offer("fx-b", "1002", observed_at=now),
        "c": _offer("fx-c", "1003", observed_at=now),
        "expired": _offer("fx-expired", "1004", observed_at=now),
        "revoked": _offer("fx-revoked", "1005", observed_at=now),
        "stale": _offer("fx-stale", "1006", revision="r0", observed_at=now),
        "nogrant": _offer("fx-nogrant", "1007", observed_at=now),
        "watched": _offer("fx-watched", "1008", observed_at=now),
        "zero": _offer("fx-zero", "1009", observed_at=now),
    }
    for offer in offers.values():
        assert index.put_delivery_offer(offer) is True
    for key in ("a", "b", "c", "stale", "watched", "zero"):
        index.put_offer_grant(_grant(offers[key], now=now))
    index.put_offer_grant(_grant(
        offers["expired"], now=now,
        valid_from=now - timedelta(hours=2),
        valid_until=now - timedelta(seconds=60),
    ))
    index.put_offer_grant(_grant(
        offers["revoked"], now=now,
        revoked_at=now - timedelta(seconds=60),
    ))
    # Catalog/offer revision mismatch hides fx-stale from continue-watching.
    # Its offer revision is r0 while the fresh catalog row is r1.
    progress_specs = [
        ("fx-a", "1001", 30_000, 120_000, False, now - timedelta(minutes=3)),
        ("fx-b", "1002", 50_000, 180_000, False, now - timedelta(minutes=1)),
        ("fx-c", "1003", 10_000, 150_000, False, now - timedelta(minutes=2)),
        ("fx-expired", "1004", 4_000, 100_000, False, now - timedelta(seconds=30)),
        ("fx-revoked", "1005", 5_000, 100_000, False, now - timedelta(minutes=4)),
        ("fx-stale", "1006", 6_000, 100_000, False, now - timedelta(minutes=5)),
        ("fx-nogrant", "1007", 7_000, 100_000, False, now - timedelta(minutes=6)),
        ("fx-watched", "1008", 9_500, 10_000, True, now - timedelta(minutes=7)),
        ("fx-zero", "1009", 0, 100_000, False, now - timedelta(minutes=8)),
    ]
    for item_id, tmdb, position, duration, watched, at in progress_specs:
        work_id, edition_id = _work_edition(item_id, tmdb)
        saved = index.save_playback_progress(
            SCOPE, work_id, edition_id, position, duration, at=at,
        )
        if watched:
            assert saved["watched"] is True
    return offers


def _seed_single(index: MediaIndex, now: datetime) -> tuple[DeliveryOffer, OfferGrant]:
    index.sync(
        PROVIDER,
        SCOPE,
        [_item("fx-one", "Fixture Single", "2001")],
        cursor="fixture-sync-single",
        completed=True,
        full_scan=True,
        checked_at=now,
    )
    offer = _offer("fx-one", "2001", observed_at=now)
    grant = _grant(offer, now=now, grant_id="grant:fixture:single")
    assert index.put_delivery_offer(offer) is True
    index.put_offer_grant(grant)
    index.save_playback_progress(
        SCOPE, offer.work_id, offer.edition_id, 4_000, 100_000,
        at=now - timedelta(minutes=1),
    )
    return offer, grant


def _open_and_event(
    harness: ControllerHarness,
    offer_id: str,
    *,
    alias: str,
    events: list[dict],
) -> dict:
    auth = harness.auth(scopes=("read", "write"))
    opened_response = harness.client.post(
        "/api/v1/media/playback/open",
        json={
            "offer_id": offer_id,
            "owner_id": OWNER_ID,
            "encoder_id": ENCODER_ID,
            "destination_id": DESTINATION_ID,
        },
        headers=auth["headers"],
    )
    assert opened_response.status_code == 200, opened_response.text
    opened = opened_response.json()
    harness.alias_session(opened["session_id"], alias)
    event_headers = dict(auth["headers"])
    for event in events:
        body = {
            "session_id": opened["session_id"],
            "generation": opened["generation"],
            "lease_token": opened["lease_token"],
            **event,
        }
        response = harness.client.post(
            "/api/v1/media/playback/event", json=body, headers=event_headers,
        )
        assert response.status_code == 200, response.text
        assert opened["lease_token"] not in response.text
    # Never return or serialize the token; the caller only needs the alias.
    return {"alias": alias, "session_id": opened["session_id"], "generation": opened["generation"]}


def scenario_active(tmpdir: Path, keypair: IdentityKeyPair, now: datetime) -> dict:
    harness = ControllerHarness(tmpdir, tmpdir / "active.sqlite", keypair, "active")
    offers = _seed_active_catalog(harness.index, now)
    _open_and_event(
        harness,
        offers["a"].offer_id,
        alias="session-active-1",
        events=[
            {"sequence": 1, "event": "playing", "position_ms": 5_000},
            {"sequence": 2, "event": "paused", "position_ms": 7_500},
        ],
    )
    snapshot = collect_snapshot(harness, now)
    read_auth = harness.auth(scopes=("read",))
    admin_auth = harness.auth(scopes=("admin",))
    write_auth = harness.auth(scopes=("write",))
    wrong_user = harness.auth(user_id=OTHER_USER_ID, scopes=("read",))
    actual = harness.actual_sessions["session-active-1"]
    observations = [
        harness.observe(
            "continue-watching-allowed", "GET", "/api/v1/media/continue-watching",
            auth=read_auth,
        ),
        harness.observe(
            "playback-allowed", "GET", "/api/v1/media/playback",
            auth=read_auth,
            params=[("session_id", actual)],
        ),
        harness.observe(
            "continue-watching-admin-allowed", "GET", "/api/v1/media/continue-watching",
            auth=admin_auth,
        ),
        harness.observe(
            "playback-admin-allowed", "GET", "/api/v1/media/playback",
            auth=admin_auth,
            params=[("session_id", actual)],
        ),
        harness.observe(
            "continue-watching-unauthenticated", "GET", "/api/v1/media/continue-watching",
            auth=None,
        ),
        harness.observe(
            "playback-unauthenticated", "GET", "/api/v1/media/playback",
            auth=None,
            params=[("session_id", actual)],
        ),
        harness.observe(
            "continue-watching-write-only", "GET", "/api/v1/media/continue-watching",
            auth=write_auth,
        ),
        harness.observe(
            "playback-write-only", "GET", "/api/v1/media/playback",
            auth=write_auth,
            params=[("session_id", actual)],
        ),
        harness.observe(
            "continue-watching-wrong-user", "GET", "/api/v1/media/continue-watching",
            auth=wrong_user,
        ),
        harness.observe(
            "playback-wrong-user", "GET", "/api/v1/media/playback",
            auth=wrong_user,
            params=[("session_id", actual)],
        ),
        harness.observe(
            "playback-missing-session-id", "GET", "/api/v1/media/playback",
            auth=read_auth,
        ),
        harness.observe(
            "playback-empty-session-id", "GET", "/api/v1/media/playback",
            auth=read_auth,
            params=[("session_id", "")],
        ),
        harness.observe(
            "playback-duplicate-session-id", "GET", "/api/v1/media/playback",
            auth=read_auth,
            params=[("session_id", actual), ("session_id", actual)],
        ),
        harness.observe(
            "playback-unknown-session", "GET", "/api/v1/media/playback",
            auth=read_auth,
            params=[("session_id", "session-missing-1")],
        ),
        harness.observe(
            "playback-control-char-session", "GET", "/api/v1/media/playback",
            auth=read_auth,
            params=[("session_id", "\x01invalid")],
        ),
    ]
    # Replace session id with alias in actual params; observe() normalizes
    # params after the request, but the alias -> actual mapping is needed for
    # the request itself only for the above params we already resolved.
    return {
        "id": "active-continue-watching-and-playback",
        "description": (
            "Fresh synthetic continue-watching ordering/filtering and one active "
            "owner-observed playback session with authenticated allowed/denied GETs."
        ),
        "snapshot": snapshot,
        "observations": observations,
    }


def _seed_provider_progress_scenario(harness: ControllerHarness, now: datetime) -> None:
    items = [
        _item(
            "fx-pp-edge", "Fixture Provider Edge", "3001", revision="r7",
            user_data={"Played": False, "PlaybackPositionTicks": 12_345_678},
            runtime_ticks=120_000_000,
        ),
        _item(
            "fx-pp-played", "Fixture Provider Played", "3002", revision="r2",
            user_data={"Played": True, "PlaybackPositionTicks": 5_000_000},
            runtime_ticks=120_000_000,
        ),
        _item(
            "fx-pp-played-empty", "Fixture Provider Played Empty", "3003",
            user_data={"Played": True},
        ),
        _item(
            "fx-pp-zero", "Fixture Provider Zero", "3004",
            user_data={"Played": False, "PlaybackPositionTicks": 0},
            runtime_ticks=120_000_000,
        ),
        _item(
            "fx-pp-stale", "Fixture Provider Stale", "3005",
            user_data={"Played": False, "PlaybackPositionTicks": 5_000_000},
            runtime_ticks=120_000_000,
        ),
        _item(
            "fx-pp-clamp", "Fixture Provider Clamp", "3006",
            user_data={"Played": False, "PlaybackPositionTicks": 500_000_000},
            runtime_ticks=120_000_000,
        ),
        _item("fx-pp-bad-userdata", "Fixture Provider Bad UserData", "3007"),
        _item(
            "fx-pp-negative", "Fixture Provider Negative Ticks", "3008",
            user_data={"Played": False, "PlaybackPositionTicks": -10},
            runtime_ticks=120_000_000,
        ),
    ]
    harness.index.sync(
        PROVIDER, SCOPE, items, cursor="fixture-progress",
        completed=True, full_scan=True, checked_at=now,
    )
    with sqlite3.connect(harness.db_path) as db:
        cursor = db.execute(
            "UPDATE provider_media_items SET freshness='stale' "
            "WHERE provider=? AND principal_scope=? AND provider_item_id=?",
            (PROVIDER, SCOPE, "fx-pp-stale"),
        )
        assert cursor.rowcount == 1
    work_id, edition_id = _work_edition("fx-pp-edge", "3001")
    saved = harness.index.save_playback_progress(
        SCOPE, work_id, edition_id, 4_200, 12_000,
        at=now - timedelta(minutes=1),
    )
    assert saved["position_ms"] == 4_200

    other_items = [
        _item(
            "fx-pp-edge", "Other Viewer Provider Edge", "3001", revision="r7",
            scope=OTHER_SCOPE,
            user_data={"Played": True, "PlaybackPositionTicks": 9_000_000},
            runtime_ticks=60_000_000,
        ),
        _item(
            "fx-pp-other", "Other Viewer Only", "3999", scope=OTHER_SCOPE,
            user_data={"Played": False, "PlaybackPositionTicks": 2_000_000},
            runtime_ticks=20_000_000,
        ),
    ]
    harness.index.sync(
        PROVIDER, OTHER_SCOPE, other_items, cursor="fixture-progress-other",
        completed=True, full_scan=True, checked_at=now,
    )
    harness.index.save_playback_progress(
        OTHER_SCOPE, work_id, edition_id, 9_900, 12_000,
        at=now - timedelta(seconds=30),
    )
    other_work_id, other_edition_id = _work_edition("fx-pp-other", "3999")
    harness.index.save_playback_progress(
        OTHER_SCOPE, other_work_id, other_edition_id, 2_000, 20_000,
        at=now - timedelta(seconds=20),
    )


def scenario_provider_progress_and_viewer_scope(
    tmpdir: Path, keypair: IdentityKeyPair, now: datetime,
) -> dict:
    harness = ControllerHarness(
        tmpdir, tmpdir / "progress.sqlite", keypair, "progress",
    )
    _seed_provider_progress_scenario(harness, now)
    return _observe_progress(harness, now)

def _observe_progress(harness: ControllerHarness, now: datetime) -> dict:
    snapshot = collect_snapshot(harness, now)
    read_auth = harness.auth(scopes=("read",))
    admin_auth = harness.auth(scopes=("admin",))
    write_auth = harness.auth(scopes=("write",))
    wrong_user = harness.auth(user_id=OTHER_USER_ID, scopes=("read",))
    too_long = "x" * 257
    progress_path = "/api/v1/media/progress"
    edge_params = [
        ("work_id", "movie:tmdb:3001"),
        ("edition_id", "jellyfin:fx-pp-edge"),
        ("provider_item_id", "fx-pp-edge"),
    ]
    observations = [
        harness.observe(
            "progress-native-and-provider", "GET", progress_path,
            auth=read_auth, params=edge_params,
        ),
        harness.observe(
            "progress-native-only-without-provider-id", "GET", progress_path,
            auth=read_auth,
            params=[
                ("work_id", "movie:tmdb:3001"),
                ("edition_id", "jellyfin:fx-pp-edge"),
            ],
        ),
        harness.observe(
            "progress-provider-only-missing-native-edition", "GET", progress_path,
            auth=read_auth,
            params=[
                ("work_id", "movie:tmdb:3001"),
                ("edition_id", "jellyfin:fx-pp-missing"),
                ("provider_item_id", "fx-pp-edge"),
            ],
        ),
        harness.observe(
            "progress-provider-wrong-work", "GET", progress_path,
            auth=read_auth,
            params=[
                ("work_id", "movie:tmdb:3001"),
                ("edition_id", "jellyfin:fx-pp-edge"),
                ("provider_item_id", "fx-pp-played"),
            ],
        ),
        harness.observe(
            "progress-played-provider", "GET", progress_path,
            auth=read_auth,
            params=[
                ("work_id", "movie:tmdb:3002"),
                ("edition_id", "jellyfin:fx-pp-played"),
                ("provider_item_id", "fx-pp-played"),
            ],
        ),
        harness.observe(
            "progress-played-empty-provider", "GET", progress_path,
            auth=read_auth,
            params=[
                ("work_id", "movie:tmdb:3003"),
                ("edition_id", "jellyfin:fx-pp-played-empty"),
                ("provider_item_id", "fx-pp-played-empty"),
            ],
        ),
        harness.observe(
            "progress-min-clamped-provider", "GET", progress_path,
            auth=read_auth,
            params=[
                ("work_id", "movie:tmdb:3006"),
                ("edition_id", "jellyfin:fx-pp-clamp"),
                ("provider_item_id", "fx-pp-clamp"),
            ],
        ),
        harness.observe(
            "progress-zero-provider-hidden", "GET", progress_path,
            auth=read_auth,
            params=[
                ("work_id", "movie:tmdb:3004"),
                ("edition_id", "jellyfin:fx-pp-zero"),
                ("provider_item_id", "fx-pp-zero"),
            ],
        ),
        harness.observe(
            "progress-negative-ticks-provider-hidden", "GET", progress_path,
            auth=read_auth,
            params=[
                ("work_id", "movie:tmdb:3008"),
                ("edition_id", "jellyfin:fx-pp-negative"),
                ("provider_item_id", "fx-pp-negative"),
            ],
        ),
        harness.observe(
            "progress-stale-provider-hidden", "GET", progress_path,
            auth=read_auth,
            params=[
                ("work_id", "movie:tmdb:3005"),
                ("edition_id", "jellyfin:fx-pp-stale"),
                ("provider_item_id", "fx-pp-stale"),
            ],
        ),
        harness.observe(
            "progress-missing-userdata-provider-hidden", "GET", progress_path,
            auth=read_auth,
            params=[
                ("work_id", "movie:tmdb:3007"),
                ("edition_id", "jellyfin:fx-pp-bad-userdata"),
                ("provider_item_id", "fx-pp-bad-userdata"),
            ],
        ),
        harness.observe(
            "progress-other-viewer-data-isolated", "GET", progress_path,
            auth=read_auth,
            params=[
                ("work_id", "movie:tmdb:3999"),
                ("edition_id", "jellyfin:fx-pp-other"),
                ("provider_item_id", "fx-pp-other"),
            ],
        ),
        harness.observe(
            "progress-whitespace-trimmed", "GET", progress_path,
            auth=read_auth,
            params=[
                ("work_id", "  movie:tmdb:3001  "),
                ("edition_id", "  jellyfin:fx-pp-edge  "),
                ("provider_item_id", "  fx-pp-edge  "),
            ],
        ),
        harness.observe(
            "progress-duplicate-query-last-wins", "GET", progress_path,
            auth=read_auth,
            params=[
                ("work_id", "movie:tmdb:3002"),
                ("work_id", "movie:tmdb:3001"),
                ("edition_id", "jellyfin:fx-pp-edge"),
                ("provider_item_id", "fx-pp-played"),
                ("provider_item_id", "fx-pp-edge"),
            ],
        ),
        harness.observe(
            "progress-admin-allowed", "GET", progress_path,
            auth=admin_auth, params=edge_params,
        ),
        harness.observe(
            "progress-unauthenticated", "GET", progress_path,
            auth=None, params=edge_params,
        ),
        harness.observe(
            "progress-write-only", "GET", progress_path,
            auth=write_auth, params=edge_params,
        ),
        harness.observe(
            "progress-wrong-user", "GET", progress_path,
            auth=wrong_user, params=edge_params,
        ),
        harness.observe(
            "progress-missing-work-id", "GET", progress_path,
            auth=read_auth,
            params=[("edition_id", "jellyfin:fx-pp-edge")],
        ),
        harness.observe(
            "progress-missing-edition-id", "GET", progress_path,
            auth=read_auth,
            params=[("work_id", "movie:tmdb:3001")],
        ),
        harness.observe(
            "progress-empty-work-id", "GET", progress_path,
            auth=read_auth,
            params=[
                ("work_id", ""),
                ("edition_id", "jellyfin:fx-pp-edge"),
            ],
        ),
        harness.observe(
            "progress-whitespace-work-id", "GET", progress_path,
            auth=read_auth,
            params=[
                ("work_id", "   "),
                ("edition_id", "jellyfin:fx-pp-edge"),
            ],
        ),
        harness.observe(
            "progress-work-id-too-long", "GET", progress_path,
            auth=read_auth,
            params=[
                ("work_id", too_long),
                ("edition_id", "jellyfin:fx-pp-edge"),
            ],
        ),
        harness.observe(
            "progress-provider-item-id-too-long", "GET", progress_path,
            auth=read_auth,
            params=[
                ("work_id", "movie:tmdb:3001"),
                ("edition_id", "jellyfin:fx-pp-edge"),
                ("provider_item_id", too_long),
            ],
        ),
        harness.observe(
            "progress-unknown-work", "GET", progress_path,
            auth=read_auth,
            params=[
                ("work_id", "movie:tmdb:5555"),
                ("edition_id", "jellyfin:fx-pp-unknown"),
                ("provider_item_id", "fx-pp-unknown"),
            ],
        ),
    ]
    return {
        "id": PROGRESS_SCENARIO,
        "description": (
            "Native playback progress plus fresh Jellyfin UserData projection, "
            "clamping/played edge semantics, cross-viewer scope isolation, "
            "authenticated viewer binding and bounded query failures."
        ),
        "snapshot": snapshot,
        "observations": observations,
    }


def scenario_revoked_grant(tmpdir: Path, keypair: IdentityKeyPair, now: datetime) -> dict:
    harness = ControllerHarness(tmpdir, tmpdir / "revoked.sqlite", keypair, "revoked")
    offer, grant = _seed_single(harness.index, now)
    _open_and_event(
        harness,
        offer.offer_id,
        alias="session-scenario-1",
        events=[{"sequence": 1, "event": "playing", "position_ms": 1_000}],
    )
    assert harness.index.revoke_offer_grant(SCOPE, grant.grant_id, at=now) is True
    snapshot = collect_snapshot(harness, now)
    read_auth = harness.auth(scopes=("read",))
    actual = harness.actual_sessions["session-scenario-1"]
    observations = [
        harness.observe(
            "continue-watching-after-grant-revocation", "GET",
            "/api/v1/media/continue-watching", auth=read_auth,
        ),
        harness.observe(
            "playback-after-grant-revocation", "GET",
            "/api/v1/media/playback", auth=read_auth,
            params=[("session_id", actual)],
        ),
    ]
    return {
        "id": "revoked-grant",
        "description": (
            "A revoked persisted grant hides continue-watching and definitively "
            "denies/invalidates the live playback session read."
        ),
        "snapshot": snapshot,
        "observations": observations,
    }


def scenario_expired_grant(tmpdir: Path, keypair: IdentityKeyPair, now: datetime) -> dict:
    harness = ControllerHarness(tmpdir, tmpdir / "expired-grant.sqlite", keypair, "expired-grant")
    offer, grant = _seed_single(harness.index, now)
    _open_and_event(
        harness,
        offer.offer_id,
        alias="session-scenario-1",
        events=[{"sequence": 1, "event": "playing", "position_ms": 1_000}],
    )
    with sqlite3.connect(harness.db_path) as db:
        db.execute(
            "UPDATE media_offer_grants SET valid_from=?, valid_until=? "
            "WHERE principal_scope=? AND grant_id=?",
            (
                (now - timedelta(hours=2)).astimezone(timezone.utc).isoformat(),
                (now - timedelta(seconds=60)).astimezone(timezone.utc).isoformat(),
                SCOPE,
                grant.grant_id,
            ),
        )
    snapshot = collect_snapshot(harness, now)
    read_auth = harness.auth(scopes=("read",))
    actual = harness.actual_sessions["session-scenario-1"]
    observations = [
        harness.observe(
            "continue-watching-after-grant-expiry", "GET",
            "/api/v1/media/continue-watching", auth=read_auth,
        ),
        harness.observe(
            "playback-after-grant-expiry", "GET",
            "/api/v1/media/playback", auth=read_auth,
            params=[("session_id", actual)],
        ),
    ]
    return {
        "id": "expired-grant",
        "description": (
            "A persisted grant whose validity window elapsed in the temporary "
            "SQLite store hides continue-watching and denies the playback read."
        ),
        "snapshot": snapshot,
        "observations": observations,
    }


def scenario_stale_grant(tmpdir: Path, keypair: IdentityKeyPair, now: datetime) -> dict:
    harness = ControllerHarness(tmpdir, tmpdir / "stale-grant.sqlite", keypair, "stale-grant")
    offer, grant = _seed_single(harness.index, now)
    _open_and_event(
        harness,
        offer.offer_id,
        alias="session-scenario-1",
        events=[{"sequence": 1, "event": "playing", "position_ms": 1_000}],
    )
    assert harness.index.revoke_offer_grant(SCOPE, grant.grant_id, at=now) is True
    replacement = _grant(
        offer, now=now, grant_id="grant:fixture:replacement",
        valid_from=now - timedelta(seconds=1),
        valid_until=now + timedelta(hours=1),
    )
    harness.index.put_offer_grant(replacement)
    snapshot = collect_snapshot(harness, now)
    read_auth = harness.auth(scopes=("read",))
    actual = harness.actual_sessions["session-scenario-1"]
    observations = [
        harness.observe(
            "continue-watching-after-grant-replacement", "GET",
            "/api/v1/media/continue-watching", auth=read_auth,
        ),
        harness.observe(
            "playback-after-grant-replacement", "GET",
            "/api/v1/media/playback", auth=read_auth,
            params=[("session_id", actual)],
        ),
    ]
    return {
        "id": "stale-grant",
        "description": (
            "A renewed grant with a new grant id leaves continue-watching "
            "authorized while the session bound to the old grant id is stale."
        ),
        "snapshot": snapshot,
        "observations": observations,
    }


def scenario_stale_offer(tmpdir: Path, keypair: IdentityKeyPair, now: datetime) -> dict:
    harness = ControllerHarness(tmpdir, tmpdir / "stale-offer.sqlite", keypair, "stale-offer")
    offer, grant = _seed_single(harness.index, now)
    _open_and_event(
        harness,
        offer.offer_id,
        alias="session-scenario-1",
        events=[{"sequence": 1, "event": "playing", "position_ms": 1_000}],
    )
    later = now + timedelta(seconds=2)
    harness.index.sync(
        PROVIDER,
        SCOPE,
        [_item("fx-one", "Fixture Single", "2001", revision="r2")],
        cursor="fixture-sync-single-r2",
        completed=True,
        full_scan=True,
        checked_at=later,
    )
    replacement_offer = _offer("fx-one", "2001", revision="r2", observed_at=later)
    assert harness.index.put_delivery_offer(replacement_offer) is True
    assert harness.index.get_delivery_offer(SCOPE, offer.offer_id) == replacement_offer
    # Keep the original active grant; the current offer payload/fingerprint
    # changed, so the session's bound offer is stale.
    assert harness.index.revoke_offer_grant(SCOPE, grant.grant_id, at=later) is True
    new_grant = _grant(
        replacement_offer, now=later, grant_id="grant:fixture:r2",
        valid_from=later - timedelta(seconds=1),
        valid_until=later + timedelta(hours=1),
    )
    harness.index.put_offer_grant(new_grant)
    snapshot = collect_snapshot(harness, later)
    read_auth = harness.auth(scopes=("read",))
    actual = harness.actual_sessions["session-scenario-1"]
    observations = [
        harness.observe(
            "continue-watching-after-offer-revision", "GET",
            "/api/v1/media/continue-watching", auth=read_auth,
        ),
        harness.observe(
            "playback-after-offer-revision", "GET",
            "/api/v1/media/playback", auth=read_auth,
            params=[("session_id", actual)],
        ),
    ]
    return {
        "id": "stale-offer",
        "description": (
            "A newer delivered offer revision leaves continue-watching on the "
            "fresh item while a session bound to the older offer is stale."
        ),
        "snapshot": snapshot,
        "observations": observations,
    }


def scenario_expired_lease(tmpdir: Path, keypair: IdentityKeyPair, now: datetime) -> dict:
    harness = ControllerHarness(tmpdir, tmpdir / "expired-lease.sqlite", keypair, "expired-lease")
    offer, _grant_record = _seed_single(harness.index, now)
    _open_and_event(
        harness,
        offer.offer_id,
        alias="session-scenario-1",
        events=[{"sequence": 1, "event": "playing", "position_ms": 1_000}],
    )
    harness.clock[0] += 61.0
    # Force the registry's lazy expiry refresh via an internal read? Use the
    # public read_session and discard its result to mirror the controller's
    # clock-based refresh without deriving the snapshot from a GET response.
    try:
        harness.registry.read_session(
            principal_scope=SCOPE,
            principal_user_id=USER_ID,
            session_id=harness.actual_sessions["session-scenario-1"],
        )
        raise AssertionError("expired lease unexpectedly read as active")
    except Exception as error:
        assert getattr(error, "status_code", None) == 409, error
    snapshot = collect_snapshot(harness, now)
    read_auth = harness.auth(scopes=("read",))
    actual = harness.actual_sessions["session-scenario-1"]
    observations = [
        harness.observe(
            "continue-watching-during-expired-lease", "GET",
            "/api/v1/media/continue-watching", auth=read_auth,
        ),
        harness.observe(
            "playback-after-lease-expiry", "GET",
            "/api/v1/media/playback", auth=read_auth,
            params=[("session_id", actual)],
        ),
    ]
    return {
        "id": "expired-lease",
        "description": (
            "Advancing the deterministic registry clock past the 60-second TTL "
            "expires the lease while the persisted grant stays active."
        ),
        "snapshot": snapshot,
        "observations": observations,
    }


def scenario_process_restart(tmpdir: Path, keypair: IdentityKeyPair, now: datetime) -> dict:
    db_path = tmpdir / "restart.sqlite"
    harness = ControllerHarness(tmpdir, db_path, keypair, "restart-before")
    offer, _grant_record = _seed_single(harness.index, now)
    saved = harness.index.save_playback_progress(
        SCOPE, offer.work_id, offer.edition_id, 7_500, 120_000,
        at=now - timedelta(minutes=1),
    )
    assert saved["position_ms"] == 7_500
    _open_and_event(
        harness,
        offer.offer_id,
        alias="session-restarted-1",
        events=[{"sequence": 1, "event": "paused", "position_ms": 7_500}],
    )
    old_actual = harness.actual_sessions["session-restarted-1"]

    # Fresh process state + fresh SQLite connection to the same temp index:
    # process-local playback leases are gone, persisted progress/grant remain.
    restarted = ControllerHarness(tmpdir, db_path, keypair, "restart-after")
    restarted.alias_session(old_actual, "session-restarted-1")
    snapshot = collect_snapshot(restarted, now, include_sessions=False)
    read_auth = restarted.auth(scopes=("read",))
    observations = [
        restarted.observe(
            "playback-after-process-restart", "GET",
            "/api/v1/media/playback", auth=read_auth,
            params=[("session_id", old_actual)],
        ),
        restarted.observe(
            "continue-watching-after-process-restart", "GET",
            "/api/v1/media/continue-watching", auth=read_auth,
        ),
    ]
    return {
        "id": "process-restart",
        "description": (
            "A fresh controller process state on the same temporary SQLite "
            "store loses the process-local playback session but preserves the "
            "bound catalog, grant and progress used by continue-watching."
        ),
        "snapshot": snapshot,
        "observations": observations,
    }


def source_hashes() -> dict[str, str]:
    hashes = {}
    for relative in PROVENANCE_SOURCES:
        hashes[relative] = hashlib.sha256((ROOT / relative).read_bytes()).hexdigest()
    return hashes


def build_fixture() -> dict:
    now = datetime.now(timezone.utc).replace(tzinfo=timezone.utc)
    keypair = IdentityKeyPair.from_seed(SEED)
    with tempfile.TemporaryDirectory(prefix="ozma-shadow-capture-") as temp:
        tmpdir = Path(temp)
        scenarios = [
            scenario_active(tmpdir, keypair, now),
            scenario_provider_progress_and_viewer_scope(tmpdir, keypair, now),
            scenario_revoked_grant(tmpdir, keypair, now),
            scenario_expired_grant(tmpdir, keypair, now),
            scenario_stale_grant(tmpdir, keypair, now),
            scenario_stale_offer(tmpdir, keypair, now),
            scenario_expired_lease(tmpdir, keypair, now),
            scenario_process_restart(tmpdir, keypair, now),
        ]
    return {
        "schema": SCHEMA,
        "purpose": (
            "Sanitized paired GET continue-watching and GET playback observations "
            "captured from the existing Python controller with temporary SQLite; "
            "the separate snapshot is an independent read-projection input."
        ),
        "provenance": {
            "generator": "scripts/shadow_controller_capture.py",
            "note": (
                "Synthetic fixture data only; ephemeral test JWT key; no real data, "
                "credentials, provider calls, network traffic or live processes. "
                "Opaque session IDs are normalized to stable aliases."
            ),
            "captured_at": now.isoformat(),
            "source_sha256": source_hashes(),
        },
        "scenarios": scenarios,
    }


def _reference_keys(
    payload: object,
    allowed: set[str],
    required: set[str],
    label: str,
) -> dict:
    if not isinstance(payload, dict):
        raise ValueError(f"{label} must be an object")
    keys = set(payload)
    unknown = keys - allowed
    if unknown:
        raise ValueError(f"{label} has unknown keys: {sorted(unknown)}")
    missing = required - keys
    if missing:
        raise ValueError(f"{label} is missing keys: {sorted(missing)}")
    return payload


def _reference_int(value: object, label: str) -> int:
    if isinstance(value, bool) or not isinstance(value, int):
        raise ValueError(f"{label} must be an integer")
    return value


def _reference_now(spec: dict) -> datetime:
    value = spec.get("now")
    if value is None:
        return datetime.now(timezone.utc)
    if not isinstance(value, str) or not value:
        raise ValueError("reference read now must be an ISO-8601 string")
    parsed = datetime.fromisoformat(value)
    if parsed.tzinfo is None or parsed.utcoffset() is None:
        raise ValueError("reference read now must include a timezone")
    return parsed.astimezone(timezone.utc)


def _apply_reference_change(
    harness: ControllerHarness,
    change: object,
    now: datetime,
) -> None:
    if not isinstance(change, dict):
        raise ValueError("reference change must be an object")
    op = change.get("op")
    if op == "save_progress":
        record = _reference_keys(
            change,
            {
                "op", "work_id", "edition_id", "position_ms", "duration_ms",
                "at_offset_ms",
            },
            {"op", "work_id", "edition_id", "position_ms", "duration_ms"},
            "save_progress change",
        )
        work_id = record["work_id"]
        edition_id = record["edition_id"]
        if not isinstance(work_id, str) or not isinstance(edition_id, str):
            raise ValueError("save_progress identifiers must be strings")
        position_ms = _reference_int(record["position_ms"], "position_ms")
        duration_ms = _reference_int(record["duration_ms"], "duration_ms")
        offset_ms = _reference_int(record.get("at_offset_ms", 0), "at_offset_ms")
        harness.index.save_playback_progress(
            SCOPE,
            work_id,
            edition_id,
            position_ms,
            duration_ms,
            at=now + timedelta(milliseconds=offset_ms),
        )
    elif op == "revoke_grant":
        record = _reference_keys(
            change,
            {"op", "grant_id", "at_offset_ms"},
            {"op", "grant_id"},
            "revoke_grant change",
        )
        grant_id = record["grant_id"]
        if not isinstance(grant_id, str) or not grant_id:
            raise ValueError("revoke_grant grant_id must be a non-empty string")
        offset_ms = _reference_int(record.get("at_offset_ms", 0), "at_offset_ms")
        revoked = harness.index.revoke_offer_grant(
            SCOPE,
            grant_id,
            at=now + timedelta(milliseconds=offset_ms),
        )
        if revoked is not True:
            raise AssertionError("reference grant revocation did not apply")
    else:
        raise ValueError(f"unsupported reference change op: {op!r}")


def build_reference_read(spec: object) -> dict:
    """Execute one disposable local Python reference read.

    A fresh private temporary directory holds a synthetic SQLite index and
    app state; only the two shadow GET routes are allowed. The temporary path
    is removed before this function returns.
    """
    record = _reference_keys(
        spec,
        {"schema", "nonce", "scenario", "now", "changes", "request"},
        {"schema", "nonce", "scenario", "request"},
        "reference read spec",
    )
    if record["schema"] != REFERENCE_READ_SCHEMA:
        raise ValueError("reference read schema mismatch")
    nonce = record["nonce"]
    if not isinstance(nonce, str) or not nonce.strip() or len(nonce) > 256:
        raise ValueError("reference read nonce must be a bounded non-empty string")
    scenario = record["scenario"]
    if scenario not in REFERENCE_READ_SCENARIOS:
        raise ValueError(f"unsupported reference scenario: {scenario!r}")
    now = _reference_now(record)
    changes = record.get("changes", [])
    if not isinstance(changes, list):
        raise ValueError("reference read changes must be a list")

    request_spec = _reference_keys(
        record["request"],
        {"method", "path", "query", "auth"},
        {"method", "path", "query", "auth"},
        "reference request",
    )
    method = request_spec["method"]
    path = request_spec["path"]
    query = request_spec["query"]
    if method != "GET" or path not in REFERENCE_READ_PATHS:
        raise ValueError(
            "disposable reference reads allow only the shadow GET routes"
        )
    if not isinstance(query, str):
        raise ValueError("reference request query must be a string")
    auth_desc = request_spec["auth"]
    if auth_desc is not None:
        auth_desc = _reference_keys(
            auth_desc,
            {"principal_kind", "principal_id", "scopes", "auth_method"},
            {"principal_kind", "principal_id", "scopes", "auth_method"},
            "reference auth",
        )
        if auth_desc["principal_kind"] != "user" or auth_desc["auth_method"] != "jwt":
            raise ValueError("reference auth supports only bound user JWT viewers")
        if not isinstance(auth_desc["principal_id"], str):
            raise ValueError("reference auth principal_id must be a string")
        scopes = auth_desc["scopes"]
        if not isinstance(scopes, list) or not all(
            isinstance(scope, str) for scope in scopes
        ):
            raise ValueError("reference auth scopes must be a list of strings")

    with tempfile.TemporaryDirectory(prefix="ozma-shadow-refread-") as temp:
        tmpdir = Path(temp)
        harness = ControllerHarness(
            tmpdir,
            tmpdir / "reference.sqlite",
            IdentityKeyPair.from_seed(SEED),
            "reference",
        )
        if scenario == REFERENCE_READ_SCENARIO:
            offers = _seed_active_catalog(harness.index, now)
            _open_and_event(
                harness,
                offers["a"].offer_id,
                alias="session-active-1",
                events=[
                    {"sequence": 1, "event": "playing", "position_ms": 5_000},
                    {"sequence": 2, "event": "paused", "position_ms": 7_500},
                ],
            )
        else:
            _seed_provider_progress_scenario(harness, now)
        for change in changes:
            _apply_reference_change(harness, change, now)

        if auth_desc is None:
            auth = None
        else:
            auth = harness.auth(
                user_id=auth_desc["principal_id"],
                scopes=tuple(auth_desc["scopes"]),
            )
        params = None
        if query:
            params = [
                (key, harness.actual_sessions.get(value, value))
                for key, value in parse_qsl(query, keep_blank_values=True)
            ]

        read_requests = [0]
        mutation_requests = [0]
        original_request = harness.client.request

        def tracked_request(request_method: str, url: str, **kwargs):
            if request_method == "GET" and url in REFERENCE_READ_PATHS:
                read_requests[0] += 1
            else:
                mutation_requests[0] += 1
            return original_request(request_method, url, **kwargs)

        harness.client.request = tracked_request
        observation = harness.observe(
            nonce,
            method,
            path,
            auth=auth,
            params=params,
        )
        temporary_path = Path(temp)

    if temporary_path.exists():
        raise AssertionError("disposable reference workspace was not removed")
    if read_requests[0] != 1 or mutation_requests[0] != 0:
        raise AssertionError(
            "disposable reference read must perform exactly one GET and no mutations"
        )
    return {
        "schema": REFERENCE_READ_SCHEMA,
        "nonce": nonce,
        "scenario": scenario,
        "read_requests": read_requests[0],
        "mutation_requests": mutation_requests[0],
        "temporary_workspace_removed": True,
        "request": observation["request"],
        "response": observation["response"],
    }


def _index_launch(viewer: dict, root: Path) -> None:
    # Leave no authorization or identity material for the worker to replay.
    print(json.dumps([str(root), dict(viewer=viewer, now_ms=0, catalog_items=[],
                                      delivery_offers=[], offer_grants=[], progress=[],
                                      playback_sessions=[])]), flush=True)

def qualify_local_index() -> None:
    """Scan disposable media and exercise both real SQLite stores in one worker."""
    from contextlib import closing
    import subprocess
    from unittest.mock import patch
    from controller import media_playback_sqlite as backend
    from controller.media_library import register_local_library

    with tempfile.TemporaryDirectory(prefix="ozma-shadow-local-") as temp:
        root = Path(temp)
        library = root / "library"
        movie = library / "nested" / "Film é.mkv"
        movie.parent.mkdir(parents=True)
        subtitle = root / "sub.srt"
        subtitle.write_text("1\n00:00:00,000 --> 00:00:00,200\nTest\n", encoding="utf-8")
        harness = ControllerHarness(root, root / "progress.sqlite", IdentityKeyPair.from_seed(SEED), "local")
        index = harness.index
        now = datetime.now(timezone.utc)
        jelly, jelly_grant = _seed_single(index, now)
        item = hashlib.sha256(f"0\0{movie.relative_to(library).as_posix()}".encode()).hexdigest()
        edition = f"ozma-local:{item}"
        work = f"asset:{edition}"

        def scan(color):
            subprocess.run([
                "ffmpeg", "-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i",
                f"color={color}:size=32x32", "-f", "lavfi", "-i", "anullsrc", "-i", str(subtitle),
                "-t", "0.25", "-c:v", "ffv1", "-c:a", "pcm_s16le", "-c:s", "srt", str(movie),
            ], check=True, timeout=30)
            register_local_library(index, SCOPE, roots=(library,), at=now - timedelta(days=1))
            offer, grant = index.authorize_delivery_offer(SCOPE, edition)
            assert offer.work_id == work and offer.audio_track_ids and offer.subtitle_track_ids
            return offer, grant

        local, grant = scan("red")
        register_local_library(index, OTHER_SCOPE, roots=(library,))
        index.sync(PROVIDER, OTHER_SCOPE, [
            _item("fx-one", "Other viewer collision", "9998", scope=OTHER_SCOPE),
            _item("private", "Other viewer only", "9999", scope=OTHER_SCOPE),
        ], cursor=None, completed=True, full_scan=True)
        index.save_playback_progress(SCOPE, work, edition, 1234, 10000, at=now)
        index.save_playback_progress(OTHER_SCOPE, work, edition, 8888, 10000, at=now)
        path = root / "playback.sqlite"
        with patch.object(backend, "_current_boot_epoch", return_value="11111111-1111-4111-8111-111111111111"):
            registry = backend.SqlitePlaybackOwnerRegistry(path, clock=lambda: 1100.0)
        harness.app.state.media_playback = registry

        def start(owner, offer, permission):
            return registry.open_session(
                principal_scope=SCOPE, principal_user_id=USER_ID, offer_id=offer.offer_id,
                offer=offer, grant_id=permission.grant_id, owner_id=owner, encoder_id=ENCODER_ID,
                destination_id=DESTINATION_ID,
            )

        def compare(label, route, session=None, user=USER_ID, *, unsupported=False, filters=()):
            params = [("principal_scope", OTHER_SCOPE), *filters]
            if session:
                params.append(("session_id", session.session_id))
            if route == "progress":
                params.extend([("work_id", work), ("edition_id", edition)])
            endpoint = f"/api/v1/media/{route}"
            print(json.dumps([label, endpoint + "?" + urlencode(params), user]), flush=True)
            ack = sys.stdin.readline().strip()
            assert ack == "read" or ack.startswith("read ")
            if not unsupported:
                obs = harness.observe(label, "GET", endpoint, auth=harness.auth(user_id=user), params=params)
                print(json.dumps(obs["response"]), flush=True)
                if ack.startswith("read "):
                    rust_cursor = ack.split()[1]
                    python_cursor = obs["response"]["body"]["next_cursor"]
                    assert rust_cursor == python_cursor
                    return python_cursor, rust_cursor

        with closing(sqlite3.connect(path)) as writer, closing(sqlite3.connect(harness.db_path)) as media:
            for db in (writer, media):
                assert db.execute("PRAGMA journal_mode").fetchone() == ("wal",)
            first = start("local", local, grant)
            remote = start("remote", jelly, jelly_grant)
            _index_launch(dict(principal_scope=SCOPE, principal_user_id=USER_ID), root)
            browse = "catalog/browse"
            compare("browse", browse)
            compare("browse-other", browse, user=OTHER_USER_ID)
            compare("browse-local", browse, filters=[("provider", "ozma-local"), ("limit", "1")])
            compare("browse-remote", browse, filters=[("provider", "ozma-local"), ("provider", PROVIDER), ("media_type", "movie")])
            compare("browse-limit", browse, filters=[("limit", "101")])
            compare("browse-int", browse, filters=[("limit", "abc")])
            compare("browse-bool", browse, filters=[("include_stale", "1")])
            one = [("limit", "1")]
            py, rust = compare("page-first", browse, filters=one)
            resume = [*one, ("cursor", py)]
            compare("page-python", browse, filters=resume)
            compare("page-rust", browse, filters=[*one, ("cursor", "bad"), ("cursor", rust)])
            compare("page-denied", browse, user=OTHER_USER_ID, filters=resume)
            foreign = index.browse_page(OTHER_SCOPE, limit=1).next_cursor
            assert foreign
            compare("page-scope", browse, filters=[*one, ("cursor", foreign)])
            for name, value in [("limit", "2"), ("provider", PROVIDER), ("media_type", "movie"),
                                ("include_stale", "true")]:
                compare("page-" + name, browse, filters=[*resume, (name, value)])
            body, tag = py.split(".")
            bad = body + "." + ("A" if tag[0] != "A" else "B") + tag[1:]
            for name, value in [("empty", ""), ("malformed", "bad"), ("signature", bad), ("json", "eA.eA")]:
                compare("page-" + name, browse, filters=[*one, ("cursor", value)])
            compare("mixed", "continue-watching")
            compare("native", "progress")
            compare("local", "playback", first)
            compare("remote", "playback", remote)
            for route in ("continue-watching", "progress", "playback"):
                compare("wrong-" + route, route, first if route == "playback" else None, OTHER_USER_ID)
            assert index.revoke_offer_grant(SCOPE, grant.grant_id)
            compare("revoked-list", "continue-watching")
            compare("browse-revoked", browse)
            compare("revoked", "playback", first)
            compare("retained", "progress")
            replacement, renewed = scan("blue")
            assert replacement.source_revision != local.source_revision
            # Isolate the revision check from grant rotation and prior lease invalidation.
            compare("old-source", "playback", start("old", local, renewed))
            current = start("new", replacement, renewed)
            compare("new-source", "playback", current)
            compare("rescanned", "continue-watching")
            compare("same-asset", "progress")
            compare("browse-rescan", browse)
            compare("page-rescan", browse, filters=resume)
            stale_filters = [*one, ("include_stale", "TrUe"), ("media_type", "movie")]
            before, _ = compare("page-before-sync", browse, filters=stale_filters)
            index.sync(PROVIDER, SCOPE, [], cursor=None, completed=True, full_scan=True)
            compare("page-changed", browse, filters=[*stale_filters, ("cursor", before)])
            _, after = compare("page-with-stale", browse, filters=stale_filters)
            compare("page-stale-end", browse, filters=[*stale_filters, ("cursor", after)])
            compare("browse-fresh", browse)
            compare("browse-empty", browse, filters=[("provider", PROVIDER)])
            compare("browse-stale", browse, filters=[("include_stale", "TrUe")])
            index.sync(PROVIDER, SCOPE, [_item("fx-one", "Fixture Single", "2001")],
                       cursor=None, completed=True, full_scan=True)
            with media:
                media.execute("UPDATE provider_media_items SET metadata_overrides=? WHERE principal_scope=? AND provider=?",
                              (json.dumps({"Name": "Unsupported override"}), SCOPE, PROVIDER))
            compare("override-browse", browse, unsupported=True)
            with media:
                media.execute("UPDATE provider_media_items SET metadata_overrides='{}' WHERE principal_scope=? AND provider=?",
                              (SCOPE, PROVIDER))
            key = (SCOPE, edition)
            payload = media.execute(
                "SELECT payload FROM media_delivery_offers WHERE principal_scope=? AND offer_id=?", key,
            ).fetchone()[0]
            for label, field, value in [
                ("digest", "content_sha256", local.source_revision),
                ("path", "destination_path_sha256", None),
                ("identity", "provider_item_id", "0" * 64),
                ("kind", "kind", "provider_probe"),
            ]:
                invalid = json.loads(payload)
                invalid["verified_readiness_evidence"][field] = value
                with media:
                    media.execute("UPDATE media_delivery_offers SET payload=? WHERE principal_scope=? AND offer_id=?",
                                  (json.dumps(invalid), *key))
                compare(label, "playback", current, unsupported=True)
                compare(label + "-list", "continue-watching", unsupported=True)
            title = index.browse_page(SCOPE, provider="ozma-local").items[0]["title"]
            index.sync(PROVIDER, SCOPE, [_item("tie-b", title, "3012"), _item("tie-a", title, "3011")],
                       cursor=None, completed=True, full_scan=True)
            a, _ = compare("tie-a", browse, filters=one)
            _, b = compare("tie-b", browse, filters=[*one, ("cursor", a)])
            compare("tie-local", browse, filters=[*one, ("cursor", b)])
            selected = [*one, ("provider", PROVIDER)]
            _, filtered = compare("tie-filter", browse, filters=selected)
            compare("tie-end", browse, filters=[*selected, ("cursor", filtered)])
            with media:
                media.execute("UPDATE media_delivery_offers SET payload=? WHERE principal_scope=? AND offer_id=?",
                              (payload, *key))
                assert media.execute(
                    "UPDATE provider_media_items SET raw_reference=? WHERE principal_scope=? AND provider='ozma-local'",
                    (json.dumps({"root_index": 1, "relative_path": movie.relative_to(library).as_posix()}), SCOPE),
                ).rowcount == 1
            compare("wrong-root", "playback", current, unsupported=True)
            compare("wrong-root-list", "continue-watching", unsupported=True)
            compare("wrong-root-browse", browse, unsupported=True)
            with media:
                media.execute("UPDATE media_index_meta SET value='invalid' WHERE key='cursor_secret'")
            compare("bad-key-browse", browse, filters=selected, unsupported=True)
            assert sys.stdin.readline().strip() == "done"


def qualify_playback_registry() -> None:
    """Keep a private controller registry alive while the worker reads its WAL."""
    from contextlib import closing
    from unittest.mock import patch
    from controller import media_playback_sqlite as backend

    with tempfile.TemporaryDirectory(prefix="ozma-shadow-owner-") as temp:
        root = Path(temp)
        now = datetime.now(timezone.utc)
        harness = ControllerHarness(root, root / "progress.sqlite", IdentityKeyPair.from_seed(SEED), "owner")
        offer, grant = _seed_single(harness.index, now)
        path = root / "playback.sqlite"
        clock = [1040.0]
        with patch.object(backend, "_current_boot_epoch", return_value="11111111-1111-4111-8111-111111111111"):
            registry = backend.SqlitePlaybackOwnerRegistry(path, clock=lambda: clock[0])
        harness.app.state.media_playback = registry

        def start(owner, scope=SCOPE, user=USER_ID, bound=offer, grant_id=grant.grant_id):
            return registry.open_session(
                principal_scope=scope, principal_user_id=user, offer_id=bound.offer_id,
                offer=bound, grant_id=grant_id, owner_id=owner, encoder_id=ENCODER_ID,
                destination_id=DESTINATION_ID,
            )

        def event(session, sequence, name, position):
            registry.record_event(
                principal_scope=SCOPE, principal_user_id=USER_ID, session_id=session.session_id,
                generation=session.generation, lease_token=session.lease_token,
                sequence=sequence, event=name, position_ms=position,
            )

        with closing(sqlite3.connect(path)) as writer, closing(sqlite3.connect(harness.db_path)) as media:
            assert media.execute("PRAGMA journal_mode").fetchone() == ("wal",)
            assert writer.execute("PRAGMA journal_mode").fetchone() == ("wal",)
            expired = start("expiry")
            first = start(OWNER_ID)
            event(first, 1, "playing", 1234)
            clock[0] = 1090.0
            event(first, 2, "heartbeat", 9999)
            other_scope = start("other-scope", scope=OTHER_SCOPE)
            other_user = start("other-user", user=OTHER_USER_ID)
            stale = start("old-grant", grant_id="grant:fixture:old")
            revised = start("old-revision", bound=_offer("fx-one", "2001", revision="r0", observed_at=now))
            clock[0] = 1100.0
            _index_launch(dict(principal_scope=SCOPE, principal_user_id=USER_ID), root)

            def compare(label, session, user=USER_ID):
                # Rust goes first: Python GET can expire or invalidate rows.
                print(json.dumps([label, session.session_id, user]), flush=True)
                if sys.stdin.readline().strip() != "read":
                    raise ValueError("expected fixture read")
                obs = harness.observe(label, "GET", "/api/v1/media/playback", auth=harness.auth(user_id=user),
                                      params=[("session_id", session.session_id)])
                assert session.lease_token not in json.dumps(obs)
                print(json.dumps(obs["response"]), flush=True)

            compare("expiry", expired)
            compare("heartbeat", first)
            compare("wrong-user", first, OTHER_USER_ID)
            compare("other-scope", other_scope)
            compare("other-user", other_user)
            compare("grant", stale)
            compare("revision", revised)
            event(first, 3, "closed", 2000)
            compare("closed", first)
            replacement = start(OWNER_ID)
            compare("replaced", first)
            compare("opening", replacement)
            # Each definitive denial may invalidate its lease. Use independent
            # owners and preserve the same index inode and worker throughout.
            def update(sql, *params):
                assert media.execute(sql, params).rowcount == 1
                media.commit()

            def permissions(value):
                update("UPDATE media_offer_grants SET permissions=? WHERE principal_scope=?", value, SCOPE)

            permissions('["catalog.read"]')
            compare("permission", start("permission"))
            permissions('private-corruption')
            compare("corrupt-grant", start("corrupt-grant"))
            permissions('["playback.read"]')
            update("UPDATE media_offer_grants SET valid_until=?", (now - timedelta(seconds=1)).isoformat())
            compare("expired-grant", start("expired-grant"))
            update("UPDATE media_offer_grants SET valid_until=?", grant.valid_until.isoformat())
            update("UPDATE provider_media_items SET freshness='stale'")
            compare("stale-catalog", start("stale-catalog"))
            update("UPDATE provider_media_items SET freshness='fresh'")
            payload = media.execute("SELECT payload FROM media_delivery_offers").fetchone()[0]
            update("UPDATE media_delivery_offers SET payload='private-corruption'")
            compare("corrupt-offer", start("corrupt-offer"))
            stale_payload = json.loads(payload)
            stale_payload["verified_readiness_evidence"]["observed_at"] = (now - timedelta(minutes=6)).isoformat()
            update("UPDATE media_delivery_offers SET payload=?", json.dumps(stale_payload))
            compare("aged-evidence", start("aged-evidence"))
            update("UPDATE media_delivery_offers SET payload=?", payload)
            from dataclasses import replace
            other = replace(offer, principal_scope=OTHER_SCOPE)
            assert harness.index.put_delivery_offer(other)
            harness.index.put_offer_grant(replace(grant, principal_scope=OTHER_SCOPE))
            assert harness.index.revoke_offer_grant(SCOPE, grant.grant_id)
            compare("revoked", start("revoked"))
            renewed = replace(grant, grant_id="grant:fixture:renewed")
            harness.index.put_offer_grant(renewed)
            compare("grant-replaced", start("grant-replaced"))
            update("DELETE FROM media_offer_grants WHERE grant_id=?", renewed.grant_id)
            update("UPDATE media_offer_grants SET revoked_at=NULL WHERE principal_scope=?", SCOPE)
            changed = _offer("fx-one", "2001", revision="r2", observed_at=now)
            assert harness.index.put_delivery_offer(changed)
            compare("stale-revision", start("stale-revision"))
            update("UPDATE provider_media_items SET source_revision='r2'")
            compare("offer-replaced", start("offer-replaced"))
            update("UPDATE provider_media_items SET source_revision='r1'")
            assert harness.index.put_delivery_offer(offer)

            # Commit after Rust selected the grant, then repeat the same race
            # inside FastAPI immediately before its real active-grant lookup.
            import socket
            race = start("race")
            barrier = root / "recheck.sock"
            with socket.socket(socket.AF_UNIX) as sock:
                sock.settimeout(10)
                sock.bind(str(barrier))
                sock.listen()
                print(json.dumps(["race", race.session_id, USER_ID]), flush=True)
                with sock.accept()[0] as peer:
                    assert harness.index.revoke_offer_grant(SCOPE, grant.grant_id)
                    peer.sendall(b"1")
            barrier.unlink()
            assert sys.stdin.readline().strip() == "read"
            update("UPDATE media_offer_grants SET revoked_at=NULL WHERE principal_scope=?", SCOPE)
            active = harness.index.offer_grant_is_active

            def revoke_then_check(*args, **kwargs):
                assert harness.index.revoke_offer_grant(SCOPE, grant.grant_id)
                return active(*args, **kwargs)

            with patch.object(harness.index, "offer_grant_is_active", revoke_then_check):
                obs = harness.observe("race", "GET", "/api/v1/media/playback", auth=harness.auth(),
                                      params=[("session_id", race.session_id)])
                print(json.dumps(obs["response"]), flush=True)
            update("UPDATE media_offer_grants SET revoked_at=NULL WHERE principal_scope=?", SCOPE)
        # The registry closes raw identity descriptors during GETs. POSIX
        # closes release process-wide locks; acquire a fresh SQLite handle
        # before holding a writer lock across the independent Rust read.
        with closing(sqlite3.connect(path)) as writer, closing(sqlite3.connect(harness.db_path)) as media:
            assert media.execute("PRAGMA journal_mode").fetchone() == ("wal",)
            writer.execute("BEGIN IMMEDIATE")
            assert writer.execute(
                "UPDATE playback_owner_sessions SET last_sequence=1,state='paused',position_ms=6000 WHERE session_id=?",
                (replacement.session_id,),
            ).rowcount == 1
            print(json.dumps(["pending", replacement.session_id, USER_ID]), flush=True)
            assert sys.stdin.readline().strip() == "read"
            writer.commit()
            compare("committed", replacement)
            for label, column, bad, good in [
                ("bad-state", "state", "private-corruption", "paused"),
                ("bad-binding", "offer_binding", "private-corruption", None),
            ]:
                writer.execute(f"UPDATE playback_owner_sessions SET {column}=? WHERE session_id=?",
                               (bad, replacement.session_id))
                writer.commit()
                compare(label, replacement)
                if good:
                    writer.execute(f"UPDATE playback_owner_sessions SET {column}=? WHERE session_id=?",
                                   (good, replacement.session_id))
            assert sys.stdin.readline().strip() == "done"

def qualify_continue_index() -> None:
    from contextlib import closing
    from dataclasses import replace

    with tempfile.TemporaryDirectory(prefix="ozma-shadow-continue-") as temp:
        root = Path(temp)
        now = datetime.now(timezone.utc)
        harness = ControllerHarness(
            root, root / "progress.sqlite", IdentityKeyPair.from_seed(SEED), "continue",
        )
        index = harness.index
        offers = _seed_active_catalog(index, now)
        # Two editions of A tie, and two authorized offers refer to the same edition.
        alternate = replace(offers["a"], offer_id="offer:fixture:alternate")
        assert index.put_delivery_offer(alternate)
        index.put_offer_grant(_grant(alternate, now=now, grant_id="grant:fixture:alternate"))
        extras = [("fx-a-cut", "1001")] + [
            (f"tail-{i:02}", str(2000 + i)) for i in reversed(range(20))
        ]
        index.sync(PROVIDER, SCOPE, [_item(key, key, tmdb) for key, tmdb in extras],
                   cursor="extra", completed=True, checked_at=now)
        for key, tmdb in extras:
            offer = _offer(key, tmdb, observed_at=now)
            assert index.put_delivery_offer(offer)
            index.put_offer_grant(_grant(offer, now=now))
            at = now - timedelta(minutes=3 if key == "fx-a-cut" else 10)
            index.save_playback_progress(SCOPE, offer.work_id, offer.edition_id, 1234, 10000, at=at)
        work, edition = _work_edition("fx-a", "1001")
        index.save_playback_progress(OTHER_SCOPE, work, edition, 8888, 10000, at=now)
        with closing(sqlite3.connect(harness.db_path)) as writer:
            assert writer.execute("PRAGMA journal_mode").fetchone() == ("wal",)
            _index_launch(dict(principal_scope=SCOPE, principal_user_id=USER_ID), root)
            for action in ("initial", "wrong-user", "save", "pending", "commit", "pending-revoke",
                           "revoke", "renew", "stale", "corrupt-grant", "malformed"):
                if action == "save":
                    index.save_playback_progress(SCOPE, work, edition, 6000, 12000)
                elif action == "pending":
                    writer.execute("BEGIN IMMEDIATE")
                    assert writer.execute(
                        "UPDATE media_playback_progress SET watched=1,position_ms=duration_ms "
                        "WHERE principal_scope=? AND work_id=?", (SCOPE, work),
                    ).rowcount == 2
                elif action == "commit":
                    writer.commit()
                elif action == "pending-revoke":
                    writer.execute("BEGIN IMMEDIATE")
                    assert writer.execute(
                        "UPDATE media_offer_grants SET revoked_at=? WHERE principal_scope=? AND grant_id=?",
                        (datetime.now(timezone.utc).isoformat(), SCOPE, "grant:fixture:fx-b"),
                    ).rowcount == 1
                elif action == "revoke":
                    writer.commit()
                elif action == "renew":
                    index.put_offer_grant(_grant(offers["b"], now=now, grant_id="grant:fixture:renewed"))
                elif action == "stale":
                    writer.execute("UPDATE provider_media_items SET source_revision='r2' WHERE provider_item_id='fx-c'")
                    writer.commit()
                elif action == "corrupt-grant":
                    writer.execute("UPDATE media_offer_grants SET permissions='private-corruption' WHERE grant_id='grant:fixture:renewed'")
                    writer.commit()
                elif action == "malformed":
                    writer.execute("UPDATE media_offer_grants SET permissions=? WHERE grant_id='grant:fixture:renewed'",
                                   ('["playback.read"]',))
                    writer.execute("ALTER TABLE media_playback_progress RENAME COLUMN watched TO broken")
                    writer.commit()
                obs = harness.observe(
                    action, "GET", "/api/v1/media/continue-watching",
                    auth=harness.auth(user_id=OTHER_USER_ID if action == "wrong-user" else USER_ID),
                    params=[("principal_scope", OTHER_SCOPE), ("limit", "1"), ("db_path", "missing.sqlite")],
                )
                print(json.dumps(obs), flush=True)
                assert sys.stdin.readline() == "done\n"

def qualify_progress_index() -> None:
    """Keep one synthetic WAL index alive across the Unix worker's reads."""
    from contextlib import closing

    with tempfile.TemporaryDirectory(prefix="ozma-shadow-index-") as temp:
        root = Path(temp)
        now = datetime.now(timezone.utc)
        harness = ControllerHarness(
            root, root / "progress.sqlite", IdentityKeyPair.from_seed(SEED), "index",
        )
        _seed_provider_progress_scenario(harness, now)
        work, edition = _work_edition("fx-pp-edge", "3001")
        with closing(sqlite3.connect(harness.db_path)) as writer:
            assert writer.execute("PRAGMA journal_mode").fetchone() == ("wal",)
            scenario = _observe_progress(harness, now)
            scenario["snapshot"]["progress"] = []
            print(json.dumps([temp, scenario]), flush=True)
            for command in sys.stdin:
                action = command.strip()
                if action == "save":
                    harness.index.save_playback_progress(SCOPE, work, edition, 6000, 12000)
                elif action == "pending":
                    writer.execute("BEGIN IMMEDIATE")
                    assert writer.execute(
                        "UPDATE media_playback_progress SET position_ms=12000,watched=1,updated_at=? "
                        "WHERE principal_scope=? AND work_id=? AND edition_id=?",
                        (datetime.now(timezone.utc).isoformat(), SCOPE, work, edition),
                    ).rowcount == 1
                elif action == "commit":
                    writer.commit()
                elif action == "malformed":
                    writer.execute("ALTER TABLE media_playback_progress RENAME COLUMN watched TO broken")
                    print("null", flush=True)
                    continue
                else:
                    raise ValueError("unknown fixture action")
                observation = harness.observe(
                    action, "GET", "/api/v1/media/progress", auth=harness.auth(),
                    params=[("work_id", work), ("edition_id", edition), ("provider_item_id", "fx-pp-edge")],
                )
                print(json.dumps(observation), flush=True)

def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--local-index", action="store_true")
    parser.add_argument("--continue-index", action="store_true")
    parser.add_argument("--progress-index", action="store_true")
    parser.add_argument("--playback-registry", action="store_true")
    parser.add_argument("--output", type=Path, help="write fixture JSON to this path")
    parser.add_argument(
        "--reference-read",
        action="store_true",
        help="read one disposable reference-read JSON spec from stdin",
    )
    args = parser.parse_args()
    if args.local_index:
        if len(sys.argv) != 2:
            parser.error("--local-index must be used alone")
        qualify_local_index()
        return 0
    if args.continue_index:
        if args.output or args.reference_read or args.progress_index or args.playback_registry:
            parser.error("--continue-index must be used alone")
        qualify_continue_index()
        return 0
    if args.playback_registry:
        if args.output or args.reference_read or args.progress_index:
            parser.error("--playback-registry must be used alone")
        qualify_playback_registry()
        return 0
    if args.progress_index:
        if args.output or args.reference_read:
            parser.error("--progress-index must be used alone")
        qualify_progress_index()
        return 0
    if args.reference_read:
        if args.output:
            parser.error("--reference-read cannot be combined with --output")
        spec = json.loads(sys.stdin.read())
        payload = build_reference_read(spec)
        sys.stdout.write(json.dumps(payload, separators=(",", ":"), ensure_ascii=True))
        sys.stdout.write("\n")
        return 0
    fixture = build_fixture()
    text = json.dumps(fixture, indent=2, ensure_ascii=True) + "\n"
    if args.output:
        args.output.write_text(text, encoding="utf-8")
    else:
        sys.stdout.write(json.dumps(fixture, separators=(",", ":"), ensure_ascii=True))
        sys.stdout.write("\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
